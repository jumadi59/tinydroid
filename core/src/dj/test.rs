//! What arm.rs writes, on this processor: each kind of instruction with random registers against what the other processor would have made of them, and those of the common pieces that ask nobody.
//! (Whole programs are for tests/fuzz.sh.)
use super::arm::*;
use super::*;
use crate::a64::jit::test::Rng;
#[path = "../../../host/src/mac/code.rs"]
mod code;

/// All registers, by the numbers of the other processor
#[derive(Clone, PartialEq, Debug)]
#[repr(C)]
struct All { g: [u64; 16], x: [u64; 16] }
struct Bed { s: Space, at: usize, r: Rng }
const NOT: usize = 4;
impl Bed {
    fn new(seed: u64) -> Bed { Bed { s: code::java(1 << 20, 0).unwrap(), at: 0, r: Rng::new(seed) } }
    fn put(&mut self, b: &[u8]) -> u64 {
        if self.at + b.len() > self.s.len { self.at = 0; }
        let at = self.at;
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), (self.s.rw + at) as *mut u8, b.len()); }
        crate::a64::jit::sync(self.s.rx + at, b.len());
        self.at = at + b.len() + 15 & !15;
        (self.s.rx + at) as u64
    }
    fn place(&mut self) -> u64 { if self.at + 65536 > self.s.len { self.at = 0; } (self.s.rx + self.at) as u64 }
    fn int(&mut self) -> u64 { let k = self.r.next(); match k & 15 { 0 => 0, 1 => !0, 2 => 1 << (k >> 8 & 63), 3 => (1u64 << (k >> 8 & 63)).wrapping_sub(1), 4 => i32::MIN as i64 as u64, 5 => 0x8000_0000, 6 => 1 << 63, 7 => i64::MAX as u64, 8 => k >> 32, 9 => k >> 56, 10 => (k as i64 >> 50) as u64, 11 => 0x5555_5555_5555_5555, 12 => (k >> 8 & 0xffff) << (k >> 32 & 48), _ => k } }
    fn single(&mut self) -> f32 { let k = self.r.next(); match k & 7 { 0 => f32::NAN, 1 => 0., 2 => -0., 3 => f32::INFINITY, 4 => (k >> 40) as f32, 5 => (k as i64 >> 8) as f32 * 0.37, _ => f32::from_bits((k >> 32) as u32) } }
    fn double(&mut self) -> f64 { let k = self.r.next(); match k & 7 { 0 => f64::NAN, 1 => 0., 2 => -0., 3 => f64::NEG_INFINITY, 4 => (k >> 40) as f64, 5 => (k as i64 >> 20) as f64 * 0.37, _ => f64::from_bits(k) } }
    fn all(&mut self) -> All { All { g: std::array::from_fn(|_| self.int()), x: std::array::from_fn(|k| if k & 1 == 0 { self.double().to_bits() } else { self.single().to_bits() as u64 }) } }
    /// Two registers that are not the same, and none of `not`
    fn two(&mut self, not: &[u8]) -> (u8, u8) { let mut one = |o: u8| loop { let r = (self.r.next() >> 40) as u8 & 15; if r as usize != NOT && r != o && !not.contains(&r) { break r; } }; let a = one(16); (a, one(a)) }
    fn pick<T: Copy>(&mut self, l: &[T]) -> T { l[(self.r.next() >> 40) as usize % l.len()] }
    /// Run this with these registers.
    fn run(&mut self, all: &mut All, f: impl FnOnce(&mut Asm)) {
        let mut a = Asm::new(self.place(), false, true);
        for i in [0xa9bf_7bfdu32, 0xa9bf_53f3, 0xa9bf_5bf5, 0xa9bf_63f7, 0xf81f_0fe0, 0xaa00_03f1] { a.u32(i); }
        const BASE: u8 = 32 + 17;
        for k in (0..16).filter(|k| *k != NOT) { a.mov(true, k as u8, at(BASE, k as i32 * 8)); a.sse(PF2, 1, 0x10, false, k as u8, at(BASE, 128 + k as i32 * 8), 0); }
        a.sse(PF2, 1, 0x10, false, NOT as u8, at(BASE, 128 + NOT as i32 * 8), 0);
        f(&mut a);
        a.even();
        a.u32(0xf841_07f1);
        for k in 0..16 { if k != NOT { a.store(true, at(BASE, k as i32 * 8), k as u8); } a.sse(PF2, 1, 0x11, false, k as u8, at(BASE, 128 + k as i32 * 8), 0); }
        for i in [0xa8c1_63f7u32, 0xa8c1_5bf5, 0xa8c1_53f3, 0xa8c1_7bfd, 0xd65f_03c0] { a.u32(i); }
        let p = self.put(&a.b);
        assert_eq!(p, a.at);
        let go: extern "C" fn(*mut All) = unsafe { std::mem::transmute(p as usize) };
        go(all);
    }
    /// The same, and only this register changes: what is in it
    fn one(&mut self, was: &All, d: u8, f: impl FnOnce(&mut Asm)) -> u64 { let mut l = was.clone(); self.run(&mut l, f); let v = std::mem::replace(&mut l.g[d as usize], was.g[d as usize]); assert_eq!(&l, was); v }
    fn onex(&mut self, was: &All, d: u8, f: impl FnOnce(&mut Asm)) -> u64 { let mut l = was.clone(); self.run(&mut l, f); let v = std::mem::replace(&mut l.x[d as usize], was.x[d as usize]); assert_eq!(&l, was); v }
}
const TRIALS: usize = 6000;
fn cut(w: bool, v: u64) -> u64 { if w { v } else { v as u32 as u64 } }
fn sx(w: bool, v: u64) -> i64 { if w { v as i64 } else { v as i32 as i64 } }
fn alu(op: u8, a: u64, b: u64) -> u64 { match op { ADD => a.wrapping_add(b), OR => a | b, AND => a & b, SUB => a.wrapping_sub(b), XOR => a ^ b, _ => a } }
fn holds(c: u8, w: bool, a: u64, b: u64) -> bool { let (x, y, p, q) = (cut(w, a), cut(w, b), sx(w, a), sx(w, b)); match c { B => x < y, AE => x >= y, E => x == y, NE => x != y, BE => x <= y, A => x > y, L => p < q, GE => p >= q, LE => p <= q, G => p > q, _ => unreachable!() } }
const ALL: [u8; 10] = [B, AE, E, NE, BE, A, L, GE, LE, G];

#[test]
fn whole_numbers() {
    let mut t = Bed::new(11);
    for _ in 0..TRIALS {
        let (l, w, k) = (t.all(), t.r.next() & 1 != 0, t.int());
        let (d, s) = t.two(&[]);
        let (a, b, i) = (l.g[d as usize], l.g[s as usize], k as i32);
        assert_eq!(t.one(&l, d, |c| c.movi(d, k)), k);
        assert_eq!(t.one(&l, d, |c| c.mov(w, d, s)), cut(w, b));
        for op in [ADD, OR, AND, SUB, XOR] {
            assert_eq!(t.one(&l, d, |c| c.alu(op, w, d, s)), cut(w, alu(op, a, b)), "{op} {a:x} {b:x}");
            assert_eq!(t.one(&l, d, |c| c.alu_i(op, w, d, i)), cut(w, alu(op, a, i as i64 as u64)), "{op} {a:x} {i:x}");
        }
        // conditions
        let c0 = t.pick(&ALL);
        assert_eq!(t.one(&l, d, |c| { c.alu(CMP, w, d, s); c.setcc(c0, d); }), holds(c0, w, a, b) as u64);
        assert_eq!(t.one(&l, d, |c| { c.alu_i(CMP, w, d, i); c.movi(d, k); c.setcc(c0, d); }), holds(c0, w, a, i as i64 as u64) as u64, "{c0} {a:x} {i:x}");
        assert_eq!(t.one(&l, d, |c| { c.alu_i(SUB, w, d, 2); c.setcc(LE, d); }), (sx(w, a) <= sx(w, 2)) as u64);
        let c1 = t.pick(&[E, NE, L, GE, LE, G]);
        assert_eq!(t.one(&l, d, |c| { c.test(w, d, d); c.setcc(c1, d); }), holds(c1, w, a, 0) as u64);
        assert_eq!(t.one(&l, d, |c| { c.alu(CMP, w, d, s); c.cmov(c0, w, d, s); }), cut(w, if holds(c0, w, a, b) { b } else { a }));
        // Math.abs
        assert_eq!(t.one(&l, d, |c| { c.mov(w, d, s); c.g3(NEG, w, d); c.cmov(S, w, d, s); }), if w { (b as i64).wrapping_abs() as u64 } else { (b as i32).wrapping_abs() as u32 as u64 });
        assert_eq!(t.one(&l, d, |c| c.g3(super::arm::NOT, w, d)), cut(w, !a));
        // shifts
        let n = 1 + (k % if w { 63 } else { 31 }) as u8;
        let (_, m) = t.two(&[d, s]);
        for op in [SHL, SHR, SAR] {
            let v = |x: u64, n: u32| cut(w, match op { SHL => cut(w, x) << n, SHR => cut(w, x) >> n, _ => (sx(w, x) >> n) as u64 });
            assert_eq!(t.one(&l, d, |c| c.shift_i(op, w, d, n)), v(a, n as u32), "{op} {n}");
            assert_eq!(t.one(&l, d, |c| c.shiftx(op, w, d, s, m)), v(b, l.g[m as usize] as u32 & if w { 63 } else { 31 }));
        }
        let mut h = l.clone();
        t.run(&mut h, |c| c.half(d, s));
        assert_eq!((h.g[d as usize], h.g[s as usize]), (a as u32 as u64 >> 1, a & 1));
        // extensions
        for n in 0..3 {
            let v = match n { 0 => b as i8 as i64, 1 => b as i16 as i64, _ => b as i32 as i64 } as u64;
            assert_eq!(t.one(&l, d, |c| c.movsx(n, w, d, s)), cut(w, v));
            assert_eq!(t.one(&l, d, |c| c.movzx(n, d, s)), v & (1 << (8 << n)) - 1);
        }
        // products
        assert_eq!(t.one(&l, d, |c| c.imul(w, d, s)), cut(w, a.wrapping_mul(b)));
        assert_eq!(t.one(&l, d, |c| c.imul_i(w, d, s, i)), cut(w, b.wrapping_mul(i as i64 as u64)));
        assert_eq!(t.one(&l, RDX, |c| c.g3(IMUL, true, s)), (l.g[0] as i64 as i128 * b as i64 as i128 >> 64) as u64);
        if cut(w, l.g[1]) != 0 {
            let (x, y) = (l.g[0], l.g[1]);
            assert_eq!(t.one(&l, RAX, |c| c.div(w, false)), if w { (x as i64).wrapping_div(y as i64) as u64 } else { (x as i32).wrapping_div(y as i32) as u32 as u64 });
            assert_eq!(t.one(&l, RDX, |c| c.div(w, true)), if w { (x as i64).wrapping_rem(y as i64) as u64 } else { (x as i32).wrapping_rem(y as i32) as u32 as u64 });
        }
        // addresses
        let (_, m) = t.two(&[d, s]);
        let sh = t.r.next() as u8 & 3;
        assert_eq!(t.one(&l, d, |c| c.lea(w, d, at(s, i))), cut(w, b.wrapping_add(i as i64 as u64)));
        assert_eq!(t.one(&l, d, |c| c.lea(w, d, idx(s, m, sh, i))), cut(w, b.wrapping_add(l.g[m as usize] << sh).wrapping_add(i as i64 as u64)), "{sh} {i:x}");
        assert_eq!(t.one(&l, d, |c| c.lea(w, d, idx(d, m, sh, 11))), cut(w, a.wrapping_add(l.g[m as usize] << sh).wrapping_add(11)));
    }
}

#[test]
fn memory() {
    let mut t = Bed::new(12);
    // all of it is as big as the biggest field has distances, and hardly anything of it is ever there
    const MID: usize = 40 << 20;
    let mut room = vec![0u8; MID * 2];
    let mid = room.as_mut_ptr() as u64 + MID as u64;
    for _ in 0..TRIALS {
        let mut l = t.all();
        let (b, xr) = t.two(&[]);
        let (d, s) = t.two(&[b, xr]);
        let size = t.r.next() as u32 & 3;
        // near, further, far away, and not at a multiple
        let k = t.r.next();
        let dist = match k & 7 { 0 => 0, 1 => (k >> 8 & 255) as i32, 2 => -((k >> 8 & 255) as i32), 3 => (k >> 8 & 0x7fff) as i32 & !7, 4 => (k >> 8 & 0xff_ffff) as i32, 5 => (k >> 8 & 0xff_ffff) as i32 & !7, 6 => -((k >> 8 & 0xff_ffff) as i32), _ => (k >> 8 & 0x1ff_ffff) as i32 };
        let sh = (k >> 40) as u8 & 3;
        l.g[b as usize] = mid;
        l.g[xr as usize] = k >> 50;
        let (mm, addr) = if k >> 4 & 1 == 0 { (at(b, dist), mid.wrapping_add(dist as i64 as u64)) } else { (idx(b, xr, sh, dist), (mid + (l.g[xr as usize] << sh)).wrapping_add(dist as i64 as u64)) };
        let p = addr as *mut u64;
        let (v, i) = (t.int(), t.int());
        let mask = (!0u64) >> (64 - (8 << size));
        let w = size == 3;
        let read = || unsafe { p.read_unaligned() };
        let set = || unsafe { p.write_unaligned(v) };
        set();
        // read
        let e = v & mask;
        assert_eq!(t.one(&l, d, |c| if size > 1 { c.mov(w, d, mm) } else { c.movzx(size as u8, d, mm) }), e, "{size} {mm:?}");
        if size < 3 { let e = match size { 0 => v as i8 as i64, 1 => v as i16 as i64, _ => v as i32 as i64 } as u64; for w in [false, true] { assert_eq!(t.one(&l, d, |c| c.movsx(size as u8, w, d, mm)), cut(w, e)); } }
        // write
        let a = l.g[s as usize];
        let mut same = l.clone();
        t.run(&mut same, |c| match size { 0 => c.store8(mm, s), 1 => c.store16(mm, s), _ => c.store(w, mm, s) });
        assert!(same == l && read() == v & !mask | a & mask);
        set();
        t.run(&mut same, |c| match size { 0 => c.store8_i(mm, i as u8), 1 => c.store16_i(mm, i as u16), _ => c.store_i(w, mm, i as i32) });
        assert!(same == l && read() == v & !mask | i as i32 as i64 as u64 & mask);
        set();
        // with something done
        let w = k >> 5 & 1 != 0;
        for op in [ADD, SUB, XOR] { assert_eq!(t.one(&l, d, |c| c.alu(op, w, d, mm)), cut(w, alu(op, l.g[d as usize], v))); }
        assert_eq!(t.one(&l, d, |c| c.imul(w, d, mm)), cut(w, l.g[d as usize].wrapping_mul(v)));
        let c0 = t.pick(&ALL);
        assert_eq!(t.one(&l, d, |c| { c.alu(CMP, w, d, mm); c.setcc(c0, d); }), holds(c0, w, l.g[d as usize], v) as u64);
        assert_eq!(t.one(&l, d, |c| { c.alu_m(CMP, w, mm, s); c.setcc(c0, d); }), holds(c0, w, v, a) as u64);
        assert_eq!(t.one(&l, d, |c| { c.alu_i(CMP, w, mm, i as i32); c.setcc(c0, d); }), holds(c0, w, v, i as i32 as i64 as u64) as u64);
        assert_eq!(t.one(&l, d, |c| { c.alu8_i(CMP, mm, i as u8); c.setcc(NE, d); }), (v as u8 != i as u8) as u64);
        assert_eq!(t.one(&l, d, |c| { c.test_m(s, mm); c.setcc(NE, d); }), (v as u32 & a as u32 != 0) as u64);
        t.run(&mut same, |c| c.alu_i(SUB, w, mm, 1));
        assert!(same == l && read() == if w { v.wrapping_sub(1) } else { v & !0xffff_ffff | (v as u32).wrapping_sub(1) as u64 });
        set();
        // numbers with a point: 4 or 8 bytes
        let (pre, m) = if w { (PF2, !0) } else { (PF3, 0xffff_ffff) };
        assert_eq!(t.onex(&l, d, |c| c.sse(pre, 1, 0x10, false, d, mm, 0)), v & m);
        t.run(&mut same, |c| c.sse(pre, 1, 0x11, false, d, mm, 0));
        assert!(same == l && read() == v & !m | l.x[d as usize] & m);
        unsafe { p.write_unaligned(0); }
    }
    // something at a fixed place near the code: in the pages in front of it, and with any distance from the beginning of a page
    for _ in 0..TRIALS {
        let (l, w, v) = (t.all(), t.r.next() & 1 != 0, t.int());
        t.at = t.at.max(256 << 10);
        let off = t.r.next() as usize % (200 << 10);
        let a = (t.s.rx + off) as u64;
        unsafe { ((t.s.rw + off) as *mut u64).write_unaligned(v); }
        let (d, _) = t.two(&[]);
        assert_eq!(t.one(&l, d, |c| c.mov(w, d, Rm::P(a))), cut(w, v));
        assert_eq!(t.one(&l, d, |c| { c.alu(CMP, w, d, Rm::P(a)); c.setcc(B, d); }), holds(B, w, l.g[d as usize], v) as u64);
        assert_eq!(t.one(&l, d, |c| c.movi(d, a)), a);
    }
}

#[test]
fn numbers_with_a_point() {
    let mut t = Bed::new(13);
    for _ in 0..TRIALS {
        let mut l = t.all();
        let (d, s) = t.two(&[]);
        let (p, q, f, h) = (t.double(), t.double(), t.single(), t.single());
        for dbl in [false, true] {
            let pre = if dbl { PF2 } else { PF3 };
            (l.x[d as usize], l.x[s as usize]) = if dbl { (p.to_bits(), q.to_bits()) } else { (f.to_bits() as u64, h.to_bits() as u64) };
            // (which NaN it is does not count here)
            let same = |v: u64, e: f64, e2: f32| if dbl { v == e.to_bits() || e.is_nan() && f64::from_bits(v).is_nan() } else { v == e2.to_bits() as u64 || e2.is_nan() && f32::from_bits(v as u32).is_nan() && v >> 32 == 0 };
            let y = l.x[s as usize];
            for (op, e, e2) in [(0x58, p + q, f + h), (0x5c, p - q, f - h), (0x59, p * q, f * h), (0x5e, p / q, f / h), (0x51, q.sqrt(), h.sqrt())] {
                let v = t.onex(&l, d, |c| c.sse(pre, 1, op, false, d, s, 0));
                assert!(same(v, e, e2), "{op:x} {p} {q} {f} {h}");
                // the same with a constant behind the code
                let v = t.onex(&l, d, |c| { let j = c.sse_k(pre, op, d, dbl); let go = c.jmp_(); while c.here() & 7 != 0 { c.even(); c.u32(0); } let to = c.len(); c.u64(y); c.link(j, to); c.to(go); });
                assert!(same(v, e, e2));
            }
            let v = t.onex(&l, d, |c| { let j = c.sse_k(pre, 0x10, d, dbl); let go = c.jmp_(); while c.here() & 7 != 0 { c.u32(0); } let to = c.len(); c.u64(y); c.link(j, to); c.to(go); });
            assert_eq!(v, y);
            // the other kind
            let v = t.onex(&l, d, |c| c.sse(pre, 1, 0x5a, false, d, s, 0));
            assert!(if dbl { v == (q as f32).to_bits() as u64 || q.is_nan() && f32::from_bits(v as u32).is_nan() } else { v == (h as f64).to_bits() || h.is_nan() && f64::from_bits(v).is_nan() });
            let sign = if dbl { 1u64 << 63 } else { 1 << 31 };
            assert_eq!(t.onex(&l, d, |c| c.flip(dbl, d, 0)), l.x[d as usize] ^ sign);
            if s != 0 { assert_eq!(t.onex(&l, 0, |c| c.abs(dbl, s, 0)), y & !sign); }
            assert_eq!(t.onex(&l, d, |c| c.sse(N, 1, 0x57, false, d, d, 0)), 0);
            assert_eq!(t.onex(&l, d, |c| c.sse(N, 1, 0x28, false, d, s, 0)), y);
            // comparisons: "below" and "not equal" if one is none, all others not
            for c0 in [P_, B, AE, BE, A, E, NE] {
                let o = if dbl { p.partial_cmp(&q) } else { f.partial_cmp(&h) };
                if o.is_none() && matches!(c0, E | NE) { continue; }
                let e = match c0 { P_ => o.is_none(), B => o.map_or(true, |o| o.is_lt()), BE => o.map_or(true, |o| o.is_le()), A => o.is_some_and(|o| o.is_gt()), AE => o.is_some_and(|o| o.is_ge()), E => o.is_some_and(|o| o.is_eq()), _ => !o.is_some_and(|o| o.is_eq()) };
                assert_eq!(t.one(&l, RAX, |c| { c.sse(if dbl { P66 } else { N }, 1, 0x2e, false, d, s, 0); c.setcc(c0, RAX); }), e as u64, "{c0} {p} {q} {f} {h}");
            }
            // whole numbers there and back
            let (g, _) = t.two(&[]);
            for w in [false, true] {
                let k = l.g[g as usize];
                let e = match (dbl, w) { (true, true) => (k as i64 as f64).to_bits(), (true, _) => (k as i32 as f64).to_bits(), (_, true) => (k as i64 as f32).to_bits() as u64, _ => (k as i32 as f32).to_bits() as u64 };
                assert_eq!(t.onex(&l, d, |c| c.sse(pre, 1, 0x2a, w, d, g, 0)), e);
                let e = match (dbl, w) { (true, true) => q as i64 as u64, (true, _) => q as i32 as u32 as u64, (_, true) => h as i64 as u64, _ => h as i32 as u32 as u64 };
                assert_eq!(t.one(&l, g, |c| c.sse(pre, 1, 0x2c, w, g, s, 0)), e, "{q} {h}");
                assert_eq!(t.onex(&l, d, |c| c.sse(P66, 1, 0x6e, w, d, g, 0)), cut(w, k));
                assert_eq!(t.one(&l, g, |c| c.sse(P66, 1, 0x7e, w, s, g, 0)), cut(w, y));
            }
        }
        for (how, e) in [(8, q.round_ties_even()), (9, q.floor()), (10, q.ceil())] { let v = t.onex(&l, d, |c| c.round(d, s, how)); assert!(v == e.to_bits() || e.is_nan() && f64::from_bits(v).is_nan(), "{how} {q}"); }
    }
}

#[test]
fn control() {
    let mut t = Bed::new(14);
    let was = t.all();
    // a table of ways, as packed-switch has it
    for k in 0..4u64 {
        let mut l = was.clone();
        l.g[1] = k;
        t.run(&mut l, |c| {
            let j = c.lea_(RAX);
            c.movsx(2, true, RCX, idx(RAX, RCX, 2, 0));
            c.alu(ADD, true, RCX, RAX);
            c.jmp_r(RCX);
            c.to(j);
            let tab = c.len();
            for _ in 0..4 { c.u32(0); }
            let mut ends = vec![];
            for k in 0..4 { let to = c.len(); c.b[tab + k * 4..][..4].copy_from_slice(&((to - tab) as i32).to_le_bytes()); c.movi(RDX, 100 + k as u64); ends.push(c.jmp_()); }
            for e in ends { c.to(e); }
        });
        assert_eq!(l.g[2], 100 + k);
    }
    // calls: a method that calls another one, near and far away, and how far rbx was moved
    for d in [4u32, 252, 4092, 4096, 4100, 8192, 65532, 1 << 20] {
        let mut c = Asm::new(t.place(), false, true);
        c.begin(); // the innermost one
        c.alu_i(ADD, true, RAX, 5);
        c.ret();
        let inner = t.put(&c.b);
        t.at += 40 << 10;
        let mut c = Asm::new(t.place(), false, true);
        c.begin();
        c.alu_i(ADD, true, RBX, d as i32);
        c.call(inner);
        c.alu_i(SUB, true, RBX, d as i32);
        let way = c.here();
        c.alu(ADD, true, RAX, RBX);
        c.ret();
        let outer = t.put(&c.b);
        unsafe { assert_eq!(behind(way, d), Some(outer + 4 * if d < 4096 { 3 } else { 3 + (d & 4095 != 0) as u64 })); assert_eq!(behind(way, d + 4), None); }
        let l = was.clone();
        assert_eq!(t.one(&l, RAX, |c| c.call(outer)), l.g[0].wrapping_add(5).wrapping_add(l.g[3]));
    }
    // conditions that lead far away
    t.s.len = 1 << 20;
    let mut c = Asm::new(t.s.rx as u64, false, true);
    let far = c.at + (3 << 20);
    c.alu_i(CMP, false, RAX, 0);
    c.jcc(E, far);
    assert_eq!(c.len(), 12);
    let i = u32::from_le_bytes(c.b[8..12].try_into().unwrap());
    assert_eq!(c.at + 8 + ((i & 0x3ff_ffff) * 4) as u64, far);
}

/// The common pieces, with a `Vm` that has nothing but what they look at themselves
#[test]
fn pieces() {
    let mut t = Bed::new(15);
    let zeros = |n: usize| vec![0u64; n / 8 + 2];
    let mut vm = zeros(std::mem::size_of::<Vm>());
    let (mut heap, mut cards) = (zeros(1 << 16), zeros(1 << 16));
    let (mut isa_, mut many, mut poly, mut cells) = (zeros(ISA * 16), zeros(MANY * 16), zeros(256), zeros(256 * 8));
    let p = vm.as_mut_ptr() as u64;
    let poke = |o: usize, v: u64| unsafe { ((p + o as u64) as *mut u64).write_unaligned(v) };
    let peek = |o: usize| unsafe { ((p + o as u64) as *const u64).read_unaligned() };
    let (dj, hp) = (offset_of!(Vm, dj), offset_of!(Vm, heap));
    let base = heap.as_mut_ptr() as u64;
    poke(hp + offset_of!(Heap, base), base);
    poke(hp + offset_of!(Heap, cards), cards.as_mut_ptr() as u64);
    poke(dj + offset_of!(Dj, isa), isa_.as_mut_ptr() as u64);
    poke(dj + offset_of!(Dj, many), many.as_mut_ptr() as u64);
    poke(dj + offset_of!(Dj, poly), poly.as_mut_ptr() as u64);
    poke(dj + offset_of!(Dj, cells), cells.as_mut_ptr() as u64);
    poke(dj + offset_of!(Dj, recs), 0x1000_0000);
    let (count, data) = (8u32, 16u32);
    let rx = t.place();
    let (b, s) = stubs(rx, count, data);
    assert!(b.len() < 8192 && s.places(rx).iter().skip(1).all(|a| *a < 8192));
    assert_eq!(t.put(&b), rx);
    let enter: extern "C" fn(*mut Vm, u64, u64, u64, *const u64, u64) -> u64 = unsafe { std::mem::transmute(s.enter as usize) };
    let mut regs = zeros(4096);
    let r0 = regs.as_mut_ptr() as u64;
    let left = |v: i32| unsafe { ((p + (dj + offset_of!(Dj, left)) as u64) as *mut i32).write(v) };
    // three frames: the innermost one returns its result, and the ways back into the two below add something
    let mut c = Asm::new(t.place(), false, true);
    let mut ways = vec![];
    for k in [1000, 100] { ways.push(c.here()); c.alu_i(ADD, true, RAX, k); c.alu_i(SUB, true, RBX, 16); c.ret(); }
    let top = c.here();
    c.alu_i(ADD, true, RAX, 1);
    c.alu_i(SUB, false, 14, 7);
    c.ret();
    let gone = c.here();
    c.alu_i(ADD, true, RBX, 4);
    c.call(s.out);
    let mark = c.here();
    c.u32(0);
    t.put(&c.b);
    for n in 0..3u64 {
        left(50);
        assert_eq!(enter(p as *mut Vm, top, r0 + 64, 5, ways[2 - n as usize..].as_ptr(), n), RET);
        assert_eq!((peek(dj + offset_of!(Dj, val)), peek(dj + offset_of!(Dj, regs)), peek(dj + offset_of!(Dj, left)) as u32), (6 + [0, 100, 1100][n as usize], r0 + 64 - 16 * n, 43));
    }
    assert_eq!(enter(p as *mut Vm, gone, r0 + 64, 5, ways.as_ptr(), 2), OUT);
    assert_eq!((peek(dj + offset_of!(Dj, val)), peek(dj + offset_of!(Dj, regs))), (mark, r0 + 68));
    // from here on the pieces by themselves: r13 is the heap, r15 the `Vm`
    let h32 = |a: u32, v: u32| unsafe { ((base + a as u64) as *mut u32).write_unaligned(v) };
    let h64 = |a: u32| unsafe { ((base + a as u64) as *const u64).read_unaligned() };
    let mut l = t.all();
    (l.g[13], l.g[15]) = (base, p);
    // strings: one byte for a letter, or two
    let mut text = |t: &mut Bed, a: u32, n: u32, wide: bool, seed: u64| { h32(a, 7 << H_CLASS_SHIFT | seed as u32 & 0xff); h32(a + count, n << 1 | wide as u32); let mut r = Rng::new(9); for k in 0..n << wide as u32 { unsafe { ((base + (a + data + k) as u64) as *mut u8).write(r.next() as u8); } } let _ = t; };
    for n in 0..40u32 { for wide in [false, true] {
        text(&mut t, 1024, n, wide, 1);
        text(&mut t, 4096, n, wide, 2);
        let mut ask = |t: &mut Bed, a: u32, b: u32| { let mut l = l.clone(); (l.g[0], l.g[1]) = (a as u64, b as u64); let was = l.clone(); t.run(&mut l, |c| { c.call(s.equal); }); let v = l.g[0]; (l.g[0], l.g[1], l.g[2]) = (was.g[0], was.g[1], was.g[2]); assert_eq!(l, was); v };
        assert_eq!((ask(&mut t, 1024, 4096), ask(&mut t, 1024, 1024), ask(&mut t, 1024, 0)), (1, 1, 0), "{n} {wide}");
        // one letter is another one
        for k in 0..n << wide as u32 { let a = (base + (4096 + data + k) as u64) as *mut u8; unsafe { *a ^= 0x80; } assert_eq!(ask(&mut t, 1024, 4096), 0, "{n} {k}"); unsafe { *a ^= 0x80; } }
        h32(4096 + count, n << 1 | !wide as u32);
        assert_eq!(ask(&mut t, 1024, 4096), 0);
    } }
    // accessors: the record in rcx, the object in rsi, the value in rdi or the second one with a point
    let mut rec = Rec { code: 0, off: 0, m: 0, x: 12, unit: 0 };
    let rp = &mut rec as *mut Rec as u64;
    for k in 0..7usize {
        let v = t.int();
        unsafe { ((base + 2048 + 12) as *mut u64).write_unaligned(v); }
        let mut g = l.clone();
        (g.g[1], g.g[6]) = (rp, 2048);
        let val = g.g[7];
        let x3 = g.x[3];
        if k < 6 {
            let mut a = g.clone();
            t.run(&mut a, |c| c.call(s.gets[k]));
            assert_eq!(a.g[0], match k { 0 => v as u8 as u64, 1 => v as i8 as u32 as u64, 2 => v as i16 as u32 as u64, 3 => v as u16 as u64, 4 => v as u32 as u64, _ => v });
        }
        unsafe { ((cards.as_mut_ptr() as u64 + (2048 >> CARD_SHIFT)) as *mut u8).write(0); }
        t.run(&mut g, |c| c.call(s.sets[k]));
        let (new, n) = [(val, 8), (val, 16), (val, 32), (val, 64), (val, 32), (x3, 32), (x3, 64)][k];
        let mask = !0u64 >> (64 - n);
        assert_eq!(h64(2048 + 12), v & !mask | new & mask);
        assert_eq!(unsafe { ((cards.as_ptr() as u64 + (2048 >> CARD_SHIFT)) as *const u8).read() }, (k == 4) as u8);
    }
    // what the tables know already
    type I = (ClassId, ClassId, bool);
    for (c0, t0, yes) in [(77u32, 5u32, true), (3000, 12, false), (1 << 19, 3 << 17, true)] {
        let i = ((c0.wrapping_mul(31) ^ t0) & (ISA as u32 - 1)) as usize;
        unsafe { ((isa_.as_mut_ptr() as *mut I).add(i)).write((c0, t0, yes)); }
        let mut g = l.clone();
        (g.g[0], g.g[1]) = (c0 as u64, t0 as u64);
        t.run(&mut g, |c| { c.call(s.isa); c.setcc(NE, RDX); });
        assert_eq!((g.g[0], g.g[2]), (yes as u64, yes as u64));
        // an element of this class in an array of that one
        h32(512, c0 << H_CLASS_SHIFT | 3);
        h32(768, t0 << H_CLASS_SHIFT | 9);
        let i = ((c0.wrapping_mul(K1) ^ t0.wrapping_mul(K2)) >> 22) as usize;
        unsafe { (many.as_mut_ptr() as *mut [u32; 4]).add(i).write([c0 | OF_ARRAY, t0, 0, 0]); }
        let mut g = l.clone();
        (g.g[0], g.g[1], g.g[2]) = (512, 768, 4);
        t.run(&mut g, |c| { c.call(s.fits); c.setcc(NE, RDX); });
        assert_eq!(g.g[2], 1);
        // the method of this class at a call that has seen another one
        unsafe { (many.as_mut_ptr() as *mut [u32; 4]).add(i).write([c0, t0, 240, 0]); }
        cells[9] = 1;
        let mut g = l.clone();
        (g.g[0], g.g[1], g.g[2]) = (c0 as u64, 9, t0 as u64);
        t.run(&mut g, |c| c.call(s.miss));
        assert_eq!(g.g[1], 0x1000_0000 + 240);
        assert_eq!(unsafe { (poly.as_ptr() as *const u8).add(9).read() }, 1);
    }
}
