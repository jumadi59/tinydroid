//! Native macOS window using AppKit, QuartzCore, and CoreGraphics loaded lazily via dlopen.
//! Headless runs (--script, --serve, --program) never load AppKit or CoreGraphics.
//! The framebuffer lives outside mac/heap.rs and releases its physical pages after 1 s of idle.
use super::sock::{self, Sock};
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tinydroid_core::gfx::geom::IRect;

type Id = *mut c_void;
type Sel = *mut c_void;
type Cls = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Pt { x: f64, y: f64 }
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Sz { w: f64, h: f64 }
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect { o: Pt, s: Sz }

const DARK: u32 = 0x0a0f1c;
const LIT: u32 = 0x182443;
const LIGHT: u32 = 0xdbe7ff;
const BUTTONS: i32 = 5;
const BAR_PT: i32 = 40;

/// What happened in the macOS window. Coordinates are in device pixels.
#[derive(Debug, PartialEq)]
pub enum In {
    Touch(i32, f32, f32),
    Wheel(f32, f32, f32, f32, bool),
    Key(i32, i32, i32),
    Text(String),
    Turn,
    Meter,
    Full(bool),
    File(String),
    Link(String),
    Pick,
    Close,
    Lost(IRect),
}

enum Asked { File, Page(String) }

/// Shared CAMetalLayer state for direct zero-readback GPU presentation (`host/src/mac/gl.rs`).
#[derive(Clone, Copy, Default)]
struct GlTarget { layer: usize, w: i32, h: i32, mapped: bool, visible: bool }
static GL: Mutex<GlTarget> = Mutex::new(GlTarget { layer: 0, w: 0, h: 0, mapped: false, visible: false });

/// Native `CAMetalLayer` pointer and physical drawable size `(w, h)` when the window is ready for direct GPU frames.
pub fn place() -> Option<(usize, i32, i32)> {
    let g = *GL.lock().unwrap();
    (g.layer != 0 && g.mapped && g.w > 0 && g.h > 0).then_some((g.layer, g.w, g.h))
}
/// Show or hide the `CAMetalLayer` sublayer without animation.
pub fn show_gl(on: bool) {
    let layer = {
        let mut g = GL.lock().unwrap();
        if g.layer == 0 || g.visible == on { return; }
        g.visible = on;
        g.layer as Id
    };
    let _p = Pool::new();
    unsafe {
        let _: () = msg0(cls(c"CATransaction"), sel(c"begin"));
        let _: () = msg1(cls(c"CATransaction"), sel(c"setDisableActions:"), 1u8);
        let _: () = msg1(layer, sel(c"setHidden:"), (!on) as u8);
        let _: () = msg0(cls(c"CATransaction"), sel(c"commit"));
    }
}
#[cfg(test)]
pub(crate) fn test_metal_layer(w: f64, h: f64) -> Option<usize> {
    load_api().ok()?;
    let _p = Pool::new();
    unsafe {
        let c = cls(c"CAMetalLayer");
        if c.is_null() { return None; }
        let l: Id = msg0(msg0(c, sel(c"alloc")), sel(c"init"));
        if l.is_null() { return None; }
        let _: () = msg1(l, sel(c"setOpaque:"), 1u8);
        let _: () = msg1(l, sel(c"setContentsScale:"), 1.0f64);
        let _: () = msg1(l, sel(c"setDrawableSize:"), Sz { w, h });
        Some(l as usize)
    }
}
#[cfg(test)]
pub(crate) fn release_objc(p: usize) {
    if p == 0 { return; }
    let _p = Pool::new();
    unsafe { let _: () = msg0(p as Id, sel(c"release")); }
}

/// Pending callbacks from Objective-C delegates / view methods into the Rust Window owner.
#[derive(Debug)]
enum Ev { Resize(i32, i32), Full(bool), Mapped(bool), Close, Drop(String), Link(String) }
static PENDING: Mutex<VecDeque<Ev>> = Mutex::new(VecDeque::new());
fn push_ev(e: Ev) { PENDING.lock().unwrap().push_back(e); }

#[derive(Clone, Copy)]
struct Api {
    get_class: unsafe extern "C" fn(*const c_char) -> Cls,
    sel: unsafe extern "C" fn(*const c_char) -> Sel,
    alloc_cls: unsafe extern "C" fn(Cls, *const c_char, usize) -> Cls,
    add_mth: unsafe extern "C" fn(Cls, Sel, *const c_void, *const c_char) -> u8,
    reg_cls: unsafe extern "C" fn(Cls),
    pool_push: unsafe extern "C" fn() -> *mut c_void,
    pool_pop: unsafe extern "C" fn(*mut c_void),
    send: *const c_void,
    #[cfg(target_arch = "x86_64")]
    send_fpret: *const c_void,
    #[cfg(target_arch = "x86_64")]
    send_stret: *const c_void,
    // CoreGraphics
    cg_rgb: unsafe extern "C" fn() -> Id,
    cg_bmp: unsafe extern "C" fn(*mut u8, usize, usize, usize, usize, Id, u32) -> Id,
    cg_img: unsafe extern "C" fn(Id) -> Id,
    cg_release: unsafe extern "C" fn(Id),
    // CoreFoundation (kqueue wakeup inside CFRunLoop)
    cf_release: unsafe extern "C" fn(Id),
    cf_rl_cur: unsafe extern "C" fn() -> Id,
    cf_rl_stop: unsafe extern "C" fn(Id),
    cf_rl_run: unsafe extern "C" fn(Id, f64, u8) -> i32,
    cf_rl_add: unsafe extern "C" fn(Id, Id, Id),
    cf_rl_rem: unsafe extern "C" fn(Id, Id, Id),
    cf_fd_new: unsafe extern "C" fn(Id, i32, u8, unsafe extern "C" fn(Id, usize, *mut c_void), *const c_void) -> Id,
    cf_fd_enable: unsafe extern "C" fn(Id, usize),
    cf_fd_inv: unsafe extern "C" fn(Id),
    cf_fd_src: unsafe extern "C" fn(Id, Id, isize) -> Id,
    cf_def_mode: Id,
    ns_def_mode: Id,
    ns_filenames_pb: Id,
    ns_str_pb: Id,
    ca_linear: Id,
    ca_nearest: Id,
    ca_resize: Id,
}

static mut API: Option<Api> = None;
fn api() -> &'static Api { unsafe { (*(&raw const API)).as_ref().unwrap() } }

fn load_api() -> Result<&'static Api, String> {
    unsafe {
        if let Some(a) = (*(&raw const API)).as_ref() { return Ok(a); }
        let dl = |p: &CStr| { let h = libc::dlopen(p.as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL); if h.is_null() { Err(format!("cannot load {:?}", p)) } else { Ok(h) } };
        let objc = dl(c"/usr/lib/libobjc.A.dylib")?;
        let cf = dl(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")?;
        let _fn = dl(c"/System/Library/Frameworks/Foundation.framework/Foundation")?;
        let cg = dl(c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")?;
        let ca = dl(c"/System/Library/Frameworks/QuartzCore.framework/QuartzCore")?;
        let ak = dl(c"/System/Library/Frameworks/AppKit.framework/AppKit")?;
        macro_rules! sym { ($h:expr, $n:literal) => {{ let p = libc::dlsym($h, $n.as_ptr()); if p.is_null() { return Err(format!("missing symbol {:?}", $n)); } std::mem::transmute(p) }} }
        macro_rules! ptr { ($h:expr, $n:literal) => {{ let p = libc::dlsym($h, $n.as_ptr()); if p.is_null() { std::ptr::null_mut() } else { *(p as *const Id) } }} }
        let a = Api {
            get_class: sym!(objc, c"objc_getClass"),
            sel: sym!(objc, c"sel_registerName"),
            alloc_cls: sym!(objc, c"objc_allocateClassPair"),
            add_mth: sym!(objc, c"class_addMethod"),
            reg_cls: sym!(objc, c"objc_registerClassPair"),
            pool_push: sym!(objc, c"objc_autoreleasePoolPush"),
            pool_pop: sym!(objc, c"objc_autoreleasePoolPop"),
            send: sym!(objc, c"objc_msgSend"),
            #[cfg(target_arch = "x86_64")]
            send_fpret: sym!(objc, c"objc_msgSend_fpret"),
            #[cfg(target_arch = "x86_64")]
            send_stret: sym!(objc, c"objc_msgSend_stret"),
            cg_rgb: sym!(cg, c"CGColorSpaceCreateDeviceRGB"),
            cg_bmp: sym!(cg, c"CGBitmapContextCreate"),
            cg_img: sym!(cg, c"CGBitmapContextCreateImage"),
            cg_release: sym!(cg, c"CGContextRelease"),
            cf_release: sym!(cf, c"CFRelease"),
            cf_rl_cur: sym!(cf, c"CFRunLoopGetCurrent"),
            cf_rl_stop: sym!(cf, c"CFRunLoopStop"),
            cf_rl_run: sym!(cf, c"CFRunLoopRunInMode"),
            cf_rl_add: sym!(cf, c"CFRunLoopAddSource"),
            cf_rl_rem: sym!(cf, c"CFRunLoopRemoveSource"),
            cf_fd_new: sym!(cf, c"CFFileDescriptorCreate"),
            cf_fd_enable: sym!(cf, c"CFFileDescriptorEnableCallBacks"),
            cf_fd_inv: sym!(cf, c"CFFileDescriptorInvalidate"),
            cf_fd_src: sym!(cf, c"CFFileDescriptorCreateRunLoopSource"),
            cf_def_mode: ptr!(cf, c"kCFRunLoopDefaultMode"),
            ns_def_mode: ptr!(_fn, c"NSDefaultRunLoopMode"),
            ns_filenames_pb: ptr!(ak, c"NSFilenamesPboardType"),
            ns_str_pb: ptr!(ak, c"NSPasteboardTypeString"),
            ca_linear: ptr!(ca, c"kCAFilterLinear"),
            ca_nearest: ptr!(ca, c"kCAFilterNearest"),
            ca_resize: ptr!(ca, c"kCAGravityResize"),
        };
        API = Some(a);
        Ok((*(&raw const API)).as_ref().unwrap())
    }
}

/// Is there an active macOS Aqua GUI session that can host a window?
pub fn there() -> bool {
    if std::env::var_os("SSH_CONNECTION").is_some() && std::env::var_os("TINYDROID_WINDOW").is_none() { return false; }
    unsafe {
        let cg = libc::dlopen(c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        let cf = libc::dlopen(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if cg.is_null() || cf.is_null() { return false; }
        let sess = libc::dlsym(cg, c"CGSessionCopyCurrentDictionary".as_ptr());
        let rel = libc::dlsym(cf, c"CFRelease".as_ptr());
        if sess.is_null() || rel.is_null() { return false; }
        let sess: unsafe extern "C" fn() -> Id = std::mem::transmute(sess);
        let rel: unsafe extern "C" fn(Id) = std::mem::transmute(rel);
        let d = sess();
        if d.is_null() { return false; }
        rel(d);
        true
    }
}

struct Pool(*mut c_void);
impl Pool { fn new() -> Pool { Pool(unsafe { (api().pool_push)() }) } }
impl Drop for Pool { fn drop(&mut self) { unsafe { (api().pool_pop)(self.0); } } }

#[inline] unsafe fn cls(n: &CStr) -> Cls { (api().get_class)(n.as_ptr()) }
#[inline] unsafe fn sel(n: &CStr) -> Sel { (api().sel)(n.as_ptr()) }
#[inline] unsafe fn msg0<R>(o: Id, s: Sel) -> R { std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel) -> R>(api().send)(o, s) }
#[inline] unsafe fn msg1<A, R>(o: Id, s: Sel, a: A) -> R { std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel, A) -> R>(api().send)(o, s, a) }
#[inline] unsafe fn msg2<A, B, R>(o: Id, s: Sel, a: A, b: B) -> R { std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel, A, B) -> R>(api().send)(o, s, a, b) }
#[inline] unsafe fn msg3<A, B, C, R>(o: Id, s: Sel, a: A, b: B, c: C) -> R { std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel, A, B, C) -> R>(api().send)(o, s, a, b, c) }
#[inline] unsafe fn msg4<A, B, C, D, R>(o: Id, s: Sel, a: A, b: B, c: C, d: D) -> R { std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel, A, B, C, D) -> R>(api().send)(o, s, a, b, c, d) }
#[inline]
unsafe fn msg_f64(o: Id, s: Sel) -> f64 {
    #[cfg(target_arch = "x86_64")]
    { std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel) -> f64>(api().send_fpret)(o, s) }
    #[cfg(target_arch = "aarch64")]
    { std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel) -> f64>(api().send)(o, s) }
}
#[inline]
unsafe fn msg_rect(o: Id, s: Sel) -> Rect {
    #[cfg(target_arch = "x86_64")]
    { std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel) -> Rect>(api().send_stret)(o, s) }
    #[cfg(target_arch = "aarch64")]
    { std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel) -> Rect>(api().send)(o, s) }
}

unsafe fn nsstr(s: &str) -> Id {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    msg1(cls(c"NSString"), sel(c"stringWithUTF8String:"), c.as_ptr())
}
unsafe fn from_nsstr(o: Id) -> String {
    if o.is_null() { return String::new(); }
    let p: *const c_char = msg0(o, sel(c"UTF8String"));
    if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
}

// ---- Objective-C delegate and drag-drop view callbacks ----
unsafe extern "C" fn win_should_close(_: Id, _: Sel, _: Id) -> u8 { push_ev(Ev::Close); 0 }
unsafe extern "C" fn win_did_resize(_: Id, _: Sel, n: Id) {
    let w: Id = msg0(n, sel(c"object"));
    let v: Id = msg0(w, sel(c"contentView"));
    if !v.is_null() { let b = msg_rect(v, sel(c"bounds")); push_ev(Ev::Resize(b.s.w.round() as i32, b.s.h.round() as i32)); }
}
unsafe extern "C" fn win_enter_full(_: Id, _: Sel, _: Id) { push_ev(Ev::Full(true)); }
unsafe extern "C" fn win_exit_full(_: Id, _: Sel, _: Id) { push_ev(Ev::Full(false)); }
unsafe extern "C" fn win_mini(_: Id, _: Sel, _: Id) { push_ev(Ev::Mapped(false)); }
unsafe extern "C" fn win_demini(_: Id, _: Sel, _: Id) { push_ev(Ev::Mapped(true)); }
unsafe extern "C" fn app_quit(_: Id, _: Sel, _: Id) { push_ev(Ev::Close); }
unsafe extern "C" fn app_should_term(_: Id, _: Sel, _: Id) -> usize { push_ev(Ev::Close); 0 /* NSTerminateCancel */ }
unsafe extern "C" fn app_get_url(_: Id, _: Sel, ev: Id, _rep: Id) {
    let d: Id = msg1(ev, sel(c"paramDescriptorForKeyword:"), u32::from_be_bytes(*b"----"));
    if !d.is_null() {
        let s = from_nsstr(msg0(d, sel(c"stringValue")));
        if !s.is_empty() { push_ev(Ev::Link(s)); }
    }
}
unsafe extern "C" fn view_accepts_first(_: Id, _: Sel) -> u8 { 1 }
unsafe extern "C" fn view_drag_enter(_: Id, _: Sel, _: Id) -> usize { 1 /* NSDragOperationCopy */ }
unsafe extern "C" fn view_drag_drop(_: Id, _: Sel, info: Id) -> u8 {
    let pb: Id = msg0(info, sel(c"draggingPasteboard"));
    if pb.is_null() || api().ns_filenames_pb.is_null() { return 0; }
    let arr: Id = msg1(pb, sel(c"propertyListForType:"), api().ns_filenames_pb);
    if arr.is_null() { return 0; }
    let n: usize = msg0(arr, sel(c"count"));
    for i in 0..n.min(100) {
        let item: Id = msg1(arr, sel(c"objectAtIndex:"), i);
        let p = from_nsstr(item);
        if !p.is_empty() { push_ev(Ev::Drop(p)); }
    }
    (n > 0) as u8
}

unsafe fn register_classes() {
    let a = api();
    if (a.get_class)(c"TinydroidDelegate".as_ptr()).is_null() {
        let c = (a.alloc_cls)(cls(c"NSObject"), c"TinydroidDelegate".as_ptr(), 0);
        for (s, f, sig) in [
            (c"windowShouldClose:", win_should_close as *const c_void, c"c@:@"),
            (c"windowDidResize:", win_did_resize as *const c_void, c"v@:@"),
            (c"windowDidEnterFullScreen:", win_enter_full as *const c_void, c"v@:@"),
            (c"windowDidExitFullScreen:", win_exit_full as *const c_void, c"v@:@"),
            (c"windowDidMiniaturize:", win_mini as *const c_void, c"v@:@"),
            (c"windowDidDeminiaturize:", win_demini as *const c_void, c"v@:@"),
            (c"tinydroidQuit:", app_quit as *const c_void, c"v@:@"),
            (c"applicationShouldTerminate:", app_should_term as *const c_void, c"Q@:@"),
            (c"handleGetURLEvent:withReplyEvent:", app_get_url as *const c_void, c"v@:@@"),
        ] { (a.add_mth)(c, sel(s), f, sig.as_ptr()); }
        (a.reg_cls)(c);
    }
    if (a.get_class)(c"TinydroidView".as_ptr()).is_null() {
        let c = (a.alloc_cls)(cls(c"NSView"), c"TinydroidView".as_ptr(), 0);
        (a.add_mth)(c, sel(c"acceptsFirstResponder"), view_accepts_first as *const c_void, c"c@:".as_ptr());
        (a.add_mth)(c, sel(c"draggingEntered:"), view_drag_enter as *const c_void, c"Q@:@".as_ptr());
        (a.add_mth)(c, sel(c"performDragOperation:"), view_drag_drop as *const c_void, c"c@:@".as_ptr());
        (a.reg_cls)(c);
    }
}

/// Framebuffer allocated outside mac/heap.rs: gives its pages back to XNU after 1 s of idle.
struct Frame { at: *mut u8, len: usize, full: bool }
impl Frame {
    fn new(len: usize) -> Option<Frame> {
        let at = super::page::own(len);
        (!at.is_null()).then_some(Frame { at, len, full: false })
    }
    fn row(&mut self, at: usize, n: usize) -> &mut [u8] {
        assert!(at + n <= self.len);
        self.full = true;
        unsafe { std::slice::from_raw_parts_mut(self.at.add(at), n) }
    }
    fn rest(&mut self) { if std::mem::take(&mut self.full) { super::page::blank(self.at as usize, self.len); } }
}
impl Drop for Frame { fn drop(&mut self) { super::page::give(self.at, self.len); } }

unsafe extern "C" fn wake_runloop(_fd: Id, _types: usize, _info: *mut c_void) {
    (api().cf_rl_stop)((api().cf_rl_cur)());
}

pub struct Window {
    app: Id, wnd: Id, view: Id, pic: Id, gl_layer: Id, bar_layer: Id, delegate: Id, cs: Id,
    frame: Option<Frame>,
    /// Content size in points, device size in pixels, picture rect in points (top-left origin), bar height in points, Retina scale
    size: (i32, i32), dev: (i32, i32), at: IRect, bar: i32, scale: f64,
    mapped: bool, big: bool, up: bool, hover: i32, shown: bool, wish: bool, stale: bool, need_full: bool, zoom: f32,
    saved_origin: Option<(f64, f64)>,
    last: Instant,
    down: bool, held: Vec<(u16, i32)>, typing: bool, title: String,
    asked: Option<(std::process::Child, Asked)>,
    pub inputs: Vec<In>, pub say: Option<String>, pub gone: bool,
}

impl Window {
    pub fn new() -> Result<Window, String> {
        load_api()?;
        let _p = Pool::new();
        unsafe {
            register_classes();
            let app: Id = msg0(cls(c"NSApplication"), sel(c"sharedApplication"));
            if app.is_null() { return Err("NSApplication unavailable".into()); }
            let _: u8 = msg1(app, sel(c"setActivationPolicy:"), 0isize);
            let delegate: Id = msg0(msg0(cls(c"TinydroidDelegate"), sel(c"alloc")), sel(c"init"));
            let _: () = msg1(app, sel(c"setDelegate:"), delegate);
            // Register Apple Event handler for custom URL schemes (kAEGetURL / 'GURL')
            let aem: Id = msg0(cls(c"NSAppleEventManager"), sel(c"sharedAppleEventManager"));
            if !aem.is_null() {
                let gurl = u32::from_be_bytes(*b"GURL");
                let _: () = msg4(aem, sel(c"setEventHandler:andSelector:forEventClass:andEventID:"), delegate, sel(c"handleGetURLEvent:withReplyEvent:"), gurl, gurl);
            }
            // Minimal menu bar with Cmd+Q wired to clean In::Close
            let main_menu: Id = msg0(msg0(cls(c"NSMenu"), sel(c"alloc")), sel(c"init"));
            let app_item: Id = msg0(msg0(cls(c"NSMenuItem"), sel(c"alloc")), sel(c"init"));
            let _: () = msg1(main_menu, sel(c"addItem:"), app_item);
            let sub: Id = msg0(msg0(cls(c"NSMenu"), sel(c"alloc")), sel(c"init"));
            let quit: Id = msg3(msg0(cls(c"NSMenuItem"), sel(c"alloc")), sel(c"initWithTitle:action:keyEquivalent:"), nsstr("Quit Tinydroid"), sel(c"tinydroidQuit:"), nsstr("q"));
            let _: () = msg1(quit, sel(c"setTarget:"), delegate);
            let _: () = msg1(sub, sel(c"addItem:"), quit);
            let _: () = msg1(app_item, sel(c"setSubmenu:"), sub);
            let _: () = msg1(app, sel(c"setMainMenu:"), main_menu);
            let _: () = msg0(app, sel(c"finishLaunching"));
            let cs = (api().cg_rgb)();
            let scale = Self::screen_scale();
            Ok(Window {
                app, wnd: std::ptr::null_mut(), view: std::ptr::null_mut(), pic: std::ptr::null_mut(), gl_layer: std::ptr::null_mut(), bar_layer: std::ptr::null_mut(), delegate, cs,
                frame: None, size: (0, 0), dev: (0, 0), at: IRect::default(), bar: BAR_PT, scale,
                mapped: true, big: false, up: false, hover: -1, shown: false, wish: false, stale: true, need_full: false, zoom: 1., saved_origin: None,
                last: Instant::now(), down: false, held: vec![], typing: false, title: String::new(),
                asked: None, inputs: vec![], say: None, gone: false,
            })
        }
    }
    unsafe fn screen_scale() -> f64 {
        let scr: Id = msg0(cls(c"NSScreen"), sel(c"mainScreen"));
        if scr.is_null() { 1.0 } else { msg_f64(scr, sel(c"backingScaleFactor")).clamp(1.0, 4.0) }
    }
    /// Usable visible frame of the main display in points: (origin_x, origin_y, width, height).
    fn room(&self) -> (f64, f64, i32, i32) {
        let _p = Pool::new();
        unsafe {
            let scr: Id = msg0(cls(c"NSScreen"), sel(c"mainScreen"));
            if scr.is_null() { return (100., 100., 1280, 800); }
            let r = msg_rect(scr, sel(c"visibleFrame"));
            (r.o.x, r.o.y, (r.s.w as i32).max(320), (r.s.h as i32).max(320))
        }
    }
    /// Biggest standard Android screen that fits nicely on this display (using Retina physical pixels).
    pub fn fit(&mut self) -> (i32, i32, i32) {
        let (_, _, rw, rh) = self.room();
        let (pw, ph) = ((rw as f64 * self.scale) as i32, ((rh - self.bar - 32).max(200) as f64 * self.scale) as i32);
        [(720, 1280, 320), (600, 1066, 266), (540, 960, 240), (480, 854, 213), (432, 768, 192)]
            .into_iter().find(|s| s.0 <= pw && s.1 <= ph).unwrap_or((360, 640, 160))
    }
    pub fn open(&mut self, w: i32, h: i32) {
        let _p = Pool::new();
        self.dev = (w, h);
        let (rx, ry, rw, rh) = self.room();
        if self.zoom <= 0. || self.saved_origin.is_none() {
            let nat = (1.0 / self.scale) as f32;
            let cap = (rw as f32 / w as f32).min(((rh - self.bar - 32).max(200)) as f32 / h as f32);
            self.zoom = cap.min(nat.max(0.5)).clamp(0.1, 1.5);
        }
        let cw = ((w as f32 * self.zoom).round() as i32).clamp(200, rw);
        let ch = ((h as f32 * self.zoom).round() as i32 + self.bar).clamp(200, rh);
        let (ox, oy) = self.saved_origin.unwrap_or((rx + ((rw - cw) / 2) as f64, ry + ((rh - ch) / 2) as f64));
        unsafe {
            let r = Rect { o: Pt { x: ox, y: oy }, s: Sz { w: cw as f64, h: ch as f64 } };
            let wnd: Id = msg4(msg0(cls(c"NSWindow"), sel(c"alloc")), sel(c"initWithContentRect:styleMask:backing:defer:"), r, 15usize, 2usize, 0u8);
            let _: () = msg1(wnd, sel(c"setDelegate:"), self.delegate);
            let _: () = msg1(wnd, sel(c"setAcceptsMouseMovedEvents:"), 1u8);
            let _: () = msg1(wnd, sel(c"setReleasedWhenClosed:"), 0u8);
            let _: () = msg1(wnd, sel(c"setContentMinSize:"), Sz { w: 200., h: 200. });
            // Dark titlebar matching Tinydroid's dark bar
            let app_dark: Id = msg1(cls(c"NSAppearance"), sel(c"appearanceNamed:"), nsstr("NSAppearanceNameDarkAqua"));
            if !app_dark.is_null() { let _: () = msg1(wnd, sel(c"setAppearance:"), app_dark); }
            let bg: Id = msg4(cls(c"NSColor"), sel(c"colorWithSRGBRed:green:blue:alpha:"), 10. / 255., 15. / 255., 28. / 255., 1.0f64);
            if !bg.is_null() { let _: () = msg1(wnd, sel(c"setBackgroundColor:"), bg); }
            let view: Id = msg1(msg0(cls(c"TinydroidView"), sel(c"alloc")), sel(c"initWithFrame:"), Rect { o: Pt::default(), s: r.s });
            let _: () = msg1(view, sel(c"setWantsLayer:"), 1u8);
            if !api().ns_filenames_pb.is_null() {
                let arr: Id = msg1(cls(c"NSArray"), sel(c"arrayWithObject:"), api().ns_filenames_pb);
                let _: () = msg1(view, sel(c"registerForDraggedTypes:"), arr);
            }
            let _: () = msg1(wnd, sel(c"setContentView:"), view);
            let root: Id = msg0(view, sel(c"layer"));
            let pic: Id = msg0(cls(c"CALayer"), sel(c"layer"));
            let metal_cls = cls(c"CAMetalLayer");
            let gl_layer: Id = if metal_cls.is_null() { std::ptr::null_mut() } else { msg0(metal_cls, sel(c"layer")) };
            let bar_layer: Id = msg0(cls(c"CALayer"), sel(c"layer"));
            if !api().ca_resize.is_null() {
                let _: () = msg1(pic, sel(c"setContentsGravity:"), api().ca_resize);
                if !gl_layer.is_null() { let _: () = msg1(gl_layer, sel(c"setContentsGravity:"), api().ca_resize); }
                let _: () = msg1(bar_layer, sel(c"setContentsGravity:"), api().ca_resize);
            }
            let _: () = msg1(root, sel(c"addSublayer:"), pic);
            if !gl_layer.is_null() {
                let _: () = msg1(gl_layer, sel(c"setOpaque:"), 1u8);
                let _: () = msg1(gl_layer, sel(c"setHidden:"), 1u8);
                let _: () = msg1(gl_layer, sel(c"setPresentsWithTransaction:"), 0u8);
                let _: () = msg1(root, sel(c"addSublayer:"), gl_layer);
            }
            let _: () = msg1(root, sel(c"addSublayer:"), bar_layer);
            self.wnd = wnd;
            self.view = view;
            self.pic = pic;
            self.gl_layer = gl_layer;
            self.bar_layer = bar_layer;
            self.size = (cw, ch);
            self.scale = msg_f64(wnd, sel(c"backingScaleFactor")).clamp(1.0, 4.0);
            self.named("Tinydroid");
            self.layout();
            self.draw_bar();
            let _: () = msg1(wnd, sel(c"makeFirstResponder:"), view);
            let _: () = msg1(wnd, sel(c"makeKeyAndOrderFront:"), std::ptr::null_mut::<c_void>());
            let _: () = msg1(self.app, sel(c"activateIgnoringOtherApps:"), 1u8);
        }
        if self.wish && !self.big { self.fill(true); }
    }
    /// Save window geometry across `again()` (exec) and close cleanly.
    pub fn keep(&mut self) -> String {
        super::gl::hide();
        *GL.lock().unwrap() = GlTarget::default();
        let _p = Pool::new();
        let (mut ox, mut oy) = self.saved_origin.unwrap_or((100., 100.));
        if !self.wnd.is_null() {
            unsafe {
                let f = msg_rect(self.wnd, sel(c"frame"));
                (ox, oy) = (f.o.x, f.o.y);
                let _: () = msg1(self.wnd, sel(c"orderOut:"), std::ptr::null_mut::<c_void>());
            }
        }
        self.frame = None;
        format!("mac,{ox:.0},{oy:.0},{:.4},{}", self.zoom, self.big as u8)
    }
    pub fn resume(s: &str) -> Option<Window> {
        let mut v = s.strip_prefix("mac,")?.split(',');
        let ox: f64 = v.next()?.parse().ok()?;
        let oy: f64 = v.next()?.parse().ok()?;
        let zoom: f32 = v.next()?.parse().ok()?;
        let full: u8 = v.next()?.parse().ok()?;
        let mut w = Window::new().ok()?;
        w.saved_origin = Some((ox, oy));
        w.zoom = zoom.clamp(0.1, 2.0);
        w.wish = full != 0;
        Some(w)
    }
    pub fn become_(&mut self, w: i32, h: i32) {
        if self.wnd.is_null() { self.open(w, h); }
        self.inputs.push(In::Lost(self.whole()));
    }
    fn whole(&self) -> IRect { IRect::new(0, 0, self.dev.0, self.dev.1) }
    fn bar_top(&self) -> i32 { self.size.1 - if self.big && !self.up { 0 } else { self.bar } }
    fn layout(&mut self) {
        let (w, h) = (self.size.0.max(1), if self.big { self.size.1 } else { self.size.1 - self.bar }.max(1));
        let (dw, dh) = (self.dev.0.max(1), self.dev.1.max(1));
        let k = (w as f32 / dw as f32).min(h as f32 / dh as f32);
        let (pw, ph) = (((dw as f32 * k).round() as i32).clamp(1, w), ((dh as f32 * k).round() as i32).clamp(1, h));
        let (l, t) = ((w - pw) / 2, (h - ph) / 2);
        self.at = IRect::new(l, t, l + pw, t + ph);
        if self.pic.is_null() { return; }
        let _p = Pool::new();
        unsafe {
            let _: () = msg0(cls(c"CATransaction"), sel(c"begin"));
            let _: () = msg1(cls(c"CATransaction"), sel(c"setDisableActions:"), 1u8);
            // Non-flipped view: y = 0 is bottom of contentView
            let pic_r = Rect { o: Pt { x: l as f64, y: (self.size.1 - self.at.b) as f64 }, s: Sz { w: pw as f64, h: ph as f64 } };
            let _: () = msg1(self.pic, sel(c"setFrame:"), pic_r);
            let (gx, gy) = (((pw as f64 * self.scale).round() as i32).max(1), ((ph as f64 * self.scale).round() as i32).max(1));
            if !self.gl_layer.is_null() {
                let _: () = msg1(self.gl_layer, sel(c"setFrame:"), pic_r);
                let _: () = msg1(self.gl_layer, sel(c"setContentsScale:"), self.scale);
                let _: () = msg1(self.gl_layer, sel(c"setDrawableSize:"), Sz { w: gx as f64, h: gy as f64 });
            }
            let exact = (gx == dw) && (gy == dh);
            let filt = if exact { api().ca_nearest } else { api().ca_linear };
            if !filt.is_null() {
                let _: () = msg1(self.pic, sel(c"setMagnificationFilter:"), filt);
                let _: () = msg1(self.pic, sel(c"setMinificationFilter:"), filt);
            }
            let show_bar = !self.big || self.up;
            let bar_r = Rect { o: Pt { x: 0., y: 0. }, s: Sz { w: self.size.0 as f64, h: if show_bar { self.bar as f64 } else { 0. } } };
            let _: () = msg1(self.bar_layer, sel(c"setFrame:"), bar_r);
            let _: () = msg1(self.bar_layer, sel(c"setHidden:"), (!show_bar) as u8);
            let _: () = msg0(cls(c"CATransaction"), sel(c"commit"));
            let mut g = GL.lock().unwrap();
            g.layer = self.gl_layer as usize;
            g.w = gx;
            g.h = gy;
            g.mapped = self.mapped;
        }
    }
    /// Render the 5-button dark toolbar into `bar_layer` at Retina resolution.
    fn draw_bar(&mut self) {
        if self.bar_layer.is_null() || (self.big && !self.up) { return; }
        let sc = self.scale.round().clamp(1., 3.) as usize;
        let (bw, bh) = ((self.size.0.max(1) as usize) * sc, (self.bar.max(1) as usize) * sc);
        let mut px = vec![0u8; bw * bh * 4];
        let rgba = |c: u32| [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255];
        for i in 0..BUTTONS {
            let (l, r) = (bw * i as usize / BUTTONS as usize, bw * (i + 1) as usize / BUTTONS as usize);
            let bg = rgba(if self.hover == i { LIT } else { DARK });
            for y in 0..bh {
                for x in l..r { px[(y * bw + x) * 4..(y * bw + x) * 4 + 4].copy_from_slice(&bg); }
            }
            let (cx, cy, k, thick) = (((l + r) / 2) as i32, (bh / 2) as i32, (bh as i32 * 8 / 44).max(4), sc as i32);
            let fg = rgba(LIGHT);
            let mut seg = |a: (i32, i32), b: (i32, i32)| {
                let (x0, y0, x1, y1) = (cx + a.0 * k / 8, cy + a.1 * k / 8, cx + b.0 * k / 8, cy + b.1 * k / 8);
                let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
                for s in 0..=steps {
                    let (x, y) = (x0 + (x1 - x0) * s / steps, y0 + (y1 - y0) * s / steps);
                    for dy in -thick / 2..=(thick - 1) / 2 {
                        for dx in -thick / 2..=(thick - 1) / 2 {
                            let (pxx, pyy) = (x + dx, y + dy);
                            if pxx >= 0 && pyy >= 0 && (pxx as usize) < bw && (pyy as usize) < bh {
                                let o = (pyy as usize * bw + pxx as usize) * 4;
                                px[o..o + 4].copy_from_slice(&fg);
                            }
                        }
                    }
                }
            };
            let mut poly = |v: &[(i32, i32)]| for w in v.windows(2) { seg(w[0], w[1]); };
            match i {
                0 => poly(&[(4, -8), (-5, 0), (4, 8)]),
                1 => poly(&[(-9, 0), (0, -8), (9, 0), (6, 0), (6, 8), (-6, 8), (-6, 0), (-9, 0)]),
                2 => { seg((0, -8), (0, 8)); seg((-8, 0), (8, 0)); }
                3 => { poly(&[(-3, -9), (-9, -3), (3, 9), (9, 3), (-3, -9)]); poly(&[(3, -9), (9, -9), (9, -3)]); }
                _ => for (a, b) in [(-1, -1), (1, -1), (1, 1), (-1, 1)] { poly(&[(a * 3, b * 8), (a * 8, b * 8), (a * 8, b * 3)]); },
            }
        }
        let _p = Pool::new();
        unsafe {
            let ctx = (api().cg_bmp)(px.as_mut_ptr(), bw, bh, 8, bw * 4, self.cs, 5 | 0x4000);
            if ctx.is_null() { return; }
            let img = (api().cg_img)(ctx);
            (api().cg_release)(ctx);
            if !img.is_null() {
                let _: () = msg0(cls(c"CATransaction"), sel(c"begin"));
                let _: () = msg1(cls(c"CATransaction"), sel(c"setDisableActions:"), 1u8);
                let _: () = msg1(self.bar_layer, sel(c"setContents:"), img);
                let _: () = msg0(cls(c"CATransaction"), sel(c"commit"));
                (api().cf_release)(img);
            }
        }
    }
    fn point(&self, x: i32, y: i32) -> (f32, f32) {
        let a = self.at;
        ((x - a.l) as f32 * self.dev.0 as f32 / a.w().max(1) as f32, (y - a.t) as f32 * self.dev.1 as f32 / a.h().max(1) as f32)
    }

    // ---- picture ----
    pub fn ready(&self) -> bool { self.mapped }
    pub fn turned(&mut self, w: i32, h: i32) {
        if self.dev == (w, h) { return; }
        self.dev = (w, h);
        self.frame = None;
        self.stale = true;
        self.need_full = false;
        self.inputs.push(In::Lost(self.whole()));
        if !self.big && !self.wnd.is_null() {
            let (_, _, rw, rh) = self.room();
            let k = self.zoom.min(rw as f32 / w as f32).min(((rh - self.bar - 32).max(200)) as f32 / h as f32).max(0.1);
            let (cw, ch) = (((w as f32 * k).round() as i32).max(200), ((h as f32 * k).round() as i32 + self.bar).max(200));
            let _p = Pool::new();
            unsafe { let _: () = msg1(self.wnd, sel(c"setContentSize:"), Sz { w: cw as f64, h: ch as f64 }); }
            self.size = (cw, ch);
        }
        self.layout();
        self.draw_bar();
    }
    fn frame(&mut self) -> bool {
        let n = (self.dev.0 * self.dev.1) as usize * 4;
        if self.frame.as_ref().is_some_and(|f| f.len >= n) { return true; }
        self.frame = Frame::new(n);
        self.stale = true;
        self.need_full = false;
        self.frame.is_some()
    }
    fn blank_frame(&mut self) {
        if let Some(f) = &mut self.frame {
            if f.full {
                f.rest();
                self.stale = true;
                self.need_full = false;
            }
        }
    }
    pub fn show(&mut self, all: &IRect, part: &IRect, px: &[u8], stride: usize, more: bool) {
        let (w, h) = self.dev;
        if part.empty() || part.l < 0 || part.t < 0 || part.r > w || part.b > h || !self.frame() { return; }
        let full = all.l <= 0 && all.t <= 0 && all.r >= w && all.b >= h;
        // CALayer.contents replaces the whole image, so never present a partial damage rect over a blanked buffer
        if self.stale && !full {
            if !std::mem::replace(&mut self.need_full, true) { self.inputs.push(In::Lost(self.whole())); }
            return;
        }
        let n = part.w() as usize;
        let f = self.frame.as_mut().unwrap();
        for (y, l) in px.chunks_exact(stride).take(part.h() as usize).enumerate() {
            let to = f.row(((part.t as usize + y) * w as usize + part.l as usize) * 4, n * 4);
            if stride >= n * 4 {
                to.copy_from_slice(&l[..n * 4]);
            } else {
                for (t, p) in to.chunks_exact_mut(4).zip(l.chunks_exact(2)) {
                    t.copy_from_slice(&tinydroid_core::gfx::paint::from565(p[0] as u32 | (p[1] as u32) << 8).to_le_bytes());
                }
            }
        }
        if full && part.b >= all.b { self.stale = false; self.need_full = false; }
        if part.b < all.b || more { return; }
        self.last = Instant::now();
        self.present();
        if !std::mem::replace(&mut self.shown, true) && self.wish != self.big { self.fill(self.wish); }
    }
    fn present(&mut self) {
        super::gl::hide();
        if self.pic.is_null() { return; }
        let Some(f) = &self.frame else { return };
        let (w, h) = (self.dev.0 as usize, self.dev.1 as usize);
        let _p = Pool::new();
        unsafe {
            // kCGImageAlphaNoneSkipLast (5) | kCGBitmapByteOrder32Big (0x4000): RGBA8888 directly without R/B swap
            let ctx = (api().cg_bmp)(f.at, w, h, 8, w * 4, self.cs, 5 | 0x4000);
            if ctx.is_null() { return; }
            let img = (api().cg_img)(ctx);
            (api().cg_release)(ctx);
            if !img.is_null() {
                let _: () = msg0(cls(c"CATransaction"), sel(c"begin"));
                let _: () = msg1(cls(c"CATransaction"), sel(c"setDisableActions:"), 1u8);
                let _: () = msg1(self.pic, sel(c"setContents:"), img);
                let _: () = msg0(cls(c"CATransaction"), sel(c"commit"));
                (api().cf_release)(img);
            }
        }
    }
    fn calm(&mut self) { if !self.mapped || self.last.elapsed() > Duration::from_secs(5) { self.blank_frame(); } }

    // ---- events & sleep ----
    pub fn rest(&self) -> u64 {
        if !self.inputs.is_empty() { 0 }
        else if self.asked.is_some() { 300_000_000 }
        else if self.frame.as_ref().is_some_and(|f| f.full) { 5_000_000_000 }
        else { u64::MAX }
    }
    /// Sleep in NSApp's CFRunLoop while simultaneously watching kqueue sockets (bell, hands, adb, console).
    pub fn sleep(&self, ns: u64, more: Vec<(Sock, bool)>) {
        if ns == 0 { return; }
        let (b, h) = (sock::bell_fd(), sock::hands_fd());
        tinydroid_core::hands::sleep(|| {
            let _p = Pool::new();
            unsafe {
                let kq = libc::kqueue();
                let mut cfd: Id = std::ptr::null_mut();
                let mut src: Id = std::ptr::null_mut();
                let rl = (api().cf_rl_cur)();
                if kq >= 0 {
                    let ev = |id: usize, flt: i16| libc::kevent { ident: id, filter: flt, flags: libc::EV_ADD, fflags: 0, data: 0, udata: std::ptr::null_mut() };
                    for &(s, w) in &more {
                        let c = ev(s as usize, libc::EVFILT_READ);
                        libc::kevent(kq, &c, 1, std::ptr::null_mut(), 0, std::ptr::null());
                        if w { let c = ev(s as usize, libc::EVFILT_WRITE); libc::kevent(kq, &c, 1, std::ptr::null_mut(), 0, std::ptr::null()); }
                    }
                    if b >= 0 { let c = ev(b as usize, libc::EVFILT_READ); libc::kevent(kq, &c, 1, std::ptr::null_mut(), 0, std::ptr::null()); }
                    if h >= 0 { let c = ev(h as usize, libc::EVFILT_READ); libc::kevent(kq, &c, 1, std::ptr::null_mut(), 0, std::ptr::null()); }
                    cfd = (api().cf_fd_new)(std::ptr::null_mut(), kq, 0, wake_runloop, std::ptr::null());
                    if !cfd.is_null() {
                        (api().cf_fd_enable)(cfd, 1 /* kCFFileDescriptorReadCallBack */);
                        src = (api().cf_fd_src)(std::ptr::null_mut(), cfd, 0);
                        if !src.is_null() { (api().cf_rl_add)(rl, src, api().cf_def_mode); }
                    }
                }
                let secs = (ns as f64 / 1e9).clamp(0.0001, 1.0);
                let _ = (api().cf_rl_run)(api().cf_def_mode, secs, 1);
                if !src.is_null() { (api().cf_rl_rem)(rl, src, api().cf_def_mode); (api().cf_release)(src); }
                if !cfd.is_null() { (api().cf_fd_inv)(cfd); (api().cf_release)(cfd); }
                if kq >= 0 { libc::close(kq); }
                sock::drain_hands();
            }
        });
    }
    pub fn pump(&mut self) {
        let _p = Pool::new();
        unsafe {
            loop {
                let ev: Id = msg4(self.app, sel(c"nextEventMatchingMask:untilDate:inMode:dequeue:"), u64::MAX, std::ptr::null_mut::<c_void>(), api().ns_def_mode, 1u8);
                if ev.is_null() { break; }
                let kind: usize = msg0(ev, sel(c"type"));
                match kind {
                    1 => self.mouse_down(ev, 1),   // LeftMouseDown
                    2 => self.mouse_up(ev),        // LeftMouseUp
                    3 => self.mouse_down(ev, 3),   // RightMouseDown
                    5 => self.mouse_moved(ev),     // MouseMoved
                    6 if self.down => self.mouse_moved(ev), // LeftMouseDragged inside screen
                    10 => self.key_down(ev),       // KeyDown
                    11 => self.key_up(ev),         // KeyUp
                    12 => self.flags_changed(ev),  // FlagsChanged
                    22 => self.scroll_wheel(ev),   // ScrollWheel
                    _ => { let _: () = msg1(self.app, sel(c"sendEvent:"), ev); }
                }
            }
        }
        while let Some(e) = PENDING.lock().unwrap().pop_front() {
            match e {
                Ev::Close => self.inputs.push(In::Close),
                Ev::Mapped(m) => { self.mapped = m; GL.lock().unwrap().mapped = m; if !m { super::gl::hide(); self.release(); self.blank_frame(); } else { self.inputs.push(In::Lost(self.whole())); } }
                Ev::Full(on) => {
                    if std::mem::replace(&mut self.big, on) != on {
                        self.up = false;
                        self.inputs.push(In::Full(on));
                        self.layout();
                        self.draw_bar();
                        self.inputs.push(In::Lost(self.whole()));
                    }
                }
                Ev::Resize(w, h) => {
                    if (w, h) != self.size && w > 0 && h > 0 {
                        self.size = (w, h);
                        if !self.wnd.is_null() { self.scale = unsafe { msg_f64(self.wnd, sel(c"backingScaleFactor")).clamp(1.0, 4.0) }; }
                        self.layout();
                        if !self.big { self.zoom = (self.at.w() as f32 / self.dev.0.max(1) as f32).clamp(0.1, 2.0); }
                        self.draw_bar();
                        self.inputs.push(In::Lost(self.whole()));
                    }
                }
                Ev::Drop(p) => self.inputs.push(In::File(p)),
                Ev::Link(u) => self.inputs.push(In::Link(u)),
            }
        }
        self.answered();
        self.calm();
    }
    unsafe fn ev_xy(&self, ev: Id) -> (i32, i32) {
        let p: Pt = msg0(ev, sel(c"locationInWindow"));
        let v: Pt = if self.view.is_null() { p } else { msg2(self.view, sel(c"convertPoint:fromView:"), p, std::ptr::null_mut::<c_void>()) };
        (v.x.round() as i32, self.size.1 - v.y.round() as i32)
    }
    unsafe fn mouse_down(&mut self, ev: Id, b: u8) {
        let w: Id = msg0(ev, sel(c"window"));
        if w != self.wnd { let _: () = msg1(self.app, sel(c"sendEvent:"), ev); return; }
        let (x, y) = self.ev_xy(ev);
        if y < 0 || y > self.size.1 || x < 0 || x > self.size.0 { let _: () = msg1(self.app, sel(c"sendEvent:"), ev); return; }
        if b == 3 { self.stroke(4); return; }
        if y >= self.bar_top() {
            match x * BUTTONS / self.size.0.max(1) {
                0 => self.stroke(4),
                1 => self.stroke(3),
                2 => self.inputs.push(In::Pick),
                3 => self.inputs.push(In::Turn),
                _ => self.fill(!self.big),
            }
            return;
        }
        let p = self.point(x, y);
        if p.0 >= 0. && p.1 >= 0. && p.0 < self.dev.0 as f32 && p.1 < self.dev.1 as f32 {
            self.down = true;
            self.inputs.push(In::Touch(0, p.0, p.1));
        }
    }
    unsafe fn mouse_up(&mut self, ev: Id) {
        if std::mem::take(&mut self.down) {
            let (x, y) = self.ev_xy(ev);
            let p = self.point(x, y);
            self.inputs.push(In::Touch(1, p.0, p.1));
        } else {
            let _: () = msg1(self.app, sel(c"sendEvent:"), ev);
        }
    }
    unsafe fn mouse_moved(&mut self, ev: Id) {
        let (x, y) = self.ev_xy(ev);
        if self.down {
            let p = self.point(x, y);
            if let Some(In::Touch(2, a, b)) = self.inputs.last_mut() { (*a, *b) = p; }
            else { self.inputs.push(In::Touch(2, p.0, p.1)); }
            return;
        }
        if self.big {
            if y >= self.size.1 - 3 && y <= self.size.1 { self.raise(true); }
            else if y < self.size.1 - self.bar { self.raise(false); }
        }
        let h = if y >= self.bar_top() && y <= self.size.1 && x >= 0 && x < self.size.0 { (x * BUTTONS / self.size.0.max(1)).clamp(0, BUTTONS - 1) } else { -1 };
        if std::mem::replace(&mut self.hover, h) != h { self.draw_bar(); }
        let _: () = msg1(self.app, sel(c"sendEvent:"), ev);
    }
    unsafe fn scroll_wheel(&mut self, ev: Id) {
        let (x, y) = self.ev_xy(ev);
        let p = self.point(x, y);
        if p.0 < 0. || p.1 < 0. || p.0 >= self.dev.0 as f32 || p.1 >= self.dev.1 as f32 { return; }
        let precise: u8 = msg0(ev, sel(c"hasPreciseScrollingDeltas"));
        let (dx, dy) = (msg_f64(ev, sel(c"scrollingDeltaX")) as f32, msg_f64(ev, sel(c"scrollingDeltaY")) as f32);
        let scale = if precise != 0 { self.dev.0 as f32 / self.at.w().max(1) as f32 } else { self.dev.0.min(self.dev.1) as f32 * 0.08 };
        let (dx, dy, notch) = (dx * scale, dy * scale, precise == 0);
        if let Some(In::Wheel(_, _, u, v, _)) = self.inputs.last_mut().filter(|i| matches!(i, In::Wheel(_, _, _, _, n) if *n == notch)) {
            *u += dx; *v += dy;
        } else {
            self.inputs.push(In::Wheel(p.0, p.1, dx, dy, notch));
        }
    }
    unsafe fn key_down(&mut self, ev: Id) {
        let k: u16 = msg0(ev, sel(c"keyCode"));
        let flags: usize = msg0(ev, sel(c"modifierFlags"));
        let (shift, ctrl, alt, cmd) = (flags & (1 << 17) != 0, flags & (1 << 18) != 0, flags & (1 << 19) != 0, flags & (1 << 20) != 0);
        if (cmd || ctrl) && !alt {
            match k {
                0x0c if cmd => { self.inputs.push(In::Close); return; } // Cmd+Q
                0x09 => { self.paste(); return; }                       // Cmd/Ctrl+V
                0x0f => { self.inputs.push(In::Turn); return; }         // Cmd/Ctrl+R
                0x03 if cmd && ctrl => { self.fill(!self.big); return; } // Cmd+Ctrl+F
                _ => {}
            }
        }
        match k {
            0x67 => { self.fill(!self.big); return; } // F11
            0x6d => { self.inputs.push(In::Meter); return; } // F10
            _ => {}
        }
        let again = self.held.iter().find(|h| h.0 == k).map(|h| h.1);
        let c = again.unwrap_or_else(|| keycode(k, self.typing && !(k == 0x65 && ctrl && shift)));
        if c != 0 && !alt && !cmd {
            if again.is_none() { self.held.push((k, c)); }
            self.inputs.push(In::Key(0, c, meta(flags)));
            return;
        }
        if ctrl || alt || cmd { if cmd { let _: () = msg1(self.app, sel(c"sendEvent:"), ev); } return; }
        let s = from_nsstr(msg0(ev, sel(c"characters")));
        let clean: String = s.chars().filter(|&ch| !ch.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&ch)).collect();
        if !clean.is_empty() {
            if let Some(In::Text(t)) = self.inputs.last_mut() { t.push_str(&clean); }
            else { self.inputs.push(In::Text(clean)); }
        }
    }
    unsafe fn key_up(&mut self, ev: Id) {
        let k: u16 = msg0(ev, sel(c"keyCode"));
        let flags: usize = msg0(ev, sel(c"modifierFlags"));
        if let Some(i) = self.held.iter().position(|h| h.0 == k) {
            let c = self.held.remove(i).1;
            self.inputs.push(In::Key(1, c, meta(flags)));
        }
    }
    unsafe fn flags_changed(&mut self, ev: Id) {
        if self.typing { return; }
        let k: u16 = msg0(ev, sel(c"keyCode"));
        let flags: usize = msg0(ev, sel(c"modifierFlags"));
        let (c, down) = match k {
            0x38 => (59, flags & (1 << 17) != 0),
            0x3c => (60, flags & (1 << 17) != 0),
            0x3b => (113, flags & (1 << 18) != 0),
            0x3e => (114, flags & (1 << 18) != 0),
            _ => return,
        };
        if down {
            if !self.held.iter().any(|h| h.0 == k) { self.held.push((k, c)); self.inputs.push(In::Key(0, c, meta(flags))); }
        } else if let Some(i) = self.held.iter().position(|h| h.0 == k) {
            self.held.remove(i);
            self.inputs.push(In::Key(1, c, meta(flags)));
        }
    }
    unsafe fn paste(&mut self) {
        let pb: Id = msg0(cls(c"NSPasteboard"), sel(c"generalPasteboard"));
        if pb.is_null() || api().ns_str_pb.is_null() { return; }
        let s = from_nsstr(msg1(pb, sel(c"stringForType:"), api().ns_str_pb));
        if !s.is_empty() { self.inputs.push(In::Text(s)); }
    }
    fn raise(&mut self, up: bool) {
        if std::mem::replace(&mut self.up, up) != up {
            self.hover = -1;
            self.layout();
            if up { self.draw_bar(); }
        }
    }
    fn fill(&mut self, on: bool) {
        if self.wnd.is_null() || self.big == on { return; }
        let _p = Pool::new();
        unsafe { let _: () = msg1(self.wnd, sel(c"toggleFullScreen:"), std::ptr::null_mut::<c_void>()); }
    }
    pub fn full(&mut self, on: bool) { self.wish = on; if self.shown && self.big != on { self.fill(on); } }
    fn stroke(&mut self, c: i32) { for a in [0, 1] { self.inputs.push(In::Key(a, c, 0)); } }
    fn release(&mut self) {
        for (_, c) in std::mem::take(&mut self.held) { self.inputs.push(In::Key(1, c, 0)); }
        if std::mem::take(&mut self.down) { self.inputs.push(In::Touch(3, 0., 0.)); }
    }
    pub fn typing(&mut self, on: bool) { self.typing = on; if on { for (_, c) in std::mem::take(&mut self.held) { self.inputs.push(In::Key(1, c, 0)); } } }
    pub fn named(&mut self, t: &str) {
        if self.title == t || self.wnd.is_null() { return; }
        self.title = t.into();
        let _p = Pool::new();
        unsafe { let _: () = msg1(self.wnd, sel(c"setTitle:"), nsstr(t)); }
    }

    // ---- non-blocking native macOS dialogs via osascript ----
    fn ask(&mut self, q: Asked, script: &str) -> bool {
        use std::process::*;
        if self.asked.is_some() { return true; }
        let c = Command::new("/usr/bin/osascript").args(["-e", script]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok();
        self.asked = c.map(|c| (c, q));
        self.asked.is_some()
    }
    pub fn pick(&mut self) -> bool { self.ask(Asked::File, r#"POSIX path of (choose file with prompt "Tinydroid")"#) }
    pub fn page(&mut self, u: &str) {
        let shown: String = u.chars().take(300).collect();
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let q = format!("{}\n\n{}", tinydroid_core::tr!("An app wants to open this page in the browser:"), shown);
        let script = format!(r#"display dialog "{}" with title "Tinydroid" buttons {{"Cancel", "Open"}} default button "Open""#, esc(&q));
        if !self.ask(Asked::Page(u.into()), &script) { self.say = Some(q); }
    }
    fn answered(&mut self) {
        let Some((c, _)) = &mut self.asked else { return };
        let ok = match c.try_wait() { Ok(None) => return, Ok(Some(s)) => s.success(), Err(_) => false };
        let Some((mut c, q)) = self.asked.take() else { return };
        if !ok { return; }
        match q {
            Asked::File => {
                let mut s = String::new();
                if let Some(o) = &mut c.stdout { let _ = std::io::Read::read_to_string(o, &mut s); }
                let s = s.trim_end_matches(&['\r', '\n'][..]);
                if !s.is_empty() { self.inputs.push(In::File(s.into())); }
            }
            Asked::Page(u) => open_url(&u),
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        if !self.gl_layer.is_null() {
            let mut g = GL.lock().unwrap();
            if g.layer == self.gl_layer as usize { *g = GlTarget::default(); }
        }
        self.frame = None;
        if !self.cs.is_null() { unsafe { (api().cf_release)(self.cs); } self.cs = std::ptr::null_mut(); }
    }
}

pub fn open_url(u: &str) {
    use std::process::*;
    if let Ok(mut c) = Command::new("/usr/bin/open").arg(u).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || { let _ = c.wait(); });
    }
}
pub fn show_outside(p: &str) {
    use std::process::*;
    let args: &[&str] = if p.starts_with("http://") || p.starts_with("https://") { &[p] } else { &["-R", p] };
    if let Ok(mut c) = Command::new("/usr/bin/open").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        std::thread::spawn(move || { let _ = c.wait(); });
    }
}

fn meta(flags: usize) -> i32 {
    (if flags & (1 << 17) != 0 { 0x41 } else { 0 })
        | (if flags & (1 << 18) != 0 { 0x3000 } else { 0 })
        | (if flags & (1 << 16) != 0 { 0x10_0000 } else { 0 })
}
/// Translate macOS Carbon virtual key codes (`kVK_*`) to Android KeyEvent keycodes.
fn keycode(k: u16, typing: bool) -> i32 {
    let nav = match k {
        0x33 => 67, 0x75 => 112, 0x30 => 61, 0x24 | 0x4c => 66, 0x35 => 4,
        0x7b => 21, 0x7e => 19, 0x7c => 22, 0x7d => 20,
        0x73 => 122, 0x77 => 123, 0x74 => 92, 0x79 => 93, _ => 0,
    };
    if nav != 0 || typing { return nav; }
    match k {
        0x00 => 29, 0x0b => 30, 0x08 => 31, 0x02 => 32, 0x0e => 33, 0x03 => 34, 0x05 => 35, 0x04 => 36, 0x22 => 37,
        0x26 => 38, 0x28 => 39, 0x25 => 40, 0x2e => 41, 0x2d => 42, 0x1f => 43, 0x23 => 44, 0x0c => 45, 0x0f => 46,
        0x01 => 47, 0x11 => 48, 0x20 => 49, 0x09 => 50, 0x0d => 51, 0x07 => 52, 0x10 => 53, 0x06 => 54,
        0x1d => 7, 0x12 => 8, 0x13 => 9, 0x14 => 10, 0x15 => 11, 0x17 => 12, 0x16 => 13, 0x1a => 14, 0x1c => 15, 0x19 => 16,
        0x52 => 144, 0x53 => 145, 0x54 => 146, 0x55 => 147, 0x56 => 148, 0x57 => 149, 0x58 => 150, 0x59 => 151, 0x5b => 152, 0x5c => 153,
        0x31 => 62, 0x38 => 59, 0x3c => 60, 0x3b => 113, 0x3e => 114,
        0x7a => 131, 0x78 => 132, 0x63 => 133, 0x76 => 134, 0x60 => 135, 0x61 => 136, 0x62 => 137, 0x64 => 138, 0x65 => 139, 0x6f => 142,
        0x2b => 55, 0x2f => 56, 0x1b => 69, 0x18 => 70, 0x29 => 74, 0x27 => 75, 0x21 => 71, 0x1e => 72, 0x2a => 73, 0x2c => 76, 0x32 => 68,
        0x43 => 155, 0x45 => 157, 0x4e => 156, 0x41 => 158, 0x4b => 154, _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cocoa_structs_and_keycodes() {
        assert_eq!((std::mem::size_of::<Pt>(), std::mem::size_of::<Sz>(), std::mem::size_of::<Rect>()), (16, 16, 32));
        for (k, c) in [(0x0c, 45), (0x00, 29), (0x12, 8), (0x31, 62), (0x38, 59), (0x7a, 131)] {
            assert_eq!((keycode(k, false), keycode(k, true)), (c, 0), "{k:#x}");
        }
        for (k, c) in [(0x24, 66), (0x33, 67), (0x35, 4), (0x7b, 21), (0x75, 112)] {
            assert_eq!(keycode(k, true), c, "{k:#x}");
        }
    }
    #[test]
    fn frame_releases_memory() {
        let mut f = Frame::new(65536).unwrap();
        f.row(0, 4096).fill(9);
        assert!(f.full);
        f.rest();
        assert!(!f.full && f.row(0, 4096).iter().all(|b| *b == 0));
    }
    #[test]
    fn cf_fd_kqueue_wakeup() {
        let a = load_api().unwrap();
        unsafe {
            let kq = libc::kqueue();
            assert!(kq >= 0);
            let add = libc::kevent { ident: 1, filter: libc::EVFILT_USER, flags: libc::EV_ADD | libc::EV_CLEAR, fflags: 0, data: 0, udata: std::ptr::null_mut() };
            let trig = libc::kevent { ident: 1, filter: libc::EVFILT_USER, flags: 0, fflags: libc::NOTE_TRIGGER, data: 0, udata: std::ptr::null_mut() };
            assert_eq!(libc::kevent(kq, &add, 1, std::ptr::null_mut(), 0, std::ptr::null()), 0);
            assert_eq!(libc::kevent(kq, &trig, 1, std::ptr::null_mut(), 0, std::ptr::null()), 0);
            let cfd = (a.cf_fd_new)(std::ptr::null_mut(), kq, 0, wake_runloop, std::ptr::null());
            assert!(!cfd.is_null());
            (a.cf_fd_enable)(cfd, 1);
            let src = (a.cf_fd_src)(std::ptr::null_mut(), cfd, 0);
            assert!(!src.is_null());
            let rl = (a.cf_rl_cur)();
            (a.cf_rl_add)(rl, src, a.cf_def_mode);
            let t0 = Instant::now();
            let _ = (a.cf_rl_run)(a.cf_def_mode, 2.0, 1);
            assert!(t0.elapsed() < Duration::from_millis(500), "kqueue wakeup did not break CFRunLoopRunInMode");
            (a.cf_rl_rem)(rl, src, a.cf_def_mode);
            (a.cf_release)(src);
            (a.cf_fd_inv)(cfd);
            (a.cf_release)(cfd);
            libc::close(kq);
        }
    }
    #[test]
    fn partial_show_after_blank_requests_full_frame() {
        let mut w = Window {
            app: std::ptr::null_mut(), wnd: std::ptr::null_mut(), view: std::ptr::null_mut(), pic: std::ptr::null_mut(), gl_layer: std::ptr::null_mut(), bar_layer: std::ptr::null_mut(), delegate: std::ptr::null_mut(), cs: std::ptr::null_mut(),
            frame: None, size: (16, 32), dev: (16, 32), at: IRect::new(0, 0, 16, 32), bar: BAR_PT, scale: 1.0,
            mapped: true, big: false, up: false, hover: -1, shown: true, wish: false, stale: true, need_full: false, zoom: 1., saved_origin: None,
            last: Instant::now(), down: false, held: vec![], typing: false, title: String::new(),
            asked: None, inputs: vec![], say: None, gone: false,
        };
        let whole = IRect::new(0, 0, 16, 32);
        let bar = IRect::new(0, 0, 16, 4);
        let px_full = vec![0x77u8; 16 * 32 * 4];
        let px_bar = vec![0x33u8; 16 * 4 * 4];
        // Full frame clears stale, then partial status-bar update preserves full frame
        w.show(&whole, &whole, &px_full, 16 * 4, false);
        assert!(!w.stale && w.inputs.is_empty());
        w.show(&bar, &bar, &px_bar, 16 * 4, false);
        assert!(!w.stale && w.inputs.is_empty());
        assert_eq!(w.frame.as_mut().unwrap().row(16 * 4 * 4, 4), &[0x77; 4]);
        // After idle blanking, a partial update must request a full repaint instead of showing black below
        w.blank_frame();
        assert!(w.stale);
        w.show(&bar, &bar, &px_bar, 16 * 4, false);
        assert!(w.stale && w.inputs == vec![In::Lost(whole)]);
        // Second partial update before full frame arrives must not spam In::Lost
        w.show(&bar, &bar, &px_bar, 16 * 4, false);
        assert_eq!(w.inputs.len(), 1);
        // Full frame followed by status-bar overlay (more=true then more=false) clears stale cleanly
        w.inputs.clear();
        w.show(&whole, &whole, &px_full, 16 * 4, true);
        assert!(!w.stale);
        w.show(&bar, &bar, &px_bar, 16 * 4, false);
        assert!(!w.stale && w.inputs.is_empty());
        assert_eq!(w.frame.as_mut().unwrap().row(0, 4), &[0x33; 4]);
        assert_eq!(w.frame.as_mut().unwrap().row(16 * 4 * 4, 4), &[0x77; 4]);
    }
    #[test]
    fn metal_layer_creation_and_geometry() {
        let _ = load_api().unwrap();
        let _p = Pool::new();
        unsafe {
            let c = cls(c"CAMetalLayer");
            assert!(!c.is_null(), "CAMetalLayer class missing");
            let layer: Id = msg0(c, sel(c"layer"));
            assert!(!layer.is_null());
            let _: () = msg1(layer, sel(c"setOpaque:"), 1u8);
            let _: () = msg1(layer, sel(c"setHidden:"), 1u8);
            let _: () = msg1(layer, sel(c"setContentsScale:"), 2.0f64);
            let _: () = msg1(layer, sel(c"setDrawableSize:"), Sz { w: 720.0, h: 1280.0 });
            let sc = msg_f64(layer, sel(c"contentsScale"));
            let sz: Sz = msg0(layer, sel(c"drawableSize"));
            assert_eq!((sc, sz.w, sz.h), (2.0, 720.0, 1280.0));
        }
    }
}
