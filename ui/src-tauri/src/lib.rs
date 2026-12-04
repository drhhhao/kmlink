mod ipc_client;
mod store;

pub use ipc_client::AnchorRect;
use ipc_client::{AppSnapshot, CmdReply, DaemonEvent, UiCmd, WakeMsg};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow, WindowEvent};

const COLD_SHOW_FALLBACK_MS: u64 = 400;
const TRAY_BG_COLOR: Color = Color(0, 0, 0, 0);

fn settings_bg_color(dark: bool) -> Color {
    if dark {
        Color(0x15, 0x16, 0x11, 0xFF)
    } else {
        Color(0xFF, 0xFF, 0xFF, 0xFF)
    }
}

fn effective_theme_dark(raw_dark: bool, forced: Option<bool>) -> bool {
    forced.unwrap_or(raw_dark)
}

fn theme_event_dark(theme: &tauri::Theme) -> bool {
    effective_theme_dark(matches!(theme, tauri::Theme::Dark), store::forced_theme_dark())
}

/// 按 Chromium/WebView2 实测（1×/1.5×/2× DPI 一致）给出 `.tray-wrap` 初始高度：
/// 声音开启 389px（含声音路由行 53px），声音关闭 336px；
/// 即使冷启动命中 400ms 兜底也不会出现高度跳动。
fn tray_initial_shell_height(audio_enabled: bool) -> f64 {
    if audio_enabled { 389.0 } else { 336.0 }
}

fn tray_initial_window_size(audio_enabled: bool) -> (f64, f64) {
    (
        store::TRAY_SHELL_W + store::TRAY_PAD_X * 2.0,
        tray_initial_shell_height(audio_enabled) + store::TRAY_PAD_TOP + store::TRAY_PAD_BOT,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShowAction {
    ShowNow,
    WaitWithTimer(u64),
    AlreadyWaiting,
}

/// 冷启动首帧就绪门控：WebView2 尚未完成首次快照渲染与尺寸测量前推迟 `win.show()`，
/// 避免暗色模式冷启动白屏闪烁与托盘控制中心首帧高度跳动；配合 400ms 兜底定时器保证窗口绝不会卡死隐藏。
#[derive(Debug, Default)]
struct WindowGate {
    ready: bool,
    pending: bool,
    show_gen: u64,
}

impl WindowGate {
    fn request_show(&mut self) -> ShowAction {
        if self.ready {
            self.pending = false;
            return ShowAction::ShowNow;
        }
        if self.pending {
            return ShowAction::AlreadyWaiting;
        }
        self.pending = true;
        self.show_gen = self.show_gen.wrapping_add(1);
        ShowAction::WaitWithTimer(self.show_gen)
    }

    fn cancel_show(&mut self) {
        if self.pending {
            self.pending = false;
            self.show_gen = self.show_gen.wrapping_add(1);
        }
    }

    fn mark_ready(&mut self) -> bool {
        self.ready = true;
        if self.pending {
            self.pending = false;
            self.show_gen = self.show_gen.wrapping_add(1);
            true
        } else {
            false
        }
    }

    fn fire_fallback(&mut self, expected_gen: u64) -> bool {
        if self.pending && self.show_gen == expected_gen {
            self.pending = false;
            // 400ms 兜底已放行显示，后续再请求显示应立即响应（如重新聚焦），不再二次挂起 400ms
            self.ready = true;
            true
        } else {
            false
        }
    }

    fn is_pending(&self) -> bool {
        self.pending
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchConfig {
    pub daemon_mode: bool,
    pub initial_show: Option<String>,
    pub initial_anchor: Option<AnchorRect>,
    pub initial_page: Option<String>,
}

pub fn parse_args(args: &[String]) -> LaunchConfig {
    let mut daemon_mode = false;
    let mut initial_show: Option<String> = None;
    let mut initial_anchor: Option<AnchorRect> = None;
    let mut initial_page = std::env::var("KMLINK_PAGE").ok();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--daemon" => daemon_mode = true,
            "--show" => {
                if let Some(v) = args.get(i + 1) {
                    initial_show = Some(v.clone());
                    i += 1;
                }
            }
            "--anchor" => {
                if let Some(v) = args.get(i + 1) {
                    initial_anchor = AnchorRect::parse(v);
                    i += 1;
                }
            }
            "--page" => {
                if let Some(v) = args.get(i + 1) {
                    initial_page = Some(v.clone());
                    i += 1;
                }
            }
            "settings" => initial_show = Some("settings".into()),
            "tray" => initial_show = Some("tray".into()),
            _ => {}
        }
        i += 1;
    }

    LaunchConfig {
        daemon_mode,
        initial_show,
        initial_anchor,
        initial_page,
    }
}

pub fn run_from_args(args: &[String]) {
    run(parse_args(args));
}

struct UiState {
    daemon_mode: bool,
    initial_page: Option<String>,
    snapshot: Mutex<AppSnapshot>,
    daemon_connected: Mutex<bool>,
    tray_anchor: Mutex<AnchorRect>,
    tray_height: Mutex<f64>,
    tray_opened_at: Mutex<Option<Instant>>,
    tray_closed_at: Mutex<Option<Instant>>,
    /// 每次打开托盘递增加一，用于自动结束上一轮的失焦兜底监测线程。
    tray_open_gen: AtomicU64,
    /// 记录设置窗口当前应用的原生深浅色，避免重复触发 WebView2 背景重绘。
    settings_dark: Mutex<Option<bool>>,
    settings_gate: Mutex<WindowGate>,
    tray_gate: Mutex<WindowGate>,
}

fn emit_snapshot(app: &AppHandle, snap: &AppSnapshot) {
    let _ = app.emit("kmlink:snapshot", snap);
}

fn apply_settings_theme(win: &WebviewWindow, st: &UiState, dark: bool, force_dwm: bool) {
    let changed = {
        let mut g = st.settings_dark.lock().unwrap();
        if *g == Some(dark) {
            false
        } else {
            *g = Some(dark);
            true
        }
    };
    if (changed || force_dwm)
        && let Ok(hwnd) = win.hwnd()
    {
        store::apply_dwm_style(hwnd.0 as isize, dark);
    }
    if changed {
        let _ = win.set_background_color(Some(settings_bg_color(dark)));
    }
}

fn apply_settings_theme_on_app(app: &AppHandle, st: &UiState, dark: bool) {
    if let Some(win) = app.get_webview_window("settings") {
        apply_settings_theme(&win, st, dark, false);
    }
}

fn spawn_cold_show_fallback(app: AppHandle, label: &'static str, expected_gen: u64) {
    let _ = std::thread::Builder::new()
        .name(format!("{label}-show-fb"))
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(COLD_SHOW_FALLBACK_MS));
            let app_c = app.clone();
            let _ = app.run_on_main_thread(move || {
                let Some(st) = app_c.try_state::<Arc<UiState>>() else {
                    return;
                };
                let fire = match label {
                    "tray" => st.tray_gate.lock().unwrap().fire_fallback(expected_gen),
                    _ => st.settings_gate.lock().unwrap().fire_fallback(expected_gen),
                };
                if fire {
                    if label == "tray" {
                        show_tray_now_on_main(&app_c, false);
                    } else {
                        show_settings_now_on_main(&app_c, false);
                    }
                }
            });
        });
}

fn show_settings_now_on_main(app: &AppHandle, is_reopen: bool) {
    hide_tray_on_main(app);
    if let Some(win) = app.get_webview_window("settings") {
        let dark = store::system_dark();
        if let Some(st) = app.try_state::<Arc<UiState>>() {
            apply_settings_theme(&win, &st, dark, true);
        } else if let Ok(hwnd) = win.hwnd() {
            store::apply_dwm_style(hwnd.0 as isize, dark);
        }
        let _ = win.emit("kmlink:theme", dark);
        let _ = win.emit("kmlink:maximized", win.is_maximized().unwrap_or(false));
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        if let Ok(hwnd) = win.hwnd() {
            let _ = store::focus_hwnd(hwnd.0 as isize);
        }
        if is_reopen {
            let _ = win.emit("kmlink:settings-shown", ());
        }
    }
}

fn show_settings_on_main(app: &AppHandle) {
    hide_tray_on_main(app);
    let Some(st) = app.try_state::<Arc<UiState>>() else {
        return;
    };
    match st.settings_gate.lock().unwrap().request_show() {
        ShowAction::ShowNow => show_settings_now_on_main(app, true),
        ShowAction::WaitWithTimer(expected_gen) => {
            spawn_cold_show_fallback(app.clone(), "settings", expected_gen);
        }
        ShowAction::AlreadyWaiting => {}
    }
}

fn show_settings_window(app: &AppHandle) {
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || show_settings_on_main(&app_c));
}

fn hide_tray_on_main(app: &AppHandle) {
    if let Some(st) = app.try_state::<Arc<UiState>>() {
        st.tray_open_gen.fetch_add(1, Ordering::SeqCst);
        st.tray_gate.lock().unwrap().cancel_show();
    }
    if let Some(win) = app.get_webview_window("tray") {
        let was_visible = win.is_visible().unwrap_or(false);
        if was_visible {
            let _ = win.hide();
            if let Some(st) = app.try_state::<Arc<UiState>>() {
                *st.tray_closed_at.lock().unwrap() = Some(Instant::now());
            }
        }
    }
}

fn hide_tray_window(app: &AppHandle) {
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || hide_tray_on_main(&app_c));
}

/// 当 Windows 前台锁导致托盘弹窗打开后未能抢到焦点时，后台轻轮询前景窗口切换或窗口外点击并自动关闭，
/// 杜绝托盘控制中心在未获焦状态下无法点击外部关闭的问题（与原生 panel.rs 的 TIMER_FG 同源）。
fn spawn_tray_dismiss_guard(app: AppHandle, st: Arc<UiState>, open_gen: u64, tray_hwnd: isize, fg0: isize) {
    let _ = std::thread::Builder::new().name("tray-fg-guard".into()).spawn(move || {
        // 给刚打开留 180ms 稳定窗口，避免打开瞬间的鼠标状态误触发
        std::thread::sleep(Duration::from_millis(180));
        loop {
            if st.tray_open_gen.load(Ordering::SeqCst) != open_gen {
                return;
            }
            let fg = store::foreground_hwnd();
            if fg == tray_hwnd {
                // 已拿到真实焦点，此后交给原生 WindowEvent::Focused(false) 处理
                return;
            }
            if (fg != 0 && fg != fg0) || store::clicked_outside_hwnd(tray_hwnd) {
                hide_tray_window(&app);
                return;
            }
            std::thread::sleep(Duration::from_millis(90));
        }
    });
}

fn show_tray_now_on_main(app: &AppHandle, retrigger_anim: bool) {
    let Some(st) = app.try_state::<Arc<UiState>>() else {
        return;
    };
    let anchor = *st.tray_anchor.lock().unwrap();
    let h = *st.tray_height.lock().unwrap();
    if let Some(win) = app.get_webview_window("tray") {
        let dark = store::system_dark();
        apply_settings_theme_on_app(app, &st, dark);
        let _ = win.emit("kmlink:theme", dark);
        // 仅热重开时重播 ccPopIn 入场动画（并在 show 前投递），避免冷启动首次显示后立刻重建 DOM 闪烁
        if retrigger_anim {
            let _ = win.emit("kmlink:tray-opened", ());
        }
        let mut tray_hwnd_raw = 0isize;
        if let Ok(hwnd) = win.hwnd() {
            tray_hwnd_raw = hwnd.0 as isize;
            store::position_tray_hwnd(tray_hwnd_raw, anchor, h);
        }
        let open_gen = st.tray_open_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *st.tray_opened_at.lock().unwrap() = Some(Instant::now());
        let _ = win.show();
        let _ = win.set_focus();
        let focused = if tray_hwnd_raw != 0 {
            store::focus_hwnd(tray_hwnd_raw)
        } else {
            true
        };
        if !focused && tray_hwnd_raw != 0 {
            let fg0 = store::foreground_hwnd();
            spawn_tray_dismiss_guard(app.clone(), st.inner().clone(), open_gen, tray_hwnd_raw, fg0);
        }
    }
}

fn open_tray_on_main(app: &AppHandle, anchor: AnchorRect) {
    let Some(st) = app.try_state::<Arc<UiState>>() else {
        return;
    };
    *st.tray_anchor.lock().unwrap() = anchor;
    match st.tray_gate.lock().unwrap().request_show() {
        ShowAction::ShowNow => show_tray_now_on_main(app, true),
        ShowAction::WaitWithTimer(expected_gen) => {
            let dark = store::system_dark();
            apply_settings_theme_on_app(app, &st, dark);
            if let Some(win) = app.get_webview_window("tray") {
                let _ = win.emit("kmlink:theme", dark);
            }
            spawn_cold_show_fallback(app.clone(), "tray", expected_gen);
        }
        ShowAction::AlreadyWaiting => {}
    }
}

fn toggle_tray_from_bg(app: &AppHandle, anchor: AnchorRect) {
    // 提前同步系统深浅色到托盘窗口，避免设置窗隐藏期间切换主题导致弹出首帧配色滞后
    if let Some(win) = app.get_webview_window("tray") {
        let _ = win.emit("kmlink:theme", store::system_dark());
    }
    // 在后台线程提前刷新最新快照（绝不把阻塞管道 I/O 放到 UI 主线程）
    if let Some(st) = app.try_state::<Arc<UiState>>()
        && let Some(reply) = ipc_client::send_cmd(&UiCmd::GetSnapshot)
        && let Some(snap) = reply.snapshot
    {
        *st.snapshot.lock().unwrap() = snap.clone();
        emit_snapshot(app, &snap);
    }
    let app_c = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(st) = app_c.try_state::<Arc<UiState>>() else {
            return;
        };
        if let Some(win) = app_c.get_webview_window("tray") {
            let is_pending = st.tray_gate.lock().unwrap().is_pending();
            if win.is_visible().unwrap_or(false) || is_pending {
                hide_tray_on_main(&app_c);
                return;
            }
            // 刚因点击托盘图标失焦关闭时，260ms 内不立即重开
            let just_closed = st
                .tray_closed_at
                .lock()
                .unwrap()
                .is_some_and(|t| t.elapsed() < Duration::from_millis(260));
            if just_closed {
                return;
            }
        }
        open_tray_on_main(&app_c, anchor);
    });
}

// ───────────────────────── Tauri Commands ─────────────────────────

#[tauri::command]
async fn get_snapshot(state: State<'_, Arc<UiState>>) -> Result<AppSnapshot, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(reply) = ipc_client::send_cmd(&UiCmd::GetSnapshot)
            && let Some(snap) = reply.snapshot
        {
            *st.snapshot.lock().unwrap() = snap.clone();
            return snap;
        }
        let off = store::build_offline_snapshot();
        *st.snapshot.lock().unwrap() = off.clone();
        off
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn send_command(app: AppHandle, state: State<'_, Arc<UiState>>, cmd: UiCmd) -> Result<CmdReply, String> {
    let is_quit = matches!(cmd, UiCmd::Quit);
    let st = state.inner().clone();
    let reply = tauri::async_runtime::spawn_blocking(move || match ipc_client::send_cmd(&cmd) {
        Some(r) => r,
        None => store::handle_offline_cmd(cmd),
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Some(snap) = &reply.snapshot {
        *st.snapshot.lock().unwrap() = snap.clone();
        emit_snapshot(&app, snap);
    }
    if is_quit {
        hide_tray_window(&app);
        app.exit(0);
    }
    Ok(reply)
}

#[tauri::command]
fn get_initial_meta(state: State<'_, Arc<UiState>>) -> serde_json::Value {
    serde_json::json!({
        "dark": store::system_dark(),
        "theme_locked": store::forced_theme_dark().is_some(),
        "initial_page": state.initial_page,
        "daemon_mode": state.daemon_mode,
        "platform": "windows",
    })
}

#[tauri::command]
fn win_minimize(app: AppHandle) {
    if let Some(win) = app.get_webview_window("settings") {
        let _ = win.minimize();
    }
}

#[tauri::command]
fn win_toggle_maximize(app: AppHandle) -> bool {
    if let Some(win) = app.get_webview_window("settings") {
        let is_max = win.is_maximized().unwrap_or(false);
        if is_max {
            let _ = win.unmaximize();
        } else {
            let _ = win.maximize();
        }
        return win.is_maximized().unwrap_or(!is_max);
    }
    false
}

#[tauri::command]
fn win_is_maximized(app: AppHandle) -> bool {
    app.get_webview_window("settings")
        .and_then(|win| win.is_maximized().ok())
        .unwrap_or(false)
}

#[tauri::command]
fn win_close(app: AppHandle, state: State<'_, Arc<UiState>>) {
    if state.daemon_mode {
        state.settings_gate.lock().unwrap().cancel_show();
        if let Some(win) = app.get_webview_window("settings") {
            let _ = win.hide();
        }
    } else {
        app.exit(0);
    }
}

#[tauri::command]
fn hide_tray(app: AppHandle) {
    hide_tray_on_main(&app);
}

#[tauri::command]
fn open_settings_from_tray(app: AppHandle) {
    show_settings_on_main(&app);
}

#[tauri::command]
fn resize_tray(app: AppHandle, state: State<'_, Arc<UiState>>, height: f64) {
    if !height.is_finite() {
        return;
    }
    let h = height.clamp(220.0, 560.0);
    {
        let mut g = state.tray_height.lock().unwrap();
        if (*g - h).abs() < 0.5 {
            return;
        }
        *g = h;
    }
    let anchor = *state.tray_anchor.lock().unwrap();
    if let Some(win) = app.get_webview_window("tray")
        && let Ok(hwnd) = win.hwnd()
    {
        store::position_tray_hwnd(hwnd.0 as isize, anchor, h);
    }
}

#[tauri::command]
fn window_ready(app: AppHandle, state: State<'_, Arc<UiState>>, label: String, height: Option<f64>) {
    match label.as_str() {
        "tray" => {
            let mut height_changed = false;
            if let Some(raw_h) = height
                && raw_h.is_finite()
                && raw_h > 100.0
            {
                let h = raw_h.clamp(220.0, 560.0);
                let mut g = state.tray_height.lock().unwrap();
                if (*g - h).abs() >= 0.5 {
                    *g = h;
                    height_changed = true;
                }
            }
            let should_show = state.tray_gate.lock().unwrap().mark_ready();
            if should_show {
                show_tray_now_on_main(&app, false);
            } else if height_changed
                && let Some(win) = app.get_webview_window("tray")
                && win.is_visible().unwrap_or(false)
                && let Ok(hwnd) = win.hwnd()
            {
                let anchor = *state.tray_anchor.lock().unwrap();
                let h = *state.tray_height.lock().unwrap();
                store::position_tray_hwnd(hwnd.0 as isize, anchor, h);
            }
        }
        "settings" => {
            let should_show = state.settings_gate.lock().unwrap().mark_ready();
            if should_show {
                show_settings_now_on_main(&app, false);
            }
        }
        _ => {}
    }
}

#[tauri::command]
async fn copy_text(text: String, secret: bool) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || store::copy_clipboard_text(&text, secret))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn sync_window_theme(app: AppHandle, state: State<'_, Arc<UiState>>, dark: bool) {
    let effective = effective_theme_dark(dark, store::forced_theme_dark());
    apply_settings_theme_on_app(&app, &state, effective);
}

// ───────────────────────── 后台事件订阅线程 ─────────────────────────

fn spawn_daemon_event_loop(app: AppHandle, state: Arc<UiState>) {
    let _ = std::thread::Builder::new().name("ipc-sub".into()).spawn(move || {
        let started = Instant::now();
        let mut ever_connected = false;
        loop {
            match ipc_client::connect_events() {
                Some(mut reader) => {
                    ever_connected = true;
                    *state.daemon_connected.lock().unwrap() = true;
                    while let Some(line) = reader.read_line() {
                        let Ok(ev) = serde_json::from_str::<DaemonEvent>(&line) else {
                            continue;
                        };
                        match ev {
                            DaemonEvent::Snapshot { snapshot } => {
                                *state.snapshot.lock().unwrap() = snapshot.clone();
                                emit_snapshot(&app, &snapshot);
                            }
                            DaemonEvent::ShowSettings => {
                                show_settings_window(&app);
                            }
                            DaemonEvent::ToggleTray { anchor } => {
                                toggle_tray_from_bg(&app, anchor);
                            }
                            DaemonEvent::HideTray => {
                                hide_tray_window(&app);
                            }
                            DaemonEvent::Shutdown => {
                                app.exit(0);
                                return;
                            }
                        }
                    }
                    // 管道断开：若是 daemon 伴随模式且后台已经退出，随之退出
                    *state.daemon_connected.lock().unwrap() = false;
                    if state.daemon_mode && ever_connected && !store::daemon_running() {
                        app.exit(0);
                        return;
                    }
                    let off = store::build_offline_snapshot();
                    *state.snapshot.lock().unwrap() = off.clone();
                    emit_snapshot(&app, &off);
                }
                None => {
                    let orphan = state.daemon_mode
                        && !store::daemon_running()
                        && (ever_connected || started.elapsed() >= Duration::from_secs(5));
                    if orphan {
                        app.exit(0);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(600));
                }
            }
        }
    });
}

// ───────────────────────── 入口与单实例 ─────────────────────────

pub fn run(cfg: LaunchConfig) {
    // 若已有 Tauri UI 实例在运行，直接唤醒它并退出
    if store::ui_already_running() {
        let wake = match cfg.initial_show.as_deref() {
            Some("tray") => WakeMsg::ToggleTray {
                anchor: cfg.initial_anchor.unwrap_or_default(),
            },
            _ => WakeMsg::ShowSettings,
        };
        let _ = ipc_client::send_wake(&wake);
        return;
    }

    let init_snap = ipc_client::send_cmd(&UiCmd::GetSnapshot)
        .and_then(|r| r.snapshot)
        .unwrap_or_else(store::build_offline_snapshot);

    let init_audio_enabled = init_snap.audio_enabled;
    let init_h = tray_initial_shell_height(init_audio_enabled);
    let tray_init_size = tray_initial_window_size(init_audio_enabled);
    let init_dark = store::system_dark();
    let state = Arc::new(UiState {
        daemon_mode: cfg.daemon_mode,
        initial_page: cfg.initial_page,
        snapshot: Mutex::new(init_snap),
        daemon_connected: Mutex::new(false),
        tray_anchor: Mutex::new(cfg.initial_anchor.unwrap_or_default()),
        tray_height: Mutex::new(init_h),
        tray_opened_at: Mutex::new(None),
        tray_closed_at: Mutex::new(None),
        tray_open_gen: AtomicU64::new(0),
        settings_dark: Mutex::new(Some(init_dark)),
        settings_gate: Mutex::new(WindowGate::default()),
        tray_gate: Mutex::new(WindowGate::default()),
    });

    let init_show = cfg.initial_show;
    let init_anchor = cfg.initial_anchor;

    tauri::Builder::default()
        .manage(state.clone())
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            send_command,
            get_initial_meta,
            win_minimize,
            win_toggle_maximize,
            win_is_maximized,
            win_close,
            hide_tray,
            open_settings_from_tray,
            resize_tray,
            window_ready,
            copy_text,
            sync_window_theme,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let data_dir = store::webview_data_dir();

            // 两个窗口共用同一个可写 WebView2 用户数据目录（管理员与普通权限隔离，避免跨权限锁文件冲突），
            // 并设置与深浅色一致的原生 WebView2 背景色（settings 匹配 --win-bg，tray 透明）与精确初始尺寸，
            // 根除暗色冷启动白屏闪烁与托盘首帧裁剪/高度跳动。
            for wc in app.config().app.windows.iter() {
                let is_tray = wc.label == "tray";
                let bg = if is_tray {
                    TRAY_BG_COLOR
                } else {
                    settings_bg_color(init_dark)
                };
                let mut builder = tauri::WebviewWindowBuilder::from_config(app.handle(), wc)?
                    .data_directory(data_dir.clone())
                    .background_color(bg);
                if is_tray {
                    builder = builder.inner_size(tray_init_size.0, tray_init_size.1);
                }
                builder.build()?;
            }

            // 应用 Windows 11 原生 DWM 圆角与暗色边框
            if let Some(win) = app.get_webview_window("settings") {
                if let Ok(hwnd) = win.hwnd() {
                    store::apply_dwm_style(hwnd.0 as isize, init_dark);
                }
                let h_close = handle.clone();
                let st_settings = state.clone();
                let daemon_mode = state.daemon_mode;
                let last_max = Arc::new(AtomicBool::new(false));
                win.on_window_event(move |ev| match ev {
                    WindowEvent::CloseRequested { api, .. } => {
                        if daemon_mode {
                            api.prevent_close();
                            st_settings.settings_gate.lock().unwrap().cancel_show();
                            if let Some(w) = h_close.get_webview_window("settings") {
                                let _ = w.hide();
                            }
                        } else {
                            h_close.exit(0);
                        }
                    }
                    WindowEvent::Resized(_) => {
                        if let Some(w) = h_close.get_webview_window("settings") {
                            let max = w.is_maximized().unwrap_or(false);
                            if last_max.swap(max, Ordering::SeqCst) != max {
                                let _ = w.emit("kmlink:maximized", max);
                            }
                        }
                    }
                    WindowEvent::ThemeChanged(theme) => {
                        let dark = theme_event_dark(theme);
                        apply_settings_theme_on_app(&h_close, &st_settings, dark);
                        let _ = h_close.emit("kmlink:theme", dark);
                    }
                    _ => {}
                });
            }

            // 托盘控制中心失焦自动隐藏（含刚打开 160ms 防误关保护）+ 系统深浅色同步
            if let Some(tray) = app.get_webview_window("tray") {
                let h_tray = handle.clone();
                let st_tray = state.clone();
                tray.on_window_event(move |ev| match ev {
                    WindowEvent::Focused(false) => {
                        let just_opened = st_tray
                            .tray_opened_at
                            .lock()
                            .unwrap()
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(160));
                        if !just_opened {
                            hide_tray_on_main(&h_tray);
                        }
                    }
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        hide_tray_on_main(&h_tray);
                    }
                    WindowEvent::ThemeChanged(theme) => {
                        let dark = theme_event_dark(theme);
                        apply_settings_theme_on_app(&h_tray, &st_tray, dark);
                        let _ = h_tray.emit("kmlink:theme", dark);
                    }
                    _ => {}
                });
            }

            // 启动后台事件管道订阅 + UI 单实例唤醒管道
            spawn_daemon_event_loop(handle.clone(), state.clone());
            {
                let h_wake = handle.clone();
                ipc_client::spawn_wake_server(move |msg| match msg {
                    WakeMsg::ShowSettings => show_settings_window(&h_wake),
                    WakeMsg::ToggleTray { anchor } => toggle_tray_from_bg(&h_wake, anchor),
                });
            }

            // 按启动参数决定首屏显示哪个窗口（冷启动等待前端首帧就绪或 400ms 兜底后再 show）
            match init_show.as_deref() {
                Some("tray") => open_tray_on_main(&handle, init_anchor.unwrap_or_default()),
                Some("none") => {}
                _ => show_settings_on_main(&handle),
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("运行 kmlink Tauri 界面失败");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_start_gate_ready_before_fallback() {
        let mut g = WindowGate::default();
        // 冷启动首次请求显示：等待前端就绪，返回定时器代数
        let ShowAction::WaitWithTimer(gen1) = g.request_show() else {
            panic!("expected WaitWithTimer on cold start");
        };
        assert!(g.is_pending());
        // 重复请求不重开新定时器、不推迟兜底截止时间
        assert_eq!(g.request_show(), ShowAction::AlreadyWaiting);
        // 前端在 400ms 内完成首帧渲染并上报 ready：立刻显示，旧兜底作废
        assert!(g.mark_ready());
        assert!(!g.is_pending());
        assert!(!g.fire_fallback(gen1));
        // 后续再次打开直接显示，不再等待
        assert_eq!(g.request_show(), ShowAction::ShowNow);
    }

    #[test]
    fn cold_start_gate_fallback_then_late_ready() {
        let mut g = WindowGate::default();
        let ShowAction::WaitWithTimer(gen1) = g.request_show() else {
            panic!("expected WaitWithTimer");
        };
        // 前端超过 400ms 未就绪：兜底定时器触发显示
        assert!(g.fire_fallback(gen1));
        assert!(!g.is_pending());
        // 同代数兜底不会二次触发
        assert!(!g.fire_fallback(gen1));
        // 兜底已放行后、即使晚到的 window_ready 尚未到达，再次请求显示也必须立即聚焦，绝不再挂起 400ms
        assert_eq!(g.request_show(), ShowAction::ShowNow);
        // 随后前端就绪到达：仅记录 ready，不重复弹出
        assert!(!g.mark_ready());
        assert_eq!(g.request_show(), ShowAction::ShowNow);
    }

    #[test]
    fn cold_start_gate_cancel_and_background_ready() {
        // 场景 A：冷启动请求打开托盘，尚未就绪时被隐藏/切去设置取消
        let mut g = WindowGate::default();
        let ShowAction::WaitWithTimer(gen1) = g.request_show() else {
            panic!("expected WaitWithTimer");
        };
        g.cancel_show();
        assert!(!g.is_pending());
        assert!(!g.fire_fallback(gen1));
        assert!(!g.mark_ready());

        // 场景 B：--show none 后台就绪后再打开
        let mut bg = WindowGate::default();
        assert!(!bg.mark_ready());
        assert_eq!(bg.request_show(), ShowAction::ShowNow);
    }

    #[test]
    fn window_background_colors_and_theme_override() {
        assert_eq!(settings_bg_color(true), Color(0x15, 0x16, 0x11, 0xFF));
        assert_eq!(settings_bg_color(false), Color(0xFF, 0xFF, 0xFF, 0xFF));
        assert_eq!(TRAY_BG_COLOR, Color(0, 0, 0, 0));

        // KMLINK_THEME 强制锁定时，无论 OS/前端传什么值均不得覆盖
        assert!(effective_theme_dark(false, Some(true)));
        assert!(!effective_theme_dark(true, Some(false)));
        assert!(effective_theme_dark(true, None));
        assert!(!effective_theme_dark(false, None));

        // 托盘初始窗口尺寸与 Chromium/WebView2 实测外壳 + 外边距（40/42）严格对齐，避免冷启动首帧裁剪或高度跳动
        assert_eq!(tray_initial_window_size(true), (372.0, 431.0));
        assert_eq!(tray_initial_window_size(false), (372.0, 378.0));
    }

    #[test]
    fn parse_args_supports_subcommand_flags_and_positionals() {
        let s = |v: &[&str]| -> Vec<String> { v.iter().map(|x| (*x).to_string()).collect() };

        let cfg = parse_args(&s(&[
            "--daemon",
            "--show",
            "tray",
            "--anchor",
            "100,1040,132,1072",
            "--page",
            "conn",
        ]));
        assert!(cfg.daemon_mode);
        assert_eq!(cfg.initial_show.as_deref(), Some("tray"));
        assert_eq!(
            cfg.initial_anchor,
            Some(AnchorRect { left: 100, top: 1040, right: 132, bottom: 1072 })
        );
        assert_eq!(cfg.initial_page.as_deref(), Some("conn"));

        let cfg2 = parse_args(&s(&["--daemon", "--show", "none"]));
        assert!(cfg2.daemon_mode);
        assert_eq!(cfg2.initial_show.as_deref(), Some("none"));
        assert_eq!(cfg2.initial_anchor, None);

        let cfg3 = parse_args(&s(&["settings"]));
        assert!(!cfg3.daemon_mode);
        assert_eq!(cfg3.initial_show.as_deref(), Some("settings"));
    }
}
