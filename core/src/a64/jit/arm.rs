//! The translator where this machine is an Arm itself: most instructions stay what they are.
//!
//! All units agree on where the registers of the guest are, so nothing is loaded or stored between one and the next. Those for numbers,
//! the flags and nearly all others are in the registers of the same name. x17, x18 and x26 to x29 stay in `Cpu`: x18 belongs to the
//! system, and five are needed here: for `Cpu`, for what is left of the slice, for the stack pointer of the guest (our own stays what it is:
//! whoever handles a fault puts things there), and two for everything. What names one of those six gets one of these two instead,
//! loaded before and stored afterwards.
//!
//! Nothing in here changes the flags, because they are those of the guest.
use super::super::cpu::*;
use super::super::trap::Regs;
use super::info::{info, Info, K};
use super::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const T0: u32 = 17;
const T1: u32 = 26;
const LEFT: u32 = 27;
const CPU: u32 = 28;
/// The stack pointer of the guest
const SP: u32 = 29;
/// Which registers of the guest are in the one of the same name
const SAME: u32 = !(1 << 17 | 1 << 18 | 0x3f << 26) | 1 << 30;
const _: () = assert!(SAME >> 26 & 15 == 0 && offset_of!(Cpu, v) % 16 == 0 && offset_of!(Cpu, v) + 512 <= 1024);

pub const MISS: u64 = 1;
pub const INTP: u64 = 2;
pub const BRK: u64 = 3;
pub const LOOKUP: u64 = 4;
pub const STOPPED: u64 = 5;
/// Bits of an address that say where it is in the table of the goals looked for last
pub const NEAR: i32 = 0x1ffc;
/// Code that is there once: where it starts.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stubs { pub enter: u64, pub leave: u64, pub miss: u64, pub intp: u64, pub brk: u64, pub far: u64, pub slow: u64 }
/// What the translator may ask about the program: how often a block was reached, and the words of the code.
pub trait Look { fn count(&self, pc: u64) -> u32; fn word(&mut self, pc: u64) -> Option<u32>; /* is this one better left to the interpreter? */ fn odd(&self, _pc: u64) -> bool { false } }
/// What translating a unit gives. Places in the code count from its start.
pub struct Unit { pub code: Vec<u8>, pub lo: u64, pub hi: u64, /* guest address, place */ pub entries: Vec<(u64, u32)>, /* places behind a way out */ pub outs: Vec<u32>, /* where the code of each instruction starts, and which it is */ pub starts: Vec<(u32, u64)>, pub ins: u32, pub slow: Vec<u32>, /* only right while nobody else runs */ pub lone: bool }
/// The longest unit: `tbz` reaches 32 KiB, and what one instruction can take with its way out is less than 100 bytes.
const MOST: usize = 320;

/// A field of an instruction that names a general register: where it is, whether that is read and written, and whether 31 is the stack pointer
#[derive(Clone, Copy, PartialEq)]
struct F(u32, bool, bool, bool);
const D: F = F(0, false, true, false);
const N: F = F(5, true, false, false);
const M: F = F(16, true, false, false);
const NSP: F = F(5, true, false, true);

/// Those of an instruction that can stay as it is; None: the interpreter has to do it
fn fields(i: u32, f: &Info) -> Option<Vec<F>> {
    let (t, n, two, m) = (i & 31, i >> 5 & 31, i >> 10 & 31, i >> 16 & 31);
    Some(match i >> 25 & 15 {
        8 | 9 => match i >> 23 & 7 {
            2 => vec![F(0, false, true, i >> 29 & 1 == 0), NSP],
            4 => vec![F(0, false, true, i >> 29 & 3 != 3), N],
            5 => vec![F(0, i >> 29 & 3 == 3, true, false)],
            6 => vec![F(0, i >> 29 & 3 == 1, true, false), N],
            7 => vec![D, N, M],
            _ => return None,
        },
        5 | 13 => {
            if i >> 28 & 1 == 0 { return Some(if i >> 24 & 1 != 0 && i >> 21 & 1 != 0 { vec![F(0, false, true, i >> 29 & 1 == 0), NSP, M] } else { vec![D, N, M] }); }
            // (the interpreter and some processors do not mind which register stands where none is read)
            if i >> 24 & 1 != 0 { return Some(if i >> 21 & 3 == 2 { vec![D, N, M] } else { vec![D, N, M, F(10, true, false, false)] }); }
            match i >> 21 & 7 {
                0 if i >> 10 & 63 == 0 => vec![D, N, M],
                2 => if i >> 11 & 1 != 0 { vec![N] } else { vec![N, M] },
                4 => vec![D, N, M],
                // (crc32 has the size of what it reads twice)
                6 => if i >> 30 & 1 != 0 { vec![D, N] } else if i >> 14 & 3 == 1 && (i >> 10 & 3 == 3) != (i >> 31 != 0) { return None } else { vec![D, N, M] },
                _ => return None,
            }
        }
        7 | 15 => { if !known(i) { return None; } match (f.r != 0, f.w != 0) { (true, false) => vec![N], (false, true) => vec![D], (false, false) => vec![], _ => return None } }
        4 | 6 | 12 | 14 => {
            let v = i >> 26 & 1 != 0;
            match i >> 28 & 3 {
                0 => { if !v { return None; } let post = i >> 23 & 1 != 0; let b = F(5, true, post, true); if post && m != 31 { vec![b, M] } else { vec![b] } }
                1 => if i >> 30 == 3 && i >> 22 & 3 == 2 { return None } else { vec![F(0, i >> 22 & 3 == 0, i >> 22 & 3 != 0, false), NSP] },
                2 => {
                    let (l, wb) = (i >> 22 & 1 != 0, i >> 23 & 1 != 0);
                    // what is unpredictable is for the interpreter
                    if l && t == two || !v && wb && n != 31 && (t == n || two == n) { return None; }
                    let b = F(5, true, wb, true);
                    if v { vec![b] } else { vec![b, F(0, !l, l, false), F(10, !l, l, false)] }
                }
                _ => {
                    let imm9 = i >> 24 & 1 == 0 && i >> 21 & 1 == 0;
                    let wb = imm9 && i >> 10 & 1 != 0;
                    let b = F(5, true, wb, true);
                    let mut l = vec![b];
                    if i >> 24 & 1 == 0 && i >> 21 & 1 != 0 {
                        if i >> 10 & 3 == 0 {
                            // of those that load, change and store: swp, and ldapr, which stands among them
                            if v || i >> 15 & 1 != 0 && !(i >> 12 & 7 == 0 || i >> 12 & 7 == 4 && m == 31 && i >> 22 & 3 == 2) { return None; }
                            return Some(vec![b, M, D]);
                        }
                        if i >> 10 & 3 != 2 { return None; }
                        l.push(M);
                    }
                    if v { return Some(l); }
                    // (a hint has no register there)
                    if i >> 30 == 3 && i >> 22 & 3 == 2 { return if wb { None } else { Some(l) }; }
                    if wb && t == n && n != 31 { return None; }
                    let load = i >> 22 & 3 != 0;
                    l.push(F(0, !load, load, false));
                    l
                }
            }
        }
        _ => return None,
    })
}
/// Does the interpreter know this one with vectors? What it does not know is not there for the program, whatever this processor can do.
fn known(i: u32) -> bool { let mut c = Cpu::default(); table()[(i >> 21) as usize](&mut c, i); c.stop.is_none() }
/// `mrs` and `msr` of the flags: here they are where the guest has them
fn nzcv(i: u32) -> bool { i & 0xffdf_ffe0 == 0xd51b_4200 }
fn about(i: u32, pc: u64) -> Info { let mut f = info(i, pc); if nzcv(i) { f.k = K::Op; } f }

struct Ins { pc: u64, i: u32, f: Info, odd: bool }
/// Where a jump leads whose distance is not known yet: an instruction of the unit, or a way out
enum To { In(usize), Out(u64, u64) }
struct Gen { b: Vec<u32>, at: u64, s: Stubs, many: bool, lone: bool, lo: u64, ins: Vec<Ins>, place: HashMap<u64, usize>, labs: Vec<u32>, fix: Vec<(usize, To)>, outs: Vec<u32>, slow: Vec<u32> }

pub fn unit(entry: u64, look: &mut dyn Look, s: &Stubs, at: u64, _has: (bool, bool, bool), _careful: bool, all: bool, _greedy: bool, many: bool) -> Option<Unit> {
    let mut m: BTreeMap<u64, Ins> = BTreeMap::new();
    let mut again: BTreeSet<u64> = [entry].into();
    let mut work = vec![entry];
    // a way is part of it if it has been taken before
    while let Some(p) = work.pop() {
        let mut pc = p;
        loop {
            if m.contains_key(&pc) || m.len() >= MOST { break; }
            let i = match look.word(pc) { Some(i) => i, None => { if pc == entry { return None; } break } };
            let f = about(i, pc);
            m.insert(pc, Ins { pc, i, f, odd: look.odd(pc) });
            let next = pc + 4;
            let near = |t: u64| (t.wrapping_sub(entry) as i64).unsigned_abs() < 65536;
            match f.k {
                K::Op => pc = next,
                K::Stop => { if look.count(next) > 0 { again.insert(next); work.push(next); } break; }
                K::Jump(t) => { if near(t) && (look.count(t) > 0 || all) { work.push(t); } break; }
                K::Cond(t) => { if near(t) && (look.count(t) > 0 || all) { work.push(t); } if look.count(next) > 0 || all { pc = next } else { break } }
                K::Call(_) => { if look.count(next) > 0 || all { again.insert(next); work.push(next); } break; }
                K::Ind => break,
            }
        }
    }
    let ins: Vec<Ins> = m.into_values().collect();
    let place: HashMap<u64, usize> = ins.iter().enumerate().map(|(k, x)| (x.pc, k)).collect();
    // jumps backwards make loops, whose turns are counted at their start; there a slice ends, and the next one begins
    let mut head = vec![0u32; ins.len()];
    for (k, x) in ins.iter().enumerate() { if let K::Jump(t) | K::Cond(t) = x.f.k { if let Some(q) = place.get(&t) { if *q <= k { head[*q] = head[*q].max((k - q + 1).min(120) as u32); again.insert(t); } } } }
    let mut g = Gen { b: vec![], at, s: *s, many, lone: false, lo: ins[0].pc, labs: vec![0; ins.len()], ins, place, fix: vec![], outs: vec![], slow: vec![] };
    let mut entries = vec![];
    let mut starts = vec![];
    // how far it goes from there at most until somebody counts again
    let run = |g: &Gen, k: usize| { let mut n = 1; while k + n < g.ins.len() && n < 120 && g.ins[k + n - 1].f.k == K::Op && g.ins[k + n].pc == g.ins[k + n - 1].pc + 4 { n += 1; } n as u32 };
    for k in 0..g.ins.len() {
        let (pc, i, f, odd) = { let x = &g.ins[k]; (x.pc, x.i, x.f, x.odd) };
        // the way in at the very start needs no jump
        if k == 0 && again.contains(&pc) && head[0] == 0 { entries.push((pc, 0)); let n = run(&g, 0); g.turn(n, pc); }
        g.labs[k] = g.b.len() as u32;
        if head[k] != 0 { entries.push((pc, g.here())); g.turn(head[k], pc); }
        starts.push((g.here(), pc));
        g.one(pc, i, f, odd);
        if matches!(f.k, K::Op | K::Cond(_)) { g.go(k, pc + 4); }
    }
    // ways in
    for pc in &again {
        let Some(&k) = g.place.get(pc) else { continue };
        if entries.iter().any(|e| e.0 == *pc) { continue; }
        entries.push((*pc, g.here()));
        let n = run(&g, k);
        g.turn(n, *pc);
        g.jump(To::In(k));
    }
    // ways out
    let mut o = 0;
    while o < g.fix.len() {
        if let To::Out(pc, how) = g.fix[o].1 { let to = g.b.len(); let from = g.fix[o].0; g.reach(from, to); g.leave(pc, how); }
        o += 1;
    }
    for (from, to) in std::mem::take(&mut g.fix) { if let To::In(k) = to { let to = g.labs[k] as usize; g.reach(from, to); } }
    let hi = g.ins.last().unwrap().pc + 4;
    Some(Unit { lo: g.lo, hi, entries, outs: g.outs, starts, ins: g.ins.len() as u32, slow: g.slow, lone: g.lone, code: g.b.iter().flat_map(|w| w.to_le_bytes()).collect() })
}

impl Gen {
    fn here(&self) -> u32 { self.b.len() as u32 * 4 }
    fn w(&mut self, i: u32) { self.b.push(i); }
    /// The jump at `from` leads to `to`.
    fn reach(&mut self, from: usize, to: usize) {
        let d = to as i32 - from as i32;
        let w = &mut self.b[from];
        if *w >> 26 & 31 == 5 { *w |= d as u32 & 0x3ff_ffff; }
        else if *w >> 25 & 0x3f == 0x1b { assert!((-8192..8192).contains(&d), "a unit that is too long"); *w |= (d as u32 & 0x3fff) << 5; }
        else { *w |= (d as u32 & 0x7_ffff) << 5; }
    }
    /// The next word is a jump: where to
    fn jump(&mut self, to: To) { self.fix.push((self.b.len(), to)); self.w(0x1400_0000); }
    /// To code that is there once
    fn stub(&mut self, to: u64) { let d = (to.wrapping_sub(self.at + self.here() as u64) as i64 >> 2) as u32; self.w(0x1400_0000 | d & 0x3ff_ffff); }
    fn movi(&mut self, d: u32, v: u64) {
        let part = |k: u32| (v >> (k * 16)) as u32 & 0xffff;
        let ones = (0..4).filter(|k| part(*k) == 0xffff).count() > (0..4).filter(|k| part(*k) == 0).count();
        let skip = if ones { 0xffff } else { 0 };
        let mut first = true;
        for k in 0..4 {
            let p = part(k);
            if p == skip && !(k == 3 && first) { continue; }
            self.w(if !first { 0xf280_0000 | p << 5 } else if ones { 0x9280_0000 | (!p & 0xffff) << 5 } else { 0xd280_0000 | p << 5 } | k << 21 | d);
            first = false;
        }
    }
    /// 8 bytes of `Cpu`, there and back
    fn ld(&mut self, t: u32, o: usize) { self.w(0xf940_0000 | (o as u32 / 8) << 10 | CPU << 5 | t); }
    fn st(&mut self, t: u32, o: usize) { self.w(0xf900_0000 | (o as u32 / 8) << 10 | CPU << 5 | t); }
    fn slot(g: u32) -> usize { offset_of!(Cpu, x) + g as usize * 8 }
    /// Is this register of the guest in one of ours?
    fn has(g: u32) -> bool { SAME >> g & 1 != 0 }
    /// It gets what is in `h`, or the constant.
    fn put(&mut self, g: u32, h: u32) { if g == 31 { return; } if Self::has(g) { if g != h { self.w(0xaa00_03e0 | h << 16 | g); } } else { self.st(h, Self::slot(g)); } }
    fn puti(&mut self, g: u32, v: u64) { if g == 31 { return; } if Self::has(g) { self.movi(g, v); } else if v == 0 { self.st(31, Self::slot(g)); } else { self.movi(T0, v); self.st(T0, Self::slot(g)); } }
    /// Where it is, `t` if it has to be loaded; `sp`: 31 is the stack pointer
    fn get(&mut self, g: u32, t: u32, sp: bool) -> u32 { if g == 31 { if sp { SP } else { 31 } } else if Self::has(g) { g } else { self.ld(t, Self::slot(g)); t } }

    /// So many instructions of the slice are used now; if there are not that many it is over, and the next one begins here.
    fn turn(&mut self, n: u32, pc: u64) { self.w(0x5100_0000 | n << 10 | LEFT << 5 | LEFT); self.fix.push((self.b.len(), To::Out(pc, BRK))); self.w(0x37f8_0000 | LEFT); }
    /// Behind instruction k it goes on with `pc`, which stands behind it or not.
    fn go(&mut self, k: usize, pc: u64) { match self.place.get(&pc) { Some(q) if *q == k + 1 => {} Some(q) => { let q = *q; self.jump(To::In(q)); } None => self.leave(pc, MISS) } }
    /// Out of the unit. The first word becomes a jump to where it goes on as soon as that is known (`link`).
    fn leave(&mut self, pc: u64, how: u64) {
        if how == MISS { self.w(NEXT); }
        self.site(match how { MISS => self.s.miss, INTP => self.s.intp, _ => self.s.brk }, pc);
        if how == MISS { self.outs.push(self.here() - 8); }
    }
    /// To a stub that finds behind T0 how far `pc` is from the start of the unit's part of the program, and how far that place is from the start of its code
    fn site(&mut self, stub: u64, pc: u64) {
        self.w(0x1000_0040 | T0);
        self.stub(stub);
        let back = self.here();
        self.w(pc.wrapping_sub(self.lo) as u32);
        self.w(back);
    }
    /// The jump that is the next word leads to `t` in the program
    fn to(&mut self, t: u64) { let x = match self.place.get(&t) { Some(q) => To::In(*q), None => To::Out(t, MISS) }; self.fix.push((self.b.len(), x)); }
    /// The interpreter does it.
    fn ask(&mut self, pc: u64, i: u32) { self.slow.push(i); self.site(self.s.slow, pc); }
    /// To the address in T0: at once if it was looked for lately, else by way of `far`
    fn away(&mut self) {
        self.w(0xb900_0000 | (offset_of!(Cpu, left) as u32 / 4) << 10 | CPU << 5 | LEFT);
        self.ld(T1, offset_of!(Cpu, near));
        self.w(0xd342_3000 | T0 << 5 | LEFT); // ubfx left, t0, #2, #11
        self.w(0x8b00_1000 | LEFT << 16 | T1 << 5 | T1); // add t1, t1, left, lsl #4
        self.w(0xa940_0000 | T1 << 10 | T1 << 5 | LEFT); // ldp left, t1, [t1]
        self.w(0xca00_0000 | T0 << 16 | LEFT << 5 | LEFT);
        self.w(0xb400_0040 | LEFT); // cbz left, +8
        self.stub(self.s.far);
        self.w(0xb940_0000 | (offset_of!(Cpu, left) as u32 / 4) << 10 | CPU << 5 | LEFT);
        self.w(0xd61f_0000 | T1 << 5);
    }
    fn one(&mut self, pc: u64, i: u32, f: Info, odd: bool) {
        let t = i & 31;
        match f.k {
            K::Jump(t) => match self.place.get(&t) { Some(q) => { let q = *q; self.jump(To::In(q)) } None => self.leave(t, MISS) },
            K::Cond(to) => {
                if i >> 29 & 3 == 2 { self.to(to); return self.w(i & 0xff00_001f); }
                let h = self.get(t, T0, false);
                self.to(to);
                self.w(if i >> 25 & 1 == 0 { i & 0xff00_0000 | h } else { i & 0xfff8_0000 | h });
            }
            K::Call(to) => {
                if to.is_none() { let h = self.get(i >> 5 & 31, T0, false); if h != T0 { self.w(0xaa00_03e0 | h << 16 | T0); } }
                self.movi(30, pc + 4);
                match to { Some(t) => self.leave(t, MISS), None => self.away() }
            }
            K::Ind => { let r = if i >> 10 & 63 != 0 && i >> 21 & 15 == 2 { 30 } else { i >> 5 & 31 }; let h = self.get(r, T0, false); if h != T0 { self.w(0xaa00_03e0 | h << 16 | T0); } self.away(); }
            K::Stop => self.leave(pc, INTP),
            K::Op => if odd || !self.plain(pc, i, &f) { self.ask(pc, i); }
        }
    }
    /// One that leads nowhere else; false: it is for the interpreter
    fn plain(&mut self, pc: u64, i: u32, f: &Info) -> bool {
        let (t, n, m) = (i & 31, i >> 5 & 31, i >> 16 & 31);
        // adr, adrp
        if i >> 24 & 31 == 16 {
            let imm = sext(((i >> 5 & 0x7ffff) << 2 | i >> 29 & 3) as u64, 21);
            self.puti(t, if i >> 31 != 0 { (pc & !0xfff).wrapping_add(imm << 12) } else { pc.wrapping_add(imm) });
            return true;
        }
        if i >> 25 & 14 == 10 { return self.system(i, f); }
        if i >> 25 & 5 == 4 {
            if i >> 28 & 3 == 1 && i >> 24 & 1 == 0 {
                // what lies beside the code
                if i >> 26 & 1 == 0 && i >> 30 == 3 { return true; }
                self.movi(T0, pc.wrapping_add(sext((i >> 5 & 0x7ffff) as u64, 19) << 2));
                if i >> 26 & 1 != 0 { self.w([0xbd40_0000, 0xfd40_0000, 0x3dc0_0000][(i >> 30) as usize] | T0 << 5 | t); return true; }
                let h = if t == 31 || Self::has(t) { t } else { T0 };
                self.w([0xb940_0000, 0xf940_0000, 0xb980_0000][(i >> 30) as usize] | T0 << 5 | h);
                self.put(t, h);
                return true;
            }
            if i >> 28 & 3 == 0 && i >> 26 & 1 == 0 { return self.shared(i, t, n, m); }
        }
        if f.slow && i & 0x3b20_0c00 != 0x3820_0000 { return false; }
        // moves to and from what has no register here
        if i & 0xffe0_ffe0 == 0xaa00_03e0 && t != 31 && m != 31 && Self::has(t) != Self::has(m) { if Self::has(t) { self.ld(t, Self::slot(m)); } else { self.st(m, Self::slot(t)); } return true; }
        if i & 0xffff_fc00 == 0x9100_0000 && (t != 31 && !Self::has(t)) != (n != 31 && !Self::has(n)) {
            let our = |g: u32| if g == 31 { SP } else { g };
            if t == 31 || Self::has(t) { self.ld(our(t), Self::slot(n)); } else { self.st(our(n), Self::slot(t)); }
            return true;
        }
        let Some(l) = fields(i, f) else { return false };
        self.copy(i, &l)
    }
    /// The instruction with registers of ours in these fields. What it changes in `Cpu` is stored behind it: if it faults nothing has happened.
    fn copy(&mut self, mut i: u32, l: &[F]) -> bool {
        // register of the guest, ours, read, written
        let mut held: Vec<(u32, u32, bool, bool)> = vec![];
        for want in [true, false] {
            for f in l.iter().filter(|f| f.1 == want) {
                let g = i >> f.0 & 31;
                if g == 31 || Self::has(g) { continue; }
                if let Some(h) = held.iter_mut().find(|h| h.0 == g) { h.3 |= f.2; continue; }
                let taken = |t: u32| held.iter().any(|h| h.1 == t);
                // a result may lie where something was that is only read
                let t = if !taken(T0) { T0 } else if !taken(T1) { T1 } else if want { return false } else { match [T0, T1].into_iter().find(|t| held.iter().all(|h| h.1 != *t || !h.3)) { Some(t) => t, None => return false } };
                held.push((g, t, f.1, f.2));
            }
        }
        for f in l {
            let g = i >> f.0 & 31;
            let h = if g == 31 { if f.3 { SP } else { 31 } } else if Self::has(g) { g } else { held.iter().find(|h| h.0 == g).unwrap().1 };
            i = i & !(31 << f.0) | h << f.0;
        }
        for h in &held { if h.2 { self.ld(h.1, Self::slot(h.0)); } }
        self.w(i);
        for h in &held { if h.3 { self.st(h.1, Self::slot(h.0)); } }
        true
    }
    fn system(&mut self, i: u32, f: &Info) -> bool {
        let t = i & 31;
        if i >> 24 != 0xd5 { return false; }
        if nzcv(i) { return self.copy(i, &[if i >> 21 & 1 != 0 { D } else { F(0, true, false, false) }]); }
        match i & 0xffff_ffe0 { 0xd53b_d040 => { let h = if t != 31 && Self::has(t) { t } else { T0 }; self.ld(h, offset_of!(Cpu, tpidr)); self.put(t, h); return true; } 0xd51b_d040 => { let h = self.get(t, T0, false); self.st(h, offset_of!(Cpu, tpidr)); return true; } _ => {} }
        if f.slow { return false; }
        match i >> 19 & 3 {
            0 => match (i >> 12 & 15, i >> 5 & 7) { (3, 2) => self.st(31, offset_of!(Cpu, excl)), (3, 4 | 5) => self.w(i), _ => {} },
            1 => if i >> 5 & 0x3fff == 0x1ba1 { return t != 31 && self.copy(i, &[F(0, true, false, false)]); },
            _ => return false,
        }
        true
    }
    /// Exclusive and ordered access, and compare and swap
    fn shared(&mut self, i: u32, t: u32, n: u32, m: u32) -> bool {
        let sz = i >> 30;
        match (i >> 23 & 1, i >> 22 & 1, i >> 21 & 1) {
            // ldar, stlr; cas
            (1, l, 0) => self.copy(i | 0x1f_fc00, &[F(5, true, false, true), F(0, l == 0, l == 1, false)]),
            (1, _, _) => self.copy(i | 0x7c00, &[F(5, true, false, true), F(16, true, true, false), F(0, true, false, false)]),
            // two at a time
            (_, _, 1) => false,
            // Between the two halves of an exclusive access somebody else may have run on this processor, or the interpreter may have done one of them. So the
            // address is remembered, and what was there, as the interpreter does.
            (_, 1, _) => {
                let b = self.get(n, T0, true);
                self.w(if i >> 15 & 1 != 0 { 0x08df_fc00 } else { 0x3940_0000 } | sz << 30 | b << 5 | T1);
                self.st(b, offset_of!(Cpu, excl));
                self.st(T1, offset_of!(Cpu, seen));
                self.put(t, T1);
                true
            }
            _ => {
                if self.many && (n != 31 && !Self::has(n) || t != 31 && !Self::has(t)) || m == t && m != 31 || m == n && n != 31 { return false; }
                self.ld(T0, offset_of!(Cpu, excl));
                let b = self.get(n, T1, true);
                self.w(0xca00_0000 | b << 16 | T0 << 5 | T0);
                let no = self.b.len();
                self.w(0xb500_0000 | T0);
                let mut also = None;
                if self.many {
                    self.ld(T0, offset_of!(Cpu, seen));
                    self.w(0xaa00_03e0 | T0 << 16 | T1);
                    self.w(0x08e0_fc00 | sz << 30 | T1 << 16 | b << 5 | t); // casal t1, t, [b]
                    self.st(31, offset_of!(Cpu, excl));
                    self.w(0xca00_0000 | T0 << 16 | T1 << 5 | T0);
                    // what was read with another size
                    if sz < 3 { self.w(0xd340_0000 | ((8 << sz) - 1) << 10 | T0 << 5 | T0); }
                    also = Some(self.b.len());
                    self.w(0xb500_0000 | T0);
                } else {
                    self.lone = true;
                    let h = self.get(t, T0, false);
                    self.w(if i >> 15 & 1 != 0 { 0x089f_fc00 } else { 0x3900_0000 } | sz << 30 | b << 5 | h);
                    self.st(31, offset_of!(Cpu, excl));
                }
                self.puti(m, 0);
                let end = self.b.len();
                self.w(0x1400_0000);
                for j in [Some(no), also].into_iter().flatten() { let to = self.b.len(); self.reach(j, to); }
                self.puti(m, 1);
                let to = self.b.len();
                self.reach(end, to);
                true
            }
        }
    }
}

// ---- what is there once ----
/// A jump to the next instruction: a way out that leads nowhere yet
const NEXT: u32 = 0x1400_0001;
/// What stands in front of `site` where a way out begins
const WAY: usize = 12;
// It begins with where the parts are, and two places for `stubs` to write to. x17 is T0, x26 T1; ways out come with their site in x17.
std::arch::global_asm!(
    ".p2align 4", ".globl _tinydroid_arm", "_tinydroid_arm:",
    ".long 10f - _tinydroid_arm", ".long 40f - _tinydroid_arm", ".long 21f - _tinydroid_arm", ".long 22f - _tinydroid_arm", ".long 23f - _tinydroid_arm", ".long 50f - _tinydroid_arm", ".long 60f - _tinydroid_arm", ".long 99f - _tinydroid_arm",
    "1: .quad 0", "2: .quad 0",
    // enter(cpu, code)
    "10:", "sub sp, sp, #176",
    "stp x29, x30, [sp, #16]", "stp x19, x20, [sp, #32]", "stp x21, x22, [sp, #48]", "stp x23, x24, [sp, #64]", "stp x25, x26, [sp, #80]", "stp x27, x28, [sp, #96]",
    "stp d8, d9, [sp, #112]", "stp d10, d11, [sp, #128]", "stp d12, d13, [sp, #144]", "stp d14, d15, [sp, #160]",
    "mov x28, x0", "mov x17, x1", "mov x9, sp", "str x9, [x28, #{land}]",
    "ldr w9, [x28, #{mx}]", "cbz w9, 11f", "msr fpcr, x9", "11:", "ldr w27, [x28, #{left}]",
    // everything of the guest, and on to x17
    "12:", "ldrh w26, [x28, #{jf}]", "lsl w26, w26, #16", "msr nzcv, x26",
    "ldp q0, q1, [x28, #{v}]", "ldp q2, q3, [x28, #{v}+32]", "ldp q4, q5, [x28, #{v}+64]", "ldp q6, q7, [x28, #{v}+96]", "ldp q8, q9, [x28, #{v}+128]", "ldp q10, q11, [x28, #{v}+160]", "ldp q12, q13, [x28, #{v}+192]", "ldp q14, q15, [x28, #{v}+224]",
    "ldp q16, q17, [x28, #{v}+256]", "ldp q18, q19, [x28, #{v}+288]", "ldp q20, q21, [x28, #{v}+320]", "ldp q22, q23, [x28, #{v}+352]", "ldp q24, q25, [x28, #{v}+384]", "ldp q26, q27, [x28, #{v}+416]", "ldp q28, q29, [x28, #{v}+448]", "ldp q30, q31, [x28, #{v}+480]",
    "ldp x0, x1, [x28, #{x}]", "ldp x2, x3, [x28, #{x}+16]", "ldp x4, x5, [x28, #{x}+32]", "ldp x6, x7, [x28, #{x}+48]", "ldp x8, x9, [x28, #{x}+64]", "ldp x10, x11, [x28, #{x}+80]", "ldp x12, x13, [x28, #{x}+96]", "ldp x14, x15, [x28, #{x}+112]", "ldr x16, [x28, #{x}+128]",
    "ldp x19, x20, [x28, #{x}+152]", "ldp x21, x22, [x28, #{x}+168]", "ldp x23, x24, [x28, #{x}+184]", "ldr x25, [x28, #{x}+200]", "ldr x30, [x28, #{x}+240]", "ldr x29, [x28, #{sp}]",
    "br x17",
    // the same back into `Cpu`; returns to x26
    "13:",
    "stp q0, q1, [x28, #{v}]", "stp q2, q3, [x28, #{v}+32]", "stp q4, q5, [x28, #{v}+64]", "stp q6, q7, [x28, #{v}+96]", "stp q8, q9, [x28, #{v}+128]", "stp q10, q11, [x28, #{v}+160]", "stp q12, q13, [x28, #{v}+192]", "stp q14, q15, [x28, #{v}+224]",
    "stp q16, q17, [x28, #{v}+256]", "stp q18, q19, [x28, #{v}+288]", "stp q20, q21, [x28, #{v}+320]", "stp q22, q23, [x28, #{v}+352]", "stp q24, q25, [x28, #{v}+384]", "stp q26, q27, [x28, #{v}+416]", "stp q28, q29, [x28, #{v}+448]", "stp q30, q31, [x28, #{v}+480]",
    "stp x0, x1, [x28, #{x}]", "stp x2, x3, [x28, #{x}+16]", "stp x4, x5, [x28, #{x}+32]", "stp x6, x7, [x28, #{x}+48]", "stp x8, x9, [x28, #{x}+64]", "stp x10, x11, [x28, #{x}+80]", "stp x12, x13, [x28, #{x}+96]", "stp x14, x15, [x28, #{x}+112]", "str x16, [x28, #{x}+128]",
    "stp x19, x20, [x28, #{x}+152]", "stp x21, x22, [x28, #{x}+168]", "stp x23, x24, [x28, #{x}+184]", "str x25, [x28, #{x}+200]", "str x30, [x28, #{x}+240]", "str x29, [x28, #{sp}]",
    "mrs x9, nzcv", "lsr w9, w9, #16", "strh w9, [x28, #{jf}]", "str w27, [x28, #{left}]",
    "ldr w9, [x28, #{mx}]", "cbz w9, 14f", "msr fpcr, xzr", "14:", "br x26",
    // ways out, with a reason
    "21:", "str x17, [x28, #{site}]", "mov x17, #1", "b 30f",
    "22:", "str x17, [x28, #{site}]", "mov x17, #2", "b 30f",
    "23:", "str x17, [x28, #{site}]", "mov x17, #3",
    "30:", "adr x26, 31f", "b 13b", "31:", "mov x0, x17",
    // back to who called with the reason in x0; `Cpu` is up to date
    "40:", "ldr w9, [x28, #{mx}]", "cbz w9, 41f", "msr fpcr, xzr", "41:", "ldr x9, [x28, #{land}]", "mov sp, x9",
    "ldp x29, x30, [sp, #16]", "ldp x19, x20, [sp, #32]", "ldp x21, x22, [sp, #48]", "ldp x23, x24, [sp, #64]", "ldp x25, x26, [sp, #80]", "ldp x27, x28, [sp, #96]",
    "ldp d8, d9, [sp, #112]", "ldp d10, d11, [sp, #128]", "ldp d12, d13, [sp, #144]", "ldp d14, d15, [sp, #160]", "add sp, sp, #176", "ret",
    // x17 is an address of the guest that was not looked for lately: find the code for it (`probe`). What is left is in `Cpu`.
    "50:", "stp x0, x1, [sp]",
    "ldr x0, [x28, #{base}]", "sub x0, x17, x0", "lsr x1, x0, #34", "cbnz x1, 53f", "and x1, x0, #3", "cbnz x1, 53f", "lsr x0, x0, #2",
    "mov w26, #{mix0}", "movk w26, #{mix1}, lsl #16", "mul w26, w0, w26", "lsr w26, w26, #12", "ldr w1, [x28, #{mask}]", "and w26, w26, w1", "ldr x1, [x28, #{tab}]", "add x1, x1, x26, lsl #3",
    "51:", "ldar x26, [x1]", "add x1, x1, #8", "eor w27, w26, w0", "lsr x26, x26, #32", "cbz x26, 53f", "cbnz w27, 51b",
    "ldr x1, 1b", "add x26, x26, x1",
    // remember it
    "ubfx x27, x17, #2, #11", "ldr x1, [x28, #{near}]", "add x1, x1, x27, lsl #4", "stp x17, x26, [x1]",
    "ldp x0, x1, [sp]", "ldr w27, [x28, #{left}]", "br x26",
    "53:", "ldp x0, x1, [sp]", "ldr w27, [x28, #{left}]", "str x17, [x28, #{pc}]", "mov x17, #4", "b 30b",
    // the interpreter does one instruction, and it goes on behind the two words at x17
    "60:", "str x17, [x28, #{site}]", "adr x26, 61f", "b 13b", "61:",
    "ldr w10, [x17, #4]", "sub x10, x17, x10", "ldur x10, [x10, #-8]", "ldr w9, [x17]", "add x1, x10, x9", "mov x0, x28", "ldr x9, 2b", "blr x9",
    "cbnz x0, 62f", "ldr w9, [x28, #{mx}]", "cbz w9, 63f", "msr fpcr, x9", "63:", "ldr w27, [x28, #{left}]", "ldr x17, [x28, #{site}]", "add x17, x17, #8", "b 12b",
    "62:", "mov x0, #5", "b 40b",
    ".p2align 3", "99:",
    x = const offset_of!(Cpu, x), sp = const offset_of!(Cpu, sp), v = const offset_of!(Cpu, v), jf = const offset_of!(Cpu, jf), left = const offset_of!(Cpu, left), land = const offset_of!(Cpu, land), mx = const offset_of!(Cpu, mx), site = const offset_of!(Cpu, site),
    pc = const offset_of!(Cpu, pc), base = const offset_of!(Cpu, base), mask = const offset_of!(Cpu, mask), tab = const offset_of!(Cpu, tab), near = const offset_of!(Cpu, near), mix0 = const MIX & 0xffff, mix1 = const MIX >> 16,
);
extern "C" { static tinydroid_arm: [u32; 8]; }
extern "C" fn slow(c: *mut Cpu, pc: u64) -> u64 { step(c, pc) }
/// What was written at `at` can run now, on every processor.
pub fn sync(at: usize, n: usize) {
    use std::arch::asm;
    let (from, to) = (at & !63, at + n);
    unsafe {
        for a in (from..to).step_by(64) { asm!("dc cvau, {}", in(reg) a); }
        asm!("dsb ish");
        for a in (from..to).step_by(64) { asm!("ic ivau, {}", in(reg) a); }
        asm!("dsb ish", "isb");
    }
}
pub const REGS: usize = 0;
/// How the guest wants numbers to be handled: this processor does it itself. (Not that it should tell us about them.)
pub fn numbers(fpcr: u32) -> u32 { fpcr & 0x07c8_0000 }

impl Jit {
    pub(super) fn stubs(&mut self) {
        let from = &raw const tinydroid_arm as *const u8;
        let l = unsafe { tinydroid_arm };
        let mut b = unsafe { std::slice::from_raw_parts(from, l[7] as usize) }.to_vec();
        assert!(b.len() <= FIXED);
        b[32..40].copy_from_slice(&(self.s.rx as u64).to_le_bytes());
        b[40..48].copy_from_slice(&(slow as extern "C" fn(*mut Cpu, u64) -> u64 as usize as u64).to_le_bytes());
        self.put(0, &b);
        let at = |k: usize| self.rx(l[k] as usize);
        self.st = Stubs { enter: at(0), leave: at(1), miss: at(2), intp: at(3), brk: at(4), far: at(5), slow: at(6) };
        self.top = FIXED;
    }
    /// The way out with this site leads to `to` from now on. Another thread that runs there sees the old or the new jump.
    pub(super) fn link(&mut self, site: usize, to: u64) { let at = site - WAY; self.word(at, 0x1400_0000 | (to.wrapping_sub(self.rx(at)) as i64 >> 2) as u32 & 0x3ff_ffff); }
    fn word(&mut self, at: usize, w: u32) { unsafe { &*((self.s.rw + at) as *const AtomicU32) }.store(w, Release); sync(self.s.rx + at, 4); }
    /// Or nowhere, if it leads to one of those that go
    pub(super) fn cut(&mut self, site: usize, is: &dyn Fn(u32) -> bool) {
        let at = site - WAY;
        let w = unsafe { *((self.s.rx + at) as *const u32) };
        if w != NEXT && is((at as i64 + ((w << 6) as i32 >> 4) as i64) as u32) { self.word(at, NEXT); }
    }
    /// What is written down about a unit: for each instruction how many words the code of the one before it has, twice, and one more if it does not
    /// stand behind that one in the program; then how far away it is follows.
    pub(super) fn note(&mut self, u: &Unit) {
        let b = &mut self.notes;
        num(b, u.starts.len() as u64);
        let (mut p, mut q) = (0, u.lo.wrapping_sub(4));
        for (at, pc) in &u.starts {
            let gap = pc.wrapping_sub(q) != 4;
            num(b, ((at - p) as u64 / 4) << 1 | gap as u64);
            if gap { num(b, pc.wrapping_sub(q) / 4); }
            (p, q) = (*at, *pc);
        }
    }
}
/// Past what `note` has written; the last instruction whose code starts at `off` or before
pub(super) fn noted(n: &mut Notes, lo: u64, off: u32) -> u64 {
    let (mut p, mut q, mut hit) = (0, lo.wrapping_sub(4), lo);
    for _ in 0..n.num() { let x = n.num(); p += (x >> 1) as u32 * 4; q = q.wrapping_add(if x & 1 != 0 { n.num() * 4 } else { 4 }); if p <= off { hit = q; } }
    hit
}
/// Nobody could help with a fault: if it happened in translated code, bring the registers of the guest to where they belong and leave.
pub fn fault(r: &mut Regs) -> bool {
    let c = OWN[me()].inside.load(Relaxed);
    if c.is_null() { return false; }
    let c = unsafe { &mut *c };
    let Some(j) = jit() else { return false };
    let at = (*r.pc).wrapping_sub(j.s.rx as u64) as usize;
    if at >= j.s.len {
        // in a function of the interpreter that translated code called
        if c.busy == 0 || c.land.wrapping_sub(*r.sp) > 64 << 20 { return false; }
        j.stats.faults += 1;
        (r.x[CPU as usize], r.x[0], *r.pc) = (c as *mut Cpu as u64, STOPPED, j.st.leave);
        return true;
    }
    let _own = hold();
    let Some(k) = j.region(at) else { return false };
    let u = &j.regions[k];
    let mut n = Notes { b: &j.notes, p: u.note as usize };
    for _ in 0..n.num() { n.num(); }
    c.pc = noted(&mut n, u.lo, at as u32 - u.at);
    for g in 0..31 { if SAME >> g & 1 != 0 { c.x[g] = r.x[g]; } }
    c.sp = r.x[SP as usize];
    c.v = unsafe { *r.v };
    c.jf = (r.nzcv >> 16) as u16;
    c.left = r.x[LEFT as usize] as i32;
    j.stats.traps += 1;
    (r.x[CPU as usize], r.x[0], *r.pc) = (c as *mut Cpu as u64, REDO, j.st.leave);
    true
}
impl Cpu {
    /// Flags from where translated code keeps them, and back
    #[inline] pub(super) fn flags_in(&mut self) { self.set_nzcv((self.jf as u32) << 16); }
    #[inline] pub(super) fn flags_out(&mut self) { self.jf = (self.nzcv() >> 16) as u16; }
}
