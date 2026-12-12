//! Brotli decompression (RFC 7932), Stage 74.
//!
//! A complete decoder for the format as specified: window
//! header, compressed / uncompressed / metadata meta-blocks,
//! block-type switching for literals, commands and distances,
//! literal context modes and context maps (with run-length
//! coding and inverse move-to-front), simple and complex
//! prefix codes, the 704-symbol insert-and-copy command
//! alphabet, short distance codes over the ring of the last
//! four distances, NPOSTFIX/NDIRECT distance coding, and
//! static-dictionary references with all 121 transforms
//! (dictionary data in `brotli_dict.rs`, generated from the
//! RFC 7932 Appendix A/B data).
//!
//! This exists so the HTTP client can advertise and decode
//! `Content-Encoding: br` alongside gzip/deflate. Output is
//! capped by the caller (`max_out`); malformed streams return
//! an error string rather than panicking or looping: every
//! length is checked against the meta-block remainder and the
//! output cap before it is used, prefix codes must be complete
//! (or single-symbol), and trailing garbage after the final
//! meta-block is rejected.

use alloc::vec;
use alloc::vec::Vec;

use super::brotli_dict::{DICTIONARY, TRANSFORMS};

type Result<T> = core::result::Result<T, &'static str>;

// RFC 7932 Section 5: insert-length and copy-length codes.
const INSERT_BASE: [u32; 24] = [
    0, 1, 2, 3, 4, 5, 6, 8, 10, 14, 18, 26, 34, 50, 66, 98, 130,
    194, 322, 578, 1090, 2114, 6210, 22594,
];
const INSERT_EXTRA: [u32; 24] = [
    0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9,
    10, 12, 14, 24,
];
const COPY_BASE: [u32; 24] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 18, 22, 30, 38, 54, 70,
    102, 134, 198, 326, 582, 1094, 2118,
];
const COPY_EXTRA: [u32; 24] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7,
    8, 9, 10, 24,
];

// The command alphabet is 11 cells of 64 symbols. Each cell
// fixes the high bits of the insert-length code and the
// copy-length code; the low 3 bits of each come from the
// symbol. Cells 0 and 1 (symbols 0..128) also mean the
// distance is the most recent one and is not transmitted.
const CELLS: [(usize, usize); 11] = [
    (0, 0), (0, 8), (0, 0), (0, 8), (8, 0), (8, 8), (0, 16),
    (16, 0), (8, 16), (16, 8), (16, 16),
];

// RFC 7932 Section 6: block-count codes.
const BLOCK_BASE: [u32; 26] = [
    1, 5, 9, 13, 17, 25, 33, 41, 49, 65, 81, 97, 113, 145, 177,
    209, 241, 305, 369, 497, 753, 1265, 2289, 4337, 8433, 16625,
];
const BLOCK_EXTRA: [u32; 26] = [
    2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 7, 8,
    9, 10, 11, 12, 13, 24,
];

// RFC 7932 Section 3.5: order in which code-length code
// lengths are transmitted.
const CL_ORDER: [usize; 18] = [
    1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

// RFC 7932 Section 8: dictionary layout. Words of length L
// (4..=24) number 2^NDBITS[L] and are stored consecutively;
// DOFFSET[L] is the byte offset of the first word of length L.
const NDBITS: [u32; 25] = [
    0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7,
    7, 8, 7, 7, 6, 6, 5, 5,
];
const DOFFSET: [usize; 25] = {
    let mut offsets = [0usize; 25];
    let mut pos = 0usize;
    let mut len = 4usize;
    while len < 25 {
        offsets[len] = pos;
        pos += len << NDBITS[len];
        len += 1;
    }
    offsets
};

// RFC 7932 Section 7.1 context lookup tables. LUT0 covers the
// UTF8 mode (with LUT1); LUT2 the signed mode. Values above
// 127 follow simple patterns, expressed in the functions.
const LUT0_LOW: [u8; 128] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 0, 0, 4, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    8, 12, 16, 12, 12, 20, 12, 16, 24, 28, 12, 12, 32, 12, 36, 12,
    44, 44, 44, 44, 44, 44, 44, 44, 44, 44, 32, 32, 24, 40, 28, 12,
    12, 48, 52, 52, 52, 48, 52, 52, 52, 48, 52, 52, 52, 52, 52, 48,
    52, 52, 52, 52, 52, 48, 52, 52, 52, 52, 52, 24, 12, 28, 12, 12,
    12, 56, 60, 60, 60, 56, 60, 60, 60, 56, 60, 60, 60, 60, 60, 56,
    60, 60, 60, 60, 60, 56, 60, 60, 60, 60, 60, 24, 12, 28, 12, 0,
];

fn lut0(b: u8) -> usize {
    match b {
        0..=127 => LUT0_LOW[b as usize] as usize,
        128..=191 => (b & 1) as usize,
        _ => 2 + (b & 1) as usize,
    }
}

fn lut1(b: u8) -> usize {
    match b {
        0..=32 => 0,
        33..=47 => 1,
        48..=57 => 2,
        58..=64 => 1,
        65..=90 => 2,
        91..=96 => 1,
        97..=122 => 3,
        123..=126 => 1,
        127..=223 => 0,
        _ => 2,
    }
}

fn lut2(b: u8) -> usize {
    match b {
        0 => 0,
        1..=15 => 1,
        16..=63 => 2,
        64..=127 => 3,
        128..=191 => 4,
        192..=239 => 5,
        240..=254 => 6,
        _ => 7,
    }
}

/// Literal context (0..64) from the two previous output bytes
/// `p1` (immediately before) and `p2`, per the block type's
/// context mode: 0 LSB6, 1 MSB6, 2 UTF8, 3 signed.
fn literal_context(mode: u32, p1: u8, p2: u8) -> usize {
    match mode {
        0 => (p1 & 0x3F) as usize,
        1 => (p1 >> 2) as usize,
        2 => lut0(p1) | lut1(p2),
        _ => (lut2(p1) << 3) | lut2(p2),
    }
}

/// LSB-first bit reader over the compressed stream.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    cnt: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader { data, pos: 0, buf: 0, cnt: 0 }
    }

    fn bits(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        while self.cnt < n {
            if self.pos >= self.data.len() {
                return Err("brotli: unexpected end of input");
            }
            self.buf |= (self.data[self.pos] as u64) << self.cnt;
            self.pos += 1;
            self.cnt += 8;
        }
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.cnt -= n;
        Ok(v)
    }

    fn bit(&mut self) -> Result<u32> {
        self.bits(1)
    }

    /// Skip to the next byte boundary; padding bits must be 0.
    fn align(&mut self) -> Result<()> {
        let skip = self.cnt & 7;
        if skip > 0 && self.bits(skip)? != 0 {
            return Err("brotli: nonzero padding bits");
        }
        Ok(())
    }

    /// Take `n` whole bytes (after `align`).
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        // Buffered whole bytes come first; they are the bytes
        // immediately before `pos` in the input.
        let buffered = (self.cnt / 8) as usize;
        let start = self.pos - buffered;
        if start + n > self.data.len() {
            return Err("brotli: unexpected end of input");
        }
        let out = &self.data[start..start + n];
        // Re-sync: bytes past the taken range that were already
        // buffered stay in the buffer.
        let consumed_from_buf = core::cmp::min(n, buffered);
        self.buf >>= 8 * consumed_from_buf;
        self.cnt -= 8 * consumed_from_buf as u32;
        if n > buffered {
            self.pos = start + n;
        }
        Ok(out)
    }

    /// After the final meta-block only zero padding to the byte
    /// boundary may remain.
    fn finish(&mut self) -> Result<()> {
        if self.cnt >= 8 || self.buf != 0 || self.pos != self.data.len() {
            return Err("brotli: data after end of stream");
        }
        Ok(())
    }
}

/// A canonical prefix code, decoded bit by bit. Brotli codes
/// are complete, except a single-symbol code which consumes
/// no bits at all.
struct PrefixCode {
    counts: [u16; 16],
    symbols: Vec<u16>,
    single: Option<u16>,
}

impl PrefixCode {
    fn from_lengths(lengths: &[u8]) -> PrefixCode {
        let mut counts = [0u16; 16];
        for &ln in lengths {
            counts[ln as usize] += 1;
        }
        counts[0] = 0;
        let mut symbols = Vec::new();
        for ln in 1..=15u8 {
            for (sym, &l) in lengths.iter().enumerate() {
                if l == ln {
                    symbols.push(sym as u16);
                }
            }
        }
        PrefixCode { counts, symbols, single: None }
    }

    fn single(sym: u16) -> PrefixCode {
        PrefixCode {
            counts: [0; 16],
            symbols: Vec::new(),
            single: Some(sym),
        }
    }

    fn decode(&self, br: &mut BitReader) -> Result<u16> {
        if let Some(sym) = self.single {
            return Ok(sym);
        }
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=15usize {
            code |= br.bit()? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("brotli: invalid prefix code")
    }
}

/// Read one prefix code over an alphabet of `size` symbols
/// (RFC 7932 Sections 3.4 and 3.5).
fn read_prefix_code(br: &mut BitReader, size: usize) -> Result<PrefixCode> {
    let hskip = br.bits(2)?;
    if hskip == 1 {
        // Simple prefix code: 1..4 symbols listed explicitly.
        let nsym = br.bits(2)? as usize + 1;
        let width = (32 - (size as u32 - 1).leading_zeros()) as u32;
        let mut syms = [0u16; 4];
        for s in syms.iter_mut().take(nsym) {
            *s = br.bits(width)? as u16;
            if *s as usize >= size {
                return Err("brotli: simple code symbol out of range");
            }
        }
        for i in 0..nsym {
            for j in i + 1..nsym {
                if syms[i] == syms[j] {
                    return Err("brotli: duplicate simple code symbol");
                }
            }
        }
        if nsym == 1 {
            return Ok(PrefixCode::single(syms[0]));
        }
        let shape: [u8; 4] = match nsym {
            2 => [1, 1, 0, 0],
            3 => [1, 2, 2, 0],
            _ => {
                if br.bit()? == 1 {
                    [1, 2, 3, 3]
                } else {
                    [2, 2, 2, 2]
                }
            }
        };
        let mut lengths = vec![0u8; size];
        for i in 0..nsym {
            lengths[syms[i] as usize] = shape[i];
        }
        return Ok(PrefixCode::from_lengths(&lengths));
    }

    // Complex prefix code. First the code-length code lengths,
    // each sent with the fixed code of Section 3.5, in CL_ORDER
    // starting at HSKIP, stopping once the code is complete.
    let mut cl_lengths = [0u8; 18];
    let mut space: i32 = 32;
    let mut used = 0usize;
    for i in hskip as usize..18 {
        if space <= 0 {
            break;
        }
        let v = match br.bits(2)? {
            0 => 0,
            1 => 4,
            2 => 3,
            _ => {
                if br.bit()? == 0 {
                    2
                } else if br.bit()? == 0 {
                    1
                } else {
                    5
                }
            }
        };
        cl_lengths[CL_ORDER[i]] = v;
        if v > 0 {
            space -= 32 >> v;
            used += 1;
        }
    }
    if space < 0 || (used != 1 && space != 0) {
        return Err("brotli: bad code length code");
    }
    let cl_code = if used == 1 {
        let sym = (0..18).find(|&s| cl_lengths[s] > 0).unwrap();
        PrefixCode::single(sym as u16)
    } else {
        PrefixCode::from_lengths(&cl_lengths)
    };

    // Then the symbol code lengths. Symbols 16 and 17 repeat
    // the previous nonzero length / zero; consecutive repeats
    // of the same value chain multiplicatively, so a run is
    // described by the accumulated count, not by each step.
    let mut lengths = vec![0u8; size];
    let mut sym = 0usize;
    let mut prev: u8 = 8;
    let mut space: i64 = 32768;
    let mut repeat: usize = 0;
    let mut repeat_value: u8 = 0;
    while sym < size && space > 0 {
        let c = cl_code.decode(br)?;
        if c < 16 {
            repeat = 0;
            lengths[sym] = c as u8;
            sym += 1;
            if c > 0 {
                prev = c as u8;
                space -= 32768 >> c;
            }
            continue;
        }
        let (nbits, value) = if c == 16 { (2, prev) } else { (3, 0) };
        if repeat_value != value {
            repeat = 0;
            repeat_value = value;
        }
        let old = repeat;
        if repeat > 0 {
            repeat = (repeat - 2) << nbits;
        }
        repeat += br.bits(nbits)? as usize + 3;
        let delta = repeat - old;
        if sym + delta > size {
            return Err("brotli: code lengths past alphabet");
        }
        for l in lengths[sym..sym + delta].iter_mut() {
            *l = value;
        }
        sym += delta;
        if value > 0 {
            space -= delta as i64 * (32768 >> value);
        }
    }
    if space != 0 {
        return Err("brotli: incomplete or over-full prefix code");
    }
    Ok(PrefixCode::from_lengths(&lengths))
}

/// NBLTYPES / NTREES value, 1..=256 (Section 9.2).
fn read_count(br: &mut BitReader) -> Result<usize> {
    if br.bit()? == 0 {
        return Ok(1);
    }
    let n = br.bits(3)?;
    Ok((1usize << n) + 1 + br.bits(n)? as usize)
}

/// Read a context map of `size` entries selecting among
/// `ntrees` trees (Section 7.3): optional run-length coding
/// of zeros, then optional inverse move-to-front transform.
fn read_context_map(
    br: &mut BitReader,
    size: usize,
    ntrees: usize,
) -> Result<Vec<u8>> {
    if ntrees == 1 {
        return Ok(vec![0u8; size]);
    }
    let rlemax = if br.bit()? == 1 {
        br.bits(4)? as usize + 1
    } else {
        0
    };
    let code = read_prefix_code(br, ntrees + rlemax)?;
    let mut map = vec![0u8; size];
    let mut i = 0usize;
    while i < size {
        let s = code.decode(br)? as usize;
        if s == 0 {
            i += 1;
        } else if s <= rlemax {
            let run = (1usize << s) + br.bits(s as u32)? as usize;
            if i + run > size {
                return Err("brotli: context map run too long");
            }
            i += run;
        } else {
            map[i] = (s - rlemax) as u8;
            i += 1;
        }
    }
    if br.bit()? == 1 {
        // Inverse move-to-front.
        let mut mtf = [0u8; 256];
        for (i, v) in mtf.iter_mut().enumerate() {
            *v = i as u8;
        }
        for entry in map.iter_mut() {
            let k = *entry as usize;
            let v = mtf[k];
            mtf.copy_within(0..k, 1);
            mtf[0] = v;
            *entry = v;
        }
    }
    if map.iter().any(|&v| v as usize >= ntrees) {
        return Err("brotli: context map tree out of range");
    }
    Ok(map)
}

/// Block-type switching state for one category (literals,
/// commands or distances) within a meta-block (Section 6).
struct BlockState {
    n: usize,
    cur: usize,
    prev: usize,
    left: u32,
    type_code: Option<PrefixCode>,
    count_code: Option<PrefixCode>,
}

impl BlockState {
    fn new(br: &mut BitReader) -> Result<BlockState> {
        let n = read_count(br)?;
        let mut state = BlockState {
            n,
            cur: 0,
            prev: 1,
            left: u32::MAX,
            type_code: None,
            count_code: None,
        };
        if n >= 2 {
            state.type_code = Some(read_prefix_code(br, n + 2)?);
            state.count_code = Some(read_prefix_code(br, 26)?);
            state.left = state.read_block_count(br)?;
        }
        Ok(state)
    }

    fn read_block_count(&self, br: &mut BitReader) -> Result<u32> {
        let c = self.count_code.as_ref().unwrap().decode(br)? as usize;
        Ok(BLOCK_BASE[c] + br.bits(BLOCK_EXTRA[c])?)
    }

    /// Account for one element; switch block type first if the
    /// current block is exhausted. Returns the block type.
    fn step(&mut self, br: &mut BitReader) -> Result<usize> {
        if self.left == 0 {
            let t = self.type_code.as_ref().unwrap().decode(br)? as usize;
            let t = match t {
                0 => self.prev,
                1 => (self.cur + 1) % self.n,
                _ => t - 2,
            };
            if t >= self.n {
                return Err("brotli: block type out of range");
            }
            self.prev = self.cur;
            self.cur = t;
            self.left = self.read_block_count(br)?;
        }
        self.left -= 1;
        Ok(self.cur)
    }
}

/// Distance for distance code `k` (Section 4). `ring` holds
/// the last four distances, oldest first; ring[3] is the most
/// recent. Codes 0..16 are the short codes over the ring.
fn distance(
    br: &mut BitReader,
    k: usize,
    ring: &[usize; 4],
    npostfix: u32,
    ndirect: usize,
) -> Result<usize> {
    if k < 16 {
        let d = if k < 4 {
            ring[3 - k] as i64
        } else {
            let base = if k < 10 { ring[3] } else { ring[2] } as i64;
            base + [-1, 1, -2, 2, -3, 3][(k - 4) % 6]
        };
        if d <= 0 {
            return Err("brotli: distance not positive");
        }
        return Ok(d as usize);
    }
    if k < 16 + ndirect {
        return Ok(k - 15);
    }
    let c = k - ndirect - 16;
    let nbits = 1 + (c >> (npostfix + 1)) as u32;
    let hcode = c >> npostfix;
    let lcode = c & ((1usize << npostfix) - 1);
    let offset = ((2 + (hcode & 1)) << nbits) - 4;
    Ok(((offset + br.bits(nbits)? as usize) << npostfix)
        + lcode
        + ndirect
        + 1)
}

/// "Ferment" (capitalise) the letter at `word[i]`, returning
/// how many bytes it spans. Handles the UTF-8 lead-byte cases
/// of RFC 7932 Section 8.
fn ferment(word: &mut [u8], i: usize) -> usize {
    if word[i] < 192 {
        if word[i].is_ascii_lowercase() {
            word[i] ^= 32;
        }
        1
    } else if word[i] < 224 {
        if i + 1 < word.len() {
            word[i + 1] ^= 32;
        }
        2
    } else {
        if i + 2 < word.len() {
            word[i + 2] ^= 5;
        }
        3
    }
}

/// The static-dictionary word for copy length `length` and
/// word id, with its transform applied, appended to `out`.
/// Returns the number of bytes appended.
fn dictionary_word(
    out: &mut Vec<u8>,
    length: usize,
    word_id: usize,
) -> Result<usize> {
    if !(4..=24).contains(&length) {
        return Err("brotli: bad dictionary word length");
    }
    let nbits = NDBITS[length];
    let index = word_id & ((1usize << nbits) - 1);
    let transform_id = word_id >> nbits;
    if transform_id >= TRANSFORMS.len() {
        return Err("brotli: bad dictionary transform");
    }
    let start = DOFFSET[length] + index * length;
    let mut word: Vec<u8> =
        DICTIONARY[start..start + length].to_vec();
    let (prefix, kind, suffix) = TRANSFORMS[transform_id];
    match kind {
        0 => {}
        1..=9 => {
            let keep = word.len().saturating_sub(kind as usize);
            word.truncate(keep);
        }
        10 => {
            if !word.is_empty() {
                ferment(&mut word, 0);
            }
        }
        11 => {
            let mut i = 0;
            while i < word.len() {
                i += ferment(&mut word, i);
            }
        }
        _ => {
            let skip = core::cmp::min(word.len(), (kind - 11) as usize);
            word.drain(..skip);
        }
    }
    let total = prefix.len() + word.len() + suffix.len();
    out.extend_from_slice(prefix);
    out.extend_from_slice(&word);
    out.extend_from_slice(suffix);
    Ok(total)
}

/// Decode one compressed meta-block producing `mlen` bytes.
#[allow(clippy::too_many_arguments)]
fn compressed_meta_block(
    br: &mut BitReader,
    out: &mut Vec<u8>,
    mlen: usize,
    ring: &mut [usize; 4],
    window: usize,
) -> Result<()> {
    let mut lit_blocks = BlockState::new(br)?;
    let mut cmd_blocks = BlockState::new(br)?;
    let mut dst_blocks = BlockState::new(br)?;
    let npostfix = br.bits(2)?;
    let ndirect = (br.bits(4)? << npostfix) as usize;
    let mut modes = Vec::with_capacity(lit_blocks.n);
    for _ in 0..lit_blocks.n {
        modes.push(br.bits(2)?);
    }
    let ntreesl = read_count(br)?;
    let cmapl = read_context_map(br, 64 * lit_blocks.n, ntreesl)?;
    let ntreesd = read_count(br)?;
    let cmapd = read_context_map(br, 4 * dst_blocks.n, ntreesd)?;
    let mut lit_codes = Vec::with_capacity(ntreesl);
    for _ in 0..ntreesl {
        lit_codes.push(read_prefix_code(br, 256)?);
    }
    let mut cmd_codes = Vec::with_capacity(cmd_blocks.n);
    for _ in 0..cmd_blocks.n {
        cmd_codes.push(read_prefix_code(br, 704)?);
    }
    let dst_alphabet = 16 + ndirect + (48usize << npostfix);
    let mut dst_codes = Vec::with_capacity(ntreesd);
    for _ in 0..ntreesd {
        dst_codes.push(read_prefix_code(br, dst_alphabet)?);
    }

    let end = out.len() + mlen;
    while out.len() < end {
        let cmd_type = cmd_blocks.step(br)?;
        let code = cmd_codes[cmd_type].decode(br)? as usize;
        let (ibase, cbase) = CELLS[code >> 6];
        let ic = ibase + ((code >> 3) & 7);
        let cc = cbase + (code & 7);
        let ilen =
            INSERT_BASE[ic] as usize + br.bits(INSERT_EXTRA[ic])? as usize;
        let clen =
            COPY_BASE[cc] as usize + br.bits(COPY_EXTRA[cc])? as usize;
        if ilen > end - out.len() {
            return Err("brotli: insert past meta-block end");
        }
        for _ in 0..ilen {
            let t = lit_blocks.step(br)?;
            let n = out.len();
            let p1 = if n > 0 { out[n - 1] } else { 0 };
            let p2 = if n > 1 { out[n - 2] } else { 0 };
            let ctx = literal_context(modes[t], p1, p2);
            let tree = cmapl[64 * t + ctx] as usize;
            let lit = lit_codes[tree].decode(br)?;
            out.push(lit as u8);
        }
        if out.len() == end {
            break;
        }
        // Symbols below 128 reuse the most recent distance and
        // transmit no distance code.
        let (d, explicit, k) = if code < 128 {
            (ring[3], false, 0usize)
        } else {
            let t = dst_blocks.step(br)?;
            let ctx = core::cmp::min(clen, 5) - 2;
            let tree = cmapd[4 * t + ctx] as usize;
            let k = dst_codes[tree].decode(br)? as usize;
            (distance(br, k, ring, npostfix, ndirect)?, true, k)
        };
        let max_d = core::cmp::min(window, out.len());
        if d <= max_d {
            if explicit && k != 0 {
                ring.copy_within(1..4, 0);
                ring[3] = d;
            }
            if clen > end - out.len() {
                return Err("brotli: copy past meta-block end");
            }
            let start = out.len() - d;
            for i in 0..clen {
                let b = out[start + i];
                out.push(b);
            }
        } else {
            // Distance past the start of the output names a
            // static-dictionary word; the copy length is the
            // dictionary word length.
            let before = out.len();
            let produced = dictionary_word(out, clen, d - max_d - 1)?;
            if before + produced > end {
                return Err("brotli: dictionary word past meta-block end");
            }
        }
    }
    Ok(())
}

/// Decompress a complete Brotli stream, refusing to produce
/// more than `max_out` bytes.
pub fn brotli_decompress(data: &[u8], max_out: usize) -> Result<Vec<u8>> {
    let mut br = BitReader::new(data);
    // Window size header (Section 9.1).
    let wbits = if br.bit()? == 0 {
        16
    } else {
        let n = br.bits(3)?;
        if n != 0 {
            17 + n
        } else {
            let m = br.bits(3)?;
            match m {
                0 => 17,
                1 => return Err("brotli: invalid window size"),
                _ => 8 + m,
            }
        }
    };
    let window = (1usize << wbits) - 16;
    let mut out: Vec<u8> = Vec::new();
    // Ring of the last four distances, oldest first. The
    // initial values are fixed by the format.
    let mut ring: [usize; 4] = [16, 15, 11, 4];
    loop {
        let islast = br.bit()?;
        if islast == 1 && br.bit()? == 1 {
            break; // ISLASTEMPTY
        }
        let mnibbles = br.bits(2)?;
        if mnibbles == 3 {
            // Metadata meta-block: skipped bytes.
            if br.bit()? != 0 {
                return Err("brotli: metadata reserved bit set");
            }
            let nbytes = br.bits(2)?;
            let mut skip = 0usize;
            if nbytes > 0 {
                skip = br.bits(8 * nbytes)? as usize;
                if nbytes > 1 && (skip >> (8 * nbytes - 8)) == 0 {
                    return Err("brotli: bad metadata length");
                }
                skip += 1;
            }
            br.align()?;
            br.take(skip)?;
            if islast == 1 {
                break;
            }
            continue;
        }
        let nibbles = mnibbles + 4;
        let mlen_minus1 = br.bits(4 * nibbles)?;
        if nibbles > 4 && (mlen_minus1 >> (4 * nibbles - 4)) == 0 {
            return Err("brotli: MLEN top nibble zero");
        }
        let mlen = mlen_minus1 as usize + 1;
        if out.len() + mlen > max_out {
            return Err("brotli: output too large");
        }
        if islast == 0 && br.bit()? == 1 {
            // Uncompressed meta-block.
            br.align()?;
            let bytes = br.take(mlen)?;
            out.extend_from_slice(bytes);
            continue;
        }
        compressed_meta_block(&mut br, &mut out, mlen, &mut ring, window)?;
        if islast == 1 {
            break;
        }
    }
    br.finish()?;
    Ok(out)
}
