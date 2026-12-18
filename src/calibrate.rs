//! 跨屏 & 同机多屏位置校准全屏覆盖层（原生 Win32 分层窗口，零毛玻璃依赖，低内存高帧率）。
//!
//! 支持两种模式：
//! 1. **跨电脑校准（Host / Peer）**：
//!    - 本机有多块屏时自动锁定朝向接缝的那块「贴缝屏」，彻底避免 L 形多屏死区与手柄跑偏，并支持点击胶囊 `屏 1/N` 切换校准屏；
//!    - 支持水平（左右横线）/ 垂直（上下竖线）与单线快速对齐 / 双线精校（同步反算偏移与缩放比例）。
//! 2. **单机多屏校准（LocalMulti）**：
//!    - 同一台电脑插有 ≥2 块显示器时，同时在两块屏上各显示一条高对比青柠标尺线，点击/拖动对齐后直接写入 Windows 显示器坐标并永久生效。

use crate::geom::{
    CALIB_MIN_DUAL_GAP, CalibrationAxis, CalibrationResult, Desk, NodePos, Rect, Side, facing_monitor_index,
    solve_calibration, solve_local_monitors_calibration,
};
use crate::proto::Msg;
use crate::ui::{Font, text_cov, text_px};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint, CreateCompatibleDC,
    CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, FillRect, GdiFlush, HGDIOBJ,
    MONITOR_DEFAULTTONEAREST, MonitorFromPoint, PAINTSTRUCT, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_ESCAPE, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_SIZENS, IDC_SIZEWE,
    LWA_ALPHA, LoadCursorW, RegisterClassW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SetCursor, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, ULW_ALPHA,
    UpdateLayeredWindow, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_SETCURSOR, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};
use windows::core::{PCWSTR, w};

const WM_MOUSELEAVE: u32 = 0x02A3;
const SYNC_INTERVAL: Duration = Duration::from_millis(25);

const COL_INK: u32 = 0x151611;
const COL_IVORY: u32 = 0xF6F3EA;
const COL_MUTED: u32 = 0xB2B2A4;
const COL_LIME: u32 = 0xC0FF50;
const COL_SKY: u32 = 0x7FDCF7;
const COL_GHOST_BG: u32 = 0x262820;
const COL_GHOST_HOVER: u32 = 0x34362C;

/// 校准覆盖层产生的动作，由 `desktop.rs` 同步给网络、配置或系统显示设置。
#[derive(Clone, Debug)]
pub enum CalibEvent {
    Sync { target_id: String, msg: Msg },
    Apply { target_id: String, result: CalibrationResult, session_id: u64 },
    Cancel { target_id: String, session_id: u64 },
    /// 单机多屏校准完成：`(旧几何键 "l,t,r,b", 新 x, 新 y)` 列表，写入 Windows 系统显示器排布。
    ApplyLocalMonitors { updates: Vec<(String, i32, i32)> },
}

/// 启动主控端跨电脑校准所需参数。
#[derive(Clone, Debug)]
pub struct HostInit {
    pub session_id: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub local_desk: Desk,
    pub local_pos: NodePos,
    pub peer_desk: Desk,
    pub peer_pos: NodePos,
    pub axis: CalibrationAxis,
    pub dual: bool,
    pub side: Side,
}

/// 启动对端（引导端）跨电脑校准所需参数。
#[derive(Clone, Debug)]
pub struct PeerInit {
    pub session_id: u64,
    pub host_id: String,
    pub local_name: String,
    pub local_num: u8,
    pub local_desk: Desk,
    pub axis: CalibrationAxis,
    pub dual: bool,
    pub side: Side,
    pub line_a: i32,
    pub line_b: i32,
    pub active_line: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Host,
    Peer,
    LocalMulti,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BtnId {
    AxisHoriz,
    AxisVert,
    ModeSingle,
    ModeDual,
    SwitchMon,
    Reset,
    Cancel,
    Finish,
}

#[derive(Clone, Copy, Debug)]
struct HitBtn {
    id: BtnId,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}

struct Session {
    role: Role,
    session_id: u64,
    peer_id: String,
    peer_name: String,
    local_num: u8,
    local_name: String,
    local_desk: Desk,
    local_pos: NodePos,
    peer_desk: Desk,
    peer_pos: NodePos,
    /// 当前活跃屏幕索引：
    /// - Host / Peer：本机被选中的贴缝屏（可切屏）；
    /// - LocalMulti：参照屏 A 索引（`mon_idx`）与被对齐屏 B 索引（`mon_b_idx`）。
    mon_idx: usize,
    mon_b_idx: usize,
    axis: CalibrationAxis,
    dual: bool,
    /// 对端（或 LocalMulti 中的屏 B）相对主控（或屏 A）的方位。
    side: Side,
    /// 标尺线 A/B 坐标（物理像素：Horizontal 为 Y，Vertical 为 X）。
    /// - Host / Peer：本机单线 A / 双线 B；
    /// - LocalMulti：屏 A 的标尺线（local_a）与屏 B 的标尺线（local_b）。
    local_a: i32,
    local_b: i32,
    local_touched: bool,
    /// 对端标尺线（Host 用）或 LocalMulti 中屏 B 是否已动手对齐。
    peer_a: i32,
    peer_b: i32,
    peer_touched: bool,
    /// 当前键盘/滚轮微调的线（0 = A，1 = B）。
    active_line: u8,
    dragging: bool,
    last_sync: Option<Instant>,
    bar_rect: Rect,
    bar_btns: Vec<HitBtn>,
    bar_b_btns: Vec<HitBtn>,
    hover_btn: Option<BtnId>,
    hover_bar_b: Option<BtnId>,
    tracking_bar: bool,
    tracking_bar_b: bool,
    /// Win32 分层窗口句柄。
    hwnd_bg: HWND,
    hwnd_bg_b: HWND,
    hwnd_line_a: HWND,
    hwnd_line_b: HWND,
    hwnd_delta: HWND,
    hwnd_bar: HWND,
    hwnd_bar_b: HWND,
}

thread_local! {
    static ACTIVE: RefCell<Option<Session>> = const { RefCell::new(None) };
    static EVENTS: RefCell<Vec<CalibEvent>> = const { RefCell::new(Vec::new()) };
    static REGISTERED: RefCell<bool> = const { RefCell::new(false) };
}

#[allow(dead_code)]
pub fn is_active() -> bool {
    ACTIVE.with(|s| s.borrow().is_some())
}

pub fn active_peer_id() -> Option<String> {
    ACTIVE.with(|s| {
        s.borrow().as_ref().and_then(|x| {
            if x.role == Role::LocalMulti { None } else { Some(x.peer_id.clone()) }
        })
    })
}

pub fn take_events() -> Vec<CalibEvent> {
    EVENTS.with(|e| std::mem::take(&mut *e.borrow_mut()))
}

fn push_event(ev: CalibEvent) {
    EVENTS.with(|e| e.borrow_mut().push(ev));
}

pub fn close() {
    let old = ACTIVE.with(|s| s.borrow_mut().take());
    if let Some(sess) = old {
        destroy_windows(&sess);
    }
}

pub fn cancel_and_notify() {
    let info = ACTIVE.with(|s| {
        s.borrow().as_ref().and_then(|x| {
            if x.role == Role::LocalMulti {
                None
            } else {
                Some((x.peer_id.clone(), x.session_id))
            }
        })
    });
    close();
    if let Some((target_id, session_id)) = info {
        push_event(CalibEvent::Cancel { target_id, session_id });
    }
}

fn infer_pair_side(a: Rect, b: Rect) -> Side {
    let acx = a.l as f64 + a.w() as f64 * 0.5;
    let acy = a.t as f64 + a.h() as f64 * 0.5;
    let bcx = b.l as f64 + b.w() as f64 * 0.5;
    let bcy = b.t as f64 + b.h() as f64 * 0.5;
    let nx = (bcx - acx) / ((a.w() + b.w()).max(1) as f64 * 0.5);
    let ny = (bcy - acy) / ((a.h() + b.h()).max(1) as f64 * 0.5);
    if nx.abs() >= ny.abs() {
        if nx >= 0.0 { Side::Right } else { Side::Left }
    } else if ny >= 0.0 {
        Side::Bottom
    } else {
        Side::Top
    }
}

/// 启动「同机多屏相对位置校准」（需至少 2 块显示器）。
pub fn start_local_multi(monitors: Vec<Rect>, axis_opt: Option<CalibrationAxis>) -> Result<(), String> {
    if monitors.len() < 2 {
        return Err("至少需要 2 块显示器才能执行同机多屏校准".into());
    }
    close();
    ensure_classes();
    let desk = Desk::new(monitors);
    let mon_a_idx = desk.monitors.iter().position(|m| m.l == 0 && m.t == 0).unwrap_or(0);
    let mon_b_idx = (mon_a_idx + 1) % desk.monitors.len();
    let ma = desk.monitors[mon_a_idx];
    let mb = desk.monitors[mon_b_idx];
    let init_side = infer_pair_side(ma, mb);
    let axis = axis_opt.unwrap_or_else(|| {
        if init_side.horizontal() { CalibrationAxis::Horizontal } else { CalibrationAxis::Vertical }
    });
    let side = axis.normalize_side(init_side);
    let la = default_center(ma, axis);
    let lb = default_center(mb, axis);
    let mut sess = Session {
        role: Role::LocalMulti,
        session_id: 0,
        peer_id: String::new(),
        peer_name: String::new(),
        local_num: 1,
        local_name: String::new(),
        local_desk: desk,
        local_pos: NodePos::default(),
        peer_desk: Desk::default(),
        peer_pos: NodePos::default(),
        mon_idx: mon_a_idx,
        mon_b_idx,
        axis,
        dual: false,
        side,
        local_a: la,
        local_b: lb,
        local_touched: false,
        peer_a: 0,
        peer_b: 0,
        peer_touched: false,
        active_line: 0,
        dragging: false,
        last_sync: None,
        bar_rect: Rect::new(0, 0, 1, 1),
        bar_btns: Vec::new(),
        bar_b_btns: Vec::new(),
        hover_btn: None,
        hover_bar_b: None,
        tracking_bar: false,
        tracking_bar_b: false,
        hwnd_bg: HWND::default(),
        hwnd_bg_b: HWND::default(),
        hwnd_line_a: HWND::default(),
        hwnd_line_b: HWND::default(),
        hwnd_delta: HWND::default(),
        hwnd_bar: HWND::default(),
        hwnd_bar_b: HWND::default(),
    };
    create_windows(&mut sess);
    render_all(&mut sess);
    ACTIVE.with(|s| *s.borrow_mut() = Some(sess));
    Ok(())
}

pub fn start_host(init: HostInit) -> Msg {
    close();
    ensure_classes();
    let side = init.axis.normalize_side(init.side);
    let mon_idx = facing_monitor_index(&init.local_desk, side);
    let peer_mon_idx = facing_monitor_index(&init.peer_desk, side.opposite());
    let local_rect = monitor_rect_at(&init.local_desk, mon_idx);
    let peer_rect = monitor_rect_at(&init.peer_desk, peer_mon_idx);
    let (la, lb) = default_lines_in_rect(local_rect, init.axis);
    let (pa, pb) = default_lines_in_rect(peer_rect, init.axis);
    let mut sess = Session {
        role: Role::Host,
        session_id: init.session_id,
        peer_id: init.peer_id.clone(),
        peer_name: init.peer_name,
        local_num: 1,
        local_name: String::new(),
        local_desk: init.local_desk,
        local_pos: init.local_pos,
        peer_desk: init.peer_desk,
        peer_pos: init.peer_pos,
        mon_idx,
        mon_b_idx: 0,
        axis: init.axis,
        dual: init.dual,
        side,
        local_a: la,
        local_b: lb,
        local_touched: false,
        peer_a: pa,
        peer_b: pb,
        peer_touched: false,
        active_line: 0,
        dragging: false,
        last_sync: None,
        bar_rect: Rect::new(0, 0, 1, 1),
        bar_btns: Vec::new(),
        bar_b_btns: Vec::new(),
        hover_btn: None,
        hover_bar_b: None,
        tracking_bar: false,
        tracking_bar_b: false,
        hwnd_bg: HWND::default(),
        hwnd_bg_b: HWND::default(),
        hwnd_line_a: HWND::default(),
        hwnd_line_b: HWND::default(),
        hwnd_delta: HWND::default(),
        hwnd_bar: HWND::default(),
        hwnd_bar_b: HWND::default(),
    };
    create_windows(&mut sess);
    render_all(&mut sess);
    let start_msg = Msg::Calibrate {
        session_id: sess.session_id,
        action: "start".into(),
        axis: sess.axis.as_str().into(),
        dual: sess.dual,
        side: side_str(sess.side).into(),
        peer_a: sess.peer_a,
        peer_b: sess.peer_b,
        peer_touched: false,
        active_line: 0,
    };
    ACTIVE.with(|s| *s.borrow_mut() = Some(sess));
    start_msg
}

pub fn start_peer(init: PeerInit) {
    close();
    ensure_classes();
    let side = init.axis.normalize_side(init.side);
    let mon_idx = facing_monitor_index(&init.local_desk, side.opposite());
    let rect = monitor_rect_at(&init.local_desk, mon_idx);
    let (lo, hi) = axis_span(rect, init.axis);
    let (def_a, def_b) = default_lines_in_rect(rect, init.axis);
    let la = if init.line_a >= lo && init.line_a < hi { init.line_a } else { def_a };
    let mut lb = if init.line_b >= lo && init.line_b < hi { init.line_b } else { def_b };
    if (lb - la).abs() < CALIB_MIN_DUAL_GAP {
        lb = def_b;
    }
    let mut sess = Session {
        role: Role::Peer,
        session_id: init.session_id,
        peer_id: init.host_id,
        peer_name: String::new(),
        local_num: init.local_num,
        local_name: init.local_name,
        local_desk: init.local_desk,
        local_pos: NodePos::default(),
        peer_desk: Desk::default(),
        peer_pos: NodePos::default(),
        mon_idx,
        mon_b_idx: 0,
        axis: init.axis,
        dual: init.dual,
        side,
        local_a: la,
        local_b: lb,
        local_touched: false,
        peer_a: 0,
        peer_b: 0,
        peer_touched: false,
        active_line: init.active_line.min(1),
        dragging: false,
        last_sync: None,
        bar_rect: Rect::new(0, 0, 1, 1),
        bar_btns: Vec::new(),
        bar_b_btns: Vec::new(),
        hover_btn: None,
        hover_bar_b: None,
        tracking_bar: false,
        tracking_bar_b: false,
        hwnd_bg: HWND::default(),
        hwnd_bg_b: HWND::default(),
        hwnd_line_a: HWND::default(),
        hwnd_line_b: HWND::default(),
        hwnd_delta: HWND::default(),
        hwnd_bar: HWND::default(),
        hwnd_bar_b: HWND::default(),
    };
    create_windows(&mut sess);
    render_all(&mut sess);
    ACTIVE.with(|s| *s.borrow_mut() = Some(sess));
}

/// 处理来自对端的 `Msg::Calibrate` 消息。
pub fn handle_remote(from_id: &str, local_name: &str, local_num: u8, local_desk: &Desk, msg: Msg) {
    let Msg::Calibrate { session_id, action, axis, dual, side, peer_a, peer_b, peer_touched, active_line } = msg else {
        return;
    };
    match action.as_str() {
        "start" => {
            let ax = CalibrationAxis::parse(&axis);
            let sd = parse_side(&side).unwrap_or(Side::Right);
            start_peer(PeerInit {
                session_id,
                host_id: from_id.to_string(),
                local_name: local_name.to_string(),
                local_num,
                local_desk: local_desk.clone(),
                axis: ax,
                dual,
                side: sd,
                line_a: peer_a,
                line_b: peer_b,
                active_line,
            });
        }
        "update" => {
            ACTIVE.with(|cell| {
                let mut g = cell.borrow_mut();
                let Some(sess) = g.as_mut() else {
                    return;
                };
                if sess.peer_id != from_id || sess.session_id != session_id {
                    return;
                }
                match sess.role {
                    Role::Host => {
                        sess.peer_a = peer_a;
                        sess.peer_b = peer_b;
                        if peer_touched {
                            sess.peer_touched = true;
                        }
                        render_bar(sess);
                    }
                    Role::Peer => {
                        let ax = CalibrationAxis::parse(&axis);
                        let sd = parse_side(&side).unwrap_or(sess.side);
                        let axis_changed = ax != sess.axis;
                        sess.axis = ax;
                        sess.dual = dual;
                        sess.side = ax.normalize_side(sd);
                        sess.active_line = active_line.min(1);
                        if axis_changed {
                            sess.mon_idx = facing_monitor_index(&sess.local_desk, sess.side.opposite());
                            reposition_backdrops(sess);
                        }
                        let r = monitor_rect_at(&sess.local_desk, sess.mon_idx);
                        let (lo, hi) = axis_span(r, ax);
                        if axis_changed || (peer_a >= lo && peer_a < hi) {
                            sess.local_a = peer_a.clamp(lo + 4, hi - 5);
                        }
                        if axis_changed || (peer_b >= lo && peer_b < hi) {
                            sess.local_b = peer_b.clamp(lo + 4, hi - 5);
                        }
                        if !peer_touched {
                            sess.local_touched = false;
                        }
                        render_all(sess);
                    }
                    Role::LocalMulti => {}
                }
            });
        }
        "apply" | "cancel" => {
            let matched = ACTIVE.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .is_some_and(|s| s.role != Role::LocalMulti && s.peer_id == from_id && (session_id == 0 || s.session_id == session_id))
            });
            if matched {
                close();
            }
        }
        _ => {}
    }
}

fn monitor_rect_at(desk: &Desk, idx: usize) -> Rect {
    desk.monitors
        .get(idx)
        .or_else(|| desk.monitors.first())
        .copied()
        .unwrap_or(Rect::new(0, 0, 1920, 1080))
}

fn default_center(r: Rect, axis: CalibrationAxis) -> i32 {
    match axis {
        CalibrationAxis::Horizontal => r.t + r.h() / 2,
        CalibrationAxis::Vertical => r.l + r.w() / 2,
    }
}

fn default_lines_in_rect(r: Rect, axis: CalibrationAxis) -> (i32, i32) {
    let (lo, len) = match axis {
        CalibrationAxis::Horizontal => (r.t, r.h().max(200)),
        CalibrationAxis::Vertical => (r.l, r.w().max(200)),
    };
    let a = lo + ((len as f64) * 0.30).round() as i32;
    let b_pos = (lo + ((len as f64) * 0.70).round() as i32).max(a + CALIB_MIN_DUAL_GAP);
    (a, b_pos.min(lo + len - 12))
}

fn axis_span(b: Rect, axis: CalibrationAxis) -> (i32, i32) {
    match axis {
        CalibrationAxis::Horizontal => (b.t, b.b),
        CalibrationAxis::Vertical => (b.l, b.r),
    }
}

fn dpi_scale_for_rect(r: Rect) -> f32 {
    unsafe {
        let pt = POINT { x: r.l + r.w() / 2, y: r.t + r.h() / 2 };
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx >= 72 {
            (dx as f32 / 96.0).clamp(1.0, 2.5)
        } else {
            1.0
        }
    }
}

fn side_str(s: Side) -> &'static str {
    match s {
        Side::Left => "left",
        Side::Right => "right",
        Side::Top => "top",
        Side::Bottom => "bottom",
    }
}

fn parse_side(s: &str) -> Option<Side> {
    match s.trim().to_ascii_lowercase().as_str() {
        "left" => Some(Side::Left),
        "right" => Some(Side::Right),
        "top" => Some(Side::Top),
        "bottom" => Some(Side::Bottom),
        _ => None,
    }
}

fn compute_preview(sess: &Session) -> CalibrationResult {
    let dual = sess.dual.then_some((sess.local_b, sess.peer_b));
    solve_calibration(
        &sess.local_desk,
        sess.local_pos,
        &sess.peer_desk,
        sess.peer_pos,
        sess.axis,
        sess.side,
        sess.local_a,
        sess.peer_a,
        dual,
    )
}

// ───────────────────────── Win32 窗口生命周期 ─────────────────────────

const CLS_BG: PCWSTR = w!("kmlink_cal_bg");
const CLS_LAYER: PCWSTR = w!("kmlink_cal_layer");
const CLS_BAR: PCWSTR = w!("kmlink_cal_bar");

fn ensure_classes() {
    REGISTERED.with(|r| {
        if *r.borrow() {
            return;
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default().into();
            let _ = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(bg_wndproc),
                hInstance: hinst,
                lpszClassName: CLS_BG,
                ..Default::default()
            });
            let _ = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(layer_wndproc),
                hInstance: hinst,
                lpszClassName: CLS_LAYER,
                ..Default::default()
            });
            let _ = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(bar_wndproc),
                hInstance: hinst,
                lpszClassName: CLS_BAR,
                ..Default::default()
            });
        }
        *r.borrow_mut() = true;
    });
}

fn create_windows(sess: &mut Session) {
    let ra = monitor_rect_at(&sess.local_desk, sess.mon_idx);
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        // 1. 主目标屏 42% 暗罩
        if let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLS_BG,
            w!(""),
            WS_POPUP,
            ra.l,
            ra.t,
            ra.w().max(1),
            ra.h().max(1),
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 107, LWA_ALPHA);
            let _ = ShowWindow(hwnd, if sess.role != Role::Peer { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if sess.role != Role::Peer {
                let _ = SetForegroundWindow(hwnd);
            }
            sess.hwnd_bg = hwnd;
        }

        // 1b. 单机多屏模式下，第二块屏独立 42% 暗罩
        if sess.role == Role::LocalMulti {
            let rb = monitor_rect_at(&sess.local_desk, sess.mon_b_idx);
            if let Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                CLS_BG,
                w!(""),
                WS_POPUP,
                rb.l,
                rb.t,
                rb.w().max(1),
                rb.h().max(1),
                None,
                None,
                Some(hinst.into()),
                None,
            ) {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 107, LWA_ALPHA);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                sess.hwnd_bg_b = hwnd;
            }
        }

        // 2. 标尺线 A / B / Δ 透明点击穿透层
        for slot in [&mut sess.hwnd_line_a, &mut sess.hwnd_line_b, &mut sess.hwnd_delta] {
            if let Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
                CLS_LAYER,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst.into()),
                None,
            ) {
                *slot = hwnd;
            }
        }

        // 3. 主控浮动胶囊 & 第二块屏轻引导胶囊（LocalMulti 用）
        if let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLS_BAR,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            sess.hwnd_bar = hwnd;
        }
        if sess.role == Role::LocalMulti
            && let Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLS_BAR,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst.into()),
                None,
            )
        {
            sess.hwnd_bar_b = hwnd;
        }
    }
}

fn reposition_backdrops(sess: &Session) {
    let ra = monitor_rect_at(&sess.local_desk, sess.mon_idx);
    unsafe {
        if !sess.hwnd_bg.0.is_null() {
            let _ = SetWindowPos(
                sess.hwnd_bg,
                Some(HWND_TOPMOST),
                ra.l,
                ra.t,
                ra.w().max(1),
                ra.h().max(1),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        if sess.role == Role::LocalMulti && !sess.hwnd_bg_b.0.is_null() {
            let rb = monitor_rect_at(&sess.local_desk, sess.mon_b_idx);
            let _ = SetWindowPos(
                sess.hwnd_bg_b,
                Some(HWND_TOPMOST),
                rb.l,
                rb.t,
                rb.w().max(1),
                rb.h().max(1),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

fn destroy_windows(sess: &Session) {
    unsafe {
        for hwnd in [
            sess.hwnd_bar_b,
            sess.hwnd_bar,
            sess.hwnd_delta,
            sess.hwnd_line_b,
            sess.hwnd_line_a,
            sess.hwnd_bg_b,
            sess.hwnd_bg,
        ] {
            if !hwnd.0.is_null() {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

// ───────────────────────── ARGB32 原生 2D 绘制基元 ─────────────────────────

struct Canvas {
    w: i32,
    h: i32,
    px: Vec<u32>,
}

impl Canvas {
    fn new(w: i32, h: i32) -> Self {
        let (w, h) = (w.max(1), h.max(1));
        Self { w, h, px: vec![0u32; (w as usize) * (h as usize)] }
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, rgb: u32, a: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || a <= 0.001 {
            return;
        }
        let a = a.clamp(0.0, 1.0);
        let sr = ((rgb >> 16) & 255) as f32;
        let sg = ((rgb >> 8) & 255) as f32;
        let sb = (rgb & 255) as f32;
        let idx = (y as usize) * (self.w as usize) + (x as usize);
        let dst = self.px[idx];
        let da = ((dst >> 24) & 255) as f32 / 255.0;
        let dr = ((dst >> 16) & 255) as f32;
        let dg = ((dst >> 8) & 255) as f32;
        let db = (dst & 255) as f32;
        let inv = 1.0 - a;
        let oa = (a + da * inv).clamp(0.0, 1.0);
        let or = (sr * a + dr * inv).clamp(0.0, 255.0);
        let og = (sg * a + dg * inv).clamp(0.0, 255.0);
        let ob = (sb * a + db * inv).clamp(0.0, 255.0);
        self.px[idx] = ((oa * 255.0 + 0.5) as u32) << 24
            | ((or + 0.5) as u32) << 16
            | ((og + 0.5) as u32) << 8
            | ((ob + 0.5) as u32);
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32, a: f32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        for yy in y0..y1 {
            for xx in x0..x1 {
                self.blend_px(xx, yy, rgb, a);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn round_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        fill_rgb: u32,
        fill_a: f32,
        stroke_rgb: u32,
        stroke_a: f32,
        stroke_w: f32,
    ) {
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hx = w * 0.5 - r;
        let hy = h * 0.5 - r;
        let x0 = (x - 1.5).floor().max(0.0) as i32;
        let y0 = (y - 1.5).floor().max(0.0) as i32;
        let x1 = (x + w + 1.5).ceil().min(self.w as f32) as i32;
        let y1 = (y + h + 1.5).ceil().min(self.h as f32) as i32;
        for yy in y0..y1 {
            let py = yy as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            for xx in x0..x1 {
                let px = xx as f32 + 0.5;
                let qx = (px - cx).abs() - hx;
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                let cov_out = (0.5 - d).clamp(0.0, 1.0);
                if cov_out <= 0.001 {
                    continue;
                }
                if fill_a > 0.001 {
                    self.blend_px(xx, yy, fill_rgb, fill_a * cov_out);
                }
                if stroke_a > 0.001 && stroke_w > 0.01 {
                    let cov_in = (0.5 - (d + stroke_w)).clamp(0.0, 1.0);
                    let ring = (cov_out - cov_in).clamp(0.0, 1.0);
                    if ring > 0.001 {
                        self.blend_px(xx, yy, stroke_rgb, stroke_a * ring);
                    }
                }
            }
        }
    }

    fn circle(&mut self, cx: f32, cy: f32, rad: f32, rgb: u32, a: f32) {
        self.round_rect(cx - rad, cy - rad, rad * 2.0, rad * 2.0, rad, rgb, a, 0, 0.0, 0.0);
    }

    fn draw_text_mid(&mut self, x: i32, cy: f32, text: &str, font: &Font, rgb: u32, a: f32) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let baseline = font.baseline_at(cy).round() as i32;
        if let Some(cov) = text_cov(font, self.w, self.h, x, baseline, text) {
            for yy in 0..self.h {
                let row = (yy as usize) * (self.w as usize);
                for xx in 0..self.w {
                    let c = cov[row + xx as usize];
                    if c > 0.005 {
                        self.blend_px(xx, yy, rgb, a * c);
                    }
                }
            }
        }
        measure_text(font, text)
    }

    fn upload(&self, hwnd: HWND, dst_x: i32, dst_y: i32, show: bool) {
        if hwnd.0.is_null() {
            return;
        }
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return;
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.w,
                    biHeight: -self.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bmp = match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) if !bits.is_null() => b,
                Ok(b) => {
                    let _ = DeleteObject(HGDIOBJ(b.0));
                    let _ = DeleteDC(dc);
                    return;
                }
                Err(_) => {
                    let _ = DeleteDC(dc);
                    return;
                }
            };
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            std::ptr::copy_nonoverlapping(self.px.as_ptr(), bits as *mut u32, self.px.len());
            let _ = GdiFlush();
            let pt_dst = POINT { x: dst_x, y: dst_y };
            let sz = SIZE { cx: self.w, cy: self.h };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&pt_dst),
                Some(&sz),
                Some(dc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(dc);
            if show {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    dst_x,
                    dst_y,
                    self.w,
                    self.h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
    }
}

fn measure_text(font: &Font, text: &str) -> i32 {
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return (text.chars().count() as f32 * font.px() * 0.7) as i32;
        }
        let w = text_px(dc, font, text);
        let _ = DeleteDC(dc);
        w
    }
}

// ───────────────────────── 标尺线 / Δ 间距 / 浮动胶囊渲染 ─────────────────────────

fn render_all(sess: &mut Session) {
    render_lines(sess);
    render_bar(sess);
}

fn render_lines(sess: &mut Session) {
    if sess.role == Role::LocalMulti {
        let ra = monitor_rect_at(&sess.local_desk, sess.mon_idx);
        let rb = monitor_rect_at(&sess.local_desk, sess.mon_b_idx);
        let near_end_a = matches!(
            (sess.axis, sess.side),
            (CalibrationAxis::Horizontal, Side::Right) | (CalibrationAxis::Vertical, Side::Bottom)
        );
        render_line_in_rect(sess, 0, ra, sess.local_a, COL_LIME, near_end_a, false);
        render_line_in_rect(sess, 1, rb, sess.local_b, COL_LIME, !near_end_a, false);
        unsafe {
            if !sess.hwnd_delta.0.is_null() {
                let _ = ShowWindow(sess.hwnd_delta, SW_HIDE);
            }
        }
        return;
    }

    let r = monitor_rect_at(&sess.local_desk, sess.mon_idx);
    let near_end = handle_near_end(sess);
    render_line_in_rect(sess, 0, r, sess.local_a, COL_LIME, near_end, sess.dual);
    if sess.dual {
        render_line_in_rect(sess, 1, r, sess.local_b, COL_SKY, near_end, true);
        render_delta(sess, r, near_end);
    } else {
        unsafe {
            if !sess.hwnd_line_b.0.is_null() {
                let _ = ShowWindow(sess.hwnd_line_b, SW_HIDE);
            }
            if !sess.hwnd_delta.0.is_null() {
                let _ = ShowWindow(sess.hwnd_delta, SW_HIDE);
            }
        }
    }
}

fn handle_near_end(sess: &Session) -> bool {
    let facing = match sess.role {
        Role::Host | Role::LocalMulti => sess.side,
        Role::Peer => sess.side.opposite(),
    };
    match sess.axis {
        CalibrationAxis::Horizontal => matches!(facing, Side::Right),
        CalibrationAxis::Vertical => matches!(facing, Side::Bottom),
    }
}

fn render_line_in_rect(
    sess: &Session,
    idx: u8,
    b: Rect,
    coord: i32,
    color: u32,
    near_end: bool,
    dual_label: bool,
) {
    let hwnd = if idx == 0 { sess.hwnd_line_a } else { sess.hwnd_line_b };
    if hwnd.0.is_null() {
        return;
    }
    let s = dpi_scale_for_rect(b);
    let is_active = sess.role == Role::LocalMulti || !sess.dual || sess.active_line == idx;
    let badge = if dual_label {
        if idx == 0 { "A" } else { "B" }
    } else if sess.axis == CalibrationAxis::Horizontal {
        "↕"
    } else {
        "↔"
    };
    let rel_coord = match sess.axis {
        CalibrationAxis::Horizontal => coord - b.t,
        CalibrationAxis::Vertical => coord - b.l,
    };
    let label = match (dual_label, sess.axis) {
        (true, CalibrationAxis::Horizontal) => format!("Y {rel_coord}px"),
        (true, CalibrationAxis::Vertical) => format!("X {rel_coord}px"),
        (false, CalibrationAxis::Horizontal) => format!("对齐线 Y {rel_coord}px"),
        (false, CalibrationAxis::Vertical) => format!("竖线 X {rel_coord}px"),
    };

    let font_badge = Font::ui_smooth(10.0, 700, s);
    let font_lbl = Font::mono_smooth(11.0, 600, s);
    let lbl_w = measure_text(&font_lbl, &label);
    let badge_d = (16.0 * s).round() as i32;
    let pill_h = (26.0 * s).round() as i32;
    let pad_l = (6.0 * s).round() as i32;
    let pad_r = (10.0 * s).round() as i32;
    let gap = (6.0 * s).round() as i32;
    let pill_w = pad_l + badge_d + gap + lbl_w + pad_r;
    let edge_margin = (18.0 * s).round() as i32;
    let outer_w = (5.0 * s).round().max(5.0) as i32;
    let core_w = (2.5 * s).round().max(2.0) as i32;

    match sess.axis {
        CalibrationAxis::Horizontal => {
            let strip_h = (pill_h + 6).max(34);
            let strip_w = b.w().max(64);
            let cy = strip_h / 2;
            let mut cv = Canvas::new(strip_w, strip_h);
            cv.fill_rect(0, cy - outer_w / 2, strip_w, outer_w, COL_INK, 0.88);
            cv.fill_rect(0, cy - core_w / 2, strip_w, core_w, color, 1.0);
            let px = if near_end {
                (strip_w - pill_w - edge_margin).max(edge_margin)
            } else {
                edge_margin.min((strip_w - pill_w).max(0))
            };
            let py = (strip_h - pill_h) / 2;
            let stroke_w = if is_active { 1.8 * s } else { 1.2 * s };
            cv.round_rect(
                px as f32,
                py as f32,
                pill_w as f32,
                pill_h as f32,
                pill_h as f32 * 0.5,
                COL_INK,
                0.95,
                color,
                if is_active { 1.0 } else { 0.72 },
                stroke_w,
            );
            let bx = px + pad_l + badge_d / 2;
            let by = strip_h / 2;
            cv.circle(bx as f32, by as f32, badge_d as f32 * 0.5, color, 1.0);
            let bw = measure_text(&font_badge, badge);
            cv.draw_text_mid(bx - bw / 2, by as f32, badge, &font_badge, COL_INK, 1.0);
            cv.draw_text_mid(px + pad_l + badge_d + gap, by as f32, &label, &font_lbl, COL_IVORY, 1.0);
            cv.upload(hwnd, b.l, coord - cy, true);
        }
        CalibrationAxis::Vertical => {
            let strip_w = (pill_w + 12).max(40);
            let strip_h = b.h().max(64);
            let cx = strip_w / 2;
            let mut cv = Canvas::new(strip_w, strip_h);
            cv.fill_rect(cx - outer_w / 2, 0, outer_w, strip_h, COL_INK, 0.88);
            cv.fill_rect(cx - core_w / 2, 0, core_w, strip_h, color, 1.0);
            let px = (strip_w - pill_w) / 2;
            let py = if near_end {
                (strip_h - pill_h - edge_margin).max(edge_margin)
            } else {
                edge_margin.min((strip_h - pill_h).max(0))
            };
            let stroke_w = if is_active { 1.8 * s } else { 1.2 * s };
            cv.round_rect(
                px as f32,
                py as f32,
                pill_w as f32,
                pill_h as f32,
                pill_h as f32 * 0.5,
                COL_INK,
                0.95,
                color,
                if is_active { 1.0 } else { 0.72 },
                stroke_w,
            );
            let bx = px + pad_l + badge_d / 2;
            let by = py + pill_h / 2;
            cv.circle(bx as f32, by as f32, badge_d as f32 * 0.5, color, 1.0);
            let bw = measure_text(&font_badge, badge);
            cv.draw_text_mid(bx - bw / 2, by as f32, badge, &font_badge, COL_INK, 1.0);
            cv.draw_text_mid(px + pad_l + badge_d + gap, by as f32, &label, &font_lbl, COL_IVORY, 1.0);
            cv.upload(hwnd, coord - cx, b.t, true);
        }
    }
}

fn render_delta(sess: &Session, b: Rect, near_end: bool) {
    if sess.hwnd_delta.0.is_null() {
        return;
    }
    let gap = (sess.local_b - sess.local_a).abs();
    if gap < 36 {
        unsafe {
            let _ = ShowWindow(sess.hwnd_delta, SW_HIDE);
        }
        return;
    }
    let s = dpi_scale_for_rect(b);
    let lo = sess.local_a.min(sess.local_b);
    let hi = sess.local_a.max(sess.local_b);
    let font = Font::mono_smooth(10.5, 600, s);
    let text = format!("Δ {gap}px");
    let tw = measure_text(&font, &text);
    let pw = tw + (16.0 * s).round() as i32;
    let ph = (22.0 * s).round() as i32;
    let edge_offset = (74.0 * s).round() as i32;

    match sess.axis {
        CalibrationAxis::Horizontal => {
            let w = pw.max(64);
            let h = (hi - lo).max(ph + 4);
            let mut cv = Canvas::new(w, h);
            let lx = w / 2;
            let dash = (5.0 * s).round().max(4.0) as i32;
            let step = dash * 2;
            let mut yy = (14.0 * s) as i32;
            while yy < h - (14.0 * s) as i32 {
                let seg = dash.min(h - (14.0 * s) as i32 - yy);
                cv.fill_rect(lx - 1, yy, 2, seg, COL_IVORY, 0.72);
                yy += step;
            }
            let py = (h - ph) / 2;
            cv.round_rect(
                ((w - pw) / 2) as f32,
                py as f32,
                pw as f32,
                ph as f32,
                ph as f32 * 0.5,
                COL_INK,
                0.92,
                COL_IVORY,
                0.28,
                1.0 * s,
            );
            cv.draw_text_mid((w - tw) / 2, (py + ph / 2) as f32, &text, &font, COL_IVORY, 1.0);
            let dst_x = if near_end { b.r - edge_offset - w / 2 } else { b.l + edge_offset - w / 2 };
            cv.upload(sess.hwnd_delta, dst_x, lo, true);
        }
        CalibrationAxis::Vertical => {
            let w = (hi - lo).max(pw + 4);
            let h = ph.max(28);
            let mut cv = Canvas::new(w, h);
            let ly = h / 2;
            let dash = (5.0 * s).round().max(4.0) as i32;
            let step = dash * 2;
            let mut xx = (14.0 * s) as i32;
            while xx < w - (14.0 * s) as i32 {
                let seg = dash.min(w - (14.0 * s) as i32 - xx);
                cv.fill_rect(xx, ly - 1, seg, 2, COL_IVORY, 0.72);
                xx += step;
            }
            let px = (w - pw) / 2;
            cv.round_rect(
                px as f32,
                ((h - ph) / 2) as f32,
                pw as f32,
                ph as f32,
                ph as f32 * 0.5,
                COL_INK,
                0.92,
                COL_IVORY,
                0.28,
                1.0 * s,
            );
            cv.draw_text_mid(px + (pw - tw) / 2, (h / 2) as f32, &text, &font, COL_IVORY, 1.0);
            let dst_y = if near_end { b.b - edge_offset - h / 2 } else { b.t + edge_offset - h / 2 };
            cv.upload(sess.hwnd_delta, lo, dst_y, true);
        }
    }
}

fn render_guide_pill(
    hwnd: HWND,
    pm: Rect,
    line_coord: i32,
    second_coord: Option<i32>,
    axis: CalibrationAxis,
    tag: &str,
    guide: &str,
    switch_lbl: Option<String>,
    hover: Option<BtnId>,
    btns_out: &mut Vec<HitBtn>,
) {
    if hwnd.0.is_null() {
        return;
    }
    btns_out.clear();
    let s = dpi_scale_for_rect(pm);
    let avoid_top = axis == CalibrationAxis::Horizontal
        && ((line_coord - pm.t) < (120.0 * s) as i32
            || second_coord.is_some_and(|c| (c - pm.t) < (120.0 * s) as i32));
    let font = Font::ui_smooth(12.0, 600, s);
    let font_sub = Font::mono_smooth(11.0, 500, s);
    let nudge = if axis == CalibrationAxis::Horizontal { "↑↓ 1px" } else { "←→ 1px" };
    let w_num = measure_text(&font, tag);
    let w_guide = measure_text(&font, guide);
    let w_nudge = measure_text(&font_sub, nudge);
    let w_sw = switch_lbl.as_ref().map(|t| measure_text(&font_sub, t) + (14.0 * s) as i32).unwrap_or(0);
    let w_esc = measure_text(&font_sub, "Esc") + (12.0 * s) as i32;
    let dot_w = (12.0 * s) as i32;
    let pad = (14.0 * s) as i32;
    let sep = (14.0 * s) as i32;
    let bar_w = pad
        + dot_w
        + w_num
        + sep
        + w_guide
        + sep
        + w_nudge
        + if w_sw > 0 { sep + w_sw } else { 0 }
        + (8.0 * s) as i32
        + w_esc
        + pad;
    let bar_h = (36.0 * s).round() as i32;
    let mut cv = Canvas::new(bar_w, bar_h);
    cv.round_rect(
        1.0,
        1.0,
        (bar_w - 2) as f32,
        (bar_h - 2) as f32,
        bar_h as f32 * 0.5,
        COL_INK,
        0.94,
        COL_IVORY,
        0.22,
        1.0 * s,
    );
    let cy = bar_h as f32 * 0.5;
    let mut x = pad;
    cv.circle((x + (4.0 * s) as i32) as f32, cy, 4.0 * s, COL_LIME, 1.0);
    x += dot_w;
    cv.draw_text_mid(x, cy, tag, &font, COL_IVORY, 1.0);
    x += w_num + sep / 2;
    cv.fill_rect(x, (9.0 * s) as i32, 1, bar_h - (18.0 * s) as i32, COL_IVORY, 0.18);
    x += sep / 2;
    cv.draw_text_mid(x, cy, guide, &font, COL_LIME, 1.0);
    x += w_guide + sep / 2;
    cv.fill_rect(x, (9.0 * s) as i32, 1, bar_h - (18.0 * s) as i32, COL_IVORY, 0.18);
    x += sep / 2;
    cv.draw_text_mid(x, cy, nudge, &font_sub, COL_MUTED, 1.0);
    x += w_nudge + sep;
    let bt = (6.0 * s) as i32;
    let bb = bar_h - bt;
    if let Some(sw_text) = switch_lbl {
        let sw_l = x;
        let sw_r = x + w_sw;
        let hov = hover == Some(BtnId::SwitchMon);
        cv.round_rect(
            sw_l as f32,
            bt as f32,
            (sw_r - sw_l) as f32,
            (bb - bt) as f32,
            (bb - bt) as f32 * 0.5,
            if hov { COL_GHOST_HOVER } else { COL_GHOST_BG },
            1.0,
            COL_IVORY,
            0.18,
            1.0,
        );
        cv.draw_text_mid(sw_l + (7.0 * s) as i32, cy, &sw_text, &font_sub, COL_IVORY, 0.95);
        btns_out.push(HitBtn { id: BtnId::SwitchMon, l: sw_l, t: bt, r: sw_r, b: bb });
        x = sw_r + (8.0 * s) as i32;
    }
    let esc_l = x;
    let esc_r = x + w_esc;
    let hov = hover == Some(BtnId::Cancel);
    cv.round_rect(
        esc_l as f32,
        bt as f32,
        (esc_r - esc_l) as f32,
        (bb - bt) as f32,
        (bb - bt) as f32 * 0.5,
        if hov { COL_GHOST_HOVER } else { COL_GHOST_BG },
        1.0,
        COL_IVORY,
        0.16,
        1.0,
    );
    cv.draw_text_mid(esc_l + (6.0 * s) as i32, cy, "Esc", &font_sub, COL_IVORY, 0.9);
    btns_out.push(HitBtn { id: BtnId::Cancel, l: esc_l, t: bt, r: esc_r, b: bb });

    let bx = pm.l + (pm.w() - bar_w) / 2;
    let by = if avoid_top { pm.b - bar_h - (28.0 * s) as i32 } else { pm.t + (20.0 * s) as i32 };
    cv.upload(hwnd, bx, by, true);
}

fn render_bar(sess: &mut Session) {
    if sess.hwnd_bar.0.is_null() {
        return;
    }
    let pm = monitor_rect_at(&sess.local_desk, sess.mon_idx);
    let s = dpi_scale_for_rect(pm);

    if sess.role == Role::Peer {
        let num_tag = format!("{:02} {}", sess.local_num.max(1), sess.local_name);
        let guide = if sess.dual {
            "分别对齐 A、B 两条线"
        } else if sess.axis == CalibrationAxis::Horizontal {
            "拖动对齐青柠标尺线"
        } else {
            "拖动对齐青柠竖线"
        };
        let sw = (sess.local_desk.monitors.len() >= 2)
            .then(|| format!("屏 {}/{}", sess.mon_idx + 1, sess.local_desk.monitors.len()));
        render_guide_pill(
            sess.hwnd_bar,
            pm,
            sess.local_a,
            sess.dual.then_some(sess.local_b),
            sess.axis,
            &num_tag,
            guide,
            sw,
            sess.hover_btn,
            &mut sess.bar_btns,
        );
        return;
    }

    if sess.role == Role::LocalMulti {
        let rb = monitor_rect_at(&sess.local_desk, sess.mon_b_idx);
        let tag_b = format!("屏 {}", sess.mon_b_idx + 1);
        let guide_b = if sess.axis == CalibrationAxis::Horizontal {
            "拖动对齐青柠标尺线"
        } else {
            "拖动对齐青柠竖线"
        };
        render_guide_pill(
            sess.hwnd_bar_b,
            rb,
            sess.local_b,
            None,
            sess.axis,
            &tag_b,
            guide_b,
            None,
            sess.hover_bar_b,
            &mut sess.bar_b_btns,
        );
    }

    let avoid_top = sess.axis == CalibrationAxis::Horizontal
        && ((sess.local_a - pm.t) < (120.0 * s) as i32
            || (sess.role == Role::Host && sess.dual && (sess.local_b - pm.t) < (120.0 * s) as i32));

    sess.bar_btns.clear();

    let show_switch = match sess.role {
        Role::Host => sess.local_desk.monitors.len() >= 2,
        Role::LocalMulti => sess.local_desk.monitors.len() >= 3,
        Role::Peer => false,
    };
    let extra_w = if show_switch { 74.0 } else { 0.0 };
    let base_w = if sess.role == Role::LocalMulti { 456.0 } else { 536.0 };
    let bar_w = ((base_w + extra_w) * s).round() as i32;
    let bar_h = (80.0 * s).round() as i32;
    let mut cv = Canvas::new(bar_w, bar_h);
    let rad = 14.0 * s;
    cv.round_rect(
        1.0,
        1.0,
        (bar_w - 2) as f32,
        (bar_h - 2) as f32,
        rad,
        COL_INK,
        0.95,
        COL_IVORY,
        0.20,
        1.0 * s,
    );

    let font_btn = Font::ui_smooth(12.0, 600, s);
    let font_bold = Font::ui_smooth(12.0, 700, s);
    let font_sub = Font::ui_smooth(11.0, 500, s);
    let font_mono = Font::mono_smooth(11.0, 500, s);

    let pad_x = (14.0 * s).round() as i32;
    let row1_t = (11.0 * s).round() as i32;
    let btn_h = (28.0 * s).round() as i32;
    let row1_cy = (row1_t + btn_h / 2) as f32;

    // 1. 分段切换 [水平 | 垂直]
    let seg1_w = (96.0 * s).round() as i32;
    let seg1_x = pad_x;
    cv.round_rect(
        seg1_x as f32,
        row1_t as f32,
        seg1_w as f32,
        btn_h as f32,
        btn_h as f32 * 0.5,
        COL_GHOST_BG,
        1.0,
        COL_IVORY,
        0.12,
        1.0,
    );
    let half1 = seg1_w / 2;
    for (i, (id, lbl, on)) in [
        (BtnId::AxisHoriz, "水平", sess.axis == CalibrationAxis::Horizontal),
        (BtnId::AxisVert, "垂直", sess.axis == CalibrationAxis::Vertical),
    ]
    .into_iter()
    .enumerate()
    {
        let l = seg1_x + (i as i32) * half1;
        let r = if i == 0 { seg1_x + half1 } else { seg1_x + seg1_w };
        let hov = sess.hover_btn == Some(id);
        if on {
            cv.round_rect(
                (l + 2) as f32,
                (row1_t + 2) as f32,
                (r - l - 4) as f32,
                (btn_h - 4) as f32,
                (btn_h - 4) as f32 * 0.5,
                COL_LIME,
                1.0,
                0,
                0.0,
                0.0,
            );
        } else if hov {
            cv.round_rect(
                (l + 2) as f32,
                (row1_t + 2) as f32,
                (r - l - 4) as f32,
                (btn_h - 4) as f32,
                (btn_h - 4) as f32 * 0.5,
                COL_GHOST_HOVER,
                1.0,
                0,
                0.0,
                0.0,
            );
        }
        let f = if on { &font_bold } else { &font_btn };
        let tw = measure_text(f, lbl);
        cv.draw_text_mid(l + (r - l - tw) / 2, row1_cy, lbl, f, if on { COL_INK } else { COL_IVORY }, 1.0);
        sess.bar_btns.push(HitBtn { id, l, t: row1_t, r, b: row1_t + btn_h });
    }

    let mut cur_x = seg1_x + seg1_w + (8.0 * s).round() as i32;

    // 2. 跨电脑模式：[单线 | 双线]
    if sess.role == Role::Host {
        let seg2_w = (96.0 * s).round() as i32;
        cv.round_rect(
            cur_x as f32,
            row1_t as f32,
            seg2_w as f32,
            btn_h as f32,
            btn_h as f32 * 0.5,
            COL_GHOST_BG,
            1.0,
            COL_IVORY,
            0.12,
            1.0,
        );
        let half2 = seg2_w / 2;
        for (i, (id, lbl, on)) in [
            (BtnId::ModeSingle, "单线", !sess.dual),
            (BtnId::ModeDual, "双线", sess.dual),
        ]
        .into_iter()
        .enumerate()
        {
            let l = cur_x + (i as i32) * half2;
            let r = if i == 0 { cur_x + half2 } else { cur_x + seg2_w };
            let hov = sess.hover_btn == Some(id);
            if on {
                cv.round_rect(
                    (l + 2) as f32,
                    (row1_t + 2) as f32,
                    (r - l - 4) as f32,
                    (btn_h - 4) as f32,
                    (btn_h - 4) as f32 * 0.5,
                    COL_LIME,
                    1.0,
                    0,
                    0.0,
                    0.0,
                );
            } else if hov {
                cv.round_rect(
                    (l + 2) as f32,
                    (row1_t + 2) as f32,
                    (r - l - 4) as f32,
                    (btn_h - 4) as f32,
                    (btn_h - 4) as f32 * 0.5,
                    COL_GHOST_HOVER,
                    1.0,
                    0,
                    0.0,
                    0.0,
                );
            }
            let f = if on { &font_bold } else { &font_btn };
            let tw = measure_text(f, lbl);
            cv.draw_text_mid(l + (r - l - tw) / 2, row1_cy, lbl, f, if on { COL_INK } else { COL_IVORY }, 1.0);
            sess.bar_btns.push(HitBtn { id, l, t: row1_t, r, b: row1_t + btn_h });
        }
        cur_x += seg2_w + (8.0 * s).round() as i32;
    }

    // 2b. 多屏切屏按钮：[屏 1/2] 或 [屏 1↔2]
    if show_switch {
        let sw_lbl = if sess.role == Role::LocalMulti {
            format!("屏 {}↔{}", sess.mon_idx + 1, sess.mon_b_idx + 1)
        } else {
            format!("屏 {}/{}", sess.mon_idx + 1, sess.local_desk.monitors.len())
        };
        let sw_w = (68.0 * s).round() as i32;
        let hov = sess.hover_btn == Some(BtnId::SwitchMon);
        cv.round_rect(
            cur_x as f32,
            row1_t as f32,
            sw_w as f32,
            btn_h as f32,
            btn_h as f32 * 0.5,
            if hov { COL_GHOST_HOVER } else { COL_GHOST_BG },
            1.0,
            COL_IVORY,
            0.16,
            1.0,
        );
        let tw = measure_text(&font_btn, &sw_lbl);
        cv.draw_text_mid(cur_x + (sw_w - tw) / 2, row1_cy, &sw_lbl, &font_btn, COL_IVORY, 1.0);
        sess.bar_btns.push(HitBtn { id: BtnId::SwitchMon, l: cur_x, t: row1_t, r: cur_x + sw_w, b: row1_t + btn_h });
    }

    // 3. 右侧操作按钮：[重置] [取消 Esc] [✓ 完成校准]
    let finish_w = (96.0 * s).round() as i32;
    let cancel_w = (76.0 * s).round() as i32;
    let reset_w = (54.0 * s).round() as i32;
    let gap_b = (7.0 * s).round() as i32;
    let fin_l = bar_w - pad_x - finish_w;
    let can_l = fin_l - gap_b - cancel_w;
    let res_l = can_l - gap_b - reset_w;

    for (id, l, w, lbl, primary) in [
        (BtnId::Reset, res_l, reset_w, "重置", false),
        (BtnId::Cancel, can_l, cancel_w, "取消 Esc", false),
        (BtnId::Finish, fin_l, finish_w, "✓ 完成校准", true),
    ] {
        let hov = sess.hover_btn == Some(id);
        let bg = if primary {
            if hov { 0xB4F63D } else { COL_LIME }
        } else if hov {
            COL_GHOST_HOVER
        } else {
            COL_GHOST_BG
        };
        cv.round_rect(
            l as f32,
            row1_t as f32,
            w as f32,
            btn_h as f32,
            btn_h as f32 * 0.5,
            bg,
            1.0,
            COL_IVORY,
            if primary { 0.0 } else { 0.14 },
            1.0,
        );
        let f = if primary { &font_bold } else { &font_btn };
        let tw = measure_text(f, lbl);
        cv.draw_text_mid(l + (w - tw) / 2, row1_cy, lbl, f, if primary { COL_INK } else { COL_IVORY }, 1.0);
        sess.bar_btns.push(HitBtn { id, l, t: row1_t, r: l + w, b: row1_t + btn_h });
    }

    let div_y = row1_t + btn_h + (8.0 * s).round() as i32;
    cv.fill_rect(pad_x, div_y, bar_w - pad_x * 2, 1, COL_IVORY, 0.10);

    let row2_cy = (div_y + (bar_h - div_y) / 2) as f32;
    let status_text = if sess.role == Role::LocalMulti {
        if let Some(res) = solve_local_monitors_calibration(
            &sess.local_desk.monitors,
            sess.mon_idx,
            sess.mon_b_idx,
            sess.axis,
            sess.side,
            sess.local_a,
            sess.local_b,
        ) {
            let sign = if res.offset >= 0 { "+" } else { "" };
            format!("本机双屏 · 偏移 {sign}{}px · 写入系统排布", res.offset)
        } else {
            "拖动两块屏的标尺线对齐".into()
        }
    } else {
        let preview = compute_preview(sess);
        let sign = if preview.offset >= 0 { "+" } else { "" };
        if !sess.local_touched && !sess.peer_touched {
            format!("点击或拖动两屏标尺对齐 · {}", sess.peer_name)
        } else if sess.local_touched && !sess.peer_touched {
            "本机已定点 · 请在对方屏对齐".to_string()
        } else if preview.dual_solved {
            format!("偏移 {sign}{}px · 比例 {:.2}×", preview.offset, preview.rel_scale)
        } else {
            format!("已对齐 · 偏移 {sign}{}px", preview.offset)
        }
    };
    let nudge_text = if sess.axis == CalibrationAxis::Horizontal {
        "↑↓ / 滚轮微调 1px"
    } else {
        "←→ / 滚轮微调 1px"
    };

    cv.circle((pad_x + (4.0 * s) as i32) as f32, row2_cy, 3.8 * s, COL_LIME, 1.0);
    cv.draw_text_mid(pad_x + (14.0 * s) as i32, row2_cy, &status_text, &font_sub, COL_LIME, 1.0);
    let nw = measure_text(&font_mono, nudge_text);
    cv.draw_text_mid(bar_w - pad_x - nw, row2_cy, nudge_text, &font_mono, COL_MUTED, 1.0);

    let bx = pm.l + (pm.w() - bar_w) / 2;
    let by = if avoid_top { pm.b - bar_h - (28.0 * s) as i32 } else { pm.t + (20.0 * s) as i32 };
    sess.bar_rect = Rect::new(bx, by, bx + bar_w, by + bar_h);
    cv.upload(sess.hwnd_bar, bx, by, true);
}

// ───────────────────────── 交互状态更新与同步 ─────────────────────────

fn set_line_coord(sess: &mut Session, raw_coord: i32) {
    if sess.role == Role::LocalMulti {
        let idx = if sess.active_line == 0 { sess.mon_idx } else { sess.mon_b_idx };
        let r = monitor_rect_at(&sess.local_desk, idx);
        let (lo, hi) = axis_span(r, sess.axis);
        let clamped = raw_coord.clamp(lo + 4, hi - 5);
        if sess.active_line == 0 {
            sess.local_a = clamped;
            sess.local_touched = true;
        } else {
            sess.local_b = clamped;
            sess.peer_touched = true;
        }
        return;
    }

    let r = monitor_rect_at(&sess.local_desk, sess.mon_idx);
    let (lo, hi) = axis_span(r, sess.axis);
    let clamped = raw_coord.clamp(lo + 4, hi - 5);
    if !sess.dual {
        sess.local_a = clamped;
    } else if sess.active_line == 0 {
        let mut v = clamped;
        if (sess.local_b - v).abs() < CALIB_MIN_DUAL_GAP {
            v = if v <= sess.local_b {
                (sess.local_b - CALIB_MIN_DUAL_GAP).max(lo + 4)
            } else {
                (sess.local_b + CALIB_MIN_DUAL_GAP).min(hi - 5)
            };
        }
        sess.local_a = v;
    } else {
        let mut v = clamped;
        if (v - sess.local_a).abs() < CALIB_MIN_DUAL_GAP {
            v = if v >= sess.local_a {
                (sess.local_a + CALIB_MIN_DUAL_GAP).min(hi - 5)
            } else {
                (sess.local_a - CALIB_MIN_DUAL_GAP).max(lo + 4)
            };
        }
        sess.local_b = v;
    }
    sess.local_touched = true;
}

fn pick_line_for_click(sess: &mut Session, hwnd: HWND, coord: i32) {
    if sess.role == Role::LocalMulti {
        sess.active_line = if hwnd == sess.hwnd_bg_b { 1 } else { 0 };
        return;
    }
    if !sess.dual {
        sess.active_line = 0;
        return;
    }
    let da = (coord - sess.local_a).abs();
    let db = (coord - sess.local_b).abs();
    sess.active_line = if db < da { 1 } else { 0 };
}

fn maybe_sync(sess: &mut Session, force: bool) {
    if sess.role == Role::LocalMulti {
        return;
    }
    let now = Instant::now();
    if !force && sess.last_sync.is_some_and(|t| now.saturating_duration_since(t) < SYNC_INTERVAL) {
        return;
    }
    sess.last_sync = Some(now);
    let msg = match sess.role {
        Role::Host => Msg::Calibrate {
            session_id: sess.session_id,
            action: "update".into(),
            axis: sess.axis.as_str().into(),
            dual: sess.dual,
            side: side_str(sess.side).into(),
            peer_a: sess.peer_a,
            peer_b: sess.peer_b,
            peer_touched: sess.peer_touched,
            active_line: sess.active_line,
        },
        Role::Peer => Msg::Calibrate {
            session_id: sess.session_id,
            action: "update".into(),
            axis: sess.axis.as_str().into(),
            dual: sess.dual,
            side: side_str(sess.side).into(),
            peer_a: sess.local_a,
            peer_b: sess.local_b,
            peer_touched: sess.local_touched,
            active_line: sess.active_line,
        },
        Role::LocalMulti => return,
    };
    push_event(CalibEvent::Sync { target_id: sess.peer_id.clone(), msg });
}

fn on_btn_click(id: BtnId) {
    enum Act {
        None,
        Cancel,
        ApplyPeer(String, CalibrationResult, u64),
        ApplyLocal(Vec<(String, i32, i32)>),
    }
    let act = ACTIVE.with(|cell| {
        let mut g = cell.borrow_mut();
        let Some(sess) = g.as_mut() else {
            return Act::None;
        };
        match id {
            BtnId::Cancel => return Act::Cancel,
            BtnId::Finish => match sess.role {
                Role::Host => {
                    let res = compute_preview(sess);
                    return Act::ApplyPeer(sess.peer_id.clone(), res, sess.session_id);
                }
                Role::LocalMulti => {
                    if let Some(res) = solve_local_monitors_calibration(
                        &sess.local_desk.monitors,
                        sess.mon_idx,
                        sess.mon_b_idx,
                        sess.axis,
                        sess.side,
                        sess.local_a,
                        sess.local_b,
                    ) {
                        let updates: Vec<(String, i32, i32)> = sess
                            .local_desk
                            .monitors
                            .iter()
                            .zip(res.rects.iter())
                            .map(|(old, nw)| (crate::config::monitor_key(*old), nw.l, nw.t))
                            .collect();
                        return Act::ApplyLocal(updates);
                    }
                }
                Role::Peer => {}
            },
            BtnId::SwitchMon => match sess.role {
                Role::Host | Role::Peer if sess.local_desk.monitors.len() >= 2 => {
                    sess.mon_idx = (sess.mon_idx + 1) % sess.local_desk.monitors.len();
                    let r = monitor_rect_at(&sess.local_desk, sess.mon_idx);
                    let (la, lb) = default_lines_in_rect(r, sess.axis);
                    sess.local_a = la;
                    sess.local_b = lb;
                    reposition_backdrops(sess);
                    render_all(sess);
                    if sess.role == Role::Peer {
                        maybe_sync(sess, true);
                    }
                }
                Role::LocalMulti if sess.local_desk.monitors.len() >= 3 => {
                    let n = sess.local_desk.monitors.len();
                    let mut next_b = (sess.mon_b_idx + 1) % n;
                    if next_b == sess.mon_idx {
                        next_b = (next_b + 1) % n;
                    }
                    sess.mon_b_idx = next_b;
                    let ma = monitor_rect_at(&sess.local_desk, sess.mon_idx);
                    let mb = monitor_rect_at(&sess.local_desk, sess.mon_b_idx);
                    sess.side = sess.axis.normalize_side(infer_pair_side(ma, mb));
                    sess.local_b = default_center(mb, sess.axis);
                    reposition_backdrops(sess);
                    render_all(sess);
                }
                _ => {}
            },
            BtnId::AxisHoriz if sess.role != Role::Peer && sess.axis != CalibrationAxis::Horizontal => {
                switch_axis(sess, CalibrationAxis::Horizontal);
            }
            BtnId::AxisVert if sess.role != Role::Peer && sess.axis != CalibrationAxis::Vertical => {
                switch_axis(sess, CalibrationAxis::Vertical);
            }
            BtnId::ModeSingle if sess.role == Role::Host && sess.dual => {
                sess.dual = false;
                sess.active_line = 0;
                render_all(sess);
                maybe_sync(sess, true);
            }
            BtnId::ModeDual if sess.role == Role::Host && !sess.dual => {
                sess.dual = true;
                let r = monitor_rect_at(&sess.local_desk, sess.mon_idx);
                let (lo, hi) = axis_span(r, sess.axis);
                if (sess.local_b - sess.local_a).abs() < CALIB_MIN_DUAL_GAP {
                    let cand = sess.local_a + ((hi - lo) / 3).max(CALIB_MIN_DUAL_GAP * 2);
                    sess.local_b = if cand < hi - 20 {
                        cand
                    } else {
                        (sess.local_a - ((hi - lo) / 3).max(CALIB_MIN_DUAL_GAP * 2)).max(lo + 20)
                    };
                }
                let p_idx = facing_monitor_index(&sess.peer_desk, sess.side.opposite());
                let pr = monitor_rect_at(&sess.peer_desk, p_idx);
                let (plo, phi) = axis_span(pr, sess.axis);
                if (sess.peer_b - sess.peer_a).abs() < CALIB_MIN_DUAL_GAP {
                    let cand = sess.peer_a + ((phi - plo) / 3).max(CALIB_MIN_DUAL_GAP * 2);
                    sess.peer_b = if cand < phi - 20 {
                        cand
                    } else {
                        (sess.peer_a - ((phi - plo) / 3).max(CALIB_MIN_DUAL_GAP * 2)).max(plo + 20)
                    };
                }
                render_all(sess);
                maybe_sync(sess, true);
            }
            BtnId::Reset if sess.role != Role::Peer => {
                reset_lines(sess);
            }
            _ => {}
        }
        Act::None
    });

    match act {
        Act::None => {}
        Act::Cancel => cancel_and_notify(),
        Act::ApplyPeer(target_id, result, session_id) => {
            close();
            push_event(CalibEvent::Apply { target_id, result, session_id });
        }
        Act::ApplyLocal(updates) => {
            close();
            push_event(CalibEvent::ApplyLocalMonitors { updates });
        }
    }
}

fn switch_axis(sess: &mut Session, axis: CalibrationAxis) {
    sess.axis = axis;
    if sess.role == Role::LocalMulti {
        let ma = monitor_rect_at(&sess.local_desk, sess.mon_idx);
        let mb = monitor_rect_at(&sess.local_desk, sess.mon_b_idx);
        sess.side = axis.normalize_side(infer_pair_side(ma, mb));
        sess.local_a = default_center(ma, axis);
        sess.local_b = default_center(mb, axis);
        sess.local_touched = false;
        sess.peer_touched = false;
        render_all(sess);
        return;
    }
    sess.side = axis.normalize_side(sess.side);
    sess.mon_idx = facing_monitor_index(&sess.local_desk, sess.side);
    reposition_backdrops(sess);
    reset_lines(sess);
}

fn reset_lines(sess: &mut Session) {
    if sess.role == Role::LocalMulti {
        let ma = monitor_rect_at(&sess.local_desk, sess.mon_idx);
        let mb = monitor_rect_at(&sess.local_desk, sess.mon_b_idx);
        sess.local_a = default_center(ma, sess.axis);
        sess.local_b = default_center(mb, sess.axis);
        sess.local_touched = false;
        sess.peer_touched = false;
        render_all(sess);
        return;
    }
    let lr = monitor_rect_at(&sess.local_desk, sess.mon_idx);
    let pr = monitor_rect_at(&sess.peer_desk, facing_monitor_index(&sess.peer_desk, sess.side.opposite()));
    let (la, lb) = default_lines_in_rect(lr, sess.axis);
    let (pa, pb) = default_lines_in_rect(pr, sess.axis);
    sess.local_a = la;
    sess.local_b = lb;
    sess.peer_a = pa;
    sess.peer_b = pb;
    sess.local_touched = false;
    sess.peer_touched = false;
    sess.active_line = 0;
    render_all(sess);
    maybe_sync(sess, true);
}

fn nudge_active(delta: i32) {
    ACTIVE.with(|cell| {
        let mut g = cell.borrow_mut();
        let Some(sess) = g.as_mut() else {
            return;
        };
        let cur = if sess.active_line == 0 { sess.local_a } else { sess.local_b };
        set_line_coord(sess, cur + delta);
        render_all(sess);
        if sess.role == Role::Peer {
            maybe_sync(sess, true);
        }
    });
}

fn shift_down() -> bool {
    unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 }
}

fn client_to_coord(sess: &Session, hwnd: HWND, lparam: LPARAM) -> i32 {
    let lx = (lparam.0 & 0xFFFF) as i16 as i32;
    let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let idx = if sess.role == Role::LocalMulti && hwnd == sess.hwnd_bg_b {
        sess.mon_b_idx
    } else {
        sess.mon_idx
    };
    let b = monitor_rect_at(&sess.local_desk, idx);
    match sess.axis {
        CalibrationAxis::Horizontal => b.t + ly,
        CalibrationAxis::Vertical => b.l + lx,
    }
}

// ───────────────────────── Win32 窗口过程 ─────────────────────────

unsafe extern "system" fn layer_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

unsafe extern "system" fn bg_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let br = CreateSolidBrush(COLORREF(0x111615));
            let _ = FillRect(hdc, &ps.rcPaint, br);
            let _ = DeleteObject(HGDIOBJ(br.0));
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        },
        WM_SETCURSOR => unsafe {
            let axis = ACTIVE.with(|c| c.borrow().as_ref().map(|s| s.axis));
            let id = match axis {
                Some(CalibrationAxis::Horizontal) => IDC_SIZENS,
                Some(CalibrationAxis::Vertical) => IDC_SIZEWE,
                None => IDC_ARROW,
            };
            if let Ok(cur) = LoadCursorW(None, id) {
                SetCursor(Some(cur));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        },
        WM_LBUTTONDOWN => {
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                let _ = SetCapture(hwnd);
            }
            ACTIVE.with(|cell| {
                let mut g = cell.borrow_mut();
                let Some(sess) = g.as_mut() else {
                    return;
                };
                let coord = client_to_coord(sess, hwnd, lp);
                pick_line_for_click(sess, hwnd, coord);
                set_line_coord(sess, coord);
                sess.dragging = true;
                render_all(sess);
                if sess.role == Role::Peer {
                    maybe_sync(sess, true);
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            ACTIVE.with(|cell| {
                let mut g = cell.borrow_mut();
                let Some(sess) = g.as_mut() else {
                    return;
                };
                if !sess.dragging {
                    return;
                }
                let coord = client_to_coord(sess, hwnd, lp);
                set_line_coord(sess, coord);
                render_all(sess);
                if sess.role == Role::Peer {
                    maybe_sync(sess, false);
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            unsafe {
                let _ = ReleaseCapture();
            }
            ACTIVE.with(|cell| {
                let mut g = cell.borrow_mut();
                let Some(sess) = g.as_mut() else {
                    return;
                };
                if !sess.dragging {
                    return;
                }
                sess.dragging = false;
                let coord = client_to_coord(sess, hwnd, lp);
                set_line_coord(sess, coord);
                render_all(sess);
                if sess.role == Role::Peer {
                    maybe_sync(sess, true);
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            ACTIVE.with(|cell| {
                if let Some(sess) = cell.borrow_mut().as_mut()
                    && sess.role == Role::LocalMulti
                {
                    sess.active_line = if hwnd == sess.hwnd_bg_b { 1 } else { 0 };
                }
            });
            let delta = ((wp.0 >> 16) as i16) as i32;
            let step = if shift_down() { 10 } else { 1 };
            nudge_active(if delta > 0 { -step } else { step });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wp.0 as u16;
            if vk == VK_ESCAPE.0 {
                cancel_and_notify();
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                on_btn_click(BtnId::Finish);
                return LRESULT(0);
            }
            if vk == VK_TAB.0 {
                ACTIVE.with(|cell| {
                    let mut g = cell.borrow_mut();
                    if let Some(sess) = g.as_mut()
                        && (sess.dual || sess.role == Role::LocalMulti)
                    {
                        sess.active_line = 1 - sess.active_line;
                        render_lines(sess);
                    }
                });
                return LRESULT(0);
            }
            let step = if shift_down() { 10 } else { 1 };
            let axis = ACTIVE.with(|c| c.borrow().as_ref().map(|s| s.axis));
            match (axis, vk) {
                (Some(CalibrationAxis::Horizontal), v) if v == VK_UP.0 => nudge_active(-step),
                (Some(CalibrationAxis::Horizontal), v) if v == VK_DOWN.0 => nudge_active(step),
                (Some(CalibrationAxis::Vertical), v) if v == VK_LEFT.0 => nudge_active(-step),
                (Some(CalibrationAxis::Vertical), v) if v == VK_RIGHT.0 => nudge_active(step),
                _ => {}
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

unsafe extern "system" fn bar_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SETCURSOR => unsafe {
            let over = ACTIVE.with(|c| {
                c.borrow().as_ref().is_some_and(|s| {
                    if hwnd == s.hwnd_bar_b { s.hover_bar_b.is_some() } else { s.hover_btn.is_some() }
                })
            });
            if let Ok(cur) = LoadCursorW(None, if over { IDC_HAND } else { IDC_ARROW }) {
                SetCursor(Some(cur));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        },
        WM_MOUSEMOVE => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            ACTIVE.with(|cell| {
                let mut g = cell.borrow_mut();
                let Some(sess) = g.as_mut() else {
                    return;
                };
                let is_b = hwnd == sess.hwnd_bar_b;
                let tracking = if is_b { &mut sess.tracking_bar_b } else { &mut sess.tracking_bar };
                if !*tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    *tracking = true;
                }
                let btns = if is_b { &sess.bar_b_btns } else { &sess.bar_btns };
                let hit = btns.iter().find(|b| x >= b.l && x < b.r && y >= b.t && y < b.b).map(|b| b.id);
                let cur_hov = if is_b { &mut sess.hover_bar_b } else { &mut sess.hover_btn };
                if hit != *cur_hov {
                    *cur_hov = hit;
                    render_bar(sess);
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ACTIVE.with(|cell| {
                let mut g = cell.borrow_mut();
                if let Some(sess) = g.as_mut() {
                    let is_b = hwnd == sess.hwnd_bar_b;
                    if is_b {
                        sess.tracking_bar_b = false;
                        if sess.hover_bar_b.take().is_some() {
                            render_bar(sess);
                        }
                    } else {
                        sess.tracking_bar = false;
                        if sess.hover_btn.take().is_some() {
                            render_bar(sess);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let hit = ACTIVE.with(|cell| {
                cell.borrow().as_ref().and_then(|sess| {
                    let btns = if hwnd == sess.hwnd_bar_b { &sess.bar_b_btns } else { &sess.bar_btns };
                    btns.iter().find(|b| x >= b.l && x < b.r && y >= b.t && y < b.b).map(|b| b.id)
                })
            });
            if let Some(id) = hit {
                on_btn_click(id);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 as u16 == VK_ESCAPE.0 {
                cancel_and_notify();
                return LRESULT(0);
            }
            if wp.0 as u16 == VK_RETURN.0 {
                on_btn_click(BtnId::Finish);
                return LRESULT(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
