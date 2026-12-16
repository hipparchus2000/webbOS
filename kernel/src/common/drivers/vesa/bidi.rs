//! Bidirectional text + Arabic shaping basics (15 Dec 2026,
//! RTL stage). In-tree, no external crates.
//!
//! What this is: a bounded UAX #9 implementation for one line
//! at a time — strong/weak/neutral resolution (W1–W7, N1/N2),
//! implicit levels (I1/I2), visual reordering (L2), bracket
//! mirroring at odd levels, explicit embeddings/overrides
//! (LRE/RLE/LRO/RLO/PDF) and isolates (LRI/RLI/FSI/PDI,
//! treated as embeddings: content does not leak level past
//! PDI, but neutral resolution across an isolate boundary is
//! approximated). Arabic letters are shaped to Presentation
//! Forms-B codepoints (isolated/final/initial/medial) with
//! lam-alef ligatures, because the embedded Noto Sans Arabic
//! subset carries those glyphs; that is real joining for the
//! core Arabic block, not OpenType GSUB shaping.
//!
//! Honest limits: no GSUB/GPOS (no contextual alternates,
//! mark positioning is the font's zero-advance marks only),
//! Arabic letters outside U+0621–U+064A (Persian/Urdu extras,
//! Arabic Supplement/Extended) keep their base glyph — they
//! still join-count for neighbours but may render unjoined;
//! Hebrew needs no shaping (final forms are distinct
//! codepoints) and niqqud marks rely on font advances.
//! Line breaking is the caller's job: reorder per line.

use alloc::string::String;
use alloc::vec::Vec;

use super::arabic_forms::ARABIC_FORMS;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    L,
    R,
    Al,
    En,
    An,
    Et,
    Es,
    Cs,
    On,
    Ws,
    Nsm,
}

fn class_of(cp: u32) -> Class {
    match cp {
        0x200E => Class::L,  // LRM
        0x200F => Class::R,  // RLM
        0x061C => Class::Al, // ALM
        0x0030..=0x0039 | 0xFF10..=0xFF19 => Class::En,
        0x0660..=0x0669 | 0x06F0..=0x06F9 => Class::An,
        0x0023..=0x0025 | 0x00A2..=0x00A5 | 0x20A0..=0x20BF => Class::Et,
        0x002B | 0x2212 => Class::Es,
        0x002C | 0x002E | 0x002F | 0x003A | 0x00B7 | 0x060C | 0x066B | 0x066C => Class::Cs,
        0x0020 | 0x0009 | 0x00A0 | 0x1680 | 0x2000..=0x200A | 0x202F | 0x205F | 0x3000 => {
            Class::Ws
        }
        // Combining marks (NSM): Hebrew points, Arabic vowel
        // marks, generic combining blocks.
        0x0300..=0x036F
        | 0x0591..=0x05BD
        | 0x05BF
        | 0x05C1..=0x05C2
        | 0x05C4..=0x05C7
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x0711
        | 0x0730..=0x074A
        | 0x07A6..=0x07B0
        | 0x0816..=0x082B
        | 0x0859..=0x085B
        | 0x08E3..=0x0902
        | 0x20D0..=0x20F0
        | 0xFE20..=0xFE2F => Class::Nsm,
        // Hebrew + Hebrew presentation forms: strong R.
        0x05D0..=0x05EA | 0x05F0..=0x05F2 | 0xFB1D..=0xFB4F => Class::R,
        // Arabic blocks + presentation forms: strong AL.
        // (Digits/marks/punct above already claimed theirs.)
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF => Class::Al,
        // Syriac / Thaana / NKo / Samaritan / Mandaic: R.
        0x0700..=0x074F | 0x0780..=0x07BF | 0x07C0..=0x07FF | 0x0800..=0x083F
        | 0x0840..=0x085F => Class::R,
        // Letters of LTR scripts (common ranges; anything else
        // alphabetic-ish falls through to ON, which resolves to
        // the paragraph direction — acceptable for symbols).
        0x0041..=0x005A
        | 0x0061..=0x007A
        | 0x00C0..=0x024F
        | 0x0370..=0x03FF
        | 0x0400..=0x052F
        | 0x0531..=0x058F
        | 0x10A0..=0x10FF
        | 0x1E00..=0x1EFF
        | 0x3040..=0x30FF
        | 0x3400..=0x9FFF
        | 0xA000..=0xAFFF
        | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF
        | 0xFF21..=0xFF3A
        | 0xFF41..=0xFF5A
        | 0xFF66..=0xFF9D => Class::L,
        _ => Class::On,
    }
}

/// First strong direction in `text`: Some(true) = RTL.
pub fn first_strong_rtl(text: &str) -> Option<bool> {
    for ch in text.chars() {
        match class_of(ch as u32) {
            Class::L => return Some(false),
            Class::R | Class::Al => return Some(true),
            _ => {}
        }
    }
    None
}

/// True if the text contains any strong RTL character.
pub fn has_rtl(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(class_of(c as u32), Class::R | Class::Al))
}

// ---------------- Arabic shaping ----------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Join {
    /// Dual-joining (joins both sides).
    D,
    /// Right-joining (joins to previous only).
    R,
    /// Join-causing (tatweel, ZWJ).
    C,
    /// Transparent (vowel marks).
    T,
    /// Non-joining.
    U,
}

fn joining(cp: u32) -> Join {
    match cp {
        0x0640 | 0x200D => Join::C, // tatweel, ZWJ
        0x200C => Join::U,          // ZWNJ breaks joining
        0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED => Join::T,
        // Dual-joining core + common extras (Persian/Urdu).
        0x0626 | 0x0628 | 0x062A..=0x062E | 0x0633..=0x063A | 0x0641..=0x0647 | 0x064A
        | 0x066E..=0x066F | 0x0678..=0x0687 | 0x069A..=0x06BF | 0x06CC | 0x06CE | 0x06D0
        | 0x06FA..=0x06FC | 0x06FF | 0x0750..=0x076D | 0x08A0..=0x08B4 => Join::D,
        // Right-joining.
        0x0622..=0x0625 | 0x0627 | 0x0629 | 0x062F..=0x0632 | 0x0648..=0x0649
        | 0x0671..=0x0677 | 0x0688..=0x0699 | 0x06C0 | 0x06C3..=0x06CB | 0x06CD
        | 0x06CF | 0x06D2..=0x06D5 | 0x06EE..=0x06EF => Join::R,
        _ => Join::U,
    }
}

fn form_for(cp: u32, join_prev: bool, join_next: bool) -> u32 {
    for &(base, iso, fin, ini, med) in ARABIC_FORMS {
        if base == cp {
            let picked = match (join_prev, join_next) {
                (true, true) => med,
                (true, false) => fin,
                (false, true) => ini,
                (false, false) => iso,
            };
            // Fall back along the chain if a form is missing
            // (e.g. right-joining letters have no initial).
            for cand in [picked, fin, iso] {
                if cand != 0 {
                    return cand;
                }
            }
            return cp;
        }
    }
    cp
}

/// Shape Arabic letters in logical order to presentation
/// forms (lam-alef ligatures merged). Non-Arabic text passes
/// through unchanged. The result is still logical order —
/// reorder with `visual_order` for display.
pub fn shape_arabic(text: &str) -> String {
    if !text.chars().any(|c| (0x0600..=0x06FF).contains(&(c as u32))) {
        return String::from(text);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        let cp = chars[i] as u32;
        // Neighbour joining, skipping transparent marks.
        let prev_join = {
            let mut j = i;
            let mut joins = false;
            while j > 0 {
                j -= 1;
                match joining(chars[j] as u32) {
                    Join::T => continue,
                    Join::D | Join::C => joins = true,
                    _ => {}
                }
                break;
            }
            joins
        };
        let next_join = {
            let mut j = i + 1;
            let mut joins = false;
            while j < chars.len() {
                match joining(chars[j] as u32) {
                    Join::T => {
                        j += 1;
                        continue;
                    }
                    Join::D | Join::R | Join::C => joins = true,
                    _ => {}
                }
                break;
            }
            joins
        };
        let join_prev = prev_join && matches!(joining(cp), Join::D | Join::R | Join::C);
        let join_next = next_join && matches!(joining(cp), Join::D | Join::C);
        // Lam-alef ligature: U+0644 + alef variant.
        if cp == 0x0644 && i + 1 < chars.len() {
            let lig = match chars[i + 1] as u32 {
                0x0622 => Some(0xFEF5),
                0x0623 => Some(0xFEF7),
                0x0625 => Some(0xFEF9),
                0x0627 => Some(0xFEFB),
                _ => None,
            };
            if let Some(iso) = lig {
                let form = if join_prev { iso + 1 } else { iso };
                out.push(char::from_u32(form).unwrap());
                i += 2;
                continue;
            }
        }
        let shaped = form_for(cp, join_prev, join_next);
        out.push(char::from_u32(shaped).unwrap_or(chars[i]));
        i += 1;
    }
    out
}

// ---------------- UAX #9 core ----------------

struct Item {
    ch: char,
    class: Class,
    level: u8,
    /// Bidi control / mark: affects resolution, never drawn.
    hidden: bool,
}

fn is_control(cp: u32) -> bool {
    matches!(
        cp,
        0x202A..=0x202E | 0x2066..=0x2069 | 0x200E | 0x200F | 0x061C
    )
}

/// Resolve levels for one line. `base_rtl` is the paragraph
/// embedding direction.
fn resolve(items: &mut [Item], base_rtl: bool) {
    let base_level: u8 = if base_rtl { 1 } else { 0 };
    // X1–X8: explicit embeddings/overrides/isolates.
    // Stack entries: (level, override class, is_isolate).
    let mut stack: Vec<(u8, Option<Class>, bool)> = alloc::vec![(base_level, None, false)];
    for it in items.iter_mut() {
        let cp = it.ch as u32;
        let (cur_level, cur_override, _) = *stack.last().unwrap();
        match cp {
            0x202A | 0x202D => {
                // LRE / LRO: least even level above current.
                let nl = (cur_level + 2) & !1;
                if nl <= 125 && stack.len() < 64 {
                    stack.push((nl, (cp == 0x202D).then_some(Class::L), false));
                }
                it.level = cur_level;
                it.hidden = true;
            }
            0x202B | 0x202E => {
                let nl = (cur_level + 1) | 1;
                if nl <= 125 && stack.len() < 64 {
                    stack.push((nl, (cp == 0x202E).then_some(Class::R), false));
                }
                it.level = cur_level;
                it.hidden = true;
            }
            0x2066 | 0x2067 | 0x2068 => {
                // LRI / RLI / FSI (FSI: first strong ahead,
                // approximated by paragraph direction here —
                // the caller split lines; scan is in visual_order).
                let rtl = cp == 0x2067 || (cp == 0x2068 && base_rtl);
                let nl = if rtl {
                    (cur_level + 1) | 1
                } else {
                    (cur_level + 2) & !1
                };
                if nl <= 125 && stack.len() < 64 {
                    stack.push((nl, None, true));
                }
                it.level = cur_level;
                it.hidden = true;
            }
            0x202C => {
                // PDF: pop one embedding (not an isolate).
                if stack.len() > 1 && !stack.last().unwrap().2 {
                    stack.pop();
                }
                it.level = stack.last().unwrap().0;
                it.hidden = true;
            }
            0x2069 => {
                // PDI: pop through the matching isolate.
                if let Some(pos) = stack.iter().rposition(|e| e.2) {
                    stack.truncate(pos);
                }
                it.level = stack.last().unwrap().0;
                it.hidden = true;
            }
            _ => {
                it.level = cur_level;
                if let Some(ov) = cur_override {
                    if !matches!(cp, 0x200E | 0x200F | 0x061C) {
                        it.class = ov;
                    }
                }
                if matches!(cp, 0x200E | 0x200F | 0x061C) {
                    it.hidden = true;
                }
            }
        }
    }

    let n = items.len();
    let strong = |c: Class| matches!(c, Class::L | Class::R | Class::Al);
    // W1: NSM takes the class of the previous character
    // (sos = embedding direction at line start).
    for i in 0..n {
        if items[i].class == Class::Nsm {
            items[i].class = if i == 0 {
                if items[i].level % 2 == 1 {
                    Class::R
                } else {
                    Class::L
                }
            } else {
                items[i - 1].class
            };
        }
    }
    // W2: EN -> AN when the last strong before it is AL.
    let mut last_strong = if base_rtl { Class::R } else { Class::L };
    for i in 0..n {
        if strong(items[i].class) {
            last_strong = items[i].class;
        } else if items[i].class == Class::En && last_strong == Class::Al {
            items[i].class = Class::An;
        }
    }
    // W3: AL -> R.
    for it in items.iter_mut() {
        if it.class == Class::Al {
            it.class = Class::R;
        }
    }
    // W4: single ES/CS between numbers of the same type.
    for i in 1..n.saturating_sub(1) {
        let (p, c, x) = (items[i - 1].class, items[i].class, items[i + 1].class);
        if (c == Class::Es && p == Class::En && x == Class::En)
            || (c == Class::Cs && p == x && matches!(p, Class::En | Class::An))
        {
            items[i].class = p;
        }
    }
    // W5: ET adjacent to EN becomes EN.
    for i in 0..n {
        if items[i].class == Class::Et {
            let prev_en = (0..i).rev().take_while(|&j| items[j].class == Class::Et)
                .last().map(|j| j > 0 && items[j - 1].class == Class::En)
                .unwrap_or(i > 0 && items[i - 1].class == Class::En);
            let next_en = (i + 1..n).take_while(|&j| items[j].class == Class::Et)
                .last().map(|j| j + 1 < n && items[j + 1].class == Class::En)
                .unwrap_or(i + 1 < n && items[i + 1].class == Class::En);
            if prev_en || next_en {
                items[i].class = Class::En;
            }
        }
    }
    // W6: remaining ET/ES/CS -> ON.
    for it in items.iter_mut() {
        if matches!(it.class, Class::Et | Class::Es | Class::Cs) {
            it.class = Class::On;
        }
    }
    // W7: EN -> L when the last strong before it is L.
    let mut last_strong = if base_rtl { Class::R } else { Class::L };
    for i in 0..n {
        if matches!(items[i].class, Class::L | Class::R) {
            last_strong = items[i].class;
        } else if items[i].class == Class::En && last_strong == Class::L {
            items[i].class = Class::L;
        }
    }
    // N1/N2: neutrals (ON/WS) between same-direction strongs
    // take it; otherwise the embedding direction. EN/AN count
    // as R. sos/eos are the embedding direction of the run.
    let dir_of = |c: Class| -> Option<bool> {
        match c {
            Class::L => Some(false),
            Class::R | Class::En | Class::An => Some(true),
            _ => None,
        }
    };
    let mut i = 0;
    while i < n {
        if dir_of(items[i].class).is_some() {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && dir_of(items[i].class).is_none() {
            i += 1;
        }
        let before = if start == 0 {
            items[start].level % 2 == 1
        } else {
            dir_of(items[start - 1].class).unwrap_or(items[start].level % 2 == 1)
        };
        let after = if i >= n {
            items[start].level % 2 == 1
        } else {
            dir_of(items[i].class).unwrap_or(items[start].level % 2 == 1)
        };
        let rtl = if before == after {
            before
        } else {
            items[start].level % 2 == 1
        };
        for it in &mut items[start..i] {
            it.class = if rtl { Class::R } else { Class::L };
        }
    }
    // I1/I2: implicit levels.
    for it in items.iter_mut() {
        if it.level % 2 == 0 {
            match it.class {
                Class::R => it.level += 1,
                Class::En | Class::An => it.level += 2,
                _ => {}
            }
        } else if matches!(it.class, Class::L | Class::En | Class::An) {
            it.level += 1;
        }
    }
}

fn mirror(ch: char) -> char {
    match ch {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        _ => ch,
    }
}

/// Visual-order one line: shape Arabic, resolve bidi levels,
/// reorder (L2), mirror brackets at odd levels, drop bidi
/// controls. `base_rtl`: paragraph direction; None = first
/// strong character decides (dir=auto).
pub fn visual_order_line(text: &str, base_rtl: Option<bool>) -> String {
    let shaped = shape_arabic(text);
    // Neutral-only text in an RTL paragraph still resolves to
    // the paragraph direction: brackets mirror and the run
    // reorders (bidi-span-002: '(' and ')' in separate inline
    // boxes must come out as "()", not ")("). Only an LTR (or
    // first-strong) base with no RTL content is a no-op.
    if base_rtl != Some(true)
        && !has_rtl(&shaped)
        && !shaped.chars().any(|c| is_control(c as u32))
    {
        return shaped;
    }
    let base = base_rtl.or_else(|| first_strong_rtl(&shaped)).unwrap_or(false);
    let mut items: Vec<Item> = shaped
        .chars()
        .map(|ch| Item {
            ch,
            class: class_of(ch as u32),
            level: 0,
            hidden: false,
        })
        .collect();
    resolve(&mut items, base);
    // L2 reordering.
    let max_level = items.iter().map(|i| i.level).max().unwrap_or(0);
    let min_odd = items
        .iter()
        .map(|i| i.level)
        .filter(|l| l % 2 == 1)
        .min();
    if let Some(min_odd) = min_odd {
        for lvl in (min_odd..=max_level).rev() {
            let mut i = 0;
            while i < items.len() {
                if items[i].level >= lvl {
                    let start = i;
                    while i < items.len() && items[i].level >= lvl {
                        i += 1;
                    }
                    items[start..i].reverse();
                } else {
                    i += 1;
                }
            }
        }
    }
    let mut out = String::with_capacity(shaped.len());
    for it in &items {
        if it.hidden {
            continue;
        }
        out.push(if it.level % 2 == 1 {
            mirror(it.ch)
        } else {
            it.ch
        });
    }
    out
}

/// Visual-order possibly multi-line text (per line).
pub fn visual_order(text: &str, base_rtl: Option<bool>) -> String {
    if !text.contains('\n') {
        return visual_order_line(text, base_rtl);
    }
    text.split('\n')
        .map(|line| visual_order_line(line, base_rtl))
        .collect::<Vec<_>>()
        .join("\n")
}

/// bidi-override (bdo / unicode-bidi: bidi-override): shape,
/// then lay out strictly in the given direction — reverse
/// for RTL, no weak/neutral resolution.
pub fn visual_order_override(text: &str, rtl: bool) -> String {
    let shaped = shape_arabic(text);
    if !rtl {
        return shaped.chars().filter(|c| !is_control(*c as u32)).collect();
    }
    shaped
        .chars()
        .filter(|c| !is_control(*c as u32))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(mirror)
        .collect()
}

/// Atom-level ordering for inline layout: each atom is
/// classified 0 = strong L, 1 = strong R/AL, 2 = number,
/// 3 = neutral. Returns atom indices in visual order for a
/// line with the given paragraph direction. Approximation:
/// bidi across inline-element boundaries is per atom, not
/// per character (documented limit).
pub fn visual_atom_order(classes: &[u8], base_rtl: bool) -> Vec<usize> {
    let mut items: Vec<Item> = classes
        .iter()
        .map(|&c| Item {
            ch: match c {
                0 => 'a',
                1 => '\u{5D0}',
                2 => '1',
                _ => ' ',
            },
            class: match c {
                0 => Class::L,
                1 => Class::R,
                2 => Class::En,
                _ => Class::Ws,
            },
            level: 0,
            hidden: false,
        })
        .collect();
    resolve(&mut items, base_rtl);
    let mut order: Vec<usize> = (0..items.len()).collect();
    // L2 on indices by level.
    let max_level = items.iter().map(|i| i.level).max().unwrap_or(0);
    if let Some(min_odd) = items.iter().map(|i| i.level).filter(|l| l % 2 == 1).min() {
        for lvl in (min_odd..=max_level).rev() {
            let mut i = 0;
            while i < order.len() {
                if items[order[i]].level >= lvl {
                    let start = i;
                    while i < order.len() && items[order[i]].level >= lvl {
                        i += 1;
                    }
                    order[start..i].reverse();
                } else {
                    i += 1;
                }
            }
        }
    }
    order
}

/// Classify an inline atom's text for `visual_atom_order`.
pub fn atom_class(text: &str) -> u8 {
    let mut has_number = false;
    for ch in text.chars() {
        match class_of(ch as u32) {
            Class::L => return 0,
            Class::R | Class::Al => return 1,
            Class::En | Class::An => has_number = true,
            _ => {}
        }
    }
    if has_number {
        2
    } else {
        3
    }
}
