//! Image decoding (Stage 72, browser leftovers): DEFLATE inflate,
//! PNG and baseline JPEG, from scratch, no external crates.
//! Stage 73 adds gzip/deflate body decoding (for HTTP
//! Content-Encoding, reusing the PNG inflate) and progressive
//! JPEG (SOF2: spectral selection + successive approximation).
//!
//! Decoded form is `Image { width, height, pixels, .. }` with pixels
//! as 0xAARRGGBB u32s, matching the render framebuffer.
//!
//! PNG: colour types 0 (grey), 2 (RGB), 3 (palette), 4
//! (grey+alpha), 6 (RGBA); bit depths 1/2/4/8/16 as the spec
//! allows per type; all five row filters; Adam7 interlace;
//! PLTE + tRNS. CRCs are not verified.
//!
//! JPEG: baseline (SOF0), extended sequential (SOF1) and
//! progressive (SOF2) Huffman DCT, 1-component grey and
//! 3-component YCbCr, arbitrary sampling factors up to 4x4 per
//! component (covers 4:4:4, 4:2:2, 4:2:0, 4:1:1), restart
//! markers, 8-bit samples. Progressive scans may use spectral
//! selection (Ss/Se) and successive approximation (Ah/Al, DC
//! and AC first + refinement scans, EOB runs). Arithmetic
//! coding, lossless, 12-bit and 4-component (CMYK/YCCK) are
//! rejected with an error, so the caller falls back to alt
//! text rather than rendering garbage.
//!
//! Caps (heap): each dimension <= 4096, <= 1,048,576 pixels.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub struct Image {
    pub width: u32,
    pub height: u32,
    /// 0xAARRGGBB, row-major, width*height entries.
    pub pixels: Vec<u32>,
    /// Intrinsic dimensions/ratio for vector images (SVG):
    /// each may be absent independently. None across the board
    /// means a raster image whose intrinsic size is width x
    /// height with that ratio.
    pub intrinsic_width: Option<f32>,
    pub intrinsic_height: Option<f32>,
    pub intrinsic_ratio: Option<f32>,
    /// SVG image with a viewBox and preserveAspectRatio
    /// meet (the default): painting into a box of a
    /// different ratio letterboxes instead of stretching.
    pub svg_meet: bool,
}

impl core::fmt::Debug for Image {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Image({}x{})", self.width, self.height)
    }
}

const MAX_DIM: u32 = 4096;
const MAX_PIXELS: usize = 1_048_576;

pub(crate) fn check_dims(w: u32, h: u32) -> Result<(), &'static str> {
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
        return Err("image dimensions out of range");
    }
    if (w as usize).saturating_mul(h as usize) > MAX_PIXELS {
        return Err("image too large");
    }
    Ok(())
}

/// One composited animation frame (full canvas) and how
/// long it shows.
pub struct AnimFrame {
    pub image: Image,
    pub duration_ms: u32,
}

/// A decoded GIF/WebP animation: every frame composited
/// onto the canvas, with per-frame durations and the loop
/// count (0 = loop forever).
pub struct Animation {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<AnimFrame>,
    pub loop_count: u32,
}

/// Animation caps (heap): at most 128 frames and 4M
/// composited pixels in total; longer animations are
/// truncated to the frames that fit.
const MAX_ANIM_FRAMES: usize = 128;
const MAX_ANIM_PIXELS: usize = 4_194_304;

/// Decode an animated GIF or WebP to all of its composited
/// frames. Returns None for still images (including
/// single-frame GIF/WebP) and undecodable data; the caller
/// falls back to `decode` for the still/first frame.
pub fn decode_animation(data: &[u8]) -> Option<Animation> {
    if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        let (w, h, frames, loop_count) = parse_gif(data).ok()?;
        if frames.len() < 2 {
            return None;
        }
        Some(Animation {
            width: w,
            height: h,
            frames: frames
                .into_iter()
                .map(|(pixels, duration_ms)| AnimFrame {
                    image: Image { width: w, height: h, pixels, intrinsic_width: None, intrinsic_height: None, intrinsic_ratio: None, svg_meet: false },
                    duration_ms,
                })
                .collect(),
            loop_count,
        })
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        parse_webp(data).ok()?.1
    } else {
        None
    }
}

fn is_svg(data: &[u8]) -> bool {
    // Optional BOM / whitespace / XML prolog / doctype / comments
    // before the <svg root.
    let mut rest = data;
    if rest.starts_with(&[0xEF, 0xBB, 0xBF]) {
        rest = &rest[3..];
    }
    loop {
        while rest.first().map(|b| b.is_ascii_whitespace())
            .unwrap_or(false)
        {
            rest = &rest[1..];
        }
        if rest.starts_with(b"<?") {
            match rest.windows(2).position(|w| w == b"?>") {
                Some(i) => rest = &rest[i + 2..],
                None => return false,
            }
        } else if rest.starts_with(b"<!--") {
            match rest.windows(3).position(|w| w == b"-->") {
                Some(i) => rest = &rest[i + 3..],
                None => return false,
            }
        } else if rest.starts_with(b"<!") {
            match rest.iter().position(|b| *b == b'>') {
                Some(i) => rest = &rest[i + 1..],
                None => return false,
            }
        } else {
            break;
        }
    }
    rest.starts_with(b"<svg")
        && rest.get(4).map(|b| b.is_ascii_whitespace()
            || *b == b'>' || *b == b'/').unwrap_or(false)
}

/// Decode PNG, JPEG, GIF, WebP or SVG by magic bytes.
pub fn decode(data: &[u8]) -> Result<Image, &'static str> {
    if data.len() >= 8 && &data[..8] == b"\x89PNG\r\n\x1a\n" {
        decode_png(data)
    } else if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        decode_jpeg(data)
    } else if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        decode_gif(data)
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        decode_webp(data)
    } else if is_svg(data) {
        decode_svg(data)
    } else {
        Err("unsupported image format (not PNG/JPEG/GIF/WebP/SVG)")
    }
}

// ================= DEFLATE inflate (RFC 1951) =================

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // byte position
    bit: u32,   // bit position within byte (LSB first)
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, bit: 0 }
    }
    fn bits(&mut self, n: u32) -> Result<u32, &'static str> {
        let mut v = 0u32;
        for i in 0..n {
            if self.pos >= self.data.len() {
                return Err("inflate: truncated");
            }
            let b = (self.data[self.pos] >> self.bit) & 1;
            v |= (b as u32) << i;
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.pos += 1;
            }
        }
        Ok(v)
    }
    fn align_byte(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.pos += 1;
        }
    }
}

/// Canonical Huffman decoder (puff-style counts + symbols).
struct Huffman {
    counts: [u16; 16], // number of codes of each length (1..=15)
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, &'static str> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if l > 15 {
                return Err("inflate: bad code length");
            }
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        // Offsets into symbols per length.
        let mut offsets = [0u16; 16];
        for i in 1..15 {
            offsets[i + 1] = offsets[i] + counts[i];
        }
        let total: usize = counts.iter().map(|&c| c as usize).sum();
        let mut symbols = vec![0u16; total];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offsets[l as usize] as usize] = sym as u16;
                offsets[l as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader) -> Result<u16, &'static str> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..16 {
            code |= br.bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("inflate: bad huffman code")
    }
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258,
];
const LENGTH_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
    13, 13,
];
const CLEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Raw DEFLATE stream -> bytes, capped at `max_out`.
pub fn inflate(data: &[u8], max_out: usize) -> Result<Vec<u8>, &'static str> {
    Ok(inflate_consumed(data, max_out)?.0)
}

/// As `inflate`, also returning the number of input bytes the
/// DEFLATE stream occupied (rounded up to a byte boundary) —
/// gzip needs it to find its CRC32/ISIZE trailer and any
/// following member.
fn inflate_consumed(
    data: &[u8],
    max_out: usize,
) -> Result<(Vec<u8>, usize), &'static str> {
    let mut br = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let bfinal = br.bits(1)?;
        let btype = br.bits(2)?;
        match btype {
            0 => {
                // Stored.
                br.align_byte();
                if br.pos + 4 > data.len() {
                    return Err("inflate: truncated stored block");
                }
                let len = u16::from_le_bytes([data[br.pos], data[br.pos + 1]]) as usize;
                let nlen = u16::from_le_bytes([data[br.pos + 2], data[br.pos + 3]]) as usize;
                if len != (!nlen & 0xFFFF) {
                    return Err("inflate: stored LEN/NLEN mismatch");
                }
                br.pos += 4;
                if br.pos + len > data.len() || out.len() + len > max_out {
                    return Err("inflate: stored block overflow");
                }
                out.extend_from_slice(&data[br.pos..br.pos + len]);
                br.pos += len;
            }
            1 | 2 => {
                let (lit, dist) = if btype == 1 {
                    let mut lit_lengths = [0u8; 288];
                    for (i, l) in lit_lengths.iter_mut().enumerate() {
                        *l = match i {
                            0..=143 => 8,
                            144..=255 => 9,
                            256..=279 => 7,
                            _ => 8,
                        };
                    }
                    (Huffman::new(&lit_lengths)?, Huffman::new(&[5u8; 30])?)
                } else {
                    let hlit = br.bits(5)? as usize + 257;
                    let hdist = br.bits(5)? as usize + 1;
                    let hclen = br.bits(4)? as usize + 4;
                    if hlit > 288 || hdist > 32 {
                        return Err("inflate: bad dynamic table size");
                    }
                    let mut clen_lengths = [0u8; 19];
                    for i in 0..hclen {
                        clen_lengths[CLEN_ORDER[i]] = br.bits(3)? as u8;
                    }
                    let clen = Huffman::new(&clen_lengths)?;
                    let mut lengths = vec![0u8; hlit + hdist];
                    let mut i = 0;
                    while i < lengths.len() {
                        let sym = clen.decode(&mut br)?;
                        match sym {
                            0..=15 => {
                                lengths[i] = sym as u8;
                                i += 1;
                            }
                            16 => {
                                if i == 0 {
                                    return Err("inflate: repeat with no previous");
                                }
                                let prev = lengths[i - 1];
                                let rep = 3 + br.bits(2)? as usize;
                                if i + rep > lengths.len() {
                                    return Err("inflate: repeat overflow");
                                }
                                for _ in 0..rep {
                                    lengths[i] = prev;
                                    i += 1;
                                }
                            }
                            17 => {
                                let rep = 3 + br.bits(3)? as usize;
                                if i + rep > lengths.len() {
                                    return Err("inflate: repeat overflow");
                                }
                                i += rep; // already zero
                            }
                            18 => {
                                let rep = 11 + br.bits(7)? as usize;
                                if i + rep > lengths.len() {
                                    return Err("inflate: repeat overflow");
                                }
                                i += rep;
                            }
                            _ => return Err("inflate: bad code-length symbol"),
                        }
                    }
                    (
                        Huffman::new(&lengths[..hlit])?,
                        Huffman::new(&lengths[hlit..])?,
                    )
                };
                loop {
                    let sym = lit.decode(&mut br)?;
                    match sym {
                        0..=255 => {
                            if out.len() + 1 > max_out {
                                return Err("inflate: output too large");
                            }
                            out.push(sym as u8);
                        }
                        256 => break,
                        257..=285 => {
                            let idx = (sym - 257) as usize;
                            if idx >= 29 {
                                return Err("inflate: bad length symbol");
                            }
                            let length = LENGTH_BASE[idx] as usize
                                + br.bits(LENGTH_EXTRA[idx])? as usize;
                            let dsym = dist.decode(&mut br)? as usize;
                            if dsym >= 30 {
                                return Err("inflate: bad distance symbol");
                            }
                            let distance =
                                DIST_BASE[dsym] as usize + br.bits(DIST_EXTRA[dsym])? as usize;
                            if distance > out.len() {
                                return Err("inflate: distance too far back");
                            }
                            if out.len() + length > max_out {
                                return Err("inflate: output too large");
                            }
                            let start = out.len() - distance;
                            for k in 0..length {
                                let b = out[start + k];
                                out.push(b);
                            }
                        }
                        _ => return Err("inflate: bad literal/length symbol"),
                    }
                }
            }
            _ => return Err("inflate: reserved block type"),
        }
        if bfinal == 1 {
            break;
        }
    }
    let consumed = br.pos + if br.bit > 0 { 1 } else { 0 };
    Ok((out, consumed))
}

/// zlib stream (RFC 1950): 2-byte header, DEFLATE, Adler-32
/// (not verified).
pub fn unzlib(data: &[u8], max_out: usize) -> Result<Vec<u8>, &'static str> {
    if data.len() < 2 {
        return Err("zlib: truncated");
    }
    let cmf = data[0];
    if cmf & 0x0F != 8 {
        return Err("zlib: not deflate");
    }
    if (data[0] as u32 * 256 + data[1] as u32) % 31 != 0 {
        return Err("zlib: bad header check");
    }
    if data[1] & 0x20 != 0 {
        return Err("zlib: preset dictionary unsupported");
    }
    inflate(&data[2..], max_out)
}

/// CRC-32 (IEEE, as used by gzip) of `data`.
fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *entry = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// gzip stream (RFC 1952) -> bytes, capped at `max_out`
/// (Stage 73, for HTTP `Content-Encoding: gzip`). Handles the
/// optional FEXTRA/FNAME/FCOMMENT/FHCRC header fields and
/// multi-member streams; each member's CRC32 and ISIZE are
/// verified, so a corrupt body is an error rather than garbage
/// handed to the HTML parser. Trailing zero padding after the
/// last member is tolerated.
pub fn gunzip(data: &[u8], max_out: usize) -> Result<Vec<u8>, &'static str> {
    let mut out: Vec<u8> = Vec::new();
    let mut pos = 0usize;
    loop {
        // Header: ID1 ID2 CM FLG MTIME(4) XFL OS.
        if pos + 10 > data.len() {
            return Err("gzip: truncated header");
        }
        if data[pos] != 0x1F || data[pos + 1] != 0x8B {
            return Err("gzip: bad magic");
        }
        if data[pos + 2] != 8 {
            return Err("gzip: not deflate");
        }
        let flg = data[pos + 3];
        if flg & 0xE0 != 0 {
            return Err("gzip: reserved flag bits set");
        }
        let header_start = pos;
        pos += 10;
        if flg & 0x04 != 0 {
            // FEXTRA: XLEN (LE16) + XLEN bytes.
            if pos + 2 > data.len() {
                return Err("gzip: truncated FEXTRA");
            }
            let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
            pos += 2;
            if pos + xlen > data.len() {
                return Err("gzip: truncated FEXTRA");
            }
            pos += xlen;
        }
        for flag in [0x08u8, 0x10] {
            // FNAME, then FCOMMENT: zero-terminated.
            if flg & flag != 0 {
                while pos < data.len() && data[pos] != 0 {
                    pos += 1;
                }
                if pos >= data.len() {
                    return Err("gzip: unterminated name/comment");
                }
                pos += 1; // the NUL
            }
        }
        if flg & 0x02 != 0 {
            // FHCRC: low 16 bits of the header CRC32.
            if pos + 2 > data.len() {
                return Err("gzip: truncated FHCRC");
            }
            let want = u16::from_le_bytes([data[pos], data[pos + 1]]);
            if crc32(&data[header_start..pos]) as u16 != want {
                return Err("gzip: header CRC mismatch");
            }
            pos += 2;
        }
        if out.len() > max_out {
            return Err("gzip: output too large");
        }
        let (member, consumed) = inflate_consumed(&data[pos..], max_out - out.len())?;
        pos += consumed;
        // Trailer: CRC32 + ISIZE, both LE32.
        if pos + 8 > data.len() {
            return Err("gzip: truncated trailer");
        }
        let want_crc = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let want_size =
            u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
        pos += 8;
        if crc32(&member) != want_crc {
            return Err("gzip: CRC mismatch");
        }
        if member.len() as u64 & 0xFFFF_FFFF != want_size as u64 {
            return Err("gzip: ISIZE mismatch");
        }
        out.extend_from_slice(&member);
        if pos >= data.len() {
            return Ok(out);
        }
        if data[pos..].iter().all(|&b| b == 0) {
            return Ok(out); // zero padding after last member
        }
        // Otherwise another member must follow.
    }
}

/// HTTP `Content-Encoding: deflate` body -> bytes, capped at
/// `max_out`. RFC 9110 defines "deflate" as the zlib format
/// (RFC 1950); some old servers send raw DEFLATE instead, so a
/// body whose first two bytes are not a valid zlib header is
/// tried as raw DEFLATE. A body with a valid zlib header is
/// only ever decoded as zlib — never reinterpreted as raw if
/// that fails.
pub fn http_deflate(data: &[u8], max_out: usize) -> Result<Vec<u8>, &'static str> {
    let zlib_header_ok = data.len() >= 2
        && data[0] & 0x0F == 8
        && (data[0] as u32 * 256 + data[1] as u32) % 31 == 0
        && data[1] & 0x20 == 0;
    if zlib_header_ok {
        unzlib(data, max_out)
    } else {
        inflate(data, max_out)
    }
}

// ================= PNG =================

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

pub fn decode_png(data: &[u8]) -> Result<Image, &'static str> {
    if data.len() < 8 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("png: bad signature");
    }
    let mut pos = 8usize;
    let (mut width, mut height) = (0u32, 0u32);
    let (mut bit_depth, mut color_type, mut interlace) = (0u8, 0u8, 0u8);
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut seen_ihdr = false;
    while pos + 8 <= data.len() {
        let len = be32(&data[pos..pos + 4]) as usize;
        let ctype = &data[pos + 4..pos + 8];
        let start = pos + 8;
        if start + len > data.len() {
            return Err("png: truncated chunk");
        }
        let chunk = &data[start..start + len];
        match ctype {
            b"IHDR" => {
                if len < 13 {
                    return Err("png: short IHDR");
                }
                width = be32(&chunk[0..4]);
                height = be32(&chunk[4..8]);
                bit_depth = chunk[8];
                color_type = chunk[9];
                if chunk[10] != 0 || chunk[11] != 0 {
                    return Err("png: bad compression/filter method");
                }
                interlace = chunk[12];
                seen_ihdr = true;
            }
            b"PLTE" => {
                for rgb in chunk.chunks_exact(3) {
                    palette.push([rgb[0], rgb[1], rgb[2]]);
                }
            }
            b"tRNS" => trns = chunk.to_vec(),
            b"IDAT" => idat.extend_from_slice(chunk),
            b"IEND" => break,
            _ => {}
        }
        pos = start + len + 4; // skip CRC (not verified)
    }
    if !seen_ihdr {
        return Err("png: no IHDR");
    }
    check_dims(width, height)?;
    let channels: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return Err("png: bad colour type"),
    };
    let depth_ok = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => matches!(bit_depth, 8 | 16),
    };
    if !depth_ok {
        return Err("png: bad bit depth for colour type");
    }
    if interlace > 1 {
        return Err("png: bad interlace method");
    }
    if color_type == 3 && palette.is_empty() {
        return Err("png: palette image without PLTE");
    }

    let bits_per_pixel = channels * bit_depth as usize;
    // Upper bound on inflated size: every row (incl. Adam7 pass
    // rows, which total <= full rows + 7) plus filter bytes.
    let row_bytes = (width as usize * bits_per_pixel + 7) / 8;
    let max_raw = (row_bytes + 1) * (height as usize + 7) + 64;
    let raw = unzlib(&idat, max_raw)?;

    let mut pixels = vec![0xFF000000u32; width as usize * height as usize];

    // Adam7 pass geometry: (x_start, y_start, x_step, y_step).
    let passes: &[(u32, u32, u32, u32)] = if interlace == 1 {
        &[
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ]
    } else {
        &[(0, 0, 1, 1)]
    };

    let bpp = ((bits_per_pixel + 7) / 8).max(1); // filter byte offset
    let mut offset = 0usize;
    for &(x0, y0, dx, dy) in passes {
        if width <= x0 || height <= y0 {
            continue;
        }
        let pw = (width - x0 + dx - 1) / dx;
        let ph = (height - y0 + dy - 1) / dy;
        let prow_bytes = (pw as usize * bits_per_pixel + 7) / 8;
        let mut prev_row = vec![0u8; prow_bytes];
        for row in 0..ph {
            if offset + 1 + prow_bytes > raw.len() {
                return Err("png: truncated image data");
            }
            let filter = raw[offset];
            let mut cur = raw[offset + 1..offset + 1 + prow_bytes].to_vec();
            offset += 1 + prow_bytes;
            unfilter(filter, &mut cur, &prev_row, bpp)?;
            let y = y0 + row * dy;
            for col in 0..pw {
                let x = x0 + col * dx;
                let px = png_pixel(
                    &cur,
                    col as usize,
                    channels,
                    bit_depth,
                    color_type,
                    &palette,
                    &trns,
                )?;
                pixels[y as usize * width as usize + x as usize] = px;
            }
            prev_row = cur;
        }
    }

    Ok(Image {
        width,
        height,
        pixels,
                        intrinsic_width: None,
                        intrinsic_height: None,
                        intrinsic_ratio: None,
                        svg_meet: false,
    })
}

fn unfilter(
    filter: u8,
    cur: &mut [u8],
    prev: &[u8],
    bpp: usize,
) -> Result<(), &'static str> {
    match filter {
        0 => {}
        1 => {
            for i in bpp..cur.len() {
                cur[i] = cur[i].wrapping_add(cur[i - bpp]);
            }
        }
        2 => {
            for i in 0..cur.len() {
                cur[i] = cur[i].wrapping_add(prev[i]);
            }
        }
        3 => {
            for i in 0..cur.len() {
                let left = if i >= bpp { cur[i - bpp] as u16 } else { 0 };
                let up = prev[i] as u16;
                cur[i] = cur[i].wrapping_add(((left + up) / 2) as u8);
            }
        }
        4 => {
            for i in 0..cur.len() {
                let a = if i >= bpp { cur[i - bpp] as i32 } else { 0 };
                let b = prev[i] as i32;
                let c = if i >= bpp { prev[i - bpp] as i32 } else { 0 };
                let p = a + b - c;
                let pa = (p - a).abs();
                let pb = (p - b).abs();
                let pc = (p - c).abs();
                let pred = if pa <= pb && pa <= pc {
                    a
                } else if pb <= pc {
                    b
                } else {
                    c
                };
                cur[i] = cur[i].wrapping_add(pred as u8);
            }
        }
        _ => return Err("png: bad row filter"),
    }
    Ok(())
}

/// Extract sample `idx` (channel) of pixel `col` from an
/// unfiltered row, as a raw value at the image bit depth.
fn sample(row: &[u8], col: usize, idx: usize, channels: usize, bit_depth: u8) -> u16 {
    let bit_pos = (col * channels + idx) * bit_depth as usize;
    match bit_depth {
        16 => {
            let byte = bit_pos / 8;
            ((row[byte] as u16) << 8) | row[byte + 1] as u16
        }
        8 => row[bit_pos / 8] as u16,
        d => {
            let byte = row[bit_pos / 8];
            let shift = 8 - d - (bit_pos % 8) as u8;
            ((byte >> shift) & ((1u8 << d) - 1)) as u16
        }
    }
}

/// Scale a raw sample to 8 bits.
fn scale(v: u16, bit_depth: u8) -> u8 {
    match bit_depth {
        16 => (v >> 8) as u8,
        8 => v as u8,
        1 => {
            if v == 0 {
                0
            } else {
                255
            }
        }
        2 => (v * 85) as u8,
        4 => (v * 17) as u8,
        _ => v as u8,
    }
}

fn png_pixel(
    row: &[u8],
    col: usize,
    channels: usize,
    bit_depth: u8,
    color_type: u8,
    palette: &[[u8; 3]],
    trns: &[u8],
) -> Result<u32, &'static str> {
    let s = |i: usize| sample(row, col, i, channels, bit_depth);
    let (r, g, b, a): (u8, u8, u8, u8) = match color_type {
        0 => {
            let v = s(0);
            let grey = scale(v, bit_depth);
            let alpha = if trns.len() >= 2 {
                let t = ((trns[0] as u16) << 8) | trns[1] as u16;
                if v == t {
                    0
                } else {
                    255
                }
            } else {
                255
            };
            (grey, grey, grey, alpha)
        }
        2 => {
            let (rv, gv, bv) = (s(0), s(1), s(2));
            let alpha = if trns.len() >= 6 {
                let t = |i: usize| ((trns[i] as u16) << 8) | trns[i + 1] as u16;
                if rv == t(0) && gv == t(2) && bv == t(4) {
                    0
                } else {
                    255
                }
            } else {
                255
            };
            (
                scale(rv, bit_depth),
                scale(gv, bit_depth),
                scale(bv, bit_depth),
                alpha,
            )
        }
        3 => {
            let idx = s(0) as usize;
            let rgb = palette.get(idx).ok_or("png: palette index out of range")?;
            let alpha = trns.get(idx).copied().unwrap_or(255);
            (rgb[0], rgb[1], rgb[2], alpha)
        }
        4 => {
            let grey = scale(s(0), bit_depth);
            (grey, grey, grey, scale(s(1), bit_depth))
        }
        6 => (
            scale(s(0), bit_depth),
            scale(s(1), bit_depth),
            scale(s(2), bit_depth),
            scale(s(3), bit_depth),
        ),
        _ => return Err("png: bad colour type"),
    };
    Ok(((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | b as u32)
}

// ================= JPEG (baseline + progressive) =================

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
    20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone, Copy)]
struct JpegComp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    dc_table: usize,
    ac_table: usize,
    dc_pred: i32,
}

/// JPEG Huffman table: counts per length + symbols, decoded by
/// walking bits MSB-first.
#[derive(Clone)]
struct JpegHuff {
    counts: [u16; 17],
    symbols: Vec<u8>,
}

impl JpegHuff {
    fn decode(&self, br: &mut JpegBits) -> Result<u8, &'static str> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..17 {
            code = (code << 1) | br.bit()? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
        }
        Err("jpeg: bad huffman code")
    }
}

/// Entropy-coded bit reader: MSB first, FF00 unstuffing, stops
/// at markers (records the marker instead of consuming it as
/// data).
struct JpegBits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    nbits: u32,
    marker: Option<u8>,
}

impl<'a> JpegBits<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            acc: 0,
            nbits: 0,
            marker: None,
        }
    }
    /// Load entropy bytes until at least `need` bits are
    /// buffered. Deliberately loads no more than needed
    /// (Stage 73): the old fill-to-32-bits over-buffered, so
    /// at a restart marker / scan end the buffered-byte count
    /// included 0xFF padding inserted at the marker and the
    /// rewind in `rewind_to_marker` overshot into entropy
    /// data before an earlier restart marker (progressive
    /// EOB-run blocks consume no bits, so this repeated).
    /// With need-based loading, `nbits < 8` after every
    /// `bits()` call and `pos` is exactly the next unread
    /// byte — the marker at a scan/restart boundary.
    fn fill(&mut self, need: u32) {
        while self.nbits < need {
            if self.pos >= self.data.len() {
                // Pad with 1 bits past the end (truncated scans
                // then fail on marker/dimension checks).
                self.acc = (self.acc << 8) | 0xFF;
                self.nbits += 8;
                continue;
            }
            let b = self.data[self.pos];
            if b == 0xFF {
                let next = if self.pos + 1 < self.data.len() {
                    self.data[self.pos + 1]
                } else {
                    0
                };
                if next == 0x00 {
                    self.acc = (self.acc << 8) | 0xFF;
                    self.nbits += 8;
                    self.pos += 2;
                } else if next == 0xFF {
                    self.pos += 1; // fill byte
                } else {
                    // A real marker: do not consume as data.
                    if self.marker.is_none() {
                        self.marker = Some(next);
                    }
                    self.acc = (self.acc << 8) | 0xFF;
                    self.nbits += 8;
                }
            } else {
                self.acc = (self.acc << 8) | b as u32;
                self.nbits += 8;
                self.pos += 1;
            }
        }
    }
    fn bit(&mut self) -> Result<u32, &'static str> {
        self.bits(1)
    }
    fn bits(&mut self, n: u32) -> Result<u32, &'static str> {
        if n == 0 {
            return Ok(0);
        }
        if self.nbits < n {
            self.fill(n);
        }
        let shift = self.nbits - n;
        let v = (self.acc >> shift) & ((1u32 << n) - 1);
        self.nbits -= n;
        self.acc &= (1u32 << self.nbits) - 1;
        Ok(v)
    }
    /// Discard the partial byte in `acc` and scan forward
    /// from `pos` to the next marker (FF followed by a byte
    /// that is not 00 stuffing or FF fill). With need-based
    /// filling `pos` is already at the marker at a scan or
    /// restart boundary; the scan only skips fill bytes.
    /// Returns the position of the marker's FF byte, or None
    /// at EOF.
    fn rewind_to_marker(&mut self) -> Option<usize> {
        // Drop partial-byte bits: bits already pulled from the
        // stream beyond the byte boundary are padding 1s or the
        // start of the marker. Rewind: whole bytes buffered in
        // acc that came from real data belong to the marker.
        let buffered_bytes = (self.nbits / 8) as usize;
        self.pos = self.pos.saturating_sub(buffered_bytes);
        self.acc = 0;
        self.nbits = 0;
        self.marker = None;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF && self.data[self.pos + 1] != 0x00 {
                if self.data[self.pos + 1] == 0xFF {
                    self.pos += 1; // fill byte
                    continue;
                }
                return Some(self.pos);
            }
            self.pos += 1;
        }
        None
    }

    /// Discard bits to the next byte boundary and consume a
    /// restart marker if present. Returns the marker byte seen.
    fn restart(&mut self) -> Option<u8> {
        let at = self.rewind_to_marker()?;
        let m = self.data[at + 1];
        self.pos = at + 2;
        Some(m)
    }

    /// End of a progressive scan: position of the next marker
    /// (not consumed), or the end of the data if there is none
    /// (missing EOI — the caller renders what it has).
    fn finish_scan_pos(&mut self) -> usize {
        self.rewind_to_marker().unwrap_or(self.data.len())
    }
}

/// Receive `n` bits and sign-extend per JPEG EXTEND.
fn receive_extend(br: &mut JpegBits, n: u32) -> Result<i32, &'static str> {
    if n == 0 {
        return Ok(0);
    }
    let v = br.bits(n)? as i32;
    if v < (1 << (n - 1)) {
        Ok(v - ((1 << n) - 1))
    } else {
        Ok(v)
    }
}

/// Separable float IDCT (direct form with a cosine table).
/// Input is dequantised coefficients in raster order; output is
/// level-shifted, clamped samples.
#[allow(clippy::approx_constant)] // DCT cosine table coefficients, not named constants
fn idct_block(coef: &[i32; 64], out: &mut [u8; 64]) {
    // cos((2x+1)*u*pi/16) for x,u in 0..8, precomputed.
    const COS: [[f32; 8]; 8] = [
        [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        [
            0.980785, 0.831470, 0.555570, 0.195090, -0.195090, -0.555570, -0.831470, -0.980785,
        ],
        [
            0.923880, 0.382683, -0.382683, -0.923880, -0.923880, -0.382683, 0.382683, 0.923880,
        ],
        [
            0.831470, -0.195090, -0.980785, -0.555570, 0.555570, 0.980785, 0.195090, -0.831470,
        ],
        [
            0.707107, -0.707107, -0.707107, 0.707107, 0.707107, -0.707107, -0.707107, 0.707107,
        ],
        [
            0.555570, -0.980785, 0.195090, 0.831470, -0.831470, -0.195090, 0.980785, -0.555570,
        ],
        [
            0.382683, -0.923880, 0.923880, -0.382683, -0.382683, 0.923880, -0.923880, 0.382683,
        ],
        [
            0.195090, -0.555570, 0.831470, -0.980785, 0.980785, -0.831470, 0.555570, -0.195090,
        ],
    ];
    const C: [f32; 8] = [
        0.353553, // 1/(2*sqrt2) folded: C0/sqrt2 form below
        0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5,
    ];
    // Rows: tmp[y][x] = sum_u C[u] * coef[y][u] * cos[x][u]
    // where COS[u][x] above is cos((2x+1)u pi/16).
    let mut tmp = [0f32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0f32;
            for u in 0..8 {
                sum += C[u] * coef[y * 8 + u] as f32 * COS[u][x];
            }
            tmp[y * 8 + x] = sum;
        }
    }
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0f32;
            for v in 0..8 {
                sum += C[v] * tmp[v * 8 + x] * COS[v][y];
            }
            let val = sum + 128.5;
            out[y * 8 + x] = if val <= 0.0 {
                0
            } else if val >= 255.0 {
                255
            } else {
                val as u8
            };
        }
    }
}

pub fn decode_jpeg(data: &[u8]) -> Result<Image, &'static str> {
    if data.len() < 2 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err("jpeg: bad signature");
    }
    let mut pos = 2usize;
    let mut qtables: [Option<[u16; 64]>; 4] = [None, None, None, None];
    let mut dc_tables: [Option<JpegHuff>; 4] = [None, None, None, None];
    let mut ac_tables: [Option<JpegHuff>; 4] = [None, None, None, None];
    let (mut width, mut height) = (0u32, 0u32);
    let mut comps: Vec<JpegComp> = Vec::new();
    let mut restart_interval = 0usize;
    // Progressive (SOF2, Stage 73): coefficients accumulate
    // over multiple scans, then render at EOI. `coeffs[ci]` is
    // a raster of 8x8 blocks (quantised coefficients, raster
    // order within a block) covering the MCU-padded grid;
    // `coeff_dims[ci]` is its (blocks_x, blocks_y).
    let mut progressive = false;
    let mut seen_scan = false;
    let mut coeffs: Vec<Vec<[i32; 64]>> = Vec::new();
    let mut coeff_dims: Vec<(usize, usize)> = Vec::new();

    loop {
        // Find next marker.
        if pos + 1 >= data.len() {
            if progressive && seen_scan {
                // Missing EOI after complete scans: render
                // what was decoded rather than failing.
                return render_coeffs(width, height, &comps, &qtables, &coeffs, &coeff_dims);
            }
            return Err("jpeg: truncated (no scan)");
        }
        if data[pos] != 0xFF {
            return Err("jpeg: expected marker");
        }
        let mut marker = data[pos + 1];
        while marker == 0xFF {
            pos += 1;
            if pos + 1 >= data.len() {
                return Err("jpeg: truncated marker");
            }
            marker = data[pos + 1];
        }
        pos += 2;
        match marker {
            0xD8 => {}                       // SOI again
            0xD9 => {
                // EOI
                if progressive && seen_scan {
                    return render_coeffs(
                        width,
                        height,
                        &comps,
                        &qtables,
                        &coeffs,
                        &coeff_dims,
                    );
                }
                return Err("jpeg: EOI before scan");
            }
            0x01 | 0xD0..=0xD7 => {}         // standalone
            0xC0 | 0xC1 | 0xC2 => {
                // SOF0/SOF1 (sequential) / SOF2 (progressive)
                progressive = marker == 0xC2;
                let (seg, next) = segment(data, pos)?;
                if seg.len() < 6 {
                    return Err("jpeg: short SOF");
                }
                if seg[0] != 8 {
                    return Err("jpeg: only 8-bit samples supported");
                }
                height = ((seg[1] as u32) << 8) | seg[2] as u32;
                width = ((seg[3] as u32) << 8) | seg[4] as u32;
                check_dims(width, height)?;
                let ncomp = seg[5] as usize;
                if ncomp != 1 && ncomp != 3 {
                    return Err("jpeg: only 1/3-component supported");
                }
                if seg.len() < 6 + ncomp * 3 {
                    return Err("jpeg: short SOF components");
                }
                comps.clear();
                for i in 0..ncomp {
                    let c = &seg[6 + i * 3..6 + i * 3 + 3];
                    let (h, v) = ((c[1] >> 4) as usize, (c[1] & 0x0F) as usize);
                    if h == 0 || h > 4 || v == 0 || v > 4 {
                        return Err("jpeg: bad sampling factor");
                    }
                    comps.push(JpegComp {
                        id: c[0],
                        h,
                        v,
                        tq: c[2] as usize & 3,
                        dc_table: 0,
                        ac_table: 0,
                        dc_pred: 0,
                    });
                }
                if progressive {
                    let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
                    let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
                    let mcus_x = (width as usize + hmax * 8 - 1) / (hmax * 8);
                    let mcus_y = (height as usize + vmax * 8 - 1) / (vmax * 8);
                    coeffs.clear();
                    coeff_dims.clear();
                    for c in comps.iter() {
                        let (bx, by) = (mcus_x * c.h, mcus_y * c.v);
                        coeffs.push(vec![[0i32; 64]; bx * by]);
                        coeff_dims.push((bx, by));
                    }
                }
                pos = next;
            }
            0xC3..=0xCF if marker != 0xC4 && marker != 0xC8 && marker != 0xCC => {
                return Err("jpeg: unsupported frame type");
            }
            0xDB => {
                // DQT
                let (seg, next) = segment(data, pos)?;
                let mut i = 0;
                while i < seg.len() {
                    let pq = seg[i] >> 4;
                    let tq = (seg[i] & 0x0F) as usize;
                    i += 1;
                    if tq > 3 {
                        return Err("jpeg: bad quant table id");
                    }
                    let mut table = [0u16; 64];
                    if pq == 0 {
                        if i + 64 > seg.len() {
                            return Err("jpeg: short DQT");
                        }
                        for k in 0..64 {
                            table[ZIGZAG[k]] = seg[i + k] as u16;
                        }
                        i += 64;
                    } else {
                        if i + 128 > seg.len() {
                            return Err("jpeg: short DQT16");
                        }
                        for k in 0..64 {
                            table[ZIGZAG[k]] =
                                ((seg[i + 2 * k] as u16) << 8) | seg[i + 2 * k + 1] as u16;
                        }
                        i += 128;
                    }
                    qtables[tq] = Some(table);
                }
                pos = next;
            }
            0xC4 => {
                // DHT
                let (seg, next) = segment(data, pos)?;
                let mut i = 0;
                while i < seg.len() {
                    let class = seg[i] >> 4;
                    let id = (seg[i] & 0x0F) as usize;
                    i += 1;
                    if id > 3 || i + 16 > seg.len() {
                        return Err("jpeg: bad DHT");
                    }
                    let mut counts = [0u16; 17];
                    let mut total = 0usize;
                    for len in 1..17 {
                        counts[len] = seg[i + len - 1] as u16;
                        total += counts[len] as usize;
                    }
                    i += 16;
                    if i + total > seg.len() {
                        return Err("jpeg: short DHT symbols");
                    }
                    let table = JpegHuff {
                        counts,
                        symbols: seg[i..i + total].to_vec(),
                    };
                    i += total;
                    if class == 0 {
                        dc_tables[id] = Some(table);
                    } else {
                        ac_tables[id] = Some(table);
                    }
                }
                pos = next;
            }
            0xDD => {
                // DRI
                let (seg, next) = segment(data, pos)?;
                if seg.len() >= 2 {
                    restart_interval = ((seg[0] as usize) << 8) | seg[1] as usize;
                }
                pos = next;
            }
            0xDA => {
                // SOS. Baseline: a single interleaved scan,
                // decoded and finished here. Progressive: one
                // of several scans (DC or AC, possibly a
                // single component), decoded into `coeffs`;
                // the marker loop then continues to the next
                // scan / EOI.
                let (seg, next) = segment(data, pos)?;
                if comps.is_empty() || width == 0 {
                    return Err("jpeg: scan before frame");
                }
                if seg.is_empty() {
                    return Err("jpeg: short SOS");
                }
                let ns = seg[0] as usize;
                if ns == 0 || ns > comps.len() || seg.len() < 1 + ns * 2 + 3 {
                    return Err("jpeg: bad SOS component count");
                }
                let mut scan_comps: Vec<usize> = Vec::new();
                for i in 0..ns {
                    let id = seg[1 + i * 2];
                    let tt = seg[2 + i * 2];
                    let ci = comps
                        .iter()
                        .position(|c| c.id == id)
                        .ok_or("jpeg: scan component not in frame")?;
                    comps[ci].dc_table = (tt >> 4) as usize & 3;
                    comps[ci].ac_table = (tt & 0x0F) as usize & 3;
                    scan_comps.push(ci);
                }
                // Spectral selection / successive approximation.
                let ss = seg[1 + ns * 2] as usize;
                let se = seg[2 + ns * 2] as usize;
                let ah = (seg[3 + ns * 2] >> 4) as usize;
                let al = (seg[3 + ns * 2] & 0x0F) as usize;
                if !progressive {
                    if ns != comps.len() {
                        return Err("jpeg: unsupported scan (non-interleaved?)");
                    }
                    return decode_scan(
                        data,
                        next,
                        width,
                        height,
                        &mut comps,
                        &qtables,
                        &dc_tables,
                        &ac_tables,
                        restart_interval,
                    );
                }
                if ss > se || se > 63 || ah > 13 || al > 13 {
                    return Err("jpeg: bad progressive scan parameters");
                }
                if ss > 0 && ns != 1 {
                    // AC scans are always single-component.
                    return Err("jpeg: interleaved AC scan");
                }
                pos = decode_prog_scan(
                    data,
                    next,
                    width,
                    height,
                    &mut comps,
                    &scan_comps,
                    ss,
                    se,
                    ah,
                    al,
                    &dc_tables,
                    &ac_tables,
                    restart_interval,
                    &mut coeffs,
                    &coeff_dims,
                )?;
                seen_scan = true;
            }
            _ => {
                // APPn / COM / DNL etc.: skip segment.
                let (_, next) = segment(data, pos)?;
                pos = next;
            }
        }
    }
}

fn segment(data: &[u8], pos: usize) -> Result<(&[u8], usize), &'static str> {
    if pos + 2 > data.len() {
        return Err("jpeg: truncated segment");
    }
    let len = (((data[pos] as usize) << 8) | data[pos + 1] as usize).max(2);
    if pos + len > data.len() {
        return Err("jpeg: segment overruns file");
    }
    Ok((&data[pos + 2..pos + len], pos + len))
}

#[allow(clippy::too_many_arguments)]
fn decode_scan(
    data: &[u8],
    start: usize,
    width: u32,
    height: u32,
    comps: &mut [JpegComp],
    qtables: &[Option<[u16; 64]>; 4],
    dc_tables: &[Option<JpegHuff>; 4],
    ac_tables: &[Option<JpegHuff>; 4],
    restart_interval: usize,
) -> Result<Image, &'static str> {
    let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
    let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
    let mcu_w = hmax * 8;
    let mcu_h = vmax * 8;
    let mcus_x = (width as usize + mcu_w - 1) / mcu_w;
    let mcus_y = (height as usize + mcu_h - 1) / mcu_h;

    // Per-component sample planes at their sampled resolution.
    let mut planes: Vec<Vec<u8>> = Vec::new();
    let mut plane_dims: Vec<(usize, usize)> = Vec::new();
    for c in comps.iter() {
        let pw = mcus_x * c.h * 8;
        let ph = mcus_y * c.v * 8;
        planes.push(vec![0u8; pw * ph]);
        plane_dims.push((pw, ph));
    }

    let mut br = JpegBits::new(data, start);
    let mut mcu_count = 0usize;
    for my in 0..mcus_y {
        for mx in 0..mcus_x {
            if restart_interval > 0 && mcu_count > 0 && mcu_count % restart_interval == 0 {
                match br.restart() {
                    Some(0xD0..=0xD7) => {}
                    _ => return Err("jpeg: expected restart marker"),
                }
                for c in comps.iter_mut() {
                    c.dc_pred = 0;
                }
            }
            for ci in 0..comps.len() {
                let (ch, cv, tq, dct, act) = {
                    let c = &comps[ci];
                    (c.h, c.v, c.tq, c.dc_table, c.ac_table)
                };
                let qtable = qtables[tq].as_ref().ok_or("jpeg: missing quant table")?;
                let dc_table = dc_tables[dct].as_ref().ok_or("jpeg: missing DC table")?;
                let ac_table = ac_tables[act].as_ref().ok_or("jpeg: missing AC table")?;
                for by in 0..cv {
                    for bx in 0..ch {
                        let mut coef = [0i32; 64];
                        // DC
                        let t = dc_table.decode(&mut br)? as u32;
                        if t > 15 {
                            return Err("jpeg: bad DC category");
                        }
                        comps[ci].dc_pred += receive_extend(&mut br, t)?;
                        coef[0] = comps[ci].dc_pred * qtable[0] as i32;
                        // AC
                        let mut k = 1usize;
                        while k < 64 {
                            let rs = ac_table.decode(&mut br)?;
                            let (run, size) = ((rs >> 4) as usize, (rs & 0x0F) as u32);
                            if size == 0 {
                                if run != 15 {
                                    break; // EOB
                                }
                                k += 16; // ZRL
                                continue;
                            }
                            if size > 15 {
                                return Err("jpeg: bad AC size");
                            }
                            k += run;
                            if k >= 64 {
                                return Err("jpeg: AC coefficient overflow");
                            }
                            let val = receive_extend(&mut br, size)?;
                            coef[ZIGZAG[k]] = val * qtable[ZIGZAG[k]] as i32;
                            k += 1;
                        }
                        let mut block = [0u8; 64];
                        idct_block(&coef, &mut block);
                        let (pw, _ph) = plane_dims[ci];
                        let ox = (mx * ch + bx) * 8;
                        let oy = (my * cv + by) * 8;
                        for row in 0..8 {
                            let dst = (oy + row) * pw + ox;
                            planes[ci][dst..dst + 8]
                                .copy_from_slice(&block[row * 8..row * 8 + 8]);
                        }
                    }
                }
            }
            mcu_count += 1;
        }
    }

    render_planes(width, height, comps, &plane_dims, &planes)
}

/// Upsample (nearest) + colour-convert per-component sample
/// planes to the output image. Shared by the baseline scan
/// decoder and the progressive coefficient renderer.
fn render_planes(
    width: u32,
    height: u32,
    comps: &[JpegComp],
    plane_dims: &[(usize, usize)],
    planes: &[Vec<u8>],
) -> Result<Image, &'static str> {
    let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
    let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
    let mut pixels = vec![0xFF000000u32; width as usize * height as usize];
    let sample = |ci: usize, x: usize, y: usize| -> u8 {
        let c = &comps[ci];
        let (pw, ph) = plane_dims[ci];
        // Map output pixel to this component's sampled grid.
        let sx = (x * c.h / hmax).min(pw - 1);
        let sy = (y * c.v / vmax).min(ph - 1);
        planes[ci][sy * pw + sx]
    };
    for y in 0..height as usize {
        for x in 0..width as usize {
            let (r, g, b) = if comps.len() == 1 {
                let v = sample(0, x, y);
                (v, v, v)
            } else {
                let yy = sample(0, x, y) as f32;
                let cb = sample(1, x, y) as f32 - 128.0;
                let cr = sample(2, x, y) as f32 - 128.0;
                let r = yy + 1.402 * cr;
                let g = yy - 0.344136 * cb - 0.714136 * cr;
                let b = yy + 1.772 * cb;
                (clamp8(r), clamp8(g), clamp8(b))
            };
            pixels[y * width as usize + x] =
                0xFF000000 | ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
        }
    }
    Ok(Image {
        width,
        height,
        pixels,
                        intrinsic_width: None,
                        intrinsic_height: None,
                        intrinsic_ratio: None,
                        svg_meet: false,
    })
}

/// One progressive scan (Stage 73): decode entropy data at
/// `start` into the accumulated coefficients, returning the
/// position of the next marker. DC scans (Ss=0) may be
/// interleaved over several components (MCU order, as
/// baseline) or single-component (block raster); AC scans
/// (Ss>0) are always single-component block raster.
#[allow(clippy::too_many_arguments)]
fn decode_prog_scan(
    data: &[u8],
    start: usize,
    width: u32,
    height: u32,
    comps: &mut [JpegComp],
    scan_comps: &[usize],
    ss: usize,
    se: usize,
    ah: usize,
    al: usize,
    dc_tables: &[Option<JpegHuff>; 4],
    ac_tables: &[Option<JpegHuff>; 4],
    restart_interval: usize,
    coeffs: &mut [Vec<[i32; 64]>],
    coeff_dims: &[(usize, usize)],
) -> Result<usize, &'static str> {
    let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
    let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
    let mut br = JpegBits::new(data, start);
    let mut eobrun: usize = 0;
    for &ci in scan_comps {
        comps[ci].dc_pred = 0;
    }

    // Decode one block of component `ci` at block-grid
    // position (bx, by). A macro because it borrows `br`,
    // `comps`, `coeffs` and `eobrun` together.
    macro_rules! block {
        ($ci:expr, $bx:expr, $by:expr) => {{
            let ci = $ci;
            let (blocks_x, _blocks_y) = coeff_dims[ci];
            let coef = &mut coeffs[ci][$by * blocks_x + $bx];
            let dc_table = dc_tables[comps[ci].dc_table].as_ref();
            let ac_table = ac_tables[comps[ci].ac_table].as_ref();
            decode_prog_block(
                &mut br,
                &mut comps[ci].dc_pred,
                dc_table,
                ac_table,
                ss,
                se,
                ah,
                al,
                coef,
                &mut eobrun,
            )?;
        }};
    }
    macro_rules! restart_check {
        ($count:expr) => {
            if restart_interval > 0 && $count > 0 && $count % restart_interval == 0 {
                match br.restart() {
                    Some(0xD0..=0xD7) => {}
                    _ => return Err("jpeg: expected restart marker"),
                }
                for c in comps.iter_mut() {
                    c.dc_pred = 0;
                }
                eobrun = 0;
            }
        };
    }

    if scan_comps.len() > 1 {
        // Interleaved (DC) scan: MCU raster, as baseline.
        let mcus_x = (width as usize + hmax * 8 - 1) / (hmax * 8);
        let mcus_y = (height as usize + vmax * 8 - 1) / (vmax * 8);
        let mut mcu_count = 0usize;
        for my in 0..mcus_y {
            for mx in 0..mcus_x {
                restart_check!(mcu_count);
                for &ci in scan_comps {
                    let (ch, cv) = (comps[ci].h, comps[ci].v);
                    for by in 0..cv {
                        for bx in 0..ch {
                            block!(ci, mx * ch + bx, my * cv + by);
                        }
                    }
                }
                mcu_count += 1;
            }
        }
    } else {
        // Single-component scan: block raster over the
        // component's sampled dimensions (which can be
        // smaller than the MCU-padded coefficient grid at
        // the right/bottom edges; block coordinates coincide).
        let ci = scan_comps[0];
        let (ch, cv) = (comps[ci].h, comps[ci].v);
        let comp_w = (width as usize * ch + hmax - 1) / hmax;
        let comp_h = (height as usize * cv + vmax - 1) / vmax;
        let blocks_x = ((comp_w + 7) / 8).min(coeff_dims[ci].0);
        let blocks_y = ((comp_h + 7) / 8).min(coeff_dims[ci].1);
        let mut block_count = 0usize;
        for by in 0..blocks_y {
            for bx in 0..blocks_x {
                restart_check!(block_count);
                block!(ci, bx, by);
                block_count += 1;
            }
        }
    }
    Ok(br.finish_scan_pos())
}

/// Decode one 8x8 block of a progressive scan into `coef`
/// (quantised coefficients, raster order). `eobrun` is the
/// AC end-of-block run state carried across blocks.
#[allow(clippy::too_many_arguments)]
fn decode_prog_block(
    br: &mut JpegBits,
    dc_pred: &mut i32,
    dc_table: Option<&JpegHuff>,
    ac_table: Option<&JpegHuff>,
    ss: usize,
    se: usize,
    ah: usize,
    al: usize,
    coef: &mut [i32; 64],
    eobrun: &mut usize,
) -> Result<(), &'static str> {
    if ss == 0 {
        // DC scan.
        if ah == 0 {
            // First: differential, value shifted up by Al.
            let table = dc_table.ok_or("jpeg: missing DC table")?;
            let t = table.decode(br)? as u32;
            if t > 15 {
                return Err("jpeg: bad DC category");
            }
            *dc_pred += receive_extend(br, t)?;
            coef[0] = *dc_pred << al;
        } else {
            // Refinement: one bit, ORed into place (the DC
            // successive-approximation value is the arithmetic
            // shift of the coefficient, so the refinement bit
            // is simply the next two's-complement bit).
            if br.bit()? == 1 {
                coef[0] |= 1i32 << al;
            }
        }
        return Ok(());
    }

    // AC scan (single component). Coefficients are
    // sign-magnitude under successive approximation: the
    // first scan sends the full magnitude shifted by Al, a
    // coefficient that first becomes nonzero in a refinement
    // scan has magnitude exactly 1<<Al, and each refinement
    // scan may add 1<<Al to an existing magnitude.
    let table = ac_table.ok_or("jpeg: missing AC table")?;
    let p1: i32 = 1 << al;
    // Correction bit for an already-nonzero coefficient.
    macro_rules! correct {
        ($idx:expr) => {
            if coef[$idx] != 0 && br.bit()? == 1 && coef[$idx] & p1 == 0 {
                coef[$idx] += if coef[$idx] > 0 { p1 } else { -p1 };
            }
        };
    }

    if ah == 0 {
        // AC first scan.
        if *eobrun > 0 {
            *eobrun -= 1;
            return Ok(());
        }
        let mut k = ss;
        while k <= se {
            let rs = table.decode(br)?;
            let (run, size) = ((rs >> 4) as usize, rs & 0x0F);
            if size == 0 {
                if run == 15 {
                    k += 16; // ZRL
                    continue;
                }
                // EOB run: 2^run blocks, plus `run` extra bits.
                *eobrun = 1usize << run;
                if run > 0 {
                    *eobrun += br.bits(run as u32)? as usize;
                }
                *eobrun -= 1; // this block
                break;
            }
            if size > 15 {
                return Err("jpeg: bad AC size in first scan");
            }
            // Full shifted magnitude (unlike a refinement
            // scan, where a newly-nonzero coefficient is
            // exactly +/-1<<Al).
            let val = receive_extend(br, size as u32)?;
            k += run;
            if k > se {
                return Err("jpeg: AC coefficient overflow");
            }
            coef[ZIGZAG[k]] = val * p1;
            k += 1;
        }
        return Ok(());
    }

    // AC refinement scan.
    if *eobrun > 0 {
        // No new coefficients in this block, but every
        // already-nonzero coefficient still gets its
        // correction bit.
        for k in ss..=se {
            correct!(ZIGZAG[k]);
        }
        *eobrun -= 1;
        return Ok(());
    }
    let mut k = ss;
    while k <= se {
        let rs = table.decode(br)?;
        let (run, size) = ((rs >> 4) as usize, rs & 0x0F);
        let new_sign: i32 = if size == 0 {
            if run < 15 {
                // EOB run starts here: correction bits for
                // the remaining nonzero coefficients in this
                // block follow the run-length extra bits.
                *eobrun = 1usize << run;
                if run > 0 {
                    *eobrun += br.bits(run as u32)? as usize;
                }
                for kk in k..=se {
                    correct!(ZIGZAG[kk]);
                }
                *eobrun -= 1; // this block
                return Ok(());
            }
            0 // ZRL: 16 still-zero coefficients
        } else {
            if size != 1 {
                return Err("jpeg: bad AC size in refinement scan");
            }
            // Sign bit comes before the correction bits of
            // the nonzero coefficients skipped over below.
            if br.bit()? == 1 {
                1
            } else {
                -1
            }
        };
        // Advance over still-zero coefficients, consuming a
        // correction bit for each already-nonzero coefficient
        // passed. For a new coefficient, `run` zeros are
        // skipped and it lands on the next zero; for ZRL,
        // exactly 16 zeros are skipped and nothing lands.
        let mut zeros_left = if new_sign != 0 { run + 1 } else { 16 };
        loop {
            if k > se {
                return Err("jpeg: AC refinement run overflow");
            }
            let idx = ZIGZAG[k];
            if coef[idx] != 0 {
                correct!(idx);
            } else {
                zeros_left -= 1;
                if zeros_left == 0 {
                    break; // k is the target / last skipped zero
                }
            }
            k += 1;
        }
        if new_sign != 0 {
            coef[ZIGZAG[k]] = new_sign * p1;
        }
        k += 1;
    }
    Ok(())
}

/// Render accumulated progressive coefficients: dequantise,
/// IDCT each block into sample planes, then the shared
/// upsample/colour-convert.
fn render_coeffs(
    width: u32,
    height: u32,
    comps: &[JpegComp],
    qtables: &[Option<[u16; 64]>; 4],
    coeffs: &[Vec<[i32; 64]>],
    coeff_dims: &[(usize, usize)],
) -> Result<Image, &'static str> {
    let mut planes: Vec<Vec<u8>> = Vec::new();
    let mut plane_dims: Vec<(usize, usize)> = Vec::new();
    for (ci, c) in comps.iter().enumerate() {
        let qtable = qtables[c.tq].as_ref().ok_or("jpeg: missing quant table")?;
        let (blocks_x, blocks_y) = coeff_dims[ci];
        let (pw, ph) = (blocks_x * 8, blocks_y * 8);
        let mut plane = vec![0u8; pw * ph];
        for by in 0..blocks_y {
            for bx in 0..blocks_x {
                let src = &coeffs[ci][by * blocks_x + bx];
                let mut coef = [0i32; 64];
                for i in 0..64 {
                    coef[i] = src[i] * qtable[i] as i32;
                }
                let mut block = [0u8; 64];
                idct_block(&coef, &mut block);
                for row in 0..8 {
                    let dst = (by * 8 + row) * pw + bx * 8;
                    plane[dst..dst + 8].copy_from_slice(&block[row * 8..row * 8 + 8]);
                }
            }
        }
        planes.push(plane);
        plane_dims.push((pw, ph));
    }
    render_planes(width, height, comps, &plane_dims, &planes)
}

fn clamp8(v: f32) -> u8 {
    if v <= 0.0 {
        0
    } else if v >= 255.0 {
        255
    } else {
        (v + 0.5) as u8
    }
}

/// Short description for logs: "png 64x48" style is the caller's
/// job; this names the format from magic bytes.
pub fn format_name(data: &[u8]) -> &'static str {
    if data.len() >= 8 && &data[..8] == b"\x89PNG\r\n\x1a\n" {
        "PNG"
    } else if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        "JPEG"
    } else if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        "GIF"
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "WebP"
    } else {
        "unknown"
    }
}

pub fn describe(img: &Image, data: &[u8]) -> String {
    alloc::format!(
        "{} {}x{} ({} bytes)",
        format_name(data),
        img.width,
        img.height,
        data.len()
    )
}

// ================= GIF (Stage 74, animation Stage 76) =================
//
// GIF87a/89a: LZW with variable code width and clear codes,
// interlaced row order, global/local colour tables,
// graphic-control transparency, delay and disposal
// (0/1 keep, 2 clear rect to transparent, 3 restore the
// canvas from before the frame), NETSCAPE2.0 loop count.
// Frames are composited onto the logical-screen canvas;
// `decode_gif` returns the first, `decode_animation` all.

/// Parse and composite every GIF frame. Returns (canvas
/// width, height, [(pixels, duration_ms)], loop count with
/// 0 = forever; no NETSCAPE block means play once).
fn parse_gif(
    data: &[u8],
) -> Result<(u32, u32, Vec<(Vec<u32>, u32)>, u32), &'static str> {
    if data.len() < 13 || (&data[..6] != b"GIF87a" && &data[..6] != b"GIF89a") {
        return Err("gif: bad signature");
    }
    let le16 = |i: usize| -> usize { data[i] as usize | ((data[i + 1] as usize) << 8) };
    let (screen_w, screen_h) = (le16(6) as u32, le16(8) as u32);
    let packed = data[10];
    let mut pos = 13usize;
    let read_table = |data: &[u8], pos: &mut usize, size_code: u8| -> Result<Vec<[u8; 3]>, &'static str> {
        let n = 1usize << (size_code + 1);
        if *pos + n * 3 > data.len() {
            return Err("gif: truncated colour table");
        }
        let mut table = Vec::with_capacity(n);
        for i in 0..n {
            table.push([data[*pos + i * 3], data[*pos + i * 3 + 1], data[*pos + i * 3 + 2]]);
        }
        *pos += n * 3;
        Ok(table)
    };
    let global_table = if packed & 0x80 != 0 {
        read_table(data, &mut pos, packed & 0x07)?
    } else {
        Vec::new()
    };
    // Graphic control state for the next image.
    let mut trans_index: Option<u8> = None;
    let mut delay_ms: u32 = 100;
    let mut disposal: u8 = 0;
    let mut loop_count: u32 = 1;
    let mut canvas: Vec<u32> = Vec::new();
    let mut canvas_dims: Option<(u32, u32)> = None;
    let mut frames: Vec<(Vec<u32>, u32)> = Vec::new();
    'outer: loop {
        if pos >= data.len() {
            break;
        }
        match data[pos] {
            0x3B => break, // trailer
            0x21 => {
                // Extension: label byte, then sub-blocks.
                if pos + 1 >= data.len() {
                    return Err("gif: truncated extension");
                }
                let label = data[pos + 1];
                pos += 2;
                if label == 0xF9 {
                    // Graphic control: fixed 4-byte block.
                    if pos >= data.len() || data[pos] != 4 || pos + 6 > data.len() {
                        return Err("gif: bad graphic control block");
                    }
                    let gce_packed = data[pos + 1];
                    disposal = (gce_packed >> 2) & 0x07;
                    let delay_cs = data[pos + 2] as u32 | ((data[pos + 3] as u32) << 8);
                    // Browsers clamp 0-1cs delays to 100 ms.
                    delay_ms = if delay_cs <= 1 { 100 } else { delay_cs * 10 };
                    trans_index = if gce_packed & 0x01 != 0 {
                        Some(data[pos + 4])
                    } else {
                        None
                    };
                    pos += 6; // size, 4 bytes, terminator
                } else {
                    // Collect sub-block chain (for NETSCAPE2.0).
                    let mut blocks: Vec<&[u8]> = Vec::new();
                    loop {
                        if pos >= data.len() {
                            return Err("gif: truncated extension data");
                        }
                        let n = data[pos] as usize;
                        pos += 1;
                        if n == 0 {
                            break;
                        }
                        if pos + n > data.len() {
                            return Err("gif: truncated extension data");
                        }
                        blocks.push(&data[pos..pos + n]);
                        pos += n;
                    }
                    if label == 0xFF
                        && blocks.len() >= 2
                        && blocks[0] == b"NETSCAPE2.0"
                        && blocks[1].len() == 3
                        && blocks[1][0] == 1
                    {
                        loop_count =
                            blocks[1][1] as u32 | ((blocks[1][2] as u32) << 8);
                    }
                }
            }
            0x2C => {
                if pos + 10 > data.len() {
                    return Err("gif: truncated image descriptor");
                }
                let (left, top) = (le16(pos + 1), le16(pos + 3));
                let (iw, ih) = (le16(pos + 5), le16(pos + 7));
                let ipacked = data[pos + 9];
                pos += 10;
                let table = if ipacked & 0x80 != 0 {
                    read_table(data, &mut pos, ipacked & 0x07)?
                } else if !global_table.is_empty() {
                    global_table.clone()
                } else {
                    return Err("gif: no colour table");
                };
                if pos >= data.len() {
                    return Err("gif: missing LZW minimum code size");
                }
                let min_code = data[pos];
                pos += 1;
                let mut compressed: Vec<u8> = Vec::new();
                loop {
                    if pos >= data.len() {
                        return Err("gif: truncated image data");
                    }
                    let n = data[pos] as usize;
                    pos += 1;
                    if n == 0 {
                        break;
                    }
                    if pos + n > data.len() {
                        return Err("gif: truncated image data");
                    }
                    compressed.extend_from_slice(&data[pos..pos + n]);
                    pos += n;
                }
                let indices = gif_lzw(&compressed, min_code, iw * ih)?;
                // Canvas is the logical screen; a degenerate
                // screen size falls back to the image size.
                let (cw, ch) = *canvas_dims.get_or_insert_with(|| {
                    if screen_w > 0 && screen_h > 0 {
                        (screen_w, screen_h)
                    } else {
                        (iw as u32, ih as u32)
                    }
                });
                check_dims(cw, ch)?;
                if canvas.is_empty() {
                    canvas = vec![0u32; cw as usize * ch as usize];
                }
                // Disposal 3 restores the pre-frame canvas.
                let saved = if disposal == 3 { Some(canvas.clone()) } else { None };
                let row_order: Vec<usize> = if ipacked & 0x40 != 0 {
                    let mut rows = Vec::with_capacity(ih);
                    for (start, step) in [(0usize, 8usize), (4, 8), (2, 4), (1, 2)] {
                        let mut y = start;
                        while y < ih {
                            rows.push(y);
                            y += step;
                        }
                    }
                    rows
                } else {
                    (0..ih).collect()
                };
                for (src_row, &y) in row_order.iter().enumerate() {
                    for x in 0..iw {
                        let idx = indices[src_row * iw + x];
                        if Some(idx) == trans_index {
                            continue;
                        }
                        let rgb = table
                            .get(idx as usize)
                            .ok_or("gif: palette index out of range")?;
                        let (cx, cy) = (left + x, top + y);
                        if cx < cw as usize && cy < ch as usize {
                            canvas[cy * cw as usize + cx] = 0xFF00_0000
                                | ((rgb[0] as u32) << 16)
                                | ((rgb[1] as u32) << 8)
                                | rgb[2] as u32;
                        }
                    }
                }
                frames.push((canvas.clone(), delay_ms));
                if frames.len() >= MAX_ANIM_FRAMES
                    || frames.len() * cw as usize * ch as usize >= MAX_ANIM_PIXELS
                {
                    break 'outer;
                }
                // Apply disposal before the next frame.
                match disposal {
                    2 => {
                        for y in top..(top + ih).min(ch as usize) {
                            for x in left..(left + iw).min(cw as usize) {
                                canvas[y * cw as usize + x] = 0;
                            }
                        }
                    }
                    3 => {
                        if let Some(saved) = saved {
                            canvas = saved;
                        }
                    }
                    _ => {}
                }
                trans_index = None;
                disposal = 0;
                delay_ms = 100;
            }
            _ => return Err("gif: unknown block type"),
        }
    }
    if frames.is_empty() {
        return Err("gif: no image block");
    }
    let (cw, ch) = canvas_dims.unwrap();
    Ok((cw, ch, frames, loop_count))
}

pub fn decode_gif(data: &[u8]) -> Result<Image, &'static str> {
    let (w, h, mut frames, _) = parse_gif(data)?;
    let (pixels, _) = frames.remove(0);
    Ok(Image { width: w, height: h, pixels, intrinsic_width: None, intrinsic_height: None, intrinsic_ratio: None, svg_meet: false })
}

/// GIF LZW decompression to exactly `expected` palette
/// indices (a short stream is an error; surplus indices
/// after the image is full are ignored, as encoders pad).
fn gif_lzw(data: &[u8], min_code: u8, expected: usize) -> Result<Vec<u8>, &'static str> {
    if !(2..=8).contains(&min_code) {
        return Err("gif: bad LZW minimum code size");
    }
    let clear = 1u16 << min_code;
    let eoi = clear + 1;
    // Dictionary as (prefix code, suffix byte) chains; entry
    // < clear is a literal. 4096 entries max (12-bit codes).
    let mut prefix = [0u16; 4096];
    let mut suffix = [0u8; 4096];
    let mut out: Vec<u8> = Vec::with_capacity(expected);
    let mut bit_pos = 0usize;
    let total_bits = data.len() * 8;
    let read_code = |bit_pos: &mut usize, width: u32| -> Option<u16> {
        if *bit_pos + width as usize > total_bits {
            return None;
        }
        let mut v = 0u32;
        for i in 0..width as usize {
            let p = *bit_pos + i;
            v |= (((data[p / 8] >> (p % 8)) & 1) as u32) << i;
        }
        *bit_pos += width as usize;
        Some(v as u16)
    };
    let mut width = min_code as u32 + 1;
    let mut next_code = eoi + 1;
    let mut prev: Option<u16> = None;
    let mut stack: Vec<u8> = Vec::new();
    while out.len() < expected {
        let Some(code) = read_code(&mut bit_pos, width) else {
            break;
        };
        if code == clear {
            width = min_code as u32 + 1;
            next_code = eoi + 1;
            prev = None;
            continue;
        }
        if code == eoi {
            break;
        }
        // Expand the string for `code` (KwKwK: code == the
        // next dictionary slot means prev-string + its own
        // first byte).
        stack.clear();
        let first_byte: u8;
        if code < next_code {
            let mut c = code;
            while c >= clear {
                stack.push(suffix[c as usize]);
                c = prefix[c as usize];
            }
            first_byte = c as u8;
            stack.push(first_byte);
        } else if code == next_code {
            let Some(p) = prev else {
                return Err("gif: LZW code with no previous string");
            };
            let mut c = p;
            while c >= clear {
                stack.push(suffix[c as usize]);
                c = prefix[c as usize];
            }
            first_byte = c as u8;
            stack.push(first_byte);
            // The extra trailing byte is the string's first
            // byte, emitted first after reversal below by
            // pushing it under the stack.
            // (Handled by inserting at the front of output
            // order: see emit loop.)
            // Emit: reversed stack, then first_byte again.
            for &b in stack.iter().rev() {
                out.push(b);
            }
            out.push(first_byte);
            // Add dictionary entry prev + first_byte.
            if next_code < 4096 {
                prefix[next_code as usize] = p;
                suffix[next_code as usize] = first_byte;
                next_code += 1;
                if next_code == (1 << width) && width < 12 {
                    width += 1;
                }
            }
            prev = Some(code);
            continue;
        } else {
            return Err("gif: LZW code out of range");
        }
        for &b in stack.iter().rev() {
            out.push(b);
        }
        if let Some(p) = prev {
            if next_code < 4096 {
                prefix[next_code as usize] = p;
                suffix[next_code as usize] = first_byte;
                next_code += 1;
                // Code width grows as soon as the next slot
                // to be assigned reaches 2^width: the encoder
                // is one dictionary entry ahead of the
                // decoder, so it widens before emitting a
                // code that needs the extra bit (verified
                // against PIL-encoded noise/gradient GIFs
                // that fill the 12-bit dictionary).
                if next_code == (1 << width) && width < 12 {
                    width += 1;
                }
            }
        }
        prev = Some(code);
    }
    if out.len() < expected {
        return Err("gif: LZW stream short of image size");
    }
    out.truncate(expected);
    Ok(out)
}

// ================= WebP lossless (VP8L, Stage 74) =================
//
// RIFF container + VP8L bitstream per the WebP Lossless
// Bitstream Specification: all four transforms (predictor,
// cross-colour, subtract-green, colour-indexing with pixel
// bundling), meta prefix codes (entropy image), colour
// cache, LZ77 backward references with the 120-entry
// neighbourhood distance map, simple + normal prefix codes.
// Extended files (VP8X) with a VP8L image chunk work, as do
// animated files (all frames composited, Stage 76). Lossy
// VP8 and ALPH alpha live in vp8.rs (Stage 76).

struct Vp8lBits<'a> {
    data: &'a [u8],
    pos: usize, // bit position
}

impl<'a> Vp8lBits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn read(&mut self, n: u32) -> Result<u32, &'static str> {
        if self.pos + n as usize > self.data.len() * 8 {
            return Err("webp: truncated bitstream");
        }
        let mut v = 0u32;
        for i in 0..n as usize {
            let p = self.pos + i;
            v |= (((self.data[p / 8] >> (p % 8)) & 1) as u32) << i;
        }
        self.pos += n as usize;
        Ok(v)
    }
}

/// Canonical prefix code for VP8L. `single` is the
/// one-symbol tree (decodes consuming no bits); an empty
/// code errors if used.
struct Vp8lHuff {
    counts: [u16; 16],
    symbols: Vec<u16>,
    single: Option<u16>,
    empty: bool,
}

impl Vp8lHuff {
    fn from_lengths(lengths: &[u8]) -> Result<Self, &'static str> {
        let mut counts = [0u16; 16];
        let mut nonzero = 0usize;
        let mut last_sym = 0u16;
        for (i, &l) in lengths.iter().enumerate() {
            if l > 15 {
                return Err("webp: bad code length");
            }
            if l > 0 {
                counts[l as usize] += 1;
                nonzero += 1;
                last_sym = i as u16;
            }
        }
        if nonzero == 0 {
            return Ok(Self { counts, symbols: Vec::new(), single: None, empty: true });
        }
        if nonzero == 1 {
            // Single leaf: length must be 1 per spec, and it
            // consumes no bits when used.
            return Ok(Self { counts, symbols: Vec::new(), single: Some(last_sym), empty: false });
        }
        // Full-tree check: sum of 2^-len == 1.
        let mut left: i32 = 1;
        for len in 1..16 {
            left <<= 1;
            left -= counts[len] as i32;
            if left < 0 {
                return Err("webp: over-subscribed prefix code");
            }
        }
        // Incomplete codes (left > 0) are accepted: the
        // canonical codes that exist still decode, and a
        // stream that uses a missing path errors in decode.
        // (libwebp's table builder likewise fills the gaps;
        // its encoder can emit incomplete codes when code
        // lengths are truncated by max_symbol.)
        let _ = left;
        let mut offsets = [0u16; 16];
        for i in 1..15 {
            offsets[i + 1] = offsets[i] + counts[i];
        }
        let total: usize = counts.iter().map(|&c| c as usize).sum();
        let mut symbols = vec![0u16; total];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offsets[l as usize] as usize] = sym as u16;
                offsets[l as usize] += 1;
            }
        }
        Ok(Self { counts, symbols, single: None, empty: false })
    }

    fn decode(&self, br: &mut Vp8lBits) -> Result<u16, &'static str> {
        if let Some(s) = self.single {
            return Ok(s);
        }
        if self.empty {
            return Err("webp: empty prefix code used");
        }
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..16 {
            code = (code << 1) | br.read(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
        }
        Err("webp: bad prefix code")
    }
}

/// Read one prefix code (simple or normal) for an alphabet
/// of `alphabet` symbols.
fn vp8l_read_huff(br: &mut Vp8lBits, alphabet: usize) -> Result<Vp8lHuff, &'static str> {
    if br.read(1)? == 1 {
        // Simple: 1 or 2 symbols, each length 1.
        let num = br.read(1)? as usize + 1;
        let is_first_8bits = br.read(1)?;
        let sym0 = br.read(1 + 7 * is_first_8bits)? as usize;
        let mut lengths = vec![0u8; alphabet];
        if sym0 >= alphabet {
            return Err("webp: simple-code symbol out of range");
        }
        lengths[sym0] = 1;
        if num == 2 {
            let sym1 = br.read(8)? as usize;
            if sym1 >= alphabet {
                return Err("webp: simple-code symbol out of range");
            }
            lengths[sym1] = 1;
        }
        return Vp8lHuff::from_lengths(&lengths);
    }
    // Normal: code-length code, then lengths.
    const ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let num_cl = 4 + br.read(4)? as usize;
    let mut cl_lengths = [0u8; 19];
    for i in 0..num_cl {
        cl_lengths[ORDER[i]] = br.read(3)? as u8;
    }
    let cl_code = Vp8lHuff::from_lengths(&cl_lengths)?;
    let max_symbol = if br.read(1)? == 0 {
        alphabet
    } else {
        let length_nbits = 2 + 2 * br.read(3)?;
        2 + br.read(length_nbits)? as usize
    };
    if max_symbol > alphabet {
        return Err("webp: max_symbol beyond alphabet");
    }
    let mut lengths = vec![0u8; alphabet];
    let mut i = 0usize;
    let mut prev_nonzero = 8u8;
    // max_symbol counts code-length *symbols read* (each
    // literal or repeat instruction), not positions filled:
    // a repeat instruction counts once however many lengths
    // it emits. (Spec: "maximum number of different read
    // symbols"; libwebp decrements it once per iteration.)
    let mut read_symbols = 0usize;
    while i < alphabet && read_symbols < max_symbol {
        read_symbols += 1;
        let sym = cl_code.decode(br)?;
        match sym {
            0..=15 => {
                lengths[i] = sym as u8;
                if sym != 0 {
                    prev_nonzero = sym as u8;
                }
                i += 1;
            }
            16 => {
                let rep = 3 + br.read(2)? as usize;
                if i + rep > alphabet {
                    return Err("webp: code-length repeat overflow");
                }
                for _ in 0..rep {
                    lengths[i] = prev_nonzero;
                    i += 1;
                }
            }
            17 => {
                let rep = 3 + br.read(3)? as usize;
                if i + rep > alphabet {
                    return Err("webp: code-length repeat overflow");
                }
                i += rep;
            }
            18 => {
                let rep = 11 + br.read(7)? as usize;
                if i + rep > alphabet {
                    return Err("webp: code-length repeat overflow");
                }
                i += rep;
            }
            _ => return Err("webp: bad code-length symbol"),
        }
    }
    Vp8lHuff::from_lengths(&lengths)
}

struct Vp8lGroup {
    codes: [Vp8lHuff; 5], // green/length/cache, red, blue, alpha, distance
}

fn vp8l_read_group(br: &mut Vp8lBits, cache_size: usize) -> Result<Vp8lGroup, &'static str> {
    Ok(Vp8lGroup {
        codes: [
            vp8l_read_huff(br, 256 + 24 + cache_size)?,
            vp8l_read_huff(br, 256)?,
            vp8l_read_huff(br, 256)?,
            vp8l_read_huff(br, 256)?,
            vp8l_read_huff(br, 40)?,
        ],
    })
}

/// Length/distance prefix value (spec §5.2.2).
fn vp8l_prefix_value(br: &mut Vp8lBits, prefix: u16) -> Result<usize, &'static str> {
    if prefix < 4 {
        return Ok(prefix as usize + 1);
    }
    let extra_bits = (prefix as u32 - 2) >> 1;
    let offset = (2 + (prefix as u32 & 1)) << extra_bits;
    Ok((offset + br.read(extra_bits)? + 1) as usize)
}

/// The 120 neighbourhood distance offsets (dx, dy-up),
/// spec §5.2.2, in code order.
const VP8L_DIST_MAP: [(i32, i32); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2), (2, 1), (-2, 1),
    (2, 2), (-2, 2), (0, 3), (3, 0), (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3),
    (3, 2), (-3, 2), (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1), (3, 3), (-3, 3),
    (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0),
    (1, 5), (-1, 5), (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4), (-4, 4),
    (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0), (1, 6), (-1, 6), (6, 1), (-6, 1),
    (2, 6), (-2, 6), (6, 2), (-6, 2), (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6),
    (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1),
    (4, 6), (-4, 6), (6, 4), (-6, 4), (2, 7), (-2, 7), (7, 2), (-7, 2), (3, 7), (-3, 7),
    (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7), (-4, 7), (7, 4),
    (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5),
    (8, 4), (6, 7), (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

/// Decode an entropy-coded image (no transforms, no meta
/// prefix) of w x h ARGB pixels. Used for transform data,
/// palettes and the entropy image.
fn vp8l_decode_entropy_image(
    br: &mut Vp8lBits,
    w: usize,
    h: usize,
) -> Result<Vec<u32>, &'static str> {
    let (cache_bits, cache_size) = vp8l_read_cache_info(br)?;
    let group = vp8l_read_group(br, cache_size)?;
    vp8l_decode_pixels(br, w, h, &[group], None, 0, cache_bits)
}

fn vp8l_read_cache_info(br: &mut Vp8lBits) -> Result<(u32, usize), &'static str> {
    if br.read(1)? == 0 {
        Ok((0, 0))
    } else {
        let bits = br.read(4)?;
        if !(1..=11).contains(&bits) {
            return Err("webp: bad colour-cache size");
        }
        Ok((bits, 1usize << bits))
    }
}

/// Core pixel loop. `entropy` is (image, prefix_bits,
/// entropy_width) when meta prefix codes are in use.
fn vp8l_decode_pixels(
    br: &mut Vp8lBits,
    w: usize,
    h: usize,
    groups: &[Vp8lGroup],
    entropy: Option<(&[u32], u32, usize)>,
    _unused: u32,
    cache_bits: u32,
) -> Result<Vec<u32>, &'static str> {
    let total = w.checked_mul(h).ok_or("webp: image too large")?;
    let mut pixels: Vec<u32> = Vec::with_capacity(total);
    let mut cache: Vec<u32> = if cache_bits > 0 {
        vec![0u32; 1usize << cache_bits]
    } else {
        Vec::new()
    };
    let cache_insert = |cache: &mut Vec<u32>, px: u32| {
        if cache_bits > 0 {
            let idx = (0x1e35a7bdu32.wrapping_mul(px) >> (32 - cache_bits)) as usize;
            cache[idx] = px;
        }
    };
    while pixels.len() < total {
        let (x, y) = (pixels.len() % w, pixels.len() / w);
        let group = match entropy {
            Some((img, prefix_bits, ew)) => {
                let pos = (y >> prefix_bits) * ew + (x >> prefix_bits);
                let meta = ((img[pos] >> 8) & 0xFFFF) as usize;
                groups.get(meta).ok_or("webp: meta prefix code out of range")?
            }
            None => &groups[0],
        };
        let sym = group.codes[0].decode(br)?;
        if sym < 256 {
            let green = sym as u32;
            let red = group.codes[1].decode(br)? as u32;
            let blue = group.codes[2].decode(br)? as u32;
            let alpha = group.codes[3].decode(br)? as u32;
            let px = (alpha << 24) | (red << 16) | (green << 8) | blue;
            pixels.push(px);
            cache_insert(&mut cache, px);
        } else if sym < 256 + 24 {
            let length = vp8l_prefix_value(br, sym - 256)?;
            let dist_sym = group.codes[4].decode(br)?;
            let dist_code = vp8l_prefix_value(br, dist_sym)?;
            let dist = if dist_code <= 120 {
                let (dx, dy) = VP8L_DIST_MAP[dist_code - 1];
                let d = dx + dy * w as i32;
                if d < 1 { 1 } else { d as usize }
            } else {
                dist_code - 120
            };
            if dist > pixels.len() {
                return Err("webp: backward reference before image start");
            }
            if length > total - pixels.len() {
                return Err("webp: backward reference overruns image");
            }
            let start = pixels.len() - dist;
            for i in 0..length {
                let px = pixels[start + i];
                pixels.push(px);
                cache_insert(&mut cache, px);
            }
        } else {
            let idx = (sym - 280) as usize;
            let px = *cache.get(idx).ok_or("webp: colour-cache index out of range")?;
            pixels.push(px);
            cache_insert(&mut cache, px);
        }
    }
    Ok(pixels)
}

enum Vp8lTransform {
    Predictor { size_bits: u32, tiles: Vec<u32>, tile_w: usize, width: usize },
    CrossColor { size_bits: u32, tiles: Vec<u32>, tile_w: usize, width: usize },
    SubtractGreen { width: usize },
    ColorIndex { palette: Vec<u32>, width_bits: u32, width: usize },
}

impl Vp8lTransform {
    fn width(&self) -> usize {
        match self {
            Vp8lTransform::Predictor { width, .. }
            | Vp8lTransform::CrossColor { width, .. }
            | Vp8lTransform::SubtractGreen { width }
            | Vp8lTransform::ColorIndex { width, .. } => *width,
        }
    }
}

fn div_round_up(n: usize, d: usize) -> usize {
    (n + d - 1) / d
}

/// Decode a VP8L bitstream (the chunk payload, starting at
/// the 0x2f signature) to ARGB pixels.
pub(crate) fn decode_vp8l(data: &[u8]) -> Result<Image, &'static str> {
    let mut br = Vp8lBits::new(data);
    if br.read(8)? != 0x2f {
        return Err("webp: bad VP8L signature");
    }
    let width = br.read(14)? as usize + 1;
    let height = br.read(14)? as usize + 1;
    let _alpha_is_used = br.read(1)?;
    if br.read(3)? != 0 {
        return Err("webp: unsupported VP8L version");
    }
    check_dims(width as u32, height as u32)?;
    decode_vp8l_body(&mut br, width, height)
}

/// Decode a VP8L body with externally supplied dimensions:
/// the ALPH chunk form, which omits the signature and the
/// 14-bit width/height fields and starts at the transform
/// flags.
pub(crate) fn decode_vp8l_sized(data: &[u8], width: u32, height: u32) -> Result<Image, &'static str> {
    check_dims(width, height)?;
    let mut br = Vp8lBits::new(data);
    decode_vp8l_body(&mut br, width as usize, height as usize)
}

fn decode_vp8l_body(br: &mut Vp8lBits, width: usize, height: usize) -> Result<Image, &'static str> {
    // Transforms, in stream order. `cur_w` is the coded width
    // at this stage (colour indexing narrows it).
    let mut transforms: Vec<Vp8lTransform> = Vec::new();
    let mut seen = [false; 4];
    let mut cur_w = width;
    while br.read(1)? == 1 {
        let ttype = br.read(2)? as usize;
        if seen[ttype] {
            return Err("webp: duplicate transform");
        }
        seen[ttype] = true;
        match ttype {
            0 | 1 => {
                let size_bits = br.read(3)? + 2;
                let tile_w = div_round_up(cur_w, 1 << size_bits);
                let tile_h = div_round_up(height, 1 << size_bits);
                let tiles = vp8l_decode_entropy_image(br, tile_w, tile_h)?;
                if ttype == 0 {
                    transforms.push(Vp8lTransform::Predictor {
                        size_bits, tiles, tile_w, width: cur_w,
                    });
                } else {
                    transforms.push(Vp8lTransform::CrossColor {
                        size_bits, tiles, tile_w, width: cur_w,
                    });
                }
            }
            2 => transforms.push(Vp8lTransform::SubtractGreen { width: cur_w }),
            _ => {
                let num_colors = br.read(8)? as usize + 1;
                let mut palette = vp8l_decode_entropy_image(br, num_colors, 1)?;
                // Palette is delta-coded per channel.
                for i in 1..palette.len() {
                    palette[i] = add_argb(palette[i], palette[i - 1]);
                }
                let width_bits = if num_colors <= 2 {
                    3
                } else if num_colors <= 4 {
                    2
                } else if num_colors <= 16 {
                    1
                } else {
                    0
                };
                transforms.push(Vp8lTransform::ColorIndex {
                    palette, width_bits, width: cur_w,
                });
                cur_w = div_round_up(cur_w, 1 << width_bits);
            }
        }
    }

    // Main image: colour-cache info, meta prefix, groups, pixels.
    let (cache_bits, cache_size) = vp8l_read_cache_info(br)?;
    let mut entropy_img: Vec<u32> = Vec::new();
    let mut prefix_bits = 0u32;
    let mut entropy_w = 0usize;
    let num_groups = if br.read(1)? == 1 {
        prefix_bits = br.read(3)? + 2;
        entropy_w = div_round_up(cur_w, 1 << prefix_bits);
        let entropy_h = div_round_up(height, 1 << prefix_bits);
        entropy_img = vp8l_decode_entropy_image(br, entropy_w, entropy_h)?;
        let max_meta = entropy_img
            .iter()
            .map(|p| ((p >> 8) & 0xFFFF) as usize)
            .max()
            .unwrap_or(0);
        if max_meta >= 2048 {
            return Err("webp: too many prefix-code groups");
        }
        max_meta + 1
    } else {
        1
    };
    let mut groups: Vec<Vp8lGroup> = Vec::with_capacity(num_groups);
    for _ in 0..num_groups {
        groups.push(vp8l_read_group(br, cache_size)?);
    }
    let entropy = if entropy_img.is_empty() {
        None
    } else {
        Some((entropy_img.as_slice(), prefix_bits, entropy_w))
    };
    let mut pixels = vp8l_decode_pixels(br, cur_w, height, &groups, entropy, 0, cache_bits)?;
    let mut img_w = cur_w;

    // Inverse transforms, last-read first.
    for t in transforms.iter().rev() {
        match t {
            Vp8lTransform::SubtractGreen { .. } => {
                for px in pixels.iter_mut() {
                    let g = (*px >> 8) & 0xFF;
                    let r = (((*px >> 16) & 0xFF) + g) & 0xFF;
                    let b = ((*px & 0xFF) + g) & 0xFF;
                    *px = (*px & 0xFF00_FF00) | (r << 16) | b;
                }
            }
            Vp8lTransform::ColorIndex { palette, width_bits, width: out_w } => {
                let per = 1usize << width_bits;
                let bits_each = 8 / per;
                let mask = (1u32 << bits_each) - 1;
                let mut out = vec![0u32; out_w * height];
                for y in 0..height {
                    for x in 0..*out_w {
                        let packed = pixels[y * img_w + x / per];
                        let idx = ((packed >> 8) >> ((x % per) * bits_each)) & mask;
                        out[y * out_w + x] =
                            palette.get(idx as usize).copied().unwrap_or(0);
                    }
                }
                pixels = out;
                img_w = *out_w;
            }
            Vp8lTransform::Predictor { size_bits, tiles, tile_w, .. } => {
                vp8l_inverse_predictor(&mut pixels, img_w, height, *size_bits, tiles, *tile_w)?;
            }
            Vp8lTransform::CrossColor { size_bits, tiles, tile_w, .. } => {
                vp8l_inverse_cross_color(&mut pixels, img_w, height, *size_bits, tiles, *tile_w);
            }
        }
        debug_assert_eq!(img_w, t.width());
    }
    if img_w != width {
        return Err("webp: transform width mismatch");
    }
    Ok(Image { width: width as u32, height: height as u32, pixels, intrinsic_width: None, intrinsic_height: None, intrinsic_ratio: None, svg_meet: false })
}

/// Per-channel wrapping add of two ARGB pixels.
fn add_argb(a: u32, b: u32) -> u32 {
    let mut out = 0u32;
    for shift in [0, 8, 16, 24] {
        let v = ((a >> shift) & 0xFF) + ((b >> shift) & 0xFF);
        out |= (v & 0xFF) << shift;
    }
    out
}

fn avg2_px(a: u32, b: u32) -> u32 {
    let mut out = 0u32;
    for shift in [0, 8, 16, 24] {
        out |= ((((a >> shift) & 0xFF) + ((b >> shift) & 0xFF)) / 2) << shift;
    }
    out
}

fn vp8l_predict(mode: u32, l: u32, t: u32, tl: u32, tr: u32) -> Result<u32, &'static str> {
    Ok(match mode {
        0 => 0xFF00_0000,
        1 => l,
        2 => t,
        3 => tr,
        4 => tl,
        5 => avg2_px(avg2_px(l, tr), t),
        6 => avg2_px(l, tl),
        7 => avg2_px(l, t),
        8 => avg2_px(tl, t),
        9 => avg2_px(t, tr),
        10 => avg2_px(avg2_px(l, tl), avg2_px(t, tr)),
        11 => {
            // Select: L or T, whichever is closer (Manhattan)
            // to L + T - TL per channel.
            let (mut pl, mut pt) = (0i32, 0i32);
            for shift in [0, 8, 16, 24] {
                let (lv, tv, tlv) = (
                    ((l >> shift) & 0xFF) as i32,
                    ((t >> shift) & 0xFF) as i32,
                    ((tl >> shift) & 0xFF) as i32,
                );
                let p = lv + tv - tlv;
                pl += (p - lv).abs();
                pt += (p - tv).abs();
            }
            if pl < pt { l } else { t }
        }
        12 | 13 => {
            let mut out = 0u32;
            for shift in [0, 8, 16, 24] {
                let (lv, tv, tlv) = (
                    ((l >> shift) & 0xFF) as i32,
                    ((t >> shift) & 0xFF) as i32,
                    ((tl >> shift) & 0xFF) as i32,
                );
                let v = if mode == 12 {
                    lv + tv - tlv
                } else {
                    let a = (lv + tv) / 2;
                    a + (a - tlv) / 2
                };
                out |= (v.clamp(0, 255) as u32) << shift;
            }
            out
        }
        _ => return Err("webp: bad predictor mode"),
    })
}

fn vp8l_inverse_predictor(
    pixels: &mut [u32],
    w: usize,
    h: usize,
    size_bits: u32,
    tiles: &[u32],
    tile_w: usize,
) -> Result<(), &'static str> {
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let pred = if x == 0 && y == 0 {
                0xFF00_0000
            } else if y == 0 {
                pixels[i - 1] // top row: L
            } else if x == 0 {
                pixels[i - w] // left column: T
            } else {
                let tile = tiles[(y >> size_bits) * tile_w + (x >> size_bits)];
                let mode = (tile >> 8) & 0xFF;
                let l = pixels[i - 1];
                let t = pixels[i - w];
                let tl = pixels[i - w - 1];
                // Rightmost column: TR is the leftmost pixel
                // of the current row (spec §4.1).
                let tr = if x + 1 < w { pixels[i - w + 1] } else { pixels[y * w] };
                vp8l_predict(mode, l, t, tl, tr)?
            };
            pixels[i] = add_argb(pixels[i], pred);
        }
    }
    Ok(())
}

fn vp8l_inverse_cross_color(
    pixels: &mut [u32],
    w: usize,
    h: usize,
    size_bits: u32,
    tiles: &[u32],
    tile_w: usize,
) {
    // Tile pixel channels: red = red_to_blue multiplier,
    // green = green_to_blue, blue = green_to_red (each a
    // signed 3.5 fixed-point value). Channel values fed to
    // the delta are signed bytes.
    let delta = |t: u8, c: u8| -> i32 { ((t as i8 as i32) * (c as i8 as i32)) >> 5 };
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let tile = tiles[(y >> size_bits) * tile_w + (x >> size_bits)];
            let green_to_red = (tile & 0xFF) as u8;
            let green_to_blue = ((tile >> 8) & 0xFF) as u8;
            let red_to_blue = ((tile >> 16) & 0xFF) as u8;
            let px = pixels[i];
            let green = ((px >> 8) & 0xFF) as u8;
            let red = ((px >> 16) & 0xFF) as i32 + delta(green_to_red, green);
            let blue = (px & 0xFF) as i32
                + delta(green_to_blue, green)
                + delta(red_to_blue, (red & 0xFF) as u8);
            pixels[i] = (px & 0xFF00_FF00)
                | (((red & 0xFF) as u32) << 16)
                | ((blue & 0xFF) as u32);
        }
    }
}

/// Apply an ALPH chunk's alpha to a decoded VP8 image.
fn apply_alpha(mut img: Image, alph: &[u8]) -> Result<Image, &'static str> {
    let alpha = super::vp8::decode_alpha(alph, img.width, img.height)?;
    for (px, &a) in img.pixels.iter_mut().zip(alpha.iter()) {
        *px = (*px & 0x00FF_FFFF) | ((a as u32) << 24);
    }
    Ok(img)
}

/// Decode one still image from its sub-chunks: VP8L alone,
/// or ALPH + VP8 (lossy with alpha).
fn decode_webp_still(
    vp8l: Option<&[u8]>,
    vp8: Option<&[u8]>,
    alph: Option<&[u8]>,
) -> Result<Image, &'static str> {
    if let Some(chunk) = vp8l {
        decode_vp8l(chunk)
    } else if let Some(chunk) = vp8 {
        let img = super::vp8::decode_vp8(chunk)?;
        match alph {
            Some(alph) => apply_alpha(img, alph),
            None => Ok(img),
        }
    } else {
        Err("webp: no image chunk")
    }
}

/// Alpha-over composite of `src` onto `dst` (both
/// 0xAARRGGBB), for animated WebP blending.
fn blend_over(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let da = (dst >> 24) & 0xFF;
    let out_a = sa + da * (255 - sa) / 255;
    if out_a == 0 {
        return 0;
    }
    let chan = |shift: u32| -> u32 {
        let s = (src >> shift) & 0xFF;
        let d = (dst >> shift) & 0xFF;
        (s * sa + d * da * (255 - sa) / 255) / out_a
    };
    (out_a << 24) | (chan(16) << 16) | (chan(8) << 8) | chan(0)
}

/// WebP container: simple VP8L / VP8, extended VP8X with
/// ALPH + VP8 or VP8L, and animated (ANIM/ANMF, every frame
/// composited with blend/disposal). Returns the still (or
/// first composited) image plus the animation when the file
/// has at least two frames.
fn parse_webp(data: &[u8]) -> Result<(Image, Option<Animation>), &'static str> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("webp: bad RIFF header");
    }
    let mut canvas: Option<(u32, u32)> = None;
    let mut bg: u32 = 0; // ANIM background, 0xAARRGGBB
    let mut loop_count: u32 = 0;
    let mut alph: Option<&[u8]> = None;
    let mut still: Option<Image> = None;
    let mut anim_canvas: Vec<u32> = Vec::new();
    let mut frames: Vec<AnimFrame> = Vec::new();
    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let fourcc = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        let start = pos + 8;
        if start + size > data.len() {
            return Err("webp: truncated chunk");
        }
        let chunk = &data[start..start + size];
        match fourcc {
            b"VP8L" => still = Some(decode_vp8l(chunk)?),
            b"VP8 " => {
                let img = super::vp8::decode_vp8(chunk)?;
                still = Some(match alph {
                    Some(alph) => apply_alpha(img, alph)?,
                    None => img,
                });
            }
            b"ALPH" => alph = Some(chunk),
            b"VP8X" => {
                if chunk.len() < 10 {
                    return Err("webp: short VP8X");
                }
                let w = (chunk[4] as u32) | ((chunk[5] as u32) << 8) | ((chunk[6] as u32) << 16);
                let h = (chunk[7] as u32) | ((chunk[8] as u32) << 8) | ((chunk[9] as u32) << 16);
                canvas = Some((w + 1, h + 1));
            }
            b"ANIM" => {
                if chunk.len() < 6 {
                    return Err("webp: short ANIM");
                }
                // Background colour is stored BGRA.
                bg = ((chunk[3] as u32) << 24)
                    | ((chunk[2] as u32) << 16)
                    | ((chunk[1] as u32) << 8)
                    | chunk[0] as u32;
                loop_count = chunk[4] as u32 | ((chunk[5] as u32) << 8);
            }
            b"ANMF" => {
                if chunk.len() < 16 {
                    return Err("webp: short ANMF");
                }
                let le24 = |i: usize| -> usize {
                    chunk[i] as usize
                        | ((chunk[i + 1] as usize) << 8)
                        | ((chunk[i + 2] as usize) << 16)
                };
                let (fx, fy) = (le24(0) * 2, le24(3) * 2);
                let (fw, fh) = (le24(6) + 1, le24(9) + 1);
                let duration_ms = le24(12) as u32;
                let flags = chunk[15];
                let (dispose, no_blend) = (flags & 1 != 0, flags & 2 != 0);
                let (mut f_vp8l, mut f_vp8, mut f_alph) = (None, None, None);
                let mut sub = 16usize;
                while sub + 8 <= chunk.len() {
                    let scc = &chunk[sub..sub + 4];
                    let ssize = u32::from_le_bytes([
                        chunk[sub + 4], chunk[sub + 5], chunk[sub + 6], chunk[sub + 7],
                    ]) as usize;
                    let sstart = sub + 8;
                    if sstart + ssize > chunk.len() {
                        return Err("webp: truncated ANMF sub-chunk");
                    }
                    let schunk = &chunk[sstart..sstart + ssize];
                    match scc {
                        b"VP8L" => f_vp8l = Some(schunk),
                        b"VP8 " => f_vp8 = Some(schunk),
                        b"ALPH" => f_alph = Some(schunk),
                        _ => {}
                    }
                    sub = sstart + ssize + (ssize & 1);
                }
                let frame = decode_webp_still(f_vp8l, f_vp8, f_alph)?;
                let (cw, ch) = canvas.unwrap_or((frame.width, frame.height));
                check_dims(cw, ch)?;
                if anim_canvas.is_empty() {
                    anim_canvas = vec![bg; cw as usize * ch as usize];
                }
                for y in 0..fh.min(frame.height as usize) {
                    for x in 0..fw.min(frame.width as usize) {
                        let (cx, cy) = (fx + x, fy + y);
                        if cx < cw as usize && cy < ch as usize {
                            let src = frame.pixels[y * frame.width as usize + x];
                            let idx = cy * cw as usize + cx;
                            anim_canvas[idx] = if no_blend {
                                src
                            } else {
                                blend_over(anim_canvas[idx], src)
                            };
                        }
                    }
                }
                frames.push(AnimFrame {
                    image: Image {
                        width: cw,
                        height: ch,
                        pixels: anim_canvas.clone(),
                        intrinsic_width: None,
                        intrinsic_height: None,
                        intrinsic_ratio: None,
                        svg_meet: false,
                    },
                    duration_ms: if duration_ms == 0 { 100 } else { duration_ms },
                });
                if frames.len() >= MAX_ANIM_FRAMES
                    || frames.len() * cw as usize * ch as usize >= MAX_ANIM_PIXELS
                {
                    break;
                }
                if dispose {
                    for y in fy..(fy + fh).min(ch as usize) {
                        for x in fx..(fx + fw).min(cw as usize) {
                            anim_canvas[y * cw as usize + x] = bg;
                        }
                    }
                }
            }
            _ => {} // ICCP / EXIF / XMP: skip
        }
        pos = start + size + (size & 1);
    }
    if !frames.is_empty() {
        let (cw, ch) = (frames[0].image.width, frames[0].image.height);
        let first = Image {
            width: cw,
            height: ch,
            pixels: frames[0].image.pixels.clone(),
                        intrinsic_width: None,
                        intrinsic_height: None,
                        intrinsic_ratio: None,
                        svg_meet: false,
        };
        let animation = if frames.len() >= 2 {
            Some(Animation { width: cw, height: ch, frames, loop_count })
        } else {
            None
        };
        return Ok((first, animation));
    }
    match still {
        Some(img) => Ok((img, None)),
        None => Err("webp: no image chunk"),
    }
}

pub fn decode_webp(data: &[u8]) -> Result<Image, &'static str> {
    Ok(parse_webp(data)?.0)
}

// ================= SVG as image =================
//
// Bounded rasteriser for SVG used as an <img> source: root
// width/height/viewBox give the intrinsic dimensions and ratio
// (each may be absent); rect/circle/ellipse/line/polyline/
// polygon shapes with fill/stroke are painted. Text, paths,
// gradients and transforms beyond translate/scale are not
// rendered — an honest subset, enough for icon-style SVGs and
// the replaced-element sizing rules to be exercised for real.

fn svg_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    // name="value" or name='value', word-boundary before name.
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i + name.len() < bytes.len() {
        if &tag[i..i + name.len()] == name
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
        {
            let rest = tag[i + name.len()..].trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let rest = rest.trim_start();
                if let Some(q) = rest.chars().next() {
                    if q == '"' || q == '\'' {
                        let inner = &rest[1..];
                        if let Some(end) = inner.find(q) {
                            return Some(&inner[..end]);
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn svg_length(v: Option<&str>) -> Option<f32> {
    let v = v?.trim();
    if v.ends_with('%') {
        return None;
    }
    let num: String = v.chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    let n: f32 = num.parse().ok()?;
    let unit = &v[num.len()..];
    let scale = match unit.trim() {
        "" | "px" => 1.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "mm" => 96.0 / 25.4,
        "cm" => 96.0 / 2.54,
        "in" => 96.0,
        "em" | "rem" => 16.0,
        _ => return None,
    };
    // Zero is a real length: an SVG with width="0px"
    // has intrinsic width 0, not no intrinsic width
    // (which would give it the 300px default).
    if n >= 0.0 { Some(n * scale) } else { None }
}

fn svg_color(v: &str) -> Option<u32> {
    let v = v.trim().to_ascii_lowercase();
    if v == "none" || v == "transparent" {
        return None;
    }
    if let Some(hex) = v.strip_prefix('#') {
        let h = |s: &str| u32::from_str_radix(s, 16).ok();
        return match hex.len() {
            3 => {
                let r = h(&hex[0..1])? * 17;
                let g = h(&hex[1..2])? * 17;
                let b = h(&hex[2..3])? * 17;
                Some(0xFF000000 | (r << 16) | (g << 8) | b)
            }
            6 => h(hex).map(|n| 0xFF000000 | n),
            8 => h(hex).map(|n| ((n & 0xFF) << 24) | (n >> 8)),
            _ => None,
        };
    }
    if let Some(inner) = v.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<f32> = inner.split(',')
            .filter_map(|p| p.trim().trim_end_matches('%').parse().ok())
            .collect();
        if parts.len() >= 3 {
            let c = |x: f32| x.clamp(0.0, 255.0) as u32;
            return Some(0xFF000000 | (c(parts[0]) << 16)
                | (c(parts[1]) << 8) | c(parts[2]));
        }
        return None;
    }
    let rgb = match v.as_str() {
        "black" => 0x000000, "white" => 0xFFFFFF, "red" => 0xFF0000,
        "green" => 0x008000, "lime" => 0x00FF00, "blue" => 0x0000FF,
        "yellow" => 0xFFFF00, "cyan" | "aqua" => 0x00FFFF,
        "magenta" | "fuchsia" => 0xFF00FF, "gray" | "grey" => 0x808080,
        "silver" => 0xC0C0C0, "maroon" => 0x800000, "olive" => 0x808000,
        "purple" => 0x800080, "teal" => 0x008080, "navy" => 0x000080,
        "orange" => 0xFFA500, "pink" => 0xFFC0CB, "brown" => 0xA52A2A,
        "gold" => 0xFFD700, "violet" => 0xEE82EE, "indigo" => 0x4B0082,
        "coral" => 0xFF7F50, "salmon" => 0xFA8072, "khaki" => 0xF0E68C,
        "beige" => 0xF5F5DC, "ivory" => 0xFFFFF0, "turquoise" => 0x40E0D0,
        "tan" => 0xD2B48C, "skyblue" => 0x87CEEB, "lavender" => 0xE6E6FA,
        "darkblue" => 0x00008B, "darkgreen" => 0x006400,
        "darkred" => 0x8B0000, "lightblue" => 0xADD8E6,
        "lightgreen" => 0x90EE90, "lightgray" | "lightgrey" => 0xD3D3D3,
        "dimgray" | "dimgrey" => 0x696969, "slategray" => 0x708090,
        "crimson" => 0xDC143C, "tomato" => 0xFF6347,
        "orchid" => 0xDA70D6, "plum" => 0xDDA0DD, "peru" => 0xCD853F,
        "sienna" => 0xA0522D, "chocolate" => 0xD2691E,
        "firebrick" => 0xB22222, "forestgreen" => 0x228B22,
        "royalblue" => 0x4169E1, "steelblue" => 0x4682B4,
        "seagreen" => 0x2E8B57, "darkorange" => 0xFF8C00,
        "hotpink" => 0xFF69B4, "deeppink" => 0xFF1493,
        "mediumblue" => 0x0000CD, "springgreen" => 0x00FF7F,
        "chartreuse" => 0x7FFF00, "goldenrod" => 0xDAA520,
        _ => return None,
    };
    Some(0xFF000000 | rgb)
}

// core has no f32::floor/ceil/round (std-only); these also clamp to a
// sane raster neighbourhood so a hostile SVG cannot spin the loops
// below over billions of off-screen pixels (put() bounds-checks).
fn floor_i32(v: f32) -> i32 {
    let t = v as i32; // truncates toward zero; saturates on inf/NaN
    let f = if v < 0.0 && (t as f32) != v { t - 1 } else { t };
    f.clamp(-8192, 8192)
}
fn sqrt_f32(v: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let mut y = v;
    for _ in 0..24 {
        y = 0.5 * (y + v / y);
    }
    y
}

fn ceil_i32(v: f32) -> i32 {
    let t = v as i32;
    let c = if v > 0.0 && (t as f32) != v { t + 1 } else { t };
    c.clamp(-8192, 8192)
}

pub fn decode_svg(data: &[u8]) -> Result<Image, &'static str> {
    let text = core::str::from_utf8(data).map_err(|_| "svg: not utf8")?;
    let start = text.find("<svg").ok_or("svg: no root")?;
    let root_end = text[start..].find('>')
        .map(|i| start + i).ok_or("svg: unclosed root")?;
    let root = &text[start..root_end];
    let iw = svg_length(svg_attr(root, "width"));
    let ih = svg_length(svg_attr(root, "height"));
    let view_box: Option<(f32, f32, f32, f32)> =
        svg_attr(root, "viewBox").and_then(|v| {
            let nums: Vec<f32> = v.split(|c: char| {
                c.is_whitespace() || c == ','
            }).filter(|s| !s.is_empty())
                .filter_map(|s| s.parse().ok()).collect();
            if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                Some((nums[0], nums[1], nums[2], nums[3]))
            } else {
                None
            }
        });
    // A zero intrinsic dimension gives no ratio from the
    // dimensions (0/20 is not a ratio); the viewBox ratio
    // still applies.
    let ratio = match (iw, ih) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(w / h),
        _ => view_box.map(|(_, _, w, h)| w / h),
    };
    // Raster size: intrinsic dims, else ratio fitted into the
    // 300x150 default object size, else 300x150.
    let (rw, rh) = match (iw, ih, ratio) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(r)) => (w, w / r),
        (None, Some(h), Some(r)) => (h * r, h),
        (Some(w), None, None) => (w, 150.0),
        (None, Some(h), None) => (300.0, h),
        (None, None, Some(r)) => {
            if 300.0 / r <= 150.0 { (300.0, 300.0 / r) }
            else { (150.0 * r, 150.0) }
        }
        (None, None, None) => (300.0, 150.0),
    };
    // A zero intrinsic dimension still needs a raster
    // to paint scaled into the used box (percentage
    // shapes resolve against the viewport, so rasterize
    // at the default object size; layout keeps the
    // zero intrinsic dimension).
    let (rw, rh) = if rw <= 0.0 || rh <= 0.0 {
        (300.0, 150.0)
    } else {
        (rw, rh)
    };
    // A viewBox SVG is vector content: rasterize small
    // intrinsic sizes up to the default object size so
    // shapes clipped by the viewport edge do not depend
    // on the intrinsic size (the same SVG at 10x20 and
    // at ratio-only 75x150 must paint the same circle).
    let (rw, rh) = if view_box.is_some() && rw < 300.0 && rh < 150.0 {
        let scale = (300.0 / rw).min(150.0 / rh);
        (rw * scale, rh * scale)
    } else {
        (rw, rh)
    };
    let width = ((rw + 0.5) as u32).clamp(1, MAX_DIM); // no f32::round in core
    let height = ((rh + 0.5) as u32).clamp(1, MAX_DIM);
    if width as usize * height as usize > MAX_PIXELS {
        return Err("svg: too large");
    }
    let mut pixels = vec![0u32; width as usize * height as usize];
    // Coordinate mapping: viewBox -> raster (preserveAspectRatio
    // none stretches; default meet centres).
    let (vx, vy, vw, vh) = view_box.unwrap_or((0.0, 0.0, rw, rh));
    let par_none = svg_attr(root, "preserveAspectRatio")
        .map(|v| v.trim().starts_with("none")).unwrap_or(false);
    let (sx, sy, ox, oy) = if par_none || view_box.is_none() {
        (width as f32 / vw, height as f32 / vh, 0.0, 0.0)
    } else {
        let s = (width as f32 / vw).min(height as f32 / vh);
        (s, s,
         (width as f32 - vw * s) / 2.0,
         (height as f32 - vh * s) / 2.0)
    };
    let map_x = |x: f32| ox + (x - vx) * sx;
    let map_y = |y: f32| oy + (y - vy) * sy;
    let dim = |v: Option<&str>, basis: f32| -> f32 {
        match v {
            Some(s) if s.trim().ends_with('%') => {
                s.trim().trim_end_matches('%').parse::<f32>()
                    .unwrap_or(0.0) / 100.0 * basis
            }
            other => svg_length(other).unwrap_or(0.0),
        }
    };
    let mut put = |pixels: &mut Vec<u32>, x: i32, y: i32, c: u32| {
        if x >= 0 && y >= 0 && (x as u32) < width && (y as u32) < height {
            pixels[y as usize * width as usize + x as usize] = c;
        }
    };
    // Walk shape elements in document order.
    let mut pos = root_end;
    while let Some(rel) = text[pos..].find('<') {
        let tag_start = pos + rel;
        let Some(rel_end) = text[tag_start..].find('>') else { break };
        let tag = &text[tag_start..tag_start + rel_end];
        pos = tag_start + rel_end + 1;
        let name: String = tag[1..].chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if !matches!(name.as_str(),
            "rect" | "circle" | "ellipse" | "line" | "polygon"
            | "polyline")
        {
            continue;
        }
        let style = svg_attr(tag, "style").unwrap_or("");
        let fill_decl = style.split(';').find_map(|d| {
            d.split_once(':').and_then(|(k, v)| {
                if k.trim() == "fill" { Some(v.trim()) } else { None }
            })
        });
        let fill = fill_decl.or_else(|| svg_attr(tag, "fill"))
            .map(svg_color).unwrap_or(Some(0xFF000000));
        let opacity: f32 = svg_attr(tag, "fill-opacity")
            .and_then(|v| v.parse().ok()).unwrap_or(1.0);
        let fill = fill.map(|c| {
            let a = ((c >> 24) as f32 * opacity.clamp(0.0, 1.0)) as u32;
            (a << 24) | (c & 0x00FFFFFF)
        });
        let Some(color) = fill else { continue };
        if color >> 24 == 0 {
            continue;
        }
        match name.as_str() {
            "rect" => {
                let x = dim(svg_attr(tag, "x"), vw);
                let y = dim(svg_attr(tag, "y"), vh);
                let w = dim(svg_attr(tag, "width"), vw);
                let h = dim(svg_attr(tag, "height"), vh);
                let (x0, y0) = (map_x(x), map_y(y));
                let (x1, y1) = (map_x(x + w), map_y(y + h));
                for py in floor_i32(y0)..ceil_i32(y1) {
                    for px in floor_i32(x0)..ceil_i32(x1) {
                        if (px as f32) + 0.5 >= x0.min(x1)
                            && (px as f32) + 0.5 < x0.max(x1)
                            && (py as f32) + 0.5 >= y0.min(y1)
                            && (py as f32) + 0.5 < y0.max(y1)
                        {
                            put(&mut pixels, px, py, color);
                        }
                    }
                }
            }
            "circle" | "ellipse" => {
                let cx = dim(svg_attr(tag, "cx"), vw);
                let cy = dim(svg_attr(tag, "cy"), vh);
                let (rx, ry) = if name == "circle" {
                    // A percentage radius resolves against
                    // the normalized diagonal of the
                    // viewport, not its width.
                    let diag = sqrt_f32((vw * vw + vh * vh) / 2.0);
                    let r = dim(svg_attr(tag, "r"), diag);
                    (r, r)
                } else {
                    (dim(svg_attr(tag, "rx"), vw),
                     dim(svg_attr(tag, "ry"), vh))
                };
                if rx <= 0.0 || ry <= 0.0 {
                    continue;
                }
                let (cxp, cyp) = (map_x(cx), map_y(cy));
                let (rxp, ryp) = (rx * sx.abs(), ry * sy.abs());
                for py in floor_i32(cyp - ryp)..ceil_i32(cyp + ryp) {
                    for px in floor_i32(cxp - rxp)..ceil_i32(cxp + rxp) {
                        let dx = ((px as f32) + 0.5 - cxp) / rxp;
                        let dy = ((py as f32) + 0.5 - cyp) / ryp;
                        if dx * dx + dy * dy <= 1.0 {
                            put(&mut pixels, px, py, color);
                        }
                    }
                }
            }
            "polygon" | "polyline" | "line" => {
                let pts: Vec<(f32, f32)> = if name == "line" {
                    vec![
                        (dim(svg_attr(tag, "x1"), vw),
                         dim(svg_attr(tag, "y1"), vh)),
                        (dim(svg_attr(tag, "x2"), vw),
                         dim(svg_attr(tag, "y2"), vh)),
                    ]
                } else {
                    let nums: Vec<f32> = svg_attr(tag, "points")
                        .unwrap_or("")
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .filter(|s| !s.is_empty())
                        .filter_map(|s| s.parse().ok()).collect();
                    nums.chunks_exact(2)
                        .map(|c| (c[0], c[1])).collect()
                };
                if pts.len() < 2 {
                    continue;
                }
                let mapped: Vec<(f32, f32)> = pts.iter()
                    .map(|(x, y)| (map_x(*x), map_y(*y))).collect();
                if name == "polygon" {
                    let min_x = mapped.iter().map(|p| p.0)
                        .fold(f32::INFINITY, f32::min);
                    let max_x = mapped.iter().map(|p| p.0)
                        .fold(f32::NEG_INFINITY, f32::max);
                    let min_y = mapped.iter().map(|p| p.1)
                        .fold(f32::INFINITY, f32::min);
                    let max_y = mapped.iter().map(|p| p.1)
                        .fold(f32::NEG_INFINITY, f32::max);
                    for py in floor_i32(min_y)..ceil_i32(max_y) {
                        for px in floor_i32(min_x)..ceil_i32(max_x) {
                            let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
                            let mut inside = false;
                            let mut j = mapped.len() - 1;
                            for i in 0..mapped.len() {
                                let (xi, yi) = mapped[i];
                                let (xj, yj) = mapped[j];
                                if (yi > y) != (yj > y)
                                    && x < (xj - xi) * (y - yi)
                                        / (yj - yi) + xi
                                {
                                    inside = !inside;
                                }
                                j = i;
                            }
                            if inside {
                                put(&mut pixels, px, py, color);
                            }
                        }
                    }
                } else {
                    // Stroke the segments (1px).
                    for seg in mapped.windows(2) {
                        let (x0, y0) = seg[0];
                        let (x1, y1) = seg[1];
                        let steps = ceil_i32((x1 - x0).abs()
                            .max((y1 - y0).abs())).max(1);
                        for i in 0..=steps {
                            let t = i as f32 / steps as f32;
                            put(&mut pixels,
                                (x0 + (x1 - x0) * t) as i32,
                                (y0 + (y1 - y0) * t) as i32, color);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    // No intrinsic dimensions and no ratio: the default
    // object size 300x150 is a concrete size (no ratio).
    let (iw, ih) = if iw.is_none() && ih.is_none() && ratio.is_none() {
        (Some(300.0), Some(150.0))
    } else {
        (iw, ih)
    };
    Ok(Image {
        width,
        height,
        pixels,
        intrinsic_width: iw,
        intrinsic_height: ih,
        intrinsic_ratio: ratio,
        svg_meet: view_box.is_some() && !par_none,
    })
}
