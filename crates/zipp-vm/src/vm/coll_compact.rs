//! Dropping the slots of a Map's or Set's deleted entries.
//!
//! `delete` and `clear` leave a tombstone in the entry's slot rather than
//! shift the ones after it, so a walk that is under way keeps its place. The
//! place is a bare number: a register of a `for-of` (which a suspended
//! generator saves with its frame), an iterator object's `index`, a local of
//! `forEach`. Nothing records those walks, so slots could not be moved under
//! them, and a collection that gained and lost entries kept a slot for every
//! entry it had ever had: a Map holding a thousand live keys grew by sixteen
//! bytes for each key that passed through it.
//!
//! So a walk's place is an entry's NUMBER. Entries are numbered in insertion
//! order and an entry keeps its number for life. Until a collection is first
//! compacted a slot's number is its position and [`Vm::coll_numbers`] has no
//! entry for it; afterwards the table maps the two. Walks convert at the
//! points where user code can run between two steps ([`Vm::coll_slot`] and
//! [`Vm::coll_number`], one emptiness test while no collection has been
//! compacted), and everything else keeps working in slots.
//!
//! A compaction follows at least as many deletions as it moves entries, so a
//! deletion still costs O(1) amortized.

use super::Vm;
use crate::heap::HeapObj;
use crate::value::Value;
use std::cell::Cell;

/// Fewest tombstones worth a compaction.
const COMPACT_MIN_DEAD: usize = 64;

/// Numbers past this are not given out: a cursor is a JS number (exact to
/// 2^53) and a `usize`. A collection that reached it keeps its slots.
const MAX_NUMBER: usize = if usize::BITS == 64 { 1 << 53 } else { usize::MAX >> 1 };

/// The entry numbers of a compacted Map or Set (see the module docs).
pub(crate) struct CollNumbers {
    /// The numbers of the first `kept.len()` slots, ascending: the entries
    /// the last compaction moved.
    kept: Vec<usize>,
    /// A slot at or past `kept.len()` has number `slot + shift`.
    shift: usize,
    /// The slot the last walk step answered with, which is where the next
    /// one asks.
    hint: Cell<usize>,
}

impl CollNumbers {
    fn after(kept: Vec<usize>, shift: usize) -> Self {
        Self { kept, shift, hint: Cell::new(0) }
    }

    /// The number of `slot`, or the one its entry would get.
    #[inline]
    fn number(&self, slot: usize) -> usize {
        self.hint.set(slot);
        match self.kept.get(slot) {
            Some(&n) => n,
            None => slot + self.shift,
        }
    }

    /// The first slot whose number is `number` or more.
    fn slot(&self, number: usize) -> usize {
        let n = self.kept.len();
        if number >= n + self.shift {
            return number - self.shift;
        }
        let h = self.hint.get();
        if h <= n && (h == 0 || self.kept[h - 1] < number) && (h == n || self.kept[h] >= number) {
            return h;
        }
        self.kept.partition_point(|&k| k < number)
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        self.kept.capacity() * std::mem::size_of::<usize>()
    }
}

/// The cursor a positional loop keeps in a register, as a number.
#[inline]
fn cursor_number(v: Value) -> usize {
    if v.is_int() {
        v.as_int().max(0) as usize
    } else if v.is_double() {
        v.as_f64() as usize
    } else {
        0
    }
}

/// `Vm::iter_pair`: the array's bits (0: none) and its elements' address,
/// which stays while nothing but the steps knows the array. `repr(C)`:
/// `<stub:iter_live>` reads both.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct IterPair {
    pub(crate) bits: u64,
    pub(crate) buf: u64,
}

impl IterPair {
    /// Whether `v` is that array.
    pub(crate) fn is(&self, v: Value) -> bool {
        self.bits == v.bits()
    }
}

impl<'p> Vm<'p> {
    /// The slot where the walk of Map or Set `idx` standing at `number` goes
    /// on. It may be a tombstone, or one past the last slot.
    #[inline]
    pub(crate) fn coll_slot(&self, idx: u32, number: usize) -> usize {
        if self.coll_numbers.is_empty() {
            return number;
        }
        self.coll_numbers.get(&idx).map_or(number, |n| n.slot(number))
    }

    /// The number a walk of Map or Set `idx` keeps to go on at `slot`.
    #[inline]
    pub(crate) fn coll_number(&self, idx: u32, slot: usize) -> usize {
        if self.coll_numbers.is_empty() {
            return slot;
        }
        self.coll_numbers.get(&idx).map_or(slot, |n| n.number(slot))
    }

    /// The first live slot at or after `slot` in `keys`, the keys of Map or
    /// Set `idx`, or its length: the dead prefix is passed in one move.
    #[inline]
    pub(crate) fn coll_live_slot(&self, idx: u32, keys: &[Value], mut slot: usize) -> usize {
        if keys.get(slot).is_some_and(|k| k.is_hole()) {
            slot = slot.max(self.coll_dead_prefix(idx));
            while keys.get(slot).is_some_and(|k| k.is_hole()) {
                slot += 1;
            }
        }
        slot
    }

    /// One step of a walk of Map or Set `idx` during which user code may run
    /// between steps: the next live entry at or after `cursor` (0 to begin),
    /// which moves past it. A Set's entry is its value twice.
    #[inline]
    pub(crate) fn coll_next(&self, idx: u32, cursor: &mut usize) -> Option<(Value, Value)> {
        let (keys, vals): (&[Value], &[Value]) = match self.heap.get(idx) {
            HeapObj::Map { keys, vals } => (keys, vals),
            HeapObj::Set(items) => (items, items),
            _ => return None,
        };
        // Most steps: slots that are numbers, and a live entry at the cursor.
        if self.coll_numbers.is_empty() {
            if let (Some(&k), Some(&v)) = (keys.get(*cursor), vals.get(*cursor)) {
                if !k.is_hole() {
                    *cursor += 1;
                    return Some((k, v));
                }
            }
        }
        self.coll_next_live(idx, keys, vals, cursor)
    }

    /// [`Vm::coll_next`] past a tombstone, in a renumbered collection, or at the
    /// end.
    #[cold]
    #[inline(never)]
    fn coll_next_live(
        &self,
        idx: u32,
        keys: &[Value],
        vals: &[Value],
        cursor: &mut usize,
    ) -> Option<(Value, Value)> {
        let slot = self.coll_live_slot(idx, keys, self.coll_slot(idx, *cursor));
        let entry = (*keys.get(slot)?, *vals.get(slot)?);
        *cursor = self.coll_number(idx, slot + 1);
        Some(entry)
    }

    /// A positional loop's step over `it`, whose register holds `cursor`:
    /// `None` when `it` is no Map or Set, `Some(None)` at the end, else the
    /// value the loop binds and the register's next content. `pair` as in
    /// [`Vm::iter_pair`].
    #[inline]
    pub(crate) fn coll_loop_step(&mut self, it: Value, cursor: Value, pair: bool) -> Option<Option<(Value, Value)>> {
        let idx = it.heap_index();
        // Most steps: slots that are numbers, and a live entry at the cursor.
        let at = if cursor.is_int() && cursor.as_int() < i32::MAX && self.coll_numbers.is_empty() {
            cursor.as_int()
        } else {
            -1
        };
        let entry = match self.heap.get(idx) {
            HeapObj::Set(items) => match items.get(at as usize) {
                Some(&v) if !v.is_hole() => return Some(Some((v, Value::int(at + 1)))),
                _ => None,
            },
            HeapObj::Map { keys, vals } => match (keys.get(at as usize), vals.get(at as usize)) {
                (Some(&k), Some(&v)) if !k.is_hole() => Some((k, v, Value::int(at + 1))),
                _ => None,
            },
            _ => return None,
        };
        let (k, v, next) = match entry {
            Some(entry) => entry,
            None => {
                let mut number = cursor_number(cursor);
                let Some((k, v)) = self.coll_next(idx, &mut number) else {
                    return Some(None);
                };
                let next = super::helpers_numeric::len_value(number);
                if matches!(self.heap.get(idx), HeapObj::Set(_)) {
                    return Some(Some((k, next)));
                }
                (k, v, next)
            }
        };
        Some(Some((self.iter_pair(k, v, pair), next)))
    }

    /// The `[k, v]` an iterator's step answers with. For a consumer that takes
    /// it apart at once (`reuse`: `Instr::IterNext`'s `pair`) it is one array,
    /// filled anew each time. That array is made after a collection and given
    /// up before the next, so it is young whenever it is written and the
    /// writes need no barrier.
    pub(crate) fn iter_pair(&mut self, k: Value, v: Value, reuse: bool) -> Value {
        if reuse && self.iter_pair.bits != 0 {
            let pair = Value::from_bits(self.iter_pair.bits);
            let idx = pair.heap_index();
            if self.heap.array_overwrite_present(idx, 0, k) && self.heap.array_overwrite_present(idx, 1, v) {
                return pair;
            }
        }
        let mut pair = self.heap.take_arr_buf(2);
        pair.push(k);
        pair.push(v);
        let idx = self.heap.alloc_array_settled(pair);
        let pair = Value::heap(idx);
        if reuse && self.realm_global_objs.is_empty() {
            self.iter_pair = IterPair { bits: pair.bits(), buf: 0 };
            // Compiled code reads the pair, and writes it, where it lies.
            #[cfg(jit_native)]
            {
                self.heap.repair_arr_mirror(idx);
                self.iter_pair.buf = self.heap.arr_mirror_base(idx);
            }
        }
        pair
    }

    /// Whether `f` is the `next` of the built-in iterators.
    #[inline]
    pub(crate) fn is_iter_next(&self, f: Value) -> bool {
        f.is_heap() && matches!(self.heap.get(f.heap_index()), HeapObj::Native(super::native::ITER_NEXT))
    }

    /// One step of iterator object `it`, whose `next` is the intrinsic, over
    /// a dense Array, a Map or a Set: `None`, nothing done, for any other or
    /// for an entry that is not simply there, `Some(None)` at the end.
    /// `pair` as in [`Vm::iter_pair`].
    pub(crate) fn iter_live_step(&mut self, it: u32, pair: bool) -> Option<Option<Value>> {
        let HeapObj::Iterator { live: Some((coll, kind)), index, .. } = *self.heap.get(it) else {
            return None;
        };
        if !self.realm_global_objs.is_empty() {
            return None;
        }
        let entry = match self.heap.get(coll) {
            HeapObj::Array(items) => {
                if (!self.array_js_len.is_empty() && self.array_js_len.has(coll))
                    || (!self.arr_props.is_empty() && self.arr_props.has(coll))
                    || (!self.arguments_objs.is_empty() && self.arguments_objs.has(coll))
                {
                    return None;
                }
                items.get(index).map(|&v| (Value::num(index as f64), v, v))
            }
            HeapObj::Map { keys, vals } if self.coll_numbers.is_empty() => {
                keys.get(index).map(|&k| (k, vals.get(index).copied().unwrap_or(Value::HOLE), k))
            }
            HeapObj::Set(items) if self.coll_numbers.is_empty() => items.get(index).map(|&v| (v, v, v)),
            _ => return None,
        };
        // (The end stays the end, whatever is added later.)
        let (step, index) = match entry {
            Some((_, _, present)) if present.is_hole() => return None,
            Some((k, v, _)) => {
                let value = match kind {
                    0 => k,
                    1 => v,
                    _ => self.iter_pair(k, v, pair),
                };
                (Some(value), index + 1)
            }
            None => (None, usize::MAX),
        };
        if let HeapObj::Iterator { index: i, .. } = self.heap.get_mut(it) {
            *i = index;
        }
        Some(step)
    }

    /// Whether something keeps slots, or slot counts, of the program's
    /// collections across a deletion: the Python runtime's caches take an
    /// unchanged length for "no key was added".
    #[inline]
    fn coll_slots_pinned(&self) -> bool {
        #[cfg(feature = "python")]
        {
            self.py_rt.is_some()
        }
        #[cfg(not(feature = "python"))]
        {
            false
        }
    }

    /// `delete(key)` on Map or Set `idx`: whether there was an entry.
    pub(crate) fn coll_delete(&mut self, idx: u32, key: Value) -> bool {
        let Some(slot) = self.coll_find(idx, key) else {
            return false;
        };
        let slots = match self.heap.get_mut(idx) {
            HeapObj::Map { keys, vals } => {
                keys[slot] = Value::HOLE;
                vals[slot] = Value::UNDEFINED;
                keys.len()
            }
            HeapObj::Set(items) => {
                items[slot] = Value::HOLE;
                items.len()
            }
            _ => return false,
        };
        self.heap.version_step(idx);
        // The other entries keep their slots, so only this one leaves the
        // index.
        let live = self.coll_index_remove(idx, key, slot);
        if live.is_some_and(|live| slots - live > live.max(COMPACT_MIN_DEAD)) {
            self.coll_compact(idx);
        }
        true
    }

    /// `clear()` on Map or Set `idx`. A long one is emptied for good; a
    /// short one keeps its slots as tombstones, which the entries added
    /// next follow.
    pub(crate) fn coll_clear(&mut self, idx: u32) {
        let slots = match self.heap.get(idx) {
            HeapObj::Map { keys, .. } => keys.len(),
            HeapObj::Set(items) => items.len(),
            _ => return,
        };
        let from = self.coll_dead_prefix(idx).min(slots);
        match self.heap.get_mut(idx) {
            HeapObj::Map { keys, vals } => {
                // The slots below the dead prefix are tombstones already.
                keys[from..].fill(Value::HOLE);
                vals[from..].fill(Value::UNDEFINED);
            }
            HeapObj::Set(items) => items[from..].fill(Value::HOLE),
            _ => return,
        }
        self.heap.version_step(idx);
        // Keep later lookups on the empty index instead of scanning the old
        // tombstones after each clear/add cycle.
        self.coll_index_clear(idx, slots);
        if slots > COMPACT_MIN_DEAD {
            self.coll_compact(idx);
        }
    }

    /// Move the live entries of Map or Set `idx` together, and record their
    /// numbers. No key moves relative to another, and no user code runs.
    #[cold]
    #[inline(never)]
    fn coll_compact(&mut self, idx: u32) {
        if self.coll_slots_pinned() {
            return;
        }
        let keys: &[Value] = match self.heap.get(idx) {
            HeapObj::Map { keys, .. } => keys,
            HeapObj::Set(items) => items,
            _ => return,
        };
        let slots = keys.len();
        let live = keys.iter().filter(|k| !k.is_hole()).count();
        // The number the next entry gets.
        let next = self.coll_number(idx, slots);
        if next >= MAX_NUMBER || slots >= u32::MAX as usize {
            return;
        }
        if live == 0 {
            // A worklist between two rounds: only the next number is left.
            match self.heap.get_mut(idx) {
                HeapObj::Map { keys, vals } => {
                    keys.clear();
                    vals.clear();
                    trim(keys);
                    trim(vals);
                }
                HeapObj::Set(items) => {
                    items.clear();
                    trim(items);
                }
                _ => return,
            }
            self.coll_index_clear(idx, 0);
            self.coll_numbers.insert(idx, CollNumbers::after(Vec::new(), next));
            return;
        }
        let old = self.coll_numbers.remove(&idx);
        let number_of = |slot: usize| old.as_ref().map_or(slot, |n| n.number(slot));
        // Each old slot's new one, for the index.
        let mut moved = vec![u32::MAX; slots];
        let mut kept = Vec::new();
        let mut place = |slot: usize| {
            moved[slot] = kept.len() as u32;
            kept.push(number_of(slot));
        };
        match self.heap.get_mut(idx) {
            HeapObj::Map { keys, vals } => {
                for slot in 0..slots {
                    if !keys[slot].is_hole() {
                        place(slot);
                    }
                }
                compact_slots(vals, |slot| !keys[slot].is_hole());
                keys.retain(|k| !k.is_hole());
                trim(keys);
                trim(vals);
            }
            HeapObj::Set(items) => {
                for slot in 0..slots {
                    if !items[slot].is_hole() {
                        place(slot);
                    }
                }
                items.retain(|v| !v.is_hole());
                trim(items);
            }
            _ => return,
        }
        debug_assert_eq!(kept.len(), live);
        let shift = next - live;
        // Survivors that are the newest entries (a queue's) are numbered by
        // the shift alone.
        if kept.first().is_none_or(|&first| first == shift) {
            kept = Vec::new();
        }
        kept.shrink_to_fit();
        self.coll_numbers.insert(idx, CollNumbers::after(kept, shift));
        self.coll_index_moved(idx, &moved, live);
    }
}

/// Drop the elements of `items` whose old position `keep` declines.
fn compact_slots(items: &mut Vec<Value>, keep: impl Fn(usize) -> bool) {
    let mut slot = 0;
    items.retain(|_| {
        let k = keep(slot);
        slot += 1;
        k
    });
}

/// Give back the store of a collection that has shrunk to a small part of
/// it. Room for as many entries again stays, for the ones to come.
fn trim(items: &mut Vec<Value>) {
    if items.capacity() / 4 > items.len().max(COMPACT_MIN_DEAD / 2) {
        items.shrink_to(items.len() * 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers and slots agree in both directions, at every boundary and
    /// whatever the hint was left at.
    #[test]
    fn numbers_and_slots_are_inverse() {
        let n = CollNumbers {
            kept: vec![3, 4, 9, 20],
            shift: 21,
            hint: Cell::new(0),
        };
        // (number asked, slot expected): the first entry at or after it.
        let want = [
            (0, 0),
            (3, 0),
            (4, 1),
            (5, 2),
            (9, 2),
            (10, 3),
            (20, 3),
            (21, 4),
            (24, 4),
            (25, 4),
            (26, 5),
            (40, 19),
        ];
        for hint in 0..8 {
            for (number, slot) in want {
                n.hint.set(hint);
                assert_eq!(n.slot(number), slot, "number {number} with the hint at {hint}");
            }
        }
        for slot in 0..10 {
            assert_eq!(n.slot(n.number(slot)), slot);
        }
    }
}
