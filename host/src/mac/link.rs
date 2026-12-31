//! Browser return links on macOS. Scheme registration requires a macOS .app bundle (LaunchServices);
//! the Unix domain socket IPC already lets `--link` hand an address to the running device.
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Mutex;

static DOOR: Mutex<Option<(UnixListener, String)>> = Mutex::new(None);
static INBOX: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// Queue a URL received directly by this process via macOS Apple Event (`GURL`).
pub fn push(u: String) { INBOX.lock().unwrap().push_back(u); }
/// Short socket path in the user's temporary folder (macOS sun_path is 104 bytes).
fn place(data: &str) -> String {
    let full = std::fs::canonicalize(data).unwrap_or_else(|_| std::path::PathBuf::from(data));
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in full.to_string_lossy().as_bytes() { h = (h ^ *b as u64).wrapping_mul(0x100_0000_01b3); }
    std::env::temp_dir().join(format!("tinydroid-link-{h:016x}.s")).to_string_lossy().into_owned()
}
pub fn claim(_names: &[String], _start: &[String]) -> Vec<String> { vec![] }
pub fn release(_names: &[String]) {
    if let Some((_, p)) = DOOR.lock().unwrap().take() { let _ = std::fs::remove_file(p); }
}
pub fn listen(data: &str) {
    let mut d = DOOR.lock().unwrap();
    if d.is_some() { return; }
    let p = place(data);
    let _ = std::fs::remove_file(&p);
    let old = unsafe { libc::umask(0o177) };
    let l = UnixListener::bind(&p).ok();
    unsafe { libc::umask(old); }
    if let Some(l) = l { let _ = l.set_nonblocking(true); *d = Some((l, p)); }
}
pub fn come() -> Option<String> {
    if let Some(u) = INBOX.lock().unwrap().pop_front() { return Some(u); }
    let d = DOOR.lock().unwrap();
    let (mut s, _) = d.as_ref()?.0.accept().ok()?;
    let _ = (s.set_nonblocking(false), s.set_read_timeout(Some(std::time::Duration::from_millis(300))));
    let mut b = vec![];
    let _ = (&mut s).take(9000).read_to_end(&mut b);
    let _ = s.write_all(b"ok");
    String::from_utf8(b).ok()
}
pub fn send(data: &str, u: &str) -> bool {
    let Ok(mut s) = UnixStream::connect(place(data)) else { return false };
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let mut b = [0u8; 2];
    s.write_all(u.as_bytes()).and_then(|_| s.shutdown(std::net::Shutdown::Write)).and_then(|_| s.read_exact(&mut b)).is_ok()
}
