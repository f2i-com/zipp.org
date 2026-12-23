//! SPIKE: the AArch64 back end of the shared JIT emitters.
//!
//! Every tier writes its body in one low-level instruction language, the
//! x86-64 subset `dynasm!` puts in a byte buffer. On x86-64 those bytes run
//! as they are. Here they are decoded (about 120 instruction shapes; any
//! other one declines the body, which then stays interpreted) and lowered
//! to A64, one body at a time, with whole-body flag liveness.
//!
//! Registers (x86 -> A64):
//!   rcx rdx r8 r9 -> x0..x3 (win64 and AAPCS64 argument order agree)
//!   rax r10 r11   -> x8 x9 x10
//!   rbx rbp rsi rdi r12..r15 -> x19..x26 (callee-saved on both sides)
//!   rsp -> x28, a plain register: `sp` is kept 16 bytes under it, so an
//!   8-byte push never writes below it. As on x86-64, rsp is a multiple of 16
//!   where a helper is called, and so is `sp`: the processor checks it at
//!   every access through `sp`, which only the helpers make.
//!   xmm0..5 -> v0..v5, xmm6..13 -> v8..v15, xmm14/15 -> v16/v17
//!   x13..x17, v31 are the lowering's scratch. x18 is never touched.
//!   x27 and x29 hold the tags of a heap value and an int, for the compares.
//!
//! A body is entered from Rust only through [`enter`], and leaves to Rust
//! helpers through `native_call`. Between bodies the return address is in
//! memory at `[x28]`, as on x86-64, and `bl`/`ret` keep the predictor right.

const NONE: u8 = 0xff;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rm {
    R(u8),
    M { b: u8, x: u8, s: u8, d: i32 },
    /// rip-relative: the x86 offset it names.
    Rip(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum K {
    Alu(u8), AluM(u8), AluI(u8), Test, TestI,
    Mov, MovM, MovI, MovRI, Lea, Movzx(u8), Movsx(u8),
    Inc, Dec, Neg, Not, ShiftI(u8), ShiftC(u8), Imul, ImulI, Idiv, Div, Cqo, Cdqe,
    Push, Pop, Jcc(u8), Jmp, JmpR, JmpLit, Call, CallR, Ret, Set(u8), Cmov(u8),
    BtI(u8), BtR(u8), Xchg, Nop, Ud, Bsf, Bsr, Lzcnt, Tzcnt, Popcnt, Bswap, Pref, LockInc,
    XfromR, RfromX, FLoad, FStore, FMovAll, FMovLow, FArith(u8), Ucomi, CvtSi, CvtTSi, CvtF, Round,
    VLog(u8), VAdd64, VSub64, Zip64, Zip32, Pshufd, LoadHi, StoreHi, CmpF, Vmisc(u8),
    PArith(u8), PCvtUp, PCvtDn, PZip(u8), PShlI, PShrI,
}

#[derive(Clone, Copy, Debug)]
pub struct I {
    pub off: u32,
    pub next: u32,
    pub k: K,
    /// Operand size (or the float size for the SSE forms).
    pub sz: u8,
    pub r: u8,
    /// Flags read, and flags no longer readable after it.
    us: u8,
    ki: u8,
    pub rm: Rm,
    pub imm: i64,
}

/// Why a body is declined. One word, so that results stay in registers.
pub struct E(Box<String>);
impl From<String> for E { #[cold] fn from(s: String) -> E { E(Box::new(s)) } }
impl From<&str> for E { #[cold] fn from(s: &str) -> E { E(Box::new(s.into())) } }
impl std::fmt::Display for E { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) } }
type Res<T> = Result<T, E>;

/// Bytes an instruction may be read past its end: decoding runs on a copy with this much zero padding.
pub const PAD: usize = 16;
struct Rd { c: *const u8, p: usize }
impl Rd {
    // SAFETY (all four): `decode`'s caller pads the code by PAD bytes and no instruction is longer.
    #[inline(always)]
    fn u8(&mut self) -> u8 { let v = unsafe { *self.c.add(self.p) }; self.p += 1; v }
    #[inline(always)]
    fn i8(&mut self) -> i64 { self.u8() as i8 as i64 }
    #[inline(always)]
    fn i32(&mut self) -> i64 { let v = unsafe { self.c.add(self.p).cast::<i32>().read_unaligned() }; self.p += 4; v as i64 }
    #[inline(always)]
    fn i16(&mut self) -> i64 { let v = unsafe { self.c.add(self.p).cast::<i16>().read_unaligned() }; self.p += 2; v as i64 }
    #[inline(always)]
    fn i64(&mut self) -> i64 { let v = unsafe { self.c.add(self.p).cast::<i64>().read_unaligned() }; self.p += 8; v }
    /// ModRM: (reg, rm); a rip operand holds the raw displacement.
    #[inline]
    fn modrm(&mut self, rex: u8) -> (u8, Rm) {
        let m = self.u8();
        let (md, reg, rm) = (m >> 6, ((m >> 3) & 7) | ((rex & 4) << 1), m & 7);
        if md == 3 { return (reg, Rm::R(rm | ((rex & 1) << 3))); }
        let (mut b, mut x, mut s) = (rm | ((rex & 1) << 3), NONE, 0);
        let mut nobase = false;
        if rm == 4 {
            let sib = self.u8();
            s = sib >> 6;
            let xi = ((sib >> 3) & 7) | ((rex & 2) << 2);
            if xi != 4 { x = xi; } else { s = 0; }
            b = (sib & 7) | ((rex & 1) << 3);
            if sib & 7 == 5 && md == 0 { nobase = true; }
        } else if rm == 5 && md == 0 {
            let d = self.i32();
            return (reg, Rm::Rip(d as i32 as u32));
        }
        let d = match md { 1 => self.i8(), 2 => self.i32(), _ if nobase => self.i32(), _ => 0 } as i32;
        if nobase { b = NONE; }
        (reg, Rm::M { b, x, s, d })
    }
}

// The common forms, by table: a big `match` costs a misprediction per instruction.
#[derive(Clone, Copy)]
struct D { k: K, f: u16, sz: u8, us: u8, ki: u8 }
const SLOW: u16 = 1; // left to `decode_slow`
const MRM: u16 = 2;
const GRP: u16 = 4; // the ModRM reg field picks the operation: AluI, or ShiftI with SHI
const SHI: u16 = 8;
const OPR: u16 = 16; // the register is in the opcode
const I8: u16 = 32;
const I32: u16 = 64;
const IMOV: u16 = 128; // imm32 zero-extended, or imm64
const REL: u16 = 256;
const HIB: u16 = 512; // a byte register operand (reg and rm)
const HIR: u16 = 1024; // a byte register operand (rm only)

const fn dk(k: K, f: u16, sz: u8) -> D { D { k, f, sz, us: uses(k), ki: kills(k) } }
const fn one(op: u8) -> D {
    match op {
        0x00..=0x3f => match op & 7 {
            0 => dk(K::AluM(op >> 3), MRM | HIB, 1), 1 => dk(K::AluM(op >> 3), MRM, 0),
            2 => dk(K::Alu(op >> 3), MRM | HIB, 1), 3 => dk(K::Alu(op >> 3), MRM, 0),
            4 => dk(K::AluI(op >> 3), I8, 1), 5 => dk(K::AluI(op >> 3), I32, 0),
            _ => dk(K::Nop, SLOW, 0),
        },
        0x50..=0x57 => dk(K::Push, OPR, 8), 0x58..=0x5f => dk(K::Pop, OPR, 8),
        0x63 => dk(K::Movsx(4), MRM, 0),
        0x69 => dk(K::ImulI, MRM | I32, 0), 0x6b => dk(K::ImulI, MRM | I8, 0),
        0x70..=0x7f => dk(K::Jcc(op & 15), I8 | REL, 0),
        0x80 => dk(K::AluI(0), MRM | GRP | I8 | HIR, 1), 0x81 => dk(K::AluI(0), MRM | GRP | I32, 0), 0x83 => dk(K::AluI(0), MRM | GRP | I8, 0),
        0x84 => dk(K::Test, MRM | HIB, 1), 0x85 => dk(K::Test, MRM, 0),
        0x88 => dk(K::MovM, MRM | HIB, 1), 0x89 => dk(K::MovM, MRM, 0), 0x8a => dk(K::Mov, MRM | HIB, 1), 0x8b => dk(K::Mov, MRM, 0),
        0x8d => dk(K::Lea, MRM, 0),
        0xb8..=0xbf => dk(K::MovRI, OPR | IMOV, 0),
        0xc1 => dk(K::ShiftI(0), MRM | GRP | SHI | I8, 0),
        0xc3 => dk(K::Ret, 0, 0),
        0xc6 => dk(K::MovI, MRM | I8 | HIR, 1), 0xc7 => dk(K::MovI, MRM | I32, 0),
        0xe8 => dk(K::Call, I32 | REL, 0), 0xe9 => dk(K::Jmp, I32 | REL, 0), 0xeb => dk(K::Jmp, I8 | REL, 0),
        _ => dk(K::Nop, SLOW, 0),
    }
}
const fn two(op: u8) -> D {
    match op {
        0x40..=0x4f => dk(K::Cmov(op & 15), MRM, 0),
        0x80..=0x8f => dk(K::Jcc(op & 15), I32 | REL, 0),
        0xaf => dk(K::Imul, MRM, 0),
        0xb6 => dk(K::Movzx(1), MRM | HIR, 0), 0xb7 => dk(K::Movzx(2), MRM, 0),
        0xbe => dk(K::Movsx(1), MRM | HIR, 0), 0xbf => dk(K::Movsx(2), MRM, 0),
        _ => dk(K::Nop, SLOW, 0),
    }
}
static ONE: [D; 256] = { let mut t = [dk(K::Nop, SLOW, 0); 256]; let mut i = 0; while i < 256 { t[i] = one(i as u8); i += 1; } t };
static TWO: [D; 256] = { let mut t = [dk(K::Nop, SLOW, 0); 256]; let mut i = 0; while i < 256 { t[i] = two(i as u8); i += 1; } t };

/// The instruction at `at`. `c` is followed by at least [`PAD`] readable bytes.
/// # Safety
/// See above; `at < c.len()`.
#[inline(always)]
pub unsafe fn decode(c: &[u8], at: usize) -> Res<I> {
    let mut r = Rd { c: c.as_ptr(), p: at };
    let mut op = r.u8();
    let mut rex = 0;
    if op & 0xf0 == 0x40 { rex = op; op = r.u8(); }
    let d = if op == 0x0f { &TWO[r.u8() as usize] } else { &ONE[op as usize] };
    let f = d.f;
    if f & SLOW != 0 { return decode_slow(c, at); }
    let w = rex & 8 != 0;
    let mut i = I { off: at as u32, next: 0, k: d.k, sz: if d.sz != 0 { d.sz } else if w { 8 } else { 4 }, r: 0, us: d.us, ki: d.ki, rm: Rm::R(0), imm: 0 };
    if f & MRM != 0 {
        (i.r, i.rm) = r.modrm(rex);
        if f & GRP != 0 {
            let o = i.r & 7;
            i.r = 0;
            if f & SHI != 0 { i.k = K::ShiftI(o); i.ki = kills(i.k); } else { i.k = K::AluI(o); i.us = uses(i.k); }
        }
        if f & (HIB | HIR) != 0 && rex == 0 && ((f & HIB != 0 && i.r & 12 == 4) || matches!(i.rm, Rm::R(4..=7))) { return decode_slow(c, at); }
    } else if f & OPR != 0 { i.r = (op & 7) | ((rex & 1) << 3); }
    if f & I8 != 0 {
        i.imm = r.i8();
        if f & SHI != 0 { i.imm &= if w { 63 } else { 31 }; }
    } else if f & I32 != 0 { i.imm = r.i32(); }
    else if f & IMOV != 0 { i.imm = if w { r.i64() } else { r.i32() & 0xffff_ffff }; }
    if r.p > c.len() { return Err(bad_at(c, at, "eof")); }
    i.next = r.p as u32;
    if f & REL != 0 { i.imm += i.next as i64; }
    if let Rm::Rip(x) = i.rm { i.rm = Rm::Rip(i.next.wrapping_add(x)); }
    Ok(i)
}

/// Every form, by `match`.
/// # Safety
/// As [`decode`].
#[inline(never)]
pub unsafe fn decode_slow(c: &[u8], at: usize) -> Res<I> {
    let mut r = Rd { c: c.as_ptr(), p: at };
    let (mut o16, mut f2, mut f3, mut lock, mut rex, mut a32) = (false, false, false, false, 0u8, false);
    let op = loop {
        match r.u8() {
            0x66 => o16 = true,
            0xf2 => f2 = true,
            0xf3 => f3 = true,
            0xf0 => lock = true,
            0x2e | 0x3e => {}
            0x67 => a32 = true,
            b if b & 0xf0 == 0x40 => { rex = b; break r.u8(); }
            b => break b,
        }
    };
    let w = rex & 8 != 0;
    let osz: u8 = if w { 8 } else if o16 { 2 } else { 4 };
    let mut i = I { off: at as u32, next: 0, k: K::Nop, sz: osz, r: 0, us: 0, ki: 0, rm: Rm::R(0), imm: 0 };
    let bad = |what: &str| -> E { bad_at(c, at, what) };
    let immz = |r: &mut Rd| if osz == 2 { r.i16() } else { r.i32() };
    if lock && !(op == 0xff) { return Err(bad("lock")); }
    macro_rules! mrm { () => {{ let (a, b) = r.modrm(rex); i.r = a; i.rm = b; }}; }
    let mut bytes_regs = false; // operands include byte registers
    match op {
        0x00..=0x3f if op & 7 < 6 => {
            let o = op >> 3;
            match op & 7 {
                0 => { mrm!(); i.k = K::AluM(o); i.sz = 1; bytes_regs = true; }
                1 => { mrm!(); i.k = K::AluM(o); }
                2 => { mrm!(); i.k = K::Alu(o); i.sz = 1; bytes_regs = true; }
                3 => { mrm!(); i.k = K::Alu(o); }
                4 => { i.k = K::AluI(o); i.sz = 1; i.imm = r.i8(); }
                _ => { i.k = K::AluI(o); i.imm = immz(&mut r); }
            }
        }
        0x50..=0x57 => { i.k = K::Push; i.r = (op & 7) | ((rex & 1) << 3); i.sz = 8; }
        0x58..=0x5f => { i.k = K::Pop; i.r = (op & 7) | ((rex & 1) << 3); i.sz = 8; }
        0x63 => { mrm!(); i.k = K::Movsx(4); }
        0x69 => { mrm!(); i.k = K::ImulI; i.imm = immz(&mut r); }
        0x6b => { mrm!(); i.k = K::ImulI; i.imm = r.i8(); }
        0x70..=0x7f => { i.k = K::Jcc(op & 15); i.imm = r.i8(); }
        0x80 => { mrm!(); i.k = K::AluI(i.r & 7); i.sz = 1; bytes_regs = true; i.r = 0; i.imm = r.i8(); }
        0x81 => { mrm!(); i.k = K::AluI(i.r & 7); i.r = 0; i.imm = immz(&mut r); }
        0x83 => { mrm!(); i.k = K::AluI(i.r & 7); i.r = 0; i.imm = r.i8(); }
        0x84 => { mrm!(); i.k = K::Test; i.sz = 1; bytes_regs = true; }
        0x85 => { mrm!(); i.k = K::Test; }
        0x87 => { mrm!(); i.k = K::Xchg; }
        0x88 => { mrm!(); i.k = K::MovM; i.sz = 1; bytes_regs = true; }
        0x89 => { mrm!(); i.k = K::MovM; }
        0x8a => { mrm!(); i.k = K::Mov; i.sz = 1; bytes_regs = true; }
        0x8b => { mrm!(); i.k = K::Mov; }
        0x8d => { mrm!(); i.k = K::Lea; }
        0x90 if rex & 1 == 0 => i.k = K::Nop,
        0x90..=0x97 => { i.k = K::Xchg; i.rm = Rm::R((op & 7) | ((rex & 1) << 3)); }
        0x98 => i.k = K::Cdqe,
        0x99 => i.k = K::Cqo,
        0xa8 => { i.k = K::TestI; i.sz = 1; i.imm = r.i8(); }
        0xa9 => { i.k = K::TestI; i.imm = immz(&mut r); }
        0xb0..=0xb7 => { i.k = K::MovI; i.sz = 1; bytes_regs = true; i.rm = Rm::R((op & 7) | ((rex & 1) << 3)); i.imm = r.i8(); }
        0xb8..=0xbf => {
            i.k = K::MovRI; i.r = (op & 7) | ((rex & 1) << 3);
            i.imm = if w { r.i64() } else if o16 { return Err(bad("mov16")) } else { r.i32() & 0xffff_ffff };
        }
        0xc0 | 0xc1 | 0xd0..=0xd3 => {
            mrm!();
            let o = i.r & 7; i.r = 0;
            if op & 1 == 0 { i.sz = 1; bytes_regs = true; }
            match op {
                0xc0 | 0xc1 => { i.k = K::ShiftI(o); i.imm = r.i8() & if w { 63 } else { 31 }; }
                0xd0 | 0xd1 => { i.k = K::ShiftI(o); i.imm = 1; }
                _ => i.k = K::ShiftC(o),
            }
        }
        0xc3 => i.k = K::Ret,
        0xc6 => { mrm!(); i.k = K::MovI; i.sz = 1; bytes_regs = true; i.imm = r.i8(); }
        0xc7 => { mrm!(); i.k = K::MovI; i.imm = immz(&mut r); }
        0xcc => i.k = K::Ud,
        0xe8 => { i.k = K::Call; i.imm = r.i32(); }
        0xe9 => { i.k = K::Jmp; i.imm = r.i32(); }
        0xeb => { i.k = K::Jmp; i.imm = r.i8(); }
        0xf6 | 0xf7 => {
            mrm!();
            let o = i.r & 7; i.r = 0;
            if op == 0xf6 { i.sz = 1; bytes_regs = true; }
            i.k = match o {
                0 | 1 => { i.imm = if op == 0xf6 { r.i8() } else { immz(&mut r) }; K::TestI }
                2 => K::Not, 3 => K::Neg, 6 => K::Div, 7 => K::Idiv,
                _ => return Err(bad("grp3")),
            };
            if i.sz < 4 && !matches!(i.k, K::TestI) { return Err(bad("grp3 small")); }
        }
        0xfe | 0xff => {
            mrm!();
            let o = i.r & 7; i.r = 0;
            if op == 0xfe { i.sz = 1; bytes_regs = true; }
            i.k = match o {
                0 if lock => K::LockInc, _ if lock => return Err(bad("lock")),
                0 => K::Inc, 1 => K::Dec,
                2 if op == 0xff => { i.sz = 8; i.imm = w as i64; K::CallR }
                4 if op == 0xff => {
                    i.sz = 8;
                    if i.rm == Rm::Rip(0) { i.imm = r.i64(); K::JmpLit } else { i.imm = w as i64; K::JmpR }
                }
                _ => return Err(bad("grp5")),
            };
        }
        0x0f => {
            let o2 = r.u8();
            let fsz: u8 = if f2 { 8 } else if f3 { 4 } else if o16 { 80 } else { 40 }; // 80/40: packed
            match o2 {
                0x0b => i.k = K::Ud,
                0x0d | 0x18 => { mrm!(); i.k = K::Pref; }
                0x1f => { mrm!(); i.k = K::Nop; }
                0x10 | 0x11 => {
                    mrm!();
                    let load = o2 == 0x10;
                    i.sz = if fsz >= 40 { 16 } else { fsz };
                    i.k = match (load, i.rm) {
                        (true, Rm::R(_)) => if i.sz == 16 { K::FMovAll } else { K::FMovLow },
                        (false, Rm::R(d)) => { let s = i.r; i.r = d; i.rm = Rm::R(s); if i.sz == 16 { K::FMovAll } else { K::FMovLow } }
                        (true, _) => K::FLoad, _ => K::FStore,
                    };
                }
                0x16 if !f2 && !f3 => { mrm!(); if matches!(i.rm, Rm::R(_)) { return Err(bad("movlhps")); } i.k = K::LoadHi; }
                0x17 if !f2 && !f3 => { mrm!(); i.k = K::StoreHi; }
                0x28 | 0x29 => {
                    mrm!(); i.sz = 16;
                    i.k = match (o2 == 0x28, i.rm) {
                        (true, Rm::R(_)) => K::FMovAll,
                        (false, Rm::R(d)) => { let s = i.r; i.r = d; i.rm = Rm::R(s); K::FMovAll }
                        (true, _) => K::FLoad, _ => K::FStore,
                    };
                }
                0x2a if f2 || f3 => { mrm!(); i.imm = if w { 8 } else { 4 }; i.k = K::CvtSi; i.sz = fsz; }
                0x2c if f2 || f3 => { mrm!(); i.imm = if w { 8 } else { 4 }; i.k = K::CvtTSi; i.sz = fsz; }
                0x2e | 0x2f if !f2 && !f3 => { mrm!(); i.k = K::Ucomi; i.sz = if o16 { 8 } else { 4 }; }
                0x40..=0x4f => { mrm!(); i.k = K::Cmov(o2 & 15); }
                0x54..=0x57 if !f2 && !f3 => { mrm!(); i.k = K::VLog(o2 & 3); i.sz = 16; }
                0x51 | 0x58 | 0x59 | 0x5c | 0x5d | 0x5e | 0x5f if f2 || f3 => { mrm!(); i.k = K::FArith(o2 & 15); i.sz = fsz; }
                0x5a if f2 || f3 => { mrm!(); i.k = K::CvtF; i.sz = fsz; }
                // packed doubles
                0x58 | 0x59 | 0x5c | 0x5e if o16 && !f2 && !f3 => { mrm!(); i.k = K::PArith(o2 & 15); i.sz = 16; }
                0x5a if !f2 && !f3 => { mrm!(); (i.k, i.sz) = if o16 { (K::PCvtDn, 16) } else { (K::PCvtUp, 8) }; }
                0x14 | 0x15 if o16 => { mrm!(); i.k = K::PZip(o2 & 1); i.sz = 16; }
                0x73 if o16 => {
                    mrm!(); let o = i.r & 7; i.r = 0;
                    if !matches!(i.rm, Rm::R(_)) { return Err(bad("grp14")); }
                    i.k = match o { 6 => K::PShlI, 2 => K::PShrI, _ => return Err(bad("grp14")) };
                    i.imm = r.i8() & 0xff; i.sz = 16;
                }
                0x62 if o16 => { mrm!(); i.k = K::Zip32; }
                0x6c if o16 => { mrm!(); i.k = K::Zip64; }
                0x6e if o16 => { mrm!(); i.k = K::XfromR; i.sz = if w { 8 } else { 4 }; }
                0x7e if o16 => { mrm!(); i.k = K::RfromX; i.sz = if w { 8 } else { 4 }; }
                0x7e if f3 => { mrm!(); i.k = K::FLoad; i.sz = 8; if let Rm::R(_) = i.rm { i.k = K::Vmisc(0); } }
                0xd6 if o16 => { mrm!(); i.k = K::FStore; i.sz = 8; if let Rm::R(d) = i.rm { let s = i.r; i.r = d; i.rm = Rm::R(s); i.k = K::Vmisc(0); } }
                0x6f | 0x7f if o16 || f3 => {
                    mrm!(); i.sz = 16;
                    i.k = match (o2 == 0x6f, i.rm) {
                        (true, Rm::R(_)) => K::FMovAll,
                        (false, Rm::R(d)) => { let s = i.r; i.r = d; i.rm = Rm::R(s); K::FMovAll }
                        (true, _) => K::FLoad, _ => K::FStore,
                    };
                }
                0x70 if o16 => { mrm!(); i.k = K::Pshufd; i.imm = r.i8() & 0xff; }
                0x80..=0x8f => { i.k = K::Jcc(o2 & 15); i.imm = r.i32(); }
                0x90..=0x9f => { mrm!(); i.r = 0; i.k = K::Set(o2 & 15); i.sz = 1; bytes_regs = true; }
                0xa3 | 0xab | 0xb3 | 0xbb => { mrm!(); i.k = K::BtR((o2 >> 3) & 3); }
                0xba => { mrm!(); let o = i.r & 7; i.r = 0; if o < 4 { return Err(bad("grp8")); } i.k = K::BtI(o & 3); i.imm = r.i8() & if w { 63 } else { 31 }; }
                0xaf => { mrm!(); i.k = K::Imul; }
                0xb6 | 0xb7 => { mrm!(); i.k = K::Movzx(if o2 == 0xb6 { 1 } else { 2 }); if let (0xb6, Rm::R(4..=7), 0) = (o2, i.rm, rex) { return Err(bad("high byte")); } }
                0xbe | 0xbf => { mrm!(); i.k = K::Movsx(if o2 == 0xbe { 1 } else { 2 }); if let (0xbe, Rm::R(4..=7), 0) = (o2, i.rm, rex) { return Err(bad("high byte")); } }
                0xb8 if f3 => { mrm!(); i.k = K::Popcnt; }
                0xbc => { mrm!(); i.k = if f3 { K::Tzcnt } else { K::Bsf }; }
                0xbd => { mrm!(); i.k = if f3 { K::Lzcnt } else { K::Bsr }; }
                0xc8..=0xcf => { i.k = K::Bswap; i.r = (o2 & 7) | ((rex & 1) << 3); }
                0xc2 if f2 => { mrm!(); i.k = K::CmpF; i.sz = 8; i.imm = r.i8(); }
                0xd4 if o16 => { mrm!(); i.k = K::VAdd64; }
                0xfb if o16 => { mrm!(); i.k = K::VSub64; }
                0xdb if o16 => { mrm!(); i.k = K::VLog(0); i.sz = 16; }
                0xeb if o16 => { mrm!(); i.k = K::VLog(2); i.sz = 16; }
                0xef if o16 => { mrm!(); i.k = K::VLog(3); i.sz = 16; }
                0x3a if o16 => {
                    let o3 = r.u8();
                    if o3 != 0x0a && o3 != 0x0b { return Err(bad("0f3a")); }
                    mrm!(); i.k = K::Round; i.sz = if o3 == 0x0b { 8 } else { 4 }; i.imm = r.i8();
                }
                _ => return Err(bad("0f")),
            }
        }
        _ => return Err(bad("op")),
    }
    if r.p > c.len() { return Err(bad("eof")); }
    i.next = r.p as u32;
    // a 32-bit address: only `lea` makes one, whose result is the low half
    if a32 { if i.k != K::Lea { return Err(bad("addr32")); } i.sz = 4; }
    if bytes_regs && rex == 0 && i.sz == 1 {
        let hi = |x: u8| (4..8).contains(&x);
        let regop = matches!(i.k, K::Alu(_) | K::AluM(_) | K::Test | K::Mov | K::MovM);
        // `test ch, imm` is `test ecx, imm << 8` (no bit 7, so both sign flags are clear)
        if let (K::TestI, Rm::R(x @ 4..=7), 0..=0x7f) = (i.k, i.rm, i.imm) { i.rm = Rm::R(x - 4); i.sz = 4; i.imm <<= 8; }
        else if (regop && hi(i.r)) || matches!(i.rm, Rm::R(x) if hi(x)) { return Err(bad("high byte")); }
    }
    if let Rm::Rip(d) = i.rm {
        if !matches!(i.k, K::JmpLit) { i.rm = Rm::Rip(i.next.wrapping_add(d)); }
    }
    if matches!(i.k, K::Jcc(_) | K::Jmp | K::Call) { i.imm += i.next as i64; }
    (i.us, i.ki) = (uses(i.k), kills(i.k));
    Ok(i)
}

#[cold]
fn bad_at(c: &[u8], at: usize, what: &str) -> E { format!("{what} at {at:#x}: {:02x?}", &c[at..(at + 12).min(c.len())]).into() }

// ── flags ──
const Z: u8 = 1; const S: u8 = 2; const C: u8 = 4; const O: u8 = 8; const P: u8 = 16;
const fn cc_uses(cc: u8) -> u8 { [O, C, Z, C | Z, S, P, S | O, S | O | Z][(cc >> 1) as usize] }

#[derive(Clone, Copy, PartialEq, Debug)]
enum F { None, Sub, Add, Logic, Fcmp, FcmpOrd, Bit, MulO, Inc, Bad }

const fn uses(k: K) -> u8 { match k { K::Jcc(c) | K::Set(c) | K::Cmov(c) => cc_uses(c), K::Alu(2 | 3) | K::AluM(2 | 3) | K::AluI(2 | 3) => C, _ => 0 } }
const fn kills(k: K) -> u8 {
    match k {
        K::Alu(_) | K::AluM(_) | K::AluI(_) | K::Test | K::TestI | K::Neg | K::ShiftI(4..=7) | K::ShiftC(_) | K::Imul | K::ImulI
        | K::Ucomi | K::BtI(_) | K::BtR(_) | K::Bsf | K::Bsr | K::Lzcnt | K::Tzcnt | K::Popcnt | K::Call | K::CallR | K::Ret
        | K::JmpR | K::JmpLit | K::Idiv | K::Div | K::LockInc => 31,
        K::Inc | K::Dec => 31 & !C,
        K::ShiftI(_) => C | O,
        _ => 0,
    }
}
/// The flag state after `i`, given the one before and what is read of it.
fn kind_out(i: &I, before: F, need: u8) -> F {
    match i.k {
        K::Alu(0) | K::AluM(0) | K::AluI(0) => F::Add,
        K::Alu(5 | 7) | K::AluM(5 | 7) | K::AluI(5 | 7) | K::Neg => F::Sub,
        K::Alu(1 | 4 | 6) | K::AluM(1 | 4 | 6) | K::AluI(1 | 4 | 6) | K::Test | K::TestI | K::Bsf | K::Bsr => F::Logic,
        K::ShiftI(4..=7) => if need & C != 0 { if need == C { F::Bit } else { F::Bad } } else if need & O != 0 { F::Bad } else { F::Logic },
        K::Inc | K::Dec => if need & C != 0 { F::Bad } else { F::Inc },
        K::Imul | K::ImulI => if need & (Z | S) != 0 { F::Bad } else { F::MulO },
        K::Ucomi => F::Fcmp,
        K::BtI(_) | K::BtR(_) => if need & !C != 0 { F::Bad } else { F::Bit },
        // a shared stub may answer in the zero and sign flags its last instruction set
        K::Call | K::CallR => if need & !(Z | S) != 0 { F::Bad } else { F::Inc },
        K::Ret | K::JmpR | K::JmpLit | K::ShiftC(_) | K::ShiftI(_) | K::Idiv | K::Div | K::LockInc
        | K::Lzcnt | K::Tzcnt | K::Popcnt | K::Alu(_) | K::AluM(_) | K::AluI(_) => F::Bad,
        K::CvtTSi => if need != 0 { F::Bad } else { before },
        K::Jcc(10) if before == F::Fcmp => F::FcmpOrd,
        _ => before,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cc { One(u32), Or(u32, u32), And(u32, u32), Always, Never }
const EQ: u32 = 0; const NE: u32 = 1; const CS: u32 = 2; const CCC: u32 = 3; const MI: u32 = 4; const PL: u32 = 5;
const VS: u32 = 6; const VC: u32 = 7; const HI: u32 = 8; const LS: u32 = 9; const GE: u32 = 10; const LT: u32 = 11; const GT: u32 = 12; const LE: u32 = 13;

fn cond(f: F, cc: u8) -> Res<Cc> {
    use Cc::*;
    let base = |k: usize| One([VS, VC, CCC, CS, EQ, NE, LS, HI, MI, PL, 99, 99, LT, GE, LE, GT][k]);
    Ok(match (f, cc) {
        (F::Sub, c) if c >> 1 != 5 => base(c as usize),
        (F::Add, 2) => One(CS), (F::Add, 3) => One(CCC),
        (F::Add, 6) => Or(CS, EQ), (F::Add, 7) => And(CCC, NE),
        (F::Add | F::Inc, 0 | 1 | 4 | 5 | 8 | 9 | 12..=15) => base(cc as usize),
        (F::Logic, 0 | 2) => Never, (F::Logic, 1 | 3) => Always,
        (F::Logic, 4 | 6) => One(EQ), (F::Logic, 5 | 7) => One(NE),
        (F::Logic, 8 | 12) => One(MI), (F::Logic, 9 | 13) => One(PL),
        (F::Logic, 14) => One(LE), (F::Logic, 15) => One(GT),
        (F::Fcmp | F::FcmpOrd, 2) => One(LT), (F::Fcmp | F::FcmpOrd, 3) => One(GE),
        (F::Fcmp | F::FcmpOrd, 6) => One(LE), (F::Fcmp | F::FcmpOrd, 7) => One(GT),
        (F::Fcmp, 4) => Or(EQ, VS), (F::Fcmp, 5) => And(NE, VC),
        (F::FcmpOrd, 4) => One(EQ), (F::FcmpOrd, 5) => One(NE),
        (F::Fcmp | F::FcmpOrd, 10) => One(VS), (F::Fcmp | F::FcmpOrd, 11) => One(VC),
        (F::Bit, 2) | (F::MulO, 0 | 2) => One(NE),
        (F::Bit, 3) | (F::MulO, 1 | 3) => One(EQ),
        _ => return Err(format!("cond {f:?} {cc}").into()),
    })
}

// ── A64 encoding ──
const ZR: u32 = 31;
const XS: u32 = 28;
const SP: u32 = 31;
const T0: u32 = 16; // addresses
const T1: u32 = 17; // values
const T2: u32 = 15;
const T3: u32 = 14;
const VT: u32 = 31;
/// Held by every body: `enter_stub` sets them, and helpers preserve them.
const TAG_HEAP: (u32, u64) = (27, 0x7ffd);
const TAG_INT: (u32, u64) = (29, 0x7ff9);
const GP: [u32; 16] = [8, 0, 1, 19, XS, 20, 21, 22, 2, 3, 9, 10, 23, 24, 25, 26];
const FP: [u32; 16] = [0, 1, 2, 3, 4, 5, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17];
fn g(r: u8) -> u32 { GP[r as usize & 15] }
fn v(r: u8) -> u32 { FP[r as usize & 15] }

/// N:immr:imms of a bitmask immediate.
fn bitmask(imm: u64, sf: bool) -> Option<u32> {
    let imm = if sf { imm } else { let x = imm & 0xffff_ffff; x | (x << 32) };
    if imm == 0 || imm == !0 { return None; }
    let mut size = 64u32;
    while size > 2 {
        let h = size / 2;
        let m = (1u64 << h) - 1;
        if imm & m != (imm >> h) & m { break; }
        size = h;
    }
    let m = !0u64 >> (64 - size);
    let e = imm & m;
    // one run of ones, or (rotated) one run of zeros
    let run = |x: u64| x != 0 && (x | (x - 1)).wrapping_add(1) & x == 0;
    let ones = e.count_ones();
    let start = if run(e) { e.trailing_zeros() } else {
        let z = !e & m;
        if !run(z) { return None; }
        z.trailing_zeros() + z.count_ones()
    };
    let immr = (size - start) % size;
    let imms = ((!(size * 2 - 1)) & 0x3f) | (ones - 1);
    let n = (size == 64) as u32;
    Some((n << 12) | (immr << 6) | (imms & 0x3f))
}

#[derive(Clone, Copy)]
enum Ad { Off(u32, u32), Un(u32, i32), Reg(u32, u32, u32) }

struct T {
    o: Vec<u32>,
    fix: Vec<(u32, u32, u8)>, // (at, index of the x86 target, 0 b/bl, 1 cond19, 2 adr)
    far: Vec<(u32, u64)>,     // (at, address): a b or bl out of the body
}
impl T {
    /// `lower` runs with at least [`ROOM`] words free and writes far fewer per instruction.
    #[inline(always)]
    fn e(&mut self, w: u32) {
        let n = self.o.len();
        debug_assert!(n < self.o.capacity());
        unsafe { self.o.as_mut_ptr().add(n).write(w); self.o.set_len(n + 1); }
    }
    fn sf(s: bool) -> u32 { (s as u32) << 31 }
    fn mov(&mut self, sf: bool, d: u32, n: u32) { if d != n || !sf { self.e(0x2a0003e0 | Self::sf(sf) | n << 16 | d); } }
    /// op: 0 add 1 adds 2 sub 3 subs
    fn addsub(&mut self, op: u32, sf: bool, d: u32, n: u32, m: u32, lsl: u32) { self.e(0x0b000000 | Self::sf(sf) | op << 29 | m << 16 | lsl << 10 | n << 5 | d); }
    /// op: 0 and 1 orr 2 eor 3 ands
    fn logic(&mut self, op: u32, sf: bool, d: u32, n: u32, m: u32) { self.e(0x0a000000 | Self::sf(sf) | op << 29 | m << 16 | n << 5 | d); }
    fn movi(&mut self, d: u32, x: u64, sf: bool) {
        let x = if sf { x } else { x & 0xffff_ffff };
        let b31 = Self::sf(sf);
        // one 16-bit piece: most constants
        if x < 0x10000 { self.e(0x52800000 | b31 | (x as u32) << 5 | d); return; }
        let n = if sf { 4u32 } else { 2 };
        let h = |k: u32| (x >> (16 * k)) as u16;
        let (mut z, mut f) = (0, 0);
        for k in 0..n { z += (h(k) == 0) as u32; f += (h(k) == 0xffff) as u32; }
        if n - z.max(f) > 1 {
            if let Some(b) = bitmask(x, sf) { self.e(0x32000000 | b31 | b << 10 | ZR << 5 | d); return; }
        }
        let neg = f > z;
        let skip = if neg { 0xffff } else { 0 };
        let mut first = true;
        for k in 0..n {
            if h(k) == skip { continue; }
            let (op, w) = if first { if neg { (0x12800000, !h(k)) } else { (0x52800000, h(k)) } } else { (0x72800000u32, h(k)) };
            self.e(op | b31 | k << 21 | (w as u32) << 5 | d);
            first = false;
        }
        if first { self.e(if neg { 0x12800000 } else { 0x52800000 } | b31 | d); }
    }
    /// d = n (+|-) imm; `op` as addsub; clobbers T2 for a wide one. SP allowed as d/n when not flag-setting.
    fn addi(&mut self, op: u32, sf: bool, d: u32, n: u32, imm: i64) {
        let imm = if sf { imm } else { imm as i32 as i64 };
        let (op, a) = if imm < 0 && imm > i32::MIN as i64 { (op ^ 2, imm.unsigned_abs()) } else { (op, imm as u64) };
        let b = 0x11000000 | Self::sf(sf) | op << 29 | n << 5 | d;
        if a < 4096 { self.e(b | (a as u32) << 10); }
        else if a & 0xfff == 0 && a < 1 << 24 { self.e(b | 1 << 22 | (a as u32 >> 12) << 10); }
        else if op & 1 == 0 && a < 1 << 24 { self.e(b | 1 << 22 | (a as u32 >> 12) << 10); self.e(0x11000000 | Self::sf(sf) | op << 29 | d << 5 | d | (a as u32 & 0xfff) << 10); }
        else { self.movi(T2, a, sf); self.addsub(op, sf, d, n, T2, 0); }
    }
    fn logici(&mut self, op: u32, sf: bool, d: u32, n: u32, imm: u64) {
        if let Some(b) = bitmask(imm, sf) { self.e(0x12000000 | Self::sf(sf) | op << 29 | b << 10 | n << 5 | d); }
        else { self.movi(T2, imm, sf); self.logic(op, sf, d, n, T2); }
    }
    /// op: 0 sbfm 1 bfm 2 ubfm
    fn bfm(&mut self, op: u32, sf: bool, d: u32, n: u32, r: u32, s: u32) { self.e(0x13000000 | Self::sf(sf) | (sf as u32) << 22 | op << 29 | r << 16 | s << 10 | n << 5 | d); }
    fn lsli(&mut self, sf: bool, d: u32, n: u32, k: u32) { let b = if sf { 64 } else { 32 }; self.bfm(2, sf, d, n, (b - k) % b, b - 1 - k); }
    fn lsri(&mut self, sf: bool, d: u32, n: u32, k: u32) { self.bfm(2, sf, d, n, k, if sf { 63 } else { 31 }); }
    fn asri(&mut self, sf: bool, d: u32, n: u32, k: u32) { self.bfm(0, sf, d, n, k, if sf { 63 } else { 31 }); }
    fn bfi_low(&mut self, d: u32, n: u32, bits: u32) { self.bfm(1, true, d, n, 0, bits - 1); }
    /// two-source: 2 udiv 3 sdiv 8 lslv 9 lsrv 10 asrv 11 rorv
    fn dp2(&mut self, op: u32, sf: bool, d: u32, n: u32, m: u32) { self.e(0x1ac00000 | Self::sf(sf) | m << 16 | op << 10 | n << 5 | d); }
    fn csel(&mut self, sf: bool, d: u32, n: u32, m: u32, c: u32) { self.e(0x1a800000 | Self::sf(sf) | m << 16 | c << 12 | n << 5 | d); }
    fn csinc(&mut self, d: u32, n: u32, m: u32, c: u32) { self.e(0x1a800400 | m << 16 | c << 12 | n << 5 | d); }
    fn cset(&mut self, d: u32, c: Cc) {
        match c {
            Cc::One(c) => self.csinc(d, ZR, ZR, c ^ 1),
            Cc::Or(a, b) => { self.csinc(d, ZR, ZR, a ^ 1); self.csinc(d, d, ZR, b ^ 1); }
            Cc::And(a, b) => { self.csinc(d, ZR, ZR, a ^ 1); self.csel(false, d, d, ZR, b); }
            Cc::Always => self.movi(d, 1, false),
            Cc::Never => self.movi(d, 0, false),
        }
    }
    fn b(&mut self, t: u32) { self.fix.push((self.o.len() as u32, t, 0)); self.e(0x14000000); }
    fn bc(&mut self, c: u32, t: u32) { self.fix.push((self.o.len() as u32, t, 1)); self.e(0x54000000 | c); }
    fn cb(&mut self, nz: bool, sf: bool, r: u32, t: u32) { self.fix.push((self.o.len() as u32, t, 1)); self.e(0x34000000 | Self::sf(sf) | (nz as u32) << 24 | r); }
    fn jcc(&mut self, c: Cc, t: u32) {
        match c {
            Cc::One(c) => self.bc(c, t),
            Cc::Or(a, b) => { self.bc(a, t); self.bc(b, t); }
            Cc::And(a, b) => { self.e(0x54000000 | 2 << 5 | (a ^ 1)); self.bc(b, t); }
            Cc::Always => self.b(t),
            Cc::Never => {}
        }
    }
    fn addr(&mut self, rm: Rm, lg: u32) -> Res<Ad> {
        let Rm::M { b, x, s, d } = rm else { return Err("addr".into()) };
        let base = match (b, x) {
            (NONE, NONE) => return Err("abs address".into()),
            (_, NONE) => g(b),
            (NONE, _) => { self.lsli(true, T0, g(x), s as u32); T0 }
            _ => {
                if d == 0 && (s == 0 || s as u32 == lg) { return Ok(Ad::Reg(g(b), g(x), (s != 0) as u32)); }
                self.addsub(0, true, T0, g(b), g(x), s as u32); T0
            }
        };
        if d >= 0 && d & ((1 << lg) - 1) == 0 && (d >> lg) < 4096 { return Ok(Ad::Off(base, d as u32 >> lg)); }
        if (-256..256).contains(&d) { return Ok(Ad::Un(base, d)); }
        if d > 0 && d < 1 << 24 && d & ((1 << lg) - 1) == 0 {
            self.e(0x91400000 | (d as u32 >> 12) << 10 | base << 5 | T0);
            return Ok(Ad::Off(T0, (d as u32 & 0xfff) >> lg));
        }
        self.movi(T2, d as i64 as u64, true);
        self.addsub(0, true, T0, base, T2, 0);
        Ok(Ad::Off(T0, 0))
    }
    /// size log2, opc, vector
    fn ls(&mut self, lg: u32, opc: u32, vec: bool, rt: u32, a: Ad) {
        let (size, opc) = if lg == 4 { (0, opc | 2) } else { (lg, opc) };
        let h = size << 30 | (vec as u32) << 26 | opc << 22 | rt;
        self.e(h | match a {
            Ad::Off(b, i) => 0x39000000 | i << 10 | b << 5,
            Ad::Un(b, i) => 0x38000000 | (i as u32 & 0x1ff) << 12 | b << 5,
            Ad::Reg(b, x, s) => 0x38206800 | x << 16 | s << 12 | b << 5,
        });
    }
    /// sp = x28 - `under`: 16, or 24 where rsp is 8 past a multiple of 16.
    fn set_sp_under(&mut self, under: u32) { self.e(0xd1000000 | under << 10 | XS << 5 | SP); }
    fn set_sp(&mut self) { self.set_sp_under(16); }
    /// A `b` or `bl` to an address outside the body, linked when it is published.
    fn far(&mut self, op: u32, to: u64) { self.far.push((self.o.len() as u32, to)); self.e(op); }
    /// Two neighbours of `1 << lg` bytes, 4 or 8; `off` is the lower one's.
    fn pair(&mut self, lg: u32, load: bool, vec: bool, a: u32, b: u32, base: u32, off: i32) {
        self.e(if vec { 0x6d000000 } else if lg == 3 { 0xa9000000 } else { 0x29000000 } | (load as u32) << 22 | ((off >> lg) as u32 & 0x7f) << 15 | b << 10 | base << 5 | a);
    }
    fn ldp(&mut self, load: bool, a: u32, b: u32, base: u32, off: i32) { self.e(0xa9000000 | (load as u32) << 22 | ((off >> 3) as u32 & 0x7f) << 15 | b << 10 | base << 5 | a); }
    /// The caller goes on with `sp` where its own rsp wants it, whatever this body left.
    fn ret(&mut self) { self.e(0xf8408400 | XS << 5 | 30); self.set_sp(); self.e(0xd65f03c0); }
}

fn lg(sz: u8) -> u32 { sz.trailing_zeros() }

const ROOM: usize = 128;

pub struct Out { pub code: Vec<u32>, pub map: Vec<(u32, u32)>, pub x86_insns: usize }

/// A translated body, still in ordinary memory: nothing in it depends on the
/// thread that made it or, before [`link`], on where it will run.
pub struct Body {
    /// The code, then a way to each address of `far` for a caller out of its reach.
    pub words: Vec<u32>,
    /// Where the code ends.
    end: u32,
    /// (at, address, its way) of every branch out of the body.
    far: Box<[(u32, u64, u32)]>,
    pub entries: Box<[(u32, u32)]>,
    /// The x86-64 bytes and every instruction's place, where asked for.
    kept: Option<(Vec<u8>, Vec<(u32, u32)>)>,
}

/// Point `words`'s branches out of the body at their targets, for a body at
/// `base`; how many words to keep.
pub fn link(words: &mut [u32], end: u32, far: &[(u32, u64, u32)], base: usize) -> usize {
    let mut n = end as usize;
    for &(at, to, way) in far {
        let d = (to as i64).wrapping_sub(base as i64 + 4 * at as i64);
        let d = if d & 3 == 0 && (-(1 << 27)..1 << 27).contains(&d) { (d >> 2) as u32 } else { n = words.len(); way - at };
        let w = &mut words[at as usize];
        *w = *w & 0xfc00_0000 | d & 0x03ff_ffff;
    }
    n
}

/// The buffers of one translation, kept between bodies.
#[derive(Default)]
pub struct Scratch {
    /// the code and its padding
    x: Vec<u8>,
    ins: Vec<I>,
    /// x86 offset -> instruction index
    at: Vec<u32>,
    target: Vec<bool>,
    table: Vec<bool>,
    /// flags live after / before each instruction
    need: Vec<u8>,
    before: Vec<u8>,
    kin: Vec<F>,
    back: Vec<(u32, u8)>,
    /// instruction index -> A64 word
    pos: Vec<u32>,
    pub o: Vec<u32>,
    fix: Vec<(u32, u32, u8)>,
    far: Vec<(u32, u64)>,
}

/// Where two flag producers meet, equality and sign mean the same after any of the integer ones.
fn join(a: F, b: F, live: u8) -> F {
    let int = |x: F| matches!(x, F::Sub | F::Add | F::Logic | F::Inc);
    if a == b || b == F::None { a } else if a == F::None { b } else if live == 0 { a } else if int(a) && int(b) && live & !(Z | S) == 0 { F::Inc } else { F::Bad }
}

fn leaves(k: K) -> bool { matches!(k, K::Jmp | K::Ret | K::JmpR | K::JmpLit | K::Ud) }

impl Scratch {
    /// Translate `code`; the words are left in `self.o`. Returns the number of x86 instructions.
    pub fn run(&mut self, code: &[u8]) -> Res<usize> {
        let len = code.len();
        self.x.clear();
        self.x.extend_from_slice(code);
        self.x.extend_from_slice(&[0; PAD]);
        let c = &self.x[..len];
        // decode
        let ins = &mut self.ins;
        ins.clear();
        ins.reserve(len / 4 + 16);
        self.at.clear();
        self.at.resize(len + 1, u32::MAX);
        let mut p = 0;
        while p < len {
            // SAFETY: `c` is followed by PAD bytes.
            let i = unsafe { decode(c, p) }?;
            self.at[p] = ins.len() as u32;
            p = i.next as usize;
            ins.push(i);
        }
        self.at[len] = ins.len() as u32;
        let n = ins.len();
        let at = &self.at;
        let idx = |off: i64| -> Res<usize> { match at.get(off as usize) { Some(&x) if x != u32::MAX => Ok(x as usize), _ => Err(format!("branch into an instruction {off:#x}").into()) } };
        // branch targets, as instruction indices from here on
        for v in [&mut self.target, &mut self.table] { v.clear(); v.resize(n + 1, false); }
        let (target, table) = (&mut self.target[..], &mut self.table[..]);
        let (mut hi_x, mut stack_args) = (false, false);
        for i in ins.iter_mut() {
            match i.k {
                K::Jcc(_) | K::Jmp | K::Call => { let t = idx(i.imm)?; i.imm = t as i64; target[t] = true; }
                K::Lea => if let Rm::Rip(t) = i.rm {
                    let ti = idx(t as i64)?;
                    target[ti] = true;
                    i.rm = Rm::Rip(ti as u32);
                    let mut q = t as usize;
                    while c.get(q) == Some(&0xe9) && c.get(q + 5..q + 8) == Some(&[0x90, 0x90, 0x90]) { let e = idx(q as i64)?; table[e] = true; target[e] = true; q += 8; }
                },
                K::MovM | K::MovI | K::FStore => if let Rm::M { b: 4, x: NONE, d: 32..=55, .. } = i.rm { stack_args = true; },
                _ => {}
            }
            if i.r >= 14 || matches!(i.rm, Rm::R(14 | 15)) {
                let sse = matches!(i.k, K::FLoad | K::FStore | K::FMovAll | K::FMovLow | K::FArith(_) | K::Ucomi | K::CvtF | K::Round | K::VLog(_) | K::Vmisc(_) | K::VAdd64 | K::VSub64 | K::Zip64 | K::Zip32 | K::Pshufd | K::LoadHi | K::StoreHi | K::CmpF | K::PArith(_) | K::PCvtUp | K::PCvtDn | K::PZip(_) | K::PShlI | K::PShrI);
                if sse || (matches!(i.k, K::XfromR | K::RfromX | K::CvtSi) && i.r >= 14) || (i.k == K::CvtTSi && matches!(i.rm, Rm::R(14 | 15))) { hi_x = true; }
            }
        }
        let ins = &self.ins[..];
        // flag liveness, backward; again only if a back edge brought something new
        self.need.clear();
        self.need.resize(n + 1, 0);
        self.before.clear();
        self.before.resize(n + 1, 0);
        let (need, before) = (&mut self.need[..], &mut self.before[..]);
        loop {
            self.back.clear();
            let mut next = 0u8; // before[k + 1]
            for k in (0..n).rev() {
                let i = &ins[k];
                let (mut a, mut stub) = (next, 0);
                match i.k {
                    K::Jcc(_) | K::Jmp => {
                        if i.k == K::Jmp { a = 0; }
                        let t = i.imm as usize;
                        a |= before[t];
                        if t <= k { self.back.push((t as u32, before[t])); }
                    }
                    K::Ret => {
                        a = 0;
                        // a stub may answer in the flags of its last instruction: `xor r, r` (dynasm
                        // writes it as 31 /r, `AluM`), `or r, -1` or `inc r`
                        if k > 0 && matches!(ins[k - 1].k, K::Alu(6) | K::AluM(6) | K::AluI(1) | K::Inc) && ins[k - 1].rm != Rm::R(4) { stub = Z | S; }
                    }
                    K::JmpR | K::JmpLit | K::Ud => a = 0,
                    _ => {}
                }
                next = i.us | (a & !i.ki) | stub;
                before[k] = next;
                need[k] = a;
            }
            if self.back.iter().all(|&(t, v)| before[t as usize] == v) { break; }
        }
        // lower, forward, carrying the kind of the flags; again only if a back edge disagreed
        self.kin.clear();
        self.kin.resize(n + 1, F::None);
        self.pos.clear();
        self.pos.resize(n + 1, 0);
        let (need, before, kin, pos) = (&self.need[..], &self.before[..], &mut self.kin[..], &mut self.pos[..]);
        let (target, table) = (&self.target[..], &self.table[..]);
        let mut t = T { o: std::mem::take(&mut self.o), fix: std::mem::take(&mut self.fix), far: std::mem::take(&mut self.far) };
        let r = (|| -> Res<()> {
            loop {
                t.o.clear();
                t.fix.clear();
                t.far.clear();
                t.o.reserve(n * 3 / 2 + ROOM);
                let (mut k, mut fall, mut redo) = (0, F::None, false);
                while k < n {
                    if t.o.capacity() - t.o.len() < ROOM { t.o.reserve(n / 2 + ROOM); }
                    pos[k] = t.o.len() as u32;
                    if before[k] != 0 { kin[k] = join(kin[k], fall, before[k]); }
                    let adv = lower(&mut t, ins, k, need[k], kin[k], None, need, target, table, pos, stack_args, hi_x).map_err(|e| why(e, ins, k, need[k], kin[k], target))?;
                    for q in k..k + adv {
                        let i = &ins[q];
                        if q > k && before[q] != 0 { kin[q] = join(kin[q], fall, before[q]); }
                        let m = kin[q];
                        if let K::Jcc(_) | K::Jmp = i.k {
                            let to = i.imm as usize;
                            if before[to] != 0 {
                                let nk = join(kin[to], m, before[to]);
                                if nk != kin[to] { kin[to] = nk; redo |= to <= q; }
                            }
                        }
                        fall = if need[q] == 0 { F::None } else { kind_out(i, m, need[q]) };
                    }
                    k += adv;
                }
                if !redo { return Ok(()); }
            }
        })();
        (self.o, self.fix, self.far) = (t.o, t.fix, t.far);
        r?;
        pos[n] = self.o.len() as u32;
        if self.o.len() > (1 << 18) - 16 { return Err("body too large for b.cond".into()); }
        for &(a, tgt, kind) in &self.fix {
            let d = pos[tgt as usize] as i32 - a as i32;
            self.o[a as usize] |= if kind == 0 { d as u32 & 0x03ff_ffff } else { (d as u32 & 0x7ffff) << 5 }; // adr: word-aligned, immlo = 0
        }
        Ok(n)
    }

    /// [`Scratch::run`]'s result, for publishing.
    pub fn body(&mut self) -> Body {
        let end = self.o.len() as u32;
        let mut ways: Vec<(u64, u32)> = Vec::new();
        let mut far = Vec::with_capacity(self.far.len());
        for &(at, to) in &self.far {
            let way = match ways.iter().find(|w| w.0 == to) {
                Some(w) => w.1,
                None => { ways.push((to, end + 5 * ways.len() as u32)); ways.last().unwrap().1 }
            };
            far.push((at, to, way));
        }
        let mut words = Vec::with_capacity(self.o.len() + 5 * ways.len());
        words.extend_from_slice(&self.o);
        for &(to, _) in &ways {
            for k in 0..4 { words.push(if k == 0 { 0xd2800000 } else { 0xf2800000 } | k << 21 | ((to >> (16 * k)) as u32 & 0xffff) << 5 | T0); }
            words.push(0xd61f0000 | T0 << 5);
        }
        Body { words, end, far: far.into_boxed_slice(), entries: self.entries().into_boxed_slice(), kept: None }
    }

    /// (x86 offset, A64 word) of every instruction code outside the body may enter at:
    /// the first, labels, and whatever follows an instruction that does not fall through.
    pub fn entries(&self) -> Vec<(u32, u32)> {
        let i = &self.ins;
        let mut v = Vec::with_capacity(64);
        for k in 0..i.len() {
            if k == 0 || self.target[k] || leaves(i[k - 1].k) || i[k - 1].k == K::Nop { v.push((i[k].off, self.pos[k])); }
        }
        v
    }
    /// Every instruction's (x86 offset, A64 word).
    pub fn full_map(&self) -> Vec<(u32, u32)> {
        let mut v: Vec<_> = self.ins.iter().zip(&self.pos).map(|(i, &p)| (i.off, p)).collect();
        v.push((self.x.len() as u32 - PAD as u32, self.o.len() as u32));
        v
    }
}

#[cold]
fn why(e: E, ins: &[I], k: usize, nd: u8, kind: F, target: &[bool]) -> E {
    let i = ins[k];
    (format!("{e} [{:?} sz{} r{} {:?} imm {:#x} need {nd} kind {kind:?}]", i.k, i.sz, i.r, i.rm, i.imm)
        + &(k.saturating_sub(4)..k).map(|q| { let p = ins[q]; format!(" < {:?} sz{} r{} {:?} {:#x}{}", p.k, p.sz, p.r, p.rm, p.imm, if target[q] { " T" } else { "" }) }).collect::<String>()).into()
}

/// One body, into fresh buffers (tests and offline tools).
#[allow(dead_code)]
pub fn translate(c: &[u8]) -> Res<Out> {
    let mut s = Scratch::default();
    let n = s.run(c)?;
    let mut b = s.body();
    // no address is in reach of a body at 1
    link(&mut b.words, b.end, &b.far, 1);
    Ok(Out { map: s.full_map(), x86_insns: n, code: b.words })
}

#[allow(clippy::too_many_arguments)]
fn lower(t: &mut T, ins: &[I], k: usize, nd: u8, fk: F, from: Option<u32>, need: &[u8], target: &[bool], table: &[bool], pos: &mut [u32], stack_args: bool, hi_x: bool) -> Res<usize> {
    let i = ins[k];
    let sf = i.sz == 8;
    let l = lg(i.sz.min(16));
    let small = i.sz < 4;
    let bits = i.sz as u32 * 8;
    let next = |q: usize| ins.get(k + q).filter(|_| (1..=q).all(|z| !target[k + z]));
    // the rm operand's value in a register (small ones zero-extended when from memory)
    // `from`: the register to take the first operand from, when a move into the destination was folded in
    macro_rules! rmv { ($tmp:expr) => { match i.rm { Rm::R(r) => g(r), m => { let a = t.addr(m, l)?; t.ls(l, 1, false, $tmp, a); $tmp } } }; }
    match i.k {
        K::Nop => {}
        K::Ud => t.e(0xd4200000),
        K::Pref => { let a = t.addr(i.rm, 3)?; match a { Ad::Off(b, d) => t.e(0xf9800000 | d << 10 | b << 5), Ad::Un(b, d) => t.e(0xf8800000 | (d as u32 & 0x1ff) << 12 | b << 5), Ad::Reg(b, x, s) => t.e(0xf8a06800 | x << 16 | s << 12 | b << 5) } }
        // ── moves ──
        K::MovRI => {
            // the address of a helper and the call of it: `bl`
            if let (0, Some(x)) = (i.r, next(1)) {
                if matches!(x.k, K::CallR | K::JmpR) && x.rm == Rm::R(0) && x.imm == 0 {
                    if need[k + 1] != 0 { return Err("flags of a helper".into()); }
                    if check_on() { check_target(i.imm as usize, false)?; t.movi(g(0), i.imm as u64, true); check_site(t, ins, k + 1, 0, false, x.k == K::JmpR)?; }
                    pos[k + 1] = t.o.len() as u32;
                    native_call(t, Err(i.imm as u64), stack_args, hi_x, x.k == K::JmpR);
                    return Ok(2);
                }
            }
            t.movi(g(i.r), i.imm as u64, i.sz == 8)
        }
        K::Mov | K::MovM if matches!(i.rm, Rm::R(_)) => {
            let Rm::R(m) = i.rm else { unreachable!() };
            let (d, s) = if i.k == K::Mov { (i.r, m) } else { (m, i.r) };
            // `mov d, s ; op d, x` is one `op d, s, x`
            if let Some(x) = next(1).filter(|x| !small && d != 4 && x.sz >= 4 && x.sz <= i.sz && takes_from(x, d)) {
                pos[k + 1] = t.o.len() as u32;
                let _ = x;
                return Ok(1 + lower(t, ins, k + 1, need[k + 1], F::None, Some(g(s)), need, target, table, pos, stack_args, hi_x)?);
            }
            if small { t.bfi_low(g(d), g(s), bits); } else { t.mov(sf, g(d), g(s)); }
            if d == 4 { t.set_sp(); }
        }
        // two neighbours at once
        K::Mov | K::MovM | K::FLoad | K::FStore if next(1).is_some_and(|x| neighbours(&i, x)) => {
            let (x, Rm::M { b, d, .. }) = (ins[k + 1], i.rm) else { unreachable!() };
            let Rm::M { d: d2, .. } = x.rm else { unreachable!() };
            let vec = matches!(i.k, K::FLoad | K::FStore);
            let reg = |q: u8| if vec { v(q) } else { g(q) };
            let (lo, hi) = if d < d2 { (reg(i.r), reg(x.r)) } else { (reg(x.r), reg(i.r)) };
            t.pair(l, matches!(i.k, K::Mov | K::FLoad), vec, lo, hi, g(b), d.min(d2));
            pos[k + 1] = t.o.len() as u32;
            return Ok(2);
        }
        K::Mov => { let a = t.addr(i.rm, l)?; if small { t.ls(l, 1, false, T1, a); t.bfi_low(g(i.r), T1, bits); } else { t.ls(l, 1, false, g(i.r), a); } if i.r == 4 { t.set_sp(); } }
        K::MovM => { let a = t.addr(i.rm, l)?; t.ls(l, 0, false, g(i.r), a); }
        K::MovI => match i.rm {
            Rm::R(d) if small => { t.movi(T1, i.imm as u64 & 0xffff, false); t.bfi_low(g(d), T1, bits); }
            Rm::R(d) => t.movi(g(d), i.imm as u64, sf),
            m => {
                let imm = match i.sz { 1 => i.imm as u64 & 0xff, 2 => i.imm as u64 & 0xffff, 4 => i.imm as u64 & 0xffff_ffff, _ => i.imm as u64 };
                let a = t.addr(m, l)?;
                let r = if imm == 0 { ZR } else { t.movi(T1, imm, sf); T1 };
                t.ls(l, 0, false, r, a);
            }
        },
        K::Movzx(s) => match i.rm {
            Rm::R(m) => t.bfm(2, false, g(i.r), g(m), 0, s as u32 * 8 - 1),
            m => { let a = t.addr(m, lg(s))?; t.ls(lg(s), 1, false, g(i.r), a); }
        },
        K::Movsx(s) => match i.rm {
            Rm::R(m) if s == 4 && !sf => t.mov(false, g(i.r), g(m)),
            Rm::R(m) => t.bfm(0, sf, g(i.r), g(m), 0, s as u32 * 8 - 1),
            m => { let a = t.addr(m, lg(s))?; if s == 4 && !sf { t.ls(2, 1, false, g(i.r), a) } else { t.ls(lg(s), if sf { 2 } else { 3 }, false, g(i.r), a) } }
        },
        K::Lea => {
            let d = g(i.r);
            match i.rm {
                Rm::Rip(x) => { t.fix.push((t.o.len() as u32, x, 2)); t.e(0x10000000 | d); }
                Rm::M { b, x, s, d: disp } => {
                    let mut base = if b == NONE { ZR } else { g(b) };
                    if x != NONE { t.addsub(0, sf, d, base, g(x), s as u32); base = d; }
                    if base == ZR { t.movi(d, disp as i64 as u64, sf); }
                    else if disp != 0 || (x == NONE && base != d) { if disp == 0 { t.mov(sf, d, base) } else { t.addi(0, sf, d, base, disp as i64) } }
                    else if !sf && x == NONE { t.mov(false, d, base); }
                }
                _ => return Err("lea".into()),
            }
            if i.r == 4 { t.set_sp(); }
        }
        K::Xchg => match i.rm {
            Rm::R(m) => { let (a, b) = (g(i.r), g(m)); t.mov(true, T1, a); t.mov(sf, a, b); if sf { t.mov(true, b, T1) } else { t.mov(false, b, T1) } }
            _ => return Err("xchg mem".into()),
        },
        K::Cdqe => { if sf { t.bfm(0, true, g(0), g(0), 0, 31) } else { return Err("cwde".into()) } }
        K::Cqo => t.asri(sf, g(2), g(0), if sf { 63 } else { 31 }),
        // ── stack ──
        K::Push => {
            // a run of pushes and the `sub rsp` after it take one adjustment
            let mut m = 1;
            while next(m).is_some_and(|x| x.k == K::Push && x.r != 4) && m < 12 { m += 1; }
            let mut regs = [0u32; 12];
            for (r, x) in regs.iter_mut().zip(&ins[k..k + m]) { *r = g(x.r); }
            if i.r == 4 { return Err("push rsp".into()); }
            let mut tot = 8 * m as i64;
            let mut adv = m;
            if let Some(x) = next(m) { if x.k == K::AluI(5) && x.sz == 8 && x.rm == Rm::R(4) && need[k + m] == 0 && x.imm > 0 && x.imm + tot < 4096 { tot += x.imm; adv += 1; } }
            for q in 1..adv { pos[k + q] = t.o.len() as u32; }
            t.addi(2, true, XS, XS, tot);
            t.set_sp();
            let slot = |q: usize| (tot - 8 * (q as i64 + 1)) as i32;
            let mut q = 0;
            while q < m {
                if q + 1 < m && slot(q + 1) <= 504 { t.ldp(false, regs[q + 1], regs[q], XS, slot(q + 1)); q += 2; }
                else { t.ls(3, 0, false, regs[q], Ad::Off(XS, slot(q) as u32 >> 3)); q += 1; }
            }
            return Ok(adv);
        }
        K::Pop => return pops(t, ins, k, 0, 0, target, pos),
        K::AluI(0) if i.sz == 8 && i.rm == Rm::R(4) && nd == 0 && i.imm > 0 && i.imm < 4000 => return pops(t, ins, k, i.imm, 1, target, pos),
        K::Ret => t.ret(),
        // ── control ──
        K::Jmp => { t.b(i.imm as u32); if table[k] { t.e(0xd503201f); } }
        K::Jcc(c) => {
            // jne X ; jp X (or jp ; jne) over an fcmp is one b.ne
            if fk == F::Fcmp && (c == 5 || c == 10) {
                if let Some(x) = next(1) { if x.k == K::Jcc(15 - c) && x.imm == i.imm && need[k + 1] == 0 { pos[k + 1] = t.o.len() as u32; t.bc(NE, i.imm as u32); return Ok(2); } }
            }
            let cc = cond(fk, c)?;
            t.jcc(cc, i.imm as u32);
        }
        K::Set(c) => {
            let cc = cond(fk, c)?;
            let Rm::R(d) = i.rm else { return Err("setcc mem".into()) };
            if let Some(x) = next(1) { if x.k == K::Movzx(1) && x.rm == i.rm && x.r == d { pos[k + 1] = t.o.len() as u32; t.cset(g(d), cc); return Ok(2); } }
            t.cset(T1, cc); t.bfi_low(g(d), T1, 8);
        }
        K::Cmov(c) => {
            let cc = cond(fk, c)?;
            let (d, s) = (g(i.r), rmv!(T1));
            match cc {
                Cc::One(c) => t.csel(sf, d, s, d, c),
                Cc::Or(a, b) => { t.csel(sf, T3, s, d, a); t.csel(sf, d, s, T3, b); }
                Cc::And(a, b) => { t.csel(sf, T3, s, d, a); t.csel(sf, d, T3, d, b); }
                Cc::Always => t.mov(sf, d, s),
                Cc::Never => if !sf { t.mov(false, d, d) },
            }
        }
        K::Call => { t.e(0x10000000 | 3 << 5 | T1); push_ret(t); t.fix.push((t.o.len() as u32, i.imm as u32, 0)); t.e(0x94000000); }
        K::CallR | K::JmpR => {
            // The emitters call Rust helpers through rax and compiled code through r10 and r11
            // (and jump the same way); a REX.W prefix marks the sites that do the opposite.
            let Rm::R(x @ (0 | 10 | 11)) = i.rm else { return Err("indirect target".into()) };
            let (r, tail, body) = (g(x), i.k == K::JmpR, (x != 0) != (i.imm != 0));
            if check_on() { check_site(t, ins, k, x, body, tail)?; }
            if !body {
                if nd != 0 { return Err("flags of a helper".into()); }
                native_call(t, Ok(r), stack_args, hi_x, tail);
            }
            else if tail { t.e(0xd61f0000 | r << 5); }
            else { t.e(0x10000000 | 3 << 5 | T1); push_ret(t); t.e(0xd63f0000 | r << 5); }
        }
        // `jmp [rip]` over an inline address: the way to a shared stub
        K::JmpLit => {
            if check_on() { check_target(i.imm as usize, true)?; }
            t.far(0x14000000, i.imm as u64);
        }
        // ── integer arithmetic ──
        K::Test | K::TestI => {
            if nd == 0 { if let Rm::M { .. } = i.rm { let a = t.addr(i.rm, l)?; t.ls(l, 1, false, ZR, a); } return Ok(1); }
            if nd & P != 0 { return Err("parity".into()); }
            let a = rmv!(T1);
            let imm = i.imm as u64;
            if small {
                let m = if i.sz == 1 { 0xff } else { 0xffff };
                if nd & (S | O) == 0 {
                    if i.k == K::TestI { t.logici(3, false, ZR, a, imm & m); } else if a == g(i.r) || matches!(i.rm, Rm::R(r) if r == i.r) { t.logici(3, false, ZR, a, m); } else { t.logic(0, false, T1, a, g(i.r)); t.logici(3, false, ZR, T1, m); }
                } else {
                    if i.k == K::TestI { t.logici(0, false, T1, a, imm & m); } else { t.logic(0, false, T1, a, g(i.r)); }
                    t.lsli(false, T1, T1, 32 - bits); t.logic(3, false, ZR, T1, T1);
                }
            } else {
                // test r,r ; jz/jnz
                if let (K::Test, Rm::R(r)) = (i.k, i.rm) { if r == i.r && nd == Z {
                    if let Some(x) = next(1) { if let K::Jcc(c @ (4 | 5)) = x.k { if need[k + 1] == 0 { pos[k + 1] = t.o.len() as u32; t.cb(c == 5, sf, a, x.imm as u32); return Ok(2); } } }
                } }
                if i.k == K::TestI { t.logici(3, sf, ZR, a, if sf { imm } else { imm & 0xffff_ffff }); } else { t.logic(3, sf, ZR, a, g(i.r)); }
            }
        }
        K::Alu(op) | K::AluM(op) | K::AluI(op) => {
            if matches!(op, 2 | 3) { return Err("adc/sbb".into()); }
            if nd & P != 0 { return Err("parity".into()); }
            let imm = if let K::AluI(_) = i.k { Some(i.imm) } else { None };
            // xor r,r
            if let (6, None, Rm::R(m)) = (op, imm, i.rm) { if m == i.r && !small {
                t.movi(g(m), 0, false);
                if nd != 0 { t.logic(3, false, ZR, ZR, ZR); }
                return Ok(1);
            } }
            let to_reg = matches!(i.k, K::Alu(_));
            let mem = !matches!(i.rm, Rm::R(_));
            let mut ad = None;
            let rmr = match i.rm { Rm::R(r) => g(r), m => { let a = t.addr(m, l)?; ad = Some(a); t.ls(l, 1, false, T1, a); T1 } };
            // left operand, right operand, destination
            let (a, b, d) = if to_reg { (g(i.r), rmr, g(i.r)) } else { (rmr, g(i.r), rmr) };
            let a = from.unwrap_or(a);
            if small {
                let m: u64 = if i.sz == 1 { 0xff } else { 0xffff };
                let sh = 32 - bits;
                if op == 7 {
                    if nd & (S | O) == 0 {
                        let x = if mem && !to_reg { a } else { t.bfm(2, false, T3, a, 0, bits - 1); T3 };
                        match imm { Some(v) => t.addi(3, false, ZR, x, (v as u64 & m) as i64), None => {
                            let y = if mem && to_reg { b } else { t.bfm(2, false, T2, b, 0, bits - 1); T2 };
                            t.addsub(3, false, ZR, x, y, 0);
                        } }
                    } else {
                        t.lsli(false, T3, a, sh);
                        match imm { Some(v) => { t.movi(T2, ((v as u64 & m) << sh) & 0xffff_ffff, false); } None => t.lsli(false, T2, b, sh) }
                        t.addsub(3, false, ZR, T3, T2, 0);
                    }
                    return Ok(1);
                }
                let y = match imm { Some(v) => { t.movi(T2, v as u64 & m, false); T2 } None => b };
                match op {
                    0 | 5 => {
                        t.lsli(false, T3, a, sh); t.lsli(false, T2, y, sh);
                        t.addsub(if op == 0 { 1 } else { 3 }, false, T3, T3, T2, 0);
                        t.lsri(false, T3, T3, sh);
                    }
                    1 | 4 | 6 => {
                        t.logic([0, 1, 0, 0, 0, 0, 2, 0][op as usize], false, T3, a, y);
                        if nd != 0 { t.lsli(false, T2, T3, sh); t.logic(3, false, ZR, T2, T2); }
                    }
                    _ => unreachable!(),
                }
                match ad { Some(ad) if !to_reg => t.ls(l, 0, false, T3, ad), _ => t.bfi_low(d, T3, bits) }
                return Ok(1);
            }
            let fl = nd != 0;
            match op {
                7 => match imm {
                    Some(v) => {
                        if v == 0 && nd == Z { if let Some(x) = next(1) { if let K::Jcc(c @ (4 | 5)) = x.k { if need[k + 1] == 0 { pos[k + 1] = t.o.len() as u32; t.cb(c == 5, sf, a, x.imm as u32); return Ok(2); } } } }
                        // the tag tests
                        match [TAG_HEAP, TAG_INT].iter().find(|c| c.1 as i64 == v) {
                            Some(c) => t.addsub(3, sf, ZR, a, c.0, 0),
                            None => t.addi(3, sf, ZR, a, v),
                        }
                    }
                    None => t.addsub(3, sf, ZR, a, b, 0),
                },
                0 | 5 => {
                    let o = (op == 5) as u32 * 2 + fl as u32;
                    match imm { Some(v) if v as u64 == TAG_INT.1 => t.addsub(o, sf, d, a, TAG_INT.0, 0), Some(v) => t.addi(o, sf, d, a, v), None => t.addsub(o, sf, d, a, b, 0) }
                }
                _ => {
                    let o = match op { 1 => 1, 4 => if fl { 3 } else { 0 }, _ => 2 };
                    match imm {
                        Some(v) => { let v = if sf { v as u64 } else { v as u64 & 0xffff_ffff }; t.logici(o, sf, d, a, v) }
                        None => t.logic(o, sf, d, a, b),
                    }
                    if fl && o != 3 { t.logic(3, sf, ZR, d, d); }
                }
            }
            if let (Some(ad), false, true) = (ad, to_reg, op != 7) { t.ls(l, 0, false, T1, ad); }
            if op != 7 && d == XS { t.set_sp(); }
        }
        K::Inc | K::Dec | K::Neg | K::Not => {
            if small { return Err("small inc".into()); }
            let (ad, r) = match i.rm { Rm::R(r) => (None, g(r)), m => { let a = t.addr(m, l)?; t.ls(l, 1, false, T1, a); (Some(a), T1) } };
            let (fl, a) = ((nd != 0) as u32, from.unwrap_or(r));
            match i.k {
                K::Inc => t.addi(fl, sf, r, a, 1), K::Dec => t.addi(2 + fl, sf, r, a, 1),
                K::Neg => t.addsub(2 + fl, sf, r, ZR, a, 0),
                _ => t.e(0x2a200000 | T::sf(sf) | a << 16 | ZR << 5 | r),
            }
            if let Some(a) = ad { t.ls(l, 0, false, r, a); }
        }
        K::ShiftI(op) => {
            if small {
                // the byte swap of a 16-bit value, `ror ax, 8`; the bits above stay
                let (2, 0 | 1, 8, 0, Rm::R(r)) = (i.sz, op, i.imm, nd, i.rm) else { return Err("small shift".into()) };
                t.e(0x5ac00400 | g(r) << 5 | T1);
                t.bfi_low(g(r), T1, 16);
                return Ok(1);
            }
            if fk == F::Bad && nd != 0 && matches!(op, 0 | 1) { return Err("rotate flags".into()); }
            let c = i.imm as u32;
            let (ad, r) = match i.rm { Rm::R(r) => (None, g(r)), m => { let a = t.addr(m, l)?; t.ls(l, 1, false, T1, a); (Some(a), T1) } };
            if c == 0 { if nd != 0 { return Err("shift by 0".into()); } if !sf { t.mov(false, r, r); } }
            else {
                let a = from.unwrap_or(r);
                if nd == C { let bit = if op == 4 { bits - c } else { c - 1 }; t.logici(3, sf, ZR, a, 1u64 << bit); }
                match op {
                    4 | 6 => t.lsli(sf, r, a, c), 5 => t.lsri(sf, r, a, c), 7 => t.asri(sf, r, a, c),
                    0 | 1 => { let c = if op == 0 { bits - c } else { c }; t.e(if sf { 0x93c00000 } else { 0x13800000 } | r << 16 | c << 10 | r << 5 | r); }
                    _ => return Err("rcl".into()),
                }
                if nd != 0 && nd != C { t.logic(3, sf, ZR, r, r); }
            }
            if let Some(a) = ad { t.ls(l, 0, false, r, a); }
        }
        K::ShiftC(op) => {
            if small || nd != 0 { return Err("shift cl".into()); }
            let Rm::R(r) = i.rm else { return Err("shift mem cl".into()) };
            let r = g(r);
            match op {
                4 | 5 | 7 | 1 => t.dp2(match op { 4 => 8, 5 => 9, 7 => 10, _ => 11 }, sf, r, r, g(1)),
                0 => { t.addsub(2, false, T1, ZR, g(1), 0); t.dp2(11, sf, r, r, T1); }
                _ => return Err("rcl".into()),
            }
        }
        K::Imul | K::ImulI => {
            if small { return Err("imul16".into()); }
            let s = rmv!(T1);
            let (a, b) = if i.k == K::ImulI { t.movi(T2, i.imm as u64, sf); (s, T2) } else { (from.unwrap_or(g(i.r)), s) };
            let d = g(i.r);
            if nd == 0 { t.e(0x1b007c00 | T::sf(sf) | b << 16 | a << 5 | d); }
            else if !sf { t.e(0x9b207c00 | b << 16 | a << 5 | T1); t.mov(false, d, T1); t.e(0xeb20c01f | T1 << 16 | T1 << 5); }
            else { t.e(0x9b407c00 | b << 16 | a << 5 | T3); t.e(0x9b007c00 | b << 16 | a << 5 | d); t.e(0xeb80fc1f | d << 16 | T3 << 5); }
        }
        K::Idiv | K::Div => {
            // rdx:rax is always the extension of rax here (cqo/cdq or xor edx,edx before it)
            let s = rmv!(T1);
            let ok = k > 0 && !target[k] && (ins[..k].iter().rev().take(4).any(|x| x.k == K::Cqo && x.sz == i.sz) || i.k == K::Div);
            if !ok || small { return Err("idiv".into()); }
            t.mov(true, T3, s);
            t.dp2(if i.k == K::Idiv { 3 } else { 2 }, sf, T2, g(0), T3);
            t.e(0x1b008000 | T::sf(sf) | T3 << 16 | g(0) << 10 | T2 << 5 | g(2));
            t.mov(sf, g(0), T2);
        }
        K::BtI(op) | K::BtR(op) => {
            if small { return Err("bt16".into()); }
            let Rm::R(r) = i.rm else { return Err("bt mem".into()) };
            let r = g(r);
            if let K::BtI(_) = i.k {
                let m = 1u64 << i.imm;
                if nd != 0 { t.logici(3, sf, ZR, r, m); }
                match op { 1 => t.logici(1, sf, r, r, m), 2 => t.logici(0, sf, r, r, if sf { !m } else { !m & 0xffff_ffff }), 3 => t.logici(2, sf, r, r, m), _ => {} }
            } else {
                let x = g(i.r);
                if nd != 0 { t.dp2(9, sf, T1, r, x); t.logici(3, sf, ZR, T1, 1); }
                if op != 0 {
                    t.movi(T1, 1, sf); t.dp2(8, sf, T1, T1, x);
                    match op { 1 => t.logic(1, sf, r, r, T1), 2 => t.e(0x0a200000 | T::sf(sf) | T1 << 16 | r << 5 | r), _ => t.logic(2, sf, r, r, T1) }
                }
            }
        }
        K::Bsf | K::Bsr | K::Lzcnt | K::Tzcnt => {
            let s = rmv!(T1);
            if nd & !Z != 0 { return Err("bsf flags".into()); }
            if nd != 0 { t.logic(3, sf, ZR, s, s); }
            let d = g(i.r);
            match i.k {
                K::Bsf | K::Tzcnt => { t.e(0x5ac00000 | T::sf(sf) | s << 5 | d); t.e(0x5ac01000 | T::sf(sf) | d << 5 | d); }
                K::Lzcnt => t.e(0x5ac01000 | T::sf(sf) | s << 5 | d),
                _ => { t.e(0x5ac01000 | T::sf(sf) | s << 5 | d); t.logici(2, sf, d, d, if sf { 63 } else { 31 }); }
            }
        }
        K::Popcnt => { let s = rmv!(T1); if !sf { t.mov(false, T1, s); t.e(0x9e670000 | T1 << 5 | VT); } else { t.e(0x9e670000 | s << 5 | VT); } t.e(0x0e205800 | VT << 5 | VT); t.e(0x0e31b800 | VT << 5 | VT); t.e(0x1e260000 | VT << 5 | g(i.r)); }
        K::Bswap => t.e(if sf { 0xdac00c00 } else { 0x5ac00800 } | g(i.r) << 5 | g(i.r)),
        K::LockInc => {
            let a = t.addr(i.rm, 3)?;
            let b = match a { Ad::Off(b, 0) => b, Ad::Off(b, d) => { t.addi(0, true, T0, b, (d << 3) as i64); T0 } _ => return Err("lock addr".into()) };
            if i.sz != 8 { return Err("lock size".into()); }
            t.e(0xc85f7c00 | b << 5 | T1); t.addi(0, true, T1, T1, 1); t.e(0xc8007c00 | T2 << 16 | b << 5 | T1); t.e(0x35000000 | ((-3i32) as u32 & 0x7ffff) << 5 | T2);
        }
        // ── floating point ──
        K::XfromR => match i.rm { Rm::R(r) => t.e(if sf { 0x9e670000 } else { 0x1e270000 } | g(r) << 5 | v(i.r)), m => { let a = t.addr(m, l)?; t.ls(l, 1, true, v(i.r), a); } },
        K::RfromX => match i.rm { Rm::R(r) => t.e(if sf { 0x9e660000 } else { 0x1e260000 } | v(i.r) << 5 | g(r)), m => { let a = t.addr(m, l)?; t.ls(l, 0, true, v(i.r), a); } },
        K::Vmisc(_) => { let Rm::R(r) = i.rm else { return Err("movq".into()) }; t.e(0x1e604000 | v(r) << 5 | v(i.r)); }
        K::FLoad => { let a = t.addr(i.rm, l)?; t.ls(l, 1, true, v(i.r), a); }
        K::FStore => { let a = t.addr(i.rm, l)?; t.ls(l, 0, true, v(i.r), a); }
        K::FMovAll => { let Rm::R(r) = i.rm else { return Err("movaps".into()) }; if r != i.r { t.e(0x4ea01c00 | v(r) << 16 | v(r) << 5 | v(i.r)); } }
        K::FMovLow => { let Rm::R(r) = i.rm else { return Err("movsd".into()) }; t.e(if i.sz == 8 { 0x6e080400 } else { 0x6e040400 } | v(r) << 5 | v(i.r)); }
        K::FArith(_) | K::Ucomi | K::CvtF | K::Round => {
            let s = match i.rm { Rm::R(r) => v(r), m => { let a = t.addr(m, l)?; t.ls(l, 1, true, VT, a); VT } };
            let ty = if i.sz == 8 { 0x1e600000 } else { 0x1e200000 };
            let d = v(i.r);
            match i.k {
                K::FArith(1) => t.e(ty | 0x1c000 | s << 5 | d),
                K::FArith(o @ (13 | 15)) => {
                    if nd != 0 { return Err("maxsd flags".into()); }
                    t.e(ty | 0x2000 | s << 16 | d << 5);
                    t.e(ty | 0xc00 | s << 16 | (if o == 15 { 12 } else { 4 }) << 12 | d << 5 | d);
                }
                K::FArith(o) => {
                    let e = match o { 8 => 0x2800, 9 => 0x0800, 12 => 0x3800, 14 => 0x1800, _ => return Err("minsd".into()) };
                    t.e(ty | e | s << 16 | d << 5 | d);
                }
                K::Ucomi => t.e(ty | 0x2000 | s << 16 | d << 5),
                K::CvtF => t.e(if i.sz == 8 { 0x1e624000 } else { 0x1e22c000 } | s << 5 | d),
                _ => { let e = match i.imm & 7 { 0 => 0x44000, 1 => 0x54000, 2 => 0x4c000, 3 => 0x5c000, _ => return Err("round mode".into()) }; t.e(ty | e | s << 5 | d); }
            }
        }
        K::CvtSi => {
            let s = match i.rm { Rm::R(r) => g(r), m => { let ll = lg(i.imm as u8); let a = t.addr(m, ll)?; t.ls(ll, 1, false, T1, a); T1 } };
            t.e(0x1e220000 | ((i.imm == 8) as u32) << 31 | ((i.sz == 8) as u32) << 22 | s << 5 | v(i.r));
        }
        K::CvtTSi => {
            let s = match i.rm { Rm::R(r) => v(r), m => { let a = t.addr(m, l)?; t.ls(l, 1, true, VT, a); VT } };
            let d = g(i.r);
            let ty = ((i.sz == 8) as u32) << 22;
            let wide = i.imm == 8;
            // A checked narrowing (cvttsd2si r, x ; cvtsi2sd y, r ; ucomisd) rejects every
            // input on which the two architectures differ, so the bare instruction serves.
            let checked = next(2).is_some_and(|b| b.k == K::Ucomi) && next(1).is_some_and(|a| a.k == K::CvtSi && a.rm == Rm::R(i.r) && a.imm == i.imm);
            if checked && !wide { t.e(0x1e380000 | ty | s << 5 | d); return Ok(1); }
            if nd != 0 { return Err("cvtt clobbers flags".into()); }
            // 2^63 saturates to i64::MAX, which converts back to 2^63: only that one needs x86's answer.
            if checked { t.e(0x9e380000 | ty | s << 5 | T1); t.movi(T2, 1 << 63, true); t.addi(1, true, ZR, T1, 1); t.csel(true, d, T2, T1, VS); return Ok(1); }
            t.e(0x9e380000 | ty | s << 5 | T1);
            t.movi(T2, if wide { 1 << 63 } else { 1 << 31 }, true);
            if wide { t.addi(1, true, ZR, T1, 1); t.csel(true, T1, T2, T1, VS); } else { t.e(0xeb20c01f | T1 << 16 | T1 << 5); t.csel(true, T1, T1, T2, EQ); }
            t.e(0x1e202000 | ty | s << 16 | s << 5);
            t.csel(wide, d, T1, T2, VC);
        }
        K::VLog(op) => {
            let s = match i.rm { Rm::R(r) => v(r), m => { let a = t.addr(m, 4)?; t.ls(4, 1, true, VT, a); VT } };
            let d = v(i.r);
            if op == 3 && s == d { t.e(0x6f00e400 | d); }
            else { match op { 0 => t.e(0x4e201c00 | s << 16 | d << 5 | d), 1 => t.e(0x4e601c00 | d << 16 | s << 5 | d), 2 => t.e(0x4ea01c00 | s << 16 | d << 5 | d), _ => t.e(0x6e201c00 | s << 16 | d << 5 | d) } }
        }
        K::VAdd64 | K::VSub64 | K::Zip64 | K::Zip32 => {
            let Rm::R(s) = i.rm else { return Err("vec mem".into()) };
            let (s, d) = (v(s), v(i.r));
            t.e(match i.k { K::VAdd64 => 0x4ee08400, K::VSub64 => 0x6ee08400, K::Zip64 => 0x4ec03800, _ => 0x4e803800 } | s << 16 | d << 5 | d);
        }
        K::LoadHi => { let a = t.addr(i.rm, 3)?; t.ls(3, 1, true, VT, a); t.e(0x6e180400 | VT << 5 | v(i.r)); }
        K::Pshufd => {
            let Rm::R(s) = i.rm else { return Err("vec mem".into()) };
            let (s, d) = (v(s), v(i.r));
            match i.imm { 0x44 => t.e(0x4e080400 | s << 5 | d), 0xee => t.e(0x4e180400 | s << 5 | d), 0 => t.e(0x4e040400 | s << 5 | d), _ => return Err(format!("pshufd {:#x}", i.imm).into()) }
        }
        // cmpsd eq, lt, le: all ones or all zeroes in the low lane
        K::CmpF if matches!(i.imm, 0..=2) => {
            let s = match i.rm { Rm::R(r) => v(r), m => { let a = t.addr(m, 3)?; t.ls(3, 1, true, VT, a); VT } };
            let d = v(i.r);
            t.e(match i.imm { 0 => 0x5e60e400 | s << 16 | d << 5 | d, 1 => 0x7ee0e400 | d << 16 | s << 5 | d, _ => 0x7e60e400 | d << 16 | s << 5 | d });
        }
        K::StoreHi => { let a = t.addr(i.rm, 3)?; t.e(0x5e180400 | v(i.r) << 5 | VT); t.ls(3, 0, true, VT, a); }
        K::PArith(_) | K::PCvtUp | K::PCvtDn | K::PZip(_) => {
            let s = match i.rm { Rm::R(r) => v(r), m => { let a = t.addr(m, l)?; t.ls(l, 1, true, VT, a); VT } };
            let d = v(i.r);
            t.e(match i.k {
                K::PArith(8) => 0x4e60d400 | s << 16 | d << 5 | d,
                K::PArith(9) => 0x6e60dc00 | s << 16 | d << 5 | d,
                K::PArith(12) => 0x4ee0d400 | s << 16 | d << 5 | d,
                K::PArith(14) => 0x6e60fc00 | s << 16 | d << 5 | d,
                K::PCvtUp => 0x0e617800 | s << 5 | d,
                K::PCvtDn => 0x0e616800 | s << 5 | d,
                K::PZip(0) => 0x4ec03800 | s << 16 | d << 5 | d,
                K::PZip(_) => 0x4ec07800 | s << 16 | d << 5 | d,
                _ => return Err("packed op".into()),
            });
        }
        K::PShlI | K::PShrI => {
            let Rm::R(r) = i.rm else { return Err("vec mem".into()) };
            let (d, n) = (v(r), i.imm as u32);
            t.e(match (i.k, n) {
                (_, 0) => return Ok(1),
                (_, 64..) => 0x6f00e400 | d,
                (K::PShlI, _) => 0x4f005400 | (64 + n) << 16 | d << 5 | d,
                _ => 0x6f000400 | (128 - n) << 16 | d << 5 | d,
            });
        }
        K::CmpF => return Err("vector op".into()),
    }
    Ok(1)
}

/// `add rsp, n`, a run of pops and a `ret` as one adjustment.
fn pops(t: &mut T, ins: &[I], k: usize, base: i64, skip: usize, target: &[bool], pos: &mut [u32]) -> Res<usize> {
    let mut q = k + skip;
    let (mut slots, mut m) = ([0u32; 13], 0);
    while q < ins.len() && (q == k || !target[q]) && ins[q].k == K::Pop && m < 12 {
        if ins[q].r == 4 { return Err("pop rsp".into()); }
        slots[m] = g(ins[q].r); m += 1; q += 1;
    }
    let ret = q < ins.len() && !target[q] && q > k && ins[q].k == K::Ret;
    pos[k + 1..q + ret as usize].fill(t.o.len() as u32);
    if ret { slots[m] = 30; m += 1; }
    let slots = &slots[..m];
    let mut j = 0;
    while j < slots.len() {
        let off = base + 8 * j as i64;
        if j + 1 < slots.len() && slots[j] != slots[j + 1] && off <= 504 { t.ldp(true, slots[j], slots[j + 1], XS, off as i32); j += 2; }
        else { t.ls(3, 1, false, slots[j], Ad::Off(XS, off as u32 >> 3)); j += 1; }
    }
    t.addi(0, true, XS, XS, base + 8 * slots.len() as i64);
    t.set_sp();
    if ret { t.e(0xd65f03c0); }
    Ok(q + ret as usize - k)
}

fn push_ret(t: &mut T) { t.e(0xf81f8c00 | XS << 5 | T1); }

/// Whether `x` overwrites register `d`, whole, with a function of it that its other operand has no part in.
fn takes_from(x: &I, d: u8) -> bool {
    let other = |rm: Rm| match rm { Rm::R(r) => r != d, Rm::M { b, x, .. } => b != d && x != d, Rm::Rip(_) => false };
    match x.k {
        K::Alu(0 | 1 | 4 | 5 | 6) | K::Imul => x.r == d && other(x.rm),
        K::AluM(0 | 1 | 4 | 5 | 6) => x.rm == Rm::R(d) && x.r != d,
        K::AluI(0 | 1 | 4 | 5 | 6) | K::Neg | K::Not | K::Inc | K::Dec => x.rm == Rm::R(d),
        K::ShiftI(4 | 5 | 7) => x.rm == Rm::R(d) && x.imm != 0,
        _ => false,
    }
}

/// Two loads or two stores of neighbouring words that one instruction can make.
fn neighbours(i: &I, x: &I) -> bool {
    let (Rm::M { b, x: NONE, d, .. }, Rm::M { b: b2, x: NONE, d: d2, .. }) = (i.rm, x.rm) else { return false };
    let sz = i.sz as i32;
    let vec = matches!(i.k, K::FLoad | K::FStore);
    x.k == i.k && x.sz == i.sz && b == b2 && b != NONE && (sz == 8 || sz == 4 && !vec) && (d - d2).abs() == sz && d % sz == 0 && (-64 * sz..64 * sz).contains(&d.min(d2))
        && match i.k { K::Mov => i.r != b && i.r != x.r && i.r != 4 && x.r != 4, K::FLoad => i.r != x.r, _ => true }
}

/// Call a helper: its address (`Err`), or the register that holds it. A jump to one is a call and a return.
fn native_call(t: &mut T, to: Result<u32, u64>, args: bool, hi_x: bool, tail: bool) {
    if tail { t.set_sp_under(24); }
    if args || tail { t.ldp(true, 4, 5, XS, if tail { 40 } else { 32 }); }
    if hi_x { t.e(0xad000000 | 1 << 23 | (0x7f & (-2i32 as u32)) << 15 | 17 << 10 | SP << 5 | 16); } // stp q16,q17,[sp,#-32]!
    match to { Ok(r) => t.e(0xd63f0000 | r << 5), Err(at) => t.far(0x94000000, at) }
    if hi_x { t.e(0xac400000 | 1 << 23 | 2 << 15 | 17 << 10 | SP << 5 | 16); } // ldp q16,q17,[sp],#32
    t.mov(true, g(0), 0);
    if tail { t.ret(); }
}

// ── switches and counters ──
fn env_on(cell: &std::sync::OnceLock<bool>, name: &str) -> bool { *cell.get_or_init(|| std::env::var_os(name).is_some_and(|v| v != "0")) }
/// Compile and run native code on ARM64: `ZIPP_A64_JIT=1` or `0`. Without it, on
/// everywhere but on Windows, where only the unit tests have run with it.
pub fn jit_on() -> bool {
    static L: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *L.get_or_init(|| match std::env::var_os("ZIPP_A64_JIT") {
        Some(v) if !v.is_empty() => v != "0",
        _ => cfg!(not(windows)),
    })
}
/// `ZIPP_A64_STATS=1`: time every translation; the CLI prints [`stats`] at the end.
pub fn stats_on() -> bool { static L: std::sync::OnceLock<bool> = std::sync::OnceLock::new(); env_on(&L, "ZIPP_A64_STATS") }
/// `ZIPP_A64_LOG=1`: one line per body, and on Linux a register dump on a fault.
fn log_on() -> bool { static L: std::sync::OnceLock<bool> = std::sync::OnceLock::new(); env_on(&L, "ZIPP_A64_LOG") }
/// `ZIPP_A64_CODE=file` appends every published body: its address, the x86-64 bytes, the A64
/// words and which instruction became which word, to lay a profile's samples over.
#[cold]
fn dump_code(at: usize, x86: &[u8], words: &[u32], map: &[(u32, u32)]) {
    use std::io::Write;
    let Some(p) = std::env::var_os("ZIPP_A64_CODE") else { return };
    let mut b = Vec::with_capacity(32 + x86.len() + words.len() * 4 + map.len() * 8);
    b.extend_from_slice(&(at as u64).to_le_bytes());
    for n in [x86.len(), words.len(), map.len()] { b.extend_from_slice(&(n as u32).to_le_bytes()); }
    b.extend_from_slice(x86);
    for w in words { b.extend_from_slice(&w.to_le_bytes()); }
    for (o, w) in map { b.extend_from_slice(&o.to_le_bytes()); b.extend_from_slice(&w.to_le_bytes()); }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) { let _ = f.write_all(&b); }
}
fn code_on() -> bool { static L: std::sync::OnceLock<bool> = std::sync::OnceLock::new(); env_on(&L, "ZIPP_A64_CODE") }
fn dump_on() -> bool { static L: std::sync::OnceLock<bool> = std::sync::OnceLock::new(); env_on(&L, "ZIPP_A64_DUMP") }
/// `ZIPP_A64_CHECK=1` (tests): every indirect call and jump is checked against its mark, before
/// it is made, and the emulated stack pointer around every call between bodies.
fn check_on() -> bool { static L: std::sync::OnceLock<bool> = std::sync::OnceLock::new(); env_on(&L, "ZIPP_A64_CHECK") }

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
/// bodies, declined, x86 instructions, x86 bytes, A64 instructions, ns translating, ns publishing, ns translating on a helper thread
static ST: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
fn count(k: usize, n: u64) { ST[k].fetch_add(n, Relaxed); }
/// Bodies compiled so far in this process.
#[allow(dead_code)]
pub fn bodies() -> usize { ST[0].load(Relaxed) as usize }
/// One line for the end of a run.
pub fn stats() -> String {
    let s: Vec<u64> = ST.iter().map(|x| x.load(Relaxed)).collect();
    let per = |ns: u64| ns as f64 / s[2].max(1) as f64;
    format!(
        "[a64] bodies {} declined {} x86_insns {} x86_bytes {} a64_insns {} translate_ms {:.3} ({:.1} ns/insn; {:.3} on helper threads) publish_ms {:.3} ({:.1} us/body)",
        s[0], s[1], s[2], s[3], s[4], s[5] as f64 / 1e6, per(s[5]), s[7] as f64 / 1e6, s[6] as f64 / 1e6, s[6] as f64 / 1e3 / s[0].max(1) as f64
    )
}

// ── one body for the engine ──
thread_local! {
    static SCRATCH: std::cell::Cell<Option<Box<Scratch>>> = const { std::cell::Cell::new(None) };
}

/// Translate `x86`, on any thread. `None`: declined.
pub fn lower_body(x86: &[u8]) -> Option<Body> {
    if log_on() || dump_on() { debug_dump(x86); }
    let t0 = stats_on().then(std::time::Instant::now);
    let mut s = SCRATCH.try_with(|s| s.take()).ok().flatten().unwrap_or_default();
    let r = match s.run(x86) {
        Ok(n) => {
            let mut b = s.body();
            if let Some(t0) = t0 {
                let ns = t0.elapsed().as_nanos() as u64;
                count(5, ns);
                if std::thread::current().name() == Some("zipp-jit") { count(7, ns); }
            }
            if code_on() || log_on() { b.kept = Some((x86.to_vec(), s.full_map())); }
            count(0, 1); count(2, n as u64); count(3, x86.len() as u64); count(4, b.end as u64);
            Some(b)
        }
        Err(e) => {
            count(1, 1);
            if log_on() { eprintln!("[a64] DECLINE {e}"); }
            if let Some(p) = std::env::var_os("ZIPP_A64_DECLINES") {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) { let _ = f.write_all(format!("{e}\n").as_bytes()); }
            }
            if std::env::var_os("ZIPP_A64_STRICT").is_some() { eprintln!("[a64] STRICT: declined a body: {e}"); std::process::abort(); }
            None
        }
    };
    let _ = SCRATCH.try_with(|c| c.set(Some(s)));
    r
}

impl Body {
    /// Hand the code to `copy`, which puts it where it will run and has [`link`]
    /// called with that address; where that is.
    pub fn publish<R>(&mut self, copy: impl FnOnce(&mut [u8], &dyn Fn(&mut [u8], usize) -> usize) -> Option<(R, usize)>) -> Option<R> {
        let t0 = stats_on().then(std::time::Instant::now);
        let (end, far) = (self.end, &self.far);
        let len = std::cell::Cell::new(0);
        // SAFETY (both): the words as bytes, little-endian like the instruction
        // stream, and back again; `copy` passes on the slice it was given.
        let bytes = unsafe { core::slice::from_raw_parts_mut(self.words.as_mut_ptr().cast::<u8>(), self.words.len() * 4) };
        let (r, at) = copy(bytes, &|b, base| {
            debug_assert!(b.as_ptr() as usize % 4 == 0 && base % 4 == 0);
            len.set(4 * link(unsafe { core::slice::from_raw_parts_mut(b.as_mut_ptr().cast::<u32>(), b.len() / 4) }, end, far, base));
            len.get()
        })?;
        if let Some(t0) = t0 { count(6, t0.elapsed().as_nanos() as u64); }
        if check_on() || log_on() { register(at, len.get()); }
        if let Some((x86, map)) = &self.kept {
            if code_on() { dump_code(at, x86, &self.words[..end as usize], map); }
            if log_on() { eprintln!("[a64] ok {} insns {} bytes -> {} insns at {at:#x}", map.len() - 1, x86.len(), len.get() / 4); }
        }
        Some(r)
    }
}

/// `ZIPP_A64_DUMP=file` appends every body's x86 bytes (length first) for the offline tools.
#[cold]
fn debug_dump(x86: &[u8]) {
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", windows)))]
    install_trap();
    if let Some(p) = std::env::var_os("ZIPP_A64_DUMP") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) { let _ = f.write_all(&(x86.len() as u32).to_le_bytes()); let _ = f.write_all(x86); }
    }
}

// ── checks (ZIPP_A64_CHECK) ──
static BODIES: std::sync::RwLock<Vec<(usize, usize)>> = std::sync::RwLock::new(Vec::new());
/// Sorted and disjoint: a new body replaces the freed ones it lies over.
fn is_jit(a: usize) -> bool { let b = BODIES.read().unwrap(); let k = b.partition_point(|x| x.0 <= a); k > 0 && a < b[k - 1].1 }
fn register(p: usize, len: usize) {
    let mut b = BODIES.write().unwrap();
    b.retain(|&(s, e)| p + len <= s || p >= e);
    let k = b.partition_point(|x| x.0 < p);
    b.insert(k, (p, p + len));
}

/// A constant target must be what its call site says it is.
fn check_target(a: usize, body: bool) -> Res<()> {
    if is_jit(a) == body { return Ok(()); }
    eprintln!("[a64] MARK: constant target {a:#x} is {} but the site says {}", if body { "not a body" } else { "a body" }, if body { "body" } else { "helper" });
    std::process::abort()
}

/// Emit the run-time check of one site, and make the static one when the constant is in sight.
#[cold]
fn check_site(t: &mut T, ins: &[I], k: usize, x: u8, body: bool, tail: bool) -> Res<()> {
    for p in ins[..k].iter().rev().take(10) {
        if p.k == K::MovRI && p.r == x { check_target(p.imm as usize, body)?; break; }
        if p.r == x || p.rm == Rm::R(x) || leaves(p.k) || matches!(p.k, K::Jcc(_) | K::Call | K::CallR) { break; }
    }
    // a jump into this body (jump tables) has its target in the body being built, not yet registered
    let local = tail && body && ins[..k].iter().rev().take(4).any(|p| p.k == K::Lea);
    #[cfg(target_arch = "aarch64")]
    if !local {
        t.mov(true, T0, g(x));
        t.movi(T1, (ins[k].off as u64) << 2 | (tail as u64) << 1 | body as u64, true);
        t.movi(T3, chk_stub as *const () as u64, true);
        t.e(0xd63f0000 | T3 << 5);
    }
    let _ = (t, local);
    Ok(())
}

#[cfg(target_arch = "aarch64")]
extern "C" fn check_call(target: usize, site: u64, sp: usize, rsp: usize) {
    // a helper is called with rsp and sp multiples of 16; before a jump to one rsp is 8 past it
    if site & 1 == 0 && !(rsp % 16 == 0 && sp == rsp - 16 || rsp % 16 == 8 && site & 2 != 0) {
        eprintln!("[a64] STACK: at x86 offset {:#x} a helper is called with rsp {rsp:#x} and sp {sp:#x}", site >> 2);
        std::process::abort();
    }
    if is_jit(target) != (site & 1 != 0) {
        eprintln!("[a64] MARK: the site at x86 offset {:#x} is marked {} but calls {target:#x}, which is {}", site >> 2, if site & 1 != 0 { "body" } else { "helper" }, if is_jit(target) { "a body" } else { "not one" });
        std::process::abort();
    }
}

/// Called by checked code with the target in x16 and the site in x17: keeps every register but x15 and the flags.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn chk_stub() {
    core::arch::naked_asm!(
        "mov x15, sp",
        "and sp, x15, #-16",
        "stp x29, x30, [sp, #-16]!",
        "mov x29, sp",
        "sub sp, sp, #672",
        "stp x0, x1, [sp, #0]", "stp x2, x3, [sp, #16]", "stp x4, x5, [sp, #32]", "stp x6, x7, [sp, #48]",
        "stp x8, x9, [sp, #64]", "stp x10, x11, [sp, #80]", "stp x12, x13, [sp, #96]", "stp x14, x15, [sp, #112]",
        "stp x16, x17, [sp, #128]", "mrs x0, nzcv", "str x0, [sp, #144]",
        "stp q0, q1, [sp, #160]", "stp q2, q3, [sp, #192]", "stp q4, q5, [sp, #224]", "stp q6, q7, [sp, #256]",
        "stp q8, q9, [sp, #288]", "stp q10, q11, [sp, #320]", "stp q12, q13, [sp, #352]", "stp q14, q15, [sp, #384]",
        "stp q16, q17, [sp, #416]", "stp q18, q19, [sp, #448]", "stp q30, q31, [sp, #480]",
        "str x15, [sp, #152]",
        "mov x0, x16",
        "mov x1, x17",
        "mov x2, x15",
        "mov x3, x28",
        "bl {check}",
        "ldp q0, q1, [sp, #160]", "ldp q2, q3, [sp, #192]", "ldp q4, q5, [sp, #224]", "ldp q6, q7, [sp, #256]",
        "ldp q8, q9, [sp, #288]", "ldp q10, q11, [sp, #320]", "ldp q12, q13, [sp, #352]", "ldp q14, q15, [sp, #384]",
        "ldp q16, q17, [sp, #416]", "ldp q18, q19, [sp, #448]", "ldp q30, q31, [sp, #480]",
        "ldr x0, [sp, #144]", "msr nzcv, x0",
        "ldp x0, x1, [sp, #0]", "ldp x2, x3, [sp, #16]", "ldp x4, x5, [sp, #32]", "ldp x6, x7, [sp, #48]",
        "ldp x8, x9, [sp, #64]", "ldp x10, x11, [sp, #80]", "ldp x12, x13, [sp, #96]", "ldp x14, x15, [sp, #112]",
        "ldp x16, x17, [sp, #128]",
        "ldr x15, [sp, #152]",
        "mov sp, x29",
        "ldp x29, x30, [sp], #16",
        "mov sp, x15",
        "ret",
        check = sym check_call,
    )
}

// ── entry from Rust ──
/// `(entry, a..g)`: AAPCS64 in, the bodies' convention inside. x28 is the emulated `rsp`,
/// with the 32-byte home area and three stack arguments above the return address.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn enter_stub(entry: usize, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64) -> u64 {
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-48]!",
        "stp x27, x28, [sp, #16]",
        "sub x28, sp, #80",
        "sub sp, x28, #16",
        "mov x27, #0x7ffd",
        "mov x29, #0x7ff9",
        "stp x5, x6, [x28, #32]",
        "str x7, [x28, #48]",
        "mov x16, x0",
        "mov x0, x1",
        "mov x1, x2",
        "mov x2, x3",
        "mov x3, x4",
        "adr x17, 2f",
        "str x17, [x28, #-8]!",
        "blr x16",
        "2:",
        "mov x0, x8",
        "add sp, x28, #80",
        "ldp x27, x28, [sp, #16]",
        "ldp x29, x30, [sp], #48",
        "ret",
    )
}

/// Enter a compiled body with up to seven win64 integer arguments.
/// # Safety
/// `entry` is a live body that takes these arguments.
#[cfg(target_arch = "aarch64")]
#[inline]
pub unsafe fn enter(entry: usize, a: [u64; 7]) -> u64 { enter_stub(entry, a[0], a[1], a[2], a[3], a[4], a[5], a[6]) }

/// A fault inside a body, for the log: registers, which body, and the emulated stack.
#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
fn install_trap() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        extern "C" { fn sigaction(s: i32, a: *const Sa, o: *mut Sa) -> i32; fn _exit(c: i32) -> !; fn sigaltstack(a: *const St, b: *mut St) -> i32; }
        #[repr(C)] struct Sa { h: usize, mask: [u64; 16], flags: i32, rest: usize }
        #[repr(C)] struct St { sp: *mut u8, flags: i32, size: usize }
        extern "C" fn h(sig: i32, _: usize, uc: *const u64) {
            unsafe {
                let m = uc.add(22);
                let (pc, sp) = (*m.add(33), *m.add(32));
                eprintln!("[trap] sig {sig} fault {:#x} pc {pc:#x} sp {sp:#x} lr {:#x}", *m, *m.add(31));
                for r in 0..31 { eprint!("x{r}={:#x} ", *m.add(1 + r)); }
                eprintln!();
                let b = BODIES.read().unwrap();
                let wh = |w: usize| b.iter().enumerate().find(|(_, &(s, e))| w >= s && w < e).map_or(String::new(), |(n, &(s, _))| format!("body {n} +{:#x}", w - s));
                eprintln!("[trap] pc in {:?} lr in {:?}", wh(pc as usize), wh(*m.add(31) as usize));
                let xs = *m.add(29) as usize;
                for q in -20i64..40 { let w = *((xs as i64 + 8 * q) as *const u64) as usize; eprintln!("[trap] x28{:+}: {w:#x} {}", 8 * q, wh(w)); }
                _exit(139)
            }
        }
        let st = St { sp: Box::leak(vec![0u8; 1 << 18].into_boxed_slice()).as_mut_ptr(), flags: 0, size: 1 << 18 };
        sigaltstack(&st, std::ptr::null_mut());
        let a = Sa { h: h as *const () as usize, mask: [0; 16], flags: 4 | 0x0800_0000, rest: 0 };
        for s in [11, 7, 4, 5] { sigaction(s, &a, std::ptr::null_mut()); }
    });
}

/// The same on Windows. It writes to the standard error handle itself: a test's
/// `eprintln!` is captured, and lost with the process.
#[cfg(all(target_arch = "aarch64", windows))]
fn install_trap() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    extern "system" {
        fn AddVectoredExceptionHandler(first: u32, h: extern "system" fn(*const [*const u64; 2]) -> i32) -> *mut core::ffi::c_void;
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
        fn ReadProcessMemory(process: isize, from: usize, to: *mut u64, len: usize, done: *mut usize) -> i32;
        fn GetCurrentProcess() -> isize;
    }
    extern "system" fn h(p: *const [*const u64; 2]) -> i32 {
        use std::{fmt::Write as _, io::Write as _};
        // SAFETY: the system passes the record and the context of the fault. EXCEPTION_RECORD:
        // code, flags; record; address; count; info. CONTEXT: flags, cpsr; x0..x30; sp; pc.
        let (code, info, x) = unsafe { let [r, c] = *p; (*r as u32, [*r.add(4), *r.add(5)], core::slice::from_raw_parts(c.add(1), 33)) };
        if !matches!(code, 0xC000_0005 | 0xC000_001D | 0xC000_00FD) { return 0; }
        let word = |at: usize| { let mut w = 0u64; (unsafe { ReadProcessMemory(GetCurrentProcess(), at, &mut w, 8, core::ptr::null_mut()) } != 0).then_some(w) };
        let (mut lo, mut hi) = (0, 0);
        unsafe { GetCurrentThreadStackLimits(&mut lo, &mut hi) };
        let mut s = String::new();
        let _ = writeln!(s, "[trap] {code:#x} access {} at {:#x} pc {:#x} sp {:#x} lr {:#x} stack {lo:#x}..{hi:#x} thread {:?}", info[0], info[1], x[32], x[31], x[30], std::thread::current().name());
        for (r, v) in x[..31].iter().enumerate() { let _ = write!(s, "x{r}={v:#x} "); }
        let b = BODIES.try_read();
        let wh = |w: usize| b.as_ref().ok().and_then(|b| b.iter().rposition(|&(s, e)| w >= s && w < e).map(|n| format!("body {n} +{:#x}", w - b[n].0))).unwrap_or_default();
        let _ = writeln!(s, "\n[trap] pc in {:?} lr in {:?} helper at {:#x}", wh(x[32] as usize), wh(x[30] as usize), enter_stub as *const () as usize);
        for q in -8i64..8 { let at = (x[32] as i64 + 8 * q) as usize; let _ = writeln!(s, "[trap] pc{:+}: {:x?}", 8 * q, word(at)); }
        for q in -20i64..40 { let w = word((x[28] as i64 + 8 * q) as usize); let _ = writeln!(s, "[trap] x28{:+}: {w:x?} {}", 8 * q, wh(w.unwrap_or(0) as usize)); }
        let _ = std::io::stderr().write_all(s.as_bytes());
        0
    }
    ONCE.call_once(|| { unsafe { AddVectoredExceptionHandler(1, h) }; });
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::super::{finalize_code, X64Asm};
    use dynasmrt::{DynasmApi, DynasmLabelApi};

    /// Publish a body that returns `n` in one of two shapes, run it, free it, again and again:
    /// freed memory comes back at the same address, so a stale instruction cache shows as a
    /// wrong number or a crash. Real hardware only; an emulator tracks writes itself.
    fn publish_and_run(rounds: u32, salt: u32) {
        let mut seen = std::collections::HashSet::new();
        let (mut again, mut kept) = (0, vec![]);
        for n in 0..rounds {
            let v = n ^ salt;
            let mut ops = X64Asm::new(0);
            for _ in 0..n % 7 { dynasm!(ops ; add rdx, 1); }
            if n % 2 == 0 { dynasm!(ops ; mov eax, v as i32 ; ret); }
            else { dynasm!(ops ; mov ecx, v as i32 ; test ecx, ecx ; jz >zero ; mov eax, ecx ; ret ; zero: ; xor eax, eax ; ret); }
            let c = finalize_code(ops).expect("translated");
            again += !seen.insert(c.as_ptr() as usize) as u32;
            assert_eq!(unsafe { super::enter(c.as_ptr() as usize, [0; 7]) } as u32, v, "round {n} at {:p}", c.as_ptr());
            if n % 64 == 0 { kept.push((c, v)); }
        }
        for (c, v) in &kept { assert_eq!(unsafe { super::enter(c.as_ptr() as usize, [0; 7]) } as u32, *v); }
        eprintln!("{rounds} bodies, {again} at an address used before");
    }

    #[test]
    fn a64_published_code_is_what_runs() { publish_and_run(20_000, 0); }

    #[test]
    fn a64_published_code_is_what_runs_on_several_threads() {
        let t: Vec<_> = (1..5).map(|k| std::thread::spawn(move || publish_and_run(5_000, k * 0x0101_0101))).collect();
        for t in t { t.join().unwrap(); }
    }

    /// A body published by one thread and run by another at once: the context
    /// synchronisation the reader needs comes with its first call here.
    #[test]
    fn a64_published_code_runs_on_another_thread() {
        let (tx, rx) = std::sync::mpsc::channel::<(usize, u32)>();
        let (back, done) = std::sync::mpsc::channel::<()>();
        let t = std::thread::spawn(move || for (at, v) in rx { assert_eq!(unsafe { super::enter(at, [0; 7]) } as u32, v); back.send(()).unwrap(); });
        for n in 0..5_000u32 {
            let mut ops = X64Asm::new(0);
            dynasm!(ops ; mov eax, n as i32 ; ret);
            let c = finalize_code(ops).unwrap();
            tx.send((c.as_ptr() as usize, n)).unwrap();
            done.recv().unwrap();
        }
        drop(tx);
        t.join().unwrap();
    }

    /// `<stub:mega_prop_probe>` answers in the zero and sign flags of the instruction before its
    /// `ret`; its callers branch on them straight after the call. The flags before each ending
    /// say something else, so an ending whose flags are lost gives a wrong number here.
    #[test]
    fn a64_a_stub_answers_in_its_last_flags() {
        for (n, want) in [(0u64, 100u32), (1, 200), (2, 300)] {
            let mut ops = X64Asm::new(0);
            dynasm!(ops
                ; mov eax, ecx
                ; call >stub
                ; js >miss
                ; jnz >getter
                ; mov eax, 100
                ; ret
                ; getter:
                ; mov eax, 200
                ; ret
                ; miss:
                ; mov eax, 300
                ; ret
                ; stub:
                ; cmp eax, 1
                ; je >one
                ; ja >two
                ; mov edx, 7
                ; test edx, edx
                ; js >two
                ; xor ecx, ecx
                ; ret
                ; one:
                ; xor ecx, ecx
                ; inc ecx
                ; ret
                ; two:
                ; or ecx, -1
                ; ret
            );
            let c = finalize_code(ops).expect("translated");
            assert_eq!(unsafe { super::enter(c.as_ptr() as usize, [n, 0, 0, 0, 0, 0, 0]) } as u32, want, "answer {n}");
        }
    }

    /// The clock the tier thresholds are compared with runs at about 4 GHz.
    #[test]
    fn a64_clock_is_scaled() {
        let (t, c) = (std::time::Instant::now(), crate::codegen::cycle_stamp());
        while t.elapsed().as_millis() < 50 { std::hint::spin_loop(); }
        let (c, ns) = (crate::codegen::cycle_stamp() - c, t.elapsed().as_nanos() as u64);
        let r = c as f64 / ns as f64;
        eprintln!("cycle_stamp: {r:.3} ticks per ns");
        assert!((3.0..5.0).contains(&r), "{r}");
    }
}
