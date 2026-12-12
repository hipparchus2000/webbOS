//! PDF viewer core (Stage 75 text, Stage 76 vector rendering):
//! parse the cross-reference table (with an object-scan fallback
//! for broken/absent xrefs), decode FlateDecode streams with the
//! browser's inflate, extract text (Tj / TJ / ' / "), and —
//! Stage 76 — rasterise pages: paths/fills/strokes/clipping,
//! gray/RGB/CMYK colour, text with Base-14 classification +
//! WinAnsi/ToUnicode + widths, image XObjects (raw/Flate with
//! PNG predictors, DCTDecode JPEG, 1-bit masks, inline images)
//! and form XObjects. Limits are stated at the renderer.
//!
//! Bounds: file <= 16 MiB, objects <= 4096, one stream inflated
//! <= 4 MiB, extracted text <= 256 KiB. Malformed input errors,
//! never panics.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::println;

pub const PDF_MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_OBJECTS: usize = 4096;
const MAX_STREAM_OUT: usize = 4 * 1024 * 1024;
const MAX_TEXT: usize = 256 * 1024;

#[derive(Debug)]
pub struct PdfDoc {
    pub version: String,
    pub page_count: usize,
    pub object_count: usize,
    pub text: String,
    pub lines: Vec<String>,
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() || from > haystack.len() - needle.len() {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// Count `/Type /Page` (not `/Pages`) occurrences — the page
/// count for simple PDFs; falls back to 1 when text exists.
fn count_pages(data: &[u8]) -> usize {
    let mut count = 0usize;
    let mut pos = 0usize;
    while let Some(i) = find(data, b"/Type", pos) {
        let mut j = i + 5;
        while j < data.len() && data[j].is_ascii_whitespace() {
            j += 1;
        }
        if data[j..].starts_with(b"/Page") && !data[j..].starts_with(b"/Pages") {
            count += 1;
        }
        pos = i + 5;
    }
    count
}

/// Validate the xref table if present: `startxref` must point at
/// `xref` or an object (xref stream). Returns true when a sane
/// xref was found; false means "fall back to object scan" (the
/// scan is the real parser either way — xref offsets from
/// untrusted files are never trusted for slicing).
fn xref_sane(data: &[u8]) -> bool {
    let tail_start = data.len().saturating_sub(2048);
    let Some(sx) = find(data, b"startxref", tail_start) else {
        return false;
    };
    let rest = &data[sx + 9..];
    let mut num = String::new();
    for &b in rest {
        if b.is_ascii_digit() {
            num.push(b as char);
        } else if !num.is_empty() {
            break;
        }
    }
    let Ok(off) = num.parse::<usize>() else {
        return false;
    };
    off < data.len() && (data[off..].starts_with(b"xref") || data[off].is_ascii_digit())
}

/// Extract one stream's decoded bytes: locate `stream`..`endstream`
/// after `dict_start`, FlateDecode via zlib inflate when the
/// dictionary says so, raw otherwise.
fn decode_stream(data: &[u8], dict: &[u8], stream_start: usize) -> Option<Vec<u8>> {
    let mut start = stream_start + 6; // past "stream"
    // EOL after the keyword is not part of the data.
    if data[start..].starts_with(b"\r\n") {
        start += 2;
    } else if start < data.len() && (data[start] == b'\n' || data[start] == b'\r') {
        start += 1;
    }
    let end = find(data, b"endstream", start)?;
    let mut raw = &data[start..end];
    // Trailing EOL before endstream is not data either.
    while raw.last() == Some(&b'\n') || raw.last() == Some(&b'\r') {
        raw = &raw[..raw.len() - 1];
    }
    if find(dict, b"FlateDecode", 0).is_some() {
        crate::browser::image::unzlib(raw, MAX_STREAM_OUT)
            .ok()
            .or_else(|| crate::browser::image::inflate(raw, MAX_STREAM_OUT).ok())
    } else if find(dict, b"Filter", 0).is_some() {
        None // unsupported filter: skip stream, do not guess
    } else {
        Some(raw.to_vec())
    }
}

/// Decode a PDF literal string body (between parens, escapes
/// already delimited by the caller scan): handles \n \r \t \( \)
/// \\ and octal \ddd. Bytes map through Latin-1-ish to chars;
/// non-printables become spaces.
fn decode_literal(body: &[u8], out: &mut String) {
    let mut i = 0usize;
    while i < body.len() {
        match body[i] {
            b'\\' if i + 1 < body.len() => {
                i += 1;
                match body[i] {
                    b'n' => out.push('\n'),
                    b'r' => {}
                    b't' => out.push('\t'),
                    b'(' => out.push('('),
                    b')' => out.push(')'),
                    b'\\' => out.push('\\'),
                    b'0'..=b'7' => {
                        let mut v = (body[i] - b'0') as u32;
                        for _ in 0..2 {
                            if i + 1 < body.len() && (b'0'..=b'7').contains(&body[i + 1]) {
                                i += 1;
                                v = v * 8 + (body[i] - b'0') as u32;
                            } else {
                                break;
                            }
                        }
                        push_byte(out, v as u8);
                    }
                    b'\n' | b'\r' => {} // line continuation
                    other => push_byte(out, other),
                }
            }
            b => push_byte(out, b),
        }
        i += 1;
    }
}

fn push_byte(out: &mut String, b: u8) {
    if (0x20..0x7F).contains(&b) || b == b'\n' || b == b'\t' {
        out.push(b as char);
    } else if b >= 0xA0 {
        // Latin-1 supplement: keep as the same code point.
        if let Some(ch) = char::from_u32(b as u32) {
            out.push(ch);
        }
    } else {
        out.push(' ');
    }
}

/// Scan a content stream for text-showing operators. Operand
/// strings immediately precede Tj / ' / "; TJ takes an array of
/// strings + kerning numbers (large negative kern = word gap).
fn extract_text(content: &[u8], out: &mut String) {
    let mut i = 0usize;
    let mut last_string = String::new();
    let mut have_string = false;
    while i < content.len() && out.len() < MAX_TEXT {
        match content[i] {
            b'(' => {
                // Literal string with nesting + escapes.
                let start = i + 1;
                let mut depth = 1i32;
                let mut j = start;
                while j < content.len() && depth > 0 {
                    match content[j] {
                        b'\\' => j += 1,
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                let end = if depth == 0 { j - 1 } else { j };
                last_string.clear();
                decode_literal(&content[start..end], &mut last_string);
                have_string = true;
                i = j;
            }
            b'<' if i + 1 < content.len() && content[i + 1] != b'<' => {
                // Hex string.
                let mut j = i + 1;
                let mut hex = String::new();
                while j < content.len() && content[j] != b'>' {
                    if content[j].is_ascii_hexdigit() {
                        hex.push(content[j] as char);
                    }
                    j += 1;
                }
                if hex.len() % 2 == 1 {
                    hex.push('0');
                }
                last_string.clear();
                let bytes = hex.as_bytes();
                let mut k = 0;
                while k + 1 < bytes.len() {
                    let v = u8::from_str_radix(
                        core::str::from_utf8(&bytes[k..k + 2]).unwrap_or("20"),
                        16,
                    )
                    .unwrap_or(b' ');
                    push_byte(&mut last_string, v);
                    k += 2;
                }
                have_string = true;
                i = j + 1;
            }
            b'[' => {
                // TJ array: strings and kern numbers until ']'.
                let mut j = i + 1;
                let mut array_text = String::new();
                while j < content.len() && content[j] != b']' {
                    if content[j] == b'(' {
                        let start = j + 1;
                        let mut depth = 1i32;
                        let mut k = start;
                        while k < content.len() && depth > 0 {
                            match content[k] {
                                b'\\' => k += 1,
                                b'(' => depth += 1,
                                b')' => depth -= 1,
                                _ => {}
                            }
                            k += 1;
                        }
                        let end = if depth == 0 { k - 1 } else { k };
                        decode_literal(&content[start..end], &mut array_text);
                        j = k;
                    } else if content[j] == b'-' || content[j].is_ascii_digit() {
                        // Kern number: <= -250 (thousandths of em)
                        // is a word gap in practice.
                        let start = j;
                        while j < content.len()
                            && (content[j].is_ascii_digit()
                                || content[j] == b'-'
                                || content[j] == b'.')
                        {
                            j += 1;
                        }
                        if let Ok(n) =
                            core::str::from_utf8(&content[start..j]).unwrap_or("0").parse::<f32>()
                        {
                            if n <= -250.0 && !array_text.ends_with(' ') {
                                array_text.push(' ');
                            }
                        }
                    } else {
                        j += 1;
                    }
                }
                last_string = array_text;
                have_string = true;
                i = j + 1;
            }
            b'T' if i + 1 < content.len() && content[i + 1] == b'j' => {
                if have_string {
                    out.push_str(&last_string);
                    have_string = false;
                }
                i += 2;
            }
            b'T' if i + 1 < content.len() && content[i + 1] == b'J' => {
                if have_string {
                    out.push_str(&last_string);
                    have_string = false;
                }
                i += 2;
            }
            b'T' if i + 1 < content.len() && (content[i + 1] == b'd' || content[i + 1] == b'D') => {
                // Text positioning: new line (approximation — the
                // y operand decides, but a break per Td is the
                // readable choice for extraction).
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                i += 2;
            }
            b'\'' | b'"' => {
                if have_string {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str(&last_string);
                    have_string = false;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
}

/// Parse a PDF: header, xref sanity, object scan, stream decode,
/// text extraction.
pub fn parse(data: &[u8]) -> Result<PdfDoc, &'static str> {
    if data.len() > PDF_MAX_BYTES {
        return Err("pdf: file too large");
    }
    if !data.starts_with(b"%PDF-") {
        return Err("pdf: missing %PDF- header");
    }
    let version = String::from_utf8_lossy(&data[5..data.len().min(8)]).into_owned();
    let xref_ok = xref_sane(data);
    println!(
        "[pdf] version {} xref {}",
        version,
        if xref_ok { "sane" } else { "absent/broken — object scan" }
    );

    // Object scan: "N G obj ... endobj", streams decoded inline.
    let mut object_count = 0usize;
    let mut text = String::new();
    let mut pos = 0usize;
    while object_count < MAX_OBJECTS {
        let Some(obj_kw) = find(data, b" obj", pos) else { break };
        // Confirm digits before the keyword (object header).
        let header_ok = obj_kw > 0 && data[obj_kw - 1].is_ascii_digit();
        let body_start = obj_kw + 4;
        let Some(endobj) = find(data, b"endobj", body_start) else { break };
        if header_ok {
            object_count += 1;
            if let Some(stream_kw) = find(data, b"stream", body_start) {
                if stream_kw < endobj {
                    let dict = &data[body_start..stream_kw];
                    // Only content streams carry text operators;
                    // trying every stream is harmless (image data
                    // rarely contains balanced Tj operands) but
                    // font/image streams are skipped by dict keys.
                    let is_font_or_image = find(dict, b"/FontFile", 0).is_some()
                        || find(dict, b"/Subtype /Image", 0).is_some()
                        || find(dict, b"/Subtype/Image", 0).is_some();
                    if !is_font_or_image {
                        if let Some(content) = decode_stream(data, dict, stream_kw) {
                            if find(&content, b"BT", 0).is_some()
                                || find(&content, b"Tj", 0).is_some()
                                || find(&content, b"TJ", 0).is_some()
                            {
                                extract_text(&content, &mut text);
                                if !text.is_empty() && !text.ends_with('\n') {
                                    text.push('\n');
                                }
                            }
                        }
                    }
                }
            }
        }
        pos = endobj + 6;
    }
    if object_count == 0 {
        return Err("pdf: no objects found");
    }
    let mut page_count = count_pages(data);
    if page_count == 0 && !text.trim().is_empty() {
        page_count = 1;
    }
    let lines: Vec<String> = text.lines().map(|l| l.trim_end().into()).collect();
    Ok(PdfDoc {
        version,
        page_count,
        object_count,
        text,
        lines,
    })
}

/// Render extracted text lines into the framebuffer (the viewer's
/// simple rendering: white page, black text, scale from the
/// accessibility text-scale setting). Returns lines drawn.
pub fn render_text_page(lines: &[String], first_line: usize) -> usize {
    let mut driver = crate::drivers::vesa::driver().lock();
    if !driver.is_initialized() {
        return 0;
    }
    let info = *driver.info();
    let scale = super::text_scale();
    let line_h = 12 * scale as i32;
    driver.begin_frame();
    driver.clear(if super::high_contrast() {
        0xFF000000
    } else {
        0xFFFFFFFF
    });
    let color = if super::high_contrast() {
        0xFFFFFF00
    } else {
        0xFF000000
    };
    let mut drawn = 0usize;
    let mut y = 16i32;
    for line in lines.iter().skip(first_line) {
        if y + line_h > info.height as i32 - 16 {
            break;
        }
        // Clip long lines to the page width (approx 7px/char).
        let max_chars = ((info.width as i32 - 32) / (7 * scale as i32)).max(10) as usize;
        let shown: String = line.chars().take(max_chars).collect();
        driver.draw_text_prop(&shown, 16, y, color, scale);
        y += line_h;
        drawn += 1;
    }
    driver.present();
    drawn
}

pub fn selftest() -> (u32, u32) {
    let mut pass = 0;
    let mut fail = 0;
    let mut check = |name: &str, ok: bool| {
        if ok {
            pass += 1;
            println!("[platformtest] PASS {}", name);
        } else {
            fail += 1;
            println!("[platformtest] FAIL {}", name);
        }
    };
    // Fixture: one page, uncompressed content stream, Tj + TJ.
    let content = b"BT /F1 24 Tf 72 720 Td (Hello LenaOS) Tj 0 -30 Td [(PDF) -300 (viewer)] TJ ET";
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    pdf.extend_from_slice(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
    pdf.extend_from_slice(b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n");
    pdf.extend_from_slice(b"3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n");
    pdf.extend_from_slice(format!("4 0 obj << /Length {} >> stream\n", content.len()).as_bytes());
    pdf.extend_from_slice(content);
    pdf.extend_from_slice(b"\nendstream endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n");
    match parse(&pdf) {
        Ok(doc) => {
            check("pdf parse version/pages", doc.version.starts_with("1.4") && doc.page_count == 1);
            check(
                "pdf text extraction Tj/TJ",
                doc.text.contains("Hello LenaOS") && doc.text.contains("PDF viewer"),
            );
        }
        Err(e) => {
            println!("[platformtest] pdf fixture error: {}", e);
            check("pdf parse version/pages", false);
            check("pdf text extraction Tj/TJ", false);
        }
    }
    check("pdf rejects non-pdf", parse(b"not a pdf at all").is_err());

    // ---- Stage 76 vector rendering fixture ----
    // 200x200 page: red filled rect, blue stroked line, green
    // filled triangle, bold text, 2x2 RGB image XObject.
    let content2 = b"1 0 0 rg 10 10 50 50 re f \
        0 0 1 RG 2 w 10 100 m 190 100 l S \
        0 1 0 rg 120 120 m 190 120 l 190 190 l h f \
        BT /F1 24 Tf 0 0 0 rg 20 160 Td (Hi) Tj ET \
        q 40 0 0 40 100 20 cm /Im1 Do Q";
    let img_data: [u8; 12] = [
        255, 0, 0, 0, 255, 0, // top row: red, green
        0, 0, 255, 255, 255, 255, // bottom row: blue, white
    ];
    let mut pdf2 = Vec::new();
    pdf2.extend_from_slice(b"%PDF-1.4\n");
    pdf2.extend_from_slice(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
    pdf2.extend_from_slice(b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n");
    pdf2.extend_from_slice(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> >> endobj\n");
    pdf2.extend_from_slice(format!("4 0 obj << /Length {} >> stream\n", content2.len()).as_bytes());
    pdf2.extend_from_slice(content2);
    pdf2.extend_from_slice(b"\nendstream endobj\n");
    pdf2.extend_from_slice(b"5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >> endobj\n");
    pdf2.extend_from_slice(format!(
        "6 0 obj << /Type /XObject /Subtype /Image /Width 2 /Height 2 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Length {} >> stream\n",
        img_data.len()
    ).as_bytes());
    pdf2.extend_from_slice(&img_data);
    pdf2.extend_from_slice(b"\nendstream endobj\n%%EOF\n");
    match render_page(&pdf2, 0, 200, 200) {
        Ok(raster) => {
            let px = |x: u32, y: u32| raster.pixels[(y * raster.width + x) as usize];
            // PDF rect (10,10)-(60,60) -> device y 140..190.
            check("pdf vector fill rect", px(35, 165) == 0xFFFF0000);
            // Blue line at PDF y=100 -> device y=100.
            check("pdf vector stroke line", px(100, 100) == 0xFF0000FF);
            // Green triangle interior near (180, PDF 180) -> dev (180,20).
            check("pdf vector fill path", px(180, 20) == 0xFF00FF00);
            // Image at PDF (100,20)-(140,60): top-left quadrant
            // is red; device (110, 200-50=150).
            check("pdf image xobject", px(110, 150) == 0xFFFF0000);
            check(
                "pdf vector stats",
                raster.stats.paths_filled >= 2
                    && raster.stats.paths_stroked >= 1
                    && raster.stats.text_runs >= 1
                    && raster.stats.images == 1
                    && raster.stats.fonts.iter().any(|f| f.contains("Helvetica-Bold")),
            );
            // Text ink: some black pixel in the text region
            // (x 15..80, device y 15..45).
            let mut ink = false;
            for y in 15..45u32 {
                for x in 15..80u32 {
                    if px(x, y) == 0xFF000000 {
                        ink = true;
                    }
                }
            }
            check("pdf text rendered", ink);
        }
        Err(e) => {
            println!("[platformtest] pdf vector error: {}", e);
            check("pdf vector fill rect", false);
            check("pdf vector stroke line", false);
            check("pdf vector fill path", false);
            check("pdf image xobject", false);
            check("pdf vector stats", false);
            check("pdf text rendered", false);
        }
    }
    // ToUnicode CMap + WinAnsi basics.
    let cmap = parse_cmap(
        b"beginbfchar\n<0001> <0041>\nendbfchar\nbeginbfrange\n<0010> <0012> <0061>\nendbfrange\n",
    );
    check(
        "pdf tounicode cmap",
        cmap.iter().any(|(c, s)| *c == 1 && s == "A")
            && cmap.iter().any(|(c, s)| *c == 0x11 && s == "b"),
    );
    check(
        "pdf winansi",
        winansi_char(0x93) == '\u{201C}' && winansi_char(b'A') == 'A',
    );
    (pass, fail)
}

// ================= Stage 76: vector rendering =================
// A simple PDF rasteriser: content-stream interpreter with
// paths/fills/strokes/clipping, colour (gray/RGB/CMYK), text
// (Base-14 font classification, WinAnsi + ToUnicode CMap,
// widths), image XObjects (raw/Flate with PNG predictors,
// DCTDecode via the JPEG decoder, 1-bit masks, inline images)
// and form XObjects. Rendered into an owned pixel buffer first
// (so the self-test can assert on pixels), then blitted.
//
// Honest limits: no Type3/embedded-font glyph rendering (text
// uses the desktop bitmap font, bold = double-strike, oblique =
// shear), no transparency groups/soft masks (alpha ignored),
// no shadings/patterns, no encryption, page order is file
// order (Kids tree not walked), text rotation beyond Tm
// translation/scale is approximated.

#[derive(Debug, Default, Clone)]
pub struct PdfRenderStats {
    pub paths_filled: u32,
    pub paths_stroked: u32,
    pub text_runs: u32,
    pub images: u32,
    pub unsupported_ops: u32,
    pub fonts: Vec<String>,
}

pub struct PdfRaster {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
    pub stats: PdfRenderStats,
}

#[derive(Clone)]
struct PdfObject {
    id: u32,
    dict: Vec<u8>,
    /// Decoded stream (Flate) or raw bytes (DCTDecode / no filter).
    stream: Option<Vec<u8>>,
    filter: Option<String>,
}

fn parse_objects(data: &[u8]) -> Vec<PdfObject> {
    let mut objects = Vec::new();
    let mut pos = 0usize;
    while objects.len() < MAX_OBJECTS {
        let Some(obj_kw) = find(data, b" obj", pos) else { break };
        // Object number: digits immediately before " G obj".
        let mut start = obj_kw;
        while start > 0 && (data[start - 1].is_ascii_digit() || data[start - 1] == b' ') {
            start -= 1;
        }
        let header = core::str::from_utf8(&data[start..obj_kw]).unwrap_or("");
        let mut parts = header.split_whitespace();
        let id: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let body_start = obj_kw + 4;
        let Some(endobj) = find(data, b"endobj", body_start) else { break };
        if id != 0 {
            let body = &data[body_start..endobj];
            let (dict, stream, filter) = match find(body, b"stream", 0) {
                Some(sk) if !body[..sk].ends_with(b"end") => {
                    let dict = body[..sk].to_vec();
                    let filter = dict_get_name(&dict, "Filter")
                        .or_else(|| {
                            // /Filter [/FlateDecode] array form.
                            let arr = dict_get_array_text(&dict, "Filter")?;
                            if arr.contains("FlateDecode") {
                                Some(String::from("FlateDecode"))
                            } else if arr.contains("DCTDecode") {
                                Some(String::from("DCTDecode"))
                            } else {
                                None
                            }
                        });
                    let stream = match filter.as_deref() {
                        Some("DCTDecode") => raw_stream(body, sk),
                        Some("FlateDecode") | None => decode_stream(body, &dict, sk),
                        Some(_) => None, // unsupported filter
                    };
                    (dict, stream, filter)
                }
                _ => (body.to_vec(), None, None),
            };
            objects.push(PdfObject { id, dict, stream, filter });
        }
        pos = endobj + 6;
    }
    objects
}

/// Raw (undecoded) stream bytes, for DCTDecode JPEG data.
fn raw_stream(data: &[u8], stream_start: usize) -> Option<Vec<u8>> {
    let mut start = stream_start + 6;
    if data[start..].starts_with(b"\r\n") {
        start += 2;
    } else if start < data.len() && (data[start] == b'\n' || data[start] == b'\r') {
        start += 1;
    }
    let end = find(data, b"endstream", start)?;
    let mut raw = &data[start..end];
    while raw.last() == Some(&b'\n') || raw.last() == Some(&b'\r') {
        raw = &raw[..raw.len() - 1];
    }
    Some(raw.to_vec())
}

fn obj_by_id<'a>(objects: &'a [PdfObject], id: u32) -> Option<&'a PdfObject> {
    objects.iter().find(|o| o.id == id)
}

/// Find `/Key` in a dict (not followed by a name char, so /Page
/// does not match /Pages). Returns offset just past the key.
fn dict_key_pos(dict: &[u8], key: &str) -> Option<usize> {
    let needle = format!("/{}", key);
    let mut from = 0usize;
    while let Some(i) = find(dict, needle.as_bytes(), from) {
        let after = i + needle.len();
        let next = dict.get(after).copied().unwrap_or(b' ');
        if !next.is_ascii_alphanumeric() {
            return Some(after);
        }
        from = i + 1;
    }
    None
}

fn skip_ws(dict: &[u8], mut pos: usize) -> usize {
    while pos < dict.len() && dict[pos].is_ascii_whitespace() {
        pos += 1;
    }
    pos
}

/// `/Key /Name` -> Some("Name").
fn dict_get_name(dict: &[u8], key: &str) -> Option<String> {
    let pos = skip_ws(dict, dict_key_pos(dict, key)?);
    if dict.get(pos) != Some(&b'/') {
        return None;
    }
    let start = pos + 1;
    let mut end = start;
    while end < dict.len()
        && !dict[end].is_ascii_whitespace()
        && !matches!(dict[end], b'/' | b'<' | b'>' | b'[' | b']' | b'(' | b')')
    {
        end += 1;
    }
    Some(String::from_utf8_lossy(&dict[start..end]).into_owned())
}

/// `/Key N G R` -> Some(N).
fn dict_get_ref(dict: &[u8], key: &str) -> Option<u32> {
    let pos = skip_ws(dict, dict_key_pos(dict, key)?);
    parse_ref_at(dict, pos)
}

fn parse_ref_at(dict: &[u8], pos: usize) -> Option<u32> {
    let text = core::str::from_utf8(&dict[pos..dict.len().min(pos + 32)]).ok()?;
    let mut parts = text.split_whitespace();
    let id: u32 = parts.next()?.parse().ok()?;
    let _gen: u32 = parts.next()?.parse().ok()?;
    if parts.next()? == "R" {
        Some(id)
    } else {
        None
    }
}

/// `/Key [ ... ]` -> inner text (no nesting beyond one level).
fn dict_get_array_text(dict: &[u8], key: &str) -> Option<String> {
    let pos = skip_ws(dict, dict_key_pos(dict, key)?);
    if dict.get(pos) != Some(&b'[') {
        return None;
    }
    let end = find(dict, b"]", pos)?;
    Some(String::from_utf8_lossy(&dict[pos + 1..end]).into_owned())
}

fn dict_get_numbers(dict: &[u8], key: &str) -> Vec<f32> {
    match dict_get_array_text(dict, key) {
        Some(text) => text
            .split_whitespace()
            .filter_map(|p| p.parse::<f32>().ok())
            .collect(),
        None => Vec::new(),
    }
}

fn dict_get_number(dict: &[u8], key: &str) -> Option<f32> {
    let pos = skip_ws(dict, dict_key_pos(dict, key)?);
    let text = core::str::from_utf8(&dict[pos..dict.len().min(pos + 24)]).ok()?;
    text.split_whitespace().next()?.parse().ok()
}

fn dict_get_bool(dict: &[u8], key: &str) -> bool {
    let Some(pos) = dict_key_pos(dict, key) else {
        return false;
    };
    let pos = skip_ws(dict, pos);
    dict[pos..].starts_with(b"true")
}

/// `/Key << ... >>` -> the sub-dict bytes (balanced), or if the
/// value is a reference, the referenced object's dict.
fn dict_get_subdict(dict: &[u8], key: &str, objects: &[PdfObject]) -> Option<Vec<u8>> {
    let pos = skip_ws(dict, dict_key_pos(dict, key)?);
    if dict[pos..].starts_with(b"<<") {
        let mut depth = 0i32;
        let mut i = pos;
        while i + 1 < dict.len() {
            if &dict[i..i + 2] == b"<<" {
                depth += 1;
                i += 2;
            } else if &dict[i..i + 2] == b">>" {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return Some(dict[pos..i].to_vec());
                }
            } else {
                i += 1;
            }
        }
        None
    } else {
        let id = parse_ref_at(dict, pos)?;
        obj_by_id(objects, id).map(|o| o.dict.clone())
    }
}

/// All `/Name N G R` pairs in a resource sub-dict (Font/XObject).
fn dict_name_refs(dict: &[u8]) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < dict.len() {
        if dict[pos] == b'/' {
            let start = pos + 1;
            let mut end = start;
            while end < dict.len()
                && !dict[end].is_ascii_whitespace()
                && !matches!(dict[end], b'/' | b'<' | b'>' | b'[' | b']')
            {
                end += 1;
            }
            let name = String::from_utf8_lossy(&dict[start..end]).into_owned();
            let after = skip_ws(dict, end);
            if let Some(id) = parse_ref_at(dict, after) {
                if !name.is_empty() {
                    out.push((name, id));
                }
            }
            pos = end.max(pos + 1);
        } else {
            pos += 1;
        }
    }
    out
}

// ---- fonts ----

#[derive(Clone, Default)]
struct PdfFont {
    base_font: String,
    subtype: String,
    bold: bool,
    oblique: bool,
    monospace: bool,
    first_char: u32,
    widths: Vec<f32>,
    /// ToUnicode map: code -> unicode string.
    to_unicode: Vec<(u32, String)>,
    /// Two-byte codes (Type0/CID fonts).
    two_byte: bool,
}

fn parse_font(obj: &PdfObject, objects: &[PdfObject]) -> PdfFont {
    let mut font = PdfFont::default();
    font.base_font = dict_get_name(&obj.dict, "BaseFont").unwrap_or_default();
    font.subtype = dict_get_name(&obj.dict, "Subtype").unwrap_or_default();
    let lower = font.base_font.to_ascii_lowercase();
    font.bold = lower.contains("bold");
    font.oblique = lower.contains("italic") || lower.contains("oblique");
    font.monospace = lower.contains("courier");
    font.two_byte = font.subtype == "Type0" || lower.contains("cid");
    font.first_char = dict_get_number(&obj.dict, "FirstChar").unwrap_or(0.0) as u32;
    font.widths = dict_get_numbers(&obj.dict, "Widths");
    // Descendant font (Type0): widths live there.
    if font.widths.is_empty() {
        if let Some(text) = dict_get_array_text(&obj.dict, "DescendantFonts") {
            if let Some(id) = text
                .split_whitespace()
                .next()
                .and_then(|p| p.parse::<u32>().ok())
            {
                if let Some(desc) = obj_by_id(objects, id) {
                    font.first_char =
                        dict_get_number(&desc.dict, "FirstChar").unwrap_or(0.0) as u32;
                    font.widths = dict_get_numbers(&desc.dict, "Widths");
                }
            }
        }
    }
    if let Some(tu_id) = dict_get_ref(&obj.dict, "ToUnicode") {
        if let Some(tu) = obj_by_id(objects, tu_id) {
            if let Some(stream) = &tu.stream {
                font.to_unicode = parse_cmap(stream);
            }
        }
    }
    font
}

/// Parse a ToUnicode CMap: bfchar pairs and bfrange triples
/// (both the <lo> <hi> <dst> and array forms, array truncated
/// to its first entries). Destination is UTF-16BE hex.
fn parse_cmap(data: &[u8]) -> Vec<(u32, String)> {
    let text = String::from_utf8_lossy(data);
    let mut out: Vec<(u32, String)> = Vec::new();
    let hex_tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == '[' || c == ']')
        .filter(|t| t.starts_with('<') && t.ends_with('>') && t.len() > 2)
        .collect();
    // Walk section by section so bfchar (pairs) and bfrange
    // (triples) are not confused.
    let mut mode = "";
    let mut pending: Vec<&str> = Vec::new();
    for line in text.lines() {
        if line.contains("beginbfchar") {
            mode = "char";
            pending.clear();
            continue;
        }
        if line.contains("beginbfrange") {
            mode = "range";
            pending.clear();
            continue;
        }
        if line.contains("endbfchar") || line.contains("endbfrange") {
            mode = "";
            continue;
        }
        if mode.is_empty() {
            continue;
        }
        for tok in line.split(|c: char| c.is_whitespace() || c == '[' || c == ']') {
            if tok.starts_with('<') && tok.ends_with('>') && tok.len() > 2 {
                pending.push(tok);
            }
        }
        let group = if mode == "char" { 2 } else { 3 };
        while pending.len() >= group {
            let g: Vec<&str> = pending.drain(..group).collect();
            let code = |t: &str| u32::from_str_radix(&t[1..t.len() - 1], 16).unwrap_or(0);
            if mode == "char" {
                out.push((code(g[0]), utf16be_hex(&g[1][1..g[1].len() - 1])));
            } else {
                let (lo, hi, dst) = (code(g[0]), code(g[1]), code(g[2]));
                if hi >= lo && hi - lo < 4096 {
                    for c in lo..=hi {
                        // Destination increments in its last code unit.
                        let v = dst + (c - lo);
                        let s = char::from_u32(v)
                            .map(|ch| alloc::format!("{}", ch))
                            .unwrap_or_default();
                        out.push((c, s));
                    }
                }
            }
            if out.len() > 65536 {
                return out;
            }
        }
    }
    let _ = hex_tokens;
    out
}

fn utf16be_hex(hex: &str) -> String {
    let bytes: Vec<u8> = (0..hex.len() / 2)
        .filter_map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
        .collect();
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| ((c[0] as u16) << 8) | c[1] as u16)
        .collect();
    String::from_utf16_lossy(&units)
}

/// WinAnsiEncoding byte -> char (the printable differences from
/// Latin-1 in 0x80..0x9F; undefined slots become space).
fn winansi_char(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        0x20..=0x7E | 0xA0..=0xFF => b as char,
        _ => ' ',
    }
}

// ---- content interpreter ----

#[derive(Clone, Debug)]
enum Operand {
    Num(f32),
    Name(String),
    Str(Vec<u8>),
    Array(Vec<Operand>),
    Dict,
    InlineImage(Vec<(String, Operand)>, Vec<u8>),
}

fn tokenize_content(content: &[u8]) -> Vec<Operand> {
    // Tokens and operators share one stream; operators are
    // returned as Name with a leading marker we distinguish by
    // wrapping in Str? No: use a parallel approach — operators
    // come back as Operand::Name with '/' NOT stripped... PDF
    // names in operands start with '/', operators do not. We
    // encode operators as Name("op:<word>").
    let mut out: Vec<Operand> = Vec::new();
    let mut i = 0usize;
    while i < content.len() && out.len() < 200_000 {
        let b = content[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < content.len() && content[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        match b {
            b'(' => {
                let (bytes, next) = read_literal_string(content, i);
                out.push(Operand::Str(bytes));
                i = next;
            }
            b'<' if content.get(i + 1) == Some(&b'<') => {
                // Dict operand: skip balanced << >>.
                let mut depth = 0i32;
                while i + 1 < content.len() {
                    if &content[i..i + 2] == b"<<" {
                        depth += 1;
                        i += 2;
                    } else if &content[i..i + 2] == b">>" {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                out.push(Operand::Dict);
            }
            b'<' => {
                let mut j = i + 1;
                let mut hex = String::new();
                while j < content.len() && content[j] != b'>' {
                    if content[j].is_ascii_hexdigit() {
                        hex.push(content[j] as char);
                    }
                    j += 1;
                }
                if hex.len() % 2 == 1 {
                    hex.push('0');
                }
                let bytes: Vec<u8> = (0..hex.len() / 2)
                    .filter_map(|k| u8::from_str_radix(&hex[k * 2..k * 2 + 2], 16).ok())
                    .collect();
                out.push(Operand::Str(bytes));
                i = j + 1;
            }
            b'[' => {
                // Array: collect operands until matching ']'
                // (one nesting level is enough for TJ/dash).
                let mut depth = 1i32;
                let mut j = i + 1;
                while j < content.len() && depth > 0 {
                    match content[j] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        b'(' => {
                            let (_, next) = read_literal_string(content, j);
                            j = next;
                            continue;
                        }
                        _ => {}
                    }
                    j += 1;
                }
                let inner = tokenize_content(&content[i + 1..j.saturating_sub(1)]);
                out.push(Operand::Array(inner));
                i = j;
            }
            b'/' => {
                let start = i + 1;
                let mut end = start;
                while end < content.len()
                    && !content[end].is_ascii_whitespace()
                    && !matches!(content[end], b'/' | b'<' | b'>' | b'[' | b']' | b'(' | b')')
                {
                    end += 1;
                }
                out.push(Operand::Name(
                    String::from_utf8_lossy(&content[start..end]).into_owned(),
                ));
                i = end;
            }
            _ => {
                // Number or operator word.
                let start = i;
                while i < content.len()
                    && !content[i].is_ascii_whitespace()
                    && !matches!(content[i], b'/' | b'<' | b'>' | b'[' | b']' | b'(' | b')' | b'%')
                {
                    i += 1;
                }
                if start == i {
                    i += 1;
                    continue;
                }
                let word = &content[start..i];
                if word == b"BI" {
                    // Inline image: name/value pairs until ID,
                    // one whitespace byte, data, ws + EI.
                    let (pairs, data, next) = read_inline_image(content, i);
                    out.push(Operand::InlineImage(pairs, data));
                    out.push(Operand::Name(String::from("op:EI")));
                    i = next;
                } else if let Ok(n) = core::str::from_utf8(word)
                    .unwrap_or("")
                    .parse::<f32>()
                {
                    out.push(Operand::Num(n));
                } else {
                    out.push(Operand::Name(format!(
                        "op:{}",
                        String::from_utf8_lossy(word)
                    )));
                }
            }
        }
    }
    out
}

fn read_literal_string(content: &[u8], start: usize) -> (Vec<u8>, usize) {
    // start at '('; returns raw decoded bytes (escapes resolved).
    let mut out = Vec::new();
    let mut depth = 1i32;
    let mut i = start + 1;
    while i < content.len() && depth > 0 {
        match content[i] {
            b'\\' if i + 1 < content.len() => {
                i += 1;
                match content[i] {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'(' => out.push(b'('),
                    b')' => out.push(b')'),
                    b'\\' => out.push(b'\\'),
                    b'0'..=b'7' => {
                        let mut v = (content[i] - b'0') as u32;
                        for _ in 0..2 {
                            if i + 1 < content.len()
                                && (b'0'..=b'7').contains(&content[i + 1])
                            {
                                i += 1;
                                v = v * 8 + (content[i] - b'0') as u32;
                            } else {
                                break;
                            }
                        }
                        out.push(v as u8);
                    }
                    b'\n' | b'\r' => {}
                    other => out.push(other),
                }
            }
            b'(' => {
                depth += 1;
                out.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(b')');
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    (out, i)
}

fn read_inline_image(
    content: &[u8],
    mut i: usize,
) -> (Vec<(String, Operand)>, Vec<u8>, usize) {
    // Parse /Key value pairs until the ID operator.
    let mut pairs: Vec<(String, Operand)> = Vec::new();
    loop {
        while i < content.len() && content[i].is_ascii_whitespace() {
            i += 1;
        }
        if content[i..].starts_with(b"ID")
            && content
                .get(i + 2)
                .map(|c| c.is_ascii_whitespace())
                .unwrap_or(true)
        {
            i += 3; // ID + single whitespace delimiter
            break;
        }
        if i >= content.len() {
            return (pairs, Vec::new(), i);
        }
        if content[i] == b'/' {
            let start = i + 1;
            let mut end = start;
            while end < content.len() && !content[end].is_ascii_whitespace() {
                end += 1;
            }
            let key = String::from_utf8_lossy(&content[start..end]).into_owned();
            i = end;
            while i < content.len() && content[i].is_ascii_whitespace() {
                i += 1;
            }
            // Value: name, number, or [array] (filters).
            if content.get(i) == Some(&b'/') {
                let s = i + 1;
                let mut e = s;
                while e < content.len() && !content[e].is_ascii_whitespace() {
                    e += 1;
                }
                pairs.push((
                    key,
                    Operand::Name(String::from_utf8_lossy(&content[s..e]).into_owned()),
                ));
                i = e;
            } else if content.get(i) == Some(&b'[') {
                let mut e = i;
                while e < content.len() && content[e] != b']' {
                    e += 1;
                }
                let inner = tokenize_content(&content[i + 1..e]);
                pairs.push((key, Operand::Array(inner)));
                i = e + 1;
            } else {
                let s = i;
                while i < content.len() && !content[i].is_ascii_whitespace() {
                    i += 1;
                }
                let n = core::str::from_utf8(&content[s..i])
                    .unwrap_or("0")
                    .parse::<f32>()
                    .unwrap_or(0.0);
                pairs.push((key, Operand::Num(n)));
            }
        } else {
            i += 1;
        }
    }
    // Data runs until whitespace + "EI" + delimiter. (Binary data
    // containing that sequence would end early — the classic
    // inline-image ambiguity; Length key, when present, wins.)
    let length = pairs.iter().find_map(|(k, v)| {
        if k == "L" || k == "Length" {
            if let Operand::Num(n) = v {
                return Some(*n as usize);
            }
        }
        None
    });
    if let Some(len) = length {
        let end = (i + len).min(content.len());
        let data = content[i..end].to_vec();
        // Skip to after EI.
        let mut j = end;
        while j + 1 < content.len() && &content[j..j + 2] != b"EI" {
            j += 1;
        }
        return (pairs, data, (j + 2).min(content.len()));
    }
    let mut j = i;
    while j + 2 < content.len() {
        if content[j].is_ascii_whitespace()
            && &content[j + 1..j + 3] == b"EI"
            && content
                .get(j + 3)
                .map(|c| c.is_ascii_whitespace() || matches!(c, b'/' | b'%' | b'['))
                .unwrap_or(true)
        {
            return (pairs, content[i..j].to_vec(), j + 3);
        }
        j += 1;
    }
    (pairs, content[i..].to_vec(), content.len())
}

#[derive(Clone, Copy)]
struct Matrix {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Matrix {
    fn identity() -> Self {
        Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 }
    }
    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
    /// self ∘ other (other applied first, PDF cm order:
    /// new CTM = matrix × old CTM).
    fn concat(&self, other: &Matrix) -> Matrix {
        Matrix {
            a: other.a * self.a + other.b * self.c,
            b: other.a * self.b + other.b * self.d,
            c: other.c * self.a + other.d * self.c,
            d: other.c * self.b + other.d * self.d,
            e: other.e * self.a + other.f * self.c + self.e,
            f: other.e * self.b + other.f * self.d + self.f,
        }
    }
    fn scale_factor(&self) -> f32 {
        // Average axis scale, for line widths / font size.
        let sx = crate::ai::math::sqrt_f32(self.a * self.a + self.b * self.b);
        let sy = crate::ai::math::sqrt_f32(self.c * self.c + self.d * self.d);
        (sx + sy) / 2.0
    }
}

#[derive(Clone)]
struct GState {
    ctm: Matrix,
    fill: u32,
    stroke: u32,
    line_width: f32,
    clip: Vec<bool>,
}

struct Renderer {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    stats: PdfRenderStats,
    fonts: Vec<(String, PdfFont)>,
    xobjects: Vec<(String, u32)>,
}

fn ceil_i32(v: f32) -> i32 {
    let t = v as i32;
    if v > t as f32 { t + 1 } else { t }
}

fn round_i32(v: f32) -> i32 {
    if v >= 0.0 {
        (v + 0.5) as i32
    } else {
        (v - 0.5) as i32
    }
}

impl Renderer {
    fn set_pixel(&mut self, x: i32, y: i32, color: u32, clip: &[bool]) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let idx = y as usize * self.width as usize + x as usize;
        if clip.get(idx).copied().unwrap_or(true) {
            self.pixels[idx] = color;
        }
    }

    /// Fill polygons (device coords) scanline by scanline.
    /// Returns the filled spans per row for clipping reuse.
    fn fill_path(
        &mut self,
        subpaths: &[Vec<(f32, f32)>],
        color: u32,
        even_odd: bool,
        clip: &[bool],
        paint: bool,
    ) -> Vec<(i32, i32, i32)> {
        // Edges: (x1, y1, x2, y2, winding direction)
        let mut edges: Vec<(f32, f32, f32, f32, i32)> = Vec::new();
        for sub in subpaths {
            if sub.len() < 2 {
                continue;
            }
            for w in sub.windows(2) {
                edges.push((w[0].0, w[0].1, w[1].0, w[1].1, 1));
            }
            let first = sub[0];
            let last = sub[sub.len() - 1];
            if first != last {
                edges.push((last.0, last.1, first.0, first.1, 1));
            }
        }
        let mut spans = Vec::new();
        for row in 0..self.height as i32 {
            let yc = row as f32 + 0.5;
            let mut hits: Vec<(f32, i32)> = Vec::new();
            for &(x1, y1, x2, y2, _) in &edges {
                if (y1 <= yc && y2 > yc) || (y2 <= yc && y1 > yc) {
                    let t = (yc - y1) / (y2 - y1);
                    let x = x1 + t * (x2 - x1);
                    let dir = if y2 > y1 { 1 } else { -1 };
                    hits.push((x, dir));
                }
            }
            if hits.len() < 2 {
                continue;
            }
            hits.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal));
            let mut winding = 0i32;
            let mut parity = false;
            for w in hits.windows(2) {
                winding += w[0].1;
                parity = !parity;
                let inside = if even_odd { parity } else { winding != 0 };
                if inside {
                    let x0 = ceil_i32(w[0].0);
                    let x1 = ceil_i32(w[1].0);
                    if x1 > x0 {
                        spans.push((row, x0, x1));
                        if paint {
                            for x in x0..x1 {
                                self.set_pixel(x, row, color, clip);
                            }
                        }
                    }
                }
            }
        }
        spans
    }

    fn stroke_path(
        &mut self,
        subpaths: &[Vec<(f32, f32)>],
        color: u32,
        width_px: f32,
        clip: &[bool],
    ) {
        let brush = (round_i32(width_px)).clamp(1, 15);
        let half = brush / 2;
        for sub in subpaths {
            for w in sub.windows(2) {
                let (x0, y0) = (w[0].0, w[0].1);
                let (x1, y1) = (w[1].0, w[1].1);
                let steps = ((x1 - x0).abs().max((y1 - y0).abs()) as i32).max(1);
                for s in 0..=steps {
                    let t = s as f32 / steps as f32;
                    let cx = (x0 + (x1 - x0) * t) as i32;
                    let cy = (y0 + (y1 - y0) * t) as i32;
                    for dy in -half..=(brush - 1 - half) {
                        for dx in -half..=(brush - 1 - half) {
                            self.set_pixel(cx + dx, cy + dy, color, clip);
                        }
                    }
                }
            }
        }
    }

    fn draw_text_run(
        &mut self,
        text: &str,
        x: f32,
        y_baseline: f32,
        font_px: f32,
        color: u32,
        font: &PdfFont,
        clip: &[bool],
    ) -> f32 {
        // Returns advance in device px. Glyphs are the desktop
        // 8x8 bitmaps scaled to the font size; bold double-
        // strikes, oblique shears. Advance is measured with the
        // proportional metrics so runs land where PDF expects
        // (approximately — embedded metrics differ).
        let scale = round_i32(font_px / 10.0).clamp(1, 8);
        let glyph_h = 8 * scale;
        let top = y_baseline as i32 - glyph_h + scale;
        let mut cx = x;
        for ch in text.chars() {
            let bitmap = crate::drivers::vesa::get_char_bitmap(ch);
            let strikes = if font.bold { 2 } else { 1 };
            for strike in 0..strikes {
                for row in 0..8i32 {
                    let bits = bitmap[row as usize];
                    if bits == 0 {
                        continue;
                    }
                    let shear = if font.oblique { (7 - row) * scale / 4 } else { 0 };
                    for col in 0..8i32 {
                        if bits & (1 << (7 - col)) != 0 {
                            for dy in 0..scale {
                                for dx in 0..scale {
                                    self.set_pixel(
                                        cx as i32 + strike + shear + col * scale + dx,
                                        top + row * scale + dy,
                                        color,
                                        clip,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            let advance = if font.monospace {
                font_px * 0.6
            } else {
                crate::drivers::vesa::prop_advance(ch) as f32 * scale as f32
            };
            cx += advance;
        }
        cx - x
    }
}

fn color_rgb(r: f32, g: f32, b: f32) -> u32 {
    let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u32;
    0xFF000000 | (c(r) << 16) | (c(g) << 8) | c(b)
}

fn color_cmyk(c: f32, m: f32, y: f32, k: f32) -> u32 {
    color_rgb(
        (1.0 - c.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0)),
        (1.0 - m.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0)),
        (1.0 - y.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0)),
    )
}

/// Decode an image XObject / inline image into RGBA pixels.
fn decode_pdf_image(
    dict: &[u8],
    stream: &[u8],
    filter: Option<&str>,
) -> Option<(u32, u32, Vec<u32>, bool)> {
    // (width, height, pixels, is_mask)
    let width = dict_get_number(dict, "Width")
        .or_else(|| dict_get_number(dict, "W"))? as u32;
    let height = dict_get_number(dict, "Height")
        .or_else(|| dict_get_number(dict, "H"))? as u32;
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return None;
    }
    if (width as usize).saturating_mul(height as usize) > 1_048_576 {
        return None;
    }
    if filter == Some("DCTDecode") {
        let img = crate::browser::image::decode_jpeg(stream).ok()?;
        return Some((img.width, img.height, img.pixels, false));
    }
    let bpc = dict_get_number(dict, "BitsPerComponent")
        .or_else(|| dict_get_number(dict, "BPC"))
        .unwrap_or(8.0) as u32;
    let is_mask = dict_get_bool(dict, "ImageMask") || dict_get_bool(dict, "IM");
    let cs_name = dict_get_name(dict, "ColorSpace")
        .or_else(|| dict_get_name(dict, "CS"))
        .unwrap_or_default();
    let components: usize = if is_mask {
        1
    } else {
        match cs_name.as_str() {
            "DeviceGray" | "G" => 1,
            "DeviceCMYK" => 4,
            _ => 3, // DeviceRGB / ICCBased(3) / default
        }
    };
    // Undo PNG predictors (DecodeParms / DP).
    let parms = dict_get_subdict(dict, "DecodeParms", &[])
        .or_else(|| dict_get_subdict(dict, "DP", &[]));
    let data: Vec<u8> = match &parms {
        Some(p) => {
            let predictor = dict_get_number(p, "Predictor").unwrap_or(1.0) as u32;
            if predictor >= 10 {
                let columns = dict_get_number(p, "Columns").unwrap_or(width as f32) as usize;
                let colors = dict_get_number(p, "Colors").unwrap_or(components as f32) as usize;
                let pbpc = dict_get_number(p, "BitsPerComponent").unwrap_or(bpc as f32) as usize;
                unpng_predictor(stream, columns, colors, pbpc)?
            } else {
                stream.to_vec()
            }
        }
        None => stream.to_vec(),
    };
    let npix = (width * height) as usize;
    let mut pixels = Vec::with_capacity(npix);
    if bpc == 8 {
        if data.len() < npix * components {
            return None;
        }
        for i in 0..npix {
            let px = &data[i * components..(i + 1) * components];
            pixels.push(match components {
                1 => color_rgb(px[0] as f32 / 255.0, px[0] as f32 / 255.0, px[0] as f32 / 255.0),
                4 => color_cmyk(
                    px[0] as f32 / 255.0,
                    px[1] as f32 / 255.0,
                    px[2] as f32 / 255.0,
                    px[3] as f32 / 255.0,
                ),
                _ => color_rgb(px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0),
            });
        }
    } else if bpc == 1 {
        // 1-bit: image mask or bilevel gray. Rows are byte-aligned.
        let row_bytes = (width as usize).div_ceil(8);
        if data.len() < row_bytes * height as usize {
            return None;
        }
        // Decode array [0 1] default: sample 0 paints (mask) /
        // black (gray); [1 0] inverts.
        let decode = dict_get_numbers(dict, "Decode");
        let invert = decode.first().copied().unwrap_or(0.0) == 1.0;
        for row in 0..height as usize {
            for col in 0..width as usize {
                let byte = data[row * row_bytes + col / 8];
                let bit = (byte >> (7 - (col % 8))) & 1;
                let on = (bit == 1) != invert;
                // For masks, pixel alpha encodes paint/no-paint;
                // for gray, black/white.
                pixels.push(if is_mask {
                    if on { 0xFF000000 } else { 0x00000000 }
                } else if on {
                    0xFFFFFFFF
                } else {
                    0xFF000000
                });
            }
        }
        return Some((width, height, pixels, is_mask));
    } else {
        return None; // 2/4/16 bpc: unsupported, counted by caller
    }
    Some((width, height, pixels, is_mask))
}

fn unpng_predictor(data: &[u8], columns: usize, colors: usize, bpc: usize) -> Option<Vec<u8>> {
    let row_bytes = (columns * colors * bpc).div_ceil(8);
    let bpp = (colors * bpc).div_ceil(8).max(1);
    if row_bytes == 0 || data.len() % (row_bytes + 1) != 0 {
        // Tolerate a truncated final row by flooring.
        if data.len() < row_bytes + 1 {
            return None;
        }
    }
    let rows = data.len() / (row_bytes + 1);
    let mut out = Vec::with_capacity(rows * row_bytes);
    let mut prev = alloc::vec![0u8; row_bytes];
    for r in 0..rows {
        let filter = data[r * (row_bytes + 1)];
        let row = &data[r * (row_bytes + 1) + 1..(r + 1) * (row_bytes + 1)];
        let mut cur = alloc::vec![0u8; row_bytes];
        for i in 0..row_bytes {
            let left = if i >= bpp { cur[i - bpp] } else { 0 };
            let up = prev[i];
            let up_left = if i >= bpp { prev[i - bpp] } else { 0 };
            cur[i] = match filter {
                0 => row[i],
                1 => row[i].wrapping_add(left),
                2 => row[i].wrapping_add(up),
                3 => row[i].wrapping_add(((left as u16 + up as u16) / 2) as u8),
                4 => {
                    let p = left as i32 + up as i32 - up_left as i32;
                    let pa = (p - left as i32).abs();
                    let pb = (p - up as i32).abs();
                    let pc = (p - up_left as i32).abs();
                    let pred = if pa <= pb && pa <= pc {
                        left
                    } else if pb <= pc {
                        up
                    } else {
                        up_left
                    };
                    row[i].wrapping_add(pred)
                }
                _ => return None,
            };
        }
        out.extend_from_slice(&cur);
        prev = cur;
    }
    Some(out)
}

/// Interpret one content stream into the renderer.
#[allow(clippy::too_many_arguments)]
fn interpret(
    r: &mut Renderer,
    objects: &[PdfObject],
    content: &[u8],
    page_ctm: Matrix,
    depth: u32,
) {
    let tokens = tokenize_content(content);
    let mut operands: Vec<Operand> = Vec::new();
    let mut gs = GState {
        ctm: page_ctm,
        fill: 0xFF000000,
        stroke: 0xFF000000,
        line_width: 1.0,
        clip: alloc::vec![true; (r.width * r.height) as usize],
    };
    let mut stack: Vec<GState> = Vec::new();
    let mut path: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut current: Option<(f32, f32)> = None; // user space
    let mut subpath_start: Option<(f32, f32)> = None;
    // Text state.
    let mut font_name = String::new();
    let mut font_size = 12.0f32;
    let mut text_pos = (0.0f32, 0.0f32); // user space baseline origin
    let mut line_pos = (0.0f32, 0.0f32);
    let mut leading = 0.0f32;
    let mut char_space = 0.0f32;
    let mut word_space = 0.0f32;

    let nums = |ops: &[Operand]| -> Vec<f32> {
        ops.iter()
            .filter_map(|o| match o {
                Operand::Num(n) => Some(*n),
                _ => None,
            })
            .collect()
    };

    for token in tokens {
        let Operand::Name(name) = &token else {
            operands.push(token);
            continue;
        };
        let Some(op) = name.strip_prefix("op:") else {
            operands.push(token);
            continue;
        };
        let op = String::from(op);
        let ns = nums(&operands);
        match op.as_str() {
            "q" => stack.push(gs.clone()),
            "Q" => {
                if let Some(prev) = stack.pop() {
                    gs = prev;
                }
            }
            "cm" if ns.len() >= 6 => {
                let m = Matrix {
                    a: ns[0], b: ns[1], c: ns[2], d: ns[3], e: ns[4], f: ns[5],
                };
                gs.ctm = gs.ctm.concat(&m);
            }
            "w" if !ns.is_empty() => gs.line_width = ns[0],
            "rg" if ns.len() >= 3 => gs.fill = color_rgb(ns[0], ns[1], ns[2]),
            "RG" if ns.len() >= 3 => gs.stroke = color_rgb(ns[0], ns[1], ns[2]),
            "g" if !ns.is_empty() => gs.fill = color_rgb(ns[0], ns[0], ns[0]),
            "G" if !ns.is_empty() => gs.stroke = color_rgb(ns[0], ns[0], ns[0]),
            "k" if ns.len() >= 4 => gs.fill = color_cmyk(ns[0], ns[1], ns[2], ns[3]),
            "K" if ns.len() >= 4 => gs.stroke = color_cmyk(ns[0], ns[1], ns[2], ns[3]),
            "sc" | "scn" => {
                gs.fill = match ns.len() {
                    1 => color_rgb(ns[0], ns[0], ns[0]),
                    3 => color_rgb(ns[0], ns[1], ns[2]),
                    4 => color_cmyk(ns[0], ns[1], ns[2], ns[3]),
                    _ => gs.fill,
                };
            }
            "SC" | "SCN" => {
                gs.stroke = match ns.len() {
                    1 => color_rgb(ns[0], ns[0], ns[0]),
                    3 => color_rgb(ns[0], ns[1], ns[2]),
                    4 => color_cmyk(ns[0], ns[1], ns[2], ns[3]),
                    _ => gs.stroke,
                };
            }
            "cs" | "CS" | "gs" | "ri" | "i" | "J" | "j" | "M" | "d" => {}
            "m" if ns.len() >= 2 => {
                current = Some((ns[0], ns[1]));
                subpath_start = current;
                path.push(alloc::vec![gs.ctm.point(ns[0], ns[1])]);
            }
            "l" if ns.len() >= 2 => {
                if path.is_empty() {
                    path.push(alloc::vec![gs.ctm.point(ns[0], ns[1])]);
                    subpath_start = Some((ns[0], ns[1]));
                } else if let Some(sub) = path.last_mut() {
                    sub.push(gs.ctm.point(ns[0], ns[1]));
                }
                current = Some((ns[0], ns[1]));
            }
            "c" if ns.len() >= 6 => {
                if let Some((x0, y0)) = current {
                    let mut prev = (x0, y0);
                    for step in 1..=16 {
                        let t = step as f32 / 16.0;
                        let mt = 1.0 - t;
                        let x = mt * mt * mt * x0
                            + 3.0 * mt * mt * t * ns[0]
                            + 3.0 * mt * t * t * ns[2]
                            + t * t * t * ns[4];
                        let y = mt * mt * mt * y0
                            + 3.0 * mt * mt * t * ns[1]
                            + 3.0 * mt * t * t * ns[3]
                            + t * t * t * ns[5];
                        if let Some(sub) = path.last_mut() {
                            sub.push(gs.ctm.point(x, y));
                        }
                        prev = (x, y);
                    }
                    current = Some(prev);
                }
            }
            "v" if ns.len() >= 4 => {
                if let Some((x0, y0)) = current {
                    let full = [x0, y0, ns[0], ns[1], ns[2], ns[3]];
                    // Reuse cubic path by recursion through operands:
                    let mut prev = (x0, y0);
                    for step in 1..=16 {
                        let t = step as f32 / 16.0;
                        let mt = 1.0 - t;
                        let x = mt * mt * mt * full[0]
                            + 3.0 * mt * mt * t * full[0]
                            + 3.0 * mt * t * t * full[2]
                            + t * t * t * full[4];
                        let y = mt * mt * mt * full[1]
                            + 3.0 * mt * mt * t * full[1]
                            + 3.0 * mt * t * t * full[3]
                            + t * t * t * full[5];
                        if let Some(sub) = path.last_mut() {
                            sub.push(gs.ctm.point(x, y));
                        }
                        prev = (x, y);
                    }
                    current = Some(prev);
                }
            }
            "y" if ns.len() >= 4 => {
                if let Some((x0, y0)) = current {
                    let mut prev = (x0, y0);
                    for step in 1..=16 {
                        let t = step as f32 / 16.0;
                        let mt = 1.0 - t;
                        let x = mt * mt * mt * x0
                            + 3.0 * mt * mt * t * ns[0]
                            + 3.0 * mt * t * t * ns[2]
                            + t * t * t * ns[2];
                        let y = mt * mt * mt * y0
                            + 3.0 * mt * mt * t * ns[1]
                            + 3.0 * mt * t * t * ns[3]
                            + t * t * t * ns[3];
                        if let Some(sub) = path.last_mut() {
                            sub.push(gs.ctm.point(x, y));
                        }
                        prev = (x, y);
                    }
                    current = Some(prev);
                }
            }
            "h" => {
                if let (Some(start), Some(sub)) = (subpath_start, path.last_mut()) {
                    sub.push(gs.ctm.point(start.0, start.1));
                    current = Some(start);
                }
            }
            "re" if ns.len() >= 4 => {
                let (x, y, w, h) = (ns[0], ns[1], ns[2], ns[3]);
                path.push(alloc::vec![
                    gs.ctm.point(x, y),
                    gs.ctm.point(x + w, y),
                    gs.ctm.point(x + w, y + h),
                    gs.ctm.point(x, y + h),
                    gs.ctm.point(x, y),
                ]);
                current = Some((x, y));
                subpath_start = Some((x, y));
            }
            "S" | "s" => {
                if op == "s" {
                    if let (Some(start), Some(sub)) = (subpath_start, path.last_mut()) {
                        sub.push(gs.ctm.point(start.0, start.1));
                    }
                }
                let width_px = gs.line_width * gs.ctm.scale_factor();
                r.stroke_path(&path, gs.stroke, width_px, &gs.clip);
                r.stats.paths_stroked += 1;
                path.clear();
            }
            "f" | "F" | "f*" => {
                r.fill_path(&path, gs.fill, op == "f*", &gs.clip, true);
                r.stats.paths_filled += 1;
                path.clear();
            }
            "B" | "B*" | "b" | "b*" => {
                if op.starts_with('b') {
                    if let (Some(start), Some(sub)) = (subpath_start, path.last_mut()) {
                        sub.push(gs.ctm.point(start.0, start.1));
                    }
                }
                r.fill_path(&path, gs.fill, op.ends_with('*'), &gs.clip, true);
                let width_px = gs.line_width * gs.ctm.scale_factor();
                r.stroke_path(&path, gs.stroke, width_px, &gs.clip);
                r.stats.paths_filled += 1;
                r.stats.paths_stroked += 1;
                path.clear();
            }
            "n" => path.clear(),
            "W" | "W*" => {
                // Clip: intersect current clip with path interior.
                // The path stays for the following painting op.
                let spans = r.fill_path(&path, 0, op == "W*", &gs.clip, false);
                let mut new_clip = alloc::vec![false; gs.clip.len()];
                for (row, x0, x1) in spans {
                    for x in x0.max(0)..x1.min(r.width as i32) {
                        let idx = row as usize * r.width as usize + x as usize;
                        if gs.clip.get(idx).copied().unwrap_or(false) {
                            new_clip[idx] = true;
                        }
                    }
                }
                gs.clip = new_clip;
            }
            "BT" => {
                text_pos = (0.0, 0.0);
                line_pos = (0.0, 0.0);
            }
            "ET" => {}
            "Tf" => {
                if let Some(Operand::Name(n)) = operands.first() {
                    font_name = n.clone();
                }
                if let Some(sz) = ns.last() {
                    font_size = *sz;
                }
            }
            "Td" | "TD" if ns.len() >= 2 => {
                line_pos = (line_pos.0 + ns[0], line_pos.1 + ns[1]);
                text_pos = line_pos;
                if op == "TD" {
                    leading = -ns[1];
                }
            }
            "Tm" if ns.len() >= 6 => {
                text_pos = (ns[4], ns[5]);
                line_pos = text_pos;
            }
            "T*" => {
                line_pos.1 -= leading;
                text_pos = line_pos;
            }
            "TL" if !ns.is_empty() => leading = ns[0],
            "Tc" if !ns.is_empty() => char_space = ns[0],
            "Tw" if !ns.is_empty() => word_space = ns[0],
            "Tz" | "Tr" | "Ts" => {}
            "Tj" | "'" | "\"" => {
                if op != "Tj" {
                    line_pos.1 -= leading;
                    text_pos = line_pos;
                }
                if let Some(Operand::Str(bytes)) =
                    operands.iter().rev().find(|o| matches!(o, Operand::Str(_)))
                {
                    let bytes = bytes.clone();
                    text_pos.0 += draw_pdf_string(
                        r, &bytes, &font_name, font_size, text_pos, &gs,
                        char_space, word_space,
                    );
                }
            }
            "TJ" => {
                if let Some(Operand::Array(items)) = operands.first() {
                    let items = items.clone();
                    for item in items {
                        match item {
                            Operand::Str(bytes) => {
                                text_pos.0 += draw_pdf_string(
                                    r, &bytes, &font_name, font_size, text_pos,
                                    &gs, char_space, word_space,
                                );
                            }
                            Operand::Num(kern) => {
                                text_pos.0 -= kern / 1000.0 * font_size;
                            }
                            _ => {}
                        }
                    }
                }
            }
            "Do" => {
                if let Some(Operand::Name(n)) = operands.first() {
                    let name = n.clone();
                    do_xobject(r, objects, &name, &gs, depth);
                }
            }
            "EI" => {
                if let Some(Operand::InlineImage(pairs, data)) = operands
                    .iter()
                    .find(|o| matches!(o, Operand::InlineImage(_, _)))
                {
                    let (pairs, data) = (pairs.clone(), data.clone());
                    draw_inline_image(r, &pairs, &data, &gs);
                }
            }
            "BMC" | "BDC" | "EMC" | "BX" | "EX" | "MP" | "DP" => {}
            _ => {
                r.stats.unsupported_ops += 1;
            }
        }
        operands.clear();
    }
}

/// Draw one PDF string at user-space `pos`; returns x advance in
/// user-space units.
#[allow(clippy::too_many_arguments)]
fn draw_pdf_string(
    r: &mut Renderer,
    bytes: &[u8],
    font_name: &str,
    font_size: f32,
    pos: (f32, f32),
    gs: &GState,
    char_space: f32,
    word_space: f32,
) -> f32 {
    let font = r
        .fonts
        .iter()
        .find(|(n, _)| n == font_name)
        .map(|(_, f)| f.clone())
        .unwrap_or_default();
    if !font.base_font.is_empty() && !r.stats.fonts.contains(&font.base_font) {
        r.stats.fonts.push(font.base_font.clone());
    }
    // Decode codes -> text + per-code advance (glyph space).
    let mut text = String::new();
    let mut advance_glyph = 0.0f32;
    let mut i = 0usize;
    while i < bytes.len() {
        let (code, step) = if font.two_byte && i + 1 < bytes.len() {
            (((bytes[i] as u32) << 8) | bytes[i + 1] as u32, 2)
        } else {
            (bytes[i] as u32, 1)
        };
        i += step;
        let mapped = font
            .to_unicode
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, s)| s.clone());
        match mapped {
            Some(s) => text.push_str(&s),
            None if !font.two_byte => text.push(winansi_char(code as u8)),
            None => text.push(' '),
        }
        let w = if code >= font.first_char
            && ((code - font.first_char) as usize) < font.widths.len()
        {
            font.widths[(code - font.first_char) as usize]
        } else if font.monospace {
            600.0
        } else {
            500.0
        };
        advance_glyph += w;
        advance_glyph += char_space * 1000.0 / font_size.max(1.0);
        if code == 32 {
            advance_glyph += word_space * 1000.0 / font_size.max(1.0);
        }
    }
    let (dx, dy) = gs.ctm.point(pos.0, pos.1);
    let font_px = font_size * gs.ctm.scale_factor();
    r.draw_text_run(&text, dx, dy, font_px, gs.fill, &font, &gs.clip);
    r.stats.text_runs += 1;
    advance_glyph / 1000.0 * font_size
}

fn draw_image_pixels(
    r: &mut Renderer,
    img: (u32, u32, Vec<u32>, bool),
    gs: &GState,
) {
    let (iw, ih, pixels, is_mask) = img;
    // Unit square transformed by CTM; inverse-map each dest
    // pixel in the bounding box (handles rotation/skew).
    let corners = [
        gs.ctm.point(0.0, 0.0),
        gs.ctm.point(1.0, 0.0),
        gs.ctm.point(0.0, 1.0),
        gs.ctm.point(1.0, 1.0),
    ];
    let min_x = corners.iter().map(|c| c.0).fold(f32::MAX, f32::min) as i32 - 1;
    let max_x = corners.iter().map(|c| c.0).fold(f32::MIN, f32::max) as i32 + 1;
    let min_y = corners.iter().map(|c| c.1).fold(f32::MAX, f32::min) as i32 - 1;
    let max_y = corners.iter().map(|c| c.1).fold(f32::MIN, f32::max) as i32 + 1;
    let det = gs.ctm.a * gs.ctm.d - gs.ctm.b * gs.ctm.c;
    if det.abs() < 1e-9 {
        return;
    }
    for py in min_y.max(0)..max_y.min(r.height as i32) {
        for px in min_x.max(0)..max_x.min(r.width as i32) {
            let x = px as f32 + 0.5 - gs.ctm.e;
            let y = py as f32 + 0.5 - gs.ctm.f;
            let u = (gs.ctm.d * x - gs.ctm.c * y) / det;
            let v = (-gs.ctm.b * x + gs.ctm.a * y) / det;
            if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                continue;
            }
            // Image data row 0 is the TOP; PDF image space v=1
            // is the top.
            let sx = ((u * iw as f32) as u32).min(iw - 1);
            let sy = (((1.0 - v) * ih as f32) as u32).min(ih - 1);
            let src = pixels[(sy * iw + sx) as usize];
            if is_mask {
                if src >> 24 != 0 {
                    r.set_pixel(px, py, gs.fill, &gs.clip);
                }
            } else {
                r.set_pixel(px, py, src, &gs.clip);
            }
        }
    }
    r.stats.images += 1;
}

fn do_xobject(
    r: &mut Renderer,
    objects: &[PdfObject],
    name: &str,
    gs: &GState,
    depth: u32,
) {
    let Some((_, id)) = r.xobjects.iter().find(|(n, _)| n == name) else {
        r.stats.unsupported_ops += 1;
        return;
    };
    let Some(obj) = obj_by_id(objects, *id) else {
        r.stats.unsupported_ops += 1;
        return;
    };
    let subtype = dict_get_name(&obj.dict, "Subtype").unwrap_or_default();
    match subtype.as_str() {
        "Image" => match (&obj.stream, decode_pdf_image(
            &obj.dict,
            obj.stream.as_deref().unwrap_or(&[]),
            obj.filter.as_deref(),
        )) {
            (Some(_), Some(img)) => draw_image_pixels(r, img, gs),
            _ => r.stats.unsupported_ops += 1,
        },
        "Form" => {
            if depth >= 4 {
                r.stats.unsupported_ops += 1;
                return;
            }
            if let Some(stream) = &obj.stream {
                let m = dict_get_numbers(&obj.dict, "Matrix");
                let form_matrix = if m.len() >= 6 {
                    Matrix { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] }
                } else {
                    Matrix::identity()
                };
                let stream = stream.clone();
                interpret(r, objects, &stream, gs.ctm.concat(&form_matrix), depth + 1);
            }
        }
        _ => r.stats.unsupported_ops += 1,
    }
}

fn draw_inline_image(
    r: &mut Renderer,
    pairs: &[(String, Operand)],
    data: &[u8],
    gs: &GState,
) {
    // Rebuild a dict from the abbreviated pairs for the shared
    // image decoder.
    let mut dict = Vec::new();
    let mut filter: Option<String> = None;
    for (k, v) in pairs {
        match v {
            Operand::Num(n) => dict.extend_from_slice(format!("/{} {} ", k, n).as_bytes()),
            Operand::Name(n) => {
                if k == "F" || k == "Filter" {
                    filter = Some(match n.as_str() {
                        "Fl" => String::from("FlateDecode"),
                        "DCT" => String::from("DCTDecode"),
                        other => String::from(other),
                    });
                }
                dict.extend_from_slice(format!("/{} /{} ", k, n).as_bytes());
            }
            Operand::Array(items) => {
                dict.extend_from_slice(format!("/{} [", k).as_bytes());
                for item in items {
                    if let Operand::Name(n) = item {
                        if k == "F" || k == "Filter" {
                            filter = Some(match n.as_str() {
                                "Fl" => String::from("FlateDecode"),
                                "DCT" => String::from("DCTDecode"),
                                other => String::from(other),
                            });
                        }
                        dict.extend_from_slice(format!("/{} ", n).as_bytes());
                    }
                }
                dict.extend_from_slice(b"] ");
            }
            _ => {}
        }
    }
    let decoded: Option<Vec<u8>> = match filter.as_deref() {
        Some("FlateDecode") => crate::browser::image::unzlib(data, MAX_STREAM_OUT)
            .ok()
            .or_else(|| crate::browser::image::inflate(data, MAX_STREAM_OUT).ok()),
        _ => Some(data.to_vec()),
    };
    match decoded.and_then(|d| decode_pdf_image(&dict, &d, filter.as_deref())) {
        Some(img) => draw_image_pixels(r, img, gs),
        None => r.stats.unsupported_ops += 1,
    }
}

/// Render one page (0-based, file order) into a pixel buffer
/// fitting max_w x max_h, preserving aspect.
pub fn render_page(
    data: &[u8],
    page_index: usize,
    max_w: u32,
    max_h: u32,
) -> Result<PdfRaster, &'static str> {
    if data.len() > PDF_MAX_BYTES {
        return Err("pdf: file too large");
    }
    if !data.starts_with(b"%PDF-") {
        return Err("pdf: missing %PDF- header");
    }
    let objects = parse_objects(data);
    let pages: Vec<&PdfObject> = objects
        .iter()
        .filter(|o| {
            dict_get_name(&o.dict, "Type").as_deref() == Some("Page")
        })
        .collect();
    let page = pages
        .get(page_index)
        .ok_or("pdf: no such page (no /Type /Page objects?)")?;
    let mediabox = {
        let crop = dict_get_numbers(&page.dict, "CropBox");
        if crop.len() >= 4 {
            crop
        } else {
            let media = dict_get_numbers(&page.dict, "MediaBox");
            if media.len() >= 4 {
                media
            } else {
                alloc::vec![0.0, 0.0, 612.0, 792.0]
            }
        }
    };
    let (x0, y0, x1, y1) = (mediabox[0], mediabox[1], mediabox[2], mediabox[3]);
    let page_w = (x1 - x0).abs().max(1.0);
    let page_h = (y1 - y0).abs().max(1.0);
    let scale = (max_w as f32 / page_w).min(max_h as f32 / page_h);
    let width = ((page_w * scale) as u32).clamp(1, max_w.max(1));
    let height = ((page_h * scale) as u32).clamp(1, max_h.max(1));

    // Resources: page, else parent Pages node.
    let resources = dict_get_subdict(&page.dict, "Resources", &objects).or_else(|| {
        let parent_id = dict_get_ref(&page.dict, "Parent")?;
        let parent = obj_by_id(&objects, parent_id)?;
        dict_get_subdict(&parent.dict, "Resources", &objects)
    });
    let mut fonts: Vec<(String, PdfFont)> = Vec::new();
    let mut xobjects: Vec<(String, u32)> = Vec::new();
    if let Some(res) = &resources {
        if let Some(font_dict) = dict_get_subdict(res, "Font", &objects) {
            for (name, id) in dict_name_refs(&font_dict) {
                if let Some(obj) = obj_by_id(&objects, id) {
                    fonts.push((name, parse_font(obj, &objects)));
                }
            }
        }
        if let Some(xo_dict) = dict_get_subdict(res, "XObject", &objects) {
            xobjects = dict_name_refs(&xo_dict);
        }
    }

    // Contents: single ref or array of refs.
    let mut content: Vec<u8> = Vec::new();
    if let Some(id) = dict_get_ref(&page.dict, "Contents") {
        if let Some(obj) = obj_by_id(&objects, id) {
            if let Some(stream) = &obj.stream {
                content.extend_from_slice(stream);
            }
        }
    } else if let Some(text) = dict_get_array_text(&page.dict, "Contents") {
        let nums: Vec<u32> = text
            .split_whitespace()
            .filter_map(|p| p.parse::<u32>().ok())
            .collect();
        // Triples "id gen R": ids are every third number.
        for chunk in nums.chunks(3) {
            if let Some(obj) = obj_by_id(&objects, chunk[0]) {
                if let Some(stream) = &obj.stream {
                    content.extend_from_slice(stream);
                    content.push(b'\n');
                }
            }
        }
    }
    if content.is_empty() {
        return Err("pdf: page has no decodable content stream");
    }

    let mut renderer = Renderer {
        width,
        height,
        pixels: alloc::vec![0xFFFFFFFF; (width * height) as usize],
        stats: PdfRenderStats::default(),
        fonts,
        xobjects,
    };
    // PDF user space: origin bottom-left, y up. Device: y down.
    let page_ctm = Matrix {
        a: scale,
        b: 0.0,
        c: 0.0,
        d: -scale,
        e: -x0 * scale,
        f: height as f32 + y0 * scale,
    };
    interpret(&mut renderer, &objects, &content, page_ctm, 0);
    Ok(PdfRaster {
        width,
        height,
        pixels: renderer.pixels,
        stats: renderer.stats,
    })
}

/// Render page 0 to the framebuffer (vector rendering; the
/// caller falls back to text layout on Err).
pub fn render_page_to_framebuffer(data: &[u8]) -> Result<PdfRenderStats, &'static str> {
    let (fb_w, fb_h) = {
        let driver = crate::drivers::vesa::driver().lock();
        if !driver.is_initialized() {
            return Err("pdf: framebuffer not initialized");
        }
        let info = *driver.info();
        (info.width, info.height)
    };
    let raster = render_page(data, 0, fb_w, fb_h)?;
    let mut driver = crate::drivers::vesa::driver().lock();
    driver.begin_frame();
    driver.clear(if super::high_contrast() {
        0xFF000000
    } else {
        0xFF404040
    });
    let dx = ((fb_w - raster.width) / 2) as i32;
    let dy = ((fb_h - raster.height) / 2) as i32;
    driver.blit(&raster.pixels, dx.max(0) as u32, dy.max(0) as u32, raster.width, raster.height);
    driver.present();
    Ok(raster.stats)
}
