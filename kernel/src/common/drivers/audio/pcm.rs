//! PCM plumbing for voice (Stage 72, VOICE_TOOLS_DESIGN §2).
//!
//! One format contract above the drivers:
//! - capture/consumption: 16 kHz, 16-bit, mono (Whisper + VAD);
//! - playback: 48 kHz, 16-bit, stereo at the driver, fed by
//!   `resample_to_stereo48` from any mono rate (formant synth
//!   22050 Hz, thinking blip 22050 Hz, future Piper 22050 Hz).
//!
//! Also here: RMS/peak, the VAD (direct port of the Python
//! reference `listen_and_record`), and a WAV encoder for
//! `REC.WAV`. Everything is pure logic over slices — testable on
//! synthetic PCM with no mic (`audio vadtest`).

use alloc::vec::Vec;

use crate::ai::math::sqrt_f32;

/// Capture/consumption rate: what Whisper and the VAD want.
pub const CAPTURE_RATE: u32 = 16_000;
/// VAD frame: 1024 samples at 16 kHz = 64 ms. The Python reference
/// reads 1024-sample frames at the mic's native rate and downsamples
/// by `rate/16000`, so a frame is 1024/factor samples at 16 kHz
/// (341 at 48 kHz, 21.3 ms). Here capture is decimated to 16 kHz
/// first and framed at 1024/16 kHz; the *time constants* (trigger
/// ~0.1 s, pre-roll 0.5 s, hangover 0.9 s, cap 30 s, trailing trim
/// 0.5 s) are preserved, expressed in 64 ms frames. That is the
/// design doc's stated framing (§2).
pub const VAD_FRAME: usize = 1024;
/// Python `SPEECH_THRESHOLD`: RMS on 16-bit samples; room noise
/// floor ~140-160, speech well clear of it.
pub const VAD_THRESHOLD: f32 = 160.0;
/// ~0.1 s of above-threshold frames to trigger (Python:
/// trigger_frames=5 at 21.3 ms; 2 x 64 ms = 128 ms here).
const VAD_TRIGGER_FRAMES: u32 = 2;
/// 0.5 s pre-roll (8 x 64 ms = 512 ms).
const VAD_PREROLL_FRAMES: usize = 8;
/// 0.9 s silence hangover (14 x 64 ms = 896 ms).
const VAD_HANGOVER_FRAMES: usize = 14;
/// 30 s utterance cap (469 x 64 ms = 30.0 s).
const VAD_MAX_FRAMES: usize = 469;
/// Trailing silence kept after last speech: 0.5 s (8 frames).
const VAD_TAIL_FRAMES: usize = 8;

/// RMS level of 16-bit mono samples (0..32768 scale, Python `_rms`).
pub fn rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut acc: f64 = 0.0;
    for &s in samples {
        acc += (s as f64) * (s as f64);
    }
    sqrt_f32((acc / samples.len() as f64) as f32)
}

/// Peak absolute sample (0..32768).
pub fn peak(samples: &[i16]) -> u32 {
    samples.iter().map(|&s| (s as i32).unsigned_abs()).max().unwrap_or(0)
}

/// FNV-1a checksum over PCM samples — the Pi leg's proof (no audio
/// out on raspi3b QEMU; the checksum on serial is compared against
/// the x86 run of the same synth, design §6).
pub fn pcm_checksum(samples: &[i16]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &s in samples {
        for b in (s as u16).to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// Linear-interpolation resample, mono `rate` -> stereo 48 kHz
/// interleaved. Linear is inaudible for speech here (design §2).
pub fn resample_to_stereo48(mono: &[i16], rate: u32) -> Vec<i16> {
    if mono.is_empty() || rate == 0 {
        return Vec::new();
    }
    let out_frames = (mono.len() as u64 * super::SAMPLE_RATE as u64 / rate as u64) as usize;
    let mut out = Vec::with_capacity(out_frames * 2);
    let step = rate as f32 / super::SAMPLE_RATE as f32;
    for i in 0..out_frames {
        let pos = i as f32 * step;
        let idx = pos as usize;
        let frac = pos - idx as f32;
        let a = mono[idx.min(mono.len() - 1)] as f32;
        let b = mono[(idx + 1).min(mono.len() - 1)] as f32;
        let v = (a + (b - a) * frac) as i16;
        out.push(v);
        out.push(v);
    }
    out
}

/// Decimate 48 kHz stereo interleaved -> 16 kHz mono: channel
/// average, 31-tap FIR low-pass (cutoff ~7 kHz), divide by 3.
/// The Python reference used nearest-sample (aliases); the design
/// asks for the FIR done properly (~60 lines, §2).
pub fn decimate48_stereo_to_16k_mono(stereo: &[i16]) -> Vec<i16> {
    let frames = stereo.len() / 2;
    if frames == 0 {
        return Vec::new();
    }
    // Mono mix first (f32 to avoid overflow/clipping in the FIR).
    let mut mono = Vec::with_capacity(frames);
    for f in 0..frames {
        mono.push((stereo[f * 2] as f32 + stereo[f * 2 + 1] as f32) * 0.5);
    }
    // Windowed-sinc FIR, 31 taps, fc = 7000/48000 cycles/sample,
    // Hamming window, normalised to unity DC gain. Coefficients
    // computed at runtime with the kernel's sin_cos (deterministic).
    const TAPS: usize = 31;
    const HALF: i32 = (TAPS / 2) as i32;
    let fc = 7000.0f32 / 48000.0;
    let mut coef = [0f32; TAPS];
    let mut sum = 0f32;
    for i in 0..TAPS {
        let n = i as i32 - HALF;
        let sinc = if n == 0 {
            2.0 * fc
        } else {
            let x = 2.0 * core::f32::consts::PI * fc * n as f32;
            let (s, _) = crate::ai::math::sin_cos_f32(x);
            s / (core::f32::consts::PI * n as f32)
        };
        let warg = 2.0 * core::f32::consts::PI * i as f32 / (TAPS as f32 - 1.0);
        let (_, cw) = crate::ai::math::sin_cos_f32(warg);
        let window = 0.54 - 0.46 * cw;
        coef[i] = sinc * window;
        sum += coef[i];
    }
    for c in coef.iter_mut() {
        *c /= sum;
    }
    let out_len = frames / 3;
    let mut out = Vec::with_capacity(out_len);
    for o in 0..out_len {
        let centre = (o * 3) as i32;
        let mut acc = 0f32;
        for i in 0..TAPS {
            let idx = centre + i as i32 - HALF;
            if idx >= 0 && (idx as usize) < frames {
                acc += coef[i] * mono[idx as usize];
            }
        }
        out.push(acc.clamp(-32768.0, 32767.0) as i16);
    }
    out
}



/// Deinterleave 16-bit PCM bytes to mono by channel averaging
/// (Stage 76 USB capture packet processing; short packets are
/// padded with silence by the caller to keep the sample clock).
pub fn deinterleave_mono(bytes: &[u8], channels: usize) -> Vec<i16> {
    let channels = channels.max(1);
    let frames = bytes.len() / (channels * 2);
    let mut out = Vec::with_capacity(frames);
    for i in 0..frames {
        let mut acc: i32 = 0;
        for c in 0..channels {
            let o = (i * channels + c) * 2;
            acc += i16::from_le_bytes([bytes[o], bytes[o + 1]]) as i32;
        }
        out.push((acc / channels as i32) as i16);
    }
    out
}

/// Resample mono PCM at `rate` to 16 kHz mono (Stage 76: USB
/// capture at the device rate -> Whisper/VAD rate). 48 kHz goes
/// through the FIR decimator (via a stereo duplicate); other
/// rates use linear interpolation, adequate for speech and
/// honest about aliasing above 8 kHz.
pub fn resample_mono_to_16k(mono: &[i16], rate: u32) -> Vec<i16> {
    if mono.is_empty() || rate == 0 {
        return Vec::new();
    }
    if rate == CAPTURE_RATE {
        return mono.to_vec();
    }
    if rate == 48_000 {
        let mut stereo = Vec::with_capacity(mono.len() * 2);
        for &s in mono {
            stereo.push(s);
            stereo.push(s);
        }
        return decimate48_stereo_to_16k_mono(&stereo);
    }
    let out_len = (mono.len() as u64 * CAPTURE_RATE as u64 / rate as u64) as usize;
    let mut out = Vec::with_capacity(out_len);
    let step = rate as f32 / CAPTURE_RATE as f32;
    for i in 0..out_len {
        let pos = i as f32 * step;
        let idx = pos as usize;
        let frac = pos - idx as f32;
        let a = mono[idx.min(mono.len() - 1)] as f32;
        let b = mono[(idx + 1).min(mono.len() - 1)] as f32;
        out.push((a + (b - a) * frac) as i16);
    }
    out
}

/// Voice-activity detector: port of the Python `listen_and_record`
/// state machine (see constants above for the time constants).
///
/// Feed 16 kHz mono frames of `VAD_FRAME` samples with `push_frame`.
/// While idle it keeps a 0.5 s pre-roll ring; the trigger counter
/// decays by 1 on a quiet frame instead of resetting (speech
/// hovering around the threshold still accumulates). Once triggered
/// it records until 0.9 s of silence or the 30 s cap, then
/// `take_utterance` returns pre-roll + speech + 0.5 s tail.
pub struct Vad {
    threshold: f32,
    above: u32,
    recording: bool,
    done: bool,
    preroll: Vec<Vec<i16>>,
    frames: Vec<Vec<i16>>,
    silence: usize,
    last_speech: i64,
}

impl Vad {
    pub fn new(threshold: f32) -> Vad {
        Vad {
            threshold,
            above: 0,
            recording: false,
            done: false,
            preroll: Vec::new(),
            frames: Vec::new(),
            silence: 0,
            last_speech: -1,
        }
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    /// True once an utterance has ended (hangover or cap) and is
    /// waiting in `take_utterance`.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Push one frame. Returns true if this frame completed an
    /// utterance. Frames after completion are ignored until
    /// `take_utterance` resets the detector.
    pub fn push_frame(&mut self, frame: &[i16]) -> bool {
        if self.done {
            return false;
        }
        let level = rms(frame);
        if !self.recording {
            self.preroll.push(frame.to_vec());
            if self.preroll.len() > VAD_PREROLL_FRAMES {
                self.preroll.remove(0);
            }
            if level > self.threshold {
                self.above += 1;
                if self.above >= VAD_TRIGGER_FRAMES {
                    self.recording = true;
                    self.frames = core::mem::take(&mut self.preroll);
                    self.silence = 0;
                    // The trigger frames are the last frames of the
                    // pre-roll; speech is at least that recent.
                    self.last_speech = self.frames.len() as i64 - 1;
                }
            } else {
                self.above = self.above.saturating_sub(1);
            }
            return false;
        }
        self.frames.push(frame.to_vec());
        if level > self.threshold {
            self.silence = 0;
            self.last_speech = self.frames.len() as i64 - 1;
        } else {
            self.silence += 1;
        }
        if self.silence >= VAD_HANGOVER_FRAMES || self.frames.len() >= VAD_MAX_FRAMES {
            self.done = true;
            return true;
        }
        false
    }

    /// Take the finished utterance (pre-roll + speech + 0.5 s tail,
    /// trailing silence trimmed exactly as Python trims it) and
    /// reset for the next one. Empty if none is finished.
    pub fn take_utterance(&mut self) -> Vec<i16> {
        if !self.done {
            return Vec::new();
        }
        let keep = ((self.last_speech + VAD_TAIL_FRAMES as i64 + 1).max(0) as usize)
            .min(self.frames.len());
        let mut out = Vec::with_capacity(keep * VAD_FRAME);
        for f in self.frames.iter().take(keep) {
            out.extend_from_slice(f);
        }
        *self = Vad::new(self.threshold);
        out
    }
}

/// Offline VAD trim (Stage 73): run the detector over a complete
/// 16 kHz mono buffer (a fixed-length capture, or a WAV file) and
/// return the first utterance (pre-roll + speech + tail) if one
/// completes. `None` when no utterance completes — silence, or
/// speech that runs to the end of the buffer without the hangover
/// (the caller then uses the whole buffer; Whisper's own silence
/// padding handles the tail). A partial final frame is ignored.
pub fn vad_trim(samples: &[i16]) -> Option<Vec<i16>> {
    let mut vad = Vad::new(VAD_THRESHOLD);
    for frame in samples.chunks_exact(VAD_FRAME) {
        if vad.push_frame(frame) {
            return Some(vad.take_utterance());
        }
    }
    None
}

/// Encode 16-bit mono PCM as a WAV file (44-byte header).
pub fn wav_encode_mono(samples: &[i16], rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Golden self-test on synthetic PCM (`audio vadtest`): silence,
/// a loud burst, hover-around-threshold decay, hangover end,
/// pre-roll/tail lengths, resampler lengths and alias rejection.
/// Returns (passed, total) and prints one line per check.
pub fn vad_selftest() -> (u32, u32) {
    let mut passed = 0u32;
    let mut total = 0u32;
    let mut check = |name: &str, ok: bool, detail: (u64, u64)| {
        total += 1;
        if ok {
            passed += 1;
        }
        crate::println!("[vadtest] {} {} ({} vs {})",
            if ok { "PASS" } else { "FAIL" }, name, detail.0, detail.1);
    };

    let silence = alloc::vec![0i16; VAD_FRAME];
    // Loud frame: 440 Hz-ish square at amplitude 8000, RMS 8000.
    let loud: Vec<i16> = (0..VAD_FRAME)
        .map(|i| if (i / 18) % 2 == 0 { 8000 } else { -8000 })
        .collect();
    // Quiet-but-nonzero frame: RMS 100, below threshold 160.
    let quiet = alloc::vec![100i16; VAD_FRAME];

    // 1. Pure silence never triggers.
    let mut vad = Vad::new(VAD_THRESHOLD);
    for _ in 0..40 {
        vad.push_frame(&silence);
    }
    check("silence-no-trigger", !vad.is_recording() && !vad.is_done(), (0, 0));

    // 2. Quiet room noise (RMS 100 < 160) never triggers.
    let mut vad = Vad::new(VAD_THRESHOLD);
    for _ in 0..40 {
        vad.push_frame(&quiet);
    }
    check("quiet-no-trigger", !vad.is_recording(), (rms(&quiet) as u64, 160));

    // 3. Burst: 20 silence, 10 loud, then silence. Must trigger,
    //    end on hangover, and the utterance must be
    //    preroll(8) + remaining loud + tail(8) frames, trimmed.
    let mut vad = Vad::new(VAD_THRESHOLD);
    let mut trigger_at = 0usize;
    let mut done_at = 0usize;
    for i in 0..80 {
        let frame = if (20..30).contains(&i) { &loud } else { &silence };
        let was = vad.is_recording();
        if vad.push_frame(frame) {
            done_at = i;
            break;
        }
        if !was && vad.is_recording() {
            trigger_at = i;
        }
    }
    // Trigger needs 2 loud frames: frames 20,21 -> trigger at 21.
    check("burst-trigger-frame", trigger_at == 21, (trigger_at as u64, 21));
    // Last loud frame 29; hangover 14 silence frames: 30..=43.
    check("burst-hangover-end", done_at == 43, (done_at as u64, 43));
    let utt = vad.take_utterance();
    // Frames kept: preroll 8 (14..=21) + loud 22..=29 (8) + tail 8
    // (30..=37) = 24 frames.
    check("burst-utterance-frames", utt.len() == 24 * VAD_FRAME,
        ((utt.len() / VAD_FRAME) as u64, 24));
    // Pre-roll is silence, speech inside, tail silence.
    // Pre-roll frames are 14..=21; 20,21 are the loud trigger
    // frames, so the first 6 utterance frames are silence.
    check("burst-preroll-silent", rms(&utt[..6 * VAD_FRAME]) == 0.0, (0, 0));
    check("burst-speech-loud", rms(&utt[8 * VAD_FRAME..14 * VAD_FRAME]) > 4000.0,
        (rms(&utt[8 * VAD_FRAME..14 * VAD_FRAME]) as u64, 8000));
    check("burst-tail-silent", rms(&utt[17 * VAD_FRAME..]) == 0.0, (0, 0));

    // 4. Decay: loud, quiet, loud, loud triggers (counter 1,0,1,2)
    //    but loud,quiet,quiet,loud does not (1,0,0,1).
    let mut vad = Vad::new(VAD_THRESHOLD);
    for f in [&loud, &quiet, &loud, &loud] {
        vad.push_frame(f);
    }
    check("decay-hover-triggers", vad.is_recording(), (1, 1));
    let mut vad = Vad::new(VAD_THRESHOLD);
    for f in [&loud, &quiet, &quiet, &loud] {
        vad.push_frame(f);
    }
    check("decay-decays-away", !vad.is_recording(), (0, 0));

    // 5. 30 s cap: continuous loud ends at max frames.
    let mut vad = Vad::new(VAD_THRESHOLD);
    let mut capped = false;
    for _ in 0..600 {
        if vad.push_frame(&loud) {
            capped = true;
            break;
        }
    }
    let utt = vad.take_utterance();
    check("cap-30s", capped && utt.len() <= VAD_MAX_FRAMES * VAD_FRAME,
        ((utt.len() / VAD_FRAME) as u64, VAD_MAX_FRAMES as u64));

    // 6. Resamplers: 22050 -> 48k stereo length; 48k stereo -> 16k
    //    mono length; DC passes decimation; a 12 kHz tone (above
    //    the 8 kHz output Nyquist) is attenuated by the FIR, not
    //    aliased at full amplitude (nearest-sample would alias it
    //    to 4 kHz at ~full level).
    let mono22 = alloc::vec![1000i16; 22050];
    let st = resample_to_stereo48(&mono22, 22050);
    check("upsample-len", st.len() == 96000, (st.len() as u64, 96000));
    let dc48 = alloc::vec![4000i16; 48000 * 2];
    let dc16 = decimate48_stereo_to_16k_mono(&dc48);
    let dc_mid = rms(&dc16[4000..12000]);
    check("decimate-dc", dc16.len() == 16000 && (dc_mid - 4000.0).abs() < 40.0,
        (dc_mid as u64, 4000));
    let mut tone12 = Vec::with_capacity(48000 * 2);
    for i in 0..48000 {
        let (s, _) = crate::ai::math::sin_cos_f32(
            2.0 * core::f32::consts::PI * 12000.0 * i as f32 / 48000.0);
        let v = (s * 10000.0) as i16;
        tone12.push(v);
        tone12.push(v);
    }
    let alias = decimate48_stereo_to_16k_mono(&tone12);
    let alias_rms = rms(&alias[4000..12000]);
    check("decimate-alias-reject", alias_rms < 700.0, (alias_rms as u64, 7071));

    // 7. Offline vad_trim (Stage 73): burst buffer trims to the
    // same 24 frames as leg 3; pure silence returns None.
    let mut buf = Vec::new();
    for i in 0..80 {
        buf.extend_from_slice(if (20..30).contains(&i) { &loud } else { &silence });
    }
    let trimmed = vad_trim(&buf);
    check("vad-trim-burst",
        trimmed.as_ref().map(|t| t.len()) == Some(24 * VAD_FRAME),
        (trimmed.map(|t| t.len() / VAD_FRAME).unwrap_or(0) as u64, 24));
    check("vad-trim-silence-none",
        vad_trim(&alloc::vec![0i16; 40 * VAD_FRAME]).is_none(), (0, 0));

    // 8. USB-capture resample to 16 kHz (Stage 76): 48k and
    // 44.1k lengths, DC preserved.
    let dc48m = alloc::vec![3000i16; 48000];
    let r48 = resample_mono_to_16k(&dc48m, 48000);
    check("resample48-len", r48.len() == 16000, (r48.len() as u64, 16000));
    let dc44 = alloc::vec![3000i16; 44100];
    let r44 = resample_mono_to_16k(&dc44, 44100);
    check(
        "resample44-len-dc",
        r44.len() == 16000 && (rms(&r44) - 3000.0).abs() < 30.0,
        (r44.len() as u64, rms(&r44) as u64),
    );
    check(
        "resample16-identity",
        resample_mono_to_16k(&dc44[..16000], 16000).len() == 16000,
        (16000, 16000),
    );

    // 9. Capture deinterleave (Stage 76): stereo packet bytes
    // channel-average to mono; mono passes through.
    let mut pkt = Vec::new();
    for (l, r) in [(1000i16, 3000i16), (-2000, 2000), (500, 500)] {
        pkt.extend_from_slice(&l.to_le_bytes());
        pkt.extend_from_slice(&r.to_le_bytes());
    }
    check(
        "deinterleave-stereo",
        deinterleave_mono(&pkt, 2) == alloc::vec![2000, 0, 500],
        (3, 3),
    );

    crate::println!("[vadtest] {}/{} passed", passed, total);
    (passed, total)
}
