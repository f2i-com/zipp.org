//! What a compiled `recv.name(...)` that reaches a builtin remembers of it.
//!
//! The caches a method call asks first hold functions of the program, which a
//! frame is made for. A builtin was found by asking all of them, then the
//! dispatcher of each receiver kind, then the chain: 30 to 50 ns around a
//! `Math.random()` or a `date.getTime()` of one or two. The site keeps the
//! builtin with what proves its next receiver finds the same one.
use super::*;
use crate::vm::helpers_num2::civil_from_days;
use crate::vm::native;

const SITES: usize = 512;
const LEVELS: usize = 3;
const LAYOUTS: usize = 4;
const MS_PER_DAY: i64 = 86_400_000;
/// No object's.
const NO_LAYOUT: u32 = u32::MAX;

/// The steps answered where the call is made: none runs code of the program,
/// makes an object or throws.
#[derive(Clone, Copy, PartialEq)]
enum Quick {
    No,
    Random,
    HasOwn,
    /// `getTime` and `valueOf`.
    DateTime,
    /// A field of a Date, numbered as `date_parts` orders them.
    DateField(u8),
}

impl Quick {
    fn of(id: u16) -> Self {
        match id {
            native::MATH_RANDOM => return Quick::Random,
            native::PROTO_HAS_OWN => return Quick::HasOwn,
            _ => {}
        }
        let Some((name, 6, _)) = native::proto_method(id) else {
            return Quick::No;
        };
        let Some(field) = name.strip_prefix("getUTC").or_else(|| name.strip_prefix("get")) else {
            return if name == "valueOf" { Quick::DateTime } else { Quick::No };
        };
        Quick::DateField(match field {
            "Time" => return Quick::DateTime,
            "FullYear" => 0,
            "Month" => 1,
            "Date" => 2,
            "Hours" => 3,
            "Minutes" => 4,
            "Seconds" => 5,
            "Milliseconds" => 6,
            "Day" => 7,
            _ => return Quick::No,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NativeSite {
    /// The site: function and instruction, and the constant that names the
    /// method. No function has the instruction `u32::MAX`.
    fip: u64,
    name: u32,
    id: u16,
    quick: Quick,
    /// The levels read to find the builtin, each with its version, the one
    /// that holds it last: `levels[0]` is the receiver itself where `own`,
    /// else the receiver's [[Prototype]].
    n: u8,
    own: bool,
    levels: [(u32, u32); LEVELS],
    /// The builtin's place in its holder, and what is there.
    slot: u32,
    bits: u64,
    callee_ver: u32,
    /// The layouts of ordinary objects with no such property of their own,
    /// and where the next goes.
    shapes: [u32; LAYOUTS],
    next: u8,
}

impl NativeSite {
    const EMPTY: Self = NativeSite {
        fip: u64::MAX,
        name: 0,
        id: 0,
        quick: Quick::No,
        n: 0,
        own: false,
        levels: [(0, 0); LEVELS],
        slot: 0,
        bits: 0,
        callee_ver: 0,
        shapes: [NO_LAYOUT; LAYOUTS],
        next: 0,
    };

    #[inline]
    fn index(fip: u64) -> usize {
        let h = ((fip >> 32) as u32).wrapping_mul(0x9E37_79B1) ^ fip as u32;
        (h ^ (h >> 16)) as usize & (SITES - 1)
    }
}

impl<'p> Vm<'p> {
    /// `recv.key(...)` of the site `(fip, name)`, when it is the builtin that
    /// the site remembers; the result, or the sentinel of a throw. `None`,
    /// with nothing done, for any other call.
    #[inline]
    pub(crate) fn native_site_call(
        &mut self,
        fip: u64,
        name: u32,
        recv: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Option<u64> {
        let at = NativeSite::index(fip);
        let site = self.native_sites.get(at)?;
        if site.fip != fip || site.name != name {
            return None;
        }
        let (id, quick) = (site.id, site.quick);
        if let Some(shape) = self.native_site_holds(site, recv)? {
            let site = &mut self.native_sites[at];
            site.shapes[site.next as usize % LAYOUTS] = shape;
            site.next = site.next.wrapping_add(1);
        }
        let answer = match quick {
            Quick::No => None,
            Quick::Random => Some(self.math_random()),
            Quick::HasOwn if argc != 0 => {
                let key = self.get(base, arg_base);
                match self.has_own_str_fast(recv, key) {
                    None => self.has_own_index_fast(recv, key),
                    found => found,
                }
                .map(Value::bool)
            }
            Quick::HasOwn => None,
            Quick::DateTime | Quick::DateField(_) => match self.heap.get(recv.heap_index()) {
                HeapObj::Date(ms) => {
                    let ms = *ms;
                    Some(match quick {
                        Quick::DateField(f) if !ms.is_nan() => self.date_field(ms, f),
                        _ => Value::num(ms),
                    })
                }
                _ => None,
            },
        };
        if let Some(v) = answer {
            return Some(v.bits());
        }
        if self.at_call_cap() {
            self.osr_deopt_exempt = true;
            return Some(crate::codegen::SELF_CALL_DEOPT);
        }
        self.maybe_gc();
        if let (true, Some((method, 2, _))) = (recv.is_number(), native::proto_method(id)) {
            let r = self.with_argv(base, arg_base, argc, |vm, argv| vm.number_method(recv, method, argv));
            return Some(self.jit_native_result(r.map(|v| v.unwrap_or(Value::UNDEFINED))));
        }
        Some(self.jit_call_held_native(id, recv, base, arg_base, argc))
    }

    /// Whether `recv` still finds the builtin that `site` holds (`Some`), and
    /// a layout to remember of it: one not met here, of an object that has no
    /// such property of its own.
    #[inline]
    fn native_site_holds(&self, site: &NativeSite, recv: Value) -> Option<Option<u32>> {
        let mut unmet = None;
        let first = if site.own {
            recv.is_heap().then(|| recv.heap_index())?
        } else {
            let (first, shape) = self.native_site_proto(recv)?;
            if !site.shapes.contains(&shape) {
                let recv = recv.is_heap().then(|| recv.heap_index())?;
                let HeapObj::Object(m) = self.heap.get(recv) else {
                    return None;
                };
                if self.native_name_own(site, m) {
                    return None;
                }
                unmet = Some(shape);
            }
            first
        };
        let levels = &site.levels[..site.n as usize];
        let (top, holder) = (levels.first()?, levels.last()?);
        (top.0 == first
            && levels.iter().all(|&(at, ver)| self.heap.version_of(at) == ver)
            && matches!(self.heap.get(holder.0), HeapObj::Object(m)
                if m.val_get(site.slot as usize).is_some_and(|v| v.bits() == site.bits))
            && self.heap.version_of(Value::from_bits(site.bits).heap_index()) == site.callee_ver
            && self.native_quick_ok())
        .then_some(unmet)
    }

    /// Whether `m` has the property that `site` names.
    #[inline(never)]
    fn native_name_own(&self, site: &NativeSite, m: &crate::heap::ObjMap) -> bool {
        let f = self.func((site.fip >> 32) as usize);
        let key = f.string_constants.get(site.name as usize);
        key.is_none_or(|key| crate::vm::ic::own_pos_in(&self.own_slot_cache, m, key).is_some())
    }

    /// The [[Prototype]] of a receiver that has nothing of its own but what
    /// its layout says, and that layout: an ordinary object's, or `DICT` for a
    /// Date or a Number, which has none. `None` for any other receiver.
    #[inline]
    fn native_site_proto(&self, recv: Value) -> Option<(u32, u32)> {
        if recv.is_number() {
            return (self.num_proto != 0).then_some((self.num_proto, crate::shape::DICT));
        }
        if !recv.is_heap() {
            return None;
        }
        let idx = recv.heap_index();
        let (usual, shape) = match self.heap.get(idx) {
            HeapObj::Object(m) if m.class.is_none() && !m.is_ctor && m.shape_guardable() && self.ic_obj_ok(idx) => {
                (self.obj_proto, m.shape())
            }
            HeapObj::Date(_) if self.arr_props.is_empty() || !self.arr_props.has(idx) => {
                (self.date_proto, crate::shape::DICT)
            }
            _ => return None,
        };
        let first = match self.proto_of.get_copied(idx) {
            Some(p) if p.is_heap() => p.heap_index(),
            Some(_) => return None,
            None => usual,
        };
        (first != 0 && first != idx).then_some((first, shape))
    }

    /// Remember the builtin that `recv.key` finds for the site `(fip, name)`,
    /// for [`Self::native_site_call`]; false, and nothing remembered, when it
    /// finds none that way.
    #[inline(never)]
    pub(crate) fn native_site_fill(&mut self, fip: u64, name: u32, recv: Value, key: &str) -> bool {
        // An object's own `toString` and its kin the dispatcher answers.
        if !(recv.is_number() || recv.is_heap() && !matches!(key, "toString" | "valueOf" | "toLocaleString" | "toJSON"))
            || !self.native_quick_ok()
            || !self.deferred_ns_state.is_empty()
            || self.active_realm.is_some()
        {
            return false;
        }
        let own = recv.is_heap()
            && matches!(self.heap.get(recv.heap_index()), HeapObj::Object(m)
                if m.class.is_none() && self.ic_obj_ok(recv.heap_index()) && m.pos(key).is_some());
        let (mut at, shape) = if own {
            (recv.heap_index(), crate::shape::DICT)
        } else {
            match self.native_site_proto(recv) {
                Some(first) => first,
                None => return false,
            }
        };
        let mut site = NativeSite { fip, name, own, next: 1, ..NativeSite::EMPTY };
        site.shapes[0] = shape;
        loop {
            let HeapObj::Object(m) = self.heap.get(at) else {
                return false;
            };
            if site.n as usize == LEVELS || !self.ic_obj_ok(at) || m.class.is_some() || m.is_ctor && !own {
                return false;
            }
            site.levels[site.n as usize] = (at, self.heap.version_of(at));
            site.n += 1;
            if let Some(slot) = m.pos(key) {
                let f = m.val_at(slot);
                if m.is_accessor_at(slot) || !f.is_heap() || self.is_htmldda_index(f.heap_index()) {
                    return false;
                }
                let HeapObj::Native(id) = *self.heap.get(f.heap_index()) else {
                    return false;
                };
                site.id = id;
                site.quick = Quick::of(id);
                site.slot = slot as u32;
                site.bits = f.bits();
                site.callee_ver = self.heap.version_of(f.heap_index());
                break;
            }
            at = match self.proto_of.get_copied(at) {
                Some(p) if p.is_heap() => p.heap_index(),
                Some(_) => return false,
                None if at == self.obj_proto => return false,
                None => self.obj_proto,
            };
        }
        if self.native_sites.is_empty() {
            self.native_sites = vec![NativeSite::EMPTY; SITES];
        }
        self.native_sites[NativeSite::index(fip)] = site;
        true
    }

    /// Field `f` of the time `ms`, which is a number, as `date_parts` gives
    /// it. The last day's year, month and date are kept: finding them takes
    /// several divisions, and a program that reads one reads the others.
    fn date_field(&mut self, ms: f64, f: u8) -> Value {
        let total = ms.floor() as i64;
        let day = total.div_euclid(MS_PER_DAY);
        let rem = total.rem_euclid(MS_PER_DAY) as i32;
        Value::int(match f {
            3 => rem / 3_600_000,
            4 => rem / 60_000 % 60,
            5 => rem / 1000 % 60,
            6 => rem % 1000,
            7 => ((day.rem_euclid(7) + 4) % 7) as i32,
            _ => {
                if self.date_day.0 != day {
                    let (y, m, d) = civil_from_days(day);
                    self.date_day = (day, [y as i32, m as i32 - 1, d as i32]);
                }
                self.date_day.1[f as usize]
            }
        })
    }
}
