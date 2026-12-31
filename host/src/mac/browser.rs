//! The browser for web pages (web.rs) on macOS: where it is, how it starts, and the pipes to it.
use std::os::fd::RawFd;
use std::process::{Child, Command, Stdio};

const NAMES: &[&str] = &["google-chrome", "chromium", "microsoft-edge", "brave-browser", "brave"];
const PLACES: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    "/Applications/Vivaldi.app/Contents/MacOS/Vivaldi",
    "/Applications/Arc.app/Contents/MacOS/Arc",
];
pub const OFF: &str = "";
pub fn more(_: &mut Vec<String>) {}
fn there(p: &str) -> bool { std::fs::metadata(p).is_ok_and(|m| { use std::os::unix::fs::PermissionsExt; m.is_file() && m.permissions().mode() & 0o111 != 0 }) }

/// The browser of this computer; whoever knows better says so in TINYDROID_BROWSER, and an empty one there means none.
pub fn find() -> Option<String> {
    if let Ok(b) = std::env::var("TINYDROID_BROWSER") { return Some(b).filter(|b| !b.is_empty()); }
    if let Some(p) = PLACES.iter().find(|p| there(p)) { return Some((*p).to_string()); }
    if let Ok(home) = std::env::var("HOME") {
        for p in PLACES {
            let u = format!("{home}{p}");
            if there(&u) { return Some(u); }
        }
    }
    let path = std::env::var("PATH").unwrap_or_default();
    for n in NAMES { for d in path.split(':').filter(|d| !d.is_empty()) { let p = format!("{d}/{n}"); if there(&p) { return Some(p); } } }
    None
}

fn pipe_cloexec() -> Result<[RawFd; 2], String> {
    let mut f = [0; 2];
    unsafe {
        if libc::pipe(f.as_mut_ptr()) != 0 { return Err(std::io::Error::last_os_error().to_string()); }
        for fd in f { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC); }
    }
    Ok(f)
}

pub struct Proc { child: Child, r: RawFd, w: RawFd }
impl Proc {
    pub fn start(exe: &str, args: &[String]) -> Result<Proc, String> {
        use std::os::unix::process::CommandExt;
        let a = pipe_cloexec()?;
        let b = match pipe_cloexec() { Ok(b) => b, Err(e) => { unsafe { libc::close(a[0]); libc::close(a[1]); } return Err(e); } };
        let mut c = Command::new(exe);
        c.args(args).stdin(Stdio::null()).stdout(Stdio::null());
        if std::env::var("TINYDROID_WEB_LOG").is_err() { c.stderr(Stdio::null()); }
        let (r, w) = (a[0], b[1]);
        unsafe {
            c.pre_exec(move || {
                let (r, w) = (libc::fcntl(r, libc::F_DUPFD, 10), libc::fcntl(w, libc::F_DUPFD, 10));
                if r < 0 || w < 0 || libc::dup2(r, 3) < 0 || libc::dup2(w, 4) < 0 { return Err(std::io::Error::last_os_error()); }
                libc::close(r);
                libc::close(w);
                Ok(())
            });
        }
        let child = c.spawn();
        unsafe { libc::close(a[0]); libc::close(b[1]); }
        let child = match child { Ok(c) => c, Err(e) => { unsafe { libc::close(a[1]); libc::close(b[0]); } return Err(format!("{exe}: {e}")); } };
        unsafe {
            for f in [a[1], b[0]] {
                let fl = libc::fcntl(f, libc::F_GETFL);
                if fl >= 0 { libc::fcntl(f, libc::F_SETFL, fl | libc::O_NONBLOCK); }
            }
        }
        super::sock::watch(a[1]);
        super::sock::watch(b[0]);
        Ok(Proc { child, r: b[0], w: a[1] })
    }
    pub fn id(&self) -> u32 { self.child.id() }
    pub fn write(&mut self, b: &[u8]) -> usize { if self.w < 0 { return 0; } crate::cold::look(b.as_ptr() as usize, b.len()); unsafe { libc::write(self.w, b.as_ptr() as *const _, b.len()) }.max(0) as usize }
    pub fn read(&mut self, to: &mut Vec<u8>, most: usize) -> bool {
        if self.r < 0 { return false; }
        let mut b = [0u8; 65536];
        loop {
            let n = unsafe { libc::read(self.r, b.as_mut_ptr() as *mut _, b.len()) };
            if n <= 0 { return n != 0; }
            to.extend_from_slice(&b[..n as usize]);
            if to.len() > most { return true; }
        }
    }
    pub fn hang_up(&mut self) { for f in [&mut self.r, &mut self.w] { if *f >= 0 { unsafe { libc::close(*f); } *f = -1; } } }
    pub fn finish(&mut self, ms: u32) {
        for _ in 0..ms / 5 { if !matches!(self.child.try_wait(), Ok(None)) { return; } std::thread::sleep(std::time::Duration::from_millis(5)); }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Drop for Proc { fn drop(&mut self) { self.hang_up(); } }

/// Memory of this process and its children that nobody else uses, in KiB
pub fn kb(pid: u32) -> u64 {
    let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if n <= 0 { return 0; }
    let mut pids = vec![0i32; n as usize + 64];
    let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut _, (pids.len() * 4) as i32) };
    if got <= 0 { return 0; }
    pids.truncate(got as usize);
    let sz = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let mut all: Vec<(u32, u32)> = vec![];
    for p in pids {
        if p <= 0 { continue; }
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        if unsafe { libc::proc_pidinfo(p, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut _, sz) } >= sz {
            all.push((info.pbi_pid, info.pbi_ppid));
        }
    }
    let mut mine = vec![pid];
    let mut i = 0;
    while i < mine.len() {
        let p = mine[i];
        for &(c, parent) in &all { if parent == p && !mine.contains(&c) { mine.push(c); } }
        i += 1;
    }
    mine.into_iter().map(|p| {
        let mut u: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        if unsafe { libc::proc_pid_rusage(p as i32, libc::RUSAGE_INFO_V4, &mut u as *mut _ as *mut _) } == 0 { u.ri_phys_footprint >> 10 } else { 0 }
    }).sum()
}
