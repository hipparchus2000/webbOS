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
//! fixtures to 16-bit quantisation). SILK-only and
//! hybrid packets are counted and named, not faked
//! (no SILK LPC/LTP yet), and Vorbis is inventoried
//! only. Playback is still silent: there is no audio
//! sink / A/V sync wiring in the player tick yet, so
//! decoded PCM is available but not yet heard. No
//! H.264 anywhere: royalty-free VP8 first.
//!
//! The player is a pure state machine over (file bytes,
//! demuxed frame index, tick clock) so the host test
//! (tests/video_host_test.rs) drives exactly the code the
//! browser runs.

use alloc::sync::Arc;
use alloc::vec::Vec;

use super::image::Image;
use super::{opus, opus_celt_synth, vp8, webm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayState {
    Paused,
    Playing,
    Ended,
}

/// Decoded Opus audio for a WebM track: interleaved
/// f32 PCM at 48 kHz from the CELT-only packets, with
/// the packet-mode mix counted honestly. SILK-only
/// and hybrid packets contribute no samples yet (no
/// SILK decoding), so a mixed-mode track's PCM has
/// gaps where those packets sat; `silk_packets` /
/// `hybrid_packets` say how many. Nothing is faked.
#[derive(Debug, Clone)]
pub struct OpusPcm {
    pub pcm: Vec<f32>,
    pub channels: usize,
    pub sample_rate: u32,
    pub samples_per_channel: usize,
    pub celt_packets: u64,
    pub silk_packets: u64,
    pub hybrid_packets: u64,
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

    /// Decode the retained Opus track to PCM. CELT-only
    /// packets decode through the stateful slice-7
    /// decoder in file order; SILK-only and hybrid
    /// packets are counted and skipped (named in the
    /// counts, no samples invented), which also means
    /// CELT state does not carry across them exactly as
    /// a full Opus decoder's would. None for non-Opus
    /// audio; Err names the first framing/decode error.
    /// This produces samples; hearing them needs the
    /// audio-sink / A/V-sync slice, so browser playback
    /// is still silent.
    pub fn decode_opus_pcm(&self) -> Option<Result<OpusPcm, &'static str>> {
        let track = self.webm.audio_track.as_ref()?;
        if track.codec != "A_OPUS" {
            return None;
        }
        let mut dec = opus_celt_synth::CeltPcmDecoder::new();
        let mut out = OpusPcm {
            pcm: Vec::new(),
            channels: 0,
            sample_rate: 48_000,
            samples_per_channel: 0,
            celt_packets: 0,
            silk_packets: 0,
            hybrid_packets: 0,
        };
        for f in &self.webm.audio_frame_refs {
            let packet = self.webm.frame_bytes(&self.data, f);
            let info = match opus::parse_packet(packet) {
                Ok(i) => i,
                Err(e) => return Some(Err(e)),
            };
            match info.mode {
                opus::Mode::CeltOnly => {
                    out.celt_packets += 1;
                    out.channels = if info.stereo { 2 } else { 1 };
                    match dec.decode_packet(packet, &mut out.pcm) {
                        Ok(n) => out.samples_per_channel += n,
                        Err(e) => return Some(Err(e)),
                    }
                }
                opus::Mode::SilkOnly => out.silk_packets += 1,
                opus::Mode::Hybrid => out.hybrid_packets += 1,
            }
        }
        Some(Ok(out))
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
        self.state = PlayState::Playing;
        self.last_tick = now_tick;
    }

    pub fn pause(&mut self) {
        if self.state == PlayState::Playing {
            self.state = PlayState::Paused;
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
            } else {
                self.position_ms = dur;
                self.state = PlayState::Ended;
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
