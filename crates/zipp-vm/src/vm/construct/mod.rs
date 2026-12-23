#![allow(unused_imports)]
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

// submodules (split out of the former monolithic construct.rs)
mod construct;
mod inherit;
mod iterate;
mod modules_dispose;

#[cfg(jit_native)]
pub(crate) use iterate::GenIterProof;
pub(crate) use iterate::{GenNextProof, IterProtoProof};
#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
pub(crate) use iterate::ArrayIterWitness;
#[cfg(jit_native)]
pub(crate) use inherit::instanceof_memo_on;
