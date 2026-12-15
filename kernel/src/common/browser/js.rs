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
/// What a live NodeList/HTMLCollection reflects. Entries are
/// recomputed on every read, so the collection is live.
#[derive(Debug, Clone)]
pub enum CollectionSpec {
    ChildNodes(String),
    Children(String),
    /// Scope: None = document, Some(path) = element descendants.
    TagName(Option<String>, String),
    TagNameNs(Option<String>, Option<String>, String),
    ClassName(Option<String>, String),
    ByName(String),
    /// document.forms/images/links/scripts/anchors/embeds.
    DocumentKind(String),
    /// Static snapshot (querySelectorAll, MutationRecord nodes).
    Snapshot(Vec<Value>),
    /// document.childNodes (true) / document.children (false):
    /// the root element only in this document model.
    DocumentChildNodes(bool),
}

impl CollectionSpec {
    pub fn is_html_collection(&self) -> bool {
        match self {
            CollectionSpec::ChildNodes(_)
            | CollectionSpec::Snapshot(_)
            | CollectionSpec::ByName(_) => false,
            CollectionSpec::DocumentChildNodes(all) => !all,
            _ => true,
        }
    }
    fn remap(&self, old: &str, new: &str) -> Option<CollectionSpec> {
        let map_path = |p: &str| -> Option<String> {
            if p == old {
                Some(String::from(new))
            } else if let Some(rest) = p.strip_prefix(old) {
                if rest.starts_with('/') {
                    Some(alloc::format!("{}{}", new, rest))
                } else {
                    None
                }
            } else {
                None
            }
        };
        match self {
            CollectionSpec::ChildNodes(p) => map_path(p).map(CollectionSpec::ChildNodes),
            CollectionSpec::Children(p) => map_path(p).map(CollectionSpec::Children),
            CollectionSpec::TagName(Some(p), t) => {
                map_path(p).map(|p| CollectionSpec::TagName(Some(p), t.clone()))
            }
            CollectionSpec::TagNameNs(Some(p), ns, l) => {
                map_path(p).map(|p| CollectionSpec::TagNameNs(Some(p), ns.clone(), l.clone()))
            }
            CollectionSpec::ClassName(Some(p), c) => {
                map_path(p).map(|p| CollectionSpec::ClassName(Some(p), c.clone()))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum DomRef {
    Document,
    Window,
    /// Path from the document root, e.g. `""` (root) or `"0/2/1"`,
    /// or a detached key like `"d3"`.
    Element(String),
    /// The `style` object of the element at this path.
    Style(String),
    /// The `classList` object of the element at this path.
    ClassList(String),
    /// The `dataset` object of the element at this path.
    Dataset(String),
    /// A text node: path of the node itself (parent path + child
    /// index), e.g. `"0/1/2"` where children[2] is a Text node.
    TextNode(String),
    /// A live NodeList/HTMLCollection.
    Collection(CollectionSpec),
}

/// Typed-array / DataView backing store. `elem` encodes the
/// element type (see `typed_elem_size`); 255 is a DataView.
/// The buffer is shared: views over one ArrayBuffer see each
/// other's writes, as in JS.
#[derive(Debug, Clone)]
pub struct TypedData {
    pub elem: u8,
    pub buffer: Arc<Mutex<Vec<u8>>>,
    pub byte_offset: usize,
    /// Element count (byte count for a DataView).
    pub length: usize,
}

/// One recorded canvas 2D operation, for the render slice.
/// `kind` is the method name (`fillRect`, `arc`, `fillText`, ...),
/// `args` its numeric arguments, `text` its string argument
/// (fillText/strokeText), and `style` the relevant style at call
/// time (fillStyle for fill*, strokeStyle for stroke*).
#[derive(Debug, Clone)]
pub struct CanvasOp {
    pub kind: String,
    pub args: Vec<f64>,
    pub text: String,
    /// fillStyle/strokeStyle at call time: a CSS colour, or a
    /// gradient encoded as
    /// `canvas-gradient:linear:x0,y0,x1,y1;off:colour;...`
    /// (radial: `canvas-gradient:radial:x0,y0,r0,x1,y1,r1;...`).
    pub style: String,
    pub alpha: f64,
    pub line_width: f64,
    pub font: String,
    pub text_align: String,
    pub text_baseline: String,
    /// Decoded source image for drawImage (when the source was an
    /// <img> with pixels loaded).
    pub image: Option<Arc<crate::browser::image::Image>>,
}

/// Event fields for `dispatch_event_at` / `dispatch_key` — the
/// input slices (mod/desktop) fill what they have; the rest
/// default. `bubbles` defaults true for the usual UI events.
#[derive(Debug, Clone)]
pub struct EventInit {
    pub type_: String,
    pub bubbles: bool,
    pub cancelable: bool,
    pub client_x: f64,
    pub client_y: f64,
    pub button: i64,
    pub buttons: i64,
    pub key: String,
    pub code: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub detail: i64,
    pub data: Option<String>,
}

impl EventInit {
    pub fn new(type_: &str) -> Self {
        Self {
            type_: String::from(type_),
            bubbles: true,
            cancelable: true,
            client_x: 0.0,
            client_y: 0.0,
            button: 0,
            buttons: 0,
            key: String::new(),
            code: String::new(),
            ctrl: false,
            alt: false,
            shift: false,
            meta: false,
            detail: 0,
            data: None,
        }
    }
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
    /// `Date` instance: milliseconds since the Unix epoch
    /// (NaN for an invalid date).
    pub date_ms: Option<f64>,
    /// Byte payload: ArrayBuffer / Blob / Response body /
    /// ReadableStream contents (distinguished by `ctor`).
    pub bytes: Option<Arc<Mutex<Vec<u8>>>>,
    /// Typed array / DataView backing, if this object is one.
    pub typed: Option<TypedData>,
    /// Property descriptors: key -> (writable, enumerable,
    /// configurable). Absent = all true (ordinary assignment).
    pub descriptors: BTreeMap<String, (bool, bool, bool)>,
    pub extensible: bool,
}

impl JsObject {
    pub fn new() -> Self {
        Self { properties: BTreeMap::new(), dom: None, ctor: None, promise: None, proto: None, map: None, set: None, iter: None, generator: None, regex: None, resp_body: None, xhr: None, getters: BTreeMap::new(), setters: BTreeMap::new(), private_fields: BTreeMap::new(), private_methods: BTreeMap::new(), proxy: None, date_ms: None, bytes: None, typed: None, descriptors: BTreeMap::new(), extensible: true }
    }

    pub fn get(&self, key: &str) -> Value {
        self.properties.get(key).cloned().unwrap_or(Value::Undefined)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.properties.insert(String::from(key), value);
    }
    pub fn desc(&self, key: &str) -> (bool, bool, bool) {
        self.descriptors.get(key).copied().unwrap_or((true, true, true))
    }
    pub fn is_enumerable(&self, key: &str) -> bool { self.desc(key).1 }
}

/// Native function signature. `kind` disambiguates shared
/// implementations (e.g. which String method); `this` is the
/// receiver; `args` are the evaluated arguments.
/// A syntactic private name: `#` followed by an identifier.
/// A bare "#" is an ordinary property key (e.g. a wall tile).
/// Canonical array-index property name ("0", "1", ...).
fn canonical_index(prop: &str) -> Option<usize> {
    let i: usize = prop.parse().ok()?;
    // Array-index range: below 2^32-1. Larger integer-like
    // names are named properties (e.g. id="4294967295").
    if i < 4294967295 && alloc::format!("{}", i) == prop {
        Some(i)
    } else {
        None
    }
}

/// Object.prototype members: synthesized DOM views must not
/// shadow these with Undefined.
fn is_object_proto_prop(prop: &str) -> bool {
    matches!(prop, "hasOwnProperty" | "isPrototypeOf"
        | "propertyIsEnumerable" | "valueOf" | "constructor"
        | "__proto__" | "__defineGetter__" | "__defineSetter__"
        | "__lookupGetter__" | "__lookupSetter__" | "toLocaleString")
}

pub fn is_private_name(prop: &str) -> bool {
    let mut chars = prop.chars();
    chars.next() == Some('#')
        && matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$')
}

pub fn throw_error_value(name: &str, msg: String) -> JsErr {
    let obj = Arc::new(Mutex::new(JsObject::new()));
    {
        let mut o = obj.lock();
        o.ctor = Some(String::from(name));
        o.set("message", Value::String(msg.clone()));
        o.set("name", Value::String(String::from(name)));
        o.set("stack", Value::String(alloc::format!("{}: {}", name, msg)));
    }
    JsErr::Throw(Value::Object(obj))
}

pub type NativeFn = fn(&mut JsContext, u32, Value, Vec<Value>) -> Result<Value, JsErr>;

/// JavaScript function: user-defined (params + body + captured
/// scope) or native (a Rust function pointer).
#[derive(Debug)]
pub struct Function {
    pub name: String,
    /// Arc-shared: cloning a function (hoist, bind, proxy) or
    /// evaluating a function expression must not deep-clone the
    /// AST — that made every call clone its body (sheet.html
    /// renderCell x1300) and blew the watchdog under TCG.
    pub params: Arc<Vec<Pattern>>,
    pub body: Arc<Vec<Statement>>,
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
    /// Slice A: arrow function — `this` is lexical (captured),
    /// never the call-site receiver. Without this, native
    /// callbacks (Array.map etc.) shadowed the captured `this`
    /// with undefined and class methods using arrows broke.
    pub is_arrow: bool,
    pub is_strict: bool,
}

impl Function {
    pub fn user(name: String, params: Arc<Vec<Pattern>>, body: Arc<Vec<Statement>>, captured: Arc<Scope>) -> Self {
        Self { name, params, body, captured: Some(captured), native: None, kind: 0, is_async: false, prototype: Arc::new(Mutex::new(JsObject::new())), props: Mutex::new(BTreeMap::new()), parent_ctor: None, is_generator: false, proxy: None, private_fields: Vec::new(), is_arrow: false, is_strict: false }
    }

    pub fn user_async(name: String, params: Arc<Vec<Pattern>>, body: Arc<Vec<Statement>>, captured: Arc<Scope>) -> Self {
        Self { name, params, body, captured: Some(captured), native: None, kind: 0, is_async: true, prototype: Arc::new(Mutex::new(JsObject::new())), props: Mutex::new(BTreeMap::new()), parent_ctor: None, is_generator: false, proxy: None, private_fields: Vec::new(), is_arrow: false, is_strict: false }
    }

    /// Stage 63 (generators): `function* name(params) { body }`.
    pub fn user_gen(name: String, params: Arc<Vec<Pattern>>, body: Arc<Vec<Statement>>, captured: Arc<Scope>) -> Self {
        Self { name, params, body, captured: Some(captured), native: None, kind: 0, is_async: false, prototype: Arc::new(Mutex::new(JsObject::new())), props: Mutex::new(BTreeMap::new()), parent_ctor: None, is_generator: true, proxy: None, private_fields: Vec::new(), is_arrow: false, is_strict: false }
    }

    pub fn native(name: &str, kind: u32, f: NativeFn) -> Self {
        Self {
            name: String::from(name),
            params: Arc::new(Vec::new()),
            body: Arc::new(Vec::new()),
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
            is_arrow: false,
            is_strict: false,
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
            is_arrow: self.is_arrow,
            is_strict: self.is_strict,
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
    pub ctor: Option<(Arc<Vec<Pattern>>, Arc<Vec<Statement>>)>,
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
    pub params: Arc<Vec<Pattern>>,
    pub body: Arc<Vec<Statement>>,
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
    /// Live DOM iterator: (spec, kind) kind 0=values 1=keys
    /// 2=entries; entries recomputed on each next().
    pub live: Option<(CollectionSpec, u8)>,
    /// Live classList iterator: (element path, kind).
    pub live_class_list: Option<(String, u8)>,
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
    /// MutationObserver delivery (observer id).
    MutationDelivery { observer_id: u64 },
}

/// One queued MutationRecord.
#[derive(Clone)]
pub struct MutationRecordData {
    pub type_: String,
    pub target: Value,
    pub added: Vec<Value>,
    pub removed: Vec<Value>,
    pub previous_sibling: Option<Value>,
    pub next_sibling: Option<Value>,
    pub attribute_name: Option<String>,
    pub attribute_namespace: Option<String>,
    pub old_value: Option<String>,
}

#[derive(Clone)]
pub struct MutationRegistration {
    pub target_path: String,
    pub child_list: bool,
    pub attributes: bool,
    pub character_data: bool,
    pub subtree: bool,
    pub attribute_old_value: bool,
    pub character_data_old_value: bool,
    pub attribute_filter: Option<Vec<String>>,
}

pub struct MutationObserverState {
    pub id: u64,
    pub callback: Value,
    pub observer_obj: Value,
    pub records: Vec<MutationRecordData>,
    pub registrations: Vec<MutationRegistration>,
    pub scheduled: bool,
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
    pub consts: Mutex<alloc::collections::BTreeSet<String>>,
    pub parent: Option<Arc<Scope>>,
    /// Function / global / module scope: `var` declarations
    /// define here, not in the enclosing block scope (a `var`
    /// inside an if/else block must survive the block — WPT
    /// classList tests lost `var res` declared in an else
    /// branch to block-scope pop).
    pub is_var_scope: bool,
}

impl Scope {
    pub fn new(parent: Option<Arc<Scope>>) -> Arc<Scope> {
        Arc::new(Scope { vars: Mutex::new(BTreeMap::new()), consts: Mutex::new(alloc::collections::BTreeSet::new()), parent, is_var_scope: false })
    }

    pub fn var_scope(parent: Option<Arc<Scope>>) -> Arc<Scope> {
        Arc::new(Scope { vars: Mutex::new(BTreeMap::new()), consts: Mutex::new(alloc::collections::BTreeSet::new()), parent, is_var_scope: true })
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

    pub fn is_const(&self, name: &str) -> bool {
        if self.consts.lock().contains(name) { return true; }
        match &self.parent { Some(p) => p.is_const(name), None => false }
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
    BreakLabel(String),
    ContinueLabel(String),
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
    // True truncation toward zero (the `as` cast saturates).
    // Subtracting 1 for negatives here made this a floor, and
    // floor_js then subtracted again: Math.floor(-123.4) gave
    // -125, so hash-style rand() returned values above 1 and
    // colour-table lookups in Capy Kart came back undefined.
    (n as i64) as f64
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
    let mut e = (exp as i64).unsigned_abs();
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

/// sin via range reduction + Taylor (core has no trig here).
fn sin_approx(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() {
        return f64::NAN;
    }
    const PI: f64 = core::f64::consts::PI;
    let mut r = x % (2.0 * PI);
    if r > PI {
        r -= 2.0 * PI;
    } else if r < -PI {
        r += 2.0 * PI;
    }
    // Fold to [-PI/2, PI/2] for series accuracy.
    let (r, sign) = if r > PI / 2.0 {
        (PI - r, 1.0)
    } else if r < -PI / 2.0 {
        (-PI - r, 1.0)
    } else {
        (r, 1.0)
    };
    let r2 = r * r;
    let mut term = r;
    let mut sum = r;
    for i in 1..10 {
        term *= -r2 / ((2 * i) as f64 * (2 * i + 1) as f64);
        sum += term;
    }
    sign * sum
}

fn cos_approx(x: f64) -> f64 {
    sin_approx(x + core::f64::consts::FRAC_PI_2)
}

/// atan via argument reduction: atan(x) = PI/2 - atan(1/x) for
/// x > 1, half-angle atan(x) = 2*atan(x/(1+sqrt(1+x^2))) twice,
/// then Taylor.
fn atan_approx(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x.is_infinite() {
        return if x > 0.0 { core::f64::consts::FRAC_PI_2 } else { -core::f64::consts::FRAC_PI_2 };
    }
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let mut v = x.abs();
    if v > 1.0 {
        v = 1.0 / v;
        // atan(|x|) = PI/2 - atan(1/|x|)
        let inner = atan_small(v);
        return sign * (core::f64::consts::FRAC_PI_2 - inner);
    }
    sign * atan_small(v)
}

fn atan_small(mut v: f64) -> f64 {
    // Two half-angle reductions bring v <= 1 down to <= 0.2.
    for _ in 0..2 {
        v = v / (1.0 + sqrt_approx(1.0 + v * v));
    }
    let v2 = v * v;
    let mut term = v;
    let mut sum = v;
    for i in 1..10 {
        term *= -v2;
        sum += term / (2 * i + 1) as f64;
    }
    4.0 * sum
}

fn asin_approx(x: f64) -> f64 {
    if x.is_nan() || x.abs() > 1.0 {
        return f64::NAN;
    }
    atan_approx(x / sqrt_approx(1.0 - x * x))
}

fn cbrt_approx(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x == 0.0 {
        return x;
    }
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs();
    let mut y = exp_approx(ln_approx(ax) / 3.0);
    for _ in 0..4 {
        y = (2.0 * y + ax / (y * y)) / 3.0;
    }
    sign * y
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
    const LN2: f64 = core::f64::consts::LN_2;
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
    const LN2: f64 = core::f64::consts::LN_2;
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
                if let Some(ms) = o.date_ms {
                    return date_to_string(ms);
                }
                if let Some(t) = &o.typed {
                    if t.elem != 255 {
                        let vals = typed_values(t);
                        return vals.iter().map(|v| fmt_number(*v)).collect::<Vec<_>>().join(",");
                    }
                }
                // Error instances stringify as "Name: message".
                if let Some(Value::String(msg)) = o.properties.get("message") {
                    let name_prop = o.properties.get("name").cloned()
                        .or_else(|| o.ctor.clone().map(Value::String));
                    if let Some(Value::String(name)) = name_prop {
                        if name.ends_with("Error") || name == "DOMException" {
                            return if msg.is_empty() {
                                name.clone()
                            } else {
                                alloc::format!("{}: {}", name, msg)
                            };
                        }
                    }
                }
                if let Some(re) = &o.regex {
                    let re = re.lock();
                    return alloc::format!("/{}/{}", re.compiled.pattern, re.compiled.flags_string());
                }
                match &o.dom {
                    Some(DomRef::Element(_)) => String::from("[object HTML Element]"),
                    Some(DomRef::Document) => String::from("[object HTMLDocument]"),
                    Some(DomRef::Window) => String::from("[object Window]"),
                    Some(DomRef::TextNode(_)) => String::from("[object Text]"),
                    _ => match o.ctor.as_deref() {
                        Some(name) => alloc::format!("[object {}]", name),
                        None => String::from("[object Object]"),
                    },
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
            Value::Object(o) => o.lock().date_ms.unwrap_or(f64::NAN),
            Value::Array(_) | Value::Function(_) | Value::Symbol(_, _) => f64::NAN,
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

/// Attach static properties to a native constructor function
/// (`Array.from`, `Object.keys`, ...). Slice A: Array/Object are
/// callable constructors, not plain objects — apps call
/// `Array(n)` / `Object(x)` directly.
/// The effective prototype object of a constructor: the
/// assigned `Ctor.prototype` if script replaced it (three.js:
/// `Material.prototype = Object.assign(Object.create(...), {...})`),
/// else the built-in prototype object.
fn function_prototype(f: &Function) -> Arc<Mutex<JsObject>> {
    match f.props.lock().get("prototype") {
        Some(Value::Object(o)) => o.clone(),
        _ => f.prototype.clone(),
    }
}

fn with_props(value: Value, props: Vec<(String, Value)>) -> Value {
    if let Value::Function(f) = &value {
        let mut map = f.props.lock();
        for (k, v) in props {
            map.insert(k, v);
        }
    }
    value
}

/// Make an array value.
fn make_array(items: Vec<Value>) -> Value {
    Value::Array(Arc::new(Mutex::new(items)))
}

/// Evaluation context: the scope stack, the DOM, the console output
/// buffer, and the RNG state. One context lives per page (owned by
/// `Browser`, created on navigate) so functions and globals survive
/// across all `<script>` blocks of that page, in order.
/// One live WebSocket: JS object + wire transport. Polled from
/// `pump_timers` (the desktop/browser poll loop), never blocking.
pub struct WsEntry {
    obj: Value,
    stream: Option<crate::net::http::websocket::WsStream>,
    opened: bool,
    /// Code/reason we sent in close(), for the close event when
    /// the peer just drops the transport.
    sent_close: Option<(u16, String)>,
}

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
    /// Viewport size for window.innerWidth/innerHeight, matchMedia
    /// and geometry fallbacks. The mod slice may set these from
    /// the real browser window size (`set_viewport`).
    pub viewport_width: f64,
    pub viewport_height: f64,
    /// Path of the focused element (`document.activeElement`).
    active_path: Option<String>,
    /// In-page clipboard text (navigator.clipboard / execCommand).
    clipboard: String,
    /// URL.createObjectURL registry: url -> Blob value.
    object_urls: BTreeMap<String, Value>,
    next_object_url: u32,
    /// Recorded canvas ops by canvas element path, for render.
    canvas_ops: BTreeMap<String, Arc<Mutex<Vec<CanvasOp>>>>,
    /// Current transform [a,b,c,d,e,f] + save stack per canvas,
    /// tracked at record time so a full-canvas fill/clear at
    /// identity can drop the previous frame's ops.
    canvas_transforms: BTreeMap<String, ([f64; 6], Vec<[f64; 6]>)>,
    /// Current selection: (anchor path, anchor offset, focus
    /// path, focus offset, anchor-is-text, focus-is-text).
    selection: Option<(String, usize, String, usize, bool, bool)>,
    /// execCommand toggle state (bold/italic/underline/...).
    exec_state: BTreeMap<String, bool>,
    /// Set by window.print(); the mod slice may consume it.
    pub print_requested: bool,
    /// Slice A: label of the loop statement about to run.
    pending_loop_label: Option<String>,
    /// Whether the last dispatched click was preventDefault-ed
    /// (so mod can skip link navigation).
    pub last_click_prevented: bool,
    /// TK2-04: steps executed by the current script block / event
    /// handler, against MAX_STEPS below. An infinite loop used to
    /// wedge the whole system (the interpreter runs on the kernel's
    /// main thread, so nothing else — heartbeat, desktop, ESC — could
    /// run until QEMU was killed). The budget aborts the script with
    /// a hard error instead; it is reset at each entry point.
    steps: u64,
    /// Strict mode of currently executing code.
    strict: bool,
    /// While binding a `var` declaration, define() targets the
    /// nearest var scope instead of the current block scope.
    var_define: bool,
    /// Intrinsic error prototypes by name (not looked up via
    /// globals, which user code may overwrite).
    error_protos: BTreeMap<String, Arc<Mutex<JsObject>>>,
    /// Intrinsic eval function value, for direct-eval detection.
    eval_fn: Option<Value>,
    /// Live WebSockets (transport in net::http::websocket).
    websockets: Vec<WsEntry>,
    /// MutationObservers created in this context.
    mutation_observers: Vec<MutationObserverState>,
    next_observer_id: u64,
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
// Slice A: 200k was below real app init (mahjong board setup
// alone exceeds it while finishing in ~0.2s on host). 10M still
// bounds a genuine infinite loop to seconds, not forever.
const MAX_STEPS: u64 = 10_000_000;

impl JsContext {
    pub fn new() -> Self {
        let global = Scope::var_scope(None);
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
            viewport_width: 1024.0,
            viewport_height: 768.0,
            active_path: None,
            clipboard: String::new(),
            object_urls: BTreeMap::new(),
            next_object_url: 1,
            canvas_ops: BTreeMap::new(),
            canvas_transforms: BTreeMap::new(),
            selection: None,
            exec_state: BTreeMap::new(),
            print_requested: false,
            pending_loop_label: None,
            last_click_prevented: false,
            strict: false,
            var_define: false,
            error_protos: BTreeMap::new(),
            eval_fn: None,
            websockets: Vec::new(),
            mutation_observers: Vec::new(),
            next_observer_id: 1,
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
        // Progress petting: a long but finite script (sheet.html
        // init builds ~2,700 DOM nodes) must not trip the 120 s
        // watchdog. This cannot mask a true infinite loop
        // forever — MAX_STEPS still aborts it, just later than
        // the watchdog would have rebooted the machine.
        if self.steps & 0xFFF == 0 {
            crate::drivers::timer::watchdog_kick();
            if self.steps % 1_000_000 == 0 {
                println!("[js] progress: {} steps, {} ms elapsed",
                         self.steps, crate::drivers::timer::elapsed_ms());
            }
        }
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
        ctx.define_global("window", Value::Object(win.clone()));
        ctx.define_global("self", Value::Object(win.clone()));
        ctx.define_global("globalThis", Value::Object(win.clone()));
        ctx.define_global("document", Value::Object(doc));
        // Window event-target methods are also bare globals in
        // browsers (addEventListener(...) with no receiver);
        // testharness.js and much real code rely on it. Bind
        // `this` to the window wrapper.
        for (name, kind) in [("addEventListener", 12u32),
                             ("removeEventListener", 13),
                             ("dispatchEvent", 60)] {
            let f = native_fn(name, kind, native_dom_method);
            if let Value::Function(func) = &f {
                func.props.lock().insert(
                    String::from("__bound_this"),
                    Value::Object(win.clone()));
            }
            ctx.define_global(name, f);
        }
        // Stage 70: read-only location snapshot of the page URL.
        // `set_base_url` refreshes it (mod sets the URL after
        // construction); `window.location` is computed fresh.
        let loc = url_object(&ctx.base_url.clone());
        ctx.define_global("location", loc);
        // `window.window === window`, `window.document === document`.
        ctx.window_obj.as_ref().unwrap().lock().set("window", Value::Object(ctx.window_obj.as_ref().unwrap().clone()));
        ctx.window_obj.as_ref().unwrap().lock().set("document", Value::Object(ctx.document_obj.as_ref().unwrap().clone()));
        ctx
    }

    /// Set the page URL (base for relative fetch/XHR and the
    /// `location` object). Mod slice: call this instead of
    /// assigning `base_url` directly so `location` stays fresh.
    pub fn set_base_url(&mut self, url: &str) {
        self.base_url = String::from(url);
        let loc = url_object(url);
        self.define_global("location", loc);
    }

    /// Set the viewport size reported as window.innerWidth /
    /// innerHeight and used by geometry fallbacks.
    pub fn set_viewport(&mut self, width: f64, height: f64) {
        if width > 0.0 {
            self.viewport_width = width;
        }
        if height > 0.0 {
            self.viewport_height = height;
        }
    }

    /// Path of the focused element, if any (for the desktop
    /// slice to route key input and draw a focus outline).
    pub fn active_element_path(&self) -> Option<String> {
        self.active_path.clone()
    }

    /// Recorded canvas 2D ops for the canvas at `path`, in call
    /// order (render slice: replay these; see `CanvasOp`).
    pub fn canvas_ops(&self, path: &str) -> Vec<CanvasOp> {
        match self.canvas_ops.get(path) {
            Some(ops) => ops.lock().clone(),
            None => Vec::new(),
        }
    }

    /// Paths of canvases with recorded ops.
    pub fn canvas_paths(&self) -> Vec<String> {
        self.canvas_ops.keys().cloned().collect()
    }


    pub fn make_error(&self, name: &str, msg: String) -> Value {
        let obj = Arc::new(Mutex::new(JsObject::new()));
        {
            let mut o = obj.lock();
            o.ctor = Some(String::from(name));
            o.proto = self.error_protos.get(name).cloned()
                .or_else(|| self.error_protos.get("Error").cloned());
            o.set("message", Value::String(msg.clone()));
            o.set("name", Value::String(String::from(name)));
            if let Some(c) = self.global.get(name) {
                o.set("constructor", c);
            }
            o.set("stack", Value::String(if msg.is_empty() {
                String::from(name)
            } else {
                alloc::format!("{}: {}", name, msg)
            }));
        }
        Value::Object(obj)
    }
    pub fn throw_error(&self, name: &str, msg: String) -> JsErr {
        JsErr::Throw(self.make_error(name, msg))
    }
    /// DOMException with a specific name (InvalidStateError,
    /// SyntaxError, ...): `name` is the code name, the
    /// constructor/prototype are DOMException, so both
    /// `e.name` and `e instanceof DOMException` hold.
    pub fn dom_exception(&self, name: &str, msg: String) -> JsErr {
        let obj = Arc::new(Mutex::new(JsObject::new()));
        {
            let mut o = obj.lock();
            o.ctor = Some(String::from("DOMException"));
            o.proto = self.error_protos.get("DOMException").cloned()
                .or_else(|| self.error_protos.get("Error").cloned());
            o.set("message", Value::String(msg.clone()));
            o.set("name", Value::String(String::from(name)));
            // Legacy DOMException.code (assert_throws_dom and
            // older code read it) and e.constructor identity.
            o.set("code", Value::Number(dom_exception_code(name) as f64));
            if let Some(c) = self.global.get("DOMException") {
                o.set("constructor", c);
            }
            o.set("stack", Value::String(alloc::format!("{}: {}", name, msg)));
        }
        JsErr::Throw(Value::Object(obj))
    }
    pub fn type_error(&self, msg: &str) -> JsErr {
        self.throw_error("TypeError", String::from(msg))
    }

    pub fn eval_code(&mut self, code: &str, direct: bool) -> Result<Value, JsErr> {
        let mut tokenizer = Tokenizer::new(code.as_bytes());
        let tokens = tokenizer.tokenize();
        let mut parser = Parser::new(tokens);
        let stmts = parser.parse().map_err(|_| {
            self.throw_error("SyntaxError", String::from("Invalid or unexpected token"))
        })?;
        let prev_strict = self.strict;
        let directive = has_use_strict(&stmts);
        self.strict = directive || (direct && prev_strict);
        let saved = self.scopes.len();
        if direct && self.strict {
            self.push_scope();
        } else if !direct {
            self.scopes.truncate(1);
        }
        self.hoist_vars(&stmts);
        let r = self.eval_statements(&stmts);
        self.scopes.truncate(saved);
        self.strict = prev_strict;
        match r {
            Ok(Flow::Normal(v)) => Ok(v),
            Ok(Flow::Throw(v)) => Err(JsErr::Throw(v)),
            Ok(_) => Err(self.throw_error("SyntaxError", String::from("Illegal return/break/continue in eval"))),
            Err(e) => Err(e),
        }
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
        let eval_fn = native_fn("eval", 0, native_eval);
        self.eval_fn = Some(eval_fn.clone());
        self.define_global("eval", eval_fn);
        self.define_global("Function", native_fn("Function", 0, native_function_ctor));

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
            (String::from("sin"), native_fn("sin", 11, native_math)),
            (String::from("cos"), native_fn("cos", 12, native_math)),
            (String::from("tan"), native_fn("tan", 13, native_math)),
            (String::from("asin"), native_fn("asin", 14, native_math)),
            (String::from("acos"), native_fn("acos", 15, native_math)),
            (String::from("atan"), native_fn("atan", 16, native_math)),
            (String::from("atan2"), native_fn("atan2", 17, native_math)),
            (String::from("hypot"), native_fn("hypot", 18, native_math)),
            (String::from("log"), native_fn("log", 19, native_math)),
            (String::from("log2"), native_fn("log2", 20, native_math)),
            (String::from("log10"), native_fn("log10", 21, native_math)),
            (String::from("exp"), native_fn("exp", 22, native_math)),
            (String::from("cbrt"), native_fn("cbrt", 23, native_math)),
            (String::from("sinh"), native_fn("sinh", 24, native_math)),
            (String::from("cosh"), native_fn("cosh", 25, native_math)),
            (String::from("tanh"), native_fn("tanh", 26, native_math)),
            (String::from("expm1"), native_fn("expm1", 27, native_math)),
            (String::from("log1p"), native_fn("log1p", 28, native_math)),
            (String::from("fround"), native_fn("fround", 29, native_math)),
            (String::from("clz32"), native_fn("clz32", 30, native_math)),
            (String::from("imul"), native_fn("imul", 31, native_math)),
            (String::from("LN2"), Value::Number(core::f64::consts::LN_2)),
            (String::from("LN10"), Value::Number(core::f64::consts::LN_10)),
            (String::from("LOG2E"), Value::Number(core::f64::consts::LOG2_E)),
            (String::from("LOG10E"), Value::Number(core::f64::consts::LOG10_E)),
            (String::from("SQRT2"), Value::Number(core::f64::consts::SQRT_2)),
            (String::from("SQRT1_2"), Value::Number(core::f64::consts::FRAC_1_SQRT_2)),
        ]);
        self.define_global("Math", math);

        // JSON.
        let json = make_object(vec![
            (String::from("stringify"), native_fn("stringify", 0, native_json)),
            (String::from("parse"), native_fn("parse", 1, native_json)),
        ]);
        self.define_global("JSON", json);

        // Object (callable constructor, kind 91 in native_ctor).
        let object = with_props(native_fn("Object", 91, native_ctor), vec![
            (String::from("name"), Value::String(String::from("Object"))),
            (String::from("keys"), native_fn("keys", 0, native_object)),
            (String::from("values"), native_fn("values", 1, native_object)),
            (String::from("entries"), native_fn("entries", 2, native_object)),
            (String::from("assign"), native_fn("assign", 3, native_object)),
            (String::from("fromEntries"), native_fn("fromEntries", 4, native_object)),
            (String::from("hasOwn"), native_fn("hasOwn", 5, native_object)),
            (String::from("freeze"), native_fn("freeze", 6, native_object)),
            (String::from("seal"), native_fn("seal", 7, native_object)),
            (String::from("preventExtensions"), native_fn("preventExtensions", 20, native_object)),
            (String::from("isFrozen"), native_fn("isFrozen", 8, native_object)),
            (String::from("is"), native_fn("is", 9, native_object)),
            (String::from("getPrototypeOf"), native_fn("getPrototypeOf", 10, native_object)),
            (String::from("setPrototypeOf"), native_fn("setPrototypeOf", 11, native_object)),
            (String::from("defineProperty"), native_fn("defineProperty", 12, native_object)),
            (String::from("defineProperties"), native_fn("defineProperties", 13, native_object)),
            (String::from("getOwnPropertyDescriptor"), native_fn("getOwnPropertyDescriptor", 14, native_object)),
            (String::from("getOwnPropertyDescriptors"), native_fn("getOwnPropertyDescriptors", 15, native_object)),
            (String::from("create"), native_fn("create", 16, native_object)),
            (String::from("getOwnPropertyNames"), native_fn("getOwnPropertyNames", 17, native_object)),
            (String::from("isExtensible"), native_fn("isExtensible", 18, native_object)),
            (String::from("isSealed"), native_fn("isSealed", 19, native_object)),
        ]);
        self.define_global("Object", object);

        // Array (callable constructor, kind 90 in native_ctor).
        let array = with_props(native_fn("Array", 90, native_ctor), vec![
            (String::from("name"), Value::String(String::from("Array"))),
            (String::from("isArray"), native_fn("isArray", 0, native_array_static)),
            (String::from("from"), native_fn("from", 1, native_array_static)),
            (String::from("of"), native_fn("of", 2, native_array_static)),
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
        for name in ["URLSearchParams", "TextEncoder", "TextDecoder"] {
            self.define_global(name, make_object(vec![
                (String::from("name"), Value::String(String::from(name))),
            ]));
        }
        self.install_web_globals();
        self.populate_builtin_prototypes();
    }

    /// Fill Array/String/Number/Boolean/Object prototype objects
    /// with their methods, so `Array.prototype.slice.call(...)`,
    /// `Object.prototype.toString.call(...)` and friends work —
    /// instance method access is synthesized in get_member, but
    /// the prototype objects themselves were empty (found by
    /// WPT: every testharness subtest failed on `.call`).
    fn populate_builtin_prototypes(&mut self) {
        fn fill(ctx: &JsContext, ctor: &str, methods: Vec<(&str, Value)>) {
            if let Value::Function(f) = ctx.get(ctor) {
                let proto = function_prototype(&f);
                let mut obj = proto.lock();
                for (name, v) in methods {
                    obj.set(name, v);
                }
                obj.set("constructor", Value::Function(f.clone()));
            }
        }
        let array_names = ["push","pop","shift","unshift","slice","join",
            "indexOf","includes","map","filter","forEach","reduce",
            "reverse","concat","sort","find","findIndex","some","every",
            "splice","flat","flatMap","at","fill","copyWithin",
            "reduceRight","findLast","findLastIndex","entries","keys",
            "values","toReversed","toSorted","with"];
        fill(self, "Array", array_names.iter().map(|n| {
            (*n, native_fn(n, array_method_kind(n).unwrap_or(0),
                           native_array_method))
        }).collect());
        let string_names = ["charAt","charCodeAt","slice","substring",
            "indexOf","includes","startsWith","endsWith","toUpperCase",
            "toLowerCase","trim","split","replace","repeat","concat",
            "at","match","matchAll","search","padStart","padEnd",
            "replaceAll","trimStart","trimEnd","localeCompare",
            "codePointAt","normalize","substr","lastIndexOf"];
        // @@iterator and the WebIDL iterable methods of
        // NodeList/DOMTokenList/HTMLCollection are
        // Array.prototype's own functions (identity matters).
        if let Value::Function(array_ctor) = self.get("Array") {
            let array_proto = function_prototype(&array_ctor);
            let values_fn = array_proto.lock().properties
                .get("values").cloned();
            if let Some(v) = &values_fn {
                array_proto.lock().set("Symbol(Symbol.iterator)", v.clone());
            }
            for iface in ["NodeList", "DOMTokenList", "HTMLCollection"] {
                if let Value::Function(f) = self.get(iface) {
                    let proto = f.prototype.clone();
                    for m in ["forEach", "entries", "keys", "values"] {
                        if iface == "HTMLCollection" {
                            break;
                        }
                        if let Some(mv) = array_proto.lock().properties
                            .get(m).cloned()
                        {
                            proto.lock().set(m, mv);
                        }
                    }
                    if let Some(v) = &values_fn {
                        proto.lock().set(
                            "Symbol(Symbol.iterator)", v.clone());
                    }
                }
            }
        }
        fill(self, "String", string_names.iter().map(|n| {
            (*n, native_fn(n, string_method_kind(n).unwrap_or(0),
                           native_string_method))
        }).collect());
        fill(self, "Number", vec![
            ("toString", native_fn("toString", 0, native_number_method)),
            ("toFixed", native_fn("toFixed", 1, native_number_method)),
            ("valueOf", native_fn("valueOf", 2, native_number_method)),
            ("toPrecision", native_fn("toPrecision", 3, native_number_method)),
            ("toExponential", native_fn("toExponential", 4, native_number_method)),
            ("toLocaleString", native_fn("toLocaleString", 0, native_number_method)),
        ]);
        fill(self, "Boolean", vec![
            ("toString", native_fn("toString", 0, native_bool_method)),
            ("valueOf", native_fn("valueOf", 1, native_bool_method)),
        ]);
        fill(self, "Object", vec![
            ("toString", native_fn("toString", 0, native_object_proto)),
            ("valueOf", native_fn("valueOf", 1, native_object_proto)),
            ("hasOwnProperty", native_fn("hasOwnProperty", 2, native_object_proto)),
            ("isPrototypeOf", native_fn("isPrototypeOf", 3, native_object_proto)),
            ("propertyIsEnumerable", native_fn("propertyIsEnumerable", 4, native_object_proto)),
        ]);
    }

    /// Slice A globals: Date/Error/typed arrays/Blob/DOMParser/
    /// navigator/window-ish helpers the office apps and games
    /// need at init. Constructors are native functions (kind =
    /// constructor id, see `native_ctor`); `new X(...)` reaches
    /// them through the generic construct path, which creates
    /// `this` with X.prototype linked — so `instanceof` and
    /// `class Sub extends Error` (super(msg) calls the native
    /// with the instance as `this`) both work.
    fn install_web_globals(&mut self) {
        // String / Number statics live in the function props.
        if let Value::Function(f) = self.get("String") {
            let mut props = f.props.lock();
            props.insert(String::from("fromCharCode"), native_fn("fromCharCode", 0, native_string_static));
            props.insert(String::from("fromCodePoint"), native_fn("fromCodePoint", 1, native_string_static));
            props.insert(String::from("raw"), native_fn("raw", 2, native_string_static));
        }
        if let Value::Function(f) = self.get("Number") {
            let mut props = f.props.lock();
            props.insert(String::from("isInteger"), native_fn("isInteger", 0, native_number_static));
            props.insert(String::from("isNaN"), native_fn("isNaN", 1, native_number_static));
            props.insert(String::from("isFinite"), native_fn("isFinite", 2, native_number_static));
            props.insert(String::from("parseInt"), native_fn("parseInt", 3, native_number_static));
            props.insert(String::from("parseFloat"), native_fn("parseFloat", 4, native_number_static));
            props.insert(String::from("isSafeInteger"), native_fn("isSafeInteger", 5, native_number_static));
            props.insert(String::from("MAX_SAFE_INTEGER"), Value::Number(9007199254740991.0));
            props.insert(String::from("MIN_SAFE_INTEGER"), Value::Number(-9007199254740991.0));
            props.insert(String::from("MAX_VALUE"), Value::Number(f64::MAX));
            props.insert(String::from("MIN_VALUE"), Value::Number(5e-324));
            props.insert(String::from("EPSILON"), Value::Number(f64::EPSILON));
            props.insert(String::from("POSITIVE_INFINITY"), Value::Number(f64::INFINITY));
            props.insert(String::from("NEGATIVE_INFINITY"), Value::Number(f64::NEG_INFINITY));
            props.insert(String::from("NaN"), Value::Number(f64::NAN));
        }
        // Error family (real constructors; prototype.name set so
        // instances read the right name through the chain).
        for (name, kind) in [
            ("Error", 0u32), ("TypeError", 1), ("RangeError", 2),
            ("SyntaxError", 3), ("ReferenceError", 4),
            ("EvalError", 5), ("URIError", 6), ("AggregateError", 7),
            ("DOMException", 8),
        ] {
            let ctor = native_fn(name, kind, native_ctor);
            if let Value::Function(f) = &ctor {
                f.prototype.lock().set("name", Value::String(String::from(name)));
                f.prototype.lock().set("message", Value::String(String::new()));
                f.prototype.lock().set("toString", native_fn("toString", 0, native_error_tostring));
                if name != "Error" {
                    if let Some(ep) = self.error_protos.get("Error") {
                        f.prototype.lock().proto = Some(ep.clone());
                    }
                }
                self.error_protos.insert(String::from(name), f.prototype.clone());
            }
            self.define_global(name, ctor);
        }
        // Date with now/parse/UTC statics.
        let date_ctor = native_fn("Date", 10, native_ctor);
        if let Value::Function(f) = &date_ctor {
            let mut props = f.props.lock();
            props.insert(String::from("now"), native_fn("now", 0, native_date_static));
            props.insert(String::from("parse"), native_fn("parse", 1, native_date_static));
            props.insert(String::from("UTC"), native_fn("UTC", 2, native_date_static));
        }
        self.define_global("Date", date_ctor);
        // Binary data.
        self.define_global("ArrayBuffer", native_fn("ArrayBuffer", 40, native_ctor));
        self.define_global("DataView", native_fn("DataView", 41, native_ctor));
        for (name, elem) in TYPED_ARRAY_NAMES {
            let ctor = native_fn(name, 50 + elem as u32, native_ctor);
            if let Value::Function(f) = &ctor {
                f.props.lock().insert(
                    String::from("BYTES_PER_ELEMENT"),
                    Value::Number(typed_elem_size(elem) as f64),
                );
                f.props.lock().insert(String::from("from"), native_fn("from", 100 + elem as u32, native_typed_static));
                f.props.lock().insert(String::from("of"), native_fn("of", 200 + elem as u32, native_typed_static));
            }
            self.define_global(name, ctor);
        }
        // Blob / File / streams / compression. CompressionStream
        // is real (stored-block deflate; inflate via image.rs),
        // so apps take the deflate path and keep the stored
        // entry when it does not shrink — their fallback logic
        // is preserved either way.
        self.define_global("Blob", native_fn("Blob", 20, native_ctor));
        self.define_global("File", native_fn("File", 21, native_ctor));
        self.define_global("FileReader", native_fn("FileReader", 22, native_ctor));
        self.define_global("DOMParser", native_fn("DOMParser", 23, native_ctor));
        self.define_global("XMLSerializer", native_fn("XMLSerializer", 24, native_ctor));
        self.define_global("Image", native_fn("Image", 25, native_ctor));
        self.define_global("Event", native_fn("Event", 26, native_ctor));
        self.define_global("CustomEvent", native_fn("CustomEvent", 27, native_ctor));
        self.define_global("MouseEvent", native_fn("MouseEvent", 28, native_ctor));
        self.define_global("KeyboardEvent", native_fn("KeyboardEvent", 29, native_ctor));
        self.define_global("PointerEvent", native_fn("PointerEvent", 28, native_ctor));
        self.define_global("CompressionStream", native_fn("CompressionStream", 67, native_ctor));
        self.define_global("DecompressionStream", native_fn("DecompressionStream", 68, native_ctor));
        self.define_global("Response", native_fn("Response", 62, native_ctor));
        self.define_global("Headers", native_fn("Headers", 63, native_ctor));
        self.define_global("ReadableStream", native_fn("ReadableStream", 64, native_ctor));
        self.define_global("WritableStream", native_fn("WritableStream", 65, native_ctor));
        self.define_global("TransformStream", native_fn("TransformStream", 66, native_ctor));
        self.define_global("AudioContext", native_fn("AudioContext", 70, native_ctor));
        self.define_global("webkitAudioContext", native_fn("webkitAudioContext", 70, native_ctor));
        self.define_global("IntersectionObserver", native_fn("IntersectionObserver", 71, native_ctor));
        self.define_global("ResizeObserver", native_fn("ResizeObserver", 72, native_ctor));
        self.define_global("MutationObserver", native_fn("MutationObserver", 73, native_ctor));
        // URL constructor (new URL handled in eval_new) + object URLs.
        let url_ctor = native_fn("URL", 80, native_ctor);
        if let Value::Function(f) = &url_ctor {
            let mut props = f.props.lock();
            props.insert(String::from("createObjectURL"), native_fn("createObjectURL", 0, native_object_url));
            props.insert(String::from("revokeObjectURL"), native_fn("revokeObjectURL", 1, native_object_url));
        }
        self.define_global("URL", url_ctor);
        self.define_global("FormData", native_fn("FormData", 81, native_ctor));
        let ws_ctor = native_fn("WebSocket", 82, native_ctor);
        if let Value::Function(f) = &ws_ctor {
            let mut props = f.props.lock();
            props.insert(String::from("CONNECTING"), Value::Number(0.0));
            props.insert(String::from("OPEN"), Value::Number(1.0));
            props.insert(String::from("CLOSING"), Value::Number(2.0));
            props.insert(String::from("CLOSED"), Value::Number(3.0));
        }
        self.define_global("WebSocket", ws_ctor);
        self.define_global("MessageEvent", native_fn("MessageEvent", 83, native_ctor));
        // DOM interface names: callable constructors (mostly
        // illegal to construct) with real .prototype objects,
        // so `HTMLCollection.prototype.item` identity holds.
        for name in [
            "Node", "Element", "HTMLElement", "HTMLCanvasElement",
            "HTMLInputElement", "HTMLTextAreaElement", "HTMLSelectElement",
            "HTMLAnchorElement", "HTMLImageElement", "HTMLButtonElement",
            "HTMLFormElement", "HTMLDivElement", "HTMLSpanElement",
            "HTMLDocument", "Window", "Attr", "CharacterData",
            "CanvasRenderingContext2D", "NamedNodeMap", "DOMStringMap",
            "MutationRecord", "EventTarget",
            "SVGElement", "MathMLElement",
        ] {
            self.define_global(name, native_fn(name, 200, native_ctor));
        }
        self.define_global("Document", native_fn("Document", 201, native_ctor));
        self.define_global("Text", native_fn("Text", 202, native_ctor));
        self.define_global("Comment", native_fn("Comment", 203, native_ctor));
        self.define_global("DocumentFragment",
            native_fn("DocumentFragment", 204, native_ctor));
        // Collection/token-list interfaces with prototype methods.
        for (name, methods) in [
            ("HTMLCollection", vec![
                ("item", native_fn("item", 0, native_collection_method)),
                ("namedItem", native_fn("namedItem", 1, native_collection_method)),
            ]),
            ("NodeList", vec![
                ("item", native_fn("item", 0, native_collection_method)),
                ("forEach", native_fn("forEach", 2, native_collection_method)),
                ("entries", native_fn("entries", 3, native_collection_method)),
                ("keys", native_fn("keys", 4, native_collection_method)),
                ("values", native_fn("values", 5, native_collection_method)),
            ]),
            ("DOMTokenList", vec![
                ("add", native_fn("add", 0, native_classlist_method)),
                ("remove", native_fn("remove", 1, native_classlist_method)),
                ("toggle", native_fn("toggle", 2, native_classlist_method)),
                ("contains", native_fn("contains", 3, native_classlist_method)),
                ("replace", native_fn("replace", 4, native_classlist_method)),
                ("item", native_fn("item", 5, native_classlist_method)),
                ("toString", native_fn("toString", 6, native_classlist_method)),
                ("forEach", native_fn("forEach", 7, native_classlist_method)),
                ("entries", native_fn("entries", 8, native_classlist_method)),
                ("keys", native_fn("keys", 9, native_classlist_method)),
                ("values", native_fn("values", 10, native_classlist_method)),
            ]),
        ] {
            let f = native_fn(name, 200, native_ctor);
            if let Value::Function(func) = &f {
                for (mname, m) in methods {
                    func.prototype.lock().set(mname, m);
                }
            }
            self.define_global(name, f);
        }
        // Node constants on the Node interface object itself.
        if let Some(Value::Function(node_iface)) = self.global.get("Node") {
            let mut props = node_iface.props.lock();
            for (name, n) in [
                ("ELEMENT_NODE", 1.0), ("ATTRIBUTE_NODE", 2.0),
                ("TEXT_NODE", 3.0), ("CDATA_SECTION_NODE", 4.0),
                ("ENTITY_REFERENCE_NODE", 5.0), ("ENTITY_NODE", 6.0),
                ("PROCESSING_INSTRUCTION_NODE", 7.0),
                ("COMMENT_NODE", 8.0), ("DOCUMENT_NODE", 9.0),
                ("DOCUMENT_TYPE_NODE", 10.0),
                ("DOCUMENT_FRAGMENT_NODE", 11.0),
                ("NOTATION_NODE", 12.0),
                ("DOCUMENT_POSITION_DISCONNECTED", 1.0),
                ("DOCUMENT_POSITION_PRECEDING", 2.0),
                ("DOCUMENT_POSITION_FOLLOWING", 4.0),
                ("DOCUMENT_POSITION_CONTAINS", 8.0),
                ("DOCUMENT_POSITION_CONTAINED_BY", 16.0),
                ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32.0),
            ] {
                props.insert(String::from(name), Value::Number(n));
            }
        }
        self.define_global("NodeFilter", make_object(vec![
            (String::from("SHOW_ALL"), Value::Number(4294967295.0)),
            (String::from("SHOW_ELEMENT"), Value::Number(1.0)),
            (String::from("SHOW_TEXT"), Value::Number(4.0)),
            (String::from("SHOW_COMMENT"), Value::Number(128.0)),
            (String::from("FILTER_ACCEPT"), Value::Number(1.0)),
            (String::from("FILTER_REJECT"), Value::Number(2.0)),
            (String::from("FILTER_SKIP"), Value::Number(3.0)),
        ]));
        // navigator (no serviceWorker: `'serviceWorker' in
        // navigator` must stay false so apps skip registration).
        let clipboard = make_object(vec![
            (String::from("writeText"), native_fn("writeText", 0, native_clipboard)),
            (String::from("readText"), native_fn("readText", 1, native_clipboard)),
            (String::from("read"), native_fn("read", 2, native_clipboard)),
            (String::from("write"), native_fn("write", 3, native_clipboard)),
        ]);
        let navigator = make_object(vec![
            (String::from("userAgent"), Value::String(String::from(
                "Mozilla/5.0 (LenaOS; x86_64) AppleWebKit/537.36 (KHTML, like Gecko) LenaOS/1.0 Safari/537.36"))),
            (String::from("appName"), Value::String(String::from("Netscape"))),
            (String::from("appVersion"), Value::String(String::from("5.0 (LenaOS)"))),
            (String::from("platform"), Value::String(String::from("LenaOS"))),
            (String::from("vendor"), Value::String(String::new())),
            (String::from("language"), Value::String(String::from("en-GB"))),
            (String::from("languages"), make_array(vec![
                Value::String(String::from("en-GB")), Value::String(String::from("en"))])),
            (String::from("hardwareConcurrency"), Value::Number(4.0)),
            (String::from("maxTouchPoints"), Value::Number(0.0)),
            (String::from("onLine"), Value::Boolean(true)),
            (String::from("cookieEnabled"), Value::Boolean(true)),
            (String::from("clipboard"), clipboard),
            (String::from("sendBeacon"), native_fn("sendBeacon", 0, native_beacon)),
            (String::from("vibrate"), native_fn("vibrate", 0, native_noop_bool)),
        ]);
        self.define_global("navigator", navigator);
        // Dialogs / window helpers as globals too.
        self.define_global("alert", native_fn("alert", 0, native_window_method));
        self.define_global("confirm", native_fn("confirm", 1, native_window_method));
        self.define_global("prompt", native_fn("prompt", 2, native_window_method));
        self.define_global("print", native_fn("print", 3, native_window_method));
        self.define_global("requestAnimationFrame", native_fn("requestAnimationFrame", 20, native_global_fn));
        self.define_global("cancelAnimationFrame", native_fn("cancelAnimationFrame", 21, native_global_fn));
        self.define_global("getComputedStyle", native_fn("getComputedStyle", 22, native_global_fn));
        self.define_global("structuredClone", native_fn("structuredClone", 23, native_global_fn));
        self.define_global("setImmediate", native_fn("setImmediate", 24, native_global_fn));
        self.define_global("clearImmediate", native_fn("clearImmediate", 11, native_global_fn));
        self.define_global("getSelection", native_fn("getSelection", 25, native_global_fn));
        self.define_global("scrollTo", native_fn("scrollTo", 26, native_global_fn));
        self.define_global("scrollBy", native_fn("scrollBy", 26, native_global_fn));
        self.define_global("open", native_fn("open", 27, native_global_fn));
        self.define_global("close", native_fn("close", 28, native_global_fn));
        self.define_global("focus", native_fn("focus", 28, native_global_fn));
        self.define_global("blur", native_fn("blur", 28, native_global_fn));
        self.define_global("postMessage", native_fn("postMessage", 29, native_global_fn));
        self.define_global("NaN", Value::Number(f64::NAN));
        self.define_global("Infinity", Value::Number(f64::INFINITY));
        self.define_global("undefined", Value::Undefined);
        // performance / crypto / CSS.escape.
        self.define_global("performance", make_object(vec![
            (String::from("now"), native_fn("now", 0, native_performance)),
            (String::from("timeOrigin"), Value::Number(now_ms())),
        ]));
        self.define_global("crypto", make_object(vec![
            (String::from("getRandomValues"), native_fn("getRandomValues", 0, native_crypto)),
            (String::from("randomUUID"), native_fn("randomUUID", 1, native_crypto)),
        ]));
        self.define_global("CSS", make_object(vec![
            (String::from("escape"), native_fn("escape", 0, native_css_global)),
            (String::from("supports"), native_fn("supports", 1, native_css_global)),
        ]));
        self.define_global("screen", make_object(vec![
            (String::from("width"), Value::Number(1024.0)),
            (String::from("height"), Value::Number(768.0)),
            (String::from("availWidth"), Value::Number(1024.0)),
            (String::from("availHeight"), Value::Number(768.0)),
            (String::from("colorDepth"), Value::Number(24.0)),
            (String::from("pixelDepth"), Value::Number(24.0)),
        ]));
        // window / self / globalThis exist even without a DOM;
        // with_dom reuses the same wrapper and adds document.
        let win = self.window_wrapper();
        self.define_global("window", Value::Object(win.clone()));
        self.define_global("self", Value::Object(win.clone()));
        self.define_global("globalThis", Value::Object(win));
    }

    /// Current scope.
    fn current_scope(&self) -> Arc<Scope> {
        self.scopes.last().unwrap().clone()
    }

    pub fn define(&mut self, name: &str, value: Value) {
        if self.var_define {
            let mut scope = self.current_scope();
            loop {
                if scope.is_var_scope {
                    scope.vars.lock().insert(String::from(name), value);
                    return;
                }
                match &scope.parent {
                    Some(p) => scope = p.clone(),
                    None => {
                        scope.vars.lock().insert(String::from(name), value);
                        return;
                    }
                }
            }
        }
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
        let prev_strict = self.strict;
        self.strict = has_use_strict(&stmts);
        self.hoist_vars(&stmts);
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
        self.strict = prev_strict;
        self.drain_microtasks();
        outcome
    }

    /// Evaluate a statement list in the current scope. Returns the
    /// first non-`Normal` flow (return / break / continue / throw),
    /// or `Normal(last value)`.
    /// Slice A: function declarations hoist — apps call helpers
    /// declared further down the same script/block/function
    /// (sheet.html `makeSheet`, three.js `Yh`). Define them in
    /// the current scope before running the statement list.
    fn hoist_vars(&mut self, stmts: &[Statement]) {
        fn collect(stmts: &[Statement], out: &mut Vec<String>) {
            for stmt in stmts {
                match stmt {
                    Statement::Decl(_, true, decls) => {
                        for d in decls {
                            match d {
                                Declarator::Name(n, _) => out.push(n.clone()),
                                Declarator::Pattern(pat, _) => pattern_names(pat, out),
                            }
                        }
                    }
                    Statement::Block(b) => collect(b, out),
                    Statement::If(_, a, b) => {
                        collect(core::slice::from_ref(a.as_ref()), out);
                        if let Some(b) = b { collect(core::slice::from_ref(b.as_ref()), out); }
                    }
                    Statement::While(_, b) | Statement::DoWhile(b, _)
                    | Statement::Labeled(_, b) => collect(core::slice::from_ref(b.as_ref()), out),
                    Statement::For { init, body, .. } => {
                        if let Some(i) = init { collect(core::slice::from_ref(i.as_ref()), out); }
                        collect(core::slice::from_ref(body.as_ref()), out);
                    }
                    Statement::ForIn { body, .. } => collect(core::slice::from_ref(body.as_ref()), out),
                    Statement::Switch { cases, .. } => {
                        for (_, body) in cases { collect(body, out); }
                    }
                    Statement::Try { block, catch_block, finally_block, .. } => {
                        collect(block, out);
                        if let Some(b) = catch_block { collect(b, out); }
                        if let Some(b) = finally_block { collect(b, out); }
                    }
                    Statement::ExportDecl(inner) => collect(core::slice::from_ref(inner.as_ref()), out),
                    _ => {}
                }
            }
        }
        let mut names = Vec::new();
        collect(stmts, &mut names);
        for n in names {
            if self.current_scope().vars.lock().get(&n).is_none() {
                self.define(&n, Value::Undefined);
            }
        }
    }

    fn hoist_functions(&mut self, stmts: &[Statement]) {
        for stmt in stmts {
            if let Statement::FunctionDecl(name, params, body, is_async, is_generator) = stmt {
                let mut func = if *is_generator {
                    Function::user_gen(name.clone(), params.clone(), body.clone(),
                                       self.current_scope())
                } else if *is_async {
                    Function::user_async(name.clone(), params.clone(), body.clone(),
                                         self.current_scope())
                } else {
                    Function::user(name.clone(), params.clone(), body.clone(),
                                   self.current_scope())
                };
                func.is_strict = self.strict || has_use_strict(body);
                self.define(name, Value::Function(Arc::new(func)));
            }
        }
    }

    fn eval_statements(&mut self, stmts: &[Statement]) -> Result<Flow, JsErr> {
        self.hoist_functions(stmts);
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
                Microtask::MutationDelivery { observer_id } => {
                    self.deliver_mutations(observer_id);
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
                    if event == "__ws_open" {
                        if let Value::Object(o) = &obj {
                            o.lock().set("readyState", Value::Number(1.0));
                        }
                        let ev = self.make_event("open", obj.clone());
                        let _ = self.fire_at_node(&obj, &ev, "open");
                    } else if event == "__ws_fail" {
                        if let Value::Object(o) = &obj {
                            o.lock().set("readyState", Value::Number(3.0));
                        }
                        for type_ in ["error", "close"] {
                            let ev = self.make_event(type_, obj.clone());
                            if type_ == "close" {
                                if let Value::Object(eo) = &ev {
                                    eo.lock().set("code", Value::Number(1006.0));
                                    eo.lock().set("reason", Value::String(String::new()));
                                    eo.lock().set("wasClean", Value::Boolean(false));
                                }
                            }
                            let _ = self.fire_at_node(&obj, &ev, type_);
                        }
                    } else {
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
        self.hoist_functions(body);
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

    /// Drive live WebSockets: deliver messages/close, fire
    /// events. Non-blocking; returns true if anything happened.
    pub fn poll_websockets(&mut self) -> bool {
        use crate::net::http::websocket::WsMessage;
        if self.websockets.is_empty() {
            return false;
        }
        let mut active = false;
        let mut i = 0;
        while i < self.websockets.len() {
            // Drain all complete messages for this socket.
            loop {
                let msg = match self.websockets[i].stream.as_mut() {
                    Some(st) => st.poll_message(),
                    None => None,
                };
                let Some(msg) = msg else { break };
                active = true;
                let obj = self.websockets[i].obj.clone();
                match msg {
                    WsMessage::Text(text) => {
                        let ev = self.make_event("message", obj.clone());
                        if let Value::Object(eo) = &ev {
                            eo.lock().ctor = Some(String::from("MessageEvent"));
                            eo.lock().set("data", Value::String(text));
                            eo.lock().set("origin", Value::String(
                                origin_of(&self.base_url)));
                        }
                        let _ = self.fire_at_node(&obj, &ev, "message");
                    }
                    WsMessage::Binary(data) => {
                        let binary_type = match &obj {
                            Value::Object(o) => o.lock().get("binaryType").to_string(),
                            _ => String::from("blob"),
                        };
                        let value = if binary_type == "arraybuffer" {
                            make_array_buffer(data)
                        } else {
                            make_blob(self, data, "")
                        };
                        let ev = self.make_event("message", obj.clone());
                        if let Value::Object(eo) = &ev {
                            eo.lock().ctor = Some(String::from("MessageEvent"));
                            eo.lock().set("data", value);
                            eo.lock().set("origin", Value::String(
                                origin_of(&self.base_url)));
                        }
                        let _ = self.fire_at_node(&obj, &ev, "message");
                    }
                    WsMessage::Close(code, reason) => {
                        let sent = self.websockets[i].sent_close.clone();
                        let (code, reason, clean) = if code == 1005 {
                            match sent {
                                Some((c, r)) => (c, r, true),
                                None => (1005, reason, true),
                            }
                        } else {
                            (code, reason, true)
                        };
                        self.finish_websocket(i, code, &reason, clean, false);
                        break;
                    }
                    WsMessage::Failed => {
                        self.finish_websocket(i, 1006, "", false, true);
                        break;
                    }
                }
                if i >= self.websockets.len() {
                    break;
                }
            }
            // finish_websocket removes the entry; only advance
            // when this socket is still present.
            if i < self.websockets.len()
                && self.websockets[i].stream.is_some()
            {
                i += 1;
            }
        }
        if active {
            self.drain_microtasks();
        }
        active
    }

    fn finish_websocket(&mut self, i: usize, code: u16, reason: &str,
                        clean: bool, error_first: bool) {
        if i >= self.websockets.len() {
            return;
        }
        let entry = self.websockets.remove(i);
        let obj = entry.obj;
        if let Value::Object(o) = &obj {
            o.lock().set("readyState", Value::Number(3.0));
        }
        if error_first {
            let ev = self.make_event("error", obj.clone());
            let _ = self.fire_at_node(&obj, &ev, "error");
        }
        let ev = self.make_event("close", obj.clone());
        if let Value::Object(eo) = &ev {
            eo.lock().ctor = Some(String::from("CloseEvent"));
            eo.lock().set("code", Value::Number(code as f64));
            eo.lock().set("reason", Value::String(String::from(reason)));
            eo.lock().set("wasClean", Value::Boolean(clean));
        }
        let _ = self.fire_at_node(&obj, &ev, "close");
    }

    fn ws_entry_mut(&mut self, obj: &Value) -> Option<&mut WsEntry> {
        self.websockets.iter_mut().find(|e| values_same_object(&e.obj, obj))
    }

    pub fn pump_timers(&mut self) -> bool {
        let ws_active = self.poll_websockets();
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
            return ws_active;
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
    /// Continuation chunk of a template literal (after a
    /// substitution) — distinct so tagged-template parsing
    /// does not mistake it for a new template start.
    TemplateChunk(String, bool),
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

    /// Consume one UTF-8 char (slice A: byte-as-char mangled
    /// non-ASCII in strings/templates/regexes, e.g. the math
    /// symbols in math.html). Invalid bytes become U+FFFD.
    fn next_utf8(&mut self) -> Option<char> {
        let first = *self.input.get(self.pos)?;
        if first < 0x80 {
            self.pos += 1;
            return Some(first as char);
        }
        let len = if first >= 0xF0 { 4 } else if first >= 0xE0 { 3 }
                  else if first >= 0xC0 { 2 } else { 1 };
        let end = (self.pos + len).min(self.input.len());
        match core::str::from_utf8(&self.input[self.pos..end]) {
            Ok(text) => {
                let c = text.chars().next().unwrap_or('\u{FFFD}');
                self.pos = end;
                Some(c)
            }
            Err(_) => {
                self.pos += 1;
                Some('\u{FFFD}')
            }
        }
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
            } else if ch >= 0x80 {
                match self.next_utf8() {
                    Some(c) if c.is_alphanumeric() => ident.push(c),
                    _ => break,
                }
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
            } else if let Some(c) = self.next_utf8() {
                s.push(c);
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
        let mut first_chunk = true;
        loop {
            match self.peek() {
                None => {
                    if first_chunk { out.push(Token::TemplateText(lit, false)); } else { out.push(Token::TemplateChunk(lit, false)); }
                    break;
                }
                Some(b'`') => {
                    self.next();
                    if first_chunk { out.push(Token::TemplateText(lit, false)); } else { out.push(Token::TemplateChunk(lit, false)); }
                    break;
                }
                Some(b'$') if self.peek_at(1) == Some(b'{') => {
                    self.next();
                    self.next();
                    if first_chunk { out.push(Token::TemplateText(core::mem::take(&mut lit), true)); } else { out.push(Token::TemplateChunk(core::mem::take(&mut lit), true)); }
                    first_chunk = false;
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
                Some(_) => {
                    if let Some(c) = self.next_utf8() {
                        lit.push(c);
                    }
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
            _ if ch.is_ascii_alphabetic() || ch == b'_' || ch == b'$' || ch >= 0x80 => {
                let ident = self.read_identifier();
                if KEYWORDS.contains(&ident.as_str()) {
                    Some(Token::Keyword(ident))
                } else {
                    Some(Token::Identifier(ident))
                }
            }
            _ => {
                // Operators: try 3-char, then 2-char, then 1-char.
                if self.input[self.pos..].starts_with(b">>>=") {
                    self.pos += 4;
                    return Some(Token::Operator(String::from(">>>=")));
                }
                let three = if self.pos + 2 < self.input.len() {
                    core::str::from_utf8(&self.input[self.pos..self.pos + 3]).unwrap_or("")
                } else {
                    ""
                };
                if ["===", "!==", "**=", "<<=", ">>=", ">>>", "||=", "&&=", "??="].contains(&three) {
                    self.pos += 3;
                    return Some(Token::Operator(String::from(three)));
                }
                let two = if self.pos + 1 < self.input.len() {
                    core::str::from_utf8(&self.input[self.pos..self.pos + 2]).unwrap_or("")
                } else {
                    ""
                };
                // `?.` optional chaining, but not when a digit
                // follows (`a?.5:3` is a ternary with .5).
                if two == "?." && !self.peek_at(2).map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    self.pos += 2;
                    return Some(Token::Operator(String::from("?.")));
                }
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
            | Some(Token::TemplateChunk(_, _))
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
                    let e = self.next_utf8()?;
                    pattern.push(e);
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
                    if let Some(ch) = self.next_utf8() {
                        pattern.push(ch);
                    }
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
        let mut last_kick_bucket = 0usize;
        loop {
            // Pet the watchdog on big inputs (three.min.js is
            // 590 KB): tokenizing is bounded by input length.
            let bucket = self.pos >> 15;
            if bucket != last_kick_bucket {
                last_kick_bucket = bucket;
                crate::drivers::timer::watchdog_kick();
            }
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
    Decl(bool, bool, Vec<Declarator>),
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
    Break(Option<String>),
    Continue(Option<String>),
    /// Slice A: `label: statement` (three.js labelled blocks).
    Labeled(String, Box<Statement>),
    Block(Vec<Statement>),
    /// (name, params, body, is_async, is_generator). Stage 63:
    /// `function*` — calling one returns a generator object.
    FunctionDecl(String, Arc<Vec<Pattern>>, Arc<Vec<Statement>>, bool, bool),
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
    /// Slice A: `{[expr]: value}` computed property — only
    /// meaningful as an entry value inside `Object` (key is the
    /// empty string there); evaluation elsewhere is a TypeError.
    ComputedProp(Box<Expr>, Box<Expr>),
    /// Slice A: `{get name() {}}` / `{set name(v) {}}` accessor
    /// in an object literal (bool = is_get); same placement rule
    /// as ComputedProp.
    AccessorProp(bool, String, Box<Expr>),
    Function {
        name: Option<String>,
        params: Arc<Vec<Pattern>>,
        body: Arc<Vec<Statement>>,
        is_async: bool,
        /// Stage 63 (generators): `function*`.
        is_generator: bool,
    },
    Arrow {
        params: Arc<Vec<Pattern>>,
        body: Arc<Vec<Statement>>,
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
    /// Optional chain: base + steps; a nullish value at an
    /// optional step short-circuits the whole chain to undefined.
    Chain(Box<Expr>, Vec<ChainStep>),
    Sequence(Vec<Expr>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone)]
pub enum ChainStep {
    Member(String, bool),
    Index(Box<Expr>, bool),
    Call(Vec<Expr>, bool),
}

pub fn has_use_strict(stmts: &[Statement]) -> bool {
    for stmt in stmts {
        match stmt {
            Statement::Expr(Expr::String(s)) => {
                if s == "use strict" { return true; }
            }
            _ => break,
        }
    }
    false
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
            if self.pos & 0x1FFF == 0 {
                crate::drivers::timer::watchdog_kick();
            }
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
                    let label = match self.peek().clone() {
                        Token::Identifier(n) => { self.next(); Some(n) }
                        _ => None,
                    };
                    self.eat_semicolon();
                    Ok(Statement::Break(label))
                }
                "continue" => {
                    self.next();
                    let label = match self.peek().clone() {
                        Token::Identifier(n) => { self.next(); Some(n) }
                        _ => None,
                    };
                    self.eat_semicolon();
                    Ok(Statement::Continue(label))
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
            Token::Identifier(name)
                if matches!(self.peek_at(1), Token::Colon) =>
            {
                let name = name.clone();
                self.next(); // label
                self.next(); // ':'
                let inner = self.parse_statement()?;
                Ok(Statement::Labeled(name, Box::new(inner)))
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
        let is_const = self.is_kw("const");
        let is_var = self.is_kw("var");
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
        Ok(Statement::Decl(is_const, is_var, decls))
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
        Ok(Statement::FunctionDecl(name, Arc::new(params), Arc::new(body), is_async, is_generator))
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
            let is_const = self.is_kw("const");
            let is_var = self.is_kw("var");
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
                return self.parse_for_rest(Some(Box::new(Statement::Decl(is_const, is_var, decls))));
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
            return self.parse_for_rest(Some(Box::new(Statement::Decl(is_const, is_var, decls))));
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
                    def.ctor = Some((Arc::new(params), Arc::new(body)));
                } else {
                    def.methods.push(ClassMethod { name, kind, params: Arc::new(params), body: Arc::new(body), is_async, is_generator, is_private });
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
                | Token::TemplateChunk(_, _)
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
        Ok(Expr::Arrow { params: Arc::new(params), body: Arc::new(body), is_async, is_generator: false })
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
            return Ok(Expr::Function { name, params: Arc::new(params), body: Arc::new(body), is_async: true, is_generator: false });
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
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "**=" | "&=" | "|=" | "^=" | "<<=" | ">>=" | ">>>=" | "||=" | "&&=" | "??=" => Some(op),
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
        // Once an optional step appears, the rest of the chain is
        // collected as ChainSteps so a nullish short-circuit skips
        // every later step (including argument/index evaluation).
        let mut chain: Option<Vec<ChainStep>> = None;
        // Steps before the first optional step are folded into
        // `expr` as before, BUT a folded member call loses its
        // receiver for `a.b?.()`. So also record every step;
        // when an optional step appears, rebuild the chain from
        // the primary expression.
        let primary = expr.clone();
        let mut all_steps: Vec<ChainStep> = Vec::new();
        loop {
            if self.is_op("?.") {
                if matches!(&primary, Expr::Identifier(n) if n == "super" || n == "import") {
                    return Err(BrowserError::JsError);
                }
                self.next();
                if chain.is_none() {
                    chain = Some(core::mem::take(&mut all_steps));
                    expr = primary.clone();
                }
                let steps = chain.as_mut().unwrap();
                match self.peek() {
                    Token::LParen => {
                        self.next();
                        let args = self.parse_args()?;
                        self.expect(Token::RParen)?;
                        steps.push(ChainStep::Call(args, true));
                    }
                    Token::LBracket => {
                        self.next();
                        let index = self.parse_expr()?;
                        self.expect(Token::RBracket)?;
                        steps.push(ChainStep::Index(Box::new(index), true));
                    }
                    _ => {
                        let name = match self.next() {
                            Token::Identifier(n) => n,
                            Token::Keyword(n) => n,
                            Token::PrivateName(n) => alloc::format!("#{}", n),
                            _ => return Err(BrowserError::JsError),
                        };
                        steps.push(ChainStep::Member(name, true));
                    }
                }
                continue;
            }
            match self.peek() {
                Token::LParen => {
                    self.next();
                    let args = self.parse_args()?;
                    self.expect(Token::RParen)?;
                    if chain.is_none() {
                        if let Expr::Identifier(n) = &expr {
                            if n == "import" {
                                if args.len() != 1 {
                                    return Err(BrowserError::JsError);
                                }
                                expr = Expr::DynamicImport(Box::new(args.into_iter().next().unwrap()));
                                continue;
                            }
                        }
                        all_steps.push(ChainStep::Call(args.clone(), false));
                        expr = Expr::Call(Box::new(expr), args);
                    } else {
                        chain.as_mut().unwrap().push(ChainStep::Call(args, false));
                    }
                }
                Token::Dot => {
                    self.next();
                    let name = match self.next() {
                        Token::Identifier(n) => n,
                        Token::Keyword(n) => n,
                        Token::PrivateName(n) => alloc::format!("#{}", n),
                        _ => return Err(BrowserError::JsError),
                    };
                    if chain.is_none() {
                        all_steps.push(ChainStep::Member(name.clone(), false));
                        expr = Expr::Member(Box::new(expr), name);
                    } else {
                        chain.as_mut().unwrap().push(ChainStep::Member(name, false));
                    }
                }
                Token::LBracket => {
                    self.next();
                    let index = self.parse_expr()?;
                    self.expect(Token::RBracket)?;
                    if chain.is_none() {
                        all_steps.push(ChainStep::Index(Box::new(index.clone()), false));
                        expr = Expr::Index(Box::new(expr), Box::new(index));
                    } else {
                        chain.as_mut().unwrap().push(ChainStep::Index(Box::new(index), false));
                    }
                }
                Token::TemplateText(_, _) => {
                    // Tagged template: tag`...` == tag(strings, ...exprs)
                    let tpl = self.parse_primary()?;
                    let args = match tpl {
                        Expr::Template(parts) => {
                            let mut strings = Vec::new();
                            let mut vals = Vec::new();
                            for (i, part) in parts.into_iter().enumerate() {
                                if i % 2 == 0 { strings.push(part); } else { vals.push(part); }
                            }
                            let mut a = vec![Expr::Array(strings)];
                            a.extend(vals);
                            a
                        }
                        other => vec![other],
                    };
                    if chain.is_none() {
                        all_steps.push(ChainStep::Call(args.clone(), false));
                        expr = Expr::Call(Box::new(expr), args);
                    } else {
                        chain.as_mut().unwrap().push(ChainStep::Call(args, false));
                    }
                }
                _ => break,
            }
        }
        if let Some(steps) = chain {
            return Ok(Expr::Chain(Box::new(expr), steps));
        }
        Ok(expr)
    }

    /// Member-only chain (no calls): the callee of `new`.
    fn parse_member_only(&mut self) -> Result<Expr, BrowserError> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.is_op("?.") {
                return Err(BrowserError::JsError);
            }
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
                        Token::TemplateChunk(s, more2) => {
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
                    Ok(Expr::Function { name, params: Arc::new(params), body: Arc::new(body), is_async: false, is_generator })
                }
                _ => Err(BrowserError::JsError),
            },
            Token::Regex(pattern, flags) => Ok(Expr::Regex(pattern, flags)),
            Token::Identifier(name) => {
                if name == "class" {
                    let cname = match self.peek() {
                        Token::Identifier(n) if n != "extends" => {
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
                    // Slice A: computed key `{[expr]: v}` /
                    // `{[expr]() {}}`.
                    if matches!(self.peek(), Token::LBracket) {
                        self.next();
                        let key_expr = self.parse_assignment()?;
                        self.expect(Token::RBracket)?;
                        let value = if matches!(self.peek(), Token::LParen) {
                            self.next();
                            let params = self.parse_params()?;
                            self.expect(Token::RParen)?;
                            self.expect(Token::LBrace)?;
                            let body = self.parse_block_body()?;
                            Expr::Function {
                                name: None, params: Arc::new(params), body: Arc::new(body),
                                is_async: false, is_generator: is_gen_method,
                            }
                        } else {
                            self.expect(Token::Colon)?;
                            self.parse_assignment()?
                        };
                        props.push((String::new(), Expr::ComputedProp(
                            Box::new(key_expr), Box::new(value))));
                        if matches!(self.peek(), Token::Comma) {
                            self.next();
                        } else if !matches!(self.peek(), Token::RBrace) {
                            return Err(BrowserError::JsError);
                        }
                        continue;
                    }
                    let key = match self.next() {
                        Token::Identifier(n) | Token::String(n)
                        | Token::Keyword(n) => n,
                        Token::Number(n) => fmt_number(n),
                        _ => return Err(BrowserError::JsError),
                    };
                    // Slice A: `{get name() {}}` / `{set name(v) {}}`
                    // (but `{get: 1}`, `{get() {}}`, `{get}` stay
                    // ordinary properties named get/set).
                    if (key == "get" || key == "set")
                        && matches!(self.peek(),
                            Token::Identifier(_) | Token::String(_) | Token::Number(_))
                    {
                        let is_get = key == "get";
                        let name = match self.next() {
                            Token::Identifier(n) | Token::String(n)
                            | Token::Keyword(n) => n,
                            Token::Number(n) => fmt_number(n),
                            _ => return Err(BrowserError::JsError),
                        };
                        self.expect(Token::LParen)?;
                        let params = self.parse_params()?;
                        self.expect(Token::RParen)?;
                        self.expect(Token::LBrace)?;
                        let body = self.parse_block_body()?;
                        props.push((String::new(), Expr::AccessorProp(
                            is_get, name,
                            Box::new(Expr::Function {
                                name: None, params: Arc::new(params), body: Arc::new(body),
                                is_async: false, is_generator: false,
                            }))));
                        if matches!(self.peek(), Token::Comma) {
                            self.next();
                        } else if !matches!(self.peek(), Token::RBrace) {
                            return Err(BrowserError::JsError);
                        }
                        continue;
                    }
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
                            params: Arc::new(params),
                            body: Arc::new(body),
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
    fn eval_while(&mut self, cond: &Expr, body: &Statement, label: &Option<String>) -> Result<Flow, JsErr> {
        loop {
            let c = self.eval_expr(cond)?;
            if !c.is_truthy() {
                break;
            }
            match self.eval_statement(body)? {
                Flow::Normal(_) => {}
                Flow::Break => break,
                Flow::Continue => continue,
                Flow::BreakLabel(l) if Some(&l) == label.as_ref() => break,
                Flow::ContinueLabel(l) if Some(&l) == label.as_ref() => continue,
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal(Value::Undefined))
    }

    fn eval_do_while(&mut self, body: &Statement, cond: &Expr, label: &Option<String>) -> Result<Flow, JsErr> {
        loop {
            match self.eval_statement(body)? {
                Flow::Normal(_) => {}
                Flow::Break => break,
                Flow::Continue => {}
                Flow::BreakLabel(l) if Some(&l) == label.as_ref() => break,
                Flow::ContinueLabel(l) if Some(&l) == label.as_ref() => {}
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
        label: &Option<String>,
    ) -> Result<Flow, JsErr> {
        self.push_scope();
        let r = self.eval_for_inner(init, cond, update, body, label);
        self.pop_scope();
        r
    }

    fn eval_for_inner(
        &mut self,
        init: &Option<Box<Statement>>,
        cond: &Option<Expr>,
        update: &Option<Expr>,
        body: &Statement,
        label: &Option<String>,
    ) -> Result<Flow, JsErr> {
        let mut result = Flow::Normal(Value::Undefined);
        if let Some(init) = init {
            match self.eval_statement(init)? {
                Flow::Normal(_) => {}
                other => return Ok(other),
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
                Flow::BreakLabel(l) if Some(&l) == label.as_ref() => break,
                Flow::ContinueLabel(l) if Some(&l) == label.as_ref() => {}
                other => {
                    result = other;
                    break;
                }
            }
            if let Some(u) = update {
                self.eval_expr(u)?;
            }
        }
        Ok(result)
    }

    fn eval_for_in(
        &mut self,
        decl_pat: &Option<Pattern>,
        target: &Option<Expr>,
        iterable: &Expr,
        body: &Statement,
        is_of: bool,
        label: &Option<String>,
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
            self.enumerable_keys(&iter_val)?
                .into_iter()
                .map(Value::String)
                .collect()
        };
        self.push_scope();
        let r = self.eval_for_in_inner(decl_pat, target, body, is_of, label, items);
        self.pop_scope();
        r
    }

    fn eval_for_in_inner(
        &mut self,
        decl_pat: &Option<Pattern>,
        target: &Option<Expr>,
        body: &Statement,
        _is_of: bool,
        label: &Option<String>,
        items: Vec<Value>,
    ) -> Result<Flow, JsErr> {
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
                Flow::BreakLabel(l) if Some(&l) == label.as_ref() => break,
                Flow::ContinueLabel(l) if Some(&l) == label.as_ref() => continue,
                other => {
                    result = other;
                    break;
                }
            }
        }
        Ok(result)
    }

    fn eval_statement(&mut self, stmt: &Statement) -> Result<Flow, JsErr> {
        self.tick()?;
        match stmt {
            Statement::Decl(is_const, _is_var, decls) => {
                // Stage 63 (spread): a declarator is a plain name
                // or a pattern (`const {a, b} = obj`,
                // `let [x, y] = arr`).
                let prev_var_define = self.var_define;
                self.var_define = *_is_var;
                let decl_result = (|| -> Result<Flow, JsErr> {
                for d in decls {
                    match d {
                        Declarator::Name(name, init) => {
                            let value = match init {
                                Some(e) => self.eval_expr(e)?,
                                None => {
                                    if *_is_var
                                        && self.current_scope().get(name).is_some() {
                                        continue;
                                    }
                                    Value::Undefined
                                }
                            };
                            self.define(name, value);
                            if *is_const {
                                self.current_scope().consts.lock().insert(name.clone());
                            }
                        }
                        Declarator::Pattern(pat, init) => {
                            let value = self.eval_expr(init)?;
                            self.bind_pattern(pat, &value)?;
                            if *is_const {
                                let mut names = Vec::new();
                                pattern_names(pat, &mut names);
                                for n in names {
                                    self.current_scope().consts.lock().insert(n);
                                }
                            }
                        }
                    }
                }
                Ok(Flow::Normal(Value::Undefined))
                })();
                self.var_define = prev_var_define;
                decl_result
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
            Statement::Break(label) => Ok(match label {
                Some(l) => Flow::BreakLabel(l.clone()),
                None => Flow::Break,
            }),
            Statement::Continue(label) => Ok(match label {
                Some(l) => Flow::ContinueLabel(l.clone()),
                None => Flow::Continue,
            }),
            Statement::Labeled(name, inner) => {
                // A label on a loop is consumed by the loop
                // (break/continue); a label on a block/statement
                // consumes only `break name`.
                if matches!(inner.as_ref(),
                    Statement::While(..) | Statement::DoWhile(..)
                    | Statement::For { .. } | Statement::ForIn { .. })
                {
                    self.pending_loop_label = Some(name.clone());
                    let result = self.eval_statement(inner);
                    self.pending_loop_label = None;
                    result
                } else {
                    match self.eval_statement(inner)? {
                        Flow::BreakLabel(l) if &l == name => {
                            Ok(Flow::Normal(Value::Undefined))
                        }
                        other => Ok(other),
                    }
                }
            }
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
                let label = self.pending_loop_label.take();
                let result = self.eval_while(cond, body, &label);
                self.loop_depth -= 1;
                result
            }
            Statement::DoWhile(body, cond) => {
                self.loop_depth += 1;
                let label = self.pending_loop_label.take();
                let result = self.eval_do_while(body, cond, &label);
                self.loop_depth -= 1;
                result
            }
            Statement::For { init, cond, update, body } => {
                self.loop_depth += 1;
                let label = self.pending_loop_label.take();
                let result = self.eval_for(init, cond, update, body, &label);
                self.loop_depth -= 1;
                result
            }
            Statement::ForIn { decl_pat, target, iterable, body, is_of } => {
                self.loop_depth += 1;
                let label = self.pending_loop_label.take();
                let result = self.eval_for_in(decl_pat, target, iterable, body, *is_of, &label);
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
                let mut func = if *is_generator {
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
                };
                func.is_strict = self.strict || has_use_strict(body);
                self.define(name, Value::Function(Arc::new(func)));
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
                    return Err(self.throw_error("SyntaxError", String::from("export outside a module")));
                };
                let names: Vec<String> = match inner.as_ref() {
                    // Stage 63 (spread): a declaration can bind
                    // several names through a pattern.
                    Statement::Decl(_, _, decls) => {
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
                    return Err(self.throw_error("SyntaxError", String::from("export outside a module")));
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
                    return Err(self.throw_error("SyntaxError", String::from("export outside a module")));
                };
                self.record_export(&rec, "default", v);
                Ok(Flow::Normal(Value::Undefined))
            }
            // Stage 63 (modules): `export * from "url"` — every
            // export except `default`.
            Statement::ExportStar { source } => {
                let other = self.load_module(source)?;
                let Some(rec) = self.current_module.clone() else {
                    return Err(self.throw_error("SyntaxError", String::from("export outside a module")));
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
                if self.current_scope().is_const(name) {
                    return Err(self.throw_error("TypeError",
                        String::from("Assignment to constant variable")));
                }
                if self.current_scope().get(name).is_none() {
                    if self.strict {
                        return Err(self.throw_error("ReferenceError",
                            alloc::format!("{} is not defined", name)));
                    }
                    self.global.vars.lock().insert(name.clone(), value.clone());
                    return Ok(value);
                }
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
            Expr::Identifier(name) => {
                match self.current_scope().get(name) {
                    Some(v) => Ok(v),
                    None => Err(self.throw_error("ReferenceError",
                        alloc::format!("{} is not defined", name))),
                }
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
            ">>>=" => ">>>",
            _ => return Err(JsErr::Browser(BrowserError::JsError)),
        };
        self.eval_binary(base, old.clone(), rhs.clone())
    }

    fn eval_expr(&mut self, expr: &Expr) -> Result<Value, JsErr> {
        self.tick()?;
        match expr {
            Expr::Identifier(name) => {
                match self.current_scope().get(name) {
                    Some(v) => Ok(v),
                    None => Err(self.throw_error("ReferenceError",
                        alloc::format!("{} is not defined", name))),
                }
            }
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
            Expr::Spread(_) => Err(self.throw_error("TypeError", String::from("Spread syntax requires ...iterable"))),
            Expr::ComputedProp(..) | Expr::AccessorProp(..) => {
                Err(self.throw_error("TypeError", String::from("computed/accessor property outside object literal")))
            }
            // Stage 63 (private fields): `#x` as a value is a
            // TypeError — it is only meaningful as the left
            // operand of `in` (handled in the Binary arm).
            Expr::PrivateName(name) => Err(self.throw_error("TypeError", alloc::format!("Private field '{}' must be declared in an enclosing class",
                name
            ))),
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
                        if let Expr::Identifier(name) = operand.as_ref() {
                            if self.current_scope().get(name).is_none() {
                                return Ok(Value::String(String::from("undefined")));
                            }
                        }
                        let v = self.eval_expr(operand)?;
                        Ok(Value::String(String::from(v.type_of())))
                    }
                    "void" => {
                        self.eval_expr(operand)?;
                        Ok(Value::Undefined)
                    }
                    "delete" => {
                        if let Expr::Identifier(name) = operand.as_ref() {
                            if self.strict {
                                return Err(self.throw_error("SyntaxError",
                                    String::from("Delete of an unqualified identifier in strict mode")));
                            }
                            return Ok(Value::Boolean(
                                self.current_scope().get(name).is_none()));
                        }
                        match operand.as_ref() {
                            Expr::Member(obj_expr, prop) => {
                                let obj = self.eval_expr(obj_expr)?;
                                // A proxy's deleteProperty trap
                                // returning false is a TypeError.
                                if !self.delete_member(&obj, prop)? {
                                    if self.strict {
                                        return Err(self.throw_error("TypeError",
                                            alloc::format!("Cannot delete property '{}'", prop)));
                                    }
                                    return Ok(Value::Boolean(false));
                                }
                                Ok(Value::Boolean(true))
                            }
                            Expr::Index(obj_expr, idx_expr) => {
                                let obj = self.eval_expr(obj_expr)?;
                                let idx = self.eval_expr(idx_expr)?;
                                if !self.delete_index(&obj, &idx)? {
                                    if self.strict {
                                        return Err(self.throw_error("TypeError",
                                            String::from("Cannot delete property")));
                                    }
                                    return Ok(Value::Boolean(false));
                                }
                                Ok(Value::Boolean(true))
                            }
                            Expr::Chain(base, steps) => {
                                // delete a?.b: true if short-circuited,
                                // else delete final member/index.
                                let mut value = self.eval_expr(base)?;
                                for (i, step) in steps.iter().enumerate() {
                                    let last = i + 1 == steps.len();
                                    match step {
                                        ChainStep::Member(name, optional) => {
                                            if *optional && matches!(value, Value::Null | Value::Undefined) {
                                                return Ok(Value::Boolean(true));
                                            }
                                            if last {
                                                let ok = self.delete_member(&value, name)?;
                                                if !ok && self.strict {
                                                    return Err(self.throw_error("TypeError",
                                                        alloc::format!("Cannot delete property '{}'", name)));
                                                }
                                                return Ok(Value::Boolean(ok));
                                            }
                                            value = self.get_member(&value, name)?;
                                        }
                                        ChainStep::Index(idx_expr, optional) => {
                                            if *optional && matches!(value, Value::Null | Value::Undefined) {
                                                return Ok(Value::Boolean(true));
                                            }
                                            let idx = self.eval_expr(idx_expr)?;
                                            if last {
                                                let ok = self.delete_index(&value, &idx)?;
                                                if !ok && self.strict {
                                                    return Err(self.throw_error("TypeError",
                                                        String::from("Cannot delete property")));
                                                }
                                                return Ok(Value::Boolean(ok));
                                            }
                                            value = self.get_index(&value, &idx)?;
                                        }
                                        ChainStep::Call(args, optional) => {
                                            if *optional && matches!(value, Value::Null | Value::Undefined) {
                                                return Ok(Value::Boolean(true));
                                            }
                                            let arg_values = self.eval_args(args)?;
                                            value = self.call_value(&value, Value::Undefined, arg_values)?;
                                        }
                                    }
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
                    if n == "eval" {
                        let resolved = self.current_scope().get("eval");
                        let is_intrinsic = match (&resolved, &self.eval_fn) {
                            (Some(Value::Function(a)), Some(Value::Function(b))) =>
                                Arc::ptr_eq(a, b),
                            _ => false,
                        };
                        if is_intrinsic {
                            let arg_values = self.eval_args(args)?;
                            return match arg_values.first() {
                                Some(Value::String(code)) => {
                                    let code = code.clone();
                                    self.eval_code(&code, true)
                                }
                                Some(v) => Ok(v.clone()),
                                None => Ok(Value::Undefined),
                            };
                        }
                    }
                    if n == "super" {
                        let parent = self.super_stack.last().cloned().ok_or_else(|| {
                            self.throw_error("TypeError", String::from("super() called outside a derived constructor"))
                        })?;
                        let arg_values = self.eval_args(args)?;
                        let this_val = self.get("this");
                        return self.call_value(&parent, this_val, arg_values);
                    }
                }
                if let Expr::Member(obj_expr, prop) = callee.as_ref() {
                    if let Expr::Identifier(n) = obj_expr.as_ref() {
                        if n == "super" {
                            let parent = self.super_stack.last().cloned().ok_or_else(|| {
                                self.throw_error("TypeError", String::from("super used outside a derived constructor"))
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
                    Expr::Chain(base, steps) => {
                let mut value = self.eval_expr(base)?;
                let mut this_val = Value::Undefined;
                for step in steps {
                    match step {
                        ChainStep::Member(name, optional) => {
                            if *optional && matches!(value, Value::Null | Value::Undefined) {
                                return Ok(Value::Undefined);
                            }
                            this_val = value.clone();
                            value = self.get_member(&value, name)?;
                        }
                        ChainStep::Index(idx_expr, optional) => {
                            if *optional && matches!(value, Value::Null | Value::Undefined) {
                                return Ok(Value::Undefined);
                            }
                            let idx = self.eval_expr(idx_expr)?;
                            this_val = value.clone();
                            value = self.get_index(&value, &idx)?;
                        }
                        ChainStep::Call(args, optional) => {
                            if *optional && matches!(value, Value::Null | Value::Undefined) {
                                return Ok(Value::Undefined);
                            }
                            let arg_values = self.eval_args(args)?;
                            value = self.call_value(&value, this_val.clone(), arg_values)?;
                            this_val = Value::Undefined;
                        }
                    }
                }
                Ok(value)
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
                            for k in self.enumerable_keys(&v)? {
                                let pv = self.get_member(&v, &k)?;
                                obj.lock().set(&k, pv);
                            }
                        }
                        // Stage 63 (spread): `{a = 1}` as a value
                        // is a TypeError — it is only valid as a
                        // destructuring target.
                        Expr::Assign { .. } => {
                            return Err(self.throw_error("TypeError", String::from("Invalid shorthand property initializer")));
                        }
                        Expr::ComputedProp(key_expr, value_expr) => {
                            let k = self.eval_expr(key_expr)?.to_string();
                            let val = self.eval_expr(value_expr)?;
                            obj.lock().set(&k, val);
                        }
                        Expr::AccessorProp(is_get, name, func_expr) => {
                            let val = self.eval_expr(func_expr)?;
                            let mut borrowed = obj.lock();
                            if *is_get {
                                borrowed.getters.insert(name.clone(), val);
                            } else {
                                borrowed.setters.insert(name.clone(), val);
                            }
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
                let mut f = if *is_generator {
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
                f.is_strict = self.strict || has_use_strict(body);
                Ok(Value::Function(Arc::new(f)))
            }
            Expr::Arrow { params, body, is_async, is_generator } => {
                // Arrows close over the defining scope (and inherit
                // its `this` via the scope chain — "this" is looked
                // up as an ordinary binding, which is how the
                // captured value reaches the body).
                let mut f = if *is_async {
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
                f.is_arrow = true;
                f.is_strict = self.strict || has_use_strict(body);
                // Stage 63: arrows are never generators, but keep
                // the flag honest if one ever is parsed as such.
                let _ = is_generator;
                Ok(Value::Function(Arc::new(f)))
            }
            Expr::Assign { op, target, value } => {
                match op.as_deref() {
                    Some("||=") | Some("&&=") | Some("??=") => {
                        let old = self.read_target(target)?;
                        let take = match op.as_deref() {
                            Some("||=") => !old.is_truthy(),
                            Some("&&=") => old.is_truthy(),
                            _ => matches!(old, Value::Null | Value::Undefined),
                        };
                        if take {
                            let rhs = self.eval_expr(value)?;
                            self.assign_to(target, rhs)
                        } else {
                            Ok(old)
                        }
                    }
                    _ => {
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
                }
            }
            Expr::New(callee, args) => {
                let arg_values = self.eval_args(args)?;
                self.eval_new(callee, arg_values)
            }
            Expr::Await(operand, id) => {
                if !self.in_async_fn {
                    return Err(self.throw_error("TypeError", String::from("await is only valid in async functions")));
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
                                return Err(self.throw_error("TypeError", String::from("await inside a loop is not supported (re-running the loop would restart it)")));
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
                    return Err(self.throw_error("TypeError", String::from("yield is only valid in generator functions")));
                }
                let v = self.eval_expr(operand)?;
                self.gen_yield(v)
            }
            Expr::YieldStar(operand) => {
                if self.gen_run.is_none() {
                    return Err(self.throw_error("TypeError", String::from("yield is only valid in generator functions")));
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
                let target = function_prototype(f);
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
            ("Date", Value::Object(o)) => o.lock().date_ms.is_some(),
            ("ArrayBuffer", Value::Object(o)) => {
                o.lock().ctor.as_deref() == Some("ArrayBuffer")
            }
            ("Blob", Value::Object(o)) => {
                matches!(o.lock().ctor.as_deref(), Some("Blob") | Some("File"))
            }
            ("File", Value::Object(o)) => o.lock().ctor.as_deref() == Some("File"),
            ("DataView", Value::Object(o)) => {
                o.lock().typed.as_ref().map(|t| t.elem == 255).unwrap_or(false)
            }
            (n, Value::Object(o)) if n.ends_with("Error") => {
                o.lock().ctor.as_deref() == Some(n)
                    || (n == "Error" && o.lock().ctor.as_deref().map(|c| c.ends_with("Error")).unwrap_or(false))
            }
            ("Error", Value::Object(o)) => {
                // Proto chain already checked for function ctors;
                // this covers the name-object form.
                o.lock().ctor.as_deref().map(|c| c.ends_with("Error")).unwrap_or(false)
                    || o.lock().properties.contains_key("message")
            }
            ("Element" | "HTMLElement" | "Node", Value::Object(o)) => {
                matches!(o.lock().dom, Some(DomRef::Element(_)) | Some(DomRef::TextNode(_)))
            }
            ("Text", Value::Object(o)) => {
                matches!(o.lock().dom, Some(DomRef::TextNode(_)))
            }
            ("HTMLCanvasElement", Value::Object(o)) => {
                matches!(&o.lock().dom, Some(DomRef::Element(p))
                    if self.with_element(p, |e| e.tag == "canvas").unwrap_or(false))
            }
            ("HTMLInputElement", Value::Object(o)) => {
                matches!(&o.lock().dom, Some(DomRef::Element(p))
                    if self.with_element(p, |e| e.tag == "input").unwrap_or(false))
            }
            ("Document" | "HTMLDocument", Value::Object(o)) => {
                matches!(o.lock().dom, Some(DomRef::Document))
            }
            ("Window", Value::Object(o)) => {
                matches!(o.lock().dom, Some(DomRef::Window))
            }
            ("Event" | "CustomEvent" | "MouseEvent" | "KeyboardEvent",
             Value::Object(o)) => {
                o.lock().ctor.as_deref() == Some(name.as_str())
                    || o.lock().properties.contains_key("type")
                        && o.lock().properties.contains_key("preventDefault")
            }
            (typed_name, Value::Object(o))
                if TYPED_ARRAY_NAMES.iter().any(|(n, _)| *n == typed_name) =>
            {
                o.lock().ctor.as_deref() == Some(typed_name)
            }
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
            _ => Err(self.throw_error("TypeError", alloc::format!("{} is not a function",
                func_val.type_of()
            ))),
        }
    }

    /// Call a function value. User functions get a fresh scope whose
    /// parent is the scope the function was defined in (the closure);
    /// `this` and `arguments` are bound in it.
    fn call_function(&mut self, func: &Arc<Function>, this_val: Value, args: Vec<Value>) -> Result<Value, JsErr> {
        // Bound functions (Function.prototype.bind) carry their
        // this/args in props; they win over the call site's.
        let (this_val, args) = {
            let props = func.props.lock();
            match (props.get("__bound_this").cloned(), props.get("__bound_args").cloned()) {
                (Some(bt), Some(Value::Array(ba))) => {
                    let mut all = ba.lock().clone();
                    all.extend(args);
                    (bt, all)
                }
                _ => (this_val, args),
            }
        };
        let this_val = if func.is_arrow {
            func.captured.as_ref()
                .and_then(|scope| scope.get("this"))
                .unwrap_or(Value::Undefined)
        } else {
            this_val
        };
        if let Some(native) = func.native {
            return native(self, func.kind, this_val, args);
        }
        let prev_strict = self.strict;
        self.strict = func.is_strict;
        let this_val = if !func.is_strict && !func.is_arrow
            && matches!(this_val, Value::Null | Value::Undefined) {
            self.global.get("globalThis").unwrap_or(Value::Undefined)
        } else { this_val };
        if self.depth >= 200 {
            return Err(self.throw_error("RangeError",
                String::from("Maximum call stack size exceeded")));
        }
        // Stage 63 (generators): calling a `function*` returns a
        // generator object at once; the body runs (and re-runs) in
        // the generator driver, not here.
        if func.is_generator {
            self.strict = prev_strict;
            return Ok(make_generator(func.clone(), this_val, args));
        }
        // A synchronous or async function called from a generator
        // body does not inherit `yield` legality: save and clear
        // the generator run, restoring it on every exit below.
        let prev_gen = self.gen_run.take();
        self.depth += 1;
        let parent = func.captured.clone().unwrap_or_else(|| self.global.clone());
        let call_scope = Scope::var_scope(Some(parent));
        call_scope.vars.lock().insert(String::from("this"), this_val);
        call_scope
            .vars
            .lock()
            .insert(String::from("arguments"), make_array(args.clone()));
        let saved_scope_depth = self.scopes.len();
        self.scopes.push(call_scope.clone());
        // Stage 63 (spread): bind parameters (patterns, defaults,
        // rest). The call scope is already current, so a default
        // expression evaluates with earlier parameters visible.
        if let Err(e) = self.bind_params(&func.params, &args) {
            self.scopes.truncate(saved_scope_depth);
            self.depth -= 1;
            self.gen_run = prev_gen;
            self.strict = prev_strict;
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
            self.scopes.truncate(saved_scope_depth);
            if func.parent_ctor.is_some() {
                self.super_stack.pop();
            }
            self.depth -= 1;
            self.gen_run = prev_gen;
            self.strict = prev_strict;
            return Ok(promise_val);
        }
        // A synchronous function called from an async body does not
        // inherit `await` legality: save and clear the flag.
        let prev_async = self.in_async_fn;
        self.in_async_fn = false;
        self.hoist_vars(&func.body);
        self.hoist_functions(&func.body);
        let mut result = Value::Undefined;
        let mut flow = Flow::Normal(Value::Undefined);
        let mut body_err: Option<JsErr> = None;
        for stmt in func.body.iter() {
            let stmt_result = match self.eval_statement(stmt) {
                Ok(f) => f,
                Err(e) => { body_err = Some(e); break; }
            };
            match stmt_result {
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
                Flow::Break | Flow::Continue
                | Flow::BreakLabel(_) | Flow::ContinueLabel(_) => break,
            }
        }
        self.scopes.truncate(saved_scope_depth);
        if func.parent_ctor.is_some() {
            self.super_stack.pop();
        }
        self.depth -= 1;
        self.in_async_fn = prev_async;
        self.gen_run = prev_gen;
        self.strict = prev_strict;
        if let Some(e) = body_err {
            return Err(e);
        }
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
            Some((params, body)) => (params.clone(), (**body).clone()),
            None => {
                // Default constructor: a derived class calls
                // `super()` with no arguments.
                let body: Vec<Statement> = if base.is_some() {
                    vec![Statement::Expr(Expr::Call(
                        Box::new(Expr::Identifier(String::from("super"))),
                        Vec::new(),
                    ))]
                } else {
                    Vec::new()
                };
                (Arc::new(Vec::new()), body)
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
        let mut ctor_fn = Function::user(name.clone(), ctor_params, Arc::new(ctor_body), captured.clone());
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
            proto.lock().proto = Some(function_prototype(base_fn));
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
                    return Err(self.throw_error("TypeError", String::from("Symbol is not a constructor")));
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
            Err(self.throw_error("TypeError", alloc::format!("{} is not a constructor",
                func_val.type_of()
            )))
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
            return Err(self.throw_error("TypeError", String::from("yield is only valid in generator functions")));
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
                let dom = o.lock().dom.clone();
                match &dom {
                    Some(DomRef::Collection(spec)) => {
                        let spec = spec.clone();
                        return self.collection_entries(&spec);
                    }
                    Some(DomRef::ClassList(path)) => {
                        let path = path.clone();
                        return self.class_list(&path).into_iter()
                            .map(Value::String).collect();
                    }
                    _ => {}
                }
                let iter = o.lock().iter.clone();
                if let Some(it) = iter {
                    let is_live = {
                        let b = it.lock();
                        b.live.is_some() || b.live_class_list.is_some()
                    };
                    if is_live {
                        let mut out = Vec::new();
                        loop {
                            let r = native_iterator_method(
                                self, 0, v.clone(), Vec::new());
                            match r {
                                Ok(res) => {
                                    let done = self.get_member(&res, "done")
                                        .map(|d| d.is_truthy())
                                        .unwrap_or(true);
                                    if done {
                                        break;
                                    }
                                    if let Ok(val) =
                                        self.get_member(&res, "value")
                                    {
                                        out.push(val);
                                    }
                                    if out.len() > 1_000_000 {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        return out;
                    }
                }
                let borrowed = o.lock();
                if let Some(t) = &borrowed.typed {
                    if t.elem != 255 {
                        return typed_values(t).into_iter().map(Value::Number).collect();
                    }
                }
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
        let call_scope = Scope::var_scope(Some(parent));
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
        for stmt in func.body.iter() {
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
                Ok(Flow::Break) | Ok(Flow::Continue)
                | Ok(Flow::BreakLabel(_)) | Ok(Flow::ContinueLabel(_)) => break,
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
            self.throw_error("Error", alloc::format!("failed to load module {}", spec))
        })?;
        if !(200..300).contains(&resp.status) {
            return Err(self.throw_error("Error", alloc::format!("failed to load module {} (HTTP {})",
                spec, resp.status
            )));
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
        let scope = Scope::var_scope(Some(self.global.clone()));
        self.scopes.push(scope);
        let prev_strict = self.strict;
        self.strict = true; // modules are strict
        let mut tokenizer = Tokenizer::new(code);
        let tokens = tokenizer.tokenize();
        let mut parser = Parser::new_module(tokens);
        let parsed = parser.parse();
        let outcome = match parsed {
            Ok(stmts) => { self.hoist_vars(&stmts); self.eval_statements(&stmts) }
            Err(e) => Err(JsErr::Browser(e)),
        };
        self.scopes.pop();
        self.strict = prev_strict;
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
            return Err(throw_error_value("TypeError", String::from("Cannot perform operation on a proxy that has been revoked")));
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
            return Err(self.throw_error("TypeError", alloc::format!("Proxy trap {} is not callable",
                name
            )));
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
    /// getOwnPropertyDescriptor with synthesized DOM views
    /// (collection indices/named, classList indices, dataset).
    fn describe_own_ctx(&mut self, target: &Value, key: &str) -> Value {
        if let Value::Object(o) = target {
            let dom = o.lock().dom.clone();
            let desc = |value: Value, enumerable: bool| make_object(vec![
                (String::from("value"), value),
                (String::from("writable"), Value::Boolean(false)),
                (String::from("enumerable"), Value::Boolean(enumerable)),
                (String::from("configurable"), Value::Boolean(true)),
            ]);
            match &dom {
                Some(DomRef::Collection(spec)) => {
                    let spec = spec.clone();
                    if let Some(i) = canonical_index(key) {
                        let entries = self.collection_entries(&spec);
                        if let Some(v) = entries.get(i) {
                            return desc(v.clone(), true);
                        }
                        return Value::Undefined;
                    }
                    if spec.is_html_collection()
                        && !is_object_proto_prop(key)
                        && !matches!(key, "item" | "namedItem" | "length")
                    {
                        if let Some(v) = self.collection_named(&spec, key) {
                            // Named properties are not enumerable.
                            return desc(v, false);
                        }
                    }
                }
                Some(DomRef::ClassList(path)) => {
                    if let Some(i) = canonical_index(key) {
                        let tokens = self.class_list(path);
                        if let Some(t) = tokens.get(i) {
                            return desc(Value::String(t.clone()), true);
                        }
                        return Value::Undefined;
                    }
                }
                Some(DomRef::Dataset(path)) => {
                    let v = self.dataset_get(path, key);
                    if !matches!(v, Value::Undefined) {
                        return desc(v, true);
                    }
                }
                _ => {}
            }
        }
        describe_own_property(target, key)
    }

    pub fn own_keys(&mut self, v: &Value) -> Result<Vec<String>, JsErr> {
        if let Some(p) = value_proxy(v) {
            return self.proxy_own_keys(&p);
        }
        Ok(match v {
            Value::Object(o) => {
                let borrowed = o.lock();
                if let Some(t) = &borrowed.typed {
                    if t.elem != 255 {
                        return Ok((0..t.length).map(|i| alloc::format!("{}", i)).collect());
                    }
                }
                match &borrowed.dom {
                    Some(DomRef::Dataset(path)) => {
                        let path = path.clone();
                        drop(borrowed);
                        return Ok(self.with_element(&path, |e| {
                            e.attributes.iter()
                                .filter(|(k, _)| k.starts_with("data-"))
                                .map(|(k, _)| {
                                    // data-foo-bar -> fooBar
                                    let mut out = String::new();
                                    let mut upper = false;
                                    for c in k[5..].chars() {
                                        if c == '-' {
                                            upper = true;
                                        } else if upper {
                                            out.extend(c.to_uppercase());
                                            upper = false;
                                        } else {
                                            out.push(c);
                                        }
                                    }
                                    out
                                })
                                .collect::<Vec<String>>()
                        }).unwrap_or_default());
                    }
                    Some(DomRef::ClassList(path)) => {
                        let path = path.clone();
                        drop(borrowed);
                        let len = self.class_list(&path).len();
                        return Ok((0..len).map(|i| alloc::format!("{}", i)).collect());
                    }
                    Some(DomRef::Collection(spec)) => {
                        let spec = spec.clone();
                        let mut keys: Vec<String> = borrowed.properties.keys()
                            .filter(|k| !k.starts_with("__"))
                            .cloned().collect();
                        drop(borrowed);
                        let entries = self.collection_entries(&spec);
                        let mut out: Vec<String> = (0..entries.len())
                            .map(|i| alloc::format!("{}", i)).collect();
                        if spec.is_html_collection() {
                            for entry in &entries {
                                if let Value::Object(eo) = entry {
                                    if let Some(DomRef::Element(ep)) =
                                        &eo.lock().dom
                                    {
                                        let ep = ep.clone();
                                        let is_html = self.element_namespace(&ep)
                                            .as_deref()
                                            == Some("http://www.w3.org/1999/xhtml");
                                        let names = self.with_element(&ep, |e| {
                                            let mut v = Vec::new();
                                            if let Some(id) = e.get_attr("id") {
                                                if !id.is_empty() {
                                                    v.push(String::from(id));
                                                }
                                            }
                                            if let Some(n) = e.get_attr("name") {
                                                if is_html && !n.is_empty()
                                                    && !v.iter().any(|x| x == n)
                                                {
                                                    v.push(String::from(n));
                                                }
                                            }
                                            v
                                        }).unwrap_or_default();
                                        for n in names {
                                            if canonical_index(&n).is_none()
                                                && !out.contains(&n)
                                            {
                                                out.push(n);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        for k in keys.drain(..) {
                            if !out.contains(&k) {
                                out.push(k);
                            }
                        }
                        return Ok(out);
                    }
                    _ => {}
                }
                {
                    let mut keys: Vec<String> = borrowed.properties.keys()
                        .filter(|k| !k.starts_with("__listeners_")
                            && !k.starts_with("__inline") && !k.starts_with("__"))
                        .cloned().collect();
                    for k in borrowed.getters.keys().chain(borrowed.setters.keys()) {
                        if !keys.contains(k) { keys.push(k.clone()); }
                    }
                    keys
                }
            }
            Value::Array(a) => (0..a.lock().len()).map(|i| alloc::format!("{}", i)).collect(),
            Value::String(s) => (0..s.chars().count()).map(|i| alloc::format!("{}", i)).collect(),
            _ => Vec::new(),
        })
    }

    /// ownKeys trap result (an array of key strings), or the
    /// target's own keys when there is no trap.
    pub fn enumerable_keys(&mut self, v: &Value) -> Result<Vec<String>, JsErr> {
        let keys = self.own_keys(v)?;
        Ok(match v {
            Value::Object(o) if value_proxy(v).is_none() => {
                let o = o.lock();
                keys.into_iter().filter(|k| o.is_enumerable(k)).collect()
            }
            _ => keys,
        })
    }
    fn proxy_own_keys(&mut self, p: &ProxyData) -> Result<Vec<String>, JsErr> {
        if let Some(v) = self.call_trap(p, "ownKeys", vec![])? {
            if let Value::Array(a) = v {
                return Ok(a.lock().iter().map(|e| e.to_string()).collect());
            }
            return Err(self.throw_error("TypeError", String::from("Proxy ownKeys trap must return an array")));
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
                _ => Err(self.throw_error("TypeError", String::from("Proxy getPrototypeOf trap must return an object or null"))),
            };
        }
        Ok(match &p.target {
            Value::Object(o) => o.lock().proto.clone(),
            Value::Function(f) => Some(function_prototype(f)),
            _ => None,
        })
    }

    /// Whether `key` is a property of `obj`, through the has trap
    /// for proxies. (The `in` operator and Reflect.has share
    /// this; plain objects check own properties only, as the
    /// existing `in` arm did.)
    fn has_property(&mut self, obj: &Value, key: &str) -> Result<bool, JsErr> {
        // Stage 63 (private fields): a `#name` key is a brand
        // check, not an ordinary property lookup. A bare "#" (or
        // "#" + non-identifier, e.g. a map tile key in a game) is
        // an ordinary property name.
        if is_private_name(key) {
            return self.has_private(obj, key);
        }
        if let Some(p) = value_proxy(obj) {
            if let Some(v) = self.call_trap(&p, "has", vec![Value::String(String::from(key))])? {
                return Ok(v.is_truthy());
            }
            return self.has_property(&p.target, key);
        }
        if key == "Symbol(Symbol.iterator)" {
            let v = self.get_index(obj,
                &Value::Symbol(String::from("Symbol.iterator"), 0))?;
            return Ok(!matches!(v, Value::Undefined));
        }
        Ok(match obj {
            Value::Object(o) => {
                if o.lock().properties.contains_key(key) {
                    true
                } else if o.lock().dom.is_some() || o.lock().typed.is_some()
                    || o.lock().date_ms.is_some() || o.lock().bytes.is_some()
                {
                    // Synthesized property (classList, dataset
                    // key, typed length/index, Date method...).
                    !matches!(self.get_member(obj, key), Ok(Value::Undefined) | Err(_))
                } else {
                    false
                }
            }
            Value::Array(a) => {
                key == "length" || key.parse::<usize>().map(|i| i < a.lock().len()).unwrap_or(false)
            }
            _ => false,
        })
    }

    /// Stage 63 (private fields): the TypeError for a private
    /// access on an object that does not have the brand.
    fn private_brand_error(prop: &str) -> JsErr {
        throw_error_value("TypeError", alloc::format!("Cannot read private member {} from an object whose class did not declare it",
            prop
        ))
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
                return Err(self.throw_error("TypeError", String::from("Proxy target must be an object")));
            }
        }
        if !matches!(handler, Value::Object(_)) {
            return Err(self.throw_error("TypeError", String::from("Proxy handler must be an object")));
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
                        return Err(self.throw_error("TypeError", String::from("Proxy construct trap must return an object")));
                    }
                    return match &p.target {
                        Value::Function(tf) => self.construct_function(tf, args),
                        _ => Err(self.throw_error("TypeError", String::from("proxy target is not a constructor"))),
                    };
                }
                self.construct_function(f, args)
            }
            _ => Err(self.throw_error("TypeError", alloc::format!("{} is not a constructor",
                func_val.type_of()
            ))),
        }
    }

    /// Construct a (non-proxy) function value: the shared body of
    /// eval_new's generic path and of a proxy construction with
    /// no construct trap. `new` on a generator throws.
    fn construct_function(&mut self, f: &Arc<Function>, args: Vec<Value>) -> Result<Value, JsErr> {
        if f.is_generator {
            return Err(self.throw_error("TypeError", String::from("generator function is not a constructor")));
        }
        let this_obj = Arc::new(Mutex::new(JsObject::new()));
        this_obj.lock().ctor = Some(f.name.clone());
        // Stage 61 (classes): instances link to the
        // constructor's prototype object.
        this_obj.lock().proto = Some(function_prototype(f));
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
                    || b.typed.as_ref().map(|t| t.elem != 255).unwrap_or(false)
                    || matches!(b.dom, Some(DomRef::Collection(_))
                        | Some(DomRef::ClassList(_)))
                {
                    drop(b);
                    Ok(self.iterable_values(value))
                } else {
                    Err(self.throw_error("TypeError", String::from("value is not iterable")))
                }
            }
            _ => Err(self.throw_error("TypeError", String::from("value is not iterable"))),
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
        for k in self.enumerable_keys(value)? {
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
            return Err(self.throw_error("TypeError", alloc::format!("Cannot read properties of {} (reading '{}')",
                if matches!(obj, Value::Null) { "null" } else { "undefined" },
                prop
            )));
        }
        // Stage 63 (private fields): `"#name"` properties go
        // through the brand check, never through a proxy trap
        // (a proxy never has the brand) or the ordinary
        // property lookup.
        if is_private_name(prop) {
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
                let dom_ref = o.lock().dom.clone();
                if let Some(DomRef::Style(path)) = &dom_ref {
                    let computed = matches!(
                        o.lock().get("__computed"),
                        Value::Boolean(true)
                    );
                    return Ok(if computed {
                        self.computed_style_get(path, prop)
                    } else {
                        self.style_get(path, prop)
                    });
                }
                // classList / dataset / text-node objects are
                // live views of the element, synthesized per read.
                match &dom_ref {
                    Some(DomRef::ClassList(path)) => {
                        // Own props (length/value/index) win over
                        // expandos; expandos shadow prototype
                        // methods; Object.prototype falls through.
                        let own = matches!(prop, "length" | "value")
                            || canonical_index(prop).is_some();
                        if own {
                            return Ok(self.class_list_get(path, prop));
                        }
                        if !is_object_proto_prop(prop)
                            && o.lock().properties.get(prop).is_none()
                        {
                            let v = self.class_list_get(path, prop);
                            if !matches!(v, Value::Undefined) {
                                return Ok(v);
                            }
                        }
                    }
                    Some(DomRef::Dataset(path)) => {
                        let v = self.dataset_get(path, prop);
                        if !matches!(v, Value::Undefined) {
                            return Ok(v);
                        }
                        if !is_object_proto_prop(prop)
                            && prop != "toString"
                        {
                            return Ok(Value::Undefined);
                        }
                    }
                    Some(DomRef::Collection(spec)) => {
                        let spec = spec.clone();
                        let own = prop == "length"
                            || canonical_index(prop).is_some();
                        if own {
                            return Ok(self.collection_get(&spec, prop));
                        }
                        // An expando added before a named
                        // property appeared keeps winning until
                        // deleted; otherwise named access.
                        if o.lock().properties.get(prop).is_none() {
                            if let Some(v) =
                                self.collection_named(&spec, prop)
                            {
                                return Ok(v);
                            }
                        }
                    }
                    Some(DomRef::TextNode(path)) => {
                        if let Some(v) = self.text_node_get(path, prop) {
                            return Ok(v);
                        }
                    }
                    _ => {}
                }
                // Typed arrays / DataView / Date / Blob-family
                // synthesized properties and methods.
                {
                    let borrowed = o.lock();
                    if borrowed.typed.is_some() || borrowed.date_ms.is_some()
                        || borrowed.bytes.is_some()
                    {
                        drop(borrowed);
                        if let Some(v) = self.builtin_object_get(obj, prop) {
                            return Ok(v);
                        }
                    }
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
                let dom_ref2 = o.lock().dom.clone();
                if let Some(dom) = dom_ref2 {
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
                        DomRef::Style(_) | DomRef::ClassList(_)
                        | DomRef::Dataset(_) | DomRef::TextNode(_)
                        | DomRef::Collection(_) => {}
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
                    "__proto__" => Ok(match o.lock().proto.clone() {
                        Some(p) => Value::Object(p),
                        None => Value::Null,
                    }),
                    "hasOwnProperty" => Ok(native_fn("hasOwnProperty", 2, native_object_proto)),
                    "isPrototypeOf" => Ok(native_fn("isPrototypeOf", 3, native_object_proto)),
                    "propertyIsEnumerable" => Ok(native_fn("propertyIsEnumerable", 4, native_object_proto)),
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
                    // Object.prototype inheritance (WPT testharness
                    // calls array.hasOwnProperty during setup).
                    "hasOwnProperty" => Ok(native_fn("hasOwnProperty", 2, native_object_proto)),
                    "isPrototypeOf" => Ok(native_fn("isPrototypeOf", 3, native_object_proto)),
                    "propertyIsEnumerable" => Ok(native_fn("propertyIsEnumerable", 4, native_object_proto)),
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
                    "hasOwnProperty" => Ok(native_fn("hasOwnProperty", 2, native_object_proto)),
                    "isPrototypeOf" => Ok(native_fn("isPrototypeOf", 3, native_object_proto)),
                    "propertyIsEnumerable" => Ok(native_fn("propertyIsEnumerable", 4, native_object_proto)),
                    _ => Ok(Value::Undefined),
                }
            }
            Value::Number(_) => match prop {
                "toString" => Ok(native_fn("toString", 0, native_number_method)),
                "toFixed" => Ok(native_fn("toFixed", 1, native_number_method)),
                "valueOf" => Ok(native_fn("valueOf", 2, native_number_method)),
                "toPrecision" => Ok(native_fn("toPrecision", 3, native_number_method)),
                "toExponential" => Ok(native_fn("toExponential", 4, native_number_method)),
                "toLocaleString" => Ok(native_fn("toLocaleString", 0, native_number_method)),
                "hasOwnProperty" => Ok(native_fn("hasOwnProperty", 2, native_object_proto)),
                "isPrototypeOf" => Ok(native_fn("isPrototypeOf", 3, native_object_proto)),
                "propertyIsEnumerable" => Ok(native_fn("propertyIsEnumerable", 4, native_object_proto)),
                _ => Ok(Value::Undefined),
            },
            Value::Boolean(_) => match prop {
                "toString" => Ok(native_fn("toString", 0, native_bool_method)),
                "valueOf" => Ok(native_fn("valueOf", 1, native_bool_method)),
                "hasOwnProperty" => Ok(native_fn("hasOwnProperty", 2, native_object_proto)),
                "isPrototypeOf" => Ok(native_fn("isPrototypeOf", 3, native_object_proto)),
                "propertyIsEnumerable" => Ok(native_fn("propertyIsEnumerable", 4, native_object_proto)),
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
                "constructor" => Ok(self.global.get("Function").unwrap_or(Value::Undefined)),
                // Stage 61 (classes): statics live in props;
                // `prototype` is the prototype object.
                "prototype" => Ok(Value::Object(function_prototype(f))),
                _ if f.props.lock().contains_key(prop) => {
                    Ok(f.props.lock().get(prop).cloned().unwrap_or(Value::Undefined))
                }
                "call" => Ok(native_fn("call", 0, native_function_method)),
                "apply" => Ok(native_fn("apply", 1, native_function_method)),
                "bind" => Ok(native_fn("bind", 2, native_function_method)),
                // Stage 61: Symbol.iterator / Symbol.for / keyFor
                // (the Symbol function has no property bag, so these
                // are synthesized here).
                "iterator" if f.name == "Symbol" => Ok(Value::Symbol(String::from("Symbol.iterator"), 0)),
                "for" if f.name == "Symbol" => Ok(native_fn("for", 1, native_symbol)),
                "keyFor" if f.name == "Symbol" => Ok(native_fn("keyFor", 2, native_symbol)),
                "hasOwnProperty" => Ok(native_fn("hasOwnProperty", 2, native_object_proto)),
                "isPrototypeOf" => Ok(native_fn("isPrototypeOf", 3, native_object_proto)),
                "propertyIsEnumerable" => Ok(native_fn("propertyIsEnumerable", 4, native_object_proto)),
                _ => Ok(Value::Undefined),
            },
            _ => Ok(Value::Undefined),
        }
    }

    /// Set `obj.prop = value`.
    pub fn set_member(&mut self, obj: &Value, prop: &str, value: Value) -> Result<(), JsErr> {
        // Stage 63 (private fields): `"#name"` properties go
        // through the brand check, never through a proxy trap.
        if is_private_name(prop) {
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
                    return Err(self.throw_error("TypeError", String::from("Proxy set trap returned false")));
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
                let dom_ref = o.lock().dom.clone();
                if let Some(DomRef::Style(path)) = &dom_ref {
                    if prop == "cssText" {
                        self.style_set_css_text(path, &value.to_string());
                    } else {
                        self.style_set(path, prop, &value.to_string());
                    }
                    return Ok(());
                }
                match &dom_ref {
                    Some(DomRef::Dataset(path)) => {
                        self.dataset_set(path, prop, &value);
                        return Ok(());
                    }
                    Some(DomRef::ClassList(path)) => {
                        if prop == "value" {
                            let v = value.to_string();
                            let path = path.clone();
                            self.set_attr_mutating(&path, "class", &v);
                            return Ok(());
                        }
                        if prop == "length"
                            || canonical_index(prop).is_some()
                        {
                            if self.strict {
                                return Err(self.throw_error("TypeError",
                                    alloc::format!(
                                        "Cannot set property {} of DOMTokenList",
                                        prop)));
                            }
                            return Ok(());
                        }
                        // Expando: fall through to stored props.
                    }
                    Some(DomRef::Collection(spec)) => {
                        let spec = spec.clone();
                        if prop == "length"
                            || canonical_index(prop).is_some()
                            || self.collection_named(&spec, prop).is_some()
                        {
                            if self.strict {
                                return Err(self.throw_error("TypeError",
                                    alloc::format!(
                                        "Cannot set property {} of collection",
                                        prop)));
                            }
                            return Ok(());
                        }
                        // Expando: fall through to stored props.
                    }
                    Some(DomRef::TextNode(path)) => {
                        if matches!(prop, "textContent" | "nodeValue" | "data") {
                            let v = if matches!(value, Value::Null) {
                                String::new()
                            } else {
                                value.to_string()
                            };
                            self.text_node_set(path, &v);
                            return Ok(());
                        }
                    }
                    _ => {}
                }
                // Typed-array index writes convert per element
                // type; length/byteLength are read-only.
                {
                    let typed = o.lock().typed.clone();
                    if let Some(t) = typed {
                        if let Ok(i) = prop.parse::<usize>() {
                            typed_set(&t, i, value.to_number());
                            return Ok(());
                        }
                        if matches!(prop, "length" | "byteLength" | "byteOffset" | "buffer") {
                            return Ok(());
                        }
                    }
                }
                if let Some(DomRef::Element(path)) = &dom_ref {
                    if self.dom_element_set(path, prop, value.clone())? {
                        return Ok(());
                    }
                }
                if let Some(DomRef::Window) = &dom_ref {
                    // window.foo = v also defines the global foo.
                    o.lock().set(prop, value.clone());
                    self.define_global(prop, value);
                    return Ok(());
                }
                if let Some(DomRef::Document) = &dom_ref {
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
                    // Read-only document accessors: ignore the
                    // write rather than shadowing the getter
                    // with a stored property (same poisoning
                    // as element classList). document.body is
                    // writable in spec but replacing the body
                    // element is not implemented; ignoring is
                    // closer than shadowing.
                    if matches!(prop,
                        "documentElement" | "head" | "body" | "forms"
                        | "images" | "links" | "scripts" | "anchors"
                        | "embeds" | "plugins" | "styleSheets"
                        | "fonts" | "activeElement" | "readyState"
                        | "hidden" | "visibilityState" | "URL"
                        | "documentURI" | "referrer" | "domain"
                        | "location" | "defaultView" | "nodeType"
                        | "nodeName" | "characterSet" | "charset"
                        | "compatMode" | "childNodes" | "children"
                        | "firstChild" | "lastChild" | "doctype"
                        | "implementation" | "fullscreenElement"
                        | "pointerLockElement" | "currentScript"
                        | "ownerDocument" | "isConnected"
                        | "parentNode" | "baseURI")
                    {
                        return Ok(());
                    }
                }
                if prop == "__proto__" {
                    match &value {
                        Value::Object(p) => o.lock().proto = Some(p.clone()),
                        Value::Null => o.lock().proto = None,
                        _ => {}
                    }
                    return Ok(());
                }
                {
                    let borrowed = o.lock();
                    let exists = borrowed.properties.contains_key(prop)
                        || borrowed.getters.contains_key(prop)
                        || borrowed.setters.contains_key(prop);
                    if exists && !borrowed.desc(prop).0
                        && borrowed.properties.contains_key(prop) {
                        if self.strict {
                            return Err(self.throw_error("TypeError",
                                alloc::format!("Cannot assign to read only property '{}'", prop)));
                        }
                        return Ok(());
                    }
                    if !exists && !borrowed.extensible {
                        if self.strict {
                            return Err(self.throw_error("TypeError",
                                alloc::format!("Cannot add property {}, object is not extensible", prop)));
                        }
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
        // obj[Symbol.iterator]
        if let Value::Symbol(_, 0) = idx {
            // User-defined / prototype @@iterator wins.
            if let Value::Object(o) = obj {
                let mut cur = Some(o.clone());
                while let Some(c) = cur {
                    if let Some(v) = c.lock().properties
                        .get("Symbol(Symbol.iterator)").cloned()
                    {
                        return Ok(v);
                    }
                    cur = c.lock().proto.clone();
                }
            }
            if let Value::Array(_) = obj {
                if let Value::Function(f) = self.get("Array") {
                    let proto = function_prototype(&f);
                    let v = proto.lock().properties
                        .get("Symbol(Symbol.iterator)").cloned();
                    if let Some(v) = v {
                        return Ok(v);
                    }
                }
            }
            let iterable = match obj {
                Value::Array(_) | Value::String(_) => true,
                Value::Object(o) => {
                    let b = o.lock();
                    b.map.is_some() || b.set.is_some() || b.iter.is_some()
                        || b.generator.is_some()
                        || b.typed.as_ref().map(|t| t.elem != 255).unwrap_or(false)
                        || matches!(b.dom, Some(DomRef::Collection(_))
                            | Some(DomRef::ClassList(_)))
                }
                _ => false,
            };
            return Ok(if iterable {
                native_fn("values", 0, native_symbol_iterator)
            } else {
                Value::Undefined
            });
        }
        // TK2-20: indexing `null` / `undefined` throws, as in
        // get_member above — `undefinedVar[0]` is a TypeError, not
        // Undefined.
        if matches!(obj, Value::Null | Value::Undefined) {
            return Err(self.throw_error("TypeError", alloc::format!("Cannot read properties of {} (reading '{}')",
                if matches!(obj, Value::Null) { "null" } else { "undefined" },
                idx.to_string()
            )));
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
                    return Ok(Value::Undefined);
                }
                let key = idx.to_string();
                self.get_member(obj, &key)
            }
            Value::String(s) => {
                let n = idx.to_number();
                if n == trunc_f64(n) && n >= 0.0 {
                    if let Some(c) = s.chars().nth(n as usize) {
                        return Ok(Value::String(c.to_string()));
                    }
                    return Ok(Value::Undefined);
                }
                let key = idx.to_string();
                self.get_member(obj, &key)
            }
            Value::Object(_) => {
                let key = idx.to_string();
                self.get_member(obj, &key)
            }
            // Computed access on functions/primitives is member
            // access with a string key (obj[p] where p is a name).
            _ => {
                let key = idx.to_string();
                self.get_member(obj, &key)
            }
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
        if is_private_name(prop) {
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
            let dom_ref = o.lock().dom.clone();
            if let Some(DomRef::Dataset(path)) = &dom_ref {
                let attr = alloc::format!("data-{}", css_prop_name(prop));
                self.with_element_mut(path, |e| {
                    e.attributes.retain(|(k, _)| k != &attr)
                });
                self.needs_rerender = true;
                return Ok(true);
            }
            // Indexed/named properties of collections and
            // classList are non-configurable own properties.
            match &dom_ref {
                Some(DomRef::Collection(spec)) => {
                    let spec = spec.clone();
                    if o.lock().properties.contains_key(prop) {
                        // Expando: deletable even if a named
                        // property has since appeared.
                    } else if let Some(i) = canonical_index(prop) {
                        if i < self.collection_entries(&spec).len() {
                            return Ok(false);
                        }
                    } else if self.collection_named(&spec, prop).is_some() {
                        return Ok(false);
                    }
                }
                Some(DomRef::ClassList(path)) => {
                    if let Some(i) = canonical_index(prop) {
                        if i < self.class_list(path).len() {
                            return Ok(false);
                        }
                    }
                }
                _ => {}
            }
            {
                let borrowed = o.lock();
                let exists = borrowed.properties.contains_key(prop)
                    || borrowed.getters.contains_key(prop)
                    || borrowed.setters.contains_key(prop);
                if exists && !borrowed.desc(prop).2 {
                    return Ok(false);
                }
            }
            let mut borrowed = o.lock();
            borrowed.properties.remove(prop);
            borrowed.getters.remove(prop);
            borrowed.setters.remove(prop);
            borrowed.descriptors.remove(prop);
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

    fn style_wrapper(&mut self, path: &str) -> Value {
        // [SameObject]: el.style === el.style (likewise
        // classList/dataset below). Cached under "{path}#style"
        // so rekey_wrappers moves it with the element.
        let key = alloc::format!("{}#style", path);
        if let Some(w) = self.wrappers.get(&key) {
            return Value::Object(w.clone());
        }
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().dom = Some(DomRef::Style(String::from(path)));
        o.lock().ctor = Some(String::from("CSSStyleDeclaration"));
        self.wrappers.insert(key, o.clone());
        Value::Object(o)
    }

    fn classlist_wrapper(&mut self, path: &str) -> Value {
        let key = alloc::format!("{}#classlist", path);
        if let Some(w) = self.wrappers.get(&key) {
            return Value::Object(w.clone());
        }
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().dom = Some(DomRef::ClassList(String::from(path)));
        o.lock().ctor = Some(String::from("DOMTokenList"));
        self.set_interface_proto(&o, "DOMTokenList");
        self.wrappers.insert(key, o.clone());
        Value::Object(o)
    }

    fn dataset_wrapper(&mut self, path: &str) -> Value {
        let key = alloc::format!("{}#dataset", path);
        if let Some(w) = self.wrappers.get(&key) {
            return Value::Object(w.clone());
        }
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().dom = Some(DomRef::Dataset(String::from(path)));
        o.lock().ctor = Some(String::from("DOMStringMap"));
        self.set_interface_proto(&o, "DOMStringMap");
        self.wrappers.insert(key, o.clone());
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
        let attr = |ctx: &Self, name: &str| -> String {
            ctx.with_element(path, |e| e.get_attr(name).unwrap_or("").to_string())
                .unwrap_or_default()
        };
        let has_attr = |ctx: &Self, name: &str| -> bool {
            ctx.with_element(path, |e| e.get_attr(name).is_some()).unwrap_or(false)
        };
        let tag = self.with_element(path, |e| e.tag.clone()).unwrap_or_default();
        let v = match prop {
            "naturalWidth" => Value::Number(
                self.with_element(path, |e| e.image.as_ref().map(|i| i.width as f64).unwrap_or(0.0))
                    .unwrap_or(0.0)),
            "naturalHeight" => Value::Number(
                self.with_element(path, |e| e.image.as_ref().map(|i| i.height as f64).unwrap_or(0.0))
                    .unwrap_or(0.0)),
            "complete" => Value::Boolean(
                self.with_element(path, |e| e.tag != "img" || e.image.is_some()).unwrap_or(true)),
            "tagName" | "nodeName" => {
                // HTML-namespace elements in an HTML document
                // uppercase the qualified name; others keep it.
                if tag.starts_with('#') {
                    Value::String(match tag.as_str() {
                        "#document-fragment" => String::from("#document-fragment"),
                        "#text" => String::from("#text"),
                        "#comment" => String::from("#comment"),
                        "#document" => String::from("#document"),
                        "#pi" => attr(self, "target"),
                        "#doctype" => attr(self, "name"),
                        _ => tag.to_ascii_uppercase(),
                    })
                } else if self.is_html_element(path) {
                    Value::String(tag.to_ascii_uppercase())
                } else {
                    Value::String(tag.clone())
                }
            }
            "localName" => {
                let prefix = self.with_element(path, |e| e.prefix.clone())
                    .flatten();
                match prefix {
                    Some(p) => Value::String(
                        tag.strip_prefix(&p)
                            .and_then(|r| r.strip_prefix(':'))
                            .unwrap_or(&tag)
                            .to_string()),
                    None => Value::String(tag.clone()),
                }
            }
            "nodeType" => Value::Number(match tag.as_str() {
                "#document-fragment" => 11.0,
                "#text" => 3.0,
                "#comment" => 8.0,
                "#document" => 9.0,
                "#doctype" => 10.0,
                "#pi" => 7.0,
                _ => 1.0,
            }),
            "target" if tag == "#pi" => Value::String(attr(self, "target")),
            "name" if tag == "#doctype" => Value::String(attr(self, "name")),
            "publicId" if tag == "#doctype" => {
                Value::String(attr(self, "publicId"))
            }
            "systemId" if tag == "#doctype" => {
                Value::String(attr(self, "systemId"))
            }
            "documentElement" if tag == "#document" => {
                match self.child_entries(path, false).first() {
                    Some((p, _)) => self.element_wrapper(&p.clone()),
                    None => Value::Null,
                }
            }
            "doctype" if tag == "#document" => {
                let found = self.with_element(path, |e| {
                    e.children.iter().position(|c| matches!(c,
                        html::Node::Element(el) if el.tag == "#doctype"))
                }).flatten();
                match found {
                    Some(i) => self.element_wrapper(&child_path(path, i)),
                    None => Value::Null,
                }
            }
            "implementation" if tag == "#document" => {
                self.implementation_object()
            }
            "createElement" if tag == "#document" => {
                native_fn("createElement", 5, native_dom_method)
            }
            "createElementNS" if tag == "#document" => {
                native_fn("createElementNS", 67, native_dom_method)
            }
            "createTextNode" if tag == "#document" => {
                native_fn("createTextNode", 65, native_dom_method)
            }
            "createComment" if tag == "#document" => {
                native_fn("createComment", 69, native_dom_method)
            }
            "createDocumentFragment" if tag == "#document" => {
                native_fn("createDocumentFragment", 68, native_dom_method)
            }
            "createAttribute" if tag == "#document" => {
                native_fn("createAttribute", 92, native_dom_method)
            }
            "createAttributeNS" if tag == "#document" => {
                native_fn("createAttributeNS", 98, native_dom_method)
            }
            "createProcessingInstruction" if tag == "#document" => {
                native_fn("createProcessingInstruction", 100, native_dom_method)
            }
            "getElementById" if tag == "#document" => {
                native_fn("getElementById", 0, native_dom_method)
            }
            "body" | "head" if tag == "#document" => {
                // Find in detached tree.
                let want = prop;
                fn find(e: &html::Element, base: &str, want: &str)
                    -> Option<String>
                {
                    for (i, c) in e.children.iter().enumerate() {
                        if let html::Node::Element(el) = c {
                            let p = child_path(base, i);
                            if el.tag == want {
                                return Some(p);
                            }
                            if let Some(f) = find(el, &p, want) {
                                return Some(f);
                            }
                        }
                    }
                    None
                }
                match self.with_element(path, |e| find(e, path, want))
                    .flatten()
                {
                    Some(p) => self.element_wrapper(&p),
                    None => Value::Null,
                }
            }
            "nodeValue" | "data" => {
                if tag == "#text" || tag == "#comment" || tag == "#pi" {
                    Value::String(self.text_node_text(path))
                } else if prop == "data" {
                    return Ok(None);
                } else {
                    Value::Null
                }
            }
            "length" if tag == "#text" || tag == "#comment" => {
                Value::Number(
                    self.text_node_text(path).encode_utf16().count() as f64)
            }
            "appendData" if tag == "#text" || tag == "#comment" => {
                native_fn("appendData", 0, native_character_data_method)
            }
            "insertData" if tag == "#text" || tag == "#comment" => {
                native_fn("insertData", 1, native_character_data_method)
            }
            "deleteData" if tag == "#text" || tag == "#comment" => {
                native_fn("deleteData", 2, native_character_data_method)
            }
            "replaceData" if tag == "#text" || tag == "#comment" => {
                native_fn("replaceData", 3, native_character_data_method)
            }
            "substringData" if tag == "#text" || tag == "#comment" => {
                native_fn("substringData", 4, native_character_data_method)
            }
            "splitText" if tag == "#text" => {
                native_fn("splitText", 2, native_text_node_method)
            }
            "replaceChildren" => {
                native_fn("replaceChildren", 99, native_dom_method)
            }
            "id" => Value::String(attr(self, "id")),
            "className" => Value::String(attr(self, "class")),
            "classList" => self.classlist_wrapper(path),
            "dataset" => self.dataset_wrapper(path),
            "value" => {
                // textarea/select value is their text/selected
                // option; input value is the value attribute
                // (JS writes update the attribute, see set).
                if tag == "textarea" {
                    Value::String(self.with_element(path, |e| html::text_content(e)).unwrap_or_default())
                } else if tag == "select" {
                    Value::String(self.select_value(path))
                } else {
                    Value::String(attr(self, "value"))
                }
            }
            "src" | "href" | "alt" | "title" | "name" | "type" | "placeholder"
            | "for" | "htmlFor" | "action" | "method" | "rel" | "target"
            | "min" | "max" | "step" | "pattern" | "accept" | "role"
            | "ariaLabel" | "lang" | "dir" | "autocomplete" | "poster" => {
                let name = match prop {
                    "htmlFor" => "for",
                    "ariaLabel" => "aria-label",
                    other => other,
                };
                // href/src resolve against the page URL in a
                // real browser; keep the raw attribute when it is
                // already absolute or a blob:/data: URL.
                let raw = attr(self, name);
                if (prop == "href" || prop == "src") && !raw.is_empty()
                    && !raw.contains("://") && !raw.starts_with("blob:")
                    && !raw.starts_with("data:") && !raw.starts_with('#')
                    && !self.base_url.is_empty()
                {
                    Value::String(crate::browser::resolve_url(&self.base_url, &raw))
                } else {
                    Value::String(raw)
                }
            }
            "checked" | "selected" | "disabled" | "readOnly" | "required"
            | "hidden" | "multiple" | "autofocus" | "open" | "controls"
            | "autoplay" | "loop" | "muted" | "defaultChecked" => {
                let name = match prop {
                    "readOnly" => "readonly",
                    "defaultChecked" => "checked",
                    other => other,
                };
                Value::Boolean(has_attr(self, name))
            }
            "contentEditable" => Value::String(
                if has_attr(self, "contenteditable")
                    && attr(self, "contenteditable") != "false"
                {
                    String::from("true")
                } else {
                    String::from("false")
                }),
            "isContentEditable" => Value::Boolean(
                has_attr(self, "contenteditable") && attr(self, "contenteditable") != "false"),
            "tabIndex" => Value::Number(
                attr(self, "tabindex").parse::<f64>().unwrap_or(-1.0)),
            "width" | "height" => {
                // canvas/img width/height are numbers.
                let raw = attr(self, prop);
                let n = raw.parse::<f64>().unwrap_or(if tag == "canvas" {
                    if prop == "width" { 300.0 } else { 150.0 }
                } else {
                    0.0
                });
                Value::Number(n)
            }
            "textContent" | "innerText" => {
                if tag == "#text" || tag == "#comment" || tag == "#pi" {
                    Value::String(self.text_node_text(path))
                } else if tag == "#document" || tag == "#doctype" {
                    Value::Null
                } else {
                    Value::String(self.with_element(path, |e| {
                        html::text_content(e)
                    }).unwrap_or_default())
                }
            }
            "innerHTML" => Value::String(
                self.with_element(path, |e| html::serialize_children(e)).unwrap_or_default()),
            "outerHTML" => Value::String(
                self.with_element(path, |e| html::serialize_element(e)).unwrap_or_default()),
            "style" => self.style_wrapper(path),
            "children" | "childNodes" => {
                self.child_collection_wrapper(path, prop == "childNodes")
            }
            "childElementCount" => Value::Number(self.child_entries(path, false).len() as f64),
            "firstChild" | "lastChild" | "firstElementChild" | "lastElementChild" => {
                let entries = self.child_entries(path, !prop.contains("Element"));
                let entry = if prop.starts_with("first") { entries.first() } else { entries.last() };
                match entry {
                    Some((p, true)) => self.text_wrapper(p),
                    Some((p, false)) => self.element_wrapper(p),
                    None => Value::Null,
                }
            }
            "parentNode" | "parentElement" => {
                match parent_path(path) {
                    Some(p) => {
                        // The parent of a top-level detached node
                        // does not exist; parent_path handles it.
                        if self.with_element(&p, |_| ()).is_some() || p.is_empty() {
                            self.element_wrapper(&p)
                        } else {
                            Value::Null
                        }
                    }
                    None => {
                        if prop == "parentNode" && !path.starts_with('d') {
                            // Root's parent is the document.
                            match self.document_obj.clone() {
                                Some(d) => Value::Object(d),
                                None => Value::Null,
                            }
                        } else {
                            Value::Null
                        }
                    }
                }
            }
            "nextSibling" | "previousSibling"
            | "nextElementSibling" | "previousElementSibling" => {
                match self.sibling_entry(path, prop.starts_with("next"), !prop.contains("Element")) {
                    Some((p, true)) => self.text_wrapper(&p),
                    Some((p, false)) => self.element_wrapper(&p),
                    None => Value::Null,
                }
            }
            "ownerDocument" => match self.document_obj.clone() {
                Some(d) => Value::Object(d),
                None => Value::Null,
            },
            "isConnected" => Value::Boolean(!path.starts_with('d')),
            "selectionStart" | "selectionEnd" => {
                let wrapper = self.element_wrapper(path);
                let key = if prop == "selectionStart" { "__sel_start" } else { "__sel_end" };
                match self.get_member(&wrapper, key) {
                    Ok(Value::Number(n)) => Value::Number(n),
                    _ => {
                        let len = attr(self, "value").chars().count();
                        Value::Number(len as f64)
                    }
                }
            }
            "selectionDirection" => Value::String(String::from("none")),
            "offsetWidth" | "clientWidth" | "scrollWidth" => {
                Value::Number(self.element_rect(path).2)
            }
            "offsetHeight" | "clientHeight" | "scrollHeight" => {
                Value::Number(self.element_rect(path).3)
            }
            "offsetLeft" => Value::Number(self.element_rect(path).0),
            "offsetTop" => Value::Number(self.element_rect(path).1),
            "offsetParent" => match parent_path(path) {
                Some(p) => self.element_wrapper(&p),
                None => Value::Null,
            },
            "scrollLeft" | "scrollTop" => Value::Number(0.0),
            "getBoundingClientRect" => native_fn("getBoundingClientRect", 40, native_dom_method),
            "getClientRects" => native_fn("getClientRects", 41, native_dom_method),
            "scrollIntoView" => native_fn("scrollIntoView", 42, native_dom_method),
            "focus" => native_fn("focus", 43, native_dom_method),
            "blur" => native_fn("blur", 44, native_dom_method),
            "click" => native_fn("click", 45, native_dom_method),
            "select" => native_fn("select", 46, native_dom_method),
            "setSelectionRange" => native_fn("setSelectionRange", 47, native_dom_method),
            "setRangeText" => native_fn("setRangeText", 48, native_dom_method),
            "appendChild" => native_fn("appendChild", 6, native_dom_method),
            "append" => native_fn("append", 30, native_dom_method),
            "prepend" => native_fn("prepend", 31, native_dom_method),
            "removeChild" => native_fn("removeChild", 7, native_dom_method),
            "remove" => native_fn("remove", 32, native_dom_method),
            "insertBefore" => native_fn("insertBefore", 33, native_dom_method),
            "replaceChild" => native_fn("replaceChild", 34, native_dom_method),
            "replaceWith" => native_fn("replaceWith", 35, native_dom_method),
            "before" => native_fn("before", 36, native_dom_method),
            "after" => native_fn("after", 37, native_dom_method),
            "insertAdjacentHTML" => native_fn("insertAdjacentHTML", 38, native_dom_method),
            "insertAdjacentElement" => native_fn("insertAdjacentElement", 39, native_dom_method),
            "insertAdjacentText" => native_fn("insertAdjacentText", 49, native_dom_method),
            "cloneNode" => native_fn("cloneNode", 50, native_dom_method),
            "closest" => native_fn("closest", 51, native_dom_method),
            "matches" => native_fn("matches", 52, native_dom_method),
            "contains" => native_fn("contains", 53, native_dom_method),
            "hasChildNodes" => native_fn("hasChildNodes", 54, native_dom_method),
            "getContext" => native_fn("getContext", 55, native_dom_method),
            "toDataURL" => native_fn("toDataURL", 56, native_dom_method),
            "toBlob" => native_fn("toBlob", 57, native_dom_method),
            "setAttribute" => native_fn("setAttribute", 8, native_dom_method),
            "getAttribute" => native_fn("getAttribute", 9, native_dom_method),
            "removeAttribute" => native_fn("removeAttribute", 10, native_dom_method),
            "hasAttribute" => native_fn("hasAttribute", 11, native_dom_method),
            "toggleAttribute" => native_fn("toggleAttribute", 58, native_dom_method),
            "getAttributeNames" => native_fn("getAttributeNames", 59, native_dom_method),
            "getElementsByTagName" => native_fn("getElementsByTagName", 3, native_dom_method),
            "getElementsByTagNameNS" => native_fn("getElementsByTagNameNS", 96, native_dom_method),
            "getElementsByClassName" => native_fn("getElementsByClassName", 4, native_dom_method),
            "querySelector" => native_fn("querySelector", 1, native_dom_method),
            "querySelectorAll" => native_fn("querySelectorAll", 2, native_dom_method),
            "addEventListener" => native_fn("addEventListener", 12, native_dom_method),
            "removeEventListener" => native_fn("removeEventListener", 13, native_dom_method),
            "dispatchEvent" => native_fn("dispatchEvent", 60, native_dom_method),
            "requestFullscreen" | "exitFullscreen" | "requestPointerLock"
            | "setPointerCapture" | "releasePointerCapture" | "hasPointerCapture" => {
                native_fn(prop, 61, native_dom_method)
            }
            "animate" => native_fn("animate", 62, native_dom_method),
            "getAnimations" => native_fn("getAnimations", 63, native_dom_method),
            "submit" | "reset" | "reportValidity" | "checkValidity"
            | "setCustomValidity" | "showModal" | "close" | "show" | "play" | "pause" => {
                native_fn(prop, 64, native_dom_method)
            }
            "namespaceURI" => match self.element_namespace(path) {
                Some(ns) => Value::String(ns),
                None => Value::Null,
            },
            "prefix" => match self.with_element(path, |e| e.prefix.clone()).flatten() {
                Some(p) => Value::String(p),
                None => Value::Null,
            },
            "baseURI" => Value::String(self.base_url.clone()),
            "shadowRoot" | "assignedSlot" => Value::Null,
            "ELEMENT_NODE" => Value::Number(1.0),
            "ATTRIBUTE_NODE" => Value::Number(2.0),
            "TEXT_NODE" => Value::Number(3.0),
            "CDATA_SECTION_NODE" => Value::Number(4.0),
            "ENTITY_REFERENCE_NODE" => Value::Number(5.0),
            "ENTITY_NODE" => Value::Number(6.0),
            "PROCESSING_INSTRUCTION_NODE" => Value::Number(7.0),
            "COMMENT_NODE" => Value::Number(8.0),
            "DOCUMENT_NODE" => Value::Number(9.0),
            "DOCUMENT_TYPE_NODE" => Value::Number(10.0),
            "DOCUMENT_FRAGMENT_NODE" => Value::Number(11.0),
            "NOTATION_NODE" => Value::Number(12.0),
            "DOCUMENT_POSITION_DISCONNECTED" => Value::Number(1.0),
            "DOCUMENT_POSITION_PRECEDING" => Value::Number(2.0),
            "DOCUMENT_POSITION_FOLLOWING" => Value::Number(4.0),
            "DOCUMENT_POSITION_CONTAINS" => Value::Number(8.0),
            "DOCUMENT_POSITION_CONTAINED_BY" => Value::Number(16.0),
            "DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC" => Value::Number(32.0),
            "attributes" => make_named_node_map(self, path),
            "compareDocumentPosition" => native_fn("compareDocumentPosition", 80, native_dom_method),
            "getRootNode" => native_fn("getRootNode", 81, native_dom_method),
            "normalize" => native_fn("normalize", 82, native_dom_method),
            "isEqualNode" => native_fn("isEqualNode", 83, native_dom_method),
            "hasAttributes" => native_fn("hasAttributes", 84, native_dom_method),
            "getAttributeNode" => native_fn("getAttributeNode", 85, native_dom_method),
            "getAttributeNodeNS" => native_fn("getAttributeNodeNS", 97, native_dom_method),
            "setAttributeNode" => native_fn("setAttributeNode", 86, native_dom_method),
            "removeAttributeNode" => native_fn("removeAttributeNode", 87, native_dom_method),
            "getAttributeNS" => native_fn("getAttributeNS", 88, native_dom_method),
            "setAttributeNS" => native_fn("setAttributeNS", 89, native_dom_method),
            "removeAttributeNS" => native_fn("removeAttributeNS", 90, native_dom_method),
            "hasAttributeNS" => native_fn("hasAttributeNS", 91, native_dom_method),
            "content" if tag == "template" => {
                let key = alloc::format!("{}#content", path);
                if let Some(w) = self.wrappers.get(&key) {
                    Value::Object(w.clone())
                } else {
                    let o = Arc::new(Mutex::new(JsObject::new()));
                    o.lock().dom = Some(DomRef::Element(String::from(path)));
                    o.lock().ctor = Some(String::from("DocumentFragment"));
                    o.lock().set("nodeType", Value::Number(11.0));
                    o.lock().set("nodeName", Value::String(String::from("#document-fragment")));
                    o.lock().set("tagName", Value::Undefined);
                    self.wrappers.insert(key, o.clone());
                    Value::Object(o)
                }
            }
            "contentWindow" if tag == "iframe" => {
                match self.window_obj.clone() {
                    Some(w) => Value::Object(w),
                    None => Value::Null,
                }
            }
            "contentDocument" if tag == "iframe" => {
                match self.document_obj.clone() {
                    Some(d) => Value::Object(d),
                    None => Value::Null,
                }
            }
            "srcdoc" if tag == "iframe" => Value::String(attr(self, "srcdoc")),
            // Parsed-document root (DOMParser): document-ish props.
            "documentElement" if tag == "html" => self.element_wrapper(path),
            "body" if tag == "html" => {
                match self.with_element(path, |e| html::find_first_tag_from(e, path, "body")).flatten() {
                    Some(p) => self.element_wrapper(&p),
                    None => Value::Null,
                }
            }
            "head" if tag == "html" => {
                match self.with_element(path, |e| html::find_first_tag_from(e, path, "head")).flatten() {
                    Some(p) => self.element_wrapper(&p),
                    None => Value::Null,
                }
            }
            "createElement" if tag == "html" => native_fn("createElement", 5, native_dom_method),
            "createTextNode" if tag == "html" => native_fn("createTextNode", 65, native_dom_method),
            "getElementById" if tag == "html" => native_fn("getElementById", 0, native_dom_method),
            _ => {
                // Inline on* handler attributes compile on read
                // (stored property wins — checked before this).
                if prop.starts_with("on") && prop.len() > 2 {
                    if let Some(code) = self.with_element(path, |e| {
                        e.get_attr(prop).map(String::from)
                    }).flatten() {
                        return Ok(Some(self.compile_inline_handler(path, prop, &code)));
                    }
                }
                return Ok(None);
            }
        };
        Ok(Some(v))
    }

    /// Child entries of the element at `path`: (child path,
    /// is_text). `all_nodes` includes text nodes (childNodes);
    /// otherwise element children only.
    fn child_entries(&self, path: &str, all_nodes: bool) -> Vec<(String, bool)> {
        self.with_element(path, |e| {
            e.children
                .iter()
                .enumerate()
                .filter_map(|(i, n)| match n {
                    html::Node::Element(_) => Some((child_path(path, i), false)),
                    html::Node::Text(_) if all_nodes => Some((child_path(path, i), true)),
                    html::Node::Comment(_) if all_nodes => Some((child_path(path, i), true)),
                    _ => None,
                })
                .collect::<Vec<(String, bool)>>()
        })
        .unwrap_or_default()
    }

    fn sibling_entry(&self, path: &str, next: bool, all_nodes: bool) -> Option<(String, bool)> {
        let (parent, idx) = split_parent_index(path)?;
        let entries = self.child_entries(&parent, true);
        let pos = entries.iter().position(|(p, _)| {
            split_parent_index(p).map(|(_, i)| i) == Some(idx)
        })?;
        if next {
            entries[pos + 1..].iter().find(|(_, is_text)| all_nodes || !is_text).cloned()
        } else {
            entries[..pos].iter().rev().find(|(_, is_text)| all_nodes || !is_text).cloned()
        }
    }

    /// The selected option's value for a <select>.
    fn select_value(&self, path: &str) -> String {
        self.with_element(path, |e| {
            let mut first: Option<String> = None;
            fn walk(e: &html::Element, first: &mut Option<String>) -> Option<String> {
                for child in &e.children {
                    if let html::Node::Element(c) = child {
                        if c.tag == "option" {
                            let v = c.get_attr("value")
                                .map(String::from)
                                .unwrap_or_else(|| html::text_content(c).trim().to_string());
                            if first.is_none() {
                                *first = Some(v.clone());
                            }
                            if c.get_attr("selected").is_some() {
                                return Some(v);
                            }
                        }
                        if let Some(found) = walk(c, first) {
                            return Some(found);
                        }
                    }
                }
                None
            }
            walk(e, &mut first).or(first).unwrap_or_default()
        })
        .unwrap_or_default()
    }

    /// Approximate element geometry (x, y, width, height) from a
    /// fresh layout of the document at the current viewport.
    /// Layout is recomputed per call — fine for the occasional
    /// getBoundingClientRect, and always consistent with the
    /// current DOM (no stale tree). Detached elements and
    /// layout failures fall back to attribute/CSS sizes or
    /// sane defaults.
    fn element_rect(&self, path: &str) -> (f64, f64, f64, f64) {
        if !path.starts_with('d') {
            if let Some(dom) = &self.dom {
                let doc = dom.lock();
                if let Ok(tree) = crate::browser::layout::layout(
                    &doc,
                    self.viewport_width as u32,
                    self.viewport_height as u32,
                ) {
                    // Rendered origin of a box: parent origin +
                    // (x + visual offset + origin*(1-scale)) *
                    // parent scale; size scaled by total scale.
                    fn find(
                        b: &crate::browser::layout::LayoutBox,
                        path: &str,
                        ox: f32,
                        oy: f32,
                        psx: f32,
                        psy: f32,
                    ) -> Option<(f64, f64, f64, f64)> {
                        let tr = &b.styles.transform;
                        let ax = ox
                            + (b.x + b.visual_dx
                                + tr.origin_x * b.width * (1.0 - tr.sx))
                                * psx;
                        let ay = oy
                            + (b.y + b.visual_dy
                                + tr.origin_y * b.height * (1.0 - tr.sy))
                                * psy;
                        let sx = psx * tr.sx;
                        let sy = psy * tr.sy;
                        if b.dom_path.as_deref() == Some(path) {
                            return Some((
                                ax as f64,
                                ay as f64,
                                (b.width * sx) as f64,
                                (b.height * sy) as f64,
                            ));
                        }
                        for child in &b.children {
                            if let Some(r) = find(child, path, ax, ay, sx, sy) {
                                return Some(r);
                            }
                        }
                        None
                    }
                    if let Some(r) = find(&tree.root, path, 0.0, 0.0, 1.0, 1.0) {
                        return r;
                    }
                }
            }
        }
        // Fallback: width/height attributes or computed style.
        let parse_px = |s: &str| -> f64 {
            s.trim().trim_end_matches("px").parse::<f64>().unwrap_or(0.0)
        };
        self.with_element(path, |e| {
            let w = e.get_attr("width").map(parse_px).unwrap_or(0.0);
            let h = e.get_attr("height").map(parse_px).unwrap_or(0.0);
            let style_w = e.computed_styles.iter().find(|(k, _)| k == "width")
                .map(|(_, v)| parse_px(v)).unwrap_or(0.0);
            let style_h = e.computed_styles.iter().find(|(k, _)| k == "height")
                .map(|(_, v)| parse_px(v)).unwrap_or(0.0);
            (0.0, 0.0,
             if w > 0.0 { w } else if style_w > 0.0 { style_w } else { 100.0 },
             if h > 0.0 { h } else if style_h > 0.0 { style_h } else { 20.0 })
        })
        .unwrap_or((0.0, 0.0, 0.0, 0.0))
    }

    /// DOM element property assignment. Returns Ok(true) when the
    /// assignment was handled (not stored as a plain property).
    fn dom_element_set(&mut self, path: &str, prop: &str, value: Value) -> Result<bool, JsErr> {
        match prop {
            "id" | "className" | "src" | "href" | "alt" | "title" | "name"
            | "type" | "placeholder" | "action" | "method" | "rel" | "target"
            | "min" | "max" | "step" | "pattern" | "accept" | "role"
            | "lang" | "dir" | "autocomplete" | "poster" | "width" | "height" => {
                let attr = if prop == "className" { "class" } else { prop };
                let v = value.to_string();
                self.with_element_mut(path, |e| html::set_attr(e, attr, &v));
                if prop == "width" || prop == "height" {
                    // Resizing a canvas clears it.
                    if let Some(ops) = self.canvas_ops.get(path) {
                        ops.lock().clear();
                    }
                    self.canvas_transforms.remove(path);
                }
                if prop == "src" {
                    // <img> load event: fire onload listeners on
                    // a microtask (the image sweep in mod loads
                    // the actual pixels; handlers that read
                    // naturalWidth may see 0 until then).
                    let tag = self.with_element(path, |e| e.tag.clone())
                        .unwrap_or_default();
                    if tag == "img" {
                        let wrapper = self.element_wrapper(path);
                        let handler = self.get_member(&wrapper, "onload")
                            .unwrap_or(Value::Undefined);
                        if matches!(handler, Value::Function(_)) {
                            let event = self.make_event("load", wrapper.clone());
                            self.microtasks.push_back(Microtask::Call {
                                func: handler, args: vec![event],
                            });
                        }
                        let listeners = match &wrapper {
                            Value::Object(o) => o.lock().get("__listeners_load"),
                            _ => Value::Undefined,
                        };
                        if let Value::Array(arr) = listeners {
                            for f in arr.lock().clone() {
                                let event = self.make_event("load", wrapper.clone());
                                self.microtasks.push_back(Microtask::Call {
                                    func: f, args: vec![event],
                                });
                            }
                        }
                    }
                }
                self.needs_rerender = true;
                Ok(true)
            }
            "htmlFor" => {
                let v = value.to_string();
                self.with_element_mut(path, |e| html::set_attr(e, "for", &v));
                Ok(true)
            }
            "value" => {
                let v = value.to_string();
                let tag = self.with_element(path, |e| e.tag.clone()).unwrap_or_default();
                if tag == "textarea" {
                    self.with_element_mut(path, |e| html::set_text_content(e, &v));
                } else if tag == "select" {
                    // Mark the matching option selected.
                    self.with_element_mut(path, |e| {
                        fn walk(e: &mut html::Element, want: &str) {
                            for child in e.children.iter_mut() {
                                if let html::Node::Element(c) = child {
                                    if c.tag == "option" {
                                        let ov = c.get_attr("value")
                                            .map(String::from)
                                            .unwrap_or_else(|| html::text_content(c).trim().to_string());
                                        if ov == want {
                                            html::set_attr(c, "selected", "");
                                        } else {
                                            c.attributes.retain(|(k, _)| k != "selected");
                                        }
                                    }
                                    walk(c, want);
                                }
                            }
                        }
                        walk(e, &v);
                    });
                } else {
                    self.with_element_mut(path, |e| html::set_attr(e, "value", &v));
                }
                self.needs_rerender = true;
                Ok(true)
            }
            "checked" | "selected" | "disabled" | "readOnly" | "required"
            | "hidden" | "multiple" | "autofocus" | "open" | "controls"
            | "autoplay" | "loop" | "muted" => {
                let name = if prop == "readOnly" { "readonly" } else { prop };
                let on = value.is_truthy();
                self.with_element_mut(path, |e| {
                    if on {
                        html::set_attr(e, name, "");
                    } else {
                        e.attributes.retain(|(k, _)| k != name);
                    }
                });
                self.needs_rerender = true;
                Ok(true)
            }
            "contentEditable" => {
                let v = value.to_string();
                self.with_element_mut(path, |e| {
                    if v == "false" {
                        e.attributes.retain(|(k, _)| k != "contenteditable");
                    } else {
                        html::set_attr(e, "contenteditable", &v);
                    }
                });
                Ok(true)
            }
            "tabIndex" => {
                let v = value.to_string();
                self.with_element_mut(path, |e| html::set_attr(e, "tabindex", &v));
                Ok(true)
            }
            "selectionStart" | "selectionEnd" => {
                let wrapper = self.element_wrapper(path);
                let key = if prop == "selectionStart" { "__sel_start" } else { "__sel_end" };
                if let Value::Object(o) = wrapper {
                    o.lock().set(key, value);
                }
                Ok(true)
            }
            "data" | "nodeValue" => {
                let tag = self.with_element(path, |e| e.tag.clone())
                    .unwrap_or_default();
                if tag == "#text" || tag == "#comment" || tag == "#pi" {
                    // [LegacyNullToEmptyString]
                    let v = if matches!(value, Value::Null) {
                        String::new()
                    } else {
                        value.to_string()
                    };
                    self.text_node_set(path, &v);
                    Ok(true)
                } else {
                    Ok(true)
                }
            }
            "textContent" | "innerText" => {
                let v = if matches!(value, Value::Null) {
                    String::new()
                } else {
                    value.to_string()
                };
                let tag = self.with_element(path, |e| e.tag.clone())
                    .unwrap_or_default();
                if tag == "#text" || tag == "#comment" || tag == "#pi" {
                    self.text_node_set(path, &v);
                    return Ok(true);
                }
                if tag == "#document" || tag == "#doctype" {
                    return Ok(true);
                }
                let removed = self.all_child_wrappers(path);
                self.with_element_mut(path, |e| html::set_text_content(e, &v));
                self.needs_rerender = true;
                let added = self.all_child_wrappers(path);
                let path = String::from(path);
                self.queue_child_list_mutation(&path, added, removed, None, None);
                Ok(true)
            }
            "innerHTML" => {
                let v = value.to_string();
                let nodes = html::parse_fragment(&v);
                let removed = self.all_child_wrappers(path);
                self.with_element_mut(path, |e| e.children = nodes);
                self.needs_rerender = true;
                let added = self.all_child_wrappers(path);
                let path = String::from(path);
                self.queue_child_list_mutation(&path, added, removed, None, None);
                Ok(true)
            }
            "outerHTML" => {
                let v = value.to_string();
                let nodes = html::parse_fragment(&v);
                if let Some((parent, idx)) = split_parent_index(path) {
                    self.with_element_mut(&parent, |p| {
                        if idx < p.children.len() {
                            p.children.remove(idx);
                            for (j, node) in nodes.into_iter().enumerate() {
                                p.children.insert(idx + j, node);
                            }
                        }
                    });
                }
                self.needs_rerender = true;
                Ok(true)
            }
            "scrollTop" | "scrollLeft" => Ok(true),
            // [PutForwards=cssText] readonly attribute style.
            "style" => {
                self.style_set_css_text(path, &value.to_string());
                Ok(true)
            }
            // Read-only accessors (no setter in WebIDL): the
            // assignment is a no-op in sloppy mode and must NOT
            // fall through to a stored property, which would
            // shadow the synthesized getter forever after
            // (`e.classList = "foo"` poisoned every later
            // classList read — 1,410 WPT subtests in one file).
            "classList" | "dataset" | "children" | "childNodes"
            | "tagName" | "nodeName" | "nodeType" | "localName"
            | "namespaceURI" | "prefix" | "parentNode"
            | "parentElement" | "firstChild" | "lastChild"
            | "firstElementChild" | "lastElementChild"
            | "nextSibling" | "previousSibling"
            | "nextElementSibling" | "previousElementSibling"
            | "ownerDocument" | "isConnected" | "childElementCount"
            | "attributes" | "baseURI" | "shadowRoot"
            | "assignedSlot" | "offsetWidth" | "offsetHeight"
            | "offsetLeft" | "offsetTop" | "offsetParent"
            | "clientWidth" | "clientHeight" | "naturalWidth"
            | "naturalHeight" | "complete" | "content"
            | "contentWindow" | "contentDocument"
            | "isContentEditable" | "selectionDirection"
            | "scrollWidth" | "scrollHeight" => Ok(true),
            _ => Ok(false),
        }
    }

    /// DOM-synthesized document properties/methods.
    fn dom_document_get(&mut self, prop: &str) -> Result<Option<Value>, JsErr> {
        let dom = match &self.dom {
            Some(d) => d.clone(),
            None => return Ok(None),
        };
        let v = match prop {
            "documentElement" => self.element_wrapper(""),
            "body" => {
                let p = dom.lock();
                match html::find_first_tag(&p, "body") {
                    Some(path) => self.element_wrapper(&path),
                    None => Value::Null,
                }
            }
            "head" => {
                let p = dom.lock();
                match html::find_first_tag(&p, "head") {
                    Some(path) => self.element_wrapper(&path),
                    None => Value::Null,
                }
            }
            "title" => {
                let t = dom.lock();
                let title = html::find_first_tag(&t, "title")
                    .and_then(|p| html::element_at(&t, &p).map(html::text_content))
                    .unwrap_or_default();
                Value::String(title)
            }
            "cookie" => Value::String(
                crate::net::http::cookies::document_cookie(&self.base_url)),
            "activeElement" => match &self.active_path {
                Some(p) => self.element_wrapper(&p.clone()),
                None => {
                    let p = dom.lock();
                    match html::find_first_tag(&p, "body") {
                        Some(path) => self.element_wrapper(&path),
                        None => Value::Null,
                    }
                }
            },
            "readyState" => Value::String(String::from("complete")),
            "hidden" => Value::Boolean(false),
            "visibilityState" => Value::String(String::from("visible")),
            "fullscreenElement" | "pointerLockElement"
            | "webkitFullscreenElement" | "mozFullScreenElement" => Value::Null,
            "URL" | "documentURI" => Value::String(self.base_url.clone()),
            "referrer" => Value::String(String::new()),
            "domain" => Value::String(
                parse_url_parts(&self.base_url).map(|p| p.host).unwrap_or_default()),
            "location" => url_object(&self.base_url.clone()),
            "defaultView" => match self.window_obj.clone() {
                Some(w) => Value::Object(w),
                None => Value::Null,
            },
            "nodeType" => Value::Number(9.0),
            "nodeName" => Value::String(String::from("#document")),
            "characterSet" | "charset" => Value::String(String::from("UTF-8")),
            "compatMode" => Value::String(String::from("CSS1Compat")),
            "designMode" => Value::String(String::from("off")),
            "forms" => self.collection_wrapper(
                CollectionSpec::DocumentKind(String::from("forms"))),
            "images" => self.collection_wrapper(
                CollectionSpec::DocumentKind(String::from("images"))),
            "links" => self.collection_wrapper(
                CollectionSpec::DocumentKind(String::from("links"))),
            "scripts" => self.collection_wrapper(
                CollectionSpec::DocumentKind(String::from("scripts"))),
            "anchors" => self.collection_wrapper(
                CollectionSpec::DocumentKind(String::from("anchors"))),
            "embeds" | "plugins" => self.collection_wrapper(
                CollectionSpec::DocumentKind(String::from("embeds"))),
            "childNodes" => self.collection_wrapper(
                CollectionSpec::DocumentChildNodes(true)),
            "children" => self.collection_wrapper(
                CollectionSpec::DocumentChildNodes(false)),
            "styleSheets" => make_array(vec![]),
            "fonts" => make_object(vec![
                (String::from("ready"), {
                    let (p, inner) = self.new_promise();
                    self.settle_promise(&inner, PromiseState::Fulfilled, Value::Undefined);
                    p
                }),
                (String::from("check"), native_fn("check", 0, native_noop_bool)),
                (String::from("load"), native_fn("load", 0, native_promise_noop)),
            ]),
            "getElementById" => native_fn("getElementById", 0, native_dom_method),
            "querySelector" => native_fn("querySelector", 1, native_dom_method),
            "querySelectorAll" => native_fn("querySelectorAll", 2, native_dom_method),
            "getElementsByTagName" => native_fn("getElementsByTagName", 3, native_dom_method),
            "getElementsByTagNameNS" => native_fn("getElementsByTagNameNS", 96, native_dom_method),
            "getElementsByClassName" => native_fn("getElementsByClassName", 4, native_dom_method),
            "getElementsByName" => native_fn("getElementsByName", 66, native_dom_method),
            "createElement" => native_fn("createElement", 5, native_dom_method),
            "createElementNS" => native_fn("createElementNS", 67, native_dom_method),
            "createTextNode" => native_fn("createTextNode", 65, native_dom_method),
            "createDocumentFragment" => native_fn("createDocumentFragment", 68, native_dom_method),
            "createComment" => native_fn("createComment", 69, native_dom_method),
            "createProcessingInstruction" => native_fn(
                "createProcessingInstruction", 100, native_dom_method),
            "append" => native_fn("append", 30, native_dom_method),
            "prepend" => native_fn("prepend", 31, native_dom_method),
            "replaceChildren" => native_fn(
                "replaceChildren", 99, native_dom_method),
            "appendChild" => native_fn("appendChild", 6, native_dom_method),
            "insertBefore" => native_fn("insertBefore", 33, native_dom_method),
            "removeChild" => native_fn("removeChild", 7, native_dom_method),
            "replaceChild" => native_fn("replaceChild", 34, native_dom_method),
            "createRange" => native_fn("createRange", 70, native_dom_method),
            "createTreeWalker" => native_fn("createTreeWalker", 71, native_dom_method),
            "getSelection" => native_fn("getSelection", 72, native_dom_method),
            "execCommand" => native_fn("execCommand", 73, native_dom_method),
            "queryCommandState" => native_fn("queryCommandState", 74, native_dom_method),
            "queryCommandValue" => native_fn("queryCommandValue", 75, native_dom_method),
            "queryCommandSupported" => native_fn("queryCommandSupported", 76, native_dom_method),
            "queryCommandEnabled" => native_fn("queryCommandEnabled", 76, native_dom_method),
            "contains" => native_fn("contains", 77, native_dom_method),
            "write" => native_fn("write", 20, native_dom_method),
            "writeln" => native_fn("writeln", 21, native_dom_method),
            "open" | "close" => native_fn(prop, 78, native_dom_method),
            "addEventListener" => native_fn("addEventListener", 12, native_dom_method),
            "removeEventListener" => native_fn("removeEventListener", 13, native_dom_method),
            "dispatchEvent" => native_fn("dispatchEvent", 60, native_dom_method),
            "exitFullscreen" | "exitPointerLock" => native_fn(prop, 61, native_dom_method),
            "hasFocus" => native_fn("hasFocus", 79, native_dom_method),
            "doctype" => Value::Null,
            "parentNode" | "ownerDocument" | "textContent" => Value::Null,
            "firstChild" | "lastChild" | "firstElementChild"
            | "lastElementChild" => self.element_wrapper(""),
            "childElementCount" => Value::Number(1.0),
            "implementation" => self.implementation_object(),
            "createAttribute" => native_fn("createAttribute", 92, native_dom_method),
            "createAttributeNS" => native_fn("createAttributeNS", 98, native_dom_method),
            "adoptNode" => native_fn("adoptNode", 93, native_dom_method),
            "importNode" => native_fn("importNode", 94, native_dom_method),
            "compareDocumentPosition" => native_fn("compareDocumentPosition", 80, native_dom_method),
            "getRootNode" => native_fn("getRootNode", 81, native_dom_method),
            "normalize" => native_fn("normalize", 82, native_dom_method),
            "isEqualNode" => native_fn("isEqualNode", 83, native_dom_method),
            "ELEMENT_NODE" => Value::Number(1.0),
            "TEXT_NODE" => Value::Number(3.0),
            "COMMENT_NODE" => Value::Number(8.0),
            "DOCUMENT_NODE" => Value::Number(9.0),
            "DOCUMENT_FRAGMENT_NODE" => Value::Number(11.0),
            _ => return Ok(None),
        };
        Ok(Some(v))
    }

    fn implementation_object(&mut self) -> Value {
        make_object(vec![
            (String::from("hasFeature"),
             native_fn("hasFeature", 0, native_noop_bool)),
            (String::from("createDocumentType"),
             native_fn("createDocumentType", 101, native_dom_method)),
            (String::from("createDocument"),
             native_fn("createDocument", 102, native_dom_method)),
            (String::from("createHTMLDocument"),
             native_fn("createHTMLDocument", 103, native_dom_method)),
        ])
    }

    /// Wrap a detached element tree as a node value.
    fn detached_wrapper(&mut self, elem: html::Element) -> Value {
        let id = self.next_detached;
        self.next_detached += 1;
        self.detached.insert(id, elem);
        self.element_wrapper(&alloc::format!("d{}", id))
    }

    fn elements_by_tag_value(&mut self, tag: &str) -> Value {
        let paths = match &self.dom {
            Some(dom) => html::get_by_tag(&dom.lock(), tag),
            None => Vec::new(),
        };
        let mut out = Vec::new();
        for p in paths {
            out.push(self.element_wrapper(&p));
        }
        make_array(out)
    }

    fn form_data_entries(&mut self, path: &str) -> Vec<Value> {
        let mut out = Vec::new();
        fn walk(e: &html::Element, out: &mut Vec<Value>) {
            for child in &e.children {
                if let html::Node::Element(c) = child {
                    if matches!(c.tag.as_str(), "input" | "textarea" | "select")
                        && c.get_attr("disabled").is_none() {
                        if let Some(name) = c.get_attr("name") {
                            let ty = c.get_attr("type").unwrap_or("");
                            let skip = matches!(ty, "submit" | "button" | "reset" | "image")
                                || ((ty == "checkbox" || ty == "radio")
                                    && c.get_attr("checked").is_none());
                            if !skip {
                                let value = if c.tag == "textarea" {
                                    html::text_content(c)
                                } else {
                                    c.get_attr("value").unwrap_or("").to_string()
                                };
                                out.push(make_array(vec![
                                    Value::String(String::from(name)),
                                    Value::String(value),
                                ]));
                            }
                        }
                    }
                    walk(c, out);
                }
            }
        }
        if let Some(entries) = self.with_element(path, |e| {
            let mut v = Vec::new();
            walk(e, &mut v);
            v
        }) {
            out = entries;
        }
        out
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

    /// DOM-synthesized window properties/methods. Unknown names
    /// fall back to the global scope, so `window.foo` sees
    /// globals and (via set_member) defines them.
    fn dom_window_get(&mut self, prop: &str) -> Option<Value> {
        let v = match prop {
            "document" => return self.document_obj.clone().map(Value::Object),
            "window" | "self" | "globalThis" | "top" | "parent" | "frames" => {
                return self.window_obj.clone().map(Value::Object);
            }
            "innerWidth" | "outerWidth" => Value::Number(self.viewport_width),
            "innerHeight" | "outerHeight" => Value::Number(self.viewport_height),
            "devicePixelRatio" => Value::Number(1.0),
            "scrollX" | "pageXOffset" | "scrollY" | "pageYOffset" => Value::Number(0.0),
            "screenX" | "screenY" => Value::Number(0.0),
            "location" => url_object(&self.base_url.clone()),
            "navigator" => self.get("navigator"),
            "history" => self.get("history"),
            "localStorage" => self.get("localStorage"),
            "sessionStorage" => self.get("sessionStorage"),
            "alert" => native_fn("alert", 0, native_window_method),
            "confirm" => native_fn("confirm", 1, native_window_method),
            "prompt" => native_fn("prompt", 2, native_window_method),
            "print" => native_fn("print", 3, native_window_method),
            "setTimeout" => native_fn("setTimeout", 8, native_global_fn),
            "setInterval" => native_fn("setInterval", 9, native_global_fn),
            "clearTimeout" => native_fn("clearTimeout", 10, native_global_fn),
            "clearInterval" => native_fn("clearInterval", 11, native_global_fn),
            "requestAnimationFrame" => native_fn("requestAnimationFrame", 20, native_global_fn),
            "cancelAnimationFrame" => native_fn("cancelAnimationFrame", 21, native_global_fn),
            "getComputedStyle" => native_fn("getComputedStyle", 22, native_global_fn),
            "getSelection" => native_fn("getSelection", 25, native_global_fn),
            "matchMedia" => native_fn("matchMedia", 6, native_webapi),
            "fetch" => native_fn("fetch", 12, native_global_fn),
            "addEventListener" => native_fn("addEventListener", 12, native_dom_method),
            "removeEventListener" => native_fn("removeEventListener", 13, native_dom_method),
            "dispatchEvent" => native_fn("dispatchEvent", 60, native_dom_method),
            "scrollTo" | "scrollBy" => native_fn(prop, 26, native_global_fn),
            "open" => native_fn("open", 27, native_global_fn),
            "postMessage" => native_fn("postMessage", 29, native_global_fn),
            "close" | "focus" | "blur" | "stop" => {
                native_fn(prop, 28, native_global_fn)
            }
            "name" => Value::String(String::new()),
            "closed" => Value::Boolean(false),
            "length" => Value::Number(0.0),
            "event" => Value::Undefined,
            "CSS" => self.get("CSS"),
            "performance" => self.get("performance"),
            "crypto" => self.get("crypto"),
            "screen" => self.get("screen"),
            _ => {
                // Global fallback: window.Date, window.AudioContext
                // (undefined when absent — feature detection),
                // window.SomeApp assigned earlier, etc. Stored
                // window properties were checked before this.
                let v = self.global.vars.lock().get(prop).cloned();
                return v;
            }
        };
        Some(v)
    }

    /// Read one `style` property (kebab-case in computed styles;
    /// JS uses camelCase, e.g. `backgroundColor`).
    fn style_get(&self, path: &str, prop: &str) -> Value {
        match prop {
            "cssText" => {
                return self.with_element(path, |e| {
                    Value::String(e.computed_styles.iter()
                        .map(|(k, v)| alloc::format!("{}: {};", k, v))
                        .collect::<Vec<_>>().join(" "))
                }).unwrap_or(Value::String(String::new()));
            }
            "getPropertyValue" => return native_fn("getPropertyValue", 0, native_style_method),
            "setProperty" => return native_fn("setProperty", 1, native_style_method),
            "removeProperty" => return native_fn("removeProperty", 2, native_style_method),
            "length" => {
                return Value::Number(self.with_element(path, |e| {
                    e.computed_styles.len() as f64
                }).unwrap_or(0.0));
            }
            _ => {}
        }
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

    /// Cascaded declarations for the element at `path` and each
    /// ancestor (root first), via the same css::Cascade layout
    /// uses. getComputedStyle used to read only JS inline
    /// overrides, so stylesheet values (mahjong's --tile-width,
    /// padding-left, ...) came back "" and parseFloat gave NaN,
    /// collapsing the whole board to one stacked tile.
    fn computed_chain(&self, path: &str) -> Vec<Vec<(String, String)>> {
        use crate::browser::css::{Cascade, ElemCtx};
        if path.starts_with('d') {
            return Vec::new();
        }
        let Some(dom) = &self.dom else { return Vec::new() };
        let doc = dom.lock();
        // Element chain root..=target with sibling positions.
        let mut elems: Vec<&html::Element> = vec![&doc.root];
        let mut cur = &doc.root;
        if !path.is_empty() {
            for part in path.split('/') {
                let Ok(i) = part.parse::<usize>() else { return Vec::new() };
                match cur.children.get(i) {
                    Some(html::Node::Element(e)) => {
                        elems.push(e);
                        cur = e;
                    }
                    _ => return Vec::new(),
                }
            }
        }
        // Prefix paths for ElemCtx (hover/focus matching).
        let parts: Vec<&str> = if path.is_empty() {
            Vec::new()
        } else {
            path.split('/').collect()
        };
        let mut paths: Vec<String> = vec![String::new()];
        for i in 0..parts.len() {
            paths.push(parts[..=i].join("/"));
        }
        let mut chain: Vec<ElemCtx> = Vec::new();
        for (depth, elem) in elems.iter().enumerate() {
            let (index, sibling_count, type_index, type_count) = if depth == 0 {
                (0, 1, 0, 1)
            } else {
                let parent = elems[depth - 1];
                let sibs: Vec<&html::Element> = parent
                    .children
                    .iter()
                    .filter_map(|c| match c {
                        html::Node::Element(e) => Some(e),
                        _ => None,
                    })
                    .collect();
                let index = sibs
                    .iter()
                    .position(|s| core::ptr::eq(*s, *elem))
                    .unwrap_or(0);
                let type_index = sibs[..index]
                    .iter()
                    .filter(|s| s.tag == elem.tag)
                    .count();
                let type_count = sibs.iter().filter(|s| s.tag == elem.tag).count();
                (index, sibs.len(), type_index, type_count)
            };
            chain.push(ElemCtx {
                element: elem,
                index,
                sibling_count,
                type_index,
                type_count,
                path: &paths[depth],
            });
        }
        let cascade = Cascade::from_document(
            &doc,
            self.viewport_width as f32,
            self.viewport_height as f32,
        );
        let mut vars: Vec<(String, String)> = Vec::new();
        let mut out: Vec<Vec<(String, String)>> = Vec::new();
        for i in 0..chain.len() {
            let decls = cascade.declarations_for(&chain[..i], &chain[i], &vars);
            for (prop, value) in &decls {
                if prop.starts_with("--") {
                    vars.push((prop.clone(), value.clone()));
                }
            }
            out.push(decls);
        }
        out
    }

    /// getComputedStyle(el).prop / .getPropertyValue(name):
    /// cascaded value, inherited properties and custom properties
    /// resolved up the ancestor chain.
    fn computed_style_get(&self, path: &str, prop: &str) -> Value {
        match prop {
            "getPropertyValue" => {
                return native_fn("getPropertyValue", 0, native_computed_style)
            }
            "setProperty" | "removeProperty" => {
                // Computed style is read-only; accept and ignore.
                return native_fn(prop, 0, native_computed_style);
            }
            _ => {}
        }
        let chain = self.computed_chain(path);
        if chain.is_empty() {
            return self.style_get(path, prop);
        }
        if prop == "cssText" {
            let decls = chain.last().cloned().unwrap_or_default();
            return Value::String(
                decls
                    .iter()
                    .map(|(k, v)| alloc::format!("{}: {};", k, v))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
        if prop == "length" {
            return Value::Number(chain.last().map(|d| d.len()).unwrap_or(0) as f64);
        }
        let css = css_prop_name(prop);
        let inherited = css.starts_with("--")
            || matches!(
                css.as_str(),
                "color" | "font-family" | "font-size" | "font-weight"
                    | "font-style" | "line-height" | "text-align"
                    | "visibility" | "letter-spacing" | "white-space"
                    | "cursor" | "list-style-type" | "border-collapse"
                    | "border-spacing"
            );
        let levels: Vec<&Vec<(String, String)>> = if inherited {
            chain.iter().rev().collect()
        } else {
            chain.last().into_iter().collect()
        };
        for decls in levels {
            if let Some((_, v)) = decls.iter().rev().find(|(k, _)| k == &css) {
                if !v.trim().is_empty() {
                    return Value::String(v.clone());
                }
            }
        }
        // Used size for width/height when unspecified/auto.
        if css == "width" || css == "height" {
            let rect = self.element_rect(path);
            let v = if css == "width" { rect.2 } else { rect.3 };
            return Value::String(alloc::format!("{}px", v));
        }
        Value::String(String::new())
    }

    /// Write one `style` property and mark the page for re-layout.
    fn style_set(&mut self, path: &str, prop: &str, value: &str) {
        if !self.mutation_observers.is_empty() {
            let old = self.with_element(path, |e| {
                e.get_attr("style").map(String::from)
            }).flatten();
            self.queue_attribute_mutation(path, "style", None, old);
        }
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

    /// Compile an inline `on<event>="..."` attribute into a
    /// function with `event` as its parameter and the element as
    /// `this`, cached on the wrapper (recompiled if the
    /// attribute text changes).
    fn compile_inline_handler(&mut self, path: &str, prop: &str, code: &str) -> Value {
        let wrapper = self.element_wrapper(path);
        let cache_key = alloc::format!("__inline_{}", prop);
        let src_key = alloc::format!("__inline_src_{}", prop);
        if let Value::Object(o) = &wrapper {
            let borrowed = o.lock();
            if borrowed.get(&src_key).to_string() == code {
                let f = borrowed.get(&cache_key);
                if matches!(f, Value::Function(_)) {
                    return f;
                }
            }
        }
        let wrapped = alloc::format!("(function(event) {{\n{}\n}})", code);
        let value = match self.eval_inline_code(&wrapped) {
            Some(v) => v,
            None => return Value::Null,
        };
        if let Value::Object(o) = &wrapper {
            o.lock().set(&src_key, Value::String(String::from(code)));
            o.lock().set(&cache_key, value.clone());
        }
        value
    }

    /// Parse and evaluate a small code snippet in global scope,
    /// returning its completion value (for inline handlers).
    fn eval_inline_code(&mut self, code: &str) -> Option<Value> {
        let mut tokenizer = Tokenizer::new(code.as_bytes());
        let tokens = tokenizer.tokenize();
        let mut parser = Parser::new(tokens);
        let stmts = parser.parse().ok()?;
        match self.eval_statements(&stmts) {
            Ok(Flow::Normal(v)) => Some(v),
            _ => None,
        }
    }

    /// Build an event object from an EventInit. preventDefault /
    /// stopPropagation / stopImmediatePropagation set flags the
    /// dispatcher reads back off the object.
    fn make_event_init(&mut self, init: &EventInit, target: Value) -> Value {
        let key_code = if !init.key.is_empty() {
            // Legacy keyCode/which for common keys.
            match init.key.as_str() {
                "Enter" => 13.0,
                "Escape" => 27.0,
                " " => 32.0,
                "Backspace" => 8.0,
                "Tab" => 9.0,
                "Delete" => 46.0,
                "ArrowLeft" => 37.0,
                "ArrowUp" => 38.0,
                "ArrowRight" => 39.0,
                "ArrowDown" => 40.0,
                "Home" => 36.0,
                "End" => 35.0,
                "PageUp" => 33.0,
                "PageDown" => 34.0,
                k if k.chars().count() == 1 => {
                    k.chars().next().unwrap().to_ascii_uppercase() as u32 as f64
                }
                _ => 0.0,
            }
        } else {
            0.0
        };
        let mut props: Vec<(String, Value)> = vec![
            (String::from("type"), Value::String(init.type_.clone())),
            (String::from("target"), target.clone()),
            (String::from("currentTarget"), target),
            (String::from("bubbles"), Value::Boolean(init.bubbles)),
            (String::from("cancelable"), Value::Boolean(init.cancelable)),
            (String::from("defaultPrevented"), Value::Boolean(false)),
            (String::from("eventPhase"), Value::Number(2.0)),
            (String::from("timeStamp"), Value::Number(crate::drivers::timer::ticks() as f64)),
            (String::from("isTrusted"), Value::Boolean(true)),
            (String::from("clientX"), Value::Number(init.client_x)),
            (String::from("clientY"), Value::Number(init.client_y)),
            (String::from("pageX"), Value::Number(init.client_x)),
            (String::from("pageY"), Value::Number(init.client_y)),
            (String::from("screenX"), Value::Number(init.client_x)),
            (String::from("screenY"), Value::Number(init.client_y)),
            (String::from("offsetX"), Value::Number(init.client_x)),
            (String::from("offsetY"), Value::Number(init.client_y)),
            (String::from("button"), Value::Number(init.button as f64)),
            (String::from("buttons"), Value::Number(init.buttons as f64)),
            (String::from("detail"), Value::Number(init.detail as f64)),
            (String::from("key"), Value::String(init.key.clone())),
            (String::from("code"), Value::String(init.code.clone())),
            (String::from("keyCode"), Value::Number(key_code)),
            (String::from("which"), Value::Number(key_code)),
            (String::from("charCode"), Value::Number(
                if init.type_ == "keypress" { key_code } else { 0.0 })),
            (String::from("ctrlKey"), Value::Boolean(init.ctrl)),
            (String::from("altKey"), Value::Boolean(init.alt)),
            (String::from("shiftKey"), Value::Boolean(init.shift)),
            (String::from("metaKey"), Value::Boolean(init.meta)),
            (String::from("repeat"), Value::Boolean(false)),
            (String::from("preventDefault"), native_fn("preventDefault", 0, native_event_method)),
            (String::from("stopPropagation"), native_fn("stopPropagation", 1, native_event_method)),
            (String::from("stopImmediatePropagation"), native_fn("stopImmediatePropagation", 2, native_event_method)),
            (String::from("__stop"), Value::Boolean(false)),
            (String::from("__stop_immediate"), Value::Boolean(false)),
        ];
        if let Some(data) = &init.data {
            props.push((String::from("data"), Value::String(data.clone())));
        }
        make_object(props)
    }

    fn make_event(&mut self, type_: &str, target: Value) -> Value {
        self.make_event_init(&EventInit::new(type_), target)
    }

    /// The bubble chain for a target: the target, then element
    /// ancestors, then document, then window. Non-element
    /// targets (document/window/plain objects) bubble to window
    /// only when they are the document.
    fn bubble_chain(&mut self, target: &Value) -> Vec<Value> {
        let mut chain = vec![target.clone()];
        if let Value::Object(o) = target {
            let dom_ref = o.lock().dom.clone();
            match dom_ref {
                Some(DomRef::Element(path)) => {
                    let mut cur = path;
                    while let Some(parent) = parent_path(&cur) {
                        chain.push(self.element_wrapper(&parent));
                        cur = parent;
                    }
                    if let Some(d) = self.document_obj.clone() {
                        chain.push(Value::Object(d));
                    }
                    if let Some(w) = self.window_obj.clone() {
                        chain.push(Value::Object(w));
                    }
                }
                Some(DomRef::Document) => {
                    if let Some(w) = self.window_obj.clone() {
                        chain.push(Value::Object(w));
                    }
                }
                _ => {}
            }
        }
        chain
    }

    /// Run listeners + inline/on* handler for one node in the
    /// chain. Returns (handled, stop, stop_immediate).
    fn fire_at_node(&mut self, node: &Value, event: &Value, type_: &str)
        -> Result<bool, JsErr>
    {
        let mut handled = false;
        if let Value::Object(o) = node {
            // currentTarget tracks the node being fired at.
            if let Value::Object(eo) = event {
                eo.lock().set("currentTarget", node.clone());
            }
            let key = alloc::format!("__listeners_{}", type_);
            let listeners = o.lock().get(&key);
            if let Value::Array(arr) = listeners {
                let fns: Vec<Value> = arr.lock().clone();
                for f in fns {
                    if event_flag(event, "__stop_immediate") {
                        break;
                    }
                    // Returning false from an on* handler prevents
                    // the default (handled below for on* only).
                    self.call_value(&f, node.clone(), vec![event.clone()])?;
                    handled = true;
                }
            }
            if !event_flag(event, "__stop_immediate") {
                let on_key = alloc::format!("on{}", type_);
                // Stored handler, else inline attribute handler
                // (get_member compiles it for elements).
                let mut handler = o.lock().get(&on_key);
                if !matches!(handler, Value::Function(_)) {
                    let is_element = matches!(o.lock().dom, Some(DomRef::Element(_)));
                    if is_element {
                        handler = self.get_member(node, &on_key).unwrap_or(Value::Undefined);
                    }
                }
                if let Value::Function(_) = handler {
                    let ret = self.call_value(&handler, node.clone(), vec![event.clone()])?;
                    if matches!(ret, Value::Boolean(false)) {
                        if let Value::Object(eo) = event {
                            eo.lock().set("defaultPrevented", Value::Boolean(true));
                        }
                    }
                    handled = true;
                }
            }
        }
        Ok(handled)
    }

    /// Dispatch an event with full init to `target`, bubbling
    /// through ancestors/document/window when `bubbles` is set.
    /// Returns (handled, default_prevented).
    pub fn dispatch_event_init(&mut self, target: &Value, init: &EventInit)
        -> Result<(bool, bool), JsErr>
    {
        // Checkbox/radio click activation behaviour: toggle
        // before handlers run (a prevented click reverts it).
        let mut toggle: Option<(String, bool)> = None;
        if init.type_ == "click" {
            if let Value::Object(o) = target {
                let dom_ref = o.lock().dom.clone();
                if let Some(DomRef::Element(path)) = dom_ref {
                    let (tag, ty) = self.with_element(&path, |e| {
                        (e.tag.clone(), e.get_attr("type").unwrap_or("").to_string())
                    }).unwrap_or_default();
                    if tag == "input" && (ty == "checkbox" || ty == "radio") {
                        let was = self.with_element(&path, |e| {
                            e.get_attr("checked").is_some()
                        }).unwrap_or(false);
                        let now = if ty == "radio" { true } else { !was };
                        self.with_element_mut(&path, |e| {
                            if now {
                                html::set_attr(e, "checked", "");
                            } else {
                                e.attributes.retain(|(k, _)| k != "checked");
                            }
                        });
                        toggle = Some((path, was));
                        self.needs_rerender = true;
                    }
                }
            }
        }
        let event = self.make_event_init(init, target.clone());
        let chain = if init.bubbles {
            self.bubble_chain(target)
        } else {
            vec![target.clone()]
        };
        let mut handled = false;
        for node in &chain {
            if self.fire_at_node(node, &event, &init.type_)? {
                handled = true;
            }
            if event_flag(&event, "__stop") || event_flag(&event, "__stop_immediate") {
                break;
            }
        }
        let prevented = event_flag(&event, "defaultPrevented");
        if init.type_ == "click" {
            self.last_click_prevented = prevented;
            if let Some((path, was)) = toggle {
                if prevented {
                    self.with_element_mut(&path, |e| {
                        if was {
                            html::set_attr(e, "checked", "");
                        } else {
                            e.attributes.retain(|(k, _)| k != "checked");
                        }
                    });
                } else {
                    // input + change follow a successful toggle.
                    let t = self.element_wrapper(&path);
                    let _ = self.dispatch_event_init(&t, &EventInit::new("input"));
                    let _ = self.dispatch_event_init(&t, &EventInit::new("change"));
                }
            }
        }
        self.drain_microtasks();
        Ok((handled, prevented))
    }

    /// Dispatch an event of `type_` to `target` (bubbling).
    /// Returns whether any handler ran.
    pub fn dispatch_event(&mut self, target: &Value, type_: &str) -> Result<bool, JsErr> {
        let (handled, _) = self.dispatch_event_init(target, &EventInit::new(type_))?;
        Ok(handled)
    }

    /// Dispatch an event to the element at `path` — the input
    /// slices' entry point. Returns (handled, default_prevented).
    pub fn dispatch_event_at(&mut self, path: &str, init: &EventInit) -> (bool, bool) {
        self.steps = 0;
        let target = self.element_wrapper(path);
        match self.dispatch_event_init(&target, init) {
            Ok(r) => r,
            Err(JsErr::Throw(v)) => {
                self.log(&alloc::format!("Uncaught {} in {} handler", v.to_string(), init.type_));
                (false, false)
            }
            Err(_) => (false, false),
        }
    }

    /// Dispatch a key event to the focused element (or body).
    /// `key` is the JS key value ("a", "Enter", "ArrowLeft"),
    /// `code` the physical code ("KeyA", "Enter").
    pub fn dispatch_key(&mut self, type_: &str, key: &str, code: &str,
                        ctrl: bool, alt: bool, shift: bool, meta: bool) -> (bool, bool) {
        let path = match &self.active_path {
            Some(p) => p.clone(),
            None => match &self.dom {
                Some(dom) => html::find_first_tag(&dom.lock(), "body").unwrap_or_default(),
                None => String::new(),
            },
        };
        let mut init = EventInit::new(type_);
        init.key = String::from(key);
        init.code = String::from(code);
        init.ctrl = ctrl;
        init.alt = alt;
        init.shift = shift;
        init.meta = meta;
        self.dispatch_event_at(&path, &init)
    }

    /// Set focus to the element at `path` (or clear with None),
    /// firing blur/focusout on the old element and focus/focusin
    /// on the new one. For the desktop slice's click handling.
    pub fn set_focus_path(&mut self, path: Option<&str>) {
        self.steps = 0;
        let old = self.active_path.clone();
        if old.as_deref() == path {
            return;
        }
        if let Some(old_path) = old {
            let t = self.element_wrapper(&old_path);
            let mut init = EventInit::new("blur");
            init.bubbles = false;
            let _ = self.dispatch_event_init(&t, &init);
            let _ = self.dispatch_event_init(&t, &EventInit::new("focusout"));
        }
        self.active_path = path.map(String::from);
        if let Some(new_path) = path {
            let t = self.element_wrapper(new_path);
            let mut init = EventInit::new("focus");
            init.bubbles = false;
            let _ = self.dispatch_event_init(&t, &init);
            let _ = self.dispatch_event_init(&t, &EventInit::new("focusin"));
        }
        self.needs_rerender = true;
    }

    /// Dispatch a click on the element at `path`. Returns whether a
    /// handler ran.
    pub fn dispatch_click(&mut self, path: &str) -> bool {
        self.dispatch_event_at(path, &EventInit::new("click")).0
    }

    /// Click with coordinates; also returns the href of the
    /// nearest enclosing anchor when the click was not prevented
    /// (so mod can navigate), else None.
    pub fn dispatch_click_coords(&mut self, path: &str, x: f64, y: f64)
        -> (bool, Option<String>)
    {
        let mut init = EventInit::new("click");
        init.client_x = x;
        init.client_y = y;
        init.detail = 1;
        let (handled, prevented) = self.dispatch_event_at(path, &init);
        let href = if prevented {
            None
        } else {
            // Nearest ancestor-or-self <a href>.
            let mut cur = String::from(path);
            loop {
                let found = self.with_element(&cur, |e| {
                    if e.tag == "a" {
                        e.get_attr("href").map(String::from)
                    } else {
                        None
                    }
                }).flatten();
                if found.is_some() || cur.is_empty() {
                    break found;
                }
                cur = match cur.rfind('/') {
                    Some(i) => String::from(&cur[..i]),
                    None => String::new(),
                };
            }
        };
        (handled, href)
    }

    /// Fire the `load` event on `window` (after all scripts ran).
    /// Also fires DOMContentLoaded on document first, and the
    /// body onload attribute handler.
    pub fn fire_load(&mut self) {
        self.steps = 0;
        if let Some(d) = self.document_obj.clone() {
            let target = Value::Object(d);
            let _ = self.dispatch_event(&target, "DOMContentLoaded");
        }
        // <body onload="...">
        if let Some(dom) = self.dom.clone() {
            let body_path = html::find_first_tag(&dom.lock(), "body");
            if let Some(body_path) = body_path {
                let body = self.element_wrapper(&body_path);
                // Non-bubbling: window load fires separately
                // below, and must not run twice.
                let mut init = EventInit::new("load");
                init.bubbles = false;
                let _ = self.dispatch_event_init(&body, &init);
            }
        }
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
        self.drain_microtasks();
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
fn native_eval(ctx: &mut JsContext, _kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match args.first() {
        Some(Value::String(code)) => ctx.eval_code(&code.clone(), false),
        Some(v) => Ok(v.clone()),
        None => Ok(Value::Undefined),
    }
}

fn native_function_ctor(ctx: &mut JsContext, _kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let (params, body) = match args.split_last() {
        Some((last, rest)) => (
            rest.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(","),
            last.to_string(),
        ),
        None => (String::new(), String::new()),
    };
    let src = alloc::format!("(function anonymous({}) {{\n{}\n}})", params, body);
    let mut tokenizer = Tokenizer::new(src.as_bytes());
    let tokens = tokenizer.tokenize();
    let mut parser = Parser::new(tokens);
    let stmts = parser.parse().map_err(|_| {
        ctx.throw_error("SyntaxError", String::from("Invalid Function constructor arguments"))
    })?;
    if let Some(Statement::Expr(Expr::Function { params, body, .. })) = stmts.into_iter().next() {
        let mut f = Function::user(String::from("anonymous"), params, body.clone(), ctx.global.clone());
        f.is_strict = has_use_strict(&body);
        Ok(Value::Function(Arc::new(f)))
    } else {
        Err(ctx.throw_error("SyntaxError", String::from("Invalid Function constructor arguments")))
    }
}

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
        11 => sin_approx(n(0)),
        12 => cos_approx(n(0)),
        13 => sin_approx(n(0)) / cos_approx(n(0)),
        14 => asin_approx(n(0)),
        15 => core::f64::consts::FRAC_PI_2 - asin_approx(n(0)),
        16 => atan_approx(n(0)),
        17 => {
            let (y, x) = (n(0), n(1));
            if x > 0.0 {
                atan_approx(y / x)
            } else if x < 0.0 {
                if y >= 0.0 {
                    atan_approx(y / x) + core::f64::consts::PI
                } else {
                    atan_approx(y / x) - core::f64::consts::PI
                }
            } else if y > 0.0 {
                core::f64::consts::FRAC_PI_2
            } else if y < 0.0 {
                -core::f64::consts::FRAC_PI_2
            } else {
                0.0
            }
        }
        18 => {
            let mut sum = 0.0;
            for a in &args {
                let v = a.to_number();
                sum += v * v;
            }
            sqrt_approx(sum)
        }
        19 => {
            let x = n(0);
            if x < 0.0 { f64::NAN } else if x == 0.0 { f64::NEG_INFINITY } else { ln_approx(x) }
        }
        20 => {
            let x = n(0);
            if x < 0.0 { f64::NAN } else if x == 0.0 { f64::NEG_INFINITY } else { ln_approx(x) / core::f64::consts::LN_2 }
        }
        21 => {
            let x = n(0);
            if x < 0.0 { f64::NAN } else if x == 0.0 { f64::NEG_INFINITY } else { ln_approx(x) / core::f64::consts::LN_10 }
        }
        22 => exp_approx(n(0)),
        23 => cbrt_approx(n(0)),
        24 => (exp_approx(n(0)) - exp_approx(-n(0))) / 2.0,
        25 => (exp_approx(n(0)) + exp_approx(-n(0))) / 2.0,
        26 => {
            let e = exp_approx(2.0 * n(0));
            (e - 1.0) / (e + 1.0)
        }
        27 => exp_approx(n(0)) - 1.0,
        28 => ln_approx(1.0 + n(0)),
        29 => n(0) as f32 as f64,
        30 => (n(0) as i64 as u32).leading_zeros() as f64,
        31 => ((n(0) as i64 as i32).wrapping_mul(n(1) as i64 as i32)) as f64,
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
            {
                let borrowed = o.lock();
                if let Some(ms) = borrowed.date_ms {
                    return Some(json_escape(&date_to_iso(ms)));
                }
                if let Some(t) = &borrowed.typed {
                    if t.elem != 255 {
                        let items: Vec<String> = typed_values(t).iter()
                            .map(|v| if v.is_nan() || v.is_infinite() {
                                String::from("null")
                            } else {
                                fmt_number(*v)
                            })
                            .collect();
                        return Some(alloc::format!("[{}]", items.join(",")));
                    }
                }
            }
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

pub fn describe_own_property(target: &Value, key: &str) -> Value {
    match target {
        Value::Object(o) => {
            let o = o.lock();
            let (w, e, c) = o.desc(key);
            if o.getters.contains_key(key) || o.setters.contains_key(key) {
                return make_object(vec![
                    (String::from("get"), o.getters.get(key).cloned().unwrap_or(Value::Undefined)),
                    (String::from("set"), o.setters.get(key).cloned().unwrap_or(Value::Undefined)),
                    (String::from("enumerable"), Value::Boolean(e)),
                    (String::from("configurable"), Value::Boolean(c)),
                ]);
            }
            match o.properties.get(key) {
                Some(v) => make_object(vec![
                    (String::from("value"), v.clone()),
                    (String::from("writable"), Value::Boolean(w)),
                    (String::from("enumerable"), Value::Boolean(e)),
                    (String::from("configurable"), Value::Boolean(c)),
                ]),
                None => Value::Undefined,
            }
        }
        Value::Array(a) => {
            if key == "length" {
                return make_object(vec![
                    (String::from("value"), Value::Number(a.lock().len() as f64)),
                    (String::from("writable"), Value::Boolean(true)),
                    (String::from("enumerable"), Value::Boolean(false)),
                    (String::from("configurable"), Value::Boolean(false)),
                ]);
            }
            match key.parse::<usize>() {
                Ok(i) if i < a.lock().len() => make_object(vec![
                    (String::from("value"), a.lock()[i].clone()),
                    (String::from("writable"), Value::Boolean(true)),
                    (String::from("enumerable"), Value::Boolean(true)),
                    (String::from("configurable"), Value::Boolean(true)),
                ]),
                _ => Value::Undefined,
            }
        }
        Value::String(st) => {
            if key == "length" {
                return make_object(vec![
                    (String::from("value"), Value::Number(st.chars().count() as f64)),
                    (String::from("writable"), Value::Boolean(false)),
                    (String::from("enumerable"), Value::Boolean(false)),
                    (String::from("configurable"), Value::Boolean(false)),
                ]);
            }
            Value::Undefined
        }
        Value::Function(f) => {
            let (val, w, e, c) = match key {
                "name" => (Value::String(f.name.clone()), false, false, true),
                "length" => (Value::Number(function_length(&f.params) as f64), false, false, true),
                "prototype" => (Value::Object(function_prototype(f)), true, false, false),
                _ => match f.props.lock().get(key).cloned() {
                    Some(v) => (v, true, true, true),
                    None => return Value::Undefined,
                },
            };
            make_object(vec![
                (String::from("value"), val),
                (String::from("writable"), Value::Boolean(w)),
                (String::from("enumerable"), Value::Boolean(e)),
                (String::from("configurable"), Value::Boolean(c)),
            ])
        }
        _ => Value::Undefined,
    }
}

/// Object.keys / values / entries / assign (kind 0/1/2/3).
/// Object.getPrototypeOf(fn): the parent constructor for
/// classes / error subtypes, else Function (whose own
/// prototype chain ends here rather than looping).
fn function_proto_of(ctx: &JsContext, f: &Function) -> Value {
    if let Some(parent) = &f.parent_ctor {
        return parent.clone();
    }
    match f.name.as_str() {
        "Function" => Value::Null,
        "TypeError" | "RangeError" | "SyntaxError" | "ReferenceError"
        | "EvalError" | "URIError" | "AggregateError" | "DOMException" => {
            ctx.global.get("Error").unwrap_or(Value::Null)
        }
        _ => ctx.global.get("Function").unwrap_or(Value::Null),
    }
}

fn native_object(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    match kind {
        0 | 1 | 2 => {
            let mut out = Vec::new();
            if value_proxy(&target).is_some() {
                // Stage 63 (Proxy): keys come from the ownKeys
                // trap; values go through the get trap.
                for k in ctx.enumerable_keys(&target)? {
                    match kind {
                        0 => out.push(Value::String(k.clone())),
                        1 => out.push(ctx.get_member(&target, &k)?),
                        _ => out.push(make_array(vec![Value::String(k.clone()), ctx.get_member(&target, &k)?])),
                    }
                }
            } else if matches!(&target, Value::Object(o)
                if o.lock().typed.is_some()
                    || matches!(o.lock().dom, Some(DomRef::Dataset(_)) | Some(DomRef::ClassList(_))))
            {
                for k in ctx.enumerable_keys(&target)? {
                    match kind {
                        0 => out.push(Value::String(k.clone())),
                        1 => out.push(ctx.get_member(&target, &k)?),
                        _ => out.push(make_array(vec![
                            Value::String(k.clone()), ctx.get_member(&target, &k)?])),
                    }
                }
            } else if let Value::Object(_) = &target {
                for k in ctx.enumerable_keys(&target)? {
                    match kind {
                        0 => out.push(Value::String(k.clone())),
                        1 => out.push(ctx.get_member(&target, &k)?),
                        _ => out.push(make_array(vec![
                            Value::String(k.clone()), ctx.get_member(&target, &k)?])),
                    }
                }
            } else if let Value::Array(a) = &target {
                let items = a.lock().clone();
                for (i, v) in items.into_iter().enumerate() {
                    match kind {
                        0 => out.push(Value::String(alloc::format!("{}", i))),
                        1 => out.push(v),
                        _ => out.push(make_array(vec![
                            Value::String(alloc::format!("{}", i)), v])),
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
                        for k in ctx.enumerable_keys(src)? {
                            let v = ctx.get_member(src, &k)?;
                            ctx.set_member(&target, &k, v)?;
                        }
                    } else if matches!(src, Value::Object(_) | Value::Array(_)) {
                        for k in ctx.enumerable_keys(src)? {
                            let v = ctx.get_member(src, &k)?;
                            ctx.set_member(&target, &k, v)?;
                        }
                    }
                }
            }
            Ok(target)
        }
        4 => {
            // fromEntries(iterable of [k, v])
            let out = make_object(vec![]);
            if let Some(src) = args.first() {
                for pair in ctx.iterable_values(src) {
                    let kv = ctx.iterable_values(&pair);
                    if kv.len() >= 2 {
                        ctx.set_member(&out, &kv[0].to_string(), kv[1].clone())?;
                    }
                }
            }
            Ok(out)
        }
        5 => {
            // hasOwn(obj, key)
            let key = arg_str(&args, 1);
            Ok(Value::Boolean(match &target {
                Value::Object(o) => { let o=o.lock(); o.properties.contains_key(&key)||o.getters.contains_key(&key)||o.setters.contains_key(&key) }
                Value::Array(a) => key == "length"
                    || key.parse::<usize>().map(|i| i < a.lock().len()).unwrap_or(false),
                _ => false,
            }))
        }
        6 | 7 | 20 => {
            if let Value::Object(o) = &target {
                let mut o = o.lock();
                o.extensible = false;
                if kind != 20 {
                    let keys: Vec<String> = o.properties.keys().cloned()
                        .chain(o.getters.keys().cloned())
                        .chain(o.setters.keys().cloned()).collect();
                    for k in keys {
                        let (w, e, _c) = o.desc(&k);
                        o.descriptors.insert(k, (if kind == 6 { false } else { w }, e, false));
                    }
                }
            }
            Ok(target)
        }
        8 | 19 => Ok(Value::Boolean(match &target {
            Value::Object(o) => {
                let o = o.lock();
                !o.extensible && o.properties.keys().all(|k| {
                    let (w, _e, c) = o.desc(k);
                    !c && (kind == 19 || !w)
                }) && o.getters.keys().chain(o.setters.keys())
                    .all(|k| !o.desc(k).2)
            }
            Value::Array(_) => false,
            _ => true,
        })),
        17 => Ok(make_array(ctx.own_keys(&target)?.into_iter()
            .map(Value::String).collect())),
        18 => Ok(Value::Boolean(match &target {
            Value::Object(o) => o.lock().extensible,
            Value::Array(_) | Value::Function(_) => true,
            _ => false,
        })),
        9 => {
            let other = args.get(1).cloned().unwrap_or(Value::Undefined);
            let same = match (&target, &other) {
                (Value::Number(a), Value::Number(b)) => {
                    (a.is_nan() && b.is_nan())
                        || (a == b && (*a != 0.0 || a.is_sign_positive() == b.is_sign_positive()))
                }
                _ => strict_eq(&target, &other),
            };
            Ok(Value::Boolean(same))
        }
        10 => Ok(match &target {
            Value::Object(o) => match o.lock().proto.clone() {
                Some(proto) => Value::Object(proto),
                None => Value::Null,
            },
            Value::Function(f) => function_proto_of(ctx, f),
            _ => Value::Null,
        }),
        11 => {
            match args.get(1) {
                Some(Value::Object(_)) | Some(Value::Null) => {}
                _ => return Err(ctx.throw_error("TypeError",
                    String::from("Object prototype may only be an Object or null"))),
            }
            if let Value::Object(o) = &target {
                if !o.lock().extensible {
                    return Err(ctx.throw_error("TypeError",
                        String::from("Cannot set prototype of a non-extensible object")));
                }
                o.lock().proto = match args.get(1) {
                    Some(Value::Object(p)) => Some(p.clone()),
                    _ => None,
                };
            }
            Ok(target)
        }
        12 => {
            let key = arg_str(&args, 1);
            // WebIDL [[DefineOwnProperty]]: indexed/named
            // properties of collections and token lists cannot
            // be (re)defined.
            if let Value::Object(o) = &target {
                let dom = o.lock().dom.clone();
                let blocked = match &dom {
                    Some(DomRef::Collection(spec)) => {
                        let spec = spec.clone();
                        canonical_index(&key).is_some()
                            || ctx.collection_named(&spec, &key).is_some()
                    }
                    Some(DomRef::ClassList(_)) => {
                        canonical_index(&key).is_some()
                    }
                    _ => false,
                };
                if blocked {
                    return Err(ctx.throw_error("TypeError",
                        alloc::format!(
                            "Cannot define property {} on collection",
                            key)));
                }
            }
            let desc = args.get(2).cloned().unwrap_or(Value::Undefined);
            if !matches!(desc, Value::Object(_) | Value::Function(_)) {
                return Err(ctx.throw_error("TypeError",
                    String::from("Property description must be an object")));
            }
            let has = |ctx: &mut JsContext, k: &str| ctx.has_property(&desc, k).unwrap_or(false);
            let has_value = has(ctx, "value");
            let has_writable = has(ctx, "writable");
            let has_get = has(ctx, "get");
            let has_set = has(ctx, "set");
            if (has_value || has_writable) && (has_get || has_set) {
                return Err(ctx.throw_error("TypeError",
                    String::from("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute")));
            }
            let getter = ctx.get_member(&desc, "get").unwrap_or(Value::Undefined);
            let setter = ctx.get_member(&desc, "set").unwrap_or(Value::Undefined);
            if has_get && !matches!(getter, Value::Function(_) | Value::Undefined) {
                return Err(ctx.throw_error("TypeError", String::from("Getter must be a function")));
            }
            if has_set && !matches!(setter, Value::Function(_) | Value::Undefined) {
                return Err(ctx.throw_error("TypeError", String::from("Setter must be a function")));
            }
            let value = ctx.get_member(&desc, "value").unwrap_or(Value::Undefined);
            let flag = |ctx: &mut JsContext, k: &str| -> Option<bool> {
                if ctx.has_property(&desc, k).unwrap_or(false) {
                    Some(ctx.get_member(&desc, k).map(|v| v.is_truthy()).unwrap_or(false))
                } else { None }
            };
            let f_writable = flag(ctx, "writable");
            let f_enumerable = flag(ctx, "enumerable");
            let f_configurable = flag(ctx, "configurable");
            match &target {
                Value::Object(o) => {
                    let mut o = o.lock();
                    let exists = o.properties.contains_key(&key)
                        || o.getters.contains_key(&key)
                        || o.setters.contains_key(&key);
                    if !exists && !o.extensible {
                        return Err(ctx.throw_error("TypeError",
                            alloc::format!("Cannot define property {}, object is not extensible", key)));
                    }
                    let cur = if exists { o.desc(&key) } else { (false, false, false) };
                    if exists && !cur.2 {
                        if f_configurable == Some(true)
                            || f_enumerable.map(|e| e != cur.1).unwrap_or(false) {
                            return Err(ctx.throw_error("TypeError",
                                alloc::format!("Cannot redefine property: {}", key)));
                        }
                    }
                    let is_accessor = has_get || has_set
                        || (!has_value && !has_writable
                            && (o.getters.contains_key(&key) || o.setters.contains_key(&key)));
                    if is_accessor {
                        o.properties.remove(&key);
                        if has_get {
                            if matches!(getter, Value::Function(_)) {
                                o.getters.insert(key.clone(), getter);
                            } else { o.getters.remove(&key); }
                        }
                        if has_set {
                            if matches!(setter, Value::Function(_)) {
                                o.setters.insert(key.clone(), setter);
                            } else { o.setters.remove(&key); }
                        }
                        if !o.getters.contains_key(&key) && !o.setters.contains_key(&key) {
                            o.properties.insert(key.clone(), Value::Undefined);
                        }
                    } else {
                        o.getters.remove(&key);
                        o.setters.remove(&key);
                        if has_value || !exists {
                            o.properties.insert(key.clone(), value);
                        }
                    }
                    o.descriptors.insert(key.clone(), (
                        f_writable.unwrap_or(cur.0),
                        f_enumerable.unwrap_or(cur.1),
                        f_configurable.unwrap_or(cur.2),
                    ));
                }
                Value::Array(_) => {
                    if has_value { ctx.set_member(&target, &key, value)?; }
                }
                Value::Function(f) => {
                    if has_value { f.props.lock().insert(key, value); }
                }
                _ => return Err(ctx.throw_error("TypeError",
                    String::from("Object.defineProperty called on non-object"))),
            }
            Ok(target)
        }
        13 => {
            if let Some(descs) = args.get(1).cloned() {
                for k in ctx.own_keys(&descs)? {
                    let desc = ctx.get_member(&descs, &k)?;
                    // Reuse the defineProperty arm via a direct call.
                    native_object(ctx, 12, Value::Undefined, vec![
                        target.clone(), Value::String(k), desc])?;
                }
            }
            Ok(target)
        }
        14 => {
            let key = arg_str(&args, 1);
            Ok(ctx.describe_own_ctx(&target, &key))
        }
        15 => {
            let out = make_object(vec![]);
            for k in ctx.own_keys(&target)? {
                let desc = native_object(ctx, 14, Value::Undefined, vec![
                    target.clone(), Value::String(k.clone())])?;
                ctx.set_member(&out, &k, desc)?;
            }
            Ok(out)
        }
        16 => {
            // create(proto, descriptors?)
            let out = Arc::new(Mutex::new(JsObject::new()));
            if let Some(Value::Object(proto)) = args.first() {
                out.lock().proto = Some(proto.clone());
            }
            let out = Value::Object(out);
            if let Some(descs) = args.get(1).cloned() {
                native_object(ctx, 13, Value::Undefined, vec![out.clone(), descs])?;
            }
            Ok(out)
        }
        _ => Ok(Value::Undefined),
    }
}

/// Array.isArray (0) / Array.from (1) / Array.of (2).
fn native_array_static(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        1 => {
            let src = args.first().cloned().unwrap_or(Value::Undefined);
            let mut items = ctx.iterable_values(&src);
            if items.is_empty() {
                // Array-like {length: n, 0: .., 1: ..}
                if let Value::Object(_) = &src {
                    let len = ctx.get_member(&src, "length").map(|v| v.to_number()).unwrap_or(0.0);
                    if len > 0.0 && len < 1_000_000.0 {
                        for i in 0..len as usize {
                            items.push(ctx.get_index(&src, &Value::Number(i as f64))?);
                        }
                    }
                }
            }
            if let Some(map_fn) = args.get(1).cloned() {
                if matches!(map_fn, Value::Function(_)) {
                    let mut out = Vec::new();
                    for (i, item) in items.into_iter().enumerate() {
                        out.push(ctx.call_value(&map_fn, Value::Undefined, vec![
                            item, Value::Number(i as f64)])?);
                    }
                    items = out;
                }
            }
            Ok(make_array(items))
        }
        2 => Ok(make_array(args)),
        _ => Ok(Value::Boolean(matches!(args.first(), Some(Value::Array(_))))),
    }
}

/// Stage 63 (Proxy): the Proxy constructor (kind 0 — calling it
/// as a function throws; `new Proxy` is built in eval_new),
/// Proxy.revocable (kind 1) and the revoke function (kind 2).
fn native_proxy_ctor(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => Err(ctx.throw_error("TypeError", String::from("Proxy constructor requires 'new'"))),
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
        _ => Err(throw_error_value("TypeError", String::from("Reflect target must be an object"))),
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
                    return Err(ctx.throw_error("TypeError", String::from("Reflect.apply arguments must be an array")))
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
                    return Err(ctx.throw_error("TypeError", String::from("Reflect.construct arguments must be an array")))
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
                let t = p.target.clone();
                return Ok(ctx.describe_own_ctx(&t, &prop(1)));
            }
            Ok(ctx.describe_own_ctx(&target, &prop(1)))
        }
        8 => {
            // defineProperty(target, prop, descriptor)
            reflect_target_ok(&target)?;
            let desc = args.get(2).cloned().unwrap_or(Value::Undefined);
            if !matches!(desc, Value::Object(_)) {
                return Err(ctx.throw_error("TypeError", String::from("Property description must be an object")));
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
            match native_object(ctx, 12, Value::Undefined,
                vec![target.clone(), Value::String(prop(1)), desc]) {
                Ok(_) => Ok(Value::Boolean(true)),
                Err(JsErr::Throw(_)) => Ok(Value::Boolean(false)),
                Err(e) => Err(e),
            }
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
                Value::Function(f) => function_proto_of(ctx, f),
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
            reflect_target_ok(&target)?;
            Ok(Value::Boolean(match &target {
                Value::Object(o) => o.lock().extensible,
                _ => true,
            }))
        }
        _ => {
            reflect_target_ok(&target)?;
            if let Value::Object(o) = &target { o.lock().extensible = false; }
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
        20 => {
            // requestAnimationFrame(cb): a 16 ms timer whose
            // argument is a performance-style timestamp. Returns
            // the timer id (cancelAnimationFrame clears it).
            let Some(f) = args.first().cloned() else {
                return Ok(Value::Number(0.0));
            };
            if !matches!(f, Value::Function(_)) {
                return Ok(Value::Number(0.0));
            }
            let id = ctx.next_timer_id;
            ctx.next_timer_id = ctx.next_timer_id.wrapping_add(1).max(1);
            let ts = crate::drivers::timer::ticks() as f64 + 16.0;
            ctx.timers.push(JsTimer {
                id,
                due_ms: crate::drivers::timer::ticks().saturating_add(16),
                interval_ms: None,
                func: f,
                args: vec![Value::Number(ts)],
            });
            Ok(Value::Number(id as f64))
        }
        21 => {
            let id = args.first().map(|v| v.to_number() as u32).unwrap_or(0);
            ctx.timers.retain(|t| t.id != id);
            Ok(Value::Undefined)
        }
        22 => {
            // getComputedStyle(el): a style-like object reading
            // the element's computed styles, with getPropertyValue.
            let el = args.first().cloned().unwrap_or(Value::Undefined);
            let path = match &el {
                Value::Object(o) => match &o.lock().dom {
                    Some(DomRef::Element(p)) => p.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            let style = ctx.style_wrapper(&path);
            if let Value::Object(o) = &style {
                o.lock().set("getPropertyValue", native_fn("getPropertyValue", 0, native_computed_style));
                o.lock().set("__path", Value::String(path));
                o.lock().set("__computed", Value::Boolean(true));
            }
            Ok(style)
        }
        23 => {
            // structuredClone: deep copy of plain data.
            fn clone_value(v: &Value, depth: usize) -> Value {
                if depth > 64 {
                    return Value::Undefined;
                }
                match v {
                    Value::Array(a) => make_array(
                        a.lock().iter().map(|x| clone_value(x, depth + 1)).collect()),
                    Value::Object(o) => {
                        let borrowed = o.lock();
                        if let Some(ms) = borrowed.date_ms {
                            let out = Arc::new(Mutex::new(JsObject::new()));
                            out.lock().date_ms = Some(ms);
                            out.lock().ctor = Some(String::from("Date"));
                            return Value::Object(out);
                        }
                        if let Some(t) = &borrowed.typed {
                            let bytes = t.buffer.lock().clone();
                            let out = Arc::new(Mutex::new(JsObject::new()));
                            out.lock().typed = Some(TypedData {
                                elem: t.elem,
                                buffer: Arc::new(Mutex::new(bytes)),
                                byte_offset: t.byte_offset,
                                length: t.length,
                            });
                            out.lock().ctor = borrowed.ctor.clone();
                            return Value::Object(out);
                        }
                        let props: Vec<(String, Value)> = borrowed.properties.iter()
                            .filter(|(k, _)| !k.starts_with("__listeners_"))
                            .map(|(k, val)| (k.clone(), clone_value(val, depth + 1)))
                            .collect();
                        make_object(props)
                    }
                    other => other.clone(),
                }
            }
            Ok(clone_value(&args.first().cloned().unwrap_or(Value::Undefined), 0))
        }
        24 => {
            // setImmediate(cb, ...args)
            let Some(f) = args.first().cloned() else {
                return Ok(Value::Number(0.0));
            };
            let id = ctx.next_timer_id;
            ctx.next_timer_id = ctx.next_timer_id.wrapping_add(1).max(1);
            ctx.timers.push(JsTimer {
                id,
                due_ms: crate::drivers::timer::ticks(),
                interval_ms: None,
                func: f,
                args: args.get(1..).map(|a| a.to_vec()).unwrap_or_default(),
            });
            Ok(Value::Number(id as f64))
        }
        25 => Ok(ctx.make_selection()),
        // scrollTo/scrollBy/open/close/focus/blur/postMessage:
        // no-ops here (the desktop slice owns scrolling); open
        // returns null like a blocked popup.
        26 | 28 => Ok(Value::Undefined),
        29 => {
            // postMessage(data, targetOrigin): deliver a message
            // event to this window's listeners asynchronously.
            let data = args.first().cloned().unwrap_or(Value::Undefined);
            let target = ctx.window_obj.clone().map(Value::Object)
                .unwrap_or(Value::Undefined);
            let event = ctx.make_event("message", target.clone());
            if let Value::Object(o) = &event {
                o.lock().ctor = Some(String::from("MessageEvent"));
                o.lock().set("data", data);
                o.lock().set("origin", Value::String(
                    parse_url_parts(&ctx.base_url)
                        .map(|p| alloc::format!("{}://{}", p.scheme, p.host))
                        .unwrap_or_default()));
                o.lock().set("source", target.clone());
                o.lock().set("ports", make_array(vec![]));
            }
            if let Value::Object(w) = &target {
                let listeners = w.lock().get("__listeners_message");
                if let Value::Array(arr) = listeners {
                    for f in arr.lock().clone() {
                        ctx.microtasks.push_back(Microtask::Call {
                            func: f, args: vec![event.clone()],
                        });
                    }
                }
                let on = w.lock().get("onmessage");
                if matches!(on, Value::Function(_)) {
                    ctx.microtasks.push_back(Microtask::Call {
                        func: on, args: vec![event],
                    });
                }
            }
            Ok(Value::Undefined)
        }
        27 => Ok(Value::Null),
        _ => Ok(Value::Undefined),
    }
}

/// Stage 61 — Promise instance methods: 0 then, 1 catch, 2 finally.
fn native_promise_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let Some(inner) = ctx.promise_of(&this) else {
        return Err(ctx.throw_error("TypeError", String::from("Promise method called on a non-promise")));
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
            _ => return Err(self.throw_error("TypeError", String::from("Promise.all argument must be an array"))),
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
            _ => return Err(self.throw_error("TypeError", String::from("Promise.race argument must be an array"))),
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
            _ => return Err(self.throw_error("TypeError", String::from("Promise.any argument must be an array"))),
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
            Err(()) => Err(self.throw_error("SyntaxError", String::from("Invalid regular expression"))),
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
        o.lock().set("arrayBuffer", native_fn("arrayBuffer", 2, native_response_method));
        o.lock().set("blob", native_fn("blob", 3, native_response_method));
        o.lock().set("clone", native_fn("clone", 4, native_response_method));
        o.lock().set("body", make_stream(body.clone()));
        o.lock().bytes = Some(Arc::new(Mutex::new(body.clone())));
        o.lock().ctor = Some(String::from("Response"));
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
    o.lock().iter = Some(Arc::new(Mutex::new(IteratorData {
        items, pos: 0, live: None, live_class_list: None })));
    Value::Object(o)
}

fn make_live_iterator(spec: CollectionSpec, kind: u8) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    o.lock().iter = Some(Arc::new(Mutex::new(IteratorData {
        items: Vec::new(), pos: 0,
        live: Some((spec, kind)), live_class_list: None })));
    Value::Object(o)
}

fn make_live_class_list_iterator(path: String, kind: u8) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    o.lock().iter = Some(Arc::new(Mutex::new(IteratorData {
        items: Vec::new(), pos: 0,
        live: None, live_class_list: Some((path, kind)) })));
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
                return Err(ctx.throw_error("TypeError", String::from("Generator method called on a non-generator")))
            }
        },
        _ => {
            return Err(ctx.throw_error("TypeError", String::from("Generator method called on a non-generator")))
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
    // Body bytes: fetch responses keep resp_body (text); the
    // Response constructor and stream bodies keep bytes.
    let bytes = match &this {
        Value::Object(o) => {
            let borrowed = o.lock();
            if let Some(b) = &borrowed.bytes {
                b.lock().clone()
            } else if let Some(body) = &borrowed.resp_body {
                body.clone().into_bytes()
            } else if let Value::Object(stream) = borrowed.get("body") {
                match &stream.lock().bytes {
                    Some(b) => b.lock().clone(),
                    None => Vec::new(),
                }
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    };
    // A stream error (failed inflate) rejects.
    let stream_error = match &this {
        Value::Object(o) => {
            let borrowed = o.lock();
            match borrowed.get("body") {
                Value::Object(stream) => match stream.lock().get("__error") {
                    Value::String(e) => Some(e),
                    _ => None,
                },
                _ => None,
            }
        }
        _ => None,
    };
    let (promise_val, inner) = ctx.new_promise();
    if let Some(e) = stream_error {
        ctx.settle_promise(&inner, PromiseState::Rejected, Value::String(e));
        return Ok(promise_val);
    }
    match kind {
        0 => {
            let body = String::from_utf8_lossy(&bytes).into_owned();
            ctx.settle_promise(&inner, PromiseState::Fulfilled, Value::String(body));
        }
        1 => {
            let body = String::from_utf8_lossy(&bytes).into_owned();
            let mut parser = JsonParser { bytes: body.as_bytes(), pos: 0 };
            match parser.parse_value() {
                Ok(v) => ctx.settle_promise(&inner, PromiseState::Fulfilled, v),
                Err(_) => ctx.settle_promise(
                    &inner,
                    PromiseState::Rejected,
                    Value::String(String::from("SyntaxError: Unexpected token in JSON")),
                ),
            }
        }
        2 => {
            ctx.settle_promise(&inner, PromiseState::Fulfilled, make_array_buffer(bytes));
        }
        3 => {
            let blob = make_blob(ctx, bytes, "");
            ctx.settle_promise(&inner, PromiseState::Fulfilled, blob);
        }
        _ => {
            // clone(): a fresh Response over the same bytes.
            let status = ctx.get_member(&this, "status")
                .map(|v| v.to_number()).unwrap_or(200.0);
            let cloned = native_ctor(ctx, 62, Value::Undefined, vec![
                make_typed(1, Arc::new(Mutex::new(bytes.clone())), 0, bytes.len()),
                make_object(vec![(String::from("status"), Value::Number(status))]),
            ])?;
            return Ok(cloned);
        }
    }
    Ok(promise_val)
}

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
        return Err(ctx.throw_error("TypeError", String::from("Map method called on a non-Map")));
    };
    let Some(map) = o.lock().map.clone() else {
        return Err(ctx.throw_error("TypeError", String::from("Map method called on a non-Map")));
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
        return Err(ctx.throw_error("TypeError", String::from("Set method called on a non-Set")));
    };
    let Some(set) = o.lock().set.clone() else {
        return Err(ctx.throw_error("TypeError", String::from("Set method called on a non-Set")));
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
fn native_iterator_method(ctx: &mut JsContext, _kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    let done = |v: Value, d: bool| make_object(vec![
        (String::from("value"), v),
        (String::from("done"), Value::Boolean(d)),
    ]);
    let Value::Object(o) = &this else {
        return Ok(done(Value::Undefined, true));
    };
    let Some(it) = o.lock().iter.clone() else {
        return Ok(done(Value::Undefined, true));
    };
    let (live, live_cl, pos) = {
        let b = it.lock();
        (b.live.clone(), b.live_class_list.clone(), b.pos)
    };
    if let Some((spec, kind)) = live {
        let entries = ctx.collection_entries(&spec);
        if pos < entries.len() {
            it.lock().pos += 1;
            let v = match kind {
                1 => Value::Number(pos as f64),
                2 => make_array(vec![
                    Value::Number(pos as f64), entries[pos].clone()]),
                _ => entries[pos].clone(),
            };
            return Ok(done(v, false));
        }
        return Ok(done(Value::Undefined, true));
    }
    if let Some((path, kind)) = live_cl {
        let tokens = ctx.class_list(&path);
        if pos < tokens.len() {
            it.lock().pos += 1;
            let v = match kind {
                1 => Value::Number(pos as f64),
                2 => make_array(vec![
                    Value::Number(pos as f64),
                    Value::String(tokens[pos].clone())]),
                _ => Value::String(tokens[pos].clone()),
            };
            return Ok(done(v, false));
        }
        return Ok(done(Value::Undefined, true));
    }
    let mut it = it.lock();
    if it.pos < it.items.len() {
        let v = it.items[it.pos].clone();
        it.pos += 1;
        Ok(done(v, false))
    } else {
        Ok(done(Value::Undefined, true))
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
    t[..i].parse::<f64>().unwrap_or(f64::NAN)
}

/// Object.prototype: toString (0), valueOf (1), hasOwnProperty (2),
/// isPrototypeOf (3), propertyIsEnumerable (4).
fn native_object_proto(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => Ok(Value::String(this.to_string())),
        1 => Ok(this),
        2 | 4 => {
            let key = arg_str(&args, 0);
            // Synthesized DOM views (collections etc.).
            if let Value::Object(o) = &this {
                if o.lock().dom.is_some() {
                    let d = ctx.describe_own_ctx(&this, &key);
                    if matches!(d, Value::Undefined) {
                        return Ok(Value::Boolean(false));
                    }
                    if kind == 2 {
                        return Ok(Value::Boolean(true));
                    }
                    let e = ctx.get_member(&d, "enumerable")?;
                    return Ok(Value::Boolean(e.is_truthy()));
                }
            }
            let own = match &this {
                Value::Object(o) => { let o=o.lock(); o.properties.contains_key(&key)||o.getters.contains_key(&key)||o.setters.contains_key(&key) }
                Value::Array(a) => key == "length"
                    || key.parse::<usize>().map(|i| i < a.lock().len()).unwrap_or(false),
                Value::String(s) => key == "length"
                    || key.parse::<usize>()
                        .map(|i| i < s.chars().count()).unwrap_or(false),
                Value::Function(f) => f.props.lock().contains_key(&key)
                    || matches!(key.as_str(), "name" | "length" | "prototype"),
                _ => false,
            };
            Ok(Value::Boolean(own && (kind == 2 || match &this {
                Value::Object(o) => o.lock().is_enumerable(&key),
                _ => !matches!(key.as_str(), "length" | "name" | "prototype"),
            })))
        }
        3 => {
            // isPrototypeOf: walk the argument's prototype chain.
            let mut cur = match args.first() {
                Some(Value::Object(o)) => o.lock().proto.clone(),
                _ => None,
            };
            let mut found = false;
            while let Some(p) = cur {
                if let Value::Object(this_o) = &this {
                    if Arc::ptr_eq(&p, this_o) { found = true; break; }
                }
                cur = p.lock().proto.clone();
            }
            Ok(Value::Boolean(found))
        }
        _ => Ok(Value::Undefined),
    }
}

/// Function.prototype.call (0) / apply (1) / bind (2).
fn native_function_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    if kind == 2 {
        // bind(thisArg, ...boundArgs): a copy of the function
        // carrying the bound this/args in its props; call_function
        // honours them. (Native functions bind the same way.)
        if let Value::Function(f) = &this {
            let mut bound = Function {
                name: alloc::format!("bound {}", f.name),
                params: f.params.clone(),
                body: f.body.clone(),
                captured: f.captured.clone(),
                native: f.native,
                kind: f.kind,
                is_async: f.is_async,
                prototype: f.prototype.clone(),
                props: Mutex::new(f.props.lock().clone()),
                parent_ctor: f.parent_ctor.clone(),
                is_generator: f.is_generator,
                proxy: f.proxy.clone(),
                private_fields: f.private_fields.clone(),
                is_arrow: f.is_arrow,
                is_strict: f.is_strict,
            };
            let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
            let bound_args: Vec<Value> = args.get(1..).unwrap_or(&[]).to_vec();
            bound.props.lock().insert(String::from("__bound_this"), this_arg);
            bound.props.lock().insert(String::from("__bound_args"), make_array(bound_args));
            let _ = &mut bound;
            return Ok(Value::Function(Arc::new(bound)));
        }
        return Err(ctx.throw_error("TypeError", String::from("bind called on a non-function")));
    }
    let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
    let call_args: Vec<Value> = if kind == 0 {
        match args.get(1) {
            Some(Value::Array(a)) if false => a.lock().clone(),
            _ => args.get(1..).unwrap_or(&[]).to_vec(),
        }
    } else {
        match args.get(1) {
            Some(Value::Array(a)) => a.lock().clone(),
            Some(other) => ctx.iterable_values(other),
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
        3 => {
            // toPrecision(p): significant digits, simplified.
            let p = arg_num(&args, 0, 0.0);
            if p.is_nan() || p < 1.0 || p > 100.0 {
                return Ok(Value::String(fmt_number(n)));
            }
            if n == 0.0 {
                let mut out = String::from("0");
                if p > 1.0 {
                    out.push('.');
                    for _ in 1..p as usize {
                        out.push('0');
                    }
                }
                return Ok(Value::String(out));
            }
            let digits_before = {
                let mut v = n.abs();
                let mut d = 1i32;
                while v >= 10.0 {
                    v /= 10.0;
                    d += 1;
                }
                while v < 1.0 {
                    v *= 10.0;
                    d -= 1;
                }
                d
            };
            let frac = (p as i32 - digits_before).max(0) as usize;
            Ok(Value::String(alloc::format!("{:.prec$}", n, prec = frac)))
        }
        4 => {
            // toExponential(fracDigits?)
            if n == 0.0 || n.is_nan() || n.is_infinite() {
                return Ok(Value::String(fmt_number(n)));
            }
            let frac = args.first().map(|v| v.to_number()).unwrap_or(6.0);
            let frac = if frac.is_nan() { 6 } else { (frac as i32).clamp(0, 20) as usize };
            let mut exp = 0i32;
            let mut v = n;
            while v.abs() >= 10.0 {
                v /= 10.0;
                exp += 1;
            }
            while v.abs() < 1.0 {
                v *= 10.0;
                exp -= 1;
            }
            Ok(Value::String(alloc::format!("{:.prec$}e{}{}",
                v, if exp < 0 { "-" } else { "+" }, exp.abs(), prec = frac)))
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
        "padStart" => Some(19),
        "padEnd" => Some(20),
        "replaceAll" => Some(21),
        "trimStart" => Some(22),
        "trimEnd" => Some(23),
        "localeCompare" => Some(24),
        "codePointAt" => Some(25),
        "normalize" => Some(26),
        "substr" => Some(27),
        "lastIndexOf" => Some(28),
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
                        return Err(ctx.throw_error("TypeError", String::from("String.prototype.matchAll requires a global regular expression")));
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
        19 | 20 => {
            // padStart/padEnd(targetLength, padString?)
            let target = arg_num(&args, 0, 0.0);
            if target.is_nan() || target <= len as f64 {
                Value::String(s.clone())
            } else {
                let pad = args.get(1).map(|v| v.to_string()).unwrap_or_else(|| String::from(" "));
                if pad.is_empty() {
                    Value::String(s.clone())
                } else {
                    let need = (target as usize).min(1_000_000) - chars.len();
                    let pad_chars: Vec<char> = pad.chars().collect();
                    let filler: String = (0..need).map(|i| pad_chars[i % pad_chars.len()]).collect();
                    if kind == 19 {
                        Value::String(alloc::format!("{}{}", filler, s))
                    } else {
                        Value::String(alloc::format!("{}{}", s, filler))
                    }
                }
            }
        }
        21 => {
            // replaceAll(search, replacement): string search
            // replaces every occurrence; a global regex reuses
            // the replace arm (kind 12 already replaces all for
            // global regexes).
            let search = args.first().cloned().unwrap_or(Value::Undefined);
            let is_regex = matches!(&search, Value::Object(o) if o.lock().regex.is_some());
            if is_regex {
                return native_string_method(ctx, 12, this, args);
            }
            let needle = search.to_string();
            let replacement = arg_str(&args, 1);
            if needle.is_empty() {
                let mut out = String::new();
                for c in &chars {
                    out.push_str(&replacement);
                    out.push(*c);
                }
                out.push_str(&replacement);
                Value::String(out)
            } else {
                // $-expansion is not applied to replaceAll string
                // replacements here (rare in the apps).
                Value::String(s.replace(needle.as_str(), replacement.as_str()))
            }
        }
        22 => Value::String(String::from(s.trim_start())),
        23 => Value::String(String::from(s.trim_end())),
        24 => {
            let other = arg_str(&args, 0);
            Value::Number(match s.cmp(&other) {
                core::cmp::Ordering::Less => -1.0,
                core::cmp::Ordering::Greater => 1.0,
                core::cmp::Ordering::Equal => 0.0,
            })
        }
        25 => {
            let i = arg_num(&args, 0, 0.0);
            if i >= 0.0 && (i as usize) < chars.len() {
                Value::Number(chars[i as usize] as u32 as f64)
            } else {
                Value::Undefined
            }
        }
        26 => Value::String(s.clone()), // normalize: identity (already NFC-ish)
        27 => {
            // substr(start, length)
            let start_i = arg_num(&args, 0, 0.0);
            let start_i = if start_i < 0.0 {
                (len as f64 + start_i).max(0.0) as usize
            } else {
                (start_i as usize).min(chars.len())
            };
            let count = args.get(1).map(|v| v.to_number()).unwrap_or(len as f64);
            let count = if count.is_nan() || count < 0.0 { 0 } else { count as usize };
            let end_i = (start_i + count).min(chars.len());
            Value::String(chars[start_i..end_i].iter().collect())
        }
        28 => {
            let pat = arg_str(&args, 0);
            let from = args.get(1).map(|v| v.to_number()).unwrap_or(len as f64);
            let from = if from.is_nan() { len as usize } else { (from as usize).min(chars.len()) };
            let mut found = -1i64;
            let mut i = 0usize;
            loop {
                let r = str_index_of(&s, &pat, i);
                if r < 0 || r as usize > from {
                    break;
                }
                found = r;
                i = r as usize + 1;
                if pat.is_empty() {
                    break;
                }
            }
            Value::Number(found as f64)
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
        "splice" => Some(22),
        "flat" => Some(23),
        "flatMap" => Some(24),
        "at" => Some(25),
        "fill" => Some(26),
        "copyWithin" => Some(27),
        "reduceRight" => Some(28),
        "findLast" => Some(29),
        "findLastIndex" => Some(30),
        "entries" => Some(31),
        "keys" => Some(32),
        "values" => Some(33),
        "toReversed" => Some(34),
        "toSorted" => Some(35),
        "with" => Some(36),
        _ => None,
    }
}

/// Array.prototype methods (kind per `array_method_kind`).
/// `this` must be an Array; anything else is a no-op returning
/// Undefined (except toString, kind 21).
fn native_array_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let arr = match &this {
        Value::Array(a) => a.clone(),
        _ => {
            // Generic over array-likes (NodeList, arguments,
            // {length: n}): materialize, run, write back for
            // mutating methods.
            if matches!(this, Value::Null | Value::Undefined) {
                return Err(ctx.throw_error("TypeError",
                    String::from("Array method called on null or undefined")));
            }
            let len = ctx.get_member(&this, "length")?
                .to_number();
            let len = if len.is_nan() || len < 0.0 {
                0
            } else {
                (len as usize).min(1_000_000)
            };
            let mut items = Vec::new();
            for i in 0..len {
                items.push(ctx.get_member(&this,
                    &alloc::format!("{}", i))?);
            }
            // Callback methods: the callback's third argument
            // is the original array-like, not the materialized
            // copy (NodeList.forEach identity).
            if matches!(kind, 8 | 9 | 10 | 15 | 16 | 17 | 18 | 24) {
                let f = args.first().cloned().unwrap_or(Value::Undefined);
                if !matches!(f, Value::Function(_)) {
                    return Err(ctx.throw_error("TypeError",
                        String::from("callback is not a function")));
                }
                let this_arg = args.get(1).cloned()
                    .unwrap_or(Value::Undefined);
                let mut mapped = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    // Holes read as undefined here; presence
                    // check for sparse array-likes.
                    let r = ctx.call_value(&f, this_arg.clone(), vec![
                        item.clone(), Value::Number(i as f64),
                        this.clone()])?;
                    match kind {
                        8 => mapped.push(r),
                        9 => {
                            if r.is_truthy() {
                                mapped.push(item.clone());
                            }
                        }
                        24 => {
                            mapped.extend(ctx.iterable_values(&r));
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
                return Ok(match kind {
                    8 | 9 | 24 => make_array(mapped),
                    15 => Value::Undefined,
                    16 => Value::Number(-1.0),
                    17 => Value::Boolean(false),
                    18 => Value::Boolean(true),
                    _ => Value::Undefined,
                });
            }
            // entries/keys/values over a live DOM collection
            // stay live.
            if matches!(kind, 31 | 32 | 33) {
                let ikind = match kind { 31 => 2, 32 => 1, _ => 0 };
                if let Value::Object(o) = &this {
                    match &o.lock().dom {
                        Some(DomRef::Collection(spec)) => {
                            return Ok(make_live_iterator(
                                spec.clone(), ikind));
                        }
                        Some(DomRef::ClassList(path)) => {
                            return Ok(make_live_class_list_iterator(
                                path.clone(), ikind));
                        }
                        _ => {}
                    }
                }
            }
            let tmp = make_array(items);
            let result = native_array_method(ctx, kind, tmp.clone(), args)?;
            if matches!(kind, 0 | 1 | 2 | 3 | 12 | 14 | 22 | 26 | 27) {
                if let Value::Array(a) = &tmp {
                    let items = a.lock().clone();
                    for (i, v) in items.iter().enumerate() {
                        let _ = ctx.set_member(&this,
                            &alloc::format!("{}", i), v.clone());
                    }
                    let _ = ctx.set_member(&this, "length",
                        Value::Number(items.len() as f64));
                }
            }
            return Ok(result);
        }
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
        22 => {
            // splice(start, deleteCount?, ...items) -> removed
            let items_len = arr.lock().len() as i64;
            let start_raw = arg_num(&args, 0, 0.0);
            let start_i = if start_raw.is_nan() {
                0
            } else if start_raw < 0.0 {
                (items_len + start_raw as i64).max(0) as usize
            } else {
                (start_raw as usize).min(items_len as usize)
            };
            let delete_count = if args.len() < 2 {
                items_len as usize - start_i
            } else {
                let d = arg_num(&args, 1, 0.0);
                if d.is_nan() || d < 0.0 {
                    0
                } else {
                    (d as usize).min(items_len as usize - start_i)
                }
            };
            let inserts: Vec<Value> = args.get(2..).map(|a| a.to_vec()).unwrap_or_default();
            let mut borrowed = arr.lock();
            let removed: Vec<Value> = borrowed.splice(start_i..start_i + delete_count, inserts).collect();
            make_array(removed)
        }
        23 => {
            // flat(depth?)
            fn flatten(items: &[Value], depth: i64, out: &mut Vec<Value>) {
                for item in items {
                    match item {
                        Value::Array(a) if depth > 0 => {
                            let inner = a.lock().clone();
                            flatten(&inner, depth - 1, out);
                        }
                        other => out.push(other.clone()),
                    }
                }
            }
            let depth = args.first().map(|v| v.to_number()).unwrap_or(1.0);
            let depth = if depth.is_infinite() { 64 } else if depth.is_nan() || depth < 0.0 { 0 } else { depth as i64 };
            let items = arr.lock().clone();
            let mut out = Vec::new();
            flatten(&items, depth, &mut out);
            make_array(out)
        }
        24 => {
            // flatMap(fn)
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let items = arr.lock().clone();
            let mut out = Vec::new();
            for (i, item) in items.iter().enumerate() {
                let r = ctx.call_value(&f, Value::Undefined, vec![
                    item.clone(), Value::Number(i as f64), this.clone()])?;
                match r {
                    Value::Array(a) => out.extend(a.lock().iter().cloned()),
                    other => out.push(other),
                }
            }
            make_array(out)
        }
        25 => {
            let borrowed = arr.lock();
            let len = borrowed.len() as i64;
            let i = arg_num(&args, 0, 0.0);
            if i.is_nan() {
                Value::Undefined
            } else {
                let idx = if i < 0.0 { len + i as i64 } else { i as i64 };
                if idx >= 0 && (idx as usize) < borrowed.len() {
                    borrowed[idx as usize].clone()
                } else {
                    Value::Undefined
                }
            }
        }
        26 => {
            // fill(value, start?, end?)
            let value = args.first().cloned().unwrap_or(Value::Undefined);
            let len = arr.lock().len() as i64;
            let (a, b) = js_slice_range(len, arg_num(&args, 1, 0.0),
                args.get(2).map(|v| v.to_number()), false);
            let mut borrowed = arr.lock();
            for i in a..b {
                borrowed[i] = value.clone();
            }
            this.clone()
        }
        27 => {
            // copyWithin(target, start?, end?)
            let len = arr.lock().len() as i64;
            let (t, _) = js_slice_range(len, arg_num(&args, 0, 0.0), None, false);
            let (a, b) = js_slice_range(len, arg_num(&args, 1, 0.0),
                args.get(2).map(|v| v.to_number()), false);
            let count = (b - a).min(len as usize - t);
            let items = arr.lock().clone();
            let mut borrowed = arr.lock();
            for i in 0..count {
                borrowed[t + i] = items[a + i].clone();
            }
            this.clone()
        }
        28 => {
            // reduceRight(fn, init?)
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let items = arr.lock().clone();
            let mut idx = items.len() as i64 - 1;
            let mut acc = if args.len() >= 2 {
                args[1].clone()
            } else {
                if items.is_empty() {
                    return Err(ctx.throw_error("TypeError", String::from("Reduce of empty array with no initial value")));
                }
                idx -= 1;
                items[items.len() - 1].clone()
            };
            while idx >= 0 {
                acc = ctx.call_value(&f, Value::Undefined, vec![
                    acc, items[idx as usize].clone(),
                    Value::Number(idx as f64), this.clone()])?;
                idx -= 1;
            }
            acc
        }
        29 | 30 => {
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let items = arr.lock().clone();
            let mut result = if kind == 29 { Value::Undefined } else { Value::Number(-1.0) };
            for (i, item) in items.iter().enumerate().rev() {
                let r = ctx.call_value(&f, Value::Undefined, vec![
                    item.clone(), Value::Number(i as f64), this.clone()])?;
                if r.is_truthy() {
                    result = if kind == 29 { item.clone() } else { Value::Number(i as f64) };
                    break;
                }
            }
            result
        }
        31 => {
            let items = arr.lock().clone();
            make_iterator(items.into_iter().enumerate()
                .map(|(i, v)| make_array(vec![Value::Number(i as f64), v])).collect())
        }
        32 => {
            let len = arr.lock().len();
            make_iterator((0..len).map(|i| Value::Number(i as f64)).collect())
        }
        33 => make_iterator(arr.lock().clone()),
        34 => {
            let mut items = arr.lock().clone();
            items.reverse();
            make_array(items)
        }
        35 => {
            let copy = make_array(arr.lock().clone());
            native_array_method(ctx, 14, copy.clone(), args)?;
            copy
        }
        36 => {
            let mut items = arr.lock().clone();
            let len = items.len() as i64;
            let i = arg_num(&args, 0, 0.0) as i64;
            let idx = if i < 0 { len + i } else { i };
            if idx >= 0 && (idx as usize) < items.len() {
                items[idx as usize] = args.get(1).cloned().unwrap_or(Value::Undefined);
            }
            make_array(items)
        }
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
    if !ctx.mutation_observers.is_empty() {
        let removed = ctx.element_wrapper(path);
        let prev = if idx > 0 { ctx.child_wrapper_at(&pp, idx - 1) } else { None };
        let next = ctx.child_wrapper_at(&pp, idx + 1);
        ctx.queue_child_list_mutation(&pp, Vec::new(), vec![removed], prev, next);
    }
    let elem = ctx.with_element_mut(&pp, |parent| {
        if idx >= parent.children.len() {
            return None;
        }
        match parent.children.remove(idx) {
            html::Node::Element(e) => Some(e),
            other => {
                parent.children.insert(idx, other);
                None
            }
        }
    })
    .flatten();
    if elem.is_some() {
        shift_sibling_wrappers(ctx, &pp, idx + 1, -1, None);
    }
    elem
}

/// Rekey every cached wrapper in the subtree rooted at `old`
/// after that subtree moved to `new` (appendChild of a detached
/// <tr> into <tbody>, say). Only the moved node's own wrapper
/// used to be updated, so descendant wrappers kept stale paths:
/// sheet.html's `td._displayDiv` pointed at a detached path that
/// no longer existed, `div.parentNode !== td` was always true,
/// and renderCell rebuilt every cell div on every render.
/// Matching keys are contiguous in the BTreeMap (exact, then
/// `#suffix`, then `/descendant`; a sibling like `0/10` sorts
/// after `0/1/...` because '/' < '0'), so this is a range scan
/// over the subtree, not the whole map. Text-node wrappers are
/// keyed `text:<path>` and get the same treatment.
fn rekey_wrappers(ctx: &mut JsContext, old: &str, new: &str) {
    if old == new {
        return;
    }
    for (old_prefix, new_prefix) in
        [(String::from(old), String::from(new)),
         (alloc::format!("text:{}", old), alloc::format!("text:{}", new))]
    {
        let keys: Vec<String> = ctx.wrappers
            .range(old_prefix.clone()..)
            .map(|(k, _)| k.clone())
            .take_while(|k| match k.strip_prefix(&old_prefix) {
                Some(rest) => rest.is_empty() || rest.starts_with('/') || rest.starts_with('#'),
                None => false,
            })
            .collect();
        for key in keys {
            if let Some(w) = ctx.wrappers.remove(&key) {
                let new_key = alloc::format!("{}{}", new_prefix, &key[old_prefix.len()..]);
                // The wrapper's own DomRef path moves with it
                // (element/style/classList/dataset/text alike).
                {
                    let mut obj = w.lock();
                    let remap = |path: &str| -> Option<String> {
                        if path == old {
                            Some(String::from(new))
                        } else if let Some(rest) = path.strip_prefix(old) {
                            if rest.starts_with('/') {
                                Some(alloc::format!("{}{}", new, rest))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    let moved = match &obj.dom {
                        Some(DomRef::Element(p)) => remap(p).map(DomRef::Element),
                        Some(DomRef::Style(p)) => remap(p).map(DomRef::Style),
                        Some(DomRef::ClassList(p)) => remap(p).map(DomRef::ClassList),
                        Some(DomRef::Dataset(p)) => remap(p).map(DomRef::Dataset),
                        Some(DomRef::TextNode(p)) => remap(p).map(DomRef::TextNode),
                        Some(DomRef::Collection(spec)) => {
                            spec.remap(old, new).map(DomRef::Collection)
                        }
                        _ => None,
                    };
                    if moved.is_some() {
                        obj.dom = moved;
                    }
                }
                ctx.wrappers.insert(new_key, w);
            }
        }
    }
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
    rekey_wrappers(ctx, &child_p, &new_path);
    ctx.needs_rerender = true;
    Ok(child_val.clone())
}

fn dom_remove_child(ctx: &mut JsContext, parent_this: &Value, child_val: &Value) -> Result<Value, JsErr> {
    if !is_dom_node(child_val) {
        return Err(ctx.throw_error("TypeError",
            String::from("parameter 1 is not of type 'Node'")));
    }
    let parent_p = match dom_scope_of(parent_this) {
        Some(DomScope::Elem(p)) => p,
        Some(DomScope::Doc) => {
            // Only the root element is a child in this model;
            // removing it is not supported.
            return Err(ctx.dom_exception("NotFoundError",
                String::from("The object can not be found here.")));
        }
        _ => {
            return Err(ctx.dom_exception("HierarchyRequestError",
                String::from("The operation would yield an incorrect node tree.")));
        }
    };
    let child_p = dom_node_path(child_val).unwrap_or_default();
    if parent_path(&child_p).as_deref() != Some(parent_p.as_str()) {
        return Err(ctx.dom_exception("NotFoundError",
            String::from("The object can not be found here.")));
    }
    // Text/comment child?
    let is_text = matches!(child_val, Value::Object(o)
        if matches!(o.lock().dom, Some(DomRef::TextNode(_))));
    if is_text {
        if let Some((parent, idx)) = split_parent_index(&child_p) {
            let is_comment = ctx.is_comment_path(&child_p);
            let data = ctx.text_node_text(&child_p);
            let removed = ctx.child_wrapper_at(&parent, idx)
                .map(|w| vec![w]).unwrap_or_default();
            let prev = if idx > 0 {
                ctx.child_wrapper_at(&parent, idx - 1)
            } else { None };
            let next = ctx.child_wrapper_at(&parent, idx + 1);
            ctx.with_element_mut(&parent, |par| {
                if idx < par.children.len() {
                    par.children.remove(idx);
                }
            });
            shift_sibling_wrappers(ctx, &parent, idx + 1, -1, None);
            ctx.queue_child_list_mutation(
                &parent, Vec::new(), removed, prev, next);
            ctx.needs_rerender = true;
            detach_text_wrapper(ctx, child_val, is_comment, data);
        }
        return Ok(child_val.clone());
    }
    let elem = match take_element_out(ctx, &child_p) {
        Some(e) => e,
        None => return Err(ctx.dom_exception("NotFoundError",
            String::from("The object can not be found here."))),
    };
    let id = ctx.next_detached;
    ctx.next_detached += 1;
    ctx.detached.insert(id, elem);
    let new_key = alloc::format!("d{}", id);
    if let Value::Object(o) = child_val {
        o.lock().dom = Some(DomRef::Element(new_key.clone()));
    }
    rekey_wrappers(ctx, &child_p, &new_key);
    ctx.needs_rerender = true;
    Ok(child_val.clone())
}

fn find_attr_ns(ctx: &JsContext, path: &str, ns: Option<&str>,
                local: &str) -> Option<String> {
    ctx.with_element(path, |e| {
        for (qname, _) in &e.attributes {
            let meta = e.attr_namespaces.iter().find(|(q, _, _)| q == qname);
            let (attr_ns, attr_local) = match meta {
                Some((_, m_ns, prefix)) => {
                    let local = match prefix {
                        Some(p) => qname.strip_prefix(p.as_str())
                            .and_then(|r| r.strip_prefix(':'))
                            .unwrap_or(qname),
                        None => qname.as_str(),
                    };
                    (m_ns.as_deref(), local)
                }
                None => (None, qname.as_str()),
            };
            if attr_ns == ns && attr_local == local {
                return Some(qname.clone());
            }
        }
        None
    }).flatten()
}

/// Attr object (nodeType 2) for getAttributeNode/createAttribute.
fn make_attr(name: &str, value: &str) -> Value {
    make_attr_full(name, value, None, None, None, Value::Null)
}

fn make_attr_full(name: &str, value: &str,
                  prefix: Option<String>, local: Option<String>,
                  namespace: Option<String>, owner: Value) -> Value {
    let local_name = local.unwrap_or_else(|| match &prefix {
        Some(p) => name.strip_prefix(p.as_str())
            .and_then(|r| r.strip_prefix(':'))
            .unwrap_or(name)
            .to_string(),
        None => String::from(name),
    });
    let obj = make_object(vec![
        (String::from("name"), Value::String(String::from(name))),
        (String::from("value"), Value::String(String::from(value))),
        (String::from("nodeName"), Value::String(String::from(name))),
        (String::from("nodeValue"), Value::String(String::from(value))),
        (String::from("textContent"), Value::String(String::from(value))),
        (String::from("nodeType"), Value::Number(2.0)),
        (String::from("localName"), Value::String(local_name)),
        (String::from("prefix"), match prefix {
            Some(p) => Value::String(p),
            None => Value::Null,
        }),
        (String::from("namespaceURI"), match namespace {
            Some(n) => Value::String(n),
            None => Value::Null,
        }),
        (String::from("specified"), Value::Boolean(true)),
        (String::from("ownerElement"), owner),
        (String::from("parentNode"), Value::Null),
        (String::from("parentElement"), Value::Null),
        (String::from("firstChild"), Value::Null),
        (String::from("lastChild"), Value::Null),
        (String::from("nextSibling"), Value::Null),
        (String::from("previousSibling"), Value::Null),
        (String::from("childNodes"), make_array(vec![])),
        (String::from("isConnected"), Value::Boolean(false)),
    ]);
    if let Value::Object(o) = &obj {
        o.lock().ctor = Some(String::from("Attr"));
    }
    obj
}

/// Attr for the attribute `name` on the element at `path`,
/// with namespace metadata and ownerElement filled in.
fn attr_for(ctx: &mut JsContext, path: &str, name: &str) -> Option<Value> {
    let (value, meta) = ctx.with_element(path, |e| {
        let v = e.get_attr(name).map(String::from)?;
        let meta = e.attr_namespaces.iter()
            .find(|(q, _, _)| q == name)
            .map(|(_, ns, p)| (ns.clone(), p.clone()));
        Some((v, meta))
    }).flatten()?;
    let (ns, prefix) = meta.unwrap_or((None, None));
    let owner = ctx.element_wrapper(path);
    Some(make_attr_full(name, &value, prefix, None, ns, owner))
}

/// NamedNodeMap snapshot: array-like with item()/getNamedItem().
/// (Live-ness is approximated by re-reading `el.attributes`.)
fn make_named_node_map(ctx: &mut JsContext, path: &str) -> Value {
    let attrs = ctx.with_element(path, |e| e.attributes.clone())
        .unwrap_or_default();
    let mut pairs: Vec<(String, Value)> = Vec::new();
    pairs.push((String::from("length"),
                Value::Number(attrs.len() as f64)));
    for (i, (k, _)) in attrs.iter().enumerate() {
        if let Some(attr) = attr_for(ctx, path, k) {
            pairs.push((alloc::format!("{}", i), attr.clone()));
            pairs.push((k.clone(), attr));
        }
    }
    let obj = make_object(pairs);
    if let Value::Object(o) = &obj {
        o.lock().ctor = Some(String::from("NamedNodeMap"));
        o.lock().set("item", native_fn("item", 0, native_named_node_map));
        o.lock().set("getNamedItem",
                     native_fn("getNamedItem", 1, native_named_node_map));
        o.lock().set("getNamedItemNS",
                     native_fn("getNamedItemNS", 2, native_named_node_map));
        o.lock().set("setNamedItem",
                     native_fn("setNamedItem", 3, native_named_node_map));
        o.lock().set("setNamedItemNS",
                     native_fn("setNamedItemNS", 3, native_named_node_map));
        o.lock().set("removeNamedItem",
                     native_fn("removeNamedItem", 4, native_named_node_map));
        o.lock().set("removeNamedItemNS",
                     native_fn("removeNamedItemNS", 5, native_named_node_map));
    }
    obj
}

fn native_named_node_map(ctx: &mut JsContext, kind: u32, this: Value,
                         args: Vec<Value>) -> Result<Value, JsErr> {
    let key = if kind == 0 {
        alloc::format!("{}", arg_num(&args, 0, -1.0) as i64)
    } else {
        // getNamedItem(name) / getNamedItemNS(ns, name)
        let idx = if args.len() > 1 { 1 } else { 0 };
        arg_str(&args, idx).to_ascii_lowercase()
    };
    match ctx.get_member(&this, &key) {
        Ok(v) if !matches!(v, Value::Undefined) => Ok(v),
        _ => Ok(Value::Null),
    }
}

/// Path key for compare/equality: document is "", elements and
/// text nodes use their DOM path.
fn dom_node_path(value: &Value) -> Option<String> {
    match value {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::Document) => Some(String::new()),
            Some(DomRef::Element(p)) => Some(p.clone()),
            Some(DomRef::TextNode(p)) => Some(p.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn compare_doc_position(ctx: &mut JsContext, a: &Value, b: &Value) -> u32 {
    // Returns position of b relative to a (DOM spec bitmask).
    if values_same_object(a, b) {
        return 0;
    }
    let (Some(pa), Some(pb)) = (dom_node_path(a), dom_node_path(b)) else {
        return 1 | 32; // disconnected + implementation-specific
    };
    let _ = ctx;
    let a_detached = pa.starts_with('d');
    let b_detached = pb.starts_with('d');
    if a_detached != b_detached {
        return 1 | 32;
    }
    if a_detached {
        // Different detached trees are disconnected; same tree
        // compares by path like the document tree.
        let ra = pa.split('/').next().unwrap_or("");
        let rb = pb.split('/').next().unwrap_or("");
        if ra != rb {
            return 1 | 32;
        }
    }
    if pa == pb {
        return 0;
    }
    let seg = |p: &str| -> Vec<String> {
        if p.is_empty() { Vec::new() }
        else { p.split('/').map(String::from).collect() }
    };
    let (sa, sb) = (seg(&pa), seg(&pb));
    // a contains b?
    if sb.len() > sa.len() && sb[..sa.len()] == sa[..] {
        return 16 | 4; // contained-by + following
    }
    if sa.len() > sb.len() && sa[..sb.len()] == sb[..] {
        return 8 | 2; // contains + preceding
    }
    // Compare at first differing segment numerically.
    for (x, y) in sa.iter().zip(sb.iter()) {
        if x != y {
            let (nx, ny) = (x.parse::<usize>().unwrap_or(0),
                            y.parse::<usize>().unwrap_or(0));
            return if ny > nx { 4 } else { 2 };
        }
    }
    1 | 32
}

fn normalize_element(e: &mut html::Element) {
    let mut out: Vec<html::Node> = Vec::new();
    for child in e.children.drain(..) {
        match child {
            html::Node::Text(t) => {
                if t.is_empty() {
                    continue;
                }
                match out.last_mut() {
                    Some(html::Node::Text(prev)) => prev.push_str(&t),
                    _ => out.push(html::Node::Text(t)),
                }
            }
            html::Node::Element(mut c) => {
                normalize_element(&mut c);
                out.push(html::Node::Element(c));
            }
            other => out.push(other),
        }
    }
    e.children = out;
}

fn elements_equal(a: &html::Element, b: &html::Element) -> bool {
    if a.tag != b.tag || a.attributes.len() != b.attributes.len()
        || a.children.len() != b.children.len() {
        return false;
    }
    // Attribute order does not matter for isEqualNode.
    for (k, v) in &a.attributes {
        if b.get_attr(k) != Some(v.as_str()) {
            return false;
        }
    }
    for (ca, cb) in a.children.iter().zip(b.children.iter()) {
        let eq = match (ca, cb) {
            (html::Node::Text(x), html::Node::Text(y)) => x == y,
            (html::Node::Comment(x), html::Node::Comment(y)) => x == y,
            (html::Node::Element(x), html::Node::Element(y)) =>
                elements_equal(x, y),
            _ => false,
        };
        if !eq {
            return false;
        }
    }
    true
}

fn nodes_equal(ctx: &mut JsContext, a: &Value, b: &Value) -> bool {
    if values_same_object(a, b) {
        return true;
    }
    let (Some(pa), Some(pb)) = (dom_node_path(a), dom_node_path(b)) else {
        return false;
    };
    let ea = ctx.with_element(&pa, |e| e.clone());
    let eb = ctx.with_element(&pb, |e| e.clone());
    match (ea, eb) {
        (Some(x), Some(y)) => elements_equal(&x, &y),
        _ => false,
    }
}

/// Collection scope for a getElementsBy* call: None for
/// document, Some(path) for an element.
fn collection_scope(this: &Value) -> Option<String> {
    match dom_scope_of(this) {
        Some(DomScope::Elem(p)) => Some(p),
        _ => None,
    }
}

/// All descendant elements of the scope root (document or
/// element), as (path, tag, prefix, namespace). For document
/// scope the root element itself is included (getElementsBy*
/// on document matches <html>); for element scope it is not.
fn descendant_elements(ctx: &JsContext, this: &Value)
    -> Vec<(String, String, Option<String>, Option<String>)>
{
    let (root, base, include_root) = match dom_scope_of(this) {
        Some(DomScope::Doc) => {
            match &ctx.dom {
                Some(d) => (d.lock().root.clone(), String::new(), true),
                None => return Vec::new(),
            }
        }
        Some(DomScope::Elem(p)) => {
            match ctx.with_element(&p, |e| e.clone()) {
                Some(e) => (e, p, false),
                None => return Vec::new(),
            }
        }
        None => return Vec::new(),
    };
    fn ns_of(e: &html::Element) -> Option<String> {
        if e.namespace_null {
            None
        } else if let Some(ns) = &e.namespace {
            Some(ns.clone())
        } else if e.tag == "svg" {
            Some(String::from("http://www.w3.org/2000/svg"))
        } else if e.tag == "math" {
            Some(String::from("http://www.w3.org/1998/Math/MathML"))
        } else {
            Some(String::from("http://www.w3.org/1999/xhtml"))
        }
    }
    fn walk(e: &html::Element, base: &str, include: bool,
            out: &mut Vec<(String, String, Option<String>, Option<String>)>) {
        if include {
            out.push((String::from(base), e.tag.clone(),
                      e.prefix.clone(), ns_of(e)));
        }
        for (i, child) in e.children.iter().enumerate() {
            if let html::Node::Element(c) = child {
                walk(c, &child_path(base, i), true, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(&root, &base, include_root, &mut out);
    out
}

/// Is `value` a DOM node (element/text/comment/fragment/
/// document/doctype/PI)?
fn is_dom_node(value: &Value) -> bool {
    match value {
        Value::Object(o) => matches!(o.lock().dom,
            Some(DomRef::Element(_)) | Some(DomRef::TextNode(_))
            | Some(DomRef::Document)),
        _ => false,
    }
}

/// Validate inserting `nodes` into parent at `parent_path`
/// (None = the Document). HierarchyRequestError for ancestor
/// insertion, document/doctype into element, text/comment
/// parent; TypeError for non-nodes when `strings_ok` is false.
fn validate_insert(ctx: &mut JsContext, parent_path: Option<&str>,
                   nodes: &[Value], strings_ok: bool) -> Result<(), JsErr> {
    validate_insert_replacing(ctx, parent_path, nodes, strings_ok, false)
}

fn validate_insert_replacing(ctx: &mut JsContext, parent_path: Option<&str>,
                   nodes: &[Value], strings_ok: bool,
                   replacing: bool) -> Result<(), JsErr> {
    let parent_tag = parent_path.map(|p| {
        ctx.with_element(p, |e| e.tag.clone()).unwrap_or_default()
    });
    if let Some(tag) = &parent_tag {
        if tag == "#text" || tag == "#comment" || tag == "#pi" {
            return Err(ctx.dom_exception("HierarchyRequestError",
                String::from("The operation would yield an incorrect node tree.")));
        }
    }
    // Document parent rules: at most one element, at most
    // one doctype (before the element), no text.
    let parent_is_document = parent_path.is_none()
        || parent_tag.as_deref() == Some("#document");
    if parent_is_document {
        // Existing child kinds: main document has the root
        // element; detached document lists its children.
        let mut kinds: Vec<String> = if replacing {
            Vec::new()
        } else {
            match parent_path {
            None => vec![String::from("element")],
            Some(p) => ctx.with_element(p, |e| {
                e.children.iter().map(|c| match c {
                    html::Node::Element(el) => el.tag.clone(),
                    html::Node::Text(_) => String::from("#text"),
                    html::Node::Comment(_) => {
                        String::from("#comment")
                    }
                }).collect::<Vec<_>>()
            }).unwrap_or_default(),
            }
        };
        // Incoming kinds, expanding fragments.
        let mut incoming: Vec<String> = Vec::new();
        for n in nodes {
            if !is_dom_node(n) {
                incoming.push(String::from("#text"));
                continue;
            }
            match n {
                Value::Object(o) => match &o.lock().dom {
                    Some(DomRef::TextNode(p)) => {
                        incoming.push(if ctx.is_comment_path(p) {
                            String::from("#comment")
                        } else {
                            String::from("#text")
                        });
                    }
                    Some(DomRef::Element(p)) => {
                        let tag = ctx.with_element(p, |e| {
                            e.tag.clone()
                        }).unwrap_or_default();
                        if tag == "#document-fragment" {
                            let child_kinds = ctx.with_element(p, |e| {
                                e.children.iter().map(|c| match c {
                                    html::Node::Element(el) => {
                                        el.tag.clone()
                                    }
                                    html::Node::Text(_) => {
                                        String::from("#text")
                                    }
                                    html::Node::Comment(_) => {
                                        String::from("#comment")
                                    }
                                }).collect::<Vec<_>>()
                            }).unwrap_or_default();
                            incoming.extend(child_kinds);
                        } else {
                            incoming.push(tag);
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        kinds.extend(incoming);
        let elements = kinds.iter()
            .filter(|k| !k.starts_with('#')).count();
        let doctypes = kinds.iter()
            .filter(|k| *k == "#doctype").count();
        let texts = kinds.iter()
            .filter(|k| *k == "#text").count();
        let doctype_after_element = {
            let first_el = kinds.iter()
                .position(|k| !k.starts_with('#'));
            let last_dt = kinds.iter()
                .rposition(|k| k == "#doctype");
            matches!((first_el, last_dt),
                (Some(e), Some(d)) if d > e)
        };
        if elements > 1 || doctypes > 1 || texts > 0
            || doctype_after_element
        {
            return Err(ctx.dom_exception("HierarchyRequestError",
                String::from("The operation would yield an incorrect node tree.")));
        }
    }
    for node in nodes {
        if !is_dom_node(node) {
            // ParentNode/ChildNode convert non-nodes to strings.
            if strings_ok {
                continue;
            }
            return Err(ctx.throw_error("TypeError",
                String::from("parameter 1 is not of type 'Node'")));
        }
        // Document / doctype insertion.
        let node_tag = match node {
            Value::Object(o) => match &o.lock().dom {
                Some(DomRef::Document) => Some(String::from("#document")),
                Some(DomRef::Element(p)) => {
                    ctx.with_element(p, |e| e.tag.clone())
                }
                _ => None,
            },
            _ => None,
        };
        if node_tag.as_deref() == Some("#document") {
            return Err(ctx.dom_exception("HierarchyRequestError",
                String::from("The operation would yield an incorrect node tree.")));
        }
        if node_tag.as_deref() == Some("#doctype")
            && parent_tag.as_deref() != Some("#document")
            && parent_path.is_some()
        {
            return Err(ctx.dom_exception("HierarchyRequestError",
                String::from("The operation would yield an incorrect node tree.")));
        }
        // Ancestor-or-self insertion (same tree paths).
        if let (Some(parent), Some(node_p)) =
            (parent_path, dom_node_path(node))
        {
            let same_tree = parent.starts_with('d')
                == node_p.starts_with('d')
                && (!parent.starts_with('d')
                    || parent.split('/').next()
                        == node_p.split('/').next());
            if same_tree
                && (parent == node_p
                    || parent.starts_with(&alloc::format!("{}/", node_p))
                    || node_p.is_empty())
            {
                return Err(ctx.dom_exception("HierarchyRequestError",
                    String::from("The operation would yield an incorrect node tree.")));
            }
        }
    }
    Ok(())
}

fn native_dom_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => {
            let id = arg_str(&args, 0);
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                // Scoped search (e.g. a DOMParser document root).
                let self_match = ctx.with_element(&p, |e| {
                    e.get_attr("id") == Some(id.as_str())
                }).unwrap_or(false);
                if self_match {
                    return Ok(ctx.element_wrapper(&p));
                }
                let found = ctx.with_element(&p, |e| {
                    html::find_by_id_from(e, &p, &id)
                }).flatten();
                return Ok(match found {
                    Some(fp) => ctx.element_wrapper(&fp),
                    None => Value::Null,
                });
            }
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
                Ok(ctx.collection_wrapper(CollectionSpec::Snapshot(out)))
            }
        }
        3 => {
            // getElementsByTagName(tag): live HTMLCollection.
            let tag = arg_str(&args, 0);
            Ok(ctx.collection_wrapper(CollectionSpec::TagName(
                collection_scope(&this), tag)))
        }
        96 => {
            // getElementsByTagNameNS(ns, localName)
            let ns = match args.first() {
                Some(Value::Null) | Some(Value::Undefined) | None => None,
                Some(other) => {
                    let v = other.to_string();
                    if v.is_empty() { None } else { Some(v) }
                }
            };
            let local = arg_str(&args, 1);
            Ok(ctx.collection_wrapper(CollectionSpec::TagNameNs(
                collection_scope(&this), ns, local)))
        }
        4 => {
            // getElementsByClassName(class)
            let class = arg_str(&args, 0);
            Ok(ctx.collection_wrapper(CollectionSpec::ClassName(
                collection_scope(&this), class)))
        }
        5 => {
            // createElement(tag): Name production, ASCII-lowercased
            // in an HTML document.
            let raw = arg_str(&args, 0);
            if !is_xml_name(&raw) {
                return Err(ctx.dom_exception("InvalidCharacterError",
                    String::from("The string did not match the expected pattern.")));
            }
            let tag = raw.to_ascii_lowercase();
            let elem = html::Element::new(&tag);
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
        6 => {
            let child = args.first().cloned().unwrap_or(Value::Undefined);
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => {
                    validate_insert(ctx, Some(&p),
                        core::slice::from_ref(&child), false)?;
                    dom_insert(ctx, &p, None, &[child.clone()]);
                }
                Some(DomScope::Doc) => {
                    validate_insert(ctx, None,
                        core::slice::from_ref(&child), false)?;
                    // Document already has a root element in
                    // this model; appending another element is
                    // a HierarchyRequestError, comments/PIs are
                    // dropped.
                    let is_element = match &child {
                        Value::Object(o) => match &o.lock().dom {
                            Some(DomRef::Element(p)) => ctx
                                .with_element(p, |e| {
                                    !e.tag.starts_with('#')
                                }).unwrap_or(false),
                            _ => false,
                        },
                        _ => false,
                    };
                    if is_element {
                        return Err(ctx.dom_exception(
                            "HierarchyRequestError",
                            String::from("The operation would yield an incorrect node tree.")));
                    }
                }
                None => {
                    // Text/comment parent.
                    if let Value::Object(o) = &this {
                        if let Some(DomRef::TextNode(p)) = &o.lock().dom {
                            let p = p.clone();
                            validate_insert(ctx, Some(&p),
                                core::slice::from_ref(&child), false)?;
                        }
                    }
                }
            }
            Ok(child)
        }
        7 => {
            let child = args.first().cloned().unwrap_or(Value::Undefined);
            dom_remove_child(ctx, &this, &child)
        }
        8 => {
            let name = arg_str(&args, 0);
            let value = arg_str(&args, 1);
            if name.is_empty()
                || name.bytes().any(|b| b.is_ascii_whitespace()
                    || matches!(b, b'"' | b'\'' | b'>' | b'/' | b'='))
            {
                return Err(ctx.dom_exception("InvalidCharacterError",
                    String::from("The string did not match the expected pattern.")));
            }
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                let name = ctx.html_attr_name(&p, &name);
                ctx.set_attr_mutating(&p, &name, &value);
            }
            Ok(Value::Undefined)
        }
        9 => {
            let name = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => ctx.html_attr_name(&p, &arg_str(&args, 0)),
                _ => arg_str(&args, 0),
            };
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
                let name = ctx.html_attr_name(&p, &name);
                ctx.remove_attr_mutating(&p, &name);
            }
            Ok(Value::Undefined)
        }
        11 => {
            let name = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => ctx.html_attr_name(&p, &arg_str(&args, 0)),
                _ => arg_str(&args, 0),
            };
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
        30 | 31 | 99 => {
            // append/prepend/replaceChildren(...nodes): strings
            // become text nodes; fragments splice their children.
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => {
                    validate_insert_replacing(ctx, Some(&p), &args,
                        true, kind == 99)?;
                    if kind == 99 {
                        // Remove all children first (one
                        // childList record via textContent path
                        // is approximated by direct removal).
                        let removed = ctx.all_child_wrappers(&p);
                        ctx.with_element_mut(&p, |e| e.children.clear());
                        ctx.needs_rerender = true;
                        if !removed.is_empty() {
                            ctx.queue_child_list_mutation(
                                &p, Vec::new(), removed, None, None);
                        }
                        dom_insert(ctx, &p, None, &args);
                    } else {
                        let index = if kind == 31 { Some(0) } else { None };
                        dom_insert(ctx, &p, index, &args);
                    }
                }
                Some(DomScope::Doc) => {
                    validate_insert(ctx, None, &args, true)?;
                    // Document append/prepend of an element when
                    // a root exists: HierarchyRequestError.
                    for a in &args {
                        let is_element = match a {
                            Value::Object(o) => match &o.lock().dom {
                                Some(DomRef::Element(p)) => ctx
                                    .with_element(p, |e| {
                                        !e.tag.starts_with('#')
                                    }).unwrap_or(false),
                                _ => false,
                            },
                            _ => false,
                        };
                        if is_element || matches!(a, Value::String(_)) {
                            return Err(ctx.dom_exception(
                                "HierarchyRequestError",
                                String::from("The operation would yield an incorrect node tree.")));
                        }
                    }
                }
                None => {}
            }
            Ok(Value::Undefined)
        }
        32 => {
            // remove()
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                if let Some(elem) = take_element_out(ctx, &p) {
                    let id = ctx.next_detached;
                    ctx.next_detached += 1;
                    ctx.detached.insert(id, elem);
                    let new_key = alloc::format!("d{}", id);
                    if let Value::Object(o) = &this {
                        o.lock().dom = Some(DomRef::Element(new_key.clone()));
                    }
                    rekey_wrappers(ctx, &p, &new_key);
                    ctx.needs_rerender = true;
                }
            }
            Ok(Value::Undefined)
        }
        33 => {
            // insertBefore(newNode, refNode)
            let child = args.first().cloned().unwrap_or(Value::Undefined);
            let ref_node = args.get(1).cloned().unwrap_or(Value::Null);
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => {
                    validate_insert(ctx, Some(&p),
                        core::slice::from_ref(&child), false)?;
                    let index = if matches!(ref_node,
                        Value::Null | Value::Undefined)
                    {
                        None
                    } else {
                        // Reference must be a child of parent.
                        let ref_parent = dom_node_path(&ref_node)
                            .and_then(|rp| parent_path(&rp));
                        if ref_parent.as_deref() != Some(p.as_str()) {
                            return Err(ctx.dom_exception("NotFoundError",
                                String::from("The object can not be found here.")));
                        }
                        node_index_of(ctx, &ref_node)
                    };
                    dom_insert(ctx, &p, index, &[child.clone()]);
                }
                Some(DomScope::Doc) => {
                    validate_insert(ctx, None,
                        core::slice::from_ref(&child), false)?;
                }
                None => {
                    if let Value::Object(o) = &this {
                        if let Some(DomRef::TextNode(p)) = &o.lock().dom {
                            let p = p.clone();
                            validate_insert(ctx, Some(&p),
                                core::slice::from_ref(&child), false)?;
                        }
                    }
                }
            }
            Ok(child)
        }
        34 => {
            // replaceChild(newNode, oldNode) -> oldNode
            let child = args.first().cloned().unwrap_or(Value::Undefined);
            let old_node = args.get(1).cloned().unwrap_or(Value::Undefined);
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                validate_insert(ctx, Some(&p),
                    core::slice::from_ref(&child), false)?;
                let old_parent = dom_node_path(&old_node)
                    .and_then(|rp| parent_path(&rp));
                if old_parent.as_deref() != Some(p.as_str()) {
                    return Err(ctx.dom_exception("NotFoundError",
                        String::from("The object can not be found here.")));
                }
                if let Some(idx) = node_index_of(ctx, &old_node) {
                    let inserted = dom_insert(ctx, &p, Some(idx), &[child]);
                    // The old node shifted right by the insert;
                    // remove it properly (mutation record,
                    // detached store, wrapper rekey).
                    let old_path = child_path(&p, idx + inserted);
                    if let Some(elem) = take_element_out(ctx, &old_path) {
                        let id = ctx.next_detached;
                        ctx.next_detached += 1;
                        ctx.detached.insert(id, elem);
                        let new_key = alloc::format!("d{}", id);
                        if let Value::Object(o) = &old_node {
                            o.lock().dom = Some(DomRef::Element(new_key.clone()));
                        }
                        rekey_wrappers(ctx, &old_path, &new_key);
                    }
                    ctx.needs_rerender = true;
                }
            }
            Ok(old_node)
        }
        35 | 36 | 37 => {
            // replaceWith(...nodes) / before(...nodes) / after(...nodes)
            let self_path = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => Some(p),
                _ => match &this {
                    Value::Object(o) => match &o.lock().dom {
                        Some(DomRef::TextNode(p)) => Some(p.clone()),
                        _ => None,
                    },
                    _ => None,
                },
            };
            if let Some(p) = self_path {
                if let Some((parent, _)) = split_parent_index(&p) {
                    // Validate against the parent (ancestor
                    // insertion etc.), excluding self for
                    // replaceWith.
                    let check: Vec<Value> = args.iter()
                        .filter(|a| !values_same_object(a, &this))
                        .cloned().collect();
                    validate_insert(ctx, Some(&parent), &check, true)?;
                }
                if let Some((parent, idx)) = split_parent_index(&p) {
                    let insert_at = if kind == 37 { idx + 1 } else { idx };
                    let inserted = dom_insert(ctx, &parent, Some(insert_at), &args);
                    if kind == 35 {
                        // Remove self, now shifted by inserted count.
                        let self_path = child_path(&parent, idx + inserted);
                        let self_is_text = ctx.with_element(&parent, |par| {
                            matches!(par.children.get(idx + inserted),
                                Some(html::Node::Text(_))
                                | Some(html::Node::Comment(_)))
                        }).unwrap_or(false);
                        if self_is_text {
                            let at = idx + inserted;
                            let self_p = child_path(&parent, at);
                            let is_comment = ctx.is_comment_path(&self_p);
                            let data = ctx.text_node_text(&self_p);
                            ctx.with_element_mut(&parent, |par| {
                                if at < par.children.len() {
                                    par.children.remove(at);
                                }
                            });
                            shift_sibling_wrappers(
                                ctx, &parent, at + 1, -1, None);
                            detach_text_wrapper(
                                ctx, &this, is_comment, data);
                            ctx.needs_rerender = true;
                        } else if let Some(elem) = take_element_out(ctx, &self_path) {
                            let id = ctx.next_detached;
                            ctx.next_detached += 1;
                            ctx.detached.insert(id, elem);
                            let new_key = alloc::format!("d{}", id);
                            if let Value::Object(o) = &this {
                                o.lock().dom = Some(DomRef::Element(new_key.clone()));
                            }
                            rekey_wrappers(ctx, &self_path, &new_key);
                        }
                        ctx.needs_rerender = true;
                    }
                }
            }
            Ok(Value::Undefined)
        }
        38 | 49 => {
            // insertAdjacentHTML(position, html) /
            // insertAdjacentText(position, text)
            let position = arg_str(&args, 0).to_ascii_lowercase();
            let text = arg_str(&args, 1);
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                let nodes = if kind == 38 {
                    html::parse_fragment(&text)
                } else {
                    vec![html::Node::Text(text)]
                };
                insert_adjacent(ctx, &p, &position, nodes);
            }
            Ok(Value::Undefined)
        }
        39 => {
            // insertAdjacentElement(position, element)
            let position = arg_str(&args, 0).to_ascii_lowercase();
            let child = args.get(1).cloned().unwrap_or(Value::Undefined);
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                if let Some((nodes, _)) = take_node(ctx, &child) {
                    insert_adjacent(ctx, &p, &position, nodes);
                    return Ok(child);
                }
            }
            Ok(Value::Null)
        }
        40 => {
            // getBoundingClientRect()
            let (x, y, w, h) = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => ctx.element_rect(&p),
                _ => (0.0, 0.0, 0.0, 0.0),
            };
            Ok(make_object(vec![
                (String::from("x"), Value::Number(x)),
                (String::from("y"), Value::Number(y)),
                (String::from("left"), Value::Number(x)),
                (String::from("top"), Value::Number(y)),
                (String::from("right"), Value::Number(x + w)),
                (String::from("bottom"), Value::Number(y + h)),
                (String::from("width"), Value::Number(w)),
                (String::from("height"), Value::Number(h)),
                (String::from("toJSON"), native_fn("toJSON", 0, native_noop)),
            ]))
        }
        41 => {
            let rect = native_dom_method(ctx, 40, this, args)?;
            Ok(make_array(vec![rect]))
        }
        42 => {
            // scrollIntoView: no scroll offset plumbing into
            // mod yet; mark rerender (mod may read active path).
            ctx.needs_rerender = true;
            Ok(Value::Undefined)
        }
        43 => {
            // focus()
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                ctx.set_focus_path(Some(&p));
            }
            Ok(Value::Undefined)
        }
        44 => {
            // blur()
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                if ctx.active_path.as_deref() == Some(p.as_str()) {
                    ctx.set_focus_path(None);
                }
            }
            Ok(Value::Undefined)
        }
        45 => {
            // click()
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                ctx.dispatch_click(&p);
            }
            Ok(Value::Undefined)
        }
        46 => {
            // select(): focus + select all text.
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                ctx.set_focus_path(Some(&p));
                let len = ctx.with_element(&p, |e| {
                    e.get_attr("value").unwrap_or("").chars().count()
                }).unwrap_or(0);
                if let Value::Object(o) = &this {
                    o.lock().set("__sel_start", Value::Number(0.0));
                    o.lock().set("__sel_end", Value::Number(len as f64));
                }
            }
            Ok(Value::Undefined)
        }
        47 => {
            // setSelectionRange(start, end, direction?)
            if let Value::Object(o) = &this {
                o.lock().set("__sel_start", Value::Number(arg_num(&args, 0, 0.0)));
                o.lock().set("__sel_end", Value::Number(arg_num(&args, 1, 0.0)));
            }
            Ok(Value::Undefined)
        }
        48 => {
            // setRangeText(replacement, start?, end?)
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                let replacement = arg_str(&args, 0);
                let current = ctx.with_element(&p, |e| {
                    e.get_attr("value").unwrap_or("").to_string()
                }).unwrap_or_default();
                let chars: Vec<char> = current.chars().collect();
                let start_i = (arg_num(&args, 1, 0.0) as usize).min(chars.len());
                let end_i = (arg_num(&args, 2, chars.len() as f64) as usize)
                    .clamp(start_i, chars.len());
                let mut out: String = chars[..start_i].iter().collect();
                out.push_str(&replacement);
                out.extend(chars[end_i..].iter());
                ctx.with_element_mut(&p, |e| html::set_attr(e, "value", &out));
                ctx.needs_rerender = true;
            }
            Ok(Value::Undefined)
        }
        50 => {
            // cloneNode(deep?)
            let deep = args.first().map(|v| v.is_truthy()).unwrap_or(false);
            let is_fragment = matches!(&this, Value::Object(o)
                if o.lock().ctor.as_deref() == Some("DocumentFragment"));
            if is_fragment {
                if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                    let children = ctx.with_element(&p, |e| {
                        if deep { e.children.clone() } else { Vec::new() }
                    }).unwrap_or_default();
                    let mut frag = html::Element::new("#document-fragment");
                    frag.children = children;
                    let id = ctx.next_detached;
                    ctx.next_detached += 1;
                    ctx.detached.insert(id, frag);
                    let wrapper = ctx.element_wrapper(&alloc::format!("d{}", id));
                    if let Value::Object(o) = &wrapper {
                        o.lock().ctor = Some(String::from("DocumentFragment"));
                        o.lock().set("nodeType", Value::Number(11.0));
                        o.lock().set("nodeName", Value::String(String::from("#document-fragment")));
                    }
                    return Ok(wrapper);
                }
            }
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => {
                    let cloned = ctx.with_element(&p, |e| html::clone_element(e, deep));
                    match cloned {
                        Some(elem) => {
                            let id = ctx.next_detached;
                            ctx.next_detached += 1;
                            ctx.detached.insert(id, elem);
                            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
                        }
                        None => Ok(Value::Null),
                    }
                }
                _ => Ok(Value::Null),
            }
        }
        51 => {
            // closest(selector)
            let sel = arg_str(&args, 0);
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => {
                    if p.starts_with('d') {
                        // Detached: walk up within the detached tree
                        // by testing each ancestor element directly.
                        let mut cur = p.clone();
                        loop {
                            let hit = ctx.with_element(&cur, |e| {
                                html::query_all_from(e, &cur, &sel)
                            });
                            let _ = hit;
                            // Direct compound test via a temp doc is
                            // overkill; use matches on self through
                            // the fragment trick below.
                            if element_matches_detached(ctx, &cur, &sel) {
                                return Ok(ctx.element_wrapper(&cur));
                            }
                            match parent_path(&cur) {
                                Some(parent) => cur = parent,
                                None => return Ok(Value::Null),
                            }
                        }
                    }
                    let dom = match &ctx.dom {
                        Some(d) => d.clone(),
                        None => return Ok(Value::Null),
                    };
                    let found = html::closest_path(&dom.lock(), &p, &sel);
                    Ok(match found {
                        Some(fp) => ctx.element_wrapper(&fp),
                        None => Value::Null,
                    })
                }
                _ => Ok(Value::Null),
            }
        }
        52 => {
            // matches(selector)
            let sel = arg_str(&args, 0);
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => {
                    if p.starts_with('d') {
                        return Ok(Value::Boolean(element_matches_detached(ctx, &p, &sel)));
                    }
                    let dom = match &ctx.dom {
                        Some(d) => d.clone(),
                        None => return Ok(Value::Boolean(false)),
                    };
                    { let r = html::matches_path(&dom.lock(), &p, &sel); Ok(Value::Boolean(r)) }
                }
                _ => Ok(Value::Boolean(false)),
            }
        }
        53 => {
            // contains(other)
            let other = args.first().cloned().unwrap_or(Value::Undefined);
            let other_path = match &other {
                Value::Object(o) => match &o.lock().dom {
                    Some(DomRef::Element(p)) => Some(p.clone()),
                    Some(DomRef::TextNode(p)) => Some(p.clone()),
                    _ => None,
                },
                _ => None,
            };
            match (dom_scope_of(&this), other_path) {
                (Some(DomScope::Elem(p)), Some(op)) => {
                    Ok(Value::Boolean(op == p || op.starts_with(&alloc::format!("{}/", p))))
                }
                _ => Ok(Value::Boolean(false)),
            }
        }
        54 => {
            let has = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => ctx.with_element(&p, |e| !e.children.is_empty())
                    .unwrap_or(false),
                _ => false,
            };
            Ok(Value::Boolean(has))
        }
        55 => {
            // getContext('2d') — recording context (see CanvasOp).
            let mode = arg_str(&args, 0);
            if mode != "2d" {
                return Ok(Value::Null);
            }
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => Ok(ctx.canvas_context(&p)),
                _ => Ok(Value::Null),
            }
        }
        56 => {
            // toDataURL: no rasterizer yet — a 1x1 transparent
            // PNG data URL so callers do not throw.
            Ok(Value::String(String::from(
                "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=")))
        }
        57 => {
            // toBlob(callback)
            if let Some(cb) = args.first().cloned() {
                if matches!(cb, Value::Function(_)) {
                    let blob = make_blob(ctx, Vec::new(), "image/png");
                    ctx.microtasks.push_back(Microtask::Call { func: cb, args: vec![blob] });
                }
            }
            Ok(Value::Undefined)
        }
        58 => {
            // toggleAttribute(name, force?)
            let name = arg_str(&args, 0);
            if name.is_empty()
                || name.bytes().any(|b| b.is_ascii_whitespace()
                    || matches!(b, b'"' | b'\'' | b'>' | b'/' | b'='))
            {
                return Err(ctx.dom_exception("InvalidCharacterError",
                    String::from("The string did not match the expected pattern.")));
            }
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                let name = ctx.html_attr_name(&p, &name);
                let has = ctx.with_element(&p, |e| e.get_attr(&name).is_some()).unwrap_or(false);
                let want = args.get(1).map(|v| v.is_truthy()).unwrap_or(!has);
                if want && !has {
                    ctx.set_attr_mutating(&p, &name, "");
                } else if !want && has {
                    ctx.remove_attr_mutating(&p, &name);
                }
                return Ok(Value::Boolean(want));
            }
            Ok(Value::Boolean(false))
        }
        59 => {
            let names = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => ctx.with_element(&p, |e| {
                    e.attributes.iter().map(|(k, _)| Value::String(k.clone())).collect::<Vec<_>>()
                }).unwrap_or_default(),
                _ => Vec::new(),
            };
            Ok(make_array(names))
        }
        60 => {
            // dispatchEvent(event) -> !defaultPrevented
            let event = args.first().cloned().unwrap_or(Value::Undefined);
            let type_ = ctx.get_member(&event, "type").map(|v| v.to_string()).unwrap_or_default();
            let bubbles = ctx.get_member(&event, "bubbles")
                .map(|v| v.is_truthy()).unwrap_or(false);
            let mut init = EventInit::new(&type_);
            init.bubbles = bubbles;
            // Carry detail/data/custom props by copying the
            // event's own properties onto the dispatched event
            // is not possible here (a fresh event is built);
            // handlers read type/target/currentTarget correctly.
            let (_, prevented) = ctx.dispatch_event_init(&this, &init)?;
            Ok(Value::Boolean(!prevented))
        }
        61 => {
            // requestFullscreen/pointer lock: promise-resolving no-op.
            let (p, inner) = ctx.new_promise();
            ctx.settle_promise(&inner, PromiseState::Fulfilled, Value::Undefined);
            Ok(p)
        }
        62 => {
            // animate(): a finished Animation stub.
            let (p, inner) = ctx.new_promise();
            ctx.settle_promise(&inner, PromiseState::Fulfilled, Value::Undefined);
            Ok(make_object(vec![
                (String::from("finished"), p),
                (String::from("playState"), Value::String(String::from("finished"))),
                (String::from("cancel"), native_fn("cancel", 0, native_noop)),
                (String::from("finish"), native_fn("finish", 0, native_noop)),
                (String::from("play"), native_fn("play", 0, native_noop)),
                (String::from("pause"), native_fn("pause", 0, native_noop)),
            ]))
        }
        63 => Ok(make_array(vec![])),
        64 => Ok(Value::Boolean(true)),
        65 => {
            // createTextNode(text)
            let text = arg_str(&args, 0);
            let mut elem = html::Element::new("#text");
            elem.children.push(html::Node::Text(text));
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
        66 => {
            // getElementsByName(name): live NodeList.
            let name = arg_str(&args, 0);
            Ok(ctx.collection_wrapper(CollectionSpec::ByName(name)))
        }
        67 => {
            // createElementNS(ns, qualifiedName)
            let ns = args.first().cloned().unwrap_or(Value::Null);
            let qualified = arg_str(&args, 1);
            let (prefix, _local) = validate_qualified_name(ctx, &ns, &qualified)?;
            let mut elem = html::Element::new(&qualified);
            match &ns {
                Value::Null | Value::Undefined => elem.namespace_null = true,
                other => {
                    let v = other.to_string();
                    if v.is_empty() {
                        elem.namespace_null = true;
                    } else {
                        elem.namespace = Some(v);
                    }
                }
            }
            elem.prefix = prefix;
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
        68 => {
            // createDocumentFragment()
            let elem = html::Element::new("#document-fragment");
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
        69 => {
            // createComment(text): a #comment detached node.
            let mut elem = html::Element::new("#comment");
            elem.children.push(html::Node::Text(arg_str(&args, 0)));
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
        100 => {
            // createProcessingInstruction(target, data)
            let target = arg_str(&args, 0);
            let data = arg_str(&args, 1);
            if !is_xml_name(&target)
                || target.eq_ignore_ascii_case("xml")
                || data.contains("?>")
            {
                return Err(ctx.dom_exception("InvalidCharacterError",
                    String::from("The string did not match the expected pattern.")));
            }
            let mut elem = html::Element::new("#pi");
            html::set_attr(&mut elem, "target", &target);
            elem.children.push(html::Node::Text(data));
            Ok(ctx.detached_wrapper(elem))
        }
        101 => {
            // implementation.createDocumentType(name, public, system)
            let name = arg_str(&args, 0);
            if !is_xml_name(&name) {
                return Err(ctx.dom_exception("InvalidCharacterError",
                    String::from("The string did not match the expected pattern.")));
            }
            let mut elem = html::Element::new("#doctype");
            html::set_attr(&mut elem, "name", &name);
            html::set_attr(&mut elem, "publicId", &arg_str(&args, 1));
            html::set_attr(&mut elem, "systemId", &arg_str(&args, 2));
            Ok(ctx.detached_wrapper(elem))
        }
        102 => {
            // implementation.createDocument(ns, qualified, doctype)
            let ns = args.first().cloned().unwrap_or(Value::Null);
            let qualified = match args.get(1) {
                Some(Value::Null) | Some(Value::Undefined) | None => {
                    String::new()
                }
                Some(v) => v.to_string(),
            };
            let mut doc = html::Element::new("#document");
            if let Some(dt) = args.get(2) {
                if is_dom_node(dt) {
                    if let Some((nodes, _)) = take_node(ctx, dt) {
                        doc.children.extend(nodes);
                    }
                }
            }
            if !qualified.is_empty() {
                let (prefix, _local) =
                    validate_qualified_name(ctx, &ns, &qualified)?;
                let mut root = html::Element::new(&qualified);
                match &ns {
                    Value::Null | Value::Undefined => {
                        root.namespace_null = true;
                    }
                    other => {
                        let v = other.to_string();
                        if v.is_empty() {
                            root.namespace_null = true;
                        } else {
                            root.namespace = Some(v);
                        }
                    }
                }
                root.prefix = prefix;
                doc.children.push(html::Node::Element(root));
            }
            Ok(ctx.detached_wrapper(doc))
        }
        103 => {
            // implementation.createHTMLDocument(title?)
            let mut doc = html::Element::new("#document");
            let mut html_el = html::Element::new("html");
            let mut head = html::Element::new("head");
            if let Some(t) = args.first() {
                if !matches!(t, Value::Undefined) {
                    let mut title = html::Element::new("title");
                    title.children.push(html::Node::Text(t.to_string()));
                    head.children.push(html::Node::Element(title));
                }
            }
            html_el.children.push(html::Node::Element(head));
            html_el.children.push(html::Node::Element(
                html::Element::new("body")));
            doc.children.push(html::Node::Element(html_el));
            Ok(ctx.detached_wrapper(doc))
        }
        70 => Ok(ctx.make_range(None)),
        71 => {
            // createTreeWalker(root, whatToShow, filter)
            let root = args.first().cloned().unwrap_or(Value::Undefined);
            let what = args.get(1).map(|v| v.to_number() as u32).unwrap_or(0xFFFFFFFF);
            Ok(ctx.make_tree_walker(&root, what, args.get(2).cloned()))
        }
        72 => Ok(ctx.make_selection()),
        73 => {
            // execCommand(command, showUI, value)
            let cmd = arg_str(&args, 0);
            let value = args.get(2).map(|v| v.to_string());
            Ok(Value::Boolean(ctx.exec_command(&cmd, value.as_deref())))
        }
        74 => {
            let cmd = arg_str(&args, 0).to_ascii_lowercase();
            Ok(Value::Boolean(ctx.exec_state.get(&cmd).copied().unwrap_or(false)))
        }
        75 => Ok(Value::String(String::new())),
        76 => Ok(Value::Boolean(true)),
        77 => {
            // document.contains(node)
            let other = args.first().cloned().unwrap_or(Value::Undefined);
            let inside = match &other {
                Value::Object(o) => match &o.lock().dom {
                    Some(DomRef::Element(p)) => !p.starts_with('d'),
                    Some(DomRef::TextNode(p)) => !p.starts_with('d'),
                    Some(DomRef::Document) => true,
                    _ => false,
                },
                _ => false,
            };
            Ok(Value::Boolean(inside))
        }
        78 => Ok(Value::Undefined),
        79 => Ok(Value::Boolean(true)),
        80 => {
            // compareDocumentPosition(other)
            let other = args.first().cloned().unwrap_or(Value::Undefined);
            Ok(Value::Number(compare_doc_position(ctx, &this, &other) as f64))
        }
        81 => {
            // getRootNode(): document for connected, topmost
            // detached ancestor otherwise.
            match dom_scope_of(&this) {
                Some(DomScope::Doc) => Ok(this.clone()),
                Some(DomScope::Elem(p)) => {
                    if p.starts_with('d') {
                        let root = p.split('/').next().unwrap_or(&p).to_string();
                        Ok(ctx.element_wrapper(&root))
                    } else {
                        match ctx.document_obj.clone() {
                            Some(d) => Ok(Value::Object(d)),
                            None => Ok(ctx.element_wrapper("")),
                        }
                    }
                }
                None => Ok(this.clone()),
            }
        }
        82 => {
            // normalize(): merge adjacent text, drop empty text.
            let path = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => Some(p),
                Some(DomScope::Doc) => Some(String::new()),
                None => None,
            };
            if let Some(p) = path {
                ctx.with_element_mut(&p, |e| normalize_element(e));
                ctx.needs_rerender = true;
            }
            Ok(Value::Undefined)
        }
        83 => {
            // isEqualNode(other)
            let other = args.first().cloned().unwrap_or(Value::Null);
            Ok(Value::Boolean(nodes_equal(ctx, &this, &other)))
        }
        84 => {
            let n = match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => ctx
                    .with_element(&p, |e| e.attributes.len())
                    .unwrap_or(0),
                _ => 0,
            };
            Ok(Value::Boolean(n > 0))
        }
        85 => {
            // getAttributeNode(name) -> Attr | null
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => {
                    let name = ctx.html_attr_name(&p, &arg_str(&args, 0));
                    Ok(attr_for(ctx, &p, &name).unwrap_or(Value::Null))
                }
                _ => Ok(Value::Null),
            }
        }
        97 => {
            // getAttributeNodeNS(ns, localName) -> Attr | null
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => {
                    let ns = match args.first() {
                        Some(Value::Null) | Some(Value::Undefined) | None => None,
                        Some(other) => {
                            let v = other.to_string();
                            if v.is_empty() { None } else { Some(v) }
                        }
                    };
                    let local = arg_str(&args, 1);
                    Ok(match find_attr_ns(ctx, &p, ns.as_deref(), &local) {
                        Some(qname) => attr_for(ctx, &p, &qname)
                            .unwrap_or(Value::Null),
                        None => Value::Null,
                    })
                }
                _ => Ok(Value::Null),
            }
        }
        86 => {
            // setAttributeNode(attr) -> old Attr | null
            let attr = args.first().cloned().unwrap_or(Value::Undefined);
            let name = ctx.get_member(&attr, "name")
                .map(|v| v.to_string()).unwrap_or_default()
                .to_ascii_lowercase();
            let value = ctx.get_member(&attr, "value")
                .map(|v| v.to_string()).unwrap_or_default();
            let mut old = Value::Null;
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                if let Some(prev) = ctx.with_element(&p, |e| {
                    e.get_attr(&name).map(|v| v.to_string())
                }).flatten() {
                    old = make_attr(&name, &prev);
                }
                ctx.with_element_mut(&p, |e| html::set_attr(e, &name, &value));
                ctx.needs_rerender = true;
            }
            Ok(old)
        }
        87 => {
            // removeAttributeNode(attr) -> attr
            let attr = args.first().cloned().unwrap_or(Value::Undefined);
            let name = ctx.get_member(&attr, "name")
                .map(|v| v.to_string()).unwrap_or_default()
                .to_ascii_lowercase();
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                ctx.with_element_mut(&p, |e| {
                    e.attributes.retain(|(k, _)| k != &name)
                });
                ctx.needs_rerender = true;
            }
            Ok(attr)
        }
        88 | 90 | 91 => {
            // get/remove/hasAttributeNS(ns, localName)
            let ns = match args.first() {
                Some(Value::Null) | Some(Value::Undefined) | None => None,
                Some(other) => {
                    let v = other.to_string();
                    if v.is_empty() { None } else { Some(v) }
                }
            };
            let local = arg_str(&args, 1);
            match dom_scope_of(&this) {
                Some(DomScope::Elem(p)) => {
                    let qname = find_attr_ns(ctx, &p, ns.as_deref(), &local);
                    if kind == 90 {
                        if let Some(q) = qname {
                            let old = ctx.with_element(&p, |e| {
                                e.get_attr(&q).map(String::from)
                            }).flatten();
                            ctx.queue_attribute_mutation(&p, &q, ns.clone(), old);
                            ctx.with_element_mut(&p, |e| {
                                e.attributes.retain(|(k, _)| k != &q);
                                e.attr_namespaces.retain(|(qq, _, _)| qq != &q);
                            });
                            ctx.needs_rerender = true;
                        }
                        Ok(Value::Undefined)
                    } else {
                        let found = qname.and_then(|q| {
                            ctx.with_element(&p, |e| {
                                e.get_attr(&q).map(String::from)
                            }).flatten()
                        });
                        Ok(if kind == 91 {
                            Value::Boolean(found.is_some())
                        } else {
                            match found {
                                Some(v) => Value::String(v),
                                None => Value::Null,
                            }
                        })
                    }
                }
                _ => Ok(if kind == 91 {
                    Value::Boolean(false)
                } else {
                    Value::Null
                }),
            }
        }
        89 => {
            // setAttributeNS(ns, qualifiedName, value)
            let ns = args.first().cloned().unwrap_or(Value::Null);
            let name = arg_str(&args, 1);
            let value = arg_str(&args, 2);
            let (prefix, _local) = validate_qualified_name(ctx, &ns, &name)?;
            if let Some(DomScope::Elem(p)) = dom_scope_of(&this) {
                let old = ctx.with_element(&p, |e| {
                    e.get_attr(&name).map(String::from)
                }).flatten();
                let ns_opt = match &ns {
                    Value::Null | Value::Undefined => None,
                    other => {
                        let v = other.to_string();
                        if v.is_empty() { None } else { Some(v) }
                    }
                };
                ctx.queue_attribute_mutation(&p, &name, ns_opt.clone(), old);
                ctx.with_element_mut(&p, |e| {
                    html::set_attr(e, &name, &value);
                    e.attr_namespaces.retain(|(q, _, _)| q != &name);
                    e.attr_namespaces.push((name.clone(), ns_opt, prefix));
                });
                ctx.needs_rerender = true;
            }
            Ok(Value::Undefined)
        }
        92 => {
            // document.createAttribute(name): HTML document
            // lowercases; only the empty name throws in practice.
            let raw = arg_str(&args, 0);
            if raw.is_empty() {
                return Err(ctx.dom_exception("InvalidCharacterError",
                    String::from("The string did not match the expected pattern.")));
            }
            Ok(make_attr(&raw.to_ascii_lowercase(), ""))
        }
        98 => {
            // document.createAttributeNS(ns, qualifiedName)
            let ns = args.first().cloned().unwrap_or(Value::Null);
            let qualified = arg_str(&args, 1);
            let (prefix, local) = validate_qualified_name(ctx, &ns, &qualified)?;
            let ns_opt = match &ns {
                Value::Null | Value::Undefined => None,
                other => {
                    let v = other.to_string();
                    if v.is_empty() { None } else { Some(v) }
                }
            };
            Ok(make_attr_full(&qualified, "", prefix, Some(local),
                              ns_opt, Value::Null))
        }
        93 => {
            // document.adoptNode(node): detach from parent, return node.
            let node = args.first().cloned().unwrap_or(Value::Null);
            if let Some(DomScope::Elem(p)) = dom_scope_of(&node) {
                if !p.is_empty() && !p.starts_with('d') {
                    if let Some(elem) = take_element_out(ctx, &p) {
                        let id = ctx.next_detached;
                        ctx.next_detached += 1;
                        ctx.detached.insert(id, elem);
                        let new_key = alloc::format!("d{}", id);
                        if let Value::Object(o) = &node {
                            o.lock().dom = Some(DomRef::Element(new_key.clone()));
                        }
                        rekey_wrappers(ctx, &p, &new_key);
                        ctx.needs_rerender = true;
                    }
                }
            }
            Ok(node)
        }
        94 => {
            // document.importNode(node, deep): clone into detached.
            let node = args.first().cloned().unwrap_or(Value::Null);
            let deep = args.get(1).map(|v| v.is_truthy()).unwrap_or(false);
            match dom_scope_of(&node) {
                Some(DomScope::Elem(p)) => {
                    let cloned = ctx.with_element(&p, |e| {
                        let mut c = e.clone();
                        if !deep {
                            c.children.clear();
                        }
                        c
                    });
                    match cloned {
                        Some(elem) => {
                            let id = ctx.next_detached;
                            ctx.next_detached += 1;
                            ctx.detached.insert(id, elem);
                            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
                        }
                        None => Ok(Value::Null),
                    }
                }
                _ => Ok(node),
            }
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
        // confirm: no dialog UI yet — accept, so flows proceed.
        1 => {
            ctx.log(&alloc::format!("confirm (auto-accepted): {}", arg_str(&args, 0)));
            Ok(Value::Boolean(true))
        }
        // prompt: return the default value (or "").
        2 => Ok(Value::String(args.get(1).map(|v| v.to_string()).unwrap_or_default())),
        3 => {
            ctx.print_requested = true;
            ctx.needs_rerender = true;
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

fn values_same_object(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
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
fn native_webapi(_ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>)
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
fn native_text_codec(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>)
    -> Result<Value, JsErr>
{
    if kind == 0 {
        // encode(string) -> Uint8Array
        let s = arg_str(&args, 0);
        let bytes = s.into_bytes();
        let len = bytes.len();
        Ok(make_typed(1, Arc::new(Mutex::new(bytes)), 0, len))
    } else {
        // decode(bufferSource)
        let bytes = match args.first() {
            Some(v) => bytes_of_value(ctx, v),
            None => Vec::new(),
        };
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

// ================= Slice A: DOM + JS globals =================
// Date, Error family, typed arrays, Blob/File/FileReader,
// DOMParser/XMLSerializer, Image, navigator helpers, canvas 2D
// recording, selection/range/execCommand, compression streams.

/// Typed array element kinds: 0 Int8, 1 Uint8, 2 Uint8Clamped,
/// 3 Int16, 4 Uint16, 5 Int32, 6 Uint32, 7 Float32, 8 Float64,
/// 9 BigInt64 (as Float64), 10 BigUint64 (as Float64).
const TYPED_ARRAY_NAMES: [(&str, u8); 11] = [
    ("Int8Array", 0), ("Uint8Array", 1), ("Uint8ClampedArray", 2),
    ("Int16Array", 3), ("Uint16Array", 4), ("Int32Array", 5),
    ("Uint32Array", 6), ("Float32Array", 7), ("Float64Array", 8),
    ("BigInt64Array", 9), ("BigUint64Array", 10),
];

fn typed_elem_size(elem: u8) -> usize {
    match elem {
        0 | 1 | 2 => 1,
        3 | 4 => 2,
        5 | 6 | 7 => 4,
        _ => 8,
    }
}

fn typed_elem_name(elem: u8) -> &'static str {
    TYPED_ARRAY_NAMES.iter().find(|(_, e)| *e == elem)
        .map(|(n, _)| *n).unwrap_or("Uint8Array")
}

/// Read element `i` of a typed array as f64.
fn typed_get(t: &TypedData, i: usize) -> f64 {
    if i >= t.length {
        return f64::NAN;
    }
    let size = typed_elem_size(t.elem);
    let off = t.byte_offset + i * size;
    let buf = t.buffer.lock();
    if off + size > buf.len() {
        return f64::NAN;
    }
    let b = &buf[off..off + size];
    match t.elem {
        0 => b[0] as i8 as f64,
        1 | 2 => b[0] as f64,
        3 => i16::from_le_bytes([b[0], b[1]]) as f64,
        4 => u16::from_le_bytes([b[0], b[1]]) as f64,
        5 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
        6 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
        7 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
        8 => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        9 => i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f64,
        _ => u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f64,
    }
}

/// Write element `i`, converting per JS typed-array semantics
/// (wrap for integer types, clamp for Uint8Clamped).
fn typed_set(t: &TypedData, i: usize, v: f64) {
    if i >= t.length {
        return;
    }
    let size = typed_elem_size(t.elem);
    let off = t.byte_offset + i * size;
    let mut buf = t.buffer.lock();
    if off + size > buf.len() {
        return;
    }
    let bytes: Vec<u8> = match t.elem {
        0 => vec![(v as i64 as i8) as u8],
        1 => vec![v as i64 as u8],
        2 => vec![if v.is_nan() { 0 } else { round_js(v).clamp(0.0, 255.0) as u8 }],
        3 => (v as i64 as i16).to_le_bytes().to_vec(),
        4 => (v as i64 as u16).to_le_bytes().to_vec(),
        5 => (v as i64 as i32).to_le_bytes().to_vec(),
        6 => (v as i64 as u32).to_le_bytes().to_vec(),
        7 => (v as f32).to_le_bytes().to_vec(),
        8 => v.to_le_bytes().to_vec(),
        9 => (v as i64).to_le_bytes().to_vec(),
        _ => (v as u64).to_le_bytes().to_vec(),
    };
    buf[off..off + size].copy_from_slice(&bytes);
}

fn typed_values(t: &TypedData) -> Vec<f64> {
    (0..t.length).map(|i| typed_get(t, i)).collect()
}

fn make_typed(elem: u8, buffer: Arc<Mutex<Vec<u8>>>, byte_offset: usize, length: usize) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    o.lock().typed = Some(TypedData { elem, buffer, byte_offset, length });
    o.lock().ctor = Some(String::from(typed_elem_name(elem)));
    Value::Object(o)
}

fn make_array_buffer(bytes: Vec<u8>) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    o.lock().bytes = Some(Arc::new(Mutex::new(bytes)));
    o.lock().ctor = Some(String::from("ArrayBuffer"));
    Value::Object(o)
}

/// Bytes behind a Blob/ArrayBuffer/typed-array/DataView/string/
/// array-of-numbers value, for Blob parts, FileReader, streams.
fn bytes_of_value(_ctx: &mut JsContext, v: &Value) -> Vec<u8> {
    match v {
        Value::String(s) => s.clone().into_bytes(),
        Value::Array(a) => a.lock().iter().map(|x| x.to_number() as u8).collect(),
        Value::Object(o) => {
            let borrowed = o.lock();
            if let Some(t) = &borrowed.typed {
                let size = typed_elem_size(t.elem);
                let total = t.buffer.lock().len();
                let start = t.byte_offset.min(total);
                let end = (t.byte_offset + t.length * size).min(total);
                return t.buffer.lock()[start..end].to_vec();
            }
            if let Some(b) = &borrowed.bytes {
                return b.lock().clone();
            }
            drop(borrowed);
            v.to_string().into_bytes()
        }
        _ => v.to_string().into_bytes(),
    }
}

fn make_blob(_ctx: &mut JsContext, bytes: Vec<u8>, mime: &str) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    let size = bytes.len();
    o.lock().bytes = Some(Arc::new(Mutex::new(bytes)));
    o.lock().ctor = Some(String::from("Blob"));
    o.lock().set("size", Value::Number(size as f64));
    o.lock().set("type", Value::String(String::from(mime)));
    Value::Object(o)
}

/// A ReadableStream-shaped object carrying its bytes eagerly
/// (pipeThrough applies transforms synchronously; readers and
/// Response.arrayBuffer() resolve immediately).
fn make_stream(bytes: Vec<u8>) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    o.lock().bytes = Some(Arc::new(Mutex::new(bytes)));
    o.lock().ctor = Some(String::from("ReadableStream"));
    o.lock().set("pipeThrough", native_fn("pipeThrough", 0, native_stream_method));
    o.lock().set("pipeTo", native_fn("pipeTo", 1, native_stream_method));
    o.lock().set("getReader", native_fn("getReader", 2, native_stream_method));
    o.lock().set("tee", native_fn("tee", 3, native_stream_method));
    o.lock().set("cancel", native_fn("cancel", 4, native_stream_method));
    Value::Object(o)
}

// ---- Date ----

/// Wall-clock milliseconds since the Unix epoch (RTC/NTP when
/// available; falls back to a fixed base + uptime so relative
/// timing still works before the clock is set).
fn now_ms() -> f64 {
    match crate::drivers::timer::wall_clock_unix() {
        Some(secs) => secs as f64 * 1000.0,
        None => 1_767_225_600_000.0 + crate::drivers::timer::ticks() as f64,
    }
}

/// Civil date/time from epoch milliseconds (UTC). Howard
/// Hinnant's days-from-civil inverse.
fn civil_from_ms(ms: f64) -> (i64, u32, u32, u32, u32, u32, u32, u32) {
    // (year, month 1-12, day, hour, min, sec, millis, weekday 0=Sun)
    let total_ms = floor_js(ms) as i64;
    let days = total_ms.div_euclid(86_400_000);
    let day_ms = total_ms.rem_euclid(86_400_000);
    let hour = (day_ms / 3_600_000) as u32;
    let min = ((day_ms / 60_000) % 60) as u32;
    let sec = ((day_ms / 1_000) % 60) as u32;
    let millis = (day_ms % 1_000) as u32;
    // 1970-01-01 was a Thursday (4).
    let weekday = (days + 4).rem_euclid(7) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d, hour, min, sec, millis, weekday)
}

fn ms_from_civil(year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64, ms: i64) -> f64 {
    // Normalize month overflow first.
    let total_months = year * 12 + month;
    let y = total_months.div_euclid(12);
    let m = total_months.rem_euclid(12) + 1; // 1-12
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (days * 86_400_000 + hour * 3_600_000 + min * 60_000 + sec * 1_000 + ms) as f64
}

fn date_to_iso(ms: f64) -> String {
    if ms.is_nan() || ms.is_infinite() {
        return String::from("Invalid Date");
    }
    let (y, mo, d, h, mi, s, milli, _) = civil_from_ms(ms);
    alloc::format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", y, mo, d, h, mi, s, milli)
}

fn date_to_string(ms: f64) -> String {
    if ms.is_nan() || ms.is_infinite() {
        return String::from("Invalid Date");
    }
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun",
        "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (y, mo, d, h, mi, s, _, wd) = civil_from_ms(ms);
    alloc::format!("{} {} {:02} {:04} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        DAYS[wd as usize], MONTHS[(mo - 1) as usize], d, y, h, mi, s)
}

/// Parse an ISO-ish date string (YYYY-MM-DD[THH:MM[:SS[.mmm]]][Z|±HH:MM])
/// or a plain number. Returns epoch ms or NaN.
fn parse_date_str(s: &str) -> f64 {
    let t = s.trim();
    if let Ok(n) = t.parse::<f64>() {
        if !t.contains('-') || (t.starts_with('-') && t.matches('-').count() == 1) {
            return n;
        }
    }
    let bytes = t.as_bytes();
    let num = |a: usize, b: usize| -> Option<i64> {
        t.get(a..b)?.parse::<i64>().ok()
    };
    if bytes.len() >= 10 && bytes.get(4) == Some(&b'-') && bytes.get(7) == Some(&b'-') {
        let (Some(y), Some(mo), Some(d)) = (num(0, 4), num(5, 7), num(8, 10)) else {
            return f64::NAN;
        };
        let mut h = 0i64;
        let mut mi = 0i64;
        let mut sec = 0i64;
        let mut milli = 0i64;
        let mut offset_ms = 0i64;
        if bytes.len() > 10 {
            let rest = &t[11..];
            let rb = rest.as_bytes();
            if rb.len() >= 5 && rb.get(2) == Some(&b':') {
                h = rest[0..2].parse().unwrap_or(0);
                mi = rest[3..5].parse().unwrap_or(0);
                let mut idx = 5;
                if rb.get(idx) == Some(&b':') {
                    sec = rest[idx + 1..idx + 3].parse().unwrap_or(0);
                    idx += 3;
                    if rb.get(idx) == Some(&b'.') {
                        let frac: String = rest[idx + 1..].chars()
                            .take_while(|c| c.is_ascii_digit()).collect();
                        let mut f = frac.clone();
                        while f.len() < 3 {
                            f.push('0');
                        }
                        milli = f[..3].parse().unwrap_or(0);
                        idx += 1 + frac.len();
                    }
                }
                let zone = &rest[idx..];
                if zone.starts_with('+') || zone.starts_with('-') {
                    let sign = if zone.starts_with('-') { -1 } else { 1 };
                    let digits: String = zone[1..].chars().filter(|c| c.is_ascii_digit()).collect();
                    if digits.len() >= 4 {
                        let zh: i64 = digits[0..2].parse().unwrap_or(0);
                        let zm: i64 = digits[2..4].parse().unwrap_or(0);
                        offset_ms = sign * (zh * 3_600_000 + zm * 60_000);
                    }
                }
            }
        }
        return ms_from_civil(y, mo - 1, d, h, mi, sec, milli) - offset_ms as f64;
    }
    f64::NAN
}

fn native_date_static(_ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    Ok(Value::Number(match kind {
        0 => now_ms(),
        1 => parse_date_str(&arg_str(&args, 0)),
        _ => ms_from_civil(
            arg_num(&args, 0, 1970.0) as i64,
            arg_num(&args, 1, 0.0) as i64,
            arg_num(&args, 2, 1.0) as i64,
            arg_num(&args, 3, 0.0) as i64,
            arg_num(&args, 4, 0.0) as i64,
            arg_num(&args, 5, 0.0) as i64,
            arg_num(&args, 6, 0.0) as i64,
        ),
    }))
}

/// Date.prototype methods (kind per builtin_object_get).
fn native_date_method(_ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let ms = match &this {
        Value::Object(o) => o.lock().date_ms.unwrap_or(f64::NAN),
        _ => f64::NAN,
    };
    let (y, mo, d, h, mi, s, milli, wd) = civil_from_ms(if ms.is_nan() { 0.0 } else { ms });
    let num = |v: f64| Value::Number(if ms.is_nan() { f64::NAN } else { v });
    let v = match kind {
        0 => num(ms),
        1 => Value::String(date_to_iso(ms)),
        2 => Value::String(date_to_string(ms)),
        3 => num(y as f64),
        4 => num((mo - 1) as f64),
        5 => num(d as f64),
        6 => num(wd as f64),
        7 => num(h as f64),
        8 => num(mi as f64),
        9 => num(s as f64),
        10 => num(milli as f64),
        11 => num(0.0),
        12 => Value::String(date_to_string(ms)[..15].to_string()),
        13 => Value::String(alloc::format!("{:02}:{:02}:{:02} GMT+0000", h, mi, s)),
        14 => Value::String(alloc::format!("{:02}/{:02}/{:04}, {:02}:{:02}:{:02}", d, mo, y, h, mi, s)),
        20..=29 => {
            let new_ms = match kind {
                20 => arg_num(&args, 0, f64::NAN),
                21 => ms_from_civil(arg_num(&args, 0, y as f64) as i64,
                    args.get(1).map(|v| v.to_number() as i64).unwrap_or(mo as i64 - 1),
                    args.get(2).map(|v| v.to_number() as i64).unwrap_or(d as i64),
                    h as i64, mi as i64, s as i64, milli as i64),
                22 => ms_from_civil(y, arg_num(&args, 0, 0.0) as i64,
                    args.get(1).map(|v| v.to_number() as i64).unwrap_or(d as i64),
                    h as i64, mi as i64, s as i64, milli as i64),
                23 => ms_from_civil(y, mo as i64 - 1, arg_num(&args, 0, 1.0) as i64,
                    h as i64, mi as i64, s as i64, milli as i64),
                24 => ms_from_civil(y, mo as i64 - 1, d as i64,
                    arg_num(&args, 0, 0.0) as i64,
                    args.get(1).map(|v| v.to_number() as i64).unwrap_or(mi as i64),
                    args.get(2).map(|v| v.to_number() as i64).unwrap_or(s as i64),
                    args.get(3).map(|v| v.to_number() as i64).unwrap_or(milli as i64)),
                25 => ms_from_civil(y, mo as i64 - 1, d as i64, h as i64,
                    arg_num(&args, 0, 0.0) as i64,
                    args.get(1).map(|v| v.to_number() as i64).unwrap_or(s as i64),
                    args.get(2).map(|v| v.to_number() as i64).unwrap_or(milli as i64)),
                26 => ms_from_civil(y, mo as i64 - 1, d as i64, h as i64, mi as i64,
                    arg_num(&args, 0, 0.0) as i64,
                    args.get(1).map(|v| v.to_number() as i64).unwrap_or(milli as i64)),
                _ => ms_from_civil(y, mo as i64 - 1, d as i64, h as i64, mi as i64,
                    s as i64, arg_num(&args, 0, 0.0) as i64),
            };
            if let Value::Object(o) = &this {
                o.lock().date_ms = Some(new_ms);
            }
            Value::Number(new_ms)
        }
        _ => Value::Undefined,
    };
    Ok(v)
}

fn native_error_tostring(_ctx: &mut JsContext, _kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    Ok(Value::String(this.to_string()))
}

fn native_string_static(_ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 | 1 => {
            let mut out = String::new();
            for a in &args {
                let n = a.to_number();
                if n.is_nan() || n < 0.0 {
                    out.push('\0');
                } else if let Some(c) = char::from_u32(n as u32) {
                    out.push(c);
                }
            }
            Ok(Value::String(out))
        }
        _ => {
            // String.raw(strings, ...subs)
            let strings = args.first().cloned().unwrap_or(Value::Undefined);
            let raw = match &strings {
                Value::Object(o) => o.lock().get("raw"),
                _ => Value::Undefined,
            };
            let parts = match raw {
                Value::Array(a) => a.lock().clone(),
                _ => match &strings {
                    Value::Array(a) => a.lock().clone(),
                    _ => Vec::new(),
                },
            };
            let mut out = String::new();
            for (i, part) in parts.iter().enumerate() {
                out.push_str(&part.to_string());
                if let Some(sub) = args.get(i + 1) {
                    out.push_str(&sub.to_string());
                }
            }
            Ok(Value::String(out))
        }
    }
}

fn native_number_static(_ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let a = args.first().cloned().unwrap_or(Value::Undefined);
    Ok(match kind {
        0 => Value::Boolean(matches!(a, Value::Number(n) if n == trunc_f64(n) && n.is_finite())),
        1 => Value::Boolean(matches!(a, Value::Number(n) if n.is_nan())),
        2 => Value::Boolean(matches!(a, Value::Number(n) if n.is_finite())),
        3 => Value::Number(parse_int_js(&a.to_string(), args.get(1).map(|v| v.to_number() as i32))),
        4 => Value::Number(parse_float_js(&a.to_string())),
        _ => Value::Boolean(matches!(a, Value::Number(n)
            if n == trunc_f64(n) && n.abs() <= 9007199254740991.0)),
    })
}

fn native_typed_static(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    // kind 100+elem = from, 200+elem = of
    let elem = (kind % 100) as u8;
    let items: Vec<Value> = if kind >= 200 {
        args.clone()
    } else {
        let src = args.first().cloned().unwrap_or(Value::Undefined);
        let mut items = ctx.iterable_values(&src);
        if items.is_empty() {
            if let Value::Object(_) = &src {
                let len = ctx.get_member(&src, "length").map(|v| v.to_number()).unwrap_or(0.0);
                if len > 0.0 && len < 1_000_000.0 {
                    for i in 0..len as usize {
                        items.push(ctx.get_index(&src, &Value::Number(i as f64))?);
                    }
                }
            }
        }
        if let Some(map_fn) = args.get(1).cloned() {
            if matches!(map_fn, Value::Function(_)) {
                let mut out = Vec::new();
                for (i, item) in items.into_iter().enumerate() {
                    out.push(ctx.call_value(&map_fn, Value::Undefined, vec![
                        item, Value::Number(i as f64)])?);
                }
                items = out;
            }
        }
        items
    };
    let size = typed_elem_size(elem);
    let buffer = Arc::new(Mutex::new(vec![0u8; items.len() * size]));
    let t = TypedData { elem, buffer: buffer.clone(), byte_offset: 0, length: items.len() };
    for (i, v) in items.iter().enumerate() {
        typed_set(&t, i, v.to_number());
    }
    Ok(make_typed(elem, buffer, 0, items.len()))
}

fn native_object_url(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    if kind == 0 {
        let blob = args.first().cloned().unwrap_or(Value::Undefined);
        let id = ctx.next_object_url;
        ctx.next_object_url += 1;
        let url = alloc::format!("blob:lenaos/{}", id);
        ctx.object_urls.insert(url.clone(), blob);
        Ok(Value::String(url))
    } else {
        let url = arg_str(&args, 0);
        ctx.object_urls.remove(&url);
        Ok(Value::Undefined)
    }
}

fn native_clipboard(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let (p, inner) = ctx.new_promise();
    match kind {
        0 => {
            ctx.clipboard = arg_str(&args, 0);
            ctx.settle_promise(&inner, PromiseState::Fulfilled, Value::Undefined);
        }
        1 => {
            let text = ctx.clipboard.clone();
            ctx.settle_promise(&inner, PromiseState::Fulfilled, Value::String(text));
        }
        2 => {
            let text = ctx.clipboard.clone();
            let blob = make_blob(ctx, text.into_bytes(), "text/plain");
            let item = make_object(vec![
                (String::from("types"), make_array(vec![Value::String(String::from("text/plain"))])),
                (String::from("__blob"), blob),
                (String::from("getType"), native_fn("getType", 0, native_clipboard_item)),
            ]);
            ctx.settle_promise(&inner, PromiseState::Fulfilled, make_array(vec![item]));
        }
        _ => {
            ctx.settle_promise(&inner, PromiseState::Fulfilled, Value::Undefined);
        }
    }
    Ok(p)
}

fn native_clipboard_item(ctx: &mut JsContext, _kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    let (p, inner) = ctx.new_promise();
    let blob = match &this {
        Value::Object(o) => o.lock().get("__blob"),
        _ => Value::Undefined,
    };
    ctx.settle_promise(&inner, PromiseState::Fulfilled, blob);
    Ok(p)
}

fn native_beacon(_ctx: &mut JsContext, _kind: u32, _this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    Ok(Value::Boolean(false))
}

fn native_noop_bool(_ctx: &mut JsContext, _kind: u32, _this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    Ok(Value::Boolean(true))
}

fn native_promise_noop(ctx: &mut JsContext, _kind: u32, _this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    let (p, inner) = ctx.new_promise();
    ctx.settle_promise(&inner, PromiseState::Fulfilled, make_array(vec![]));
    Ok(p)
}

fn native_performance(_ctx: &mut JsContext, _kind: u32, _this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    Ok(Value::Number(crate::drivers::timer::ticks() as f64))
}

fn native_crypto(ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    if kind == 0 {
        let target = args.first().cloned().unwrap_or(Value::Undefined);
        if let Value::Object(o) = &target {
            if let Some(t) = o.lock().typed.clone() {
                let size = typed_elem_size(t.elem);
                let mut buf = t.buffer.lock();
                for i in 0..t.length * size {
                    let off = t.byte_offset + i;
                    if off < buf.len() {
                        buf[off] = (ctx.random() * 256.0) as u8;
                    }
                }
            }
        }
        return Ok(target);
    }
    let mut bytes = [0u8; 16];
    for b in bytes.iter_mut() {
        *b = (ctx.random() * 256.0) as u8;
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: Vec<String> = bytes.iter().map(|b| alloc::format!("{:02x}", b)).collect();
    Ok(Value::String(alloc::format!("{}-{}-{}-{}-{}",
        hex[0..4].join(""), hex[4..6].join(""), hex[6..8].join(""),
        hex[8..10].join(""), hex[10..16].join(""))))
}

fn native_css_global(_ctx: &mut JsContext, kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    if kind == 1 {
        return Ok(Value::Boolean(true));
    }
    let s = arg_str(&args, 0);
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c == '\0' {
            out.push('\u{fffd}');
        } else if (i == 0 && c.is_ascii_digit())
            || (i == 1 && c.is_ascii_digit() && s.starts_with('-'))
        {
            out.push_str(&alloc::format!("\\{:x} ", c as u32));
        } else if i == 0 && c == '-' && s.len() == 1 {
            out.push_str("\\-");
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80 {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    Ok(Value::String(out))
}

fn native_computed_style(ctx: &mut JsContext, _kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let path = match &this {
        Value::Object(o) => o.lock().get("__path").to_string(),
        _ => String::new(),
    };
    let name = arg_str(&args, 0);
    Ok(ctx.computed_style_get(&path, &name))
}

fn native_event_method(_ctx: &mut JsContext, kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    if let Value::Object(o) = &this {
        match kind {
            0 => o.lock().set("defaultPrevented", Value::Boolean(true)),
            1 => o.lock().set("__stop", Value::Boolean(true)),
            _ => {
                o.lock().set("__stop", Value::Boolean(true));
                o.lock().set("__stop_immediate", Value::Boolean(true));
            }
        }
    }
    Ok(Value::Undefined)
}

fn event_flag(event: &Value, key: &str) -> bool {
    match event {
        Value::Object(o) => matches!(o.lock().get(key), Value::Boolean(true)),
        _ => false,
    }
}

// ---- native constructors ----

/// Constructors (kind per install_web_globals). `this` is the
/// fresh instance on `new X()` (proto already linked by
/// construct_function) or the derived instance on `super(...)`;
/// plain calls get Undefined and create/return as JS does.
fn formdata_entries(this: &Value) -> Vec<Value> {
    match this {
        Value::Object(o) => match o.lock().get("__entries") {
            Value::Array(a) => a.lock().clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}
fn formdata_store(this: &Value, entries: Vec<Value>) {
    if let Value::Object(o) = this {
        o.lock().set("__entries", make_array(entries));
    }
}
fn entry_kv(v: &Value) -> (String, Value) {
    match v {
        Value::Array(a) => {
            let a = a.lock();
            (a.first().map(|x| x.to_string()).unwrap_or_default(),
             a.get(1).cloned().unwrap_or(Value::Undefined))
        }
        _ => (String::new(), Value::Undefined),
    }
}
fn native_formdata_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let name = arg_str(&args, 0);
    let mut entries = formdata_entries(&this);
    Ok(match kind {
        0 => { entries.push(make_array(vec![Value::String(name),
            args.get(1).cloned().unwrap_or(Value::Undefined)]));
            formdata_store(&this, entries); Value::Undefined }
        1 => { entries.retain(|e| entry_kv(e).0 != name);
            entries.push(make_array(vec![Value::String(name),
                args.get(1).cloned().unwrap_or(Value::Undefined)]));
            formdata_store(&this, entries); Value::Undefined }
        2 => entries.iter().find(|e| entry_kv(e).0 == name)
            .map(|e| entry_kv(e).1).unwrap_or(Value::Null),
        3 => make_array(entries.iter().filter(|e| entry_kv(e).0 == name)
            .map(|e| entry_kv(e).1).collect()),
        4 => Value::Boolean(entries.iter().any(|e| entry_kv(e).0 == name)),
        5 => { entries.retain(|e| entry_kv(e).0 != name);
            formdata_store(&this, entries); Value::Undefined }
        6 => make_iterator(entries),
        7 => make_iterator(entries.iter().map(|e| Value::String(entry_kv(e).0)).collect()),
        8 => make_iterator(entries.iter().map(|e| entry_kv(e).1).collect()),
        9 => {
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            for e in &entries {
                let (k, v) = entry_kv(e);
                ctx.call_value(&f, this.clone(), vec![v, Value::String(k), this.clone()])?;
            }
            Value::Undefined
        }
        _ => Value::Undefined,
    })
}
fn native_websocket_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let state = match &this {
        Value::Object(o) => o.lock().get("readyState").to_number(),
        _ => 3.0,
    };
    match kind {
        0 => {
            // send()
            if state == 0.0 {
                return Err(ctx.dom_exception("InvalidStateError",
                    String::from("Still in CONNECTING state")));
            }
            if state != 1.0 {
                // CLOSING/CLOSED: data is silently discarded
                // (bufferedAmount would grow; we report 0).
                return Ok(Value::Undefined);
            }
            let data = args.first().cloned().unwrap_or(Value::Undefined);
            let result = match &data {
                Value::String(text) => {
                    let text = text.clone();
                    match ctx.ws_entry_mut(&this) {
                        Some(e) => match e.stream.as_mut() {
                            Some(st) => st.send_text(&text),
                            None => Err(()),
                        },
                        None => Err(()),
                    }
                }
                Value::Object(o) => {
                    let (typed, bytes) = {
                        let b = o.lock();
                        (b.typed.clone(), b.bytes.clone())
                    };
                    let payload: Vec<u8> = if let Some(t) = typed {
                        let size = typed_elem_size(t.elem);
                        let buf = t.buffer.lock();
                        let start = t.byte_offset.min(buf.len());
                        let end = (t.byte_offset + t.length * size).min(buf.len());
                        buf[start..end].to_vec()
                    } else if let Some(b) = bytes {
                        b.lock().clone()
                    } else {
                        data.to_string().into_bytes()
                    };
                    match ctx.ws_entry_mut(&this) {
                        Some(e) => match e.stream.as_mut() {
                            Some(st) => st.send_binary(&payload),
                            None => Err(()),
                        },
                        None => Err(()),
                    }
                }
                other => {
                    let text = other.to_string();
                    match ctx.ws_entry_mut(&this) {
                        Some(e) => match e.stream.as_mut() {
                            Some(st) => st.send_text(&text),
                            None => Err(()),
                        },
                        None => Err(()),
                    }
                }
            };
            if result.is_err() {
                // Transport died on send: fail the socket.
                if let Some(i) = ctx.websockets.iter()
                    .position(|e| values_same_object(&e.obj, &this)) {
                    ctx.finish_websocket(i, 1006, "", false, true);
                }
            }
            Ok(Value::Undefined)
        }
        _ => {
            // close(code?, reason?)
            if state >= 2.0 {
                return Ok(Value::Undefined);
            }
            let code = match args.first() {
                Some(v) if !matches!(v, Value::Undefined) => {
                    let c = v.to_number() as i64;
                    if c != 1000 && !(3000..=4999).contains(&c) {
                        return Err(ctx.dom_exception("InvalidAccessError",
                            String::from("The code must be either 1000, or between 3000 and 4999")));
                    }
                    c as u16
                }
                _ => 1005,
            };
            let reason = arg_str(&args, 1);
            if reason.len() > 123 {
                return Err(ctx.dom_exception("SyntaxError",
                    String::from("The message must not be greater than 123 bytes")));
            }
            if let Value::Object(o) = &this {
                o.lock().set("readyState", Value::Number(2.0));
            }
            match ctx.ws_entry_mut(&this) {
                Some(e) => {
                    e.sent_close = Some((code, reason.clone()));
                    if let Some(st) = e.stream.as_mut() {
                        st.close(code, &reason);
                    }
                }
                None => {
                    // No transport (connect failed already queued):
                    // the __ws_fail microtask will finish it.
                }
            }
            Ok(Value::Undefined)
        }
    }
}
/// Legacy DOMException code for a name (0 when none assigned).
fn dom_exception_code(name: &str) -> u32 {
    match name {
        "IndexSizeError" => 1,
        "HierarchyRequestError" => 3,
        "WrongDocumentError" => 4,
        "InvalidCharacterError" => 5,
        "NoModificationAllowedError" => 7,
        "NotFoundError" => 8,
        "NotSupportedError" => 9,
        "InUseAttributeError" => 10,
        "InvalidStateError" => 11,
        "SyntaxError" => 12,
        "InvalidModificationError" => 13,
        "NamespaceError" => 14,
        "InvalidAccessError" => 15,
        "TypeMismatchError" => 17,
        "SecurityError" => 18,
        "NetworkError" => 19,
        "AbortError" => 20,
        "URLMismatchError" => 21,
        "QuotaExceededError" => 22,
        "TimeoutError" => 23,
        "InvalidNodeTypeError" => 24,
        "DataCloneError" => 25,
        _ => 0,
    }
}

fn native_ctor(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let instance = |ctx: &mut JsContext, name: &str| -> Value {
        match &this {
            Value::Object(_) => this.clone(),
            _ => {
                let o = Arc::new(Mutex::new(JsObject::new()));
                o.lock().ctor = Some(String::from(name));
                if let Value::Function(f) = ctx.get(name) {
                    o.lock().proto = Some(f.prototype.clone());
                }
                Value::Object(o)
            }
        }
    };
    match kind {
        0..=8 => {
            let names = ["Error", "TypeError", "RangeError", "SyntaxError",
                "ReferenceError", "EvalError", "URIError", "AggregateError",
                "DOMException"];
            let name = names[kind as usize];
            let message = if kind == 7 {
                arg_str(&args, 1)
            } else {
                args.first().map(|v| v.to_string()).unwrap_or_default()
            };
            let obj = instance(ctx, name);
            if let Value::Object(o) = &obj {
                let mut borrowed = o.lock();
                borrowed.set("message", Value::String(message));
                if kind == 8 {
                    if let Some(n) = args.get(1) {
                        borrowed.set("name", Value::String(n.to_string()));
                    }
                    let ename = borrowed.get("name").to_string();
                    let ename = if ename.is_empty() || ename == "undefined" {
                        String::from("Error")
                    } else { ename };
                    borrowed.set("code",
                        Value::Number(dom_exception_code(&ename) as f64));
                }
                if let Some(c) = ctx.global.get(name) {
                    borrowed.set("constructor", c);
                }
                if kind == 7 {
                    borrowed.set("errors", args.first().cloned().unwrap_or(make_array(vec![])));
                }
                if !borrowed.properties.contains_key("name") {
                    borrowed.set("name", Value::String(String::from(name)));
                }
                let msg = borrowed.get("message").to_string();
                borrowed.set("stack", Value::String(alloc::format!("{}: {}", name, msg)));
                if borrowed.ctor.is_none() {
                    borrowed.ctor = Some(String::from(name));
                }
            }
            Ok(obj)
        }
        10 => {
            if !matches!(this, Value::Object(_)) {
                return Ok(Value::String(date_to_string(now_ms())));
            }
            let ms = match args.len() {
                0 => now_ms(),
                1 => match &args[0] {
                    Value::Number(n) => *n,
                    Value::Object(o) => o.lock().date_ms.unwrap_or(f64::NAN),
                    other => parse_date_str(&other.to_string()),
                },
                _ => {
                    let mut year = arg_num(&args, 0, 1970.0) as i64;
                    if (0..=99).contains(&year) {
                        year += 1900;
                    }
                    ms_from_civil(year,
                        arg_num(&args, 1, 0.0) as i64,
                        arg_num(&args, 2, 1.0) as i64,
                        arg_num(&args, 3, 0.0) as i64,
                        arg_num(&args, 4, 0.0) as i64,
                        arg_num(&args, 5, 0.0) as i64,
                        arg_num(&args, 6, 0.0) as i64)
                }
            };
            if let Value::Object(o) = &this {
                o.lock().date_ms = Some(ms);
                o.lock().ctor = Some(String::from("Date"));
            }
            Ok(this)
        }
        20 | 21 => {
            let obj = instance(ctx, if kind == 20 { "Blob" } else { "File" });
            let mut bytes = Vec::new();
            if let Some(Value::Array(parts)) = args.first() {
                for part in parts.lock().clone() {
                    bytes.extend(bytes_of_value(ctx, &part));
                }
            }
            let opts = args.get(if kind == 21 { 2 } else { 1 })
                .cloned().unwrap_or(Value::Undefined);
            let mime = ctx.get_member(&opts, "type").map(|v| v.to_string()).unwrap_or_default();
            if let Value::Object(o) = &obj {
                let size = bytes.len();
                let mut borrowed = o.lock();
                borrowed.bytes = Some(Arc::new(Mutex::new(bytes)));
                borrowed.set("size", Value::Number(size as f64));
                borrowed.set("type", Value::String(mime));
                if kind == 21 {
                    borrowed.set("name", Value::String(arg_str(&args, 1)));
                    borrowed.set("lastModified", Value::Number(now_ms()));
                }
            }
            Ok(obj)
        }
        22 => {
            let obj = instance(ctx, "FileReader");
            if let Value::Object(o) = &obj {
                let mut borrowed = o.lock();
                borrowed.set("readyState", Value::Number(0.0));
                borrowed.set("result", Value::Null);
                borrowed.set("error", Value::Null);
                borrowed.set("readAsText", native_fn("readAsText", 0, native_filereader_method));
                borrowed.set("readAsDataURL", native_fn("readAsDataURL", 1, native_filereader_method));
                borrowed.set("readAsArrayBuffer", native_fn("readAsArrayBuffer", 2, native_filereader_method));
                borrowed.set("readAsBinaryString", native_fn("readAsBinaryString", 3, native_filereader_method));
                borrowed.set("abort", native_fn("abort", 4, native_filereader_method));
                borrowed.set("addEventListener", native_fn("addEventListener", 12, native_dom_method));
                borrowed.set("removeEventListener", native_fn("removeEventListener", 13, native_dom_method));
            }
            Ok(obj)
        }
        23 => {
            let obj = instance(ctx, "DOMParser");
            if let Value::Object(o) = &obj {
                o.lock().set("parseFromString", native_fn("parseFromString", 0, native_parser_method));
            }
            Ok(obj)
        }
        24 => {
            let obj = instance(ctx, "XMLSerializer");
            if let Value::Object(o) = &obj {
                o.lock().set("serializeToString", native_fn("serializeToString", 0, native_serializer_method));
            }
            Ok(obj)
        }
        25 => {
            // Image(width?, height?): a detached <img>.
            let elem = html::Element::new("img");
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            let wrapper = ctx.element_wrapper(&alloc::format!("d{}", id));
            if let Some(w) = args.first() {
                ctx.set_member(&wrapper, "width", w.clone())?;
            }
            if let Some(h) = args.get(1) {
                ctx.set_member(&wrapper, "height", h.clone())?;
            }
            Ok(wrapper)
        }
        26..=29 => {
            let names = ["Event", "CustomEvent", "MouseEvent", "KeyboardEvent"];
            let name = names[(kind - 26) as usize];
            let type_ = arg_str(&args, 0);
            let opts = args.get(1).cloned().unwrap_or(Value::Undefined);
            let mut init = EventInit::new(&type_);
            init.bubbles = ctx.get_member(&opts, "bubbles").map(|v| v.is_truthy()).unwrap_or(false);
            init.cancelable = ctx.get_member(&opts, "cancelable").map(|v| v.is_truthy()).unwrap_or(false);
            init.client_x = ctx.get_member(&opts, "clientX").map(|v| v.to_number()).unwrap_or(0.0);
            init.client_y = ctx.get_member(&opts, "clientY").map(|v| v.to_number()).unwrap_or(0.0);
            init.button = ctx.get_member(&opts, "button").map(|v| v.to_number() as i64).unwrap_or(0);
            init.key = ctx.get_member(&opts, "key").map(|v| v.to_string()).unwrap_or_default();
            init.code = ctx.get_member(&opts, "code").map(|v| v.to_string()).unwrap_or_default();
            init.ctrl = ctx.get_member(&opts, "ctrlKey").map(|v| v.is_truthy()).unwrap_or(false);
            init.alt = ctx.get_member(&opts, "altKey").map(|v| v.is_truthy()).unwrap_or(false);
            init.shift = ctx.get_member(&opts, "shiftKey").map(|v| v.is_truthy()).unwrap_or(false);
            init.meta = ctx.get_member(&opts, "metaKey").map(|v| v.is_truthy()).unwrap_or(false);
            let event = ctx.make_event_init(&init, Value::Null);
            if let Value::Object(o) = &event {
                o.lock().ctor = Some(String::from(name));
                o.lock().set("isTrusted", Value::Boolean(false));
                if kind == 27 {
                    let detail = ctx.get_member(&opts, "detail").unwrap_or(Value::Null);
                    o.lock().set("detail", detail);
                }
            }
            Ok(event)
        }
        40 => {
            let obj = instance(ctx, "ArrayBuffer");
            let len = arg_num(&args, 0, 0.0);
            let len = if len.is_nan() || len < 0.0 { 0 } else { (len as usize).min(256 * 1024 * 1024) };
            if let Value::Object(o) = &obj {
                o.lock().bytes = Some(Arc::new(Mutex::new(vec![0u8; len])));
            }
            Ok(obj)
        }
        41 => {
            let obj = instance(ctx, "DataView");
            let buffer = match args.first() {
                Some(Value::Object(o)) => {
                    let borrowed = o.lock();
                    if let Some(b) = &borrowed.bytes {
                        b.clone()
                    } else if let Some(t) = &borrowed.typed {
                        t.buffer.clone()
                    } else {
                        Arc::new(Mutex::new(Vec::new()))
                    }
                }
                _ => Arc::new(Mutex::new(Vec::new())),
            };
            let total = buffer.lock().len();
            let offset = arg_num(&args, 1, 0.0);
            if offset < 0.0 || offset as usize > total {
                return Err(ctx.throw_error("RangeError",
                    String::from("Start offset is outside the bounds of the buffer")));
            }
            let offset = offset as usize;
            let length = match args.get(2) {
                Some(v) => {
                    let l = v.to_number();
                    if l < 0.0 || offset + l as usize > total {
                        return Err(ctx.throw_error("RangeError",
                            String::from("Invalid DataView length")));
                    }
                    l as usize
                }
                None => total - offset,
            };
            if let Value::Object(o) = &obj {
                o.lock().typed = Some(TypedData {
                    elem: 255, buffer, byte_offset: offset, length,
                });
            }
            Ok(obj)
        }
        50..=60 => {
            let elem = (kind - 50) as u8;
            let size = typed_elem_size(elem);
            let (buffer, byte_offset, length) = match args.first() {
                None | Some(Value::Undefined) => {
                    (Arc::new(Mutex::new(Vec::new())), 0, 0)
                }
                Some(Value::Number(n)) => {
                    let len = if n.is_nan() || *n < 0.0 { 0 } else { (*n as usize).min(64 * 1024 * 1024) };
                    (Arc::new(Mutex::new(vec![0u8; len * size])), 0, len)
                }
                Some(Value::Array(items)) => {
                    let items = items.lock().clone();
                    let buffer = Arc::new(Mutex::new(vec![0u8; items.len() * size]));
                    let t = TypedData { elem, buffer: buffer.clone(), byte_offset: 0, length: items.len() };
                    for (i, v) in items.iter().enumerate() {
                        typed_set(&t, i, v.to_number());
                    }
                    (buffer, 0, items.len())
                }
                Some(Value::Object(o)) => {
                    let (src_typed, src_bytes) = {
                        let borrowed = o.lock();
                        (borrowed.typed.clone(), borrowed.bytes.clone())
                    };
                    if let Some(t) = src_typed {
                        let buffer = Arc::new(Mutex::new(vec![0u8; t.length * size]));
                        let dst = TypedData { elem, buffer: buffer.clone(), byte_offset: 0, length: t.length };
                        for i in 0..t.length {
                            typed_set(&dst, i, typed_get(&t, i));
                        }
                        (buffer, 0, t.length)
                    } else if let Some(b) = src_bytes {
                        let total = b.lock().len();
                        let offset_f = arg_num(&args, 1, 0.0);
                        if offset_f < 0.0 || offset_f as usize > total
                            || (offset_f as usize) % size != 0 {
                            return Err(ctx.throw_error("RangeError",
                                String::from("Start offset is outside the bounds of the buffer")));
                        }
                        let offset = offset_f as usize;
                        let length = match args.get(2) {
                            Some(v) => {
                                let l = v.to_number();
                                if l < 0.0 || offset + l as usize * size > total {
                                    return Err(ctx.throw_error("RangeError",
                                        String::from("Invalid typed array length")));
                                }
                                l as usize
                            }
                            None => {
                                if (total - offset) % size != 0 {
                                    return Err(ctx.throw_error("RangeError",
                                        String::from("Byte length of buffer is not a multiple of element size")));
                                }
                                (total - offset) / size
                            }
                        };
                        (b, offset, length)
                    } else {
                        let items = ctx.iterable_values(&args[0]);
                        let buffer = Arc::new(Mutex::new(vec![0u8; items.len() * size]));
                        let t = TypedData { elem, buffer: buffer.clone(), byte_offset: 0, length: items.len() };
                        for (i, v) in items.iter().enumerate() {
                            typed_set(&t, i, v.to_number());
                        }
                        (buffer, 0, items.len())
                    }
                }
                Some(other) => {
                    let items = ctx.iterable_values(other);
                    let buffer = Arc::new(Mutex::new(vec![0u8; items.len() * size]));
                    let t = TypedData { elem, buffer: buffer.clone(), byte_offset: 0, length: items.len() };
                    for (i, v) in items.iter().enumerate() {
                        typed_set(&t, i, v.to_number());
                    }
                    (buffer, 0, items.len())
                }
            };
            let obj = instance(ctx, typed_elem_name(elem));
            if let Value::Object(o) = &obj {
                o.lock().typed = Some(TypedData { elem, buffer, byte_offset, length });
            }
            Ok(obj)
        }
        67 | 68 => {
            let name = if kind == 67 { "CompressionStream" } else { "DecompressionStream" };
            let format = arg_str(&args, 0);
            if !matches!(format.as_str(), "deflate-raw" | "deflate" | "gzip") {
                return Err(ctx.throw_error("TypeError", alloc::format!("Unsupported compression format '{}'", format)));
            }
            let obj = instance(ctx, name);
            if let Value::Object(o) = &obj {
                let mut borrowed = o.lock();
                borrowed.set("__format", Value::String(format));
                borrowed.set("__decompress", Value::Boolean(kind == 68));
                borrowed.set("readable", make_stream(Vec::new()));
                borrowed.set("writable", make_object(vec![
                    (String::from("getWriter"), native_fn("getWriter", 0, native_noop)),
                ]));
            }
            Ok(obj)
        }
        62 => {
            let obj = instance(ctx, "Response");
            let bytes = match args.first() {
                None | Some(Value::Null) | Some(Value::Undefined) => Vec::new(),
                Some(v) => bytes_of_value(ctx, v),
            };
            let init = args.get(1).cloned().unwrap_or(Value::Undefined);
            let status = ctx.get_member(&init, "status")
                .map(|v| v.to_number()).unwrap_or(200.0);
            if let Value::Object(o) = &obj {
                let mut borrowed = o.lock();
                borrowed.bytes = Some(Arc::new(Mutex::new(bytes)));
                borrowed.set("status", Value::Number(status));
                borrowed.set("ok", Value::Boolean((200.0..300.0).contains(&status)));
                borrowed.set("statusText", Value::String(
                    ctx.get_member(&init, "statusText").map(|v| v.to_string()).unwrap_or_default()));
                borrowed.set("url", Value::String(String::new()));
                borrowed.set("headers", make_headers_object(BTreeMap::new()));
                let body_bytes = borrowed.bytes.as_ref().unwrap().lock().clone();
                borrowed.set("body", make_stream(body_bytes));
                borrowed.set("text", native_fn("text", 0, native_response_method));
                borrowed.set("json", native_fn("json", 1, native_response_method));
                borrowed.set("arrayBuffer", native_fn("arrayBuffer", 2, native_response_method));
                borrowed.set("blob", native_fn("blob", 3, native_response_method));
                borrowed.set("clone", native_fn("clone", 4, native_response_method));
            }
            Ok(obj)
        }
        63 => {
            let mut map = BTreeMap::new();
            if let Some(Value::Object(o)) = args.first() {
                for (k, v) in o.lock().properties.clone() {
                    map.insert(k.to_ascii_lowercase(), v.to_string());
                }
            }
            Ok(make_headers_object(map))
        }
        64 => Ok(make_stream(Vec::new())),
        65 => Ok(make_object(vec![
            (String::from("getWriter"), native_fn("getWriter", 0, native_noop)),
            (String::from("abort"), native_fn("abort", 0, native_promise_noop)),
            (String::from("close"), native_fn("close", 0, native_promise_noop)),
        ])),
        66 => Ok(make_object(vec![
            (String::from("readable"), make_stream(Vec::new())),
            (String::from("writable"), make_object(vec![
                (String::from("getWriter"), native_fn("getWriter", 0, native_noop)),
            ])),
        ])),
        200 => Err(ctx.throw_error("TypeError",
            String::from("Illegal constructor"))),
        201 => {
            // new Document(): detached empty document backed by
            // a #document detached element.
            let elem = html::Element::new("#document");
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            let v = ctx.element_wrapper(&alloc::format!("d{}", id));
            if let Value::Object(o) = &v {
                o.lock().ctor = Some(String::from("Document"));
            }
            Ok(v)
        }
        202 | 203 => {
            // new Text(data) / new Comment(data)
            let tag = if kind == 202 { "#text" } else { "#comment" };
            let mut elem = html::Element::new(tag);
            elem.children.push(html::Node::Text(arg_str(&args, 0)));
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
        204 => {
            // new DocumentFragment()
            let elem = html::Element::new("#document-fragment");
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
        70 => Ok(make_audio_context(ctx)),
        71 | 72 => {
            let names = ["IntersectionObserver", "ResizeObserver"];
            let obj = instance(ctx, names[(kind - 71) as usize]);
            if let Value::Object(o) = &obj {
                let mut borrowed = o.lock();
                borrowed.set("observe", native_fn("observe", 0, native_noop));
                borrowed.set("unobserve", native_fn("unobserve", 0, native_noop));
                borrowed.set("disconnect", native_fn("disconnect", 0, native_noop));
                borrowed.set("takeRecords", native_fn("takeRecords", 0, native_empty_array));
            }
            Ok(obj)
        }
        73 => {
            // MutationObserver(callback)
            let callback = args.first().cloned().unwrap_or(Value::Undefined);
            if !matches!(callback, Value::Function(_)) {
                return Err(ctx.throw_error("TypeError",
                    String::from("Failed to construct 'MutationObserver': parameter 1 is not of type 'Function'")));
            }
            let obj = instance(ctx, "MutationObserver");
            let id = ctx.next_observer_id;
            ctx.next_observer_id += 1;
            if let Value::Object(o) = &obj {
                let mut borrowed = o.lock();
                borrowed.set("__observer_id", Value::Number(id as f64));
                borrowed.set("observe", native_fn("observe", 0, native_mutation_observer_method));
                borrowed.set("disconnect", native_fn("disconnect", 1, native_mutation_observer_method));
                borrowed.set("takeRecords", native_fn("takeRecords", 2, native_mutation_observer_method));
            }
            ctx.mutation_observers.push(MutationObserverState {
                id,
                callback,
                observer_obj: obj.clone(),
                records: Vec::new(),
                registrations: Vec::new(),
                scheduled: false,
            });
            Ok(obj)
        }
        90 => {
            // Array(...) / new Array(...)
            if args.len() == 1 {
                if let Value::Number(n) = args[0] {
                    if n < 0.0 || n > 1_000_000.0 {
                        return Err(ctx.throw_error("RangeError", String::from("Invalid array length")));
                    }
                    return Ok(make_array(vec![Value::Undefined; n as usize]));
                }
            }
            Ok(make_array(args))
        }
        91 => {
            // Object(...) / new Object(...)
            match args.first() {
                Some(v @ (Value::Object(_) | Value::Array(_) | Value::Function(_))) => {
                    Ok(v.clone())
                }
                _ => Ok(make_object(vec![])),
            }
        }
        81 => {
            let obj = instance(ctx, "FormData");
            let mut entries: Vec<Value> = Vec::new();
            if let Some(form) = args.first() {
                if let Value::Object(o) = form {
                    if let Some(DomRef::Element(path)) = o.lock().dom.clone() {
                        entries = ctx.form_data_entries(&path);
                    }
                }
            }
            if let Value::Object(o) = &obj {
                let mut b = o.lock();
                b.set("__entries", make_array(entries));
                for (name, kind) in [("append",0),("set",1),("get",2),("getAll",3),
                    ("has",4),("delete",5),("entries",6),("keys",7),("values",8),
                    ("forEach",9)] {
                    b.set(name, native_fn(name, kind, native_formdata_method));
                }
            }
            Ok(obj)
        }
        82 => {
            // WebSocket(url, protocols?) — real transport
            // (net::http::websocket). Connect is blocking like
            // fetch/XHR in this engine; open/error/close events
            // are delivered async (microtask / timer pump).
            let raw_url = arg_str(&args, 0);
            // Resolve relative to the page, ws/wss only, no fragment.
            let url = if raw_url.contains("://") {
                raw_url.clone()
            } else if ctx.base_url.starts_with("http") {
                let resolved = crate::browser::resolve_url(&ctx.base_url, &raw_url);
                if let Some(rest) = resolved.strip_prefix("https://") {
                    alloc::format!("wss://{}", rest)
                } else if let Some(rest) = resolved.strip_prefix("http://") {
                    alloc::format!("ws://{}", rest)
                } else {
                    resolved
                }
            } else {
                raw_url.clone()
            };
            let scheme_ok = url.starts_with("ws://") || url.starts_with("wss://");
            if !scheme_ok || url.contains('#') || raw_url.is_empty() {
                return Err(ctx.dom_exception("SyntaxError",
                    String::from("Failed to construct 'WebSocket': The URL is invalid")));
            }
            let mut protocols: Vec<String> = Vec::new();
            match args.get(1) {
                Some(Value::String(p)) => protocols.push(p.clone()),
                Some(Value::Array(items)) => {
                    for it in items.lock().iter() {
                        protocols.push(it.to_string());
                    }
                }
                _ => {}
            }
            // Duplicate / invalid protocol tokens are a SyntaxError.
            {
                let mut seen: Vec<&String> = Vec::new();
                for p in &protocols {
                    if p.is_empty()
                        || !p.bytes().all(|b| b.is_ascii_graphic()
                            && !matches!(b, b'(' | b')' | b'<' | b'>' | b'@' | b',' | b';' | b':' | 92 | 34 | b'/' | b'[' | b']' | b'?' | b'=' | b'{' | b'}'))
                        || seen.contains(&p)
                    {
                        return Err(ctx.dom_exception("SyntaxError",
                            String::from("Failed to construct 'WebSocket': The subprotocol is invalid")));
                    }
                    seen.push(p);
                }
            }
            let obj = instance(ctx, "WebSocket");
            if let Value::Object(o) = &obj {
                let mut b = o.lock();
                b.set("url", Value::String(url.clone()));
                b.set("readyState", Value::Number(0.0));
                b.set("bufferedAmount", Value::Number(0.0));
                b.set("extensions", Value::String(String::new()));
                b.set("protocol", Value::String(String::new()));
                b.set("binaryType", Value::String(String::from("blob")));
                b.set("CONNECTING", Value::Number(0.0));
                b.set("OPEN", Value::Number(1.0));
                b.set("CLOSING", Value::Number(2.0));
                b.set("CLOSED", Value::Number(3.0));
                b.set("send", native_fn("send", 0, native_websocket_method));
                b.set("close", native_fn("close", 1, native_websocket_method));
                b.set("addEventListener", native_fn("addEventListener", 12, native_dom_method));
                b.set("removeEventListener", native_fn("removeEventListener", 13, native_dom_method));
                b.set("dispatchEvent", native_fn("dispatchEvent", 60, native_dom_method));
            }
            let origin = if ctx.base_url.is_empty() {
                None
            } else {
                Some(origin_of(&ctx.base_url))
            };
            // Bring the network up first, like fetch/XHR.
            if !crate::net::get_config().is_configured() {
                let _ = crate::net::dhcp::start_dhcp();
            }
            match crate::net::http::websocket::WsStream::connect(
                &url, &protocols, origin.as_deref()) {
                Ok(stream) => {
                    if let Value::Object(o) = &obj {
                        o.lock().set("protocol",
                            Value::String(stream.protocol.clone()));
                    }
                    ctx.websockets.push(WsEntry {
                        obj: obj.clone(),
                        stream: Some(stream),
                        opened: true,
                        sent_close: None,
                    });
                    ctx.microtasks.push_back(Microtask::XhrEvent {
                        obj: obj.clone(), event: String::from("__ws_open"),
                    });
                }
                Err(_) => {
                    // Refused / unreachable / bad handshake: error
                    // then close 1006, async, as before.
                    ctx.microtasks.push_back(Microtask::XhrEvent {
                        obj: obj.clone(), event: String::from("__ws_fail"),
                    });
                }
            }
            Ok(obj)
        }
        83 => {
            let type_ = arg_str(&args, 0);
            let opts = args.get(1).cloned().unwrap_or(Value::Undefined);
            let event = ctx.make_event(&type_, Value::Null);
            if let Value::Object(o) = &event {
                o.lock().ctor = Some(String::from("MessageEvent"));
                o.lock().set("isTrusted", Value::Boolean(false));
                o.lock().set("data",
                    ctx.get_member(&opts, "data").unwrap_or(Value::Null));
                o.lock().set("origin",
                    Value::String(ctx.get_member(&opts, "origin")
                        .map(|v| v.to_string()).unwrap_or_default()));
                o.lock().set("source",
                    ctx.get_member(&opts, "source").unwrap_or(Value::Null));
                o.lock().set("ports", make_array(vec![]));
            }
            Ok(event)
        }
        80 => Err(ctx.throw_error("TypeError", String::from("URL constructor requires 'new'"))),
        _ => Ok(Value::Undefined),
    }
}

fn native_empty_array(_ctx: &mut JsContext, _kind: u32, _this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    Ok(make_array(vec![]))
}

fn make_audio_param(value: f64) -> Value {
    make_object(vec![
        (String::from("value"), Value::Number(value)),
        (String::from("setValueAtTime"), native_fn("setValueAtTime", 0, native_audio_node)),
        (String::from("linearRampToValueAtTime"), native_fn("linearRampToValueAtTime", 0, native_audio_node)),
        (String::from("exponentialRampToValueAtTime"), native_fn("exponentialRampToValueAtTime", 0, native_audio_node)),
        (String::from("setTargetAtTime"), native_fn("setTargetAtTime", 0, native_audio_node)),
        (String::from("cancelScheduledValues"), native_fn("cancelScheduledValues", 0, native_audio_node)),
    ])
}

fn make_audio_node() -> Value {
    make_object(vec![
        (String::from("connect"), native_fn("connect", 1, native_audio_node)),
        (String::from("disconnect"), native_fn("disconnect", 0, native_audio_node)),
        (String::from("start"), native_fn("start", 0, native_audio_node)),
        (String::from("stop"), native_fn("stop", 0, native_audio_node)),
        (String::from("frequency"), make_audio_param(440.0)),
        (String::from("detune"), make_audio_param(0.0)),
        (String::from("gain"), make_audio_param(1.0)),
        (String::from("Q"), make_audio_param(1.0)),
        (String::from("type"), Value::String(String::from("sine"))),
        (String::from("buffer"), Value::Null),
        (String::from("loop"), Value::Boolean(false)),
        (String::from("playbackRate"), make_audio_param(1.0)),
    ])
}

/// Audio node method: kind 1 (connect) returns its argument so
/// chains work; everything else is a no-op returning this.
fn native_audio_node(_ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    if kind == 1 {
        return Ok(args.first().cloned().unwrap_or(this));
    }
    if let (Value::Object(o), Some(v)) = (&this, args.first()) {
        if matches!(v, Value::Number(_)) {
            o.lock().set("value", v.clone());
        }
    }
    Ok(this)
}

fn native_audio_context_method(ctx: &mut JsContext, kind: u32, _this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => Ok(make_audio_node()),
        1 => Ok(make_object(vec![
            (String::from("duration"), Value::Number(0.0)),
            (String::from("length"), Value::Number(0.0)),
            (String::from("sampleRate"), Value::Number(44100.0)),
            (String::from("numberOfChannels"), Value::Number(1.0)),
            (String::from("getChannelData"), native_fn("getChannelData", 0, native_audio_buffer_data)),
        ])),
        2 => {
            let (p, inner) = ctx.new_promise();
            ctx.settle_promise(&inner, PromiseState::Fulfilled, make_object(vec![
                (String::from("duration"), Value::Number(0.0)),
                (String::from("getChannelData"), native_fn("getChannelData", 0, native_audio_buffer_data)),
            ]));
            Ok(p)
        }
        _ => Ok(Value::Undefined),
    }
}

fn native_audio_buffer_data(_ctx: &mut JsContext, _kind: u32, _this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    Ok(make_typed(8, Arc::new(Mutex::new(Vec::new())), 0, 0))
}

fn make_audio_context(_ctx: &mut JsContext) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    o.lock().ctor = Some(String::from("AudioContext"));
    {
        let mut borrowed = o.lock();
        borrowed.set("currentTime", Value::Number(0.0));
        borrowed.set("sampleRate", Value::Number(44100.0));
        borrowed.set("state", Value::String(String::from("running")));
        borrowed.set("destination", make_audio_node());
        for name in ["createOscillator", "createGain", "createBufferSource",
            "createBiquadFilter", "createAnalyser", "createDelay",
            "createDynamicsCompressor", "createStereoPanner", "createPanner",
            "createWaveShaper", "createConvolver", "createChannelSplitter",
            "createChannelMerger", "createMediaStreamSource",
            "createMediaElementSource", "createConstantSource",
            "createPeriodicWave", "createIIRFilter"] {
            borrowed.set(name, native_fn(name, 0, native_audio_context_method));
        }
        borrowed.set("createBuffer", native_fn("createBuffer", 1, native_audio_context_method));
        for name in ["resume", "suspend", "close", "decodeAudioData"] {
            borrowed.set(name, native_fn(name, 2, native_audio_context_method));
        }
    }
    Value::Object(o)
}

// ---- builtin object property synthesis ----

impl JsContext {
    /// Synthesized properties for Date / typed array / DataView /
    /// Blob / ArrayBuffer / Response / stream objects.
    fn builtin_object_get(&mut self, obj: &Value, prop: &str) -> Option<Value> {
        let o = match obj {
            Value::Object(o) => o.clone(),
            _ => return None,
        };
        let (typed, date_ms, bytes, ctor) = {
            let borrowed = o.lock();
            (borrowed.typed.clone(), borrowed.date_ms,
             borrowed.bytes.clone(), borrowed.ctor.clone())
        };
        if let Some(t) = typed {
            if t.elem == 255 {
                return Some(match prop {
                    "byteLength" => Value::Number(t.length as f64),
                    "byteOffset" => Value::Number(t.byte_offset as f64),
                    "buffer" => make_array_buffer_shared(t.buffer.clone()),
                    "getInt8" => native_fn(prop, 0, native_dataview_method),
                    "getUint8" => native_fn(prop, 1, native_dataview_method),
                    "getInt16" => native_fn(prop, 2, native_dataview_method),
                    "getUint16" => native_fn(prop, 3, native_dataview_method),
                    "getInt32" => native_fn(prop, 4, native_dataview_method),
                    "getUint32" => native_fn(prop, 5, native_dataview_method),
                    "getFloat32" => native_fn(prop, 6, native_dataview_method),
                    "getFloat64" => native_fn(prop, 7, native_dataview_method),
                    "getBigInt64" => native_fn(prop, 8, native_dataview_method),
                    "getBigUint64" => native_fn(prop, 9, native_dataview_method),
                    "setInt8" => native_fn(prop, 10, native_dataview_method),
                    "setUint8" => native_fn(prop, 11, native_dataview_method),
                    "setInt16" => native_fn(prop, 12, native_dataview_method),
                    "setUint16" => native_fn(prop, 13, native_dataview_method),
                    "setInt32" => native_fn(prop, 14, native_dataview_method),
                    "setUint32" => native_fn(prop, 15, native_dataview_method),
                    "setFloat32" => native_fn(prop, 16, native_dataview_method),
                    "setFloat64" => native_fn(prop, 17, native_dataview_method),
                    "setBigInt64" => native_fn(prop, 18, native_dataview_method),
                    "setBigUint64" => native_fn(prop, 19, native_dataview_method),
                    _ => return None,
                });
            }
            if let Ok(i) = prop.parse::<usize>() {
                if i < t.length {
                    return Some(Value::Number(typed_get(&t, i)));
                }
                return Some(Value::Undefined);
            }
            let size = typed_elem_size(t.elem);
            return Some(match prop {
                "length" => Value::Number(t.length as f64),
                "byteLength" => Value::Number((t.length * size) as f64),
                "byteOffset" => Value::Number(t.byte_offset as f64),
                "buffer" => make_array_buffer_shared(t.buffer.clone()),
                "BYTES_PER_ELEMENT" => Value::Number(size as f64),
                "set" => native_fn(prop, 0, native_typed_method),
                "subarray" => native_fn(prop, 1, native_typed_method),
                "slice" => native_fn(prop, 2, native_typed_method),
                "fill" => native_fn(prop, 3, native_typed_method),
                "indexOf" => native_fn(prop, 4, native_typed_method),
                "includes" => native_fn(prop, 5, native_typed_method),
                "join" => native_fn(prop, 6, native_typed_method),
                "forEach" => native_fn(prop, 7, native_typed_method),
                "map" => native_fn(prop, 8, native_typed_method),
                "filter" => native_fn(prop, 9, native_typed_method),
                "reduce" => native_fn(prop, 10, native_typed_method),
                "find" => native_fn(prop, 11, native_typed_method),
                "findIndex" => native_fn(prop, 12, native_typed_method),
                "every" => native_fn(prop, 13, native_typed_method),
                "some" => native_fn(prop, 14, native_typed_method),
                "reverse" => native_fn(prop, 15, native_typed_method),
                "sort" => native_fn(prop, 16, native_typed_method),
                "at" => native_fn(prop, 17, native_typed_method),
                "copyWithin" => native_fn(prop, 18, native_typed_method),
                "entries" => native_fn(prop, 19, native_typed_method),
                "keys" => native_fn(prop, 20, native_typed_method),
                "values" => native_fn(prop, 21, native_typed_method),
                "toString" | "toLocaleString" => native_fn(prop, 22, native_typed_method),
                _ => return None,
            });
        }
        if date_ms.is_some() {
            let kind = match prop {
                "getTime" | "valueOf" => 0,
                "toISOString" | "toJSON" => 1,
                "toString" => 2,
                "getFullYear" | "getUTCFullYear" => 3,
                "getMonth" | "getUTCMonth" => 4,
                "getDate" | "getUTCDate" => 5,
                "getDay" | "getUTCDay" => 6,
                "getHours" | "getUTCHours" => 7,
                "getMinutes" | "getUTCMinutes" => 8,
                "getSeconds" | "getUTCSeconds" => 9,
                "getMilliseconds" | "getUTCMilliseconds" => 10,
                "getTimezoneOffset" => 11,
                "toDateString" => 12,
                "toTimeString" => 13,
                "toLocaleString" | "toLocaleDateString" | "toLocaleTimeString" => 14,
                "setTime" => 20,
                "setFullYear" | "setUTCFullYear" => 21,
                "setMonth" | "setUTCMonth" => 22,
                "setDate" | "setUTCDate" => 23,
                "setHours" | "setUTCHours" => 24,
                "setMinutes" | "setUTCMinutes" => 25,
                "setSeconds" | "setUTCSeconds" => 26,
                "setMilliseconds" | "setUTCMilliseconds" => 27,
                _ => return None,
            };
            return Some(native_fn(prop, kind, native_date_method));
        }
        if let Some(bytes) = bytes {
            let len = bytes.lock().len();
            return Some(match (ctor.as_deref(), prop) {
                (Some("ArrayBuffer"), "byteLength") => Value::Number(len as f64),
                (Some("ArrayBuffer"), "slice") => native_fn(prop, 10, native_blob_method),
                (Some("ArrayBuffer"), "resizable") => Value::Boolean(false),
                (Some("Blob") | Some("File"), "slice") => native_fn(prop, 0, native_blob_method),
                (Some("Blob") | Some("File"), "text") => native_fn(prop, 1, native_blob_method),
                (Some("Blob") | Some("File"), "arrayBuffer") => native_fn(prop, 2, native_blob_method),
                (Some("Blob") | Some("File"), "stream") => native_fn(prop, 3, native_blob_method),
                (Some("Response"), "arrayBuffer") => native_fn(prop, 2, native_response_method),
                (Some("Response"), "blob") => native_fn(prop, 3, native_response_method),
                (Some("Response"), "clone") => native_fn(prop, 4, native_response_method),
                (Some("Response"), "body") => make_stream(bytes.lock().clone()),
                _ => return None,
            });
        }
        None
    }
}

fn make_array_buffer_shared(buffer: Arc<Mutex<Vec<u8>>>) -> Value {
    let o = Arc::new(Mutex::new(JsObject::new()));
    o.lock().bytes = Some(buffer);
    o.lock().ctor = Some(String::from("ArrayBuffer"));
    Value::Object(o)
}

fn typed_of(this: &Value) -> Option<TypedData> {
    match this {
        Value::Object(o) => o.lock().typed.clone(),
        _ => None,
    }
}

fn native_typed_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let Some(t) = typed_of(&this) else {
        return Ok(Value::Undefined);
    };
    let values = typed_values(&t);
    let v = match kind {
        0 => {
            let offset_f = arg_num(&args, 1, 0.0);
            if offset_f < 0.0 {
                return Err(ctx.throw_error("RangeError", String::from("Offset is out of bounds")));
            }
            let offset = offset_f as usize;
            let src = args.first().cloned().unwrap_or(Value::Undefined);
            let items: Vec<f64> = match &src {
                Value::Object(o) if o.lock().typed.is_some() => {
                    typed_values(&o.lock().typed.clone().unwrap())
                }
                _ => ctx.iterable_values(&src).iter().map(|v| v.to_number()).collect(),
            };
            if offset + items.len() > t.length {
                return Err(ctx.throw_error("RangeError", String::from("Offset is out of bounds")));
            }
            for (i, item) in items.iter().enumerate() {
                typed_set(&t, offset + i, *item);
            }
            Value::Undefined
        }
        1 => {
            let len = t.length as i64;
            let (a, b) = js_slice_range(len, arg_num(&args, 0, 0.0),
                args.get(1).map(|v| v.to_number()), false);
            let size = typed_elem_size(t.elem);
            make_typed(t.elem, t.buffer.clone(), t.byte_offset + a * size, b - a)
        }
        2 => {
            let len = t.length as i64;
            let (a, b) = js_slice_range(len, arg_num(&args, 0, 0.0),
                args.get(1).map(|v| v.to_number()), false);
            let size = typed_elem_size(t.elem);
            let buffer = Arc::new(Mutex::new(vec![0u8; (b - a) * size]));
            let dst = TypedData { elem: t.elem, buffer: buffer.clone(), byte_offset: 0, length: b - a };
            for i in a..b {
                typed_set(&dst, i - a, values[i]);
            }
            make_typed(t.elem, buffer, 0, b - a)
        }
        3 => {
            let len = t.length as i64;
            let (a, b) = js_slice_range(len, arg_num(&args, 1, 0.0),
                args.get(2).map(|v| v.to_number()), false);
            let value = arg_num(&args, 0, 0.0);
            for i in a..b {
                typed_set(&t, i, value);
            }
            this.clone()
        }
        4 => {
            let target = arg_num(&args, 0, f64::NAN);
            let from = arg_num(&args, 1, 0.0).max(0.0) as usize;
            let mut found = -1.0;
            for i in from..values.len() {
                if values[i] == target {
                    found = i as f64;
                    break;
                }
            }
            Value::Number(found)
        }
        5 => {
            let target = arg_num(&args, 0, f64::NAN);
            Value::Boolean(values.iter().any(|v| *v == target
                || (v.is_nan() && target.is_nan())))
        }
        6 => {
            let sep = args.first().map(|v| v.to_string()).unwrap_or_else(|| String::from(","));
            Value::String(values.iter().map(|v| fmt_number(*v)).collect::<Vec<_>>().join(&sep))
        }
        7 | 8 | 9 | 11 | 12 | 13 | 14 => {
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let mut out: Vec<f64> = Vec::new();
            let mut result = match kind {
                11 => Value::Undefined,
                12 => Value::Number(-1.0),
                13 => Value::Boolean(true),
                14 => Value::Boolean(false),
                _ => Value::Undefined,
            };
            for (i, item) in values.iter().enumerate() {
                let r = ctx.call_value(&f, Value::Undefined, vec![
                    Value::Number(*item), Value::Number(i as f64), this.clone()])?;
                match kind {
                    8 => out.push(r.to_number()),
                    9 => {
                        if r.is_truthy() {
                            out.push(*item);
                        }
                    }
                    11 | 12 => {
                        if r.is_truthy() {
                            result = if kind == 11 {
                                Value::Number(*item)
                            } else {
                                Value::Number(i as f64)
                            };
                            break;
                        }
                    }
                    13 => {
                        if !r.is_truthy() {
                            result = Value::Boolean(false);
                            break;
                        }
                    }
                    14 => {
                        if r.is_truthy() {
                            result = Value::Boolean(true);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            match kind {
                8 | 9 => {
                    let size = typed_elem_size(t.elem);
                    let buffer = Arc::new(Mutex::new(vec![0u8; out.len() * size]));
                    let dst = TypedData { elem: t.elem, buffer: buffer.clone(), byte_offset: 0, length: out.len() };
                    for (i, v) in out.iter().enumerate() {
                        typed_set(&dst, i, *v);
                    }
                    make_typed(t.elem, buffer, 0, out.len())
                }
                _ => result,
            }
        }
        10 => {
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let mut idx = 0usize;
            let mut acc = if args.len() >= 2 {
                args[1].clone()
            } else {
                if values.is_empty() {
                    return Err(ctx.throw_error("TypeError", String::from("Reduce of empty array with no initial value")));
                }
                idx = 1;
                Value::Number(values[0])
            };
            while idx < values.len() {
                acc = ctx.call_value(&f, Value::Undefined, vec![
                    acc, Value::Number(values[idx]),
                    Value::Number(idx as f64), this.clone()])?;
                idx += 1;
            }
            acc
        }
        15 => {
            for i in 0..values.len() {
                typed_set(&t, i, values[values.len() - 1 - i]);
            }
            this.clone()
        }
        16 => {
            let cmp = args.first().cloned().unwrap_or(Value::Undefined);
            let mut sorted = values.clone();
            if matches!(cmp, Value::Function(_)) {
                let mut err: Option<JsErr> = None;
                sorted.sort_by(|a, b| {
                    if err.is_some() {
                        return core::cmp::Ordering::Equal;
                    }
                    match ctx.call_value(&cmp, Value::Undefined, vec![
                        Value::Number(*a), Value::Number(*b)]) {
                        Ok(v) => {
                            let n = v.to_number();
                            if n < 0.0 { core::cmp::Ordering::Less }
                            else if n > 0.0 { core::cmp::Ordering::Greater }
                            else { core::cmp::Ordering::Equal }
                        }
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
                sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
            }
            for (i, v) in sorted.iter().enumerate() {
                typed_set(&t, i, *v);
            }
            this.clone()
        }
        17 => {
            let i = arg_num(&args, 0, 0.0);
            let len = values.len() as i64;
            let idx = if i < 0.0 { len + i as i64 } else { i as i64 };
            if idx >= 0 && (idx as usize) < values.len() {
                Value::Number(values[idx as usize])
            } else {
                Value::Undefined
            }
        }
        18 => {
            let len = t.length as i64;
            let (target, _) = js_slice_range(len, arg_num(&args, 0, 0.0), None, false);
            let (a, b) = js_slice_range(len, arg_num(&args, 1, 0.0),
                args.get(2).map(|v| v.to_number()), false);
            let count = (b - a).min(t.length - target);
            for i in 0..count {
                typed_set(&t, target + i, values[a + i]);
            }
            this.clone()
        }
        19 => make_iterator(values.iter().enumerate()
            .map(|(i, v)| make_array(vec![Value::Number(i as f64), Value::Number(*v)]))
            .collect()),
        20 => make_iterator((0..values.len()).map(|i| Value::Number(i as f64)).collect()),
        21 => make_iterator(values.iter().map(|v| Value::Number(*v)).collect()),
        22 => Value::String(values.iter().map(|v| fmt_number(*v)).collect::<Vec<_>>().join(",")),
        _ => Value::Undefined,
    };
    Ok(v)
}

fn native_dataview_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let Some(t) = typed_of(&this) else {
        return Ok(Value::Undefined);
    };
    // DataView kinds: Int8,Uint8,Int16,Uint16,Int32,Uint32,
    // Float32,Float64,BigInt64,BigUint64 (no Uint8Clamped).
    let elem = [0u8, 1, 3, 4, 5, 6, 7, 8, 9, 10][(kind % 10) as usize];
    let size = typed_elem_size(elem);
    let offset_f = arg_num(&args, 0, 0.0);
    if offset_f < 0.0 || offset_f as usize + size > t.length {
        return Err(ctx.throw_error("RangeError",
            String::from("Offset is outside the bounds of the DataView")));
    }
    let offset = offset_f as usize;
    let little = args.get(if kind < 10 { 1 } else { 2 })
        .map(|v| v.is_truthy()).unwrap_or(false);
    if kind < 10 {
        let buf = t.buffer.lock();
        let start = t.byte_offset + offset;
        if start + size > buf.len() {
            return Err(ctx.throw_error("RangeError", String::from("Offset is outside the bounds of the DataView")));
        }
        let mut bytes: Vec<u8> = buf[start..start + size].to_vec();
        if !little {
            bytes.reverse();
        }
        let view = TypedData {
            elem, buffer: Arc::new(Mutex::new(bytes)), byte_offset: 0, length: 1,
        };
        return Ok(Value::Number(typed_get(&view, 0)));
    }
    let value = arg_num(&args, 1, 0.0);
    let tmp = TypedData {
        elem, buffer: Arc::new(Mutex::new(vec![0u8; size])), byte_offset: 0, length: 1,
    };
    typed_set(&tmp, 0, value);
    let mut bytes = tmp.buffer.lock().clone();
    if !little {
        bytes.reverse();
    }
    let mut buf = t.buffer.lock();
    let start = t.byte_offset + offset;
    if start + size > buf.len() {
        return Err(ctx.throw_error("RangeError", String::from("Offset is outside the bounds of the DataView")));
    }
    buf[start..start + size].copy_from_slice(&bytes);
    Ok(Value::Undefined)
}

fn bytes_of_this(this: &Value) -> Vec<u8> {
    match this {
        Value::Object(o) => match &o.lock().bytes {
            Some(b) => b.lock().clone(),
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Blob methods (0 slice, 1 text, 2 arrayBuffer, 3 stream) and
/// ArrayBuffer.slice (10).
fn native_blob_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let bytes = bytes_of_this(&this);
    match kind {
        0 | 10 => {
            let len = bytes.len() as i64;
            let (a, b) = js_slice_range(len, arg_num(&args, 0, 0.0),
                args.get(1).map(|v| v.to_number()), false);
            if kind == 10 {
                Ok(make_array_buffer(bytes[a..b].to_vec()))
            } else {
                let mime = arg_str(&args, 2);
                Ok(make_blob(ctx, bytes[a..b].to_vec(), &mime))
            }
        }
        1 => {
            let (p, inner) = ctx.new_promise();
            ctx.settle_promise(&inner, PromiseState::Fulfilled,
                Value::String(String::from_utf8_lossy(&bytes).into_owned()));
            Ok(p)
        }
        2 => {
            let (p, inner) = ctx.new_promise();
            ctx.settle_promise(&inner, PromiseState::Fulfilled, make_array_buffer(bytes));
            Ok(p)
        }
        _ => Ok(make_stream(bytes)),
    }
}

/// Stream methods: 0 pipeThrough, 1 pipeTo, 2 getReader,
/// 3 tee, 4 cancel. Transforms apply eagerly.
fn native_stream_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let bytes = bytes_of_this(&this);
    match kind {
        0 => {
            let transform = args.first().cloned().unwrap_or(Value::Undefined);
            let (format, decompress) = match &transform {
                Value::Object(o) => {
                    let borrowed = o.lock();
                    (borrowed.get("__format").to_string(),
                     matches!(borrowed.get("__decompress"), Value::Boolean(true)))
                }
                _ => (String::new(), false),
            };
            if format.is_empty() {
                return Ok(make_stream(bytes));
            }
            match transform_bytes(&bytes, &format, decompress) {
                Ok(out) => Ok(make_stream(out)),
                Err(msg) => {
                    let stream = make_stream(Vec::new());
                    if let Value::Object(o) = &stream {
                        o.lock().set("__error", Value::String(msg));
                    }
                    Ok(stream)
                }
            }
        }
        1 => {
            let (p, inner) = ctx.new_promise();
            ctx.settle_promise(&inner, PromiseState::Fulfilled, Value::Undefined);
            Ok(p)
        }
        2 => {
            let chunk = make_typed(1,
                Arc::new(Mutex::new(bytes.clone())), 0, bytes.len());
            let reader = make_object(vec![
                (String::from("__chunk"), chunk),
                (String::from("__done"), Value::Boolean(false)),
                (String::from("read"), native_fn("read", 0, native_reader_method)),
                (String::from("releaseLock"), native_fn("releaseLock", 0, native_noop)),
                (String::from("cancel"), native_fn("cancel", 0, native_promise_noop)),
            ]);
            Ok(reader)
        }
        3 => Ok(make_array(vec![make_stream(bytes.clone()), make_stream(bytes)])),
        _ => {
            let (p, inner) = ctx.new_promise();
            ctx.settle_promise(&inner, PromiseState::Fulfilled, Value::Undefined);
            Ok(p)
        }
    }
}

fn native_reader_method(ctx: &mut JsContext, _kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    let (p, inner) = ctx.new_promise();
    let (chunk, done) = match &this {
        Value::Object(o) => {
            let mut borrowed = o.lock();
            let done = matches!(borrowed.get("__done"), Value::Boolean(true));
            borrowed.set("__done", Value::Boolean(true));
            (borrowed.get("__chunk"), done)
        }
        _ => (Value::Undefined, true),
    };
    let result = if done {
        make_object(vec![
            (String::from("done"), Value::Boolean(true)),
            (String::from("value"), Value::Undefined),
        ])
    } else {
        make_object(vec![
            (String::from("done"), Value::Boolean(false)),
            (String::from("value"), chunk),
        ])
    };
    ctx.settle_promise(&inner, PromiseState::Fulfilled, result);
    Ok(p)
}

/// deflate-raw via stored blocks (valid DEFLATE; apps keep the
/// stored zip entry when it does not shrink), zlib/gzip wrappers
/// around it, and real inflate via image.rs.
fn transform_bytes(data: &[u8], format: &str, decompress: bool) -> Result<Vec<u8>, String> {
    const MAX: usize = 256 * 1024 * 1024;
    if decompress {
        let result = match format {
            "deflate-raw" => crate::browser::image::inflate(data, MAX),
            "deflate" => crate::browser::image::http_deflate(data, MAX),
            "gzip" => gunzip(data),
            _ => Err("unsupported format"),
        };
        return result.map_err(|e| alloc::format!("TypeError: {}", e));
    }
    let raw = deflate_stored(data);
    Ok(match format {
        "deflate-raw" => raw,
        "deflate" => {
            let mut out = vec![0x78, 0x01];
            out.extend(raw);
            out.extend(adler32(data).to_be_bytes());
            out
        }
        "gzip" => {
            let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];
            out.extend(raw);
            out.extend(crc32(data).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out
        }
        _ => raw,
    })
}

fn deflate_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if data.is_empty() {
        out.extend([0x01, 0x00, 0x00, 0xff, 0xff]);
        return out;
    }
    let mut chunks = data.chunks(65535).peekable();
    while let Some(chunk) = chunks.next() {
        let last = chunks.peek().is_none();
        out.push(if last { 0x01 } else { 0x00 });
        let len = chunk.len() as u16;
        out.extend(len.to_le_bytes());
        out.extend((!len).to_le_bytes());
        out.extend(chunk);
    }
    out
}

fn gunzip(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b || data[2] != 8 {
        return Err("gzip: bad header");
    }
    let flg = data[3];
    let mut pos = 10usize;
    if flg & 0x04 != 0 {
        if pos + 2 > data.len() {
            return Err("gzip: truncated");
        }
        let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2 + xlen;
    }
    if flg & 0x08 != 0 {
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if flg & 0x10 != 0 {
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if flg & 0x02 != 0 {
        pos += 2;
    }
    if pos >= data.len() {
        return Err("gzip: truncated");
    }
    crate::browser::image::inflate(&data[pos..], 256 * 1024 * 1024)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

// ---- classList / dataset / text nodes ----

impl JsContext {
    fn class_list(&self, path: &str) -> Vec<String> {
        // DOMTokenList token set: ASCII-whitespace split,
        // deduplicated, first occurrence wins.
        self.with_element(path, |e| {
            let mut out: Vec<String> = Vec::new();
            for tok in e.get_attr("class").unwrap_or("")
                .split(|c: char| matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r'))
                .filter(|t| !t.is_empty())
            {
                if !out.iter().any(|x| x == tok) {
                    out.push(String::from(tok));
                }
            }
            out
        })
        .unwrap_or_default()
    }

    fn class_attr_raw(&self, path: &str) -> String {
        self.with_element(path, |e| {
            e.get_attr("class").unwrap_or("").to_string()
        })
        .unwrap_or_default()
    }

    fn set_class_list(&mut self, path: &str, classes: &[String]) {
        let joined = classes.join(" ");
        self.set_attr_mutating(path, "class", &joined);
    }

    fn collection_wrapper(&mut self, spec: CollectionSpec) -> Value {
        let o = Arc::new(Mutex::new(JsObject::new()));
        let iface = if spec.is_html_collection() {
            "HTMLCollection"
        } else {
            "NodeList"
        };
        o.lock().ctor = Some(String::from(iface));
        if let Value::Function(f) = self.get(iface) {
            o.lock().proto = Some(f.prototype.clone());
        }
        o.lock().dom = Some(DomRef::Collection(spec));
        Value::Object(o)
    }

    fn set_interface_proto(&self, o: &Arc<Mutex<JsObject>>, iface: &str) {
        if let Value::Function(f) = self.get(iface) {
            o.lock().proto = Some(f.prototype.clone());
        }
    }

    /// [SameObject] childNodes/children per element.
    fn child_collection_wrapper(&mut self, path: &str, all_nodes: bool) -> Value {
        let key = alloc::format!("{}#{}",
            path, if all_nodes { "childnodes" } else { "children" });
        if let Some(w) = self.wrappers.get(&key) {
            return Value::Object(w.clone());
        }
        let spec = if all_nodes {
            CollectionSpec::ChildNodes(String::from(path))
        } else {
            CollectionSpec::Children(String::from(path))
        };
        let v = self.collection_wrapper(spec);
        if let Value::Object(o) = &v {
            self.wrappers.insert(key, o.clone());
        }
        v
    }

    /// Live entries of a collection, recomputed per read.
    fn collection_entries(&mut self, spec: &CollectionSpec) -> Vec<Value> {
        match spec {
            CollectionSpec::Snapshot(values) => values.clone(),
            CollectionSpec::DocumentChildNodes(_) => {
                vec![self.element_wrapper("")]
            }
            CollectionSpec::ChildNodes(path) | CollectionSpec::Children(path) => {
                let all = matches!(spec, CollectionSpec::ChildNodes(_));
                self.child_entries(path, all).iter().map(|(p, is_text)| {
                    if *is_text {
                        self.text_wrapper(p)
                    } else {
                        self.element_wrapper(p)
                    }
                }).collect()
            }
            CollectionSpec::TagName(scope, tag) => {
                let lower = tag.to_ascii_lowercase();
                let mut out = Vec::new();
                for (path, etag, _prefix, ns) in
                    self.scoped_descendants(scope.as_deref())
                {
                    let is_html = ns.as_deref()
                        == Some("http://www.w3.org/1999/xhtml");
                    if tag == "*"
                        || (is_html && etag == lower)
                        || (!is_html && etag == *tag)
                    {
                        out.push(self.element_wrapper(&path));
                    }
                }
                out
            }
            CollectionSpec::TagNameNs(scope, ns_want, local) => {
                let mut out = Vec::new();
                for (path, etag, prefix, ns) in
                    self.scoped_descendants(scope.as_deref())
                {
                    let elocal = match &prefix {
                        Some(p) => etag.strip_prefix(p.as_str())
                            .and_then(|r| r.strip_prefix(':'))
                            .unwrap_or(&etag)
                            .to_string(),
                        None => etag.clone(),
                    };
                    let ns_ok = match ns_want {
                        Some(v) if v == "*" => true,
                        None => ns.is_none(),
                        Some(v) => ns.as_deref() == Some(v.as_str()),
                    };
                    if ns_ok && (local == "*" || elocal == *local) {
                        out.push(self.element_wrapper(&path));
                    }
                }
                out
            }
            CollectionSpec::ClassName(scope, class) => {
                let want: Vec<&str> = class.split_ascii_whitespace().collect();
                if want.is_empty() {
                    return Vec::new();
                }
                let mut out = Vec::new();
                for (path, _tag, _prefix, _ns) in
                    self.scoped_descendants(scope.as_deref())
                {
                    let have = self.with_element(&path, |e| {
                        e.get_attr("class").unwrap_or("").to_string()
                    }).unwrap_or_default();
                    let have: Vec<&str> =
                        have.split_ascii_whitespace().collect();
                    if want.iter().all(|w| have.contains(w)) {
                        out.push(self.element_wrapper(&path));
                    }
                }
                out
            }
            CollectionSpec::ByName(name) => {
                let mut out = Vec::new();
                for (path, _tag, _prefix, _ns) in self.scoped_descendants(None) {
                    let matches = self.with_element(&path, |e| {
                        e.get_attr("name") == Some(name.as_str())
                    }).unwrap_or(false);
                    if matches {
                        out.push(self.element_wrapper(&path));
                    }
                }
                out
            }
            CollectionSpec::DocumentKind(kind) => {
                let mut out = Vec::new();
                for (path, tag, _prefix, _ns) in self.scoped_descendants(None) {
                    let matched = match kind.as_str() {
                        "forms" => tag == "form",
                        "images" => tag == "img",
                        "scripts" => tag == "script",
                        "embeds" | "plugins" => tag == "embed",
                        "links" => (tag == "a" || tag == "area")
                            && self.with_element(&path, |e| {
                                e.get_attr("href").is_some()
                            }).unwrap_or(false),
                        "anchors" => tag == "a"
                            && self.with_element(&path, |e| {
                                e.get_attr("name").is_some()
                            }).unwrap_or(false),
                        _ => false,
                    };
                    if matched {
                        out.push(self.element_wrapper(&path));
                    }
                }
                out
            }
        }
    }

    /// Descendant elements for a collection scope: None =
    /// document (root included), Some(path) = element subtree
    /// (root excluded).
    fn scoped_descendants(&self, scope: Option<&str>)
        -> Vec<(String, String, Option<String>, Option<String>)>
    {
        let this = match scope {
            None => match self.document_obj.clone() {
                Some(d) => Value::Object(d),
                None => return Vec::new(),
            },
            Some(p) => {
                // Build a throwaway wrapper value for dom_scope_of.
                let o = Arc::new(Mutex::new(JsObject::new()));
                o.lock().dom = Some(DomRef::Element(String::from(p)));
                Value::Object(o)
            }
        };
        descendant_elements(self, &this)
    }

    /// HTMLCollection named access: first element with matching
    /// id (any namespace) or name (HTML namespace only).
    /// Empty names are never supported.
    fn collection_named(&mut self, spec: &CollectionSpec, prop: &str) -> Option<Value> {
        if prop.is_empty() || !spec.is_html_collection() {
            return None;
        }
        for entry in self.collection_entries(spec) {
            let entry_path = match &entry {
                Value::Object(o) => match &o.lock().dom {
                    Some(DomRef::Element(p)) => Some(p.clone()),
                    _ => None,
                },
                _ => None,
            };
            if let Some(p) = entry_path {
                let ns = self.element_namespace(&p);
                let hit = self.with_element(&p, |e| {
                    e.get_attr("id") == Some(prop)
                        || (ns.as_deref()
                                == Some("http://www.w3.org/1999/xhtml")
                            && e.get_attr("name") == Some(prop))
                }).unwrap_or(false);
                if hit {
                    return Some(entry);
                }
            }
        }
        None
    }

    fn collection_get(&mut self, spec: &CollectionSpec, prop: &str) -> Value {
        // Own properties only; item/namedItem/forEach/... live
        // on the interface prototype.
        if prop == "length" {
            return Value::Number(self.collection_entries(spec).len() as f64);
        }
        if let Some(i) = canonical_index(prop) {
            let entries = self.collection_entries(spec);
            return entries.get(i).cloned().unwrap_or(Value::Undefined);
        }
        if let Some(v) = self.collection_named(spec, prop) {
            return v;
        }
        Value::Undefined
    }

    fn class_list_get(&mut self, path: &str, prop: &str) -> Value {
        // Own properties only; methods live on
        // DOMTokenList.prototype.
        match prop {
            "length" => Value::Number(self.class_list(path).len() as f64),
            // value reflects the raw attribute, not the
            // deduplicated serialization.
            "value" => Value::String(self.class_attr_raw(path)),
            _ => match canonical_index(prop) {
                Some(i) => self.class_list(path).get(i)
                    .map(|c| Value::String(c.clone()))
                    .unwrap_or(Value::Undefined),
                None => Value::Undefined,
            },
        }
    }

    fn dataset_get(&mut self, path: &str, prop: &str) -> Value {
        let attr = alloc::format!("data-{}", css_prop_name(prop));
        match self.with_element(path, |e| e.get_attr(&attr).map(String::from)).flatten() {
            Some(v) => Value::String(v),
            None => Value::Undefined,
        }
    }

    fn dataset_set(&mut self, path: &str, prop: &str, value: &Value) {
        let attr = alloc::format!("data-{}", css_prop_name(prop));
        if matches!(value, Value::Undefined | Value::Null) {
            self.remove_attr_mutating(path, &attr);
        } else {
            let v = value.to_string();
            self.set_attr_mutating(path, &attr, &v);
        }
    }

    /// Is `path` the registration target or (with subtree) a
    /// descendant of it? Paths are "0/2/1" from the root (""),
    /// or detached "d3/0".
    fn mutation_target_matches(reg: &MutationRegistration, path: &str) -> bool {
        if reg.target_path == path {
            return true;
        }
        if !reg.subtree {
            return false;
        }
        if reg.target_path.is_empty() {
            // Document/root registration: everything in the
            // document (not detached trees).
            return !path.starts_with('d');
        }
        match path.strip_prefix(&reg.target_path) {
            Some(rest) => rest.starts_with('/'),
            None => false,
        }
    }

    /// Namespace URI of the element at `path` (None = null
    /// namespace). Parsed elements default to XHTML; svg/math
    /// subtrees are approximated by tag.
    fn element_namespace(&self, path: &str) -> Option<String> {
        self.with_element(path, |e| {
            if e.namespace_null {
                None
            } else if let Some(ns) = &e.namespace {
                Some(ns.clone())
            } else if e.tag == "svg" {
                Some(String::from("http://www.w3.org/2000/svg"))
            } else if e.tag == "math" {
                Some(String::from("http://www.w3.org/1998/Math/MathML"))
            } else {
                Some(String::from("http://www.w3.org/1999/xhtml"))
            }
        }).flatten()
    }

    fn is_html_element(&self, path: &str) -> bool {
        self.element_namespace(path).as_deref()
            == Some("http://www.w3.org/1999/xhtml")
    }

    /// Attribute name as stored: HTML elements in an HTML
    /// document lowercase attribute names in the
    /// get/set/remove/hasAttribute APIs.
    fn html_attr_name(&self, path: &str, name: &str) -> String {
        if self.is_html_element(path) {
            name.to_ascii_lowercase()
        } else {
            String::from(name)
        }
    }

    fn all_child_wrappers(&mut self, parent_path: &str) -> Vec<Value> {
        if self.mutation_observers.is_empty() {
            return Vec::new();
        }
        let len = self.with_element(parent_path, |e| e.children.len())
            .unwrap_or(0);
        let mut out = Vec::new();
        for i in 0..len {
            if let Some(w) = self.child_wrapper_at(parent_path, i) {
                out.push(w);
            }
        }
        out
    }

    /// Wrapper for the raw child at `idx` of `parent_path`
    /// (element or text; comments approximate as text).
    fn child_wrapper_at(&mut self, parent_path: &str, idx: usize) -> Option<Value> {
        let is_text = self.with_element(parent_path, |e| {
            e.children.get(idx).map(|n| !matches!(n, html::Node::Element(_)))
        }).flatten()?;
        let p = child_path(parent_path, idx);
        Some(if is_text {
            self.text_wrapper(&p)
        } else {
            self.element_wrapper(&p)
        })
    }

    /// Queue a mutation record for every interested observer.
    /// `kind` is "childList" / "attributes" / "characterData";
    /// old_value is included only for observers that asked.
    fn queue_mutation(&mut self, kind: &str, target_path: &str,
                      mut record: MutationRecordData) {
        if self.mutation_observers.is_empty() {
            return;
        }
        let mut schedule: Vec<u64> = Vec::new();
        for obs in self.mutation_observers.iter_mut() {
            let mut interested = false;
            let mut want_old = false;
            for reg in &obs.registrations {
                let kind_ok = match kind {
                    "childList" => reg.child_list,
                    "attributes" => reg.attributes
                        && match (&reg.attribute_filter, &record.attribute_name) {
                            (Some(filter), Some(name)) => filter.iter().any(|f| f == name),
                            _ => true,
                        },
                    _ => reg.character_data,
                };
                if kind_ok && Self::mutation_target_matches(reg, target_path) {
                    interested = true;
                    if (kind == "attributes" && reg.attribute_old_value)
                        || (kind == "characterData" && reg.character_data_old_value)
                    {
                        want_old = true;
                    }
                }
            }
            if interested {
                let mut rec = record.clone();
                if !want_old {
                    rec.old_value = None;
                }
                obs.records.push(rec);
                if !obs.scheduled {
                    obs.scheduled = true;
                    schedule.push(obs.id);
                }
            }
        }
        let _ = &mut record;
        for id in schedule {
            self.microtasks.push_back(Microtask::MutationDelivery { observer_id: id });
        }
    }

    fn queue_attribute_mutation(&mut self, path: &str, name: &str,
                                namespace: Option<String>,
                                old_value: Option<String>) {
        if self.mutation_observers.is_empty() {
            return;
        }
        let target = self.element_wrapper(path);
        self.queue_mutation("attributes", path, MutationRecordData {
            type_: String::from("attributes"),
            target,
            added: Vec::new(),
            removed: Vec::new(),
            previous_sibling: None,
            next_sibling: None,
            attribute_name: Some(String::from(name)),
            attribute_namespace: namespace,
            old_value,
        });
    }

    fn queue_child_list_mutation(&mut self, parent_path: &str,
                                 added: Vec<Value>, removed: Vec<Value>,
                                 previous_sibling: Option<Value>,
                                 next_sibling: Option<Value>) {
        if self.mutation_observers.is_empty()
            || (added.is_empty() && removed.is_empty())
        {
            return;
        }
        let target = if parent_path.is_empty() {
            match self.document_obj.clone() {
                Some(d) => Value::Object(d),
                None => self.element_wrapper(parent_path),
            }
        } else {
            self.element_wrapper(parent_path)
        };
        self.queue_mutation("childList", parent_path, MutationRecordData {
            type_: String::from("childList"),
            target,
            added,
            removed,
            previous_sibling,
            next_sibling,
            attribute_name: None,
            attribute_namespace: None,
            old_value: None,
        });
    }

    fn queue_character_data_mutation(&mut self, path: &str,
                                     old_value: String, target: Value) {
        if self.mutation_observers.is_empty() {
            return;
        }
        self.queue_mutation("characterData", path, MutationRecordData {
            type_: String::from("characterData"),
            target,
            added: Vec::new(),
            removed: Vec::new(),
            previous_sibling: None,
            next_sibling: None,
            attribute_name: None,
            attribute_namespace: None,
            old_value: Some(old_value),
        });
    }

    /// Set an attribute, queueing the mutation record (old
    /// value captured first). Returns the old value.
    fn set_attr_mutating(&mut self, path: &str, name: &str, value: &str) -> Option<String> {
        let old = self.with_element(path, |e| {
            e.get_attr(name).map(String::from)
        }).flatten();
        self.queue_attribute_mutation(path, name, None, old.clone());
        let v = String::from(value);
        self.with_element_mut(path, |e| {
            html::set_attr(e, name, &v);
            e.attr_namespaces.retain(|(q, _, _)| q != name);
        });
        self.needs_rerender = true;
        old
    }

    /// Remove an attribute if present, queueing the record.
    fn remove_attr_mutating(&mut self, path: &str, name: &str) -> Option<String> {
        let old = self.with_element(path, |e| {
            e.get_attr(name).map(String::from)
        }).flatten();
        if old.is_some() {
            self.queue_attribute_mutation(path, name, None, old.clone());
            self.with_element_mut(path, |e| {
                e.attributes.retain(|(k, _)| k != name);
                e.attr_namespaces.retain(|(q, _, _)| q != name);
            });
            self.needs_rerender = true;
        }
        old
    }

    fn mutation_record_value(&mut self, rec: &MutationRecordData) -> Value {
        let o = Arc::new(Mutex::new(JsObject::new()));
        {
            let mut b = o.lock();
            b.ctor = Some(String::from("MutationRecord"));
            b.set("type", Value::String(rec.type_.clone()));
            b.set("target", rec.target.clone());
            b.set("addedNodes", self.collection_wrapper(
                CollectionSpec::Snapshot(rec.added.clone())));
            b.set("removedNodes", self.collection_wrapper(
                CollectionSpec::Snapshot(rec.removed.clone())));
            b.set("previousSibling",
                rec.previous_sibling.clone().unwrap_or(Value::Null));
            b.set("nextSibling",
                rec.next_sibling.clone().unwrap_or(Value::Null));
            b.set("attributeName", match &rec.attribute_name {
                Some(n) => Value::String(n.clone()),
                None => Value::Null,
            });
            b.set("attributeNamespace", match &rec.attribute_namespace {
                Some(n) => Value::String(n.clone()),
                None => Value::Null,
            });
            b.set("oldValue", match &rec.old_value {
                Some(v) => Value::String(v.clone()),
                None => Value::Null,
            });
        }
        Value::Object(o)
    }

    fn deliver_mutations(&mut self, observer_id: u64) {
        let (callback, observer_obj, records) = {
            let Some(obs) = self.mutation_observers.iter_mut()
                .find(|o| o.id == observer_id)
            else {
                return;
            };
            obs.scheduled = false;
            if obs.records.is_empty() {
                return;
            }
            (obs.callback.clone(), obs.observer_obj.clone(),
             core::mem::take(&mut obs.records))
        };
        let values: Vec<Value> = records.iter()
            .map(|r| self.mutation_record_value(r)).collect();
        if let Err(JsErr::Throw(v)) = self.call_value(
            &callback, observer_obj.clone(),
            vec![make_array(values), observer_obj],
        ) {
            self.log(&alloc::format!("Uncaught {}", v.to_string()));
        }
    }

    fn text_wrapper(&mut self, path: &str) -> Value {
        let key = alloc::format!("text:{}", path);
        if let Some(w) = self.wrappers.get(&key) {
            return Value::Object(w.clone());
        }
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().dom = Some(DomRef::TextNode(String::from(path)));
        self.wrappers.insert(key, o.clone());
        Value::Object(o)
    }

    fn text_node_text(&self, path: &str) -> String {
        // Detached #text element, or a Text child in the tree.
        if let Some(elem) = self.with_element(path, |e| e.clone()) {
            if elem.tag == "#text" || elem.tag == "#comment" {
                return html::text_content(&elem);
            }
        }
        if let Some((parent, idx)) = split_parent_index(path) {
            return self.with_element(&parent, |p| match p.children.get(idx) {
                Some(html::Node::Text(t)) => t.clone(),
                Some(html::Node::Comment(t)) => t.clone(),
                _ => String::new(),
            })
            .unwrap_or_default();
        }
        String::new()
    }

    fn text_node_set(&mut self, path: &str, text: &str) {
        if !self.mutation_observers.is_empty() {
            let old = self.text_node_text(path);
            if old != text {
                let target = self.text_wrapper(path);
                let path_owned = String::from(path);
                self.queue_character_data_mutation(&path_owned, old, target);
            }
        }
        let detached_tag = self.with_element(path, |e| e.tag.clone())
            .filter(|t| t == "#text" || t == "#comment" || t == "#pi");
        if detached_tag.is_some() {
            let t = String::from(text);
            self.with_element_mut(path, |e| {
                e.children = alloc::vec![html::Node::Text(t)];
            });
        } else if let Some((parent, idx)) = split_parent_index(path) {
            let t = String::from(text);
            self.with_element_mut(&parent, |p| {
                if idx < p.children.len() {
                    p.children[idx] = match &p.children[idx] {
                        html::Node::Comment(_) => html::Node::Comment(t),
                        _ => html::Node::Text(t),
                    };
                }
            });
        }
        self.needs_rerender = true;
    }

    /// Is the text-node wrapper at `path` a comment?
    fn is_comment_path(&self, path: &str) -> bool {
        if let Some(tag) = self.with_element(path, |e| e.tag.clone()) {
            if tag == "#comment" {
                return true;
            }
            if tag == "#text" {
                return false;
            }
        }
        if let Some((parent, idx)) = split_parent_index(path) {
            return self.with_element(&parent, |p| {
                matches!(p.children.get(idx), Some(html::Node::Comment(_)))
            }).unwrap_or(false);
        }
        false
    }

    fn text_node_get(&mut self, path: &str, prop: &str) -> Option<Value> {
        let is_comment = self.is_comment_path(path);
        let v = match prop {
            "nodeType" => Value::Number(if is_comment { 8.0 } else { 3.0 }),
            "nodeName" => Value::String(String::from(
                if is_comment { "#comment" } else { "#text" })),
            "textContent" | "nodeValue" | "data" => {
                Value::String(self.text_node_text(path))
            }
            "length" => Value::Number(self.text_node_text(path).chars().count() as f64),
            "parentNode" | "parentElement" => match parent_path(path) {
                Some(p) => self.element_wrapper(&p),
                None => Value::Null,
            },
            "nextSibling" | "previousSibling"
            | "nextElementSibling" | "previousElementSibling" => {
                match self.sibling_entry(path, prop.starts_with("next"), !prop.contains("Element")) {
                    Some((p, true)) => self.text_wrapper(&p),
                    Some((p, false)) => self.element_wrapper(&p),
                    None => Value::Null,
                }
            }
            "ownerDocument" => match self.document_obj.clone() {
                Some(d) => Value::Object(d),
                None => Value::Null,
            },
            "isConnected" => Value::Boolean(!path.starts_with('d')),
            "remove" => native_fn("remove", 0, native_text_node_method),
            "cloneNode" => native_fn("cloneNode", 1, native_text_node_method),
            "splitText" => native_fn("splitText", 2, native_text_node_method),
            "appendData" => native_fn("appendData", 0, native_character_data_method),
            "insertData" => native_fn("insertData", 1, native_character_data_method),
            "deleteData" => native_fn("deleteData", 2, native_character_data_method),
            "replaceData" => native_fn("replaceData", 3, native_character_data_method),
            "substringData" => native_fn("substringData", 4, native_character_data_method),
            "before" => native_fn("before", 36, native_dom_method),
            "after" => native_fn("after", 37, native_dom_method),
            "replaceWith" => native_fn("replaceWith", 35, native_dom_method),
            "appendChild" => native_fn("appendChild", 6, native_dom_method),
            "insertBefore" => native_fn("insertBefore", 33, native_dom_method),
            "removeChild" => native_fn("removeChild", 7, native_dom_method),
            "replaceChild" => native_fn("replaceChild", 34, native_dom_method),
            "hasChildNodes" => native_fn("hasChildNodes", 54, native_dom_method),
            "contains" => native_fn("contains", 53, native_dom_method),
            "wholeText" => {
                if is_comment {
                    return None;
                }
                // Concatenate adjacent text siblings.
                let mut out = String::new();
                if let Some((parent, idx)) = split_parent_index(path) {
                    let texts = self.with_element(&parent, |p| {
                        p.children.iter().map(|c| match c {
                            html::Node::Text(t) => Some(t.clone()),
                            _ => None,
                        }).collect::<Vec<_>>()
                    }).unwrap_or_default();
                    let mut start = idx;
                    while start > 0 && texts.get(start - 1)
                        .map(|t| t.is_some()).unwrap_or(false)
                    {
                        start -= 1;
                    }
                    let mut i = start;
                    while let Some(Some(t)) = texts.get(i) {
                        out.push_str(t);
                        i += 1;
                    }
                    Value::String(out)
                } else {
                    Value::String(self.text_node_text(path))
                }
            }
            "addEventListener" => native_fn("addEventListener", 12, native_dom_method),
            "removeEventListener" => native_fn("removeEventListener", 13, native_dom_method),
            "compareDocumentPosition" => native_fn("compareDocumentPosition", 80, native_dom_method),
            "getRootNode" => native_fn("getRootNode", 81, native_dom_method),
            "normalize" => native_fn("normalize", 82, native_dom_method),
            "isEqualNode" => native_fn("isEqualNode", 83, native_dom_method),
            "childNodes" => self.collection_wrapper(
                CollectionSpec::Snapshot(Vec::new())),
            "children" => self.collection_wrapper(
                CollectionSpec::Snapshot(Vec::new())),
            "childElementCount" => Value::Number(0.0),
            "firstChild" | "lastChild" => Value::Null,
            "baseURI" => Value::String(self.base_url.clone()),
            "ELEMENT_NODE" => Value::Number(1.0),
            "TEXT_NODE" => Value::Number(3.0),
            "COMMENT_NODE" => Value::Number(8.0),
            "DOCUMENT_NODE" => Value::Number(9.0),
            "DOCUMENT_FRAGMENT_NODE" => Value::Number(11.0),
            _ => return None,
        };
        Some(v)
    }

    /// style.cssText = "color: red; font-size: 12px"
    fn style_set_css_text(&mut self, path: &str, css_text: &str) {
        for decl in css_text.split(';') {
            if let Some((k, v)) = decl.split_once(':') {
                let k = k.trim().to_string();
                let v = v.trim().to_string();
                if !k.is_empty() {
                    self.with_element_mut(path, |e| {
                        if let Some(slot) = e.computed_styles.iter_mut().find(|(n, _)| n == &k) {
                            slot.1 = v;
                        } else {
                            e.computed_styles.push((k, v));
                        }
                    });
                }
            }
        }
        self.needs_rerender = true;
    }
}

/// DOM Name production as browsers enforce it for
/// createElement/createElementNS: NameStartChar is a letter,
/// '_' or ':' or non-ASCII; NameChar adds digits, '-', '.'
/// and (per WPT) '}' and '<' inside the name.
fn is_xml_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' || c == ':'
            || (c as u32) >= 0x80 => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric()
        || matches!(c, '-' | '.' | '_' | ':' | '}' | '<')
        || (c as u32) >= 0x80)
}

/// Validate (namespace, qualifiedName) per DOM "validate and
/// extract"; returns (prefix, localName). The prefix itself is
/// only checked for emptiness and NameChars ("0:a" is valid);
/// the local part must match the Name production.
fn validate_qualified_name(ctx: &JsContext, ns: &Value, qualified: &str)
    -> Result<(Option<String>, String), JsErr>
{
    let invalid = |ctx: &JsContext| ctx.dom_exception("InvalidCharacterError",
        String::from("The string did not match the expected pattern."));
    if qualified.is_empty() {
        return Err(invalid(ctx));
    }
    let (prefix, local) = match qualified.split_once(':') {
        Some((p, l)) => {
            if p.is_empty() || l.is_empty()
                || !p.chars().all(|c| c.is_alphanumeric()
                    || matches!(c, '-' | '.' | '_' | ':' | '}' | '<')
                    || (c as u32) >= 0x80)
            {
                return Err(invalid(ctx));
            }
            (Some(String::from(p)), String::from(l))
        }
        None => (None, String::from(qualified)),
    };
    if !is_xml_name(&local) {
        return Err(invalid(ctx));
    }
    let ns_str: Option<String> = match ns {
        Value::Null | Value::Undefined => None,
        other => {
            let v = other.to_string();
            if v.is_empty() { None } else { Some(v) }
        }
    };
    if prefix.is_some() && ns_str.is_none() {
        return Err(ctx.dom_exception("NamespaceError",
            String::from("The namespace is empty but the prefix is not.")));
    }
    if prefix.as_deref() == Some("xml")
        && ns_str.as_deref() != Some("http://www.w3.org/XML/1998/namespace")
    {
        return Err(ctx.dom_exception("NamespaceError",
            String::from("The prefix 'xml' must be bound to the XML namespace.")));
    }
    if (qualified == "xmlns" || prefix.as_deref() == Some("xmlns"))
        && ns_str.as_deref() != Some("http://www.w3.org/2000/xmlns/")
    {
        return Err(ctx.dom_exception("NamespaceError",
            String::from("The prefix 'xmlns' must be bound to the xmlns namespace.")));
    }
    if ns_str.as_deref() == Some("http://www.w3.org/2000/xmlns/")
        && qualified != "xmlns" && prefix.as_deref() != Some("xmlns")
    {
        return Err(ctx.dom_exception("NamespaceError",
            String::from("The xmlns namespace must be bound to the 'xmlns' prefix.")));
    }
    Ok((prefix, local))
}

/// NodeList/HTMLCollection methods: item (0), namedItem (1),
/// forEach (2), entries (3), keys (4), values (5).
fn native_collection_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let spec = match &this {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::Collection(spec)) => spec.clone(),
            _ => return Err(ctx.throw_error("TypeError",
                String::from("Collection method called on a non-collection"))),
        },
        _ => return Err(ctx.throw_error("TypeError",
            String::from("Collection method called on a non-collection"))),
    };
    let entries = ctx.collection_entries(&spec);
    let v = match kind {
        0 => {
            let n = arg_num(&args, 0, 0.0);
            let i = if n.is_nan() || n.is_infinite() {
                0u32
            } else {
                (trunc_f64(n) as i64).rem_euclid(4294967296) as u32
            };
            entries.get(i as usize).cloned().unwrap_or(Value::Null)
        }
        1 => {
            let name = arg_str(&args, 0);
            ctx.collection_named(&spec, &name).unwrap_or(Value::Null)
        }
        2 => {
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            if !matches!(f, Value::Function(_)) {
                return Err(ctx.throw_error("TypeError",
                    String::from("forEach callback is not a function")));
            }
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            for (i, entry) in entries.iter().enumerate() {
                ctx.call_value(&f, this_arg.clone(), vec![
                    entry.clone(), Value::Number(i as f64), this.clone()])?;
            }
            Value::Undefined
        }
        3 => make_live_iterator(spec, 2),
        4 => make_live_iterator(spec, 1),
        _ => make_live_iterator(spec, 0),
    };
    Ok(v)
}

/// Symbol.iterator method: drains iterable_values(this).
fn native_symbol_iterator(ctx: &mut JsContext, _kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    if let Value::Object(o) = &this {
        match &o.lock().dom {
            Some(DomRef::Collection(spec)) => {
                return Ok(make_live_iterator(spec.clone(), 0));
            }
            Some(DomRef::ClassList(path)) => {
                return Ok(make_live_class_list_iterator(path.clone(), 0));
            }
            _ => {}
        }
    }
    Ok(make_iterator(ctx.iterable_values(&this)))
}

/// MutationObserver methods: observe (0), disconnect (1),
/// takeRecords (2).
fn native_mutation_observer_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let id = match &this {
        Value::Object(o) => match o.lock().get("__observer_id") {
            Value::Number(n) => n as u64,
            _ => return Err(ctx.throw_error("TypeError",
                String::from("MutationObserver method called on a non-MutationObserver"))),
        },
        _ => return Err(ctx.throw_error("TypeError",
            String::from("MutationObserver method called on a non-MutationObserver"))),
    };
    match kind {
        0 => {
            // observe(target, options)
            let target = args.first().cloned().unwrap_or(Value::Undefined);
            let target_path = match &target {
                Value::Object(o) => match &o.lock().dom {
                    Some(DomRef::Element(p)) => p.clone(),
                    Some(DomRef::TextNode(p)) => p.clone(),
                    Some(DomRef::Document) => String::new(),
                    _ => return Err(ctx.throw_error("TypeError",
                        String::from("Failed to execute 'observe' on 'MutationObserver': parameter 1 is not of type 'Node'"))),
                },
                _ => return Err(ctx.throw_error("TypeError",
                    String::from("Failed to execute 'observe' on 'MutationObserver': parameter 1 is not of type 'Node'"))),
            };
            let options = args.get(1).cloned().unwrap_or(Value::Undefined);
            if !matches!(options, Value::Object(_)) {
                return Err(ctx.throw_error("TypeError",
                    String::from("Failed to execute 'observe' on 'MutationObserver': parameter 2 is not of type 'MutationObserverInit'")));
            }
            let flag = |ctx: &mut JsContext, name: &str| -> bool {
                matches!(ctx.get_member(&options, name), Ok(Value::Boolean(true)))
            };
            let attribute_filter = match ctx.get_member(&options, "attributeFilter") {
                Ok(Value::Array(a)) => Some(
                    a.lock().iter().map(|v| v.to_string()).collect::<Vec<String>>()),
                _ => None,
            };
            let mut reg = MutationRegistration {
                target_path: target_path.clone(),
                child_list: flag(ctx, "childList"),
                attributes: flag(ctx, "attributes"),
                character_data: flag(ctx, "characterData"),
                subtree: flag(ctx, "subtree"),
                attribute_old_value: flag(ctx, "attributeOldValue"),
                character_data_old_value: flag(ctx, "characterDataOldValue"),
                attribute_filter,
            };
            if reg.attribute_old_value || reg.attribute_filter.is_some() {
                reg.attributes = true;
            }
            if reg.character_data_old_value {
                reg.character_data = true;
            }
            if !reg.child_list && !reg.attributes && !reg.character_data {
                return Err(ctx.throw_error("TypeError",
                    String::from("Failed to execute 'observe' on 'MutationObserver': The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.")));
            }
            if let Some(obs) = ctx.mutation_observers.iter_mut().find(|o| o.id == id) {
                obs.registrations.retain(|r| r.target_path != target_path);
                obs.registrations.push(reg);
            }
            Ok(Value::Undefined)
        }
        1 => {
            if let Some(obs) = ctx.mutation_observers.iter_mut().find(|o| o.id == id) {
                obs.registrations.clear();
                obs.records.clear();
            }
            Ok(Value::Undefined)
        }
        _ => {
            let records = match ctx.mutation_observers.iter_mut().find(|o| o.id == id) {
                Some(obs) => core::mem::take(&mut obs.records),
                None => Vec::new(),
            };
            let values: Vec<Value> = records.iter()
                .map(|r| ctx.mutation_record_value(r)).collect();
            Ok(make_array(values))
        }
    }
}

fn validate_token(ctx: &JsContext, tok: &str) -> Result<(), JsErr> {
    if tok.is_empty() {
        return Err(ctx.dom_exception("SyntaxError",
            String::from("The token provided must not be empty.")));
    }
    if tok.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')) {
        return Err(ctx.dom_exception("InvalidCharacterError",
            alloc::format!("The token provided ('{}') contains HTML space characters, which are not valid in tokens.", tok)));
    }
    Ok(())
}

fn native_classlist_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let path = match &this {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::ClassList(p)) => p.clone(),
            _ => return Ok(Value::Undefined),
        },
        _ => return Ok(Value::Undefined),
    };
    let mut classes = ctx.class_list(&path);
    // DOMTokenList update steps: serialize the token set into
    // the attribute (add/remove do this even when the set did
    // not change, normalising duplicates/spacing), except
    // when there is no attribute and the set is empty.
    // toggle() with a force matching current presence is the
    // exception: it returns without running update.
    macro_rules! update {
        () => {
            let has_attr = ctx.with_element(&path, |e| {
                e.get_attr("class").is_some()
            }).unwrap_or(false);
            if has_attr || !classes.is_empty() {
                ctx.set_class_list(&path, &classes);
            }
        };
    }
    let v = match kind {
        0 => {
            // add(...tokens): validate all before mutating.
            let toks: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            for t in &toks { validate_token(ctx, t)?; }
            for c in toks {
                if !classes.contains(&c) {
                    classes.push(c);
                }
            }
            update!();
            Value::Undefined
        }
        1 => {
            let toks: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            for t in &toks { validate_token(ctx, t)?; }
            for c in &toks {
                classes.retain(|x| x != c);
            }
            update!();
            Value::Undefined
        }
        2 => {
            let c = arg_str(&args, 0);
            validate_token(ctx, &c)?;
            let has = classes.contains(&c);
            let force = args.get(1).map(|v| v.is_truthy());
            if let Some(want) = force {
                if want == has {
                    // No-op force toggle: no update steps, the
                    // raw attribute (spacing/duplicates) stays.
                    return Ok(Value::Boolean(want));
                }
            }
            let want = force.unwrap_or(!has);
            if want && !has {
                classes.push(c);
            } else if !want && has {
                classes.retain(|x| x != &c);
            }
            update!();
            Value::Boolean(want)
        }
        3 => Value::Boolean(classes.contains(&arg_str(&args, 0))),
        4 => {
            let old = arg_str(&args, 0);
            let new = arg_str(&args, 1);
            // Empty-token SyntaxError precedes whitespace
            // InvalidCharacterError for replace().
            if old.is_empty() || new.is_empty() {
                return Err(ctx.dom_exception("SyntaxError",
                    String::from("The token provided must not be empty.")));
            }
            validate_token(ctx, &old)?;
            validate_token(ctx, &new)?;
            if let Some(pos) = classes.iter().position(|x| x == &old) {
                // Replace in place, then the token set dedupes
                // keeping first occurrence ("c b a" c->a = "a b").
                classes[pos] = new;
                let mut seen: Vec<String> = Vec::new();
                classes.retain(|c| {
                    if seen.contains(c) {
                        false
                    } else {
                        seen.push(c.clone());
                        true
                    }
                });
                // replace() returning true always writes, even
                // when old == new (mutation record expected).
                ctx.set_class_list(&path, &classes);
                Value::Boolean(true)
            } else {
                Value::Boolean(false)
            }
        }
        5 => {
            // WebIDL unsigned long: -1 -> 4294967295.
            let n = arg_num(&args, 0, 0.0);
            let i = if n.is_nan() || n.is_infinite() {
                0u32
            } else {
                (trunc_f64(n) as i64).rem_euclid(4294967296) as u32
            };
            classes.get(i as usize)
                .map(|c| Value::String(c.clone())).unwrap_or(Value::Null)
        }
        6 => Value::String(ctx.class_attr_raw(&path)),
        7 => {
            let f = args.first().cloned().unwrap_or(Value::Undefined);
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            for (i, c) in classes.iter().enumerate() {
                ctx.call_value(&f, this_arg.clone(), vec![
                    Value::String(c.clone()), Value::Number(i as f64), this.clone()])?;
            }
            Value::Undefined
        }
        8 => make_iterator(classes.iter().enumerate()
            .map(|(i, c)| make_array(vec![
                Value::Number(i as f64), Value::String(c.clone())]))
            .collect()),
        9 => make_iterator((0..classes.len())
            .map(|i| Value::Number(i as f64)).collect()),
        _ => make_iterator(classes.iter()
            .map(|c| Value::String(c.clone())).collect()),
    };
    Ok(v)
}

/// CharacterData methods: appendData (0), insertData (1),
/// deleteData (2), replaceData (3), substringData (4).
/// Offsets/counts are UTF-16 code units.
fn native_character_data_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let path = match &this {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::TextNode(p)) => p.clone(),
            Some(DomRef::Element(p)) => p.clone(),
            _ => return Err(ctx.throw_error("TypeError",
                String::from("CharacterData method on non-CharacterData"))),
        },
        _ => return Err(ctx.throw_error("TypeError",
            String::from("CharacterData method on non-CharacterData"))),
    };
    let text = ctx.text_node_text(&path);
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let len = units.len();
    let to_offset = |v: &Value| -> usize {
        let n = v.to_number();
        if n.is_nan() || n.is_infinite() {
            0
        } else {
            (trunc_f64(n) as i64).rem_euclid(4294967296) as usize
        }
    };
    let index_size = |ctx: &mut JsContext| ctx.dom_exception(
        "IndexSizeError",
        String::from("The index is not in the allowed range."));
    match kind {
        0 => {
            let data = arg_str(&args, 0);
            units.extend(data.encode_utf16());
        }
        1 => {
            let offset = to_offset(args.first().unwrap_or(&Value::Undefined));
            if offset > len {
                return Err(index_size(ctx));
            }
            let data: Vec<u16> = arg_str(&args, 1).encode_utf16().collect();
            for (i, u) in data.iter().enumerate() {
                units.insert(offset + i, *u);
            }
        }
        2 | 3 => {
            let offset = to_offset(args.first().unwrap_or(&Value::Undefined));
            if offset > len {
                return Err(index_size(ctx));
            }
            let count = to_offset(args.get(1).unwrap_or(&Value::Undefined));
            let end = (offset + count).min(len);
            units.drain(offset..end);
            if kind == 3 {
                let data: Vec<u16> =
                    arg_str(&args, 2).encode_utf16().collect();
                for (i, u) in data.iter().enumerate() {
                    units.insert(offset + i, *u);
                }
            }
        }
        _ => {
            let offset = to_offset(args.first().unwrap_or(&Value::Undefined));
            if offset > len {
                return Err(index_size(ctx));
            }
            let count = to_offset(args.get(1).unwrap_or(&Value::Undefined));
            let end = (offset + count).min(len);
            return Ok(Value::String(
                String::from_utf16_lossy(&units[offset..end])));
        }
    }
    ctx.text_node_set(&path, &String::from_utf16_lossy(&units));
    Ok(Value::Undefined)
}

fn native_text_node_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let path = match &this {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::TextNode(p)) => p.clone(),
            Some(DomRef::Element(p)) => p.clone(),
            _ => return Ok(Value::Undefined),
        },
        _ => return Ok(Value::Undefined),
    };
    match kind {
        0 => {
            // remove()
            if let Some((parent, idx)) = split_parent_index(&path) {
                let is_comment = ctx.is_comment_path(&path);
                let data = ctx.text_node_text(&path);
                let removed = ctx.child_wrapper_at(&parent, idx)
                    .map(|w| vec![w]).unwrap_or_default();
                let prev = if idx > 0 {
                    ctx.child_wrapper_at(&parent, idx - 1)
                } else { None };
                let next = ctx.child_wrapper_at(&parent, idx + 1);
                let did = ctx.with_element_mut(&parent, |p| {
                    if idx < p.children.len()
                        && matches!(p.children[idx],
                            html::Node::Text(_)
                            | html::Node::Comment(_))
                    {
                        p.children.remove(idx);
                        true
                    } else {
                        false
                    }
                }).unwrap_or(false);
                if did {
                    shift_sibling_wrappers(ctx, &parent, idx + 1, -1, None);
                    ctx.queue_child_list_mutation(
                        &parent, Vec::new(), removed, prev, next);
                    detach_text_wrapper(ctx, &this, is_comment, data);
                    ctx.needs_rerender = true;
                }
            }
            Ok(Value::Undefined)
        }
        1 => {
            // cloneNode()
            let text = ctx.text_node_text(&path);
            let tag = if ctx.is_comment_path(&path) {
                "#comment"
            } else {
                "#text"
            };
            let mut elem = html::Element::new(tag);
            elem.children.push(html::Node::Text(text));
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
        _ => {
            // splitText(offset): returns the new second node.
            let text = ctx.text_node_text(&path);
            let units: Vec<u16> = text.encode_utf16().collect();
            let n = arg_num(&args, 0, 0.0);
            let offset = if n.is_nan() || n.is_infinite() {
                0
            } else {
                (trunc_f64(n) as i64).rem_euclid(4294967296) as usize
            };
            if offset > units.len() {
                return Err(ctx.dom_exception("IndexSizeError",
                    String::from("The index is not in the allowed range.")));
            }
            let first = String::from_utf16_lossy(&units[..offset]);
            let second = String::from_utf16_lossy(&units[offset..]);
            ctx.text_node_set(&path, &first);
            // In-tree text node: insert sibling after.
            let in_tree = split_parent_index(&path).map(|(parent, idx)| {
                ctx.with_element(&parent, |p| {
                    matches!(p.children.get(idx),
                        Some(html::Node::Text(_)))
                }).unwrap_or(false)
            }).unwrap_or(false);
            if in_tree {
                let (parent, idx) = split_parent_index(&path).unwrap();
                let s = second.clone();
                ctx.with_element_mut(&parent, |p| {
                    let at = (idx + 1).min(p.children.len());
                    p.children.insert(at, html::Node::Text(s));
                });
                ctx.needs_rerender = true;
                return Ok(ctx.text_wrapper(&child_path(&parent, idx + 1)));
            }
            // Detached: new detached text node.
            let mut elem = html::Element::new("#text");
            elem.children.push(html::Node::Text(second));
            let id = ctx.next_detached;
            ctx.next_detached += 1;
            ctx.detached.insert(id, elem);
            Ok(ctx.element_wrapper(&alloc::format!("d{}", id)))
        }
    }
}

/// Shift cached wrappers of siblings at index >= `from` in
/// `parent` by `delta` after an insertion/removal, so their
/// paths stay pointing at the same nodes. `exclude` is a path
/// whose wrapper must not move (the node being inserted).
fn shift_sibling_wrappers(ctx: &mut JsContext, parent: &str,
                          from: usize, delta: i64,
                          exclude: Option<&str>) {
    if delta == 0 {
        return;
    }
    // Distinct sibling indices present in the wrapper cache.
    let mut indices: Vec<usize> = Vec::new();
    for key in ctx.wrappers.keys() {
        let bare = key.strip_prefix("text:").unwrap_or(key);
        let path = bare.split('#').next().unwrap_or(bare);
        if let Some((pp, idx)) = split_parent_index(path) {
            if pp == parent && idx >= from && !indices.contains(&idx) {
                indices.push(idx);
            }
        }
    }
    indices.sort_unstable();
    if delta > 0 {
        indices.reverse();
    }
    for idx in indices {
        let old_path = child_path(parent, idx);
        if Some(old_path.as_str()) == exclude {
            continue;
        }
        let new_idx = (idx as i64 + delta) as usize;
        let new_path = child_path(parent, new_idx);
        rekey_wrappers(ctx, &old_path, &new_path);
    }
}

// ---- node insertion ----

/// Take a node value out of wherever it lives, as DOM nodes to
/// insert: element -> itself, fragment -> its children, #text ->
/// a Text node, text node -> Text, string -> Text. Returns the
/// nodes and the wrapper to re-path (single element only).
fn take_node(ctx: &mut JsContext, value: &Value) -> Option<(Vec<html::Node>, Option<Value>)> {
    match value {
        Value::String(s) => Some((vec![html::Node::Text(s.clone())], None)),
        v if !is_dom_node(v) => {
            Some((vec![html::Node::Text(v.to_string())], None))
        }
        Value::Object(o) => {
            let dom = o.lock().dom.clone();
            match dom {
                Some(DomRef::Element(path)) => {
                    let elem = take_element_out(ctx, &path)?;
                    if elem.tag == "#document-fragment" {
                        Some((elem.children, None))
                    } else if elem.tag == "#text" {
                        Some((vec![html::Node::Text(html::text_content(&elem))],
                              Some(value.clone())))
                    } else if elem.tag == "#comment" {
                        Some((vec![html::Node::Comment(html::text_content(&elem))],
                              Some(value.clone())))
                    } else {
                        Some((vec![html::Node::Element(elem)], Some(value.clone())))
                    }
                }
                Some(DomRef::TextNode(path)) => {
                    if let Some((parent, idx)) = split_parent_index(&path) {
                        let text = ctx.with_element_mut(&parent, |p| {
                            if idx < p.children.len() {
                                match p.children.remove(idx) {
                                    html::Node::Text(t) => {
                                        Some(html::Node::Text(t))
                                    }
                                    html::Node::Comment(t) => {
                                        Some(html::Node::Comment(t))
                                    }
                                    other => {
                                        p.children.insert(idx, other);
                                        None
                                    }
                                }
                            } else {
                                None
                            }
                        }).flatten()?;
                        Some((vec![text], Some(value.clone())))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Insert node values into the element at `parent_path` at
/// `index` (None = append). Returns how many DOM nodes were
/// inserted. Wrapper paths of moved single elements are updated.
fn dom_insert(ctx: &mut JsContext, parent_path: &str, index: Option<usize>,
              values: &[Value]) -> usize {
    // Phase 1: convert nodes to a fragment — take every node
    // out of its current parent first (spec order; moving
    // several siblings in one call depends on it). The same
    // node twice keeps only its last position.
    let mut taken: Vec<(Vec<html::Node>, Option<Value>)> = Vec::new();
    let mut removed_before_index = 0usize;
    for value in values {
        if let Some(pos) = taken.iter().position(|(_, w)| {
            w.as_ref().map(|w| values_same_object(w, value))
                .unwrap_or(false)
        }) {
            // Same node again: move its taken entry to the end
            // (it is already out of the tree).
            let entry = taken.remove(pos);
            taken.push(entry);
            continue;
        }
        if let (Some(at), Value::Object(o)) = (index, value) {
            let dom = o.lock().dom.clone();
            let child_p = match &dom {
                Some(DomRef::Element(p)) => Some(p.clone()),
                Some(DomRef::TextNode(p)) => Some(p.clone()),
                _ => None,
            };
            if let Some(cp) = child_p {
                if let Some((pp, ci)) = split_parent_index(&cp) {
                    if pp == parent_path && ci < at {
                        removed_before_index += 1;
                    }
                }
            }
        }
        if let Some(pair) = take_node(ctx, value) {
            taken.push(pair);
        }
    }
    let total: usize = taken.iter().map(|(n, _)| n.len()).sum();
    if total == 0 {
        return 0;
    }
    // Phase 2: insert all nodes at the (adjusted) index.
    let parent_len = ctx.with_element(parent_path, |p| p.children.len())
        .unwrap_or(0);
    let at = match index {
        Some(i) => i.saturating_sub(removed_before_index).min(parent_len),
        None => parent_len,
    };
    shift_sibling_wrappers(ctx, parent_path, at, total as i64, None);
    let mut wrappers_at: Vec<(usize, Value)> = Vec::new();
    let mut offset = 0usize;
    let mut all_nodes: Vec<html::Node> = Vec::new();
    for (nodes, wrapper) in taken {
        if let Some(w) = wrapper {
            wrappers_at.push((offset, w));
        }
        offset += nodes.len();
        all_nodes.extend(nodes);
    }
    let inserted = ctx.with_element_mut(parent_path, |parent| {
        let at = at.min(parent.children.len());
        for (j, node) in all_nodes.into_iter().enumerate() {
            parent.children.insert(at + j, node);
        }
        at
    });
    let Some(at) = inserted else {
        return 0;
    };
    // Phase 3: wrapper paths for inserted single nodes.
    for (off, wrapper) in wrappers_at {
        let new_path = child_path(parent_path, at + off);
        if let Value::Object(o) = &wrapper {
            let old_dom = o.lock().dom.clone();
            let is_text = ctx.with_element(parent_path, |parent| {
                matches!(parent.children.get(at + off),
                    Some(html::Node::Text(_))
                    | Some(html::Node::Comment(_)))
            }).unwrap_or(false);
            if is_text {
                if let Some(DomRef::Element(old_path)) = &old_dom {
                    ctx.wrappers.remove(old_path);
                }
                if let Some(DomRef::TextNode(old_path)) = &old_dom {
                    ctx.wrappers.remove(
                        &alloc::format!("text:{}", old_path));
                }
                o.lock().dom = Some(DomRef::TextNode(new_path.clone()));
                ctx.wrappers.insert(
                    alloc::format!("text:{}", new_path), o.clone());
            } else {
                if let Some(DomRef::Element(old_path)) = &old_dom {
                    rekey_wrappers(ctx, old_path, &new_path);
                }
                o.lock().dom = Some(DomRef::Element(new_path));
            }
        }
    }
    ctx.needs_rerender = true;
    if !ctx.mutation_observers.is_empty() {
        let mut added = Vec::new();
        for j in 0..total {
            if let Some(w) = ctx.child_wrapper_at(parent_path, at + j) {
                added.push(w);
            }
        }
        let prev = if at > 0 {
            ctx.child_wrapper_at(parent_path, at - 1)
        } else {
            None
        };
        let next = ctx.child_wrapper_at(parent_path, at + total);
        ctx.queue_child_list_mutation(parent_path, added, Vec::new(), prev, next);
    }
    total
}

/// Detach a removed text/comment wrapper into the detached
/// store so later appendChild(child) re-inserts the same node.
fn detach_text_wrapper(ctx: &mut JsContext, value: &Value,
                       is_comment: bool, data: String) {
    if let Value::Object(o) = value {
        let old = o.lock().dom.clone();
        if let Some(DomRef::TextNode(old_path)) = &old {
            ctx.wrappers.remove(&alloc::format!("text:{}", old_path));
        }
        let mut elem = html::Element::new(
            if is_comment { "#comment" } else { "#text" });
        elem.children.push(html::Node::Text(data));
        let id = ctx.next_detached;
        ctx.next_detached += 1;
        ctx.detached.insert(id, elem);
        let key = alloc::format!("d{}", id);
        o.lock().dom = Some(DomRef::Element(key.clone()));
        ctx.wrappers.insert(key, o.clone());
    }
}

fn insert_adjacent(ctx: &mut JsContext, path: &str, position: &str, nodes: Vec<html::Node>) {
    let count = nodes.len();
    let (parent_path, at) = match position {
        "beforebegin" => match split_parent_index(path) {
            Some((p, i)) => (p, i),
            None => return,
        },
        "afterbegin" => (String::from(path), 0),
        "beforeend" => {
            let len = ctx.with_element(path, |e| e.children.len()).unwrap_or(0);
            (String::from(path), len)
        }
        "afterend" => match split_parent_index(path) {
            Some((p, i)) => (p, i + 1),
            None => return,
        },
        _ => return,
    };
    match position {
        "beforebegin" => {
            if let Some((parent, idx)) = split_parent_index(path) {
                ctx.with_element_mut(&parent, |p| {
                    for (j, node) in nodes.into_iter().enumerate() {
                        p.children.insert(idx + j, node);
                    }
                });
            }
        }
        "afterbegin" => {
            ctx.with_element_mut(path, |e| {
                for (j, node) in nodes.into_iter().enumerate() {
                    e.children.insert(j, node);
                }
            });
        }
        "beforeend" => {
            ctx.with_element_mut(path, |e| e.children.extend(nodes));
        }
        "afterend" => {
            if let Some((parent, idx)) = split_parent_index(path) {
                ctx.with_element_mut(&parent, |p| {
                    for (j, node) in nodes.into_iter().enumerate() {
                        p.children.insert(idx + 1 + j, node);
                    }
                });
            }
        }
        _ => return,
    }
    ctx.needs_rerender = true;
    if count > 0 && !ctx.mutation_observers.is_empty() {
        let mut added = Vec::new();
        for j in 0..count {
            if let Some(w) = ctx.child_wrapper_at(&parent_path, at + j) {
                added.push(w);
            }
        }
        let prev = if at > 0 { ctx.child_wrapper_at(&parent_path, at - 1) } else { None };
        let next = ctx.child_wrapper_at(&parent_path, at + count);
        ctx.queue_child_list_mutation(&parent_path, added, Vec::new(), prev, next);
    }
}

/// Child index of a node value within its parent (for
/// insertBefore/replaceChild reference nodes).
fn node_index_of(_ctx: &mut JsContext, value: &Value) -> Option<usize> {
    match value {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::Element(p)) => split_parent_index(p).map(|(_, i)| i),
            Some(DomRef::TextNode(p)) => split_parent_index(p).map(|(_, i)| i),
            _ => None,
        },
        _ => None,
    }
}

/// matches() for a detached element: test the compound/complex
/// selector against the element alone by wrapping it in a
/// scratch document (ancestors above the detached root are the
/// detached chain, approximated by the element itself).
fn element_matches_detached(ctx: &mut JsContext, path: &str, selector: &str) -> bool {
    let Some(elem) = ctx.with_element(path, |e| e.clone()) else {
        return false;
    };
    // Build html>body>elem and match at path "0/0" — descendant
    // compounds can match html/body, which is close enough for
    // detached subtrees (closest/matches are usually compound).
    let mut body = html::Element::new("body");
    body.children.push(html::Node::Element(elem));
    let mut root = html::Element::new("html");
    root.children.push(html::Node::Element(body));
    let doc = html::Document {
        doctype: None, root, scripts: Vec::new(), stylesheets: Vec::new(),
    };
    html::matches_path(&doc, "0/0", selector)
}

// ---- selection / range / tree walker / execCommand ----

impl JsContext {
    /// A Selection object snapshot of the current selection.
    fn make_selection(&mut self) -> Value {
        let sel = self.selection.clone();
        let (anchor_node, anchor_offset, focus_node, focus_offset, range_count) =
            match &sel {
                Some((ap, ao, fp, fo, a_text, f_text)) => {
                    let an = if *a_text {
                        self.text_wrapper(&ap.clone())
                    } else {
                        self.element_wrapper(&ap.clone())
                    };
                    let fn_ = if *f_text {
                        self.text_wrapper(&fp.clone())
                    } else {
                        self.element_wrapper(&fp.clone())
                    };
                    (an, *ao, fn_, *fo, 1.0)
                }
                None => (Value::Null, 0, Value::Null, 0, 0.0),
            };
        let collapsed = match &sel {
            Some((ap, ao, fp, fo, _, _)) => ap == fp && ao == fo,
            None => true,
        };
        let text = self.selection_text();
        make_object(vec![
            (String::from("anchorNode"), anchor_node.clone()),
            (String::from("anchorOffset"), Value::Number(anchor_offset as f64)),
            (String::from("focusNode"), focus_node.clone()),
            (String::from("focusOffset"), Value::Number(focus_offset as f64)),
            (String::from("isCollapsed"), Value::Boolean(collapsed)),
            (String::from("rangeCount"), Value::Number(range_count)),
            (String::from("type"), Value::String(String::from(
                if range_count == 0.0 { "None" } else if collapsed { "Caret" } else { "Range" }))),
            (String::from("__text"), Value::String(text)),
            (String::from("getRangeAt"), native_fn("getRangeAt", 0, native_selection_method)),
            (String::from("removeAllRanges"), native_fn("removeAllRanges", 1, native_selection_method)),
            (String::from("addRange"), native_fn("addRange", 2, native_selection_method)),
            (String::from("collapse"), native_fn("collapse", 3, native_selection_method)),
            (String::from("collapseToStart"), native_fn("collapseToStart", 4, native_selection_method)),
            (String::from("collapseToEnd"), native_fn("collapseToEnd", 5, native_selection_method)),
            (String::from("selectAllChildren"), native_fn("selectAllChildren", 6, native_selection_method)),
            (String::from("extend"), native_fn("extend", 7, native_selection_method)),
            (String::from("setBaseAndExtent"), native_fn("setBaseAndExtent", 8, native_selection_method)),
            (String::from("deleteFromDocument"), native_fn("deleteFromDocument", 9, native_selection_method)),
            (String::from("containsNode"), native_fn("containsNode", 10, native_selection_method)),
            (String::from("toString"), native_fn("toString", 11, native_selection_method)),
            (String::from("empty"), native_fn("empty", 1, native_selection_method)),
            (String::from("removeRange"), native_fn("removeRange", 1, native_selection_method)),
        ])
    }

    fn selection_text(&self) -> String {
        match &self.selection {
            Some((ap, ao, fp, fo, a_text, _)) if ap == fp => {
                if *a_text {
                    let full = self.text_node_text(ap);
                    let chars: Vec<char> = full.chars().collect();
                    let (start, end) = if ao <= fo { (*ao, *fo) } else { (*fo, *ao) };
                    let start = start.min(chars.len());
                    let end = end.min(chars.len());
                    chars[start..end].iter().collect()
                } else {
                    // Element container: offsets are child indices.
                    let (start, end) = if ao <= fo { (*ao, *fo) } else { (*fo, *ao) };
                    self.with_element(ap, |e| {
                        e.children.iter().skip(start).take(end.saturating_sub(start))
                            .map(|c| match c {
                                html::Node::Text(t) => t.clone(),
                                html::Node::Element(el) => html::text_content(el),
                                _ => String::new(),
                            })
                            .collect::<Vec<_>>().join("")
                    }).unwrap_or_default()
                }
            }
            _ => String::new(),
        }
    }

    /// A Range object. `init` = (start path, start offset,
    /// end path, end offset, start-is-text, end-is-text).
    fn make_range(&mut self,
                  init: Option<(String, usize, String, usize, bool, bool)>) -> Value {
        let (sp, so, ep, eo, s_text, e_text) = init.unwrap_or_else(|| {
            let body = match &self.dom {
                Some(dom) => html::find_first_tag(&dom.lock(), "body").unwrap_or_default(),
                None => String::new(),
            };
            (body.clone(), 0, body, 0, false, false)
        });
        let start_node = if s_text {
            self.text_wrapper(&sp.clone())
        } else {
            self.element_wrapper(&sp.clone())
        };
        let end_node = if e_text {
            self.text_wrapper(&ep.clone())
        } else {
            self.element_wrapper(&ep.clone())
        };
        let common = {
            // Nearest common ancestor path (string prefix on
            // path segments).
            let mut a: Vec<&str> = sp.split('/').filter(|s| !s.is_empty()).collect();
            let b: Vec<&str> = ep.split('/').filter(|s| !s.is_empty()).collect();
            let mut common_len = 0;
            while common_len < a.len() && common_len < b.len()
                && a[common_len] == b[common_len]
            {
                common_len += 1;
            }
            a.truncate(common_len);
            let cp = a.join("/");
            // If the common path is a text node, step up.
            if s_text && sp == ep {
                match parent_path(&sp) {
                    Some(p) => self.element_wrapper(&p),
                    None => start_node.clone(),
                }
            } else if cp.is_empty() && !sp.is_empty() {
                self.element_wrapper("")
            } else {
                self.element_wrapper(&cp)
            }
        };
        let collapsed = sp == ep && so == eo;
        make_object(vec![
            (String::from("startContainer"), start_node),
            (String::from("startOffset"), Value::Number(so as f64)),
            (String::from("endContainer"), end_node),
            (String::from("endOffset"), Value::Number(eo as f64)),
            (String::from("commonAncestorContainer"), common),
            (String::from("collapsed"), Value::Boolean(collapsed)),
            (String::from("__sp"), Value::String(sp)),
            (String::from("__so"), Value::Number(so as f64)),
            (String::from("__ep"), Value::String(ep)),
            (String::from("__eo"), Value::Number(eo as f64)),
            (String::from("__s_text"), Value::Boolean(s_text)),
            (String::from("__e_text"), Value::Boolean(e_text)),
            (String::from("setStart"), native_fn("setStart", 0, native_range_method)),
            (String::from("setEnd"), native_fn("setEnd", 1, native_range_method)),
            (String::from("setStartBefore"), native_fn("setStartBefore", 2, native_range_method)),
            (String::from("setStartAfter"), native_fn("setStartAfter", 3, native_range_method)),
            (String::from("setEndBefore"), native_fn("setEndBefore", 4, native_range_method)),
            (String::from("setEndAfter"), native_fn("setEndAfter", 5, native_range_method)),
            (String::from("selectNode"), native_fn("selectNode", 6, native_range_method)),
            (String::from("selectNodeContents"), native_fn("selectNodeContents", 7, native_range_method)),
            (String::from("collapse"), native_fn("collapse", 8, native_range_method)),
            (String::from("cloneRange"), native_fn("cloneRange", 9, native_range_method)),
            (String::from("deleteContents"), native_fn("deleteContents", 10, native_range_method)),
            (String::from("extractContents"), native_fn("extractContents", 11, native_range_method)),
            (String::from("cloneContents"), native_fn("cloneContents", 12, native_range_method)),
            (String::from("insertNode"), native_fn("insertNode", 13, native_range_method)),
            (String::from("surroundContents"), native_fn("surroundContents", 14, native_range_method)),
            (String::from("toString"), native_fn("toString", 15, native_range_method)),
            (String::from("getBoundingClientRect"), native_fn("getBoundingClientRect", 16, native_range_method)),
            (String::from("getClientRects"), native_fn("getClientRects", 17, native_range_method)),
            (String::from("detach"), native_fn("detach", 18, native_range_method)),
        ])
    }

    fn make_tree_walker(&mut self, root: &Value, what: u32,
                        filter: Option<Value>) -> Value {
        let root_path = match root {
            Value::Object(o) => match &o.lock().dom {
                Some(DomRef::Element(p)) => p.clone(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        // Snapshot the node list (path, is_text) in document order.
        let mut nodes: Vec<(String, bool)> = Vec::new();
        fn collect(ctx: &JsContext, path: &str, what: u32,
                   out: &mut Vec<(String, bool)>) {
            for (p, is_text) in ctx.child_entries(path, true) {
                let show = if is_text { what & 4 != 0 } else { what & 1 != 0 };
                if show {
                    out.push((p.clone(), is_text));
                }
                if !is_text {
                    collect(ctx, &p, what, out);
                }
            }
        }
        collect(self, &root_path, what, &mut nodes);
        let node_values: Vec<Value> = nodes.iter().map(|(p, is_text)| {
            if *is_text {
                self.text_wrapper(&p.clone())
            } else {
                self.element_wrapper(&p.clone())
            }
        }).collect();
        let walker = make_object(vec![
            (String::from("root"), root.clone()),
            (String::from("currentNode"), root.clone()),
            (String::from("__nodes"), make_array(node_values)),
            (String::from("__index"), Value::Number(-1.0)),
            (String::from("nextNode"), native_fn("nextNode", 0, native_walker_method)),
            (String::from("previousNode"), native_fn("previousNode", 1, native_walker_method)),
            (String::from("firstChild"), native_fn("firstChild", 0, native_walker_method)),
            (String::from("nextSibling"), native_fn("nextSibling", 0, native_walker_method)),
        ]);
        let _ = filter;
        walker
    }

    /// document.execCommand: the subset the apps use. Operates
    /// on the current selection / focused element. Returns
    /// whether the command was handled.
    fn exec_command(&mut self, command: &str, value: Option<&str>) -> bool {
        let cmd = command.to_ascii_lowercase();
        match cmd.as_str() {
            "bold" | "italic" | "underline" | "strikethrough"
            | "subscript" | "superscript" => {
                let tag = match cmd.as_str() {
                    "bold" => "b",
                    "italic" => "i",
                    "underline" => "u",
                    "strikethrough" => "s",
                    "subscript" => "sub",
                    _ => "sup",
                };
                let now = !self.exec_state.get(&cmd).copied().unwrap_or(false);
                self.exec_state.insert(cmd.clone(), now);
                if now {
                    self.wrap_selection(tag);
                }
                true
            }
            "inserttext" => {
                self.insert_text_at_selection(value.unwrap_or(""));
                true
            }
            "inserthtml" => {
                let nodes = html::parse_fragment(value.unwrap_or(""));
                if let Some(path) = self.active_path.clone() {
                    self.with_element_mut(&path, |e| e.children.extend(nodes));
                    self.needs_rerender = true;
                }
                true
            }
            "selectall" => {
                if let Some(path) = self.active_path.clone() {
                    let len = self.with_element(&path, |e| {
                        html::text_content(e).chars().count()
                    }).unwrap_or(0);
                    self.selection = Some((path.clone(), 0, path, len, false, false));
                }
                true
            }
            "delete" | "forwarddelete" => {
                self.insert_text_at_selection("");
                true
            }
            "copy" => {
                self.clipboard = self.selection_text();
                true
            }
            "cut" => {
                self.clipboard = self.selection_text();
                self.insert_text_at_selection("");
                true
            }
            "paste" => {
                let text = self.clipboard.clone();
                self.insert_text_at_selection(&text);
                true
            }
            "formatblock" => {
                // Rename the focused block element's tag.
                if let (Some(path), Some(tag)) = (self.active_path.clone(), value) {
                    let tag = tag.trim_matches(|c| c == '<' || c == '>')
                        .to_ascii_lowercase();
                    if !tag.is_empty() {
                        self.with_element_mut(&path, |e| e.tag = tag);
                        self.needs_rerender = true;
                    }
                }
                true
            }
            "createlink" => {
                self.wrap_selection_attr("a", "href", value.unwrap_or(""));
                true
            }
            "removeformat" | "unlink" | "undo" | "redo"
            | "justifycenter" | "justifyleft" | "justifyright" | "justifyfull"
            | "insertorderedlist" | "insertunorderedlist" | "indent" | "outdent"
            | "fontname" | "fontsize" | "forecolor" | "backcolor"
            | "hilitecolor" | "inserthorizontalrule" | "insertparagraph"
            | "insertlinebreak" => {
                // Recognized but not applied (the rich-text app
                // has its own model for most of these; returning
                // true matches a browser that accepted it).
                true
            }
            _ => false,
        }
    }

    /// Wrap the selected text (single text node or element text)
    /// in an element with `tag`.
    fn wrap_selection(&mut self, tag: &str) {
        self.wrap_selection_attr(tag, "", "");
    }

    fn wrap_selection_attr(&mut self, tag: &str, attr_name: &str, attr_value: &str) {
        let Some((ap, ao, fp, fo, a_text, _)) = self.selection.clone() else {
            return;
        };
        if ap != fp || ao == fo {
            return;
        }
        let (start, end) = if ao < fo { (ao, fo) } else { (fo, ao) };
        if a_text {
            // Split the text node and wrap the middle.
            let full = self.text_node_text(&ap);
            let chars: Vec<char> = full.chars().collect();
            let start = start.min(chars.len());
            let end = end.min(chars.len());
            let before: String = chars[..start].iter().collect();
            let middle: String = chars[start..end].iter().collect();
            let after: String = chars[end..].iter().collect();
            if let Some((parent, idx)) = split_parent_index(&ap) {
                let mut wrapper = html::Element::new(tag);
                if !attr_name.is_empty() {
                    wrapper.attributes.push((String::from(attr_name), String::from(attr_value)));
                }
                wrapper.children.push(html::Node::Text(middle));
                self.with_element_mut(&parent, |p| {
                    if idx < p.children.len() {
                        p.children.remove(idx);
                        let mut at = idx;
                        if !before.is_empty() {
                            p.children.insert(at, html::Node::Text(before));
                            at += 1;
                        }
                        p.children.insert(at, html::Node::Element(wrapper));
                        at += 1;
                        if !after.is_empty() {
                            p.children.insert(at, html::Node::Text(after));
                        }
                    }
                });
                self.needs_rerender = true;
            }
        } else {
            // Element selection over its text: wrap whole text
            // when the range covers it, else append a wrapper.
            let full = self.with_element(&ap, |e| html::text_content(e)).unwrap_or_default();
            let chars: Vec<char> = full.chars().collect();
            let start = start.min(chars.len());
            let end = end.min(chars.len());
            let middle: String = chars[start..end].iter().collect();
            if middle.is_empty() {
                return;
            }
            let mut wrapper = html::Element::new(tag);
            if !attr_name.is_empty() {
                wrapper.attributes.push((String::from(attr_name), String::from(attr_value)));
            }
            wrapper.children.push(html::Node::Text(middle));
            self.with_element_mut(&ap, |e| {
                e.children.push(html::Node::Element(wrapper));
            });
            self.needs_rerender = true;
        }
    }

    fn insert_text_at_selection(&mut self, text: &str) {
        // Input/textarea focused: edit its value at the caret.
        if let Some(path) = self.active_path.clone() {
            let tag = self.with_element(&path, |e| e.tag.clone()).unwrap_or_default();
            if tag == "input" || tag == "textarea" {
                let wrapper = self.element_wrapper(&path);
                let start = self.get_member(&wrapper, "__sel_start")
                    .map(|v| v.to_number() as usize).unwrap_or(usize::MAX);
                let current = self.with_element(&path, |e| {
                    if e.tag == "textarea" {
                        html::text_content(e)
                    } else {
                        e.get_attr("value").unwrap_or("").to_string()
                    }
                }).unwrap_or_default();
                let chars: Vec<char> = current.chars().collect();
                let start = start.min(chars.len());
                let end = self.get_member(&wrapper, "__sel_end")
                    .map(|v| v.to_number() as usize).unwrap_or(start)
                    .clamp(start, chars.len());
                let mut out: String = chars[..start].iter().collect();
                out.push_str(text);
                out.extend(chars[end..].iter());
                if tag == "textarea" {
                    self.with_element_mut(&path, |e| html::set_text_content(e, &out));
                } else {
                    self.with_element_mut(&path, |e| html::set_attr(e, "value", &out));
                }
                let caret = start + text.chars().count();
                if let Value::Object(o) = &wrapper {
                    o.lock().set("__sel_start", Value::Number(caret as f64));
                    o.lock().set("__sel_end", Value::Number(caret as f64));
                }
                self.needs_rerender = true;
                return;
            }
        }
        // contentEditable / selection text node.
        if let Some((ap, ao, fp, fo, a_text, _)) = self.selection.clone() {
            if a_text && ap == fp {
                let full = self.text_node_text(&ap);
                let chars: Vec<char> = full.chars().collect();
                let (start, end) = if ao <= fo { (ao, fo) } else { (fo, ao) };
                let start = start.min(chars.len());
                let end = end.min(chars.len());
                let mut out: String = chars[..start].iter().collect();
                out.push_str(text);
                out.extend(chars[end..].iter());
                self.text_node_set(&ap, &out);
                let caret = start + text.chars().count();
                self.selection = Some((ap.clone(), caret, ap, caret, true, true));
                return;
            }
        }
        if let Some(path) = self.active_path.clone() {
            let t = String::from(text);
            self.with_element_mut(&path, |e| {
                e.children.push(html::Node::Text(t));
            });
            self.needs_rerender = true;
        }
    }

    /// Canvas 2D context for the canvas at `path` (cached on the
    /// element wrapper). Ops are recorded into
    /// `canvas_ops[path]` for the render slice.
    fn canvas_context(&mut self, path: &str) -> Value {
        let wrapper = self.element_wrapper(path);
        if let Value::Object(o) = &wrapper {
            let existing = o.lock().get("__ctx2d");
            if matches!(existing, Value::Object(_)) {
                return existing;
            }
        }
        self.canvas_ops.entry(String::from(path))
            .or_insert_with(|| Arc::new(Mutex::new(Vec::new())));
        let o = Arc::new(Mutex::new(JsObject::new()));
        o.lock().ctor = Some(String::from("CanvasRenderingContext2D"));
        {
            let mut borrowed = o.lock();
            borrowed.set("__canvas_path", Value::String(String::from(path)));
            borrowed.set("canvas", wrapper.clone());
            borrowed.set("fillStyle", Value::String(String::from("#000000")));
            borrowed.set("strokeStyle", Value::String(String::from("#000000")));
            borrowed.set("lineWidth", Value::Number(1.0));
            borrowed.set("font", Value::String(String::from("10px sans-serif")));
            borrowed.set("textAlign", Value::String(String::from("start")));
            borrowed.set("textBaseline", Value::String(String::from("alphabetic")));
            borrowed.set("globalAlpha", Value::Number(1.0));
            borrowed.set("globalCompositeOperation", Value::String(String::from("source-over")));
            borrowed.set("lineCap", Value::String(String::from("butt")));
            borrowed.set("lineJoin", Value::String(String::from("miter")));
            borrowed.set("shadowColor", Value::String(String::from("rgba(0, 0, 0, 0)")));
            borrowed.set("shadowBlur", Value::Number(0.0));
            borrowed.set("shadowOffsetX", Value::Number(0.0));
            borrowed.set("shadowOffsetY", Value::Number(0.0));
            for (name, kind) in [
                ("fillRect", 0u32), ("clearRect", 1), ("strokeRect", 2),
                ("fillText", 3), ("strokeText", 4), ("beginPath", 5),
                ("closePath", 6), ("moveTo", 7), ("lineTo", 8),
                ("arc", 9), ("arcTo", 10), ("ellipse", 11),
                ("rect", 12), ("roundRect", 13), ("fill", 14),
                ("stroke", 15), ("clip", 16), ("save", 17),
                ("restore", 18), ("translate", 19), ("rotate", 20),
                ("scale", 21), ("transform", 22), ("setTransform", 23),
                ("resetTransform", 24), ("drawImage", 25),
                ("measureText", 26), ("createLinearGradient", 27),
                ("createRadialGradient", 28), ("createPattern", 29),
                ("setLineDash", 30), ("getLineDash", 31),
                ("quadraticCurveTo", 32), ("bezierCurveTo", 33),
                ("isPointInPath", 34), ("getImageData", 35),
                ("putImageData", 36), ("createImageData", 37),
            ] {
                borrowed.set(name, native_fn(name, kind, native_canvas_method));
            }
        }
        let ctx_value = Value::Object(o);
        if let Value::Object(o) = &wrapper {
            o.lock().set("__ctx2d", ctx_value.clone());
        }
        ctx_value
    }
}

fn node_path_of(value: &Value) -> Option<(String, bool)> {
    match value {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::Element(p)) => Some((p.clone(), false)),
            Some(DomRef::TextNode(p)) => Some((p.clone(), true)),
            _ => None,
        },
        _ => None,
    }
}

fn native_selection_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    match kind {
        0 => {
            // getRangeAt(index)
            match ctx.selection.clone() {
                Some(sel) => Ok(ctx.make_range(Some(sel))),
                None => Err(JsErr::Throw(Value::String(String::from(
                    "IndexSizeError: No range in selection")))),
            }
        }
        1 => {
            ctx.selection = None;
            Ok(Value::Undefined)
        }
        2 => {
            // addRange(range)
            if let Some(range) = args.first() {
                let mut get = |k: &str| ctx.get_member(range, k).unwrap_or(Value::Undefined);
                ctx.selection = Some((
                    get("__sp").to_string(),
                    get("__so").to_number() as usize,
                    get("__ep").to_string(),
                    get("__eo").to_number() as usize,
                    matches!(get("__s_text"), Value::Boolean(true)),
                    matches!(get("__e_text"), Value::Boolean(true)),
                ));
            }
            Ok(Value::Undefined)
        }
        3 => {
            // collapse(node, offset)
            if let Some(node) = args.first() {
                if let Some((p, is_text)) = node_path_of(node) {
                    let offset = arg_num(&args, 1, 0.0) as usize;
                    ctx.selection = Some((p.clone(), offset, p, offset, is_text, is_text));
                }
            }
            Ok(Value::Undefined)
        }
        4 | 5 => {
            if let Some((ap, ao, fp, fo, at, ft)) = ctx.selection.clone() {
                ctx.selection = if kind == 4 {
                    Some((ap.clone(), ao, ap, ao, at, at))
                } else {
                    Some((fp.clone(), fo, fp, fo, ft, ft))
                };
            }
            Ok(Value::Undefined)
        }
        6 => {
            // selectAllChildren(node)
            if let Some(node) = args.first() {
                if let Some((p, _)) = node_path_of(node) {
                    let count = ctx.child_entries(&p, true).len();
                    ctx.selection = Some((p.clone(), 0, p, count, false, false));
                }
            }
            Ok(Value::Undefined)
        }
        7 => {
            // extend(node, offset)
            if let Some(node) = args.first() {
                if let (Some((ap, ao, _, _, at, _)), Some((p, is_text))) =
                    (ctx.selection.clone(), node_path_of(node))
                {
                    let offset = arg_num(&args, 1, 0.0) as usize;
                    ctx.selection = Some((ap, ao, p, offset, at, is_text));
                }
            }
            Ok(Value::Undefined)
        }
        8 => {
            // setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset)
            if let (Some(a), Some(f)) = (args.first(), args.get(2)) {
                if let (Some((ap, at)), Some((fp, ft))) =
                    (node_path_of(a), node_path_of(f))
                {
                    ctx.selection = Some((
                        ap, arg_num(&args, 1, 0.0) as usize,
                        fp, arg_num(&args, 3, 0.0) as usize, at, ft));
                }
            }
            Ok(Value::Undefined)
        }
        9 => {
            ctx.insert_text_at_selection("");
            ctx.selection = None;
            Ok(Value::Undefined)
        }
        10 => Ok(Value::Boolean(false)),
        _ => {
            let text = match &this {
                Value::Object(o) => o.lock().get("__text").to_string(),
                _ => String::new(),
            };
            Ok(Value::String(text))
        }
    }
}

fn range_state(ctx: &mut JsContext, range: &Value)
    -> (String, usize, String, usize, bool, bool)
{
    let mut get = |k: &str| ctx.get_member(range, k).unwrap_or(Value::Undefined);
    (
        get("__sp").to_string(),
        get("__so").to_number() as usize,
        get("__ep").to_string(),
        get("__eo").to_number() as usize,
        matches!(get("__s_text"), Value::Boolean(true)),
        matches!(get("__e_text"), Value::Boolean(true)),
    )
}

fn native_range_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let (sp, so, ep, eo, s_text, e_text) = range_state(ctx, &this);
    let set_state = |ctx: &mut JsContext,
                     sp: &str, so: usize, ep: &str, eo: usize,
                     s_text: bool, e_text: bool| {
        if let Value::Object(o) = &this {
            let mut borrowed = o.lock();
            borrowed.set("__sp", Value::String(String::from(sp)));
            borrowed.set("__so", Value::Number(so as f64));
            borrowed.set("__ep", Value::String(String::from(ep)));
            borrowed.set("__eo", Value::Number(eo as f64));
            borrowed.set("__s_text", Value::Boolean(s_text));
            borrowed.set("__e_text", Value::Boolean(e_text));
            borrowed.set("startOffset", Value::Number(so as f64));
            borrowed.set("endOffset", Value::Number(eo as f64));
            borrowed.set("collapsed", Value::Boolean(sp == ep && so == eo));
        }
        let _ = ctx;
    };
    match kind {
        0 | 1 => {
            // setStart(node, offset) / setEnd(node, offset)
            if let Some(node) = args.first() {
                if let Some((p, is_text)) = node_path_of(node) {
                    let offset = arg_num(&args, 1, 0.0) as usize;
                    if kind == 0 {
                        set_state(ctx, &p, offset, &ep, eo, is_text, e_text);
                        if let Value::Object(o) = &this {
                            o.lock().set("startContainer", node.clone());
                        }
                    } else {
                        set_state(ctx, &sp, so, &p, offset, s_text, is_text);
                        if let Value::Object(o) = &this {
                            o.lock().set("endContainer", node.clone());
                        }
                    }
                }
            }
            Ok(Value::Undefined)
        }
        2..=5 => {
            // setStartBefore/After, setEndBefore/After(node)
            if let Some(node) = args.first() {
                if let Some((p, _)) = node_path_of(node) {
                    if let Some((parent, idx)) = split_parent_index(&p) {
                        let at = if kind % 2 == 1 { idx + 1 } else { idx };
                        // kinds: 2 startBefore, 3 startAfter,
                        // 4 endBefore, 5 endAfter
                        if kind <= 3 {
                            set_state(ctx, &parent, at, &ep, eo, false, e_text);
                        } else {
                            set_state(ctx, &sp, so, &parent, at, s_text, false);
                        }
                    }
                }
            }
            Ok(Value::Undefined)
        }
        6 | 7 => {
            // selectNode / selectNodeContents(node)
            if let Some(node) = args.first() {
                if let Some((p, is_text)) = node_path_of(node) {
                    if kind == 7 {
                        let count = if is_text {
                            ctx.text_node_text(&p).chars().count()
                        } else {
                            ctx.child_entries(&p, true).len()
                        };
                        set_state(ctx, &p, 0, &p, count, is_text, is_text);
                    } else if let Some((parent, idx)) = split_parent_index(&p) {
                        set_state(ctx, &parent, idx, &parent, idx + 1, false, false);
                    }
                    if let Value::Object(o) = &this {
                        o.lock().set("startContainer", node.clone());
                        o.lock().set("endContainer", node.clone());
                        o.lock().set("commonAncestorContainer", node.clone());
                    }
                }
            }
            Ok(Value::Undefined)
        }
        8 => {
            let to_start = args.first().map(|v| v.is_truthy()).unwrap_or(false);
            if to_start {
                set_state(ctx, &sp, so, &sp, so, s_text, s_text);
            } else {
                set_state(ctx, &ep, eo, &ep, eo, e_text, e_text);
            }
            Ok(Value::Undefined)
        }
        9 => Ok(ctx.make_range(Some((sp, so, ep, eo, s_text, e_text)))),
        10 | 11 | 12 => {
            // deleteContents / extractContents / cloneContents:
            // single-text-node ranges are exact; element ranges
            // clear the common element's children in range.
            let fragment = {
                let elem = html::Element::new("#document-fragment");
                let id = ctx.next_detached;
                ctx.next_detached += 1;
                ctx.detached.insert(id, elem);
                ctx.element_wrapper(&alloc::format!("d{}", id))
            };
            if sp == ep && s_text {
                let full = ctx.text_node_text(&sp);
                let chars: Vec<char> = full.chars().collect();
                let start = so.min(chars.len());
                let end = eo.min(chars.len());
                let middle: String = chars[start..end].iter().collect();
                if kind != 12 {
                    let mut out: String = chars[..start].iter().collect();
                    out.extend(chars[end..].iter());
                    ctx.text_node_set(&sp, &out);
                }
                if kind != 10 {
                    if let Some((fp, _)) = node_path_of(&fragment) {
                        ctx.with_element_mut(&fp, |e| {
                            e.children.push(html::Node::Text(middle));
                        });
                    }
                }
            }
            Ok(fragment)
        }
        13 => {
            // insertNode(node) at range start.
            if let Some(node) = args.first().cloned() {
                if s_text {
                    if let Some((parent, idx)) = split_parent_index(&sp) {
                        dom_insert(ctx, &parent, Some(idx), &[node]);
                    }
                } else {
                    dom_insert(ctx, &sp, Some(so), &[node]);
                }
            }
            Ok(Value::Undefined)
        }
        14 => {
            // surroundContents(newParent): move range text in.
            if let Some(node) = args.first().cloned() {
                let text = ctx.selection_text();
                let _ = text;
                if sp == ep && s_text {
                    let full = ctx.text_node_text(&sp);
                    let chars: Vec<char> = full.chars().collect();
                    let start = so.min(chars.len());
                    let end = eo.min(chars.len());
                    let middle: String = chars[start..end].iter().collect();
                    if let Some((np, _)) = node_path_of(&node) {
                        ctx.with_element_mut(&np, |e| {
                            e.children.push(html::Node::Text(middle));
                        });
                    }
                    if let Some((parent, idx)) = split_parent_index(&sp) {
                        dom_insert(ctx, &parent, Some(idx), &[node]);
                    }
                }
            }
            Ok(Value::Undefined)
        }
        15 => {
            // toString(): selected text.
            let saved = ctx.selection.clone();
            ctx.selection = Some((sp, so, ep, eo, s_text, e_text));
            let text = ctx.selection_text();
            ctx.selection = saved;
            Ok(Value::String(text))
        }
        16 | 17 => {
            let path = if s_text {
                parent_path(&sp).unwrap_or_default()
            } else {
                sp.clone()
            };
            let (x, y, w, h) = ctx.element_rect(&path);
            let rect = make_object(vec![
                (String::from("x"), Value::Number(x)),
                (String::from("y"), Value::Number(y)),
                (String::from("left"), Value::Number(x)),
                (String::from("top"), Value::Number(y)),
                (String::from("right"), Value::Number(x + w)),
                (String::from("bottom"), Value::Number(y + h)),
                (String::from("width"), Value::Number(w)),
                (String::from("height"), Value::Number(h)),
            ]);
            if kind == 17 {
                Ok(make_array(vec![rect]))
            } else {
                Ok(rect)
            }
        }
        _ => Ok(Value::Undefined),
    }
}

fn native_walker_method(ctx: &mut JsContext, kind: u32, this: Value, _args: Vec<Value>) -> Result<Value, JsErr> {
    let _ = ctx;
    if let Value::Object(o) = &this {
        let (nodes, index) = {
            let borrowed = o.lock();
            let nodes = match borrowed.get("__nodes") {
                Value::Array(a) => a.lock().clone(),
                _ => Vec::new(),
            };
            (nodes, borrowed.get("__index").to_number() as i64)
        };
        let next = if kind == 0 { index + 1 } else { index - 1 };
        if next >= 0 && (next as usize) < nodes.len() {
            let node = nodes[next as usize].clone();
            o.lock().set("__index", Value::Number(next as f64));
            o.lock().set("currentNode", node.clone());
            return Ok(node);
        }
    }
    Ok(Value::Null)
}

// ---- canvas ----

/// Encode a canvas paint value for `CanvasOp.style`.
fn canvas_paint(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Object(o) => {
            let borrowed = o.lock();
            let grad = borrowed.get("__gradient").to_string();
            if grad.is_empty() || grad == "undefined" {
                return String::from("#000000");
            }
            let kind = if grad.contains("Radial") { "radial" } else { "linear" };
            let coords = match borrowed.get("__coords") {
                Value::Array(a) => a
                    .lock()
                    .iter()
                    .map(|v| alloc::format!("{}", v.to_number()))
                    .collect::<Vec<_>>()
                    .join(","),
                _ => String::new(),
            };
            let mut out = alloc::format!("canvas-gradient:{}:{}", kind, coords);
            if let Value::Array(stops) = borrowed.get("__stops") {
                for stop in stops.lock().iter() {
                    if let Value::Array(pair) = stop {
                        let pair = pair.lock();
                        if pair.len() >= 2 {
                            out.push_str(&alloc::format!(
                                ";{}:{}",
                                pair[0].to_number(),
                                pair[1].to_string()
                            ));
                        }
                    }
                }
            }
            out
        }
        _ => String::from("#000000"),
    }
}

fn mat_mul(m: [f64; 6], o: [f64; 6]) -> [f64; 6] {
    [
        m[0] * o[0] + m[2] * o[1],
        m[1] * o[0] + m[3] * o[1],
        m[0] * o[2] + m[2] * o[3],
        m[1] * o[2] + m[3] * o[3],
        m[0] * o[4] + m[2] * o[5] + m[4],
        m[1] * o[4] + m[3] * o[5] + m[5],
    ]
}

fn native_canvas_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let (path, fill_style, stroke_style, alpha, line_width, font, text_align, text_baseline) =
        match &this {
            Value::Object(o) => {
                let borrowed = o.lock();
                (
                    borrowed.get("__canvas_path").to_string(),
                    canvas_paint(&borrowed.get("fillStyle")),
                    canvas_paint(&borrowed.get("strokeStyle")),
                    borrowed.get("globalAlpha").to_number(),
                    borrowed.get("lineWidth").to_number(),
                    borrowed.get("font").to_string(),
                    borrowed.get("textAlign").to_string(),
                    borrowed.get("textBaseline").to_string(),
                )
            }
            _ => (
                String::new(),
                String::new(),
                String::new(),
                1.0,
                1.0,
                String::new(),
                String::new(),
                String::new(),
            ),
        };
    let names = [
        "fillRect", "clearRect", "strokeRect", "fillText", "strokeText",
        "beginPath", "closePath", "moveTo", "lineTo", "arc", "arcTo",
        "ellipse", "rect", "roundRect", "fill", "stroke", "clip",
        "save", "restore", "translate", "rotate", "scale", "transform",
        "setTransform", "resetTransform", "drawImage", "measureText",
        "createLinearGradient", "createRadialGradient", "createPattern",
        "setLineDash", "getLineDash", "quadraticCurveTo", "bezierCurveTo",
        "isPointInPath", "getImageData", "putImageData", "createImageData",
    ];
    let name = names.get(kind as usize).copied().unwrap_or("");
    // Special returns.
    match kind {
        26 => {
            // measureText(text)
            let text = arg_str(&args, 0);
            let size = font
                .split_whitespace()
                .find_map(|part| part.trim_end_matches("px").parse::<f64>().ok())
                .unwrap_or(10.0);
            let width = crate::browser::layout::measure_text_width(&text, size as f32) as f64;
            return Ok(make_object(vec![
                (String::from("width"), Value::Number(width)),
                (String::from("actualBoundingBoxAscent"), Value::Number(size * 0.8)),
                (String::from("actualBoundingBoxDescent"), Value::Number(size * 0.2)),
            ]));
        }
        27 | 28 => {
            // Gradients: keep coords + stops for render.
            let coords: Vec<Value> = args
                .iter()
                .filter(|a| matches!(a, Value::Number(_)))
                .cloned()
                .collect();
            return Ok(make_object(vec![
                (String::from("__gradient"), Value::String(String::from(name))),
                (String::from("__coords"), make_array(coords)),
                (String::from("addColorStop"), native_fn("addColorStop", 0, native_gradient_stop)),
            ]));
        }
        29 => return Ok(Value::Null),
        31 => return Ok(make_array(vec![])),
        34 => return Ok(Value::Boolean(false)),
        35 | 37 => {
            // getImageData / createImageData(w, h)
            let (w, h) = if kind == 35 {
                (arg_num(&args, 2, 0.0), arg_num(&args, 3, 0.0))
            } else {
                (arg_num(&args, 0, 0.0), arg_num(&args, 1, 0.0))
            };
            let count = (w.max(0.0) * h.max(0.0) * 4.0) as usize;
            let data = make_typed(2,
                Arc::new(Mutex::new(vec![0u8; count.min(64 * 1024 * 1024)])), 0, count);
            return Ok(make_object(vec![
                (String::from("width"), Value::Number(w)),
                (String::from("height"), Value::Number(h)),
                (String::from("data"), data),
            ]));
        }
        _ => {}
    }
    // Numeric args; booleans (arc anticlockwise) become 1/0 so
    // their position is preserved.
    let numeric: Vec<f64> = args
        .iter()
        .filter_map(|a| match a {
            Value::Number(n) => Some(*n),
            Value::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        })
        .collect();
    let (text, image) = if kind == 3 || kind == 4 {
        (arg_str(&args, 0), None)
    } else if kind == 25 {
        // drawImage source: snapshot decoded pixels when present.
        match args.first() {
            Some(Value::Object(o)) => match &o.lock().dom {
                Some(DomRef::Element(p)) => ctx
                    .with_element(p, |e| {
                        (
                            e.get_attr("src").unwrap_or("").to_string(),
                            e.image.clone(),
                        )
                    })
                    .unwrap_or_default(),
                _ => (String::new(), None),
            },
            _ => (String::new(), None),
        }
    } else {
        (String::new(), None)
    };
    let style = if name.starts_with("stroke") || name == "stroke" {
        stroke_style
    } else {
        fill_style
    };
    // Track the current transform; a full-canvas fill/clear at
    // identity starts a new frame, so drop the previous frame's
    // ops instead of replaying an ever-growing history (RAF games
    // would otherwise accumulate ops without bound).
    let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let (mat, stack) = ctx
        .canvas_transforms
        .entry(path.clone())
        .or_insert((identity, Vec::new()));
    let at_identity = mat
        .iter()
        .zip(identity.iter())
        .all(|(a, b)| (a - b).abs() < 0.001);
    match kind {
        17 => stack.push(*mat),
        18 => {
            if let Some(m) = stack.pop() {
                *mat = m;
            }
        }
        19 => {
            let (x, y) = (arg_num(&args, 0, 0.0), arg_num(&args, 1, 0.0));
            *mat = mat_mul(*mat, [1.0, 0.0, 0.0, 1.0, x, y]);
        }
        20 => {
            let a = arg_num(&args, 0, 0.0);
            let (s, c) = (sin_approx(a), sin_approx(a + core::f64::consts::FRAC_PI_2));
            *mat = mat_mul(*mat, [c, s, -s, c, 0.0, 0.0]);
        }
        21 => {
            let (x, y) = (arg_num(&args, 0, 1.0), arg_num(&args, 1, 1.0));
            *mat = mat_mul(*mat, [x, 0.0, 0.0, y, 0.0, 0.0]);
        }
        22 => {
            let m = [
                arg_num(&args, 0, 1.0),
                arg_num(&args, 1, 0.0),
                arg_num(&args, 2, 0.0),
                arg_num(&args, 3, 1.0),
                arg_num(&args, 4, 0.0),
                arg_num(&args, 5, 0.0),
            ];
            *mat = mat_mul(*mat, m);
        }
        23 => {
            *mat = [
                arg_num(&args, 0, 1.0),
                arg_num(&args, 1, 0.0),
                arg_num(&args, 2, 0.0),
                arg_num(&args, 3, 1.0),
                arg_num(&args, 4, 0.0),
                arg_num(&args, 5, 0.0),
            ];
        }
        24 => *mat = identity,
        _ => {}
    }
    let ops = ctx
        .canvas_ops
        .entry(path.clone())
        .or_insert_with(|| Arc::new(Mutex::new(Vec::new())))
        .clone();
    {
        let mut ops = ops.lock();
        if (kind == 0 || kind == 1) && at_identity && numeric.len() >= 4 {
            let (cw, ch) = ctx
                .with_element(&path, |e| {
                    (
                        e.get_attr("width")
                            .and_then(|v| v.parse::<f64>().ok())
                            .unwrap_or(300.0),
                        e.get_attr("height")
                            .and_then(|v| v.parse::<f64>().ok())
                            .unwrap_or(150.0),
                    )
                })
                .unwrap_or((300.0, 150.0));
            let (x, y, w, h) = (numeric[0], numeric[1], numeric[2], numeric[3]);
            if x <= 0.5 && y <= 0.5 && x + w >= cw - 0.5 && y + h >= ch - 0.5 {
                ops.clear();
            }
        }
        // Bound memory for draw-once-and-accumulate canvases.
        if ops.len() > 200_000 {
            ops.drain(..100_000);
        }
        ops.push(CanvasOp {
            kind: String::from(name),
            args: numeric,
            text,
            style,
            alpha: if alpha.is_nan() { 1.0 } else { alpha.clamp(0.0, 1.0) },
            line_width: if line_width.is_nan() || line_width <= 0.0 {
                1.0
            } else {
                line_width
            },
            font,
            text_align,
            text_baseline,
            image,
        });
    }
    ctx.needs_rerender = true;
    Ok(Value::Undefined)
}

fn native_gradient_stop(_ctx: &mut JsContext, _kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    if let Value::Object(o) = &this {
        let stops = o.lock().get("__stops");
        let entry = make_array(vec![
            Value::Number(arg_num(&args, 0, 0.0)),
            Value::String(arg_str(&args, 1)),
        ]);
        match stops {
            Value::Array(a) => a.lock().push(entry),
            _ => o.lock().set("__stops", make_array(vec![entry])),
        }
    }
    Ok(Value::Undefined)
}

// ---- FileReader / DOMParser / XMLSerializer ----

fn native_filereader_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    if kind == 4 {
        if let Value::Object(o) = &this {
            o.lock().set("readyState", Value::Number(2.0));
        }
        return Ok(Value::Undefined);
    }
    let blob = args.first().cloned().unwrap_or(Value::Undefined);
    let bytes = bytes_of_value(ctx, &blob);
    let result = match kind {
        0 | 3 => Value::String(String::from_utf8_lossy(&bytes).into_owned()),
        1 => {
            let mime = ctx.get_member(&blob, "type")
                .map(|v| v.to_string()).unwrap_or_default();
            let mime = if mime.is_empty() { String::from("application/octet-stream") } else { mime };
            Value::String(alloc::format!("data:{};base64,{}", mime, b64_encode(&bytes)))
        }
        _ => make_array_buffer(bytes),
    };
    if let Value::Object(o) = &this {
        let mut borrowed = o.lock();
        borrowed.set("readyState", Value::Number(2.0));
        borrowed.set("result", result);
    }
    // Fire load + loadend asynchronously (microtask), with an
    // event whose target is the reader.
    for event_name in ["load", "loadend"] {
        let handler = ctx.get_member(&this, &alloc::format!("on{}", event_name))
            .unwrap_or(Value::Undefined);
        if matches!(handler, Value::Function(_)) {
            let event = ctx.make_event(event_name, this.clone());
            ctx.microtasks.push_back(Microtask::Call {
                func: handler, args: vec![event],
            });
        }
        let listeners = match &this {
            Value::Object(o) => o.lock().get(&alloc::format!("__listeners_{}", event_name)),
            _ => Value::Undefined,
        };
        if let Value::Array(arr) = listeners {
            for f in arr.lock().clone() {
                let event = ctx.make_event(event_name, this.clone());
                ctx.microtasks.push_back(Microtask::Call { func: f, args: vec![event] });
            }
        }
    }
    Ok(Value::Undefined)
}

fn native_parser_method(ctx: &mut JsContext, _kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let text = arg_str(&args, 0);
    let mime = arg_str(&args, 1);
    let root = if mime.contains("xml") || mime.contains("svg") {
        // Parse as a fragment and wrap: XML roots keep their tag
        // (lowercased by the HTML tokenizer — noted limitation).
        let nodes = html::parse_fragment(&text);
        let mut found: Option<html::Element> = None;
        for node in nodes {
            if let html::Node::Element(e) = node {
                found = Some(e);
                break;
            }
        }
        match found {
            Some(e) => e,
            None => html::Element::new("parsererror"),
        }
    } else {
        match html::parse(text.as_bytes()) {
            Ok(doc) => doc.root,
            Err(_) => html::Element::new("html"),
        }
    };
    // The parsed root becomes a detached element; document-ish
    // props (documentElement/body/head/createElement/
    // getElementById) are synthesized for <html> roots in
    // dom_element_get, and element query methods scope to it.
    let is_html = root.tag == "html";
    let id = ctx.next_detached;
    ctx.next_detached += 1;
    ctx.detached.insert(id, root);
    let wrapper = ctx.element_wrapper(&alloc::format!("d{}", id));
    if !is_html {
        // XML document: documentElement is the root itself.
        if let Value::Object(o) = &wrapper {
            o.lock().set("documentElement", wrapper.clone());
        }
    }
    Ok(wrapper)
}

fn native_serializer_method(ctx: &mut JsContext, _kind: u32, _this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let node = args.first().cloned().unwrap_or(Value::Undefined);
    let out = match node_path_of(&node) {
        Some((path, false)) => ctx.with_element(&path, |e| html::serialize_element(e))
            .unwrap_or_default(),
        Some((path, true)) => ctx.text_node_text(&path),
        None => node.to_string(),
    };
    Ok(Value::String(out))
}

/// style.getPropertyValue (0) / setProperty (1) / removeProperty (2).
fn native_style_method(ctx: &mut JsContext, kind: u32, this: Value, args: Vec<Value>) -> Result<Value, JsErr> {
    let path = match &this {
        Value::Object(o) => match &o.lock().dom {
            Some(DomRef::Style(p)) => p.clone(),
            _ => match o.lock().get("__path") {
                Value::String(p) => p,
                _ => String::new(),
            },
        },
        _ => String::new(),
    };
    let name = arg_str(&args, 0);
    match kind {
        0 => Ok(ctx.style_get(&path, &name)),
        1 => {
            ctx.style_set(&path, &name, &arg_str(&args, 1));
            Ok(Value::Undefined)
        }
        _ => {
            let css = css_prop_name(&name);
            let old = ctx.style_get(&path, &name);
            ctx.with_element_mut(&path, |e| {
                e.computed_styles.retain(|(k, _)| k != &css);
            });
            ctx.needs_rerender = true;
            Ok(old)
        }
    }
}
