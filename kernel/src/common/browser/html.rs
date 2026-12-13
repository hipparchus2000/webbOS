//! HTML Parser
//!
//! Parses HTML documents into a DOM tree.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::boxed::Box;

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
}

impl Document {
    /// Get total element count
    pub fn element_count(&self) -> usize {
        self.root.count_descendants()
    }
}

/// HTML Element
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
    StartTag(String, Vec<(String, String)>),
    EndTag(String),
    Text(String),
    Comment(String),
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
        let mut result = String::new();
        while let Some(ch) = self.peek() {
            if ch == target {
                break;
            }
            result.push(ch as char);
            self.next();
        }
        result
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
                            // Comment
                            self.pos += 2; // skip '--'
                            let comment = self.consume_until(b'-');
                            self.pos += 2; // skip '-->'
                            tokens.push(Token::Comment(comment));
                        } else {
                            // Doctype
                            let content = self.consume_until(b'>');
                            tokens.push(Token::Doctype(content));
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
                        let (tag, attrs) = self.parse_start_tag();
                        let is_raw = tag == "script" || tag == "style";
                        tokens.push(Token::StartTag(tag.clone(), attrs));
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
                            let end = if tag == "script" { "</script" } else { "</style" };
                            let text = self.consume_raw_until(end);
                            if !text.trim().is_empty() {
                                tokens.push(Token::Text(text));
                            }
                        }
                    }
                } else {
                    // Text content
                    let text = self.consume_until(b'<');
                    if !text.trim().is_empty() {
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
        let mut result = String::new();
        let end_bytes = end.as_bytes();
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
            result.push(self.input[self.pos] as char);
            self.pos += 1;
        }
        result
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

    fn parse_start_tag(&mut self) -> (String, Vec<(String, String)>) {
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
        if self.peek() == Some(b'/') {
            self.next();
        }
        
        // Consume '>'
        if self.peek() == Some(b'>') {
            self.next();
        }

        (tag, attrs)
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
            value
        } else {
            let mut value = String::new();
            while let Some(ch) = self.peek() {
                if ch.is_ascii_whitespace() || ch == b'>' || ch == b'/' {
                    break;
                }
                value.push(ch as char);
                self.next();
            }
            value
        }
    }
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
}

impl DomBuilder {
    fn new() -> Self {
        Self {
            stack: Vec::new(),
            scripts: Vec::new(),
            stylesheets: Vec::new(),
            orphans: Vec::new(),
        }
    }

    fn build(mut self, tokens: &[Token]) -> Result<Document, BrowserError> {
        let mut doctype = None;

        for token in tokens {
            match token {
                Token::Doctype(dt) => {
                    doctype = Some(dt.clone());
                }
                Token::StartTag(tag, attrs) => {
                    let mut elem = Element::new(tag);
                    elem.attributes = attrs.clone();

                    // Handle special elements
                    match tag.as_str() {
                        "script" => {
                            // Extract script info
                            let src = elem.get_attr("src").map(String::from);
                            let async_ = elem.get_attr("async").is_some();
                            let defer = elem.get_attr("defer").is_some();
                            // Stage 63 (modules): type="module".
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
                            // Inline stylesheet - content will be in text child
                            self.stylesheets.push(StylesheetRef {
                                href: None,
                                content: String::new(),
                            });
                        }
                        _ => {}
                    }

                    // Void elements have no end tag and cannot have
                    // children: attach them to the parent directly
                    // instead of pushing them onto the stack. Without
                    // this, <meta> stays on the stack, swallows the
                    // following <title>/<style>, and a later </head>
                    // pops the wrong element, leaving <body> nested
                    // inside <head> (where layout drops it with head).
                    const VOID_ELEMENTS: &[&str] = &[
                        "area", "base", "br", "col", "embed", "hr",
                        "img", "input", "link", "meta", "source",
                        "track", "wbr",
                    ];
                    if VOID_ELEMENTS.contains(&tag.as_str()) {
                        if let Some(parent) = self.stack.last_mut() {
                            parent.children.push(Node::Element(elem));
                        } else {
                            // TK2-26: a void element at the top level
                            // of a bare fragment has no parent either.
                            self.orphans.push(Node::Element(elem));
                        }
                    } else {
                        self.stack.push(elem);
                    }
                }
                Token::EndTag(tag) => {
                    // Ignore stray end tags for void elements (e.g. a
                    // literal </br>): they were never pushed, so popping
                    // would remove the wrong element.
                    const VOID_ELEMENTS: &[&str] = &[
                        "area", "base", "br", "col", "embed", "hr",
                        "img", "input", "link", "meta", "source",
                        "track", "wbr",
                    ];
                    if VOID_ELEMENTS.contains(&tag.as_str()) {
                        continue;
                    }
                    if let Some(mut elem) = self.stack.pop() {
                        // Capture inline script/style content
                        match tag.as_str() {
                            "script" => {
                                if let Some(last) = self.scripts.last_mut() {
                                    if last.src.is_none() {
                                        // Inline script - get text content from children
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
                                        // Inline stylesheet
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

                        // Add to parent if exists
                        if let Some(parent) = self.stack.last_mut() {
                            parent.children.push(Node::Element(elem));
                        } else if tag == "html" {
                            // Root element
                            self.stack.push(elem);
                        } else {
                            // TK2-26: a top-level element of a bare
                            // fragment — keep it for the implicit body.
                            self.orphans.push(Node::Element(elem));
                        }
                    }
                }
                Token::Text(text) => {
                    if let Some(parent) = self.stack.last_mut() {
                        parent.children.push(Node::Text(text.clone()));
                    } else if !text.trim().is_empty() {
                        // TK2-26: top-level text in a bare fragment.
                        self.orphans.push(Node::Text(text.clone()));
                    }
                }
                Token::Comment(_) => {
                    // Ignore comments for now
                }
                Token::EOF => break,
            }
        }

        // Get root element. Unclosed elements left on the stack are
        // folded into their parents (a document that just stops
        // keeps what it has instead of dropping everything); a bare
        // fragment leaves the stack empty.
        while self.stack.len() > 1 {
            if let Some(elem) = self.stack.pop() {
                if let Some(parent) = self.stack.last_mut() {
                    parent.children.push(Node::Element(elem));
                }
            }
        }
        let mut root = if self.stack.len() == 1 {
            self.stack.pop().unwrap()
        } else {
            Element::new("html")
        };

        // TK2-26: wrap orphaned top-level nodes in an implicit body
        // (a real browser does this for bare fragments), using the
        // existing body when the document has one.
        if !self.orphans.is_empty() {
            let body_idx = root.children.iter().position(|c| {
                matches!(c, Node::Element(e) if e.tag == "body")
            });
            let idx = match body_idx {
                Some(i) => i,
                None => {
                    root.children.push(Node::Element(Element::new("body")));
                    root.children.len() - 1
                }
            };
            if let Some(Node::Element(body)) = root.children.get_mut(idx) {
                body.children.append(&mut self.orphans);
            }
        }

        Ok(Document {
            doctype,
            root,
            scripts: self.scripts,
            stylesheets: self.stylesheets,
        })
    }
}

/// Parse HTML document
pub fn parse(input: &[u8]) -> Result<Document, BrowserError> {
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
            Node::Element(e) => out.push_str(&text_content(e)),
            Node::Comment(_) => {}
        }
    }
    out
}

/// Replace an element's children with a single text node.
pub fn set_text_content(elem: &mut Element, text: &str) {
    elem.children = alloc::vec![Node::Text(String::from(text))];
}

/// Serialize an element (with its children) to HTML.
pub fn serialize_element(elem: &Element) -> String {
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

/// One compound selector: optional tag, optional #id, .classes.
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
}

fn parse_compound(s: &str) -> Compound {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut tag = String::new();
    while i < bytes.len() && bytes[i] != b'#' && bytes[i] != b'.' {
        tag.push(bytes[i] as char);
        i += 1;
    }
    let tag = if tag.is_empty() {
        None
    } else {
        Some(tag.to_ascii_lowercase())
    };
    let mut id = None;
    let mut classes = Vec::new();
    while i < bytes.len() {
        let kind = bytes[i];
        i += 1;
        let mut name = String::new();
        while i < bytes.len() && bytes[i] != b'#' && bytes[i] != b'.' {
            name.push(bytes[i] as char);
            i += 1;
        }
        if kind == b'#' {
            id = Some(name);
        } else {
            classes.push(name);
        }
    }
    Compound { tag, id, classes }
}

fn matches_compound(elem: &Element, c: &Compound) -> bool {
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
        let class_attr = elem.get_attr("class").unwrap_or("");
        let have: Vec<&str> = class_attr.split_whitespace().collect();
        for want in &c.classes {
            if !have.contains(&want.as_str()) {
                return false;
            }
        }
    }
    true
}

/// Does `elem` (with `ancestors` outermost-first) match a
/// whitespace-separated descendant selector?
fn matches_chain(elem: &Element, ancestors: &[&Element], compounds: &[Compound]) -> bool {
    if compounds.is_empty() {
        return false;
    }
    if !matches_compound(elem, &compounds[compounds.len() - 1]) {
        return false;
    }
    // Earlier compounds must match ancestors, nearest first.
    let mut anc = ancestors.len();
    for c in compounds[..compounds.len() - 1].iter().rev() {
        let mut found = false;
        while anc > 0 {
            anc -= 1;
            if matches_compound(ancestors[anc], c) {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

/// Walk all descendant elements of `elem` (not `elem` itself),
/// calling `visit` with each element, its path, and its ancestors.
fn walk_descendants<'a>(
    elem: &'a Element,
    base: &str,
    ancestors: &mut Vec<&'a Element>,
    visit: &mut dyn FnMut(&'a Element, String, &[&'a Element]),
) {
    for (i, child) in elem.children.iter().enumerate() {
        if let Node::Element(e) = child {
            let p = child_path_str(base, i);
            visit(e, p.clone(), ancestors);
            ancestors.push(e);
            walk_descendants(e, &p, ancestors, visit);
            ancestors.pop();
        }
    }
}

/// All descendants of `elem` matching `selector` (`#id`, `.class`,
/// `tag`, `tag#id`, `tag.class`, descendant chains), in document
/// order. Paths are relative to `base`.
pub fn query_all_from(elem: &Element, base: &str, selector: &str) -> Vec<String> {
    let compounds: Vec<Compound> = selector.split_whitespace().map(parse_compound).collect();
    let mut out = Vec::new();
    let mut ancestors: Vec<&Element> = Vec::new();
    walk_descendants(elem, base, &mut ancestors, &mut |e, p, anc| {
        if matches_chain(e, anc, &compounds) {
            out.push(p);
        }
    });
    out
}

/// All descendants of `elem` with the given tag (`*` matches all).
pub fn get_by_tag_from(elem: &Element, base: &str, tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ancestors: Vec<&Element> = Vec::new();
    walk_descendants(elem, base, &mut ancestors, &mut |e, p, _| {
        if tag == "*" || e.tag == tag {
            out.push(p);
        }
    });
    out
}

/// All descendants of `elem` with the given class.
pub fn get_by_class_from(elem: &Element, base: &str, class: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ancestors: Vec<&Element> = Vec::new();
    walk_descendants(elem, base, &mut ancestors, &mut |e, p, _| {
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

/// Document-wide versions (base path `""`, i.e. the root).
pub fn query_all(doc: &Document, selector: &str) -> Vec<String> {
    query_all_from(&doc.root, "", selector)
}

pub fn get_by_tag(doc: &Document, tag: &str) -> Vec<String> {
    get_by_tag_from(&doc.root, "", tag)
}

pub fn get_by_class(doc: &Document, class: &str) -> Vec<String> {
    get_by_class_from(&doc.root, "", class)
}

pub fn find_by_id(doc: &Document, id: &str) -> Option<String> {
    find_by_id_from(&doc.root, "", id)
}

pub fn find_first_tag(doc: &Document, tag: &str) -> Option<String> {
    find_first_tag_from(&doc.root, "", tag)
}
