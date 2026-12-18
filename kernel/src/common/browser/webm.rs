//! WebM (EBML/Matroska subset) demuxer, in-tree, no crates.
//!
//! Royalty-free-first video: WebM with a VP8 video track is
//! the supported container/codec pair. VP9, AV1 and H.264
//! (in MP4 or WebM) are recognised and rejected with a named
//! error rather than mis-decoded — there is deliberately no
//! H.264 decoder in LenaOS (patent/licence encumbrance, and
//! VP8 covers the royalty-free path first).
//!
//! What is parsed, bounds-checked throughout:
//! - EBML header (DocType must be "webm" or "matroska")
//! - Segment > SeekHead/Info (TimestampScale, Duration),
//!   Tracks (TrackEntry: number, type, CodecID, video pixel
//!   dimensions, audio rate/channels, DefaultDuration),
//!   Cluster (Timestamp, SimpleBlock, BlockGroup/Block)
//! - SimpleBlock/Block lacing: none, Xiph, fixed-size and
//!   EBML lacing, each lace becoming one frame
//! - Unknown-size Segment/Cluster (streaming-style files)
//!
//! Frames are returned as (timestamp_ms, keyframe, byte range
//! into the input) — no copying of frame payloads, so a
//! player can hold the whole file and decode on demand.
//! Caps fail closed: input <= 64 MiB, <= 200_000 frames,
//! <= 16 tracks. Audio tracks (Opus/Vorbis) are inventoried
//! but not decoded by this module; see video.rs for the
//! honest playback limits. The first audio track's packets
//! are retained as frame refs (with its CodecPrivate, e.g.
//! the OpusHead header, CodecDelay and SeekPreRoll) so an
//! audio decoder can be fed without re-demuxing; opus.rs
//! and vorbis.rs decode those packets to PCM (slices
//! 1-14), wired to the sink by video.rs.

use alloc::string::String;
use alloc::vec::Vec;

pub const MAX_WEBM_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_FRAMES: usize = 200_000;
pub const MAX_TRACKS: usize = 16;
/// CodecPrivate is stored per track (OpusHead is 19+
/// bytes; Vorbis setup headers are the large case).
/// Anything bigger is dropped, not truncated, so a parser
/// never sees half a header.
pub const MAX_CODEC_PRIVATE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Other,
}

#[derive(Debug, Clone)]
pub struct Track {
    pub number: u64,
    pub kind: TrackKind,
    /// CodecID string as stored, e.g. "V_VP8", "A_OPUS".
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u32,
    /// DefaultDuration in nanoseconds (0 = absent).
    pub default_duration_ns: u64,
    /// CodecPrivate bytes (empty when absent or over
    /// MAX_CODEC_PRIVATE_BYTES). For A_OPUS this is the
    /// OpusHead identification header.
    pub codec_private: Vec<u8>,
    /// CodecDelay in nanoseconds (0 = absent): encoder
    /// delay to trim from the decoded audio start.
    pub codec_delay_ns: u64,
    /// SeekPreRoll in nanoseconds (0 = absent): audio to
    /// decode and discard before a seek target.
    pub seek_pre_roll_ns: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct FrameRef {
    pub track: u64,
    /// Presentation timestamp in milliseconds.
    pub timestamp_ms: i64,
    pub keyframe: bool,
    /// Matroska invisible flag (altref frames): decoded for
    /// reference but not displayed; its timestamp is the
    /// future frame it predicts, so it is out of order.
    pub invisible: bool,
    /// Byte range of the frame payload in the input.
    pub start: usize,
    pub len: usize,
    /// BlockGroup DiscardPadding in nanoseconds (signed;
    /// 0 = absent). Audio blocks use it to mark samples
    /// to trim from the end of the block's decoded audio.
    pub discard_padding_ns: i64,
}

#[derive(Debug, Clone)]
pub struct Webm {
    pub tracks: Vec<Track>,
    /// Video-track frames only, in file order.
    pub frames: Vec<FrameRef>,
    /// Audio-track frame count (all audio tracks).
    pub audio_frames: usize,
    /// First audio track's packets, in file order, as byte
    /// ranges into the input (same cap as video frames).
    pub audio_frame_refs: Vec<FrameRef>,
    /// First audio track entry, if any (codec, rate,
    /// channels, CodecPrivate, delay/pre-roll).
    pub audio_track: Option<Track>,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    /// CodecID of the chosen video track ("V_VP8").
    pub video_codec: String,
    /// CodecID of the first audio track, if any.
    pub audio_codec: Option<String>,
}

impl Webm {
    pub fn frame_bytes<'a>(&self, data: &'a [u8], f: &FrameRef) -> &'a [u8] {
        data.get(f.start..f.start + f.len).unwrap_or(&[])
    }
    /// Index of the last keyframe at or before `ms`
    /// (0 when none precedes it).
    pub fn keyframe_at_or_before(&self, ms: i64) -> usize {
        let mut best = 0usize;
        for (i, f) in self.frames.iter().enumerate() {
            if f.timestamp_ms > ms {
                break;
            }
            if f.keyframe {
                best = i;
            }
        }
        best
    }
}

// EBML element IDs (with the length-marker bits kept, as
// stored).
const ID_EBML: u32 = 0x1A45_DFA3;
const ID_DOCTYPE: u32 = 0x4282;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEKHEAD: u32 = 0x114D_9B74;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x2AD7_B1;
const ID_DURATION: u32 = 0x4489;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_DEFAULT_DURATION: u32 = 0x23E3_83;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;
const ID_AUDIO: u32 = 0xE1;
const ID_SAMPLING_FREQ: u32 = 0xB5;
const ID_CHANNELS: u32 = 0x9F;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_CODEC_DELAY: u32 = 0x56AA;
const ID_SEEK_PRE_ROLL: u32 = 0x56BB;
const ID_DISCARD_PADDING: u32 = 0x75A2;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_CLUSTER_TIMESTAMP: u32 = 0xE7;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_TAGS: u32 = 0x1254_C367;
const ID_CHAPTERS: u32 = 0x1043_A770;
const ID_ATTACHMENTS: u32 = 0x1941_A469;
const ID_VOID: u32 = 0xEC;
const ID_CRC32: u32 = 0xBF;

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], start: usize, end: usize) -> Self {
        Reader {
            data,
            pos: start,
            end: end.min(data.len()),
        }
    }
    fn remaining(&self) -> usize {
        self.end.saturating_sub(self.pos)
    }
    /// EBML variable-length ID: leading-zero count gives the
    /// width; the marker bit is part of the ID value.
    fn read_id(&mut self) -> Option<u32> {
        let first = *self.data.get(self.pos)?;
        if first == 0 {
            return None;
        }
        let width = first.leading_zeros() as usize + 1;
        if width > 4 || self.pos + width > self.end {
            return None;
        }
        let mut id = 0u32;
        for i in 0..width {
            id = (id << 8) | self.data[self.pos + i] as u32;
        }
        self.pos += width;
        Some(id)
    }
    /// EBML variable-length size: marker bit stripped.
    /// None = unknown size (all data bits set).
    fn read_size(&mut self) -> Option<Option<u64>> {
        let first = *self.data.get(self.pos)?;
        if first == 0 {
            return None;
        }
        let width = first.leading_zeros() as usize + 1;
        if width > 8 || self.pos + width > self.end {
            return None;
        }
        // Marker bit stripped; width 8 has no data bits in
        // the first byte (and 0xFFu8 >> 8 would overflow).
        let first_mask = if width >= 8 { 0 } else { 0xFFu8 >> width };
        let mut value = (first & first_mask) as u64;
        // Unknown size = every data bit set.
        let mut raw: u64 = 0;
        for i in 0..width {
            raw = (raw << 8) | self.data[self.pos + i] as u64;
        }
        let data_bits = 7 * width;
        let mask = if data_bits >= 64 {
            u64::MAX
        } else {
            (1u64 << data_bits) - 1
        };
        let all_ones = (raw & mask) == mask;
        for i in 1..width {
            value = (value << 8) | self.data[self.pos + i] as u64;
        }
        self.pos += width;
        if all_ones {
            Some(None)
        } else {
            Some(Some(value))
        }
    }
    /// Next element header: (id, payload_start, payload_end).
    /// Unknown size extends to the parent's end.
    fn next_element(&mut self) -> Option<(u32, usize, usize)> {
        if self.remaining() == 0 {
            return None;
        }
        let id = self.read_id()?;
        let size = self.read_size()?;
        let start = self.pos;
        let end = match size {
            Some(n) => {
                let e = start.checked_add(n as usize)?;
                if e > self.end {
                    return None;
                }
                e
            }
            None => self.end,
        };
        self.pos = end;
        Some((id, start, end))
    }
    fn uint(&self, start: usize, end: usize) -> u64 {
        let mut v = 0u64;
        for &b in &self.data[start..end.min(start + 8)] {
            v = (v << 8) | b as u64;
        }
        v
    }
    fn float(&self, start: usize, end: usize) -> f64 {
        match end - start {
            4 => {
                let b = [
                    self.data[start],
                    self.data[start + 1],
                    self.data[start + 2],
                    self.data[start + 3],
                ];
                f32::from_be_bytes(b) as f64
            }
            8 => {
                let mut b = [0u8; 8];
                b.copy_from_slice(&self.data[start..end]);
                f64::from_be_bytes(b)
            }
            _ => 0.0,
        }
    }
    fn text(&self, start: usize, end: usize) -> String {
        String::from_utf8_lossy(&self.data[start..end]).into_owned()
    }
}

/// Signed EBML vint (for EBML lacing deltas): value with the
/// bias for its width subtracted.
fn read_signed_vint(data: &[u8], pos: &mut usize, end: usize) -> Option<i64> {
    let first = *data.get(*pos)?;
    if first == 0 {
        return None;
    }
    let width = first.leading_zeros() as usize + 1;
    if width > 8 || *pos + width > end {
        return None;
    }
    let mut value = (first & if width >= 8 { 0 } else { 0xFFu8 >> width }) as i64;
    for i in 1..width {
        value = (value << 8) | data[*pos + i] as i64;
    }
    *pos += width;
    let bias = (1i64 << (7 * width - 1)) - 1;
    Some(value - bias)
}

fn read_unsigned_vint(data: &[u8], pos: &mut usize, end: usize) -> Option<u64> {
    let first = *data.get(*pos)?;
    if first == 0 {
        return None;
    }
    let width = first.leading_zeros() as usize + 1;
    if width > 8 || *pos + width > end {
        return None;
    }
    let mut value = (first & if width >= 8 { 0 } else { 0xFFu8 >> width }) as u64;
    for i in 1..width {
        value = (value << 8) | data[*pos + i] as u64;
    }
    *pos += width;
    Some(value)
}

struct Demux {
    tracks: Vec<Track>,
    frames: Vec<FrameRef>,
    audio_frames: usize,
    audio_frame_refs: Vec<FrameRef>,
    timestamp_scale_ns: u64,
    duration_ms: u64,
}

impl Demux {
    fn parse_tracks(&mut self, data: &[u8], start: usize, end: usize) {
        let mut r = Reader::new(data, start, end);
        while let Some((id, s, e)) = r.next_element() {
            if id != ID_TRACK_ENTRY || self.tracks.len() >= MAX_TRACKS {
                continue;
            }
            let mut track = Track {
                number: 0,
                kind: TrackKind::Other,
                codec: String::new(),
                width: 0,
                height: 0,
                sample_rate: 0,
                channels: 0,
                default_duration_ns: 0,
                codec_private: Vec::new(),
                codec_delay_ns: 0,
                seek_pre_roll_ns: 0,
            };
            let mut tr = Reader::new(data, s, e);
            while let Some((tid, ts, te)) = tr.next_element() {
                match tid {
                    ID_TRACK_NUMBER => track.number = tr.uint(ts, te),
                    ID_TRACK_TYPE => {
                        track.kind = match tr.uint(ts, te) {
                            1 => TrackKind::Video,
                            2 => TrackKind::Audio,
                            _ => TrackKind::Other,
                        }
                    }
                    ID_CODEC_ID => track.codec = tr.text(ts, te),
                    ID_DEFAULT_DURATION => track.default_duration_ns = tr.uint(ts, te),
                    ID_CODEC_PRIVATE => {
                        if te - ts <= MAX_CODEC_PRIVATE_BYTES {
                            track.codec_private = data[ts..te].to_vec();
                        }
                    }
                    ID_CODEC_DELAY => track.codec_delay_ns = tr.uint(ts, te),
                    ID_SEEK_PRE_ROLL => track.seek_pre_roll_ns = tr.uint(ts, te),
                    ID_VIDEO => {
                        let mut vr = Reader::new(data, ts, te);
                        while let Some((vid, vs, ve)) = vr.next_element() {
                            match vid {
                                ID_PIXEL_WIDTH => track.width = vr.uint(vs, ve) as u32,
                                ID_PIXEL_HEIGHT => track.height = vr.uint(vs, ve) as u32,
                                _ => {}
                            }
                        }
                    }
                    ID_AUDIO => {
                        let mut ar = Reader::new(data, ts, te);
                        while let Some((aid, a_s, a_e)) = ar.next_element() {
                            match aid {
                                ID_SAMPLING_FREQ => track.sample_rate = ar.float(a_s, a_e) as u32,
                                ID_CHANNELS => track.channels = ar.uint(a_s, a_e) as u32,
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            self.tracks.push(track);
        }
    }

    fn parse_block(
        &mut self,
        data: &[u8],
        start: usize,
        end: usize,
        cluster_ts: u64,
        video_track: Option<u64>,
        audio_track: Option<u64>,
        discard_padding_ns: i64,
    ) {
        // Block header: track vint, int16 timestamp, flags.
        let mut pos = start;
        let Some(track) = read_unsigned_vint(data, &mut pos, end) else {
            return;
        };
        if pos + 3 > end {
            return;
        }
        let rel_ts = i16::from_be_bytes([data[pos], data[pos + 1]]) as i64;
        let flags = data[pos + 2];
        pos += 3;
        let keyframe = flags & 0x80 != 0;
        let invisible = flags & 0x08 != 0;
        let lacing = (flags >> 1) & 0x03;
        let ts_units = cluster_ts as i64 + rel_ts;
        let timestamp_ms = ts_units * (self.timestamp_scale_ns as i64) / 1_000_000;

        // Lace sizes.
        let mut lace_sizes: Vec<usize> = Vec::new();
        if lacing == 0 {
            lace_sizes.push(end - pos);
        } else {
            if pos >= end {
                return;
            }
            let n_laces = data[pos] as usize + 1;
            pos += 1;
            if n_laces > 256 {
                return;
            }
            match lacing {
                1 => {
                    // Xiph: 255-terminated size bytes per lace
                    // except the last.
                    for _ in 0..n_laces - 1 {
                        let mut size = 0usize;
                        loop {
                            if pos >= end {
                                return;
                            }
                            let b = data[pos] as usize;
                            pos += 1;
                            size += b;
                            if b < 255 {
                                break;
                            }
                        }
                        lace_sizes.push(size);
                    }
                }
                2 => {
                    // Fixed-size: payload splits evenly.
                    let payload = end - pos;
                    if payload % n_laces != 0 {
                        return;
                    }
                    for _ in 0..n_laces {
                        lace_sizes.push(payload / n_laces);
                    }
                }
                _ => {
                    // EBML lacing: first size unsigned vint,
                    // then signed-vint deltas.
                    let Some(first) = read_unsigned_vint(data, &mut pos, end) else {
                        return;
                    };
                    lace_sizes.push(first as usize);
                    let mut prev = first as i64;
                    for _ in 1..n_laces - 1 {
                        let Some(delta) = read_signed_vint(data, &mut pos, end) else {
                            return;
                        };
                        prev += delta;
                        if prev < 0 {
                            return;
                        }
                        lace_sizes.push(prev as usize);
                    }
                }
            }
            if lacing != 2 {
                let used: usize = lace_sizes.iter().sum();
                if pos + used > end {
                    return;
                }
                lace_sizes.push(end - pos - used);
            }
        }

        let is_video = Some(track) == video_track;
        let is_audio = Some(track) == audio_track;
        if !is_video && !is_audio {
            return;
        }
        // Laced frames share the block timestamp; players
        // advance by DefaultDuration where known. We stamp
        // each lace with the block time and let the player
        // order by file position within equal timestamps.
        for size in lace_sizes {
            if pos + size > end {
                return;
            }
            if is_video {
                if self.frames.len() >= MAX_FRAMES {
                    return;
                }
                self.frames.push(FrameRef {
                    track,
                    timestamp_ms,
                    keyframe,
                    invisible,
                    start: pos,
                    len: size,
                    discard_padding_ns,
                });
            } else {
                self.audio_frames += 1;
                if self.audio_frame_refs.len() < MAX_FRAMES {
                    self.audio_frame_refs.push(FrameRef {
                        track,
                        timestamp_ms,
                        keyframe,
                        invisible,
                        start: pos,
                        len: size,
                        discard_padding_ns,
                    });
                }
            }
            pos += size;
        }
    }

    fn parse_cluster(
        &mut self,
        data: &[u8],
        start: usize,
        end: usize,
        video_track: Option<u64>,
        audio_track: Option<u64>,
    ) {
        let mut cluster_ts = 0u64;
        let mut r = Reader::new(data, start, end);
        while let Some((id, s, e)) = r.next_element() {
            match id {
                ID_CLUSTER_TIMESTAMP => cluster_ts = r.uint(s, e),
                ID_SIMPLE_BLOCK => {
                    self.parse_block(data, s, e, cluster_ts, video_track, audio_track, 0)
                }
                ID_BLOCK_GROUP => {
                    // DiscardPadding may precede or follow
                    // the Block, so collect both first.
                    let mut block: Option<(usize, usize)> = None;
                    let mut discard_padding_ns: i64 = 0;
                    let mut br = Reader::new(data, s, e);
                    while let Some((bid, bs, be)) = br.next_element() {
                        match bid {
                            ID_BLOCK => block = Some((bs, be)),
                            ID_DISCARD_PADDING => {
                                // Signed big-endian integer.
                                let mut v: i64 = if be > bs && data[bs] & 0x80 != 0 {
                                    -1
                                } else {
                                    0
                                };
                                for &b in &data[bs..be.min(bs + 8)] {
                                    v = (v << 8) | b as i64;
                                }
                                discard_padding_ns = v;
                            }
                            _ => {}
                        }
                    }
                    if let Some((bs, be)) = block {
                        self.parse_block(
                            data,
                            bs,
                            be,
                            cluster_ts,
                            video_track,
                            audio_track,
                            discard_padding_ns,
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

/// Demux a WebM file. The chosen video track is the first
/// V_VP8 track; a file whose only video is VP9/AV1/H.264 is
/// rejected naming the codec (no silent mis-decode).
pub fn demux(data: &[u8]) -> Result<Webm, &'static str> {
    if data.len() > MAX_WEBM_BYTES {
        return Err("webm: file too large");
    }
    if data.len() < 4 || data[0..4] != [0x1A, 0x45, 0xDF, 0xA3] {
        return Err("webm: not an EBML file");
    }
    let mut top = Reader::new(data, 0, data.len());
    let mut demux = Demux {
        tracks: Vec::new(),
        frames: Vec::new(),
        audio_frames: 0,
        audio_frame_refs: Vec::new(),
        timestamp_scale_ns: 1_000_000,
        duration_ms: 0,
    };
    let mut segment: Option<(usize, usize)> = None;
    while let Some((id, s, e)) = top.next_element() {
        match id {
            ID_EBML => {
                let mut r = Reader::new(data, s, e);
                while let Some((eid, es, ee)) = r.next_element() {
                    if eid == ID_DOCTYPE {
                        let dt = r.text(es, ee);
                        if dt != "webm" && dt != "matroska" {
                            return Err("webm: DocType is not webm/matroska");
                        }
                    }
                }
            }
            ID_SEGMENT => segment = Some((s, e)),
            _ => {}
        }
    }
    let (seg_start, seg_end) = segment.ok_or("webm: no Segment")?;

    // First pass over segment children: Info + Tracks must be
    // known before clusters can be attributed, and clusters
    // may precede Tracks in streamed files, so collect
    // cluster ranges and parse them after.
    let mut clusters: Vec<(usize, usize)> = Vec::new();
    let mut r = Reader::new(data, seg_start, seg_end);
    while let Some((id, s, e)) = r.next_element() {
        match id {
            ID_INFO => {
                let mut ir = Reader::new(data, s, e);
                while let Some((iid, is, ie)) = ir.next_element() {
                    match iid {
                        ID_TIMESTAMP_SCALE => {
                            let v = ir.uint(is, ie);
                            if v > 0 {
                                demux.timestamp_scale_ns = v;
                            }
                        }
                        ID_DURATION => {
                            // Duration is in TimestampScale units.
                            let units = ir.float(is, ie);
                            if units > 0.0 {
                                demux.duration_ms =
                                    (units * demux.timestamp_scale_ns as f64 / 1_000_000.0) as u64;
                            }
                        }
                        _ => {}
                    }
                }
            }
            ID_TRACKS => demux.parse_tracks(data, s, e),
            ID_CLUSTER => clusters.push((s, e)),
            ID_SEEKHEAD | ID_CUES | ID_TAGS | ID_CHAPTERS | ID_ATTACHMENTS | ID_VOID | ID_CRC32 => {
            }
            _ => {}
        }
    }

    let video = demux
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Video && t.codec == "V_VP8")
        .cloned();
    let Some(video) = video else {
        // Name the unsupported codec honestly.
        if let Some(t) = demux.tracks.iter().find(|t| t.kind == TrackKind::Video) {
            return Err(match t.codec.as_str() {
                "V_VP9" => "webm: VP9 video not supported (VP8 only)",
                "V_AV1" => "webm: AV1 video not supported (VP8 only)",
                "V_MPEG4/ISO/AVC" => "webm: H.264 video not supported (royalty-free VP8 only)",
                _ => "webm: unsupported video codec (VP8 only)",
            });
        }
        return Err("webm: no video track");
    };
    let audio = demux
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Audio)
        .cloned();

    for (s, e) in clusters {
        demux.parse_cluster(
            data,
            s,
            e,
            Some(video.number),
            audio.as_ref().map(|t| t.number),
        );
    }
    if demux.frames.is_empty() {
        return Err("webm: no video frames");
    }
    // Duration fallback: last frame timestamp.
    if demux.duration_ms == 0 {
        demux.duration_ms = demux
            .frames
            .iter()
            .map(|f| f.timestamp_ms.max(0) as u64)
            .max()
            .unwrap_or(0);
    }
    Ok(Webm {
        tracks: demux.tracks,
        frames: demux.frames,
        audio_frames: demux.audio_frames,
        audio_frame_refs: demux.audio_frame_refs,
        audio_codec: audio.as_ref().map(|t| t.codec.clone()),
        audio_track: audio,
        duration_ms: demux.duration_ms,
        width: video.width,
        height: video.height,
        video_codec: video.codec,
    })
}

/// True when the bytes look like WebM/Matroska (EBML magic).
pub fn is_webm(data: &[u8]) -> bool {
    data.len() >= 4 && data[0..4] == [0x1A, 0x45, 0xDF, 0xA3]
}
