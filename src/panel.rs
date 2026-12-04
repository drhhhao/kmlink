//! 托盘控制中心（296px 3D 光学液态玻璃版；设计稿 设计\kmlink-3D液态玻璃\4-托盘控制中心-3D水晶玻璃版.png）。
//!
//! 右键点托盘图标打开（左键打开设置窗口），弹在图标正上方（任务栏在上面时弹在下方），离任务栏 12。
//! 主体宽 296（R22 厚水晶壳，四周留投影与焦散余量），从上到下：
//!   1. 头部：状态光学徽标（已连接 翡翠 / 已暂停 琥珀 / 等待连接 灰）+ 标题 + 副标，右侧 3D 暂停 / 继续 / 待命 按钮；
//!   2. 2×2 物理凹凸纵深磁贴：鼠标 / 键盘 / 声音 / 剪贴板（开 = 凸起 3D 水晶 + 翡翠/琥珀光珠，关/离线 = 内凹蚀刻槽）；
//!   3. 声音开着时展开 3D 路由卡片：“声音在 1 | 2 | 两台”（黑曜石/白玉 3D 分段胶囊）；
//!   4. 更新卡片（检查更新 / 正在检查… / 已是最新 / 新版 x + 一键更新 / 正在更新 / 正在重启 / 更新失败 重试）；
//!   5. 底部并排双 3D 按钮：“设置 ›” 与 “退出”。
//!
//! 渲染：WS_EX_LAYERED + UpdateLayeredWindow（与 island.rs 同源）。弹出前先截窗口背后桌面（按最大展开高度一次截足，
//! 后续开/关声音引起高度变化时只裁剪缓存，无闪烁、不截到自己），再由 glass.rs 逐像素 SDF 折射渲染 3D 玻璃，
//! 叠绘 Painter 锐利字体与矢量图标，最后 pack_layered_rrect 打包预乘 BGRA 推送。
//!
//! 跑在 desktop 线程。点了的动作放进队列（`take_cmds`），叫醒 desktop 的消息循环去做。

use crate::glass::{self, BoxSpec, Canvas, Tier};
use crate::settings::{Icon, icon};
use crate::ui::{Font, Painter, Rgba, Seg, Surface, hex, hexa};
use std::cell::RefCell;
use std::time::Instant;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW, RegisterClassW, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, ULW_ALPHA,
    UpdateLayeredWindow, WA_INACTIVE, WM_ACTIVATE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_SETCURSOR,
    WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_SPIN: usize = 1;
/// 没抢到前台时的兜底：前台窗口换了（用户点了别处）就关
const TIMER_FG: usize = 2;

/// 面板上显示的东西（desktop 每次打开 / 状态变了时给）。
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub connected: bool,
    pub paused: bool,
    pub peer_name: String,
    /// 声音：第几档（0 关 / 1 / 2 / 3 两台）；关着时打开用哪档（1～3）；“声音在”下面的灰字（在哪台放）
    pub audio: usize,
    pub audio_last: usize,
    pub audio_hint: String,
    /// 鼠标、键盘、剪贴板开关
    pub mouse: bool,
    pub kbd: bool,
    pub clip: bool,
    pub upd: crate::update::State,
    /// 对方连着且支持一键更新
    pub peer_upd: bool,
}

/// 用户在面板上点的动作。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    Pause(bool),
    Mouse(bool),
    Kbd(bool),
    /// 声音第几档（0 = 关）
    Audio(usize),
    Clip(bool),
    Check,
    Update,
    Settings,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hot {
    None,
    Pause,
    /// 2×2 磁贴：0 鼠标 / 1 键盘 / 2 声音 / 3 剪贴板
    Block(usize),
    /// 声音路由分段：0="1" / 1="2" / 2="两台"
    Seg(usize),
    UpdRow,
    UpdBtn,
    Settings,
    Quit,
}

// ───────────────────────── 布局常量（逻辑像素） ─────────────────────────

/// 3D 水晶主体宽度与圆角
const W: f32 = 296.0;
const SHELL_R: f32 = 22.0;
/// 分层窗口四周留白（容纳悬浮投影与焦散光池，避免裁边）
const OX: f32 = 18.0;
const OY: f32 = 14.0;
const PAD_R: f32 = 18.0;
const PAD_B: f32 = 26.0;
/// 截屏底图预留的最大主体高度（展开声音行 + 更新大行也完全包住）
const MAX_BODY_H: f32 = 440.0;

const IN: f32 = 14.0;
const GAP_Y: f32 = 9.0;
const TILE_GAP: f32 = 8.0;
const HEAD_H: f32 = 40.0;
const TILE_H: f32 = 66.0;
const AUDIO_H: f32 = 52.0;
const UPD_H: f32 = 50.0;
const FOOT_H: f32 = 34.0;
const SEG_H: f32 = 28.0;
const SEG_W: f32 = 42.0;
/// 离任务栏的距离
const TASKBAR_GAP: f32 = 12.0;

#[derive(Clone, Copy, Debug)]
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
    fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
}

/// 各块的位置（逻辑像素，分层窗口客户区坐标：主体起点在 OX, OY）。
struct Lay {
    shell: R,
    head: R,
    pause: R,
    blocks: [R; 4],
    audio: Option<R>,
    seg_well: R,
    segs: [R; 3],
    upd: R,
    upd_btn: Option<R>,
    settings: R,
    quit: R,
    body_h: f32,
}

struct Theme {
    dark: bool,
    fg: Rgba,
    fg2: Rgba,
    fg3: Rgba,
    emerald: Rgba,
    emerald_rgb: [f32; 3],
    amber: Rgba,
    amber_rgb: [f32; 3],
    seg_on_fg: Rgba,
    badge_fg: Rgba,
    muted_dot: Rgba,
}

const LIGHT: Theme = Theme {
    dark: false,
    fg: hex(0x0B0D12),
    fg2: hex(0x2D3646),
    fg3: hex(0x525E73),
    emerald: hex(0x047857),
    emerald_rgb: [0.06, 0.72, 0.50],
    amber: hex(0xB45309),
    amber_rgb: [0.95, 0.62, 0.08],
    seg_on_fg: hex(0xF8FAFC),
    badge_fg: hex(0xFFFFFF),
    muted_dot: hexa(0x364052, 0.34),
};

const DARK: Theme = Theme {
    dark: true,
    fg: hex(0xF7F9FC),
    fg2: hex(0xCFD8E8),
    fg3: hex(0x9AA8BE),
    emerald: hex(0x34D399),
    emerald_rgb: [0.16, 0.88, 0.58],
    amber: hex(0xFBBF24),
    amber_rgb: [0.98, 0.72, 0.16],
    seg_on_fg: hex(0x090C12),
    badge_fg: hex(0xFFFFFF),
    muted_dot: hexa(0xB0BDD2, 0.28),
};

struct Fonts {
    title: Font,
    sub: Font,
    tile: Font,
    tile_sub: Font,
    row: Font,
    btn: Font,
    seg: Font,
    seg_on: Font,
    mono: Font,
    badge: Font,
}

impl Fonts {
    fn new(s: f32) -> Fonts {
        Fonts {
            title: Font::ui_smooth(14.0, 700, s),
            sub: Font::ui_smooth(11.0, 500, s),
            tile: Font::ui_smooth(12.5, 700, s),
            tile_sub: Font::ui_smooth(10.5, 500, s),
            row: Font::ui_smooth(12.5, 700, s),
            btn: Font::ui_smooth(12.0, 600, s),
            seg: Font::ui_smooth(11.5, 500, s),
            seg_on: Font::ui_smooth(11.5, 700, s),
            mono: Font::mono_smooth(10.5, 500, s),
            badge: Font::ui_smooth(11.0, 700, s),
        }
    }
}

/// 缓存玻璃层的键（不因 spin 动画帧失效，只在视觉状态变化时重算 3D SDF 玻璃）。
#[derive(Clone, PartialEq, Eq)]
struct GlassKey {
    connected: bool,
    paused: bool,
    mouse: bool,
    kbd: bool,
    audio: usize,
    clip: bool,
    upd_kind: u8,
    peer_upd: bool,
    hot: Hot,
    press: Hot,
    w: i32,
    h: i32,
}

impl GlassKey {
    fn from(v: &View, hot: Hot, press: Hot, w: i32, h: i32) -> GlassKey {
        use crate::update::State as U;
        let upd_kind = match v.upd {
            U::Idle => 0,
            U::Checking => 1,
            U::Latest => 2,
            U::Updated(_) => 3,
            U::Available(_) => 4,
            U::Downloading(_, _) => 5,
            U::Restarting(_) => 6,
            U::Failed(_) => 7,
        };
        GlassKey {
            connected: v.connected,
            paused: v.paused,
            mouse: v.mouse,
            kbd: v.kbd,
            audio: v.audio,
            clip: v.clip,
            upd_kind,
            peer_upd: v.peer_upd,
            hot,
            press,
            w,
            h,
        }
    }
}

/// 弹出前截取的覆盖完整可能高度的桌面背景条带。
struct BgStrip {
    x: i32,
    y: i32,
    canvas: Canvas,
}

struct Panel {
    hwnd: HWND,
    s: f32,
    view: View,
    th: &'static Theme,
    fonts: Fonts,
    hot: Hot,
    press: Hot,
    tracking: bool,
    spin0: Instant,
    /// 物理像素：分层窗口左上、宽高
    rect: (i32, i32, i32, i32),
    /// 弹出的锚点（托盘图标矩形，物理像素）
    anchor: RECT,
    /// 弹出前截取的桌面背景
    bg: BgStrip,
    /// 3D 玻璃层缓存（spin 动画无需重复跑 SDF）
    glass_cache: Option<(GlassKey, Canvas)>,
    /// 打开后的前台窗口（没抢到前台时是别人的窗口）
    fg0: HWND,
}

thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
    static CMDS: RefCell<Vec<Cmd>> = const { RefCell::new(Vec::new()) };
    /// 上次因失去激活而关掉的时间：紧接着的托盘点击不再立刻打开（点图标 = 开关）
    static CLOSED_AT: RefCell<Option<Instant>> = const { RefCell::new(None) };
    /// 调试截图（panel-demo）：不因失去激活而关
    static DEMO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 叫醒 desktop 消息循环的窗口（PostMessage WM_APP_WAKE）。
static WAKE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub fn set_wake(hwnd: isize) {
    WAKE.store(hwnd, std::sync::atomic::Ordering::Relaxed);
}

/// 取走用户点的动作。
pub fn take_cmds() -> Vec<Cmd> {
    CMDS.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

pub fn is_open() -> bool {
    PANEL.with(|p| p.try_borrow().map(|g| g.is_some()).unwrap_or(true))
}

/// 托盘图标被点了：开着就关，关着就开（刚因为点图标失去激活而关掉的，不再打开）。
pub fn toggle(anchor: RECT, view: View) {
    if is_open() {
        close();
        return;
    }
    if CLOSED_AT.with(|c| c.borrow().is_some_and(|t| t.elapsed().as_millis() < 300)) {
        return;
    }
    open(anchor, view);
}

/// 状态变了：开着就刷新。
pub fn refresh(view: View) {
    let h = PANEL.with(|p| {
        let Ok(mut g) = p.try_borrow_mut() else {
            return None;
        };
        let pn = g.as_mut()?;
        if pn.view == view {
            return None;
        }
        pn.view = view;
        Some(pn.hwnd)
    });
    if let Some(h) = h {
        relayout(h);
    }
}

pub fn close() {
    let h = PANEL.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.take()).map(|pn| pn.hwnd));
    if let Some(h) = h {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

fn system_dark() -> bool {
    if let Ok(t) = std::env::var("KMLINK_THEME") {
        if t.eq_ignore_ascii_case("dark") {
            return true;
        }
        if t.eq_ignore_ascii_case("light") {
            return false;
        }
    }
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v: u32 = 1;
    let mut n = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut n),
        )
    };
    r.is_ok() && v == 0
}

fn fallback_strip(w: i32, h: i32, dark: bool) -> Canvas {
    let (wu, hu) = (w.max(1) as usize, h.max(1) as usize);
    let mut c = Canvas::new(wu, hu);
    let (top, bot) = if dark { ([0.08, 0.10, 0.14], [0.13, 0.16, 0.22]) } else { ([0.86, 0.89, 0.93], [0.92, 0.94, 0.96]) };
    let denom = (hu.saturating_sub(1)).max(1) as f32;
    for y in 0..hu {
        let t = y as f32 / denom;
        let p = [
            top[0] + (bot[0] - top[0]) * t,
            top[1] + (bot[1] - top[1]) * t,
            top[2] + (bot[2] - top[2]) * t,
        ];
        c.rgb[y * wu..(y + 1) * wu].fill(p);
    }
    c
}

/// 根据锚点和主体高度计算分层窗口物理坐标 `(win_x, win_y, win_w, win_h)` 以及是否贴底向上弹。
fn compute_rect(anchor: RECT, work: RECT, body_h: f32, s: f32) -> ((i32, i32, i32, i32), bool) {
    let body_w_px = (W * s).round() as i32;
    let body_h_px = (body_h * s).round() as i32;
    let gap = (TASKBAR_GAP * s).round() as i32;
    let cx = (anchor.left + anchor.right) / 2;
    let body_x = (cx - body_w_px / 2).clamp(work.left + gap, (work.right - gap - body_w_px).max(work.left + gap));
    let (body_y, pop_up) = if anchor.top >= work.bottom - 2 {
        (work.bottom - gap - body_h_px, true)
    } else if anchor.bottom <= work.top + 2 {
        (work.top + gap, false)
    } else {
        ((anchor.top - gap - body_h_px).clamp(work.top + gap, work.bottom - gap - body_h_px), true)
    };
    let ox = (OX * s).round() as i32;
    let oy = (OY * s).round() as i32;
    let win_w = ((W + OX + PAD_R) * s).round() as i32;
    let win_h = ((body_h + OY + PAD_B) * s).round() as i32;
    ((body_x - ox, body_y - oy, win_w, win_h), pop_up)
}

fn open(anchor: RECT, view: View) {
    let (s, work) = monitor_at(anchor);
    let th: &'static Theme = if system_dark() { &DARK } else { &LIGHT };
    let fonts = Fonts::new(s);
    // 先算一次初始高度并按最大可能高度截屏（窗口尚未显示，绝不会截到自己）
    let init_h = Surface::new(1, 1)
        .map(|probe| {
            let measure = |f: &Font, t: &str| crate::ui::text_w(probe.dc(), f, s, t);
            layout(&view, &fonts, &measure).body_h
        })
        .unwrap_or(320.0);
    let ((win_x, win_y, win_w, win_h), pop_up) = compute_rect(anchor, work, init_h, s);
    let strip_h = ((MAX_BODY_H + OY + PAD_B) * s).round() as i32;
    let strip_y = if pop_up { (win_y + win_h - strip_h).min(win_y) } else { win_y };
    let canvas = Canvas::capture_screen(win_x, strip_y, win_w, strip_h).unwrap_or_else(|| fallback_strip(win_w, strip_h, th.dark));
    let bg = BgStrip { x: win_x, y: strip_y, canvas };

    let Some(hwnd) = create_window() else {
        return;
    };
    let pn = Panel {
        hwnd,
        s,
        view,
        th,
        fonts,
        hot: Hot::None,
        press: Hot::None,
        tracking: false,
        spin0: Instant::now(),
        rect: (win_x, win_y, win_w, win_h),
        anchor,
        bg,
        glass_cache: None,
        fg0: HWND::default(),
    };
    PANEL.with(|p| *p.borrow_mut() = Some(pn));
    // 先推首帧透明分层位图再 ShowWindow，零白闪
    relayout(hwnd);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(hwnd);
        let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        PANEL.with(|p| {
            if let Ok(mut g) = p.try_borrow_mut()
                && let Some(pn) = g.as_mut()
            {
                pn.fg0 = fg;
            }
        });
        if fg != hwnd {
            SetTimer(Some(hwnd), TIMER_FG, 150, None);
        }
    }
}

/// 图标所在显示器的缩放和工作区。
fn monitor_at(anchor: RECT) -> (f32, RECT) {
    unsafe {
        let p = POINT { x: (anchor.left + anchor.right) / 2, y: (anchor.top + anchor.bottom) / 2 };
        let mon = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let s = if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 { dx as f32 / 96.0 } else { 1.0 };
        (s.clamp(0.5, 4.0), mi.rcWork)
    }
}

fn create_window() -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let class = w!("kmlink-panel");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        let _ = RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class,
            w!("kmlink"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()
    }
}

// ───────────────────────── 布局与命中 ─────────────────────────

fn layout(v: &View, f: &Fonts, measure: &dyn Fn(&Font, &str) -> f32) -> Lay {
    let ix = OX + IN;
    let iw = W - 2.0 * IN;
    let mut y = OY + IN;

    // 1. 头部
    let head = R::new(ix, y, iw, HEAD_H);
    let pause_w = if !v.connected && !v.paused {
        (measure(&f.btn, "待命") + 22.0).max(48.0)
    } else {
        let t = if v.paused { "继续" } else { "暂停" };
        (measure(&f.btn, t) + 34.0).max(64.0)
    };
    let pause = R::new(ix + iw - pause_w, head.cy() - 14.0, pause_w, 28.0);
    y += HEAD_H + GAP_Y;

    // 2. 2×2 物理凹凸纵深磁贴：鼠标 / 键盘 / 声音 / 剪贴板
    let tw = (iw - TILE_GAP) / 2.0;
    let blocks = [
        R::new(ix, y, tw, TILE_H),
        R::new(ix + tw + TILE_GAP, y, tw, TILE_H),
        R::new(ix, y + TILE_H + TILE_GAP, tw, TILE_H),
        R::new(ix + tw + TILE_GAP, y + TILE_H + TILE_GAP, tw, TILE_H),
    ];
    y += TILE_H * 2.0 + TILE_GAP + GAP_Y;

    // 3. 声音路由卡片（仅声音开启时显示）
    let audio_r = R::new(ix, y, iw, AUDIO_H);
    let well_w = SEG_W * 3.0 + 6.0;
    let seg_well = R::new(ix + iw - 10.0 - well_w, audio_r.cy() - SEG_H / 2.0, well_w, SEG_H);
    let segs = [0, 1, 2].map(|k| R::new(seg_well.x + 3.0 + SEG_W * k as f32, seg_well.y + 3.0, SEG_W, SEG_H - 6.0));
    let audio = (v.audio != 0).then_some(audio_r);
    if audio.is_some() {
        y += AUDIO_H + GAP_Y;
    }

    // 4. 更新卡片
    let upd = R::new(ix, y, iw, UPD_H);
    let upd_btn = match upd_button(v) {
        Some(t) => {
            let bw = (measure(&f.btn, t) + 24.0).max(52.0);
            Some(R::new(upd.x + upd.w - 10.0 - bw, upd.cy() - 14.0, bw, 28.0))
        }
        None if matches!(
            v.upd,
            crate::update::State::Idle | crate::update::State::Latest | crate::update::State::Updated(_)
        ) =>
        {
            Some(R::new(upd.x + upd.w - 10.0 - 30.0, upd.cy() - 14.0, 30.0, 28.0))
        }
        None => None,
    };
    y += UPD_H + GAP_Y;

    // 5. 底部双 3D 按钮：设置 › / 退出
    let settings = R::new(ix, y, tw, FOOT_H);
    let quit = R::new(ix + tw + TILE_GAP, y, tw, FOOT_H);
    y += FOOT_H + IN;

    let body_h = y - OY;
    let shell = R::new(OX, OY, W, body_h);
    Lay {
        shell,
        head,
        pause,
        blocks,
        audio,
        seg_well,
        segs,
        upd,
        upd_btn,
        settings,
        quit,
        body_h,
    }
}

/// 更新行右边的文字按钮（无文字按钮返回 None）。
fn upd_button(v: &View) -> Option<&'static str> {
    use crate::update::State as U;
    match v.upd {
        U::Available(_) if v.peer_upd || !v.connected => Some("更新"),
        U::Available(_) => Some("更新本机"),
        U::Failed(_) => Some("重试"),
        _ => None,
    }
}

fn hit(l: &Lay, v: &View, x: f32, y: f32) -> Hot {
    if !l.shell.contains(x, y) {
        return Hot::None;
    }
    if l.pause.contains(x, y) && (v.connected || v.paused) {
        return Hot::Pause;
    }
    for (k, r) in l.blocks.iter().enumerate() {
        if r.contains(x, y) {
            return Hot::Block(k);
        }
    }
    if l.audio.is_some() {
        for (k, r) in l.segs.iter().enumerate() {
            if r.contains(x, y) {
                return Hot::Seg(k);
            }
        }
    }
    if let Some(b) = l.upd_btn
        && b.contains(x, y)
    {
        return if upd_button(v).is_some() { Hot::UpdBtn } else { Hot::UpdRow };
    }
    if l.upd.contains(x, y)
        && matches!(
            v.upd,
            crate::update::State::Idle | crate::update::State::Latest | crate::update::State::Updated(_)
        )
    {
        return Hot::UpdRow;
    }
    if l.settings.contains(x, y) {
        return Hot::Settings;
    }
    if l.quit.contains(x, y) {
        return Hot::Quit;
    }
    Hot::None
}

fn relayout(h: HWND) {
    let ok = PANEL.with(|p| {
        let Ok(mut g) = p.try_borrow_mut() else {
            return false;
        };
        let Some(pn) = g.as_mut() else { return false };
        let Some(probe) = Surface::new(1, 1) else { return false };
        let s = pn.s;
        let measure = |f: &Font, t: &str| crate::ui::text_w(probe.dc(), f, s, t);
        let l = layout(&pn.view, &pn.fonts, &measure);
        let (_, work) = monitor_at(pn.anchor);
        let (rect, _) = compute_rect(pn.anchor, work, l.body_h, s);
        pn.rect = rect;
        true
    });
    if ok {
        push_layered(h);
        ensure_spin(h);
    }
}

fn spinning(v: &View) -> bool {
    matches!(v.upd, crate::update::State::Checking | crate::update::State::Restarting(_))
}

fn ensure_spin(h: HWND) {
    let spin = PANEL.with(|p| p.try_borrow().ok().and_then(|g| g.as_ref().map(|pn| spinning(&pn.view)))).unwrap_or(false);
    unsafe {
        if spin {
            SetTimer(Some(h), TIMER_SPIN, 33, None);
        } else {
            let _ = KillTimer(Some(h), TIMER_SPIN);
        }
    }
}

// ───────────────────────── 3D 光学液态玻璃渲染与分层推送 ─────────────────────────

/// 从弹出前截取的背景条带裁剪当前窗口对应的矩形。
fn crop_bg(strip: &BgStrip, wx: i32, wy: i32, ww: i32, wh: i32) -> Canvas {
    let (w, h) = (ww.max(1) as usize, wh.max(1) as usize);
    let mut out = Canvas::new(w, h);
    let sw = strip.canvas.w as i32;
    let sh = strip.canvas.h as i32;
    let dx = wx - strip.x;
    let dy = wy - strip.y;
    for y in 0..h {
        let sy = (dy + y as i32).clamp(0, sh - 1) as usize;
        for x in 0..w {
            let sx = (dx + x as i32).clamp(0, sw - 1) as usize;
            out.rgb[y * w + x] = strip.canvas.rgb[sy * strip.canvas.w + sx];
        }
    }
    out
}

/// 采样主体区域背后的平均桌面亮度（0..1），供浅/深色液态玻璃自适应底光保护，防止文字掉对比度。
fn sample_bg_lum(c: &Canvas, shell: R, s: f32) -> f32 {
    let x0 = ((shell.x * s).round() as usize).min(c.w.saturating_sub(1));
    let y0 = ((shell.y * s).round() as usize).min(c.h.saturating_sub(1));
    let x1 = (((shell.x + shell.w) * s).round() as usize).min(c.w).max(x0 + 1);
    let y1 = (((shell.y + shell.h) * s).round() as usize).min(c.h).max(y0 + 1);
    let step = ((x1 - x0) / 24).max(1);
    let mut sum = 0.0f32;
    let mut n = 0usize;
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let p = c.rgb[y * c.w + x];
            sum += p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722;
            n += 1;
            x += step;
        }
        y += step;
    }
    if n == 0 { 0.5 } else { sum / n as f32 }
}

/// 渲染所有 3D 液态玻璃组件（壳体、磁贴、路由卡、更新卡、按钮与发光状态珠）。
fn render_glass(pn: &Panel, l: &Lay, ww: i32, wh: i32) -> Canvas {
    let dark = pn.th.dark;
    let s = pn.s;
    let v = &pn.view;
    let hot = pn.hot;
    let press = pn.press;
    let (wx, wy, _, _) = pn.rect;
    let mut c = crop_bg(&pn.bg, wx, wy, ww, wh);
    let bg_lum = sample_bg_lum(&c, l.shell, s);
    // 自适应玻璃底光补偿（仿 macOS 26 Tahoe Liquid Glass）：
    // 浅色面板浮在深色窗口上时抬高珠光雾透度，深色面板浮在纯白网页上时抬高黑曜石雾透度，
    // 保留边缘 3D 折射与双弧菲涅尔高光的同时，确保任何桌面背景下文字对比度 ≥ 7:1。
    let light_boost = if !dark { ((0.72 - bg_lum) / 0.58).clamp(0.0, 1.0) } else { 0.0 };
    let dark_boost = if dark { ((bg_lum - 0.28) / 0.58).clamp(0.0, 1.0) } else { 0.0 };

    // Pass 1: 296px R22 外层 3D 厚水晶壳（pack_layered_rrect 负责壳外阴影与透明羽化）
    let mut shell_spec = BoxSpec::new(l.shell.x, l.shell.y, l.shell.w, l.shell.h, SHELL_R, Tier::Popover).no_caustic();
    if light_boost > 0.01 {
        shell_spec = shell_spec.tint([0.95, 0.97, 0.99], 0.14 + 0.64 * light_boost);
    } else if dark_boost > 0.01 {
        shell_spec = shell_spec.tint([0.05, 0.07, 0.11], 0.20 + 0.62 * dark_boost);
    }
    glass::render_box(&mut c, shell_spec, dark, s);

    // 1. 头部：状态徽标 + 右侧暂停/继续/待命按钮
    let ib = R::new(l.head.x, l.head.cy() - 17.0, 34.0, 34.0);
    let badge_spec = if !v.connected {
        BoxSpec::new(ib.x, ib.y, ib.w, ib.h, 10.0, Tier::TileOff)
    } else if v.paused {
        BoxSpec::new(ib.x, ib.y, ib.w, ib.h, 10.0, Tier::BtnEmerald).tint([0.92, 0.56, 0.06], if dark { 0.72 } else { 0.84 })
    } else {
        BoxSpec::new(ib.x, ib.y, ib.w, ib.h, 10.0, Tier::BtnEmerald)
    };
    glass::render_box(&mut c, badge_spec, dark, s);

    let pb = l.pause;
    let pause_tier = if !v.connected && !v.paused {
        Tier::Well
    } else if v.paused {
        Tier::BtnEmerald
    } else {
        Tier::Btn
    };
    let mut pspec = BoxSpec::new(pb.x, pb.y, pb.w, pb.h, 10.0, pause_tier);
    if !dark && light_boost > 0.01 && matches!(pause_tier, Tier::Btn) {
        pspec = pspec.tint([0.99, 0.995, 1.0], 0.14 + 0.36 * light_boost);
    }
    if hot == Hot::Pause && (v.connected || v.paused) {
        pspec = pspec.tint(if v.paused { [0.10, 0.78, 0.55] } else if dark { [0.22, 0.27, 0.36] } else { [1.0, 1.0, 1.0] }, if v.paused { 0.72 } else { 0.34 });
    }
    glass::render_box(&mut c, pspec, dark, s);

    // 2. 2×2 物理凹凸纵深磁贴
    let flags = [v.mouse, v.kbd, v.audio != 0, v.clip];
    for (k, &on) in flags.iter().enumerate() {
        let r = l.blocks[k];
        let active = v.connected && on;
        let tier = if active { Tier::TileOn } else { Tier::TileOff };
        let mut spec = BoxSpec::new(r.x, r.y, r.w, r.h, 15.0, tier);
        if !dark && light_boost > 0.01 {
            if active {
                spec = spec.tint([0.99, 0.995, 1.0], 0.16 + 0.42 * light_boost);
            } else {
                spec = spec.tint([0.84, 0.87, 0.91], 0.14 + 0.24 * light_boost);
            }
        }
        if hot == Hot::Block(k) {
            if active {
                spec = spec.tint(if dark { [0.16, 0.21, 0.30] } else { [1.0, 1.0, 1.0] }, if dark { 0.26 } else { 0.36 + 0.30 * light_boost });
            } else {
                spec = spec.tint(if dark { [0.14, 0.17, 0.24] } else { [0.92, 0.94, 0.97] }, if dark { 0.24 } else { 0.28 + 0.22 * light_boost });
            }
        }
        if press == Hot::Block(k) {
            spec = spec.no_caustic();
        }
        glass::render_box(&mut c, spec, dark, s);
        if active {
            let dot_rgb = if v.paused { pn.th.amber_rgb } else { pn.th.emerald_rgb };
            glass::paint_glow_dot(&mut c, r.x + r.w - 14.0, r.y + 15.0, 3.2, dot_rgb, 5.8, if dark { 0.58 } else { 0.42 }, s);
        }
    }

    // 3. 声音路由卡片（声音开着才画）
    if let Some(a) = l.audio {
        let mut card_spec = BoxSpec::new(a.x, a.y, a.w, a.h, 14.0, Tier::Card);
        if !dark && light_boost > 0.01 {
            card_spec = card_spec.tint([0.98, 0.99, 1.0], 0.16 + 0.36 * light_boost);
        }
        glass::render_box(&mut c, card_spec, dark, s);
        glass::render_box(&mut c, BoxSpec::new(l.seg_well.x, l.seg_well.y, l.seg_well.w, l.seg_well.h, 10.0, Tier::Well), dark, s);
        for k in 0..3 {
            let r = l.segs[k];
            if k + 1 == v.audio {
                glass::render_box(&mut c, BoxSpec::new(r.x, r.y, r.w, r.h, 7.5, Tier::SegOn), dark, s);
            } else if hot == Hot::Seg(k) {
                glass::render_box(&mut c, BoxSpec::new(r.x, r.y, r.w, r.h, 7.5, Tier::Btn).no_caustic(), dark, s);
            }
        }
    }

    // 4. 更新卡片
    let u = l.upd;
    let mut u_spec = BoxSpec::new(u.x, u.y, u.w, u.h, 14.0, Tier::Card);
    if !dark && light_boost > 0.01 {
        u_spec = u_spec.tint([0.98, 0.99, 1.0], 0.16 + 0.36 * light_boost);
    }
    if hot == Hot::UpdRow {
        u_spec = u_spec.tint(if dark { [0.15, 0.19, 0.27] } else { [1.0, 1.0, 1.0] }, if dark { 0.24 } else { 0.30 + 0.30 * light_boost });
    }
    glass::render_box(&mut c, u_spec, dark, s);

    if let Some(b) = l.upd_btn {
        let is_avail = matches!(v.upd, crate::update::State::Available(_));
        let tier = if is_avail { Tier::BtnEmerald } else { Tier::Btn };
        let mut bs = BoxSpec::new(b.x, b.y, b.w, b.h, 9.5, tier);
        if !is_avail && !dark && light_boost > 0.01 {
            bs = bs.tint([0.99, 0.995, 1.0], 0.16 + 0.34 * light_boost);
        }
        if hot == Hot::UpdBtn || (hot == Hot::UpdRow && !is_avail) {
            bs = bs.tint(if is_avail { [0.10, 0.78, 0.55] } else if dark { [0.22, 0.27, 0.36] } else { [1.0, 1.0, 1.0] }, if is_avail { 0.76 } else { 0.34 + 0.26 * light_boost });
        }
        glass::render_box(&mut c, bs, dark, s);
    }

    // 5. 底部双 3D 按钮：设置 / 退出
    for (r, tag) in [(l.settings, Hot::Settings), (l.quit, Hot::Quit)] {
        let mut bs = BoxSpec::new(r.x, r.y, r.w, r.h, 11.0, Tier::Btn);
        if !dark && light_boost > 0.01 {
            bs = bs.tint([0.99, 0.995, 1.0], 0.16 + 0.36 * light_boost);
        }
        if hot == tag {
            bs = bs.tint(if dark { [0.22, 0.27, 0.36] } else { [1.0, 1.0, 1.0] }, if dark { 0.26 } else { 0.34 + 0.26 * light_boost });
        }
        glass::render_box(&mut c, bs, dark, s);
    }

    c
}

fn draw_foreground(p: &mut Painter, pn: &Panel, l: &Lay) {
    use crate::update::State as U;
    let th = pn.th;
    let f = &pn.fonts;
    let v = &pn.view;

    // 1. 头部：状态图标 + 标题/副标 + 暂停/继续/待命按钮
    let ib = R::new(l.head.x, l.head.cy() - 17.0, 34.0, 34.0);
    icon(p, Icon::Link, ib.cx(), ib.cy(), 17.0, 2.0, if v.connected { th.badge_fg } else { th.fg2 });
    let tx = ib.x + ib.w + 10.0;
    let title = if !v.connected {
        "等待连接"
    } else if v.paused {
        "已暂停"
    } else {
        "已连接"
    };
    p.text_mid(tx, l.head.cy() - 8.0, title, &f.title, th.fg);
    let sub: String = if !v.connected {
        "寻找对方中".into()
    } else if v.paused {
        "暂不跨屏".into()
    } else if v.peer_name.trim().is_empty() {
        "对方".into()
    } else {
        v.peer_name.chars().take(12).collect()
    };
    p.text_mid(tx, l.head.cy() + 9.0, &sub, &f.sub, th.fg2);

    let pb = l.pause;
    if !v.connected && !v.paused {
        let w = p.measure(&f.btn, "待命");
        p.text_mid(pb.cx() - w / 2.0, pb.cy(), "待命", &f.btn, th.fg3);
    } else {
        let fg = if v.paused { th.badge_fg } else { th.fg };
        let label = if v.paused { "继续" } else { "暂停" };
        let tw = p.measure(&f.btn, label);
        let total = 12.0 + 4.0 + tw;
        let sx = pb.cx() - total / 2.0;
        icon(p, if v.paused { Icon::Play } else { Icon::Pause }, sx + 6.0, pb.cy(), 12.0, 1.9, fg);
        p.text_mid(sx + 16.0, pb.cy(), label, &f.btn, fg);
    }

    // 2. 2×2 物理凹凸纵深磁贴
    let audio_sub = match v.audio {
        1 => "1 号放",
        2 => "2 号放",
        3 => "两台放",
        _ => "已关闭",
    };
    let tiles: [(Icon, &str, &str, bool); 4] = [
        (Icon::Mouse, "鼠标", if v.mouse { "跨屏移动" } else { "已关闭" }, v.mouse),
        (Icon::Keyboard, "键盘", if v.kbd { "跟随光标" } else { "已关闭" }, v.kbd),
        (Icon::Speaker, "声音", audio_sub, v.audio != 0),
        (Icon::Clipboard, "剪贴板", if v.clip { "文字与文件" } else { "已关闭" }, v.clip),
    ];
    for (k, (ic, name, on_sub, on)) in tiles.into_iter().enumerate() {
        let r = l.blocks[k];
        let active = v.connected && on;
        let ic_col = if active { th.fg } else { th.fg3 };
        let nm_col = if active { th.fg } else { th.fg2 };
        let sb_col = if active { th.fg2 } else { th.fg3 };
        icon(p, ic, r.x + 19.0, r.y + 17.0, 16.0, 1.85, ic_col);
        if !active {
            // 关态/待连接状态小凹点
            p.circle(r.x + r.w - 14.0, r.y + 15.0, 3.0, th.muted_dot);
        }
        p.text_mid(r.x + 12.0, r.y + 38.0, name, &f.tile, nm_col);
        let sub_text = if !v.connected {
            if on { "待连接" } else { "已关闭" }
        } else {
            on_sub
        };
        p.text_mid(r.x + 12.0, r.y + 53.5, sub_text, &f.tile_sub, sb_col);
    }

    // 3. 声音路由卡片（声音开着才画）
    if let Some(a) = l.audio {
        p.text_mid(a.x + 12.0, a.cy() - 8.0, "声音在", &f.row, th.fg);
        let hint = if !v.connected {
            "连上后生效".to_string()
        } else if !v.audio_hint.trim().is_empty() {
            v.audio_hint.chars().take(8).collect()
        } else {
            match v.audio {
                1 => "全在 1 号放".into(),
                2 => "全在 2 号放".into(),
                _ => "两台都放".into(),
            }
        };
        p.text_mid(a.x + 12.0, a.cy() + 9.0, &hint, &f.tile_sub, th.fg2);
        for (k, label) in ["1", "2", "两台"].iter().enumerate() {
            let r = l.segs[k];
            let on = k + 1 == v.audio;
            let ft = if on { &f.seg_on } else { &f.seg };
            let col = if on { th.seg_on_fg } else { th.fg2 };
            let w = p.measure(ft, label);
            p.text_mid(r.cx() - w / 2.0, r.cy(), label, ft, col);
        }
    }

    // 4. 更新卡片
    let u = l.upd;
    let ver = format!("v{}", crate::update::VERSION);
    let spin_at = |p: &mut Painter, cx: f32, cy: f32| {
        let a0 = pn.spin0.elapsed().as_secs_f32() * std::f32::consts::TAU * 1.25;
        p.stroke(&[Seg::Arc(cx, cy, 6.2, a0, a0 + 4.2)], 1.8, th.fg2);
    };
    match &v.upd {
        U::Idle => {
            p.text_mid(u.x + 12.0, u.cy() - 8.0, "检查更新", &f.row, th.fg);
            p.text_mid(u.x + 12.0, u.cy() + 9.0, &ver, &f.mono, th.fg2);
            if let Some(b) = l.upd_btn {
                icon(p, Icon::Refresh, b.cx(), b.cy(), 14.0, 1.85, th.fg);
            }
        }
        U::Checking => {
            p.text_mid(u.x + 12.0, u.cy() - 8.0, "正在检查…", &f.row, th.fg);
            p.text_mid(u.x + 12.0, u.cy() + 9.0, &ver, &f.mono, th.fg2);
            spin_at(p, u.x + u.w - 22.0, u.cy());
        }
        U::Latest | U::Updated(_) => {
            let top = match &v.upd {
                U::Updated(nv) => format!("已更新到 {nv}"),
                _ => "检查更新".into(),
            };
            let bot = match &v.upd {
                U::Updated(_) => "已是最新".into(),
                _ => format!("{ver} · 已是最新"),
            };
            p.text_mid(u.x + 12.0, u.cy() - 8.0, &top, &f.row, th.fg);
            p.text_mid(u.x + 12.0, u.cy() + 9.0, &bot, &f.mono, th.fg2);
            if let Some(b) = l.upd_btn {
                icon(p, Icon::Refresh, b.cx(), b.cy(), 14.0, 1.85, th.fg);
            }
        }
        U::Available(nv) => {
            let pill_t = format!("新版 {nv}");
            let pw = p.measure(&f.badge, &pill_t) + 14.0;
            let px = u.x + 11.0;
            let py = u.cy() - 10.5;
            p.rrect(px, py, pw, 21.0, 7.5, th.emerald.alpha(if th.dark { 0.24 } else { 0.14 }));
            p.ring(px, py, pw, 21.0, 7.5, -0.5, 0.5, th.emerald.alpha(0.36));
            p.text_mid(px + 7.0, u.cy(), &pill_t, &f.badge, th.emerald);
            let sub = if v.peer_upd || !v.connected { "可一键更新" } else { "对方需手动" };
            p.text_mid(px + pw + 7.0, u.cy(), sub, &f.tile_sub, th.fg2);
            if let (Some(b), Some(t)) = (l.upd_btn, upd_button(v)) {
                let w = p.measure(&f.btn, t);
                p.text_mid(b.cx() - w / 2.0, b.cy(), t, &f.btn, th.badge_fg);
            }
        }
        U::Downloading(_, pct) => {
            let (cx, cy) = (u.x + 22.0, u.cy());
            p.stroke(&[Seg::Arc(cx, cy, 8.0, 0.0, std::f32::consts::TAU)], 2.2, th.emerald.alpha(0.24));
            let a0 = -std::f32::consts::FRAC_PI_2;
            let a1 = a0 + std::f32::consts::TAU * (*pct as f32 / 100.0).max(0.02);
            p.stroke(&[Seg::Arc(cx, cy, 8.0, a0, a1)], 2.2, th.emerald);
            p.text_mid(u.x + 38.0, u.cy() - 8.0, &format!("正在更新 {pct}%"), &f.row, th.fg);
            p.text_mid(u.x + 38.0, u.cy() + 9.0, "两台短暂断开", &f.tile_sub, th.fg2);
        }
        U::Restarting(_) => {
            spin_at(p, u.x + 22.0, u.cy());
            p.text_mid(u.x + 38.0, u.cy() - 8.0, "正在重启", &f.row, th.fg);
            p.text_mid(u.x + 38.0, u.cy() + 9.0, "马上自动重连", &f.tile_sub, th.fg2);
        }
        U::Failed(e) => {
            let short: String = e.split('（').next().unwrap_or("").trim().chars().take(10).collect();
            let sub = if short.is_empty() { "稍后再试" } else { short.as_str() };
            p.text_mid(u.x + 12.0, u.cy() - 8.0, "更新失败", &f.row, th.amber);
            p.text_mid(u.x + 12.0, u.cy() + 9.0, sub, &f.tile_sub, th.fg2);
            if let (Some(b), Some(t)) = (l.upd_btn, upd_button(v)) {
                let w = p.measure(&f.btn, t);
                p.text_mid(b.cx() - w / 2.0, b.cy(), t, &f.btn, th.fg);
            }
        }
    }

    // 5. 底部双按钮：设置 › / 退出
    let sr = l.settings;
    p.text_mid(sr.x + 13.0, sr.cy(), "设置", &f.btn, th.fg);
    let (cx, cy) = (sr.x + sr.w - 13.0, sr.cy());
    p.stroke(&[Seg::Line(cx - 3.2, cy - 4.0, cx + 0.5, cy), Seg::Line(cx - 3.2, cy + 4.0, cx + 0.5, cy)], 1.6, th.fg2);

    let qr = l.quit;
    let qw = p.measure(&f.btn, "退出");
    let qtotal = 14.0 + 5.0 + qw;
    let qx = qr.cx() - qtotal / 2.0;
    icon(p, Icon::Power, qx + 7.0, qr.cy(), 13.5, 1.85, th.fg);
    p.text_mid(qx + 19.0, qr.cy(), "退出", &f.btn, th.fg);
}

fn push_layered(h: HWND) {
    PANEL.with(|p| {
        let Ok(mut g) = p.try_borrow_mut() else { return };
        let Some(pn) = g.as_mut() else { return };
        let (wx, wy, ww, wh) = pn.rect;
        if ww <= 0 || wh <= 0 {
            return;
        }
        let Some(mut surf) = Surface::new(ww, wh) else { return };
        let l = {
            let s = pn.s;
            let measure = |f: &Font, t: &str| crate::ui::text_w(surf.dc(), f, s, t);
            layout(&pn.view, &pn.fonts, &measure)
        };
        let key = GlassKey::from(&pn.view, pn.hot, pn.press, ww, wh);
        let glass_canvas = match &pn.glass_cache {
            Some((k, c)) if *k == key => c.clone(),
            _ => {
                let c = render_glass(pn, &l, ww, wh);
                pn.glass_cache = Some((key, c.clone()));
                c
            }
        };
        let mut final_canvas = Canvas::new(ww as usize, wh as usize);
        {
            let mut pt = Painter::new(&mut surf, pn.s);
            pt.copy_from_rgb(&glass_canvas.rgb, glass_canvas.w, glass_canvas.h);
            draw_foreground(&mut pt, pn, &l);
            pt.read_to_rgb(&mut final_canvas.rgb, final_canvas.w, final_canvas.h);
        }
        glass::pack_layered_rrect(
            &final_canvas,
            l.shell.x,
            l.shell.y,
            l.shell.w,
            l.shell.h,
            SHELL_R,
            pn.th.dark,
            pn.s,
            surf.pixels(),
        );
        let pt_pos = POINT { x: wx, y: wy };
        let size = SIZE { cx: ww, cy: wh };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let _ = UpdateLayeredWindow(h, None, Some(&pt_pos), Some(&size), Some(surf.dc()), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        }
    });
}

// ───────────────────────── 调试演示 ─────────────────────────

/// 调试截图：`kmlink panel-demo <状态>` 单独弹出面板（不用主程序），停 secs 秒。
/// 状态：idle / checking / latest / avail / paused-avail / solo / down / restart / fail / done / paused / off / offline。
pub fn demo(state: &str, secs: u64) {
    use crate::update::State as U;
    let mut v = View {
        connected: true,
        paused: false,
        peer_name: "机械革命".into(),
        audio: 1,
        audio_last: 1,
        audio_hint: "全在 1 号放".into(),
        mouse: true,
        kbd: true,
        clip: false,
        upd: U::Latest,
        peer_upd: true,
    };
    match state {
        "idle" => {
            v.upd = U::Latest;
            v.clip = false;
        }
        "checking" => v.upd = U::Checking,
        "latest" => {
            v.upd = U::Latest;
            v.clip = true;
        }
        "avail" => {
            v.upd = U::Available("0.2.0".into());
            v.clip = true;
        }
        "paused-avail" => {
            v.paused = true;
            v.audio = 0;
            v.clip = true;
            v.upd = U::Available("0.2.0".into());
        }
        "solo" => {
            v.upd = U::Available("0.2.0".into());
            v.peer_upd = false;
        }
        "down" => v.upd = U::Downloading("0.2.0".into(), 45),
        "restart" => v.upd = U::Restarting("0.2.0".into()),
        "fail" => v.upd = U::Failed("连不上 GitHub（连接）".into()),
        "done" => v.upd = U::Updated("0.2.0".into()),
        "paused" => v.paused = true,
        "off" => {
            v.kbd = false;
            v.audio = 0;
            v.clip = false;
        }
        "offline" => {
            v.connected = false;
            v.audio = 0;
            v.clip = false;
            v.peer_upd = false;
        }
        _ => {}
    }
    DEMO.with(|d| d.set(true));
    let (_, work) = monitor_at(RECT { left: 0, top: 0, right: 1, bottom: 1 });
    let anchor = RECT { left: work.right - 220, top: work.bottom + 4, right: work.right - 188, bottom: work.bottom + 36 };
    open(anchor, v);
    let end = Instant::now() + std::time::Duration::from_secs(secs);
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
        let mut m = MSG::default();
        while Instant::now() < end && is_open() {
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    close();
}

// ───────────────────────── 窗口过程与交互 ─────────────────────────

fn push_cmd(c: Cmd) {
    CMDS.with(|q| q.borrow_mut().push(c));
    let h = WAKE.load(std::sync::atomic::Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(HWND(h as *mut core::ffi::c_void)),
                crate::hub::WM_APP_WAKE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

fn pos(lp: LPARAM, s: f32) -> (f32, f32) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / s, y / s)
}

fn hot_at(lp: LPARAM) -> Hot {
    PANEL
        .with(|p| {
            let g = p.try_borrow().ok()?;
            let pn = g.as_ref()?;
            let probe = Surface::new(1, 1)?;
            let measure = |f: &Font, t: &str| crate::ui::text_w(probe.dc(), f, pn.s, t);
            let l = layout(&pn.view, &pn.fonts, &measure);
            let (x, y) = pos(lp, pn.s);
            Some(hit(&l, &pn.view, x, y))
        })
        .unwrap_or(Hot::None)
}

fn set_hot(h: HWND, hot: Hot) {
    let changed = PANEL.with(|p| {
        let Ok(mut g) = p.try_borrow_mut() else {
            return false;
        };
        let Some(pn) = g.as_mut() else { return false };
        let c = pn.hot != hot;
        pn.hot = hot;
        c
    });
    if changed {
        push_layered(h);
    }
}

fn click(h: HWND, hot: Hot) {
    use crate::update::State as U;
    let Some(v) = PANEL.with(|p| p.try_borrow().ok().and_then(|g| g.as_ref().map(|pn| pn.view.clone()))) else {
        return;
    };
    let mut nv = v.clone();
    let cmd = match hot {
        Hot::Pause => {
            nv.paused = !v.paused;
            Some(Cmd::Pause(nv.paused))
        }
        Hot::Seg(k) if k + 1 != v.audio => {
            nv.audio = k + 1;
            nv.audio_last = k + 1;
            Some(Cmd::Audio(k + 1))
        }
        Hot::Block(0) => {
            nv.mouse = !v.mouse;
            Some(Cmd::Mouse(nv.mouse))
        }
        Hot::Block(1) => {
            nv.kbd = !v.kbd;
            Some(Cmd::Kbd(nv.kbd))
        }
        Hot::Block(2) => {
            nv.audio = if v.audio == 0 { v.audio_last.clamp(1, 3) } else { 0 };
            Some(Cmd::Audio(nv.audio))
        }
        Hot::Block(3) => {
            nv.clip = !v.clip;
            Some(Cmd::Clip(nv.clip))
        }
        Hot::UpdRow => {
            nv.upd = U::Checking;
            Some(Cmd::Check)
        }
        Hot::UpdBtn => match v.upd {
            U::Available(ref ver) => {
                nv.upd = U::Downloading(ver.clone(), 0);
                Some(Cmd::Update)
            }
            _ => {
                nv.upd = U::Checking;
                Some(Cmd::Check)
            }
        },
        Hot::Settings => Some(Cmd::Settings),
        Hot::Quit => Some(Cmd::Quit),
        _ => None,
    };
    let Some(cmd) = cmd else { return };
    if matches!(cmd, Cmd::Settings | Cmd::Quit) {
        close();
    } else {
        refresh(nv);
        let _ = h;
    }
    push_cmd(cmd);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER if wp.0 == TIMER_FG => {
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            let fg0 = PANEL.with(|p| p.try_borrow().ok().and_then(|g| g.as_ref().map(|pn| pn.fg0)));
            if !DEMO.with(|d| d.get()) && fg0.is_some_and(|f0| fg != f0 && fg != hwnd) {
                close();
            }
            LRESULT(0)
        }
        WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE && !DEMO.with(|d| d.get()) => {
            CLOSED_AT.with(|c| *c.borrow_mut() = Some(Instant::now()));
            close();
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            close();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let tracking = PANEL.with(|p| {
                p.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| g.as_mut().map(|pn| std::mem::replace(&mut pn.tracking, true)))
            });
            if tracking == Some(false) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            set_hot(hwnd, hot_at(lp));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            PANEL.with(|p| {
                if let Ok(mut g) = p.try_borrow_mut()
                    && let Some(pn) = g.as_mut()
                {
                    pn.tracking = false;
                }
            });
            set_hot(hwnd, Hot::None);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let h = hot_at(lp);
            let changed = PANEL.with(|p| {
                let Ok(mut g) = p.try_borrow_mut() else {
                    return false;
                };
                let Some(pn) = g.as_mut() else { return false };
                let c = pn.press != h;
                pn.press = h;
                c
            });
            if changed {
                push_layered(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let h = hot_at(lp);
            let pressed = PANEL.with(|p| {
                p.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| g.as_mut().map(|pn| std::mem::replace(&mut pn.press, Hot::None)))
            });
            if pressed == Some(h) && h != Hot::None {
                click(hwnd, h);
            } else if pressed.is_some_and(|p0| p0 != Hot::None) {
                push_layered(hwnd);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hot = PANEL.with(|p| p.try_borrow().ok().and_then(|g| g.as_ref().map(|pn| pn.hot))).unwrap_or(Hot::None);
            let c = if hot == Hot::None { IDC_ARROW } else { IDC_HAND };
            unsafe {
                let _ = SetCursor(LoadCursorW(None, c).ok());
            }
            LRESULT(1)
        }
        WM_TIMER if wp.0 == TIMER_SPIN => {
            push_layered(hwnd);
            ensure_spin(hwnd);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_view() -> View {
        View {
            connected: true,
            paused: false,
            peer_name: "机械革命".into(),
            audio: 1,
            audio_last: 1,
            audio_hint: "机械革命".into(),
            mouse: true,
            kbd: true,
            clip: true,
            upd: crate::update::State::Latest,
            peer_upd: true,
        }
    }

    #[test]
    fn layout_and_hit_2x2_tiles() {
        let f = Fonts::new(1.0);
        let m = |_: &Font, t: &str| t.chars().count() as f32 * 8.0;
        let v_on = sample_view();
        let l_on = layout(&v_on, &f, &m);
        assert!(l_on.audio.is_some());
        assert!(l_on.body_h < MAX_BODY_H);
        for k in 0..4 {
            let b = l_on.blocks[k];
            assert_eq!(hit(&l_on, &v_on, b.cx(), b.cy()), Hot::Block(k));
        }
        assert_eq!(hit(&l_on, &v_on, l_on.segs[2].cx(), l_on.segs[2].cy()), Hot::Seg(2));
        assert_eq!(hit(&l_on, &v_on, l_on.settings.cx(), l_on.settings.cy()), Hot::Settings);
        assert_eq!(hit(&l_on, &v_on, l_on.quit.cx(), l_on.quit.cy()), Hot::Quit);

        // 声音关掉时路由卡片收起、高度变矮
        let mut v_off = v_on;
        v_off.audio = 0;
        let l_off = layout(&v_off, &f, &m);
        assert!(l_off.audio.is_none());
        assert!(l_off.body_h < l_on.body_h - 40.0);
    }
}
