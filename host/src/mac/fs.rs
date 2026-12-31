//! Real directories behind the guest's paths on macOS. /system and /apex are read-only.
use super::mem::{self, OS_PAGE};
use super::sock::{errno, last};
use crate::{ahead, disk};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::sync::atomic::Ordering::Relaxed;
use tinydroid_core::vfs::*;

fn e(x: std::io::Error) -> i32 { errno(x.raw_os_error().unwrap_or(5)) }
fn set_errno(e: i32) { unsafe { *libc::__error() = e; } }
fn linux_open_flags(flags: i32) -> i32 {
    let mut f = (flags & 3) | libc::O_CLOEXEC;
    if flags & O_CREAT != 0 { f |= libc::O_CREAT; }
    if flags & O_EXCL != 0 { f |= libc::O_EXCL; }
    if flags & O_TRUNC != 0 { f |= libc::O_TRUNC; }
    f
}
fn plain(p: *const u8, w: [u32; 3]) -> ahead::Got {
    let fd = unsafe { libc::open(p as *const libc::c_char, w[0] as i32, w[1] as libc::c_uint) };
    if fd < 0 { Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(5) as u32) } else { Ok(fd as isize) }
}
pub fn shut(h: isize) { unsafe { libc::close(h as i32); } }
pub fn reclaim(deep: bool, most: u64) -> (usize, usize, bool) { mem::reclaim(deep, most) }
#[cfg(feature = "lazy")]
pub static WATCH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn names(p: &str) -> Result<Vec<String>, i32> {
    let c = CString::new(p).map_err(|_| EINVAL)?;
    let d = unsafe { libc::opendir(c.as_ptr()) };
    if d.is_null() { return Err(last()); }
    let mut v = vec![];
    loop {
        let e = unsafe { libc::readdir(d) };
        if e.is_null() { break; }
        let name = unsafe { CStr::from_ptr((*e).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." { v.push(String::from_utf8_lossy(name).into_owned()); }
    }
    unsafe { libc::closedir(d); }
    Ok(v)
}

fn within(pc: &str, r: &str) -> (String, bool) {
    let p = format!("{pc}{r}");
    let mut q = std::path::Path::new(&p);
    let real = loop { match std::fs::canonicalize(q) { Ok(x) => break x, Err(_) if std::fs::symlink_metadata(q).map_or(false, |m| m.file_type().is_symlink()) => break "/".into(), Err(_) => match q.parent() { Some(x) => q = x, None => break "/".into() } } };
    if real.starts_with(pc) { (p, !r.is_empty()) } else { (format!("{pc}/.outside/."), false) }
}
const PC: &str = "/storage/emulated/0/Computer";
const LATER: u64 = 10_000_000_000;
struct F { fd: i32, name: String }

pub struct HostFs {
    pub sys: String, pub data: String, extra: HashMap<String, String>, lent: bool, pc: Option<String>,
    fds: Vec<Option<F>>, later: BTreeMap<u64, (i32, u64)>,
}
impl HostFs {
    pub fn share(&mut self, host: &str) -> Result<(), String> {
        let p = std::fs::canonicalize(host).map_err(|e| format!("{host}: {e}"))?;
        if !p.is_dir() { return Err(format!("{host} is not a folder")); }
        self.pc = Some(p.to_string_lossy().trim_end_matches('/').to_string());
        Ok(())
    }
    pub fn new(sys: &str, data: &str) -> HostFs {
        for d in ["data/data", "data/app", "data/local/tmp", "data/misc", "data/user/0", "data/user_de/0", "data/system", "sdcard", "storage/emulated/0/Android/obb", "storage/emulated/0/Android/data", "mnt"] { let _ = std::fs::create_dir_all(format!("{data}/{d}")); }
        crate::folders(data);
        HostFs { sys: sys.into(), data: data.into(), extra: HashMap::new(), lent: false, pc: None, fds: vec![], later: BTreeMap::new() }
    }
    fn there(&self, p: &str) -> bool { std::fs::metadata(self.real(p).0).is_ok() }
    fn letters(&mut self, path: &str, all: bool) {
        if self.lent || !path.starts_with("/system/fonts") || !all && self.there(path) { return; }
        self.lent = true;
        for (n, h) in crate::fonts::lent() { if !self.there(&n) { self.bind(&n, &h); } }
    }
    pub fn bind(&mut self, guest: &str, host: &str) { self.extra.insert(guest.into(), host.into()); }
    fn real(&self, p: &str) -> (String, bool) {
        let p = norm(p);
        if crate::vault::ours(&p) { return (format!("{}/.none/.", self.data), false); }
        if let Some(h) = lent(&self.extra, &p) { return (h, false); }
        if p == "/system" || p.starts_with("/system/") || p == "/apex" || p.starts_with("/apex/") || p.starts_with("/vendor") || p.starts_with("/product") {
            let mut p = p;
            for _ in 0..4 { match std::fs::read_link(format!("{}{}", self.sys, p)) { Ok(t) if t.is_absolute() => p = t.to_string_lossy().into_owned(), Ok(t) => { let d = p.rsplit_once('/').map_or("", |x| x.0).to_string(); p = norm(&format!("{d}/{}", t.to_string_lossy())); } Err(_) => break } }
            return (format!("{}{}", self.sys, p), false);
        }
        let p = if let Some(r) = p.strip_prefix("/sdcard") { format!("/storage/emulated/0{r}") } else { p };
        if let (Some(pc), Some(r)) = (&self.pc, p.strip_prefix(PC)) { if r.is_empty() || r.starts_with('/') { return within(pc, r); } }
        (format!("{}{}", self.data, p), true)
    }
    fn st(m: &std::fs::Metadata) -> Stat { Stat { mode: m.permissions().mode(), size: m.len(), mtime: m.mtime() * 1000 + m.mtime_nsec() / 1_000_000, ino: m.ino(), nlink: m.nlink() as u32 } }
    fn fd(&self, h: u32) -> Result<i32, i32> { self.fds.get(h as usize).and_then(|f| f.as_ref()).map(|f| f.fd).ok_or(EBADF) }
}
fn most(p: &str) -> u32 { if p.starts_with("/data/user") { 0o700 } else { 0o777 } }
fn lent(m: &HashMap<String, String>, p: &str) -> Option<String> {
    if m.is_empty() { return None; }
    let q = p.strip_prefix("/sdcard").map(|r| format!("/storage/emulated/0{r}"));
    let p = q.as_deref().unwrap_or(p);
    m.get(p).cloned().or_else(|| m.iter().find_map(|(k, h)| p.strip_prefix(k.as_str()).filter(|r| r.starts_with('/')).map(|r| format!("{h}{r}"))))
}

impl Fs for HostFs {
    fn open(&mut self, path: &str, flags: i32, mode: u32) -> Result<u32, i32> {
        self.letters(path, false);
        let (p, w) = self.real(path);
        if !w && flags & 3 != 0 { return Err(EROFS); }
        let there = std::fs::metadata(&p);
        if there.as_ref().is_ok_and(|m| m.is_dir()) { return Err(EISDIR); }
        if flags & 3 != 0 && there.as_ref().is_ok_and(|m| m.permissions().readonly()) { return Err(EACCES); }
        let f = linux_open_flags(flags);
        let (q, k) = (CString::new(p.clone()).map_err(|_| EINVAL)?, ahead::key(p.as_bytes()));
        let fd = match ahead::open(k, q.as_bytes_with_nul(), [f as u32, (mode | 0o600) & most(path), 0], there.is_err() && flags & O_CREAT == 0, plain) {
            Ok(fd) => fd as i32,
            Err(ahead::LATER) => return Err(SOON),
            Err(e) => { set_errno(e as i32); -1 }
        };
        if fd >= 0 { ahead::note(k, flags & (3 | O_CREAT) != 0); }
        if std::env::var("TINYDROID_FILES").is_ok() { println!("file {} {path} {}", if fd < 0 { "none" } else { "open" }, std::fs::metadata(&p).map_or(0, |m| m.len())); }
        if fd < 0 { return Err(last()); }
        let i = self.fds.iter().position(|x| x.is_none()).unwrap_or_else(|| { self.fds.push(None); self.fds.len() - 1 });
        let name = norm(path);
        let name = if let Some(r) = name.strip_prefix("/sdcard") { format!("/storage/emulated/0{r}") } else { name };
        self.fds[i] = Some(F { fd, name });
        Ok(i as u32)
    }
    fn close(&mut self, h: u32) { if let Ok(fd) = self.fd(h) { unsafe { libc::close(fd); } self.fds[h as usize] = None; } }
    fn read(&mut self, h: u32, off: u64, b: &mut [u8]) -> Result<usize, i32> {
        crate::cold::touch(b.as_ptr() as usize, b.len());
        let n = unsafe { libc::pread(self.fd(h)?, b.as_mut_ptr() as _, b.len(), off as i64) };
        if n < 0 { Err(last()) } else { Ok(n as usize) }
    }
    fn write(&mut self, h: u32, off: u64, b: &[u8]) -> Result<usize, i32> {
        let fd = self.fd(h)?;
        let mut at = 0;
        while at < b.len() {
            let part = (b.len() - at).min(crate::cold::PART);
            crate::cold::look(b[at..].as_ptr() as usize, part);
            let n = unsafe { libc::pwrite(fd, b.as_ptr().add(at) as _, part, (off + at as u64) as i64) };
            if n < 0 { return if at > 0 { Ok(at) } else { Err(last()) }; }
            at += n as usize;
            if (n as usize) < part { break; }
        }
        let f = self.fds[h as usize].as_ref().unwrap();
        disk::wrote(&f.name, at, false);
        Ok(at)
    }
    fn fsync(&mut self, h: u32) {
        let Some(Some(f)) = self.fds.get(h as usize) else { return };
        if disk::safe() { unsafe { libc::fcntl(f.fd, libc::F_FULLFSYNC); } return; }
        let mut s: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(f.fd, &mut s) } != 0 { return; }
        if let std::collections::btree_map::Entry::Vacant(v) = self.later.entry(s.st_ino) {
            let d = unsafe { libc::fcntl(f.fd, libc::F_DUPFD_CLOEXEC, 0) };
            if d >= 0 { v.insert((d, 0)); }
        }
        if self.later.len() > 64 { self.sync(); }
    }
    fn patience(&mut self, who: u32) { ahead::WHO.store(who, Relaxed); }
    fn gone(&mut self, who: u32) { ahead::gone(who); }
    fn hasty(&mut self) { ahead::WHO.store(ahead::NOBODY, Relaxed); }
    fn errand(&mut self) -> Option<Box<dyn FnOnce() + Send>> { ahead::errand() }
    fn soon(&self) -> u64 { if ahead::waits() { ahead::LOOK } else { u64::MAX } }
    fn turn(&mut self, now: u64) {
        ahead::sweep();
        if self.later.is_empty() { return; }
        self.later.retain(|_, x| {
            if x.1 == 0 { x.1 = now + LATER; }
            if now < x.1 { return true; }
            unsafe { libc::fsync(x.0); libc::close(x.0); }
            false
        });
    }
    fn fstat(&mut self, h: u32) -> Result<Stat, i32> {
        let mut s: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(self.fd(h)?, &mut s) } < 0 { return Err(last()); }
        Ok(Stat { mode: s.st_mode as u32, size: s.st_size as u64, mtime: s.st_mtime * 1000 + s.st_mtime_nsec / 1_000_000, ino: s.st_ino, nlink: s.st_nlink as u32 })
    }
    fn stat(&mut self, path: &str, follow: bool) -> Result<Stat, i32> { self.letters(path, false); let p = self.real(path).0; (if follow { std::fs::metadata(p) } else { std::fs::symlink_metadata(p) }).map(|m| Self::st(&m)).map_err(e) }
    fn truncate(&mut self, h: u32, len: u64) -> Result<(), i32> { if unsafe { libc::ftruncate(self.fd(h)?, len as i64) } < 0 { Err(last()) } else { Ok(()) } }
    fn sync(&mut self) { for (_, (d, _)) in std::mem::take(&mut self.later) { unsafe { libc::fsync(d); libc::close(d); } } }
    fn list(&mut self, path: &str) -> Result<Vec<String>, i32> {
        self.letters(path, true);
        let mut v = names(&self.real(path).0)?;
        if crate::vault::above(path) { v.retain(|n| !crate::vault::ours(&format!("{}/{n}", norm(path)))); }
        let pre = format!("{}/", norm(path));
        v.extend(self.extra.keys().filter_map(|k| k.strip_prefix(&pre)).filter(|k| !k.contains('/')).map(|k| k.to_string()));
        if self.pc.is_some() && matches!(pre.as_str(), "/sdcard/" | "/storage/emulated/0/") { v.push("Computer".into()); }
        v.sort(); v.dedup();
        Ok(v)
    }
    fn mkdir(&mut self, path: &str) -> Result<(), i32> { let (p, w) = self.real(path); if !w { return Err(EROFS); } std::fs::DirBuilder::new().mode(most(path)).create(p).map_err(e) }
    fn remove(&mut self, path: &str, dir: Option<bool>) -> Result<(), i32> {
        let (p, w) = self.real(path);
        if !w { return Err(EROFS); }
        let m = std::fs::symlink_metadata(&p).map_err(e)?;
        let is = m.is_dir();
        ahead::note(ahead::key(p.as_bytes()), true);
        if !is && m.nlink() == 1 { if let Some((d, _)) = self.later.remove(&m.ino()) { unsafe { libc::close(d); } } }
        if is { if dir == Some(false) { return Err(EISDIR); } std::fs::remove_dir(p).map_err(e) } else { if dir == Some(true) { return Err(ENOTDIR); } std::fs::remove_file(p).map_err(e) }
    }
    fn rename(&mut self, a: &str, b: &str) -> Result<(), i32> {
        if crate::vault::above(a) { return Err(16); }
        let (a, w) = self.real(a); let (b, x) = self.real(b);
        if !w || !x { return Err(EROFS); }
        if a == b { return std::fs::symlink_metadata(&a).map(|_| ()).map_err(e); }
        if std::path::Path::new(&a).is_dir() { ahead::forget(); } else { for p in [&a, &b] { ahead::note(ahead::key(p.as_bytes()), true); } }
        std::fs::rename(&a, &b).map_err(e)
    }
    fn set_mtime(&mut self, p: &str, ms: i64) -> Result<(), i32> { let f = std::fs::File::open(self.real(p).0).map_err(e)?; f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms.max(0) as u64)).map_err(e) }
    fn set_mode(&mut self, p: &str, mode: u32) -> Result<(), i32> {
        let (p, w) = self.real(p);
        if !w { return Err(EROFS); }
        let m = std::fs::metadata(&p).map_err(e)?;
        let mode = mode & 0o755 | if m.is_dir() { 0o700 } else { 0 };
        if m.mode() & 0o777 == mode { Ok(()) } else { std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).map_err(e) }
    }
    fn readlink(&mut self, p: &str) -> Result<String, i32> { std::fs::read_link(self.real(p).0).map(|p| p.to_string_lossy().into_owned()).map_err(e) }
    fn map(&mut self, h: u32, off: u64, len: usize, write: bool, shared: bool) -> Result<*mut u8, i32> {
        let fd = self.fd(h)?;
        let pg = off & (OS_PAGE as u64 - 1);
        let sh = shared && (write || unsafe { libc::fcntl(fd, libc::F_GETFL) } & 3 != 0);
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len + pg as usize, libc::PROT_READ | if write { libc::PROT_WRITE } else { 0 }, if sh { libc::MAP_SHARED } else { libc::MAP_PRIVATE }, fd, (off - pg) as i64) };
        if p == libc::MAP_FAILED { return Err(last()); }
        if !write && !sh { mem::note(p as usize, len + pg as usize); }
        unsafe { libc::madvise(p, len + pg as usize, libc::MADV_RANDOM); }
        #[cfg(feature = "lazy")]
        if !write && !sh && len > 65536 { mem::hide(p as usize, len + pg as usize); }
        unsafe { Ok((p as *mut u8).add(pg as usize)) }
    }
    fn unmap(&mut self, p: *mut u8, len: usize) {
        let a = p as usize & !(OS_PAGE - 1);
        let n = len + (p as usize - a);
        mem::unnote(a, n);
        unsafe { libc::munmap(a as *mut _, n); }
    }
    fn mmap(&mut self, a: u64, n: usize, prot: i32, flags: i32, h: Option<u32>, off: u64) -> Result<u64, i32> {
        let fd = match h { Some(h) => Some(self.fd(h)?), None => None };
        mem::mmap(a, n, prot, flags, fd, off)
    }
    fn munmap(&mut self, a: u64, n: usize) { mem::munmap(a, n) }
    fn mprotect(&mut self, a: u64, n: usize, p: i32) { mem::mprotect(a, n, p) }
    fn mremap(&mut self, a: u64, o: usize, n: usize, f: i32) -> Result<u64, i32> { mem::mremap(a, o, n, f) }
    fn madvise(&mut self, a: u64, n: usize, k: i32) { mem::madvise(a, n, k) }
    fn zero(&mut self, a: u64, n: usize) -> bool { mem::zero(a, n) }
    fn forget(&mut self, d: &'static [u8]) { super::forget(d) }
    fn reclaim(&mut self, deep: bool, most: u64) -> (usize, usize, bool) { reclaim(deep, most) }
    fn scan(&mut self, on: bool) { crate::cold::scan(on) }
    fn look(&mut self, on: bool) { crate::cold::peek(on) }
    fn back(&mut self, most: u64) -> bool { crate::cold::back(most) }
    fn wake(&mut self, now: u64) { crate::cold::wake(now) }
    fn go_on(&mut self, now: u64) { crate::cold::go_on(now) }
    fn squeeze(&mut self, most: u64) -> u64 { crate::cold::squeeze(most) }
    fn cool(&mut self, now: u64, round: u64, java: usize, rest: bool, most: u64) { if round == 0 { crate::cold::relax() } else if round == u64::MAX { crate::cold::frames() } else { crate::cold::step(now, round, java, rest, most) } }
    fn mapped(&mut self, a: u64, n: usize) -> bool { mem::mapped(a, n) }
    fn space(&self) -> (u64, u64) {
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if CString::new(self.data.as_str()).map_or(true, |p| unsafe { libc::statvfs(p.as_ptr(), &mut s) } != 0) { return (6 << 30, 16 << 30); }
        ((s.f_bavail as u64 * s.f_frsize as u64).min(64 << 30), (s.f_blocks as u64 * s.f_frsize as u64).min(128 << 30))
    }
}
