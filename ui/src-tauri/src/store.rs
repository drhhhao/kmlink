//! 独立降级配置读写 + Win32 原生能力（DWM 圆角、主题检测、安全剪贴板复制、托盘定位、单实例互斥量）。
//!
//! 当后台 `kmlink.exe` 未运行时，设置窗口依然可通过此模块直接读写 `%APPDATA%\kmlink\config.toml`
//! （使用与后台完全一致的跨进程互斥量 `Local\kmlink-config` 和原子替换）。

use crate::ipc_client::{
    AnchorRect, AppSnapshot, CanvasSnapshot, CmdReply, DisconnectedPeer, LayoutState, MonitorInfo, NodePos,
    PeerSnapshot, UiCmd, UpdateInfo, wide,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{
    CloseHandle, E_ACCESSDENIED, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND,
    ERROR_INVALID_HANDLE, ERROR_SUCCESS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT,
    WIN32_ERROR,
};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DMDO_90, DMDO_180, DMDO_270, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW,
    GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromPoint,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SAM_FLAGS, REG_SZ, RRF_RT_REG_DWORD, RegCloseKey,
    RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenMutexW, OpenProcessToken, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE,
    WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetCursorPos, GetForegroundWindow, GetWindowRect, HWND_TOPMOST, SW_SHOWNORMAL, SWP_NOACTIVATE,
    SetForegroundWindow, SetWindowPos,
};
use windows::core::{BOOL, PCWSTR, w};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_PORT: u16 = 47900;
const MAX_PEERS: usize = 8;
const CANVAS_COORD_LIMIT: i32 = 1_000_000;
const NAME_MAX: usize = 16;
const SCALE_MIN: f64 = 0.25;
const SCALE_MAX: f64 = 4.0;
const SPEED_MIN: f64 = 0.5;
const SPEED_MAX: f64 = 2.0;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("kmlink");
const DAEMON_MUTEX: PCWSTR = w!("Local\\kmlink-daemon");
const UI_MUTEX: PCWSTR = w!("Local\\kmlink-ui-tauri");

// ───────────────────────── 单实例与后台检测 ─────────────────────────

pub fn ui_already_running() -> bool {
    let (created, err) = unsafe {
        match CreateMutexW(None, false, UI_MUTEX) {
            Ok(_) => (true, GetLastError()),
            Err(e) => (false, WIN32_ERROR::from_error(&e).unwrap_or(ERROR_INVALID_HANDLE)),
        }
    };
    if created { err == ERROR_ALREADY_EXISTS } else { err == ERROR_ACCESS_DENIED }
}

pub fn daemon_running() -> bool {
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, DAEMON_MUTEX) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(e) => e.code() == E_ACCESSDENIED,
        }
    }
}

// ───────────────────────── 系统主题与 DWM 圆角 ─────────────────────────

pub fn forced_theme_dark() -> Option<bool> {
    let v = std::env::var("KMLINK_THEME").ok()?;
    if v.eq_ignore_ascii_case("dark") {
        Some(true)
    } else if v.eq_ignore_ascii_case("light") {
        Some(false)
    } else {
        None
    }
}

pub fn system_dark() -> bool {
    if let Some(forced) = forced_theme_dark() {
        return forced;
    }
    let mut v = 1u32;
    let mut sz = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut core::ffi::c_void),
            Some(&mut sz),
        )
    };
    r.is_ok() && v == 0
}

pub fn apply_dwm_style(hwnd_raw: isize, dark: bool) {
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    let corner: u32 = 2; // DWMWCP_ROUND
    let dark_val: u32 = if dark { 1 } else { 0 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

pub fn focus_hwnd(hwnd_raw: isize) -> bool {
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    unsafe {
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        GetForegroundWindow() == hwnd
    }
}

pub fn foreground_hwnd() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

/// 当鼠标左/右键当前按下且光标落在指定窗口矩形外时返回 true（用于 Windows 前台锁阻止 SetForegroundWindow 时的点击外部关闭兜底）。
pub fn clicked_outside_hwnd(hwnd_raw: isize) -> bool {
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    unsafe {
        let down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000 != 0)
            || (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000 != 0);
        if !down {
            return false;
        }
        let mut pt = POINT::default();
        let mut rc = RECT::default();
        if GetCursorPos(&mut pt).is_err() || GetWindowRect(hwnd, &mut rc).is_err() {
            return false;
        }
        pt.x < rc.left || pt.x >= rc.right || pt.y < rc.top || pt.y >= rc.bottom
    }
}

// ───────────────────────── 托盘控制中心锚点定位（纯逻辑 + 多屏 DPI） ─────────────────────────

pub const TRAY_SHELL_W: f64 = 332.0;
pub const TRAY_PAD_X: f64 = 20.0;
pub const TRAY_PAD_TOP: f64 = 14.0;
pub const TRAY_PAD_BOT: f64 = 28.0;
pub const TRAY_TASKBAR_GAP: f64 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub fn compute_tray_rect_in(anchor: AnchorRect, work: RECT, shell_h: f64, scale: f64) -> PhysRect {
    let s = scale.clamp(0.5, 4.0);
    let shell_w_px = (TRAY_SHELL_W * s).round() as i32;
    let shell_h_px = (shell_h.clamp(220.0, 560.0) * s).round() as i32;
    let gap = (TRAY_TASKBAR_GAP * s).round() as i32;
    let pad_x = (TRAY_PAD_X * s).round() as i32;
    let pad_top = (TRAY_PAD_TOP * s).round() as i32;
    let pad_bot = (TRAY_PAD_BOT * s).round() as i32;

    let use_anchor = anchor.right > anchor.left || anchor.bottom > anchor.top;
    let (ax, ay_top, ay_bot) = if use_anchor {
        ((anchor.left + anchor.right) / 2, anchor.top, anchor.bottom)
    } else {
        (work.right - gap - shell_w_px / 2, work.bottom + 4, work.bottom + 36)
    };

    let min_x = work.left + gap;
    let max_x = (work.right - gap - shell_w_px).max(min_x);
    let shell_x = (ax - shell_w_px / 2).clamp(min_x, max_x);

    let min_y = work.top + gap;
    let max_y = (work.bottom - gap - shell_h_px).max(min_y);
    let shell_y = if ay_top >= work.bottom - 2 {
        max_y
    } else if ay_bot <= work.top + 2 {
        min_y
    } else {
        (ay_top - gap - shell_h_px).clamp(min_y, max_y)
    };

    PhysRect {
        x: shell_x - pad_x,
        y: shell_y - pad_top,
        w: shell_w_px + pad_x * 2,
        h: shell_h_px + pad_top + pad_bot,
    }
}

pub fn monitor_work_and_scale(anchor: AnchorRect) -> (RECT, f64) {
    unsafe {
        let p = POINT {
            x: (anchor.left + anchor.right) / 2,
            y: (anchor.top + anchor.bottom) / 2,
        };
        let mon = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let s = if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
            dx as f64 / 96.0
        } else {
            1.0
        };
        (mi.rcWork, s.clamp(0.5, 4.0))
    }
}

pub fn position_tray_hwnd(hwnd_raw: isize, anchor: AnchorRect, shell_h: f64) -> PhysRect {
    let (work, scale) = monitor_work_and_scale(anchor);
    let r = compute_tray_rect_in(anchor, work, shell_h, scale);
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.x, r.y, r.w, r.h, SWP_NOACTIVATE);
        // 跨不同 DPI 显示器移动时 Windows 会触发 WM_DPICHANGED 重调尺寸；核对一次并二次落位确保像素精确
        let mut actual = RECT::default();
        if GetWindowRect(hwnd, &mut actual).is_ok()
            && (actual.left != r.x
                || actual.top != r.y
                || actual.right - actual.left != r.w
                || actual.bottom - actual.top != r.h)
        {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.x, r.y, r.w, r.h, SWP_NOACTIVATE);
        }
    }
    r
}

// ───────────────────────── 安全剪贴板复制（同 settings.rs：禁历史与云同步） ─────────────────────────

const CF_UNICODETEXT: u32 = 13;

unsafe fn global_from(data: &[u16]) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2).ok()?;
        let p = GlobalLock(h) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

pub fn copy_clipboard_text(text: &str, exclude_history: bool) -> bool {
    let w_data: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Some(h_text) = global_from(&w_data) else {
            return false;
        };
        let h_hist = if exclude_history { global_from(&[0u16, 0]) } else { None };
        let h_cloud = if exclude_history { global_from(&[0u16, 0]) } else { None };
        let mut opened = false;
        for i in 0..20 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            if i < 19 {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        let mut ok = false;
        let mut left = [Some(h_text), h_hist, h_cloud];
        if opened {
            if EmptyClipboard().is_ok() && SetClipboardData(CF_UNICODETEXT, Some(HANDLE(h_text.0))).is_ok() {
                ok = true;
                left[0] = None;
                for (i, name) in [
                    (1, w!("CanIncludeInClipboardHistory")),
                    (2, w!("CanUploadToCloudClipboard")),
                ] {
                    if let Some(h) = left[i] {
                        let f = RegisterClipboardFormatW(name);
                        if f != 0 && SetClipboardData(f, Some(HANDLE(h.0))).is_ok() {
                            left[i] = None;
                        }
                    }
                }
            }
            let _ = CloseClipboard();
        }
        for h in left.into_iter().flatten() {
            let _ = GlobalFree(Some(h));
        }
        ok
    }
}

// ───────────────────────── 开机自启注册表与目录 ─────────────────────────

pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("kmlink")
}

fn is_elevated() -> bool {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            Some(&mut elev as *mut TOKEN_ELEVATION as *mut core::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(tok);
        ok && elev.TokenIsElevated != 0
    }
}

/// 管理员与普通权限使用独立的 WebView2 数据目录，避免管理员写出的锁文件导致普通权限后续打不开界面。
pub fn webview_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let sub = if is_elevated() { "webview2-admin" } else { "webview2" };
    let dir = base.join("kmlink").join(sub);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn open_config_dir() {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let param = wide(&format!("\"{}\"", dir.display()));
    unsafe {
        let _ = ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(param.as_ptr()), None, SW_SHOWNORMAL);
    }
}

fn open_run_key(sam: REG_SAM_FLAGS) -> Option<HKEY> {
    let mut k = HKEY::default();
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, sam, &mut k) };
    (r == ERROR_SUCCESS).then_some(k)
}

pub fn autostart_get() -> bool {
    let Some(k) = open_run_key(KEY_QUERY_VALUE) else {
        return false;
    };
    let mut len = 0u32;
    let has = unsafe { RegQueryValueExW(k, RUN_VALUE, None, None, None, Some(&mut len)) == ERROR_SUCCESS };
    unsafe {
        let _ = RegCloseKey(k);
    }
    has
}

pub fn autostart_set(on: bool) -> bool {
    let Some(k) = open_run_key(KEY_SET_VALUE) else {
        return false;
    };
    let ok = unsafe {
        if on {
            // 绝不把 kmlink-ui.exe 写进开机自启：必须定位到后台主程序 kmlink.exe
            match find_daemon_exe() {
                Some(p) => {
                    let val = format!("\"{}\"", p.display());
                    let bytes: Vec<u8> = wide(&val).iter().flat_map(|u| u.to_le_bytes()).collect();
                    RegSetValueExW(k, RUN_VALUE, None, REG_SZ, Some(&bytes)) == ERROR_SUCCESS
                }
                None => false,
            }
        } else {
            let r = RegDeleteValueW(k, RUN_VALUE);
            r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND
        }
    };
    unsafe {
        let _ = RegCloseKey(k);
    }
    ok
}

fn find_daemon_exe() -> Option<PathBuf> {
    let cur = std::env::current_exe().ok()?;
    let dir = cur.parent()?;
    let sib = dir.join("kmlink.exe");
    if sib.is_file() {
        return Some(sib);
    }
    // 开发目录：kmlink/ui/src-tauri/target/{release,debug}/kmlink-ui.exe -> kmlink/target*/{release,debug}/kmlink.exe
    if let Some(repo) = dir.ancestors().nth(4) {
        for cand in [
            repo.join("target").join("release").join("kmlink.exe"),
            repo.join("target-rel").join("release").join("kmlink.exe"),
            repo.join("target").join("debug").join("kmlink.exe"),
        ] {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

// ───────────────────────── 独立配置模型（与 kmlink/src/config.rs 完全同构） ─────────────────────────

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct PeerCfg {
    addr: String,
    node_id: String,
    name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct BlockedPeer {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    node_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    config_addr: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    addr: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    source: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hidden: bool,
}

impl BlockedPeer {
    fn effective_id(&self) -> String {
        let nid = self.node_id.trim();
        if !nid.is_empty() {
            return nid.to_string();
        }
        let ca = self.config_addr.trim();
        if !ca.is_empty() {
            return format!("addr:{ca}");
        }
        let a = self.addr.trim();
        if !a.is_empty() {
            return format!("addr:{a}");
        }
        String::new()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct CanvasCfg {
    rev: u64,
    nodes: BTreeMap<String, NodePos>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    node_id: String,
    name: String,
    port: u16,
    peer: String,
    key: String,
    autostart: bool,
    num: u8,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    paused_peers: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    hidden_monitors: BTreeSet<String>,
    layout: LayoutCfg,
    input: InputCfg,
    clipboard: ClipCfg,
    audio: AudioCfg,
    share: ShareCfg,
    canvas: CanvasCfg,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    paused_peer_revs: BTreeMap<String, u64>,
    peers: Vec<PeerCfg>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blocked_peers: Vec<BlockedPeer>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct LayoutCfg {
    side: String,
    offset: i32,
    scale: f64,
    rev: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct InputCfg {
    speed: f64,
    hotkey_vk: u32,
    kbd_follow: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct ShareCfg {
    mouse: bool,
    keyboard: bool,
    rev: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct ClipCfg {
    enabled: bool,
    images: bool,
    max_text_kb: u32,
    max_image_mb: u32,
    notify: bool,
    files: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct AudioCfg {
    mode: String,
    last: String,
    rev: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    rev_mode: Option<String>,
    volume: f32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    target: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    last_target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    buffer_q: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    buffer_min_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    buffer_max_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    buffer_window_s: Option<u32>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            node_id: String::new(),
            name: computer_name(),
            port: DEFAULT_PORT,
            peer: String::new(),
            key: new_key_hex(),
            autostart: false,
            num: 0,
            paused_peers: BTreeSet::new(),
            hidden_monitors: BTreeSet::new(),
            layout: LayoutCfg::default(),
            input: InputCfg::default(),
            clipboard: ClipCfg::default(),
            audio: AudioCfg::default(),
            share: ShareCfg::default(),
            canvas: CanvasCfg::default(),
            paused_peer_revs: BTreeMap::new(),
            peers: Vec::new(),
            blocked_peers: Vec::new(),
        }
    }
}

impl Default for LayoutCfg {
    fn default() -> Self {
        Self { side: "right".into(), offset: 0, scale: 1.0, rev: 0 }
    }
}

impl Default for InputCfg {
    fn default() -> Self {
        Self { speed: 1.0, hotkey_vk: 0x91, kbd_follow: false }
    }
}

impl Default for ShareCfg {
    fn default() -> Self {
        Self { mouse: true, keyboard: true, rev: 0 }
    }
}

impl Default for ClipCfg {
    fn default() -> Self {
        Self { enabled: true, images: true, max_text_kb: 1024, max_image_mb: 32, notify: true, files: true }
    }
}

impl Default for AudioCfg {
    fn default() -> Self {
        Self {
            mode: "off".into(),
            last: "both".into(),
            rev: 0,
            rev_mode: None,
            volume: 1.0,
            target: String::new(),
            last_target: String::new(),
            buffer_q: None,
            buffer_min_ms: None,
            buffer_max_ms: None,
            buffer_window_s: None,
        }
    }
}

impl Config {
    fn me_one(&self) -> bool {
        match self.num {
            1 => true,
            2 => false,
            _ => matches!(self.layout.side.as_str(), "right" | "bottom"),
        }
    }

    fn normalize_on_load(&mut self) {
        if self.name.trim().is_empty() {
            self.name = computer_name();
        }
        self.node_id = self.node_id.trim().to_string();
        if self.node_id.is_empty() {
            self.node_id = new_node_id();
        }
        if !parse_key_ok(&self.key) {
            self.key = new_key_hex();
        }
        self.clean_peers();
        // 旧版单机配置迁移：peers 为空且旧 peer 字段非空时自动种入 peers[0]
        let legacy_peer = self.peer.trim().to_string();
        if self.peers.is_empty() && !legacy_peer.is_empty() {
            self.peers.push(PeerCfg {
                addr: legacy_peer,
                node_id: String::new(),
                name: String::new(),
            });
        }
        self.sync_legacy_peer();
    }

    fn clean_peers(&mut self) {
        let mut seen_ids = HashSet::new();
        let mut seen_addrs = HashSet::new();
        let port = self.port;
        let mut out = Vec::with_capacity(self.peers.len());
        for mut p in std::mem::take(&mut self.peers) {
            p.addr = p.addr.trim().to_string();
            p.node_id = p.node_id.trim().to_string();
            p.name = p.name.trim().to_string();
            if p.addr.is_empty() && p.node_id.is_empty() {
                continue;
            }
            if !p.node_id.is_empty() && p.node_id == self.node_id {
                continue;
            }
            if !p.node_id.is_empty() && !seen_ids.insert(p.node_id.clone()) {
                continue;
            }
            let canon = canonical_addr(&p.addr, port);
            if !canon.is_empty() && !seen_addrs.insert(canon) {
                continue;
            }
            out.push(p);
            if out.len() >= MAX_PEERS {
                break;
            }
        }
        self.peers = out;
    }

    fn sync_legacy_peer(&mut self) {
        self.clean_peers();
        self.peer = self.peers.first().map(|p| p.addr.clone()).unwrap_or_default();
    }
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "PC".into())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn next_rev(old: u64) -> u64 {
    now_ms().max(old.saturating_add(1))
}

fn new_key_hex() -> String {
    let mut k = [0u8; 32];
    let _ = getrandom::fill(&mut k);
    k.iter().map(|b| format!("{b:02x}")).collect()
}

fn new_node_id() -> String {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sanitize_scale(s: f64) -> f64 {
    if s.is_finite() && s > 0.01 { s.clamp(SCALE_MIN, SCALE_MAX) } else { 1.0 }
}

fn sanitize_pos(p: NodePos) -> NodePos {
    NodePos {
        x: p.x.clamp(-CANVAS_COORD_LIMIT, CANVAS_COORD_LIMIT),
        y: p.y.clamp(-CANVAS_COORD_LIMIT, CANVAS_COORD_LIMIT),
        scale: sanitize_scale(p.scale),
    }
}

fn pos_eq(a: NodePos, b: NodePos) -> bool {
    a.x == b.x && a.y == b.y && (a.scale - b.scale).abs() <= 1e-9
}

fn canonical_addr(addr: &str, default_port: u16) -> String {
    let p = addr.trim();
    if p.is_empty() {
        return String::new();
    }
    if let Ok(sa) = p.parse::<SocketAddr>() {
        return sa.to_string();
    }
    let bare = p.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(p);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return SocketAddr::new(ip, default_port).to_string();
    }
    if let Some((h, ps)) = p.rsplit_once(':')
        && ps.parse::<u16>().is_ok_and(|n| n > 0)
    {
        return format!("{}:{ps}", h.to_ascii_lowercase());
    }
    format!("{}:{default_port}", p.to_ascii_lowercase())
}

fn audio_slot_mode(slot: usize, me_one: bool) -> &'static str {
    match slot {
        1 => if me_one { "here" } else { "there" },
        2 => if me_one { "there" } else { "here" },
        3 => "both",
        _ => "off",
    }
}

fn audio_mode_slot(mode: &str, me_one: bool) -> usize {
    match mode.trim() {
        "here" => if me_one { 1 } else { 2 },
        "there" => if me_one { 2 } else { 1 },
        "both" => 3,
        _ => 0,
    }
}

fn legacy_mode_to_target(mode: &str, local_id: &str, primary_peer_id: Option<&str>) -> String {
    match mode.trim() {
        "here" => local_id.to_string(),
        "there" => primary_peer_id.unwrap_or("all").to_string(),
        "both" => "all".into(),
        _ => "off".into(),
    }
}

fn target_to_legacy_mode(target: &str, local_id: &str) -> &'static str {
    match target.trim() {
        "" | "off" => "off",
        "all" => "both",
        t if t == local_id => "here",
        _ => "there",
    }
}

fn effective_audio_target(cfg: &Config, primary_peer_id: Option<&str>) -> String {
    let t = cfg.audio.target.trim();
    if !t.is_empty() {
        t.to_string()
    } else {
        legacy_mode_to_target(&cfg.audio.mode, &cfg.node_id, primary_peer_id)
    }
}

fn effective_audio_last_target(cfg: &Config, primary_peer_id: Option<&str>) -> String {
    let lt = cfg.audio.last_target.trim();
    if !lt.is_empty() && lt != "off" {
        return lt.to_string();
    }
    let cur = effective_audio_target(cfg, primary_peer_id);
    if cur != "off" {
        return cur;
    }
    let last_mode = if cfg.audio.last.trim() == "off" { "both" } else { cfg.audio.last.as_str() };
    let derived = legacy_mode_to_target(last_mode, &cfg.node_id, primary_peer_id);
    if derived == "off" { "all".into() } else { derived }
}

struct FileLock(HANDLE);
impl FileLock {
    fn acquire() -> Self {
        unsafe {
            match CreateMutexW(None, false, w!("Local\\kmlink-config")) {
                Ok(h) => {
                    let _ = WaitForSingleObject(h, 3000);
                    Self(h)
                }
                Err(_) => Self(HANDLE::default()),
            }
        }
    }
}
impl Drop for FileLock {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn write_atomic(p: &Path, body: &str) -> std::io::Result<()> {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("kmlink");
    let tmp = p.with_file_name(format!("{name}.{}.{n}.tmp", std::process::id()));
    std::fs::write(&tmp, body)?;
    let r = std::fs::rename(&tmp, p);
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

fn load_config_in(dir: &Path, persist_missing_id: bool) -> Config {
    let p = dir.join("config.toml");
    let (mut c, should_persist) = match std::fs::read_to_string(&p) {
        Ok(s) => match toml::from_str::<Config>(&s) {
            Ok(cfg) => {
                let missing_id = cfg.node_id.trim().is_empty();
                (cfg, persist_missing_id && missing_id)
            }
            Err(_) => (Config::default(), false),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), persist_missing_id),
        Err(_) => (Config::default(), false),
    };
    c.normalize_on_load();
    if should_persist && let Ok(body) = toml::to_string_pretty(&c) {
        let _ = write_atomic(&p, &body);
    }
    c
}

fn load_config() -> Config {
    let p = config_path();
    if let Ok(s) = std::fs::read_to_string(&p)
        && let Ok(mut c) = toml::from_str::<Config>(&s)
        && !c.node_id.trim().is_empty()
    {
        c.normalize_on_load();
        return c;
    }
    let _g = FileLock::acquire();
    load_config_in(&config_dir(), true)
}

fn try_update_config_in(
    dir: &Path,
    use_lock: bool,
    f: impl FnOnce(&mut Config) -> Result<(), &'static str>,
) -> Result<Config, &'static str> {
    let _g = use_lock.then(FileLock::acquire);
    let mut c = load_config_in(dir, false);
    f(&mut c)?;
    c.sync_legacy_peer();
    let body = toml::to_string_pretty(&c).map_err(|_| "保存配置失败")?;
    let _ = write_atomic(&dir.join("config.toml"), &body);
    Ok(c)
}

fn update_config_in(dir: &Path, use_lock: bool, f: impl FnOnce(&mut Config)) -> Config {
    let _g = use_lock.then(FileLock::acquire);
    let mut c = load_config_in(dir, false);
    f(&mut c);
    c.sync_legacy_peer();
    if let Ok(body) = toml::to_string_pretty(&c) {
        let _ = write_atomic(&dir.join("config.toml"), &body);
    }
    c
}

// ───────────────────────── 显示器与局域网 IP ─────────────────────────

fn usable_lan_ip(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_link_local()
        || ip.is_multicast()
        || (o[0] == 198 && (o[1] & 0xFE) == 18))
}

pub fn lan_ips() -> Vec<String> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GET_ADAPTERS_ADDRESSES_FLAGS, GetAdaptersAddresses, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
        IP_ADAPTER_UNICAST_ADDRESS_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    let flags = GET_ADAPTERS_ADDRESSES_FLAGS(
        GAA_FLAG_SKIP_ANYCAST.0 | GAA_FLAG_SKIP_MULTICAST.0 | GAA_FLAG_SKIP_DNS_SERVER.0 | GAA_FLAG_INCLUDE_GATEWAYS.0,
    );
    let mut found: Vec<(Ipv4Addr, bool)> = Vec::new();
    let mut size: u32 = 16 * 1024;
    for _ in 0..4 {
        let mut buf = vec![0u64; (size as usize).div_ceil(8).max(1)];
        let p = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let r = unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(p), &mut size) };
        if r == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if r != 0 {
            break;
        }
        let mut a = p as *const IP_ADAPTER_ADDRESSES_LH;
        while !a.is_null() {
            let ad = unsafe { &*a };
            if ad.OperStatus == IfOperStatusUp && ad.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                let gw = !ad.FirstGatewayAddress.is_null();
                let mut u = ad.FirstUnicastAddress as *const IP_ADAPTER_UNICAST_ADDRESS_LH;
                while !u.is_null() {
                    let ua = unsafe { &*u };
                    let sa = ua.Address.lpSockaddr;
                    if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                        let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                        let ip = Ipv4Addr::from(unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes());
                        if usable_lan_ip(ip) && !found.iter().any(|(x, _)| *x == ip) {
                            found.push((ip, gw));
                        }
                    }
                    u = ua.Next;
                }
            }
            a = ad.Next;
        }
        break;
    }
    found.sort_by_key(|(_, gw)| !*gw);
    found.into_iter().map(|(ip, _)| ip.to_string()).collect()
}

fn monitor_key(l: i32, t: i32, r: i32, b: i32) -> String {
    format!("{l},{t},{r},{b}")
}

fn fix_primary(ms: &mut [MonitorInfo]) {
    if ms.iter().filter(|m| m.primary).count() == 1 {
        return;
    }
    let i = ms.iter().position(|m| m.l == 0 && m.t == 0).unwrap_or(0);
    for (j, m) in ms.iter_mut().enumerate() {
        m.primary = i == j;
    }
}

fn sanitize_orientation(deg: u16) -> u16 {
    match deg {
        90 | 180 | 270 => deg,
        _ => 0,
    }
}

fn query_device_orientation(device_w: &[u16]) -> u16 {
    unsafe {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if EnumDisplaySettingsW(PCWSTR(device_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            let o = dm.Anonymous1.Anonymous2.dmDisplayOrientation;
            if o == DMDO_90 {
                90
            } else if o == DMDO_180 {
                180
            } else if o == DMDO_270 {
                270
            } else {
                0
            }
        } else {
            0
        }
    }
}

fn local_monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(data.0 as *mut Vec<MonitorInfo>);
            let mut mi = MONITORINFOEXW {
                monitorInfo: MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            if GetMonitorInfoW(h, &mut mi.monitorInfo as *mut MONITORINFO).as_bool() {
                let r = mi.monitorInfo.rcMonitor;
                let (mut dx, mut dy) = (0u32, 0u32);
                let dpi = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy)
                    .ok()
                    .map(|_| dx)
                    .filter(|d| *d > 0);
                let orientation = query_device_orientation(&mi.szDevice);
                v.push(MonitorInfo {
                    l: r.left,
                    t: r.top,
                    r: r.right,
                    b: r.bottom,
                    dpi,
                    primary: mi.monitorInfo.dwFlags & 1 != 0,
                    key: monitor_key(r.left, r.top, r.right, r.bottom),
                    hidden: false,
                    orientation,
                });
            }
        }
        BOOL(1)
    }
    let mut v: Vec<MonitorInfo> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.retain(|m| m.r > m.l && m.b > m.t);
    v.sort_by_key(|m| (m.l, m.t));
    if v.is_empty() {
        v.push(MonitorInfo {
            l: 0,
            t: 0,
            r: 1920,
            b: 1080,
            dpi: None,
            primary: true,
            key: "0,0,1920,1080".into(),
            hidden: false,
            orientation: 0,
        });
    }
    fix_primary(&mut v);
    v
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct PeerRect {
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct CachedPeerEntry {
    name: String,
    monitors: Vec<PeerRect>,
    dpis: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    orientations: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hidden_monitors: Vec<PeerRect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hidden_dpis: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hidden_orientations: Vec<u16>,
    last_addr: String,
}

fn placeholder_monitors() -> Vec<MonitorInfo> {
    vec![MonitorInfo {
        l: 0,
        t: 0,
        r: 1920,
        b: 1080,
        dpi: None,
        primary: true,
        key: "0,0,1920,1080".into(),
        hidden: false,
        orientation: 0,
    }]
}

fn rects_to_monitors_orient(rects: &[PeerRect], dpis: &[u32], orientations: &[u16]) -> Vec<MonitorInfo> {
    let mut ms: Vec<MonitorInfo> = rects
        .iter()
        .enumerate()
        .filter(|(_, r)| r.r > r.l && r.b > r.t)
        .map(|(i, r)| MonitorInfo {
            l: r.l,
            t: r.t,
            r: r.r,
            b: r.b,
            dpi: dpis.get(i).copied().filter(|d| *d > 0),
            primary: false,
            key: monitor_key(r.l, r.t, r.r, r.b),
            hidden: false,
            orientation: sanitize_orientation(orientations.get(i).copied().unwrap_or(0)),
        })
        .collect();
    if !ms.is_empty() {
        fix_primary(&mut ms);
    }
    ms
}

fn rects_to_monitors(rects: &[PeerRect], dpis: &[u32]) -> Vec<MonitorInfo> {
    rects_to_monitors_orient(rects, dpis, &[])
}

fn rects_to_hidden_monitors_orient(rects: &[PeerRect], dpis: &[u32], orientations: &[u16]) -> Vec<MonitorInfo> {
    rects
        .iter()
        .enumerate()
        .filter(|(_, r)| r.r > r.l && r.b > r.t)
        .map(|(i, r)| MonitorInfo {
            l: r.l,
            t: r.t,
            r: r.r,
            b: r.b,
            dpi: dpis.get(i).copied().filter(|d| *d > 0),
            primary: false,
            key: monitor_key(r.l, r.t, r.r, r.b),
            hidden: true,
            orientation: sanitize_orientation(orientations.get(i).copied().unwrap_or(0)),
        })
        .collect()
}

#[allow(dead_code)]
fn rects_to_hidden_monitors(rects: &[PeerRect], dpis: &[u32]) -> Vec<MonitorInfo> {
    rects_to_hidden_monitors_orient(rects, dpis, &[])
}

fn split_local_monitor_infos(
    all: Vec<MonitorInfo>,
    hidden_keys: &BTreeSet<String>,
) -> (Vec<MonitorInfo>, Vec<MonitorInfo>) {
    let mut normalized: Vec<MonitorInfo> = all
        .into_iter()
        .map(|mut m| {
            if m.key.is_empty() {
                m.key = monitor_key(m.l, m.t, m.r, m.b);
            }
            m.hidden = false;
            m
        })
        .collect();
    if hidden_keys.is_empty() || normalized.len() <= 1 {
        if !normalized.is_empty() {
            fix_primary(&mut normalized);
        }
        return (normalized, Vec::new());
    }
    let mut active = Vec::with_capacity(normalized.len());
    let mut hidden = Vec::new();
    for mut m in normalized.clone() {
        if hidden_keys.contains(&m.key) {
            m.hidden = true;
            hidden.push(m);
        } else {
            m.hidden = false;
            active.push(m);
        }
    }
    if active.is_empty() {
        fix_primary(&mut normalized);
        return (normalized, Vec::new());
    }
    fix_primary(&mut active);
    (active, hidden)
}

fn load_peer_monitors_in(dir: &Path) -> Option<(String, Vec<MonitorInfo>)> {
    let s = std::fs::read_to_string(dir.join("peer.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&s).ok()?;
    let name = v.get("name")?.as_str()?.to_string();
    let rects: Vec<PeerRect> = serde_json::from_value(v.get("monitors")?.clone()).ok()?;
    let dpis: Vec<u32> = v.get("dpis").and_then(|d| serde_json::from_value(d.clone()).ok()).unwrap_or_default();
    let ms = rects_to_monitors(&rects, &dpis);
    if ms.is_empty() {
        return None;
    }
    Some((name, ms))
}

fn load_peers_cache_in(dir: &Path) -> BTreeMap<String, CachedPeerEntry> {
    let Ok(s) = std::fs::read_to_string(dir.join("peers.json")) else {
        return BTreeMap::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) else {
        return BTreeMap::new();
    };
    let Some(obj) = v.as_object() else {
        return BTreeMap::new();
    };
    // 兼容直接映射 `{ "<node_id>": { ... } }` 以及可选包装 `{ "peers": { "<node_id>": { ... } } }`
    let map = if obj.len() == 1
        && let Some(inner) = obj.get("peers").and_then(|p| p.as_object())
        && !inner.contains_key("monitors")
    {
        inner
    } else {
        obj
    };
    let mut out = BTreeMap::new();
    for (k, entry_val) in map {
        let id = k.trim();
        if id.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_value::<CachedPeerEntry>(entry_val.clone()) {
            out.insert(id.to_string(), entry);
        }
    }
    out
}

fn save_peers_cache_in(dir: &Path, cache: &BTreeMap<String, CachedPeerEntry>) -> std::io::Result<()> {
    let body = serde_json::to_string_pretty(cache).map_err(std::io::Error::other)?;
    write_atomic(&dir.join("peers.json"), &body)
}

// ───────────────────────── 校验与离线命令兜底 ─────────────────────────

pub fn hotkey_ok(vk: u32) -> bool {
    matches!(vk, 0x91 | 0x13 | 0x2D | 0x90 | 0x70..=0x87)
}

pub fn hotkey_name(vk: u32) -> String {
    match vk {
        0x91 => "Scroll Lock".into(),
        0x13 => "Pause".into(),
        0x2D => "Insert".into(),
        0x90 => "Num Lock".into(),
        v @ 0x70..=0x87 => format!("F{}", v - 0x6F),
        v => format!("键 0x{v:02X}"),
    }
}

fn clean_name(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > NAME_MAX || t.chars().any(char::is_control) {
        None
    } else {
        Some(t.to_string())
    }
}

fn parse_key_ok(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn peer_ip(peer: &str) -> Result<Option<IpAddr>, ()> {
    let p = peer.trim();
    if p.is_empty() {
        return Ok(None);
    }
    if let Ok(sa) = p.parse::<SocketAddr>() {
        return if sa.port() == 0 { Err(()) } else { Ok(Some(sa.ip())) };
    }
    let bare = p.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(p);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(Some(ip));
    }
    let (host, port) = match p.rsplit_once(':') {
        Some((h, ps)) => (h, Some(ps)),
        None => (p, None),
    };
    if let Some(ps) = port
        && !matches!(ps.parse::<u16>(), Ok(n) if n > 0)
    {
        return Err(());
    }
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if host.is_empty()
        || host.len() > 253
        || host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || !host.split('.').all(label_ok)
    {
        return Err(());
    }
    Ok(None)
}

fn is_own_addr(peer: &str, ips: &[String]) -> bool {
    let p = peer.trim();
    let host = p.rsplit_once(':').map_or(p, |(h, _)| h).trim();
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let ip = match peer_ip(p) {
        Ok(Some(IpAddr::V6(v6))) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        Ok(Some(ip)) => ip,
        _ => return false,
    };
    ip.is_loopback() || ip.is_unspecified() || ips.iter().any(|s| *s == ip.to_string())
}

fn monitors_bounds(ms: &[MonitorInfo]) -> (i32, i32, i32, i32) {
    if ms.is_empty() {
        return (0, 0, 1920, 1080);
    }
    let mut l = ms[0].l;
    let mut t = ms[0].t;
    let mut r = ms[0].r;
    let mut b = ms[0].b;
    for m in &ms[1..] {
        l = l.min(m.l);
        t = t.min(m.t);
        r = r.max(m.r);
        b = b.max(m.b);
    }
    (l, t, r.max(l + 1), b.max(t + 1))
}

fn clamp_offset_in(me: (i32, i32, i32, i32), side: &str, pw: f64, ph: f64, offset: i32) -> i32 {
    let horiz = matches!(side, "left" | "right");
    let (mlen, plen) = if horiz { (me.3 - me.1, ph) } else { (me.2 - me.0, pw) };
    let hi = mlen - 1;
    let lo = (-plen).floor() as i32 + 1;
    if lo > hi { hi } else { offset.clamp(lo, hi) }
}

fn node_canvas_rect(pos: NodePos, bounds: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let s = sanitize_scale(pos.scale);
    let w = ((bounds.2 - bounds.0) as f64 * s).round().max(1.0) as i32;
    let h = ((bounds.3 - bounds.1) as f64 * s).round().max(1.0) as i32;
    (pos.x, pos.y, pos.x.saturating_add(w), pos.y.saturating_add(h))
}

fn layout_to_node_pos(
    local_pos: NodePos,
    local_bounds: (i32, i32, i32, i32),
    peer_bounds: (i32, i32, i32, i32),
    layout: &LayoutCfg,
) -> NodePos {
    let (lx, ly, lr, lb) = node_canvas_rect(local_pos, local_bounds);
    let ps = sanitize_scale(layout.scale);
    let pw = ((peer_bounds.2 - peer_bounds.0) as f64 * ps).round().max(1.0) as i32;
    let ph = ((peer_bounds.3 - peer_bounds.1) as f64 * ps).round().max(1.0) as i32;
    let (x, y) = match layout.side.as_str() {
        "left" => (lx.saturating_sub(pw), ly.saturating_add(layout.offset)),
        "top" => (lx.saturating_add(layout.offset), ly.saturating_sub(ph)),
        "bottom" => (lx.saturating_add(layout.offset), lb),
        _ => (lr, ly.saturating_add(layout.offset)),
    };
    sanitize_pos(NodePos { x, y, scale: ps })
}

fn canvas_to_legacy_layout(
    local_pos: NodePos,
    local_bounds: (i32, i32, i32, i32),
    peer_pos: NodePos,
    peer_bounds: (i32, i32, i32, i32),
) -> LayoutState {
    let (lx, ly, lr, lb) = node_canvas_rect(local_pos, local_bounds);
    let (px, py, pr, pb) = node_canvas_rect(peer_pos, peer_bounds);
    let v_overlap = py < lb && pb > ly;
    let h_overlap = px < lr && pr > lx;
    let candidates = [
        ("right", py.saturating_sub(ly), (px as i64 - lr as i64).abs(), v_overlap && px >= lr - 2),
        ("left", py.saturating_sub(ly), (pr as i64 - lx as i64).abs(), v_overlap && pr <= lx + 2),
        ("bottom", px.saturating_sub(lx), (py as i64 - lb as i64).abs(), h_overlap && py >= lb - 2),
        ("top", px.saturating_sub(lx), (pb as i64 - ly as i64).abs(), h_overlap && pb <= ly + 2),
    ];
    let (side, offset) = candidates
        .iter()
        .filter(|(_, _, _, ok)| *ok)
        .min_by_key(|(_, _, gap, _)| *gap)
        .map(|(s, off, _, _)| (*s, *off))
        .unwrap_or_else(|| {
            let lcx = (lx as i64 + lr as i64) / 2;
            let lcy = (ly as i64 + lb as i64) / 2;
            let pcx = (px as i64 + pr as i64) / 2;
            let pcy = (py as i64 + pb as i64) / 2;
            let dx = pcx - lcx;
            let dy = pcy - lcy;
            if dx.abs() >= dy.abs() {
                if dx >= 0 { ("right", py.saturating_sub(ly)) } else { ("left", py.saturating_sub(ly)) }
            } else if dy >= 0 {
                ("bottom", px.saturating_sub(lx))
            } else {
                ("top", px.saturating_sub(lx))
            }
        });
    LayoutState {
        side: side.into(),
        offset,
        scale: sanitize_scale(peer_pos.scale),
    }
}

struct ResolvedOffline {
    local_num: u8,
    peer_num: u8,
    me_one: bool,
    local_pos: NodePos,
    peers: Vec<PeerSnapshot>,
    primary_idx: Option<usize>,
}

fn resolve_offline_peers(
    cfg: &Config,
    local_bounds: (i32, i32, i32, i32),
    peers_cache: &BTreeMap<String, CachedPeerEntry>,
    legacy_peer: &Option<(String, Vec<MonitorInfo>)>,
) -> ResolvedOffline {
    let local_id = cfg.node_id.as_str();
    let local_pos = cfg.canvas.nodes.get(local_id).copied().map(sanitize_pos).unwrap_or_default();

    struct RawPeer {
        id: String,
        has_real_id: bool,
        cfg_name: String,
        cached_name: String,
        config_addr: String,
        addr: String,
        source: &'static str,
        monitors: Vec<MonitorInfo>,
        hidden_monitors: Vec<MonitorInfo>,
        monitors_known: bool,
        pos: NodePos,
        num: u8,
    }

    let mut raw: Vec<RawPeer> = Vec::new();
    let mut used_cache_ids: HashSet<String> = HashSet::new();

    // 1. 先按 config.toml 中的 peers 列表构建已配置对方
    for p in &cfg.peers {
        if raw.len() >= MAX_PEERS {
            break;
        }
        let matched: Option<(&String, &CachedPeerEntry)> = if !p.node_id.is_empty() {
            peers_cache.get_key_value(&p.node_id)
        } else if !p.addr.is_empty() {
            let target_canon = canonical_addr(&p.addr, cfg.port);
            peers_cache.iter().find(|(cid, entry)| {
                cid.as_str() != local_id
                    && !used_cache_ids.contains(cid.as_str())
                    && !entry.last_addr.trim().is_empty()
                    && canonical_addr(&entry.last_addr, cfg.port) == target_canon
            })
        } else {
            None
        };

        let (id, has_real_id) = if !p.node_id.is_empty() {
            (p.node_id.clone(), true)
        } else if let Some((cid, _)) = matched {
            (cid.clone(), true)
        } else {
            (format!("addr:{}", p.addr), false)
        };
        if id == local_id || raw.iter().any(|r| r.id == id) {
            continue;
        }
        if let Some((cid, _)) = matched {
            used_cache_ids.insert(cid.clone());
        }

        let (monitors, hidden_monitors, monitors_known, cached_name, last_addr) =
            if let Some((_, entry)) = matched {
                let ms = rects_to_monitors_orient(&entry.monitors, &entry.dpis, &entry.orientations);
                let hms = rects_to_hidden_monitors_orient(
                    &entry.hidden_monitors,
                    &entry.hidden_dpis,
                    &entry.hidden_orientations,
                );
                let known = !ms.is_empty();
                (
                    if known { ms } else { placeholder_monitors() },
                    hms,
                    known,
                    entry.name.trim().to_string(),
                    entry.last_addr.trim().to_string(),
                )
            } else if cfg.peers.len() == 1
                && peers_cache.is_empty()
                && let Some((ln, lms)) = legacy_peer
            {
                (lms.clone(), Vec::new(), true, ln.trim().to_string(), String::new())
            } else {
                (placeholder_monitors(), Vec::new(), false, String::new(), String::new())
            };

        raw.push(RawPeer {
            id,
            has_real_id,
            cfg_name: p.name.clone(),
            cached_name,
            config_addr: p.addr.clone(),
            addr: last_addr,
            source: "configured",
            monitors,
            hidden_monitors,
            monitors_known,
            pos: NodePos::default(),
            num: 2,
        });
    }

    // 2. 补充 peers.json 中缓存的已发现/连入对方（未出现在 cfg.peers 中）
    for (cid, entry) in peers_cache {
        if raw.len() >= MAX_PEERS {
            break;
        }
        if cid == local_id || used_cache_ids.contains(cid.as_str()) || raw.iter().any(|r| r.id == *cid) {
            continue;
        }
        let ms = rects_to_monitors_orient(&entry.monitors, &entry.dpis, &entry.orientations);
        let hms = rects_to_hidden_monitors_orient(
            &entry.hidden_monitors,
            &entry.hidden_dpis,
            &entry.hidden_orientations,
        );
        let known = !ms.is_empty();
        raw.push(RawPeer {
            id: cid.clone(),
            has_real_id: true,
            cfg_name: String::new(),
            cached_name: entry.name.trim().to_string(),
            config_addr: String::new(),
            addr: entry.last_addr.trim().to_string(),
            source: "discovered",
            monitors: if known { ms } else { placeholder_monitors() },
            hidden_monitors: hms,
            monitors_known: known,
            pos: NodePos::default(),
            num: 2,
        });
    }

    let primary_id = raw.first().map(|r| r.id.clone());

    // 3. 确定性编号 1..=9（两台且 num 已定时保持 1/2，其余按参与 node_id 字典序编号，跨机一致）
    let (local_num, me_one) = if raw.len() <= 1 && (cfg.num == 1 || cfg.num == 2) {
        let lnum = cfg.num;
        if let Some(p) = raw.first_mut() {
            p.num = 3 - lnum;
        }
        (lnum, lnum == 1)
    } else if raw.len() <= 1 && !raw.first().is_some_and(|p| p.has_real_id) {
        let m1 = cfg.me_one();
        let (lnum, pnum) = if m1 { (1, 2) } else { (2, 1) };
        if let Some(p) = raw.first_mut() {
            p.num = pnum;
        }
        (lnum, m1)
    } else {
        let mut ids: Vec<String> = Vec::with_capacity(raw.len() + 1);
        ids.push(local_id.to_string());
        for p in &raw {
            ids.push(p.id.clone());
        }
        ids.sort();
        ids.dedup();
        let num_of = |id: &str| -> u8 {
            ids.iter().position(|x| x == id).map(|i| (i + 1).min(9) as u8).unwrap_or(1)
        };
        let lnum = num_of(local_id);
        for p in &mut raw {
            p.num = num_of(&p.id);
        }
        (lnum, lnum == 1)
    };

    // 4. 画布位置解析（优先 canvas.nodes，主对方缺省回退 layout，新增对方自动贴在最右）
    let saved_pos_for = |p: &RawPeer| -> Option<NodePos> {
        cfg.canvas.nodes.get(&p.id).copied().or_else(|| {
            (!p.config_addr.is_empty())
                .then(|| cfg.canvas.nodes.get(&format!("addr:{}", p.config_addr)).copied())
                .flatten()
        })
    };
    let mut placed_rects: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(raw.len() + 1);
    placed_rects.push(node_canvas_rect(local_pos, local_bounds));
    for p in &raw {
        if let Some(pos) = saved_pos_for(p) {
            placed_rects.push(node_canvas_rect(sanitize_pos(pos), monitors_bounds(&p.monitors)));
        }
    }
    for (idx, p) in raw.iter_mut().enumerate() {
        if let Some(pos) = saved_pos_for(p) {
            p.pos = sanitize_pos(pos);
        } else if idx == 0 {
            let pb = monitors_bounds(&p.monitors);
            p.pos = layout_to_node_pos(local_pos, local_bounds, pb, &cfg.layout);
            placed_rects.push(node_canvas_rect(p.pos, pb));
        } else {
            let max_r = placed_rects.iter().map(|r| r.2).max().unwrap_or(local_pos.x);
            p.pos = sanitize_pos(NodePos { x: max_r, y: local_pos.y, scale: 1.0 });
            placed_rects.push(node_canvas_rect(p.pos, monitors_bounds(&p.monitors)));
        }
    }

    let multi = raw.len() > 1;
    let mut peers: Vec<PeerSnapshot> = raw
        .into_iter()
        .map(|r| {
            let name = if !r.cfg_name.is_empty() {
                r.cfg_name
            } else if !r.cached_name.is_empty() {
                r.cached_name
            } else if multi && !r.config_addr.is_empty() {
                r.config_addr.clone()
            } else if multi && !r.addr.is_empty() {
                r.addr.clone()
            } else {
                "对方电脑".into()
            };
            let paused = cfg.paused_peers.contains(&r.id)
                || (!r.config_addr.is_empty() && cfg.paused_peers.contains(&format!("addr:{}", r.config_addr)));
            PeerSnapshot {
                id: r.id,
                num: r.num,
                name,
                config_addr: r.config_addr,
                addr: r.addr,
                connected: false,
                via_usb: false,
                source: r.source.into(),
                app_version: String::new(),
                caps: 0,
                supports_multi: false,
                supports_upd: false,
                monitors: r.monitors,
                hidden_monitors: r.hidden_monitors,
                monitors_known: r.monitors_known,
                supports_monitor_shield: false,
                supports_rotate: false,
                supports_calibrate: false,
                pos: r.pos,
                driving: false,
                driven_by: false,
                kbd_out: false,
                last_error: String::new(),
                paused,
            }
        })
        .collect();

    peers.sort_by(|a, b| a.num.cmp(&b.num).then_with(|| a.id.cmp(&b.id)));
    let primary_idx = primary_id
        .as_deref()
        .and_then(|pid| peers.iter().position(|p| p.id == pid))
        .or_else(|| (!peers.is_empty()).then_some(0));
    let peer_num = primary_idx
        .map(|i| peers[i].num)
        .unwrap_or(if me_one { 2 } else { 1 });

    ResolvedOffline { local_num, peer_num, me_one, local_pos, peers, primary_idx }
}

fn sync_layout_from_canvas(
    cfg: &mut Config,
    local_bounds: (i32, i32, i32, i32),
    peers_cache: &BTreeMap<String, CachedPeerEntry>,
    legacy_peer: &Option<(String, Vec<MonitorInfo>)>,
) {
    let resolved = resolve_offline_peers(cfg, local_bounds, peers_cache, legacy_peer);
    if let Some(idx) = resolved.primary_idx {
        let primary = &resolved.peers[idx];
        let pb = monitors_bounds(&primary.monitors);
        let derived = canvas_to_legacy_layout(resolved.local_pos, local_bounds, primary.pos, pb);
        cfg.layout.side = derived.side;
        cfg.layout.offset = derived.offset;
        cfg.layout.scale = derived.scale;
        cfg.layout.rev = cfg.canvas.rev;
    }
}

fn build_offline_snapshot_with_cfg(
    dir: &Path,
    cfg: Config,
    local_mons: Vec<MonitorInfo>,
    ips: Vec<String>,
    autostart: bool,
    is_daemon_running: bool,
) -> AppSnapshot {
    let peers_cache = load_peers_cache_in(dir);
    let legacy_peer = load_peer_monitors_in(dir);
    let (active_local_mons, local_hidden_monitors) = split_local_monitor_infos(local_mons, &cfg.hidden_monitors);
    let local_bounds = monitors_bounds(&active_local_mons);
    let resolved = resolve_offline_peers(&cfg, local_bounds, &peers_cache, &legacy_peer);

    let (peer_known, peer_name, peer_monitors, primary_id) = match resolved.primary_idx {
        Some(idx) => {
            let p = &resolved.peers[idx];
            (p.monitors_known, p.name.clone(), p.monitors.clone(), Some(p.id.as_str()))
        }
        None => match &legacy_peer {
            Some((n, ms)) => (
                true,
                if n.trim().is_empty() { "对方电脑".into() } else { n.trim().to_string() },
                ms.clone(),
                None,
            ),
            None => (false, "对方电脑".into(), placeholder_monitors(), None),
        },
    };

    let layout = if let Some(idx) = resolved.primary_idx
        && cfg.canvas.rev > cfg.layout.rev
        && cfg.canvas.nodes.contains_key(&resolved.peers[idx].id)
    {
        let p = &resolved.peers[idx];
        canvas_to_legacy_layout(resolved.local_pos, local_bounds, p.pos, monitors_bounds(&p.monitors))
    } else {
        LayoutState {
            side: match cfg.layout.side.as_str() {
                "left" | "right" | "top" | "bottom" => cfg.layout.side.clone(),
                _ => "right".into(),
            },
            offset: cfg.layout.offset,
            scale: sanitize_scale(cfg.layout.scale),
        }
    };

    let audio_target = effective_audio_target(&cfg, primary_id);
    let audio_last_target = effective_audio_last_target(&cfg, primary_id);
    let audio_enabled = audio_target != "off";
    let legacy_mode = if !cfg.audio.target.trim().is_empty() {
        target_to_legacy_mode(&audio_target, &cfg.node_id)
    } else {
        cfg.audio.mode.as_str()
    };
    let audio_slot = audio_mode_slot(legacy_mode, resolved.me_one);
    let legacy_last_mode = if !cfg.audio.last_target.trim().is_empty() {
        target_to_legacy_mode(&audio_last_target, &cfg.node_id)
    } else if cfg.audio.last.trim() == "off" {
        "both"
    } else {
        cfg.audio.last.as_str()
    };
    let audio_last_slot = audio_mode_slot(legacy_last_mode, resolved.me_one).max(1);
    let audio_hint = if !audio_enabled {
        String::new()
    } else if audio_target == "all" {
        if resolved.peers.len() >= 2 { "全部都放".into() } else { "两台都放".into() }
    } else if audio_target == cfg.node_id {
        format!("全在 {} 号放", resolved.local_num)
    } else if let Some(p) = resolved.peers.iter().find(|p| p.id == audio_target) {
        format!("全在 {} 号放", p.num)
    } else {
        match audio_slot {
            1 => "全在 1 号放".into(),
            2 => "全在 2 号放".into(),
            _ => "两台都放".into(),
        }
    };

    let disconnected_peers: Vec<DisconnectedPeer> = cfg
        .blocked_peers
        .iter()
        .filter(|bp| !bp.hidden)
        .filter_map(|bp| {
            let id = bp.effective_id();
            if id.is_empty() || resolved.peers.iter().any(|p| p.id == id) {
                return None;
            }
            let addr = if !bp.config_addr.trim().is_empty() {
                bp.config_addr.trim().to_string()
            } else {
                bp.addr.trim().to_string()
            };
            let name = if !bp.name.trim().is_empty() {
                bp.name.trim().to_string()
            } else if !addr.is_empty() && addr != "USB 线" {
                addr.rsplit_once(':').map_or(addr.as_str(), |(h, _)| h).to_string()
            } else {
                "对方电脑".into()
            };
            let source = if !bp.source.trim().is_empty() {
                bp.source.trim().to_string()
            } else if !bp.config_addr.trim().is_empty() {
                "configured".into()
            } else {
                "discovered".into()
            };
            Some(DisconnectedPeer { id, name, addr, source })
        })
        .collect();

    AppSnapshot {
        daemon_running: is_daemon_running,
        app_version: APP_VERSION.into(),
        connected: false,
        paused: false,
        via_usb: false,
        peer_name,
        peer_addr: String::new(),
        peer_app: String::new(),
        peer_upd: false,
        last_error: String::new(),
        kbd_out: false,
        local_name: cfg.name,
        local_ips: ips,
        port: cfg.port,
        me_one: resolved.me_one,
        local_num: resolved.local_num,
        peer_num: resolved.peer_num,
        peer_config: cfg.peer.trim().into(),
        key: cfg.key,
        local_monitors: active_local_mons,
        local_hidden_monitors,
        peer_monitors,
        peer_known,
        layout,
        share_mouse: cfg.share.mouse,
        share_keyboard: cfg.share.keyboard,
        mouse_speed: cfg.input.speed.clamp(SPEED_MIN, SPEED_MAX),
        kbd_follow: cfg.input.kbd_follow,
        audio_enabled,
        audio_slot,
        audio_last_slot,
        audio_hint,
        audio_volume: cfg.audio.volume.clamp(0.0, 1.0),
        clip_enabled: cfg.clipboard.enabled,
        clip_files: cfg.clipboard.files,
        clip_notify: cfg.clipboard.notify,
        clip_images: cfg.clipboard.images,
        autostart,
        hotkey_vk: cfg.input.hotkey_vk,
        hotkey_label: hotkey_name(cfg.input.hotkey_vk),
        update: UpdateInfo::default(),
        local_id: cfg.node_id,
        connected_count: 0,
        supports_multi: true,
        canvas: CanvasSnapshot {
            rev: cfg.canvas.rev,
            local_pos: resolved.local_pos,
        },
        peers: resolved.peers,
        audio_target,
        audio_last_target,
        disconnected_peers,
        supports_local_rotate: false,
        pending_rotation: None,
    }
}

pub fn build_offline_snapshot() -> AppSnapshot {
    let dir = config_dir();
    let cfg = load_config();
    build_offline_snapshot_with_cfg(&dir, cfg, local_monitors(), lan_ips(), autostart_get(), daemon_running())
}

fn handle_offline_cmd_in(
    dir: &Path,
    use_lock: bool,
    cmd: UiCmd,
    local_mons: Vec<MonitorInfo>,
    ips: Vec<String>,
    autostart_val: bool,
    is_daemon_running: bool,
) -> CmdReply {
    let snap_from = |cfg: Config| {
        build_offline_snapshot_with_cfg(dir, cfg, local_mons.clone(), ips.clone(), autostart_val, is_daemon_running)
    };
    let current_snap = || {
        let cfg = if use_lock { load_config() } else { load_config_in(dir, true) };
        build_offline_snapshot_with_cfg(dir, cfg, local_mons.clone(), ips.clone(), autostart_val, is_daemon_running)
    };

    match cmd {
        UiCmd::GetSnapshot => CmdReply::ok(current_snap()),
        UiCmd::SetShare { mouse, keyboard } => {
            let cfg = update_config_in(dir, use_lock, |c| {
                if let Some(m) = mouse {
                    c.share.mouse = m;
                }
                if let Some(k) = keyboard {
                    c.share.keyboard = k;
                }
                c.share.rev = next_rev(c.share.rev);
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetMouseSpeed { speed } => {
            let v = (speed.clamp(SPEED_MIN, SPEED_MAX) * 20.0).round() / 20.0;
            let cfg = update_config_in(dir, use_lock, |c| c.input.speed = v);
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetKbdFollow { enabled } => {
            let cfg = update_config_in(dir, use_lock, |c| c.input.kbd_follow = enabled);
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetAudioSlot { slot } => {
            let peers_cache = load_peers_cache_in(dir);
            let legacy_peer = load_peer_monitors_in(dir);
            let local_bounds = monitors_bounds(&local_mons);
            let cfg = update_config_in(dir, use_lock, |c| {
                let resolved = resolve_offline_peers(c, local_bounds, &peers_cache, &legacy_peer);
                let primary_id = resolved.primary_idx.map(|i| resolved.peers[i].id.as_str());
                let currently_on = effective_audio_target(c, primary_id) != "off";
                let m = audio_slot_mode(slot.min(3), resolved.me_one).to_string();
                let t = legacy_mode_to_target(&m, &c.node_id, primary_id);
                if slot == 0 || currently_on {
                    c.audio.mode = m.clone();
                    c.audio.target = t.clone();
                    if m != "off" {
                        c.audio.last = m.clone();
                        c.audio.last_target = t;
                    }
                    c.audio.rev = next_rev(c.audio.rev);
                    c.audio.rev_mode = Some(m);
                } else {
                    c.audio.last = m;
                    if t != "off" {
                        c.audio.last_target = t;
                    }
                }
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetAudioToggle { enabled } => {
            let peers_cache = load_peers_cache_in(dir);
            let legacy_peer = load_peer_monitors_in(dir);
            let local_bounds = monitors_bounds(&local_mons);
            let cfg = update_config_in(dir, use_lock, |c| {
                let resolved = resolve_offline_peers(c, local_bounds, &peers_cache, &legacy_peer);
                let primary_id = resolved.primary_idx.map(|i| resolved.peers[i].id.as_str());
                if enabled {
                    let t = effective_audio_last_target(c, primary_id);
                    let m = target_to_legacy_mode(&t, &c.node_id).to_string();
                    c.audio.target = t.clone();
                    c.audio.last_target = t;
                    c.audio.mode = m.clone();
                    c.audio.last = m.clone();
                    c.audio.rev = next_rev(c.audio.rev);
                    c.audio.rev_mode = Some(m);
                } else {
                    let prev = effective_audio_last_target(c, primary_id);
                    c.audio.last_target = prev.clone();
                    c.audio.last = target_to_legacy_mode(&prev, &c.node_id).to_string();
                    c.audio.target = "off".into();
                    c.audio.mode = "off".into();
                    c.audio.rev = next_rev(c.audio.rev);
                    c.audio.rev_mode = Some("off".into());
                }
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetAudioTarget { target } => {
            let t = target.trim();
            if t.is_empty() || t.chars().any(char::is_control) {
                return CmdReply::err("声音目标无效");
            }
            let target_owned = t.to_string();
            let peers_cache = load_peers_cache_in(dir);
            let legacy_peer = load_peer_monitors_in(dir);
            let local_bounds = monitors_bounds(&local_mons);
            let cfg = update_config_in(dir, use_lock, |c| {
                let resolved = resolve_offline_peers(c, local_bounds, &peers_cache, &legacy_peer);
                let primary_id = resolved.primary_idx.map(|i| resolved.peers[i].id.as_str());
                let currently_on = effective_audio_target(c, primary_id) != "off";
                if target_owned == "off" {
                    let prev = effective_audio_last_target(c, primary_id);
                    c.audio.last_target = prev.clone();
                    c.audio.last = target_to_legacy_mode(&prev, &c.node_id).to_string();
                    c.audio.target = "off".into();
                    c.audio.mode = "off".into();
                    c.audio.rev = next_rev(c.audio.rev);
                    c.audio.rev_mode = Some("off".into());
                } else if currently_on {
                    let m = target_to_legacy_mode(&target_owned, &c.node_id).to_string();
                    c.audio.target = target_owned.clone();
                    c.audio.last_target = target_owned;
                    c.audio.mode = m.clone();
                    c.audio.last = m.clone();
                    c.audio.rev = next_rev(c.audio.rev);
                    c.audio.rev_mode = Some(m);
                } else {
                    c.audio.last_target = target_owned.clone();
                    c.audio.last = target_to_legacy_mode(&target_owned, &c.node_id).to_string();
                    c.audio.target = "off".into();
                    c.audio.mode = "off".into();
                }
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetAudioVolume { volume } => {
            let v = volume.clamp(0.0, 1.0);
            let cfg = update_config_in(dir, use_lock, |c| c.audio.volume = v);
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetClipboard { enabled, files, notify } => {
            let cfg = update_config_in(dir, use_lock, |c| {
                if let Some(e) = enabled {
                    c.clipboard.enabled = e;
                }
                if let Some(f) = files {
                    c.clipboard.files = f;
                }
                if let Some(n) = notify {
                    c.clipboard.notify = n;
                }
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetLayout { side, offset, scale } => {
            let s = side.trim().to_ascii_lowercase();
            if !matches!(s.as_str(), "left" | "right" | "top" | "bottom") {
                return CmdReply::err("排布方向无效");
            }
            let sc = sanitize_scale(scale);
            let peers_cache = load_peers_cache_in(dir);
            let legacy_peer = load_peer_monitors_in(dir);
            let cfg = update_config_in(dir, use_lock, |c| {
                let (active_local, _) = split_local_monitor_infos(local_mons.clone(), &c.hidden_monitors);
                let me = monitors_bounds(&active_local);
                let resolved = resolve_offline_peers(c, me, &peers_cache, &legacy_peer);
                let pb = resolved
                    .primary_idx
                    .map(|i| monitors_bounds(&resolved.peers[i].monitors))
                    .or_else(|| legacy_peer.as_ref().map(|(_, ms)| monitors_bounds(ms)))
                    .unwrap_or((0, 0, 1920, 1080));
                let clamped = clamp_offset_in(me, &s, (pb.2 - pb.0) as f64 * sc, (pb.3 - pb.1) as f64 * sc, offset);
                let changed = c.layout.side != s || c.layout.offset != clamped || (c.layout.scale - sc).abs() > 1e-9;
                if changed {
                    c.layout.side = s;
                    c.layout.offset = clamped;
                    c.layout.scale = sc;
                    let rev = next_rev(c.layout.rev.max(c.canvas.rev));
                    c.layout.rev = rev;
                    if let Some(idx) = resolved.primary_idx {
                        let pid = resolved.peers[idx].id.clone();
                        let lpos = resolved.local_pos;
                        c.canvas.nodes.entry(c.node_id.clone()).or_insert(lpos);
                        let ppos = layout_to_node_pos(lpos, me, pb, &c.layout);
                        c.canvas.nodes.insert(pid, ppos);
                        c.canvas.rev = rev;
                    }
                }
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetCanvas { nodes } => {
            let mut sanitized: BTreeMap<String, NodePos> = BTreeMap::new();
            for (k, pos) in nodes {
                let id = k.trim();
                if !id.is_empty() {
                    sanitized.insert(id.to_string(), sanitize_pos(pos));
                }
            }
            if sanitized.is_empty() {
                return CmdReply::err("排布节点为空");
            }
            let peers_cache = load_peers_cache_in(dir);
            let legacy_peer = load_peer_monitors_in(dir);
            let cfg = update_config_in(dir, use_lock, |c| {
                let (active_local, _) = split_local_monitor_infos(local_mons.clone(), &c.hidden_monitors);
                let me = monitors_bounds(&active_local);
                if !sanitized.contains_key(&c.node_id) {
                    let prev_local = c.canvas.nodes.get(&c.node_id).copied().map(sanitize_pos).unwrap_or_default();
                    sanitized.insert(c.node_id.clone(), prev_local);
                }
                let changed = c.canvas.nodes.len() != sanitized.len()
                    || sanitized.iter().any(|(k, v)| c.canvas.nodes.get(k).is_none_or(|old| !pos_eq(*old, *v)));
                if changed {
                    c.canvas.nodes = sanitized;
                    c.canvas.rev = next_rev(c.canvas.rev);
                    sync_layout_from_canvas(c, me, &peers_cache, &legacy_peer);
                }
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetCanvasNode { id, x, y, scale } => {
            let id_trim = id.trim();
            if id_trim.is_empty() {
                return CmdReply::err("节点标识无效");
            }
            let pos = sanitize_pos(NodePos { x, y, scale });
            let id_owned = id_trim.to_string();
            let peers_cache = load_peers_cache_in(dir);
            let legacy_peer = load_peer_monitors_in(dir);
            let cfg = update_config_in(dir, use_lock, |c| {
                let (active_local, _) = split_local_monitor_infos(local_mons.clone(), &c.hidden_monitors);
                let me = monitors_bounds(&active_local);
                c.canvas.nodes.entry(c.node_id.clone()).or_default();
                let changed = c.canvas.nodes.get(&id_owned).is_none_or(|old| !pos_eq(*old, pos));
                if changed {
                    c.canvas.nodes.insert(id_owned, pos);
                    c.canvas.rev = next_rev(c.canvas.rev);
                    sync_layout_from_canvas(c, me, &peers_cache, &legacy_peer);
                }
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetLocalName { name } => match clean_name(&name) {
            None => CmdReply::err("名字不能为空且最多 16 字"),
            Some(clean) => {
                let cfg = update_config_in(dir, use_lock, |c| c.name = clean);
                CmdReply::ok(snap_from(cfg))
            }
        },
        UiCmd::RenamePeer { .. } => CmdReply::err("未连接对方"),
        UiCmd::RenamePeerById { id, name } => {
            let Some(clean) = clean_name(&name) else {
                return CmdReply::err("名字不能为空且最多 16 字");
            };
            let id_trim = id.trim();
            let cur = if use_lock { load_config() } else { load_config_in(dir, true) };
            if !id_trim.is_empty() && id_trim == cur.node_id {
                let cfg = update_config_in(dir, use_lock, |c| c.name = clean);
                CmdReply::ok(snap_from(cfg))
            } else {
                CmdReply::err("未连接对方")
            }
        }
        UiCmd::SetPeerAddr { peer } => {
            let trimmed = peer.trim();
            if peer_ip(trimmed).is_err() {
                return CmdReply::err("格式不对");
            }
            if is_own_addr(trimmed, &ips) {
                return CmdReply::err("这是本机地址");
            }
            let val = trimmed.to_string();
            let peers_cache = load_peers_cache_in(dir);
            let cfg = update_config_in(dir, use_lock, |c| {
                if val.is_empty() {
                    if !c.peers.is_empty() {
                        c.peers.remove(0);
                    }
                    c.peer.clear();
                } else {
                    let target_canon = canonical_addr(&val, c.port);
                    let matched = peers_cache.iter().find(|(cid, entry)| {
                        cid.as_str() != c.node_id
                            && !entry.last_addr.trim().is_empty()
                            && canonical_addr(&entry.last_addr, c.port) == target_canon
                    });
                    c.blocked_peers.retain(|bp| {
                        let same_addr = !val.is_empty()
                            && (canonical_addr(&bp.config_addr, c.port) == target_canon
                                || canonical_addr(&bp.addr, c.port) == target_canon);
                        let same_nid = matched.is_some_and(|(cid, _)| !bp.node_id.is_empty() && &bp.node_id == cid);
                        !(same_addr || same_nid)
                    });
                    if c.peers.is_empty() {
                        c.peers.push(PeerCfg {
                            addr: val.clone(),
                            node_id: matched.map(|(cid, _)| cid.clone()).unwrap_or_default(),
                            name: matched.map(|(_, e)| e.name.trim().to_string()).unwrap_or_default(),
                        });
                    } else {
                        let same = canonical_addr(&c.peers[0].addr, c.port) == target_canon;
                        c.peers[0].addr = val.clone();
                        if !same {
                            c.peers[0].node_id = matched.map(|(cid, _)| cid.clone()).unwrap_or_default();
                            c.peers[0].name = matched.map(|(_, e)| e.name.trim().to_string()).unwrap_or_default();
                        }
                    }
                }
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::AddPeer { addr } => {
            let trimmed = addr.trim();
            if trimmed.is_empty() {
                return CmdReply::err("请输入对方地址");
            }
            if peer_ip(trimmed).is_err() {
                return CmdReply::err("格式不对");
            }
            if is_own_addr(trimmed, &ips) {
                return CmdReply::err("这是本机地址");
            }
            let val = trimmed.to_string();
            let peers_cache = load_peers_cache_in(dir);
            match try_update_config_in(dir, use_lock, |c| {
                let target_canon = canonical_addr(&val, c.port);
                if c.peers.iter().any(|p| canonical_addr(&p.addr, c.port) == target_canon) {
                    return Err("该地址已存在");
                }
                if c.peers.len() >= MAX_PEERS {
                    return Err("最多支持 8 台对方电脑");
                }
                let matched = peers_cache.iter().find(|(cid, entry)| {
                    cid.as_str() != c.node_id
                        && !entry.last_addr.trim().is_empty()
                        && canonical_addr(&entry.last_addr, c.port) == target_canon
                });
                c.blocked_peers.retain(|bp| {
                    let same_addr = canonical_addr(&bp.config_addr, c.port) == target_canon
                        || canonical_addr(&bp.addr, c.port) == target_canon;
                    let same_nid = matched.is_some_and(|(cid, _)| !bp.node_id.is_empty() && &bp.node_id == cid);
                    !(same_addr || same_nid)
                });
                c.peers.push(PeerCfg {
                    addr: val,
                    node_id: matched.map(|(cid, _)| cid.clone()).unwrap_or_default(),
                    name: matched.map(|(_, e)| e.name.trim().to_string()).unwrap_or_default(),
                });
                Ok(())
            }) {
                Ok(cfg) => CmdReply::ok(snap_from(cfg)),
                Err(msg) => CmdReply::err(msg),
            }
        }
        UiCmd::RemovePeer { id, addr } => {
            let id_trim = id.trim();
            let addr_trim = addr.as_deref().map(str::trim).unwrap_or("");
            if id_trim.is_empty() && addr_trim.is_empty() {
                return CmdReply::err("缺少目标标识");
            }
            let mut removed_ids: HashSet<String> = HashSet::new();
            if !id_trim.is_empty() {
                removed_ids.insert(id_trim.to_string());
            }
            let synth_addr = id_trim.strip_prefix("addr:").unwrap_or("");
            let mut cache = load_peers_cache_in(dir);
            let mut real_node_id = if !id_trim.is_empty() && !id_trim.starts_with("addr:") {
                id_trim.to_string()
            } else {
                String::new()
            };
            let mut meta_name = String::new();
            let mut meta_cfg_addr = addr_trim.to_string();
            let mut meta_dial_addr = String::new();
            let mut meta_source = String::new();

            let cfg = update_config_in(dir, use_lock, |c| {
                let addr_canon = canonical_addr(addr_trim, c.port);
                let synth_canon = canonical_addr(synth_addr, c.port);

                for (cid, entry) in &cache {
                    let e_canon = canonical_addr(&entry.last_addr, c.port);
                    if removed_ids.contains(cid)
                        || (!addr_canon.is_empty() && !e_canon.is_empty() && e_canon == addr_canon)
                        || (!synth_canon.is_empty() && !e_canon.is_empty() && e_canon == synth_canon)
                    {
                        removed_ids.insert(cid.clone());
                        if real_node_id.is_empty() {
                            real_node_id = cid.clone();
                        }
                        if meta_name.is_empty() && !entry.name.trim().is_empty() {
                            meta_name = entry.name.trim().to_string();
                        }
                        if meta_dial_addr.is_empty() && !entry.last_addr.trim().is_empty() {
                            meta_dial_addr = entry.last_addr.trim().to_string();
                        }
                    }
                }

                c.peers.retain(|p| {
                    let p_canon = canonical_addr(&p.addr, c.port);
                    let match_id = (!id_trim.is_empty()
                        && ((!p.node_id.is_empty() && p.node_id == id_trim)
                            || (p.node_id.is_empty() && format!("addr:{}", p.addr) == id_trim)))
                        || (!real_node_id.is_empty() && p.node_id == real_node_id);
                    let match_addr = !addr_canon.is_empty() && !p_canon.is_empty() && p_canon == addr_canon;
                    let match_synth = !synth_canon.is_empty() && !p_canon.is_empty() && p_canon == synth_canon;
                    let remove = match_id || match_addr || match_synth;
                    if remove {
                        if !p.node_id.is_empty() {
                            removed_ids.insert(p.node_id.clone());
                            if real_node_id.is_empty() {
                                real_node_id = p.node_id.clone();
                            }
                        }
                        if !p.addr.is_empty() {
                            removed_ids.insert(format!("addr:{}", p.addr));
                            if meta_cfg_addr.is_empty() {
                                meta_cfg_addr = p.addr.trim().to_string();
                            }
                        }
                        if meta_name.is_empty() && !p.name.trim().is_empty() {
                            meta_name = p.name.trim().to_string();
                        }
                        if meta_source.is_empty() {
                            meta_source = "configured".into();
                        }
                    }
                    !remove
                });
                if meta_cfg_addr.is_empty() && !synth_addr.is_empty() {
                    meta_cfg_addr = synth_addr.to_string();
                }
                if meta_dial_addr.is_empty() && !meta_cfg_addr.is_empty() {
                    meta_dial_addr = meta_cfg_addr.clone();
                }
                if meta_source.is_empty() {
                    meta_source = if !meta_cfg_addr.is_empty() { "configured".into() } else { "discovered".into() };
                }
                for rid in &removed_ids {
                    c.paused_peers.remove(rid);
                    c.canvas.nodes.remove(rid);
                }
                if !real_node_id.is_empty() || !meta_cfg_addr.is_empty() || !meta_dial_addr.is_empty() {
                    c.blocked_peers.retain(|bp| {
                        let match_nid = !real_node_id.is_empty() && bp.node_id == real_node_id;
                        let match_ca = !meta_cfg_addr.is_empty() && bp.config_addr.eq_ignore_ascii_case(&meta_cfg_addr);
                        !(match_nid || match_ca)
                    });
                    c.blocked_peers.push(BlockedPeer {
                        node_id: real_node_id.clone(),
                        name: meta_name.clone(),
                        config_addr: meta_cfg_addr.clone(),
                        addr: meta_dial_addr.clone(),
                        source: meta_source.clone(),
                        hidden: false,
                    });
                }

                if removed_ids.contains(c.audio.target.trim()) {
                    c.audio.target = "off".into();
                    c.audio.mode = "off".into();
                    c.audio.rev = next_rev(c.audio.rev);
                    c.audio.rev_mode = Some("off".into());
                }
                if removed_ids.contains(c.audio.last_target.trim()) {
                    c.audio.last_target = "all".into();
                    c.audio.last = "both".into();
                }
            });

            // 同步清理 peers.json 中的对应缓存条目
            if !cache.is_empty() {
                let before = cache.len();
                cache.retain(|cid, _| !removed_ids.contains(cid));
                if cache.len() != before {
                    let _ = save_peers_cache_in(dir, &cache);
                }
            }

            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetPeerPause { id, paused } => {
            let id_trim = id.trim();
            if id_trim.is_empty() {
                return CmdReply::err("缺少目标标识");
            }
            let id_owned = id_trim.to_string();
            let cfg = update_config_in(dir, use_lock, |c| {
                let mut key = id_owned.clone();
                if let Some(p) = c.peers.iter().find(|p| {
                    (!p.node_id.is_empty() && p.node_id == id_owned) || format!("addr:{}", p.addr) == id_owned
                }) && !p.node_id.is_empty()
                {
                    key = p.node_id.clone();
                }
                let prev_rev = c.paused_peer_revs.get(&key).copied().unwrap_or(0);
                let rev = next_rev(prev_rev);
                if paused {
                    c.paused_peers.insert(key.clone());
                } else {
                    c.paused_peers.remove(&key);
                    c.paused_peers.remove(&id_owned);
                }
                c.paused_peer_revs.insert(key, rev);
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::ReconnectPeer { id, addr } => {
            let id_trim = id.trim();
            let addr_trim = addr.as_deref().map(str::trim).unwrap_or("");
            if id_trim.is_empty() && addr_trim.is_empty() {
                return CmdReply::err("缺少目标标识");
            }
            let id_owned = id_trim.to_string();
            let addr_owned = addr_trim.to_string();
            let cfg = update_config_in(dir, use_lock, |c| {
                let mut found: Option<BlockedPeer> = None;
                c.blocked_peers.retain(|bp| {
                    let m = (!id_owned.is_empty()
                        && (bp.effective_id() == id_owned || (!bp.node_id.is_empty() && bp.node_id == id_owned)))
                        || (!addr_owned.is_empty()
                            && (bp.config_addr.eq_ignore_ascii_case(&addr_owned)
                                || bp.addr.eq_ignore_ascii_case(&addr_owned)));
                    if m {
                        if found.is_none() {
                            found = Some(bp.clone());
                        }
                        false
                    } else {
                        true
                    }
                });
                if let Some(bp) = found {
                    if !bp.config_addr.trim().is_empty() && c.peers.len() < MAX_PEERS {
                        c.peers.push(PeerCfg {
                            addr: bp.config_addr,
                            node_id: bp.node_id,
                            name: bp.name,
                        });
                    }
                } else if !addr_owned.is_empty() && addr_owned != "USB 线" && c.peers.len() < MAX_PEERS {
                    c.peers.push(PeerCfg {
                        addr: addr_owned,
                        node_id: if id_owned.starts_with("addr:") { String::new() } else { id_owned },
                        name: String::new(),
                    });
                }
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::ForgetDisconnectedPeer { id } => {
            let id_trim = id.trim();
            if id_trim.is_empty() {
                return CmdReply::err("缺少目标标识");
            }
            let id_owned = id_trim.to_string();
            let cfg = update_config_in(dir, use_lock, |c| {
                c.blocked_peers.retain_mut(|bp| {
                    let matched = bp.effective_id() == id_owned || (!bp.node_id.is_empty() && bp.node_id == id_owned);
                    if !matched {
                        return true;
                    }
                    if !bp.node_id.is_empty() {
                        bp.hidden = true;
                        true
                    } else {
                        false
                    }
                });
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetMonitorHidden { node_id, key, hidden } => {
            let key_trim = key.trim();
            if key_trim.is_empty() {
                return CmdReply::err("缺少屏幕标识");
            }
            let target_id = node_id.trim();
            let mut err_msg: Option<&'static str> = None;
            let cfg = update_config_in(dir, use_lock, |c| {
                if !target_id.is_empty() && target_id != c.node_id {
                    err_msg = Some("对方未在线，无法修改其屏幕屏蔽状态");
                    return;
                }
                let all_keys: Vec<String> = local_mons
                    .iter()
                    .map(|m| {
                        if m.key.is_empty() {
                            monitor_key(m.l, m.t, m.r, m.b)
                        } else {
                            m.key.clone()
                        }
                    })
                    .collect();
                if hidden {
                    if !all_keys.iter().any(|k| k == key_trim) {
                        err_msg = Some("未找到对应屏幕");
                        return;
                    }
                    let mut next = c.hidden_monitors.clone();
                    next.insert(key_trim.to_string());
                    let active_after = all_keys.iter().filter(|k| !next.contains(*k)).count();
                    if active_after == 0 {
                        err_msg = Some("至少需要保留 1 块活跃屏幕");
                        return;
                    }
                    c.hidden_monitors = next;
                } else {
                    c.hidden_monitors.remove(key_trim);
                }
            });
            if let Some(msg) = err_msg {
                return CmdReply::err(msg);
            }
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::RestoreAllMonitors => {
            let cfg = update_config_in(dir, use_lock, |c| {
                c.hidden_monitors.clear();
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetMonitorOrientation { .. } | UiCmd::ConfirmMonitorOrientation { .. } => {
            CmdReply::err("请先启动 KM Link 后台后再调整屏幕朝向")
        }
        UiCmd::StartCalibration { .. } | UiCmd::StartLocalCalibration { .. } | UiCmd::CancelCalibration => {
            CmdReply::err("请先启动 KM Link 后台后再执行位置校准")
        }
        UiCmd::SetKey { key } => {
            let k: String = key.chars().filter(|c| !c.is_whitespace()).collect();
            if !parse_key_ok(&k) {
                return CmdReply::err("须为 64 位十六进制");
            }
            let lower = k.to_ascii_lowercase();
            let cfg = update_config_in(dir, use_lock, |c| c.key = lower);
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::RotateKey => {
            let fresh = new_key_hex();
            let cfg = update_config_in(dir, use_lock, |c| {
                c.key = fresh;
                c.blocked_peers.clear();
                c.paused_peers.clear();
            });
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::SetAutostart { enabled } => {
            if enabled && !autostart_set(true) {
                return CmdReply::err("未找到后台主程序 kmlink.exe");
            }
            if !enabled {
                autostart_set(false);
            }
            let actual = autostart_get();
            let cfg = update_config_in(dir, use_lock, |c| c.autostart = actual);
            CmdReply::ok(build_offline_snapshot_with_cfg(
                dir,
                cfg,
                local_mons,
                ips,
                actual,
                is_daemon_running,
            ))
        }
        UiCmd::SetHotkey { vk } => {
            if !hotkey_ok(vk) {
                return CmdReply::err("只能用功能键");
            }
            let cfg = update_config_in(dir, use_lock, |c| c.input.hotkey_vk = vk);
            CmdReply::ok(snap_from(cfg))
        }
        UiCmd::OpenConfigDir => {
            open_config_dir();
            CmdReply::ok(current_snap())
        }
        UiCmd::SetPause { .. } | UiCmd::CheckUpdate | UiCmd::StartUpdate => {
            CmdReply::err("后台程序未运行")
        }
        UiCmd::OpenSettings | UiCmd::Quit => CmdReply::ok(current_snap()),
    }
}

pub fn handle_offline_cmd(cmd: UiCmd) -> CmdReply {
    let dir = config_dir();
    handle_offline_cmd_in(&dir, true, cmd, local_monitors(), lan_ips(), autostart_get(), daemon_running())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_positioning_bottom_and_top_taskbar() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1032 };
        // Bottom taskbar anchor near right edge
        let a_bot = AnchorRect { left: 1740, top: 1036, right: 1772, bottom: 1076 };
        let r = compute_tray_rect_in(a_bot, work, 340.0, 1.0);
        // Shell bottom sits at work.bottom - 10 = 1022; shell top = 1022 - 340 = 682
        assert_eq!(r.y, 682 - TRAY_PAD_TOP as i32);
        assert_eq!(r.w, (TRAY_SHELL_W + TRAY_PAD_X * 2.0) as i32);
        assert_eq!(r.h, 340 + (TRAY_PAD_TOP + TRAY_PAD_BOT) as i32);
        // Clamped so shell right <= work.right - 10 = 1910
        assert!(r.x + TRAY_PAD_X as i32 + TRAY_SHELL_W as i32 <= 1910);

        // Top taskbar anchor
        let work_top = RECT { left: 0, top: 48, right: 1920, bottom: 1080 };
        let a_top = AnchorRect { left: 1740, top: 4, right: 1772, bottom: 44 };
        let rt = compute_tray_rect_in(a_top, work_top, 340.0, 1.5);
        // Shell top sits at work.top + 10*1.5 = 63
        assert_eq!(rt.y, 48 + 15 - (TRAY_PAD_TOP * 1.5).round() as i32);
    }

    #[test]
    fn offline_validation_matches_daemon() {
        assert!(hotkey_ok(0x91));
        assert!(hotkey_ok(0x70));
        assert!(!hotkey_ok(0x41));
        assert_eq!(hotkey_name(0x91), "Scroll Lock");
        assert_eq!(hotkey_name(0x7B), "F12");
        assert!(peer_ip("192.168.1.10").is_ok());
        assert!(peer_ip("192.168.1.10:47900").is_ok());
        assert!(peer_ip("192.168.1.10:0").is_err());
        assert!(is_own_addr("localhost", &[]));
        assert!(is_own_addr("192.168.1.5", &["192.168.1.5".into()]));

        // 离线排布 offset 钳制与多屏外接框
        let me = monitors_bounds(&[
            MonitorInfo {
                l: -1920,
                t: 0,
                r: 0,
                b: 1080,
                dpi: Some(96),
                primary: false,
                key: "-1920,0,0,1080".into(),
                hidden: false,
                orientation: 0,
            },
            MonitorInfo {
                l: 0,
                t: 0,
                r: 2560,
                b: 1440,
                dpi: Some(144),
                primary: true,
                key: "0,0,2560,1440".into(),
                hidden: false,
                orientation: 0,
            },
        ]);
        assert_eq!(me, (-1920, 0, 2560, 1440));
        assert_eq!(clamp_offset_in(me, "left", 1920.0, 1080.0, 99999), 1439);
        assert_eq!(clamp_offset_in(me, "left", 1920.0, 1080.0, -99999), -1079);

        // 托盘溢出弹窗与左侧任务栏定位
        let work_left = RECT { left: 64, top: 0, right: 1920, bottom: 1080 };
        let a_left = AnchorRect { left: 10, top: 900, right: 52, bottom: 940 };
        let rl = compute_tray_rect_in(a_left, work_left, 360.0, 1.0);
        assert!(rl.x + TRAY_PAD_X as i32 >= work_left.left + TRAY_TASKBAR_GAP as i32);
        assert!(rl.y + TRAY_PAD_TOP as i32 >= work_left.top + TRAY_TASKBAR_GAP as i32);
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static CNT: AtomicU32 = AtomicU32::new(1);
            let n = CNT.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("kmlink-store-test-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_local_monitors() -> Vec<MonitorInfo> {
        vec![MonitorInfo {
            l: 0,
            t: 0,
            r: 2560,
            b: 1440,
            dpi: Some(144),
            primary: true,
            key: "0,0,2560,1440".into(),
            hidden: false,
            orientation: 0,
        }]
    }

    fn test_ips() -> Vec<String> {
        vec!["192.168.1.10".into()]
    }

    #[test]
    fn legacy_config_migration_and_backward_compat() {
        let dir = TempDir::new("legacy");
        let key = "ab".repeat(32);
        std::fs::write(
            dir.0.join("config.toml"),
            format!(
                r#"name = "工位机"
port = 47900
peer = "192.168.1.20"
key = "{key}"
num = 1

[layout]
side = "left"
offset = 200
scale = 1.0
rev = 10

[audio]
mode = "here"
last = "here"
rev = 5
volume = 0.75
"#
            ),
        )
        .unwrap();
        std::fs::write(
            dir.0.join("peer.json"),
            r#"{"name":"MacBook","monitors":[{"l":0,"t":0,"r":1920,"b":1080}],"dpis":[192]}"#,
        )
        .unwrap();

        let snap1 = build_offline_snapshot_with_cfg(
            &dir.0,
            load_config_in(&dir.0, true),
            test_local_monitors(),
            test_ips(),
            false,
            false,
        );
        // node_id 必须是自动生成并落盘的 16 位小写十六进制
        assert_eq!(snap1.local_id.len(), 16);
        assert!(snap1.local_id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert!(snap1.supports_multi);
        assert_eq!(snap1.connected_count, 0);
        assert_eq!(snap1.local_num, 1);
        assert_eq!(snap1.peer_num, 2);
        assert!(snap1.me_one);
        assert_eq!(snap1.peer_config, "192.168.1.20");
        assert_eq!(snap1.peer_name, "MacBook");
        assert!(snap1.peer_known);
        assert_eq!(snap1.peers.len(), 1);
        assert_eq!(snap1.peers[0].config_addr, "192.168.1.20");
        assert_eq!(snap1.peers[0].source, "configured");
        assert_eq!(snap1.peers[0].name, "MacBook");
        assert!(snap1.peers[0].monitors_known);
        assert_eq!(snap1.peers[0].monitors[0].dpi, Some(192));
        // 左侧 offset=200、对方宽 1920 => pos = (-1920, 200, 1.0)
        assert_eq!(snap1.peers[0].pos, NodePos { x: -1920, y: 200, scale: 1.0 });
        assert_eq!(snap1.layout, LayoutState { side: "left".into(), offset: 200, scale: 1.0 });
        assert!(snap1.audio_enabled);
        assert_eq!(snap1.audio_target, snap1.local_id);
        assert_eq!(snap1.audio_last_target, snap1.local_id);
        assert_eq!(snap1.audio_slot, 1);

        // 再次加载时 node_id 必须保持稳定（已落盘）
        let snap2 = build_offline_snapshot_with_cfg(
            &dir.0,
            load_config_in(&dir.0, true),
            test_local_monitors(),
            test_ips(),
            false,
            false,
        );
        assert_eq!(snap2.local_id, snap1.local_id);
        assert_eq!(snap2.key, key);
    }

    #[test]
    fn multi_peer_offline_commands_and_config_roundtrip() {
        let dir = TempDir::new("multi");
        let run = |cmd: UiCmd| {
            handle_offline_cmd_in(&dir.0, false, cmd, test_local_monitors(), test_ips(), false, false)
        };

        // 预置固定本机 node_id（处于字典序中间，便于验证 3 机确定性编号）
        let key = "12".repeat(32);
        std::fs::write(
            dir.0.join("config.toml"),
            format!(
                r#"node_id = "bbbbbbbbbbbbbbbb"
name = "CenterPC"
port = 47900
key = "{key}"
"#
            ),
        )
        .unwrap();

        // 1. AddPeer 校验与添加
        assert!(!run(UiCmd::AddPeer { addr: "".into() }).ok);
        assert!(!run(UiCmd::AddPeer { addr: "999.999.999.999".into() }).ok);
        assert!(!run(UiCmd::AddPeer { addr: "192.168.1.10".into() }).ok);
        assert!(!run(UiCmd::AddPeer { addr: "localhost".into() }).ok);

        let r1 = run(UiCmd::AddPeer { addr: "192.168.1.20".into() });
        assert!(r1.ok);
        let s1 = r1.snapshot.unwrap();
        assert_eq!(s1.peer_config, "192.168.1.20");
        assert_eq!(s1.peers.len(), 1);
        assert_eq!(s1.peers[0].config_addr, "192.168.1.20");

        // 重复地址（含省略默认端口与显式默认端口等价）被拒绝
        assert!(!run(UiCmd::AddPeer { addr: "192.168.1.20:47900".into() }).ok);

        // 写入 peers.json（包含 1 个匹配已配置地址的对方 + 1 个 gossip 发现的对方）
        let mut cache = BTreeMap::new();
        cache.insert(
            "aaaaaaaaaaaaaaaa".into(),
            CachedPeerEntry {
                name: "LeftMac".into(),
                monitors: vec![PeerRect { l: 0, t: 0, r: 1920, b: 1080 }],
                dpis: vec![192],
                orientations: vec![90],
                hidden_monitors: Vec::new(),
                hidden_dpis: Vec::new(),
                hidden_orientations: Vec::new(),
                last_addr: "192.168.1.20:47900".into(),
            },
        );
        cache.insert(
            "cccccccccccccccc".into(),
            CachedPeerEntry {
                name: "RightWin".into(),
                monitors: vec![PeerRect { l: 0, t: 0, r: 3840, b: 2160 }],
                dpis: vec![144],
                orientations: vec![180],
                hidden_monitors: Vec::new(),
                hidden_dpis: Vec::new(),
                hidden_orientations: Vec::new(),
                last_addr: "192.168.1.30:47900".into(),
            },
        );
        save_peers_cache_in(&dir.0, &cache).unwrap();

        let s_multi = run(UiCmd::GetSnapshot).snapshot.unwrap();
        assert_eq!(s_multi.local_id, "bbbbbbbbbbbbbbbb");
        // 3 台机器字典序：aaa=1, bbb(本机)=2, ccc=3
        assert_eq!(s_multi.local_num, 2);
        assert!(!s_multi.me_one);
        assert_eq!(s_multi.peers.len(), 2);
        assert_eq!(s_multi.peers[0].id, "aaaaaaaaaaaaaaaa");
        assert_eq!(s_multi.peers[0].num, 1);
        assert_eq!(s_multi.peers[0].source, "configured");
        assert_eq!(s_multi.peers[0].name, "LeftMac");
        assert!(s_multi.peers[0].monitors_known);
        assert_eq!(s_multi.peers[1].id, "cccccccccccccccc");
        assert_eq!(s_multi.peers[1].num, 3);
        assert_eq!(s_multi.peers[1].source, "discovered");
        assert_eq!(s_multi.peers[1].name, "RightWin");

        // 2. SetCanvasNode 与 SetCanvas（验证持久化、rev 递增与 legacy layout 同步）
        let rc1 = run(UiCmd::SetCanvasNode {
            id: "aaaaaaaaaaaaaaaa".into(),
            x: -1920,
            y: 180,
            scale: 1.0,
        });
        assert!(rc1.ok);
        let sc1 = rc1.snapshot.unwrap();
        assert!(sc1.canvas.rev > 0);
        let p_a = sc1.peers.iter().find(|p| p.id == "aaaaaaaaaaaaaaaa").unwrap();
        assert_eq!(p_a.pos, NodePos { x: -1920, y: 180, scale: 1.0 });
        assert_eq!(sc1.layout.side, "left");
        assert_eq!(sc1.layout.offset, 180);

        let mut nodes = BTreeMap::new();
        nodes.insert("bbbbbbbbbbbbbbbb".into(), NodePos { x: 0, y: 0, scale: 1.0 });
        nodes.insert("aaaaaaaaaaaaaaaa".into(), NodePos { x: -1920, y: 0, scale: 1.0 });
        nodes.insert("cccccccccccccccc".into(), NodePos { x: 2560, y: 120, scale: 0.75 });
        let rc2 = run(UiCmd::SetCanvas { nodes });
        assert!(rc2.ok);
        let sc2 = rc2.snapshot.unwrap();
        assert!(sc2.canvas.rev > sc1.canvas.rev);
        let p_c = sc2.peers.iter().find(|p| p.id == "cccccccccccccccc").unwrap();
        assert_eq!(p_c.pos, NodePos { x: 2560, y: 120, scale: 0.75 });
        // 拖拽不改变确定性编号
        assert_eq!(sc2.local_num, 2);
        assert_eq!(p_c.num, 3);

        // 兼容 SetLayout（含大幅错开 overhang）同步更新主对方 canvas 节点并保持往返一致
        let rl = run(UiCmd::SetLayout { side: "bottom".into(), offset: -1919, scale: 1.0 });
        assert!(rl.ok);
        let sl = rl.snapshot.unwrap();
        assert_eq!(sl.layout, LayoutState { side: "bottom".into(), offset: -1919, scale: 1.0 });
        let p_a_bot = sl.peers.iter().find(|p| p.id == "aaaaaaaaaaaaaaaa").unwrap();
        assert_eq!(p_a_bot.pos, NodePos { x: -1919, y: 1440, scale: 1.0 });
        let derived_back = canvas_to_legacy_layout(
            sl.canvas.local_pos,
            monitors_bounds(&test_local_monitors()),
            p_a_bot.pos,
            monitors_bounds(&p_a_bot.monitors),
        );
        assert_eq!(derived_back, sl.layout);

        // 3. SetAudioTarget 与 SetAudioToggle（关着时改目标仅更新 last_target，打开后恢复）
        let ra1 = run(UiCmd::SetAudioTarget { target: "cccccccccccccccc".into() });
        assert!(ra1.ok);
        let sa1 = ra1.snapshot.unwrap();
        assert!(!sa1.audio_enabled);
        assert_eq!(sa1.audio_target, "off");
        assert_eq!(sa1.audio_last_target, "cccccccccccccccc");

        let ra2 = run(UiCmd::SetAudioToggle { enabled: true });
        assert!(ra2.ok);
        let sa2 = ra2.snapshot.unwrap();
        assert!(sa2.audio_enabled);
        assert_eq!(sa2.audio_target, "cccccccccccccccc");
        assert_eq!(sa2.audio_last_target, "cccccccccccccccc");
        assert_eq!(sa2.audio_hint, "全在 3 号放");

        let ra3 = run(UiCmd::SetAudioTarget { target: "all".into() });
        assert!(ra3.ok);
        let sa3 = ra3.snapshot.unwrap();
        assert!(sa3.audio_enabled);
        assert_eq!(sa3.audio_target, "all");
        assert_eq!(sa3.audio_last_target, "all");
        assert_eq!(sa3.audio_hint, "全部都放");

        // 4. RenamePeerById：改本机成功、离线改远端返回错误
        let rn_local = run(UiCmd::RenamePeerById {
            id: "bbbbbbbbbbbbbbbb".into(),
            name: "MainDesk".into(),
        });
        assert!(rn_local.ok);
        assert_eq!(rn_local.snapshot.unwrap().local_name, "MainDesk");
        assert!(!run(UiCmd::RenamePeerById { id: "aaaaaaaaaaaaaaaa".into(), name: "NewMac".into() }).ok);
        assert!(!run(UiCmd::RenamePeerById { id: "bbbbbbbbbbbbbbbb".into(), name: "  ".into() }).ok);

        // 5. RemovePeer：移除发现对方（同时清理 peers.json、canvas.nodes），再移除已配置对方（清空 legacy peer）
        let _ = run(UiCmd::SetAudioTarget { target: "cccccccccccccccc".into() });
        let rm_c = run(UiCmd::RemovePeer { id: "cccccccccccccccc".into(), addr: None });
        assert!(rm_c.ok);
        let sc_after_rm = rm_c.snapshot.unwrap();
        assert_eq!(sc_after_rm.peers.len(), 1);
        assert_eq!(sc_after_rm.peers[0].id, "aaaaaaaaaaaaaaaa");
        // 被移除的音频目标自动重置为 off，last_target 重置为 all
        assert!(!sc_after_rm.audio_enabled);
        assert_eq!(sc_after_rm.audio_target, "off");
        assert_eq!(sc_after_rm.audio_last_target, "all");
        assert!(!load_peers_cache_in(&dir.0).contains_key("cccccccccccccccc"));

        let rm_a = run(UiCmd::RemovePeer { id: String::new(), addr: Some("192.168.1.20".into()) });
        assert!(rm_a.ok);
        let sa_after_rm = rm_a.snapshot.unwrap();
        assert!(sa_after_rm.peers.is_empty());
        assert_eq!(sa_after_rm.peer_config, "");

        // 6. TOML 落盘可读且保留 node_id / audio / canvas 结构
        let raw_toml = std::fs::read_to_string(dir.0.join("config.toml")).unwrap();
        let reloaded: Config = toml::from_str(&raw_toml).unwrap();
        assert_eq!(reloaded.node_id, "bbbbbbbbbbbbbbbb");
        assert_eq!(reloaded.name, "MainDesk");
        assert!(reloaded.peers.is_empty());
        assert_eq!(reloaded.peer, "");
        assert!(!reloaded.canvas.nodes.contains_key("cccccccccccccccc"));

        // 7. 达到 MAX_PEERS 上限（8）时拒绝新增第 9 台
        for i in 1..=MAX_PEERS {
            let r = run(UiCmd::AddPeer { addr: format!("192.168.2.{i}") });
            assert!(r.ok, "peer {i} should succeed");
        }
        let r9 = run(UiCmd::AddPeer { addr: "192.168.2.9".into() });
        assert!(!r9.ok, "9th peer must be rejected");

        // 8. 单机暂停、手动断开恢复条与隐藏记录
        let pause_res = run(UiCmd::SetPeerPause {
            id: "addr:192.168.2.1".into(),
            paused: true,
        });
        assert!(pause_res.ok);
        assert!(pause_res.snapshot.unwrap().peers.iter().any(|p| p.config_addr == "192.168.2.1" && p.paused));
        assert!(sa_after_rm.disconnected_peers.iter().any(|d| d.id == "cccccccccccccccc"));
        let forget_res = run(UiCmd::ForgetDisconnectedPeer {
            id: "cccccccccccccccc".into(),
        });
        assert!(forget_res.ok);
        assert!(!forget_res.snapshot.unwrap().disconnected_peers.iter().any(|d| d.id == "cccccccccccccccc"));
    }

    #[test]
    fn offline_monitor_shield_primary_promotion_and_restore_all() {
        let dir = TempDir::new("mon-shield");
        let key = "12".repeat(32);
        std::fs::write(
            dir.0.join("config.toml"),
            format!(
                r#"node_id = "1111111111111111"
name = "GEJUNJIE"
port = 47900
key = "{key}"
"#
            ),
        )
        .unwrap();

        let dual_mons = vec![
            MonitorInfo {
                l: -546,
                t: -2160,
                r: 3294,
                b: 0,
                dpi: Some(144),
                primary: false,
                key: "-546,-2160,3294,0".into(),
                hidden: false,
                orientation: 0,
            },
            MonitorInfo {
                l: 0,
                t: 0,
                r: 2560,
                b: 1600,
                dpi: Some(192),
                primary: true,
                key: "0,0,2560,1600".into(),
                hidden: false,
                orientation: 0,
            },
        ];
        let run = |cmd: UiCmd| {
            handle_offline_cmd_in(&dir.0, false, cmd, dual_mons.clone(), test_ips(), false, false)
        };

        // 屏蔽系统主屏：剩余副屏自动顶替 primary
        let r1 = run(UiCmd::SetMonitorHidden {
            node_id: String::new(),
            key: "0,0,2560,1600".into(),
            hidden: true,
        });
        assert!(r1.ok);
        let s1 = r1.snapshot.unwrap();
        assert_eq!(s1.local_monitors.len(), 1);
        assert_eq!(s1.local_monitors[0].key, "-546,-2160,3294,0");
        assert!(s1.local_monitors[0].primary);
        assert_eq!(s1.local_hidden_monitors.len(), 1);
        assert!(s1.local_hidden_monitors[0].hidden);

        // 拒绝屏蔽最后一块活跃屏
        let r_last = run(UiCmd::SetMonitorHidden {
            node_id: "1111111111111111".into(),
            key: "-546,-2160,3294,0".into(),
            hidden: true,
        });
        assert!(!r_last.ok);

        // 离线时拒绝修改远端设备屏幕屏蔽状态
        let r_remote = run(UiCmd::SetMonitorHidden {
            node_id: "2222222222222222".into(),
            key: "0,0,1920,1080".into(),
            hidden: true,
        });
        assert!(!r_remote.ok);

        // 全部恢复
        let r_all = run(UiCmd::RestoreAllMonitors);
        assert!(r_all.ok);
        let s_all = r_all.snapshot.unwrap();
        assert_eq!(s_all.local_monitors.len(), 2);
        assert!(s_all.local_hidden_monitors.is_empty());
    }
}
