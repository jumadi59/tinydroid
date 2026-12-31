//! The speaker for the macOS window: CoreAudio AudioQueue, loaded lazily with the first sound
//! and closed after five seconds of silence. Callback state lives outside the program's heap so
//! AudioToolbox's thread never meets pages locked by cold.rs.
use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

type P = *mut c_void;
const N: usize = 8;
const FRAMES: usize = 960;
const BYTES: u32 = (FRAMES * 4) as u32;
/// At most 0.4 s queued ahead of the speaker.
const MOST: usize = 48_000 * 2 * 4 / 10;

#[repr(C)]
struct Asbd {
    rate: f64, format: u32, flags: u32, bytes_pkt: u32, frames_pkt: u32,
    bytes_frame: u32, channels: u32, bits: u32, reserved: u32,
}
#[repr(C)]
struct AqBuf {
    cap: u32, data: *mut u8, size: u32, user: P, pkt_cap: u32, pkts: P, pkt_n: u32,
}
type Cb = unsafe extern "C" fn(P, P, *mut AqBuf);
struct Audio {
    new_out: unsafe extern "C" fn(*const Asbd, Cb, P, P, P, u32, *mut P) -> i32,
    alloc: unsafe extern "C" fn(P, u32, *mut *mut AqBuf) -> i32,
    enqueue: unsafe extern "C" fn(P, *mut AqBuf, u32, P) -> i32,
    start: unsafe extern "C" fn(P, P) -> i32,
    stop: unsafe extern "C" fn(P, u8) -> i32,
    dispose: unsafe extern "C" fn(P, u8) -> i32,
}
/// Lives in its own mmap page outside mac/heap.rs: touched from AudioToolbox's callback thread.
#[repr(C)]
struct Ring { bufs: [usize; N], free: [AtomicU8; N] }

unsafe extern "C" fn done(user: P, _q: P, buf: *mut AqBuf) {
    let r = &*(user as *const Ring);
    let b = buf as usize;
    for i in 0..N {
        if r.bufs[i] == b { r.free[i].store(1, Ordering::Release); break; }
    }
}

fn load() -> Option<Audio> {
    unsafe {
        let l = libc::dlopen(c"/System/Library/Frameworks/AudioToolbox.framework/AudioToolbox".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if l.is_null() { return None; }
        let f = |n: &std::ffi::CStr| Some(libc::dlsym(l, n.as_ptr())).filter(|p| !p.is_null());
        Some(Audio {
            new_out: std::mem::transmute(f(c"AudioQueueNewOutput")?),
            alloc: std::mem::transmute(f(c"AudioQueueAllocateBuffer")?),
            enqueue: std::mem::transmute(f(c"AudioQueueEnqueueBuffer")?),
            start: std::mem::transmute(f(c"AudioQueueStart")?),
            stop: std::mem::transmute(f(c"AudioQueueStop")?),
            dispose: std::mem::transmute(f(c"AudioQueueDispose")?),
        })
    }
}

fn pcm_asbd() -> Asbd {
    Asbd {
        rate: 48_000.0,
        format: u32::from_be_bytes(*b"lpcm"),
        flags: 4 | 8, // kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked
        bytes_pkt: 4, frames_pkt: 1, bytes_frame: 4, channels: 2, bits: 16, reserved: 0,
    }
}

#[derive(Default)]
pub struct Speaker {
    a: Option<Option<Audio>>,
    q: usize,
    ring: usize,
    next: usize,
    left: Vec<i16>,
    last: Option<Instant>,
    again: Option<Instant>,
}

impl Speaker {
    fn open(&mut self, now: Instant) -> bool {
        let Some(a) = self.a.get_or_insert_with(load) else { return false };
        let mem = super::page::own(4096);
        if mem.is_null() { return false; }
        let ring = mem as *mut Ring;
        unsafe {
            ring.write(Ring { bufs: [0; N], free: [const { AtomicU8::new(1) }; N] });
            let fmt = pcm_asbd();
            let mut q: P = std::ptr::null_mut();
            if (a.new_out)(&fmt, done, mem as P, std::ptr::null_mut(), std::ptr::null_mut(), 0, &mut q) != 0 || q.is_null() {
                super::page::give(mem, 4096);
                self.again = Some(now + Duration::from_secs(5));
                return false;
            }
            for i in 0..N {
                let mut b: *mut AqBuf = std::ptr::null_mut();
                if (a.alloc)(q, BYTES, &mut b) != 0 || b.is_null() {
                    (a.dispose)(q, 1);
                    super::page::give(mem, 4096);
                    self.again = Some(now + Duration::from_secs(5));
                    return false;
                }
                (*ring).bufs[i] = b as usize;
            }
            if (a.start)(q, std::ptr::null_mut()) != 0 {
                (a.dispose)(q, 1);
                super::page::give(mem, 4096);
                self.again = Some(now + Duration::from_secs(5));
                return false;
            }
            self.q = q as usize;
            self.ring = mem as usize;
            self.next = 0;
        }
        true
    }
    fn push(&mut self, d: Option<&[i16]>) -> bool {
        let Some(Some(a)) = &self.a else { return false };
        unsafe {
            let r = &*(self.ring as *const Ring);
            if r.free[self.next].load(Ordering::Acquire) == 0 { return false; }
            let b = r.bufs[self.next] as *mut AqBuf;
            match d {
                Some(d) => std::ptr::copy_nonoverlapping(d.as_ptr() as *const u8, (*b).data, BYTES as usize),
                None => std::ptr::write_bytes((*b).data, 0, BYTES as usize),
            }
            (*b).size = BYTES;
            r.free[self.next].store(0, Ordering::Release);
            if (a.enqueue)(self.q as P, b, 0, std::ptr::null_mut()) != 0 {
                r.free[self.next].store(1, Ordering::Release);
                return false;
            }
            self.next = (self.next + 1) % N;
            true
        }
    }
    /// 48 kHz stereo interleaved PCM. Without a speaker it is dropped silently.
    pub fn play(&mut self, pcm: &[i16]) {
        let now = Instant::now();
        let silent = pcm.iter().all(|v| *v == 0);
        if self.q == 0 {
            if silent || self.again.is_some_and(|t| now < t) { return; }
            if !self.open(now) { return; }
        }
        if !silent { self.last = Some(now); }
        self.left.extend_from_slice(pcm);
        if self.left.len() > MOST { let n = (self.left.len() - MOST) & !1; self.left.drain(..n); }
        self.go_on();
    }
    /// Feed queued PCM into any finished AudioQueue buffers and close after 5 s of silence.
    pub fn go_on(&mut self) {
        if self.q == 0 { return; }
        let dry = unsafe {
            let r = &*(self.ring as *const Ring);
            (0..N).all(|i| r.free[i].load(Ordering::Acquire) != 0)
        };
        if dry && self.left.len() >= FRAMES * 2 {
            let _ = self.push(None) && self.push(None);
        }
        while self.left.len() >= FRAMES * 2 {
            let free = unsafe { (&*(self.ring as *const Ring)).free[self.next].load(Ordering::Acquire) != 0 };
            if !free { break; }
            let mut chunk = [0i16; FRAMES * 2];
            chunk.copy_from_slice(&self.left[..FRAMES * 2]);
            if !self.push(Some(&chunk)) { self.close(); return; }
            self.left.drain(..FRAMES * 2);
        }
        if self.last.is_some_and(|l| l.elapsed() > Duration::from_secs(5)) { self.close(); }
    }
    pub fn waits(&self) -> bool { self.q != 0 }
    pub fn close(&mut self) {
        if self.q != 0 {
            if let Some(Some(a)) = &self.a {
                unsafe { (a.stop)(self.q as P, 1); (a.dispose)(self.q as P, 1); }
            }
            self.q = 0;
        }
        if self.ring != 0 {
            super::page::give(self.ring as *mut u8, 4096);
            self.ring = 0;
        }
        self.left.clear();
    }
}
impl Drop for Speaker { fn drop(&mut self) { self.close(); } }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn asbd_and_buffer_abi_layout() {
        assert_eq!(std::mem::size_of::<Asbd>(), 40);
        assert_eq!(std::mem::size_of::<AqBuf>(), 56);
        let f = pcm_asbd();
        assert_eq!((f.rate as u32, f.format, f.flags, f.channels, f.bits), (48_000, 0x6c70_636d, 12, 2, 16));
    }
    #[test]
    fn speaker_ignores_silence_and_loads_audiotoolbox() {
        let mut s = Speaker::default();
        s.play(&[0i16; FRAMES * 2]);
        assert!(!s.waits());
        assert!(load().is_some());
        s.close();
    }
}
