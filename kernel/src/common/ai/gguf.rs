//! GGUF v3 model-file reader (header + metadata + tensor table).
//!
//! Format reference: the GGUF specification (`docs/gguf.md` in ggml,
//! version 3). Layout, all little-endian:
//!
//! ```text
//! Header (24 bytes): magic "GGUF" u32, version u32 (=3),
//!   tensor_count u64, metadata_kv_count u64
//! Metadata: per pair — key string (u64 len + UTF-8 bytes, no NUL),
//!   value_type u32, value (type-dependent)
//! Tensor infos: per tensor — name string, n_dimensions u32,
//!   dimensions u64[n] (stored innermost-first), type u32,
//!   offset u64 (from the start of the tensor-data section)
//! Tensor data: starts at the first `general.alignment`-byte boundary
//!   (default 32) after the tensor infos.
//! ```
//!
//! Value types: 0 UINT8, 1 INT8, 2 UINT16, 3 INT16, 4 UINT32,
//! 5 INT32, 6 FLOAT32, 7 BOOL, 8 STRING, 9 ARRAY (elem type u32,
//! count u64, elements), 10 UINT64, 11 INT64, 12 FLOAT64.
//!
//! Deliberately header-only: this parses metadata and the tensor table
//! and never touches tensor data. Array values are counted, not stored
//! (the tokenizer token list of a real model is ~151k strings —
//! storing it would blow the 8 MB heap on its own).

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// Errors from GGUF parsing. Kept small and printable on the serial
/// console; no allocation in the error path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GgufError {
    /// Fewer bytes than the field needs.
    Truncated,
    /// First four bytes are not `GGUF`.
    BadMagic,
    /// Version field is not 3.
    UnsupportedVersion,
    /// Unknown metadata value-type tag.
    BadValueType,
    /// A string is not valid UTF-8.
    BadUtf8,
    /// Count field is absurd (corrupt file / overflow guard).
    CountTooLarge,
}

impl fmt::Display for GgufError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            GgufError::Truncated => "truncated file",
            GgufError::BadMagic => "not a GGUF file (bad magic)",
            GgufError::UnsupportedVersion => "unsupported GGUF version (want 3)",
            GgufError::BadValueType => "unknown metadata value type",
            GgufError::BadUtf8 => "string is not valid UTF-8",
            GgufError::CountTooLarge => "count field too large",
        };
        f.write_str(s)
    }
}

/// One metadata value. Arrays are represented by element type + count
/// only — see the module docs.
#[derive(Debug, Clone)]
pub enum MetaValue {
    Uint(u64),
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Array { elem_type: u32, len: u64 },
    /// Captured string array (Stage 73, opt-in via
    /// `parse_from_opts(.., true)`): the Whisper tokenizer token
    /// list lives in metadata, unlike Qwen's external table file.
    StrArray(Vec<String>),
    /// Captured integer array (Stage 73, opt-in): Whisper
    /// suppress-token lists.
    IntArray(Vec<i64>),
}

impl MetaValue {
    /// Short printable form for the summary listing.
    pub fn short(&self) -> String {
        match self {
            MetaValue::Uint(v) => alloc::format!("{}", v),
            MetaValue::Int(v) => alloc::format!("{}", v),
            MetaValue::Float(v) => alloc::format!("{}", v),
            MetaValue::Bool(v) => alloc::format!("{}", v),
            MetaValue::Str(s) => alloc::format!("\"{}\"", s),
            MetaValue::Array { elem_type, len } => {
                alloc::format!("<array of {} x {}>", elem_type, len)
            }
            MetaValue::StrArray(v) => alloc::format!("<{} strings>", v.len()),
            MetaValue::IntArray(v) => alloc::format!("<{} ints>", v.len()),
        }
    }
}

/// One tensor descriptor from the tensor table.
#[derive(Debug, Clone)]
pub struct TensorInfo {
    pub name: String,
    /// Dimensions as stored (innermost first in the file).
    pub dims: Vec<u64>,
    /// ggml type id (0 F32, 1 F16, 2 Q4_0, 8 Q8_0, 12 Q4_K, 14 Q6_K, ...).
    pub ty: u32,
    /// Byte offset from the start of the tensor-data section.
    pub offset: u64,
}

impl TensorInfo {
    /// Number of elements (product of dimensions), saturating.
    pub fn n_elements(&self) -> u64 {
        self.dims.iter().fold(1u64, |a, &d| a.saturating_mul(d))
    }

    /// Byte size of the tensor data, or None for an unknown type.
    pub fn size_bytes(&self) -> Option<u64> {
        let (block_elems, block_bytes) = ggml_block(self.ty)?;
        let blocks = self.n_elements().div_ceil(block_elems);
        Some(blocks.saturating_mul(block_bytes))
    }
}

/// (elements per block, bytes per block) for the ggml types this reader
/// knows. Returns None for types it does not know (IQ variants other
/// than IQ4_NL, vendor types, ...).
///
/// Type ids are llama.cpp's ggml_type enum, WITH the removed types
/// keeping their numbers (Q4_2=4, Q4_3=5 are reserved, support
/// removed — "always add types at the end ... to keep backward
/// compatibility"). M4, issue #87: the M3 table was off by one for
/// everything from Q5_0 on (it read 11=Q4_K, 13=Q6_K, 29=BF16),
/// which the toy writer copied, so M3 passed self-consistently —
/// but the real Qwen file uses 12=Q4_K, 14=Q6_K (proven by the
/// tensor-offset chain: 338/338 offsets chain exactly under this
/// table and the total is byte-exact; under the M3 table it was
/// 140/338). A real llama.cpp file was unreadable until this fix.
pub fn ggml_block(ty: u32) -> Option<(u64, u64)> {
    Some(match ty {
        0 => (1, 4),      // F32
        1 => (1, 2),      // F16
        2 => (32, 18),    // Q4_0
        3 => (32, 20),    // Q4_1
        6 => (32, 22),    // Q5_0
        7 => (32, 24),    // Q5_1
        8 => (32, 34),    // Q8_0
        9 => (32, 36),    // Q8_1
        10 => (256, 84),  // Q2_K
        11 => (256, 110), // Q3_K
        12 => (256, 144), // Q4_K
        13 => (256, 176), // Q5_K
        14 => (256, 210), // Q6_K
        15 => (256, 292), // Q8_K
        16 => (256, 66),  // IQ2_XXS
        17 => (256, 74),  // IQ2_XS
        18 => (256, 98),  // IQ3_XXS
        19 => (256, 50),  // IQ1_S
        20 => (32, 18),   // IQ4_NL
        21 => (256, 110), // IQ3_S
        22 => (256, 82),  // IQ2_S
        23 => (256, 136), // IQ4_XS
        24 => (1, 1),     // I8
        25 => (1, 2),     // I16
        26 => (1, 4),     // I32
        27 => (1, 8),     // I64
        28 => (1, 8),     // F64
        29 => (256, 56),  // IQ1_M
        30 => (1, 2),     // BF16
        _ => return None,
    })
}

/// Human-readable ggml type name, or "UNKNOWN(n)" (ids per the
/// ggml_type enum — see ggml_block; M4 fixed the off-by-one).
pub fn ggml_type_name(ty: u32) -> String {
    match ty {
        0 => String::from("F32"),
        1 => String::from("F16"),
        2 => String::from("Q4_0"),
        3 => String::from("Q4_1"),
        6 => String::from("Q5_0"),
        7 => String::from("Q5_1"),
        8 => String::from("Q8_0"),
        9 => String::from("Q8_1"),
        10 => String::from("Q2_K"),
        11 => String::from("Q3_K"),
        12 => String::from("Q4_K"),
        13 => String::from("Q5_K"),
        14 => String::from("Q6_K"),
        15 => String::from("Q8_K"),
        16 => String::from("IQ2_XXS"),
        17 => String::from("IQ2_XS"),
        18 => String::from("IQ3_XXS"),
        19 => String::from("IQ1_S"),
        20 => String::from("IQ4_NL"),
        21 => String::from("IQ3_S"),
        22 => String::from("IQ2_S"),
        23 => String::from("IQ4_XS"),
        24 => String::from("I8"),
        25 => String::from("I16"),
        26 => String::from("I32"),
        27 => String::from("I64"),
        28 => String::from("F64"),
        29 => String::from("IQ1_M"),
        30 => String::from("BF16"),
        _ => alloc::format!("UNKNOWN({})", ty),
    }
}

/// A parsed GGUF header: metadata + tensor table, no tensor data.
#[derive(Debug)]
pub struct GgufFile {
    pub version: u32,
    pub metadata: Vec<(String, MetaValue)>,
    pub tensors: Vec<TensorInfo>,
    /// Alignment of the tensor-data section (general.alignment, else 32).
    pub alignment: u64,
    /// File offset where the tensor-data section starts.
    pub data_offset: u64,
}

impl GgufFile {
    /// Look up a metadata value by key.
    pub fn get(&self, key: &str) -> Option<&MetaValue> {
        self.metadata.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_u32(&self, key: &str) -> Option<u32> {
        match self.get(key)? {
            MetaValue::Uint(v) => Some(*v as u32),
            _ => None,
        }
    }

    pub fn get_string(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            MetaValue::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Total tensor-data bytes (sum of known tensor sizes; None if any
    /// tensor has an unknown type).
    pub fn total_tensor_bytes(&self) -> Option<u64> {
        let mut total = 0u64;
        for t in &self.tensors {
            total = total.saturating_add(t.size_bytes()?);
        }
        Some(total)
    }
}

/// A sequential byte source for the GGUF parser (LenaOS M2).
///
/// The M1 parser read from a whole-file slice; the streaming reader
/// feeds the same parser from a `PagedFile` instead, so a model file
/// is never loaded into the heap. `pos` is the number of bytes
/// consumed, which the parser uses to find the tensor-data section.
pub trait ByteSource {
    /// Read exactly `buf.len()` bytes or fail with `Truncated`.
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), GgufError>;
    /// Skip `n` bytes without returning them (array elements the
    /// parser only counts, never stores).
    fn skip(&mut self, n: u64) -> Result<(), GgufError>;
}

/// `ByteSource` over an in-memory slice (the M1 `parse(&[u8])` path).
pub struct SliceSource<'a> {
    data: &'a [u8],
    off: usize,
}

impl<'a> SliceSource<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        SliceSource { data, off: 0 }
    }
}

/// A mutable borrow of a byte source is itself a byte source, so the
/// parser can borrow a `PagedFile` and the caller keeps it afterwards
/// for tensor reads.
impl<S: ByteSource> ByteSource for &mut S {
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), GgufError> {
        (**self).read_exact(buf)
    }

    fn skip(&mut self, n: u64) -> Result<(), GgufError> {
        (**self).skip(n)
    }
}

impl<'a> ByteSource for SliceSource<'a> {
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), GgufError> {
        let end = self.off.checked_add(buf.len()).ok_or(GgufError::Truncated)?;
        if end > self.data.len() {
            return Err(GgufError::Truncated);
        }
        buf.copy_from_slice(&self.data[self.off..end]);
        self.off = end;
        Ok(())
    }

    fn skip(&mut self, n: u64) -> Result<(), GgufError> {
        let n = usize::try_from(n).map_err(|_| GgufError::Truncated)?;
        let end = self.off.checked_add(n).ok_or(GgufError::Truncated)?;
        if end > self.data.len() {
            return Err(GgufError::Truncated);
        }
        self.off = end;
        Ok(())
    }
}

/// Cursor over a byte source with little-endian reads.
struct Reader<S: ByteSource> {
    src: S,
    pos: u64,
}

impl<S: ByteSource> Reader<S> {
    fn new(src: S) -> Self {
        Reader { src, pos: 0 }
    }

    /// Read `n` bytes into a fresh buffer.
    fn take(&mut self, n: usize) -> Result<Vec<u8>, GgufError> {
        let mut buf = alloc::vec![0u8; n];
        self.src.read_exact(&mut buf)?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok(buf)
    }

    /// Skip `n` bytes without buffering them.
    fn skip(&mut self, n: u64) -> Result<(), GgufError> {
        self.src.skip(n)?;
        self.pos = self.pos.saturating_add(n);
        Ok(())
    }

    fn u8(&mut self) -> Result<u8, GgufError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, GgufError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, GgufError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, GgufError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn i8(&mut self) -> Result<i8, GgufError> {
        Ok(self.take(1)?[0] as i8)
    }

    fn i16(&mut self) -> Result<i16, GgufError> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn i32(&mut self) -> Result<i32, GgufError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn i64(&mut self) -> Result<i64, GgufError> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn f32(&mut self) -> Result<f32, GgufError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn f64(&mut self) -> Result<f64, GgufError> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn string(&mut self) -> Result<String, GgufError> {
        let len = self.u64()?;
        if len > 1_000_000 {
            return Err(GgufError::CountTooLarge);
        }
        let bytes = self.take(len as usize)?;
        String::from_utf8(bytes).map_err(|_| GgufError::BadUtf8)
    }

    /// Skip one length-prefixed string without buffering or
    /// validating it. Array string elements (e.g. the ~151k-token
    /// vocab) are counted, never stored, so there is nothing to
    /// validate them against; skipping keeps the header parse
    /// allocation-free per element.
    fn skip_string(&mut self) -> Result<(), GgufError> {
        let len = self.u64()?;
        if len > 1_000_000 {
            return Err(GgufError::CountTooLarge);
        }
        self.skip(len)
    }

    /// Read one metadata value of the given type tag, skipping array
    /// elements (only the count is kept) unless `capture` is set for
    /// this key (Stage 73: tokenizer tokens + suppress lists; the
    /// caller decides per key, everything else is still skipped).
    fn value(&mut self, ty: u32, capture: bool) -> Result<MetaValue, GgufError> {
        Ok(match ty {
            0 => MetaValue::Uint(self.u8()? as u64),
            1 => MetaValue::Int(self.i8()? as i64),
            2 => MetaValue::Uint(self.u16()? as u64),
            3 => MetaValue::Int(self.i16()? as i64),
            4 => MetaValue::Uint(self.u32()? as u64),
            5 => MetaValue::Int(self.i32()? as i64),
            6 => MetaValue::Float(self.f32()? as f64),
            7 => MetaValue::Bool(self.u8()? != 0),
            8 => MetaValue::Str(self.string()?),
            9 => {
                let elem_type = self.u32()?;
                let len = self.u64()?;
                if len > 10_000_000 {
                    return Err(GgufError::CountTooLarge);
                }
                if capture && elem_type == 8 {
                    let mut out = Vec::new();
                    for _ in 0..len {
                        out.push(self.string()?);
                    }
                    return Ok(MetaValue::StrArray(out));
                }
                if capture && matches!(elem_type, 4 | 5) {
                    let mut out = Vec::new();
                    for _ in 0..len {
                        out.push(if elem_type == 5 {
                            self.i32()? as i64
                        } else {
                            self.u32()? as i64
                        });
                    }
                    return Ok(MetaValue::IntArray(out));
                }
                // Skip the elements; strings are length-prefixed.
                for _ in 0..len {
                    match elem_type {
                        8 => {
                            self.skip_string()?;
                        }
                        0 | 1 | 7 => {
                            self.skip(1)?;
                        }
                        2 | 3 => {
                            self.skip(2)?;
                        }
                        4 | 5 | 6 => {
                            self.skip(4)?;
                        }
                        10 | 11 | 12 => {
                            self.skip(8)?;
                        }
                        _ => return Err(GgufError::BadValueType),
                    }
                }
                MetaValue::Array { elem_type, len }
            }
            10 => MetaValue::Uint(self.u64()?),
            11 => MetaValue::Int(self.i64()?),
            12 => MetaValue::Float(self.f64()?),
            _ => return Err(GgufError::BadValueType),
        })
    }
}

/// Parse the header (metadata + tensor table) of a GGUF v3 file
/// from an in-memory slice. Tensor data is not read or validated.
/// Kept for the M1 path; the streaming loader uses `parse_from`.
pub fn parse(data: &[u8]) -> Result<GgufFile, GgufError> {
    parse_from(&mut SliceSource::new(data))
}

/// HARDENING (Stage 60): cap on the bytes a header may make the
/// parser *store* (metadata keys + string values + tensor names).
/// The per-string cap (1 MB in `Reader::string`) bounds one string,
/// but the counts (up to 100,000 metadata pairs / tensors) did not
/// bound the total: a corrupt file of 100,000 × 1 MB strings would
/// try to allocate ~100 GB and exhaust the 8 MB heap. A real Qwen
/// header stores kilobytes; 16 MiB is generous and can never starve
/// the heap. Array elements are skipped, never stored, so they do
/// not count here.
const MAX_STORED_HEADER_BYTES: u64 = 16 * 1024 * 1024;

/// Parse the header (metadata + tensor table) of a GGUF v3 file from
/// any sequential byte source — a slice, or a `PagedFile` streaming
/// off disk. Only the header is consumed from the source; tensor data
/// is never read here. The source must be positioned at the start of
/// the file, and is borrowed so the caller keeps it for tensor reads.
pub fn parse_from<S: ByteSource>(src: &mut S) -> Result<GgufFile, GgufError> {
    parse_from_opts(src, false)
}

/// `parse_from` with opt-in capture of the metadata arrays the
/// Whisper slice needs (`tokenizer.ggml.tokens`,
/// `stt.whisper.suppress_tokens`,
/// `stt.whisper.begin_suppress_tokens`). Off by default: a Qwen
/// header's 151k-token array stays skipped exactly as before.
pub fn parse_from_opts<S: ByteSource>(
    src: &mut S,
    capture_arrays: bool,
) -> Result<GgufFile, GgufError> {
    let mut r = Reader::new(src);
    let magic = r.u32()?;
    if magic != 0x46554747 {
        return Err(GgufError::BadMagic);
    }
    let version = r.u32()?;
    if version != 3 {
        return Err(GgufError::UnsupportedVersion);
    }
    let tensor_count = r.u64()?;
    let metadata_kv_count = r.u64()?;
    if tensor_count > 100_000 || metadata_kv_count > 100_000 {
        return Err(GgufError::CountTooLarge);
    }

    let mut metadata = Vec::new();
    let mut stored_bytes: u64 = 0;
    for _ in 0..metadata_kv_count {
        let key = r.string()?;
        let value_type = r.u32()?;
        let capture = capture_arrays
            && matches!(
                key.as_str(),
                "tokenizer.ggml.tokens"
                    | "stt.whisper.suppress_tokens"
                    | "stt.whisper.begin_suppress_tokens"
            );
        let value = r.value(value_type, capture)?;
        stored_bytes = stored_bytes.saturating_add(key.len() as u64);
        match &value {
            MetaValue::Str(s) => {
                stored_bytes = stored_bytes.saturating_add(s.len() as u64);
            }
            MetaValue::StrArray(v) => {
                for s in v {
                    stored_bytes = stored_bytes
                        .saturating_add(s.len() as u64 + 24);
                }
            }
            MetaValue::IntArray(v) => {
                stored_bytes =
                    stored_bytes.saturating_add(v.len() as u64 * 8);
            }
            _ => {}
        }
        let cap = if capture_arrays {
            MAX_STORED_HEADER_BYTES * 4
        } else {
            MAX_STORED_HEADER_BYTES
        };
        if stored_bytes > cap {
            return Err(GgufError::CountTooLarge);
        }
        metadata.push((key, value));
    }

    let mut tensors = Vec::new();
    for _ in 0..tensor_count {
        let name = r.string()?;
        stored_bytes = stored_bytes.saturating_add(name.len() as u64);
        if stored_bytes > MAX_STORED_HEADER_BYTES {
            return Err(GgufError::CountTooLarge);
        }
        let n_dims = r.u32()?;
        if n_dims > 8 {
            return Err(GgufError::CountTooLarge);
        }
        let mut dims = Vec::new();
        for _ in 0..n_dims {
            dims.push(r.u64()?);
        }
        let ty = r.u32()?;
        let offset = r.u64()?;
        tensors.push(TensorInfo {
            name,
            dims,
            ty,
            offset,
        });
    }

    let alignment = metadata
        .iter()
        .find(|(k, _)| k == "general.alignment")
        .and_then(|(_, v)| match v {
            MetaValue::Uint(n) => Some(*n),
            _ => None,
        })
        .unwrap_or(32);
    let alignment = if alignment == 0 { 32 } else { alignment };
    // HARDENING (Stage 60): checked multiply — `alignment` comes
    // from the file, and the old `div_ceil * alignment` wrapped
    // silently in release builds for a huge alignment, landing
    // tensor reads at a bogus offset.
    let data_offset = r
        .pos
        .div_ceil(alignment)
        .checked_mul(alignment)
        .ok_or(GgufError::CountTooLarge)?;

    Ok(GgufFile {
        version,
        metadata,
        tensors,
        alignment,
        data_offset,
    })
}

/// Print a one-screen summary of a parsed GGUF file to the serial
/// console. `file_size` is the size of the file as read from disk.
pub fn print_summary(file: &GgufFile, file_size: usize) {
    crate::println!("[gguf] GGUF v{}: {} tensor(s), {} metadata pair(s), file {} bytes",
        file.version,
        file.tensors.len(),
        file.metadata.len(),
        file_size);
    crate::println!("[gguf] alignment {}, tensor data starts at file offset {}",
        file.alignment, file.data_offset);
    if let Some(arch) = file.get_string("general.architecture") {
        crate::println!("[gguf] architecture: {}", arch);
        let prefix = alloc::format!("{}.", arch);
        for key in [
            "context_length",
            "embedding_length",
            "block_count",
            "feed_forward_length",
            "attention.head_count",
            "attention.head_count_kv",
            "rope.freq_base",
        ] {
            let full = alloc::format!("{}{}", prefix, key);
            if let Some(v) = file.get(&full) {
                crate::println!("[gguf] {} = {}", full, v.short());
            }
        }
    }
    if let Some(name) = file.get_string("general.name") {
        crate::println!("[gguf] name: {}", name);
    }
    if let Some(ft) = file.get_u32("general.file_type") {
        crate::println!("[gguf] file_type: {}", ft);
    }
    if let Some(v) = file.get("tokenizer.ggml.tokens") {
        match v {
            MetaValue::Array { len, .. } => {
                crate::println!("[gguf] tokenizer tokens: {}", len);
            }
            MetaValue::StrArray(v) => {
                crate::println!("[gguf] tokenizer tokens: {} (captured)", v.len());
            }
            _ => {}
        }
    }
    match file.total_tensor_bytes() {
        Some(total) => crate::println!(
            "[gguf] tensor data: {} bytes in {} tensor(s)",
            total,
            file.tensors.len()
        ),
        None => crate::println!(
            "[gguf] tensor data: unknown size (a tensor has an unknown type)"
        ),
    }
    // First few tensors, so a real file's table is visibly parsed.
    let show = file.tensors.len().min(8);
    for t in file.tensors.iter().take(show) {
        let dims = t
            .dims
            .iter()
            .map(|d| alloc::format!("{}", d))
            .collect::<Vec<_>>()
            .join("x");
        let size = match t.size_bytes() {
            Some(n) => alloc::format!("{} bytes", n),
            None => String::from("unknown size"),
        };
        crate::println!(
            "[gguf]   {} [{}] {} offset {} ({})",
            t.name,
            dims,
            ggml_type_name(t.ty),
            t.offset,
            size
        );
    }
    if file.tensors.len() > show {
        crate::println!("[gguf]   ... ({} more)", file.tensors.len() - show);
    }
}
