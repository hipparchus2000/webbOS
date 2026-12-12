//! Image decoding (Stage 72, browser leftovers): DEFLATE inflate,
//! PNG and baseline JPEG, from scratch, no external crates.
//! Stage 73 adds gzip/deflate body decoding (for HTTP
//! Content-Encoding, reusing the PNG inflate) and progressive
//! JPEG (SOF2: spectral selection + successive approximation).
//!
//! Decoded form is `Image { width, height, pixels }` with pixels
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
}

impl core::fmt::Debug for Image {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Image({}x{})", self.width, self.height)
    }
}

const MAX_DIM: u32 = 4096;
const MAX_PIXELS: usize = 1_048_576;

fn check_dims(w: u32, h: u32) -> Result<(), &'static str> {
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
        return Err("image dimensions out of range");
    }
    if (w as usize).saturating_mul(h as usize) > MAX_PIXELS {
        return Err("image too large");
    }
    Ok(())
}

/// Decode PNG or JPEG by magic bytes.
pub fn decode(data: &[u8]) -> Result<Image, &'static str> {
    if data.len() >= 8 && &data[..8] == b"\x89PNG\r\n\x1a\n" {
        decode_png(data)
    } else if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        decode_jpeg(data)
    } else {
        Err("unsupported image format (not PNG/JPEG)")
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
