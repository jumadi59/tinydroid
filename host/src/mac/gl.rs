//! OpenGL ES on macOS through ANGLE on Metal (`libEGL.dylib` + `libGLESv2.dylib`), loaded lazily if present.
//! Apple's built-in OpenGL stops at 4.1, so without ANGLE the host falls back to the CPU GLES3 renderer.
//! Fullscreen 3D apps render directly into the window's `CAMetalLayer` via `eglCreateWindowSurface` with zero CPU readback.
use std::ffi::{c_char, c_void, CStr, CString};
use std::time::Instant;
use tinydroid_core::gl::host::Driver;

type P = usize;
struct Lib {
    get: unsafe extern "C" fn(*const c_char) -> P,
    make: unsafe extern "C" fn(P, P, P, *const i32) -> P,
    kill: unsafe extern "C" fn(P, P) -> u32,
    cur: unsafe extern "C" fn(P, P, P, P) -> u32,
    pbuffer: unsafe extern "C" fn(P, P, *const i32) -> P,
    win_surf: unsafe extern "C" fn(P, P, P, *const i32) -> P,
    drop_surf: unsafe extern "C" fn(P, P) -> u32,
    swap: unsafe extern "C" fn(P, P) -> u32,
    interval: unsafe extern "C" fn(P, i32) -> u32,
}
pub struct Egl {
    f: Lib,
    gl: *mut c_void,
    dpy: P,
    cfg: P,
    win_cfg: P,
    surf: P,
    win: P,
    layer: usize,
    is_win: bool,
    since: [Instant; 2],
    noted: bool,
}

/// Hide the direct `CAMetalLayer` sublayer when CPU compositing takes over the window.
pub fn hide() { super::window::show_gl(false); }

fn search_dirs() -> Vec<String> {
    let mut dirs: Vec<String> = vec![];
    if let Ok(d) = std::env::var("TINYDROID_ANGLE") { if !d.is_empty() { dirs.push(d); } }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.to_string_lossy().into_owned());
            dirs.push(d.join("../Frameworks").to_string_lossy().into_owned());
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() { dirs.push(format!("{home}/tinydroid-tools/angle")); }
    }
    dirs.extend([
        "/opt/homebrew/opt/angle/lib".into(),
        "/opt/homebrew/lib".into(),
        "/usr/local/opt/angle/lib".into(),
        "/usr/local/lib".into(),
        "/opt/local/lib".into(),
    ]);
    // Fallback: standalone ANGLE libraries in Chromium-based apps when present
    for app in [
        "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/Current/Libraries",
        "/Applications/Chromium.app/Contents/Frameworks/Chromium Framework.framework/Versions/Current/Libraries",
        "/Applications/Microsoft Edge.app/Contents/Frameworks/Microsoft Edge Framework.framework/Versions/Current/Libraries",
        "/Applications/Brave Browser.app/Contents/Frameworks/Brave Browser Framework.framework/Versions/Current/Libraries",
        "/Applications/Arc.app/Contents/Frameworks/Arc Framework.framework/Versions/Current/Libraries",
    ] {
        if std::path::Path::new(app).is_dir() { dirs.push(app.into()); }
    }
    dirs.push(String::new());
    dirs
}

unsafe fn load_pair() -> Option<(*mut c_void, *mut c_void)> {
    let flags = libc::RTLD_NOW | libc::RTLD_GLOBAL;
    for d in search_dirs() {
        let at = |n: &str| if d.is_empty() { n.to_string() } else { format!("{d}/{n}") };
        if !d.is_empty() && (!std::path::Path::new(&at("libEGL.dylib")).exists() || !std::path::Path::new(&at("libGLESv2.dylib")).exists()) { continue; }
        let (Ok(ce), Ok(cg)) = (CString::new(at("libEGL.dylib")), CString::new(at("libGLESv2.dylib"))) else { continue };
        // Load libGLESv2 first so ANGLE's libEGL can resolve its symbols cleanly even outside @rpath
        let g = libc::dlopen(cg.as_ptr(), flags);
        let e = libc::dlopen(ce.as_ptr(), flags);
        if !e.is_null() && !g.is_null() { return Some((e, g)); }
        if !e.is_null() { libc::dlclose(e); }
        if !g.is_null() { libc::dlclose(g); }
    }
    None
}

pub fn open(big: bool) -> Result<Box<dyn Driver>, String> {
    if big { return Err("macOS desktop OpenGL stops at 4.1; OpenGL ES requires ANGLE".into()); }
    unsafe {
        let Some((e, gl)) = load_pair() else { return Err("no ANGLE (libEGL.dylib and libGLESv2.dylib) here".into()) };
        macro_rules! f { ($n:literal) => { { let p = libc::dlsym(e, $n.as_ptr()); if p.is_null() { return Err(format!("libEGL has no {:?}", $n)); } std::mem::transmute(p) } } }
        let lib = Lib {
            get: f!(c"eglGetProcAddress"),
            make: f!(c"eglCreateContext"),
            kill: f!(c"eglDestroyContext"),
            cur: f!(c"eglMakeCurrent"),
            pbuffer: f!(c"eglCreatePbufferSurface"),
            win_surf: f!(c"eglCreateWindowSurface"),
            drop_surf: f!(c"eglDestroySurface"),
            swap: f!(c"eglSwapBuffers"),
            interval: f!(c"eglSwapInterval"),
        };
        let display: unsafe extern "C" fn(P) -> P = f!(c"eglGetDisplay");
        let init: unsafe extern "C" fn(P, *mut i32, *mut i32) -> u32 = f!(c"eglInitialize");
        let bind: unsafe extern "C" fn(u32) -> u32 = f!(c"eglBindAPI");
        let choose: unsafe extern "C" fn(P, *const i32, *mut P, i32, *mut i32) -> u32 = f!(c"eglChooseConfig");
        let query: unsafe extern "C" fn(P, i32) -> *const c_char = f!(c"eglQueryString");
        let mut all: Vec<P> = vec![];
        // Prefer ANGLE's Metal backend explicitly: EGL_PLATFORM_ANGLE_ANGLE (0x3202) + EGL_PLATFORM_ANGLE_TYPE_METAL_ANGLE (0x3489)
        let far = (lib.get)(c"eglGetPlatformDisplayEXT".as_ptr());
        if far != 0 {
            let far: unsafe extern "C" fn(u32, P, *const i32) -> P = std::mem::transmute(far);
            let metal = [0x3203i32, 0x3489, 0x3038];
            all.push(far(0x3202, 0, metal.as_ptr()));
        }
        let plat15 = libc::dlsym(e, c"eglGetPlatformDisplay".as_ptr());
        if !plat15.is_null() {
            let plat15: unsafe extern "C" fn(u32, P, *const isize) -> P = std::mem::transmute(plat15);
            let metal = [0x3203isize, 0x3489, 0x3038];
            all.push(plat15(0x3202, 0, metal.as_ptr()));
        }
        all.push(display(0));
        for dpy in all {
            let (mut a, mut b) = (0, 0);
            if dpy == 0 || init(dpy, &mut a, &mut b) == 0 || bind(0x30a0) == 0 { continue; }
            let (mut cfg, mut n) = (0, 0);
            // Request EGL_WINDOW_BIT | EGL_PBUFFER_BIT (5) + ES3 (0x40) + RGBA8888 first so CAMetalLayer window surfaces work directly
            let both = [0x3033, 5, 0x3040, 0x40, 0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 8, 0x3038];
            let pbuf = [0x3033, 1, 0x3040, 0x40, 0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 8, 0x3038];
            let win_ok = choose(dpy, both.as_ptr(), &mut cfg, 1, &mut n) != 0 && n >= 1;
            let win_cfg = if win_ok { cfg } else { 0 };
            if !win_ok && (choose(dpy, pbuf.as_ptr(), &mut cfg, 1, &mut n) == 0 || n < 1) { continue; }
            let q = query(dpy, 0x3055);
            let none = !q.is_null() && CStr::from_ptr(q).to_string_lossy().contains("EGL_KHR_surfaceless_context");
            let surf = if none { 0 } else { (lib.pbuffer)(dpy, cfg, [0x3057, 1, 0x3056, 1, 0x3038].as_ptr()) };
            return Ok(Box::new(Egl { f: lib, gl, dpy, cfg, win_cfg, surf, win: 0, layer: 0, is_win: false, since: [Instant::now(); 2], noted: false }));
        }
        Err("no display of EGL can be used".into())
    }
}
impl Driver for Egl {
    fn create(&mut self, share: u64) -> u64 {
        let l: &[[i32; 7]] = &[[0x3098, 3, 0x30fb, 2, 0x3038, 0, 0], [0x3098, 3, 0x30fb, 1, 0x3038, 0, 0], [0x3098, 3, 0x3038, 0, 0, 0, 0]];
        l.iter().map(|a| unsafe { (self.f.make)(self.dpy, self.cfg, share as P, a.as_ptr()) }).find(|c| *c != 0).unwrap_or(0) as u64
    }
    fn destroy(&mut self, c: u64) { unsafe { (self.f.kill)(self.dpy, c as P); } }
    fn current(&mut self, c: u64) -> bool { let s = if c == 0 { 0 } else { self.surf }; unsafe { (self.f.cur)(self.dpy, s, s, c as P) != 0 } }
    fn address(&mut self, n: &CStr) -> usize { unsafe { let p = libc::dlsym(self.gl, n.as_ptr()) as usize; if p != 0 { p } else { (self.f.get)(n.as_ptr()) } } }
    fn es(&self) -> bool { true }
    fn begin(&mut self) { self.since = [Instant::now(), self.since[0]]; }
    fn window(&mut self, c: u64) -> Option<(i32, i32)> {
        if !tinydroid_core::gl::host::direct() { return None; }
        // Native macOS window: bind ANGLE's Metal swapchain directly to the window's CAMetalLayer
        if let Some((layer, w, h)) = super::window::place() {
            if self.win_cfg == 0 { return None; }
            unsafe {
                let new = self.win == 0 || !self.is_win || self.layer != layer;
                if new {
                    if self.win != 0 { (self.f.drop_surf)(self.dpy, self.win); self.win = 0; }
                    let s = (self.f.win_surf)(self.dpy, self.win_cfg, layer as P, [0x3038].as_ptr());
                    if s == 0 { return None; }
                    self.win = s;
                    self.layer = layer;
                    self.is_win = true;
                }
                if (self.f.cur)(self.dpy, self.win, self.win, c as P) == 0 { return None; }
                if new { (self.f.interval)(self.dpy, 0); }
            }
            return Some((w, h));
        }
        // Headless benchmark path: TINYDROID_GL=gpu,direct,window
        if self.win == 0 || self.is_win {
            if !std::env::var("TINYDROID_GL").is_ok_and(|v| v.split(',').any(|x| x == "window")) { return None; }
            unsafe {
                if self.win != 0 { (self.f.drop_surf)(self.dpy, self.win); }
                self.win = (self.f.pbuffer)(self.dpy, self.cfg, [0x3057, 1280, 0x3056, 720, 0x3038].as_ptr());
                self.layer = 0;
                self.is_win = false;
            }
        }
        unsafe { (self.win != 0 && (self.f.cur)(self.dpy, self.win, self.win, c as P) != 0).then_some((1280, 720)) }
    }
    fn show(&mut self, _look: &dyn Fn(i32, i32) -> u32) -> bool {
        let t = self.since[0].elapsed();
        let s = Instant::now();
        if self.is_win && self.win != 0 {
            unsafe { (self.f.swap)(self.dpy, self.win); }
            super::window::show_gl(true);
        }
        (t + s.elapsed()) * 4 >= self.since[0] - self.since[1]
    }
    fn note(&mut self) -> Option<&'static str> {
        (self.is_win && !std::mem::replace(&mut self.noted, true)).then_some("the picture of the graphics card goes straight into the window (Metal)")
    }
}
impl Drop for Egl {
    fn drop(&mut self) {
        if self.is_win { hide(); }
        unsafe {
            (self.f.cur)(self.dpy, 0, 0, 0);
            if self.win != 0 { (self.f.drop_surf)(self.dpy, self.win); }
            if self.surf != 0 { (self.f.drop_surf)(self.dpy, self.surf); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn angle_search_order() {
        let d = search_dirs();
        assert!(d.iter().any(|p| p == "/opt/homebrew/lib"));
        assert!(d.iter().any(|p| p.ends_with("../Frameworks")));
        assert!(d.iter().any(|p| p.ends_with("/tinydroid-tools/angle")));
        assert_eq!(d.last().map(String::as_str), Some(""));
    }
    #[test]
    fn angle_metal_renders_when_installed() {
        let Ok(mut drv) = open(false) else { return };
        let ctx = drv.create(0);
        assert!(ctx != 0 && drv.current(ctx), "failed to create/make current ANGLE ES3 context");
        let get_str: unsafe extern "C" fn(u32) -> *const c_char = unsafe { std::mem::transmute(drv.address(c"glGetString")) };
        let renderer = unsafe { CStr::from_ptr(get_str(0x1f01)) }.to_string_lossy().into_owned();
        let version = unsafe { CStr::from_ptr(get_str(0x1f02)) }.to_string_lossy().into_owned();
        assert!(renderer.contains("Metal") || renderer.contains("ANGLE"), "unexpected renderer: {renderer}");
        assert!(version.contains("OpenGL ES 3."), "unexpected GLES version: {version}");
        // Render a solid colour into an FBO and read back one pixel via Metal
        let gen_fbo: unsafe extern "C" fn(i32, *mut u32) = unsafe { std::mem::transmute(drv.address(c"glGenFramebuffers")) };
        let bind_fbo: unsafe extern "C" fn(u32, u32) = unsafe { std::mem::transmute(drv.address(c"glBindFramebuffer")) };
        let gen_rb: unsafe extern "C" fn(i32, *mut u32) = unsafe { std::mem::transmute(drv.address(c"glGenRenderbuffers")) };
        let bind_rb: unsafe extern "C" fn(u32, u32) = unsafe { std::mem::transmute(drv.address(c"glBindRenderbuffer")) };
        let rb_store: unsafe extern "C" fn(u32, u32, i32, i32) = unsafe { std::mem::transmute(drv.address(c"glRenderbufferStorage")) };
        let fb_rb: unsafe extern "C" fn(u32, u32, u32, u32) = unsafe { std::mem::transmute(drv.address(c"glFramebufferRenderbuffer")) };
        let clear_col: unsafe extern "C" fn(f32, f32, f32, f32) = unsafe { std::mem::transmute(drv.address(c"glClearColor")) };
        let clear: unsafe extern "C" fn(u32) = unsafe { std::mem::transmute(drv.address(c"glClear")) };
        let read_px: unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut u8) = unsafe { std::mem::transmute(drv.address(c"glReadPixels")) };
        let (mut fbo, mut rb, mut px) = (0u32, 0u32, [0u8; 4]);
        unsafe {
            gen_fbo(1, &mut fbo); bind_fbo(0x8d40, fbo);
            gen_rb(1, &mut rb); bind_rb(0x8d41, rb);
            rb_store(0x8d41, 0x8058, 16, 16);
            fb_rb(0x8d40, 0x8ce0, 0x8d41, rb);
            clear_col(0.25, 0.5, 1.0, 1.0);
            clear(0x4000);
            read_px(8, 8, 1, 1, 0x1908, 0x1401, px.as_mut_ptr());
        }
        assert!((px[0] as i32 - 64).abs() <= 2 && (px[1] as i32 - 128).abs() <= 2 && px[2] >= 253 && px[3] == 255, "Metal readback mismatch: {px:?}");
        // Also verify eglCreateWindowSurface + eglSwapBuffers directly against a real CAMetalLayer
        if let Some(layer) = super::super::window::test_metal_layer(64.0, 64.0) {
            let egl = unsafe { &mut *(drv.as_mut() as *mut dyn Driver as *mut Egl) };
            assert!(egl.win_cfg != 0, "ANGLE Metal config lacks EGL_WINDOW_BIT");
            let surf = unsafe { (egl.f.win_surf)(egl.dpy, egl.win_cfg, layer as P, [0x3038].as_ptr()) };
            assert!(surf != 0, "eglCreateWindowSurface failed on CAMetalLayer");
            assert_ne!(unsafe { (egl.f.cur)(egl.dpy, surf, surf, ctx as P) }, 0, "eglMakeCurrent failed on CAMetalLayer surface");
            unsafe {
                (egl.f.interval)(egl.dpy, 0);
                bind_fbo(0x8d40, 0);
                clear_col(0.0, 1.0, 0.0, 1.0);
                clear(0x4000);
                assert_ne!((egl.f.swap)(egl.dpy, surf), 0, "eglSwapBuffers failed on CAMetalLayer");
                (egl.f.cur)(egl.dpy, 0, 0, 0);
                (egl.f.drop_surf)(egl.dpy, surf);
            }
            super::super::window::release_objc(layer);
        }
        drv.current(0);
        drv.destroy(ctx);
    }
}
