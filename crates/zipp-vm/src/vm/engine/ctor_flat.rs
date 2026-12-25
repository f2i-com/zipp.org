//! The body of a class's construction as one straight run of code.
//!
//! `new D(...)` of a class with a parent runs several bodies: `D`'s
//! constructor up to its `super(...)`, the parent's the same way, down to the
//! base class, and each level's field initializers after the `super(...)`
//! that made its `this`. When every one of them is a straight body that calls
//! nothing, the whole construction is one straight body too, with each
//! level's registers set apart, a `super(...)` argument a move into the
//! parent's parameter, `new.target` the class and a constant string its one
//! shared representation. [`Vm::flat_construction`] writes that body, for the
//! scans of `ctor_store` to read like a base class's: they then make the
//! finished instance with no call at all.
//!
//! Arguments a constructor only passes on, `constructor(...args) {
//! super(...args); }`, are followed by where they are ([`List`]): no Array is
//! made. What iterating one gives must then be its elements
//! ([`FlatConstruction::iterates`]).
//!
//! The body is for reading only: it has no function of its own, and an op
//! that names anything of the function it came from (a cell, a global, a
//! call) is refused.

use super::*;
use crate::bytecode::FuncProto;
use crate::vm::helpers_misc::STRING_CONST_BIT;

/// Why there is no flat body.
pub(crate) enum NotFlat {
    /// One of the bodies has not been compiled yet: ask again later.
    Later,
    /// This class has none.
    Never,
}

/// A flat body and the classes it was read from, each with its version: it
/// is that construction for as long as none of them moves.
pub(crate) struct FlatConstruction {
    pub(crate) body: FuncProto,
    pub(crate) hops: Vec<(u32, u32)>,
    /// It spreads an argument list, so it is that construction only while
    /// Array iteration is the built-in one (`Vm::builtin_array_iter_pristine`).
    pub(crate) iterates: bool,
}

env_off_switch! {
    /// `ZIPP_NO_FLAT_REST=1`: a constructor with a rest parameter has no flat
    /// body, for an A/B on one binary.
    fn flat_rest_enabled() = "ZIPP_NO_FLAT_REST"
}

/// Arguments in a row: registers of the flat body, then, with a `tail`, the
/// call's own from that one on, however many there are.
#[derive(Clone, Default)]
struct List {
    head: Vec<u16>,
    tail: Option<u16>,
}

impl List {
    /// All of the call's.
    fn call() -> List {
        List { head: Vec::new(), tail: Some(0) }
    }

    /// Those from the `n`th on.
    fn from(&self, n: u16) -> List {
        match self.head.get(n as usize..) {
            Some(head) => List { head: head.to_vec(), tail: self.tail },
            None => List { head: Vec::new(), tail: self.tail.map(|t| t + n - self.head.len() as u16) },
        }
    }
}

/// What a register of the flat body holds when that is known here. Only the
/// ops below may read such a register.
#[derive(Clone, Copy, PartialEq)]
enum Known {
    /// The instance, the value of a `super(...)` expression.
    This,
    /// The class a `super(...)` calls.
    Parent(u32),
    /// A class (`new.target`, or a class's own name).
    Class(u32),
    Bool(bool),
    /// A constant string.
    Str(u64),
    /// An argument list: its place in `Flat::lists`.
    List(usize),
}

/// Classes on one chain, and registers of one flat body, at most.
const LEVELS_MAX: usize = 16;
const REGS_MAX: usize = 160;

/// The register of `undefined`, what a brand's mark holds, until the count of
/// the others is known.
const UNDEF: u16 = REGS_MAX as u16;

/// From here on, the call's arguments past those the first constructor names,
/// until there are registers for them behind its own (`Flat::past`).
const PAST: u16 = UNDEF + 1;

struct Flat {
    /// The class being constructed: `new.target`.
    class: u32,
    code: Vec<Instr>,
    names: Vec<String>,
    consts: Vec<Value>,
    regs: u16,
    /// The parameters of the first constructor with any, whose registers are
    /// the call's arguments.
    params: Option<u16>,
    /// How many of the call's arguments are read past those.
    past: u16,
    lists: Vec<List>,
    iterates: bool,
    /// The private fields stored so far, by their keys' places in `names`.
    fields: Vec<u32>,
    known: rustc_hash::FxHashMap<u16, Known>,
    hops: Vec<(u32, u32)>,
}

impl Flat {
    fn name(&mut self, s: &str) -> u32 {
        let at = self.names.iter().position(|n| n == s).unwrap_or_else(|| {
            self.names.push(s.to_string());
            self.names.len() - 1
        });
        at as u32
    }

    /// The flat register of a value an op reads, none for one only known here.
    fn read(&self, r: u16) -> Result<u16, NotFlat> {
        if r == 0 || self.known.contains_key(&r) {
            return Err(NotFlat::Never);
        }
        Ok(r)
    }

    /// The register that holds the value of `r`: a constant string is loaded
    /// into `r` itself.
    fn value(&mut self, r: u16) -> Result<u16, NotFlat> {
        if let Some(&Known::Str(bits)) = self.known.get(&r) {
            self.known.remove(&r);
            self.consts.push(Value::from_bits(bits));
            self.code.push(Instr::LoadConst { dst: r, idx: self.consts.len() as u32 - 1 });
            return Ok(r);
        }
        self.read(r)
    }

    fn list(&mut self, list: List) -> Known {
        self.lists.push(list);
        Known::List(self.lists.len() - 1)
    }

    /// The register of argument `i` of `list`, none past its end.
    fn arg(&mut self, list: &List, i: u16) -> Result<Option<u16>, NotFlat> {
        if let Some(&r) = list.head.get(i as usize) {
            return Ok(Some(r));
        }
        let Some(tail) = list.tail else {
            return Ok(None);
        };
        // The registers of the named ones are the first constructor's to write.
        let (at, params) = (tail + i - list.head.len() as u16, self.params.unwrap_or(0));
        if at < params || at as usize >= REGS_MAX {
            return Err(NotFlat::Never);
        }
        self.past = self.past.max(at + 1 - params);
        Ok(Some(PAST + at))
    }

    /// `n` registers of its own for a list's elements.
    fn fresh(&mut self, n: u16) -> Result<u16, NotFlat> {
        let at = self.regs;
        if at as usize + n as usize > REGS_MAX {
            return Err(NotFlat::Never);
        }
        self.regs += n;
        Ok(at)
    }

    /// `dst` gets what `src` holds.
    fn copy(&mut self, dst: u16, src: u16) -> Result<(), NotFlat> {
        match self.known.get(&src).copied() {
            Some(Known::This) => return Err(NotFlat::Never),
            Some(k) => {
                self.known.insert(dst, k);
            }
            None if src == 0 => return Err(NotFlat::Never),
            None => self.code.push(Instr::Move { dst, src }),
        }
        Ok(())
    }
}

impl<'p> Vm<'p> {
    /// The construction of the class at heap `class` as one body whose
    /// parameters are the call's arguments and whose register 0 is the new
    /// instance.
    pub(crate) fn flat_construction(&mut self, class: u32) -> Result<FlatConstruction, NotFlat> {
        let mut flat = Flat {
            class,
            code: Vec::new(),
            names: Vec::new(),
            consts: Vec::new(),
            regs: 1,
            params: None,
            past: 0,
            lists: Vec::new(),
            iterates: false,
            fields: Vec::new(),
            known: rustc_hash::FxHashMap::default(),
            hops: Vec::new(),
        };
        self.flat_level(&mut flat, class, &List::call())?;
        flat.code.push(Instr::ReturnUndefined);
        let mut marked = false;
        for ins in &mut flat.code {
            if let Instr::DefineField { val, .. } = ins {
                if *val == UNDEF {
                    *val = flat.regs;
                    marked = true;
                }
            }
        }
        if marked {
            flat.code.insert(0, Instr::LoadUndefined { dst: flat.regs });
            flat.regs += 1;
        }
        // The call's arguments are the first registers, those no constructor
        // names behind those the first one does.
        let params = flat.params.unwrap_or(0);
        if flat.past > 0 {
            let rg = |r: u16| match r {
                r if r <= params || r == crate::bytecode::NO_REG => r,
                r if r >= PAST => r - PAST + 1,
                r => r + flat.past,
            };
            for ins in &mut flat.code {
                crate::compile::remap::remap_regs(ins, &rg);
            }
            flat.regs += flat.past;
        }
        let ctor = match self.heap.get(class) {
            HeapObj::Class(c) => c.ctor,
            _ => None,
        };
        // Any function of the program lends the fields nothing here reads.
        let mut body = FuncProto::clone(self.func(ctor.unwrap_or(0) as usize));
        body.code = flat.code;
        body.reg_count = flat.regs;
        body.param_count = params + flat.past;
        body.rest_reg = None;
        body.rest_all = false;
        body.simple_params = true;
        body.constants = flat.consts;
        body.string_constants = flat.names;
        body.upvalues = Vec::new();
        body.args_count_only = false;
        body.static_key_plans = Vec::new();
        body.bigint_consts = Vec::new();
        body.wtf8_consts = Default::default();
        body.fused = Default::default();
        body.call_sites = Default::default();
        Ok(FlatConstruction { body, hops: flat.hops, iterates: flat.iterates })
    }

    /// The construction of level `cur` of the chain, with `args`.
    fn flat_level(&mut self, flat: &mut Flat, cur: u32, args: &List) -> Result<(), NotFlat> {
        let HeapObj::Class(c) = self.heap.get(cur) else {
            return Err(NotFlat::Never);
        };
        // A class with a decorator, or `extends null`, or whose constructor's
        // [[Prototype]] was set, is constructed by the general path.
        if c.dec.is_some()
            || c.extends_null
            || (c.parent.is_some() && self.proto_of.has(cur))
            || flat.hops.len() == LEVELS_MAX
        {
            return Err(NotFlat::Never);
        }
        let (ctor, explicit, thunk, parent) = (c.ctor, c.has_explicit_ctor, c.field_thunk, c.parent);
        flat.hops.push((cur, self.heap.version_of(cur)));
        if self.priv_mark_key(cur).is_none() {
            return Err(NotFlat::Never);
        }
        match parent {
            // A base class's fields are at the head of its constructor.
            None if thunk.is_some() => Err(NotFlat::Never),
            None => match ctor {
                Some(fid) => {
                    self.flat_mark(flat, cur);
                    self.flat_body(flat, cur, fid, args, None)
                }
                None => {
                    self.flat_mark(flat, cur);
                    Ok(())
                }
            },
            Some(p) if explicit => {
                let fid = ctor.ok_or(NotFlat::Never)?;
                self.flat_body(flat, cur, fid, args, Some((p, thunk)))
            }
            // No constructor written: the parent's with the same arguments,
            // then this class's fields.
            Some(_) if thunk.is_some() => Err(NotFlat::Never),
            Some(p) => {
                self.flat_level(flat, p, args)?;
                self.flat_mark(flat, cur);
                match ctor {
                    Some(fid) => self.flat_body(flat, cur, fid, &List::default(), None),
                    None => Ok(()),
                }
            }
        }
    }

    /// The mark each instance of the class at `cur` gets as it is made, for
    /// its private methods (`Vm::brand_instance`).
    fn flat_mark(&mut self, flat: &mut Flat, cur: u32) {
        if let Some(Some(key)) = self.priv_mark_key(cur) {
            let name = flat.name(&key);
            flat.code.push(Instr::DefineField { obj: 0, name, val: UNDEF });
        }
    }

    /// The code of function `fid` of the class at `cur`, in registers of its
    /// own: a constructor or a class's field initializers. `derived` is a
    /// derived constructor's parent class and its own field initializers.
    fn flat_body(
        &mut self,
        flat: &mut Flat,
        cur: u32,
        fid: u32,
        args: &List,
        derived: Option<(u32, Option<u32>)>,
    ) -> Result<(), NotFlat> {
        let p = self.func(fid as usize);
        if matches!(p.code.first(), Some(Instr::LazyCompile)) {
            return Err(NotFlat::Later);
        }
        if p.is_generator
            || p.is_async
            || p.lexical_this
            || (p.rest_reg.is_some() && !flat_rest_enabled())
            || p.arguments_reg.is_some()
            || p.args_count_only
        {
            return Err(NotFlat::Never);
        }
        let (code, reg_count, params) = (p.code.clone(), p.reg_count.max(1), p.param_count);
        let rest = p.rest_reg.map(|r| (r, if p.rest_all { 0 } else { params }));
        // Register `r` of the body is `at + r` of the flat one, register 0
        // the instance in both.
        let own_args = args.head.is_empty() && args.tail == Some(0) && flat.params.is_none();
        if own_args && flat.regs != 1 {
            return Err(NotFlat::Never);
        }
        let at = flat.regs - 1;
        if at as usize + reg_count as usize > REGS_MAX {
            return Err(NotFlat::Never);
        }
        flat.regs = at + reg_count;
        let rg = |r: u16| if r == 0 || r == crate::bytecode::NO_REG { r } else { at + r };
        if own_args {
            flat.params = Some(params);
        } else {
            for i in 0..params {
                let dst = at + 1 + i;
                match flat.arg(args, i)? {
                    Some(src) => flat.copy(dst, src)?,
                    None => flat.code.push(Instr::LoadUndefined { dst }),
                }
            }
        }
        if let Some((r, from)) = rest {
            let list = flat.list(args.from(from));
            flat.known.insert(rg(r), list);
        }
        let mut made = derived.is_none();
        let mut pc = 0usize;
        while let Some(ins) = code.get(pc) {
            pc += 1;
            match *ins {
                Instr::ReturnUndefined if made => return Ok(()),
                Instr::Jump { target } if target as usize >= pc => pc = target as usize,
                Instr::JumpIfFalse { cond, target } | Instr::JumpIfTrue { cond, target } => {
                    let Some(&Known::Bool(b)) = flat.known.get(&rg(cond)) else {
                        return Err(NotFlat::Never);
                    };
                    if b == matches!(ins, Instr::JumpIfTrue { .. }) {
                        if (target as usize) < pc {
                            return Err(NotFlat::Never);
                        }
                        pc = target as usize;
                    }
                }
                Instr::SuperCtorFetch { dst, .. } => {
                    let Some((parent, _)) = derived.filter(|_| !made) else {
                        return Err(NotFlat::Never);
                    };
                    flat.known.insert(rg(dst), Known::Parent(parent));
                }
                Instr::SuperCtor { ctor, .. } | Instr::SuperCtorSpread { ctor, .. } => {
                    let (Some((parent, thunk)), false) = (derived, made) else {
                        return Err(NotFlat::Never);
                    };
                    if flat.known.get(&rg(ctor)) != Some(&Known::Parent(parent)) {
                        return Err(NotFlat::Never);
                    }
                    let args = match *ins {
                        Instr::SuperCtor { arg_base, argc, .. } => {
                            List { head: (0..argc).map(|i| rg(arg_base + i)).collect(), tail: None }
                        }
                        Instr::SuperCtorSpread { args, .. } => match flat.known.get(&rg(args)) {
                            Some(&Known::List(l)) => flat.lists[l].clone(),
                            _ => return Err(NotFlat::Never),
                        },
                        _ => unreachable!("one of the two"),
                    };
                    self.flat_level(flat, parent, &args)?;
                    self.flat_mark(flat, cur);
                    if let Some(thunk) = thunk {
                        self.flat_body(flat, cur, thunk, &List::default(), None)?;
                    }
                    made = true;
                }
                // The argument lists of a spread `super(...)`. A list is made
                // once, in registers nothing else writes, and only passed on.
                Instr::ArgsObject { args, kind: crate::bytecode::ARGS_ITER, .. }
                    if matches!(flat.known.get(&rg(args)), Some(Known::List(_))) =>
                {
                    flat.iterates = true;
                }
                Instr::IterToArray { dst, src, count: crate::bytecode::ITER_LIST } => {
                    let Some(k @ Known::List(_)) = flat.known.get(&rg(src)).copied() else {
                        return Err(NotFlat::Never);
                    };
                    flat.known.insert(rg(dst), k);
                    flat.iterates = true;
                }
                Instr::NewArray { dst, arg_base, argc } if !made => {
                    let to = flat.fresh(argc)?;
                    for i in 0..argc {
                        flat.copy(to + i, rg(arg_base + i))?;
                    }
                    let list = flat.list(List { head: (to..to + argc).collect(), tail: None });
                    flat.known.insert(rg(dst), list);
                }
                Instr::ArrayAppend { arr, val, spread } => {
                    let Some(&Known::List(a)) = flat.known.get(&rg(arr)) else {
                        return Err(NotFlat::Never);
                    };
                    let mut list = flat.lists[a].clone();
                    if list.tail.is_some() {
                        return Err(NotFlat::Never);
                    }
                    if spread {
                        let Some(&Known::List(v)) = flat.known.get(&rg(val)) else {
                            return Err(NotFlat::Never);
                        };
                        list.head.extend_from_slice(&flat.lists[v].head);
                        list.tail = flat.lists[v].tail;
                        flat.iterates = true;
                    } else {
                        let to = flat.fresh(1)?;
                        flat.copy(to, rg(val))?;
                        list.head.push(to);
                    }
                    let list = flat.list(list);
                    flat.known.insert(rg(arr), list);
                }
                Instr::ThisCheck { src: 0 } if made => {}
                Instr::LoadNewTarget { dst } => {
                    flat.known.insert(rg(dst), Known::Class(flat.class));
                }
                Instr::LoadClassValue { dst, class_id } => {
                    let v = self.class_value_fixed(class_id).ok_or(NotFlat::Never)?;
                    flat.known.insert(rg(dst), Known::Class(v.heap_index()));
                }
                Instr::Eq { dst, a, b } | Instr::Ne { dst, a, b } => {
                    let (Some(&Known::Class(x)), Some(&Known::Class(y))) =
                        (flat.known.get(&rg(a)), flat.known.get(&rg(b)))
                    else {
                        return Err(NotFlat::Never);
                    };
                    flat.known.insert(rg(dst), Known::Bool((x == y) == matches!(ins, Instr::Eq { .. })));
                }
                Instr::Move { dst, src: 0 } if made => {
                    flat.known.insert(rg(dst), Known::This);
                }
                Instr::Move { dst, src } => match flat.known.get(&rg(src)).copied() {
                    Some(k) => {
                        flat.known.insert(rg(dst), k);
                    }
                    None => {
                        let src = flat.read(rg(src))?;
                        flat.known.remove(&rg(dst));
                        flat.code.push(Instr::Move { dst: rg(dst), src });
                    }
                },
                Instr::LoadConst { dst, idx } => {
                    let c = *self.func(fid as usize).constants.get(idx as usize).ok_or(NotFlat::Never)?;
                    if !c.is_heap() {
                        flat.known.remove(&rg(dst));
                        flat.consts.push(c);
                        flat.code.push(Instr::LoadConst { dst: rg(dst), idx: flat.consts.len() as u32 - 1 });
                    } else if c.heap_index() & STRING_CONST_BIT != 0 {
                        // Only the representation the cache keeps for the
                        // VM's life may be named by its bits.
                        let v = self.resolve_const_slot(fid, idx);
                        if self.const_slot_cached(fid, idx) != Some(v) {
                            return Err(NotFlat::Never);
                        }
                        flat.known.insert(rg(dst), Known::Str(v.bits()));
                    } else {
                        return Err(NotFlat::Never);
                    }
                }
                Instr::SetProp { obj: 0, name, val, strict } if made => {
                    let val = flat.value(rg(val))?;
                    let name = self.flat_name(flat, cur, fid, name)?;
                    if crate::heap::is_priv_key(&flat.names[name as usize]) && !flat.fields.contains(&name) {
                        flat.fields.push(name);
                    }
                    flat.code.push(Instr::SetProp { obj: 0, name, val, strict });
                }
                // Only a field that is there can be assigned.
                Instr::SetPrivate { obj: 0, name, val } if made => {
                    let val = flat.value(rg(val))?;
                    let name = self.flat_name(flat, cur, fid, name)?;
                    if !flat.fields.contains(&name) {
                        return Err(NotFlat::Never);
                    }
                    flat.code.push(Instr::SetProp { obj: 0, name, val, strict: true });
                }
                Instr::DefineField { obj: 0, name, val } if made => {
                    let val = flat.value(rg(val))?;
                    let name = self.flat_name(flat, cur, fid, name)?;
                    flat.code.push(Instr::DefineField { obj: 0, name, val });
                }
                Instr::GetProp { dst, obj: 0, name } if made => {
                    let name = self.flat_name(flat, cur, fid, name)?;
                    flat.known.remove(&rg(dst));
                    flat.code.push(Instr::GetProp { dst: rg(dst), obj: 0, name });
                }
                // Ops of registers and immediates alone, which mean the same
                // in any function.
                Instr::LoadInt { dst, .. }
                | Instr::LoadNull { dst }
                | Instr::LoadUndefined { dst }
                | Instr::LoadBool { dst, .. }
                | Instr::Add { dst, .. }
                | Instr::Sub { dst, .. }
                | Instr::Mul { dst, .. }
                | Instr::Div { dst, .. }
                | Instr::Mod { dst, .. }
                | Instr::Neg { dst, .. }
                | Instr::BitNot { dst, .. }
                | Instr::AddInt { dst, .. }
                | Instr::Bitwise { dst, .. } => {
                    for r in crate::codegen::instr_uses(ins) {
                        flat.read(rg(r))?;
                    }
                    let mut ins = *ins;
                    crate::compile::remap::remap_regs(&mut ins, &rg);
                    flat.known.remove(&rg(dst));
                    flat.code.push(ins);
                }
                _ => return Err(NotFlat::Never),
            }
        }
        Err(NotFlat::Never)
    }

    /// The place in the flat body's names of one of `fid`, a function of the
    /// class at `cur`: a private field's is its key in the instance's map.
    fn flat_name(&mut self, flat: &mut Flat, cur: u32, fid: u32, name: u32) -> Result<u32, NotFlat> {
        let key: &'p str = self.func(fid as usize).string_constants.get(name as usize).ok_or(NotFlat::Never)?;
        if crate::vm::is_private_key(key) {
            let key = self.priv_field_key(cur, key).ok_or(NotFlat::Never)?;
            return Ok(flat.name(&key));
        }
        if crate::heap::is_priv_key(key) {
            return Err(NotFlat::Never);
        }
        Ok(flat.name(key))
    }
}
