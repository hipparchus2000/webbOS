//! <video> playback: WebM/VP8 player state machine.
//!
//! Honest scope (see docs/VIDEO-BT.md): the in-tree VP8
//! decoder (vp8.rs, written for lossy WebP) decodes VP8
//! *key frames* fully. VP8 inter-frame motion compensation
//! is not implemented yet, so during playback the player
//! shows each key frame and holds it until the next key
//! frame, counting the inter frames it skipped. Files
//! encoded with a short GOP (the sample, and most
//! screen-capture / short-clip WebM) play as recognisable
//! motion; a typical 5-10 s GOP feature film would be a
//! slideshow of key frames. That limit is reported in the
//! player state (`inter_skipped`) and in the controls
//! overlay, never hidden. Seeking lands on the key frame
//! at or before the target, which is exact.
//!
//! Audio tracks in the WebM (Opus/Vorbis) are inventoried
//! by the demuxer but not decoded yet, so playback is
//! silent. No H.264 anywhere: royalty-free VP8 first.
//!
//! The player is a pure state machine over (file bytes,
//! demuxed frame index, tick clock) so the host test
//! (tests/video_host_test.rs) drives exactly the code the
//! browser runs.

use alloc::sync::Arc;
use alloc::vec::Vec;

use super::image::Image;
use super::{vp8, webm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayState {
    Paused,
    Playing,
    Ended,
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
    pub current_image: Option<Arc<Image>>,
    /// Inter frames passed over without decoding (the
    /// key-frame-only limit, counted honestly).
    pub inter_skipped: u64,
    /// Key frames actually decoded.
    pub keyframes_decoded: u64,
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
            current_image: None,
            inter_skipped: 0,
            keyframes_decoded: 0,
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

    /// Decode and display the key frame at or before `ms`.
    /// Returns true when the displayed image changed.
    fn show_frame_at(&mut self, ms: i64) -> bool {
        let idx = self.webm.keyframe_at_or_before(ms);
        if idx == self.displayed && self.current_image.is_some() {
            return false;
        }
        let frame = self.webm.frames[idx];
        let bytes = self.webm.frame_bytes(&self.data, &frame);
        // VP8 frame tag bit 0: 0 = key frame. The demuxer
        // keyframe flag comes from the container; trust the
        // bitstream over the container.
        if bytes.is_empty() || bytes[0] & 1 != 0 {
            self.error = Some("vp8: frame at seek point is not a key frame");
            return false;
        }
        match vp8::decode_vp8(bytes) {
            Ok(img) => {
                self.current_image = Some(Arc::new(img));
                self.displayed = idx;
                self.keyframes_decoded += 1;
                self.error = None;
                true
            }
            Err(e) => {
                self.error = Some(e);
                false
            }
        }
    }

    pub fn play(&mut self, now_tick: u64) {
        if self.state == PlayState::Ended {
            self.position_ms = 0;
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

    /// Seek to an absolute position (ms, clamped). Lands on
    /// the key frame at or before the target; position
    /// reports the requested time, as HTMLMediaElement does.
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
        let old_pos = self.position_ms;
        self.position_ms += elapsed;
        let dur = self.duration_ms() as i64;
        if dur > 0 && self.position_ms >= dur {
            if self.loop_playback {
                self.position_ms %= dur.max(1);
                self.displayed = usize::MAX;
            } else {
                self.position_ms = dur;
                self.state = PlayState::Ended;
            }
        }
        // Count inter frames whose timestamps we passed.
        for f in &self.webm.frames {
            if f.timestamp_ms > old_pos && f.timestamp_ms <= self.position_ms && !f.keyframe
            {
                self.inter_skipped += 1;
            }
        }
        self.show_frame_at(self.position_ms)
    }

    /// One-line status for serial logs / controls overlay.
    pub fn status_line(&self) -> alloc::string::String {
        alloc::format!(
            "{}x{} {} pos={}ms dur={}ms frames={} keyframes={} decoded={} inter_skipped={} audio={}",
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
            self.inter_skipped,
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
