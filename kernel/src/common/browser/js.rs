//! JavaScript Engine — tree-walking interpreter (TK-22, full JS).
//!
//! Language: comments, && || ?? === !== **, ternary, for / for-in /
//! for-of / do-while / switch / try-catch-finally / throw, break /
//! continue / return (unwinding via `Flow`), template literals,
//! arrow functions and function expressions, object method shorthand,
//! index access, member/compound assignment, ++/--, typeof / void /
//! in / instanceof / new (limited, for Object/Array/String/Number/
//! Boolean/Error and user constructors), string escapes incl \u,
//! closures capturing their defining scope (shared `Arc<RefCell>`
//! scopes and objects — mutation is by reference, not by clone).
//!
//! Builtins: console.log/error/warn (real, to serial), Math, String /
//! Array / Number / Object methods, JSON.stringify/parse, parseInt /
//! parseFloat / isNaN / isFinite, String() / Number() / Boolean(),
//! Array.isArray.
//!
//! DOM: a persistent `JsContext` owned by `Browser` (created on
//! navigate, shared across all `<script>` blocks in order, so
//! functions survive between scripts) exposes `document` / `window`,
//! getElementById / querySelector(All) / getElementsByTagName /
//! getElementsByClassName, createElement / appendChild / removeChild,
//! textContent / innerHTML / innerText, attributes, `style`,
//! addEventListener + onclick, and click / load events.
//!
//! NOT implemented (deliberately out of scope): classes, async/await,
//! generators, regex literals, setTimeout / setInterval, fetch /
//! XMLHttpRequest, modules / import / export, Proxy / Reflect,
//! Symbol / Map / Set / Promise, `document.write`, WebAssembly
//! execution (the WASM engine is still a parser with execution
//! stubbed — see `wasm.rs`). `==` / `!=` compare stringified
//! values (a simplification of loose equality); `var` declares in
//! the current block scope rather than hoisting to the function;
//! DOM node identity is by tree path, so a wrapper obtained before
//! a sibling is inserted/removed can go stale.
//!
//! Attribution: webbOS was written by AI (Kimi), not Jeff.

use alloc::string::String;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::collections::BTreeMap;
use spin::Mutex;

use crate::browser::html;
use crate::browser::BrowserError;
use crate::println;

/// JavaScript value types. Objects, arrays and functions are shared
/// by reference (`Arc<Mutex<..>>` / `Arc<..>`) so mutation through one
/// alias is visible through the others — the old clone-by-value
/// `Object` broke that (e.g. pushing to an array inside a function
/// never stuck, and closures could not share state).
#[derive(Debug, Clone)]
pub enum Value {
    Undefined,
    Null,
    Boolean(bool),
    Number(f64),
    String(String),
    Object(Arc<Mutex<JsObject>>),
    Array(Arc<Mutex<Vec<Value>>>),
    Function(Arc<Function>),
}

/// A reference to a DOM node, by tree path (see `html::element_at`).
/// Detached nodes created by `document.createElement` live in
/// `JsContext::detached` under keys like `"d3"` until appended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomRef {
    Document,
    Window,
    /// Path from the document root, e.g. `""` (root) or `"0/2/1"`,
    /// or a detached key like `"d3"`.
    Element(String),
    /// The `style` object of the element at this path.
    Style(String),
}

/// JavaScript object
#[derive(Debug)]
pub struct JsObject {
    pub properties: BTreeMap<String, Value>,
    /// DOM node this object wraps, if any.
    pub dom: Option<DomRef>,
    /// Constructor name, for `instanceof` on user constructors.
    pub ctor: Option<String>,
}

impl JsObject {
    pub fn new() -> Self {
        Self { properties: BTreeMap::new(), dom: None, ctor: None }
    }

    pub fn get(&self, key: &str) -> Value {
        self.properties.get(key).cloned().unwrap_or(Value::Undefined)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.properties.insert(String::from(key), value);
    }
}

/// Native function signature. `kind` disambiguates shared
/// implementations (e.g. which String method); `this` is the
/// receiver; `args` are the evaluated arguments.
pub type NativeFn = fn(&mut JsContext, u32, Value, Vec<Value>) -> Result<Value, JsErr>;

/// JavaScript function: user-defined (params + body + captured
/// scope) or native (a Rust function pointer).
#[derive(Debug)]
pub struct Function {
    pub name: String,
    pub params: Vec<String>,
    pub body: Vec<Statement>,
    pub captured: Option<Arc<Scope>>,
    pub native: Option<NativeFn>,
    pub kind: u32,
}

impl Function {
    pub fn user(name: String, params: Vec<String>, body: Vec<Statement>, captured: Arc<Scope>) -> Self {
        Self { name, params, body, captured: Some(captured), native: None, kind: 0 }
    }

    pub fn native(name: &str, kind: u32, f: NativeFn) -> Self {
        Self {
            name: String::from(name),
            params: Vec::new(),
            body: Vec::new(),
            captured: None,
            native: Some(f),
            kind,
        }
    }
}

/// A lexical scope: variables plus a link to the enclosing scope.
/// Shared by `Arc` so a closure keeps its defining scope alive and
/// mutations are visible to every holder.
#[derive(Debug)]
pub struct Scope {
    pub vars: Mutex<BTreeMap<String, Value>>,
    pub parent: Option<Arc<Scope>>,
}

impl Scope {
    pub fn new(parent: Option<Arc<Scope>>) -> Arc<Scope> {
        Arc::new(Scope { vars: Mutex::new(BTreeMap::new()), parent })
    }

    pub fn get(&self, name: &str) -> Option<Value> {
        if let Some(v) = self.vars.lock().get(name) {
            return Some(v.clone());
        }
        match &self.parent {
            Some(p) => p.get(name),
            None => None,
        }
    }

    /// Assign to an existing binding up the chain, if one exists.
    pub fn set_existing(&self, name: &str, value: Value) -> bool {
        if self.vars.lock().contains_key(name) {
            self.vars.lock().insert(String::from(name), value);
            return true;
        }
        match &self.parent {
            Some(p) => p.set_existing(name, value),
            None => false,
        }
    }
}

/// Errors inside evaluation. `Throw` is a JS exception value being
/// propagated (caught by `try/catch`); `Browser` is a hard failure
/// (parse error, recursion limit).
#[derive(Debug)]
pub enum JsErr {
    Browser(BrowserError),
    Throw(Value),
}

impl From<BrowserError> for JsErr {
    fn from(e: BrowserError) -> Self {
        JsErr::Browser(e)
    }
}

/// How a statement finished: normally, or by unwinding the stack.
#[derive(Debug)]
pub enum Flow {
    /// Fell through; the value is the statement's value (usually
    /// `Undefined`, the last expression value for a block).
    Normal(Value),
    Return(Value),
    Break,
    Continue,
    Throw(Value),
}

/// Simple float truncation (since f64::trunc is not available in no_std)
fn trunc_f64(n: f64) -> f64 {
    if n.is_nan() || n.is_infinite() {
        return n;
    }
    let int_part = n as i64;
    if n >= 0.0 || n == int_part as f64 {
        int_part as f64
    } else {
        // For negative numbers, we need to subtract 1
        (int_part - 1) as f64
    }
}

/// `Math.floor` (core has no `floor` in this build-std config).
fn floor_js(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x.abs() >= 9.0e15 {
        return x;
    }
    let t = trunc_f64(x);
    if x < 0.0 && x != t {
        t - 1.0
    } else {
        t
    }
}

/// `Math.ceil` (same reason as `floor_js`).
fn ceil_js(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x.abs() >= 9.0e15 {
        return x;
    }
    let t = trunc_f64(x);
    if x > 0.0 && x != t {
        t + 1.0
    } else {
        t
    }
}

/// JS `Math.round`: half rounds toward +Infinity (so -2.5 -> -2).
/// (core has no `round` in this build-std configuration.)
fn round_js(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x.abs() >= 9.0e15 {
        return x;
    }
    trunc_f64(x + 0.5)
}

/// Integer power by repeated squaring (core has no `powi` here).
fn powi_approx(base: f64, exp: i32) -> f64 {
    if exp == 0 {
        return 1.0;
    }
    if base == 0.0 {
        return if exp > 0 { 0.0 } else { f64::INFINITY };
    }
    let neg = exp < 0;
    let mut e = (exp as i64).abs() as u64;
    let mut result = 1.0f64;
    let mut b = base;
    while e > 0 {
        if e & 1 == 1 {
            result *= b;
        }
        b *= b;
        e >>= 1;
    }
    if neg {
        1.0 / result
    } else {
        result
    }
}

/// Convert integer to string
fn int_to_string(n: i64) -> String {
    if n == 0 {
        return String::from("0");
    }
    if n == i64::MIN {
        return String::from("-9223372036854775808");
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

/// Format a number the way JS `Number.prototype.toString` does for
/// the common cases (the old code printed `"0.0"` for every
/// non-integer). Integers print exactly; other finite values use
/// core's shortest float formatting; NaN / Infinity are named.
pub fn fmt_number(n: f64) -> String {
    if n.is_nan() {
        return String::from("NaN");
    }
    if n.is_infinite() {
        return if n > 0.0 { String::from("Infinity") } else { String::from("-Infinity") };
    }
    if n == 0.0 {
        return String::from("0");
    }
    if n == trunc_f64(n) && n.abs() < 1e15 {
        return int_to_string(n as i64);
    }
    alloc::format!("{}", n)
}

/// `ln` for x > 0, via exponent extraction + atanh series. core has
/// no `ln` (std-only), and `Math.pow` / `**` with a non-integer
/// exponent need it.
fn ln_approx(x: f64) -> f64 {
    const LN2: f64 = 0.6931471805599453;
    if x <= 0.0 {
        return f64::NAN;
    }
    let bits = x.to_bits();
    let e = (((bits >> 52) & 0x7ff) as i32) - 1023;
    // Mantissa in [1, 2).
    let m = f64::from_bits((bits & !(0x7ffu64 << 52)) | (1023u64 << 52));
    // ln(m) = 2 * atanh((m-1)/(m+1)); |(m-1)/(m+1)| <= 1/3 here.
    let z = (m - 1.0) / (m + 1.0);
    let z2 = z * z;
    let mut term = z;
    let mut sum = z;
    let mut denom = 1.0f64;
    for _ in 0..8 {
        term *= z2;
        denom += 2.0;
        sum += term / denom;
    }
    e as f64 * LN2 + 2.0 * sum
}

/// `exp` via range reduction + Taylor series.
fn exp_approx(x: f64) -> f64 {
    const LN2: f64 = 0.6931471805599453;
    if x > 709.0 {
        return f64::INFINITY;
    }
    if x < -745.0 {
        return 0.0;
    }
    let k = round_js(x / LN2) as i32;
    let r = x - k as f64 * LN2;
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    for i in 1..13 {
        term *= r / i as f64;
        sum += term;
    }
    sum * powi_approx(2.0, k)
}

/// `base ** exp`. Integer exponents use `powi`; anything else goes
/// through exp/ln. Returns NaN for a negative base with a
/// non-integer exponent, like JS.
pub fn pow_approx(base: f64, exp: f64) -> f64 {
    if exp == trunc_f64(exp) && exp.abs() < 1024.0 {
        return powi_approx(base, exp as i32);
    }
    if base < 0.0 {
        return f64::NAN;
    }
    if base == 0.0 {
        return if exp > 0.0 { 0.0 } else { f64::INFINITY };
    }
    exp_approx(exp * ln_approx(base))
}

/// Square root by Newton iteration (core has no `sqrt` in this
/// build-std configuration — verified by build failure if assumed).
fn sqrt_approx(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 || x.is_infinite() {
        return x;
    }
    let mut y = x;
    for _ in 0..40 {
        y = (y + x / y) / 2.0;
    }
    y
}

impl Value {
    /// Convert to string (JS `String(v)` / `toString` semantics for
    /// primitives; arrays join with commas).
    pub fn to_string(&self) -> String {
        match self {
            Value::Undefined => String::from("undefined"),
            Value::Null => String::from("null"),
            Value::Boolean(b) => String::from(if *b { "true" } else { "false" }),
            Value::Number(n) => fmt_number(*n),
            Value::String(s) => s.clone(),
            Value::Object(o) => {
                let o = o.lock();
                match &o.dom {
                    Some(DomRef::Element(_)) => String::from("[object HTML Element]"),
                    Some(DomRef::Document) => String::from("[object HTMLDocument]"),
                    Some(DomRef::Window) => String::from("[object Window]"),
                    _ => String::from("[object Object]"),
                }
            }
            Value::Array(a) => {
                // Clone first: a self-referential array would
                // deadlock a non-reentrant lock while stringifying.
                let a = a.lock().clone();
                let parts: Vec<String> = a.iter().map(|v| match v {
                    Value::Undefined | Value::Null => String::new(),
                    _ => v.to_string(),
                }).collect();
                parts.join(",")
            }
            Value::Function(f) => alloc::format!("function {}() {{ [native code] }}", f.name),
        }
    }

    /// Convert to number (JS `Number(v)` semantics, simplified).
    pub fn to_number(&self) -> f64 {
        match self {
            Value::Undefined => f64::NAN,
            Value::Null => 0.0,
            Value::Boolean(b) => if *b { 1.0 } else { 0.0 },
            Value::Number(n) => *n,
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    0.0
                } else if t.eq_ignore_ascii_case("infinity") || t == "+Infinity" {
                    f64::INFINITY
                } else if t == "-Infinity" {
                    f64::NEG_INFINITY
                } else {
                    parse_js_number(t).unwrap_or(f64::NAN)
                }
            }
            Value::Object(_) | Value::Array(_) | Value::Function(_) => f64::NAN,
        }
    }

    /// Check if truthy
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Boolean(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::String(s) => !s.is_empty(),
            Value::Object(_) | Value::Array(_) | Value::Function(_) => true,
        }
    }

    /// `typeof` result.
    pub fn type_of(&self) -> &'static str {
        match self {
            Value::Undefined => "undefined",
            Value::Null => "object",
            Value::Boolean(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Object(_) => "object",
            Value::Array(_) => "object",
            Value::Function(_) => "function",
        }
    }
}

/// Parse a JS numeric literal: decimal (with `.` / exponent), hex
/// `0x..`, binary `0b..`, octal `0o..`. Returns None if not numeric.
fn parse_js_number(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.len() >= 2 && (t.starts_with("0x") || t.starts_with("0X")) {
        let mut v: f64 = 0.0;
        for ch in t[2..].chars() {
            let d = ch.to_digit(16)? as f64;
            v = v * 16.0 + d;
        }
        return Some(v);
    }
    if t.len() >= 2 && (t.starts_with("0b") || t.starts_with("0B")) {
        let mut v: f64 = 0.0;
        for ch in t[2..].chars() {
            if ch != '0' && ch != '1' {
                return None;
            }
            v = v * 2.0 + (ch as u8 - b'0') as f64;
        }
        return Some(v);
    }
    if t.len() >= 2 && (t.starts_with("0o") || t.starts_with("0O")) {
        let mut v: f64 = 0.0;
        for ch in t[2..].chars() {
            let d = ch.to_digit(8)? as f64;
            v = v * 8.0 + d;
        }
        return Some(v);
    }
    t.parse::<f64>().ok()
}

/// Strict equality (`===`): same type and value; objects/arrays/
/// functions compare by identity; NaN is never equal to anything.
pub fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) => true,
        (Value::Null, Value::Null) => true,
        (Value::Boolean(x), Value::Boolean(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => Arc::ptr_eq(x, y),
        (Value::Array(x), Value::Array(y)) => Arc::ptr_eq(x, y),
        (Value::Function(x), Value::Function(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

/// Make a plain object from (key, value) pairs.
fn make_object(props: Vec<(String, Value)>) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    for (k, v) in props {
        o.lock().set(&k, v);
    }
    Value::Object(o)
}

/// Make a native function value.
fn native_fn(name: &str, kind: u32, f: NativeFn) -> Value {
    Value::Function(Arc::new(Function::native(name, kind, f)))
}

/// Make an array value.
fn make_array(items: Vec<Value>) -> Value {
    Value::Array(Arc::new(Mutex::new(items)))
}

/// Evaluation context: the scope stack, the DOM, the console output
/// buffer, and the RNG state. One context lives per page (owned by
/// `Browser`, created on navigate) so functions and globals survive
/// across all `<script>` blocks of that page, in order.
pub struct JsContext {
    /// Global scope (bottom of the chain).
    pub global: Arc<Scope>,
    /// Scope stack; the last entry is the current scope.
    scopes: Vec<Arc<Scope>>,
    /// The page's document, shared with the Browser.
    pub dom: Option<Arc<Mutex<html::Document>>>,
    /// DOM wrapper objects, cached by path key so listeners and
    /// extra properties survive across accesses.
    wrappers: BTreeMap<String, Arc<Mutex<JsObject>>>,
    /// Detached elements from `document.createElement`, by key.
    detached: BTreeMap<u32, html::Element>,
    next_detached: u32,
    /// Cached `window` / `document` wrapper objects.
    window_obj: Option<Arc<Mutex<JsObject>>>,
    document_obj: Option<Arc<Mutex<JsObject>>>,
    /// Output buffer for console.log (also printed to serial).
    output: String,
    /// xorshift64* RNG state for Math.random.
    rng: u64,
    /// Set when a script mutated the DOM; the Browser re-layouts.
    pub needs_rerender: bool,
    /// Recursion guard.
    depth: usize,
    /// TK2-04: steps executed by the current script block / event
    /// handler, against MAX_STEPS below. An infinite loop used to
    /// wedge the whole system (the interpreter runs on the kernel's
    /// main thread, so nothing else — heartbeat, desktop, ESC — could
    /// run until QEMU was killed). The budget aborts the script with
    /// a hard error instead; it is reset at each entry point.
    steps: u64,
}

/// TK2-04: maximum interpreter steps per script block / event
/// handler. A step is one evaluated statement or expression, so a
/// `while (true) {}` body costs a few steps per iteration and trips
/// the budget quickly; ordinary pages (TK-22's test pages included)
/// run orders of magnitude below this. Kept at 200k rather than 1M:
/// under QEMU/TCG each step costs far more wall time than on real
/// hardware, and a 1M budget froze the desktop for ~45 s before
/// tripping in verification — a timeout the user experiences as a
/// wedge is not a fix.
const MAX_STEPS: u64 = 200_000;

impl JsContext {
    pub fn new() -> Self {
        let global = Scope::new(None);
        let mut ctx = Self {
            global: global.clone(),
            scopes: vec![global],
            dom: None,
            wrappers: BTreeMap::new(),
            detached: BTreeMap::new(),
            next_detached: 1,
            window_obj: None,
            document_obj: None,
            output: String::new(),
            rng: 0x9E3779B97F4A7C15,
            needs_rerender: false,
            depth: 0,
            steps: 0,
        };
        ctx.install_builtins();
        ctx
    }

    /// TK2-04: charge one interpreter step; abort the script with a
    /// hard (uncatchable) error once the budget is spent. Called at
    /// the top of eval_statement / eval_expr, so every loop iteration
    /// and every nested call pays. Deliberately NOT a JS `Throw`:
    /// a runaway loop inside a try/catch must not be caught and resume.
    fn tick(&mut self) -> Result<(), JsErr> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            self.log("Script aborted: step limit exceeded (possible infinite loop)");
            return Err(JsErr::Browser(BrowserError::JsTimeout));
        }
        Ok(())
    }

    /// Context with a live DOM: adds `window` / `document` globals.
    pub fn with_dom(dom: Arc<Mutex<html::Document>>) -> Self {
        let mut ctx = Self::new();
        ctx.dom = Some(dom);
        let win = ctx.window_wrapper();
        let doc = ctx.document_wrapper();
        ctx.define_global("window", Value::Object(win));
        ctx.define_global("document", Value::Object(doc));
        // `window.window === window`, `window.document === document`.
        ctx.window_obj.as_ref().unwrap().lock().set("window", Value::Object(ctx.window_obj.as_ref().unwrap().clone()));
        ctx.window_obj.as_ref().unwrap().lock().set("document", Value::Object(ctx.document_obj.as_ref().unwrap().clone()));
        ctx
    }

    fn define_global(&mut self, name: &str, value: Value) {
        self.global.vars.lock().insert(String::from(name), value);
    }

    /// Install the builtin globals on the global scope.
    fn install_builtins(&mut self) {
        // console: log / error / warn (kind 0/1/2).
        let console = make_object(vec![
            (String::from("log"), native_fn("log", 0, native_console)),
            (String::from("error"), native_fn("error", 1, native_console)),
            (String::from("warn"), native_fn("warn", 2, native_console)),
        ]);
        self.define_global("console", console);

        // Math: constants + functions (kind = method id).
        let math = make_object(vec![
            (String::from("PI"), Value::Number(core::f64::consts::PI)),
            (String::from("E"), Value::Number(core::f64::consts::E)),
            (String::from("floor"), native_fn("floor", 0, native_math)),
            (String::from("ceil"), native_fn("ceil", 1, native_math)),
            (String::from("round"), native_fn("round", 2, native_math)),
            (String::from("abs"), native_fn("abs", 3, native_math)),
            (String::from("min"), native_fn("min", 4, native_math)),
            (String::from("max"), native_fn("max", 5, native_math)),
            (String::from("sqrt"), native_fn("sqrt", 6, native_math)),
            (String::from("pow"), native_fn("pow", 7, native_math)),
            (String::from("random"), native_fn("random", 8, native_math)),
            (String::from("trunc"), native_fn("trunc", 9, native_math)),
            (String::from("sign"), native_fn("sign", 10, native_math)),
        ]);
        self.define_global("Math", math);

        // JSON.
        let json = make_object(vec![
            (String::from("stringify"), native_fn("stringify", 0, native_json)),
            (String::from("parse"), native_fn("parse", 1, native_json)),
        ]);
        self.define_global("JSON", json);

        // Object.
        let object = make_object(vec![
            (String::from("keys"), native_fn("keys", 0, native_object)),
            (String::from("values"), native_fn("values", 1, native_object)),
            (String::from("entries"), native_fn("entries", 2, native_object)),
            (String::from("assign"), native_fn("assign", 3, native_object)),
        ]);
        self.define_global("Object", object);

        // Array (constructor-ish: only isArray is a static here).
        let array = make_object(vec![
            (String::from("isArray"), native_fn("isArray", 0, native_array_static)),
        ]);
        self.define_global("Array", array);

        // Global conversion / parsing functions.
        self.define_global("parseInt", native_fn("parseInt", 0, native_global_fn));
        self.define_global("parseFloat", native_fn("parseFloat", 1, native_global_fn));
        self.define_global("isNaN", native_fn("isNaN", 2, native_global_fn));
        self.define_global("isFinite", native_fn("isFinite", 3, native_global_fn));
        self.define_global("String", native_fn("String", 4, native_global_fn));
        self.define_global("Number", native_fn("Number", 5, native_global_fn));
        self.define_global("Boolean", native_fn("Boolean", 6, native_global_fn));
    }

    /// Current scope.
    fn current_scope(&self) -> Arc<Scope> {
        self.scopes.last().unwrap().clone()
    }

    pub fn define(&mut self, name: &str, value: Value) {
        self.current_scope().vars.lock().insert(String::from(name), value);
    }

    pub fn get(&self, name: &str) -> Value {
        self.current_scope().get(name).unwrap_or(Value::Undefined)
    }

    /// Assign: update an existing binding up the chain, else define
    /// in the current scope (sloppy-mode behaviour).
    pub fn set(&mut self, name: &str, value: Value) {
        if !self.current_scope().set_existing(name, value.clone()) {
            self.define(name, value);
        }
    }

    pub fn push_scope(&mut self) {
        let child = Scope::new(Some(self.current_scope()));
        self.scopes.push(child);
    }

    pub fn pop_scope(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
    }

    /// Log output: appended to the buffer and printed to serial.
    pub fn log(&mut self, msg: &str) {
        self.output.push_str(msg);
        self.output.push('\n');
        println!("[js] {}", msg);
    }

    /// Get output
    pub fn get_output(&self) -> &str {
        &self.output
    }

    /// Next pseudo-random f64 in [0, 1).
    fn random(&mut self) -> f64 {
        // xorshift64*.
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        let v = x.wrapping_mul(0x2545F4914F6CDD1D);
        (v >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Parse and run a script. An uncaught JS exception is logged
    /// and reported as `JsError` (the Browser logs it per script
    /// and carries on with the next block, like a real browser).
    pub fn run(&mut self, code: &[u8]) -> Result<(), BrowserError> {
        self.steps = 0;
        let mut tokenizer = Tokenizer::new(code);
        let tokens = tokenizer.tokenize();
        let mut parser = Parser::new(tokens);
        let stmts = parser.parse()?;
        match self.eval_statements(&stmts) {
            Ok(_) => Ok(()),
            Err(JsErr::Throw(v)) => {
                self.log(&alloc::format!("Uncaught {}", v.to_string()));
                Err(BrowserError::JsError)
            }
            Err(JsErr::Browser(e)) => Err(e),
        }
    }

    /// Evaluate a statement list in the current scope. Returns the
    /// first non-`Normal` flow (return / break / continue / throw),
    /// or `Normal(last value)`.
    fn eval_statements(&mut self, stmts: &[Statement]) -> Result<Flow, JsErr> {
        let mut result = Flow::Normal(Value::Undefined);
        for stmt in stmts {
            match self.eval_statement(stmt)? {
                Flow::Normal(v) => result = Flow::Normal(v),
                other => return Ok(other),
            }
        }
        Ok(result)
    }

    /// Evaluate a statement list in a fresh child scope.
    fn eval_block(&mut self, stmts: &[Statement]) -> Result<Flow, JsErr> {
        self.push_scope();
        let r = self.eval_statements(stmts);
        self.pop_scope();
        r
    }
}

/// Token types
#[derive(Debug, Clone)]
enum Token {
    Identifier(String),
    Number(f64),
    String(String),
    Keyword(String),
    Operator(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semicolon,
    Comma,
    Dot,
    Colon,
    /// A literal chunk of a template literal; `more` is true when a
    /// `${...}` interpolation follows this chunk.
    TemplateText(String, bool),
    EOF,
}

/// JavaScript keywords
const KEYWORDS: &[&str] = &[
    "var", "let", "const", "function", "return", "if", "else", "while",
    "for", "break", "continue", "true", "false", "null", "undefined",
    "new", "this", "typeof", "instanceof", "in", "of", "do", "switch",
    "case", "default", "try", "catch", "finally", "throw", "delete",
    "void",
];

/// Tokenizer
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

    fn peek_at(&self, n: usize) -> Option<u8> {
        self.input.get(self.pos + n).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    /// Skip whitespace and `//` / `/* */` comments.
    fn skip_ws_and_comments(&mut self) {
        loop {
            match self.peek() {
                Some(ch) if ch.is_ascii_whitespace() => {
                    self.next();
                }
                Some(b'/') if self.peek_at(1) == Some(b'/') => {
                    while let Some(ch) = self.peek() {
                        if ch == b'\n' {
                            break;
                        }
                        self.next();
                    }
                }
                Some(b'/') if self.peek_at(1) == Some(b'*') => {
                    self.next();
                    self.next();
                    while let Some(ch) = self.peek() {
                        if ch == b'*' && self.peek_at(1) == Some(b'/') {
                            self.next();
                            self.next();
                            break;
                        }
                        self.next();
                    }
                }
                _ => break,
            }
        }
    }

    fn read_identifier(&mut self) -> String {
        let mut ident = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'$' {
                ident.push(ch as char);
                self.next();
            } else {
                break;
            }
        }
        ident
    }

    fn read_number(&mut self) -> f64 {
        // Hex / binary / octal.
        if self.peek() == Some(b'0') {
            match self.peek_at(1) {
                Some(b'x') | Some(b'X') => {
                    self.next();
                    self.next();
                    let mut v: f64 = 0.0;
                    while let Some(ch) = self.peek() {
                        match (ch as char).to_digit(16) {
                            Some(d) => {
                                v = v * 16.0 + d as f64;
                                self.next();
                            }
                            None => break,
                        }
                    }
                    return v;
                }
                Some(b'b') | Some(b'B') => {
                    self.next();
                    self.next();
                    let mut v: f64 = 0.0;
                    while matches!(self.peek(), Some(b'0') | Some(b'1')) {
                        v = v * 2.0 + (self.next().unwrap() - b'0') as f64;
                    }
                    return v;
                }
                Some(b'o') | Some(b'O') => {
                    self.next();
                    self.next();
                    let mut v: f64 = 0.0;
                    while let Some(ch) = self.peek() {
                        if (b'0'..=b'7').contains(&ch) {
                            v = v * 8.0 + (ch - b'0') as f64;
                            self.next();
                        } else {
                            break;
                        }
                    }
                    return v;
                }
                _ => {}
            }
        }
        let mut num = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() || ch == b'.' {
                num.push(ch as char);
                self.next();
            } else {
                break;
            }
        }
        // Exponent.
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            let save = self.pos;
            let mut exp = String::from("e");
            self.next();
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                exp.push(self.next().unwrap() as char);
            }
            let mut digits = 0;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    exp.push(ch as char);
                    self.next();
                    digits += 1;
                } else {
                    break;
                }
            }
            if digits > 0 {
                num.push_str(&exp);
            } else {
                self.pos = save;
            }
        }
        num.parse().unwrap_or(0.0)
    }

    /// Read one escape after a backslash; `first` is the char after
    /// the backslash (already consumed by the caller when it is part
    /// of a `\x` / `\u` sequence — instead the caller passes the
    /// raw escaped char here and this handles the multi-char ones).
    fn read_escape(&mut self) -> Option<char> {
        let e = self.next()?;
        match e {
            b'n' => Some('\n'),
            b't' => Some('\t'),
            b'r' => Some('\r'),
            b'b' => Some('\u{0008}'),
            b'f' => Some('\u{000C}'),
            b'v' => Some('\u{000B}'),
            b'0' => Some('\0'),
            b'\\' => Some('\\'),
            b'"' => Some('"'),
            b'\'' => Some('\''),
            b'/' => Some('/'),
            b'x' => {
                let h1 = self.next()?;
                let h2 = self.next()?;
                let v = u8::from_str_radix(
                    core::str::from_utf8(&[h1, h2]).unwrap_or(""),
                    16,
                ).unwrap_or(0);
                Some(v as char)
            }
            b'u' => {
                let mut hex = String::new();
                for _ in 0..4 {
                    let c = self.next()?;
                    hex.push(c as char);
                }
                let v = u32::from_str_radix(&hex, 16).unwrap_or(0);
                char::from_u32(v)
            }
            b'\n' => None, // line continuation
            other => Some(other as char),
        }
    }

    fn read_string(&mut self, quote: u8) -> String {
        let mut s = String::new();
        self.next(); // consume opening quote
        while let Some(ch) = self.peek() {
            if ch == quote {
                self.next();
                break;
            }
            if ch == b'\\' {
                self.next();
                if let Some(c) = self.read_escape() {
                    s.push(c);
                }
            } else {
                s.push(ch as char);
                self.next();
            }
        }
        s
    }

    /// Read a template literal starting at the backtick. Emits
    /// `TemplateText` chunks with the interpolated expressions'
    /// tokens spliced between them.
    fn read_template(&mut self) -> Vec<Token> {
        let mut out = Vec::new();
        self.next(); // consume '`'
        let mut lit = String::new();
        loop {
            match self.peek() {
                None => {
                    out.push(Token::TemplateText(lit, false));
                    break;
                }
                Some(b'`') => {
                    self.next();
                    out.push(Token::TemplateText(lit, false));
                    break;
                }
                Some(b'$') if self.peek_at(1) == Some(b'{') => {
                    self.next();
                    self.next();
                    out.push(Token::TemplateText(core::mem::take(&mut lit), true));
                    // Tokenize the ${...} expression until the
                    // matching '}' at depth 0 (consumed, not emitted).
                    let mut depth = 0i32;
                    loop {
                        self.skip_ws_and_comments();
                        match self.peek() {
                            None => break,
                            Some(b'}') if depth == 0 => {
                                self.next();
                                break;
                            }
                            Some(b'{') => {
                                depth += 1;
                                if let Some(t) = self.next_token() {
                                    out.push(t);
                                }
                            }
                            Some(b'}') => {
                                depth -= 1;
                                if let Some(t) = self.next_token() {
                                    out.push(t);
                                }
                            }
                            Some(b'`') => {
                                let mut t = self.read_template();
                                out.append(&mut t);
                            }
                            Some(_) => match self.next_token() {
                                Some(t) => out.push(t),
                                None => break,
                            },
                        }
                    }
                }
                Some(b'\\') => {
                    self.next();
                    if let Some(c) = self.read_escape() {
                        lit.push(c);
                    }
                }
                Some(ch) => {
                    lit.push(ch as char);
                    self.next();
                }
            }
        }
        out
    }

    /// Read exactly one token (assumes whitespace/comments already
    /// skipped, except that this also skips them first). Returns
    /// None at end of input.
    fn next_token(&mut self) -> Option<Token> {
        self.skip_ws_and_comments();
        let ch = self.peek()?;
        match ch {
            b'(' => { self.next(); Some(Token::LParen) }
            b')' => { self.next(); Some(Token::RParen) }
            b'{' => { self.next(); Some(Token::LBrace) }
            b'}' => { self.next(); Some(Token::RBrace) }
            b'[' => { self.next(); Some(Token::LBracket) }
            b']' => { self.next(); Some(Token::RBracket) }
            b';' => { self.next(); Some(Token::Semicolon) }
            b',' => { self.next(); Some(Token::Comma) }
            b':' => { self.next(); Some(Token::Colon) }
            b'"' | b'\'' => {
                let s = self.read_string(ch);
                Some(Token::String(s))
            }
            b'.' if self.peek_at(1).map(|c| c.is_ascii_digit()).unwrap_or(false) => {
                // `.5` is a number, not member access.
                Some(Token::Number(self.read_number()))
            }
            b'.' => { self.next(); Some(Token::Dot) }
            b'`' => None, // handled by tokenize()/read_template
            _ if ch.is_ascii_digit() => Some(Token::Number(self.read_number())),
            _ if ch.is_ascii_alphabetic() || ch == b'_' || ch == b'$' => {
                let ident = self.read_identifier();
                if KEYWORDS.contains(&ident.as_str()) {
                    Some(Token::Keyword(ident))
                } else {
                    Some(Token::Identifier(ident))
                }
            }
            _ => {
                // Operators: try 3-char, then 2-char, then 1-char.
                let three = if self.pos + 2 < self.input.len() {
                    core::str::from_utf8(&self.input[self.pos..self.pos + 3]).unwrap_or("")
                } else {
                    ""
                };
                if ["===", "!==", "**=", "<<=", ">>=", ">>>"].contains(&three) {
                    self.pos += 3;
                    return Some(Token::Operator(String::from(three)));
                }
                let two = if self.pos + 1 < self.input.len() {
                    core::str::from_utf8(&self.input[self.pos..self.pos + 2]).unwrap_or("")
                } else {
                    ""
                };
                if ["==", "!=", "<=", ">=", "&&", "||", "??", "++", "--",
                    "+=", "-=", "*=", "/=", "%=", "**", "=>", "<<", ">>",
                    "&=", "|=", "^="].contains(&two) {
                    self.pos += 2;
                    return Some(Token::Operator(String::from(two)));
                }
                self.next();
                Some(Token::Operator(String::from(ch as char)))
            }
        }
    }

    fn tokenize(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                None => break,
                Some(b'`') => {
                    let mut t = self.read_template();
                    tokens.append(&mut t);
                }
                Some(_) => match self.next_token() {
                    Some(t) => tokens.push(t),
                    None => break,
                },
            }
        }
        tokens.push(Token::EOF);
        tokens
    }
}

/// Statement types
#[derive(Debug, Clone)]
pub enum Statement {
    /// var / let / const declarators: (name, initializer).
    Decl(Vec<(String, Option<Expr>)>),
    Expr(Expr),
    Empty,
    Return(Option<Expr>),
    If(Expr, Box<Statement>, Option<Box<Statement>>),
    While(Expr, Box<Statement>),
    DoWhile(Box<Statement>, Expr),
    For {
        init: Option<Box<Statement>>,
        cond: Option<Expr>,
        update: Option<Expr>,
        body: Box<Statement>,
    },
    ForIn {
        /// `Some(name)` for `for (let k in/of ...)`; else `target`.
        decl_name: Option<String>,
        target: Option<Expr>,
        iterable: Expr,
        body: Box<Statement>,
        is_of: bool,
    },
    Break,
    Continue,
    Block(Vec<Statement>),
    FunctionDecl(String, Vec<String>, Vec<Statement>),
    Switch {
        disc: Expr,
        cases: Vec<(Option<Expr>, Vec<Statement>)>,
    },
    Try {
        block: Vec<Statement>,
        catch_param: Option<String>,
        catch_block: Option<Vec<Statement>>,
        finally_block: Option<Vec<Statement>>,
    },
    Throw(Expr),
}

/// Expression types
#[derive(Debug, Clone)]
pub enum Expr {
    Identifier(String),
    Number(f64),
    String(String),
    Boolean(bool),
    Null,
    Undefined,
    This,
    /// Template literal: alternating literal chunks and expressions.
    Template(Vec<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Unary(String, Box<Expr>),
    /// ++ / -- ; `prefix` distinguishes `++x` from `x++`.
    Update(String, Box<Expr>, bool),
    Call(Box<Expr>, Vec<Expr>),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    Function {
        name: Option<String>,
        params: Vec<String>,
        body: Vec<Statement>,
    },
    Arrow {
        params: Vec<String>,
        body: Vec<Statement>,
    },
    /// `op` is None for `=`, Some("+=") etc. for compound assignment.
    Assign {
        op: Option<String>,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    New(Box<Expr>, Vec<Expr>),
    Sequence(Vec<Expr>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
}

/// Parser
struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn peek_at(&self, n: usize) -> &Token {
        let i = (self.pos + n).min(self.tokens.len() - 1);
        &self.tokens[i]
    }

    fn next(&mut self) -> Token {
        let tok = self.tokens[self.pos].clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        tok
    }

    fn is_op(&self, op: &str) -> bool {
        matches!(self.peek(), Token::Operator(o) if o == op)
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Token::Keyword(k) if k == kw)
    }

    fn expect(&mut self, expected: Token) -> Result<(), BrowserError> {
        if core::mem::discriminant(self.peek()) == core::mem::discriminant(&expected) {
            self.next();
            Ok(())
        } else {
            Err(BrowserError::JsError)
        }
    }

    fn eat_semicolon(&mut self) {
        if matches!(self.peek(), Token::Semicolon) {
            self.next();
        }
    }

    fn parse(&mut self) -> Result<Vec<Statement>, BrowserError> {
        let mut stmts = Vec::new();
        while !matches!(self.peek(), Token::EOF) {
            // Skip stray semicolons between statements.
            if matches!(self.peek(), Token::Semicolon) {
                self.next();
                continue;
            }
            stmts.push(self.parse_statement()?);
        }
        Ok(stmts)
    }

    fn parse_statement(&mut self) -> Result<Statement, BrowserError> {
        match self.peek() {
            Token::Keyword(kw) => match kw.as_str() {
                "var" | "let" | "const" => self.parse_decl(),
                "function" => {
                    // `function foo() {}` is a declaration; a bare
                    // `function` in expression position is handled by
                    // parse_expr — here the next token decides.
                    if matches!(self.peek_at(1), Token::Identifier(_)) {
                        self.parse_function_decl()
                    } else {
                        let expr = self.parse_expr()?;
                        self.eat_semicolon();
                        Ok(Statement::Expr(expr))
                    }
                }
                "return" => self.parse_return(),
                "if" => self.parse_if(),
                "while" => self.parse_while(),
                "do" => self.parse_do_while(),
                "for" => self.parse_for(),
                "switch" => self.parse_switch(),
                "try" => self.parse_try(),
                "throw" => self.parse_throw(),
                "break" => {
                    self.next();
                    self.eat_semicolon();
                    Ok(Statement::Break)
                }
                "continue" => {
                    self.next();
                    self.eat_semicolon();
                    Ok(Statement::Continue)
                }
                _ => Err(BrowserError::JsError),
            },
            Token::LBrace => self.parse_block(),
            Token::Semicolon => {
                self.next();
                Ok(Statement::Empty)
            }
            _ => {
                let expr = self.parse_expr()?;
                self.eat_semicolon();
                Ok(Statement::Expr(expr))
            }
        }
    }

    fn parse_decl(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume var/let/const
        let mut decls = Vec::new();
        loop {
            let name = match self.next() {
                Token::Identifier(n) => n,
                _ => return Err(BrowserError::JsError),
            };
            let init = if self.is_op("=") {
                self.next();
                Some(self.parse_assignment()?)
            } else {
                None
            };
            decls.push((name, init));
            if matches!(self.peek(), Token::Comma) {
                self.next();
                continue;
            }
            break;
        }
        self.eat_semicolon();
        Ok(Statement::Decl(decls))
    }

    fn parse_function_decl(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume 'function'
        let name = match self.next() {
            Token::Identifier(n) => n,
            _ => return Err(BrowserError::JsError),
        };
        self.expect(Token::LParen)?;
        let params = self.parse_params()?;
        self.expect(Token::RParen)?;
        // parse_block_body expects the '{' already consumed.
        self.expect(Token::LBrace)?;
        let body = self.parse_block_body()?;
        Ok(Statement::FunctionDecl(name, params, body))
    }

    fn parse_params(&mut self) -> Result<Vec<String>, BrowserError> {
        let mut params = Vec::new();
        while !matches!(self.peek(), Token::RParen) {
            match self.next() {
                Token::Identifier(n) => params.push(n),
                _ => return Err(BrowserError::JsError),
            }
            if matches!(self.peek(), Token::Comma) {
                self.next();
            } else {
                break;
            }
        }
        Ok(params)
    }

    fn parse_return(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume 'return'
        let expr = if matches!(self.peek(), Token::Semicolon | Token::RBrace | Token::EOF) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.eat_semicolon();
        Ok(Statement::Return(expr))
    }

    fn parse_throw(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume 'throw'
        let expr = self.parse_expr()?;
        self.eat_semicolon();
        Ok(Statement::Throw(expr))
    }

    fn parse_if(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume 'if'
        self.expect(Token::LParen)?;
        let cond = self.parse_expr()?;
        self.expect(Token::RParen)?;
        let then_branch = Box::new(self.parse_statement()?);
        let else_branch = if self.is_kw("else") {
            self.next();
            Some(Box::new(self.parse_statement()?))
        } else {
            None
        };
        Ok(Statement::If(cond, then_branch, else_branch))
    }

    fn parse_while(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume 'while'
        self.expect(Token::LParen)?;
        let cond = self.parse_expr()?;
        self.expect(Token::RParen)?;
        let body = Box::new(self.parse_statement()?);
        Ok(Statement::While(cond, body))
    }

    fn parse_do_while(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume 'do'
        let body = Box::new(self.parse_statement()?);
        if !self.is_kw("while") {
            return Err(BrowserError::JsError);
        }
        self.next();
        self.expect(Token::LParen)?;
        let cond = self.parse_expr()?;
        self.expect(Token::RParen)?;
        self.eat_semicolon();
        Ok(Statement::DoWhile(body, cond))
    }

    fn parse_for(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume 'for'
        self.expect(Token::LParen)?;

        // `for (let|var|const name in|of ...)`
        if matches!(self.peek(), Token::Keyword(k) if k == "var" || k == "let" || k == "const") {
            self.next();
            let name = match self.next() {
                Token::Identifier(n) => n,
                _ => return Err(BrowserError::JsError),
            };
            if self.is_kw("in") || self.is_kw("of") {
                let is_of = self.is_kw("of");
                self.next();
                let iterable = self.parse_expr()?;
                self.expect(Token::RParen)?;
                let body = Box::new(self.parse_statement()?);
                return Ok(Statement::ForIn {
                    decl_name: Some(name),
                    target: None,
                    iterable,
                    body,
                    is_of,
                });
            }
            // Classic for with a declaration init.
            let mut decls = vec![(name, if self.is_op("=") {
                self.next();
                Some(self.parse_assignment()?)
            } else {
                None
            })];
            while matches!(self.peek(), Token::Comma) {
                self.next();
                let n = match self.next() {
                    Token::Identifier(n) => n,
                    _ => return Err(BrowserError::JsError),
                };
                let init = if self.is_op("=") {
                    self.next();
                    Some(self.parse_assignment()?)
                } else {
                    None
                };
                decls.push((n, init));
            }
            return self.parse_for_rest(Some(Box::new(Statement::Decl(decls))));
        }

        // `for (name in|of ...)` — assignment target, no declaration.
        if let Token::Identifier(name) = self.peek().clone() {
            if matches!(self.peek_at(1), Token::Keyword(k) if k == "in" || k == "of") {
                let is_of = matches!(self.peek_at(1), Token::Keyword(k) if k == "of");
                self.next();
                self.next();
                let iterable = self.parse_expr()?;
                self.expect(Token::RParen)?;
                let body = Box::new(self.parse_statement()?);
                return Ok(Statement::ForIn {
                    decl_name: None,
                    target: Some(Expr::Identifier(name)),
                    iterable,
                    body,
                    is_of,
                });
            }
        }

        // Classic for with an expression init (or none).
        let init = if matches!(self.peek(), Token::Semicolon) {
            None
        } else {
            Some(Box::new(Statement::Expr(self.parse_expr()?)))
        };
        self.parse_for_rest(init)
    }

    fn parse_for_rest(&mut self, init: Option<Box<Statement>>) -> Result<Statement, BrowserError> {
        self.expect(Token::Semicolon)?;
        let cond = if matches!(self.peek(), Token::Semicolon) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(Token::Semicolon)?;
        let update = if matches!(self.peek(), Token::RParen) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(Token::RParen)?;
        let body = Box::new(self.parse_statement()?);
        Ok(Statement::For { init, cond, update, body })
    }

    fn parse_switch(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume 'switch'
        self.expect(Token::LParen)?;
        let disc = self.parse_expr()?;
        self.expect(Token::RParen)?;
        self.expect(Token::LBrace)?;
        let mut cases: Vec<(Option<Expr>, Vec<Statement>)> = Vec::new();
        loop {
            match self.peek() {
                Token::RBrace => {
                    self.next();
                    break;
                }
                Token::Keyword(kw) if kw == "case" => {
                    self.next();
                    let val = self.parse_expr()?;
                    self.expect(Token::Colon)?;
                    let body = self.parse_case_body()?;
                    cases.push((Some(val), body));
                }
                Token::Keyword(kw) if kw == "default" => {
                    self.next();
                    self.expect(Token::Colon)?;
                    let body = self.parse_case_body()?;
                    cases.push((None, body));
                }
                Token::Semicolon => {
                    self.next();
                }
                _ => return Err(BrowserError::JsError),
            }
        }
        Ok(Statement::Switch { disc, cases })
    }

    /// Statements of one `case:` / `default:` arm, up to the next
    /// arm or the closing brace.
    fn parse_case_body(&mut self) -> Result<Vec<Statement>, BrowserError> {
        let mut stmts = Vec::new();
        loop {
            match self.peek() {
                Token::RBrace => break,
                Token::Keyword(kw) if kw == "case" || kw == "default" => break,
                Token::EOF => break,
                Token::Semicolon => {
                    self.next();
                    continue;
                }
                _ => stmts.push(self.parse_statement()?),
            }
        }
        Ok(stmts)
    }

    fn parse_try(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume 'try'
        self.expect(Token::LBrace)?;
        let block = self.parse_block_body()?;
        let mut catch_param = None;
        let mut catch_block = None;
        if self.is_kw("catch") {
            self.next();
            if matches!(self.peek(), Token::LParen) {
                self.next();
                match self.next() {
                    Token::Identifier(n) => catch_param = Some(n),
                    _ => return Err(BrowserError::JsError),
                }
                self.expect(Token::RParen)?;
            }
            self.expect(Token::LBrace)?;
            catch_block = Some(self.parse_block_body()?);
        }
        let mut finally_block = None;
        if self.is_kw("finally") {
            self.next();
            self.expect(Token::LBrace)?;
            finally_block = Some(self.parse_block_body()?);
        }
        if catch_block.is_none() && finally_block.is_none() {
            return Err(BrowserError::JsError);
        }
        Ok(Statement::Try { block, catch_param, catch_block, finally_block })
    }

    fn parse_block(&mut self) -> Result<Statement, BrowserError> {
        self.expect(Token::LBrace)?;
        let body = self.parse_block_body()?;
        Ok(Statement::Block(body))
    }

    fn parse_block_body(&mut self) -> Result<Vec<Statement>, BrowserError> {
        let mut stmts = Vec::new();
        while !matches!(self.peek(), Token::RBrace | Token::EOF) {
            if matches!(self.peek(), Token::Semicolon) {
                self.next();
                continue;
            }
            stmts.push(self.parse_statement()?);
        }
        self.expect(Token::RBrace)?;
        Ok(stmts)
    }

    // ---- expressions (lowest precedence first) ----

    fn parse_expr(&mut self) -> Result<Expr, BrowserError> {
        let first = self.parse_assignment()?;
        if !matches!(self.peek(), Token::Comma) {
            return Ok(first);
        }
        let mut seq = vec![first];
        while matches!(self.peek(), Token::Comma) {
            self.next();
            seq.push(self.parse_assignment()?);
        }
        Ok(Expr::Sequence(seq))
    }

    /// `=>` after `(` ... `)` at the current position?
    fn at_arrow_params(&self) -> bool {
        let mut depth = 0i32;
        let mut i = self.pos;
        loop {
            if i >= self.tokens.len() {
                return false;
            }
            match &self.tokens[i] {
                Token::LParen => depth += 1,
                Token::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return matches!(self.tokens.get(i + 1), Some(Token::Operator(o)) if o == "=>");
                    }
                }
                Token::Identifier(_) | Token::Comma => {}
                _ => return false,
            }
            i += 1;
        }
    }

    fn parse_arrow(&mut self) -> Result<Expr, BrowserError> {
        let params = if let Token::Identifier(name) = self.peek().clone() {
            self.next();
            vec![name]
        } else {
            self.expect(Token::LParen)?;
            let p = self.parse_params()?;
            self.expect(Token::RParen)?;
            p
        };
        if !self.is_op("=>") {
            return Err(BrowserError::JsError);
        }
        self.next(); // consume '=>'
        let body = if matches!(self.peek(), Token::LBrace) {
            self.next();
            self.parse_block_body()?
        } else {
            let e = self.parse_assignment()?;
            vec![Statement::Return(Some(e))]
        };
        Ok(Expr::Arrow { params, body })
    }

    fn parse_assignment(&mut self) -> Result<Expr, BrowserError> {
        // Arrow function: `x => ...` or `(a, b) => ...`.
        if (matches!(self.peek(), Token::Identifier(_))
            && matches!(self.peek_at(1), Token::Operator(o) if o == "=>"))
            || (matches!(self.peek(), Token::LParen) && self.at_arrow_params())
        {
            return self.parse_arrow();
        }
        let left = self.parse_conditional()?;
        if let Token::Operator(op) = self.peek().clone() {
            let assign_op = match op.as_str() {
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "**=" | "&=" | "|=" | "^=" | "<<=" | ">>=" => Some(op),
                _ => None,
            };
            if let Some(op) = assign_op {
                self.next();
                let right = self.parse_assignment()?;
                let op = if op == "=" { None } else { Some(op) };
                return Ok(Expr::Assign { op, target: Box::new(left), value: Box::new(right) });
            }
        }
        Ok(left)
    }

    fn parse_conditional(&mut self) -> Result<Expr, BrowserError> {
        let cond = self.parse_nullish()?;
        if self.is_op("?") {
            self.next();
            let then = self.parse_assignment()?;
            self.expect(Token::Colon)?;
            let els = self.parse_assignment()?;
            return Ok(Expr::Conditional(Box::new(cond), Box::new(then), Box::new(els)));
        }
        Ok(cond)
    }

    fn parse_nullish(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_or()?;
        while self.is_op("??") {
            self.next();
            let right = self.parse_or()?;
            left = Expr::Binary(String::from("??"), Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_or(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_and()?;
        while self.is_op("||") {
            self.next();
            let right = self.parse_and()?;
            left = Expr::Binary(String::from("||"), Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_bitor()?;
        while self.is_op("&&") {
            self.next();
            let right = self.parse_bitor()?;
            left = Expr::Binary(String::from("&&"), Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_bitor(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_bitxor()?;
        while self.is_op("|") {
            self.next();
            let right = self.parse_bitxor()?;
            left = Expr::Binary(String::from("|"), Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_bitxor(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_bitand()?;
        while self.is_op("^") {
            self.next();
            let right = self.parse_bitand()?;
            left = Expr::Binary(String::from("^"), Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_bitand(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_equality()?;
        while self.is_op("&") {
            self.next();
            let right = self.parse_equality()?;
            left = Expr::Binary(String::from("&"), Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_relational()?;
        loop {
            let op = match self.peek() {
                Token::Operator(o) if o == "==" || o == "!=" || o == "===" || o == "!==" => o.clone(),
                _ => break,
            };
            self.next();
            let right = self.parse_relational()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_relational(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_shift()?;
        loop {
            let op = match self.peek() {
                Token::Operator(o) if o == "<" || o == ">" || o == "<=" || o == ">=" => o.clone(),
                Token::Keyword(k) if k == "in" || k == "instanceof" => k.clone(),
                _ => break,
            };
            self.next();
            let right = self.parse_shift()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_shift(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_term()?;
        loop {
            let op = match self.peek() {
                Token::Operator(o) if o == "<<" || o == ">>" || o == ">>>" => o.clone(),
                _ => break,
            };
            self.next();
            let right = self.parse_term()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_factor()?;
        while let Token::Operator(op) = self.peek() {
            if op == "+" || op == "-" {
                let op = op.clone();
                self.next();
                let right = self.parse_factor()?;
                left = Expr::Binary(op, Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_factor(&mut self) -> Result<Expr, BrowserError> {
        let mut left = self.parse_power()?;
        while let Token::Operator(op) = self.peek() {
            if op == "*" || op == "/" || op == "%" {
                let op = op.clone();
                self.next();
                let right = self.parse_power()?;
                left = Expr::Binary(op, Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_power(&mut self) -> Result<Expr, BrowserError> {
        let left = self.parse_unary()?;
        if self.is_op("**") {
            self.next();
            let right = self.parse_power()?;
            return Ok(Expr::Binary(String::from("**"), Box::new(left), Box::new(right)));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, BrowserError> {
        if let Token::Operator(op) = self.peek().clone() {
            match op.as_str() {
                "-" | "!" | "+" | "~" => {
                    self.next();
                    let operand = self.parse_unary()?;
                    return Ok(Expr::Unary(op, Box::new(operand)));
                }
                "++" | "--" => {
                    self.next();
                    let operand = self.parse_unary()?;
                    return Ok(Expr::Update(op, Box::new(operand), true));
                }
                _ => {}
            }
        }
        if let Token::Keyword(kw) = self.peek().clone() {
            match kw.as_str() {
                "typeof" | "void" | "delete" => {
                    self.next();
                    let operand = self.parse_unary()?;
                    return Ok(Expr::Unary(kw, Box::new(operand)));
                }
                _ => {}
            }
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, BrowserError> {
        let mut expr = self.parse_call()?;
        loop {
            if let Token::Operator(op) = self.peek().clone() {
                if op == "++" || op == "--" {
                    self.next();
                    expr = Expr::Update(op, Box::new(expr), false);
                    continue;
                }
            }
            break;
        }
        Ok(expr)
    }

    fn parse_call(&mut self) -> Result<Expr, BrowserError> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Token::LParen => {
                    self.next();
                    let args = self.parse_args()?;
                    self.expect(Token::RParen)?;
                    expr = Expr::Call(Box::new(expr), args);
                }
                Token::Dot => {
                    self.next();
                    match self.next() {
                        Token::Identifier(name) => {
                            expr = Expr::Member(Box::new(expr), name);
                        }
                        Token::Keyword(name) => {
                            // e.g. `obj.new` / reserved words as props.
                            expr = Expr::Member(Box::new(expr), name);
                        }
                        _ => return Err(BrowserError::JsError),
                    }
                }
                Token::LBracket => {
                    self.next();
                    let index = self.parse_expr()?;
                    self.expect(Token::RBracket)?;
                    expr = Expr::Index(Box::new(expr), Box::new(index));
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    /// Member-only chain (no calls): the callee of `new`.
    fn parse_member_only(&mut self) -> Result<Expr, BrowserError> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Token::Dot => {
                    self.next();
                    match self.next() {
                        Token::Identifier(name) => {
                            expr = Expr::Member(Box::new(expr), name);
                        }
                        _ => return Err(BrowserError::JsError),
                    }
                }
                Token::LBracket => {
                    self.next();
                    let index = self.parse_expr()?;
                    self.expect(Token::RBracket)?;
                    expr = Expr::Index(Box::new(expr), Box::new(index));
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_args(&mut self) -> Result<Vec<Expr>, BrowserError> {
        let mut args = Vec::new();
        while !matches!(self.peek(), Token::RParen) {
            args.push(self.parse_assignment()?);
            if matches!(self.peek(), Token::Comma) {
                self.next();
            } else {
                break;
            }
        }
        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<Expr, BrowserError> {
        match self.next() {
            Token::Number(n) => Ok(Expr::Number(n)),
            Token::String(s) => Ok(Expr::String(s)),
            Token::TemplateText(first, more) => {
                let mut parts: Vec<Expr> = vec![Expr::String(first)];
                let mut m = more;
                while m {
                    let e = self.parse_expr()?;
                    parts.push(e);
                    match self.next() {
                        Token::TemplateText(s, more2) => {
                            parts.push(Expr::String(s));
                            m = more2;
                        }
                        _ => return Err(BrowserError::JsError),
                    }
                }
                Ok(Expr::Template(parts))
            }
            Token::Keyword(kw) => match kw.as_str() {
                "true" => Ok(Expr::Boolean(true)),
                "false" => Ok(Expr::Boolean(false)),
                "null" => Ok(Expr::Null),
                "undefined" => Ok(Expr::Undefined),
                "this" => Ok(Expr::This),
                "new" => {
                    let callee = self.parse_member_only()?;
                    let args = if matches!(self.peek(), Token::LParen) {
                        self.next();
                        let a = self.parse_args()?;
                        self.expect(Token::RParen)?;
                        a
                    } else {
                        Vec::new()
                    };
                    Ok(Expr::New(Box::new(callee), args))
                }
                "function" => {
                    let name = match self.peek() {
                        Token::Identifier(n) => {
                            let n = n.clone();
                            self.next();
                            Some(n)
                        }
                        _ => None,
                    };
                    self.expect(Token::LParen)?;
                    let params = self.parse_params()?;
                    self.expect(Token::RParen)?;
                    // parse_block_body expects the '{' already consumed.
                    self.expect(Token::LBrace)?;
                    let body = self.parse_block_body()?;
                    Ok(Expr::Function { name, params, body })
                }
                _ => Err(BrowserError::JsError),
            },
            Token::Identifier(name) => Ok(Expr::Identifier(name)),
            Token::LParen => {
                let expr = self.parse_expr()?;
                self.expect(Token::RParen)?;
                Ok(expr)
            }
            Token::LBracket => {
                let mut elements = Vec::new();
                while !matches!(self.peek(), Token::RBracket) {
                    if matches!(self.peek(), Token::Comma) {
                        // Hole: `[,]` is `undefined`.
                        elements.push(Expr::Undefined);
                        self.next();
                        continue;
                    }
                    elements.push(self.parse_assignment()?);
                    if matches!(self.peek(), Token::Comma) {
                        self.next();
                    } else {
                        break;
                    }
                }
                self.expect(Token::RBracket)?;
                Ok(Expr::Array(elements))
            }
            Token::LBrace => {
                let mut props = Vec::new();
                while !matches!(self.peek(), Token::RBrace) {
                    let key = match self.next() {
                        Token::Identifier(n) | Token::String(n) => n,
                        Token::Number(n) => fmt_number(n),
                        _ => return Err(BrowserError::JsError),
                    };
                    if matches!(self.peek(), Token::LParen) {
                        // Method shorthand: `{ foo() { ... } }`.
                        self.next();
                        let params = self.parse_params()?;
                        self.expect(Token::RParen)?;
                        // parse_block_body expects the '{' already consumed.
                        self.expect(Token::LBrace)?;
                        let body = self.parse_block_body()?;
                        props.push((key.clone(), Expr::Function {
                            name: Some(key),
                            params,
                            body,
                        }));
                    } else if matches!(self.peek(), Token::Comma | Token::RBrace) {
                        // Shorthand: `{ x }` means `{ x: x }`.
                        props.push((key.clone(), Expr::Identifier(key)));
                    } else {
                        self.expect(Token::Colon)?;
                        let value = self.parse_assignment()?;
                        props.push((key, value));
                    }
                    if matches!(self.peek(), Token::Comma) {
                        self.next();
                    } else if !matches!(self.peek(), Token::RBrace) {
                        return Err(BrowserError::JsError);
                    }
                }
                self.expect(Token::RBrace)?;
                Ok(Expr::Object(props))
            }
            _ => Err(BrowserError::JsError),
        }
    }
}

/// Evaluation: statements and expressions on `JsContext`.
impl JsContext {
    fn eval_statement(&mut self, stmt: &Statement) -> Result<Flow, JsErr> {
        self.tick()?;
        match stmt {
            Statement::Decl(decls) => {
                for (name, init) in decls {
                    let value = match init {
                        Some(e) => self.eval_expr(e)?,
                        None => Value::Undefined,
                    };
                    self.define(name, value);
                }
                Ok(Flow::Normal(Value::Undefined))
            }
            Statement::Expr(expr) => {
                let v = self.eval_expr(expr)?;
                Ok(Flow::Normal(v))
            }
            Statement::Empty => Ok(Flow::Normal(Value::Undefined)),
            Statement::Return(expr) => {
                let v = match expr {
                    Some(e) => self.eval_expr(e)?,
                    None => Value::Undefined,
                };
                Ok(Flow::Return(v))
            }
            Statement::Throw(expr) => {
                let v = self.eval_expr(expr)?;
                Ok(Flow::Throw(v))
            }
            Statement::Break => Ok(Flow::Break),
            Statement::Continue => Ok(Flow::Continue),
            Statement::If(cond, then_branch, else_branch) => {
                let c = self.eval_expr(cond)?;
                if c.is_truthy() {
                    self.eval_statement(then_branch)
                } else if let Some(els) = else_branch {
                    self.eval_statement(els)
                } else {
                    Ok(Flow::Normal(Value::Undefined))
                }
            }
            Statement::While(cond, body) => {
                loop {
                    let c = self.eval_expr(cond)?;
                    if !c.is_truthy() {
                        break;
                    }
                    match self.eval_statement(body)? {
                        Flow::Normal(_) => {}
                        Flow::Break => break,
                        Flow::Continue => continue,
                        other => return Ok(other),
                    }
                }
                Ok(Flow::Normal(Value::Undefined))
            }
            Statement::DoWhile(body, cond) => {
                loop {
                    match self.eval_statement(body)? {
                        Flow::Normal(_) => {}
                        Flow::Break => break,
                        Flow::Continue => {}
                        other => return Ok(other),
                    }
                    let c = self.eval_expr(cond)?;
                    if !c.is_truthy() {
                        break;
                    }
                }
                Ok(Flow::Normal(Value::Undefined))
            }
            Statement::For { init, cond, update, body } => {
                self.push_scope();
                let mut result = Flow::Normal(Value::Undefined);
                if let Some(init) = init {
                    match self.eval_statement(init)? {
                        Flow::Normal(_) => {}
                        other => {
                            self.pop_scope();
                            return Ok(other);
                        }
                    }
                }
                loop {
                    if let Some(c) = cond {
                        if !self.eval_expr(c)?.is_truthy() {
                            break;
                        }
                    }
                    match self.eval_statement(body)? {
                        Flow::Normal(_) => {}
                        Flow::Break => break,
                        Flow::Continue => {}
                        other => {
                            result = other;
                            break;
                        }
                    }
                    if let Some(u) = update {
                        self.eval_expr(u)?;
                    }
                }
                self.pop_scope();
                Ok(result)
            }
            Statement::ForIn { decl_name, target, iterable, body, is_of } => {
                let iter_val = self.eval_expr(iterable)?;
                // Collect the items first: the body may mutate the
                // thing being iterated.
                let items: Vec<Value> = if *is_of {
                    match &iter_val {
                        Value::Array(a) => a.lock().clone(),
                        Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
                        _ => Vec::new(),
                    }
                } else {
                    match &iter_val {
                        Value::Object(o) => o
                            .lock()
                            .properties
                            .keys()
                            .map(|k| Value::String(k.clone()))
                            .collect(),
                        Value::Array(a) => (0..a.lock().len())
                            .map(|i| Value::String(alloc::format!("{}", i)))
                            .collect(),
                        Value::String(s) => (0..s.chars().count())
                            .map(|i| Value::String(alloc::format!("{}", i)))
                            .collect(),
                        _ => Vec::new(),
                    }
                };
                self.push_scope();
                let mut result = Flow::Normal(Value::Undefined);
                for item in items {
                    if let Some(name) = decl_name {
                        self.define(name, item.clone());
                    } else if let Some(t) = target {
                        self.assign_to(t, item.clone())?;
                    }
                    match self.eval_statement(body)? {
                        Flow::Normal(_) => {}
                        Flow::Break => break,
                        Flow::Continue => continue,
                        other => {
                            result = other;
                            break;
                        }
                    }
                }
                self.pop_scope();
                Ok(result)
            }
            Statement::Block(stmts) => self.eval_block(stmts),
            Statement::FunctionDecl(name, params, body) => {
                let f = Value::Function(Arc::new(Function::user(
                    name.clone(),
                    params.clone(),
                    body.clone(),
                    self.current_scope(),
                )));
                self.define(name, f);
                Ok(Flow::Normal(Value::Undefined))
            }
            Statement::Switch { disc, cases } => {
                let disc_val = self.eval_expr(disc)?;
                // Find the first matching case, else the default.
                let mut start: Option<usize> = None;
                let mut default: Option<usize> = None;
                for (i, (case_val, _)) in cases.iter().enumerate() {
                    match case_val {
                        Some(v) => {
                            let cv = self.eval_expr(v)?;
                            if start.is_none() && strict_eq(&disc_val, &cv) {
                                start = Some(i);
                            }
                        }
                        None => {
                            if default.is_none() {
                                default = Some(i);
                            }
                        }
                    }
                }
                let start = match start.or(default) {
                    Some(i) => i,
                    None => return Ok(Flow::Normal(Value::Undefined)),
                };
                // Fall through the remaining arms in order.
                let mut result = Flow::Normal(Value::Undefined);
                for (_, body) in &cases[start..] {
                    match self.eval_block(body)? {
                        Flow::Normal(_) => {}
                        Flow::Break => break,
                        Flow::Continue => {
                            result = Flow::Continue;
                            break;
                        }
                        other => {
                            result = other;
                            break;
                        }
                    }
                }
                Ok(result)
            }
            Statement::Try { block, catch_param, catch_block, finally_block } => {
                let mut outcome = self.eval_block(block)?;
                if let Flow::Throw(v) = outcome {
                    if let Some(catch) = catch_block {
                        self.push_scope();
                        if let Some(param) = catch_param {
                            self.define(param, v);
                        }
                        outcome = self.eval_statements(catch)?;
                        self.pop_scope();
                    } else {
                        outcome = Flow::Throw(v);
                    }
                }
                if let Some(fin) = finally_block {
                    // A finally that returns / throws / breaks wins
                    // over the outcome so far; a normal finally
                    // leaves it alone.
                    match self.eval_block(fin)? {
                        Flow::Normal(_) => {}
                        other => outcome = other,
                    }
                }
                Ok(outcome)
            }
        }
    }

    /// Assign a value to an assignment target (identifier, member,
    /// or index). Used by `=` / compound assignment / for-in.
    fn assign_to(&mut self, target: &Expr, value: Value) -> Result<Value, JsErr> {
        match target {
            Expr::Identifier(name) => {
                self.set(name, value.clone());
                Ok(value)
            }
            Expr::Member(obj_expr, prop) => {
                let obj = self.eval_expr(obj_expr)?;
                self.set_member(&obj, prop, value.clone())?;
                Ok(value)
            }
            Expr::Index(obj_expr, idx_expr) => {
                let obj = self.eval_expr(obj_expr)?;
                let idx = self.eval_expr(idx_expr)?;
                self.set_index(&obj, &idx, value.clone())?;
                Ok(value)
            }
            _ => Err(JsErr::Browser(BrowserError::JsError)),
        }
    }

    /// Read an assignment target's current value (for compound
    /// assignment and ++/--).
    fn read_target(&mut self, target: &Expr) -> Result<Value, JsErr> {
        match target {
            Expr::Identifier(name) => Ok(self.get(name)),
            Expr::Member(obj_expr, prop) => {
                let obj = self.eval_expr(obj_expr)?;
                self.get_member(&obj, prop)
            }
            Expr::Index(obj_expr, idx_expr) => {
                let obj = self.eval_expr(obj_expr)?;
                let idx = self.eval_expr(idx_expr)?;
                self.get_index(&obj, &idx)
            }
            _ => Err(JsErr::Browser(BrowserError::JsError)),
        }
    }

    /// Apply a compound-assignment operator (`+=` etc.) to `old`
    /// and `rhs`, following the binary-op rules.
    fn apply_compound(&mut self, op: &str, old: &Value, rhs: &Value) -> Result<Value, JsErr> {
        let base = match op {
            "+=" => "+",
            "-=" => "-",
            "*=" => "*",
            "/=" => "/",
            "%=" => "%",
            "**=" => "**",
            "&=" => "&",
            "|=" => "|",
            "^=" => "^",
            "<<=" => "<<",
            ">>=" => ">>",
            _ => return Err(JsErr::Browser(BrowserError::JsError)),
        };
        self.eval_binary(base, old.clone(), rhs.clone())
    }

    fn eval_expr(&mut self, expr: &Expr) -> Result<Value, JsErr> {
        self.tick()?;
        match expr {
            Expr::Identifier(name) => Ok(self.get(name)),
            Expr::Number(n) => Ok(Value::Number(*n)),
            Expr::String(s) => Ok(Value::String(s.clone())),
            Expr::Boolean(b) => Ok(Value::Boolean(*b)),
            Expr::Null => Ok(Value::Null),
            Expr::Undefined => Ok(Value::Undefined),
            Expr::This => Ok(self.get("this")),
            Expr::Template(parts) => {
                let mut out = String::new();
                for part in parts {
                    let v = self.eval_expr(part)?;
                    out.push_str(&v.to_string());
                }
                Ok(Value::String(out))
            }
            Expr::Sequence(exprs) => {
                let mut v = Value::Undefined;
                for e in exprs {
                    v = self.eval_expr(e)?;
                }
                Ok(v)
            }
            Expr::Conditional(cond, then, els) => {
                if self.eval_expr(cond)?.is_truthy() {
                    self.eval_expr(then)
                } else {
                    self.eval_expr(els)
                }
            }
            Expr::Binary(op, left, right) => {
                // Short-circuiting operators evaluate the right side
                // only when needed, and return an operand, not a bool.
                match op.as_str() {
                    "&&" => {
                        let l = self.eval_expr(left)?;
                        if !l.is_truthy() {
                            return Ok(l);
                        }
                        return self.eval_expr(right);
                    }
                    "||" => {
                        let l = self.eval_expr(left)?;
                        if l.is_truthy() {
                            return Ok(l);
                        }
                        return self.eval_expr(right);
                    }
                    "??" => {
                        let l = self.eval_expr(left)?;
                        if matches!(l, Value::Null | Value::Undefined) {
                            return self.eval_expr(right);
                        }
                        return Ok(l);
                    }
                    _ => {}
                }
                let l = self.eval_expr(left)?;
                let r = self.eval_expr(right)?;
                self.eval_binary(op, l, r)
            }
            Expr::Unary(op, operand) => {
                match op.as_str() {
                    "typeof" => {
                        // `typeof x` where x is undeclared is
                        // "undefined", not an error — but our get()
                        // already returns Undefined for those, so
                        // just evaluate normally.
                        let v = self.eval_expr(operand)?;
                        Ok(Value::String(String::from(v.type_of())))
                    }
                    "void" => {
                        self.eval_expr(operand)?;
                        Ok(Value::Undefined)
                    }
                    "delete" => {
                        match operand.as_ref() {
                            Expr::Member(obj_expr, prop) => {
                                let obj = self.eval_expr(obj_expr)?;
                                self.delete_member(&obj, prop);
                                Ok(Value::Boolean(true))
                            }
                            Expr::Index(obj_expr, idx_expr) => {
                                let obj = self.eval_expr(obj_expr)?;
                                let idx = self.eval_expr(idx_expr)?;
                                self.delete_index(&obj, &idx);
                                Ok(Value::Boolean(true))
                            }
                            _ => {
                                self.eval_expr(operand)?;
                                Ok(Value::Boolean(true))
                            }
                        }
                    }
                    "-" => {
                        let v = self.eval_expr(operand)?;
                        Ok(Value::Number(-v.to_number()))
                    }
                    "+" => {
                        let v = self.eval_expr(operand)?;
                        Ok(Value::Number(v.to_number()))
                    }
                    "!" => {
                        let v = self.eval_expr(operand)?;
                        Ok(Value::Boolean(!v.is_truthy()))
                    }
                    "~" => {
                        let v = self.eval_expr(operand)?;
                        Ok(Value::Number(!(v.to_number() as i32) as f64))
                    }
                    _ => Err(JsErr::Browser(BrowserError::JsError)),
                }
            }
            Expr::Update(op, target, prefix) => {
                let old = self.read_target(target)?;
                let n = old.to_number();
                let new = if op == "++" { n + 1.0 } else { n - 1.0 };
                self.assign_to(target, Value::Number(new))?;
                if *prefix {
                    Ok(Value::Number(new))
                } else {
                    Ok(Value::Number(n))
                }
            }
            Expr::Call(callee, args) => {
                // The receiver (`this`) is the object of a member /
                // index callee, else undefined (global scope lookup
                // supplies `this` as undefined; functions read it
                // via the "this" binding).
                let (func_val, this_val) = match callee.as_ref() {
                    Expr::Member(obj_expr, prop) => {
                        let obj = self.eval_expr(obj_expr)?;
                        let f = self.get_member(&obj, prop)?;
                        (f, obj)
                    }
                    Expr::Index(obj_expr, idx_expr) => {
                        let obj = self.eval_expr(obj_expr)?;
                        let idx = self.eval_expr(idx_expr)?;
                        let f = self.get_index(&obj, &idx)?;
                        (f, obj)
                    }
                    _ => (self.eval_expr(callee)?, Value::Undefined),
                };
                let mut arg_values = Vec::new();
                for a in args {
                    arg_values.push(self.eval_expr(a)?);
                }
                self.call_value(&func_val, this_val, arg_values)
            }
            Expr::Member(obj_expr, prop) => {
                let obj = self.eval_expr(obj_expr)?;
                self.get_member(&obj, prop)
            }
            Expr::Index(obj_expr, idx_expr) => {
                let obj = self.eval_expr(obj_expr)?;
                let idx = self.eval_expr(idx_expr)?;
                self.get_index(&obj, &idx)
            }
            Expr::Array(elements) => {
                let mut values = Vec::new();
                for e in elements {
                    values.push(self.eval_expr(e)?);
                }
                Ok(make_array(values))
            }
            Expr::Object(props) => {
                let obj = Arc::new(Mutex::new(JsObject::new()));
                for (key, val_expr) in props {
                    let val = self.eval_expr(val_expr)?;
                    // A method's `this` is the object being built:
                    // functions close over the defining scope, and
                    // method calls set "this" from the receiver, so
                    // no special-casing is needed here.
                    obj.lock().set(key, val);
                }
                Ok(Value::Object(obj))
            }
            Expr::Function { name, params, body } => {
                let f = Function::user(
                    name.clone().unwrap_or_default(),
                    params.clone(),
                    body.clone(),
                    self.current_scope(),
                );
                Ok(Value::Function(Arc::new(f)))
            }
            Expr::Arrow { params, body } => {
                // Arrows close over the defining scope (and inherit
                // its `this` via the scope chain — "this" is looked
                // up as an ordinary binding, which is how the
                // captured value reaches the body).
                let f = Function::user(
                    String::new(),
                    params.clone(),
                    body.clone(),
                    self.current_scope(),
                );
                Ok(Value::Function(Arc::new(f)))
            }
            Expr::Assign { op, target, value } => {
                let rhs = self.eval_expr(value)?;
                match op {
                    None => self.assign_to(target, rhs),
                    Some(op) => {
                        let old = self.read_target(target)?;
                        let new = self.apply_compound(op, &old, &rhs)?;
                        self.assign_to(target, new)
                    }
                }
            }
            Expr::New(callee, args) => {
                let mut arg_values = Vec::new();
                for a in args {
                    arg_values.push(self.eval_expr(a)?);
                }
                self.eval_new(callee, arg_values)
            }
        }
    }

    /// Binary operators (both sides already evaluated, except the
    /// short-circuiting ones handled in `eval_expr`).
    fn eval_binary(&mut self, op: &str, left: Value, right: Value) -> Result<Value, JsErr> {
        match op {
            "+" => match (&left, &right) {
                (Value::Number(a), Value::Number(b)) => Ok(Value::Number(a + b)),
                (Value::String(_), _) | (_, Value::String(_)) => {
                    Ok(Value::String(alloc::format!("{}{}", left.to_string(), right.to_string())))
                }
                _ => Ok(Value::Number(left.to_number() + right.to_number())),
            },
            "-" => Ok(Value::Number(left.to_number() - right.to_number())),
            "*" => Ok(Value::Number(left.to_number() * right.to_number())),
            "/" => {
                let (a, b) = (left.to_number(), right.to_number());
                if b == 0.0 {
                    if a == 0.0 || a.is_nan() {
                        Ok(Value::Number(f64::NAN))
                    } else if (a > 0.0) == (b.is_sign_positive()) {
                        Ok(Value::Number(f64::INFINITY))
                    } else {
                        Ok(Value::Number(f64::NEG_INFINITY))
                    }
                } else {
                    Ok(Value::Number(a / b))
                }
            }
            "%" => {
                let (a, b) = (left.to_number(), right.to_number());
                if b == 0.0 {
                    Ok(Value::Number(f64::NAN))
                } else {
                    Ok(Value::Number(a % b))
                }
            }
            "**" => Ok(Value::Number(pow_approx(left.to_number(), right.to_number()))),
            "==" => Ok(Value::Boolean(left.to_string() == right.to_string())),
            "!=" => Ok(Value::Boolean(left.to_string() != right.to_string())),
            "===" => Ok(Value::Boolean(strict_eq(&left, &right))),
            "!==" => Ok(Value::Boolean(!strict_eq(&left, &right))),
            "<" => Ok(Value::Boolean(compare_values(&left, &right) == core::cmp::Ordering::Less)),
            ">" => Ok(Value::Boolean(compare_values(&left, &right) == core::cmp::Ordering::Greater)),
            "<=" => Ok(Value::Boolean(compare_values(&left, &right) != core::cmp::Ordering::Greater)),
            ">=" => Ok(Value::Boolean(compare_values(&left, &right) != core::cmp::Ordering::Less)),
            "&" => Ok(Value::Number((left.to_number() as i32 & right.to_number() as i32) as f64)),
            "|" => Ok(Value::Number((left.to_number() as i32 | right.to_number() as i32) as f64)),
            "^" => Ok(Value::Number((left.to_number() as i32 ^ right.to_number() as i32) as f64)),
            "<<" => Ok(Value::Number(((left.to_number() as i32) << (right.to_number() as u32 & 31)) as f64)),
            ">>" => Ok(Value::Number(((left.to_number() as i32) >> (right.to_number() as u32 & 31)) as f64)),
            ">>>" => Ok(Value::Number((((left.to_number() as i32) as u32) >> (right.to_number() as u32 & 31)) as f64)),
            "in" => {
                let key = left.to_string();
                Ok(Value::Boolean(match &right {
                    Value::Object(o) => o.lock().properties.contains_key(&key),
                    Value::Array(a) => {
                        key == "length" || key.parse::<usize>().map(|i| i < a.lock().len()).unwrap_or(false)
                    }
                    _ => false,
                }))
            }
            "instanceof" => Ok(Value::Boolean(self.instanceof(&left, &right))),
            _ => Ok(Value::Undefined),
        }
    }

    fn instanceof(&self, value: &Value, ctor: &Value) -> bool {
        let name = match ctor {
            Value::Function(f) => f.name.clone(),
            Value::Object(o) => match o.lock().get("name") {
                Value::String(s) => s,
                _ => return false,
            },
            _ => return false,
        };
        match (name.as_str(), value) {
            ("Array", Value::Array(_)) => true,
            ("String", Value::String(_)) => true,
            ("Number", Value::Number(_)) => true,
            ("Boolean", Value::Boolean(_)) => true,
            ("Object", Value::Object(_)) => true,
            ("Function", Value::Function(_)) => true,
            (_, Value::Object(o)) => o.lock().ctor.as_deref() == Some(name.as_str()),
            _ => false,
        }
    }

    /// Call a value as a function, with `this`.
    fn call_value(&mut self, func_val: &Value, this_val: Value, args: Vec<Value>) -> Result<Value, JsErr> {
        match func_val {
            Value::Function(f) => self.call_function(f, this_val, args),
            // TK2-20: calling a non-function throws a TypeError — the
            // old arm returned Undefined, so `undefinedFn()` and
            // `undefinedVar.foo()` (via get_member, now also throwing)
            // both ran on silently.
            _ => Err(JsErr::Throw(Value::String(alloc::format!(
                "TypeError: {} is not a function",
                func_val.type_of()
            )))),
        }
    }

    /// Call a function value. User functions get a fresh scope whose
    /// parent is the scope the function was defined in (the closure);
    /// `this` and `arguments` are bound in it.
    fn call_function(&mut self, func: &Arc<Function>, this_val: Value, args: Vec<Value>) -> Result<Value, JsErr> {
        if let Some(native) = func.native {
            return native(self, func.kind, this_val, args);
        }
        if self.depth >= 200 {
            return Err(JsErr::Browser(BrowserError::JsError));
        }
        self.depth += 1;
        let parent = func.captured.clone().unwrap_or_else(|| self.global.clone());
        let call_scope = Scope::new(Some(parent));
        call_scope.vars.lock().insert(String::from("this"), this_val);
        call_scope
            .vars
            .lock()
            .insert(String::from("arguments"), make_array(args.clone()));
        for (i, param) in func.params.iter().enumerate() {
            let value = args.get(i).cloned().unwrap_or(Value::Undefined);
            call_scope.vars.lock().insert(param.clone(), value);
        }
        self.scopes.push(call_scope);
        let mut result = Value::Undefined;
        let mut flow = Flow::Normal(Value::Undefined);
        for stmt in &func.body {
            match self.eval_statement(stmt)? {
                Flow::Normal(_) => {}
                Flow::Return(v) => {
                    result = v;
                    flow = Flow::Normal(Value::Undefined);
                    break;
                }
                Flow::Throw(v) => {
                    flow = Flow::Throw(v);
                    break;
                }
                // break/continue at function top level: stop.
                Flow::Break | Flow::Continue => break,
            }
        }
        self.scopes.pop();
        self.depth -= 1;
        match flow {
            Flow::Throw(v) => Err(JsErr::Throw(v)),
            _ => Ok(result),
        }
    }

    /// `new Callee(args)`.
    fn eval_new(&mut self, callee: &Expr, args: Vec<Value>) -> Result<Value, JsErr> {
        // Built-in constructors are globals (Object/Array/String/
        // Number/Boolean/Error) — the callee is usually an identifier.
        if let Expr::Identifier(name) = callee {
            match name.as_str() {
                "Object" => {
                    if let Some(Value::Object(_)) = args.first() {
                        return Ok(args[0].clone());
                    }
                    return Ok(make_object(vec![]));
                }
                "Array" => {
                    if args.len() == 1 {
                        if let Value::Number(n) = args[0] {
                            let len = n as usize;
                            return Ok(make_array(vec![Value::Undefined; len]));
                        }
                    }
                    return Ok(make_array(args));
                }
                "String" => {
                    return Ok(Value::String(args.first().map(|v| v.to_string()).unwrap_or_default()));
                }
                "Number" => {
                    return Ok(Value::Number(args.first().map(|v| v.to_number()).unwrap_or(0.0)));
                }
                "Boolean" => {
                    return Ok(Value::Boolean(args.first().map(|v| v.is_truthy()).unwrap_or(false)));
                }
                "Error" => {
                    let msg = args.first().map(|v| v.to_string()).unwrap_or_default();
                    let o = make_object(vec![
                        (String::from("message"), Value::String(msg)),
                        (String::from("name"), Value::String(String::from("Error"))),
                    ]);
                    if let Value::Object(rc) = &o {
                        rc.lock().ctor = Some(String::from("Error"));
                    }
                    return Ok(o);
                }
                _ => {}
            }
        }
        // User-defined constructor: call it with a fresh object as
        // `this`; if it returns an object, that wins, else `this`.
        let func_val = self.eval_expr(callee)?;
        if let Value::Function(f) = &func_val {
            let this_obj = Arc::new(Mutex::new(JsObject::new()));
            this_obj.lock().ctor = Some(f.name.clone());
            let this_val = Value::Object(this_obj);
            let ret = self.call_function(f, this_val.clone(), args)?;
            match ret {
                Value::Object(_) | Value::Array(_) | Value::Function(_) => Ok(ret),
                _ => Ok(this_val),
            }
        } else {
            // TK2-20: `new` on a non-constructor throws, like
            // calling a non-function (see call_value above).
            Err(JsErr::Throw(Value::String(alloc::format!(
                "TypeError: {} is not a constructor",
                func_val.type_of()
            ))))
        }
    }
}

/// `<` / `>` ordering: numbers numerically, strings
/// lexicographically, anything else by stringified value.
fn compare_values(a: &Value, b: &Value) -> core::cmp::Ordering {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y).unwrap_or(core::cmp::Ordering::Equal),
        (Value::String(x), Value::String(y)) => x.cmp(y),
        _ => a.to_string().cmp(&b.to_string()),
    }
}

/// Member access, index access, and the DOM bridge.
impl JsContext {
    /// Get `obj.prop`. Synthesizes methods for strings, arrays,
    /// numbers and DOM nodes, and computes DOM data properties
    /// (textContent etc.) from the live document on every access.
    ///
    /// TK2-20: reading a property of `null` / `undefined` throws a
    /// TypeError, like a real JS engine — the old `_` arm returned
    /// Undefined for every unhandled receiver, so
    /// `undefinedVar.foo()` silently evaluated to Undefined and the
    /// block ran on past the throwing statement with no report.
    pub fn get_member(&mut self, obj: &Value, prop: &str) -> Result<Value, JsErr> {
        if matches!(obj, Value::Null | Value::Undefined) {
            return Err(JsErr::Throw(Value::String(alloc::format!(
                "TypeError: Cannot read properties of {} (reading '{}')",
                obj.type_of(),
                prop
            ))));
        }
        match obj {
            Value::Object(o) => {
                // A `style` object reads/writes the element's
                // computed styles directly.
                if let Some(DomRef::Style(path)) = o.lock().dom.clone() {
                    return Ok(self.style_get(&path, prop));
                }
                // Stored properties first (custom props, onclick,
                // listener arrays, user overrides of methods).
                {
                    let borrowed = o.lock();
                    if let Some(v) = borrowed.properties.get(prop) {
                        return Ok(v.clone());
                    }
                }
                // DOM-synthesized properties and methods.
                if let Some(dom) = o.lock().dom.clone() {
                    match dom {
                        DomRef::Element(path) => {
                            if let Some(v) = self.dom_element_get(&path, prop)? {
                                return Ok(v);
                            }
                        }
                        DomRef::Document => {
                            if let Some(v) = self.dom_document_get(prop)? {
                                return Ok(v);
                            }
                        }
                        DomRef::Window => {
                            if let Some(v) = self.dom_window_get(prop) {
                                return Ok(v);
                            }
                        }
                        DomRef::Style(_) => {}
                    }
                }
                // Object.prototype methods.
                match prop {
                    "hasOwnProperty" => Ok(native_fn("hasOwnProperty", 2, native_object_proto)),
                    "toString" => Ok(native_fn("toString", 0, native_object_proto)),
                    "valueOf" => Ok(native_fn("valueOf", 1, native_object_proto)),
                    _ => Ok(Value::Undefined),
                }
            }
            Value::Array(a) => {
                if prop == "length" {
                    return Ok(Value::Number(a.lock().len() as f64));
                }
                if let Some(kind) = array_method_kind(prop) {
                    return Ok(native_fn(prop, kind, native_array_method));
                }
                match prop {
                    "toString" => Ok(native_fn("toString", 21, native_array_method)),
                    _ => Ok(Value::Undefined),
                }
            }
            Value::String(s) => {
                if prop == "length" {
                    return Ok(Value::Number(s.chars().count() as f64));
                }
                if let Some(kind) = string_method_kind(prop) {
                    return Ok(native_fn(prop, kind, native_string_method));
                }
                match prop {
                    "toString" | "valueOf" => Ok(Value::String(s.clone())),
                    _ => Ok(Value::Undefined),
                }
            }
            Value::Number(_) => match prop {
                "toString" => Ok(native_fn("toString", 0, native_number_method)),
                "toFixed" => Ok(native_fn("toFixed", 1, native_number_method)),
                "valueOf" => Ok(native_fn("valueOf", 2, native_number_method)),
                _ => Ok(Value::Undefined),
            },
            Value::Boolean(_) => match prop {
                "toString" => Ok(native_fn("toString", 0, native_bool_method)),
                "valueOf" => Ok(native_fn("valueOf", 1, native_bool_method)),
                _ => Ok(Value::Undefined),
            },
            Value::Function(f) => match prop {
                "length" => Ok(Value::Number(f.params.len() as f64)),
                "name" => Ok(Value::String(f.name.clone())),
                "call" => Ok(native_fn("call", 0, native_function_method)),
                "apply" => Ok(native_fn("apply", 1, native_function_method)),
                _ => Ok(Value::Undefined),
            },
            _ => Ok(Value::Undefined),
        }
    }

    /// Set `obj.prop = value`.
    pub fn set_member(&mut self, obj: &Value, prop: &str, value: Value) -> Result<(), JsErr> {
        match obj {
            Value::Object(o) => {
                if let Some(DomRef::Style(path)) = o.lock().dom.clone() {
                    self.style_set(&path, prop, &value.to_string());
                    return Ok(());
                }
                if let Some(DomRef::Element(path)) = o.lock().dom.clone() {
                    if self.dom_element_set(&path, prop, value.clone())? {
                        return Ok(());
                    }
                }
                if let Some(DomRef::Document) = o.lock().dom.clone() {
                    if prop == "title" {
                        self.dom_set_title(&value.to_string());
                        return Ok(());
                    }
                }
                o.lock().set(prop, value);
                Ok(())
            }
            Value::Array(a) => {
                if prop == "length" {
                    let len = value.to_number().max(0.0) as usize;
                    a.lock().resize(len, Value::Undefined);
                    return Ok(());
                }
                // `arr.foo = x` stores a plain property — arrays
                // have no property bag, so ignore non-index props.
                if let Ok(i) = prop.parse::<usize>() {
                    self.set_index(obj, &Value::Number(i as f64), value)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub fn get_index(&mut self, obj: &Value, idx: &Value) -> Result<Value, JsErr> {
        // TK2-20: indexing `null` / `undefined` throws, as in
        // get_member above — `undefinedVar[0]` is a TypeError, not
        // Undefined.
        if matches!(obj, Value::Null | Value::Undefined) {
            return Err(JsErr::Throw(Value::String(alloc::format!(
                "TypeError: Cannot read properties of {} (reading '{}')",
                obj.type_of(),
                idx.to_string()
            ))));
        }
        match obj {
            Value::Array(a) => {
                if let Value::String(s) = idx {
                    if s == "length" {
                        return Ok(Value::Number(a.lock().len() as f64));
                    }
                }
                let n = idx.to_number();
                if n == trunc_f64(n) && n >= 0.0 {
                    let i = n as usize;
                    let borrowed = a.lock();
                    if i < borrowed.len() {
                        return Ok(borrowed[i].clone());
                    }
                }
                Ok(Value::Undefined)
            }
            Value::String(s) => {
                let n = idx.to_number();
                if n == trunc_f64(n) && n >= 0.0 {
                    if let Some(c) = s.chars().nth(n as usize) {
                        return Ok(Value::String(c.to_string()));
                    }
                }
                Ok(Value::Undefined)
            }
            Value::Object(_) => {
                let key = idx.to_string();
                self.get_member(obj, &key)
            }
            _ => Ok(Value::Undefined),
        }
    }

    pub fn set_index(&mut self, obj: &Value, idx: &Value, value: Value) -> Result<(), JsErr> {
        match obj {
            Value::Array(a) => {
                if let Value::String(s) = idx {
                    if s == "length" {
                        let len = value.to_number().max(0.0) as usize;
                        a.lock().resize(len, Value::Undefined);
                        return Ok(());
                    }
                }
                let n = idx.to_number();
                if n == trunc_f64(n) && n >= 0.0 {
                    let i = n as usize;
                    let mut borrowed = a.lock();
                    if i >= borrowed.len() {
                        borrowed.resize(i + 1, Value::Undefined);
                    }
                    borrowed[i] = value;
                }
                Ok(())
            }
            Value::Object(_) => {
                let key = idx.to_string();
                self.set_member(obj, &key, value)
            }
            _ => Ok(()),
        }
    }

    fn delete_member(&mut self, obj: &Value, prop: &str) {
        if let Value::Object(o) = obj {
            o.lock().properties.remove(prop);
        }
    }

    fn delete_index(&mut self, obj: &Value, idx: &Value) {
        match obj {
            Value::Array(a) => {
                let n = idx.to_number();
                if n == trunc_f64(n) && n >= 0.0 {
                    let i = n as usize;
                    let mut borrowed = a.lock();
                    if i < borrowed.len() {
                        borrowed[i] = Value::Undefined;
                    }
                }
            }
            Value::Object(_) => {
                let key = idx.to_string();
                self.delete_member(obj, &key);
            }
            _ => {}
        }
    }

    // ---- DOM wrappers ----

    /// Wrapper object for the element at `path` (cached by path).
    pub fn element_wrapper(&mut self, path: &str) -> Value {
        if let Some(w) = self.wrappers.get(path) {
            return Value::Object(w.clone());
        }
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().dom = Some(DomRef::Element(String::from(path)));
        self.wrappers.insert(String::from(path), o.clone());
        Value::Object(o)
    }

    fn document_wrapper(&mut self) -> Arc<Mutex<JsObject>> {
        if let Some(d) = &self.document_obj {
            return d.clone();
        }
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().dom = Some(DomRef::Document);
        self.document_obj = Some(o.clone());
        o
    }

    fn window_wrapper(&mut self) -> Arc<Mutex<JsObject>> {
        if let Some(w) = &self.window_obj {
            return w.clone();
        }
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().dom = Some(DomRef::Window);
        self.window_obj = Some(o.clone());
        o
    }

    fn style_wrapper(&self, path: &str) -> Value {
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().dom = Some(DomRef::Style(String::from(path)));
        Value::Object(o)
    }

    /// Read-only access to the element at `path` (document tree or
    /// detached store).
    fn with_element<R>(&self, path: &str, f: impl FnOnce(&html::Element) -> R) -> Option<R> {
        if let Some(rest) = path.strip_prefix('d') {
            // Detached node: "d3", or "d3/0/2" for a child of one.
            let (id_str, tail) = match rest.find('/') {
                Some(i) => (&rest[..i], &rest[i + 1..]),
                None => (rest, ""),
            };
            let id: u32 = id_str.parse().ok()?;
            let elem = self.detached.get(&id)?;
            if tail.is_empty() {
                return Some(f(elem));
            }
            return html::element_at_in(elem, tail).map(f);
        }
        let dom = self.dom.as_ref()?;
        let doc = dom.lock();
        html::element_at(&doc, path).map(f)
    }

    fn with_element_mut<R>(&mut self, path: &str, f: impl FnOnce(&mut html::Element) -> R) -> Option<R> {
        if let Some(rest) = path.strip_prefix('d') {
            let (id_str, tail) = match rest.find('/') {
                Some(i) => (&rest[..i], &rest[i + 1..]),
                None => (rest, ""),
            };
            let id: u32 = id_str.parse().ok()?;
            let elem = self.detached.get_mut(&id)?;
            if tail.is_empty() {
                return Some(f(elem));
            }
            return html::element_at_in_mut(elem, tail).map(f);
        }
        let dom = self.dom.clone()?;
        let mut doc = dom.lock();
        html::element_at_mut(&mut doc, path).map(f)
    }

    /// DOM-synthesized element properties/methods. Returns
    /// `Ok(None)` for names that are not DOM-known (caller falls
    /// back to stored properties / Undefined).
    fn dom_element_get(&mut self, path: &str, prop: &str) -> Result<Option<Value>, JsErr> {
        match prop {
            "tagName" => Ok(self.with_element(path, |e| Value::String(e.tag.to_ascii_uppercase()))),
            "id" => Ok(Some(Value::String(
                self.with_element(path, |e| e.get_attr("id").unwrap_or("").to_string())
                    .unwrap_or_default(),
            ))),
            "className" => Ok(Some(Value::String(
                self.with_element(path, |e| e.get_attr("class").unwrap_or("").to_string())
                    .unwrap_or_default(),
            ))),
            "value" => Ok(Some(Value::String(
                self.with_element(path, |e| e.get_attr("value").unwrap_or("").to_string())
                    .unwrap_or_default(),
            ))),
            "textContent" | "innerText" => Ok(Some(Value::String(
                self.with_element(path, |e| html::text_content(e)).unwrap_or_default(),
            ))),
            "innerHTML" => Ok(Some(Value::String(
                self.with_element(path, |e| html::serialize_children(e)).unwrap_or_default(),
            ))),
            "style" => Ok(Some(self.style_wrapper(path))),
            "children" => {
                let paths = self.with_element(path, |e| {
                    e.children
                        .iter()
                        .enumerate()
                        .filter_map(|(i, n)| match n {
                            html::Node::Element(_) => Some(child_path(path, i)),
                            _ => None,
                        })
                        .collect::<Vec<String>>()
                }).unwrap_or_default();
                let mut wrappers = Vec::new();
                for p in paths {
                    wrappers.push(self.element_wrapper(&p));
                }
                Ok(Some(make_array(wrappers)))
            }
            "parentNode" => {
                let parent = parent_path(path);
                Ok(match parent {
                    Some(p) => Some(self.element_wrapper(&p)),
                    None => Some(Value::Null),
                })
            }
            "addEventListener" => Ok(Some(native_fn("addEventListener", 12, native_dom_method))),
            "removeEventListener" => Ok(Some(native_fn("removeEventListener", 13, native_dom_method))),
            "appendChild" => Ok(Some(native_fn("appendChild", 6, native_dom_method))),
            "removeChild" => Ok(Some(native_fn("removeChild", 7, native_dom_method))),
            "setAttribute" => Ok(Some(native_fn("setAttribute", 8, native_dom_method))),
            "getAttribute" => Ok(Some(native_fn("getAttribute", 9, native_dom_method))),
            "removeAttribute" => Ok(Some(native_fn("removeAttribute", 10, native_dom_method))),
            "hasAttribute" => Ok(Some(native_fn("hasAttribute", 11, native_dom_method))),
            "getElementsByTagName" => Ok(Some(native_fn("getElementsByTagName", 3, native_dom_method))),
            "getElementsByClassName" => Ok(Some(native_fn("getElementsByClassName", 4, native_dom_method))),
            "querySelector" => Ok(Some(native_fn("querySelector", 1, native_dom_method))),
            "querySelectorAll" => Ok(Some(native_fn("querySelectorAll", 2, native_dom_method))),
            _ => Ok(None),
        }
    }

    /// DOM element property assignment. Returns Ok(true) when the
    /// assignment was handled (not stored as a plain property).
    fn dom_element_set(&mut self, path: &str, prop: &str, value: Value) -> Result<bool, JsErr> {
        match prop {
            "id" | "className" | "value" => {
                let attr = if prop == "className" { "class" } else { prop };
                let v = value.to_string();
                self.with_element_mut(path, |e| html::set_attr(e, attr, &v));
                self.needs_rerender = true;
                Ok(true)
            }
            "textContent" | "innerText" => {
                let v = value.to_string();
                self.with_element_mut(path, |e| html::set_text_content(e, &v));
                self.needs_rerender = true;
                Ok(true)
            }
            "innerHTML" => {
                let v = value.to_string();
                let nodes = html::parse_fragment(&v);
                self.with_element_mut(path, |e| e.children = nodes);
                self.needs_rerender = true;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// DOM-synthesized document properties/methods.
    fn dom_document_get(&mut self, prop: &str) -> Result<Option<Value>, JsErr> {
        let dom = match &self.dom {
            Some(d) => d.clone(),
            None => return Ok(None),
        };
        match prop {
            "documentElement" => Ok(Some(self.element_wrapper(""))),
            "body" => {
                let p = dom.lock();
                let path = html::find_first_tag(&p, "body");
                Ok(path.map(|p| self.element_wrapper(&p)))
            }
            "head" => {
                let p = dom.lock();
                let path = html::find_first_tag(&p, "head");
                Ok(path.map(|p| self.element_wrapper(&p)))
            }
            "title" => {
                let t = dom.lock();
                let title = html::find_first_tag(&t, "title")
                    .and_then(|p| html::element_at(&t, &p).map(html::text_content))
                    .unwrap_or_default();
                Ok(Some(Value::String(title)))
            }
            "getElementById" => Ok(Some(native_fn("getElementById", 0, native_dom_method))),
            "querySelector" => Ok(Some(native_fn("querySelector", 1, native_dom_method))),
            "querySelectorAll" => Ok(Some(native_fn("querySelectorAll", 2, native_dom_method))),
            "getElementsByTagName" => Ok(Some(native_fn("getElementsByTagName", 3, native_dom_method))),
            "getElementsByClassName" => Ok(Some(native_fn("getElementsByClassName", 4, native_dom_method))),
            "createElement" => Ok(Some(native_fn("createElement", 5, native_dom_method))),
            "addEventListener" => Ok(Some(native_fn("addEventListener", 12, native_dom_method))),
            "removeEventListener" => Ok(Some(native_fn("removeEventListener", 13, native_dom_method))),
            _ => Ok(None),
        }
    }

    fn dom_set_title(&mut self, title: &str) {
        let dom = match &self.dom {
            Some(d) => d.clone(),
            None => return,
        };
        let mut doc = dom.lock();
        if let Some(p) = html::find_first_tag(&doc, "title") {
            if let Some(elem) = html::element_at_mut(&mut doc, &p) {
                html::set_text_content(elem, title);
            }
        }
        self.needs_rerender = true;
    }

    /// DOM-synthesized window properties/methods.
    fn dom_window_get(&mut self, prop: &str) -> Option<Value> {
        match prop {
            "document" => self.document_obj.clone().map(Value::Object),
            "window" => self.window_obj.clone().map(Value::Object),
            "alert" => Some(native_fn("alert", 0, native_window_method)),
            "addEventListener" => Some(native_fn("addEventListener", 12, native_dom_method)),
            "removeEventListener" => Some(native_fn("removeEventListener", 13, native_dom_method)),
            _ => None,
        }
    }

    /// Read one `style` property (kebab-case in computed styles;
    /// JS uses camelCase, e.g. `backgroundColor`).
    fn style_get(&self, path: &str, prop: &str) -> Value {
        let css = css_prop_name(prop);
        self.with_element(path, |e| {
            e.computed_styles
                .iter()
                .find(|(k, _)| k == &css)
                .map(|(_, v)| Value::String(v.clone()))
                .unwrap_or(Value::String(String::new()))
        })
        .unwrap_or(Value::String(String::new()))
    }

    /// Write one `style` property and mark the page for re-layout.
    fn style_set(&mut self, path: &str, prop: &str, value: &str) {
        let css = css_prop_name(prop);
        let v = String::from(value);
        self.with_element_mut(path, |e| {
            if let Some(slot) = e.computed_styles.iter_mut().find(|(k, _)| k == &css) {
                slot.1 = v;
            } else {
                e.computed_styles.push((css, v));
            }
        });
        self.needs_rerender = true;
    }

    // ---- events ----

    /// Dispatch an event of `type_` to `target`: all listeners
    /// registered with addEventListener, then the `on<type>`
    /// property if it is a function. Returns whether any handler ran.
    pub fn dispatch_event(&mut self, target: &Value, type_: &str) -> Result<bool, JsErr> {
        let mut handled = false;
        let key = alloc::format!("__listeners_{}", type_);
        let on_key = alloc::format!("on{}", type_);
        if let Value::Object(o) = target {
            let listeners = o.lock().get(&key);
            if let Value::Array(arr) = listeners {
                let fns: Vec<Value> = arr.lock().clone();
                for f in fns {
                    let event = self.make_event(type_, target.clone());
                    self.call_value(&f, target.clone(), vec![event])?;
                    handled = true;
                }
            }
            let handler = o.lock().get(&on_key);
            if let Value::Function(_) = handler {
                let event = self.make_event(type_, target.clone());
                self.call_value(&handler, target.clone(), vec![event])?;
                handled = true;
            }
        }
        Ok(handled)
    }

    fn make_event(&mut self, type_: &str, target: Value) -> Value {
        make_object(vec![
            (String::from("type"), Value::String(String::from(type_))),
            (String::from("target"), target),
        ])
    }

    /// Dispatch a click on the element at `path`. Returns whether a
    /// handler ran.
    pub fn dispatch_click(&mut self, path: &str) -> bool {
        self.steps = 0;
        let target = self.element_wrapper(path);
        match self.dispatch_event(&target, "click") {
            Ok(h) => h,
            Err(JsErr::Throw(v)) => {
                self.log(&alloc::format!("Uncaught {} in click handler", v.to_string()));
                false
            }
            Err(_) => false,
        }
    }

    /// Fire the `load` event on `window` (after all scripts ran).
    pub fn fire_load(&mut self) {
        self.steps = 0;
        if let Some(w) = self.window_obj.clone() {
            let target = Value::Object(w);
            match self.dispatch_event(&target, "load") {
                Ok(_) => {}
                Err(JsErr::Throw(v)) => {
                    self.log(&alloc::format!("Uncaught {} in load handler", v.to_string()));
                }
                Err(_) => {}
            }
        }
    }
}

/// Child path: parent path + node index within the parent's children.
fn child_path(parent: &str, index: usize) -> String {
    if parent.is_empty() {
        alloc::format!("{}", index)
    } else {
        alloc::format!("{}/{}", parent, index)
    }
}

/// Parent path of a path, or None for the root / a top-level
/// detached node.
fn parent_path(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    match path.rfind('/') {
        Some(i) => Some(String::from(&path[..i])),
        None => {
            if path.starts_with('d') {
                None
            } else {
                Some(String::new())
            }
        }
    }
}

/// JS camelCase style property -> CSS kebab-case
/// (`backgroundColor` -> `background-color`).
fn css_prop_name(prop: &str) -> String {
    let mut out = String::new();
    for c in prop.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// ---- native builtin implementations ----

fn arg_num(args: &[Value], i: usize, default: f64) -> f64 {
    args.get(i).map(|v| v.to_number()).unwrap_or(default)
}

fn arg_str(args: &[Value], i: usize) -> String {
    args.get(i).map(|v| v.to_string()).unwrap_or_default()
}

/// console.log / error / warn (kind 0/1/2): join args with a
/// space, print to serial, keep in the output buffer.
fn native_console(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let parts: Vec<String> = args.iter().map(|v| v.to_string()).collect();
    let msg = parts.join(" ");
    let msg = match kind {
        1 => alloc::format!("error: {}", msg),
        2 => alloc::format!("warn: {}", msg),
        _ => msg,
    };
    ctx.log(&msg);
    Ok(Value::Undefined)
}

/// Math.* (kind per method id installed in `install_builtins`).
fn native_math(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let n = |i: usize| arg_num(&args, i, f64::NAN);
    let v = match kind {
        0 => floor_js(n(0)),
        1 => ceil_js(n(0)),
        2 => round_js(n(0)),
        3 => n(0).abs(),
        4 => {
            // min: no args -> Infinity; any NaN -> NaN.
            let mut m = f64::INFINITY;
            for a in &args {
                let x = a.to_number();
                if x.is_nan() {
                    return Ok(Value::Number(f64::NAN));
                }
                if x < m {
                    m = x;
                }
            }
            m
        }
        5 => {
            let mut m = f64::NEG_INFINITY;
            for a in &args {
                let x = a.to_number();
                if x.is_nan() {
                    return Ok(Value::Number(f64::NAN));
                }
                if x > m {
                    m = x;
                }
            }
            m
        }
        6 => sqrt_approx(n(0)),
        7 => pow_approx(n(0), n(1)),
        8 => ctx.random(),
        9 => trunc_f64(n(0)),
        10 => {
            let x = n(0);
            if x.is_nan() {
                f64::NAN
            } else if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        _ => f64::NAN,
    };
    Ok(Value::Number(v))
}

/// JSON.stringify (kind 0) / JSON.parse (kind 1).
fn native_json(_ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    if kind == 0 {
        let v = args.first().cloned().unwrap_or(Value::Undefined);
        return Ok(match json_stringify(&v, 0) {
            Some(s) => Value::String(s),
            None => Value::Undefined,
        });
    }
    let text = arg_str(&args, 0);
    let mut p = JsonParser { bytes: text.as_bytes(), pos: 0 };
    p.parse_value()
}

fn json_escape(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&alloc::format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_stringify(v: &Value, depth: usize) -> Option<String> {
    if depth > 64 {
        return None;
    }
    match v {
        Value::Undefined | Value::Function(_) => None,
        Value::Null => Some(String::from("null")),
        Value::Boolean(b) => Some(String::from(if *b { "true" } else { "false" })),
        Value::Number(n) => Some(if n.is_nan() || n.is_infinite() {
            String::from("null")
        } else {
            fmt_number(*n)
        }),
        Value::String(s) => Some(json_escape(s)),
        Value::Array(a) => {
            // Clone first (see Value::to_string): a self-referential
            // value would deadlock the lock while stringifying.
            let items: Vec<String> = a
                .lock()
                .clone()
                .iter()
                .map(|x| json_stringify(x, depth + 1).unwrap_or_else(|| String::from("null")))
                .collect();
            Some(alloc::format!("[{}]", items.join(",")))
        }
        Value::Object(o) => {
            let mut parts: Vec<String> = Vec::new();
            let props: Vec<(String, Value)> = o
                .lock()
                .properties
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (k, val) in props.iter() {
                if k.starts_with("__listeners_") {
                    continue;
                }
                if let Some(s) = json_stringify(val, depth + 1) {
                    parts.push(alloc::format!("{}:{}", json_escape(k), s));
                }
            }
            Some(alloc::format!("{{{}}}", parts.join(",")))
        }
    }
}

/// Minimal JSON parser (objects, arrays, strings with escapes,
/// numbers, true/false/null).
struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b' ' || b == b'\t' || b == b'\n' || b == b'\r' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<Value, JsErr> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => Ok(Value::String(self.parse_string()?)),
            Some(b't') => self.parse_literal("true", Value::Boolean(true)),
            Some(b'f') => self.parse_literal("false", Value::Boolean(false)),
            Some(b'n') => self.parse_literal("null", Value::Null),
            Some(_) => self.parse_number(),
            None => Err(JsErr::Browser(BrowserError::JsError)),
        }
    }

    fn parse_literal(&mut self, word: &str, value: Value) -> Result<Value, JsErr> {
        if self.bytes.len() >= self.pos + word.len()
            && &self.bytes[self.pos..self.pos + word.len()] == word.as_bytes()
        {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(JsErr::Browser(BrowserError::JsError))
        }
    }

    fn parse_number(&mut self) -> Result<Value, JsErr> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_digit() || b == b'-' || b == b'+' || b == b'.' || b == b'e' || b == b'E' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(JsErr::Browser(BrowserError::JsError));
        }
        let s = core::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("");
        s.parse::<f64>().map(Value::Number).map_err(|_| JsErr::Browser(BrowserError::JsError))
    }

    fn parse_string(&mut self) -> Result<String, JsErr> {
        // Assumes peek is '"'.
        self.pos += 1;
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(JsErr::Browser(BrowserError::JsError)),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    match self.peek() {
                        Some(b'n') => { out.push('\n'); self.pos += 1; }
                        Some(b't') => { out.push('\t'); self.pos += 1; }
                        Some(b'r') => { out.push('\r'); self.pos += 1; }
                        Some(b'b') => { out.push('\u{0008}'); self.pos += 1; }
                        Some(b'f') => { out.push('\u{000C}'); self.pos += 1; }
                        Some(b'/') => { out.push('/'); self.pos += 1; }
                        Some(b'\\') => { out.push('\\'); self.pos += 1; }
                        Some(b'"') => { out.push('"'); self.pos += 1; }
                        Some(b'u') => {
                            self.pos += 1;
                            let mut hex = String::new();
                            for _ in 0..4 {
                                match self.peek() {
                                    Some(c) => {
                                        hex.push(c as char);
                                        self.pos += 1;
                                    }
                                    None => return Err(JsErr::Browser(BrowserError::JsError)),
                                }
                            }
                            let v = u32::from_str_radix(&hex, 16).unwrap_or(0xFFFD);
                            out.push(char::from_u32(v).unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err(JsErr::Browser(BrowserError::JsError)),
                    }
                }
                Some(b) => {
                    out.push(b as char);
                    self.pos += 1;
                }
            }
        }
    }

    fn parse_array(&mut self) -> Result<Value, JsErr> {
        self.pos += 1; // consume '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b']') => {
                    self.pos += 1;
                    return Ok(make_array(items));
                }
                None => return Err(JsErr::Browser(BrowserError::JsError)),
                _ => {
                    items.push(self.parse_value()?);
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                        }
                        Some(b']') => {}
                        _ => return Err(JsErr::Browser(BrowserError::JsError)),
                    }
                }
            }
        }
    }

    fn parse_object(&mut self) -> Result<Value, JsErr> {
        self.pos += 1; // consume '{'
        let mut props: Vec<(String, Value)> = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(make_object(props));
                }
                None => return Err(JsErr::Browser(BrowserError::JsError)),
                Some(b'"') => {
                    let key = self.parse_string()?;
                    self.skip_ws();
                    if self.peek() != Some(b':') {
                        return Err(JsErr::Browser(BrowserError::JsError));
                    }
                    self.pos += 1;
                    let val = self.parse_value()?;
                    props.push((key, val));
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                        }
                        Some(b'}') => {}
                        _ => return Err(JsErr::Browser(BrowserError::JsError)),
                    }
                }
                _ => return Err(JsErr::Browser(BrowserError::JsError)),
            }
        }
    }
}

/// Object.keys / values / entries / assign (kind 0/1/2/3).
fn native_object(_ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    match kind {
        0 | 1 | 2 => {
            let mut out = Vec::new();
            if let Value::Object(o) = &target {
                for (k, v) in o.lock().properties.iter() {
                    match kind {
                        0 => out.push(Value::String(k.clone())),
                        1 => out.push(v.clone()),
                        _ => out.push(make_array(vec![Value::String(k.clone()), v.clone()])),
                    }
                }
            }
            Ok(make_array(out))
        }
        3 => {
            // assign(target, ...sources): copy own properties.
            if let Value::Object(t) = &target {
                for src in &args[1..] {
                    if let Value::Object(s) = src {
                        let props: Vec<(String, Value)> = s
                            .lock()
                            .properties
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        for (k, v) in props {
                            t.lock().set(&k, v);
                        }
                    }
                }
            }
            Ok(target)
        }
        _ => Ok(Value::Undefined),
    }
}

/// Array.isArray (kind 0).
fn native_array_static(_ctx: &mut JsContext, _kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    Ok(Value::Boolean(matches!(args.first(), Some(Value::Array(_)))))
}

/// Global functions: parseInt (0), parseFloat (1), isNaN (2),
/// isFinite (3), String (4), Number (5), Boolean (6).
fn native_global_fn(_ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => Ok(Value::Number(parse_int_js(&arg_str(&args, 0), args.get(1).map(|v| v.to_number() as i32)))),
        1 => Ok(Value::Number(parse_float_js(&arg_str(&args, 0)))),
        2 => Ok(Value::Boolean(args.first().map(|v| v.to_number().is_nan()).unwrap_or(true))),
        3 => Ok(Value::Boolean(args.first().map(|v| v.to_number().is_finite()).unwrap_or(false))),
        4 => Ok(Value::String(args.first().map(|v| v.to_string()).unwrap_or_default())),
        5 => Ok(Value::Number(args.first().map(|v| v.to_number()).unwrap_or(0.0))),
        6 => Ok(Value::Boolean(args.first().map(|v| v.is_truthy()).unwrap_or(false))),
        _ => Ok(Value::Undefined),
    }
}

fn parse_int_js(s: &str, radix_arg: Option<i32>) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return f64::NAN;
    }
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let mut radix = radix_arg.unwrap_or(0);
    let mut digits = rest;
    if radix == 0 {
        if digits.len() >= 2 && (digits.starts_with("0x") || digits.starts_with("0X")) {
            radix = 16;
        } else {
            radix = 10;
        }
    }
    if radix == 16 && digits.len() >= 2 && (digits.starts_with("0x") || digits.starts_with("0X")) {
        digits = &digits[2..];
    }
    if !(2..=36).contains(&radix) {
        return f64::NAN;
    }
    let mut value: f64 = 0.0;
    let mut any = false;
    for ch in digits.chars() {
        match ch.to_digit(radix as u32) {
            Some(d) => {
                value = value * radix as f64 + d as f64;
                any = true;
            }
            None => break,
        }
    }
    if !any {
        return f64::NAN;
    }
    if neg {
        -value
    } else {
        value
    }
}

fn parse_float_js(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return f64::NAN;
    }
    if t.starts_with("Infinity") || t.starts_with("+Infinity") {
        return f64::INFINITY;
    }
    if t.starts_with("-Infinity") {
        return f64::NEG_INFINITY;
    }
    // Longest leading numeric prefix.
    let bytes = t.as_bytes();
    let mut end = 0usize;
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    end = i;
    t[..end].parse::<f64>().unwrap_or(f64::NAN)
}

/// Object.prototype: toString (0), valueOf (1), hasOwnProperty (2).
fn native_object_proto(_ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => Ok(Value::String(this.to_string())),
        1 => Ok(this),
        2 => {
            let key = arg_str(&args, 0);
            Ok(Value::Boolean(match &this {
                Value::Object(o) => o.lock().properties.contains_key(&key),
                _ => false,
            }))
        }
        _ => Ok(Value::Undefined),
    }
}

/// Function.prototype.call (0) / apply (1).
fn native_function_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
    let call_args: Vec<Value> = if kind == 0 {
        args.get(1..).unwrap_or(&[]).to_vec()
    } else {
        match args.get(1) {
            Some(Value::Array(a)) => a.lock().clone(),
            _ => Vec::new(),
        }
    };
    ctx.call_value(&this, this_arg, call_args)
}

/// Boolean.prototype: toString (0), valueOf (1).
fn native_bool_method(_ctx: &mut JsContext, kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => Ok(Value::String(this.to_string())),
        _ => Ok(this),
    }
}

/// Number.prototype: toString (0), toFixed (1), valueOf (2).
fn native_number_method(_ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let n = this.to_number();
    match kind {
        0 => {
            let radix = args.first().map(|v| v.to_number() as i32).unwrap_or(10);
            if radix == 10 || !(2..=36).contains(&radix) {
                return Ok(Value::String(fmt_number(n)));
            }
            if n == trunc_f64(n) && n.abs() < 9.0e15 {
                let mut v = n as i64;
                let neg = v < 0;
                if neg {
                    v = -v;
                }
                let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
                let mut out = String::new();
                if v == 0 {
                    out.push('0');
                }
                let mut x = v;
                while x > 0 {
                    out.insert(0, digits[(x % radix as i64) as usize] as char);
                    x /= radix as i64;
                }
                if neg {
                    out.insert(0, '-');
                }
                return Ok(Value::String(out));
            }
            Ok(Value::String(fmt_number(n)))
        }
        1 => {
            let digits = arg_num(&args, 0, 0.0) as i32;
            let digits = digits.clamp(0, 20) as usize;
            Ok(Value::String(alloc::format!("{:.prec$}", n, prec = digits)))
        }
        _ => Ok(this),
    }
}

fn string_method_kind(prop: &str) -> Option<u32> {
    match prop {
        "charAt" => Some(0),
        "charCodeAt" => Some(1),
        "slice" => Some(2),
        "substring" => Some(3),
        "indexOf" => Some(4),
        "includes" => Some(5),
        "startsWith" => Some(6),
        "endsWith" => Some(7),
        "toUpperCase" => Some(8),
        "toLowerCase" => Some(9),
        "trim" => Some(10),
        "split" => Some(11),
        "replace" => Some(12),
        "repeat" => Some(13),
        "concat" => Some(14),
        "at" => Some(15),
        _ => None,
    }
}

/// JS slice/substring index normalization over `len` chars.
fn js_slice_range(len: i64, start: f64, end: Option<f64>, swap: bool) -> (usize, usize) {
    let norm = |v: f64, default: i64| -> i64 {
        if v.is_nan() {
            return default;
        }
        let i = trunc_f64(v) as i64;
        if i < 0 {
            // Clamp before adding: i may be i64::MIN, and
            // len + i would overflow (debug panic).
            if i <= -len {
                0
            } else {
                len + i
            }
        } else {
            i.min(len)
        }
    };
    let mut s = norm(start, 0);
    let mut e = match end {
        Some(v) => norm(v, len),
        None => len,
    };
    if swap && s > e {
        core::mem::swap(&mut s, &mut e);
    }
    if s > e {
        s = e;
    }
    (s as usize, e as usize)
}

fn str_index_of(s: &str, pat: &str, from: usize) -> i64 {
    if pat.is_empty() {
        return from.min(s.chars().count()) as i64;
    }
    let chars: Vec<char> = s.chars().collect();
    let needle: Vec<char> = pat.chars().collect();
    if needle.len() > chars.len() {
        return -1;
    }
    let start = from.min(chars.len());
    for i in start..=(chars.len() - needle.len()) {
        if chars[i..i + needle.len()] == needle[..] {
            return i as i64;
        }
    }
    -1
}

/// String.prototype methods (kind per `string_method_kind`).
fn native_string_method(_ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let s = this.to_string();
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len() as i64;
    let v = match kind {
        0 => {
            // charAt
            let i = arg_num(&args, 0, 0.0);
            if i == trunc_f64(i) && i >= 0.0 && (i as usize) < chars.len() {
                Value::String(chars[i as usize].to_string())
            } else {
                Value::String(String::new())
            }
        }
        1 => {
            let i = arg_num(&args, 0, 0.0);
            if i == trunc_f64(i) && i >= 0.0 && (i as usize) < chars.len() {
                Value::Number(chars[i as usize] as u32 as f64)
            } else {
                Value::Number(f64::NAN)
            }
        }
        2 | 3 => {
            let (a, b) = js_slice_range(len, arg_num(&args, 0, 0.0), args.get(1).map(|v| v.to_number()), kind == 3);
            Value::String(chars[a..b].iter().collect())
        }
        4 => Value::Number(str_index_of(&s, &arg_str(&args, 0), {
            let f = arg_num(&args, 1, 0.0);
            if f.is_nan() || f <= 0.0 {
                0
            } else {
                f as usize
            }
        }) as f64),
        5 => {
            let pat = arg_str(&args, 0);
            let from = arg_num(&args, 1, 0.0);
            let from = if from.is_nan() || from <= 0.0 { 0 } else { from as usize };
            Value::Boolean(str_index_of(&s, &pat, from) >= 0)
        }
        6 => {
            let pat = arg_str(&args, 0);
            let pos = arg_num(&args, 1, 0.0);
            let pos = if pos.is_nan() || pos <= 0.0 { 0 } else { (pos as usize).min(chars.len()) };
            let needle: Vec<char> = pat.chars().collect();
            Value::Boolean(pos + needle.len() <= chars.len() && chars[pos..pos + needle.len()] == needle[..])
        }
        7 => {
            let pat = arg_str(&args, 0);
            let end = args.get(1).map(|v| v.to_number()).unwrap_or(len as f64);
            let end = if end.is_nan() {
                len as usize
            } else if end < 0.0 {
                0
            } else {
                (end as usize).min(chars.len())
            };
            let needle: Vec<char> = pat.chars().collect();
            Value::Boolean(needle.len() <= end && chars[end - needle.len()..end] == needle[..])
        }
        8 => Value::String(s.to_uppercase()),
        9 => Value::String(s.to_lowercase()),
        10 => Value::String(String::from(s.trim())),
        11 => {
            // split(sep, limit)
            let sep = args.first().cloned().unwrap_or(Value::Undefined);
            let limit = args.get(1).map(|v| v.to_number() as usize);
            let mut parts: Vec<Value> = Vec::new();
            match &sep {
                Value::Undefined => parts.push(Value::String(s.clone())),
                Value::String(sep_s) if sep_s.is_empty() => {
                    for c in chars {
                        parts.push(Value::String(c.to_string()));
                    }
                }
                _ => {
                    let sep_s = sep.to_string();
                    for piece in s.split(sep_s.as_str()) {
                        parts.push(Value::String(String::from(piece)));
                    }
                }
            }
            if let Some(l) = limit {
                parts.truncate(l);
            }
            make_array(parts)
        }
        12 => {
            let search = arg_str(&args, 0);
            let replacement = arg_str(&args, 1);
            if search.is_empty() {
                Value::String(alloc::format!("{}{}", replacement, s))
            } else {
                Value::String(s.replacen(search.as_str(), replacement.as_str(), 1))
            }
        }
        13 => {
            let count = arg_num(&args, 0, 0.0);
            if count.is_nan() || count <= 0.0 {
                Value::String(String::new())
            } else {
                let count = (count as usize).min(10_000);
                Value::String(s.repeat(count))
            }
        }
        14 => {
            let mut out = s.clone();
            for a in &args {
                out.push_str(&a.to_string());
            }
            Value::String(out)
        }
        15 => {
            // at(index): negative counts from the end.
            let i = arg_num(&args, 0, 0.0);
            if i.is_nan() {
                return Ok(Value::Undefined);
            }
            let idx = if i < 0.0 {
                // As above: i as i64 may be i64::MIN.
                if i <= -(len as f64) {
                    -1
                } else {
                    len + i as i64
                }
            } else {
                i as i64
            };
            if idx >= 0 && (idx as usize) < chars.len() {
                Value::String(chars[idx as usize].to_string())
            } else {
                Value::Undefined
            }
        }
        _ => Value::Undefined,
    };
    Ok(v)
}

fn array_method_kind(prop: &str) -> Option<u32> {
    match prop {
        "push" => Some(0),
        "pop" => Some(1),
        "shift" => Some(2),
        "unshift" => Some(3),
        "slice" => Some(4),
        "join" => Some(5),
        "indexOf" => Some(6),
        "includes" => Some(7),
        "map" => Some(8),
        "filter" => Some(9),
        "forEach" => Some(10),
        "reduce" => Some(11),
        "reverse" => Some(12),
        "concat" => Some(13),
        "sort" => Some(14),
        "find" => Some(15),
        "findIndex" => Some(16),
        "some" => Some(17),
        "every" => Some(18),
        _ => None,
    }
}

/// Array.prototype methods (kind per `array_method_kind`).
/// `this` must be an Array; anything else is a no-op returning
/// Undefined (except toString, kind 21).
fn native_array_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let arr = match &this {
        Value::Array(a) => a.clone(),
        _ => return Ok(Value::Undefined),
    };
    let v = match kind {
        0 => {
            // push(...items) -> new length
            let mut borrowed = arr.lock();
            for a in &args {
                borrowed.push(a.clone());
            }
            Value::Number(borrowed.len() as f64)
        }
        1 => {
            let mut borrowed = arr.lock();
            borrowed.pop().unwrap_or(Value::Undefined)
        }
        2 => {
            let mut borrowed = arr.lock();
            if borrowed.is_empty() {
                Value::Undefined
            } else {
                borrowed.remove(0)
            }
        }
        3 => {
            let mut borrowed = arr.lock();
            for (i, a) in args.iter().enumerate() {
                borrowed.insert(i, a.clone());
            }
            Value::Number(borrowed.len() as f64)
        }
        4 => {
            // slice(start, end)
            let items = arr.lock().clone();
            let len = items.len() as i64;
            let (a, b) = js_slice_range(len, arg_num(&args, 0, 0.0), args.get(1).map(|v| v.to_number()), false);
            make_array(items[a..b].to_vec())
        }
        5 => {
            let sep = args.first().map(|v| v.to_string()).unwrap_or_else(|| String::from(","));
            let parts: Vec<String> = arr
                .lock()
                .iter()
                .map(|v| match v {
                    Value::Undefined | Value::Null => String::new(),
                    _ => v.to_string(),
                })
                .collect();
            Value::String(parts.join(&sep))
        }
        6 => {
            let target = args.first().cloned().unwrap_or(Value::Undefined);
            let from = arg_num(&args, 1, 0.0);
            let from = if from.is_nan() || from <= 0.0 { 0 } else { from as usize };
            let borrowed = arr.lock();
            let mut found = -1i64;
            for i in from..borrowed.len() {
                if strict_eq(&borrowed[i], &target) {
                    found = i as i64;
                    break;
                }
            }
            Value::Number(found as f64)
        }
        7 => {
            let target = args.first().cloned().unwrap_or(Value::Undefined);
            let from = arg_num(&args, 1, 0.0);
            let from = if from.is_nan() || from <= 0.0 { 0 } else { from as usize };
            let borrowed = arr.lock();
            Value::Boolean((from..borrowed.len()).any(|i| strict_eq(&borrowed[i], &target)))
        }
        8 | 9 | 10 | 15 | 16 | 17 | 18 => {
            // map / filter / forEach / find / findIndex / some / every
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let items = arr.lock().clone();
            let mut out: Vec<Value> = Vec::new();
            for (i, item) in items.iter().enumerate() {
                let r = ctx.call_value(&f, Value::Undefined, vec![
                    item.clone(),
                    Value::Number(i as f64),
                    this.clone(),
                ])?;
                match kind {
                    8 => out.push(r),
                    9 => {
                        if r.is_truthy() {
                            out.push(item.clone());
                        }
                    }
                    15 => {
                        if r.is_truthy() {
                            return Ok(item.clone());
                        }
                    }
                    16 => {
                        if r.is_truthy() {
                            return Ok(Value::Number(i as f64));
                        }
                    }
                    17 => {
                        if r.is_truthy() {
                            return Ok(Value::Boolean(true));
                        }
                    }
                    18 => {
                        if !r.is_truthy() {
                            return Ok(Value::Boolean(false));
                        }
                    }
                    _ => {}
                }
            }
            match kind {
                8 | 9 => make_array(out),
                15 => Value::Undefined,
                16 => Value::Number(-1.0),
                17 => Value::Boolean(false),
                18 => Value::Boolean(true),
                _ => Value::Undefined,
            }
        }
        11 => {
            // reduce(fn, init?)
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let items = arr.lock().clone();
            let mut idx = 0usize;
            let mut acc = if args.len() >= 2 {
                args[1].clone()
            } else {
                if items.is_empty() {
                    let err = make_object(vec![
                        (String::from("message"), Value::String(String::from("Reduce of empty array with no initial value"))),
                        (String::from("name"), Value::String(String::from("TypeError"))),
                    ]);
                    return Err(JsErr::Throw(err));
                }
                idx = 1;
                items[0].clone()
            };
            while idx < items.len() {
                acc = ctx.call_value(&f, Value::Undefined, vec![
                    acc,
                    items[idx].clone(),
                    Value::Number(idx as f64),
                    this.clone(),
                ])?;
                idx += 1;
            }
            acc
        }
        12 => {
            arr.lock().reverse();
            this.clone()
        }
        13 => {
            let mut out: Vec<Value> = arr.lock().clone();
            for a in &args {
                match a {
                    Value::Array(other) => out.extend(other.lock().iter().cloned()),
                    _ => out.push(a.clone()),
                }
            }
            make_array(out)
        }
        14 => {
            // sort([compareFn]): default is lexicographic by string.
            let cmp = args.first().cloned().unwrap_or(Value::Undefined);
            let mut items = arr.lock().clone();
            if let Value::Function(_) = cmp {
                // A comparator that throws: record the first error
                // and stop comparing (sort_by cannot return one).
                let mut err: Option<JsErr> = None;
                items.sort_by(|a, b| {
                    if err.is_some() {
                        return core::cmp::Ordering::Equal;
                    }
                    match ctx.call_value(&cmp, Value::Undefined, vec![a.clone(), b.clone()]) {
                        Ok(Value::Number(n)) => {
                            if n < 0.0 {
                                core::cmp::Ordering::Less
                            } else if n > 0.0 {
                                core::cmp::Ordering::Greater
                            } else {
                                core::cmp::Ordering::Equal
                            }
                        }
                        Ok(_) => core::cmp::Ordering::Equal,
                        Err(e) => {
                            err = Some(e);
                            core::cmp::Ordering::Equal
                        }
                    }
                });
                if let Some(e) = err {
                    return Err(e);
                }
            } else {
                items.sort_by(|a, b| a.to_string().cmp(&b.to_string()));
            }
            *arr.lock() = items;
            this.clone()
        }
        21 => Value::String(this.to_string()),
        _ => Value::Undefined,
    };
    Ok(v)
}

/// ---- DOM native methods ----

enum DomScope {
    Doc,
    Elem(String),
}

fn dom_scope_of(this: &Value) -> Option<DomScope> {
    match this {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::Document) => Some(DomScope::Doc),
            Some(DomRef::Element(p)) => Some(DomScope::Elem(p.clone())),
            _ => None,
        },
        _ => None,
    }
}

/// Split a path into (parent path, last index), e.g. `"0/2"` ->
/// `("0", 2)`, `"3"` -> `("", 3)`.
fn split_parent_index(path: &str) -> Option<(String, usize)> {
    match path.rfind('/') {
        Some(i) => {
            let idx: usize = path[i + 1..].parse().ok()?;
            Some((String::from(&path[..i]), idx))
        }
        None => {
            let idx: usize = path.parse().ok()?;
            Some((String::new(), idx))
        }
    }
}

/// Remove the element at `path` from its parent (document tree or
/// detached store) and return it owned. The root cannot be removed.
fn take_element_out(ctx: &mut JsContext, path: &str) -> Option<html::Element> {
    if path.is_empty() {
        return None;
    }
    if let Some(rest) = path.strip_prefix('d') {
        if !rest.contains('/') {
            let id: u32 = rest.parse().ok()?;
            return ctx.detached.remove(&id);
        }
    }
    let (pp, idx) = split_parent_index(path)?;
    ctx.with_element_mut(&pp, |parent| {
        if idx >= parent.children.len() {
            return None;
        }
        match parent.children.remove(idx) {
            html::Node::Element(e) => Some(e),
            _ => None,
        }
    })
    .flatten()
}

fn dom_append_child(ctx: &mut JsContext, parent_this: &Value, child_val: &Value) -> Result<Value, JsErr> {
    let parent_p = match dom_scope_of(parent_this) {
        Some(DomScope::Elem(p)) => p,
        _ => return Ok(Value::Undefined),
    };
    let child_p = match child_val {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::Element(p)) => p.clone(),
            _ => return Ok(Value::Undefined),
        },
        _ => return Ok(Value::Undefined),
    };
    if parent_p == child_p {
        return Ok(child_val.clone());
    }
    let child_elem = match take_element_out(ctx, &child_p) {
        Some(e) => e,
        None => return Ok(Value::Undefined),
    };
    let new_path = {
        let idx = match ctx.with_element_mut(&parent_p, |parent| {
            parent.children.push(html::Node::Element(child_elem));
            parent.children.len() - 1
        }) {
            Some(i) => i,
            None => return Ok(Value::Undefined),
        };
        child_path(&parent_p, idx)
    };
    if let Value::Object(o) = child_val {
        o.lock().dom = Some(DomRef::Element(new_path.clone()));
    }
    if let Some(w) = ctx.wrappers.remove(&child_p) {
        ctx.wrappers.insert(new_path, w);
    }
    ctx.needs_rerender = true;
    Ok(child_val.clone())
}

fn dom_remove_child(ctx: &mut JsContext, parent_this: &Value, child_val: &Value) -> Result<Value, JsErr> {
    let parent_p = match dom_scope_of(parent_this) {
        Some(DomScope::Elem(p)) => p,
        _ => return Ok(Value::Undefined),
    };
    let child_p = match child_val {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::Element(p)) => p.clone(),
            _ => return Ok(Value::Undefined),
        },
        _ => return Ok(Value::Undefined),
    };
    if parent_path(&child_p).as_deref() != Some(parent_p.as_str()) {
        return Ok(Value::Undefined);
    }
    let elem = match take_element_out(ctx, &child_p) {
        Some(e) => e,
        None => return Ok(Value::Undefined),
    };
    let id = ctx.next_detached;
    ctx.next_detached += 1;
    ctx.detached.insert(id, elem);
    let new_key = alloc::format!("d{}", id);
    if let Value::Object(o) = child_val {
        o.lock().dom = Some(DomRef::Element(new_key.clone()));
    }
    if let Some(w) = ctx.wrappers.remove(&child_p) {
        ctx.wrappers.insert(new_key, w);
    }
    ctx.needs_rerender = true;
    Ok(child_val.clone())
}

/// DOM methods (kind per `dom_element_get` / `dom_document_get`):
/// 0 getElementById, 1 querySelector, 2 querySelectorAll,
/// 3 getElementsByTagName, 4 getElementsByClassName,
/// 5 createElement, 6 appendChild, 7 removeChild,
/// 8 setAttribute, 9 getAttribute, 10 removeAttribute,
/// 11 hasAttribute, 12 addEventListener, 13 removeEventListener.
fn native_dom_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => {
            let id = arg_str(&args, 0);
            let dom = match &ctx.dom {
                Some(d) => d.clone(),
                None => return Ok(Value::Null),
            };
            let doc = dom.lock();
            match html::find_by_id(&doc, &id) {
                Some(p) => Ok(ctx.element_wrapper(&p)),
                None => Ok(Value::Null),
            }
        }
        1 | 2 => {
            let sel = arg_str(&args, 0);
            let paths: Vec<String> = match dom_scope_of(&this) {
                Some(DomScope::Doc) => {
                    let dom = match &ctx.dom {
                        Some(d) => d.clone(),
                        None => return Ok(if kind == 1 { Value::Null } else { make_array(vec![]) }),
                    };
                    let doc = dom.lock();
                    html::query_all(&doc, &sel)
                }
                Some(DomScope::Elem(p)) => ctx
                    .with_element(&p, |e| html::query_all_from(e, &p, &sel))
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            if kind == 1 {
                match paths.first() {
                    Some(p) => Ok(ctx.element_wrapper(p)),
                    None => Ok(Value::Null),
                }
            } else {
                let mut out = Vec::new();
                for p in paths {
                    out.push(ctx.element_wrapper(&p));
                }
                Ok(make_array(out))
            }
        }
        3 => {
            let tag = arg_str(&args, 0);
            let paths: Vec<String> = match dom_scope_of(&this) {
                Some(DomScope::Doc) => {
                    let dom = match &ctx.dom {
                        Some(d) => d.clone(),
                        None => return Ok(make_array(vec![])),
                    };
                    let doc = dom.lock();
                    html::get_by_tag(&doc, &tag)
                }
                Some(DomScope::Elem(p)) => ctx
                    .with_element(&p, |e| html::get_by_tag_from(e, &p, &tag))
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let mut out = Vec::new();
            for p in paths {
                out.push(ctx.element_wrapper(&p));
            }
            Ok(make_array(out))
        }
        4 => {
            let class = arg_str(&args, 0);
            let paths: Vec<String> = match dom_scope_of(&this) {
                Some(DomScope::Doc) => {
                    let dom = match &ctx.dom {
                        Some(d) => d.clone(),
                        None => return Ok(make_array(vec![])),
                    };
                    let doc = dom.lock();
                    html::get_by_class(&doc, &class)
                }
                Some(DomScope::Elem(p)) => ctx
                    .with_element(&p, |e| html::get_by_class_from(e, &p, &class))
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let mut out = Vec::new();
            for p in paths {
                out.push(ctx.element_wrapper(&p));
            }
            Ok(make_array(out))
        }
        5 => {
            let tag = arg_str(&args, 0).to_ascii_lowercase();
            let elem = html::Element::new(&tag);
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
        6 => {
            let child = args.first().cloned().unwrap_or(Value::Undefined);
            dom_append_child(ctx, &this, &child)
        }
        7 => {
            let child = args.first().cloned().unwrap_or(Value::Undefined);
            dom_remove_child(ctx, &this, &child)
        }
        8 => {
            let name = arg_str(&args, 0);
            let value = arg_str(&args, 1);
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                ctx.with_element_mut(&p, |e| html::set_attr(e, &name, &value));
                ctx.needs_rerender = true;
            }
            Ok(Value::Undefined)
        }
        9 => {
            let name = arg_str(&args, 0);
            let v = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => ctx
                    .with_element(&p, |e| e.get_attr(&name).map(String::from))
                    .flatten(),
                _ => None,
            };
            Ok(match v {
                Some(s) => Value::String(s),
                None => Value::Null,
            })
        }
        10 => {
            let name = arg_str(&args, 0);
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                ctx.with_element_mut(&p, |e| {
                    e.attributes.retain(|(k, _)| k != &name);
                });
                ctx.needs_rerender = true;
            }
            Ok(Value::Undefined)
        }
        11 => {
            let name = arg_str(&args, 0);
            let has = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => ctx
                    .with_element(&p, |e| e.get_attr(&name).is_some())
                    .unwrap_or(false),
                _ => false,
            };
            Ok(Value::Boolean(has))
        }
        12 => native_add_event_listener(ctx, kind, this, args),
        13 => native_remove_event_listener(ctx, kind, this, args),
        _ => Ok(Value::Undefined),
    }
}

fn native_add_event_listener(_ctx: &mut JsContext, _kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let type_ = arg_str(&args, 0);
    let f = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !matches!(f, Value::Function(_)) {
        return Ok(Value::Undefined);
    }
    if let Value::Object(o) = &this {
        let key = alloc::format!("__listeners_{}", type_);
        // Hold one guard: locking `o` again inside the match arm
        // deadlocked (spin::Mutex is non-reentrant) — the first
        // addEventListener on any target hung the engine in TK-22.
        let mut obj = o.lock();
        match obj.get(&key) {
            Value::Array(arr) => {
                arr.lock().push(f);
            }
            _ => {
                obj.set(&key, make_array(vec![f]));
            }
        }
    }
    Ok(Value::Undefined)
}

fn native_remove_event_listener(_ctx: &mut JsContext, _kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let type_ = arg_str(&args, 0);
    let f = args.get(1).cloned().unwrap_or(Value::Undefined);
    if let Value::Object(o) = &this {
        let key = alloc::format!("__listeners_{}", type_);
        if let Value::Array(arr) = o.lock().get(&key) {
            arr.lock().retain(|v| !strict_eq(v, &f));
        }
    }
    Ok(Value::Undefined)
}

/// window.alert (kind 0): logs to serial (no dialog UI yet).
fn native_window_method(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => {
            ctx.log(&alloc::format!("alert: {}", arg_str(&args, 0)));
            Ok(Value::Undefined)
        }
        _ => Ok(Value::Undefined),
    }
}

/// Execute JavaScript code (serial path / one-shot use: a fresh
/// context with no DOM, as before).
pub fn execute(code: &[u8]) -> Result<(), BrowserError> {
    let mut ctx = JsContext::new();
    ctx.run(code)
}

/// Initialize JavaScript engine
pub fn init() {
    println!("[js] JavaScript engine initialized");
}
