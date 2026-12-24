//! Static members of classes in the optimizing tier ([`StaticSite`]).
//!
//! Whatever moves, adds, removes or freezes a class's static members steps
//! the class's version, so a site that names one class (`C.n`, `C.n = v`,
//! `C.m()`, `this.n` in a static method) needs one compare of it, and then
//! the member's slot is at an address known when the code is made. A static
//! method is called as the function its slot holds: storing over a function
//! steps the version too (`Vm::class_slot_called`).
//!
//! Which class a site names is only looked up here, from the values the
//! function's registers would have now. The guard is what makes it so.

use super::*;
use crate::bytecode::Instr;
use crate::codegen::StaticSite;

env_off_switch! {
    /// `ZIPP_NO_OPT_STATICS=1`: static members of classes go through the
    /// property caches in the optimizing tier, for an A/B on one binary.
    fn statics_enabled() = "ZIPP_NO_OPT_STATICS"
}

/// What compiled code does with the slots of the classes it names.
#[derive(Default)]
pub(crate) struct StaticUses {
    /// Slots compiled code writes, and those whose function it calls without
    /// loading it, as (class, slot): never both, for the write is a bare store.
    written: rustc_hash::FxHashSet<(u32, u32)>,
    called: rustc_hash::FxHashSet<(u32, u32)>,
    /// The class a static method was found on, and the method, by its
    /// function: what its `this` and its captures are likely to be.
    methods: rustc_hash::FxHashMap<u32, (u32, u64)>,
    /// The classes constructed by a `new` Tier O builds in line, by the
    /// functions that `new` runs: what `new.target` may be there. The last
    /// [`BUILT_MAX`], in the order they were first noted.
    built: rustc_hash::FxHashMap<u32, Vec<u32>>,
}

const BUILT_MAX: usize = 8;

impl StaticUses {
    /// `new` of the class at `class` runs the bodies `fids`.
    pub(crate) fn note_built(&mut self, class: u32, fids: impl Iterator<Item = u32>) {
        for fid in fids {
            let classes = self.built.entry(fid).or_default();
            if !classes.contains(&class) {
                if classes.len() == BUILT_MAX {
                    classes.remove(0);
                }
                classes.push(class);
            }
        }
    }
}

impl<'p> Vm<'p> {
    /// The sites of `code`, `func_id`'s, that name a static member of a
    /// class. The calls among them are put in `consts` too, as the constant
    /// functions they are (`Vm::build_const_prop_plan_for`).
    pub(crate) fn plan_statics(
        &mut self,
        func_id: u32,
        code: &[Instr],
        consts: &mut rustc_hash::FxHashMap<usize, (u32, u32, u64)>,
    ) -> rustc_hash::FxHashMap<usize, StaticSite> {
        let mut out = rustc_hash::FxHashMap::default();
        if !statics_enabled() || self.jit.metered() || self.class_values.is_empty() {
            return out;
        }
        let member = |i: &Instr| matches!(
            i,
            Instr::GetProp { .. } | Instr::SetProp { .. } | Instr::SetPrivate { .. } | Instr::CallMethod { .. }
        );
        if !code.iter().any(member) {
            return out;
        }
        let proto = self.func(func_id as usize);
        let class_of = |vm: &Self, v: Value| {
            (v.is_heap() && matches!(vm.heap.get(v.heap_index()), HeapObj::Class(_))).then(|| v.heap_index())
        };
        let live = self.frames.iter().rev().find(|f| f.func == func_id);
        // (An arrow's is the enclosing function's, which its frame lacks.)
        let mut new_targets: Vec<u32> = live.and_then(|f| class_of(self, f.new_target)).into_iter().collect();
        for &c in self.static_uses.built.get(&func_id).into_iter().flatten() {
            if class_of(self, Value::heap(c)).is_some() && !new_targets.contains(&c) {
                new_targets.push(c);
            }
        }
        let frame = live.map(|f| (f.base, f.closure));
        let method = self.static_uses.methods.get(&func_id).copied();
        let mut regs: Vec<Option<u32>> = vec![None; proto.reg_count as usize];
        if let Some(r) = regs.first_mut() {
            *r = match frame {
                Some((base, _)) => self.regs.get(base).and_then(|&v| class_of(self, v)),
                None => method.map(|(class, _)| class),
            };
        }
        let closure = match (frame, method) {
            (Some((_, c)), _) => (c != NO_CLOSURE).then_some(c),
            (None, m) => m.map(|(_, bits)| Value::from_bits(bits).heap_index()),
        };
        let captured = |vm: &Self, idx: u16| {
            let HeapObj::Closure { upvalues, .. } = vm.heap.get(closure?) else { return None };
            let v = match upvalues {
                crate::heap::Upvals::Vals { len, vals } => *vals[..*len as usize].get(idx as usize)?,
                cells => vm.heap.cell_get(*cells.as_cells()?.get(idx as usize)?),
            };
            class_of(vm, v)
        };
        for (ip, i) in code.iter().enumerate() {
            let (dst, class) = match *i {
                Instr::LoadGlobal { dst, idx } | Instr::LoadGlobalOrUndefined { dst, idx } => {
                    (dst, self.globals.get(idx as usize).and_then(|&v| class_of(self, v)))
                }
                Instr::LoadClassValue { dst, class_id } => (dst, self.class_value_fixed(class_id).map(|v| v.heap_index())),
                Instr::UpvalGet { dst, idx } => (dst, captured(self, idx)),
                Instr::LoadNewTarget { dst } => (dst, new_targets.first().copied()),
                Instr::Move { dst, src } => (dst, regs.get(src as usize).copied().flatten()),
                Instr::GetProp { dst, obj, name } => {
                    let site = self.static_member(func_id, regs.get(obj as usize).copied().flatten(), proto, name);
                    let v = site.as_ref().and_then(|(_, v)| class_of(self, *v));
                    if let Some((mut site, _)) = site {
                        if matches!(ip.checked_sub(1).map(|p| &code[p]), Some(Instr::LoadNewTarget { dst }) if *dst == obj) {
                            let of = |&c: &u32| self.static_member(func_id, Some(c), proto, name).map(|(s, _)| s);
                            site.others = new_targets.iter().skip(1).filter_map(of).collect();
                        }
                        out.insert(ip, site);
                    }
                    (dst, v)
                }
                Instr::SetProp { obj, name, .. } | Instr::SetPrivate { obj, name, .. } => {
                    let class = regs.get(obj as usize).copied().flatten();
                    if let Some((site, v)) = self.static_member(func_id, class, proto, name) {
                        let at = (site.class, site.slot);
                        if self.static_slot_writable(&site)
                            && !self.class_slot_called(v)
                            && !self.static_uses.called.contains(&at)
                        {
                            self.static_uses.written.insert(at);
                            out.insert(ip, site);
                        }
                    }
                    continue;
                }
                Instr::CallMethod { dst, obj, name, .. } => {
                    let class = regs.get(obj as usize).copied().flatten();
                    if let Some((site, v)) = self.static_member(func_id, class, proto, name) {
                        let (holder, _) = site.hops.last().copied().unwrap_or((site.class, 0));
                        let fid = match v.is_heap().then(|| self.heap.get(v.heap_index())) {
                            Some(HeapObj::Func(f) | HeapObj::Closure { func: f, .. }) => *f,
                            _ => u32::MAX,
                        };
                        if fid < crate::heap::FID_MIRROR_FUNC_MAX
                            && (self.is_main_func(fid) || self.loader_module_func(fid))
                            && !self.static_uses.written.contains(&(holder, site.slot))
                        {
                            self.static_uses.called.insert((holder, site.slot));
                            self.static_uses.methods.insert(fid, (site.class, v.bits()));
                            if self.const_props_rooted_fns.insert(v.bits()) {
                                self.jit_const_strings.push(v);
                            }
                            consts.insert(ip, (site.class, site.ver, v.bits()));
                            out.insert(ip, site);
                        }
                    }
                    (dst, None)
                }
                _ => match crate::codegen::result_reg(i) {
                    Some(d) => (d, None),
                    None => continue,
                },
            };
            if let Some(r) = regs.get_mut(dst as usize) {
                *r = class;
            }
        }
        out
    }

    /// The data member `name` names on `class`, its own or one it inherits
    /// from the classes it extends, and its value.
    fn static_member(
        &self,
        func_id: u32,
        class: Option<u32>,
        proto: &crate::bytecode::FuncProto,
        name: u32,
    ) -> Option<(StaticSite, Value)> {
        let class = class?;
        let key = proto.string_constants.get(name as usize)?;
        if crate::vm::is_private_key(key) {
            // Its own, or nothing: a private name is not inherited.
            let slot = self.priv_static_slot(func_id, class, key).filter(|_| self.callable_member_lane_ok(key))?;
            let HeapObj::Class(c) = self.heap.get(class) else { return None };
            let (v, vals) = (c.statics.val_at(slot as usize), c.statics.vals_ptr_raw() as u64);
            let ver = self.heap.version_of(class);
            return Some((StaticSite { class, ver, hops: Box::default(), vals, slot, others: Vec::new() }, v));
        }
        let (bits, vals, slot, n, hops) = self.callable_or_class_ic_read(class, key)?;
        let hops = hops[..n].to_vec().into_boxed_slice();
        let ver = self.heap.version_of(class);
        Some((StaticSite { class, ver, hops, vals, slot, others: Vec::new() }, Value::from_bits(bits)))
    }

    /// Whether `C.key = v` is a plain store into the slot
    /// (`Vm::class_static_data_write`).
    fn static_slot_writable(&self, site: &StaticSite) -> bool {
        site.hops.is_empty()
            && self.arr_props.get(&site.class).is_none()
            && matches!(self.heap.get(site.class), HeapObj::Class(c) if c.statics.attr_at(site.slot as usize).writable)
    }

    /// Whether a class's static slot that holds `v` may be called by compiled
    /// code that has `v` as a constant: a store over it steps the version.
    #[inline]
    pub(crate) fn class_slot_called(&self, v: Value) -> bool {
        v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Func(_) | HeapObj::Closure { .. })
    }
}
