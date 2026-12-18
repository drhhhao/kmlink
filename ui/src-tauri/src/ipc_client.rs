//! Named Pipe 客户端：与纯 Rust 后台 `kmlink.exe` 通信，并提供 UI 单实例唤醒管道。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, FlushFileBuffers,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{BOOL, PCWSTR, PWSTR};

pub const DAEMON_PIPE_PREFIX: &str = r"\\.\pipe\kmlink-ipc";
pub const UI_WAKE_PIPE: &str = r"\\.\pipe\kmlink-ui-wake";
const MAX_LINE_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
    pub dpi: Option<u32>,
    pub primary: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    #[serde(default)]
    pub orientation: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PendingRotationInfo {
    pub node_id: String,
    pub node_num: u8,
    pub node_name: String,
    pub role_label: String,
    pub orientation: u16,
    pub prev_orientation: u16,
    pub expires_at_ms: u64,
    pub total_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutState {
    pub side: String,
    pub offset: i32,
    pub scale: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub state: String,
    pub version: String,
    pub pct: u8,
    pub error: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodePos {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
}

impl Default for NodePos {
    fn default() -> Self {
        Self { x: 0, y: 0, scale: 1.0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CanvasSnapshot {
    pub rev: u64,
    pub local_pos: NodePos,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerSnapshot {
    pub id: String,
    pub num: u8,
    pub name: String,
    pub config_addr: String,
    pub addr: String,
    pub connected: bool,
    pub via_usb: bool,
    /// "configured" | "discovered" | "inbound"
    pub source: String,
    pub app_version: String,
    pub caps: u32,
    pub supports_multi: bool,
    pub supports_upd: bool,
    pub monitors: Vec<MonitorInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_monitors: Vec<MonitorInfo>,
    pub monitors_known: bool,
    #[serde(default)]
    pub supports_monitor_shield: bool,
    #[serde(default)]
    pub supports_rotate: bool,
    #[serde(default)]
    pub supports_calibrate: bool,
    pub pos: NodePos,
    pub driving: bool,
    pub driven_by: bool,
    pub kbd_out: bool,
    pub last_error: String,
    #[serde(default)]
    pub paused: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisconnectedPeer {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub daemon_running: bool,
    pub app_version: String,

    pub connected: bool,
    pub paused: bool,
    pub via_usb: bool,
    pub peer_name: String,
    pub peer_addr: String,
    pub peer_app: String,
    pub peer_upd: bool,
    pub last_error: String,
    pub kbd_out: bool,

    pub local_name: String,
    pub local_ips: Vec<String>,
    pub port: u16,
    pub me_one: bool,
    pub local_num: u8,
    pub peer_num: u8,

    pub peer_config: String,
    pub key: String,

    pub local_monitors: Vec<MonitorInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_hidden_monitors: Vec<MonitorInfo>,
    pub peer_monitors: Vec<MonitorInfo>,
    pub peer_known: bool,
    pub layout: LayoutState,

    pub share_mouse: bool,
    pub share_keyboard: bool,
    pub mouse_speed: f64,
    pub kbd_follow: bool,

    pub audio_enabled: bool,
    pub audio_slot: usize,
    pub audio_last_slot: usize,
    pub audio_hint: String,
    pub audio_volume: f32,

    pub clip_enabled: bool,
    pub clip_files: bool,
    pub clip_notify: bool,
    pub clip_images: bool,

    pub autostart: bool,
    pub hotkey_vk: u32,
    pub hotkey_label: String,

    pub update: UpdateInfo,

    // ── 多电脑扩展字段（向后兼容旧版后台：缺省时走 #[serde(default)]） ──
    #[serde(default)]
    pub local_id: String,
    #[serde(default)]
    pub connected_count: u32,
    #[serde(default)]
    pub supports_multi: bool,
    #[serde(default)]
    pub canvas: CanvasSnapshot,
    #[serde(default)]
    pub peers: Vec<PeerSnapshot>,
    #[serde(default)]
    pub audio_target: String,
    #[serde(default)]
    pub audio_last_target: String,
    #[serde(default)]
    pub disconnected_peers: Vec<DisconnectedPeer>,
    #[serde(default)]
    pub supports_local_rotate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_rotation: Option<PendingRotationInfo>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl AnchorRect {
    pub fn parse(s: &str) -> Option<Self> {
        let mut it = s.split(',').map(|x| x.trim().parse::<i32>().ok());
        Some(Self {
            left: it.next()??,
            top: it.next()??,
            right: it.next()??,
            bottom: it.next()??,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum UiCmd {
    GetSnapshot,
    SetPause { paused: bool },
    SetShare { mouse: Option<bool>, keyboard: Option<bool> },
    SetMouseSpeed { speed: f64 },
    SetKbdFollow { enabled: bool },
    SetAudioSlot { slot: usize },
    SetAudioToggle { enabled: bool },
    SetAudioVolume { volume: f32 },
    SetClipboard { enabled: Option<bool>, files: Option<bool>, notify: Option<bool> },
    SetLayout { side: String, offset: i32, scale: f64 },
    SetLocalName { name: String },
    RenamePeer { name: String },
    SetPeerAddr { peer: String },
    SetKey { key: String },
    RotateKey,
    SetAutostart { enabled: bool },
    SetHotkey { vk: u32 },
    CheckUpdate,
    StartUpdate,
    OpenSettings,
    OpenConfigDir,
    Quit,
    // ── 多电脑扩展命令 ──
    AddPeer { addr: String },
    RemovePeer {
        #[serde(default)]
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        addr: Option<String>,
    },
    RenamePeerById { id: String, name: String },
    SetCanvas { nodes: BTreeMap<String, NodePos> },
    SetCanvasNode { id: String, x: i32, y: i32, scale: f64 },
    SetAudioTarget { target: String },
    SetPeerPause { id: String, paused: bool },
    ReconnectPeer {
        #[serde(default)]
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        addr: Option<String>,
    },
    ForgetDisconnectedPeer { id: String },
    SetMonitorHidden {
        #[serde(default)]
        node_id: String,
        key: String,
        hidden: bool,
    },
    RestoreAllMonitors,
    SetMonitorOrientation {
        #[serde(default)]
        node_id: String,
        key: String,
        orientation: u16,
    },
    ConfirmMonitorOrientation {
        #[serde(default)]
        node_id: String,
        keep: bool,
    },
    StartCalibration {
        peer_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        axis: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dual: Option<bool>,
    },
    StartLocalCalibration {
        #[serde(default)]
        node_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        axis: Option<String>,
    },
    CancelCalibration,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CmdReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<AppSnapshot>,
}

impl CmdReply {
    pub fn ok(snapshot: AppSnapshot) -> Self {
        Self { ok: true, error: None, snapshot: Some(snapshot) }
    }
    pub fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, error: Some(msg.into()), snapshot: None }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DaemonEvent {
    Snapshot { snapshot: AppSnapshot },
    ShowSettings,
    ToggleTray { anchor: AnchorRect },
    HideTray,
    Shutdown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "wake", rename_all = "snake_case")]
pub enum WakeMsg {
    ShowSettings,
    ToggleTray { anchor: AnchorRect },
}

pub struct PipeHandle(HANDLE);
unsafe impl Send for PipeHandle {}

impl PipeHandle {
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for PipeHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn connect_pipe(name: &str, read_only: bool, timeout_ms: u32) -> Option<PipeHandle> {
    let wname = wide(name);
    let access = if read_only {
        FILE_GENERIC_READ.0
    } else {
        (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0
    };
    for _ in 0..6 {
        let r = unsafe {
            CreateFileW(
                PCWSTR(wname.as_ptr()),
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match r {
            Ok(h) if !h.is_invalid() => return Some(PipeHandle(h)),
            Ok(_) => return None,
            Err(e) if WIN32_ERROR::from_error(&e) == Some(ERROR_PIPE_BUSY) => {
                let _ = unsafe { WaitNamedPipeW(PCWSTR(wname.as_ptr()), timeout_ms) };
            }
            Err(_) => return None,
        }
    }
    None
}

pub fn write_all(h: HANDLE, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let mut written = 0u32;
        let ok = unsafe { WriteFile(h, Some(data), Some(&mut written), None).is_ok() };
        if !ok || written == 0 {
            return false;
        }
        data = &data[written as usize..];
    }
    true
}

/// 带缓冲的按行读取器（4 KiB 块读，保留跨行余留字节，供事件流持续消费）。
pub struct PipeLineReader {
    pipe: PipeHandle,
    buf: Vec<u8>,
    pos: usize,
}

impl PipeLineReader {
    pub fn new(pipe: PipeHandle) -> Self {
        Self { pipe, buf: Vec::with_capacity(4096), pos: 0 }
    }

    pub fn read_line(&mut self) -> Option<String> {
        read_line_buffered(self.pipe.raw(), &mut self.buf, &mut self.pos)
    }
}

fn read_line_buffered(h: HANDLE, buf: &mut Vec<u8>, pos: &mut usize) -> Option<String> {
    let mut out = Vec::with_capacity(512);
    let mut chunk = [0u8; 4096];
    loop {
        if *pos < buf.len() {
            if let Some(rel) = buf[*pos..].iter().position(|&b| b == b'\n') {
                let end = *pos + rel;
                let slice = &buf[*pos..end];
                let trimmed = slice.strip_suffix(b"\r").unwrap_or(slice);
                if out.len() + trimmed.len() > MAX_LINE_BYTES {
                    return None;
                }
                out.extend_from_slice(trimmed);
                *pos = end + 1;
                if *pos >= buf.len() {
                    buf.clear();
                    *pos = 0;
                }
                return String::from_utf8(out).ok();
            }
            let slice = &buf[*pos..];
            if out.len() + slice.len() > MAX_LINE_BYTES {
                return None;
            }
            out.extend_from_slice(slice);
            buf.clear();
            *pos = 0;
        }
        let mut got = 0u32;
        let r = unsafe { ReadFile(h, Some(&mut chunk), Some(&mut got), None) };
        match r {
            Ok(()) if got > 0 => {
                buf.extend_from_slice(&chunk[..got as usize]);
            }
            Ok(()) => {
                if !out.is_empty() {
                    if out.last() == Some(&b'\r') {
                        out.pop();
                    }
                    return String::from_utf8(out).ok();
                }
                return None;
            }
            Err(e) => {
                let code = WIN32_ERROR::from_error(&e);
                if code == Some(ERROR_MORE_DATA) && got > 0 {
                    buf.extend_from_slice(&chunk[..got as usize]);
                    continue;
                }
                if code == Some(ERROR_BROKEN_PIPE) && !out.is_empty() {
                    if out.last() == Some(&b'\r') {
                        out.pop();
                    }
                    return String::from_utf8(out).ok();
                }
                return None;
            }
        }
    }
}

pub fn read_line(h: HANDLE) -> Option<String> {
    let mut buf = Vec::with_capacity(4096);
    let mut pos = 0;
    read_line_buffered(h, &mut buf, &mut pos)
}

struct OwnedSd(PSECURITY_DESCRIPTOR);
impl Drop for OwnedSd {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

/// 与后台管道同构的 Medium-IL SDDL 安全描述符：让非管理员的二次启动也能唤醒管理员权限的首个 UI 实例。
fn pipe_security_descriptor() -> Option<OwnedSd> {
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
        let mut need = 0u32;
        let _ = GetTokenInformation(tok, TokenUser, None, 0, &mut need);
        if need == 0 || need > 4096 {
            let _ = CloseHandle(tok);
            return None;
        }
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr().cast()), need, &mut need).is_ok();
        let _ = CloseHandle(tok);
        if !ok {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_pw = PWSTR::null();
        ConvertSidToStringSidW(tu.User.Sid, &mut sid_pw).ok()?;
        let sid_str = sid_pw.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(sid_pw.0.cast())));
        let sid = sid_str?;
        let sddl = format!("D:(A;;GA;;;{sid})(A;;GA;;;BA)(A;;GA;;;SY)S:(ML;;NW;;;ME)");
        let w = wide(&sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(w.as_ptr()), SDDL_REVISION_1, &mut sd, None)
            .ok()?;
        Some(OwnedSd(sd))
    }
}

pub fn send_cmd(cmd: &UiCmd) -> Option<CmdReply> {
    let pipe = format!("{DAEMON_PIPE_PREFIX}-cmd");
    let h = connect_pipe(&pipe, false, 600)?;
    let mut line = serde_json::to_string(cmd).ok()?;
    line.push('\n');
    if !write_all(h.raw(), line.as_bytes()) {
        return None;
    }
    let resp = read_line(h.raw())?;
    serde_json::from_str(&resp).ok()
}

pub fn connect_events() -> Option<PipeLineReader> {
    let pipe = format!("{DAEMON_PIPE_PREFIX}-events");
    connect_pipe(&pipe, true, 500).map(PipeLineReader::new)
}

/// 唤醒已运行的单实例 UI（冷启动竞态下首个实例可能还在初始化 WebView2，重试等待最多 1.5s）。
pub fn send_wake_to(pipe_name: &str, msg: &WakeMsg, max_wait: Duration) -> bool {
    let wname = wide(pipe_name);
    let access = (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0;
    let deadline = Instant::now() + max_wait;
    let h = loop {
        let r = unsafe {
            CreateFileW(
                PCWSTR(wname.as_ptr()),
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match r {
            Ok(h) if !h.is_invalid() => break PipeHandle(h),
            Err(e) if WIN32_ERROR::from_error(&e) == Some(ERROR_PIPE_BUSY) => {
                if Instant::now() >= deadline {
                    return false;
                }
                let _ = unsafe { WaitNamedPipeW(PCWSTR(wname.as_ptr()), 150) };
            }
            Err(e) if WIN32_ERROR::from_error(&e) == Some(ERROR_FILE_NOT_FOUND) => {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(45));
            }
            _ => return false,
        }
    };
    let Ok(mut line) = serde_json::to_string(msg) else {
        return false;
    };
    line.push('\n');
    write_all(h.raw(), line.as_bytes())
}

pub fn send_wake(msg: &WakeMsg) -> bool {
    send_wake_to(UI_WAKE_PIPE, msg, Duration::from_millis(1500))
}

pub fn spawn_wake_server_on(pipe_name: String, on_wake: impl Fn(WakeMsg) + Send + Sync + 'static) {
    let _ = std::thread::Builder::new().name("ui-wake".into()).spawn(move || {
        let wname = wide(&pipe_name);
        let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        loop {
            let sd = pipe_security_descriptor();
            let sa = sd.as_ref().map(|s| SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: s.0.0,
                bInheritHandle: BOOL(0),
            });
            let create = |attrs: Option<*const SECURITY_ATTRIBUTES>| unsafe {
                CreateNamedPipeW(
                    PCWSTR(wname.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    mode,
                    PIPE_UNLIMITED_INSTANCES,
                    8192,
                    8192,
                    0,
                    attrs,
                )
            };
            let h = create(sa.as_ref().map(|x| x as *const SECURITY_ATTRIBUTES));
            let h = if (h.is_invalid() || h == INVALID_HANDLE_VALUE) && sa.is_some() {
                create(None)
            } else {
                h
            };
            if h.is_invalid() || h == INVALID_HANDLE_VALUE {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            let pipe = PipeHandle(h);
            let connected = unsafe {
                match ConnectNamedPipe(pipe.raw(), None) {
                    Ok(()) => true,
                    Err(e) => WIN32_ERROR::from_error(&e) == Some(ERROR_PIPE_CONNECTED),
                }
            };
            if !connected {
                continue;
            }
            if let Some(line) = read_line(pipe.raw())
                && let Ok(msg) = serde_json::from_str::<WakeMsg>(&line)
            {
                on_wake(msg);
            }
            unsafe {
                let _ = FlushFileBuffers(pipe.raw());
                let _ = DisconnectNamedPipe(pipe.raw());
            }
        }
    });
}

pub fn spawn_wake_server(on_wake: impl Fn(WakeMsg) + Send + Sync + 'static) {
    spawn_wake_server_on(UI_WAKE_PIPE.to_string(), on_wake);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_and_protocol_serialization() {
        assert_eq!(
            AnchorRect::parse("100, 1040, 132, 1072"),
            Some(AnchorRect { left: 100, top: 1040, right: 132, bottom: 1072 })
        );
        assert_eq!(AnchorRect::parse("bad"), None);
        assert_eq!(AnchorRect::parse("1,2,3"), None);

        let cmd = UiCmd::SetLayout { side: "left".into(), offset: 416, scale: 1.0 };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains("\"cmd\":\"set_layout\""));
        assert!(json.contains("\"side\":\"left\""));

        let ev: DaemonEvent = serde_json::from_str(
            r#"{"event":"toggle_tray","anchor":{"left":10,"top":20,"right":42,"bottom":52}}"#,
        )
        .unwrap();
        assert!(matches!(ev, DaemonEvent::ToggleTray { anchor } if anchor.left == 10 && anchor.bottom == 52));

        let wake: WakeMsg = serde_json::from_str(r#"{"wake":"show_settings"}"#).unwrap();
        assert!(matches!(wake, WakeMsg::ShowSettings));
    }

    #[test]
    fn wake_pipe_sddl_and_cold_start_retry() {
        let pipe = format!(r"\\.\pipe\kmlink-ui-wake-test-{}", std::process::id());
        let (tx, rx) = crossbeam_channel::bounded(2);

        // 客户端先于服务端 120ms 发起唤醒，模拟冷启动竞态
        let p_client = pipe.clone();
        let sender = std::thread::spawn(move || {
            send_wake_to(
                &p_client,
                &WakeMsg::ToggleTray {
                    anchor: AnchorRect { left: 10, top: 20, right: 42, bottom: 52 },
                },
                Duration::from_millis(1200),
            )
        });
        std::thread::sleep(Duration::from_millis(120));
        spawn_wake_server_on(pipe, move |msg| {
            let _ = tx.send(msg);
        });
        assert!(sender.join().unwrap(), "wake retry should succeed once server starts");
        let got = rx.recv_timeout(Duration::from_secs(1)).expect("wake msg");
        assert!(matches!(got, WakeMsg::ToggleTray { anchor } if anchor.left == 10 && anchor.bottom == 52));
    }

    fn sample_multi_snapshot() -> AppSnapshot {
        AppSnapshot {
            daemon_running: true,
            app_version: "0.2.0".into(),
            connected: true,
            paused: false,
            via_usb: false,
            peer_name: "MacBook".into(),
            peer_addr: "192.168.1.20:47900".into(),
            peer_app: "0.2.0".into(),
            peer_upd: true,
            last_error: String::new(),
            kbd_out: false,
            local_name: "Workstation".into(),
            local_ips: vec!["192.168.1.10".into()],
            port: 47900,
            me_one: true,
            local_num: 1,
            peer_num: 2,
            peer_config: "192.168.1.20".into(),
            key: "a".repeat(64),
            local_monitors: vec![MonitorInfo {
                l: 0,
                t: 0,
                r: 2560,
                b: 1440,
                dpi: Some(144),
                primary: true,
                key: "0,0,2560,1440".into(),
                hidden: false,
                orientation: 0,
            }],
            local_hidden_monitors: Vec::new(),
            peer_monitors: vec![MonitorInfo {
                l: 0,
                t: 0,
                r: 1920,
                b: 1080,
                dpi: Some(192),
                primary: true,
                key: "0,0,1920,1080".into(),
                hidden: false,
                orientation: 0,
            }],
            peer_known: true,
            layout: LayoutState { side: "right".into(), offset: 0, scale: 1.0 },
            share_mouse: true,
            share_keyboard: true,
            mouse_speed: 1.0,
            kbd_follow: true,
            audio_enabled: true,
            audio_slot: 3,
            audio_last_slot: 3,
            audio_hint: "全部都放".into(),
            audio_volume: 0.85,
            clip_enabled: true,
            clip_files: true,
            clip_notify: true,
            clip_images: true,
            autostart: false,
            hotkey_vk: 0x91,
            hotkey_label: "Scroll Lock".into(),
            update: UpdateInfo::default(),
            local_id: "0123456789abcdef".into(),
            connected_count: 2,
            supports_multi: true,
            canvas: CanvasSnapshot {
                rev: 42,
                local_pos: NodePos { x: 0, y: 0, scale: 1.0 },
            },
            peers: vec![
                PeerSnapshot {
                    id: "1111222233334444".into(),
                    num: 2,
                    name: "MacBook".into(),
                    config_addr: "192.168.1.20".into(),
                    addr: "192.168.1.20:47900".into(),
                    connected: true,
                    via_usb: false,
                    source: "configured".into(),
                    app_version: "0.2.0".into(),
                    caps: 63,
                    supports_multi: true,
                    supports_upd: true,
                    monitors: vec![MonitorInfo {
                        l: 0,
                        t: 0,
                        r: 1920,
                        b: 1080,
                        dpi: Some(192),
                        primary: true,
                        key: "0,0,1920,1080".into(),
                        hidden: false,
                        orientation: 0,
                    }],
                    hidden_monitors: Vec::new(),
                    monitors_known: true,
                    supports_monitor_shield: true,
                    supports_rotate: true,
                    supports_calibrate: true,
                    pos: NodePos { x: 2560, y: 0, scale: 1.0 },
                    driving: false,
                    driven_by: false,
                    kbd_out: false,
                    last_error: String::new(),
                    paused: false,
                },
                PeerSnapshot {
                    id: "5555666677778888".into(),
                    num: 3,
                    name: "Laptop".into(),
                    config_addr: String::new(),
                    addr: "192.168.1.30:47900".into(),
                    connected: true,
                    via_usb: true,
                    source: "discovered".into(),
                    app_version: "0.2.0".into(),
                    caps: 63,
                    supports_multi: true,
                    supports_upd: true,
                    monitors: vec![MonitorInfo {
                        l: 0,
                        t: 0,
                        r: 1920,
                        b: 1200,
                        dpi: Some(120),
                        primary: true,
                        key: "0,0,1920,1200".into(),
                        hidden: false,
                        orientation: 90,
                    }],
                    hidden_monitors: Vec::new(),
                    monitors_known: true,
                    supports_monitor_shield: true,
                    supports_rotate: true,
                    supports_calibrate: true,
                    pos: NodePos { x: -1920, y: 120, scale: 1.25 },
                    driving: true,
                    driven_by: false,
                    kbd_out: true,
                    last_error: String::new(),
                    paused: true,
                },
            ],
            audio_target: "all".into(),
            audio_last_target: "all".into(),
            disconnected_peers: vec![DisconnectedPeer {
                id: "99990000aaaabbbb".into(),
                name: "StudyPC".into(),
                addr: "192.168.1.42".into(),
                source: "inbound".into(),
            }],
            supports_local_rotate: true,
            pending_rotation: None,
        }
    }

    #[test]
    fn multi_pc_snapshot_schema_and_legacy_compat() {
        let snap = sample_multi_snapshot();
        let val = serde_json::to_value(&snap).unwrap();
        let obj = val.as_object().unwrap();

        // 验证顶层多机扩展键名与规范严格一致
        for key in [
            "local_id",
            "connected_count",
            "supports_multi",
            "canvas",
            "peers",
            "audio_target",
            "audio_last_target",
        ] {
            assert!(obj.contains_key(key), "missing top-level key: {key}");
        }
        assert_eq!(obj["canvas"]["rev"], 42);
        assert_eq!(obj["canvas"]["local_pos"]["x"], 0);
        assert_eq!(obj["canvas"]["local_pos"]["y"], 0);
        assert_eq!(obj["canvas"]["local_pos"]["scale"], 1.0);

        // 验证 PeerSnapshot 全部 19 个 snake_case 键名与规范字节级一致
        let peer0 = obj["peers"][0].as_object().unwrap();
        let expected_peer_keys = [
            "id",
            "num",
            "name",
            "config_addr",
            "addr",
            "connected",
            "via_usb",
            "source",
            "app_version",
            "caps",
            "supports_multi",
            "supports_upd",
            "monitors",
            "monitors_known",
            "supports_monitor_shield",
            "supports_rotate",
            "supports_calibrate",
            "pos",
            "driving",
            "driven_by",
            "kbd_out",
            "last_error",
            "paused",
        ];
        assert_eq!(peer0.len(), expected_peer_keys.len());
        for key in expected_peer_keys {
            assert!(peer0.contains_key(key), "missing PeerSnapshot key: {key}");
        }

        // 完整往返反序列化
        let roundtrip: AppSnapshot = serde_json::from_value(val.clone()).unwrap();
        assert_eq!(roundtrip, snap);

        // 模拟旧版 v0.1.5 后台（缺少所有多机字段）：必须依靠 #[serde(default)] 正常反序列化
        let mut legacy = obj.clone();
        for key in [
            "local_id",
            "connected_count",
            "supports_multi",
            "canvas",
            "peers",
            "audio_target",
            "audio_last_target",
            "disconnected_peers",
        ] {
            legacy.remove(key);
        }
        let parsed: AppSnapshot = serde_json::from_value(serde_json::Value::Object(legacy)).unwrap();
        assert_eq!(parsed.local_id, "");
        assert_eq!(parsed.connected_count, 0);
        assert!(!parsed.supports_multi);
        assert_eq!(parsed.canvas, CanvasSnapshot { rev: 0, local_pos: NodePos { x: 0, y: 0, scale: 1.0 } });
        assert!(parsed.peers.is_empty());
        assert_eq!(parsed.audio_target, "");
        assert_eq!(parsed.audio_last_target, "");
    }

    #[test]
    fn multi_pc_ui_cmd_serialization() {
        let mut nodes = BTreeMap::new();
        nodes.insert("aaa".into(), NodePos { x: 0, y: 0, scale: 1.0 });
        nodes.insert("bbb".into(), NodePos { x: 1920, y: 100, scale: 1.5 });

        let cases = vec![
            (
                UiCmd::AddPeer { addr: "192.168.1.20".into() },
                r#"{"cmd":"add_peer","addr":"192.168.1.20"}"#,
            ),
            (
                UiCmd::RemovePeer { id: "1111222233334444".into(), addr: None },
                r#"{"cmd":"remove_peer","id":"1111222233334444"}"#,
            ),
            (
                UiCmd::RemovePeer {
                    id: "1111222233334444".into(),
                    addr: Some("192.168.1.20".into()),
                },
                r#"{"cmd":"remove_peer","id":"1111222233334444","addr":"192.168.1.20"}"#,
            ),
            (
                UiCmd::RenamePeerById { id: "1111222233334444".into(), name: "Mac Studio".into() },
                r#"{"cmd":"rename_peer_by_id","id":"1111222233334444","name":"Mac Studio"}"#,
            ),
            (
                UiCmd::SetCanvas { nodes },
                r#"{"cmd":"set_canvas","nodes":{"aaa":{"x":0,"y":0,"scale":1.0},"bbb":{"x":1920,"y":100,"scale":1.5}}}"#,
            ),
            (
                UiCmd::SetCanvasNode { id: "bbb".into(), x: -1920, y: 240, scale: 0.75 },
                r#"{"cmd":"set_canvas_node","id":"bbb","x":-1920,"y":240,"scale":0.75}"#,
            ),
            (
                UiCmd::SetAudioTarget { target: "all".into() },
                r#"{"cmd":"set_audio_target","target":"all"}"#,
            ),
            (
                UiCmd::SetPeerPause { id: "1111222233334444".into(), paused: true },
                r#"{"cmd":"set_peer_pause","id":"1111222233334444","paused":true}"#,
            ),
            (
                UiCmd::ReconnectPeer { id: "1111222233334444".into(), addr: Some("192.168.1.20".into()) },
                r#"{"cmd":"reconnect_peer","id":"1111222233334444","addr":"192.168.1.20"}"#,
            ),
            (
                UiCmd::ForgetDisconnectedPeer { id: "1111222233334444".into() },
                r#"{"cmd":"forget_disconnected_peer","id":"1111222233334444"}"#,
            ),
            (
                UiCmd::SetMonitorHidden {
                    node_id: "1111222233334444".into(),
                    key: "-546,-2160,3294,0".into(),
                    hidden: true,
                },
                r#"{"cmd":"set_monitor_hidden","node_id":"1111222233334444","key":"-546,-2160,3294,0","hidden":true}"#,
            ),
            (UiCmd::RestoreAllMonitors, r#"{"cmd":"restore_all_monitors"}"#),
        ];

        for (cmd, expected_json) in cases {
            let encoded = serde_json::to_string(&cmd).unwrap();
            assert_eq!(encoded, expected_json);
            let decoded: UiCmd = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, cmd);
        }

        // 前端传入 remove_peer 省略 addr 或显式 addr: null 时都能解析
        let rm_null: UiCmd = serde_json::from_str(r#"{"cmd":"remove_peer","id":"abc","addr":null}"#).unwrap();
        assert_eq!(rm_null, UiCmd::RemovePeer { id: "abc".into(), addr: None });
        let rm_addr_only: UiCmd = serde_json::from_str(r#"{"cmd":"remove_peer","addr":"10.0.0.5"}"#).unwrap();
        assert_eq!(rm_addr_only, UiCmd::RemovePeer { id: String::new(), addr: Some("10.0.0.5".into()) });
    }
}

