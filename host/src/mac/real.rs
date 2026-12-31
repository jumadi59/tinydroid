//! What macOS says about the computer (crate::real).
use std::ffi::{c_char, c_void, CStr};
use std::path::Path;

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

/// Is this program kept apart from the rest of the computer, or translated under Rosetta 2?
pub fn apart() -> Option<String> {
    if sysctl_i32(c"sysctl.proc_translated") == Some(1) { return Some("Rosetta".into()); }
    ["/.dockerenv", "/run/.containerenv"].iter().find(|f| Path::new(f).exists()).map(|f| format!("container, {f}"))
}
/// Does one of these stand on the case/model of the computer?
pub fn case(names: &[&str]) -> bool {
    sysctl_str(c"hw.model").is_some_and(|m| names.contains(&m.trim()))
}
/// Is this macOS running as a virtual machine?
pub fn guest() -> Option<String> {
    if sysctl_i32(c"kern.hv_vmm_present").is_some_and(|v| v != 0) { return Some("virtual machine, hv_vmm_present".into()); }
    #[cfg(target_arch = "x86_64")]
    if let Some(why) = crate::real::played(|l| { let r = std::arch::x86_64::__cpuid(l); [r.eax, r.ebx, r.ecx, r.edx] }, false) { return Some(why); }
    #[cfg(target_arch = "aarch64")]
    {
        if let Some(m) = sysctl_str(c"hw.model").filter(|m| m.starts_with("VirtualMac")) { return Some(format!("virtual machine, {m}")); }
        if let Some(t) = sysctl_str(c"hw.targettype").filter(|t| t.contains("VMA")) { return Some(format!("virtual machine, {t}")); }
    }
    None
}
fn le16(b: &[u8]) -> Option<u16> { (b.len() >= 2).then(|| u16::from_le_bytes([b[0], b[1]])) }
/// PCI devices visible in IOKit (catches QEMU/virtio, VMware, VirtualBox, Parallels virtual devices).
pub fn parts() -> Vec<[u16; 4]> {
    unsafe {
        let io = libc::dlopen(c"/System/Library/Frameworks/IOKit.framework/IOKit".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        let cf = libc::dlopen(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if io.is_null() || cf.is_null() { return vec![]; }
        macro_rules! sym { ($h:expr, $n:literal, $t:ty) => { { let p = libc::dlsym($h, $n.as_ptr()); if p.is_null() { return vec![]; } std::mem::transmute::<*mut c_void, $t>(p) } } }
        let matching = sym!(io, c"IOServiceMatching", unsafe extern "C" fn(*const c_char) -> *mut c_void);
        let services = sym!(io, c"IOServiceGetMatchingServices", unsafe extern "C" fn(u32, *mut c_void, *mut u32) -> i32);
        let next = sym!(io, c"IOIteratorNext", unsafe extern "C" fn(u32) -> u32);
        let prop = sym!(io, c"IORegistryEntryCreateCFProperty", unsafe extern "C" fn(u32, *const c_void, *const c_void, u32) -> *const c_void);
        let release_io = sym!(io, c"IOObjectRelease", unsafe extern "C" fn(u32) -> i32);
        let cf_str = sym!(cf, c"CFStringCreateWithCString", unsafe extern "C" fn(*const c_void, *const c_char, u32) -> *const c_void);
        let cf_type = sym!(cf, c"CFGetTypeID", unsafe extern "C" fn(*const c_void) -> usize);
        let cf_data_type = sym!(cf, c"CFDataGetTypeID", unsafe extern "C" fn() -> usize);
        let cf_len = sym!(cf, c"CFDataGetLength", unsafe extern "C" fn(*const c_void) -> isize);
        let cf_ptr = sym!(cf, c"CFDataGetBytePtr", unsafe extern "C" fn(*const c_void) -> *const u8);
        let cf_release = sym!(cf, c"CFRelease", unsafe extern "C" fn(*const c_void));

        let m = matching(c"IOPCIDevice".as_ptr());
        if m.is_null() { return vec![]; }
        let mut iter = 0u32;
        if services(0, m, &mut iter) != 0 { return vec![]; }
        let keys = [c"vendor-id", c"device-id", c"subsystem-vendor-id", c"subsystem-id"].map(|k| cf_str(std::ptr::null(), k.as_ptr(), 0x0800_0100));
        let data_id = cf_data_type();
        let mut out = vec![];
        loop {
            let entry = next(iter);
            if entry == 0 { break; }
            let mut vals = [None; 4];
            for (i, &k) in keys.iter().enumerate() {
                if k.is_null() { continue; }
                let v = prop(entry, k, std::ptr::null(), 0);
                if !v.is_null() {
                    if cf_type(v) == data_id {
                        let n = cf_len(v);
                        if n >= 2 { vals[i] = le16(std::slice::from_raw_parts(cf_ptr(v), n.min(8) as usize)); }
                    }
                    cf_release(v);
                }
            }
            release_io(entry);
            if let (Some(a), Some(b)) = (vals[0], vals[1]) { out.push([a, b, vals[2].unwrap_or(0), vals[3].unwrap_or(0)]); }
        }
        for k in keys { if !k.is_null() { cf_release(k); } }
        release_io(iter);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::le16;
    #[test]
    fn pci_id_bytes() {
        assert_eq!(le16(&[0xf4, 0x1a, 0, 0]), Some(0x1af4));
        assert_eq!(le16(&[0xad, 0x15]), Some(0x15ad));
        assert_eq!(le16(&[0x01]), None);
    }
}
