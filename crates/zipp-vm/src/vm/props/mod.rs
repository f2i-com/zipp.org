#![allow(unused_imports)]
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

/// ToPropertyDescriptor in (value, get, set, writable, enumerable,
/// configurable) order. None means absent, distinct from present undefined.
pub(crate) type PropertyDescriptor = (
    Option<Value>,
    Option<Value>,
    Option<Value>,
    Option<bool>,
    Option<bool>,
    Option<bool>,
);

// submodules (split out of the former monolithic props.rs)
mod array_len;
mod define;
mod descriptors;
mod enumerate;
mod member;
pub(crate) mod proxy_ops;

pub(crate) use enumerate::{KeyValueFront, KEY_VALUE_FRONT_SLOTS};
pub(crate) use proxy_ops::{TrapFront, TRAP_FRONT_SLOTS};
pub(crate) use member::{
    ChainHit, ChainSlot, ClassLookup, ClassMemberSlot, CHAIN_CACHE_SLOTS, CLASS_MEMBER_CACHE_SLOTS,
};
