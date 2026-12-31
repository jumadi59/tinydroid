//! ARM64 NEON implementation of photo, RGB565, and video-plane page packing (`pack/pixels.rs`).
//! Produces the exact same wire format and bit-exact roundtrips as the x86_64 SSE version.
use super::PAGE;
use std::arch::aarch64::*;

pub const MARK: u16 = 1 << 15;
const GROUPS: usize = PAGE / 64;
type V = uint8x16_t;

const TO_PLANES: [u8; 16] = [0, 8, 1, 9, 2, 10, 3, 11, 4, 12, 5, 13, 6, 14, 7, 15];
const FROM_PLANES: [u8; 16] = [0, 2, 4, 6, 8, 10, 12, 14, 1, 3, 5, 7, 9, 11, 13, 15];

pub unsafe fn like(s: *const u8) -> bool { (0..16).all(|i| *s.add(i * 256 + 39) == 255) }
pub unsafe fn like_565(s: *const u8) -> bool {
    let p = s as *const u16;
    let (mut near, mut same) = (0, 0);
    for i in 0..32 {
        let (a, b) = (p.add(i * 64 + 9).read_unaligned() as i32, p.add(i * 64 + 10).read_unaligned() as i32);
        near += ((a >> 5 & 63).abs_diff(b >> 5 & 63) <= 6 && (a >> 11).abs_diff(b >> 11) <= 3 && (a & 31).abs_diff(b & 31) <= 3) as u32;
        same += (a == b) as u32;
    }
    near >= 24 && same < 28
}

#[inline(always)]
unsafe fn load(p: *const u8) -> V { vld1q_u8(p) }
#[inline(always)]
unsafe fn store(p: *mut u8, v: V) { vst1q_u8(p, v) }
#[inline(always)]
unsafe fn turn(x: V) -> V {
    let x = vreinterpretq_u64_u8(x);
    let t = vandq_u64(veorq_u64(x, vshrq_n_u64::<7>(x)), vdupq_n_u64(0x00aa_00aa_00aa_00aa));
    let x = veorq_u64(x, veorq_u64(t, vshlq_n_u64::<7>(t)));
    let t = vandq_u64(veorq_u64(x, vshrq_n_u64::<14>(x)), vdupq_n_u64(0x0000_cccc_0000_cccc));
    let x = veorq_u64(x, veorq_u64(t, vshlq_n_u64::<14>(t)));
    let t = vandq_u64(veorq_u64(x, vshrq_n_u64::<28>(x)), vdupq_n_u64(0x0000_0000_f0f0_f0f0));
    vreinterpretq_u8_u64(veorq_u64(x, veorq_u64(t, vshlq_n_u64::<28>(t))))
}
#[inline(always)]
unsafe fn end(x: V) -> V { vdupq_laneq_u8::<15>(x) }
#[inline(always)]
unsafe fn first_byte(x: V) -> V { vdupq_laneq_u8::<0>(x) }
unsafe fn start(p: u32) -> [V; 4] {
    let [r, g, b, a] = p.to_le_bytes();
    [vdupq_n_u8(g), vdupq_n_u8(r.wrapping_sub(g)), vdupq_n_u8(b.wrapping_sub(g)), vdupq_n_u8(a)]
}
#[inline(always)]
unsafe fn part(a: V, b: V) -> [V; 2] { [vuzp1q_u8(a, b), vuzp2q_u8(a, b)] }
#[inline(always)]
unsafe fn join(a: V, b: V) -> [V; 2] { [vzip1q_u8(a, b), vzip2q_u8(a, b)] }
#[inline(always)]
unsafe fn less(v: V, l: V) -> V { vsubq_u8(v, vextq_u8::<15>(l, v)) }
#[inline(always)]
unsafe fn fold(d: V) -> V { veorq_u8(vaddq_u8(d, d), vreinterpretq_u8_s8(vshrq_n_s8::<7>(vreinterpretq_s8_u8(d)))) }
#[inline(always)]
unsafe fn bits(z: V) -> usize { 8 - vmaxvq_u8(z).leading_zeros() as usize }
#[inline(always)]
unsafe fn half(g: V) -> V { vshrq_n_u8::<1>(g) }

const EACH: usize = 0;
const EVEN: usize = 1;
const ODD: usize = 2;
#[inline(always)]
unsafe fn split(v: [V; 2], l: &mut V, how: usize) -> [V; 2] {
    if how == EACH { let r = [less(v[0], *l), less(v[1], v[0])]; *l = v[1]; return r; }
    let [e, o] = part(v[0], v[1]);
    if how == EVEN { let r = [less(e, *l), vsubq_u8(o, e)]; *l = e; r } else { let r = [less(o, *l), vsubq_u8(e, vextq_u8::<15>(*l, o))]; *l = o; r }
}

pub unsafe fn pack(s: *const u8, o: *mut u8, most: usize) -> Option<usize> {
    let first = (s as *const u32).read_unaligned();
    let (alpha, f32) = (vdupq_n_u32(0xff00_0000), vdupq_n_u32(first));
    let mut odd = vdupq_n_u32(0);
    for i in 0..PAGE / 16 { odd = vorrq_u32(odd, veorq_u32(vld1q_u32(s.add(i * 16) as *const u32), f32)); }
    let mixed = vmaxvq_u32(vandq_u32(odd, alpha)) != 0;
    let many = 3 + mixed as usize;
    let mut p = o.add(6 + many * GROUPS / 2);
    let stop = o as usize + most;
    if p as usize > stop { return None; }
    let to_pl = load(TO_PLANES.as_ptr());
    let load_g = |g: usize| {
        let q = vld4q_u8(s.add(g * 64));
        [q.1, vsubq_u8(q.0, q.1), vsubq_u8(q.2, q.1), q.3]
    };
    let mut cost = [0; 3];
    for g in (2..GROUPS).step_by(16) {
        let (z, a, b) = (load_g(g - 1), load_g(g), load_g(g + 1));
        for k in 1..3 { for (how, c) in cost.iter_mut().enumerate() { let mut l = z[k]; let [x, y] = split([a[k], b[k]], &mut l, how); *c += bits(fold(x)) + bits(fold(y)); } }
    }
    let how = if cost[EVEN] < cost[EACH] || cost[ODD] < cost[EACH] { if cost[EVEN] <= cost[ODD] { EVEN } else { ODD } } else { EACH };
    let mut wide = [[0u8; GROUPS / 2]; 4];
    let mut last = start(first);
    for g in 0..GROUPS / 2 {
        let (a, b) = (load_g(g * 2), load_g(g * 2 + 1));
        for k in 0..many {
            let [x, y] = split([a[k], b[k]], &mut last[k], if k == 1 || k == 2 { how } else { EACH });
            let (x, y) = (fold(x), fold(y));
            let (n, m) = (bits(x), bits(y));
            wide[k][g] = (n | m << 4) as u8;
            for (z, n) in [(x, n), (y, m)] {
                store(p, vqtbl1q_u8(turn(z), to_pl));
                p = p.add(2 * n);
            }
            if p as usize > stop { return None; }
        }
    }
    (o as *mut u16).write_unaligned(MARK | mixed as u16 | (how as u16) << 1);
    (o.add(2) as *mut u32).write_unaligned(first);
    for (k, w) in wide[..many].iter().enumerate() { std::ptr::copy_nonoverlapping(w.as_ptr(), o.add(6 + k * GROUPS / 2), GROUPS / 2); }
    Some(p as usize - o as usize)
}

static THERE: [[u8; 16]; 9] = { let mut t = [[0; 16]; 9]; let mut n = 0; while n < 9 { let mut i = 0; while i < 2 * n { t[n][i] = 255; i += 1; } n += 1; } t };

#[inline(always)]
unsafe fn sums(d: V, l: V) -> V {
    let z = vdupq_n_u8(0);
    let d = vaddq_u8(d, vextq_u8::<15>(z, d));
    let d = vaddq_u8(d, vextq_u8::<14>(z, d));
    let d = vaddq_u8(d, vextq_u8::<12>(z, d));
    vaddq_u8(vaddq_u8(d, vextq_u8::<8>(z, d)), end(l))
}

const SMALL: u16 = 8;
const MANY: usize = PAGE / 32;

pub unsafe fn pack_565(s: *const u8, o: *mut u8, most: usize) -> Option<usize> {
    let (five, six) = (vdupq_n_u16(31), vdupq_n_u16(63));
    let to_pl = load(TO_PLANES.as_ptr());
    let load_g = |g: usize, less_g: bool| {
        let a = vld1q_u16(s.add(g * 32) as *const u16);
        let b = vld1q_u16(s.add(g * 32 + 16) as *const u16);
        let gr = vcombine_u8(vmovn_u16(vandq_u16(vshrq_n_u16::<5>(a), six)), vmovn_u16(vandq_u16(vshrq_n_u16::<5>(b), six)));
        let r = vcombine_u8(vmovn_u16(vshrq_n_u16::<11>(a)), vmovn_u16(vshrq_n_u16::<11>(b)));
        let bl = vcombine_u8(vmovn_u16(vandq_u16(a, five)), vmovn_u16(vandq_u16(b, five)));
        if less_g { let h = half(gr); [gr, vsubq_u8(r, h), vsubq_u8(bl, h)] } else { [gr, r, bl] }
    };
    let mut cost = [0; 2];
    for g in (1..MANY).step_by(8) { for (k, c) in cost.iter_mut().enumerate() { let (z, v) = (load_g(g - 1, k == 1), load_g(g, k == 1)); *c += bits(fold(less(v[1], z[1]))) + bits(fold(less(v[2], z[2]))); } }
    let how = cost[1] < cost[0];
    let mut p = o.add(4 + 3 * MANY / 2);
    let stop = o as usize + most;
    if p as usize > stop { return None; }
    let first = (s as *const u16).read_unaligned();
    let mut wide = [[0u8; MANY / 2]; 3];
    let mut last = load_g(0, how).map(|v| first_byte(v));
    for g in 0..MANY {
        let v = load_g(g, how);
        for k in 0..3 {
            let z = fold(less(v[k], last[k]));
            last[k] = v[k];
            let n = bits(z);
            wide[k][g / 2] |= (n as u8) << (g % 2 * 4);
            store(p, vqtbl1q_u8(turn(z), to_pl));
            p = p.add(2 * n);
        }
        if p as usize > stop { return None; }
    }
    (o as *mut u16).write_unaligned(MARK | SMALL | (how as u16) << 1);
    (o.add(2) as *mut u16).write_unaligned(first);
    for (k, w) in wide.iter().enumerate() { std::ptr::copy_nonoverlapping(w.as_ptr(), o.add(4 + k * MANY / 2), MANY / 2); }
    Some(p as usize - o as usize)
}

#[inline(always)]
unsafe fn next(p: &mut *const u8, n: usize, from_pl: V) -> V {
    let x = vandq_u8(load(*p), load(THERE[n.min(8)].as_ptr()));
    *p = p.add(2 * n);
    let z = turn(vqtbl1q_u8(x, from_pl));
    veorq_u8(half(z), vsubq_u8(vdupq_n_u8(0), vandq_u8(z, vdupq_n_u8(1))))
}

unsafe fn unpack_565(s: *const u8, o: *mut u8, less_g: bool) {
    let f = (s.add(2) as *const u16).read_unaligned();
    let (g, r, b) = ((f >> 5 & 63) as u8, (f >> 11) as u8, (f & 31) as u8);
    let h = if less_g { g >> 1 } else { 0 };
    let mut last = [vdupq_n_u8(g), vdupq_n_u8(r.wrapping_sub(h)), vdupq_n_u8(b.wrapping_sub(h))];
    let from_pl = load(FROM_PLANES.as_ptr());
    let wide = s.add(4);
    let mut p = wide.add(3 * MANY / 2);
    for g in 0..MANY {
        for (k, l) in last.iter_mut().enumerate() { *l = sums(next(&mut p, (*wide.add(k * MANY / 2 + g / 2) >> (g % 2 * 4) & 15) as usize, from_pl), *l); }
        let [gr, r, b] = last;
        let h = if less_g { half(gr) } else { vdupq_n_u8(0) };
        let (r, b) = (vaddq_u8(r, h), vaddq_u8(b, h));
        let of = |r: uint16x8_t, g: uint16x8_t, b: uint16x8_t| vorrq_u16(vorrq_u16(vshlq_n_u16::<11>(r), vshlq_n_u16::<5>(g)), b);
        let q = (o as *mut u16).add(g * 16);
        vst1q_u16(q, of(vmovl_u8(vget_low_u8(r)), vmovl_u8(vget_low_u8(gr)), vmovl_u8(vget_low_u8(b))));
        vst1q_u16(q.add(8), of(vmovl_high_u8(r), vmovl_high_u8(gr), vmovl_high_u8(b)));
    }
}

pub unsafe fn unpack(s: *const u8, o: *mut u8) {
    let head = (s as *const u16).read_unaligned();
    if head & PLANE != 0 { return unpack_plane(s, o, head); }
    if head & SMALL != 0 { return unpack_565(s, o, head & 2 != 0); }
    let (mixed, how) = (head & 1 != 0, (head >> 1 & 3) as usize);
    if mixed { open::<4>(s, o, how) } else { open::<3>(s, o, how) }
}

#[inline(always)]
unsafe fn open<const MANY: usize>(s: *const u8, o: *mut u8, how: usize) {
    let first = (s.add(2) as *const u32).read_unaligned();
    let from_pl = load(FROM_PLANES.as_ptr());
    let wide = s.add(6);
    let mut p = wide.add(MANY * GROUPS / 2);
    let mut last = start(first);
    for g in 0..GROUPS / 2 {
        let mut v = [[last[3]; 2]; 4];
        for k in 0..MANY {
            let n = *wide.add(k * GROUPS / 2 + g) as usize;
            let (x, y) = (next(&mut p, n & 15, from_pl), next(&mut p, n >> 4, from_pl));
            let l = last[k];
            let a = sums(x, l);
            (v[k], last[k]) = match if k == 1 || k == 2 { how } else { EACH } {
                EACH => { let b = sums(y, a); ([a, b], b) }
                EVEN => (join(a, vaddq_u8(y, a)), a),
                _ => (join(vaddq_u8(y, vextq_u8::<15>(l, a)), a), a),
            };
        }
        for h in 0..2 {
            let [gr, r, b, a] = [v[0][h], v[1][h], v[2][h], v[3][h]];
            vst4q_u8(o.add((g * 2 + h) * 64), uint8x16x4_t(vaddq_u8(r, gr), gr, vaddq_u8(b, gr), a));
        }
    }
}

// ---- planes ----
const PLANE: u16 = 16;
const WIDE: u16 = 4;
const LEFT: usize = 0;
const ABOVE: usize = 1;
const BOTH: usize = 2;
const PARTS: usize = PAGE / 16;
const FRONT: usize = 6 + PARTS / 2;

pub unsafe fn like_plane(s: *const u8) -> Option<bool> {
    let (mut near, mut same, mut far, mut alike, mut ten) = (0, 0, 0, 0, true);
    for i in 0..32 {
        let v = (s.add(i * 128 + 36) as *const u32).read_unaligned().to_le_bytes();
        near += (v[0].abs_diff(v[1]) <= 12) as u32;
        same += (v[0] == v[1]) as u32;
        let (a, b) = (u16::from_le_bytes([v[0], v[1]]), u16::from_le_bytes([v[2], v[3]]));
        ten &= a < 1024 && b < 1024;
        far += (a.abs_diff(b) <= 48) as u32;
        alike += (a == b) as u32;
    }
    if ten && far >= 26 && alike < 30 && near < 26 { Some(true) } else if near >= 26 && same < 30 { Some(false) } else { None }
}

unsafe fn line(s: *const u8) -> usize {
    let (mut best, mut least) = (0, u64::MAX);
    for d in (64..=PAGE / 2).step_by(16) {
        let mut sum = 0u64;
        for k in 0..8 {
            let p = s.add(PAGE / 2 + k * 248);
            sum += vaddlvq_u8(vabdq_u8(load(p), load(p.sub(d)))) as u64;
        }
        if sum < least { (best, least) = (d, sum); }
    }
    best
}

#[inline(always)]
unsafe fn fold_two(d: V) -> V {
    let s = vreinterpretq_s16_u8(d);
    vreinterpretq_u8_s16(veorq_s16(vaddq_s16(s, s), vshrq_n_s16::<15>(s)))
}

pub unsafe fn pack_plane(s: *const u8, o: *mut u8, most: usize, two: bool) -> Option<usize> {
    let d = line(s);
    let to_pl = load(TO_PLANES.as_ptr());
    let z = vdupq_n_u8(0);
    let rest = |i: usize, how: usize| {
        let v = load(s.add(i));
        let b = if two { 2 } else { 1 };
        let sub = |a: V, b: V| if two { vreinterpretq_u8_u16(vsubq_u16(vreinterpretq_u16_u8(a), vreinterpretq_u16_u8(b))) } else { vsubq_u8(a, b) };
        if i < d || how == LEFT {
            return sub(v, if i == 0 {
                let f = vreinterpretq_u8_u16(vdupq_n_u16((s as *const u16).read_unaligned()));
                if two { vextq_u8::<14>(f, v) } else { vextq_u8::<15>(first_byte(f), v) }
            } else { load(s.add(i - b)) });
        }
        let e = sub(v, load(s.add(i - d)));
        if how == ABOVE { return e; }
        sub(e, if i == d { if two { vextq_u8::<14>(z, e) } else { vextq_u8::<15>(z, e) } } else { sub(load(s.add(i - b)), load(s.add(i - b - d))) })
    };
    let pair = |i: usize, how: usize| { let (x, y) = (rest(i, how), rest(i + 16, how)); if two { part(fold_two(x), fold_two(y)) } else { [fold(x), fold(y)] } };
    let mut cost = [0; 3];
    for i in (96..PAGE).step_by(160) { for (how, c) in cost.iter_mut().enumerate() { let [x, y] = pair(i, how); *c += bits(x) + bits(y); } }
    let how = if cost[LEFT] <= cost[ABOVE] && cost[LEFT] <= cost[BOTH] { LEFT } else if cost[ABOVE] <= cost[BOTH] { ABOVE } else { BOTH };
    let mut p = o.add(FRONT);
    let stop = o as usize + most;
    if p as usize > stop { return None; }
    for g in 0..PARTS / 2 {
        let v = pair(g * 32, how);
        let mut n = [0; 2];
        for (z, n) in v.into_iter().zip(n.iter_mut()) {
            *n = bits(z);
            store(p, vqtbl1q_u8(turn(z), to_pl));
            p = p.add(2 * *n);
        }
        *o.add(6 + g) = (n[0] | n[1] << 4) as u8;
        if p as usize > stop { return None; }
    }
    (o as *mut u16).write_unaligned(MARK | PLANE | if two { WIDE } else { 0 } | how as u16);
    (o.add(2) as *mut u16).write_unaligned(d as u16);
    (o.add(4) as *mut u16).write_unaligned((s as *const u16).read_unaligned());
    Some(p as usize - o as usize)
}

#[inline(always)]
unsafe fn raw(p: &mut *const u8, n: usize, from_pl: V) -> V {
    let x = vandq_u8(load(*p), load(THERE[n.min(8)].as_ptr()));
    *p = p.add(2 * n);
    turn(vqtbl1q_u8(x, from_pl))
}

#[inline(always)]
unsafe fn sums_two(d: V, l: V) -> V {
    let z = vdupq_n_u8(0);
    let d = vreinterpretq_u16_u8(d);
    let d = vaddq_u16(d, vreinterpretq_u16_u8(vextq_u8::<14>(z, vreinterpretq_u8_u16(d))));
    let d = vaddq_u16(d, vreinterpretq_u16_u8(vextq_u8::<12>(z, vreinterpretq_u8_u16(d))));
    let d = vaddq_u16(d, vreinterpretq_u16_u8(vextq_u8::<8>(z, vreinterpretq_u8_u16(d))));
    vreinterpretq_u8_u16(vaddq_u16(d, vdupq_laneq_u16::<7>(vreinterpretq_u16_u8(l))))
}

unsafe fn unpack_plane(s: *const u8, o: *mut u8, head: u16) {
    match ((head & 3) as usize, head & WIDE != 0) {
        (LEFT, false) => plane::<LEFT, false>(s, o),
        (ABOVE, false) => plane::<ABOVE, false>(s, o),
        (_, false) => plane::<BOTH, false>(s, o),
        (LEFT, true) => plane::<LEFT, true>(s, o),
        (ABOVE, true) => plane::<ABOVE, true>(s, o),
        (_, true) => plane::<BOTH, true>(s, o),
    }
}

#[inline(always)]
unsafe fn plane<const HOW: usize, const TWO: bool>(s: *const u8, o: *mut u8) {
    let d = (s.add(2) as *const u16).read_unaligned() as usize;
    let f = vreinterpretq_u8_u16(vdupq_n_u16((s.add(4) as *const u16).read_unaligned()));
    let mut last = if TWO { f } else { first_byte(f) };
    let from_pl = load(FROM_PLANES.as_ptr());
    let mut p = s.add(FRONT);
    for g in 0..PARTS / 2 {
        let n = *s.add(6 + g) as usize;
        let (x, y) = (raw(&mut p, n & 15, from_pl), raw(&mut p, n >> 4, from_pl));
        let v = if TWO { join(x, y) } else { [x, y] };
        for (k, z) in v.into_iter().enumerate() {
            let i = g * 32 + k * 16;
            let e = if TWO {
                let z16 = vreinterpretq_u16_u8(z);
                vreinterpretq_u8_u16(veorq_u16(vshrq_n_u16::<1>(z16), vsubq_u16(vdupq_n_u16(0), vandq_u16(z16, vdupq_n_u16(1)))))
            } else {
                veorq_u8(half(z), vsubq_u8(vdupq_n_u8(0), vandq_u8(z, vdupq_n_u8(1))))
            };
            let add = |a: V, b: V| if TWO { vreinterpretq_u8_u16(vaddq_u16(vreinterpretq_u16_u8(a), vreinterpretq_u16_u8(b))) } else { vaddq_u8(a, b) };
            let v = if HOW == LEFT || i < d { last = if TWO { sums_two(e, last) } else { sums(e, last) }; last } else {
                let up = load(o.add(i - d));
                if HOW == ABOVE { add(e, up) } else {
                    if i == d { last = vdupq_n_u8(0); }
                    last = if TWO { sums_two(e, last) } else { sums(e, last) };
                    add(last, up)
                }
            };
            store(o.add(i), v);
        }
    }
}
