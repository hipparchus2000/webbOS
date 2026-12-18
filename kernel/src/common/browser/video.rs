//! <video> playback: WebM/VP8 player state machine.
//!
//! The in-tree VP8 decoder (vp8.rs) decodes key frames and
//! inter frames (motion compensation against the last /
//! golden / altref reference frames), so playback shows
//! every frame. Frames are decoded in stream order through
//! a stateful `Vp8Decoder`; seeking re-decodes from the
//! key frame at or before the target through to the target
//! frame, which is exact (invisible altref frames update
//! the references but are not displayed). Decoded frame
//! counts are reported in the player state.
//!
//! Audio tracks in the WebM are inventoried by the
//! demuxer. Opus packets are parsed and validated
//! (opus.rs: OpusHead + RFC 6716 framing + exact packet
//! durations), the player reports that inventory, and
//! CELT-only Opus packets now decode to real 48 kHz PCM
//! (`decode_opus_pcm`, slice 7: anti-collapse,
//! finalisation, denormalisation, IMDCT/overlap-add,
//! post-filter, de-emphasis — verified against libopus
//! fixtures to 16-bit quantisation). Slice 10 adds
//! SILK-only reconstruction (`opus_silk_synth.rs`:
//! NLSF-to-LPC, LTP/LPC synthesis, stereo unmixing,
//! resampling to 48 kHz), so SILK packets are audible
//! too; slice 11 adds hybrid decoding
//! (`opus_hybrid.rs`: SILK low band + CELT bands
//! 17+ on one shared range decoder, summed at
//! 48 kHz; slice 12 cross-fades redundancy
//! frames, recovers missing/corrupt packets
//! from the next packet's LBRR where present,
//! and applies §4.5 transition resets), so every
//! Opus mode is audible through the one
//! `OpusPcmDecoder`.
//! Vorbis is inventoried only. Slice 8
//! wires that PCM to the audio sink
//! with A/V sync (see `take_audio`): the player keeps
//! a media-timeline PCM queue, submits stereo i16
//! ahead of the video position to a target buffer,
//! drops audio that falls more than 120 ms behind
//! the picture, holds submission when the sink is
//! already over-buffered (drift), and silence-pads
//! timeline gaps (missing packets, DTX/decode
//! errors, decode underrun) so the
//! timeline never
//! slips. Pause/seek/loop bump `audio_generation`
//! so the browser flushes the sink; the next chunk
//! re-aligns to the new position, warming the CELT
//! decoder on up to 50 packets before the target.
//! No H.264 anywhere: royalty-free VP8 first.
//!
//! The player is a pure state machine over (file bytes,
//! demuxed frame index, tick clock) so the host test
//! (tests/video_host_test.rs) drives exactly the code the
//! browser runs.

use alloc::sync::Arc;
use alloc::vec::Vec;

use super::image::Image;
use super::{opus, opus_celt_synth, opus_hybrid, vorbis, vp8, webm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayState {
    Paused,
    Playing,
    Ended,
}

/// Decoded Opus audio for a WebM track: interleaved
/// f32 PCM at 48 kHz from every packet (CELT-only,
/// SILK-only and hybrid all decode, slice 11),
/// with the packet-mode mix counted honestly.
/// `redundancy_frames` / `redundancy_crossfaded`
/// count hybrid mode-transition redundancy
/// frames parsed and decoded/cross-faded.
/// Nothing is faked.
#[derive(Debug, Clone)]
pub struct OpusPcm {
    pub pcm: Vec<f32>,
    pub channels: usize,
    pub sample_rate: u32,
    pub samples_per_channel: usize,
    pub celt_packets: u64,
    pub silk_packets: u64,
    pub hybrid_packets: u64,
    pub redundancy_frames: u64,
    /// Redundancy frames decoded and cross-faded
    /// (slice 12; equals `redundancy_frames` when
    /// every redundant frame decoded cleanly).
    pub redundancy_crossfaded: u64,
    /// DTX (empty) frames decoded as comfort noise
    /// / silence (slice 16; before that a DTX
    /// packet failed the whole one-shot decode).
    pub dtx_frames: u64,
}

/// Decoded Vorbis audio for a WebM track:
/// interleaved f32 PCM at the stream's native rate
/// (slice 14, `vorbis.rs`), with block counts.
#[derive(Debug, Clone)]
pub struct VorbisPcm {
    pub pcm: Vec<f32>,
    pub channels: usize,
    pub sample_rate: u32,
    pub samples_per_channel: usize,
    pub packets: u64,
    pub short_blocks: u64,
    pub long_blocks: u64,
}

/// Audio sample rate: Opus always decodes at 48 kHz
/// and the HDA/AC97 sink runs at 48 kHz, so no
/// resampling sits between decoder and DMA ring.
pub const AUDIO_RATE: u32 = 48_000;
const SAMPLES_PER_MS: i64 = 48;
/// Keep this much audio queued in the sink ahead of
/// the video position. The HDA ring holds ~341 ms,
/// so 240 ms leaves refill headroom on both sides.
pub const AUDIO_TARGET_BUFFER_MS: i64 = 240;
/// Sink already holding more than this: submit
/// nothing this tick (audio clock ahead of the video
/// clock — drift correction by holding, not by
/// resampling or duplicating samples).
pub const AUDIO_MAX_BUFFER_MS: i64 = 400;
/// Next audio to submit is more than this behind the
/// video position (stall, long decode): drop it and
/// re-align to the picture instead of playing stale
/// audio late.
pub const AUDIO_DROP_LATE_MS: i64 = 120;
/// CELT packets decoded-and-discarded before a seek
/// target to warm energy/synth state (~1 s at the
/// usual 20 ms packet size).
const AUDIO_WARMUP_PACKETS: usize = 50;

/// Honest counters for the A/V-sync path, reported
/// in the status line / serial log. Silence frames
/// are timeline slots padded with zeros (seek
/// offset, underrun, PLC beyond its cap) — PLC
/// extrapolated frames are counted separately,
/// never passed off as decoded signal. The per-mode packet counters
/// count packets fed to the decoder (DTX packets
/// decode to counted comfort noise, slice 16;
/// corrupt packets are PLC-concealed).
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioSyncStats {
    pub submitted_frames: u64,
    pub dropped_frames: u64,
    pub silence_frames: u64,
    pub celt_packets: u64,
    pub silk_packets: u64,
    pub hybrid_packets: u64,
    pub underruns: u64,
    pub holds: u64,
    pub flushes: u64,
    /// LBRR FEC recoveries in the streaming path
    /// (slice 12): packets recovered from the next
    /// packet's LBRR instead of silence-padding a
    /// timeline gap / corrupt packet, and samples
    /// per channel recovered. Redundancy frames
    /// cross-faded during streaming decode.
    pub fec_packets: u64,
    pub fec_recovered_frames: u64,
    pub redundancy_crossfaded: u64,
    /// PLC concealment in the streaming path
    /// (slice 13): calls, samples per channel
    /// concealed by extrapolation, DTX comfort
    /// samples, and samples that stayed silence
    /// (beyond the 60 ms cap / no history).
    pub plc_calls: u64,
    pub plc_frames: u64,
    pub plc_comfort_frames: u64,
    pub plc_silence_frames: u64,
    /// Vorbis packets decoded in the streaming path
    /// (slice 14).
    pub vorbis_packets: u64,
}

/// One <video> element's player.
pub struct VideoPlayer {
    data: Vec<u8>,
    webm: webm::Webm,
    state: PlayState,
    /// Current presentation position in ms.
    position_ms: i64,
    /// Tick (ms clock) at which playback last (re)started
    /// or was last polled, for position integration.
    last_tick: u64,
    /// Index of the frame currently displayed.
    displayed: usize,
    /// Index of the last frame fed to the decoder
    /// (usize::MAX = decoder needs a key frame).
    decoded_upto: usize,
    decoder: vp8::Vp8Decoder,
    pub current_image: Option<Arc<Image>>,
    /// Inter frames decoded (motion-compensated).
    pub inter_decoded: u64,
    /// Key frames actually decoded.
    pub keyframes_decoded: u64,
    /// Invisible (altref) frames decoded but not shown.
    pub invisible_decoded: u64,
    pub loop_playback: bool,
    pub muted: bool,
    pub volume: f32,
    /// Last decode error, if any (shown in controls).
    pub error: Option<&'static str>,
    // ---- A/V sync (slice 8) ----
    /// Stateful unified Opus decoder (CELT, SILK and
    /// hybrid) for the streaming path (separate from
    /// `decode_opus_pcm`'s one-shot).
    audio_dec: opus_hybrid::OpusPcmDecoder,
    /// Stateful Vorbis decoder for an A_VORBIS track
    /// (slice 14), created on audio reset from the
    /// track CodecPrivate; None for Opus tracks.
    vorbis_dec: Option<vorbis::VorbisDecoder>,
    /// Resampler state (native rate -> 48 kHz sink):
    /// native-sample position of the next output
    /// frame relative to the next decoded chunk, and
    /// the last stereo frame of the previous chunk
    /// for interpolation across chunk boundaries.
    vorbis_rs_pos: f64,
    vorbis_rs_carry: [f32; 2],
    /// 48 kHz timeline sample where the next Vorbis
    /// segment starts (cumulative produced samples,
    /// anchored at the first packet timestamp).
    vorbis_next_sample: i64,
    /// Next retained audio packet to decode into the
    /// queue.
    audio_next_packet: usize,
    /// Decoded stereo f32 PCM on the media timeline.
    /// Frame `audio_queue_head` sits at media sample
    /// `audio_queue_start`; frames before the head are
    /// already submitted (compacted periodically).
    audio_queue: Vec<f32>,
    audio_queue_head: usize,
    audio_queue_start: i64,
    /// Next media sample (48 kHz) to submit to the sink.
    audio_cursor: i64,
    /// Cursor/queue aligned to the current position.
    /// Cleared by play-from-pause/seek/loop/end; the
    /// next `take_audio` re-aligns (with warmup).
    audio_started: bool,
    audio_eof: bool,
    /// A regular packet has been decoded into the
    /// queue since the last reset; timeline gaps
    /// after that are missing packets eligible for
    /// LBRR FEC recovery, while the initial gap
    /// after a seek is just the seek offset.
    audio_decoded_any: bool,
    /// OpusHead pre-skip frames still to discard at
    /// the very start of the stream.
    audio_skip: i64,
    /// OpusHead output gain as a linear factor.
    audio_gain: f32,
    /// Last audio decode error, if any.
    pub audio_error: Option<&'static str>,
    pub audio_stats: AudioSyncStats,
    /// Bumped whenever queued sink audio becomes stale
    /// (pause, seek, loop, end, restart). The browser
    /// watches it and flushes/restarts the sink.
    pub audio_generation: u64,
}

impl VideoPlayer {
    pub fn new(data: Vec<u8>) -> Result<VideoPlayer, &'static str> {
        let webm = webm::demux(&data)?;
        let mut p = VideoPlayer {
            data,
            webm,
            state: PlayState::Paused,
            position_ms: 0,
            last_tick: 0,
            displayed: usize::MAX,
            decoded_upto: usize::MAX,
            decoder: vp8::Vp8Decoder::new(),
            current_image: None,
            inter_decoded: 0,
            keyframes_decoded: 0,
            invisible_decoded: 0,
            loop_playback: false,
            muted: false,
            volume: 1.0,
            error: None,
            audio_dec: opus_hybrid::OpusPcmDecoder::new(),
            vorbis_dec: None,
            vorbis_rs_pos: 0.0,
            vorbis_rs_carry: [0.0, 0.0],
            vorbis_next_sample: 0,
            audio_next_packet: 0,
            audio_queue: Vec::new(),
            audio_queue_head: 0,
            audio_queue_start: 0,
            audio_cursor: 0,
            audio_started: false,
            audio_eof: false,
            audio_decoded_any: false,
            audio_skip: 0,
            audio_gain: 1.0,
            audio_error: None,
            audio_stats: AudioSyncStats::default(),
            audio_generation: 0,
        };
        p.show_frame_at(0);
        Ok(p)
    }

    pub fn width(&self) -> u32 {
        self.webm.width
    }
    pub fn height(&self) -> u32 {
        self.webm.height
    }
    pub fn duration_ms(&self) -> u64 {
        self.webm.duration_ms
    }
    pub fn position_ms(&self) -> i64 {
        self.position_ms
    }
    pub fn state(&self) -> PlayState {
        self.state
    }
    pub fn is_paused(&self) -> bool {
        self.state != PlayState::Playing
    }
    pub fn frame_count(&self) -> usize {
        self.webm.frames.len()
    }
    pub fn keyframe_count(&self) -> usize {
        self.webm.frames.iter().filter(|f| f.keyframe).count()
    }
    pub fn audio_codec(&self) -> Option<&str> {
        self.webm.audio_codec.as_deref()
    }
    /// Audio packets retained by the demuxer (first audio
    /// track, file order).
    pub fn audio_packet_count(&self) -> usize {
        self.webm.audio_frame_refs.len()
    }
    /// Parsed OpusHead for an A_OPUS track, when the
    /// CodecPrivate carries a valid one.
    pub fn opus_head(&self) -> Option<opus::OpusHead> {
        let track = self.webm.audio_track.as_ref()?;
        if track.codec != "A_OPUS" {
            return None;
        }
        opus::parse_opus_head(&track.codec_private).ok()
    }
    /// Validate every retained Opus packet and total the
    /// inventory (packets/frames/48 kHz samples/mode mix).
    /// None for non-Opus audio; Err names the first bad
    /// packet's framing error. For PCM see
    /// `decode_opus_pcm`.
    pub fn opus_inventory(&self) -> Option<Result<opus::OpusInventory, &'static str>> {
        let track = self.webm.audio_track.as_ref()?;
        if track.codec != "A_OPUS" {
            return None;
        }
        let mut inv = opus::OpusInventory::new();
        for f in &self.webm.audio_frame_refs {
            if let Err(e) = inv.feed(self.webm.frame_bytes(&self.data, f)) {
                return Some(Err(e));
            }
        }
        Some(Ok(inv))
    }

    /// Decode the retained Opus track to PCM. Every
    /// packet — CELT-only, SILK-only and hybrid —
    /// decodes in file order through the one
    /// stateful `OpusPcmDecoder` (slice 11), so
    /// decoder state carries across mode switches
    /// with the §4.5 transition handling in
    /// `opus_hybrid.rs`. DTX packets decode to
    /// comfort noise of exactly their duration
    /// (slice 16, counted in `dtx_frames`), as in
    /// the streaming path. None for non-Opus audio;
    /// Err names the first framing/decode error.
    /// This is the one-shot decode; playback uses
    /// the streaming sync path (`take_audio`).
    pub fn decode_opus_pcm(&self) -> Option<Result<OpusPcm, &'static str>> {
        let track = self.webm.audio_track.as_ref()?;
        if track.codec != "A_OPUS" {
            return None;
        }
        let mut dec = opus_hybrid::OpusPcmDecoder::new();
        let mut out = OpusPcm {
            pcm: Vec::new(),
            channels: 0,
            sample_rate: 48_000,
            samples_per_channel: 0,
            celt_packets: 0,
            silk_packets: 0,
            hybrid_packets: 0,
            redundancy_frames: 0,
            redundancy_crossfaded: 0,
            dtx_frames: 0,
        };
        for f in &self.webm.audio_frame_refs {
            let packet = self.webm.frame_bytes(&self.data, f);
            let info = match opus::parse_packet(packet) {
                Ok(i) => i,
                Err(e) => return Some(Err(e)),
            };
            match info.mode {
                opus::Mode::CeltOnly => out.celt_packets += 1,
                opus::Mode::SilkOnly => out.silk_packets += 1,
                opus::Mode::Hybrid => out.hybrid_packets += 1,
            }
            out.channels = if info.stereo { 2 } else { 1 };
            match dec.decode_packet(packet, &mut out.pcm) {
                Ok(n) => out.samples_per_channel += n,
                Err(e) => return Some(Err(e)),
            }
        }
        out.redundancy_frames = dec.redundancy_frames;
        out.redundancy_crossfaded = dec.redundancy_crossfaded;
        out.dtx_frames = dec.dtx_frames;
        Some(Ok(out))
    }

    /// True when this player has an Opus audio track
    /// the sync path can play (CELT, SILK and hybrid
    /// packets all audible).
    pub fn has_opus_audio(&self) -> bool {
        matches!(&self.webm.audio_track, Some(t) if t.codec == "A_OPUS")
            && !self.webm.audio_frame_refs.is_empty()
    }

    /// True when this player has a Vorbis audio track
    /// the sync path can play (slice 14; floor-1
    /// streams, which is what libvorbis emits).
    pub fn has_vorbis_audio(&self) -> bool {
        matches!(&self.webm.audio_track, Some(t) if t.codec == "A_VORBIS")
            && !self.webm.audio_frame_refs.is_empty()
    }

    /// True when the sync path can play this player's
    /// audio track (Opus or Vorbis).
    pub fn has_audio(&self) -> bool {
        self.has_opus_audio() || self.has_vorbis_audio()
    }

    /// Decode the retained Vorbis track to PCM at its
    /// native rate (one-shot; playback uses the
    /// streaming sync path, which resamples to the
    /// 48 kHz sink). None for non-Vorbis audio; Err
    /// names the first header/decode error.
    pub fn decode_vorbis_pcm(&self) -> Option<Result<VorbisPcm, &'static str>> {
        let track = self.webm.audio_track.as_ref()?;
        if track.codec != "A_VORBIS" {
            return None;
        }
        let mut dec = match vorbis::VorbisDecoder::from_codec_private(
            &track.codec_private,
        ) {
            Ok(d) => d,
            Err(e) => return Some(Err(e)),
        };
        let mut pcm: Vec<f32> = Vec::new();
        let mut samples = 0usize;
        for f in &self.webm.audio_frame_refs {
            let packet = self.webm.frame_bytes(&self.data, f);
            match dec.decode_packet(packet, &mut pcm) {
                Ok(n) => samples += n,
                Err(e) => return Some(Err(e)),
            }
        }
        samples += dec.flush(&mut pcm);
        Some(Ok(VorbisPcm {
            pcm,
            channels: dec.info().channels,
            sample_rate: dec.info().sample_rate,
            samples_per_channel: samples,
            packets: dec.packets,
            short_blocks: dec.short_blocks,
            long_blocks: dec.long_blocks,
        }))
    }

    /// Force the next `take_audio` to re-align to the
    /// current position and tell the browser (via
    /// `audio_generation`) to flush the sink.
    pub fn audio_flush(&mut self) {
        self.audio_started = false;
        self.audio_generation = self.audio_generation.wrapping_add(1);
        self.audio_stats.flushes += 1;
    }

    fn audio_queue_end(&self) -> i64 {
        self.audio_queue_start
            + (self.audio_queue.len() / 2 - self.audio_queue_head) as i64
    }

    /// Align cursor/queue/decoder to `position_ms`.
    /// Finds the first packet ending after the target,
    /// warms the Opus decoder on up to
    /// AUDIO_WARMUP_PACKETS packets before it
    /// (decoded and discarded, so overlap-add /
    /// post-filter / energy / SILK state is
    /// near-exact), and
    /// arms OpusHead pre-skip + output gain at the
    /// stream start.
    fn audio_reset(&mut self, position_ms: i64) {
        self.audio_queue.clear();
        self.audio_queue_head = 0;
        self.audio_decoded_any = false;
        self.audio_cursor = position_ms.max(0) * SAMPLES_PER_MS;
        self.audio_queue_start = self.audio_cursor;
        self.audio_eof = false;
        self.audio_error = None;
        self.audio_skip = 0;
        self.audio_gain = 1.0;
        self.vorbis_dec = None;
        if self.has_vorbis_audio() {
            // Vorbis (slice 14): build the decoder from
            // CodecPrivate, warm it on the two packets
            // before the target (overlap-add needs the
            // previous block), and anchor the produced
            // timeline at the previous packet's
            // timestamp. A header error is named and
            // the track stays silent, never faked.
            let track = self.webm.audio_track.clone().unwrap();
            match vorbis::VorbisDecoder::from_codec_private(&track.codec_private) {
                Ok(mut dec) => {
                    let mut idx = self.webm.audio_frame_refs.len();
                    for (i, f) in self.webm.audio_frame_refs.iter().enumerate() {
                        if f.timestamp_ms > position_ms {
                            idx = i;
                            break;
                        }
                    }
                    let warm_start = idx.saturating_sub(2);
                    let mut scratch: Vec<f32> = Vec::new();
                    for i in warm_start..idx {
                        let f = self.webm.audio_frame_refs[i];
                        let packet: Vec<u8> =
                            self.webm.frame_bytes(&self.data, &f).to_vec();
                        scratch.clear();
                        let _ = dec.decode_packet(&packet, &mut scratch);
                    }
                    self.vorbis_next_sample = if idx > 0 {
                        self.webm.audio_frame_refs[idx - 1].timestamp_ms
                            * SAMPLES_PER_MS
                    } else {
                        0
                    };
                    self.vorbis_rs_pos = 0.0;
                    self.vorbis_rs_carry = [0.0, 0.0];
                    self.vorbis_dec = Some(dec);
                    self.audio_next_packet = idx;
                    self.audio_eof = idx >= self.webm.audio_frame_refs.len();
                }
                Err(e) => {
                    self.audio_error = Some(e);
                    self.audio_eof = true;
                    self.audio_next_packet = self.webm.audio_frame_refs.len();
                }
            }
            self.audio_started = true;
            return;
        }
        if let Some(head) = self.opus_head() {
            // Output gain: Q8 dB -> linear 2^(dB/6.0206).
            let db = head.output_gain_q8 as f32 / 256.0;
            self.audio_gain = opus_celt_synth::exp2_f32(db / 6.020_6);
            if position_ms <= 0 {
                self.audio_skip = head.pre_skip as i64;
            }
        }
        // First packet whose end is after the cursor.
        let mut idx = self.webm.audio_frame_refs.len();
        for (i, f) in self.webm.audio_frame_refs.iter().enumerate() {
            let dur = opus::parse_packet(self.webm.frame_bytes(&self.data, f))
                .map(|info| info.total_samples() as i64)
                .unwrap_or(0);
            if f.timestamp_ms * SAMPLES_PER_MS + dur > self.audio_cursor {
                idx = i;
                break;
            }
        }
        self.audio_dec.reset();
        let warm_start = idx.saturating_sub(AUDIO_WARMUP_PACKETS);
        let mut scratch: Vec<f32> = Vec::new();
        for i in warm_start..idx {
            let f = self.webm.audio_frame_refs[i];
            let packet: Vec<u8> = self.webm.frame_bytes(&self.data, &f).to_vec();
            if opus::parse_packet(&packet).is_ok() {
                scratch.clear();
                let _ = self.audio_dec.decode_packet(&packet, &mut scratch);
            }
        }
        self.audio_next_packet = idx;
        self.audio_eof = idx >= self.webm.audio_frame_refs.len();
        self.audio_started = true;
    }

    /// Convert one decoded Vorbis chunk (interleaved,
    /// native rate/channels) to stereo 48 kHz for the
    /// sink. Linear interpolation with phase/carry
    /// across chunks; mono duplicates, 3/5/6/7/8-channel
    /// Vorbis order (L, C, R, ...) takes L/R, other
    /// layouts take the first two channels. That is a
    /// stated downmix simplification, not a mixdown.
    fn vorbis_to_stereo48(
        &mut self,
        raw: &[f32],
        channels: usize,
        rate: u32,
        last: bool,
    ) -> Vec<f32> {
        if channels == 0 || rate == 0 {
            return Vec::new();
        }
        let frames = raw.len() / channels;
        if frames == 0 {
            return Vec::new();
        }
        let right = if channels == 1 {
            0
        } else if channels == 3 || channels >= 5 {
            2
        } else {
            1
        };
        let frame = |i: usize| -> [f32; 2] {
            [
                raw.get(i * channels).copied().unwrap_or(0.0),
                raw.get(i * channels + right).copied().unwrap_or(0.0),
            ]
        };
        let mut out: Vec<f32> = Vec::new();
        if rate == AUDIO_RATE {
            for i in 0..frames {
                let f = frame(i);
                out.push(f[0]);
                out.push(f[1]);
            }
            self.vorbis_rs_carry = frame(frames - 1);
            self.vorbis_rs_pos = 0.0;
            return out;
        }
        let step = rate as f64 / AUDIO_RATE as f64;
        let mut pos = self.vorbis_rs_pos;
        let limit = if last {
            frames as f64 - 1.0
        } else {
            frames as f64 - 1.0 - 1e-9
        };
        while pos <= limit {
            let i = pos as i64 - if pos < 0.0 && pos != pos as i64 as f64 {
                1
            } else {
                0
            };
            let frac = (pos - i as f64) as f32;
            let a = if i < 0 {
                self.vorbis_rs_carry
            } else {
                frame(i as usize)
            };
            let b = frame(((i + 1).max(0) as usize).min(frames - 1));
            out.push(a[0] + (b[0] - a[0]) * frac);
            out.push(a[1] + (b[1] - a[1]) * frac);
            pos += step;
        }
        self.vorbis_rs_carry = frame(frames - 1);
        self.vorbis_rs_pos = pos - frames as f64;
        out
    }

    /// Vorbis streaming decode (slice 14): decode
    /// packets into the 48 kHz timeline queue until
    /// it covers `end_sample` or the track ends.
    /// Produced segments are placed by cumulative
    /// produced samples anchored at packet timestamps
    /// (see audio_reset); gaps silence-pad and
    /// overlaps trim, exactly as the Opus path. A
    /// decode error (e.g. floor 0) is named in
    /// `audio_error` and ends the track honestly.
    fn vorbis_ensure_until(&mut self, end_sample: i64) {
        while self.audio_queue_end() < end_sample
            && self.audio_next_packet < self.webm.audio_frame_refs.len()
        {
            let f = self.webm.audio_frame_refs[self.audio_next_packet];
            let packet: Vec<u8> = self.webm.frame_bytes(&self.data, &f).to_vec();
            self.audio_next_packet += 1;
            let last = self.audio_next_packet >= self.webm.audio_frame_refs.len();
            let mut raw: Vec<f32> = Vec::new();
            let (channels, rate) = {
                let dec = self.vorbis_dec.as_ref().unwrap();
                (dec.info().channels, dec.info().sample_rate)
            };
            let produced = {
                let dec = self.vorbis_dec.as_mut().unwrap();
                match dec.decode_packet(&packet, &mut raw) {
                    Ok(n) => n,
                    Err(e) => {
                        self.audio_error = Some(e);
                        self.audio_eof = true;
                        return;
                    }
                }
            };
            self.audio_stats.vorbis_packets += 1;
            self.audio_decoded_any = true;
            if produced == 0 {
                continue;
            }
            let pcm = self.vorbis_to_stereo48(&raw, channels, rate, last);
            let seg_start = self.vorbis_next_sample;
            let seg_frames = (pcm.len() / 2) as i64;
            self.vorbis_next_sample += seg_frames;
            let queue_end = self.audio_queue_end();
            if seg_start + seg_frames <= queue_end {
                continue;
            }
            if seg_start > queue_end {
                let gap = seg_start - queue_end;
                self.audio_queue
                    .resize(self.audio_queue.len() + (gap as usize) * 2, 0.0);
                self.audio_stats.silence_frames += gap as u64;
            }
            let trim = (self.audio_queue_end() - seg_start).max(0) as usize;
            self.audio_queue.extend_from_slice(&pcm[trim * 2..]);
        }
        if self.audio_next_packet >= self.webm.audio_frame_refs.len() {
            self.audio_eof = true;
        }
    }

    /// Conceal `samples` per channel with PLC
    /// (slice 13) and return stereo PCM, updating
    /// the PLC counters. `dtx` selects comfort
    /// noise at the measured tail level.
    fn audio_plc_stereo(&mut self, samples: usize, ch: usize, dtx: bool) -> Vec<f32> {
        let (s0, c0, z0) = (
            self.audio_dec.plc_samples,
            self.audio_dec.plc_comfort_samples,
            self.audio_dec.plc_silence_samples,
        );
        let mut raw: Vec<f32> = Vec::new();
        if dtx {
            self.audio_dec.decode_plc_dtx(samples, ch, &mut raw);
        } else {
            self.audio_dec.decode_plc(samples, ch, &mut raw);
        }
        self.audio_stats.plc_calls += 1;
        self.audio_stats.plc_frames += self.audio_dec.plc_samples - s0;
        self.audio_stats.plc_comfort_frames +=
            self.audio_dec.plc_comfort_samples - c0;
        self.audio_stats.plc_silence_frames +=
            self.audio_dec.plc_silence_samples - z0;
        self.audio_stats.silence_frames += self.audio_dec.plc_silence_samples - z0;
        let mut pcm: Vec<f32> = Vec::with_capacity(samples * 2);
        for sidx in 0..samples {
            let l = raw.get(sidx * ch).copied().unwrap_or(0.0);
            let r = if ch == 2 {
                raw.get(sidx * ch + 1).copied().unwrap_or(l)
            } else {
                l
            };
            pcm.push(l);
            pcm.push(r);
        }
        pcm
    }

    /// Decode packets until the queue covers
    /// `end_sample` on the media timeline (or EOF /
    /// decode error). Timeline gaps and corrupt
    /// packets are first offered LBRR FEC recovery
    /// from the next packet (slice 12); what cannot
    /// be recovered (DTX, no LBRR, CELT-only)
    /// becomes counted silence of exactly the
    /// right length;
    /// overlapping packets (lacing, duplicate
    /// timestamps) are trimmed, never double-played.
    fn audio_ensure_until(&mut self, end_sample: i64) {
        // Compact submitted frames occasionally.
        if self.audio_queue_head > 48_000 {
            let head = self.audio_queue_head;
            self.audio_queue.drain(..head * 2);
            self.audio_queue_head = 0;
        }
        if self.vorbis_dec.is_some() {
            self.vorbis_ensure_until(end_sample);
            return;
        }
        while self.audio_queue_end() < end_sample
            && self.audio_next_packet < self.webm.audio_frame_refs.len()
        {
            let f = self.webm.audio_frame_refs[self.audio_next_packet];
            let packet: Vec<u8> = self.webm.frame_bytes(&self.data, &f).to_vec();
            self.audio_next_packet += 1;
            let info = match opus::parse_packet(&packet) {
                Ok(i) => i,
                Err(e) => {
                    self.audio_error = Some(e);
                    self.audio_eof = true;
                    break;
                }
            };
            let dur = info.total_samples() as i64;
            let mut seg_start = f.timestamp_ms * SAMPLES_PER_MS;
            let ch = if info.stereo { 2 } else { 1 };
            // Timeline gap after streaming has
            // started means packet(s) missing from
            // the file. Slice 12: this packet's LBRR
            // describes the immediately preceding
            // (lost) packet, recovered into the tail
            // of the gap. Slice 13: everything LBRR
            // cannot cover — the head of a multi-
            // packet gap, CELT-only gaps, FEC-off
            // streams — is PLC-concealed in exact
            // timeline slots (decaying, capped at
            // 60 ms consecutive, then counted
            // silence). PLC for the head is generated
            // before the FEC recovery so decoder
            // state advances chronologically; if FEC
            // then fails, the reserved tail is
            // concealed as the continuation.
            let effective_start = seg_start + self.audio_skip.min(dur);
            let gap_before = effective_start - self.audio_queue_end();
            let mut fec_pcm: Vec<f32> = Vec::new();
            if self.audio_decoded_any && gap_before > 0 {
                let reserve = if gap_before >= dur
                    && info.mode != opus::Mode::CeltOnly
                {
                    dur
                } else {
                    0
                };
                let head = gap_before - reserve;
                if head > 0 {
                    fec_pcm = self.audio_plc_stereo(head as usize, ch, false);
                }
                let mut fec_done = false;
                if reserve > 0 {
                    let mut raw_fec: Vec<f32> = Vec::new();
                    if let Ok(n) =
                        self.audio_dec.decode_fec_packet(&packet, &mut raw_fec)
                    {
                        if n as i64 == reserve {
                            for sidx in 0..n {
                                let l =
                                    raw_fec.get(sidx * ch).copied().unwrap_or(0.0);
                                let r = if ch == 2 {
                                    raw_fec.get(sidx * ch + 1).copied().unwrap_or(l)
                                } else {
                                    l
                                };
                                fec_pcm.push(l);
                                fec_pcm.push(r);
                            }
                            self.audio_stats.fec_packets += 1;
                            self.audio_stats.fec_recovered_frames += n as u64;
                            fec_done = true;
                        }
                    }
                }
                if reserve > 0 && !fec_done {
                    let tail = self.audio_plc_stereo(reserve as usize, ch, false);
                    fec_pcm.extend_from_slice(&tail);
                }
            }
            // Decode to stereo f32 (mono duplicated).
            // All three modes go through the one
            // decoder; hybrid packets are audible
            // (slice 11) with redundancy cross-fade
            // (slice 12). A corrupt packet is first
            // offered LBRR FEC recovery from the
            // next packet (slice 12); failing that
            // it is PLC-concealed for exactly its
            // duration (slice 13), and a DTX packet
            // gets comfort noise at the measured
            // tail level. Playback continues and the
            // timeline never slips.
            match info.mode {
                opus::Mode::CeltOnly => self.audio_stats.celt_packets += 1,
                opus::Mode::SilkOnly => self.audio_stats.silk_packets += 1,
                opus::Mode::Hybrid => self.audio_stats.hybrid_packets += 1,
            }
            let cross_before = self.audio_dec.redundancy_crossfaded;
            let plc_before = (
                self.audio_dec.plc_calls,
                self.audio_dec.plc_comfort_samples,
                self.audio_dec.plc_silence_samples,
            );
            let mut pcm: Vec<f32> = Vec::new();
            let mut raw: Vec<f32> = Vec::new();
            match self.audio_dec.decode_packet(&packet, &mut raw) {
                Ok(n) => {
                    // DTX frames inside the packet
                    // generated comfort noise in the
                    // decoder (slice 16); count it in
                    // the same PLC counters the
                    // concealment path uses.
                    self.audio_stats.plc_calls +=
                        self.audio_dec.plc_calls - plc_before.0;
                    self.audio_stats.plc_comfort_frames +=
                        self.audio_dec.plc_comfort_samples - plc_before.1;
                    let dtx_silence =
                        self.audio_dec.plc_silence_samples - plc_before.2;
                    self.audio_stats.plc_silence_frames += dtx_silence;
                    self.audio_stats.silence_frames += dtx_silence;
                    pcm.reserve(n * 2);
                    for sidx in 0..n {
                        let l = raw.get(sidx * ch).copied().unwrap_or(0.0);
                        let r = if ch == 2 {
                            raw.get(sidx * ch + 1).copied().unwrap_or(l)
                        } else {
                            l
                        };
                        pcm.push(l);
                        pcm.push(r);
                    }
                    while (pcm.len() / 2) < dur as usize {
                        pcm.push(0.0);
                        pcm.push(0.0);
                        self.audio_stats.silence_frames += 1;
                    }
                }
                Err(e) => {
                    self.audio_error = Some(e);
                    let mut recovered = false;
                    if !e.contains("DTX") {
                        if let Some(nf) =
                            self.webm.audio_frame_refs.get(self.audio_next_packet)
                        {
                            let next_packet: Vec<u8> =
                                self.webm.frame_bytes(&self.data, nf).to_vec();
                            if let Ok(ninfo) = opus::parse_packet(&next_packet) {
                                if ninfo.total_samples() as i64 == dur
                                    && ninfo.mode != opus::Mode::CeltOnly
                                {
                                    let nch = if ninfo.stereo { 2 } else { 1 };
                                    let mut raw_fec: Vec<f32> = Vec::new();
                                    if let Ok(n) = self
                                        .audio_dec
                                        .decode_fec_packet(&next_packet, &mut raw_fec)
                                    {
                                        for sidx in 0..n {
                                            let l = raw_fec
                                                .get(sidx * nch)
                                                .copied()
                                                .unwrap_or(0.0);
                                            let r = if nch == 2 {
                                                raw_fec
                                                    .get(sidx * nch + 1)
                                                    .copied()
                                                    .unwrap_or(l)
                                            } else {
                                                l
                                            };
                                            pcm.push(l);
                                            pcm.push(r);
                                        }
                                        self.audio_stats.fec_packets += 1;
                                        self.audio_stats.fec_recovered_frames +=
                                            n as u64;
                                        recovered = true;
                                    }
                                }
                            }
                        }
                    }
                    if !recovered {
                        // DTX: comfort noise at the
                        // measured level. Corrupt with
                        // no LBRR: PLC extrapolation.
                        // Both exact-duration, counted.
                        let dtx = e.contains("DTX");
                        pcm = self.audio_plc_stereo(dur as usize, ch, dtx);
                    }
                }
            }
            self.audio_stats.redundancy_crossfaded +=
                self.audio_dec.redundancy_crossfaded - cross_before;
            self.audio_decoded_any = true;
            // OpusHead pre-skip: encoder delay at the
            // stream start is not part of the timeline.
            if self.audio_skip > 0 {
                let skip = self.audio_skip.min(dur);
                seg_start += skip;
                pcm.drain(..(skip as usize) * 2);
                self.audio_skip -= skip;
            }
            let seg_frames = (pcm.len() / 2) as i64;
            let queue_end = self.audio_queue_end();
            if seg_start + seg_frames <= queue_end {
                continue; // entirely already covered
            }
            if seg_start > queue_end {
                let gap = seg_start - queue_end;
                let fec_frames = (fec_pcm.len() / 2) as i64;
                if fec_frames > 0 && fec_frames <= gap {
                    // Concealed/recovered audio for
                    // the gap, exactly on timeline;
                    // any remainder (pre-skip edge)
                    // is counted silence.
                    let silence = gap - fec_frames;
                    if silence > 0 {
                        self.audio_queue.resize(
                            self.audio_queue.len() + (silence as usize) * 2,
                            0.0,
                        );
                        self.audio_stats.silence_frames += silence as u64;
                    }
                    self.audio_queue.extend_from_slice(&fec_pcm);
                } else {
                    self.audio_queue
                        .resize(self.audio_queue.len() + (gap as usize) * 2, 0.0);
                    self.audio_stats.silence_frames += gap as u64;
                }
            }
            let trim = (self.audio_queue_end() - seg_start).max(0) as usize;
            self.audio_queue.extend_from_slice(&pcm[trim * 2..]);
        }
        if self.audio_next_packet >= self.webm.audio_frame_refs.len() {
            self.audio_eof = true;
        }
    }

    /// A/V-sync submission decision for one player
    /// tick. `sink_buffered_frames` is how much audio
    /// the sink already holds unplayed. Returns the
    /// next stereo i16 chunk to write to the sink
    /// (possibly empty), already volume/mute/gain
    /// applied. Pure over (position, sink state) so
    /// the host test drives exactly this logic with a
    /// fake sink.
    ///
    /// Policy: keep AUDIO_TARGET_BUFFER_MS queued
    /// ahead of the video position; hold when the sink
    /// holds over AUDIO_MAX_BUFFER_MS (audio clock
    /// ahead — drift); drop and re-align when the
    /// next audio is over AUDIO_DROP_LATE_MS behind
    /// the picture; silence-pad underrun (counted)
    /// rather than stall the timeline. At track EOF
    /// returns what remains, then empty.
    pub fn take_audio(&mut self, sink_buffered_frames: usize) -> Vec<i16> {
        if self.state != PlayState::Playing || !self.has_audio() {
            return Vec::new();
        }
        if !self.audio_started {
            let pos = self.position_ms;
            self.audio_reset(pos);
        }
        let pos_sample = self.position_ms.max(0) * SAMPLES_PER_MS;
        // Drop stale audio after a stall.
        if self.audio_cursor < pos_sample - AUDIO_DROP_LATE_MS * SAMPLES_PER_MS {
            self.audio_stats.dropped_frames +=
                (pos_sample - self.audio_cursor) as u64;
            self.audio_cursor = pos_sample;
            if self.audio_queue_end() <= self.audio_cursor {
                self.audio_queue.clear();
                self.audio_queue_head = 0;
                self.audio_queue_start = self.audio_cursor;
            }
        }
        // Advance the queue head to the cursor.
        if self.audio_queue_start < self.audio_cursor {
            let adv = ((self.audio_cursor - self.audio_queue_start) as usize)
                .min(self.audio_queue.len() / 2 - self.audio_queue_head);
            self.audio_queue_head += adv;
            self.audio_queue_start += adv as i64;
            if self.audio_queue_start < self.audio_cursor {
                // Queue exhausted before the cursor:
                // re-base (ensure pads from here).
                self.audio_queue.clear();
                self.audio_queue_head = 0;
                self.audio_queue_start = self.audio_cursor;
            }
        }
        if sink_buffered_frames as i64 > AUDIO_MAX_BUFFER_MS * SAMPLES_PER_MS {
            self.audio_stats.holds += 1;
            return Vec::new();
        }
        let mut want = AUDIO_TARGET_BUFFER_MS * SAMPLES_PER_MS
            - sink_buffered_frames as i64;
        // Never submit past target ahead of the picture,
        // however empty the sink claims to be.
        want = want.min(
            pos_sample + AUDIO_TARGET_BUFFER_MS * SAMPLES_PER_MS
                - self.audio_cursor,
        );
        if want <= 0 {
            return Vec::new();
        }
        self.audio_ensure_until(self.audio_cursor + want);
        let avail = (self.audio_queue_end() - self.audio_cursor).max(0);
        let take = want.min(avail);
        let gain = if self.muted {
            0.0
        } else {
            self.volume.clamp(0.0, 1.0) * self.audio_gain
        };
        let mut out: Vec<i16> = Vec::with_capacity((want * 2) as usize);
        for i in 0..take as usize {
            let base = (self.audio_queue_head + i) * 2;
            for c in 0..2 {
                let s = self.audio_queue.get(base + c).copied().unwrap_or(0.0)
                    * gain;
                out.push((s.clamp(-1.0, 1.0) * 32767.0) as i16);
            }
        }
        self.audio_queue_head += take as usize;
        self.audio_queue_start += take;
        self.audio_cursor += take;
        let mut submitted = take;
        if take < want && !self.audio_eof {
            // Underrun (decode error / missing data):
            // pad silence so A/V sync survives; counted.
            let pad = want - take;
            out.resize(out.len() + (pad as usize) * 2, 0);
            self.audio_stats.silence_frames += pad as u64;
            self.audio_stats.underruns += 1;
            self.audio_cursor += pad;
            self.audio_queue_start = self.audio_cursor;
            submitted += pad;
        }
        self.audio_stats.submitted_frames += submitted as u64;
        out
    }

    /// One-line audio-sync status for serial logs.
    pub fn audio_status_line(&self) -> alloc::string::String {
        let s = &self.audio_stats;
        alloc::format!(
            "audio sub={} drop={} pad={} celt={} silk={} hybrid={} vorbis={} fec={}/{} plc={}/{}+{} redx={} under={} holds={} flush={} cursor_ms={} eof={}{}",
            s.submitted_frames,
            s.dropped_frames,
            s.silence_frames,
            s.celt_packets,
            s.silk_packets,
            s.hybrid_packets,
            s.vorbis_packets,
            s.fec_packets,
            s.fec_recovered_frames,
            s.plc_calls,
            s.plc_frames,
            s.plc_comfort_frames,
            s.redundancy_crossfaded,
            s.underruns,
            s.holds,
            s.flushes,
            self.audio_cursor / SAMPLES_PER_MS,
            self.audio_eof,
            match self.audio_error {
                Some(e) => alloc::format!(" err={}", e),
                None => alloc::string::String::new(),
            },
        )
    }

    /// Index of the last displayed frame at or before `ms`
    /// (0 if none). Invisible altref frames carry a future
    /// timestamp and sit earlier in the file, so the whole
    /// list is scanned and they are skipped here (they are
    /// still decoded, in file order, on the way).
    fn frame_at_or_before(&self, ms: i64) -> usize {
        let mut best = 0usize;
        for (i, f) in self.webm.frames.iter().enumerate() {
            if !f.invisible && f.timestamp_ms <= ms {
                best = i;
            }
        }
        best
    }

    /// Index of the last key frame at or before frame
    /// `target` in decode (file) order.
    fn keyframe_at_or_before_index(&self, target: usize) -> usize {
        let mut i = target;
        loop {
            if self.webm.frames[i].keyframe {
                return i;
            }
            if i == 0 {
                return 0;
            }
            i -= 1;
        }
    }

    /// Decode frame `idx` through the stream decoder and,
    /// if it is a shown frame, display it. Returns true
    /// when the displayed image changed.
    fn decode_frame(&mut self, idx: usize) -> bool {
        let frame = self.webm.frames[idx];
        // Copy the payload out so the decoder borrow does
        // not fight the player borrow.
        let bytes: Vec<u8> = self.webm.frame_bytes(&self.data, &frame).to_vec();
        match self.decoder.decode(&bytes) {
            Ok(decoded) => {
                self.decoded_upto = idx;
                if decoded.keyframe {
                    self.keyframes_decoded += 1;
                } else {
                    self.inter_decoded += 1;
                }
                self.error = None;
                if decoded.show_frame {
                    self.current_image = Some(Arc::new(decoded.image));
                    self.displayed = idx;
                    true
                } else {
                    self.invisible_decoded += 1;
                    false
                }
            }
            Err(e) => {
                self.error = Some(e);
                // Force a restart from a key frame next time.
                self.decoded_upto = usize::MAX;
                false
            }
        }
    }

    /// Decode and display the frame at or before `ms`,
    /// decoding every intervening frame in order (inter
    /// frames depend on their predecessors). A backward or
    /// discontinuous jump restarts from the key frame at or
    /// before the target. Returns true when the displayed
    /// image changed.
    fn show_frame_at(&mut self, ms: i64) -> bool {
        if self.webm.frames.is_empty() {
            return false;
        }
        let target = self.frame_at_or_before(ms);
        if target == self.displayed && self.current_image.is_some() {
            return false;
        }
        let start = if self.decoded_upto != usize::MAX
            && self.decoded_upto < target
            && self.current_image.is_some()
        {
            // Continue sequentially from where we are, unless
            // a key frame between here and the target makes
            // a restart cheaper and equally exact. (Decoding
            // through is always correct; restart only when
            // the key frame is the target itself.)
            if self.webm.frames[target].keyframe {
                target
            } else {
                self.decoded_upto + 1
            }
        } else if self.decoded_upto == target {
            // Already decoded (e.g. an invisible frame was
            // the target); nothing new to show.
            return false;
        } else {
            self.keyframe_at_or_before_index(target)
        };
        let mut changed = false;
        for idx in start..=target {
            if self.decode_frame(idx) {
                changed = true;
            }
            if self.error.is_some() {
                break;
            }
        }
        changed
    }

    pub fn play(&mut self, now_tick: u64) {
        if self.state == PlayState::Ended {
            self.position_ms = 0;
            self.displayed = usize::MAX;
            self.decoded_upto = usize::MAX;
            self.decoder = vp8::Vp8Decoder::new();
            self.show_frame_at(0);
        }
        if self.state != PlayState::Playing {
            // (Re)start audio aligned to the position;
            // the browser flushes any stale sink audio.
            self.audio_flush();
        }
        self.state = PlayState::Playing;
        self.last_tick = now_tick;
    }

    pub fn pause(&mut self) {
        if self.state == PlayState::Playing {
            self.state = PlayState::Paused;
            // Browser stops/flushes the sink; resume
            // re-aligns audio to the paused position
            // (the ~240 ms that was queued is dropped,
            // not played late).
            self.audio_flush();
        }
    }

    pub fn toggle(&mut self, now_tick: u64) {
        if self.state == PlayState::Playing {
            self.pause();
        } else {
            self.play(now_tick);
        }
    }

    /// Seek to an absolute position (ms, clamped). Decodes
    /// from the key frame at or before the target through
    /// to the target frame, so the displayed frame is
    /// exact; position reports the requested time, as
    /// HTMLMediaElement does.
    pub fn seek_ms(&mut self, ms: i64, now_tick: u64) -> bool {
        let dur = self.duration_ms() as i64;
        self.position_ms = ms.clamp(0, dur.max(0));
        self.last_tick = now_tick;
        if self.state == PlayState::Ended && self.position_ms < dur {
            self.state = PlayState::Paused;
        }
        // Queued sink audio is from the old position:
        // flush it; next chunk re-aligns (with decoder
        // warmup) to the seek target.
        self.audio_flush();
        self.show_frame_at(self.position_ms)
    }

    /// Advance playback to `now_tick` (1 tick = 1 ms).
    /// Returns true when the displayed frame changed and
    /// the page should re-render.
    pub fn poll(&mut self, now_tick: u64) -> bool {
        if self.state != PlayState::Playing {
            self.last_tick = now_tick;
            return false;
        }
        let elapsed = now_tick.wrapping_sub(self.last_tick) as i64;
        self.last_tick = now_tick;
        if elapsed <= 0 {
            return false;
        }
        self.position_ms += elapsed;
        let dur = self.duration_ms() as i64;
        if dur > 0 && self.position_ms >= dur {
            if self.loop_playback {
                self.position_ms %= dur.max(1);
                self.displayed = usize::MAX;
                self.decoded_upto = usize::MAX;
                self.decoder = vp8::Vp8Decoder::new();
                self.audio_flush();
            } else {
                self.position_ms = dur;
                self.state = PlayState::Ended;
                self.audio_flush();
            }
        }
        self.show_frame_at(self.position_ms)
    }

    /// One-line status for serial logs / controls overlay.
    pub fn status_line(&self) -> alloc::string::String {
        alloc::format!(
            "{}x{} {} pos={}ms dur={}ms frames={} keyframes={} decoded={} inter_decoded={} invisible={} audio={}",
            self.width(),
            self.height(),
            match self.state {
                PlayState::Playing => "playing",
                PlayState::Paused => "paused",
                PlayState::Ended => "ended",
            },
            self.position_ms,
            self.duration_ms(),
            self.frame_count(),
            self.keyframe_count(),
            self.keyframes_decoded,
            self.inter_decoded,
            self.invisible_decoded,
            self.audio_codec().unwrap_or("none"),
        )
    }
}

/// Native-controls geometry, shared by render (paint) and
/// the browser click handler (hit-test) so they cannot
/// drift. Coordinates are relative to the video box.
/// Layout: a 28 px bar at the bottom of the box; play/pause
/// button 36 px wide at the left; seek track fills the
/// rest with 8 px padding; time text is painted by render
/// between button and track on wide boxes (hit-test only
/// needs button + track).
pub const CONTROLS_H: f32 = 28.0;
pub const PLAY_BTN_W: f32 = 36.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ControlHit {
    PlayPause,
    /// Seek to this fraction (0.0..=1.0) of the duration.
    Seek(f32),
    None,
}

pub fn controls_hit(box_w: f32, box_h: f32, x: f32, y: f32) -> ControlHit {
    if box_w <= 0.0 || box_h <= CONTROLS_H || x < 0.0 || y < box_h - CONTROLS_H || y >= box_h {
        return ControlHit::None;
    }
    if x < PLAY_BTN_W {
        return ControlHit::PlayPause;
    }
    let track_x0 = PLAY_BTN_W + 8.0;
    let track_x1 = (box_w - 8.0).max(track_x0 + 1.0);
    if x >= track_x0 && x <= track_x1 {
        let frac = (x - track_x0) / (track_x1 - track_x0);
        return ControlHit::Seek(frac.clamp(0.0, 1.0));
    }
    ControlHit::None
}

/// Seek-track fill fraction for painting.
pub fn seek_fraction(position_ms: i64, duration_ms: u64) -> f32 {
    if duration_ms == 0 {
        return 0.0;
    }
    (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
}
