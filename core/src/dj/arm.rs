//! Writes ARM64 machine code for the translator of Java, and has what all of that code shares.
//!
//! gen.rs says what it wants in the words of the other processor (a64/jit/x86.rs), and there is one gen.rs for both. So this has the same numbers for registers and conditions, and each
//! instruction does here what it does there; what is not that is said where it is. Two things that this processor does by itself: a call leaves the way back in x30, so each method puts it
//! on the stack where it begins (`begin`), 16 bytes for each, and `ret` takes it from there. And there are two kinds of conditions, behind whole numbers and behind those with a point.
//!
//! Which register is which: rax, rcx, rdx, rsi, rdi, r8 to r11 are those with the same number, 0 to 11, which functions may use as well; rbx, rbp, r12 to r15 are x19 to x24, which functions
//! leave alone. xmm0 to xmm7 are v0 to v7, and xmm8 to xmm15 v16 to v23. x12 to x17, v30 and v31 are for a moment: nothing outside of one instruction or one of the pieces below knows them.
use super::*;

pub const RAX: u8 = 0;
pub const RCX: u8 = 1;
pub const RDX: u8 = 2;
pub const RBX: u8 = 3;
pub const RBP: u8 = 5;
pub const RSI: u8 = 6;
pub const RDI: u8 = 7;
/// No index
const NOX: u8 = 0xff;
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Mem { pub b: u8, pub x: u8, pub s: u8, pub d: i32 }
pub fn at(b: u8, d: i32) -> Mem { Mem { b, x: NOX, s: 0, d } }
pub fn idx(b: u8, x: u8, s: u8, d: i32) -> Mem { Mem { b, x, s, d } }
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Rm { R(u8), M(Mem), P(u64) }
impl From<u8> for Rm { fn from(r: u8) -> Rm { Rm::R(r) } }
impl From<Mem> for Rm { fn from(m: Mem) -> Rm { Rm::M(m) } }
use Rm::*;

pub const B: u8 = 2;
pub const AE: u8 = 3;
pub const E: u8 = 4;
pub const NE: u8 = 5;
pub const BE: u8 = 6;
pub const A: u8 = 7;
pub const S: u8 = 8;
pub const P_: u8 = 10;
pub const L: u8 = 12;
pub const GE: u8 = 13;
pub const LE: u8 = 14;
pub const G: u8 = 15;
/// The conditions as this processor has them: behind a comparison of whole numbers, and of numbers with a point. There "below" is true if one of them is none.
const CC: [[u32; 16]; 2] = [[6, 7, 3, 2, 0, 1, 9, 8, 4, 5, 6, 7, 11, 10, 13, 12], [6, 7, 11, 10, 0, 1, 13, 12, 4, 5, 6, 7, 11, 10, 13, 12]];
pub const ADD: u8 = 0;
pub const OR: u8 = 1;
pub const AND: u8 = 4;
pub const SUB: u8 = 5;
pub const XOR: u8 = 6;
pub const CMP: u8 = 7;
pub const SHL: u8 = 4;
pub const SHR: u8 = 5;
pub const SAR: u8 = 7;
pub const NOT: u8 = 2;
pub const NEG: u8 = 3;
pub const IMUL: u8 = 5;
pub const N: u8 = 0;
pub const P66: u8 = 0x66;
pub const PF3: u8 = 0xf3;
pub const PF2: u8 = 0xf2;

/// A register of this machine by its own number
const fn x(n: u8) -> u8 { 32 + n }
/// For a moment: an address, a value, a constant; and one with a point
const T: u32 = 16;
const U: u32 = 17;
const I: u32 = 15;
const V: u32 = 31;
/// Nothing, or the stack
const Z: u32 = 31;
fn g(r: u8) -> u32 { if r >= 32 { r as u32 - 32 } else { [0, 1, 2, 19, 99, 20, 6, 7, 8, 9, 10, 11, 21, 22, 23, 24][r as usize] } }
fn v(r: u8) -> u32 { if r >= 32 { r as u32 - 32 } else { r as u32 + (r as u32 & 8) } }

/// `at` is where b[0] will be when it runs.
pub struct Asm { pub b: Vec<u8>, pub at: u64, pub bmi: bool, /* the last comparison was one of numbers with a point */ point: bool, /* nobody may ask for flags: on the other processor they are something else now */ lost: bool }
impl Asm {
    pub fn new(at: u64, _: bool, bmi: bool) -> Asm { Asm { b: Vec::with_capacity(4096), at, bmi, point: false, lost: false } }
    pub fn len(&self) -> usize { self.b.len() }
    pub fn here(&self) -> u64 { self.at + self.b.len() as u64 }
    pub fn u8(&mut self, v: u8) { self.b.push(v); }
    pub fn u16(&mut self, v: u16) { self.b.extend_from_slice(&v.to_le_bytes()); }
    pub fn u32(&mut self, v: u32) { self.b.extend_from_slice(&v.to_le_bytes()); }
    pub fn u64(&mut self, v: u64) { self.b.extend_from_slice(&v.to_le_bytes()); }
    /// Behind data: instructions lie at multiples of four.
    pub fn even(&mut self) { while self.len() & 3 != 0 { self.u8(0); } }
    /// Three registers
    fn op(&mut self, i: u32, w: bool, d: u32, n: u32, m: u32) { self.u32(i | (w as u32) << 31 | m << 16 | n << 5 | d); }
    // ---- constants and addresses ----
    fn con(&mut self, d: u32, k: u64) {
        if k >> 32 == 0 && k >> 16 == 0xffff { return self.u32(0x1280_0000 | (!k as u32 & 0xffff) << 5 | d); }
        let h = |j: u32| (k >> (16 * j)) as u32 & 0xffff;
        let (zeros, ones) = ((0..4).filter(|j| h(*j) == 0).count(), (0..4).filter(|j| h(*j) == 0xffff).count());
        // something near this code, by its distance
        let far = (k >> 12) as i64 - (self.here() >> 12) as i64;
        if zeros.max(ones) < 2 && far.abs() < 1 << 20 { self.page(d, k); if k & 4095 != 0 { self.u32(0x9100_0000 | (k as u32 & 4095) << 10 | d << 5 | d); } return; }
        let (skip, mut first) = (if ones > zeros { 0xffff } else { 0 }, true);
        for j in 0..4 {
            if h(j) == skip && !(j == 3 && first) { continue; }
            let i = if !first { 0xf280_0000 | h(j) << 5 } else if skip != 0 { 0x9280_0000 | (!h(j) & 0xffff) << 5 } else { 0xd280_0000 | h(j) << 5 };
            self.u32(i | j << 21 | d);
            first = false;
        }
    }
    /// Where the page of a place begins that is less than 4 GiB away
    fn page(&mut self, d: u32, a: u64) { let k = (a >> 12) as i64 - (self.here() >> 12) as i64; debug_assert!(k.abs() < 1 << 20); self.u32(0x9000_0000 | (k as u32 & 3) << 29 | (k as u32 >> 2 & 0x7ffff) << 5 | d); }
    /// d = n + k. Leaves the flags alone
    fn plus(&mut self, w: bool, d: u32, n: u32, k: i64) {
        let (i, a) = (if k < 0 { 0x5100_0000 } else { 0x1100_0000 }, k.unsigned_abs() as u32);
        if k.unsigned_abs() >= 1 << 24 { self.con(I, if w { k as u64 } else { k as u32 as u64 }); return self.op(0x0b00_0000, w, d, n, I); }
        let mut n = n;
        if a >> 12 != 0 { self.op(i | 1 << 22 | (a >> 12) << 10, w, d, n, 0); n = d; if a & 4095 == 0 { return; } }
        if a & 4095 != 0 || n != d || !w { self.op(i | (a & 4095) << 10, w, d, n, 0); }
    }
    /// Read or write 1 << size bytes. `how`: 0 write, 1 read, 2 with its sign to 64 bits, 3 to 32
    fn ls(&mut self, size: u32, point: bool, how: u32, t: u32, m: impl Into<Rm>) {
        let i = size << 30 | (point as u32) << 26 | how << 22 | t;
        let (mut b, mut d) = match m.into() {
            M(Mem { b, x: NOX, d, .. }) => (g(b), d),
            M(Mem { b, x, s, d: 0 }) if s == 0 || s as u32 == size => return self.u32(0x3820_6800 | i | g(x) << 16 | ((s != 0) as u32) << 12 | g(b) << 5),
            M(Mem { b, x, s, d }) => { self.op(0x0b00_0000 | (s as u32) << 10, true, T, g(b), g(x)); (T, d) }
            P(a) => { self.page(T, a); (T, a as i32 & 4095) }
            R(_) => unreachable!(),
        };
        let fits = |d: i32| d >= 0 && d & ((1 << size) - 1) == 0 && d >> size < 4096;
        if !fits(d) && !(-256..256).contains(&d) {
            // (what is too far away in one step may be near its page)
            let low = if (0..1 << 24).contains(&d) && fits(d & 4095) { d & 4095 } else { 0 };
            self.plus(true, T, b, (d - low) as i64);
            (b, d) = (T, low);
        }
        self.u32(i | b << 5 | if fits(d) { 0x3900_0000 | (d as u32 >> size) << 10 } else { 0x3800_0000 | (d as u32 & 0x1ff) << 12 });
    }
    /// An operand to a register, if it is not in one
    fn any(&mut self, w: bool, s: Rm) -> u32 { match s { R(r) => g(r), m => { self.ls(2 + w as u32, false, 1, U, m); U } } }
    fn anyx(&mut self, w: bool, s: Rm) -> u32 { match s { R(r) => v(r), m => { self.ls(2 + w as u32, true, 1, V, m); V } } }
    // ---- moves ----
    pub fn mov(&mut self, w: bool, d: u8, s: impl Into<Rm>) { match s.into() { R(s) => if !w || s != d { self.op(0x2a00_0000, w, g(d), Z, g(s)) }, m => self.ls(2 + w as u32, false, 1, g(d), m) } }
    pub fn store(&mut self, w: bool, m: impl Into<Rm>, s: u8) { self.ls(2 + w as u32, false, 0, g(s), m); }
    pub fn store8(&mut self, m: Mem, s: u8) { self.ls(0, false, 0, g(s), m); }
    pub fn store16(&mut self, m: Mem, s: u8) { self.ls(1, false, 0, g(s), m); }
    fn put(&mut self, size: u32, m: Mem, k: u64) { let r = if k == 0 { Z } else { self.con(U, k); U }; self.ls(size, false, 0, r, m); }
    pub fn store_i(&mut self, w: bool, m: Mem, k: i32) { self.put(2 + w as u32, m, if w { k as i64 as u64 } else { k as u32 as u64 }); }
    pub fn store8_i(&mut self, m: Mem, k: u8) { self.put(0, m, k as u64); }
    pub fn store16_i(&mut self, m: Mem, k: u16) { self.put(1, m, k as u64); }
    /// A constant; leaves the flags alone.
    pub fn movi(&mut self, d: u8, k: u64) { self.con(g(d), k); }
    pub fn lea(&mut self, w: bool, d: u8, m: Mem) {
        if m.x == NOX { if m.d == 0 { self.mov(w, d, m.b); } else { self.plus(w, g(d), g(m.b), m.d as i64); } return; }
        self.op(0x0b00_0000 | (m.s as u32) << 10, w, g(d), g(m.b), g(m.x));
        if m.d != 0 { self.plus(w, g(d), g(d), m.d as i64); }
    }
    /// Extension of 8 (n 0), 16 (1) or 32 bits (2) to 64 (w) or 32
    pub fn movzx(&mut self, n: u8, d: u8, s: impl Into<Rm>) { match s.into() { R(s) => self.u32([0x5300_1c00, 0x5300_3c00, 0x5300_7c00][n as usize] | g(s) << 5 | g(d)), m => self.ls(n as u32, false, 1, g(d), m) } }
    pub fn movsx(&mut self, n: u8, w: bool, d: u8, s: impl Into<Rm>) {
        match s.into() {
            R(s) => self.u32(if w { 0x9340_0000 } else { 0x1300_0000 } | (8 << n) - 1 << 10 | g(s) << 5 | g(d)),
            m => self.ls(n as u32, false, if w { 2 } else if n == 2 { 1 } else { 3 }, g(d), m),
        }
    }
    // ---- arithmetic. add, and, or and xor say nothing about what they have made ----
    pub fn alu(&mut self, op: u8, w: bool, d: u8, s: impl Into<Rm>) { let m = self.any(w, s.into()); self.alu_(op, w, g(d), m); }
    fn alu_(&mut self, op: u8, w: bool, d: u32, m: u32) {
        let i = match op { ADD => 0x0b00_0000, OR => 0x2a00_0000, AND => 0x0a00_0000, XOR => 0x4a00_0000, SUB | CMP => 0x6b00_0000, _ => unreachable!() };
        self.op(i, w, if op == CMP { Z } else { d }, d, m);
        (self.point, self.lost) = (false, !matches!(op, SUB | CMP));
    }
    /// Compare something in memory.
    pub fn alu_m(&mut self, op: u8, w: bool, m: Mem, s: u8) { assert!(op == CMP); let n = self.any(w, M(m)); self.alu_(CMP, w, n, g(s)); }
    pub fn alu_i(&mut self, op: u8, w: bool, d: impl Into<Rm>, k: i32) {
        let to = d.into();
        let d = self.any(w, to);
        (self.point, self.lost) = (false, !matches!(op, SUB | CMP));
        let c = if w { k as i64 as u64 } else { k as u32 as u64 };
        match op {
            ADD => self.plus(w, d, d, k as i64),
            // as `behind` looks for it
            SUB if k >= 4096 && k < 1 << 24 => { self.op(0x5140_0000 | (k as u32 >> 12) << 10, w, d, d, 0); self.op(0x7100_0000 | (k as u32 & 4095) << 10, w, d, d, 0); }
            SUB | CMP => {
                let (i, a) = (if k < 0 { 0x3100_0000 } else { 0x7100_0000 }, k.unsigned_abs());
                let to = if op == CMP { Z } else { d };
                if a < 4096 { self.op(i | a << 10, w, to, d, 0); }
                else if a & 4095 == 0 && a < 1 << 24 { self.op(i | 1 << 22 | (a >> 12) << 10, w, to, d, 0); }
                else { self.con(I, c); self.op(0x6b00_0000, w, to, d, I); }
            }
            _ => match bits(c, w) {
                Some(b) => self.op(match op { AND => 0x1200_0000, OR => 0x3200_0000, _ => 0x5200_0000 } | b, w, d, d, 0),
                None => { self.con(I, c); self.alu_(op, w, d, I); }
            },
        }
        if let (true, M(m)) = (op != CMP, to) { self.ls(2 + w as u32, false, 0, U, m); }
    }
    pub fn alu8_i(&mut self, op: u8, m: Mem, k: u8) { assert!(op == CMP); self.ls(0, false, 1, U, m); self.alu_i(CMP, false, x(U as u8), k as i32); }
    pub fn test(&mut self, w: bool, a: u8, b: u8) { self.op(0x6a00_0000, w, Z, g(a), g(b)); (self.point, self.lost) = (false, false); }
    pub fn test_m(&mut self, a: u8, m: Mem) { self.ls(2, false, 1, U, m); self.test(false, a, x(U as u8)); }
    pub fn test8_i(&mut self, a: Rm, k: u8) { let (R(r), Some(b)) = (a, bits(k as u64, false)) else { unreachable!() }; self.op(0x7200_0000 | b, false, Z, g(r), 0); (self.point, self.lost) = (false, false); }
    /// (of a product of rax only the upper half comes, to rdx)
    pub fn g3(&mut self, op: u8, w: bool, a: u8) {
        let r = g(a);
        match op { NEG => { self.op(0x6b00_0000, w, r, Z, r); (self.point, self.lost) = (false, false); } NOT => self.op(0x2a20_0000, w, r, Z, r), IMUL if w => self.op(0x1b40_7c00, true, g(RDX), g(RAX), r), _ => unreachable!() }
    }
    pub fn imul(&mut self, w: bool, d: u8, s: impl Into<Rm>) { let m = self.any(w, s.into()); self.op(0x1b00_7c00, w, g(d), g(d), m); }
    pub fn imul_i(&mut self, w: bool, d: u8, s: u8, k: i32) { self.con(I, if w { k as i64 as u64 } else { k as u32 as u64 }); self.op(0x1b00_7c00, w, g(d), g(s), I); }
    /// rax divided by rcx to rax, or what is left to rdx. The smallest number and -1 make no trouble here.
    pub fn div(&mut self, w: bool, rem: bool) { if rem { self.op(0x1ac0_0c00, w, U, g(RAX), g(RCX)); self.op(0x1b00_8000 | g(RAX) << 10, w, g(RDX), U, g(RCX)); } else { self.op(0x1ac0_0c00, w, g(RAX), g(RAX), g(RCX)); } }
    pub fn shift_i(&mut self, op: u8, w: bool, d: u8, n: u8) {
        let (top, n) = (if w { 63 } else { 31 }, n as u32);
        let (r, s) = if op == SHL { (top + 1 - n & top, top - n) } else { (n, top) };
        self.op(if op == SAR { 0x1300_0000 } else { 0x5300_0000 } | (w as u32) << 22 | s << 10, w, g(d), g(d), r);
        self.lost = true;
    }
    /// `op` SHL, SHR or SAR of s by the number in n
    pub fn shiftx(&mut self, op: u8, w: bool, d: u8, s: u8, n: u8) { self.op(match op { SHL => 0x1ac0_2000, SHR => 0x1ac0_2400, _ => 0x1ac0_2800 }, w, g(d), g(s), g(n)); }
    pub fn shift(&mut self, op: u8, w: bool, d: u8) { self.shiftx(op, w, d, d, RCX); }
    /// Divide d by two; what is left goes to `odd`.
    pub fn half(&mut self, d: u8, odd: u8) { self.op(0x1200_0000, false, g(odd), g(d), 0); self.shift_i(SHR, false, d, 1); }
    fn cond(&self, c: u8) -> u32 { assert!(!self.lost); CC[self.point as usize][c as usize] }
    /// 1 or 0, to all of the register
    pub fn setcc(&mut self, c: u8, d: u8) { let c = self.cond(c); self.op(0x1a80_0400 | (c ^ 1) << 12, false, g(d), Z, Z); }
    pub fn cmov(&mut self, c: u8, w: bool, d: u8, s: u8) { let c = self.cond(c); self.op(0x1a80_0000 | c << 12, w, g(d), g(s), g(d)); }
    // ---- control ----
    /// A method begins: the way back goes to the stack.
    pub fn begin(&mut self) { self.u32(0xf81f_0ffe); }
    pub fn ret(&mut self) { self.u32(0xf841_07fe); self.back(); }
    /// The end of something that has not put it there
    fn back(&mut self) { self.u32(0xd65f_03c0); }
    pub fn jmp(&mut self, a: u64) { let d = a.wrapping_sub(self.here()) as i64; debug_assert!(d.abs() < 1 << 27); self.u32(0x1400_0000 | (d >> 2) as u32 & 0x3ff_ffff); }
    pub fn call(&mut self, a: u64) { self.jmp(a); let k = self.len() - 1; self.b[k] |= 0x80; self.fresh(); }
    /// Whoever comes here may bring flags.
    fn fresh(&mut self) { (self.point, self.lost) = (false, false); }
    pub fn jcc(&mut self, c: u8, a: u64) {
        let (c, d) = (self.cond(c), a.wrapping_sub(self.here()) as i64);
        if d.abs() < 1 << 20 { self.u32(0x5400_0000 | ((d >> 2) as u32 & 0x7ffff) << 5 | c); } else { self.u32(0x5400_0040 | c ^ 1); self.jmp(a); }
    }
    pub fn jmp_r(&mut self, a: impl Into<Rm>) { let r = self.to_go(a.into()); self.u32(0xd61f_0000 | r << 5); }
    pub fn call_r(&mut self, a: impl Into<Rm>) { let r = self.to_go(a.into()); self.u32(0xd63f_0000 | r << 5); self.fresh(); }
    fn to_go(&mut self, a: Rm) -> u32 { match a { R(r) => g(r), m => { self.ls(3, false, 1, T, m); T } } }
    /// Jumps whose goal is not known yet: what they return goes to `to`.
    pub fn jcc_(&mut self, c: u8) -> usize { let c = self.cond(c); self.u32(0x5400_0000 | c); self.len() - 4 }
    pub fn jmp_(&mut self) -> usize { self.u32(0x1400_0000); self.len() - 4 }
    pub fn jcc8(&mut self, c: u8) -> usize { self.jcc_(c) }
    pub fn jmp8(&mut self) -> usize { self.jmp_() }
    /// The address of something that comes later
    pub fn lea_(&mut self, d: u8) -> usize { self.u32(0x1000_0000 | g(d)); self.len() - 4 }
    pub fn to(&mut self, j: usize) { let to = self.len(); self.link(j, to); self.fresh(); }
    pub fn to8(&mut self, j: usize) { self.to(j); }
    /// The instruction at j says how far it is to `to`. (If that is too far there is too much code: nobody will run it.)
    pub fn link(&mut self, j: usize, to: usize) {
        let i = u32::from_le_bytes(self.b[j..j + 4].try_into().unwrap());
        let d = (to as i64 - j as i64 >> 2) as u32;
        let i = if i >> 26 == 5 { i & !0x3ff_ffff | d & 0x3ff_ffff } else { i & !(0x7ffff << 5) | (d & 0x7ffff) << 5 };
        self.b[j..j + 4].copy_from_slice(&i.to_le_bytes());
    }
    // ---- numbers with a point ----
    /// Those of all instructions with such registers that gen.rs uses
    pub fn sse(&mut self, pre: u8, _map: u8, op: u8, w: bool, r: u8, m: impl Into<Rm>, _: usize) { self.number(pre, op, w, r, m.into()); }
    fn number(&mut self, pre: u8, op: u8, w: bool, r: u8, m: Rm) {
        let dbl = pre == PF2 || pre == P66;
        let ty = (dbl as u32) << 22;
        match op {
            0x10 => self.ls(2 + dbl as u32, true, 1, v(r), m),
            0x11 => self.ls(2 + dbl as u32, true, 0, v(r), m),
            0x28 => { let m = self.anyx(true, m); self.u32(0x1e60_4000 | m << 5 | v(r)); }
            0x57 => { assert!(m == R(r)); self.u32(0x2f00_e400 | v(r)); }
            0x6e => { let m = self.any(w, m); self.u32(if w { 0x9e67_0000 } else { 0x1e27_0000 } | m << 5 | v(r)); }
            0x7e => { let R(d) = m else { unreachable!() }; self.u32(if w { 0x9e66_0000 } else { 0x1e26_0000 } | v(r) << 5 | g(d)); }
            0x2e => { let m = self.anyx(dbl, m); self.op(0x1e20_2000 | ty, false, 0, v(r), m); (self.point, self.lost) = (true, false); }
            0x58 | 0x59 | 0x5c | 0x5e => { let m = self.anyx(dbl, m); self.op(ty | match op { 0x58 => 0x1e20_2800, 0x59 => 0x1e20_0800, 0x5c => 0x1e20_3800, _ => 0x1e20_1800 }, false, v(r), v(r), m); }
            0x51 => { let m = self.anyx(dbl, m); self.op(0x1e21_c000 | ty, false, v(r), m, 0); }
            // from this kind to the other one
            0x5a => { let m = self.anyx(dbl, m); self.op(if dbl { 0x1e62_4000 } else { 0x1e22_c000 }, false, v(r), m, 0); }
            // whole numbers, and back: too big ones become the biggest and the smallest one, and what is no number 0, as Java wants it
            0x2a => { let m = self.any(w, m); self.op(0x1e22_0000 | ty, w, v(r), m, 0); }
            0x2c => { let m = self.anyx(dbl, m); self.op(0x1e38_0000 | ty, w, g(r), m, 0); }
            _ => unreachable!(),
        }
    }
    /// The same with a constant that comes behind the code: where to say (`link`) how far that is
    pub fn sse_k(&mut self, pre: u8, op: u8, r: u8, wide: bool) -> usize {
        let to = if op == 0x10 { v(r) } else { V };
        self.u32(if wide { 0x5c00_0000 } else { 0x1c00_0000 } | to);
        let j = self.len() - 4;
        if op != 0x10 { self.number(pre, op, false, r, R(x(V as u8))); }
        j
    }
    /// The other sign, and none
    pub fn flip(&mut self, dbl: bool, d: u8, _: u64) { self.op(0x1e21_4000 | (dbl as u32) << 22, false, v(d), v(d), 0); }
    pub fn abs(&mut self, dbl: bool, s: u8, _: u64) { self.op(0x1e20_c000 | (dbl as u32) << 22, false, 0, v(s), 0); }
    /// To a whole number: 8 the nearest one, 9 down, 10 up
    pub fn round(&mut self, d: u8, s: u8, how: u8) { self.op([0x1e64_4000, 0x1e65_4000, 0x1e64_c000][how as usize - 8], false, v(d), v(s), 0); }
}
/// A constant as and, or and xor can say it: how long the pattern is, and what is in it
fn bits(k: u64, w: bool) -> Option<u32> {
    let k = if w { k } else { k & 0xffff_ffff | k << 32 };
    if k == 0 || k == !0 { return None; }
    let mut n = 64;
    while n > 2 { let h = n / 2; if k >> h & (1 << h) - 1 != k & (1 << h) - 1 { break; } n = h; }
    let m = !0u64 >> (64 - n);
    let e = k & m;
    let ones = e.count_ones();
    // turned so that the ones begin at the bottom
    let r = (0..n).find(|r| (e >> r | e << (n - r) % 64) & m == (1u64 << ones) - 1)?;
    Some((n == 64) as u32 * (1 << 22) | ((n - r) % n) << 16 | ((!(n * 2 - 1) & 0x3f) | ones - 1) << 10)
}
/// Is w the way behind a call that has moved rbx by d? Then rbx is put back just before it: where that begins
pub unsafe fn behind(w: u64, d: u32) -> Option<u64> {
    let i = |k: u64| ((w - k) as *const u32).read();
    let low = 0x7100_0000 | 1 << 31 | (d & 4095) << 10 | 19 << 5 | 19;
    if i(4) != low { return None; }
    if d < 4096 { return Some(w - 4); }
    (i(8) == 0x5140_0000 | 1 << 31 | (d >> 12) << 10 | 19 << 5 | 19).then_some(w - 8)
}

/// What all code shares. What each piece gets and leaves alone is as in `stubs` for the other processor (mod.rs).
pub fn stubs(rx: u64, count: u32, data: u32) -> (Vec<u8>, Stubs) {
    // for a moment, too
    const X12: u8 = x(12);
    const X13: u8 = x(13);
    const X14: u8 = x(14);
    const LR: u8 = x(30);
    let mut a = Asm::new(rx, false, false);
    let mut s = Stubs { bmi: true, sse4: true, signs: [rx; 2], ..Default::default() };
    a.u64(0);
    let save = |a: &mut Asm| a.lea(true, X13, field(offset_of!(Dj, save)));
    let keep = |a: &mut Asm| { save(a); for k in 0..8 { a.store(true, at(X13, k * 8), gen::GP[k as usize]); } for k in 8..22 { a.sse(PF2, 1, 0x11, false, k - 6, at(X13, k as i32 * 8), 0); } };
    let load = |a: &mut Asm| { save(a); for k in 0..8 { a.mov(true, gen::GP[k as usize], at(X13, k * 8)); } for k in 8..22 { a.sse(PF2, 1, 0x10, false, k - 6, at(X13, k as i32 * 8), 0); } };
    // the function gets the `Vm` first, and what else it wants is there already
    let call = |a: &mut Asm, f: usize| { a.begin(); a.mov(true, RAX, 15u8); a.con(T, f as u64); a.call_r(x(T as u8)); a.u32(0xf841_07fe); };
    // enter(vm, code, registers, result of a call, ways back into the frames below, how many)
    s.enter = a.here();
    // stp x29, x30, x19 to x24
    for i in [0xa9bf_7bfd, 0xa9bf_53f3, 0xa9bf_5bf5, 0xa9bf_63f7] { a.u32(i); }
    a.mov(true, 15, RAX);
    a.u32(0x9100_03ec); // mov x12, sp
    a.store(true, field(offset_of!(Dj, sp)), X12);
    a.mov(true, RBX, RDX);
    a.mov(true, RAX, x(3));
    a.mov(true, 13, heapf(offset_of!(Heap, base)));
    a.mov(false, 14, field(offset_of!(Dj, left)));
    let home = a.lea_(LR);
    a.begin();
    a.test(true, x(5), x(5));
    let few = a.jcc_(E);
    let next = a.here();
    a.u32(0xf840_849e); // ldr x30, [x4], 8
    a.begin();
    a.alu_i(SUB, true, x(5), 1);
    a.jcc(NE, next);
    a.to(few);
    a.jmp_r(RCX);
    a.to(home);
    a.movi(RCX, RET);
    // why is in ecx
    let leave = a.here();
    a.store(true, field(offset_of!(Dj, val)), RAX);
    a.store(true, field(offset_of!(Dj, regs)), RBX);
    a.store(false, field(offset_of!(Dj, left)), 14);
    a.mov(false, RAX, RCX);
    a.mov(true, X12, field(offset_of!(Dj, sp)));
    a.u32(0x9100_019f); // mov sp, x12
    for i in [0xa8c1_63f7u32, 0xa8c1_5bf5, 0xa8c1_53f3, 0xa8c1_7bfd] { a.u32(i); }
    a.back();
    // a way out: what it means lies behind the call
    s.out = a.here();
    keep(&mut a);
    a.mov(true, RAX, LR);
    a.movi(RCX, OUT);
    a.jmp(leave);
    // a method without code, and one that only the interpreter can call
    for why in [CALL, REDO] {
        if why == CALL { s.call = a.here() } else { s.redo = a.here() }
        keep(&mut a);
        a.store(true, field(offset_of!(Dj, rec)), RCX);
        // where the call is
        if why == REDO { a.mov(true, RAX, LR); }
        a.movi(RCX, why);
        a.jmp(leave);
    }
    // the method has not begun yet: the way back stays in x30
    s.grow = a.here();
    keep(&mut a);
    a.store(true, field(offset_of!(Dj, rec)), RCX);
    a.mov(true, RDX, RCX);
    a.mov(true, RCX, RBX);
    call(&mut a, grow as extern "C" fn(*mut Vm, u64, *const Rec) -> u64 as usize);
    a.test(true, RAX, RAX);
    let over = a.jcc_(E);
    a.mov(true, RBX, RAX);
    load(&mut a);
    a.mov(true, RCX, field(offset_of!(Dj, rec)));
    a.jmp_r(at(RCX, 0));
    a.to(over);
    a.movi(RCX, OVER);
    a.jmp(leave);
    let words = |a: &mut Asm| for k in 0..4 { a.store(false, at(RBX, 12 + k * 4), gen::GP[k as usize]); };
    type F = extern "C" fn(*mut Vm, *const Rec, u64) -> Pair;
    for (k, f) in [native as F, nativev as F].into_iter().enumerate() {
        if k == 0 { s.native4 = a.here(); words(&mut a); s.native = a.here(); } else { s.nativev = a.here(); keep(&mut a); }
        a.alu_i(SUB, false, 14, 2);
        a.mov(true, RDX, RBX);
        call(&mut a, f as usize);
        a.test(true, RCX, RCX);
        let bad = a.jcc_(NE);
        a.back();
        a.to(bad);
        a.jmp(leave);
    }
    // the function in rsi, where its arguments are in rdx. Not equal: it has to be called again in another way
    s.leaf = a.here();
    a.mov(true, RCX, RSI);
    call(&mut a, leaf as extern "C" fn(*mut Vm, NativeFn, *const u32) -> Pair as usize);
    a.test(false, RCX, RCX);
    a.back();
    // for those that may take long: if the turn is over by the clock, the next jump back or call finds that nothing is left of it
    s.leafq = a.here();
    a.mov(true, RCX, RSI);
    call(&mut a, leafq as extern "C" fn(*mut Vm, NativeFn, *const u32) -> Pair as usize);
    a.mov(true, RDX, RCX);
    a.shift_i(SHR, true, RDX, 32);
    a.test(true, RDX, RDX);
    let on = a.jcc_(E);
    a.movi(14, 1);
    a.to(on);
    a.test(false, RCX, RCX);
    a.back();
    s.leafv = a.here();
    words(&mut a);
    a.mov(true, RSI, at(RCX, offset_of!(Rec, x) as i32));
    a.lea(true, RDX, at(RBX, 12));
    a.jmp(s.leaf);
    // accessors
    let place = |a: &mut Asm| { a.mov(false, RAX, at(RCX, offset_of!(Rec, x) as i32)); a.alu(ADD, true, RAX, 13u8); idx(RAX, RSI, 0, 0) };
    for k in 0..6 {
        s.gets[k] = a.here();
        let m = place(&mut a);
        match k { 0 => a.movzx(0, RAX, m), 1 => a.movsx(0, false, RAX, m), 2 => a.movsx(1, false, RAX, m), 3 => a.movzx(1, RAX, m), 4 => a.mov(false, RAX, m), _ => a.mov(true, RAX, m) }
        a.back();
    }
    // the card of the object in rsi has something new
    let card = |a: &mut Asm| { a.movzx(2, X12, RSI); a.shift_i(SHR, false, X12, CARD_SHIFT as u8); a.mov(true, X13, heapf(offset_of!(Heap, cards))); a.store8_i(idx(X13, X12, 0, 0), 1); };
    for k in 0..7 {
        s.sets[k] = a.here();
        let m = place(&mut a);
        match k { 0 => a.store8(m, RDI), 1 => a.store16(m, RDI), 2 | 4 => a.store(false, m, RDI), 3 => a.store(true, m, RDI), 5 => a.sse(PF3, 1, 0x11, false, 3, m, 0), _ => a.sse(PF2, 1, 0x11, false, 3, m, 0) }
        if k == 4 { card(&mut a); }
        a.back();
    }
    s.nop = a.here();
    a.back();
    // (this processor does it by itself)
    s.big = [s.nop; 4];
    // the number of the instruction in edx
    s.one = a.here();
    a.store(false, at(RBX, (F_PC as i32 - HDR as i32) * 4), RDX);
    a.mov(true, RCX, RBX);
    call(&mut a, one as extern "C" fn(*mut Vm, *mut u32, u32) -> u64 as usize);
    a.back();
    // these leave the registers alone that hold values
    let quiet = |a: &mut Asm, f: usize, args: &[(u8, u8)]| {
        let p = a.here();
        keep(a);
        for (d, s) in args { a.mov(true, *d, *s); }
        call(a, f);
        load(a);
        p
    };
    // eax: a class, ecx: is it one of those? Not equal: yes
    let slow = quiet(&mut a, isa as extern "C" fn(*mut Vm, u32, u32) -> u32 as usize, &[(RDX, RCX), (RCX, RAX)]);
    a.test(false, RAX, RAX);
    a.back();
    // as `instance_of` begins
    s.isa = a.here();
    a.imul_i(false, RDX, RAX, 31);
    a.alu(XOR, false, RDX, RCX);
    a.alu_i(AND, false, RDX, ISA as i32 - 1);
    a.imul_i(false, RDX, RDX, std::mem::size_of::<(ClassId, ClassId, bool)>() as i32);
    a.alu(ADD, true, RDX, field(offset_of!(Dj, isa)));
    a.alu(CMP, false, RAX, at(RDX, offset_of!((ClassId, ClassId, bool), 0) as i32));
    a.jcc(NE, slow);
    a.alu(CMP, false, RCX, at(RDX, offset_of!((ClassId, ClassId, bool), 1) as i32));
    a.jcc(NE, slow);
    a.movzx(0, RAX, at(RDX, offset_of!((ClassId, ClassId, bool), 2) as i32));
    a.test(false, RAX, RAX);
    a.back();
    // the place in `many` of a (which is in p, too) and b, to x14
    let many = |a: &mut Asm, p: u8, q: u8| {
        a.imul_i(false, X12, p, K1 as i32);
        a.imul_i(false, X13, q, K2 as i32);
        a.alu(XOR, false, X12, X13);
        a.shift_i(SHR, false, X12, 22);
        a.mov(true, X14, field(offset_of!(Dj, many)));
        a.lea(true, X14, idx(X14, X12, 4, 0));
    };
    // array eax, value ecx, site edx
    let slow = quiet(&mut a, fits as extern "C" fn(*mut Vm, u32, u32, u32) -> u32 as usize, &[(x(3), RDX), (RDX, RCX), (RCX, RAX)]);
    a.test(false, RAX, RAX);
    a.back();
    s.fits = a.here();
    for (d, o) in [(x(3), RAX), (x(4), RCX)] { a.mov(false, d, idx(13, o, 0, 0)); a.shift_i(SHR, false, d, H_CLASS_SHIFT as u8); }
    many(&mut a, x(3), x(4));
    a.alu_i(OR, false, x(3), OF_ARRAY as i32);
    a.alu(CMP, false, x(3), at(X14, 0));
    a.jcc(NE, slow);
    a.alu(CMP, false, x(4), at(X14, 4));
    a.jcc(NE, slow);
    // (not equal: it may be there)
    a.test(false, RAX, RAX);
    a.back();
    // class ecx, how many eax
    s.arr = quiet(&mut a, arr as extern "C" fn(*mut Vm, u32, u32) -> u32 as usize, &[(RDX, RAX)]);
    a.test(false, RAX, RAX);
    a.back();
    // a string in eax
    s.hash = quiet(&mut a, hash as extern "C" fn(*mut Vm, u32) -> u32 as usize, &[(RCX, RAX)]);
    a.back();
    // an object in eax. Equal: no
    s.lock = quiet(&mut a, lock as extern "C" fn(*mut Vm, u32) -> u32 as usize, &[(RCX, RAX)]);
    a.test(false, RAX, RAX);
    a.back();
    s.unlock = quiet(&mut a, unlock as extern "C" fn(*mut Vm, u32) -> u32 as usize, &[(RCX, RAX)]);
    // somebody waited for it: it is their turn soon
    a.alu_i(CMP, false, at(15, offset_of!(Vm, next) as i32), 0);
    let j = a.jcc_(E);
    a.movi(14, 0);
    a.to(j);
    a.test(false, RAX, RAX);
    a.back();
    // Strings eax and ecx: 1 in eax if they are equal. All other registers stay.
    s.equal = a.here();
    a.alu(CMP, false, RAX, RCX);
    let same = a.jcc_(E);
    a.test(false, RCX, RCX);
    let null = a.jcc_(E);
    a.lea(true, X12, idx(13, RAX, 0, 0));
    a.lea(true, X13, idx(13, RCX, 0, 0));
    a.mov(false, RDX, at(X12, 0));
    a.alu(XOR, false, RDX, at(X13, 0));
    a.shift_i(SHR, false, RDX, H_CLASS_SHIFT as u8);
    a.test(false, RDX, RDX);
    let other = a.jcc_(NE);
    // the length, and whether a letter takes two bytes: that is so only if it has to be
    a.mov(false, RDX, at(X12, count as i32));
    a.alu(CMP, false, RDX, at(X13, count as i32));
    let long = a.jcc_(NE);
    a.alu_i(ADD, true, X12, data as i32);
    a.alu_i(ADD, true, X13, data as i32);
    a.half(RDX, X14);
    a.shiftx(SHL, false, RDX, RDX, X14);
    let mut no = vec![null, other, long];
    for n in [8, 4, 1] {
        let next = a.here();
        a.alu_i(SUB, false, RDX, n);
        let j = a.jcc_(L);
        let w = n == 8;
        if n == 1 { a.movzx(0, RAX, at(X12, 0)); a.movzx(0, RCX, at(X13, 0)); } else { a.mov(w, RAX, at(X12, 0)); a.mov(w, RCX, at(X13, 0)); }
        a.alu(CMP, w, RAX, RCX);
        no.push(a.jcc_(NE));
        a.alu_i(ADD, true, X12, n);
        a.alu_i(ADD, true, X13, n);
        a.jmp(next);
        a.to(j);
        a.alu_i(ADD, false, RDX, n);
    }
    a.to(same);
    a.movi(RAX, 1);
    a.back();
    for j in no { a.to(j); }
    a.movi(RAX, 0);
    a.back();
    // an object of class ecx
    s.obj = quiet(&mut a, obj as extern "C" fn(*mut Vm, u32) -> u32 as usize, &[]);
    a.back();
    // class ecx has a new reference in its static fields
    s.dirty = quiet(&mut a, dirty as extern "C" fn(*mut Vm, u32) as usize, &[]);
    a.back();
    // class eax, method edx at site ecx: record to rcx
    let slow = quiet(&mut a, miss as extern "C" fn(*mut Vm, u32, u32, u32) -> u64 as usize, &[(x(3), RCX), (RCX, RAX)]);
    a.mov(true, RCX, RAX);
    a.back();
    s.miss = a.here();
    a.mov(true, X12, field(offset_of!(Dj, cells)));
    a.alu_i(CMP, false, idx(X12, RCX, 3, 0), NONE as i32);
    a.jcc(E, slow);
    a.mov(true, X12, field(offset_of!(Dj, poly)));
    a.store8_i(idx(X12, RCX, 0, 0), 1);
    many(&mut a, RAX, RDX);
    a.alu(CMP, false, RAX, at(X14, 0));
    a.jcc(NE, slow);
    a.alu(CMP, false, RDX, at(X14, 4));
    a.jcc(NE, slow);
    a.mov(false, RCX, at(X14, 8));
    a.alu(ADD, true, RCX, field(offset_of!(Dj, recs)));
    a.back();
    (a.b, s)
}
