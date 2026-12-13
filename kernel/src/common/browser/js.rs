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
//! NOT implemented (deliberately out of scope): WebAssembly
//! execution (the WASM engine is still a parser with execution
//! stubbed — see `wasm.rs`).
//! `==` / `!=` compare stringified values (a simplification of loose
//! equality); `var` declares in the current block scope rather than
//! hoisting to the function; DOM node identity is by tree path, so a
//! wrapper obtained before a sibling is inserted/removed can go stale.
//! (Regex literals, fetch / XMLHttpRequest, `document.write`,
//! classes, Map / Set / Symbol, timers, generators, modules and
//! Proxy / Reflect were added in Stages 61–63 — see below.)
//!
//! Stage 63 (V8 compatability): modules ARE implemented (static
//! import / export incl. default, namespace, side-effect and
//! re-export, circular imports via the half-evaluated record,
//! dynamic `import()` returning a Promise; bindings are snapshots
//! taken at import time, not live bindings; a module loads over
//! blocking HTTP from its resolved URL — see `load_module` /
//! `run_module`). Proxy / Reflect ARE implemented (get / set /
//! has / deleteProperty / apply / construct / ownKeys /
//! getOwnPropertyDescriptor / getPrototypeOf / defineProperty /
//! setPrototypeOf traps, `Proxy.revocable`, and Reflect.get / set /
//! has / deleteProperty / apply / construct / ownKeys /
//! getOwnPropertyDescriptor / defineProperty / getPrototypeOf /
//! setPrototypeOf / isExtensible / preventExtensions; trap
//! invariants are not checked, extensibility is not tracked, and
//! a set / deleteProperty trap returning false is a TypeError).
//! Long left-deep Binary chains (`a + b + c + ...`) are evaluated
//! iteratively, not recursively — a 21-operand `console.log`
//! concat overflowed the then-128 KB kernel stack (the overflow writes
//! into the mapped kernel image below the stack, so it surfaced
//! as heap corruption, not a clean fault). The stack is 512 KB
//! since Stage 63 (private fields), but the flattening stays —
//! eval frames are large in unoptimized builds, and deep
//! expression chains are common in real pages.
//!
//! Stage 61 (V8 compatability): Promise + microtasks and async/await
//! ARE implemented (see below). `await` suspends only when it is the
//! whole right-hand side of a top-level statement of an async
//! function body (`const x = await p;`, `await p;`,
//! `return await p;`, `x = await p;`); `await` nested inside a
//! larger expression, a loop body, or a nested block throws a
//! TypeError naming that limit, and the async function's promise
//! rejects with it. Pending promises are adopted by `await` and by
//! `Promise.resolve` / `.then` chaining.
//!
//! Stage 63 (V8 compatability): generators ARE implemented
//! (`function*`, `yield` / `yield*`, `.next()` / `.return()` /
//! `.throw()`, `for-of` over generators). The driver replays the
//! body from the top on every step, resolving already-passed
//! yields from per-ordinal slots — correct for deterministic
//! bodies; a body that reads outside state (globals, `Date.now`,
//! `Math.random`) between yields can observe the replay, and a
//! body with side effects before a `yield` in the same statement
//! re-executes them on resume. Async generators are a parse
//! error. See `GenSlot` / `GeneratorData` / `gen_step`.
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
use crate::browser::regex::Regex as JsRegex;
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
    /// Stage 61: a symbol — (description, unique id). Id 0 is the
    /// well-known `Symbol.iterator`; user symbols start at 1.
    Symbol(String, u64),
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
    /// Promise state, if this object is a Promise (Stage 61).
    pub promise: Option<Arc<Mutex<PromiseInner>>>,
    /// Prototype object, for class instances and `instanceof`
    /// (Stage 61 classes; None until then).
    #[allow(dead_code)]
    pub proto: Option<Arc<Mutex<JsObject>>>,
    /// Map entries, if this object is a Map (Stage 61).
    pub map: Option<Arc<Mutex<MapData>>>,
    /// Set items, if this object is a Set (Stage 61).
    pub set: Option<Arc<Mutex<SetData>>>,
    /// Iterator state, if this object is an iterator (Stage 61:
    /// Map/Set keys()/values()/entries()).
    pub iter: Option<Arc<Mutex<IteratorData>>>,
    /// Stage 63 (generators): generator state, if this object is
    /// a generator (returned by calling a `function*`).
    pub generator: Option<Arc<Mutex<GeneratorData>>>,
    /// Compiled regex, if this object is a RegExp (Stage 61).
    pub regex: Option<Arc<Mutex<RegExpData>>>,
    /// fetch() Response body text, if this object is a Response
    /// (Stage 61). Bodies are text (lossy UTF-8); binary fetch
    /// is not supported.
    pub resp_body: Option<String>,
    /// XMLHttpRequest state, if this object is an XHR (Stage 61).
    pub xhr: Option<Arc<Mutex<XhrData>>>,
    /// Accessors (Stage 61 classes): `get x()` / `set x(v)` —
    /// invoked by get_member / set_member.
    pub getters: BTreeMap<String, Value>,
    pub setters: BTreeMap<String, Value>,
    /// Stage 63 (private fields): instance private-field values,
    /// keyed `"#name"` — installed as Undefined by the class
    /// constructor (see Function.private_fields) and never
    /// visible to Object.keys / for-in / own_keys.
    pub private_fields: BTreeMap<String, Value>,
    /// Stage 63 (private fields): private methods, keyed
    /// `"#name"` — installed on the prototype object at class
    /// definition time (static private methods live in the
    /// constructor's props instead).
    pub private_methods: BTreeMap<String, Value>,
    /// Stage 63 (Proxy): target + handler, if this object is a
    /// proxy (created by `new Proxy(target, handler)`). All
    /// property access goes through the traps while this is set.
    pub proxy: Option<ProxyData>,
}

impl JsObject {
    pub fn new() -> Self {
        Self { properties: BTreeMap::new(), dom: None, ctor: None, promise: None, proto: None, map: None, set: None, iter: None, generator: None, regex: None, resp_body: None, xhr: None, getters: BTreeMap::new(), setters: BTreeMap::new(), private_fields: BTreeMap::new(), private_methods: BTreeMap::new(), proxy: None }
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
    pub params: Vec<Pattern>,
    pub body: Vec<Statement>,
    pub captured: Option<Arc<Scope>>,
    pub native: Option<NativeFn>,
    pub kind: u32,
    /// Stage 61: `async function` / `async () =>` — calling one
    /// returns a Promise; `await` inside suspends at top-level
    /// statements (see the module docs).
    pub is_async: bool,
    /// Stage 61 (classes): the `prototype` object — instances get
    /// it as their proto, methods live on it, and `instanceof`
    /// walks it. Every user function gets one at creation.
    pub prototype: Arc<Mutex<JsObject>>,
    /// Stage 61 (classes): properties assigned to the function
    /// itself (`Ctor.staticMethod`, `Ctor.staticField`).
    pub props: Mutex<BTreeMap<String, Value>>,
    /// Stage 61 (classes): the base-class constructor for
    /// `super(...)` calls, if this function is a derived class's
    /// constructor.
    pub parent_ctor: Option<Value>,
    /// Stage 63 (generators): `function*` — calling one returns a
    /// generator object instead of running the body.
    pub is_generator: bool,
    /// Stage 63 (Proxy): target + handler, if this function is a
    /// proxy of a function (`new Proxy(fn, handler)`). Calls go
    /// through the apply trap, constructions through construct.
    pub proxy: Option<ProxyData>,
    /// Stage 63 (private fields): names (`"#x"`) of the instance
    /// private fields this class constructor installs on every
    /// new instance (as Undefined) before the constructor body
    /// runs — so the field-initializer assignments find them.
    /// Set by eval_class; empty for ordinary functions.
    pub private_fields: Vec<String>,
}

impl Function {
    pub fn user(name: String, params: Vec<Pattern>, body: Vec<Statement>, captured: Arc<Scope>) -> Self {
        Self { name, params, body, captured: Some(captured), native: None, kind: 0, is_async: false, prototype: Arc::new(Mutex::new(JsObject::new())), props: Mutex::new(BTreeMap::new()), parent_ctor: None, is_generator: false, proxy: None, private_fields: Vec::new() }
    }

    pub fn user_async(name: String, params: Vec<Pattern>, body: Vec<Statement>, captured: Arc<Scope>) -> Self {
        Self { name, params, body, captured: Some(captured), native: None, kind: 0, is_async: true, prototype: Arc::new(Mutex::new(JsObject::new())), props: Mutex::new(BTreeMap::new()), parent_ctor: None, is_generator: false, proxy: None, private_fields: Vec::new() }
    }

    /// Stage 63 (generators): `function* name(params) { body }`.
    pub fn user_gen(name: String, params: Vec<Pattern>, body: Vec<Statement>, captured: Arc<Scope>) -> Self {
        Self { name, params, body, captured: Some(captured), native: None, kind: 0, is_async: false, prototype: Arc::new(Mutex::new(JsObject::new())), props: Mutex::new(BTreeMap::new()), parent_ctor: None, is_generator: true, proxy: None, private_fields: Vec::new() }
    }

    pub fn native(name: &str, kind: u32, f: NativeFn) -> Self {
        Self {
            name: String::from(name),
            params: Vec::new(),
            body: Vec::new(),
            captured: None,
            native: Some(f),
            kind,
            is_async: false,
            prototype: Arc::new(Mutex::new(JsObject::new())),
            props: Mutex::new(BTreeMap::new()),
            parent_ctor: None,
            is_generator: false,
            proxy: None,
            private_fields: Vec::new(),
        }
    }

    /// Stage 63 (Proxy): this same function, but calls go through
    /// the proxy's apply trap and constructions through its
    /// construct trap. Used by `new Proxy(fn, handler)`.
    pub fn as_proxy(&self, data: ProxyData) -> Self {
        Self {
            name: self.name.clone(),
            params: self.params.clone(),
            body: self.body.clone(),
            captured: self.captured.clone(),
            native: self.native,
            kind: self.kind,
            is_async: self.is_async,
            prototype: self.prototype.clone(),
            props: Mutex::new(self.props.lock().clone()),
            parent_ctor: self.parent_ctor.clone(),
            is_generator: self.is_generator,
            proxy: Some(data),
            private_fields: self.private_fields.clone(),
        }
    }
}

/// Stage 61 (regex): a compiled regular expression plus its
/// mutable `lastIndex` (char index into the searched string;
/// real JS counts UTF-16 code units — identical for BMP text).
#[derive(Debug)]
pub struct RegExpData {
    pub compiled: JsRegex,
    pub last_index: usize,
}

/// Stage 61 (fetch/XHR): mutable state of an XMLHttpRequest
/// object. `ready_state`: 0 UNSENT, 1 OPENED, 2 HEADERS_RECEIVED,
/// 3 LOADING, 4 DONE. `async_flag` is false for sync XHR (its
/// handlers fire synchronously inside send()).
#[derive(Debug)]
pub struct XhrData {
    pub method: String,
    pub url: String,
    pub async_flag: bool,
    pub ready_state: u32,
    pub status: u16,
    pub status_text: String,
    pub response_text: String,
    pub req_headers: BTreeMap<String, String>,
    pub resp_headers: BTreeMap<String, String>,
}

impl XhrData {
    pub fn new() -> Self {
        Self {
            method: String::new(),
            url: String::new(),
            async_flag: true,
            ready_state: 0,
            status: 0,
            status_text: String::new(),
            response_text: String::new(),
            req_headers: BTreeMap::new(),
            resp_headers: BTreeMap::new(),
        }
    }
}

/// Stage 61 (classes): one class body, shared by declarations and
/// class expressions.
#[derive(Debug, Clone)]
pub struct ClassDef {
    /// Explicit constructor (params, body, is_async — always false;
    /// an async constructor is a parse error in real JS too).
    pub ctor: Option<(Vec<Pattern>, Vec<Statement>)>,
    pub methods: Vec<ClassMethod>,
    /// (name, initializer, is_static, is_private). Private names
    /// carry the `#` prefix (Stage 63 private fields).
    pub fields: Vec<(String, Option<Expr>, bool, bool)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Static,
    Getter,
    Setter,
}

#[derive(Debug, Clone)]
pub struct ClassMethod {
    pub name: String,
    pub kind: MethodKind,
    pub params: Vec<Pattern>,
    pub body: Vec<Statement>,
    pub is_async: bool,
    /// Stage 63 (generators): `*name() {}` — a generator method.
    pub is_generator: bool,
    /// Stage 63 (private fields): `#name()` — stored in the
    /// prototype's private_methods (or the constructor's props
    /// when static), not in properties.
    pub is_private: bool,
}

/// Stage 61 — Promise state machine. A Promise is a plain JS object
/// (`JsObject::promise`) whose `then` / `catch` / `finally` are
/// native functions stored as properties; the state lives here so
/// settling it from any native function only needs the shared Arc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromiseState {
    Pending,
    Fulfilled,
    Rejected,
}

/// One `.then` registration: handlers plus the promise they settle.
#[derive(Debug, Clone)]
pub struct PromiseHandler {
    pub on_fulfilled: Option<Value>,
    pub on_rejected: Option<Value>,
    pub next: Arc<Mutex<PromiseInner>>,
}

/// Stage 63 (await): one settled await, recorded by await-node
/// id in the running async function's slot map.
#[derive(Debug, Clone)]
pub enum AwaitSlot {
    Fulfilled(Value),
    Rejected(Value),
}

#[derive(Debug, Clone)]
pub struct AsyncResume {
    pub func: Arc<Function>,
    pub scope: Arc<Scope>,
    /// Statements from the suspending one onward — the
    /// suspending statement is re-run on resume, resolving its
    /// already-settled awaits from `slots`.
    pub remaining: Vec<Statement>,
    pub async_promise: Arc<Mutex<PromiseInner>>,
    /// Slots accumulated so far, and the await that suspended
    /// (recorded in the slots when the promise settles).
    pub slots: BTreeMap<u32, AwaitSlot>,
    pub await_id: u32,
}

#[derive(Debug)]
pub struct PromiseInner {
    pub state: PromiseState,
    pub value: Value,
    pub handlers: Vec<PromiseHandler>,
    /// Async functions suspended on this promise.
    pub resumes: Vec<AsyncResume>,
    /// `.finally` callbacks: (callback, promise they settle).
    pub finallys: Vec<(Value, Arc<Mutex<PromiseInner>>)>,
}

impl PromiseInner {
    pub fn new() -> Self {
        Self { state: PromiseState::Pending, value: Value::Undefined, handlers: Vec::new(), resumes: Vec::new(), finallys: Vec::new() }
    }
}

/// Stage 61 — one pending timer (`setTimeout` / `setInterval`).
/// `due_ms` is in PIT ticks (1 ms each); `interval_ms` is Some for
/// repeating timers. Fired by `pump_timers`, which the desktop and
/// serial event loops call (there is no background thread).
#[derive(Debug, Clone)]
pub struct JsTimer {
    pub id: u32,
    pub due_ms: u64,
    pub interval_ms: Option<u64>,
    pub func: Value,
    pub args: Vec<Value>,
}

/// Stage 61 — Map entries in insertion order (a Vec, not a hash
/// map: keys can be any JS value, and lookup is linear — fine at
/// the sizes real pages use here).
#[derive(Debug)]
pub struct MapData {
    pub entries: Vec<(Value, Value)>,
}

/// Stage 61 — Set items in insertion order.
#[derive(Debug)]
pub struct SetData {
    pub items: Vec<Value>,
}

/// Stage 61 — iterator state: items left to yield, in order.
#[derive(Debug)]
pub struct IteratorData {
    pub items: Vec<Value>,
    pub pos: usize,
}

/// Stage 63 (generators) — what a suspended generator remembers
/// for one `yield` point, by yield ordinal (the Nth `yield`
/// evaluated during a run, counting from 0).
///
/// A generator body is re-run from the top on every `next()` /
/// `return()` / `throw()` call; yields already passed are resolved
/// from these slots instead of suspending again, so the body
/// replays deterministically up to the next unconsumed yield.
/// This is correct for deterministic bodies (the common case:
/// loops and local state replay identically); a body that reads
/// outside state (globals, `Date.now`, `Math.random`) between
/// yields can observe the replay — see the module docs.
#[derive(Debug, Clone)]
pub enum GenSlot {
    /// Value sent by `next(v)` — the value of that `yield`
    /// expression when the body replays past it.
    Sent(Value),
    /// Exception thrown by `throw(e)` at that `yield`.
    Thrown(Value),
    /// `return(v)` unwinding past that `yield`.
    Return(Value),
}

/// Stage 63 (generators) — a generator object: the function, the
/// `this` / arguments it was called with (re-bound on every
/// replay), one slot per consumed yield, and whether it finished
/// (`started` distinguishes a first `next()` — whose argument is
/// ignored — from later ones).
#[derive(Debug)]
pub struct GeneratorData {
    pub func: Arc<Function>,
    pub this_val: Value,
    pub args: Vec<Value>,
    pub slots: Vec<GenSlot>,
    pub done: bool,
    pub started: bool,
}

/// Stage 63 (Proxy) — the target and handler of a proxy object,
/// plus a shared revocation flag (`Proxy.revocable`): once set,
/// every trap access on this proxy throws. The flag is an Arc so
/// the revoke function (which only holds the proxy value) flips
/// the same flag every clone of the proxy sees.
#[derive(Debug, Clone)]
pub struct ProxyData {
    pub target: Value,
    pub handler: Value,
    pub revoked: Arc<Mutex<bool>>,
}

impl ProxyData {
    pub fn new(target: Value, handler: Value) -> Self {
        Self { target, handler, revoked: Arc::new(Mutex::new(false)) }
    }
}

/// Stage 63 (generators) — the run in progress on this context:
/// the slots of the generator being replayed and how many yields
/// this replay has evaluated so far.
pub struct GenRun {
    pub slots: Vec<GenSlot>,
    pub count: usize,
}

/// Stage 63 (modules) — one loaded module: its resolved URL, the
/// exports recorded while it evaluated, the namespace object
/// (`import * as ns` binds this), and whether it finished
/// evaluating. A module still Evaluating hands out its partial
/// namespace to a circular import (its not-yet-declared exports
/// read as undefined) — the standard cycle behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleState {
    Evaluating,
    Evaluated,
}

#[derive(Debug)]
pub struct ModuleRecord {
    pub url: String,
    pub exports: BTreeMap<String, Value>,
    pub namespace: Arc<Mutex<JsObject>>,
    pub state: ModuleState,
}

/// SameValueZero key equality (Map/Set): strict equality, except
/// NaN equals NaN.
pub fn same_value_zero(a: &Value, b: &Value) -> bool {
    if let (Value::Number(x), Value::Number(y)) = (a, b) {
        if x.is_nan() && y.is_nan() {
            return true;
        }
    }
    strict_eq(a, b)
}

/// Stage 61 — a queued microtask: promise reactions and
/// `queueMicrotask` callbacks, run in order after the current script
/// block / event handler / timer callback finishes.
#[derive(Debug, Clone)]
pub enum Microtask {
    /// Run a `.then` handler (or propagate the settlement when the
    /// handler is absent) and settle `next` with the outcome.
    Then { handler: Option<Value>, is_reject: bool, value: Value, next: Arc<Mutex<PromiseInner>> },
    /// Run a `.finally` callback, then settle `next` with the
    /// original outcome (a throw inside the callback rejects).
    Finally { callback: Value, is_reject: bool, value: Value, next: Arc<Mutex<PromiseInner>> },
    /// Resume a suspended async function with `value` (or reject
    /// its promise when `is_reject`).
    Resume { resume: AsyncResume, value: Value, is_reject: bool },
    /// Plain callback (`queueMicrotask`).
    Call { func: Value, args: Vec<Value> },
    /// Stage 61 (XHR): set `ready_state` on the XHR object, then
    /// call its `onreadystatechange` handler (if any).
    XhrReadyState { obj: Value, state: u32 },
    /// Stage 61 (XHR): call the XHR object's `on<event>` handler
    /// (`load`, `error`, `abort`) — `this` is the XHR object.
    XhrEvent { obj: Value, event: String },
}

/// Shared state for one `Promise.all` / `allSettled` call.
#[derive(Debug)]
pub struct AllState {
    pub results: Vec<Value>,
    pub remaining: usize,
    pub next: Arc<Mutex<PromiseInner>>,
    /// allSettled: collect `{status, value/reason}` objects.
    pub settled: bool,
}

/// Shared state for one `Promise.any` call.
#[derive(Debug)]
pub struct AnyState {
    pub remaining: usize,
    pub next: Arc<Mutex<PromiseInner>>,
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
/// (parse error, recursion limit); `Await` is Stage 63 suspension:
/// an `await` on a still-pending promise inside an async function.
/// It carries the await node's id (for the slot map) and the
/// promise. It unwinds to the async function's body loop only —
/// anywhere else it is converted to a thrown TypeError.
/// Stage 63 (V8 compatability, generators): `Yield` is suspension
/// of a generator at a `yield` (carries the yielded value); it
/// unwinds to the generator driver only — `try/finally` does NOT
/// run for it (a yield is not leaving the `try`). `GenReturn` is a
/// `generator.return(v)` unwinding: `try/finally` DOES run for it,
/// like a throw, and it carries the return value.
#[derive(Debug)]
pub enum JsErr {
    Browser(BrowserError),
    Throw(Value),
    Await(u32, Value),
    Yield(Value),
    GenReturn(Value),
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
    /// Stage 63 (generators): `generator.return(v)` unwinding
    /// through a `try/finally` — the `finally` has run (or will
    /// run in the enclosing `try`); carries the return value.
    GenReturn(Value),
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
                if let Some(re) = &o.regex {
                    let re = re.lock();
                    return alloc::format!("/{}/{}", re.compiled.pattern, re.compiled.flags_string());
                }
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
            Value::Symbol(desc, _) => alloc::format!("Symbol({})", desc),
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
            Value::Object(_) | Value::Array(_) | Value::Function(_) | Value::Symbol(_, _) => f64::NAN,
        }
    }

    /// Check if truthy
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Boolean(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::String(s) => !s.is_empty(),
            Value::Object(_) | Value::Array(_) | Value::Function(_) | Value::Symbol(_, _) => true,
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
            Value::Symbol(_, _) => "symbol",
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
        (Value::Symbol(_, x), Value::Symbol(_, y)) => x == y,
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
    /// Stage 61: microtask queue (promise reactions, async
    /// resumptions, queueMicrotask callbacks), drained after each
    /// script block / event handler / timer callback.
    microtasks: alloc::collections::VecDeque<Microtask>,
    /// Registry for promise resolve/reject native functions: the
    /// native `kind` is the id, so a resolve/reject function value
    /// can find its promise without a closure.
    next_promise_id: u32,
    promise_ids: BTreeMap<u32, (Arc<Mutex<PromiseInner>>, bool)>,
    /// Registries for Promise.all / allSettled / any shared state
    /// (native handler `kind` = id << 16 | index).
    next_all_id: u32,
    all_states: BTreeMap<u32, Arc<Mutex<AllState>>>,
    next_any_id: u32,
    any_states: BTreeMap<u32, Arc<Mutex<AnyState>>>,
    /// Stage 61: true while an async function body is executing, so
    /// `await` is legal there (and only there).
    in_async_fn: bool,
    /// Stage 63 (await): settled awaits of the currently running
    /// async function, by await-node id. Re-running a statement
    /// resolves its already-settled awaits from here instead of
    /// suspending again. Saved on `await_slots_stack` around a
    /// nested async call (a nested function has its own ids).
    await_slots: BTreeMap<u32, AwaitSlot>,
    await_slots_stack: Vec<BTreeMap<u32, AwaitSlot>>,
    /// Stage 63 (await): loop nesting depth while evaluating —
    /// an await that would suspend inside a loop is rejected
    /// (re-running the loop statement would restart it).
    loop_depth: usize,
    /// Stage 63 (generators): the generator replay in progress, if
    /// the current evaluation is inside a generator body being
    /// re-run by the generator driver. `None` anywhere else — a
    /// `yield` outside a generator body is a TypeError.
    gen_run: Option<GenRun>,
    /// Stage 63 (modules): loaded modules by resolved URL.
    modules: BTreeMap<String, Arc<Mutex<ModuleRecord>>>,
    /// Stage 63 (modules): the module currently being evaluated,
    /// if any — `export` statements record into it, and `import`
    /// specifiers resolve against its URL.
    current_module: Option<Arc<Mutex<ModuleRecord>>>,
    /// Stage 61: pending timers (setTimeout / setInterval).
    timers: Vec<JsTimer>,
    next_timer_id: u32,
    /// Stage 61: unique ids for Symbol() (0 is Symbol.iterator).
    next_symbol_id: u64,
    /// Stage 61 (classes): the base-class constructor for the
    /// constructor currently running, for `super(...)` / `super.m()`.
    super_stack: Vec<Value>,
    /// Stage 61: Symbol.for registry (description -> symbol).
    symbol_registry: BTreeMap<String, Value>,
    /// Stage 61 (fetch/XHR): the page URL — the base for
    /// relative fetch() / XHR URLs. Empty for non-page contexts
    /// (serial `navigate` to a .js file), where only absolute
    /// URLs work.
    pub base_url: String,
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
            microtasks: alloc::collections::VecDeque::new(),
            next_promise_id: 1,
            promise_ids: BTreeMap::new(),
            next_all_id: 1,
            all_states: BTreeMap::new(),
            next_any_id: 1,
            any_states: BTreeMap::new(),
            in_async_fn: false,
            await_slots: BTreeMap::new(),
            await_slots_stack: Vec::new(),
            loop_depth: 0,
            timers: Vec::new(),
            next_timer_id: 1,
            next_symbol_id: 1,
            symbol_registry: BTreeMap::new(),
            super_stack: Vec::new(),
            base_url: String::new(),
            gen_run: None,
            modules: BTreeMap::new(),
            current_module: None,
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
        // Stage 70: read-only location snapshot of the page URL.
        let loc = url_object(&ctx.base_url.clone());
        ctx.define_global("location", loc);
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
            (String::from("name"), Value::String(String::from("Object"))),
            (String::from("keys"), native_fn("keys", 0, native_object)),
            (String::from("values"), native_fn("values", 1, native_object)),
            (String::from("entries"), native_fn("entries", 2, native_object)),
            (String::from("assign"), native_fn("assign", 3, native_object)),
        ]);
        self.define_global("Object", object);

        // Array (constructor-ish: only isArray is a static here).
        let array = make_object(vec![
            (String::from("name"), Value::String(String::from("Array"))),
            (String::from("isArray"), native_fn("isArray", 0, native_array_static)),
        ]);
        self.define_global("Array", array);

        // Stage 61: Promise — statics resolve / reject / all /
        // race / allSettled / any; `new Promise(executor)` is in
        // eval_new. Instances get then/catch/finally at creation.
        let promise_ctor = make_object(vec![
            (String::from("name"), Value::String(String::from("Promise"))),
            (String::from("resolve"), native_fn("resolve", 0, native_promise_static)),
            (String::from("reject"), native_fn("reject", 1, native_promise_static)),
            (String::from("all"), native_fn("all", 2, native_promise_static)),
            (String::from("race"), native_fn("race", 3, native_promise_static)),
            (String::from("allSettled"), native_fn("allSettled", 4, native_promise_static)),
            (String::from("any"), native_fn("any", 5, native_promise_static)),
        ]);
        self.define_global("Promise", promise_ctor);

        // Stage 61: Map / Set globals — the constructors' only job
        // here is to be named for `instanceof` and to be visible;
        // `new Map` / `new Set` are handled in eval_new.
        self.define_global("Map", make_object(vec![
            (String::from("name"), Value::String(String::from("Map"))),
        ]));
        self.define_global("Set", make_object(vec![
            (String::from("name"), Value::String(String::from("Set"))),
        ]));

        // Stage 61: queueMicrotask(fn).
        self.define_global("queueMicrotask", native_fn("queueMicrotask", 7, native_global_fn));
        // Stage 63: Symbol() — a native function; Symbol.iterator /
        // Symbol.for / Symbol.keyFor are answered in get_member for
        // Function values named "Symbol" (functions have no property
        // bag to store them in).
        self.define_global("Symbol", native_fn("Symbol", 0, native_symbol));
        // Stage 63 (Proxy / Reflect): `new Proxy(target, handler)`
        // is built in eval_new; calling Proxy as a function throws
        // (as in V8). Proxy.revocable lives in the constructor's
        // props (functions read statics from there).
        let proxy_ctor = native_fn("Proxy", 0, native_proxy_ctor);
        if let Value::Function(f) = &proxy_ctor {
            f.props.lock().insert(String::from("revocable"), native_fn("revocable", 1, native_proxy_ctor));
        }
        self.define_global("Proxy", proxy_ctor);
        // Reflect: get / set / has / deleteProperty / apply /
        // construct / ownKeys / getOwnPropertyDescriptor /
        // defineProperty / getPrototypeOf / setPrototypeOf /
        // isExtensible / preventExtensions (kinds 0..12).
        let reflect = make_object(vec![
            (String::from("get"), native_fn("get", 0, native_reflect)),
            (String::from("set"), native_fn("set", 1, native_reflect)),
            (String::from("has"), native_fn("has", 2, native_reflect)),
            (String::from("deleteProperty"), native_fn("deleteProperty", 3, native_reflect)),
            (String::from("apply"), native_fn("apply", 4, native_reflect)),
            (String::from("construct"), native_fn("construct", 5, native_reflect)),
            (String::from("ownKeys"), native_fn("ownKeys", 6, native_reflect)),
            (String::from("getOwnPropertyDescriptor"), native_fn("getOwnPropertyDescriptor", 7, native_reflect)),
            (String::from("defineProperty"), native_fn("defineProperty", 8, native_reflect)),
            (String::from("getPrototypeOf"), native_fn("getPrototypeOf", 9, native_reflect)),
            (String::from("setPrototypeOf"), native_fn("setPrototypeOf", 10, native_reflect)),
            (String::from("isExtensible"), native_fn("isExtensible", 11, native_reflect)),
            (String::from("preventExtensions"), native_fn("preventExtensions", 12, native_reflect)),
        ]);
        self.define_global("Reflect", reflect);
        // Stage 61: RegExp(pattern, flags) — also a constructor
        // (handled in eval_new); calling it as a function returns
        // a RegExp too.
        self.define_global("RegExp", native_fn("RegExp", 0, native_regexp_ctor));
        // Stage 61: timers — setTimeout / setInterval return an id;
        // clearTimeout / clearInterval take it. String code is not
        // supported (see native_global_fn).
        self.define_global("setTimeout", native_fn("setTimeout", 8, native_global_fn));
        // Stage 61 (fetch/XHR): fetch(url, options?) returns a
        // Promise<Response>; XMLHttpRequest is constructed with
        // `new` (handled in eval_new).
        self.define_global("fetch", native_fn("fetch", 12, native_global_fn));
        self.define_global("XMLHttpRequest", make_object(vec![
            (String::from("name"), Value::String(String::from("XMLHttpRequest"))),
        ]));
        self.define_global("setInterval", native_fn("setInterval", 9, native_global_fn));
        self.define_global("clearTimeout", native_fn("clearTimeout", 10, native_global_fn));
        self.define_global("clearInterval", native_fn("clearInterval", 11, native_global_fn));

        // Global conversion / parsing functions.
        self.define_global("parseInt", native_fn("parseInt", 0, native_global_fn));
        self.define_global("parseFloat", native_fn("parseFloat", 1, native_global_fn));
        self.define_global("isNaN", native_fn("isNaN", 2, native_global_fn));
        self.define_global("isFinite", native_fn("isFinite", 3, native_global_fn));
        self.define_global("String", native_fn("String", 4, native_global_fn));
        self.define_global("Number", native_fn("Number", 5, native_global_fn));
        self.define_global("Boolean", native_fn("Boolean", 6, native_global_fn));
        // Stage 70 web platform quick wins.
        self.define_global("localStorage", storage_object(false));
        self.define_global("sessionStorage", storage_object(true));
        self.define_global("history", history_object());
        self.define_global("atob", native_fn("atob", 0, native_webapi));
        self.define_global("btoa", native_fn("btoa", 1, native_webapi));
        self.define_global("encodeURIComponent", native_fn("encodeURIComponent", 2, native_webapi));
        self.define_global("decodeURIComponent", native_fn("decodeURIComponent", 3, native_webapi));
        self.define_global("encodeURI", native_fn("encodeURI", 4, native_webapi));
        self.define_global("decodeURI", native_fn("decodeURI", 5, native_webapi));
        self.define_global("matchMedia", native_fn("matchMedia", 6, native_webapi));
        for name in ["URL", "URLSearchParams", "TextEncoder", "TextDecoder"] {
            self.define_global(name, make_object(vec![
                (String::from("name"), Value::String(String::from(name))),
            ]));
        }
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
        let outcome = match self.eval_statements(&stmts) {
            Ok(_) => Ok(()),
            Err(JsErr::Throw(v)) => {
                self.log(&alloc::format!("Uncaught {}", v.to_string()));
                Err(BrowserError::JsError)
            }
            Err(JsErr::Await(..)) => {
                // `await` outside an async function: a parse-time
                // shape the body loop would have caught, so reaching
                // here means a top-level await — reject it plainly.
                self.log("Uncaught TypeError: await is only valid in async functions");
                Err(BrowserError::JsError)
            }
            Err(JsErr::Yield(_)) | Err(JsErr::GenReturn(_)) => {
                // A `yield` escaping a script block means the
                // generator driver did not catch it — an internal
                // error, not a user throw.
                self.log("Uncaught Error: generator suspension escaped its driver");
                Err(BrowserError::JsError)
            }
            Err(JsErr::Browser(e)) => Err(e),
        };
        // Stage 61: promise reactions queued while the block ran
        // (including resolutions from the block itself) run now,
        // in order, before the next script block.
        self.drain_microtasks();
        outcome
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

/// Stage 61 — Promises, microtasks, async/await.
impl JsContext {
    /// Make a fresh pending promise object + its shared state.
    /// The `then` / `catch` / `finally` methods are stored as
    /// properties, so ordinary member access finds them.
    pub fn new_promise(&mut self) -> (Value, Arc<Mutex<PromiseInner>>) {
        let inner = Arc::new(Mutex::new(PromiseInner::new()));
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().promise = Some(inner.clone());
        o.lock().set("then", native_fn("then", 0, native_promise_method));
        o.lock().set("catch", native_fn("catch", 1, native_promise_method));
        o.lock().set("finally", native_fn("finally", 2, native_promise_method));
        (Value::Object(o), inner)
    }

    /// The promise state behind a value, if it is a promise.
    pub fn promise_of(&self, v: &Value) -> Option<Arc<Mutex<PromiseInner>>> {
        match v {
            Value::Object(o) => o.lock().promise.clone(),
            _ => None,
        }
    }

    /// Resolve/reject functions bound to `inner`, via the id
    /// registry (native functions cannot capture, so the id in
    /// `kind` is the link).
    fn promise_resolvers(&mut self, inner: &Arc<Mutex<PromiseInner>>) -> (Value, Value) {
        let resolve_id = self.next_promise_id;
        let reject_id = resolve_id.wrapping_add(1);
        self.next_promise_id = reject_id.wrapping_add(1).max(1);
        self.promise_ids.insert(resolve_id, (inner.clone(), true));
        self.promise_ids.insert(reject_id, (inner.clone(), false));
        (
            native_fn("resolve", resolve_id, native_promise_resolve),
            native_fn("reject", reject_id, native_promise_resolve),
        )
    }

    /// Settle a promise (first settlement wins). Queues a microtask
    /// per registered handler and per suspended async function.
    /// Called with the settlement value already evaluated.
    pub fn settle_promise(&mut self, inner: &Arc<Mutex<PromiseInner>>, state: PromiseState, value: Value) {
        let (handlers, resumes, finallys) = {
            let mut p = inner.lock();
            if p.state != PromiseState::Pending {
                return;
            }
            p.state = state;
            p.value = value.clone();
            (
                core::mem::take(&mut p.handlers),
                core::mem::take(&mut p.resumes),
                core::mem::take(&mut p.finallys),
            )
        };
        let is_reject = state == PromiseState::Rejected;
        for (callback, next) in finallys {
            self.microtasks.push_back(Microtask::Finally { callback, is_reject, value: value.clone(), next });
        }
        for h in handlers {
            let (handler, next) = if is_reject {
                (h.on_rejected, h.next)
            } else {
                (h.on_fulfilled, h.next)
            };
            self.microtasks.push_back(Microtask::Then { handler, is_reject, value: value.clone(), next });
        }
        for r in resumes {
            self.microtasks.push_back(Microtask::Resume { resume: r, value: value.clone(), is_reject });
        }
    }

    /// Settle `next` with `value`, adopting it first when it is a
    /// pending promise (a `.then` handler returning a promise, or
    /// `Promise.resolve(promise)`).
    pub fn adopt_value(&mut self, next: &Arc<Mutex<PromiseInner>>, value: Value) {
        if let Some(inner) = self.promise_of(&value) {
            let (state, v) = {
                let p = inner.lock();
                (p.state, p.value.clone())
            };
            match state {
                PromiseState::Pending => {
                    let mut p = inner.lock();
                    p.handlers.push(PromiseHandler { on_fulfilled: None, on_rejected: None, next: next.clone() });
                    // No-op handlers propagate the settlement: the
                    // Then microtask with handler None settles next
                    // with the same value — see drain_microtasks.
                    // (Handlers are drained via the queue, so the
                    // propagation above happens there.)
                    let _ = &mut p;
                }
                PromiseState::Fulfilled => self.settle_promise(next, PromiseState::Fulfilled, v),
                PromiseState::Rejected => self.settle_promise(next, PromiseState::Rejected, v),
            }
            return;
        }
        self.settle_promise(next, PromiseState::Fulfilled, value);
    }

    /// `.then(onF, onR)` on a promise value; returns the chained
    /// promise. Used by the native `then` and by the internals
    /// (Promise.all / race / any, async adoption).
    pub fn then_internal(&mut self, promise: &Value, on_f: Option<Value>, on_r: Option<Value>) -> Value {
        let (next_val, next) = self.new_promise();
        if let Some(inner) = self.promise_of(promise) {
            let (state, v) = {
                let p = inner.lock();
                (p.state, p.value.clone())
            };
            match state {
                PromiseState::Pending => {
                    inner.lock().handlers.push(PromiseHandler { on_fulfilled: on_f, on_rejected: on_r, next: next.clone() });
                }
                PromiseState::Fulfilled => {
                    self.microtasks.push_back(Microtask::Then { handler: on_f, is_reject: false, value: v, next: next.clone() });
                }
                PromiseState::Rejected => {
                    self.microtasks.push_back(Microtask::Then { handler: on_r, is_reject: true, value: v, next: next.clone() });
                }
            }
        } else {
            // `.then` on a non-promise: treat the value as fulfilled.
            self.microtasks.push_back(Microtask::Then { handler: on_f, is_reject: false, value: promise.clone(), next: next.clone() });
        }
        next_val
    }

    /// Run queued microtasks in order. A handler's return value
    /// settles its chained promise (adopting a returned promise);
    /// a throw rejects it. New microtasks queued by handlers run in
    /// the same drain. Bounded: a chain that queues forever is cut
    /// off at 10,000 microtasks per drain (the step budget still
    /// applies per call).
    pub fn drain_microtasks(&mut self) {
        self.steps = 0;
        let mut budget: u32 = 10_000;
        while let Some(task) = self.microtasks.pop_front() {
            if budget == 0 {
                self.log("Microtask queue exceeded budget (possible infinite promise chain)");
                break;
            }
            budget -= 1;
            match task {
                Microtask::Then { handler, is_reject, value, next } => {
                    match handler {
                        Some(f) => {
                            if !matches!(f, Value::Function(_)) {
                                // Non-function handler: propagate.
                                self.settle_promise(&next, if is_reject { PromiseState::Rejected } else { PromiseState::Fulfilled }, value);
                                continue;
                            }
                            match self.call_value(&f, Value::Undefined, vec![value]) {
                                Ok(ret) => self.adopt_value(&next, ret),
                                Err(JsErr::Throw(v)) => self.settle_promise(&next, PromiseState::Rejected, v),
                                Err(JsErr::Await(..)) => {
                                    self.settle_promise(&next, PromiseState::Rejected, Value::String(String::from("TypeError: await is only valid in async functions")));
                                }
                                Err(JsErr::Yield(_)) | Err(JsErr::GenReturn(_)) => {
                                    self.settle_promise(&next, PromiseState::Rejected, Value::String(String::from("Error: generator suspension escaped its driver")));
                                }
                                Err(JsErr::Browser(_)) => {
                                    self.settle_promise(&next, PromiseState::Rejected, Value::String(String::from("Error: script aborted")));
                                }
                            }
                        }
                        None => {
                            self.settle_promise(&next, if is_reject { PromiseState::Rejected } else { PromiseState::Fulfilled }, value);
                        }
                    }
                }
                Microtask::Finally { callback, is_reject, value, next } => {
                    match self.call_value(&callback, Value::Undefined, vec![]) {
                        Ok(ret) => {
                            if let Some(ret_inner) = self.promise_of(&ret) {
                                // A finally callback returning a
                                // pending promise waits for it; the
                                // original outcome still wins. For
                                // simplicity a settled promise is
                                // adopted only when fulfilled, else
                                // the callback's rejection wins.
                                let (state, v) = {
                                    let p = ret_inner.lock();
                                    (p.state, p.value.clone())
                                };
                                match state {
                                    PromiseState::Rejected => self.settle_promise(&next, PromiseState::Rejected, v),
                                    _ => self.settle_promise(&next, if is_reject { PromiseState::Rejected } else { PromiseState::Fulfilled }, value),
                                }
                            } else {
                                self.settle_promise(&next, if is_reject { PromiseState::Rejected } else { PromiseState::Fulfilled }, value);
                            }
                        }
                        Err(JsErr::Throw(v)) => self.settle_promise(&next, PromiseState::Rejected, v),
                        Err(_) => self.settle_promise(&next, PromiseState::Rejected, Value::String(String::from("Error: finally callback failed"))),
                    }
                }
                Microtask::Resume { resume, value, is_reject } => {
                    self.resume_async(resume, value, is_reject);
                }
                Microtask::Call { func, args } => {
                    if let Err(JsErr::Throw(v)) = self.call_value(&func, Value::Undefined, args) {
                        self.log(&alloc::format!("Uncaught {}", v.to_string()));
                    }
                }
                Microtask::XhrReadyState { obj, state } => {
                    if let Value::Object(o) = &obj {
                        if let Some(x) = &o.lock().xhr {
                            x.lock().ready_state = state;
                        }
                    }
                    let handler = self.get_member(&obj, "onreadystatechange").unwrap_or(Value::Undefined);
                    if matches!(handler, Value::Function(_)) {
                        if let Err(JsErr::Throw(v)) = self.call_value(&handler, obj.clone(), vec![]) {
                            self.log(&alloc::format!("Uncaught {}", v.to_string()));
                        }
                    }
                }
                Microtask::XhrEvent { obj, event } => {
                    let prop = alloc::format!("on{}", event);
                    let handler = self.get_member(&obj, &prop).unwrap_or(Value::Undefined);
                    if matches!(handler, Value::Function(_)) {
                        if let Err(JsErr::Throw(v)) = self.call_value(&handler, obj.clone(), vec![]) {
                            self.log(&alloc::format!("Uncaught {}", v.to_string()));
                        }
                    }
                }
            }
        }
    }

    /// Run the body of an async function in `scope` (already pushed
    /// by the caller). Stage 63 (await): `await` works anywhere in
    /// an expression, and inside `try/catch`. Each await node has a
    /// per-script id; `slots` holds the awaits that already settled
    /// for this run. When a statement suspends on a pending promise,
    /// the continuation (the suspending statement onward, plus the
    /// slots so far) is registered on the promise; on resume the
    /// statement is re-run, and its already-settled awaits resolve
    /// from the slots instead of suspending again. A rejection slot
    /// throws at the await point, so a `try/catch` around it runs.
    /// The caller pops the scope (here, once, at the end) and
    /// returns the async promise.
    ///
    /// Deviations from V8, by design: an `await` that would suspend
    /// inside a loop is rejected with a TypeError (re-running the
    /// loop statement would restart it); side effects before the
    /// await in the same statement re-execute on resume.
    fn run_async_body(
        &mut self,
        func: &Arc<Function>,
        scope: Arc<Scope>,
        body: &[Statement],
        async_promise: &Arc<Mutex<PromiseInner>>,
        slots: BTreeMap<u32, AwaitSlot>,
    ) {
        let prev_async = self.in_async_fn;
        self.in_async_fn = true;
        // A nested async call has its own await ids — save the
        // outer run's slots and install ours; restored below.
        let saved_slots = core::mem::replace(&mut self.await_slots, slots);
        self.await_slots_stack.push(saved_slots);
        // What the body loop ended with: settled (the promise was
        // fulfilled / rejected, or the body ran out), or suspended
        // on a pending promise.
        enum Outcome {
            Settled,
            Suspended { id: u32, promise: Value },
        }
        let mut outcome = Outcome::Settled;
        let mut idx = 0usize;
        while idx < body.len() {
            let stmt = &body[idx];
            match self.eval_statement(stmt) {
                Ok(Flow::Return(v)) => {
                    self.settle_promise(async_promise, PromiseState::Fulfilled, v);
                    break;
                }
                Ok(Flow::Throw(v)) => {
                    self.settle_promise(async_promise, PromiseState::Rejected, v);
                    break;
                }
                // break / continue at the function top level: stop
                // the function (as in call_function).
                Ok(Flow::Break) | Ok(Flow::Continue) => {
                    self.settle_promise(async_promise, PromiseState::Fulfilled, Value::Undefined);
                    break;
                }
                Ok(_) => {}
                Err(JsErr::Await(id, promise_val)) => {
                    // Only a pending promise suspends (settled ones
                    // resolve inline in the Await arm). The resume
                    // re-runs this statement once the promise
                    // settles; earlier awaits resolve from slots.
                    outcome = Outcome::Suspended { id, promise: promise_val };
                    break;
                }
                Err(JsErr::Throw(v)) => {
                    self.settle_promise(async_promise, PromiseState::Rejected, v);
                    break;
                }
                Err(JsErr::Yield(_)) | Err(JsErr::GenReturn(_)) => {
                    // A generator suspension escaping into an async
                    // body is an internal error (the driver catches
                    // it) — reject rather than hang.
                    self.settle_promise(async_promise, PromiseState::Rejected, Value::String(String::from("Error: generator suspension escaped its driver")));
                    break;
                }
                Err(JsErr::Browser(_)) => {
                    self.settle_promise(async_promise, PromiseState::Rejected, Value::String(String::from("Error: script aborted")));
                    break;
                }
            }
            idx += 1;
        }
        if idx >= body.len() {
            // Fell off the end: the async function returns undefined.
            self.settle_promise(async_promise, PromiseState::Fulfilled, Value::Undefined);
        }
        // Single cleanup point: restore the outer run's slots and
        // the async flag, pop the call scope.
        let ours = core::mem::replace(
            &mut self.await_slots,
            self.await_slots_stack.pop().unwrap_or_default(),
        );
        self.in_async_fn = prev_async;
        self.scopes.pop();
        if let Outcome::Suspended { id, promise } = outcome {
            if let Some(inner) = self.promise_of(&promise) {
                let resume = AsyncResume {
                    func: func.clone(),
                    scope: scope.clone(),
                    remaining: body[idx..].to_vec(),
                    async_promise: async_promise.clone(),
                    slots: ours,
                    await_id: id,
                };
                inner.lock().resumes.push(resume);
            } else {
                // Not a promise (the Await arm only suspends on
                // pending promises, so this is defensive) — treat
                // the value as the result.
                self.settle_promise(async_promise, PromiseState::Fulfilled, promise);
            }
        }
    }

    /// Resume a suspended async function. `value` is the awaited
    /// promise's settlement. The settlement is recorded in the
    /// slot map first, then the suspending statement is re-run:
    /// a fulfilled slot resolves inline, a rejected slot throws
    /// at the await point (so a try/catch around it runs).
    fn resume_async(&mut self, resume: AsyncResume, value: Value, is_reject: bool) {
        let AsyncResume { func, scope, remaining, async_promise, mut slots, await_id } = resume;
        slots.insert(
            await_id,
            if is_reject { AwaitSlot::Rejected(value) } else { AwaitSlot::Fulfilled(value) },
        );
        self.scopes.push(scope.clone());
        self.depth += 1;
        let body: Vec<Statement> = remaining;
        self.run_async_body(&func, scope, &body, &async_promise, slots);
        self.depth -= 1;
    }

    /// Stage 61 — fire due timers. Called by the browser from the
    /// desktop and serial event loops; returns true when a callback
    /// ran (the DOM may have changed, so the browser re-layouts).
    /// One-shot timers are removed; repeating ones are rescheduled
    /// from now (no catch-up burst after a slow frame). A callback
    /// that throws logs and carries on with the next timer; promise
    /// reactions queued by callbacks drain after each callback.
    pub fn pump_timers(&mut self) -> bool {
        let now = crate::drivers::timer::ticks();
        let mut due: Vec<JsTimer> = Vec::new();
        let mut kept: Vec<JsTimer> = Vec::new();
        for t in self.timers.drain(..) {
            if t.due_ms <= now {
                due.push(t);
            } else {
                kept.push(t);
            }
        }
        self.timers = kept;
        if due.is_empty() {
            return false;
        }
        due.sort_by_key(|t| (t.due_ms, t.id));
        self.steps = 0;
        for t in due {
            if let Some(interval) = t.interval_ms {
                // Repeating: still registered unless the callback
                // cleared it (clear inside the callback removes the
                // rescheduled entry by id below).
                self.timers.push(JsTimer {
                    id: t.id,
                    due_ms: now.saturating_add(interval),
                    interval_ms: Some(interval),
                    func: t.func.clone(),
                    args: t.args.clone(),
                });
            }
            match self.call_value(&t.func, Value::Undefined, t.args.clone()) {
                Ok(_) => {}
                Err(JsErr::Throw(v)) => {
                    self.log(&alloc::format!("Uncaught {} (timer)", v.to_string()));
                }
                Err(_) => {}
            }
            self.drain_microtasks();
            // The reschedule above happened before the callback, so
            // a clearInterval(id) inside the callback removes the
            // rescheduled entry (retain by id) and wins.
        }
        true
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
    /// Stage 63 (private fields): `#name` — a private name. The
    /// `#` is part of the name; member access and class members
    /// store the property key as `"#name"`.
    PrivateName(String),
    /// Stage 61 (regex): a regex literal — pattern and flags.
    Regex(String, String),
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
            b'.' if self.input[self.pos..].starts_with(b"...") => {
                // Stage 63 (spread): `...` is one operator — it
                // must be tried before the `.` / `.5` arms below.
                self.pos += 3;
                Some(Token::Operator(String::from("...")))
            }
            b'.' if self.peek_at(1).map(|c| c.is_ascii_digit()).unwrap_or(false) => {
                // `.5` is a number, not member access.
                Some(Token::Number(self.read_number()))
            }
            b'.' => { self.next(); Some(Token::Dot) }
            // Stage 63 (private fields): `#name` is one token —
            // a `#` not followed by an identifier start falls
            // through to the operator arm and fails at parse time.
            b'#' if self.peek_at(1).map(|c| c.is_ascii_alphabetic() || c == b'_' || c == b'$').unwrap_or(false) => {
                self.next();
                let name = self.read_identifier();
                Some(Token::PrivateName(name))
            }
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

    /// Stage 61 (regex): can a `/` here start a regex literal?
    /// True when the previous token cannot end an expression —
    /// i.e. the `/` is in operand position. `}` is treated as
    /// expression-ending (the standard heuristic's known blind
    /// spot: `/.../ ` after a block is read as division).
    fn regex_allowed(prev: Option<&Token>) -> bool {
        match prev {
            None => true,
            Some(Token::Identifier(_))
            | Some(Token::Number(_))
            | Some(Token::String(_))
            | Some(Token::TemplateText(_, _))
            | Some(Token::RParen)
            | Some(Token::RBracket)
            | Some(Token::RBrace)
            | Some(Token::Dot)
            | Some(Token::Regex(_, _)) => false,
            Some(Token::Keyword(k)) => !matches!(
                k.as_str(),
                "this" | "true" | "false" | "null" | "undefined"
            ),
            _ => true,
        }
    }

    /// Stage 61 (regex): read `/pattern/flags` starting at the
    /// current `/`. Returns None (leaving `pos` restored) when
    /// the pattern is unterminated — the caller then reads the
    /// `/` as a division operator instead.
    fn read_regex(&mut self) -> Option<(String, String)> {
        let start = self.pos;
        self.next(); // '/'
        let mut pattern = String::new();
        let mut in_class = false;
        loop {
            let c = self.peek()?;
            match c {
                b'\n' => {
                    self.pos = start;
                    return None;
                }
                b'\\' => {
                    pattern.push('\\');
                    self.next();
                    let e = self.peek()?;
                    pattern.push(e as char);
                    self.next();
                }
                b'[' => {
                    in_class = true;
                    pattern.push('[');
                    self.next();
                }
                b']' => {
                    in_class = false;
                    pattern.push(']');
                    self.next();
                }
                b'/' if !in_class => {
                    self.next();
                    break;
                }
                _ => {
                    pattern.push(c as char);
                    self.next();
                }
            }
        }
        let mut flags = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_alphabetic() {
                flags.push(c as char);
                self.next();
            } else {
                break;
            }
        }
        Some((pattern, flags))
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
                Some(b'/')
                    if self.peek_at(1) != Some(b'/')
                        && self.peek_at(1) != Some(b'*')
                        && Self::regex_allowed(tokens.last()) =>
                {
                    match self.read_regex() {
                        Some((pattern, flags)) => {
                            tokens.push(Token::Regex(pattern, flags))
                        }
                        None => match self.next_token() {
                            Some(t) => tokens.push(t),
                            None => break,
                        },
                    }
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

/// Stage 63 (spread / destructuring): a binding pattern.
/// `Name` is a plain identifier; `Object` entries are (key,
/// sub-pattern) — a shorthand `{a}` is `("a", Name("a"))`, a
/// shorthand with a default `{a = 1}` is
/// `("a", Default(Name("a"), 1))`; `Array` entries are positional
/// (holes are `Hole`); `Rest` collects the remainder (array
/// items after it, or object properties not bound by earlier
/// entries); `Default` applies when the value is undefined.
#[derive(Debug, Clone)]
pub enum Pattern {
    Name(String),
    Object(Vec<(String, Pattern)>),
    Array(Vec<Pattern>),
    Rest(Box<Pattern>),
    Default(Box<Pattern>, Box<Expr>),
    Hole,
    /// A member / index target in a destructuring assignment:
    /// `[obj.x, arr[0]] = v`.
    Target(Box<Expr>),
}

/// Stage 63 (spread / destructuring): one declarator of a
/// var / let / const statement — a plain name or a pattern
/// (patterns always have an initializer).
#[derive(Debug, Clone)]
pub enum Declarator {
    Name(String, Option<Expr>),
    Pattern(Pattern, Expr),
}

/// Statement types
#[derive(Debug, Clone)]
pub enum Statement {
    /// var / let / const declarators: plain names or
    /// destructuring patterns (Stage 63 spread).
    Decl(Vec<Declarator>),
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
        /// `Some(pattern)` for `for (let k in/of ...)` /
        /// `for (const [k, v] of ...)`; else `target`.
        decl_pat: Option<Pattern>,
        target: Option<Expr>,
        iterable: Expr,
        body: Box<Statement>,
        is_of: bool,
    },
    Break,
    Continue,
    Block(Vec<Statement>),
    /// (name, params, body, is_async, is_generator). Stage 63:
    /// `function*` — calling one returns a generator object.
    FunctionDecl(String, Vec<Pattern>, Vec<Statement>, bool, bool),
    /// Stage 61: `class Name [extends Base] { ... }`.
    Class { name: String, base: Option<Box<Expr>>, def: ClassDef },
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
    /// Stage 63 (modules): `import {a, b as c} from "url"` /
    /// `import def from "url"` / `import * as ns from "url"` /
    /// `import "url"` (side effect only). `named` is (imported
    /// name, local name); `default` is the local name for the
    /// default export.
    Import {
        default: Option<String>,
        named: Vec<(String, String)>,
        namespace: Option<String>,
        source: String,
    },
    /// Stage 63 (modules): `export <decl>` — wraps a declaration
    /// statement; the declared names are exported from the module.
    ExportDecl(Box<Statement>),
    /// Stage 63 (modules): `export {a, b as c}` (source None) or
    /// `export {a} from "url"` (re-export). Names are (local /
    /// imported name, exported name).
    ExportList {
        names: Vec<(String, String)>,
        source: Option<String>,
    },
    /// Stage 63 (modules): `export default <expr>` — also binds
    /// the name when the value is a named function / class.
    ExportDefault(Expr),
    /// Stage 63 (modules): `export * from "url"` (all names
    /// except `default`).
    ExportStar { source: String },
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
    /// Stage 63 (spread): `...x` in an array / call / new
    /// argument list, or `{...x}` in an object literal.
    Spread(Box<Expr>),
    /// Stage 63 (private fields): `#name` as an expression —
    /// only meaningful as the left operand of `in` (see the
    /// Binary arm); any other use is a TypeError at evaluation.
    /// The name carries the `#` prefix, matching the property
    /// keys private members are stored under.
    PrivateName(String),
    Object(Vec<(String, Expr)>),
    Function {
        name: Option<String>,
        params: Vec<Pattern>,
        body: Vec<Statement>,
        is_async: bool,
        /// Stage 63 (generators): `function*`.
        is_generator: bool,
    },
    Arrow {
        params: Vec<Pattern>,
        body: Vec<Statement>,
        is_async: bool,
        /// Stage 63 (generators): always false — arrows cannot be
        /// generators.
        is_generator: bool,
    },
    /// `op` is None for `=`, Some("+=") etc. for compound assignment.
    Assign {
        op: Option<String>,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    /// Stage 61: `await <expr>` — only valid inside an async
    /// function; suspends the function when the operand is a
    /// still-pending promise (see run_async_body). The `u32` is
    /// a per-script await-node id (Stage 63): a suspended
    /// statement is re-run on resume, and awaits that already
    /// settled resolve from the slot map by this id.
    Await(Box<Expr>, u32),
    /// Stage 63 (generators): `yield <expr>` — only valid inside
    /// a generator function; suspends the generator, returning the
    /// yielded value to the caller of `.next()`, and resumes with
    /// the value the next `.next(v)` sends.
    Yield(Box<Expr>),
    /// Stage 63 (generators): `yield* <iterable>` — yields each
    /// item of the iterable in turn.
    YieldStar(Box<Expr>),
    /// Stage 63 (modules): `import(<spec>)` — dynamic import,
    /// evaluates to a Promise of the module namespace object.
    DynamicImport(Box<Expr>),
    /// Stage 61: `class [Name] [extends Base] { ... }` as an
    /// expression (e.g. `const C = class { ... }`).
    Class { name: Option<String>, base: Option<Box<Expr>>, def: ClassDef },
    /// Stage 61: a regex literal `/pattern/flags`.
    Regex(String, String),
    New(Box<Expr>, Vec<Expr>),
    Sequence(Vec<Expr>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
}

/// Parser
struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// Stage 63 (modules): true when parsing a module — `import`
    /// / `export` statements are recognised; false for classic
    /// scripts, where they stay (unusable) identifiers.
    module_mode: bool,
    /// Stage 63 (await): next per-script await-node id, handed
    /// out by the `await` parse arm.
    next_await_id: u32,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0, module_mode: false, next_await_id: 0 }
    }

    /// Stage 63 (modules): parse as a module.
    fn new_module(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0, module_mode: true, next_await_id: 0 }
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
                    // Stage 63: `function* foo() {}` is a generator
                    // declaration too (`*` after `function`).
                    if matches!(self.peek_at(1), Token::Identifier(_))
                        || matches!(self.peek_at(1), Token::Operator(o) if o == "*")
                    {
                        self.parse_function_decl(false)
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
                // Stage 61: an expression statement may start with a
                // keyword (`new Promise(...);`, `this.foo();`,
                // `typeof x;`, `void 0;`) — the old arm rejected
                // every keyword not listed above, so a bare `new ...`
                // statement failed the whole script block at parse
                // time. Anything else here is still an error.
                "new" | "this" | "typeof" | "void" | "delete" | "true" | "false" | "null" | "undefined" => {
                    let expr = self.parse_expr()?;
                    self.eat_semicolon();
                    Ok(Statement::Expr(expr))
                }
                _ => Err(BrowserError::JsError),
            },
            Token::LBrace => self.parse_block(),
            Token::Semicolon => {
                self.next();
                Ok(Statement::Empty)
            }
            // Stage 61: `class Name [extends Base] { ... }`.
            Token::Identifier(n) if n == "class" => {
                self.next(); // 'class'
                let name = match self.next() {
                    Token::Identifier(name) => name,
                    _ => return Err(BrowserError::JsError),
                };
                let (base, def) = self.parse_class_tail()?;
                Ok(Statement::Class { name, base, def })
            }
            // Stage 61: `async function name() {}` — `async` is a
            // contextual identifier, not a keyword, so a bare
            // `async` still parses as an expression statement.
            Token::Identifier(n) if n == "async"
                && matches!(self.peek_at(1), Token::Keyword(k) if k == "function") =>
            {
                self.next(); // async
                self.parse_function_decl(true)
            }
            // Stage 63 (modules): `import ...` / `export ...` —
            // only in module mode. `import(` is the dynamic import
            // expression, not a statement — it falls through to
            // expression parsing below.
            Token::Identifier(n) if n == "import" && self.module_mode
                && !matches!(self.peek_at(1), Token::LParen) =>
            {
                self.parse_import()
            }
            Token::Identifier(n) if n == "export" && self.module_mode => {
                self.parse_export()
            }
            _ => {
                let expr = self.parse_expr()?;
                self.eat_semicolon();
                Ok(Statement::Expr(expr))
            }
        }
    }

    /// Stage 63 (modules): `import ... from "url"`.
    fn parse_import(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // 'import'
        // `import "url";` — side effect only.
        if let Token::String(source) = self.peek().clone() {
            self.next();
            self.eat_semicolon();
            return Ok(Statement::Import { default: None, named: Vec::new(), namespace: None, source });
        }
        let mut default = None;
        let mut named = Vec::new();
        let mut namespace = None;
        // `import def, ...` / `import def from "url"`.
        if let Token::Identifier(n) = self.peek().clone() {
            default = Some(n);
            self.next();
            if matches!(self.peek(), Token::Comma) {
                self.next();
            } else {
                return self.parse_import_from(default, named, namespace);
            }
        }
        if self.is_op("*") {
            // `import * as ns from "url"`.
            self.next();
            match self.next() {
                Token::Identifier(n) if n == "as" => {}
                _ => return Err(BrowserError::JsError),
            }
            match self.next() {
                Token::Identifier(n) => namespace = Some(n),
                _ => return Err(BrowserError::JsError),
            }
        } else if matches!(self.peek(), Token::LBrace) {
            // `import {a, b as c, default as d} from "url"`.
            self.next();
            loop {
                if matches!(self.peek(), Token::RBrace) {
                    self.next();
                    break;
                }
                let imported = match self.next() {
                    Token::Identifier(n) => n,
                    Token::String(n) => n,
                    Token::Keyword(n) => n,
                    _ => return Err(BrowserError::JsError),
                };
                let local = if matches!(self.peek(), Token::Identifier(n) if n == "as") {
                    self.next();
                    match self.next() {
                        Token::Identifier(n) => n,
                        _ => return Err(BrowserError::JsError),
                    }
                } else {
                    imported.clone()
                };
                named.push((imported, local));
                if matches!(self.peek(), Token::Comma) {
                    self.next();
                    continue;
                }
                if matches!(self.peek(), Token::RBrace) {
                    self.next();
                    break;
                }
                return Err(BrowserError::JsError);
            }
        } else {
            return Err(BrowserError::JsError);
        }
        self.parse_import_from(default, named, namespace)
    }

    /// After the imported bindings: `from "url";`.
    fn parse_import_from(
        &mut self,
        default: Option<String>,
        named: Vec<(String, String)>,
        namespace: Option<String>,
    ) -> Result<Statement, BrowserError> {
        match self.next() {
            Token::Identifier(n) if n == "from" => {}
            _ => return Err(BrowserError::JsError),
        }
        let source = match self.next() {
            Token::String(s) => s,
            _ => return Err(BrowserError::JsError),
        };
        self.eat_semicolon();
        Ok(Statement::Import { default, named, namespace, source })
    }

    /// Stage 63 (modules): `export ...`.
    fn parse_export(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // 'export'
        match self.peek().clone() {
            Token::Operator(o) if o == "*" => {
                // `export * from "url"`.
                self.next();
                match self.next() {
                    Token::Identifier(n) if n == "from" => {}
                    _ => return Err(BrowserError::JsError),
                }
                let source = match self.next() {
                    Token::String(s) => s,
                    _ => return Err(BrowserError::JsError),
                };
                self.eat_semicolon();
                Ok(Statement::ExportStar { source })
            }
            Token::LBrace => {
                // `export {a, b as c}` / `export {a} from "url"`.
                self.next();
                let mut names: Vec<(String, String)> = Vec::new();
                loop {
                    if matches!(self.peek(), Token::RBrace) {
                        self.next();
                        break;
                    }
                    let local = match self.next() {
                        Token::Identifier(n) => n,
                        Token::Keyword(n) => n,
                        _ => return Err(BrowserError::JsError),
                    };
                    let exported = if matches!(self.peek(), Token::Identifier(n) if n == "as") {
                        self.next();
                        match self.next() {
                            Token::Identifier(n) => n,
                            Token::Keyword(n) => n,
                            _ => return Err(BrowserError::JsError),
                        }
                    } else {
                        local.clone()
                    };
                    names.push((local, exported));
                    if matches!(self.peek(), Token::Comma) {
                        self.next();
                        continue;
                    }
                    if matches!(self.peek(), Token::RBrace) {
                        self.next();
                        break;
                    }
                    return Err(BrowserError::JsError);
                }
                let source = if matches!(self.peek(), Token::Identifier(n) if n == "from") {
                    self.next();
                    match self.next() {
                        Token::String(s) => Some(s),
                        _ => return Err(BrowserError::JsError),
                    }
                } else {
                    None
                };
                self.eat_semicolon();
                Ok(Statement::ExportList { names, source })
            }
            // Stage 63: `default` is a keyword token, not an
            // identifier — match it as one.
            Token::Keyword(k) if k == "default" => {
                // `export default <expr>;` — a function / class /
                // arrow / value. parse_expr handles all of them.
                self.next();
                let expr = self.parse_expr()?;
                self.eat_semicolon();
                Ok(Statement::ExportDefault(expr))
            }
            Token::Keyword(k) if k == "var" || k == "let" || k == "const" => {
                let decl = self.parse_decl()?;
                Ok(Statement::ExportDecl(Box::new(decl)))
            }
            Token::Keyword(k) if k == "function" => {
                let decl = self.parse_function_decl(false)?;
                Ok(Statement::ExportDecl(Box::new(decl)))
            }
            Token::Identifier(n) if n == "async" => {
                if !matches!(self.peek_at(1), Token::Keyword(k) if k == "function") {
                    return Err(BrowserError::JsError);
                }
                self.next(); // async
                let decl = self.parse_function_decl(true)?;
                Ok(Statement::ExportDecl(Box::new(decl)))
            }
            Token::Identifier(n) if n == "class" => {
                self.next(); // 'class'
                let name = match self.next() {
                    Token::Identifier(name) => name,
                    _ => return Err(BrowserError::JsError),
                };
                let (base, def) = self.parse_class_tail()?;
                Ok(Statement::ExportDecl(Box::new(Statement::Class { name, base, def })))
            }
            _ => Err(BrowserError::JsError),
        }
    }

    fn parse_decl(&mut self) -> Result<Statement, BrowserError> {
        self.next(); // consume var/let/const
        let mut decls = Vec::new();
        loop {
            // Stage 63 (spread): `const {a, b} = obj` /
            // `let [x, y] = arr` — a pattern declarator.
            if matches!(self.peek(), Token::LBrace | Token::LBracket) {
                let pat = self.parse_pattern_no_default()?;
                if !self.is_op("=") {
                    return Err(BrowserError::JsError);
                }
                self.next();
                let init = self.parse_assignment()?;
                decls.push(Declarator::Pattern(pat, init));
            } else {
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
                decls.push(Declarator::Name(name, init));
            }
            if matches!(self.peek(), Token::Comma) {
                self.next();
                continue;
            }
            break;
        }
        self.eat_semicolon();
        Ok(Statement::Decl(decls))
    }

    fn parse_function_decl(&mut self, is_async: bool) -> Result<Statement, BrowserError> {
        self.next(); // consume 'function'
        // Stage 63: `function* name() {}` — a generator
        // declaration. `async function*` is an async generator
        // (needs both machineries at once) — a loud parse error,
        // not a silent misparse.
        let is_generator = if self.is_op("*") {
            if is_async {
                return Err(BrowserError::JsError);
            }
            self.next();
            true
        } else {
            false
        };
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
        Ok(Statement::FunctionDecl(name, params, body, is_async, is_generator))
    }

    fn parse_params(&mut self) -> Result<Vec<Pattern>, BrowserError> {
        let mut params = Vec::new();
        while !matches!(self.peek(), Token::RParen) {
            params.push(self.parse_pattern()?);
            if matches!(self.peek(), Token::Comma) {
                self.next();
            } else {
                break;
            }
        }
        Ok(params)
    }

    /// Stage 63 (spread): one binding pattern — a name, an object
    /// / array pattern, a `...rest`, and/or a `= default`.
    fn parse_pattern(&mut self) -> Result<Pattern, BrowserError> {
        self.parse_pattern_inner(true)
    }

    /// Stage 63 (spread): a pattern WITHOUT a trailing `= default`
    /// — for declaration positions (`const {a} = obj`, `for (let
    /// [x] of ...)`) where the `=` after the pattern belongs to
    /// the declarator, not to the pattern. (The first version of
    /// parse_pattern consumed the declarator's `=` as a default,
    /// which broke every pattern declaration.)
    fn parse_pattern_no_default(&mut self) -> Result<Pattern, BrowserError> {
        self.parse_pattern_inner(false)
    }

    fn parse_pattern_inner(&mut self, allow_default: bool) -> Result<Pattern, BrowserError> {
        if self.is_op("...") {
            self.next();
            let inner = self.parse_pattern_inner(allow_default)?;
            return Ok(Pattern::Rest(Box::new(inner)));
        }
        let mut pat = match self.peek().clone() {
            Token::LBrace => self.parse_object_pattern()?,
            Token::LBracket => self.parse_array_pattern()?,
            Token::Identifier(n) => {
                self.next();
                Pattern::Name(n)
            }
            _ => return Err(BrowserError::JsError),
        };
        if allow_default && self.is_op("=") {
            self.next();
            let default = self.parse_assignment()?;
            pat = Pattern::Default(Box::new(pat), Box::new(default));
        }
        Ok(pat)
    }

    /// Stage 63 (spread): `{a, b: p, c = 1, ...rest}`.
    fn parse_object_pattern(&mut self) -> Result<Pattern, BrowserError> {
        self.expect(Token::LBrace)?;
        let mut entries = Vec::new();
        while !matches!(self.peek(), Token::RBrace) {
            if self.is_op("...") {
                // Rest property: `...rest` collects the properties
                // not bound by earlier entries. It must be a plain
                // name and come last.
                self.next();
                let name = match self.next() {
                    Token::Identifier(n) => n,
                    _ => return Err(BrowserError::JsError),
                };
                entries.push((name.clone(), Pattern::Rest(Box::new(Pattern::Name(name)))));
                if matches!(self.peek(), Token::Comma) {
                    self.next();
                }
                break;
            }
            let key = match self.next() {
                Token::Identifier(n) => n,
                Token::String(n) => n,
                Token::Keyword(n) => n,
                _ => return Err(BrowserError::JsError),
            };
            let sub = if matches!(self.peek(), Token::Colon) {
                self.next();
                self.parse_pattern()?
            } else {
                // Shorthand: `{a}` or `{a = 1}`.
                let mut p = Pattern::Name(key.clone());
                if self.is_op("=") {
                    self.next();
                    let default = self.parse_assignment()?;
                    p = Pattern::Default(Box::new(p), Box::new(default));
                }
                p
            };
            entries.push((key, sub));
            if matches!(self.peek(), Token::Comma) {
                self.next();
            } else {
                break;
            }
        }
        self.expect(Token::RBrace)?;
        Ok(Pattern::Object(entries))
    }

    /// Stage 63 (spread): `[a, , b, ...rest]`.
    fn parse_array_pattern(&mut self) -> Result<Pattern, BrowserError> {
        self.expect(Token::LBracket)?;
        let mut items = Vec::new();
        while !matches!(self.peek(), Token::RBracket) {
            if matches!(self.peek(), Token::Comma) {
                self.next();
                items.push(Pattern::Hole);
                continue;
            }
            items.push(self.parse_pattern()?);
            if matches!(self.peek(), Token::Comma) {
                self.next();
            } else {
                break;
            }
        }
        self.expect(Token::RBracket)?;
        Ok(Pattern::Array(items))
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

        // `for (let|var|const name in|of ...)` — or a pattern:
        // `for (const [k, v] of ...)` / `for (const {a} of ...)`.
        if matches!(self.peek(), Token::Keyword(k) if k == "var" || k == "let" || k == "const") {
            self.next();
            // Stage 63 (spread): a pattern declarator.
            if matches!(self.peek(), Token::LBrace | Token::LBracket) {
                let pat = self.parse_pattern_no_default()?;
                if self.is_kw("in") || self.is_kw("of") {
                    let is_of = self.is_kw("of");
                    self.next();
                    let iterable = self.parse_expr()?;
                    self.expect(Token::RParen)?;
                    let body = Box::new(self.parse_statement()?);
                    return Ok(Statement::ForIn {
                        decl_pat: Some(pat),
                        target: None,
                        iterable,
                        body,
                        is_of,
                    });
                }
                // Classic for with a pattern init:
                // `for (let {a} = obj; ...; ...)`.
                if !self.is_op("=") {
                    return Err(BrowserError::JsError);
                }
                self.next();
                let init = self.parse_assignment()?;
                let decls = vec![Declarator::Pattern(pat, init)];
                return self.parse_for_rest(Some(Box::new(Statement::Decl(decls))));
            }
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
                    decl_pat: Some(Pattern::Name(name)),
                    target: None,
                    iterable,
                    body,
                    is_of,
                });
            }
            // Classic for with a declaration init.
            let mut decls = vec![Declarator::Name(name, if self.is_op("=") {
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
                decls.push(Declarator::Name(n, init));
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
                    decl_pat: None,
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

    /// After `class [Name]`: optional `extends <expr>`, then the
    /// `{ ... }` body. Returns (base, def).
    fn parse_class_tail(&mut self) -> Result<(Option<Box<Expr>>, ClassDef), BrowserError> {
        let base = if matches!(self.peek(), Token::Identifier(n) if n == "extends") {
            self.next();
            Some(Box::new(self.parse_call()?))
        } else {
            None
        };
        self.expect(Token::LBrace)?;
        let mut def = ClassDef { ctor: None, methods: Vec::new(), fields: Vec::new() };
        loop {
            match self.peek() {
                Token::RBrace => {
                    self.next();
                    break;
                }
                Token::Semicolon => {
                    self.next();
                }
                _ => {}
            }
            // Optional `static` / `async` / `get` / `set` prefix.
            let mut is_static = false;
            let mut is_async = false;
            let mut accessor: Option<MethodKind> = None;
            loop {
                match self.peek() {
                    Token::Identifier(n) if n == "static" => {
                        is_static = true;
                        self.next();
                    }
                    Token::Identifier(n) if n == "async" => {
                        is_async = true;
                        self.next();
                    }
                    Token::Identifier(n) if n == "get" || n == "set" => {
                        // Only an accessor if followed by a name
                        // and `(` — `get` alone could be a method.
                        // Stage 63 (private fields): `get #x()`
                        // is an accessor too.
                        if matches!(self.peek_at(1), Token::Identifier(_) | Token::String(_) | Token::PrivateName(_)) {
                            accessor = Some(if n == "get" { MethodKind::Getter } else { MethodKind::Setter });
                            self.next();
                        } else {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            // Member name: identifier, string, or keyword
            // (e.g. `constructor`, `new`, `get`).
            // Stage 63: `*name() {}` — a generator method. `async
            // *name()` is an async generator — loud parse error.
            // A generator accessor (`get *x()`) is likewise one.
            let mut is_generator = false;
            if self.is_op("*") {
                if is_async || accessor.is_some() {
                    return Err(BrowserError::JsError);
                }
                self.next();
                is_generator = true;
            }
            let name = match self.next() {
                Token::Identifier(n) => n,
                Token::String(n) => n,
                Token::Keyword(n) => n,
                // Stage 63 (private fields): `#x` — the stored
                // name carries the `#` prefix.
                Token::PrivateName(n) => alloc::format!("#{}", n),
                _ => return Err(BrowserError::JsError),
            };
            // Stage 63 (private fields): `#x` members are
            // private; a private constructor is impossible (the
            // name can never be "constructor" here).
            let is_private = name.starts_with('#');
            if matches!(self.peek(), Token::LParen) {
                // Method (or constructor / accessor).
                self.next();
                let params = self.parse_params()?;
                self.expect(Token::RParen)?;
                self.expect(Token::LBrace)?;
                let body = self.parse_block_body()?;
                let kind = if let Some(a) = accessor.clone() {
                    a
                } else if is_static {
                    MethodKind::Static
                } else {
                    MethodKind::Method
                };
                if name == "constructor" && !is_static && accessor.is_none() {
                    if is_generator {
                        return Err(BrowserError::JsError);
                    }
                    def.ctor = Some((params, body));
                } else {
                    def.methods.push(ClassMethod { name, kind, params, body, is_async, is_generator, is_private });
                }
            } else if matches!(self.peek(), Token::Operator(o) if o == "=") {
                // Field with initializer: `name = <expr>;`
                self.next();
                let init = self.parse_assignment()?;
                if matches!(self.peek(), Token::Semicolon) {
                    self.next();
                }
                def.fields.push((name, Some(init), is_static, is_private));
            } else {
                // Bare field: `name;` — `undefined` until assigned.
                if matches!(self.peek(), Token::Semicolon) {
                    self.next();
                }
                def.fields.push((name, None, is_static, is_private));
            }
        }
        Ok((base, def))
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
        self.at_arrow_params_from(self.pos)
    }

    fn at_arrow_params_from(&self, start: usize) -> bool {
        let mut depth = 0i32;
        let mut i = start;
        loop {
            if i >= self.tokens.len() {
                return false;
            }
            match &self.tokens[i] {
                Token::LParen | Token::LBrace | Token::LBracket => depth += 1,
                Token::RParen | Token::RBrace | Token::RBracket => {
                    depth -= 1;
                    if depth == 0 {
                        return matches!(self.tokens.get(i + 1), Some(Token::Operator(o)) if o == "=>");
                    }
                }
                // Stage 63 (spread): what a parameter list can
                // contain — names, pattern punctuation, `...`,
                // `=` defaults (literals as default values), and
                // keywords as property keys (`{default: x}`).
                // Anything else (notably binary operators) means
                // this is a parenthesised expression, not params.
                Token::Identifier(_)
                | Token::Number(_)
                | Token::String(_)
                | Token::TemplateText(_, _)
                | Token::Keyword(_)
                | Token::Comma
                | Token::Colon => {}
                Token::Operator(o) if o == "..." || o == "=" => {}
                _ => return false,
            }
            i += 1;
        }
    }

    fn parse_arrow(&mut self, is_async: bool) -> Result<Expr, BrowserError> {
        if is_async {
            self.next(); // async
        }
        let params = if let Token::Identifier(name) = self.peek().clone() {
            self.next();
            vec![Pattern::Name(name)]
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
        Ok(Expr::Arrow { params, body, is_async, is_generator: false })
    }

    fn parse_assignment(&mut self) -> Result<Expr, BrowserError> {
        // Stage 61: `async function() {}` as an expression.
        if matches!(self.peek(), Token::Identifier(n) if n == "async")
            && matches!(self.peek_at(1), Token::Keyword(k) if k == "function")
        {
            self.next(); // async
            self.next(); // function
            // Stage 63: `async function*` is an async generator —
            // not supported; loud parse error, not a misparse.
            if self.is_op("*") {
                return Err(BrowserError::JsError);
            }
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
            self.expect(Token::LBrace)?;
            let body = self.parse_block_body()?;
            return Ok(Expr::Function { name, params, body, is_async: true, is_generator: false });
        }
        // Arrow function: `x => ...` or `(a, b) => ...`, each
        // optionally prefixed with `async`.
        let is_async_arrow = matches!(self.peek(), Token::Identifier(n) if n == "async")
            && ((matches!(self.peek_at(1), Token::Identifier(_))
                && matches!(self.peek_at(2), Token::Operator(o) if o == "=>"))
                || (matches!(self.peek_at(1), Token::LParen) && self.at_arrow_params_from(self.pos + 1)));
        if (matches!(self.peek(), Token::Identifier(_))
            && matches!(self.peek_at(1), Token::Operator(o) if o == "=>"))
            || (matches!(self.peek(), Token::LParen) && self.at_arrow_params())
            || is_async_arrow
        {
            return self.parse_arrow(is_async_arrow);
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
        // Stage 63 (generators): `yield <expr>` / `yield* <expr>`
        // / bare `yield` (yields undefined). Parsed wherever a
        // unary expression is expected, like `await` (Stage 61);
        // evaluation rejects it outside a generator function.
        // `yield` as a plain identifier (a variable or property
        // name) still works in declaration / member positions,
        // which do not go through here.
        // The operand is an AssignmentExpression, not a unary one:
        // `yield x + 1` is `yield (x + 1)` (unlike `await`, whose
        // operand is unary, so `await x + 1` is `(await x) + 1`).
        if matches!(self.peek(), Token::Identifier(n) if n == "yield") {
            self.next();
            if self.is_op("*") {
                self.next();
                let operand = self.parse_assignment()?;
                return Ok(Expr::YieldStar(Box::new(operand)));
            }
            if matches!(self.peek(), Token::Semicolon | Token::RParen | Token::RBrace | Token::RBracket | Token::Comma | Token::Colon | Token::EOF) {
                return Ok(Expr::Yield(Box::new(Expr::Undefined)));
            }
            let operand = self.parse_assignment()?;
            return Ok(Expr::Yield(Box::new(operand)));
        }
        // Stage 61: `await <unary>` — parsed wherever a unary
        // expression is expected; evaluation rejects it outside an
        // async function. Stage 63 (await): each await node gets
        // a per-script id for the slot map.
        if matches!(self.peek(), Token::Identifier(n) if n == "await") {
            self.next();
            let operand = self.parse_unary()?;
            let id = self.next_await_id;
            self.next_await_id += 1;
            return Ok(Expr::Await(Box::new(operand), id));
        }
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
                    // Stage 63 (modules): `import(<spec>)` is the
                    // dynamic import operator, not a call of a
                    // function named `import`.
                    if let Expr::Identifier(n) = &expr {
                        if n == "import" {
                            if args.len() != 1 {
                                return Err(BrowserError::JsError);
                            }
                            expr = Expr::DynamicImport(Box::new(args.into_iter().next().unwrap()));
                            continue;
                        }
                    }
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
                        // Stage 63 (private fields): `obj.#x`.
                        Token::PrivateName(name) => {
                            expr = Expr::Member(Box::new(expr), alloc::format!("#{}", name));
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
                        // Stage 63 (private fields): `obj.#x`.
                        Token::PrivateName(name) => {
                            expr = Expr::Member(Box::new(expr), alloc::format!("#{}", name));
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
            // Stage 63 (spread): `f(...args)`.
            if self.is_op("...") {
                self.next();
                args.push(Expr::Spread(Box::new(self.parse_assignment()?)));
            } else {
                args.push(self.parse_assignment()?);
            }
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
            // Stage 63 (private fields): `#x` — only meaningful
            // as the left operand of `in`; any other use is a
            // TypeError at evaluation (see the Binary arm).
            Token::PrivateName(n) => Ok(Expr::PrivateName(alloc::format!("#{}", n))),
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
                    // Stage 63: `function*` — a generator
                    // expression.
                    let is_generator = if self.is_op("*") {
                        self.next();
                        true
                    } else {
                        false
                    };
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
                    Ok(Expr::Function { name, params, body, is_async: false, is_generator })
                }
                _ => Err(BrowserError::JsError),
            },
            Token::Regex(pattern, flags) => Ok(Expr::Regex(pattern, flags)),
            Token::Identifier(name) => {
                if name == "class" {
                    let cname = match self.peek() {
                        Token::Identifier(n) => {
                            let n = n.clone();
                            self.next();
                            Some(n)
                        }
                        _ => None,
                    };
                    let (base, def) = self.parse_class_tail()?;
                    Ok(Expr::Class { name: cname, base, def })
                } else {
                    Ok(Expr::Identifier(name))
                }
            }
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
                    // Stage 63 (spread): `[...xs, 3]`.
                    if self.is_op("...") {
                        self.next();
                        elements.push(Expr::Spread(Box::new(self.parse_assignment()?)));
                    } else {
                        elements.push(self.parse_assignment()?);
                    }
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
                    // Stage 63 (spread): `{...obj}` — the key is
                    // unused; the Spread value marks the entry.
                    if self.is_op("...") {
                        self.next();
                        let value = self.parse_assignment()?;
                        props.push((String::new(), Expr::Spread(Box::new(value))));
                        if matches!(self.peek(), Token::Comma) {
                            self.next();
                        } else if !matches!(self.peek(), Token::RBrace) {
                            return Err(BrowserError::JsError);
                        }
                        continue;
                    }
                    // Stage 63: `*name() {}` — a generator method
                    // in an object literal.
                    let is_gen_method = if self.is_op("*") {
                        self.next();
                        true
                    } else {
                        false
                    };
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
                            is_async: false,
                            is_generator: is_gen_method,
                        }));
                    } else if matches!(self.peek(), Token::Comma | Token::RBrace) {
                        // Shorthand: `{ x }` means `{ x: x }`.
                        props.push((key.clone(), Expr::Identifier(key)));
                    } else if self.is_op("=") {
                        // Stage 63 (spread): shorthand with a
                        // default, `{a = 1}` — only meaningful as a
                        // destructuring target (see pattern_from_expr);
                        // as a value it is a TypeError at evaluation.
                        self.next();
                        let default = self.parse_assignment()?;
                        props.push((key.clone(), Expr::Assign {
                            op: None,
                            target: Box::new(Expr::Identifier(key)),
                            value: Box::new(default),
                        }));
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
    /// Stage 63 (await): the loop bodies, extracted so the
    /// `Statement::While` / `DoWhile` / `For` / `ForIn` arms can
    /// raise `loop_depth` around them (and lower it again on
    /// every exit, including an `await` suspension unwinding).
    fn eval_while(&mut self, cond: &Expr, body: &Statement) -> Result<Flow, JsErr> {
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

    fn eval_do_while(&mut self, body: &Statement, cond: &Expr) -> Result<Flow, JsErr> {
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

    fn eval_for(
        &mut self,
        init: &Option<Box<Statement>>,
        cond: &Option<Expr>,
        update: &Option<Expr>,
        body: &Statement,
    ) -> Result<Flow, JsErr> {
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

    fn eval_for_in(
        &mut self,
        decl_pat: &Option<Pattern>,
        target: &Option<Expr>,
        iterable: &Expr,
        body: &Statement,
        is_of: bool,
    ) -> Result<Flow, JsErr> {
        let iter_val = self.eval_expr(iterable)?;
        // Collect the items first: the body may mutate the
        // thing being iterated.
        let items: Vec<Value> = if is_of {
            // Stage 63: arrays, strings, Maps, Sets,
            // iterators and generators (drained) all go
            // through iterable_values.
            self.iterable_values(&iter_val)
        } else {
            // Stage 63 (Proxy): a proxy's keys come from
            // its ownKeys trap; anything else lists its
            // own keys (object properties, array/string
            // indices) as before.
            self.own_keys(&iter_val)?
                .into_iter()
                .map(Value::String)
                .collect()
        };
        self.push_scope();
        let mut result = Flow::Normal(Value::Undefined);
        for item in items {
            // Stage 63 (spread): the declaration can be a
            // pattern — `for (const [k, v] of map)`.
            if let Some(pat) = decl_pat {
                self.bind_pattern(pat, &item)?;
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

    fn eval_statement(&mut self, stmt: &Statement) -> Result<Flow, JsErr> {
        self.tick()?;
        match stmt {
            Statement::Decl(decls) => {
                // Stage 63 (spread): a declarator is a plain name
                // or a pattern (`const {a, b} = obj`,
                // `let [x, y] = arr`).
                for d in decls {
                    match d {
                        Declarator::Name(name, init) => {
                            let value = match init {
                                Some(e) => self.eval_expr(e)?,
                                None => Value::Undefined,
                            };
                            self.define(name, value);
                        }
                        Declarator::Pattern(pat, init) => {
                            let value = self.eval_expr(init)?;
                            self.bind_pattern(pat, &value)?;
                        }
                    }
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
            // Stage 63 (await): loop_depth is raised around the
            // loop body (see eval_while etc.) — an await that
            // would suspend inside a loop is rejected.
            Statement::While(cond, body) => {
                self.loop_depth += 1;
                let result = self.eval_while(cond, body);
                self.loop_depth -= 1;
                result
            }
            Statement::DoWhile(body, cond) => {
                self.loop_depth += 1;
                let result = self.eval_do_while(body, cond);
                self.loop_depth -= 1;
                result
            }
            Statement::For { init, cond, update, body } => {
                self.loop_depth += 1;
                let result = self.eval_for(init, cond, update, body);
                self.loop_depth -= 1;
                result
            }
            Statement::ForIn { decl_pat, target, iterable, body, is_of } => {
                self.loop_depth += 1;
                let result = self.eval_for_in(decl_pat, target, iterable, body, *is_of);
                self.loop_depth -= 1;
                result
            }
            Statement::Block(stmts) => self.eval_block(stmts),
            Statement::Class { name, base, def } => {
                let base_val = match base {
                    Some(b) => Some(self.eval_expr(b)?),
                    None => None,
                };
                let ctor = self.eval_class(name.clone(), base_val, def)?;
                self.define(name, ctor);
                Ok(Flow::Normal(Value::Undefined))
            }
            Statement::FunctionDecl(name, params, body, is_async, is_generator) => {
                let f = Value::Function(Arc::new(if *is_generator {
                    Function::user_gen(
                        name.clone(),
                        params.clone(),
                        body.clone(),
                        self.current_scope(),
                    )
                } else if *is_async {
                    Function::user_async(
                        name.clone(),
                        params.clone(),
                        body.clone(),
                        self.current_scope(),
                    )
                } else {
                    Function::user(
                        name.clone(),
                        params.clone(),
                        body.clone(),
                        self.current_scope(),
                    )
                }));
                self.define(name, f);
                Ok(Flow::Normal(Value::Undefined))
            }
            // Stage 63 (modules): static import — load (or reuse)
            // the module and bind the requested names in the
            // current scope. Bindings are snapshots taken at
            // import time, not live bindings.
            Statement::Import { default, named, namespace, source } => {
                let rec = self.load_module(source)?;
                let (exports, ns_obj) = {
                    let r = rec.lock();
                    (r.exports.clone(), r.namespace.clone())
                };
                if let Some(name) = default {
                    let v = exports.get("default").cloned().unwrap_or(Value::Undefined);
                    self.define(name, v);
                }
                for (imported, local) in named {
                    let v = exports.get(imported).cloned().unwrap_or(Value::Undefined);
                    self.define(local, v);
                }
                if let Some(ns) = namespace {
                    self.define(ns, Value::Object(ns_obj));
                }
                Ok(Flow::Normal(Value::Undefined))
            }
            // Stage 63 (modules): `export <decl>` — run the
            // declaration, then export its names from the module
            // being evaluated.
            Statement::ExportDecl(inner) => {
                self.eval_statement(inner)?;
                let Some(rec) = self.current_module.clone() else {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "SyntaxError: export outside a module",
                    ))));
                };
                let names: Vec<String> = match inner.as_ref() {
                    // Stage 63 (spread): a declaration can bind
                    // several names through a pattern.
                    Statement::Decl(decls) => {
                        let mut names = Vec::new();
                        for d in decls {
                            match d {
                                Declarator::Name(n, _) => names.push(n.clone()),
                                Declarator::Pattern(p, _) => pattern_names(p, &mut names),
                            }
                        }
                        names
                    }
                    Statement::FunctionDecl(name, ..) => vec![name.clone()],
                    Statement::Class { name, .. } => vec![name.clone()],
                    _ => Vec::new(),
                };
                for name in &names {
                    let v = self.get(name);
                    self.record_export(&rec, name, v);
                }
                Ok(Flow::Normal(Value::Undefined))
            }
            // Stage 63 (modules): `export {a, b as c}` — export
            // locals; `export {a} from "url"` — re-export names
            // from another module.
            Statement::ExportList { names, source } => {
                let Some(rec) = self.current_module.clone() else {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "SyntaxError: export outside a module",
                    ))));
                };
                match source {
                    None => {
                        for (local, exported) in names {
                            let v = self.get(local);
                            self.record_export(&rec, exported, v);
                        }
                    }
                    Some(src) => {
                        let other = self.load_module(src)?;
                        let exports = other.lock().exports.clone();
                        for (imported, exported) in names {
                            if let Some(v) = exports.get(imported) {
                                self.record_export(&rec, exported, v.clone());
                            }
                        }
                    }
                }
                Ok(Flow::Normal(Value::Undefined))
            }
            // Stage 63 (modules): `export default <expr>` — a
            // named function / class also binds its name in the
            // module scope.
            Statement::ExportDefault(expr) => {
                let v = self.eval_expr(expr)?;
                match expr {
                    Expr::Function { name: Some(n), .. } | Expr::Class { name: Some(n), .. } => {
                        self.define(n, v.clone());
                    }
                    _ => {}
                }
                let Some(rec) = self.current_module.clone() else {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "SyntaxError: export outside a module",
                    ))));
                };
                self.record_export(&rec, "default", v);
                Ok(Flow::Normal(Value::Undefined))
            }
            // Stage 63 (modules): `export * from "url"` — every
            // export except `default`.
            Statement::ExportStar { source } => {
                let other = self.load_module(source)?;
                let Some(rec) = self.current_module.clone() else {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "SyntaxError: export outside a module",
                    ))));
                };
                let exports = other.lock().exports.clone();
                for (k, v) in exports {
                    if k != "default" {
                        self.record_export(&rec, &k, v);
                    }
                }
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
                // Stage 61 (regex): native throws (TypeError,
                // SyntaxError, ...) arrive as Err(JsErr::Throw)
                // and must be catchable like `throw` statements
                // (which arrive as Flow::Throw) — the old `?` let
                // them escape the try entirely. Await and internal
                // errors still propagate.
                // Stage 63 (generators): `yield` (JsErr::Yield)
                // suspends *without* running the finally — the
                // generator is still inside the try. But
                // `generator.return(v)` (JsErr::GenReturn) IS
                // leaving the try, so the finally runs for it,
                // like for a throw; the GenReturn then continues
                // unwinding as Flow::GenReturn.
                let mut outcome = match self.eval_block(block) {
                    Ok(flow) => flow,
                    Err(JsErr::Throw(v)) => Flow::Throw(v),
                    Err(JsErr::GenReturn(v)) => Flow::GenReturn(v),
                    Err(e) => return Err(e),
                };
                if let Flow::Throw(v) = outcome {
                    if let Some(catch) = catch_block {
                        self.push_scope();
                        if let Some(param) = catch_param {
                            self.define(param, v);
                        }
                        outcome = match self.eval_statements(catch) {
                            Ok(flow) => flow,
                            Err(JsErr::Throw(v)) => Flow::Throw(v),
                            Err(JsErr::GenReturn(v)) => Flow::GenReturn(v),
                            Err(e) => return Err(e),
                        };
                        self.pop_scope();
                    } else {
                        outcome = Flow::Throw(v);
                    }
                }
                if let Some(fin) = finally_block {
                    // A finally that returns / throws / breaks wins
                    // over the outcome so far; a normal finally
                    // leaves it alone.
                    let fin_outcome = match self.eval_block(fin) {
                        Ok(flow) => flow,
                        Err(JsErr::Throw(v)) => Flow::Throw(v),
                        // Stage 63: a `return()` unwinding out of
                        // the finally itself keeps unwinding.
                        Err(JsErr::GenReturn(v)) => Flow::GenReturn(v),
                        Err(e) => return Err(e),
                    };
                    match fin_outcome {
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
            // Stage 63 (spread): destructuring assignment —
            // `({a} = obj)`, `([x, y] = arr)` — including
            // member / index targets inside the pattern.
            Expr::Object(_) | Expr::Array(_) => {
                let pat = pattern_from_expr(target)
                    .map_err(|_| JsErr::Browser(BrowserError::JsError))?;
                self.bind_pattern(&pat, &value)?;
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
            // Stage 63 (spread): a bare `...x` is only valid
            // inside an array / object literal or a call — the
            // parser never produces it anywhere else, so reaching
            // here is a TypeError.
            Expr::Spread(_) => Err(JsErr::Throw(Value::String(String::from(
                "TypeError: Spread syntax requires ...iterable",
            )))),
            // Stage 63 (private fields): `#x` as a value is a
            // TypeError — it is only meaningful as the left
            // operand of `in` (handled in the Binary arm).
            Expr::PrivateName(name) => Err(JsErr::Throw(Value::String(alloc::format!(
                "TypeError: Private field '{}' must be declared in an enclosing class",
                name
            )))),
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
                // Stage 63: a long `a + b + c + ...` chain parses as
                // a left-deep Binary tree, and evaluating it
                // recursively costs one eval_expr frame per operator
                // — a 21-operand `console.log("x=" + a + "," + ...)`
                // overflowed the then-128 KB kernel stack. The overflow
                // writes into the kernel image below the stack (the
                // region is mapped, so there is no clean fault — it
                // shows up later as heap corruption / odd panics).
                // Walk the left spine iteratively instead: collect
                // the operands left-to-right, then fold. The fold
                // evaluates each operand once, in order, and applies
                // the operator left-to-right — identical to the
                // recursive walk, including `&&` / `||` / `??`
                // short-circuiting (which returns the operand, not
                // a bool). A left child with a different operator
                // stops the walk and is evaluated as one operand.
                let mut operands: Vec<&Expr> = Vec::new();
                let mut rights: Vec<&Expr> = Vec::new();
                let mut cur: &Expr = left.as_ref();
                rights.push(right.as_ref());
                while let Expr::Binary(op2, l2, r2) = cur {
                    if op2.as_str() != op.as_str() {
                        break;
                    }
                    rights.push(r2.as_ref());
                    cur = l2.as_ref();
                }
                operands.push(cur);
                for r in rights.iter().rev() {
                    operands.push(r);
                }
                // Stage 63 (private fields): `#x in obj` — the
                // private name is not a value, so the first step
                // of an `in` chain starting with one is a brand
                // check, not an evaluation. (A longer chain, e.g.
                // `(#x in a) in b`, folds on from the boolean.)
                let mut start_idx = 1usize;
                let mut acc = if op.as_str() == "in" {
                    if let Expr::PrivateName(name) = operands[0] {
                        let obj = self.eval_expr(operands[1])?;
                        start_idx = 2;
                        Value::Boolean(self.has_private(&obj, name)?)
                    } else {
                        self.eval_expr(operands[0])?
                    }
                } else {
                    self.eval_expr(operands[0])?
                };
                for operand in &operands[start_idx..] {
                    match op.as_str() {
                        "&&" => {
                            if !acc.is_truthy() {
                                return Ok(acc);
                            }
                            acc = self.eval_expr(operand)?;
                        }
                        "||" => {
                            if acc.is_truthy() {
                                return Ok(acc);
                            }
                            acc = self.eval_expr(operand)?;
                        }
                        "??" => {
                            if !matches!(acc, Value::Null | Value::Undefined) {
                                return Ok(acc);
                            }
                            acc = self.eval_expr(operand)?;
                        }
                        _ => {
                            let v = self.eval_expr(operand)?;
                            acc = self.eval_binary(op, acc, v)?;
                        }
                    }
                }
                Ok(acc)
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
                                // A proxy's deleteProperty trap
                                // returning false is a TypeError.
                                if !self.delete_member(&obj, prop)? {
                                    return Err(JsErr::Throw(Value::String(String::from(
                                        "TypeError: Proxy deleteProperty trap returned false",
                                    ))));
                                }
                                Ok(Value::Boolean(true))
                            }
                            Expr::Index(obj_expr, idx_expr) => {
                                let obj = self.eval_expr(obj_expr)?;
                                let idx = self.eval_expr(idx_expr)?;
                                if !self.delete_index(&obj, &idx)? {
                                    return Err(JsErr::Throw(Value::String(String::from(
                                        "TypeError: Proxy deleteProperty trap returned false",
                                    ))));
                                }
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
            Expr::Regex(pattern, flags) => self.make_regexp(pattern, flags),
            Expr::Class { name, base, def } => {
                let base_val = match base {
                    Some(b) => Some(self.eval_expr(b)?),
                    None => None,
                };
                self.eval_class(name.clone().unwrap_or_default(), base_val, def)
            }
            Expr::Call(callee, args) => {
                // Stage 61 (classes): `super(...)` calls the base
                // constructor with the current `this`;
                // `super.method(...)` calls the base prototype's
                // method with the current `this`.
                if let Expr::Identifier(n) = callee.as_ref() {
                    if n == "super" {
                        let parent = self.super_stack.last().cloned().ok_or_else(|| {
                            JsErr::Throw(Value::String(String::from(
                                "TypeError: super() called outside a derived constructor",
                            )))
                        })?;
                        let mut arg_values = self.eval_args(args)?;
                        let this_val = self.get("this");
                        return self.call_value(&parent, this_val, arg_values);
                    }
                }
                if let Expr::Member(obj_expr, prop) = callee.as_ref() {
                    if let Expr::Identifier(n) = obj_expr.as_ref() {
                        if n == "super" {
                            let parent = self.super_stack.last().cloned().ok_or_else(|| {
                                JsErr::Throw(Value::String(String::from(
                                    "TypeError: super used outside a derived constructor",
                                )))
                            })?;
                            let method = self.get_member(&parent, "prototype")
                                .and_then(|proto| self.get_member(&proto, prop))?;
                            let arg_values = self.eval_args(args)?;
                            let this_val = self.get("this");
                            return self.call_value(&method, this_val, arg_values);
                        }
                    }
                }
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
                let arg_values = self.eval_args(args)?;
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
                // Stage 63 (spread): `...` elements expand an
                // iterable; anything else evaluates as before.
                let mut values = Vec::new();
                for e in elements {
                    if let Expr::Spread(inner) = e {
                        let v = self.eval_expr(inner)?;
                        values.extend(self.iterable_or_throw(&v)?);
                    } else {
                        values.push(self.eval_expr(e)?);
                    }
                }
                Ok(make_array(values))
            }
            Expr::Object(props) => {
                let obj = Arc::new(Mutex::new(JsObject::new()));
                for (key, val_expr) in props {
                    match val_expr {
                        // Stage 63 (spread): `{...src}` copies
                        // own enumerable properties (through the
                        // get trap for proxies); null / undefined
                        // contribute nothing.
                        Expr::Spread(inner) => {
                            let v = self.eval_expr(inner)?;
                            if matches!(v, Value::Null | Value::Undefined) {
                                continue;
                            }
                            for k in self.own_keys(&v)? {
                                let pv = self.get_member(&v, &k)?;
                                obj.lock().set(&k, pv);
                            }
                        }
                        // Stage 63 (spread): `{a = 1}` as a value
                        // is a TypeError — it is only valid as a
                        // destructuring target.
                        Expr::Assign { .. } => {
                            return Err(JsErr::Throw(Value::String(String::from(
                                "TypeError: Invalid shorthand property initializer",
                            ))));
                        }
                        _ => {
                            let val = self.eval_expr(val_expr)?;
                            // A method's `this` is the object being built:
                            // functions close over the defining scope, and
                            // method calls set "this" from the receiver, so
                            // no special-casing is needed here.
                            obj.lock().set(key, val);
                        }
                    }
                }
                Ok(Value::Object(obj))
            }
            Expr::Function { name, params, body, is_async, is_generator } => {
                let f = if *is_generator {
                    Function::user_gen(
                        name.clone().unwrap_or_default(),
                        params.clone(),
                        body.clone(),
                        self.current_scope(),
                    )
                } else if *is_async {
                    Function::user_async(
                        name.clone().unwrap_or_default(),
                        params.clone(),
                        body.clone(),
                        self.current_scope(),
                    )
                } else {
                    Function::user(
                        name.clone().unwrap_or_default(),
                        params.clone(),
                        body.clone(),
                        self.current_scope(),
                    )
                };
                Ok(Value::Function(Arc::new(f)))
            }
            Expr::Arrow { params, body, is_async, is_generator } => {
                // Arrows close over the defining scope (and inherit
                // its `this` via the scope chain — "this" is looked
                // up as an ordinary binding, which is how the
                // captured value reaches the body).
                let f = if *is_async {
                    Function::user_async(
                        String::new(),
                        params.clone(),
                        body.clone(),
                        self.current_scope(),
                    )
                } else {
                    Function::user(
                        String::new(),
                        params.clone(),
                        body.clone(),
                        self.current_scope(),
                    )
                };
                // Stage 63: arrows are never generators, but keep
                // the flag honest if one ever is parsed as such.
                let _ = is_generator;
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
                let arg_values = self.eval_args(args)?;
                self.eval_new(callee, arg_values)
            }
            Expr::Await(operand, id) => {
                if !self.in_async_fn {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "TypeError: await is only valid in async functions",
                    ))));
                }
                // Stage 63 (await): a settled slot resolves inline
                // — this is how a re-run statement passes awaits it
                // already completed. A rejection slot throws here,
                // so a try/catch around the await catches it.
                if let Some(slot) = self.await_slots.get(id) {
                    return match slot {
                        AwaitSlot::Fulfilled(v) => Ok(v.clone()),
                        AwaitSlot::Rejected(v) => Err(JsErr::Throw(v.clone())),
                    };
                }
                let v = self.eval_expr(operand)?;
                if let Some(inner) = self.promise_of(&v) {
                    let (state, val) = { let p = inner.lock(); (p.state, p.value.clone()) };
                    match state {
                        PromiseState::Fulfilled => Ok(val),
                        PromiseState::Rejected => Err(JsErr::Throw(val)),
                        PromiseState::Pending => {
                            // Stage 63 (await): an await that would
                            // suspend inside a loop is rejected —
                            // re-running the loop statement would
                            // restart it. A settled await inside a
                            // loop is fine (it resolves inline).
                            if self.loop_depth > 0 {
                                return Err(JsErr::Throw(Value::String(String::from(
                                    "TypeError: await inside a loop is not supported (re-running the loop would restart it)",
                                ))));
                            }
                            Err(JsErr::Await(*id, v))
                        }
                    }
                } else {
                    // Awaiting a non-promise yields the value.
                    Ok(v)
                }
            }
            Expr::Yield(operand) => {
                if self.gen_run.is_none() {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "TypeError: yield is only valid in generator functions",
                    ))));
                }
                let v = self.eval_expr(operand)?;
                self.gen_yield(v)
            }
            Expr::YieldStar(operand) => {
                if self.gen_run.is_none() {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "TypeError: yield is only valid in generator functions",
                    ))));
                }
                let v = self.eval_expr(operand)?;
                // Collect first (like for-of): the delegated
                // iterable may be the generator being run, and the
                // items are yielded one at a time below.
                let items = self.iterable_values(&v);
                for item in items {
                    self.gen_yield(item)?;
                }
                // `yield*` evaluates to the delegated iterator's
                // return value — not tracked; undefined here.
                Ok(Value::Undefined)
            }
            Expr::DynamicImport(spec_expr) => {
                let spec = self.eval_expr(spec_expr)?.to_string();
                // A load failure rejects the promise (it does not
                // throw synchronously out of the import() call).
                let (promise_val, inner) = self.new_promise();
                match self.load_module(&spec) {
                    Ok(rec) => {
                        let ns = Value::Object(rec.lock().namespace.clone());
                        self.settle_promise(&inner, PromiseState::Fulfilled, ns);
                    }
                    Err(JsErr::Throw(v)) => {
                        self.settle_promise(&inner, PromiseState::Rejected, v);
                    }
                    Err(JsErr::Browser(_)) => {
                        self.settle_promise(
                            &inner,
                            PromiseState::Rejected,
                            Value::String(String::from("Error: failed to load module")),
                        );
                    }
                    Err(_) => {
                        self.settle_promise(
                            &inner,
                            PromiseState::Rejected,
                            Value::String(String::from("Error: failed to load module")),
                        );
                    }
                }
                Ok(promise_val)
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
                // Stage 63 (Proxy): the has trap answers for
                // proxies; otherwise the target is asked.
                let key = left.to_string();
                Ok(Value::Boolean(self.has_property(&right, &key)?))
            }
            "instanceof" => Ok(Value::Boolean(self.instanceof(&left, &right)?)),
            _ => Ok(Value::Undefined),
        }
    }

    fn instanceof(&mut self, value: &Value, ctor: &Value) -> Result<bool, JsErr> {
        // Stage 61 (classes): walk the value's prototype chain
        // against the constructor's prototype object — this is the
        // real check, and it covers derived classes too. Stage 63
        // (Proxy): a proxy's chain starts at its getPrototypeOf
        // trap result.
        if let Value::Function(f) = ctor {
            if let Value::Object(o) = value {
                let target = f.prototype.clone();
                let mut cur = if let Some(p) = value_proxy(value) {
                    self.proxy_proto(&p)?
                } else {
                    o.lock().proto.clone()
                };
                while let Some(pp) = cur {
                    if Arc::ptr_eq(&pp, &target) {
                        return Ok(true);
                    }
                    cur = pp.lock().proto.clone();
                }
            }
        }
        let name = match ctor {
            Value::Function(f) => f.name.clone(),
            Value::Object(o) => match o.lock().get("name") {
                Value::String(s) => s,
                _ => return Ok(false),
            },
            _ => return Ok(false),
        };
        Ok(match (name.as_str(), value) {
            ("Array", Value::Array(_)) => true,
            ("String", Value::String(_)) => true,
            ("Number", Value::Number(_)) => true,
            ("Boolean", Value::Boolean(_)) => true,
            ("Object", Value::Object(_)) => true,
            ("Function", Value::Function(_)) => true,
            ("Promise", Value::Object(o)) => o.lock().promise.is_some(),
            ("Map", Value::Object(o)) => o.lock().map.is_some(),
            ("Set", Value::Object(o)) => o.lock().set.is_some(),
            ("RegExp", Value::Object(o)) => o.lock().regex.is_some(),
            (_, Value::Object(o)) => o.lock().ctor.as_deref() == Some(name.as_str()),
            _ => false,
        })
    }

    /// Call a value as a function, with `this`.
    fn call_value(&mut self, func_val: &Value, this_val: Value, args: Vec<Value>) -> Result<Value, JsErr> {
        match func_val {
            Value::Function(f) => {
                // Stage 63 (Proxy): a proxy-wrapped function calls
                // via its apply trap (target, thisArg, argsArray);
                // without one it calls the target.
                if let Some(p) = f.proxy.clone() {
                    if let Some(v) = self.call_trap(&p, "apply", vec![this_val.clone(), make_array(args.clone())])? {
                        return Ok(v);
                    }
                    return self.call_value(&p.target, this_val, args);
                }
                self.call_function(f, this_val, args)
            }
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
        // Stage 63 (generators): calling a `function*` returns a
        // generator object at once; the body runs (and re-runs) in
        // the generator driver, not here.
        if func.is_generator {
            return Ok(make_generator(func.clone(), this_val, args));
        }
        // A synchronous or async function called from a generator
        // body does not inherit `yield` legality: save and clear
        // the generator run, restoring it on every exit below.
        let prev_gen = self.gen_run.take();
        self.depth += 1;
        let parent = func.captured.clone().unwrap_or_else(|| self.global.clone());
        let call_scope = Scope::new(Some(parent));
        call_scope.vars.lock().insert(String::from("this"), this_val);
        call_scope
            .vars
            .lock()
            .insert(String::from("arguments"), make_array(args.clone()));
        self.scopes.push(call_scope.clone());
        // Stage 63 (spread): bind parameters (patterns, defaults,
        // rest). The call scope is already current, so a default
        // expression evaluates with earlier parameters visible.
        if let Err(e) = self.bind_params(&func.params, &args) {
            self.scopes.pop();
            self.depth -= 1;
            self.gen_run = prev_gen;
            return Err(e);
        }
        // Stage 61 (classes): `super(...)` / `super.m()` inside
        // this function resolve to the function's parent ctor.
        if let Some(parent) = &func.parent_ctor {
            self.super_stack.push(parent.clone());
        }
        // Stage 61: async functions return a promise at once; the
        // body runs in run_async_body, which may suspend on `await`
        // and resume from a microtask.
        if func.is_async {
            let (promise_val, async_promise) = self.new_promise();
            let body = func.body.clone();
            self.run_async_body(func, call_scope, &body, &async_promise, BTreeMap::new());
            if func.parent_ctor.is_some() {
                self.super_stack.pop();
            }
            self.depth -= 1;
            self.gen_run = prev_gen;
            return Ok(promise_val);
        }
        // A synchronous function called from an async body does not
        // inherit `await` legality: save and clear the flag.
        let prev_async = self.in_async_fn;
        self.in_async_fn = false;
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
                // Stage 63: a `return()` unwinding through this
                // function (only reachable when it was called from
                // a generator body — the flag is cleared above, so
                // this is defensive) propagates as an error.
                Flow::GenReturn(v) => {
                    flow = Flow::GenReturn(v);
                    break;
                }
                // break/continue at function top level: stop.
                Flow::Break | Flow::Continue => break,
            }
        }
        self.scopes.pop();
        if func.parent_ctor.is_some() {
            self.super_stack.pop();
        }
        self.depth -= 1;
        self.in_async_fn = prev_async;
        self.gen_run = prev_gen;
        match flow {
            Flow::Throw(v) => Err(JsErr::Throw(v)),
            Flow::GenReturn(v) => Err(JsErr::GenReturn(v)),
            _ => Ok(result),
        }
    }

    /// `new Callee(args)`.
    /// Stage 61 (classes): build the constructor function for a
    /// class declaration / expression. `base` is the evaluated
    /// `extends` value (a constructor function), if any.
    fn eval_class(&mut self, name: String, base: Option<Value>, def: &ClassDef) -> Result<Value, JsErr> {
        // Instance fields become `this.name = <init>;` statements
        // at the start of the constructor body, after a leading
        // `super(...)` call if there is one (fields initialize
        // after super returns, per the language).
        let mut ctor_body: Vec<Statement> = Vec::new();
        let mut field_stmts: Vec<Statement> = Vec::new();
        for (fname, init, is_static, _is_private) in &def.fields {
            if *is_static {
                continue;
            }
            let expr = match init {
                Some(e) => e.clone(),
                None => Expr::Undefined,
            };
            // Plain  parses to op: None (see parse_assignment).
            field_stmts.push(Statement::Expr(Expr::Assign {
                target: Box::new(Expr::Member(Box::new(Expr::This), fname.clone())),
                op: None,
                value: Box::new(expr),
            }));
        }
        let (ctor_params, mut ctor_stmts) = match &def.ctor {
            Some((params, body)) => (params.clone(), body.clone()),
            None => {
                // Default constructor: a derived class calls
                // `super()` with no arguments.
                let body = if base.is_some() {
                    vec![Statement::Expr(Expr::Call(
                        Box::new(Expr::Identifier(String::from("super"))),
                        Vec::new(),
                    ))]
                } else {
                    Vec::new()
                };
                (Vec::new(), body)
            }
        };
        if !ctor_stmts.is_empty() {
            if let Statement::Expr(Expr::Call(callee, _)) = &ctor_stmts[0] {
                if matches!(callee.as_ref(), Expr::Identifier(n) if n == "super") {
                    ctor_body.push(ctor_stmts.remove(0));
                }
            }
        }
        ctor_body.extend(field_stmts);
        ctor_body.extend(ctor_stmts);

        let captured = self.current_scope();
        let mut ctor_fn = Function::user(name.clone(), ctor_params, ctor_body, captured.clone());
        ctor_fn.parent_ctor = base.clone();
        // Stage 63 (private fields): the constructor installs
        // these instance private fields (as Undefined) on every
        // new instance, before the body runs. Base-class fields
        // come first: the base constructor runs via super(), not
        // through construct_function, so it cannot install them
        // itself — the derived constructor installs the whole
        // chain (a base's list already includes its own base's).
        let mut all_private_fields: Vec<String> = Vec::new();
        if let Some(Value::Function(base_fn)) = &base {
            all_private_fields.extend(base_fn.private_fields.iter().cloned());
        }
        all_private_fields.extend(
            def.fields
                .iter()
                .filter(|(_, _, is_static, is_private)| !*is_static && *is_private)
                .map(|(fname, _, _, _)| fname.clone()),
        );
        ctor_fn.private_fields = all_private_fields;
        let ctor = Arc::new(ctor_fn);

        // Prototype: methods + accessors live here; a derived
        // class's prototype chains to the base's prototype.
        let proto = ctor.prototype.clone();
        if let Some(Value::Function(base_fn)) = &base {
            proto.lock().proto = Some(base_fn.prototype.clone());
        }
        {
            let mut p = proto.lock();
            p.properties.insert(
                String::from("constructor"),
                Value::Function(ctor.clone()),
            );
        }
        for method in &def.methods {
            let captured = captured.clone();
            let mut f = if method.is_generator {
                Function::user_gen(method.name.clone(), method.params.clone(), method.body.clone(), captured)
            } else if method.is_async {
                Function::user_async(method.name.clone(), method.params.clone(), method.body.clone(), captured)
            } else {
                Function::user(method.name.clone(), method.params.clone(), method.body.clone(), captured)
            };
            // Stage 61: `super.m()` inside a method resolves to
            // the class's base constructor.
            f.parent_ctor = base.clone();
            let fv = Value::Function(Arc::new(f));
            match method.kind {
                MethodKind::Static => {
                    // Stage 63 (private fields): a static private
                    // method lives in the constructor's props
                    // under its `"#name"` key, like a static
                    // private field.
                    ctor.props.lock().insert(method.name.clone(), fv);
                }
                MethodKind::Getter => {
                    proto.lock().getters.insert(method.name.clone(), fv);
                }
                MethodKind::Setter => {
                    proto.lock().setters.insert(method.name.clone(), fv);
                }
                MethodKind::Method => {
                    // Stage 63 (private fields): a private method
                    // lives in the prototype's private_methods
                    // map, not in properties — it is invisible
                    // to Object.keys and only reachable through
                    // the brand check.
                    if method.is_private {
                        proto.lock().private_methods.insert(method.name.clone(), fv);
                    } else {
                        proto.lock().properties.insert(method.name.clone(), fv);
                    }
                }
            }
        }
        // Static fields: evaluated now, assigned to the constructor.
        for (fname, init, is_static, _is_private) in &def.fields {
            if !*is_static {
                continue;
            }
            let v = match init {
                Some(e) => self.eval_expr(e)?,
                None => Value::Undefined,
            };
            ctor.props.lock().insert(fname.clone(), v);
        }
        Ok(Value::Function(ctor))
    }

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
                "Map" => {
                    // Stage 61: `new Map([[k, v], ...])`.
                    let (map_val, map) = self.new_map();
                    if let Some(Value::Array(items)) = args.first() {
                        for pair in items.lock().clone() {
                            if let Value::Array(kv) = pair {
                                let kv = kv.lock().clone();
                                if kv.len() >= 2 {
                                    self.map_set(&map, kv[0].clone(), kv[1].clone());
                                }
                            }
                        }
                    }
                    return Ok(map_val);
                }
                "Set" => {
                    // Stage 61: `new Set([v, ...])`.
                    let (set_val, set) = self.new_set();
                    if let Some(Value::Array(items)) = args.first() {
                        for item in items.lock().clone() {
                            self.set_add(&set, item);
                        }
                    }
                    return Ok(set_val);
                }
                "RegExp" => {
                    // Stage 61: `new RegExp(pattern, flags)` —
                    // pattern may be a string or another RegExp.
                    let pat = args.first().cloned().unwrap_or(Value::String(String::new()));
                    let flags = args.get(1).map(|v| v.to_string());
                    return self.make_regexp_value(pat, flags);
                }
                "URL" => {
                    // Stage 70: new URL(url[, base]) — relative
                    // resolution is simple joining for path-only.
                    let url = arg_str(&args, 0);
                    let full = if url.contains("://") {
                        url
                    } else if let Some(base) = args.get(1) {
                        let b = base.to_string();
                        match parse_url_parts(&b) {
                            Some(p) => alloc::format!("{}://{}{}{}",
                                p.scheme, p.host,
                                if url.starts_with('/') { String::new() }
                                else { p.pathname.rsplit('/').skip(1).collect::<Vec<_>>().join("/") },
                                url),
                            None => url,
                        }
                    } else if !self.base_url.is_empty() && url.starts_with('/') {
                        match parse_url_parts(&self.base_url.clone()) {
                            Some(p) => alloc::format!("{}://{}{}", p.scheme, p.host, url),
                            None => url,
                        }
                    } else {
                        url
                    };
                    return Ok(url_object(&full));
                }
                "URLSearchParams" => {
                    return Ok(search_params_object(&arg_str(&args, 0)));
                }
                "TextEncoder" => {
                    return Ok(make_object(vec![
                        (String::from("encoding"), Value::String(String::from("utf-8"))),
                        (String::from("encode"), native_fn("encode", 0, native_text_codec)),
                    ]));
                }
                "TextDecoder" => {
                    return Ok(make_object(vec![
                        (String::from("encoding"), Value::String(String::from("utf-8"))),
                        (String::from("decode"), native_fn("decode", 1, native_text_codec)),
                    ]));
                }
                "XMLHttpRequest" => {
                    // Stage 61: `new XMLHttpRequest()`.
                    return Ok(self.new_xhr());
                }
                "Symbol" => {
                    // `new Symbol()` throws in real JS.
                    return Err(JsErr::Throw(Value::String(String::from(
                        "TypeError: Symbol is not a constructor",
                    ))));
                }
                "Proxy" => {
                    // Stage 63 (Proxy): `new Proxy(target,
                    // handler)` — the target must be an object or
                    // function, the handler an object.
                    let target = args.first().cloned().unwrap_or(Value::Undefined);
                    let handler = args.get(1).cloned().unwrap_or(Value::Undefined);
                    return self.make_proxy(target, handler);
                }
                "Promise" => {
                    // Stage 61: `new Promise(executor)` — the
                    // executor runs synchronously with resolve /
                    // reject bound to the new promise; a throw in
                    // it rejects the promise.
                    let (promise_val, inner) = self.new_promise();
                    let (resolve, reject) = self.promise_resolvers(&inner);
                    if let Some(exec) = args.first() {
                        match self.call_value(exec, Value::Undefined, vec![resolve, reject]) {
                            Ok(_) => {}
                            Err(JsErr::Throw(v)) => {
                                self.settle_promise(&inner, PromiseState::Rejected, v);
                            }
                            Err(_) => {
                                self.settle_promise(&inner, PromiseState::Rejected, Value::String(String::from("Error: Promise executor failed")));
                            }
                        }
                    }
                    return Ok(promise_val);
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
        // (Proxy-wrapped functions construct via their construct
        // trap — see construct_value.)
        let func_val = self.eval_expr(callee)?;
        if let Value::Function(_) = &func_val {
            return self.construct_value(&func_val, args);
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

/// Stage 63 (generators): the driver that replays a generator
/// body, plus the `yield` primitive and the iterable helper
/// shared by `yield*` and `for-of`.
impl JsContext {
    /// Evaluate one `yield` point during a generator replay:
    /// resolve it from the slots when already consumed, suspend
    /// (JsErr::Yield) when it is the next unconsumed one.
    fn gen_yield(&mut self, value: Value) -> Result<Value, JsErr> {
        let Some(run) = self.gen_run.as_mut() else {
            return Err(JsErr::Throw(Value::String(String::from(
                "TypeError: yield is only valid in generator functions",
            ))));
        };
        let ord = run.count;
        run.count += 1;
        if ord < run.slots.len() {
            match run.slots[ord].clone() {
                GenSlot::Sent(v) => Ok(v),
                GenSlot::Thrown(v) => Err(JsErr::Throw(v)),
                GenSlot::Return(v) => Err(JsErr::GenReturn(v)),
            }
        } else if ord == run.slots.len() {
            Err(JsErr::Yield(value))
        } else {
            Err(JsErr::Browser(BrowserError::JsError))
        }
    }

    /// Collect the items of an iterable value (array, string,
    /// Map, Set, iterator, generator — drained). Anything else
    /// yields no items (a `for-of` over it iterates zero times,
    /// matching the current engine behaviour for non-iterables).
    pub fn iterable_values(&mut self, v: &Value) -> Vec<Value> {
        match v {
            Value::Array(a) => a.lock().clone(),
            Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
            Value::Object(o) => {
                let borrowed = o.lock();
                if let Some(m) = &borrowed.map {
                    m.lock().entries.iter().map(|(k, val)| make_array(vec![k.clone(), val.clone()])).collect()
                } else if let Some(st) = &borrowed.set {
                    st.lock().items.clone()
                } else if let Some(it) = &borrowed.iter {
                    let mut it = it.lock();
                    let rest: Vec<Value> = it.items[it.pos..].to_vec();
                    it.pos = it.items.len();
                    rest
                } else if let Some(g) = &borrowed.generator {
                    let g = g.clone();
                    drop(borrowed);
                    // Drain the generator by calling next()
                    // until done. The first step carries no slot
                    // (nothing suspended yet); later steps resume
                    // past the suspended yield with undefined.
                    let mut out = Vec::new();
                    let mut first = true;
                    loop {
                        let slot = if first {
                            first = false;
                            None
                        } else {
                            Some(GenSlot::Sent(Value::Undefined))
                        };
                        match self.gen_step(&g, slot) {
                            Ok(result) => {
                                let done = matches!(self.get_member(&result, "done"), Ok(Value::Boolean(true)));
                                if done {
                                    break;
                                }
                                match self.get_member(&result, "value") {
                                    Ok(val) => out.push(val),
                                    Err(_) => break,
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    out
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// One step of a generator: append `slot` for the yield this
    /// call resumes past (None for the first `next()`), replay the
    /// body from the top, and return the `{value, done}` result
    /// object — or Err(Throw) when the body threw uncaught (a
    /// `.throw()` the body did not catch propagates the same way).
    pub fn gen_step(&mut self, gen: &Arc<Mutex<GeneratorData>>, slot: Option<GenSlot>) -> Result<Value, JsErr> {
        let (func, this_val, args, slots) = {
            let mut g = gen.lock();
            if g.done {
                return Ok(gen_result(Value::Undefined, true));
            }
            if let Some(s) = slot {
                g.slots.push(s);
            }
            g.started = true;
            (g.func.clone(), g.this_val.clone(), g.args.clone(), g.slots.clone())
        };
        if self.depth >= 200 {
            gen.lock().done = true;
            return Err(JsErr::Browser(BrowserError::JsError));
        }
        // Replay in a fresh call scope, like call_function; the
        // generator's own run replaces any enclosing one (a
        // generator iterated from inside another generator), and
        // is restored afterwards.
        let prev_gen = self.gen_run.take();
        let prev_async = self.in_async_fn;
        self.in_async_fn = false;
        self.depth += 1;
        let parent = func.captured.clone().unwrap_or_else(|| self.global.clone());
        let call_scope = Scope::new(Some(parent));
        call_scope.vars.lock().insert(String::from("this"), this_val);
        call_scope.vars.lock().insert(String::from("arguments"), make_array(args.clone()));
        self.scopes.push(call_scope.clone());
        // Stage 63 (spread): bind parameters as in call_function.
        if let Err(e) = self.bind_params(&func.params, &args) {
            self.scopes.pop();
            self.gen_run = prev_gen;
            self.depth -= 1;
            self.in_async_fn = prev_async;
            return Err(e);
        }
        if let Some(parent_ctor) = &func.parent_ctor {
            self.super_stack.push(parent_ctor.clone());
        }
        self.gen_run = Some(GenRun { slots, count: 0 });
        let mut result = Value::Undefined;
        let mut flow = Flow::Normal(Value::Undefined);
        let mut suspended: Option<Value> = None;
        let mut hard_err: Option<JsErr> = None;
        for stmt in &func.body {
            match self.eval_statement(stmt) {
                Ok(Flow::Normal(_)) => {}
                Ok(Flow::Return(v)) => {
                    result = v;
                    flow = Flow::Normal(Value::Undefined);
                    break;
                }
                Ok(Flow::Throw(v)) => {
                    flow = Flow::Throw(v);
                    break;
                }
                Ok(Flow::GenReturn(v)) => {
                    flow = Flow::GenReturn(v);
                    break;
                }
                Ok(Flow::Break) | Ok(Flow::Continue) => break,
                Err(JsErr::Yield(v)) => {
                    suspended = Some(v);
                    break;
                }
                Err(JsErr::GenReturn(v)) => {
                    flow = Flow::GenReturn(v);
                    break;
                }
                Err(JsErr::Throw(v)) => {
                    flow = Flow::Throw(v);
                    break;
                }
                Err(e) => {
                    hard_err = Some(e);
                    break;
                }
            }
        }
        self.gen_run = prev_gen;
        self.scopes.pop();
        if func.parent_ctor.is_some() {
            self.super_stack.pop();
        }
        self.depth -= 1;
        self.in_async_fn = prev_async;
        if let Some(e) = hard_err {
            gen.lock().done = true;
            return Err(e);
        }
        if let Some(v) = suspended {
            return Ok(gen_result(v, false));
        }
        // The body finished: the generator is done.
        gen.lock().done = true;
        match flow {
            Flow::Throw(v) => Err(JsErr::Throw(v)),
            Flow::GenReturn(v) => Ok(gen_result(v, true)),
            _ => Ok(gen_result(result, true)),
        }
    }
}

/// Stage 63 (modules): loading, evaluating and recording exports.
impl JsContext {
    /// Record one export of the module `rec`, in its export map
    /// and on its namespace object.
    fn record_export(&mut self, rec: &Arc<Mutex<ModuleRecord>>, name: &str, value: Value) {
        let mut r = rec.lock();
        r.exports.insert(String::from(name), value.clone());
        r.namespace.lock().set(name, value);
    }

    /// Resolve `spec` against the current module's URL (or the
    /// page URL outside a module) and load that module — cached
    /// when already loaded, evaluated when new, and returned
    /// half-evaluated when it is the module currently loading
    /// (a circular import). A fetch failure or a non-2xx status
    /// is a thrown Error naming the specifier.
    pub fn load_module(&mut self, spec: &str) -> Result<Arc<Mutex<ModuleRecord>>, JsErr> {
        let base = match &self.current_module {
            Some(rec) => rec.lock().url.clone(),
            None => self.base_url.clone(),
        };
        let url = crate::browser::resolve_url(&base, spec);
        if let Some(rec) = self.modules.get(&url) {
            return Ok(rec.clone());
        }
        let resp = self.http_request(&url, "GET", &[], None).map_err(|_| {
            JsErr::Throw(Value::String(alloc::format!("Error: failed to load module {}", spec)))
        })?;
        if !(200..300).contains(&resp.status) {
            return Err(JsErr::Throw(Value::String(alloc::format!(
                "Error: failed to load module {} (HTTP {})",
                spec, resp.status
            ))));
        }
        self.run_module(&resp.body, &url)
    }

    /// Parse and evaluate module source as a module, in a fresh
    /// scope whose parent is the global scope, and return its
    /// record. The record is inserted before evaluation (so a
    /// circular import finds it half-evaluated) and marked
    /// Evaluated afterwards, even when the body threw — the error
    /// still propagates to the importer.
    pub fn run_module(&mut self, code: &[u8], url: &str) -> Result<Arc<Mutex<ModuleRecord>>, JsErr> {
        if let Some(rec) = self.modules.get(url) {
            return Ok(rec.clone());
        }
        let ns_obj = Arc::new(Mutex::new(JsObject::new()));
        let rec = Arc::new(Mutex::new(ModuleRecord {
            url: String::from(url),
            exports: BTreeMap::new(),
            namespace: ns_obj,
            state: ModuleState::Evaluating,
        }));
        self.modules.insert(String::from(url), rec.clone());
        let prev_module = self.current_module.replace(rec.clone());
        let scope = Scope::new(Some(self.global.clone()));
        self.scopes.push(scope);
        let mut tokenizer = Tokenizer::new(code);
        let tokens = tokenizer.tokenize();
        let mut parser = Parser::new_module(tokens);
        let parsed = parser.parse();
        let outcome = match parsed {
            Ok(stmts) => self.eval_statements(&stmts),
            Err(e) => Err(JsErr::Browser(e)),
        };
        self.scopes.pop();
        self.current_module = prev_module;
        rec.lock().state = ModuleState::Evaluated;
        match outcome {
            Ok(_) => Ok(rec),
            Err(e) => Err(e),
        }
    }

    /// Run a `<script type="module">` body: like `run`, but the
    /// script is a module (its own scope, `import` / `export`
    /// allowed, exports recorded under `url`). An uncaught JS
    /// exception is logged and reported, like `run`.
    pub fn run_as_module(&mut self, code: &[u8], url: &str) -> Result<(), BrowserError> {
        self.steps = 0;
        let outcome = match self.run_module(code, url) {
            Ok(_) => Ok(()),
            Err(JsErr::Throw(v)) => {
                self.log(&alloc::format!("Uncaught {}", v.to_string()));
                Err(BrowserError::JsError)
            }
            Err(JsErr::Await(..)) => {
                self.log("Uncaught TypeError: await is only valid in async functions");
                Err(BrowserError::JsError)
            }
            Err(JsErr::Yield(_)) | Err(JsErr::GenReturn(_)) => {
                self.log("Uncaught Error: generator suspension escaped its driver");
                Err(BrowserError::JsError)
            }
            Err(JsErr::Browser(e)) => Err(e),
        };
        self.drain_microtasks();
        outcome
    }
}

/// Stage 63 (Proxy / Reflect): the proxy of a value, if it is
/// one (an object or a function with proxy data).
fn value_proxy(v: &Value) -> Option<ProxyData> {
    match v {
        Value::Object(o) => o.lock().proxy.clone(),
        Value::Function(f) => f.proxy.clone(),
        _ => None,
    }
}

/// Stage 63 (Proxy / Reflect): trap lookup and dispatch, the
/// own-keys and prototype helpers, and proxy construction.
impl JsContext {
    /// Throw if this proxy was revoked (`Proxy.revocable`).
    fn check_revoked(p: &ProxyData) -> Result<(), JsErr> {
        if *p.revoked.lock() {
            return Err(JsErr::Throw(Value::String(String::from(
                "TypeError: Cannot perform operation on a proxy that has been revoked",
            ))));
        }
        Ok(())
    }

    /// The handler's trap named `name`, if present. A present but
    /// non-callable trap is a TypeError (as in V8). The lookup
    /// itself goes through get_member, so a proxy handler's own
    /// get trap runs for it.
    fn get_trap(&mut self, handler: &Value, name: &str) -> Result<Option<Value>, JsErr> {
        let trap = self.get_member(handler, name)?;
        if matches!(trap, Value::Undefined) {
            return Ok(None);
        }
        if !matches!(trap, Value::Function(_)) {
            return Err(JsErr::Throw(Value::String(alloc::format!(
                "TypeError: Proxy trap {} is not callable",
                name
            ))));
        }
        Ok(Some(trap))
    }

    /// Call the handler's trap named `name` with (target, ...args)
    /// and `this` = handler. Returns None when the handler has no
    /// such trap (the caller then forwards to the target).
    fn call_trap(&mut self, p: &ProxyData, name: &str, args: Vec<Value>) -> Result<Option<Value>, JsErr> {
        Self::check_revoked(p)?;
        let Some(trap) = self.get_trap(&p.handler, name)? else {
            return Ok(None);
        };
        let mut full = vec![p.target.clone()];
        full.extend(args);
        Ok(Some(self.call_value(&trap, p.handler.clone(), full)?))
    }

    /// The target's own keys (properties for objects, indices for
    /// arrays and strings). A proxy's keys come from its ownKeys
    /// trap when it has one.
    pub fn own_keys(&mut self, v: &Value) -> Result<Vec<String>, JsErr> {
        if let Some(p) = value_proxy(v) {
            return self.proxy_own_keys(&p);
        }
        Ok(match v {
            Value::Object(o) => o.lock().properties.keys().cloned().collect(),
            Value::Array(a) => (0..a.lock().len()).map(|i| alloc::format!("{}", i)).collect(),
            Value::String(s) => (0..s.chars().count()).map(|i| alloc::format!("{}", i)).collect(),
            _ => Vec::new(),
        })
    }

    /// ownKeys trap result (an array of key strings), or the
    /// target's own keys when there is no trap.
    fn proxy_own_keys(&mut self, p: &ProxyData) -> Result<Vec<String>, JsErr> {
        if let Some(v) = self.call_trap(p, "ownKeys", vec![])? {
            if let Value::Array(a) = v {
                return Ok(a.lock().iter().map(|e| e.to_string()).collect());
            }
            return Err(JsErr::Throw(Value::String(String::from(
                "TypeError: Proxy ownKeys trap must return an array",
            ))));
        }
        self.own_keys(&p.target)
    }

    /// The prototype a proxy exposes: its getPrototypeOf trap
    /// result (an object or null), or the target's prototype.
    fn proxy_proto(&mut self, p: &ProxyData) -> Result<Option<Arc<Mutex<JsObject>>>, JsErr> {
        if let Some(v) = self.call_trap(p, "getPrototypeOf", vec![])? {
            return match v {
                Value::Object(o) => Ok(Some(o)),
                Value::Null => Ok(None),
                _ => Err(JsErr::Throw(Value::String(String::from(
                    "TypeError: Proxy getPrototypeOf trap must return an object or null",
                )))),
            };
        }
        Ok(match &p.target {
            Value::Object(o) => o.lock().proto.clone(),
            Value::Function(f) => Some(f.prototype.clone()),
            _ => None,
        })
    }

    /// Whether `key` is a property of `obj`, through the has trap
    /// for proxies. (The `in` operator and Reflect.has share
    /// this; plain objects check own properties only, as the
    /// existing `in` arm did.)
    fn has_property(&mut self, obj: &Value, key: &str) -> Result<bool, JsErr> {
        // Stage 63 (private fields): a `"#name"` key is a brand
        // check, not an ordinary property lookup.
        if key.starts_with('#') {
            return self.has_private(obj, key);
        }
        if let Some(p) = value_proxy(obj) {
            if let Some(v) = self.call_trap(&p, "has", vec![Value::String(String::from(key))])? {
                return Ok(v.is_truthy());
            }
            return self.has_property(&p.target, key);
        }
        Ok(match obj {
            Value::Object(o) => o.lock().properties.contains_key(key),
            Value::Array(a) => {
                key == "length" || key.parse::<usize>().map(|i| i < a.lock().len()).unwrap_or(false)
            }
            _ => false,
        })
    }

    /// Stage 63 (private fields): the TypeError for a private
    /// access on an object that does not have the brand.
    fn private_brand_error(prop: &str) -> JsErr {
        JsErr::Throw(Value::String(alloc::format!(
            "TypeError: Cannot read private member {} from an object whose class did not declare it",
            prop
        )))
    }

    /// Stage 63 (private fields): read `obj.#name`. Own private
    /// fields first, then private accessors, then private methods
    /// up the prototype chain; a static private field / method is
    /// read from the constructor function's props. Anything else
    /// (including any proxy — a proxy never has the brand) is the
    /// brand-check TypeError.
    fn get_private(&mut self, obj: &Value, prop: &str, receiver: &Value) -> Result<Value, JsErr> {
        match obj {
            Value::Function(f) => {
                if let Some(v) = f.props.lock().get(prop).cloned() {
                    return Ok(v);
                }
                Err(Self::private_brand_error(prop))
            }
            Value::Object(o) => {
                if let Some(v) = o.lock().private_fields.get(prop).cloned() {
                    return Ok(v);
                }
                // The lock guard must be dropped before calling
                // user code (the codebase's own convention — see
                // the explicit drops in lookup_proto): the getter
                // body re-enters get_private, and this mutex is
                // not re-entrant.
                let getter = o.lock().getters.get(prop).cloned();
                if let Some(getter) = getter {
                    return self.call_value(&getter, receiver.clone(), vec![]);
                }
                let mut cur = o.lock().proto.clone();
                while let Some(p) = cur {
                    if let Some(v) = p.lock().private_methods.get(prop).cloned() {
                        return Ok(v);
                    }
                    let getter = p.lock().getters.get(prop).cloned();
                    if let Some(getter) = getter {
                        return self.call_value(&getter, receiver.clone(), vec![]);
                    }
                    cur = p.lock().proto.clone();
                }
                Err(Self::private_brand_error(prop))
            }
            _ => Err(Self::private_brand_error(prop)),
        }
    }

    /// Stage 63 (private fields): write `obj.#name = v`. An own
    /// private field (or a static private field on a constructor)
    /// is set; a private setter runs; anything else — including
    /// a private method, or an object without the brand — is the
    /// brand-check TypeError.
    fn set_private(&mut self, obj: &Value, prop: &str, value: Value) -> Result<(), JsErr> {
        match obj {
            Value::Function(f) => {
                if f.props.lock().contains_key(prop) {
                    f.props.lock().insert(String::from(prop), value);
                    Ok(())
                } else {
                    Err(Self::private_brand_error(prop))
                }
            }
            Value::Object(o) => {
                if o.lock().private_fields.contains_key(prop) {
                    o.lock().private_fields.insert(String::from(prop), value);
                    return Ok(());
                }
                // A private setter, own or up the prototype chain.
                let setter = {
                    let mut cur = Some(o.clone());
                    let mut found = None;
                    while let Some(p) = cur {
                        if let Some(setter) = p.lock().setters.get(prop).cloned() {
                            found = Some(setter);
                            break;
                        }
                        cur = p.lock().proto.clone();
                    }
                    found
                };
                if let Some(setter) = setter {
                    self.call_value(&setter, obj.clone(), vec![value])?;
                    return Ok(());
                }
                Err(Self::private_brand_error(prop))
            }
            _ => Err(Self::private_brand_error(prop)),
        }
    }

    /// Stage 63 (private fields): the brand check for `#name in
    /// obj` — true when the object has the private field, a
    /// private accessor, or a private method up its prototype
    /// chain (or a static private member on a constructor).
    fn has_private(&mut self, obj: &Value, prop: &str) -> Result<bool, JsErr> {
        match obj {
            Value::Function(f) => Ok(f.props.lock().contains_key(prop)),
            Value::Object(o) => {
                if o.lock().private_fields.contains_key(prop)
                    || o.lock().getters.contains_key(prop)
                    || o.lock().setters.contains_key(prop)
                {
                    return Ok(true);
                }
                let mut cur = o.lock().proto.clone();
                while let Some(p) = cur {
                    if p.lock().private_methods.contains_key(prop)
                        || p.lock().getters.contains_key(prop)
                        || p.lock().setters.contains_key(prop)
                    {
                        return Ok(true);
                    }
                    cur = p.lock().proto.clone();
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    /// Build a proxy for `target` with `handler`. The target must
    /// be an object, array or function; the handler must be an
    /// object. A function target yields a callable proxy function
    /// (apply / construct traps); anything else yields a proxy
    /// object.
    fn make_proxy(&mut self, target: Value, handler: Value) -> Result<Value, JsErr> {
        match &target {
            Value::Object(_) | Value::Array(_) | Value::Function(_) => {}
            _ => {
                return Err(JsErr::Throw(Value::String(String::from(
                    "TypeError: Proxy target must be an object",
                ))));
            }
        }
        if !matches!(handler, Value::Object(_)) {
            return Err(JsErr::Throw(Value::String(String::from(
                "TypeError: Proxy handler must be an object",
            ))));
        }
        let data = ProxyData::new(target.clone(), handler);
        Ok(match target {
            Value::Function(f) => Value::Function(Arc::new(f.as_proxy(data))),
            _ => {
                let o = Arc::new(Mutex::new(JsObject::new()));
                o.lock().proxy = Some(data);
                Value::Object(o)
            }
        })
    }

    /// Construct a function value (possibly a proxy): the
    /// construct trap runs first (target, argsArray, newTarget —
    /// the function value itself) and must return an object;
    /// without a trap the target — or the function itself —
    /// constructs as usual. Shared by eval_new and
    /// Reflect.construct.
    fn construct_value(&mut self, func_val: &Value, args: Vec<Value>) -> Result<Value, JsErr> {
        match func_val {
            Value::Function(f) => {
                if let Some(p) = f.proxy.clone() {
                    if let Some(v) = self.call_trap(&p, "construct", vec![make_array(args.clone()), func_val.clone()])? {
                        if matches!(v, Value::Object(_) | Value::Array(_) | Value::Function(_)) {
                            return Ok(v);
                        }
                        return Err(JsErr::Throw(Value::String(String::from(
                            "TypeError: Proxy construct trap must return an object",
                        ))));
                    }
                    return match &p.target {
                        Value::Function(tf) => self.construct_function(tf, args),
                        _ => Err(JsErr::Throw(Value::String(String::from(
                            "TypeError: proxy target is not a constructor",
                        )))),
                    };
                }
                self.construct_function(f, args)
            }
            _ => Err(JsErr::Throw(Value::String(alloc::format!(
                "TypeError: {} is not a constructor",
                func_val.type_of()
            )))),
        }
    }

    /// Construct a (non-proxy) function value: the shared body of
    /// eval_new's generic path and of a proxy construction with
    /// no construct trap. `new` on a generator throws.
    fn construct_function(&mut self, f: &Arc<Function>, args: Vec<Value>) -> Result<Value, JsErr> {
        if f.is_generator {
            return Err(JsErr::Throw(Value::String(String::from(
                "TypeError: generator function is not a constructor",
            ))));
        }
        let this_obj = Arc::new(Mutex::new(JsObject::new()));
        this_obj.lock().ctor = Some(f.name.clone());
        // Stage 61 (classes): instances link to the
        // constructor's prototype object.
        this_obj.lock().proto = Some(f.prototype.clone());
        // Stage 63 (private fields): install the class's
        // instance private fields as Undefined, before the
        // constructor body runs — the field-initializer
        // assignments then find them (brand check passes).
        for name in &f.private_fields {
            this_obj.lock().private_fields.insert(name.clone(), Value::Undefined);
        }
        let this_val = Value::Object(this_obj);
        // Stage 61 (classes): call_function pushes the parent
        // ctor onto super_stack, so `super(...)` works here.
        let ret = self.call_function(f, this_val.clone(), args)?;
        match ret {
            Value::Object(_) | Value::Array(_) | Value::Function(_) => Ok(ret),
            _ => Ok(this_val),
        }
    }
}

// ---------------------------------------------------------------------------
// Stage 63 (spread): spread / destructuring
// ---------------------------------------------------------------------------
impl JsContext {
    /// Values of an iterable, or a TypeError when the value is not
    /// iterable in this engine's sense (arrays, strings, Maps,
    /// Sets, iterators and generators; plain objects are not).
    fn iterable_or_throw(&mut self, value: &Value) -> Result<Vec<Value>, JsErr> {
        match value {
            Value::Array(_) | Value::String(_) => Ok(self.iterable_values(value)),
            Value::Object(o) => {
                let b = o.lock();
                if b.map.is_some() || b.set.is_some() || b.iter.is_some() || b.generator.is_some()
                {
                    drop(b);
                    Ok(self.iterable_values(value))
                } else {
                    Err(JsErr::Throw(Value::String(String::from(
                        "TypeError: value is not iterable",
                    ))))
                }
            }
            _ => Err(JsErr::Throw(Value::String(String::from(
                "TypeError: value is not iterable",
            )))),
        }
    }

    /// Bind a destructuring pattern to a value. `undefined`
    /// triggers a default; destructuring null / undefined throws
    /// (matching V8), as does binding an array pattern to a
    /// non-iterable.
    fn bind_pattern(&mut self, pat: &Pattern, value: &Value) -> Result<(), JsErr> {
        match pat {
            Pattern::Name(n) => {
                self.define(n, value.clone());
                Ok(())
            }
            Pattern::Object(entries) => {
                // Destructuring null / undefined throws — get_member
                // throws for those, and the Rest arm goes through
                // own_keys, which throws too.
                let mut bound_keys: Vec<String> = Vec::new();
                for (key, sub) in entries {
                    if let Pattern::Rest(inner) = sub {
                        // Rest property: an object of the properties
                        // not bound by earlier entries. It must be
                        // last (the parser enforces this).
                        let rest = self.rest_object(value, &bound_keys)?;
                        return self.bind_pattern(inner, &rest);
                    }
                    bound_keys.push(key.clone());
                    let v = self.get_member(value, key)?;
                    self.bind_pattern(sub, &v)?;
                }
                Ok(())
            }
            Pattern::Array(items) => {
                let vals = self.iterable_or_throw(value)?;
                let mut i = 0usize;
                for item in items {
                    match item {
                        Pattern::Hole => {
                            i += 1;
                        }
                        Pattern::Rest(inner) => {
                            let rest = if i <= vals.len() {
                                make_array(vals[i..].to_vec())
                            } else {
                                make_array(Vec::new())
                            };
                            self.bind_pattern(inner, &rest)?;
                            i = vals.len();
                        }
                        _ => {
                            let v = vals.get(i).cloned().unwrap_or(Value::Undefined);
                            self.bind_pattern(item, &v)?;
                            i += 1;
                        }
                    }
                }
                Ok(())
            }
            Pattern::Rest(inner) => {
                // Only reachable as a nested rest (the Object and
                // Array arms handle the top level); bind the value
                // itself.
                self.bind_pattern(inner, value)
            }
            Pattern::Default(inner, default) => {
                if matches!(value, Value::Undefined) {
                    let d = self.eval_expr(default)?;
                    self.bind_pattern(inner, &d)
                } else {
                    self.bind_pattern(inner, value)
                }
            }
            Pattern::Hole => Ok(()),
            Pattern::Target(expr) => {
                self.assign_to(expr, value.clone())?;
                Ok(())
            }
        }
    }

    /// An object holding the own enumerable properties of `value`
    /// except the keys in `except`. Used by the object rest
    /// pattern; reads go through the get trap for proxies.
    fn rest_object(&mut self, value: &Value, except: &[String]) -> Result<Value, JsErr> {
        let obj = Arc::new(Mutex::new(JsObject::new()));
        for k in self.own_keys(value)? {
            if except.iter().any(|e| e == &k) {
                continue;
            }
            let v = self.get_member(value, &k)?;
            obj.lock().set(&k, v);
        }
        Ok(Value::Object(obj))
    }

    /// Bind a function's parameter list to the call's arguments.
    /// A rest parameter gets the remaining arguments as an array;
    /// everything else binds positionally through `bind_pattern`
    /// (so defaults and nested patterns work the same as in a
    /// declaration).
    fn bind_params(&mut self, params: &[Pattern], args: &[Value]) -> Result<(), JsErr> {
        let mut i = 0usize;
        for pat in params {
            if let Pattern::Rest(inner) = pat {
                let rest = if i <= args.len() {
                    make_array(args[i..].to_vec())
                } else {
                    make_array(Vec::new())
                };
                self.bind_pattern(inner, &rest)?;
                i = args.len();
            } else {
                let v = args.get(i).cloned().unwrap_or(Value::Undefined);
                self.bind_pattern(pat, &v)?;
                i += 1;
            }
        }
        Ok(())
    }

    /// Evaluate a call / new argument list, expanding `...spread`
    /// elements.
    fn eval_args(&mut self, args: &[Expr]) -> Result<Vec<Value>, JsErr> {
        let mut values = Vec::new();
        for a in args {
            if let Expr::Spread(inner) = a {
                let v = self.eval_expr(inner)?;
                values.extend(self.iterable_or_throw(&v)?);
            } else {
                values.push(self.eval_expr(a)?);
            }
        }
        Ok(values)
    }
}

/// Names bound by a pattern (for `export` name collection).
/// Member / index targets bind no name.
fn pattern_names(pat: &Pattern, out: &mut Vec<String>) {
    match pat {
        Pattern::Name(n) => out.push(n.clone()),
        Pattern::Object(entries) => {
            for (_, sub) in entries {
                pattern_names(sub, out);
            }
        }
        Pattern::Array(items) => {
            for item in items {
                pattern_names(item, out);
            }
        }
        Pattern::Rest(inner) | Pattern::Default(inner, _) => pattern_names(inner, out),
        Pattern::Hole | Pattern::Target(_) => {}
    }
}

/// V8 `function.length`: the number of parameters before the
/// first one with a default or a rest parameter. Object and
/// array patterns count as one parameter each.
fn function_length(params: &[Pattern]) -> usize {
    let mut n = 0;
    for p in params {
        match p {
            Pattern::Default(..) | Pattern::Rest(..) => break,
            _ => n += 1,
        }
    }
    n
}

/// Convert a destructuring assignment target — an object or array
/// literal expression — into a `Pattern`. `Assign` nodes are
/// defaults (`{a = 1}` / `[x = 2]`), `Spread` nodes are rest,
/// and member / index targets become `Pattern::Target`.
fn pattern_from_expr(expr: &Expr) -> Result<Pattern, BrowserError> {
    match expr {
        Expr::Identifier(n) => Ok(Pattern::Name(n.clone())),
        Expr::Object(props) => {
            let mut entries = Vec::new();
            for (key, val) in props {
                match val {
                    Expr::Spread(inner) => {
                        entries.push((
                            String::new(),
                            Pattern::Rest(Box::new(pattern_from_expr(inner)?)),
                        ));
                    }
                    Expr::Assign {
                        op: None,
                        target,
                        value,
                    } => {
                        let sub = pattern_from_expr(target)?;
                        entries.push((
                            key.clone(),
                            Pattern::Default(Box::new(sub), Box::new(value.as_ref().clone())),
                        ));
                    }
                    _ => entries.push((key.clone(), pattern_from_expr(val)?)),
                }
            }
            Ok(Pattern::Object(entries))
        }
        Expr::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                match item {
                    Expr::Spread(inner) => {
                        out.push(Pattern::Rest(Box::new(pattern_from_expr(inner)?)));
                    }
                    Expr::Assign {
                        op: None,
                        target,
                        value,
                    } => {
                        let sub = pattern_from_expr(target)?;
                        out.push(Pattern::Default(Box::new(sub), Box::new(value.as_ref().clone())));
                    }
                    // A hole in an array literal is Undefined
                    // (and the identifier `undefined` parses to
                    // Undefined too — binding to it is a no-op in
                    // V8 as well, so treating it as a hole is
                    // harmless).
                    Expr::Undefined => out.push(Pattern::Hole),
                    _ => out.push(pattern_from_expr(item)?),
                }
            }
            Ok(Pattern::Array(out))
        }
        Expr::Member(_, _) | Expr::Index(_, _) => Ok(Pattern::Target(Box::new(expr.clone()))),
        _ => Err(BrowserError::JsError),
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
    /// Stage 61 (classes): walk the prototype chain for a data
    /// property or accessor. A getter found on a prototype is
    /// invoked with the original receiver — not the prototype —
    /// so `this` inside it is the instance.
    fn lookup_proto(&mut self, proto: &Arc<Mutex<JsObject>>, prop: &str, receiver: &Value) -> Result<Option<Value>, JsErr> {
        let mut cur = Some(proto.clone());
        while let Some(p) = cur {
            let borrowed = p.lock();
            if let Some(v) = borrowed.properties.get(prop).cloned() {
                return Ok(Some(v));
            }
            if let Some(getter) = borrowed.getters.get(prop).cloned() {
                drop(borrowed);
                return Ok(Some(self.call_value(&getter, receiver.clone(), vec![])?));
            }
            cur = borrowed.proto.clone();
        }
        Ok(None)
    }

    pub fn get_member(&mut self, obj: &Value, prop: &str) -> Result<Value, JsErr> {
        self.get_member_recv(obj, prop, obj)
    }

    /// Read `obj.prop` with an explicit receiver (Reflect.get):
    /// the receiver is what a getter runs with as `this`, and
    /// what a proxy's get trap receives. Plain get_member passes
    /// the object itself as the receiver.
    fn get_member_recv(&mut self, obj: &Value, prop: &str, receiver: &Value) -> Result<Value, JsErr> {
        if matches!(obj, Value::Null | Value::Undefined) {
            return Err(JsErr::Throw(Value::String(alloc::format!(
                "TypeError: Cannot read properties of {} (reading '{}')",
                obj.type_of(),
                prop
            ))));
        }
        // Stage 63 (private fields): `"#name"` properties go
        // through the brand check, never through a proxy trap
        // (a proxy never has the brand) or the ordinary
        // property lookup.
        if prop.starts_with('#') {
            return self.get_private(obj, prop, receiver);
        }
        // Stage 63 (Proxy): a proxy intercepts the read — its
        // get trap runs with (target, prop, receiver); without a
        // trap the read forwards to the target, keeping the same
        // receiver (so a getter on the target runs with it).
        if let Some(p) = value_proxy(obj) {
            if let Some(v) = self.call_trap(&p, "get", vec![Value::String(String::from(prop)), receiver.clone()])? {
                return Ok(v);
            }
            return self.get_member_recv(&p.target, prop, receiver);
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
                // Stage 61: Map / Set size, iterator next().
                {
                    let borrowed = o.lock();
                    if prop == "size" {
                        if let Some(m) = &borrowed.map {
                            return Ok(Value::Number(m.lock().entries.len() as f64));
                        }
                        if let Some(st) = &borrowed.set {
                            return Ok(Value::Number(st.lock().items.len() as f64));
                        }
                    }
                    if prop == "next" && borrowed.iter.is_some() {
                        return Ok(native_fn("next", 0, native_iterator_method));
                    }
                }
                // Stage 61 (regex): source / flags / lastIndex /
                // test / exec, synthesized from the compiled regex.
                {
                    let borrowed = o.lock();
                    if let Some(re) = &borrowed.regex {
                        let re = re.lock();
                        let c = &re.compiled;
                        return Ok(match prop {
                            "source" => Value::String(c.pattern.clone()),
                            "flags" => Value::String(c.flags_string()),
                            "global" => Value::Boolean(c.global),
                            "ignoreCase" => Value::Boolean(c.ignore_case),
                            "multiline" => Value::Boolean(c.multiline),
                            "dotAll" => Value::Boolean(c.dot_all),
                            "sticky" => Value::Boolean(c.sticky),
                            "lastIndex" => Value::Number(re.last_index as f64),
                            "test" => native_fn("test", 0, native_regexp_method),
                            "exec" => native_fn("exec", 1, native_regexp_method),
                            _ => Value::Undefined,
                        });
                    }
                }
                // Stage 61 (XHR): readyState / status / statusText /
                // responseText / response, synthesized from XHR state.
                // Handlers (onreadystatechange etc.) are plain stored
                // properties, set by assignment.
                {
                    let borrowed = o.lock();
                    if let Some(x) = &borrowed.xhr {
                        let x = x.lock();
                        return Ok(match prop {
                            "readyState" => Value::Number(x.ready_state as f64),
                            "status" => Value::Number(x.status as f64),
                            "statusText" => Value::String(x.status_text.clone()),
                            "responseText" => Value::String(x.response_text.clone()),
                            "response" => {
                                // Only text responses are supported;
                                // responseType is a stored property.
                                let rt = borrowed.properties.get("responseType").cloned().unwrap_or(Value::String(String::new()));
                                if matches!(rt, Value::String(ref s) if s.is_empty() || s == "text") {
                                    Value::String(x.response_text.clone())
                                } else {
                                    Value::Null
                                }
                            }
                            _ => Value::Undefined,
                        });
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
                // Stage 61 (classes): accessors, then the prototype
                // chain (methods live on the prototype object).
                {
                    let borrowed = o.lock();
                    if let Some(getter) = borrowed.getters.get(prop).cloned() {
                        drop(borrowed);
                        return self.call_value(&getter, receiver.clone(), vec![]);
                    }
                    if let Some(proto) = borrowed.proto.clone() {
                        drop(borrowed);
                        if let Some(v) = self.lookup_proto(&proto, prop, receiver)? {
                            return Ok(v);
                        }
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
            // Stage 61: Symbol methods / description.
            Value::Symbol(desc, _) => match prop {
                "description" => Ok(Value::String(desc.clone())),
                "toString" => Ok(native_fn("toString", 0, native_symbol_method)),
                "valueOf" => Ok(native_fn("valueOf", 1, native_symbol_method)),
                _ => Ok(Value::Undefined),
            },
            Value::Function(f) => match prop {
                // Stage 63 (spread): V8 `function.length` counts
                // parameters before the first default or rest
                // parameter (patterns count as one each).
                "length" => Ok(Value::Number(function_length(&f.params) as f64)),
                "name" => Ok(Value::String(f.name.clone())),
                // Stage 61 (classes): statics live in props;
                // `prototype` is the prototype object.
                "prototype" => Ok(Value::Object(f.prototype.clone())),
                _ if f.props.lock().contains_key(prop) => {
                    Ok(f.props.lock().get(prop).cloned().unwrap_or(Value::Undefined))
                }
                "call" => Ok(native_fn("call", 0, native_function_method)),
                "apply" => Ok(native_fn("apply", 1, native_function_method)),
                // Stage 61: Symbol.iterator / Symbol.for / keyFor
                // (the Symbol function has no property bag, so these
                // are synthesized here).
                "iterator" if f.name == "Symbol" => Ok(Value::Symbol(String::from("Symbol.iterator"), 0)),
                "for" if f.name == "Symbol" => Ok(native_fn("for", 1, native_symbol)),
                "keyFor" if f.name == "Symbol" => Ok(native_fn("keyFor", 2, native_symbol)),
                _ => Ok(Value::Undefined),
            },
            _ => Ok(Value::Undefined),
        }
    }

    /// Set `obj.prop = value`.
    pub fn set_member(&mut self, obj: &Value, prop: &str, value: Value) -> Result<(), JsErr> {
        // Stage 63 (private fields): `"#name"` properties go
        // through the brand check, never through a proxy trap.
        if prop.starts_with('#') {
            return self.set_private(obj, prop, value);
        }
        // Stage 63 (Proxy): a proxy intercepts the write — its
        // set trap runs with (target, prop, value, receiver); a
        // trap returning false is a TypeError (strict-mode
        // semantics — this engine has no sloppy/strict split).
        // Without a trap the write forwards to the target.
        if let Some(p) = value_proxy(obj) {
            if let Some(v) = self.call_trap(&p, "set", vec![Value::String(String::from(prop)), value.clone(), obj.clone()])? {
                if !v.is_truthy() {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "TypeError: Proxy set trap returned false",
                    ))));
                }
                return Ok(());
            }
            return self.set_member(&p.target, prop, value);
        }
        match obj {
            Value::Function(f) => {
                // Stage 61 (classes): `Ctor.staticField = v`.
                f.props.lock().insert(String::from(prop), value);
                Ok(())
            }
            Value::Object(o) => {
                // Stage 61 (regex): `lastIndex` is writable.
                if prop == "lastIndex" {
                    if let Some(re) = &o.lock().regex {
                        let n = value.to_number();
                        re.lock().last_index = if n.is_nan() || n <= 0.0 {
                            0
                        } else {
                            n as usize
                        };
                        return Ok(());
                    }
                }
                // Stage 61 (classes): `set x(v)` runs first — the
                // setter may live on the object or anywhere up its
                // prototype chain (accessors live on prototypes).
                let setter = {
                    let mut cur = Some(o.clone());
                    let mut found = None;
                    while let Some(p) = cur {
                        if let Some(setter) = p.lock().setters.get(prop).cloned() {
                            found = Some(setter);
                            break;
                        }
                        cur = p.lock().proto.clone();
                    }
                    found
                };
                if let Some(setter) = setter {
                    self.call_value(&setter, obj.clone(), vec![value])?;
                    return Ok(());
                }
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
                    // Stage 72: document.cookie = "n=v; Path=/"
                    // sets one cookie in the shared jar; it must
                    // not fall through to a stored property, which
                    // would shadow the getter.
                    if prop == "cookie" {
                        crate::net::http::cookies::set_document_cookie(
                            &self.base_url.clone(),
                            &value.to_string(),
                        );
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

    /// Delete `obj.prop`. Returns false when a proxy's
    /// deleteProperty trap returns false (the `delete` operator
    /// turns that into a TypeError; Reflect.deleteProperty
    /// returns it). A trap that throws propagates the throw.
    fn delete_member(&mut self, obj: &Value, prop: &str) -> Result<bool, JsErr> {
        // Stage 63 (private fields): private members cannot be
        // deleted — the `delete` operator turns false into a
        // TypeError.
        if prop.starts_with('#') {
            return Ok(false);
        }
        // Stage 63 (Proxy): deleteProperty trap, else forward.
        if let Some(p) = value_proxy(obj) {
            if let Some(v) = self.call_trap(&p, "deleteProperty", vec![Value::String(String::from(prop))])? {
                return Ok(v.is_truthy());
            }
            return self.delete_member(&p.target, prop);
        }
        if let Value::Object(o) = obj {
            o.lock().properties.remove(prop);
        }
        Ok(true)
    }

    fn delete_index(&mut self, obj: &Value, idx: &Value) -> Result<bool, JsErr> {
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
                Ok(true)
            }
            Value::Object(_) => {
                let key = idx.to_string();
                self.delete_member(obj, &key)
            }
            _ => Ok(true),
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
            // Stage 72: <img> decoded size (0 until load_images
            // has run, which is after the page's scripts).
            "naturalWidth" => Ok(Some(Value::Number(
                self.with_element(path, |e| {
                    e.image.as_ref().map(|i| i.width as f64).unwrap_or(0.0)
                })
                .unwrap_or(0.0),
            ))),
            "naturalHeight" => Ok(Some(Value::Number(
                self.with_element(path, |e| {
                    e.image.as_ref().map(|i| i.height as f64).unwrap_or(0.0)
                })
                .unwrap_or(0.0),
            ))),
            "complete" => Ok(Some(Value::Boolean(
                self.with_element(path, |e| e.tag != "img" || e.image.is_some())
                    .unwrap_or(true),
            ))),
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
            // Stage 77: src/href reflect the attribute, so the
            // canonical JS image pattern (createElement('img'),
            // i.src = ..., appendChild) reaches load_new_images.
            "src" | "href" | "alt" | "title" => Ok(Some(Value::String(
                self.with_element(path, |e| e.get_attr(prop).unwrap_or("").to_string())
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
            "id" | "className" | "value" | "src" | "href" | "alt" | "title" => {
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
            // Stage 72: document.cookie reads the shared jar
            // (HttpOnly cookies hidden) for the page URL.
            "cookie" => Ok(Some(Value::String(
                crate::net::http::cookies::document_cookie(&self.base_url),
            ))),
            "getElementById" => Ok(Some(native_fn("getElementById", 0, native_dom_method))),
            "querySelector" => Ok(Some(native_fn("querySelector", 1, native_dom_method))),
            "querySelectorAll" => Ok(Some(native_fn("querySelectorAll", 2, native_dom_method))),
            "getElementsByTagName" => Ok(Some(native_fn("getElementsByTagName", 3, native_dom_method))),
            "getElementsByClassName" => Ok(Some(native_fn("getElementsByClassName", 4, native_dom_method))),
            "createElement" => Ok(Some(native_fn("createElement", 5, native_dom_method))),
            "write" => Ok(Some(native_fn("write", 20, native_dom_method))),
            "writeln" => Ok(Some(native_fn("writeln", 21, native_dom_method))),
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
            "setTimeout" => Some(native_fn("setTimeout", 8, native_global_fn)),
            "setInterval" => Some(native_fn("setInterval", 9, native_global_fn)),
            "clearTimeout" => Some(native_fn("clearTimeout", 10, native_global_fn)),
            "clearInterval" => Some(native_fn("clearInterval", 11, native_global_fn)),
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
        Value::Undefined | Value::Function(_) | Value::Symbol(_, _) => None,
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
fn native_object(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    match kind {
        0 | 1 | 2 => {
            let mut out = Vec::new();
            if value_proxy(&target).is_some() {
                // Stage 63 (Proxy): keys come from the ownKeys
                // trap; values go through the get trap.
                for k in ctx.own_keys(&target)? {
                    match kind {
                        0 => out.push(Value::String(k.clone())),
                        1 => out.push(ctx.get_member(&target, &k)?),
                        _ => out.push(make_array(vec![Value::String(k.clone()), ctx.get_member(&target, &k)?])),
                    }
                }
            } else if let Value::Object(o) = &target {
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
                    if value_proxy(src).is_some() {
                        // Stage 63 (Proxy): read the source
                        // through its traps.
                        for k in ctx.own_keys(src)? {
                            let v = ctx.get_member(src, &k)?;
                            ctx.set_member(&target, &k, v)?;
                        }
                    } else if let Value::Object(s) = src {
                        let props: Vec<(String, Value)> = s
                            .lock()
                            .properties
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        for (k, v) in props {
                            // A proxy target takes the write
                            // through its set trap.
                            if value_proxy(&target).is_some() {
                                ctx.set_member(&target, &k, v)?;
                            } else {
                                t.lock().set(&k, v);
                            }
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

/// Stage 63 (Proxy): the Proxy constructor (kind 0 — calling it
/// as a function throws; `new Proxy` is built in eval_new),
/// Proxy.revocable (kind 1) and the revoke function (kind 2).
fn native_proxy_ctor(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => Err(JsErr::Throw(Value::String(String::from(
            "TypeError: Proxy constructor requires 'new'",
        )))),
        1 => {
            // revocable(target, handler) -> {proxy, revoke}
            let target = args.first().cloned().unwrap_or(Value::Undefined);
            let handler = args.get(1).cloned().unwrap_or(Value::Undefined);
            let proxy = ctx.make_proxy(target, handler)?;
            let revoke = native_fn("revoke", 2, native_proxy_ctor);
            Ok(make_object(vec![
                (String::from("proxy"), proxy),
                (String::from("revoke"), revoke),
            ]))
        }
        _ => {
            // revoke() — flip the shared flag on the proxy held
            // under `this.proxy` (revocable's result object).
            if let Value::Object(o) = &this {
                let proxy_val = o.lock().get("proxy");
                if let Some(p) = value_proxy(&proxy_val) {
                    *p.revoked.lock() = true;
                }
            }
            Ok(Value::Undefined)
        }
    }
}

/// Stage 63 (Reflect): most methods need an object target.
fn reflect_target_ok(v: &Value) -> Result<(), JsErr> {
    match v {
        Value::Object(_) | Value::Array(_) | Value::Function(_) => Ok(()),
        _ => Err(JsErr::Throw(Value::String(String::from(
            "TypeError: Reflect target must be an object",
        )))),
    }
}

/// Stage 63 (Reflect): the descriptor for an own property of
/// `v` (or Undefined when it has none). Data descriptors only —
/// accessors are not modelled here.
fn reflect_describe_own(v: &Value, prop: &str) -> Value {
    let desc = |value: Value, enumerable: bool, configurable: bool| {
        make_object(vec![
            (String::from("value"), value),
            (String::from("writable"), Value::Boolean(true)),
            (String::from("enumerable"), Value::Boolean(enumerable)),
            (String::from("configurable"), Value::Boolean(configurable)),
        ])
    };
    match v {
        Value::Object(o) => {
            let o = o.lock();
            match o.properties.get(prop) {
                Some(val) => desc(val.clone(), true, true),
                None => Value::Undefined,
            }
        }
        Value::Array(a) => {
            if prop == "length" {
                return desc(Value::Number(a.lock().len() as f64), false, false);
            }
            match prop.parse::<usize>() {
                Ok(i) => {
                    let a = a.lock();
                    if i < a.len() {
                        desc(a[i].clone(), true, true)
                    } else {
                        Value::Undefined
                    }
                }
                Err(_) => Value::Undefined,
            }
        }
        _ => Value::Undefined,
    }
}

/// Stage 63 (Reflect): set the prototype of `v` to `proto`
/// (an object or null). Functions keep their prototype object.
fn reflect_set_proto(v: &Value, proto: &Value) -> bool {
    let new_proto = match proto {
        Value::Object(o) => Some(o.clone()),
        Value::Null => None,
        _ => return false,
    };
    match v {
        Value::Object(o) => {
            o.lock().proto = new_proto;
            true
        }
        _ => false,
    }
}

/// Stage 63 (Reflect): get / set / has / deleteProperty / apply /
/// construct / ownKeys / getOwnPropertyDescriptor / defineProperty /
/// getPrototypeOf / setPrototypeOf / isExtensible /
/// preventExtensions (kinds 0..12). Boolean traps follow the
/// Reflect convention (false is a returned false, not a throw);
/// a trap that itself throws propagates the throw. Extensibility
/// is not tracked: isExtensible always answers true and
/// preventExtensions is a no-op returning true.
fn native_reflect(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let prop = |i: usize| args.get(i).map(|v| v.to_string()).unwrap_or_default();
    match kind {
        0 => {
            // get(target, prop, receiver?)
            reflect_target_ok(&target)?;
            let receiver = args.get(2).cloned().unwrap_or_else(|| target.clone());
            ctx.get_member_recv(&target, &prop(1), &receiver)
        }
        1 => {
            // set(target, prop, value, receiver?)
            reflect_target_ok(&target)?;
            let value = args.get(2).cloned().unwrap_or(Value::Undefined);
            let receiver = args.get(3).cloned().unwrap_or_else(|| target.clone());
            if let Some(p) = value_proxy(&target) {
                if let Some(v) = ctx.call_trap(&p, "set", vec![Value::String(prop(1)), value.clone(), receiver])? {
                    return Ok(Value::Boolean(v.is_truthy()));
                }
                ctx.set_member(&p.target, &prop(1), value)?;
                return Ok(Value::Boolean(true));
            }
            ctx.set_member(&target, &prop(1), value)?;
            Ok(Value::Boolean(true))
        }
        2 => {
            // has(target, prop)
            reflect_target_ok(&target)?;
            Ok(Value::Boolean(ctx.has_property(&target, &prop(1))?))
        }
        3 => {
            // deleteProperty(target, prop)
            reflect_target_ok(&target)?;
            Ok(Value::Boolean(ctx.delete_member(&target, &prop(1))?))
        }
        4 => {
            // apply(fn, thisArg, argsArray)
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let call_args = match args.get(2) {
                Some(Value::Array(a)) => a.lock().clone(),
                _ => {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "TypeError: Reflect.apply arguments must be an array",
                    ))))
                }
            };
            ctx.call_value(&target, this_arg, call_args)
        }
        5 => {
            // construct(fn, argsArray, newTarget?) — newTarget is
            // accepted but the instance links to the target's
            // prototype (newTarget.prototype is not modelled).
            let call_args = match args.get(1) {
                Some(Value::Array(a)) => a.lock().clone(),
                _ => {
                    return Err(JsErr::Throw(Value::String(String::from(
                        "TypeError: Reflect.construct arguments must be an array",
                    ))))
                }
            };
            ctx.construct_value(&target, call_args)
        }
        6 => {
            // ownKeys(target)
            reflect_target_ok(&target)?;
            let keys = ctx.own_keys(&target)?;
            Ok(make_array(keys.into_iter().map(Value::String).collect()))
        }
        7 => {
            // getOwnPropertyDescriptor(target, prop)
            reflect_target_ok(&target)?;
            if let Some(p) = value_proxy(&target) {
                if let Some(v) = ctx.call_trap(&p, "getOwnPropertyDescriptor", vec![Value::String(prop(1))])? {
                    return Ok(v);
                }
                return Ok(reflect_describe_own(&p.target, &prop(1)));
            }
            Ok(reflect_describe_own(&target, &prop(1)))
        }
        8 => {
            // defineProperty(target, prop, descriptor)
            reflect_target_ok(&target)?;
            let desc = args.get(2).cloned().unwrap_or(Value::Undefined);
            if !matches!(desc, Value::Object(_)) {
                return Err(JsErr::Throw(Value::String(String::from(
                    "TypeError: Property description must be an object",
                ))));
            }
            if let Some(p) = value_proxy(&target) {
                if let Some(v) = ctx.call_trap(&p, "defineProperty", vec![Value::String(prop(1)), desc.clone()])? {
                    return Ok(Value::Boolean(v.is_truthy()));
                }
                let val = ctx.get_member(&desc, "value")?;
                if !matches!(val, Value::Undefined) {
                    ctx.set_member(&p.target, &prop(1), val)?;
                }
                return Ok(Value::Boolean(true));
            }
            let val = ctx.get_member(&desc, "value")?;
            if !matches!(val, Value::Undefined) {
                ctx.set_member(&target, &prop(1), val)?;
            }
            Ok(Value::Boolean(true))
        }
        9 => {
            // getPrototypeOf(target)
            reflect_target_ok(&target)?;
            if let Some(p) = value_proxy(&target) {
                return Ok(match ctx.proxy_proto(&p)? {
                    Some(o) => Value::Object(o),
                    None => Value::Null,
                });
            }
            Ok(match &target {
                Value::Object(o) => match o.lock().proto.clone() {
                    Some(p) => Value::Object(p),
                    None => Value::Null,
                },
                Value::Function(f) => Value::Object(f.prototype.clone()),
                _ => Value::Null,
            })
        }
        10 => {
            // setPrototypeOf(target, proto)
            reflect_target_ok(&target)?;
            let proto = args.get(1).cloned().unwrap_or(Value::Undefined);
            if let Some(p) = value_proxy(&target) {
                if let Some(v) = ctx.call_trap(&p, "setPrototypeOf", vec![proto.clone()])? {
                    return Ok(Value::Boolean(v.is_truthy()));
                }
                return Ok(Value::Boolean(reflect_set_proto(&p.target, &proto)));
            }
            Ok(Value::Boolean(reflect_set_proto(&target, &proto)))
        }
        11 => {
            // isExtensible — not tracked; always true.
            reflect_target_ok(&target)?;
            Ok(Value::Boolean(true))
        }
        _ => {
            // preventExtensions — no-op returning true.
            reflect_target_ok(&target)?;
            Ok(Value::Boolean(true))
        }
    }
}

/// Global functions: parseInt (0), parseFloat (1), isNaN (2),
/// isFinite (3), String (4), Number (5), Boolean (6).
fn native_global_fn(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        7 => {
            // Stage 61: queueMicrotask(fn) — runs after the current
            // script block, in order with promise reactions.
            if let Some(f) = args.first() {
                if matches!(f, Value::Function(_)) {
                    ctx.microtasks.push_back(Microtask::Call { func: f.clone(), args: Vec::new() });
                }
            }
            Ok(Value::Undefined)
        }
        8 | 9 => {
            // Stage 61: setTimeout(fn, ms, ...args) / setInterval.
            // A string first argument (code to eval) is not
            // supported — real pages almost never use it now.
            let Some(f) = args.first().cloned() else {
                return Ok(Value::Number(0.0));
            };
            if !matches!(f, Value::Function(_)) {
                ctx.log("setTimeout/setInterval with a string argument is not supported");
                return Ok(Value::Number(0.0));
            }
            let delay = args.get(1).map(|v| v.to_number()).unwrap_or(0.0);
            let delay = if delay.is_nan() || delay < 0.0 { 0.0 } else { delay };
            let id = ctx.next_timer_id;
            ctx.next_timer_id = ctx.next_timer_id.wrapping_add(1).max(1);
            ctx.timers.push(JsTimer {
                id,
                due_ms: crate::drivers::timer::ticks().saturating_add(delay as u64),
                interval_ms: if kind == 9 { Some(delay as u64) } else { None },
                func: f,
                args: args.get(2..).map(|a| a.to_vec()).unwrap_or_default(),
            });
            Ok(Value::Number(id as f64))
        }
        10 | 11 => {
            // Stage 61: clearTimeout(id) / clearInterval(id) — one
            // id space; either clears either kind of timer.
            let id = args.first().map(|v| v.to_number() as u32).unwrap_or(0);
            ctx.timers.retain(|t| t.id != id);
            Ok(Value::Undefined)
        }
        0 => Ok(Value::Number(parse_int_js(&arg_str(&args, 0), args.get(1).map(|v| v.to_number() as i32)))),
        1 => Ok(Value::Number(parse_float_js(&arg_str(&args, 0)))),
        2 => Ok(Value::Boolean(args.first().map(|v| v.to_number().is_nan()).unwrap_or(true))),
        3 => Ok(Value::Boolean(args.first().map(|v| v.to_number().is_finite()).unwrap_or(false))),
        4 => Ok(Value::String(args.first().map(|v| v.to_string()).unwrap_or_default())),
        5 => Ok(Value::Number(args.first().map(|v| v.to_number()).unwrap_or(0.0))),
        6 => Ok(Value::Boolean(args.first().map(|v| v.is_truthy()).unwrap_or(false))),
        12 => {
            // Stage 61 (fetch): fetch(url, options?) — a blocking
            // HTTP request (the kernel HTTP client is synchronous),
            // then the promise settles. options: { method, headers,
            // body }. https: goes through the TLS 1.3 handshake
            // (Stage 62); any transport failure rejects with
            // TypeError; HTTP error statuses still resolve, with
            // ok == false.
            let url = args.first().map(|v| v.to_string()).unwrap_or_default();
            let mut method = String::from("GET");
            let mut headers: Vec<(String, String)> = Vec::new();
            let mut body: Option<Vec<u8>> = None;
            if let Some(Value::Object(opts)) = args.get(1) {
                let m = ctx.get_member(&Value::Object(opts.clone()), "method").unwrap_or(Value::Undefined);
                if matches!(m, Value::String(_)) {
                    method = m.to_string();
                }
                let b = ctx.get_member(&Value::Object(opts.clone()), "body").unwrap_or(Value::Undefined);
                if matches!(b, Value::String(_)) {
                    body = Some(b.to_string().into_bytes());
                }
                let h = ctx.get_member(&Value::Object(opts.clone()), "headers").unwrap_or(Value::Undefined);
                if let Value::Object(hobj) = h {
                    for (k, v) in hobj.lock().properties.clone() {
                        headers.push((k, v.to_string()));
                    }
                }
            }
            let (promise_val, inner) = ctx.new_promise();
            match ctx.http_request(&url, &method, &headers, body) {
                Ok(resp) => {
                    let resp_val = ctx.make_response(
                        resp.status,
                        resp.status_text.clone(),
                        resp.headers.clone(),
                        resp.body.clone(),
                        crate::browser::resolve_url(&ctx.base_url, &url),
                    );
                    ctx.settle_promise(&inner, PromiseState::Fulfilled, resp_val);
                }
                Err(()) => {
                    ctx.settle_promise(
                        &inner,
                        PromiseState::Rejected,
                        Value::String(String::from("TypeError: Failed to fetch")),
                    );
                }
            }
            Ok(promise_val)
        }
        _ => Ok(Value::Undefined),
    }
}

/// Stage 61 — Promise instance methods: 0 then, 1 catch, 2 finally.
fn native_promise_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let Some(inner) = ctx.promise_of(&this) else {
        return Err(JsErr::Throw(Value::String(String::from("TypeError: Promise method called on a non-promise"))));
    };
    let _ = inner;
    match kind {
        0 => {
            let on_f = args.first().filter(|v| matches!(v, Value::Function(_))).cloned();
            let on_r = args.get(1).filter(|v| matches!(v, Value::Function(_))).cloned();
            Ok(ctx.then_internal(&this, on_f, on_r))
        }
        1 => {
            let on_r = args.first().filter(|v| matches!(v, Value::Function(_))).cloned();
            Ok(ctx.then_internal(&this, None, on_r))
        }
        2 => {
            let cb = args.first().filter(|v| matches!(v, Value::Function(_))).cloned();
            let (next_val, next) = ctx.new_promise();
            match cb {
                Some(cb) => {
                    let (state, v) = { let p = inner.lock(); (p.state, p.value.clone()) };
                    match state {
                        PromiseState::Pending => {
                            inner.lock().finallys.push((cb, next));
                        }
                        PromiseState::Fulfilled => {
                            ctx.microtasks.push_back(Microtask::Finally { callback: cb, is_reject: false, value: v, next });
                        }
                        PromiseState::Rejected => {
                            ctx.microtasks.push_back(Microtask::Finally { callback: cb, is_reject: true, value: v, next });
                        }
                    }
                }
                None => {
                    // No callback: propagate the settlement as-is.
                    let (state, v) = { let p = inner.lock(); (p.state, p.value.clone()) };
                    match state {
                        PromiseState::Pending => {
                            inner.lock().handlers.push(PromiseHandler { on_fulfilled: None, on_rejected: None, next: next.clone() });
                        }
                        PromiseState::Fulfilled => ctx.settle_promise(&next, PromiseState::Fulfilled, v),
                        PromiseState::Rejected => ctx.settle_promise(&next, PromiseState::Rejected, v),
                    }
                }
            }
            Ok(next_val)
        }
        _ => Ok(Value::Undefined),
    }
}

/// Stage 61 — Promise.all / allSettled helpers. `settled` is
/// true for allSettled (collect status objects, never reject).
impl JsContext {
    pub fn promise_all(&mut self, iterable: Value, settled: bool) -> Result<Value, JsErr> {
        let items: Vec<Value> = match &iterable {
            Value::Array(a) => a.lock().clone(),
            _ => return Err(JsErr::Throw(Value::String(String::from("TypeError: Promise.all argument must be an array")))),
        };
        let (out, out_inner) = self.new_promise();
        if items.is_empty() {
            self.settle_promise(&out_inner, PromiseState::Fulfilled, make_array(vec![]));
            return Ok(out);
        }
        let id = self.next_all_id;
        self.next_all_id = self.next_all_id.wrapping_add(1).max(1);
        let state = Arc::new(Mutex::new(AllState {
            results: vec![Value::Undefined; items.len()],
            remaining: items.len(),
            next: out_inner.clone(),
            settled,
        }));
        self.all_states.insert(id, state);
        for (i, item) in items.into_iter().enumerate() {
            let kind = (id << 16) | (i as u32 & 0xFFFF);
            if self.promise_of(&item).is_some() {
                let on_f = native_fn("all_fulfill", kind, native_all_fulfill);
                let on_r = native_fn("all_reject", kind, native_all_reject);
                let _ = self.then_internal(&item, Some(on_f), Some(on_r));
            } else {
                // Non-promise values count immediately; allSettled
                // records them as {status: "fulfilled", value}.
                let mut st = self.all_states.get(&id).unwrap().lock();
                st.results[i] = if st.settled {
                    make_object(vec![
                        (String::from("status"), Value::String(String::from("fulfilled"))),
                        (String::from("value"), item),
                    ])
                } else {
                    item
                };
                st.remaining -= 1;
                if st.remaining == 0 {
                    let results = st.results.clone();
                    let next = st.next.clone();
                    drop(st);
                    self.settle_promise(&next, PromiseState::Fulfilled, make_array(results));
                }
            }
        }
        Ok(out)
    }

    pub fn promise_race(&mut self, iterable: Value) -> Result<Value, JsErr> {
        let items: Vec<Value> = match &iterable {
            Value::Array(a) => a.lock().clone(),
            _ => return Err(JsErr::Throw(Value::String(String::from("TypeError: Promise.race argument must be an array")))),
        };
        let (out, out_inner) = self.new_promise();
        for item in items {
            if self.promise_of(&item).is_some() {
                // Bind the race promise's own resolve/reject: the
                // first settlement wins (settle is idempotent).
                let (resolve, reject) = self.promise_resolvers(&out_inner);
                let _ = self.then_internal(&item, Some(resolve), Some(reject));
            } else {
                // A non-promise value wins the race at once.
                self.settle_promise(&out_inner, PromiseState::Fulfilled, item);
                break;
            }
        }
        Ok(out)
    }

    pub fn promise_any(&mut self, iterable: Value) -> Result<Value, JsErr> {
        let items: Vec<Value> = match &iterable {
            Value::Array(a) => a.lock().clone(),
            _ => return Err(JsErr::Throw(Value::String(String::from("TypeError: Promise.any argument must be an array")))),
        };
        let (out, out_inner) = self.new_promise();
        if items.is_empty() {
            self.settle_promise(&out_inner, PromiseState::Rejected, Value::String(String::from("AggregateError: All promises were rejected")));
            return Ok(out);
        }
        let id = self.next_any_id;
        self.next_any_id = self.next_any_id.wrapping_add(1).max(1);
        let state = Arc::new(Mutex::new(AnyState { remaining: items.len(), next: out_inner.clone() }));
        self.any_states.insert(id, state);
        for item in items {
            if self.promise_of(&item).is_some() {
                let kind = id;
                let on_f = native_fn("any_fulfill", kind, native_any_fulfill);
                let on_r = native_fn("any_reject", kind, native_any_reject);
                let _ = self.then_internal(&item, Some(on_f), Some(on_r));
            } else {
                self.settle_promise(&out_inner, PromiseState::Fulfilled, item);
                break;
            }
        }
        Ok(out)
    }
}

/// Stage 61 — `Promise.all` / `allSettled` reaction handlers.
/// `kind` = all-id << 16 | index.
fn native_all_fulfill(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let id = kind >> 16;
    let idx = (kind & 0xFFFF) as usize;
    let Some(state) = ctx.all_states.get(&id).cloned() else {
        return Ok(Value::Undefined);
    };
    let v = args.first().cloned().unwrap_or(Value::Undefined);
    let mut st = state.lock();
    if idx < st.results.len() {
        st.results[idx] = if st.settled {
            make_object(vec![
                (String::from("status"), Value::String(String::from("fulfilled"))),
                (String::from("value"), v),
            ])
        } else {
            v
        };
    }
    st.remaining -= 1;
    if st.remaining == 0 {
        let results = st.results.clone();
        let next = st.next.clone();
        drop(st);
        ctx.settle_promise(&next, PromiseState::Fulfilled, make_array(results));
    }
    Ok(Value::Undefined)
}

fn native_all_reject(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let id = kind >> 16;
    let idx = (kind & 0xFFFF) as usize;
    let Some(state) = ctx.all_states.get(&id).cloned() else {
        return Ok(Value::Undefined);
    };
    let v = args.first().cloned().unwrap_or(Value::Undefined);
    let mut st = state.lock();
    if st.settled {
        // allSettled: record {status: "rejected", reason} and count down.
        let o = make_object(vec![
            (String::from("status"), Value::String(String::from("rejected"))),
            (String::from("reason"), v),
        ]);
        if idx < st.results.len() {
            st.results[idx] = o;
        }
        st.remaining -= 1;
        if st.remaining == 0 {
            let results = st.results.clone();
            let next = st.next.clone();
            drop(st);
            ctx.settle_promise(&next, PromiseState::Fulfilled, make_array(results));
        }
    } else {
        // all: the first rejection rejects the whole thing.
        let next = st.next.clone();
        drop(st);
        ctx.settle_promise(&next, PromiseState::Rejected, v);
    }
    Ok(Value::Undefined)
}

/// Stage 61 — `Promise.any` reaction handlers. `kind` = any-id.
fn native_any_fulfill(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let Some(state) = ctx.any_states.get(&kind).cloned() else {
        return Ok(Value::Undefined);
    };
    let v = args.first().cloned().unwrap_or(Value::Undefined);
    let next = state.lock().next.clone();
    ctx.settle_promise(&next, PromiseState::Fulfilled, v);
    Ok(Value::Undefined)
}

fn native_any_reject(ctx: &mut JsContext, kind: u32, _this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    let Some(state) = ctx.any_states.get(&kind).cloned() else {
        return Ok(Value::Undefined);
    };
    let mut st = state.lock();
    st.remaining -= 1;
    if st.remaining == 0 {
        let next = st.next.clone();
        drop(st);
        ctx.settle_promise(&next, PromiseState::Rejected, Value::String(String::from("AggregateError: All promises were rejected")));
    }
    Ok(Value::Undefined)
}

/// Stage 61 — Map / Set construction and helpers.
impl JsContext {
    pub fn new_map(&mut self) -> (Value, Arc<Mutex<MapData>>) {
        let data = Arc::new(Mutex::new(MapData { entries: Vec::new() }));
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().map = Some(data.clone());
        o.lock().set("get", native_fn("get", 0, native_map_method));
        o.lock().set("set", native_fn("set", 1, native_map_method));
        o.lock().set("has", native_fn("has", 2, native_map_method));
        o.lock().set("delete", native_fn("delete", 3, native_map_method));
        o.lock().set("clear", native_fn("clear", 4, native_map_method));
        o.lock().set("keys", native_fn("keys", 5, native_map_method));
        o.lock().set("values", native_fn("values", 6, native_map_method));
        o.lock().set("entries", native_fn("entries", 7, native_map_method));
        o.lock().set("forEach", native_fn("forEach", 8, native_map_method));
        (Value::Object(o), data)
    }

    pub fn new_set(&mut self) -> (Value, Arc<Mutex<SetData>>) {
        let data = Arc::new(Mutex::new(SetData { items: Vec::new() }));
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().set = Some(data.clone());
        o.lock().set("add", native_fn("add", 0, native_set_method));
        o.lock().set("has", native_fn("has", 1, native_set_method));
        o.lock().set("delete", native_fn("delete", 2, native_set_method));
        o.lock().set("clear", native_fn("clear", 3, native_set_method));
        o.lock().set("keys", native_fn("keys", 4, native_set_method));
        o.lock().set("values", native_fn("values", 5, native_set_method));
        o.lock().set("entries", native_fn("entries", 6, native_set_method));
        o.lock().set("forEach", native_fn("forEach", 7, native_set_method));
        (Value::Object(o), data)
    }

    pub fn map_set(&mut self, map: &Arc<Mutex<MapData>>, key: Value, value: Value) {
        let mut m = map.lock();
        if let Some(slot) = m.entries.iter_mut().find(|(k, _)| same_value_zero(k, &key)) {
            slot.1 = value;
        } else {
            m.entries.push((key, value));
        }
    }

    /// Stage 61 (regex): build a RegExp object from a pattern
    /// string and flags; a bad pattern throws a SyntaxError.
    pub fn make_regexp(&mut self, pattern: &str, flags: &str) -> Result<Value, JsErr> {
        match JsRegex::compile(pattern, flags) {
            Ok(compiled) => {
                let data = Arc::new(Mutex::new(RegExpData { compiled, last_index: 0 }));
                let o = Arc::new(Mutex::new(JsObject::new()));
                o.lock().regex = Some(data);
                Ok(Value::Object(o))
            }
            Err(()) => Err(JsErr::Throw(Value::String(String::from(
                "SyntaxError: Invalid regular expression",
            )))),
        }
    }

    /// Stage 61 (regex): `new RegExp(pattern, flags)` — the
    /// pattern may be a string or another RegExp (whose flags
    /// are inherited when no new flags are given).
    pub fn make_regexp_value(&mut self, pat: Value, flags: Option<String>) -> Result<Value, JsErr> {
        // If pat is a RegExp: no new flags → return it as-is;
        // new flags → recompile its pattern with them.
        let existing_pattern: Option<String> = match &pat {
            Value::Object(o) => o
                .lock()
                .regex
                .as_ref()
                .map(|re| re.lock().compiled.pattern.clone()),
            _ => None,
        };
        if let Some(pattern) = existing_pattern {
            if flags.is_none() {
                return Ok(pat);
            }
            return self.make_regexp(&pattern, &flags.unwrap_or_default());
        }
        self.make_regexp(&pat.to_string(), &flags.unwrap_or_default())
    }

    /// Stage 61 (regex): `re.exec(string)` — honours lastIndex
    /// for global / sticky regexes (advancing it on a match,
    /// resetting it to 0 on failure). Returns (start, end,
    /// groups) in char indices; groups[0] is the whole match.
    pub fn regexp_exec(
        &mut self,
        re: &Arc<Mutex<RegExpData>>,
        s: &str,
    ) -> Option<(usize, usize, Vec<Option<(usize, usize)>>)> {
        let from = {
            let r = re.lock();
            if r.compiled.global || r.compiled.sticky {
                r.last_index
            } else {
                0
            }
        };
        let m = {
            let r = re.lock();
            r.compiled.exec_from(s, from)
        };
        match m {
            Some(m) => {
                let mut r = re.lock();
                if r.compiled.global || r.compiled.sticky {
                    r.last_index = m.end;
                }
                Some((m.start, m.end, m.groups))
            }
            None => {
                let mut r = re.lock();
                if r.compiled.global || r.compiled.sticky {
                    r.last_index = 0;
                }
                None
            }
        }
    }

    /// Stage 61 (regex): an exec / match result as an array
    /// `[whole, group1, ...]` (unmatched groups are undefined).
    /// `index` / `input` are not attached — arrays here carry no
    /// extra properties.
    /// Stage 63 (regex): build an exec / match result object.
    /// It is a plain object (not an Array) with numeric
    /// properties `[whole, group1, ...]` (unmatched groups are
    /// undefined), `length`, `index` (the match's start in char
    /// indices), `input` (the searched string), and `groups` —
    /// an object of the named groups (unmatched named groups
    /// are undefined), or `undefined` when the pattern has no
    /// named groups. Deviation, documented: `Array.isArray` of
    /// an exec result is false in this engine, where V8 returns
    /// a real Array with those extra properties.
    pub fn regexp_result_array(
        &self,
        s: &str,
        m: (usize, usize, Vec<Option<(usize, usize)>>),
        group_names: &[Option<String>],
    ) -> Value {
        let chars: Vec<char> = s.chars().collect();
        let o = Arc::new(Mutex::new(JsObject::new()));
        let mut len = 0usize;
        o.lock().set("0", Value::String(chars[m.0..m.1].iter().collect()));
        len += 1;
        for g in m.2.iter().skip(1) {
            let v = match g {
                Some((a, b)) => Value::String(chars[*a..*b].iter().collect()),
                None => Value::Undefined,
            };
            o.lock().set(&len.to_string(), v);
            len += 1;
        }
        o.lock().set("length", Value::Number(len as f64));
        o.lock().set("index", Value::Number(m.0 as f64));
        o.lock().set("input", Value::String(String::from(s)));
        if group_names.iter().any(|n| n.is_some()) {
            let go = Arc::new(Mutex::new(JsObject::new()));
            for (i, name) in group_names.iter().enumerate() {
                if let Some(n) = name {
                    // group_names is 0-based; group i + 1 sits
                    // at m.2[i + 1] (m.2[0] is the whole match).
                    let v = match m.2.get(i + 1).cloned().flatten() {
                        Some((a, b)) => Value::String(chars[a..b].iter().collect()),
                        None => Value::Undefined,
                    };
                    go.lock().set(n, v);
                }
            }
            o.lock().set("groups", Value::Object(go));
        } else {
            o.lock().set("groups", Value::Undefined);
        }
        Value::Object(o)
    }

    /// Stage 61 (fetch/XHR): one blocking HTTP request. The URL
    /// is resolved against the page URL (`base_url`); https: goes
    /// through the TLS 1.3 handshake (Stage 62 — a failed handshake
    /// or bad certificate rejects, never downgrades to plain HTTP)
    /// and any transport failure returns Err — the caller turns it
    /// into a rejected promise (fetch) or an XHR error event. DHCP
    /// is started if the network is not up yet, like the browser's
    /// own fetch.
    pub fn http_request(
        &mut self,
        url: &str,
        method: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
    ) -> Result<crate::net::http::Response, ()> {
        let full = crate::browser::resolve_url(&self.base_url, url);
        if !full.starts_with("http:") && !full.starts_with("https:") {
            return Err(());
        }
        if !crate::net::get_config().is_configured() {
            if !crate::net::dhcp::start_dhcp() {
                return Err(());
            }
        }
        let mut req = match method.to_ascii_uppercase().as_str() {
            "GET" => crate::net::http::Request::get(&full).map_err(|_| ())?,
            "POST" => crate::net::http::Request::post(&full, body.unwrap_or_default()).map_err(|_| ())?,
            _ => {
                // PUT / DELETE / HEAD / PATCH / OPTIONS via a
                // hand-built request (Client::request is public).
                let mut r = crate::net::http::Request::get(&full).map_err(|_| ())?;
                r.method = match method.to_ascii_uppercase().as_str() {
                    "PUT" => crate::net::http::Method::Put,
                    "DELETE" => crate::net::http::Method::Delete,
                    "HEAD" => crate::net::http::Method::Head,
                    "OPTIONS" => crate::net::http::Method::Options,
                    "PATCH" => crate::net::http::Method::Patch,
                    _ => crate::net::http::Method::Get,
                };
                r.body = body.unwrap_or_default();
                r
            }
        };
        for (k, v) in headers {
            req.header(k, v);
        }
        // Stage 74 (SameSite): fetch/XHR/module imports are
        // subresource requests initiated by the page, never
        // top-level navigations — cross-site, only
        // SameSite=None cookies go out.
        req.initiator = if self.base_url.is_empty() {
            None
        } else {
            Some(self.base_url.clone())
        };
        req.top_level = false;
        crate::net::http::request(&req).map_err(|_| ())
    }

    /// Stage 61 (fetch): build a Response object for an HTTP
    /// response. `ok` is 200–299; any status resolves the fetch
    /// promise (only transport failures reject it).
    pub fn make_response(
        &mut self,
        status: u16,
        status_text: String,
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
        url: String,
    ) -> Value {
        let o = Arc::new(Mutex::new(JsObject::new()));
        let ok = (200..300).contains(&status);
        o.lock().set("ok", Value::Boolean(ok));
        o.lock().set("status", Value::Number(status as f64));
        o.lock().set("statusText", Value::String(status_text));
        o.lock().set("url", Value::String(url));
        let headers_obj = make_headers_object(headers);
        o.lock().set("headers", headers_obj);
        o.lock().set("text", native_fn("text", 0, native_response_method));
        o.lock().set("json", native_fn("json", 1, native_response_method));
        o.lock().resp_body = Some(String::from_utf8_lossy(&body).into_owned());
        Value::Object(o)
    }

    /// Stage 61 (XHR): build a fresh XMLHttpRequest object.
    pub fn new_xhr(&mut self) -> Value {
        let data = Arc::new(Mutex::new(XhrData::new()));
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().xhr = Some(data);
        o.lock().set("open", native_fn("open", 0, native_xhr_method));
        o.lock().set("send", native_fn("send", 1, native_xhr_method));
        o.lock().set("setRequestHeader", native_fn("setRequestHeader", 2, native_xhr_method));
        o.lock().set("getResponseHeader", native_fn("getResponseHeader", 3, native_xhr_method));
        o.lock().set("getAllResponseHeaders", native_fn("getAllResponseHeaders", 4, native_xhr_method));
        o.lock().set("abort", native_fn("abort", 5, native_xhr_method));
        o.lock().set("responseType", Value::String(String::new()));
        Value::Object(o)
    }

    /// Stage 61 (XHR): run an XHR's blocking request and fire its
    /// events. Async XHR queues microtasks (readyState 2, 3, 4 +
    /// load/error); sync XHR calls the handlers inline.
    pub fn xhr_send(&mut self, obj: Value, body: Option<Vec<u8>>) {
        let (method, url, headers, is_async) = match &obj {
            Value::Object(o) => match &o.lock().xhr {
                Some(x) => {
                    let x = x.lock();
                    (
                        x.method.clone(),
                        x.url.clone(),
                        x.req_headers.clone(),
                        x.async_flag,
                    )
                }
                None => return,
            },
            _ => return,
        };
        let header_list: Vec<(String, String)> = headers.into_iter().collect();
        let result = self.http_request(&url, &method, &header_list, body);
        match result {
            Ok(resp) => {
                let body_text = String::from_utf8_lossy(&resp.body).into_owned();
                if let Value::Object(o) = &obj {
                    if let Some(x) = &o.lock().xhr {
                        let mut x = x.lock();
                        x.status = resp.status;
                        x.status_text = resp.status_text.clone();
                        x.response_text = body_text;
                        x.resp_headers = resp.headers.clone();
                    }
                }
                if is_async {
                    self.microtasks.push_back(Microtask::XhrReadyState { obj: obj.clone(), state: 2 });
                    self.microtasks.push_back(Microtask::XhrReadyState { obj: obj.clone(), state: 3 });
                    self.microtasks.push_back(Microtask::XhrReadyState { obj: obj.clone(), state: 4 });
                    self.microtasks.push_back(Microtask::XhrEvent { obj, event: String::from("load") });
                } else {
                    self.fire_xhr_sync(&obj, 2);
                    self.fire_xhr_sync(&obj, 3);
                    self.fire_xhr_sync(&obj, 4);
                    self.fire_xhr_event_sync(&obj, "load");
                }
            }
            Err(()) => {
                if let Value::Object(o) = &obj {
                    if let Some(x) = &o.lock().xhr {
                        let mut x = x.lock();
                        x.status = 0;
                        x.status_text = String::new();
                        x.response_text = String::new();
                    }
                }
                if is_async {
                    self.microtasks.push_back(Microtask::XhrReadyState { obj: obj.clone(), state: 4 });
                    self.microtasks.push_back(Microtask::XhrEvent { obj, event: String::from("error") });
                } else {
                    self.fire_xhr_sync(&obj, 4);
                    self.fire_xhr_event_sync(&obj, "error");
                }
            }
        }
    }

    /// Stage 61 (XHR): sync path — set readyState and call
    /// onreadystatechange inline (sync XHR fires inside send()).
    fn fire_xhr_sync(&mut self, obj: &Value, state: u32) {
        if let Value::Object(o) = obj {
            if let Some(x) = &o.lock().xhr {
                x.lock().ready_state = state;
            }
        }
        let handler = self.get_member(obj, "onreadystatechange").unwrap_or(Value::Undefined);
        if matches!(handler, Value::Function(_)) {
            if let Err(JsErr::Throw(v)) = self.call_value(&handler, obj.clone(), vec![]) {
                self.log(&alloc::format!("Uncaught {}", v.to_string()));
            }
        }
    }

    /// Stage 61 (XHR): sync path — call an `on<event>` handler
    /// inline.
    fn fire_xhr_event_sync(&mut self, obj: &Value, event: &str) {
        let prop = alloc::format!("on{}", event);
        let handler = self.get_member(obj, &prop).unwrap_or(Value::Undefined);
        if matches!(handler, Value::Function(_)) {
            if let Err(JsErr::Throw(v)) = self.call_value(&handler, obj.clone(), vec![]) {
                self.log(&alloc::format!("Uncaught {}", v.to_string()));
            }
        }
    }

    pub fn set_add(&mut self, set: &Arc<Mutex<SetData>>, value: Value) {
        let mut items = set.lock();
        if !items.items.iter().any(|v| same_value_zero(v, &value)) {
            items.items.push(value);
        }
    }
}

/// Stage 61 — make an iterator object over `items`.
fn make_iterator(items: Vec<Value>) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    o.lock().iter = Some(Arc::new(Mutex::new(IteratorData { items, pos: 0 })));
    Value::Object(o)
}

/// Stage 63 (generators): a generator object for `func` called
/// with `this_val` / `args` — the body has not run yet. `next` /
/// `return` / `throw` are stored properties, like Map's methods.
fn make_generator(func: Arc<Function>, this_val: Value, args: Vec<Value>) -> Value {
    let data = Arc::new(Mutex::new(GeneratorData {
        func,
        this_val,
        args,
        slots: Vec::new(),
        done: false,
        started: false,
    }));
    let o = Arc::new(Mutex::new(JsObject::new()));
    o.lock().generator = Some(data);
    o.lock().set("next", native_fn("next", 0, native_generator_method));
    o.lock().set("return", native_fn("return", 1, native_generator_method));
    o.lock().set("throw", native_fn("throw", 2, native_generator_method));
    Value::Object(o)
}

/// Stage 63 (generators): a `{value, done}` result object.
fn gen_result(value: Value, done: bool) -> Value {
    make_object(vec![
        (String::from("value"), value),
        (String::from("done"), Value::Boolean(done)),
    ])
}

/// Stage 63 (generators) — `Generator.prototype.next` (0) /
/// `return` (1) / `throw` (2). The first `next()` ignores its
/// argument (nothing is suspended yet); `return` / `throw` before
/// the first `next()` do not run the body at all. A finished
/// generator's `next()` returns `{value: undefined, done: true}`;
/// its `throw()` rethrows. A body throw that no `catch` in the
/// body handles propagates out of `next()` / `throw()` here.
fn native_generator_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let gen = match &this {
        Value::Object(o) => match &o.lock().generator {
            Some(g) => g.clone(),
            None => {
                return Err(JsErr::Throw(Value::String(String::from(
                    "TypeError: Generator method called on a non-generator",
                ))))
            }
        },
        _ => {
            return Err(JsErr::Throw(Value::String(String::from(
                "TypeError: Generator method called on a non-generator",
            ))))
        }
    };
    let (done, started) = {
        let g = gen.lock();
        (g.done, g.started)
    };
    match kind {
        0 => {
            // next(v)
            if done {
                return Ok(gen_result(Value::Undefined, true));
            }
            let slot = if started {
                Some(GenSlot::Sent(args.first().cloned().unwrap_or(Value::Undefined)))
            } else {
                None
            };
            ctx.gen_step(&gen, slot)
        }
        1 => {
            // return(v)
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            if done {
                return Ok(gen_result(v, true));
            }
            if !started {
                gen.lock().done = true;
                return Ok(gen_result(v, true));
            }
            ctx.gen_step(&gen, Some(GenSlot::Return(v)))
        }
        _ => {
            // throw(e)
            let e = args.first().cloned().unwrap_or(Value::Undefined);
            if done {
                return Err(JsErr::Throw(e));
            }
            if !started {
                gen.lock().done = true;
                return Err(JsErr::Throw(e));
            }
            ctx.gen_step(&gen, Some(GenSlot::Thrown(e)))
        }
    }
}

/// Stage 61 — Symbol(), Symbol.for(key), Symbol.keyFor(sym).
fn native_symbol(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        1 => {
            // Symbol.for(key): shared registry.
            let key = arg_str(&args, 0);
            if let Some(v) = ctx.symbol_registry.get(&key) {
                return Ok(v.clone());
            }
            let id = ctx.next_symbol_id;
            ctx.next_symbol_id = ctx.next_symbol_id.wrapping_add(1).max(1);
            let v = Value::Symbol(key.clone(), id);
            ctx.symbol_registry.insert(key, v.clone());
            Ok(v)
        }
        2 => {
            // Symbol.keyFor(sym): the registry key, else undefined.
            if let Some(Value::Symbol(_, id)) = args.first() {
                for (k, v) in &ctx.symbol_registry {
                    if let Value::Symbol(_, vid) = v {
                        if vid == id {
                            return Ok(Value::String(k.clone()));
                        }
                    }
                }
            }
            Ok(Value::Undefined)
        }
        _ => {
            let desc = arg_str(&args, 0);
            let id = ctx.next_symbol_id;
            ctx.next_symbol_id = ctx.next_symbol_id.wrapping_add(1).max(1);
            Ok(Value::Symbol(desc, id))
        }
    }
}

/// Stage 61 — Symbol methods: 0 toString, 1 valueOf.
fn native_symbol_method(_ctx: &mut JsContext, kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => Ok(Value::String(this.to_string())),
        _ => Ok(this),
    }
}

/// Stage 61 (regex): `RegExp(pattern, flags)` called as a
/// function — same construction as `new RegExp(...)`.
fn native_regexp_ctor(ctx: &mut JsContext, _kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let pat = args.first().cloned().unwrap_or(Value::String(String::new()));
    let flags = args.get(1).map(|v| v.to_string());
    ctx.make_regexp_value(pat, flags)
}

/// Stage 61 (regex): RegExp.prototype.test (0) / exec (1).
/// `this` must be a RegExp object.
fn native_regexp_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let re = match &this {
        Value::Object(o) => match &o.lock().regex {
            Some(re) => re.clone(),
            None => return Ok(Value::Undefined),
        },
        _ => return Ok(Value::Undefined),
    };
    let s = args.first().map(|v| v.to_string()).unwrap_or_default();
    match ctx.regexp_exec(&re, &s) {
        Some(m) => {
            if kind == 0 {
                Ok(Value::Boolean(true))
            } else {
                let names = re.lock().compiled.group_names.clone();
                Ok(ctx.regexp_result_array(&s, m, &names))
            }
        }
        None => {
            if kind == 0 {
                Ok(Value::Boolean(false))
            } else {
                Ok(Value::Null)
            }
        }
    }
}

/// Stage 61 (fetch): a Headers object — response headers as
/// lower-cased properties, plus get(name) / has(name).
fn make_headers_object(headers: BTreeMap<String, String>) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    for (k, v) in headers {
        o.lock().set(&k.to_lowercase(), Value::String(v));
    }
    o.lock().set("get", native_fn("get", 0, native_headers_method));
    o.lock().set("has", native_fn("has", 1, native_headers_method));
    Value::Object(o)
}

/// Stage 61 (fetch): Headers.get (0) / has (1) — case-insensitive.
fn native_headers_method(_ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let name = arg_str(&args, 0).to_lowercase();
    let found = match &this {
        Value::Object(o) => o.lock().get(&name),
        _ => Value::Undefined,
    };
    if kind == 1 {
        Ok(Value::Boolean(!matches!(found, Value::Undefined)))
    } else {
        match found {
            Value::Undefined => Ok(Value::Null),
            v => Ok(v),
        }
    }
}

/// Stage 61 (fetch): Response.text() (0) / json() (1) — each
/// returns a Promise. json() rejects on a parse error.
fn native_response_method(ctx: &mut JsContext, kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    let body = match &this {
        Value::Object(o) => o.lock().resp_body.clone().unwrap_or_default(),
        _ => String::new(),
    };
    let (promise_val, inner) = ctx.new_promise();
    if kind == 0 {
        ctx.settle_promise(&inner, PromiseState::Fulfilled, Value::String(body));
    } else {
        let mut p = JsonParser { bytes: body.as_bytes(), pos: 0 };
        match p.parse_value() {
            Ok(v) => ctx.settle_promise(&inner, PromiseState::Fulfilled, v),
            Err(_) => ctx.settle_promise(
                &inner,
                PromiseState::Rejected,
                Value::String(String::from("SyntaxError: Unexpected token in JSON")),
            ),
        }
    }
    Ok(promise_val)
}

/// Stage 61 (XHR): methods — 0 open, 1 send, 2 setRequestHeader,
/// 3 getResponseHeader, 4 getAllResponseHeaders, 5 abort.
fn native_xhr_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let x = match &this {
        Value::Object(o) => match &o.lock().xhr {
            Some(x) => x.clone(),
            None => return Ok(Value::Undefined),
        },
        _ => return Ok(Value::Undefined),
    };
    match kind {
        0 => {
            // open(method, url, async = true)
            let mut x = x.lock();
            x.method = arg_str(&args, 0);
            x.url = arg_str(&args, 1);
            x.async_flag = args.get(2).map(|v| v.is_truthy()).unwrap_or(true);
            x.ready_state = 1;
            Ok(Value::Undefined)
        }
        1 => {
            // send(body?) — the blocking request runs now; async
            // XHR fires its events as microtasks afterwards.
            let body = args.first().map(|v| v.to_string()).filter(|b| !b.is_empty()).map(|b| b.into_bytes());
            ctx.xhr_send(this.clone(), body);
            Ok(Value::Undefined)
        }
        2 => {
            // setRequestHeader(name, value) — before send only.
            let mut x = x.lock();
            if x.ready_state == 1 {
                x.req_headers.insert(arg_str(&args, 0), arg_str(&args, 1));
            }
            Ok(Value::Undefined)
        }
        3 => {
            // getResponseHeader(name) — null when absent / not done.
            let x = x.lock();
            if x.ready_state < 2 {
                return Ok(Value::Null);
            }
            let name = arg_str(&args, 0).to_lowercase();
            let found = x.resp_headers.iter().find(|(k, _)| k.to_lowercase() == name).map(|(_, v)| v.clone());
            Ok(match found {
                Some(v) => Value::String(v),
                None => Value::Null,
            })
        }
        4 => {
            // getAllResponseHeaders() — "Name: value" lines.
            let x = x.lock();
            if x.ready_state < 2 {
                return Ok(Value::String(String::new()));
            }
            let mut out = String::new();
            for (k, v) in &x.resp_headers {
                out.push_str(k);
                out.push_str(": ");
                out.push_str(v);
                out.push_str("\r\n");
            }
            Ok(Value::String(out))
        }
        5 => {
            // abort() — a DONE request is unaffected; otherwise
            // readyState drops to 0 and an abort event fires.
            let state = x.lock().ready_state;
            if state != 0 && state != 4 {
                if let Value::Object(o) = &this {
                    if let Some(xd) = &o.lock().xhr {
                        xd.lock().ready_state = 0;
                    }
                }
                ctx.microtasks.push_back(Microtask::XhrReadyState { obj: this.clone(), state: 0 });
                ctx.microtasks.push_back(Microtask::XhrEvent { obj: this, event: String::from("abort") });
            }
            Ok(Value::Undefined)
        }
        _ => Ok(Value::Undefined),
    }
}

/// Stage 61 — Map methods: 0 get, 1 set, 2 has, 3 delete, 4 clear,
/// 5 keys, 6 values, 7 entries, 8 forEach.
fn native_map_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let Value::Object(o) = &this else {
        return Err(JsErr::Throw(Value::String(String::from("TypeError: Map method called on a non-Map"))));
    };
    let Some(map) = o.lock().map.clone() else {
        return Err(JsErr::Throw(Value::String(String::from("TypeError: Map method called on a non-Map"))));
    };
    match kind {
        0 => {
            let key = args.first().cloned().unwrap_or(Value::Undefined);
            let m = map.lock();
            Ok(m.entries.iter().find(|(k, _)| same_value_zero(k, &key)).map(|(_, v)| v.clone()).unwrap_or(Value::Undefined))
        }
        1 => {
            let key = args.first().cloned().unwrap_or(Value::Undefined);
            let value = args.get(1).cloned().unwrap_or(Value::Undefined);
            ctx.map_set(&map, key, value);
            Ok(this)
        }
        2 => {
            let key = args.first().cloned().unwrap_or(Value::Undefined);
            let m = map.lock();
            Ok(Value::Boolean(m.entries.iter().any(|(k, _)| same_value_zero(k, &key))))
        }
        3 => {
            let key = args.first().cloned().unwrap_or(Value::Undefined);
            let mut m = map.lock();
            let before = m.entries.len();
            m.entries.retain(|(k, _)| !same_value_zero(k, &key));
            Ok(Value::Boolean(m.entries.len() != before))
        }
        4 => {
            map.lock().entries.clear();
            Ok(Value::Undefined)
        }
        5 => {
            let keys: Vec<Value> = map.lock().entries.iter().map(|(k, _)| k.clone()).collect();
            Ok(make_iterator(keys))
        }
        6 => {
            let vals: Vec<Value> = map.lock().entries.iter().map(|(_, v)| v.clone()).collect();
            Ok(make_iterator(vals))
        }
        7 => {
            let entries: Vec<Value> = map.lock().entries.iter().map(|(k, v)| make_array(vec![k.clone(), v.clone()])).collect();
            Ok(make_iterator(entries))
        }
        8 => {
            let entries: Vec<(Value, Value)> = map.lock().entries.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            if let Some(f) = args.first() {
                for (k, v) in entries {
                    ctx.call_value(f, Value::Undefined, vec![v, k, this.clone()])?;
                }
            }
            Ok(Value::Undefined)
        }
        _ => Ok(Value::Undefined),
    }
}

/// Stage 61 — Set methods: 0 add, 1 has, 2 delete, 3 clear,
/// 4 keys, 5 values, 6 entries, 7 forEach.
fn native_set_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let Value::Object(o) = &this else {
        return Err(JsErr::Throw(Value::String(String::from("TypeError: Set method called on a non-Set"))));
    };
    let Some(set) = o.lock().set.clone() else {
        return Err(JsErr::Throw(Value::String(String::from("TypeError: Set method called on a non-Set"))));
    };
    match kind {
        0 => {
            let value = args.first().cloned().unwrap_or(Value::Undefined);
            ctx.set_add(&set, value);
            Ok(this)
        }
        1 => {
            let value = args.first().cloned().unwrap_or(Value::Undefined);
            Ok(Value::Boolean(set.lock().items.iter().any(|v| same_value_zero(v, &value))))
        }
        2 => {
            let value = args.first().cloned().unwrap_or(Value::Undefined);
            let mut items = set.lock();
            let before = items.items.len();
            items.items.retain(|v| !same_value_zero(v, &value));
            Ok(Value::Boolean(items.items.len() != before))
        }
        3 => {
            set.lock().items.clear();
            Ok(Value::Undefined)
        }
        4 | 5 => Ok(make_iterator(set.lock().items.clone())),
        6 => {
            let entries: Vec<Value> = set.lock().items.iter().map(|v| make_array(vec![v.clone(), v.clone()])).collect();
            Ok(make_iterator(entries))
        }
        7 => {
            let items = set.lock().items.clone();
            if let Some(f) = args.first() {
                for v in items {
                    ctx.call_value(f, Value::Undefined, vec![v.clone(), v, this.clone()])?;
                }
            }
            Ok(Value::Undefined)
        }
        _ => Ok(Value::Undefined),
    }
}

/// Stage 61 — iterator.next(): {value, done}.
fn native_iterator_method(_ctx: &mut JsContext, _kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    let Value::Object(o) = &this else {
        return Ok(make_object(vec![
            (String::from("value"), Value::Undefined),
            (String::from("done"), Value::Boolean(true)),
        ]));
    };
    let Some(it) = o.lock().iter.clone() else {
        return Ok(make_object(vec![
            (String::from("value"), Value::Undefined),
            (String::from("done"), Value::Boolean(true)),
        ]));
    };
    let mut it = it.lock();
    if it.pos < it.items.len() {
        let v = it.items[it.pos].clone();
        it.pos += 1;
        Ok(make_object(vec![
            (String::from("value"), v),
            (String::from("done"), Value::Boolean(false)),
        ]))
    } else {
        Ok(make_object(vec![
            (String::from("value"), Value::Undefined),
            (String::from("done"), Value::Boolean(true)),
        ]))
    }
}

/// Stage 61 — resolve / reject functions bound to a promise id.
/// `kind` is the registry id; the registry records whether it is
/// the resolve or the reject side. Resolving with a promise adopts
/// it (the outer promise follows the inner one).
fn native_promise_resolve(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let Some((inner, is_resolve)) = ctx.promise_ids.get(&kind).cloned() else {
        return Ok(Value::Undefined);
    };
    let v = args.first().cloned().unwrap_or(Value::Undefined);
    if is_resolve {
        ctx.adopt_value(&inner, v);
    } else {
        ctx.settle_promise(&inner, PromiseState::Rejected, v);
    }
    Ok(Value::Undefined)
}

/// Stage 61 — Promise statics: 0 resolve, 1 reject, 2 all,
/// 3 race, 4 allSettled, 5 any.
fn native_promise_static(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => {
            // Promise.resolve(v): adopt a promise, else fulfill.
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            if let Some(inner) = ctx.promise_of(&v) {
                let (state, val) = { let p = inner.lock(); (p.state, p.value.clone()) };
                let (out, out_inner) = ctx.new_promise();
                match state {
                    PromiseState::Pending => {
                        ctx.adopt_value(&out_inner, v);
                    }
                    PromiseState::Fulfilled => ctx.settle_promise(&out_inner, PromiseState::Fulfilled, val),
                    PromiseState::Rejected => ctx.settle_promise(&out_inner, PromiseState::Rejected, val),
                }
                Ok(out)
            } else {
                let (out, out_inner) = ctx.new_promise();
                ctx.settle_promise(&out_inner, PromiseState::Fulfilled, v);
                Ok(out)
            }
        }
        1 => {
            let v = args.first().cloned().unwrap_or(Value::Undefined);
            let (out, out_inner) = ctx.new_promise();
            ctx.settle_promise(&out_inner, PromiseState::Rejected, v);
            Ok(out)
        }
        2 => ctx.promise_all(args.first().cloned().unwrap_or(Value::Undefined), false),
        3 => ctx.promise_race(args.first().cloned().unwrap_or(Value::Undefined)),
        4 => ctx.promise_all(args.first().cloned().unwrap_or(Value::Undefined), true),
        5 => ctx.promise_any(args.first().cloned().unwrap_or(Value::Undefined)),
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
        "match" => Some(16),
        "matchAll" => Some(17),
        "search" => Some(18),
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
/// Stage 61 (regex): expand `$`-patterns in a string
/// replacement — `$$`, `$&` (whole match), `` $` `` (before),
/// `$'` (after), `$n` / `$nn` (group n, empty when unmatched).
fn regex_replace_expand(rep: &str, whole: &str, before: &str, after: &str, groups: &[Option<String>]) -> String {
    let mut out = String::new();
    let mut chars = rep.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('$') => {
                chars.next();
                out.push('$');
            }
            Some('&') => {
                chars.next();
                out.push_str(whole);
            }
            Some('`') => {
                chars.next();
                out.push_str(before);
            }
            Some('\'') => {
                chars.next();
                out.push_str(after);
            }
            Some(d) if d.is_ascii_digit() => {
                let d1 = chars.next().unwrap();
                let n1 = d1 as usize - '0' as usize;
                let mut n = n1;
                let mut used_two = false;
                if let Some(d2) = chars.peek() {
                    if d2.is_ascii_digit() {
                        let n2 = (*d2 as usize - '0' as usize) + n1 * 10;
                        if n2 >= 1 && n2 <= groups.len() {
                            n = n2;
                            used_two = true;
                            chars.next();
                        }
                    }
                }
                if n >= 1 && n <= groups.len() {
                    if let Some(Some(g)) = groups.get(n - 1) {
                        out.push_str(g);
                    }
                } else if used_two {
                    // Unreachable: n2 <= groups.len() checked.
                } else {
                    out.push('$');
                    out.push(d1);
                }
            }
            _ => out.push('$'),
        }
    }
    out
}

fn native_string_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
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
                Value::Object(o) if o.lock().regex.is_some() => {
                    // Stage 61 (regex): split on every match;
                    // captured groups join the result, per JS.
                    let re = o.lock().regex.clone().unwrap();
                    let mut from = 0usize;
                    let mut last = 0usize;
                    loop {
                        let m = {
                            let r = re.lock();
                            r.compiled.exec_from(&s, from)
                        };
                        let Some(m) = m else { break };
                        parts.push(Value::String(chars[last..m.start].iter().collect()));
                        for g in m.groups.iter().skip(1) {
                            match g {
                                Some((a, b)) => {
                                    parts.push(Value::String(chars[*a..*b].iter().collect()))
                                }
                                None => parts.push(Value::Undefined),
                            }
                        }
                        last = m.end;
                        from = if m.end == m.start { m.end + 1 } else { m.end };
                        if from > chars.len() {
                            break;
                        }
                    }
                    parts.push(Value::String(chars[last..].iter().collect()));
                    re.lock().last_index = 0;
                }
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
            let search = args.first().cloned().unwrap_or(Value::Undefined);
            let replacement = args.get(1).cloned().unwrap_or(Value::Undefined);
            let re_opt = match &search {
                Value::Object(o) => o.lock().regex.clone(),
                _ => None,
            };
            if let Some(re) = re_opt {
                // Stage 61 (regex): replace with a regex — global
                // replaces all, otherwise the first match only.
                // lastIndex is reset to 0 afterwards, per JS.
                let global = re.lock().compiled.global;
                let mut out = String::new();
                let mut from = 0usize;
                let mut last = 0usize;
                loop {
                    let m = {
                        let r = re.lock();
                        r.compiled.exec_from(&s, from)
                    };
                    let Some(m) = m else { break };
                    out.push_str(&chars[last..m.start].iter().collect::<String>());
                    let whole: String = chars[m.start..m.end].iter().collect();
                    let before: String = chars[..m.start].iter().collect();
                    let after: String = chars[m.end..].iter().collect();
                    let group_strs: Vec<Option<String>> = m
                        .groups
                        .iter()
                        .skip(1)
                        .map(|g| {
                            g.map(|(a, b)| chars[a..b].iter().collect::<String>())
                        })
                        .collect();
                    let rep = match &replacement {
                        Value::Function(_) => {
                            let mut fargs: Vec<Value> = vec![Value::String(whole.clone())];
                            for g in &group_strs {
                                fargs.push(match g {
                                    Some(g) => Value::String(g.clone()),
                                    None => Value::Undefined,
                                });
                            }
                            fargs.push(Value::Number(m.start as f64));
                            fargs.push(Value::String(s.clone()));
                            ctx.call_value(&replacement, Value::Undefined, fargs)?.to_string()
                        }
                        _ => regex_replace_expand(
                            &replacement.to_string(),
                            &whole,
                            &before,
                            &after,
                            &group_strs,
                        ),
                    };
                    out.push_str(&rep);
                    last = m.end;
                    if !global {
                        break;
                    }
                    from = if m.end == m.start { m.end + 1 } else { m.end };
                    if from > chars.len() {
                        break;
                    }
                }
                out.push_str(&chars[last..].iter().collect::<String>());
                re.lock().last_index = 0;
                Value::String(out)
            } else {
                let search = arg_str(&args, 0);
                let replacement = arg_str(&args, 1);
                if search.is_empty() {
                    Value::String(alloc::format!("{}{}", replacement, s))
                } else {
                    Value::String(s.replacen(search.as_str(), replacement.as_str(), 1))
                }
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
        16 => {
            // Stage 61 (regex): match(regexp) — global returns
            // all whole matches (or null); non-global returns
            // the exec result array (or null). A string argument
            // is coerced to a RegExp.
            let search = args.first().cloned().unwrap_or(Value::Undefined);
            let re_opt = match &search {
                Value::Object(o) => o.lock().regex.clone(),
                _ => None,
            };
            let re = match re_opt {
                Some(re) => re,
                None => {
                    let rv = ctx.make_regexp(&search.to_string(), "")?;
                    match &rv {
                        Value::Object(o) => o.lock().regex.clone().unwrap(),
                        _ => return Ok(Value::Null),
                    }
                }
            };
            let global = re.lock().compiled.global;
            if global {
                let mut items: Vec<Value> = Vec::new();
                let mut from = 0usize;
                loop {
                    let m = {
                        let r = re.lock();
                        r.compiled.exec_from(&s, from)
                    };
                    let Some(m) = m else { break };
                    items.push(Value::String(chars[m.start..m.end].iter().collect()));
                    from = if m.end == m.start { m.end + 1 } else { m.end };
                    if from > chars.len() {
                        break;
                    }
                }
                re.lock().last_index = 0;
                if items.is_empty() {
                    Value::Null
                } else {
                    make_array(items)
                }
            } else {
                match ctx.regexp_exec(&re, &s) {
                    Some(m) => {
                        let names = re.lock().compiled.group_names.clone();
                        ctx.regexp_result_array(&s, m, &names)
                    }
                    None => Value::Null,
                }
            }
        }
        17 => {
            // Stage 63 (regex): matchAll(regexp) — the regexp
            // must be global, else a TypeError. A string
            // argument is coerced to a global RegExp (as in V8).
            // Returns an iterator over exec-result objects,
            // eagerly collected here via a cloned RegExpData so
            // the original's lastIndex is untouched; empty
            // matches advance by one, as in the match arm.
            let search = args.first().cloned().unwrap_or(Value::Undefined);
            let re_opt = match &search {
                Value::Object(o) => o.lock().regex.clone(),
                _ => None,
            };
            let re = match re_opt {
                Some(re) => {
                    if !re.lock().compiled.global {
                        return Err(JsErr::Throw(Value::String(String::from(
                            "TypeError: String.prototype.matchAll requires a global regular expression",
                        ))));
                    }
                    let r = re.lock();
                    Arc::new(Mutex::new(RegExpData {
                        compiled: r.compiled.clone(),
                        last_index: 0,
                    }))
                }
                None => {
                    let rv = ctx.make_regexp(&search.to_string(), "g")?;
                    match &rv {
                        Value::Object(o) => o.lock().regex.clone().unwrap(),
                        _ => return Ok(Value::Null),
                    }
                }
            };
            let mut results: Vec<Value> = Vec::new();
            let mut from = 0usize;
            loop {
                let m = {
                    let r = re.lock();
                    r.compiled.exec_from(&s, from)
                };
                let Some(m) = m else { break };
                let names = re.lock().compiled.group_names.clone();
                results.push(ctx.regexp_result_array(&s, (m.start, m.end, m.groups), &names));
                from = if m.end == m.start { m.end + 1 } else { m.end };
                if from > chars.len() {
                    break;
                }
            }
            make_iterator(results)
        }
        18 => {
            // Stage 61 (regex): search(regexp) — index of the
            // first match, or -1. lastIndex is not consulted.
            let search = args.first().cloned().unwrap_or(Value::Undefined);
            let re_opt = match &search {
                Value::Object(o) => o.lock().regex.clone(),
                _ => None,
            };
            match re_opt {
                Some(re) => {
                    let m = {
                        let r = re.lock();
                        r.compiled.exec_from(&s, 0)
                    };
                    match m {
                        Some(m) => Value::Number(m.start as f64),
                        None => Value::Number(-1.0),
                    }
                }
                None => Value::Number(str_index_of(&s, &search.to_string(), 0) as f64),
            }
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
        20 | 21 => {
            // Stage 61 (document.write): parse the concatenated
            // arguments as an HTML fragment and append it to
            // <body> (or the document root when there is no body).
            // This is the after-load approximation: real
            // document.write during parsing inserts at the parser
            // position, and after load it replaces the document;
            // appending covers the common case (scripts emitting
            // content while the page loads).
            let mut text = String::new();
            for a in &args {
                text.push_str(&a.to_string());
            }
            if kind == 21 {
                text.push('\n');
            }
            let nodes = html::parse_fragment(&text);
            if nodes.is_empty() {
                return Ok(Value::Undefined);
            }
            let dom = match &ctx.dom {
                Some(d) => d.clone(),
                None => return Ok(Value::Undefined),
            };
            {
                let mut doc = dom.lock();
                match html::find_first_tag(&doc, "body") {
                    Some(p) => {
                        if let Some(body) = html::element_at_mut(&mut doc, &p) {
                            body.children.extend(nodes);
                        }
                    }
                    None => {
                        doc.root.children.extend(nodes);
                    }
                }
            }
            ctx.needs_rerender = true;
            Ok(Value::Undefined)
        }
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

// ================= Stage 70: web platform quick wins =================
// URL/URLSearchParams, localStorage/sessionStorage (per-origin
// in-memory; localStorage persisted to /WEBSTOR.TXT on boot disk),
// TextEncoder/TextDecoder, atob/btoa, encode/decodeURIComponent,
// matchMedia, history (in-page), location (read-only snapshot).

static WEB_STORAGE: Mutex<BTreeMap<String, BTreeMap<String, String>>> =
    Mutex::new(BTreeMap::new());
static WEB_STORAGE_LOADED: Mutex<bool> = Mutex::new(false);

fn storage_load() {
    let mut loaded = WEB_STORAGE_LOADED.lock();
    if *loaded { return; }
    *loaded = true;
    if let Some(data) = crate::fs::boot_disk::read_file("/WEBSTOR.TXT") {
        if let Ok(text) = core::str::from_utf8(&data) {
            let mut store = WEB_STORAGE.lock();
            for line in text.lines() {
                let mut it = line.splitn(3, '\t');
                if let (Some(origin), Some(k), Some(v)) = (it.next(), it.next(), it.next()) {
                    store.entry(String::from(origin)).or_default()
                        .insert(String::from(k), String::from(v));
                }
            }
        }
    }
}

fn storage_persist() {
    let store = WEB_STORAGE.lock();
    let mut text = String::new();
    for (origin, map) in store.iter() {
        if origin.starts_with("session:") { continue; }
        for (k, v) in map {
            // Tab/newline in keys/values would corrupt the file;
            // percent-escape the three structural chars.
            let esc = |s: &str| s.replace('%', "%25").replace('\t', "%09").replace('\n', "%0A");
            text.push_str(&alloc::format!("{}\t{}\t{}\n", esc(origin), esc(k), esc(v)));
        }
    }
    drop(store);
    crate::fs::boot_disk::write_file("/WEBSTOR.TXT", text.as_bytes());
}

fn origin_of(url: &str) -> String {
    match parse_url_parts(url) {
        Some(p) if !p.host.is_empty() => alloc::format!("{}://{}", p.scheme, p.host),
        _ => String::from("file://"),
    }
}

pub struct UrlParts {
    pub scheme: String,
    pub host: String,
    pub port: String,
    pub pathname: String,
    pub search: String,
    pub hash: String,
}

pub fn parse_url_parts(url: &str) -> Option<UrlParts> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = match rest.find(|c| c == '/' || c == '?' || c == '#') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p),
        _ => (authority, ""),
    };
    let (before_hash, hash) = match path.split_once('#') {
        Some((a, b)) => (a, alloc::format!("#{}", b)),
        None => (path, String::new()),
    };
    let (pathname, search) = match before_hash.split_once('?') {
        Some((a, b)) => (a, alloc::format!("?{}", b)),
        None => (before_hash, String::new()),
    };
    Some(UrlParts {
        scheme: String::from(scheme),
        host: String::from(host),
        port: String::from(port),
        pathname: if pathname.is_empty() { String::from("/") } else { String::from(pathname) },
        search,
        hash,
    })
}

fn url_object(url: &str) -> Value {
    let p = parse_url_parts(url).unwrap_or(UrlParts {
        scheme: String::new(), host: String::new(), port: String::new(),
        pathname: String::from("/"), search: String::new(), hash: String::new(),
    });
    let origin = if p.host.is_empty() { String::from("null") }
        else { alloc::format!("{}://{}{}", p.scheme, p.host,
            if p.port.is_empty() { String::new() } else { alloc::format!(":{}", p.port) }) };
    let href = String::from(url);
    make_object(vec![
        (String::from("href"), Value::String(href.clone())),
        (String::from("protocol"), Value::String(alloc::format!("{}:", p.scheme))),
        (String::from("host"), Value::String(if p.port.is_empty() { p.host.clone() }
            else { alloc::format!("{}:{}", p.host, p.port) })),
        (String::from("hostname"), Value::String(p.host)),
        (String::from("port"), Value::String(p.port)),
        (String::from("pathname"), Value::String(p.pathname)),
        (String::from("search"), Value::String(p.search.clone())),
        (String::from("hash"), Value::String(p.hash)),
        (String::from("origin"), Value::String(origin)),
        (String::from("searchParams"), search_params_object(&p.search)),
        (String::from("toString"), native_fn("toString", 0, native_url_tostring)),
    ])
}

fn native_url_tostring(_ctx: &mut JsContext, _kind: u32, this: Value, _args: Vec<Value>)
    -> Result<Value, JsErr>
{
    if let Value::Object(o) = &this {
        return Ok(o.lock().get("href"));
    }
    Ok(Value::String(String::new()))
}

fn parse_query(search: &str) -> Vec<(String, String)> {
    let s = search.strip_prefix('?').unwrap_or(search);
    if s.is_empty() { return Vec::new(); }
    s.split('&').filter(|p| !p.is_empty()).map(|pair| {
        match pair.split_once('=') {
            Some((k, v)) => (pct_decode(&k.replace('+', " ")), pct_decode(&v.replace('+', " "))),
            None => (pct_decode(pair), String::new()),
        }
    }).collect()
}

fn search_params_object(search: &str) -> Value {
    let pairs = parse_query(search);
    let mut props: Vec<(String, Value)> = Vec::new();
    // Store pairs as hidden-ish property for native methods.
    let arr: Vec<Value> = pairs.iter().map(|(k, v)| {
        make_array(vec![Value::String(k.clone()), Value::String(v.clone())])
    }).collect();
    props.push((String::from("__pairs"), make_array(arr)));
    for (name, kind) in [("get", 0u32), ("getAll", 1), ("has", 2), ("set", 3),
                         ("append", 4), ("delete", 5), ("toString", 6)] {
        props.push((String::from(name), native_fn(name, kind, native_search_params)));
    }
    make_object(props)
}

fn sp_pairs(this: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Value::Object(o) = this {
        if let Value::Array(arr) = o.lock().get("__pairs") {
            for item in arr.lock().iter() {
                if let Value::Array(kv) = item {
                    let kv = kv.lock();
                    if kv.len() >= 2 {
                        out.push((kv[0].to_string(), kv[1].to_string()));
                    }
                }
            }
        }
    }
    out
}

fn sp_store(this: &Value, pairs: &[(String, String)]) {
    if let Value::Object(o) = this {
        let arr: Vec<Value> = pairs.iter().map(|(k, v)| {
            make_array(vec![Value::String(k.clone()), Value::String(v.clone())])
        }).collect();
        o.lock().set("__pairs", make_array(arr));
    }
}

fn native_search_params(_ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>)
    -> Result<Value, JsErr>
{
    let mut pairs = sp_pairs(&this);
    let key = arg_str(&args, 0);
    match kind {
        0 => Ok(pairs.iter().find(|(k, _)| *k == key)
            .map(|(_, v)| Value::String(v.clone())).unwrap_or(Value::Null)),
        1 => Ok(make_array(pairs.iter().filter(|(k, _)| *k == key)
            .map(|(_, v)| Value::String(v.clone())).collect())),
        2 => Ok(Value::Boolean(pairs.iter().any(|(k, _)| *k == key))),
        3 => {
            let val = arg_str(&args, 1);
            pairs.retain(|(k, _)| *k != key);
            pairs.push((key, val));
            sp_store(&this, &pairs);
            Ok(Value::Undefined)
        }
        4 => {
            pairs.push((key, arg_str(&args, 1)));
            sp_store(&this, &pairs);
            Ok(Value::Undefined)
        }
        5 => {
            pairs.retain(|(k, _)| *k != key);
            sp_store(&this, &pairs);
            Ok(Value::Undefined)
        }
        _ => Ok(Value::String(pairs.iter()
            .map(|(k, v)| alloc::format!("{}={}", pct_encode(k), pct_encode(v)))
            .collect::<Vec<_>>().join("&"))),
    }
}

pub fn pct_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&alloc::format!("%{:02X}", b));
        }
    }
    out
}

pub fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = core::str::from_utf8(&b[i+1..i+3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
fn b64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.len();
        let v = ((chunk[0] as u32) << 16)
            | ((*chunk.get(1).unwrap_or(&0) as u32) << 8)
            | (*chunk.get(2).unwrap_or(&0) as u32);
        out.push(B64[(v >> 18) as usize & 63] as char);
        out.push(B64[(v >> 12) as usize & 63] as char);
        out.push(if n > 1 { B64[(v >> 6) as usize & 63] as char } else { '=' });
        out.push(if n > 2 { B64[v as usize & 63] as char } else { '=' });
    }
    out
}
fn b64_decode(s: &str) -> Vec<u8> {
    let mut vals: Vec<u32> = Vec::new();
    for c in s.bytes() {
        if c == b'=' { break; }
        if let Some(i) = B64.iter().position(|&x| x == c) {
            vals.push(i as u32);
        }
    }
    let mut out = Vec::new();
    for chunk in vals.chunks(4) {
        if chunk.len() < 2 { break; }
        let v = (chunk[0] << 18) | (chunk[1] << 12)
            | (chunk.get(2).copied().unwrap_or(0) << 6)
            | chunk.get(3).copied().unwrap_or(0);
        out.push((v >> 16) as u8);
        if chunk.len() > 2 { out.push((v >> 8) as u8); }
        if chunk.len() > 3 { out.push(v as u8); }
    }
    out
}

/// kind: 0 atob, 1 btoa, 2 encodeURIComponent, 3 decodeURIComponent,
/// 4 encodeURI, 5 decodeURI, 6 matchMedia
fn native_webapi(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>)
    -> Result<Value, JsErr>
{
    let s = arg_str(&args, 0);
    Ok(match kind {
        0 => Value::String(String::from_utf8_lossy(&b64_decode(&s)).into_owned()),
        1 => Value::String(b64_encode(s.as_bytes())),
        2 | 4 => Value::String(pct_encode(&s)),
        3 | 5 => Value::String(pct_decode(&s)),
        6 => {
            // matchMedia(query) against fixed 1024x768 viewport.
            let matches = crate::browser::css::media_matches_str(&s);
            make_object(vec![
                (String::from("matches"), Value::Boolean(matches)),
                (String::from("media"), Value::String(s)),
                (String::from("addEventListener"), native_fn("addEventListener", 0, native_noop)),
                (String::from("removeEventListener"), native_fn("removeEventListener", 0, native_noop)),
                (String::from("addListener"), native_fn("addListener", 0, native_noop)),
                (String::from("removeListener"), native_fn("removeListener", 0, native_noop)),
            ])
        }
        _ => Value::Undefined,
    })
}

fn native_noop(_ctx: &mut JsContext, _kind: u32, _this: Value, _args: Vec<Value>)
    -> Result<Value, JsErr>
{
    Ok(Value::Undefined)
}

/// Storage methods. kind: base + op; base 0 = local, 10 = session.
/// op: 0 getItem, 1 setItem, 2 removeItem, 3 clear, 4 key, 5 length
fn native_storage(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>)
    -> Result<Value, JsErr>
{
    storage_load();
    let session = kind >= 10;
    let op = kind % 10;
    let origin = origin_of(&ctx.base_url);
    let key_name = if session { alloc::format!("session:{}", origin) } else { origin };
    let result = {
        let mut store = WEB_STORAGE.lock();
        let map = store.entry(key_name).or_default();
        match op {
            0 => map.get(&arg_str(&args, 0)).cloned()
                .map(Value::String).unwrap_or(Value::Null),
            1 => {
                map.insert(arg_str(&args, 0), arg_str(&args, 1));
                Value::Undefined
            }
            2 => { map.remove(&arg_str(&args, 0)); Value::Undefined }
            3 => { map.clear(); Value::Undefined }
            4 => {
                let idx = args.first().map(|v| v.to_number() as usize).unwrap_or(0);
                map.keys().nth(idx).cloned().map(Value::String).unwrap_or(Value::Null)
            }
            _ => Value::Number(map.len() as f64),
        }
    };
    if !session && matches!(op, 1 | 2 | 3) {
        storage_persist();
    }
    Ok(result)
}

fn storage_object(session: bool) -> Value {
    let base = if session { 10 } else { 0 };
    make_object(vec![
        (String::from("getItem"), native_fn("getItem", base, native_storage)),
        (String::from("setItem"), native_fn("setItem", base + 1, native_storage)),
        (String::from("removeItem"), native_fn("removeItem", base + 2, native_storage)),
        (String::from("clear"), native_fn("clear", base + 3, native_storage)),
        (String::from("key"), native_fn("key", base + 4, native_storage)),
        (String::from("length"), native_fn("length", base + 5, native_storage)),
    ])
}

/// TextEncoder.encode / TextDecoder.decode. kind 0 encode, 1 decode.
/// Bytes travel as a JS array of numbers (no typed arrays yet).
fn native_text_codec(_ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>)
    -> Result<Value, JsErr>
{
    if kind == 0 {
        let s = arg_str(&args, 0);
        Ok(make_array(s.bytes().map(|b| Value::Number(b as f64)).collect()))
    } else {
        let mut bytes: Vec<u8> = Vec::new();
        if let Some(Value::Array(arr)) = args.first() {
            for v in arr.lock().iter() {
                bytes.push(v.to_number() as u8);
            }
        }
        Ok(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// history.pushState/replaceState/back/forward/go — in-page stack
/// stored on the history object (__stack/__index). popstate is
/// not dispatched yet (documented limit).
fn native_history(_ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>)
    -> Result<Value, JsErr>
{
    if let Value::Object(o) = &this {
        let mut obj = o.lock();
        let mut stack: Vec<Value> = match obj.get("__stack") {
            Value::Array(a) => a.lock().clone(),
            _ => Vec::new(),
        };
        let mut index = obj.get("__index").to_number() as i64;
        match kind {
            0 | 1 => {
                let url = args.get(2).map(|v| v.to_string()).unwrap_or_default();
                let state = args.first().cloned().unwrap_or(Value::Null);
                let entry = make_object(vec![
                    (String::from("state"), state),
                    (String::from("url"), Value::String(url)),
                ]);
                if kind == 0 {
                    stack.truncate((index + 1).max(0) as usize);
                    stack.push(entry);
                    index = stack.len() as i64 - 1;
                } else if index >= 0 && (index as usize) < stack.len() {
                    stack[index as usize] = entry;
                } else {
                    stack.push(entry);
                    index = 0;
                }
            }
            2 => index = (index - 1).max(0),
            3 => index = (index + 1).min(stack.len() as i64 - 1).max(0),
            4 => {
                let d = args.first().map(|v| v.to_number() as i64).unwrap_or(0);
                index = (index + d).clamp(0, (stack.len() as i64 - 1).max(0));
            }
            _ => {}
        }
        let state = if index >= 0 && (index as usize) < stack.len() {
            if let Value::Object(e) = &stack[index as usize] {
                e.lock().get("state")
            } else { Value::Null }
        } else { Value::Null };
        obj.set("__stack", make_array(stack.clone()));
        obj.set("__index", Value::Number(index as f64));
        obj.set("length", Value::Number(stack.len() as f64));
        obj.set("state", state);
    }
    Ok(Value::Undefined)
}

fn history_object() -> Value {
    make_object(vec![
        (String::from("length"), Value::Number(1.0)),
        (String::from("state"), Value::Null),
        (String::from("__stack"), make_array(vec![])),
        (String::from("__index"), Value::Number(-1.0)),
        (String::from("pushState"), native_fn("pushState", 0, native_history)),
        (String::from("replaceState"), native_fn("replaceState", 1, native_history)),
        (String::from("back"), native_fn("back", 2, native_history)),
        (String::from("forward"), native_fn("forward", 3, native_history)),
        (String::from("go"), native_fn("go", 4, native_history)),
    ])
}
