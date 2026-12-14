//! Formant speech synthesis (Stage 72, VOICE_TOOLS_DESIGN §4a).
//!
//! Two halves, both needed later by Piper (which consumes
//! phonemes, not text):
//! - `phonemise`: compact English letter-to-sound rules +
//!   exception dictionary + number expansion. Appliance speech
//!   (todo items, short replies), not literature.
//! - `synthesise`: Klatt-style cascade formant synth — glottal
//!   source through three resonators, parallel fricative noise,
//!   plosive closures/bursts, crude F0 declination + stress
//!   accents. 22050 Hz mono, DECtalk-class intelligible robot.
//!
//! Phonemes are ARPAbet-like codes; `SIL` is a pause (duration
//! carried by repetition: word gap = 1, comma = 3, sentence = 5).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::ai::math::{exp_f32, sin_cos_f32};

pub const SYNTH_RATE: u32 = 22050;

/// (phoneme, stressed) — stress marks the first vowel of each
/// content word (crude but effective for F0/duration accents).
pub type Phoneme = (&'static str, bool);

/// Exception dictionary: irregulars and function words the rules
/// would mangle. Space-separated phonemes.
const EXCEPTIONS: &[(&str, &str)] = &[
    ("the", "DH AH"), ("a", "AH"), ("an", "AE N"), ("of", "AH V"),
    ("to", "T UW"), ("do", "D UW"), ("does", "D AH Z"), ("done", "D AH N"),
    ("is", "IH Z"), ("are", "AA R"), ("was", "W AH Z"), ("were", "W ER"),
    ("have", "HH AE V"), ("has", "HH AE Z"), ("had", "HH AE D"),
    ("you", "Y UW"), ("your", "Y AO R"), ("yours", "Y AO R Z"),
    ("we", "W IY"), ("he", "HH IY"), ("she", "SH IY"), ("they", "DH EY"),
    ("them", "DH EH M"), ("this", "DH IH S"), ("that", "DH AE T"),
    ("there", "DH EH R"), ("their", "DH EH R"), ("then", "DH EH N"),
    ("than", "DH AE N"), ("with", "W IH DH"), ("what", "W AH T"),
    ("when", "W EH N"), ("where", "W EH R"), ("who", "HH UW"),
    ("why", "W AY"), ("how", "HH AW"), ("now", "N AW"),
    ("one", "W AH N"), ("two", "T UW"), ("once", "W AH N S"),
    ("said", "S EH D"), ("says", "S EH Z"), ("say", "S EY"),
    ("go", "G OW"), ("goes", "G OW Z"), ("gone", "G AO N"),
    ("come", "K AH M"), ("some", "S AH M"), ("love", "L AH V"),
    ("above", "AH B AH V"), ("move", "M UW V"), ("prove", "P R UW V"),
    ("give", "G IH V"), ("given", "G IH V AH N"), ("live", "L IH V"),
    ("get", "G EH T"), ("gets", "G EH T S"), ("begin", "B IH G IH N"),
    ("again", "AH G EH N"), ("against", "AH G EH N S T"),
    ("head", "HH EH D"), ("read", "R IY D"), ("dead", "D EH D"),
    ("bread", "B R EH D"), ("ready", "R EH D IY"), ("already", "AO L R EH D IY"),
    ("great", "G R EY T"), ("break", "B R EY K"), ("heart", "HH AA R T"),
    ("book", "B UH K"), ("look", "L UH K"), ("good", "G UH D"),
    ("took", "T UH K"), ("foot", "F UH T"), ("wood", "W UH D"),
    ("could", "K UH D"), ("would", "W UH D"), ("should", "SH UH D"),
    ("food", "F UW D"), ("door", "D AO R"), ("floor", "F L AO R"),
    ("four", "F AO R"), ("yourself", "Y AO R S EH L F"),
    ("buy", "B AY"), ("eye", "AY"), ("aisle", "AY L"),
    ("hour", "AW ER"), ("hours", "AW ER Z"), ("honest", "AA N AH S T"),
    ("answer", "AE N S ER"), ("listen", "L IH S AH N"),
    ("often", "AO F AH N"), ("people", "P IY P AH L"),
    ("women", "W IH M AH N"), ("woman", "W UH M AH N"),
    ("busy", "B IH Z IY"), ("business", "B IH Z N AH S"),
    ("pretty", "P R IH T IY"), ("very", "V EH R IY"),
    ("any", "EH N IY"), ("many", "M EH N IY"), ("friend", "F R EH N D"),
    ("sugar", "SH UH G ER"), ("sure", "SH UH R"), ("machine", "M AH SH IY N"),
    ("school", "S K UW L"), ("chemist", "K EH M IH S T"),
    ("character", "K EH R AH K T ER"), ("stomach", "S T AH M AH K"),
    ("phone", "F OW N"), ("though", "DH OW"), ("through", "TH R UW"),
    ("thought", "TH AO T"), ("enough", "IH N AH F"), ("rough", "R AH F"),
    ("tough", "T AH F"), ("laugh", "L AE F"), ("cough", "K AO F"),
    ("eight", "EY T"), ("weight", "W EY T"), ("height", "HH AY T"),
    ("right", "R AY T"), ("light", "L AY T"), ("night", "N AY T"),
    ("water", "W AO T ER"), ("mother", "M AH DH ER"), ("father", "F AA DH ER"),
    ("other", "AH DH ER"), ("brother", "B R AH DH ER"),
    ("weather", "W EH DH ER"), ("together", "T AH G EH DH ER"),
    ("todo", "T UW D UW"), ("hello", "HH AH L OW"), ("okay", "OW K EY"),
    ("ok", "OW K EY"), ("sorry", "S AA R IY"), ("please", "P L IY Z"),
    ("thanks", "TH AE NG K S"), ("thank", "TH AE NG K"),
    ("minute", "M IH N AH T"), ("minutes", "M IH N AH T S"),
    ("second", "S EH K AH N D"), ("seconds", "S EH K AH N D Z"),
    ("today", "T AH D EY"), ("tomorrow", "T AH M AA R OW"),
    ("morning", "M AO R N IH NG"), ("evening", "IY V N IH NG"),
    ("weather", "W EH DH ER"), ("wind", "W IH N D"),
    ("close", "K L OW S"), ("live", "L IH V"), ("use", "Y UW Z"),
    ("used", "Y UW Z D"), ("house", "HH AW S"), ("home", "HH OW M"),
    ("whole", "HH OW L"), ("whose", "HH UW Z"), ("whom", "HH UW M"),
    ("know", "N OW"), ("knew", "N UW"), ("write", "R AY T"),
    ("wrong", "R AO NG"), ("sword", "S AO R D"), ("island", "AY L AH N D"),
    ("debt", "D EH T"), ("doubt", "D AW T"), ("half", "HH AE F"),
    ("calf", "K AE F"), ("walk", "W AO K"), ("talk", "T AO K"),
    ("chalk", "CH AO K"), ("couldnt", "K UH D AH N T"),
    ("dont", "D OW N T"), ("cant", "K AE N T"), ("wont", "W OW N T"),
    ("isnt", "IH Z AH N T"), ("didnt", "D IH D AH N T"),
    ("im", "AY M"), ("ive", "AY V"), ("ill", "AY L"), ("id", "AY D"),
    ("lets", "L EH T S"), ("thats", "DH AE T S"), ("whats", "W AH T S"),
    ("her", "HH ER"), ("here", "HH IY R"), ("near", "N IY R"),
    ("year", "Y IY R"), ("years", "Y IY R Z"), ("dear", "D IY R"),
    ("ear", "IY R"), ("bear", "B EH R"), ("wear", "W EH R"),
    ("early", "ER L IY"), ("earth", "ER TH"), ("learn", "L ER N"),
    ("work", "W ER K"), ("word", "W ER D"), ("world", "W ER L D"),
    ("worse", "W ER S"), ("worth", "W ER TH"),
    ("money", "M AH N IY"), ("honey", "HH AH N IY"),
    ("key", "K IY"), ("keys", "K IY Z"), ("theyre", "DH EH R"),
    ("being", "B IY IH NG"), ("going", "G OW IH NG"),
    ("doing", "D UW IH NG"), ("something", "S AH M TH IH NG"),
    ("nothing", "N AH TH IH NG"), ("anything", "EH N IY TH IH NG"),
    ("everything", "EH V R IY TH IH NG"),
];

fn exception(word: &str) -> Option<Vec<Phoneme>> {
    for (w, ph) in EXCEPTIONS {
        if *w == word {
            return Some(ph.split_whitespace().map(|p| (p, false)).collect());
        }
    }
    None
}

const ONES: &[&str] = &[
    "zero", "one", "two", "three", "four", "five", "six", "seven",
    "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen",
    "fifteen", "sixteen", "seventeen", "eighteen", "nineteen",
];
const TENS: &[&str] = &[
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy",
    "eighty", "ninety",
];

/// Expand a non-negative integer to words ("one hundred and five").
fn number_words(mut n: u64, out: &mut Vec<String>) {
    if n >= 1_000_000_000 {
        number_words(n / 1_000_000_000, out);
        out.push("billion".into());
        n %= 1_000_000_000;
        if n > 0 && n < 100 {
            out.push("and".into());
        }
    }
    if n >= 1_000_000 {
        number_words(n / 1_000_000, out);
        out.push("million".into());
        n %= 1_000_000;
        if n > 0 && n < 100 {
            out.push("and".into());
        }
    }
    if n >= 1000 {
        number_words(n / 1000, out);
        out.push("thousand".into());
        n %= 1000;
        if n > 0 && n < 100 {
            out.push("and".into());
        }
    }
    if n >= 100 {
        out.push(ONES[(n / 100) as usize].into());
        out.push("hundred".into());
        n %= 100;
        if n > 0 {
            out.push("and".into());
        }
    }
    if n >= 20 {
        out.push(TENS[(n / 10) as usize].into());
        if n % 10 > 0 {
            out.push(ONES[(n % 10) as usize].into());
        }
    } else if n > 0 || out.is_empty() {
        out.push(ONES[n as usize].into());
    }
}

fn ordinal_word(w: &str) -> String {
    match w {
        "one" => "first".into(), "two" => "second".into(),
        "three" => "third".into(), "five" => "fifth".into(),
        "eight" => "eighth".into(), "nine" => "ninth".into(),
        "twelve" => "twelfth".into(),
        _ if w.ends_with('y') => {
            let mut s = w[..w.len() - 1].to_string();
            s.push_str("ieth");
            s
        }
        _ => {
            let mut s = w.to_string();
            s.push_str("th");
            s
        }
    }
}

/// Expand one numeric token ("1,234", "3.14", "42nd", "£5", "50%")
/// into words. Returns None if it is not numeric.
fn expand_number(tok: &str) -> Option<Vec<String>> {
    let mut t = tok.trim().to_lowercase();
    let mut prefix: Vec<String> = Vec::new();
    let mut suffix: Vec<String> = Vec::new();
    if let Some(rest) = t.strip_prefix('£') {
        t = rest.to_string();
        suffix.push("pounds".into());
    } else if let Some(rest) = t.strip_prefix('$') {
        t = rest.to_string();
        suffix.push("dollars".into());
    }
    if let Some(rest) = t.strip_suffix('%') {
        t = rest.to_string();
        suffix.push("percent".into());
    }
    let mut ordinal = false;
    for suf in ["st", "nd", "rd", "th"] {
        if let Some(rest) = t.strip_suffix(suf) {
            if rest.chars().all(|c| c.is_ascii_digit() || c == ',') && !rest.is_empty() {
                t = rest.to_string();
                ordinal = true;
            }
            break;
        }
    }
    if t.starts_with('-') {
        prefix.push("minus".into());
        t = t[1..].to_string();
    }
    let clean: String = t.chars().filter(|c| *c != ',').collect();
    if clean.is_empty()
        || !clean.chars().all(|c| c.is_ascii_digit() || c == '.')
        || clean.matches('.').count() > 1
    {
        return None;
    }
    let mut words = prefix;
    let (int_part, frac_part) = match clean.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (clean.as_str(), None),
    };
    if int_part.is_empty() && frac_part.is_none() {
        return None;
    }
    let int_val: u64 = if int_part.is_empty() { 0 } else { int_part.parse().ok()? };
    // Years / long digit strings read digit-by-digit only when a
    // leading zero makes the value reading wrong ("007").
    if int_part.len() > 1 && int_part.starts_with('0') {
        for c in int_part.chars() {
            words.push(ONES[c as usize - '0' as usize].into());
        }
    } else {
        number_words(int_val, &mut words);
    }
    if let Some(frac) = frac_part {
        if !frac.is_empty() {
            words.push("point".into());
            for c in frac.chars() {
                words.push(ONES[c as usize - '0' as usize].into());
            }
        }
    }
    if ordinal {
        if let Some(last) = words.last_mut() {
            *last = ordinal_word(last);
        }
    }
    words.extend(suffix);
    Some(words)
}

fn is_vowel(c: u8) -> bool {
    matches!(c, b'a' | b'e' | b'i' | b'o' | b'u')
}

/// Letter-to-sound for one lowercase alphabetic word.
fn word_phonemes(word: &str) -> Vec<Phoneme> {
    if let Some(ph) = exception(word) {
        return ph;
    }
    let b = word.as_bytes();
    let n = b.len();
    let mut out: Vec<Phoneme> = Vec::new();
    let push = |out: &mut Vec<Phoneme>, p: &'static str| out.push((p, false));
    let at = |i: usize| -> u8 { if i < n { b[i] } else { 0 } };
    let starts = |i: usize, pat: &str| -> bool {
        i + pat.len() <= n && &b[i..i + pat.len()] == pat.as_bytes()
    };

    // Suffix handling first: strip -ing/-ed/-es/-ly/-er/-est/-ness
    // is done inline by the scanner (e is silent before them), so
    // no pre-strip except doubled-consonant + suffix ("stopped").
    let mut i = 0usize;
    while i < n {
        let c = b[i];
        let rest = &word[i..];
        // --- multi-letter patterns, longest first ---
        if starts(i, "tch") { push(&mut out, "CH"); i += 3; continue; }
        if starts(i, "dge") { push(&mut out, "JH"); i += 3; continue; }
        if starts(i, "tion") { push(&mut out, "SH"); push(&mut out, "AH"); push(&mut out, "N"); i += 4; continue; }
        if starts(i, "sion") {
            let voiced = i > 0 && is_vowel(b[i - 1]);
            push(&mut out, if voiced { "ZH" } else { "SH" });
            push(&mut out, "AH"); push(&mut out, "N"); i += 4; continue;
        }
        if starts(i, "cian") { push(&mut out, "SH"); push(&mut out, "AH"); push(&mut out, "N"); i += 4; continue; }
        if starts(i, "ture") && i + 4 == n { push(&mut out, "CH"); push(&mut out, "ER"); i += 4; continue; }
        if starts(i, "ough") { push(&mut out, "OW"); i += 4; continue; }
        if starts(i, "augh") { push(&mut out, "AO"); i += 4; continue; }
        if starts(i, "eigh") { push(&mut out, "EY"); i += 4; continue; }
        if starts(i, "igh") { push(&mut out, "AY"); i += 3; continue; }
        if starts(i, "sch") { push(&mut out, "S"); push(&mut out, "K"); i += 3; continue; }
        if starts(i, "chr") { push(&mut out, "K"); push(&mut out, "R"); i += 3; continue; }
        if starts(i, "eau") { push(&mut out, "OW"); i += 3; continue; }
        if starts(i, "sh") { push(&mut out, "SH"); i += 2; continue; }
        if starts(i, "ch") { push(&mut out, "CH"); i += 2; continue; }
        if starts(i, "th") {
            // Voiced between vowels / in -the(r) endings, else TH.
            let voiced = i > 0 && is_vowel(b[i - 1])
                && (at(i + 2) == b'e' || is_vowel(at(i + 2)));
            push(&mut out, if voiced { "DH" } else { "TH" });
            i += 2; continue;
        }
        if starts(i, "ph") { push(&mut out, "F"); i += 2; continue; }
        if starts(i, "wh") { push(&mut out, "W"); i += 2; continue; }
        if starts(i, "ck") { push(&mut out, "K"); i += 2; continue; }
        if starts(i, "ng") {
            push(&mut out, "NG");
            // "finger/anger" keep the G; "singer" does not — crude:
            // G only when followed by a vowel and not -ing/-er end.
            if is_vowel(at(i + 2)) && !starts(i + 2, "er") && !starts(i + 2, "ing") {
                push(&mut out, "G");
            }
            i += 2; continue;
        }
        if starts(i, "qu") { push(&mut out, "K"); push(&mut out, "W"); i += 2; continue; }
        if i == 0 && starts(i, "kn") { push(&mut out, "N"); i += 2; continue; }
        if i == 0 && starts(i, "gn") { push(&mut out, "N"); i += 2; continue; }
        if i == 0 && starts(i, "wr") { push(&mut out, "R"); i += 2; continue; }
        if i == 0 && starts(i, "ps") { push(&mut out, "S"); i += 2; continue; }
        if starts(i, "mb") && i + 2 == n { push(&mut out, "M"); i += 2; continue; }
        if starts(i, "gu") && is_vowel(at(i + 2)) { push(&mut out, "G"); i += 2; continue; }
        if starts(i, "gh") {
            // Silent except initial ("ghost" is an exception-class
            // word; initial gh -> G).
            if i == 0 { push(&mut out, "G"); }
            i += 2; continue;
        }

        // --- r-controlled vowels ---
        if starts(i, "air") { push(&mut out, "EH"); push(&mut out, "R"); i += 3; continue; }
        if starts(i, "ear") { push(&mut out, "IY"); push(&mut out, "R"); i += 3; continue; }
        if starts(i, "our") { push(&mut out, "AW"); push(&mut out, "ER"); i += 3; continue; }
        if starts(i, "ar") { push(&mut out, "AA"); push(&mut out, "R"); i += 2; continue; }
        if starts(i, "er") || starts(i, "ir") || starts(i, "ur") {
            push(&mut out, "ER"); i += 2; continue;
        }
        if starts(i, "or") { push(&mut out, "AO"); push(&mut out, "R"); i += 2; continue; }

        // --- vowel teams ---
        if starts(i, "ee") || starts(i, "ea") { push(&mut out, "IY"); i += 2; continue; }
        if starts(i, "ai") || starts(i, "ay") { push(&mut out, "EY"); i += 2; continue; }
        if starts(i, "oa") { push(&mut out, "OW"); i += 2; continue; }
        if starts(i, "ow") {
            // Final -ow -> OW ("slow"), medial -> AW ("down").
            push(&mut out, if i + 2 == n { "OW" } else { "AW" });
            i += 2; continue;
        }
        if starts(i, "oo") { push(&mut out, "UW"); i += 2; continue; }
        if starts(i, "ou") { push(&mut out, "AW"); i += 2; continue; }
        if starts(i, "oi") || starts(i, "oy") { push(&mut out, "OY"); i += 2; continue; }
        if starts(i, "au") || starts(i, "aw") { push(&mut out, "AO"); i += 2; continue; }
        if starts(i, "ew") || starts(i, "eu") { push(&mut out, "UW"); i += 2; continue; }
        if starts(i, "ie") {
            push(&mut out, if i + 2 == n { "AY" } else { "IY" });
            i += 2; continue;
        }
        if starts(i, "ei") { push(&mut out, "EY"); i += 2; continue; }
        if starts(i, "ey") {
            push(&mut out, if i + 2 == n { "IY" } else { "EY" });
            i += 2; continue;
        }
        if starts(i, "ue") || starts(i, "ui") { push(&mut out, "UW"); i += 2; continue; }
        if starts(i, "ia") { push(&mut out, "IY"); push(&mut out, "AH"); i += 2; continue; }
        if starts(i, "io") { push(&mut out, "IY"); push(&mut out, "AH"); i += 2; continue; }

        // --- silent-e lengthening: V + consonant + final e ---
        if is_vowel(c) && i + 2 < n && !is_vowel(at(i + 1)) && at(i + 2) == b'e'
            && (i + 3 == n || (i + 3 < n && (starts(i + 3, "s") && i + 4 == n
                || starts(i + 3, "d") && i + 4 == n
                || starts(i + 3, "ly") && i + 5 == n)))
        {
            match c {
                b'a' => push(&mut out, "EY"),
                b'e' => push(&mut out, "IY"),
                b'i' => push(&mut out, "AY"),
                b'o' => push(&mut out, "OW"),
                b'u' => { push(&mut out, "Y"); push(&mut out, "UW"); }
                _ => {}
            }
            i += 1;
            continue;
        }

        // --- single letters ---
        match c {
            b'a' => {
                if i + 1 == n { push(&mut out, "AH"); }
                else if starts(i, "al") && (i + 2 == n || at(i + 2) == b'k' || at(i + 2) == b'm') {
                    push(&mut out, "AO"); i += 1; continue;
                } else { push(&mut out, "AE"); }
            }
            b'e' => {
                if i + 1 == n {
                    // Final e silent (lengthening handled above);
                    // but a lone final e after a consonant in a
                    // short word ("the" is exception) stays silent.
                } else if starts(i, "ed") && i + 2 == n {
                    // -ed: IH D after t/d, T after voiceless, else D.
                    let prev = out.last().map(|p| p.0).unwrap_or("");
                    if prev == "T" || prev == "D" {
                        push(&mut out, "IH"); push(&mut out, "D");
                    } else if matches!(prev, "P" | "K" | "F" | "TH" | "S" | "SH" | "CH") {
                        push(&mut out, "T");
                    } else {
                        push(&mut out, "D");
                    }
                    i += 2; continue;
                } else if starts(i, "es") && i + 2 == n {
                    let prev = out.last().map(|p| p.0).unwrap_or("");
                    if matches!(prev, "S" | "Z" | "SH" | "ZH" | "CH" | "JH") {
                        push(&mut out, "IH"); push(&mut out, "Z");
                    } else if matches!(prev, "P" | "T" | "K" | "F" | "TH") {
                        push(&mut out, "S");
                    } else {
                        push(&mut out, "Z");
                    }
                    i += 2; continue;
                } else {
                    push(&mut out, "EH");
                }
            }
            b'i' => push(&mut out, "IH"),
            b'o' => {
                if i + 1 == n { push(&mut out, "OW"); }
                else if starts(i, "on") && i + 2 == n {
                    push(&mut out, "AH"); push(&mut out, "N"); i += 2; continue;
                } else { push(&mut out, "AA"); }
            }
            b'u' => {
                // u after r/l/j-ish -> UW, else AH ("cup") / Y UW
                // after other consonants in open syllables is too
                // fine-grained; AH is the safe appliance default,
                // UW after R/L.
                let prev = out.last().map(|p| p.0).unwrap_or("");
                if prev == "R" || prev == "L" || prev == "JH" || prev == "CH" {
                    push(&mut out, "UW");
                } else {
                    push(&mut out, "AH");
                }
            }
            b'y' => {
                if i == 0 && is_vowel(at(1)) { push(&mut out, "Y"); }
                else if i + 1 == n { push(&mut out, "IY"); }
                else if is_vowel(at(i + 1)) { push(&mut out, "Y"); }
                else { push(&mut out, "IH"); }
            }
            b'b' => push(&mut out, "B"),
            b'c' => {
                if matches!(at(i + 1), b'e' | b'i' | b'y') { push(&mut out, "S"); }
                else { push(&mut out, "K"); }
            }
            b'd' => push(&mut out, "D"),
            b'f' => push(&mut out, "F"),
            b'g' => {
                if matches!(at(i + 1), b'e' | b'i' | b'y') { push(&mut out, "JH"); }
                else { push(&mut out, "G"); }
            }
            b'h' => push(&mut out, "HH"),
            b'j' => push(&mut out, "JH"),
            b'k' => push(&mut out, "K"),
            b'l' => push(&mut out, "L"),
            b'm' => push(&mut out, "M"),
            b'n' => push(&mut out, "N"),
            b'p' => push(&mut out, "P"),
            b'q' => push(&mut out, "K"),
            b'r' => push(&mut out, "R"),
            b's' => {
                // Intervocalic s -> Z ("busy" is exception), final
                // s after voiced sound -> Z ("dogs").
                let prev_vowel = i > 0 && is_vowel(b[i - 1]);
                if prev_vowel && is_vowel(at(i + 1)) {
                    push(&mut out, "Z");
                } else if i + 1 == n {
                    let prev = out.last().map(|p| p.0).unwrap_or("");
                    if matches!(prev, "B" | "D" | "G" | "V" | "DH" | "Z" | "ZH"
                        | "JH" | "M" | "N" | "NG" | "L" | "R" | "W" | "Y"
                        | "IY" | "IH" | "EH" | "AE" | "AA" | "AO" | "UH" | "UW"
                        | "AH" | "ER" | "AY" | "AW" | "OY" | "EY" | "OW")
                    {
                        push(&mut out, "Z");
                    } else {
                        push(&mut out, "S");
                    }
                } else {
                    push(&mut out, "S");
                }
            }
            b't' => push(&mut out, "T"),
            b'v' => push(&mut out, "V"),
            b'w' => push(&mut out, "W"),
            b'x' => {
                if i == 0 { push(&mut out, "Z"); }
                else { push(&mut out, "K"); push(&mut out, "S"); }
            }
            b'z' => push(&mut out, "Z"),
            _ => {}
        }
        i += 1;
        // Collapse doubled consonants ("stopped", "hello" via
        // exception, "letter"): skip an identical next letter when
        // it is a consonant and not part of a digraph handled above.
        if i < n && b[i] == c && !is_vowel(c) && c != b's' {
            // Keep "ss" as one S too.
            i += 1;
        } else if i < n && b[i] == c && c == b's' {
            i += 1;
        }
        let _ = rest;
    }
    out
}

fn is_vowel_phoneme(p: &str) -> bool {
    matches!(p, "IY" | "IH" | "EH" | "AE" | "AA" | "AO" | "UH" | "UW"
        | "AH" | "ER" | "AY" | "AW" | "OY" | "EY" | "OW")
}

/// Phonemise a whole text: words, numbers, punctuation pauses.
/// Stress: first vowel of each word with >1 phoneme (function
/// words in the exception list stay unstressed when single-syllable
/// and short — approximated by word length <= 3 and exception hit).
pub fn phonemise(text: &str) -> Vec<Phoneme> {
    let mut out: Vec<Phoneme> = Vec::new();
    // Tokenise keeping punctuation as separate tokens.
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '\'' || ch == '£' || ch == '$'
            || ch == '%' || ch == '.' && cur.chars().any(|c| c.is_ascii_digit())
            || ch == ',' && cur.chars().any(|c| c.is_ascii_digit())
            || ch == '-' && cur.is_empty()
        {
            cur.push(ch);
        } else {
            if !cur.is_empty() {
                tokens.push(core::mem::take(&mut cur));
            }
            if matches!(ch, '.' | ',' | '?' | '!' | ';' | ':') {
                tokens.push(ch.to_string());
            }
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }

    let mut first_word = true;
    for tok in &tokens {
        match tok.as_str() {
            "." | "?" | "!" => {
                for _ in 0..5 { out.push(("SIL", false)); }
                first_word = true;
                continue;
            }
            "," | ";" | ":" => {
                for _ in 0..3 { out.push(("SIL", false)); }
                continue;
            }
            _ => {}
        }
        // Words for this token (number expansion may yield several).
        let words: Vec<String> = if let Some(ws) = expand_number(tok) {
            ws
        } else {
            // Hyphenated / apostrophe forms: split hyphens, drop '.
            tok.to_lowercase()
                .split('-')
                .map(|w| w.replace('\'', ""))
                .filter(|w| !w.is_empty())
                .collect()
        };
        for w in &words {
            if !first_word {
                out.push(("SIL", false)); // word gap
            }
            first_word = false;
            let mut ph = word_phonemes(w);
            // Stress the first vowel unless a short function word.
            let function = w.len() <= 3 && exception(w).is_some();
            if !function {
                if let Some(v) = ph.iter_mut().find(|p| is_vowel_phoneme(p.0)) {
                    v.1 = true;
                }
            }
            out.extend(ph);
        }
    }
    // Trim leading/trailing pauses.
    while out.first().map(|p| p.0) == Some("SIL") {
        out.remove(0);
    }
    while out.last().map(|p| p.0) == Some("SIL") {
        out.pop();
    }
    out
}

/// Formant targets per phoneme:
/// (F1, F2, F3, duration_ms, voice_amp, fric_amp, fric_lp)
/// Diphthongs carry an end target in `diphthong_end`.
struct PhParams {
    f: [f32; 3],
    dur_ms: f32,
    voice: f32,
    fric: f32,
    /// Fricative noise low-pass coefficient (0 = raw highpassed
    /// noise for S, higher = duller for SH/TH).
    fric_lp: f32,
    /// Plosive: closure fraction of the segment (silence, then
    /// burst). 0 = not a plosive.
    closure_frac: f32,
}

fn ph_params(p: &str) -> PhParams {
    let (f, dur, voice, fric, lp, closure) = match p {
        "IY" => ([270., 2290., 3010.], 110., 1.0, 0.0, 0.0, 0.0),
        "IH" => ([390., 1990., 2550.], 90., 1.0, 0.0, 0.0, 0.0),
        "EH" => ([530., 1840., 2480.], 100., 1.0, 0.0, 0.0, 0.0),
        "AE" => ([660., 1720., 2410.], 120., 1.0, 0.0, 0.0, 0.0),
        "AA" => ([730., 1090., 2440.], 120., 1.0, 0.0, 0.0, 0.0),
        "AO" => ([570., 840., 2410.], 120., 1.0, 0.0, 0.0, 0.0),
        "UH" => ([440., 1020., 2240.], 90., 1.0, 0.0, 0.0, 0.0),
        "UW" => ([300., 870., 2240.], 110., 1.0, 0.0, 0.0, 0.0),
        "AH" => ([640., 1190., 2390.], 90., 1.0, 0.0, 0.0, 0.0),
        "ER" => ([490., 1350., 1690.], 120., 1.0, 0.0, 0.0, 0.0),
        "AY" => ([660., 1720., 2410.], 180., 1.0, 0.0, 0.0, 0.0),
        "AW" => ([730., 1090., 2440.], 180., 1.0, 0.0, 0.0, 0.0),
        "OY" => ([570., 840., 2410.], 180., 1.0, 0.0, 0.0, 0.0),
        "EY" => ([530., 1840., 2480.], 150., 1.0, 0.0, 0.0, 0.0),
        "OW" => ([570., 840., 2410.], 150., 1.0, 0.0, 0.0, 0.0),
        "M" => ([250., 1000., 2500.], 90., 0.55, 0.0, 0.0, 0.0),
        "N" => ([250., 1700., 2600.], 80., 0.55, 0.0, 0.0, 0.0),
        "NG" => ([250., 2300., 2700.], 90., 0.55, 0.0, 0.0, 0.0),
        "L" => ([360., 1300., 2600.], 80., 0.8, 0.0, 0.0, 0.0),
        "R" => ([490., 1350., 1690.], 80., 0.85, 0.0, 0.0, 0.0),
        "W" => ([300., 610., 2200.], 70., 0.8, 0.0, 0.0, 0.0),
        "Y" => ([235., 2100., 2900.], 70., 0.8, 0.0, 0.0, 0.0),
        "HH" => ([500., 1500., 2500.], 70., 0.0, 0.35, 0.5, 0.0),
        "F" => ([500., 1500., 2500.], 110., 0.0, 0.7, 0.25, 0.0),
        "V" => ([400., 1200., 2400.], 90., 0.5, 0.45, 0.25, 0.0),
        "TH" => ([500., 1500., 2500.], 100., 0.0, 0.4, 0.35, 0.0),
        "DH" => ([400., 1300., 2400.], 80., 0.55, 0.3, 0.35, 0.0),
        "S" => ([500., 1500., 2500.], 130., 0.0, 1.0, 0.0, 0.0),
        "Z" => ([400., 1300., 2400.], 110., 0.5, 0.75, 0.0, 0.0),
        "SH" => ([500., 1500., 2500.], 140., 0.0, 0.95, 0.55, 0.0),
        "ZH" => ([400., 1300., 2400.], 120., 0.5, 0.7, 0.55, 0.0),
        "CH" => ([500., 1500., 2500.], 150., 0.0, 0.9, 0.45, 0.35),
        "JH" => ([400., 1300., 2400.], 130., 0.5, 0.65, 0.45, 0.35),
        "P" => ([500., 1200., 2400.], 90., 0.0, 0.8, 0.2, 0.65),
        "B" => ([400., 1100., 2400.], 80., 0.35, 0.5, 0.2, 0.6),
        "T" => ([500., 1700., 2600.], 90., 0.0, 0.85, 0.1, 0.65),
        "D" => ([400., 1600., 2600.], 80., 0.35, 0.55, 0.1, 0.6),
        "K" => ([500., 1500., 2500.], 95., 0.0, 0.8, 0.3, 0.65),
        "G" => ([400., 1400., 2500.], 85., 0.35, 0.5, 0.3, 0.6),
        // SIL: one unit = 45 ms word gap.
        _ => ([500., 1400., 2500.], 45., 0.0, 0.0, 0.0, 0.0),
    };
    PhParams { f, dur_ms: dur, voice, fric, fric_lp: lp, closure_frac: closure }
}

fn diphthong_end(p: &str) -> Option<[f32; 3]> {
    match p {
        "AY" => Some([390., 1990., 2550.]), // -> IH
        "AW" => Some([440., 1020., 2240.]), // -> UH
        "OY" => Some([390., 1990., 2550.]),
        "EY" => Some([270., 2290., 3010.]), // -> IY
        "OW" => Some([300., 870., 2240.]),  // -> UW
        _ => None,
    }
}

/// One Klatt resonator: y = A x + B y1 + C y2.
#[derive(Clone, Copy)]
struct Resonator {
    a: f32,
    b: f32,
    c: f32,
    y1: f32,
    y2: f32,
}

impl Resonator {
    fn new() -> Resonator {
        Resonator { a: 1.0, b: 0.0, c: 0.0, y1: 0.0, y2: 0.0 }
    }
    fn set(&mut self, freq: f32, bw: f32, fs: f32) {
        let r = exp_f32(-core::f32::consts::PI * bw / fs);
        let (_, cos) = sin_cos_f32(2.0 * core::f32::consts::PI * freq / fs);
        self.b = 2.0 * r * cos;
        self.c = -r * r;
        self.a = 1.0 - self.b - self.c;
    }
    fn step(&mut self, x: f32) -> f32 {
        let y = self.a * x + self.b * self.y1 + self.c * self.y2;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Synthesise text to mono PCM at SYNTH_RATE. Returns the samples
/// and the phoneme sequence used (for the serial report).
pub fn synthesise(text: &str) -> (Vec<i16>, Vec<Phoneme>) {
    let phonemes = phonemise(text);
    let fs = SYNTH_RATE as f32;
    let question = text.trim_end().ends_with('?');

    // Segment list with sample counts.
    struct Seg {
        params: PhParams,
        end_f: [f32; 3],
        samples: usize,
        stressed: bool,
    }
    let mut segs: Vec<Seg> = Vec::new();
    let mut total = 0usize;
    for (p, stressed) in &phonemes {
        let mut params = ph_params(p);
        if *stressed && is_vowel_phoneme(p) {
            params.dur_ms *= 1.35;
        }
        let samples = (params.dur_ms * fs / 1000.0) as usize;
        total += samples;
        segs.push(Seg {
            end_f: diphthong_end(p).unwrap_or(params.f),
            params,
            samples,
            stressed: *stressed,
        });
    }
    if total == 0 {
        return (Vec::new(), phonemes);
    }

    let mut out: Vec<f32> = alloc::vec![0.0; total];
    let mut resonators = [Resonator::new(); 3];
    let bandwidths = [80.0f32, 100.0, 140.0];
    // Smoothed current parameters (formant transitions ~30 ms).
    let mut cur_f = [500.0f32, 1400.0, 2500.0];
    let mut cur_voice = 0.0f32;
    let mut cur_fric = 0.0f32;
    let smooth = 1.0 - exp_f32(-1.0 / (0.030 * fs));
    let amp_smooth = 1.0 - exp_f32(-1.0 / (0.008 * fs));

    let mut phase = 0.0f32; // glottal phase 0..1
    let mut glottal_lp = 0.0f32;
    let mut noise_state: u32 = 0x1234_5678;
    let mut noise_prev = 0.0f32;
    let mut noise_lp = 0.0f32;
    let mut prev_out = 0.0f32;

    let mut idx = 0usize;
    for seg in &segs {
        for s in 0..seg.samples {
            let frac = s as f32 / seg.samples.max(1) as f32;
            // Target formants: diphthongs glide over the segment.
            let mut target_f = seg.params.f;
            if seg.end_f != seg.params.f {
                let g = ((frac - 0.35) / 0.65).clamp(0.0, 1.0);
                for k in 0..3 {
                    target_f[k] = seg.params.f[k] + (seg.end_f[k] - seg.params.f[k]) * g;
                }
            }
            for k in 0..3 {
                cur_f[k] += (target_f[k] - cur_f[k]) * smooth;
                resonators[k].set(cur_f[k], bandwidths[k], fs);
            }
            // Plosive closure: silence, then burst (frication).
            let in_closure = frac < seg.params.closure_frac;
            let target_voice = if in_closure { 0.0 } else { seg.params.voice };
            let target_fric = if in_closure { 0.0 } else { seg.params.fric };
            cur_voice += (target_voice - cur_voice) * amp_smooth;
            cur_fric += (target_fric - cur_fric) * amp_smooth;

            // F0: declination 115 -> 88 Hz, stress accent +18%,
            // final rise for questions.
            let progress = idx as f32 / total as f32;
            let mut f0 = 115.0 - 27.0 * progress;
            if seg.stressed {
                f0 *= 1.18;
            }
            if question && progress > 0.8 {
                f0 *= 1.0 + 0.35 * (progress - 0.8) / 0.2;
            }
            phase += f0 / fs;
            if phase >= 1.0 {
                phase -= 1.0;
            }
            // Glottal source: impulse-ish pulse (exp decay over the
            // open phase) low-passed — Klatt cascade excitation.
            let pulse = exp_f32(-phase * 6.0) - 0.25;
            glottal_lp += 0.35 * (pulse - glottal_lp);
            let voiced = resonators[0].step(glottal_lp);
            let voiced = resonators[1].step(voiced);
            let voiced = resonators[2].step(voiced);

            // Fricative noise (LFSR), high-passed, optionally dulled.
            noise_state ^= noise_state << 13;
            noise_state ^= noise_state >> 17;
            noise_state ^= noise_state << 5;
            let noise = (noise_state >> 9) as f32 / 4_194_304.0 - 1.0;
            let hp = noise - noise_prev;
            noise_prev = noise;
            noise_lp += (1.0 - seg.params.fric_lp) * (hp - noise_lp);
            let fric = if seg.params.fric_lp > 0.0 { noise_lp } else { hp };

            let mut sample = voiced * cur_voice * 2.2 + fric * cur_fric * 0.5;
            // Radiation characteristic: mild differentiation.
            let radiated = sample - 0.92 * prev_out;
            prev_out = sample;
            sample = radiated;
            out[idx] = sample;
            idx += 1;
        }
    }

    // Utterance fade in/out (5 ms) and peak normalisation.
    let fade = (fs * 0.005) as usize;
    for i in 0..fade.min(total) {
        let g = i as f32 / fade as f32;
        out[i] *= g;
        out[total - 1 - i] *= g;
    }
    let peak = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let gain = if peak > 0.0 { 24000.0 / peak } else { 0.0 };
    let pcm: Vec<i16> = out.iter()
        .map(|v| (v * gain).clamp(-32768.0, 32767.0) as i16)
        .collect();
    (pcm, phonemes)
}
