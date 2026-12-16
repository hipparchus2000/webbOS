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

/// Parse a stylesheet. Error recovery: unknown at-rules and
/// malformed rules/declarations are skipped, never discarding the
/// whole sheet. `@media` is evaluated against the viewport given
/// to [`parse_viewport`] (1024x768 for plain [`parse`]);
/// `@supports` blocks are entered (we claim support and let
/// unknown declarations be ignored downstream, which renders
/// closer than dropping the block); `@keyframes`, `@font-face`,
/// `@page` etc. are skipped.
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
                "supports" | "layer" | "container" | "scope" => {
                    parse_rule_list(block, vw, vh, sheet);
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
        };
        cascade.build_index();
        cascade
    }

    pub fn has_pseudo(&self, name: &str) -> bool {
        match name {
            "before" => self.has_before,
            "after" => self.has_after,
            "marker" => self.has_marker,
            "first-letter" => self.has_first_letter,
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
            if prop == "outline" {
                if let Some(w) = &width {
                    push(out, "outline-width", w);
                }
                if let Some(s) = &style {
                    push(out, "outline-style", s);
                }
                if let Some(c) = &color {
                    push(out, "outline-color", c);
                }
            } else {
                for side in sides {
                    if let Some(w) = &width {
                        push(out, &alloc::format!("border-{}-width", side), w);
                    }
                    if let Some(s) = &style {
                        push(out, &alloc::format!("border-{}-style", side), s);
                    }
                    if let Some(c) = &color {
                        push(out, &alloc::format!("border-{}-color", side), c);
                    }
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
                    push(out, "line-height", lh);
                } else {
                    push(out, "font-size", &size_part);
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
