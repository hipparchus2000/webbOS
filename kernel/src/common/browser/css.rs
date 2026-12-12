//! CSS Parser and Engine
//!
//! Parses CSS stylesheets and applies styles to DOM elements.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::boxed::Box;

use crate::browser::{BrowserError, html::{Document, Element, Node}};
use crate::println;

/// CSS Stylesheet
pub struct Stylesheet {
    /// Style rules
    pub rules: Vec<Rule>,
    /// Custom properties from :root (Stage 70 CSS variables).
    pub vars: Vec<(String, String)>,
}

/// CSS Rule
pub struct Rule {
    /// Selectors
    pub selectors: Vec<Selector>,
    /// Declarations
    pub declarations: Vec<Declaration>,
}

/// CSS Selector
#[derive(Debug, Clone)]
pub enum Selector {
    /// Universal selector (*)
    Universal,
    /// Type selector (tag name)
    Type(String),
    /// Class selector (.class)
    Class(String),
    /// ID selector (#id)
    Id(String),
    /// Attribute selector ([attr=value])
    Attribute(String, String),
    /// Descendant selector (ancestor descendant)
    Descendant(Box<Selector>, Box<Selector>),
    /// Child selector (parent > child)
    Child(Box<Selector>, Box<Selector>),
}

/// CSS Declaration
#[derive(Debug, Clone)]
pub struct Declaration {
    /// Property name
    pub property: String,
    /// Property value
    pub value: Value,
}

/// CSS Value
#[derive(Debug, Clone)]
pub enum Value {
    /// Keyword value
    Keyword(String),
    /// Length value (e.g., 10px, 5em)
    Length(f32, Unit),
    /// Color value
    Color(Color),
    /// Percentage
    Percentage(f32),
    /// String value
    String(String),
    /// Number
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
    /// Create color from RGB
    pub fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Create color from RGBA
    pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parse color from string
    pub fn parse(s: &str) -> Option<Self> {
        // Named colors
        match s.to_ascii_lowercase().as_str() {
            "black" => return Some(Self::rgb(0, 0, 0)),
            "white" => return Some(Self::rgb(255, 255, 255)),
            "red" => return Some(Self::rgb(255, 0, 0)),
            "green" => return Some(Self::rgb(0, 128, 0)),
            "blue" => return Some(Self::rgb(0, 0, 255)),
            "yellow" => return Some(Self::rgb(255, 255, 0)),
            "cyan" => return Some(Self::rgb(0, 255, 255)),
            "magenta" => return Some(Self::rgb(255, 0, 255)),
            "silver" => return Some(Self::rgb(192, 192, 192)),
            "gray" | "grey" => return Some(Self::rgb(128, 128, 128)),
            "maroon" => return Some(Self::rgb(128, 0, 0)),
            "olive" => return Some(Self::rgb(128, 128, 0)),
            "lime" => return Some(Self::rgb(0, 255, 0)),
            "aqua" => return Some(Self::rgb(0, 255, 255)),
            "teal" => return Some(Self::rgb(0, 128, 128)),
            "navy" => return Some(Self::rgb(0, 0, 128)),
            "fuchsia" => return Some(Self::rgb(255, 0, 255)),
            "purple" => return Some(Self::rgb(128, 0, 128)),
            "orange" => return Some(Self::rgb(255, 165, 0)),
            "transparent" => return Some(Self::rgba(0, 0, 0, 0)),
            _ => {}
        }

        // Hex colors
        if s.starts_with('#') {
            let hex = &s[1..];
            if hex.len() == 6 {
                if let (Ok(r), Ok(g), Ok(b)) = (
                    u8::from_str_radix(&hex[0..2], 16),
                    u8::from_str_radix(&hex[2..4], 16),
                    u8::from_str_radix(&hex[4..6], 16),
                ) {
                    return Some(Self::rgb(r, g, b));
                }
            } else if hex.len() == 3 {
                if let (Ok(r), Ok(g), Ok(b)) = (
                    u8::from_str_radix(&hex[0..1], 16),
                    u8::from_str_radix(&hex[1..2], 16),
                    u8::from_str_radix(&hex[2..3], 16),
                ) {
                    return Some(Self::rgb(r * 16 + r, g * 16 + g, b * 16 + b));
                }
            }
        }

        // rgb() / rgba()
        if s.starts_with("rgb(") || s.starts_with("rgba(") {
            // Parse rgb(r, g, b) format
            let inner = s.trim_start_matches("rgb(").trim_start_matches("rgba(")
                .trim_end_matches(')');
            let parts: Vec<&str> = inner.split(',').collect();
            if parts.len() >= 3 {
                if let (Ok(r), Ok(g), Ok(b)) = (
                    parts[0].trim().parse::<u8>(),
                    parts[1].trim().parse::<u8>(),
                    parts[2].trim().parse::<u8>(),
                ) {
                    let a = if parts.len() >= 4 {
                        (parts[3].trim().parse::<f32>().unwrap_or(1.0) * 255.0) as u8
                    } else {
                        255
                    };
                    return Some(Self::rgba(r, g, b, a));
                }
            }
        }

        None
    }
}

/// CSS Token
#[derive(Debug, Clone)]
enum Token {
    Ident(String),
    String(String),
    Number(f32),
    Hash(String),
    AtKeyword(String),
    Delim(char),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Colon,
    Semicolon,
    Comma,
    Whitespace,
    EOF,
}

/// CSS Tokenizer
struct Tokenizer<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> Tokenizer<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn consume_whitespace(&mut self) {
        while let Some(ch) = self.peek() {
            if !ch.is_ascii_whitespace() {
                break;
            }
            self.next();
        }
    }

    fn consume_ident(&mut self) -> String {
        let mut ident = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_' {
                ident.push(ch as char);
                self.next();
            } else {
                break;
            }
        }
        ident
    }

    fn consume_number(&mut self) -> f32 {
        let mut num = String::new();
        let mut has_dot = false;

        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                num.push(ch as char);
                self.next();
            } else if ch == b'.' && !has_dot {
                has_dot = true;
                num.push(ch as char);
                self.next();
            } else {
                break;
            }
        }

        num.parse().unwrap_or(0.0)
    }

    fn consume_string(&mut self, quote: u8) -> String {
        let mut s = String::new();
        self.next(); // consume opening quote

        while let Some(ch) = self.peek() {
            if ch == quote {
                self.next(); // consume closing quote
                break;
            }
            s.push(ch as char);
            self.next();
        }

        s
    }

    fn tokenize(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();

        while let Some(ch) = self.peek() {
            match ch {
                b' ' | b'\t' | b'\n' | b'\r' => {
                    self.consume_whitespace();
                    tokens.push(Token::Whitespace);
                }
                b'{' => {
                    self.next();
                    tokens.push(Token::LBrace);
                }
                b'}' => {
                    self.next();
                    tokens.push(Token::RBrace);
                }
                b'(' => {
                    self.next();
                    tokens.push(Token::LParen);
                }
                b')' => {
                    self.next();
                    tokens.push(Token::RParen);
                }
                b'[' => {
                    self.next();
                    tokens.push(Token::LBracket);
                }
                b']' => {
                    self.next();
                    tokens.push(Token::RBracket);
                }
                b':' => {
                    self.next();
                    tokens.push(Token::Colon);
                }
                b';' => {
                    self.next();
                    tokens.push(Token::Semicolon);
                }
                b',' => {
                    self.next();
                    tokens.push(Token::Comma);
                }
                b'#' => {
                    self.next();
                    let hash = self.consume_ident();
                    tokens.push(Token::Hash(hash));
                }
                b'@' => {
                    self.next();
                    let kw = self.consume_ident();
                    tokens.push(Token::AtKeyword(kw));
                }
                b'"' | b'\'' => {
                    let s = self.consume_string(ch);
                    tokens.push(Token::String(s));
                }
                _ if ch.is_ascii_digit() => {
                    let num = self.consume_number();
                    tokens.push(Token::Number(num));
                }
                _ if ch.is_ascii_alphabetic() || ch == b'-' || ch == b'_' => {
                    let ident = self.consume_ident();
                    tokens.push(Token::Ident(ident));
                }
                _ => {
                    self.next();
                    tokens.push(Token::Delim(ch as char));
                }
            }
        }

        tokens.push(Token::EOF);
        tokens
    }
}

/// Parse CSS stylesheet. Stage 70 error recovery: unknown
/// at-rules and malformed rules/declarations are skipped, never
/// discarding the whole sheet. @media is evaluated against the
/// fixed 1024x768 viewport; matching inner rules are kept.
pub fn parse(input: &str) -> Result<Stylesheet, BrowserError> {
    let mut tokenizer = Tokenizer::new(input.as_bytes());
    let tokens = tokenizer.tokenize();
    let mut sheet = Stylesheet { rules: Vec::new(), vars: Vec::new() };
    let mut pos = 0;
    parse_rules(&tokens, &mut pos, &mut sheet, false);
    Ok(sheet)
}

fn skip_ws(tokens: &[Token], pos: &mut usize) {
    while *pos < tokens.len() && matches!(tokens[*pos], Token::Whitespace) {
        *pos += 1;
    }
}

/// Skip a balanced { ... } block; pos must be at '{'.
fn skip_block(tokens: &[Token], pos: &mut usize) {
    let mut depth = 0i32;
    while *pos < tokens.len() {
        match tokens[*pos] {
            Token::LBrace => depth += 1,
            Token::RBrace => {
                depth -= 1;
                *pos += 1;
                if depth <= 0 { return; }
                continue;
            }
            Token::EOF => return,
            _ => {}
        }
        *pos += 1;
    }
}

fn parse_rules(tokens: &[Token], pos: &mut usize, sheet: &mut Stylesheet, nested: bool) {
    loop {
        skip_ws(tokens, pos);
        if *pos >= tokens.len() || matches!(tokens[*pos], Token::EOF) {
            return;
        }
        if matches!(tokens[*pos], Token::RBrace) {
            *pos += 1;
            if nested { return; }
            continue;
        }
        // At-rules.
        if let Token::AtKeyword(name) = &tokens[*pos] {
            let name = name.clone();
            *pos += 1;
            // Collect prelude until { or ;
            let start = *pos;
            while *pos < tokens.len()
                && !matches!(tokens[*pos], Token::LBrace | Token::Semicolon | Token::EOF)
            {
                *pos += 1;
            }
            if matches!(tokens[*pos], Token::Semicolon) {
                *pos += 1;
                continue;
            }
            if name == "media" && media_matches(&tokens[start..*pos]) {
                *pos += 1; // consume {
                parse_rules(tokens, pos, sheet, true);
            } else {
                // Unknown/non-matching at-rule: skip its block.
                if matches!(tokens[*pos], Token::LBrace) {
                    skip_block(tokens, pos);
                }
            }
            continue;
        }
        // Style rule with recovery.
        let rule_start = *pos;
        match parse_selectors(tokens, pos) {
            Ok(selectors) if !selectors.is_empty() => {
                skip_ws(tokens, pos);
                if matches!(tokens[*pos], Token::LBrace) {
                    *pos += 1;
                    let declarations = parse_declarations(tokens, pos)
                        .unwrap_or_default();
                    // :root custom properties.
                    let is_root = selectors.iter().any(|s| matches!(s, Selector::Type(t) if t == ":root"));
                    if is_root {
                        for d in &declarations {
                            if d.property.starts_with("--") {
                                sheet.vars.push((d.property.clone(), value_to_string(&d.value)));
                            }
                        }
                    }
                    sheet.rules.push(Rule { selectors, declarations });
                } else {
                    // No block: skip to next { ; or }
                    *pos = rule_start;
                    skip_to_rule_end(tokens, pos);
                }
            }
            _ => {
                *pos = rule_start;
                skip_to_rule_end(tokens, pos);
            }
        }
    }
}

fn skip_to_rule_end(tokens: &[Token], pos: &mut usize) {
    while *pos < tokens.len() {
        match tokens[*pos] {
            Token::LBrace => { skip_block(tokens, pos); return; }
            Token::Semicolon => { *pos += 1; return; }
            Token::RBrace | Token::EOF => return,
            _ => *pos += 1,
        }
    }
}

/// Evaluate a media query prelude against 1024x768.
/// Supports screen/all/print, (min-width: Npx), (max-width: Npx),
/// (min-height/max-height), `and`, comma = or. Unknown features
/// make that query false.
fn media_matches(prelude: &[Token]) -> bool {
    // Split on commas at top level.
    let mut queries: Vec<&[Token]> = Vec::new();
    let mut start = 0;
    for (i, t) in prelude.iter().enumerate() {
        if matches!(t, Token::Comma) {
            queries.push(&prelude[start..i]);
            start = i + 1;
        }
    }
    queries.push(&prelude[start..]);
    queries.iter().any(|q| media_query_matches(q))
}

fn media_query_matches(q: &[Token]) -> bool {
    let mut i = 0;
    let mut result = true;
    let mut saw_any = false;
    while i < q.len() {
        match &q[i] {
            Token::Whitespace => i += 1,
            Token::Ident(w) => {
                match w.as_str() {
                    "screen" | "all" | "and" | "only" => {}
                    "print" | "speech" => result = false,
                    _ => result = false,
                }
                saw_any = true;
                i += 1;
            }
            Token::LParen => {
                // (feature: value)
                let mut j = i + 1;
                let mut feature = String::new();
                let mut value = 0f32;
                while j < q.len() && !matches!(q[j], Token::RParen) {
                    match &q[j] {
                        Token::Ident(w) => { if feature.is_empty() { feature = w.clone(); } }
                        Token::Number(n) => value = *n,
                        _ => {}
                    }
                    j += 1;
                }
                let ok = match feature.as_str() {
                    "min-width" => 1024.0 >= value,
                    "max-width" => 1024.0 <= value,
                    "min-height" => 768.0 >= value,
                    "max-height" => 768.0 <= value,
                    "width" => value == 1024.0,
                    "height" => value == 768.0,
                    _ => false,
                };
                result = result && ok;
                saw_any = true;
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    saw_any && result
}

/// Parse selectors
fn parse_selectors(tokens: &[Token], pos: &mut usize) -> Result<Vec<Selector>, BrowserError> {
    let mut selectors = Vec::new();

    while *pos < tokens.len() {
        // Skip whitespace
        while *pos < tokens.len() && matches!(tokens[*pos], Token::Whitespace) {
            *pos += 1;
        }

        let selector = match &tokens[*pos] {
            Token::Ident(tag) => {
                let tag = tag.clone();
                *pos += 1;
                Selector::Type(tag)
            }
            Token::Hash(id) => {
                let id = id.clone();
                *pos += 1;
                Selector::Id(id)
            }
            Token::Delim('.') => {
                *pos += 1;
                if let Token::Ident(class) = &tokens[*pos] {
                    let class = class.clone();
                    *pos += 1;
                    Selector::Class(class)
                } else {
                    return Err(BrowserError::ParseError);
                }
            }
            Token::Delim('*') => {
                *pos += 1;
                Selector::Universal
            }
            Token::Colon => {
                // :root / pseudo-class: keep as Type(":name") —
                // :root vars are collected, others never match.
                *pos += 1;
                if matches!(tokens[*pos], Token::Colon) { *pos += 1; }
                if let Token::Ident(name) = &tokens[*pos] {
                    let name = name.clone();
                    *pos += 1;
                    // Skip functional pseudo args e.g. :not(...)
                    if matches!(tokens[*pos], Token::LParen) {
                        let mut depth = 0i32;
                        while *pos < tokens.len() {
                            match tokens[*pos] {
                                Token::LParen => depth += 1,
                                Token::RParen => { depth -= 1; *pos += 1; if depth <= 0 { break; } continue; }
                                Token::EOF => break,
                                _ => {}
                            }
                            *pos += 1;
                        }
                    }
                    let mut t = String::from(":");
                    t.push_str(&name);
                    Selector::Type(t)
                } else {
                    break;
                }
            }
            _ => break,
        };

        selectors.push(selector);

        // Skip whitespace
        while *pos < tokens.len() && matches!(tokens[*pos], Token::Whitespace) {
            *pos += 1;
        }

        // Check for comma (multiple selectors)
        if matches!(tokens[*pos], Token::Comma) {
            *pos += 1;
            continue;
        }

        // If next is {, we're done
        if matches!(tokens[*pos], Token::LBrace) {
            break;
        }
    }

    Ok(selectors)
}

/// Parse declarations with recovery: a bad declaration is
/// skipped to the next ';' or '}', the rest of the block lives.
fn parse_declarations(tokens: &[Token], pos: &mut usize) -> Result<Vec<Declaration>, BrowserError> {
    let mut declarations = Vec::new();
    loop {
        skip_ws(tokens, pos);
        if *pos >= tokens.len() || matches!(tokens[*pos], Token::RBrace | Token::EOF) {
            break;
        }
        if matches!(tokens[*pos], Token::Semicolon) {
            *pos += 1;
            continue;
        }
        // Property: Ident, possibly --custom (tokenizer: '-' ident).
        let property = match &tokens[*pos] {
            Token::Ident(prop) => prop.clone(),
            Token::Delim('-') => {
                // --name may tokenize as Delim('-') + Ident("-name")
                if let Token::Ident(rest) = &tokens[*pos + 1] {
                    let mut p = String::from("-");
                    p.push_str(rest);
                    *pos += 1;
                    p
                } else {
                    skip_decl(tokens, pos);
                    continue;
                }
            }
            _ => {
                skip_decl(tokens, pos);
                continue;
            }
        };
        *pos += 1;
        skip_ws(tokens, pos);
        if !matches!(tokens[*pos], Token::Colon) {
            skip_decl(tokens, pos);
            continue;
        }
        *pos += 1;
        skip_ws(tokens, pos);
        match parse_value(tokens, pos) {
            Ok(value) => {
                declarations.push(Declaration { property, value });
                // Skip any trailing value tokens (shorthands,
                // !important) up to ; or }.
                skip_decl_tail(tokens, pos);
            }
            Err(_) => skip_decl(tokens, pos),
        }
    }
    if matches!(tokens[*pos], Token::RBrace) {
        *pos += 1;
    }
    Ok(declarations)
}

fn skip_decl(tokens: &[Token], pos: &mut usize) {
    let mut depth = 0i32;
    while *pos < tokens.len() {
        match tokens[*pos] {
            Token::LParen | Token::LBracket => depth += 1,
            Token::RParen | Token::RBracket => depth -= 1,
            Token::Semicolon if depth <= 0 => { *pos += 1; return; }
            Token::RBrace if depth <= 0 => return,
            Token::EOF => return,
            _ => {}
        }
        *pos += 1;
    }
}

fn skip_decl_tail(tokens: &[Token], pos: &mut usize) {
    skip_ws(tokens, pos);
    if matches!(tokens[*pos], Token::Semicolon) {
        *pos += 1;
        return;
    }
    if matches!(tokens[*pos], Token::RBrace | Token::EOF) {
        return;
    }
    skip_decl(tokens, pos);
}

/// Parse value. Stage 70: rgb()/rgba() -> Color, calc() ->
/// evaluated px Length, var(--x[, fallback]) kept as Keyword for
/// resolution at apply time, N% -> Percentage, unknown functions
/// kept as raw Keyword text (never an error).
fn parse_value(tokens: &[Token], pos: &mut usize) -> Result<Value, BrowserError> {
    match &tokens[*pos] {
        Token::Ident(ident) => {
            let name = ident.clone();
            *pos += 1;
            if matches!(tokens[*pos], Token::LParen) {
                // Function: collect balanced inner tokens as text.
                let inner = collect_function(tokens, pos);
                return Ok(eval_function(&name, &inner));
            }
            Ok(Value::Keyword(name))
        }
        Token::Number(n) => {
            let num = *n;
            *pos += 1;
            if matches!(tokens[*pos], Token::Delim('%')) {
                *pos += 1;
                return Ok(Value::Percentage(num));
            }
            if let Token::Ident(unit) = &tokens[*pos] {
                let unit = match unit.as_str() {
                    "px" => Unit::Px,
                    "em" => Unit::Em,
                    "rem" => Unit::Rem,
                    "pt" => Unit::Pt,
                    "cm" => Unit::Cm,
                    "mm" => Unit::Mm,
                    "in" => Unit::In,
                    "vh" | "vw" | "vmin" | "vmax" => {
                        *pos += 1;
                        return Ok(Value::Percentage(num));
                    }
                    _ => return Ok(Value::Number(num)),
                };
                *pos += 1;
                Ok(Value::Length(num, unit))
            } else {
                Ok(Value::Number(num))
            }
        }
        Token::Hash(hex) => {
            let mut color_str = String::from("#");
            color_str.push_str(hex);
            *pos += 1;
            match Color::parse(&color_str) {
                Some(color) => Ok(Value::Color(color)),
                None => Ok(Value::Keyword(color_str)),
            }
        }
        Token::String(st) => {
            let v = st.clone();
            *pos += 1;
            Ok(Value::String(v))
        }
        Token::Delim('-') => {
            // Negative number / length.
            *pos += 1;
            match parse_value(tokens, pos)? {
                Value::Number(n) => Ok(Value::Number(-n)),
                Value::Length(n, u) => Ok(Value::Length(-n, u)),
                Value::Percentage(n) => Ok(Value::Percentage(-n)),
                other => Ok(other),
            }
        }
        _ => {
            *pos += 1;
            Ok(Value::Keyword(String::from("inherit")))
        }
    }
}

/// pos at '('; consume through matching ')', return inner text.
fn collect_function(tokens: &[Token], pos: &mut usize) -> String {
    let mut out = String::new();
    let mut depth = 0i32;
    while *pos < tokens.len() {
        match &tokens[*pos] {
            Token::LParen => { depth += 1; if depth > 1 { out.push('('); } }
            Token::RParen => {
                depth -= 1;
                if depth <= 0 { *pos += 1; break; }
                out.push(')');
            }
            Token::EOF => break,
            t => out.push_str(&token_text(t)),
        }
        *pos += 1;
    }
    out
}

fn token_text(t: &Token) -> String {
    match t {
        Token::Ident(s) => s.clone(),
        Token::Number(n) => alloc::format!("{}", n),
        Token::Hash(s) => alloc::format!("#{}", s),
        Token::String(s) => alloc::format!("\"{}\"", s),
        Token::Whitespace => String::from(" "),
        Token::Comma => String::from(","),
        Token::Colon => String::from(":"),
        Token::Semicolon => String::from(";"),
        Token::Delim(c) => alloc::format!("{}", c),
        Token::AtKeyword(s) => alloc::format!("@{}", s),
        _ => String::new(),
    }
}

fn eval_function(name: &str, inner: &str) -> Value {
    match name {
        "rgb" | "rgba" => {
            let nums: Vec<f32> = inner
                .split(|c| c == ',' || c == '/' || c == ' ')
                .filter(|p| !p.is_empty())
                .filter_map(|p| p.trim_end_matches('%').parse::<f32>().ok())
                .collect();
            if nums.len() >= 3 {
                let a = if nums.len() >= 4 {
                    if nums[3] <= 1.0 { (nums[3] * 255.0) as u8 } else { nums[3] as u8 }
                } else { 255 };
                return Value::Color(Color::rgba(
                    nums[0].clamp(0.0, 255.0) as u8,
                    nums[1].clamp(0.0, 255.0) as u8,
                    nums[2].clamp(0.0, 255.0) as u8,
                    a,
                ));
            }
            Value::Keyword(alloc::format!("{}({})", name, inner))
        }
        "calc" => match eval_calc(inner) {
            Some(px) => Value::Length(px, Unit::Px),
            None => Value::Keyword(alloc::format!("calc({})", inner)),
        },
        "var" => Value::Keyword(alloc::format!("var({})", inner.trim())),
        _ => Value::Keyword(alloc::format!("{}({})", name, inner)),
    }
}

/// calc() evaluator: + - * / parentheses, px/em/rem/% terms
/// (% of 1024, em/rem = 16px). Returns px.
fn eval_calc(expr: &str) -> Option<f32> {
    let bytes = expr.as_bytes();
    let mut i = 0usize;
    fn parse_expr(b: &[u8], i: &mut usize) -> Option<f32> {
        let mut v = parse_term(b, i)?;
        loop {
            skip(b, i);
            match b.get(*i) {
                Some(b'+') => { *i += 1; v += parse_term(b, i)?; }
                Some(b'-') => { *i += 1; v -= parse_term(b, i)?; }
                _ => return Some(v),
            }
        }
    }
    fn parse_term(b: &[u8], i: &mut usize) -> Option<f32> {
        let mut v = parse_factor(b, i)?;
        loop {
            skip(b, i);
            match b.get(*i) {
                Some(b'*') => { *i += 1; v *= parse_factor(b, i)?; }
                Some(b'/') => {
                    *i += 1;
                    let d = parse_factor(b, i)?;
                    if d == 0.0 { return None; }
                    v /= d;
                }
                _ => return Some(v),
            }
        }
    }
    fn parse_factor(b: &[u8], i: &mut usize) -> Option<f32> {
        skip(b, i);
        match b.get(*i) {
            Some(b'(') => {
                *i += 1;
                let v = parse_expr(b, i)?;
                skip(b, i);
                if b.get(*i) == Some(&b')') { *i += 1; }
                Some(v)
            }
            Some(b'-') => { *i += 1; Some(-parse_factor(b, i)?) }
            Some(b'+') => { *i += 1; parse_factor(b, i) }
            _ => {
                let start = *i;
                while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == b'.') {
                    *i += 1;
                }
                if start == *i { return None; }
                let num: f32 = core::str::from_utf8(&b[start..*i]).ok()?.parse().ok()?;
                // Unit.
                let ustart = *i;
                while *i < b.len() && (b[*i].is_ascii_alphabetic() || b[*i] == b'%') {
                    *i += 1;
                }
                let unit = core::str::from_utf8(&b[ustart..*i]).unwrap_or("");
                Some(match unit {
                    "" | "px" => num,
                    "em" | "rem" => num * 16.0,
                    "%" => num * 1024.0 / 100.0,
                    "pt" => num * 96.0 / 72.0,
                    _ => return None,
                })
            }
        }
    }
    fn skip(b: &[u8], i: &mut usize) {
        while *i < b.len() && b[*i].is_ascii_whitespace() { *i += 1; }
    }
    let v = parse_expr(bytes, &mut i)?;
    skip(bytes, &mut i);
    if i == bytes.len() { Some(v) } else { None }
}

/// Resolve var(--x[, fallback]) against :root vars (one level,
/// then re-resolve if the value itself is a var()).
pub fn value_to_string(value: &Value) -> String {
    match value {
        Value::Keyword(s) => s.clone(),
        Value::Length(n, u) => alloc::format!("{}{}", *n as i64, match u {
            Unit::Px => "px", Unit::Em => "em", Unit::Rem => "rem",
            Unit::Percent => "%", Unit::Pt => "pt", Unit::Cm => "cm",
            Unit::Mm => "mm", Unit::In => "in",
        }),
        Value::Color(c) => alloc::format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
        Value::Percentage(n) => alloc::format!("{}%", *n as i64),
        Value::String(s) => s.clone(),
        Value::Number(n) => alloc::format!("{}", *n as i64),
    }
}

fn resolve_var(value: &str, vars: &[(String, String)]) -> String {
    let mut cur = String::from(value);
    for _ in 0..4 {
        let Some(rest) = cur.strip_prefix("var(") else { break };
        let Some(inner) = rest.strip_suffix(')') else { break };
        let (name, fallback) = match inner.split_once(',') {
            Some((n, f)) => (n.trim(), Some(f.trim())),
            None => (inner.trim(), None),
        };
        match vars.iter().rev().find(|(k, _)| k == name) {
            Some((_, v)) => cur = v.clone(),
            None => {
                cur = fallback.map(String::from).unwrap_or_default();
                break;
            }
        }
    }
    cur
}

/// Apply styles to document
pub fn apply_styles(document: &mut Document) -> Result<(), BrowserError> {
    // Collect all stylesheets
    let mut stylesheet = Stylesheet { rules: Vec::new(), vars: Vec::new() };

    // Parse inline stylesheets
    for sheet_ref in &document.stylesheets {
        if let Ok(sheet) = parse(&sheet_ref.content) {
            stylesheet.rules.extend(sheet.rules);
            stylesheet.vars.extend(sheet.vars);
        }
    }

    // Apply rules to elements
    apply_rules_to_element(&stylesheet, &mut document.root);

    Ok(())
}

/// Apply rules to element and children
fn apply_rules_to_element(sheet: &Stylesheet, element: &mut Element) {
    // Find matching rules
    for rule in &sheet.rules {
        for selector in &rule.selectors {
            if matches_selector(selector, element) {
                for decl in &rule.declarations {
                    if decl.property.starts_with("--") { continue; }
                    let value_str = match &decl.value {
                        Value::Keyword(s) => resolve_var(s, &sheet.vars),
                        Value::Length(n, u) => {
                            let mut s = int_to_string(*n as i64);
                            match u {
                                Unit::Px => s.push_str("px"),
                                Unit::Em => s.push_str("em"),
                                Unit::Rem => s.push_str("rem"),
                                Unit::Percent => s.push_str("%"),
                                Unit::Pt => s.push_str("pt"),
                                Unit::Cm => s.push_str("cm"),
                                Unit::Mm => s.push_str("mm"),
                                Unit::In => s.push_str("in"),
                            }
                            s
                        }
                        Value::Color(c) => {
                            // Serialise as a hex string so layout's
                            // parse_color() can read it back. (Was:
                            // String::from("color"), which threw the
                            // value away and broke every colour rule.)
                            let mut s = String::from("#");
                            for v in [c.r, c.g, c.b] {
                                s.push(char::from_digit((v >> 4) as u32, 16).unwrap_or('0'));
                                s.push(char::from_digit((v & 0xF) as u32, 16).unwrap_or('0'));
                            }
                            s
                        }
                        Value::Percentage(n) => {
                            let mut s = int_to_string(*n as i64);
                            s.push('%');
                            s
                        }
                        Value::String(s) => s.clone(),
                        Value::Number(n) => int_to_string(*n as i64),
                    };
                    element.computed_styles.push((
                        decl.property.clone(),
                        value_str,
                    ));
                }
            }
        }
    }

    // Apply to children
    for child in &mut element.children {
        if let Node::Element(ref mut elem) = child {
            apply_rules_to_element(sheet, elem);
        }
    }
}

/// Check if element matches selector
fn matches_selector(selector: &Selector, element: &Element) -> bool {
    match selector {
        Selector::Universal => true,
        Selector::Type(tag) => element.tag == *tag,
        Selector::Class(class) => {
            element.get_attr("class")
                .map(|c| c.split_whitespace().any(|p| p == class))
                .unwrap_or(false)
        }
        Selector::Id(id) => element.get_attr("id") == Some(id),
        _ => false, // Other selectors not implemented yet
    }
}

/// Convert integer to string
fn int_to_string(n: i64) -> String {
    if n == 0 {
        return String::from("0");
    }
    
    let mut result = String::new();
    let mut num = n.abs();
    
    while num > 0 {
        let digit = (num % 10) as u8;
        result.insert(0, (b'0' + digit) as char);
        num /= 10;
    }
    
    if n < 0 {
        result.insert(0, '-');
    }
    
    result
}

/// Initialize CSS engine
pub fn init() {
    println!("[css] CSS engine initialized");
}

/// matchMedia() helper: evaluate a media query string against
/// the fixed 1024x768 viewport (Stage 70).
pub fn media_matches_str(query: &str) -> bool {
    let mut tokenizer = Tokenizer::new(query.as_bytes());
    let tokens = tokenizer.tokenize();
    let end = tokens.len().saturating_sub(1); // drop EOF
    media_matches(&tokens[..end])
}
