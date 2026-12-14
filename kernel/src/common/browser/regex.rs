//! Stage 61 (V8 compatability): a small backtracking regular
//! expression engine (`no_std`, `alloc` only).
//!
//! Supports literals, `.`, `* + ? {n,m}` (greedy and lazy),
//! character classes (`[a-z]`, `[^...]`, `\d \w \s` and negations),
//! `^ $`, `\b \B`, groups (capturing, non-capturing `(?:...)`,
//! named `(?<name>...)` counted as capturing), alternation,
//! backreferences (`\1`), escapes (`\n \r \t \xHH \uHHHH`),
//! lookahead / lookbehind (`(?=...)`, `(?!...)`, `(?<=...)`,
//! `(?<!...)` — Stage 63), Unicode property escapes (`\p{...}`
//! / `\P{...}` — Stage 63, braces only, a small property set),
//! and the `g i m s y` flags (`u` is accepted and ignored —
//! matching is already over Unicode scalar values).
//!
//! Matching is a bounded backtracking search: each step's
//! outcomes are enumerated into a capped list (`MAX_STATES`) and
//! a step budget (`MAX_BUDGET`) aborts pathological patterns
//! instead of hanging the browser. This is deliberately not a
//! full ECMAScript regex: `\p{...}` covers only the small
//! property set in `prop_matches` (an unknown property name is
//! a compile error, as in V8), `Nd` is matched with
//! `is_numeric` (a superset), lookbehind re-tries start
//! positions within the shared step budget, and there are no
//! `sticky`-plus-`global` subtleties beyond `lastIndex`.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

/// Cap on the number of alternative states kept while matching
/// one step, and on total matcher steps per `exec`.
const MAX_STATES: usize = 512;
const MAX_BUDGET: u32 = 200_000;

/// Captures: index 0 is the whole match, 1.. are groups.
/// Char indices into the searched text (not byte indices).
pub type Caps = Vec<Option<(usize, usize)>>;

#[derive(Debug, Clone)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    pub groups: Caps,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClassItem {
    Ch(char),
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
    /// Stage 63 (regex): a Unicode property, `\p{Name}` (or
    /// `\P{Name}` when `negated`). Matched by `prop_matches`.
    Property { name: String, negated: bool },
}

#[derive(Debug, Clone)]
struct ClassData {
    negated: bool,
    items: Vec<ClassItem>,
}

#[derive(Debug, Clone)]
enum Node {
    Char(char),
    AnyChar,
    Class(ClassData),
    Start,
    End,
    WordBoundary(bool),
    Group(usize, Box<Node>),
    Backref(usize),
    /// Stage 63 (regex): `(?=...)` / `(?!...)`. A positive
    /// lookahead keeps the captures of the first successful
    /// branch (as in JS); a negative one keeps the caller's
    /// captures. Neither consumes input.
    Lookahead { node: Box<Node>, positive: bool },
    /// Stage 63 (regex): `(?<=...)` / `(?<!...)`. A positive
    /// lookbehind succeeds when the node matches some substring
    /// ending at the current position; the longest such match
    /// (the earliest start) is tried first, and its captures
    /// are kept. Neither consumes input.
    Lookbehind { node: Box<Node>, positive: bool },
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    },
}

/// JS strings are UTF-16 code units, so patterns may name
/// surrogate code points (\ud800-\udbff ranges are common in
/// real code, e.g. WPT testharness). Our text is Unicode
/// scalars, where surrogates never occur: map them to a
/// noncharacter that matches nothing in practice, rather than
/// rejecting the whole pattern.
fn scalar_or_never(v: u32) -> char {
    char::from_u32(v).unwrap_or('\u{10ffff}')
}

#[derive(Debug, Clone)]
pub struct Regex {
    pub pattern: String,
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub sticky: bool,
    root: Node,
    pub group_count: usize,
    /// Stage 63 (regex): named-group names, 0-based — index `i`
    /// is the name of group `i + 1`, or `None` when that group
    /// is unnamed. Used for the `groups` object of exec results.
    pub group_names: Vec<Option<String>>,
}

impl Regex {
    pub fn compile(pattern: &str, flags: &str) -> Result<Regex, ()> {
        let mut p = Parser {
            chars: pattern.chars().collect(),
            pos: 0,
            groups: 0,
            group_names: Vec::new(),
        };
        let root = p.parse_alt()?;
        if p.pos != p.chars.len() {
            return Err(());
        }
        let mut rx = Regex {
            pattern: String::from(pattern),
            global: false,
            ignore_case: false,
            multiline: false,
            dot_all: false,
            sticky: false,
            root,
            group_count: p.groups,
            group_names: p.group_names,
        };
        for f in flags.chars() {
            match f {
                'g' => rx.global = true,
                'i' => rx.ignore_case = true,
                'm' => rx.multiline = true,
                's' => rx.dot_all = true,
                'y' => rx.sticky = true,
                'u' | 'd' => {}
                _ => return Err(()),
            }
        }
        Ok(rx)
    }

    /// Canonical flag string, in `d g i m s u y` order (only the
    /// flags this engine tracks are emitted).
    pub fn flags_string(&self) -> String {
        let mut out = String::new();
        if self.global {
            out.push('g');
        }
        if self.ignore_case {
            out.push('i');
        }
        if self.multiline {
            out.push('m');
        }
        if self.dot_all {
            out.push('s');
        }
        if self.sticky {
            out.push('y');
        }
        out
    }

    /// First match at or after char index `from`. `sticky`
    /// (`y`) only tries exactly `from`.
    pub fn exec_from(&self, text: &str, from: usize) -> Option<Match> {
        let chars: Vec<char> = text.chars().collect();
        // Stage 63 (regex): the root is a Seq only when the
        // pattern has no top-level alternation — `a|b` parses
        // to an Alt, and the old code returned None for it
        // (found by the slice M named-group test). Wrap a
        // non-Seq root as a one-element sequence.
        let root_nodes: Vec<Node> = match &self.root {
            Node::Seq(nodes) => nodes.clone(),
            other => alloc::vec![other.clone()],
        };
        let mut start = from.min(chars.len());
        loop {
            let mut budget = MAX_BUDGET;
            let mut out: Vec<(usize, Caps)> = Vec::new();
            let caps: Caps = alloc::vec![None; self.group_count + 1];
            seq_states(
                self,
                &chars,
                &root_nodes,
                0,
                start,
                caps,
                &mut budget,
                &mut out,
            );
            if let Some((end, groups)) = out.into_iter().next() {
                return Some(Match { start, end, groups });
            }
            if self.sticky {
                return None;
            }
            if start >= chars.len() {
                return None;
            }
            start += 1;
        }
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
        || c.is_whitespace()
}

fn eq_char(rx: &Regex, a: char, b: char) -> bool {
    if a == b {
        return true;
    }
    if rx.ignore_case {
        a.to_lowercase().next() == b.to_lowercase().next()
    } else {
        false
    }
}

fn class_matches(rx: &Regex, data: &ClassData, c: char) -> bool {
    let mut hit = false;
    for item in &data.items {
        let m = match item {
            ClassItem::Ch(x) => eq_char(rx, c, *x),
            ClassItem::Range(lo, hi) => {
                let (lo, hi) = if rx.ignore_case {
                    (
                        lo.to_lowercase().next().unwrap_or(*lo),
                        hi.to_lowercase().next().unwrap_or(*hi),
                    )
                } else {
                    (*lo, *hi)
                };
                let lc = if rx.ignore_case {
                    c.to_lowercase().next().unwrap_or(c)
                } else {
                    c
                };
                lc >= lo && lc <= hi
            }
            ClassItem::Digit(neg) => (c.is_ascii_digit()) != *neg,
            ClassItem::Word(neg) => is_word(c) != *neg,
            ClassItem::Space(neg) => is_space(c) != *neg,
            // Stage 63 (regex): `\p{Name}` / `\P{Name}`.
            ClassItem::Property { name, negated } => prop_matches(name, c) != *negated,
        };
        if m {
            hit = true;
            break;
        }
    }
    hit != data.negated
}

/// Stage 63 (regex): the small `\p{...}` property set, matched
/// with Rust's `char` predicates. `Nd` is "decimal number" —
/// Rust has no such predicate, so `is_numeric` is used: a
/// superset (it also matches other numeric characters),
/// documented as a deviation. Unknown names are a compile
/// error (see `parse_escape`), so this returns `false` only
/// for names the parser accepted.
fn prop_matches(name: &str, c: char) -> bool {
    match name {
        "L" | "Letter" | "Alphabetic" => c.is_alphabetic(),
        "Lu" | "Uppercase_Letter" => c.is_uppercase(),
        "Ll" | "Lowercase_Letter" => c.is_lowercase(),
        "N" | "Number" => c.is_numeric(),
        "Nd" | "Decimal_Number" => c.is_numeric(),
        "White_Space" => c.is_whitespace(),
        "Uppercase" => c.is_uppercase(),
        "Lowercase" => c.is_lowercase(),
        "ASCII" => c.is_ascii(),
        "Any" => true,
        _ => false,
    }
}

/// Whether `name` is one of the properties this engine knows.
fn prop_known(name: &str) -> bool {
    matches!(
        name,
        "L" | "Letter"
            | "Alphabetic"
            | "Lu"
            | "Uppercase_Letter"
            | "Ll"
            | "Lowercase_Letter"
            | "N"
            | "Number"
            | "Nd"
            | "Decimal_Number"
            | "White_Space"
            | "Uppercase"
            | "Lowercase"
            | "ASCII"
            | "Any"
    )
}

/// All ways `node` can match starting at `pos` (each entry is
/// the end position plus the captures that result). Bounded by
/// `MAX_STATES` and the step `budget`.
fn node_states(
    rx: &Regex,
    text: &[char],
    node: &Node,
    pos: usize,
    caps: Caps,
    budget: &mut u32,
    out: &mut Vec<(usize, Caps)>,
) {
    if *budget == 0 || out.len() >= MAX_STATES {
        return;
    }
    *budget -= 1;
    match node {
        Node::Char(c) => {
            if pos < text.len() && eq_char(rx, text[pos], *c) {
                out.push((pos + 1, caps));
            }
        }
        Node::AnyChar => {
            if pos < text.len() && (rx.dot_all || text[pos] != '\n') {
                out.push((pos + 1, caps));
            }
        }
        Node::Class(data) => {
            if pos < text.len() && class_matches(rx, data, text[pos]) {
                out.push((pos + 1, caps));
            }
        }
        Node::Start => {
            if pos == 0 || (rx.multiline && pos > 0 && text[pos - 1] == '\n') {
                out.push((pos, caps));
            }
        }
        Node::End => {
            if pos == text.len() || (rx.multiline && pos < text.len() && text[pos] == '\n') {
                out.push((pos, caps));
            }
        }
        Node::WordBoundary(want) => {
            let before = pos > 0 && is_word(text[pos - 1]);
            let after = pos < text.len() && is_word(text[pos]);
            if (before != after) == *want {
                out.push((pos, caps));
            }
        }
        Node::Backref(n) => {
            match caps.get(*n).cloned().flatten() {
                Some((s, e)) => {
                    let len = e - s;
                    if pos + len <= text.len()
                        && (0..len).all(|i| eq_char(rx, text[pos + i], text[s + i]))
                    {
                        out.push((pos + len, caps));
                    }
                }
                // An unmatched group matches the empty string.
                None => out.push((pos, caps)),
            }
        }
        Node::Lookahead { node, positive } => {
            // Try the inner node at the current position without
            // consuming input. A positive lookahead keeps the
            // captures of the first successful branch (JS keeps
            // them); a negative one succeeds only when nothing
            // matches, keeping the caller's captures.
            let mut tmp: Vec<(usize, Caps)> = Vec::new();
            node_states(rx, text, node, pos, caps.clone(), budget, &mut tmp);
            if *positive {
                if let Some((_, c2)) = tmp.into_iter().next() {
                    out.push((pos, c2));
                }
            } else if tmp.is_empty() {
                out.push((pos, caps));
            }
        }
        Node::Lookbehind { node, positive } => {
            // Try start positions s in 0..=pos for a match ending
            // at pos (earliest start first — the longest match).
            // The step budget is shared, so a long text cannot
            // make this unbounded. If the budget runs out
            // mid-search, a negative lookbehind may wrongly
            // succeed — a bounded-engine caveat.
            let mut matched: Option<Caps> = None;
            for s in 0..=pos {
                let mut tmp: Vec<(usize, Caps)> = Vec::new();
                node_states(rx, text, node, s, caps.clone(), budget, &mut tmp);
                for (end, c2) in tmp {
                    if end == pos {
                        matched = Some(c2);
                        break;
                    }
                }
                if matched.is_some() {
                    break;
                }
            }
            if *positive {
                if let Some(c2) = matched {
                    out.push((pos, c2));
                }
            } else if matched.is_none() {
                out.push((pos, caps));
            }
        }
        Node::Group(i, inner) => {
            let mut tmp: Vec<(usize, Caps)> = Vec::new();
            node_states(rx, text, inner, pos, caps, budget, &mut tmp);
            for (end, mut c2) in tmp {
                if *i < c2.len() {
                    c2[*i] = Some((pos, end));
                }
                out.push((end, c2));
                if out.len() >= MAX_STATES {
                    return;
                }
            }
        }
        Node::Seq(nodes) => {
            seq_states(rx, text, nodes, 0, pos, caps, budget, out);
        }
        Node::Alt(branches) => {
            for branch in branches {
                node_states(rx, text, branch, pos, caps.clone(), budget, out);
                if out.len() >= MAX_STATES {
                    return;
                }
            }
        }
        Node::Repeat {
            node: inner,
            min,
            max,
            greedy,
        } => {
            // States reachable after exactly k repetitions.
            let mut by_count: Vec<Vec<(usize, Caps)>> = Vec::new();
            by_count.push(alloc::vec![(pos, caps.clone())]);
            let mut cur: Vec<(usize, Caps)> = alloc::vec![(pos, caps)];
            loop {
                let done = by_count.len() - 1;
                if let Some(m) = max {
                    if done as u32 >= *m {
                        break;
                    }
                }
                let mut next: Vec<(usize, Caps)> = Vec::new();
                for (p, c) in &cur {
                    let mut tmp: Vec<(usize, Caps)> = Vec::new();
                    node_states(rx, text, inner, *p, c.clone(), budget, &mut tmp);
                    for (end, c2) in tmp {
                        if end == *p {
                            continue; // empty match: no progress
                        }
                        next.push((end, c2));
                        if next.len() >= MAX_STATES {
                            break;
                        }
                    }
                    if next.len() >= MAX_STATES {
                        break;
                    }
                }
                if next.is_empty() {
                    break;
                }
                by_count.push(next.clone());
                cur = next;
            }
            // A minimum above what the atom can match means no
            // match at all — the old code clamped `min` down to
            // the reachable count, so `\d+` matched empty.
            let min = *min as usize;
            let top = by_count.len() - 1;
            if min > top {
                return;
            }
            if *greedy {
                let mut count = top;
                loop {
                    if count >= min {
                        for (end, c2) in &by_count[count] {
                            out.push((*end, c2.clone()));
                            if out.len() >= MAX_STATES {
                                return;
                            }
                        }
                    }
                    if count == min {
                        break;
                    }
                    count -= 1;
                }
            } else {
                for count in min..=top {
                    for (end, c2) in &by_count[count] {
                        out.push((*end, c2.clone()));
                        if out.len() >= MAX_STATES {
                            return;
                        }
                    }
                }
            }
        }
    }
}

/// All ways `nodes[idx..]` can match starting at `pos`.
fn seq_states(
    rx: &Regex,
    text: &[char],
    nodes: &[Node],
    idx: usize,
    pos: usize,
    caps: Caps,
    budget: &mut u32,
    out: &mut Vec<(usize, Caps)>,
) {
    if out.len() >= MAX_STATES || *budget == 0 {
        return;
    }
    if idx == nodes.len() {
        out.push((pos, caps));
        return;
    }
    let mut tmp: Vec<(usize, Caps)> = Vec::new();
    node_states(rx, text, &nodes[idx], pos, caps, budget, &mut tmp);
    for (end, c2) in tmp {
        seq_states(rx, text, nodes, idx + 1, end, c2, budget, out);
        if out.len() >= MAX_STATES {
            return;
        }
    }
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    groups: usize,
    group_names: Vec<Option<String>>,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.chars.get(self.pos + n).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_alt(&mut self) -> Result<Node, ()> {
        let mut branches = Vec::new();
        branches.push(self.parse_seq()?);
        while self.eat('|') {
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_seq(&mut self) -> Result<Node, ()> {
        let mut nodes = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            nodes.push(self.parse_term()?);
        }
        Ok(Node::Seq(nodes))
    }

    fn parse_term(&mut self) -> Result<Node, ()> {
        let atom = self.parse_atom()?;
        // Quantifier?
        let (min, max) = match self.peek() {
            Some('*') => {
                self.next();
                (0, None)
            }
            Some('+') => {
                self.next();
                (1, None)
            }
            Some('?') => {
                self.next();
                (0, Some(1))
            }
            Some('{') => {
                // Try `{n}`, `{n,}`, `{n,m}`; a malformed brace
                // is a literal `{` in real JS — treat it as one.
                let save = self.pos;
                self.next();
                let mut n_str = String::new();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        n_str.push(c);
                        self.next();
                    } else {
                        break;
                    }
                }
                let mut parsed: Option<(u32, Option<u32>)> = None;
                if !n_str.is_empty() {
                    let n: u32 = n_str.parse().map_err(|_| ())?;
                    if self.eat('}') {
                        parsed = Some((n, Some(n)));
                    } else if self.eat(',') {
                        let mut m_str = String::new();
                        while let Some(c) = self.peek() {
                            if c.is_ascii_digit() {
                                m_str.push(c);
                                self.next();
                            } else {
                                break;
                            }
                        }
                        if self.eat('}') {
                            if m_str.is_empty() {
                                parsed = Some((n, None));
                            } else {
                                let m: u32 = m_str.parse().map_err(|_| ())?;
                                if m < n {
                                    return Err(());
                                }
                                parsed = Some((n, Some(m)));
                            }
                        }
                    }
                }
                match parsed {
                    Some(q) => q,
                    None => {
                        self.pos = save;
                        return Ok(atom);
                    }
                }
            }
            _ => return Ok(atom),
        };
        // A `?` after a quantifier makes it lazy.
        let greedy = !self.eat('?');
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn parse_atom(&mut self) -> Result<Node, ()> {
        match self.next() {
            None => Err(()),
            Some('(') => {
                let mut capturing = true;
                // Stage 63 (regex): the name of a `(?<name>...)`
                // group, recorded for the exec `groups` object.
                let mut group_name: Option<String> = None;
                if self.peek() == Some('?') {
                    self.next();
                    match self.next() {
                        Some(':') => capturing = false,
                        // Stage 63 (regex): lookahead.
                        Some('=') => {
                            let inner = self.parse_alt()?;
                            if !self.eat(')') {
                                return Err(());
                            }
                            return Ok(Node::Lookahead {
                                node: Box::new(inner),
                                positive: true,
                            });
                        }
                        Some('!') => {
                            let inner = self.parse_alt()?;
                            if !self.eat(')') {
                                return Err(());
                            }
                            return Ok(Node::Lookahead {
                                node: Box::new(inner),
                                positive: false,
                            });
                        }
                        Some('<') => {
                            match self.peek() {
                                // Stage 63 (regex): lookbehind.
                                Some('=') => {
                                    self.next();
                                    let inner = self.parse_alt()?;
                                    if !self.eat(')') {
                                        return Err(());
                                    }
                                    return Ok(Node::Lookbehind {
                                        node: Box::new(inner),
                                        positive: true,
                                    });
                                }
                                Some('!') => {
                                    self.next();
                                    let inner = self.parse_alt()?;
                                    if !self.eat(')') {
                                        return Err(());
                                    }
                                    return Ok(Node::Lookbehind {
                                        node: Box::new(inner),
                                        positive: false,
                                    });
                                }
                                _ => {
                                    // Named group `(?<name>...)`:
                                    // counted as a capturing group;
                                    // the name is recorded.
                                    let mut name = String::new();
                                    while let Some(c) = self.next() {
                                        if c == '>' {
                                            break;
                                        }
                                        name.push(c);
                                    }
                                    group_name = Some(name);
                                }
                            }
                        }
                        _ => return Err(()),
                    }
                }
                let idx = if capturing {
                    self.groups += 1;
                    self.group_names.push(group_name);
                    self.groups
                } else {
                    0
                };
                let inner = self.parse_alt()?;
                if !self.eat(')') {
                    return Err(());
                }
                if capturing {
                    Ok(Node::Group(idx, Box::new(inner)))
                } else {
                    Ok(inner)
                }
            }
            Some('[') => Ok(Node::Class(self.parse_class()?)),
            Some('.') => Ok(Node::AnyChar),
            Some('^') => Ok(Node::Start),
            Some('$') => Ok(Node::End),
            Some('\\') => self.parse_escape(false),
            Some(c) => Ok(Node::Char(c)),
        }
    }

    /// An escape outside a character class. `in_class` escapes
    /// are handled by parse_class (where `\b` is backspace).
    fn parse_escape(&mut self, in_class: bool) -> Result<Node, ()> {
        match self.next() {
            None => Err(()),
            Some('d') => Ok(Node::Class(ClassData {
                negated: false,
                items: alloc::vec![ClassItem::Digit(false)],
            })),
            Some('D') => Ok(Node::Class(ClassData {
                negated: false,
                items: alloc::vec![ClassItem::Digit(true)],
            })),
            Some('w') => Ok(Node::Class(ClassData {
                negated: false,
                items: alloc::vec![ClassItem::Word(false)],
            })),
            Some('W') => Ok(Node::Class(ClassData {
                negated: false,
                items: alloc::vec![ClassItem::Word(true)],
            })),
            Some('s') => Ok(Node::Class(ClassData {
                negated: false,
                items: alloc::vec![ClassItem::Space(false)],
            })),
            Some('S') => Ok(Node::Class(ClassData {
                negated: false,
                items: alloc::vec![ClassItem::Space(true)],
            })),
            Some('b') if !in_class => Ok(Node::WordBoundary(true)),
            Some('B') if !in_class => Ok(Node::WordBoundary(false)),
            Some('b') => Ok(Node::Char('\u{8}')),
            // Stage 63 (regex): `\p{Name}` / `\P{Name}` — braces
            // only; an unknown property name or a missing `{` is
            // a compile error (as in V8 with the `u` flag). In a
            // class the returned Class node is spliced in by
            // parse_class.
            Some(c) if c == 'p' || c == 'P' => {
                let negated = c == 'P';
                if self.peek() != Some('{') {
                    return Err(());
                }
                self.next();
                let mut name = String::new();
                loop {
                    match self.next() {
                        Some('}') => break,
                        Some(ch) => name.push(ch),
                        None => return Err(()),
                    }
                }
                if name.is_empty() || !prop_known(&name) {
                    return Err(());
                }
                Ok(Node::Class(ClassData {
                    negated: false,
                    items: alloc::vec![ClassItem::Property { name, negated }],
                }))
            }
            Some('n') => Ok(Node::Char('\n')),
            Some('r') => Ok(Node::Char('\r')),
            Some('t') => Ok(Node::Char('\t')),
            Some('f') => Ok(Node::Char('\u{c}')),
            Some('v') => Ok(Node::Char('\u{b}')),
            Some('0') => Ok(Node::Char('\0')),
            Some('x') => {
                let h1 = self.next().ok_or(())?;
                let h2 = self.next().ok_or(())?;
                let v = u32::from_str_radix(&alloc::format!("{}{}", h1, h2), 16)
                    .map_err(|_| ())?;
                Ok(Node::Char(char::from_u32(v).ok_or(())?))
            }
            Some('u') => {
                if self.peek() == Some('{') {
                    self.next();
                    let mut hex = String::new();
                    while let Some(c) = self.next() {
                        if c == '}' {
                            break;
                        }
                        hex.push(c);
                    }
                    let v = u32::from_str_radix(&hex, 16).map_err(|_| ())?;
                    Ok(Node::Char(scalar_or_never(v)))
                } else {
                    let mut hex = String::new();
                    for _ in 0..4 {
                        hex.push(self.next().ok_or(())?);
                    }
                    let v = u32::from_str_radix(&hex, 16).map_err(|_| ())?;
                    Ok(Node::Char(scalar_or_never(v)))
                }
            }
            Some(c) if c.is_ascii_digit() => {
                // Backreference \1..\9.
                let n = c.to_digit(10).ok_or(())? as usize;
                Ok(Node::Backref(n))
            }
            Some(c) => Ok(Node::Char(c)),
        }
    }

    fn parse_class(&mut self) -> Result<ClassData, ()> {
        let negated = self.eat('^');
        let mut items: Vec<ClassItem> = Vec::new();
        // A `]` first is a literal.
        let mut first = true;
        loop {
            let c = self.peek().ok_or(())?;
            if c == ']' && !first {
                self.next();
                break;
            }
            first = false;
            // One class atom: a char or an escape class.
            let atom = if c == '\\' {
                self.next();
                match self.parse_escape(true)? {
                    Node::Char(ch) => ClassItem::Ch(ch),
                    Node::Class(data) => {
                        // \d \w \s inside a class: splice in.
                        for item in data.items {
                            items.push(item);
                        }
                        continue;
                    }
                    _ => return Err(()),
                }
            } else {
                self.next();
                ClassItem::Ch(c)
            };
            // Range? `a-z` — but a trailing `-` is literal.
            if self.peek() == Some('-')
                && !matches!(self.peek_at(1), None | Some(']'))
            {
                self.next(); // '-'
                let hi = if self.peek() == Some('\\') {
                    self.next();
                    match self.parse_escape(true)? {
                        Node::Char(ch) => ch,
                        _ => return Err(()),
                    }
                } else {
                    self.next().ok_or(())?
                };
                if let ClassItem::Ch(lo) = atom {
                    items.push(ClassItem::Range(lo, hi));
                } else {
                    return Err(());
                }
            } else {
                items.push(atom);
            }
        }
        Ok(ClassData { negated, items })
    }
}
