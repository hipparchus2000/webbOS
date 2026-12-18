//! CSS Parser and Engine
//!
//! Parses CSS stylesheets and applies styles to DOM elements.
//!
//! Slice B (CSS/layout/render): real selector parsing — compound
//! (`div.card#id`), descendant, child (`>`), adjacent (`+`) and
//! general sibling (`~`) combinators, attribute selectors
//! (`[a]`, `[a=v]`, `~=`, `|=`, `^=`, `$=`, `*=`), pseudo-classes
//! (`:root`, `:first-child`, `:last-child`, `:nth-child(an+b)`,
//! `:nth-of-type`, `:first/last-of-type`, `:only-child`, `:empty`,
//! `:checked`, `:disabled`, `:enabled`, `:link`, `:not(...)`,
//! `:is(...)`, `:where(...)`, `:hover`/`:focus`/`:active` when the
//! caller supplies interaction state) — with specificity-ordered
//! cascade, `!important`, inline `style=""`, shorthand expansion
//! (margin/padding/border/background/font/flex/gap/overflow/inset/
//! border-radius/list-style/text-decoration), CSS variables
//! (`var(--x[, fallback])`, `:root` plus per-element custom
//! properties), `calc()`/`min()`/`max()`/`clamp()` length
//! expressions, and `@media` evaluation.
//!
//! Restyle-on-relayout: `layout()` builds a fresh [`Cascade`] from
//! the document's *current* DOM on every call and asks it for each
//! element's declarations, so elements created or re-classed by JS
//! after the initial `apply_styles()` are styled correctly.
//! `Element::computed_styles` is therefore reserved for JS inline
//! overrides (`el.style.x = ...`, written by js.rs); the cascade
//! layers those last. `apply_styles()` remains for API
//! compatibility (it validates/parses the sheets) but no longer
//! snapshots stylesheet declarations into `computed_styles` — that
//! snapshot went stale the moment JS touched the DOM and then
//! overrode the fresh cascade.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;

use crate::browser::{
    html::{Document, Element, Node},
    BrowserError,
};
use crate::println;

/// CSS Stylesheet
pub struct Stylesheet {
    /// Style rules
    pub rules: Vec<Rule>,
    /// Custom properties from :root (Stage 70 CSS variables).
    pub vars: Vec<(String, String)>,
}

/// CSS Rule
#[derive(Debug)]
pub struct Rule {
    /// Selectors (comma list)
    pub selectors: Vec<Selector>,
    /// Declarations
    pub declarations: Vec<Declaration>,
}

/// Combinator between two compound selectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    AdjacentSibling,
    GeneralSibling,
}

/// Pseudo-class.
#[derive(Debug, Clone)]
pub enum Pseudo {
    Root,
    FirstChild,
    LastChild,
    OnlyChild,
    NthChild(i32, i32),
    NthLastChild(i32, i32),
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthOfType(i32, i32),
    NthLastOfType(i32, i32),
    Empty,
    Checked,
    Disabled,
    Enabled,
    Link,
    Hover,
    Focus,
    Active,
    Not(Vec<Selector>),
    Is(Vec<Selector>),
    Where(Vec<Selector>),
    /// :has(relative selector list): (leading combinator, selector).
    Has(Vec<(Combinator, Selector)>),
    FocusWithin,
    /// :lang(range, ...) — language ranges (lowercase).
    Lang(Vec<String>),
    /// :dir(ltr|rtl).
    Dir(String),
    /// ::before/::after/::placeholder etc — parsed, never matches
    /// (generated content is not implemented).
    PseudoElement(String),
    /// Unknown pseudo-class — never matches.
    Unknown(String),
}

/// Attribute selector: name, operator (None = presence), value.
#[derive(Debug, Clone)]
pub struct AttrSel {
    pub name: String,
    pub op: Option<String>,
    pub value: String,
    pub insensitive: bool,
}

/// One compound selector: `div.card#id[attr]:hover`.
#[derive(Debug, Clone)]
pub struct Compound {
    /// Tag name (lowercase); None = universal/absent.
    pub tag: Option<String>,
    pub ids: Vec<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<AttrSel>,
    pub pseudos: Vec<Pseudo>,
}

impl Compound {
    fn new() -> Self {
        Self { tag: None, ids: Vec::new(), classes: Vec::new(), attrs: Vec::new(), pseudos: Vec::new() }
    }
    fn specificity(&self) -> (u32, u32, u32) {
        let mut a = self.ids.len() as u32;
        let mut b = (self.classes.len() + self.attrs.len()) as u32;
        let mut c = if self.tag.is_some() { 1 } else { 0 };
        for p in &self.pseudos {
            match p {
                Pseudo::PseudoElement(_) => c += 1,
                Pseudo::Where(_) => {}
                Pseudo::Not(sels) | Pseudo::Is(sels) => {
                    let best = sels.iter().map(|s| s.specificity()).max().unwrap_or((0, 0, 0));
                    a += best.0;
                    b += best.1;
                    c += best.2;
                }
                Pseudo::Has(sels) => {
                    let best = sels.iter().map(|(_, s)| s.specificity()).max().unwrap_or((0, 0, 0));
                    a += best.0;
                    b += best.1;
                    c += best.2;
                }
                _ => b += 1,
            }
        }
        (a, b, c)
    }
}

/// A complex selector: compounds joined by combinators.
/// `combinators[i]` joins `compounds[i]` (left) to
/// `compounds[i + 1]` (right); matching starts at the rightmost.
#[derive(Debug, Clone)]
pub struct Selector {
    pub compounds: Vec<Compound>,
    pub combinators: Vec<Combinator>,
}

impl Selector {
    pub fn specificity(&self) -> (u32, u32, u32) {
        let mut s = (0u32, 0u32, 0u32);
        for c in &self.compounds {
            let cs = c.specificity();
            s.0 += cs.0;
            s.1 += cs.1;
            s.2 += cs.2;
        }
        s
    }
}

/// CSS Declaration. The value is kept as raw text (trimmed);
/// interpretation (lengths, colours, shorthands) happens in the
/// cascade/layout so percentages and `calc()` can resolve against
/// the real containing block instead of a fixed guess.
#[derive(Debug, Clone)]
pub struct Declaration {
    pub property: String,
    pub value: Value,
    pub important: bool,
}

/// CSS Value (kept for API compatibility; the parser stores the
/// raw value text as `Keyword`).
#[derive(Debug, Clone)]
pub enum Value {
    Keyword(String),
    Length(f32, Unit),
    Color(Color),
    Percentage(f32),
    String(String),
    Number(f32),
}

/// CSS Unit
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Px,
    Em,
    Rem,
    Percent,
    Pt,
    Cm,
    Mm,
    In,
    Vw,
    Vh,
}

/// CSS Color
#[derive(Debug, Clone, Copy)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
    pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parse a CSS colour: named (full CSS named-colour table
    /// subset used in practice + `transparent`), #rgb/#rgba/
    /// #rrggbb/#rrggbbaa, rgb()/rgba() (comma or space/slash
    /// syntax, percentages), hsl()/hsla().
    pub fn parse(s: &str) -> Option<Self> {
        let t = s.trim();
        let lower = t.to_ascii_lowercase();
        if let Some(c) = named_color(&lower) {
            return Some(c);
        }
        if let Some(hex) = t.strip_prefix('#') {
            let hex = hex.trim();
            let nib = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok();
            let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            return match hex.len() {
                3 => Some(Self::rgb(nib(0)? * 17, nib(1)? * 17, nib(2)? * 17)),
                4 => Some(Self::rgba(nib(0)? * 17, nib(1)? * 17, nib(2)? * 17, nib(3)? * 17)),
                6 => Some(Self::rgb(byte(0)?, byte(2)?, byte(4)?)),
                8 => Some(Self::rgba(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
                _ => None,
            };
        }
        if lower.starts_with("rgb(") || lower.starts_with("rgba(") {
            let inner = inner_parens(t)?;
            let (main, alpha) = split_alpha(&inner);
            let parts: Vec<&str> = main.split(|c| c == ',' || c == ' ').filter(|p| !p.trim().is_empty()).collect();
            if parts.len() < 3 {
                return None;
            }
            let chan = |p: &str| -> Option<u8> {
                let p = p.trim();
                if let Some(pc) = p.strip_suffix('%') {
                    pc.parse::<f32>().ok().map(|v| (v * 255.0 / 100.0).clamp(0.0, 255.0) as u8)
                } else {
                    p.parse::<f32>().ok().map(|v| v.clamp(0.0, 255.0) as u8)
                }
            };
            let a = alpha.map(parse_alpha).unwrap_or(255);
            return Some(Self::rgba(chan(parts[0])?, chan(parts[1])?, chan(parts[2])?, a));
        }
        if lower.starts_with("hsl(") || lower.starts_with("hsla(") {
            let inner = inner_parens(t)?;
            let (main, alpha) = split_alpha(&inner);
            let parts: Vec<&str> = main.split(|c| c == ',' || c == ' ').filter(|p| !p.trim().is_empty()).collect();
            if parts.len() < 3 {
                return None;
            }
            let h_raw = parts[0].trim().trim_end_matches("deg");
            let mut h: f32 = h_raw.parse().ok()?;
            h = h % 360.0;
            if h < 0.0 {
                h += 360.0;
            }
            let sat = parts[1].trim().trim_end_matches('%').parse::<f32>().ok()? / 100.0;
            let lig = parts[2].trim().trim_end_matches('%').parse::<f32>().ok()? / 100.0;
            let a = alpha.map(parse_alpha).unwrap_or(255);
            let c = (1.0 - (2.0 * lig - 1.0).abs()) * sat;
            let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
            let m = lig - c / 2.0;
            let (r, g, b) = if h < 60.0 {
                (c, x, 0.0)
            } else if h < 120.0 {
                (x, c, 0.0)
            } else if h < 180.0 {
                (0.0, c, x)
            } else if h < 240.0 {
                (0.0, x, c)
            } else if h < 300.0 {
                (x, 0.0, c)
            } else {
                (c, 0.0, x)
            };
            return Some(Self::rgba(
                ((r + m) * 255.0).clamp(0.0, 255.0) as u8,
                ((g + m) * 255.0).clamp(0.0, 255.0) as u8,
                ((b + m) * 255.0).clamp(0.0, 255.0) as u8,
                a,
            ));
        }
        None
    }
}

fn inner_parens(s: &str) -> Option<String> {
    let start = s.find('(')?;
    let end = s.rfind(')')?;
    if end <= start {
        return None;
    }
    Some(String::from(&s[start + 1..end]))
}

fn split_alpha(inner: &str) -> (String, Option<String>) {
    if let Some((main, a)) = inner.split_once('/') {
        return (String::from(main), Some(String::from(a.trim())));
    }
    let parts: Vec<&str> = inner.split(',').collect();
    if parts.len() == 4 {
        (alloc::format!("{},{},{}", parts[0], parts[1], parts[2]), Some(String::from(parts[3].trim())))
    } else {
        (String::from(inner), None)
    }
}

fn parse_alpha(s: String) -> u8 {
    let s = s.trim();
    if let Some(pc) = s.strip_suffix('%') {
        pc.parse::<f32>().map(|v| (v * 255.0 / 100.0).clamp(0.0, 255.0) as u8).unwrap_or(255)
    } else {
        s.parse::<f32>().map(|v| (v.clamp(0.0, 1.0) * 255.0) as u8).unwrap_or(255)
    }
}

fn named_color(name: &str) -> Option<Color> {
    // CSS named colours (the full standard list).
    let rgb: (u8, u8, u8) = match name {
        "transparent" => return Some(Color::rgba(0, 0, 0, 0)),
        "aliceblue" => (240, 248, 255), "antiquewhite" => (250, 235, 215),
        "aqua" | "cyan" => (0, 255, 255), "aquamarine" => (127, 255, 212),
        "azure" => (240, 255, 255), "beige" => (245, 245, 220),
        "bisque" => (255, 228, 196), "black" => (0, 0, 0),
        "blanchedalmond" => (255, 235, 205), "blue" => (0, 0, 255),
        "blueviolet" => (138, 43, 226), "brown" => (165, 42, 42),
        "burlywood" => (222, 184, 135), "cadetblue" => (95, 158, 160),
        "chartreuse" => (127, 255, 0), "chocolate" => (210, 105, 30),
        "coral" => (255, 127, 80), "cornflowerblue" => (100, 149, 237),
        "cornsilk" => (255, 248, 220), "crimson" => (220, 20, 60),
        "darkblue" => (0, 0, 139), "darkcyan" => (0, 139, 139),
        "darkgoldenrod" => (184, 134, 11), "darkgray" | "darkgrey" => (169, 169, 169),
        "darkgreen" => (0, 100, 0), "darkkhaki" => (189, 183, 107),
        "darkmagenta" => (139, 0, 139), "darkolivegreen" => (85, 107, 47),
        "darkorange" => (255, 140, 0), "darkorchid" => (153, 50, 204),
        "darkred" => (139, 0, 0), "darksalmon" => (233, 150, 122),
        "darkseagreen" => (143, 188, 143), "darkslateblue" => (72, 61, 139),
        "darkslategray" | "darkslategrey" => (47, 79, 79),
        "darkturquoise" => (0, 206, 209), "darkviolet" => (148, 0, 211),
        "deeppink" => (255, 20, 147), "deepskyblue" => (0, 191, 255),
        "dimgray" | "dimgrey" => (105, 105, 105), "dodgerblue" => (30, 144, 255),
        "firebrick" => (178, 34, 34), "floralwhite" => (255, 250, 240),
        "forestgreen" => (34, 139, 34), "fuchsia" | "magenta" => (255, 0, 255),
        "gainsboro" => (220, 220, 220), "ghostwhite" => (248, 248, 255),
        "gold" => (255, 215, 0), "goldenrod" => (218, 165, 32),
        "gray" | "grey" => (128, 128, 128), "green" => (0, 128, 0),
        "greenyellow" => (173, 255, 47), "honeydew" => (240, 255, 240),
        "hotpink" => (255, 105, 180), "indianred" => (205, 92, 92),
        "indigo" => (75, 0, 130), "ivory" => (255, 255, 240),
        "khaki" => (240, 230, 140), "lavender" => (230, 230, 250),
        "lavenderblush" => (255, 240, 245), "lawngreen" => (124, 252, 0),
        "lemonchiffon" => (255, 250, 205), "lightblue" => (173, 216, 230),
        "lightcoral" => (240, 128, 128), "lightcyan" => (224, 255, 255),
        "lightgoldenrodyellow" => (250, 250, 210),
        "lightgray" | "lightgrey" => (211, 211, 211), "lightgreen" => (144, 238, 144),
        "lightpink" => (255, 182, 193), "lightsalmon" => (255, 160, 122),
        "lightseagreen" => (32, 178, 170), "lightskyblue" => (135, 206, 250),
        "lightslategray" | "lightslategrey" => (119, 136, 153),
        "lightsteelblue" => (176, 196, 222), "lightyellow" => (255, 255, 224),
        "lime" => (0, 255, 0), "limegreen" => (50, 205, 50),
        "linen" => (250, 240, 230), "maroon" => (128, 0, 0),
        "mediumaquamarine" => (102, 205, 170), "mediumblue" => (0, 0, 205),
        "mediumorchid" => (186, 85, 211), "mediumpurple" => (147, 112, 219),
        "mediumseagreen" => (60, 179, 113), "mediumslateblue" => (123, 104, 238),
        "mediumspringgreen" => (0, 250, 154), "mediumturquoise" => (72, 209, 204),
        "mediumvioletred" => (199, 21, 133), "midnightblue" => (25, 25, 112),
        "mintcream" => (245, 255, 250), "mistyrose" => (255, 228, 225),
        "moccasin" => (255, 228, 181), "navajowhite" => (255, 222, 173),
        "navy" => (0, 0, 128), "oldlace" => (253, 245, 230),
        "olive" => (128, 128, 0), "olivedrab" => (107, 142, 35),
        "orange" => (255, 165, 0), "orangered" => (255, 69, 0),
        "orchid" => (218, 112, 214), "palegoldenrod" => (238, 232, 170),
        "palegreen" => (152, 251, 152), "paleturquoise" => (175, 238, 238),
        "palevioletred" => (219, 112, 147), "papayawhip" => (255, 239, 213),
        "peachpuff" => (255, 218, 185), "peru" => (205, 133, 63),
        "pink" => (255, 192, 203), "plum" => (221, 160, 221),
        "powderblue" => (176, 224, 230), "purple" => (128, 0, 128),
        "rebeccapurple" => (102, 51, 153), "red" => (255, 0, 0),
        "rosybrown" => (188, 143, 143), "royalblue" => (65, 105, 225),
        "saddlebrown" => (139, 69, 19), "salmon" => (250, 128, 114),
        "sandybrown" => (244, 164, 96), "seagreen" => (46, 139, 87),
        "seashell" => (255, 245, 238), "sienna" => (160, 82, 45),
        "silver" => (192, 192, 192), "skyblue" => (135, 206, 235),
        "slateblue" => (106, 90, 205), "slategray" | "slategrey" => (112, 128, 144),
        "snow" => (255, 250, 250), "springgreen" => (0, 255, 127),
        "steelblue" => (70, 130, 180), "tan" => (210, 180, 140),
        "teal" => (0, 128, 128), "thistle" => (216, 191, 216),
        "tomato" => (255, 99, 71), "turquoise" => (64, 224, 208),
        "violet" => (238, 130, 238), "wheat" => (245, 222, 179),
        "white" => (255, 255, 255), "whitesmoke" => (245, 245, 245),
        "yellow" => (255, 255, 0), "yellowgreen" => (154, 205, 50),
        _ => return None,
    };
    Some(Color::rgb(rgb.0, rgb.1, rgb.2))
}

// ---------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------

/// Strip /* */ comments (not inside strings — good enough for CSS
/// in the wild; a `/*` inside a string literal is vanishingly rare).
fn strip_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let b = input.as_bytes();
    let mut i = 0;
    let mut quote: u8 = 0;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            out.push(c as char);
            if c == quote {
                quote = 0;
            }
            i += 1;
        } else if c == b'"' || c == b'\'' {
            quote = c;
            out.push(c as char);
            i += 1;
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(b.len());
            out.push(' ');
        } else {
            // Push the full UTF-8 char, not a lone byte.
            let s = &input[i..];
            let ch = s.chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Split on `sep` at paren/bracket depth 0, outside quotes.
pub fn split_top_level(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: u8 = 0;
    let mut cur = String::new();
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote == 0 {
            cur.push(ch);
            escaped = true;
            continue;
        }
        if quote != 0 {
            cur.push(ch);
            if ch as u32 == quote as u32 {
                quote = 0;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = ch as u8;
                cur.push(ch);
            }
            '(' | '[' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' => {
                depth -= 1;
                cur.push(ch);
            }
            c if c == sep && depth <= 0 => {
                out.push(core::mem::take(&mut cur));
            }
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Split a value into whitespace-separated tokens at depth 0
/// (keeps `calc(100% - 10px)`, `rgba(0, 0, 0, .5)`, quoted strings
/// and `url(...)` whole).
pub fn split_value_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: u8 = 0;
    let mut cur = String::new();
    for ch in s.chars() {
        if quote != 0 {
            cur.push(ch);
            if ch as u32 == quote as u32 {
                quote = 0;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = ch as u8;
                cur.push(ch);
            }
            '(' | '[' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' => {
                depth -= 1;
                cur.push(ch);
            }
            c if c.is_whitespace() && depth <= 0 => {
                if !cur.is_empty() {
                    out.push(core::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------------
// @supports / CSS.supports() — honest feature queries
// ---------------------------------------------------------------------
//
// The answer is based on what this engine actually consumes:
// the property arms in layout.rs `apply_declaration`, the
// shorthands expanded by `expand_declaration` above, the
// pseudo-classes/elements `make_pseudo` recognises (and layout
// generates content for), and the value forms those code paths
// parse (lengths via `eval_length`, colours via `Color::parse`,
// gradients, transforms, ...). A property that is merely stored
// in the cascade but never affects layout/paint (e.g.
// `text-transform`, `cursor`, `outline-*`, `justify-self`,
// `container-type`) answers false, as do unknown properties,
// unknown keywords/functions, and malformed values. When a new
// property starts being consumed, add it here in the same change.
//
// Deliberate approximations, all in the "false unless sure"
// direction except where noted: value grammars are checked per
// property category (keyword set / length / colour / number /
// token soup for shorthands), not full CSS grammar; `var(--x)`
// in a value of a known property answers true (valid at parse
// time, substitution decides later — same as browsers).

/// Balanced parentheses/brackets and closed quotes?
fn sup_balanced(s: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: u8 = 0;
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote == 0 {
            escaped = true;
            continue;
        }
        if quote != 0 {
            if ch as u32 == quote as u32 {
                quote = 0;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = ch as u8,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0 && quote == 0
}

/// A length/percentage token the length evaluator accepts, with
/// a unit (unitless non-zero is not a length in CSS, even though
/// the layout evaluator tolerates it). `calc()`/`min()`/`max()`/
/// `clamp()` go through the real evaluator.
fn sup_is_length(tok: &str) -> bool {
    let t = tok.trim();
    let low = t.to_ascii_lowercase();
    if low.starts_with("calc(") || low.starts_with("min(")
        || low.starts_with("max(") || low.starts_with("clamp(")
    {
        if !sup_balanced(t) || !t.ends_with(')') {
            return false;
        }
        let ctx = LengthCtx {
            percent_basis: 100.0,
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_width: 1024.0,
            viewport_height: 768.0,
        };
        return eval_length(t, &ctx).is_some();
    }
    match parse_length_token(t) {
        Some((num, unit)) => {
            if unit.is_empty() {
                num == 0.0
            } else {
                matches!(
                    unit.as_str(),
                    "px" | "em" | "rem" | "%" | "vw" | "vh" | "vmin" | "vmax"
                        | "svw" | "lvw" | "dvw" | "svh" | "lvh" | "dvh"
                        | "pt" | "pc" | "cm" | "mm" | "in" | "q" | "ch" | "ex"
                )
            }
        }
        None => false,
    }
}

fn sup_is_number(tok: &str) -> bool {
    tok.trim().parse::<f32>().is_ok()
}

fn sup_is_integer(tok: &str) -> bool {
    tok.trim().parse::<i64>().is_ok()
}

fn sup_is_color(tok: &str) -> bool {
    let t = tok.trim();
    t.eq_ignore_ascii_case("currentcolor") || Color::parse(t).is_some()
}

/// Every whitespace token of `value` is in `words` (1..=max).
fn sup_keywords(value: &str, words: &[&str], max: usize) -> bool {
    let toks = split_value_tokens(value);
    !toks.is_empty()
        && toks.len() <= max
        && toks.iter().all(|t| {
            let low = t.to_ascii_lowercase();
            words.iter().any(|w| *w == low)
        })
}

/// 1..=max length tokens, optionally also allowing keywords.
fn sup_lengths(value: &str, max: usize, words: &[&str]) -> bool {
    let toks = split_value_tokens(value);
    !toks.is_empty()
        && toks.len() <= max
        && toks.iter().all(|t| {
            sup_is_length(t)
                || words.iter().any(|w| *w == t.to_ascii_lowercase())
        })
}

fn sup_is_image(tok: &str) -> bool {
    let t = tok.trim();
    let low = t.to_ascii_lowercase();
    if low == "none" {
        return true;
    }
    if !sup_balanced(t) || !t.ends_with(')') {
        return false;
    }
    if low.starts_with("url(") {
        return t.len() > 5;
    }
    // Gradients layout parses (parse_linear/radial/conic_gradient)
    // plus image-set/cross-fade. Require at least one colour stop
    // so `linear-gradient(foo)` is not claimed.
    let gradient = [
        "linear-gradient(", "repeating-linear-gradient(",
        "radial-gradient(", "repeating-radial-gradient(",
        "conic-gradient(", "repeating-conic-gradient(",
    ]
    .iter()
    .any(|p| low.starts_with(p));
    if gradient {
        return split_value_tokens(t).iter().any(|tok| {
            split_top_level(tok, ',')
                .iter()
                .any(|part| sup_is_color(part.trim().trim_end_matches(')')))
        }) || Color::parse(&low).is_some()
            || low.split(|c: char| c == ',' || c.is_whitespace())
                .any(|part| sup_is_color(part.trim_matches(|c| c == '(' || c == ')')));
    }
    low.starts_with("image-set(")
        || low.starts_with("-webkit-image-set(")
        || low.starts_with("cross-fade(")
}

/// `selector(...)` argument: does the selector engine understand
/// it? Unknown pseudo-classes/elements never match here, so a
/// selector using one is not supported. Generated-content
/// pseudo-elements layout actually produces (::before/::after/
/// ::first-line/::first-letter/::marker/::placeholder) count;
/// ::selection/::backdrop are parsed but never generated.
fn sup_selector_supported(sel: &str) -> bool {
    let sel = sel.trim();
    if sel.is_empty() || !sup_balanced(sel) {
        return false;
    }
    // A selector list is supported only if every member is.
    for part in split_top_level(sel, ',') {
        let Some(parsed) = parse_selector(part.trim()) else {
            return false;
        };
        for comp in &parsed.compounds {
            for pseudo in &comp.pseudos {
                let ok = match pseudo {
                    Pseudo::Unknown(_) => false,
                    Pseudo::PseudoElement(name) => matches!(
                        name.as_str(),
                        "before" | "after" | "first-line" | "first-letter"
                            | "marker" | "placeholder"
                    ),
                    Pseudo::Not(sels) | Pseudo::Is(sels) | Pseudo::Where(sels) => {
                        !sels.is_empty()
                            && sels.iter().all(|s| {
                                s.compounds.iter().all(|c| {
                                    c.pseudos.iter().all(|p| {
                                        !matches!(p, Pseudo::Unknown(_))
                                    })
                                })
                            })
                    }
                    Pseudo::Has(sels) => {
                        !sels.is_empty()
                            && sels.iter().all(|(_, s)| {
                                s.compounds.iter().all(|c| {
                                    c.pseudos.iter().all(|p| {
                                        !matches!(p, Pseudo::Unknown(_))
                                    })
                                })
                            })
                    }
                    Pseudo::Lang(ranges) => !ranges.is_empty(),
                    Pseudo::Dir(d) => d == "ltr" || d == "rtl",
                    _ => true,
                };
                if !ok {
                    return false;
                }
            }
        }
    }
    true
}

/// Does the engine support declaration `property: value`?
/// Backs `CSS.supports(property, value)` and the declaration
/// form inside `@supports (...)` / `CSS.supports("(prop: value)")`.
pub fn supports_declaration(property: &str, value: &str) -> bool {
    let prop = property.trim().to_ascii_lowercase();
    let mut val = value.trim();
    // A trailing !important is not part of the value grammar.
    let vlow_full = val.to_ascii_lowercase();
    if vlow_full.ends_with("!important") {
        val = val[..val.len() - "!important".len()].trim();
    } else if vlow_full.ends_with("! important") {
        val = val[..val.len() - "! important".len()].trim();
    }
    if prop.is_empty() || val.is_empty() || !sup_balanced(val) {
        // Custom properties may have an empty value.
        if !(prop.starts_with("--") && sup_balanced(val)) {
            return false;
        }
    }
    // Custom properties: any balanced value is stored and
    // substituted by var(); the name must be a valid --ident.
    if let Some(rest) = prop.strip_prefix("--") {
        return !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    }
    if !prop.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        || prop.starts_with(|c: char| c.is_ascii_digit())
    {
        return false;
    }
    let low = val.to_ascii_lowercase();
    // CSS-wide keywords are honoured for the stored properties
    // (inherit/initial/unset/revert handling in apply_declaration);
    // they do not make an unknown property known, so this is
    // checked after the known-property match below via `known`.
    let css_wide = matches!(low.as_str(), "inherit" | "initial" | "unset" | "revert");
    let has_var = low.contains("var(--");
    let toks = split_value_tokens(val);
    let one = toks.len() == 1;
    let known_value = match prop.as_str() {
        // --- keyword-valued properties (layout match arms) ---
        "display" => sup_keywords(
            val,
            &[
                "none", "block", "inline", "inline-block", "flex",
                "inline-flex", "grid", "inline-grid", "table",
                "inline-table", "table-cell", "table-row",
                "table-caption", "table-row-group", "table-header-group",
                "table-footer-group", "table-column",
                "table-column-group", "contents", "list-item",
                "flow-root", "-webkit-box", "-webkit-inline-box",
            ],
            2,
        ),
        "position" => sup_keywords(
            val, &["static", "relative", "absolute", "fixed", "sticky"], 1),
        "visibility" => sup_keywords(val, &["visible", "hidden", "collapse"], 1),
        "float" => sup_keywords(
            val,
            &["none", "left", "right", "inline-start", "inline-end",
              "block-start", "block-end"],
            1,
        ),
        "clear" => sup_keywords(
            val,
            &["none", "left", "right", "both", "inline-start",
              "inline-end"],
            1,
        ),
        "box-sizing" => sup_keywords(val, &["content-box", "border-box"], 1),
        "overflow" | "overflow-x" | "overflow-y" => sup_keywords(
            val, &["visible", "hidden", "scroll", "auto", "clip"], 2),
        "flex-direction" => sup_keywords(
            val, &["row", "row-reverse", "column", "column-reverse"], 1),
        "flex-wrap" => sup_keywords(
            val, &["nowrap", "wrap", "wrap-reverse", "balance"], 1),
        "flex-flow" | "-webkit-flex-flow" => sup_keywords(
            val,
            &["row", "row-reverse", "column", "column-reverse",
              "nowrap", "wrap", "wrap-reverse", "balance"],
            2,
        ),
        "justify-content" | "align-content" => {
            // parse_justify: safe/unsafe prefix + alignment keyword.
            let body = low.strip_prefix("safe ")
                .or_else(|| low.strip_prefix("unsafe "))
                .unwrap_or(low.as_str());
            matches!(
                body,
                "normal" | "flex-start" | "flex-end" | "start" | "end"
                    | "center" | "space-between" | "space-around"
                    | "space-evenly" | "stretch" | "baseline"
                    | "first baseline" | "last baseline" | "left" | "right"
            )
        }
        "align-items" | "align-self" | "justify-items" | "justify-self" => {
            let body = low.strip_prefix("safe ")
                .or_else(|| low.strip_prefix("unsafe "))
                .unwrap_or(low.as_str());
            matches!(
                body,
                "normal" | "stretch" | "flex-start" | "flex-end"
                    | "start" | "end" | "self-start" | "self-end"
                    | "center" | "baseline" | "first baseline"
                    | "last baseline" | "auto"
            )
        }
        "place-items" | "place-content" | "place-self" => {
            // Shorthand expands to align + justify, both consumed.
            toks.len() <= 4
                && toks.iter().all(|t| {
                    matches!(
                        t.to_ascii_lowercase().as_str(),
                        "normal" | "stretch" | "flex-start" | "flex-end"
                            | "start" | "end" | "self-start" | "self-end"
                            | "center" | "baseline" | "first" | "last"
                            | "space-between" | "space-around"
                            | "space-evenly" | "safe" | "unsafe" | "auto"
                            | "left" | "right"
                    )
                })
        }
        "text-align" | "text-align-last" => sup_keywords(
            val,
            &["left", "right", "center", "justify", "start", "end",
              "auto", "-webkit-center"],
            1,
        ),
        "white-space" => sup_keywords(
            val,
            &["normal", "nowrap", "pre", "pre-wrap", "pre-line",
              "break-spaces"],
            1,
        ),
        "font-style" => {
            sup_keywords(val, &["normal", "italic", "oblique"], 1)
                || (toks.len() == 2
                    && toks[0].eq_ignore_ascii_case("oblique"))
        }
        "font-weight" => {
            sup_keywords(val, &["normal", "bold", "bolder", "lighter"], 1)
                || (one && sup_is_number(val)
                    && val.parse::<f32>().map(|n| (1.0..=1000.0).contains(&n)).unwrap_or(false))
        }
        "writing-mode" => sup_keywords(
            val,
            &["horizontal-tb", "vertical-rl", "vertical-lr",
              "sideways-rl", "sideways-lr", "tb-rl", "tb-lr"],
            1,
        ),
        "direction" => sup_keywords(val, &["ltr", "rtl"], 1),
        "text-orientation" => sup_keywords(
            val, &["mixed", "upright"], 1),
        "unicode-bidi" => sup_keywords(
            val,
            &["normal", "embed", "bidi-override"],
            1,
        ),
        "border-collapse" => sup_keywords(val, &["separate", "collapse"], 1),
        "caption-side" => sup_keywords(val, &["top", "bottom"], 1),
        "table-layout" => sup_keywords(val, &["auto", "fixed"], 1),
        "object-fit" => sup_keywords(
            val, &["fill", "contain", "cover", "none", "scale-down"], 1),
        "list-style-position" => sup_keywords(val, &["inside", "outside"], 1),
        "column-fill" => sup_keywords(val, &["balance", "auto"], 1),
        "column-span" => sup_keywords(val, &["none", "all"], 1),
        "break-inside" | "page-break-inside" => sup_keywords(
            val, &["auto", "avoid", "avoid-page", "avoid-column"], 1),
        "break-before" | "break-after" | "page-break-before"
        | "page-break-after" => sup_keywords(
            val,
            &["auto", "avoid", "always", "all", "page", "left",
              "right", "recto", "verso", "column", "avoid-page",
              "avoid-column"],
            1,
        ),
        "text-overflow" => sup_keywords(val, &["clip", "ellipsis"], 1),
        "overflow-wrap" | "word-wrap" => sup_keywords(
            val, &["normal", "break-word", "anywhere"], 1),
        "word-break" => sup_keywords(
            val, &["normal", "break-all", "keep-all", "break-word"], 1),
        "background-repeat" => sup_keywords(
            val,
            &["repeat", "repeat-x", "repeat-y", "no-repeat", "space",
              "round"],
            2,
        ),
        "background-attachment" => sup_keywords(
            val, &["scroll", "fixed", "local"], 1),
        "background-clip" | "background-origin" => sup_keywords(
            val, &["border-box", "padding-box", "content-box", "text"], 1),
        "-webkit-box-orient" => sup_keywords(
            val, &["horizontal", "vertical", "inline-axis", "block-axis"], 1),
        "-webkit-box-direction" => sup_keywords(val, &["normal", "reverse"], 1),
        "-webkit-box-pack" => sup_keywords(
            val, &["start", "end", "center", "justify"], 1),
        "-webkit-box-align" => sup_keywords(
            val, &["start", "end", "center", "baseline", "stretch"], 1),
        // --- length-valued properties ---
        "width" | "height" | "min-width" | "min-height" | "max-width"
        | "max-height" | "inline-size" | "block-size"
        | "min-inline-size" | "max-inline-size" | "min-block-size"
        | "max-block-size" | "flex-basis" => {
            sup_lengths(
                val, 1,
                &["auto", "none", "max-content", "min-content",
                  "fit-content", "stretch", "content"],
            ) || (low.starts_with("fit-content(") && val.ends_with(')'))
        }
        "top" | "right" | "bottom" | "left" | "inset-inline-start"
        | "inset-inline-end" | "inset-block-start" | "inset-block-end" => {
            sup_lengths(val, 1, &["auto"])
        }
        "inset" | "inset-inline" | "inset-block" => {
            sup_lengths(val, 4, &["auto"])
        }
        "margin" | "margin-inline" | "margin-block" => {
            sup_lengths(val, 4, &["auto"])
        }
        "padding" | "padding-inline" | "padding-block" => {
            sup_lengths(val, 4, &[])
        }
        "gap" | "grid-gap" => sup_lengths(val, 2, &["normal"]),
        "row-gap" | "column-gap" | "grid-row-gap" | "grid-column-gap" => sup_lengths(val, 1, &["normal"]),
        "column-width" => sup_lengths(val, 1, &["auto"]),
        "letter-spacing" => sup_lengths(val, 1, &["normal"]),
        "border-spacing" => sup_lengths(val, 2, &[]),
        "text-indent" => {
            // Length, optionally with hanging/each-line (parsed
            // but not modelled — still a valid declaration the
            // engine applies the length from).
            toks.iter().any(|t| sup_is_length(t))
                && toks.iter().all(|t| {
                    sup_is_length(t)
                        || matches!(t.to_ascii_lowercase().as_str(),
                                    "hanging" | "each-line")
                })
        }
        "vertical-align" => {
            sup_keywords(
                val,
                &["baseline", "sub", "super", "top", "text-top",
                  "middle", "bottom", "text-bottom"],
                1,
            ) || sup_lengths(val, 1, &[])
        }
        "font-size" => {
            sup_lengths(val, 1, &[])
                || sup_keywords(
                    val,
                    &["xx-small", "x-small", "small", "medium", "large",
                      "x-large", "xx-large", "xxx-large", "larger",
                      "smaller"],
                    1,
                )
        }
        "line-height" => {
            sup_lengths(val, 1, &["normal"])
                || (one && sup_is_number(val))
        }
        "border-radius" => {
            // 1-4 lengths, optional / 1-4 lengths (first radius
            // is what layout stores).
            let parts: Vec<&str> = val.split('/').collect();
            parts.len() <= 2
                && parts.iter().all(|p| sup_lengths(p.trim(), 4, &[]))
        }
        // --- border longhands (physical + logical) ---
        _ if is_border_longhand(&prop) => {
            if prop.ends_with("-width") {
                sup_lengths(val, 1, &["thin", "medium", "thick"])
            } else if prop.ends_with("-style") {
                sup_keywords(
                    val,
                    &["none", "hidden", "solid", "dashed", "dotted",
                      "double", "groove", "ridge", "inset", "outset"],
                    1,
                )
            } else {
                one && sup_is_color(val)
            }
        }
        "border-width" => sup_lengths(val, 4, &["thin", "medium", "thick"]),
        "border-style" => sup_keywords(
            val,
            &["none", "hidden", "solid", "dashed", "dotted", "double",
              "groove", "ridge", "inset", "outset"],
            4,
        ),
        "border-color" => {
            !toks.is_empty() && toks.len() <= 4
                && toks.iter().all(|t| sup_is_color(t))
        }
        // Border/column-rule shorthands: width/style/colour tokens.
        "border" | "border-top" | "border-right" | "border-bottom"
        | "border-left" | "border-inline" | "border-block"
        | "border-inline-start" | "border-inline-end"
        | "border-block-start" | "border-block-end" | "column-rule" => {
            !toks.is_empty()
                && toks.len() <= 3
                && toks.iter().all(|t| {
                    sup_is_length(t)
                        || sup_is_color(t)
                        || matches!(
                            t.to_ascii_lowercase().as_str(),
                            "none" | "hidden" | "solid" | "dashed"
                                | "dotted" | "double" | "groove" | "ridge"
                                | "inset" | "outset" | "thin" | "medium"
                                | "thick"
                        )
                })
        }
        "column-rule-width" => sup_lengths(val, 1, &["thin", "medium", "thick"]),
        "column-rule-style" => sup_keywords(
            val,
            &["none", "hidden", "solid", "dashed", "dotted", "double",
              "groove", "ridge", "inset", "outset"],
            1,
        ),
        "column-rule-color" => one && sup_is_color(val),
        // --- colour-valued ---
        "color" | "background-color" => one && sup_is_color(val),
        // --- numeric ---
        "opacity" => {
            one && (sup_is_number(val)
                || val.strip_suffix('%')
                    .map(|n| sup_is_number(n))
                    .unwrap_or(false))
        }
        "flex-grow" | "flex-shrink" | "-webkit-box-flex" => {
            one && sup_is_number(val)
                && val.parse::<f32>().map(|n| n >= 0.0).unwrap_or(false)
        }
        "order" | "z-index" => {
            sup_keywords(val, &["auto"], 1) || (one && sup_is_integer(val))
        }
        "column-count" => {
            sup_keywords(val, &["auto"], 1)
                || (one && sup_is_integer(val)
                    && val.parse::<i64>().map(|n| n > 0).unwrap_or(false))
        }
        "flex-line-count" => one && sup_is_integer(val),
        "aspect-ratio" => {
            let body = low.trim_start_matches("auto").trim()
                .trim_start_matches("&&").trim();
            if body.is_empty() {
                low == "auto"
            } else if let Some((a, b)) = body.split_once('/') {
                sup_is_number(a) && sup_is_number(b)
            } else {
                sup_is_number(body)
            }
        }
        // --- shorthands / token-soup properties layout parses ---
        "flex" | "-webkit-flex" => {
            if matches!(low.as_str(), "none" | "auto" | "initial") {
                true
            } else {
                !toks.is_empty() && toks.len() <= 3
                    && toks.iter().all(|t| {
                        sup_is_number(t) || sup_is_length(t)
                            || t.eq_ignore_ascii_case("content")
                            || t.eq_ignore_ascii_case("auto")
                    })
            }
        }
        "font" => {
            // Needs a size token (length/percentage/keyword,
            // optionally size/line-height) — layout extracts
            // style/weight/size/family from that shape.
            toks.iter().any(|t| {
                let size = t.split('/').next().unwrap_or(t);
                sup_is_length(size)
                    || matches!(
                        size.to_ascii_lowercase().as_str(),
                        "xx-small" | "x-small" | "small" | "medium"
                            | "large" | "x-large" | "xx-large"
                            | "xxx-large"
                    )
            })
        }
        "font-family" => {
            // Family names / quoted strings, comma list.
            !val.is_empty()
                && val.chars().all(|c| {
                    c.is_alphanumeric() || " -_,'\"".contains(c)
                })
        }
        "background" => {
            // Comma layers of colour/image/position/size/repeat/
            // attachment/box tokens (parse_background_shorthand).
            split_top_level(val, ',').iter().all(|layer| {
                let layer = layer.trim();
                !layer.is_empty()
                    && split_value_tokens(layer).iter().all(|tok| {
                        // position/size pair: center/cover etc.
                        let pieces: Vec<&str> = if tok.contains('(') {
                            { let mut v = Vec::new(); v.push(tok.as_str()); v }
                        } else {
                            tok.split('/').collect()
                        };
                        pieces.iter().all(|p| {
                            sup_is_color(p)
                                || sup_is_image(p)
                                || sup_is_length(p)
                                || matches!(
                                    p.to_ascii_lowercase().as_str(),
                                    "left" | "right" | "top" | "bottom"
                                        | "center" | "cover" | "contain"
                                        | "auto" | "repeat" | "repeat-x"
                                        | "repeat-y" | "no-repeat"
                                        | "space" | "round" | "scroll"
                                        | "fixed" | "local" | "border-box"
                                        | "padding-box" | "content-box"
                                        | "text" | "none"
                                )
                        })
                    })
            })
        }
        "background-image" => {
            split_top_level(val, ',')
                .iter()
                .all(|part| sup_is_image(part.trim()))
        }
        "background-size" => {
            split_top_level(val, ',').iter().all(|part| {
                sup_keywords(part.trim(), &["cover", "contain"], 1)
                    || sup_lengths(part.trim(), 2, &["auto"])
            })
        }
        "background-position" | "background-position-x"
        | "background-position-y" => {
            split_top_level(val, ',').iter().all(|part| {
                let part = part.trim();
                !part.is_empty()
                    && split_value_tokens(part).iter().all(|t| {
                        sup_is_length(t)
                            || matches!(
                                t.to_ascii_lowercase().as_str(),
                                "left" | "right" | "top" | "bottom"
                                    | "center"
                            )
                    })
            })
        }
        "columns" => {
            !toks.is_empty() && toks.len() <= 2
                && toks.iter().all(|t| {
                    sup_is_length(t)
                        || (sup_is_integer(t)
                            && t.parse::<i64>().map(|n| n > 0).unwrap_or(false))
                        || t.eq_ignore_ascii_case("auto")
                })
        }
        "list-style" => {
            !toks.is_empty()
                && toks.iter().all(|t| {
                    // type keyword / string / position; a url()
                    // image is parsed but not painted, so a
                    // declaration relying on it is not claimed.
                    !t.to_ascii_lowercase().starts_with("url(")
                        && (t.starts_with('"') || t.starts_with('\'')
                            || t.chars().all(|c| {
                                c.is_ascii_alphanumeric() || c == '-' || c == '_'
                            }))
                })
        }
        "list-style-type" => {
            // Keyword, counter-style name, string, or none —
            // layout renders the common types and named counters.
            one && (val.starts_with('"') || val.starts_with('\'')
                || val.chars().all(|c| {
                    c.is_ascii_alphanumeric() || c == '-' || c == '_'
                }))
        }
        "text-decoration" | "text-decoration-line" => {
            sup_keywords(
                val,
                &["none", "underline", "overline", "line-through",
                  "blink"],
                4,
            )
        }
        "content" => {
            // Strings, attr(), counter(s)(), open/close-quote,
            // none/normal — generated content in layout.
            !toks.is_empty()
                && toks.iter().all(|t| {
                    let l = t.to_ascii_lowercase();
                    t.starts_with('"') || t.starts_with('\'')
                        || matches!(l.as_str(),
                                    "none" | "normal" | "open-quote"
                                        | "close-quote" | "no-open-quote"
                                        | "no-close-quote")
                        || ((l.starts_with("attr(")
                            || l.starts_with("counter(")
                            || l.starts_with("counters("))
                            && t.ends_with(')'))
                })
        }
        "counter-reset" | "counter-increment" | "counter-set" => {
            low == "none"
                || (!toks.is_empty()
                    && toks.iter().all(|t| {
                        sup_is_integer(t)
                            || t.chars().all(|c| {
                                c.is_ascii_alphanumeric() || c == '-' || c == '_'
                            })
                    }))
        }
        "quotes" => {
            low == "none" || low == "auto"
                || (!toks.is_empty()
                    && toks.iter().all(|t| {
                        t.starts_with('"') || t.starts_with('\'')
                    }))
        }
        "clip" => {
            low == "auto"
                || (low.starts_with("rect(") && val.ends_with(')'))
        }
        "grid-template-columns" | "grid-template-rows"
        | "grid-auto-columns" | "grid-auto-rows" => {
            // Track list: lengths, fr, %, minmax(), repeat(),
            // auto/min/max-content, line names. `subgrid` and
            // `masonry` are not implemented.
            low == "none"
                || (!toks.is_empty()
                    && toks.iter().all(|t| {
                        let l = t.to_ascii_lowercase();
                        sup_is_length(t)
                            || l.ends_with("fr")
                                && sup_is_number(&l[..l.len() - 2])
                            || matches!(l.as_str(),
                                        "auto" | "min-content"
                                            | "max-content")
                            || ((l.starts_with("minmax(")
                                || l.starts_with("repeat(")
                                || l.starts_with("fit-content("))
                                && t.ends_with(')'))
                            || (t.starts_with('[') && t.ends_with(']'))
                    }))
        }
        "grid-template-areas" => {
            low == "none"
                || (!toks.is_empty()
                    && toks.iter().all(|t| t.starts_with('"') || t.starts_with('\'')))
        }
        "grid-auto-flow" => {
            sup_keywords(val, &["row", "column", "dense"], 2)
        }
        "grid-lanes-direction" => {
            sup_keywords(val, &["row", "column", "fill-reverse",
                                "fill-normal", "track-reverse",
                                "track-normal"], 3)
        }
        "grid-lanes-pack" => {
            sup_keywords(val, &["normal", "dense"], 1)
        }
        "fit-tolerance" => {
            matches!(low.as_str(), "normal" | "infinite")
                || sup_lengths(val, 1, &[])
        }
        "grid-column" | "grid-column-start" | "grid-column-end"
        | "grid-row" | "grid-row-start" | "grid-row-end"
        | "grid-area" => {
            // Line number / span / name / auto, slash-separated.
            !toks.is_empty() && toks.len() <= 10
                && toks.iter().all(|t| {
                    sup_is_integer(t)
                        || t == "/"
                        || t.chars().all(|c| {
                            c.is_ascii_alphanumeric() || c == '-' || c == '_'
                        })
                })
        }
        "transform" => {
            // Functions parse_transform handles; 3D functions
            // (rotateX, translateZ, perspective, matrix3d, ...)
            // are not modelled.
            low == "none"
                || (!toks.is_empty()
                    && toks.iter().all(|t| {
                        let l = t.to_ascii_lowercase();
                        t.ends_with(')')
                            && [
                                "translate(", "translatex(", "translatey(",
                                "scale(", "scalex(", "scaley(",
                                "rotate(", "matrix(",
                            ]
                            .iter()
                            .any(|p| l.starts_with(p))
                    }))
        }
        "rotate" => {
            low == "none"
                || (one && (val.ends_with("deg") || val.ends_with("rad")
                    || val.ends_with("turn") || val.ends_with("grad")
                    || sup_is_number(val)))
        }
        "transform-origin" => {
            !toks.is_empty() && toks.len() <= 3
                && toks.iter().all(|t| {
                    sup_is_length(t)
                        || matches!(
                            t.to_ascii_lowercase().as_str(),
                            "left" | "right" | "top" | "bottom" | "center"
                        )
                })
        }
        "box-shadow" => {
            // First shadow is painted (parse_shadow); multiple
            // shadows parse but only the first is drawn, so a
            // multi-shadow value is still a supported declaration
            // shape — claim it, the approximation is in paint.
            low == "none"
                || split_top_level(val, ',').iter().all(|shadow| {
                    let stoks = split_value_tokens(shadow.trim());
                    let lengths = stoks.iter()
                        .filter(|t| sup_is_length(t)).count();
                    lengths >= 2
                        && stoks.iter().all(|t| {
                            sup_is_length(t)
                                || sup_is_color(t)
                                || t.eq_ignore_ascii_case("inset")
                        })
                })
        }
        // SVG presentation properties consumed for SVG subtrees
        // (SvgNode styles in layout/render).
        "fill" | "stroke" | "stop-color" => {
            one && (sup_is_color(val) || low == "none"
                || low.starts_with("url("))
        }
        "fill-opacity" | "stroke-opacity" | "stop-opacity" => {
            one && sup_is_number(val)
        }
        "stroke-width" => sup_lengths(val, 1, &[]),
        "text-anchor" => sup_keywords(val, &["start", "middle", "end"], 1),
        // Margin/padding longhands (physical + logical).
        _ if is_box_longhand(&prop) => {
            if prop.starts_with("margin") {
                sup_lengths(val, 1, &["auto"])
            } else {
                sup_lengths(val, 1, &[])
            }
        }
        _ => {
            // Unknown or stored-but-never-consumed property.
            // CSS-wide keywords / var() do not rescue it.
            return false;
        }
    };
    if css_wide {
        return true;
    }
    if has_var {
        // Known property, value pending substitution.
        return true;
    }
    known_value
}

fn is_border_longhand(prop: &str) -> bool {
    let Some(rest) = prop.strip_prefix("border-") else {
        return false;
    };
    let Some((side, kind)) = rest.rsplit_once('-') else {
        return false;
    };
    matches!(
        side,
        "top" | "right" | "bottom" | "left" | "inline-start"
            | "inline-end" | "block-start" | "block-end"
    ) && matches!(kind, "width" | "style" | "color")
}

fn is_box_longhand(prop: &str) -> bool {
    matches!(
        prop,
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left"
            | "margin-inline-start" | "margin-inline-end"
            | "margin-block-start" | "margin-block-end"
            | "padding-top" | "padding-right" | "padding-bottom"
            | "padding-left" | "padding-inline-start"
            | "padding-inline-end" | "padding-block-start"
            | "padding-block-end"
    )
}

/// Evaluate a `<supports-condition>`: the text after `@supports`
/// or the single-string form `CSS.supports(conditionText)`.
/// Grammar: `not <cond>`, `<cond> and/or <cond>`, parenthesised
/// declarations `(prop: value)`, `selector(...)`, and general
/// enclosed `font-tech(...)` / `font-format(...)` (false — no
/// such support). Malformed input is false.
pub fn supports_condition(text: &str) -> bool {
    let text = strip_comments(text);
    let mut parser = SupportsParser { s: &text, i: 0 };
    let result = parser.parse_condition();
    parser.skip_ws();
    // Trailing garbage makes the whole condition malformed.
    result.unwrap_or(false) && parser.i >= parser.s.len()
}

struct SupportsParser<'a> {
    s: &'a str,
    i: usize,
}

impl SupportsParser<'_> {
    fn skip_ws(&mut self) {
        while self.i < self.s.len()
            && self.s.as_bytes()[self.i].is_ascii_whitespace()
        {
            self.i += 1;
        }
    }

    fn peek_word(&self) -> String {
        let rest = &self.s[self.i..];
        rest.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect::<String>()
            .to_ascii_lowercase()
    }

    fn eat_word(&mut self, word: &str) -> bool {
        self.skip_ws();
        if self.peek_word() == word {
            // Word boundary: next char is not an ident char.
            let after = self.i + word.len();
            if after >= self.s.len()
                || !matches!(self.s.as_bytes()[after],
                             b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9'
                                 | b'-' | b'_')
            {
                self.i = after;
                return true;
            }
        }
        false
    }

    /// condition := [not] term ( (and|or) term )*  — mixing and/or
    /// without parentheses is invalid per spec; be lenient and
    /// evaluate left to right only when the operator is uniform,
    /// otherwise malformed.
    fn parse_condition(&mut self) -> Option<bool> {
        self.skip_ws();
        if self.eat_word("not") {
            let inner = self.parse_term()?;
            // `not A and B` is invalid; a following operator
            // makes it malformed rather than silently regrouped.
            self.skip_ws();
            let w = self.peek_word();
            if w == "and" || w == "or" {
                return None;
            }
            return Some(!inner);
        }
        let mut result = self.parse_term()?;
        let mut op: Option<bool> = None; // true = and, false = or
        loop {
            self.skip_ws();
            let is_and = if self.peek_word() == "and" {
                self.eat_word("and");
                true
            } else if self.peek_word() == "or" {
                self.eat_word("or");
                false
            } else {
                break;
            };
            match op {
                None => op = Some(is_and),
                Some(prev) if prev != is_and => return None,
                _ => {}
            }
            let term = self.parse_term()?;
            result = if is_and { result && term } else { result || term };
        }
        Some(result)
    }

    fn parse_term(&mut self) -> Option<bool> {
        self.skip_ws();
        let rest = &self.s[self.i..];
        if rest.is_empty() {
            return None;
        }
        // Functional forms: selector(...), font-tech(...),
        // font-format(...), and any other ident(...) general
        // enclosed (unsupported function => false, but it must
        // still parse as a term so `not foo(x)` works).
        let word = self.peek_word();
        if !word.is_empty() && word != "not" && word != "and" && word != "or" {
            let after = self.i + word.len();
            if self.s[after..].starts_with('(') {
                let inner = self.take_parens(after)?;
                return Some(match word.as_str() {
                    "selector" => sup_selector_supported(&inner),
                    _ => false,
                });
            }
            // A bare ident is not a valid supports term.
            return None;
        }
        if rest.starts_with('(') {
            let inner = self.take_parens(self.i)?;
            let inner = inner.trim();
            // Parenthesised condition, or a declaration
            // `prop: value`. A declaration has a top-level ':'
            // whose left side is a single property ident.
            if let Some(colon) = top_level_colon(inner) {
                let prop = inner[..colon].trim();
                if !prop.is_empty()
                    && prop.chars().all(|c| {
                        c.is_ascii_alphanumeric() || c == '-' || c == '_'
                    })
                {
                    return Some(supports_declaration(
                        prop,
                        inner[colon + 1..].trim(),
                    ));
                }
            }
            // Nested condition: `(not (...))`, `((a: b) and (c: d))`.
            let mut sub = SupportsParser { s: inner, i: 0 };
            let result = sub.parse_condition()?;
            sub.skip_ws();
            if sub.i < sub.s.len() {
                return None;
            }
            return Some(result);
        }
        None
    }

    /// Consume `(...)` starting at byte `open`; return inner text.
    fn take_parens(&mut self, open: usize) -> Option<String> {
        debug_assert_eq!(self.s.as_bytes()[open], b'(');
        let mut depth = 0i32;
        let mut quote: u8 = 0;
        let mut i = open;
        let b = self.s.as_bytes();
        while i < b.len() {
            let c = b[i];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'(' {
                depth += 1;
            } else if c == b')' {
                depth -= 1;
                if depth == 0 {
                    let inner = String::from(&self.s[open + 1..i]);
                    self.i = i + 1;
                    return Some(inner);
                }
            }
            i += 1;
        }
        None
    }
}

/// Byte index of the first ':' at paren/bracket depth 0.
fn top_level_colon(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote: u8 = 0;
    for (idx, ch) in s.char_indices() {
        if quote != 0 {
            if ch as u32 == quote as u32 {
                quote = 0;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = ch as u8,
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ':' if depth <= 0 => return Some(idx),
            _ => {}
        }
    }
    None
}

/// Parse a stylesheet. Error recovery: unknown at-rules and
/// malformed rules/declarations are skipped, never discarding the
/// whole sheet. `@media` is evaluated against the viewport given
/// to [`parse_viewport`] (1024x768 for plain [`parse`]);
/// `@supports` blocks are entered only when
/// [`supports_condition`] says the engine implements the
/// condition; `@layer`, `@container` and `@scope` are not
/// implemented and are skipped whole, as are `@keyframes`,
/// `@font-face`, `@page` etc.
pub fn parse(input: &str) -> Result<Stylesheet, BrowserError> {
    parse_viewport(input, 1024.0, 768.0)
}

pub fn parse_viewport(input: &str, vw: f32, vh: f32) -> Result<Stylesheet, BrowserError> {
    // XHTML style blocks wrap CSS in CDATA; legacy HTML uses
    // <!-- --> (CDO/CDC tokens, ignored at the top level).
    // An HTML comment inside a style block (XHTML refs use
    // them between rules) is not CSS: drop it whole, unless
    // it wraps the whole sheet (legacy <!-- ... -->), in
    // which case only the markers go.
    let mut no_comments = String::with_capacity(input.len());
    {
        let mut rest = input;
        while let Some(start) = rest.find("<!--") {
            no_comments.push_str(&rest[..start]);
            let after = &rest[start + 4..];
            match after.find("-->") {
                Some(end) => {
                    let inner = &after[..end];
                    if inner.contains('{') {
                        no_comments.push_str(inner);
                    }
                    no_comments.push(' ');
                    rest = &after[end + 3..];
                }
                None => {
                    rest = after;
                    break;
                }
            }
        }
        no_comments.push_str(rest);
    }
    let cleaned = no_comments
        .replace("<![CDATA[", " ")
        .replace("]]>", " ");
    let text = strip_comments(&cleaned);
    let mut sheet = Stylesheet { rules: Vec::new(), vars: Vec::new() };
    parse_rule_list(&text, vw, vh, &mut sheet);
    // Collect :root custom properties.
    for rule in &sheet.rules {
        let is_root = rule.selectors.iter().any(|s| {
            s.compounds.len() == 1
                && s.compounds[0].pseudos.iter().any(|p| matches!(p, Pseudo::Root))
        });
        if is_root {
            for d in &rule.declarations {
                if d.property.starts_with("--") {
                    sheet.vars.push((d.property.clone(), value_to_string(&d.value)));
                }
            }
        }
    }
    Ok(sheet)
}

fn parse_rule_list(text: &str, vw: f32, vh: f32, sheet: &mut Stylesheet) {
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        // Skip whitespace and stray semicolons/braces.
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b';' || b[i] == b'}') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        // Prelude up to { or ; at depth 0.
        let start = i;
        let mut depth = 0i32;
        let mut quote: u8 = 0;
        while i < b.len() {
            let c = b[i];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'(' || c == b'[' {
                depth += 1;
            } else if c == b')' || c == b']' {
                depth -= 1;
            } else if depth <= 0 && (c == b'{' || c == b';') {
                break;
            }
            i += 1;
        }
        let prelude = text[start..i].trim();
        if i >= b.len() {
            break;
        }
        if b[i] == b';' {
            i += 1;
            continue; // @import/@charset — not fetched here.
        }
        // b[i] == '{': find matching close.
        let block_start = i + 1;
        let mut d = 1i32;
        i += 1;
        let mut q: u8 = 0;
        while i < b.len() && d > 0 {
            let c = b[i];
            if q != 0 {
                if c == q {
                    q = 0;
                }
            } else if c == b'"' || c == b'\'' {
                q = c;
            } else if c == b'{' {
                d += 1;
            } else if c == b'}' {
                d -= 1;
                if d == 0 {
                    break;
                }
            }
            i += 1;
        }
        let block = &text[block_start..i.min(text.len())];
        if i < b.len() {
            i += 1; // consume }
        }
        if let Some(at) = prelude.strip_prefix('@') {
            let name: String = at.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
            let rest = at[name.len()..].trim();
            match name.to_ascii_lowercase().as_str() {
                "media" => {
                    if media_matches_str_vp(rest, vw, vh) {
                        parse_rule_list(block, vw, vh, sheet);
                    }
                }
                "supports" => {
                    if supports_condition(rest) {
                        parse_rule_list(block, vw, vh, sheet);
                    }
                }
                "layer" | "container" | "scope" => {
                    // Not implemented, so skipped whole — the
                    // way a browser without the feature treats
                    // an unknown at-rule — rather than entered
                    // as if the semantics held. None of the
                    // three has partial support to preserve:
                    // cascade-layer ordering is not tracked
                    // (rules carry no layer, and the cascade
                    // sorts by importance/inline/specificity/
                    // order only, so entering @layer would
                    // give layered rules unlayered precedence);
                    // `container-type`/`container-name` are
                    // never consumed and no container size or
                    // style is ever evaluated (CSS.supports
                    // already answers false for them); and no
                    // scoping root or limit is applied to
                    // selectors (`:scope` in querySelector is
                    // unrelated). The statement form
                    // (`@layer a, b;`) never reaches here: it
                    // ends at the `;` above. When one of these
                    // is implemented, enter it here in the
                    // same change that adds the semantics —
                    // and, for @container, flip the
                    // CSS.supports answer with it.
                }
                _ => {} // keyframes/font-face/page/… skipped.
            }
            continue;
        }
        if prelude.is_empty() {
            continue;
        }
        let selectors: Vec<Selector> = split_top_level(prelude, ',')
            .iter()
            .filter_map(|s| parse_selector(s.trim()))
            .collect();
        if selectors.is_empty() {
            continue;
        }
        // Nested rules (CSS nesting): declarations plus `&`/nested
        // selector blocks. Split the block: top-level declarations
        // are those before any nested `{`... handle simply: if the
        // block contains a top-level `{`, parse declarations from
        // the segments outside nested blocks and recurse into
        // nested blocks with `&` replaced by the parent prelude.
        let (decl_text, nested) = split_nested(block);
        let declarations = parse_declarations(&decl_text);
        if !declarations.is_empty() {
            sheet.rules.push(Rule { selectors, declarations });
        }
        for (sel, inner) in nested {
            let combined = if sel.contains('&') {
                sel.replace('&', prelude)
            } else {
                alloc::format!("{} {}", prelude, sel)
            };
            let synthetic = alloc::format!("{} {{ {} }}", combined, inner);
            parse_rule_list(&synthetic, vw, vh, sheet);
        }
    }
}

/// Split a rule block into (declaration text, [(nested selector,
/// nested block)]).
fn split_nested(block: &str) -> (String, Vec<(String, String)>) {
    let b = block.as_bytes();
    let mut decl = String::new();
    let mut nested = Vec::new();
    let mut i = 0usize;
    let mut seg_start = 0usize;
    let mut depth_paren = 0i32;
    let mut quote: u8 = 0;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'(' | b'[' => depth_paren += 1,
            b')' | b']' => depth_paren -= 1,
            b'{' if depth_paren <= 0 => {
                // Selector is the text since the last ';'.
                let seg = &block[seg_start..i];
                let (before, sel) = match seg.rfind(';') {
                    Some(p) => (&seg[..p + 1], seg[p + 1..].trim()),
                    None => ("", seg.trim()),
                };
                decl.push_str(before);
                // Find matching close.
                let inner_start = i + 1;
                let mut d = 1i32;
                i += 1;
                let mut q: u8 = 0;
                while i < b.len() && d > 0 {
                    let c2 = b[i];
                    if q != 0 {
                        if c2 == q {
                            q = 0;
                        }
                    } else if c2 == b'"' || c2 == b'\'' {
                        q = c2;
                    } else if c2 == b'{' {
                        d += 1;
                    } else if c2 == b'}' {
                        d -= 1;
                        if d == 0 {
                            break;
                        }
                    }
                    i += 1;
                }
                nested.push((String::from(sel), String::from(&block[inner_start..i.min(block.len())])));
                if i < b.len() {
                    i += 1;
                }
                seg_start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    decl.push_str(&block[seg_start..]);
    (decl, nested)
}

/// Parse a declaration block body (`a: b; c: d`) — also used for
/// inline `style=""`.
pub fn parse_declarations(text: &str) -> Vec<Declaration> {
    let mut out = Vec::new();
    for part in split_top_level(text, ';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        // Property/value split at the first top-level ':'.
        let mut depth = 0i32;
        let mut quote: u8 = 0;
        let mut colon: Option<usize> = None;
        for (idx, ch) in part.char_indices() {
            if quote != 0 {
                if ch as u32 == quote as u32 {
                    quote = 0;
                }
                continue;
            }
            match ch {
                '"' | '\'' => quote = ch as u8,
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                ':' if depth <= 0 => {
                    colon = Some(idx);
                    break;
                }
                _ => {}
            }
        }
        let Some(colon) = colon else { continue };
        let property = part[..colon].trim().to_ascii_lowercase();
        if property.is_empty()
            || !property.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        let mut value = part[colon + 1..].trim();
        let mut important = false;
        let lower = value.to_ascii_lowercase();
        if lower.ends_with("!important") {
            important = true;
            value = value[..value.len() - "!important".len()].trim();
        } else if lower.ends_with("! important") {
            important = true;
            value = value[..value.len() - "! important".len()].trim();
        }
        if value.is_empty() && !property.starts_with("--") {
            continue;
        }
        out.push(Declaration {
            property,
            value: Value::Keyword(String::from(value)),
            important,
        });
    }
    out
}

/// Parse one complex selector.
pub fn parse_selector(s: &str) -> Option<Selector> {
    let b: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    let mut compounds: Vec<Compound> = Vec::new();
    let mut combinators: Vec<Combinator> = Vec::new();
    let mut pending: Option<Combinator> = None;
    while i < b.len() {
        let c = b[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '>' || c == '+' || c == '~' {
            pending = Some(match c {
                '>' => Combinator::Child,
                '+' => Combinator::AdjacentSibling,
                _ => Combinator::GeneralSibling,
            });
            i += 1;
            continue;
        }
        // Start of a compound.
        if !compounds.is_empty() {
            combinators.push(pending.take().unwrap_or(Combinator::Descendant));
        } else {
            pending = None;
        }
        let compound = parse_compound(&b, &mut i)?;
        compounds.push(compound);
    }
    if compounds.is_empty() {
        return None;
    }
    // combinators must be compounds-1; a trailing combinator with
    // no compound is dropped by construction.
    combinators.truncate(compounds.len().saturating_sub(1));
    Some(Selector { compounds, combinators })
}

/// Consume a CSS escape at b[*i] == '\\': hex escape (1-6
/// digits + optional whitespace) or a literal character.
/// NUL, surrogates and out-of-range become U+FFFD.
fn read_escape(b: &[char], i: &mut usize) -> Option<char> {
    // b[*i] is the backslash.
    *i += 1;
    let c = *b.get(*i)?;
    if c == '\n' || c == '\r' || c == '\u{000C}' {
        return None;
    }
    if c.is_ascii_hexdigit() {
        let mut value: u32 = 0;
        let mut digits = 0;
        while digits < 6 {
            match b.get(*i) {
                Some(d) if d.is_ascii_hexdigit() => {
                    value = value * 16 + d.to_digit(16).unwrap_or(0);
                    *i += 1;
                    digits += 1;
                }
                _ => break,
            }
        }
        // One optional whitespace terminator (CRLF counts one).
        match b.get(*i) {
            Some('\r') => {
                *i += 1;
                if b.get(*i) == Some(&'\n') {
                    *i += 1;
                }
            }
            Some(' ') | Some('\t') | Some('\n') | Some('\u{000C}') => {
                *i += 1;
            }
            _ => {}
        }
        if value == 0 || value > 0x10FFFF || (0xD800..0xE000).contains(&value) {
            Some('\u{FFFD}')
        } else {
            char::from_u32(value).or(Some('\u{FFFD}'))
        }
    } else {
        *i += 1;
        Some(c)
    }
}

fn read_ident(b: &[char], i: &mut usize) -> String {
    let mut s = String::new();
    while *i < b.len() {
        let c = b[*i];
        if c == '\\' && *i + 1 < b.len() {
            match read_escape(b, i) {
                Some(ch) => s.push(ch),
                None => break,
            }
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80 {
            s.push(c);
            *i += 1;
        } else {
            break;
        }
    }
    s
}

/// Decode CSS escapes in an attribute-selector value.
fn unescape_css(value: &str) -> String {
    let b: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == '\\' && i + 1 < b.len() {
            match read_escape(&b, &mut i) {
                Some(ch) => out.push(ch),
                None => {}
            }
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn parse_compound(b: &[char], i: &mut usize) -> Option<Compound> {
    let mut comp = Compound::new();
    let mut any = false;
    while *i < b.len() {
        let c = b[*i];
        match c {
            '*' => {
                *i += 1;
                any = true;
            }
            '.' => {
                *i += 1;
                let name = read_ident(b, i);
                if name.is_empty() {
                    return None;
                }
                comp.classes.push(name);
                any = true;
            }
            '#' => {
                *i += 1;
                let name = read_ident(b, i);
                if name.is_empty() {
                    return None;
                }
                comp.ids.push(name);
                any = true;
            }
            '[' => {
                *i += 1;
                let mut inner = String::new();
                let mut quote: u8 = 0;
                while *i < b.len() {
                    let ch = b[*i];
                    *i += 1;
                    if quote != 0 {
                        if ch as u32 == quote as u32 {
                            quote = 0;
                        }
                        inner.push(ch);
                    } else if ch == '"' || ch == '\'' {
                        quote = ch as u8;
                        inner.push(ch);
                    } else if ch == ']' {
                        break;
                    } else {
                        inner.push(ch);
                    }
                }
                comp.attrs.push(parse_attr_sel(&inner)?);
                any = true;
            }
            ':' => {
                *i += 1;
                let mut pseudo_element = false;
                if *i < b.len() && b[*i] == ':' {
                    pseudo_element = true;
                    *i += 1;
                }
                let name = read_ident(b, i).to_ascii_lowercase();
                if name.is_empty() {
                    return None;
                }
                let mut arg: Option<String> = None;
                if *i < b.len() && b[*i] == '(' {
                    *i += 1;
                    let mut depth = 1i32;
                    let mut inner = String::new();
                    while *i < b.len() && depth > 0 {
                        let ch = b[*i];
                        *i += 1;
                        match ch {
                            '(' => {
                                depth += 1;
                                inner.push(ch);
                            }
                            ')' => {
                                depth -= 1;
                                if depth > 0 {
                                    inner.push(ch);
                                }
                            }
                            _ => inner.push(ch),
                        }
                    }
                    arg = Some(inner);
                }
                comp.pseudos.push(make_pseudo(&name, arg.as_deref(), pseudo_element));
                any = true;
            }
            c if c.is_ascii_alphabetic() || c == '-' || c == '_' || c == '\\' || (c as u32) >= 0x80 => {
                let name = read_ident(b, i).to_ascii_lowercase();
                // Namespace prefix `svg|rect` / `*|rect`: keep tag.
                if *i < b.len() && b[*i] == '|' {
                    *i += 1;
                    if *i < b.len() && b[*i] == '*' {
                        *i += 1;
                        comp.tag = None;
                    } else {
                        comp.tag = Some(read_ident(b, i).to_ascii_lowercase());
                    }
                } else {
                    comp.tag = Some(name);
                }
                any = true;
            }
            '|' => {
                // `*|tag` handled above via '*'; bare `|tag`.
                *i += 1;
                comp.tag = Some(read_ident(b, i).to_ascii_lowercase());
                any = true;
            }
            _ => break,
        }
    }
    if any {
        Some(comp)
    } else {
        None
    }
}

fn parse_attr_sel(inner: &str) -> Option<AttrSel> {
    let inner = inner.trim();
    // Find operator.
    let ops = ["~=", "|=", "^=", "$=", "*=", "="];
    for op in ops {
        if let Some(pos) = inner.find(op) {
            let name = inner[..pos].trim().to_ascii_lowercase();
            let mut value = inner[pos + op.len()..].trim();
            let mut insensitive = false;
            if value.ends_with(" i") || value.ends_with(" I") {
                insensitive = true;
                value = value[..value.len() - 2].trim();
            } else if value.ends_with(" s") || value.ends_with(" S") {
                value = value[..value.len() - 2].trim();
            }
            let value = unescape_css(value.trim_matches(|c| c == '"' || c == '\''));
            if name.is_empty() {
                return None;
            }
            return Some(AttrSel {
                name,
                op: Some(String::from(op)),
                value,
                insensitive,
            });
        }
    }
    if inner.is_empty() {
        return None;
    }
    Some(AttrSel {
        name: inner.to_ascii_lowercase(),
        op: None,
        value: String::new(),
        insensitive: false,
    })
}

/// Parse `an+b` micro-syntax.
fn parse_nth(arg: &str) -> (i32, i32) {
    let s: String = arg.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    // Drop `of <selector>` part.
    let s = s.split("of").next().unwrap_or("").to_string();
    match s.as_str() {
        "odd" => return (2, 1),
        "even" => return (2, 0),
        _ => {}
    }
    if let Some(npos) = s.find('n') {
        let a_part = &s[..npos];
        let a: i32 = match a_part {
            "" | "+" => 1,
            "-" => -1,
            _ => a_part.parse().unwrap_or(0),
        };
        let b_part = &s[npos + 1..];
        let b: i32 = if b_part.is_empty() { 0 } else { b_part.parse().unwrap_or(0) };
        (a, b)
    } else {
        (0, s.parse().unwrap_or(0))
    }
}

fn make_pseudo(name: &str, arg: Option<&str>, pseudo_element: bool) -> Pseudo {
    if pseudo_element
        || matches!(name, "before" | "after" | "first-line" | "first-letter" | "placeholder" | "selection" | "marker" | "backdrop")
    {
        return Pseudo::PseudoElement(String::from(name));
    }
    match name {
        "root" => Pseudo::Root,
        "first-child" => Pseudo::FirstChild,
        "last-child" => Pseudo::LastChild,
        "only-child" => Pseudo::OnlyChild,
        "first-of-type" => Pseudo::FirstOfType,
        "last-of-type" => Pseudo::LastOfType,
        "only-of-type" => Pseudo::OnlyOfType,
        "nth-child" => {
            let (a, b) = parse_nth(arg.unwrap_or(""));
            Pseudo::NthChild(a, b)
        }
        "nth-last-child" => {
            let (a, b) = parse_nth(arg.unwrap_or(""));
            Pseudo::NthLastChild(a, b)
        }
        "nth-of-type" => {
            let (a, b) = parse_nth(arg.unwrap_or(""));
            Pseudo::NthOfType(a, b)
        }
        "nth-last-of-type" => {
            let (a, b) = parse_nth(arg.unwrap_or(""));
            Pseudo::NthLastOfType(a, b)
        }
        "empty" => Pseudo::Empty,
        "checked" => Pseudo::Checked,
        "disabled" => Pseudo::Disabled,
        "enabled" => Pseudo::Enabled,
        "link" | "any-link" => Pseudo::Link,
        "hover" => Pseudo::Hover,
        "focus" | "focus-visible" => Pseudo::Focus,
        "focus-within" => Pseudo::FocusWithin,
        "active" => Pseudo::Active,
        "not" => Pseudo::Not(parse_selector_list(arg.unwrap_or(""))),
        "is" | "matches" => Pseudo::Is(parse_selector_list(arg.unwrap_or(""))),
        "where" => Pseudo::Where(parse_selector_list(arg.unwrap_or(""))),
        "has" => Pseudo::Has(parse_relative_selector_list(arg.unwrap_or(""))),
        "lang" => Pseudo::Lang(
            arg.unwrap_or("")
                .split(',')
                .map(|r| unescape_css(r.trim().trim_matches(|c| c == '"' || c == '\'')).to_ascii_lowercase())
                .filter(|r| !r.is_empty())
                .collect(),
        ),
        "dir" => Pseudo::Dir(arg.unwrap_or("").trim().to_ascii_lowercase()),
        _ => Pseudo::Unknown(String::from(name)),
    }
}

fn parse_selector_list(s: &str) -> Vec<Selector> {
    split_top_level(s, ',').iter().filter_map(|p| parse_selector(p.trim())).collect()
}

/// :has() argument: relative selectors, each optionally led by
/// >, + or ~ (absent = descendant combinator).
fn parse_relative_selector_list(s: &str) -> Vec<(Combinator, Selector)> {
    split_top_level(s, ',')
        .iter()
        .filter_map(|p| {
            let t = p.trim();
            let (comb, rest) = if let Some(r) = t.strip_prefix('>') {
                (Combinator::Child, r.trim())
            } else if let Some(r) = t.strip_prefix('+') {
                (Combinator::AdjacentSibling, r.trim())
            } else if let Some(r) = t.strip_prefix('~') {
                (Combinator::GeneralSibling, r.trim())
            } else {
                (Combinator::Descendant, t)
            };
            parse_selector(rest).map(|sel| (comb, sel))
        })
        .collect()
}

// ---------------------------------------------------------------------
// Media queries
// ---------------------------------------------------------------------

/// matchMedia() helper against the fixed 1024x768 viewport.
pub fn media_matches_str(query: &str) -> bool {
    media_matches_str_vp(query, 1024.0, 768.0)
}

pub fn media_matches_str_vp(query: &str, vw: f32, vh: f32) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    split_top_level(q, ',').iter().any(|part| media_query(part.trim(), vw, vh))
}

fn media_query(q: &str, vw: f32, vh: f32) -> bool {
    let lower = q.to_ascii_lowercase();
    let mut negate = false;
    let mut result = true;
    let mut saw = false;
    // Tokenise into words and (feature: value) groups.
    let mut rest = lower.as_str();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(stripped) = rest.strip_prefix('(') {
            let end = stripped.find(')').unwrap_or(stripped.len());
            let feature = &stripped[..end];
            result = result && media_feature(feature, vw, vh);
            saw = true;
            rest = if end < stripped.len() { &stripped[end + 1..] } else { "" };
        } else {
            let word: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
            if word.is_empty() {
                break;
            }
            match word.as_str() {
                "and" | "only" => {}
                "not" => negate = true,
                "screen" | "all" => {}
                "print" | "speech" => result = false,
                _ => result = false,
            }
            saw = true;
            rest = &rest[word.len()..];
        }
    }
    saw && (result != negate)
}

fn media_feature(feature: &str, vw: f32, vh: f32) -> bool {
    let (name, value) = match feature.split_once(':') {
        Some((n, v)) => (n.trim(), v.trim()),
        None => (feature.trim(), ""),
    };
    let num: f32 = value
        .trim_end_matches("px")
        .trim_end_matches("em")
        .trim()
        .parse()
        .unwrap_or(0.0);
    let num = if value.ends_with("em") || value.ends_with("rem") { num * 16.0 } else { num };
    match name {
        "min-width" => vw >= num,
        "max-width" => vw <= num,
        "width" => (vw - num).abs() < 0.5,
        "min-height" => vh >= num,
        "max-height" => vh <= num,
        "height" => (vh - num).abs() < 0.5,
        "orientation" => {
            if value == "portrait" {
                vh >= vw
            } else {
                vw > vh
            }
        }
        "prefers-color-scheme" => value == "light",
        "prefers-reduced-motion" => value == "reduce",
        "hover" => value == "hover" || value.is_empty(),
        "pointer" => value == "fine" || value.is_empty(),
        _ => false,
    }
}

// ---------------------------------------------------------------------
// Cascade
// ---------------------------------------------------------------------

/// Element context for selector matching: the element plus its
/// position among element siblings.
#[derive(Clone, Copy)]
pub struct ElemCtx<'a> {
    pub element: &'a Element,
    /// 0-based index among element siblings.
    pub index: usize,
    /// Number of element siblings (including self).
    pub sibling_count: usize,
    /// 0-based index among same-tag siblings.
    pub type_index: usize,
    pub type_count: usize,
    /// DOM path (node-index path, as used by layout/clicks).
    pub path: &'a str,
}

impl<'a> ElemCtx<'a> {
    pub fn root(element: &'a Element) -> Self {
        Self { element, index: 0, sibling_count: 1, type_index: 0, type_count: 1, path: "" }
    }
}

/// Interaction state for :hover/:focus/:active (DOM paths).
/// Layout currently receives no mouse/focus state from mod.rs, so
/// these stay None there; the matching machinery is ready for the
/// coordinator to wire hover/focus paths through.
#[derive(Default, Clone)]
pub struct InteractionState {
    pub hover_path: Option<String>,
    pub focus_path: Option<String>,
    pub active_path: Option<String>,
}

/// A parsed set of stylesheets ready to answer "what declarations
/// apply to this element, in cascade order?".
pub struct Cascade {
    pub sheet: Stylesheet,
    pub state: InteractionState,
    pub viewport_width: f32,
    pub viewport_height: f32,
    /// Rule index by rightmost-compound key, so matching an
    /// element only tests rules that could match it (big app
    /// stylesheets x big DOMs otherwise go quadratic).
    by_id: alloc::collections::BTreeMap<String, Vec<usize>>,
    by_class: alloc::collections::BTreeMap<String, Vec<usize>>,
    by_tag: alloc::collections::BTreeMap<String, Vec<usize>>,
    universal: Vec<usize>,
    /// Any ::before / ::after rules at all (layout asks per
    /// element; most sheets have none).
    has_before: bool,
    has_after: bool,
    has_marker: bool,
    has_first_letter: bool,
    has_first_line: bool,
    /// OOM slice 2: computed-declarations cache, keyed by a
    /// double hash of every input selector matching reads
    /// (see `decl_cache_key`). Layout re-cascades the whole
    /// document per keystroke; most elements' declarations
    /// do not change when text elsewhere does.
    decl_cache: spin::Mutex<
        alloc::collections::BTreeMap<(u64, u64), Vec<(String, String)>>,
    >,
    /// False when any selector uses :has() — matching then
    /// reads descendants, which the cache key does not hash,
    /// so declarations are computed fresh (correctness
    /// first; such sheets are rare in the apps).
    decl_cacheable: bool,
    /// Any adjacent/general sibling combinator in the sheet:
    /// previous siblings then join the cache key.
    has_sibling_combinators: bool,
}

impl Cascade {
    /// Build from a document's current state: stylesheet refs
    /// (external content if fetched) plus every `<style>` element
    /// currently in the DOM (so JS-created/modified style elements
    /// count), deduplicated by exact content.
    pub fn from_document(doc: &Document, vw: f32, vh: f32) -> Self {
        let mut sheet = Stylesheet { rules: Vec::new(), vars: Vec::new() };
        let mut seen: Vec<String> = Vec::new();
        for sheet_ref in &doc.stylesheets {
            if sheet_ref.content.trim().is_empty() {
                continue;
            }
            if seen.iter().any(|s| s == &sheet_ref.content) {
                continue;
            }
            seen.push(sheet_ref.content.clone());
            if let Ok(parsed) = parse_viewport(&sheet_ref.content, vw, vh) {
                sheet.rules.extend(parsed.rules);
                sheet.vars.extend(parsed.vars);
            }
        }
        // DOM <style> elements not already covered (JS-added).
        fn walk(elem: &Element, out: &mut Vec<String>) {
            if elem.tag == "style" {
                let mut content = String::new();
                for child in &elem.children {
                    if let Node::Text(t) = child {
                        content.push_str(t);
                    }
                }
                if !content.trim().is_empty() {
                    out.push(content);
                }
            }
            for child in &elem.children {
                if let Node::Element(e) = child {
                    walk(e, out);
                }
            }
        }
        let mut dom_styles = Vec::new();
        walk(&doc.root, &mut dom_styles);
        for content in dom_styles {
            if seen.iter().any(|s| s == &content) {
                continue;
            }
            seen.push(content.clone());
            if let Ok(parsed) = parse_viewport(&content, vw, vh) {
                sheet.rules.extend(parsed.rules);
                sheet.vars.extend(parsed.vars);
            }
        }
        let mut cascade = Self {
            sheet,
            state: InteractionState::default(),
            viewport_width: vw,
            viewport_height: vh,
            by_id: alloc::collections::BTreeMap::new(),
            by_class: alloc::collections::BTreeMap::new(),
            by_tag: alloc::collections::BTreeMap::new(),
            universal: Vec::new(),
            has_before: false,
            has_after: false,
            has_marker: false,
            has_first_letter: false,
            has_first_line: false,
            decl_cache: spin::Mutex::new(alloc::collections::BTreeMap::new()),
            decl_cacheable: true,
            has_sibling_combinators: false,
        };
        cascade.build_index();
        // Scan once for the two shapes the declarations cache
        // key cannot cover cheaply / must include.
        fn scan_sel(sel: &Selector, has: &mut bool, sib: &mut bool) {
            for comb in &sel.combinators {
                if matches!(comb, Combinator::AdjacentSibling | Combinator::GeneralSibling) {
                    *sib = true;
                }
            }
            for comp in &sel.compounds {
                for pseudo in &comp.pseudos {
                    match pseudo {
                        Pseudo::Has(_) => *has = true,
                        Pseudo::Not(sels) | Pseudo::Is(sels) | Pseudo::Where(sels) => {
                            for inner in sels {
                                scan_sel(inner, has, sib);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let (mut has_has, mut has_sib) = (false, false);
        for rule in &cascade.sheet.rules {
            for sel in &rule.selectors {
                scan_sel(sel, &mut has_has, &mut has_sib);
            }
        }
        cascade.decl_cacheable = !has_has;
        cascade.has_sibling_combinators = has_sib;
        cascade
    }


    /// Cached cascade (OOM slice 2): layout used to re-parse
    /// every stylesheet on every call — while typing, that is
    /// the whole app CSS parsed several times per character.
    /// The cache key is a hash of exactly the inputs
    /// `from_document` reads (stylesheet contents in order,
    /// `<style>` element texts in document order, viewport),
    /// so a JS-added/modified style element or a viewport
    /// change misses and rebuilds; element class/style
    /// changes do not affect the parsed sheet and correctly
    /// hit. One entry: pages are laid out one at a time, and
    /// alternating documents simply rebuild.
    pub fn cached_from_document(
        doc: &Document,
        vw: f32,
        vh: f32,
    ) -> alloc::sync::Arc<Cascade> {
        fn mix(h: &mut u64, bytes: &[u8]) {
            // FNV-1a.
            for &b in bytes {
                *h ^= b as u64;
                *h = h.wrapping_mul(0x100000001b3);
            }
            *h ^= 0xff;
            *h = h.wrapping_mul(0x100000001b3);
        }
        fn walk(elem: &Element, h: &mut u64) {
            if elem.tag == "style" {
                for child in &elem.children {
                    if let Node::Text(t) = child {
                        mix(h, t.as_bytes());
                    }
                }
                mix(h, b"</style>");
            }
            for child in &elem.children {
                if let Node::Element(e) = child {
                    walk(e, h);
                }
            }
        }
        let mut h: u64 = 0xcbf29ce484222325;
        for sheet_ref in &doc.stylesheets {
            mix(&mut h, sheet_ref.content.as_bytes());
        }
        mix(&mut h, b"<dom-styles>");
        walk(&doc.root, &mut h);
        static CACHE: spin::Mutex<
            Option<(u64, u32, u32, alloc::sync::Arc<Cascade>)>,
        > = spin::Mutex::new(None);
        {
            let cache = CACHE.lock();
            if let Some((ch, cw, chh, cascade)) = &*cache {
                if *ch == h && *cw == vw.to_bits() && *chh == vh.to_bits() {
                    return cascade.clone();
                }
            }
        }
        let cascade = alloc::sync::Arc::new(Self::from_document(doc, vw, vh));
        *CACHE.lock() = Some((h, vw.to_bits(), vh.to_bits(), cascade.clone()));
        cascade
    }

    pub fn has_pseudo(&self, name: &str) -> bool {
        match name {
            "before" => self.has_before,
            "after" => self.has_after,
            "marker" => self.has_marker,
            "first-letter" => self.has_first_letter,
            "first-line" => self.has_first_line,
            _ => false,
        }
    }

    fn build_index(&mut self) {
        for (idx, rule) in self.sheet.rules.iter().enumerate() {
            for sel in &rule.selectors {
                if let Some(last) = sel.compounds.last() {
                    for p in &last.pseudos {
                        if let Pseudo::PseudoElement(n) = p {
                            match n.as_str() {
                                "before" => self.has_before = true,
                                "after" => self.has_after = true,
                                "marker" => self.has_marker = true,
                                "first-letter" => self.has_first_letter = true,
                                "first-line" => self.has_first_line = true,
                                _ => {}
                            }
                        }
                    }
                }
            }
            for sel in &rule.selectors {
                let mut indexed = false;
                if let Some(last) = sel.compounds.last() {
                    if let Some(id) = last.ids.first() {
                        self.by_id.entry(id.clone()).or_default().push(idx);
                        indexed = true;
                    } else if let Some(class) = last.classes.first() {
                        self.by_class.entry(class.clone()).or_default().push(idx);
                        indexed = true;
                    } else if let Some(tag) = &last.tag {
                        self.by_tag.entry(tag.clone()).or_default().push(idx);
                        indexed = true;
                    }
                }
                if !indexed {
                    self.universal.push(idx);
                }
            }
        }
        self.universal.sort_unstable();
        self.universal.dedup();
    }

    fn candidate_rules(&self, element: &Element) -> Vec<usize> {
        let mut out: Vec<usize> = self.universal.clone();
        if let Some(id) = element.get_attr("id") {
            if let Some(v) = self.by_id.get(id) {
                out.extend(v.iter().copied());
            }
        }
        if let Some(classes) = element.get_attr("class") {
            for class in classes.split_whitespace() {
                if let Some(v) = self.by_class.get(class) {
                    out.extend(v.iter().copied());
                }
            }
        }
        if let Some(v) = self.by_tag.get(&element.tag.to_ascii_lowercase()) {
            out.extend(v.iter().copied());
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Declarations applying to `ctx` (ancestors[0] is the root,
    /// last is the parent), in cascade order — later entries win.
    /// Layers, low to high: author rules by (important,
    /// specificity, source order); inline `style=""`; JS inline
    /// overrides in `computed_styles` (empty value = removed).
    /// Shorthands are expanded to longhands and `var()` resolved
    /// against `:root` vars plus custom properties declared on
    /// ancestors/the element itself (`inherited_vars`).
    pub fn declarations_for(
        &self,
        ancestors: &[ElemCtx],
        ctx: &ElemCtx,
        inherited_vars: &[(String, String)],
    ) -> Vec<(String, String)> {
        self.declarations_inner(ancestors, ctx, inherited_vars, None)
    }

    /// Declarations for a ::before/::after pseudo-element of
    /// `ctx`: selectors whose rightmost compound carries that
    /// pseudo-element (and no pseudo-element elsewhere), matched
    /// against the originating element. No inline style layer.
    pub fn declarations_for_pseudo(
        &self,
        ancestors: &[ElemCtx],
        ctx: &ElemCtx,
        inherited_vars: &[(String, String)],
        pseudo: &str,
    ) -> Vec<(String, String)> {
        if !self.has_pseudo(pseudo) {
            return Vec::new();
        }
        self.declarations_inner(ancestors, ctx, inherited_vars, Some(pseudo))
    }

    fn declarations_inner(
        &self,
        ancestors: &[ElemCtx],
        ctx: &ElemCtx,
        inherited_vars: &[(String, String)],
        pseudo: Option<&str>,
    ) -> Vec<(String, String)> {
        if self.decl_cacheable {
            let key = self.decl_cache_key(ancestors, ctx, inherited_vars, pseudo);
            if let Some(hit) = self.decl_cache.lock().get(&key) {
                return hit.clone();
            }
            let out = self.declarations_compute(ancestors, ctx, inherited_vars, pseudo);
            let mut cache = self.decl_cache.lock();
            if cache.len() >= 8192 {
                cache.clear();
            }
            cache.insert(key, out.clone());
            return out;
        }
        self.declarations_compute(ancestors, ctx, inherited_vars, pseudo)
    }

    /// Double FNV-1a hash of everything `declarations_compute`
    /// can read: the element and each ancestor (tag, all
    /// attributes, sibling/type position, path, child summary
    /// for :empty, JS inline overrides), previous siblings
    /// when the sheet uses sibling combinators, inherited
    /// custom properties, interaction state and the pseudo
    /// name. The parsed sheet itself is fixed for a Cascade.
    fn decl_cache_key(
        &self,
        ancestors: &[ElemCtx],
        ctx: &ElemCtx,
        inherited_vars: &[(String, String)],
        pseudo: Option<&str>,
    ) -> (u64, u64) {
        fn mix(h: &mut (u64, u64), bytes: &[u8]) {
            for &b in bytes {
                h.0 ^= b as u64;
                h.0 = h.0.wrapping_mul(0x100000001b3);
                h.1 = h.1.wrapping_mul(0x100000001b3) ^ (b as u64).rotate_left(23);
            }
            h.0 ^= 0xff;
            h.0 = h.0.wrapping_mul(0x100000001b3);
            h.1 ^= 0xff00;
            h.1 = h.1.wrapping_mul(0x100000001b3);
        }
        fn mix_usize(h: &mut (u64, u64), n: usize) {
            mix(h, &(n as u64).to_le_bytes());
        }
        fn mix_elem(h: &mut (u64, u64), e: &Element) {
            mix(h, e.tag.as_bytes());
            for (k, v) in &e.attributes {
                mix(h, k.as_bytes());
                mix(h, v.as_bytes());
            }
            mix(h, b"<computed>");
            for (k, v) in &e.computed_styles {
                mix(h, k.as_bytes());
                mix(h, v.as_bytes());
            }
            // :empty summary.
            let mut summary = [0u8; 3];
            for c in &e.children {
                match c {
                    Node::Element(_) => summary[0] = 1,
                    Node::Text(t) => {
                        if !t.is_empty() {
                            summary[1] = 1;
                        }
                    }
                    Node::Comment(_) => summary[2] = 1,
                }
            }
            mix(h, &summary);
            mix_usize(h, e.children.len());
        }
        fn mix_ctx(h: &mut (u64, u64), c: &ElemCtx) {
            mix_elem(h, c.element);
            mix_usize(h, c.index);
            mix_usize(h, c.sibling_count);
            mix_usize(h, c.type_index);
            mix_usize(h, c.type_count);
            mix(h, c.path.as_bytes());
        }
        let mut h = (0xcbf29ce484222325u64, 0x84222325cbf29ce4u64);
        mix(&mut h, pseudo.unwrap_or("").as_bytes());
        for state_path in [
            &self.state.hover_path,
            &self.state.focus_path,
            &self.state.active_path,
        ] {
            mix(&mut h, state_path.as_deref().unwrap_or("").as_bytes());
        }
        for (k, v) in inherited_vars {
            mix(&mut h, k.as_bytes());
            mix(&mut h, v.as_bytes());
        }
        mix(&mut h, b"<ancestors>");
        for (i, anc) in ancestors.iter().enumerate() {
            mix_ctx(&mut h, anc);
            if self.has_sibling_combinators && i > 0 {
                let parent = ancestors[i - 1].element;
                for sib in element_siblings(parent).iter().take(anc.index) {
                    mix_ctx(&mut h, sib);
                }
                mix(&mut h, b"</sibs>");
            }
        }
        mix(&mut h, b"<ctx>");
        mix_ctx(&mut h, ctx);
        if self.has_sibling_combinators {
            if let Some(parent) = ancestors.last() {
                for sib in element_siblings(parent.element).iter().take(ctx.index) {
                    mix_ctx(&mut h, sib);
                }
            }
        }
        h
    }

    fn declarations_compute(
        &self,
        ancestors: &[ElemCtx],
        ctx: &ElemCtx,
        inherited_vars: &[(String, String)],
        pseudo: Option<&str>,
    ) -> Vec<(String, String)> {
        // (important, inline_layer, specificity, order, prop, value)
        type Entry = (bool, u8, (u32, u32, u32), usize, String, String);
        let mut entries: Vec<Entry> = Vec::new();
        let mut order = 0usize;
        for rule_idx in self.candidate_rules(ctx.element) {
            let rule = &self.sheet.rules[rule_idx];
            order = rule_idx * 4096;
            // Best specificity among matching selectors in the list.
            let mut best: Option<(u32, u32, u32)> = None;
            for sel in &rule.selectors {
                let matched = match pseudo {
                    None => self.matches(sel, ancestors, ctx),
                    Some(name) => self.matches_pseudo(sel, ancestors, ctx, name),
                };
                if matched {
                    let spec = sel.specificity();
                    if best.map(|b| spec > b).unwrap_or(true) {
                        best = Some(spec);
                    }
                }
            }
            if let Some(spec) = best {
                for decl in &rule.declarations {
                    entries.push((
                        decl.important,
                        0,
                        spec,
                        order,
                        decl.property.clone(),
                        value_to_string(&decl.value),
                    ));
                    order += 1;
                }
            }
        }
        // Inline style attribute (element only, not pseudo).
        // A JS override with an empty value (el.style.x = "")
        // removes that inline declaration entirely, reverting
        // to the stylesheet value — it does not merely leave
        // the inline declaration in place.
        let removed: Vec<String> = if pseudo.is_none() {
            ctx.element
                .computed_styles
                .iter()
                .filter(|(_, v)| v.trim().is_empty())
                .map(|(k, _)| k.clone())
                .collect()
        } else {
            Vec::new()
        };
        if pseudo.is_none() {
        if let Some(style) = ctx.element.get_attr("style") {
            for decl in parse_declarations(style) {
                if !removed.is_empty() {
                    // Skip if this declaration (or a shorthand
                    // expanding to it) was removed from JS.
                    let mut expanded: Vec<(String, String)> = Vec::new();
                    expand_declaration(
                        &decl.property,
                        &value_to_string(&decl.value),
                        &mut expanded,
                    );
                    if removed.contains(&decl.property) {
                        order += 1;
                        continue;
                    }
                    if expanded.iter().any(|(prop, _)| removed.contains(prop)) {
                        // Partial shorthand removal: keep the
                        // surviving longhands.
                        for (prop, value) in expanded {
                            if !removed.contains(&prop) {
                                entries.push((
                                    decl.important, 1, (0, 0, 0), order, prop, value,
                                ));
                                order += 1;
                            }
                        }
                        continue;
                    }
                }
                entries.push((
                    decl.important,
                    1,
                    (0, 0, 0),
                    order,
                    decl.property.clone(),
                    value_to_string(&decl.value),
                ));
                order += 1;
            }
        }
        // JS inline overrides (el.style.x). Empty = unset.
        for (prop, value) in &ctx.element.computed_styles {
            if value.trim().is_empty() {
                continue;
            }
            entries.push((false, 2, (0, 0, 0), order, prop.clone(), value.clone()));
            order += 1;
        }
        }
        entries.sort_by(|a, b| {
            (a.0, a.1, a.2, a.3).cmp(&(b.0, b.1, b.2, b.3))
        });
        // Custom properties in scope: :root, inherited, own.
        let mut vars: Vec<(String, String)> = self.sheet.vars.clone();
        vars.extend(inherited_vars.iter().cloned());
        for (_, _, _, _, prop, value) in &entries {
            if prop.starts_with("--") {
                vars.push((prop.clone(), value.clone()));
            }
        }
        let mut out: Vec<(String, String)> = Vec::new();
        for (_, _, _, _, prop, value) in entries {
            if prop.starts_with("--") {
                out.push((prop, value));
                continue;
            }
            let resolved = resolve_vars(&value, &vars);
            expand_declaration(&prop, &resolved, &mut out);
        }
        out
    }

    /// Does `sel` match `ctx` given its ancestor chain?
    pub fn matches(&self, sel: &Selector, ancestors: &[ElemCtx], ctx: &ElemCtx) -> bool {
        self.match_from(sel, sel.compounds.len() - 1, ancestors, ctx)
    }

    fn matches_pseudo(
        &self,
        sel: &Selector,
        ancestors: &[ElemCtx],
        ctx: &ElemCtx,
        name: &str,
    ) -> bool {
        let Some(last) = sel.compounds.last() else { return false };
        let mut found = false;
        for p in &last.pseudos {
            if let Pseudo::PseudoElement(n) = p {
                if n == name && !found {
                    found = true;
                } else {
                    return false;
                }
            }
        }
        if !found {
            return false;
        }
        // A pseudo-element anywhere but the rightmost compound
        // makes the selector invalid for generated content.
        for comp in &sel.compounds[..sel.compounds.len() - 1] {
            if comp.pseudos.iter().any(|p| matches!(p, Pseudo::PseudoElement(_))) {
                return false;
            }
        }
        let mut stripped = sel.clone();
        if let Some(comp) = stripped.compounds.last_mut() {
            comp.pseudos.retain(|p| !matches!(p, Pseudo::PseudoElement(_)));
        }
        self.matches(&stripped, ancestors, ctx)
    }

    fn match_from(&self, sel: &Selector, ci: usize, ancestors: &[ElemCtx], ctx: &ElemCtx) -> bool {
        if !self.match_compound(&sel.compounds[ci], ancestors, ctx) {
            return false;
        }
        if ci == 0 {
            return true;
        }
        match sel.combinators[ci - 1] {
            Combinator::Child => {
                if ancestors.is_empty() {
                    return false;
                }
                let parent = &ancestors[ancestors.len() - 1];
                self.match_from(sel, ci - 1, &ancestors[..ancestors.len() - 1], parent)
            }
            Combinator::Descendant => {
                for k in (0..ancestors.len()).rev() {
                    if self.match_from(sel, ci - 1, &ancestors[..k], &ancestors[k]) {
                        return true;
                    }
                }
                false
            }
            Combinator::AdjacentSibling | Combinator::GeneralSibling => {
                if ancestors.is_empty() || ctx.index == 0 {
                    return false;
                }
                let parent = ancestors[ancestors.len() - 1].element;
                let siblings = element_siblings(parent);
                if sel.combinators[ci - 1] == Combinator::AdjacentSibling {
                    if ctx.index == 0 || ctx.index - 1 >= siblings.len() {
                        return false;
                    }
                    let sib = siblings[ctx.index - 1];
                    self.match_from(sel, ci - 1, ancestors, &sib)
                } else {
                    for k in (0..ctx.index.min(siblings.len())).rev() {
                        if self.match_from(sel, ci - 1, ancestors, &siblings[k]) {
                            return true;
                        }
                    }
                    false
                }
            }
        }
    }

    fn match_compound(&self, comp: &Compound, ancestors: &[ElemCtx], ctx: &ElemCtx) -> bool {
        let elem = ctx.element;
        if let Some(tag) = &comp.tag {
            if !elem.tag.eq_ignore_ascii_case(tag) {
                return false;
            }
        }
        for id in &comp.ids {
            if elem.get_attr("id") != Some(id.as_str()) {
                return false;
            }
        }
        if !comp.classes.is_empty() {
            let class_attr = elem.get_attr("class").unwrap_or("");
            for class in &comp.classes {
                if !class_attr.split_whitespace().any(|c| c == class) {
                    return false;
                }
            }
        }
        for attr in &comp.attrs {
            let Some(actual) = elem.get_attr(&attr.name) else {
                return false;
            };
            if let Some(op) = &attr.op {
                let insensitive = attr.insensitive
                    || matches!(
                        attr.name.as_str(),
                        "accept" | "accept-charset" | "align" | "alink" | "axis"
                            | "bgcolor" | "charset" | "checked" | "clear" | "codetype"
                            | "color" | "compact" | "declare" | "defer" | "dir"
                            | "direction" | "disabled" | "enctype" | "face" | "frame"
                            | "hreflang" | "http-equiv" | "lang" | "language" | "link"
                            | "media" | "method" | "multiple" | "nohref" | "noresize"
                            | "noshade" | "nowrap" | "readonly" | "rel" | "rev"
                            | "rules" | "scope" | "scrolling" | "selected" | "shape"
                            | "target" | "text" | "type" | "valign" | "valuetype"
                            | "vlink"
                    );
                let (a, v) = if insensitive {
                    (actual.to_ascii_lowercase(), attr.value.to_ascii_lowercase())
                } else {
                    (String::from(actual), attr.value.clone())
                };
                let ok = match op.as_str() {
                    "=" => a == v,
                    "~=" => a.split_whitespace().any(|p| p == v),
                    "|=" => a == v || a.starts_with(&alloc::format!("{}-", v)),
                    "^=" => !v.is_empty() && a.starts_with(&v),
                    "$=" => !v.is_empty() && a.ends_with(&v),
                    "*=" => !v.is_empty() && a.contains(&v),
                    _ => false,
                };
                if !ok {
                    return false;
                }
            }
        }
        for pseudo in &comp.pseudos {
            if !self.match_pseudo(pseudo, ancestors, ctx) {
                return false;
            }
        }
        true
    }

    fn match_pseudo(&self, pseudo: &Pseudo, ancestors: &[ElemCtx], ctx: &ElemCtx) -> bool {
        let elem = ctx.element;
        match pseudo {
            Pseudo::Root => ancestors.is_empty(),
            Pseudo::FirstChild => ctx.index == 0,
            Pseudo::LastChild => ctx.index + 1 >= ctx.sibling_count,
            Pseudo::OnlyChild => ctx.sibling_count <= 1,
            Pseudo::NthChild(a, b) => nth_matches(*a, *b, ctx.index as i32 + 1),
            Pseudo::NthLastChild(a, b) => {
                nth_matches(*a, *b, (ctx.sibling_count - ctx.index) as i32)
            }
            Pseudo::FirstOfType => ctx.type_index == 0,
            Pseudo::LastOfType => ctx.type_index + 1 >= ctx.type_count,
            Pseudo::OnlyOfType => ctx.type_count <= 1,
            Pseudo::NthOfType(a, b) => nth_matches(*a, *b, ctx.type_index as i32 + 1),
            Pseudo::NthLastOfType(a, b) => {
                nth_matches(*a, *b, (ctx.type_count - ctx.type_index) as i32)
            }
            Pseudo::Empty => elem.children.iter().all(|c| match c {
                Node::Text(t) => t.is_empty(),
                Node::Element(_) => false,
                Node::Comment(_) => true,
            }),
            Pseudo::Checked => {
                elem.get_attr("checked").is_some() || elem.get_attr("selected").is_some()
            }
            Pseudo::Disabled => is_disabled(elem, ancestors),
            Pseudo::Enabled => {
                (matches!(elem.tag.as_str(), "a" | "area" | "link")
                    && elem.get_attr("href").is_some())
                    || (matches!(elem.tag.as_str(),
                            "input" | "button" | "select" | "textarea"
                            | "optgroup" | "option" | "fieldset")
                        && !is_disabled(elem, ancestors))
            }
            Pseudo::Link => elem.tag == "a" && elem.get_attr("href").is_some(),
            Pseudo::Hover => self.state.hover_path.as_deref() == Some(ctx.path),
            Pseudo::Active => self.state.active_path.as_deref() == Some(ctx.path),
            Pseudo::Focus => {
                self.state.focus_path.as_deref() == Some(ctx.path)
                    || elem.get_attr("autofocus").is_some()
            }
            Pseudo::FocusWithin => {
                let focused = self.state.focus_path.as_deref().map(|f| {
                    f == ctx.path
                        || (!ctx.path.is_empty()
                            && f.starts_with(&alloc::format!("{}/", ctx.path)))
                        || ctx.path.is_empty()
                }).unwrap_or(false);
                focused || has_autofocus(elem)
            }
            Pseudo::Has(sels) => sels.iter().any(|(comb, sel)| {
                self.match_has(*comb, sel, ancestors, ctx)
            }),
            Pseudo::Not(sels) => !sels.iter().any(|s| self.matches(s, ancestors, ctx)),
            Pseudo::Is(sels) | Pseudo::Where(sels) => {
                sels.iter().any(|s| self.matches(s, ancestors, ctx))
            }
            Pseudo::Lang(ranges) => {
                // Element language: nearest lang/xml:lang on self
                // or an ancestor; empty value means unknown.
                let mut lang: Option<&str> = None;
                for e in core::iter::once(elem).chain(ancestors.iter().rev().map(|a| a.element)) {
                    if let Some(v) = e.get_attr("lang").or_else(|| e.get_attr("xml:lang")) {
                        if !v.trim().is_empty() {
                            lang = Some(v.trim());
                        }
                        break;
                    }
                }
                match lang {
                    None => false,
                    Some(l) => {
                        let l = l.to_ascii_lowercase();
                        ranges.iter().any(|r| {
                            r == "*"
                                || l == *r
                                || (l.len() > r.len()
                                    && l.starts_with(r.as_str())
                                    && l.as_bytes()[r.len()] == b'-')
                                // Selectors 4 extended filtering: a
                                // "*" subtag matches any one subtag.
                                || (r.contains('*') && {
                                    let ls: Vec<&str> = l.split('-').collect();
                                    let rs: Vec<&str> = r.split('-').collect();
                                    rs.len() <= ls.len()
                                        && rs.iter().zip(ls.iter()).all(|(a, b)| *a == "*" || a == b)
                                })
                        })
                    }
                }
            }
            Pseudo::Dir(want) => {
                let mut dir = "ltr";
                for e in core::iter::once(elem).chain(ancestors.iter().rev().map(|a| a.element)) {
                    match e.get_attr("dir").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
                        Some("ltr") => { dir = "ltr"; break; }
                        Some("rtl") => { dir = "rtl"; break; }
                        Some("auto") => break,
                        _ => {}
                    }
                }
                dir == want.as_str()
            }
            Pseudo::PseudoElement(_) | Pseudo::Unknown(_) => false,
        }
    }
}

impl Cascade {
    /// :has() matching: candidate elements are scoped by the
    /// leading combinator relative to ctx, then the relative
    /// selector is matched against each candidate with its real
    /// ancestor chain (so `.a .b` inside :has works).
    fn match_has(
        &self,
        comb: Combinator,
        sel: &Selector,
        ancestors: &[ElemCtx],
        ctx: &ElemCtx,
    ) -> bool {
        // (candidate, its ancestor chain)
        let mut candidates: Vec<(ElemCtx, Vec<ElemCtx>)> = Vec::new();
        match comb {
            Combinator::Child => {
                let mut chain: Vec<ElemCtx> = ancestors.to_vec();
                chain.push(*ctx);
                for sib in element_siblings(ctx.element) {
                    candidates.push((sib, chain.clone()));
                }
            }
            Combinator::Descendant => {
                fn collect<'a>(
                    cascade: &Cascade,
                    sel: &Selector,
                    parent: &ElemCtx<'a>,
                    chain: &mut Vec<ElemCtx<'a>>,
                ) -> bool {
                    for sib in element_siblings(parent.element) {
                        chain.push(*parent);
                        let hit = cascade.matches(sel, chain, &sib)
                            || collect(cascade, sel, &sib, chain);
                        chain.pop();
                        if hit {
                            return true;
                        }
                    }
                    false
                }
                let mut chain: Vec<ElemCtx> = ancestors.to_vec();
                return collect(self, sel, ctx, &mut chain);
            }
            Combinator::AdjacentSibling | Combinator::GeneralSibling => {
                let Some(parent) = ancestors.last() else {
                    return false;
                };
                let sibs = element_siblings(parent.element);
                let range: Vec<ElemCtx> = if comb == Combinator::AdjacentSibling {
                    sibs.get(ctx.index + 1).copied().into_iter().collect()
                } else {
                    sibs.into_iter().skip(ctx.index + 1).collect()
                };
                for sib in range {
                    candidates.push((sib, ancestors.to_vec()));
                }
            }
        }
        candidates
            .iter()
            .any(|(cand, chain)| self.matches(sel, chain, cand))
    }
}

fn has_autofocus(elem: &Element) -> bool {
    elem.get_attr("autofocus").is_some()
        || elem.children.iter().any(|c| match c {
            Node::Element(e) => has_autofocus(e),
            _ => false,
        })
}

/// HTML "disabled" concept (see html.rs is_disabled):
/// own attribute, option in disabled optgroup, or form
/// control under a disabled fieldset outside its first
/// legend element child.
fn is_disabled(elem: &Element, ancestors: &[ElemCtx]) -> bool {
    match elem.tag.as_str() {
        "button" | "input" | "select" | "textarea" | "fieldset"
        | "optgroup" => {
            if elem.get_attr("disabled").is_some() {
                return true;
            }
        }
        "option" => {
            if elem.get_attr("disabled").is_some() {
                return true;
            }
            if let Some(parent) = ancestors.last() {
                if parent.element.tag == "optgroup"
                    && parent.element.get_attr("disabled").is_some()
                {
                    return true;
                }
            }
            return false;
        }
        _ => return false,
    }
    if elem.tag == "fieldset" || elem.tag == "optgroup" {
        return false;
    }
    for (i, anc) in ancestors.iter().enumerate() {
        if anc.element.tag == "fieldset"
            && anc.element.get_attr("disabled").is_some()
        {
            let child = if i + 1 < ancestors.len() {
                ancestors[i + 1].element
            } else {
                elem
            };
            let first_legend = anc.element.children.iter().find_map(|n| {
                match n {
                    Node::Element(e) if e.tag == "legend" => Some(e),
                    _ => None,
                }
            });
            let in_first_legend = first_legend
                .map(|l| core::ptr::eq(l, child))
                .unwrap_or(false);
            if !in_first_legend {
                return true;
            }
        }
    }
    false
}

fn nth_matches(a: i32, b: i32, pos: i32) -> bool {
    if a == 0 {
        return pos == b;
    }
    let diff = pos - b;
    diff % a == 0 && diff / a >= 0
}

/// Element-sibling contexts for children of `parent` (paths are
/// empty — only used for sibling combinator matching, where
/// :hover-style path checks on siblings are not supported).
pub fn element_siblings<'a>(parent: &'a Element) -> Vec<ElemCtx<'a>> {
    let elems: Vec<&Element> = parent
        .children
        .iter()
        .filter_map(|c| match c {
            Node::Element(e) => Some(e),
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    for (idx, e) in elems.iter().enumerate() {
        let type_index = elems[..idx].iter().filter(|s| s.tag == e.tag).count();
        let type_count = elems.iter().filter(|s| s.tag == e.tag).count();
        out.push(ElemCtx {
            element: e,
            index: idx,
            sibling_count: elems.len(),
            type_index,
            type_count,
            path: "",
        });
    }
    out
}

/// Resolve var(--x[, fallback]) occurrences anywhere in a value.
pub fn resolve_vars(value: &str, vars: &[(String, String)]) -> String {
    let mut cur = String::from(value);
    for _ in 0..8 {
        let Some(start) = cur.find("var(") else { break };
        // Find matching close paren.
        let mut depth = 0i32;
        let mut end: Option<usize> = None;
        for (off, ch) in cur[start..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(start + off);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        let inner = &cur[start + 4..end];
        let parts = split_top_level(inner, ',');
        let name = parts[0].trim();
        let replacement = vars
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .or_else(|| {
                if parts.len() > 1 {
                    Some(parts[1..].join(",").trim().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        cur = alloc::format!("{}{}{}", &cur[..start], replacement, &cur[end + 1..]);
    }
    cur
}

/// Expand shorthands into longhands appended to `out`.
/// Non-shorthand declarations pass through unchanged.
pub fn expand_declaration(prop: &str, value: &str, out: &mut Vec<(String, String)>) {
    let push = |out: &mut Vec<(String, String)>, p: &str, v: &str| {
        out.push((String::from(p), String::from(v.trim())));
    };
    match prop {
        "margin" | "padding" | "border-width" | "border-color" | "border-style"
        | "inset" => {
            let toks = split_value_tokens(value);
            if toks.is_empty() {
                return;
            }
            let (t, r, b, l) = box4(&toks);
            let names: [&str; 4] = match prop {
                "margin" => ["margin-top", "margin-right", "margin-bottom", "margin-left"],
                "padding" => ["padding-top", "padding-right", "padding-bottom", "padding-left"],
                "border-width" => [
                    "border-top-width",
                    "border-right-width",
                    "border-bottom-width",
                    "border-left-width",
                ],
                "border-color" => [
                    "border-top-color",
                    "border-right-color",
                    "border-bottom-color",
                    "border-left-color",
                ],
                "border-style" => [
                    "border-top-style",
                    "border-right-style",
                    "border-bottom-style",
                    "border-left-style",
                ],
                _ => ["top", "right", "bottom", "left"],
            };
            push(out, names[0], t);
            push(out, names[1], r);
            push(out, names[2], b);
            push(out, names[3], l);
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left"
        | "border-inline-start" | "border-inline-end"
        | "border-block-start" | "border-block-end"
        | "border-inline" | "border-block"
        | "outline" => {
            // Tokens: width, style, colour in any order.
            let mut width: Option<String> = None;
            let mut style: Option<String> = None;
            let mut color: Option<String> = None;
            for tok in split_value_tokens(value) {
                let low = tok.to_ascii_lowercase();
                if matches!(
                    low.as_str(),
                    "none" | "hidden" | "solid" | "dashed" | "dotted" | "double"
                        | "groove" | "ridge" | "inset" | "outset"
                ) {
                    style = Some(tok);
                } else if matches!(low.as_str(), "thin" | "medium" | "thick")
                    || parse_length_token(&tok).is_some()
                {
                    width = Some(tok);
                } else {
                    color = Some(tok);
                }
            }
            if value.trim() == "0" {
                width = Some(String::from("0"));
                style = Some(String::from("none"));
            }
            if matches!(value.trim(), "inherit" | "initial" | "unset") {
                width = Some(String::from(value.trim()));
                style = Some(String::from(value.trim()));
                color = Some(String::from(value.trim()));
            }
            let sides: &[&str] = match prop {
                "border" => &["top", "right", "bottom", "left"],
                "border-top" => &["top"],
                "border-right" => &["right"],
                "border-bottom" => &["bottom"],
                "border-left" => &["left"],
                // Logical sides expand to logical longhands;
                // layout maps them through writing-mode/direction.
                "border-inline-start" => &["inline-start"],
                "border-inline-end" => &["inline-end"],
                "border-block-start" => &["block-start"],
                "border-block-end" => &["block-end"],
                "border-inline" => &["inline-start", "inline-end"],
                "border-block" => &["block-start", "block-end"],
                _ => &[],
            };
            // A shorthand resets omitted sub-properties to
            // their initial values: `border: 2px solid` on a
            // button takes currentcolor, not the UA border
            // colour; `border: red` alone is style none.
            let width = width.unwrap_or_else(|| String::from("medium"));
            let style = style.unwrap_or_else(|| String::from("none"));
            let color = color.unwrap_or_else(|| String::from("currentcolor"));
            if prop == "outline" {
                push(out, "outline-width", &width);
                push(out, "outline-style", &style);
                push(out, "outline-color", &color);
            } else {
                for side in sides {
                    push(out, &alloc::format!("border-{}-width", side), &width);
                    push(out, &alloc::format!("border-{}-style", side), &style);
                    push(out, &alloc::format!("border-{}-color", side), &color);
                }
            }
        }
        "border-radius" => {
            let first = value.split('/').next().unwrap_or(value);
            let toks = split_value_tokens(first);
            if !toks.is_empty() {
                push(out, "border-radius", &toks[0]);
            }
        }
        "background" => {
            // Keep the raw shorthand (layout extracts colour /
            // gradient); also emit background-color when a plain
            // colour token is present so simple consumers work.
            push(out, "background", value);
            for tok in split_value_tokens(value) {
                if Color::parse(&tok).is_some() {
                    push(out, "background-color", &tok);
                    break;
                }
            }
        }
        "font" => {
            // [style] [weight] size[/line-height] family…
            // The shorthand resets omitted subproperties to
            // their initial values (style/weight/line-height
            // normal), it does not leave inherited values.
            let kw = value.trim().to_ascii_lowercase();
            if matches!(kw.as_str(), "inherit" | "initial" | "unset" | "revert") {
                for p in ["font-style", "font-weight", "font-size", "line-height", "font-family"] {
                    push(out, p, &kw);
                }
                return;
            }
            push(out, "font-style", "normal");
            push(out, "font-weight", "normal");
            push(out, "line-height", "normal");
            let toks = split_value_tokens(value);
            let mut idx = 0;
            while idx < toks.len() {
                let low = toks[idx].to_ascii_lowercase();
                match low.as_str() {
                    "italic" | "oblique" => push(out, "font-style", &toks[idx]),
                    "bold" | "bolder" | "lighter" | "100" | "200" | "300" | "400"
                    | "500" | "600" | "700" | "800" | "900" => {
                        push(out, "font-weight", &toks[idx])
                    }
                    "normal" | "small-caps" => {}
                    _ => break,
                }
                idx += 1;
            }
            if idx < toks.len() {
                let size_part = toks[idx].clone();
                idx += 1;
                if let Some((size, lh)) = size_part.split_once('/') {
                    push(out, "font-size", size);
                    if lh.is_empty() {
                        // "200px/ 1 Ahem": line-height is the
                        // next token.
                        if idx < toks.len() {
                            push(out, "line-height", &toks[idx]);
                            idx += 1;
                        }
                    } else {
                        push(out, "line-height", lh);
                    }
                } else {
                    push(out, "font-size", &size_part);
                    // "200px / 1 Ahem" / "200px /1 Ahem": the
                    // slash may be spaced or glued to the
                    // line-height (table-anonymous-objects-214).
                    if idx < toks.len() && toks[idx] == "/" {
                        idx += 1;
                        if idx < toks.len() {
                            push(out, "line-height", &toks[idx]);
                            idx += 1;
                        }
                    } else if idx < toks.len()
                        && toks[idx].starts_with('/')
                        && toks[idx].len() > 1
                    {
                        push(out, "line-height", &toks[idx][1..]);
                        idx += 1;
                    }
                }
            }
            if idx < toks.len() {
                push(out, "font-family", &toks[idx..].join(" "));
            }
        }
        "flex" | "-webkit-flex" => {
            let v = value.trim().to_ascii_lowercase();
            match v.as_str() {
                "none" => {
                    push(out, "flex-grow", "0");
                    push(out, "flex-shrink", "0");
                    push(out, "flex-basis", "auto");
                }
                "auto" => {
                    push(out, "flex-grow", "1");
                    push(out, "flex-shrink", "1");
                    push(out, "flex-basis", "auto");
                }
                "initial" => {
                    push(out, "flex-grow", "0");
                    push(out, "flex-shrink", "1");
                    push(out, "flex-basis", "auto");
                }
                _ => {
                    // <flex-grow> [<flex-shrink>] || <flex-basis>;
                    // omitted shrink is 1, omitted basis is 0%,
                    // a lone basis means grow 1.
                    let toks = split_value_tokens(value);
                    let mut nums: Vec<String> = Vec::new();
                    let mut basis: Option<&String> = None;
                    for tok in &toks {
                        let low = tok.to_ascii_lowercase();
                        if tok.parse::<f32>().is_ok() {
                            nums.push(tok.clone());
                        } else if low == "calc(infinity)" {
                            nums.push(String::from("inf"));
                        } else if low == "calc(-infinity)" {
                            nums.push(String::from("-inf"));
                        } else {
                            basis = Some(tok);
                        }
                    }
                    // Negative flex factors / basis invalidate
                    // the whole shorthand.
                    if nums.iter().any(|n| n.parse::<f32>().map(|v| v < 0.0).unwrap_or(false))
                        || basis.map(|b| {
                            let b = b.trim();
                            b.starts_with('-')
                                && b[1..].chars().next().map(|c| c.is_ascii_digit() || c == '.').unwrap_or(false)
                        }).unwrap_or(false)
                    {
                        return;
                    }
                    push(out, "flex-grow", nums.first().map(|n| n.as_str()).unwrap_or("1"));
                    push(out, "flex-shrink", nums.get(1).map(|n| n.as_str()).unwrap_or("1"));
                    // A third unitless number is a flex-basis
                    // only when zero; a non-zero unitless basis
                    // (flex: 0 0 4) invalidates the shorthand.
                    if let (None, Some(n)) = (&basis, nums.get(2)) {
                        if n.parse::<f32>().map(|v| v != 0.0).unwrap_or(false) {
                            return;
                        }
                    }
                    let basis = match (basis, nums.get(2)) {
                        (Some(b), _) => b.clone(),
                        (None, Some(_)) => String::from("0px"),
                        (None, None) => String::from("0%"),
                    };
                    push(out, "flex-basis", &basis);
                }
            }
        }
        "flex-flow" | "-webkit-flex-flow" => {
            // A shorthand resets both longhands: an omitted
            // direction is row, an omitted wrap is nowrap.
            let v = value.trim().to_ascii_lowercase();
            if matches!(v.as_str(), "inherit" | "initial" | "unset" | "revert") {
                push(out, "flex-direction", &v);
                push(out, "flex-wrap", &v);
            } else {
                let mut direction = "row";
                let mut wrap: Vec<String> = Vec::new();
                for tok in split_value_tokens(value) {
                    let low = tok.to_ascii_lowercase();
                    if matches!(low.as_str(), "row" | "row-reverse" | "column" | "column-reverse") {
                        direction = match low.as_str() {
                            "row-reverse" => "row-reverse",
                            "column" => "column",
                            "column-reverse" => "column-reverse",
                            _ => "row",
                        };
                    } else if matches!(low.as_str(), "nowrap" | "wrap" | "wrap-reverse" | "balance") {
                        wrap.push(low);
                    }
                }
                push(out, "flex-direction", direction);
                if wrap.is_empty() {
                    push(out, "flex-wrap", "nowrap");
                } else {
                    push(out, "flex-wrap", &wrap.join(" "));
                }
            }
        }
        "gap" => {
            let toks = split_value_tokens(value);
            if !toks.is_empty() {
                push(out, "row-gap", &toks[0]);
                push(out, "column-gap", if toks.len() > 1 { &toks[1] } else { &toks[0] });
            }
        }
        "overflow" => {
            let toks = split_value_tokens(value);
            if !toks.is_empty() {
                push(out, "overflow-x", &toks[0]);
                push(out, "overflow-y", if toks.len() > 1 { &toks[1] } else { &toks[0] });
            }
        }
        "list-style" => {
            // Reset all three longhands, then apply tokens:
            // type keyword or string, position, image.
            push(out, "list-style-type", "disc");
            push(out, "list-style-position", "outside");
            for tok in split_value_tokens(value) {
                let low = tok.to_ascii_lowercase();
                if low == "inside" || low == "outside" {
                    push(out, "list-style-position", &tok);
                } else if low.starts_with("url(") {
                    push(out, "list-style-image", &tok);
                } else {
                    // Type keyword, counter style name, or a
                    // string marker ("\u{2605}").
                    push(out, "list-style-type", &tok);
                }
            }
        }
        "columns" => {
            // <column-width> || <column-count>; both reset.
            push(out, "column-width", "auto");
            push(out, "column-count", "auto");
            for tok in split_value_tokens(value) {
                if tok.parse::<u32>().is_ok() {
                    push(out, "column-count", &tok);
                } else if !tok.eq_ignore_ascii_case("auto") {
                    push(out, "column-width", &tok);
                }
            }
        }
        "column-rule" => {
            push(out, "column-rule-width", "medium");
            push(out, "column-rule-style", "none");
            for tok in split_value_tokens(value) {
                let low = tok.to_ascii_lowercase();
                if matches!(
                    low.as_str(),
                    "none" | "hidden" | "solid" | "dashed" | "dotted"
                        | "double" | "groove" | "ridge" | "inset" | "outset"
                ) {
                    push(out, "column-rule-style", &tok);
                } else if matches!(low.as_str(), "thin" | "medium" | "thick")
                    || parse_length_token(&tok).is_some()
                {
                    push(out, "column-rule-width", &tok);
                } else {
                    push(out, "column-rule-color", &tok);
                }
            }
        }
        "text-decoration" => {
            push(out, "text-decoration-line", value);
            for tok in split_value_tokens(value) {
                if Color::parse(&tok).is_some() {
                    push(out, "text-decoration-color", &tok);
                }
            }
        }
        "place-items" | "place-content" | "place-self" => {
            let (a, b) = match prop {
                "place-items" => ("align-items", "justify-items"),
                "place-content" => ("align-content", "justify-content"),
                _ => ("align-self", "justify-self"),
            };
            let v = value.trim().to_ascii_lowercase();
            if matches!(v.as_str(), "inherit" | "initial" | "unset" | "revert") {
                push(out, a, &v);
                push(out, b, &v);
            } else {
                // Each component may itself be two tokens
                // ("safe center", "first baseline").
                let toks = split_value_tokens(value);
                let mut parts: Vec<String> = Vec::new();
                let mut i = 0;
                while i < toks.len() {
                    let low = toks[i].to_ascii_lowercase();
                    if matches!(low.as_str(), "safe" | "unsafe" | "first" | "last")
                        && i + 1 < toks.len()
                    {
                        parts.push(format!("{} {}", toks[i], toks[i + 1]));
                        i += 2;
                    } else {
                        parts.push(toks[i].clone());
                        i += 1;
                    }
                }
                if !parts.is_empty() {
                    push(out, a, &parts[0]);
                    push(out, b, if parts.len() > 1 { &parts[1] } else { &parts[0] });
                }
            }
        }
        _ => push(out, prop, value),
    }
}

fn box4(toks: &[String]) -> (&str, &str, &str, &str) {
    match toks.len() {
        1 => (&toks[0], &toks[0], &toks[0], &toks[0]),
        2 => (&toks[0], &toks[1], &toks[0], &toks[1]),
        3 => (&toks[0], &toks[1], &toks[2], &toks[1]),
        _ => (&toks[0], &toks[1], &toks[2], &toks[3]),
    }
}

/// If `tok` is a plain length token, return (number, unit).
pub fn parse_length_token(tok: &str) -> Option<(f32, String)> {
    let tok = tok.trim();
    let mut end = 0usize;
    let b = tok.as_bytes();
    if end < b.len() && (b[end] == b'-' || b[end] == b'+') {
        end += 1;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    while end < b.len() {
        let c = b[end];
        if c.is_ascii_digit() {
            saw_digit = true;
            end += 1;
        } else if c == b'.' && !saw_dot {
            saw_dot = true;
            end += 1;
        } else {
            break;
        }
    }
    if !saw_digit {
        return None;
    }
    let num: f32 = tok[..end].parse().ok()?;
    let unit = tok[end..].trim().to_ascii_lowercase();
    Some((num, unit))
}

/// Context for resolving a length expression to px.
#[derive(Clone, Copy)]
pub struct LengthCtx {
    /// Basis for `%` (containing-block width or height).
    pub percent_basis: f32,
    pub font_size: f32,
    pub root_font_size: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
}

/// Evaluate a CSS length: plain lengths (px/em/rem/%/vw/vh/vmin/
/// vmax/pt/cm/mm/in/pc/ch/ex), `calc()`, `min()`, `max()`,
/// `clamp()`, nested. Returns None for auto/none/keywords.
pub fn eval_length(value: &str, ctx: &LengthCtx) -> Option<f32> {
    let v = value.trim();
    let low = v.to_ascii_lowercase();
    if matches!(low.as_str(), "auto" | "none" | "normal" | "inherit" | "initial" | "unset" | "fit-content" | "max-content" | "min-content") {
        return None;
    }
    match low.as_str() {
        "thin" => return Some(1.0),
        "medium" => return Some(3.0),
        "thick" => return Some(5.0),
        _ => {}
    }
    eval_expr(v, ctx)
}

fn eval_expr(expr: &str, ctx: &LengthCtx) -> Option<f32> {
    let b = expr.as_bytes();
    let mut i = 0usize;
    let v = parse_sum(b, &mut i, ctx)?;
    skip_ws_b(b, &mut i);
    if i == b.len() {
        Some(v)
    } else {
        None
    }
}

fn skip_ws_b(b: &[u8], i: &mut usize) {
    while *i < b.len() && b[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn parse_sum(b: &[u8], i: &mut usize, ctx: &LengthCtx) -> Option<f32> {
    let mut v = parse_product(b, i, ctx)?;
    loop {
        skip_ws_b(b, i);
        match b.get(*i) {
            Some(b'+') => {
                *i += 1;
                v += parse_product(b, i, ctx)?;
            }
            Some(b'-') => {
                *i += 1;
                v -= parse_product(b, i, ctx)?;
            }
            _ => return Some(v),
        }
    }
}

fn parse_product(b: &[u8], i: &mut usize, ctx: &LengthCtx) -> Option<f32> {
    let mut v = parse_factor(b, i, ctx)?;
    loop {
        skip_ws_b(b, i);
        match b.get(*i) {
            Some(b'*') => {
                *i += 1;
                v *= parse_factor(b, i, ctx)?;
            }
            Some(b'/') => {
                *i += 1;
                let d = parse_factor(b, i, ctx)?;
                if d == 0.0 {
                    return None;
                }
                v /= d;
            }
            _ => return Some(v),
        }
    }
}

fn parse_factor(b: &[u8], i: &mut usize, ctx: &LengthCtx) -> Option<f32> {
    skip_ws_b(b, i);
    match b.get(*i) {
        Some(b'(') => {
            *i += 1;
            let v = parse_sum(b, i, ctx)?;
            skip_ws_b(b, i);
            if b.get(*i) == Some(&b')') {
                *i += 1;
            }
            Some(v)
        }
        Some(b'-') => {
            *i += 1;
            Some(-parse_factor(b, i, ctx)?)
        }
        Some(b'+') => {
            *i += 1;
            parse_factor(b, i, ctx)
        }
        _ => {
            // Function?
            let start = *i;
            while *i < b.len() && (b[*i].is_ascii_alphabetic() || b[*i] == b'-') {
                *i += 1;
            }
            if *i > start && b.get(*i) == Some(&b'(') {
                let name = core::str::from_utf8(&b[start..*i]).ok()?.to_ascii_lowercase();
                *i += 1; // (
                let mut args: Vec<f32> = Vec::new();
                loop {
                    args.push(parse_sum(b, i, ctx)?);
                    skip_ws_b(b, i);
                    match b.get(*i) {
                        Some(b',') => {
                            *i += 1;
                        }
                        Some(b')') => {
                            *i += 1;
                            break;
                        }
                        _ => return None,
                    }
                }
                return match name.as_str() {
                    "calc" if args.len() == 1 => Some(args[0]),
                    "min" => args.iter().copied().reduce(f32::min),
                    "max" => args.iter().copied().reduce(f32::max),
                    "clamp" if args.len() == 3 => Some(args[1].clamp(args[0], args[2])),
                    _ => None,
                };
            }
            *i = start;
            // Number + unit.
            let nstart = *i;
            while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == b'.') {
                *i += 1;
            }
            // Exponent (3e2px), but not the unit em/ex.
            if matches!(b.get(*i), Some(b'e') | Some(b'E')) {
                let mut j = *i + 1;
                if matches!(b.get(j), Some(b'+') | Some(b'-')) {
                    j += 1;
                }
                if b.get(j).is_some_and(|c| c.is_ascii_digit()) {
                    *i = j;
                    while *i < b.len() && b[*i].is_ascii_digit() {
                        *i += 1;
                    }
                }
            }
            if nstart == *i {
                return None;
            }
            let num: f32 = core::str::from_utf8(&b[nstart..*i]).ok()?.parse().ok()?;
            let ustart = *i;
            while *i < b.len() && (b[*i].is_ascii_alphabetic() || b[*i] == b'%') {
                *i += 1;
            }
            let unit = core::str::from_utf8(&b[ustart..*i]).unwrap_or("").to_ascii_lowercase();
            Some(match unit.as_str() {
                "" | "px" => num,
                "em" => num * ctx.font_size,
                "rem" => num * ctx.root_font_size,
                "%" => num * ctx.percent_basis / 100.0,
                "vw" => num * ctx.viewport_width / 100.0,
                "vh" => num * ctx.viewport_height / 100.0,
                "vmin" => num * ctx.viewport_width.min(ctx.viewport_height) / 100.0,
                "vmax" => num * ctx.viewport_width.max(ctx.viewport_height) / 100.0,
                "svw" | "lvw" | "dvw" => num * ctx.viewport_width / 100.0,
                "svh" | "lvh" | "dvh" => num * ctx.viewport_height / 100.0,
                "pt" => num * 96.0 / 72.0,
                "pc" => num * 16.0,
                "cm" => num * 96.0 / 2.54,
                "mm" => num * 96.0 / 25.4,
                "in" => num * 96.0,
                "q" => num * 96.0 / 101.6,
                // ch is the advance of the '0' glyph in the
                // first available font — mirror measure_text_width
                // so ch-sized boxes line up with the text in them
                // (a flat 0.5em made monospace/ch layouts wrap
                // differently from their references).
                "ch" => {
                    let atlas = crate::drivers::vesa::font_aa::aa_glyph('0');
                    let adv = if crate::drivers::vesa::ttf::use_vector(
                        '0' as u32,
                        ctx.font_size,
                        atlas.is_some(),
                    ) {
                        crate::drivers::vesa::ttf::embedded_advance(
                            '0' as u32,
                            ctx.font_size,
                        )
                    } else {
                        None
                    };
                    let adv = adv.unwrap_or_else(|| match atlas {
                        Some(g) => g.adv4 as f32 / 4.0 * ctx.font_size / 32.0,
                        None => {
                            crate::drivers::vesa::prop_advance('0') as f32
                                * ctx.font_size * 0.6 / 8.0
                        }
                    });
                    num * adv
                }
                "ex" => num * ctx.font_size * 0.5,
                _ => return None,
            })
        }
    }
}

pub fn value_to_string(value: &Value) -> String {
    match value {
        Value::Keyword(s) => s.clone(),
        Value::Length(n, u) => alloc::format!(
            "{}{}",
            n,
            match u {
                Unit::Px => "px",
                Unit::Em => "em",
                Unit::Rem => "rem",
                Unit::Percent => "%",
                Unit::Pt => "pt",
                Unit::Cm => "cm",
                Unit::Mm => "mm",
                Unit::In => "in",
                Unit::Vw => "vw",
                Unit::Vh => "vh",
            }
        ),
        Value::Color(c) => alloc::format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
        Value::Percentage(n) => alloc::format!("{}%", n),
        Value::String(s) => s.clone(),
        Value::Number(n) => alloc::format!("{}", n),
    }
}

/// Apply styles to document. Retained for API compatibility:
/// parses/validates the sheets. Actual styling is computed fresh
/// by `layout()` via [`Cascade`] on every (re)layout, so JS-created
/// and re-classed elements are styled; see module docs.
pub fn apply_styles(document: &mut Document) -> Result<(), BrowserError> {
    let cascade = Cascade::from_document(document, 1024.0, 768.0);
    println!(
        "[css] apply_styles: {} rules, {} :root vars (cascade computed at layout)",
        cascade.sheet.rules.len(),
        cascade.sheet.vars.len()
    );
    Ok(())
}

/// Initialize CSS engine
pub fn init() {
    println!("[css] CSS engine initialized");
}

// Keep Box referenced for the public Selector/Pseudo API surface.
#[allow(dead_code)]
fn _box_marker(_: Box<Selector>) {}

/// URL texts of image declarations (`content: url(...)`,
/// `background: url(...)`, `background-image: url(...)`)
/// in a stylesheet or inline style, as written. The
/// browser's fetch step loads these into the document's
/// fetched images; layout keys replaced boxes and
/// background layers by this text.
pub fn image_urls(text: &str) -> Vec<String> {
    let low = text.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    for prop in ["content", "background-image", "background"] {
        let mut from = 0usize;
        while let Some(rel) = low[from..].find(prop) {
            let at = from + rel;
            let start = at + prop.len();
            // The property name itself, not justify-content /
            // background-color / a longer identifier.
            let before_ok = at == 0
                || !matches!(low.as_bytes()[at - 1],
                    b'-' | b'_' | b'a'..=b'z' | b'0'..=b'9');
            let after = text[start..].trim_start();
            if !before_ok || !after.starts_with(':') {
                from = start;
                continue;
            }
            // Declaration value runs to the next ';' or '}'.
            let rest = &text[start..];
            let end = rest.find(|c| c == ';' || c == '}')
                .unwrap_or(rest.len());
            let value = &rest[..end];
            let vlow = value.to_ascii_lowercase();
            let mut vfrom = 0usize;
            while let Some(pos) = vlow[vfrom..].find("url(") {
                let inner = value[vfrom + pos + 4..]
                    .trim_start()
                    .trim_start_matches(|c| c == '"' || c == '\'');
                let e = inner
                    .find(|c| c == ')' || c == '"' || c == '\'')
                    .unwrap_or(inner.len());
                let url = inner[..e].trim();
                if !url.is_empty()
                    && !url.to_ascii_lowercase().starts_with("data:")
                    && !out.iter().any(|u| u == url)
                {
                    out.push(String::from(url));
                }
                vfrom += pos + 4 + e;
                if vfrom >= value.len() {
                    break;
                }
            }
            from = start + end;
            if from >= text.len() {
                break;
            }
        }
    }
    out
}

/// URL texts of `content: url(...)` declarations.
pub fn content_urls(text: &str) -> Vec<String> {
    image_urls(text)
}
