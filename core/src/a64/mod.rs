//! Native code: an arm64 processor, the kernel it expects and JNI.
pub mod activity;
pub mod blocks;
pub mod child;
pub mod cpu;
pub mod elfw;
pub mod fast;
pub mod fpu;
pub mod gl;
pub mod hle;
#[cfg(jit)]
pub mod jit;
/// Without a translator for this machine
#[cfg(not(jit))]
pub mod jit { pub fn invalidate(_: u64, _: u64) {} pub fn on() -> bool { false } pub fn held() -> usize { 0 } pub fn why() -> Option<&'static str> { None } pub fn report() -> String { "no translator for this machine".into() } }
pub mod jni;
pub mod mediandk;
pub mod ndk;
pub mod own;
pub mod parts;
pub mod pict;
pub mod proc;
pub mod signal;
pub mod simd;
pub mod sound;
pub mod timer;
pub mod trap;
pub mod ff;
