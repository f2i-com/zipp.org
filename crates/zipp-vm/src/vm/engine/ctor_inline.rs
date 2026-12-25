//! Constructions the optimizing tier builds in line ([`CtorInline`]).
//!
//! [`Vm::plan_ctor_inline`] reads what `new` of a class runs: its levels, from
//! the class itself to the base of its chain, each level's constructor and
//! field initializers, and the methods they call on `this`. The names those
//! bodies store, in the order they first store them, are the finished
//! instance's keys, and the proof `ctor_store` makes for a body that only
//! stores is made for them: nothing on the chain intercepts a store of one.
//! Tier O then writes the bodies into the caller with the instance's fields
//! as values and allocates it, finished, at the end.
//!
//! Only the shape of the construction is settled here. Which ops the bodies
//! may hold is the builder's to say (`codegen::opt::build`), and it declines a
//! body whose stores do not come to these names in this order.

use super::ctor_flat::NotFlat;
use super::ctor_store::StoreSrc;
use super::*;
use crate::codegen::{CtorBody, CtorInline, CtorLevel};

env_off_switch! {
    /// `ZIPP_NO_OPT_CTOR_INLINE=1`: the optimizing tier calls every
    /// constructor its allocation lane does not answer, for an A/B on one binary.
    fn ctor_inline_enabled() = "ZIPP_NO_OPT_CTOR_INLINE"
}

/// Classes on one chain, at most.
const LEVELS_MAX: usize = 8;
/// Ops of one body, and bodies one inside another (a method that calls a
/// method), at most.
const BODY_MAX: usize = 64;
const DEPTH_MAX: usize = 3;

/// [`Vm::plan_ctor_inline`]'s answer for a callee's bits: its slot's version
/// and the class epoch it was made at.
pub(crate) type CtorInlineMemo = (u32, u32, Option<&'static CtorInline>);

/// What the bodies store and call, found on the way through them.
#[derive(Default)]
struct Found {
    names: Vec<String>,
    methods: Vec<(String, CtorBody)>,
    /// `CtorInline::privs`.
    privs: Vec<(u32, String, String)>,
}

impl<'p> Vm<'p> {
    /// The construction the `New` at `ip` of `func_id` last ran, for Tier O.
    pub(crate) fn plan_ctor_inline(&mut self, func_id: u32, ip: usize) -> Option<&'static CtorInline> {
        if !ctor_inline_enabled() || !crate::heap::ready_objects_enabled() {
            return None;
        }
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return None;
        }
        let (bits, ver) = self.noted_new_site(func_id, ip)?;
        if let Some(&(v, epoch, plan)) = self.ctor_inlines.get(&bits) {
            let holds = |p: &CtorInline| p.lane.hops.iter().all(|&(h, v)| self.heap.version_of(h) == v);
            if v == ver && epoch == self.class_proto_epoch && plan.is_none_or(holds) {
                return plan;
            }
        }
        let plan = match self.read_ctor_inline(bits, ver) {
            Ok(p) => Some(&*Box::leak(Box::new(p))),
            Err(NotFlat::Never) => None,
            Err(NotFlat::Later) => return None,
        };
        if crate::jitlog_enabled() {
            let made = plan.map_or(0, |p| p.lane.names.len());
            eprintln!("[new] fn{func_id}@{ip} NEW-INLINE {} {made} fields", if plan.is_some() { "plan" } else { "none" });
        }
        self.ctor_inlines.insert(bits, (ver, self.class_proto_epoch, plan));
        plan
    }

    fn read_ctor_inline(&mut self, bits: u64, ver: u32) -> Result<CtorInline, NotFlat> {
        let (fid, class, proto) = self.new_target(bits).ok_or(NotFlat::Never)?;
        let mut levels = Vec::new();
        let mut chain = Vec::new();
        if class == u32::MAX {
            // A plain function: its one body.
            if proto.is_none() {
                return Err(NotFlat::Never);
            }
            let body = CtorBody { fid, bits };
            levels.push(CtorLevel { body: Some(body), written: true, derived: false, fields: None, mark: None });
        } else {
            let mut cur = class;
            loop {
                let HeapObj::Class(c) = self.heap.get(cur) else {
                    return Err(NotFlat::Never);
                };
                // As `flat_level`: a decorated class, `extends null` or a
                // constructor whose [[Prototype]] was set is constructed by
                // the general path, and a class with no constructor of its
                // own has its fields for a body.
                if c.dec.is_some()
                    || c.extends_null
                    || (c.parent.is_some() && self.proto_of.has(cur))
                    || levels.len() == LEVELS_MAX
                {
                    return Err(NotFlat::Never);
                }
                let (written, parent) = (c.has_explicit_ctor, c.parent);
                let (has_body, has_fields) = (c.ctor.is_some(), c.field_thunk.is_some());
                let derived = written && parent.is_some();
                if has_fields && !derived {
                    return Err(NotFlat::Never);
                }
                chain.push((cur, self.heap.version_of(cur)));
                let body = if has_body { Some(self.ctor_body(cur, false)?) } else { None };
                let fields = if has_fields { Some(self.ctor_body(cur, true)?) } else { None };
                let mark = self.priv_mark_key(cur).ok_or(NotFlat::Never)?.map(|k| k.to_string());
                levels.push(CtorLevel { body, written, derived, fields, mark });
                match parent {
                    Some(p) => cur = p,
                    None => break,
                }
            }
        }
        let mut found = Found::default();
        self.ctor_level_names(class, &levels, 0, &mut found)?;
        let stores: Vec<(String, StoreSrc)> = found.names.into_iter().map(|k| (k, StoreSrc::Arg(0))).collect();
        let lane = self
            .new_lane_proved(bits, ver, class, proto, &stores, &chain, false, Vec::new())
            .ok_or(NotFlat::Never)?;
        // The guards name their slots by a 32-bit offset.
        let far = |slot: u32| i32::try_from(u64::from(slot) * 8).is_err();
        if far(bits as u32) || proto.is_some_and(far) || lane.hops.iter().any(|&(h, _)| far(h)) {
            return Err(NotFlat::Never);
        }
        // The compiled code names the prototype in the table itself
        // (`Emit::new_inst`).
        if let Some(p) = lane.proto {
            self.proto_of.note_fresh(p);
        }
        Ok(CtorInline { lane, levels, methods: found.methods, privs: found.privs })
    }

    /// The constructor of the class at `class`, or its field initializers.
    fn ctor_body(&mut self, class: u32, fields: bool) -> Result<CtorBody, NotFlat> {
        let f = self.class_body_fn(Value::heap(class), fields).ok_or(NotFlat::Never)?;
        let (fid, _) = self.ic_plain_fn(f).ok_or(NotFlat::Never)?;
        Ok(CtorBody { fid, bits: f.bits() })
    }

    /// The names levels `at` and up store, in order.
    fn ctor_level_names(
        &mut self,
        class: u32,
        levels: &[CtorLevel],
        at: usize,
        found: &mut Found,
    ) -> Result<(), NotFlat> {
        let Some(level) = levels.get(at) else {
            return Ok(());
        };
        if !level.derived {
            self.ctor_level_names(class, levels, at + 1, found)?;
            found.names.extend(level.mark.clone());
        }
        if let Some(body) = level.body {
            self.ctor_body_names(class, levels, at, body, found, &mut Vec::new())?;
        }
        Ok(())
    }

    /// The key of the private field `body` names `name`, noted for the
    /// builder.
    fn ctor_field_key(&mut self, body: CtorBody, name: &str, found: &mut Found) -> Result<String, NotFlat> {
        let key = self.priv_field_key(Value::from_bits(body.bits).heap_index(), name).ok_or(NotFlat::Never)?;
        if !found.privs.iter().any(|(f, n, _)| *f == body.fid && n == name) {
            found.privs.push((body.fid, name.to_string(), key.to_string()));
        }
        Ok(key.to_string())
    }

    /// The names the function `body` stores on `this`: a level's body, or a
    /// method one calls on `this` (`callers`: the methods around it).
    fn ctor_body_names(
        &mut self,
        class: u32,
        levels: &[CtorLevel],
        at: usize,
        body: CtorBody,
        found: &mut Found,
        callers: &mut Vec<u32>,
    ) -> Result<(), NotFlat> {
        let fid = body.fid;
        let p: &'p crate::bytecode::FuncProto = self.func(fid as usize);
        if matches!(p.code.first(), Some(Instr::LazyCompile)) {
            return Err(NotFlat::Later);
        }
        if p.is_generator
            || p.is_async
            || p.lexical_this
            || p.rest_reg.is_some()
            || p.arguments_reg.is_some()
            || p.args_count_only
            || p.code.len() > BODY_MAX
            || callers.len() == DEPTH_MAX
            || callers.contains(&fid)
        {
            return Err(NotFlat::Never);
        }
        callers.push(fid);
        for ins in &p.code {
            match *ins {
                Instr::SetProp { obj: 0, name, .. } | Instr::DefineField { obj: 0, name, .. } => {
                    let key = &p.string_constants[name as usize];
                    let key = if crate::vm::is_private_key(key) {
                        self.ctor_field_key(body, key, found)?
                    } else if !super::ctor_store::store_key_ok(key) || crate::heap::is_priv_key(key) {
                        return Err(NotFlat::Never);
                    } else {
                        key.clone()
                    };
                    if !found.names.contains(&key) {
                        found.names.push(key);
                    }
                }
                // Only a field that is there can be assigned or read.
                Instr::SetPrivate { obj: 0, name, .. } | Instr::GetProp { obj: 0, name, .. }
                    if crate::vm::is_private_key(&p.string_constants[name as usize]) =>
                {
                    let key = self.ctor_field_key(body, &p.string_constants[name as usize], found)?;
                    if !found.names.contains(&key) {
                        return Err(NotFlat::Never);
                    }
                }
                Instr::SuperCtor { .. } if levels[at].derived && callers.len() == 1 => {
                    self.ctor_level_names(class, levels, at + 1, found)?;
                    found.names.extend(levels[at].mark.clone());
                    if let Some(fields) = levels[at].fields {
                        self.ctor_body_names(class, levels, at, fields, found, &mut Vec::new())?;
                    }
                }
                Instr::CallMethod { obj: 0, name, .. } => {
                    let key = &p.string_constants[name as usize];
                    if class == u32::MAX || crate::vm::is_private_key(key) || found.names.contains(key) {
                        return Err(NotFlat::Never);
                    }
                    let method = match self.class_member_lookup(super::ctor_store::NO_INSTANCE, class, key) {
                        crate::vm::props::ClassLookup::Method(v) => v,
                        _ => return Err(NotFlat::Never),
                    };
                    let (mfid, _) = self.ic_plain_fn(method).ok_or(NotFlat::Never)?;
                    let body = CtorBody { fid: mfid, bits: method.bits() };
                    if !found.methods.iter().any(|(k, _)| k == key) {
                        found.methods.push((key.clone(), body));
                    }
                    self.ctor_body_names(class, levels, at, body, found, callers)?;
                }
                _ => {}
            }
        }
        callers.pop();
        Ok(())
    }
}
