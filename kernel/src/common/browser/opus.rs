//! Opus packet layer (RFC 6716 §3, RFC 7845 §5.1), in-tree,
//! no crates. This is the first slice toward WebM audio
//! playback, and it is deliberately only the foundation:
//!
//! - `OpusHead` identification-header parsing (the bytes a
//!   WebM `A_OPUS` track carries in CodecPrivate): version,
//!   channel count, pre-skip, input sample rate, output
//!   gain, channel mapping family 0/1 with its stream /
//!   coupled-stream counts and mapping table.
//! - Opus packet parsing: the TOC byte (configuration
//!   0..=31 → SILK-only / hybrid / CELT-only mode, audio
//!   bandwidth, frame duration, stereo flag, frame-packing
//!   code) and frame splitting for packing codes 0, 1, 2
//!   and 3 (CBR and VBR, with padding), bounds-checked
//!   against the RFC limits (frame ≤ 1275 bytes, packet
//!   duration ≤ 120 ms).
//! - Exact packet duration in 48 kHz samples (Opus always
//!   decodes at 48 kHz internally), which is what A/V sync
//!   and pre-skip / discard-padding accounting will need.
//! - `OpusInventory`: feed it every packet of a track and
//!   it validates each one and totals packets, frames,
//!   samples and per-mode packet counts.
//!
//! Every Opus mode produces PCM now: CELT-only
//! packets decode via the stateful decoder in
//! `opus_celt_synth.rs` (slice 7), SILK-only
//! packets via `opus_silk_synth.rs` (slice 10),
//! and hybrid packets via `opus_hybrid.rs`
//! (slice 11: SILK low band + CELT bands 17+ on
//! one shared range decoder, summed at 48 kHz;
//! slice 12: redundancy cross-fade, LBRR FEC
//! recovery, §4.5 transition resets). Slice 8
//! wires that PCM
//! through the player's A/V
//! sync (`video.rs` `take_audio`) to the non-blocking
//! HDA/AC97 sink, so CELT, SILK and hybrid WebM
//! audio are audible. The entropy layer both
//! sub-codecs share landed as slice 2 in `opus_range.rs`
//! (RFC 6716 §4.1 range decoder + raw bits + tell/tell_frac,
//! CELT header symbols verified on real libopus frames),
//! and CELT header + coarse-energy decoding as slice 3
//! in `opus_celt_energy.rs` (§4.3.2.1, Laplace-coded band
//! energies verified on real libopus frames).
//! Slices 4-6 added CELT TF/spread/dynalloc/trim,
//! allocation + fine energy, and PVQ band shapes;
//! slice 7 added anti-collapse / finalisation /
//! denormalisation / IMDCT to PCM for CELT-only
//! frames; slice 8 added player A/V sync + audio
//! sink; slice 9 added the SILK bitstream parser
//! (`opus_silk.rs`: header/LBRR, side information
//! and excitation pulses, hybrid stopping at the
//! CELT section); slice 10 added SILK
//! reconstruction to PCM and slice 11 the hybrid
//! CELT section; slice 12 added the redundancy
//! cross-fade and LBRR FEC recovery; slice 13
//! added PLC extrapolation for no-LBRR loss and
//! DTX comfort noise. Slice 14 adds Vorbis
//! (vorbis.rs), slice 15 decode speed (bit-exact),
//! and slice 16 exactness: SILK resampler delay
//! alignment per bandwidth, DTX packets decoding
//! in `decode_packet` without touching synthesis
//! state, and transition state committed only by
//! frames that actually decode.
//! Nothing in this module fakes samples: the
//! stateless `decode_packet` below only validates
//! framing and names the stateful entry point.
//!
//! Self-delimited packets (RFC 6716 Appendix B, used by
//! Ogg) are not parsed: WebM blocks already carry the
//! packet length, so the plain framing above is complete
//! for the container LenaOS plays.

/// Maximum compressed size of one Opus frame (RFC 6716
/// §3.2: the two-byte size encoding tops out at 1275).
pub const MAX_FRAME_BYTES: usize = 1275;
/// Maximum packet duration: 120 ms at 48 kHz.
pub const MAX_PACKET_SAMPLES_48K: u32 = 5760;
/// Maximum frames in one packet (code 3 count field is
/// 6 bits, and 48 × 2.5 ms = 120 ms).
pub const MAX_FRAMES_PER_PACKET: usize = 48;

/// Which of the two Opus sub-codecs a configuration uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Configurations 0..=11 (speech, ≤ 16 kHz internal).
    SilkOnly,
    /// Configurations 12..=15 (SILK low band + CELT high).
    Hybrid,
    /// Configurations 16..=31 (general audio).
    CeltOnly,
}

/// Audio bandwidth of a configuration (RFC 6716 Table 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bandwidth {
    Narrow,    // 4 kHz audio
    Medium,    // 6 kHz
    Wide,      // 8 kHz
    SuperWide, // 12 kHz
    Full,      // 20 kHz
}

impl Bandwidth {
    /// Upper edge of the audio passband, in Hz.
    pub fn audio_hz(self) -> u32 {
        match self {
            Bandwidth::Narrow => 4_000,
            Bandwidth::Medium => 6_000,
            Bandwidth::Wide => 8_000,
            Bandwidth::SuperWide => 12_000,
            Bandwidth::Full => 20_000,
        }
    }
}

/// One parsed Opus packet: TOC decode plus the byte range
/// of every frame inside the packet. Ranges are
/// `(start, len)` offsets into the packet slice passed to
/// `parse_packet`; frame payloads are not copied.
#[derive(Debug, Clone)]
pub struct PacketInfo {
    /// TOC configuration number, 0..=31.
    pub config: u8,
    pub mode: Mode,
    pub bandwidth: Bandwidth,
    /// TOC stereo flag (the packet carries 2 channels).
    pub stereo: bool,
    /// Frame-packing code, 0..=3.
    pub code: u8,
    /// Duration of one frame in 48 kHz samples
    /// (120/240/480/960/1920/2880 for 2.5..60 ms).
    pub samples_per_frame: u32,
    pub frame_count: usize,
    /// Frame byte ranges; only `..frame_count` are valid.
    pub frames: [(usize, usize); MAX_FRAMES_PER_PACKET],
}

impl PacketInfo {
    /// Whole-packet duration in 48 kHz samples.
    pub fn total_samples(&self) -> u32 {
        self.samples_per_frame * self.frame_count as u32
    }
    /// Frame `i`'s bytes out of the packet it was parsed
    /// from (empty slice when out of range).
    pub fn frame_bytes<'a>(&self, packet: &'a [u8], i: usize) -> &'a [u8] {
        if i >= self.frame_count {
            return &[];
        }
        let (start, len) = self.frames[i];
        packet.get(start..start + len).unwrap_or(&[])
    }
}

/// (mode, bandwidth, samples per frame at 48 kHz) for a
/// TOC configuration number, RFC 6716 Table 2.
fn config_info(config: u8) -> (Mode, Bandwidth, u32) {
    // Frame durations cycle 10/20/40/60 ms for SILK,
    // 10/20 ms for hybrid, 2.5/5/10/20 ms for CELT.
    const SILK_MS: [u32; 4] = [480, 960, 1920, 2880];
    const HYBRID_MS: [u32; 2] = [480, 960];
    const CELT_MS: [u32; 4] = [120, 240, 480, 960];
    match config {
        0..=3 => (Mode::SilkOnly, Bandwidth::Narrow, SILK_MS[config as usize]),
        4..=7 => (
            Mode::SilkOnly,
            Bandwidth::Medium,
            SILK_MS[(config - 4) as usize],
        ),
        8..=11 => (
            Mode::SilkOnly,
            Bandwidth::Wide,
            SILK_MS[(config - 8) as usize],
        ),
        12..=13 => (
            Mode::Hybrid,
            Bandwidth::SuperWide,
            HYBRID_MS[(config - 12) as usize],
        ),
        14..=15 => (
            Mode::Hybrid,
            Bandwidth::Full,
            HYBRID_MS[(config - 14) as usize],
        ),
        16..=19 => (
            Mode::CeltOnly,
            Bandwidth::Narrow,
            CELT_MS[(config - 16) as usize],
        ),
        20..=23 => (
            Mode::CeltOnly,
            Bandwidth::Wide,
            CELT_MS[(config - 20) as usize],
        ),
        24..=27 => (
            Mode::CeltOnly,
            Bandwidth::SuperWide,
            CELT_MS[(config - 24) as usize],
        ),
        _ => (
            Mode::CeltOnly,
            Bandwidth::Full,
            CELT_MS[(config - 28) as usize],
        ),
    }
}

/// Decode one frame-size field (RFC 6716 §3.2.1): a byte
/// below 251 is the size; 251..=255 means the size is
/// `4 * next_byte + this_byte` (251..=1275). Returns
/// `(size, bytes_consumed)`.
fn read_frame_size(data: &[u8], pos: usize) -> Result<(usize, usize), &'static str> {
    let first = *data.get(pos).ok_or("opus: truncated frame size")? as usize;
    if first < 251 {
        Ok((first, 1))
    } else {
        let second = *data.get(pos + 1).ok_or("opus: truncated frame size")? as usize;
        Ok((4 * second + first, 2))
    }
}

/// Parse one Opus packet (the payload of one WebM audio
/// block lace). Validates framing only; the frame payloads
/// (SILK/CELT entropy-coded data) are located, not decoded.
pub fn parse_packet(packet: &[u8]) -> Result<PacketInfo, &'static str> {
    let toc = *packet.first().ok_or("opus: empty packet")?;
    let config = toc >> 3;
    let stereo = toc & 0x04 != 0;
    let code = toc & 0x03;
    let (mode, bandwidth, samples_per_frame) = config_info(config);
    let mut info = PacketInfo {
        config,
        mode,
        bandwidth,
        stereo,
        code,
        samples_per_frame,
        frame_count: 0,
        frames: [(0, 0); MAX_FRAMES_PER_PACKET],
    };
    let body = packet.len() - 1; // bytes after the TOC
    match code {
        // One frame filling the rest of the packet. A
        // TOC-only packet is a zero-length (DTX) frame.
        0 => {
            if body > MAX_FRAME_BYTES {
                return Err("opus: frame over 1275 bytes");
            }
            info.frames[0] = (1, body);
            info.frame_count = 1;
        }
        // Two frames of equal size.
        1 => {
            if body % 2 != 0 {
                return Err("opus: code 1 packet has odd length");
            }
            let size = body / 2;
            if size > MAX_FRAME_BYTES {
                return Err("opus: frame over 1275 bytes");
            }
            info.frames[0] = (1, size);
            info.frames[1] = (1 + size, size);
            info.frame_count = 2;
        }
        // Two frames, first size signalled, second takes
        // the remainder.
        2 => {
            let (size, used) = read_frame_size(packet, 1)?;
            let rest = body.checked_sub(used).ok_or("opus: truncated frame size")?;
            if size > rest {
                return Err("opus: code 2 first frame overruns packet");
            }
            let second = rest - size;
            if size > MAX_FRAME_BYTES || second > MAX_FRAME_BYTES {
                return Err("opus: frame over 1275 bytes");
            }
            info.frames[0] = (1 + used, size);
            info.frames[1] = (1 + used + size, second);
            info.frame_count = 2;
        }
        // Arbitrary frame count: count byte (VBR flag,
        // padding flag, 6-bit count), optional padding
        // length, optional VBR frame sizes.
        _ => {
            let count_byte = *packet.get(1).ok_or("opus: truncated code 3 header")?;
            let vbr = count_byte & 0x80 != 0;
            let has_padding = count_byte & 0x40 != 0;
            let count = (count_byte & 0x3F) as usize;
            if count == 0 {
                return Err("opus: code 3 frame count is zero");
            }
            let mut pos = 2usize;
            let mut padding = 0usize;
            if has_padding {
                // Each 255 byte adds 254 and continues; the
                // final byte adds its own value. The count
                // is of padding bytes at the packet end,
                // not including these length bytes.
                loop {
                    let b = *packet.get(pos).ok_or("opus: truncated padding length")?;
                    pos += 1;
                    padding += if b == 255 { 254 } else { b as usize };
                    if b != 255 {
                        break;
                    }
                }
            }
            let payload_end = packet
                .len()
                .checked_sub(padding)
                .filter(|&e| e >= pos)
                .ok_or("opus: padding overruns packet")?;
            if vbr {
                let mut sizes = [0usize; MAX_FRAMES_PER_PACKET];
                let mut used = 0usize;
                for size in sizes.iter_mut().take(count - 1) {
                    let (s, n) = read_frame_size(packet, pos)?;
                    if s > MAX_FRAME_BYTES {
                        return Err("opus: frame over 1275 bytes");
                    }
                    *size = s;
                    pos += n;
                    used += s;
                    if pos > payload_end {
                        return Err("opus: frame sizes overrun packet");
                    }
                }
                let last = (payload_end - pos)
                    .checked_sub(used)
                    .ok_or("opus: frame sizes overrun packet")?;
                if last > MAX_FRAME_BYTES {
                    return Err("opus: frame over 1275 bytes");
                }
                sizes[count - 1] = last;
                for (i, &size) in sizes.iter().take(count).enumerate() {
                    info.frames[i] = (pos, size);
                    pos += size;
                }
            } else {
                let payload = payload_end - pos;
                if payload % count != 0 {
                    return Err("opus: code 3 CBR payload does not divide by frame count");
                }
                let size = payload / count;
                if size > MAX_FRAME_BYTES {
                    return Err("opus: frame over 1275 bytes");
                }
                for i in 0..count {
                    info.frames[i] = (pos + i * size, size);
                }
            }
            info.frame_count = count;
        }
    }
    if info.total_samples() > MAX_PACKET_SAMPLES_48K {
        return Err("opus: packet duration over 120 ms");
    }
    Ok(info)
}

/// Parsed `OpusHead` identification header (RFC 7845
/// §5.1) — in WebM this is the `A_OPUS` track's
/// CodecPrivate. Channel mapping families 0 (mono/stereo)
/// and 1 (Vorbis-style multichannel) are understood;
/// later families (ambisonics etc.) are rejected by name
/// rather than guessed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusHead {
    pub version: u8,
    pub channels: u8,
    /// Samples at 48 kHz to discard at stream start
    /// (encoder delay), before any WebM CodecDelay /
    /// discard-padding accounting.
    pub pre_skip: u16,
    /// Original input sample rate in Hz; informational
    /// only (0 = unspecified). Decode rate is 48 kHz.
    pub input_sample_rate: u32,
    /// Output gain in Q7.8 dB (divide by 256 for dB).
    pub output_gain_q8: i16,
    pub mapping_family: u8,
    /// Family 1 only: number of Opus streams.
    pub stream_count: u8,
    /// Family 1 only: streams that are stereo-coupled.
    pub coupled_count: u8,
    /// Family 1 only: per-output-channel stream index
    /// (255 = silent channel); `channels` entries valid.
    pub channel_mapping: [u8; 255],
}

impl OpusHead {
    pub fn output_gain_db(&self) -> f32 {
        self.output_gain_q8 as f32 / 256.0
    }
}

pub fn parse_opus_head(data: &[u8]) -> Result<OpusHead, &'static str> {
    if data.len() < 19 || &data[0..8] != b"OpusHead" {
        return Err("opus: no OpusHead identification header");
    }
    let version = data[8];
    // RFC 7845: the upper four bits are the major version;
    // a decoder must reject a major version it does not
    // know (anything non-zero here).
    if version == 0 || version >> 4 != 0 {
        return Err("opus: unsupported OpusHead version");
    }
    let channels = data[9];
    if channels == 0 {
        return Err("opus: OpusHead channel count is zero");
    }
    let mut head = OpusHead {
        version,
        channels,
        pre_skip: u16::from_le_bytes([data[10], data[11]]),
        input_sample_rate: u32::from_le_bytes([data[12], data[13], data[14], data[15]]),
        output_gain_q8: i16::from_le_bytes([data[16], data[17]]),
        mapping_family: data[18],
        stream_count: 0,
        coupled_count: 0,
        channel_mapping: [0; 255],
    };
    match head.mapping_family {
        0 => {
            if channels > 2 {
                return Err("opus: mapping family 0 is mono/stereo only");
            }
            head.stream_count = 1;
            head.coupled_count = channels - 1;
            for i in 0..channels as usize {
                head.channel_mapping[i] = i as u8;
            }
        }
        1 => {
            if data.len() < 21 + channels as usize {
                return Err("opus: truncated OpusHead channel mapping");
            }
            head.stream_count = data[19];
            head.coupled_count = data[20];
            if head.stream_count == 0 || head.coupled_count > head.stream_count {
                return Err("opus: bad OpusHead stream counts");
            }
            let decoded = head.stream_count as usize + head.coupled_count as usize;
            for i in 0..channels as usize {
                let m = data[21 + i];
                if m != 255 && m as usize >= decoded {
                    return Err("opus: OpusHead mapping names a missing stream");
                }
                head.channel_mapping[i] = m;
            }
        }
        _ => return Err("opus: unsupported channel mapping family"),
    }
    Ok(head)
}

/// Running validation/total over one track's packets.
/// This is the inventory the player can report today
/// (packet/frame/sample counts, mode mix); when a PCM
/// decoder lands it replaces the totals' role, not the
/// parsing.
#[derive(Debug, Clone, Default)]
pub struct OpusInventory {
    pub packets: u64,
    pub frames: u64,
    /// Total duration in 48 kHz samples, before pre-skip
    /// and discard-padding are subtracted.
    pub total_samples_48k: u64,
    pub silk_packets: u64,
    pub hybrid_packets: u64,
    pub celt_packets: u64,
    pub stereo_packets: u64,
    pub max_frame_bytes: usize,
}

impl OpusInventory {
    pub fn new() -> Self {
        Self::default()
    }
    /// Validate one packet and fold it into the totals.
    pub fn feed(&mut self, packet: &[u8]) -> Result<PacketInfo, &'static str> {
        let info = parse_packet(packet)?;
        self.packets += 1;
        self.frames += info.frame_count as u64;
        self.total_samples_48k += info.total_samples() as u64;
        match info.mode {
            Mode::SilkOnly => self.silk_packets += 1,
            Mode::Hybrid => self.hybrid_packets += 1,
            Mode::CeltOnly => self.celt_packets += 1,
        }
        if info.stereo {
            self.stereo_packets += 1;
        }
        for i in 0..info.frame_count {
            self.max_frame_bytes = self.max_frame_bytes.max(info.frames[i].1);
        }
        Ok(info)
    }
    /// Stream duration in milliseconds from packet
    /// durations alone (no pre-skip/discard adjustment).
    pub fn duration_ms(&self) -> u64 {
        self.total_samples_48k * 1000 / 48_000
    }
}

/// Stateless packet check, named honestly: PCM decode
/// is stateful (energy prediction, overlap-add,
/// post-filter), so it lives in
/// `opus_hybrid::OpusPcmDecoder::decode_packet`.
/// This validates framing, then names that entry
/// point. It never returns invented samples.
pub fn decode_packet(packet: &[u8]) -> Result<PacketInfo, &'static str> {
    parse_packet(packet)?;
    Err("opus: PCM decode is stateful, use OpusPcmDecoder (CELT, SILK and hybrid)")
}
