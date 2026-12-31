//! Guest virtual memory on macOS: maps Android 11's 4 KiB pages onto macOS pages (16 KiB on Apple Silicon, 4 KiB on Intel).
//! Large aligned read-only and shared files stay directly mapped by XNU; 4 KiB ELF segments and sub-page overlaps fall back
//! to anonymous pages filled with `pread`, with each OS page protected by the union of its live 4 KiB guest mappings.
use super::sock::last;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;

pub const PAGE: usize = 4096;
pub const OS_PAGE: usize = if cfg!(target_arch = "aarch64") { 16384 } else { 4096 };
pub fn up(n: usize) -> usize { (n + PAGE - 1) & !(PAGE - 1) }
pub fn up_os(n: usize) -> usize { (n + OS_PAGE - 1) & !(OS_PAGE - 1) }
fn down_os(a: usize) -> usize { a & !(OS_PAGE - 1) }

#[derive(Clone, Copy)]
struct M { end: usize, anon: bool, clean: bool, prot: i32, private: bool, direct: bool }
static MAPS: Mutex<BTreeMap<usize, M>> = Mutex::new(BTreeMap::new());
static FILES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
static STALE: AtomicBool = AtomicBool::new(false);
fn stale() { STALE.store(true, Relaxed); }

fn carve(t: &mut BTreeMap<usize, M>, a: usize, e: usize) -> Vec<(usize, M)> {
    let mut o = vec![];
    let ks: Vec<usize> = t.range(..a).next_back().map(|x| *x.0).into_iter().chain(t.range(a..e).map(|x| *x.0)).collect();
    for k in ks {
        let m = t[&k];
        if m.end <= a { continue; }
        if !m.anon { stale(); }
        t.remove(&k);
        if k < a { t.insert(k, M { end: a, ..m }); }
        if m.end > e { t.insert(e, m); }
        o.push((k.max(a), M { end: m.end.min(e), ..m }));
    }
    o
}

// ---- 1 GiB arena for guest private mappings, allocated in OS_PAGE units ----
const ARENA: usize = 1 << 30;
struct Arena { lo: usize, top: usize, free: BTreeMap<usize, usize> }
static PLACE: Mutex<Arena> = Mutex::new(Arena { lo: 0, top: 0, free: BTreeMap::new() });
static LO: AtomicUsize = AtomicUsize::new(0);
static TOP: AtomicUsize = AtomicUsize::new(0);
pub fn arena() -> (usize, usize) {
    if LO.load(Relaxed) == 0 {
        let p = unsafe { libc::mmap(std::ptr::null_mut(), ARENA, 0, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
        if p != libc::MAP_FAILED { LO.store(p as usize, Relaxed); TOP.store(p as usize, Relaxed); let mut t = PLACE.lock().unwrap(); t.lo = p as usize; t.top = t.lo; }
    }
    (LO.load(Relaxed), (TOP.load(Relaxed) - LO.load(Relaxed)) / PAGE)
}
fn inside(a: usize) -> bool { let l = LO.load(Relaxed); l != 0 && a >= l && a - l < ARENA }

static CAGE: AtomicUsize = AtomicUsize::new(0);
static CAGED: AtomicUsize = AtomicUsize::new(0);
pub fn cage() -> (usize, usize) { let l = CAGE.load(Relaxed); (l, CAGED.load(Relaxed).saturating_sub(l) / PAGE) }
fn caged(a: usize) -> bool { let l = CAGE.load(Relaxed); l != 0 && a >= l && a - l < ARENA }
fn kept(a: usize) -> bool { inside(a) || caged(a) }
fn enter(t: &BTreeMap<usize, M>, a: usize, e: usize) {
    if inside(a) { return; }
    if CAGE.load(Relaxed) == 0 {
        match t.range(..=a).next_back() { Some((k, m)) if m.end >= e && m.end - k >= ARENA && m.anon && m.private && m.prot == 0 => { CAGED.store(*k, Relaxed); CAGE.store(*k, Relaxed); } _ => return }
    }
    if caged(a) { CAGED.fetch_max(e.min(CAGE.load(Relaxed) + ARENA), Relaxed); }
}

fn find(n: usize) -> Option<usize> {
    let n = up_os(n);
    arena();
    let mut t = PLACE.lock().unwrap();
    if t.lo == 0 { return None; }
    if let Some((a, l)) = t.free.iter().find(|x| *x.1 >= n).map(|x| (*x.0, *x.1)) { t.free.remove(&a); if l > n { t.free.insert(a + n, l - n); } return Some(a); }
    if t.top + n > t.lo + ARENA { return None; }
    t.top += n;
    TOP.store(t.top, Relaxed);
    Some(t.top - n)
}
fn leave(a: usize, n: usize) {
    unsafe { libc::mmap(a as *mut _, n, 0, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0); }
    let mut t = PLACE.lock().unwrap();
    let (mut a, mut n) = (a, n);
    if let Some(l) = t.free.remove(&(a + n)) { n += l; }
    if let Some((b, l)) = t.free.range(..a).next_back().map(|x| (*x.0, *x.1)) { if b + l == a { t.free.remove(&b); a = b; n += l; } }
    t.free.insert(a, n);
}

fn put(t: &mut BTreeMap<usize, M>, a: usize, n: usize, m: Option<M>) {
    let e = a + up(n);
    carve(t, a, e);
    if let Some(m) = m { if !m.anon { stale(); } t.insert(a, M { end: e, ..m }); }
}
pub fn note(a: usize, n: usize) { let mut t = MAPS.lock().unwrap(); put(&mut t, a, n, Some(M { end: 0, anon: false, clean: true, prot: 1, private: true, direct: true })); }
pub fn unnote(a: usize, n: usize) { let mut t = MAPS.lock().unwrap(); put(&mut t, a, n, None); }
pub fn is_file(d: &[u8]) -> bool { let a = d.as_ptr() as usize; let t = MAPS.lock().unwrap(); t.range(..=a).next_back().map_or(false, |x| x.1.clean && a + d.len() <= x.1.end) }

#[cfg(feature = "lazy")]
pub static WATCH: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "lazy")]
pub fn hide(a: usize, n: usize) {
    if a & (OS_PAGE - 1) != 0 { return; }
    unsafe { libc::mprotect(a as *mut _, up_os(n), 0); }
    tinydroid_core::mem::add(a, n, a as u32, |_, o, p, n| {
        if WATCH.load(Relaxed) == p as usize - o as usize { eprintln!("FILL {o:x}\n{}", std::backtrace::Backtrace::force_capture()); }
        let s = down_os(p as usize);
        let e = up_os(p as usize + n);
        unsafe { libc::mprotect(s as *mut _, e - s, 1); }
    });
}

fn covers(t: &BTreeMap<usize, M>, a: usize, e: usize) -> bool {
    let mut at = a;
    for (k, m) in t.range(..=a).next_back().into_iter().chain(t.range(a + 1..e.max(a + 1))) {
        if *k > at || m.end <= at { break; }
        at = m.end;
        if at >= e { break; }
    }
    at >= e
}
fn overlaps(t: &BTreeMap<usize, M>, a: usize, e: usize) -> bool {
    t.range(..e).next_back().is_some_and(|(_, m)| m.end > a)
}
/// Effective OS protection of one OS_PAGE from all 4 KiB guest mappings inside it. None if completely empty.
fn union_prot(t: &BTreeMap<usize, M>, pg: usize) -> Option<i32> {
    let e = pg + OS_PAGE;
    let mut p = -1;
    for (_, m) in t.range(..pg).next_back().into_iter().chain(t.range(pg..e)) {
        if m.end <= pg { continue; }
        p = if p < 0 { m.prot & 3 } else { p | (m.prot & 3) };
    }
    (p >= 0).then_some(p)
}
fn has_direct(t: &BTreeMap<usize, M>, pg: usize) -> bool {
    let e = pg + OS_PAGE;
    t.range(..pg).next_back().into_iter().chain(t.range(pg..e)).any(|(_, m)| m.end > pg && m.direct)
}
/// Turn a directly file-mapped OS page into private anonymous memory so 4 KiB sub-pages can be replaced or written independently.
fn devolve(t: &mut BTreeMap<usize, M>, pg: usize) {
    if !has_direct(t, pg) { return; }
    let mut buf = [0u8; OS_PAGE];
    unsafe {
        libc::mprotect(pg as *mut _, OS_PAGE, libc::PROT_READ);
        std::ptr::copy_nonoverlapping(pg as *const u8, buf.as_mut_ptr(), OS_PAGE);
        let p = libc::mmap(pg as *mut _, OS_PAGE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0);
        if p != libc::MAP_FAILED { std::ptr::copy_nonoverlapping(buf.as_ptr(), pg as *mut u8, OS_PAGE); }
    }
    for (k, m) in carve(t, pg, pg + OS_PAGE) { t.insert(k, M { direct: false, clean: false, ..m }); }
}
fn apply_prot(t: &BTreeMap<usize, M>, a: usize, e: usize) {
    let mut pg = down_os(a);
    while pg < e {
        if let Some(p) = union_prot(t, pg) { unsafe { libc::mprotect(pg as *mut _, OS_PAGE, p); } }
        pg += OS_PAGE;
    }
}
fn fill_fd(fd: i32, off: u64, dst: usize, len: usize) {
    let mut done = 0;
    while done < len {
        let r = unsafe { libc::pread(fd, (dst + done) as *mut _, len - done, (off + done as u64) as i64) };
        if r <= 0 { break; }
        done += r as usize;
    }
}

pub fn mmap(a: u64, n: usize, prot: i32, flags: i32, fd: Option<i32>, off: u64) -> Result<u64, i32> {
    if n == 0 || off & (PAGE as u64 - 1) != 0 { return Err(22); }
    let len = up(n);
    let prot = prot & 3;
    let anon = fd.is_none() || flags & 0x20 != 0;
    let shared = !anon && flags & 1 != 0 && !(prot & 2 == 0 && unsafe { libc::fcntl(fd.unwrap(), libc::F_GETFL) } & 3 == 0);
    let fixed = flags & 0x10_0010 != 0;
    let noreplace = flags & 0x10_0010 == 0x10_0000;
    let req = a as usize;
    if fixed && req & (PAGE - 1) != 0 { return Err(22); }

    let mut t = MAPS.lock().unwrap();
    if noreplace && overlaps(&t, req, req + len) { return Err(17); }

    let aligned = req & (OS_PAGE - 1) == 0 && len & (OS_PAGE - 1) == 0 && off & (OS_PAGE as u64 - 1) == 0;
    // direct OS mapping when aligned to OS_PAGE and either shared writable or large private file
    if !anon && (shared || !fixed && off & (OS_PAGE as u64 - 1) == 0) {
        let fd = fd.unwrap();
        let can_direct = if fixed { aligned && !overlaps(&t, req, req + len) } else { off & (OS_PAGE as u64 - 1) == 0 && (shared || len >= 4 * OS_PAGE) };
        if can_direct {
            let place = if fixed { None } else if !shared { find(len) } else { None };
            let (addr, df) = match place {
                Some(p) => (p, libc::MAP_FIXED | libc::MAP_PRIVATE),
                None => (if fixed { req } else { 0 }, (if shared { libc::MAP_SHARED } else { libc::MAP_PRIVATE }) | if fixed { libc::MAP_FIXED } else { 0 }),
            };
            let p = unsafe { libc::mmap(addr as *mut _, up_os(len), prot, df, fd, off as i64) };
            if p != libc::MAP_FAILED {
                let p = p as usize;
                if prot & 2 == 0 { unsafe { libc::madvise(p as *mut _, up_os(len), libc::MADV_RANDOM); } }
                put(&mut t, p, len, Some(M { end: 0, anon: false, clean: prot & 2 == 0, prot, private: !shared, direct: true }));
                if kept(p) { crate::cold::guest(p, len, prot, true, !shared && prot & 2 != 0); }
                return Ok(p as u64);
            }
            if let Some(p) = place { leave(p, up_os(len)); }
            if shared { return Err(last()); }
        }
    }

    // anonymous or sub-OS_PAGE mapping (ELF 4 KiB segments, stacks, heap cages)
    if fixed {
        if kept(req) { crate::cold::gone(req, len); }
        let (os_a, os_e) = (down_os(req), up_os(req + len));
        let owned = inside(req) || covers(&t, req, req + len) || overlaps(&t, os_a, os_e);
        if !owned {
            let p = unsafe { libc::mmap(os_a as *mut _, os_e - os_a, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0) };
            if p == libc::MAP_FAILED { return Err(last()); }
        } else {
            // ensure every touched OS page is anonymous RW before writing sub-pages
            let mut pg = os_a;
            while pg < os_e {
                devolve(&mut t, pg);
                let full_cover = req <= pg && req + len >= pg + OS_PAGE;
                if full_cover || union_prot(&t, pg).is_none() {
                    let p = unsafe { libc::mmap(pg as *mut _, OS_PAGE, if prot == 0 && anon && full_cover { 0 } else { 3 }, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0) };
                    if p == libc::MAP_FAILED { return Err(last()); }
                } else {
                    unsafe { libc::mprotect(pg as *mut _, OS_PAGE, 3); }
                    let (x, y) = (req.max(pg), (req + len).min(pg + OS_PAGE));
                    unsafe { std::ptr::write_bytes(x as *mut u8, 0, y - x); }
                }
                pg += OS_PAGE;
            }
        }
        if !anon { fill_fd(fd.unwrap(), off, req, n); }
        if prot != 0 && anon { enter(&t, req, req + len); }
        put(&mut t, req, len, Some(M { end: 0, anon, clean: !anon && prot & 2 == 0, prot, private: true, direct: false }));
        apply_prot(&t, req, req + len);
        if kept(req) { crate::cold::guest(req, len, prot, !anon, anon || prot & 2 != 0); }
        return Ok(req as u64);
    }

    // non-fixed allocation: prefer 1 GiB guest arena, else OS-chosen (e.g. Dart/V8 multi-GB cage)
    let place = find(len);
    let addr = match place {
        Some(p) => {
            let p = unsafe { libc::mmap(p as *mut _, up_os(len), if anon && prot == 0 { 0 } else { 3 }, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0) };
            if p == libc::MAP_FAILED { let e = last(); leave(place.unwrap(), up_os(len)); return Err(e); }
            p as usize
        }
        None => {
            let p = unsafe { libc::mmap(std::ptr::null_mut(), up_os(len), if anon && prot == 0 { 0 } else { 3 }, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
            if p == libc::MAP_FAILED { return Err(last()); }
            p as usize
        }
    };
    if !anon { fill_fd(fd.unwrap(), off, addr, n); }
    put(&mut t, addr, len, Some(M { end: 0, anon, clean: !anon && prot & 2 == 0, prot, private: true, direct: false }));
    if !(anon && prot == 0) { apply_prot(&t, addr, addr + len); }
    if kept(addr) { crate::cold::guest(addr, len, prot, !anon, anon || prot & 2 != 0); }
    Ok(addr as u64)
}

pub fn munmap(a: u64, n: usize) {
    let (a, e) = (a as usize, a as usize + up(n));
    let mut t = MAPS.lock().unwrap();
    let l = carve(&mut t, a, e);
    if l.is_empty() { return; }
    for (k, m) in &l { if kept(*k) { crate::cold::gone(*k, m.end - *k); } }
    let mut pg = down_os(a);
    while pg < e {
        if union_prot(&t, pg).is_none() {
            if inside(pg) { leave(pg, OS_PAGE); } else { unsafe { libc::munmap(pg as *mut _, OS_PAGE); } }
        } else {
            devolve(&mut t, pg);
            unsafe { libc::mprotect(pg as *mut _, OS_PAGE, 3); }
            let (x, y) = (a.max(pg), e.min(pg + OS_PAGE));
            unsafe { std::ptr::write_bytes(x as *mut u8, 0, y - x); }
            apply_prot(&t, pg, pg + OS_PAGE);
        }
        pg += OS_PAGE;
    }
}

pub fn mprotect(a: u64, n: usize, p: i32) {
    let (a, e, p) = (a as usize, a as usize + up(n), p & 3);
    let mut t = MAPS.lock().unwrap();
    if !covers(&t, a, e) { drop(t); eprintln!("mprotect of memory that is not the guest's: {a:x} {n:x}"); return; }
    if p != 0 { enter(&t, a, e); }
    crate::cold::whole(a, e - a);
    if p & 2 != 0 {
        let mut pg = down_os(a);
        while pg < e { if has_direct(&t, pg) { devolve(&mut t, pg); } pg += OS_PAGE; }
    }
    let l = carve(&mut t, a, e);
    for (k, m) in &l { t.insert(*k, M { clean: m.clean && p & 2 == 0, prot: p, ..*m }); }
    apply_prot(&t, a, e);
    for (k, m) in l { if kept(k) { crate::cold::guest(k, m.end - k, p, !m.anon, m.anon || m.private && !(m.clean && p & 2 == 0)); } }
}

pub fn mremap(a: u64, o: usize, n: usize, f: i32) -> Result<u64, i32> {
    let (x, o, n) = (a as usize, up(o), up(n));
    if n == 0 { return Err(22); }
    if n <= o { if n < o { munmap((x + n) as u64, o - n); } return Ok(a); }
    if f & 1 == 0 { return Err(12); }
    let prot = { let t = MAPS.lock().unwrap(); t.range(..=x).next_back().filter(|(_, m)| m.end > x).map(|(_, m)| m.prot).ok_or(14)? };
    let dst = mmap(0, n, prot | 3, 0x22, None, 0)? as usize;
    crate::cold::whole(x, o);
    unsafe { std::ptr::copy_nonoverlapping(x as *const u8, dst as *mut u8, o); }
    if prot != 3 { mprotect(dst as u64, n, prot); }
    munmap(a, o);
    Ok(dst as u64)
}

pub fn madvise(a: u64, n: usize, k: i32) {
    let (a, e) = (a as usize, a as usize + up(n));
    if matches!(k, 4 | 8) {
        let _ = zero(a as u64, e - a);
    } else if matches!(k, 0..=3) {
        let t = MAPS.lock().unwrap();
        if covers(&t, a, e) {
            let (s, q) = (up_os(a), down_os(e));
            if q > s { unsafe { libc::madvise(s as *mut _, q - s, k); } }
        }
    }
}

/// Zero whole guest pages, releasing full OS pages back to XNU immediately.
pub fn zero(a: u64, n: usize) -> bool {
    let (a, e) = (a as usize, a as usize + n);
    let t = MAPS.lock().unwrap();
    let ok = {
        let mut at = a;
        for (_, m) in t.range(..=a).next_back().into_iter().chain(t.range(a + 1..e)) {
            if m.end <= at || !m.anon { break; }
            at = m.end;
            if at >= e { break; }
        }
        at >= e
    };
    if !ok { return false; }
    if kept(a) { crate::cold::gone(a, e - a); }
    let (os_a, os_e) = (up_os(a), down_os(e));
    let wipe = |s: usize, q: usize| {
        if q <= s { return; }
        let pg = down_os(s);
        let p = union_prot(&t, pg).unwrap_or(0);
        if p & 2 == 0 { unsafe { libc::mprotect(pg as *mut _, OS_PAGE, 3); } }
        unsafe { std::ptr::write_bytes(s as *mut u8, 0, q - s); }
        if p & 2 == 0 { unsafe { libc::mprotect(pg as *mut _, OS_PAGE, p); } }
    };
    if os_e >= os_a {
        if os_e > os_a {
            unsafe { libc::mmap(os_a as *mut _, os_e - os_a, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0); }
            apply_prot(&t, os_a, os_e);
        }
        wipe(a, os_a);
        wipe(os_e, e);
    } else {
        wipe(a, e);
    }
    if kept(a) {
        for (k, m) in t.range(..=a).next_back().into_iter().chain(t.range(a + 1..e)) {
            if m.end <= a { continue; }
            let (x, y) = ((*k).max(a), m.end.min(e));
            if y > x { crate::cold::guest(x, y - x, m.prot, false, true); }
        }
    }
    true
}

pub fn mapped(a: u64, n: usize) -> bool {
    let (a, e) = (a as usize & !(PAGE - 1), up(a as usize + n.max(1)));
    let t = MAPS.lock().unwrap();
    if covers(&t, a, e) { return true; }
    drop(t);
    let (s, q) = (down_os(a), up_os(e));
    let mut v = vec![0 as libc::c_char; (q - s) / OS_PAGE];
    unsafe { libc::mincore(s as *const _, q - s, v.as_mut_ptr()) == 0 }
}

pub fn reclaim(deep: bool, most: u64) -> (usize, usize, bool) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let from = NEXT.swap(0, Relaxed);
    let began = std::time::Instant::now();
    let late = |p: usize| { let l = most != u64::MAX && began.elapsed().as_nanos() as u64 >= most; if l { NEXT.store(p, Relaxed); } l };
    let t = MAPS.lock().unwrap();
    let mut f = 0;
    let mut l = FILES.lock().unwrap();
    if STALE.swap(false, Relaxed) {
        l.clear();
        for (&a, m) in t.iter().filter(|x| !x.1.anon && x.1.direct && x.1.clean) {
            match l.last_mut() { Some(x) if x.1 == a => x.1 = m.end, _ => l.push((a, m.end)) }
        }
        l.shrink_to_fit();
    }
    for &(a, e) in l.iter() {
        if e <= from { continue; }
        let mut p = up_os(a.max(from));
        let end = down_os(e);
        while p < end {
            let n = (end - p).min(2 << 20);
            unsafe { libc::madvise(p as *mut _, n, libc::MADV_DONTNEED); }
            f += n;
            p += n;
            if late(p) { return (f, 0, false); }
        }
    }
    drop(l);
    drop(t);
    let z = if deep { super::heap::trim() } else { 0 };
    if deep { crate::cold::settle(None); }
    (f, z, true)
}
