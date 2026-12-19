//! Wake-word spotter (Beta 1.01 accessibility; default phrase
//! "Computer", Jeff 19 Dec 2026).
//!
//! There is no trained keyword model in tree and none is
//! downloaded (offline always). This is a template matcher:
//! the phrase is synthesised with the formant TTS (or enrolled
//! from the user's own voice, `a11y wake enrol`), reduced to
//! log band-energy frames, and incoming capture windows are
//! scored against it with dynamic time warping. A window
//! scoring below [`THRESHOLD`] is a detection.
//!
//! Measured, not asserted: `a11y waketest` scores a synthetic
//! corpus — positives are the template under gain, noise and
//! time-stretch; negatives are other synthesised phrases
//! (including near-misses like "commuter"), tones, noise and
//! silence — and prints every score plus the false-accept and
//! false-reject counts at the shipped threshold. Those are
//! synthetic-corpus numbers. Human-speech false-accept rate
//! is unmeasured until tested on real hardware with a real
//! voice; enrolment exists precisely because a synthesised
//! template is a poor match for many speakers. The threshold
//! is set conservatively (misses over false wakes): a false
//! wake opens the microphone for a command, a miss just
//! needs repeating or F9.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

use super::math::{ln_f32, sin_cos_f32, sqrt_f32};
use crate::platform::accessibility::{self, ListenMode};
use crate::println;

pub const SAMPLE_RATE: u32 = 16_000;
const FRAME: usize = 400; // 25 ms
const HOP: usize = 160; // 10 ms
const BANDS: usize = 16;
/// DTW mean frame distance below this = detection. Tuned on
/// the synthetic corpus printed by `a11y waketest` (see the
/// module docs for what that does and does not prove).
pub const THRESHOLD: f32 = 0.85;

type Features = Vec<[f32; BANDS]>;

static TEMPLATE: Mutex<Option<(String, Features, bool)>> = Mutex::new(None);
static NEXT_POLL_MS: AtomicU64 = AtomicU64::new(0);
static LAST_ERROR_LOG_MS: AtomicU64 = AtomicU64::new(0);

pub fn invalidate_template() {
    *TEMPLATE.lock() = None;
}

/// Log band energies per frame, mean-normalised per frame so
/// overall gain does not dominate the distance. Bands are
/// mel-spaced 100 Hz..7 kHz, measured with Goertzel filters.
pub fn features(samples: &[i16]) -> Features {
    if samples.len() < FRAME {
        return Vec::new();
    }
    // Mel-spaced centre frequencies.
    let mel = |f: f32| 2595.0 * (ln_f32(1.0 + f / 700.0) / ln_f32(10.0));
    let inv_mel = |m: f32| 700.0 * (exp10(m / 2595.0) - 1.0);
    let (lo, hi) = (mel(100.0), mel(7000.0));
    let mut coeff = [0f32; BANDS];
    for (i, c) in coeff.iter_mut().enumerate() {
        let f = inv_mel(lo + (hi - lo) * i as f32 / (BANDS - 1) as f32);
        let w = 2.0 * core::f32::consts::PI * f / SAMPLE_RATE as f32;
        *c = 2.0 * sin_cos_f32(w).1;
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    while start + FRAME <= samples.len() {
        let frame = &samples[start..start + FRAME];
        let mut bands = [0f32; BANDS];
        for (b, &co) in coeff.iter().enumerate() {
            let (mut s1, mut s2) = (0f32, 0f32);
            for (n, &s) in frame.iter().enumerate() {
                // Hann window.
                let (_, cos) = sin_cos_f32(2.0 * core::f32::consts::PI * n as f32 / FRAME as f32);
                let x = s as f32 / 32768.0 * (0.5 - 0.5 * cos);
                let s0 = x + co * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            let power = s1 * s1 + s2 * s2 - co * s1 * s2;
            bands[b] = ln_f32(power.max(1e-12));
        }
        let mean = bands.iter().sum::<f32>() / BANDS as f32;
        for v in bands.iter_mut() {
            // Clamp valley depth: room noise fills spectral
            // valleys first, and unbounded log valleys would
            // let noise dominate the distance.
            *v = (*v - mean).max(-3.0);
        }
        out.push(bands);
        start += HOP;
    }
    // 3-frame temporal smoothing (30 ms): speaking-rate and
    // noise jitter should not dominate DTW.
    let smoothed: Features = (0..out.len())
        .map(|i| {
            let mut frame = [0f32; BANDS];
            let mut n = 0f32;
            for j in i.saturating_sub(1)..=(i + 1).min(out.len() - 1) {
                for b in 0..BANDS {
                    frame[b] += out[j][b];
                }
                n += 1.0;
            }
            for v in frame.iter_mut() {
                *v /= n;
            }
            frame
        })
        .collect();
    trim_silence(samples, smoothed)
}

fn exp10(x: f32) -> f32 {
    // 10^x via the kernel exp.
    super::math::exp_f32(x * ln_f32(10.0))
}

/// Drop leading/trailing frames whose RMS is far below the
/// loudest frame, so window alignment does not dominate DTW.
fn trim_silence(samples: &[i16], feats: Features) -> Features {
    if feats.is_empty() {
        return feats;
    }
    let rms: Vec<f32> = (0..feats.len())
        .map(|i| {
            let start = i * HOP;
            let end = (start + FRAME).min(samples.len());
            crate::drivers::audio::pcm::rms(&samples[start..end])
        })
        .collect();
    let peak = rms.iter().cloned().fold(0f32, f32::max);
    if peak < crate::drivers::audio::pcm::VAD_THRESHOLD {
        return Vec::new(); // silence: no features, never a wake
    }
    let floor = peak * 0.08;
    let first = rms.iter().position(|&r| r >= floor).unwrap_or(0);
    let last = rms.iter().rposition(|&r| r >= floor).unwrap_or(feats.len() - 1);
    feats[first..=last].to_vec()
}

/// DTW mean distance between two feature sequences.
pub fn dtw_distance(a: &Features, b: &Features) -> f32 {
    if a.is_empty() || b.is_empty() {
        return f32::INFINITY;
    }
    // Duration ratio guard: a 3x longer/shorter window is not
    // the phrase however well DTW can warp it.
    let ratio = a.len() as f32 / b.len() as f32;
    if !(0.45..=2.2).contains(&ratio) {
        return f32::INFINITY;
    }
    let dist = |x: &[f32; BANDS], y: &[f32; BANDS]| {
        let mut acc = 0f32;
        for i in 0..BANDS {
            let d = x[i] - y[i];
            acc += d * d;
        }
        sqrt_f32(acc / BANDS as f32)
    };
    let mut prev = alloc::vec![f32::INFINITY; b.len() + 1];
    let mut cur = alloc::vec![f32::INFINITY; b.len() + 1];
    prev[0] = 0.0;
    for i in 1..=a.len() {
        cur[0] = f32::INFINITY;
        for j in 1..=b.len() {
            let cost = dist(&a[i - 1], &b[j - 1]);
            cur[j] = cost + prev[j].min(cur[j - 1]).min(prev[j - 1]);
        }
        core::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()] / (a.len() + b.len()) as f32 * 2.0
}

fn synth_template(phrase: &str) -> Features {
    let (samples, _) = crate::drivers::audio::tts::synthesise(phrase);
    let mono = crate::drivers::audio::pcm::resample_mono_to_16k(
        &samples,
        crate::drivers::audio::tts::SYNTH_RATE,
    );
    features(&mono)
}

/// The active template: enrolled voice if `/WAKE.TPL` exists
/// for this phrase, else the synthesised phrase.
fn template() -> (Features, bool) {
    let phrase = accessibility::wake_phrase();
    let mut guard = TEMPLATE.lock();
    if let Some((p, feats, enrolled)) = guard.as_ref() {
        if *p == phrase {
            return (feats.clone(), *enrolled);
        }
    }
    let (feats, enrolled) = match load_enrolled(&phrase) {
        Some(f) => (f, true),
        None => (synth_template(&phrase), false),
    };
    println!(
        "[wake] template for {:?}: {} frames ({})",
        phrase,
        feats.len(),
        if enrolled { "enrolled voice" } else { "synthesised; enrol with a11y wake enrol for your voice" }
    );
    *guard = Some((phrase, feats.clone(), enrolled));
    (feats, enrolled)
}

/// Score one 16 kHz mono window. Lower is more phrase-like.
pub fn score(samples: &[i16]) -> f32 {
    let (tpl, _) = template();
    dtw_distance(&features(samples), &tpl)
}

pub fn is_wake(samples: &[i16]) -> bool {
    score(samples) < THRESHOLD
}

// ---- enrolment persistence: /WAKE.TPL ----
// Format: "LENAWKE1\n<phrase>\n<frames>\n" then frames*BANDS
// little-endian f32. Bounded and fail-closed on load.

const ENROL_PATH: &str = "/WAKE.TPL";

fn load_enrolled(phrase: &str) -> Option<Features> {
    let data = crate::fs::boot_disk::read_file(ENROL_PATH)?;
    let mut lines = data.splitn(4, |&b| b == b'\n');
    if lines.next()? != b"LENAWKE1" {
        return None;
    }
    if lines.next()? != phrase.as_bytes() {
        return None;
    }
    let frames: usize = core::str::from_utf8(lines.next()?).ok()?.parse().ok()?;
    let body = lines.next()?;
    if frames == 0 || frames > 400 || body.len() < frames * BANDS * 4 {
        return None;
    }
    let mut feats = Vec::with_capacity(frames);
    for i in 0..frames {
        let mut frame = [0f32; BANDS];
        for (b, slot) in frame.iter_mut().enumerate() {
            let off = (i * BANDS + b) * 4;
            *slot = f32::from_le_bytes(body[off..off + 4].try_into().ok()?);
            if !slot.is_finite() {
                return None;
            }
        }
        feats.push(frame);
    }
    Some(feats)
}

pub fn enrol(samples: &[i16]) -> Result<usize, &'static str> {
    let feats = features(samples);
    if feats.len() < 15 {
        return Err("enrolment too short or silent; say the phrase clearly");
    }
    let phrase = accessibility::wake_phrase();
    let mut data = format!("LENAWKE1\n{}\n{}\n", phrase, feats.len()).into_bytes();
    for frame in &feats {
        for v in frame {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    if !crate::fs::boot_disk::write_file(ENROL_PATH, &data) {
        return Err("could not write /WAKE.TPL");
    }
    invalidate_template();
    println!("[wake] enrolled {:?} from your voice: {} frames saved to {}", phrase, feats.len(), ENROL_PATH);
    Ok(feats.len())
}

// ============================ voice command ============================

/// Deterministic command grammar first (open / read / stop /
/// mute), LLM only for questions — same rule as the rest of
/// LenaOS: the model suggests, the controller decides.
pub fn handle_transcript(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let t = lower.trim().trim_end_matches(['.', '!', '?']);
    let open = |name: &str, label: &str| {
        let ok = crate::desktop::ui::open_named(name);
        accessibility::announce("Voice", &format!("Opening {}", label));
        ok
    };
    match t {
        "open browser" | "browser" => return open("browser", "Browser"),
        "open files" | "files" => return open("files", "Files"),
        "open settings" | "settings" => return open("settings", "Settings"),
        "open notepad" | "notepad" => return open("notepad", "Notepad"),
        "open terminal" | "terminal" => return open("terminal", "Terminal"),
        "open tasks" | "task manager" => return open("taskmanager", "Task Manager"),
        "open paint" | "paint" => return open("paint", "Paint"),
        "stop listening" | "listen off" => {
            let _ = accessibility::set_listen_mode(ListenMode::Off);
            return true;
        }
        "mute" | "mute microphone" => {
            crate::platform::bundle1::set_mic_muted(true);
            accessibility::announce("Voice", "Microphone muted");
            return true;
        }
        "read window" | "read this window" | "read" => {
            crate::desktop::ui::read_current_window();
            return true;
        }
        _ => {}
    }
    if let Some(app) = t.strip_prefix("open ") {
        if open(app.trim(), app.trim()) {
            return true;
        }
    }
    false
}

/// One explicit utterance: capture, transcribe if Whisper is
/// present, run the command grammar, else ask the LLM if it
/// is present, else announce the transcript plainly.
pub fn capture_and_act(source: &str) {
    accessibility::note_voice_use();
    println!("[wake] {}: capturing one utterance (desktop pauses during capture)", source);
    let samples = match crate::drivers::audio::capture_utterance_ms(5000) {
        Ok(s) => s,
        Err(e) => {
            accessibility::announce("Listen", &format!("Capture failed: {}", e));
            return;
        }
    };
    act_on_samples(&samples, source);
}

pub fn act_on_samples(samples: &[i16], source: &str) {
    accessibility::note_voice_use();
    if !crate::fs::boot_disk::is_file(accessibility::WHISPER_MODEL) {
        accessibility::announce(
            "Listen",
            &format!(
                "Heard {} ms of audio but no {} speech model is on disk, so it cannot be transcribed",
                samples.len() * 1000 / SAMPLE_RATE as usize,
                accessibility::WHISPER_MODEL
            ),
        );
        println!("[wake] {}: no whisper model; utterance not transcribed", source);
        return;
    }
    let Some(text) = crate::ai::whisper::transcribe_samples(accessibility::WHISPER_MODEL, samples) else {
        accessibility::announce("Listen", "Transcription failed");
        return;
    };
    if text.trim().is_empty() {
        accessibility::announce("Listen", "Nothing heard");
        return;
    }
    println!("[wake] {} transcript: {:?}", source, text);
    if handle_transcript(&text) {
        return;
    }
    if crate::fs::boot_disk::is_file(accessibility::LLM_MODEL)
        && crate::fs::boot_disk::is_file(accessibility::LLM_TABLE)
    {
        match crate::ai::ask::ask_once(accessibility::LLM_MODEL, accessibility::LLM_TABLE, &text) {
            Ok(answer) => accessibility::announce("Answer", &answer),
            Err(e) => accessibility::announce("Listen", &format!("Heard {:?}; ask failed: {}", text, e)),
        }
    } else {
        accessibility::announce("Heard", &text);
    }
}

// ============================ desktop poll ============================

/// Called from the desktop event loop. In wake mode this
/// captures back-to-back windows (blocking — the honest cost
/// on a single-threaded desktop, and why the mode is opt-in
/// with a persistent indicator). Capture errors back off for
/// 30 s and log at most once a minute, so QEMU with no mic
/// does not spin or spam.
pub fn poll_desktop() {
    if accessibility::listen_mode() != ListenMode::WakeWord {
        return;
    }
    if crate::platform::bundle1::mic_muted() {
        return;
    }
    let now = crate::drivers::timer::elapsed_ms();
    if now < NEXT_POLL_MS.load(Ordering::Relaxed) {
        return;
    }
    match crate::drivers::audio::capture_background_ms(1600) {
        Ok(samples) => {
            NEXT_POLL_MS.store(crate::drivers::timer::elapsed_ms() + 100, Ordering::Relaxed);
            let s = score(&samples);
            let detected = s < THRESHOLD;
            accessibility::note_wake_window(detected, false);
            println!("[wake] window score {:.3} (threshold {:.2}){}", s, THRESHOLD, if detected { " DETECTED" } else { "" });
            if detected {
                accessibility::announce("Wake", &format!("{} — listening", accessibility::wake_phrase()));
                capture_and_act("wake word");
            }
        }
        Err(e) => {
            accessibility::note_wake_window(false, true);
            NEXT_POLL_MS.store(now + 30_000, Ordering::Relaxed);
            if now.saturating_sub(LAST_ERROR_LOG_MS.load(Ordering::Relaxed)) > 60_000 {
                LAST_ERROR_LOG_MS.store(now, Ordering::Relaxed);
                println!("[wake] capture unavailable ({}); retrying in 30 s, indicator stays honest", e);
            }
        }
    }
}

// ============================ measured selftest ============================

fn synth_16k(text: &str) -> Vec<i16> {
    let (samples, _) = crate::drivers::audio::tts::synthesise(text);
    crate::drivers::audio::pcm::resample_mono_to_16k(
        &samples,
        crate::drivers::audio::tts::SYNTH_RATE,
    )
}

fn gain(samples: &[i16], factor: f32) -> Vec<i16> {
    samples
        .iter()
        .map(|&s| (s as f32 * factor).clamp(-32768.0, 32767.0) as i16)
        .collect()
}

fn add_noise(samples: &[i16], amplitude: i32, seed: &mut u64) -> Vec<i16> {
    samples
        .iter()
        .map(|&s| {
            *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let n = ((*seed >> 33) as i32 % (2 * amplitude + 1)) - amplitude;
            (s as i32 + n).clamp(-32768, 32767) as i16
        })
        .collect()
}

fn time_stretch(samples: &[i16], factor: f32) -> Vec<i16> {
    // Tempo change with formants preserved (a slower speaker
    // does not drop in pitch): repeat/drop 10 ms chunks.
    // factor < 1 = slower (longer), > 1 = faster.
    let chunk = 160usize;
    let mut out = Vec::new();
    let mut pos = 0f32;
    while (pos as usize) * chunk < samples.len() {
        let start = pos as usize * chunk;
        let end = (start + chunk).min(samples.len());
        out.extend_from_slice(&samples[start..end]);
        pos += factor;
    }
    out
}

/// Score the synthetic corpus and print false-accept /
/// false-reject counts at the shipped threshold. This is the
/// measurement the plan requires before wake mode may exist;
/// its limits are printed with the numbers.
pub fn selftest() {
    let phrase = accessibility::wake_phrase();
    let base = synth_16k(&phrase);
    let mut seed = 0x1234_5678_9abc_def0u64;
    let positives: Vec<(String, Vec<i16>)> = alloc::vec![
        (format!("{} exact", phrase), base.clone()),
        (format!("{} quiet", phrase), gain(&base, 0.35)),
        (format!("{} loud", phrase), gain(&base, 2.2)),
        (format!("{} noisy", phrase), add_noise(&base, 900, &mut seed)),
        (format!("{} slow", phrase), time_stretch(&base, 0.85)),
        (format!("{} fast", phrase), time_stretch(&base, 1.18)),
        (
            format!("{} padded", phrase),
            [alloc::vec![0i16; 4000], base.clone(), alloc::vec![0i16; 4000]].concat(),
        ),
    ];
    let mut negatives: Vec<(String, Vec<i16>)> = [
        "hello there",
        "open the browser",
        "what is the weather",
        "commuter",
        "calculator",
        "good morning",
        "thank you very much",
        "computerised",
        "the computer is on",
        "please read the window",
    ]
    .iter()
    .map(|t| (String::from(*t), synth_16k(t)))
    .collect();
    // Tones, noise, silence, reversed phrase.
    let tone: Vec<i16> = (0..16000)
        .map(|i| (sin_cos_f32(2.0 * core::f32::consts::PI * 440.0 * i as f32 / 16000.0).0 * 12000.0) as i16)
        .collect();
    negatives.push((String::from("440Hz tone"), tone));
    negatives.push((String::from("white noise"), add_noise(&alloc::vec![0i16; 16000], 6000, &mut seed)));
    negatives.push((String::from("silence"), alloc::vec![0i16; 16000]));
    let mut reversed = base.clone();
    reversed.reverse();
    negatives.push((String::from("reversed phrase"), reversed));

    let (mut false_rejects, mut false_accepts) = (0u32, 0u32);
    for (name, samples) in &positives {
        let s = score(samples);
        let ok = s < THRESHOLD;
        if !ok {
            false_rejects += 1;
        }
        println!("[waketest] positive {:?} score {:.3} {}", name, s, if ok { "accept" } else { "REJECT" });
    }
    for (name, samples) in &negatives {
        let s = score(samples);
        let ok = s >= THRESHOLD;
        if !ok {
            false_accepts += 1;
        }
        println!("[waketest] negative {:?} score {:.3} {}", name, s, if ok { "reject" } else { "FALSE ACCEPT" });
    }
    println!(
        "[waketest] threshold {:.2}: false accepts {}/{} negatives, false rejects {}/{} positives (synthetic corpus: synthesised template + gain/noise/stretch positives, other phrases/tones/noise/silence negatives; human-speech rates unmeasured — enrol and test on real hardware)",
        THRESHOLD,
        false_accepts,
        negatives.len(),
        false_rejects,
        positives.len()
    );
}
