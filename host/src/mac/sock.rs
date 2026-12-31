//! Sockets and event waiting on macOS (kqueue). Nothing blocks; errors are Linux error numbers.
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

pub type Sock = RawFd;
type Addr = ([u8; 4], u16);

/// Translate a Darwin errno into the Linux errno that the guest and core expect.
pub fn errno(e: i32) -> i32 {
    match e {
        0..=34 => e,
        35 => 11,  // EAGAIN / EWOULDBLOCK
        36 => 115, // EINPROGRESS
        37 => 114, // EALREADY
        38 => 88,  // ENOTSOCK
        39 => 89,  // EDESTADDRREQ
        40 => 90,  // EMSGSIZE
        41 => 91,  // EPROTOTYPE
        42 => 92,  // ENOPROTOOPT
        43 => 93,  // EPROTONOSUPPORT
        44 => 94,  // ESOCKTNOSUPPORT
        45 | 102 => 95, // ENOTSUP / EOPNOTSUPP
        46 => 96,  // EPFNOSUPPORT
        47 => 97,  // EAFNOSUPPORT
        48 => 98,  // EADDRINUSE
        49 => 99,  // EADDRNOTAVAIL
        50 => 100, // ENETDOWN
        51 => 101, // ENETUNREACH
        52 => 102, // ENETRESET
        53 => 103, // ECONNABORTED
        54 => 104, // ECONNRESET
        55 => 105, // ENOBUFS
        56 => 106, // EISCONN
        57 => 107, // ENOTCONN
        58 => 108, // ESHUTDOWN
        60 => 110, // ETIMEDOUT
        61 => 111, // ECONNREFUSED
        62 => 40,  // ELOOP
        63 => 36,  // ENAMETOOLONG
        64 => 112, // EHOSTDOWN
        65 => 113, // EHOSTUNREACH
        66 => 39,  // ENOTEMPTY
        69 => 122, // EDQUOT
        70 => 116, // ESTALE
        77 => 37,  // ENOLCK
        78 => 38,  // ENOSYS
        84 => 75,  // EOVERFLOW
        89 => 125, // ECANCELED
        92 => 84,  // EILSEQ
        96 => 61,  // ENODATA
        100 => 71, // EPROTO
        _ => 5,
    }
}
pub fn last() -> i32 { errno(std::io::Error::last_os_error().raw_os_error().unwrap_or(5)) }
fn sys(r: isize) -> Result<usize, i32> { if r < 0 { Err(last()) } else { Ok(r as usize) } }
fn addr(a: Addr) -> libc::sockaddr_in {
    let mut s: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    s.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
    s.sin_family = libc::AF_INET as _;
    s.sin_port = a.1.to_be();
    s.sin_addr.s_addr = u32::from_ne_bytes(a.0);
    s
}
fn back(a: &libc::sockaddr_in) -> Addr { (a.sin_addr.s_addr.to_ne_bytes(), u16::from_be(a.sin_port)) }

pub fn open(udp: bool) -> Result<Sock, i32> {
    let s = sys(unsafe { libc::socket(libc::AF_INET, if udp { libc::SOCK_DGRAM } else { libc::SOCK_STREAM }, 0) } as isize)? as Sock;
    unsafe {
        libc::fcntl(s, libc::F_SETFD, libc::FD_CLOEXEC);
        let fl = libc::fcntl(s, libc::F_GETFL);
        if fl >= 0 { libc::fcntl(s, libc::F_SETFL, fl | libc::O_NONBLOCK); }
        let on = 1i32;
        libc::setsockopt(s, libc::SOL_SOCKET, libc::SO_NOSIGPIPE, &on as *const _ as *const _, 4);
        if !udp { libc::setsockopt(s, libc::IPPROTO_TCP, libc::TCP_NODELAY, &on as *const _ as *const _, 4); }
        if udp { libc::setsockopt(s, libc::SOL_SOCKET, libc::SO_BROADCAST, &on as *const _ as *const _, 4); }
    }
    watch(s);
    Ok(s)
}

// ---- the bell: a kqueue watching all app sockets plus a user event for cross-thread wakeups ----
static BELL: AtomicI32 = AtomicI32::new(-1);
static HANDS: AtomicI32 = AtomicI32::new(-1);
const DOOR_ID: usize = 1;
const HANDS_ID: usize = 2;

fn bell() -> i32 { BELL.load(Relaxed) }
fn ev(ident: usize, filter: i16, flags: u16, fflags: u32) -> libc::kevent {
    libc::kevent { ident, filter, flags, fflags, data: 0, udata: std::ptr::null_mut() }
}
fn make_kq(user_id: usize) -> i32 {
    unsafe {
        let kq = libc::kqueue();
        if kq < 0 { return -1; }
        libc::fcntl(kq, libc::F_SETFD, libc::FD_CLOEXEC);
        let c = ev(user_id, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR, 0);
        libc::kevent(kq, &c, 1, std::ptr::null_mut(), 0, std::ptr::null());
        kq
    }
}
fn hang() {
    let kq = make_kq(DOOR_ID);
    if BELL.compare_exchange(-1, kq, Relaxed, Relaxed).is_err() && kq >= 0 { unsafe { libc::close(kq); } }
}
pub fn watch(s: Sock) {
    door();
    let kq = bell();
    if kq < 0 { return; }
    let c = [ev(s as usize, libc::EVFILT_READ, libc::EV_ADD | libc::EV_CLEAR, 0), ev(s as usize, libc::EVFILT_WRITE, libc::EV_ADD | libc::EV_CLEAR, 0)];
    unsafe { libc::kevent(kq, c.as_ptr(), 2, std::ptr::null_mut(), 0, std::ptr::null()); }
}
pub fn belled() -> bool { bell() >= 0 }
pub fn rang() -> bool {
    let kq = bell();
    if kq < 0 { return false; }
    let mut e = [ev(0, 0, 0, 0); 64];
    let z = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    let mut any = false;
    loop {
        let n = unsafe { libc::kevent(kq, std::ptr::null(), 0, e.as_mut_ptr(), 64, &z) };
        any |= n > 0;
        if n < 64 { return any; }
    }
}
pub fn door() { if bell() < 0 { hang(); } }
pub fn stir() { ring(); }
fn ring() {
    let kq = bell();
    if kq < 0 { return; }
    let c = ev(DOOR_ID, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER);
    unsafe { libc::kevent(kq, &c, 1, std::ptr::null_mut(), 0, std::ptr::null()); }
}
pub fn rest(ns: u64) { if bell() < 0 && HANDS.load(Relaxed) < 0 { std::thread::sleep(std::time::Duration::from_nanos(ns)); } else { wait(&[], ns); } }
pub fn connect(s: Sock, to: Addr) -> Result<(), i32> { let a = addr(to); sys(unsafe { libc::connect(s, &a as *const _ as *const _, std::mem::size_of_val(&a) as u32) } as isize).map(|_| ()) }
pub fn part(s: Sock) -> Result<(), i32> { let mut a = addr(([0; 4], 0)); a.sin_family = libc::AF_UNSPEC as _; sys(unsafe { libc::connect(s, &a as *const _ as *const _, std::mem::size_of_val(&a) as u32) } as isize).map(|_| ()) }
pub fn send(s: Sock, b: &[u8]) -> Result<usize, i32> { crate::cold::look(b.as_ptr() as usize, b.len()); sys(unsafe { libc::send(s, b.as_ptr() as *const _, b.len(), 0) }) }
pub fn send_to(s: Sock, b: &[u8], to: Addr) -> Result<usize, i32> { crate::cold::look(b.as_ptr() as usize, b.len()); let a = addr(to); sys(unsafe { libc::sendto(s, b.as_ptr() as *const _, b.len(), 0, &a as *const _ as *const _, std::mem::size_of_val(&a) as u32) }) }
pub fn recv(s: Sock, b: &mut [u8], peek: bool) -> Result<(usize, Addr), i32> {
    crate::cold::touch(b.as_ptr() as usize, b.len());
    let mut a = addr(([0; 4], 0));
    let mut l = std::mem::size_of_val(&a) as u32;
    let n = sys(unsafe { libc::recvfrom(s, b.as_mut_ptr() as *mut _, b.len(), if peek { libc::MSG_PEEK } else { 0 }, &mut a as *mut _ as *mut _, &mut l) })?;
    Ok((n, back(&a)))
}
pub fn ready(s: Sock) -> u16 {
    let mut p = libc::pollfd { fd: s, events: libc::POLLIN | libc::POLLOUT, revents: 0 };
    unsafe { libc::poll(&mut p, 1, 0); }
    p.revents as u16
}
pub fn avail(s: Sock) -> usize { let mut n = 0i32; unsafe { libc::ioctl(s, libc::FIONREAD, &mut n); } n.max(0) as usize }
pub fn knock(s: Sock) -> bool { ready(s) & 1 != 0 }
pub fn connected(s: Sock) -> Option<i32> {
    let mut p = libc::pollfd { fd: s, events: libc::POLLOUT, revents: 0 };
    if unsafe { libc::poll(&mut p, 1, 0) } <= 0 { return None; }
    let (mut e, mut l) = (0i32, 4u32);
    unsafe { libc::getsockopt(s, libc::SOL_SOCKET, libc::SO_ERROR, &mut e as *mut _ as *mut _, &mut l); }
    Some(if e == 0 { 0 } else { errno(e) })
}
pub fn name(s: Sock) -> Addr { let mut a = addr(([0; 4], 0)); let mut l = std::mem::size_of_val(&a) as u32; unsafe { libc::getsockname(s, &mut a as *mut _ as *mut _, &mut l); } back(&a) }
pub fn shut(s: Sock, how: i32) { unsafe { libc::shutdown(s, how); } }
pub fn close(s: Sock) { unsafe { libc::close(s); } }
pub fn alone(s: Sock) { unsafe { libc::fcntl(s, libc::F_SETFD, libc::FD_CLOEXEC); } }
pub fn lookup(h: &str, done: impl FnOnce(Vec<Vec<u8>>) + Send + 'static) { let (h, a) = (h.to_string(), crate::cold::blind()); std::thread::spawn(move || { let r = resolve(&h); drop(a); done(r); ring(); }); }
pub fn answers() {}
pub fn resolvers() -> Vec<[u8; 4]> {
    let s = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    s.lines().filter_map(|l| l.trim().strip_prefix("nameserver")).filter_map(|a| a.trim().parse::<std::net::Ipv4Addr>().ok()).map(|a| a.octets()).take(3).collect()
}
pub fn resolve(h: &str) -> Vec<Vec<u8>> {
    use std::net::ToSocketAddrs;
    if let Some(ip) = crate::net::back(h) {
        let (a, mut b) = (addr((ip, 0)), [0u8; 256]);
        if unsafe { libc::getnameinfo(&a as *const _ as *const _, std::mem::size_of_val(&a) as u32, b.as_mut_ptr() as *mut _, 256, std::ptr::null_mut(), 0, libc::NI_NAMEREQD) } != 0 { return vec![]; }
        return b.split(|c| *c == 0).take(1).map(|n| n.to_vec()).collect();
    }
    (h, 0).to_socket_addrs().map_or(vec![], |i| i.filter_map(|a| if let std::net::IpAddr::V4(i) = a.ip() { Some(i.octets().to_vec()) } else { None }).collect())
}
pub fn crowd() {
    if HANDS.load(Relaxed) >= 0 { return; }
    let kq = make_kq(HANDS_ID);
    if HANDS.compare_exchange(-1, kq, Relaxed, Relaxed).is_err() && kq >= 0 { unsafe { libc::close(kq); } return; }
    tinydroid_core::hands::bell(|| {
        let h = HANDS.load(Relaxed);
        if h >= 0 { let c = ev(HANDS_ID, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER); unsafe { libc::kevent(h, &c, 1, std::ptr::null_mut(), 0, std::ptr::null()); } }
    });
}
pub fn bell_fd() -> i32 { bell() }
pub fn hands_fd() -> i32 { HANDS.load(Relaxed) }
pub fn drain_hands() {
    let h = HANDS.load(Relaxed);
    if h >= 0 {
        let mut out = ev(0, 0, 0, 0);
        let z = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::kevent(h, std::ptr::null(), 0, &mut out, 1, &z); }
    }
}
pub fn wait(l: &[(Sock, bool)], ns: u64) {
    let t = libc::timespec { tv_sec: (ns / 1_000_000_000) as _, tv_nsec: (ns % 1_000_000_000) as _ };
    let (b, h) = (bell(), HANDS.load(Relaxed));
    tinydroid_core::hands::sleep(|| unsafe {
        let kq = libc::kqueue();
        if kq < 0 { std::thread::sleep(std::time::Duration::from_nanos(ns.min(10_000_000))); return; }
        let mut ch = Vec::with_capacity(l.len() * 2 + 2);
        for &(s, w) in l {
            ch.push(ev(s as usize, libc::EVFILT_READ, libc::EV_ADD, 0));
            if w { ch.push(ev(s as usize, libc::EVFILT_WRITE, libc::EV_ADD, 0)); }
        }
        if b >= 0 { ch.push(ev(b as usize, libc::EVFILT_READ, libc::EV_ADD, 0)); }
        if h >= 0 { ch.push(ev(h as usize, libc::EVFILT_READ, libc::EV_ADD, 0)); }
        let mut out = ev(0, 0, 0, 0);
        if l.is_empty() {
            libc::kevent(kq, ch.as_ptr(), ch.len() as i32, &mut out, 1, &t);
        } else {
            // register individually so an unsupported fd (e.g. /dev/null on stdin) cannot abort the wait with EV_ERROR
            for c in &ch { libc::kevent(kq, c, 1, std::ptr::null_mut(), 0, std::ptr::null()); }
            libc::kevent(kq, std::ptr::null(), 0, &mut out, 1, &t);
        }
        libc::close(kq);
        if h >= 0 { let z = libc::timespec { tv_sec: 0, tv_nsec: 0 }; libc::kevent(h, std::ptr::null(), 0, &mut out, 1, &z); }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn darwin_errno_to_linux() {
        assert_eq!((errno(35), errno(36), errno(61), errno(54), errno(48), errno(51), errno(66), errno(63), errno(62), errno(78)), (11, 115, 111, 104, 98, 101, 39, 36, 40, 38));
        assert_eq!((errno(2), errno(13), errno(22), errno(32)), (2, 13, 22, 32));
    }
}
