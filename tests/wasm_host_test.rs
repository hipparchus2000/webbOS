//! Host test harness for the WebAssembly interpreter
//! (`kernel/src/common/browser/wasm.rs`).
//!
//! Compiles standalone, no cargo / no kernel build needed:
//!   rustc -O --edition 2021 tests/wasm_host_test.rs -o /tmp/wasm_host_test
//!   /tmp/wasm_host_test          # all checks
//!   /tmp/wasm_host_test dump     # hex of the main fixture module
//!
//! No wat2wasm/wasm-tools exists on this machine, so fixture
//! modules are hand-assembled below with a tiny LEB128/section
//! builder; every body is annotated with its WAT equivalent.
//! Expected values are the spec results (the main fixture was
//! cross-checked against Node's WebAssembly engine during
//! development). Coverage: arithmetic (i32/i64/f64), structured
//! control flow incl. block params and br_table, recursion,
//! call_indirect + table, imported host function, start
//! function, mutable/immutable globals, linear memory
//! load/store/grow/size, active + passive data segments with
//! memory.init, traps (div-by-zero, unreachable, OOB,
//! trunc-overflow, fuel, call depth), and corrupt-module
//! handling (truncations, deterministic byte-flip fuzz of
//! load+instantiate, oversized locals/memory/table, deep
//! nesting, LEB overflow, section-order/count violations).
//! Type validation (slice 2) is covered by validation()
//! below: invalid modules fail load(), unreachable
//! polymorphism and friends load. Not covered here: the JS
//! bridge in js.rs/prelude.js (that needs the kernel/QEMU
//! probe) and SIMD/threads/GC/etc. (not implemented).

extern crate alloc;

#[macro_export]
macro_rules! println {
    ($($t:tt)*) => { ::std::println!($($t)*) };
}

mod browser {
    #[derive(Debug)]
    pub enum BrowserError {
        WasmError,
    }
    #[path = "../../kernel/src/common/browser/wasm.rs"]
    #[allow(dead_code)]
    pub mod wasm;
}

use browser::wasm::{self, Runtime, Value};

static mut CHECKS: u32 = 0;
fn check(cond: bool, what: &str) {
    unsafe { CHECKS += 1 }
    assert!(cond, "check failed: {}", what);
}

// ---- hand assembler -------------------------------------------

fn uleb(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut b = (n & 0x7f) as u8;
        n >>= 7;
        if n != 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            return out;
        }
    }
}
fn sleb(mut n: i64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut b = (n & 0x7f) as u8;
        n >>= 7;
        let sign = b & 0x40 != 0;
        if (n == 0 && !sign) || (n == -1 && sign) {
            out.push(b);
            return out;
        }
        b |= 0x80;
        out.push(b);
    }
}
fn section(id: u8, body: Vec<u8>) -> Vec<u8> {
    let mut out = vec![id];
    out.extend(uleb(body.len() as u64));
    out.extend(body);
    out
}
fn vec_of(items: Vec<Vec<u8>>) -> Vec<u8> {
    let mut out = uleb(items.len() as u64);
    for i in items {
        out.extend(i);
    }
    out
}
fn name(s: &str) -> Vec<u8> {
    let mut out = uleb(s.len() as u64);
    out.extend(s.as_bytes());
    out
}
const I32: u8 = 0x7f;
const I64: u8 = 0x7e;
const F64: u8 = 0x7c;
fn functype(params: &[u8], results: &[u8]) -> Vec<u8> {
    let mut out = vec![0x60];
    out.extend(uleb(params.len() as u64));
    out.extend(params);
    out.extend(uleb(results.len() as u64));
    out.extend(results);
    out
}
/// Function body: local groups (count,type) + instrs + end.
fn func(locals: &[(u32, u8)], instrs: &[u8]) -> Vec<u8> {
    let mut body = uleb(locals.len() as u64);
    for (n, t) in locals {
        body.extend(uleb(*n as u64));
        body.push(*t);
    }
    body.extend(instrs);
    body.push(0x0b);
    let mut out = uleb(body.len() as u64);
    out.extend(body);
    out
}
fn export(n: &str, kind: u8, idx: u32) -> Vec<u8> {
    let mut out = name(n);
    out.push(kind);
    out.extend(uleb(idx as u64));
    out
}
fn i32c(n: i32) -> Vec<u8> {
    let mut out = vec![0x41];
    out.extend(sleb(n as i64));
    out
}
fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

// Function indices in the main fixture.
const F_INC: u32 = 0; // imported env.inc
const F_ADD: u32 = 1;
const F_FIB: u32 = 2;

fn main_module() -> Vec<u8> {
    // Types: 0 (i32,i32)->i32, 1 (i32)->i32, 2 ()->i32,
    // 3 (f64)->f64, 4 (i64,i64)->i64, 5 ()->(),
    // 6 (f64,f64)->f64, 7 (f64)->i32
    let types = section(1, vec_of(vec![
        functype(&[I32, I32], &[I32]),
        functype(&[I32], &[I32]),
        functype(&[], &[I32]),
        functype(&[F64], &[F64]),
        functype(&[I64, I64], &[I64]),
        functype(&[], &[]),
        functype(&[F64, F64], &[F64]),
        functype(&[F64], &[I32]),
    ]));
    let mut imp = name("env");
    imp.extend(name("inc"));
    imp.push(0); // func
    imp.extend(uleb(1)); // type 1
    let imports = section(2, vec_of(vec![imp]));

    // Defined functions: (type, locals, instrs-without-end)
    let defs: Vec<(u32, Vec<(u32, u8)>, Vec<u8>)> = vec![
        // add: local.get 0; local.get 1; i32.add
        (0, vec![], cat(&[&[0x20, 0, 0x20, 1, 0x6a]])),
        // fib: if (result i32) (i32.lt_s (local.get 0) (i32.const 2))
        //   (then (local.get 0))
        //   (else (i32.add (call fib (i32.sub (local.get 0) (i32.const 1)))
        //                  (call fib (i32.sub (local.get 0) (i32.const 2)))))
        (1, vec![], cat(&[
            &[0x20, 0], &i32c(2), &[0x48, 0x04, I32, 0x20, 0, 0x05],
            &[0x20, 0], &i32c(1), &[0x6b, 0x10, F_FIB as u8],
            &[0x20, 0], &i32c(2), &[0x6b, 0x10, F_FIB as u8, 0x6a, 0x0b],
        ])),
        // sum_to (locals acc=1, i=2): i=1; block { loop {
        //   br_if 1 (i32.gt_s (local.get 2) (local.get 0));
        //   acc += i; i += 1; br 0 } } acc
        (1, vec![(2, I32)], cat(&[
            &i32c(1), &[0x21, 2, 0x02, 0x40, 0x03, 0x40],
            &[0x20, 2, 0x20, 0, 0x4a, 0x0d, 1],
            &[0x20, 1, 0x20, 2, 0x6a, 0x21, 1],
            &[0x20, 2], &i32c(1), &[0x6a, 0x21, 2, 0x0c, 0, 0x0b, 0x0b, 0x20, 1],
        ])),
        // classify: br_table 0 1 2 2 inside three nested blocks
        // under a (result i32) block; arms return 10/20, fall
        // through to 30. (return (i32.const N)) after block 0/1.
        (1, vec![], cat(&[
            &[0x02, I32, 0x02, 0x40, 0x02, 0x40, 0x02, 0x40, 0x20, 0],
            &[0x0e, 3, 0, 1, 2, 2, 0x0b],
            &i32c(10), &[0x0f, 0x0b],
            &i32c(20), &[0x0f, 0x0b],
            &i32c(30), &[0x0b],
        ])),
        // mem_store_load: i32.store (local.get 0) (local.get 1);
        //                 i32.load (local.get 0)
        (0, vec![], cat(&[&[0x20, 0, 0x20, 1, 0x36, 0, 0, 0x20, 0, 0x28, 0, 0]])),
        // mem_grow: memory.grow (local.get 0)
        (1, vec![], vec![0x20, 0, 0x40, 0]),
        // mem_size: memory.size
        (2, vec![], vec![0x3f, 0]),
        // data_byte: i32.load8_u (local.get 0)
        (1, vec![], vec![0x20, 0, 0x2d, 0, 0]),
        // counter: global.set 0 (i32.add (global.get 0) (i32.const 1));
        //          global.get 0
        (2, vec![], cat(&[&[0x23, 0], &i32c(1), &[0x6a, 0x24, 0, 0x23, 0]])),
        // call_indirect_fib: call_indirect (type 1) (local.get 0) (i32.const 0)
        (1, vec![], cat(&[&[0x20, 0], &i32c(0), &[0x11, 1, 0]])),
        // div: i32.div_s
        (0, vec![], vec![0x20, 0, 0x20, 1, 0x6d]),
        // boom: unreachable
        (2, vec![], vec![0x00]),
        // fsqrt / fnearest: f64.sqrt / f64.nearest
        (3, vec![], vec![0x20, 0, 0x9f]),
        (3, vec![], vec![0x20, 0, 0x9e]),
        // fmin: f64.min
        (6, vec![], vec![0x20, 0, 0x20, 1, 0xa4]),
        // i64mul: i64.mul
        (4, vec![], vec![0x20, 0, 0x20, 1, 0x7e]),
        // trunc: i32.trunc_f64_s (local.get 0)
        (7, vec![], vec![0x20, 0, 0xaa]),
        // use_import: call env.inc (local.get 0)
        (1, vec![], vec![0x20, 0, 0x10, F_INC as u8]),
        // start: global.set 0 (i32.const 100)
        (5, vec![], cat(&[&i32c(100), &[0x24, 0]])),
        // oob: i32.load (i32.const 10_000_000)
        (2, vec![], cat(&[&i32c(10_000_000), &[0x28, 0, 0]])),
        // forever: loop { br 0 } i32.const 0
        (2, vec![], cat(&[&[0x03, 0x40, 0x0c, 0, 0x0b], &i32c(0)])),
        // recurse: call recurse  (its own index, filled below)
        (2, vec![], vec![0x10, 0]), // patched after counting
        // passive_init: memory.init 1 (i32.const 2000) (i32.const 0)
        //   (i32.const 4); i32.load8_u (i32.const 2001)
        (2, vec![], cat(&[
            &i32c(2000), &i32c(0), &i32c(4),
            &[0xfc, 8, 1, 0],
            &i32c(2001), &[0x2d, 0, 0],
        ])),
    ];
    let recurse_idx = F_ADD + 21; // defs[21] is recurse
    let mut defs = defs;
    defs[21].2 = vec![0x10, recurse_idx as u8];

    let funcs = section(3, vec_of(
        defs.iter().map(|d| uleb(d.0 as u64)).collect()));
    // table: 1 table, funcref, min 2
    let tables = section(4, vec_of(vec![vec![0x70, 0, 2]]));
    // memory: 1 memory, min 1 max 4
    let memories = section(5, vec_of(vec![vec![1, 1, 4]]));
    // globals: g0 mut i32 = 41, g1 const i32 = 7
    let mut g0 = vec![I32, 1];
    g0.extend(i32c(41));
    g0.push(0x0b);
    let mut g1 = vec![I32, 0];
    g1.extend(i32c(7));
    g1.push(0x0b);
    let globals = section(6, vec_of(vec![g0, g1]));

    let names = [
        "add", "fib", "sum_to", "classify", "mem_store_load",
        "mem_grow", "mem_size", "data_byte", "counter",
        "call_indirect_fib", "div", "boom", "fsqrt", "fnearest",
        "fmin", "i64mul", "trunc", "use_import", "start_fn",
        "oob", "forever", "recurse", "passive_init",
    ];
    assert_eq!(names.len(), defs.len());
    let mut exports: Vec<Vec<u8>> = names.iter().enumerate()
        .map(|(i, n)| export(n, 0, F_ADD + i as u32)).collect();
    exports.push(export("mem", 2, 0));
    exports.push(export("tbl", 1, 0));
    exports.push(export("counter_global", 3, 0));
    let exports = section(7, vec_of(exports));
    let start = section(8, uleb((F_ADD + 18) as u64));
    // elem: active, offset 0, [fib]
    let mut elem = vec![0];
    elem.extend(i32c(0));
    elem.push(0x0b);
    elem.extend(vec_of(vec![uleb(F_FIB as u64)]));
    let elems = section(9, vec_of(vec![elem]));
    // data-count: 2
    let datacount = section(12, uleb(2));
    let code = section(10, vec_of(
        defs.iter().map(|d| func(&d.1, &d.2)).collect()));
    // data: active "ABCD" at 100; passive "WXYZ"
    let mut d0 = vec![0];
    d0.extend(i32c(100));
    d0.push(0x0b);
    d0.extend(uleb(4));
    d0.extend(b"ABCD");
    let mut d1 = vec![1];
    d1.extend(uleb(4));
    d1.extend(b"WXYZ");
    let data = section(11, vec_of(vec![d0, d1]));

    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    for s in [types, imports, funcs, tables, memories, globals,
              exports, start, elems, datacount, code, data] {
        m.extend(s);
    }
    m
}

/// Minimal valid module: (func (export "add") (param i32 i32)
/// (result i32) i32.add (local.get 0) (local.get 1)).
fn tiny_module() -> Vec<u8> {
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(1, vec_of(vec![functype(&[I32, I32], &[I32])])));
    m.extend(section(3, vec_of(vec![uleb(0)])));
    m.extend(section(7, vec_of(vec![export("add", 0, 0)])));
    m.extend(section(10, vec_of(vec![
        func(&[], &[0x20, 0, 0x20, 1, 0x6a])])));
    m
}

/// Modules a validating engine rejects at compile time;
/// since slice 2 ours rejects them at load too. `kind`: 0 = branch out of a
/// param/result block leaving junk below the result, then a
/// stack underflow; 1 = global.set on an immutable global;
/// 2 = local.set out of range.
fn invalid_module(kind: u8) -> Vec<u8> {
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    let (ty, body) = match kind {
        0 => (functype(&[I32], &[I32]), cat(&[
            &[0x20, 0, 0x02, 0], &i32c(1), &[0x6a], &i32c(99),
            &[0x0c, 0, 0x0b, 0x6a],
        ])),
        1 => (functype(&[], &[I32]),
              cat(&[&i32c(1), &[0x24, 0], &i32c(0)])),
        _ => (functype(&[], &[I32]),
              cat(&[&i32c(1), &[0x21, 9], &i32c(0)])),
    };
    m.extend(section(1, vec_of(vec![ty])));
    m.extend(section(3, vec_of(vec![uleb(0)])));
    if kind == 1 {
        let mut g = vec![I32, 0];
        g.extend(i32c(7));
        g.push(0x0b);
        m.extend(section(6, vec_of(vec![g])));
    }
    m.extend(section(7, vec_of(vec![export("f", 0, 0)])));
    m.extend(section(10, vec_of(vec![func(&[], &body)])));
    m
}

fn instantiate(bytes: &[u8]) -> Runtime {
    let module = wasm::load(bytes).expect("load");
    Runtime::new(module, vec![]).expect("instantiate")
}

fn call(rt: &mut Runtime, name: &str, args: Vec<Value>)
    -> Result<Vec<Value>, browser::BrowserError>
{
    let mut host = |idx: usize, args: Vec<Value>| {
        assert_eq!(idx, 0, "only env.inc is imported");
        match args[0] {
            Value::I32(n) => Ok(vec![Value::I32(n + 1)]),
            _ => panic!("inc arg type"),
        }
    };
    rt.call_export(name, args, &mut host)
}
fn call_i32(rt: &mut Runtime, name: &str, args: &[i32]) -> i32 {
    let args: Vec<Value> = args.iter().map(|n| Value::I32(*n)).collect();
    match call(rt, name, args).expect("call")[0] {
        Value::I32(n) => n,
        v => panic!("{} returned {:?}", name, v),
    }
}
fn call_trap(rt: &mut Runtime, name: &str, args: Vec<Value>, what: &str) {
    check(call(rt, name, args).is_err(), what);
}

fn behaviour() {
    let bytes = main_module();
    let mut rt = instantiate(&bytes);
    check(call_i32(&mut rt, "add", &[19, 23]) == 42, "add");
    check(call_i32(&mut rt, "add", &[-1, 1]) == 0, "add neg");
    check(call_i32(&mut rt, "fib", &[15]) == 610, "fib recursion");
    check(call_i32(&mut rt, "sum_to", &[100]) == 5050, "loop sum");
    check(call_i32(&mut rt, "sum_to", &[0]) == 0, "loop zero");
    for (input, want) in [(0, 10), (1, 20), (2, 30), (99, 30)] {
        check(call_i32(&mut rt, "classify", &[input]) == want,
              "br_table");
    }
    check(call_i32(&mut rt, "use_import", &[41]) == 42, "host import");
    check(call_i32(&mut rt, "call_indirect_fib", &[10]) == 55,
          "call_indirect via table");
    // Data segment + memory.
    check(call_i32(&mut rt, "data_byte", &[100]) == b'A' as i32,
          "active data segment");
    check(call_i32(&mut rt, "data_byte", &[103]) == b'D' as i32,
          "active data segment end");
    check(call_i32(&mut rt, "mem_size", &[]) == 1, "memory.size");
    check(call_i32(&mut rt, "mem_store_load", &[16, 0x1234_5678])
          == 0x1234_5678, "store/load round trip");
    check(call_i32(&mut rt, "passive_init", &[]) == b'X' as i32,
          "memory.init passive segment");
    check(call_i32(&mut rt, "mem_grow", &[1]) == 1, "memory.grow old");
    check(call_i32(&mut rt, "mem_size", &[]) == 2, "size after grow");
    check(call_i32(&mut rt, "mem_grow", &[10]) == -1,
          "grow past maximum returns -1");
    // Globals + start: fresh instance counter starts at 41,
    // after run_start it is 100.
    check(call_i32(&mut rt, "counter", &[]) == 42, "counter pre-start");
    let mut host = |_: usize, _: Vec<Value>| Ok(vec![]);
    rt.run_start(&mut host).expect("start");
    check(call_i32(&mut rt, "counter", &[]) == 101, "start ran");
    check(call_i32(&mut rt, "counter", &[]) == 102, "counter persists");
    // Floats / i64 / conversions.
    let f = |rt: &mut Runtime, n: &str, a: f64| match
        call(rt, n, vec![Value::F64(a)]).expect("fcall")[0] {
        Value::F64(v) => v,
        v => panic!("{:?}", v),
    };
    check(f(&mut rt, "fsqrt", 2.0) == std::f64::consts::SQRT_2,
          "f64.sqrt correctly rounded");
    check(f(&mut rt, "fnearest", 2.5) == 2.0, "nearest ties to even");
    check(f(&mut rt, "fnearest", 3.5) == 4.0, "nearest ties to even up");
    let neg = f(&mut rt, "fnearest", -0.5);
    check(neg == 0.0 && neg.is_sign_negative(), "nearest keeps -0");
    let mn = call(&mut rt, "fmin",
                  vec![Value::F64(0.0), Value::F64(-0.0)]).unwrap();
    check(matches!(mn[0], Value::F64(v) if v == 0.0 && v.is_sign_negative()),
          "f64.min(+0,-0) = -0");
    let prod = call(&mut rt, "i64mul",
                    vec![Value::I64(1 << 40), Value::I64(1 << 20)]).unwrap();
    check(matches!(prod[0], Value::I64(v) if v == 1 << 60), "i64.mul");
    check(call_i32(&mut rt, "div", &[-7, 2]) == -3, "div_s truncates");
    // Traps.
    call_trap(&mut rt, "div", vec![Value::I32(1), Value::I32(0)],
              "div by zero traps");
    call_trap(&mut rt, "div",
              vec![Value::I32(i32::MIN), Value::I32(-1)],
              "div overflow traps");
    call_trap(&mut rt, "boom", vec![], "unreachable traps");
    call_trap(&mut rt, "oob", vec![], "OOB load traps");
    call_trap(&mut rt, "trunc", vec![Value::F64(f64::NAN)],
              "trunc NaN traps");
    call_trap(&mut rt, "trunc", vec![Value::F64(3.0e9)],
              "trunc overflow traps");
    // Invalid modules (Node/V8 reject these at compile time;
    // since slice 2, so do we — see invalid_module).
    check(wasm::load(&invalid_module(0)).is_err(),
          "branch junk module rejected at load");
    check(wasm::load(&invalid_module(1)).is_err(),
          "global.set on immutable rejected at load");
    check(wasm::load(&invalid_module(2)).is_err(),
          "local.set out of range rejected at load");
    call_trap(&mut rt, "recurse", vec![], "call depth traps");
    // Fuel: small budget traps the infinite loop quickly, and
    // the instance still works afterwards (budget resets per
    // top-level call).
    rt.set_fuel_budget(10_000);
    call_trap(&mut rt, "forever", vec![], "fuel exhaustion traps");
    rt.set_fuel_budget(200_000_000);
    check(call_i32(&mut rt, "add", &[1, 2]) == 3,
          "instance usable after fuel trap");
}

fn corrupt() {
    let tiny = tiny_module();
    check(wasm::load(&tiny).is_ok(), "tiny module loads");
    let mut rt = instantiate(&tiny);
    check(call_i32(&mut rt, "add", &[2, 3]) == 5, "tiny add");

    check(wasm::load(&[]).is_err(), "empty rejected");
    check(wasm::load(b"\0asm").is_err(), "short header rejected");
    let mut bad = tiny.clone();
    bad[1] = b'X';
    check(wasm::load(&bad).is_err(), "bad magic rejected");
    let mut bad = tiny.clone();
    bad[4] = 2;
    check(wasm::load(&bad).is_err(), "bad version rejected");

    // Every truncation of both fixtures: must not panic.
    // (A cut exactly on a section boundary may still load as a
    // smaller module; that is fine.)
    for fixture in [tiny.clone(), main_module()] {
        for cut in 0..fixture.len() {
            let _ = wasm::load(&fixture[..cut]);
        }
        check(true, "truncations do not panic");
    }

    // Deterministic byte-flip fuzz: load + instantiate must
    // never panic or hang. (Bodies are not called: a mutated
    // body may loop, which fuel bounds but slowly.)
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut loaded = 0u32;
    for _ in 0..4000 {
        let mut m = tiny.clone();
        for _ in 0..1 + (next() % 4) {
            let i = (next() as usize) % m.len();
            m[i] = next() as u8;
        }
        if let Ok(module) = wasm::load(&m) {
            loaded += 1;
            let _ = Runtime::new(module, vec![]);
        }
    }
    check(true, "byte-flip fuzz does not panic");
    println!("fuzz: {}/4000 mutations still loaded", loaded);

    // Oversized locals: one group claiming 4 billion locals.
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(1, vec_of(vec![functype(&[], &[])])));
    m.extend(section(3, vec_of(vec![uleb(0)])));
    let mut body = uleb(1); // one local group
    body.extend(uleb(0xffff_ffff));
    body.push(I32);
    body.push(0x0b);
    let mut code = uleb(body.len() as u64);
    code.extend(body);
    m.extend(section(10, vec_of(vec![code])));
    check(wasm::load(&m).is_err(), "huge locals rejected");

    // Deep nesting: 300 nested blocks.
    let mut instrs = Vec::new();
    for _ in 0..300 {
        instrs.extend([0x02, 0x40]);
    }
    for _ in 0..300 {
        instrs.push(0x0b);
    }
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(1, vec_of(vec![functype(&[], &[])])));
    m.extend(section(3, vec_of(vec![uleb(0)])));
    m.extend(section(10, vec_of(vec![func(&[], &instrs)])));
    check(wasm::load(&m).is_err(), "deep nesting rejected");

    // LEB overflow: i64.const with 11 continuation bytes.
    let mut instrs = vec![0x42];
    instrs.extend([0xff; 11]);
    instrs.push(0x1a); // drop
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(1, vec_of(vec![functype(&[], &[])])));
    m.extend(section(3, vec_of(vec![uleb(0)])));
    m.extend(section(10, vec_of(vec![func(&[], &instrs)])));
    check(wasm::load(&m).is_err(), "LEB overflow rejected");

    // Section order: code before function section.
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(1, vec_of(vec![functype(&[], &[])])));
    m.extend(section(10, vec_of(vec![func(&[], &[])])));
    m.extend(section(3, vec_of(vec![uleb(0)])));
    check(wasm::load(&m).is_err(), "section order enforced");

    // Code/function count mismatch.
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(1, vec_of(vec![functype(&[], &[])])));
    m.extend(section(3, vec_of(vec![uleb(0), uleb(0)])));
    m.extend(section(10, vec_of(vec![func(&[], &[])])));
    check(wasm::load(&m).is_err(), "code count mismatch rejected");

    // Export index out of range.
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(1, vec_of(vec![functype(&[], &[])])));
    m.extend(section(3, vec_of(vec![uleb(0)])));
    m.extend(section(7, vec_of(vec![export("x", 0, 9)])));
    m.extend(section(10, vec_of(vec![func(&[], &[])])));
    check(wasm::load(&m).is_err(), "export index checked");

    // Memory declaring more than the appliance cap loads but
    // fails instantiation (no multi-GiB allocation attempt).
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(5, vec_of(vec![cat(&[&[0], &uleb(65536)])])));
    let module = wasm::load(&m).expect("huge memory module loads");
    check(Runtime::new(module, vec![]).is_err(),
          "huge memory fails instantiation");
    // Table likewise.
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(4, vec_of(vec![
        cat(&[&[0x70, 0], &uleb(100_000_000)])])));
    let module = wasm::load(&m).expect("huge table module loads");
    check(Runtime::new(module, vec![]).is_err(),
          "huge table fails instantiation");
    // Two memories: multi-memory not supported, rejected.
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(5, vec_of(vec![vec![0, 1], vec![0, 1]])));
    check(wasm::load(&m).is_err(), "multi-memory rejected");
}


// ---- type validation (slice 2) --------------------------------
// Invalid modules must fail load() (WebAssembly.validate
// false), valid-but-tricky ones (unreachable polymorphism,
// block params, br_table, typed select) must load. Cases
// cross-checked against Node/V8 during development.

/// One type, one defined function of that type, exported "f",
/// plus optional extra sections (already in spec order,
/// inserted between function and export sections — callers
/// pass table/memory/global sections only).
fn mod1(ty: Vec<u8>, extra: Vec<Vec<u8>>, body: &[u8]) -> Vec<u8> {
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    m.extend(section(1, vec_of(vec![ty])));
    m.extend(section(3, vec_of(vec![uleb(0)])));
    for s in extra {
        m.extend(s);
    }
    m.extend(section(7, vec_of(vec![export("f", 0, 0)])));
    m.extend(section(10, vec_of(vec![func(&[], body)])));
    m
}
fn mem1() -> Vec<u8> {
    section(5, vec_of(vec![vec![0, 1]])) // memory 1 page
}
fn table1() -> Vec<u8> {
    section(4, vec_of(vec![vec![0x70, 0, 1]])) // table funcref 1
}
fn rejects(bytes: &[u8], what: &str) {
    check(wasm::load(bytes).is_err(), what);
}
fn accepts(bytes: &[u8], what: &str) {
    check(wasm::load(bytes).is_ok(), what);
}

fn validation() {
    let ii = || functype(&[I32], &[I32]);
    let vi = || functype(&[], &[I32]);
    // Result / operand type mismatches and stack shape.
    rejects(&mod1(vi(), vec![], &[0x44, 0, 0, 0, 0, 0, 0, 0xf0, 0x3f]),
            "f64 result for i32 function rejected");
    rejects(&mod1(vi(), vec![], &cat(&[&i32c(1), &[0x6a]])),
            "stack underflow rejected");
    rejects(&mod1(vi(), vec![], &cat(&[&i32c(1), &i32c(2)])),
            "extra value left on stack rejected");
    rejects(&mod1(vi(), vec![], &[]), "missing result rejected");
    rejects(&mod1(ii(), vec![], &[0x20, 3]),
            "local.get out of range rejected");
    rejects(&mod1(functype(&[I64], &[I32]), vec![],
                  &cat(&[&i32c(1), &[0x21, 0, 0x20, 0, 0xa7]])),
            "local.set type mismatch rejected");
    rejects(&mod1(vi(), vec![], &[0x10, 7]),
            "call unknown function rejected");
    rejects(&mod1(vi(), vec![], &cat(&[&i32c(1), &[0x10, 0]])),
            "call argument count rejected");
    rejects(&mod1(vi(), vec![], &[0x42, 1, 0x42, 2, 0x6a, 0xa7]),
            "i32.add on i64 operands rejected");
    // Control flow.
    rejects(&mod1(vi(), vec![], &cat(&[&i32c(1), &[0x0c, 3]])),
            "br depth out of range rejected");
    rejects(&mod1(vi(), vec![],
                  &[0x02, I32, 0x42, 1, 0x0c, 0, 0x0b]),
            "br value type mismatch rejected");
    rejects(&mod1(vi(), vec![], &cat(&[
        &[0x02, I32, 0x02, 0x40], &i32c(0),
        &[0x0e, 1, 0, 1], &i32c(1), &[0x0b, 0x0b],
    ])), "br_table arity mismatch rejected");
    rejects(&mod1(vi(), vec![],
                  &[0x42, 1, 0x04, I32, 0x41, 1, 0x05, 0x41, 2, 0x0b]),
            "if condition must be i32");
    rejects(&mod1(vi(), vec![],
                  &[0x41, 1, 0x04, I32, 0x41, 1, 0x0b]),
            "if with result needs else");
    rejects(&mod1(vi(), vec![],
                  &[0x41, 1, 0x04, I32, 0x41, 1, 0x05, 0x42, 2, 0x0b]),
            "else branch type mismatch rejected");
    rejects(&mod1(vi(), vec![],
                  &[0x42, 1, 0x02, 0, 0x1a, 0x41, 1, 0x0b]),
            "block param type mismatch rejected");
    // select.
    rejects(&mod1(vi(), vec![],
                  &[0xd0, 0x70, 0xd0, 0x70, 0x41, 1, 0x1b, 0xd1]),
            "untyped select on funcref rejected");
    rejects(&mod1(vi(), vec![],
                  &[0x41, 1, 0x42, 2, 0x41, 1, 0x1b]),
            "select operand mismatch rejected");
    rejects(&mod1(vi(), vec![],
                  &[0x41, 1, 0x41, 2, 0x41, 1, 0x1c, 1, I64, 0xa7]),
            "typed select type mismatch rejected");
    accepts(&mod1(vi(), vec![],
                  &[0x41, 1, 0x41, 2, 0x41, 1, 0x1c, 1, I32]),
            "typed select accepted");
    // Memory / table / globals.
    rejects(&mod1(vi(), vec![], &[0x41, 0, 0x28, 0, 0]),
            "load without memory rejected");
    rejects(&mod1(vi(), vec![mem1()], &[0x41, 0, 0x28, 3, 0]),
            "over-aligned load rejected");
    accepts(&mod1(vi(), vec![mem1()], &[0x41, 0, 0x28, 2, 0]),
            "naturally aligned load accepted");
    rejects(&mod1(functype(&[], &[]), vec![mem1()],
                  &[0x41, 0, 0x42, 1, 0x36, 0, 0]),
            "store value type mismatch rejected");
    rejects(&mod1(vi(), vec![mem1()], &[0x44, 0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0]),
            "memory.grow arg must be i32");
    rejects(&mod1(vi(), vec![], &[0x41, 0, 0x11, 0, 0]),
            "call_indirect without table rejected");
    rejects(&mod1(vi(), vec![table1()], &[0x41, 0, 0x11, 9, 0]),
            "call_indirect type index rejected");
    rejects(&mod1(vi(), vec![], &[0x41, 0, 0x25, 0, 0xd1]),
            "table.get without table rejected");
    rejects(&mod1(vi(), vec![], &[0x23, 0]),
            "global.get out of range rejected");
    // References.
    accepts(&mod1(vi(), vec![], &[0xd2, 0, 0xd1]),
            "ref.func of exported function accepted");
    {
        // Second function neither exported nor in an elem
        // segment: ref.func of it is invalid.
        let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
        m.extend(section(1, vec_of(vec![vi()])));
        m.extend(section(3, vec_of(vec![uleb(0), uleb(0)])));
        m.extend(section(7, vec_of(vec![export("f", 0, 0)])));
        m.extend(section(10, vec_of(vec![
            func(&[], &[0xd2, 1, 0xd1]),
            func(&[], &i32c(1)),
        ])));
        rejects(&m, "ref.func of undeclared function rejected");
    }
    rejects(&mod1(vi(), vec![], &[0x41, 0, 0xd1]),
            "ref.is_null on i32 rejected");
    accepts(&mod1(vi(), vec![table1()],
                  &[0x41, 0, 0x25, 0, 0xd1]),
            "table.get + ref.is_null accepted");
    // Duplicate exports.
    {
        let mut m = vec![0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
        m.extend(section(1, vec_of(vec![vi()])));
        m.extend(section(3, vec_of(vec![uleb(0)])));
        m.extend(section(7, vec_of(vec![
            export("f", 0, 0), export("f", 0, 0)])));
        m.extend(section(10, vec_of(vec![func(&[], &i32c(1))])));
        rejects(&m, "duplicate export rejected");
    }
    // Global initialiser must be a matching constant expr.
    {
        let mut g = vec![I32, 0];
        g.extend([0x42, 7, 0x0b]); // i64.const for i32 global
        rejects(&mod1(vi(), vec![section(6, vec_of(vec![g]))],
                      &[0x23, 0]),
                "global init type mismatch rejected");
        let mut g = vec![I32, 0];
        g.extend(cat(&[&i32c(1), &i32c(2), &[0x6a, 0x0b]]));
        rejects(&mod1(vi(), vec![section(6, vec_of(vec![g]))],
                      &[0x23, 0]),
                "non-constant global init rejected");
    }
    // memory.init needs a data-count section.
    rejects(&mod1(functype(&[], &[]), vec![mem1()],
                  &[0x41, 0, 0x41, 0, 0x41, 0, 0xfc, 8, 0, 0]),
            "memory.init without data count rejected");
    // Valid but tricky: unreachable polymorphism.
    accepts(&mod1(vi(), vec![], &[0x00, 0x6a]),
            "unreachable then i32.add accepted");
    accepts(&mod1(vi(), vec![], &[0x02, I32, 0x00, 0x0b]),
            "block result from unreachable accepted");
    accepts(&mod1(vi(), vec![],
                  &[0x02, I32, 0x00, 0x0c, 0, 0x0b]),
            "br after unreachable accepted");
    // Loop with param: br_if back to loop carries the param.
    accepts(&mod1(ii(), vec![], &cat(&[
        &[0x20, 0, 0x03, 0],          // loop (type 0: i32->i32)
        &[0x41, 1, 0x6b],             // i32.sub 1
        &[0x22, 0],                   // local.tee 0
        &[0x20, 0, 0x0d, 0],          // br_if 0 (carries i32)
        &[0x0b],
    ])), "loop param br_if accepted");
    // if with params and else.
    accepts(&mod1(ii(), vec![], &cat(&[
        &[0x20, 0, 0x20, 0, 0x04, 0], // if (type 0)
        &[0x41, 1, 0x6a, 0x05, 0x41, 2, 0x6a, 0x0b],
    ])), "if with param and else accepted");
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("dump") {
        for b in main_module() {
            print!("{:02x}", b);
        }
        println!();
        return;
    }
    behaviour();
    validation();
    corrupt();
    println!("wasm host test: {} checks passed", unsafe { CHECKS });
}
