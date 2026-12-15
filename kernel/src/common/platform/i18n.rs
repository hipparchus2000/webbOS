//! Language support (15 Dec 2026, Jeff: major languages first,
//! Welsh later). All OS strings live in ONE place:
//! `system/i18n/catalogue.txt`, generated into `i18n_table.rs`
//! by `scripts/gen_i18n.py` (same catalogue feeds the HTML
//! games language snippet). Translations are machine-drafted;
//! native review welcome — say so honestly, never ship silent
//! MT as if native.
//!
//! Locales: en-GB, en-US, es-ES, de-DE, fr-FR, pt-PT, it-IT,
//! nl-NL, pl-PL, ru-RU, zh-CN, ja-JP, ar-EG, he-IL (RTL;
//! ar/he strings machine-drafted, marked as such). Welsh
//! (cy) later. Indic shaping is later work; CJK glyphs come
//! from the embedded vector-font subset (kana + UI hanzi)
//! plus loadable font packs — see drivers::vesa::ttf.
//! Bidi + Arabic presentation-form shaping: drivers::vesa::bidi.

use alloc::string::String;
use alloc::vec::Vec;

use super::i18n_table::CATALOGUE;
use super::Locale;

/// Catalogue column for a locale (en-GB/en-US share English).
pub fn column(loc: Locale) -> usize {
    match loc {
        Locale::EnGb | Locale::EnUs => 0,
        Locale::EsEs => 1,
        Locale::DeDe => 2,
        Locale::FrFr => 3,
        Locale::PtPt => 4,
        Locale::ItIt => 5,
        Locale::NlNl => 6,
        Locale::PlPl => 7,
        Locale::RuRu => 8,
        Locale::ZhCn => 9,
        Locale::JaJp => 10,
        Locale::ArEg => 11,
        Locale::HeIl => 12,
    }
}

/// Look up `key` in `loc`, falling back to English, then to a
/// visible marker (never silently blank).
pub fn message_in(loc: Locale, key: &str) -> &'static str {
    for (k, cols) in CATALOGUE {
        if *k == key {
            let s = cols[column(loc)];
            return if s.is_empty() { cols[0] } else { s };
        }
    }
    "<missing message>"
}

/// Substitute {0}, {1}, … placeholders.
pub fn format_message(loc: Locale, key: &str, args: &[&str]) -> String {
    let mut out = String::from(message_in(loc, key));
    for (i, a) in args.iter().enumerate() {
        let pat = alloc::format!("{{{}}}", i);
        out = out.replace(&pat, a);
    }
    out
}

/// CLDR-ish plural category: "zero"/"one"/"two"/"few"/
/// "many"/"other". Slavic (pl/ru) get few/many; zh/ja always
/// other; fr/pt treat 0 as one; Arabic has all six; Hebrew
/// one/two/many/other.
pub fn plural_category(loc: Locale, n: u64) -> &'static str {
    match loc {
        Locale::ZhCn | Locale::JaJp => "other",
        Locale::ArEg => match n {
            0 => "zero",
            1 => "one",
            2 => "two",
            _ if (3..=10).contains(&(n % 100)) => "few",
            _ if (11..=99).contains(&(n % 100)) => "many",
            _ => "other",
        },
        Locale::HeIl => match n {
            1 => "one",
            2 => "two",
            _ if n > 10 && n % 10 == 0 => "many",
            _ => "other",
        },
        Locale::PlPl | Locale::RuRu => {
            let (n10, n100) = (n % 10, n % 100);
            if n10 == 1 && n100 != 11 {
                "one"
            } else if (2..=4).contains(&n10) && !(12..=14).contains(&n100) {
                "few"
            } else {
                "many"
            }
        }
        Locale::FrFr | Locale::PtPt => {
            if n <= 1 { "one" } else { "other" }
        }
        _ => {
            if n == 1 { "one" } else { "other" }
        }
    }
}

/// Month names (January..December) per locale.
pub fn month_name(loc: Locale, month: u32) -> &'static str {
    const EN: [&str; 12] = ["January","February","March","April","May","June",
        "July","August","September","October","November","December"];
    const ES: [&str; 12] = ["enero","febrero","marzo","abril","mayo","junio",
        "julio","agosto","septiembre","octubre","noviembre","diciembre"];
    const DE: [&str; 12] = ["Januar","Februar","März","April","Mai","Juni",
        "Juli","August","September","Oktober","November","Dezember"];
    const FR: [&str; 12] = ["janvier","février","mars","avril","mai","juin",
        "juillet","août","septembre","octobre","novembre","décembre"];
    const PT: [&str; 12] = ["janeiro","fevereiro","março","abril","maio","junho",
        "julho","agosto","setembro","outubro","novembro","dezembro"];
    const IT: [&str; 12] = ["gennaio","febbraio","marzo","aprile","maggio","giugno",
        "luglio","agosto","settembre","ottobre","novembre","dicembre"];
    const NL: [&str; 12] = ["januari","februari","maart","april","mei","juni",
        "juli","augustus","september","oktober","november","december"];
    const PL: [&str; 12] = ["styczeń","luty","marzec","kwiecień","maj","czerwiec",
        "lipiec","sierpień","wrzesień","październik","listopad","grudzień"];
    const RU: [&str; 12] = ["январь","февраль","март","апрель","май","июнь",
        "июль","август","сентябрь","октябрь","ноябрь","декабрь"];
    const ZH: [&str; 12] = ["一月","二月","三月","四月","五月","六月",
        "七月","八月","九月","十月","十一月","十二月"];
    const JA: [&str; 12] = ["1月","2月","3月","4月","5月","6月",
        "7月","8月","9月","10月","11月","12月"];
    const AR: [&str; 12] = ["يناير","فبراير","مارس","أبريل","مايو","يونيو",
        "يوليو","أغسطس","سبتمبر","أكتوبر","نوفمبر","ديسمبر"];
    const HE: [&str; 12] = ["ינואר","פברואר","מרץ","אפריל","מאי","יוני",
        "יולי","אוגוסט","ספטמבר","אוקטובר","נובמבר","דצמבר"];
    let table = match loc {
        Locale::EnGb | Locale::EnUs => &EN,
        Locale::EsEs => &ES,
        Locale::DeDe => &DE,
        Locale::FrFr => &FR,
        Locale::PtPt => &PT,
        Locale::ItIt => &IT,
        Locale::NlNl => &NL,
        Locale::PlPl => &PL,
        Locale::RuRu => &RU,
        Locale::ZhCn => &ZH,
        Locale::JaJp => &JA,
        Locale::ArEg => &AR,
        Locale::HeIl => &HE,
    };
    table[((month.max(1).min(12)) - 1) as usize]
}

/// Weekday names, Monday..Sunday.
pub fn weekday_name(loc: Locale, weekday_mon0: u32) -> &'static str {
    const EN: [&str; 7] = ["Monday","Tuesday","Wednesday","Thursday","Friday","Saturday","Sunday"];
    const ES: [&str; 7] = ["lunes","martes","miércoles","jueves","viernes","sábado","domingo"];
    const DE: [&str; 7] = ["Montag","Dienstag","Mittwoch","Donnerstag","Freitag","Samstag","Sonntag"];
    const FR: [&str; 7] = ["lundi","mardi","mercredi","jeudi","vendredi","samedi","dimanche"];
    const PT: [&str; 7] = ["segunda-feira","terça-feira","quarta-feira","quinta-feira","sexta-feira","sábado","domingo"];
    const IT: [&str; 7] = ["lunedì","martedì","mercoledì","giovedì","venerdì","sabato","domenica"];
    const NL: [&str; 7] = ["maandag","dinsdag","woensdag","donderdag","vrijdag","zaterdag","zondag"];
    const PL: [&str; 7] = ["poniedziałek","wtorek","środa","czwartek","piątek","sobota","niedziela"];
    const RU: [&str; 7] = ["понедельник","вторник","среда","четверг","пятница","суббота","воскресенье"];
    const ZH: [&str; 7] = ["星期一","星期二","星期三","星期四","星期五","星期六","星期日"];
    const JA: [&str; 7] = ["月曜日","火曜日","水曜日","木曜日","金曜日","土曜日","日曜日"];
    const AR: [&str; 7] = ["الاثنين","الثلاثاء","الأربعاء","الخميس","الجمعة","السبت","الأحد"];
    const HE: [&str; 7] = ["יום שני","יום שלישי","יום רביעי","יום חמישי","יום שישי","שבת","יום ראשון"];
    let table = match loc {
        Locale::EnGb | Locale::EnUs => &EN,
        Locale::EsEs => &ES,
        Locale::DeDe => &DE,
        Locale::FrFr => &FR,
        Locale::PtPt => &PT,
        Locale::ItIt => &IT,
        Locale::NlNl => &NL,
        Locale::PlPl => &PL,
        Locale::RuRu => &RU,
        Locale::ZhCn => &ZH,
        Locale::JaJp => &JA,
        Locale::ArEg => &AR,
        Locale::HeIl => &HE,
    };
    table[(weekday_mon0 % 7) as usize]
}

/// First day of week, Monday=0. US/Israel Sunday-first,
/// Egypt Saturday-first; rest Monday.
pub fn first_weekday(loc: Locale) -> u32 {
    match loc {
        Locale::EnUs | Locale::HeIl => 6,
        Locale::ArEg => 5,
        _ => 0,
    }
}

/// Decimal separator / thousands separator per locale.
pub fn separators(loc: Locale) -> (char, char) {
    match loc {
        Locale::EnGb | Locale::EnUs | Locale::ZhCn | Locale::JaJp | Locale::HeIl => ('.', ','),
        Locale::ArEg => ('\u{66b}', '\u{66c}'),
        Locale::FrFr | Locale::PlPl | Locale::RuRu => (',', ' '),
        _ => (',', '.'),
    }
}

/// Accent-folded lowercase sort key: diacritics stripped to
/// base letters (ä->a, ñ->n, ł->l, ß->ss, æ->ae, œ->oe),
/// Cyrillic/CJK kept as-is (codepoint order). Good enough for
/// file-manager sorting; full CLDR collation is later work.
/// Welsh digraph collation (ch/dd/ff/ll…) arrives with cy.
pub fn collation_key(s: &str) -> Vec<char> {
    let mut out = Vec::new();
    for ch in s.chars() {
        let folded: &str = match ch {
            'à'|'á'|'â'|'ã'|'ä'|'å'|'ā'|'ă'|'ą'|'À'|'Á'|'Â'|'Ã'|'Ä'|'Å'|'Ā'|'Ă'|'Ą' => "a",
            'ç'|'ć'|'č'|'Ç'|'Ć'|'Č' => "c",
            'ď'|'đ'|'Ď'|'Đ' => "d",
            'è'|'é'|'ê'|'ë'|'ē'|'ĕ'|'ė'|'ę'|'ě'|'È'|'É'|'Ê'|'Ë'|'Ē'|'Ĕ'|'Ė'|'Ę'|'Ě' => "e",
            'ğ'|'Ğ' => "g",
            'ì'|'í'|'î'|'ï'|'ĩ'|'ī'|'ı'|'Ì'|'Í'|'Î'|'Ï'|'Ĩ'|'Ī'|'İ' => "i",
            'ł'|'Ł' => "l",
            'ñ'|'ń'|'ň'|'Ñ'|'Ń'|'Ň' => "n",
            'ò'|'ó'|'ô'|'õ'|'ö'|'ø'|'ō'|'ő'|'Ò'|'Ó'|'Ô'|'Õ'|'Ö'|'Ø'|'Ō'|'Ő' => "o",
            'ŕ'|'ř'|'Ŕ'|'Ř' => "r",
            'ś'|'ş'|'š'|'Ś'|'Ş'|'Š' => "s",
            'ť'|'ţ'|'Ť'|'Ţ' => "t",
            'ù'|'ú'|'û'|'ü'|'ũ'|'ū'|'ű'|'ů'|'Ù'|'Ú'|'Û'|'Ü'|'Ũ'|'Ū'|'Ű'|'Ů' => "u",
            'ý'|'ÿ'|'Ý'|'Ÿ' => "y",
            'ź'|'ż'|'ž'|'Ź'|'Ż'|'Ž' => "z",
            'ß' => "ss",
            'æ'|'Æ' => "ae",
            'œ'|'Œ' => "oe",
            'ŵ'|'Ŵ' => "w",
            'ŷ'|'Ŷ' => "y",
            _ => {
                for c in ch.to_lowercase() {
                    out.push(c);
                }
                continue;
            }
        };
        out.extend(folded.chars());
    }
    out
}

/// Locale-aware string compare via collation keys.
pub fn compare(loc: Locale, a: &str, b: &str) -> core::cmp::Ordering {
    let _ = loc; // per-locale tailorings (es ñ, de ä=ae) later
    collation_key(a).cmp(&collation_key(b))
}

/// Dead-key composition: accent char + base letter -> composed,
/// for keyboard layouts with dead keys (es/de/fr). Returns
/// None if no composition (caller emits accent then letter).
pub fn compose_dead(accent: char, base: char) -> Option<char> {
    let composed = match (accent, base) {
        ('\'', 'a') => 'á', ('\'', 'e') => 'é', ('\'', 'i') => 'í',
        ('\'', 'o') => 'ó', ('\'', 'u') => 'ú', ('\'', 'y') => 'ý',
        ('\'', 'A') => 'Á', ('\'', 'E') => 'É', ('\'', 'I') => 'Í',
        ('\'', 'O') => 'Ó', ('\'', 'U') => 'Ú',
        ('`', 'a') => 'à', ('`', 'e') => 'è', ('`', 'i') => 'ì',
        ('`', 'o') => 'ò', ('`', 'u') => 'ù',
        ('`', 'A') => 'À', ('`', 'E') => 'È', ('`', 'I') => 'Ì',
        ('`', 'O') => 'Ò', ('`', 'U') => 'Ù',
        ('^', 'a') => 'â', ('^', 'e') => 'ê', ('^', 'i') => 'î',
        ('^', 'o') => 'ô', ('^', 'u') => 'û', ('^', 'w') => 'ŵ',
        ('^', 'y') => 'ŷ',
        ('^', 'A') => 'Â', ('^', 'E') => 'Ê', ('^', 'I') => 'Î',
        ('^', 'O') => 'Ô', ('^', 'U') => 'Û', ('^', 'W') => 'Ŵ',
        ('^', 'Y') => 'Ŷ',
        ('"', 'a') => 'ä', ('"', 'e') => 'ë', ('"', 'i') => 'ï',
        ('"', 'o') => 'ö', ('"', 'u') => 'ü', ('"', 'y') => 'ÿ',
        ('"', 'A') => 'Ä', ('"', 'E') => 'Ë', ('"', 'I') => 'Ï',
        ('"', 'O') => 'Ö', ('"', 'U') => 'Ü',
        ('~', 'a') => 'ã', ('~', 'n') => 'ñ', ('~', 'o') => 'õ',
        ('~', 'A') => 'Ã', ('~', 'N') => 'Ñ', ('~', 'O') => 'Õ',
        (',', 'c') => 'ç', (',', 'C') => 'Ç',
        _ => return None,
    };
    Some(composed)
}
