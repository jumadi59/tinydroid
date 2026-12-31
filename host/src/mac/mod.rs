//! What the host needs from macOS.
pub mod browser;
pub mod code;
pub mod fs;
pub mod gl;
pub mod heap;
pub mod link;
pub mod mem;
pub mod one;
pub mod page;
pub mod real;
pub mod screen;
pub mod sock;
pub mod sound;
pub mod window;

use std::ffi::{c_char, c_void, CStr};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

extern "C" {
    fn arc4random_buf(buf: *mut c_void, nbytes: usize);
    fn mach_vm_region(task: u32, addr: *mut u64, size: *mut u64, flavor: i32, info: *mut i32, count: *mut u32, obj: *mut u32) -> i32;
    fn proc_regionfilename(pid: i32, addr: u64, buf: *mut c_void, size: u32) -> i32;
    fn mach_task_self() -> u32;
    fn mach_thread_self() -> u32;
    fn thread_suspend(target_act: u32) -> i32;
    fn thread_resume(target_act: u32) -> i32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    fn task_info(target_task: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
}

fn sysctl_u64(name: &CStr) -> Option<u64> {
    let (mut v, mut n) = (0u64, 8usize);
    let r = unsafe { libc::sysctlbyname(name.as_ptr(), &mut v as *mut _ as *mut _, &mut n, std::ptr::null_mut(), 0) };
    (r == 0 && n == 8).then_some(v)
}
fn sysctl_i32(name: &CStr) -> Option<i32> {
    let (mut v, mut n) = (0i32, 4usize);
    let r = unsafe { libc::sysctlbyname(name.as_ptr(), &mut v as *mut _ as *mut _, &mut n, std::ptr::null_mut(), 0) };
    (r == 0 && n == 4).then_some(v)
}
fn sysctl_str(name: &CStr) -> Option<String> {
    let mut n = 0usize;
    if unsafe { libc::sysctlbyname(name.as_ptr(), std::ptr::null_mut(), &mut n, std::ptr::null_mut(), 0) } != 0 || n == 0 { return None; }
    let mut b = vec![0u8; n];
    if unsafe { libc::sysctlbyname(name.as_ptr(), b.as_mut_ptr() as *mut _, &mut n, std::ptr::null_mut(), 0) } != 0 { return None; }
    let k = b[..n].iter().position(|c| *c == 0).unwrap_or(n);
    Some(String::from_utf8_lossy(&b[..k]).into_owned())
}

pub fn init() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        // macOS rejects RLIMIT_NOFILE above kern.maxfilesperproc when rlim_max is RLIM_INFINITY
        let cap = sysctl_i32(c"kern.maxfilesperproc").unwrap_or(10240).max(256) as u64;
        let mut l: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 {
            let want = 32768u64.min(cap).min(l.rlim_max);
            if l.rlim_cur < want {
                l.rlim_cur = want;
                if libc::setrlimit(libc::RLIMIT_NOFILE, &l) != 0 && l.rlim_max == libc::RLIM_INFINITY {
                    l.rlim_max = cap;
                    libc::setrlimit(libc::RLIMIT_NOFILE, &l);
                }
            }
        }
    }
    tinydroid_core::heap::on_drop(crate::cold::dropped);
    tinydroid_core::hands::greet(hand);
}
/// Threads of an app and painters: Mach port for pausing them while an unpacked page is written.
const KNOWN: usize = tinydroid_core::hands::MOST + tinydroid_core::hands::PAINTERS;
static HANDS: [(AtomicI32, AtomicU32); KNOWN] = [const { (AtomicI32::new(0), AtomicU32::new(0)) }; KNOWN];
fn hand(k: usize) {
    if k >= KNOWN || k == 0 && HANDS[0].1.load(Ordering::Relaxed) != 0 { return; }
    let t = unsafe { mach_thread_self() };
    HANDS[k].0.store(page::me(), Ordering::SeqCst);
    let old = HANDS[k].1.swap(t, Ordering::SeqCst);
    if old != 0 { unsafe { mach_port_deallocate(mach_task_self(), old); } }
}
/// Pause sibling app threads while refilling a `PROT_NONE` page so none can observe half-filled data.
pub fn quiet<R>(f: impl FnOnce() -> R) -> R {
    if HANDS[0].1.load(Ordering::Relaxed) == 0 { return f(); }
    static ONE: AtomicBool = AtomicBool::new(false);
    let mut n = 0u32;
    while ONE.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        n += 1;
        if n < 200 { std::hint::spin_loop(); } else { std::thread::yield_now(); }
    }
    let me = page::me();
    let r = tinydroid_core::hands::hush(|off| unsafe {
        let mut stopped = [0u32; KNOWN];
        for (k, h) in HANDS.iter().enumerate() {
            let (i, t) = (h.0.load(Ordering::SeqCst), h.1.load(Ordering::SeqCst));
            if t != 0 && i != me && !off(k) && thread_suspend(t) == 0 { stopped[k] = t; }
        }
        let r = f();
        for &t in stopped.iter().filter(|t| **t != 0) { thread_resume(t); }
        r
    });
    ONE.store(false, Ordering::Release);
    r
}
pub fn random(b: &mut [u8]) { unsafe { arc4random_buf(b.as_mut_ptr() as *mut _, b.len()); } }
pub fn seal(b: &[u8]) -> Option<Vec<u8>> { Some(b.to_vec()) }
pub fn unseal(b: &[u8]) -> Option<Vec<u8>> { Some(b.to_vec()) }
/// A file that nobody else can read
pub fn private(p: &str, b: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::remove_file(p);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(p)?.write_all(b)
}
/// Give the pages of mapped files back.
pub fn forget(d: &[u8]) {
    if !mem::is_file(d) { return; }
    let a = (d.as_ptr() as usize + mem::OS_PAGE - 1) & !(mem::OS_PAGE - 1);
    let e = (d.as_ptr() as usize + d.len()) & !(mem::OS_PAGE - 1);
    if e > a { unsafe { libc::madvise(a as *mut _, e - a, libc::MADV_DONTNEED); } }
}
pub fn translate() -> Result<(), &'static str> { page::catch(); code::provide(64 << 20, std::env::var("TINYDROID_JIT").map_or(false, |v| v == "less"), page::guest().0) }
/// The same for code made from Java. (Files with such code are for x86-64 only: Apple Silicon runs nothing from a file that is not signed.)
pub fn java_code() -> Result<tinydroid_core::dj::Space, &'static str> { page::catch(); code::java(64 << 20, if cfg!(target_arch = "x86_64") { 16 << 20 } else { 0 }) }
pub fn parts() -> String { String::new() }

fn rusage_v4() -> Option<libc::rusage_info_v4> {
    let mut u: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    (unsafe { libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, &mut u as *mut _ as *mut _) } == 0).then_some(u)
}
/// KiB in memory, and what of it is pages of files
pub fn resident() -> (u64, u64) {
    let Some(u) = rusage_v4() else { return (0, 0) };
    let (r, p) = (u.ri_resident_size >> 10, u.ri_phys_footprint >> 10);
    (r, r.saturating_sub(p))
}
/// What the process has for itself (Activity Monitor Memory), and pages of files; in KiB
pub fn shown() -> (u64, u64) { let (r, f) = resident(); (r.saturating_sub(f), f) }
/// Processor brand string for statistics (Apple Silicon and Intel)
#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
pub fn processor() -> String { sysctl_str(c"machdep.cpu.brand_string").unwrap_or_default() }
/// What this computer is, for the statistics: system, bytes of RAM, hardware threads, and whether it is ARM.
pub fn kind() -> (String, u64, usize, bool) {
    let ver = sysctl_str(c"kern.osproductversion").unwrap_or_default();
    let sys = if ver.is_empty() { "macOS".into() } else { format!("macOS {ver}") };
    let ram = sysctl_u64(c"hw.memsize").unwrap_or(0);
    let cpus = sysctl_i32(c"hw.logicalcpu").filter(|&n| n > 0).map_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()), |n| n as usize);
    let arm = cfg!(target_arch = "aarch64") || sysctl_i32(c"hw.optional.arm64") == Some(1);
    (sys, ram, cpus, arm)
}
/// The most that was resident at any time, in KiB
pub fn most() -> u64 {
    let mut peak = rusage_v4().map_or(0, |u| u.ri_lifetime_max_phys_footprint.max(u.ri_resident_size));
    unsafe {
        #[repr(C)]
        struct MachTaskBasicInfo { virtual_size: u64, resident_size: u64, resident_size_max: u64, user_time: [u32; 2], system_time: [u32; 2], policy: i32, suspend_count: i32 }
        let mut info: MachTaskBasicInfo = std::mem::zeroed();
        let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / 4) as u32;
        if task_info(mach_task_self(), 20 /* MACH_TASK_BASIC_INFO */, &mut info as *mut _ as *mut i32, &mut count) == 0 {
            peak = peak.max(info.resident_size_max);
        }
        // macOS ru_maxrss is in bytes
        let mut u: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut u) == 0 { peak = peak.max(u.ru_maxrss as u64); }
    }
    peak >> 10
}
/// Resident, proportional, private footprint, and file-backed estimate; in KiB
pub fn usage() -> (u64, u64, u64, u64) {
    let Some(u) = rusage_v4() else { return (0, 0, 0, 0) };
    let (r, p) = (u.ri_resident_size >> 10, u.ri_phys_footprint >> 10);
    (r, r, p, r.saturating_sub(p))
}
/// Bytes that this process has made the kernel write to a disk.
pub fn written() -> u64 { rusage_v4().map_or(0, |u| u.ri_diskio_byteswritten) }
/// Largest virtual memory regions of this process.
pub fn maps() {
    let (mut addr, mut size) = (0u64, 0u64);
    let mut v: std::collections::HashMap<String, u64> = Default::default();
    let pid = unsafe { libc::getpid() };
    let task = unsafe { mach_task_self() };
    loop {
        let mut info = [0i32; 16];
        let mut count = 9u32; // VM_REGION_BASIC_INFO_COUNT_64
        let mut obj = 0u32;
        if unsafe { mach_vm_region(task, &mut addr, &mut size, 9 /* VM_REGION_BASIC_INFO_64 */, info.as_mut_ptr(), &mut count, &mut obj) } != 0 { break; }
        let mut b = [0u8; 1024];
        let n = unsafe { proc_regionfilename(pid, addr, b.as_mut_ptr() as *mut _, b.len() as u32) };
        let name = if n > 0 { String::from_utf8_lossy(&b[..n as usize]).rsplit('/').next().unwrap_or("(anonymous)").to_string() } else { "(anonymous)".into() };
        *v.entry(name).or_default() += size >> 10;
        let Some(next) = addr.checked_add(size) else { break };
        addr = next;
    }
    let mut v: Vec<_> = v.into_iter().collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1));
    for (n, kib) in v.iter().take(18) { println!("    {:>7} KiB mapped  {n}", kib); }
}
/// What this computer calls its time zone, a line for each name, and minutes east of Greenwich in the last one (core/src/zone.rs)
pub fn zone() -> String {
    let link = std::fs::read_link("/etc/localtime").ok().and_then(|p| Some(p.to_str()?.split_once("zoneinfo/")?.1.to_string()));
    let v = [std::env::var("TZ").ok().map(|t| t.trim_start_matches(':').rsplit("zoneinfo/").next().unwrap_or("").to_string()), link, east().map(|m| format!("{m:+}"))];
    v.into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
}
fn east() -> Option<i32> { unsafe { let t = libc::time(std::ptr::null_mut()); let mut m: libc::tm = std::mem::zeroed(); if libc::localtime_r(&t, &mut m).is_null() { None } else { Some((m.tm_gmtoff / 60) as i32) } } }

/// Preferred UI languages and current locale from CoreFoundation, if available.
fn cf_languages() -> Option<(Vec<String>, String)> {
    unsafe {
        let cf = libc::dlopen(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if cf.is_null() { return None; }
        macro_rules! sym { ($n:literal, $t:ty) => { { let p = libc::dlsym(cf, $n.as_ptr()); if p.is_null() { return None; } std::mem::transmute::<*mut c_void, $t>(p) } } }
        let pref = sym!(c"CFLocaleCopyPreferredLanguages", unsafe extern "C" fn() -> *const c_void);
        let cur = sym!(c"CFLocaleCopyCurrent", unsafe extern "C" fn() -> *const c_void);
        let ident = sym!(c"CFLocaleGetIdentifier", unsafe extern "C" fn(*const c_void) -> *const c_void);
        let count = sym!(c"CFArrayGetCount", unsafe extern "C" fn(*const c_void) -> isize);
        let get = sym!(c"CFArrayGetValueAtIndex", unsafe extern "C" fn(*const c_void, isize) -> *const c_void);
        let to_c = sym!(c"CFStringGetCString", unsafe extern "C" fn(*const c_void, *mut c_char, isize, u32) -> u8);
        let release = sym!(c"CFRelease", unsafe extern "C" fn(*const c_void));
        let read = |s: *const c_void| -> Option<String> {
            let mut b = [0 as c_char; 128];
            (to_c(s, b.as_mut_ptr(), b.len() as isize, 0x0800_0100) != 0).then(|| CStr::from_ptr(b.as_ptr()).to_string_lossy().replace('_', "-"))
        };
        let mut langs = vec![];
        let arr = pref();
        if !arr.is_null() {
            for i in 0..count(arr).min(16) {
                let item = get(arr, i);
                if !item.is_null() { if let Some(s) = read(item) { langs.push(s); } }
            }
            release(arr);
        }
        let mut loc = String::new();
        let c = cur();
        if !c.is_null() {
            let id = ident(c);
            if !id.is_null() { if let Some(s) = read(id) { loc = s; } }
            release(c);
        }
        (!langs.is_empty() || !loc.is_empty()).then_some((langs, loc))
    }
}
/// The languages of this computer, the best one first
pub fn languages() -> String {
    if let Some((v, loc)) = cf_languages() {
        let s = tinydroid_core::machine::languages(&v, &loc);
        if !s.is_empty() { return s; }
    }
    let of = |v: &[&str]| v.iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).unwrap_or_default().split('.').next().unwrap().replace('_', "-");
    let main = of(&["LC_ALL", "LC_MESSAGES", "LANG"]);
    let mut v = vec![main.clone()];
    if main != "C" && !main.is_empty() { v.splice(0..0, std::env::var("LANGUAGE").unwrap_or_default().split(':').map(|l| l.replace('_', "-"))); }
    tinydroid_core::machine::languages(&v, &of(&["LC_ALL", "LC_TIME", "LANG"]))
}
pub fn hours() -> Option<bool> { None }
pub fn cpu() -> f64 { unsafe { let mut u: libc::rusage = std::mem::zeroed(); libc::getrusage(libc::RUSAGE_SELF, &mut u); (u.ru_utime.tv_sec + u.ru_stime.tv_sec) as f64 + (u.ru_utime.tv_usec + u.ru_stime.tv_usec) as f64 / 1e6 } }
pub fn spent() -> u64 { unsafe { let mut t: libc::timespec = std::mem::zeroed(); libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut t); t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64 } }
pub fn alone() -> u64 { unsafe { let mut t: libc::timespec = std::mem::zeroed(); libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t); t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64 } }
/// A whole file in memory, page by page as it is read.
pub fn map(p: &str) -> Result<&'static [u8], String> {
    let f = std::fs::File::open(p).map_err(|e| format!("{p}: {e}"))?;
    let n = f.metadata().map_err(|e| e.to_string())?.len() as usize;
    unsafe {
        let a = libc::mmap(std::ptr::null_mut(), n, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0);
        if a == libc::MAP_FAILED { return Err(format!("{p}: mmap")); }
        libc::madvise(a, n, libc::MADV_RANDOM);
        mem::note(a as usize, n);
        #[cfg(feature = "lazy")]
        mem::hide(a as usize, n);
        Ok(std::slice::from_raw_parts(a as *const u8, n))
    }
}
/// Start this program again in the same process, with other arguments.
pub fn again(args: &[String]) -> ! {
    use std::os::unix::process::CommandExt;
    crate::cold::halt();
    one::keep();
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("tinydroid"));
    let e = std::process::Command::new(exe).args(args).exec();
    panic!("exec: {e}")
}
pub fn game(_on: bool) {}
pub fn crowd() { hand(0); sock::crowd(); }
/// Keep a socket open over `again`.
pub fn inherit(s: sock::Sock) { unsafe { libc::fcntl(s, libc::F_SETFD, 0); } }
