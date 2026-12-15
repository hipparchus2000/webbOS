//! Face + PIN unlock — BOTH required, with a liveness challenge.
//!
//! Policy (the point of the feature): unlock succeeds only when
//!   1. the PIN is correct — it decrypts the stored face template
//!      (PBKDF2-HMAC-SHA256 -> XChaCha20-Poly1305), so a wrong PIN
//!      cannot even reach the face comparison; AND
//!   2. a live face sequence matches the template; AND
//!   3. the sequence passes liveness: the prompted head movement
//!      (left/right/centre, chosen per attempt) actually happens
//!      across frames, with inter-frame change inside a plausible
//!      band (a static photo has ~zero change and fails).
//!
//! PHOTO-SPOOF CAVEAT, stated plainly: this is a convenience
//! unlock, not a security boundary. There is no depth/IR camera,
//! no certified liveness (ISO 30107 PAD), and the matcher is a
//! normalised-template comparison on a centred crop, not a
//! trained face-recognition model. A printed photo held still
//! fails the movement challenge, but a video replay or a photo
//! moved as prompted can pass the face leg — which is exactly why
//! the PIN is also required and is the real secret. Never rely on
//! the face leg alone; the code has no path that does.
//!
//! Camera: LenaOS has no UVC/CSI camera driver yet, so frames are
//! supplied as image files (enrol/verify commands take frame
//! paths). The decision core (`decide`) is driver-independent and
//! is what a future camera path will feed.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{hex_decode, hex_encode};
use crate::platform::vault::{pbkdf2_sha256, xchacha_decrypt, xchacha_encrypt};
use crate::println;

pub const CONFIG: &str = "/FACEPIN.TXT";
const TEMPLATE_DIM: usize = 32; // 32x32 normalised grayscale
const MATCH_THRESHOLD: f32 = 0.72;
const PBKDF2_ITERS: u32 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Challenge {
    MoveLeft,
    MoveRight,
    Centre,
}

impl Challenge {
    pub fn prompt(self) -> &'static str {
        match self {
            Challenge::MoveLeft => "move your head left",
            Challenge::MoveRight => "move your head right",
            Challenge::Centre => "look at the camera, then nod",
        }
    }
}

#[derive(Clone, Debug)]
pub struct FrameFeatures {
    /// Normalised 32x32 grayscale template (mean 0, unit norm).
    pub template: Vec<f32>,
    /// Brightness centroid x in 0..1 (head-position proxy).
    pub centroid_x: f32,
    pub centroid_y: f32,
    pub mean_luma: f32,
}

/// Extract features from decoded pixels (0xAARRGGBB). The face is
/// assumed roughly centred (guide-oval framing); the centre square
/// is cropped. No face detector is claimed.
pub fn features_from_pixels(pixels: &[u32], w: u32, h: u32) -> Option<FrameFeatures> {
    if w < 16 || h < 16 || pixels.len() < (w * h) as usize {
        return None;
    }
    let side = w.min(h);
    let ox = (w - side) / 2;
    let oy = (h - side) / 2;
    let luma = |x: u32, y: u32| -> f32 {
        let p = pixels[((oy + y) * w + (ox + x)) as usize];
        let r = ((p >> 16) & 0xFF) as f32;
        let g = ((p >> 8) & 0xFF) as f32;
        let b = (p & 0xFF) as f32;
        0.299 * r + 0.587 * g + 0.114 * b
    };
    // Centroid of "face-ish" brightness above the frame mean.
    let mut sum = 0f32;
    for y in (0..side).step_by(4) {
        for x in (0..side).step_by(4) {
            sum += luma(x, y);
        }
    }
    let samples = ((side / 4) * (side / 4)).max(1) as f32;
    let mean = sum / samples;
    let (mut cx, mut cy, mut cw) = (0f32, 0f32, 0f32);
    for y in (0..side).step_by(4) {
        for x in (0..side).step_by(4) {
            let weight = (luma(x, y) - mean).max(0.0);
            cx += weight * (x as f32 / side as f32);
            cy += weight * (y as f32 / side as f32);
            cw += weight;
        }
    }
    let (centroid_x, centroid_y) = if cw > 0.0 {
        (cx / cw, cy / cw)
    } else {
        (0.5, 0.5)
    };
    // Downsample to 32x32, mean-subtract, unit-normalise.
    let mut template = alloc::vec![0f32; TEMPLATE_DIM * TEMPLATE_DIM];
    for ty in 0..TEMPLATE_DIM {
        for tx in 0..TEMPLATE_DIM {
            let sx = (tx as u32 * side) / TEMPLATE_DIM as u32;
            let sy = (ty as u32 * side) / TEMPLATE_DIM as u32;
            template[ty * TEMPLATE_DIM + tx] = luma(sx, sy);
        }
    }
    let tmean = template.iter().sum::<f32>() / template.len() as f32;
    let mut norm = 0f32;
    for v in template.iter_mut() {
        *v -= tmean;
        norm += *v * *v;
    }
    let norm = sqrt_f32(norm);
    if norm < 1.0 {
        return None; // blank/flat frame: no face information
    }
    for v in template.iter_mut() {
        *v /= norm;
    }
    Some(FrameFeatures { template, centroid_x, centroid_y, mean_luma: mean })
}

fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut y = x;
    for _ in 0..24 {
        y = 0.5 * (y + x / y);
    }
    y
}

pub fn similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

/// Liveness over a frame sequence for the issued challenge.
/// Returns (passed, explanation). A static photo fails every
/// challenge: centroid travel ~0 and inter-frame change ~0.
pub fn liveness(frames: &[FrameFeatures], challenge: Challenge) -> (bool, String) {
    if frames.len() < 3 {
        return (false, String::from("need at least 3 frames"));
    }
    let first = &frames[0];
    let last = &frames[frames.len() - 1];
    // Mean absolute template change between consecutive frames.
    let mut change = 0f32;
    for pair in frames.windows(2) {
        let d: f32 = pair[0]
            .template
            .iter()
            .zip(pair[1].template.iter())
            .map(|(a, b)| (a - b).abs())
            .sum::<f32>()
            / pair[0].template.len() as f32;
        change += d;
    }
    change /= (frames.len() - 1) as f32;
    if change < 0.000_8 {
        return (false, format!("static image (frame change {:.5}); photo suspected", change));
    }
    if change > 0.08 {
        return (false, format!("frame change {:.4} too large (scene cut?)", change));
    }
    let dx = last.centroid_x - first.centroid_x;
    let dy = last.centroid_y - first.centroid_y;
    let (ok, what) = match challenge {
        Challenge::MoveLeft => (dx < -0.04, format!("centroid dx {:.3} (want < -0.04)", dx)),
        Challenge::MoveRight => (dx > 0.04, format!("centroid dx {:.3} (want > 0.04)", dx)),
        Challenge::Centre => {
            let travel = frames
                .iter()
                .map(|f| (f.centroid_y - first.centroid_y).abs())
                .fold(0f32, f32::max);
            (travel > 0.03, format!("nod travel {:.3} (want > 0.03), dy {:.3}", travel, dy))
        }
    };
    (ok, what)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Unlock,
    Deny(String),
}

/// The both-required decision core. `pin_ok` is whether the PIN
/// decrypted the template; `enrolled` is that template. There is
/// deliberately no parameter combination that unlocks on face
/// alone or PIN alone when face+PIN is enrolled.
pub fn decide(
    pin_ok: bool,
    enrolled: Option<&[f32]>,
    frames: &[FrameFeatures],
    challenge: Challenge,
) -> Decision {
    if !pin_ok {
        return Decision::Deny(String::from("PIN incorrect"));
    }
    let Some(template) = enrolled else {
        return Decision::Deny(String::from("no face enrolled"));
    };
    if frames.is_empty() {
        return Decision::Deny(String::from("no face frames"));
    }
    let (live, why) = liveness(frames, challenge);
    if !live {
        return Decision::Deny(format!("liveness failed: {}", why));
    }
    // Match against the best frame (head turned at the ends).
    let best = frames
        .iter()
        .map(|f| similarity(template, &f.template))
        .fold(0f32, f32::max);
    if best < MATCH_THRESHOLD {
        return Decision::Deny(format!("face match {:.3} below {:.2}", best, MATCH_THRESHOLD));
    }
    Decision::Unlock
}

// ---- enrolment storage: template encrypted under the PIN ----

fn template_to_bytes(t: &[f32]) -> Vec<u8> {
    // Quantise to i16 fixed point (values are unit-norm, |v| <= 1).
    let mut out = Vec::with_capacity(t.len() * 2);
    for v in t {
        let q = (v * 30000.0).clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
    out
}

fn template_from_bytes(b: &[u8]) -> Option<Vec<f32>> {
    if b.len() != TEMPLATE_DIM * TEMPLATE_DIM * 2 {
        return None;
    }
    let mut out: Vec<f32> = b
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 30000.0)
        .collect();
    let norm = sqrt_f32(out.iter().map(|v| v * v).sum());
    if norm < 0.1 {
        return None;
    }
    for v in out.iter_mut() {
        *v /= norm;
    }
    Some(out)
}

pub struct Enrolment {
    pub user: String,
    salt: [u8; 16],
    nonce: [u8; 24],
    tag: [u8; 16],
    ciphertext: Vec<u8>,
}

pub fn enrol(user: &str, pin: &str, frames: &[FrameFeatures]) -> Result<(), String> {
    if pin.len() < 4 || pin.len() > 12 || !pin.bytes().all(|b| b.is_ascii_digit()) {
        return Err(String::from("PIN must be 4-12 digits"));
    }
    if frames.is_empty() {
        return Err(String::from("no enrolment frames"));
    }
    // Average the enrolment templates, renormalise.
    let mut avg = alloc::vec![0f32; TEMPLATE_DIM * TEMPLATE_DIM];
    for f in frames {
        for (a, v) in avg.iter_mut().zip(f.template.iter()) {
            *a += v;
        }
    }
    let norm = sqrt_f32(avg.iter().map(|v| v * v).sum());
    if norm < 0.1 {
        return Err(String::from("enrolment frames too dissimilar/blank"));
    }
    for v in avg.iter_mut() {
        *v /= norm;
    }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    crate::crypto::rng::fill_bytes(&mut salt);
    crate::crypto::rng::fill_bytes(&mut nonce);
    let key = pbkdf2_sha256(pin.as_bytes(), &salt, PBKDF2_ITERS);
    let mut ct = template_to_bytes(&avg);
    let tag = xchacha_encrypt(&key, &nonce, user.as_bytes(), &mut ct);
    let text = format!(
        "user={}\nsalt={}\nnonce={}\ntag={}\ntemplate={}\n",
        user,
        hex_encode(&salt),
        hex_encode(&nonce),
        hex_encode(&tag),
        hex_encode(&ct)
    );
    if crate::fs::boot_disk::write_file(CONFIG, text.as_bytes()) {
        println!("[facepin] enrolled {} (face+PIN both required; photo-spoof caveat in docs/BUNDLE2.md)", user);
        Ok(())
    } else {
        Err(format!("could not write {}", CONFIG))
    }
}

pub fn load_enrolment() -> Option<Enrolment> {
    let kv = super::read_kv(CONFIG);
    let user = String::from(super::kv_get(&kv, "user")?);
    let salt_v = hex_decode(super::kv_get(&kv, "salt")?)?;
    let nonce_v = hex_decode(super::kv_get(&kv, "nonce")?)?;
    let tag_v = hex_decode(super::kv_get(&kv, "tag")?)?;
    let ct = hex_decode(super::kv_get(&kv, "template")?)?;
    if salt_v.len() != 16 || nonce_v.len() != 24 || tag_v.len() != 16 {
        return None;
    }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    let mut tag = [0u8; 16];
    salt.copy_from_slice(&salt_v);
    nonce.copy_from_slice(&nonce_v);
    tag.copy_from_slice(&tag_v);
    Some(Enrolment { user, salt, nonce, tag, ciphertext: ct })
}

/// Try the PIN: Some(template) iff the PIN decrypts it.
pub fn unlock_template(enr: &Enrolment, pin: &str) -> Option<Vec<f32>> {
    let key = pbkdf2_sha256(pin.as_bytes(), &enr.salt, PBKDF2_ITERS);
    let mut data = enr.ciphertext.clone();
    if !xchacha_decrypt(&key, &enr.nonce, enr.user.as_bytes(), &mut data, &enr.tag) {
        return None;
    }
    template_from_bytes(&data)
}

pub fn enrolled_user() -> Option<String> {
    load_enrolment().map(|e| e.user)
}

fn load_frames(paths: &[&str]) -> Result<Vec<FrameFeatures>, String> {
    let mut out = Vec::new();
    for p in paths {
        let data = crate::fs::boot_disk::read_file(p).ok_or_else(|| format!("cannot read {}", p))?;
        let img = crate::browser::image::decode(&data).map_err(|e| format!("{}: {}", p, e))?;
        let f = features_from_pixels(&img.pixels, img.width, img.height)
            .ok_or_else(|| format!("{}: blank/too small frame", p))?;
        out.push(f);
    }
    Ok(out)
}

pub fn handle_command(rest: &str) {
    let args: Vec<&str> = rest.split_whitespace().collect();
    match args.first().copied() {
        None | Some("status") => match enrolled_user() {
            Some(u) => println!(
                "[facepin] enrolled for {} — face AND PIN both required, liveness challenge on. Photo-spoof caveat: docs/BUNDLE2.md",
                u
            ),
            None => println!("[facepin] not enrolled (facepin enrol <user> <pin> <frame1> <frame2> ...)"),
        },
        Some("enrol") => {
            if args.len() < 5 {
                println!("Usage: facepin enrol <user> <pin> <frame1> <frame2> [frame3...]");
                return;
            }
            match load_frames(&args[3..]).and_then(|f| enrol(args[1], args[2], &f)) {
                Ok(()) => {}
                Err(e) => println!("[facepin] enrol FAILED: {}", e),
            }
        }
        Some("verify") => {
            // facepin verify <pin> <left|right|centre> <frame1> <frame2> <frame3>...
            if args.len() < 6 {
                println!("Usage: facepin verify <pin> <left|right|centre> <frame1> <frame2> <frame3>...");
                println!("[facepin] challenge prompt would be shown by the login screen; named here for file-frame testing");
                return;
            }
            let challenge = match args[2] {
                "left" => Challenge::MoveLeft,
                "right" => Challenge::MoveRight,
                _ => Challenge::Centre,
            };
            let Some(enr) = load_enrolment() else {
                println!("[facepin] DENY: not enrolled");
                return;
            };
            let frames = match load_frames(&args[3..]) {
                Ok(f) => f,
                Err(e) => {
                    println!("[facepin] DENY: {}", e);
                    return;
                }
            };
            let template = unlock_template(&enr, args[1]);
            match decide(template.is_some(), template.as_deref(), &frames, challenge) {
                Decision::Unlock => println!("[facepin] UNLOCK (PIN ok + live face match)"),
                Decision::Deny(why) => println!("[facepin] DENY: {}", why),
            }
        }
        Some("challenge") => {
            let mut b = [0u8; 1];
            crate::crypto::rng::fill_bytes(&mut b);
            let c = match b[0] % 3 {
                0 => Challenge::MoveLeft,
                1 => Challenge::MoveRight,
                _ => Challenge::Centre,
            };
            println!("[facepin] challenge: {}", c.prompt());
        }
        Some("remove") => {
            if crate::fs::boot_disk::delete_file(CONFIG) {
                println!("[facepin] enrolment removed");
            } else {
                println!("[facepin] nothing to remove");
            }
        }
        _ => println!("Usage: facepin [status|enrol <user> <pin> <frames...>|verify <pin> <left|right|centre> <frames...>|challenge|remove]"),
    }
}
