//! Memory for translated code on macOS (jit in the core), and what faults have to do with it.
//! It needs nothing but the C library, so that tests and examples of the core can use this file, too.
use std::ffi::{c_int, c_void};
#[cfg(target_arch = "x86_64")]
use tinydroid_core::a64::jit;
use tinydroid_core::a64::trap;
#[cfg(target_arch = "x86_64")]
use tinydroid_core::gl::jit::{provide as shaders, ROOM};

const MADV_FREE_REUSABLE: c_int = 7;

#[cfg(target_arch = "x86_64")]
extern "C" {
    fn mmap(a: *mut c_void, n: usize, p: c_int, f: c_int, fd: c_int, o: i64) -> *mut c_void;
    fn mprotect(a: *mut c_void, n: usize, p: c_int) -> c_int;
    fn madvise(a: *mut c_void, n: usize, k: c_int) -> c_int;
    fn munmap(a: *mut c_void, n: usize) -> c_int;
    fn sigaction(sig: c_int, new: *const Act, old: *mut Act) -> c_int;
    fn mach_task_self() -> u32;
    fn mach_vm_allocate(task: u32, addr: *mut u64, size: u64, flags: c_int) -> c_int;
    fn mach_vm_deallocate(task: u32, addr: u64, size: u64) -> c_int;
    fn mach_vm_remap(task: u32, addr: *mut u64, size: u64, mask: u64, flags: c_int, src_task: u32, src_addr: u64, copy: c_int, cur: *mut c_int, max: *mut c_int, inherit: c_int) -> c_int;
}
#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct Act { f: usize, mask: u32, flags: c_int }
#[cfg(target_arch = "x86_64")]
const NONE: Act = Act { f: 0, mask: 0, flags: 0 };
#[cfg(target_arch = "x86_64")]
const VM_ANYWHERE: c_int = 1;
#[cfg(target_arch = "x86_64")]
const VM_OVERWRITE: c_int = 0x4000;

#[cfg(target_arch = "x86_64")]
static mut RW: usize = 0;
/// Pages [a, a + n) are not written any more for now; with `all` nobody needs their contents.
#[cfg(target_arch = "x86_64")]
fn drop_(a: usize, n: usize, all: bool) {
    if !all { return; }
    let (a, e) = (a & !4095, (a + n + 4095) & !4095);
    if e > a { unsafe { madvise((RW + a) as *mut c_void, e - a, MADV_FREE_REUSABLE); } }
}
/// Dual RW + RX alias views of the same Mach VM object.
#[cfg(target_arch = "x86_64")]
unsafe fn pair(len: usize, near: usize) -> Option<(usize, usize)> {
    let task = mach_task_self();
    let mut rw = 0u64;
    if mach_vm_allocate(task, &mut rw, len as u64, VM_ANYWHERE) != 0 { return None; }
    let (mut cur, mut max) = (0, 0);
    let mut rx = if near != 0 { near.max(len * 4) as u64 - (len * 4) as u64 } else { 0 };
    let mut kr = if rx != 0 { mach_vm_remap(task, &mut rx, len as u64, 0, 0, task, rw, 0, &mut cur, &mut max, 1) } else { 1 };
    if kr != 0 { rx = 0; kr = mach_vm_remap(task, &mut rx, len as u64, 0, VM_ANYWHERE, task, rw, 0, &mut cur, &mut max, 1); }
    if kr != 0 || mprotect(rx as usize as *mut c_void, len, 5) != 0 {
        if kr == 0 { mach_vm_deallocate(task, rx, len as u64); }
        mach_vm_deallocate(task, rw, len as u64);
        return None;
    }
    Some((rw as usize, rx as usize))
}
/// Reserve address space for `len` bytes of code, near `near` if there is room, and some more for shaders.
#[cfg(target_arch = "x86_64")]
pub fn provide(len: usize, less: bool, near: usize) -> Result<(), &'static str> {
    unsafe {
        let all = len + ROOM;
        let Some((rw, rx)) = pair(all, near) else { return Err("the system does not allow translated code") };
        RW = rw;
        // 8 = SIGFPE, 10 = SIGBUS
        catch(8);
        catch(10);
        jit::provide(jit::Space { rw, rx, len, drop: drop_, traps: true }, less);
        shaders(rw + len, rx + len, ROOM);
    }
    Ok(())
}
/// Hear about a signal: 8 for arithmetic, 10 for SIGBUS, 11 for SIGSEGV (tests)
#[cfg(target_arch = "x86_64")]
pub fn catch(sig: c_int) { unsafe { let a = Act { f: signal as *const () as usize, mask: 0, flags: 0x40 | 0x10 }; sigaction(sig, &a, std::ptr::null_mut()); } }
#[cfg(target_arch = "x86_64")]
extern "C" fn signal(sig: c_int, info: *const u8, ctx: *mut c_void) {
    unsafe {
        // Darwin siginfo_t: si_addr lies at byte offset 24
        let a = *(info.add(24) as *const usize);
        if resume(ctx, if sig == 8 { 0 } else { a }) { return; }
        sigaction(sig, &NONE, std::ptr::null_mut());
    }
}
/// Darwin x86_64 __darwin_x86_thread_state64 order mapped from architectural [rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8..r15]
#[cfg(target_arch = "x86_64")]
const GP: [usize; 16] = [0, 2, 3, 1, 7, 6, 5, 4, 8, 9, 10, 11, 12, 13, 14, 15];
/// A fault that is nobody's. True if execution goes on where somebody waits for it.
#[cfg(target_arch = "x86_64")]
pub unsafe fn resume(ctx: *mut c_void, a: usize) -> bool {
    if ctx.is_null() { return false; }
    // Darwin ucontext_t: uc_mcontext pointer at +48; __darwin_mcontext64: __es (16) + __ss (168) + __fs (xmm0 at +168)
    let mc = *((ctx as usize + 48) as *const usize);
    if mc == 0 { return false; }
    let g = (mc + 16) as *mut u64;
    let xmm = (mc + 352) as *const [u64; 2];
    let mut r = trap::Regs { gp: GP.map(|k| *g.add(k)), ip: *g.add(16), flags: *g.add(17), xmm };
    if !trap::fault(&mut r, a as u64) { return false; }
    for (k, v) in GP.iter().zip(r.gp) { *g.add(*k) = v; }
    *g.add(16) = r.ip;
    *g.add(17) = r.flags;
    true
}
#[cfg(target_arch = "aarch64")]
pub unsafe fn resume(ctx: *mut c_void, a: usize) -> bool {
    if ctx.is_null() { return false; }
    // Darwin ucontext_t: uc_mcontext at +48; __darwin_mcontext64: __es (16) + __ss (x[0..29], fp, lr, sp, pc)
    let mc = *((ctx as usize + 48) as *const usize);
    if mc == 0 { return false; }
    let ss = (mc + 16) as *mut u64;
    let (mut sp, mut pc, mut x0) = (*ss.add(31), *ss.add(32), *ss);
    if !trap::fault_a64(&mut sp, &mut pc, &mut x0, a as u64) { return false; }
    *ss.add(31) = sp;
    *ss.add(32) = pc;
    *ss = x0;
    true
}

// ---- the same for code made from Java (dj in the core), in a place of its own ----
#[cfg(target_arch = "x86_64")]
static mut DRW: usize = 0;
#[cfg(target_arch = "x86_64")]
fn ddrop(a: usize, n: usize, all: bool) {
    if !all { return; }
    let (a, e) = (a & !4095, (a + n + 4095) & !4095);
    if e > a { unsafe { madvise((DRW + a) as *mut c_void, e - a, MADV_FREE_REUSABLE); } }
}
/// `more`: so much address space stays free behind the code that can run, for files (`shelf`)
#[cfg(target_arch = "x86_64")]
pub fn java(len: usize, more: usize) -> Result<tinydroid_core::dj::Space, &'static str> {
    unsafe {
        let bad = -1isize as *mut c_void;
        let all = mmap(std::ptr::null_mut(), len + more, 0, 0x1002, -1, 0);
        if all == bad { return Err("no memory for code"); }
        let task = mach_task_self();
        let mut rw = 0u64;
        if mach_vm_allocate(task, &mut rw, len as u64, VM_ANYWHERE) != 0 { munmap(all, len + more); return Err("no memory for code"); }
        let (mut rx, mut cur, mut max) = (all as usize as u64, 0, 0);
        let kr = mach_vm_remap(task, &mut rx, len as u64, 0, VM_OVERWRITE, task, rw, 0, &mut cur, &mut max, 1);
        if kr != 0 || mprotect(all, len, 5) != 0 {
            mach_vm_deallocate(task, rw, len as u64);
            munmap(all, len + more);
            return Err("the system does not allow translated code");
        }
        DRW = rw as usize;
        Ok(tinydroid_core::dj::Space { rw: rw as usize, rx: all as usize, len, more, drop: ddrop })
    }
}
/// A file with code comes to this address, where there is `room`: how long it is. Its pages can be read and executed, and nobody writes them.
#[cfg(target_arch = "x86_64")]
pub fn shelf(p: &str, at: usize, room: usize) -> Option<usize> {
    use std::os::fd::AsRawFd;
    let f = std::fs::File::open(p).ok()?;
    let n = f.metadata().ok()?.len() as usize;
    if n == 0 || n > room { return None; }
    if unsafe { mmap(at as *mut c_void, n, 5, 0x12, f.as_raw_fd(), 0) } == at as *mut c_void { return Some(n); }
    unshelf(at, n);
    None
}
/// Its pages need not be in memory: whoever wants one gets it again.
#[cfg(target_arch = "x86_64")]
pub fn rest(at: usize, n: usize) { unsafe { madvise(at as *mut c_void, n, 4); } }
#[cfg(target_arch = "x86_64")]
pub fn unshelf(at: usize, n: usize) { unsafe { mmap(at as *mut c_void, n, 0, 0x1012, -1, 0); } }

// ---- Apple Silicon MAP_JIT executable code memory (APRR/SPRR W^X + icache maintenance) ----
#[cfg(target_arch = "aarch64")]
extern "C" {
    fn mmap(a: *mut c_void, n: usize, p: c_int, f: c_int, fd: c_int, o: i64) -> *mut c_void;
    fn madvise(a: *mut c_void, n: usize, k: c_int) -> c_int;
    fn munmap(a: *mut c_void, n: usize) -> c_int;
    fn pthread_jit_write_protect_supported_np() -> c_int;
    fn pthread_jit_write_protect_np(enabled: c_int);
    fn sys_icache_invalidate(start: *mut c_void, len: usize);
}
#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(test), allow(dead_code))]
struct WriteGuard(bool);
#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(test), allow(dead_code))]
impl WriteGuard {
    unsafe fn enter() -> Self {
        let wp = pthread_jit_write_protect_supported_np() != 0;
        if wp { pthread_jit_write_protect_np(0); }
        Self(wp)
    }
}
#[cfg(target_arch = "aarch64")]
impl Drop for WriteGuard {
    fn drop(&mut self) {
        if self.0 { unsafe { pthread_jit_write_protect_np(1); } }
    }
}
/// Executable JIT memory backed by `MAP_JIT` on Apple Silicon (16 KiB page aligned, per-thread W^X).
#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(test), allow(dead_code))]
pub struct JitMem { base: usize, len: usize }
#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(test), allow(dead_code))]
impl JitMem {
    pub fn alloc(len: usize) -> Result<Self, &'static str> {
        const MAP_JIT: c_int = 0x0800;
        let len = super::mem::up_os(len.max(1));
        let bad = -1isize as *mut c_void;
        // PROT_READ | PROT_WRITE | PROT_EXEC (7), MAP_PRIVATE | MAP_ANON | MAP_JIT (0x1802)
        let p = unsafe { mmap(std::ptr::null_mut(), len, 7, 0x1002 | MAP_JIT, -1, 0) };
        if p == bad { return Err("the system does not allow translated code"); }
        Ok(Self { base: p as usize, len })
    }
    pub fn base(&self) -> usize { self.base }
    pub fn len(&self) -> usize { self.len }
    /// Switch current thread to writable, run `f` on `[off, off + n)`, flush instruction cache, and restore execute mode.
    pub fn with_write<R>(&mut self, off: usize, n: usize, f: impl FnOnce(&mut [u8]) -> R) -> Result<R, &'static str> {
        if off.checked_add(n).is_none_or(|e| e > self.len) { return Err("code outside JIT buffer"); }
        unsafe {
            let _g = WriteGuard::enter();
            let dst = (self.base + off) as *mut u8;
            let r = f(std::slice::from_raw_parts_mut(dst, n));
            sys_icache_invalidate(dst as *mut c_void, n);
            Ok(r)
        }
    }
    /// Emit `code` at byte offset `off`, flush icache, and return the executable address.
    pub fn write(&mut self, off: usize, code: &[u8]) -> Result<usize, &'static str> {
        self.with_write(off, code.len(), |dst| dst.copy_from_slice(code))?;
        Ok(self.base + off)
    }
    /// Release unused whole OS pages back to XNU without unmapping the JIT reservation.
    pub fn discard(&self, off: usize, n: usize) {
        let a = super::mem::up_os(off);
        let e = off.saturating_add(n).min(self.len) & !(super::mem::OS_PAGE - 1);
        if e > a { unsafe { madvise((self.base + a) as *mut c_void, e - a, MADV_FREE_REUSABLE); } }
    }
}
#[cfg(target_arch = "aarch64")]
impl Drop for JitMem {
    fn drop(&mut self) {
        if self.base != 0 { unsafe { munmap(self.base as *mut c_void, self.len); } }
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;
    #[test]
    fn map_jit_executes_and_patches_arm64_code() {
        let mut mem = JitMem::alloc(16384).expect("MAP_JIT alloc");
        assert!(mem.base() != 0 && mem.len() >= 16384);
        // add w0, w0, #42; ret
        let mut code = [0u8; 8];
        code[0..4].copy_from_slice(&0x1100_a800u32.to_le_bytes());
        code[4..8].copy_from_slice(&0xd65f_03c0u32.to_le_bytes());
        let entry = mem.write(0, &code).expect("write first");
        let f: extern "C" fn(u32) -> u32 = unsafe { std::mem::transmute(entry) };
        assert_eq!(f(100), 142);
        // Patch the same slot in place to verify sys_icache_invalidate: add w0, w0, #99; ret
        code[0..4].copy_from_slice(&0x1101_8c00u32.to_le_bytes());
        let entry2 = mem.write(0, &code).expect("patch");
        assert_eq!(entry, entry2);
        assert_eq!(f(100), 199);
        mem.discard(0, mem.len());
    }
}
