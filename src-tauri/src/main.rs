#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

#[cfg(target_os = "windows")]
const BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,CalculateNativeWinOcclusion --autoplay-policy=no-user-gesture-required --disable-background-timer-throttling --disable-backgrounding-occluded-windows --disable-renderer-backgrounding";

const PET_IDS: [&str; 11] = [
    "black", "calico", "tuxedo", "orange", "collie", "golden", "spitz", "dog", "fox", "redpanda", "ram",
];
const ACTION_KEYS: [&str; 8] = ["click", "scroll", "drag", "shake", "pet", "sleep", "volumeKeys", "loading"];
const HOTKEY_DEFAULT: &str = "Alt + Shift + C";

// One tray, one overlay, one config writer. A second launch pokes the first instead.
#[cfg(target_os = "windows")]
mod single {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::time::Duration;

    const ERROR_ALREADY_EXISTS: u32 = 183;
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    const MUTEX_NAME: &str = "Local\\PetCompanionStudio.SingleInstance";
    const EVENT_NAME: &str = "Local\\PetCompanionStudio.ShowStudio";

    static STUDIO_EVENT: AtomicIsize = AtomicIsize::new(0);

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attrs: *mut core::ffi::c_void, owner: i32, name: *const u16) -> isize;
        fn CreateEventW(attrs: *mut core::ffi::c_void, manual_reset: i32, initial: i32, name: *const u16) -> isize;
        fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
        fn SetEvent(event: isize) -> i32;
        fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
        fn CloseHandle(handle: isize) -> i32;
        fn GetLastError() -> u32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn acquire() -> bool {
        let name = wide(MUTEX_NAME);
        let _guard = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
        let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if exists {
            let ev_name = wide(EVENT_NAME);
            let ev = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, ev_name.as_ptr()) };
            if ev != 0 {
                unsafe { SetEvent(ev); CloseHandle(ev); }
            }
            return false;
        }
        let ev_name = wide(EVENT_NAME);
        let ev = unsafe { CreateEventW(std::ptr::null_mut(), 0, 0, ev_name.as_ptr()) };
        STUDIO_EVENT.store(ev, Ordering::Relaxed);
        true
    }

    pub fn spawn_waiter(app: tauri::AppHandle) {
        let ev = STUDIO_EVENT.load(Ordering::Relaxed);
        if ev == 0 { return; }
        std::thread::spawn(move || loop {
            unsafe { WaitForSingleObject(ev, u32::MAX); }
            let ah = app.clone();
            tauri::async_runtime::spawn(async move { super::open_or_focus_studio(ah).await });
            std::thread::sleep(Duration::from_millis(80));
        });
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PetLook {
    fur: String,
    eye_ring: String,
    outline: String,
    shading: bool,
}

impl Default for PetLook {
    fn default() -> Self {
        Self { fur: String::new(), eye_ring: String::new(), outline: "normal".into(), shading: true }
    }
}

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
    show_everywhere: bool,
    marker_type: String,
    marker_size: u8,
    marker_color: String,
    start_at_login: bool,
    hotkey: String,
    pet_size: u8,
    new_year_hat: bool,
    new_year_lights: bool,
    new_year_snow: bool,
    per_pet_looks: BTreeMap<String, PetLook>,
    actions: BTreeMap<String, bool>,
}

impl Default for PetConfig {
    fn default() -> Self {
        let mut actions = BTreeMap::new();
        for key in ACTION_KEYS { actions.insert(key.to_string(), true); }
        Self {
            pet: "calico".into(), sound: true, paused: false,
            enabled: true, volume: 70,
            fur: String::new(), eye_ring: String::new(),
            outline: "normal".into(), shading: true,
            keep_cursor: false, pointer_front: true,
            show_in_capture: false, stay_visible: true,
            fps_cap: 60,
            show_everywhere: false,
            marker_type: "dot".into(), marker_size: 100, marker_color: String::new(),
            start_at_login: false, hotkey: HOTKEY_DEFAULT.into(),
            pet_size: 100, new_year_hat: true, new_year_lights: true, new_year_snow: true,
            per_pet_looks: BTreeMap::new(), actions,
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

/* ─────────────────────────── HOTKEY MODEL ─────────────────────────── */
#[derive(Debug, Clone, PartialEq, Eq)]
struct HotkeySpec {
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
    key: String,
}

fn canonical_key(tok: &str) -> Option<String> {
    let up = tok.to_ascii_uppercase();
    if up.len() == 1 {
        let c = up.chars().next()?;
        if c.is_ascii_alphanumeric() { return Some(up); }
        if matches!(c, ',' | '.' | '/' | ';' | '\'' | '[' | ']' | '\\' | '-' | '=' | '`') { return Some(up); }
        return None;
    }
    if let Some(rest) = up.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u8>() {
            if (1..=24).contains(&n) && rest == n.to_string() { return Some(format!("F{n}")); }
        }
    }
    let canon = match up.as_str() {
        "SPACE" => "SPACE",
        "ENTER" | "RETURN" => "ENTER",
        "ESC" | "ESCAPE" => "ESCAPE",
        "TAB" => "TAB",
        "BACKSPACE" | "BACK" => "BACKSPACE",
        "DELETE" | "DEL" => "DELETE",
        "INSERT" | "INS" => "INSERT",
        "HOME" => "HOME",
        "END" => "END",
        "PAGEUP" | "PGUP" => "PAGEUP",
        "PAGEDOWN" | "PGDN" => "PAGEDOWN",
        "UP" | "ARROWUP" => "ARROWUP",
        "DOWN" | "ARROWDOWN" => "ARROWDOWN",
        "LEFT" | "ARROWLEFT" => "ARROWLEFT",
        "RIGHT" | "ARROWRIGHT" => "ARROWRIGHT",
        "PRINTSCREEN" | "PRTSC" => "PRINTSCREEN",
        "PAUSE" => "PAUSE",
        "CAPSLOCK" => "CAPSLOCK",
        "NUMLOCK" => "NUMLOCK",
        "SCROLLLOCK" => "SCROLLLOCK",
        _ => return None,
    };
    Some(canon.to_string())
}

fn is_fkey(key: &str) -> bool {
    match key.strip_prefix('F') {
        Some(rest) => rest.parse::<u8>().map(|n| (1..=24).contains(&n) && n.to_string() == rest).unwrap_or(false),
        None => false,
    }
}

fn parse_hotkey(input: &str) -> Option<HotkeySpec> {
    let mut spec = HotkeySpec { ctrl: false, alt: false, shift: false, meta: false, key: String::new() };
    let mut saw_key = false;
    for raw in input.split('+') {
        let t = raw.trim();
        if t.is_empty() { return None; }
        match t.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => spec.ctrl = true,
            "alt" | "option" | "opt" => spec.alt = true,
            "shift" => spec.shift = true,
            "meta" | "cmd" | "command" | "win" | "super" => spec.meta = true,
            _ => {
                if saw_key { return None; }
                spec.key = canonical_key(t)?;
                saw_key = true;
            }
        }
    }
    if !saw_key { return None; }
    if !(spec.ctrl || spec.alt || spec.shift || spec.meta || is_fkey(&spec.key)) { return None; }
    Some(spec)
}

fn format_hotkey(spec: &HotkeySpec) -> String {
    let mut parts: Vec<String> = Vec::new();
    if spec.ctrl { parts.push("Ctrl".into()); }
    if spec.alt { parts.push("Alt".into()); }
    if spec.shift { parts.push("Shift".into()); }
    if spec.meta { parts.push(if cfg!(target_os = "macos") { "Cmd".into() } else { "Meta".into() }); }
    parts.push(spec.key.clone());
    parts.join(" + ")
}

fn valid_hotkey(s: &str) -> bool {
    match parse_hotkey(s) {
        Some(spec) => {
            #[cfg(target_os = "windows")]
            { return win::hotkey_vk(&spec.key).is_some(); }
            #[cfg(target_os = "macos")]
            { return mac::hotkey_keycode(&spec.key).is_some(); }
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            { let _ = spec; true }
        }
        None => false,
    }
}

fn valid_hex6(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn norm_look(l: &mut PetLook) {
    if !valid_hex6(&l.fur) { l.fur.clear(); }
    if !valid_hex6(&l.eye_ring) { l.eye_ring.clear(); }
    if !matches!(l.outline.as_str(), "thin" | "normal" | "thick" | "none") { l.outline = "normal".into(); }
}

fn sync_flat_look(cfg: &mut PetConfig) {
    let cur = cfg.per_pet_looks.get(&cfg.pet).cloned().unwrap_or_default();
    cfg.fur = cur.fur;
    cfg.eye_ring = cur.eye_ring;
    cfg.outline = cur.outline;
    cfg.shading = cur.shading;
}

fn current_look_mut(cfg: &mut PetConfig) -> &mut PetLook {
    let key = cfg.pet.clone();
    let look = cfg.per_pet_looks.entry(key).or_default();
    norm_look(look);
    look
}

fn normalize_config(cfg: &mut PetConfig) {
    if !PET_IDS.contains(&cfg.pet.as_str()) { cfg.pet = "calico".into(); }
    cfg.volume = cfg.volume.min(100);
    cfg.fps_cap = cfg.fps_cap.clamp(15, 60);
    cfg.pet_size = cfg.pet_size.clamp(60, 140);
    cfg.marker_size = cfg.marker_size.clamp(60, 160);
    if !matches!(cfg.marker_type.as_str(), "dot" | "own") { cfg.marker_type = "dot".into(); }
    cfg.keep_cursor = cfg.marker_type == "own";
    if !cfg.marker_color.is_empty() && !valid_hex6(&cfg.marker_color) { cfg.marker_color.clear(); }
    if valid_hotkey(&cfg.hotkey) {
        if let Some(spec) = parse_hotkey(&cfg.hotkey) { cfg.hotkey = format_hotkey(&spec); }
    } else {
        cfg.hotkey = HOTKEY_DEFAULT.into();
    }
    let old_looks = std::mem::take(&mut cfg.per_pet_looks);
    let mut looks = BTreeMap::new();
    for (k, mut v) in old_looks {
        if PET_IDS.contains(&k.as_str()) {
            norm_look(&mut v);
            looks.insert(k, v);
        }
    }
    cfg.per_pet_looks = looks;
    let old_actions = std::mem::take(&mut cfg.actions);
    let mut actions = BTreeMap::new();
    for key in ACTION_KEYS {
        let value = old_actions.get(key).copied().unwrap_or(true);
        actions.insert(key.to_string(), value);
    }
    cfg.actions = actions;
    sync_flat_look(cfg);
}

fn parse_config_str(s: &str) -> PetConfig {
    let raw: serde_json::Value = match serde_json::from_str(s) {
        Ok(v) => v,
        Err(_) => {
            let mut cfg = PetConfig::default();
            normalize_config(&mut cfg);
            return cfg;
        }
    };
    let legacy_no_marker = raw.get("markerType").is_none();
    let legacy_keep = raw.get("keepCursor").and_then(|v| v.as_bool());
    let mut cfg: PetConfig = serde_json::from_value(raw.clone()).unwrap_or_default();
    if legacy_no_marker {
        cfg.marker_type = if legacy_keep == Some(true) { "own".into() } else { "dot".into() };
    }
    let has_per_pet = raw.get("perPetLooks").and_then(|v| v.as_object()).map(|o| !o.is_empty()).unwrap_or(false);
    if !has_per_pet {
        let look = PetLook { fur: cfg.fur.clone(), eye_ring: cfg.eye_ring.clone(), outline: cfg.outline.clone(), shading: cfg.shading };
        if !look.fur.is_empty() || !look.eye_ring.is_empty() || look.outline != "normal" || !look.shading {
            let pet = if PET_IDS.contains(&cfg.pet.as_str()) { cfg.pet.clone() } else { "calico".into() };
            cfg.per_pet_looks.insert(pet, look);
        }
    }
    normalize_config(&mut cfg);
    cfg
}

#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/* ─────────────────────────── CONFIG / IPC ─────────────────────────── */
fn config_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    let dir = app.path().app_config_dir().ok()?;
    let _ = std::fs::create_dir_all(&dir);
    Some(dir.join("pet-config.json"))
}

fn load_config(app: &AppHandle) -> PetConfig {
    let cfg = config_path(app)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| parse_config_str(&s))
        .unwrap_or_default();
    let mut cfg = cfg;
    normalize_config(&mut cfg);
    cfg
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
        let _ = tray.enabled.set_text(format!("Cursor Companion ({})", cfg.hotkey));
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

fn toggle_flag(app: &AppHandle, which: &str) {
    let mut updated = None;
    if let Some(st) = app.try_state::<SharedState>() {
        if let Ok(mut g) = st.0.lock() {
            match which {
                "enabled" => g.enabled = !g.enabled,
                "paused" => g.paused = !g.paused,
                "sound" => g.sound = !g.sound,
                _ => return,
            }
            updated = Some(g.clone());
        }
    }
    if let Some(c) = updated { broadcast_config(app, &c); }
}

fn apply_start_at_login(enable: bool) {
    #[cfg(target_os = "windows")]
    win::apply_start_at_login(enable);
    #[cfg(target_os = "macos")]
    mac::apply_start_at_login(enable);
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = enable;
}

fn reload_hotkey(app: &AppHandle, cfg: &PetConfig) {
    #[cfg(target_os = "windows")]
    {
        let _ = (app, cfg);
        win::reload_hotkey();
    }
    #[cfg(target_os = "macos")]
    mac::reload_hotkey(app, cfg);
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = (app, cfg);
}

fn quit_app_impl(app: &AppHandle) {
    #[cfg(target_os = "windows")]
    win::restore_system_cursor();
    #[cfg(target_os = "macos")]
    mac::restore_system_cursor();
    app.exit(0);
}

#[tauri::command]
fn get_config(state: State<'_, SharedState>) -> PetConfig {
    state.0.lock().map(|g| g.clone()).unwrap_or_default()
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    quit_app_impl(&app);
}

#[tauri::command]
fn set_pref(app: AppHandle, state: State<'_, SharedState>, key: String, value: serde_json::Value) {
    let mut updated = None;
    let mut hotkey_changed = false;
    let mut login_changed = false;
    if let Ok(mut g) = state.0.lock() {
        let before_hotkey = g.hotkey.clone();
        let before_login = g.start_at_login;
        match key.as_str() {
            "pet" => if let Some(s) = value.as_str() {
                if PET_IDS.contains(&s) { g.pet = s.into(); }
            },
            "sound" => if let Some(b) = value.as_bool() { g.sound = b; },
            "paused" => if let Some(b) = value.as_bool() { g.paused = b; },
            "enabled" => if let Some(b) = value.as_bool() { g.enabled = b; },
            "volume" => if let Some(n) = value.as_u64() { g.volume = n.min(100) as u8; },
            "fur" => if let Some(s) = value.as_str() { current_look_mut(&mut g).fur = s.into(); },
            "eyeRing" => if let Some(s) = value.as_str() { current_look_mut(&mut g).eye_ring = s.into(); },
            "outline" => if let Some(s) = value.as_str() {
                if matches!(s, "thin" | "normal" | "thick" | "none") { current_look_mut(&mut g).outline = s.into(); }
            },
            "shading" => if let Some(b) = value.as_bool() { current_look_mut(&mut g).shading = b; },
            "keepCursor" => if let Some(b) = value.as_bool() { g.marker_type = if b { "own".into() } else { "dot".into() }; },
            "markerType" => if let Some(s) = value.as_str() {
                if matches!(s, "dot" | "own") { g.marker_type = s.into(); }
            },
            "markerSize" => if let Some(n) = value.as_u64() { g.marker_size = n.clamp(60, 160) as u8; },
            "markerColor" => if let Some(s) = value.as_str() { g.marker_color = s.into(); },
            "pointerFront" | "alwaysInFront" => if let Some(b) = value.as_bool() { g.pointer_front = b; },
            "showEverywhere" => if let Some(b) = value.as_bool() { g.show_everywhere = b; },
            "showInCapture" => if let Some(b) = value.as_bool() { g.show_in_capture = b; },
            "stayVisible" => if let Some(b) = value.as_bool() { g.stay_visible = b; },
            "startAtLogin" => if let Some(b) = value.as_bool() { g.start_at_login = b; },
            "hotkey" => if let Some(s) = value.as_str() {
                if let Some(spec) = parse_hotkey(s) { g.hotkey = format_hotkey(&spec); }
            },
            "petSize" => if let Some(n) = value.as_u64() { g.pet_size = n.clamp(60, 140) as u8; },
            "fpsCap" => if let Some(n) = value.as_u64() { g.fps_cap = n.clamp(15, 60) as u8; },
            "newYearHat" => if let Some(b) = value.as_bool() { g.new_year_hat = b; },
            "newYearLights" => if let Some(b) = value.as_bool() { g.new_year_lights = b; },
            "newYearSnow" => if let Some(b) = value.as_bool() { g.new_year_snow = b; },
            "perPetLooks" => if let Ok(map) = serde_json::from_value::<BTreeMap<String, PetLook>>(value.clone()) {
                g.per_pet_looks = map;
            },
            "actions" => if let Some(obj) = value.as_object() {
                for k in ACTION_KEYS {
                    if let Some(b) = obj.get(k).and_then(|v| v.as_bool()) {
                        g.actions.insert(k.to_string(), b);
                    }
                }
            },
            _ => {}
        }
        normalize_config(&mut g);
        hotkey_changed = g.hotkey != before_hotkey;
        login_changed = g.start_at_login != before_login;
        updated = Some(g.clone());
    }
    if let Some(cfg) = updated {
        if login_changed { apply_start_at_login(cfg.start_at_login); }
        broadcast_config(&app, &cfg);
        if hotkey_changed { reload_hotkey(&app, &cfg); }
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
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicI8, AtomicI32, AtomicU32, AtomicUsize, Ordering};
    use std::time::Duration;

    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    const WS_EX_NOACTIVATE: isize = 0x0800_0000;
    const HWND_TOPMOST: isize = -1;
    const SWP_NOACTIVATE: u32 = 0x0010;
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
    const WM_HOTKEY_RELOAD: u32 = 0x8001;
    const PM_NOREMOVE: u32 = 0x0000;
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_WIN: u32 = 0x0008;
    const MOD_NOREPEAT: u32 = 0x4000;
    const WDA_NONE: u32 = 0x0000_0000;
    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
    const SPI_SETCURSORS: u32 = 0x0057;
    const SPIF_SENDCHANGE: u32 = 0x0002;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const OCR_IDS: [u32; 16] = [
        32512, 32513, 32514, 32515, 32516, 32640, 32641, 32642,
        32643, 32644, 32645, 32646, 32648, 32649, 32650, 32651,
    ];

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
        fn PeekMessageW(lp_msg: *mut MSG, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
        fn PostThreadMessageW(tid: u32, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn TranslateMessage(lp_msg: *const MSG) -> i32;
        fn DispatchMessageW(lp_msg: *const MSG) -> isize;
        fn RegisterHotKey(hwnd: isize, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: isize, id: i32) -> i32;
        fn SetWindowDisplayAffinity(hwnd: isize, affinity: u32) -> i32;
        fn CreateCursor(hinst: isize, x_hot: i32, y_hot: i32, w: i32, h: i32, and_plane: *const u8, xor_plane: *const u8) -> isize;
        fn SetSystemCursor(hcur: isize, id: u32) -> i32;
        fn SystemParametersInfoW(action: u32, param: u32, pv: *mut u8, win_ini: u32) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    }
    #[link(name = "kernel32")] extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentThreadId() -> u32;
    }

    static WHEEL_Y: AtomicI32 = AtomicI32::new(0);
    static WHEEL_X: AtomicI32 = AtomicI32::new(0);
    static HOOK: AtomicUsize = AtomicUsize::new(0);
    static HOTKEY_TID: AtomicU32 = AtomicU32::new(0);
    static LOGIN_STATE: AtomicI8 = AtomicI8::new(-1);
    static CURSOR_HIDDEN: AtomicBool = AtomicBool::new(false);
    static CURSOR_LOCK: Mutex<()> = Mutex::new(());

    pub fn hotkey_vk(key: &str) -> Option<u32> {
        let bytes = key.as_bytes();
        if bytes.len() == 1 && bytes[0].is_ascii_uppercase() { return Some(bytes[0] as u32); }
        if bytes.len() == 1 && bytes[0].is_ascii_digit() { return Some(bytes[0] as u32); }
        if let Some(rest) = key.strip_prefix('F') {
            if let Ok(n) = rest.parse::<u32>() {
                if (1..=24).contains(&n) && rest == n.to_string() { return Some(0x70 + n - 1); }
            }
        }
        Some(match key {
            "SPACE" => 0x20,
            "ENTER" => 0x0D,
            "ESCAPE" => 0x1B,
            "TAB" => 0x09,
            "BACKSPACE" => 0x08,
            "DELETE" => 0x2E,
            "INSERT" => 0x2D,
            "HOME" => 0x24,
            "END" => 0x23,
            "PAGEUP" => 0x21,
            "PAGEDOWN" => 0x22,
            "ARROWLEFT" => 0x25,
            "ARROWUP" => 0x26,
            "ARROWRIGHT" => 0x27,
            "ARROWDOWN" => 0x28,
            "PRINTSCREEN" => 0x2C,
            "PAUSE" => 0x13,
            "CAPSLOCK" => 0x14,
            "NUMLOCK" => 0x90,
            "SCROLLLOCK" => 0x91,
            "," => 0xBC,
            "." => 0xBE,
            "/" => 0xBF,
            ";" => 0xBA,
            "'" => 0xDE,
            "[" => 0xDB,
            "]" => 0xDD,
            "\\" => 0xDC,
            "-" => 0xBD,
            "=" => 0xBB,
            "`" => 0xC0,
            _ => return None,
        })
    }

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

    // Resize/position only: never include SWP_SHOWWINDOW here. The input loop calls
    // this on startup and monitor changes, and showing from there resurrects a
    // disabled overlay.
    fn span_virtual_screen(hwnd: isize) {
        let (x, y, w, h) = virtual_bounds();
        unsafe { SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE); }
    }

    pub fn apply_window_state(ov: &tauri::WebviewWindow, cfg: &PetConfig) {
        if cfg.enabled {
            let _ = ov.show();
            if let Ok(h) = ov.hwnd() {
                let hwnd = h.0 as isize;
                let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
                unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE); }
                span_virtual_screen(hwnd);
                let affinity = if cfg.show_in_capture { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE };
                unsafe { SetWindowDisplayAffinity(hwnd, affinity); }
            }
        } else {
            let _ = ov.hide();
        }
        let hide = cfg.enabled && !cfg.paused && !cfg.keep_cursor && !(is_fullscreen() && !cfg.stay_visible) && !foreground_is_self();
        set_system_cursor_hidden(hide, false);
    }

    // Replace every standard cursor with a transparent one while the pet is
    // acting as the pointer. Restored with SPI_SETCURSORS on disable/pause/exit.
    fn foreground_is_self() -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg == 0 { return false; }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, &mut pid);
            pid == GetCurrentProcessId()
        }
    }

    unsafe fn apply_blank_cursors() {
        let and_plane = [0xFFu8; 128];
        let xor_plane = [0u8; 128];
        let hinst = GetModuleHandleW(std::ptr::null());
        for id in OCR_IDS {
            let h = CreateCursor(hinst, 0, 0, 32, 32, and_plane.as_ptr(), xor_plane.as_ptr());
            if h != 0 { SetSystemCursor(h, id); }
        }
    }

    pub fn set_system_cursor_hidden(hide: bool, force: bool) {
        let _guard = CURSOR_LOCK.lock();
        let was = CURSOR_HIDDEN.load(Ordering::Relaxed);
        if hide {
            if !was || force {
                unsafe { apply_blank_cursors(); }
                CURSOR_HIDDEN.store(true, Ordering::Relaxed);
            }
        } else if was {
            unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, std::ptr::null_mut(), SPIF_SENDCHANGE); }
            CURSOR_HIDDEN.store(false, Ordering::Relaxed);
        }
    }

    pub fn restore_system_cursor() {
        set_system_cursor_hidden(false, false);
    }

    pub fn apply_start_at_login(enable: bool) {
        let want: i8 = if enable { 1 } else { 0 };
        if LOGIN_STATE.swap(want, Ordering::Relaxed) == want { return; }
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(_) => { LOGIN_STATE.store(-1, Ordering::Relaxed); return; }
        };
        let status = if enable {
            let value = format!("\"{}\"", exe.display());
            Command::new("reg")
                .args(["add", RUN_KEY, "/v", "PetCompanionStudio", "/t", "REG_SZ", "/d", &value, "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
        } else {
            Command::new("reg")
                .args(["delete", RUN_KEY, "/v", "PetCompanionStudio", "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
        };
        if !matches!(status, Ok(s) if s.success()) {
            LOGIN_STATE.store(-1, Ordering::Relaxed);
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

    unsafe fn register_dynamic_hotkey(app: &AppHandle) {
        let hk = app.try_state::<SharedState>()
            .and_then(|st| st.0.lock().ok().map(|g| g.hotkey.clone()))
            .unwrap_or_default();
        if let Some(spec) = parse_hotkey(&hk) {
            let mut mods = MOD_NOREPEAT;
            if spec.ctrl { mods |= MOD_CONTROL; }
            if spec.alt { mods |= MOD_ALT; }
            if spec.shift { mods |= MOD_SHIFT; }
            if spec.meta { mods |= MOD_WIN; }
            if let Some(vk) = hotkey_vk(&spec.key) {
                RegisterHotKey(0, 3, mods, vk);
            }
        }
    }

    pub fn reload_hotkey() {
        let tid = HOTKEY_TID.load(Ordering::Relaxed);
        if tid != 0 {
            unsafe { PostThreadMessageW(tid, WM_HOTKEY_RELOAD, 0, 0); }
        }
    }

    pub fn spawn_input(app: AppHandle) {
        let app_hk = app.clone();
        std::thread::spawn(move || unsafe {
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), GetModuleHandleW(std::ptr::null()), 0);
            HOOK.store(hook as usize, Ordering::Relaxed);
            let mut msg = MSG { hwnd: 0, message: 0, w_param: 0, l_param: 0, time: 0, pt: POINT { x: 0, y: 0 } };
            PeekMessageW(&mut msg, 0, 0, 0, PM_NOREMOVE);
            HOTKEY_TID.store(GetCurrentThreadId(), Ordering::Relaxed);
            RegisterHotKey(0, 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, b'P' as u32);
            RegisterHotKey(0, 2, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, b'S' as u32);
            register_dynamic_hotkey(&app_hk);
            while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                if msg.message == WM_HOTKEY_RELOAD {
                    UnregisterHotKey(0, 3);
                    register_dynamic_hotkey(&app_hk);
                    continue;
                }
                if msg.message == WM_HOTKEY {
                    if msg.w_param == 1 {
                        toggle_flag(&app_hk, "paused");
                    } else if msg.w_param == 2 {
                        let ah = app_hk.clone();
                        tauri::async_runtime::spawn(async move { open_or_focus_studio(ah).await });
                    } else if msg.w_param == 3 {
                        toggle_flag(&app_hk, "enabled");
                    }
                }
                TranslateMessage(&msg); DispatchMessageW(&msg);
            }
            UnregisterHotKey(0, 1); UnregisterHotKey(0, 2); UnregisterHotKey(0, 3);
            HOTKEY_TID.store(0, Ordering::Relaxed);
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
                    let enabled = app.try_state::<SharedState>()
                        .and_then(|st| st.0.lock().ok().map(|g| g.enabled))
                        .unwrap_or(false);
                    if enabled {
                        if let Some(ov) = app.get_webview_window("overlay") {
                            if let Ok(hwnd) = ov.hwnd() { span_virtual_screen(hwnd.0 as isize); }
                        }
                    }
                }
                if ticks % 30 == 0 { fs = is_fullscreen(); }
                if ticks % 6 == 0 {
                    let (enabled, paused, stay, keep_cursor) = app.try_state::<SharedState>()
                        .and_then(|st| st.0.lock().ok().map(|g| (g.enabled, g.paused, g.stay_visible, g.keep_cursor)))
                        .unwrap_or((false, false, true, false));
                    let hide = enabled && !paused && !keep_cursor && !(fs && !stay) && !foreground_is_self();
                    set_system_cursor_hidden(hide, ticks % 180 == 0);
                }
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
    use std::sync::atomic::{AtomicI8, Ordering};
    use std::sync::OnceLock;
    use std::time::Duration;

    #[repr(C)] #[derive(Clone, Copy)] struct CGPoint { x: f64, y: f64 }
    #[repr(C)] #[derive(Clone, Copy)] struct CGSize { width: f64, height: f64 }
    #[repr(C)] #[derive(Clone, Copy)] struct CGRect { origin: CGPoint, size: CGSize }
    #[repr(C)] #[derive(Clone, Copy)] struct EventTypeSpec { event_class: u32, event_kind: u32 }
    #[repr(C)] #[derive(Clone, Copy)] struct EventHotKeyID { signature: u32, id: u32 }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGGetActiveDisplayList(max_displays: u32, active_displays: *mut u32, display_count: *mut u32) -> i32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGDisplayHideCursor(display: u32) -> i32;
        fn CGDisplayShowCursor(display: u32) -> i32;
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *const c_void) -> CGPoint;
        fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" { fn CFRelease(cf: *const c_void); }
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn GetApplicationEventTarget() -> *mut c_void;
        fn InstallEventHandler(
            target: *mut c_void,
            handler: Option<extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32>,
            num_types: usize,
            list: *const EventTypeSpec,
            user_data: *mut c_void,
            out_ref: *mut *mut c_void,
        ) -> i32;
        fn RegisterEventHotKey(hot_key_code: u32, modifiers: u32, id: EventHotKeyID, target: *mut c_void, options: u32, out_ref: *mut *mut c_void) -> i32;
        fn UnregisterEventHotKey(hot_key_ref: *mut c_void) -> i32;
        fn GetEventParameter(event: *mut c_void, name: u32, desired_type: u32, actual_type: *mut u32, max_size: usize, actual_size: *mut usize, data: *mut c_void) -> i32;
    }
    #[link(name = "AppKit", kind = "framework")]
    extern "C" { fn NSApplicationLoad() -> i8; }
    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const u8) -> *mut c_void;
        fn sel_registerName(name: *const u8) -> *mut c_void;
        fn objc_msgSend();
    }

    const HOTKEY_SIG: u32 = 0x5045_5443; // 'PETC'
    const HOTKEY_ID: u32 = 3;

    static CURSOR_HIDDEN_DISPLAYS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    static HOTKEY_APP: OnceLock<AppHandle> = OnceLock::new();
    static HOTKEY_REF: Mutex<Option<usize>> = Mutex::new(None);

    pub fn hotkey_keycode(key: &str) -> Option<u32> {
        Some(match key {
            "A" => 0x00, "S" => 0x01, "D" => 0x02, "F" => 0x03, "H" => 0x04, "G" => 0x05,
            "Z" => 0x06, "X" => 0x07, "C" => 0x08, "V" => 0x09, "B" => 0x0B, "Q" => 0x0C,
            "W" => 0x0D, "E" => 0x0E, "R" => 0x0F, "Y" => 0x10, "T" => 0x11,
            "1" => 0x12, "2" => 0x13, "3" => 0x14, "4" => 0x15, "6" => 0x16, "5" => 0x17,
            "=" => 0x18, "9" => 0x19, "7" => 0x1A, "-" => 0x1B, "8" => 0x1C, "0" => 0x1D,
            "]" => 0x1E, "O" => 0x1F, "U" => 0x20, "[" => 0x21, "I" => 0x22, "P" => 0x23,
            "ENTER" => 0x24, "L" => 0x25, "J" => 0x26, "'" => 0x27, "K" => 0x28, ";" => 0x29,
            "\\" => 0x2A, "," => 0x2B, "/" => 0x2C, "N" => 0x2D, "M" => 0x2E, "." => 0x2F,
            "TAB" => 0x30, "SPACE" => 0x31, "`" => 0x32, "BACKSPACE" => 0x33, "ESCAPE" => 0x35,
            "F1" => 0x7A, "F2" => 0x78, "F3" => 0x63, "F4" => 0x76, "F5" => 0x60, "F6" => 0x61,
            "F7" => 0x62, "F8" => 0x64, "F9" => 0x65, "F10" => 0x6D, "F11" => 0x67, "F12" => 0x6F,
            "F13" => 0x69, "F14" => 0x6B, "F15" => 0x71, "F16" => 0x6A, "F17" => 0x40, "F18" => 0x4F,
            "F19" => 0x50, "F20" => 0x5A,
            "ARROWLEFT" => 0x7B, "ARROWRIGHT" => 0x7C, "ARROWDOWN" => 0x7D, "ARROWUP" => 0x7E,
            "DELETE" => 0x75, "HOME" => 0x73, "END" => 0x77, "PAGEUP" => 0x74, "PAGEDOWN" => 0x79,
            "INSERT" => 0x72,
            _ => return None,
        })
    }

    fn active_displays() -> Vec<u32> {
        let mut count: u32 = 0;
        let ok = unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) };
        if ok == 0 && count > 0 {
            let mut ids = vec![0u32; count as usize];
            let mut got: u32 = 0;
            let ok2 = unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut got) };
            if ok2 == 0 && got > 0 {
                ids.truncate(got as usize);
                return ids;
            }
        }
        vec![unsafe { CGMainDisplayID() }]
    }

    fn active_bounds() -> CGRect {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for d in active_displays() {
            let b = unsafe { CGDisplayBounds(d) };
            min_x = min_x.min(b.origin.x);
            min_y = min_y.min(b.origin.y);
            max_x = max_x.max(b.origin.x + b.size.width);
            max_y = max_y.max(b.origin.y + b.size.height);
        }
        if !min_x.is_finite() || !min_y.is_finite() || max_x <= min_x || max_y <= min_y {
            return unsafe { CGDisplayBounds(CGMainDisplayID()) };
        }
        CGRect {
            origin: CGPoint { x: min_x, y: min_y },
            size: CGSize { width: max_x - min_x, height: max_y - min_y },
        }
    }

    fn sync_bounds(ov: &tauri::WebviewWindow) {
        let b = active_bounds();
        let _ = ov.set_position(tauri::LogicalPosition::new(b.origin.x, b.origin.y));
        let _ = ov.set_size(tauri::LogicalSize::new(b.size.width.max(1.0), b.size.height.max(1.0)));
    }

    pub fn setup_overlay(ov: &tauri::WebviewWindow) {
        let _ = ov.set_ignore_cursor_events(true);
        let _ = ov.set_visible_on_all_workspaces(true);
        sync_bounds(ov);
    }

    pub fn apply_window_state(ov: &tauri::WebviewWindow, cfg: &PetConfig) {
        if cfg.enabled {
            let _ = ov.show();
            sync_bounds(ov);
        } else {
            let _ = ov.hide();
        }
        let hide = cfg.enabled && !cfg.paused && !cfg.keep_cursor && !foreground_is_self();
        set_system_cursor_hidden(hide);
    }

    pub fn set_system_cursor_hidden(hide: bool) {
        let mut tracked = match CURSOR_HIDDEN_DISPLAYS.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if hide {
            for d in active_displays() {
                if !tracked.contains(&d) {
                    unsafe { CGDisplayHideCursor(d); }
                    tracked.push(d);
                }
            }
        } else {
            for d in tracked.drain(..) {
                unsafe { CGDisplayShowCursor(d); }
            }
        }
    }

    pub fn restore_system_cursor() {
        set_system_cursor_hidden(false);
    }

    pub fn apply_start_at_login(enable: bool) {
        static STATE: AtomicI8 = AtomicI8::new(-1);
        let want: i8 = if enable { 1 } else { 0 };
        if STATE.swap(want, Ordering::Relaxed) == want { return; }
        let home = match std::env::var("HOME") {
            Ok(h) if !h.is_empty() => h,
            _ => { STATE.store(-1, Ordering::Relaxed); return; }
        };
        let dir = std::path::Path::new(&home).join("Library").join("LaunchAgents");
        let path = dir.join("com.petstudio.companion.plist");
        let ok = if enable {
            let exe = match std::env::current_exe() {
                Ok(p) => p.display().to_string(),
                Err(_) => { STATE.store(-1, Ordering::Relaxed); return; }
            };
            let plist = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>com.petstudio.companion</string>\n  <key>ProgramArguments</key><array><string>{}</string></array>\n  <key>RunAtLoad</key><true/>\n  <key>KeepAlive</key><false/>\n</dict>\n</plist>\n",
                xml_escape(&exe)
            );
            std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, plist)).is_ok()
        } else {
            match std::fs::remove_file(&path) {
                Ok(_) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Err(_) => false,
            }
        };
        if !ok { STATE.store(-1, Ordering::Relaxed); }
    }

    unsafe fn msg_send_ptr(obj: *mut c_void, sel: *mut c_void) -> *mut c_void {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
        f(obj, sel)
    }

    unsafe fn msg_send_i32(obj: *mut c_void, sel: *mut c_void) -> i32 {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> i32 = std::mem::transmute(objc_msgSend as *const ());
        f(obj, sel)
    }

    fn foreground_is_self() -> bool {
        unsafe {
            let cls = objc_getClass(b"NSWorkspace\0".as_ptr());
            if cls.is_null() { return false; }
            let shared = msg_send_ptr(cls, sel_registerName(b"sharedWorkspace\0".as_ptr()));
            if shared.is_null() { return false; }
            let app = msg_send_ptr(shared, sel_registerName(b"frontmostApplication\0".as_ptr()));
            if app.is_null() { return false; }
            let pid = msg_send_i32(app, sel_registerName(b"processIdentifier\0".as_ptr()));
            pid == std::process::id() as i32
        }
    }

    extern "C" fn hotkey_handler(_call: *mut c_void, event: *mut c_void, _user: *mut c_void) -> i32 {
        let mut id = EventHotKeyID { signature: 0, id: 0 };
        let status = unsafe {
            GetEventParameter(
                event,
                0x2d2d_2d2d,
                0x686b_6964,
                std::ptr::null_mut(),
                std::mem::size_of::<EventHotKeyID>(),
                std::ptr::null_mut(),
                &mut id as *mut EventHotKeyID as *mut c_void,
            )
        };
        if status == 0 && id.signature == HOTKEY_SIG && id.id == HOTKEY_ID {
            if let Some(app) = HOTKEY_APP.get() {
                toggle_flag(app, "enabled");
            }
        }
        0
    }

    fn register_hotkey_on_main(hotkey: &str) {
        if let Ok(mut guard) = HOTKEY_REF.lock() {
            if let Some(ptr) = guard.take() {
                unsafe { UnregisterEventHotKey(ptr as *mut c_void); }
            }
        }
        let spec = match parse_hotkey(hotkey) { Some(s) => s, None => return };
        let code = match hotkey_keycode(&spec.key) { Some(c) => c, None => return };
        let mut mods: u32 = 0;
        if spec.meta { mods |= 0x0100; }
        if spec.shift { mods |= 0x0200; }
        if spec.alt { mods |= 0x0800; }
        if spec.ctrl { mods |= 0x1000; }
        let id = EventHotKeyID { signature: HOTKEY_SIG, id: HOTKEY_ID };
        let mut hk_ref: *mut c_void = std::ptr::null_mut();
        let status = unsafe { RegisterEventHotKey(code, mods, id, GetApplicationEventTarget(), 0, &mut hk_ref) };
        if status == 0 && !hk_ref.is_null() {
            if let Ok(mut guard) = HOTKEY_REF.lock() { *guard = Some(hk_ref as usize); }
        }
    }

    pub fn init_hotkeys(app: &AppHandle, cfg: &PetConfig) {
        let _ = HOTKEY_APP.set(app.clone());
        let event_type = EventTypeSpec { event_class: 0x6b65_7962, event_kind: 6 };
        let mut handler_ref: *mut c_void = std::ptr::null_mut();
        unsafe {
            InstallEventHandler(
                GetApplicationEventTarget(),
                Some(hotkey_handler),
                1,
                &event_type,
                std::ptr::null_mut(),
                &mut handler_ref,
            );
        }
        register_hotkey_on_main(&cfg.hotkey);
    }

    pub fn reload_hotkey(app: &AppHandle, cfg: &PetConfig) {
        let hk = cfg.hotkey.clone();
        let _ = app.run_on_main_thread(move || { register_hotkey_on_main(&hk); });
    }

    pub fn spawn_input(app: AppHandle) {
        std::thread::spawn(move || {
            let (mut pl, mut pr, mut pm) = (false, false, false);
            let mut ticks: u64 = 0;
            loop {
                ticks += 1;
                let b = active_bounds();
                let pt = unsafe {
                    let ev = CGEventCreate(std::ptr::null());
                    if ev.is_null() { CGPoint { x: 0.0, y: 0.0 } } else { let p = CGEventGetLocation(ev); CFRelease(ev); p }
                };
                let (l, r, m) = unsafe {
                    (CGEventSourceButtonState(0, 0), CGEventSourceButtonState(0, 1), CGEventSourceButtonState(0, 2))
                };
                let down = if l && !pl { Some("left") } else if r && !pr { Some("right") } else if m && !pm { Some("both") } else { None };
                pl = l; pr = r; pm = m;
                if ticks % 6 == 0 {
                    let (enabled, paused, keep_cursor) = app.try_state::<SharedState>()
                        .and_then(|st| st.0.lock().ok().map(|g| (g.enabled, g.paused, g.keep_cursor)))
                        .unwrap_or((false, false, false));
                    let hide = enabled && !paused && !keep_cursor && !foreground_is_self();
                    set_system_cursor_hidden(hide);
                }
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

/* ─────────────────────────── TRAY + MAIN ─────────────────────────── */
fn build_tray(app: &AppHandle, cfg: &PetConfig) -> tauri::Result<TrayHandles> {
    let pets = [
        ("black", "Shorthair"), ("calico", "Calico"), ("tuxedo", "Tuxedo Cat"),
        ("orange", "Orange tabby"), ("collie", "Border Collie"), ("golden", "Golden"),
        ("spitz", "Spitz"), ("dog", "Brown dog"), ("fox", "Fox"),
        ("redpanda", "Red panda"), ("ram", "Horned Lamb"),
    ];
    let mut pet_items = Vec::new();
    for (id, name) in pets {
        pet_items.push(MenuItem::with_id(app, format!("pet:{id}"), name, true, None::<&str>)?);
    }
    let pet_refs: Vec<&dyn tauri::menu::IsMenuItem<_>> =
        pet_items.iter().map(|i| i as &dyn tauri::menu::IsMenuItem<_>).collect();
    let pet_menu = Submenu::with_items(app, "Switch Companion", true, &pet_refs)?;
    let m_studio = MenuItem::with_id(app, "studio", "Open Studio & Voices…", true, None::<&str>)?;
    let m_enabled = CheckMenuItem::with_id(app, "enabled", format!("Cursor Companion ({})", cfg.hotkey), true, cfg.enabled, None::<&str>)?;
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
            if id == "quit" { quit_app_impl(app); return; }
            if id == "studio" {
                let ah = app.clone();
                tauri::async_runtime::spawn(async move { open_or_focus_studio(ah).await });
                return;
            }
            if let Some(pet) = id.strip_prefix("pet:") {
                if !PET_IDS.contains(&pet) { return; }
                let mut updated = None;
                if let Some(st) = app.try_state::<SharedState>() {
                    if let Ok(mut g) = st.0.lock() {
                        g.pet = pet.into();
                        normalize_config(&mut g);
                        updated = Some(g.clone());
                    }
                }
                if let Some(c) = updated { broadcast_config(app, &c); }
                return;
            }
            if id == "enabled" { toggle_flag(app, "enabled"); }
            else if id == "pause" { toggle_flag(app, "paused"); }
            else if id == "sound" { toggle_flag(app, "sound"); }
        });
    if let Some(icon) = app.default_window_icon() { builder = builder.icon(icon.clone()); }
    builder.build(app)?;
    Ok(TrayHandles { enabled: m_enabled, pause: m_pause, sound: m_sound })
}

fn main() {
    #[cfg(target_os = "windows")]
    if !single::acquire() {
        return;
    }
    tauri::Builder::default()
        .setup(|app| {
            let cfg = load_config(app.handle());
            app.manage(SharedState(Mutex::new(cfg.clone())));

            #[cfg(target_os = "windows")]
            single::spawn_waiter(app.handle().clone());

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

            apply_start_at_login(cfg.start_at_login);

            let handles = build_tray(app.handle(), &cfg)?;
            app.manage(handles);

            #[cfg(target_os = "windows")]
            win::spawn_input(app.handle().clone());
            #[cfg(target_os = "macos")]
            {
                mac::init_hotkeys(app.handle(), &cfg);
                mac::spawn_input(app.handle().clone());
            }

            let ah = app.handle().clone();
            tauri::async_runtime::spawn(async move { open_or_focus_studio(ah).await });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![set_pref, get_config, quit_app])
        .build(tauri::generate_context!())
        .expect("error building Pet Companion Studio")
        .run(|app_handle, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                let ah = app_handle.clone();
                tauri::async_runtime::spawn(async move { open_or_focus_studio(ah).await });
            }
            #[cfg(target_os = "windows")]
            {
                if let tauri::RunEvent::Exit = event { win::restore_system_cursor(); }
                let _ = app_handle;
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            let _ = (app_handle, event);
        });
}


