//! Lines of pixels with ARM64 NEON. Each function gives the exact same numbers, bit for bit,
//! as the scalar paths in `paint.rs` and `canvas.rs`; the tests there compare both.
use std::arch::aarch64::*;

/// Is NEON enabled? `TINYDROID_NOAVX` or `TINYDROID_NONEON` disables it for benchmarking/tests.
#[inline(always)]
pub fn have() -> bool {
    #[cfg(test)]
    if OFF.with(|o| o.get()) { return false; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TINYDROID_NOAVX").is_none() && std::env::var_os("TINYDROID_NONEON").is_none())
}
#[cfg(test)]
thread_local! { static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(test)]
pub fn without<X>(f: impl FnOnce() -> X) -> X { OFF.with(|o| o.set(true)); let x = f(); OFF.with(|o| o.set(false)); x }

/// Bytes of `a` and `b`, `k` of 256 parts of the second, `half` added before shifting by 8.
pub unsafe fn mix(a: &[u8], b: &[u8], k: u16, half: u16, o: &mut [u8]) -> usize {
    let n = a.len().min(b.len()).min(o.len());
    if n < 16 { return 0; }
    let (kk, jk, hf) = (vdupq_n_u16(k), vdupq_n_u16(256 - k), vdupq_n_u16(half));
    let mut i = 0;
    loop {
        let (u, v) = (vld1q_u8(a.as_ptr().add(i)), vld1q_u8(b.as_ptr().add(i)));
        let lo = vmlaq_u16(vmlaq_u16(hf, vmovl_u8(vget_low_u8(u)), jk), vmovl_u8(vget_low_u8(v)), kk);
        let hi = vmlaq_u16(vmlaq_u16(hf, vmovl_high_u8(u), jk), vmovl_high_u8(v), kk);
        vst1q_u8(o.as_mut_ptr().add(i), vcombine_u8(vshrn_n_u16::<8>(lo), vshrn_n_u16::<8>(hi)));
        if i + 16 == n { return n; }
        i = (i + 16).min(n - 16);
    }
}

/// Hint the L1 cache for lines needed soon.
#[inline(always)]
pub fn soon(s: &[u8]) {
    for c in s.chunks(64) {
        unsafe { std::arch::asm!("prfm pldl1keep, [{p}]", p = in(reg) c.as_ptr(), options(readonly, nostack, preserves_flags)); }
    }
}

/// Gather 4 pairs `(t[i], t[i + 1])` into `(left_4px, right_4px)`.
#[inline(always)]
unsafe fn pairs4(t: *const u32, i: [usize; 4]) -> (uint8x16_t, uint8x16_t) {
    let p01 = vcombine_u64(vld1_u64(t.add(i[0]) as *const u64), vld1_u64(t.add(i[1]) as *const u64));
    let p23 = vcombine_u64(vld1_u64(t.add(i[2]) as *const u64), vld1_u64(t.add(i[3]) as *const u64));
    let (a, b) = (vreinterpretq_u32_u64(p01), vreinterpretq_u32_u64(p23));
    (vreinterpretq_u8_u32(vuzp1q_u32(a, b)), vreinterpretq_u8_u32(vuzp2q_u32(a, b)))
}
#[inline(always)]
unsafe fn hfracs(p: u32, step: u32) -> (uint16x8_t, uint16x8_t) {
    let f = |k: u32| (p.wrapping_add(step.wrapping_mul(k)) >> 8 & 255) as u16;
    let lo = vcombine_u16(vdup_n_u16(f(0)), vdup_n_u16(f(1)));
    let hi = vcombine_u16(vdup_n_u16(f(2)), vdup_n_u16(f(3)));
    (lo, hi)
}
#[inline(always)]
unsafe fn mix_u16(l: uint16x8_t, r: uint16x8_t, f: uint16x8_t) -> uint16x8_t {
    let g = vsubq_u16(vdupq_n_u16(256), f);
    vshrq_n_u16::<8>(vmlaq_u16(vmulq_u16(l, g), r, f))
}

/// Horizontal bilinear stretch: `out` is a multiple of 4 (or 8), all places and right neighbours in `t`.
pub unsafe fn some(t: &[u32], mut p: u32, step: u32, out: &mut [u32]) {
    let t = t.as_ptr();
    for o in out.chunks_exact_mut(4) {
        let i = std::array::from_fn(|k| (p.wrapping_add(step.wrapping_mul(k as u32)) >> 16) as usize);
        let (l, r) = pairs4(t, i);
        let (fl, fh) = hfracs(p, step);
        let lo = vmovn_u16(mix_u16(vmovl_u8(vget_low_u8(l)), vmovl_u8(vget_low_u8(r)), fl));
        let hi = vmovn_u16(mix_u16(vmovl_high_u8(l), vmovl_high_u8(r), fh));
        vst1q_u8(o.as_mut_ptr() as *mut u8, vcombine_u8(lo, hi));
        p = p.wrapping_add(step.wrapping_mul(4));
    }
}

/// 2D bilinear stretch from two lines (`fv` of 256 parts of the second).
pub unsafe fn both(a: &[u32], b: &[u32], fv: u32, mut p: u32, step: u32, out: &mut [u32]) {
    let vf = vdupq_n_u16(fv as u16);
    let (a, b) = (a.as_ptr(), b.as_ptr());
    for o in out.chunks_exact_mut(4) {
        let i = std::array::from_fn(|k| (p.wrapping_add(step.wrapping_mul(k as u32)) >> 16) as usize);
        let ((al, ar), (bl, br)) = (pairs4(a, i), pairs4(b, i));
        let (fl, fh) = hfracs(p, step);
        let l0 = mix_u16(vmovl_u8(vget_low_u8(al)), vmovl_u8(vget_low_u8(bl)), vf);
        let r0 = mix_u16(vmovl_u8(vget_low_u8(ar)), vmovl_u8(vget_low_u8(br)), vf);
        let l1 = mix_u16(vmovl_high_u8(al), vmovl_high_u8(bl), vf);
        let r1 = mix_u16(vmovl_high_u8(ar), vmovl_high_u8(br), vf);
        let lo = vmovn_u16(mix_u16(l0, r0, fl));
        let hi = vmovn_u16(mix_u16(l1, r1, fh));
        vst1q_u8(o.as_mut_ptr() as *mut u8, vcombine_u8(lo, hi));
        p = p.wrapping_add(step.wrapping_mul(4));
    }
}

/// A line of YUV420 video in groups of 16, bit-exact with `Yuv::rest`.
/// Uses pre-halved shifts (`<< 6` for luma, `<< 7` for chroma) so single-cycle `vqdmulhq_s16`
/// computes `(a * b) >> 16` without ever saturating.
pub unsafe fn video(c: [i16; 6], y: &[u8], u: &[u8], v: &[u8], out: &mut [u32]) -> usize {
    let [y0, ky, krv, kgu, kgv, kbu] = c.map(|v| vdupq_n_s16(v));
    let (eight, half, solid) = (vdupq_n_s16(8), vdup_n_u8(0x80), vdupq_n_u8(255));
    let wide = |s: *const u8| {
        let a = |p: *const u8| vshlq_n_s16::<7>(vmovl_s8(vreinterpret_s8_u8(veor_u8(vld1_u8(p), half))));
        let a0 = a(s);
        let m = vaddq_s16(vshrq_n_s16::<1>(a0), vshrq_n_s16::<1>(a(s.add(1))));
        (vzip1q_s16(a0, m), vzip2q_s16(a0, m))
    };
    let (n, m) = (out.len().min(y.len()), u.len().min(v.len()));
    let mut at = 0;
    while at + 16 <= n && at / 2 + 9 <= m {
        let l = vld1q_u8(y.as_ptr().add(at));
        let luma = |x: uint16x8_t| vaddq_s16(vqdmulhq_s16(vshlq_n_s16::<6>(vsubq_s16(vreinterpretq_s16_u16(x), y0)), ky), eight);
        let (l0, l1) = (luma(vmovl_u8(vget_low_u8(l))), luma(vmovl_high_u8(l)));
        let ((u0, u1), (v0, v1)) = (wide(u.as_ptr().add(at / 2)), wide(v.as_ptr().add(at / 2)));
        let red = |l, v| vshrq_n_s16::<4>(vaddq_s16(l, vqdmulhq_s16(v, krv)));
        let green = |l, u, v| vshrq_n_s16::<4>(vsubq_s16(vsubq_s16(l, vqdmulhq_s16(u, kgu)), vqdmulhq_s16(v, kgv)));
        let blue = |l, u| vshrq_n_s16::<4>(vaddq_s16(l, vqdmulhq_s16(u, kbu)));
        let r = vcombine_u8(vqmovun_s16(red(l0, v0)), vqmovun_s16(red(l1, v1)));
        let g = vcombine_u8(vqmovun_s16(green(l0, u0, v0)), vqmovun_s16(green(l1, u1, v1)));
        let b = vcombine_u8(vqmovun_s16(blue(l0, u0)), vqmovun_s16(blue(l1, u1)));
        vst4q_u8(out.as_mut_ptr().add(at) as *mut u8, uint8x16x4_t(r, g, b, solid));
        at += 16;
    }
    at
}

/// 16x16 byte matrix transpose for rotated video planes.
pub unsafe fn turn(s: *const u8, st: isize, d: *mut u8, to: isize) {
    let mut r: [uint8x16_t; 16] = std::array::from_fn(|i| vld1q_u8(s.offset(i as isize * st)));
    for _ in 0..4 {
        r = std::array::from_fn(|i| if i & 1 == 0 { vzip1q_u8(r[i / 2], r[i / 2 + 8]) } else { vzip2q_u8(r[i / 2], r[i / 2 + 8]) });
    }
    for (j, r) in r.iter().enumerate() { vst1q_u8(d.offset(j as isize * to), *r); }
}

/// `a * b / 255`, rounded, bit-exact with `canvas::scale`.
#[inline(always)]
unsafe fn times(a: uint16x8_t, b: uint16x8_t) -> uint16x8_t {
    let t = vaddq_u16(vmulq_u16(a, b), vdupq_n_u16(128));
    vshrq_n_u16::<8>(vaddq_u16(t, vshrq_n_u16::<8>(t)))
}
#[inline(always)]
unsafe fn split(v: uint8x16_t) -> (uint16x8_t, uint16x8_t) { (vmovl_u8(vget_low_u8(v)), vmovl_high_u8(v)) }
#[inline(always)]
unsafe fn pack(lo: uint16x8_t, hi: uint16x8_t) -> uint8x16_t { vcombine_u8(vqmovn_u16(lo), vqmovn_u16(hi)) }
/// Replicate each pixel's alpha across all 4 channels (lanes 3 -> 0..3, lane 7 -> 4..7).
#[inline(always)]
unsafe fn alpha(v: uint16x8_t) -> uint16x8_t {
    const IDX: [u8; 16] = [6, 7, 6, 7, 6, 7, 6, 7, 14, 15, 14, 15, 14, 15, 14, 15];
    vreinterpretq_u16_u8(vqtbl1q_u8(vreinterpretq_u8_u16(v), vld1q_u8(IDX.as_ptr())))
}
#[inline(always)]
unsafe fn cover4(k: u32) -> (uint16x8_t, uint16x8_t) {
    let b = k.to_le_bytes();
    (vcombine_u16(vdup_n_u16(b[0] as u16), vdup_n_u16(b[1] as u16)), vcombine_u16(vdup_n_u16(b[2] as u16), vdup_n_u16(b[3] as u16)))
}
#[inline(always)]
unsafe fn over(p: *mut u32, lo: uint16x8_t, hi: uint16x8_t) {
    let all = vdupq_n_u16(255);
    let (dl, dh) = split(vld1q_u8(p as *const u8));
    let d = pack(times(dl, vsubq_u16(all, alpha(lo))), times(dh, vsubq_u16(all, alpha(hi))));
    vst1q_u8(p as *mut u8, vaddq_u8(d, pack(lo, hi)));
}
#[inline(always)]
unsafe fn cov4(cov: &[u8], i: usize) -> u32 { (cov.as_ptr().add(i) as *const u32).read_unaligned() }

/// `tint` of canvas.rs in groups of four. Returns how many pixels were handled.
pub unsafe fn tint(p: *mut u32, cov: &[u8], c: u32) -> usize {
    let n = cov.len() & !3;
    let v = vreinterpretq_u8_u32(vdupq_n_u32(c));
    let ((lo, hi), solid) = (split(v), c >> 24 == 255);
    let mut i = 0;
    while i < n {
        let k = cov4(cov, i);
        if k == !0 { if solid { vst1q_u8(p.add(i) as *mut u8, v); } else { over(p.add(i), lo, hi); } }
        else if k != 0 { let (a, b) = cover4(k); over(p.add(i), times(lo, a), times(hi, b)); }
        i += 4;
    }
    n
}

/// `pour` of canvas.rs in groups of four. Returns how many pixels were handled.
pub unsafe fn pour(p: *mut u32, s: &[u32], cov: &[u8]) -> usize {
    let n = cov.len().min(s.len()) & !3;
    let mut i = 0;
    while i < n {
        let k = cov4(cov, i);
        if k != 0 {
            let v32 = vld1q_u32(s.as_ptr().add(i));
            let v = vreinterpretq_u8_u32(v32);
            let min_a = vminvq_u32(vshrq_n_u32::<24>(v32));
            if k == !0 && min_a == 255 {
                vst1q_u32(p.add(i), v32);
            } else if vmaxvq_u32(v32) != 0 {
                let (lo, hi) = split(v);
                if k == !0 { over(p.add(i), lo, hi); } else { let (a, b) = cover4(k); over(p.add(i), times(lo, a), times(hi, b)); }
            }
        }
        i += 4;
    }
    n
}

/// `quick::mix` of canvas.rs in groups of four (Porter-Duff modes and multiply).
pub unsafe fn meet(p: *mut u32, s: &[u32], step: usize, cov: &[u8], mode: u8, (fs, fd): (u8, u8)) -> usize {
    let n = cov.len() & !3;
    let (z, all, one) = (vdupq_n_u16(0), vdupq_n_u16(255), vdupq_n_u16(256));
    let part = |v: uint16x8_t, k: u8, o: uint16x8_t| match k { 0 => z, 1 => v, 2 => times(v, alpha(o)), _ => times(v, vsubq_u16(all, alpha(o))) };
    let colour = vreinterpretq_u8_u32(vdupq_n_u32(s[0]));
    let mut i = 0;
    while i < n {
        let k = cov4(cov, i);
        if k != 0 {
            let sv = if step == 0 { colour } else { vld1q_u8(s.as_ptr().add(i) as *const u8) };
            let dv = vld1q_u8(p.add(i) as *const u8);
            let ((sl, sh), (dl, dh)) = (split(sv), split(dv));
            let mut r = if mode == 13 { pack(times(sl, dl), times(sh, dh)) } else { pack(vaddq_u16(part(sl, fs, dl), part(dl, fd, sl)), vaddq_u16(part(sh, fs, dh), part(dh, fd, sh))) };
            if k != !0 {
                let (a, b) = cover4(k);
                let (a, b) = (vaddq_u16(a, vshrq_n_u16::<7>(a)), vaddq_u16(b, vshrq_n_u16::<7>(b)));
                let (rl, rh) = split(r);
                let lerp = |d: uint16x8_t, r: uint16x8_t, f: uint16x8_t| vshrq_n_u16::<8>(vaddq_u16(vmulq_u16(d, vsubq_u16(one, f)), vmulq_u16(r, f)));
                r = pack(lerp(dl, rl, a), lerp(dh, rh, b));
            }
            vst1q_u8(p.add(i) as *mut u8, r);
        }
        i += 4;
    }
    n
}

/// Linear gradient LUT sampling, four at a time.
pub unsafe fn ramp(lut: &[u32], t0: f32, st: f32, x: i32, out: &mut [u32]) {
    assert!(lut.len() >= 256);
    let (z, one, k, h) = (vdupq_n_f32(0.), vdupq_n_f32(1.), vdupq_n_f32(255.), vdupq_n_f32(0.5));
    let (a, b) = (vdupq_n_f32(t0), vdupq_n_f32(st));
    let off: [i32; 4] = [0, 1, 2, 3];
    let mut n = vaddq_s32(vdupq_n_s32(x), vld1q_s32(off.as_ptr()));
    let step4 = vdupq_n_s32(4);
    for o in out.chunks_exact_mut(4) {
        let t = vaddq_f32(a, vmulq_f32(b, vcvtq_f32_s32(n)));
        let cl = vminq_f32(vmaxq_f32(t, z), one);
        let idx = vcvtq_s32_f32(vaddq_f32(vmulq_f32(cl, k), h));
        let mut q = [0i32; 4];
        vst1q_s32(q.as_mut_ptr(), idx);
        for j in 0..4 { *o.get_unchecked_mut(j) = *lut.get_unchecked(q[j] as usize & 255); }
        n = vaddq_s32(n, step4);
    }
}

/// RGB565 bilinear lookup from two lines (`fv` of 256 parts of the second), four pixels at a time.
pub unsafe fn pick(a: &[u16], b: &[u16], fv: u32, mut x: i64, step: i64, out: &mut [u32]) {
    let (f, g) = (vdupq_n_u16(fv as u16), vdupq_n_u16((256 - fv) as u16));
    let (five, six, solid) = (vdupq_n_u16(31), vdupq_n_u16(63), vdupq_n_u32(0xff00_0000));
    let wide5 = |v: uint16x8_t| vorrq_u16(vshlq_n_u16::<3>(v), vshrq_n_u16::<2>(v));
    let wide6 = |v: uint16x8_t| vorrq_u16(vshlq_n_u16::<2>(v), vshrq_n_u16::<4>(v));
    let load4 = |l: *const u16, i: [usize; 4]| {
        let mut buf = [0u32; 4];
        for k in 0..4 { buf[k] = (l.add(i[k]) as *const u32).read_unaligned(); }
        vreinterpretq_u16_u32(vld1q_u32(buf.as_ptr()))
    };
    for o in out.chunks_exact_mut(4) {
        let p = [x, x + step, x + step * 2, x + step * 3];
        let i = p.map(|p| (p >> 16) as usize);
        let hf = p.map(|p| (p >> 8 & 255) as u16);
        let h = [256 - hf[0], hf[0], 256 - hf[1], hf[1], 256 - hf[2], hf[2], 256 - hf[3], hf[3]];
        let hv = vld1q_u16(h.as_ptr());
        let (u, v) = (load4(a.as_ptr(), i), load4(b.as_ptr(), i));
        let part = |u: uint16x8_t, v: uint16x8_t| {
            let m = vshrq_n_u16::<8>(vaddq_u16(vmulq_u16(u, g), vmulq_u16(v, f)));
            let p0 = vmull_u16(vget_low_u16(m), vget_low_u16(hv));
            let p1 = vmull_high_u16(m, hv);
            vshrq_n_u32::<8>(vpaddq_u32(p0, p1))
        };
        let r = part(wide5(vshrq_n_u16::<11>(u)), wide5(vshrq_n_u16::<11>(v)));
        let gr = part(wide6(vandq_u16(vshrq_n_u16::<5>(u), six)), wide6(vandq_u16(vshrq_n_u16::<5>(v), six)));
        let bl = part(wide5(vandq_u16(u, five)), wide5(vandq_u16(v, five)));
        let px = vorrq_u32(vorrq_u32(r, vshlq_n_u32::<8>(gr)), vorrq_u32(vshlq_n_u32::<16>(bl), solid));
        vst1q_u32(o.as_mut_ptr(), px);
        x += step * 4;
    }
}

/// Fill `n` pixels (at least 4) with solid color `c`.
pub unsafe fn dye(p: *mut u32, n: usize, c: u32) {
    let v = vdupq_n_u32(c);
    let mut i = 0;
    while i + 4 <= n { vst1q_u32(p.add(i), v); i += 4; }
    vst1q_u32(p.add(n - 4), v);
}

/// Translucent color `c` blended over `n` pixels in groups of four.
pub unsafe fn veil(p: *mut u32, n: usize, c: u32) -> usize {
    let (v, a) = (vreinterpretq_u8_u32(vdupq_n_u32(c)), vdupq_n_u16(255 - (c >> 24) as u16));
    let n = n & !3;
    let mut i = 0;
    while i < n {
        let (l, h) = split(vld1q_u8(p.add(i) as *const u8));
        vst1q_u8(p.add(i) as *mut u8, vaddq_u8(pack(times(l, a), times(h, a)), v));
        i += 4;
    }
    n
}
