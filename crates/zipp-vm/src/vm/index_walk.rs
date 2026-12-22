//! The element walk of an Array builtin, leaving out the runs of indices the
//! array does not hold.
//!
//! `forEach`, `map`, `reduce`, `slice`, `concat` and `flat` ask HasProperty of
//! every index below `length`. A sparse array answers "no" to nearly all of
//! them: three elements in a length of a million were a million questions.
//! Where the answer is provably "no" (`Vm::hole_index_absent`'s proof), the
//! next index worth asking about is read off the dense store and the side
//! table's keys instead.
//!
//! Nothing is remembered across a callback. Every present index is read live,
//! and the next one is searched for only after an absent answer, so an element
//! that a callback adds, deletes or redefines is seen as the per-index walk
//! sees it.

use super::*;
use crate::heap::HeapObj;
use crate::value::Value;
use std::cell::Cell;

/// `concat` reached result index `at`: the source indices before it were
/// absent, holes in a result built here and nothing to define on a species
/// target.
pub(crate) fn concat_gap(target: Option<Value>, out: &mut Vec<Value>, n: &mut usize, at: usize) {
    if target.is_none() {
        out.resize(at, Value::HOLE);
    }
    *n = at;
}

/// The steps of one walk over `from..end`, upward or (`down`) from `end - 1`.
pub(crate) struct IndexWalk {
    from: u64,
    end: u64,
    down: bool,
    /// How many indices the walk has passed.
    step: Cell<u64>,
    /// Absent answers since the last search (see `Vm::skip_absent`).
    asked: Cell<usize>,
}

impl IndexWalk {
    pub(crate) fn new(from: u64, end: u64, down: bool) -> IndexWalk {
        IndexWalk { from, end, down, step: Cell::new(0), asked: Cell::new(0) }
    }

    /// The indices, each taken when the loop asks for it: an absent answer in
    /// the loop's body moves the walk on.
    pub(crate) fn indices(&self) -> impl Iterator<Item = u64> + '_ {
        std::iter::from_fn(move || {
            let s = self.step.get();
            if s >= self.end.saturating_sub(self.from) {
                return None;
            }
            self.step.set(s + 1);
            Some(if self.down { self.end - 1 - s } else { self.from + s })
        })
    }

    /// Continue at index `k`, or stop.
    fn go_to(&self, k: Option<u32>) {
        self.step.set(match k {
            None => u64::MAX,
            Some(k) if self.down => self.end - 1 - u64::from(k),
            Some(k) => u64::from(k) - self.from,
        });
    }
}

impl<'p> Vm<'p> {
    /// [`Vm::array_iter_get_u64`] for the index `walk` is at. An absent answer
    /// moves the walk past the indices that are absent with it.
    pub(crate) fn array_walk_get(
        &mut self,
        this: Value,
        k: u64,
        walk: &IndexWalk,
    ) -> Result<Option<Value>, Thrown> {
        let got = self.array_iter_get_u64(this, k)?;
        if got.is_none() {
            self.skip_absent(this, k, walk);
        }
        Ok(got)
    }

    /// Index `k` was absent: move `walk` to the nearest index the array may
    /// hold. Only for a real Array that nothing but its own store and side
    /// table can give an index to; any other receiver is asked index by index.
    fn skip_absent(&self, this: Value, k: u64, walk: &IndexWalk) {
        if self.array_proto_has_index || !this.is_heap() || !crate::codegen::hole_absent_fast_enabled() {
            return;
        }
        let idx = this.heap_index();
        let (HeapObj::Array(items), Ok(k)) = (self.heap.get(idx), u32::try_from(k)) else {
            return;
        };
        if self.proto_of.contains_key(&idx) || self.arguments_objs.contains_key(&idx) {
            return;
        }
        // One search reads every key of the side table, so it waits until the
        // walk has asked in proportion: many elements a short way apart cost
        // the per-index walk, not that times the number of keys.
        let table = self.arr_props.get(&idx).filter(|m| m.has_element_key());
        if let Some(m) = table {
            walk.asked.set(walk.asked.get() + 1);
            if walk.asked.get() * 16 < m.slot_len() {
                return;
            }
            walk.asked.set(0);
        }
        let dense = |i: &usize| !items[*i].is_hole();
        let next = if walk.down {
            let Some(from) = k.checked_sub(1) else {
                return;
            };
            let keyed = table.and_then(|m| m.nearest_element(from, true));
            let lo = keyed.map_or(0, |i| i as usize + 1);
            (lo..items.len().min(k as usize)).rev().find(dense).map(|i| i as u32).or(keyed)
        } else {
            let keyed = table.and_then(|m| m.nearest_element(k + 1, false));
            let hi = keyed.map_or(items.len(), |i| items.len().min(i as usize));
            (k as usize + 1..hi).find(dense).map(|i| i as u32).or(keyed)
        };
        walk.go_to(next.filter(|&n| u64::from(n) >= walk.from));
    }
}
