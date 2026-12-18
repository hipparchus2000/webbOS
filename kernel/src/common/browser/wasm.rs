//! WebAssembly engine: binary parser + interpreter for the
//! core spec (numeric i32/i64/f32/f64, structured control,
//! tables, memories, globals, imports/exports, data/elem
//! segments, start function). No SIMD, threads, GC, tail
//! calls, multi-memory or exception handling — modules using
//! those fail to compile with a WasmError, honestly.
//!
//! Execution is fuel-bounded and call-depth-bounded so a
//! hostile or buggy module cannot wedge the appliance.
//! Imported functions are supplied by the host (the JS bridge
//! in js.rs) through a callback.
//!
//! Validation (slice 2, 18 Dec 2026): load() runs a full
//! type-validation pass for the supported instruction set —
//! operand-stack typing with unreachable polymorphism, control
//! frames, locals/globals/functions/tables/memories/data/elem
//! index spaces, constant expressions, alignment bounds,
//! duplicate exports and declared-function checks — so a
//! type-incorrect module fails compilation (WebAssembly.
//! validate returns false) instead of trapping or coercing at
//! run time. Execution still traps on bad memory access,
//! division by zero, unreachable, fuel and call depth.
//! Memory is capped at MAX_PAGES and tables at
//! MAX_TABLE_ELEMS for the appliance heap; growth past either
//! fails as the spec's -1. Imported memories/tables are not
//! supported (the JS layer raises LinkError), and neither are
//! multiple memories or tables (rejected at load).

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::browser::BrowserError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    I32,
    I64,
    F32,
    F64,
}

#[derive(Debug, Clone, Copy)]
pub enum Value {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
}

impl Value {
    pub fn value_type(&self) -> ValueType {
        match self {
            Value::I32(_) => ValueType::I32,
            Value::I64(_) => ValueType::I64,
            Value::F32(_) => ValueType::F32,
            Value::F64(_) => ValueType::F64,
        }
    }
    pub fn default_for(t: ValueType) -> Value {
        match t {
            ValueType::I32 => Value::I32(0),
            ValueType::I64 => Value::I64(0),
            ValueType::F32 => Value::F32(0.0),
            ValueType::F64 => Value::F64(0.0),
        }
    }
    fn as_i32(&self) -> i32 {
        match self {
            Value::I32(v) => *v,
            Value::I64(v) => *v as i32,
            Value::F32(v) => *v as i32,
            Value::F64(v) => *v as i32,
        }
    }
    fn as_i64(&self) -> i64 {
        match self {
            Value::I32(v) => *v as i64,
            Value::I64(v) => *v,
            Value::F32(v) => *v as i64,
            Value::F64(v) => *v as i64,
        }
    }
    fn as_f32(&self) -> f32 {
        match self {
            Value::I32(v) => *v as f32,
            Value::I64(v) => *v as f32,
            Value::F32(v) => *v,
            Value::F64(v) => *v as f32,
        }
    }
    fn as_f64(&self) -> f64 {
        match self {
            Value::I32(v) => *v as f64,
            Value::I64(v) => *v as f64,
            Value::F32(v) => *v as f64,
            Value::F64(v) => *v,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FuncType {
    pub params: Vec<ValueType>,
    pub results: Vec<ValueType>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    Func,
    Table,
    Mem,
    Global,
}

impl ExportKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExportKind::Func => "function",
            ExportKind::Table => "table",
            ExportKind::Mem => "memory",
            ExportKind::Global => "global",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Export {
    pub kind: ExportKind,
    pub idx: u32,
}

#[derive(Debug, Clone)]
pub struct Import {
    pub module: String,
    pub name: String,
    pub kind: ExportKind,
    /// Type index for functions; value type for globals.
    pub type_idx: u32,
    pub global_type: Option<(ValueType, bool)>,
    /// Limits for imported tables/memories.
    pub limits: Option<(u32, Option<u32>)>,
}

#[derive(Debug, Clone)]
pub enum BlockType {
    Empty,
    Val(ValueType),
    Func(u32),
}

#[derive(Debug, Clone)]
pub enum Instr {
    Unreachable,
    Nop,
    Block(BlockType, Vec<Instr>),
    Loop(BlockType, Vec<Instr>),
    /// (type, then, else, else-present)
    If(BlockType, Vec<Instr>, Vec<Instr>, bool),
    Br(u32),
    BrIf(u32),
    BrTable(Vec<u32>, u32),
    Return,
    Call(u32),
    /// (type index, table index)
    CallIndirect(u32, u32),
    Drop,
    /// Typed select carries its one result type.
    Select(Option<ValueType>),
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    TableGet(u32),
    TableSet(u32),
    /// (opcode, align-log2, offset) — opcode selects
    /// width/sign/type; align is validated against the
    /// natural alignment at load.
    Load(u8, u32, u32),
    Store(u8, u32, u32),
    MemorySize,
    MemoryGrow,
    Const(Value),
    /// Numeric opcode 0x45..=0xC4 (comparisons, arithmetic,
    /// conversions, reinterpret, sign-extend).
    Numeric(u8),
    /// 0xFC-prefixed: trunc_sat variants 0..=7, memory.init,
    /// data.drop, memory.copy, memory.fill.
    Misc(u32, u32, u32),
    RefNull,
    RefFunc(u32),
    RefIsNull,
}

#[derive(Debug, Clone)]
pub struct Function {
    pub type_idx: u32,
    pub locals: Vec<ValueType>,
    pub body: Vec<Instr>,
}

#[derive(Debug)]
pub struct Memory {
    pub min: u32,
    pub max: Option<u32>,
    pub data: Vec<u8>,
}

/// Appliance caps: 4096 pages = 256 MiB of linear memory and
/// 10M table entries. The spec allows 65536 pages (4 GiB),
/// which would not fit the heap beside everything else;
/// declaring more than the cap fails instantiation, growing
/// past it returns -1.
pub const MAX_PAGES: u32 = 4096;
pub const MAX_TABLE_ELEMS: u32 = 10_000_000;
/// Parser bounds so a corrupt/hostile module cannot drive
/// unbounded allocation or native-stack recursion.
const MAX_COUNT: u32 = 1_000_000;
const MAX_LOCALS: u32 = 100_000;
const MAX_NESTING: usize = 256;

impl Memory {
    pub fn new(min: u32, max: Option<u32>) -> Self {
        // Callers that accept untrusted modules must check
        // min <= MAX_PAGES first (Runtime::new does); clamp
        // here too so no path can attempt a multi-GiB alloc.
        let min = min.min(MAX_PAGES);
        Self { min, max, data: vec![0u8; (min as usize) * 65536] }
    }
    pub fn pages(&self) -> u32 {
        (self.data.len() / 65536) as u32
    }
    pub fn grow(&mut self, delta: u32) -> i32 {
        let old = self.pages();
        let new = old.saturating_add(delta);
        if new > MAX_PAGES || self.max.map(|m| new > m).unwrap_or(false) {
            return -1;
        }
        self.data.resize((new as usize) * 65536, 0);
        old as i32
    }
}

#[derive(Debug, Clone)]
pub struct Global {
    pub value_type: ValueType,
    pub mutable: bool,
    pub init: Vec<Instr>,
}

#[derive(Debug, Clone)]
pub struct DataSegment {
    pub memory_idx: u32,
    pub offset: Option<Vec<Instr>>, // None = passive
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct ElemSegment {
    pub table_idx: u32,
    pub offset: Option<Vec<Instr>>,
    pub funcs: Vec<u32>,
    /// Declarative segments (flag 3/7) exist only to declare
    /// functions for ref.func; table.init on one is invalid.
    pub declarative: bool,
}

#[derive(Clone)]
pub struct Module {
    pub version: u32,
    pub types: Vec<FuncType>,
    pub imports: Vec<Import>,
    /// Declared (defined) function type indices.
    pub func_types: Vec<u32>,
    pub functions: Vec<Function>,
    pub tables: Vec<(u32, Option<u32>)>,
    pub memories: Vec<(u32, Option<u32>)>,
    pub globals: Vec<Global>,
    pub exports: BTreeMap<String, Export>,
    pub export_order: Vec<String>,
    pub start: Option<u32>,
    pub elems: Vec<ElemSegment>,
    pub data: Vec<DataSegment>,
    /// Data-count section value, if present. memory.init /
    /// data.drop are only valid when it is.
    pub data_count: Option<u32>,
}

impl Module {
    pub fn import_count(&self, kind: ExportKind) -> usize {
        self.imports.iter().filter(|i| i.kind == kind).count()
    }
    pub fn func_type_of(&self, func_idx: u32) -> Option<&FuncType> {
        let imported: Vec<&Import> = self.imports.iter()
            .filter(|i| i.kind == ExportKind::Func).collect();
        if (func_idx as usize) < imported.len() {
            self.types.get(imported[func_idx as usize].type_idx as usize)
        } else {
            let di = func_idx as usize - imported.len();
            let ti = *self.func_types.get(di)?;
            self.types.get(ti as usize)
        }
    }
}

// ------------------------------------------------------------------
// Parser
// ------------------------------------------------------------------

struct Parser<'a> {
    data: &'a [u8],
    pos: usize,
    depth: usize,
}

type PResult<T> = Result<T, BrowserError>;

impl<'a> Parser<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, depth: 0 }
    }
    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }
    fn next(&mut self) -> PResult<u8> {
        let b = self.peek().ok_or(BrowserError::WasmError)?;
        self.pos += 1;
        Ok(b)
    }
    fn read_u32(&mut self) -> PResult<u32> {
        // At most 5 bytes; bits above bit 31 must be zero.
        let mut result = 0u64;
        for i in 0..5 {
            let byte = self.next()?;
            if i == 4 && byte & 0x70 != 0 {
                return Err(BrowserError::WasmError);
            }
            result |= ((byte & 0x7F) as u64) << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(result as u32);
            }
        }
        Err(BrowserError::WasmError)
    }
    fn read_count(&mut self) -> PResult<u32> {
        let n = self.read_u32()?;
        if n > MAX_COUNT {
            return Err(BrowserError::WasmError);
        }
        Ok(n)
    }
    fn read_i64(&mut self) -> PResult<i64> {
        // At most 10 bytes; the last may carry only bit 63
        // (plus sign-extension bits, which must agree).
        let mut result = 0i64;
        let mut shift = 0u32;
        for i in 0..10 {
            let byte = self.next()?;
            let low = (byte & 0x7F) as i64;
            if i == 9 && low != 0 && low != 0x7F {
                return Err(BrowserError::WasmError);
            }
            if shift < 64 {
                result |= low << shift;
            }
            shift += 7;
            if byte & 0x80 == 0 {
                if byte & 0x40 != 0 && shift < 64 {
                    result |= !0i64 << shift;
                }
                return Ok(result);
            }
        }
        Err(BrowserError::WasmError)
    }
    fn read_f32(&mut self) -> PResult<f32> {
        let mut b = [0u8; 4];
        for x in b.iter_mut() {
            *x = self.next()?;
        }
        Ok(f32::from_le_bytes(b))
    }
    fn read_f64(&mut self) -> PResult<f64> {
        let mut b = [0u8; 8];
        for x in b.iter_mut() {
            *x = self.next()?;
        }
        Ok(f64::from_le_bytes(b))
    }
    fn read_bytes(&mut self, len: usize) -> PResult<Vec<u8>> {
        if self.pos + len > self.data.len() {
            return Err(BrowserError::WasmError);
        }
        let out = self.data[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(out)
    }
    fn read_string(&mut self) -> PResult<String> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_bytes(len)?;
        String::from_utf8(bytes).map_err(|_| BrowserError::WasmError)
    }
    fn read_value_type(&mut self) -> PResult<ValueType> {
        match self.next()? {
            0x7F => Ok(ValueType::I32),
            0x7E => Ok(ValueType::I64),
            0x7D => Ok(ValueType::F32),
            0x7C => Ok(ValueType::F64),
            _ => Err(BrowserError::WasmError),
        }
    }
    fn read_limits(&mut self) -> PResult<(u32, Option<u32>)> {
        let flags = self.read_u32()?;
        if flags > 1 {
            // Shared memory / memory64: not supported.
            return Err(BrowserError::WasmError);
        }
        let min = self.read_u32()?;
        let max = if flags & 1 != 0 {
            Some(self.read_u32()?)
        } else {
            None
        };
        if max.map(|m| min > m).unwrap_or(false) {
            return Err(BrowserError::WasmError);
        }
        Ok((min, max))
    }
    fn read_block_type(&mut self) -> PResult<BlockType> {
        let b = self.peek().ok_or(BrowserError::WasmError)?;
        match b {
            0x40 => {
                self.pos += 1;
                Ok(BlockType::Empty)
            }
            0x7F | 0x7E | 0x7D | 0x7C => {
                Ok(BlockType::Val(self.read_value_type()?))
            }
            _ => Ok(BlockType::Func(self.read_i64()? as u32)),
        }
    }

    fn parse(&mut self) -> PResult<Module> {
        if self.read_bytes(4)? != [0x00, 0x61, 0x73, 0x6D] {
            return Err(BrowserError::WasmError);
        }
        // Version is a fixed 4-byte little-endian word, not LEB.
        let version_bytes = self.read_bytes(4)?;
        let version = u32::from_le_bytes([
            version_bytes[0], version_bytes[1],
            version_bytes[2], version_bytes[3]]);
        if version != 1 {
            return Err(BrowserError::WasmError);
        }
        let mut m = Module {
            version,
            types: Vec::new(),
            imports: Vec::new(),
            func_types: Vec::new(),
            functions: Vec::new(),
            tables: Vec::new(),
            memories: Vec::new(),
            globals: Vec::new(),
            exports: BTreeMap::new(),
            export_order: Vec::new(),
            start: None,
            elems: Vec::new(),
            data: Vec::new(),
            data_count: None,
        };
        let mut last_rank = 0u32;
        let mut data_count: Option<u32> = None;
        while self.pos < self.data.len() {
            let section_id = self.next()?;
            let section_size = self.read_u32()? as usize;
            let section_end = self.pos.checked_add(section_size)
                .ok_or(BrowserError::WasmError)?;
            if section_end > self.data.len() {
                return Err(BrowserError::WasmError);
            }
            if section_id != 0 {
                // Sections in spec order, each at most once;
                // data-count (12) sits between elem (9) and
                // code (10).
                let rank: u32 = match section_id {
                    1..=9 => section_id as u32 * 2,
                    12 => 19,
                    10 => 20,
                    11 => 22,
                    _ => return Err(BrowserError::WasmError),
                };
                if rank <= last_rank {
                    return Err(BrowserError::WasmError);
                }
                last_rank = rank;
            }
            match section_id {
                0 => {} // custom
                1 => {
                    let count = self.read_count()?;
                    for _ in 0..count {
                        if self.next()? != 0x60 {
                            return Err(BrowserError::WasmError);
                        }
                        let pc = self.read_count()?;
                        let mut params = Vec::new();
                        for _ in 0..pc {
                            params.push(self.read_value_type()?);
                        }
                        let rc = self.read_count()?;
                        let mut results = Vec::new();
                        for _ in 0..rc {
                            results.push(self.read_value_type()?);
                        }
                        m.types.push(FuncType { params, results });
                    }
                }
                2 => {
                    let count = self.read_count()?;
                    for _ in 0..count {
                        let module = self.read_string()?;
                        let name = self.read_string()?;
                        let kind_byte = self.next()?;
                        let (kind, type_idx, global_type, limits) =
                            match kind_byte {
                            0 => (ExportKind::Func, self.read_u32()?,
                                  None, None),
                            1 => {
                                if self.next()? != 0x70 {
                                    // Only funcref tables.
                                    return Err(BrowserError::WasmError);
                                }
                                let limits = self.read_limits()?;
                                (ExportKind::Table, 0, None, Some(limits))
                            }
                            2 => {
                                let limits = self.read_limits()?;
                                (ExportKind::Mem, 0, None, Some(limits))
                            }
                            3 => {
                                let vt = self.read_value_type()?;
                                let mutable = match self.next()? {
                                    0 => false,
                                    1 => true,
                                    _ => return Err(BrowserError::WasmError),
                                };
                                (ExportKind::Global, 0,
                                 Some((vt, mutable)), None)
                            }
                            _ => return Err(BrowserError::WasmError),
                        };
                        m.imports.push(Import {
                            module, name, kind, type_idx, global_type,
                            limits,
                        });
                    }
                }
                3 => {
                    let count = self.read_count()?;
                    for _ in 0..count {
                        m.func_types.push(self.read_u32()?);
                    }
                }
                4 => {
                    let count = self.read_count()?;
                    for _ in 0..count {
                        if self.next()? != 0x70 {
                            return Err(BrowserError::WasmError);
                        }
                        m.tables.push(self.read_limits()?);
                    }
                }
                5 => {
                    let count = self.read_count()?;
                    for _ in 0..count {
                        m.memories.push(self.read_limits()?);
                    }
                }
                6 => {
                    let count = self.read_count()?;
                    for _ in 0..count {
                        let value_type = self.read_value_type()?;
                        let mutable = match self.next()? {
                            0 => false,
                            1 => true,
                            _ => return Err(BrowserError::WasmError),
                        };
                        let init = self.parse_expr()?;
                        m.globals.push(Global { value_type, mutable, init });
                    }
                }
                7 => {
                    let count = self.read_count()?;
                    for _ in 0..count {
                        let name = self.read_string()?;
                        let kind = match self.next()? {
                            0 => ExportKind::Func,
                            1 => ExportKind::Table,
                            2 => ExportKind::Mem,
                            3 => ExportKind::Global,
                            _ => return Err(BrowserError::WasmError),
                        };
                        let idx = self.read_u32()?;
                        m.export_order.push(name.clone());
                        m.exports.insert(name, Export { kind, idx });
                    }
                }
                8 => {
                    m.start = Some(self.read_u32()?);
                }
                9 => {
                    let count = self.read_count()?;
                    for _ in 0..count {
                        let flags = self.read_u32()?;
                        let seg = match flags {
                            0 => {
                                let offset = self.parse_expr()?;
                                let n = self.read_u32()?;
                                let mut funcs = Vec::new();
                                for _ in 0..n {
                                    funcs.push(self.read_u32()?);
                                }
                                ElemSegment {
                                    table_idx: 0,
                                    offset: Some(offset),
                                    funcs,
                                    declarative: false,
                                }
                            }
                            1 | 3 => {
                                if self.next()? != 0 { return Err(BrowserError::WasmError); }
                                let n = self.read_u32()?;
                                let mut funcs = Vec::new();
                                for _ in 0..n {
                                    funcs.push(self.read_u32()?);
                                }
                                ElemSegment {
                                    table_idx: 0, offset: None, funcs,
                                    declarative: flags == 3,
                                }
                            }
                            2 | 6 => {
                                let table_idx = self.read_u32()?;
                                let offset = self.parse_expr()?;
                                if flags == 2 {
                                    if self.next()? != 0 { return Err(BrowserError::WasmError); }
                                    let n = self.read_u32()?;
                                    let mut funcs = Vec::new();
                                    for _ in 0..n {
                                        funcs.push(self.read_u32()?);
                                    }
                                    ElemSegment {
                                        table_idx,
                                        offset: Some(offset),
                                        funcs,
                                        declarative: false,
                                    }
                                } else {
                                    if self.next()? != 0x70 { return Err(BrowserError::WasmError); }
                                    let n = self.read_u32()?;
                                    let mut funcs = Vec::new();
                                    for _ in 0..n {
                                        funcs.push(self.read_ref_expr()?);
                                    }
                                    ElemSegment {
                                        table_idx,
                                        offset: Some(offset),
                                        funcs,
                                        declarative: false,
                                    }
                                }
                            }
                            4 | 5 | 7 => {
                                let offset = if flags == 4 {
                                    Some(self.parse_expr()?)
                                } else {
                                    None
                                };
                                if flags != 4 {
                                    if self.next()? != 0x70 { return Err(BrowserError::WasmError); }
                                }
                                let n = self.read_u32()?;
                                let mut funcs = Vec::new();
                                for _ in 0..n {
                                    funcs.push(self.read_ref_expr()?);
                                }
                                ElemSegment {
                                    table_idx: 0, offset, funcs,
                                    declarative: flags == 7,
                                }
                            }
                            _ => return Err(BrowserError::WasmError),
                        };
                        m.elems.push(seg);
                    }
                }
                10 => {
                    let count = self.read_count()?;
                    if count as usize != m.func_types.len() {
                        return Err(BrowserError::WasmError);
                    }
                    for i in 0..count {
                        let body_size = self.read_u32()? as usize;
                        let body_end = self.pos.checked_add(body_size)
                            .ok_or(BrowserError::WasmError)?;
                        if body_end > section_end {
                            return Err(BrowserError::WasmError);
                        }
                        let local_groups = self.read_count()?;
                        let mut locals = Vec::new();
                        for _ in 0..local_groups {
                            let n = self.read_u32()?;
                            if locals.len() as u64 + n as u64
                                > MAX_LOCALS as u64
                            {
                                return Err(BrowserError::WasmError);
                            }
                            let vt = self.read_value_type()?;
                            for _ in 0..n {
                                locals.push(vt);
                            }
                        }
                        let body = self.parse_instrs_until_end()?;
                        if self.pos != body_end {
                            return Err(BrowserError::WasmError);
                        }
                        let type_idx = m.func_types
                            .get(i as usize).copied().unwrap_or(0);
                        m.functions.push(Function {
                            type_idx, locals, body,
                        });
                    }
                }
                11 => {
                    let count = self.read_count()?;
                    for _ in 0..count {
                        let flags = self.read_u32()?;
                        let seg = match flags {
                            0 => {
                                let offset = self.parse_expr()?;
                                let len = self.read_u32()? as usize;
                                DataSegment {
                                    memory_idx: 0,
                                    offset: Some(offset),
                                    data: self.read_bytes(len)?,
                                }
                            }
                            1 => {
                                let len = self.read_u32()? as usize;
                                DataSegment {
                                    memory_idx: 0,
                                    offset: None,
                                    data: self.read_bytes(len)?,
                                }
                            }
                            2 => {
                                let memory_idx = self.read_u32()?;
                                let offset = self.parse_expr()?;
                                let len = self.read_u32()? as usize;
                                DataSegment {
                                    memory_idx,
                                    offset: Some(offset),
                                    data: self.read_bytes(len)?,
                                }
                            }
                            _ => return Err(BrowserError::WasmError),
                        };
                        m.data.push(seg);
                    }
                }
                12 => {
                    data_count = Some(self.read_count()?);
                    m.data_count = data_count;
                }
                _ => return Err(BrowserError::WasmError),
            }
            if self.pos > section_end {
                return Err(BrowserError::WasmError);
            }
            self.pos = section_end;
        }
        if let Some(dc) = data_count {
            if dc as usize != m.data.len() {
                return Err(BrowserError::WasmError);
            }
        }
        validate_module(&m)?;
        Ok(m)
    }

    fn read_ref_expr(&mut self) -> PResult<u32> {
        // (ref.null func) | (ref.func n) as init expr.
        let op = self.next()?;
        let v = match op {
            0xD0 => {
                if self.read_i64()? != -16 {
                    return Err(BrowserError::WasmError);
                }
                u32::MAX
            }
            0xD2 => self.read_u32()?,
            _ => return Err(BrowserError::WasmError),
        };
        if self.next()? != 0x0B {
            return Err(BrowserError::WasmError);
        }
        Ok(v)
    }

    fn parse_expr(&mut self) -> PResult<Vec<Instr>> {
        self.parse_instrs_until_end()
    }

    fn parse_instrs_until_end(&mut self) -> PResult<Vec<Instr>> {
        let mut out = Vec::new();
        loop {
            match self.peek() {
                Some(0x0B) => {
                    self.pos += 1;
                    break;
                }
                Some(_) => out.push(self.parse_instr()?),
                None => return Err(BrowserError::WasmError),
            }
        }
        Ok(out)
    }

    fn parse_instr(&mut self) -> PResult<Instr> {
        let op = self.next()?;
        Ok(match op {
            0x00 => Instr::Unreachable,
            0x01 => Instr::Nop,
            0x02 => {
                let bt = self.read_block_type()?;
                Instr::Block(bt, self.parse_nested()?)
            }
            0x03 => {
                let bt = self.read_block_type()?;
                Instr::Loop(bt, self.parse_nested()?)
            }
            0x04 => {
                self.depth += 1;
                if self.depth > MAX_NESTING {
                    return Err(BrowserError::WasmError);
                }
                let bt = self.read_block_type()?;
                // then-branch until else (0x05) or end (0x0B).
                let mut then = Vec::new();
                let mut els = Vec::new();
                let mut has_else = false;
                loop {
                    match self.peek() {
                        Some(0x0B) => {
                            self.pos += 1;
                            break;
                        }
                        Some(0x05) => {
                            self.pos += 1;
                            has_else = true;
                            els = self.parse_instrs_until_end()?;
                            break;
                        }
                        Some(_) => then.push(self.parse_instr()?),
                        None => return Err(BrowserError::WasmError),
                    }
                }
                self.depth -= 1;
                Instr::If(bt, then, els, has_else)
            }
            0x0C => Instr::Br(self.read_u32()?),
            0x0D => Instr::BrIf(self.read_u32()?),
            0x0E => {
                let n = self.read_u32()?;
                let mut targets = Vec::new();
                for _ in 0..n {
                    targets.push(self.read_u32()?);
                }
                Instr::BrTable(targets, self.read_u32()?)
            }
            0x0F => Instr::Return,
            0x10 => Instr::Call(self.read_u32()?),
            0x11 => {
                let type_idx = self.read_u32()?;
                let table = self.read_u32()?;
                Instr::CallIndirect(type_idx, table)
            }
            0x1A => Instr::Drop,
            0x1B => Instr::Select(None),
            0x1C => {
                // Typed select: exactly one result type.
                if self.read_u32()? != 1 {
                    return Err(BrowserError::WasmError);
                }
                Instr::Select(Some(self.read_value_type()?))
            }
            0x20 => Instr::LocalGet(self.read_u32()?),
            0x21 => Instr::LocalSet(self.read_u32()?),
            0x22 => Instr::LocalTee(self.read_u32()?),
            0x23 => Instr::GlobalGet(self.read_u32()?),
            0x24 => Instr::GlobalSet(self.read_u32()?),
            0x25 => Instr::TableGet(self.read_u32()?),
            0x26 => Instr::TableSet(self.read_u32()?),
            0x28..=0x35 => {
                let align = self.read_u32()?;
                let offset = self.read_u32()?;
                Instr::Load(op, align, offset)
            }
            0x36..=0x3E => {
                let align = self.read_u32()?;
                let offset = self.read_u32()?;
                Instr::Store(op, align, offset)
            }
            0x3F => {
                if self.next()? != 0 {
                    return Err(BrowserError::WasmError);
                }
                Instr::MemorySize
            }
            0x40 => {
                if self.next()? != 0 {
                    return Err(BrowserError::WasmError);
                }
                Instr::MemoryGrow
            }
            0x41 => Instr::Const(Value::I32(self.read_i64()? as i32)),
            0x42 => Instr::Const(Value::I64(self.read_i64()?)),
            0x43 => Instr::Const(Value::F32(self.read_f32()?)),
            0x44 => Instr::Const(Value::F64(self.read_f64()?)),
            0x45..=0xC4 => Instr::Numeric(op),
            0xD0 => {
                if self.read_i64()? != -16 {
                    // Only (ref.null func); externref etc.
                    // are not supported.
                    return Err(BrowserError::WasmError);
                }
                Instr::RefNull
            }
            0xD1 => Instr::RefIsNull,
            0xD2 => Instr::RefFunc(self.read_u32()?),
            0xFC => {
                let sub = self.read_u32()?;
                match sub {
                    0..=7 => Instr::Misc(sub, 0, 0),
                    8 => {
                        let data_idx = self.read_u32()?;
                        if self.next()? != 0 {
                            return Err(BrowserError::WasmError);
                        }
                        Instr::Misc(sub, data_idx, 0)
                    }
                    9 => Instr::Misc(sub, self.read_u32()?, 0),
                    10 => {
                        if self.next()? != 0 || self.next()? != 0 {
                            return Err(BrowserError::WasmError);
                        }
                        Instr::Misc(sub, 0, 0)
                    }
                    11 => {
                        if self.next()? != 0 {
                            return Err(BrowserError::WasmError);
                        }
                        Instr::Misc(sub, 0, 0)
                    }
                    12 => {
                        let elem_idx = self.read_u32()?;
                        let table_idx = self.read_u32()?;
                        Instr::Misc(sub, elem_idx, table_idx)
                    }
                    13 => Instr::Misc(sub, self.read_u32()?, 0),
                    14 => {
                        let dst = self.read_u32()?;
                        let src = self.read_u32()?;
                        Instr::Misc(sub, dst, src)
                    }
                    15 | 16 | 17 => {
                        Instr::Misc(sub, self.read_u32()?, 0)
                    }
                    _ => return Err(BrowserError::WasmError),
                }
            }
            _ => return Err(BrowserError::WasmError),
        })
    }
}

impl<'a> Parser<'a> {
    fn parse_nested(&mut self) -> PResult<Vec<Instr>> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(BrowserError::WasmError);
        }
        let out = self.parse_instrs_until_end();
        self.depth -= 1;
        out
    }
}

/// Structural checks: index ranges, the single-memory /
/// single-table limit, and start-function shape. Called by
/// validate_module (type validation, below) at load.
fn validate_structure(m: &Module) -> PResult<()> {
    let err = || BrowserError::WasmError;
    let n_funcs = m.import_count(ExportKind::Func) + m.functions.len();
    let n_tables = m.import_count(ExportKind::Table) + m.tables.len();
    let n_mems = m.import_count(ExportKind::Mem) + m.memories.len();
    let n_globals = m.import_count(ExportKind::Global) + m.globals.len();
    if n_tables > 1 || n_mems > 1 {
        return Err(err());
    }
    if m.functions.len() != m.func_types.len() {
        return Err(err());
    }
    for imp in &m.imports {
        if imp.kind == ExportKind::Func
            && imp.type_idx as usize >= m.types.len()
        {
            return Err(err());
        }
    }
    for ti in &m.func_types {
        if *ti as usize >= m.types.len() {
            return Err(err());
        }
    }
    for e in m.exports.values() {
        let n = match e.kind {
            ExportKind::Func => n_funcs,
            ExportKind::Table => n_tables,
            ExportKind::Mem => n_mems,
            ExportKind::Global => n_globals,
        };
        if e.idx as usize >= n {
            return Err(err());
        }
    }
    if let Some(start) = m.start {
        let t = m.func_type_of(start).ok_or_else(err)?;
        if !t.params.is_empty() || !t.results.is_empty() {
            return Err(err());
        }
    }
    for seg in &m.elems {
        if seg.offset.is_some() && seg.table_idx as usize >= n_tables {
            return Err(err());
        }
        for f in &seg.funcs {
            if *f != u32::MAX && *f as usize >= n_funcs {
                return Err(err());
            }
        }
    }
    for seg in &m.data {
        if seg.offset.is_some() && seg.memory_idx as usize >= n_mems {
            return Err(err());
        }
    }
    Ok(())
}

// ------------------------------------------------------------------
// Type validation (slice 2)
//
// Spec-style operand-stack typing for the supported
// instruction set, following the validation algorithm in the
// spec appendix: an operand stack of known/unknown types and
// a control-frame stack, so unreachable code is stack-
// polymorphic exactly as the spec requires. Runs inside
// load(), so WebAssembly.validate / compile / instantiate all
// reject type-incorrect modules before any execution.
// ------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VT {
    I32,
    I64,
    F32,
    F64,
    FuncRef,
}

impl From<ValueType> for VT {
    fn from(t: ValueType) -> VT {
        match t {
            ValueType::I32 => VT::I32,
            ValueType::I64 => VT::I64,
            ValueType::F32 => VT::F32,
            ValueType::F64 => VT::F64,
        }
    }
}

fn vts(types: &[ValueType]) -> Vec<VT> {
    types.iter().map(|t| VT::from(*t)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CtrlKind {
    Block,
    Loop,
    If,
    Else,
    Func,
}

struct Ctrl {
    kind: CtrlKind,
    start: Vec<VT>,
    end: Vec<VT>,
    height: usize,
    unreachable: bool,
}

impl Ctrl {
    fn label_types(&self) -> &[VT] {
        if self.kind == CtrlKind::Loop {
            &self.start
        } else {
            &self.end
        }
    }
}

struct Checker<'m> {
    m: &'m Module,
    locals: Vec<VT>,
    /// All globals (imported then defined): type, mutable.
    globals: Vec<(VT, bool)>,
    n_funcs: usize,
    n_tables: usize,
    n_mems: usize,
    declared: &'m [bool],
    return_types: Vec<VT>,
    stack: Vec<Option<VT>>,
    ctrls: Vec<Ctrl>,
}

type VResult = Result<(), BrowserError>;

fn verr<T>() -> Result<T, BrowserError> {
    Err(BrowserError::WasmError)
}

impl<'m> Checker<'m> {
    fn push(&mut self, t: VT) {
        self.stack.push(Some(t));
    }
    fn push_unknown(&mut self) {
        self.stack.push(None);
    }
    fn pop_any(&mut self) -> Result<Option<VT>, BrowserError> {
        let ctrl = self.ctrls.last().ok_or(BrowserError::WasmError)?;
        if self.stack.len() == ctrl.height {
            if ctrl.unreachable {
                return Ok(None);
            }
            return verr();
        }
        Ok(self.stack.pop().unwrap())
    }
    fn pop_expect(&mut self, want: Option<VT>)
        -> Result<Option<VT>, BrowserError>
    {
        let got = self.pop_any()?;
        match (got, want) {
            (Some(g), Some(w)) if g != w => verr(),
            (None, w) => Ok(w),
            (g, _) => Ok(g),
        }
    }
    fn pop_vals(&mut self, types: &[VT]) -> VResult {
        for t in types.iter().rev() {
            self.pop_expect(Some(*t))?;
        }
        Ok(())
    }
    fn push_vals(&mut self, types: &[VT]) {
        for t in types {
            self.push(*t);
        }
    }
    fn set_unreachable(&mut self) {
        if let Some(ctrl) = self.ctrls.last_mut() {
            self.stack.truncate(ctrl.height);
            ctrl.unreachable = true;
        }
    }
    fn ctrl_at(&self, n: u32) -> Result<&Ctrl, BrowserError> {
        let len = self.ctrls.len();
        if (n as usize) >= len {
            return verr();
        }
        Ok(&self.ctrls[len - 1 - n as usize])
    }
    fn block_sig(&self, bt: &BlockType)
        -> Result<(Vec<VT>, Vec<VT>), BrowserError>
    {
        Ok(match bt {
            BlockType::Empty => (Vec::new(), Vec::new()),
            BlockType::Val(t) => (Vec::new(), vec![VT::from(*t)]),
            BlockType::Func(ti) => {
                let t = self.m.types.get(*ti as usize)
                    .ok_or(BrowserError::WasmError)?;
                (vts(&t.params), vts(&t.results))
            }
        })
    }
    fn push_ctrl(&mut self, kind: CtrlKind, start: Vec<VT>,
                 end: Vec<VT>) -> VResult {
        self.pop_vals(&start)?;
        let height = self.stack.len();
        self.ctrls.push(Ctrl {
            kind, start: start.clone(), end, height,
            unreachable: false,
        });
        self.push_vals(&start);
        Ok(())
    }
    fn end_ctrl(&mut self) -> Result<Ctrl, BrowserError> {
        let ctrl = self.ctrls.last().ok_or(BrowserError::WasmError)?;
        let end = ctrl.end.clone();
        let height = ctrl.height;
        self.pop_vals(&end)?;
        if self.stack.len() != height {
            return verr();
        }
        Ok(self.ctrls.pop().unwrap())
    }
    fn func_sig(&self, idx: u32)
        -> Result<(Vec<VT>, Vec<VT>), BrowserError>
    {
        let t = self.m.func_type_of(idx)
            .ok_or(BrowserError::WasmError)?;
        Ok((vts(&t.params), vts(&t.results)))
    }

    fn instrs(&mut self, instrs: &[Instr]) -> VResult {
        for instr in instrs {
            self.instr(instr)?;
        }
        Ok(())
    }

    fn instr(&mut self, instr: &Instr) -> VResult {
        use VT::*;
        match instr {
            Instr::Unreachable => self.set_unreachable(),
            Instr::Nop => {}
            Instr::Block(bt, body) => {
                let (params, results) = self.block_sig(bt)?;
                self.push_ctrl(CtrlKind::Block, params, results.clone())?;
                self.instrs(body)?;
                self.end_ctrl()?;
                self.push_vals(&results);
            }
            Instr::Loop(bt, body) => {
                let (params, results) = self.block_sig(bt)?;
                self.push_ctrl(CtrlKind::Loop, params, results.clone())?;
                self.instrs(body)?;
                self.end_ctrl()?;
                self.push_vals(&results);
            }
            Instr::If(bt, then, els, has_else) => {
                self.pop_expect(Some(I32))?;
                let (params, results) = self.block_sig(bt)?;
                if !has_else && params != results {
                    // if without else must be type-preserving.
                    return verr();
                }
                self.push_ctrl(CtrlKind::If, params.clone(),
                               results.clone())?;
                self.instrs(then)?;
                let ctrl = self.end_ctrl()?;
                // Else branch starts from the same height and
                // params as the then branch.
                self.ctrls.push(Ctrl {
                    kind: CtrlKind::Else,
                    start: params.clone(),
                    end: results.clone(),
                    height: ctrl.height,
                    unreachable: false,
                });
                self.push_vals(&params);
                self.instrs(els)?;
                self.end_ctrl()?;
                self.push_vals(&results);
            }
            Instr::Br(n) => {
                let types = self.ctrl_at(*n)?.label_types().to_vec();
                self.pop_vals(&types)?;
                self.set_unreachable();
            }
            Instr::BrIf(n) => {
                self.pop_expect(Some(I32))?;
                let types = self.ctrl_at(*n)?.label_types().to_vec();
                self.pop_vals(&types)?;
                self.push_vals(&types);
            }
            Instr::BrTable(targets, default) => {
                self.pop_expect(Some(I32))?;
                let dtypes =
                    self.ctrl_at(*default)?.label_types().to_vec();
                for t in targets {
                    let types =
                        self.ctrl_at(*t)?.label_types().to_vec();
                    if types.len() != dtypes.len() {
                        return verr();
                    }
                    self.pop_vals(&types)?;
                    self.push_vals(&types);
                }
                self.pop_vals(&dtypes)?;
                self.set_unreachable();
            }
            Instr::Return => {
                let types = self.return_types.clone();
                self.pop_vals(&types)?;
                self.set_unreachable();
            }
            Instr::Call(idx) => {
                if *idx as usize >= self.n_funcs {
                    return verr();
                }
                let (params, results) = self.func_sig(*idx)?;
                self.pop_vals(&params)?;
                self.push_vals(&results);
            }
            Instr::CallIndirect(type_idx, table_idx) => {
                if *table_idx as usize >= self.n_tables {
                    return verr();
                }
                let t = self.m.types.get(*type_idx as usize)
                    .ok_or(BrowserError::WasmError)?;
                let (params, results) =
                    (vts(&t.params), vts(&t.results));
                self.pop_expect(Some(I32))?;
                self.pop_vals(&params)?;
                self.push_vals(&results);
            }
            Instr::Drop => {
                self.pop_any()?;
            }
            Instr::Select(Some(t)) => {
                let t = VT::from(*t);
                self.pop_expect(Some(I32))?;
                self.pop_expect(Some(t))?;
                self.pop_expect(Some(t))?;
                self.push(t);
            }
            Instr::Select(None) => {
                self.pop_expect(Some(I32))?;
                let t1 = self.pop_any()?;
                let t2 = self.pop_expect(t1)?;
                // Untyped select is numeric-only.
                if t1 == Some(FuncRef) || t2 == Some(FuncRef) {
                    return verr();
                }
                match t1.or(t2) {
                    Some(t) => self.push(t),
                    None => self.push_unknown(),
                }
            }
            Instr::LocalGet(i) => {
                let t = *self.locals.get(*i as usize)
                    .ok_or(BrowserError::WasmError)?;
                self.push(t);
            }
            Instr::LocalSet(i) => {
                let t = *self.locals.get(*i as usize)
                    .ok_or(BrowserError::WasmError)?;
                self.pop_expect(Some(t))?;
            }
            Instr::LocalTee(i) => {
                let t = *self.locals.get(*i as usize)
                    .ok_or(BrowserError::WasmError)?;
                self.pop_expect(Some(t))?;
                self.push(t);
            }
            Instr::GlobalGet(i) => {
                let (t, _) = *self.globals.get(*i as usize)
                    .ok_or(BrowserError::WasmError)?;
                self.push(t);
            }
            Instr::GlobalSet(i) => {
                let (t, mutable) = *self.globals.get(*i as usize)
                    .ok_or(BrowserError::WasmError)?;
                if !mutable {
                    return verr();
                }
                self.pop_expect(Some(t))?;
            }
            Instr::TableGet(i) => {
                if *i as usize >= self.n_tables {
                    return verr();
                }
                self.pop_expect(Some(I32))?;
                self.push(FuncRef);
            }
            Instr::TableSet(i) => {
                if *i as usize >= self.n_tables {
                    return verr();
                }
                self.pop_expect(Some(FuncRef))?;
                self.pop_expect(Some(I32))?;
            }
            Instr::Load(op, align, _) => {
                if self.n_mems == 0 {
                    return verr();
                }
                let (result, natural) = load_sig(*op)?;
                if *align > natural {
                    return verr();
                }
                self.pop_expect(Some(I32))?;
                self.push(result);
            }
            Instr::Store(op, align, _) => {
                if self.n_mems == 0 {
                    return verr();
                }
                let (value, natural) = store_sig(*op)?;
                if *align > natural {
                    return verr();
                }
                self.pop_expect(Some(value))?;
                self.pop_expect(Some(I32))?;
            }
            Instr::MemorySize => {
                if self.n_mems == 0 {
                    return verr();
                }
                self.push(I32);
            }
            Instr::MemoryGrow => {
                if self.n_mems == 0 {
                    return verr();
                }
                self.pop_expect(Some(I32))?;
                self.push(I32);
            }
            Instr::Const(v) => self.push(VT::from(v.value_type())),
            Instr::Numeric(op) => {
                let (params, results) = numeric_sig(*op)?;
                self.pop_vals(&params)?;
                self.push_vals(&results);
            }
            Instr::Misc(sub, a, b) => self.misc(*sub, *a, *b)?,
            Instr::RefNull => self.push(FuncRef),
            Instr::RefFunc(f) => {
                if *f as usize >= self.n_funcs
                    || !self.declared.get(*f as usize).copied()
                        .unwrap_or(false)
                {
                    return verr();
                }
                self.push(FuncRef);
            }
            Instr::RefIsNull => {
                self.pop_expect(Some(FuncRef))?;
                self.push(I32);
            }
        }
        Ok(())
    }

    fn misc(&mut self, sub: u32, a: u32, b: u32) -> VResult {
        use VT::*;
        match sub {
            // trunc_sat: f32/f64 -> i32 (0..=3), i64 (4..=7)
            0..=7 => {
                let from = if sub % 4 < 2 { F32 } else { F64 };
                let to = if sub < 4 { I32 } else { I64 };
                self.pop_expect(Some(from))?;
                self.push(to);
            }
            8 => {
                // memory.init: needs memory, data segment and
                // a data-count section.
                if self.n_mems == 0
                    || a as usize >= self.m.data.len()
                    || self.m.data_count.is_none()
                {
                    return verr();
                }
                self.pop_vals(&[I32, I32, I32])?;
            }
            9 => {
                if a as usize >= self.m.data.len()
                    || self.m.data_count.is_none()
                {
                    return verr();
                }
            }
            10 | 11 => {
                // memory.copy / memory.fill
                if self.n_mems == 0 {
                    return verr();
                }
                self.pop_vals(&[I32, I32, I32])?;
            }
            12 => {
                // table.init elem, table
                let seg = self.m.elems.get(a as usize)
                    .ok_or(BrowserError::WasmError)?;
                if seg.declarative || b as usize >= self.n_tables {
                    return verr();
                }
                self.pop_vals(&[I32, I32, I32])?;
            }
            13 => {
                if a as usize >= self.m.elems.len() {
                    return verr();
                }
            }
            14 => {
                // table.copy dst, src
                if a as usize >= self.n_tables
                    || b as usize >= self.n_tables
                {
                    return verr();
                }
                self.pop_vals(&[I32, I32, I32])?;
            }
            15 => {
                if a as usize >= self.n_tables {
                    return verr();
                }
                self.push(I32);
            }
            16 => {
                // table.grow: [funcref i32] -> [i32]
                if a as usize >= self.n_tables {
                    return verr();
                }
                self.pop_expect(Some(I32))?;
                self.pop_expect(Some(FuncRef))?;
                self.push(I32);
            }
            17 => {
                // table.fill: [i32 funcref i32] -> []
                if a as usize >= self.n_tables {
                    return verr();
                }
                self.pop_expect(Some(I32))?;
                self.pop_expect(Some(FuncRef))?;
                self.pop_expect(Some(I32))?;
            }
            _ => return verr(),
        }
        Ok(())
    }
}

/// (result type, natural alignment log2) for a load opcode.
fn load_sig(op: u8) -> Result<(VT, u32), BrowserError> {
    use VT::*;
    Ok(match op {
        0x28 => (I32, 2),
        0x29 => (I64, 3),
        0x2A => (F32, 2),
        0x2B => (F64, 3),
        0x2C | 0x2D => (I32, 0),
        0x2E | 0x2F => (I32, 1),
        0x30 | 0x31 => (I64, 0),
        0x32 | 0x33 => (I64, 1),
        0x34 | 0x35 => (I64, 2),
        _ => return verr(),
    })
}

/// (value type, natural alignment log2) for a store opcode.
fn store_sig(op: u8) -> Result<(VT, u32), BrowserError> {
    use VT::*;
    Ok(match op {
        0x36 => (I32, 2),
        0x37 => (I64, 3),
        0x38 => (F32, 2),
        0x39 => (F64, 3),
        0x3A => (I32, 0),
        0x3B => (I32, 1),
        0x3C => (I64, 0),
        0x3D => (I64, 1),
        0x3E => (I64, 2),
        _ => return verr(),
    })
}

/// Signature of a numeric opcode 0x45..=0xC4.
fn numeric_sig(op: u8) -> Result<(Vec<VT>, Vec<VT>), BrowserError> {
    use VT::*;
    let un = |t: VT| (vec![t], vec![t]);
    let bin = |t: VT| (vec![t, t], vec![t]);
    let cmp = |t: VT| (vec![t, t], vec![I32]);
    let cvt = |a: VT, b: VT| (vec![a], vec![b]);
    Ok(match op {
        0x45 => cvt(I32, I32),          // i32.eqz
        0x46..=0x4F => cmp(I32),
        0x50 => cvt(I64, I32),          // i64.eqz
        0x51..=0x5A => cmp(I64),
        0x5B..=0x60 => cmp(F32),
        0x61..=0x66 => cmp(F64),
        0x67..=0x69 => un(I32),         // clz/ctz/popcnt
        0x6A..=0x78 => bin(I32),
        0x79..=0x7B => un(I64),
        0x7C..=0x8A => bin(I64),
        0x8B..=0x91 => un(F32),
        0x92..=0x98 => bin(F32),
        0x99..=0x9F => un(F64),
        0xA0..=0xA6 => bin(F64),
        0xA7 => cvt(I64, I32),          // i32.wrap_i64
        0xA8 | 0xA9 => cvt(F32, I32),   // i32.trunc_f32
        0xAA | 0xAB => cvt(F64, I32),
        0xAC | 0xAD => cvt(I32, I64),   // i64.extend_i32
        0xAE | 0xAF => cvt(F32, I64),
        0xB0 | 0xB1 => cvt(F64, I64),
        0xB2 | 0xB3 => cvt(I32, F32),   // f32.convert_i32
        0xB4 | 0xB5 => cvt(I64, F32),
        0xB6 => cvt(F64, F32),          // f32.demote_f64
        0xB7 | 0xB8 => cvt(I32, F64),
        0xB9 | 0xBA => cvt(I64, F64),
        0xBB => cvt(F32, F64),          // f64.promote_f32
        0xBC => cvt(F32, I32),          // reinterpret
        0xBD => cvt(F64, I64),
        0xBE => cvt(I32, F32),
        0xBF => cvt(I64, F64),
        0xC0 | 0xC1 => un(I32),         // i32.extend8/16_s
        0xC2..=0xC4 => un(I64),         // i64.extend8/16/32_s
        _ => return verr(),
    })
}

/// Constant expression: a single const / global.get of an
/// imported immutable global / ref.null / ref.func of a
/// declared function, producing `want`. (Extended-const is
/// not supported and fails here, honestly.)
fn validate_const_expr(m: &Module, expr: &[Instr], want: VT,
                       declared: &[bool]) -> VResult {
    if expr.len() != 1 {
        return verr();
    }
    let got = match &expr[0] {
        Instr::Const(v) => VT::from(v.value_type()),
        Instr::GlobalGet(i) => {
            // Only imported globals, and immutable.
            let imported: Vec<&Import> = m.imports.iter()
                .filter(|x| x.kind == ExportKind::Global).collect();
            let imp = imported.get(*i as usize)
                .ok_or(BrowserError::WasmError)?;
            let (t, mutable) = imp.global_type
                .ok_or(BrowserError::WasmError)?;
            if mutable {
                return verr();
            }
            VT::from(t)
        }
        Instr::RefNull => VT::FuncRef,
        Instr::RefFunc(f) => {
            if !declared.get(*f as usize).copied().unwrap_or(false) {
                return verr();
            }
            VT::FuncRef
        }
        _ => return verr(),
    };
    if got != want {
        return verr();
    }
    Ok(())
}

fn validate_module(m: &Module) -> VResult {
    validate_structure(m)?;
    let n_funcs = m.import_count(ExportKind::Func) + m.functions.len();
    let n_tables = m.import_count(ExportKind::Table) + m.tables.len();
    let n_mems = m.import_count(ExportKind::Mem) + m.memories.len();

    // Duplicate export names are invalid.
    {
        let mut seen: Vec<&String> = Vec::new();
        for name in &m.export_order {
            if seen.contains(&name) {
                return verr();
            }
            seen.push(name);
        }
    }
    // Memory limits: at most 65536 pages (4 GiB) by spec.
    let mem_limits = m.imports.iter()
        .filter(|i| i.kind == ExportKind::Mem)
        .filter_map(|i| i.limits)
        .chain(m.memories.iter().copied());
    for (min, max) in mem_limits {
        if min > 65536 || max.map(|x| x > 65536).unwrap_or(false) {
            return verr();
        }
    }
    // Declared functions: referenced by exports, elem
    // segments or global initialisers.
    let mut declared = vec![false; n_funcs];
    for e in m.exports.values() {
        if e.kind == ExportKind::Func {
            declared[e.idx as usize] = true;
        }
    }
    for seg in &m.elems {
        for f in &seg.funcs {
            if *f != u32::MAX {
                declared[*f as usize] = true;
            }
        }
    }
    for g in &m.globals {
        for instr in &g.init {
            if let Instr::RefFunc(f) = instr {
                if (*f as usize) < n_funcs {
                    declared[*f as usize] = true;
                }
            }
        }
    }
    // Global initialisers and segment offsets are constant
    // expressions of the right type.
    for g in &m.globals {
        validate_const_expr(m, &g.init, VT::from(g.value_type),
                            &declared)?;
    }
    for seg in &m.elems {
        if let Some(offset) = &seg.offset {
            validate_const_expr(m, offset, VT::I32, &declared)?;
        }
    }
    for seg in &m.data {
        if let Some(offset) = &seg.offset {
            validate_const_expr(m, offset, VT::I32, &declared)?;
        }
    }
    // Function bodies.
    let globals: Vec<(VT, bool)> = m.imports.iter()
        .filter(|i| i.kind == ExportKind::Global)
        .map(|i| {
            let (t, mutable) = i.global_type
                .unwrap_or((ValueType::I32, false));
            (VT::from(t), mutable)
        })
        .chain(m.globals.iter()
            .map(|g| (VT::from(g.value_type), g.mutable)))
        .collect();
    for func in &m.functions {
        let ftype = m.types.get(func.type_idx as usize)
            .ok_or(BrowserError::WasmError)?;
        let mut locals = vts(&ftype.params);
        locals.extend(vts(&func.locals));
        let results = vts(&ftype.results);
        let mut checker = Checker {
            m,
            locals,
            globals: globals.clone(),
            n_funcs,
            n_tables,
            n_mems,
            declared: &declared,
            return_types: results.clone(),
            stack: Vec::new(),
            ctrls: Vec::new(),
        };
        checker.push_ctrl(CtrlKind::Func, Vec::new(), results)?;
        checker.instrs(&func.body)?;
        checker.end_ctrl()?;
    }
    Ok(())
}

pub fn load(data: &[u8]) -> Result<Module, BrowserError> {
    Parser::new(data).parse()
}

pub fn init() {
    crate::println!("[wasm] WebAssembly engine initialized");
}

// ------------------------------------------------------------------
// Interpreter
// ------------------------------------------------------------------

pub type HostFn<'a> =
    &'a mut dyn FnMut(usize, Vec<Value>) -> Result<Vec<Value>, BrowserError>;

const FUEL: u64 = 200_000_000;
const MAX_DEPTH: usize = 512;

enum Flow {
    Normal,
    Branch(u32),
    Return,
}

pub struct Runtime {
    pub module: Module,
    pub memories: Vec<Memory>,
    pub globals: Vec<Value>,
    global_mutable: Vec<bool>,
    pub table: Vec<Option<u32>>,
    data_dropped: Vec<bool>,
    elem_dropped: Vec<bool>,
    fuel: u64,
    fuel_budget: u64,
    depth: usize,
}

impl Runtime {
    /// Instantiate: imported globals supplied in import order.
    /// The start function is NOT run here; callers must call
    /// run_start (the JS bridge does, matching spec
    /// instantiation semantics at the JS layer).
    /// imported memories/tables are not supported (LinkError
    /// at the JS layer checks before this).
    pub fn new(module: Module, imported_globals: Vec<Value>)
        -> Result<Self, BrowserError>
    {
        if imported_globals.len()
            != module.import_count(ExportKind::Global)
        {
            return Err(BrowserError::WasmError);
        }
        if module.memories.iter().any(|(min, _)| *min > MAX_PAGES)
            || module.tables.iter()
                .any(|(min, _)| *min > MAX_TABLE_ELEMS)
        {
            return Err(BrowserError::WasmError);
        }
        let global_mutable: Vec<bool> = module.imports.iter()
            .filter(|i| i.kind == ExportKind::Global)
            .map(|i| i.global_type.map(|(_, m)| m).unwrap_or(false))
            .chain(module.globals.iter().map(|g| g.mutable))
            .collect();
        let mut globals = imported_globals;
        let mut rt = Runtime {
            memories: module.memories.iter()
                .map(|(min, max)| Memory::new(*min, *max)).collect(),
            globals: Vec::new(),
            global_mutable,
            table: Vec::new(),
            data_dropped: vec![false; module.data.len()],
            elem_dropped: vec![false; module.elems.len()],
            fuel: FUEL,
            fuel_budget: FUEL,
            depth: 0,
            module,
        };
        // Defined globals: evaluate init exprs (const /
        // global.get of an imported global).
        let defined: Vec<(ValueType, Vec<Instr>)> = rt.module.globals
            .iter().map(|g| (g.value_type, g.init.clone())).collect();
        for (vt, init) in defined {
            let mut stack = Vec::new();
            let mut locals = Vec::new();
            rt.globals = globals.clone();
            let mut host = |_: usize, _: Vec<Value>|
                -> Result<Vec<Value>, BrowserError> {
                Err(BrowserError::WasmError)
            };
            rt.exec(&init, &mut locals, &mut stack, &mut host)?;
            globals.push(stack.pop()
                .unwrap_or_else(|| Value::default_for(vt)));
        }
        rt.globals = globals;
        // Single table only (enforced in validate_structure).
        if let Some((min, _)) = rt.module.tables.first() {
            rt.table = vec![None; *min as usize];
        }
        // Active elem segments.
        let elems = rt.module.elems.clone();
        for seg in &elems {
            if let Some(offset) = &seg.offset {
                let base = rt.eval_const(offset)? as usize;
                if base + seg.funcs.len() > rt.table.len() {
                    return Err(BrowserError::WasmError);
                }
                for (i, f) in seg.funcs.iter().enumerate() {
                    rt.table[base + i] =
                        if *f == u32::MAX { None } else { Some(*f) };
                }
            }
        }
        // Active data segments.
        let datas = rt.module.data.clone();
        for seg in &datas {
            if let Some(offset) = &seg.offset {
                let base = rt.eval_const(offset)? as usize;
                let mem = rt.memories
                    .get_mut(seg.memory_idx as usize)
                    .ok_or(BrowserError::WasmError)?;
                if base + seg.data.len() > mem.data.len() {
                    return Err(BrowserError::WasmError);
                }
                mem.data[base..base + seg.data.len()]
                    .copy_from_slice(&seg.data);
            }
        }
        Ok(rt)
    }

    fn eval_const(&mut self, expr: &[Instr]) -> Result<i32, BrowserError> {
        let mut stack = Vec::new();
        let mut locals = Vec::new();
        let mut host = |_: usize, _: Vec<Value>|
            -> Result<Vec<Value>, BrowserError> {
            Err(BrowserError::WasmError)
        };
        self.exec(expr, &mut locals, &mut stack, &mut host)?;
        Ok(stack.pop().map(|v| v.as_i32()).unwrap_or(0))
    }

    /// Override the per-top-level-call instruction budget
    /// (default 200M). Host tests use a small budget to prove
    /// the fuel trap without burning the full allowance.
    pub fn set_fuel_budget(&mut self, fuel: u64) {
        self.fuel_budget = fuel;
    }

    pub fn run_start(&mut self, host: HostFn) -> Result<(), BrowserError> {
        if let Some(start) = self.module.start {
            self.call_func(start, Vec::new(), host)?;
        }
        Ok(())
    }

    pub fn call_export(&mut self, name: &str, args: Vec<Value>,
                       host: HostFn)
        -> Result<Vec<Value>, BrowserError>
    {
        let export = self.module.exports.get(name)
            .ok_or(BrowserError::WasmError)?.clone();
        if export.kind != ExportKind::Func {
            return Err(BrowserError::WasmError);
        }
        self.call_func(export.idx, args, host)
    }

    pub fn call_func(&mut self, idx: u32, args: Vec<Value>,
                     host: HostFn)
        -> Result<Vec<Value>, BrowserError>
    {
        if self.depth == 0 {
            // Each top-level call (export, table entry, start)
            // gets a fresh fuel budget; nested calls share it.
            self.fuel = self.fuel_budget;
        }
        let import_funcs = self.module.import_count(ExportKind::Func);
        if (idx as usize) < import_funcs {
            return host(idx as usize, args);
        }
        let di = idx as usize - import_funcs;
        let func = self.module.functions.get(di)
            .ok_or(BrowserError::WasmError)?.clone();
        let ftype = self.module.types
            .get(func.type_idx as usize)
            .ok_or(BrowserError::WasmError)?.clone();
        if self.depth >= MAX_DEPTH {
            return Err(BrowserError::WasmError);
        }
        let mut locals = args;
        while locals.len() < ftype.params.len() {
            locals.push(Value::default_for(
                ftype.params[locals.len()]));
        }
        locals.truncate(ftype.params.len());
        for lt in &func.locals {
            locals.push(Value::default_for(*lt));
        }
        let mut stack: Vec<Value> = Vec::new();
        self.depth += 1;
        let result = self.exec(&func.body, &mut locals, &mut stack, host);
        self.depth -= 1;
        result?;
        let n = ftype.results.len();
        if stack.len() < n {
            return Err(BrowserError::WasmError);
        }
        Ok(stack.split_off(stack.len() - n))
    }

    fn block_arity(&self, bt: &BlockType) -> (usize, usize) {
        // (params, results)
        match bt {
            BlockType::Empty => (0, 0),
            BlockType::Val(_) => (0, 1),
            BlockType::Func(ti) => match self.module.types.get(*ti as usize) {
                Some(t) => (t.params.len(), t.results.len()),
                None => (0, 0),
            },
        }
    }

    fn exec(&mut self, instrs: &[Instr], locals: &mut Vec<Value>,
            stack: &mut Vec<Value>, host: HostFn)
        -> Result<Flow, BrowserError>
    {
        for instr in instrs {
            if self.fuel == 0 {
                return Err(BrowserError::WasmError);
            }
            self.fuel -= 1;
            match instr {
                Instr::Nop => {}
                Instr::Unreachable => return Err(BrowserError::WasmError),
                Instr::Const(v) => stack.push(*v),
                Instr::Drop => {
                    stack.pop();
                }
                Instr::Select(_) => {
                    let c = pop_i32(stack)?;
                    let b = stack.pop().ok_or(BrowserError::WasmError)?;
                    let a = stack.pop().ok_or(BrowserError::WasmError)?;
                    stack.push(if c != 0 { a } else { b });
                }
                Instr::LocalGet(i) => {
                    stack.push(*locals.get(*i as usize)
                        .ok_or(BrowserError::WasmError)?);
                }
                Instr::LocalSet(i) => {
                    let v = stack.pop().ok_or(BrowserError::WasmError)?;
                    *locals.get_mut(*i as usize)
                        .ok_or(BrowserError::WasmError)? = v;
                }
                Instr::LocalTee(i) => {
                    let v = *stack.last().ok_or(BrowserError::WasmError)?;
                    *locals.get_mut(*i as usize)
                        .ok_or(BrowserError::WasmError)? = v;
                }
                Instr::GlobalGet(i) => {
                    stack.push(*self.globals.get(*i as usize)
                        .ok_or(BrowserError::WasmError)?);
                }
                Instr::GlobalSet(i) => {
                    let v = stack.pop().ok_or(BrowserError::WasmError)?;
                    if !self.global_mutable.get(*i as usize)
                        .copied().unwrap_or(false)
                    {
                        return Err(BrowserError::WasmError);
                    }
                    *self.globals.get_mut(*i as usize)
                        .ok_or(BrowserError::WasmError)? = v;
                }
                Instr::TableGet(_) => {
                    let i = pop_i32(stack)? as u32 as usize;
                    match self.table.get(i) {
                        Some(Some(f)) => {
                            stack.push(Value::I32(*f as i32));
                        }
                        _ => return Err(BrowserError::WasmError),
                    }
                }
                Instr::TableSet(_) => {
                    let f = pop_i32(stack)?;
                    let i = pop_i32(stack)? as u32 as usize;
                    if i >= self.table.len() {
                        return Err(BrowserError::WasmError);
                    }
                    self.table[i] = if f < 0 { None } else { Some(f as u32) };
                }
                Instr::RefNull => stack.push(Value::I32(-1)),
                Instr::RefFunc(f) => stack.push(Value::I32(*f as i32)),
                Instr::RefIsNull => {
                    let v = pop_i32(stack)?;
                    stack.push(Value::I32(if v < 0 { 1 } else { 0 }));
                }
                Instr::Return => return Ok(Flow::Return),
                Instr::Br(n) => return Ok(Flow::Branch(*n)),
                Instr::BrIf(n) => {
                    if pop_i32(stack)? != 0 {
                        return Ok(Flow::Branch(*n));
                    }
                }
                Instr::BrTable(targets, default) => {
                    let i = pop_i32(stack)? as u32 as usize;
                    let n = targets.get(i).copied().unwrap_or(*default);
                    return Ok(Flow::Branch(n));
                }
                Instr::Block(bt, body) => {
                    let (params, results) = self.block_arity(bt);
                    let base = stack.len().saturating_sub(params);
                    match self.exec(body, locals, stack, host)? {
                        Flow::Normal => {}
                        Flow::Branch(0) => {
                            keep_top(stack, base, results)?;
                        }
                        Flow::Branch(n) => {
                            return Ok(Flow::Branch(n - 1));
                        }
                        Flow::Return => return Ok(Flow::Return),
                    }
                }
                Instr::Loop(bt, body) => {
                    let (params, _) = self.block_arity(bt);
                    let base = stack.len().saturating_sub(params);
                    loop {
                        if self.fuel == 0 {
                            return Err(BrowserError::WasmError);
                        }
                        match self.exec(body, locals, stack, host)? {
                            Flow::Normal => break,
                            Flow::Branch(0) => {
                                keep_top(stack, base, params)?;
                                continue;
                            }
                            Flow::Branch(n) => {
                                return Ok(Flow::Branch(n - 1));
                            }
                            Flow::Return => return Ok(Flow::Return),
                        }
                    }
                }
                Instr::If(bt, then, els, _) => {
                    let (params, results) = self.block_arity(bt);
                    let cond = pop_i32(stack)?;
                    let base = stack.len().saturating_sub(params);
                    let body = if cond != 0 { then } else { els };
                    match self.exec(body, locals, stack, host)? {
                        Flow::Normal => {}
                        Flow::Branch(0) => {
                            keep_top(stack, base, results)?;
                        }
                        Flow::Branch(n) => {
                            return Ok(Flow::Branch(n - 1));
                        }
                        Flow::Return => return Ok(Flow::Return),
                    }
                }
                Instr::Call(idx) => {
                    let ftype = self.module.func_type_of(*idx)
                        .ok_or(BrowserError::WasmError)?.clone();
                    let args = take_args(stack, ftype.params.len())?;
                    let results = self.call_func(*idx, args, host)?;
                    stack.extend(results);
                }
                Instr::CallIndirect(type_idx, _) => {
                    let ftype = self.module.types
                        .get(*type_idx as usize)
                        .ok_or(BrowserError::WasmError)?.clone();
                    let idx = pop_i32(stack)? as u32 as usize;
                    let func_idx = match self.table.get(idx) {
                        Some(Some(f)) => *f,
                        _ => return Err(BrowserError::WasmError),
                    };
                    // Type check against the declared signature.
                    let actual = self.module.func_type_of(func_idx)
                        .ok_or(BrowserError::WasmError)?;
                    if actual.params != ftype.params
                        || actual.results != ftype.results
                    {
                        return Err(BrowserError::WasmError);
                    }
                    let args = take_args(stack, ftype.params.len())?;
                    let results = self.call_func(func_idx, args, host)?;
                    stack.extend(results);
                }
                Instr::Load(op, _, offset) => {
                    let addr = pop_i32(stack)? as u32 as u64
                        + *offset as u64;
                    let v = self.load(*op, addr as usize)?;
                    stack.push(v);
                }
                Instr::Store(op, _, offset) => {
                    let v = stack.pop().ok_or(BrowserError::WasmError)?;
                    let addr = pop_i32(stack)? as u32 as u64
                        + *offset as u64;
                    self.store(*op, addr as usize, v)?;
                }
                Instr::MemorySize => {
                    let pages = self.memories.first()
                        .map(|m| m.pages()).unwrap_or(0);
                    stack.push(Value::I32(pages as i32));
                }
                Instr::MemoryGrow => {
                    let delta = pop_i32(stack)? as u32;
                    let old = match self.memories.first_mut() {
                        Some(m) => m.grow(delta),
                        None => -1,
                    };
                    stack.push(Value::I32(old));
                }
                Instr::Numeric(op) => {
                    numeric(*op, stack)?;
                }
                Instr::Misc(sub, a, _b) => {
                    self.misc(*sub, *a, stack)?;
                }
            }
        }
        Ok(Flow::Normal)
    }

    fn misc(&mut self, sub: u32, a: u32, stack: &mut Vec<Value>)
        -> Result<(), BrowserError>
    {
        match sub {
            0..=7 => {
                // trunc_sat
                let v = stack.pop().ok_or(BrowserError::WasmError)?;
                // 0..=3: i32 from f32_s, f32_u, f64_s, f64_u;
                // 4..=7: i64 likewise.
                let out = match sub {
                    0 => Value::I32(sat_i32(v.as_f32() as f64, false)),
                    1 => Value::I32(sat_i32(v.as_f32() as f64, true)),
                    2 => Value::I32(sat_i32(v.as_f64(), false)),
                    3 => Value::I32(sat_i32(v.as_f64(), true)),
                    4 => Value::I64(sat_i64(v.as_f32() as f64, false)),
                    5 => Value::I64(sat_i64(v.as_f32() as f64, true)),
                    6 => Value::I64(sat_i64(v.as_f64(), false)),
                    _ => Value::I64(sat_i64(v.as_f64(), true)),
                };
                stack.push(out);
            }
            8 => {
                // memory.init data_idx
                let n = pop_i32(stack)? as u32 as usize;
                let s = pop_i32(stack)? as u32 as usize;
                let d = pop_i32(stack)? as u32 as usize;
                let seg = self.module.data.get(a as usize)
                    .ok_or(BrowserError::WasmError)?.clone();
                let dropped = self.data_dropped
                    .get(a as usize).copied().unwrap_or(true);
                let src: &[u8] = if dropped { &[] } else { &seg.data };
                if s + n > src.len() {
                    return Err(BrowserError::WasmError);
                }
                let bytes = src[s..s + n].to_vec();
                let mem = self.memories.first_mut()
                    .ok_or(BrowserError::WasmError)?;
                if d + n > mem.data.len() {
                    return Err(BrowserError::WasmError);
                }
                mem.data[d..d + n].copy_from_slice(&bytes);
            }
            9 => {
                if let Some(slot) = self.data_dropped.get_mut(a as usize) {
                    *slot = true;
                }
            }
            10 => {
                let n = pop_i32(stack)? as u32 as usize;
                let s = pop_i32(stack)? as u32 as usize;
                let d = pop_i32(stack)? as u32 as usize;
                let mem = self.memories.first_mut()
                    .ok_or(BrowserError::WasmError)?;
                if s + n > mem.data.len() || d + n > mem.data.len() {
                    return Err(BrowserError::WasmError);
                }
                mem.data.copy_within(s..s + n, d);
            }
            11 => {
                let n = pop_i32(stack)? as u32 as usize;
                let val = pop_i32(stack)? as u8;
                let d = pop_i32(stack)? as u32 as usize;
                let mem = self.memories.first_mut()
                    .ok_or(BrowserError::WasmError)?;
                if d + n > mem.data.len() {
                    return Err(BrowserError::WasmError);
                }
                for b in &mut mem.data[d..d + n] {
                    *b = val;
                }
            }
            12 => {
                // table.init elem_idx table_idx
                let n = pop_i32(stack)? as u32 as usize;
                let s = pop_i32(stack)? as u32 as usize;
                let d = pop_i32(stack)? as u32 as usize;
                let seg = self.module.elems.get(a as usize)
                    .ok_or(BrowserError::WasmError)?.clone();
                let dropped = self.elem_dropped
                    .get(a as usize).copied().unwrap_or(true);
                let src: &[u32] = if dropped { &[] } else { &seg.funcs };
                if s + n > src.len() || d + n > self.table.len() {
                    return Err(BrowserError::WasmError);
                }
                for i in 0..n {
                    let f = src[s + i];
                    self.table[d + i] =
                        if f == u32::MAX { None } else { Some(f) };
                }
            }
            13 => {
                if let Some(slot) = self.elem_dropped.get_mut(a as usize) {
                    *slot = true;
                }
            }
            14 => {
                let n = pop_i32(stack)? as u32 as usize;
                let s = pop_i32(stack)? as u32 as usize;
                let d = pop_i32(stack)? as u32 as usize;
                if s + n > self.table.len() || d + n > self.table.len() {
                    return Err(BrowserError::WasmError);
                }
                let tmp: Vec<Option<u32>> =
                    self.table[s..s + n].to_vec();
                self.table[d..d + n].copy_from_slice(&tmp);
            }
            15 => {
                stack.push(Value::I32(self.table.len() as i32));
            }
            16 => {
                let init = pop_i32(stack)?;
                let delta = pop_i32(stack)? as u32 as usize;
                let old = self.table.len();
                if old + delta > MAX_TABLE_ELEMS as usize {
                    stack.push(Value::I32(-1));
                } else {
                    self.table.resize(old + delta,
                        if init < 0 { None } else { Some(init as u32) });
                    stack.push(Value::I32(old as i32));
                }
            }
            17 => {
                let n = pop_i32(stack)? as u32 as usize;
                let val = pop_i32(stack)?;
                let d = pop_i32(stack)? as u32 as usize;
                if d + n > self.table.len() {
                    return Err(BrowserError::WasmError);
                }
                for slot in &mut self.table[d..d + n] {
                    *slot = if val < 0 { None } else { Some(val as u32) };
                }
            }
            _ => return Err(BrowserError::WasmError),
        }
        Ok(())
    }

    fn load(&self, op: u8, addr: usize) -> Result<Value, BrowserError> {
        let mem = self.memories.first()
            .ok_or(BrowserError::WasmError)?;
        let read = |n: usize| -> Result<u64, BrowserError> {
            if addr + n > mem.data.len() {
                return Err(BrowserError::WasmError);
            }
            let mut v = 0u64;
            for i in 0..n {
                v |= (mem.data[addr + i] as u64) << (8 * i);
            }
            Ok(v)
        };
        Ok(match op {
            0x28 => Value::I32(read(4)? as u32 as i32),
            0x29 => Value::I64(read(8)? as i64),
            0x2A => Value::F32(f32::from_bits(read(4)? as u32)),
            0x2B => Value::F64(f64::from_bits(read(8)?)),
            0x2C => Value::I32(read(1)? as u8 as i8 as i32),
            0x2D => Value::I32(read(1)? as i32),
            0x2E => Value::I32(read(2)? as u16 as i16 as i32),
            0x2F => Value::I32(read(2)? as i32),
            0x30 => Value::I64(read(1)? as u8 as i8 as i64),
            0x31 => Value::I64(read(1)? as i64),
            0x32 => Value::I64(read(2)? as u16 as i16 as i64),
            0x33 => Value::I64(read(2)? as i64),
            0x34 => Value::I64(read(4)? as u32 as i32 as i64),
            0x35 => Value::I64(read(4)? as i64),
            _ => return Err(BrowserError::WasmError),
        })
    }

    fn store(&mut self, op: u8, addr: usize, v: Value)
        -> Result<(), BrowserError>
    {
        let (bits, n): (u64, usize) = match op {
            0x36 => (v.as_i32() as u32 as u64, 4),
            0x37 => (v.as_i64() as u64, 8),
            0x38 => (v.as_f32().to_bits() as u64, 4),
            0x39 => (v.as_f64().to_bits(), 8),
            0x3A => (v.as_i32() as u8 as u64, 1),
            0x3B => (v.as_i32() as u16 as u64, 2),
            0x3C => (v.as_i64() as u8 as u64, 1),
            0x3D => (v.as_i64() as u16 as u64, 2),
            0x3E => (v.as_i64() as u32 as u64, 4),
            _ => return Err(BrowserError::WasmError),
        };
        let mem = self.memories.first_mut()
            .ok_or(BrowserError::WasmError)?;
        if addr + n > mem.data.len() {
            return Err(BrowserError::WasmError);
        }
        for i in 0..n {
            mem.data[addr + i] = (bits >> (8 * i)) as u8;
        }
        Ok(())
    }
}

fn keep_top(stack: &mut Vec<Value>, base: usize, n: usize)
    -> Result<(), BrowserError>
{
    if stack.len() < base + n {
        // Branching out with fewer values than the block
        // declares: invalid module (no validator yet), trap
        // rather than silently keeping the wrong stack.
        return Err(BrowserError::WasmError);
    }
    if stack.len() > base + n {
        let top: Vec<Value> =
            stack.split_off(stack.len() - n);
        stack.truncate(base);
        stack.extend(top);
    }
    Ok(())
}

fn pop_i32(stack: &mut Vec<Value>) -> Result<i32, BrowserError> {
    stack.pop().map(|v| v.as_i32()).ok_or(BrowserError::WasmError)
}

fn take_args(stack: &mut Vec<Value>, n: usize)
    -> Result<Vec<Value>, BrowserError>
{
    if stack.len() < n {
        return Err(BrowserError::WasmError);
    }
    Ok(stack.split_off(stack.len() - n))
}

fn sat_i32(v: f64, unsigned: bool) -> i32 {
    if v.is_nan() {
        return 0;
    }
    if unsigned {
        if v <= 0.0 { 0 }
        else if v >= 4294967295.0 { -1 }
        else { v as u32 as i32 }
    } else if v <= -2147483648.0 {
        i32::MIN
    } else if v >= 2147483647.0 {
        i32::MAX
    } else {
        v as i32
    }
}

fn sat_i64(v: f64, unsigned: bool) -> i64 {
    if v.is_nan() {
        return 0;
    }
    if unsigned {
        if v <= 0.0 { 0 }
        else if v >= 18446744073709551615.0 { -1 }
        else { v as u64 as i64 }
    } else if v <= -9223372036854775808.0 {
        i64::MIN
    } else if v >= 9223372036854775807.0 {
        i64::MAX
    } else {
        v as i64
    }
}

// core has no f32/f64 floor/ceil/trunc/sqrt in this build-std
// config (std-only methods; same reason js.rs, image.rs and
// ttf.rs carry their own helpers). Truncation clears the
// fractional mantissa bits, so it is exact at every magnitude
// (an `as i64` cast would saturate) and preserves signed zero,
// NaN and infinities, as the Wasm numeric ops require.
fn trunc_f32(x: f32) -> f32 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let bits = x.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    if exp < 0 {
        f32::from_bits(bits & (1u32 << 31)) // |x| < 1: signed zero
    } else if exp >= 23 {
        x // already integral
    } else {
        f32::from_bits(bits & (!0u32 << (23 - exp)))
    }
}

fn floor_f32(x: f32) -> f32 {
    let t = trunc_f32(x);
    if x < 0.0 && t != x { t - 1.0 } else { t }
}

fn ceil_f32(x: f32) -> f32 {
    let t = trunc_f32(x);
    if x > 0.0 && t != x { t + 1.0 } else { t }
}

fn trunc_f64(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
    if exp < 0 {
        f64::from_bits(bits & (1u64 << 63)) // |x| < 1: signed zero
    } else if exp >= 52 {
        x // already integral
    } else {
        f64::from_bits(bits & (!0u64 << (52 - exp)))
    }
}

fn floor_f64(x: f64) -> f64 {
    let t = trunc_f64(x);
    if x < 0.0 && t != x { t - 1.0 } else { t }
}

fn ceil_f64(x: f64) -> f64 {
    let t = trunc_f64(x);
    if x > 0.0 && t != x { t + 1.0 } else { t }
}

fn isqrt_u128(n: u128) -> u128 {
    if n == 0 {
        return 0;
    }
    // Newton iteration from above: the seed is >= sqrt(n) and
    // the iterates decrease monotonically to floor(sqrt(n)).
    let bitlen = 128 - n.leading_zeros();
    let mut y = 1u128 << ((bitlen + 1) / 2);
    loop {
        let next = (y + n / y) / 2;
        if next >= y {
            return y;
        }
        y = next;
    }
}

/// Correctly rounded sqrt (Wasm requires IEEE round-to-nearest),
/// by exact integer arithmetic: with x = m * 2^k, m normalised
/// to [2^52, 2^54) and k even, the result significand is
/// round(sqrt(m * 2^52)). No tie is possible (that would need a
/// fractional .25), so round up iff the remainder exceeds the
/// integer root.
fn sqrt_f64(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x < 0.0 {
        return f64::NAN; // includes -inf; -0 falls through below
    }
    if x == 0.0 || x.is_infinite() {
        return x;
    }
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let mant = bits & ((1u64 << 52) - 1);
    let (mut m, mut k): (u128, i32) = if exp == 0 {
        (mant as u128, -1074) // subnormal
    } else {
        (((1u64 << 52) | mant) as u128, exp - 1023 - 52)
    };
    while m < (1u128 << 52) {
        m <<= 2;
        k -= 2;
    }
    if k & 1 != 0 {
        m <<= 1;
        k -= 1;
    }
    let a = m << 52;
    let mut sig = isqrt_u128(a);
    if a - sig * sig > sig {
        sig += 1;
    }
    let mut biased = k / 2 + 26 + 1023;
    if sig == (1u128 << 53) {
        sig >>= 1;
        biased += 1;
    }
    f64::from_bits(((biased as u64) << 52) | (sig as u64 - (1u64 << 52)))
}

fn sqrt_f32(x: f32) -> f32 {
    if x.is_nan() {
        x
    } else if x < 0.0 {
        f32::NAN
    } else if x == 0.0 || x.is_infinite() {
        x
    } else {
        // f64 has more than twice f32's significand bits, so
        // rounding the exact f64 root to f32 cannot double-round
        // to the wrong neighbour.
        sqrt_f64(x as f64) as f32
    }
}

fn trunc_i32(v: f64, unsigned: bool) -> Result<i32, BrowserError> {
    if v.is_nan() {
        return Err(BrowserError::WasmError);
    }
    let t = trunc_f64(v);
    if unsigned {
        if t <= -1.0 || t >= 4294967296.0 {
            return Err(BrowserError::WasmError);
        }
        Ok(t as u32 as i32)
    } else {
        if t < -2147483648.0 || t >= 2147483648.0 {
            return Err(BrowserError::WasmError);
        }
        Ok(t as i32)
    }
}

fn trunc_i64(v: f64, unsigned: bool) -> Result<i64, BrowserError> {
    if v.is_nan() {
        return Err(BrowserError::WasmError);
    }
    let t = trunc_f64(v);
    if unsigned {
        if t <= -1.0 || t >= 18446744073709551616.0 {
            return Err(BrowserError::WasmError);
        }
        Ok(t as u64 as i64)
    } else {
        if t < -9223372036854775808.0 || t >= 9223372036854775808.0 {
            return Err(BrowserError::WasmError);
        }
        Ok(t as i64)
    }
}

fn fmin64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_negative() || b.is_sign_negative() {
            -0.0
        } else {
            0.0
        }
    } else if a < b { a } else { b }
}

fn fmax64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_positive() || b.is_sign_positive() {
            0.0
        } else {
            -0.0
        }
    } else if a > b { a } else { b }
}

fn numeric(op: u8, stack: &mut Vec<Value>) -> Result<(), BrowserError> {
    macro_rules! pop {
        () => {
            stack.pop().ok_or(BrowserError::WasmError)?
        };
    }
    macro_rules! bin_i32 {
        ($f:expr) => {{
            let b = pop!().as_i32();
            let a = pop!().as_i32();
            let f: &dyn Fn(i32, i32) -> Result<i32, BrowserError> = &$f;
            stack.push(Value::I32(f(a, b)?));
        }};
    }
    macro_rules! bin_i64 {
        ($f:expr) => {{
            let b = pop!().as_i64();
            let a = pop!().as_i64();
            let f: &dyn Fn(i64, i64) -> Result<i64, BrowserError> = &$f;
            stack.push(Value::I64(f(a, b)?));
        }};
    }
    macro_rules! cmp_i32 {
        ($f:expr) => {{
            let b = pop!().as_i32();
            let a = pop!().as_i32();
            let f: &dyn Fn(i32, i32) -> bool = &$f;
            stack.push(Value::I32(if f(a, b) { 1 } else { 0 }));
        }};
    }
    macro_rules! cmp_i64 {
        ($f:expr) => {{
            let b = pop!().as_i64();
            let a = pop!().as_i64();
            let f: &dyn Fn(i64, i64) -> bool = &$f;
            stack.push(Value::I32(if f(a, b) { 1 } else { 0 }));
        }};
    }
    match op {
        // i32 comparisons
        0x45 => { let a = pop!().as_i32();
            stack.push(Value::I32(if a == 0 { 1 } else { 0 })); }
        0x46 => cmp_i32!(|a, b| a == b),
        0x47 => cmp_i32!(|a, b| a != b),
        0x48 => cmp_i32!(|a, b| a < b),
        0x49 => cmp_i32!(|a, b| (a as u32) < (b as u32)),
        0x4A => cmp_i32!(|a, b| a > b),
        0x4B => cmp_i32!(|a, b| (a as u32) > (b as u32)),
        0x4C => cmp_i32!(|a, b| a <= b),
        0x4D => cmp_i32!(|a, b| (a as u32) <= (b as u32)),
        0x4E => cmp_i32!(|a, b| a >= b),
        0x4F => cmp_i32!(|a, b| (a as u32) >= (b as u32)),
        // i64 comparisons
        0x50 => { let a = pop!().as_i64();
            stack.push(Value::I32(if a == 0 { 1 } else { 0 })); }
        0x51 => cmp_i64!(|a, b| a == b),
        0x52 => cmp_i64!(|a, b| a != b),
        0x53 => cmp_i64!(|a, b| a < b),
        0x54 => cmp_i64!(|a, b| (a as u64) < (b as u64)),
        0x55 => cmp_i64!(|a, b| a > b),
        0x56 => cmp_i64!(|a, b| (a as u64) > (b as u64)),
        0x57 => cmp_i64!(|a, b| a <= b),
        0x58 => cmp_i64!(|a, b| (a as u64) <= (b as u64)),
        0x59 => cmp_i64!(|a, b| a >= b),
        0x5A => cmp_i64!(|a, b| (a as u64) >= (b as u64)),
        // f32 comparisons
        0x5B..=0x60 => {
            let b = pop!().as_f32();
            let a = pop!().as_f32();
            let r = match op {
                0x5B => a == b, 0x5C => a != b, 0x5D => a < b,
                0x5E => a > b, 0x5F => a <= b, _ => a >= b,
            };
            stack.push(Value::I32(if r { 1 } else { 0 }));
        }
        // f64 comparisons
        0x61..=0x66 => {
            let b = pop!().as_f64();
            let a = pop!().as_f64();
            let r = match op {
                0x61 => a == b, 0x62 => a != b, 0x63 => a < b,
                0x64 => a > b, 0x65 => a <= b, _ => a >= b,
            };
            stack.push(Value::I32(if r { 1 } else { 0 }));
        }
        // i32 arithmetic
        0x67 => { let a = pop!().as_i32();
            stack.push(Value::I32(a.leading_zeros() as i32)); }
        0x68 => { let a = pop!().as_i32();
            stack.push(Value::I32(a.trailing_zeros() as i32)); }
        0x69 => { let a = pop!().as_i32();
            stack.push(Value::I32(a.count_ones() as i32)); }
        0x6A => bin_i32!(|a, b| Ok(a.wrapping_add(b))),
        0x6B => bin_i32!(|a, b| Ok(a.wrapping_sub(b))),
        0x6C => bin_i32!(|a, b| Ok(a.wrapping_mul(b))),
        0x6D => bin_i32!(|a, b| {
            if b == 0 || (a == i32::MIN && b == -1) {
                Err(BrowserError::WasmError)
            } else { Ok(a / b) }
        }),
        0x6E => bin_i32!(|a, b| {
            if b == 0 { Err(BrowserError::WasmError) }
            else { Ok(((a as u32) / (b as u32)) as i32) }
        }),
        0x6F => bin_i32!(|a, b| {
            if b == 0 { Err(BrowserError::WasmError) }
            else if a == i32::MIN && b == -1 { Ok(0) }
            else { Ok(a % b) }
        }),
        0x70 => bin_i32!(|a, b| {
            if b == 0 { Err(BrowserError::WasmError) }
            else { Ok(((a as u32) % (b as u32)) as i32) }
        }),
        0x71 => bin_i32!(|a, b| Ok(a & b)),
        0x72 => bin_i32!(|a, b| Ok(a | b)),
        0x73 => bin_i32!(|a, b| Ok(a ^ b)),
        0x74 => bin_i32!(|a, b| Ok(a.wrapping_shl(b as u32))),
        0x75 => bin_i32!(|a, b| Ok(a.wrapping_shr(b as u32))),
        0x76 => bin_i32!(|a, b|
            Ok(((a as u32).wrapping_shr(b as u32)) as i32)),
        0x77 => bin_i32!(|a, b| Ok(a.rotate_left(b as u32))),
        0x78 => bin_i32!(|a, b| Ok(a.rotate_right(b as u32))),
        // i64 arithmetic
        0x79 => { let a = pop!().as_i64();
            stack.push(Value::I64(a.leading_zeros() as i64)); }
        0x7A => { let a = pop!().as_i64();
            stack.push(Value::I64(a.trailing_zeros() as i64)); }
        0x7B => { let a = pop!().as_i64();
            stack.push(Value::I64(a.count_ones() as i64)); }
        0x7C => bin_i64!(|a, b| Ok(a.wrapping_add(b))),
        0x7D => bin_i64!(|a, b| Ok(a.wrapping_sub(b))),
        0x7E => bin_i64!(|a, b| Ok(a.wrapping_mul(b))),
        0x7F => bin_i64!(|a, b| {
            if b == 0 || (a == i64::MIN && b == -1) {
                Err(BrowserError::WasmError)
            } else { Ok(a / b) }
        }),
        0x80 => bin_i64!(|a, b| {
            if b == 0 { Err(BrowserError::WasmError) }
            else { Ok(((a as u64) / (b as u64)) as i64) }
        }),
        0x81 => bin_i64!(|a, b| {
            if b == 0 { Err(BrowserError::WasmError) }
            else if a == i64::MIN && b == -1 { Ok(0) }
            else { Ok(a % b) }
        }),
        0x82 => bin_i64!(|a, b| {
            if b == 0 { Err(BrowserError::WasmError) }
            else { Ok(((a as u64) % (b as u64)) as i64) }
        }),
        0x83 => bin_i64!(|a, b| Ok(a & b)),
        0x84 => bin_i64!(|a, b| Ok(a | b)),
        0x85 => bin_i64!(|a, b| Ok(a ^ b)),
        0x86 => bin_i64!(|a, b| Ok(a.wrapping_shl(b as u32))),
        0x87 => bin_i64!(|a, b| Ok(a.wrapping_shr(b as u32))),
        0x88 => bin_i64!(|a, b|
            Ok(((a as u64).wrapping_shr(b as u32)) as i64)),
        0x89 => bin_i64!(|a, b| Ok(a.rotate_left(b as u32))),
        0x8A => bin_i64!(|a, b| Ok(a.rotate_right(b as u32))),
        // f32 arithmetic
        0x8B..=0x98 => {
            let r: f32 = match op {
                0x8B => pop!().as_f32().abs(),
                0x8C => -pop!().as_f32(),
                0x8D => ceil_f32(pop!().as_f32()),
                0x8E => floor_f32(pop!().as_f32()),
                0x8F => trunc_f32(pop!().as_f32()),
                0x90 => {
                    let a = pop!().as_f32();
                    // round half to even
                    let f = floor_f32(a);
                    let d = a - f;
                    let r = if d < 0.5 { f }
                    else if d > 0.5 { f + 1.0 }
                    else if (f % 2.0) == 0.0 { f } else { f + 1.0 };
                    if r == 0.0 { r.copysign(a) } else { r }
                }
                0x91 => sqrt_f32(pop!().as_f32()),
                _ => {
                    let b = pop!().as_f32();
                    let a = pop!().as_f32();
                    match op {
                        0x92 => a + b,
                        0x93 => a - b,
                        0x94 => a * b,
                        0x95 => a / b,
                        0x96 => fmin64(a as f64, b as f64) as f32,
                        0x97 => fmax64(a as f64, b as f64) as f32,
                        _ => a.copysign(b),
                    }
                }
            };
            stack.push(Value::F32(r));
        }
        // f64 arithmetic
        0x99..=0xA6 => {
            let r: f64 = match op {
                0x99 => pop!().as_f64().abs(),
                0x9A => -pop!().as_f64(),
                0x9B => ceil_f64(pop!().as_f64()),
                0x9C => floor_f64(pop!().as_f64()),
                0x9D => trunc_f64(pop!().as_f64()),
                0x9E => {
                    let a = pop!().as_f64();
                    let f = floor_f64(a);
                    let d = a - f;
                    let r = if d < 0.5 { f }
                    else if d > 0.5 { f + 1.0 }
                    else if (f % 2.0) == 0.0 { f } else { f + 1.0 };
                    if r == 0.0 { r.copysign(a) } else { r }
                }
                0x9F => sqrt_f64(pop!().as_f64()),
                _ => {
                    let b = pop!().as_f64();
                    let a = pop!().as_f64();
                    match op {
                        0xA0 => a + b,
                        0xA1 => a - b,
                        0xA2 => a * b,
                        0xA3 => a / b,
                        0xA4 => fmin64(a, b),
                        0xA5 => fmax64(a, b),
                        _ => a.copysign(b),
                    }
                }
            };
            stack.push(Value::F64(r));
        }
        // conversions
        0xA7 => { let a = pop!().as_i64();
            stack.push(Value::I32(a as i32)); }
        0xA8 => { let a = pop!().as_f32();
            stack.push(Value::I32(trunc_i32(a as f64, false)?)); }
        0xA9 => { let a = pop!().as_f32();
            stack.push(Value::I32(trunc_i32(a as f64, true)?)); }
        0xAA => { let a = pop!().as_f64();
            stack.push(Value::I32(trunc_i32(a, false)?)); }
        0xAB => { let a = pop!().as_f64();
            stack.push(Value::I32(trunc_i32(a, true)?)); }
        0xAC => { let a = pop!().as_i32();
            stack.push(Value::I64(a as i64)); }
        0xAD => { let a = pop!().as_i32();
            stack.push(Value::I64((a as u32) as i64)); }
        0xAE => { let a = pop!().as_f32();
            stack.push(Value::I64(trunc_i64(a as f64, false)?)); }
        0xAF => { let a = pop!().as_f32();
            stack.push(Value::I64(trunc_i64(a as f64, true)?)); }
        0xB0 => { let a = pop!().as_f64();
            stack.push(Value::I64(trunc_i64(a, false)?)); }
        0xB1 => { let a = pop!().as_f64();
            stack.push(Value::I64(trunc_i64(a, true)?)); }
        0xB2 => { let a = pop!().as_i32();
            stack.push(Value::F32(a as f32)); }
        0xB3 => { let a = pop!().as_i32();
            stack.push(Value::F32((a as u32) as f32)); }
        0xB4 => { let a = pop!().as_i64();
            stack.push(Value::F32(a as f32)); }
        0xB5 => { let a = pop!().as_i64();
            stack.push(Value::F32((a as u64) as f32)); }
        0xB6 => { let a = pop!().as_f64();
            stack.push(Value::F32(a as f32)); }
        0xB7 => { let a = pop!().as_i32();
            stack.push(Value::F64(a as f64)); }
        0xB8 => { let a = pop!().as_i32();
            stack.push(Value::F64((a as u32) as f64)); }
        0xB9 => { let a = pop!().as_i64();
            stack.push(Value::F64(a as f64)); }
        0xBA => { let a = pop!().as_i64();
            stack.push(Value::F64((a as u64) as f64)); }
        0xBB => { let a = pop!().as_f32();
            stack.push(Value::F64(a as f64)); }
        0xBC => { let a = pop!().as_f32();
            stack.push(Value::I32(a.to_bits() as i32)); }
        0xBD => { let a = pop!().as_f64();
            stack.push(Value::I64(a.to_bits() as i64)); }
        0xBE => { let a = pop!().as_i32();
            stack.push(Value::F32(f32::from_bits(a as u32))); }
        0xBF => { let a = pop!().as_i64();
            stack.push(Value::F64(f64::from_bits(a as u64))); }
        0xC0 => { let a = pop!().as_i32();
            stack.push(Value::I32(a as i8 as i32)); }
        0xC1 => { let a = pop!().as_i32();
            stack.push(Value::I32(a as i16 as i32)); }
        0xC2 => { let a = pop!().as_i64();
            stack.push(Value::I64(a as i8 as i64)); }
        0xC3 => { let a = pop!().as_i64();
            stack.push(Value::I64(a as i16 as i64)); }
        0xC4 => { let a = pop!().as_i64();
            stack.push(Value::I64(a as i32 as i64)); }
        _ => return Err(BrowserError::WasmError),
    }
    Ok(())
}
