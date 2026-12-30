#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

#[cfg(target_os = "windows")]
const BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,CalculateNativeWinOcclusion --autoplay-policy=no-user-gesture-required --disable-background-timer-throttling --disable-backgrounding-occluded-windows --disable-renderer-backgrounding";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PetConfig {
    pet: String,
    sound: bool,
    paused: bool,
    enabled: bool,
    volume: u8,
    fur: String,
    eye_ring: String,
    outline: String,
    shading: bool,
    keep_cursor: bool,
    pointer_front: bool,
    show_in_capture: bool,
    stay_visible: bool,
    fps_cap: u8,
}

impl Default for PetConfig {
    fn default() -> Self {
        Self {
            pet: "calico".into(), sound: true, paused: false,
            enabled: true, volume: 70,
            fur: String::new(), eye_ring: String::new(),
            outline: "normal".into(), shading: true,
            keep_cursor: true, pointer_front: true,
            show_in_capture: true, stay_visible: true,
            fps_cap: 60,
        }
    }
}

struct SharedState(Mutex<PetConfig>);

struct TrayHandles {
    enabled: CheckMenuItem<tauri::Wry>,
    pause: CheckMenuItem<tauri::Wry>,
    sound: CheckMenuItem<tauri::Wry>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct InputPacket {
    nx: f64,
    ny: f64,
    down: Option<&'static str>,
    wheel_x: i32,
    wheel_y: i32,
    fullscreen: bool,
}

fn config_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    let dir = app.path().app_config_dir().ok()?;
    let _ = std::fs::create_dir_all(&dir);
    Some(dir.join("pet-config.json"))
}

fn load_config(app: &AppHandle) -> PetConfig {
    config_path(app)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_config(app: &AppHandle, cfg: &PetConfig) {
    if let Some(p) = config_path(app) {
        if let Ok(json) = serde_json::to_string_pretty(cfg) {
            let _ = std::fs::write(p, json);
        }
    }
}

fn broadcast_config(app: &AppHandle, cfg: &PetConfig) {
    save_config(app, cfg);
    if let Some(tray) = app.try_state::<TrayHandles>() {
        let _ = tray.enabled.set_checked(cfg.enabled);
        let _ = tray.pause.set_checked(cfg.paused);
        let _ = tray.sound.set_checked(cfg.sound);
    }
    if let Some(ov) = app.get_webview_window("overlay") {
        #[cfg(target_os = "windows")]
        win::apply_window_state(&ov, cfg);
        #[cfg(target_os = "macos")]
        mac::apply_window_state(&ov, cfg);
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let _ = (&ov, cfg);
        }
    }
    let _ = app.emit("pet:config", cfg);
}

#[tauri::command]
fn get_config(state: State<'_, SharedState>) -> PetConfig {
    state.0.lock().map(|g| g.clone()).unwrap_or_default()
}

#[tauri::command]
fn set_pref(app: AppHandle, state: State<'_, SharedState>, key: String, value: serde_json::Value) {
    let mut updated = None;
    if let Ok(mut g) = state.0.lock() {
        match key.as_str() {
            "pet" => if let Some(s) = value.as_str() { g.pet = s.into(); },
            "sound" => if let Some(b) = value.as_bool() { g.sound = b; },
            "paused" => if let Some(b) = value.as_bool() { g.paused = b; },
            "enabled" => if let Some(b) = value.as_bool() { g.enabled = b; },
            "volume" => if let Some(n) = value.as_u64() { g.volume = n.min(100) as u8; },
            "fur" => if let Some(s) = value.as_str() { g.fur = s.into(); },
            "eyeRing" => if let Some(s) = value.as_str() { g.eye_ring = s.into(); },
            "outline" => if let Some(s) = value.as_str() {
                if matches!(s, "thin" | "normal" | "thick" | "none") { g.outline = s.into(); }
            },
            "shading" => if let Some(b) = value.as_bool() { g.shading = b; },
            "keepCursor" => if let Some(b) = value.as_bool() { g.keep_cursor = b; },
            "pointerFront" => if let Some(b) = value.as_bool() { g.pointer_front = b; },
            "showInCapture" => if let Some(b) = value.as_bool() { g.show_in_capture = b; },
            "stayVisible" => if let Some(b) = value.as_bool() { g.stay_visible = b; },
            "fpsCap" => if let Some(n) = value.as_u64() { g.fps_cap = n.clamp(15, 60) as u8; },
            _ => {}
        }
        updated = Some(g.clone());
    }
    if let Some(cfg) = updated {
        broadcast_config(&app, &cfg);
    }
}

async fn open_or_focus_studio(app: AppHandle) {
    if let Some(w) = app.get_webview_window("studio") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    let builder = WebviewWindowBuilder::new(&app, "studio", WebviewUrl::App("index.html".into()))
        .title("Pet Companion Studio")
        .inner_size(1160.0, 760.0)
        .min_inner_size(760.0, 540.0)
        .center();
    #[cfg(target_os = "windows")]
    let builder = builder.additional_browser_args(BROWSER_ARGS);
    let _ = builder.build();
}

/* ─────────────────────────── WINDOWS 10 / 11 ─────────────────────────── */
#[cfg(target_os = "windows")]
mod win {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    use std::time::Duration;

    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    const WS_EX_NOACTIVATE: isize = 0x0800_0000;
    const HWND_TOPMOST: isize = -1;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;
    const VK_LBUTTON: i32 = 0x01;
    const VK_RBUTTON: i32 = 0x02;
    const VK_MBUTTON: i32 = 0x04;
    const WH_MOUSE_LL: i32 = 14;
    const WM_MOUSEWHEEL: usize = 0x020A;
    const WM_MOUSEHWHEEL: usize = 0x020E;
    const WM_HOTKEY: u32 = 0x0312;
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_NOREPEAT: u32 = 0x4000;
    const WDA_NONE: u32 = 0x0000_0000;
    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;

    #[repr(C)] #[derive(Clone, Copy)] struct POINT { x: i32, y: i32 }
    #[repr(C)] #[derive(Clone, Copy)] struct RECT { left: i32, top: i32, right: i32, bottom: i32 }
    #[repr(C)] struct MONITORINFO { cb_size: u32, rc_monitor: RECT, rc_work: RECT, dw_flags: u32 }
    #[repr(C)] struct MSLLHOOKSTRUCT { pt: POINT, mouse_data: u32, flags: u32, time: u32, dw_extra_info: usize }
    #[repr(C)] struct MSG { hwnd: isize, message: u32, w_param: usize, l_param: isize, time: u32, pt: POINT }

    #[link(name = "user32")]
    extern "system" {
        fn GetWindowLongPtrW(hwnd: isize, n_index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: isize, n_index: i32, dw_new_long: isize) -> isize;
        fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
        fn GetForegroundWindow() -> isize;
        fn GetWindowRect(hwnd: isize, rect: *mut RECT) -> i32;
        fn GetClassNameW(hwnd: isize, buf: *mut u16, max: i32) -> i32;
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        fn GetMonitorInfoW(monitor: isize, info: *mut MONITORINFO) -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn GetCursorPos(pt: *mut POINT) -> i32;
        fn GetAsyncKeyState(v_key: i32) -> i16;
        fn SetWindowsHookExW(id_hook: i32, lpfn: Option<extern "system" fn(i32, usize, isize) -> isize>, hmod: isize, tid: u32) -> isize;
        fn CallNextHookEx(hhk: isize, n_code: i32, w_param: usize, l_param: isize) -> isize;
        fn UnhookWindowsHookEx(hhk: isize) -> i32;
        fn GetMessageW(lp_msg: *mut MSG, hwnd: isize, min: u32, max: u32) -> i32;
        fn TranslateMessage(lp_msg: *const MSG) -> i32;
        fn DispatchMessageW(lp_msg: *const MSG) -> isize;
        fn RegisterHotKey(hwnd: isize, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: isize, id: i32) -> i32;
        fn SetWindowDisplayAffinity(hwnd: isize, affinity: u32) -> i32;
    }
    #[link(name = "kernel32")] extern "system" { fn GetModuleHandleW(name: *const u16) -> isize; }

    static WHEEL_Y: AtomicI32 = AtomicI32::new(0);
    static WHEEL_X: AtomicI32 = AtomicI32::new(0);
    static HOOK: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn hook_proc(code: i32, wp: usize, lp: isize) -> isize {
        if code >= 0 && (wp == WM_MOUSEWHEEL || wp == WM_MOUSEHWHEEL) {
            let ms = unsafe { &*(lp as *const MSLLHOOKSTRUCT) };
            let delta = ((ms.mouse_data >> 16) as i16) as i32;
            if wp == WM_MOUSEWHEEL { WHEEL_Y.fetch_add(delta, Ordering::Relaxed); }
            else { WHEEL_X.fetch_add(delta, Ordering::Relaxed); }
        }
        unsafe { CallNextHookEx(HOOK.load(Ordering::Relaxed) as isize, code, wp, lp) }
    }

    pub fn setup_overlay(ov: &tauri::WebviewWindow) {
        // Click-through via tao's WS_EX_TRANSPARENT only; WS_EX_LAYERED without a
        // layered-window paint path makes WebView2 output vanish on some systems.
        let _ = ov.set_ignore_cursor_events(true);
        let _ = ov.set_always_on_top(true);
        if let Ok(h) = ov.hwnd() {
            let hwnd = h.0 as isize;
            unsafe {
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
            }
            span_virtual_screen(hwnd);
        }
    }

    fn virtual_bounds() -> (i32, i32, i32, i32) {
        unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        }
    }

    fn span_virtual_screen(hwnd: isize) {
        let (x, y, w, h) = virtual_bounds();
        unsafe { SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW); }
    }

    pub fn apply_window_state(ov: &tauri::WebviewWindow, cfg: &PetConfig) {
        if cfg.enabled {
            let _ = ov.show();
            if let Ok(h) = ov.hwnd() {
                let hwnd = h.0 as isize;
                let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
                unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE); }
                if cfg.stay_visible { span_virtual_screen(hwnd); }
                let affinity = if cfg.show_in_capture { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE };
                unsafe { SetWindowDisplayAffinity(hwnd, affinity); }
            }
        } else {
            let _ = ov.hide();
        }
    }

    // A foreground window only suppresses the pet when it actually covers its whole monitor.
    // SHQueryUserNotificationState reports QUNS_BUSY on plenty of normal desktops and hid the pet everywhere.
    fn is_fullscreen() -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg == 0 { return false; }
            let mut cls = [0u16; 64];
            let n = GetClassNameW(fg, cls.as_mut_ptr(), cls.len() as i32);
            if n <= 0 { return false; }
            let class = String::from_utf16_lossy(&cls[..n as usize]).to_ascii_lowercase();
            // Desktop, taskbar, and our own overlay never count as a fullscreen app.
            if matches!(class.as_str(), "progman" | "workerw" | "shell_traywnd" | "shell_secondarytraywnd" | "tauri window") {
                return false;
            }
            let mut wr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if GetWindowRect(fg, &mut wr) == 0 { return false; }
            let w = wr.right - wr.left;
            let h = wr.bottom - wr.top;
            if w <= 0 || h <= 0 { return false; }
            let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cb_size: std::mem::size_of::<MONITORINFO>() as u32, rc_monitor: RECT { left: 0, top: 0, right: 0, bottom: 0 }, rc_work: RECT { left: 0, top: 0, right: 0, bottom: 0 }, dw_flags: 0 };
            if GetMonitorInfoW(mon, &mut mi) == 0 { return false; }
            let m = mi.rc_monitor;
            let mw = m.right - m.left;
            let mh = m.bottom - m.top;
            // 2 px tolerance for DPI rounding; a borderless fullscreen window matches its monitor.
            (w - mw).abs() <= 2 && (h - mh).abs() <= 2 && (wr.left - m.left).abs() <= 2 && (wr.top - m.top).abs() <= 2
        }
    }

    pub fn spawn_input(app: AppHandle) {
        let app_hk = app.clone();
        std::thread::spawn(move || unsafe {
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), GetModuleHandleW(std::ptr::null()), 0);
            HOOK.store(hook as usize, Ordering::Relaxed);
            RegisterHotKey(0, 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, b'P' as u32);
            RegisterHotKey(0, 2, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, b'S' as u32);
            RegisterHotKey(0, 3, MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, b'C' as u32);
            let mut msg = MSG { hwnd: 0, message: 0, w_param: 0, l_param: 0, time: 0, pt: POINT { x: 0, y: 0 } };
            while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                if msg.message == WM_HOTKEY {
                    if msg.w_param == 1 {
                        if let Some(st) = app_hk.try_state::<SharedState>() {
                            let mut next = None;
                            if let Ok(mut g) = st.0.lock() { g.paused = !g.paused; next = Some(g.clone()); }
                            if let Some(c) = next { broadcast_config(&app_hk, &c); }
                        }
                    } else if msg.w_param == 2 {
                        let ah = app_hk.clone();
                        tauri::async_runtime::spawn(async move { open_or_focus_studio(ah).await });
                    } else if msg.w_param == 3 {
                        if let Some(st) = app_hk.try_state::<SharedState>() {
                            let mut next = None;
                            if let Ok(mut g) = st.0.lock() { g.enabled = !g.enabled; next = Some(g.clone()); }
                            if let Some(c) = next { broadcast_config(&app_hk, &c); }
                        }
                    }
                }
                TranslateMessage(&msg); DispatchMessageW(&msg);
            }
            UnregisterHotKey(0, 1); UnregisterHotKey(0, 2); UnregisterHotKey(0, 3);
            if hook != 0 { UnhookWindowsHookEx(hook); }
        });

        std::thread::spawn(move || {
            let (mut pl, mut pr, mut pm) = (false, false, false);
            let mut prev_b = (0, 0, 0, 0);
            let mut ticks: u64 = 0;
            let mut fs = false;
            loop {
                ticks += 1;
                let (vx, vy, vw, vh) = virtual_bounds();
                if (vx, vy, vw, vh) != prev_b {
                    prev_b = (vx, vy, vw, vh);
                    if let Some(ov) = app.get_webview_window("overlay") {
                        if let Ok(hwnd) = ov.hwnd() { span_virtual_screen(hwnd.0 as isize); }
                    }
                }
                if ticks % 30 == 0 { fs = is_fullscreen(); }
                let mut pt = POINT { x: 0, y: 0 };
                let _ = unsafe { GetCursorPos(&mut pt) };
                let (l, r, m) = unsafe { (GetAsyncKeyState(VK_LBUTTON) < 0, GetAsyncKeyState(VK_RBUTTON) < 0, GetAsyncKeyState(VK_MBUTTON) < 0) };
                let down = if l && !pl { Some("left") } else if r && !pr { Some("right") } else if m && !pm { Some("both") } else { None };
                pl = l; pr = r; pm = m;
                let _ = app.emit_to("overlay", "pet:input", InputPacket {
                    nx: (pt.x - vx) as f64 / vw as f64,
                    ny: (pt.y - vy) as f64 / vh as f64,
                    down,
                    wheel_x: WHEEL_X.swap(0, Ordering::Relaxed),
                    wheel_y: -WHEEL_Y.swap(0, Ordering::Relaxed),
                    fullscreen: fs,
                });
                std::thread::sleep(Duration::from_millis(16));
            }
        });
    }
}

/* ─────────────────────────── macOS ─────────────────────────── */
#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::ffi::c_void;
    use std::time::Duration;

    #[repr(C)] #[derive(Clone, Copy)] struct CGPoint { x: f64, y: f64 }
    #[repr(C)] #[derive(Clone, Copy)] struct CGSize { width: f64, height: f64 }
    #[repr(C)] #[derive(Clone, Copy)] struct CGRect { origin: CGPoint, size: CGSize }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *const c_void) -> CGPoint;
        fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" { fn CFRelease(cf: *const c_void); }

    pub fn setup_overlay(ov: &tauri::WebviewWindow) {
        let b = unsafe { CGDisplayBounds(CGMainDisplayID()) };
        let _ = ov.set_ignore_cursor_events(true);
        let _ = ov.set_visible_on_all_workspaces(true);
        let _ = ov.set_position(tauri::LogicalPosition::new(b.origin.x, b.origin.y));
        let _ = ov.set_size(tauri::LogicalSize::new(b.size.width.max(1.0), b.size.height.max(1.0)));
    }

    pub fn apply_window_state(ov: &tauri::WebviewWindow, cfg: &PetConfig) {
        if cfg.enabled { let _ = ov.show(); } else { let _ = ov.hide(); }
    }

    pub fn spawn_input(app: AppHandle) {
        std::thread::spawn(move || {
            let (mut pl, mut pr, mut pm) = (false, false, false);
            loop {
                let b = unsafe { CGDisplayBounds(CGMainDisplayID()) };
                let pt = unsafe {
                    let ev = CGEventCreate(std::ptr::null());
                    if ev.is_null() { CGPoint { x: 0.0, y: 0.0 } } else { let p = CGEventGetLocation(ev); CFRelease(ev); p }
                };
                let (l, r, m) = unsafe {
                    (CGEventSourceButtonState(0, 0), CGEventSourceButtonState(0, 1), CGEventSourceButtonState(0, 2))
                };
                let down = if l && !pl { Some("left") } else if r && !pr { Some("right") } else if m && !pm { Some("both") } else { None };
                pl = l; pr = r; pm = m;
                let _ = app.emit_to("overlay", "pet:input", InputPacket {
                    nx: (pt.x - b.origin.x) / b.size.width.max(1.0),
                    ny: (pt.y - b.origin.y) / b.size.height.max(1.0),
                    down,
                    wheel_x: 0,
                    wheel_y: 0,
                    fullscreen: false,
                });
                std::thread::sleep(Duration::from_millis(16));
            }
        });
    }
}

fn build_tray(app: &AppHandle, cfg: &PetConfig) -> tauri::Result<TrayHandles> {
    let pets = [
        ("calico", "Calico Cat"), ("tuxedo", "Tuxedo Cat"), ("black", "Noir Cat"), ("orange", "Orange Tabby"), ("ragdoll", "Ragdoll Cat"),
        ("collie", "Collie Pup"), ("golden", "Golden Retriever"), ("spitz", "Spitz Pup"), ("dog", "Brown Dog"), ("dachshund", "Dachshund"), ("fox", "Red Fox"),
        ("lamb", "Cloud Lamb"), ("ram", "Horned Lamb"), ("stoat", "Winter Stoat"), ("redpanda", "Red Panda"), ("crab", "Crab"),
    ];
    let mut pet_items = Vec::new();
    for (id, name) in pets {
        pet_items.push(MenuItem::with_id(app, format!("pet:{id}"), name, true, None::<&str>)?);
    }
    let pet_refs: Vec<&dyn tauri::menu::IsMenuItem<_>> =
        pet_items.iter().map(|i| i as &dyn tauri::menu::IsMenuItem<_>).collect();
    let pet_menu = Submenu::with_items(app, "Switch Companion", true, &pet_refs)?;
    let m_studio = MenuItem::with_id(app, "studio", "Open Studio & Voices…", true, None::<&str>)?;
    let m_enabled = CheckMenuItem::with_id(app, "enabled", "Cursor Companion (Alt+Shift+C)", true, cfg.enabled, None::<&str>)?;
    let m_pause = CheckMenuItem::with_id(app, "pause", "Pause Overlay", true, cfg.paused, None::<&str>)?;
    let m_sound = CheckMenuItem::with_id(app, "sound", "Real Animal Voices", true, cfg.sound, None::<&str>)?;
    let m_quit = MenuItem::with_id(app, "quit", "Quit Pet Studio", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&m_studio, &pet_menu, &sep, &m_enabled, &m_pause, &m_sound, &sep, &m_quit])?;

    let mut builder = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .tooltip("Pet Companion Studio")
        .show_menu_on_left_click(true)
        .on_menu_event(|app, ev| {
            let id = ev.id.as_ref();
            if id == "quit" { app.exit(0); return; }
            if id == "studio" {
                let ah = app.clone();
                tauri::async_runtime::spawn(async move { open_or_focus_studio(ah).await });
                return;
            }
            if let Some(st) = app.try_state::<SharedState>() {
                let mut updated = None;
                if let Ok(mut g) = st.0.lock() {
                    if let Some(pet) = id.strip_prefix("pet:") { g.pet = pet.into(); updated = Some(g.clone()); }
                    else if id == "enabled" { g.enabled = !g.enabled; updated = Some(g.clone()); }
                    else if id == "pause" { g.paused = !g.paused; updated = Some(g.clone()); }
                    else if id == "sound" { g.sound = !g.sound; updated = Some(g.clone()); }
                }
                if let Some(c) = updated { broadcast_config(app, &c); }
            }
        });
    if let Some(icon) = app.default_window_icon() { builder = builder.icon(icon.clone()); }
    builder.build(app)?;
    Ok(TrayHandles { enabled: m_enabled, pause: m_pause, sound: m_sound })
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let cfg = load_config(app.handle());
            app.manage(SharedState(Mutex::new(cfg.clone())));

            if let Some(ov) = app.get_webview_window("overlay") {
                #[cfg(target_os = "windows")]
                win::setup_overlay(&ov);
                #[cfg(target_os = "macos")]
                mac::setup_overlay(&ov);
                #[cfg(target_os = "windows")]
                win::apply_window_state(&ov, &cfg);
                #[cfg(target_os = "macos")]
                mac::apply_window_state(&ov, &cfg);
            }

            let handles = build_tray(app.handle(), &cfg)?;
            app.manage(handles);

            #[cfg(target_os = "windows")]
            win::spawn_input(app.handle().clone());
            #[cfg(target_os = "macos")]
            mac::spawn_input(app.handle().clone());

            let ah = app.handle().clone();
            tauri::async_runtime::spawn(async move { open_or_focus_studio(ah).await });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![set_pref, get_config])
        .build(tauri::generate_context!())
        .expect("error building Pet Companion Studio")
        .run(|app_handle, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                let ah = app_handle.clone();
                tauri::async_runtime::spawn(async move { open_or_focus_studio(ah).await });
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app_handle, event);
        });
}
