//! Core Rust-to-ZIPP register bytecode emitter (uses only base `Instr` opcodes).
//!
//! ABI of every compiled Rust function / method / closure:
//!   reg 0: `this` (unused for plain `fn` / methods; closure capture env array for capturing closures)
//!   reg 1..=N: positional parameters directly in registers (enables direct `Instr::Call` and native x86-64 JIT!)

use super::drops::Drops;
use super::facts::{Facts, Mutated, Step};
use super::infer::{infer_fn, infer_value, BodyTypes, Cx};
use super::num::Cold;
use super::scope::{
    extract_axum_params, extract_derives, extract_result_err_type, extract_return_ok_desc,
    has_attr, item_cfg_enabled, mangle, qualify, serde_settings, SerdeOn,
    type_base_name, type_path_str, CrateSymbols,
};
use super::types::{for_each_block_item, for_each_body, FnDef, Len, Shape, SelfKind, Ty, TyScope, TypeTable};
use super::visit::{walk_expr, MacroTable};
use crate::bytecode::{FuncProto, Instr, Program, Reg};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use zipp_rsparse::ast::*;

pub(super) type R<T> = Result<T, String>;

pub(super) const MAX_FUNCTIONS: usize = 32768;
pub(super) const MAX_INSTRUCTIONS: usize = 1 << 20;

pub(super) struct FileCtx<'a> {
    pub file: &'a str,
    pub source: &'a str,
    pub lines: Vec<u32>,
    pub is_test_mode: bool,
    pub read_relative: &'a dyn Fn(&str) -> Result<String, String>,
}

impl<'a> FileCtx<'a> {
    pub fn new(
        file: &'a str,
        source: &'a str,
        is_test_mode: bool,
        read_relative: &'a dyn Fn(&str) -> Result<String, String>,
    ) -> Self {
        let mut lines = vec![0u32];
        for (i, &b) in source.as_bytes().iter().enumerate() {
            if b == b'\n' {
                lines.push(i as u32 + 1);
            }
        }
        Self {
            file,
            source,
            lines,
            is_test_mode,
            read_relative,
        }
    }

    pub fn line_of(&self, offset: u32) -> usize {
        self.lines.partition_point(|&start| start <= offset).max(1)
    }
}

#[derive(Clone)]
pub(super) struct LocalVar {
    pub reg: Reg,
    pub boxed: bool,
    pub ty: Ty,
    /// Values an integer variable can have, when that is known.
    pub range: Option<(i128, i128)>,
    /// A function item of a block, by its index in `TypeTable::fns`.
    pub fid: Option<usize>,
    /// The variable is `&mut items[key]`, given by the two registers, and only
    /// used as `*x`. It has no value of its own.
    pub elem: Option<(Reg, Reg)>,
}

impl LocalVar {
    pub fn plain(reg: Reg, ty: Ty) -> Self {
        Self {
            reg,
            boxed: false,
            ty,
            range: None,
            fid: None,
            elem: None,
        }
    }
}

/// Versions of a function for different type arguments. Past this number,
/// calls use the version that works for any type.
const MAX_INSTANCES: usize = 4000;

/// What all functions of a program share.
pub(super) struct Unit<'a> {
    pub program: &'a RefCell<Program>,
    pub rt_slot: u32,
    pub syms: &'a CrateSymbols,
    pub file: &'a FileCtx<'a>,
    pub table: &'a TypeTable<'a>,
    pub macros: &'a MacroTable,
    pub mutated: Mutated,
    /// Global slot of `Math`, or the number that has it looked up by name.
    pub math: Reg,
    /// Global slot by function and type arguments. No arguments stand for the
    /// function as written, which dynamic calls use too.
    slots: RefCell<HashMap<(usize, Rc<[Ty]>), u32>>,
    queue: RefCell<VecDeque<(usize, Rc<[Ty]>, u32)>>,
    /// Shared values, such as enum variants without data, by their text.
    shared: RefCell<HashMap<String, u32>>,
    inferred: RefCell<HashMap<usize, FnTypes>>,
    /// Object literals made in one step so far.
    pub plans: std::cell::Cell<usize>,
    pub json: RefCell<super::serde::JsonTypes>,
}

type FnTypes = Rc<(Rc<BodyTypes>, Vec<Ty>, Ty)>;

impl<'a> Unit<'a> {
    pub fn new(
        program: &'a RefCell<Program>,
        rt_slot: u32,
        syms: &'a CrateSymbols,
        file: &'a FileCtx<'a>,
        table: &'a TypeTable<'a>,
        macros: &'a MacroTable,
    ) -> Self {
        let bare = crate::bytecode::BARE_MATH_BY_NAME;
        let math = program
            .borrow()
            .global_names
            .iter()
            .position(|name| name == "Math")
            .and_then(|i| Reg::try_from(i).ok())
            .filter(|&i| i < bare)
            .unwrap_or(bare);
        let mut u = Self {
            program,
            rt_slot,
            syms,
            file,
            table,
            macros,
            mutated: Mutated::default(),
            math,
            slots: RefCell::default(),
            queue: RefCell::default(),
            shared: RefCell::default(),
            inferred: RefCell::default(),
            plans: std::cell::Cell::default(),
            json: RefCell::default(),
        };
        let mut mutated = Mutated::default();
        for (fid, def) in table.fns.iter().enumerate() {
            if let Some(body) = &def.item.body {
                let t = u.infer(fid, &[]);
                mutated.scan(table, &t.0, body, macros);
            }
        }
        u.mutated = mutated;
        u
    }

    pub fn cx(&self) -> Cx<'_, 'a> {
        Cx {
            table: self.table,
            syms: self.syms,
            macros: self.macros,
            source: self.file.source,
            is_test: self.file.is_test_mode,
        }
    }

    fn infer(&self, fid: usize, env: &[Ty]) -> FnTypes {
        if !env.is_empty() {
            let (types, params, ret) = infer_fn(self.cx(), fid, env);
            return Rc::new((Rc::new(types), params, ret));
        }
        if let Some(t) = self.inferred.borrow().get(&fid) {
            return t.clone();
        }
        let (types, params, ret) = infer_fn(self.cx(), fid, env);
        let t = Rc::new((Rc::new(types), params, ret));
        self.inferred.borrow_mut().insert(fid, t.clone());
        t
    }

    pub fn new_global(&self, name: String) -> u32 {
        let mut p = self.program.borrow_mut();
        let idx = p.global_names.len() as u32;
        p.global_names.push(name);
        p.global_count = p.global_count.max(idx + 1);
        idx
    }

    /// Global slot of a function for these type arguments. The function is
    /// compiled later if this is the first use.
    pub fn slot(&self, fid: usize, env: Rc<[Ty]>) -> R<u32> {
        let def = &self.table.fns[fid];
        let mut env = env;
        if env.iter().any(Ty::is_open) || self.slots.borrow().len() > MAX_INSTANCES {
            env = Rc::from([]);
        }
        let key = (fid, env.clone());
        if let Some(&slot) = self.slots.borrow().get(&key) {
            return Ok(slot);
        }
        let qname = qualify(&def.module, &def.item.name);
        let named = def.impl_id.is_none()
            && def.trait_id.is_none()
            && env.is_empty()
            && self.table.fn_by_name.get(&qname) == Some(&fid);
        let slot = match self.syms.fn_globals.get(&qname).filter(|_| named) {
            Some(&slot) => slot,
            None => self.new_global(format!("__rs_fn_{}_{}", mangle(&qname), self.slots.borrow().len())),
        };
        self.slots.borrow_mut().insert(key, slot);
        self.queue.borrow_mut().push_back((fid, env, slot));
        Ok(slot)
    }

    pub fn push_func(&self, proto: FuncProto) -> R<u32> {
        let mut p = self.program.borrow_mut();
        if p.functions.len() >= MAX_FUNCTIONS {
            return Err("Rust: function count limit exceeded".into());
        }
        let id = p.functions.len() as u32;
        p.functions.push(proto);
        Ok(id)
    }

    /// Compile every function that has been asked for, and those they call.
    fn drain(&'a self) -> R<Vec<(u32, u32)>> {
        let mut done = Vec::new();
        loop {
            let next = self.queue.borrow_mut().pop_front();
            let Some((fid, env, slot)) = next else {
                return Ok(done);
            };
            done.push((slot, self.compile_fn(fid, &env, slot)?));
        }
    }

    fn compile_fn(&'a self, fid: usize, env: &[Ty], slot: u32) -> R<u32> {
        let def = &self.table.fns[fid];
        let f = def.item;
        let body = f.body.as_ref().ok_or("function has no body")?;
        let types = self.infer(fid, env);
        let (types, params, ret) = (&types.0, &types.1, &types.2);
        let owner = def.self_ty.as_ref().map(|t| self.type_name(t)).or_else(|| def.trait_id.as_ref().map(|t| t.to_string()));
        let proto_name = match &owner {
            Some(o) => format!("__rs_fn_{}_{}", mangle(o), f.name),
            None => format!("__rs_fn_{}", mangle(&qualify(&def.module, &f.name))),
        };
        let param_count = u16::try_from(f.params.len()).map_err(|_| "Rust: too many parameters")?;
        let scope = TyScope {
            module: def.module.clone(),
            generics: def.generics.clone(),
            self_ty: def.self_ty.clone(),
            assoc: def.impl_id.map_or_else(HashMap::new, |i| self.table.impls[i].assoc.clone()),
            uses: Rc::default(),
        };
        let mut e = RsEmitter::new(self, &proto_name, param_count, f.is_async, scope)?;
        e.self_type = def.self_ty.as_ref().filter(|_| def.impl_id.is_some()).map(|t| self.type_name(t));
        e.env = Rc::new(match env {
            [] => def.fixed.clone(),
            _ => def.generics.iter().cloned().zip(env.iter().cloned()).collect(),
        });
        e.types = types.clone();
        e.facts = Rc::new(Facts::of_block(body, types, self.table, self.macros, self.syms));
        e.proto.name_global = Some(slot);
        e.ret = match ret {
            Ty::Std(n, a) if f.is_async && &**n == "Future" => a[0].clone(),
            t => t.clone(),
        };
        e.ret_err_type = self.error_name(&e.ret, f.ret_type.as_ref());
        if !def.around.is_empty() {
            e.declare_around(&def.around, body)?;
        }
        for (i, (param, ty)) in f.params.iter().zip(params).enumerate() {
            e.bind_param(&param.pat, (1 + i) as Reg, ty)?;
        }
        let hint = extract_return_ok_desc(f.ret_type.as_ref());
        let got = e.emit_block_with_hint(body, hint.as_deref())?;
        let from = e.block_ty(body);
        let to = e.ret.clone();
        let got = e.coerce(got, &from, &to)?;
        e.leave(0)?;
        e.emit(Instr::Return { src: got })?;
        self.push_func(e.finish()?)
    }

    /// The name the runtime knows a type by.
    /// What `?` converts an error to in a function that returns `ret`.
    pub fn error_name(&self, ret: &Ty, written: Option<&Type>) -> Option<String> {
        let own = match ret {
            Ty::Std(n, a) if &**n == "Result" => a.get(1).filter(|t| !t.is_open()),
            _ => None,
        };
        match own {
            Some(Ty::User(..)) => own.map(|t| self.type_name(t)),
            Some(Ty::Std(n, _)) if &**n == "anyhow::Error" => Some(n.to_string()),
            _ => extract_result_err_type(written).or_else(|| own.map(|t| self.type_name(t))),
        }
    }

    pub fn type_name(&self, t: &Ty) -> String {
        match t.peel() {
            Ty::User(id, _) => self.table.user(*id).name.clone(),
            Ty::Array(..) | Ty::Slice(_) => "Vec".to_owned(),
            Ty::Tuple(a) if a.is_empty() => "()".to_owned(),
            Ty::Tuple(_) => "tuple".to_owned(),
            Ty::Fn(..) => "fn".to_owned(),
            Ty::Std(n, _) => n.to_string(),
            t => self.table.desc(t),
        }
    }

    /// Compile the crate. The entry function defines all functions, then
    /// registers types and methods and computes constants.
    pub fn compile_crate(&'a self, items: &'a [Item]) -> R<FuncProto> {
        let scope = TyScope::default();
        let mut init = RsEmitter::new(self, "__rs_init", 0, false, scope.clone())?;
        if self.table.track_guards {
            init.helper("trackGuards", &[])?;
        }
        init.register(items)?;
        init.emit_consts()?;
        let ret = init.undefined()?;
        init.emit(Instr::Return { src: ret })?;
        let init = init.finish()?;
        let mut fns = self.drain()?;
        loop {
            self.ask_serde_fns()?;
            let more = self.drain()?;
            if more.is_empty() {
                break;
            }
            fns.extend(more);
        }
        let init = self.push_func(init)?;
        let mut entry = RsEmitter::new(self, "__zipp_rs_entry", 0, false, scope)?;
        for (name, slot) in self.shared.borrow().iter() {
            let mark = entry.mark();
            let r = entry.emit_shared(name)?;
            entry.emit(Instr::StoreGlobal { idx: *slot, src: r })?;
            entry.release(mark);
        }
        for (slot, func_id) in fns {
            let mark = entry.mark();
            let dst = entry.alloc()?;
            entry.emit(Instr::MakeFunc { dst, func_id })?;
            entry.emit(Instr::StoreGlobal { idx: slot, src: dst })?;
            entry.release(mark);
        }
        let f = entry.alloc()?;
        entry.emit(Instr::MakeFunc { dst: f, func_id: init })?;
        let ret = entry.call_raw(f, &[])?;
        for (tr, name, desc, slot) in &self.json.borrow().fns {
            let mark = entry.mark();
            let args = [entry.string(tr)?, entry.string(name)?, entry.string(desc)?, entry.alloc()?];
            entry.emit(Instr::LoadGlobal { dst: args[3], idx: *slot })?;
            entry.helper("regSerdeFn", &args)?;
            entry.release(mark);
        }
        entry.emit(Instr::Return { src: ret })?;
        entry.finish()
    }
}

/// A constant or static that has to be computed before `main` runs.
struct ConstDef<'a> {
    key: String,
    slot: Option<u32>,
    scope: TyScope,
    ty: Ty,
    value: &'a Expr,
}

pub(super) struct LoopCtx {
    pub label: Option<String>,
    pub result_reg: Option<Reg>,
    pub breaks: Vec<usize>,
    pub continues: Vec<usize>,
    /// Number of frames outside the body, see `frame_depth`.
    pub depth: usize,
}

pub(super) struct RsEmitter<'a> {
    pub u: &'a Unit<'a>,
    pub proto: FuncProto,
    pub syms: &'a CrateSymbols,
    pub file: &'a FileCtx<'a>,
    /// Module and generic names for types written in this body.
    pub scope: TyScope,
    pub self_type: Option<String>,
    /// Type arguments this version of the function is compiled for.
    pub env: Rc<Vec<(Rc<str>, Ty)>>,
    pub types: Rc<BodyTypes>,
    pub facts: Rc<Facts>,
    /// Type that `return` and the body have to produce.
    pub ret: Ty,
    /// Error type name `E` of the enclosing function if it returns `Result<_, E>` (for `?` `From` conversion).
    pub ret_err_type: Option<String>,

    pub next: usize,
    high: usize,

    /// Fixed register holding `__zipp_rs`.
    pub r_rt: Reg,

    /// Lexical scopes (innermost last), supporting Rust variable shadowing.
    pub scopes: Vec<HashMap<String, LocalVar>>,
    /// Enclosing loops for `break` / `continue` (labeled & unlabeled, `break val`).
    pub loops: Vec<LoopCtx>,
    /// Local `use` aliases declared inside blocks.
    /// Rare paths to place after the body.
    pub cold: Vec<Cold>,
    /// What a `match` in progress has read of its value: the enum object and
    /// its variant name, or the code point of a `char`.
    pub tags: HashMap<Reg, (Reg, Reg)>,
    /// Elements of a matched tuple that is not made as an object.
    pub split: HashMap<Reg, Vec<Reg>>,
    consts: Vec<ConstDef<'a>>,
    pub drops: Drops,

    string_ids: HashMap<String, u32>,
    string_consts: HashMap<u32, u32>,
    float_consts: HashMap<u64, u32>,
}

impl<'a> RsEmitter<'a> {
    pub fn new(u: &'a Unit<'a>, name: &str, param_count: u16, is_async: bool, scope: TyScope) -> R<Self> {
        let mut proto = crate::compile::placeholder(name);
        proto.is_strict = true;
        proto.non_constructable = true;
        proto.simple_params = true;
        proto.param_count = param_count;
        proto.length = param_count;
        proto.is_async = is_async;

        let start_reg = 1 + param_count as usize;
        let mut e = Self {
            u,
            proto,
            syms: u.syms,
            file: u.file,
            scope,
            self_type: None,
            env: Rc::default(),
            types: Rc::default(),
            facts: Rc::default(),
            ret: Ty::Unknown,
            ret_err_type: None,
            next: start_reg,
            high: start_reg,
            r_rt: 0,
            scopes: vec![HashMap::new()],
            loops: Vec::new(),
            cold: Vec::new(),
            tags: HashMap::new(),
            split: HashMap::new(),
            consts: Vec::new(),
            drops: Drops::default(),
            string_ids: HashMap::new(),
            string_consts: HashMap::new(),
            float_consts: HashMap::new(),
        };

        let r_rt = e.alloc()?;
        e.emit(Instr::LoadGlobal {
            dst: r_rt,
            idx: u.rt_slot,
        })?;
        e.r_rt = r_rt;
        e.start_drops();
        Ok(e)
    }

    /// An emitter for a closure or async block of this function.
    pub fn nested(&self, name: &str, param_count: u16, is_async: bool) -> R<Self> {
        let mut sub = Self::new(self.u, name, param_count, is_async, self.scope.clone())?;
        sub.self_type = self.self_type.clone();
        sub.env = self.env.clone();
        sub.types = self.types.clone();
        sub.facts = self.facts.clone();
        // Function items of the enclosing blocks need no capture.
        for scope in &self.scopes {
            for (name, lv) in scope {
                if lv.fid.is_some() {
                    sub.scopes[0].insert(name.clone(), lv.clone());
                } else {
                    sub.scopes[0].remove(name);
                }
            }
        }
        Ok(sub)
    }

    pub fn finish(mut self) -> R<FuncProto> {
        self.emit_cold()?;
        // Pure functions need no runtime object. Keeping its global load would
        // also disqualify integer-only bodies from the native function JIT.
        if !self.uses_runtime() {
            let code = &mut self.proto.code;
            code.remove(0);
            for instr in code {
                if let Some(target) = Self::jump_target(instr) {
                    *target -= 1;
                }
            }
        }
        self.proto.reg_count = self.high.max(self.next) as u16;
        self.proto.code.shrink_to_fit();
        self.proto.constants.shrink_to_fit();
        self.proto.string_constants.shrink_to_fit();
        Ok(self.proto)
    }

    pub(super) fn uses_runtime(&self) -> bool {
        let rt = self.r_rt;
        self.proto.code.iter().any(|i| matches!(i, Instr::GetProp { obj, .. } if *obj == rt))
    }

    pub fn push_func(&self, proto: FuncProto) -> R<u32> {
        self.u.push_func(proto)
    }

    // ---- Register management ----

    pub fn alloc(&mut self) -> R<Reg> {
        self.block(1)
    }

    pub fn block(&mut self, count: usize) -> R<Reg> {
        let count = count.max(1);
        let end = self.next.checked_add(count).ok_or("Rust: register overflow")?;
        if end >= u16::MAX as usize {
            return Err("Rust: register limit exceeded in one function".into());
        }
        let base = self.next as Reg;
        self.next = end;
        self.high = self.high.max(end);
        Ok(base)
    }

    pub fn mark(&self) -> usize {
        self.next
    }

    /// Free the registers from `mark` on. Those of values to drop stay.
    pub fn release(&mut self, mark: usize) {
        self.next = mark.max(self.held());
    }

    /// First register that no code so far uses.
    pub fn top(&self) -> usize {
        self.high.max(self.next)
    }

    // ---- Instruction emission & jump patching ----

    pub fn emit(&mut self, instr: Instr) -> R<usize> {
        if self.proto.code.len() >= MAX_INSTRUCTIONS {
            return Err("Rust: per-function bytecode limit exceeded".into());
        }
        let at = self.proto.code.len();
        self.proto.code.push(instr);
        Ok(at)
    }

    pub fn here(&self) -> u32 {
        self.proto.code.len() as u32
    }

    fn jump_target(instr: &mut Instr) -> Option<&mut u32> {
        match instr {
            Instr::Jump { target }
            | Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. } => Some(target),
            _ => None,
        }
    }

    pub fn patch(&mut self, at: usize, target: u32) -> R<()> {
        let dst = self
            .proto
            .code
            .get_mut(at)
            .and_then(Self::jump_target)
            .ok_or("Rust emitter: invalid jump patch")?;
        *dst = target;
        Ok(())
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

    // ---- Constant loading ----

    pub fn string_index(&mut self, value: &str) -> u32 {
        if let Some(&idx) = self.string_ids.get(value) {
            return idx;
        }
        let idx = self.proto.string_constants.len() as u32;
        self.proto.string_constants.push(value.to_owned());
        self.string_ids.insert(value.to_owned(), idx);
        idx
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

    pub fn small_int(&mut self, val: i32) -> R<Reg> {
        let dst = self.alloc()?;
        self.emit(Instr::LoadInt { dst, val })?;
        Ok(dst)
    }

    pub fn bigint(&mut self, val: i128) -> R<Reg> {
        let dst = self.alloc()?;
        let instr = crate::bytecode::load_bigint_instr(dst, val, &mut self.proto.bigint_consts);
        self.emit(instr)?;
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

    // Call and NewArray read a consecutive register range without modifying it.
    // Reuse evaluated operands when they already form such a range. In
    // particular, a one-argument recursive call never needs another copy.
    pub fn argument_base(&mut self, values: &[Reg]) -> R<Reg> {
        let Some(&first) = values.first() else {
            return Ok(0);
        };
        if values.windows(2).all(|pair| pair[0] + 1 == pair[1]) {
            return Ok(first);
        }
        let base = self.block(values.len())?;
        for (i, &src) in values.iter().enumerate() {
            self.emit(Instr::Move {
                dst: base + i as u16,
                src,
            })?;
        }
        Ok(base)
    }

    pub fn js_array(&mut self, values: &[Reg]) -> R<Reg> {
        let dst = self.alloc()?;
        let argc = u16::try_from(values.len()).map_err(|_| "Rust: too many array elements")?;
        let base = self.argument_base(values)?;
        self.emit(Instr::NewArray {
            dst,
            arg_base: base,
            argc,
        })?;
        Ok(dst)
    }

    pub fn helper(&mut self, method: &str, args: &[Reg]) -> R<Reg> {
        let callee = self.prop(self.r_rt, method)?;
        self.call_raw(callee, args)
    }

    pub fn call_raw(&mut self, callee: Reg, args: &[Reg]) -> R<Reg> {
        let argc = u16::try_from(args.len()).map_err(|_| "Rust: too many call arguments")?;
        let base = self.argument_base(args)?;
        let dst = self.alloc()?;
        self.emit(Instr::Call {
            dst,
            callee,
            arg_base: base,
            argc,
        })?;
        Ok(dst)
    }

    // ---- Scopes & Variables ----

    pub fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.push_frame(false);
    }

    /// Leave a scope and drop its variables.
    pub fn pop_scope(&mut self) -> R<()> {
        self.scopes.pop();
        self.pop_frame()
    }

    pub fn lookup_local(&self, name: &str) -> Option<LocalVar> {
        self.scopes.iter().rev().find_map(|sc| sc.get(name)).cloned()
    }

    /// Declare a variable with the value in `val`, which it takes over.
    pub fn bind_local(&mut self, name: &str, val: Reg, ty: Ty, is_mut: bool, range: Option<(i128, i128)>) -> R<Reg> {
        let boxed = self.facts.boxed.contains(name);
        let reg = if boxed {
            self.helper("mkRef", &[val])?
        } else {
            let r = self.alloc()?;
            if r != val {
                self.emit(Instr::Move { dst: r, src: val })?;
            }
            r
        };
        self.own_var(reg, boxed, &ty);
        let range = if boxed { None } else { self.var_range(name, &ty, is_mut, range) };
        let lv = LocalVar {
            boxed,
            range,
            ..LocalVar::plain(reg, ty)
        };
        self.declare(name, lv);
        Ok(reg)
    }

    /// Values of an integer variable over its life. A variable that starts
    /// small and only takes small steps cannot get past 2^53 in any time a
    /// program can run for.
    fn var_range(&self, name: &str, ty: &Ty, is_mut: bool, init: Option<(i128, i128)>) -> Option<(i128, i128)> {
        const REACH: i128 = 1 << 52;
        let Ty::Int(t) = ty else { return None };
        let (mut lo, mut hi) = init?;
        let steps = self.facts.steps.get(name).map_or(&[][..], |s| &s[..]);
        if !is_mut || steps.is_empty() {
            return Some((lo, hi));
        }
        let (mut down, mut up) = (0, 0);
        for s in steps {
            match *s {
                Step::By(k) if (0..=8).contains(&k) => up = REACH,
                Step::By(k) if (-8..0).contains(&k) => down = REACH,
                Step::Set(k) => {
                    lo = lo.min(k);
                    hi = hi.max(k);
                }
                _ => return None,
            }
        }
        if lo.abs() > REACH || hi.abs() > REACH {
            return None;
        }
        Some(((lo - down).max(t.min()), (hi + up).min(t.max())))
    }

    pub fn load_local(&mut self, lv: &LocalVar) -> R<Reg> {
        if lv.boxed {
            self.prop(lv.reg, "v")
        } else {
            let dst = self.alloc()?;
            self.emit(Instr::Move {
                dst,
                src: lv.reg,
            })?;
            Ok(dst)
        }
    }

    pub fn store_local(&mut self, lv: &LocalVar, val: Reg) -> R<()> {
        if lv.boxed {
            self.set_prop(lv.reg, "v", val)
        } else {
            self.emit(Instr::Move {
                dst: lv.reg,
                src: val,
            })?;
            Ok(())
        }
    }

    /// Bind a parameter that arrives in `reg`.
    pub fn bind_param(&mut self, pat: &Pat, reg: Reg, ty: &Ty) -> R<()> {
        if let PatKind::Ident {
            name, subpat: None, ..
        } = &pat.kind
        {
            if !self.facts.boxed.contains(name) {
                self.own_var(reg, false, ty);
                self.declare(name, LocalVar::plain(reg, ty.clone()));
                return Ok(());
            }
        }
        self.bind_owned(pat, reg, ty)
    }

    pub fn resolve_segments(&self, raw: &[String]) -> Vec<String> {
        if let Some(first) = raw.first() {
            if first == "Self" {
                if let Some(ref st) = self.self_type {
                    let mut out = vec![st.clone()];
                    out.extend_from_slice(&raw[1..]);
                    return out;
                }
            }
            if let Some(target) = self.scope.uses.get(first) {
                let mut out = target.clone();
                out.extend_from_slice(&raw[1..]);
                return self.syms.resolve_path(&self.scope.module, &out);
            }
        }
        self.syms.resolve_path(&self.scope.module, raw)
    }

    // ---- Types, methods and constants of the crate ----

    /// Slot of an object that every use shares, such as an enum variant
    /// without data.
    pub fn shared(&mut self, text: String) -> R<Reg> {
        let known = self.u.shared.borrow().get(&text).copied();
        let slot = match known {
            Some(s) => s,
            None => {
                let s = self.u.new_global(format!("__rs_value_{text}"));
                self.u.shared.borrow_mut().insert(text, s);
                s
            }
        };
        let dst = self.alloc()?;
        self.emit(Instr::LoadGlobal { dst, idx: slot })?;
        Ok(dst)
    }

    /// Make the value that `shared` hands out: `Enum::Variant`, or a table
    /// from the lines `key TAB text` after a `#`.
    fn emit_shared(&mut self, text: &str) -> R<Reg> {
        if let Some(table) = text.strip_prefix('#') {
            let obj = self.new_js_obj()?;
            for line in table.lines() {
                let (k, v) = line.split_once('\t').unwrap_or((line, ""));
                let v = self.string(v)?;
                self.set_prop(obj, k, v)?;
            }
            return Ok(obj);
        }
        let (en, var) = text.rsplit_once("::").unwrap_or((text, ""));
        if en == "Option" {
            return self.prop(self.r_rt, "None");
        }
        let (en, var) = (self.string(en)?, self.string(var)?);
        self.helper("mkEnumUnit", &[en, var])
    }

    /// Emit registrations for items, and for the items inside function bodies.
    fn register(&mut self, items: &'a [Item]) -> R<()> {
        for item in items {
            if !item_cfg_enabled(&item.attrs, self.file.is_test_mode) {
                continue;
            }
            let mark = self.mark();
            self.register_item(item)?;
            self.release(mark);
            let mut inner = Vec::new();
            for_each_body(item, &mut |b| for_each_block_item(b, &mut |it| inner.push(it)));
            for it in inner {
                // Constants of a block belong to its scope.
                if !matches!(it.kind, ItemKind::Const(_) | ItemKind::Static(_) | ItemKind::Use(_)) {
                    self.register(std::slice::from_ref(it))?;
                }
            }
        }
        Ok(())
    }

    /// `[name, type]` pairs with the length of arrays, as `regStruct` and
    /// `regEnum` take them.
    fn field_list(&mut self, fields: &[(String, Ty)]) -> R<Reg> {
        let mut pairs = Vec::with_capacity(fields.len());
        for (name, ty) in fields {
            let mut parts = vec![self.string(name)?, self.string(&self.u.table.field_desc(ty))?];
            let (mut lens, mut t) = (Vec::new(), ty);
            while let Ty::Array(elem, Len(Some(n))) = t {
                lens.push(self.int(*n as i128)?);
                t = elem;
            }
            if !lens.is_empty() {
                parts.push(self.js_array(&lens)?);
            }
            pairs.push(self.js_array(&parts)?);
        }
        self.js_array(&pairs)
    }

    pub(super) fn string_list(&mut self, items: &[impl AsRef<str>]) -> R<Reg> {
        let mut regs = Vec::with_capacity(items.len());
        for d in items {
            regs.push(self.string(d.as_ref())?);
        }
        self.js_array(&regs)
    }

    /// `From` for the field that `thiserror` marks with `#[from]`.
    fn register_error_from(&mut self, name: &str, variant: Option<&str>, fields: &StructFields) -> R<()> {
        let from = match fields {
            StructFields::Named(list) => list.iter().find(|f| has_attr(&f.attrs, "from")).map(|f| (Some(f.name.as_str()), &f.ty)),
            StructFields::Tuple(list) => list.iter().find(|f| has_attr(&f.attrs, "from")).map(|f| (None, &f.ty)),
            StructFields::Unit => None,
        };
        let Some((field, ty)) = from else { return Ok(()) };
        let mut args = vec![self.string(name)?];
        for text in [variant, field] {
            args.push(match text {
                Some(s) => self.string(s)?,
                None => self.null()?,
            });
        }
        args.push(self.string(&type_path_str(ty))?);
        self.helper("regErrorFrom", &args)?;
        Ok(())
    }

    fn register_item(&mut self, item: &'a Item) -> R<()> {
        let derives = extract_derives(&item.attrs);
        let module = self.scope.module.clone();
        let table = self.u.table;
        let user = |name: &str| table.users.iter().find(|u| u.qname == qualify(&module, name));
        match &item.kind {
            ItemKind::Struct(s) => {
                let qname = qualify(&module, &s.name);
                let Some(def) = user(&s.name) else { return Ok(()) };
                let name = self.string(&def.name)?;
                let path = self.string(&qname)?;
                let serde = self.serde_object(&item.attrs, SerdeOn::Struct)?;
                self.serde_fields(serde, &s.fields)?;
                if matches!(s.fields, StructFields::Unit) {
                    let yes = self.boolean(true)?;
                    self.set_prop(serde, "unit", yes)?;
                }
                let fields = self.field_list(&def.variants[0].fields)?;
                let is_tuple = self.boolean(def.variants[0].shape == Shape::Tuple)?;
                let derives = self.string_list(&derives)?;
                let generics = self.string_list(&def.generics)?;
                self.helper("regStruct", &[name, fields, is_tuple, derives, serde, generics, path])?;
                self.register_error_from(&def.name, None, &s.fields)?;
                self.register_serde_fns(&qname, None, None, &item.attrs, SerdeOn::Struct)?;
                let tys = def.variants.first().map_or(&[][..], |v| &v.fields);
                self.field_serde_fns(&qname, None, &s.fields, tys)?;
            }
            ItemKind::Enum(e) => {
                let Some(def) = user(&e.name) else { return Ok(()) };
                let name = self.string(&def.name)?;
                let path = self.string(&def.qname)?;
                let serde = self.serde_object(&item.attrs, SerdeOn::Enum)?;
                let by_variant = self.new_js_obj()?;
                self.set_prop(serde, "variants", by_variant)?;
                let variants = self.new_js_obj()?;
                let types = self.new_js_obj()?;
                let mut dflt = None;
                let mut next = 0i128;
                let on = |v: &&EnumVariant| item_cfg_enabled(&v.attrs, self.file.is_test_mode);
                let list: Vec<&EnumVariant> = e.variants.iter().filter(on).collect();
                for (v, d) in list.into_iter().zip(&def.variants) {
                    if let Some(de) = &v.discriminant {
                        next = self
                            .const_int(de, None)
                            .ok_or_else(|| format!("Rust: the discriminant of `{}::{}` is not a constant integer ZIPP can evaluate", e.name, v.name))?;
                    }
                    let n = self.int(next)?;
                    self.set_prop(variants, &v.name, n)?;
                    let own = self.serde_object(&v.attrs, SerdeOn::Variant)?;
                    self.serde_fields(own, &v.fields)?;
                    self.set_prop(by_variant, &v.name, own)?;
                    next += 1;
                    if has_attr(&v.attrs, "default") {
                        dflt = Some(v.name.clone());
                    }
                    let list = match d.shape {
                        Shape::Named => self.field_list(&d.fields)?,
                        _ => {
                            let descs: Vec<String> = d.fields.iter().map(|(_, t)| table.field_desc(t)).collect();
                            self.string_list(&descs)?
                        }
                    };
                    self.set_prop(types, &v.name, list)?;
                }
                let derives = self.string_list(&derives)?;
                let generics = self.string_list(&def.generics)?;
                let dflt = match dflt {
                    Some(d) => self.string(&d)?,
                    None => self.null()?,
                };
                self.helper("regEnum", &[name, variants, derives, serde, types, generics, dflt, path])?;
                for (v, d) in e.variants.iter().filter(on).zip(&def.variants) {
                    self.field_serde_fns(&def.qname, Some(&v.name), &v.fields, &d.fields)?;
                }
                for v in &e.variants {
                    self.register_error_from(&def.name, Some(&v.name), &v.fields)?;
                }
            }
            ItemKind::Trait(tr) => {
                for ti in &tr.items {
                    let ItemKind::Fn(f) = &ti.kind else { continue };
                    if f.body.is_none() {
                        continue;
                    }
                    let fid = table.fn_by_ptr[&(f as *const FnItem)];
                    let args = [self.string(&tr.name)?, self.string(&f.name)?, self.load_fn(fid, Rc::from([]))?, self.string(self_word(&table.fns[fid]))?];
                    self.helper("regTraitDefault", &args)?;
                }
            }
            ItemKind::Fn(f) => {
                if f.body.is_none() {
                    return Ok(());
                }
                let Some(&fid) = table.fn_by_ptr.get(&(f as *const FnItem)) else { return Ok(()) };
                let qname = qualify(&module, &f.name);
                if table.fn_by_name.get(&qname) != Some(&fid) {
                    return Ok(());
                }
                let func = self.load_fn(fid, Rc::from([]))?;
                if let Some(params) = extract_axum_params(self.syms, &module, &f.params) {
                    self.note_params(fid);
                    let mut regs = Vec::with_capacity(params.len());
                    for (kind, inner) in &params {
                        regs.push(self.string_list(&[kind, inner])?);
                    }
                    let list = self.js_array(&regs)?;
                    self.set_prop(func, "__rs_params", list)?;
                }
                // Register `main`, `router`, and `#[test]` / `#[tokio::test]` functions
                if module.is_empty() && f.name == "main" {
                    self.helper("setMain", &[func])?;
                }
                if module.is_empty() && f.name == "router" {
                    let k = self.string("__rs_fn_router")?;
                    self.helper("regConst", &[k, func])?;
                }
                if has_attr(&item.attrs, "test") {
                    let tname = self.string(&qname)?;
                    let sp = self.boolean(has_attr(&item.attrs, "should_panic"))?;
                    let ign = self.boolean(has_attr(&item.attrs, "ignore"))?;
                    self.helper("regTest", &[tname, func, sp, ign])?;
                }
            }
            ItemKind::Impl(imp) => self.register_impl(imp)?,
            ItemKind::Const(ConstItem { name, value: Some(value), .. }) | ItemKind::Static(StaticItem { name, value, .. }) => {
                let key = qualify(&module, name);
                let slot = self.syms.static_globals.get(&key).copied();
                let ty = table.consts.get(&key).map_or(Ty::Unknown, |(t, _)| t.clone());
                self.consts.push(ConstDef {
                    key,
                    slot,
                    scope: self.scope.clone(),
                    ty,
                    value,
                });
            }
            ItemKind::Mod(m) => {
                if let Some(sub) = &m.items {
                    let scope = TyScope {
                        module: qualify(&module, &m.name),
                        ..TyScope::default()
                    };
                    let saved = std::mem::replace(&mut self.scope, scope);
                    let done = self.register(sub);
                    self.scope = saved;
                    done?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn register_impl(&mut self, imp: &'a ImplItem) -> R<()> {
        let table = self.u.table;
        let self_name = type_base_name(&imp.self_type);
        // The impl's own entry holds the resolved types.
        let def = imp.items.iter().find_map(|it| match &it.kind {
            ItemKind::Fn(f) => table.fn_by_ptr.get(&(f as *const FnItem)).and_then(|&fid| table.fns[fid].impl_id),
            _ => None,
        });
        let def = def.map(|id| &table.impls[id]);
        let self_name = match def.map(|d| &d.self_ty) {
            _ if def.is_some_and(|d| d.of_fns) => "fn".to_owned(),
            Some(Ty::Param(_) | Ty::Unknown | Ty::Proj(..)) | None => self_name,
            Some(t) => self.u.type_name(t),
        };
        let trait_seg = imp.trait_path.as_ref().and_then(|p| p.segments.last());
        let source = trait_seg.and_then(|s| s.type_args.first()).map(type_base_name);
        if let Some(tr) = trait_seg {
            let args = [self.string(&tr.ident)?, self.string(&self_name)?];
            self.helper("regTraitImplEmpty", &args)?;
        }
        for it in &imp.items {
            if !item_cfg_enabled(&it.attrs, self.file.is_test_mode) {
                continue;
            }
            match &it.kind {
                ItemKind::Fn(f) if f.body.is_some() => {
                    let mark = self.mark();
                    let fid = table.fn_by_ptr[&(f as *const FnItem)];
                    let func = self.load_fn(fid, Rc::from([]))?;
                    let ty = self.string(&self_name)?;
                    let name = self.string(&f.name)?;
                    let how = self.string(self_word(&table.fns[fid]))?;
                    match trait_seg.map(|s| s.ident.as_str()) {
                        Some("From" | "TryFrom") if matches!(f.name.as_str(), "from" | "try_from") => {
                            let src = self.string(source.as_deref().unwrap_or(""))?;
                            let reg = if f.name == "from" { "regFrom" } else { "regTryFrom" };
                            self.helper(reg, &[ty, src, func])?;
                        }
                        Some(tr) => {
                            self.mark_serde_fn(func, tr, def.map(|d| &d.self_ty))?;
                            let tn = self.string(tr)?;
                            // Operators can be implemented once per operand type.
                            let rhs = match def.and_then(|d| d.trait_ref.as_ref()).and_then(|(_, a)| a.first()) {
                                Some(t) => self.string(&self.u.type_name(t))?,
                                None if has_operand(tr) => ty,
                                None => self.undefined()?,
                            };
                            self.helper("regTraitImpl", &[tn, ty, name, func, how, rhs])?;
                        }
                        None => {
                            self.helper("regMethod", &[ty, name, func, how])?;
                        }
                    }
                    self.release(mark);
                }
                ItemKind::Const(ConstItem { name, ty, value: Some(value), .. }) => {
                    let self_ty = def.map(|d| d.self_ty.clone()).unwrap_or_else(|| table.lower(&imp.self_type, &self.scope, self.syms));
                    let scope = TyScope {
                        self_ty: Some(self_ty),
                        ..self.scope.clone()
                    };
                    let ty = table.lower(ty, &scope, self.syms);
                    self.consts.push(ConstDef {
                        key: format!("{self_name}::{name}"),
                        slot: None,
                        scope,
                        ty,
                        value,
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The serde settings of a type, variant or field as an object: texts, or
    /// `true` for those without one. `alias` can be given several times.
    fn serde_object(&mut self, attrs: &[Attribute], on: SerdeOn) -> R<Reg> {
        let obj = self.new_js_obj()?;
        let settings = serde_settings(attrs, on)?;
        let aliases: Vec<&str> = settings.iter().filter(|s| s.0 == "alias").filter_map(|s| s.1.as_deref()).collect();
        if !aliases.is_empty() {
            let list = self.string_list(&aliases)?;
            self.set_prop(obj, "alias", list)?;
        }
        for (key, value) in &settings {
            let v = match value {
                _ if *key == "alias" => continue,
                Some(v) if matches!(*key, "from" | "try_from" | "into") => {
                    let t = self.written(&super::serde::named_type(v)?);
                    let d = self.json_type(&t);
                    self.string(&d)?
                }
                Some(v) if *key != "default" => self.string(v)?,
                _ => self.boolean(true)?,
            };
            self.set_prop(obj, key, v)?;
        }
        Ok(obj)
    }

    /// Set `fields` of a serde object to the settings by field.
    fn serde_fields(&mut self, serde: Reg, fields: &StructFields) -> R<()> {
        let obj = self.new_js_obj()?;
        match fields {
            StructFields::Named(fs) => {
                for f in fs {
                    if !serde_settings(&f.attrs, SerdeOn::Field)?.is_empty() {
                        let own = self.serde_object(&f.attrs, SerdeOn::Field)?;
                        self.set_prop(obj, &f.name, own)?;
                    }
                }
            }
            StructFields::Tuple(fs) => {
                for f in fs {
                    if let Some((name, _)) = serde_settings(&f.attrs, SerdeOn::Field)?.first() {
                        return Err(format!("Rust: ZIPP does not support the serde attribute `{name}` on a tuple field"));
                    }
                }
            }
            StructFields::Unit => {}
        }
        self.set_prop(serde, "fields", obj)
    }

    fn field_serde_fns(&mut self, qname: &str, variant: Option<&str>, fields: &StructFields, tys: &[(String, Ty)]) -> R<()> {
        let StructFields::Named(fs) = fields else { return Ok(()) };
        for (f, (_, t)) in fs.iter().zip(tys) {
            self.register_serde_fns(qname, variant, Some((&f.name, t)), &f.attrs, SerdeOn::Field)?;
        }
        Ok(())
    }

    /// Compute constants and statics, each after those its value uses.
    fn emit_consts(&mut self) -> R<()> {
        let defs = std::mem::take(&mut self.consts);
        let by_key: HashMap<&str, usize> = defs.iter().enumerate().map(|(i, d)| (d.key.as_str(), i)).collect();
        // Parsing the values' macros first lets the walk below see into them.
        let mut types = Vec::with_capacity(defs.len());
        for d in &defs {
            types.push(Some(infer_value(self.u.cx(), d.scope.clone(), d.value, &d.ty)));
        }
        let uses = |d: &ConstDef| {
            let mut out = Vec::new();
            walk_expr(d.value, self.u.macros, &mut |e| {
                let ExprKind::Path(p) = &e.kind else { return };
                let raw: Vec<String> = p.segments.iter().map(|s| s.ident.clone()).collect();
                if let Some((q, _)) = self.syms.lookup_static_global(&d.scope.module, &raw) {
                    out.extend(by_key.get(q.as_str()));
                } else if let [.., ty, name] = &raw[..] {
                    let owner = match (ty.as_str(), &d.scope.self_ty) {
                        ("Self", Some(t)) => self.u.type_name(t),
                        _ => ty.clone(),
                    };
                    out.extend(by_key.get(format!("{owner}::{name}").as_str()));
                }
            });
            out
        };
        fn visit(i: usize, edges: &[Vec<usize>], seen: &mut [bool], order: &mut Vec<usize>) {
            if !std::mem::replace(&mut seen[i], true) {
                edges[i].iter().for_each(|&j| visit(j, edges, seen, order));
                order.push(i);
            }
        }
        let edges: Vec<Vec<usize>> = defs.iter().map(uses).collect();
        let (mut seen, mut order) = (vec![false; defs.len()], Vec::new());
        (0..defs.len()).for_each(|i| visit(i, &edges, &mut seen, &mut order));
        for i in order {
            let d = &defs[i];
            let mark = self.mark();
            self.scope = d.scope.clone();
            self.self_type = d.scope.self_ty.as_ref().map(|t| self.u.type_name(t));
            self.types = Rc::new(types[i].take().unwrap());
            self.facts = Rc::new(Facts::of(d.value, &self.types, self.u.table, self.u.macros, self.syms));
            let v = self.emit_as(d.value, &d.ty)?;
            if let Some(slot) = d.slot {
                self.emit(Instr::StoreGlobal { idx: slot, src: v })?;
            }
            let k = self.string(&d.key)?;
            self.helper("regConst", &[k, v])?;
            self.forget_frame();
            self.release(mark);
        }
        Ok(())
    }

    /// A constant or static declared in a block.
    pub fn emit_block_const(&mut self, item: &Item) -> R<()> {
        match &item.kind {
            ItemKind::Const(ConstItem { name, ty, value: Some(value) }) => {
                let ty = self.written(ty);
                let range = ty.int().and_then(|t| self.const_int(value, Some(t))).map(|v| (v, v));
                let v = self.emit_as(value, &ty)?;
                self.bind_local(name, v, ty, false, range)?;
            }
            ItemKind::Static(s) => {
                // A function-local static is set up once and lives across calls.
                let ty = self.written(&s.ty);
                let k = self.string(&format!("{}::{}@{}", self.scope.module, s.name, item.span.start))?;
                let dst = self.alloc()?;
                let mark = self.mark();
                let has = self.helper("hasStatic", &[k])?;
                let j_init = self.jump_if_false(has)?;
                let existing = self.helper("getStatic", &[k])?;
                self.emit(Instr::Move { dst, src: existing })?;
                let j_done = self.jump()?;
                self.patch(j_init, self.here())?;
                let v = self.emit_as(&s.value, &ty)?;
                // The cell is the static itself.
                let cell = self.helper("mkRef", &[v])?;
                self.helper("setStatic", &[k, cell])?;
                self.emit(Instr::Move { dst, src: cell })?;
                self.patch(j_done, self.here())?;
                self.release(mark);
                let lv = LocalVar {
                    boxed: true,
                    ..LocalVar::plain(dst, ty)
                };
                self.declare(&s.name, lv);
            }
            _ => {}
        }
        Ok(())
    }

    /// The items of the blocks around this function that its body uses.
    fn declare_around(&mut self, items: &[&'a Item], body: &Block) -> R<()> {
        self.declare_items(items.iter().copied());
        let mut free = super::facts::Free::new(self.u.macros);
        free.block(body);
        let mut names = free.names;
        // A constant can use another one.
        let mut used = HashSet::new();
        while let Some(name) = names.pop() {
            for item in items {
                if let ItemKind::Const(ConstItem { name: n, value: Some(v), .. }) | ItemKind::Static(StaticItem { name: n, value: v, .. }) = &item.kind {
                    if *n == name && used.insert(n.clone()) {
                        let mut free = super::facts::Free::new(self.u.macros);
                        free.expr(v);
                        names.extend(free.names);
                    }
                }
            }
        }
        for item in items {
            if let ItemKind::Const(ConstItem { name, .. }) | ItemKind::Static(StaticItem { name, .. }) = &item.kind {
                if used.contains(name) {
                    self.emit_block_const(item)?;
                }
            }
        }
        Ok(())
    }

    /// Make the functions and imports of a block visible.
    pub fn declare_items<'i>(&mut self, items: impl Iterator<Item = &'i Item>) {
        for item in items {
            if let ItemKind::Use(tree) = &item.kind {
                let module = self.scope.module.clone();
                super::scope::record_use(Rc::make_mut(&mut self.scope.uses), &[], tree, &module, self.syms);
            }
            let ItemKind::Fn(f) = &item.kind else { continue };
            if let Some(&fid) = self.u.table.fn_by_ptr.get(&(f as *const FnItem)) {
                let lv = LocalVar {
                    fid: Some(fid),
                    ..LocalVar::plain(0, Ty::Unknown)
                };
                self.declare(&f.name, lv);
            }
        }
    }
}

/// How a method takes `self`, for calls that only the runtime resolves.
fn self_word(f: &FnDef) -> &'static str {
    if f.self_kind == SelfKind::Mut {
        return "mut";
    }
    match f.params.first() {
        Some(Ty::Std(n, _)) if f.self_kind == SelfKind::Value => match &**n {
            "Box" => "box",
            "Rc" => "rc",
            "Arc" => "arc",
            _ => "",
        },
        _ => "",
    }
}

/// Operator traits whose operand is `Self` unless it is written.
fn has_operand(tr: &str) -> bool {
    let op = tr.strip_suffix("Assign").unwrap_or(tr);
    matches!(op, "Add" | "Sub" | "Mul" | "Div" | "Rem" | "BitAnd" | "BitOr" | "BitXor" | "Shl" | "Shr" | "PartialEq" | "PartialOrd")
}
