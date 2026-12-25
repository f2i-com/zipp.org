//! A constructor whose body only stores its arguments and constants into
//! `this` — `constructor(x, y) { this.x = x; this.y = y; }`, `function
//! Node(v) { this.v = v; this.next = null; }`, the commonest constructor
//! there is — answered from compiled code without running the body.
//!
//! A compiled `new` of such a constructor made an empty instance, ran the
//! body as a call (frame-free or on a frame) whose `SetProp`s each went
//! through the store miss helper's add way, and grew the instance's value
//! vector on the way: a call, two helper calls and three allocations for an
//! object a literal builds in one. When each store is provably an ordinary
//! append — no level of the chain a fresh instance would have (the class's
//! member tables, then plain objects; or the function's `prototype`, then
//! plain objects) holds a setter, a read-only property or an exotic link
//! for any stored name — the instance is born finished instead, the way an
//! object literal is (`alloc_finalized`: the shape every append would have
//! reached, that shape's shared key list, the values), and then given its
//! class or its [[Prototype]]. The proof is the add way's, made once and
//! kept with the versions it read; a `new` whose chain has moved proves
//! again, and one that cannot be proved makes the instance and runs the
//! body as before. A base class's fields are at the head of its constructor;
//! a class with a parent comes here as the one straight body its whole chain
//! of constructors and field initializers makes (`ctor_flat`).

#![allow(unused_imports)]
use super::*;
use crate::bytecode::StaticKeyPlan;

/// Where one store's value comes from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum StoreSrc {
    /// The `i`th argument (`undefined` past the call's count).
    Arg(u16),
    /// A constant that is not a heap value (a number, a boolean, `null`,
    /// `undefined`).
    Bits(u64),
    /// A register of a body [`eval_store_body`] runs.
    Reg(u16),
}

/// The registers a body may name there, its own and one per stored name.
const EVAL_REGS: usize = 24;

/// One step of a constructor body evaluated with no frame: arithmetic on
/// numbers, which runs no user code, and moves. Its stores into `this` are
/// moves to registers past the body's own.
#[derive(Clone, Copy, Debug)]
pub(crate) enum StoreOp {
    Move { dst: u16, src: u16 },
    Bits { dst: u16, bits: u64 },
    Add { dst: u16, a: u16, b: u16 },
    Sub { dst: u16, a: u16, b: u16 },
    Mul { dst: u16, a: u16, b: u16 },
    Div { dst: u16, a: u16, b: u16 },
    AddInt { dst: u16, a: u16, imm: f64 },
    Bit { dst: u16, a: u16, b: u16, op: crate::bytecode::BitwiseOp },
}

/// A body [`eval_store_body`] runs, and how many of the call's arguments it
/// binds.
#[derive(Debug)]
pub(crate) struct StoreBody {
    params: u16,
    ops: Box<[StoreOp]>,
}

/// A constructor body that computes what it stores, for [`eval_store_body`]:
/// its steps and its stores. Any op that could run user code, any other read
/// of `this` and any branch or capture finds nothing.
fn scan_eval_body(p: &crate::bytecode::FuncProto, flat: bool) -> Option<(StoreBody, Vec<(String, StoreSrc)>)> {
    if p.is_generator
        || p.is_async
        || p.lexical_this
        || p.rest_reg.is_some()
        || p.arguments_reg.is_some()
        || !p.upvalues.is_empty()
        || !p.simple_params
    {
        return None;
    }
    let term = p.code.iter().position(|i| matches!(i, Instr::Return { .. } | Instr::ReturnUndefined))?;
    if !matches!(p.code[term], Instr::ReturnUndefined) {
        return None;
    }
    let read = |r: u16| (r != 0).then_some(r);
    let mut keys: Vec<(String, StoreSrc)> = Vec::new();
    let mut ops = Vec::with_capacity(term);
    for ins in &p.code[..term] {
        ops.push(match *ins {
            Instr::Move { dst, src } => StoreOp::Move { dst, src: read(src)? },
            Instr::LoadInt { dst, val } => StoreOp::Bits { dst, bits: Value::int(val).bits() },
            Instr::LoadNull { dst } => StoreOp::Bits { dst, bits: Value::NULL.bits() },
            Instr::LoadUndefined { dst } => StoreOp::Bits { dst, bits: Value::UNDEFINED.bits() },
            Instr::LoadBool { dst, val } => StoreOp::Bits { dst, bits: Value::bool(val).bits() },
            Instr::LoadConst { dst, idx } => {
                let c = *p.constants.get(idx as usize)?;
                if c.is_heap() && !flat {
                    return None; // a string (an interning sentinel) or a heap constant
                }
                StoreOp::Bits { dst, bits: c.bits() }
            }
            Instr::Add { dst, a, b } => StoreOp::Add { dst, a: read(a)?, b: read(b)? },
            Instr::Sub { dst, a, b } => StoreOp::Sub { dst, a: read(a)?, b: read(b)? },
            Instr::Mul { dst, a, b } => StoreOp::Mul { dst, a: read(a)?, b: read(b)? },
            Instr::Div { dst, a, b } => StoreOp::Div { dst, a: read(a)?, b: read(b)? },
            Instr::AddInt { dst, a, imm, upd } => {
                StoreOp::AddInt { dst, a: read(a)?, imm: crate::bytecode::add_int_f64(imm, upd) }
            }
            Instr::Bitwise { dst, a, b, op } => StoreOp::Bit { dst, a: read(a)?, b: read(b)?, op },
            Instr::SetProp { obj: 0, name, val, .. } | Instr::DefineField { obj: 0, name, val } => {
                let key = p.string_constants.get(name as usize)?;
                let at = match keys.iter().position(|(k, _)| k == key) {
                    Some(at) => at,
                    None => {
                        if !store_key_ok(key) || keys.len() == STORE_MAX {
                            return None;
                        }
                        keys.push((key.clone(), StoreSrc::Reg(p.reg_count + keys.len() as u16)));
                        keys.len() - 1
                    }
                };
                StoreOp::Move { dst: p.reg_count + at as u16, src: read(val)? }
            }
            Instr::GetProp { dst, obj: 0, name } => {
                let key = p.string_constants.get(name as usize)?;
                let at = keys.iter().position(|(k, _)| k == key)?;
                StoreOp::Move { dst, src: p.reg_count + at as u16 }
            }
            _ => return None,
        });
    }
    if keys.is_empty() || p.reg_count as usize + keys.len() > EVAL_REGS {
        return None;
    }
    Some((StoreBody { params: p.param_count, ops: ops.into_boxed_slice() }, keys))
}

/// Run `ops` over `regs`. `false`: an operand was not a number, nothing outside
/// `regs` has changed, and the body must run for real to say what it does. The
/// arithmetic is the interpreter's, to the bit.
#[inline]
fn eval_store_body(ops: &[StoreOp], regs: &mut [Value; EVAL_REGS]) -> bool {
    use crate::bytecode::BitwiseOp as B;
    for op in ops {
        match *op {
            StoreOp::Move { dst, src } => regs[dst as usize] = regs[src as usize],
            StoreOp::Bits { dst, bits } => regs[dst as usize] = Value::from_bits(bits),
            StoreOp::Add { dst, a, b } => {
                let (x, y) = (regs[a as usize], regs[b as usize]);
                regs[dst as usize] = if x.is_int() && y.is_int() {
                    match x.as_int().checked_add(y.as_int()) {
                        Some(v) => Value::int(v),
                        None => Value::num(x.as_int() as f64 + y.as_int() as f64),
                    }
                } else if x.is_number() && y.is_number() {
                    Value::num(x.as_f64() + y.as_f64())
                } else {
                    return false;
                };
            }
            StoreOp::Sub { dst, a, b } => {
                let (x, y) = (regs[a as usize], regs[b as usize]);
                regs[dst as usize] = if x.is_int() && y.is_int() {
                    match x.as_int().checked_sub(y.as_int()) {
                        Some(v) => Value::int(v),
                        None => Value::num(x.as_int() as f64 - y.as_int() as f64),
                    }
                } else if x.is_number() && y.is_number() {
                    Value::num(x.as_f64() - y.as_f64())
                } else {
                    return false;
                };
            }
            StoreOp::Mul { dst, a, b } => {
                let (x, y) = (regs[a as usize], regs[b as usize]);
                if !x.is_number() || !y.is_number() {
                    return false;
                }
                regs[dst as usize] = Value::num(x.as_f64() * y.as_f64());
            }
            StoreOp::Div { dst, a, b } => {
                let (x, y) = (regs[a as usize], regs[b as usize]);
                if !x.is_number() || !y.is_number() {
                    return false;
                }
                regs[dst as usize] = Value::num(x.as_f64() / y.as_f64());
            }
            StoreOp::AddInt { dst, a, imm } => {
                let x = regs[a as usize];
                if !x.is_number() {
                    return false;
                }
                regs[dst as usize] = Value::num(x.as_f64() + imm);
            }
            StoreOp::Bit { dst, a, b, op } => {
                let (x, y) = (regs[a as usize], regs[b as usize]);
                if !x.is_int() || !y.is_int() {
                    return false;
                }
                let (i, j) = (x.as_int(), y.as_int());
                regs[dst as usize] = match op {
                    B::And => Value::int(i & j),
                    B::Or => Value::int(i | j),
                    B::Xor => Value::int(i ^ j),
                    B::Shl => Value::int(i.wrapping_shl(j as u32 & 31)),
                    B::Shr => Value::int(i >> (j as u32 & 31)),
                    B::Ushr => Value::num(((i as u32) >> (j as u32 & 31)) as f64),
                };
            }
        }
    }
    true
}

/// What the scan found for one constructor body, and the proof of the chain
/// it last answered for.
#[derive(Default)]
pub(crate) struct CtorStore {
    /// `None`: the body is not store-only.
    keys: Option<std::rc::Rc<[(String, StoreSrc)]>>,
    /// The body, when its stores are of values it computes.
    body: Option<std::rc::Rc<StoreBody>>,
    proof: Option<std::rc::Rc<StoreProof>>,
    /// The last receiver kind the proof failed for — its class (or
    /// [[Prototype]]), the class's version and `class_proto_epoch` — so a
    /// class that cannot be proved (one with instance fields, a setter on
    /// its chain) does not walk its chain at every `new`. A chain that later
    /// clears only stays on the body's path until one of those moves.
    declined: Option<(u32, u32, u32, u32)>,
    /// The classes a flat body was read from (`ctor_flat`), empty for a
    /// function's own body. For a class with a parent, the class alone when
    /// there was no such body.
    chain: Vec<(u32, u32)>,
    /// The body holds only while Array iteration is the built-in one
    /// (`FlatConstruction::iterates`).
    iterates: bool,
    /// How many times a class with a parent was read again because one of
    /// `chain` had moved.
    reads: u8,
}

/// The key in `Vm::ctor_stores` of a class with a parent, whose construction
/// is not one function's body: this bit and the class's heap slot.
const DERIVED: u32 = 1 << 31;

/// The most times a class with a parent is read (`CtorStore::reads`).
const READS_MAX: u8 = 32;

/// What the scans of one construction found.
struct Stores {
    keys: Vec<(String, StoreSrc)>,
    body: Option<StoreBody>,
    chain: Vec<(u32, u32)>,
    iterates: bool,
}

/// The add way's proof for every store of a body into a fresh instance of
/// one class (or with one [[Prototype]]): valid while the class's version,
/// `class_proto_epoch` and the version of each chain level read are
/// unchanged.
#[derive(Debug)]
pub(crate) struct StoreProof {
    /// The instance's class, `u32::MAX` for a plain function's instance.
    class: u32,
    /// A plain instance's [[Prototype]] (`u32::MAX` for none).
    proto: u32,
    class_ver: u32,
    epoch: u32,
    /// `CtorStore::iterates`.
    iterates: bool,
    hops: Vec<(u32, u32)>,
    /// The shape after the last store and its shared key list.
    shape: u32,
    plan: StaticKeyPlan,
}

/// `Vm::ctor_store_last`: a constructor's fid, its stores and its proof.
pub(crate) type CtorStoreLast = (
    u32,
    Option<std::rc::Rc<[(String, StoreSrc)]>>,
    Option<std::rc::Rc<StoreProof>>,
    Option<std::rc::Rc<StoreBody>>,
);

/// `Vm::new_stored_memo`: the callee last seen at a `new`, its slot's version,
/// its constructor's fid (`u32::MAX`: not one this path answers), the class
/// (`u32::MAX` for a plain function) and the instance's [[Prototype]] bits.
pub(crate) type NewStoredMemo = (u64, u32, u32, u32, u64);

/// The most stores a body may make here: the shared key lists stop at 16.
const STORE_MAX: usize = 16;

env_off_switch! {
    /// `ZIPP_NO_CTOR_STORE=1` runs every constructor's body again (the
    /// same-binary A/B).
    fn ctor_store_enabled() = "ZIPP_NO_CTOR_STORE"
}

env_off_switch! {
    /// `ZIPP_NO_FLAT_CTOR=1`: only a constructor's own body is read, not the
    /// one a class's chain makes (`ctor_flat`), for an A/B on one binary.
    #[cfg(jit_native)]
    fn flat_ctor_enabled() = "ZIPP_NO_FLAT_CTOR"
}

env_off_switch! {
    /// `ZIPP_NO_ALLOC_LEAF=1`: a leaf body with a `new` (`Vm::plan_alloc_leaf`)
    /// is not inlined, as before, for an A/B on one binary.
    #[cfg(jit_native)]
    fn alloc_leaf_enabled() = "ZIPP_NO_ALLOC_LEAF"
}

/// A name a computed or exotic write could intercept: the store miss
/// helper's exclusions (`jit_set_prop_miss`), plus the empty name and an
/// escaped well-known symbol.
pub(super) fn store_key_ok(key: &str) -> bool {
    !(key.is_empty()
        || key == "__proto__"
        || key == "caller"
        || key == "arguments"
        || (key.starts_with("@@") && !crate::heap::is_priv_key(key))
        || key.as_bytes().first().is_some_and(|b| b.is_ascii_digit() || *b == b'-'))
}

/// The stores of a body that is nothing else: arguments or non-heap
/// constants moved into registers, `SetProp`s of them into `this` (register
/// 0) under distinct names, and a final `return`. Anything else in the body
/// (a read, a call, a branch, a default or rest parameter, `arguments`) and
/// the scan finds nothing.
///
/// A base class's declared fields, inlined at the head of its constructor
/// (`x;` or `x = 0`, and TypeScript's parameter properties), are
/// `DefineField`s of constants into `this` before those stores: each adds its
/// key, in order, and a later store to a defined key writes that key's value
/// in place — on a fresh instance the define is an append and the store an
/// own write, so the finished instance is the same keys and values.
///
/// `flat`: a body of `ctor_flat`, whose heap constants are strings the VM
/// keeps for its life.
fn scan_store_body(p: &crate::bytecode::FuncProto, flat: bool) -> Option<Vec<(String, StoreSrc)>> {
    if p.is_generator
        || p.is_async
        || p.lexical_this
        || p.rest_reg.is_some()
        || p.arguments_reg.is_some()
    {
        return None;
    }
    let mut src: Vec<Option<StoreSrc>> = vec![None; p.reg_count as usize];
    for i in 0..p.param_count {
        *src.get_mut(i as usize + 1)? = Some(StoreSrc::Arg(i));
    }
    let mut keys: Vec<(String, StoreSrc)> = Vec::new();
    // How many of `keys`, from the front, a `DefineField` made.
    let mut defined = 0usize;
    let last = p.code.len().checked_sub(1)?;
    for (pc, ins) in p.code.iter().enumerate() {
        let (dst, v) = match *ins {
            Instr::DefineField { obj: 0, name, val } => {
                let key = p.string_constants.get(name as usize)?;
                let v = (*src.get(val as usize)?)?;
                // A class's fields follow its parent's: one of the same name
                // is the same property, defined again as it was.
                if flat {
                    if let Some(i) = keys.iter().position(|(k, _)| k == key) {
                        keys[i].1 = v;
                        continue;
                    }
                    defined = keys.len();
                }
                // Fields come first, under distinct names.
                if defined != keys.len()
                    || !store_key_ok(key)
                    || keys.len() == STORE_MAX
                    || keys.iter().any(|(k, _)| k == key)
                {
                    return None;
                }
                keys.push((key.clone(), v));
                defined += 1;
                continue;
            }
            Instr::Move { dst, src: s } => (dst, *src.get(s as usize)?),
            Instr::LoadInt { dst, val } => (dst, Some(StoreSrc::Bits(Value::int(val).bits()))),
            Instr::LoadNull { dst } => (dst, Some(StoreSrc::Bits(Value::NULL.bits()))),
            Instr::LoadUndefined { dst } => (dst, Some(StoreSrc::Bits(Value::UNDEFINED.bits()))),
            Instr::LoadBool { dst, val } => (dst, Some(StoreSrc::Bits(Value::bool(val).bits()))),
            Instr::LoadConst { dst, idx } => {
                let c = *p.constants.get(idx as usize)?;
                if c.is_heap() && !flat {
                    return None; // a string (an interning sentinel) or a heap constant
                }
                (dst, Some(StoreSrc::Bits(c.bits())))
            }
            Instr::SetProp { obj: 0, name, val, .. } => {
                let key = p.string_constants.get(name as usize)?;
                let v = (*src.get(val as usize)?)?;
                // A store to a field the body defined writes it in place, as
                // one to a property a parent's constructor stored does.
                let own = if flat { keys.len() } else { defined };
                if let Some(i) = keys[..own].iter().position(|(k, _)| k == key) {
                    keys[i].1 = v;
                    continue;
                }
                if !store_key_ok(key) || keys.len() == STORE_MAX || keys.iter().any(|(k, _)| k == key) {
                    return None;
                }
                keys.push((key.clone(), v));
                continue;
            }
            Instr::ReturnUndefined if pc == last && !keys.is_empty() => return Some(keys),
            _ => return None,
        };
        if dst == 0 {
            return None;
        }
        *src.get_mut(dst as usize)? = Some(v?);
    }
    None
}

/// A straight constructor body that computes what it stores, rewritten for an
/// inline at the `new`: its stores into `this` become moves to registers past
/// its own, one per name, and `this` is otherwise not touched. Nothing it does
/// is then visible until the instance is made at the end, so a bail anywhere
/// can run the whole `new` again. The names, and where each value is. A read
/// of a name already stored is that store's register; any other read of
/// `this`, a branch (the instance's shape would depend on it) or a capture
/// (the plan bakes no cells) keeps the body's path.
#[cfg(jit_native)]
fn scan_compute_body(
    p: &crate::bytecode::FuncProto,
    flat: bool,
) -> Option<(Vec<Instr>, Vec<String>, Vec<crate::codegen::NewLaneVal>)> {
    use crate::codegen::NewLaneVal;
    if p.is_generator
        || p.is_async
        || p.lexical_this
        || p.rest_reg.is_some()
        || p.arguments_reg.is_some()
        || !p.upvalues.is_empty()
        || !p.simple_params
    {
        return None;
    }
    let term = p.code.iter().position(|i| matches!(i, Instr::Return { .. } | Instr::ReturnUndefined))?;
    if !matches!(p.code[term], Instr::ReturnUndefined) {
        return None;
    }
    let mut code = Vec::with_capacity(term + 1);
    let mut keys: Vec<String> = Vec::new();
    let mut vals: Vec<NewLaneVal> = Vec::new();
    // Registers holding a constant the leaf subset has no op for.
    let mut known: rustc_hash::FxHashMap<u16, u64> = rustc_hash::FxHashMap::default();
    for ins in &p.code[..term] {
        match *ins {
            Instr::LoadNull { dst } => {
                known.insert(dst, Value::NULL.bits());
            }
            Instr::LoadUndefined { dst } => {
                known.insert(dst, Value::UNDEFINED.bits());
            }
            Instr::Move { dst, src } if known.contains_key(&src) => {
                known.insert(dst, known[&src]);
            }
            Instr::LoadConst { dst, idx } if flat && p.constants.get(idx as usize).is_some_and(|c| c.is_heap()) => {
                known.insert(dst, p.constants[idx as usize].bits());
            }
            Instr::SetProp { obj: 0, name, val, .. } | Instr::DefineField { obj: 0, name, val } => {
                let key = p.string_constants.get(name as usize)?;
                let at = match keys.iter().position(|k| k == key) {
                    Some(at) => at,
                    None => {
                        if !store_key_ok(key) || keys.len() == STORE_MAX {
                            return None;
                        }
                        keys.push(key.clone());
                        vals.push(NewLaneVal::Bits(Value::UNDEFINED.bits()));
                        keys.len() - 1
                    }
                };
                vals[at] = match known.get(&val) {
                    Some(&bits) => NewLaneVal::Bits(bits),
                    None => {
                        let stage = p.reg_count + at as u16;
                        code.push(Instr::Move { dst: stage, src: val });
                        NewLaneVal::Reg(stage)
                    }
                };
            }
            Instr::GetProp { dst, obj: 0, name } => {
                let key = p.string_constants.get(name as usize)?;
                match vals[keys.iter().position(|k| k == key)?] {
                    NewLaneVal::Reg(src) => {
                        code.push(Instr::Move { dst, src });
                        known.remove(&dst);
                    }
                    NewLaneVal::Bits(bits) => {
                        known.insert(dst, bits);
                    }
                    NewLaneVal::Arg(_) => return None,
                }
            }
            Instr::Jump { .. }
            | Instr::JumpIfFalse { .. }
            | Instr::JumpIfTrue { .. }
            | Instr::JumpIfNotLt { .. }
            | Instr::JumpIfNotLe { .. } => return None,
            other => {
                if crate::codegen::instr_uses(&other).iter().any(|r| *r == 0 || known.contains_key(r)) {
                    return None;
                }
                let defs = crate::codegen::splice_body_defs(std::slice::from_ref(&other))?;
                known.retain(|r, _| *r >= 64 || defs & (1u64 << r) == 0);
                code.push(other);
            }
        }
    }
    if keys.is_empty() {
        return None;
    }
    code.push(Instr::ReturnUndefined);
    Some((code, keys, vals))
}

/// No heap index is ever `u32::MAX`, so a lookup of it in `proto_of` misses,
/// as one for an instance not yet made does.
pub(super) const NO_INSTANCE: u32 = u32::MAX;

/// Sites [`Vm::note_new_site`] remembers, at first and at most. Direct-mapped,
/// and doubled when two sites meet: a compile that finds another site in its
/// place plans no lane.
#[cfg(jit_native)]
const NEW_SITES: usize = 64;
#[cfg(jit_native)]
const NEW_SITES_MAX: usize = 4096;

/// Where `key` lives in a table of `len` (a power of two) sites.
#[cfg(jit_native)]
fn new_site_at(key: u64, len: usize) -> usize {
    (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize & (len - 1)
}

/// One remembered `new` site: `(func << 32) | ip` and the callee's bits.
#[cfg(jit_native)]
pub(crate) type NewSite = (u64, u64);

impl<'p> Vm<'p> {
    /// The interpreter ran `new` at this ip of the running function with the
    /// callee `cv`: what a compile of the site plans against.
    #[cfg(jit_native)]
    #[inline(never)]
    pub(crate) fn note_new_site(&mut self, ip: usize, cv: Value) {
        if !cv.is_heap() {
            return;
        }
        let Some(frame) = self.frames.last() else {
            return;
        };
        let key = ((frame.func as u64) << 32) | ip as u64;
        if self.new_sites.is_empty() {
            self.new_sites = vec![(u64::MAX, 0); NEW_SITES];
        }
        let mut at = new_site_at(key, self.new_sites.len());
        while ![u64::MAX, key].contains(&self.new_sites[at].0) && self.new_sites.len() < NEW_SITES_MAX {
            let len = 2 * self.new_sites.len();
            let mut grown = vec![(u64::MAX, 0); len];
            for site in self.new_sites.iter().filter(|s| s.0 != u64::MAX) {
                grown[new_site_at(site.0, len)] = *site;
            }
            self.new_sites = grown;
            at = new_site_at(key, len);
        }
        self.new_sites[at] = (key, cv.bits());
    }

    /// The callee [`Vm::note_new_site`] last saw at a `New`, and the version
    /// its slot has now.
    ///
    /// A guess: what a plan says of it is read from the slot as it is now and
    /// guarded at that version. The note used to keep the version it was made
    /// at and be dropped with it, but compiled code makes no notes, so a class
    /// that changed once after its loop was compiled (its first static write,
    /// its first cached read) lost its sites for good.
    #[cfg(jit_native)]
    pub(super) fn noted_new_site(&self, func_id: u32, ip: usize) -> Option<(u64, u32)> {
        if self.new_sites.is_empty() {
            return None;
        }
        let key = ((func_id as u64) << 32) | ip as u64;
        let (site, bits) = self.new_sites[new_site_at(key, self.new_sites.len())];
        (site == key).then(|| (bits, self.heap.version_of(Value::from_bits(bits).heap_index())))
    }

    /// Plan a lane for each `New` site of `func_id` whose constructor, as last
    /// seen there, only stores its arguments (see [`crate::codegen::NewLanePlan`]).
    #[cfg(jit_native)]
    pub(crate) fn plan_new_lanes(
        &mut self,
        func_id: u32,
        plan: &mut crate::codegen::CrossCallPlan,
        leaf: &mut rustc_hash::FxHashMap<usize, crate::codegen::LeafInlinePlan>,
    ) {
        if !ctor_store_enabled() || !crate::heap::ready_objects_enabled() || self.new_sites.is_empty() {
            return;
        }
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return;
        }
        let code = &self.func(func_id as usize).code;
        let sites: Vec<(usize, u16)> = code
            .iter()
            .enumerate()
            .filter_map(|(ip, i)| match *i {
                Instr::New { argc, .. } => Some((ip, argc)),
                _ => None,
            })
            .collect();
        for (ip, argc) in sites {
            let Some((bits, ver)) = self.noted_new_site(func_id, ip) else {
                continue;
            };
            if let Some(lane) = self.plan_new_lane(bits, ver, argc) {
                if crate::jitlog_enabled() {
                    eprintln!("[new] fn{func_id}@{ip} NEW-LANE {} stores, class {:?}", lane.vals.len(), lane.class);
                }
                plan.entry(ip).or_default().new_lane = Some(Box::leak(Box::new(lane)));
            } else if let Some(body) = self.plan_new_leaf(func_id, bits, ver, argc) {
                if crate::jitlog_enabled() {
                    eprintln!("[new] fn{func_id}@{ip} NEW-LEAF {} ops", body.body.len());
                }
                leaf.insert(ip, body);
            }
        }
    }

    /// An ALLOCATING leaf body for a call of `fid` with `argc` arguments: the
    /// body (`callee_leaf_ok_for_call_alloc`), a lane for each of its `New`s
    /// and the class constant each `LoadClassValue` reads. Every `New` must
    /// have been seen by the interpreter with the class it still holds and
    /// get a store-only lane (`plan_new_lane`); every class must have been
    /// evaluated once. `None` keeps the call. Off under `ZIPP_NO_ALLOC_LEAF`.
    #[cfg(jit_native)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn plan_alloc_leaf(
        &mut self,
        fid: u32,
        argc: u16,
    ) -> Option<(
        Vec<Instr>,
        u64,
        rustc_hash::FxHashMap<usize, &'static crate::codegen::NewLanePlan>,
        rustc_hash::FxHashMap<u32, (u64, crate::codegen::ClassStamp)>,
    )> {
        if !alloc_leaf_enabled()
            || !ctor_store_enabled()
            || !crate::heap::ready_objects_enabled()
            || self.new_sites.is_empty()
        {
            return None;
        }
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return None;
        }
        let callee = self.func(fid as usize);
        let (body, mask) = crate::codegen::callee_leaf_ok_for_call_alloc(callee, argc)?;
        let param_count = callee.param_count;
        let mut inner = rustc_hash::FxHashMap::default();
        let mut classes = rustc_hash::FxHashMap::default();
        for (bi, ins) in body.iter().enumerate() {
            match *ins {
                Instr::LoadClassValue { class_id, .. } => {
                    let v = self.class_value_fixed(class_id)?;
                    classes.insert(class_id, (v.bits(), self.class_stamp(class_id)));
                }
                Instr::New { arg_base, argc: n, .. } => {
                    // The arguments sit in the body's own temporaries, past
                    // `this` and the parameters, so they never alias a
                    // caller argument slot.
                    if n > 0 && arg_base <= param_count {
                        return None;
                    }
                    // The body is the callee's code prefix: a body index is
                    // the callee's ip, which keys the site table.
                    let (bits, ver) = self.noted_new_site(fid, bi)?;
                    let lane = self.plan_new_lane(bits, ver, n)?;
                    if lane.vals.iter().any(|v| matches!(v, crate::codegen::NewLaneVal::Reg(_))) {
                        return None;
                    }
                    inner.insert(bi, &*Box::leak(Box::new(lane)));
                }
                _ => {}
            }
        }
        if inner.is_empty() {
            return None;
        }
        Some((body, mask, inner, classes))
    }

    /// What `new` of the callee `bits` makes: the constructor's fid (for a
    /// class with a parent, its key, [`DERIVED`]), the instance's class
    /// (`u32::MAX` for a plain function's) and its [[Prototype]] if it is a
    /// plain function's.
    #[cfg(jit_native)]
    pub(super) fn new_target(&mut self, bits: u64) -> Option<(u32, u32, Option<u32>)> {
        let cv = Value::from_bits(bits);
        let ci = cv.heap_index();
        if let HeapObj::Class(c) = self.heap.get(ci) {
            if c.parent.is_some() {
                let one_realm = self.obj_realm.is_empty()
                    && self.realm_global_objs.is_empty()
                    && self.get_function_realm(cv) == 0;
                return (one_realm && flat_ctor_enabled()).then_some((DERIVED | ci, ci, None));
            }
            return Some((self.flat_new_class_target(cv)?.0, ci, None));
        }
        let (fid, _closure) = self.ic_plain_fn(cv)?;
        let p = self.func(fid as usize);
        if p.non_constructable
            || p.lexical_this
            || !self.obj_realm.is_empty()
            || !self.realm_global_objs.is_empty()
            || self.get_function_realm(cv) != 0
        {
            return None;
        }
        let proto = self.prototype_of(cv).filter(|&p| self.is_object_value(p))?;
        Some((fid, u32::MAX, Some(proto.heap_index())))
    }

    /// What `scan` finds in the construction `fid` names (a function's body,
    /// or a class with a parent, [`DERIVED`]) for an instance of `class`, and
    /// the classes it then rests on: the function's own body first, then the
    /// class's flat one (`ctor_flat`), then whether it spreads an argument
    /// list. `Err`: a body has yet to be compiled.
    fn scan_construction<R>(
        &mut self,
        fid: u32,
        class: u32,
        scan: impl Fn(&crate::bytecode::FuncProto, bool) -> Option<R>,
    ) -> Result<Option<(R, Vec<(u32, u32)>, bool)>, super::ctor_flat::NotFlat> {
        // (The marks of a class with private methods are in its flat body.)
        if fid & DERIVED == 0 && (class == u32::MAX || !self.class_brands_instances(class)) {
            if let Some(found) = scan(self.func(fid as usize), false) {
                return Ok(Some((found, Vec::new(), false)));
            }
        }
        if class == u32::MAX || !flat_ctor_enabled() {
            return Ok(None);
        }
        let flat = self.flat_construction(class)?;
        Ok(scan(&flat.body, true).map(|found| (found, flat.hops, flat.iterates)))
    }

    /// The stores of the construction `fid` names, for [`Self::ctor_store_new`].
    /// `None`: a body has yet to be compiled.
    fn scan_stores(&mut self, fid: u32, class: u32) -> Option<Option<Stores>> {
        use super::ctor_flat::NotFlat;
        let found = self.scan_construction(fid, class, |p, flat| match scan_store_body(p, flat) {
            Some(keys) => Some((keys, None)),
            None => scan_eval_body(p, flat).map(|(body, keys)| (keys, Some(body))),
        });
        match found {
            Ok(found) => Some(found.map(|((keys, body), chain, iterates)| Stores { keys, body, chain, iterates })),
            Err(NotFlat::Never) => Some(None),
            Err(NotFlat::Later) => None,
        }
    }

    /// The lane for `new` of `bits`, given the `vals` its instance holds under
    /// `keys`: the proof `ctor_store_new` would make for those names now.
    #[cfg(jit_native)]
    pub(super) fn new_lane_proved(
        &mut self,
        bits: u64,
        callee_ver: u32,
        class: u32,
        proto: Option<u32>,
        keys: &[(String, StoreSrc)],
        chain: &[(u32, u32)],
        iterates: bool,
        vals: Vec<crate::codegen::NewLaneVal>,
    ) -> Option<crate::codegen::NewLanePlan> {
        #[cfg(not(feature = "safe-sandbox"))]
        let iter = if iterates { Some(self.array_iter_witness_snap()?) } else { None };
        #[cfg(feature = "safe-sandbox")]
        let iter = None;
        #[cfg(feature = "safe-sandbox")]
        if iterates {
            return None;
        }
        let proof = self.prove_stores(class, proto.unwrap_or(u32::MAX), keys, chain, iterates)?;
        crate::heap::val_slab_class(keys.len())?;
        let mut hops = proof.hops.clone();
        if class != u32::MAX && !hops.contains(&(class, proof.class_ver)) {
            hops.push((class, proof.class_ver));
        }
        Some(crate::codegen::NewLanePlan {
            callee_bits: bits,
            callee_ver,
            epoch: proof.epoch,
            hops,
            iter,
            class: (class != u32::MAX).then_some(class),
            proto,
            shape: proof.shape,
            keys: crate::bytecode::PlanHandle::borrowed_bits(&proof.plan),
            names: keys.iter().map(|(k, _)| k.clone()).collect(),
            vals,
        })
    }

    /// [`Self::plan_new_lanes`] for a callee whose body only stores.
    #[cfg(jit_native)]
    fn plan_new_lane(&mut self, bits: u64, callee_ver: u32, argc: u16) -> Option<crate::codegen::NewLanePlan> {
        use crate::codegen::NewLaneVal;
        let (fid, class, proto) = self.new_target(bits)?;
        let (keys, chain, iterates) = self.scan_construction(fid, class, scan_store_body).ok()??;
        let vals = keys
            .iter()
            .map(|(_, src)| match *src {
                StoreSrc::Arg(a) if a < argc => NewLaneVal::Arg(a),
                StoreSrc::Arg(_) => NewLaneVal::Bits(Value::UNDEFINED.bits()),
                StoreSrc::Bits(b) => NewLaneVal::Bits(b),
                StoreSrc::Reg(r) => NewLaneVal::Reg(r),
            })
            .collect();
        self.new_lane_proved(bits, callee_ver, class, proto, &keys, &chain, iterates, vals)
    }

    /// [`Self::plan_new_lanes`] for a callee whose body computes what it
    /// stores: a leaf inline of the body with the stores staged in registers
    /// past its own, around the lane that makes the instance from them.
    #[cfg(jit_native)]
    fn plan_new_leaf(
        &mut self,
        func_id: u32,
        bits: u64,
        callee_ver: u32,
        argc: u16,
    ) -> Option<crate::codegen::LeafInlinePlan> {
        let (fid, class, proto) = self.new_target(bits)?;
        let ((mut spliced, code, keys, vals), chain, iterates) = self
            .scan_construction(fid, class, |p, flat| {
                scan_compute_body(p, flat).map(|(code, keys, vals)| (p.clone(), code, keys, vals))
            })
            .ok()??;
        spliced.code = code;
        spliced.reg_count += keys.len() as u16;
        let (body, mask) = crate::codegen::callee_leaf_ok_for_call(&spliced, argc)?;
        if mask != 0
            || body.iter().any(|i| {
                matches!(
                    i,
                    Instr::LoadGlobal { .. }
                        | Instr::LoadGlobalOrUndefined { .. }
                        | Instr::StoreGlobal { .. }
                        | Instr::StoreGlobalStrict { .. }
                        | Instr::StoreGlobalResolved { .. }
                )
            })
        {
            return None;
        }
        let stores: Vec<(String, StoreSrc)> = keys.into_iter().map(|k| (k, StoreSrc::Arg(0))).collect();
        let lane = self.new_lane_proved(bits, callee_ver, class, proto, &stores, &chain, iterates, vals)?;
        let reg_window = self.func(func_id as usize).reg_count;
        let mut consts = rustc_hash::FxHashMap::default();
        for ins in &body {
            if let Instr::LoadConst { idx, .. } = *ins {
                match spliced.constants.get(idx as usize) {
                    Some(c) if c.is_number() => {
                        consts.insert(idx, c.bits());
                    }
                    _ => return None,
                }
            }
        }
        let uninit_mask = if crate::codegen::splice_fill_enabled() {
            crate::codegen::splice_uninit_mask(&body, spliced.reg_count as usize, spliced.param_count as usize)
        } else {
            u64::MAX
        };
        let alias_params = match crate::codegen::splice_body_defs(&body) {
            Some(defs) if crate::codegen::splice_alias_enabled() => (0..(argc.min(spliced.param_count) as u64).min(63))
                .filter(|i| defs & (1u64 << (1 + i)) == 0)
                .fold(0u64, |m, i| m | (1u64 << i)),
            _ => 0,
        };
        Some(crate::codegen::LeafInlinePlan {
            callee_bits: bits,
            callee_ver,
            same_proto_fid: None,
            same_proto_guard: crate::vm::helpers_misc::jit_leaf_same_func_proto as *const () as usize,
            this_bits: Value::UNDEFINED.bits(),
            this_reg: None,
            new_lane: Some(Box::leak(Box::new(lane))),
            inner_new: rustc_hash::FxHashMap::default(),
            class_values: rustc_hash::FxHashMap::default(),
            class_guard: None,
            own_method_guard: None,
            prop_shapes: rustc_hash::FxHashMap::default(),
            prop_key_ids: rustc_hash::FxHashMap::default(),
            reg_window,
            callee_reg_count: spliced.reg_count,
            param_count: spliced.param_count,
            default_arg_mask: 0,
            body,
            consts,
            string_constants: spliced.string_constants.clone(),
            nested: rustc_hash::FxHashMap::default(),
            upvals: rustc_hash::FxHashMap::default(),
            upval_vals: rustc_hash::FxHashMap::default(),
            cell_get: crate::vm::helpers_misc::jit_cell_get as *const () as usize,
            cell_set: crate::vm::helpers_misc::jit_cell_set as *const () as usize,
            prop_get: crate::vm::helpers_misc::jit_get_prop_leaf as *const () as usize,
            callee_fid: fid,
            uninit_mask,
            alias_params,
            slot_guard: None,
            direct_global_route_epoch: None,
            typed_lane: None,
            span_code_unit_pred: None,
        })
    }

    /// [`Self::ctor_store_new`] for a compiled `new` of the class with a
    /// parent at heap `class`.
    #[inline]
    pub(crate) fn ctor_store_new_derived(&mut self, class: u32, base: usize, arg_base: u16, argc: u16) -> Option<Value> {
        if !flat_ctor_enabled() {
            return None;
        }
        self.ctor_store_new(DERIVED | class, class, Value::UNDEFINED, base, arg_base, argc)
    }

    /// The interpreter's `new cv(...)` when its constructor's body is one
    /// [`Self::ctor_store_new`] answers, with no frame and no add per field.
    /// `None`, with nothing done, for anything else.
    #[inline]
    pub(crate) fn new_stored(&mut self, cv: Value, base: usize, arg_base: u16, argc: u16) -> Option<Value> {
        if !cv.is_heap() {
            return None;
        }
        let memo = self.new_stored_memo;
        let (fid, class, proto) = if memo.0 == cv.bits()
            && memo.1 == self.heap.version_of(cv.heap_index())
            && self.obj_realm.is_empty()
            && self.realm_global_objs.is_empty()
        {
            (memo.2, memo.3, Value::from_bits(memo.4))
        } else {
            self.new_stored_target(cv)?
        };
        if fid == u32::MAX {
            return None;
        }
        let made = self.ctor_store_new(fid, class, proto, base, arg_base, argc);
        if made.is_none() && self.ctor_stores.get(&fid).is_some_and(|e| e.keys.is_none()) {
            self.new_stored_memo.2 = u32::MAX;
        }
        made
    }

    /// What [`Self::new_stored`] needs of `cv`, remembered for the next `new`:
    /// a write of `F.prototype` moves `F`'s version.
    #[inline(never)]
    fn new_stored_target(&mut self, cv: Value) -> Option<(u32, u32, Value)> {
        let (fid, class, proto) = self.new_target(cv.bits())?;
        let proto = proto.map_or(Value::UNDEFINED, Value::heap);
        self.new_stored_memo = (cv.bits(), self.heap.version_of(cv.heap_index()), fid, class, proto.bits());
        Some((fid, class, proto))
    }

    /// `new` of the store-only constructor body `fid` from compiled code,
    /// for an instance of the class `class` (a base class with no instance
    /// fields) or, for a plain function (`class` = `u32::MAX`), with the
    /// [[Prototype]] `proto`: the finished instance, its stores made from
    /// the arguments in the caller's window (`argc` of them at `arg_base`).
    /// `None`: nothing was done and the caller makes the instance and runs
    /// the body. Never on a metered run (the body's steps are charged).
    pub(crate) fn ctor_store_new(
        &mut self,
        fid: u32,
        class: u32,
        proto: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Option<Value> {
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return None;
        }
        if !ctor_store_enabled() {
            return None;
        }
        // The constructor this served last, while its proof still holds:
        // the instance without the table lookup. Held by two uncounted
        // (`Rc`, not `Arc`) clones across the make: moving the pair out and
        // back dropped the placeholder tuple every time, its drop glue 4% of
        // a construction loop.
        if self.ctor_store_last.0 == fid {
            if let (Some(keys), Some(proof)) = (&self.ctor_store_last.1, &self.ctor_store_last.2) {
                let (keys, proof, body) = (keys.clone(), proof.clone(), self.ctor_store_last.3.clone());
                let proto_idx = if class != u32::MAX {
                    u32::MAX
                } else if proto.is_heap() {
                    proto.heap_index()
                } else {
                    u32::MAX - 1 // no proof is for this
                };
                if proto_idx != u32::MAX - 1 && self.store_proof_holds(&proof, class, proto_idx) {
                    return self.ctor_store_make(&keys, body.as_deref(), &proof, class, proto, base, arg_base, argc);
                }
            }
        }
        // A class's construction read from its chain is read again when one of
        // those classes has moved: its parent may be another now, or its slot
        // another class's. (Two classes one expression made have one
        // constructor, and the body read is for the first of `chain` alone.)
        let reads = match self.ctor_stores.get(&fid) {
            Some(e)
                if e.chain.first().is_some_and(|&(c, _)| c != class)
                    || e.chain.iter().any(|&(h, v)| self.heap.version_of(h) != v) =>
            {
                if e.reads == READS_MAX {
                    return None;
                }
                Some(e.reads + 1)
            }
            Some(_) => None,
            None => Some(0),
        };
        if let Some(reads) = reads {
            let mut entry = CtorStore { reads, ..CtorStore::default() };
            match self.scan_stores(fid, class)? {
                Some(s) => {
                    entry.keys = Some(std::rc::Rc::from(s.keys));
                    entry.body = s.body.map(std::rc::Rc::new);
                    entry.chain = s.chain;
                    entry.iterates = s.iterates;
                }
                None if class != u32::MAX => entry.chain = vec![(class, self.heap.version_of(class))],
                None => {}
            }
            self.ctor_stores.insert(fid, entry);
        }
        let (keys, body, proof) = match self.ctor_stores.get(&fid) {
            Some(e) => (e.keys.clone(), e.body.clone(), e.proof.clone()),
            None => return None,
        };
        let keys = keys?;
        // A plain function's instance always gets its [[Prototype]] recorded
        // (a non-object `prototype` falls back to %Object.prototype% first).
        let proto_idx = if class != u32::MAX {
            u32::MAX
        } else if proto.is_heap() {
            proto.heap_index()
        } else {
            return None;
        };
        let proof = match proof {
            Some(p) if self.store_proof_holds(&p, class, proto_idx) => p,
            _ => {
                let class_ver = if class != u32::MAX { self.heap.version_of(class) } else { 0 };
                let kind = (class, proto_idx, class_ver, self.class_proto_epoch);
                if self.ctor_stores.get(&fid).is_some_and(|e| e.declined == Some(kind)) {
                    return None;
                }
                let (chain, iterates) =
                    self.ctor_stores.get(&fid).map_or((Vec::new(), false), |e| (e.chain.clone(), e.iterates));
                let Some(p) = self.prove_stores(class, proto_idx, &keys, &chain, iterates) else {
                    if let Some(e) = self.ctor_stores.get_mut(&fid) {
                        e.declined = Some(kind);
                    }
                    return None;
                };
                let p = std::rc::Rc::new(p);
                if let Some(e) = self.ctor_stores.get_mut(&fid) {
                    e.proof = Some(p.clone());
                }
                p
            }
        };
        let made = self.ctor_store_make(&keys, body.as_deref(), &proof, class, proto, base, arg_base, argc);
        self.ctor_store_last = (fid, Some(keys), Some(proof), body);
        made
    }

    /// The instance `ctor_store_new` makes once `proof` holds: the stores'
    /// values from the caller's window, born finished, then given its class
    /// or its [[Prototype]]. `None`, with nothing made, when a computing
    /// body meets an operand it cannot evaluate.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn ctor_store_make(
        &mut self,
        keys: &[(String, StoreSrc)],
        body: Option<&StoreBody>,
        proof: &StoreProof,
        class: u32,
        proto: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Option<Value> {
        // The construction the body's call was: a safe point, before the
        // allocation (the arguments are in the caller's window, a root).
        self.maybe_gc();
        let mut vals = [Value::UNDEFINED; STORE_MAX];
        let mut regs = [Value::UNDEFINED; EVAL_REGS];
        if let Some(body) = body {
            for a in 0..body.params.min(argc) {
                regs[a as usize + 1] = self.get(base, arg_base + a);
            }
            if !eval_store_body(&body.ops, &mut regs) {
                return None;
            }
        }
        for (i, (_, src)) in keys.iter().enumerate() {
            vals[i] = match *src {
                StoreSrc::Arg(a) if a < argc => self.get(base, arg_base + a),
                StoreSrc::Arg(_) => Value::UNDEFINED,
                StoreSrc::Bits(b) => Value::from_bits(b),
                StoreSrc::Reg(r) => regs[r as usize],
            };
        }
        // SAFETY: the proof's plan is the VM's own for that shape
        // (`shape_key_plans`), never removed or replaced, and its heap's maps
        // die with it.
        #[cfg(not(feature = "safe-sandbox"))]
        let idx = unsafe { self.heap.alloc_finalized_borrowed(&proof.plan, &vals[..keys.len()], proof.shape) };
        #[cfg(feature = "safe-sandbox")]
        let idx = self.heap.alloc_finalized(&proof.plan, &vals[..keys.len()], proof.shape);
        if class != u32::MAX {
            if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                m.class = Some(class);
            }
            // The mirror names the class (`FID_MIRROR_CLASS`).
            self.heap.note_instance_class(idx, class);
        } else if proto.is_heap() {
            self.proto_of.insert(idx, proto);
        }
        Some(Value::heap(idx))
    }

    /// Whether `p` still proves the stores for a fresh instance of `class`
    /// (or with the [[Prototype]] `proto_idx`).
    fn store_proof_holds(&self, p: &StoreProof, class: u32, proto_idx: u32) -> bool {
        if p.class != class || p.proto != proto_idx || self.class_proto_epoch != p.epoch {
            return false;
        }
        if class != u32::MAX && self.heap.version_of(class) != p.class_ver {
            return false;
        }
        p.hops.iter().all(|&(h, v)| self.heap.version_of(h) == v)
            && (!p.iterates || self.builtin_array_iter_pristine())
    }

    /// The add way's proof, for each stored name in turn, for a fresh
    /// instance: the chain (`class_add_chain` for a class instance; plain
    /// objects from `proto_idx` otherwise, as the store miss helper walks
    /// them) holds no setter, no read-only property and no exotic level for
    /// any of the names. Then the shape the appends reach and its shared key
    /// list, which must exist (a list past the caps keeps the body).
    fn prove_stores(
        &mut self,
        class: u32,
        proto_idx: u32,
        keys: &[(String, StoreSrc)],
        chain: &[(u32, u32)],
        iterates: bool,
    ) -> Option<StoreProof> {
        if !self.deferred_ns_state.is_empty() || (iterates && !self.builtin_array_iter_pristine()) {
            return None;
        }
        let mut hops: Vec<(u32, u32)> = chain.to_vec();
        if class != u32::MAX {
            // Instance fields run on the instance before the body; such a
            // class keeps the body's path. A class's fields are fixed when
            // it is made, so this holds for as long as the proof does. (A
            // flat body has them: `chain` is what it was read from.)
            if chain.is_empty() && self.class_body_fn(Value::heap(class), true).is_some() {
                return None;
            }
            // A class that declares private methods or accessors brands each
            // instance as it is made (`brand_instance`), and an instance born
            // finished would have no brand: `this.#m()` on it threw. A
            // class's brand is fixed when it is made, as its fields are.
            // (A flat body stores the mark.)
            if chain.is_empty() && self.class_brands_instances(class) {
                return None;
            }
            let mut buf = [(0u32, 0u32); 16];
            // (Nothing on the chain has a private element's key.)
            for (k, _) in keys.iter().filter(|(k, _)| !crate::heap::is_priv_key(k)) {
                let n = self.class_add_chain(NO_INSTANCE, class, k, &mut buf)?;
                hops.extend_from_slice(&buf[..n]);
            }
        } else {
            for (k, _) in keys {
                let mut next = proto_idx;
                for depth in 0.. {
                    if next == u32::MAX {
                        break; // a null prototype: the chain's end
                    }
                    if depth == 64 || !self.ic_obj_ok(next) {
                        return None;
                    }
                    hops.push((next, self.heap.version_of(next)));
                    match self.heap.get(next) {
                        HeapObj::Object(m2) if !m2.is_ctor && m2.class.is_none() => {
                            if let Some(i) = m2.pos(k) {
                                let a = m2.attr_at(i);
                                if a.accessor || !a.writable {
                                    return None;
                                }
                                break; // a writable data property: the own add shadows it
                            }
                        }
                        _ => return None, // an exotic level
                    }
                    next = match self.proto_of.get_copied(next) {
                        Some(p) if p.is_heap() => p.heap_index(),
                        Some(_) => u32::MAX,
                        None if self.obj_proto == 0 || next == self.obj_proto => u32::MAX,
                        None => self.obj_proto,
                    };
                }
            }
        }
        crate::cold_sort::sort(&mut hops);
        hops.dedup();
        let mut shape = crate::shape::EMPTY;
        for (k, _) in keys {
            shape = crate::shape::add(shape, k, crate::shape::attr_bits(true, true, true, false));
            if shape == crate::shape::DICT {
                return None;
            }
        }
        let plan = crate::vm::helpers_misc::shape_key_plan(self, shape)?;
        if plan.len() != keys.len() {
            return None;
        }
        Some(StoreProof {
            class,
            proto: proto_idx,
            class_ver: if class != u32::MAX { self.heap.version_of(class) } else { 0 },
            epoch: self.class_proto_epoch,
            iterates,
            hops,
            shape,
            plan,
        })
    }
}
