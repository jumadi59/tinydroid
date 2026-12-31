//! The claim of the device (crate::one) on macOS: an exclusive flock on a read-only system file on the
//! SIP/SSV root volume. Every process on the computer sees the same vnode, nobody can delete or replace
//! it, and XNU releases the lock as soon as the process ends, however it ends. Over `again()` (exec) the
//! descriptor is inherited and verified by testing a fresh open file description against it.
use super::sock;
use crate::one::Claim;
use std::ffi::CStr;
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::*;
use std::sync::Mutex;

/// The same for ever: a version that looks elsewhere would run beside this one
const NODE: &str = "/System/Library/CoreServices/SystemVersion.plist";
const NODE_C: &CStr = c"/System/Library/CoreServices/SystemVersion.plist";
const PROC_PIDFDVNODEPATHINFO: i32 = 2;

static HELD: Mutex<Vec<i32>> = Mutex::new(Vec::new());
fn last() -> i32 { std::io::Error::last_os_error().raw_os_error().unwrap_or(5) }
fn open() -> i32 { unsafe { libc::open(NODE_C.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) } }
fn lock(s: i32) -> i32 { if unsafe { libc::flock(s, libc::LOCK_EX | libc::LOCK_NB) == 0 } { 0 } else { last() } }

/// (st_dev, st_ino) of the system file, only if it is a regular file.
fn which(p: &str) -> Option<(u64, u64)> {
    let m = std::fs::metadata(p).ok()?;
    m.is_file().then(|| (m.dev(), m.ino()))
}
fn of_fd(fd: i32) -> Option<(u64, u64)> {
    let mut s: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut s) } != 0 || s.st_mode & libc::S_IFMT != libc::S_IFREG { return None; }
    Some((s.st_dev as u64, s.st_ino))
}
fn path_of(fd: i32) -> Option<String> {
    let mut b = [0u8; libc::PATH_MAX as usize];
    if unsafe { libc::fcntl(fd, libc::F_GETPATH, b.as_mut_ptr()) } != 0 { return None; }
    let n = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf8(b[..n].to_vec()).ok()
}
fn cstr_trim(b: &[libc::c_char]) -> String {
    let u: Vec<u8> = b.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&u).into_owned()
}
/// Is the mount that holds `NODE` the computer's own read-only root volume?
fn trusted_mount(mnton: &str, fstype: &str, flags: u32, path: &str) -> bool {
    flags & (libc::MNT_RDONLY as u32) != 0 && mnton == "/" && matches!(fstype, "apfs" | "hfs") && path == NODE
}
fn common(fd: i32) -> bool {
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut s) } != 0 { return false; }
    let Some(path) = path_of(fd) else { return false };
    trusted_mount(&cstr_trim(&s.f_mntonname), &cstr_trim(&s.f_fstypename), s.f_flags, &path)
}

#[repr(C)]
struct ProcFileInfo { fi_openflags: u32, fi_status: u32, fi_offset: libc::off_t, fi_type: i32, fi_guardflags: u32 }
#[repr(C)]
struct VnodeFdInfoWithPath { pfi: ProcFileInfo, pvip: libc::vnode_info_path }

fn pid_fds(pid: i32) -> Vec<libc::proc_fdinfo> {
    let sz = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if sz <= 0 { return vec![]; }
    let one = std::mem::size_of::<libc::proc_fdinfo>();
    let n = sz as usize / one + 16;
    let mut v: Vec<libc::proc_fdinfo> = vec![unsafe { std::mem::zeroed() }; n];
    let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, v.as_mut_ptr() as *mut _, (n * one) as i32) };
    if got <= 0 { return vec![]; }
    v.truncate(got as usize / one);
    v
}
fn holds_node(pid: i32, node: (u64, u64)) -> bool {
    let sz = std::mem::size_of::<VnodeFdInfoWithPath>() as i32;
    for f in pid_fds(pid) {
        if f.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 { continue; }
        let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::proc_pidfdinfo(pid, f.proc_fd, PROC_PIDFDVNODEPATHINFO, &mut info as *mut _ as *mut _, sz) };
        if r >= sz && info.pvip.vip_vi.vi_stat.vst_dev as u64 == node.0 && info.pvip.vip_vi.vi_stat.vst_ino == node.1 { return true; }
    }
    false
}
/// Inherited open descriptors in this process that already refer to `NODE`.
fn inherited(node: (u64, u64)) -> Vec<i32> {
    let me = std::process::id() as i32;
    pid_fds(me).into_iter().filter(|f| f.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32 && of_fd(f.proc_fd) == Some(node) && common(f.proc_fd)).map(|f| f.proc_fd).collect()
}

pub fn claim() -> Claim {
    let Some(here) = which(NODE) else { return Claim::Unknown(format!("{NODE} is missing.")); };
    let mut held = HELD.lock().unwrap();
    // Look for descriptors carried over `again()` (exec). A fresh open file description tests whether one of them actually holds LOCK_EX.
    let cand = inherited(here);
    if !cand.is_empty() {
        for &s in &cand {
            sock::alone(s);
            if lock(s) == libc::EWOULDBLOCK { return Claim::Taken; }
        }
        // Only an already-locked descriptor proves this process is the heir from `again()`
        let probe = open();
        let heir = if probe >= 0 {
            let e = lock(probe);
            sock::close(probe);
            e == libc::EWOULDBLOCK
        } else { false };
        if heir {
            *held = cand;
            return Claim::Heir;
        }
        for s in cand { sock::close(s); }
    }
    let s = open();
    let e = if s < 0 { last() } else { lock(s) };
    if e != 0 {
        if s >= 0 { sock::close(s); }
        return if e == libc::EWOULDBLOCK { Claim::Taken } else { Claim::Unknown(format!("{NODE}: {}", std::io::Error::from_raw_os_error(e))) };
    }
    if of_fd(s) != Some(here) || !common(s) {
        sock::close(s);
        return Claim::Unknown(format!("{NODE} is not that of the computer here."));
    }
    held.clear();
    held.push(s);
    Claim::New
}
/// This process is about to replace itself (`exec`), and keeps its lock descriptor.
pub fn keep() {
    let Some(here) = which(NODE) else { return };
    for &s in HELD.lock().unwrap().iter() {
        if of_fd(s) == Some(here) && common(s) { super::inherit(s); }
    }
}
/// Is the lock still held on the same immutable system file?
pub fn look() -> bool {
    static LOST: AtomicBool = AtomicBool::new(false);
    let here = which(NODE);
    let mine: Vec<i32> = HELD.lock().unwrap().iter().copied().filter(|&s| of_fd(s) == here && common(s)).collect();
    let there = !mine.is_empty() && mine.iter().all(|&s| lock(s) == 0);
    there || !LOST.swap(true, Ordering::Relaxed) && matches!(claim(), Claim::New | Claim::Heir)
}
/// The process that holds the lock, if visible under this user.
pub fn whose() -> Option<i32> {
    let node = which(NODE)?;
    let me = std::process::id() as i32;
    let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if n <= 0 { return None; }
    let mut pids = vec![0i32; n as usize + 64];
    let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut _, (pids.len() * 4) as i32) };
    if got <= 0 { return None; }
    pids.truncate(got as usize);
    pids.into_iter().find(|&p| p > 0 && p != me && holds_node(p, node))
}
fn exe_of(pid: i32) -> Option<(u64, u64)> {
    let mut b = [0u8; 4096];
    let n = unsafe { libc::proc_pidpath(pid, b.as_mut_ptr() as *mut _, b.len() as u32) };
    if n <= 0 { return None; }
    let p = std::str::from_utf8(&b[..n as usize]).ok()?;
    let m = std::fs::metadata(p).ok()?;
    Some((m.dev(), m.ino()))
}
fn parent_of(pid: i32) -> Option<i32> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let sz = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let r = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut _, sz) };
    (r >= sz && info.pbi_ppid > 0 && info.pbi_ppid as i32 != pid).then_some(info.pbi_ppid as i32)
}
/// Has the running device started this `--program` process with this same binary?
pub fn child() -> bool {
    let Some(node) = which(NODE) else { return false };
    let s = open();
    if s < 0 { return false; }
    let taken = lock(s) == libc::EWOULDBLOCK;
    sock::close(s);
    if !taken { return false; }
    let Some(me) = std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok()).map(|m| (m.dev(), m.ino())) else { return false };
    let up: Vec<i32> = std::iter::successors(Some(std::os::unix::process::parent_id() as i32), |&p| parent_of(p)).take_while(|&p| exe_of(p) == Some(me)).collect();
    !up.is_empty() && up.iter().any(|&p| holds_node(p, node))
}

#[cfg(test)]
mod tests {
    use super::{trusted_mount, NODE};
    #[test]
    fn system_volume_mount_check() {
        let ro = libc::MNT_RDONLY as u32;
        assert!(trusted_mount("/", "apfs", ro, NODE));
        assert!(trusted_mount("/", "hfs", ro, NODE));
        assert!(!trusted_mount("/", "apfs", 0, NODE));
        assert!(!trusted_mount("/System/Volumes/Data", "apfs", ro, NODE));
        assert!(!trusted_mount("/", "tmpfs", ro, NODE));
        assert!(!trusted_mount("/", "apfs", ro, "/tmp/SystemVersion.plist"));
    }
}
