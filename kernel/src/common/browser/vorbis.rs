//! Vorbis audio decoder (Vorbis I spec), in-tree, no
//! crates. Slice 14 of the WebM audio programme: the
//! codec that was inventoried-only and silent while
//! Opus slices 1-13 landed.
//!
//! What is implemented, bounds-checked throughout:
//! - Identification / comment / setup headers, both as
//!   the three packets an Ogg stream carries and as the
//!   Xiph-laced CodecPrivate a WebM `A_VORBIS` track
//!   carries (count byte, two Xiph-coded header sizes,
//!   then the three headers concatenated).
//! - Setup: codebooks (ordered / sparse length lists,
//!   lookup types 0/1/2, sequence flag), time-domain
//!   transforms (must be 0), floors (type 1 fully;
//!   type 0 is parsed and then named as unsupported at
//!   decode time -- libvorbis has emitted floor 1 for
//!   every normal sample rate for decades), residues
//!   (types 0, 1 and 2), mappings (type 0 with submaps
//!   and channel coupling) and modes.
//! - Audio packets: mode / window flags, floor-1 curve
//!   synthesis (partition classes, subclass books,
//!   neighbour prediction, render_line), residue
//!   classification + staged VQ decode, inverse
//!   coupling, floor/residue dot product, IMDCT,
//!   Vorbis window (long/short/asymmetric) and
//!   overlap-add. Output is interleaved f32 PCM at the
//!   stream's native sample rate; the player resamples
//!   to the 48 kHz sink.
//!
//! Honest limits: floor 0 packets error by name (the
//! streaming player silence-pads them, counted); more
//! than 8 channels is rejected at setup; the IMDCT is
//! the direct O(n^2/2) form, interleaved four output
//! samples at a time with tabulated windows and
//! floor ramp since slice 15 (bit-exact; an FFT
//! IMDCT would change rounding). Nothing is faked:
//! a packet either decodes through the full chain or
//! returns a named error.

use super::imdct_fft::{dct4_via_fft, C32, FftPlan};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

// ---------- small math helpers (no libm in kernel) ----------

fn sin_cos_f64(x: f64) -> (f64, f64) {
    const PI: f64 = core::f64::consts::PI;
    let mut r = x;
    let turns = (r / (2.0 * PI)) as i64;
    r -= turns as f64 * 2.0 * PI;
    if r > PI {
        r -= 2.0 * PI;
    } else if r < -PI {
        r += 2.0 * PI;
    }
    let r2 = r * r;
    let mut s = r;
    let mut term = r;
    for n in 1..12 {
        term *= -r2 / ((2 * n) * (2 * n + 1)) as f64;
        s += term;
    }
    let mut c = 1.0f64;
    let mut term = 1.0f64;
    for n in 1..12 {
        term *= -r2 / ((2 * n - 1) * (2 * n)) as f64;
        c += term;
    }
    (s, c)
}

fn exp_f64(x: f64) -> f64 {
    // exp via 2^(x/ln2), split integer/fraction.
    let y = x / core::f64::consts::LN_2;
    let i = y as i64
        - if y < 0.0 && y != y as i64 as f64 {
            1
        } else {
            0
        };
    let f = y - i as f64; // [0,1)
    let t = (f - 0.5) * core::f64::consts::LN_2;
    let mut e = 1.0f64;
    let mut term = 1.0f64;
    for n in 1..14 {
        term *= t / n as f64;
        e += term;
    }
    let e = e * core::f64::consts::SQRT_2;
    if i < -1022 || i > 1023 {
        return if i < 0 { 0.0 } else { f64::INFINITY };
    }
    e * f64::from_bits(((i + 1023) as u64) << 52)
}

/// floor1 inverse-dB table value: the spec table is
/// a constant-ratio ramp (140 dB over 256 steps)
/// topping out near 0.94, i.e. exp((v-255)*step) with
/// step = ln(10)*140/(20*255) ~= 0.06296. Verified
/// against libvorbis fixtures: overall gain within
/// 0.02% and max sample difference 4e-5.
fn floor1_inverse_db(v: i32) -> f32 {
    let v = v.clamp(0, 255);
    exp_f64((v as f64 - 255.0) * 0.062_96) as f32
}

pub fn ilog(x: u32) -> u32 {
    let mut r = 0;
    let mut v = x;
    while v > 0 {
        r += 1;
        v >>= 1;
    }
    r
}

fn float32_unpack(x: u32) -> f32 {
    let mantissa = (x & 0x001f_ffff) as i32;
    let sign = if x & 0x8000_0000 != 0 { -1 } else { 1 };
    let exponent = ((x >> 21) & 0x3ff) as i32;
    (sign * mantissa) as f32 * exp_f64((exponent - 788) as f64 * core::f64::consts::LN_2) as f32
}

fn lookup1_values(entries: u32, dimensions: u32) -> u32 {
    // Greatest r with r^dimensions <= entries.
    let mut r = 0u32;
    loop {
        let next = r + 1;
        let mut p: u64 = 1;
        for _ in 0..dimensions {
            p *= next as u64;
            if p > entries as u64 {
                break;
            }
        }
        if p > entries as u64 {
            return r;
        }
        r = next;
    }
}

// ---------- bit reader (LSB first) ----------

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // bit position
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader { data, pos: 0 }
    }
    fn read(&mut self, bits: u32) -> Option<u32> {
        if bits == 0 {
            return Some(0);
        }
        if bits > 32 || self.pos + bits as usize > self.data.len() * 8 {
            return None;
        }
        let mut v: u32 = 0;
        for i in 0..bits {
            let p = self.pos + i as usize;
            let bit = (self.data[p / 8] >> (p % 8)) & 1;
            v |= (bit as u32) << i;
        }
        self.pos += bits as usize;
        Some(v)
    }
    fn read1(&mut self) -> Option<bool> {
        self.read(1).map(|v| v != 0)
    }
}

// ---------- codebooks ----------

#[derive(Debug, Clone)]
struct Codebook {
    dimensions: usize,
    entries: usize,
    /// Huffman decode trie: child[node][bit], entry at
    /// node (-1 = internal / none). Stream bits walk
    /// the trie directly (Vorbis codewords are packed
    /// so the first bit read is the first path bit).
    child: Vec<[i32; 2]>,
    entry_at: Vec<i32>,
    lookup_type: u32,
    lookup_values: usize,
    min_value: f32,
    delta_value: f32,
    sequence_p: bool,
    multiplicands: Vec<u32>,
}

impl Codebook {
    fn decode_scalar(&self, br: &mut BitReader) -> Option<u32> {
        if self.child.is_empty() {
            return None;
        }
        let mut node = 0usize;
        loop {
            let e = self.entry_at[node];
            if e >= 0 {
                return Some(e as u32);
            }
            let bit = br.read(1)? as usize;
            let next = self.child[node][bit];
            if next < 0 {
                return None;
            }
            node = next as usize;
        }
    }
    /// Decode one VQ vector into `out` (length =
    /// dimensions). Lookup type 0 yields zeros (only
    /// the entry number carries information there).
    fn decode_vq(&self, br: &mut BitReader, out: &mut [f32]) -> Option<()> {
        let entry = self.decode_scalar(br)? as usize;
        match self.lookup_type {
            0 => {
                for v in out.iter_mut() {
                    *v = 0.0;
                }
            }
            1 => {
                let mut divisor = 1usize;
                let mut last = 0.0f32;
                for v in out.iter_mut() {
                    let off = (entry / divisor) % self.lookup_values;
                    let val =
                        self.multiplicands[off] as f32 * self.delta_value + self.min_value + last;
                    *v = val;
                    if self.sequence_p {
                        last = val;
                    }
                    divisor *= self.lookup_values;
                }
            }
            2 => {
                let mut last = 0.0f32;
                for (j, v) in out.iter_mut().enumerate() {
                    let off = entry * self.dimensions + j;
                    let val =
                        self.multiplicands[off] as f32 * self.delta_value + self.min_value + last;
                    *v = val;
                    if self.sequence_p {
                        last = val;
                    }
                }
            }
            _ => return None,
        }
        Some(())
    }
}

/// Assign Vorbis codewords for the given entry lengths
/// (0 = unused) and build the decode trie. Assignment
/// is in entry order: each entry takes the smallest
/// codeword of its length (lexicographically, first
/// path bit most significant) that neither extends nor
/// is extended by an already-assigned codeword -- the
/// spec's marker algorithm outcome.
fn build_trie(lengths: &[u32]) -> Option<(Vec<[i32; 2]>, Vec<i32>)> {
    let mut child: Vec<[i32; 2]> = vec![[-1, -1]];
    let mut entry_at: Vec<i32> = vec![-1];
    // has_descendant[node]: a terminal exists below it.
    let mut has_desc: Vec<bool> = vec![false];

    fn find_path(
        child: &[[i32; 2]],
        entry_at: &[i32],
        has_desc: &[bool],
        node: Option<usize>,
        remaining: u32,
        path: &mut Vec<u8>,
        budget: &mut u32,
    ) -> bool {
        // Crafted length lists must not turn the
        // assignment search exponential.
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        if remaining == 0 {
            return match node {
                None => true,
                Some(n) => entry_at[n] < 0 && !has_desc[n],
            };
        }
        if let Some(n) = node {
            if entry_at[n] >= 0 {
                return false;
            }
        }
        for bit in 0..2u8 {
            let next = match node {
                None => None,
                Some(n) => {
                    let c = child[n][bit as usize];
                    if c < 0 {
                        None
                    } else {
                        Some(c as usize)
                    }
                }
            };
            path.push(bit);
            if find_path(child, entry_at, has_desc, next, remaining - 1, path, budget) {
                return true;
            }
            path.pop();
        }
        false
    }

    for (entry, &len) in lengths.iter().enumerate() {
        if len == 0 {
            continue;
        }
        if len > 32 {
            return None;
        }
        let mut path: Vec<u8> = Vec::new();
        let mut budget: u32 = 1_000_000;
        if !find_path(
            &child,
            &entry_at,
            &has_desc,
            Some(0),
            len,
            &mut path,
            &mut budget,
        ) {
            return None; // overpopulated codebook
        }
        let mut node = 0usize;
        let mut ancestors = vec![0usize];
        for &bit in &path {
            let next = child[node][bit as usize];
            if next < 0 {
                child.push([-1, -1]);
                entry_at.push(-1);
                has_desc.push(false);
                let idx = child.len() - 1;
                child[node][bit as usize] = idx as i32;
                node = idx;
            } else {
                node = next as usize;
            }
            ancestors.push(node);
        }
        if entry_at[node] >= 0 {
            return None;
        }
        entry_at[node] = entry as i32;
        for a in ancestors {
            if a != node {
                has_desc[a] = true;
            }
        }
    }
    Some((child, entry_at))
}

fn parse_codebook(br: &mut BitReader) -> Result<Codebook, &'static str> {
    if br.read(24) != Some(0x56_43_42) {
        return Err("vorbis: codebook sync missing");
    }
    let dimensions = br.read(16).ok_or("vorbis: setup truncated")? as usize;
    let entries = br.read(24).ok_or("vorbis: setup truncated")? as usize;
    if dimensions == 0 || dimensions > 64 || entries == 0 || entries > (1 << 18) {
        return Err("vorbis: codebook size out of range");
    }
    let mut lengths = vec![0u32; entries];
    if br.read1().ok_or("vorbis: setup truncated")? {
        // Ordered lengths.
        let mut current_entry = 0usize;
        let mut current_length = br.read(5).ok_or("vorbis: setup truncated")? + 1;
        while current_entry < entries {
            let number = br
                .read(ilog((entries - current_entry) as u32))
                .ok_or("vorbis: setup truncated")? as usize;
            if current_entry + number > entries || current_length > 32 {
                return Err("vorbis: ordered codebook lengths overrun");
            }
            for l in lengths.iter_mut().skip(current_entry).take(number) {
                *l = current_length;
            }
            current_entry += number;
            current_length += 1;
        }
    } else {
        let sparse = br.read1().ok_or("vorbis: setup truncated")?;
        for l in lengths.iter_mut() {
            if sparse {
                if br.read1().ok_or("vorbis: setup truncated")? {
                    *l = br.read(5).ok_or("vorbis: setup truncated")? + 1;
                }
            } else {
                *l = br.read(5).ok_or("vorbis: setup truncated")? + 1;
            }
        }
    }
    let lookup_type = br.read(4).ok_or("vorbis: setup truncated")?;
    let (mut min_value, mut delta_value, mut sequence_p) = (0.0f32, 0.0f32, false);
    let mut multiplicands: Vec<u32> = Vec::new();
    let mut lookup_values = 0usize;
    if lookup_type > 0 {
        if lookup_type > 2 {
            return Err("vorbis: codebook lookup type invalid");
        }
        min_value = float32_unpack(br.read(32).ok_or("vorbis: setup truncated")?);
        delta_value = float32_unpack(br.read(32).ok_or("vorbis: setup truncated")?);
        let value_bits = br.read(4).ok_or("vorbis: setup truncated")? + 1;
        sequence_p = br.read1().ok_or("vorbis: setup truncated")?;
        lookup_values = if lookup_type == 1 {
            lookup1_values(entries as u32, dimensions as u32) as usize
        } else {
            entries * dimensions
        };
        if lookup_values > (1 << 20) {
            return Err("vorbis: codebook lookup too large");
        }
        multiplicands.reserve(lookup_values);
        for _ in 0..lookup_values {
            multiplicands.push(br.read(value_bits).ok_or("vorbis: setup truncated")?);
        }
    }
    let (child, entry_at) = build_trie(&lengths).ok_or("vorbis: codebook overpopulated")?;
    Ok(Codebook {
        dimensions,
        entries,
        child,
        entry_at,
        lookup_type,
        lookup_values,
        min_value,
        delta_value,
        sequence_p,
        multiplicands,
    })
}

// ---------- floors ----------

#[derive(Debug, Clone)]
struct Floor1Class {
    dimensions: usize,
    subclasses: u32,
    masterbook: usize,
    subclass_books: Vec<i32>, // -1 = none
}

#[derive(Debug, Clone)]
struct Floor1 {
    partitions: Vec<usize>, // class per partition
    classes: Vec<Floor1Class>,
    multiplier: i32, // 1..=4
    range: i32,      // 256/128/86/64 by multiplier
    x_list: Vec<i32>,
    sorted: Vec<usize>, // indices sorted by x
    low_neighbor: Vec<i32>,
    high_neighbor: Vec<i32>,
}

#[derive(Debug, Clone)]
enum Floor {
    Zero {
        #[allow(dead_code)]
        order: usize,
    },
    One(Floor1),
}

fn parse_floor(br: &mut BitReader, codebooks: usize) -> Result<Floor, &'static str> {
    let kind = br.read(16).ok_or("vorbis: setup truncated")?;
    match kind {
        0 => {
            let order = br.read(8).ok_or("vorbis: setup truncated")? as usize;
            let _rate = br.read(16).ok_or("vorbis: setup truncated")?;
            let _bark_map_size = br.read(16).ok_or("vorbis: setup truncated")?;
            let _amplitude_bits = br.read(6).ok_or("vorbis: setup truncated")?;
            let _amplitude_offset = br.read(8).ok_or("vorbis: setup truncated")?;
            let number_of_books = br.read(4).ok_or("vorbis: setup truncated")? + 1;
            for _ in 0..number_of_books {
                let book = br.read(8).ok_or("vorbis: setup truncated")? as usize;
                if book >= codebooks {
                    return Err("vorbis: floor0 book out of range");
                }
            }
            Ok(Floor::Zero { order })
        }
        1 => {
            let n_partitions = br.read(5).ok_or("vorbis: setup truncated")? as usize;
            let mut partitions = Vec::with_capacity(n_partitions);
            let mut max_class: i32 = -1;
            for _ in 0..n_partitions {
                let c = br.read(4).ok_or("vorbis: setup truncated")? as usize;
                max_class = max_class.max(c as i32);
                partitions.push(c);
            }
            let mut classes: Vec<Floor1Class> = Vec::new();
            for _ in 0..=max_class {
                let dimensions = br.read(3).ok_or("vorbis: setup truncated")? as usize + 1;
                let subclasses = br.read(2).ok_or("vorbis: setup truncated")?;
                let masterbook = if subclasses != 0 {
                    let b = br.read(8).ok_or("vorbis: setup truncated")? as usize;
                    if b >= codebooks {
                        return Err("vorbis: floor1 masterbook out of range");
                    }
                    b
                } else {
                    0
                };
                let mut subclass_books = Vec::new();
                for _ in 0..(1usize << subclasses) {
                    let b = br.read(8).ok_or("vorbis: setup truncated")? as i32 - 1;
                    if b >= codebooks as i32 {
                        return Err("vorbis: floor1 subclass book out of range");
                    }
                    subclass_books.push(b);
                }
                classes.push(Floor1Class {
                    dimensions,
                    subclasses,
                    masterbook,
                    subclass_books,
                });
            }
            let multiplier = br.read(2).ok_or("vorbis: setup truncated")? as i32 + 1;
            let rangebits = br.read(4).ok_or("vorbis: setup truncated")?;
            let range = [256, 128, 86, 64][(multiplier - 1) as usize];
            let mut x_list: Vec<i32> = vec![0, 1 << rangebits];
            for &class in &partitions {
                for _ in 0..classes[class].dimensions {
                    x_list.push(br.read(rangebits).ok_or("vorbis: setup truncated")? as i32);
                }
            }
            if x_list.len() > 1024 {
                return Err("vorbis: floor1 x list too large");
            }
            // X values must be distinct (neighbour
            // prediction assumes it; a crafted setup
            // with duplicates would otherwise have no
            // low/high neighbour for some point).
            {
                let mut sorted_x = x_list.clone();
                sorted_x.sort_unstable();
                if sorted_x.windows(2).any(|w| w[0] == w[1]) {
                    return Err("vorbis: floor1 x list has duplicates");
                }
            }
            // Neighbours among earlier indices (spec
            // 7.2.3): low = largest x below x[i], high =
            // smallest x above x[i], indices < i only.
            let n = x_list.len();
            let mut low_neighbor = vec![-1i32; n];
            let mut high_neighbor = vec![-1i32; n];
            for i in 2..n {
                let (mut lo, mut hi) = (-1i32, -1i32);
                for j in 0..i {
                    if x_list[j] < x_list[i] && (lo < 0 || x_list[j] > x_list[lo as usize]) {
                        lo = j as i32;
                    }
                    if x_list[j] > x_list[i] && (hi < 0 || x_list[j] < x_list[hi as usize]) {
                        hi = j as i32;
                    }
                }
                low_neighbor[i] = lo;
                high_neighbor[i] = hi;
            }
            let mut sorted: Vec<usize> = (0..n).collect();
            sorted.sort_by_key(|&i| x_list[i]);
            Ok(Floor::One(Floor1 {
                partitions,
                classes,
                multiplier,
                range,
                x_list,
                sorted,
                low_neighbor,
                high_neighbor,
            }))
        }
        _ => Err("vorbis: floor type invalid"),
    }
}

fn render_point(x0: i32, x1: i32, y0: i32, y1: i32, x: i32) -> i32 {
    let dy = y1 - y0;
    let adx = x1 - x0;
    let ady = dy.abs();
    let err = ady * (x - x0);
    let off = err / adx;
    if dy < 0 {
        y0 - off
    } else {
        y0 + off
    }
}

fn render_line(x0: i32, x1: i32, y0: i32, y1: i32, out: &mut [i32]) {
    if x1 <= x0 {
        return;
    }
    let dy = y1 - y0;
    let adx = x1 - x0;
    let mut ady = dy.abs();
    let base = dy / adx;
    let sy = if dy < 0 { -1 } else { 1 };
    ady -= base.abs() * adx;
    let mut err = 0i32;
    let mut y = y0;
    let mut x = x0;
    while x < x1 {
        if x >= 0 && (x as usize) < out.len() {
            out[x as usize] = y;
        }
        err += ady;
        if err >= adx {
            err -= adx;
            y += sy;
        }
        y += base;
        x += 1;
    }
}

/// Decode a floor-1 curve into `out` (length block/2).
/// Returns false when the packet says the floor is
/// zero (silent channel; residue is not decoded).
fn decode_floor1(
    floor: &Floor1,
    codebooks: &[Codebook],
    inverse_db: &[f32; 256],
    br: &mut BitReader,
    out: &mut [f32],
) -> Result<bool, &'static str> {
    if !br.read1().ok_or("vorbis: audio packet truncated")? {
        for v in out.iter_mut() {
            *v = 0.0;
        }
        return Ok(false);
    }
    let n = floor.x_list.len();
    let ybits = ilog((floor.range - 1) as u32);
    let mut y = vec![0i32; n];
    y[0] = br.read(ybits).ok_or("vorbis: audio packet truncated")? as i32;
    y[1] = br.read(ybits).ok_or("vorbis: audio packet truncated")? as i32;
    let mut offset = 2usize;
    for &class_idx in &floor.partitions {
        let class = &floor.classes[class_idx];
        let cbits = class.subclasses;
        let csub = (1u32 << cbits) - 1;
        let mut cval = 0u32;
        if cbits > 0 {
            cval = codebooks[class.masterbook]
                .decode_scalar(br)
                .ok_or("vorbis: floor1 masterbook decode failed")?;
        }
        for _ in 0..class.dimensions {
            let book = class.subclass_books[(cval & csub) as usize];
            cval >>= cbits;
            if book >= 0 {
                y[offset] = codebooks[book as usize]
                    .decode_scalar(br)
                    .ok_or("vorbis: floor1 subclass decode failed")?
                    as i32;
            } else {
                y[offset] = 0;
            }
            offset += 1;
        }
    }
    // Amplitude synthesis: neighbour prediction +
    // the spec's val/room unfolding.
    let mut y_final = vec![0i32; n];
    let mut step2 = vec![false; n];
    y_final[0] = y[0];
    y_final[1] = y[1];
    step2[0] = true;
    step2[1] = true;
    for i in 2..n {
        let lo = floor.low_neighbor[i] as usize;
        let hi = floor.high_neighbor[i] as usize;
        let predicted = render_point(
            floor.x_list[lo],
            floor.x_list[hi],
            y_final[lo],
            y_final[hi],
            floor.x_list[i],
        );
        let val = y[i];
        if val != 0 {
            step2[lo] = true;
            step2[hi] = true;
            step2[i] = true;
            let highroom = floor.range - predicted;
            let lowroom = predicted;
            let room = if highroom < lowroom {
                highroom * 2
            } else {
                lowroom * 2
            };
            y_final[i] = if val < room {
                if val & 1 != 0 {
                    predicted - ((val + 1) >> 1)
                } else {
                    predicted + (val >> 1)
                }
            } else if highroom > lowroom {
                // Past the nearer edge the remaining
                // values continue sequentially on the
                // far side (val == room maps to the
                // first uncovered value above).
                val - lowroom + predicted
            } else {
                predicted - val + highroom - 1
            };
        } else {
            y_final[i] = predicted;
        }
    }
    // Curve rendering in x order.
    let mut curve = vec![0i32; out.len()];
    let mut lx = 0i32;
    let mut ly = y_final[floor.sorted[0]] * floor.multiplier;
    for &idx in floor.sorted.iter().skip(1) {
        if step2[idx] {
            let hx = floor.x_list[idx];
            let hy = y_final[idx] * floor.multiplier;
            render_line(lx, hx, ly, hy, &mut curve);
            lx = hx;
            ly = hy;
        }
    }
    // Fill past the last drawn point with its value.
    let mut x = lx.max(0) as usize;
    while x < curve.len() {
        curve[x] = ly;
        x += 1;
    }
    // Slice 15: the 256-entry inverse-dB ramp is
    // tabulated once per decoder (exact same values
    // floor1_inverse_db computes) instead of an
    // exp() per bin per channel per packet.
    for (o, &c) in out.iter_mut().zip(curve.iter()) {
        *o = inverse_db[c.clamp(0, 255) as usize];
    }
    Ok(true)
}

// ---------- residues ----------

#[derive(Debug, Clone)]
struct Residue {
    kind: u32, // 0, 1, 2
    begin: usize,
    end: usize,
    partition_size: usize,
    classifications: usize,
    classbook: usize,
    cascade: Vec<u32>,
    books: Vec<[i32; 8]>, // per classification, per stage; -1 none
}

fn parse_residue(br: &mut BitReader, codebooks: usize) -> Result<Residue, &'static str> {
    let kind = br.read(16).ok_or("vorbis: setup truncated")?;
    if kind > 2 {
        return Err("vorbis: residue type invalid");
    }
    let begin = br.read(24).ok_or("vorbis: setup truncated")? as usize;
    let end = br.read(24).ok_or("vorbis: setup truncated")? as usize;
    let partition_size = br.read(24).ok_or("vorbis: setup truncated")? as usize + 1;
    let classifications = br.read(6).ok_or("vorbis: setup truncated")? as usize + 1;
    let classbook = br.read(8).ok_or("vorbis: setup truncated")? as usize;
    if classbook >= codebooks || end < begin {
        return Err("vorbis: residue setup invalid");
    }
    let mut cascade = Vec::with_capacity(classifications);
    for _ in 0..classifications {
        let low = br.read(3).ok_or("vorbis: setup truncated")?;
        let high = if br.read1().ok_or("vorbis: setup truncated")? {
            br.read(5).ok_or("vorbis: setup truncated")?
        } else {
            0
        };
        cascade.push((high << 3) | low);
    }
    let mut books = Vec::with_capacity(classifications);
    for c in 0..classifications {
        let mut stages = [-1i32; 8];
        for (stage, slot) in stages.iter_mut().enumerate() {
            if cascade[c] & (1 << stage) != 0 {
                let b = br.read(8).ok_or("vorbis: setup truncated")? as i32;
                if b >= codebooks as i32 {
                    return Err("vorbis: residue book out of range");
                }
                *slot = b;
            }
        }
        books.push(stages);
    }
    Ok(Residue {
        kind,
        begin,
        end,
        partition_size,
        classifications,
        classbook,
        cascade,
        books,
    })
}

/// Decode one residue partition vector into `vec` at
/// `offset`, `size` samples, per residue type 0/1
/// layout (type 2 is deinterleaved by the caller and
/// decoded as type 1 into the interleaved buffer).
fn decode_residue_partition(
    kind: u32,
    book: &Codebook,
    br: &mut BitReader,
    vec: &mut [f32],
    offset: usize,
    size: usize,
) -> Result<(), &'static str> {
    let dim = book.dimensions;
    if dim == 0 || size % dim != 0 {
        return Err("vorbis: residue partition not divisible by book dimension");
    }
    let mut tmp = vec![0.0f32; dim];
    if kind == 0 {
        let step = size / dim;
        for s in 0..step {
            book.decode_vq(br, &mut tmp)
                .ok_or("vorbis: residue decode failed")?;
            for (i, &v) in tmp.iter().enumerate() {
                let idx = offset + s + i * step;
                if idx < vec.len() {
                    vec[idx] += v;
                }
            }
        }
    } else {
        let mut s = 0;
        while s < size {
            book.decode_vq(br, &mut tmp)
                .ok_or("vorbis: residue decode failed")?;
            for (i, &v) in tmp.iter().enumerate() {
                let idx = offset + s + i;
                if idx < vec.len() {
                    vec[idx] += v;
                }
            }
            s += dim;
        }
    }
    Ok(())
}

/// Full residue decode for a set of channels (one
/// submap). `residue[ch]` is block/2 long (for type 2
/// the caller passes one interleaved buffer as the
/// single channel and deinterleaves afterwards).
/// `do_not_decode[ch]` channels still consume no bits.
fn decode_residue(
    residue: &Residue,
    codebooks: &[Codebook],
    br: &mut BitReader,
    vecs: &mut [Vec<f32>],
    do_not_decode: &[bool],
) -> Result<(), &'static str> {
    let ch = vecs.len();
    let n = if ch > 0 { vecs[0].len() } else { 0 };
    let begin = residue.begin.min(n);
    let end = residue.end.min(n);
    if end <= begin {
        return Ok(());
    }
    let partitions_to_read = (end - begin) / residue.partition_size;
    if partitions_to_read == 0 {
        return Ok(());
    }
    let group = codebooks[residue.classbook].dimensions.max(1);
    let mut classifications = vec![vec![0usize; partitions_to_read + group]; ch];
    // Bitstream order: stage by stage; within a stage,
    // partition group by group (classifications are
    // read in stage 0, one codeword per channel per
    // group, least significant digit = last partition
    // of the group), partition by partition, channel
    // by channel.
    for stage in 0..8usize {
        let mut partition_count = 0usize;
        while partition_count < partitions_to_read {
            if stage == 0 {
                for j in 0..ch {
                    if do_not_decode[j] {
                        continue;
                    }
                    let mut temp = codebooks[residue.classbook]
                        .decode_scalar(br)
                        .ok_or("vorbis: residue classbook decode failed")?
                        as usize;
                    for k in (0..group).rev() {
                        classifications[j][partition_count + k] = temp % residue.classifications;
                        temp /= residue.classifications;
                    }
                }
            }
            for _ in 0..group {
                if partition_count >= partitions_to_read {
                    break;
                }
                for j in 0..ch {
                    if do_not_decode[j] {
                        continue;
                    }
                    let class = classifications[j][partition_count];
                    if residue.cascade[class] & (1 << stage) != 0 {
                        let book_idx = residue.books[class][stage];
                        if book_idx >= 0 {
                            let offset = begin + partition_count * residue.partition_size;
                            decode_residue_partition(
                                residue.kind,
                                &codebooks[book_idx as usize],
                                br,
                                &mut vecs[j],
                                offset,
                                residue.partition_size,
                            )?;
                        }
                    }
                }
                partition_count += 1;
            }
        }
    }
    Ok(())
}

// ---------- mappings / modes / setup ----------

#[derive(Debug, Clone)]
struct Submap {
    floor: usize,
    residue: usize,
}

#[derive(Debug, Clone)]
struct Mapping {
    submaps: Vec<Submap>,
    mux: Vec<usize>,               // per channel
    coupling: Vec<(usize, usize)>, // (magnitude, angle)
}

#[derive(Debug, Clone, Copy)]
struct Mode {
    blockflag: bool,
    mapping: usize,
}

#[derive(Debug, Clone, Default)]
pub struct VorbisInfo {
    pub channels: usize,
    pub sample_rate: u32,
    pub bitrate_maximum: i32,
    pub bitrate_nominal: i32,
    pub bitrate_minimum: i32,
    pub blocksize_short: usize,
    pub blocksize_long: usize,
    pub vendor: String,
    pub comments: usize,
}

struct Setup {
    codebooks: Vec<Codebook>,
    floors: Vec<Floor>,
    residues: Vec<Residue>,
    mappings: Vec<Mapping>,
    modes: Vec<Mode>,
}

fn parse_mapping(
    br: &mut BitReader,
    channels: usize,
    floors: usize,
    residues: usize,
) -> Result<Mapping, &'static str> {
    let kind = br.read(16).ok_or("vorbis: setup truncated")?;
    if kind != 0 {
        return Err("vorbis: mapping type invalid");
    }
    let submaps_count = if br.read1().ok_or("vorbis: setup truncated")? {
        br.read(4).ok_or("vorbis: setup truncated")? as usize + 1
    } else {
        1
    };
    let mut coupling: Vec<(usize, usize)> = Vec::new();
    if br.read1().ok_or("vorbis: setup truncated")? {
        let steps = br.read(8).ok_or("vorbis: setup truncated")? as usize + 1;
        let chbits = ilog((channels - 1) as u32);
        for _ in 0..steps {
            let magnitude = br.read(chbits).ok_or("vorbis: setup truncated")? as usize;
            let angle = br.read(chbits).ok_or("vorbis: setup truncated")? as usize;
            if magnitude >= channels || angle >= channels || magnitude == angle {
                return Err("vorbis: coupling channel invalid");
            }
            coupling.push((magnitude, angle));
        }
    }
    if br.read(2).ok_or("vorbis: setup truncated")? != 0 {
        return Err("vorbis: mapping reserved bits set");
    }
    let mut mux = vec![0usize; channels];
    if submaps_count > 1 {
        for m in mux.iter_mut() {
            *m = br.read(4).ok_or("vorbis: setup truncated")? as usize;
            if *m >= submaps_count {
                return Err("vorbis: mapping mux out of range");
            }
        }
    }
    let mut submaps = Vec::with_capacity(submaps_count);
    for _ in 0..submaps_count {
        let _time_config = br.read(8).ok_or("vorbis: setup truncated")?;
        let floor = br.read(8).ok_or("vorbis: setup truncated")? as usize;
        let residue = br.read(8).ok_or("vorbis: setup truncated")? as usize;
        if floor >= floors || residue >= residues {
            return Err("vorbis: submap floor/residue out of range");
        }
        submaps.push(Submap { floor, residue });
    }
    Ok(Mapping {
        submaps,
        mux,
        coupling,
    })
}

fn parse_setup(data: &[u8], channels: usize) -> Result<Setup, &'static str> {
    let mut br = BitReader::new(data);
    if br.read(8) != Some(5) || &data[1..7] != b"vorbis" {
        return Err("vorbis: setup header signature missing");
    }
    br.pos = 7 * 8;
    let n_codebooks = br.read(8).ok_or("vorbis: setup truncated")? as usize + 1;
    let mut codebooks = Vec::with_capacity(n_codebooks);
    for _ in 0..n_codebooks {
        codebooks.push(parse_codebook(&mut br)?);
    }
    let n_times = br.read(6).ok_or("vorbis: setup truncated")? as usize + 1;
    for _ in 0..n_times {
        if br.read(16).ok_or("vorbis: setup truncated")? != 0 {
            return Err("vorbis: time transform nonzero");
        }
    }
    let n_floors = br.read(6).ok_or("vorbis: setup truncated")? as usize + 1;
    let mut floors = Vec::with_capacity(n_floors);
    for _ in 0..n_floors {
        floors.push(parse_floor(&mut br, n_codebooks)?);
    }
    let n_residues = br.read(6).ok_or("vorbis: setup truncated")? as usize + 1;
    let mut residues = Vec::with_capacity(n_residues);
    for _ in 0..n_residues {
        residues.push(parse_residue(&mut br, n_codebooks)?);
    }
    let n_mappings = br.read(6).ok_or("vorbis: setup truncated")? as usize + 1;
    let mut mappings = Vec::with_capacity(n_mappings);
    for _ in 0..n_mappings {
        mappings.push(parse_mapping(&mut br, channels, n_floors, n_residues)?);
    }
    let n_modes = br.read(6).ok_or("vorbis: setup truncated")? as usize + 1;
    let mut modes = Vec::with_capacity(n_modes);
    for _ in 0..n_modes {
        let blockflag = br.read1().ok_or("vorbis: setup truncated")?;
        if br.read(16).ok_or("vorbis: setup truncated")? != 0 {
            return Err("vorbis: mode window type nonzero");
        }
        if br.read(16).ok_or("vorbis: setup truncated")? != 0 {
            return Err("vorbis: mode transform type nonzero");
        }
        let mapping = br.read(8).ok_or("vorbis: setup truncated")? as usize;
        if mapping >= n_mappings {
            return Err("vorbis: mode mapping out of range");
        }
        modes.push(Mode { blockflag, mapping });
    }
    if !br.read1().ok_or("vorbis: setup truncated")? {
        return Err("vorbis: setup framing bit missing");
    }
    Ok(Setup {
        codebooks,
        floors,
        residues,
        mappings,
        modes,
    })
}

// ---------- headers ----------

fn parse_id_header(data: &[u8]) -> Result<VorbisInfo, &'static str> {
    if data.len() < 30 || data[0] != 1 || &data[1..7] != b"vorbis" {
        return Err("vorbis: identification header signature missing");
    }
    let version = u32::from_le_bytes([data[7], data[8], data[9], data[10]]);
    if version != 0 {
        return Err("vorbis: version nonzero");
    }
    let channels = data[11] as usize;
    if channels == 0 || channels > 8 {
        return Err("vorbis: channel count out of range (1..=8 supported)");
    }
    let sample_rate = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
    if sample_rate == 0 {
        return Err("vorbis: sample rate zero");
    }
    let bitrate_maximum = i32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let bitrate_nominal = i32::from_le_bytes([data[20], data[21], data[22], data[23]]);
    let bitrate_minimum = i32::from_le_bytes([data[24], data[25], data[26], data[27]]);
    let blocksize_short = 1usize << (data[28] & 0x0f);
    let blocksize_long = 1usize << (data[28] >> 4);
    if !(64..=8192).contains(&blocksize_short)
        || !(64..=8192).contains(&blocksize_long)
        || blocksize_short > blocksize_long
    {
        return Err("vorbis: block sizes out of range");
    }
    if data[29] & 1 == 0 {
        return Err("vorbis: id header framing bit missing");
    }
    Ok(VorbisInfo {
        channels,
        sample_rate,
        bitrate_maximum,
        bitrate_nominal,
        bitrate_minimum,
        blocksize_short,
        blocksize_long,
        vendor: String::new(),
        comments: 0,
    })
}

fn parse_comment_header(data: &[u8], info: &mut VorbisInfo) -> Result<(), &'static str> {
    if data.len() < 7 || data[0] != 3 || &data[1..7] != b"vorbis" {
        return Err("vorbis: comment header signature missing");
    }
    let mut pos = 7usize;
    let read_u32 = |data: &[u8], pos: &mut usize| -> Option<u32> {
        let b = data.get(*pos..*pos + 4)?;
        *pos += 4;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let vendor_len = read_u32(data, &mut pos).ok_or("vorbis: comment header truncated")? as usize;
    let vendor = data
        .get(pos..pos + vendor_len)
        .ok_or("vorbis: comment header truncated")?;
    info.vendor = String::from_utf8_lossy(vendor).into_owned();
    pos += vendor_len;
    let count = read_u32(data, &mut pos).ok_or("vorbis: comment header truncated")? as usize;
    if count > 4096 {
        return Err("vorbis: comment count out of range");
    }
    info.comments = count;
    for _ in 0..count {
        let len = read_u32(data, &mut pos).ok_or("vorbis: comment header truncated")? as usize;
        if pos + len > data.len() {
            return Err("vorbis: comment header truncated");
        }
        pos += len;
    }
    if data.get(pos).map(|b| b & 1) != Some(1) {
        return Err("vorbis: comment header framing bit missing");
    }
    Ok(())
}

/// Split a WebM `A_VORBIS` CodecPrivate (Xiph-laced
/// header pack) into the three header packets.
pub fn split_codec_private(data: &[u8]) -> Result<(&[u8], &[u8], &[u8]), &'static str> {
    if data.is_empty() || data[0] != 2 {
        return Err("vorbis: CodecPrivate header count is not 3");
    }
    let mut pos = 1usize;
    let mut sizes = [0usize; 2];
    for size in sizes.iter_mut() {
        loop {
            let b = *data.get(pos).ok_or("vorbis: CodecPrivate truncated")?;
            pos += 1;
            *size += b as usize;
            if b < 255 {
                break;
            }
        }
    }
    let id_end = pos + sizes[0];
    let comment_end = id_end + sizes[1];
    if comment_end > data.len() {
        return Err("vorbis: CodecPrivate header sizes overrun");
    }
    Ok((
        &data[pos..id_end],
        &data[id_end..comment_end],
        &data[comment_end..],
    ))
}

// ---------- decoder ----------

pub struct VorbisDecoder {
    info: VorbisInfo,
    setup: Setup,
    /// Previous windowed block per channel + its size,
    /// for overlap-add. None before the first packet
    /// (which therefore yields no output, as in the
    /// reference decoder).
    prev: Option<(usize, Vec<Vec<f32>>)>,
    pub packets: u64,
    pub short_blocks: u64,
    pub long_blocks: u64,
    /// cos(pi*j/(2n)) tables for the two block sizes
    /// (direct IMDCT fallback, slice 15).
    cos_short: Vec<f32>,
    cos_long: Vec<f32>,
    /// Slice 17: FFT plans for the two block sizes
    /// (DFT size = block size), present only where
    /// the FFT path is taken (power of two, >= 128),
    /// plus reusable work buffers sized for the long
    /// block so decoding allocates nothing per packet
    /// for the transform.
    plan_short: Option<FftPlan>,
    plan_long: Option<FftPlan>,
    fft_data: Vec<C32>,
    fft_scratch: Vec<C32>,
    dct_out: Vec<f32>,
    /// Slice 15: windows tabulated once at setup --
    /// index 0 is the short block, 1..=4 the long
    /// block for (prev, next) neighbour flags
    /// (false/true). Previously window() recomputed
    /// two Taylor sin/cos per sample on every packet.
    /// Values are exactly window()'s.
    windows: [Vec<f32>; 5],
    /// floor1 inverse-dB ramp, tabulated (see
    /// decode_floor1).
    inverse_db: [f32; 256],
}

fn cos_table(n: usize) -> Vec<f32> {
    let mut t = Vec::with_capacity(4 * n);
    for j in 0..4 * n {
        let (_, c) = sin_cos_f64(core::f64::consts::PI * j as f64 / (2.0 * n as f64));
        t.push(c as f32);
    }
    t
}

/// Vorbis window for block size `n` with the given
/// neighbour flags (spec 1.3.2 / 4.3.1).
fn window(n: usize, n_short: usize, n_long: usize, prev_flag: bool, next_flag: bool) -> Vec<f32> {
    let (left_begin, left_end, left_n, right_begin, right_end, right_n);
    if n == n_long && n_long != n_short {
        // prev/next flags are true when the neighbouring
        // block is long (full-length slope); false means
        // a short neighbour and a short slope centred on
        // the quarter point.
        if prev_flag {
            left_begin = 0;
            left_end = n_long / 2;
            left_n = n_long / 2;
        } else {
            left_begin = n_long / 4 - n_short / 4;
            left_end = n_long / 4 + n_short / 4;
            left_n = n_short / 2;
        }
        if next_flag {
            right_begin = n_long / 2;
            right_end = n_long;
            right_n = n_long / 2;
        } else {
            right_begin = n_long * 3 / 4 - n_short / 4;
            right_end = n_long * 3 / 4 + n_short / 4;
            right_n = n_short / 2;
        }
    } else {
        left_begin = 0;
        left_end = n / 2;
        left_n = n / 2;
        right_begin = n / 2;
        right_end = n;
        right_n = n / 2;
    }
    let mut w = vec![0.0f32; n];
    for i in 0..n {
        w[i] = if i < left_begin {
            0.0
        } else if i < left_end {
            let (s, _) = sin_cos_f64(
                core::f64::consts::PI / (2.0 * left_n as f64) * (i - left_begin) as f64
                    + core::f64::consts::PI / (4.0 * left_n as f64),
            );
            // sin(pi/2 * sin^2(pi/(2*left_n)*(i-left_begin+0.5)))
            let (v, _) = sin_cos_f64(core::f64::consts::PI / 2.0 * s * s);
            v as f32
        } else if i < right_begin {
            1.0
        } else if i < right_end {
            let (s, _) = sin_cos_f64(
                core::f64::consts::PI / (2.0 * right_n as f64) * (i - right_begin) as f64
                    + core::f64::consts::PI / (4.0 * right_n as f64)
                    + core::f64::consts::PI / 2.0,
            );
            let (v, _) = sin_cos_f64(core::f64::consts::PI / 2.0 * s * s);
            v as f32
        } else {
            0.0
        };
    }
    w
}

impl VorbisDecoder {
    pub fn from_headers(
        id: &[u8],
        comment: &[u8],
        setup_data: &[u8],
    ) -> Result<VorbisDecoder, &'static str> {
        let mut info = parse_id_header(id)?;
        parse_comment_header(comment, &mut info)?;
        let setup = parse_setup(setup_data, info.channels)?;
        let (bs, bl) = (info.blocksize_short, info.blocksize_long);
        let mut inverse_db = [0.0f32; 256];
        for (v, slot) in inverse_db.iter_mut().enumerate() {
            *slot = floor1_inverse_db(v as i32);
        }
        let plan_for = |n: usize| {
            if n >= 128 && n.is_power_of_two() {
                Some(FftPlan::new(n))
            } else {
                None
            }
        };
        Ok(VorbisDecoder {
            cos_short: cos_table(bs),
            cos_long: cos_table(bl),
            plan_short: plan_for(bs),
            plan_long: plan_for(bl),
            fft_data: vec![(0.0, 0.0); bl],
            fft_scratch: vec![(0.0, 0.0); bl],
            dct_out: vec![0.0; bl / 2],
            windows: [
                window(bs, bs, bl, false, false),
                window(bl, bs, bl, false, false),
                window(bl, bs, bl, false, true),
                window(bl, bs, bl, true, false),
                window(bl, bs, bl, true, true),
            ],
            inverse_db,
            info,
            setup,
            prev: None,
            packets: 0,
            short_blocks: 0,
            long_blocks: 0,
        })
    }

    pub fn from_codec_private(data: &[u8]) -> Result<VorbisDecoder, &'static str> {
        let (id, comment, setup) = split_codec_private(data)?;
        VorbisDecoder::from_headers(id, comment, setup)
    }

    pub fn info(&self) -> &VorbisInfo {
        &self.info
    }

    /// One-line setup inventory for status reporting:
    /// counts by floor/residue type, so what a stream
    /// actually uses is stated, not assumed.
    pub fn setup_summary(&self) -> String {
        let floor1 = self
            .setup
            .floors
            .iter()
            .filter(|f| matches!(f, Floor::One(_)))
            .count();
        let mut residue_kinds = [0usize; 3];
        for r in &self.setup.residues {
            residue_kinds[r.kind as usize] += 1;
        }
        let floor_detail: Vec<String> = self
            .setup
            .floors
            .iter()
            .map(|f| match f {
                Floor::One(f1) => alloc::format!("f1x{}", f1.multiplier),
                Floor::Zero { .. } => alloc::string::String::from("f0"),
            })
            .collect();
        let residue_detail: Vec<String> = self
            .setup
            .residues
            .iter()
            .map(|r| {
                alloc::format!(
                    "r{}:{}-{}p{}c{}g{}",
                    r.kind,
                    r.begin,
                    r.end,
                    r.partition_size,
                    r.classifications,
                    self.setup.codebooks[r.classbook].dimensions
                )
            })
            .collect();
        let coupling_detail: Vec<String> = self
            .setup
            .mappings
            .iter()
            .map(|m| {
                alloc::format!(
                    "mux{:?}sub{:?}coup{:?}",
                    m.mux,
                    m.submaps
                        .iter()
                        .map(|s| (s.floor, s.residue))
                        .collect::<Vec<_>>(),
                    m.coupling
                )
            })
            .collect();
        alloc::format!(
            "codebooks={} ({} entries) floors={} (floor1={} floor0={}) [{}] residues={} (type0={} type1={} type2={}) [{}] mappings={} coupling={} modes={} blocks={}/{}",
            self.setup.codebooks.len(),
            self.setup.codebooks.iter().map(|b| b.entries).sum::<usize>(),
            self.setup.floors.len(),
            floor1,
            self.setup.floors.len() - floor1,
            floor_detail.join(","),
            self.setup.residues.len(),
            residue_kinds[0],
            residue_kinds[1],
            residue_kinds[2],
            residue_detail.join(","),
            self.setup.mappings.len(),
            coupling_detail.join(","),
            self.setup.modes.len(),
            self.info.blocksize_short,
            self.info.blocksize_long,
        )
    }

    /// Drop overlap state (seek/restart). The player
    /// currently rebuilds the decoder on reset, but
    /// this is the cheap path for callers that keep it.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.prev = None;
    }

    /// IMDCT dispatch (slice 17): FFT form where a
    /// plan exists (power-of-two block >= 128, set
    /// up in `from_headers`), direct form otherwise.
    fn imdct(&mut self, spectrum: &[f32], n: usize, out: &mut [f32]) {
        let plan = if n == self.info.blocksize_long {
            &self.plan_long
        } else {
            &self.plan_short
        };
        if let Some(plan) = plan {
            // DCT-IV of size N = n/2, then fold out to
            // the full block: out[i] needs
            // cos(pi/(4N) * (2i+N+1) * (2k+1)) summed
            // over k, and with a = 2i+N+1 (odd, in
            // N+1..5N) the cosine's symmetries in a
            // (period 8N, even about 4N, negated about
            // 2N for odd 2k+1) reduce it to
            // +/- Y[(a'-1)/2] of the DCT-IV Y.
            let half = n / 2;
            dct4_via_fft(
                plan,
                &spectrum[..half],
                &mut self.fft_data,
                &mut self.fft_scratch,
                &mut self.dct_out,
            );
            for i in 0..n {
                let mut a = 2 * i + half + 1;
                let mut sign = 1.0f32;
                if a > 4 * half {
                    a = 8 * half - a;
                }
                if a > 2 * half {
                    a = 4 * half - a;
                    sign = -1.0;
                }
                out[i] = sign * self.dct_out[(a - 1) / 2];
            }
        } else {
            self.imdct_direct(spectrum, n, out);
        }
    }

    fn imdct_direct(&self, spectrum: &[f32], n: usize, out: &mut [f32]) {
        let table = if n == self.info.blocksize_long {
            &self.cos_long
        } else {
            &self.cos_short
        };
        let half = n / 2;
        // out[i] = sum_k spectrum[k] *
        //   cos((pi/(2n)) * (2i + n/2 + 1) * (2k + 1))
        // with no extra scale: the encoder-side MDCT
        // normalisation is already in the spectrum
        // (verified against libvorbis fixtures, gain
        // ratio 1.0001-1.0002).
        //
        // Slice 15 (decode speed, bit-exact): each
        // out[i] still accumulates over k in the same
        // order with the same table values, but four
        // output samples share one k loop (four
        // independent f32 accumulator chains instead of
        // one latency-bound chain, spectrum[k] loaded
        // once), and the table index uses a mask
        // instead of a modulo -- Vorbis block sizes are
        // powers of two, so (a * t) % (4n) is exactly
        // (a * t) & (4n - 1). Non-power-of-two sizes
        // (not producible by a spec-conforming setup,
        // but not rejected at parse) keep the original
        // modulo form below.
        if n.is_power_of_two() {
            let mask = 4 * n - 1;
            let mut i = 0usize;
            while i + 4 <= n {
                let a = [
                    2 * i + half + 1,
                    2 * (i + 1) + half + 1,
                    2 * (i + 2) + half + 1,
                    2 * (i + 3) + half + 1,
                ];
                let mut acc = [0.0f32; 4];
                for k in 0..half {
                    let x = spectrum[k];
                    let t = 2 * k + 1;
                    for j in 0..4 {
                        acc[j] += x * table[(a[j] * t) & mask];
                    }
                }
                out[i..i + 4].copy_from_slice(&acc);
                i += 4;
            }
            while i < n {
                let a = 2 * i + half + 1;
                let mut acc = 0.0f32;
                for k in 0..half {
                    acc += spectrum[k] * table[(a * (2 * k + 1)) & mask];
                }
                out[i] = acc;
                i += 1;
            }
        } else {
            for i in 0..n {
                let a = 2 * i + half + 1;
                let mut acc = 0.0f32;
                for k in 0..half {
                    let idx = (a * (2 * k + 1)) % (4 * n);
                    acc += spectrum[k] * table[idx];
                }
                out[i] = acc;
            }
        }
    }

    /// Decode one audio packet, appending interleaved
    /// f32 PCM (native rate, `info.channels`) to `out`.
    /// Returns samples per channel appended (0 for the
    /// first packet, whose output needs the next
    /// packet's overlap).
    pub fn decode_packet(
        &mut self,
        packet: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        let channels = self.info.channels;
        let mut br = BitReader::new(packet);
        if br.read1().ok_or("vorbis: audio packet truncated")? {
            return Err("vorbis: audio packet type bit set");
        }
        let mode_bits = ilog((self.setup.modes.len() - 1) as u32);
        let mode_idx = br.read(mode_bits).ok_or("vorbis: audio packet truncated")? as usize;
        let mode = *self
            .setup
            .modes
            .get(mode_idx)
            .ok_or("vorbis: mode number out of range")?;
        let n = if mode.blockflag {
            self.info.blocksize_long
        } else {
            self.info.blocksize_short
        };
        let (prev_flag, next_flag) = if mode.blockflag {
            (
                br.read1().ok_or("vorbis: audio packet truncated")?,
                br.read1().ok_or("vorbis: audio packet truncated")?,
            )
        } else {
            (false, false)
        };
        let mapping = &self.setup.mappings[mode.mapping];
        let half = n / 2;

        // Floors.
        let mut floor_vecs: Vec<Vec<f32>> = vec![vec![0.0; half]; channels];
        let mut no_residue = vec![false; channels];
        for ch in 0..channels {
            let submap = &mapping.submaps[mapping.mux[ch]];
            match &self.setup.floors[submap.floor] {
                Floor::Zero { .. } => {
                    return Err("vorbis: floor 0 not decoded yet");
                }
                Floor::One(f) => {
                    let nonzero =
                        decode_floor1(f, &self.setup.codebooks, &self.inverse_db, &mut br, &mut floor_vecs[ch])?;
                    no_residue[ch] = !nonzero;
                }
            }
        }
        // Coupling: a coupled pair decodes residue if
        // either side has a nonzero floor.
        for &(magnitude, angle) in mapping.coupling.iter().rev() {
            if !no_residue[magnitude] || !no_residue[angle] {
                no_residue[magnitude] = false;
                no_residue[angle] = false;
            }
        }
        // Residues per submap.
        let mut residue_vecs: Vec<Vec<f32>> = vec![vec![0.0; half]; channels];
        for (sub_idx, submap) in mapping.submaps.iter().enumerate() {
            let chans: Vec<usize> = (0..channels)
                .filter(|&ch| mapping.mux[ch] == sub_idx)
                .collect();
            if chans.is_empty() {
                continue;
            }
            let residue = &self.setup.residues[submap.residue];
            if residue.kind == 2 {
                // Interleaved: one buffer of half*chans,
                // decoded only if any channel is live.
                let live = chans.iter().any(|&ch| !no_residue[ch]);
                let mut buf = vec![vec![0.0f32; half * chans.len()]];
                decode_residue(residue, &self.setup.codebooks, &mut br, &mut buf, &[!live])?;
                for (ci, &ch) in chans.iter().enumerate() {
                    for i in 0..half {
                        residue_vecs[ch][i] = buf[0][i * chans.len() + ci];
                    }
                }
            } else {
                let mut vecs: Vec<Vec<f32>> = chans.iter().map(|_| vec![0.0; half]).collect();
                let dnd: Vec<bool> = chans.iter().map(|&ch| no_residue[ch]).collect();
                decode_residue(residue, &self.setup.codebooks, &mut br, &mut vecs, &dnd)?;
                for (ci, &ch) in chans.iter().enumerate() {
                    residue_vecs[ch] = core::mem::take(&mut vecs[ci]);
                }
            }
        }
        // Inverse coupling (reverse order).
        for &(magnitude, angle) in mapping.coupling.iter().rev() {
            for i in 0..half {
                let m = residue_vecs[magnitude][i];
                let a = residue_vecs[angle][i];
                let (new_m, new_a) = if m > 0.0 && a > 0.0 {
                    (m, m - a)
                } else if m > 0.0 {
                    (m + a, m)
                } else if a > 0.0 {
                    (m, m + a)
                } else {
                    (m - a, m)
                };
                residue_vecs[magnitude][i] = new_m;
                residue_vecs[angle][i] = new_a;
            }
        }
        // Dot product, IMDCT, window (tabulated at
        // setup, slice 15).
        // Window index, not a slice: imdct takes
        // &mut self for its FFT work buffers (slice 17).
        let wi = if mode.blockflag {
            1 + (prev_flag as usize) * 2 + (next_flag as usize)
        } else {
            0
        };
        let mut block: Vec<Vec<f32>> = Vec::with_capacity(channels);
        for ch in 0..channels {
            let mut spectrum = vec![0.0f32; half];
            for i in 0..half {
                spectrum[i] = floor_vecs[ch][i] * residue_vecs[ch][i];
            }
            let mut pcm = vec![0.0f32; n];
            self.imdct(&spectrum, n, &mut pcm);
            for i in 0..n {
                pcm[i] *= self.windows[wi][i];
            }
            block.push(pcm);
        }
        self.packets += 1;
        if mode.blockflag {
            self.long_blocks += 1;
        } else {
            self.short_blocks += 1;
        }
        // Overlap-add against the previous block.
        let produced = match self.prev.take() {
            None => 0,
            Some((prev_n, prev_block)) => {
                let count = (prev_n + n) / 4;
                for s in 0..count {
                    for ch in 0..channels {
                        // Mixed short/long neighbours:
                        // the shorter block simply does
                        // not cover the whole interval
                        // between centres; outside its
                        // span (where its window is 0)
                        // it contributes nothing.
                        let a = prev_block[ch].get(prev_n / 2 + s).copied().unwrap_or(0.0);
                        let b_idx = n as i64 / 2 - count as i64 + s as i64;
                        let b = if b_idx >= 0 {
                            block[ch].get(b_idx as usize).copied().unwrap_or(0.0)
                        } else {
                            0.0
                        };
                        out.push(a + b);
                    }
                }
                count
            }
        };
        self.prev = Some((n, block));
        Ok(produced)
    }

    /// Flush the final block's tail (the half after
    /// the last packet centre). Callers trimming to a
    /// container duration should expect encoder
    /// padding in here, exactly as with libvorbis.
    pub fn flush(&mut self, out: &mut Vec<f32>) -> usize {
        match self.prev.take() {
            None => 0,
            Some((n, block)) => {
                let count = n / 2;
                for s in 0..count {
                    for ch in 0..self.info.channels {
                        out.push(block[ch][n / 2 + s]);
                    }
                }
                count
            }
        }
    }
}
