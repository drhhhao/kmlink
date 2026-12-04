//! 设置窗口（单独进程：`kmlink.exe settings`，关掉就退出，不占主程序内存）。
//!
//! 采用定稿 **方案 A（760 × 500 逻辑像素）**：
//! - 无系统原生标题栏（`WS_POPUP` + Windows 11 `DWMWCP_ROUND` 圆角，顶栏空白处原生拖拽，右上 3D 玻璃圆钮 `−` / `×`）；
//! - 左上顶栏清晰露出 **`kmlink`** 品牌名 + 当前页名 + 实时连接状态；
//! - **窗口底板背景（`render_window_bg`）为干净的非 Liquid Glass 画布**，独立成单函数方便后续替换为自定义背景；
//! - 窗口内部所有组件（52px 悬浮 3D 水晶左轨、双屏 3D 厚水晶显示器体、2×2 凹凸磁贴、透明水滴透镜滑块、透明水晶拨钮开关、
//!   3D 抛光按钮、立体热键键帽、R20 换新密钥确认浮层）均通过 `src/glass.rs` 逐像素 SDF 3D 光学折射合成在窗口底板画布上。
//!
//! 4 页紧凑零废白架构：
//!   1. 空间（`Page::Space`）：双屏 3D 厚水晶舞台（拖动排布、点击改名、尺寸比例步进器、体积翡翠光缝）+ 底部 4 枚凹凸 3D 快捷共享磁贴；
//!   2. 共享（`Page::Share`）：2×2 3D 水晶卡片收齐鼠标（开关+速度水滴滑杆）、键盘（开关+跟随鼠标）、声音（开关+1/2/两台分段+音量水滴滑杆）、剪贴板（开关+文件+复制提示）；
//!   3. 连接（`Page::Conn`）：双机加密光学连桥 + 对方 IP / 配对密钥（复制/换新+R20 3D 确认浮层）/ 本机 IP（复制）；
//!   4. 通用（`Page::General`）：开机自启 + 暂停热键 3D 键帽（点按录键）+ `kmlink` 版本与一键更新卡片。
//!
//! 调试环境变量：
//!   - `KMLINK_THEME=dark|light` 强制深浅色；
//!   - `KMLINK_PAGE=space|share|conn|general`（兼容旧名 `mouse|kbd|audio|clip`）指定打开页；
//!   - `KMLINK_UI=hover|edit|drag|offhover|popover|hotkey|hotkey-bad` 直接呈现交互态；
//!   - `KMLINK_UPD=状态[:参数]` 模拟更新状态；
//!   - `KMLINK_DEMO=1` 强制在线示例态（离线截屏验证用）。

use crate::config::{self, Config};
use crate::geom::{Desk, Layout, Rect, Side};
use crate::glass::{self, BoxSpec, Canvas, SeamSide, Tier};
use crate::sys;
use crate::ui::{self, Font, Painter, Rgba, Seg, Surface, hex, hexa};
use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::{
    CloseHandle, E_ACCESSDENIED, GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, EnumDisplayMonitors, GetMonitorInfoW, HBRUSH,
    HDC, HMONITOR, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, PAINTSTRUCT, ScreenToClient, SetBkColor,
    SetTextColor,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_ESCAPE, VK_RETURN,
    VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateIconIndirect, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, FindWindowW,
    GetClientRect, GetForegroundWindow, GetMessageW, GetWindowTextLengthW, GetWindowTextW, HICON, HMENU, ICONINFO, IDC_ARROW,
    IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IsIconic, KillTimer, LoadCursorW, MSG, MoveWindow, PostMessageW, PostQuitMessage, RegisterClassExW,
    SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, WA_INACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE,
    WM_CAPTURECHANGED, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SETFONT, WM_SETICON, WM_SETTINGCHANGE, WM_SIZE,
    WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
};
use windows::core::{BOOL, PCWSTR, s, w};

// ---------------------------------------------------------------------------
// 纯逻辑（可单测）
// ---------------------------------------------------------------------------

const SCALE_MIN: f64 = 0.25;
const SCALE_MAX: f64 = 4.0;
const SCALE_STEP: f64 = 0.05;
const NAME_MAX: usize = 16;

fn clamp_offset(me: Rect, side: Side, pw: f64, ph: f64, offset: i32) -> i32 {
    let (mlen, plen) = if side.horizontal() { (me.h(), ph) } else { (me.w(), pw) };
    let hi = mlen - 1;
    let lo = (-plen).floor() as i32 + 1;
    if lo > hi { hi } else { offset.clamp(lo, hi) }
}

fn snap(me: Rect, pw: f64, ph: f64, l: f64, t: f64) -> (Side, i32) {
    let cx = l + pw / 2.0;
    let cy = t + ph / 2.0;
    let mcx = (me.l as f64 + me.r as f64) / 2.0;
    let mcy = (me.t as f64 + me.b as f64) / 2.0;
    let nx = (cx - mcx) / ((me.w() as f64 + pw) / 2.0).max(1.0);
    let ny = (cy - mcy) / ((me.h() as f64 + ph) / 2.0).max(1.0);
    let (side, raw) = if nx.abs() >= ny.abs() {
        (if nx >= 0.0 { Side::Right } else { Side::Left }, t - me.t as f64)
    } else {
        (if ny >= 0.0 { Side::Bottom } else { Side::Top }, l - me.l as f64)
    };
    (side, clamp_offset(me, side, pw, ph, raw.round() as i32))
}

fn sanitize_scale(s: f64) -> f64 {
    if s.is_finite() && s > 0.01 { s.clamp(SCALE_MIN, SCALE_MAX) } else { 1.0 }
}

fn step_scale(s: f64, steps: i32) -> f64 {
    let n = (sanitize_scale(s) / SCALE_STEP).round() as i32 + steps;
    let v = (n as f64 * SCALE_STEP).clamp(SCALE_MIN, SCALE_MAX);
    (v * 100.0).round() / 100.0
}

fn layout_changed(old: &Layout, now: &Layout) -> bool {
    old.side != now.side || old.offset != now.offset || (old.scale - now.scale).abs() > 1e-9
}

fn apply_layout(c: &mut Config, now: &Layout) {
    if layout_changed(&c.layout.layout, now) {
        c.layout.layout = *now;
        c.layout.rev = config::next_rev(c.layout.rev);
    }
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
    let label_ok = |l: &str| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if host.is_empty() || host.len() > 253 || host.bytes().all(|b| b.is_ascii_digit() || b == b'.') || !host.split('.').all(label_ok) {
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

fn status_text(l: &Layout) -> String {
    let o = l.offset;
    let mv = if o == 0 {
        "对齐".to_string()
    } else {
        let dir = match (l.side.horizontal(), o > 0) {
            (true, true) => "下移",
            (true, false) => "上移",
            (false, true) => "右移",
            (false, false) => "左移",
        };
        format!("{dir} {} 像素", o.unsigned_abs())
    };
    format!("在本机{} · {mv}", l.side.label_zh())
}

fn clean_name(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > NAME_MAX || t.chars().any(char::is_control) { None } else { Some(t.to_string()) }
}

fn edit_unchanged(f: Field, text: &str, orig: &str) -> bool {
    let key = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    match f {
        Field::Ip => text.trim() == orig.trim(),
        Field::Key => key(text) == key(orig),
        Field::LocalName | Field::PeerName => match (clean_name(text), clean_name(orig)) {
            (Some(a), Some(b)) => a == b,
            _ => text.trim() == orig.trim(),
        },
    }
}

fn short_key(k: &str) -> String {
    let c: Vec<char> = k.chars().collect();
    if c.len() <= 17 { k.to_string() } else { format!("{}…{}", c[..8].iter().collect::<String>(), c[c.len() - 7..].iter().collect::<String>()) }
}

fn usable_lan_ip(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_loopback() || ip.is_unspecified() || ip.is_broadcast() || ip.is_link_local() || ip.is_multicast() || (o[0] == 198 && (o[1] & 0xFE) == 18))
}

fn res_text(r: &Rect, dpi: Option<u32>) -> String {
    match dpi {
        Some(d) if d > 0 => format!("{}×{} · {}%", r.w(), r.h(), (d * 100 + 48) / 96),
        _ => format!("{}×{}", r.w(), r.h()),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Mon {
    r: Rect,
    dpi: Option<u32>,
    primary: bool,
}

fn fix_primary(ms: &mut [Mon]) {
    if ms.iter().filter(|m| m.primary).count() == 1 {
        return;
    }
    let i = ms.iter().position(|m| m.r.l == 0 && m.r.t == 0).unwrap_or(0);
    for (j, m) in ms.iter_mut().enumerate() {
        m.primary = i == j;
    }
}

fn parse_peer(s: &str) -> Option<(String, Vec<Mon>)> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let name = v.get("name")?.as_str()?.to_string();
    let rects: Vec<Rect> = serde_json::from_value(v.get("monitors")?.clone()).ok()?;
    let dpis: Vec<u32> = v.get("dpis").and_then(|d| serde_json::from_value(d.clone()).ok()).unwrap_or_default();
    let mut ms: Vec<Mon> = rects
        .into_iter()
        .enumerate()
        .filter(|(_, r)| r.w() > 0 && r.h() > 0)
        .map(|(i, r)| Mon { r, dpi: dpis.get(i).copied().filter(|d| *d > 0), primary: false })
        .collect();
    if ms.is_empty() {
        return None;
    }
    fix_primary(&mut ms);
    Some((name, ms))
}

fn parse_status(s: &str) -> Option<(u32, bool, String)> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let pid = v.get("pid")?.as_u64()? as u32;
    let connected = v.get("connected").and_then(|c| c.as_bool()).unwrap_or(false);
    let name = v.get("peer_name").and_then(|n| n.as_str()).unwrap_or("").trim().to_string();
    Some((pid, connected, name))
}

fn contact_segments(mine: &[Rect], peer: &[(f64, f64, f64, f64)], pb: (f64, f64, f64, f64), side: Side) -> (f64, Vec<(f64, f64)>) {
    let me = Desk::new(mine.to_vec()).bounds();
    let near = |a: f64, b: f64| (a - b).abs() < 0.5;
    let (line, mi, pi): (f64, Vec<(f64, f64)>, Vec<(f64, f64)>) = match side {
        Side::Left => (
            me.l as f64,
            mine.iter().filter(|m| m.l == me.l).map(|m| (m.t as f64, m.b as f64)).collect(),
            peer.iter().filter(|p| near(p.2, pb.2)).map(|p| (p.1, p.3)).collect(),
        ),
        Side::Right => (
            me.r as f64,
            mine.iter().filter(|m| m.r == me.r).map(|m| (m.t as f64, m.b as f64)).collect(),
            peer.iter().filter(|p| near(p.0, pb.0)).map(|p| (p.1, p.3)).collect(),
        ),
        Side::Top => (
            me.t as f64,
            mine.iter().filter(|m| m.t == me.t).map(|m| (m.l as f64, m.r as f64)).collect(),
            peer.iter().filter(|p| near(p.3, pb.3)).map(|p| (p.0, p.2)).collect(),
        ),
        Side::Bottom => (
            me.b as f64,
            mine.iter().filter(|m| m.b == me.b).map(|m| (m.l as f64, m.r as f64)).collect(),
            peer.iter().filter(|p| near(p.1, pb.1)).map(|p| (p.0, p.2)).collect(),
        ),
    };
    let mut out = Vec::new();
    for a in &mi {
        for b in &pi {
            let (lo, hi) = (a.0.max(b.0), a.1.min(b.1));
            if hi > lo {
                out.push((lo, hi));
            }
        }
    }
    (line, out)
}

// ---------------------------------------------------------------------------
// 配色与独立窗口底板背景（非 Liquid Glass，方便后续自由替换为自定义背景）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Theme {
    dark: bool,
    /// 窗口底板纯色（顶/底微渐变，非 Liquid Glass）
    bg_top: [f32; 3],
    bg_bot: [f32; 3],
    /// EDIT 输入框不透明底色（贴合内凹玻璃槽）
    edit_bg: Rgba,
    edit_name_bg: Rgba,
    fg: Rgba,
    fg2: Rgba,
    fg3: Rgba,
    hair: Rgba,
    hov: Rgba,
    emerald: Rgba,
    emerald_rgb: [f32; 3],
    amber: Rgba,
    amber_rgb: [f32; 3],
    red: Rgba,
    offline: Rgba,
    seg_on_fg: Rgba,
}

const LIGHT: Theme = Theme {
    dark: false,
    bg_top: [0.918, 0.929, 0.948], // #EAEFF2
    bg_bot: [0.953, 0.961, 0.976], // #F3F5F9
    edit_bg: hex(0xE8ECF2),
    edit_name_bg: hex(0xF3F6FA),
    fg: hex(0x0B0D12),
    fg2: hex(0x28303E),
    fg3: hex(0x525D70),
    hair: hexa(0x0B0D12, 0.08),
    hov: hexa(0x0B0D12, 0.045),
    emerald: hex(0x059669),
    emerald_rgb: [0.06, 0.76, 0.45],
    amber: hex(0xD97706),
    amber_rgb: [0.92, 0.56, 0.08],
    red: hex(0xDC2626),
    offline: hexa(0x364052, 0.45),
    seg_on_fg: hex(0xF8FAFC),
};

const DARK: Theme = Theme {
    dark: true,
    bg_top: [0.055, 0.066, 0.090], // #0E1117
    bg_bot: [0.078, 0.092, 0.124], // #141720
    edit_bg: hex(0x161B25),
    edit_name_bg: hex(0x1D2330),
    fg: hex(0xF7F9FC),
    fg2: hex(0xCFD8E8),
    fg3: hex(0x8D9BB2),
    hair: hexa(0xFFFFFF, 0.09),
    hov: hexa(0xFFFFFF, 0.06),
    emerald: hex(0x34D399),
    emerald_rgb: [0.16, 0.92, 0.58],
    amber: hex(0xFBBF24),
    amber_rgb: [0.98, 0.72, 0.18],
    red: hex(0xF87171),
    offline: hexa(0x9BA9C2, 0.42),
    seg_on_fg: hex(0x090C12),
};

/// 窗口底板背景（**非 Liquid Glass**，独立抽离方便后续按安排替换为自定义壁纸/纹理/动态背景）。
/// 窗口内所有 3D 液态玻璃组件会自动物理折射此画布。
fn render_window_bg(c: &mut Canvas, th: &Theme) {
    let h = c.h.max(1) as f32;
    let [r0, g0, b0] = th.bg_top;
    let [r1, g1, b1] = th.bg_bot;
    for y in 0..c.h {
        let t = y as f32 / h;
        let row = [r0 + (r1 - r0) * t, g0 + (g1 - g0) * t, b0 + (b1 - b0) * t];
        c.rgb[y * c.w..(y + 1) * c.w].fill(row);
    }
}

fn system_dark() -> bool {
    if let Ok(v) = std::env::var("KMLINK_THEME") {
        if v.eq_ignore_ascii_case("dark") {
            return true;
        }
        if v.eq_ignore_ascii_case("light") {
            return false;
        }
    }
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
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

// ---------------------------------------------------------------------------
// 方案 A 布局常量（760 × 500 逻辑像素）
// ---------------------------------------------------------------------------

const CLIENT_W: f32 = 760.0;
const CLIENT_H: f32 = 500.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Space,
    Share,
    Conn,
    General,
}

const PAGES: [Page; 4] = [Page::Space, Page::Share, Page::Conn, Page::General];

impl Page {
    fn title(self) -> &'static str {
        match self {
            Page::Space => "空间",
            Page::Share => "共享",
            Page::Conn => "连接",
            Page::General => "通用",
        }
    }
    fn icon(self) -> Icon {
        match self {
            Page::Space => Icon::Space,
            Page::Share => Icon::Share,
            Page::Conn => Icon::Link,
            Page::General => Icon::Gear,
        }
    }
    fn nav_top(self) -> f32 {
        match self {
            Page::Space => 68.0,
            Page::Share => 122.0,
            Page::Conn => 176.0,
            Page::General => 230.0,
        }
    }
    fn from_env(s: &str) -> Option<Page> {
        match s.to_ascii_lowercase().as_str() {
            "space" | "mouse" => Some(Page::Space),
            "share" | "kbd" | "audio" | "clip" => Some(Page::Share),
            "conn" => Some(Page::Conn),
            "general" => Some(Page::General),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sw {
    Mouse,
    Kbd,
    Audio,
    Clip,
    Follow,
    Notify,
    Files,
    Autostart,
}

const SW_N: usize = 8;

/// 逻辑像素矩形。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    const fn new(x: f32, y: f32, w: f32, h: f32) -> R {
        R { x, y, w, h }
    }
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
}

// 52px 悬浮 3D 水晶左轨
const SIDEBAR: R = R::new(12.0, 12.0, 52.0, 476.0);
fn nav_rect(p: Page) -> R {
    R::new(17.0, p.nav_top(), 42.0, 46.0)
}

// 顶栏（x = 80..746, y = 12..44）
const CX: f32 = 80.0;
const CW: f32 = 666.0;
const WIN_CLOSE: R = R::new(718.0, 14.0, 28.0, 28.0);
const WIN_MIN: R = R::new(684.0, 14.0, 28.0, 28.0);

fn pause_rect(w: f32) -> R {
    R::new(WIN_MIN.x - 10.0 - w, 14.0, w, 28.0)
}

// 1) 空间页：双屏 3D 舞台 + 4 枚凹凸快捷共享磁贴
const STAGE: R = R::new(CX, 56.0, CW, 324.0);
const AREA: R = R::new(CX + 24.0, 96.0, CW - 48.0, 232.0);
const GAP: f32 = 4.0;
const STEPPER: R = R::new(CX + CW - 18.0 - 94.0, 342.0, 94.0, 26.0);
const MINUS: R = R::new(STEPPER.x + 4.0, STEPPER.y + 2.0, 22.0, 22.0);
const PLUS: R = R::new(STEPPER.x + STEPPER.w - 26.0, STEPPER.y + 2.0, 22.0, 22.0);

const TILE_Y: f32 = 392.0;
const TILE_H: f32 = 94.0;
const TILE_GAP: f32 = 12.0;
const TILE_W: f32 = (CW - TILE_GAP * 3.0) / 4.0;

fn quick_tile(k: usize) -> R {
    R::new(CX + (TILE_W + TILE_GAP) * k as f32, TILE_Y, TILE_W, TILE_H)
}

// 2) 共享页：2×2 3D 水晶卡片
const SHARE_GAP: f32 = 14.0;
const SHARE_W: f32 = (CW - SHARE_GAP) / 2.0; // 326
const SHARE_H: f32 = 208.0;
const SHARE_CARDS: [R; 4] = [
    R::new(CX, 56.0, SHARE_W, SHARE_H),
    R::new(CX + SHARE_W + SHARE_GAP, 56.0, SHARE_W, SHARE_H),
    R::new(CX, 56.0 + SHARE_H + SHARE_GAP, SHARE_W, SHARE_H),
    R::new(CX + SHARE_W + SHARE_GAP, 56.0 + SHARE_H + SHARE_GAP, SHARE_W, SHARE_H),
];

const SW_W: f32 = 44.0;
const SW_H: f32 = 24.0;

fn card_master_sw(card: R) -> R {
    R::new(card.x + card.w - 18.0 - SW_W, card.y + 22.0, SW_W, SW_H)
}

// 鼠标速度滑杆（位于 SHARE_CARDS[0] 内）
const SPEED_TRACK: R = R::new(SHARE_CARDS[0].x + 18.0, SHARE_CARDS[0].y + 150.0, SHARE_W - 86.0, 6.0);
// 声音音量滑杆（位于 SHARE_CARDS[2] 内）
const VOL_TRACK: R = R::new(SHARE_CARDS[2].x + 18.0, SHARE_CARDS[2].y + 178.0, SHARE_W - 86.0, 6.0);
// 声音分段控件（位于 SHARE_CARDS[2] 内）
const AUDIO_SEG: R = R::new(SHARE_CARDS[2].x + SHARE_W - 18.0 - 142.0, SHARE_CARDS[2].y + 92.0, 142.0, 28.0);
const AUDIO_SEG_W: f32 = (AUDIO_SEG.w - 4.0) / 3.0;
const AUDIO_LABELS: [&str; 3] = ["1", "2", "两台"];
const AUDIO_HINTS: [&str; 3] = ["全在 1 号放", "全在 2 号放", "两台都放"];

const SPEED_MIN: f64 = 0.5;
const SPEED_MAX: f64 = 2.0;

fn slider_hit_rect(tr: R) -> R {
    R::new(tr.x - 10.0, tr.y - 14.0, tr.w + 20.0, tr.h + 28.0)
}

fn slider_frac_of(tr: R, x: f32) -> f32 {
    ((x - tr.x) / tr.w).clamp(0.0, 1.0)
}

fn speed_frac(s: f64) -> f32 {
    ((s.clamp(SPEED_MIN, SPEED_MAX) - SPEED_MIN) / (SPEED_MAX - SPEED_MIN)) as f32
}

fn speed_at(frac: f32) -> f64 {
    let v = SPEED_MIN + (SPEED_MAX - SPEED_MIN) * frac as f64;
    ((v * 10.0).round() / 10.0).clamp(SPEED_MIN, SPEED_MAX)
}

fn volume_at(frac: f32) -> f32 {
    ((frac * 20.0).round() / 20.0).clamp(0.0, 1.0)
}

fn audio_seg_index(c: &Config) -> usize {
    let m = if c.audio.mode == config::AudioMode::Off { c.audio.on_mode() } else { c.audio.mode };
    config::audio_mode_slot(m, c.me_one()).max(1) - 1
}

fn audio_hit(x: f32) -> usize {
    (((x - AUDIO_SEG.x - 2.0) / AUDIO_SEG_W).floor().max(0.0) as usize).min(2)
}

fn audio_seg(k: usize) -> R {
    R::new(AUDIO_SEG.x + 2.0 + AUDIO_SEG_W * k as f32, AUDIO_SEG.y + 2.0, AUDIO_SEG_W, AUDIO_SEG.h - 4.0)
}

fn share_row_sw(card: R, row_cy: f32) -> R {
    R::new(card.x + card.w - 18.0 - SW_W, row_cy - SW_H / 2.0, SW_W, SW_H)
}

const FOLLOW_ROW_CY: f32 = SHARE_CARDS[1].y + 118.0;
const FILES_ROW_CY: f32 = SHARE_CARDS[3].y + 104.0;
const NOTIFY_ROW_CY: f32 = SHARE_CARDS[3].y + 162.0;

// 3) 连接页：双机连桥卡 + 配对三行卡
const CONN_STRIP: R = R::new(CX, 56.0, CW, 148.0);
const CONN_CARD: R = R::new(CX, 218.0, CW, 184.0);
const CONN_ROW_H: f32 = 56.0;
const CONN_ROW0: f32 = CONN_CARD.y + 8.0;
const CTL_R: f32 = CX + CW - 20.0;

const IP_BOX: R = R::new(CTL_R - 204.0, CONN_ROW0 + 12.0, 204.0, 32.0);
const KEY_BOX: R = R::new(CTL_R - 246.0, CONN_ROW0 + CONN_ROW_H + 12.0, 170.0, 32.0);
const COPY_KEY: R = R::new(CTL_R - 70.0, CONN_ROW0 + CONN_ROW_H + 12.0, 32.0, 32.0);
const NEW_KEY: R = R::new(CTL_R - 32.0, CONN_ROW0 + CONN_ROW_H + 12.0, 32.0, 32.0);
const COPY_IP: R = R::new(CTL_R - 60.0, CONN_ROW0 + CONN_ROW_H * 2.0 + 13.0, 60.0, 30.0);

const POP: R = R::new(CTL_R - 252.0, KEY_BOX.y - 10.0 - 86.0, 252.0, 86.0);
const POP_OK: R = R::new(POP.x + POP.w - 14.0 - 60.0, POP.y + 46.0, 60.0, 28.0);
const POP_CANCEL: R = R::new(POP_OK.x - 8.0 - 60.0, POP.y + 46.0, 60.0, 28.0);

// 4) 通用页：系统两行卡 + 版本更新卡
const GEN_CARD: R = R::new(CX, 56.0, CW, 128.0);
const GEN_ROW0: f32 = GEN_CARD.y + 8.0;
const GEN_ROW_H: f32 = 56.0;
const VER_CARD: R = R::new(CX, 198.0, CW, 94.0);
const FOOT_CY: f32 = VER_CARD.y + VER_CARD.h / 2.0;

// ---------------------------------------------------------------------------
// 状态
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hot {
    None,
    WinMin,
    WinClose,
    Peer,
    NameLocal,
    NamePeer,
    NamePeerOff,
    Minus,
    Plus,
    Ip,
    Key,
    CopyKey,
    NewKey,
    CopyIp,
    Switch(Sw),
    Nav(Page),
    Audio(usize),
    Speed,
    Volume,
    Pause,
    Hotkey,
    PopCancel,
    PopOk,
    Pop,
    Upd,
}

#[derive(Clone, Debug, PartialEq)]
enum UpdView {
    None,
    Idle,
    Checking,
    Latest,
    Avail(String),
    AvailSolo(String),
    Down(u8),
    Restarting,
    Failed(String),
    Done(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Ip,
    Key,
    LocalName,
    PeerName,
}

impl Field {
    fn slot(self) -> usize {
        match self {
            Field::Ip => 0,
            Field::Key => 1,
            Field::LocalName | Field::PeerName => 2,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct View {
    k: f64,
    ox: f64,
    oy: f64,
}

impl View {
    fn lerp(&self, o: &View, t: f64) -> View {
        View { k: self.k + (o.k - self.k) * t, ox: self.ox + (o.ox - self.ox) * t, oy: self.oy + (o.oy - self.oy) * t }
    }
}

struct Drag {
    m0: (f32, f32),
    p0: (f64, f64),
    pos: (f64, f64),
    view: View,
    active: bool,
}

struct DropAnim {
    from: (f64, f64),
    view0: View,
    t0: Instant,
}

const DROP_MS: f32 = 240.0;
const SWITCH_MS: f32 = 180.0;
const FLASH_MS: f32 = 1200.0;
const FADE_MS: f32 = 300.0;
const TIMER_POLL: usize = 1;
const TIMER_ANIM: usize = 2;

struct Fonts {
    brand: Font,
    title: Font,
    card: Font,
    nav: Font,
    name: Font,
    res: Font,
    tag: Font,
    small: Font,
    stat: Font,
    stat_b: Font,
    step: Font,
    label: Font,
    hint: Font,
    input: Font,
    mono: Font,
    btn: Font,
    btn_b: Font,
}

fn uf(px: f32, weight: i32, s: f32) -> Font {
    Font::ui_smooth(px, weight, s)
}

impl Fonts {
    fn new(s: f32) -> Fonts {
        Fonts {
            brand: uf(16.0, 700, s),
            title: uf(14.5, 600, s),
            card: uf(13.5, 700, s),
            nav: uf(10.0, 600, s),
            name: uf(13.5, 700, s),
            res: Font::mono_smooth(10.5, 500, s),
            tag: uf(10.0, 600, s),
            small: uf(11.0, 500, s),
            stat: uf(11.5, 400, s),
            stat_b: uf(12.0, 700, s),
            step: Font::mono_smooth(11.5, 600, s),
            label: uf(12.5, 600, s),
            hint: uf(11.0, 400, s),
            input: Font::new(&["Cascadia Mono", "Consolas", "Segoe UI"], 12.0, 400, s),
            mono: Font::mono_smooth(11.5, 500, s),
            btn: uf(11.5, 600, s),
            btn_b: uf(11.5, 700, s),
        }
    }
}

struct App {
    hwnd: HWND,
    s: f32,
    th: Theme,
    fonts: Fonts,
    surf: Option<Surface>,
    /// 缓存的非 Liquid Glass 底板画布（随尺寸/主题更新）
    bg_cache: Option<(usize, usize, bool, Canvas)>,
    mdc: HDC,
    edits: [HWND; 3],
    edit_pos: [Option<(i32, i32, i32, i32)>; 3],
    brush_fill: HBRUSH,
    brush_name: HBRUSH,
    cfg: Config,
    cfg_mtime: Option<SystemTime>,
    mine: Vec<Mon>,
    peer: Vec<Mon>,
    peer_file_name: String,
    peer_known: bool,
    connected: bool,
    status_name: String,
    rename_pending: Option<(String, Instant)>,
    layout: Layout,
    drag: Option<Drag>,
    drop: Option<DropAnim>,
    hover: Hot,
    press: Hot,
    tracking: bool,
    edit: Option<Field>,
    edit_text: String,
    edit_orig: String,
    active: bool,
    draft_ip: Option<String>,
    draft_key: Option<String>,
    err_ip: Option<&'static str>,
    err_key: Option<&'static str>,
    err_name: bool,
    sw: [bool; SW_N],
    sw_t: [Option<Instant>; SW_N],
    page: Page,
    page_from: f32,
    page_t: Option<Instant>,
    slide: Option<Hot>,
    paused: bool,
    pause_click: Option<(bool, Instant)>,
    hk_capture: bool,
    hk_bad: Option<Instant>,
    audio: usize,
    audio_from: f32,
    audio_t: Option<Instant>,
    flash: Option<(Field, Instant)>,
    copied: Option<(Hot, Instant)>,
    popover: bool,
    ips: Vec<String>,
    frozen: bool,
    upd: config::StatusFile,
    daemon: bool,
    upd_click: Option<Instant>,
    spin0: Instant,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| {
        let mut g = a.try_borrow_mut().ok()?;
        g.as_mut().map(f)
    })
}

fn ms_since(t: Instant) -> f32 {
    t.elapsed().as_secs_f32() * 1000.0
}

impl App {
    fn mine_desk(&self) -> Desk {
        Desk::new(self.mine.iter().map(|m| m.r).collect())
    }
    fn peer_desk(&self) -> Desk {
        Desk::new(self.peer.iter().map(|m| m.r).collect())
    }
    fn local_name(&self) -> String {
        let n = self.cfg.name.trim();
        if n.is_empty() { std::env::var("COMPUTERNAME").unwrap_or_else(|_| "本机".into()) } else { n.to_string() }
    }
    fn peer_name(&self) -> String {
        if let Some((n, _)) = &self.rename_pending {
            return n.clone();
        }
        if self.connected && !self.status_name.is_empty() {
            return self.status_name.clone();
        }
        if self.peer_known && !self.peer_file_name.trim().is_empty() {
            return self.peer_file_name.trim().to_string();
        }
        "对方".to_string()
    }
    fn peer_wh(&self) -> (f64, f64) {
        let pb = self.peer_desk().bounds();
        let s = sanitize_scale(self.layout.scale);
        (pb.w() as f64 * s, pb.h() as f64 * s)
    }
    fn layout_pos(&self, l: &Layout) -> (f64, f64) {
        let (x, y, _, _) = l.peer_rect_in_mine(&self.mine_desk(), &self.peer_desk());
        (x, y)
    }
    fn projected(&self) -> Layout {
        match &self.drag {
            Some(d) if d.active => {
                let (pw, ph) = self.peer_wh();
                let (side, offset) = snap(self.mine_desk().bounds(), pw, ph, d.pos.0, d.pos.1);
                Layout { side, offset, scale: self.layout.scale }
            }
            _ => self.layout,
        }
    }
    fn fit_view(&self, pos: (f64, f64)) -> View {
        let me = self.mine_desk().bounds();
        let (pw, ph) = self.peer_wh();
        let ul = (me.l as f64).min(pos.0);
        let ut = (me.t as f64).min(pos.1);
        let ur = (me.r as f64).max(pos.0 + pw);
        let ub = (me.b as f64).max(pos.1 + ph);
        let (aw, ah) = (AREA.w as f64, AREA.h as f64);
        let (uw, uh) = ((ur - ul).max(1.0), (ub - ut).max(1.0));
        let k = (aw / uw).min(ah / uh);
        View { k, ox: AREA.x as f64 + (aw - uw * k) / 2.0 - ul * k, oy: AREA.y as f64 + (ah - uh * k) / 2.0 - ut * k }
    }
    fn audio_pos(&self) -> f32 {
        let to = self.audio as f32;
        match self.audio_t {
            Some(t0) => {
                let p = (ms_since(t0) / SWITCH_MS).min(1.0);
                let e = ui::cubic_bezier(0.25, 0.1, 0.25, 1.0, p);
                self.audio_from + (to - self.audio_from) * e
            }
            None => to,
        }
    }
    fn set_audio(&mut self, k: usize) {
        if k != self.audio {
            self.audio_from = self.audio_pos();
            self.audio = k;
            self.audio_t = Some(Instant::now());
        }
    }
    fn drop_t(&self) -> Option<f32> {
        self.drop.as_ref().map(|d| ui::cubic_bezier(0.2, 0.8, 0.2, 1.0, ms_since(d.t0) / DROP_MS))
    }
    fn nav_y(&self) -> f32 {
        let to = self.page.nav_top();
        match self.page_t {
            Some(t0) => {
                let e = ui::cubic_bezier(0.2, 0.8, 0.2, 1.0, (ms_since(t0) / DROP_MS).min(1.0));
                self.page_from + (to - self.page_from) * e
            }
            None => to,
        }
    }
    fn go_page(&mut self, p: Page) {
        if p != self.page {
            self.page_from = self.nav_y();
            self.page = p;
            self.page_t = Some(Instant::now());
            self.popover = false;
            self.hk_capture = false;
        }
    }
    fn is_on(&self, s: Sw) -> bool {
        self.sw[s as usize]
    }
    fn set_sw(&mut self, s: Sw, v: bool) {
        let i = s as usize;
        if self.sw[i] != v {
            self.sw[i] = v;
            self.sw_t[i] = Some(Instant::now());
        }
    }
    fn sw_from(c: &Config, autostart: bool) -> [bool; SW_N] {
        [
            c.share.mouse,
            c.share.keyboard,
            c.audio.mode != config::AudioMode::Off,
            c.clipboard.enabled,
            c.input.kbd_follow,
            c.clipboard.notify,
            c.clipboard.files,
            autostart,
        ]
    }
    fn paused_now(&self) -> bool {
        match self.pause_click {
            Some((v, t)) if t.elapsed() < Duration::from_secs(3) => v,
            _ => self.paused,
        }
    }
    fn switch_t(&self, s: Sw) -> f32 {
        let i = s as usize;
        let target = if self.sw[i] { 1.0 } else { 0.0 };
        match self.sw_t[i] {
            Some(t0) => {
                let p = (ms_since(t0) / SWITCH_MS).min(1.0);
                let e = ui::cubic_bezier(0.25, 0.1, 0.25, 1.0, p);
                if self.sw[i] { e } else { 1.0 - e }
            }
            None => target,
        }
    }
    fn flash_alpha(&self, f: Field) -> f32 {
        match self.flash {
            Some((g, t0)) if g == f => {
                let ms = ms_since(t0);
                if ms < FLASH_MS { 1.0 } else { (1.0 - (ms - FLASH_MS) / FADE_MS).max(0.0) }
            }
            _ => 0.0,
        }
    }
    fn copied_now(&self, h: Hot) -> bool {
        matches!(self.copied, Some((g, t0)) if g == h && ms_since(t0) < FLASH_MS)
    }
    fn animating(&self) -> bool {
        self.drop.is_some()
            || self.sw_t.iter().flatten().any(|t| ms_since(*t) < SWITCH_MS + 20.0)
            || self.audio_t.is_some_and(|t| ms_since(t) < SWITCH_MS + 20.0)
            || self.page_t.is_some_and(|t| ms_since(t) < DROP_MS + 20.0)
            || self.hk_bad.is_some_and(|t| ms_since(t) < FLASH_MS + 20.0)
            || self.flash.is_some_and(|(_, t)| ms_since(t) < FLASH_MS + FADE_MS + 20.0)
            || self.copied.is_some_and(|(_, t)| ms_since(t) < FLASH_MS + 20.0)
            || matches!(self.upd_view(), UpdView::Checking | UpdView::Restarting)
    }
    fn upd_view(&self) -> UpdView {
        if !self.daemon {
            return UpdView::None;
        }
        let u = &self.upd;
        match u.upd.as_str() {
            "checking" => UpdView::Checking,
            "latest" => UpdView::Latest,
            "avail" if self.connected && !u.peer_upd => UpdView::AvailSolo(u.upd_ver.clone()),
            "avail" => UpdView::Avail(u.upd_ver.clone()),
            "down" => UpdView::Down(u.upd_pct),
            "restart" => UpdView::Restarting,
            "fail" => UpdView::Failed(u.upd_err.clone()),
            "done" => UpdView::Done(u.upd_ver.clone()),
            _ if self.upd_click.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) => UpdView::Checking,
            _ => UpdView::Idle,
        }
    }
    fn upd_button(&self) -> Option<(R, &'static str, bool)> {
        let (t, primary) = match self.upd_view() {
            UpdView::Idle => ("检查更新", false),
            UpdView::Avail(_) => ("更新两台", true),
            UpdView::AvailSolo(_) => ("更新本机", true),
            UpdView::Failed(_) => ("重试", false),
            _ => return None,
        };
        let f = if primary { &self.fonts.btn_b } else { &self.fonts.btn };
        let w = (self.measure(f, t) + 30.0).max(78.0);
        Some((R::new(CTL_R - w, FOOT_CY - 15.0, w, 30.0), t, primary))
    }
    fn pause_w(&self) -> f32 {
        let t = if self.paused_now() { "继续" } else { "暂停" };
        12.0 + 11.0 + 5.0 + self.measure(&self.fonts.btn_b, t) + 14.0
    }
    fn measure(&self, f: &Font, t: &str) -> f32 {
        ui::text_w(self.mdc, f, self.s, t)
    }
    fn bg_canvas(&mut self, w: usize, h: usize) -> Canvas {
        let dark = self.th.dark;
        let hit = self.bg_cache.as_ref().is_some_and(|(cw, ch, cd, _)| *cw == w && *ch == h && *cd == dark);
        if !hit {
            let mut c = Canvas::new(w, h);
            render_window_bg(&mut c, &self.th);
            self.bg_cache = Some((w, h, dark, c));
        }
        self.bg_cache.as_ref().unwrap().3.clone()
    }
}

// ---------------------------------------------------------------------------
// 舞台场景计算
// ---------------------------------------------------------------------------

struct Scr {
    r: R,
    peer: bool,
    primary: bool,
    offline: bool,
    lift: f32,
    name: String,
    res: String,
    num: u8,
    name_r: R,
    name_hit: R,
    editing: bool,
    hovered: bool,
    check: Option<f32>,
}

struct Scene {
    scr: Vec<Scr>,
    edges: Vec<R>,
    edge_vertical: bool,
    ghost: Option<R>,
    name_local: Option<R>,
    name_peer: Option<R>,
    namebox: Option<R>,
    tip: Option<R>,
    layout_now: Layout,
}

fn adjacent(m: &Rect, all: &[Rect]) -> [bool; 4] {
    let mut e = [false; 4];
    for o in all {
        if o == m {
            continue;
        }
        let oy = o.t < m.b && o.b > m.t;
        let ox = o.l < m.r && o.r > m.l;
        e[0] |= o.r == m.l && oy;
        e[2] |= o.l == m.r && oy;
        e[1] |= o.b == m.t && ox;
        e[3] |= o.t == m.b && ox;
    }
    e
}

fn build_scr(a: &App, r: R, mon: &Mon, peer: bool, offline: bool, lift: f32) -> Scr {
    let field = if peer { Field::PeerName } else { Field::LocalName };
    let editing = mon.primary && a.edit == Some(field);
    let hovered = mon.primary && !editing && ((peer && a.hover == Hot::NamePeer) || (!peer && a.hover == Hot::NameLocal));
    let name = if peer { a.peer_name() } else { a.local_name() };
    let res = if editing {
        "回车保存 · Esc 取消".to_string()
    } else if peer && !a.peer_known {
        "—".to_string()
    } else {
        res_text(&mon.r, mon.dpi)
    };
    let num = if peer { if a.cfg.me_one() { 2 } else { 1 } } else if a.cfg.me_one() { 1 } else { 2 };
    let name_y = r.y + r.h - 40.0;
    let nw = if editing {
        (a.measure(&a.fonts.name, &a.edit_text).max(40.0) + 28.0).min((r.w - 24.0).max(56.0))
    } else {
        a.measure(&a.fonts.name, &name)
    };
    let x = r.x + 14.0;
    let name_r = if editing { R::new(x - 4.0, name_y - 13.0, nw, 24.0) } else { R::new(x, name_y - 10.0, nw, 20.0) };
    let name_hit = R::new(x - 6.0, name_y - 12.0, (nw + 24.0).min((r.w - 16.0).max(32.0)), 24.0);
    let fa = a.flash_alpha(field);
    Scr {
        r,
        peer,
        primary: mon.primary,
        offline,
        lift,
        name,
        res,
        num,
        name_r,
        name_hit,
        editing,
        hovered,
        check: (fa > 0.0).then_some(fa),
    }
}

fn scene(a: &App) -> Scene {
    let peer_desk = a.peer_desk();
    let pb = peer_desk.bounds();
    let sc = sanitize_scale(a.layout.scale);
    let lay_pos = a.layout_pos(&a.layout);
    let (view, pos, lift) = match (&a.drag, &a.drop) {
        (Some(d), _) if d.active => (d.view, d.pos, 1.0f32),
        (_, Some(dr)) => {
            let t = a.drop_t().unwrap_or(1.0) as f64;
            let v1 = a.fit_view(lay_pos);
            let pos = (dr.from.0 + (lay_pos.0 - dr.from.0) * t, dr.from.1 + (lay_pos.1 - dr.from.1) * t);
            (dr.view0.lerp(&v1, t), pos, 1.0 - t as f32)
        }
        _ => (a.fit_view(lay_pos), lay_pos, 0.0),
    };
    let dragging = a.drag.as_ref().is_some_and(|d| d.active);
    let lay_now = a.projected();
    let tx = |x: f64| (view.ox + x * view.k) as f32;
    let ty = |y: f64| (view.oy + y * view.k) as f32;
    let (gx, gy) = match lay_now.side {
        Side::Left => (GAP, 0.0),
        Side::Right => (-GAP, 0.0),
        Side::Top => (0.0, GAP),
        Side::Bottom => (0.0, -GAP),
    };
    let mut out = Scene {
        scr: Vec::new(),
        edges: Vec::new(),
        edge_vertical: lay_now.side.horizontal(),
        ghost: None,
        name_local: None,
        name_peer: None,
        namebox: None,
        tip: None,
        layout_now: lay_now,
    };

    let mine_rects: Vec<Rect> = a.mine.iter().map(|m| m.r).collect();
    for m in &a.mine {
        let adj = adjacent(&m.r, &mine_rects);
        let i = |b: bool| if b { 2.0 } else { 0.0 };
        let (x0, y0) = (tx(m.r.l as f64) + gx + i(adj[0]), ty(m.r.t as f64) + gy + i(adj[1]));
        let (x1, y1) = (tx(m.r.r as f64) + gx - i(adj[2]), ty(m.r.b as f64) + gy - i(adj[3]));
        let r = R::new(x0, y0, x1 - x0, y1 - y0);
        let s = build_scr(a, r, m, false, false, 0.0);
        if s.primary {
            out.name_local = Some(s.name_hit);
            if s.editing {
                out.namebox = Some(s.name_r);
            }
        }
        out.scr.push(s);
    }

    let offline = !a.connected;
    let peer_rects: Vec<Rect> = a.peer.iter().map(|m| m.r).collect();
    let place = |m: &Rect, p: (f64, f64)| {
        let l = p.0 + (m.l - pb.l) as f64 * sc;
        let t = p.1 + (m.t - pb.t) as f64 * sc;
        (l, t, l + m.w() as f64 * sc, t + m.h() as f64 * sc)
    };
    let (pgx, pgy) = if lift > 0.0 { (0.0, 0.0) } else { (-gx, -gy) };
    for m in &a.peer {
        let adj = adjacent(&m.r, &peer_rects);
        let i = |b: bool| if b { 2.0 } else { 0.0 };
        let (l, t, rr, b) = place(&m.r, pos);
        let (x0, y0) = (tx(l) + pgx + i(adj[0]), ty(t) + pgy + i(adj[1]));
        let (x1, y1) = (tx(rr) + pgx - i(adj[2]), ty(b) + pgy - i(adj[3]));
        let mut r = R::new(x0, y0, x1 - x0, y1 - y0);
        if lift > 0.0 {
            let k = 1.0 + 0.025 * lift;
            r = R::new(r.cx() - r.w * k / 2.0, r.cy() - r.h * k / 2.0, r.w * k, r.h * k);
        }
        let s = build_scr(a, r, m, true, offline, lift);
        if s.primary {
            out.name_peer = Some(s.name_hit);
            if s.editing {
                out.namebox = Some(s.name_r);
            }
            if a.hover == Hot::NamePeerOff && offline && !dragging {
                let tw = a.measure(&a.fonts.small, "连上后可改") + 18.0;
                out.tip = Some(R::new(s.name_r.x, s.name_r.y - 30.0, tw, 24.0));
            }
        }
        out.scr.push(s);
    }

    if dragging {
        let g = a.layout_pos(&lay_now);
        let (l, t) = (tx(g.0) - gx, ty(g.1) - gy);
        let (pw, ph) = a.peer_wh();
        out.ghost = Some(R::new(l, t, (pw * view.k) as f32, (ph * view.k) as f32));
    }

    let at = a.layout_pos(&lay_now);
    let placed: Vec<(f64, f64, f64, f64)> = a.peer.iter().map(|m| place(&m.r, at)).collect();
    let pbx = (at.0, at.1, at.0 + pb.w() as f64 * sc, at.1 + pb.h() as f64 * sc);
    let (line, segs) = contact_segments(&mine_rects, &placed, pbx, lay_now.side);
    for (lo, hi) in segs {
        let (a0, a1) = if lay_now.side.horizontal() { (ty(lo), ty(hi)) } else { (tx(lo), tx(hi)) };
        let inset = ((a1 - a0) * 0.20).min(6.0);
        let (a0, a1) = (a0 + inset, a1 - inset);
        if a1 - a0 < 2.0 {
            continue;
        }
        out.edges.push(if lay_now.side.horizontal() {
            R::new(tx(line) - 2.0, a0, 4.0, a1 - a0)
        } else {
            R::new(a0, ty(line) - 2.0, a1 - a0, 4.0)
        });
    }
    out
}

// ---------------------------------------------------------------------------
// 命中测试
// ---------------------------------------------------------------------------

fn hit(a: &App, sc: &Scene, x: f32, y: f32) -> Hot {
    if a.popover && a.page == Page::Conn {
        if POP_OK.contains(x, y) {
            return Hot::PopOk;
        }
        if POP_CANCEL.contains(x, y) {
            return Hot::PopCancel;
        }
        if POP.contains(x, y) {
            return Hot::Pop;
        }
    }
    if a.drag.is_some() || a.drop.is_some() || a.slide.is_some() {
        return Hot::None;
    }
    if WIN_CLOSE.contains(x, y) {
        return Hot::WinClose;
    }
    if WIN_MIN.contains(x, y) {
        return Hot::WinMin;
    }
    if a.daemon && pause_rect(a.pause_w()).contains(x, y) {
        return Hot::Pause;
    }
    if SIDEBAR.contains(x, y) {
        return PAGES.iter().find(|p| nav_rect(**p).contains(x, y)).map_or(Hot::None, |p| Hot::Nav(*p));
    }

    match a.page {
        Page::Space => {
            if MINUS.contains(x, y) {
                return Hot::Minus;
            }
            if PLUS.contains(x, y) {
                return Hot::Plus;
            }
            for (k, sw) in [Sw::Mouse, Sw::Kbd, Sw::Audio, Sw::Clip].into_iter().enumerate() {
                if quick_tile(k).contains(x, y) {
                    return Hot::Switch(sw);
                }
            }
            if !STAGE.contains(x, y) {
                return Hot::None;
            }
            if a.edit != Some(Field::LocalName)
                && let Some(r) = sc.name_local
                && r.contains(x, y)
            {
                return Hot::NameLocal;
            }
            if a.edit != Some(Field::PeerName)
                && let Some(r) = sc.name_peer
                && r.contains(x, y)
            {
                return if a.connected { Hot::NamePeer } else { Hot::NamePeerOff };
            }
            if sc.scr.iter().any(|s| s.peer && s.r.contains(x, y)) {
                return Hot::Peer;
            }
        }
        Page::Share => {
            for (k, sw) in [Sw::Mouse, Sw::Kbd, Sw::Audio, Sw::Clip].into_iter().enumerate() {
                let r = card_master_sw(SHARE_CARDS[k]);
                if R::new(r.x - 4.0, r.y - 4.0, r.w + 8.0, r.h + 8.0).contains(x, y) {
                    return Hot::Switch(sw);
                }
            }
            if slider_hit_rect(SPEED_TRACK).contains(x, y) {
                return Hot::Speed;
            }
            if a.cfg.share.mouse {
                let r = share_row_sw(SHARE_CARDS[1], FOLLOW_ROW_CY);
                if R::new(SHARE_CARDS[1].x + 12.0, FOLLOW_ROW_CY - 20.0, SHARE_W - 24.0, 40.0).contains(x, y)
                    || r.contains(x, y)
                {
                    return Hot::Switch(Sw::Follow);
                }
            }
            if AUDIO_SEG.contains(x, y) {
                return Hot::Audio(audio_hit(x));
            }
            if slider_hit_rect(VOL_TRACK).contains(x, y) {
                return Hot::Volume;
            }
            if R::new(SHARE_CARDS[3].x + 12.0, FILES_ROW_CY - 22.0, SHARE_W - 24.0, 44.0).contains(x, y) {
                return Hot::Switch(Sw::Files);
            }
            if R::new(SHARE_CARDS[3].x + 12.0, NOTIFY_ROW_CY - 22.0, SHARE_W - 24.0, 44.0).contains(x, y) {
                return Hot::Switch(Sw::Notify);
            }
        }
        Page::Conn => {
            if IP_BOX.contains(x, y) {
                return Hot::Ip;
            }
            if KEY_BOX.contains(x, y) {
                return Hot::Key;
            }
            if COPY_KEY.contains(x, y) {
                return Hot::CopyKey;
            }
            if NEW_KEY.contains(x, y) {
                return Hot::NewKey;
            }
            if !a.ips.is_empty() && COPY_IP.contains(x, y) {
                return Hot::CopyIp;
            }
        }
        Page::General => {
            if R::new(GEN_CARD.x + 14.0, GEN_ROW0, GEN_CARD.w - 28.0, GEN_ROW_H).contains(x, y) {
                return Hot::Switch(Sw::Autostart);
            }
            if hotkey_rect(a).contains(x, y) {
                return Hot::Hotkey;
            }
            if a.upd_button().is_some_and(|(r, ..)| r.contains(x, y)) {
                return Hot::Upd;
            }
        }
    }
    Hot::None
}

// ---------------------------------------------------------------------------
// 矢量图标（24 格，单色纤细线性）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    Brand,
    Space,
    Share,
    Copy,
    Refresh,
    Pencil,
    Check,
    Minus,
    Plus,
    Close,
    Link,
    Mouse,
    Keyboard,
    Speaker,
    Clipboard,
    Gear,
    Pause,
    Play,
    Power,
}

pub(crate) fn icon(p: &mut Painter, which: Icon, cx: f32, cy: f32, size: f32, sw: f32, c: Rgba) {
    use std::f32::consts::PI;
    let k = size / 24.0;
    let (x0, y0) = (cx - size / 2.0, cy - size / 2.0);
    let m = |x: f32, y: f32| (x0 + x * k, y0 + y * k);
    let ln = |a: (f32, f32), b: (f32, f32)| Seg::Line(a.0, a.1, b.0, b.1);
    let w = sw * k;
    match which {
        Icon::Brand => {
            let (lx, ly) = m(2.5, 6.5);
            let (rx, ry) = m(13.0, 5.0);
            p.ring(lx, ly, 8.5 * k, 11.0 * k, 2.4 * k, -w / 2.0, w / 2.0, c);
            p.ring(rx, ry, 8.5 * k, 14.0 * k, 2.4 * k, -w / 2.0, w / 2.0, c);
        }
        Icon::Space => {
            let (lx, ly) = m(2.5, 7.0);
            let (rx, ry) = m(12.5, 5.0);
            p.ring(lx, ly, 8.0 * k, 10.0 * k, 2.2 * k, -w / 2.0, w / 2.0, c);
            p.ring(rx, ry, 9.0 * k, 14.0 * k, 2.2 * k, -w / 2.0, w / 2.0, c);
        }
        Icon::Share => {
            for (ox, oy) in [(3.5, 3.5), (13.5, 3.5), (3.5, 13.5), (13.5, 13.5)] {
                let (x, y) = m(ox, oy);
                p.ring(x, y, 7.0 * k, 7.0 * k, 2.0 * k, -w / 2.0, w / 2.0, c);
            }
        }
        Icon::Copy => {
            let (rx, ry) = m(9.0, 9.0);
            p.ring(rx, ry, 12.0 * k, 12.0 * k, 2.5 * k, -w / 2.0, w / 2.0, c);
            let pts = [m(5.0, 15.0), m(4.0, 15.0), m(3.0, 14.0), m(3.0, 4.0), m(4.0, 3.0), m(14.0, 3.0), m(15.0, 4.0), m(15.0, 5.0)];
            p.polyline(&pts, w, c);
        }
        Icon::Refresh => {
            let (ccx, ccy) = m(12.0, 12.0);
            let d = |deg: f32| deg * PI / 180.0;
            let segs = [
                Seg::Arc(ccx, ccy, 8.5 * k, d(0.0), d(138.0)),
                ln(m(5.8, 17.8), m(3.4, 15.8)),
                Seg::Arc(ccx, ccy, 8.5 * k, d(180.0), d(318.0)),
                ln(m(18.2, 6.2), m(20.6, 8.2)),
                ln(m(20.6, 3.5), m(20.6, 8.2)),
                ln(m(20.6, 8.2), m(16.0, 8.2)),
                ln(m(3.4, 20.5), m(3.4, 15.8)),
                ln(m(3.4, 15.8), m(8.0, 15.8)),
            ];
            p.stroke(&segs, w, c);
        }
        Icon::Pencil => {
            let (acx, acy) = m(19.0, 5.0);
            let segs = [
                Seg::Arc(acx, acy, 2.83 * k, 225.0 * PI / 180.0, 405.0 * PI / 180.0),
                ln(m(21.0, 7.0), m(7.5, 20.5)),
                ln(m(7.5, 20.5), m(2.0, 22.0)),
                ln(m(2.0, 22.0), m(3.5, 16.5)),
                ln(m(3.5, 16.5), m(17.0, 3.0)),
            ];
            p.stroke(&segs, w, c);
        }
        Icon::Check => p.polyline(&[m(5.0, 12.5), m(9.5, 17.0), m(19.0, 7.5)], w, c),
        Icon::Minus => p.polyline(&[m(5.5, 12.0), m(18.5, 12.0)], w, c),
        Icon::Plus => p.stroke(&[ln(m(5.5, 12.0), m(18.5, 12.0)), ln(m(12.0, 5.5), m(12.0, 18.5))], w, c),
        Icon::Close => p.stroke(&[ln(m(6.5, 6.5), m(17.5, 17.5)), ln(m(17.5, 6.5), m(6.5, 17.5))], w, c),
        Icon::Link => {
            let (l, r) = (m(7.0, 12.0), m(17.0, 12.0));
            let segs = [
                Seg::Arc(l.0, l.1, 4.8 * k, PI / 2.0, PI * 1.5),
                ln(m(7.0, 7.2), m(9.6, 7.2)),
                ln(m(7.0, 16.8), m(9.6, 16.8)),
                Seg::Arc(r.0, r.1, 4.8 * k, -PI / 2.0, PI / 2.0),
                ln(m(14.4, 7.2), m(17.0, 7.2)),
                ln(m(14.4, 16.8), m(17.0, 16.8)),
                ln(m(8.6, 12.0), m(15.4, 12.0)),
            ];
            p.stroke(&segs, w, c);
        }
        Icon::Mouse => {
            let (x, y) = m(6.0, 3.0);
            p.ring(x, y, 12.0 * k, 18.0 * k, 6.0 * k, -w / 2.0, w / 2.0, c);
            p.polyline(&[m(12.0, 7.0), m(12.0, 10.5)], w, c);
        }
        Icon::Keyboard => {
            let (x, y) = m(2.5, 5.5);
            p.ring(x, y, 19.0 * k, 13.0 * k, 2.5 * k, -w / 2.0, w / 2.0, c);
            for (dx, dy) in [(6.5, 9.5), (10.0, 9.5), (14.0, 9.5), (17.5, 9.5), (6.5, 12.8), (17.5, 12.8)] {
                let (px, py) = m(dx, dy);
                p.circle(px, py, 1.15 * k, c);
            }
            p.polyline(&[m(9.5, 15.0), m(14.5, 15.0)], w, c);
        }
        Icon::Speaker => {
            p.polyline(&[m(11.0, 5.0), m(6.0, 9.0), m(3.0, 9.0), m(3.0, 15.0), m(6.0, 15.0), m(11.0, 19.0), m(11.0, 5.0)], w, c);
            let (ccx, ccy) = m(12.0, 12.0);
            p.stroke(&[Seg::Arc(ccx, ccy, 4.9 * k, -PI / 4.0, PI / 4.0)], w, c);
            p.stroke(&[Seg::Arc(ccx, ccy, 9.0 * k, -PI / 4.0, PI / 4.0)], w, c);
        }
        Icon::Clipboard => {
            let (x, y) = m(8.0, 2.5);
            p.ring(x, y, 8.0 * k, 4.0 * k, 1.0 * k, -w / 2.0, w / 2.0, c);
            let segs = [
                ln(m(8.0, 4.5), m(6.0, 4.5)),
                Seg::Arc(x0 + 6.0 * k, y0 + 6.5 * k, 2.0 * k, PI, -PI / 2.0),
                ln(m(4.0, 6.5), m(4.0, 20.0)),
                Seg::Arc(x0 + 6.0 * k, y0 + 20.0 * k, 2.0 * k, PI / 2.0, PI),
                ln(m(6.0, 22.0), m(18.0, 22.0)),
                Seg::Arc(x0 + 18.0 * k, y0 + 20.0 * k, 2.0 * k, 0.0, PI / 2.0),
                ln(m(20.0, 20.0), m(20.0, 6.5)),
                Seg::Arc(x0 + 18.0 * k, y0 + 6.5 * k, 2.0 * k, -PI / 2.0, 0.0),
                ln(m(18.0, 4.5), m(16.0, 4.5)),
            ];
            p.stroke(&segs, w, c);
        }
        Icon::Gear => {
            let (ccx, ccy) = m(12.0, 12.0);
            for r in [6.8 * k, 2.5 * k] {
                p.ring(ccx - r, ccy - r, 2.0 * r, 2.0 * r, r, -w / 2.0, w / 2.0, c);
            }
            let mut segs = Vec::with_capacity(8);
            for i in 0..8 {
                let t = i as f32 * PI / 4.0;
                let (s, co) = t.sin_cos();
                segs.push(Seg::Line(ccx + co * 6.8 * k, ccy + s * 6.8 * k, ccx + co * 9.8 * k, ccy + s * 9.8 * k));
            }
            p.stroke(&segs, w * 1.1, c);
        }
        Icon::Pause => {
            for x in [6.8, 13.8] {
                let (px, py) = m(x, 5.2);
                p.rrect(px, py, 3.4 * k, 13.6 * k, 1.0 * k, c);
            }
        }
        Icon::Play => {
            p.polyline(&[m(7.2, 5.2), m(18.8, 12.0), m(7.2, 18.8), m(7.2, 5.2)], w, c);
        }
        Icon::Power => {
            let (ccx, ccy) = m(12.0, 12.6);
            p.stroke(&[Seg::Arc(ccx, ccy, 7.2 * k, -PI * 0.28, PI * 1.28), ln(m(12.0, 3.8), m(12.0, 11.4))], w, c);
        }
    }
}

fn text_c(p: &mut Painter, cx: f32, cy: f32, t: &str, f: &Font, c: Rgba) {
    let w = p.measure(f, t);
    p.text_mid(cx - w / 2.0, cy, t, f, c);
}

fn text_r(p: &mut Painter, rx: f32, cy: f32, t: &str, f: &Font, c: Rgba) {
    let w = p.measure(f, t);
    p.text_mid(rx - w, cy, t, f, c);
}

fn hotkey_ok(vk: u32) -> bool {
    matches!(vk, 0x91 | 0x13 | 0x2D | 0x90 | 0x70..=0x87)
}

fn hotkey_rect(a: &App) -> R {
    let text = if a.hk_capture { "按下新键".to_string() } else { hotkey_name(a.cfg.input.hotkey_vk) };
    let w = (a.measure(&a.fonts.mono, &text) + 26.0).max(86.0);
    R::new(CTL_R - w, GEN_ROW0 + GEN_ROW_H + (GEN_ROW_H - 28.0) / 2.0, w, 28.0)
}

fn hotkey_name(vk: u32) -> String {
    match vk {
        0x91 => "Scroll Lock".into(),
        0x13 => "Pause".into(),
        0x2D => "Insert".into(),
        0x90 => "Num Lock".into(),
        v @ 0x70..=0x87 => format!("F{}", v - 0x6F),
        v => format!("键 0x{v:02X}"),
    }
}

// ---------------------------------------------------------------------------
// 3D 液态玻璃组件辅助（先向 Canvas 写入物理折射玻璃，再由 Painter 画文字与图标）
// ---------------------------------------------------------------------------

fn render_glass_switch(c: &mut Canvas, r: R, t: f32, alpha: f32, dark: bool, s: f32) {
    let tier = if t > 0.5 { Tier::SwTrackOn } else { Tier::SwTrackOff };
    glass::render_box(c, BoxSpec::new(r.x, r.y, r.w, r.h, r.h / 2.0, tier).alpha(alpha), dark, s);
    let kw = 24.0;
    let kh = r.h - 6.0;
    let kx = r.x + 3.0 + (r.w - 6.0 - kw) * t;
    let ky = r.y + 3.0;
    glass::render_box(c, BoxSpec::new(kx, ky, kw, kh, kh / 2.0, Tier::Knob).alpha(alpha), dark, s);
}

fn render_glass_slider(c: &mut Canvas, tr: R, frac: f32, alpha: f32, th: &Theme, s: f32) {
    let frac = frac.clamp(0.0, 1.0);
    glass::render_box(c, BoxSpec::new(tr.x, tr.y, tr.w, tr.h, tr.h / 2.0, Tier::Well).alpha(alpha), th.dark, s);
    let fw = (tr.w * frac).max(tr.h);
    glass::paint_emissive_bar(c, tr.x, tr.y + 0.5, fw, tr.h - 1.0, (tr.h - 1.0) / 2.0, th.emerald_rgb, 5.5, if th.dark { 0.44 } else { 0.28 } * alpha, 0.92 * alpha, s);
    let (kw, kh) = (22.0, 15.0);
    let kx = tr.x + tr.w * frac - kw / 2.0;
    let ky = tr.cy() - kh / 2.0;
    glass::render_box(c, BoxSpec::new(kx, ky, kw, kh, kh / 2.0, Tier::Drop).alpha(alpha), th.dark, s);
}

fn render(surf: &mut Surface, a: &mut App, sc: &Scene) {
    let s = a.s;
    let th = a.th;
    let (pw, ph) = (surf.w as usize, surf.h as usize);
    let mut c = a.bg_canvas(pw, ph);

    let paused = a.daemon && a.paused_now();
    let status_rgb = if !a.connected {
        if th.dark { [0.55, 0.62, 0.72] } else { [0.46, 0.52, 0.62] }
    } else if paused {
        th.amber_rgb
    } else {
        th.emerald_rgb
    };

    // ── Pass 1: 52px 悬浮 3D 水晶左轨 + 激活水晶透镜 + 顶栏 3D 玻璃钮 ──
    glass::render_box(&mut c, BoxSpec::new(SIDEBAR.x, SIDEBAR.y, SIDEBAR.w, SIDEBAR.h, 18.0, Tier::Rail), th.dark, s);
    let ny = a.nav_y();
    glass::render_box(&mut c, BoxSpec::new(17.0, ny, 42.0, 46.0, 13.0, Tier::Lens), th.dark, s);
    // 左轨底部呼吸状态光珠
    glass::paint_glow_dot(&mut c, SIDEBAR.cx(), SIDEBAR.y + SIDEBAR.h - 22.0, 3.8, status_rgb, if a.connected { 6.5 } else { 0.0 }, if a.connected { 0.45 } else { 0.0 }, s);

    // 顶栏右侧：暂停/继续 3D 胶囊 + 最小化/关闭 3D 玻璃圆钮
    if a.daemon {
        let pr = pause_rect(a.pause_w());
        let tier = if paused { Tier::BtnEmerald } else { Tier::Btn };
        glass::render_box(&mut c, BoxSpec::new(pr.x, pr.y, pr.w, pr.h, pr.h / 2.0, tier), th.dark, s);
    }
    for wr in [WIN_MIN, WIN_CLOSE] {
        glass::render_box(&mut c, BoxSpec::new(wr.x, wr.y, wr.w, wr.h, wr.h / 2.0, Tier::Btn), th.dark, s);
    }

    // ── Pass 2: 各页面 3D 液态玻璃实体 ──
    match a.page {
        Page::Space => {
            let mouse_on = a.is_on(Sw::Mouse);
            glass::render_box(&mut c, BoxSpec::new(STAGE.x, STAGE.y, STAGE.w, STAGE.h, 18.0, Tier::Card), th.dark, s);

            // 体积翡翠光缝（先写入帧缓冲，供两块 3D 厚水晶显示器物理浸染折射！）
            let seam_active = a.connected && mouse_on;
            if seam_active {
                for e in &sc.edges {
                    glass::paint_emissive_bar(&mut c, e.x, e.y, e.w, e.h, e.w.min(e.h) / 2.0, th.emerald_rgb, 13.0, if th.dark { 0.56 } else { 0.40 }, 0.94, s);
                }
            }

            let (mine_seam, peer_seam) = if seam_active {
                match sc.layout_now.side {
                    Side::Left => (SeamSide::Left, SeamSide::Right),
                    Side::Right => (SeamSide::Right, SeamSide::Left),
                    Side::Top => (SeamSide::Top, SeamSide::Bottom),
                    Side::Bottom => (SeamSide::Bottom, SeamSide::Top),
                }
            } else {
                (SeamSide::None, SeamSide::None)
            };

            // 本机 3D 厚水晶屏
            for scr in sc.scr.iter().filter(|s| !s.peer) {
                glass::render_box(
                    &mut c,
                    BoxSpec::new(scr.r.x, scr.r.y, scr.r.w, scr.r.h, 14.0, Tier::Screen).seam(mine_seam),
                    th.dark,
                    s,
                );
            }
            // 对方 3D 厚水晶屏（未连接用内凹蚀刻槽，拖动中抬高为 ScreenDrag）
            for scr in sc.scr.iter().filter(|s| s.peer) {
                let tier = if scr.offline {
                    Tier::TileOff
                } else if scr.lift > 0.05 {
                    Tier::ScreenDrag
                } else {
                    Tier::Screen
                };
                let mut sp = BoxSpec::new(scr.r.x, scr.r.y, scr.r.w, scr.r.h, 14.0, tier);
                if !scr.offline && scr.lift < 0.05 {
                    sp = sp.seam(peer_seam);
                }
                glass::render_box(&mut c, sp, th.dark, s);
            }
            // 尺寸比例 3D 玻璃步进器
            glass::render_box(&mut c, BoxSpec::new(STEPPER.x, STEPPER.y, STEPPER.w, STEPPER.h, 13.0, Tier::Btn), th.dark, s);

            // 底部 4 枚凹凸纵深 3D 快捷共享磁贴
            for (k, sw) in [Sw::Mouse, Sw::Kbd, Sw::Audio, Sw::Clip].into_iter().enumerate() {
                let r = quick_tile(k);
                let on = a.is_on(sw);
                let tier = if on { Tier::TileOn } else { Tier::TileOff };
                glass::render_box(&mut c, BoxSpec::new(r.x, r.y, r.w, r.h, 15.0, tier), th.dark, s);
                if on {
                    let dot_rgb = if paused { th.amber_rgb } else { th.emerald_rgb };
                    glass::paint_glow_dot(&mut c, r.x + r.w - 15.0, r.y + 15.0, 3.2, dot_rgb, 5.5, 0.45, s);
                }
            }
        }
        Page::Share => {
            for (k, sw) in [Sw::Mouse, Sw::Kbd, Sw::Audio, Sw::Clip].into_iter().enumerate() {
                let card = SHARE_CARDS[k];
                glass::render_box(&mut c, BoxSpec::new(card.x, card.y, card.w, card.h, 18.0, Tier::Card), th.dark, s);
                // 图标小凹槽
                glass::render_box(&mut c, BoxSpec::new(card.x + 16.0, card.y + 18.0, 32.0, 32.0, 10.0, Tier::Well), th.dark, s);
                render_glass_switch(&mut c, card_master_sw(card), a.switch_t(sw), 1.0, th.dark, s);
            }
            // 鼠标速度 3D 水滴滑杆
            let ma = if a.is_on(Sw::Mouse) { 1.0 } else { 0.45 };
            render_glass_slider(&mut c, SPEED_TRACK, speed_frac(a.cfg.input.speed), ma, &th, s);

            // 键盘跟随开关
            let ka = if a.is_on(Sw::Kbd) && a.cfg.share.mouse { 1.0 } else { 0.45 };
            let follow_t = if a.cfg.share.mouse { a.switch_t(Sw::Follow) } else { 1.0 };
            render_glass_switch(&mut c, share_row_sw(SHARE_CARDS[1], FOLLOW_ROW_CY), follow_t, ka, th.dark, s);

            // 声音分段 + 音量 3D 水滴滑杆
            let aa = if a.is_on(Sw::Audio) { 1.0 } else { 0.45 };
            glass::render_box(&mut c, BoxSpec::new(AUDIO_SEG.x, AUDIO_SEG.y, AUDIO_SEG.w, AUDIO_SEG.h, 9.0, Tier::Well).alpha(aa), th.dark, s);
            let s0 = audio_seg(0);
            let sx = s0.x + AUDIO_SEG_W * a.audio_pos();
            glass::render_box(&mut c, BoxSpec::new(sx, s0.y, s0.w, s0.h, 7.0, Tier::SegOn).alpha(aa), th.dark, s);
            render_glass_slider(&mut c, VOL_TRACK, a.cfg.audio.volume.clamp(0.0, 1.0), aa, &th, s);

            // 剪贴板子开关
            let ca = if a.is_on(Sw::Clip) { 1.0 } else { 0.45 };
            render_glass_switch(&mut c, share_row_sw(SHARE_CARDS[3], FILES_ROW_CY), a.switch_t(Sw::Files), ca, th.dark, s);
            render_glass_switch(&mut c, share_row_sw(SHARE_CARDS[3], NOTIFY_ROW_CY), a.switch_t(Sw::Notify), ca, th.dark, s);
        }
        Page::Conn => {
            glass::render_box(&mut c, BoxSpec::new(CONN_STRIP.x, CONN_STRIP.y, CONN_STRIP.w, CONN_STRIP.h, 18.0, Tier::Card), th.dark, s);
            let (l_node, r_node) = (R::new(CONN_STRIP.x + 22.0, CONN_STRIP.y + 28.0, 214.0, 92.0), R::new(CONN_STRIP.x + CONN_STRIP.w - 22.0 - 214.0, CONN_STRIP.y + 28.0, 214.0, 92.0));
            let me_one = a.cfg.me_one();
            let (l_off, r_off) = if me_one { (false, !a.connected) } else { (!a.connected, false) };
            // 光学连线
            if a.connected {
                let lx0 = l_node.x + l_node.w + 8.0;
                let rx0 = r_node.x - 8.0;
                glass::paint_emissive_bar(&mut c, lx0, l_node.cy() - 1.5, rx0 - lx0, 3.0, 1.5, th.emerald_rgb, 10.0, if th.dark { 0.50 } else { 0.34 }, 0.92, s);
            }
            glass::render_box(&mut c, BoxSpec::new(l_node.x, l_node.y, l_node.w, l_node.h, 14.0, if l_off { Tier::TileOff } else { Tier::Screen }), th.dark, s);
            glass::render_box(&mut c, BoxSpec::new(r_node.x, r_node.y, r_node.w, r_node.h, 14.0, if r_off { Tier::TileOff } else { Tier::Screen }), th.dark, s);
            // 中间链接徽标
            let mcx = CONN_STRIP.cx();
            let mcy = l_node.cy();
            glass::render_box(
                &mut c,
                BoxSpec::new(mcx - 16.0, mcy - 16.0, 32.0, 32.0, 11.0, if a.connected { Tier::BtnEmerald } else { Tier::Btn }),
                th.dark,
                s,
            );

            // 下方配对卡片
            glass::render_box(&mut c, BoxSpec::new(CONN_CARD.x, CONN_CARD.y, CONN_CARD.w, CONN_CARD.h, 18.0, Tier::Card), th.dark, s);
            glass::render_box(&mut c, BoxSpec::new(IP_BOX.x, IP_BOX.y, IP_BOX.w, IP_BOX.h, 9.0, Tier::Well), th.dark, s);
            glass::render_box(&mut c, BoxSpec::new(KEY_BOX.x, KEY_BOX.y, KEY_BOX.w, KEY_BOX.h, 9.0, Tier::Well), th.dark, s);
            glass::render_box(&mut c, BoxSpec::new(COPY_KEY.x, COPY_KEY.y, COPY_KEY.w, COPY_KEY.h, 9.0, Tier::Btn), th.dark, s);
            glass::render_box(&mut c, BoxSpec::new(NEW_KEY.x, NEW_KEY.y, NEW_KEY.w, NEW_KEY.h, 9.0, Tier::Btn), th.dark, s);
            if !a.ips.is_empty() {
                glass::render_box(&mut c, BoxSpec::new(COPY_IP.x, COPY_IP.y, COPY_IP.w, COPY_IP.h, 9.0, Tier::Btn), th.dark, s);
            }
        }
        Page::General => {
            glass::render_box(&mut c, BoxSpec::new(GEN_CARD.x, GEN_CARD.y, GEN_CARD.w, GEN_CARD.h, 18.0, Tier::Card), th.dark, s);
            render_glass_switch(&mut c, R::new(CTL_R - SW_W, GEN_ROW0 + (GEN_ROW_H - SW_H) / 2.0, SW_W, SW_H), a.switch_t(Sw::Autostart), 1.0, th.dark, s);
            let hk = hotkey_rect(a);
            if a.hk_capture {
                glass::paint_emissive_bar(&mut c, hk.x - 1.5, hk.y - 1.5, hk.w + 3.0, hk.h + 3.0, 10.0, th.emerald_rgb, 7.0, if th.dark { 0.42 } else { 0.28 }, 0.0, s);
            }
            glass::render_box(&mut c, BoxSpec::new(hk.x, hk.y, hk.w, hk.h, 9.0, Tier::Btn), th.dark, s);

            // 版本与更新 3D 卡片
            glass::render_box(&mut c, BoxSpec::new(VER_CARD.x, VER_CARD.y, VER_CARD.w, VER_CARD.h, 18.0, Tier::Card), th.dark, s);
            glass::render_box(&mut c, BoxSpec::new(VER_CARD.x + 18.0, FOOT_CY - 20.0, 40.0, 40.0, 12.0, Tier::Btn), th.dark, s);
            if let Some((ur, _, primary)) = a.upd_button() {
                let tier = if primary { Tier::BtnEmerald } else { Tier::Btn };
                glass::render_box(&mut c, BoxSpec::new(ur.x, ur.y, ur.w, ur.h, 10.0, tier), th.dark, s);
            }
            if let UpdView::Down(pct) = a.upd_view() {
                let bar = R::new(CTL_R - 130.0, FOOT_CY - 3.0, 130.0, 6.0);
                glass::render_box(&mut c, BoxSpec::new(bar.x, bar.y, bar.w, bar.h, 3.0, Tier::Well), th.dark, s);
                let fw = (bar.w * (pct as f32 / 100.0)).max(6.0);
                glass::paint_emissive_bar(&mut c, bar.x, bar.y + 0.5, fw, bar.h - 1.0, 2.5, th.emerald_rgb, 5.0, 0.35, 0.92, s);
            }
        }
    }

    // ── Pass 3: 把 3D 玻璃帧缓冲写入 Surface，用 Painter 画锐利文字、图标与微交互提示 ──
    let mut p = Painter::new(surf, s);
    p.copy_from_rgb(&c.rgb, pw, ph);

    // 窗口极细外边界描边（纯非玻璃窗体干净收口）
    p.ring(0.5, 0.5, CLIENT_W - 1.0, CLIENT_H - 1.0, 10.0, -0.5, 0.5, th.hair);

    let f = &a.fonts;

    // 1) 左轨品牌图标 & 4 个导航项
    icon(&mut p, Icon::Brand, SIDEBAR.cx(), 36.0, 19.0, 2.0, th.fg);
    for pg in PAGES {
        let r = nav_rect(pg);
        if a.hover == Hot::Nav(pg) && pg != a.page {
            p.rrect(r.x, r.y, r.w, r.h, 13.0, th.hov);
        }
        let col = if pg == a.page { th.fg } else { th.fg3 };
        icon(&mut p, pg.icon(), r.cx(), r.y + 16.0, 15.5, 1.85, col);
        text_c(&mut p, r.cx(), r.y + 34.5, pg.title(), &f.nav, col);
    }

    // 2) 顶栏：明确露出 `kmlink` 品牌名 + 当前页 + 连接状态 + 右侧按钮
    let mut hx = CX;
    hx += p.text_mid(hx, 28.0, "kmlink", &f.brand, th.fg) + 8.0;
    hx += p.text_mid(hx, 28.0, "·", &f.title, th.fg3) + 8.0;
    hx += p.text_mid(hx, 28.0, a.page.title(), &f.title, th.fg2) + 14.0;
    let st_dot = if !a.connected { th.fg3 } else if paused { th.amber } else { th.emerald };
    let st_txt = if !a.connected {
        "未连接".to_string()
    } else if paused {
        format!("已暂停 · {}", a.peer_name())
    } else {
        format!("已连接 · {}", a.peer_name())
    };
    p.circle(hx + 3.5, 28.0, 3.2, st_dot);
    p.text_mid(hx + 11.0, 28.0, &st_txt, &f.small, th.fg3);

    if a.daemon {
        let pr = pause_rect(a.pause_w());
        if a.hover == Hot::Pause {
            p.rrect(pr.x, pr.y, pr.w, pr.h, pr.h / 2.0, th.hov);
        }
        let fg = if paused { hex(0xFFFFFF) } else { th.fg };
        let (ic, txt) = if paused { (Icon::Play, "继续") } else { (Icon::Pause, "暂停") };
        icon(&mut p, ic, pr.x + 16.0, pr.cy(), 11.0, 2.2, fg);
        p.text_mid(pr.x + 26.0, pr.cy(), txt, &f.btn_b, fg);
    }
    if a.hover == Hot::WinMin {
        p.rrect(WIN_MIN.x, WIN_MIN.y, WIN_MIN.w, WIN_MIN.h, 14.0, th.hov);
    }
    icon(&mut p, Icon::Minus, WIN_MIN.cx(), WIN_MIN.cy(), 12.0, 2.0, th.fg2);
    if a.hover == Hot::WinClose {
        p.rrect(WIN_CLOSE.x, WIN_CLOSE.y, WIN_CLOSE.w, WIN_CLOSE.h, 14.0, hexa(0xEF4444, 0.18));
    }
    icon(&mut p, Icon::Close, WIN_CLOSE.cx(), WIN_CLOSE.cy(), 11.5, 2.0, if a.hover == Hot::WinClose { th.red } else { th.fg2 });

    // 3) 各页前景文字、图标与交互细节
    match a.page {
        Page::Space => render_space_fg(&mut p, a, sc),
        Page::Share => render_share_fg(&mut p, a),
        Page::Conn => render_conn_fg(&mut p, a),
        Page::General => render_general_fg(&mut p, a),
    }

    // Pass 4: 换新密钥 R20 3D 玻璃确认浮层（在所有底页文字之后叠加，真实折射并完全盖住下方内容）
    if a.page == Page::Conn && a.popover {
        p.read_to_rgb(&mut c.rgb, pw, ph);
        let (pt_rgb, pt_a) = if th.dark { ([0.07, 0.09, 0.14], 0.64) } else { ([0.97, 0.985, 1.0], 0.62) };
        glass::render_box(&mut c, BoxSpec::new(POP.x, POP.y, POP.w, POP.h, 18.0, Tier::Popover).tint(pt_rgb, pt_a), th.dark, s);
        glass::render_box(&mut c, BoxSpec::new(POP_CANCEL.x, POP_CANCEL.y, POP_CANCEL.w, POP_CANCEL.h, 9.0, Tier::Btn), th.dark, s);
        glass::render_box(&mut c, BoxSpec::new(POP_OK.x, POP_OK.y, POP_OK.w, POP_OK.h, 9.0, Tier::BtnEmerald), th.dark, s);
        p.copy_from_rgb(&c.rgb, pw, ph);
        p.text_mid(POP.x + 16.0, POP.y + 24.0, "换新后两台须重新粘贴", &f.label, th.fg);
        if a.hover == Hot::PopCancel {
            p.rrect(POP_CANCEL.x, POP_CANCEL.y, POP_CANCEL.w, POP_CANCEL.h, 9.0, th.hov);
        }
        text_c(&mut p, POP_CANCEL.cx(), POP_CANCEL.cy(), "取消", &f.btn, th.fg2);
        text_c(&mut p, POP_OK.cx(), POP_OK.cy(), "换新", &f.btn_b, hex(0xFFFFFF));
    }

    // 悬停离线改名提示
    if let Some(t) = sc.tip.filter(|_| a.page == Page::Space) {
        p.rrect(t.x, t.y, t.w, t.h, 8.0, if th.dark { hexa(0x141822, 0.94) } else { hexa(0xFFFFFF, 0.95) });
        p.ring(t.x, t.y, t.w, t.h, 8.0, -0.5, 0.5, th.hair);
        text_c(&mut p, t.cx(), t.cy(), "连上后可改", &f.small, th.fg2);
    }
}

fn render_space_fg(p: &mut Painter, a: &App, sc: &Scene) {
    let th = &a.th;
    let f = &a.fonts;
    p.text_mid(STAGE.x + 18.0, STAGE.y + 20.0, "双屏空间排布", &f.small, th.fg3);
    text_r(p, STAGE.x + STAGE.w - 18.0, STAGE.y + 20.0, "拖动摆放", &f.small, th.fg3);

    // 未连接或鼠标关着时画虚点接缝
    if !(a.connected && a.is_on(Sw::Mouse)) {
        for e in &sc.edges {
            let (len, along) = if sc.edge_vertical { (e.h, e.y) } else { (e.w, e.x) };
            let n = (len / 6.5).floor().max(1.0) as i32;
            let step = len / n as f32;
            for i in 0..=n {
                let t = along + step * i as f32;
                let (cx, cy) = if sc.edge_vertical { (e.cx(), t) } else { (t, e.cy()) };
                p.circle(cx, cy, 1.3, th.offline);
            }
        }
    }

    // 拖动吸附虚线目标框
    if let Some(g) = sc.ghost {
        p.rrect(g.x, g.y, g.w, g.h, 14.0, th.emerald.alpha(0.08));
        p.dashed(g.x, g.y, g.w, g.h, 14.0, 1.5, 5.0, 4.0, th.emerald);
    }

    // 屏幕内部文字与角标
    for scr in &sc.scr {
        if scr.offline {
            p.dashed(scr.r.x + 1.0, scr.r.y + 1.0, scr.r.w - 2.0, scr.r.h - 2.0, 13.0, 1.2, 4.5, 4.0, th.offline);
        }
        let chip_bg = if th.dark { hexa(0xFFFFFF, 0.08) } else { hexa(0x0B0D12, 0.06) };
        if scr.primary {
            // 左上等宽编号 01 / 02
            let num_s = format!("{:02}", scr.num);
            let nb = R::new(scr.r.x + 12.0, scr.r.y + 12.0, 26.0, 20.0);
            p.rrect(nb.x, nb.y, nb.w, nb.h, 6.0, chip_bg);
            text_c(p, nb.cx(), nb.cy(), &num_s, &f.res, if scr.offline { th.fg3 } else { th.fg2 });

            // 右上状态微标
            let (tag_t, tag_col, has_dot) = if !scr.peer {
                ("本机", th.fg2, false)
            } else if scr.offline {
                ("离线", th.fg3, false)
            } else if scr.lift > 0.05 {
                ("拖动中", th.emerald, false)
            } else {
                ("已连接", th.emerald, true)
            };
            let tw = p.measure(&f.tag, tag_t) + if has_dot { 20.0 } else { 14.0 };
            let tb = R::new(scr.r.x + scr.r.w - 12.0 - tw, scr.r.y + 12.0, tw, 20.0);
            let tbg = if has_dot || scr.lift > 0.05 { th.emerald.alpha(if th.dark { 0.16 } else { 0.12 }) } else { chip_bg };
            p.rrect(tb.x, tb.y, tb.w, tb.h, 6.0, tbg);
            if has_dot {
                p.circle(tb.x + 8.0, tb.cy(), 2.5, th.emerald);
                p.text_mid(tb.x + 14.0, tb.cy(), tag_t, &f.tag, tag_col);
            } else {
                text_c(p, tb.cx(), tb.cy(), tag_t, &f.tag, tag_col);
            }

            // 左下设备名（可点击改名）+ 等宽分辨率
            if scr.editing {
                let b = scr.name_r;
                let ec = if a.err_name { th.red } else { th.emerald };
                p.rrect(b.x, b.y, b.w, b.h, 7.0, th.edit_name_bg);
                p.ring(b.x, b.y, b.w, b.h, 7.0, 0.0, 1.5, ec);
            } else {
                if scr.hovered {
                    p.rrect(scr.name_r.x - 4.0, scr.name_r.y - 1.0, scr.name_r.w + 22.0, scr.name_r.h + 2.0, 6.0, th.hov);
                }
                let nc = if scr.offline { th.fg3 } else { th.fg };
                let nw = p.text_mid(scr.name_r.x, scr.name_r.cy(), &scr.name, &f.name, nc);
                if scr.hovered {
                    icon(p, Icon::Pencil, scr.name_r.x + nw + 10.0, scr.name_r.cy(), 11.5, 1.8, th.fg3);
                } else if let Some(fa) = scr.check {
                    icon(p, Icon::Check, scr.name_r.x + nw + 11.0, scr.name_r.cy(), 13.0, 2.2, th.emerald.alpha(fa));
                }
            }
            p.text_mid(scr.r.x + 14.0, scr.r.y + scr.r.h - 18.0, &scr.res, &f.res, if scr.editing { th.emerald } else { th.fg3 });
        } else {
            text_c(p, scr.r.cx(), scr.r.y + scr.r.h - 16.0, &scr.res, &f.res, th.fg3);
        }
    }

    // 舞台底行：相对位置说明 + 尺寸比例步进器
    let cy = STEPPER.cy();
    let nw = p.text_mid(STAGE.x + 18.0, cy, &a.peer_name(), &f.stat_b, th.fg);
    p.text_mid(STAGE.x + 18.0 + nw + 6.0, cy, &status_text(&sc.layout_now), &f.stat, th.fg2);
    text_r(p, STEPPER.x - 10.0, cy, "尺寸比例", &f.small, th.fg3);
    for (r, h, ic) in [(MINUS, Hot::Minus, Icon::Minus), (PLUS, Hot::Plus, Icon::Plus)] {
        if a.hover == h {
            p.circle(r.cx(), r.cy(), 10.0, th.hov);
        }
        icon(p, ic, r.cx(), r.cy(), 11.0, 2.1, th.fg2);
    }
    text_c(p, STEPPER.cx(), cy, &format!("{:.2}", sanitize_scale(a.layout.scale)), &f.step, th.fg);

    // 底部 4 枚快捷共享磁贴前景
    let audio_sub = AUDIO_HINTS[a.audio.min(2)];
    let clip_sub = if a.cfg.clipboard.files { "文字与文件" } else { "仅文字图片" };
    let kbd_sub = if a.cfg.input.kbd_follow { "跟随光标" } else { "独立切换" };
    let items: [(Sw, Icon, &str, &str); 4] = [
        (Sw::Mouse, Icon::Mouse, "鼠标", "跨屏移动"),
        (Sw::Kbd, Icon::Keyboard, "键盘", kbd_sub),
        (Sw::Audio, Icon::Speaker, "声音", audio_sub),
        (Sw::Clip, Icon::Clipboard, "剪贴板", clip_sub),
    ];
    for (k, (sw, ic, title, sub_on)) in items.into_iter().enumerate() {
        let r = quick_tile(k);
        let on = a.is_on(sw);
        if a.hover == Hot::Switch(sw) {
            p.rrect(r.x, r.y, r.w, r.h, 15.0, th.hov);
        }
        let col = if on { th.fg } else { th.fg3 };
        icon(p, ic, r.x + 22.0, r.y + 24.0, 16.0, 1.8, col);
        if !on {
            p.circle(r.x + r.w - 15.0, r.y + 15.0, 3.0, th.offline);
        }
        p.text_mid(r.x + 14.0, r.y + 56.0, title, &f.card, col);
        p.text_mid(r.x + 14.0, r.y + 75.0, if on { sub_on } else { "已关闭" }, &f.hint, th.fg3);
    }
}

fn render_share_fg(p: &mut Painter, a: &App) {
    let th = &a.th;
    let f = &a.fonts;
    let headers: [(Sw, Icon, &str, &str); 4] = [
        (Sw::Mouse, Icon::Mouse, "鼠标", "推过屏幕边就过去"),
        (Sw::Kbd, Icon::Keyboard, "键盘", "打字到对方"),
        (Sw::Audio, Icon::Speaker, "声音", "两台声音互通"),
        (Sw::Clip, Icon::Clipboard, "剪贴板", "两边复制粘贴"),
    ];
    for (k, (sw, ic, title, sub)) in headers.into_iter().enumerate() {
        let c = SHARE_CARDS[k];
        let on = a.is_on(sw);
        icon(p, ic, c.x + 32.0, c.y + 34.0, 16.0, 1.8, if on { th.fg } else { th.fg3 });
        p.text_mid(c.x + 58.0, c.y + 26.0, title, &f.card, if on { th.fg } else { th.fg3 });
        p.text_mid(c.x + 58.0, c.y + 44.0, sub, &f.hint, th.fg3);
        p.rrect(c.x + 18.0, c.y + 68.0, c.w - 36.0, 1.0, 0.0, th.hair);
    }

    // 1) 鼠标速度
    let m_on = a.is_on(Sw::Mouse);
    let mc = SHARE_CARDS[0];
    p.text_mid(mc.x + 18.0, mc.y + 114.0, "移动速度", &f.label, if m_on { th.fg } else { th.fg3 });
    text_r(p, mc.x + mc.w - 18.0, mc.y + 114.0, "在对方屏幕上", &f.hint, th.fg3);
    text_r(p, mc.x + mc.w - 18.0, SPEED_TRACK.cy(), &format!("{:.1}×", a.cfg.input.speed.clamp(SPEED_MIN, SPEED_MAX)), &f.step, if m_on { th.fg } else { th.fg3 });

    // 2) 键盘跟随
    let k_on = a.is_on(Sw::Kbd) && a.cfg.share.mouse;
    let kc = SHARE_CARDS[1];
    let khint = if a.cfg.share.mouse { "跟最后用的鼠标" } else { "鼠标已关，靠它过去" };
    p.text_mid(kc.x + 18.0, FOLLOW_ROW_CY - 9.0, "跟随鼠标", &f.label, if k_on { th.fg } else { th.fg3 });
    p.text_mid(kc.x + 18.0, FOLLOW_ROW_CY + 10.0, khint, &f.hint, th.fg3);

    // 3) 声音：在哪放 + 音量
    let a_on = a.is_on(Sw::Audio);
    let ac = SHARE_CARDS[2];
    p.text_mid(ac.x + 18.0, AUDIO_SEG.cy() - 9.0, "在哪放", &f.label, if a_on { th.fg } else { th.fg3 });
    p.text_mid(ac.x + 18.0, AUDIO_SEG.cy() + 10.0, AUDIO_HINTS[a.audio.min(2)], &f.hint, th.fg3);
    for (k, label) in AUDIO_LABELS.iter().enumerate() {
        let r = audio_seg(k);
        let sel = k == a.audio;
        let col = if sel {
            th.seg_on_fg
        } else if a_on {
            th.fg2
        } else {
            th.fg3
        };
        text_c(p, r.cx(), r.cy(), label, if sel { &f.btn_b } else { &f.btn }, col);
    }
    p.text_mid(ac.x + 18.0, ac.y + 150.0, "音量", &f.label, if a_on { th.fg } else { th.fg3 });
    text_r(p, ac.x + ac.w - 18.0, ac.y + 150.0, "对方的声音", &f.hint, th.fg3);
    text_r(p, ac.x + ac.w - 18.0, VOL_TRACK.cy(), &format!("{:.0}%", a.cfg.audio.volume.clamp(0.0, 1.0) * 100.0), &f.step, if a_on { th.fg } else { th.fg3 });

    // 4) 剪贴板：文件 + 复制提示
    let c_on = a.is_on(Sw::Clip);
    let cc = SHARE_CARDS[3];
    p.text_mid(cc.x + 18.0, FILES_ROW_CY - 9.0, "文件", &f.label, if c_on { th.fg } else { th.fg3 });
    p.text_mid(cc.x + 18.0, FILES_ROW_CY + 10.0, "复制的文件也同步", &f.hint, th.fg3);
    p.rrect(cc.x + 18.0, (FILES_ROW_CY + NOTIFY_ROW_CY) / 2.0, cc.w - 36.0, 1.0, 0.0, th.hair);
    p.text_mid(cc.x + 18.0, NOTIFY_ROW_CY - 9.0, "复制提示", &f.label, if c_on { th.fg } else { th.fg3 });
    p.text_mid(cc.x + 18.0, NOTIFY_ROW_CY + 10.0, "复制后弹提示", &f.hint, th.fg3);
}

fn render_conn_fg(p: &mut Painter, a: &App) {
    let th = &a.th;
    let f = &a.fonts;
    let l_node = R::new(CONN_STRIP.x + 22.0, CONN_STRIP.y + 28.0, 214.0, 92.0);
    let r_node = R::new(CONN_STRIP.x + CONN_STRIP.w - 22.0 - 214.0, CONN_STRIP.y + 28.0, 214.0, 92.0);
    let me_one = a.cfg.me_one();
    let local_ip = a.ips.first().map(String::as_str).unwrap_or("无局域网地址");
    let peer_addr = a.cfg.peer.trim();
    let peer_sub = if peer_addr.is_empty() { "未填对方 IP" } else { peer_addr };

    let nodes = if me_one {
        [(l_node, "01", "本机", a.local_name(), local_ip, false), (r_node, "02", if a.connected { "已连接" } else { "离线" }, a.peer_name(), peer_sub, !a.connected)]
    } else {
        [(l_node, "01", if a.connected { "已连接" } else { "离线" }, a.peer_name(), peer_sub, !a.connected), (r_node, "02", "本机", a.local_name(), local_ip, false)]
    };
    let chip_bg = if th.dark { hexa(0xFFFFFF, 0.08) } else { hexa(0x0B0D12, 0.06) };
    for (r, num, tag, name, ip, off) in nodes {
        let nb = R::new(r.x + 12.0, r.y + 12.0, 26.0, 19.0);
        p.rrect(nb.x, nb.y, nb.w, nb.h, 6.0, chip_bg);
        text_c(p, nb.cx(), nb.cy(), num, &f.res, th.fg2);

        let is_ok = tag == "已连接";
        let tw = p.measure(&f.tag, tag) + if is_ok { 18.0 } else { 14.0 };
        let tb = R::new(r.x + r.w - 12.0 - tw, r.y + 12.0, tw, 19.0);
        p.rrect(tb.x, tb.y, tb.w, tb.h, 6.0, if is_ok { th.emerald.alpha(0.14) } else { chip_bg });
        if is_ok {
            p.circle(tb.x + 7.5, tb.cy(), 2.4, th.emerald);
            p.text_mid(tb.x + 13.0, tb.cy(), tag, &f.tag, th.emerald);
        } else {
            text_c(p, tb.cx(), tb.cy(), tag, &f.tag, if off { th.fg3 } else { th.fg2 });
        }
        p.text_mid(r.x + 14.0, r.y + 53.0, &name, &f.name, if off { th.fg3 } else { th.fg });
        p.text_mid(r.x + 14.0, r.y + 73.0, ip, &f.res, th.fg3);
    }

    // 中间连线状态
    let (mcx, mcy) = (CONN_STRIP.cx(), l_node.cy());
    if !a.connected {
        let (x0, x1) = (l_node.x + l_node.w + 10.0, r_node.x - 10.0);
        let n = ((x1 - x0) / 7.0).floor().max(1.0) as i32;
        let step = (x1 - x0) / n as f32;
        for i in 0..=n {
            let x = x0 + step * i as f32;
            if (x - mcx).abs() > 20.0 {
                p.circle(x, mcy, 1.3, th.offline);
            }
        }
    }
    icon(p, Icon::Link, mcx, mcy, 15.5, 2.0, if a.connected { hex(0xFFFFFF) } else { th.fg3 });
    text_c(p, mcx, mcy + 28.0, if a.connected { "局域网直连" } else { "等待连接" }, &f.hint, if a.connected { th.emerald } else { th.fg3 });

    // 配对卡片三行
    for i in 1..3 {
        p.rrect(CONN_CARD.x + 18.0, CONN_ROW0 + CONN_ROW_H * i as f32, CONN_CARD.w - 36.0, 1.0, 0.0, th.hair);
    }
    // Row 0: 对方 IP
    let r0cy = CONN_ROW0 + CONN_ROW_H * 0.5;
    p.text_mid(CONN_CARD.x + 20.0, r0cy - 9.0, "对方 IP", &f.label, th.fg);
    p.text_mid(CONN_CARD.x + 20.0, r0cy + 10.0, a.err_ip.unwrap_or("填一台即可"), &f.hint, if a.err_ip.is_some() { th.red } else { th.fg3 });
    let editing_ip = a.edit == Some(Field::Ip);
    if editing_ip || a.err_ip.is_some() {
        let c = if a.err_ip.is_some() { th.red } else { th.emerald };
        if editing_ip {
            p.rrect(IP_BOX.x, IP_BOX.y, IP_BOX.w, IP_BOX.h, 9.0, th.edit_bg);
        }
        p.ring(IP_BOX.x, IP_BOX.y, IP_BOX.w, IP_BOX.h, 9.0, 0.0, 1.5, c);
    }
    if !editing_ip {
        let v = a.draft_ip.clone().unwrap_or_else(|| a.cfg.peer.trim().to_string());
        if v.is_empty() {
            p.text_mid(IP_BOX.x + 10.0, IP_BOX.cy(), "未填", &f.hint, th.fg3);
        } else {
            p.text_mid(IP_BOX.x + 10.0, IP_BOX.cy(), &v, &f.mono, th.fg);
        }
    }

    // Row 1: 配对密钥
    let r1cy = CONN_ROW0 + CONN_ROW_H * 1.5;
    p.text_mid(CONN_CARD.x + 20.0, r1cy - 9.0, "配对密钥", &f.label, th.fg);
    p.text_mid(CONN_CARD.x + 20.0, r1cy + 10.0, a.err_key.unwrap_or("两台须相同"), &f.hint, if a.err_key.is_some() { th.red } else { th.fg3 });
    let editing_key = a.edit == Some(Field::Key);
    if editing_key || a.err_key.is_some() {
        let c = if a.err_key.is_some() { th.red } else { th.emerald };
        if editing_key {
            p.rrect(KEY_BOX.x, KEY_BOX.y, KEY_BOX.w, KEY_BOX.h, 9.0, th.edit_bg);
        }
        p.ring(KEY_BOX.x, KEY_BOX.y, KEY_BOX.w, KEY_BOX.h, 9.0, 0.0, 1.5, c);
    }
    if !editing_key {
        let v = a.draft_key.clone().unwrap_or_else(|| a.cfg.key.clone());
        p.text_mid(KEY_BOX.x + 10.0, KEY_BOX.cy(), &short_key(&v), &f.mono, th.fg);
    }
    for (r, h, ic) in [(COPY_KEY, Hot::CopyKey, Icon::Copy), (NEW_KEY, Hot::NewKey, Icon::Refresh)] {
        if a.hover == h || (h == Hot::NewKey && a.popover) {
            p.rrect(r.x, r.y, r.w, r.h, 9.0, th.hov);
        }
        if a.copied_now(h) {
            icon(p, Icon::Check, r.cx(), r.cy(), 14.5, 2.2, th.emerald);
        } else {
            icon(p, ic, r.cx(), r.cy(), 14.5, 1.85, th.fg2);
        }
    }

    // Row 2: 本机 IP
    let r2cy = CONN_ROW0 + CONN_ROW_H * 2.5;
    p.text_mid(CONN_CARD.x + 20.0, r2cy - 9.0, "本机 IP", &f.label, th.fg);
    p.text_mid(CONN_CARD.x + 20.0, r2cy + 10.0, "局域网地址", &f.hint, th.fg3);
    match a.ips.first() {
        Some(ip) => {
            text_r(p, COPY_IP.x - 10.0, r2cy, ip, &f.mono, th.fg2);
            if a.hover == Hot::CopyIp {
                p.rrect(COPY_IP.x, COPY_IP.y, COPY_IP.w, COPY_IP.h, 9.0, th.hov);
            }
            if a.copied_now(Hot::CopyIp) {
                icon(p, Icon::Check, COPY_IP.x + 15.0, COPY_IP.cy(), 13.0, 2.2, th.emerald);
                p.text_mid(COPY_IP.x + 25.0, COPY_IP.cy(), "已复", &f.btn, th.emerald);
            } else {
                icon(p, Icon::Copy, COPY_IP.x + 15.0, COPY_IP.cy(), 12.5, 1.85, th.fg2);
                p.text_mid(COPY_IP.x + 25.0, COPY_IP.cy(), "复制", &f.btn, th.fg);
            }
        }
        None => text_r(p, CTL_R, r2cy, "无", &f.hint, th.fg3),
    }
}

fn render_general_fg(p: &mut Painter, a: &App) {
    let th = &a.th;
    let f = &a.fonts;
    // Row 0: 开机自启
    let r0cy = GEN_ROW0 + GEN_ROW_H * 0.5;
    p.text_mid(GEN_CARD.x + 20.0, r0cy - 9.0, "开机自启", &f.label, th.fg);
    p.text_mid(GEN_CARD.x + 20.0, r0cy + 10.0, "登录后台待命", &f.hint, th.fg3);
    p.rrect(GEN_CARD.x + 18.0, GEN_ROW0 + GEN_ROW_H, GEN_CARD.w - 36.0, 1.0, 0.0, th.hair);

    // Row 1: 暂停热键
    let r1cy = GEN_ROW0 + GEN_ROW_H * 1.5;
    let bad = a.hk_bad.is_some_and(|t| ms_since(t) < FLASH_MS);
    let (hint, hc) = if bad {
        ("只能用功能键", th.red)
    } else if a.hk_capture {
        ("按功能键，Esc 取消", th.emerald)
    } else {
        ("暂停跨屏，再按恢复", th.fg3)
    };
    p.text_mid(GEN_CARD.x + 20.0, r1cy - 9.0, "暂停热键", &f.label, th.fg);
    p.text_mid(GEN_CARD.x + 20.0, r1cy + 10.0, hint, &f.hint, hc);
    let k = hotkey_rect(a);
    if a.hover == Hot::Hotkey {
        p.rrect(k.x, k.y, k.w, k.h, 9.0, th.hov);
    }
    if a.hk_capture {
        p.ring(k.x, k.y, k.w, k.h, 9.0, 0.0, 1.4, th.emerald);
        text_c(p, k.cx(), k.cy(), "按下新键", &f.btn_b, th.emerald);
    } else {
        text_c(p, k.cx(), k.cy(), &hotkey_name(a.cfg.input.hotkey_vk), &f.mono, th.fg);
    }

    // 版本与更新卡片
    icon(p, Icon::Brand, VER_CARD.x + 38.0, FOOT_CY, 19.0, 2.0, th.fg);
    let view = a.upd_view();
    let shown = match &view {
        UpdView::Done(v) if !v.is_empty() => v.clone(),
        _ => a.upd.app.clone(),
    };
    let shown = if shown.is_empty() { crate::update::VERSION.to_string() } else { shown };
    let vx = VER_CARD.x + 70.0;
    let bw = p.text_mid(vx, FOOT_CY - 9.0, "kmlink", &f.card, th.fg);
    let ver_str = if matches!(view, UpdView::AvailSolo(_)) && !a.upd.peer_app.is_empty() {
        format!("v{shown} · 对方 v{}", a.upd.peer_app)
    } else {
        format!("v{shown}")
    };
    let vw = p.text_mid(vx + bw + 8.0, FOOT_CY - 9.0, &ver_str, &f.mono, th.fg3);
    if let UpdView::Avail(v) | UpdView::AvailSolo(v) = &view {
        let t = format!("新版 {v}");
        let cw = p.measure(&f.tag, &t) + 14.0;
        let cx = vx + bw + 8.0 + vw + 10.0;
        p.rrect(cx, FOOT_CY - 18.0, cw, 18.0, 6.0, th.emerald.alpha(0.16));
        text_c(p, cx + cw / 2.0, FOOT_CY - 9.0, &t, &f.tag, th.emerald);
    }
    let sub_t = match &view {
        UpdView::None => "后台程序未运行".to_string(),
        UpdView::Idle => "点击检查新版本".to_string(),
        UpdView::Checking => "正在检查…".to_string(),
        UpdView::Latest => "已是最新".to_string(),
        UpdView::Avail(_) => "可一键同步更新两台".to_string(),
        UpdView::AvailSolo(_) => "对方需手动更新".to_string(),
        UpdView::Down(pct) => format!("正在更新 {pct}%"),
        UpdView::Restarting => "正在重启…".to_string(),
        UpdView::Done(v) => format!("已更新到 {v}"),
        UpdView::Failed(e) => {
            let e = e.split('（').next().unwrap_or("").trim();
            if e.is_empty() { "更新失败".into() } else { format!("更新失败 · {e}") }
        }
    };
    p.text_mid(vx, FOOT_CY + 11.0, &sub_t, &f.hint, if matches!(view, UpdView::Failed(_)) { th.amber } else { th.fg3 });

    if let Some((ur, t, primary)) = a.upd_button() {
        if a.hover == Hot::Upd && !primary {
            p.rrect(ur.x, ur.y, ur.w, ur.h, 10.0, th.hov);
        }
        text_c(p, ur.cx(), ur.cy(), t, if primary { &f.btn_b } else { &f.btn }, if primary { hex(0xFFFFFF) } else { th.fg });
    } else if matches!(view, UpdView::Checking | UpdView::Restarting) {
        let a0 = a.spin0.elapsed().as_secs_f32() * std::f32::consts::TAU * 1.2;
        p.stroke(&[Seg::Arc(CTL_R - 10.0, FOOT_CY, 6.5, a0, a0 + 4.2)], 1.7, th.fg3);
    } else if matches!(view, UpdView::Latest | UpdView::Done(_)) {
        icon(p, Icon::Check, CTL_R - 10.0, FOOT_CY, 15.0, 2.2, th.emerald);
    }

    // 底部安静技术注脚
    p.text_mid(CX + 4.0, CLIENT_H - 20.0, "ChaCha20-Poly1305 端到端加密 · 局域网直连", &f.hint, th.fg3);
    text_r(p, CX + CW - 4.0, CLIENT_H - 20.0, "Windows · PerMonitorV2", &f.res, th.fg3);
}

// ---------------------------------------------------------------------------
// 数据来源与系统交互
// ---------------------------------------------------------------------------

fn local_monitors() -> Vec<Mon> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(data.0 as *mut Vec<Mon>);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(h, &mut mi).as_bool() {
                let r = mi.rcMonitor;
                let (mut dx, mut dy) = (0u32, 0u32);
                let dpi = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).ok().map(|_| dx).filter(|d| *d > 0);
                v.push(Mon { r: Rect::new(r.left, r.top, r.right, r.bottom), dpi, primary: mi.dwFlags & 1 != 0 });
            }
        }
        BOOL(1)
    }
    let mut v: Vec<Mon> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.retain(|m| m.r.w() > 0 && m.r.h() > 0);
    v.sort_by_key(|m| (m.r.l, m.r.t));
    if v.is_empty() {
        v.push(Mon { r: Rect::new(0, 0, 1920, 1080), dpi: None, primary: true });
    }
    fix_primary(&mut v);
    v
}

fn placeholder_peer() -> Vec<Mon> {
    vec![Mon { r: Rect::new(0, 0, 1920, 1080), dpi: None, primary: true }]
}

fn pid_alive(pid: u32) -> bool {
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    if pid == 0 {
        return false;
    }
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => {
                let mut code = 0u32;
                let ok = GetExitCodeProcess(h, &mut code).is_ok();
                let _ = CloseHandle(h);
                !ok || code == 259
            }
            Err(e) => e.code() == E_ACCESSDENIED,
        }
    }
}

fn read_status() -> (bool, String) {
    let Ok(s) = std::fs::read_to_string(config::dir().join("status.json")) else { return (false, String::new()) };
    match parse_status(&s) {
        Some((pid, c, name)) => (c && sys::daemon_running() && pid_alive(pid), name),
        None => (false, String::new()),
    }
}

fn write_atomic(name: &str, body: &str) -> std::io::Result<()> {
    let dir = config::dir();
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, body)?;
    let r = std::fs::rename(&tmp, dir.join(name));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

fn write_rename_peer(name: &str) -> bool {
    let body = serde_json::json!({ "name": name, "t": config::now_ms() }).to_string();
    match write_atomic("rename_peer.json", &body) {
        Ok(()) => true,
        Err(e) => {
            crate::log!("设置窗口：写 rename_peer.json 失败 {e}");
            false
        }
    }
}

fn read_peer() -> Option<(String, Vec<Mon>)> {
    if let Some(p) = std::fs::read_to_string(config::peer_desk_path()).ok().and_then(|s| parse_peer(&s)) {
        return Some(p);
    }
    let (name, desk) = config::load_peer_desk()?;
    let mut ms: Vec<Mon> = desk.monitors.into_iter().filter(|r| r.w() > 0 && r.h() > 0).map(|r| Mon { r, dpi: None, primary: false }).collect();
    if ms.is_empty() {
        return None;
    }
    fix_primary(&mut ms);
    Some((name, ms))
}

fn cfg_mtime() -> Option<SystemTime> {
    std::fs::metadata(config::path()).and_then(|m| m.modified()).ok()
}

fn lan_ips() -> Vec<String> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GET_ADAPTERS_ADDRESSES_FLAGS,
        GetAdaptersAddresses, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_UNICAST_ADDRESS_LH,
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
            crate::log!("GetAdaptersAddresses 失败：{r}");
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

// ---------------------------------------------------------------------------
// 窗口与消息循环
// ---------------------------------------------------------------------------

const MAIN_CLASS: PCWSTR = w!("kmlink_settings");
const EDIT_IDS: [i32; 3] = [201, 202, 203];

const ES_AUTOHSCROLL: u32 = 0x80;
const EM_GETSEL: u32 = 0xB0;
const EM_SETSEL: u32 = 0xB1;
const EM_SETLIMITTEXT: u32 = 0xC5;
const EM_SETMARGINS: u32 = 0xD3;
const EN_CHANGE: u32 = 0x300;
const EN_KILLFOCUS: u32 = 0x200;
const HTCLIENT: usize = 1;
const HTCAPTION: isize = 2;
const CF_UNICODETEXT: u32 = 13;
const SIZE_MINIMIZED: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;

fn scale_px(v: f32, s: f32) -> i32 {
    (v * s).round() as i32
}

fn set_text(h: HWND, s: &str) {
    let w = sys::wide(s);
    unsafe {
        let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
    }
}

fn get_text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(h, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..got.min(n)])
    }
}

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn refresh() {
    sync_edits();
    if let Some(h) = with_app(|a| a.hwnd) {
        invalidate(h);
    }
    ensure_anim();
}

fn ensure_anim() {
    if let Some((h, true)) = with_app(|a| (a.hwnd, a.animating())) {
        unsafe {
            SetTimer(Some(h), TIMER_ANIM, 16, None);
        }
    }
}

fn edit_rect(a: &App, sc: &Scene, slot: usize) -> Option<(i32, i32, i32, i32)> {
    let f = a.edit?;
    if f.slot() != slot {
        return None;
    }
    let (r, font) = match f {
        Field::Ip => (R::new(IP_BOX.x + 10.0, IP_BOX.cy(), IP_BOX.w - 20.0, 0.0), &a.fonts.input),
        Field::Key => (R::new(KEY_BOX.x + 10.0, KEY_BOX.cy(), KEY_BOX.w - 20.0, 0.0), &a.fonts.mono),
        Field::LocalName | Field::PeerName => {
            let b = sc.namebox?;
            (R::new(b.x + 6.0, b.cy(), b.w - 12.0, 0.0), &a.fonts.name)
        }
    };
    let s = a.s;
    let hh = (font.cell * s).ceil() as i32 + 1;
    let x = scale_px(r.x, s);
    let y = (r.y * s - hh as f32 / 2.0).round() as i32;
    Some((x, y, scale_px(r.x + r.w, s) - x, hh))
}

fn sync_edits() {
    let Some(plan) = with_app(|a| {
        let sc = scene(a);
        let mut out = Vec::new();
        for slot in 0..3 {
            let want = edit_rect(a, &sc, slot);
            if want != a.edit_pos[slot] {
                let resized = matches!((a.edit_pos[slot], want), (Some(o), Some(n)) if o.2 != n.2);
                a.edit_pos[slot] = want;
                out.push((a.edits[slot], want, resized));
            }
        }
        out
    }) else {
        return;
    };
    for (h, want, resized) in plan {
        unsafe {
            match want {
                Some((x, y, w, hh)) => {
                    let _ = MoveWindow(h, x, y, w, hh, true);
                    let _ = ShowWindow(h, SW_SHOW);
                    if resized {
                        let r = SendMessageW(h, EM_GETSEL, None, None).0 as u32;
                        let (s0, s1) = (r & 0xFFFF, r >> 16);
                        SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(0)));
                        SendMessageW(h, EM_SETSEL, Some(WPARAM(s0 as usize)), Some(LPARAM(s1 as isize)));
                    }
                }
                None => {
                    let _ = ShowWindow(h, SW_HIDE);
                }
            }
        }
    }
}

fn already_running() -> bool {
    if std::env::var_os("KMLINK_UPD").is_some() || std::env::var_os("KMLINK_DEMO").is_some() {
        return false;
    }
    if !sys::already_running(w!("Local\\kmlink-settings"), false) {
        return false;
    }
    unsafe {
        if let Ok(h) = FindWindowW(MAIN_CLASS, PCWSTR::null()) {
            let _ = ShowWindow(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(h);
        }
        true
    }
}

fn dwm_set(hwnd: HWND, attr: u32, val: u32) {
    type F = unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32;
    unsafe {
        let Ok(m) = LoadLibraryW(w!("dwmapi.dll")) else { return };
        if let Some(f) = GetProcAddress(m, s!("DwmSetWindowAttribute")) {
            let f: F = std::mem::transmute(f);
            f(hwnd, attr, &val as *const u32 as *const _, 4);
        }
    }
}

/// 应用 Windows 11 原生圆角与深色模式边框属性（无原生标题栏）。
fn apply_dwm_frame(hwnd: HWND, th: &Theme) {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;
    dwm_set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, th.dark as u32);
    dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
}

fn app_icon(px: i32) -> Option<HICON> {
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS};
    let n = px.max(8) as usize;
    let k = n as f32 / 16.0;
    let cov = |d: f32| (0.5 - d * k).clamp(0.0, 1.0);
    let mut argb = vec![0u32; n * n];
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = ((x as f32 + 0.5) / k, (y as f32 + 0.5) / k);
            let bg = cov(ui::sd_rrect(fx, fy, 8.0, 8.0, 7.5, 7.5, 4.0));
            let ring = cov(ui::sd_rrect(fx, fy, 5.5, 7.0, 2.5, 2.5, 1.0).abs() - 0.65);
            let fill = cov(ui::sd_rrect(fx, fy, 10.75, 8.75, 2.25, 2.25, 1.0));
            let wht = ring.max(fill);
            let c = hex(0x059669).lerp(hex(0xFFFFFF), wht);
            let q = |v: f32| (v * 255.0 + 0.5) as u32;
            argb[y * n + x] = q(bg) << 24 | q(c.r) << 16 | q(c.g) << 8 | q(c.b);
        }
    }
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: n as i32,
                biHeight: -(n as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(color.into());
            return None;
        }
        std::ptr::copy_nonoverlapping(argb.as_ptr(), bits as *mut u32, n * n);
        let mask_bits = vec![0u8; n.div_ceil(16) * 2 * n];
        let mask = CreateBitmap(n as i32, n as i32, 1, 1, Some(mask_bits.as_ptr() as *const _));
        let ii = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&ii).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

pub fn run() {
    if already_running() {
        return;
    }
    let (cfg, _) = Config::load_or_create();
    let mut layout = cfg.layout.layout;
    layout.scale = sanitize_scale(layout.scale);
    let th = if system_dark() { DARK } else { LIGHT };

    unsafe {
        let hinst: HINSTANCE = match GetModuleHandleW(None) {
            Ok(m) => m.into(),
            Err(e) => {
                crate::log!("设置窗口：GetModuleHandleW 失败 {e}");
                return;
            }
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(main_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: MAIN_CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            crate::log!("设置窗口：注册窗口类失败");
            return;
        }
        let style = WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU | WS_CLIPCHILDREN;
        let title = sys::wide("kmlink");
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            MAIN_CLASS,
            PCWSTR(title.as_ptr()),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            760,
            500,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                crate::log!("设置窗口：创建失败 {e}");
                return;
            }
        };
        let dpi = match GetDpiForWindow(hwnd) {
            0 => 96,
            d => d,
        };
        let s = dpi as f32 / 96.0;
        apply_dwm_frame(hwnd, &th);
        let icons = [app_icon((16.0 * s).round() as i32), app_icon((32.0 * s).round() as i32)];
        for (i, ic) in icons.iter().enumerate() {
            if let Some(ic) = ic {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(i)), Some(LPARAM(ic.0 as isize)));
            }
        }

        let mut edits = [HWND::default(); 3];
        for (i, id) in EDIT_IDS.iter().enumerate() {
            match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL),
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU(*id as isize as *mut _)),
                Some(hinst),
                None,
            ) {
                Ok(h) => {
                    edits[i] = h;
                    let limit = [200usize, 128, NAME_MAX][i];
                    SendMessageW(h, EM_SETLIMITTEXT, Some(WPARAM(limit)), None);
                    SendMessageW(h, EM_SETMARGINS, Some(WPARAM(3)), Some(LPARAM(0)));
                }
                Err(e) => crate::log!("设置窗口：输入框创建失败 {e}"),
            }
        }

        let fonts = Fonts::new(s);
        for (i, h) in edits.iter().enumerate() {
            let f = [&fonts.input, &fonts.mono, &fonts.name][i];
            SendMessageW(*h, WM_SETFONT, Some(WPARAM(f.h.0 as usize)), Some(LPARAM(0)));
        }
        let mine = local_monitors();
        let sw = App::sw_from(&cfg, sys::autostart_get().is_some());
        let audio = audio_seg_index(&cfg);
        let first = if cfg.peer.trim().is_empty() { Page::Conn } else { Page::Space };
        let page = std::env::var("KMLINK_PAGE").ok().and_then(|v| Page::from_env(&v)).unwrap_or(first);
        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                hwnd,
                s,
                th,
                fonts,
                surf: None,
                bg_cache: None,
                mdc: CreateCompatibleDC(None),
                edits,
                edit_pos: [None; 3],
                brush_fill: CreateSolidBrush(th.edit_bg.colorref()),
                brush_name: CreateSolidBrush(th.edit_name_bg.colorref()),
                cfg_mtime: cfg_mtime(),
                cfg,
                mine,
                peer: placeholder_peer(),
                peer_file_name: String::new(),
                peer_known: false,
                connected: false,
                status_name: String::new(),
                rename_pending: None,
                layout,
                drag: None,
                drop: None,
                hover: Hot::None,
                press: Hot::None,
                tracking: false,
                edit: None,
                edit_text: String::new(),
                edit_orig: String::new(),
                active: false,
                draft_ip: None,
                draft_key: None,
                err_ip: None,
                err_key: None,
                err_name: false,
                sw,
                sw_t: [None; SW_N],
                page,
                page_from: page.nav_top(),
                page_t: None,
                slide: None,
                paused: false,
                pause_click: None,
                hk_capture: false,
                hk_bad: None,
                audio,
                audio_from: audio as f32,
                audio_t: None,
                flash: None,
                copied: None,
                popover: false,
                ips: lan_ips(),
                frozen: false,
                upd: config::StatusFile::default(),
                daemon: false,
                upd_click: None,
                spin0: Instant::now(),
            })
        });
        poll();

        let mut rc = RECT { left: 0, top: 0, right: scale_px(CLIENT_W, s), bottom: scale_px(CLIENT_H, s) };
        let _ = AdjustWindowRectExForDpi(&mut rc, style, false, WINDOW_EX_STYLE(0), dpi);
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut x, mut y) = (100, 100);
        if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            let wa = mi.rcWork;
            x = wa.left + ((wa.right - wa.left - ww) / 2).max(0);
            y = wa.top + ((wa.bottom - wa.top - wh) / 2).max(0);
        }
        let _ = SetWindowPos(hwnd, None, x, y, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);
        SetTimer(Some(hwnd), TIMER_POLL, 500, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        debug_state();
        refresh();

        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0).0;
            if r == 0 || r == -1 {
                break;
            }
            if (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN) && on_key(msg.hwnd, msg.wParam.0 as u16) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if let Some(app) = APP.with(|a| a.borrow_mut().take()) {
            let _ = DeleteDC(app.mdc);
            let _ = DeleteObject(app.brush_fill.into());
            let _ = DeleteObject(app.brush_name.into());
        }
        for ic in icons.into_iter().flatten() {
            let _ = DestroyIcon(ic);
        }
    }
}

fn debug_state() {
    if std::env::var_os("KMLINK_DEMO").is_some() {
        with_app(|a| {
            a.connected = true;
            a.daemon = true;
            a.status_name = "机械革命".into();
            a.peer_known = true;
            a.peer = vec![Mon { r: Rect::new(0, 0, 2560, 1600), dpi: Some(144), primary: true }];
            if a.cfg.peer.trim().is_empty() {
                a.cfg.peer = "192.168.1.118".into();
            }
            a.layout = Layout { side: Side::Left, offset: 416, scale: 1.0 };
        });
    }
    let Ok(v) = std::env::var("KMLINK_UI") else { return };
    let page = match v.as_str() {
        "popover" => Page::Conn,
        "hotkey" | "hotkey-bad" => Page::General,
        _ => Page::Space,
    };
    with_app(|a| {
        a.page = page;
        a.page_from = page.nav_top();
    });
    match v.as_str() {
        "hover" => {
            with_app(|a| {
                a.hover = Hot::NameLocal;
                a.frozen = true;
            });
        }
        "offhover" => {
            with_app(|a| {
                a.hover = Hot::NamePeerOff;
                a.frozen = true;
            });
        }
        "hotkey" | "hotkey-bad" => {
            with_app(|a| {
                a.hk_capture = true;
                if v == "hotkey-bad" {
                    a.hk_bad = Some(Instant::now() + Duration::from_secs(60));
                }
            });
        }
        "popover" => {
            with_app(|a| a.popover = true);
        }
        "drag" => {
            with_app(|a| {
                let g = a.layout_pos(&Layout { side: Side::Left, offset: 0, scale: a.layout.scale });
                let view = a.fit_view(a.layout_pos(&a.layout));
                let pos = (g.0 + 190.0, g.1 - 130.0);
                a.drag = Some(Drag { m0: (f32::NAN, f32::NAN), p0: pos, pos, view, active: true });
            });
        }
        "edit" => {
            activate(Field::LocalName);
            if let Some(h) = with_app(|a| a.edits[2]) {
                set_text(h, "工位电脑");
                unsafe {
                    SendMessageW(h, EM_SETSEL, Some(WPARAM(4)), Some(LPARAM(4)));
                }
            }
        }
        _ => {}
    }
}

fn on_key(target: HWND, vk: u16) -> bool {
    let Some((main, edits, editing, popover)) = with_app(|a| (a.hwnd, a.edits, a.edit, a.popover)) else { return false };
    let slot = edits.iter().position(|h| *h == target);
    if slot.is_none() && target == main && with_app(|a| a.hk_capture) == Some(true) {
        let vk = vk as u32;
        if vk == VK_ESCAPE.0 as u32 {
            with_app(|a| a.hk_capture = false);
        } else if hotkey_ok(vk) {
            with_app(|a| {
                a.hk_capture = false;
                a.hk_bad = None;
            });
            write_cfg(|c| c.input.hotkey_vk = vk);
        } else if !matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
            with_app(|a| a.hk_bad = Some(Instant::now()));
        }
        refresh();
        return true;
    }
    if slot.is_none() {
        if target == main {
            if vk == VK_ESCAPE.0 && popover {
                with_app(|a| a.popover = false);
                refresh();
                return true;
            }
            if vk == VK_TAB.0 && with_app(|a| a.page == Page::Conn) == Some(true) {
                activate(Field::Ip);
                return true;
            }
        }
        return false;
    }
    let Some(f) = editing else { return false };
    unsafe {
        if vk == VK_RETURN.0 {
            finish(f, true, true);
            return true;
        }
        if vk == VK_ESCAPE.0 {
            finish(f, false, false);
            return true;
        }
        if vk == VK_TAB.0 {
            match f {
                Field::Ip => activate(Field::Key),
                Field::Key => activate(Field::Ip),
                _ => finish(f, true, false),
            }
            return true;
        }
        if vk == b'A' as u16 && GetKeyState(VK_CONTROL.0 as i32) < 0 {
            SendMessageW(target, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            return true;
        }
    }
    false
}

fn activate(f: Field) {
    if let Some(cur) = with_app(|a| a.edit).flatten() {
        if cur == f {
            return;
        }
        finish(cur, true, false);
    }
    let Some(Some((h, text))) = with_app(|a| {
        if f == Field::PeerName && !a.connected {
            return None;
        }
        a.popover = false;
        let text = match f {
            Field::Ip => a.draft_ip.clone().unwrap_or_else(|| a.cfg.peer.trim().to_string()),
            Field::Key => a.draft_key.clone().unwrap_or_else(|| a.cfg.key.clone()),
            Field::LocalName => a.local_name(),
            Field::PeerName => {
                let n = a.peer_name();
                if a.peer_known || !a.status_name.is_empty() { n } else { String::new() }
            }
        };
        a.edit = Some(f);
        a.err_name = false;
        a.edit_text = text.clone();
        a.edit_orig = text.clone();
        Some((a.edits[f.slot()], text))
    }) else {
        return;
    };
    set_text(h, &text);
    refresh();
    unsafe {
        let _ = SetFocus(Some(h));
        SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }
}

fn write_cfg(f: impl FnOnce(&mut Config)) -> bool {
    let Some(fallback) = with_app(|a| a.cfg.clone()) else { return false };
    match config::update(&fallback, f) {
        Ok(c) => {
            with_app(|a| a.cfg = c);
            true
        }
        Err(e) => {
            crate::log!("设置窗口：保存失败 {e}");
            false
        }
    }
}

enum Outcome {
    Keep,
    Done,
    SetPeer(String),
    SetKey(String),
    SetName(String),
    Rename(String),
}

fn finish(f: Field, commit: bool, enter: bool) {
    let Some((h, main, ips)) = with_app(|a| (a.edits[f.slot()], a.hwnd, a.ips.clone())) else { return };
    let text = get_text(h);
    let Some(out) = with_app(|a| {
        if a.edit != Some(f) {
            return None;
        }
        let unchanged = edit_unchanged(f, &text, &a.edit_orig);
        let out = if !commit {
            match f {
                Field::Ip => {
                    a.draft_ip = None;
                    a.err_ip = None;
                }
                Field::Key => {
                    a.draft_key = None;
                    a.err_key = None;
                }
                _ => {}
            }
            Outcome::Done
        } else {
            match f {
                Field::Ip => {
                    let bad = if peer_ip(&text).is_err() {
                        Some("格式不对")
                    } else if is_own_addr(&text, &ips) {
                        Some("这是本机地址")
                    } else {
                        None
                    };
                    match bad {
                        None => {
                            a.draft_ip = None;
                            a.err_ip = None;
                            if unchanged { Outcome::Done } else { Outcome::SetPeer(text.trim().to_string()) }
                        }
                        Some(e) => {
                            a.err_ip = Some(e);
                            if enter {
                                Outcome::Keep
                            } else {
                                a.draft_ip = Some(text.trim().to_string());
                                Outcome::Done
                            }
                        }
                    }
                }
                Field::Key => {
                    let k: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                    if config::parse_key(&k).is_some() {
                        a.draft_key = None;
                        a.err_key = None;
                        if unchanged { Outcome::Done } else { Outcome::SetKey(k.to_ascii_lowercase()) }
                    } else {
                        a.err_key = Some("须为 64 位十六进制");
                        if enter {
                            Outcome::Keep
                        } else {
                            a.draft_key = Some(k);
                            Outcome::Done
                        }
                    }
                }
                Field::LocalName | Field::PeerName => match clean_name(&text) {
                    Some(n) if f == Field::LocalName => {
                        if unchanged || n == a.local_name() { Outcome::Done } else { Outcome::SetName(n) }
                    }
                    Some(n) => {
                        if !a.connected || unchanged || n == a.peer_name() { Outcome::Done } else { Outcome::Rename(n) }
                    }
                    None if enter => {
                        a.err_name = true;
                        Outcome::Keep
                    }
                    None => Outcome::Done,
                },
            }
        };
        if !matches!(out, Outcome::Keep) {
            a.edit = None;
            a.err_name = false;
        }
        Some(out)
    })
    .flatten() else {
        return;
    };
    match out {
        Outcome::Keep => {
            refresh();
            return;
        }
        Outcome::Done => {}
        Outcome::SetPeer(p) => {
            let same = with_app(|a| a.cfg.peer.trim() == p).unwrap_or(false);
            if !same {
                write_cfg(|c| c.peer = p);
            }
        }
        Outcome::SetKey(k) => {
            write_cfg(|c| c.key = k);
        }
        Outcome::SetName(n) => {
            if write_cfg(|c| c.name = n) {
                with_app(|a| a.flash = Some((Field::LocalName, Instant::now())));
            }
        }
        Outcome::Rename(n) => {
            if write_rename_peer(&n) {
                with_app(|a| {
                    a.rename_pending = Some((n, Instant::now()));
                    a.flash = Some((Field::PeerName, Instant::now()));
                });
            }
        }
    }
    unsafe {
        if windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == h {
            let _ = SetFocus(Some(main));
        }
    }
    refresh();
}

fn poll() {
    if std::env::var_os("KMLINK_DEMO").is_some() {
        return;
    }
    let (connected, status_name) = read_status();
    let mut daemon = sys::daemon_running();
    let mut upd = if daemon { config::load_status().unwrap_or_default() } else { config::StatusFile::default() };
    if let Ok(v) = std::env::var("KMLINK_UPD") {
        let (k, arg) = v.split_once(':').unwrap_or((v.as_str(), ""));
        daemon = true;
        upd.app = crate::update::VERSION.into();
        upd.peer_app = "0.1.0".into();
        upd.peer_upd = k != "solo";
        upd.upd = if k == "solo" {
            "avail".into()
        } else if k == "idle" {
            String::new()
        } else {
            k.into()
        };
        match k {
            "down" => upd.upd_pct = arg.parse().unwrap_or(0),
            "fail" => upd.upd_err = arg.into(),
            _ => upd.upd_ver = arg.into(),
        }
    }
    let peer = read_peer();
    let mt = cfg_mtime();
    let reload = with_app(|a| a.cfg_mtime != mt && a.drag.is_none() && a.drop.is_none()).unwrap_or(false);
    let new_cfg = if reload { Config::load() } else { None };
    let r = with_app(|a| {
        let before = (a.connected, a.status_name.clone(), a.peer_file_name.clone(), a.peer.clone(), a.rename_pending.is_some());
        let upd_before = (a.daemon, a.upd.clone(), a.upd_view());
        a.connected = connected;
        a.status_name = status_name;
        a.daemon = daemon;
        let was_paused = a.paused;
        a.paused = daemon && upd.paused;
        if a.pause_click.is_some_and(|(v, t)| v == a.paused || t.elapsed() > Duration::from_secs(3)) {
            a.pause_click = None;
        }
        let pause_changed = was_paused != a.paused;
        if upd.upd != a.upd.upd {
            a.upd_click = None;
        }
        a.upd = upd;
        let upd_changed = upd_before != (a.daemon, a.upd.clone(), a.upd_view());
        let busy = a.drag.is_some() || a.drop.is_some();
        if !busy {
            match peer {
                Some((n, ms)) => {
                    a.peer_file_name = n;
                    a.peer = ms;
                    a.peer_known = true;
                }
                None => {
                    a.peer_known = false;
                    a.peer = placeholder_peer();
                }
            }
        }
        if let Some((n, t0)) = &a.rename_pending
            && (t0.elapsed() > Duration::from_secs(10) || (a.connected && a.status_name == *n) || a.peer_file_name == *n)
        {
            a.rename_pending = None;
        }
        if reload {
            a.cfg_mtime = mt;
            if let Some(c) = new_cfg {
                let sw = App::sw_from(&c, c.autostart);
                a.set_audio(audio_seg_index(&c));
                for (i, s) in [Sw::Mouse, Sw::Kbd, Sw::Audio, Sw::Clip, Sw::Follow, Sw::Notify, Sw::Files, Sw::Autostart].into_iter().enumerate() {
                    a.set_sw(s, sw[i]);
                }
                let (speed, vol) = (a.cfg.input.speed, a.cfg.audio.volume);
                let slide = a.slide;
                let mut l = c.layout.layout;
                l.scale = sanitize_scale(l.scale);
                a.layout = l;
                a.cfg = c;
                match slide {
                    Some(Hot::Speed) => a.cfg.input.speed = speed,
                    Some(Hot::Volume) => a.cfg.audio.volume = vol,
                    _ => {}
                }
            }
        }
        let after = (a.connected, a.status_name.clone(), a.peer_file_name.clone(), a.peer.clone(), a.rename_pending.is_some());
        (a.edit == Some(Field::PeerName) && !a.connected, reload || before != after || upd_changed || pause_changed)
    });
    let Some((cancel, changed)) = r else { return };
    if cancel {
        finish(Field::PeerName, false, false);
    }
    if changed {
        refresh();
        ensure_anim();
    }
}

fn write_layout(l: Layout) {
    write_cfg(|c| apply_layout(c, &l));
}

fn on_scale(steps: i32) {
    let l = with_app(|a| {
        let mut l = a.layout;
        l.scale = step_scale(l.scale, steps);
        let pb = a.peer_desk().bounds();
        let (pw, ph) = (pb.w() as f64 * l.scale, pb.h() as f64 * l.scale);
        l.offset = clamp_offset(a.mine_desk().bounds(), l.side, pw, ph, l.offset);
        a.layout = l;
        l
    });
    if let Some(l) = l {
        write_layout(l);
    }
    refresh();
}

fn copy_text(owner: HWND, s: &str) -> bool {
    let w: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Some(text) = global_from(&w) else { return false };
        let history = global_from(&[0u16, 0]);
        let cloud = global_from(&[0u16, 0]);
        let mut opened = false;
        for i in 0..25 {
            if OpenClipboard(Some(owner)).is_ok() {
                opened = true;
                break;
            }
            if i < 24 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let mut ok = false;
        let mut left = [Some(text), history, cloud];
        if opened {
            if EmptyClipboard().is_ok() && SetClipboardData(CF_UNICODETEXT, Some(HANDLE(text.0))).is_ok() {
                ok = true;
                left[0] = None;
                for (i, name) in [(1, w!("CanIncludeInClipboardHistory")), (2, w!("CanUploadToCloudClipboard"))] {
                    let f = RegisterClipboardFormatW(name);
                    if let Some(h) = left[i]
                        && f != 0
                        && SetClipboardData(f, Some(HANDLE(h.0))).is_ok()
                    {
                        left[i] = None;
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

fn mouse_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32)
}

fn set_audio_mode(m: config::AudioMode) {
    write_cfg(|c| {
        c.audio.set_mode(m);
        c.audio.rev = config::next_rev(c.audio.rev);
        c.audio.rev_mode = Some(m);
    });
}

fn on_slide(h: Hot, x: f32, commit: bool) {
    let tr = if h == Hot::Speed { SPEED_TRACK } else { VOL_TRACK };
    let frac = slider_frac_of(tr, x);
    let v = with_app(|a| {
        match h {
            Hot::Speed => a.cfg.input.speed = speed_at(frac),
            Hot::Volume => a.cfg.audio.volume = volume_at(frac),
            _ => {}
        }
        (a.cfg.input.speed, a.cfg.audio.volume)
    });
    if let (Some((speed, vol)), true) = (v, commit) {
        match h {
            Hot::Speed => {
                write_cfg(|c| c.input.speed = speed);
            }
            Hot::Volume => {
                write_cfg(|c| c.audio.volume = vol);
            }
            _ => {}
        }
    }
    refresh();
}

fn on_click(hot: Hot) {
    let Some(main) = with_app(|a| a.hwnd) else { return };
    match hot {
        Hot::WinMin => unsafe {
            let _ = ShowWindow(main, SW_MINIMIZE);
            return;
        },
        Hot::WinClose => unsafe {
            let _ = PostMessageW(Some(main), WM_CLOSE, WPARAM(0), LPARAM(0));
            return;
        },
        Hot::Switch(s) => {
            let v = with_app(|a| {
                let v = !a.is_on(s);
                a.set_sw(s, v);
                (v, config::audio_slot_mode(a.audio + 1, a.cfg.me_one()))
            });
            if let Some((v, on_mode)) = v {
                match s {
                    Sw::Mouse => {
                        write_cfg(|c| {
                            c.share.mouse = v;
                            c.share.rev = config::next_rev(c.share.rev);
                        });
                    }
                    Sw::Kbd => {
                        write_cfg(|c| {
                            c.share.keyboard = v;
                            c.share.rev = config::next_rev(c.share.rev);
                        });
                    }
                    Sw::Audio => {
                        let m = if v { on_mode } else { config::AudioMode::Off };
                        set_audio_mode(m);
                    }
                    Sw::Clip => {
                        write_cfg(|c| c.clipboard.enabled = v);
                    }
                    Sw::Follow => {
                        write_cfg(|c| c.input.kbd_follow = v);
                    }
                    Sw::Notify => {
                        write_cfg(|c| c.clipboard.notify = v);
                    }
                    Sw::Files => {
                        write_cfg(|c| c.clipboard.files = v);
                    }
                    Sw::Autostart => {
                        sys::autostart_set(v);
                        let actual = sys::autostart_get().is_some();
                        if actual != v {
                            with_app(|a| a.set_sw(Sw::Autostart, actual));
                        }
                        write_cfg(|c| c.autostart = actual);
                    }
                }
            }
        }
        Hot::Nav(p) => {
            with_app(|a| a.go_page(p));
            if let Some(Some(f)) = with_app(|a| a.edit) {
                finish(f, true, false);
            }
        }
        Hot::Audio(k) => {
            let r = with_app(|a| {
                let changed = a.audio != k;
                a.set_audio(k);
                (changed, a.is_on(Sw::Audio), config::audio_slot_mode(k + 1, a.cfg.me_one()))
            });
            match r {
                Some((true, true, m)) => set_audio_mode(m),
                Some((true, false, m)) => {
                    write_cfg(|c| c.audio.last = m);
                }
                _ => {}
            }
        }
        Hot::Hotkey => {
            with_app(|a| {
                a.hk_capture = !a.hk_capture;
                a.hk_bad = None;
            });
            unsafe {
                let _ = SetFocus(Some(main));
            }
        }
        Hot::Pause => {
            let v = with_app(|a| {
                let v = !a.paused_now();
                a.pause_click = Some((v, Instant::now()));
                v
            });
            if let Some(v) = v {
                let cmd = if v { "pause" } else { "resume" };
                if let Err(e) = write_atomic("update_cmd.json", &config::update_cmd_json(cmd, config::now_ms())) {
                    crate::log!("设置窗口：写 update_cmd.json 失败 {e}");
                }
            }
        }
        Hot::Upd => {
            let cmd = with_app(|a| match a.upd_view() {
                UpdView::Avail(_) | UpdView::AvailSolo(_) => "update",
                _ => {
                    a.upd_click = Some(Instant::now());
                    "check"
                }
            });
            if let Some(cmd) = cmd {
                if let Err(e) = write_atomic("update_cmd.json", &config::update_cmd_json(cmd, config::now_ms())) {
                    crate::log!("设置窗口：写 update_cmd.json 失败 {e}");
                }
                refresh();
                ensure_anim();
            }
        }
        Hot::Minus => on_scale(-1),
        Hot::Plus => on_scale(1),
        Hot::CopyKey | Hot::CopyIp => {
            let t = with_app(|a| if hot == Hot::CopyKey { a.cfg.key.clone() } else { a.ips.first().cloned().unwrap_or_default() });
            if let Some(t) = t
                && !t.is_empty()
            {
                if copy_text(main, &t) {
                    with_app(|a| a.copied = Some((hot, Instant::now())));
                } else {
                    crate::log!("设置窗口：复制到剪贴板失败");
                }
            }
        }
        Hot::NewKey => {
            with_app(|a| a.popover = !a.popover);
        }
        Hot::PopCancel => {
            with_app(|a| a.popover = false);
        }
        Hot::PopOk => {
            with_app(|a| {
                a.popover = false;
                a.draft_key = None;
                a.err_key = None;
            });
            write_cfg(|c| c.key = config::new_key_hex());
        }
        _ => {}
    }
    refresh();
}

fn on_down(hwnd: HWND, x: f32, y: f32) {
    let Some((hot, editing, popover)) = with_app(|a| {
        a.press = Hot::None;
        let sc = scene(a);
        (hit(a, &sc, x, y), a.edit, a.popover)
    }) else {
        return;
    };
    if hot != Hot::Hotkey && with_app(|a| std::mem::replace(&mut a.hk_capture, false)) == Some(true) {
        refresh();
    }
    if let Some(f) = editing {
        let same = matches!((f, hot), (Field::Ip, Hot::Ip) | (Field::Key, Hot::Key));
        if !same {
            finish(f, true, false);
        }
    }
    unsafe {
        if windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() != hwnd && !matches!(hot, Hot::Ip | Hot::Key) {
            let _ = SetFocus(Some(hwnd));
        }
    }
    if popover && !matches!(hot, Hot::PopOk | Hot::PopCancel | Hot::Pop | Hot::NewKey) {
        with_app(|a| a.popover = false);
        refresh();
        return;
    }
    match hot {
        Hot::Peer | Hot::NamePeerOff => {
            let ok = with_app(|a| {
                let p = a.layout_pos(&a.layout);
                let view = a.fit_view(p);
                a.drag = Some(Drag { m0: (x, y), p0: p, pos: p, view, active: false });
            });
            if ok.is_some() {
                unsafe {
                    SetCapture(hwnd);
                }
            }
        }
        Hot::Speed | Hot::Volume => {
            if with_app(|a| a.slide = Some(hot)).is_some() {
                unsafe {
                    SetCapture(hwnd);
                }
                on_slide(hot, x, false);
            }
            return;
        }
        Hot::Ip => activate(Field::Ip),
        Hot::Key => activate(Field::Key),
        Hot::NameLocal => activate(Field::LocalName),
        Hot::NamePeer => activate(Field::PeerName),
        Hot::None | Hot::Pop => {}
        h => {
            if with_app(|a| a.press = h).is_some() {
                unsafe {
                    SetCapture(hwnd);
                }
            }
        }
    }
    refresh();
}

fn on_move(hwnd: HWND, x: f32, y: f32) {
    if let Some(Some(h)) = with_app(|a| a.slide) {
        on_slide(h, x, false);
        return;
    }
    let track = with_app(|a| {
        if let Some(d) = a.drag.as_mut() {
            if d.m0.0.is_nan() {
                return (false, true);
            }
            let (dx, dy) = (x - d.m0.0, y - d.m0.1);
            if !d.active && dx.abs().max(dy.abs()) < 3.0 {
                return (false, true);
            }
            d.active = true;
            let k = d.view.k;
            let mut pos = (d.p0.0 + dx as f64 / k, d.p0.1 + dy as f64 / k);
            let (pw, ph) = a.peer_wh();
            let v = a.drag.as_ref().map(|d| d.view).unwrap_or(View { k: 1.0, ox: 0.0, oy: 0.0 });
            let keep = |p: f64, len: f64, lo: f64, hi: f64, o: f64| {
                let x = o + p * v.k;
                let w = len * v.k;
                let nx = if w >= hi - lo { lo + (hi - lo - w) / 2.0 } else { x.clamp(lo, hi - w) };
                p + (nx - x) / v.k
            };
            pos.0 = keep(pos.0, pw, STAGE.x as f64 + 8.0, (STAGE.x + STAGE.w) as f64 - 8.0, v.ox);
            pos.1 = keep(pos.1, ph, STAGE.y as f64 + 8.0, AREA.y as f64 + AREA.h as f64 + 4.0, v.oy);
            if let Some(d) = a.drag.as_mut() {
                d.pos = pos;
            }
            a.hover = Hot::None;
            return (true, true);
        }
        if a.frozen {
            return (false, true);
        }
        let sc = scene(a);
        let h = hit(a, &sc, x, y);
        let changed = h != a.hover;
        a.hover = h;
        let need_track = !a.tracking;
        a.tracking = true;
        (changed, !need_track)
    });
    let Some((changed, tracked)) = track else { return };
    if !tracked {
        let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
        unsafe {
            let _ = TrackMouseEvent(&mut t);
        }
    }
    if changed {
        refresh();
    }
}

fn on_up(x: f32, y: f32) {
    if let Some(Some(h)) = with_app(|a| a.slide.take()) {
        unsafe {
            let _ = ReleaseCapture();
        }
        on_slide(h, x, true);
        return;
    }
    let r = with_app(|a| {
        if let Some(d) = a.drag.take() {
            if d.active {
                let (pw, ph) = a.peer_wh();
                let (side, offset) = snap(a.mine_desk().bounds(), pw, ph, d.pos.0, d.pos.1);
                a.layout.side = side;
                a.layout.offset = offset;
                a.drop = Some(DropAnim { from: d.pos, view0: d.view, t0: Instant::now() });
            }
            return (true, Hot::None, false);
        }
        let sc = scene(a);
        let h = hit(a, &sc, x, y);
        let pressed = std::mem::replace(&mut a.press, Hot::None);
        (false, if pressed == h { h } else { Hot::None }, pressed != Hot::None)
    });
    match r {
        Some((true, _, _)) => unsafe {
            let _ = ReleaseCapture();
            refresh();
        },
        Some((false, h, captured)) => {
            if captured {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            if h != Hot::None {
                on_click(h);
            }
        }
        _ => {}
    }
}

fn on_timer(hwnd: HWND, id: usize) {
    if id == TIMER_POLL {
        poll();
        return;
    }
    let r = with_app(|a| {
        let mut done = None;
        if let Some(d) = &a.drop
            && ms_since(d.t0) >= DROP_MS
        {
            a.drop = None;
            done = Some(a.layout);
        }
        if a.flash.is_some_and(|(_, t)| ms_since(t) > FLASH_MS + FADE_MS) {
            a.flash = None;
        }
        (done, a.animating())
    });
    let Some((done, anim)) = r else { return };
    if let Some(l) = done {
        write_layout(l);
        sync_edits();
    }
    if !anim {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_ANIM);
        }
    }
    invalidate(hwnd);
}

fn on_paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w > 0 && h > 0 && !hdc.is_invalid() {
            with_app(|a| {
                let mut surf = match a.surf.take() {
                    Some(s) if s.w == w && s.h == h => Some(s),
                    _ => Surface::new(w, h),
                };
                if let Some(sf) = surf.as_mut() {
                    let sc = scene(a);
                    render(sf, a, &sc);
                    sf.blit(hdc);
                }
                a.surf = surf;
            });
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

fn on_theme(hwnd: HWND) {
    let th = if system_dark() { DARK } else { LIGHT };
    let old = with_app(|a| {
        if a.th.dark == th.dark {
            return None;
        }
        a.th = th;
        a.bg_cache = None;
        let old = (a.brush_fill, a.brush_name);
        unsafe {
            a.brush_fill = CreateSolidBrush(th.edit_bg.colorref());
            a.brush_name = CreateSolidBrush(th.edit_name_bg.colorref());
        }
        Some((old, a.edits))
    })
    .flatten();
    if let Some(((b1, b2), edits)) = old {
        apply_dwm_frame(hwnd, &th);
        unsafe {
            for e in edits {
                let _ = InvalidateRect(Some(e), None, true);
            }
            let _ = DeleteObject(b1.into());
            let _ = DeleteObject(b2.into());
        }
        refresh();
    }
}

fn on_dpi(hwnd: HWND, dpi: u32, suggested: *const RECT) {
    let s = dpi as f32 / 96.0;
    let fonts = Fonts::new(s);
    let edits = with_app(|a| {
        a.s = s;
        a.bg_cache = None;
        a.edit_pos = [None; 3];
        let old = std::mem::replace(&mut a.fonts, fonts);
        let e = a.edits;
        let hf = [a.fonts.input.h, a.fonts.mono.h, a.fonts.name.h];
        (e, hf, old)
    });
    if let Some((edits, hf, old)) = edits {
        unsafe {
            for (e, f) in edits.iter().zip(hf) {
                SendMessageW(*e, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            }
        }
        drop(old);
    }
    unsafe {
        if !suggested.is_null() {
            let r = *suggested;
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
    refresh();
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let s = with_app(|a| a.s).unwrap_or(1.0);
        let logical = |lp: LPARAM| {
            let (x, y) = mouse_xy(lp);
            (x as f32 / s, y as f32 / s)
        };
        match msg {
            WM_NCHITTEST => {
                let (sx, sy) = mouse_xy(lp);
                let mut pt = POINT { x: sx, y: sy };
                let _ = ScreenToClient(hwnd, &mut pt);
                let (x, y) = (pt.x as f32 / s, pt.y as f32 / s);
                let is_cap = with_app(|a| {
                    if a.drag.is_some() || a.slide.is_some() || a.popover || a.edit.is_some() {
                        return false;
                    }
                    if y < 52.0 && x >= 76.0 {
                        let sc = scene(a);
                        return hit(a, &sc, x, y) == Hot::None;
                    }
                    false
                })
                .unwrap_or(false);
                if is_cap { LRESULT(HTCAPTION) } else { LRESULT(HTCLIENT as isize) }
            }
            WM_PAINT => {
                on_paint(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                if wp.0 != SIZE_MINIMIZED {
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = logical(lp);
                on_move(hwnd, x, y);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                let changed = with_app(|a| {
                    a.tracking = false;
                    std::mem::replace(&mut a.hover, Hot::None) != Hot::None
                });
                if changed == Some(true) {
                    refresh();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = logical(lp);
                on_down(hwnd, x, y);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = logical(lp);
                on_up(x, y);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                if let Some(Some(h)) = with_app(|a| a.slide.take()) {
                    let x = with_app(|a| match h {
                        Hot::Speed => SPEED_TRACK.x + SPEED_TRACK.w * speed_frac(a.cfg.input.speed),
                        _ => VOL_TRACK.x + VOL_TRACK.w * a.cfg.audio.volume,
                    });
                    if let Some(x) = x {
                        on_slide(h, x, true);
                    }
                }
                if with_app(|a| {
                    let pressed = std::mem::replace(&mut a.press, Hot::None) != Hot::None;
                    a.drag.take().is_some() || pressed
                })
                .unwrap_or(false)
                {
                    refresh();
                }
                LRESULT(0)
            }
            WM_SETCURSOR if HWND(wp.0 as *mut _) != hwnd => LRESULT(0),
            WM_SETCURSOR if (lp.0 as usize & 0xFFFF) == HTCLIENT => {
                let c = with_app(|a| {
                    if a.drag.as_ref().is_some_and(|d| d.active) {
                        return IDC_SIZEALL;
                    }
                    match a.hover {
                        Hot::NameLocal | Hot::NamePeer | Hot::Upd | Hot::Hotkey | Hot::Nav(_) | Hot::Pause | Hot::WinMin | Hot::WinClose
                        | Hot::Switch(_) | Hot::Audio(_) | Hot::Minus | Hot::Plus | Hot::CopyKey | Hot::NewKey | Hot::CopyIp
                        | Hot::PopOk | Hot::PopCancel => IDC_HAND,
                        Hot::Peer => IDC_SIZEALL,
                        Hot::Ip | Hot::Key => IDC_IBEAM,
                        _ => IDC_ARROW,
                    }
                })
                .unwrap_or(IDC_ARROW);
                let _ = SetCursor(LoadCursorW(None, c).ok());
                LRESULT(1)
            }
            WM_TIMER => {
                on_timer(hwnd, wp.0);
                LRESULT(0)
            }
            WM_ACTIVATE => {
                let on = (wp.0 & 0xFFFF) as u32 != WA_INACTIVE;
                let edit = with_app(|a| {
                    a.active = on;
                    a.edit.filter(|_| on).map(|f| a.edits[f.slot()])
                })
                .flatten();
                let r = DefWindowProcW(hwnd, msg, wp, lp);
                if let Some(h) = edit {
                    let _ = SetFocus(Some(h));
                }
                r
            }
            WM_COMMAND => {
                let id = (wp.0 & 0xFFFF) as i32;
                let code = ((wp.0 >> 16) & 0xFFFF) as u32;
                if let Some(slot) = EDIT_IDS.iter().position(|i| *i == id) {
                    let ctl = HWND(lp.0 as *mut _);
                    if code == EN_CHANGE {
                        let text = get_text(ctl);
                        let r = with_app(|a| {
                            let f = a.edit.filter(|f| f.slot() == slot)?;
                            match f {
                                Field::Ip => a.err_ip = None,
                                Field::Key => a.err_key = None,
                                _ => {
                                    a.err_name = false;
                                    a.edit_text = text;
                                }
                            }
                            Some(())
                        });
                        if r.flatten().is_some() {
                            refresh();
                        }
                    } else if code == EN_KILLFOCUS
                        && let Some((Some(f), active)) = with_app(|a| (a.edit.filter(|f| f.slot() == slot), a.active))
                    {
                        if active && GetForegroundWindow() == hwnd {
                            finish(f, true, false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wp.0 as *mut _);
                let ctl = HWND(lp.0 as *mut _);
                match with_app(|a| {
                    let name = ctl == a.edits[2];
                    (if name { a.th.edit_name_bg } else { a.th.edit_bg }, a.th.fg, if name { a.brush_name } else { a.brush_fill })
                }) {
                    Some((bg, fg, br)) => {
                        SetTextColor(hdc, fg.colorref());
                        SetBkColor(hdc, bg.colorref());
                        LRESULT(br.0 as isize)
                    }
                    None => DefWindowProcW(hwnd, msg, wp, lp),
                }
            }
            WM_DPICHANGED => {
                on_dpi(hwnd, (wp.0 & 0xFFFF) as u32, lp.0 as *const RECT);
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                let p = lp.0 as *const u16;
                if !p.is_null() && PCWSTR(p).to_string().is_ok_and(|s| s == "ImmersiveColorSet") {
                    on_theme(hwnd);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DISPLAYCHANGE => {
                let mine = local_monitors();
                with_app(|a| a.mine = mine);
                refresh();
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_CLOSE => {
                if let Some(Some(f)) = with_app(|a| a.edit) {
                    finish(f, true, false);
                }
                if let Some((true, l)) = with_app(|a| (a.drop.take().is_some(), a.layout)) {
                    write_layout(l);
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Point;

    #[test]
    fn audio_segments_hit_and_layout() {
        for k in 0..3 {
            let r = audio_seg(k);
            assert_eq!(audio_hit(r.cx()), k);
            assert_eq!(audio_hit(r.x + 0.5), k);
            assert_eq!(audio_hit(r.x + r.w - 0.5), k);
            assert!(AUDIO_SEG.contains(r.cx(), r.cy()));
        }
        assert_eq!(audio_hit(AUDIO_SEG.x), 0);
        assert_eq!(audio_hit(AUDIO_SEG.x + AUDIO_SEG.w - 0.1), 2);
        assert!(SHARE_CARDS[2].contains(AUDIO_SEG.x, AUDIO_SEG.y));
        assert!(SHARE_CARDS[2].contains(AUDIO_SEG.x + AUDIO_SEG.w - 1.0, AUDIO_SEG.y + AUDIO_SEG.h - 1.0));
        let mut c = Config::default();
        for num in [1, 2] {
            c.num = num;
            for k in 1..4 {
                c.audio.set_mode(config::audio_slot_mode(k, c.me_one()));
                assert_eq!(audio_seg_index(&c), k - 1);
            }
            c.audio.set_mode(config::AudioMode::Off);
            assert_eq!(audio_seg_index(&c), 2);
        }
    }

    #[test]
    fn page_layout_fits() {
        for w in PAGES.windows(2) {
            assert!(nav_rect(w[0]).y + nav_rect(w[0]).h <= nav_rect(w[1]).y);
        }
        for p in PAGES {
            let r = nav_rect(p);
            assert!(SIDEBAR.contains(r.x, r.y) && SIDEBAR.contains(r.x + r.w - 1.0, r.y + r.h - 1.0));
        }
        assert_eq!(Page::from_env("space"), Some(Page::Space));
        assert_eq!(Page::from_env("mouse"), Some(Page::Space));
        assert_eq!(Page::from_env("share"), Some(Page::Share));
        assert_eq!(Page::from_env("audio"), Some(Page::Share));
        assert_eq!(Page::from_env("conn"), Some(Page::Conn));
        assert_eq!(Page::from_env("general"), Some(Page::General));
        // 空间页
        assert!(STAGE.y + STAGE.h < TILE_Y && TILE_Y + TILE_H <= CLIENT_H - 10.0);
        assert!(AREA.x > STAGE.x && AREA.x + AREA.w < STAGE.x + STAGE.w && AREA.y + AREA.h < STEPPER.y);
        assert!((quick_tile(3).x + quick_tile(3).w - (CX + CW)).abs() < 0.5);
        // 共享页 2x2
        for c in SHARE_CARDS {
            assert!(c.x >= CX && c.x + c.w <= CX + CW + 0.5 && c.y + c.h <= CLIENT_H - 10.0);
        }
        // 连接页 & 弹窗
        assert!(CONN_STRIP.y + CONN_STRIP.h < CONN_CARD.y && CONN_CARD.y + CONN_CARD.h <= CLIENT_H);
        assert!(POP.y >= 48.0 && POP_OK.x + POP_OK.w <= POP.x + POP.w);
        assert!(KEY_BOX.x + KEY_BOX.w < COPY_KEY.x && NEW_KEY.x + NEW_KEY.w == CTL_R);
        // 滑杆与热键
        assert_eq!(speed_at(0.0), SPEED_MIN);
        assert_eq!(speed_at(1.0), SPEED_MAX);
        assert_eq!(speed_at(speed_frac(1.0)), 1.0);
        assert_eq!(volume_at(0.8), 0.8);
        assert_eq!(slider_frac_of(SPEED_TRACK, SPEED_TRACK.x - 50.0), 0.0);
        assert_eq!(slider_frac_of(SPEED_TRACK, SPEED_TRACK.x + SPEED_TRACK.w + 50.0), 1.0);
        assert_eq!(hotkey_name(0x91), "Scroll Lock");
        assert_eq!(hotkey_name(0x77), "F8");
        assert!(hotkey_ok(0x91) && hotkey_ok(0x13) && hotkey_ok(0x70) && hotkey_ok(0x87));
        assert!(!hotkey_ok(0x41) && !hotkey_ok(0x0D) && !hotkey_ok(0x20) && !hotkey_ok(0x1B) && !hotkey_ok(0xA2));
    }

    const ME: Rect = Rect::new(0, 0, 1920, 1080);

    #[test]
    fn snap_each_side() {
        assert_eq!(snap(ME, 1920.0, 1080.0, 2000.0, 100.0), (Side::Right, 100));
        assert_eq!(snap(ME, 1920.0, 1080.0, -2000.0, -50.0), (Side::Left, -50));
        assert_eq!(snap(ME, 1920.0, 1080.0, 300.0, -1200.0), (Side::Top, 300));
        assert_eq!(snap(ME, 1920.0, 1080.0, -100.0, 1150.0), (Side::Bottom, -100));
        assert_eq!(snap(ME, 1920.0, 1080.0, 500.0, 0.0), (Side::Right, 0));
        assert_eq!(snap(ME, 1920.0, 1080.0, 2400.0, 900.0).0, Side::Right);
        assert_eq!(snap(ME, 1920.0, 1080.0, 1000.0, 1500.0).0, Side::Bottom);
    }

    #[test]
    fn snap_nonzero_origin() {
        let me = Rect::new(-1920, -200, 1920, 1080);
        assert_eq!(snap(me, 1920.0, 1080.0, 2000.0, 0.0), (Side::Right, 200));
        assert_eq!(snap(me, 1920.0, 1080.0, -1500.0, -1500.0), (Side::Top, 420));
    }

    #[test]
    fn snap_clamps_to_shared_edge() {
        assert_eq!(snap(ME, 1920.0, 1080.0, 6000.0, 3000.0), (Side::Right, 1079));
        assert_eq!(snap(ME, 1920.0, 1080.0, 2000.0, -1070.0), (Side::Right, -1070));
        assert_eq!(clamp_offset(ME, Side::Right, 1920.0, 1080.0, -5000), -1079);
        assert_eq!(clamp_offset(ME, Side::Bottom, 1920.0, 1080.0, 9999), 1919);
        assert_eq!(clamp_offset(ME, Side::Top, 1920.0, 1080.0, -9999), -1919);
        assert_eq!(clamp_offset(ME, Side::Left, 1920.0, 1079.5, -5000), -1079);
    }

    #[test]
    fn clamped_layout_still_crosses() {
        let a = Desk::new(vec![ME]);
        let b = Desk::new(vec![Rect::new(0, 0, 1920, 1080)]);
        let hi = Layout { side: Side::Right, offset: clamp_offset(ME, Side::Right, 1920.0, 1080.0, 9999), scale: 1.0 };
        assert!(hi.exit_to_peer(&a, &b, Point::new(1919, 1079)).is_some());
        let lo = Layout { side: Side::Right, offset: clamp_offset(ME, Side::Right, 1920.0, 1080.0, -9999), scale: 1.0 };
        assert!(lo.exit_to_peer(&a, &b, Point::new(1919, 0)).is_some());
    }

    #[test]
    fn snap_with_scale() {
        assert_eq!(snap(ME, 3840.0, 2160.0, 1950.0, -500.0), (Side::Right, -500));
        assert_eq!(snap(ME, 3840.0, 2160.0, 3000.0, -2300.0), (Side::Right, -2159));
        assert_eq!(snap(ME, 960.0, 540.0, -1000.0, 300.0), (Side::Left, 300));
        assert_eq!(snap(ME, 960.0, 540.0, -1500.0, 1300.0), (Side::Left, 1079));
        assert_eq!(snap(ME, 960.0, 540.0, 100.0, -600.0), (Side::Top, 100));
    }

    #[test]
    fn scale_steps() {
        assert_eq!(step_scale(1.0, 1), 1.05);
        assert_eq!(step_scale(1.0, -1), 0.95);
        assert_eq!(step_scale(0.25, -1), 0.25);
        assert_eq!(step_scale(4.0, 1), 4.0);
        assert_eq!(step_scale(1.02, 0), 1.0);
        assert_eq!(step_scale(f64::NAN, 1), 1.05);
        let mut s = 1.0;
        for _ in 0..20 {
            s = step_scale(s, 1);
        }
        assert_eq!(s, 2.0);
    }

    #[test]
    fn layout_write_only_when_changed() {
        let l0 = Layout { side: Side::Right, offset: 0, scale: 1.0 };
        assert!(!layout_changed(&l0, &l0));
        assert!(layout_changed(&l0, &Layout { offset: 1, ..l0 }));
        assert!(layout_changed(&l0, &Layout { side: Side::Left, ..l0 }));
        assert!(layout_changed(&l0, &Layout { scale: 1.05, ..l0 }));
        let theirs = Layout { side: Side::Left, offset: 200, scale: 1.0 };
        let mut c = Config::default();
        c.layout.layout = theirs;
        c.layout.rev = 123;
        apply_layout(&mut c, &theirs);
        assert_eq!(c.layout.layout, theirs);
        assert_eq!(c.layout.rev, 123);
        let mine = Layout { side: Side::Bottom, offset: -10, scale: 1.0 };
        let far = config::now_ms() + 10_000_000;
        c.layout.rev = far;
        apply_layout(&mut c, &mine);
        assert_eq!(c.layout.layout, mine);
        assert_eq!(c.layout.rev, far + 1);
    }

    #[test]
    fn own_addr() {
        let ips = vec!["192.168.1.5".to_string()];
        assert!(is_own_addr("192.168.1.5", &ips));
        assert!(is_own_addr(" 192.168.1.5:47900 ", &ips));
        assert!(is_own_addr("127.0.0.1", &ips));
        assert!(is_own_addr("localhost:1", &ips));
        assert!(!is_own_addr("192.168.1.6", &ips));
        assert!(!is_own_addr("", &ips));
        assert!(!is_own_addr("pc-b", &ips));
        assert!(is_own_addr("::1", &ips));
        assert!(is_own_addr("[::1]", &ips));
        assert!(is_own_addr("[::1]:47900", &ips));
        assert!(is_own_addr("::", &ips));
        assert!(is_own_addr("0.0.0.0", &ips));
        assert!(is_own_addr("::ffff:127.0.0.1", &ips));
        assert!(is_own_addr("[::ffff:192.168.1.5]:9", &ips));
        assert!(!is_own_addr("fe80::1", &ips));
        assert!(!is_own_addr("[2001:db8::1]:47900", &ips));
    }

    #[test]
    fn peer_addr_format() {
        let ok = |s: &str| peer_ip(s).is_ok();
        assert_eq!(peer_ip(""), Ok(None));
        assert_eq!(peer_ip("   "), Ok(None));
        assert_eq!(peer_ip(" 10.0.0.2 "), Ok(Some("10.0.0.2".parse().unwrap())));
        assert!(ok("10.0.0.2:47900"));
        assert!(ok("10.0.0.2:1"));
        assert!(ok("10.0.0.2:65535"));
        assert!(ok("fe80::1"));
        assert!(ok("[fe80::1]"));
        assert!(ok("[::1]:9"));
        assert!(!ok("10.0.0.2:0"));
        assert!(!ok("10.0.0.2:65536"));
        assert!(!ok("10.0.0.2:"));
        assert!(!ok("10.0.0.2:abc"));
        assert!(!ok("10.0.0"));
        assert!(!ok("10.0.0.256"));
        assert!(!ok("[::1]:0"));
        assert!(ok("::1:9"));
        assert!(ok("pc-b"));
        assert!(ok("DESKTOP-5KP5N07:47900"));
        assert!(ok("pc-b.local"));
        assert!(!ok("pc-b:0"));
        assert!(!ok("pc b"));
        assert!(!ok("-pc"));
        assert!(ok("localhost:47900"));
        assert!(!ok("http://10.0.0.2"));
    }

    #[test]
    fn status_texts() {
        assert_eq!(status_text(&Layout { side: Side::Right, offset: 120, scale: 1.0 }), "在本机右侧 · 下移 120 像素");
        assert_eq!(status_text(&Layout { side: Side::Left, offset: 0, scale: 1.0 }), "在本机左侧 · 对齐");
        assert_eq!(status_text(&Layout { side: Side::Left, offset: -30, scale: 1.0 }), "在本机左侧 · 上移 30 像素");
        assert_eq!(status_text(&Layout { side: Side::Top, offset: 5, scale: 1.0 }), "在本机上方 · 右移 5 像素");
        assert_eq!(status_text(&Layout { side: Side::Bottom, offset: -7, scale: 1.0 }), "在本机下方 · 左移 7 像素");
    }

    #[test]
    fn names() {
        assert_eq!(clean_name("  书房台式 ").as_deref(), Some("书房台式"));
        assert_eq!(clean_name("   "), None);
        assert_eq!(clean_name(""), None);
        assert_eq!(clean_name(&"字".repeat(16)).as_deref(), Some("字".repeat(16).as_str()));
        assert_eq!(clean_name(&"字".repeat(17)), None);
        assert_eq!(clean_name("a\tb"), None);
    }

    #[test]
    fn unchanged_edit() {
        assert!(edit_unchanged(Field::LocalName, " 书房 ", "书房"));
        assert!(edit_unchanged(Field::PeerName, "WiFi电脑", "WiFi电脑 "));
        assert!(!edit_unchanged(Field::LocalName, "书房2", "书房"));
        assert!(edit_unchanged(Field::PeerName, "  ", ""));
        assert!(!edit_unchanged(Field::LocalName, "", "书房"));
        assert!(edit_unchanged(Field::Ip, " 192.168.1.5 ", "192.168.1.5"));
        assert!(!edit_unchanged(Field::Ip, "192.168.1.6", "192.168.1.5"));
        assert!(edit_unchanged(Field::Ip, "1.2.3", "1.2.3"));
        let k = "982e0241".repeat(8);
        assert!(edit_unchanged(Field::Key, &format!(" {} {} ", &k[..32].to_uppercase(), &k[32..]), &k));
        assert!(!edit_unchanged(Field::Key, &"0".repeat(64), &k));
    }

    #[test]
    fn key_display() {
        let k = "982e0241aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa2895a8b";
        assert_eq!(short_key(k), "982e0241…2895a8b");
        assert_eq!(short_key("abc"), "abc");
    }

    #[test]
    fn lan_filter() {
        assert!(usable_lan_ip("192.168.1.8".parse().unwrap()));
        assert!(usable_lan_ip("10.200.96.48".parse().unwrap()));
        assert!(!usable_lan_ip("127.0.0.1".parse().unwrap()));
        assert!(!usable_lan_ip("169.254.3.4".parse().unwrap()));
        assert!(!usable_lan_ip("198.18.0.1".parse().unwrap()));
        assert!(!usable_lan_ip("198.19.255.1".parse().unwrap()));
        assert!(usable_lan_ip("198.20.0.1".parse().unwrap()));
        assert!(!usable_lan_ip("0.0.0.0".parse().unwrap()));
    }

    #[test]
    fn resolution_text() {
        let r = Rect::new(0, 0, 3840, 2160);
        assert_eq!(res_text(&r, Some(144)), "3840×2160 · 150%");
        assert_eq!(res_text(&r, Some(96)), "3840×2160 · 100%");
        assert_eq!(res_text(&r, None), "3840×2160");
    }

    #[test]
    fn peer_file() {
        let (n, ms) = parse_peer(r#"{"name":"WiFi电脑","monitors":[{"l":0,"t":0,"r":2560,"b":1600}],"dpis":[144]}"#).unwrap();
        assert_eq!(n, "WiFi电脑");
        assert_eq!(ms.len(), 1);
        assert_eq!(ms[0].dpi, Some(144));
        assert!(ms[0].primary);
        let (_, ms) = parse_peer(r#"{"name":"b","monitors":[{"l":-1920,"t":0,"r":0,"b":1080},{"l":0,"t":0,"r":2560,"b":1440}]}"#).unwrap();
        assert_eq!(ms[0].dpi, None);
        assert!(!ms[0].primary && ms[1].primary);
        let (_, ms) = parse_peer(r#"{"name":"b","monitors":[{"l":0,"t":0,"r":10,"b":10},{"l":10,"t":0,"r":20,"b":10}],"dpis":[120]}"#).unwrap();
        assert_eq!((ms[0].dpi, ms[1].dpi), (Some(120), None));
        assert!(parse_peer(r#"{"name":"b","monitors":[]}"#).is_none());
        assert!(parse_peer("garbage").is_none());
    }

    #[test]
    fn status_file() {
        let s = r#"{"pid":1234,"connected":true,"peer_name":"WiFi电脑","peer_addr":"10.0.0.2:47900","paused":false,"t":1}"#;
        assert_eq!(parse_status(s), Some((1234, true, "WiFi电脑".to_string())));
        assert_eq!(parse_status(r#"{"pid":5,"connected":false}"#), Some((5, false, String::new())));
        assert_eq!(parse_status("{}"), None);
        assert!(!pid_alive(0));
        assert!(pid_alive(std::process::id()));
    }

    #[test]
    fn contacts() {
        let mine = [Rect::new(0, 0, 3840, 2160)];
        let peer = [(-2560.0, 416.0, 0.0, 2016.0)];
        let (line, segs) = contact_segments(&mine, &peer, peer[0], Side::Left);
        assert_eq!(line, 0.0);
        assert_eq!(segs, vec![(416.0, 2016.0)]);
        let mine = [Rect::new(0, 0, 3840, 2160), Rect::new(3840, 540, 5760, 1620)];
        let peer = [(5760.0, 0.0, 8320.0, 1600.0)];
        let (line, segs) = contact_segments(&mine, &peer, peer[0], Side::Right);
        assert_eq!(line, 5760.0);
        assert_eq!(segs, vec![(540.0, 1600.0)]);
        let mine = [Rect::new(0, 0, 100, 100)];
        let peer = [(200.0, 100.0, 300.0, 200.0)];
        assert!(contact_segments(&mine, &peer, peer[0], Side::Bottom).1.is_empty());
    }

    #[test]
    fn adjacency_and_primary() {
        let a = Rect::new(0, 0, 100, 100);
        let b = Rect::new(100, 20, 200, 80);
        assert_eq!(adjacent(&a, &[a, b]), [false, false, true, false]);
        assert_eq!(adjacent(&b, &[a, b]), [true, false, false, false]);
        let mut ms = vec![Mon { r: b, dpi: None, primary: false }, Mon { r: a, dpi: None, primary: false }];
        fix_primary(&mut ms);
        assert!(!ms[0].primary && ms[1].primary);
    }
}
