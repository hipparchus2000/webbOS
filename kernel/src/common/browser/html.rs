//! HTML Parser
//!
//! Parses HTML documents into a DOM tree.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::browser::BrowserError;
use crate::println;

/// HTML Document
pub struct Document {
    /// Document type
    pub doctype: Option<String>,
    /// Root element (<html>)
    pub root: Element,
    /// Document scripts
    pub scripts: Vec<Script>,
    /// Document stylesheets
    pub stylesheets: Vec<StylesheetRef>,
    /// Images fetched for `content: url(...)` declarations,
    /// keyed by the url() text as written in the stylesheet
    /// or inline style. Layout makes the element/pseudo a
    /// replaced box with this image.
    pub fetched_images: Vec<(String, alloc::sync::Arc<crate::browser::image::Image>)>,
}

impl Document {
    /// Get total element count
    pub fn element_count(&self) -> usize {
        self.root.count_descendants()
    }
}

/// HTML Element
#[derive(Clone)]
pub struct Element {
    /// Tag name
    pub tag: String,
    /// Attributes
    pub attributes: Vec<(String, String)>,
    /// Child nodes
    pub children: Vec<Node>,
    /// Computed styles (filled by CSS engine)
    pub computed_styles: Vec<(String, String)>,
    /// Stage 72: decoded <img> image, filled by the browser
    /// after scripts run (None = not loaded / failed / not img).
    pub image: Option<alloc::sync::Arc<crate::browser::image::Image>>,
    /// Stage 77: the `src` value `image` was loaded from (or
    /// last attempted — failures are recorded too, so the
    /// post-load sweep does not refetch a broken URL on every
    /// timer tick). None = never attempted. JS changing `src`
    /// makes this stale, which is exactly what the sweep keys
    /// on for timer/click-added images.
    pub image_src: Option<String>,
    /// Namespace URI (createElementNS / parsed SVG/MathML);
    /// None = HTML namespace for ordinary parsed elements,
    /// Some("") is not used — null namespace is `namespace`
    /// Some with `namespace_null`... see below.
    pub namespace: Option<String>,
    /// True when explicitly created with a null namespace
    /// (createElementNS(null, ...)): namespaceURI is null,
    /// not the HTML namespace.
    pub namespace_null: bool,
    /// Namespace prefix (createElementNS qualified name), if any.
    pub prefix: Option<String>,
    /// Per-attribute namespace metadata, keyed by qualified
    /// name: (qualified name, namespace URI, prefix). Only
    /// attributes set via setAttributeNS/setAttributeNodeNS
    /// appear; plain attributes are in no namespace.
    pub attr_namespaces: Vec<(String, Option<String>, Option<String>)>,
    /// Fetched <iframe src> content: (body, content type),
    /// filled by the browser shell after navigation (like
    /// `image` for <img>). None = not fetched / no src.
    pub iframe_content: Option<(String, String)>,
}

impl Element {
    /// Create new element
    pub fn new(tag: &str) -> Self {
        Self {
            tag: String::from(tag),
            attributes: Vec::new(),
            children: Vec::new(),
            computed_styles: Vec::new(),
            image: None,
            image_src: None,
            namespace: None,
            namespace_null: false,
            prefix: None,
            attr_namespaces: Vec::new(),
            iframe_content: None,
        }
    }

    /// Get attribute value
    pub fn get_attr(&self, name: &str) -> Option<&str> {
        for (k, v) in &self.attributes {
            if k == name {
                return Some(v);
            }
        }
        None
    }

    /// Count all descendant elements
    pub fn count_descendants(&self) -> usize {
        let mut count = 1; // Self
        for child in &self.children {
            if let Node::Element(ref elem) = child {
                count += elem.count_descendants();
            }
        }
        count
    }
}

/// DOM Node
#[derive(Clone)]
pub enum Node {
    Element(Element),
    Text(String),
    Comment(String),
}

/// Script element
pub struct Script {
    /// Script source URL (if external)
    pub src: Option<String>,
    /// Script content (if inline)
    pub content: Vec<u8>,
    /// Async loading
    pub async_: bool,
    /// Deferred loading
    pub defer: bool,
    /// Stage 63 (modules): `<script type="module">` — runs as a
    /// module (its own scope, import / export allowed).
    pub is_module: bool,
}

/// Stylesheet reference
pub struct StylesheetRef {
    /// URL (if external)
    pub href: Option<String>,
    /// Inline content
    pub content: String,
}

/// HTML Token
#[derive(Debug, Clone)]
enum Token {
    Doctype(String),
    StartTag(String, Vec<(String, String)>, bool),
    EndTag(String),
    Text(String),
    Comment(String),
    /// Processing instruction: (target, data).
    ProcessingInstruction(String, String),
    EOF,
}

/// Tokenize HTML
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

    fn consume_until(&mut self, target: u8) -> String {
        // Decode UTF-8 properly: the old byte-as-char push turned
        // every non-ASCII byte into a Latin-1 char, mangling
        // e.g. a pound sign in page text, attributes and script
        // string literals into two bogus characters.
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch == target {
                break;
            }
            self.next();
        }
        String::from_utf8_lossy(&self.input[start..self.pos]).into_owned()
    }

    fn tokenize(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();

        while self.pos < self.input.len() {
            if let Some(ch) = self.peek() {
                if ch == b'<' {
                    // Parse tag
                    self.next(); // consume '<'
                    
                    if self.peek() == Some(b'!') {
                        // Doctype or comment
                        self.next(); // consume '!'
                        if self.peek() == Some(b'-') && self.input.get(self.pos + 1) == Some(&b'-') {
                            // Comment: scan to the closing "-->"
                            // (or "--!>"). The old code stopped at
                            // the first '-' and skipped only two
                            // bytes, leaving the closing '>' as a
                            // stray text node in the body — every
                            // page containing a comment (including
                            // WPT's blank.html reference) rendered
                            // a spurious '>' glyph.
                            self.pos += 2; // skip '--'
                            let start = self.pos;
                            // Abrupt closings "<!-->" and "<!--->".
                            if self.peek() == Some(b'>') {
                                self.next();
                                tokens.push(Token::Comment(String::new()));
                            } else if self.peek() == Some(b'-')
                                && self.input.get(self.pos + 1) == Some(&b'>')
                            {
                                self.pos += 2;
                                tokens.push(Token::Comment(String::new()));
                            } else {
                                let mut end = self.input.len();
                                let mut i = self.pos;
                                while i + 1 < self.input.len() {
                                    if self.input[i] == b'-'
                                        && self.input[i + 1] == b'-'
                                    {
                                        if self.input.get(i + 2) == Some(&b'>') {
                                            end = i;
                                            self.pos = i + 3;
                                            break;
                                        }
                                        if self.input.get(i + 2) == Some(&b'!')
                                            && self.input.get(i + 3) == Some(&b'>')
                                        {
                                            end = i;
                                            self.pos = i + 4;
                                            break;
                                        }
                                    }
                                    i += 1;
                                }
                                if end == self.input.len() {
                                    self.pos = self.input.len();
                                }
                                let comment = String::from_utf8_lossy(
                                    &self.input[start..end],
                                )
                                .replace('\0', "\u{fffd}");
                                tokens.push(Token::Comment(comment));
                            }
                        } else if self.input[self.pos..]
                            .starts_with(b"[CDATA[")
                        {
                            // CDATA section: literal text.
                            self.pos += 7;
                            let start = self.pos;
                            let mut end = self.input.len();
                            let mut i = self.pos;
                            while i + 2 < self.input.len() {
                                if &self.input[i..i + 3] == b"]]>"
                                {
                                    end = i;
                                    self.pos = i + 3;
                                    break;
                                }
                                i += 1;
                            }
                            if end == self.input.len() {
                                self.pos = self.input.len();
                            }
                            let text = String::from_utf8_lossy(
                                &self.input[start..end]).into_owned();
                            if !text.is_empty() {
                                tokens.push(Token::Text(text));
                            }
                        } else {
                            // Doctype (consume the closing '>'
                            // too — leaving it made a stray ">"
                            // text node the first body child of
                            // every implied-structure page, shifting
                            // layout by a line; dominant WPT
                            // reftest failure).
                            let content = self.consume_until(b'>');
                            self.next();
                            tokens.push(Token::Doctype(content));
                        }
                    } else if self.peek() == Some(b'?') {
                        // Processing instruction <?target data?>
                        // (HTML spec now parses these as PI nodes;
                        // the XML declaration <?xml ...?> is not
                        // a PI and is dropped).
                        self.next(); // consume '?'
                        let start = self.pos;
                        let mut end = self.input.len();
                        let mut i = self.pos;
                        while i + 1 < self.input.len() {
                            if self.input[i] == b'?'
                                && self.input[i + 1] == b'>'
                            {
                                end = i;
                                self.pos = i + 2;
                                break;
                            }
                            i += 1;
                        }
                        if end == self.input.len() {
                            // Unterminated: bogus comment to '>'.
                            let content = self.consume_until(b'>');
                            self.next();
                            tokens.push(Token::Comment(
                                alloc::format!("?{}", content)));
                        } else {
                            let inner = String::from_utf8_lossy(
                                &self.input[start..end])
                                .replace('\0', "\u{fffd}");
                            let inner = inner.trim_start();
                            let (target, data) = match inner
                                .find(|c: char| c.is_whitespace())
                            {
                                Some(j) => (
                                    inner[..j].to_string(),
                                    inner[j..].trim_start().to_string()),
                                None => (inner.to_string(), String::new()),
                            };
                            if !target.eq_ignore_ascii_case("xml")
                                && !target.is_empty()
                            {
                                tokens.push(
                                    Token::ProcessingInstruction(
                                        target, data));
                            }
                        }
                    } else if self.peek() == Some(b'/') {
                        // End tag
                        self.next(); // consume '/'
                        let tag = self.parse_tag_name();
                        self.consume_until(b'>');
                        self.next(); // consume '>'
                        tokens.push(Token::EndTag(tag));
                    } else {
                        // Start tag
                        let (tag, attrs, self_closing) = self.parse_start_tag();
                        let is_raw = (tag == "script" || tag == "style"
                            || tag == "textarea" || tag == "title") && !self_closing;
                        tokens.push(Token::StartTag(tag.clone(), attrs, self_closing));
                        if !self_closing
                            && (tag == "pre" || tag == "listing")
                        {
                            // HTML parsing: a newline immediately
                            // following a <pre>/<listing> start
                            // tag is stripped (it is authoring
                            // convenience, not content). Without
                            // this every such block gained a
                            // blank first line.
                            if self.input[self.pos..].starts_with(b"\r\n") {
                                self.pos += 2;
                            } else if matches!(
                                self.input.get(self.pos),
                                Some(b'\n') | Some(b'\r')
                            ) {
                                self.pos += 1;
                            }
                        }
                        if is_raw {
                            // Raw text until the matching end tag:
                            // script/style content is not HTML, and
                            // JS routinely contains `<` (e.g.
                            // `i < 5`), which the tag parser would
                            // otherwise chew into bogus attributes —
                            // and, with a char it cannot consume as
                            // a name, loop forever growing the attrs
                            // Vec until the heap is exhausted
                            // (TK-22: 192KB alloc panic on the first
                            // JS test page). The end tag itself is
                            // left for the main loop to tokenize.
                            let end = match tag.as_str() {
                                "script" => "</script",
                                "style" => "</style",
                                "textarea" => "</textarea",
                                _ => "</title",
                            };
                            let text = self.consume_raw_until(end);
                            // A newline immediately following a
                            // <textarea> start tag is stripped,
                            // as for <pre> (before entity
                            // decoding: &#10; is content).
                            let text = if tag == "textarea" {
                                text.strip_prefix("\r\n")
                                    .or_else(|| text.strip_prefix('\n'))
                                    .or_else(|| text.strip_prefix('\r'))
                                    .map(|t| t.to_string())
                                    .unwrap_or(text)
                            } else {
                                text
                            };
                            // script/style are raw text (no entity
                            // decoding); textarea/title are RCDATA
                            // (entities decoded, tags not parsed).
                            let text = if tag == "textarea" || tag == "title" {
                                decode_entities(&text)
                            } else {
                                text
                            };
                            if !text.is_empty() {
                                tokens.push(Token::Text(text));
                            }
                        }
                    }
                } else {
                    // Text content
                    let text = decode_entities(&self.consume_until(b'<'));
                    if !text.is_empty() {
                        tokens.push(Token::Text(text));
                    }
                }
            } else {
                break;
            }
        }

        tokens.push(Token::EOF);
        tokens
    }

    /// Consume raw text until `end` (case-insensitive, e.g.
    /// `"</script"`), without consuming `end` itself.
    fn consume_raw_until(&mut self, end: &str) -> String {
        let end_bytes = end.as_bytes();
        let start = self.pos;
        while self.pos < self.input.len() {
            if self.input[self.pos] == b'<' {
                let mut matches = true;
                for (i, &b) in end_bytes.iter().enumerate() {
                    match self.input.get(self.pos + i) {
                        Some(&c) if c.to_ascii_lowercase() == b => {}
                        _ => {
                            matches = false;
                            break;
                        }
                    }
                }
                if matches {
                    break;
                }
            }
            self.pos += 1;
        }
        String::from_utf8_lossy(&self.input[start..self.pos]).into_owned()
    }

    fn parse_tag_name(&mut self) -> String {
        self.consume_whitespace();
        let mut name = String::new();
        
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == b'-' {
                name.push(ch.to_ascii_lowercase() as char);
                self.next();
            } else {
                break;
            }
        }
        
        name
    }

    fn parse_start_tag(&mut self) -> (String, Vec<(String, String)>, bool) {
        let tag = self.parse_tag_name();
        let mut attrs = Vec::new();

        // Parse attributes
        loop {
            self.consume_whitespace();
            
            if self.peek() == Some(b'>') || self.peek() == Some(b'/') {
                break;
            }

            let name = self.parse_attr_name();
            // Progress guard: a char that is not a name char, `=`,
            // `>` or `/` (e.g. `+` in a malformed tag) would
            // otherwise loop forever pushing empty attributes and
            // grow the attrs Vec until the heap is exhausted.
            if name.is_empty() && !matches!(self.peek(), Some(b'=')) {
                self.next();
                continue;
            }
            let value = if self.peek() == Some(b'=') {
                self.next(); // consume '='
                self.parse_attr_value()
            } else {
                String::new()
            };

            attrs.push((name, value));
        }

        // Consume self-closing marker if present
        let mut self_closing = false;
        if self.peek() == Some(b'/') {
            self.next();
            self_closing = true;
        }

        // Consume '>'
        if self.peek() == Some(b'>') {
            self.next();
        }

        (tag, attrs, self_closing)
    }

    fn parse_attr_name(&mut self) -> String {
        let mut name = String::new();
        
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_' || ch == b':' {
                name.push(ch.to_ascii_lowercase() as char);
                self.next();
            } else {
                break;
            }
        }
        
        name
    }

    fn parse_attr_value(&mut self) -> String {
        self.consume_whitespace();
        let quote = self.peek();
        if quote == Some(b'"') || quote == Some(b'\'') {
            self.next(); // consume quote
            let value = self.consume_until(quote.unwrap());
            self.next(); // consume closing quote
            decode_entities(&value)
        } else {
            let start = self.pos;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_whitespace() || ch == b'>' {
                    break;
                }
                // A trailing '/' before '>' is the self-closing
                // marker, not part of the value.
                if ch == b'/' && self.input.get(self.pos + 1) == Some(&b'>') {
                    break;
                }
                self.next();
            }
            decode_entities(&String::from_utf8_lossy(&self.input[start..self.pos]).into_owned())
        }
    }
}

/// Decode the common HTML entities in text / attribute values
/// (`&amp; &lt; &gt; &quot; &apos; &nbsp;` and numeric `&#..;` /
/// `&#x..;`). Unknown or malformed entities are left as written.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return String::from(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let semi = tail.find(';').filter(|&j| j <= 12);
        let decoded: Option<(char, usize)> = semi.and_then(|j| {
            let body = &tail[1..j];
            let ch = match body {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{00a0}'),
                "copy" => Some('\u{00a9}'),
                "reg" => Some('\u{00ae}'),
                "trade" => Some('\u{2122}'),
                "hellip" => Some('\u{2026}'),
                "mdash" => Some('\u{2014}'),
                "ndash" => Some('\u{2013}'),
                "lsquo" => Some('\u{2018}'),
                "rsquo" => Some('\u{2019}'),
                "ldquo" => Some('\u{201c}'),
                "rdquo" => Some('\u{201d}'),
                "pound" => Some('\u{00a3}'),
                "euro" => Some('\u{20ac}'),
                "deg" => Some('\u{00b0}'),
                "middot" => Some('\u{00b7}'),
                "laquo" => Some('\u{00ab}'),
                "raquo" => Some('\u{00bb}'),
                "times" => Some('\u{00d7}'),
                "divide" => Some('\u{00f7}'),
                "plusmn" => Some('\u{00b1}'),
                "minus" => Some('\u{2212}'),
                "le" => Some('\u{2264}'),
                "ge" => Some('\u{2265}'),
                "ne" => Some('\u{2260}'),
                "rarr" => Some('\u{2192}'),
                "larr" => Some('\u{2190}'),
                "uarr" => Some('\u{2191}'),
                "darr" => Some('\u{2193}'),
                "check" => Some('\u{2713}'),
                "cross" => Some('\u{2717}'),
                "star" => Some('\u{2605}'),
                _ => {
                    if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(dec) = body.strip_prefix('#') {
                        dec.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };
            ch.map(|c| (c, j + 1))
        });
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &tail[used..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Build DOM from tokens
struct DomBuilder {
    stack: Vec<Element>,
    scripts: Vec<Script>,
    stylesheets: Vec<StylesheetRef>,
    /// Top-level nodes with no parent element (TK2-26): a bare
    /// fragment (`<h1>…</h1><p>…</p>`, no html/body wrapper) used to
    /// drop every element here, leaving an empty `<html>`. They are
    /// collected and wrapped in an implicit `<body>` at the end.
    orphans: Vec<Node>,
    /// The finished <html> root, once closed. Kept out of the
    /// stack: pushing it back there made close_to(</html>) loop
    /// forever (pop, re-attach, pop, ...).
    root: Option<Element>,
}

impl DomBuilder {
    fn new() -> Self {
        Self {
            stack: Vec::new(),
            scripts: Vec::new(),
            stylesheets: Vec::new(),
            orphans: Vec::new(),
            root: None,
        }
    }

    /// Attach a finished element to its parent (or the orphan
    /// list / root slot at the top level).
    fn attach(&mut self, elem: Element) {
        if let Some(parent) = self.stack.last_mut() {
            parent.children.push(Node::Element(elem));
        } else if elem.tag == "html" && self.root.is_none() {
            self.root = Some(elem);
        } else {
            self.orphans.push(Node::Element(elem));
        }
    }

    /// Pop elements up to and including the nearest open `tag`,
    /// folding each into its parent. Returns false when no such
    /// element is open (a stray end tag, which is ignored rather
    /// than popping the wrong element — the old builder popped
    /// one element per end tag whatever its name).
    fn close_to(&mut self, tag: &str) -> bool {
        let Some(pos) = self.stack.iter().rposition(|e| e.tag == tag) else {
            return false;
        };
        while self.stack.len() > pos {
            let elem = self.stack.pop().unwrap();
            let is_target = self.stack.len() == pos;
            if is_target && (elem.tag == "script" || elem.tag == "style") {
                self.capture_raw(&elem);
            }
            self.attach(elem);
        }
        true
    }

    /// Record inline script/style text into the script/stylesheet
    /// lists (the entries were pushed at the start tag).
    fn capture_raw(&mut self, elem: &Element) {
        match elem.tag.as_str() {
            "script" => {
                if let Some(last) = self.scripts.last_mut() {
                    if last.src.is_none() {
                        let mut content = Vec::new();
                        for child in &elem.children {
                            if let Node::Text(text) = child {
                                content.extend_from_slice(text.as_bytes());
                            }
                        }
                        last.content = content;
                    }
                }
            }
            "style" => {
                if let Some(last) = self.stylesheets.last_mut() {
                    if last.href.is_none() {
                        let mut content = String::new();
                        for child in &elem.children {
                            if let Node::Text(text) = child {
                                content.push_str(text);
                            }
                        }
                        last.content = content;
                    }
                }
            }
            _ => {}
        }
    }

    /// Implied end tags: a start tag that closes an open element
    /// of the given kinds (`<li>` closes `<li>`, a block closes
    /// `<p>`, `<td>` closes `<td>`, ...). Only the innermost
    /// matching open element is closed, and only when nothing
    /// but phrasing content sits above it — approximated by
    /// scanning down to the nearest scope boundary.
    fn implied_close(&mut self, incoming: &str) {
        const P_CLOSERS: &[&str] = &[
            "address", "article", "aside", "blockquote", "div", "dl",
            "fieldset", "figure", "footer", "form", "h1", "h2", "h3",
            "h4", "h5", "h6", "header", "hr", "main", "nav", "ol",
            "p", "pre", "section", "table", "ul",
        ];
        let closes: &[&str] = match incoming {
            "li" => &["li", "p"],
            "dt" | "dd" => &["dt", "dd", "p"],
            "td" | "th" => &["td", "th"],
            "tr" => &["td", "th", "tr"],
            "thead" | "tbody" | "tfoot" => &["td", "th", "tr", "thead", "tbody", "tfoot"],
            "option" => &["option"],
            "optgroup" => &["option", "optgroup"],
            "body" => &["head"],
            _ if P_CLOSERS.contains(&incoming) => &["p"],
            _ => &[],
        };
        if closes.is_empty() {
            return;
        }
        // Close repeatedly (a <tr> closes an open <td> then <tr>).
        loop {
            let mut target: Option<&str> = None;
            for e in self.stack.iter().rev() {
                if closes.contains(&e.tag.as_str()) {
                    target = Some(match e.tag.as_str() {
                        "li" => "li", "p" => "p", "dt" => "dt", "dd" => "dd",
                        "td" => "td", "th" => "th", "tr" => "tr",
                        "thead" => "thead", "tbody" => "tbody",
                        "tfoot" => "tfoot", "option" => "option",
                        "optgroup" => "optgroup", _ => "head",
                    });
                    break;
                }
                // Scope boundaries stop the scan.
                if matches!(e.tag.as_str(),
                    "html" | "body" | "table" | "ul" | "ol" | "select" | "button")
                {
                    break;
                }
            }
            match target {
                Some(t) => {
                    if !self.close_to(t) {
                        break;
                    }
                }
                None => break,
            }
        }
    }

    fn build(mut self, tokens: &[Token]) -> Result<Document, BrowserError> {
        let mut doctype = None;
        const VOID_ELEMENTS: &[&str] = &[
            "area", "base", "br", "col", "embed", "hr",
            "img", "input", "link", "meta", "source",
            "track", "wbr",
        ];

        for token in tokens {
            match token {
                Token::Doctype(dt) => {
                    doctype = Some(dt.clone());
                }
                Token::StartTag(tag, attrs, self_closing) => {
                    self.implied_close(tag);
                    let mut elem = Element::new(tag);
                    elem.attributes = attrs.clone();
                    // Foreign content: <svg>/<math> subtrees are
                    // in the SVG/MathML namespace; HTML
                    // integration points (foreignObject &c.)
                    // switch their children back to HTML.
                    elem.namespace = match tag.as_str() {
                        "svg" => Some(String::from(
                            "http://www.w3.org/2000/svg")),
                        "math" => Some(String::from(
                            "http://www.w3.org/1998/Math/MathML")),
                        _ => match self.stack.last() {
                            Some(parent)
                                if matches!(parent.tag.as_str(),
                                    "foreignObject" | "desc" | "title"
                                    | "annotation-xml") => None,
                            Some(parent) => parent.namespace.clone(),
                            None => None,
                        },
                    };

                    match tag.as_str() {
                        "script" => {
                            let src = elem.get_attr("src").map(String::from);
                            let async_ = elem.get_attr("async").is_some();
                            let defer = elem.get_attr("defer").is_some();
                            let is_module = elem.get_attr("type") == Some("module");
                            self.scripts.push(Script {
                                src,
                                content: Vec::new(),
                                async_,
                                defer,
                                is_module,
                            });
                        }
                        "link" => {
                            if elem.get_attr("rel") == Some("stylesheet") {
                                let href = elem.get_attr("href").map(String::from);
                                self.stylesheets.push(StylesheetRef {
                                    href,
                                    content: String::new(),
                                });
                            }
                        }
                        "style" => {
                            self.stylesheets.push(StylesheetRef {
                                href: None,
                                content: String::new(),
                            });
                        }
                        _ => {}
                    }

                    // Void and self-closing elements attach
                    // directly; without this <meta> stayed on the
                    // stack and swallowed following siblings.
                    if VOID_ELEMENTS.contains(&tag.as_str()) || *self_closing {
                        if let Some(parent) = self.stack.last_mut() {
                            parent.children.push(Node::Element(elem));
                        } else {
                            self.orphans.push(Node::Element(elem));
                        }
                    } else {
                        self.stack.push(elem);
                    }
                }
                Token::EndTag(tag) => {
                    if VOID_ELEMENTS.contains(&tag.as_str()) {
                        continue;
                    }
                    self.close_to(tag);
                }
                Token::Text(text) => {
                    if let Some(parent) = self.stack.last_mut() {
                        // Merge with a preceding text sibling so
                        // childNodes is not fragmented.
                        match parent.children.last_mut() {
                            Some(Node::Text(prev)) => prev.push_str(text),
                            _ => parent.children.push(Node::Text(text.clone())),
                        }
                    } else if !text.trim().is_empty() {
                        self.orphans.push(Node::Text(text.clone()));
                    }
                }
                Token::Comment(c) => {
                    // Comments are DOM nodes (childNodes,
                    // innerHTML); layout/render skip them.
                    if let Some(parent) = self.stack.last_mut() {
                        parent.children.push(Node::Comment(c.clone()));
                    } else {
                        self.orphans.push(Node::Comment(c.clone()));
                    }
                }
                Token::ProcessingInstruction(target, data) => {
                    let mut elem = Element::new("#pi");
                    set_attr(&mut elem, "target", target);
                    if !data.is_empty() {
                        elem.children.push(Node::Text(data.clone()));
                    }
                    if let Some(parent) = self.stack.last_mut() {
                        parent.children.push(Node::Element(elem));
                    } else {
                        self.orphans.push(Node::Element(elem));
                    }
                }

                Token::EOF => break,
            }
        }

        // Fold unclosed elements into their parents; a bare
        // fragment leaves the stack empty.
        while self.stack.len() > 1 {
            let elem = self.stack.pop().unwrap();
            if elem.tag == "script" || elem.tag == "style" {
                self.capture_raw(&elem);
            }
            if let Some(parent) = self.stack.last_mut() {
                parent.children.push(Node::Element(elem));
            }
        }
        let mut root = if let Some(root) = self.root.take() {
            root
        } else if self.stack.len() == 1 {
            let elem = self.stack.pop().unwrap();
            if elem.tag == "html" {
                elem
            } else {
                self.orphans.push(Node::Element(elem));
                Element::new("html")
            }
        } else {
            Element::new("html")
        };

        // Normalise to html > head + body (HTML tree
        // construction): head-content elements (title/meta/
        // link/base/style) that appear before any body content
        // belong in an implicit head, everything else in the
        // body. Without this, a page omitting <head>/<body>
        // rendered shifted by a line versus the same page with
        // them explicit (the dominant WPT reftest failure:
        // 0% pass on explicit-vs-implied structure pairs).
        normalize_head_body(&mut root, &mut self.orphans);

        Ok(Document {
            doctype,
            root,
            scripts: self.scripts,
            stylesheets: self.stylesheets,
            fetched_images: Vec::new(),
        })
    }
}


/// Move stray children of <html> and orphaned top-level nodes
/// into an implicit <head>/<body> pair, in document order.
fn normalize_head_body(root: &mut Element, orphans: &mut Vec<Node>) {
    const HEAD_CONTENT: &[&str] =
        &["title", "meta", "link", "base", "style", "noscript", "script", "template"];
    let mut head: Option<Element> = None;
    let mut body: Option<Element> = None;
    let mut stray: Vec<Node> = Vec::new();
    for child in root.children.drain(..) {
        match child {
            Node::Element(e) if e.tag == "head" && head.is_none() => {
                head = Some(e);
            }
            Node::Element(e) if e.tag == "body" && body.is_none() => {
                body = Some(e);
            }
            other => stray.push(other),
        }
    }
    // Orphans are top-level nodes outside <html>; they came
    // before/after it in the source. Leading head content
    // still belongs in the head. A top-level <head>/<body> with
    // no <html> wrapper is the real head/body, not content to
    // nest inside an implicit one (nesting doubled the body
    // margin: implicit body > explicit body, 16px instead of 8).
    let mut all_stray = core::mem::take(orphans);
    all_stray.append(&mut stray);
    let mut body_started = body
        .as_ref()
        .map(|b| !b.children.is_empty())
        .unwrap_or(false);
    for node in all_stray {
        match node {
            Node::Element(e) if e.tag == "head" => {
                match &mut head {
                    None => head = Some(e),
                    Some(existing) => {
                        for attr in e.attributes {
                            if existing.get_attr(&attr.0).is_none() {
                                existing.attributes.push(attr);
                            }
                        }
                        existing.children.extend(e.children);
                    }
                }
            }
            Node::Element(e) if e.tag == "body" => {
                body_started = true;
                match &mut body {
                    None => body = Some(e),
                    Some(existing) => {
                        // Second <body>: attributes merge onto the
                        // first, children flow into it.
                        for attr in e.attributes {
                            if existing.get_attr(&attr.0).is_none() {
                                existing.attributes.push(attr);
                            }
                        }
                        existing.children.extend(e.children);
                    }
                }
            }
            node => {
                let is_head_content = matches!(&node,
                    Node::Element(e) if HEAD_CONTENT.contains(&e.tag.as_str()));
                let is_blank_text = matches!(&node,
                    Node::Text(t) if t.trim().is_empty());
                // Comments do not start the body: head content
                // after a comment still belongs in the head.
                if matches!(node, Node::Comment(_)) && !body_started {
                    head.get_or_insert_with(|| Element::new("head"))
                        .children
                        .push(node);
                    continue;
                }
                if !body_started && is_head_content {
                    head.get_or_insert_with(|| Element::new("head"))
                        .children
                        .push(node);
                } else if !body_started
                    && is_blank_text
                    && head.as_ref().map(|h| h.children.is_empty()).unwrap_or(true)
                {
                    // Whitespace before any content: dropped, as in
                    // explicit-structure documents it lands in head.
                    continue;
                } else {
                    body_started = true;
                    body.get_or_insert_with(|| Element::new("body"))
                        .children
                        .push(node);
                }
            }
        }
    }
    root.children
        .push(Node::Element(head.unwrap_or_else(|| Element::new("head"))));
    root.children
        .push(Node::Element(body.unwrap_or_else(|| Element::new("body"))));
}

/// Parse HTML document
pub fn parse(input: &[u8]) -> Result<Document, BrowserError> {
    // A UTF-8 BOM is an encoding signature, not content.
    let input = input.strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(input);
    let mut tokenizer = Tokenizer::new(input);
    let tokens = tokenizer.tokenize();
    
    let builder = DomBuilder::new();
    builder.build(&tokens)
}

/// Initialize HTML parser
pub fn init() {
    println!("[html] HTML parser initialized");
}

/// Create a simple test document
pub fn create_test_document() -> Document {
    let mut html = Element::new("html");
    let mut head = Element::new("head");
    let mut body = Element::new("body");
    
    // Add title
    let mut title = Element::new("title");
    title.children.push(Node::Text(String::from("WebbOS Browser")));
    head.children.push(Node::Element(title));
    
    // Add heading
    let mut h1 = Element::new("h1");
    h1.children.push(Node::Text(String::from("Welcome to WebbOS!")));
    body.children.push(Node::Element(h1));
    
    // Add paragraph
    let mut p = Element::new("p");
    p.children.push(Node::Text(String::from("This is a test page.")));
    body.children.push(Node::Element(p));
    
    html.children.push(Node::Element(head));
    html.children.push(Node::Element(body));
    
    Document {
        doctype: Some(String::from("html")),
        root: html,
        scripts: Vec::new(),
        stylesheets: Vec::new(),
        fetched_images: Vec::new(),
    }
}

/// ---- DOM helpers for the JavaScript engine (TK-22) ----
///
/// Elements are addressed by *path*: slash-separated indices into
/// `children` from the document root — `""` is the root `<html>`
/// element, `"0/2"` is the third child of the first child, and so
/// on. Paths are resolved fresh on every access.
/// Navigate from an element by a relative path of child indices.
pub fn element_at_in<'a>(elem: &'a Element, rel: &str) -> Option<&'a Element> {
    if rel.is_empty() {
        return Some(elem);
    }
    let mut cur = elem;
    for part in rel.split('/') {
        let i: usize = part.parse().ok()?;
        match cur.children.get(i)? {
            Node::Element(e) => cur = e,
            _ => return None,
        }
    }
    Some(cur)
}

/// Mutable version of `element_at_in`.
pub fn element_at_in_mut<'a>(elem: &'a mut Element, rel: &str) -> Option<&'a mut Element> {
    if rel.is_empty() {
        return Some(elem);
    }
    let mut cur = elem;
    for part in rel.split('/') {
        let i: usize = part.parse().ok()?;
        match cur.children.get_mut(i)? {
            Node::Element(e) => cur = e,
            _ => return None,
        }
    }
    Some(cur)
}

/// The element at an absolute path from the document root.
pub fn element_at<'a>(doc: &'a Document, path: &str) -> Option<&'a Element> {
    element_at_in(&doc.root, path)
}

/// Mutable version of `element_at`.
pub fn element_at_mut<'a>(doc: &'a mut Document, path: &str) -> Option<&'a mut Element> {
    element_at_in_mut(&mut doc.root, path)
}

/// Set an attribute (replace if present, else append).
pub fn set_attr(elem: &mut Element, name: &str, value: &str) {
    for (k, v) in elem.attributes.iter_mut() {
        if k == name {
            *v = String::from(value);
            return;
        }
    }
    elem.attributes.push((String::from(name), String::from(value)));
}

/// All text under an element, recursively.
pub fn text_content(elem: &Element) -> String {
    let mut out = String::new();
    for child in &elem.children {
        match child {
            Node::Text(t) => out.push_str(t),
            // #-tagged pseudo-elements (PI, doctype, comment
            // holders) do not contribute to textContent.
            Node::Element(e) if !e.tag.starts_with('#') => {
                out.push_str(&text_content(e))
            }
            Node::Comment(_) => {}
            Node::Element(_) => {}
        }
    }
    out
}

/// Replace an element's children with a single text node.
pub fn set_text_content(elem: &mut Element, text: &str) {
    elem.children = if text.is_empty() {
        Vec::new()
    } else {
        alloc::vec![Node::Text(String::from(text))]
    };
}

/// Serialize an element (with its children) to HTML.
pub fn serialize_element(elem: &Element) -> String {
    if elem.tag == "#pi" {
        let target = elem.get_attr("target").unwrap_or("");
        let data = text_content(elem);
        return if data.is_empty() {
            alloc::format!("<?{}?>", target)
        } else {
            alloc::format!("<?{} {}?>", target, data)
        };
    }
    if elem.tag == "#comment" {
        return alloc::format!("<!--{}-->", text_content(elem));
    }
    if elem.tag == "#text" {
        return escape_text(&text_content(elem));
    }
    let mut out = String::from("<");
    out.push_str(&elem.tag);
    for (k, v) in &elem.attributes {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&escape_attr(v));
        out.push('"');
    }
    out.push('>');
    out.push_str(&serialize_children(elem));
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr",
    ];
    if !VOID.contains(&elem.tag.as_str()) {
        out.push_str("</");
        out.push_str(&elem.tag);
        out.push('>');
    }
    out
}

/// Serialize an element's children to HTML.
pub fn serialize_children(elem: &Element) -> String {
    let mut out = String::new();
    for child in &elem.children {
        match child {
            Node::Element(e) => out.push_str(&serialize_element(e)),
            Node::Text(t) => out.push_str(&escape_text(t)),
            Node::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
        }
    }
    out
}

fn escape_text(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

fn escape_attr(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// Parse an HTML fragment (for `innerHTML = ...`) into nodes, by
/// parsing it wrapped in `<html><body>...</body></html>` and taking
/// the body's children.
pub fn parse_fragment(html: &str) -> Vec<Node> {
    let wrapped = alloc::format!("<html><body>{}</body></html>", html);
    match parse(wrapped.as_bytes()) {
        Ok(mut doc) => {
            for child in doc.root.children.drain(..) {
                if let Node::Element(e) = child {
                    if e.tag == "body" {
                        return e.children;
                    }
                }
            }
            Vec::new()
        }
        Err(_) => Vec::new(),
    }
}

/// Child path: parent path + node index within the parent.
fn child_path_str(parent: &str, index: usize) -> String {
    if parent.is_empty() {
        alloc::format!("{}", index)
    } else {
        alloc::format!("{}/{}", parent, index)
    }
}

/// ---- Selectors ----
///
/// Supported: comma lists; descendant / child (`>`) / adjacent
/// (`+`) / general sibling (`~`) combinators; tag, `*`, `#id`,
/// `.class`; attribute `[a]`, `[a=v]`, `[a*=v]`, `[a^=v]`,
/// `[a$=v]`, `[a~=v]`, `[a|=v]` (quoted or bare values, optional
/// `i` flag); `:scope`, `:root`, `:checked`, `:disabled`,
/// `:enabled`, `:first-child`, `:last-child`, `:only-child`,
/// `:nth-child(an+b|odd|even|n)`, `:nth-last-child(...)`,
/// `:first-of-type`, `:last-of-type`, `:only-of-type`,
/// `:nth-of-type(...)`, `:empty`, `:not(...)`, `:is(...)` /
/// `:matches(...)` / `:where(...)`, `:has(...)` (descendant or
/// `>`-relative). Pseudo-elements (`::before` etc.) match their
/// element. Unknown pseudo-classes match nothing.

#[derive(Clone, Copy, PartialEq)]
enum Combinator {
    Descendant,
    Child,
    Adjacent,
    Sibling,
}

#[derive(Clone)]
struct AttrSel {
    name: String,
    op: Option<String>,
    value: String,
    insensitive: bool,
}

#[derive(Clone)]
enum Pseudo {
    Scope,
    Root,
    Checked,
    Disabled,
    Enabled,
    FirstChild,
    LastChild,
    OnlyChild,
    NthChild(i64, i64, bool), // a, b, from_end
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthOfType(i64, i64, bool),
    Empty,
    Not(Vec<Complex>),
    Is(Vec<Complex>),
    Has(Vec<Complex>, bool), // child_only
    Never,
}

#[derive(Clone)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<AttrSel>,
    pseudos: Vec<Pseudo>,
}

#[derive(Clone)]
struct Complex {
    /// (combinator linking this compound to the previous one,
    /// compound); the first entry's combinator is ignored.
    parts: Vec<(Combinator, Compound)>,
}

/// Split on `sep` at bracket/paren depth 0, respecting quotes.
fn split_top_level(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut cur = String::new();
    let mut escaped = false;
    for c in s.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        if c == '\\' && quote.is_none() {
            cur.push(c);
            escaped = true;
            continue;
        }
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    cur.push(c);
                }
                '[' | '(' => {
                    depth += 1;
                    cur.push(c);
                }
                ']' | ')' => {
                    depth -= 1;
                    cur.push(c);
                }
                c if c == sep && depth == 0 => {
                    out.push(cur.trim().to_string());
                    cur = String::new();
                }
                _ => cur.push(c),
            },
        }
    }
    let last = cur.trim().to_string();
    if !last.is_empty() || !out.is_empty() {
        out.push(last);
    }
    out.into_iter().filter(|p| !p.is_empty()).collect()
}

fn parse_nth(arg: &str) -> (i64, i64) {
    let a = arg.trim().to_ascii_lowercase().replace(' ', "");
    match a.as_str() {
        "odd" => return (2, 1),
        "even" => return (2, 0),
        _ => {}
    }
    if let Some(npos) = a.find('n') {
        let (coef, rest) = a.split_at(npos);
        let coef = match coef {
            "" | "+" => 1,
            "-" => -1,
            c => c.parse::<i64>().unwrap_or(0),
        };
        let b = if rest.len() > 1 {
            rest[1..].parse::<i64>().unwrap_or(0)
        } else {
            0
        };
        (coef, b)
    } else {
        (0, a.parse::<i64>().unwrap_or(0))
    }
}

fn nth_matches(a: i64, b: i64, pos1: i64) -> bool {
    // pos1 is 1-based; exists n >= 0 with a*n + b == pos1.
    if a == 0 {
        return pos1 == b;
    }
    let d = pos1 - b;
    d % a == 0 && d / a >= 0
}


/// Consume a CSS escape at chars[*i] == '\\' (hex escape with
/// optional whitespace terminator, or literal character).
/// NUL/surrogates/out-of-range become U+FFFD.
fn read_css_escape(chars: &[char], i: &mut usize) -> Option<char> {
    *i += 1;
    let c = *chars.get(*i)?;
    if matches!(c, '\n' | '\r' | '\u{000C}') {
        return None;
    }
    if c.is_ascii_hexdigit() {
        let mut value: u32 = 0;
        let mut digits = 0;
        while digits < 6 {
            match chars.get(*i) {
                Some(d) if d.is_ascii_hexdigit() => {
                    value = value * 16 + d.to_digit(16).unwrap_or(0);
                    *i += 1;
                    digits += 1;
                }
                _ => break,
            }
        }
        match chars.get(*i) {
            Some('\r') => {
                *i += 1;
                if chars.get(*i) == Some(&'\n') {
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

fn unescape_css(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            if let Some(ch) = read_css_escape(&chars, &mut i) {
                out.push(ch);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn parse_attr_sel(inner: &str) -> Option<AttrSel> {
    let inner = inner.trim();
    // Find the operator.
    let bytes = inner.as_bytes();
    let mut i = 0usize;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':' | b'.'))
    {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    let name = inner[..i].to_ascii_lowercase();
    let rest = inner[i..].trim();
    if rest.is_empty() {
        return Some(AttrSel { name, op: None, value: String::new(), insensitive: false });
    }
    let (op, after) = if let Some(r) = rest.strip_prefix("*=") {
        ("*=", r)
    } else if let Some(r) = rest.strip_prefix("^=") {
        ("^=", r)
    } else if let Some(r) = rest.strip_prefix("$=") {
        ("$=", r)
    } else if let Some(r) = rest.strip_prefix("~=") {
        ("~=", r)
    } else if let Some(r) = rest.strip_prefix("|=") {
        ("|=", r)
    } else if let Some(r) = rest.strip_prefix('=') {
        ("=", r)
    } else {
        return None;
    };
    let after = after.trim();
    let (value, insensitive) = if after.starts_with('"') || after.starts_with('\'') {
        let q = after.chars().next().unwrap();
        let end = after[1..].find(q).map(|j| j + 1).unwrap_or(after.len());
        let v = String::from(&after[1..end]);
        let tail = after[end + 1..].trim().to_ascii_lowercase();
        (v, tail == "i")
    } else {
        let mut parts = after.split_whitespace();
        let v = String::from(parts.next().unwrap_or(""));
        let ins = parts.next().map(|t| t.eq_ignore_ascii_case("i")).unwrap_or(false);
        (v, ins)
    };
    Some(AttrSel { name, op: Some(String::from(op)), value: unescape_css(&value), insensitive })
}

fn parse_compound(s: &str) -> Compound {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    let mut tag = String::new();
    while i < chars.len()
        && (chars[i].is_ascii_alphanumeric()
            || matches!(chars[i], '-' | '_' | '*' | '\\')
            || (chars[i] as u32) >= 0x80)
    {
        if chars[i] == '\\' && i + 1 < chars.len() {
            match read_css_escape(&chars, &mut i) {
                Some(ch) => tag.push(ch),
                None => break,
            }
        } else {
            tag.push(chars[i]);
            i += 1;
        }
    }
    let mut comp = Compound {
        tag: if tag.is_empty() { None } else { Some(tag.to_ascii_lowercase()) },
        id: None,
        classes: Vec::new(),
        attrs: Vec::new(),
        pseudos: Vec::new(),
    };
    let read_name = |chars: &Vec<char>, i: &mut usize| -> String {
        let mut name = String::new();
        while *i < chars.len() {
            let c = chars[*i];
            if c == '\\' {
                if *i + 1 >= chars.len() {
                    // Escape at EOF: U+FFFD (CSS Syntax).
                    name.push('\u{FFFD}');
                    *i += 1;
                } else {
                    match read_css_escape(chars, i) {
                        Some(ch) => name.push(ch),
                        None => break,
                    }
                }
            } else if c == '\0' {
                name.push('\u{FFFD}');
                *i += 1;
            } else if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') || (c as u32) >= 0x80 {
                name.push(c);
                *i += 1;
            } else {
                break;
            }
        }
        name
    };
    while i < chars.len() {
        match chars[i] {
            '#' => {
                i += 1;
                comp.id = Some(read_name(&chars, &mut i));
            }
            '.' => {
                i += 1;
                comp.classes.push(read_name(&chars, &mut i));
            }
            '[' => {
                // Find matching ']' respecting quotes.
                let mut j = i + 1;
                let mut quote: Option<char> = None;
                while j < chars.len() {
                    match quote {
                        Some(q) => {
                            if chars[j] == q {
                                quote = None;
                            }
                        }
                        None => match chars[j] {
                            '"' | '\'' => quote = Some(chars[j]),
                            ']' => break,
                            _ => {}
                        },
                    }
                    j += 1;
                }
                let inner: String = chars[i + 1..j.min(chars.len())].iter().collect();
                if let Some(a) = parse_attr_sel(&inner) {
                    comp.attrs.push(a);
                } else {
                    comp.pseudos.push(Pseudo::Never);
                }
                i = if j < chars.len() { j + 1 } else { j };
            }
            ':' => {
                i += 1;
                let pseudo_element = if i < chars.len() && chars[i] == ':' {
                    i += 1;
                    true
                } else {
                    false
                };
                let name = read_name(&chars, &mut i).to_ascii_lowercase();
                let mut arg: Option<String> = None;
                if i < chars.len() && chars[i] == '(' {
                    let mut depth = 0i32;
                    let start = i + 1;
                    let mut j = i;
                    while j < chars.len() {
                        match chars[j] {
                            '(' => depth += 1,
                            ')' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    arg = Some(chars[start..j.min(chars.len())].iter().collect());
                    i = if j < chars.len() { j + 1 } else { j };
                }
                if pseudo_element {
                    continue; // ::before etc. match the element
                }
                let arg = arg.unwrap_or_default();
                let pseudo = match name.as_str() {
                    "scope" => Pseudo::Scope,
                    "root" => Pseudo::Root,
                    "checked" => Pseudo::Checked,
                    "disabled" => Pseudo::Disabled,
                    "enabled" => Pseudo::Enabled,
                    "first-child" => Pseudo::FirstChild,
                    "last-child" => Pseudo::LastChild,
                    "only-child" => Pseudo::OnlyChild,
                    "first-of-type" => Pseudo::FirstOfType,
                    "last-of-type" => Pseudo::LastOfType,
                    "only-of-type" => Pseudo::OnlyOfType,
                    "empty" => Pseudo::Empty,
                    "nth-child" => {
                        let (a, b) = parse_nth(&arg);
                        Pseudo::NthChild(a, b, false)
                    }
                    "nth-last-child" => {
                        let (a, b) = parse_nth(&arg);
                        Pseudo::NthChild(a, b, true)
                    }
                    "nth-of-type" => {
                        let (a, b) = parse_nth(&arg);
                        Pseudo::NthOfType(a, b, false)
                    }
                    "nth-last-of-type" => {
                        let (a, b) = parse_nth(&arg);
                        Pseudo::NthOfType(a, b, true)
                    }
                    "not" => Pseudo::Not(parse_selector_list(&arg)),
                    "is" | "matches" | "where" => Pseudo::Is(parse_selector_list(&arg)),
                    "has" => {
                        let t = arg.trim();
                        if let Some(rest) = t.strip_prefix('>') {
                            Pseudo::Has(parse_selector_list(rest), true)
                        } else {
                            Pseudo::Has(parse_selector_list(t), false)
                        }
                    }
                    "link" | "visited" | "any-link" => Pseudo::Is(parse_selector_list("a[href]")),
                    // Interactive-state pseudos cannot be true in a
                    // static match here; :hover/:focus etc. match
                    // nothing rather than everything.
                    _ => Pseudo::Never,
                };
                comp.pseudos.push(pseudo);
            }
            _ => {
                i += 1;
            }
        }
    }
    comp
}

fn parse_complex(s: &str) -> Complex {
    // Tokenize into compounds and combinators at depth 0.
    let chars: Vec<char> = s.chars().collect();
    let mut parts: Vec<(Combinator, Compound)> = Vec::new();
    let mut cur = String::new();
    let mut pending = Combinator::Descendant;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut i = 0usize;
    let flush = |cur: &mut String, pending: Combinator, parts: &mut Vec<(Combinator, Compound)>| {
        let t = cur.trim_matches(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000C}')).to_string();
        if !t.is_empty() {
            parts.push((pending, parse_compound(&t)));
        }
        cur.clear();
    };
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\\' => {
                    // Copy the whole escape verbatim so its
                    // whitespace terminator does not split the
                    // compound.
                    cur.push(c);
                    i += 1;
                    let mut digits = 0;
                    while i < chars.len() && digits < 6 && chars[i].is_ascii_hexdigit() {
                        cur.push(chars[i]);
                        i += 1;
                        digits += 1;
                    }
                    if digits > 0 {
                        if i < chars.len()
                            && matches!(chars[i], ' ' | '\t' | '\n' | '\r' | '\u{000C}')
                        {
                            let ws = chars[i];
                            cur.push(ws);
                            i += 1;
                            if ws == '\r' && i < chars.len() && chars[i] == '\n' {
                                cur.push('\n');
                                i += 1;
                            }
                        }
                    } else if i < chars.len() {
                        cur.push(chars[i]);
                        i += 1;
                    }
                    continue;
                }
                '"' | '\'' => {
                    quote = Some(c);
                    cur.push(c);
                }
                '[' | '(' => {
                    depth += 1;
                    cur.push(c);
                }
                ']' | ')' => {
                    depth -= 1;
                    cur.push(c);
                }
                '>' | '+' | '~' if depth == 0 => {
                    flush(&mut cur, pending, &mut parts);
                    pending = match c {
                        '>' => Combinator::Child,
                        '+' => Combinator::Adjacent,
                        _ => Combinator::Sibling,
                    };
                }
                c if matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{000C}')
                    && depth == 0 =>
                {
                    if !cur.trim_matches(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000C}')).is_empty() {
                        flush(&mut cur, pending, &mut parts);
                        pending = Combinator::Descendant;
                    }
                }
                _ => cur.push(c),
            },
        }
        i += 1;
    }
    flush(&mut cur, pending, &mut parts);
    Complex { parts }
}

fn parse_selector_list(s: &str) -> Vec<Complex> {
    split_top_level(s, ',').iter().map(|p| parse_complex(p)).collect()
}

/// One element in a matching chain: the element, its parent
/// (None at the scope/root), and its index within the parent's
/// children (node index, for sibling combinators).
struct Frame<'a> {
    elem: &'a Element,
    parent: Option<&'a Element>,
    index: usize,
    is_scope: bool,
}

fn element_siblings<'a>(frame: &Frame<'a>) -> Vec<&'a Element> {
    match frame.parent {
        Some(p) => p
            .children
            .iter()
            .filter_map(|n| match n {
                Node::Element(e) => Some(e),
                _ => None,
            })
            .collect(),
        None => vec![frame.elem],
    }
}

fn matches_compound(frame: &Frame, ancestors: &[Frame], c: &Compound) -> bool {
    let elem = frame.elem;
    if let Some(t) = &c.tag {
        if t != "*" && elem.tag != *t {
            return false;
        }
    }
    if let Some(id) = &c.id {
        if elem.get_attr("id") != Some(id.as_str()) {
            return false;
        }
    }
    if !c.classes.is_empty() {
        let have: Vec<&str> = elem.get_attr("class").unwrap_or("").split_whitespace().collect();
        for want in &c.classes {
            if !have.contains(&want.as_str()) {
                return false;
            }
        }
    }
    for a in &c.attrs {
        let Some(raw) = elem.get_attr(&a.name) else {
            return false;
        };
        if let Some(op) = &a.op {
            let (have, want) = if a.insensitive {
                (raw.to_ascii_lowercase(), a.value.to_ascii_lowercase())
            } else {
                (String::from(raw), a.value.clone())
            };
            let ok = match op.as_str() {
                "=" => have == want,
                "*=" => !want.is_empty() && have.contains(&want),
                "^=" => !want.is_empty() && have.starts_with(&want),
                "$=" => !want.is_empty() && have.ends_with(&want),
                "~=" => have.split_whitespace().any(|w| w == want),
                "|=" => have == want || have.starts_with(&alloc::format!("{}-", want)),
                _ => false,
            };
            if !ok {
                return false;
            }
        }
    }
    for p in &c.pseudos {
        if !matches_pseudo(frame, ancestors, p) {
            return false;
        }
    }
    true
}

/// HTML "disabled" concept: own disabled attribute on a
/// disableable element, an option in a disabled optgroup, or
/// a form control descended from a disabled fieldset without
/// being inside that fieldset's first legend element child.
fn is_disabled(elem: &Element, ancestors: &[Frame]) -> bool {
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
                if parent.elem.tag == "optgroup"
                    && parent.elem.get_attr("disabled").is_some()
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
        if anc.elem.tag == "fieldset"
            && anc.elem.get_attr("disabled").is_some()
        {
            // Child of the fieldset on the path to elem.
            let child = if i + 1 < ancestors.len() {
                ancestors[i + 1].elem
            } else {
                elem
            };
            let first_legend = anc.elem.children.iter().find_map(|n| {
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

fn matches_pseudo(frame: &Frame, ancestors: &[Frame], p: &Pseudo) -> bool {
    let elem = frame.elem;
    match p {
        Pseudo::Never => false,
        Pseudo::Scope => frame.is_scope,
        Pseudo::Root => frame.parent.is_none() && elem.tag == "html",
        Pseudo::Checked => {
            elem.get_attr("checked").is_some()
                || elem.get_attr("selected").is_some()
                || elem.get_attr("__checked").is_some()
        }
        Pseudo::Disabled => is_disabled(elem, ancestors),
        Pseudo::Enabled => {
            // Hyperlinks are :enabled; form controls are
            // :enabled when not disabled.
            (matches!(elem.tag.as_str(), "a" | "area" | "link")
                && elem.get_attr("href").is_some())
                || (matches!(elem.tag.as_str(),
                        "button" | "input" | "select" | "textarea"
                        | "optgroup" | "option" | "fieldset")
                    && !is_disabled(elem, ancestors))
        }
        Pseudo::Empty => elem.children.iter().all(|n| match n {
            Node::Text(t) => t.is_empty(),
            Node::Element(_) => false,
            Node::Comment(_) => true,
        }),
        Pseudo::FirstChild | Pseudo::LastChild | Pseudo::OnlyChild
        | Pseudo::NthChild(..) => {
            let sibs = element_siblings(frame);
            let pos = sibs.iter().position(|e| core::ptr::eq(*e, elem)).unwrap_or(0) as i64 + 1;
            let total = sibs.len() as i64;
            match p {
                Pseudo::FirstChild => pos == 1,
                Pseudo::LastChild => pos == total,
                Pseudo::OnlyChild => total == 1,
                Pseudo::NthChild(a, b, from_end) => {
                    nth_matches(*a, *b, if *from_end { total - pos + 1 } else { pos })
                }
                _ => unreachable!(),
            }
        }
        Pseudo::FirstOfType | Pseudo::LastOfType | Pseudo::OnlyOfType
        | Pseudo::NthOfType(..) => {
            let sibs: Vec<&Element> = element_siblings(frame)
                .into_iter()
                .filter(|e| e.tag == elem.tag)
                .collect();
            let pos = sibs.iter().position(|e| core::ptr::eq(*e, elem)).unwrap_or(0) as i64 + 1;
            let total = sibs.len() as i64;
            match p {
                Pseudo::FirstOfType => pos == 1,
                Pseudo::LastOfType => pos == total,
                Pseudo::OnlyOfType => total == 1,
                Pseudo::NthOfType(a, b, from_end) => {
                    nth_matches(*a, *b, if *from_end { total - pos + 1 } else { pos })
                }
                _ => unreachable!(),
            }
        }
        Pseudo::Not(list) => !list.iter().any(|cx| matches_complex(frame, ancestors, cx)),
        Pseudo::Is(list) => list.iter().any(|cx| matches_complex(frame, ancestors, cx)),
        Pseudo::Has(list, child_only) => {
            // Any descendant (or direct child) matching the list,
            // with this element as its scope/ancestor.
            fn search(
                elem: &Element,
                list: &[Complex],
                child_only: bool,
                depth: usize,
            ) -> bool {
                for (i, child) in elem.children.iter().enumerate() {
                    if let Node::Element(e) = child {
                        let frame = Frame { elem: e, parent: Some(elem), index: i, is_scope: false };
                        if list.iter().any(|cx| matches_complex(&frame, &[], cx)) {
                            return true;
                        }
                        if !child_only && depth < 64 && search(e, list, child_only, depth + 1) {
                            return true;
                        }
                    }
                }
                false
            }
            search(elem, list, *child_only, 0)
        }
    }
}

/// Does `frame` (with `ancestors`, outermost first, not including
/// frame itself) match a complex selector? Sibling combinators
/// look at preceding element siblings of the relevant frame;
/// their own ancestors are the same chain (an approximation that
/// is exact for the common cases).
fn matches_complex(frame: &Frame, ancestors: &[Frame], cx: &Complex) -> bool {
    if cx.parts.is_empty() {
        return false;
    }
    match_part(frame, ancestors, cx, cx.parts.len() - 1)
}

fn match_part(frame: &Frame, ancestors: &[Frame], cx: &Complex, part: usize) -> bool {
    if !matches_compound(frame, ancestors, &cx.parts[part].1) {
        return false;
    }
    if part == 0 {
        return true;
    }
    match cx.parts[part].0 {
        Combinator::Child => match ancestors.last() {
            Some(parent) => match_part(parent, &ancestors[..ancestors.len() - 1], cx, part - 1),
            None => false,
        },
        Combinator::Descendant => {
            for i in (0..ancestors.len()).rev() {
                if match_part(&ancestors[i], &ancestors[..i], cx, part - 1) {
                    return true;
                }
            }
            false
        }
        Combinator::Adjacent | Combinator::Sibling => {
            let Some(parent) = frame.parent else {
                return false;
            };
            // Preceding element siblings, nearest first.
            let mut prev: Vec<Frame> = Vec::new();
            for (i, child) in parent.children.iter().enumerate() {
                if i >= frame.index {
                    break;
                }
                if let Node::Element(e) = child {
                    prev.push(Frame { elem: e, parent: Some(parent), index: i, is_scope: false });
                }
            }
            if cx.parts[part].0 == Combinator::Adjacent {
                match prev.last() {
                    Some(sib) => match_part(sib, ancestors, cx, part - 1),
                    None => false,
                }
            } else {
                prev.iter().rev().any(|sib| match_part(sib, ancestors, cx, part - 1))
            }
        }
    }
}

fn matches_any(frame: &Frame, ancestors: &[Frame], list: &[Complex]) -> bool {
    list.iter().any(|cx| matches_complex(frame, ancestors, cx))
}

/// Walk descendants of `elem`, visiting (element, path, frame,
/// ancestors). The scope element itself is ancestors[0] for its
/// children (so `:scope > .x` works) but is not visited.
fn walk_descendants<'a>(
    elem: &'a Element,
    base: &str,
    ancestors: &mut Vec<Frame<'a>>,
    visit: &mut dyn FnMut(&'a Element, String, &Frame<'a>, &[Frame<'a>]),
) {
    for (i, child) in elem.children.iter().enumerate() {
        if let Node::Element(e) = child {
            let p = child_path_str(base, i);
            let frame = Frame { elem: e, parent: Some(elem), index: i, is_scope: false };
            visit(e, p.clone(), &frame, ancestors);
            ancestors.push(Frame { elem: e, parent: Some(elem), index: i, is_scope: false });
            walk_descendants(e, &p, ancestors, visit);
            ancestors.pop();
        }
    }
}

/// All descendants of `elem` matching `selector`, in document
/// order. Paths are relative to `base` (the scope element's own
/// path). The scope element is `:scope`; compounds cannot match
/// ancestors above the scope (a real browser evaluates against
/// the whole document, then filters — noted approximation).
pub fn query_all_from(elem: &Element, base: &str, selector: &str) -> Vec<String> {
    let list = parse_selector_list(selector);
    let mut out = Vec::new();
    let mut ancestors: Vec<Frame> = vec![Frame {
        elem,
        parent: None,
        index: 0,
        is_scope: true,
    }];
    walk_descendants(elem, base, &mut ancestors, &mut |_e, p, frame, anc| {
        if matches_any(frame, anc, &list) {
            out.push(p);
        }
    });
    out
}

/// Does the element at `path` in `doc` match `selector`
/// (`element.matches(...)`)? Ancestors are the real chain from
/// the root, so descendant/child combinators work.
pub fn matches_path(doc: &Document, path: &str, selector: &str) -> bool {
    let list = parse_selector_list(selector);
    // Build the frame chain root -> ... -> target.
    let mut frames: Vec<Frame> = Vec::new();
    let mut cur = &doc.root;
    frames.push(Frame { elem: cur, parent: None, index: 0, is_scope: false });
    if !path.is_empty() {
        for part in path.split('/') {
            let Ok(i) = part.parse::<usize>() else { return false };
            match cur.children.get(i) {
                Some(Node::Element(e)) => {
                    frames.push(Frame { elem: e, parent: Some(cur), index: i, is_scope: false });
                    cur = e;
                }
                _ => return false,
            }
        }
    }
    let (target, ancestors) = frames.split_last().unwrap();
    // :scope in matches() is the element itself.
    let target = Frame { elem: target.elem, parent: target.parent, index: target.index, is_scope: true };
    matches_any(&target, ancestors, &list)
}

/// Nearest ancestor-or-self of the element at `path` matching
/// `selector` (`element.closest(...)`), as a path.
pub fn closest_path(doc: &Document, path: &str, selector: &str) -> Option<String> {
    let mut cur = String::from(path);
    loop {
        if matches_path(doc, &cur, selector) {
            return Some(cur);
        }
        if cur.is_empty() {
            return None;
        }
        cur = match cur.rfind('/') {
            Some(i) => String::from(&cur[..i]),
            None => String::new(),
        };
    }
}

/// All descendants of `elem` with the given tag (`*` matches all).
pub fn get_by_tag_from(elem: &Element, base: &str, tag: &str) -> Vec<String> {
    let tag = tag.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut ancestors: Vec<Frame> = Vec::new();
    walk_descendants(elem, base, &mut ancestors, &mut |e, p, _f, _a| {
        if tag == "*" || e.tag == tag {
            out.push(p);
        }
    });
    out
}

/// All descendants of `elem` with the given class.
pub fn get_by_class_from(elem: &Element, base: &str, class: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ancestors: Vec<Frame> = Vec::new();
    walk_descendants(elem, base, &mut ancestors, &mut |e, p, _f, _a| {
        let have: Vec<&str> = e.get_attr("class").unwrap_or("").split_whitespace().collect();
        if have.contains(&class) {
            out.push(p);
        }
    });
    out
}

/// First descendant of `elem` with the given id.
pub fn find_by_id_from(elem: &Element, base: &str, id: &str) -> Option<String> {
    fn search(elem: &Element, base: &str, id: &str) -> Option<String> {
        for (i, child) in elem.children.iter().enumerate() {
            if let Node::Element(e) = child {
                let p = child_path_str(base, i);
                if e.get_attr("id") == Some(id) {
                    return Some(p.clone());
                }
                if let Some(found) = search(e, &p, id) {
                    return Some(found);
                }
            }
        }
        None
    }
    search(elem, base, id)
}

/// First descendant of `elem` with the given tag.
pub fn find_first_tag_from(elem: &Element, base: &str, tag: &str) -> Option<String> {
    fn search(elem: &Element, base: &str, tag: &str) -> Option<String> {
        for (i, child) in elem.children.iter().enumerate() {
            if let Node::Element(e) = child {
                let p = child_path_str(base, i);
                if e.tag == tag {
                    return Some(p.clone());
                }
                if let Some(found) = search(e, &p, tag) {
                    return Some(found);
                }
            }
        }
        None
    }
    search(elem, base, tag)
}

/// Document-wide versions (base path `""`, i.e. the root). The
/// root element itself is a candidate for query/tag/class/id
/// searches (`document.querySelector('html')` finds it), unlike
/// the element-scoped versions which exclude the scope.
pub fn query_all(doc: &Document, selector: &str) -> Vec<String> {
    let mut out = Vec::new();
    if matches_path(doc, "", selector) {
        out.push(String::new());
    }
    out.extend(query_all_from(&doc.root, "", selector));
    out
}

pub fn get_by_tag(doc: &Document, tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    if tag == "*" || doc.root.tag == tag.to_ascii_lowercase() {
        out.push(String::new());
    }
    out.extend(get_by_tag_from(&doc.root, "", tag));
    out
}

pub fn get_by_class(doc: &Document, class: &str) -> Vec<String> {
    let mut out = Vec::new();
    let have: Vec<&str> = doc.root.get_attr("class").unwrap_or("").split_whitespace().collect();
    if have.contains(&class) {
        out.push(String::new());
    }
    out.extend(get_by_class_from(&doc.root, "", class));
    out
}

pub fn find_by_id(doc: &Document, id: &str) -> Option<String> {
    if doc.root.get_attr("id") == Some(id) {
        return Some(String::new());
    }
    find_by_id_from(&doc.root, "", id)
}

pub fn find_first_tag(doc: &Document, tag: &str) -> Option<String> {
    if doc.root.tag == tag {
        return Some(String::new());
    }
    find_first_tag_from(&doc.root, "", tag)
}

/// Deep/shallow clone of an element (`cloneNode`). A shallow
/// clone drops children; computed styles and the decoded image
/// are not carried over (the clone re-styles/re-loads).
pub fn clone_element(elem: &Element, deep: bool) -> Element {
    Element {
        tag: elem.tag.clone(),
        attributes: elem.attributes.clone(),
        // CharacterData clones keep their data even when shallow.
        children: if deep
            || matches!(elem.tag.as_str(), "#text" | "#comment" | "#pi")
        {
            elem.children.clone()
        } else {
            Vec::new()
        },
        // Inline styles set via el.style and the decoded image
        // are part of the node state a clone carries.
        computed_styles: elem.computed_styles.clone(),
        image: elem.image.clone(),
        image_src: elem.image_src.clone(),
        namespace: elem.namespace.clone(),
        namespace_null: elem.namespace_null,
        prefix: elem.prefix.clone(),
        attr_namespaces: elem.attr_namespaces.clone(),
        iframe_content: None,
    }
}
