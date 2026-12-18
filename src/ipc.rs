//! 纯 Rust 后台 Named Pipe IPC（供 Tauri v2 界面进程 `kmlink-ui.exe` 通信）。
//!
//! 两条单职责命名管道（全本机、拒绝远程客户端 `PIPE_REJECT_REMOTE_CLIENTS`）：
//!   - `\\.\pipe\kmlink-ipc-cmd`    ：严格一问一答（UI 写一行 JSON `UiCmd`，后台回一行 JSON `CmdReply`）。
//!   - `\\.\pipe\kmlink-ipc-events` ：单向推送流（后台只写 `DaemonEvent` JSON 行，UI 只读；新连上立刻推一次完整快照）。
//!
//! 为什么用双管道：Windows 同步 Named Pipe 读写同一句柄易互锁，拆成「命令问答」+「事件只写」
//! 零死锁、零重叠 I/O 复杂度，且有独立广播线程，卡住的 UI 绝不会阻塞 desktop 线程（剪贴板/灵动岛）。
//!
//! 降级兼容：若同目录下未找到 `kmlink-ui.exe`（或设了 `KMLINK_LEGACY_UI=1`），`open_settings` /
//! `toggle_tray` 返回 `false`，由 `desktop.rs` / `main.rs` 回落到内置 Win32 界面。

use crate::config::{self, Config};
use crate::geom::{Desk, Layout, NodePos, Rect, Side};
use crate::hub::{Hub, PendingRotationInfo, Status, ToDesktop};
use crate::log;
use crossbeam_channel::{Sender, unbounded};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_MORE_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree, RECT, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, FlushFileBuffers,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_OUTBOUND, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::{BOOL, PCWSTR, PWSTR};

pub const DEFAULT_PIPE_PREFIX: &str = r"\\.\pipe\kmlink-ipc";
const MAX_CMD_BYTES: usize = 64 * 1024;
const PIPE_BUF: u32 = 64 * 1024;

// ───────────────────────── 数据契约（Daemon ↔ Tauri UI） ─────────────────────────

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
    /// 系统屏幕方向（0 / 90 / 180 / 270 度）。
    #[serde(default)]
    pub orientation: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutState {
    pub side: String,
    pub offset: i32,
    pub scale: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInfo {
    /// "" | "checking" | "latest" | "avail" | "down" | "restart" | "fail" | "done"
    pub state: String,
    pub version: String,
    pub pct: u8,
    pub error: String,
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

    // ── 多电脑扩展字段（向后兼容旧版 UI：全部 #[serde(default)]） ──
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl From<RECT> for AnchorRect {
    fn from(r: RECT) -> Self {
        Self { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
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

// ───────────────────────── 校验与快照构造（纯逻辑/系统读取） ─────────────────────────

pub const SCALE_MIN: f64 = 0.25;
pub const SCALE_MAX: f64 = 4.0;
pub const SPEED_MIN: f64 = 0.5;
pub const SPEED_MAX: f64 = 2.0;
pub const CANVAS_COORD_LIMIT: i32 = 1_000_000;

pub fn sanitize_scale(s: f64) -> f64 {
    if s.is_finite() && s > 0.01 { s.clamp(SCALE_MIN, SCALE_MAX) } else { 1.0 }
}

pub fn sanitize_node_pos(pos: NodePos) -> NodePos {
    NodePos {
        x: pos.x.clamp(-CANVAS_COORD_LIMIT, CANVAS_COORD_LIMIT),
        y: pos.y.clamp(-CANVAS_COORD_LIMIT, CANVAS_COORD_LIMIT),
        scale: sanitize_scale(pos.scale),
    }
}

pub fn canonical_peer_addr(addr: &str, default_port: u16) -> String {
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

pub fn parse_side(s: &str) -> Option<Side> {
    match s.trim().to_ascii_lowercase().as_str() {
        "left" => Some(Side::Left),
        "right" => Some(Side::Right),
        "top" => Some(Side::Top),
        "bottom" => Some(Side::Bottom),
        _ => None,
    }
}

pub fn side_str(s: Side) -> &'static str {
    match s {
        Side::Left => "left",
        Side::Right => "right",
        Side::Top => "top",
        Side::Bottom => "bottom",
    }
}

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

pub fn clean_name(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > config::NAME_MAX || t.chars().any(char::is_control) {
        None
    } else {
        Some(t.to_string())
    }
}

pub fn peer_ip(peer: &str) -> Result<Option<IpAddr>, ()> {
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

pub fn is_own_addr(peer: &str, ips: &[String]) -> bool {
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

pub fn validate_peer_addr(peer: &str, local_ips: &[String]) -> Result<String, &'static str> {
    let trimmed = peer.trim();
    if peer_ip(trimmed).is_err() {
        return Err("格式不对");
    }
    if is_own_addr(trimmed, local_ips) {
        return Err("这是本机地址");
    }
    Ok(trimmed.to_string())
}

pub fn clamp_offset(me: Rect, side: Side, pw: f64, ph: f64, offset: i32) -> i32 {
    let (mlen, plen) = if side.horizontal() { (me.h(), ph) } else { (me.w(), pw) };
    let hi = mlen - 1;
    let lo = (-plen).floor() as i32 + 1;
    if lo > hi { hi } else { offset.clamp(lo, hi) }
}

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

fn fix_primary(ms: &mut [MonitorInfo]) {
    if ms.iter().filter(|m| m.primary).count() == 1 {
        return;
    }
    let i = ms.iter().position(|m| m.l == 0 && m.t == 0).unwrap_or(0);
    for (j, m) in ms.iter_mut().enumerate() {
        m.primary = i == j;
    }
}

pub fn local_monitors_info() -> Vec<MonitorInfo> {
    let mut v: Vec<MonitorInfo> = crate::sys::displays_full()
        .into_iter()
        .filter(|d| d.rect.w() > 0 && d.rect.h() > 0)
        .map(|d| MonitorInfo {
            l: d.rect.l,
            t: d.rect.t,
            r: d.rect.r,
            b: d.rect.b,
            dpi: (d.dpi > 0).then_some(d.dpi),
            primary: d.primary,
            key: config::monitor_key(d.rect),
            hidden: false,
            orientation: d.orientation,
        })
        .collect();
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

pub fn rects_to_monitors_orient(rects: &[Rect], dpis: &[u32], orientations: &[u16]) -> Vec<MonitorInfo> {
    let mut ms: Vec<MonitorInfo> = rects
        .iter()
        .enumerate()
        .filter(|(_, r)| r.w() > 0 && r.h() > 0)
        .map(|(i, r)| MonitorInfo {
            l: r.l,
            t: r.t,
            r: r.r,
            b: r.b,
            dpi: dpis.get(i).copied().filter(|d| *d > 0),
            primary: false,
            key: config::monitor_key(*r),
            hidden: false,
            orientation: crate::proto::sanitize_orientation(orientations.get(i).copied().unwrap_or(0)),
        })
        .collect();
    if !ms.is_empty() {
        fix_primary(&mut ms);
    }
    ms
}

pub fn rects_to_monitors(rects: &[Rect], dpis: &[u32]) -> Vec<MonitorInfo> {
    rects_to_monitors_orient(rects, dpis, &[])
}

pub fn rects_to_hidden_monitors_orient(rects: &[Rect], dpis: &[u32], orientations: &[u16]) -> Vec<MonitorInfo> {
    rects
        .iter()
        .enumerate()
        .filter(|(_, r)| r.w() > 0 && r.h() > 0)
        .map(|(i, r)| MonitorInfo {
            l: r.l,
            t: r.t,
            r: r.r,
            b: r.b,
            dpi: dpis.get(i).copied().filter(|d| *d > 0),
            primary: false,
            key: config::monitor_key(*r),
            hidden: true,
            orientation: crate::proto::sanitize_orientation(orientations.get(i).copied().unwrap_or(0)),
        })
        .collect()
}

#[allow(dead_code)]
pub fn rects_to_hidden_monitors(rects: &[Rect], dpis: &[u32]) -> Vec<MonitorInfo> {
    rects_to_hidden_monitors_orient(rects, dpis, &[])
}

pub fn split_local_monitor_infos(
    all: Vec<MonitorInfo>,
    hidden_keys: &std::collections::BTreeSet<String>,
) -> (Vec<MonitorInfo>, Vec<MonitorInfo>) {
    let mut normalized: Vec<MonitorInfo> = all
        .into_iter()
        .map(|mut m| {
            if m.key.is_empty() {
                m.key = config::monitor_key(Rect::new(m.l, m.t, m.r, m.b));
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

pub fn load_peer_monitors_info() -> Option<(String, Vec<MonitorInfo>)> {
    let (name, desk, dpis) = config::load_peer_desk_dpis()?;
    let ms = rects_to_monitors(&desk.monitors, &dpis);
    if ms.is_empty() {
        return None;
    }
    Some((name, ms))
}

pub fn placeholder_peer_monitors() -> Vec<MonitorInfo> {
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

pub fn desk_from_monitors(ms: &[MonitorInfo]) -> Desk {
    Desk::new(ms.iter().map(|m| Rect::new(m.l, m.t, m.r, m.b)).collect())
}

#[allow(clippy::too_many_arguments)]
pub fn build_snapshot_with(
    cfg: &Config,
    st: &Status,
    local_ips: Vec<String>,
    local_monitors: Vec<MonitorInfo>,
    autostart: bool,
    peers_cache: &BTreeMap<String, config::CachedPeer>,
    legacy_peer: Option<(String, Vec<MonitorInfo>)>,
    upd_fields: config::StatusFile,
) -> AppSnapshot {
    let local_id = cfg.node_id.trim();
    let (local_monitors, local_hidden_monitors) = split_local_monitor_infos(local_monitors, &cfg.hidden_monitors);
    let local_desk = desk_from_monitors(&local_monitors);
    let local_pos = cfg.canvas.nodes.get(local_id).copied().map(sanitize_node_pos).unwrap_or_default();

    struct RawPeer {
        id: String,
        num: u8,
        name: String,
        config_addr: String,
        addr: String,
        connected: bool,
        via_usb: bool,
        source: String,
        app_version: String,
        caps: u32,
        supports_multi: bool,
        supports_upd: bool,
        supports_monitor_shield: bool,
        supports_rotate: bool,
        supports_calibrate: bool,
        monitors: Vec<MonitorInfo>,
        hidden_monitors: Vec<MonitorInfo>,
        monitors_known: bool,
        pos: NodePos,
        last_error: String,
    }

    let mut cfg_peers: Vec<config::PeerCfg> = cfg.peers.clone();
    if cfg_peers.is_empty() && !cfg.peer.trim().is_empty() {
        cfg_peers.push(config::PeerCfg { addr: cfg.peer.trim().into(), node_id: String::new(), name: String::new() });
    }

    let mut raw: Vec<RawPeer> = Vec::new();
    let mut used_live: HashSet<String> = HashSet::new();
    let mut used_cache: HashSet<String> = HashSet::new();

    // 1. 先按 cfg.peers 顺序合并已配置对端（优先关联活跃会话，其次 peers.json 缓存）
    for p in &cfg_peers {
        if raw.len() >= crate::proto::MAX_PEERS {
            break;
        }
        let target_canon = canonical_peer_addr(&p.addr, cfg.port);
        let matched_live = if !p.node_id.is_empty() {
            st.peers.get(&p.node_id)
        } else if !target_canon.is_empty() {
            st.peers.values().find(|rt| {
                rt.id != local_id
                    && !used_live.contains(&rt.id)
                    && ((!rt.addr.trim().is_empty() && canonical_peer_addr(&rt.addr, cfg.port) == target_canon)
                        || (!rt.dial_addr.trim().is_empty()
                            && canonical_peer_addr(&rt.dial_addr, cfg.port) == target_canon))
            })
        } else {
            None
        };

        let matched_cache: Option<(&String, &config::CachedPeer)> = if let Some(rt) = matched_live {
            peers_cache.get_key_value(&rt.id)
        } else if !p.node_id.is_empty() {
            peers_cache.get_key_value(&p.node_id)
        } else if !target_canon.is_empty() {
            peers_cache.iter().find(|(cid, entry)| {
                cid.as_str() != local_id
                    && !used_cache.contains(cid.as_str())
                    && !entry.last_addr.trim().is_empty()
                    && canonical_peer_addr(&entry.last_addr, cfg.port) == target_canon
            })
        } else {
            None
        };

        let id = if let Some(rt) = matched_live {
            rt.id.clone()
        } else if !p.node_id.is_empty() {
            p.node_id.clone()
        } else if let Some((cid, _)) = matched_cache {
            cid.clone()
        } else if !p.addr.trim().is_empty() {
            format!("addr:{}", p.addr.trim())
        } else {
            continue;
        };

        if (!local_id.is_empty() && id == local_id) || raw.iter().any(|r| r.id == id) {
            continue;
        }
        if let Some(rt) = matched_live {
            used_live.insert(rt.id.clone());
        }
        if let Some((cid, _)) = matched_cache {
            used_cache.insert(cid.clone());
        }

        let cache_monitors = matched_cache
            .map(|(_, e)| rects_to_monitors_orient(&e.monitors, &e.dpis, &e.orientations))
            .filter(|ms| !ms.is_empty());
        let cache_hidden = matched_cache
            .map(|(_, e)| rects_to_hidden_monitors_orient(&e.hidden_monitors, &e.hidden_dpis, &e.hidden_orientations))
            .unwrap_or_default();
        let cache_name = matched_cache.map(|(_, e)| e.name.trim().to_string()).unwrap_or_default();
        let cache_addr = matched_cache.map(|(_, e)| e.last_addr.trim().to_string()).unwrap_or_default();

        let (
            connected,
            via_usb,
            addr,
            app_version,
            caps,
            supports_multi,
            supports_upd,
            supports_monitor_shield,
            supports_rotate,
            supports_calibrate,
            last_error,
            live_name,
            live_ms,
            live_hidden,
        ) = if let Some(rt) = matched_live {
            let ms = if rt.monitors_known {
                let v = rects_to_monitors_orient(&rt.monitors, &rt.dpis, &rt.orientations);
                if v.is_empty() { None } else { Some(v) }
            } else {
                None
            };
            let hm = if rt.monitors_known {
                Some(rects_to_hidden_monitors_orient(
                    &rt.hidden_monitors,
                    &rt.hidden_dpis,
                    &rt.hidden_orientations,
                ))
            } else {
                None
            };
            (
                rt.connected,
                rt.connected && (rt.via_usb || rt.addr == crate::net::CABLE_ADDR),
                if !rt.addr.trim().is_empty() { rt.addr.clone() } else { cache_addr },
                rt.app_version.clone(),
                rt.caps,
                rt.caps & crate::proto::CAP_MULTI != 0,
                rt.connected && (rt.caps & crate::proto::CAP_UPDATE != 0),
                rt.connected && (rt.caps & crate::proto::CAP_MONITOR_SHIELD != 0),
                rt.connected && (rt.caps & crate::proto::CAP_DISPLAY_ROTATE != 0),
                rt.connected && (rt.caps & crate::proto::CAP_CALIBRATE != 0),
                rt.last_error.clone(),
                rt.name.trim().to_string(),
                ms,
                hm,
            )
        } else {
            (
                false,
                false,
                cache_addr,
                String::new(),
                0,
                false,
                false,
                false,
                false,
                false,
                String::new(),
                String::new(),
                None,
                None,
            )
        };

        let hidden_monitors = live_hidden.unwrap_or(cache_hidden);
        let (monitors, monitors_known, legacy_name) = if let Some(ms) = live_ms {
            (ms, true, String::new())
        } else if let Some(ms) = cache_monitors {
            (ms, true, String::new())
        } else if cfg_peers.len() == 1
            && peers_cache.is_empty()
            && let Some((ln, lms)) = &legacy_peer
        {
            (lms.clone(), true, ln.trim().to_string())
        } else {
            (placeholder_peer_monitors(), false, String::new())
        };

        let name = if !live_name.is_empty() {
            live_name
        } else if !p.name.trim().is_empty() {
            p.name.trim().to_string()
        } else if !cache_name.is_empty() {
            cache_name
        } else if !legacy_name.is_empty() {
            legacy_name
        } else {
            String::new()
        };

        raw.push(RawPeer {
            id,
            num: 2,
            name,
            config_addr: p.addr.trim().to_string(),
            addr,
            connected,
            via_usb,
            source: "configured".into(),
            app_version,
            caps,
            supports_multi,
            supports_upd,
            supports_monitor_shield,
            supports_rotate,
            supports_calibrate,
            monitors,
            hidden_monitors,
            monitors_known,
            pos: NodePos::default(),
            last_error,
        });
    }

    // 2. 补充其余在线或运行态中的连入 / gossip 发现对端
    for (rid, rt) in &st.peers {
        if (!local_id.is_empty() && rid == local_id)
            || used_live.contains(rid)
            || raw.iter().any(|r| r.id == *rid)
            || cfg.is_peer_blocked(rid, None, cfg.port)
        {
            continue;
        }
        used_live.insert(rid.clone());
        let cached = peers_cache.get(rid);
        if cached.is_some() {
            used_cache.insert(rid.clone());
        }
        let live_ms = if rt.monitors_known {
            let v = rects_to_monitors_orient(&rt.monitors, &rt.dpis, &rt.orientations);
            if v.is_empty() { None } else { Some(v) }
        } else {
            None
        };
        let hidden_monitors = if rt.monitors_known {
            rects_to_hidden_monitors_orient(&rt.hidden_monitors, &rt.hidden_dpis, &rt.hidden_orientations)
        } else {
            cached
                .map(|e| {
                    rects_to_hidden_monitors_orient(&e.hidden_monitors, &e.hidden_dpis, &e.hidden_orientations)
                })
                .unwrap_or_default()
        };
        let cache_ms = cached
            .map(|e| rects_to_monitors_orient(&e.monitors, &e.dpis, &e.orientations))
            .filter(|v| !v.is_empty());
        let (monitors, monitors_known) = if let Some(ms) = live_ms {
            (ms, true)
        } else if let Some(ms) = cache_ms {
            (ms, true)
        } else {
            (placeholder_peer_monitors(), false)
        };
        let name = if !rt.name.trim().is_empty() {
            rt.name.trim().to_string()
        } else if let Some(e) = cached
            && !e.name.trim().is_empty()
        {
            e.name.trim().to_string()
        } else {
            String::new()
        };
        let source = if !rt.source.trim().is_empty() { rt.source.clone() } else { "inbound".into() };
        raw.push(RawPeer {
            id: rid.clone(),
            num: 2,
            name,
            config_addr: String::new(),
            addr: if !rt.addr.trim().is_empty() {
                rt.addr.clone()
            } else {
                cached.map(|e| e.last_addr.trim().to_string()).unwrap_or_default()
            },
            connected: rt.connected,
            via_usb: rt.connected && (rt.via_usb || rt.addr == crate::net::CABLE_ADDR),
            source,
            app_version: rt.app_version.clone(),
            caps: rt.caps,
            supports_multi: rt.caps & crate::proto::CAP_MULTI != 0,
            supports_upd: rt.connected && (rt.caps & crate::proto::CAP_UPDATE != 0),
            supports_monitor_shield: rt.connected && (rt.caps & crate::proto::CAP_MONITOR_SHIELD != 0),
            supports_rotate: rt.connected && (rt.caps & crate::proto::CAP_DISPLAY_ROTATE != 0),
            supports_calibrate: rt.connected && (rt.caps & crate::proto::CAP_CALIBRATE != 0),
            monitors,
            hidden_monitors,
            monitors_known,
            pos: NodePos::default(),
            last_error: rt.last_error.clone(),
        });
    }

    // 3. 补充 peers.json 中尚未列出的离线缓存对端（至多 MAX_PEERS）
    for (cid, entry) in peers_cache {
        if raw.len() >= crate::proto::MAX_PEERS {
            break;
        }
        if (!local_id.is_empty() && cid == local_id)
            || used_cache.contains(cid)
            || raw.iter().any(|r| r.id == *cid)
            || cfg.is_peer_blocked(cid, None, cfg.port)
        {
            continue;
        }
        let ms = rects_to_monitors_orient(&entry.monitors, &entry.dpis, &entry.orientations);
        let known = !ms.is_empty();
        raw.push(RawPeer {
            id: cid.clone(),
            num: 2,
            name: entry.name.trim().to_string(),
            config_addr: String::new(),
            addr: entry.last_addr.trim().to_string(),
            connected: false,
            via_usb: false,
            source: "discovered".into(),
            app_version: String::new(),
            caps: 0,
            supports_multi: false,
            supports_upd: false,
            supports_monitor_shield: false,
            supports_rotate: false,
            supports_calibrate: false,
            monitors: if known { ms } else { placeholder_peer_monitors() },
            hidden_monitors: rects_to_hidden_monitors_orient(
                &entry.hidden_monitors,
                &entry.hidden_dpis,
                &entry.hidden_orientations,
            ),
            monitors_known: known,
            pos: NodePos::default(),
            last_error: String::new(),
        });
    }

    let multi_peers = raw.len() > 1;
    for r in &mut raw {
        if r.name.is_empty() {
            r.name = if multi_peers && !r.config_addr.is_empty() {
                r.config_addr.clone()
            } else if multi_peers && !r.addr.is_empty() {
                r.addr.clone()
            } else {
                "对方电脑".into()
            };
        }
    }

    // 主对端（供旧版 2-PC 字段回退）：优先第一个在线对端，其次第一个已配置/缓存对端
    let primary_id = raw
        .iter()
        .find(|r| r.connected)
        .or_else(|| raw.first())
        .map(|r| r.id.clone());

    // 4. 确定性显示编号 1..=9
    let peer_ids: Vec<String> = raw.iter().map(|r| r.id.clone()).collect();
    let (local_num, num_map) =
        config::assign_display_nums(local_id, cfg.num, cfg.layout.layout.side, &peer_ids);
    let me_one = if raw.len() <= 1 { cfg.me_one() } else { local_num == 1 };
    for r in &mut raw {
        r.num = num_map.get(&r.id).copied().unwrap_or(if me_one { 2 } else { 1 });
    }

    // 5. 解析 2D 画布位置
    let saved_pos_for = |r: &RawPeer| -> Option<NodePos> {
        cfg.canvas.nodes.get(&r.id).copied().or_else(|| {
            (!r.config_addr.is_empty())
                .then(|| cfg.canvas.nodes.get(&format!("addr:{}", r.config_addr)).copied())
                .flatten()
        })
    };
    let mut placed_nodes: BTreeMap<String, NodePos> = BTreeMap::new();
    let mut placed_desks: HashMap<String, Desk> = HashMap::new();
    let local_key = if local_id.is_empty() { "__local__".to_string() } else { local_id.to_string() };
    placed_nodes.insert(local_key.clone(), local_pos);
    placed_desks.insert(local_key, local_desk.clone());
    for r in &raw {
        if let Some(pos) = saved_pos_for(r) {
            placed_nodes.insert(r.id.clone(), sanitize_node_pos(pos));
            placed_desks.insert(r.id.clone(), desk_from_monitors(&r.monitors));
        }
    }
    for (idx, r) in raw.iter_mut().enumerate() {
        if let Some(pos) = saved_pos_for(r) {
            r.pos = sanitize_node_pos(pos);
        } else {
            let pdesk = desk_from_monitors(&r.monitors);
            r.pos = if idx == 0 {
                sanitize_node_pos(crate::geom::layout_to_peer_pos(&local_desk, &pdesk, &cfg.layout.layout, local_pos))
            } else {
                sanitize_node_pos(crate::geom::auto_place_node(&placed_nodes, &placed_desks, 1920))
            };
            placed_nodes.insert(r.id.clone(), r.pos);
            placed_desks.insert(r.id.clone(), pdesk);
        }
    }

    let mut peers: Vec<PeerSnapshot> = raw
        .into_iter()
        .map(|r| {
            let driving = st.driving_id.as_deref() == Some(r.id.as_str());
            let driven_by = st.driven_by.as_deref() == Some(r.id.as_str());
            let kbd_out = st.kbd_out_id.as_deref() == Some(r.id.as_str());
            let paused = cfg.is_peer_paused(&r.id, &r.config_addr);
            PeerSnapshot {
                id: r.id,
                num: r.num,
                name: r.name,
                config_addr: r.config_addr,
                addr: r.addr,
                connected: r.connected,
                via_usb: r.via_usb,
                source: r.source,
                app_version: r.app_version,
                caps: r.caps,
                supports_multi: r.supports_multi,
                supports_upd: r.supports_upd,
                supports_monitor_shield: r.supports_monitor_shield,
                supports_rotate: r.supports_rotate,
                supports_calibrate: r.supports_calibrate,
                monitors: r.monitors,
                hidden_monitors: r.hidden_monitors,
                monitors_known: r.monitors_known,
                pos: r.pos,
                driving,
                driven_by,
                kbd_out,
                last_error: r.last_error,
                paused,
            }
        })
        .collect();
    peers.sort_by(|a, b| a.num.cmp(&b.num).then_with(|| a.id.cmp(&b.id)));

    let connected_count = if !st.peers.is_empty() {
        st.connected_count()
    } else if st.connected {
        1
    } else {
        0
    };
    let connected = connected_count > 0 || st.connected;

    let primary_peer = primary_id
        .as_deref()
        .and_then(|pid| peers.iter().find(|p| p.id == pid));

    let peer_num = primary_peer.map(|p| p.num).unwrap_or(if me_one { 2 } else { 1 });
    let (peer_known, peer_monitors, peer_file_name) = if let Some(p) = primary_peer {
        (p.monitors_known, p.monitors.clone(), p.name.clone())
    } else if let Some((n, ms)) = legacy_peer {
        (true, ms, n)
    } else {
        (false, placeholder_peer_monitors(), String::new())
    };
    let peer_name = if let Some(p) = primary_peer {
        p.name.clone()
    } else if !st.peer_name.trim().is_empty() {
        st.peer_name.trim().to_string()
    } else if !peer_file_name.trim().is_empty() {
        peer_file_name.trim().to_string()
    } else {
        "对方电脑".into()
    };
    let peer_addr = primary_peer
        .filter(|p| p.connected)
        .map(|p| p.addr.clone())
        .unwrap_or_else(|| st.peer_addr.clone());
    let peer_app = primary_peer
        .filter(|p| p.connected)
        .map(|p| p.app_version.clone())
        .unwrap_or_else(|| st.peer_app.clone());
    let via_usb = peers.iter().any(|p| p.connected && p.via_usb)
        || (st.connected && st.peer_addr == crate::net::CABLE_ADDR);
    let peer_upd = st.any_peer_cap(crate::proto::CAP_UPDATE);

    let l: Layout = if let Some(p) = primary_peer
        && cfg.canvas.rev > cfg.layout.rev
        && cfg.canvas.nodes.contains_key(&p.id)
    {
        crate::geom::canvas_to_layout(&local_desk, local_pos, &desk_from_monitors(&p.monitors), p.pos)
    } else {
        cfg.layout.layout
    };

    let audio_target = cfg.audio.effective_target(local_id, primary_peer.map(|p| p.id.as_str()));
    let audio_last_target = cfg.audio.effective_last_target(local_id, primary_peer.map(|p| p.id.as_str()));
    let audio_enabled = audio_target != "off";
    let legacy_audio_mode = if !cfg.audio.target.trim().is_empty() {
        config::target_to_mode(&audio_target, local_id)
    } else {
        cfg.audio.mode
    };
    let audio_slot = config::audio_mode_slot(legacy_audio_mode, me_one);
    let legacy_last_mode = if !cfg.audio.last_target.trim().is_empty() {
        config::target_to_mode(&audio_last_target, local_id)
    } else {
        cfg.audio.on_mode()
    };
    let audio_last_slot = config::audio_mode_slot(legacy_last_mode, me_one).max(1);
    let audio_hint = if !audio_enabled {
        String::new()
    } else if audio_target == "all" {
        if peers.len() >= 2 { "全部都放".into() } else { "两台都放".into() }
    } else if !local_id.is_empty() && audio_target == local_id {
        format!("全在 {} 号放", local_num)
    } else if let Some(p) = peers.iter().find(|p| p.id == audio_target) {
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
            if id.is_empty() || peers.iter().any(|p| p.id == id) {
                return None;
            }
            let addr = if !bp.config_addr.trim().is_empty() {
                bp.config_addr.trim().to_string()
            } else {
                bp.addr.trim().to_string()
            };
            let name = if !bp.name.trim().is_empty() {
                bp.name.trim().to_string()
            } else if !addr.is_empty() && addr != crate::net::CABLE_ADDR && addr != crate::net::BT_ADDR {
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
        daemon_running: true,
        app_version: crate::update::VERSION.into(),
        connected,
        paused: st.paused,
        via_usb,
        peer_name,
        peer_addr,
        peer_app,
        peer_upd,
        last_error: st.last_error.clone(),
        kbd_out: st.kbd_out,
        local_name: if cfg.name.trim().is_empty() { config::computer_name() } else { cfg.name.trim().into() },
        local_ips,
        port: cfg.port,
        me_one,
        local_num,
        peer_num,
        peer_config: cfg.peer.trim().into(),
        key: cfg.key.clone(),
        local_monitors,
        local_hidden_monitors,
        peer_monitors,
        peer_known,
        layout: LayoutState {
            side: side_str(l.side).into(),
            offset: l.offset,
            scale: sanitize_scale(l.scale),
        },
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
        update: UpdateInfo {
            state: upd_fields.upd,
            version: upd_fields.upd_ver,
            pct: upd_fields.upd_pct,
            error: upd_fields.upd_err,
        },
        local_id: local_id.to_string(),
        connected_count,
        supports_multi: true,
        canvas: CanvasSnapshot { rev: cfg.canvas.rev, local_pos },
        peers,
        audio_target,
        audio_last_target,
        disconnected_peers,
        supports_local_rotate: true,
        pending_rotation: st.pending_rotation.clone(),
    }
}

pub fn build_snapshot(cfg: &Config, st: &Status, local_ips: Vec<String>) -> AppSnapshot {
    let peers_cache = config::load_peers_cache();
    let legacy_peer = load_peer_monitors_info();
    build_snapshot_with(
        cfg,
        st,
        local_ips,
        local_monitors_info(),
        crate::sys::autostart_get().is_some(),
        &peers_cache,
        legacy_peer,
        crate::update::status_fields(),
    )
}

// ───────────────────────── Win32 Named Pipe 安全描述符与底层 I/O ─────────────────────────

struct PipeHandle(HANDLE);
unsafe impl Send for PipeHandle {}

impl PipeHandle {
    fn is_valid(&self) -> bool {
        !self.0.is_invalid() && self.0 != INVALID_HANDLE_VALUE
    }
}

impl Drop for PipeHandle {
    fn drop(&mut self) {
        if self.is_valid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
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

/// 构造仅允许当前用户（+ Administrators / SYSTEM）访问、并带 Medium IL 标签的安全描述符，
/// 使普通权限的 Tauri UI 也能连上管理员身份运行的 kmlink 后台。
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
        let wide = crate::sys::wide(&sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .ok()?;
        Some(OwnedSd(sd))
    }
}

fn create_pipe_instance(name: &str, outbound_only: bool) -> Option<PipeHandle> {
    let wname = crate::sys::wide(name);
    let sd = pipe_security_descriptor();
    let sa = sd.as_ref().map(|s| SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: s.0.0,
        bInheritHandle: BOOL(0),
    });
    let access = if outbound_only { PIPE_ACCESS_OUTBOUND } else { PIPE_ACCESS_DUPLEX };
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let create = |attrs: Option<*const SECURITY_ATTRIBUTES>| unsafe {
        CreateNamedPipeW(
            PCWSTR(wname.as_ptr()),
            access,
            mode,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUF,
            PIPE_BUF,
            0,
            attrs,
        )
    };
    let h = create(sa.as_ref().map(|x| x as *const SECURITY_ATTRIBUTES));
    let h = if (h.is_invalid() || h == INVALID_HANDLE_VALUE) && sa.is_some() {
        // 受限令牌下无法设置 SDDL 标签时降级为默认 DACL，确保本机同权限仍可通信
        create(None)
    } else {
        h
    };
    if h.is_invalid() || h == INVALID_HANDLE_VALUE {
        None
    } else {
        Some(PipeHandle(h))
    }
}

fn write_all(h: HANDLE, mut data: &[u8]) -> bool {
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

/// 带缓冲的按行读取器（4 KiB 块读，保留跨行余留字节，避免逐字节 ReadFile 系统调用）。
struct PipeLineReader {
    h: HANDLE,
    buf: Vec<u8>,
    pos: usize,
}

impl PipeLineReader {
    fn new(h: HANDLE) -> Self {
        Self { h, buf: Vec::with_capacity(4096), pos: 0 }
    }

    fn read_line(&mut self, max_len: usize) -> Option<String> {
        let mut out = Vec::with_capacity(256);
        let mut chunk = [0u8; 4096];
        loop {
            if self.pos < self.buf.len() {
                if let Some(rel) = self.buf[self.pos..].iter().position(|&b| b == b'\n') {
                    let end = self.pos + rel;
                    let slice = &self.buf[self.pos..end];
                    let trimmed = slice.strip_suffix(b"\r").unwrap_or(slice);
                    if out.len() + trimmed.len() > max_len {
                        return None;
                    }
                    out.extend_from_slice(trimmed);
                    self.pos = end + 1;
                    if self.pos >= self.buf.len() {
                        self.buf.clear();
                        self.pos = 0;
                    }
                    return String::from_utf8(out).ok();
                }
                let slice = &self.buf[self.pos..];
                if out.len() + slice.len() > max_len {
                    return None;
                }
                out.extend_from_slice(slice);
                self.buf.clear();
                self.pos = 0;
            }
            let mut got = 0u32;
            let r = unsafe { ReadFile(self.h, Some(&mut chunk), Some(&mut got), None) };
            match r {
                Ok(()) if got > 0 => {
                    self.buf.extend_from_slice(&chunk[..got as usize]);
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
                        self.buf.extend_from_slice(&chunk[..got as usize]);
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
}

fn read_line(h: HANDLE, max_len: usize) -> Option<String> {
    PipeLineReader::new(h).read_line(max_len)
}

fn connect_pipe_client(name: &str, read_only: bool, timeout_ms: u32) -> Option<PipeHandle> {
    let wname = crate::sys::wide(name);
    let access = if read_only {
        FILE_GENERIC_READ.0
    } else {
        (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0
    };
    for _ in 0..8 {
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

// ───────────────────────── IPC 服务器实例（支持自定义管道前缀以便单测） ─────────────────────────

type BroadcastItem = (DaemonEvent, Option<Sender<usize>>);

pub struct Server {
    cmd_pipe: String,
    ev_pipe: String,
    stop: Arc<AtomicBool>,
    clients: Arc<Mutex<Vec<PipeHandle>>>,
    latest: Arc<Mutex<Option<AppSnapshot>>>,
    ev_tx: Sender<BroadcastItem>,
}

impl Server {
    pub fn start_with_handler(
        prefix: &str,
        handler: Arc<dyn Fn(UiCmd) -> CmdReply + Send + Sync>,
        initial: Option<AppSnapshot>,
    ) -> Arc<Server> {
        let cmd_pipe = format!("{prefix}-cmd");
        let ev_pipe = format!("{prefix}-events");
        let stop = Arc::new(AtomicBool::new(false));
        let clients: Arc<Mutex<Vec<PipeHandle>>> = Arc::new(Mutex::new(Vec::new()));
        let latest = Arc::new(Mutex::new(initial));
        let (ev_tx, ev_rx) = unbounded::<BroadcastItem>();

        let srv = Arc::new(Server {
            cmd_pipe: cmd_pipe.clone(),
            ev_pipe: ev_pipe.clone(),
            stop: stop.clone(),
            clients: clients.clone(),
            latest: latest.clone(),
            ev_tx,
        });

        // 1. 广播线程（不阻塞调用方；支持可选送达计数回执以剔除僵尸连接）
        {
            let clients = clients.clone();
            let _ = std::thread::Builder::new().name("ipc-bcast".into()).spawn(move || {
                for (ev, ack) in ev_rx {
                    let Ok(mut line) = serde_json::to_string(&ev) else {
                        if let Some(tx) = ack {
                            let _ = tx.send(0);
                        }
                        continue;
                    };
                    line.push('\n');
                    let bytes = line.as_bytes();
                    let mut g = clients.lock().unwrap_or_else(|e| e.into_inner());
                    g.retain(|c| write_all(c.0, bytes));
                    let delivered = g.len();
                    if matches!(ev, DaemonEvent::Shutdown) {
                        g.clear();
                    }
                    drop(g);
                    if let Some(tx) = ack {
                        let _ = tx.send(delivered);
                    }
                }
            });
        }

        // 2. 事件管道接入线程
        {
            let stop = stop.clone();
            let clients = clients.clone();
            let latest = latest.clone();
            let pipe_name = ev_pipe.clone();
            let _ = std::thread::Builder::new().name("ipc-ev".into()).spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let Some(h) = create_pipe_instance(&pipe_name, true) else {
                        std::thread::sleep(Duration::from_millis(200));
                        continue;
                    };
                    let connected = unsafe {
                        match ConnectNamedPipe(h.0, None) {
                            Ok(()) => true,
                            Err(e) => WIN32_ERROR::from_error(&e) == Some(ERROR_PIPE_CONNECTED),
                        }
                    };
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if !connected {
                        continue;
                    }
                    // 新接入立刻推当前最新快照
                    let init_snap = latest.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    if let Some(snap) = init_snap
                        && let Ok(mut line) = serde_json::to_string(&DaemonEvent::Snapshot { snapshot: snap })
                    {
                        line.push('\n');
                        if !write_all(h.0, line.as_bytes()) {
                            continue;
                        }
                    }
                    clients.lock().unwrap_or_else(|e| e.into_inner()).push(h);
                }
            });
        }

        // 3. 命令管道接入线程（严格一问一答）
        {
            let stop = stop.clone();
            let pipe_name = cmd_pipe.clone();
            let _ = std::thread::Builder::new().name("ipc-cmd".into()).spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let Some(h) = create_pipe_instance(&pipe_name, false) else {
                        std::thread::sleep(Duration::from_millis(200));
                        continue;
                    };
                    let connected = unsafe {
                        match ConnectNamedPipe(h.0, None) {
                            Ok(()) => true,
                            Err(e) => WIN32_ERROR::from_error(&e) == Some(ERROR_PIPE_CONNECTED),
                        }
                    };
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if !connected {
                        continue;
                    }
                    let handler = handler.clone();
                    let _ = std::thread::Builder::new().name("ipc-req".into()).spawn(move || {
                        let pipe = h;
                        let reply = match read_line(pipe.0, MAX_CMD_BYTES) {
                            Some(line) => match serde_json::from_str::<UiCmd>(&line) {
                                Ok(cmd) => handler(cmd),
                                Err(e) => CmdReply::err(format!("命令解析失败：{e}")),
                            },
                            None => CmdReply::err("空命令"),
                        };
                        if let Ok(mut out) = serde_json::to_string(&reply) {
                            out.push('\n');
                            let _ = write_all(pipe.0, out.as_bytes());
                            unsafe {
                                let _ = FlushFileBuffers(pipe.0);
                            }
                        }
                        unsafe {
                            let _ = DisconnectNamedPipe(pipe.0);
                        }
                    });
                }
            });
        }

        srv
    }

    pub fn push_snapshot(&self, snap: AppSnapshot) {
        {
            let mut g = self.latest.lock().unwrap_or_else(|e| e.into_inner());
            if g.as_ref() == Some(&snap) {
                return;
            }
            *g = Some(snap.clone());
        }
        let _ = self.ev_tx.send((DaemonEvent::Snapshot { snapshot: snap }, None));
    }

    pub fn push_event(&self, ev: DaemonEvent) {
        let _ = self.ev_tx.send((ev, None));
    }

    /// 同步投递事件并返回是否至少送达 1 个存活客户端（自动剔除已断开的僵尸句柄）。
    pub fn try_deliver(&self, ev: DaemonEvent, timeout: Duration) -> bool {
        if !self.has_clients() {
            return false;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        if self.ev_tx.send((ev, Some(tx))).is_err() {
            return false;
        }
        rx.recv_timeout(timeout).is_ok_and(|n| n > 0)
    }

    pub fn has_clients(&self) -> bool {
        !self.clients.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    #[allow(dead_code)]
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.try_deliver(DaemonEvent::Shutdown, Duration::from_millis(200));
        // 唤醒可能正阻塞在 ConnectNamedPipe 的监听线程
        let _ = connect_pipe_client(&self.cmd_pipe, false, 50);
        let _ = connect_pipe_client(&self.ev_pipe, true, 50);
    }
}

/// 客户端辅助：向指定命令管道发一条 `UiCmd` 并等待 `CmdReply`。
pub fn send_cmd_to(prefix: &str, cmd: &UiCmd) -> Option<CmdReply> {
    let pipe_name = format!("{prefix}-cmd");
    let h = connect_pipe_client(&pipe_name, false, 600)?;
    let mut line = serde_json::to_string(cmd).ok()?;
    line.push('\n');
    if !write_all(h.0, line.as_bytes()) {
        return None;
    }
    let resp = read_line(h.0, MAX_CMD_BYTES * 4)?;
    serde_json::from_str(&resp).ok()
}

pub fn send_cmd_to_daemon(cmd: &UiCmd) -> Option<CmdReply> {
    send_cmd_to(DEFAULT_PIPE_PREFIX, cmd)
}

fn wake_settings_at(prefix: &str, attempts: usize, retry_delay: Duration) -> bool {
    allow_ui_foreground();
    for attempt in 0..attempts {
        if send_cmd_to(prefix, &UiCmd::OpenSettings).is_some_and(|r| r.ok) {
            return true;
        }
        if attempt + 1 < attempts {
            std::thread::sleep(retry_delay);
        }
    }
    false
}

/// 检测到后台已在运行时再次双击 `kmlink.exe`：允许前景切换并通知已运行的实例唤起设置窗口。
/// 若首个实例刚启动尚未就绪命名管道，短暂重试最多约 0.5 秒。
pub fn wake_running_settings() -> bool {
    wake_settings_at(DEFAULT_PIPE_PREFIX, 5, Duration::from_millis(120))
}

// ───────────────────────── 全局后台单实例 + Tauri UI 进程拉起 ─────────────────────────

static SERVER: OnceLock<Arc<Server>> = OnceLock::new();

pub fn start(hub: Arc<Hub>, initial: AppSnapshot) {
    let hub_c = hub.clone();
    let handler: Arc<dyn Fn(UiCmd) -> CmdReply + Send + Sync> = Arc::new(move |cmd| {
        let (tx, rx) = crossbeam_channel::bounded(1);
        hub_c.to_desktop(ToDesktop::IpcCmd(cmd, tx));
        rx.recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|_| CmdReply::err("后台响应超时"))
    });
    let srv = Server::start_with_handler(DEFAULT_PIPE_PREFIX, handler, Some(initial));
    let _ = SERVER.set(srv);
    log!("IPC：Named Pipe 服务已就绪（{DEFAULT_PIPE_PREFIX}）");
}

pub fn push_snapshot(snap: AppSnapshot) {
    if let Some(s) = SERVER.get() {
        s.push_snapshot(snap);
    }
}

/// 后台退出前同步投递 Shutdown（最多等 200ms），避免进程 exit(0) 前事件还没写出管道。
pub fn shutdown_ui() {
    if let Some(s) = SERVER.get() {
        let _ = s.try_deliver(DaemonEvent::Shutdown, Duration::from_millis(200));
    }
}

pub fn legacy_ui_forced() -> bool {
    std::env::var("KMLINK_LEGACY_UI").ok().is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum UiTarget {
    /// 单 exe 内嵌 Tauri UI：通过 `kmlink.exe ui ...` 隔离为独立子进程运行。
    Embedded(PathBuf),
    /// 调试覆盖：显式指定了 `KMLINK_UI_EXE` 环境变量时使用外部可执行文件。
    External(PathBuf),
}

fn resolve_ui_target_with(legacy_forced: bool, env_override: Option<&str>, cur_exe: Option<PathBuf>) -> Option<UiTarget> {
    if legacy_forced {
        return None;
    }
    if let Some(p) = env_override {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(UiTarget::External(pb));
        }
    }
    cur_exe.map(UiTarget::Embedded)
}

fn resolve_ui_target() -> Option<UiTarget> {
    let env_override = std::env::var("KMLINK_UI_EXE").ok();
    resolve_ui_target_with(legacy_ui_forced(), env_override.as_deref(), std::env::current_exe().ok())
}

fn ui_command_args<'a>(target: &UiTarget, args: &'a [&'a str]) -> Vec<&'a str> {
    let mut out = Vec::with_capacity(args.len() + 1);
    if matches!(target, UiTarget::Embedded(_)) {
        out.push("ui");
    }
    out.extend_from_slice(args);
    out
}

fn allow_ui_foreground() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

fn spawn_ui(args: &[&str]) -> bool {
    let Some(target) = resolve_ui_target() else {
        return false;
    };
    let exe = match &target {
        UiTarget::Embedded(p) | UiTarget::External(p) => p,
    };
    let full_args = ui_command_args(&target, args);
    allow_ui_foreground();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(&full_args);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    match cmd.spawn() {
        Ok(_) => true,
        Err(e) => {
            log!("启动 Tauri 界面失败（{}）：{e}", exe.display());
            false
        }
    }
}

/// 唤起 Tauri 设置窗口。先尝试同步投递到存活 UI；若无存活连接则以独立子进程启动 `kmlink.exe ui --daemon --show settings`。
pub fn open_settings() -> bool {
    if legacy_ui_forced() {
        return false;
    }
    allow_ui_foreground();
    if let Some(s) = SERVER.get()
        && s.try_deliver(DaemonEvent::ShowSettings, Duration::from_millis(250))
    {
        return true;
    }
    spawn_ui(&["--daemon", "--show", "settings"])
}

/// 开关 Tauri 托盘控制中心（按托盘图标锚点定位）。若无存活 UI 则以独立子进程启动 `kmlink.exe ui --daemon --show tray ...`。
pub fn toggle_tray(anchor: RECT) -> bool {
    if legacy_ui_forced() {
        return false;
    }
    allow_ui_foreground();
    let a = AnchorRect::from(anchor);
    if let Some(s) = SERVER.get()
        && s.try_deliver(DaemonEvent::ToggleTray { anchor: a }, Duration::from_millis(250))
    {
        return true;
    }
    let anchor_arg = format!("{},{},{},{}", a.left, a.top, a.right, a.bottom);
    spawn_ui(&["--daemon", "--show", "tray", "--anchor", &anchor_arg])
}

/// 若 Tauri 托盘面板开着，通知隐藏（例如左键点击托盘图标切去设置窗口）。
pub fn hide_tray() {
    if let Some(s) = SERVER.get()
        && s.has_clients()
    {
        s.push_event(DaemonEvent::HideTray);
    }
}

/// 独立命令行 `kmlink.exe settings` 时调用：
/// - 强制 `KMLINK_LEGACY_UI=1` 时返回 false 回落原生 Win32 界面；
/// - 后台正在运行时优先唤醒后台已托管的 UI 实例；
/// - 否则直接运行内嵌 Tauri 设置界面（或 `KMLINK_UI_EXE` 指定的外部覆盖），不再依赖外部 `kmlink-ui.exe`。
pub fn launch_settings_standalone() -> bool {
    if legacy_ui_forced() {
        return false;
    }
    if send_cmd_to_daemon(&UiCmd::OpenSettings).is_some_and(|r| r.ok) {
        return true;
    }
    match resolve_ui_target() {
        Some(UiTarget::External(_)) => spawn_ui(&["--show", "settings"]),
        Some(UiTarget::Embedded(_)) => {
            kmlink_ui_lib::run_from_args(&["--show".into(), "settings".into()]);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_prefix(tag: &str) -> String {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        format!(r"\\.\pipe\kmlink-test-{tag}-{}-{n}", std::process::id())
    }

    fn dummy_snapshot(paused: bool) -> AppSnapshot {
        AppSnapshot {
            daemon_running: true,
            app_version: "0.2.0".into(),
            connected: true,
            paused,
            via_usb: false,
            peer_name: "机械革命".into(),
            peer_addr: "192.168.1.118:47900".into(),
            peer_app: "0.2.0".into(),
            peer_upd: true,
            last_error: String::new(),
            kbd_out: false,
            local_name: "工位电脑".into(),
            local_ips: vec!["192.168.1.104".into()],
            port: 47900,
            me_one: true,
            local_num: 1,
            peer_num: 2,
            peer_config: "192.168.1.118".into(),
            key: "a".repeat(64),
            local_monitors: vec![MonitorInfo {
                l: 0,
                t: 0,
                r: 3840,
                b: 2160,
                dpi: Some(144),
                primary: true,
                key: "0,0,3840,2160".into(),
                hidden: false,
                orientation: 0,
            }],
            local_hidden_monitors: Vec::new(),
            peer_monitors: vec![MonitorInfo {
                l: 0,
                t: 0,
                r: 2560,
                b: 1600,
                dpi: Some(144),
                primary: true,
                key: "0,0,2560,1600".into(),
                hidden: false,
                orientation: 0,
            }],
            peer_known: true,
            layout: LayoutState { side: "left".into(), offset: 416, scale: 1.0 },
            share_mouse: true,
            share_keyboard: true,
            mouse_speed: 1.0,
            kbd_follow: true,
            audio_enabled: true,
            audio_slot: 1,
            audio_last_slot: 1,
            audio_hint: "全在 1 号放".into(),
            audio_volume: 0.85,
            clip_enabled: true,
            clip_files: true,
            clip_notify: true,
            clip_images: true,
            autostart: true,
            hotkey_vk: 0x91,
            hotkey_label: "Scroll Lock".into(),
            update: UpdateInfo::default(),
            local_id: "0123456789abcdef".into(),
            connected_count: 1,
            supports_multi: true,
            canvas: CanvasSnapshot { rev: 1, local_pos: NodePos::default() },
            peers: vec![PeerSnapshot {
                id: "1111222233334444".into(),
                num: 2,
                name: "机械革命".into(),
                config_addr: "192.168.1.118".into(),
                addr: "192.168.1.118:47900".into(),
                connected: true,
                via_usb: false,
                source: "configured".into(),
                app_version: "0.2.0".into(),
                caps: crate::proto::CAPS,
                supports_multi: true,
                supports_upd: true,
                supports_monitor_shield: true,
                supports_rotate: true,
                supports_calibrate: true,
                monitors: vec![MonitorInfo {
                    l: 0,
                    t: 0,
                    r: 2560,
                    b: 1600,
                    dpi: Some(144),
                    primary: true,
                    key: "0,0,2560,1600".into(),
                    hidden: false,
                    orientation: 0,
                }],
                hidden_monitors: Vec::new(),
                monitors_known: true,
                pos: NodePos { x: -2560, y: 416, scale: 1.0 },
                driving: false,
                driven_by: false,
                kbd_out: false,
                last_error: String::new(),
                paused: false,
            }],
            audio_target: "0123456789abcdef".into(),
            audio_last_target: "0123456789abcdef".into(),
            disconnected_peers: Vec::new(),
            supports_local_rotate: true,
            pending_rotation: None,
        }
    }

    #[test]
    fn named_pipe_cmd_and_event_roundtrip() {
        let prefix = test_prefix("rt");
        let paused = Arc::new(AtomicBool::new(false));
        let p2 = paused.clone();
        let srv = Server::start_with_handler(
            &prefix,
            Arc::new(move |cmd| match cmd {
                UiCmd::GetSnapshot => CmdReply::ok(dummy_snapshot(p2.load(Ordering::SeqCst))),
                UiCmd::SetPause { paused: on } => {
                    p2.store(on, Ordering::SeqCst);
                    CmdReply::ok(dummy_snapshot(on))
                }
                _ => CmdReply::err("unsupported"),
            }),
            Some(dummy_snapshot(false)),
        );

        // 等待监听线程建好管道
        std::thread::sleep(Duration::from_millis(80));

        // 1. 订阅事件管道：立刻收到初始快照（用 PipeLineReader 覆盖多行连续缓冲读取）
        let ev_client = connect_pipe_client(&format!("{prefix}-events"), true, 1000).expect("connect events pipe");
        let mut ev_reader = PipeLineReader::new(ev_client.0);
        let first_line = ev_reader.read_line(128 * 1024).expect("initial snapshot line");
        let first_ev: DaemonEvent = serde_json::from_str(&first_line).expect("parse initial event");
        match first_ev {
            DaemonEvent::Snapshot { snapshot } => {
                assert!(!snapshot.paused);
                assert_eq!(snapshot.peer_name, "机械革命");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(srv.has_clients());

        // 2. 命令管道一问一答
        let r1 = send_cmd_to(&prefix, &UiCmd::SetPause { paused: true }).expect("cmd reply");
        assert!(r1.ok);
        assert!(r1.snapshot.as_ref().unwrap().paused);

        // 3. 推送新快照 + ToggleTray（验证 try_deliver 返回 true 且两条紧邻消息不丢字节）
        srv.push_snapshot(dummy_snapshot(true));
        assert!(srv.try_deliver(
            DaemonEvent::ToggleTray {
                anchor: AnchorRect { left: 100, top: 1000, right: 132, bottom: 1032 },
            },
            Duration::from_millis(500),
        ));
        let l2 = ev_reader.read_line(128 * 1024).expect("second event");
        let ev2: DaemonEvent = serde_json::from_str(&l2).unwrap();
        assert!(matches!(ev2, DaemonEvent::Snapshot { snapshot } if snapshot.paused));

        let l3 = ev_reader.read_line(128 * 1024).expect("third event");
        let ev3: DaemonEvent = serde_json::from_str(&l3).unwrap();
        assert!(matches!(ev3, DaemonEvent::ToggleTray { anchor } if anchor.left == 100));

        // 4. 相同快照去重，不重复推送
        srv.push_snapshot(dummy_snapshot(true));
        assert!(srv.try_deliver(DaemonEvent::ShowSettings, Duration::from_millis(500)));
        let l4 = ev_reader.read_line(128 * 1024).expect("fourth event");
        assert!(matches!(serde_json::from_str::<DaemonEvent>(&l4).unwrap(), DaemonEvent::ShowSettings));

        // 5. 客户端断开后 try_deliver 必须立刻剔除僵尸句柄并返回 false（不再静默吞掉托盘点击）
        drop(ev_client);
        std::thread::sleep(Duration::from_millis(30));
        assert!(!srv.try_deliver(DaemonEvent::ShowSettings, Duration::from_millis(500)));
        assert!(!srv.has_clients());

        srv.shutdown();
    }

    #[test]
    fn wake_running_settings_sends_open_settings() {
        let prefix = test_prefix("wake");
        // 未监听时快速返回 false
        assert!(!wake_settings_at(&prefix, 1, Duration::from_millis(10)));

        let woke = Arc::new(AtomicBool::new(false));
        let woke_c = woke.clone();
        let srv = Server::start_with_handler(
            &prefix,
            Arc::new(move |cmd| match cmd {
                UiCmd::OpenSettings => {
                    woke_c.store(true, Ordering::SeqCst);
                    CmdReply::ok(dummy_snapshot(false))
                }
                _ => CmdReply::err("unsupported"),
            }),
            Some(dummy_snapshot(false)),
        );
        std::thread::sleep(Duration::from_millis(80));
        assert!(wake_settings_at(&prefix, 3, Duration::from_millis(30)));
        assert!(woke.load(Ordering::SeqCst));
        srv.shutdown();
    }

    #[test]
    fn validation_rules() {
        let ips = vec!["192.168.1.104".to_string()];
        assert_eq!(validate_peer_addr("", &ips), Ok(String::new()));
        assert_eq!(validate_peer_addr("192.168.1.118", &ips), Ok("192.168.1.118".into()));
        assert_eq!(validate_peer_addr("192.168.1.118:47900", &ips), Ok("192.168.1.118:47900".into()));
        assert_eq!(validate_peer_addr("192.168.1.104", &ips), Err("这是本机地址"));
        assert_eq!(validate_peer_addr("127.0.0.1", &ips), Err("这是本机地址"));
        assert_eq!(validate_peer_addr("localhost", &ips), Err("这是本机地址"));
        assert_eq!(validate_peer_addr("999.999.999.999", &ips), Err("格式不对"));
        assert_eq!(validate_peer_addr("192.168.1.2:0", &ips), Err("格式不对"));

        assert!(hotkey_ok(0x91));
        assert!(hotkey_ok(0x70));
        assert!(hotkey_ok(0x87));
        assert!(!hotkey_ok(0x41));
        assert_eq!(hotkey_name(0x91), "Scroll Lock");
        assert_eq!(hotkey_name(0x7B), "F12");

        assert_eq!(clean_name("  工位电脑  "), Some("工位电脑".into()));
        assert_eq!(clean_name("   "), None);
        assert_eq!(clean_name(&"a".repeat(17)), None);
        assert_eq!(clean_name("abc\ndef"), None);
    }

    #[test]
    fn multi_pc_ipc_schema_and_commands() {
        let snap = dummy_snapshot(false);
        let val = serde_json::to_value(&snap).unwrap();
        let obj = val.as_object().unwrap();

        for key in [
            "local_id",
            "connected_count",
            "supports_multi",
            "canvas",
            "peers",
            "audio_target",
            "audio_last_target",
        ] {
            assert!(obj.contains_key(key), "missing AppSnapshot key: {key}");
        }
        assert_eq!(obj["canvas"]["rev"], 1);
        assert_eq!(obj["canvas"]["local_pos"]["x"], 0);
        assert_eq!(obj["canvas"]["local_pos"]["y"], 0);
        assert_eq!(obj["canvas"]["local_pos"]["scale"], 1.0);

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
            "supports_monitor_shield",
            "supports_rotate",
            "supports_calibrate",
            "monitors",
            "monitors_known",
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

        // 全部 6 条多机扩展 UiCmd 的 JSON 契约往返校验
        let mut nodes = BTreeMap::new();
        nodes.insert("aaaa1111bbbb2222".to_string(), NodePos { x: 0, y: 0, scale: 1.0 });
        nodes.insert("cccc3333dddd4444".to_string(), NodePos { x: 1920, y: 0, scale: 1.25 });
        let cases = [
            (r#"{"cmd":"add_peer","addr":"192.168.1.20"}"#, UiCmd::AddPeer { addr: "192.168.1.20".into() }),
            (
                r#"{"cmd":"remove_peer","id":"cccc3333dddd4444"}"#,
                UiCmd::RemovePeer { id: "cccc3333dddd4444".into(), addr: None },
            ),
            (
                r#"{"cmd":"remove_peer","id":"","addr":"192.168.1.20"}"#,
                UiCmd::RemovePeer { id: String::new(), addr: Some("192.168.1.20".into()) },
            ),
            (
                r#"{"cmd":"rename_peer_by_id","id":"cccc3333dddd4444","name":"MacBook"}"#,
                UiCmd::RenamePeerById { id: "cccc3333dddd4444".into(), name: "MacBook".into() },
            ),
            (
                r#"{"cmd":"set_canvas","nodes":{"aaaa1111bbbb2222":{"x":0,"y":0,"scale":1.0},"cccc3333dddd4444":{"x":1920,"y":0,"scale":1.25}}}"#,
                UiCmd::SetCanvas { nodes },
            ),
            (
                r#"{"cmd":"set_canvas_node","id":"cccc3333dddd4444","x":2560,"y":120,"scale":1.5}"#,
                UiCmd::SetCanvasNode { id: "cccc3333dddd4444".into(), x: 2560, y: 120, scale: 1.5 },
            ),
            (
                r#"{"cmd":"set_audio_target","target":"all"}"#,
                UiCmd::SetAudioTarget { target: "all".into() },
            ),
            (
                r#"{"cmd":"set_peer_pause","id":"cccc3333dddd4444","paused":true}"#,
                UiCmd::SetPeerPause { id: "cccc3333dddd4444".into(), paused: true },
            ),
            (
                r#"{"cmd":"reconnect_peer","id":"cccc3333dddd4444","addr":"192.168.1.20"}"#,
                UiCmd::ReconnectPeer { id: "cccc3333dddd4444".into(), addr: Some("192.168.1.20".into()) },
            ),
            (
                r#"{"cmd":"forget_disconnected_peer","id":"cccc3333dddd4444"}"#,
                UiCmd::ForgetDisconnectedPeer { id: "cccc3333dddd4444".into() },
            ),
        ];
        for (raw, expected) in cases {
            let parsed: UiCmd = serde_json::from_str(raw).unwrap();
            assert_eq!(parsed, expected);
            let encoded = serde_json::to_string(&parsed).unwrap();
            let roundtrip: UiCmd = serde_json::from_str(&encoded).unwrap();
            assert_eq!(roundtrip, expected);
        }
    }

    #[test]
    fn build_snapshot_multi_pc_and_legacy_compat() {
        let mut cfg = Config {
            node_id: "bbb2222222222222".into(),
            name: "Middle".into(),
            port: 47900,
            key: "a".repeat(64),
            ..Default::default()
        };
        cfg.peers = vec![
            config::PeerCfg { addr: "192.168.1.10".into(), node_id: "aaa1111111111111".into(), name: "Left".into() },
            config::PeerCfg { addr: "192.168.1.30".into(), node_id: String::new(), name: String::new() },
        ];
        cfg.peer = "192.168.1.10".into();
        cfg.canvas.rev = 7;
        cfg.canvas.nodes.insert("bbb2222222222222".into(), NodePos { x: 0, y: 0, scale: 1.0 });
        cfg.canvas.nodes.insert("aaa1111111111111".into(), NodePos { x: -1920, y: 0, scale: 1.0 });
        cfg.audio.set_target("ccc3333333333333", &cfg.node_id);

        let mut st = Status::default();
        st.peers.insert(
            "aaa1111111111111".into(),
            crate::hub::PeerRuntime {
                id: "aaa1111111111111".into(),
                sid: 1,
                name: "LeftLive".into(),
                addr: "192.168.1.10:47900".into(),
                dial_addr: "192.168.1.10:47900".into(),
                connected: true,
                client: true,
                via_usb: false,
                source: "configured".into(),
                app_version: "0.2.0".into(),
                caps: crate::proto::CAPS,
                monitors: vec![Rect::new(0, 0, 1920, 1080)],
                dpis: vec![96],
                orientations: Vec::new(),
                hidden_monitors: Vec::new(),
                hidden_dpis: Vec::new(),
                hidden_orientations: Vec::new(),
                monitors_known: true,
                last_error: String::new(),
            },
        );
        st.peers.insert(
            "ccc3333333333333".into(),
            crate::hub::PeerRuntime {
                id: "ccc3333333333333".into(),
                sid: 2,
                name: "RightGossip".into(),
                addr: "192.168.1.30:47900".into(),
                dial_addr: "192.168.1.30:47900".into(),
                connected: true,
                client: false,
                via_usb: false,
                source: "discovered".into(),
                app_version: "0.2.0".into(),
                caps: crate::proto::CAPS,
                monitors: vec![Rect::new(0, 0, 2560, 1440)],
                dpis: vec![144],
                orientations: Vec::new(),
                hidden_monitors: Vec::new(),
                hidden_dpis: Vec::new(),
                hidden_orientations: Vec::new(),
                monitors_known: true,
                last_error: String::new(),
            },
        );
        st.driving_id = Some("ccc3333333333333".into());
        st.kbd_out_id = Some("ccc3333333333333".into());
        st.refresh_summary(Some("aaa1111111111111"));

        let snap = build_snapshot_with(
            &cfg,
            &st,
            vec!["192.168.1.20".into()],
            vec![MonitorInfo {
                l: 0,
                t: 0,
                r: 1920,
                b: 1080,
                dpi: Some(96),
                primary: true,
                key: "0,0,1920,1080".into(),
                hidden: false,
                orientation: 0,
            }],
            false,
            &BTreeMap::new(),
            None,
            config::StatusFile::default(),
        );
        assert_eq!(snap.local_id, "bbb2222222222222");
        assert_eq!(snap.connected_count, 2);
        assert!(snap.connected);
        assert!(snap.supports_multi);
        // 3 节点字典序：aaa -> 1, bbb(local) -> 2, ccc -> 3
        assert_eq!(snap.local_num, 2);
        assert_eq!(snap.peers.len(), 2);
        assert_eq!(snap.peers[0].id, "aaa1111111111111");
        assert_eq!(snap.peers[0].num, 1);
        assert_eq!(snap.peers[0].source, "configured");
        assert_eq!(snap.peers[0].pos, NodePos { x: -1920, y: 0, scale: 1.0 });
        assert_eq!(snap.peers[1].id, "ccc3333333333333");
        assert_eq!(snap.peers[1].num, 3);
        assert!(snap.peers[1].driving);
        assert!(snap.peers[1].kbd_out);
        assert_eq!(snap.peers[1].pos, NodePos { x: 1920, y: 0, scale: 1.0 });
        assert_eq!(snap.audio_target, "ccc3333333333333");
        assert_eq!(snap.audio_hint, "全在 3 号放");
        assert!(snap.audio_enabled);
    }

    #[test]
    fn embedded_ui_target_and_args() {
        let cur = PathBuf::from(r"C:\tmp\kmlink.exe");
        // 默认走单 exe 内嵌 `kmlink.exe ui ...` 子命令
        let t = resolve_ui_target_with(false, None, Some(cur.clone()));
        assert_eq!(t, Some(UiTarget::Embedded(cur.clone())));
        assert_eq!(
            ui_command_args(t.as_ref().unwrap(), &["--daemon", "--show", "settings"]),
            vec!["ui", "--daemon", "--show", "settings"]
        );
        // KMLINK_LEGACY_UI=1 时强制降级原生 Win32 界面
        assert_eq!(resolve_ui_target_with(true, None, Some(cur.clone())), None);
        // 无效的 KMLINK_UI_EXE 路径自动回退内嵌子命令，绝不要求外部 kmlink-ui.exe
        let missing = resolve_ui_target_with(false, Some(r"C:\nonexistent-kmlink-ui-12345.exe"), Some(cur.clone()));
        assert_eq!(missing, Some(UiTarget::Embedded(cur)));
        // 显式指向存在的外部可执行文件时按外部方式启动（不加 `ui` 子命令）
        let self_exe = std::env::current_exe().unwrap();
        let ext = resolve_ui_target_with(false, Some(self_exe.to_str().unwrap()), Some(self_exe.clone()));
        assert_eq!(ext, Some(UiTarget::External(self_exe)));
        assert_eq!(
            ui_command_args(ext.as_ref().unwrap(), &["--daemon", "--show", "tray"]),
            vec!["--daemon", "--show", "tray"]
        );
    }

    #[test]
    fn snapshot_splits_local_and_peer_hidden_monitors_and_promotes_primary() {
        let mut cfg = Config {
            node_id: "bbb2222222222222".into(),
            name: "GEJUNJIE".into(),
            key: config::new_key_hex(),
            ..Config::default()
        };
        // 屏蔽 OS 主屏（0,0,3840,2160），允许剩余副屏自动接管 primary
        cfg.hidden_monitors.insert("0,0,3840,2160".into());

        let mut st = Status::default();
        st.peers.insert(
            "aaa1111111111111".into(),
            crate::hub::PeerRuntime {
                id: "aaa1111111111111".into(),
                sid: 1,
                name: "MacMini".into(),
                addr: "10.200.96.115:47900".into(),
                dial_addr: "10.200.96.115:47900".into(),
                connected: true,
                client: true,
                via_usb: false,
                source: "configured".into(),
                app_version: "0.2.4".into(),
                caps: crate::proto::CAPS,
                monitors: vec![Rect::new(0, 0, 1920, 1080)],
                dpis: vec![96],
                orientations: vec![90],
                hidden_monitors: vec![Rect::new(1920, 0, 3840, 1080)],
                hidden_dpis: vec![96],
                hidden_orientations: vec![180],
                monitors_known: true,
                last_error: String::new(),
            },
        );
        st.refresh_summary(None);

        let snap = build_snapshot_with(
            &cfg,
            &st,
            vec!["10.4.63.46".into()],
            vec![
                MonitorInfo {
                    l: 0,
                    t: 0,
                    r: 3840,
                    b: 2160,
                    dpi: Some(144),
                    primary: true,
                    key: "0,0,3840,2160".into(),
                    hidden: false,
                    orientation: 0,
                },
                MonitorInfo {
                    l: 0,
                    t: 2160,
                    r: 2560,
                    b: 3760,
                    dpi: Some(192),
                    primary: false,
                    key: "0,2160,2560,3760".into(),
                    hidden: false,
                    orientation: 180,
                },
            ],
            false,
            &BTreeMap::new(),
            None,
            config::StatusFile::default(),
        );
        assert_eq!(snap.local_monitors.len(), 1);
        assert_eq!(snap.local_monitors[0].key, "0,2160,2560,3760");
        assert!(snap.local_monitors[0].primary);
        assert_eq!(snap.local_hidden_monitors.len(), 1);
        assert_eq!(snap.local_hidden_monitors[0].key, "0,0,3840,2160");
        assert!(snap.local_hidden_monitors[0].hidden);

        assert_eq!(snap.peers.len(), 1);
        assert!(snap.peers[0].supports_monitor_shield);
        assert_eq!(snap.peers[0].hidden_monitors.len(), 1);
        assert_eq!(snap.peers[0].hidden_monitors[0].key, "1920,0,3840,1080");
        assert!(snap.peers[0].hidden_monitors[0].hidden);

        let c1 = UiCmd::SetMonitorHidden { node_id: "aaa1111111111111".into(), key: "0,0,1920,1080".into(), hidden: true };
        let j1 = serde_json::to_string(&c1).unwrap();
        assert_eq!(serde_json::from_str::<UiCmd>(&j1).unwrap(), c1);
        let c2 = UiCmd::RestoreAllMonitors;
        let j2 = serde_json::to_string(&c2).unwrap();
        assert_eq!(serde_json::from_str::<UiCmd>(&j2).unwrap(), c2);
    }
}
