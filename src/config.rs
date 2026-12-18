//! 配置：%APPDATA%\kmlink\config.toml。设置窗口（另一个进程）写它，主程序每秒看一次修改时间并重新加载。
//!
//! 同目录下另有几个主程序和设置窗口之间传话的小文件（JSON）：
//!   peer.json        主程序写：对方名字、显示器、每块的有效 DPI（dpis，和 monitors 一一对应；旧对方没有 = 不知道）。
//!   status.json      主程序写（启动时、连接状态变化时、退出时）：pid、是否连着、对方名字/地址、是否暂停、时间。
//!                    原子写（临时文件再改名）。设置窗口只在 connected 且 pid 还活着时认为连着。
//!   rename_peer.json 设置窗口写（给对方改名）：{name, t}。主程序每秒看一次，读了就删；连着且 t 在 10 秒内才发给对方。
//! 名字（本机、对方）：去掉首尾空白，不能为空，最多 NAME_MAX 个字符。

use crate::geom::{Desk, Layout, NodePos, Rect, Side};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 47900;

/// 配置里的单台对端记录（支持多机配置与节点 ID 绑定）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerCfg {
    pub addr: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

/// 多机 2D 画布排布（LWW 同步）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CanvasCfg {
    pub rev: u64,
    #[serde(default)]
    pub nodes: BTreeMap<String, NodePos>,
}

/// 手动取消连接（点 `×`）后加入本地静音名单的对端记录：
/// 阻止被动连入、Gossip 自动发现与 USB 线自动重连；在连接页底部虚线收纳条支持一键重连或隐藏记录。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BlockedPeer {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub config_addr: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub addr: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

impl BlockedPeer {
    pub fn effective_id(&self) -> String {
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

/// `peers.json` 缓存中的单台对端显示器与地址信息。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CachedPeer {
    pub name: String,
    pub monitors: Vec<Rect>,
    pub dpis: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orientations: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_monitors: Vec<Rect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_dpis: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_orientations: Vec<u16>,
    pub last_addr: String,
}

/// 单块显示器的跨平台稳定几何键：`"l,t,r,b"`。
pub fn monitor_key(r: Rect) -> String {
    format!("{},{},{},{}", r.l, r.t, r.r, r.b)
}

/// 按本机 `hidden_monitors` 几何键集合将系统上报的全部显示器（含 DPI 与方向角）拆分为「活跃屏」与「已屏蔽屏」。
/// 强制保底至少保留 1 块活跃屏：若所有物理显示器都命中屏蔽集，自动全部按活跃处理。
pub fn split_monitors_full(
    monitors: &[Rect],
    dpis: &[u32],
    orientations: &[u16],
    hidden_keys: &BTreeSet<String>,
) -> (Desk, Vec<u32>, Vec<u16>, Vec<Rect>, Vec<u32>, Vec<u16>) {
    let full_orients: Vec<u16> = (0..monitors.len())
        .map(|i| crate::proto::sanitize_orientation(orientations.get(i).copied().unwrap_or(0)))
        .collect();
    if hidden_keys.is_empty() || monitors.len() <= 1 {
        return (Desk::new(monitors.to_vec()), dpis.to_vec(), full_orients, Vec::new(), Vec::new(), Vec::new());
    }
    let mut act_r = Vec::with_capacity(monitors.len());
    let mut act_d = Vec::with_capacity(dpis.len());
    let mut act_o = Vec::with_capacity(monitors.len());
    let mut hid_r = Vec::new();
    let mut hid_d = Vec::new();
    let mut hid_o = Vec::new();
    for (i, &r) in monitors.iter().enumerate() {
        let d = dpis.get(i).copied().unwrap_or(96);
        let o = full_orients[i];
        if hidden_keys.contains(&monitor_key(r)) {
            hid_r.push(r);
            hid_d.push(d);
            hid_o.push(o);
        } else {
            act_r.push(r);
            act_d.push(d);
            act_o.push(o);
        }
    }
    if act_r.is_empty() {
        return (Desk::new(monitors.to_vec()), dpis.to_vec(), full_orients, Vec::new(), Vec::new(), Vec::new());
    }
    (Desk::new(act_r), act_d, act_o, hid_r, hid_d, hid_o)
}

/// 按本机 `hidden_monitors` 几何键集合将系统上报的全部显示器拆分为「活跃屏」与「已屏蔽屏」。
/// 强制保底至少保留 1 块活跃屏：若所有物理显示器都命中屏蔽集（例如拔掉了唯一未屏蔽屏），自动全部按活跃处理。
#[allow(dead_code)]
pub fn split_monitors_by_hidden(
    monitors: &[Rect],
    dpis: &[u32],
    hidden_keys: &BTreeSet<String>,
) -> (Desk, Vec<u32>, Vec<Rect>, Vec<u32>) {
    let (d, ad, _, hr, hd, _) = split_monitors_full(monitors, dpis, &[], hidden_keys);
    (d, ad, hr, hd)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 持久节点 ID（16 位小写十六进制），首次启动自动生成并持久化；区别于每次启动随机的 instance_id。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_id: String,
    /// 本机名字（显示用），默认计算机名。
    pub name: String,
    /// 本机监听端口（TCP 和 UDP 同号）。
    pub port: u16,
    /// 旧版单对端地址（向后兼容：保存时自动镜像 `peers[0].addr`）。
    pub peer: String,
    /// 多机对端配置列表（最多 8 台）。
    #[serde(default)]
    pub peers: Vec<PeerCfg>,
    /// 配对密钥：64 个十六进制字符（32 字节），所有电脑须相同。
    pub key: String,
    pub layout: LayoutCfg,
    /// 多机 2D 画布排布。
    #[serde(default)]
    pub canvas: CanvasCfg,
    pub input: InputCfg,
    pub clipboard: ClipCfg,
    pub audio: AudioCfg,
    /// 鼠标、键盘各自的开关（所有电脑同步）。
    pub share: ShareCfg,
    /// 开机自启（写 HKCU\...\Run）。
    pub autostart: bool,
    /// 本机编号（2-PC 兼容编号：1 或 2，0 = 还没定）。
    pub num: u8,
    /// 单台对端指定暂停集合（存持久化 `node_id` 或尚未握手的 `addr:<ip>`）。
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub paused_peers: BTreeSet<String>,
    /// 单台对端指定暂停的 Lamport 版本号（`node_id -> rev`，供重连时双端 LWW 对齐）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub paused_peer_revs: BTreeMap<String, u64>,
    /// 手动断开的对端静音名单（阻止自动拨号、入站握手与 Gossip 自动重连）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_peers: Vec<BlockedPeer>,
    /// 本机已屏蔽（隐藏）的显示器几何键集合（格式 `"l,t,r,b"`，不参与画布与跨屏边缘判定，至少保留 1 块活跃屏）。
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub hidden_monitors: BTreeSet<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutCfg {
    #[serde(flatten)]
    pub layout: Layout,
    /// 修改时间（毫秒）。两台同步排布时，较新的覆盖较旧的。
    pub rev: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct InputCfg {
    /// 在对方屏幕上的移动速度倍数。
    pub speed: f64,
    /// 强制回到本机 / 在本机时切换“暂停共享”（跨屏、键盘、剪贴板、声音都停）的热键（虚拟键码，默认 Scroll Lock = 0x91；
    /// 设置窗口里可换成功能键，见 settings::hotkey_ok）。
    pub hotkey_vk: u32,
    /// 键盘跟随鼠标：本机键盘打到最后真正在用的那只鼠标所在的那台。
    pub kbd_follow: bool,
}

/// 鼠标、键盘各自能不能用到对方那台，互不影响。两台同步（任一台改两台一起变；同排布的 rev，较新的覆盖较旧的）。
/// 声音的开关就是 audio.mode（off = 关）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareCfg {
    /// 鼠标：推到边能跨到对方那台。
    pub mouse: bool,
    /// 键盘：能打到对方那台（跟着跨过去的光标走；开了跟随还跟最后在用的鼠标走；鼠标关着时总是跟随）。
    pub keyboard: bool,
    pub rev: u64,
}

impl Default for ShareCfg {
    fn default() -> Self {
        Self { mouse: true, keyboard: true, rev: 0 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipCfg {
    pub enabled: bool,
    pub images: bool,
    pub max_text_kb: u32,
    pub max_image_mb: u32,
    /// 复制后在屏幕底部弹提示（两台同时弹）。
    pub notify: bool,
    /// 复制的文件也同步（粘贴时才传）。
    pub files: bool,
}

/// 声音模式（本机视角）。两台同步：对方的“本机听”= 本机的“对方听”。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum AudioMode {
    /// 关
    #[default]
    Off,
    /// 本机听：对方的声音也在本机放（本机的声音不发过去）
    Here,
    /// 对方听：本机的声音发到对方放，本机静音
    There,
    /// 两台放：两台的声音混在一起，两台都放
    Both,
}

impl AudioMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AudioMode::Off => "off",
            AudioMode::Here => "here",
            AudioMode::There => "there",
            AudioMode::Both => "both",
        }
    }
    /// 不认识的当“关”（新版本的模式名不至于让旧版本读不了配置）。
    pub fn parse(s: &str) -> AudioMode {
        match s.trim() {
            "here" => AudioMode::Here,
            "there" => AudioMode::There,
            "both" => AudioMode::Both,
            _ => AudioMode::Off,
        }
    }
    /// 把本机的声音发给对方。
    pub fn send(self) -> bool {
        matches!(self, AudioMode::There | AudioMode::Both)
    }
    /// 放对方发来的声音。
    pub fn play(self) -> bool {
        matches!(self, AudioMode::Here | AudioMode::Both)
    }
    /// 换到对方视角。
    pub fn mirrored(self) -> AudioMode {
        match self {
            AudioMode::Here => AudioMode::There,
            AudioMode::There => AudioMode::Here,
            m => m,
        }
    }
}

impl From<String> for AudioMode {
    fn from(s: String) -> Self {
        AudioMode::parse(&s)
    }
}

impl From<AudioMode> for String {
    fn from(m: AudioMode) -> Self {
        m.as_str().into()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioCfg {
    pub mode: AudioMode,
    /// 最近一次开着的模式（不会是 off，本机视角）：声音开关重新打开时恢复它。
    pub last: AudioMode,
    /// 多机声音目标：`"off"` | `"all"` | `<node_id>`（为空时按旧版 `mode` 兼容换算）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// 多机最近一次非 `"off"` 的声音目标（`"all"` | `<node_id>`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_target: String,
    /// 修改时间（毫秒，同排布的 rev）：多机/两台同步模式，较新的覆盖较旧的。
    pub rev: u64,
    /// rev 是给哪个模式发的：和 mode 不一样 = 有人手改了 config.toml（哪怕 kmlink 当时没在跑），要发新 rev。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rev_mode: Option<AudioMode>,
    /// 对方声音在本机的音量（0～1）。
    pub volume: f32,
    /// 抗抖动缓冲调参（排查用；不写 = 程序默认值，也不会被写回文件，默认值以后改了能生效）：
    /// 迟到分位（1 = 窗口里最晚的那包）、上下限（毫秒）、统计窗口（秒）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_q: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_min_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_max_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_window_s: Option<u32>,
}

impl Default for AudioCfg {
    fn default() -> Self {
        Self {
            mode: AudioMode::Off,
            last: AudioMode::Both,
            target: String::new(),
            last_target: String::new(),
            rev: 0,
            rev_mode: None,
            volume: 1.0,
            buffer_q: None,
            buffer_min_ms: None,
            buffer_max_ms: None,
            buffer_window_s: None,
        }
    }
}

impl AudioCfg {
    /// 改模式（不动 rev）：开着的模式记进 last。
    pub fn set_mode(&mut self, m: AudioMode) {
        self.mode = m;
        if m != AudioMode::Off {
            self.last = m;
        }
    }

    /// 多机设置声音路由目标（`"off"` | `"all"` | `<node_id>`），同时镜像到旧版 `mode`/`last`。
    pub fn set_target(&mut self, target: &str, local_id: &str) {
        let t = normalize_audio_target(target);
        self.target = t.clone();
        if t != "off" {
            self.last_target = t.clone();
        }
        let m = target_to_mode(&t, local_id);
        self.set_mode(m);
    }

    /// 有效的当前多机声音目标（`"off"` | `"all"` | `<node_id>`）。
    pub fn effective_target(&self, local_id: &str, primary_peer_id: Option<&str>) -> String {
        if !self.target.trim().is_empty() {
            return normalize_audio_target(&self.target);
        }
        mode_to_target(self.mode, local_id, primary_peer_id)
    }

    /// 有效的最近非 `"off"` 多机声音目标（`"all"` | `<node_id>`）。
    pub fn effective_last_target(&self, local_id: &str, primary_peer_id: Option<&str>) -> String {
        let lt = self.last_target.trim();
        if !lt.is_empty() && !lt.eq_ignore_ascii_case("off") {
            return normalize_audio_target(lt);
        }
        let t = mode_to_target(self.on_mode(), local_id, primary_peer_id);
        if t == "off" { "all".into() } else { t }
    }

    /// 声音开关打开时用的模式：上次开着的那个。
    pub fn on_mode(&self) -> AudioMode {
        if self.last == AudioMode::Off { AudioMode::Both } else { self.last }
    }

    /// 发现手改：rev_mode 和 mode 不一致 → rev 变新；旧配置没有 rev_mode → 只补记，不变 rev。改了返回 true（要存盘）。
    pub fn claim_hand_edit(&mut self) -> bool {
        match self.rev_mode {
            Some(m) if m == self.mode => false,
            Some(_) => {
                self.rev = next_rev(self.rev);
                self.rev_mode = Some(self.mode);
                true
            }
            None => {
                self.rev_mode = Some(self.mode);
                true
            }
        }
    }

    pub fn tune(&self) -> crate::jitter::Tune {
        let d = crate::jitter::Tune::default();
        crate::jitter::Tune {
            q: self.buffer_q.filter(|q| (0.5..=1.0).contains(q)).unwrap_or(d.q),
            min_ms: self.buffer_min_ms.unwrap_or(d.min_ms).clamp(10, 500),
            max_ms: self.buffer_max_ms.unwrap_or(d.max_ms).clamp(10, 500),
            window_s: self.buffer_window_s.unwrap_or(d.window_s).clamp(6, 3600),
            ..d
        }
    }
}

#[cfg(test)]
mod num_tests {
    use super::*;

    #[test]
    fn numbers_agree_on_both_sides() {
        // 都没定：按排布（两台看到的排布互为镜像）
        assert_eq!(resolve_num(0, 0, Side::Right, 1, 2), 1);
        assert_eq!(resolve_num(0, 0, Side::Left, 2, 1), 2);
        assert_eq!(resolve_num(0, 0, Side::Bottom, 1, 2), 1);
        // 定了就不跟排布变
        assert_eq!(resolve_num(2, 1, Side::Right, 1, 2), 2);
        assert_eq!(resolve_num(1, 0, Side::Left, 1, 2), 1);
        // 本机没定：取对方的另一个
        assert_eq!(resolve_num(0, 1, Side::Right, 1, 2), 2);
        // 撞号：id 小的保留
        let (a, b) = (resolve_num(1, 1, Side::Right, 5, 9), resolve_num(1, 1, Side::Left, 9, 5));
        assert_eq!((a, b), (1, 2));
        // 坏值当没定
        assert_eq!(resolve_num(7, 0, Side::Left, 1, 2), 2);
    }

    #[test]
    fn audio_slots_map_to_own_view() {
        for me_one in [true, false] {
            for k in 0..4 {
                assert_eq!(audio_mode_slot(audio_slot_mode(k, me_one), me_one), k);
            }
        }
        assert_eq!(audio_slot_mode(1, true), AudioMode::Here);
        assert_eq!(audio_slot_mode(1, false), AudioMode::There);
        assert_eq!(audio_mode_slot(AudioMode::Here, false), 2);
    }
}

#[cfg(test)]
mod audio_cfg_tests {
    use super::*;

    #[test]
    fn tuning_defaults_not_written_and_old_values_read() {
        let mut c = Config::default();
        c.audio.mode = AudioMode::Both;
        let s = toml::to_string(&c).unwrap();
        assert!(s.contains("mode = \"both\""));
        assert!(!s.contains("buffer_"), "{s}");
        let old: Config = toml::from_str("[audio]
mode = \"here\"
buffer_q = 0.99
buffer_min_ms = 60
").unwrap();
        assert_eq!(old.audio.mode, AudioMode::Here);
        let t = old.audio.tune();
        assert_eq!((t.q, t.min_ms), (0.99, 60));
        assert_eq!(t.window_s, crate::jitter::Tune::default().window_s);
        let mut a = AudioCfg { mode: AudioMode::Both, rev: 5, ..Default::default() };
        assert!(a.claim_hand_edit(), "旧配置：补记");
        assert_eq!((a.rev, a.rev_mode), (5, Some(AudioMode::Both)));
        assert!(!a.claim_hand_edit());
        a.mode = AudioMode::Off; // 关着 kmlink 时手改
        assert!(a.claim_hand_edit());
        assert!(a.rev > 5);
        assert_eq!(a.rev_mode, Some(AudioMode::Off));
        let bad: Config = toml::from_str("[audio]
mode = \"party\"
").unwrap();
        assert_eq!(bad.audio.mode, AudioMode::Off, "不认识的模式当关，不让整个配置读不了");
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            node_id: String::new(),
            name: computer_name(),
            port: DEFAULT_PORT,
            peer: String::new(),
            peers: Vec::new(),
            key: String::new(),
            layout: LayoutCfg::default(),
            canvas: CanvasCfg::default(),
            input: InputCfg::default(),
            clipboard: ClipCfg::default(),
            audio: AudioCfg::default(),
            share: ShareCfg::default(),
            autostart: false,
            num: 0,
            paused_peers: BTreeSet::new(),
            paused_peer_revs: BTreeMap::new(),
            blocked_peers: Vec::new(),
            hidden_monitors: BTreeSet::new(),
        }
    }
}

/// 规范化声音路由目标字符串：`"off"` / `"all"` / 清洗后的 `<node_id>`（非法退回 `"off"`）。
pub fn normalize_audio_target(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("off") {
        return "off".into();
    }
    if t.eq_ignore_ascii_case("all") {
        return "all".into();
    }
    let clean = crate::proto::sanitize_node_id(t);
    if clean.is_empty() { "off".into() } else { clean }
}

/// 将多机声音路由目标转为本机视角的旧版 `AudioMode`（用于镜像保存与兼容显示）。
pub fn target_to_mode(target: &str, local_id: &str) -> AudioMode {
    match target.trim() {
        "" | "off" => AudioMode::Off,
        "all" => AudioMode::Both,
        t if !local_id.is_empty() && t == local_id => AudioMode::Here,
        _ => AudioMode::There,
    }
}

/// 将本机视角旧版 `AudioMode` 换算成多机路由目标。
pub fn mode_to_target(mode: AudioMode, local_id: &str, peer_id: Option<&str>) -> String {
    match mode {
        AudioMode::Off => "off".into(),
        AudioMode::Both => "all".into(),
        AudioMode::Here => {
            if local_id.is_empty() {
                "all".into()
            } else {
                local_id.to_string()
            }
        }
        AudioMode::There => match peer_id.filter(|s| !s.is_empty()) {
            Some(pid) => pid.to_string(),
            None => "all".into(),
        },
    }
}

/// 将多机声音路由目标翻译成发给旧版 2-PC 对端（无 `CAP_MULTI`）的 `Msg::Audio.mode`（本机视角）。
pub fn target_for_legacy_peer(target: &str, local_id: &str, peer_id: &str) -> AudioMode {
    match target.trim() {
        "" | "off" => AudioMode::Off,
        "all" => AudioMode::Both,
        t if !local_id.is_empty() && t == local_id => AudioMode::Here,
        t if !peer_id.is_empty() && t == peer_id => AudioMode::There,
        // 路由目标是第三台机器时，旧版对端既不播也不发（不打扰它）
        _ => AudioMode::Off,
    }
}

/// 生成 16 位小写十六进制持久节点 ID。
pub fn new_node_id() -> String {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("getrandom");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 确定性显示编号（1..=9）：
/// - ≤ 1 台对端且经典编号有效（或 2-PC 场景）：保留 1/2 编号；
/// - ≥ 2 台对端：所有参与节点按 `node_id` 字典序排列赋 1..=9，每台机器一致且拖拽不变。
pub fn assign_display_nums(
    local_id: &str,
    cfg_num: u8,
    layout_side: Side,
    peer_ids: &[String],
) -> (u8, HashMap<String, u8>) {
    let mut map = HashMap::new();
    let me_one = match cfg_num {
        1 => true,
        2 => false,
        _ => matches!(layout_side, Side::Right | Side::Bottom),
    };
    if peer_ids.is_empty() {
        return (if me_one { 1 } else { 2 }, map);
    }
    if peer_ids.len() == 1 {
        let local_num = if me_one { 1 } else { 2 };
        let peer_num = 3 - local_num;
        map.insert(peer_ids[0].clone(), peer_num);
        return (local_num, map);
    }
    let mut all: Vec<String> = Vec::with_capacity(peer_ids.len() + 1);
    if !local_id.is_empty() {
        all.push(local_id.to_string());
    }
    for id in peer_ids {
        if !id.is_empty() && !all.contains(id) {
            all.push(id.clone());
        }
    }
    all.sort();
    let mut local_num = 1u8;
    for (idx, id) in all.into_iter().enumerate() {
        let n = (idx + 1).min(9) as u8;
        if id == local_id {
            local_num = n;
        } else {
            map.insert(id, n);
        }
    }
    (local_num, map)
}

impl Config {
    /// 本机是不是 1 号：编号定了按编号；还没定（没连上过）按排布临时算（对方在右边或下边 = 本机是 1）。
    pub fn me_one(&self) -> bool {
        match self.num {
            1 => true,
            2 => false,
            _ => matches!(self.layout.layout.side, Side::Right | Side::Bottom),
        }
    }

    /// 指定对端是否处于「单机暂停」状态（同时兼容 `node_id` 与未握手前的 `addr:<addr>`）。
    pub fn is_peer_paused(&self, node_id: &str, config_addr: &str) -> bool {
        let nid = node_id.trim();
        if !nid.is_empty() && self.paused_peers.contains(nid) {
            return true;
        }
        let ca = config_addr.trim();
        !ca.is_empty() && self.paused_peers.contains(&format!("addr:{ca}"))
    }

    /// 获取与指定 `node_id` 的单机暂停版本号（缺省为 0）。
    pub fn peer_pause_rev(&self, node_id: &str) -> u64 {
        self.paused_peer_revs.get(node_id.trim()).copied().unwrap_or(0)
    }

    /// 设置指定对端的单机暂停状态与版本号。
    pub fn set_peer_paused(&mut self, node_id: &str, config_addr: &str, paused: bool, rev: u64) {
        let nid = node_id.trim();
        let ca = config_addr.trim();
        let addr_key = if ca.is_empty() { String::new() } else { format!("addr:{ca}") };
        if paused {
            if !nid.is_empty() {
                if !addr_key.is_empty() && nid != addr_key {
                    self.paused_peers.remove(&addr_key);
                }
                self.paused_peers.insert(nid.to_string());
                self.paused_peer_revs.insert(nid.to_string(), rev);
            } else if !addr_key.is_empty() {
                self.paused_peers.insert(addr_key.clone());
                self.paused_peer_revs.insert(addr_key, rev);
            }
        } else {
            if !nid.is_empty() {
                self.paused_peers.remove(nid);
                self.paused_peer_revs.insert(nid.to_string(), rev);
            }
            if !addr_key.is_empty() {
                self.paused_peers.remove(&addr_key);
            }
        }
    }

    /// 判断某对端是否因用户手动取消连接（点 `×`）而处于静音拦截名单中。
    /// 若该对端当前已显式存在于 `self.peers`（或 `self.peer`），视为用户已主动配置，不拦截。
    pub fn is_peer_blocked(&self, node_id: &str, peer_ip: Option<IpAddr>, default_port: u16) -> bool {
        let nid = crate::proto::sanitize_node_id(node_id);
        let explicitly_configured = self.peers.iter().any(|p| {
            (!nid.is_empty() && p.node_id == nid)
                || peer_ip.is_some_and(|ip| literal_addr_ip(&p.addr, default_port) == Some(ip))
        }) || peer_ip.is_some_and(|ip| literal_addr_ip(&self.peer, default_port) == Some(ip));
        if explicitly_configured {
            return false;
        }
        self.blocked_peers.iter().any(|bp| {
            if !nid.is_empty() && !bp.node_id.is_empty() {
                return bp.node_id == nid;
            }
            if bp.node_id.is_empty()
                && let Some(ip) = peer_ip
            {
                return literal_addr_ip(&bp.config_addr, default_port) == Some(ip)
                    || literal_addr_ip(&bp.addr, default_port) == Some(ip);
            }
            false
        })
    }

    /// 从静音名单中移除匹配的对端（用于「重连」或「手动添加 IP」时自动解封），返回第一条被移除的记录。
    pub fn unblock_peer(&mut self, id_or_node: &str, addr: &str, default_port: u16) -> Option<BlockedPeer> {
        let id_trim = id_or_node.trim();
        let clean_nid = crate::proto::sanitize_node_id(id_trim);
        let addr_trim = addr.trim();
        let target_ip = literal_addr_ip(addr_trim, default_port).or_else(|| {
            id_trim.strip_prefix("addr:").and_then(|s| literal_addr_ip(s, default_port))
        });
        let mut removed: Option<BlockedPeer> = None;
        self.blocked_peers.retain(|bp| {
            let match_id = !id_trim.is_empty()
                && (bp.effective_id() == id_trim || (!clean_nid.is_empty() && bp.node_id == clean_nid));
            let match_addr = !addr_trim.is_empty()
                && (bp.config_addr.eq_ignore_ascii_case(addr_trim) || bp.addr.eq_ignore_ascii_case(addr_trim));
            let match_ip = target_ip.is_some_and(|ip| {
                literal_addr_ip(&bp.config_addr, default_port) == Some(ip)
                    || literal_addr_ip(&bp.addr, default_port) == Some(ip)
            });
            if match_id || match_addr || match_ip {
                if removed.is_none() {
                    removed = Some(bp.clone());
                }
                false
            } else {
                true
            }
        });
        removed
    }
}

fn literal_addr_ip(raw: &str, default_port: u16) -> Option<IpAddr> {
    let p = raw.trim();
    if p.is_empty() {
        return None;
    }
    if let Ok(sa) = p.parse::<SocketAddr>() {
        return Some(sa.ip());
    }
    let bare = p.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(p);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Some(ip);
    }
    let _ = default_port;
    None
}

/// 两台的编号（Hello 里互报）：已定的不变；本机没定就取对方的另一个，都没定按排布（对方在右/下 = 本机 1）；
/// 两台撞号（比如一台重装过）由 id 小的那台保留，另一台改成另一个号。两台算出来的结果一致。
pub fn resolve_num(mine: u8, theirs: u8, side: Side, my_id: u64, peer_id: u64) -> u8 {
    let ok = |n: u8| n == 1 || n == 2;
    match (ok(mine), ok(theirs)) {
        (true, true) if mine == theirs => {
            if my_id < peer_id {
                mine
            } else {
                3 - mine
            }
        }
        (true, _) => mine,
        (false, true) => 3 - theirs,
        (false, false) => {
            if matches!(side, Side::Right | Side::Bottom) {
                1
            } else {
                2
            }
        }
    }
}

/// 声音分段（设置窗口、托盘共用）：0 关、1 = 1 号放、2 = 2 号放、3 两台。配置里仍存本机视角的 here/there。
pub fn audio_slot_mode(slot: usize, me_one: bool) -> AudioMode {
    match slot {
        1 => {
            if me_one {
                AudioMode::Here
            } else {
                AudioMode::There
            }
        }
        2 => {
            if me_one {
                AudioMode::There
            } else {
                AudioMode::Here
            }
        }
        3 => AudioMode::Both,
        _ => AudioMode::Off,
    }
}

pub fn audio_mode_slot(m: AudioMode, me_one: bool) -> usize {
    (0..4).find(|&k| audio_slot_mode(k, me_one) == m).unwrap_or(0)
}

impl Default for LayoutCfg {
    fn default() -> Self {
        Self { layout: Layout::default(), rev: 0 }
    }
}

impl Default for InputCfg {
    fn default() -> Self {
        Self { speed: 1.0, hotkey_vk: 0x91, kbd_follow: false }
    }
}

impl Default for ClipCfg {
    fn default() -> Self {
        Self { enabled: true, images: true, max_text_kb: 1024, max_image_mb: 32, notify: true, files: true }
    }
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("kmlink")
}

pub fn path() -> PathBuf {
    dir().join("config.toml")
}

/// 设置窗口用：对方桌面的显示器（主程序在收到对方 Hello 时写入）。
pub fn peer_desk_path() -> PathBuf {
    dir().join("peer.json")
}

/// 多机缓存：所有已连过对端的显示器、DPI、名字和最后地址（node_id -> CachedPeer）。
pub fn peers_cache_path() -> PathBuf {
    dir().join("peers.json")
}

pub fn load_peers_cache() -> BTreeMap<String, CachedPeer> {
    let Ok(s) = std::fs::read_to_string(peers_cache_path()) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&s).unwrap_or_default()
}

pub fn save_peer_cache_entry(node_id: &str, entry: CachedPeer) {
    if node_id.trim().is_empty() {
        return;
    }
    let _g = FileLock::acquire();
    let mut map = load_peers_cache();
    if map.get(node_id) == Some(&entry) {
        return;
    }
    map.insert(node_id.to_string(), entry);
    if let Ok(s) = serde_json::to_string_pretty(&map) {
        let _ = write_atomic(&peers_cache_path(), &s);
    }
}

pub fn remove_peer_cache_entry(node_id: &str) {
    if node_id.trim().is_empty() {
        return;
    }
    let _g = FileLock::acquire();
    let mut map = load_peers_cache();
    if map.remove(node_id).is_some()
        && let Ok(s) = serde_json::to_string_pretty(&map)
    {
        let _ = write_atomic(&peers_cache_path(), &s);
    }
}

/// 主程序的连接状态（设置窗口读）。
pub fn status_path() -> PathBuf {
    dir().join("status.json")
}

/// 设置窗口要给对方改名（主程序读了就删）。
pub fn rename_peer_path() -> PathBuf {
    dir().join("rename_peer.json")
}

/// 设置窗口让主程序做的更新动作（"check" / "update"）+ 时间，主程序每秒取走。
pub fn update_cmd_path() -> PathBuf {
    dir().join("update_cmd.json")
}

#[derive(Serialize, Deserialize)]
struct UpdateCmd {
    cmd: String,
    t: u64,
}

#[allow(dead_code)] // 设置窗口用
pub fn update_cmd_json(cmd: &str, t: u64) -> String {
    serde_json::to_string(&UpdateCmd { cmd: cmd.into(), t }).unwrap_or_default()
}

/// 主程序每秒调一次：有 update_cmd.json 就取走（删掉），没过期（RENAME_TTL_MS）返回命令。
pub fn take_update_cmd(now: u64) -> Option<String> {
    let p = update_cmd_path();
    let s = std::fs::read_to_string(&p).ok()?;
    let _ = std::fs::remove_file(&p);
    let c: UpdateCmd = serde_json::from_str(&s).ok()?;
    (now.abs_diff(c.t) <= RENAME_TTL_MS && matches!(c.cmd.as_str(), "check" | "update" | "pause" | "resume")).then_some(c.cmd)
}

impl Config {
    /// 读取配置；不存在就创建一个带新密钥与新 `node_id` 的默认配置。返回 (配置, 是否新建)。
    /// 文件存在但解析失败：备份为 config.bad-<时间>.toml，尽量保留其中的 key/peer/node_id，绝不悄悄换掉密钥。
    pub fn load_or_create() -> (Config, bool) {
        let _g = FileLock::acquire();
        let p = path();
        match std::fs::read_to_string(&p) {
            Ok(s) => match toml::from_str::<Config>(&s) {
                Ok(mut c) => {
                    let mut dirty = false;
                    if c.key_bytes().is_none() {
                        crate::log!("config.toml 里的 key 无效，已生成新密钥（所有电脑需重新配对）");
                        c.key = new_key_hex();
                        dirty = true;
                    }
                    if c.ensure_identity_and_migrate() {
                        dirty = true;
                    }
                    if dirty {
                        let _ = c.save_locked();
                    }
                    (c, false)
                }
                Err(e) => {
                    let name = format!("config.bad-{}.toml", now_ms());
                    let bak = dir().join(&name);
                    let _ = std::fs::copy(&p, &bak);
                    prune_bad(&name);
                    crate::log!("config.toml 解析失败（{e}），已备份到 {}", bak.display());
                    let mut c = Config::default();
                    c.key = salvage(&s, "key").filter(|k| parse_key(k).is_some()).unwrap_or_else(new_key_hex);
                    if let Some(nid) = salvage(&s, "node_id").map(|x| crate::proto::sanitize_node_id(&x)).filter(|x| !x.is_empty()) {
                        c.node_id = nid;
                    }
                    if let Some(peer) = salvage(&s, "peer") {
                        c.peer = peer;
                    }
                    c.ensure_identity_and_migrate();
                    let _ = c.save_locked();
                    (c, false)
                }
            },
            Err(_) => {
                let mut c = Config { key: new_key_hex(), node_id: new_node_id(), ..Default::default() };
                c.ensure_identity_and_migrate();
                let _ = c.save_locked();
                (c, true)
            }
        }
    }

    /// 补齐 `node_id`、迁移旧 `peer` 到 `peers`、去重并限制上限、初始化 `canvas.nodes[node_id]`。
    /// 返回是否修改了配置字段。
    pub fn ensure_identity_and_migrate(&mut self) -> bool {
        let mut changed = false;
        let clean_id = crate::proto::sanitize_node_id(&self.node_id);
        if clean_id.is_empty() {
            self.node_id = new_node_id();
            changed = true;
        } else if clean_id != self.node_id {
            self.node_id = clean_id;
            changed = true;
        }
        if self.migrate_peers() {
            changed = true;
        }
        if !self.canvas.nodes.contains_key(&self.node_id) {
            self.canvas.nodes.insert(self.node_id.clone(), NodePos::default());
            changed = true;
        }
        changed
    }

    /// 迁移旧 `peer` 到 `peers`、去重并保持 `peer == peers[0].addr`。
    pub fn migrate_peers(&mut self) -> bool {
        let before_peer = self.peer.clone();
        let before_peers = self.peers.clone();
        let legacy = self.peer.trim().to_string();
        if self.peers.is_empty() && !legacy.is_empty() {
            self.peers.push(PeerCfg { addr: legacy, node_id: String::new(), name: String::new() });
        }
        let mut dedup: Vec<PeerCfg> = Vec::with_capacity(self.peers.len());
        for mut p in std::mem::take(&mut self.peers) {
            p.addr = p.addr.trim().to_string();
            p.node_id = crate::proto::sanitize_node_id(&p.node_id);
            p.name = p.name.trim().to_string();
            if p.addr.is_empty() && p.node_id.is_empty() {
                continue;
            }
            if let Some(existing) = dedup.iter_mut().find(|e| {
                (!p.node_id.is_empty() && e.node_id == p.node_id)
                    || (!p.addr.is_empty() && e.addr.eq_ignore_ascii_case(&p.addr))
            }) {
                if existing.node_id.is_empty() {
                    existing.node_id = p.node_id;
                }
                if existing.name.is_empty() {
                    existing.name = p.name;
                }
                if existing.addr.is_empty() {
                    existing.addr = p.addr;
                }
                continue;
            }
            dedup.push(p);
            if dedup.len() >= crate::proto::MAX_PEERS {
                break;
            }
        }
        self.peers = dedup;
        self.peer = self.peers.first().map(|p| p.addr.clone()).unwrap_or_default();

        let before_blocked = self.blocked_peers.clone();
        let mut clean_blocked: Vec<BlockedPeer> = Vec::with_capacity(self.blocked_peers.len());
        for mut bp in std::mem::take(&mut self.blocked_peers) {
            bp.node_id = crate::proto::sanitize_node_id(&bp.node_id);
            bp.name = bp.name.trim().to_string();
            bp.config_addr = bp.config_addr.trim().to_string();
            bp.addr = bp.addr.trim().to_string();
            bp.source = bp.source.trim().to_string();
            if bp.node_id.is_empty() && bp.config_addr.is_empty() && bp.addr.is_empty() {
                continue;
            }
            let in_active_cfg = self.peers.iter().any(|p| {
                (!bp.node_id.is_empty() && p.node_id == bp.node_id)
                    || (!bp.config_addr.is_empty() && p.addr.eq_ignore_ascii_case(&bp.config_addr))
            });
            if in_active_cfg {
                continue;
            }
            if let Some(ex) = clean_blocked.iter_mut().find(|e| {
                (!bp.node_id.is_empty() && e.node_id == bp.node_id)
                    || (bp.node_id.is_empty()
                        && !bp.effective_id().is_empty()
                        && e.effective_id() == bp.effective_id())
            }) {
                if !bp.name.is_empty() {
                    ex.name = bp.name;
                }
                if !bp.config_addr.is_empty() {
                    ex.config_addr = bp.config_addr;
                }
                if !bp.addr.is_empty() {
                    ex.addr = bp.addr;
                }
                if !bp.source.is_empty() {
                    ex.source = bp.source;
                }
                ex.hidden = bp.hidden;
                continue;
            }
            clean_blocked.push(bp);
            if clean_blocked.len() >= 32 {
                break;
            }
        }
        self.blocked_peers = clean_blocked;

        self.peer != before_peer || self.peers != before_peers || self.blocked_peers != before_blocked
    }

    /// 只读不写；解析失败返回 None。
    pub fn load() -> Option<Config> {
        let s = std::fs::read_to_string(path()).ok()?;
        let mut c = toml::from_str::<Config>(&s).ok()?.fill_name();
        let legacy = c.peer.trim().to_string();
        if c.peers.is_empty() && !legacy.is_empty() {
            c.peers.push(PeerCfg { addr: legacy, node_id: String::new(), name: String::new() });
        }
        Some(c)
    }

    /// 没自定义名字（空的）：用 Windows 的计算机名。
    fn fill_name(mut self) -> Config {
        if self.name.trim().is_empty() {
            self.name = computer_name();
        }
        self
    }

    /// 整个保存（拿跨进程锁）。多数情况应该用 `update`，只改自己关心的字段。
    #[allow(dead_code)]
    pub fn save(&self) -> std::io::Result<()> {
        let _g = FileLock::acquire();
        self.save_locked()
    }

    /// 内容没变就不写（避免无谓的磁盘写入和设置窗口/主程序互相触发重新加载）。
    fn save_locked(&self) -> std::io::Result<()> {
        let s = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        if std::fs::read_to_string(path()).is_ok_and(|old| old == s) {
            return Ok(());
        }
        write_atomic(&path(), &s)
    }

    pub fn key_bytes(&self) -> Option<[u8; 32]> {
        parse_key(&self.key)
    }

    /// 对方的 socket 地址（未填端口时用本机端口）。
    #[allow(dead_code)]
    pub fn peer_addr(&self) -> Option<String> {
        let p = self.peer.trim();
        if p.is_empty() {
            return None;
        }
        Some(if p.contains(':') { p.to_string() } else { format!("{p}:{}", self.port) })
    }
}

/// 读-改-写配置（跨进程加锁）：从磁盘读最新的（读不到就用 `fallback`），交给 f 改，再保存。
/// 主程序、设置窗口都用它，只改自己负责的字段，避免互相覆盖。
pub fn update(fallback: &Config, f: impl FnOnce(&mut Config)) -> std::io::Result<Config> {
    let _g = FileLock::acquire();
    let mut c = Config::load().unwrap_or_else(|| fallback.clone());
    let old_peer = c.peer.clone();
    let old_peers = c.peers.clone();
    f(&mut c);
    if c.peer != old_peer && c.peers == old_peers {
        let p = c.peer.trim().to_string();
        if p.is_empty() {
            if !c.peers.is_empty() {
                c.peers.remove(0);
            }
        } else if let Some(first) = c.peers.first_mut() {
            first.addr = p;
            first.node_id.clear();
        } else {
            c.peers.push(PeerCfg { addr: p, node_id: String::new(), name: String::new() });
        }
    }
    if c.peers != old_peers || c.peer != old_peer {
        c.migrate_peers();
    }
    c.save_locked()?;
    Ok(c)
}

/// 原子写：先写同目录的临时文件（<文件名>.<pid>.<序号>.tmp）再改名，读的一方不会读到写了一半的。
fn write_atomic(p: &std::path::Path, s: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir())?;
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("kmlink");
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = p.with_file_name(format!("{name}.{}.{n}.tmp", std::process::id()));
    std::fs::write(&tmp, s)?;
    let r = std::fs::rename(&tmp, p);
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// 排布版本号：只在排布真的变了时调用。取 max(当前时间, 旧值 + 1)，两台时钟不准也不会倒退（Lamport）。
pub fn next_rev(old: u64) -> u64 {
    now_ms().max(old.saturating_add(1))
}

/// 跨进程的配置文件锁（命名互斥量 Local\\kmlink-config）。
struct FileLock(windows::Win32::Foundation::HANDLE);

impl FileLock {
    fn acquire() -> FileLock {
        use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
        unsafe {
            match CreateMutexW(None, false, windows::core::w!("Local\\kmlink-config")) {
                Ok(h) => {
                    let _ = WaitForSingleObject(h, 3000);
                    FileLock(h)
                }
                Err(_) => FileLock(windows::Win32::Foundation::HANDLE::default()),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::ReleaseMutex;
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// 从解析不了的 toml 里尽量捞出 `name = "value"`。
fn salvage(s: &str, name: &str) -> Option<String> {
    s.lines().find_map(|l| {
        let l = l.trim();
        let rest = l.strip_prefix(name)?.trim_start().strip_prefix('=')?.trim();
        let v = rest.strip_prefix('"')?;
        Some(v[..v.find('"')?].to_string())
    })
}

pub fn parse_key(s: &str) -> Option<[u8; 32]> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub fn new_key_hex() -> String {
    let mut k = [0u8; 32];
    getrandom::fill(&mut k).expect("getrandom");
    k.iter().map(|b| format!("{b:02x}")).collect()
}

/// 内容没变就不写（net 那边另有每秒至多一次的限频）。dpis 和 desk.monitors 一一对应（可以更短 = 后面的不知道）。
pub fn save_peer_desk(name: &str, desk: &Desk, dpis: &[u32]) {
    let s = peer_desk_json(name, desk, dpis);
    let p = peer_desk_path();
    if std::fs::read_to_string(&p).is_ok_and(|old| old == s) {
        return;
    }
    let _ = std::fs::create_dir_all(dir());
    let _ = std::fs::write(p, s);
}

/// 解析失败的备份里有密钥：只留最新的一个（keep），其余 config.bad-*.toml 删掉。
fn prune_bad(keep: &str) {
    let Ok(rd) = std::fs::read_dir(dir()) else { return };
    for e in rd.flatten() {
        let n = e.file_name();
        let Some(n) = n.to_str() else { continue };
        if is_bad_backup(n) && n != keep {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn is_bad_backup(n: &str) -> bool {
    n.starts_with("config.bad-") && n.ends_with(".toml")
}

#[allow(dead_code)] // 设置窗口用
pub fn load_peer_desk() -> Option<(String, Desk)> {
    load_peer_desk_dpis().map(|(name, desk, _)| (name, desk))
}

/// 对方名字、显示器、每块的有效 DPI（96 = 100%）。dpis 可能比显示器少（旧版本对方）：缺的当不知道。
#[allow(dead_code)] // 设置窗口用
pub fn load_peer_desk_dpis() -> Option<(String, Desk, Vec<u32>)> {
    parse_peer_desk(&std::fs::read_to_string(peer_desk_path()).ok()?)
}

fn peer_desk_json(name: &str, desk: &Desk, dpis: &[u32]) -> String {
    serde_json::json!({ "name": name, "monitors": desk.monitors, "dpis": dpis }).to_string()
}

fn parse_peer_desk(s: &str) -> Option<(String, Desk, Vec<u32>)> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let name = v.get("name")?.as_str()?.to_string();
    let monitors: Vec<crate::geom::Rect> = serde_json::from_value(v.get("monitors")?.clone()).ok()?;
    let mut dpis: Vec<u32> = v.get("dpis").and_then(|d| serde_json::from_value(d.clone()).ok()).unwrap_or_default();
    dpis.truncate(monitors.len());
    Some((name, Desk::new(monitors), dpis))
}

// ---------- 名字、status.json、rename_peer.json ----------

/// 名字最多这么多个字符。
pub const NAME_MAX: usize = 16;
/// rename_peer.json 的有效期（毫秒）：更旧的（比如当时主程序没在运行）不发。
pub const RENAME_TTL_MS: u64 = 10_000;

/// Windows 的计算机名（没自定义名字时用它）。
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").ok().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "PC".into())
}

/// 清理名字：去掉首尾空白，截到 NAME_MAX 个字符；空的返回 None。
pub fn clean_name(s: &str) -> Option<String> {
    let s: String = s.trim().chars().take(NAME_MAX).collect();
    let s = s.trim_end();
    (!s.is_empty()).then(|| s.to_string())
}

/// status.json 的内容。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusFile {
    pub pid: u32,
    pub connected: bool,
    pub peer_name: String,
    pub peer_addr: String,
    pub paused: bool,
    /// 写入时间（毫秒）。
    pub t: u64,
    /// 本机程序版本、对方程序版本（没连上为空）、对方支持一键更新
    pub app: String,
    pub peer_app: String,
    pub peer_upd: bool,
    /// 检查更新的状态（update::State 的简写：""/checking/latest/avail/down/restart/fail/done）+ 版本、进度、原因
    pub upd: String,
    pub upd_ver: String,
    pub upd_pct: u8,
    pub upd_err: String,
}

/// 原子写 status.json。
pub fn save_status(st: &StatusFile) -> std::io::Result<()> {
    let s = serde_json::to_string(st).map_err(std::io::Error::other)?;
    write_atomic(&status_path(), &s)
}

#[allow(dead_code)] // 设置窗口用
pub fn load_status() -> Option<StatusFile> {
    serde_json::from_str(&std::fs::read_to_string(status_path()).ok()?).ok()
}

#[derive(Serialize, Deserialize)]
struct RenamePeer {
    name: String,
    t: u64,
}

/// rename_peer.json 的内容（设置窗口写）。
#[allow(dead_code)] // 设置窗口用
pub fn rename_peer_json(name: &str, t: u64) -> String {
    serde_json::to_string(&RenamePeer { name: name.to_string(), t }).unwrap_or_default()
}

/// 解析 rename_peer.json：名字清理后有效、t 和 now 相差不超过 RENAME_TTL_MS 才返回。
pub fn parse_rename_peer(s: &str, now: u64) -> Option<String> {
    let r: RenamePeer = serde_json::from_str(s).ok()?;
    if now.abs_diff(r.t) > RENAME_TTL_MS {
        return None;
    }
    clean_name(&r.name)
}

/// 主程序每秒调一次：有 rename_peer.json 就读出来并删掉。没有文件返回 None；有但无效/过期返回 Some(None)。
/// 解析不了且是 2 秒内写的：可能还没写完，留到下一秒再看。
pub fn take_rename_peer(now: u64) -> Option<Option<String>> {
    let p = rename_peer_path();
    let s = std::fs::read_to_string(&p).ok()?;
    if serde_json::from_str::<RenamePeer>(&s).is_err() {
        let fresh = std::fs::metadata(&p).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d.as_secs() < 2));
        if fresh {
            return None;
        }
    }
    let _ = std::fs::remove_file(&p);
    Some(parse_rename_peer(&s, now))
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_name_falls_back_to_computer_name() {
        let c: Config = toml::from_str("name = \"  \"").unwrap();
        assert_eq!(c.fill_name().name, computer_name());
        let c: Config = toml::from_str("name = \"工位电脑\"").unwrap();
        assert_eq!(c.fill_name().name, "工位电脑");
        // 没写名字：默认就是计算机名
        let c: Config = toml::from_str("port = 1").unwrap();
        assert_eq!(c.name, computer_name());
        assert!(!computer_name().trim().is_empty());
    }

    #[test]
    fn roundtrip_toml() {
        let c = Config { key: new_key_hex(), peer: "10.0.0.2".into(), ..Default::default() };
        let s = toml::to_string_pretty(&c).unwrap();
        let d: Config = toml::from_str(&s).unwrap();
        assert_eq!(d.key, c.key);
        assert_eq!(d.layout.layout, c.layout.layout);
        assert_eq!(d.peer_addr().unwrap(), "10.0.0.2:47900");
        assert!(parse_key(&d.key).is_some());
        // 缺字段时用默认值
        let e: Config = toml::from_str("peer = \"1.2.3.4:5\"").unwrap();
        assert_eq!(e.port, DEFAULT_PORT);
        assert_eq!(e.peer_addr().unwrap(), "1.2.3.4:5");
    }

    #[test]
    fn parse_key_rejects_non_ascii() {
        let mut k = "a".repeat(62);
        k.push('中'); // 3 字节，总长 65 —— 不能 panic
        assert!(parse_key(&k).is_none());
        assert!(parse_key(&"g".repeat(64)).is_none());
        assert!(parse_key(&"Ab".repeat(32)).is_some());
    }

    #[test]
    fn salvage_and_rev() {
        let broken = "key = \"abcd\"
peer = \"10.0.0.1\"
[layout
";
        assert_eq!(salvage(broken, "key").as_deref(), Some("abcd"));
        assert_eq!(salvage(broken, "peer").as_deref(), Some("10.0.0.1"));
        assert_eq!(salvage(broken, "port"), None);
        let far_future = now_ms() + 10_000_000;
        assert_eq!(next_rev(far_future), far_future + 1);
        assert!(next_rev(0) >= now_ms() - 1000);
        assert!(is_bad_backup("config.bad-123.toml"));
        assert!(!is_bad_backup("config.toml"));
        assert!(!is_bad_backup("config.bad-1.toml.tmp"));
    }

    #[test]
    fn peer_desk_json_dpis() {
        use crate::geom::Rect;
        let d = Desk::new(vec![Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 4480, 1440)]);
        let s = peer_desk_json("书房", &d, &[96, 144]);
        assert_eq!(parse_peer_desk(&s), Some(("书房".into(), d.clone(), vec![96, 144])));
        // 旧格式（没有 dpis）
        let old = serde_json::json!({ "name": "A", "monitors": d.monitors }).to_string();
        assert_eq!(parse_peer_desk(&old), Some(("A".into(), d.clone(), vec![])));
        // dpis 不完整 / 多余 / 类型不对
        assert_eq!(parse_peer_desk(&peer_desk_json("A", &d, &[120])).unwrap().2, vec![120]);
        assert_eq!(parse_peer_desk(&peer_desk_json("A", &d, &[96, 96, 96])).unwrap().2, vec![96, 96]);
        let bad = serde_json::json!({ "name": "A", "monitors": d.monitors, "dpis": "x" }).to_string();
        assert_eq!(parse_peer_desk(&bad).unwrap().2, Vec::<u32>::new());
        assert!(parse_peer_desk("{}").is_none());
    }

    #[test]
    fn names_status_rename() {
        assert_eq!(clean_name("  书房电脑 ").as_deref(), Some("书房电脑"));
        assert_eq!(clean_name(" \t "), None);
        assert_eq!(clean_name(&"中".repeat(20)).unwrap().chars().count(), NAME_MAX);
        // 截断后末尾的空白也去掉
        assert_eq!(clean_name(&format!("{} x", "a".repeat(15))), Some("a".repeat(15)));

        let st = StatusFile {
            pid: 42,
            connected: true,
            peer_name: "客厅".into(),
            peer_addr: "10.0.0.2:47900".into(),
            paused: false,
            t: 7,
            ..Default::default()
        };
        let s = serde_json::to_string(&st).unwrap();
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        for k in ["pid", "connected", "peer_name", "peer_addr", "paused", "t"] {
            assert!(v.get(k).is_some(), "{k}");
        }
        assert_eq!(serde_json::from_str::<StatusFile>(&s).unwrap(), st);

        let now = 1_000_000;
        assert_eq!(parse_rename_peer(&rename_peer_json(" 客厅 ", now - 500), now).as_deref(), Some("客厅"));
        assert_eq!(parse_rename_peer(&rename_peer_json("客厅", now - RENAME_TTL_MS - 1), now), None); // 过期
        assert_eq!(parse_rename_peer(&rename_peer_json("客厅", now + RENAME_TTL_MS + 1), now), None); // 时间离谱
        assert_eq!(parse_rename_peer(&rename_peer_json("  ", now), now), None);
        assert_eq!(parse_rename_peer(r#"{"name":"a"}"#, now), None);
        assert_eq!(parse_rename_peer("garbage", now), None);
    }

    #[test]
    fn peer_pause_and_blocked_peers_roundtrip_and_unblock() {
        let mut c = Config {
            key: new_key_hex(),
            node_id: "a53019fcbba47b47".into(),
            ..Default::default()
        };
        c.set_peer_paused("11f2794bfa6d6b8b", "10.200.96.115", true, 12345);
        assert!(c.is_peer_paused("11f2794bfa6d6b8b", ""));
        assert_eq!(c.peer_pause_rev("11f2794bfa6d6b8b"), 12345);

        c.blocked_peers.push(BlockedPeer {
            node_id: "11f2794bfa6d6b8b".into(),
            name: "书房主机".into(),
            config_addr: String::new(),
            addr: "10.200.96.115:47900".into(),
            source: "inbound".into(),
            hidden: false,
        });
        assert!(c.is_peer_blocked("11f2794bfa6d6b8b", Some("10.200.96.115".parse().unwrap()), DEFAULT_PORT));
        assert!(!c.is_peer_blocked("53e8c9ddaed5a311", Some("10.4.103.65".parse().unwrap()), DEFAULT_PORT));

        // TOML 往返保持单机暂停与静音拦截记录不丢失
        let toml_str = toml::to_string_pretty(&c).unwrap();
        let mut d: Config = toml::from_str(&toml_str).unwrap();
        d.ensure_identity_and_migrate();
        assert!(d.is_peer_paused("11f2794bfa6d6b8b", ""));
        assert_eq!(d.peer_pause_rev("11f2794bfa6d6b8b"), 12345);
        assert!(d.is_peer_blocked("11f2794bfa6d6b8b", None, DEFAULT_PORT));

        // 若用户在 peers 显式添加了该设备，不拦截
        let mut with_explicit = d.clone();
        with_explicit.peers.push(PeerCfg {
            addr: "10.200.96.115".into(),
            node_id: "11f2794bfa6d6b8b".into(),
            name: "书房主机".into(),
        });
        assert!(!with_explicit.is_peer_blocked("11f2794bfa6d6b8b", None, DEFAULT_PORT));

        // 调用 unblock_peer 后解除拦截
        let removed = d.unblock_peer("11f2794bfa6d6b8b", "", DEFAULT_PORT);
        assert!(removed.is_some());
        assert!(!d.is_peer_blocked("11f2794bfa6d6b8b", None, DEFAULT_PORT));

        // 恢复共享时保留最新 rev 以支持 LWW
        d.set_peer_paused("11f2794bfa6d6b8b", "", false, 12346);
        assert!(!d.is_peer_paused("11f2794bfa6d6b8b", ""));
        assert_eq!(d.peer_pause_rev("11f2794bfa6d6b8b"), 12346);
    }

    #[test]
    fn split_monitors_by_hidden_enforces_at_least_one_active() {
        let m4k = Rect::new(-546, -2160, 3294, 0);
        let mlap = Rect::new(0, 0, 2560, 1600);
        let all = [m4k, mlap];
        let dpis = [144, 192];

        // 屏蔽 4K 副屏：只剩笔记本活跃屏
        let mut hidden = BTreeSet::new();
        hidden.insert(monitor_key(m4k));
        let (act, act_d, hid, hid_d) = split_monitors_by_hidden(&all, &dpis, &hidden);
        assert_eq!(act.monitors, vec![mlap]);
        assert_eq!(act_d, vec![192]);
        assert_eq!(hid, vec![m4k]);
        assert_eq!(hid_d, vec![144]);

        // 屏蔽主屏（笔记本）：允许，仅剩 4K 屏活跃
        hidden.clear();
        hidden.insert(monitor_key(mlap));
        let (act2, act_d2, hid2, hid_d2) = split_monitors_by_hidden(&all, &dpis, &hidden);
        assert_eq!(act2.monitors, vec![m4k]);
        assert_eq!(act_d2, vec![144]);
        assert_eq!(hid2, vec![mlap]);
        assert_eq!(hid_d2, vec![192]);

        // 若两块全命中屏蔽集：保底自动全部按活跃处理，绝不返回空桌面
        hidden.insert(monitor_key(m4k));
        let (act3, act_d3, hid3, hid_d3) = split_monitors_by_hidden(&all, &dpis, &hidden);
        assert_eq!(act3.monitors, vec![m4k, mlap]);
        assert_eq!(act_d3, vec![144, 192]);
        assert!(hid3.is_empty() && hid_d3.is_empty());

        // 单屏时即使命中也保底活跃
        let (act4, _, hid4, _) = split_monitors_by_hidden(&[mlap], &[192], &hidden);
        assert_eq!(act4.monitors, vec![mlap]);
        assert!(hid4.is_empty());
    }
}
