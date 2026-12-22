//! PHP-to-ZIPP register bytecode emitter (uses only base `Instr` opcodes).
//!
//! ABI of every compiled PHP function / method / closure / file body:
//!   reg 0 (`REG_FN`):    `this` — the PHP function/context record (holds `.uses`, `.statics`)
//!   reg 1 (`REG_ARGS`):  JS Array of bound arguments (by-ref params arrive as `PhpRef`)
//!   reg 2 (`REG_THIS`):  `$this` PhpObject (or `null`)
//!   reg 3 (`REG_CALLED`): late-static-binding `static::` class metadata (or `null`)
//!   reg 4 (`REG_SCOPE`): caller `Map<string, PhpRef>` for top-level / `include` bodies (or `null`)

use super::resolve::NsResolver;
use super::symtable::{is_superglobal, FnScopeInfo};
use crate::bytecode::{CallSite, FuncProto, Instr, Program, Reg};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use zipp_phpparse::ast::{ClosureUse, Param};

pub(super) type R<T> = Result<T, String>;

pub(super) const MAX_FUNCTIONS: usize = 32768;
pub(super) const MAX_INSTRUCTIONS: usize = 1 << 20;
pub(super) const MAX_DEPTH: usize = 128;

pub(super) const REG_FN: Reg = 0;
pub(super) const REG_ARGS: Reg = 1;
pub(super) const REG_THIS: Reg = 2;
pub(super) const REG_CALLED: Reg = 3;
pub(super) const REG_SCOPE: Reg = 4;

/// Context of one enclosing loop or switch (for PHP's `break N` and `continue N`).
pub(super) struct LoopCtx {
    pub breaks: Vec<usize>,
    pub continues: Vec<usize>,
    pub handler_depth: usize,
}

/// How a property is lent out as a cell.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PropHold {
    /// The property shares the cell meanwhile, as PHP code that runs then can see it.
    Bind,
    /// It keeps its value, and gets the cell's afterwards: for builtins that call no PHP code.
    Lend,
}

/// A property whose cell is in use by a call or loop. `cell` is null if it was not needed.
#[derive(Clone)]
pub(super) struct HeldProp {
    pub obj: Reg,
    pub name: Reg,
    pub cell: Reg,
    pub hold: PropHold,
}

/// Source-file context for magic constants (`__FILE__`, `__DIR__`, `__LINE__`).
#[derive(Clone)]
pub(super) struct FileCtx {
    pub file: String,
    pub dir: String,
    pub lines: Vec<u32>,
    pub strict_types: bool,
    /// Identifies the file in the positions of its call sites (`R.unit`).
    pub unit: u32,
    /// Hash of the source, for names that must differ between versions of the file.
    pub stamp: u32,
}

/// Set in the `col` of every PHP call site: the rest of it is the file's `unit`, which tells PHP
/// frames in an error's stack from those of the runtime (`UNIT_BASE` in runtime/oop.js).
const UNIT_BASE: u32 = 0x4000_0000;

impl FileCtx {
    pub fn new(file: &str, dir: &str, source: &str) -> Self {
        let mut lines = vec![0u32];
        for (i, &b) in source.as_bytes().iter().enumerate() {
            if b == b'\n' {
                lines.push(i as u32 + 1);
            }
        }
        // FNV-1a; the path's is cut to the 30 bits below `UNIT_BASE`.
        let fnv = |text: &str| text.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
        Self {
            file: file.to_owned(),
            dir: dir.to_owned(),
            lines,
            strict_types: false,
            unit: fnv(file) & (UNIT_BASE - 1),
            stamp: fnv(source),
        }
    }

    pub fn line_of(&self, offset: u32) -> i64 {
        self.lines.partition_point(|&start| start <= offset).max(1) as i64
    }
}

/// Storage kind of a variable inside a non-dynamic-scope function.
#[derive(Debug, Clone, Copy)]
pub(super) enum VarSlot {
    /// Register holds the PHP value directly.
    Plain(Reg),
    /// Register holds a `PhpRef` box `{ __php: 5, v }`.
    Ref(Reg),
}

/// Where compiled `FuncProto`s are appended (either directly to a `Program` or to a
/// dynamic-include `Vec<FuncProto>` with a base function ID offset).
pub(super) enum FuncSink<'a> {
    Program(&'a RefCell<Program>),
    Dynamic {
        base_id: u32,
        protos: &'a RefCell<Vec<FuncProto>>,
    },
}

impl<'a> FuncSink<'a> {
    pub fn push(&self, proto: FuncProto) -> R<u32> {
        match self {
            FuncSink::Program(p) => {
                let mut p = p.borrow_mut();
                if p.functions.len() >= MAX_FUNCTIONS {
                    return Err("PHP: function count limit exceeded".into());
                }
                let id = p.functions.len() as u32;
                p.functions.push(proto);
                Ok(id)
            }
            FuncSink::Dynamic { base_id, protos } => {
                let mut v = protos.borrow_mut();
                let id = *base_id + v.len() as u32;
                v.push(proto);
                Ok(id)
            }
        }
    }

    pub fn next_id(&self) -> u32 {
        match self {
            FuncSink::Program(p) => p.borrow().functions.len() as u32,
            FuncSink::Dynamic { base_id, protos } => *base_id + protos.borrow().len() as u32,
        }
    }

    pub fn alloc_global(&self, name: String) -> Option<u32> {
        match self {
            FuncSink::Program(p) => {
                let mut p = p.borrow_mut();
                let idx = p.global_names.len() as u32;
                p.global_names.push(name);
                // Array caches read their slot before the first write. Seed it
                // with undefined, then let function hoisting fill self slots.
                p.global_count = p.global_count.max(idx + 1);
                p.hoisted_globals.push(idx);
                Some(idx)
            }
            FuncSink::Dynamic { .. } => None,
        }
    }
}

pub(super) struct PhpEmitter<'a> {
    pub proto: FuncProto,
    pub rt_slot: u32,
    pub sink: &'a FuncSink<'a>,
    pub file: FileCtx,
    pub ns: NsResolver,
    /// Enclosing class FQN (when compiling a method or closure inside a class).
    pub class_name: Option<String>,
    /// Declared simple non-readonly, hook-free properties on `class_name`
    /// mapping `prop_name -> Option<TYPEOF_NAMES code>` (`Some(7)` for `int`, `Some(1)` for `string`,
    /// `Some(2)` for `bool`, `Some(0)` for `float`, `None` for untyped).
    pub class_fast_props: HashMap<String, Option<u8>>,
    /// Names of the private instance properties declared on `class_name`.
    pub class_private_props: HashSet<String>,
    /// The code is in a closure or arrow function.
    pub in_closure: bool,
    /// Lowercase names of `private` methods declared on `class_name`.
    pub class_private_methods: std::collections::HashSet<String>,
    /// Enclosing trait FQN (for `__TRAIT__`).
    pub trait_name: Option<String>,
    /// Enclosing function/method name (for `__FUNCTION__` / `__METHOD__`).
    pub fn_name: String,

    pub next: usize,
    high: usize,

    /// Fixed register holding `__zipp_php` (`R`).
    pub r_rt: Reg,
    /// Fixed register holding the active `Map<string, PhpRef>` when `use_scope_map` is true.
    pub r_scope: Option<Reg>,
    /// Fixed register holding the resolved `callerScopeCls` class metadata (or `null`).
    pub r_scope_cls: Option<Reg>,

    /// Variable slots when `use_scope_map == false`.
    pub vars: BTreeMap<String, VarSlot>,
    pub use_scope_map: bool,

    pub loops: Vec<LoopCtx>,
    pub handler_depth: usize,
    pub labels: HashMap<String, (u32, usize)>,
    pub pending_gotos: Vec<(String, usize, usize)>,

    /// Declared with `&`: `return` hands the variable's cell to the caller.
    pub returns_ref: bool,
    /// A generator declared with `&`: `yield` hands out the variable's cell.
    pub yields_ref: bool,
    /// A declared return type other than `void` and `never`: falling off the end returns
    /// `undefined`, which the runtime reports as "none returned".
    pub must_return: bool,
    /// The next expression is the target of a `->`, `[]` or call, so a `?->` in it skips the
    /// whole chain it is part of.
    pub in_chain: bool,
    /// By-reference parameters and captures, whose cells the caller or the closure holds.
    borrowed: HashSet<String>,
    /// Variables of the by-reference `foreach` loops seen so far.
    pub loop_refs: BTreeSet<String>,
    /// The code always runs with a `$this`: a method that is not static, or a property hook.
    pub has_this: bool,
    /// Properties lent to the arguments of the call being emitted.
    pub held: Vec<HeldProp>,
    /// Properties lent to the enclosing by-reference `foreach` loops.
    pub loop_held: Vec<HeldProp>,
    /// Jumps taken by the `?->` of the enclosing chains when their object is null.
    pub short_circuits: Vec<Vec<usize>>,
    temps: usize,

    /// Line of the code being emitted, and where the lines change (`FuncProto::call_sites`).
    line: u32,
    sites: Vec<CallSite>,

    string_ids: HashMap<String, u32>,
    string_consts: HashMap<u32, u32>,
    float_consts: HashMap<u64, u32>,
}

impl<'a> PhpEmitter<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: &str,
        rt_slot: u32,
        sink: &'a FuncSink<'a>,
        file: FileCtx,
        ns: NsResolver,
        class_name: Option<String>,
        trait_name: Option<String>,
        fn_name: String,
        scope_info: &FnScopeInfo,
        params: &[Param],
        uses: &[ClosureUse],
        is_top_level: bool,
        is_direct: bool,
    ) -> R<Self> {
        let mut proto = crate::compile::placeholder(name);
        proto.is_strict = true;
        proto.non_constructable = true;
        proto.simple_params = true;
        proto.param_count = 4; // (args, phpThis, calledCls, scopeMap)
        proto.length = 4;
        proto.is_generator = scope_info.is_generator;

        let mut e = Self {
            proto,
            rt_slot,
            sink,
            file,
            ns,
            class_name,
            class_fast_props: HashMap::new(),
            class_private_props: HashSet::new(),
            in_closure: name == "{closure}",
            class_private_methods: std::collections::HashSet::new(),
            trait_name,
            fn_name,
            next: 5, // regs 0..=4 are ABI registers
            high: 5,
            r_rt: 0,
            r_scope: None,
            r_scope_cls: None,
            vars: BTreeMap::new(),
            use_scope_map: scope_info.use_scope_map,
            loops: Vec::new(),
            handler_depth: 0,
            labels: HashMap::new(),
            pending_gotos: Vec::new(),
            returns_ref: false,
            yields_ref: false,
            must_return: false,
            in_chain: false,
            borrowed: (params.iter().filter(|p| p.by_ref).map(|p| p.name.clone()))
                .chain(uses.iter().filter(|u| u.by_ref).map(|u| u.name.clone()))
                .collect(),
            loop_refs: BTreeSet::new(),
            has_this: false,
            held: Vec::new(),
            loop_held: Vec::new(),
            short_circuits: Vec::new(),
            temps: 0,
            line: 0,
            sites: Vec::new(),
            string_ids: HashMap::new(),
            string_consts: HashMap::new(),
            float_consts: HashMap::new(),
        };

        // Load `__zipp_php` into a fixed register.
        let r_rt = e.alloc()?;
        e.emit(Instr::LoadGlobal {
            dst: r_rt,
            idx: rt_slot,
        })?;
        e.r_rt = r_rt;

        // Resolve enclosing class scope metadata once:
        // - Closures read `REG_FN.scopeCls` dynamically so `Closure::bind` / `bindTo` / `call` work!
        // - Methods/traits read `REG_FN.owner` (fast single GetProp; works for trait methods too!).
        // - Default thunks fall back to static class resolution.
        if name == "{closure}" {
            let r_cls = e.prop(REG_FN, "scopeCls")?;
            e.r_scope_cls = Some(r_cls);
        } else if name == "<default>" {
            if let Some(cls) = e.class_name.clone() {
                let cname = e.string(&cls)?;
                let r_cls = e.helper("resolveCls", &[cname])?;
                e.r_scope_cls = Some(r_cls);
            }
        } else if e.class_name.is_some() || e.trait_name.is_some() {
            let r_cls = e.prop(REG_FN, "owner")?;
            e.r_scope_cls = Some(r_cls);
        }

        if scope_info.use_scope_map {
            let scope_reg = if is_top_level {
                REG_SCOPE
            } else {
                e.helper("newScope", &[])?
            };
            e.r_scope = Some(scope_reg);
            // Populate params into scope map
            for (i, p) in params.iter().enumerate() {
                let idx = e.small_int(i as i32)?;
                let val = e.alloc()?;
                e.emit(Instr::GetIndex {
                    dst: val,
                    obj: REG_ARGS,
                    key: idx,
                })?;
                let pname = e.string(&p.name)?;
                if p.by_ref {
                    e.helper("sbind", &[scope_reg, pname, val])?;
                } else {
                    e.helper("sset", &[scope_reg, pname, val])?;
                }
            }
            // Populate closure `use` captures into scope map
            if !uses.is_empty() {
                let uses_arr = e.prop(REG_FN, "uses")?;
                for (i, u) in uses.iter().enumerate() {
                    let idx = e.small_int(i as i32)?;
                    let val = e.alloc()?;
                    e.emit(Instr::GetIndex {
                        dst: val,
                        obj: uses_arr,
                        key: idx,
                    })?;
                    let uname = e.string(&u.name)?;
                    if u.by_ref {
                        e.helper("sbind", &[scope_reg, uname, val])?;
                    } else {
                        e.helper("sset", &[scope_reg, uname, val])?;
                    }
                }
            }
        } else {
            // Allocate registers for params first
            let mut allocated = std::collections::HashSet::new();
            for (i, p) in params.iter().enumerate() {
                if is_superglobal(&p.name) {
                    continue;
                }
                let val = if is_direct {
                    // Direct ABI: p0 arrives directly in reg 1, p1 directly in reg 4!
                    if i == 0 { REG_ARGS } else { REG_SCOPE }
                } else {
                    let idx = e.small_int(i as i32)?;
                    let v = e.alloc()?;
                    e.emit(Instr::GetIndex {
                        dst: v,
                        obj: REG_ARGS,
                        key: idx,
                    })?;
                    v
                };
                if scope_info.ref_vars.contains(&p.name) {
                    let cell = if p.by_ref { val } else { e.helper("ref", &[val])? };
                    e.vars.insert(p.name.clone(), VarSlot::Ref(cell));
                } else {
                    e.vars.insert(p.name.clone(), VarSlot::Plain(val));
                }
                allocated.insert(p.name.clone());
            }
            // Closure `use` captures
            if !uses.is_empty() {
                let uses_arr = e.prop(REG_FN, "uses")?;
                for (i, u) in uses.iter().enumerate() {
                    if is_superglobal(&u.name) || allocated.contains(&u.name) {
                        continue;
                    }
                    let idx = e.small_int(i as i32)?;
                    let val = e.alloc()?;
                    e.emit(Instr::GetIndex {
                        dst: val,
                        obj: uses_arr,
                        key: idx,
                    })?;
                    if scope_info.ref_vars.contains(&u.name) {
                        let cell = if u.by_ref { val } else { e.helper("ref", &[val])? };
                        e.vars.insert(u.name.clone(), VarSlot::Ref(cell));
                    } else {
                        e.vars.insert(u.name.clone(), VarSlot::Plain(val));
                    }
                    allocated.insert(u.name.clone());
                }
            }
            // Remaining locals start at PHP `null` (or `PhpRef(null)`).
            for name in &scope_info.locals {
                if allocated.contains(name) {
                    continue;
                }
                let n = e.null()?;
                if scope_info.ref_vars.contains(name) {
                    let cell = e.helper("ref", &[n])?;
                    e.vars.insert(name.clone(), VarSlot::Ref(cell));
                } else {
                    e.vars.insert(name.clone(), VarSlot::Plain(n));
                }
            }
        }

        if e.proto.is_generator {
            e.emit(Instr::GenStart)?;
        }
        Ok(e)
    }

    pub fn patch_gotos(&mut self) -> R<()> {
        for (name, jmp_pc, src_depth) in std::mem::take(&mut self.pending_gotos) {
            let Some(&(dst_pc, dst_depth)) = self.labels.get(&name) else {
                return Err(format!("PHP: 'goto' to undefined label '{name}'"));
            };
            self.proto.code[jmp_pc] = if src_depth > dst_depth {
                Instr::JumpFinally {
                    target: dst_pc,
                    floor: dst_depth as u16,
                }
            } else {
                Instr::Jump { target: dst_pc }
            };
        }
        Ok(())
    }

    pub fn finish(mut self) -> FuncProto {
        self.proto.reg_count = self.high.max(self.next) as u16;
        self.proto.code.shrink_to_fit();
        self.proto.constants.shrink_to_fit();
        self.proto.string_constants.shrink_to_fit();
        // Lookup takes the last of the sites that start latest, so an inner one that starts
        // together with the statement around it must follow it. Inner sites are noted first.
        self.sites.reverse();
        self.sites
            .sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
        self.proto.call_sites = std::mem::take(&mut self.sites).into_boxed_slice();
        self.proto
    }

    // ---- Source positions ----
    /// Run `emit` and note the line at `offset` for the code it emits.
    pub fn at_offset<T>(&mut self, offset: u32, emit: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let line = self.file.line_of(offset) as u32;
        if line == self.line {
            return emit(self);
        }
        let outer = std::mem::replace(&mut self.line, line);
        let start = self.here();
        let res = emit(self)?;
        self.line = outer;
        let end = self.here();
        if end > start {
            self.sites.push(CallSite {
                start,
                end,
                line,
                col: UNIT_BASE | self.file.unit,
            });
        }
        Ok(res)
    }

    /// Emitted once at the start of a file: names the file that its call sites refer to.
    pub fn emit_unit(&mut self) -> R<()> {
        let id = self.small_int(self.file.unit as i32)?;
        let path = self.file.file.clone();
        let path = self.string(&path)?;
        self.helper("unit", &[id, path])?;
        Ok(())
    }

    /// The current line and file, for a runtime call that records where an object was created.
    pub fn position_args(&mut self) -> R<(Reg, Reg)> {
        let path = self.file.file.clone();
        let path = self.string(&path)?;
        let line = self.small_int(self.line as i32)?;
        Ok((path, line))
    }

    // ---- Temporaries that stand for an already evaluated part of an assignment target ----
    /// A name that no PHP variable can have, for the value in `reg`.
    pub fn temp_var(&mut self, reg: Reg) -> String {
        self.temps += 1;
        let name = format!("\0{}", self.temps);
        self.vars.insert(name.clone(), VarSlot::Plain(reg));
        name
    }

    // ---- Register management ----
    pub fn alloc(&mut self) -> R<Reg> {
        self.block(1)
    }

    pub fn block(&mut self, count: usize) -> R<Reg> {
        let count = count.max(1);
        let end = self.next.checked_add(count).ok_or("PHP: register overflow")?;
        if end >= u16::MAX as usize {
            return Err("PHP: register limit exceeded in one function".into());
        }
        let base = self.next as Reg;
        self.next = end;
        self.high = self.high.max(end);
        Ok(base)
    }

    pub fn mark(&self) -> usize {
        self.next
    }

    pub fn release(&mut self, mark: usize) {
        self.next = mark;
    }

    // ---- Instruction emission & patching ----
    #[inline(never)]
    pub fn emit(&mut self, instr: Instr) -> R<usize> {
        if self.proto.code.len() >= MAX_INSTRUCTIONS {
            return Err("PHP: per-function bytecode limit exceeded".into());
        }
        let at = self.proto.code.len();
        self.proto.code.push(instr);
        Ok(at)
    }

    pub fn here(&self) -> u32 {
        self.proto.code.len() as u32
    }

    pub fn patch(&mut self, at: usize, target: u32) -> R<()> {
        match self.proto.code.get_mut(at) {
            Some(Instr::Jump { target: dst })
            | Some(Instr::JumpIfFalse { target: dst, .. })
            | Some(Instr::JumpIfTrue { target: dst, .. })
            | Some(Instr::JumpIfNotLt { target: dst, .. })
            | Some(Instr::JumpIfNotLe { target: dst, .. })
            | Some(Instr::JumpFinally { target: dst, .. })
            | Some(Instr::PushHandler {
                catch_target: dst, ..
            })
            | Some(Instr::PushFinally { target: dst, .. }) => {
                *dst = target;
                Ok(())
            }
            _ => Err("PHP emitter: invalid jump patch".into()),
        }
    }

    pub fn jump(&mut self) -> R<usize> {
        self.emit(Instr::Jump { target: 0 })
    }

    pub fn jump_if_false(&mut self, cond: Reg) -> R<usize> {
        self.emit(Instr::JumpIfFalse { cond, target: 0 })
    }

    pub fn jump_if_true(&mut self, cond: Reg) -> R<usize> {
        self.emit(Instr::JumpIfTrue { cond, target: 0 })
    }

    // ---- Constants ----
    pub fn string_index(&mut self, value: &str) -> u32 {
        if let Some(&index) = self.string_ids.get(value) {
            return index;
        }
        let index = self.proto.string_constants.len() as u32;
        self.proto.string_constants.push(value.to_owned());
        self.string_ids.insert(value.to_owned(), index);
        index
    }

    pub fn string_const(&mut self, value: &str) -> u32 {
        let si = self.string_index(value);
        match self.string_consts.get(&si) {
            Some(&idx) => idx,
            None => {
                let idx = self.proto.constants.len() as u32;
                self.proto
                    .constants
                    .push(crate::value::Value::heap(crate::vm::STRING_CONST_BIT | si));
                self.string_consts.insert(si, idx);
                idx
            }
        }
    }

    pub fn string(&mut self, value: &str) -> R<Reg> {
        let dst = self.alloc()?;
        let idx = self.string_const(value);
        self.emit(Instr::LoadConst { dst, idx })?;
        Ok(dst)
    }

    pub fn int64(&mut self, value: i64) -> R<Reg> {
        let dst = self.alloc()?;
        let instr =
            crate::bytecode::load_bigint_instr(dst, value as i128, &mut self.proto.bigint_consts);
        self.emit(instr)?;
        Ok(dst)
    }

    pub fn small_int(&mut self, val: i32) -> R<Reg> {
        let dst = self.alloc()?;
        self.emit(Instr::LoadInt { dst, val })?;
        Ok(dst)
    }

    pub fn float(&mut self, value: f64) -> R<Reg> {
        let dst = self.alloc()?;
        let idx = match self.float_consts.get(&value.to_bits()) {
            Some(&idx) => idx,
            None => {
                let idx = self.proto.constants.len() as u32;
                self.proto.constants.push(crate::value::Value::num(value));
                self.float_consts.insert(value.to_bits(), idx);
                idx
            }
        };
        self.emit(Instr::LoadConst { dst, idx })?;
        Ok(dst)
    }

    pub fn boolean(&mut self, val: bool) -> R<Reg> {
        let dst = self.alloc()?;
        self.emit(Instr::LoadBool { dst, val })?;
        Ok(dst)
    }

    pub fn null(&mut self) -> R<Reg> {
        let dst = self.alloc()?;
        self.emit(Instr::LoadNull { dst })?;
        Ok(dst)
    }

    pub fn undefined(&mut self) -> R<Reg> {
        let dst = self.alloc()?;
        self.emit(Instr::LoadUndefined { dst })?;
        Ok(dst)
    }

    // ---- Objects, arrays, helper calls ----
    pub fn prop(&mut self, obj: Reg, key: &str) -> R<Reg> {
        let dst = self.alloc()?;
        let name = self.string_index(key);
        self.emit(Instr::GetProp { dst, obj, name })?;
        Ok(dst)
    }

    pub fn set_prop(&mut self, obj: Reg, key: &str, val: Reg) -> R<()> {
        let name = self.string_index(key);
        self.emit(Instr::SetProp {
            obj,
            name,
            val,
            strict: false,
        })?;
        Ok(())
    }

    pub fn new_js_obj(&mut self) -> R<Reg> {
        let dst = self.alloc()?;
        self.emit(Instr::NewObject { dst, hint: 0 })?;
        Ok(dst)
    }

    pub fn js_array(&mut self, values: &[Reg]) -> R<Reg> {
        let dst = self.alloc()?;
        let argc = u16::try_from(values.len()).map_err(|_| "PHP: too many array elements")?;
        if argc == 0 {
            self.emit(Instr::NewArray {
                dst,
                arg_base: 0,
                argc: 0,
            })?;
            return Ok(dst);
        }
        let base = self.block(values.len())?;
        for (i, &src) in values.iter().enumerate() {
            self.emit(Instr::Move {
                dst: base + i as u16,
                src,
            })?;
        }
        self.emit(Instr::NewArray {
            dst,
            arg_base: base,
            argc,
        })?;
        Ok(dst)
    }

    pub fn helper(&mut self, method: &str, args: &[Reg]) -> R<Reg> {
        let callee = self.prop(self.r_rt, method)?;
        let argc = u16::try_from(args.len()).map_err(|_| "PHP: too many helper arguments")?;
        let base = if argc == 0 {
            0
        } else {
            let b = self.block(args.len())?;
            for (i, &src) in args.iter().enumerate() {
                self.emit(Instr::Move {
                    dst: b + i as u16,
                    src,
                })?;
            }
            b
        };
        let dst = self.alloc()?;
        self.emit(Instr::Call {
            dst,
            callee,
            arg_base: base,
            argc,
        })?;
        Ok(dst)
    }

    /// Return register holding the enclosing class scope metadata (or `null`).
    pub fn scope_cls_reg(&mut self) -> R<Reg> {
        match self.r_scope_cls {
            Some(r) => Ok(r),
            None => self.null(),
        }
    }

    // ---- Variable access (unified across plain registers, PhpRef cells, scope maps, and superglobals) ----
    /// Whether `$name` lives in the scope map rather than in a register.
    fn is_mapped(&self, name: &str) -> bool {
        is_superglobal(name) || (self.use_scope_map && !name.starts_with('\0'))
    }

    pub fn load_var(&mut self, name: &str, quiet: bool) -> R<Reg> {
        if name == "this" {
            if !self.has_this && !quiet {
                return self.helper("thisObj", &[REG_THIS]);
            }
            let dst = self.alloc()?;
            self.emit(Instr::Move {
                dst,
                src: REG_THIS,
            })?;
            return Ok(dst);
        }
        if self.is_mapped(name) {
            let scope = match self.r_scope {
                Some(r) => r,
                None => self.null()?,
            };
            let n = self.string(name)?;
            let q = self.boolean(quiet)?;
            return self.helper("sget", &[scope, n, q]);
        }
        match self.vars.get(name).copied() {
            Some(VarSlot::Plain(r)) => {
                let dst = self.alloc()?;
                self.emit(Instr::Move { dst, src: r })?;
                Ok(dst)
            }
            Some(VarSlot::Ref(cell)) => self.prop(cell, "v"),
            None => self.null(),
        }
    }

    /// Obtain the `PhpRef` box for variable `$name` (for `&$x`, by-ref calls, `foreach as &$v`).
    pub fn load_var_ref(&mut self, name: &str) -> R<Reg> {
        if self.is_mapped(name) {
            let scope = match self.r_scope {
                Some(r) => r,
                None => self.null()?,
            };
            let n = self.string(name)?;
            return self.helper("sref", &[scope, n]);
        }
        match self.vars.get(name).copied() {
            Some(VarSlot::Ref(cell)) => Ok(cell),
            Some(VarSlot::Plain(r)) => self.helper("ref", &[r]),
            None => {
                let n = self.null()?;
                self.helper("ref", &[n])
            }
        }
    }

    /// Assign a PHP value into `$name` (preserving CoW sharing and existing reference aliases).
    pub fn store_var(&mut self, name: &str, val: Reg) -> R<Reg> {
        if self.is_mapped(name) {
            let scope = match self.r_scope {
                Some(r) => r,
                None => self.null()?,
            };
            let n = self.string(name)?;
            return self.helper("sset", &[scope, n, val]);
        }
        match self.vars.get(name).copied() {
            Some(VarSlot::Plain(r)) => {
                let shared = self.helper("share", &[val])?;
                self.emit(Instr::Move { dst: r, src: shared })?;
                Ok(shared)
            }
            Some(VarSlot::Ref(cell)) => self.helper("rset", &[cell, val]),
            None => Ok(val),
        }
    }

    /// Assign an already-owned value (known scalar, fresh array literal, or CoW write-back)
    /// into `$name` WITHOUT calling `R.share()`, preserving `shared == false` for O(1) CoW!
    pub fn store_var_owned(&mut self, name: &str, val: Reg) -> R<Reg> {
        if self.is_mapped(name) {
            let scope = match self.r_scope {
                Some(r) => r,
                None => self.null()?,
            };
            let n = self.string(name)?;
            return self.helper("ssetOwned", &[scope, n, val]);
        }
        match self.vars.get(name).copied() {
            Some(VarSlot::Plain(r)) => {
                self.emit(Instr::Move { dst: r, src: val })?;
                Ok(val)
            }
            Some(VarSlot::Ref(cell)) => {
                self.set_prop(cell, "v", val)?;
                Ok(val)
            }
            None => Ok(val),
        }
    }

    /// Emit `Instr::TypeOfIs` (`typeof a === TYPEOF_NAMES[code]` xor `neg`).
    pub fn type_of_is(&mut self, a: Reg, code: u8, neg: bool) -> R<Reg> {
        let dst = self.alloc()?;
        self.emit(Instr::TypeOfIs { dst, a, code, neg })?;
        Ok(dst)
    }

    /// Bind variable `$name` to alias `ref_reg` (`$a = &$b`, `global $x`, `static $x`).
    pub fn bind_var_ref(&mut self, name: &str, ref_reg: Reg) -> R<()> {
        if self.is_mapped(name) {
            let scope = match self.r_scope {
                Some(r) => r,
                None => self.null()?,
            };
            let n = self.string(name)?;
            self.helper("sbind", &[scope, n, ref_reg])?;
            return Ok(());
        }
        if let Some(VarSlot::Ref(cell)) = self.vars.get(name).copied() {
            let bound = if self.borrowed.contains(name) {
                self.helper("hold", &[ref_reg])?
            } else {
                self.helper("rebind", &[cell, ref_reg])?
            };
            self.emit(Instr::Move {
                dst: cell,
                src: bound,
            })?;
        }
        Ok(())
    }

    /// Let go of the cells that by-reference `foreach` loops left in their variables, before the
    /// function returns: the last element of the array is then a plain value again.
    pub fn release_loop_refs(&mut self) -> R<()> {
        if self.handler_depth > 0 {
            return Ok(());
        }
        self.emit_settle(&self.loop_held.clone())?;
        for name in self.loop_refs.clone() {
            if !self.borrowed.contains(&name) {
                self.unset_var(&name)?;
            }
        }
        Ok(())
    }

    /// `unset($name)`: breaks alias or resets local to `null`.
    pub fn unset_var(&mut self, name: &str) -> R<()> {
        if self.is_mapped(name) {
            let scope = match self.r_scope {
                Some(r) => r,
                None => self.null()?,
            };
            let n = self.string(name)?;
            self.helper("sunset", &[scope, n])?;
            return Ok(());
        }
        let n = self.null()?;
        match self.vars.get(name).copied() {
            Some(VarSlot::Plain(r)) => {
                self.emit(Instr::Move { dst: r, src: n })?;
            }
            Some(VarSlot::Ref(cell)) => {
                let fresh = if self.borrowed.contains(name) {
                    self.helper("ref", &[n])?
                } else {
                    self.helper("unbind", &[cell])?
                };
                self.emit(Instr::Move {
                    dst: cell,
                    src: fresh,
                })?;
            }
            None => {}
        }
        Ok(())
    }

    pub fn truthy(&mut self, val: Reg) -> R<Reg> {
        self.helper("truthy", &[val])
    }
}
