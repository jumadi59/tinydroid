//! The program's heap on macOS: one stretch of address space, so that cold.rs can pack what
//! nobody uses without touching libSystem's malloc zones (which system frameworks share and must
//! not meet locked pages). Doug Lea's allocator does the bookkeeping.
use super::mem::{up_os, OS_PAGE};
use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::*;

/// Only address space: pages take physical memory only when written.
pub const SPACE: usize = 4 << 30;
static LO: AtomicUsize = AtomicUsize::new(0);
static END: AtomicUsize = AtomicUsize::new(0);

struct Core;
unsafe impl dlmalloc::Allocator for Core {
    fn alloc(&self, n: usize) -> (*mut u8, usize, u32) {
        let n = up_os(n.max(1));
        unsafe {
            if LO.load(Ordering::Relaxed) == 0 {
                let p = libc::mmap(std::ptr::null_mut(), SPACE, 0, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0);
                if p == libc::MAP_FAILED { return (std::ptr::null_mut(), 0, 0); }
                LO.store(p as usize, Ordering::Relaxed);
                END.store(p as usize, Ordering::Relaxed);
            }
            let p = END.load(Ordering::Relaxed);
            if p + n > LO.load(Ordering::Relaxed) + SPACE || libc::mprotect(p as *mut _, n, libc::PROT_READ | libc::PROT_WRITE) != 0 {
                return (std::ptr::null_mut(), 0, 0);
            }
            END.store(p + n, Ordering::Relaxed);
            (p as *mut u8, n, 0)
        }
    }
    fn remap(&self, _: *mut u8, _: usize, _: usize, _: bool) -> *mut u8 { std::ptr::null_mut() }
    fn free_part(&self, _: *mut u8, _: usize, _: usize) -> bool { false }
    fn free(&self, _: *mut u8, _: usize) -> bool { false }
    fn can_release_part(&self, _: u32) -> bool { false }
    fn allocates_zeros(&self) -> bool { true }
    fn page_size(&self) -> usize { OS_PAGE }
}

pub struct Heap;
static mut D: dlmalloc::Dlmalloc<Core> = dlmalloc::Dlmalloc::new_with_allocator(Core);
/// Which thread is at work in there; 0: none
static BUSY: AtomicI32 = AtomicI32::new(0);
struct Turn;
impl Turn {
    fn new() -> Turn {
        let me = super::page::me();
        if BUSY.load(Ordering::Relaxed) == me { super::page::die("heap: used from inside itself\n"); }
        let mut n = 0u32;
        while BUSY.compare_exchange_weak(0, me, Ordering::Acquire, Ordering::Relaxed).is_err() {
            n += 1;
            if n % 256 == 0 { unsafe { libc::sched_yield(); } } else { std::hint::spin_loop(); }
        }
        Turn
    }
}
impl Drop for Turn { fn drop(&mut self) { BUSY.store(0, Ordering::Release); } }
/// Is this thread in the middle of it?
pub fn mine() -> bool { BUSY.load(Ordering::Relaxed) == super::page::me() }

#[cold]
fn none(l: Layout) { if l.size() < 1 << 20 { super::page::die("heap: the system has no memory for a small block\n"); } }
/// What a block says about itself: how much fits into it, and whether somebody has it (dlmalloc 0.2.13).
unsafe fn block(p: *mut u8) -> (usize, bool) { let h = *((p as usize - 8) as *const usize); ((h & !7).wrapping_sub(8), h & 2 != 0) }
const OVER: usize = 71;
/// Live block count per OS page: u16 because a 16 KiB Apple Silicon page holds up to 512 tiny blocks.
static mut USED: [u16; SPACE / OS_PAGE] = [0; SPACE / OS_PAGE];
/// Nobody has a block in there, and the OS page was given back.
const GONE: u16 = u16::MAX;
static HIGH: AtomicUsize = AtomicUsize::new(0);

#[inline]
unsafe fn count(p: *mut u8, n: usize, more: bool) {
    let u = &raw mut USED as *mut u16;
    let lo = LO.load(Ordering::Relaxed);
    let e = p as usize + n + 64;
    if more && e > HIGH.load(Ordering::Relaxed) { HIGH.store(e, Ordering::Relaxed); }
    for i in (p as usize - 16 - lo) / OS_PAGE..=((e - 1 - lo) / OS_PAGE).min(SPACE / OS_PAGE - 1) {
        let v = u.add(i);
        *v = if !more { *v - 1 } else if *v == GONE { 1 } else { *v + 1 };
    }
}
#[cold]
fn wrong(p: *mut u8, l: Layout, n: usize, used: bool) {
    static TOLD: AtomicU32 = AtomicU32::new(0);
    if TOLD.fetch_add(1, Ordering::Relaxed) >= 20 { return; }
    struct Buf { b: [u8; 256], n: usize }
    impl std::fmt::Write for Buf { fn write_str(&mut self, s: &str) -> std::fmt::Result { let k = s.len().min(self.b.len() - self.n); self.b[self.n..self.n + k].copy_from_slice(&s.as_bytes()[..k]); self.n += k; Ok(()) } }
    let mut b = Buf { b: [0; 256], n: 0 };
    let _ = std::fmt::Write::write_fmt(&mut b, format_args!("heap: block {p:p} of {} bytes, aligned to {}, was given back; it {}\n", l.size(), l.align(), if !used { "is free already" } else if n < l.size() { "is smaller" } else { "is bigger" }));
    unsafe { libc::write(2, b.b.as_ptr() as *const _, b.n); }
}

#[allow(static_mut_refs)]
unsafe impl GlobalAlloc for Heap {
    #[inline(never)]
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = { let _t = Turn::new(); let p = D.malloc(l.size(), l.align()); if !p.is_null() { count(p, block(p).0, true); } p };
        if p.is_null() { none(l); }
        p
    }
    #[inline(never)]
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = { let _t = Turn::new(); let p = D.calloc(l.size(), l.align()); if !p.is_null() { count(p, block(p).0, true); } p };
        if p.is_null() { none(l); }
        p
    }
    #[inline(never)]
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let (n, used) = {
            let _t = Turn::new();
            let (n, used) = block(p);
            if used && n >= l.size() { count(p, n, false); D.free(p, n, l.align()); if n <= l.size() + OVER { return; } }
            (n, used)
        };
        wrong(p, l, n, used);
    }
    #[inline(never)]
    unsafe fn realloc(&self, p: *mut u8, l: Layout, to: usize) -> *mut u8 {
        let (n, used, fits, q) = {
            let _t = Turn::new();
            let (n, used) = block(p);
            let fits = used && n >= l.size() && n <= l.size() + OVER;
            let q = if fits { D.realloc(p, n, l.align(), to) } else { D.malloc(to, l.align()) };
            if !q.is_null() { if fits { count(p, n, false); } count(q, block(q).0, true); }
            if !fits && !q.is_null() { std::ptr::copy_nonoverlapping(p, q, l.size().min(to)); if used && n >= l.size() { count(p, n, false); D.free(p, n, l.align()); } }
            (n, used, fits, q)
        };
        if q.is_null() { none(Layout::from_size_align_unchecked(to, l.align())); }
        if !fits { wrong(p, l, n, used); }
        q
    }
}

#[cfg(not(feature = "trace"))]
#[global_allocator]
static A: crate::big::Big<Heap> = crate::big::Big(Heap);
#[cfg(feature = "trace")]
#[global_allocator]
static A: crate::big::Big<tinydroid_core::strict::Strict<Heap>> = crate::big::Big(tinydroid_core::strict::Strict {
    inner: Heap,
    sys: tinydroid_core::strict::Sys {
        on: || unsafe { !libc::getenv(c"TINYDROID_STRICT_HEAP".as_ptr()).is_null() },
        end: |s| super::page::die(s),
    },
});

pub fn lo() -> usize { LO.load(Ordering::Relaxed) }
pub fn end() -> usize { END.load(Ordering::Relaxed) }

/// Give whole OS pages inside free blocks back to XNU (dlmalloc 0.2.13).
pub fn trim() -> usize {
    let _t = Turn::new();
    let (l, u) = (lo(), &raw mut USED as *mut u16);
    if l == 0 { return 0; }
    let e = HIGH.load(Ordering::Relaxed).min(end().saturating_sub(OS_PAGE)).saturating_sub(l) / OS_PAGE;
    let (mut i, mut n) = (1, 0);
    while i < e {
        let mut k = 0;
        unsafe { while i + k < e && *u.add(i + k) == 0 { *u.add(i + k) = GONE; k += 1; } }
        if k > 0 { n += k * OS_PAGE; super::page::drop_open(l + i * OS_PAGE, k * OS_PAGE); }
        i += k + 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn allocator_tracks_and_trims_pages() {
        let mut v: Vec<Vec<u8>> = (0..64).map(|k| vec![k as u8; 4096]).collect();
        assert!(lo() != 0 && end() > lo() && (end() - lo()) % OS_PAGE == 0);
        for (k, b) in v.iter().enumerate() { assert!(b.iter().all(|x| *x == k as u8)); }
        v.clear();
        drop(v);
        let _ = trim();
        let big = vec![0u8; 2 << 20];
        assert!(big.iter().all(|x| *x == 0));
    }
}
