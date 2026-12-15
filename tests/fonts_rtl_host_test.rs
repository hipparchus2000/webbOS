//! Host test harness for CFF outlines + bidi/Arabic shaping
//! (`kernel/src/common/drivers/vesa/ttf.rs`, `bidi.rs`).
//!
//! Compiles standalone, no cargo / no kernel build needed:
//!   rustc -O --edition 2021 tests/fonts_rtl_host_test.rs -o /tmp/fonts_rtl_host_test
//!   /tmp/fonts_rtl_host_test [font.otf|ttc ...] [out.ppm]
//!
//! With no font arguments it uses the system Noto CJK TTC
//! (CID-keyed CFF — the full-CJK font-pack shape) and the
//! Noto Sans Arabic/Hebrew TTFs when present. Asserts glyph
//! ink for CJK/Arabic/Hebrew codepoints, bidi visual order
//! and Arabic presentation-form shaping, and writes a PPM
//! rendering sample strings in visual order.

extern crate alloc;
extern crate self as spin;
pub use spin_stub::Mutex;
pub use std::println;

// Stubs for kernel-only dependencies of ttf.rs.
mod spin_stub {
    pub struct Mutex<T>(std::sync::Mutex<T>);
    impl<T> Mutex<T> {
        pub const fn new(v: T) -> Self {
            // std Mutex::new is const since 1.63.
            Mutex(std::sync::Mutex::new(v))
        }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
    }
}
mod browser {
    pub mod image {
        // Embedded-face decompression is kernel-side; the host
        // harness feeds raw font files to Face::parse instead.
        pub fn unzlib(_d: &[u8], _cap: usize) -> Result<Vec<u8>, ()> {
            Err(())
        }
    }
}
mod fs {
    pub mod boot_disk {
        pub fn read_file(_p: &str) -> Option<Vec<u8>> {
            None
        }
    }
}

#[path = "../kernel/src/common/drivers/vesa/arabic_forms.rs"]
pub mod arabic_forms;
#[path = "../kernel/src/common/drivers/vesa/bidi.rs"]
pub mod bidi;
pub mod font_data {
        // Only the symbols ttf.rs names; embedded data itself
        // is exercised in-guest (platformtest).
        pub static LATIN_B64: &str = "";
        pub static CJK_B64: &str = "";
        pub static ARABIC_B64: &str = "";
    pub static HEBREW_B64: &str = "";
}
#[path = "../kernel/src/common/drivers/vesa/ttf.rs"]
pub mod ttf;



fn ink(g: &ttf::GlyphBitmap) -> u64 {
    g.alpha.iter().map(|&a| a as u64).sum()
}

fn check_font(path: &str, samples: &[(u32, &str)]) -> Vec<(String, Vec<u8>)> {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let face = ttf::Face::parse(&data).unwrap_or_else(|| panic!("parse {path}"));
    println!(
        "{path}: {} bytes, glyphs={}, cff={}",
        data.len(),
        ttf::glyph_count(&data),
        ttf::is_cff(&data)
    );
    for &(cp, name) in samples {
        assert!(face.has_glyph(cp), "{path}: no glyph U+{cp:04X} {name}");
        let g = face
            .rasterise(cp, 48.0)
            .unwrap_or_else(|| panic!("{path}: rasterise U+{cp:04X}"));
        assert!(
            g.w > 4 && g.h > 4 && ink(&g) > 2000,
            "{path}: U+{cp:04X} {name} ink too small w={} h={} ink={}",
            g.w,
            g.h,
            ink(&g)
        );
        println!(
            "  U+{cp:04X} {name}: {}x{} left={} top={} adv={:.1} ink={}",
            g.w,
            g.h,
            g.left,
            g.top,
            g.advance,
            ink(&g)
        );
    }
    vec![(path.to_string(), data)]
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut fonts: Vec<String> = args[1..]
        .iter()
        .filter(|a| !a.ends_with(".ppm"))
        .cloned()
        .collect();
    let ppm_path = args[1..]
        .iter()
        .find(|a| a.ends_with(".ppm"))
        .cloned()
        .unwrap_or_else(|| "/tmp/fonts-rtl.ppm".to_string());
    if fonts.is_empty() {
        fonts = vec![
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".into(),
            "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf".into(),
            "/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf".into(),
        ];
    }

    // --- font parsing / rasterisation ---
    let mut loaded: Vec<(String, Vec<u8>)> = Vec::new();
    for f in &fonts {
        let samples: &[(u32, &str)] = if f.contains("CJK") {
            &[
                (0x4E2D, "zhong"),
                (0x6587, "wen"),
                (0x65E5, "nichi"),
                (0x672C, "hon"),
                (0x8A9E, "go"),
                (0x3042, "hiragana a"),
                (0x9F98, "rare hanzi (full pack only)"),
            ]
        } else if f.contains("Arabic") {
            &[
                (0x0627, "alef"),
                (0xFEB3, "seen initial (presentation)"),
                (0xFEFC, "lam-alef final"),
                (0xFDF2, "allah"),
            ]
        } else if f.contains("Hebrew") {
            &[(0x05D0, "alef"), (0x05E9, "shin"), (0x05DD, "mem final")]
        } else {
            &[(0x41, "A"), (0x61, "a"), (0x30, "0")]
        };
        loaded.extend(check_font(f, samples));
    }

    // --- Arabic shaping ---
    // سلام = seen initial, lam-alef final ligature, meem isolated
    let shaped = bidi::shape_arabic("سلام");
    assert_eq!(
        shaped.chars().map(|c| c as u32).collect::<Vec<_>>(),
        vec![0xFEB3, 0xFEFC, 0xFEE1],
        "salaam shaping: {shaped:?}"
    );
    // لا = lam-alef isolated ligature; بلا = beh initial + lam-alef final
    assert_eq!(bidi::shape_arabic("لا"), "\u{FEFB}");
    assert_eq!(
        bidi::shape_arabic("بلا").chars().map(|c| c as u32).collect::<Vec<_>>(),
        vec![0xFE91, 0xFEFC]
    );
    // ZWNJ breaks joining: ب‌ا = beh isolated, alef isolated
    assert_eq!(
        bidi::shape_arabic("ب\u{200C}ا")
            .chars()
            .filter(|c| *c != '\u{200C}')
            .map(|c| c as u32)
            .collect::<Vec<_>>(),
        vec![0xFE8F, 0xFE8D]
    );
    println!("arabic shaping OK: سلام -> {shaped:?}");

    // --- bidi visual order ---
    // Pure Hebrew reverses.
    assert_eq!(bidi::visual_order("אבג", None), "גבא");
    // Hebrew + number: number stays LTR at the left of the run.
    assert_eq!(bidi::visual_order("אב 12", None), "12 בא");
    // LTR paragraph with embedded Hebrew.
    assert_eq!(bidi::visual_order("abc אבג def", None), "abc גבא def");
    // RTL paragraph with embedded Latin + number.
    assert_eq!(
        bidi::visual_order("אבג abc 12", Some(true)),
        "abc 12 גבא"
    );
    // Arabic shaped + reversed: مرحبا visual starts with
    // isolated alef form (last logical letter).
    let vis = bidi::visual_order("مرحبا", None);
    assert_eq!(vis.chars().next().unwrap() as u32, 0xFE8E, "{vis:?}");
    // Bracket mirroring at odd level.
    assert_eq!(bidi::visual_order("(אב)", None), "(בא)");
    // Atom order: RTL base, atoms [R, space, L] -> L first.
    assert_eq!(bidi::visual_atom_order(&[1, 3, 0], true), vec![2, 1, 0]);
    assert_eq!(bidi::visual_atom_order(&[0, 3, 1], false), vec![0, 1, 2]);
    println!("bidi visual order OK");

    // --- PPM sample render (visual order strings) ---
    let lines: Vec<String> = vec![
        "中文日本語 あいうえお".into(),
        bidi::visual_order("مرحبا بالعالم 123", None),
        bidi::visual_order("שלום עולם 456", None),
        bidi::visual_order("Settings الإعدادات הגדרות", None),
    ];
    let (w, h) = (900usize, 60 + lines.len() * 64);
    let mut img = vec![255u8; w * h * 3];
    for (li, line) in lines.iter().enumerate() {
        let baseline = 50 + li * 64;
        let mut cx = 20.0f32;
        for ch in line.chars() {
            // First loaded face that covers the glyph.
            let mut drawn = false;
            for (_, data) in &loaded {
                if let Some(face) = ttf::Face::parse(data) {
                    if face.has_glyph(ch as u32) {
                        if let Some(g) = face.rasterise(ch as u32, 44.0) {
                            for row in 0..g.h as i32 {
                                for col in 0..g.w as i32 {
                                    let a = g.alpha[(row * g.w as i32 + col) as usize];
                                    let (px, py) = (
                                        cx as i32 + g.left + col,
                                        baseline as i32 + g.top + row,
                                    );
                                    if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h
                                    {
                                        let i = (py as usize * w + px as usize) * 3;
                                        for k in 0..3 {
                                            img[i + k] = ((img[i + k] as u32
                                                * (255 - a as u32))
                                                / 255) as u8;
                                        }
                                    }
                                }
                            }
                            cx += g.advance;
                            drawn = true;
                            break;
                        }
                    }
                }
            }
            if !drawn {
                cx += 16.0;
            }
        }
    }
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    ppm.extend_from_slice(&img);
    std::fs::write(&ppm_path, ppm).expect("write ppm");
    println!("wrote {ppm_path} ({w}x{h})");
    println!("ALL PASS");
}
