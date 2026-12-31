//! Pages of memory and fault handling on macOS, for cold.rs.
//! Uses `OS_PAGE` (16 KiB on Apple Silicon, 4 KiB on Intel): `drop` releases locked pages while keeping them
//! `PROT_NONE`, `blank`/`zero` release open pages back as fresh zero-on-demand RW pages, `copy` reads shown
//! pages safely via `mach_vm_read_overwrite`, and `bring`/`fill` refill pages under `quiet` when multi-hand.
use super::mem::{self, up_os, OS_PAGE};
use crate::cold::fault;
use std::ffi::c_void;
use std::sync::atomic::*;
use tinydroid_core::pack::PAGE;

extern "C" {
    fn mach_task_self() -> u32;
    fn mach_vm_read_overwrite(target_task: u32, address: u64, size: u64, data: u64, outsize: *mut u64) -> i32;
}

static mut OLD_SEGV: std::mem::MaybeUninit<libc::sigaction> = std::mem::MaybeUninit::uninit();
static mut OLD_BUS: std::mem::MaybeUninit<libc::sigaction> = std::mem::MaybeUninit::uninit();
fn down_os(a: usize) -> usize { a & !(OS_PAGE - 1) }

/// This thread, cached once per thread (never allocates).
pub fn me() -> i32 {
    std::thread_local! { static ME: std::cell::Cell<i32> = const { std::cell::Cell::new(0) }; }
    ME.with(|m| {
        if m.get() == 0 {
            let mut tid = 0u64;
            unsafe { libc::pthread_threadid_np(libc::pthread_self(), &mut tid); }
            let id = (tid & 0x7fff_ffff) as i32;
            m.set(if id == 0 { 1 } else { id });
        }
        m.get()
    })
}
pub fn die(s: &str) -> ! { unsafe { libc::write(2, s.as_ptr() as *const _, s.len()); libc::abort() } }
/// Address space that costs nothing until it is written.
pub fn grab(n: usize) -> usize {
    let p = unsafe { libc::mmap(std::ptr::null_mut(), up_os(n.max(1)), 3, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
    if p == libc::MAP_FAILED { 0 } else { p as usize }
}
/// Reserved address space (`PROT_NONE`) until `commit` opens a chunk.
pub fn reserve(n: usize) -> usize {
    let p = unsafe { libc::mmap(std::ptr::null_mut(), up_os(n.max(1)), 0, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
    if p == libc::MAP_FAILED { 0 } else { p as usize }
}
pub fn commit(a: usize, n: usize) -> bool { protect(a, n, 3) }
/// 0 nobody may use it, 1 read, 3 read and write
pub fn protect(a: usize, n: usize, p: i32) -> bool {
    let (s, e) = (down_os(a), up_os(a + n));
    e == s || unsafe { libc::mprotect(s as *mut _, e - s, p) == 0 }
}
/// Which of n logical 4 KiB pages are resident? Bit 0 of each byte.
pub fn there(a: usize, n: usize, out: *mut u8) -> bool {
    let (s, e) = (down_os(a), up_os(a + n * PAGE));
    if e <= s { return true; }
    let mut v = [0 as libc::c_char; 512];
    let total = (e - s) / OS_PAGE;
    let mut done = 0;
    while done < total {
        let k = (total - done).min(v.len());
        if unsafe { libc::mincore((s + done * OS_PAGE) as *const _, k * OS_PAGE, v.as_mut_ptr()) } != 0 { return false; }
        let lo = s + done * OS_PAGE;
        let hi = lo + k * OS_PAGE;
        for i in 0..n {
            let p = a + i * PAGE;
            if p >= lo && p < hi { unsafe { *out.add(i) = (v[(p - lo) / OS_PAGE] & 1) as u8; } }
        }
        done += k;
    }
    true
}
/// Private resident pages in guest mappings (clean file views are never marked MINE in mem.rs).
pub fn written(a: usize, n: usize, out: *mut u8) -> bool { there(a, n, out) }
pub fn guest() -> (usize, usize) { mem::arena() }
pub fn cage() -> (usize, usize) { mem::cage() }

/// Drop locked (`PROT_NONE`) pages back to XNU while keeping them `PROT_NONE` so the next touch faults to unpack.
pub fn drop(a: usize, n: usize) {
    let (s, q) = (up_os(a), down_os(a + n));
    if q > s { unsafe { libc::mmap(s as *mut _, q - s, 0, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0); } }
}
/// Drop open RW pages back to XNU as fresh zero-on-demand RW pages, zeroing any partial 4 KiB edges without touching outside bytes.
pub fn blank(a: usize, n: usize) {
    let e = a + n;
    let (s, q) = (up_os(a), down_os(e));
    if q >= s {
        if q > s { unsafe { libc::mmap(s as *mut _, q - s, 3, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0); } }
        if s > a { unsafe { std::ptr::write_bytes(a as *mut u8, 0, s - a); } }
        if e > q { unsafe { std::ptr::write_bytes(q as *mut u8, 0, e - q); } }
    } else if e > a {
        unsafe { std::ptr::write_bytes(a as *mut u8, 0, e - a); }
    }
}
/// Open pages inside our own heap/mappings become zeros.
pub fn zero(a: usize, n: usize) -> bool { blank(a, n); true }
#[inline(always)]
pub fn ask(_a: usize, _n: usize) -> bool { true }
/// Pages that were locked and dropped may be used again: zeros.
pub fn renew_all(a: usize, n: usize) -> bool { protect(a, n, 3) }
/// Read one locked logical 4 KiB page while holding cold.rs's lock, then restore `PROT_NONE`.
pub fn peek(a: usize, b: *mut u8) -> bool {
    let s = down_os(a);
    unsafe {
        if libc::mprotect(s as *mut _, OS_PAGE, libc::PROT_READ) != 0 { return false; }
        std::ptr::copy_nonoverlapping(a as *const u8, b, PAGE);
        libc::mprotect(s as *mut _, OS_PAGE, 0);
    }
    true
}
/// Let the background packer read a locked OS page without changing it (`hide` re-locks if packing did not commit).
pub fn show(a: usize) { protect(down_os(a), OS_PAGE, 1); }
pub fn hide(a: usize) { protect(down_os(a), OS_PAGE, 0); }
/// Copy one OS page (`OS_PAGE` bytes) safely without the cold lock: returns false if unmapped or re-locked concurrently.
pub fn copy(a: usize, b: *mut u8) -> bool {
    let mut out = 0u64;
    unsafe { mach_vm_read_overwrite(mach_task_self(), a as u64, OS_PAGE as u64, b as u64, &mut out) == 0 && out == OS_PAGE as u64 }
}
pub fn ours(_: &std::process::Child) {}
/// `f(x)` on a detached pthread that never allocates from the program's dlmalloc heap.
pub fn lone<T: Send + 'static>(f: fn(T), x: T) -> bool {
    extern "C" fn go<T>(p: *mut c_void) -> *mut c_void {
        let (f, x) = unsafe { let v = (p as *mut (fn(T), T)).read(); libc::free(p); v };
        f(x);
        std::ptr::null_mut()
    }
    unsafe {
        let p = libc::malloc(std::mem::size_of::<(fn(T), T)>()) as *mut (fn(T), T);
        if p.is_null() { return false; }
        p.write((f, x));
        let mut a: libc::pthread_attr_t = std::mem::zeroed();
        let mut t: libc::pthread_t = std::mem::zeroed();
        libc::pthread_attr_init(&mut a);
        libc::pthread_attr_setstacksize(&mut a, 128 << 10);
        libc::pthread_attr_setdetachstate(&mut a, libc::PTHREAD_CREATE_DETACHED);
        let ok = libc::pthread_create(&mut t, &a, go::<T>, p as *mut c_void) == 0;
        libc::pthread_attr_destroy(&mut a);
        if !ok { std::mem::drop(p.read()); libc::free(p as *mut c_void); }
        ok
    }
}
pub fn own(n: usize) -> *mut u8 {
    let p = unsafe { libc::mmap(std::ptr::null_mut(), up_os(n.max(1)), 3, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
    if p == libc::MAP_FAILED { std::ptr::null_mut() } else { p as *mut u8 }
}
pub fn give(p: *mut u8, n: usize) { if !p.is_null() { unsafe { libc::munmap(p as *mut _, up_os(n.max(1))); } } }
pub fn thread(f: fn()) -> bool {
    extern "C" fn go(f: *mut c_void) -> *mut c_void {
        unsafe { libc::pthread_setname_np(c"packer".as_ptr()); }
        let f: fn() = unsafe { std::mem::transmute(f) };
        f();
        std::ptr::null_mut()
    }
    unsafe {
        let mut a: libc::pthread_attr_t = std::mem::zeroed();
        let mut t: libc::pthread_t = std::mem::zeroed();
        libc::pthread_attr_init(&mut a);
        libc::pthread_attr_setstacksize(&mut a, 256 << 10);
        libc::pthread_attr_setdetachstate(&mut a, libc::PTHREAD_CREATE_DETACHED);
        let ok = libc::pthread_create(&mut t, &a, go, f as *mut c_void) == 0;
        libc::pthread_attr_destroy(&mut a);
        ok
    }
}
/// Open one OS page (`OS_PAGE` bytes) with unpacked contents; pauses sibling hands when `!alone`.
pub fn bring(a: usize, b: *const u8, p: i32, alone: bool) -> bool {
    all(alone, || put(a, b, OS_PAGE / PAGE) && (p & 2 != 0 || protect(a, OS_PAGE, p)))
}
/// Refill `n` logical 4 KiB pages (always a multiple of `OS_PAGE / PAGE` on Apple Silicon).
pub fn fill(a: usize, b: *const u8, n: usize, alone: bool) -> bool { all(alone, || put(a, b, n)) }
fn all(alone: bool, f: impl FnOnce() -> bool) -> bool { if alone { f() } else { super::quiet(f) } }
fn put(a: usize, b: *const u8, n: usize) -> bool {
    if !protect(a, n * PAGE, 3) { return false; }
    unsafe { std::ptr::copy_nonoverlapping(b, a as *mut u8, n * PAGE); }
    true
}
pub fn renew(a: usize, p: i32) -> bool { protect(a, OS_PAGE, p) }
pub const LAZY: bool = false;
#[inline(always)]
pub fn missing(_a: usize, _n: usize) -> bool { false }
pub fn heap_end() -> usize { super::heap::end() }
/// Where the program's dlmalloc heap starts, ready for cold.rs.
pub fn prepare() -> Option<usize> {
    let lo = super::heap::lo();
    (lo != 0).then_some(lo)
}
/// Pages of the program's heap that hold nothing: notify cold.rs first, then release back to XNU as RW zeros.
pub fn drop_open(a: usize, n: usize) { crate::cold::dropped(a, n); blank(a, n); }

/// Address space for memory without contents (ghost.rs in the core)
pub fn space() {
    blocks();
    const LEN: usize = 1 << 30;
    let p = unsafe { libc::mmap(std::ptr::null_mut(), LEN, 0, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
    if p == libc::MAP_FAILED { return; }
    catch();
    GHOST.store(p as usize, Ordering::Relaxed);
    tinydroid_core::ghost::provide(tinydroid_core::ghost::Space {
        lo: p as usize,
        len: LEN,
        open: |a, n| { protect(a, n, 3); },
        close: |a, n| { crate::cold::gone(a, n); drop(a, n); },
        own: |a, n| { TOP.fetch_max(a + n, Ordering::Relaxed); crate::cold::guest(a, n, 3, false, true); },
    });
}
static GHOST: AtomicUsize = AtomicUsize::new(0);
static TOP: AtomicUsize = AtomicUsize::new(0);
pub fn ghosts() -> (usize, usize) { let l = GHOST.load(Ordering::Relaxed); (l, TOP.load(Ordering::Relaxed).saturating_sub(l) / PAGE) }

fn blocks() {
    const LEN: usize = 1 << 30;
    const SPAN: usize = 64 << 10;
    let p = unsafe { libc::mmap(std::ptr::null_mut(), LEN + SPAN, 0, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
    if p == libc::MAP_FAILED { return; }
    let lo = (p as usize).next_multiple_of(SPAN);
    BLOCKS.store(lo, Ordering::Relaxed);
    tinydroid_core::a64::blocks::provide(tinydroid_core::a64::blocks::Space {
        lo,
        len: LEN,
        open: |a, n| { if !protect(a, n, 3) { return false; } BLOCKS_END.fetch_max(a + n, Ordering::Relaxed); crate::cold::guest(a, n, 3, false, true); true },
        empty: crate::cold::vacate,
        table: reserve,
        grow: commit,
    });
}
static BLOCKS: AtomicUsize = AtomicUsize::new(0);
static BLOCKS_END: AtomicUsize = AtomicUsize::new(0);
pub fn block_pages() -> (usize, usize) { let l = BLOCKS.load(Ordering::Relaxed); (l, BLOCKS_END.load(Ordering::Relaxed).saturating_sub(l) / PAGE) }

/// Hear about faults from now on: macOS delivers protection faults as either SIGSEGV or SIGBUS.
pub fn catch() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::Relaxed) { return; }
    unsafe {
        let mut s: libc::sigaction = std::mem::zeroed();
        s.sa_sigaction = segv as *const () as usize;
        s.sa_flags = libc::SA_SIGINFO | libc::SA_NODEFER;
        #[allow(static_mut_refs)]
        libc::sigaction(libc::SIGSEGV, &s, OLD_SEGV.as_mut_ptr());
        #[allow(static_mut_refs)]
        libc::sigaction(libc::SIGBUS, &s, OLD_BUS.as_mut_ptr());
    }
}
#[cold]
unsafe fn fell(a: usize, ctx: *mut libc::c_void) {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::Relaxed) { return; }
    let mc = if ctx.is_null() { 0 } else { *((ctx as usize + 48) as *const usize) };
    #[cfg(target_arch = "x86_64")]
    let ip = if mc == 0 { 0 } else { *((mc + 16 + 16 * 8) as *const usize) };
    #[cfg(target_arch = "aarch64")]
    let ip = if mc == 0 { 0 } else { *((mc + 16 + 32 * 8) as *const usize) };
    let mut l = [0u8; 80];
    let mut n = 0;
    let mut hex = |s: &str, v: usize| { for c in s.bytes() { l[n] = c; n += 1; } for k in (0..12).rev() { l[n] = b"0123456789abcdef"[v >> (k * 4) & 15]; n += 1; } };
    hex("tinydroid: no memory at ", a);
    hex(", code at ", ip);
    hex(", thread ", me() as usize);
    l[n] = b'\n';
    libc::write(2, l.as_ptr() as *const _, n + 1);
    extern "C" { fn backtrace(b: *mut *mut c_void, n: libc::c_int) -> libc::c_int; fn backtrace_symbols_fd(b: *const *mut c_void, n: libc::c_int, f: libc::c_int); }
    let mut b = [std::ptr::null_mut(); 40];
    let n = backtrace(b.as_mut_ptr(), 40);
    backtrace_symbols_fd(b.as_ptr(), n, 2);
}
extern "C" fn segv(sig: i32, i: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
    unsafe {
        let a = (*i).si_addr as usize;
        if fault(a) || tinydroid_core::ghost::fault(a) || tinydroid_core::ghost::there(a) { return; }
        // never unwind out of the heap or cold-table locks
        if !super::heap::mine() && !crate::cold::mine() && super::code::resume(ctx, a) { return; }
        fell(a, ctx);
        #[allow(static_mut_refs)]
        let old = if sig == libc::SIGBUS { OLD_BUS.as_ptr() } else { OLD_SEGV.as_ptr() };
        libc::sigaction(sig, old, std::ptr::null_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drop_keeps_locked_and_bring_restores() {
        let a = grab(OS_PAGE);
        assert!(a != 0 && a % OS_PAGE == 0);
        let mut src = vec![0u8; OS_PAGE];
        for (i, b) in src.iter_mut().enumerate() { *b = (i.wrapping_mul(37) ^ 0x5a) as u8; }
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), a as *mut u8, OS_PAGE); }
        assert!(protect(a, OS_PAGE, 0));
        let mut got = vec![0u8; OS_PAGE];
        show(a);
        assert!(copy(a, got.as_mut_ptr()));
        hide(a);
        assert_eq!(got, src);
        let mut first = vec![0u8; PAGE];
        assert!(peek(a, first.as_mut_ptr()));
        assert_eq!(first, &src[..PAGE]);
        drop(a, OS_PAGE);
        // dropped page stays PROT_NONE until bring/renew opens it
        assert!(!copy(a, got.as_mut_ptr()));
        assert!(bring(a, src.as_ptr(), 3, true));
        assert_eq!(unsafe { std::slice::from_raw_parts(a as *const u8, OS_PAGE) }, &src[..]);
        give(a as *mut u8, OS_PAGE);
    }
}
