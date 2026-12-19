//! Streaming/paged GGUF weight access (LenaOS M2).
//!
//! The M1 parser (`gguf::parse`) works on a whole-file slice and the
//! `gguf` command fed it with `boot_disk::read_file`, which loads the
//! whole file into the heap. That caps out at the heap size (48 MB at
//! 128 MB RAM, 256 MB max) — a 986 MB model file can never be read
//! that way. This module is the replacement path:
//!
//! * `GgufStream::open` parses the header (metadata + tensor table)
//!   straight from a `PagedFile` — the parser consumes bytes
//!   sequentially off disk, one cluster at a time, and never holds
//!   more than the metadata/tensor-table vectors plus one cluster
//!   window (16 KB on the 2 GB image).
//! * Tensor data is read in pages with `read_tensor` /
//!   `stream_tensor`: the caller supplies the buffer (4 KB pages by
//!   default), the file offset is `data_offset + tensor.offset`, and
//!   the heap stays bounded no matter how large the tensor is.
//!
//! No inference lives here: no dequantisation, no matmul, no
//! tokenizer. A future loader (M3/M4) calls `read_tensor` per
//! tensor/layer and feeds the pages to the transformer.

use core::fmt;

use crate::fs::boot_disk;
use crate::fs::fat32::PagedFile;
use crate::fs::FsError;
use crate::mm::allocator::free_heap;

use super::gguf::{self, ByteSource, GgufError, GgufFile};

/// Page size for streamed tensor reads: one 4 KB page per call, a
/// quarter of a FAT32 cluster on the 2 GB image.
pub const STREAM_PAGE: usize = 4096;

/// Errors from streaming GGUF access. Kept small and printable on
/// the serial console; no allocation in the error path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamError {
    /// The file could not be opened (not found / not mounted).
    NotFound,
    /// A disk read failed, or the file ended mid-field / mid-tensor.
    Io,
    /// The GGUF header did not parse.
    Parse(GgufError),
    /// Tensor index out of range.
    BadTensorIndex,
    /// Tensor has a ggml type `gguf::ggml_block` does not know.
    UnknownTensorType,
    /// The cluster chain ended before the tensor's bytes did.
    TensorTruncated,
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamError::NotFound => f.write_str("cannot open file"),
            StreamError::Io => f.write_str("disk read failed / truncated file"),
            StreamError::Parse(e) => write!(f, "GGUF parse failed: {}", e),
            StreamError::BadTensorIndex => f.write_str("no such tensor"),
            StreamError::UnknownTensorType => {
                f.write_str("tensor has an unknown ggml type")
            }
            StreamError::TensorTruncated => {
                f.write_str("tensor data ends before the tensor does")
            }
        }
    }
}

impl From<FsError> for StreamError {
    fn from(e: FsError) -> Self {
        match e {
            FsError::NotFound => StreamError::NotFound,
            _ => StreamError::Io,
        }
    }
}

impl From<GgufError> for StreamError {
    fn from(e: GgufError) -> Self {
        StreamError::Parse(e)
    }
}

/// Feed the GGUF parser from a paged file. A short read is a
/// truncated file (the parser's `Truncated`); a skip past EOF is the
/// same. Note the inherent `PagedFile::read_exact` is called by its
/// full path here so this impl cannot resolve to itself.
impl ByteSource for PagedFile {
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), GgufError> {
        PagedFile::read_exact(self, buf).map_err(|_| GgufError::Truncated)
    }

    fn skip(&mut self, n: u64) -> Result<(), GgufError> {
        // `seek` clamps to the file size, which would silently turn
        // a skip past EOF into a skip to EOF — check first instead.
        let target = self.pos().checked_add(n).ok_or(GgufError::Truncated)?;
        if target > self.size() {
            return Err(GgufError::Truncated);
        }
        self.seek(target);
        Ok(())
    }
}

/// Free heap bytes, for the `ggufstream` command's before/after
/// proof that streaming keeps the heap bounded.
pub fn heap_free() -> u64 {
    free_heap()
}

/// Fold bytes into a running checksum: wrapping u64 sum plus XOR,
/// over little-endian 8-byte words (a short tail is zero-padded).
/// The host-side test computes the same two numbers over the same
/// tensor bytes, so a match proves every page was read byte-exact.
fn fold(data: &[u8], sum: &mut u64, xor: &mut u64) {
    let mut chunks = data.chunks_exact(8);
    for c in &mut chunks {
        let w = u64::from_le_bytes(c.try_into().unwrap());
        *sum = sum.wrapping_add(w);
        *xor ^= w;
    }
    let tail = chunks.remainder();
    if !tail.is_empty() {
        let mut b = [0u8; 8];
        b[..tail.len()].copy_from_slice(tail);
        let w = u64::from_le_bytes(b);
        *sum = sum.wrapping_add(w);
        *xor ^= w;
    }
}

/// An open GGUF file: parsed header plus the paged file cursor the
/// tensor data is read through. The file itself is never in memory.
pub struct GgufStream {
    file: PagedFile,
    /// Whole-file RAM cache (Stage 67), loaded by `load_cache` when
    /// the heap can hold it: tensor reads become slice copies
    /// instead of FAT cluster walks + IDE reads per row. None =
    /// stream from disk (the bounded-heap path, unchanged).
    cache: Option<alloc::vec::Vec<u8>>,
    /// Parsed header: metadata + tensor table, no tensor data.
    pub parsed: GgufFile,
    /// Whole-file size in bytes (directory entry).
    pub file_size: u64,
}

impl GgufStream {
    /// Open a GGUF file by path and parse its header from disk.
    /// The header is consumed sequentially from the paged file; the
    /// only heap use is the metadata/tensor-table vectors plus the
    /// one-cluster window — independent of the file size.
    pub fn open(path: &str) -> Result<Self, StreamError> {
        Self::open_opts(path, false)
    }

    /// Open with the tokenizer/suppress metadata arrays captured
    /// (Stage 73 Whisper; see `gguf::parse_from_opts`).
    pub fn open_with_arrays(path: &str) -> Result<Self, StreamError> {
        Self::open_opts(path, true)
    }

    fn open_opts(path: &str, capture_arrays: bool) -> Result<Self, StreamError> {
        let mut file = boot_disk::open_paged(path).ok_or(StreamError::NotFound)?;
        let file_size = file.size();
        let parsed = gguf::parse_from_opts(&mut file, capture_arrays)?;
        Ok(GgufStream {
            file,
            cache: None,
            parsed,
            file_size,
        })
    }

    /// Byte size of a tensor's data, or an error for a bad index or
    /// an unknown ggml type.
    pub fn tensor_size(&self, index: usize) -> Result<u64, StreamError> {
        let t = self
            .parsed
            .tensors
            .get(index)
            .ok_or(StreamError::BadTensorIndex)?;
        t.size_bytes().ok_or(StreamError::UnknownTensorType)
    }

    /// Read up to `buf.len()` bytes of tensor `index` starting at
    /// `offset` within the tensor, into the caller's buffer. Returns
    /// the bytes read (0 at the end of the tensor). This is the
    /// primitive a future loader pages weights through: one call per
    /// page, heap use bounded by `buf.len()`.
    pub fn read_tensor(
        &mut self,
        index: usize,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, StreamError> {
        let t = self
            .parsed
            .tensors
            .get(index)
            .ok_or(StreamError::BadTensorIndex)?;
        let size = t.size_bytes().ok_or(StreamError::UnknownTensorType)?;
        if offset >= size || buf.is_empty() {
            return Ok(0);
        }
        let file_off = self
            .parsed
            .data_offset
            .checked_add(t.offset)
            .and_then(|o| o.checked_add(offset))
            .ok_or(StreamError::TensorTruncated)?;
        let want = (buf.len() as u64).min(size - offset) as usize;
        if let Some(cache) = &self.cache {
            let start = file_off as usize;
            if start + want > cache.len() {
                return Err(StreamError::TensorTruncated);
            }
            buf[..want].copy_from_slice(&cache[start..start + want]);
            return Ok(want);
        }
        let n = self.file.read_at(file_off, &mut buf[..want])?;
        if n == 0 {
            return Err(StreamError::TensorTruncated);
        }
        Ok(n)
    }

    /// Load the whole file into RAM if `budget` bytes of heap may be
    /// spent. Returns true when cached. Sequential read through the
    /// paged file (forward cluster walk, the fast path).
    pub fn load_cache(&mut self, budget: u64) -> bool {
        if self.cache.is_some() {
            return true;
        }
        if self.file_size > budget {
            return false;
        }
        let mut data = alloc::vec![0u8; self.file_size as usize];
        self.file.seek(0);
        let mut off = 0usize;
        while off < data.len() {
            // Whole-model cache load is minutes under TCG for a
            // 1.5B model; keep the Stage 71 watchdog fed (see
            // transformer). Stage 74: read in 4 MiB chunks — a
            // single read() of the whole file kicked the watchdog
            // only once, so a >120 s load (the 1.5B, or any load
            // on a contended host) would reboot mid-load. Progress
            // prints every 256 MiB so a slow load is visible.
            crate::drivers::timer::watchdog_kick();
            let chunk = (data.len() - off).min(4 * 1024 * 1024);
            match self.file.read(&mut data[off..off + chunk]) {
                Ok(0) => { crate::println!("[ai] cache load EOF at {}/{}", off, data.len()); return false; }
                Err(e) => { crate::println!("[ai] cache load error at {}/{}: {:?}", off, data.len(), e); return false; }
                Ok(n) => {
                    off += n;
                    if off % (256 * 1024 * 1024) < chunk && off < data.len() {
                        crate::println!("[ai] cache load {}/{} bytes", off, data.len());
                    }
                }
            }
        }
        self.cache = Some(data);
        true
    }

    pub fn is_cached(&self) -> bool {
        self.cache.is_some()
    }

    /// RAM-cache bytes resident (0 when streaming from disk).
    pub fn cache_bytes(&self) -> u64 {
        self.cache.as_ref().map(|c| c.len() as u64).unwrap_or(0)
    }

    /// Zero-copy view of `len` bytes of tensor `index` at `offset`
    /// when the whole file is RAM-cached (Stage 74). The GEMV row
    /// loop used to `read_tensor` every row into a scratch buffer
    /// even when cached — a full extra copy of the model per token
    /// (~1.1 GB of memcpy for the 1.5B). Returns None when not
    /// cached or the range is invalid; callers fall back to
    /// `read_tensor`, which reports the proper error.
    pub fn cached_range(&self, index: usize, offset: u64, len: usize) -> Option<&[u8]> {
        let cache = self.cache.as_ref()?;
        let t = self.parsed.tensors.get(index)?;
        let size = t.size_bytes()?;
        if offset.checked_add(len as u64)? > size {
            return None;
        }
        let start = self
            .parsed
            .data_offset
            .checked_add(t.offset)?
            .checked_add(offset)? as usize;
        cache.get(start..start.checked_add(len)?)
    }

    /// Stream a whole tensor in `STREAM_PAGE` pages, folding the
    /// checksum as it goes. Returns `(bytes, pages, sum, xor)`.
    /// Proves the full tensor can be read without ever holding it:
    /// heap use is one 4 KB stack page plus the cluster window.
    pub fn stream_tensor(
        &mut self,
        index: usize,
    ) -> Result<(u64, u64, u64, u64), StreamError> {
        let size = self.tensor_size(index)?;
        let mut page = [0u8; STREAM_PAGE];
        let mut off = 0u64;
        let mut pages = 0u64;
        let (mut sum, mut xor) = (0u64, 0u64);
        while off < size {
            let n = self.read_tensor(index, off, &mut page)?;
            if n == 0 {
                return Err(StreamError::TensorTruncated);
            }
            fold(&page[..n], &mut sum, &mut xor);
            off += n as u64;
            pages += 1;
        }
        Ok((size, pages, sum, xor))
    }
}
