//! 两台电脑之间的消息。
//!
//! 可靠通道（TCP，加密分帧）：
//!   帧 = [u32 LE 密文长度][ChaCha20-Poly1305 密文]，明文第一个字节是类型：
//!     0 = JSON 编码的 `Msg`
//!     1 = 剪贴板压缩流分片：[u32 LE id][u32 LE 偏移（压缩数据里的）][数据]
//!     2 = 剪贴板压缩流结束：[u32 LE id][u32 LE 压缩数据总长]
//!     3 = 剪贴板压缩流作废（发送方中途放弃）：[u32 LE id]
//!
//! 剪贴板图片 / 大段文字是流式的：`Msg::ClipStart{id, format, raw_len}` → 若干分片 → 结束帧。
//! 压缩格式是 raw deflate（level 1）；发送方边压缩边发（`Deflater`），接收方收到开始就按 raw_len 分配好最终缓冲，
//! 每片直接解压进去（`Inflater`）。接收方见到新 id 丢弃旧的。
//!
//! 低延迟通道（UDP，加密）：只发鼠标“绝对位置”，丢了不要紧，下一包带着最新位置。
//!   明文 `UdpMsg::encode` 见下。
//!
//! 鼠标移动用对方坐标的绝对位置（控制端维护虚拟光标），按键/点击带上当时的位置，所以：
//!   - UDP 丢包、乱序不会让光标漂移（只取 seq 最大的那包）；
//!   - 点击总落在正确的位置（先把光标放到点击坐标再按下）。

use crate::geom::{NodePos, Rect, Side};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PROTO_VERSION: u32 = 2;
/// Hello.caps：支持键盘跟随（Active / KbdEnter / KbdLeave）。
pub const CAP_KBD: u32 = 1;
/// Hello.caps：支持声音（Audio / AudioAck 消息，UDP 声音包）。
pub const CAP_AUDIO: u32 = 2;
/// Hello.caps：支持一键更新（Update 消息）。
pub const CAP_UPDATE: u32 = 4;
/// Hello.caps：鼠标、键盘各自开关、两台同步（Share 消息）。
pub const CAP_SHARE: u32 = 8;
/// Hello.caps：复制粘贴文件（ClipFiles / FileDial 消息，KMLF 文件连接）。
pub const CAP_FILES: u32 = 16;
/// Hello.caps：支持多机互联（Peers / Canvas / AudioRoute，node_id）。
pub const CAP_MULTI: u32 = 32;
/// Hello.caps：支持单台对端指定暂停双向同步（PeerPause）。
pub const CAP_PEER_PAUSE: u32 = 64;
/// Hello.caps：支持单块显示器屏蔽 / 恢复（Hello.hidden_monitors + SetMonitorHidden）。
pub const CAP_MONITOR_SHIELD: u32 = 128;
/// Hello.caps：支持上报每块显示器系统旋转方向（Hello.orientations / hidden_orientations）。
pub const CAP_DISPLAY_ORIENT: u32 = 256;
/// Hello.caps：支持远程设置显示器系统旋转方向（SetMonitorOrientation / ConfirmMonitorOrientation，Windows 支持）。
pub const CAP_DISPLAY_ROTATE: u32 = 512;
/// Hello.caps：支持双屏互动式位置校准覆盖层（Calibrate）。
pub const CAP_CALIBRATE: u32 = 1024;
/// 本机支持的能力。
pub const CAPS: u32 = CAP_KBD
    | CAP_AUDIO
    | CAP_UPDATE
    | CAP_SHARE
    | CAP_FILES
    | CAP_MULTI
    | CAP_PEER_PAUSE
    | CAP_MONITOR_SHIELD
    | CAP_DISPLAY_ORIENT
    | CAP_DISPLAY_ROTATE
    | CAP_CALIBRATE;
/// 同时活跃的对端上限（共 9 台电脑）。
pub const MAX_PEERS: usize = 8;
/// TCP 握手魔数（KML2：握手带 X25519 临时公钥）。
pub const MAGIC: &[u8; 4] = b"KML2";
/// 旧版魔数：收到它说明对方版本太旧。
pub const MAGIC_V1: &[u8; 4] = b"KML1";
/// 文件连接的握手魔数（同一把密钥、密钥域分开；不顶主会话）。
pub const FILE_MAGIC: &[u8; 4] = b"KMLF";
/// 我们自己注入的输入事件带这个 dwExtraInfo，钩子据此忽略。
pub const INJECT_MARK: usize = 0x4B4D_4C4E;

pub const FRAME_MSG: u8 = 0;
pub const FRAME_CHUNK: u8 = 1;
pub const FRAME_END: u8 = 2;
pub const FRAME_ABORT: u8 = 3;
/// 剪贴板分片大小上限（明文数据部分）。小一点：按键等消息最多排在一个分片后面。
pub const CHUNK: usize = 16 * 1024;
/// 对方显示器：最多这么多块，坐标绝对值不超过这个数。
pub const MAX_MONITORS: usize = 16;
pub const MAX_COORD: i32 = 1 << 20;
/// 对方名字最多这么多个字符。
pub const MAX_NAME: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Button {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerGossip {
    pub node_id: String,
    pub name: String,
    pub addrs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Msg {
    /// 连接建立后双方各发一次；显示器变化时重发。
    /// id：本进程启动时随机生成（`instance_id()`），用来发现“连到了自己”。
    /// dpis：每块显示器的有效 DPI（96 = 100%，和 monitors 一一对应）；旧版本不带（空 = 不知道）。
    Hello {
        ver: u32,
        name: String,
        monitors: Vec<Rect>,
        udp_port: u16,
        #[serde(default)]
        id: u64,
        #[serde(default)]
        dpis: Vec<u32>,
        /// 能力位（CAP_*）；旧版本不带 = 0。
        #[serde(default)]
        caps: u32,
        /// 本机编号（config num：1 / 2，0 = 还没定）；旧版本不带 = 0。
        #[serde(default)]
        num: u8,
        /// 程序版本（Cargo 版本号，如 "0.1.1"）；旧版本不带 = 空。
        #[serde(default)]
        app: String,
        /// 持久节点 ID（16 位小写十六进制）；旧版本不带 = 空。
        #[serde(default)]
        node_id: String,
        /// 本机监听 TCP 端口；旧版本不带 = 0。
        #[serde(default)]
        listen_port: u16,
        /// 本机局域网 IP 列表（供多机发现与自动组网）；旧版本不带 = 空。
        #[serde(default)]
        lan_ips: Vec<String>,
        /// 本机已屏蔽（隐藏）的显示器列表（仅用于对端在空间页展示并支持一键恢复，不参与跨屏边缘）；旧版本不带 = 空。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hidden_monitors: Vec<Rect>,
        /// 与 `hidden_monitors` 一一对应的有效 DPI；旧版本不带 = 空。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hidden_dpis: Vec<u32>,
        /// 与 `monitors` 一一对应的系统屏幕方向（0 / 90 / 180 / 270 度）；旧版本不带 = 空（按 0 处理）。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        orientations: Vec<u16>,
        /// 与 `hidden_monitors` 一一对应的系统屏幕方向（0 / 90 / 180 / 270 度）；旧版本不带 = 空。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hidden_orientations: Vec<u16>,
    },
    /// 排布（从发送方的角度）。接收方若 rev 更新，则镜像后保存。
    Layout { side: Side, offset: i32, scale: f64, rev: u64 },
    /// 控制端接管：把光标放到 (x, y)（接收方坐标）。epoch 每次接管 +1。
    /// prev：从只转发键盘直接转成驱动时 = 那一轮的轮次（接收方正处在那一轮就把按着的键原样接过来，不先抬起，
    /// 组合键不拆开）；0 = 没有。旧版本不带。
    Enter {
        epoch: u32,
        x: i32,
        y: i32,
        #[serde(default)]
        prev: u32,
    },
    /// 控制端放手：接收方松开所有按着的键和按钮。
    Leave { epoch: u32 },
    Button { epoch: u32, x: i32, y: i32, button: Button, down: bool },
    /// delta：一格 = 120；horizontal = 横向滚动。
    Wheel { epoch: u32, x: i32, y: i32, delta: i32, horizontal: bool },
    /// 扫描码 + 扩展键标志；scan 为 0 时用 vk。
    Key { epoch: u32, scan: u16, ext: bool, vk: u16, down: bool },
    /// 被控端本地有人动了鼠标/键盘（或被控端处于暂停）：请控制端放手。
    /// epoch = 被控端当前（或刚拒绝的）接管轮次；控制端只认当前这一轮的 Yield（0 = 不确定，总是接受）。
    Yield {
        #[serde(default)]
        epoch: u32,
    },
    /// UDP 不可用（绑定失败/还没学到对方地址）时，鼠标位置改走可靠通道。语义同 UdpMsg::Move。
    Move { epoch: u32, seq: u32, x: i32, y: i32 },
    ClipText { text: String },
    /// 本机剪贴板变成了不同步的内容（敏感/超限/暂停期间复制的等）：两边不再一致，对方清掉“已同步”记录，
    /// 之后对方再复制和之前同样的内容也会照常发过来。只在“已同步 → 不一致”时发一次，收到不回发，不会来回。
    ClipForget,
    /// 剪贴板压缩流开始：之后是这个 id 的 FRAME_CHUNK（raw deflate），以 FRAME_END 结束（或 FRAME_ABORT 作废）。
    /// format = CF_DIB(8) / CF_DIBV5(17) 图片，或 CF_UNICODETEXT(13) 大段文字（UTF-16 LE，不带结尾 0）；
    /// raw_len = 解压后的长度（接收方据此一次分配好）。
    ClipStart { id: u32, format: u32, raw_len: u32 },
    /// 本机复制的内容没同步（太大 / 敏感）：对方也弹“未同步”提示。kind：0 文字、1 图片、2 敏感；
    /// detail = 第二行（原因，≤ 24 字）。旧版本收到会当成无法解析的帧忽略。
    ClipNote { kind: u8, detail: String },
    Ping { t: u64 },
    Pong { t: u64 },
    /// 本机物理鼠标真的在用（键盘跟随）。epoch = 本机正被对方接管的轮次（对方据此回到它本机），没被接管为 0。
    /// 只发给 caps 带 CAP_KBD 的对方。
    Active {
        #[serde(default)]
        epoch: u32,
    },
    /// 只转发键盘开始：之后这一轮的 Key 带这个 epoch。接收方不移动光标、不进入被控状态。
    /// prev：从驱动直接转成只转发键盘时 = 那一轮驱动的轮次（同 Enter.prev，按着的键原样接过来）；0 = 没有。
    KbdEnter {
        epoch: u32,
        #[serde(default)]
        prev: u32,
    },
    /// 只转发键盘结束：接收方抬起这一轮按着的键。
    KbdLeave { epoch: u32 },
    /// 声音模式（发送方视角，"off"/"here"/"there"/"both"）+ 修改时间：较新的覆盖较旧的（接收方换成自己视角）。
    /// 只发给 caps 带 CAP_AUDIO 的对方。
    Audio { mode: String, rev: u64 },
    /// 鼠标、键盘各自开关（两台一样，不用换视角）+ 修改时间：较新的覆盖较旧的。握手时和排布一起发（旧版本收到会
    /// 当成无法解析的帧忽略），之后变了再发。
    Share { mouse: bool, kbd: bool, rev: u64 },
    /// 本机正在放对方的声音（每秒一次）：对方据此才把自己静音（“对方听”），收不到就恢复。
    AudioAck { playing: bool },
    /// 设置窗口里给对方改名：接收方把它写进自己 config.toml 的 name（重新加载后重发 Hello）。
    /// 旧版本收到会当成无法解析的帧忽略。
    Rename { name: String },
    /// 本机刚弹了“键盘 <本机名>”（用户在本机干活了）：对方收起它正显示的“键盘”提示——两台同时只留一颗。
    /// 旧版本收到会当成无法解析的帧忽略。
    KbdTip,
    /// 一键更新两台：发送方要更新到这个版本了，接收方也自己去 GitHub 查、校验后更新。
    /// 只发给 caps 带 CAP_UPDATE 的对方。
    Update {
        version: String,
    },
    /// 本机刚弹了“新版 x.y.z”：对方别再为同一版本弹。只发给 caps 带 CAP_UPDATE 的对方。
    UpdTip {
        version: String,
    },
    /// 本机复制了文件：只发摘要（≤ 4 KiB），完整清单在文件连接上按需拉。只发给 caps 带 CAP_FILES 的对方。
    /// mid = 清单 id（32 位 hex）；count = 总项数（含文件夹）；bytes = 总字节；tops = 第一层项数；
    /// dirs = 第一层里文件夹的个数；top = 第一层只有一项时它的名字（提示里显示）；digest = 回声摘要。
    ClipFiles { mid: String, count: u32, bytes: u64, tops: u32, dirs: u32, top: String, digest: u64 },
    /// 请对方拨文件连接（本机是主会话的服务端，要用文件连接时发）。
    FileDial,
    /// 多机发现（Gossip）：发给带 CAP_MULTI 的对端，同步已知其他节点地址以自动组网。
    Peers { peers: Vec<PeerGossip> },
    /// 多机 2D 画布排布（LWW 同步）：只发给带 CAP_MULTI 的对端。
    Canvas { rev: u64, nodes: BTreeMap<String, NodePos> },
    /// 多机声音路由目标（"off" | "all" | "<node_id>"，LWW 同步）：只发给带 CAP_MULTI 的对端。
    AudioRoute { target: String, rev: u64 },
    /// 单台对端指定暂停双向同步（仅作用于本条会话两端，不影响网格内其余电脑）：只发给带 CAP_PEER_PAUSE 的对端。
    PeerPause { paused: bool, rev: u64 },
    /// 远程请求对方屏蔽或恢复某块显示器（按几何键 `"l,t,r,b"`；`restore_all = true` 时一键恢复该机全部屏蔽屏）。
    /// 只发给带 CAP_MONITOR_SHIELD 的对端；对方校验保底保留 ≥1 块活跃屏后更新配置并重发 Hello。
    SetMonitorHidden {
        #[serde(default)]
        key: String,
        #[serde(default)]
        hidden: bool,
        #[serde(default)]
        restore_all: bool,
    },
    /// 远程请求对方将某块显示器旋转至目标角度（0/90/180/270），并开启本地安全自动还原定时器（默认 15s）。
    /// 只发给带 CAP_DISPLAY_ROTATE 的对端（Windows）。
    SetMonitorOrientation {
        #[serde(default)]
        key: String,
        #[serde(default)]
        orientation: u16,
        /// 多少毫秒内未收到 ConfirmMonitorOrientation(keep=true) 则自动还原；0 按 15000ms 处理。
        #[serde(default)]
        revert_after_ms: u32,
    },
    /// 确认或立即还原最近一次待确认的屏幕旋转。只发给带 CAP_DISPLAY_ROTATE 的对端。
    ConfirmMonitorOrientation {
        #[serde(default)]
        keep: bool,
    },
    /// 跨屏位置校准会话同步（只发给带 CAP_CALIBRATE 的目标对端）。
    /// action: "start" | "update" | "apply" | "cancel"
    Calibrate {
        #[serde(default)]
        session_id: u64,
        #[serde(default)]
        action: String,
        /// "horizontal" | "vertical"
        #[serde(default)]
        axis: String,
        /// false = 单线快速对齐, true = 双线精校
        #[serde(default)]
        dual: bool,
        /// 目标对端相对主控方的方位："left" | "right" | "top" | "bottom"
        #[serde(default)]
        side: String,
        /// 对端标尺线 A 坐标（horizontal 为 Y，vertical 为 X；对端物理像素）
        #[serde(default)]
        peer_a: i32,
        /// 对端标尺线 B 坐标（dual=true 时有效）
        #[serde(default)]
        peer_b: i32,
        /// 对端用户是否已手动点击/拖动对齐
        #[serde(default)]
        peer_touched: bool,
        /// 当前活跃线：0 = A, 1 = B
        #[serde(default)]
        active_line: u8,
    },
    /// 远程请求对方启动它自己多块显示器之间的「同机多屏位置校准」（只发给带 CAP_CALIBRATE 且有 ≥2 块屏的对端）。
    CalibrateLocal {
        #[serde(default)]
        axis: String,
    },
}

/// UDP 明文。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UdpMsg {
    /// 双方每秒互发，用来打通/学习对方 UDP 地址。
    Hi,
    /// 被控端把光标放到 (x, y)。同一 epoch 内只接受 seq 更大的。
    /// t = 主控端单调时钟（微秒，回绕；0 = 没有，旧版本发的 17 字节包），被控端据此平滑播放（smooth.rs）。
    Move { epoch: u32, seq: u32, x: i32, y: i32, t: u32 },
}

impl UdpMsg {
    pub fn encode(&self) -> Vec<u8> {
        match *self {
            UdpMsg::Hi => vec![0],
            UdpMsg::Move { epoch, seq, x, y, t } => {
                let mut v = Vec::with_capacity(21);
                v.push(1);
                v.extend_from_slice(&epoch.to_le_bytes());
                v.extend_from_slice(&seq.to_le_bytes());
                v.extend_from_slice(&x.to_le_bytes());
                v.extend_from_slice(&y.to_le_bytes());
                v.extend_from_slice(&t.to_le_bytes());
                v
            }
        }
    }

    pub fn decode(b: &[u8]) -> Option<UdpMsg> {
        match *b.first()? {
            0 => Some(UdpMsg::Hi),
            1 if b.len() >= 17 => {
                let u = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
                let t = if b.len() >= 21 { u(17) } else { 0 };
                Some(UdpMsg::Move { epoch: u(1), seq: u(5), x: u(9) as i32, y: u(13) as i32, t })
            }
            _ => None,
        }
    }
}

/// 本进程的随机 id（Hello 里带上；收到的 Hello.id 等于它说明连到了自己）。
pub fn instance_id() -> u64 {
    static ID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        let mut b = [0u8; 8];
        let _ = getrandom::fill(&mut b);
        u64::from_le_bytes(b) | 1
    })
}

pub fn encode_msg(m: &Msg) -> Vec<u8> {
    let mut v = vec![FRAME_MSG];
    serde_json::to_writer(&mut v, m).expect("serialize");
    v
}

pub fn encode_chunk(id: u32, offset: u32, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(9 + data.len());
    v.push(FRAME_CHUNK);
    v.extend_from_slice(&id.to_le_bytes());
    v.extend_from_slice(&offset.to_le_bytes());
    v.extend_from_slice(data);
    v
}

pub fn encode_end(id: u32, total: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(9);
    v.push(FRAME_END);
    v.extend_from_slice(&id.to_le_bytes());
    v.extend_from_slice(&total.to_le_bytes());
    v
}

pub fn encode_abort(id: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(5);
    v.push(FRAME_ABORT);
    v.extend_from_slice(&id.to_le_bytes());
    v
}

/// 解出来的帧；分片数据直接借用明文缓冲（不复制）。
pub enum Frame<'a> {
    Msg(Msg),
    Chunk { id: u32, offset: u32, data: &'a [u8] },
    End { id: u32, total: u32 },
    Abort { id: u32 },
}

pub fn decode_frame(b: &[u8]) -> Option<Frame<'_>> {
    let u = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    match *b.first()? {
        FRAME_MSG => serde_json::from_slice(&b[1..]).ok().map(Frame::Msg),
        FRAME_CHUNK if b.len() >= 9 => Some(Frame::Chunk { id: u(1), offset: u(5), data: &b[9..] }),
        FRAME_END if b.len() >= 9 => Some(Frame::End { id: u(1), total: u(5) }),
        FRAME_ABORT if b.len() >= 5 => Some(Frame::Abort { id: u(1) }),
        _ => None,
    }
}

// ---------- 剪贴板压缩流的编解码（raw deflate，流式） ----------

/// 流式压缩（level 1）：一段段喂原始数据，凑满一片（CHUNK 字节）就交出去；内部只有压缩器状态和一片大小的缓冲。
pub struct Deflater {
    c: Box<miniz_oxide::deflate::core::CompressorOxide>,
    out: Vec<u8>,
    pos: usize,
}

impl Deflater {
    pub fn new() -> Deflater {
        use miniz_oxide::deflate::core::{CompressorOxide, create_comp_flags_from_zip_params};
        Deflater { c: Box::new(CompressorOxide::new(create_comp_flags_from_zip_params(1, 0, 0))), out: vec![0; CHUNK], pos: 0 }
    }

    /// 喂一段原始数据（last = 最后一段，之后不能再喂）。每凑满一片（≤ CHUNK 字节，结束时可能更短）调一次 emit；
    /// emit 返回 false 时立刻停止并返回 false。压缩器出错也返回 false。
    pub fn write(&mut self, mut input: &[u8], last: bool, emit: &mut dyn FnMut(Vec<u8>) -> bool) -> bool {
        use miniz_oxide::deflate::core::{TDEFLFlush, TDEFLStatus, compress};
        let flush = if last { TDEFLFlush::Finish } else { TDEFLFlush::None };
        loop {
            let (st, used, wrote) = compress(&mut self.c, input, &mut self.out[self.pos..], flush);
            self.pos += wrote;
            input = &input[used..];
            let done = match st {
                TDEFLStatus::Done => true,
                TDEFLStatus::Okay => false,
                _ => return false,
            };
            if self.pos == self.out.len() || (done && self.pos > 0) {
                let piece = self.out[..self.pos].to_vec();
                self.pos = 0;
                if !emit(piece) {
                    return false;
                }
                if done {
                    return true;
                }
                continue;
            }
            // 输出缓冲没满：压缩器手里没有待交的输出了
            if done || (!last && input.is_empty()) {
                return true;
            }
            if used == 0 && wrote == 0 {
                return false; // 没有进展（不应发生）
            }
        }
    }
}

/// 流式解压：直接解进调用方给的整块最终缓冲（长度 = 原始长度；不环绕，回溯引用读的就是这块缓冲本身）。
pub struct Inflater {
    d: Box<miniz_oxide::inflate::core::DecompressorOxide>,
    /// 已解出的字节数。
    out: usize,
    done: bool,
}

impl Inflater {
    pub fn new() -> Inflater {
        Inflater { d: Box::default(), out: 0, done: false }
    }

    /// 已解出的字节数（out[..written] 有效）。
    pub fn written(&self) -> usize {
        self.out
    }

    /// 压缩流已完整结束。
    pub fn done(&self) -> bool {
        self.done
    }

    /// 解一片：out 每次都是同一块完整的最终缓冲。数据比 out 长、损坏、结束后还有多余数据：Err。
    pub fn feed(&mut self, mut input: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
        use miniz_oxide::inflate::TINFLStatus;
        use miniz_oxide::inflate::core::{decompress, inflate_flags};
        let flags = inflate_flags::TINFL_FLAG_HAS_MORE_INPUT | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
        loop {
            if self.done {
                return if input.is_empty() { Ok(()) } else { Err("结束后还有多余数据") };
            }
            let (st, used, wrote) = decompress(&mut self.d, input, out, self.out, flags);
            input = &input[used..];
            self.out += wrote;
            match st {
                TINFLStatus::Done => self.done = true,
                TINFLStatus::NeedsMoreInput => {
                    if input.is_empty() {
                        return Ok(());
                    }
                    if used == 0 && wrote == 0 {
                        return Err("解压没有进展");
                    }
                }
                // 输出已满且这片也用完了：miniz 在“缺输入但输出已满”时也这么报，可能只差结束标记 ——
                // 等下一片（真的多出数据时，下一片会带着剩余输入再报一次；结束时没 done 也会被拒收）
                TINFLStatus::HasMoreOutput if input.is_empty() => return Ok(()),
                TINFLStatus::HasMoreOutput => return Err("解压后比声称的长"),
                _ => return Err("数据损坏"),
            }
        }
    }
}

/// 对方显示器的 DPI 范围（50% ~ 1000%）。
pub const MIN_DPI: u32 = 48;
pub const MAX_DPI: u32 = 960;

/// 规范化屏幕旋转角度：仅接受 0 / 90 / 180 / 270，其它值回落 0。
pub fn sanitize_orientation(deg: u16) -> u16 {
    match deg {
        90 | 180 | 270 => deg,
        _ => 0,
    }
}

/// 清洗对方 Hello 里的显示器、DPI 与屏幕旋转方向（保持一一对应，无错位）。
pub fn sanitize_desk_orient(
    monitors: Vec<Rect>,
    dpis: Vec<u32>,
    orientations: Vec<u16>,
) -> (Vec<Rect>, Vec<u32>, Vec<u16>) {
    let c = |x: i32| x.clamp(-MAX_COORD, MAX_COORD);
    let mut ms = Vec::new();
    let mut ds = Vec::new();
    let mut os = Vec::new();
    for (i, r) in monitors.into_iter().enumerate() {
        let r = Rect::new(c(r.l), c(r.t), c(r.r), c(r.b));
        if r.r <= r.l || r.b <= r.t {
            continue;
        }
        if ms.len() == MAX_MONITORS {
            break;
        }
        ms.push(r);
        if let Some(&d) = dpis.get(i)
            && ds.len() + 1 == ms.len()
        {
            ds.push(d.clamp(MIN_DPI, MAX_DPI));
        }
        if let Some(&o) = orientations.get(i)
            && os.len() + 1 == ms.len()
        {
            os.push(sanitize_orientation(o));
        }
    }
    (ms, ds, os)
}

/// 清洗对方 Hello 里的显示器和对应的 DPI：
/// - 显示器：坐标限制在 ±MAX_COORD 内，丢掉空/反向矩形，最多 MAX_MONITORS 块。
///   （下游 geom 里有 clamp(min, max)，min > max 会 panic；release 是 panic=abort。）结果可能为空 = 当没有显示器。
/// - DPI：跟着各自的显示器留或丢（保持一一对应），限制在 MIN_DPI..=MAX_DPI；
///   比显示器少（旧版本 / 不完整）= 后面那些不知道，多出来的丢掉。
#[allow(dead_code)]
pub fn sanitize_desk(monitors: Vec<Rect>, dpis: Vec<u32>) -> (Vec<Rect>, Vec<u32>) {
    let (ms, ds, _) = sanitize_desk_orient(monitors, dpis, Vec::new());
    (ms, ds)
}

/// 名字截到 MAX_NAME 个字符（按字符截，不会切坏 UTF-8）。
pub fn sanitize_name(s: String) -> String {
    match s.char_indices().nth(MAX_NAME) {
        Some((i, _)) => s[..i].to_string(),
        None => s,
    }
}

/// 清洗节点 ID：仅保留长度 1..=64 的 ASCII 字母数字和 `-_:.`，统一小写；非法返回空串。
pub fn sanitize_node_id(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() || t.len() > 64 {
        return String::new();
    }
    if !t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.')) {
        return String::new();
    }
    t.to_ascii_lowercase()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    #[test]
    fn udp_roundtrip() {
        let m = UdpMsg::Move { epoch: 7, seq: 99, x: -5, y: 2160, t: 123_456 };
        // 旧版本的 17 字节包：t = 0
        let mut old = m.encode();
        old.truncate(17);
        assert_eq!(UdpMsg::decode(&old), Some(UdpMsg::Move { epoch: 7, seq: 99, x: -5, y: 2160, t: 0 }));
        assert_eq!(UdpMsg::decode(&m.encode()), Some(m));
        assert_eq!(UdpMsg::decode(&UdpMsg::Hi.encode()), Some(UdpMsg::Hi));
        assert_eq!(UdpMsg::decode(&[1, 2]), None);
    }
    #[test]
    fn frame_roundtrip() {
        let m = Msg::Key { epoch: 1, scan: 0x1e, ext: false, vk: 0x41, down: true };
        match decode_frame(&encode_msg(&m)) {
            Some(Frame::Msg(d)) => assert_eq!(d, m),
            _ => panic!(),
        }
        match decode_frame(&encode_chunk(3, 65536, b"abc")) {
            Some(Frame::Chunk { id, offset, data }) => {
                assert_eq!((id, offset, data), (3, 65536, &b"abc"[..]))
            }
            _ => panic!(),
        }
        match decode_frame(&encode_end(4, 123_456)) {
            Some(Frame::End { id, total }) => assert_eq!((id, total), (4, 123_456)),
            _ => panic!(),
        }
        match decode_frame(&encode_abort(5)) {
            Some(Frame::Abort { id }) => assert_eq!(id, 5),
            _ => panic!(),
        }
        assert!(decode_frame(&encode_end(4, 1)[..8]).is_none());
        assert!(decode_frame(&[FRAME_ABORT, 1, 2]).is_none());
        let m = Msg::ClipStart { id: 9, format: 17, raw_len: 1 << 20 };
        match decode_frame(&encode_msg(&m)) {
            Some(Frame::Msg(d)) => assert_eq!(d, m),
            _ => panic!(),
        }
    }

    /// 流式压缩成分片（每次喂 step 字节；step = 0 表示一次喂完）。
    pub(crate) fn deflate_pieces(raw: &[u8], step: usize) -> Vec<Vec<u8>> {
        let mut z = Deflater::new();
        let mut pieces = Vec::new();
        let mut emit = |p: Vec<u8>| {
            pieces.push(p);
            true
        };
        if step == 0 || raw.is_empty() {
            assert!(z.write(raw, true, &mut emit));
        } else {
            let mut it = raw.chunks(step).peekable();
            while let Some(b) = it.next() {
                assert!(z.write(b, it.peek().is_none(), &mut emit));
            }
        }
        pieces
    }

    /// 按给定的片解压到 raw_len 大小的缓冲。
    fn inflate_pieces(pieces: &[Vec<u8>], raw_len: usize) -> Result<Vec<u8>, &'static str> {
        let mut out = vec![0u8; raw_len];
        let mut z = Inflater::new();
        for p in pieces {
            z.feed(p, &mut out)?;
        }
        if !z.done() || z.written() != raw_len {
            return Err("不完整");
        }
        Ok(out)
    }

    fn noise(n: usize) -> Vec<u8> {
        let mut v = vec![0u8; n];
        getrandom::fill(&mut v).unwrap();
        v
    }

    #[test]
    fn stream_codec_roundtrip() {
        let mut compressible: Vec<u8> = (0..CHUNK * 40).map(|i| ((i / 7) ^ (i >> 12)) as u8).collect();
        compressible.extend(noise(CHUNK * 3));
        let cases: Vec<Vec<u8>> = vec![
            Vec::new(),                 // 空
            vec![42],                   // 1 字节
            noise(CHUNK * 20 + 1),      // 不可压缩：分片数 ≈ 原始大小 / CHUNK
            noise(CHUNK),               // 恰好一片大小
            vec![0u8; 3 * 1024 * 1024], // 极易压缩
            compressible,
        ];
        for raw in &cases {
            for step in [0, 1000, CHUNK, 65536] {
                let pieces = deflate_pieces(raw, step);
                assert!(pieces.iter().all(|p| !p.is_empty() && p.len() <= CHUNK));
                // 和一次性解压的格式一致
                let all: Vec<u8> = pieces.concat();
                assert_eq!(&miniz_oxide::inflate::decompress_to_vec(&all).unwrap(), raw);
                // 按原来的分片解
                assert_eq!(&inflate_pieces(&pieces, raw.len()).unwrap(), raw);
                // 换一种切法（分片边界落在任意位置，含 1 字节一片）
                for cut in [1, 7, CHUNK - 1, CHUNK + 1] {
                    let re: Vec<Vec<u8>> = all.chunks(cut).map(|c| c.to_vec()).collect();
                    if re.len() <= 20_000 {
                        assert_eq!(&inflate_pieces(&re, raw.len()).unwrap(), raw);
                    }
                }
            }
        }
        // 不可压缩数据：输出不明显变大
        let n = noise(1 << 20);
        let total: usize = deflate_pieces(&n, 0).iter().map(Vec::len).sum();
        assert!(total < n.len() + n.len() / 100);
    }

    #[test]
    fn stream_codec_rejects_bad_data() {
        let raw = noise(100_000);
        let pieces = deflate_pieces(&raw, 0);
        let all = pieces.concat();
        // 声称的长度比实际短：超长 → Err
        let mut out = vec![0u8; raw.len() - 1];
        let mut z = Inflater::new();
        assert!(z.feed(&all, &mut out).is_err());
        // 声称的长度比实际长：结束了但没填满
        let mut out = vec![0u8; raw.len() + 1];
        let mut z = Inflater::new();
        assert!(z.feed(&all, &mut out).is_ok());
        assert!(z.done() && z.written() == raw.len());
        // 截断：没有结束
        let mut out = vec![0u8; raw.len()];
        let mut z = Inflater::new();
        assert!(z.feed(&all[..all.len() - 10], &mut out).is_ok());
        assert!(!z.done());
        // 结束后还有多余数据
        let mut z = Inflater::new();
        let mut extra = all.clone();
        extra.extend_from_slice(&[1, 2, 3]);
        assert!(z.feed(&extra, &mut out).is_err());
        // 垃圾
        let mut z = Inflater::new();
        assert!(z.feed(&[0xff; 64], &mut out).is_err());
        // emit 返回 false：压缩中止
        let mut z = Deflater::new();
        let mut n = 0;
        assert!(!z.write(&raw, true, &mut |_| {
            n += 1;
            n < 2
        }));
        assert_eq!(n, 2);
    }
    #[test]
    fn hello_monitors_sanitized() {
        let big = i32::MAX;
        let v = vec![
            Rect::new(0, 0, 1920, 1080),     // 正常
            Rect::new(10, 0, 10, 100),       // 宽 0
            Rect::new(0, 50, 100, 20),       // 反向
            Rect::new(-big, -big, big, big), // 超大：限制到 ±2^20
            Rect::new(big - 5, 0, big, 100), // 整块在范围外：限制后宽 0，丢掉
        ];
        let s = sanitize_desk(v, vec![]).0;
        assert_eq!(s, vec![Rect::new(0, 0, 1920, 1080), Rect::new(-MAX_COORD, -MAX_COORD, MAX_COORD, MAX_COORD)]);
        let many: Vec<Rect> = (0..100).map(|i| Rect::new(i, 0, i + 1, 1)).collect();
        assert_eq!(sanitize_desk(many, vec![]).0.len(), MAX_MONITORS);
        assert!(sanitize_desk(vec![Rect::new(5, 5, 1, 1)], vec![96]).0.is_empty());
        assert_eq!(sanitize_name("中".repeat(100)).chars().count(), MAX_NAME);
        assert_eq!(sanitize_name("PC".into()), "PC");
    }

    #[test]
    fn hello_dpis_sanitized() {
        let r = |l: i32| Rect::new(l, 0, l + 100, 100);
        // 一一对应，限制范围
        assert_eq!(sanitize_desk(vec![r(0), r(100)], vec![0, 5000]), (vec![r(0), r(100)], vec![MIN_DPI, MAX_DPI]));
        // 旧版本：没有 DPI
        assert_eq!(sanitize_desk(vec![r(0), r(100)], vec![]).1, Vec::<u32>::new());
        // 比显示器少：截短；比显示器多：丢掉多余的
        assert_eq!(sanitize_desk(vec![r(0), r(100)], vec![144]).1, vec![144]);
        assert_eq!(sanitize_desk(vec![r(0)], vec![120, 144, 192]).1, vec![120]);
        // 中间一块无效：它的 DPI 跟着丢，后面的不错位
        let bad = Rect::new(5, 5, 1, 1);
        assert_eq!(sanitize_desk(vec![r(0), bad, r(100)], vec![96, 120, 144]), (vec![r(0), r(100)], vec![96, 144]));
        // 无效那块后面缺 DPI：留下的显示器只有第一块知道 DPI
        assert_eq!(sanitize_desk(vec![bad, r(0), r(100)], vec![96, 120]), (vec![r(0), r(100)], vec![120]));
        // 显示器上限
        let many: Vec<Rect> = (0..100).map(r).collect();
        let (m, d) = sanitize_desk(many, vec![96; 100]);
        assert_eq!((m.len(), d.len()), (MAX_MONITORS, MAX_MONITORS));
    }

    #[test]
    fn hello_and_rename_roundtrip() {
        let rt = |m: &Msg| match decode_frame(&encode_msg(m)) {
            Some(Frame::Msg(d)) => d,
            _ => panic!(),
        };
        let h = Msg::Hello {
            ver: PROTO_VERSION,
            name: "书房".into(),
            monitors: vec![Rect::new(0, 0, 3840, 2160)],
            udp_port: 47900,
            id: 5,
            dpis: vec![144],
            caps: CAPS,
            num: 2,
            app: "0.1.1".into(),
            node_id: "0123456789abcdef".into(),
            listen_port: 47900,
            lan_ips: vec!["192.168.1.10".into()],
            hidden_monitors: vec![Rect::new(-546, -2160, 3294, 0)],
            hidden_dpis: vec![144],
            orientations: vec![90],
            hidden_orientations: vec![180],
        };
        assert_eq!(rt(&h), h);
        let mh = Msg::SetMonitorHidden { key: "-546,-2160,3294,0".into(), hidden: true, restore_all: false };
        assert_eq!(rt(&mh), mh);
        let mo = Msg::SetMonitorOrientation { key: "0,0,1920,1080".into(), orientation: 180, revert_after_ms: 15_000 };
        assert_eq!(rt(&mo), mo);
        let mc = Msg::ConfirmMonitorOrientation { keep: true };
        assert_eq!(rt(&mc), mc);
        let cal = Msg::Calibrate {
            session_id: 99,
            action: "start".into(),
            axis: "horizontal".into(),
            dual: true,
            side: "right".into(),
            peer_a: 178,
            peer_b: 703,
            peer_touched: false,
            active_line: 0,
        };
        assert_eq!(rt(&cal), cal);
        let u = Msg::Update { version: "0.1.1".into() };
        assert_eq!(rt(&u), u);
        // 多机协议消息往返与标签校验
        let peers_msg = Msg::Peers {
            peers: vec![PeerGossip {
                node_id: "abcdef0123456789".into(),
                name: "客厅".into(),
                addrs: vec!["192.168.1.20:47900".into()],
            }],
        };
        assert_eq!(rt(&peers_msg), peers_msg);
        let mut nodes = BTreeMap::new();
        nodes.insert("0123456789abcdef".into(), NodePos { x: 0, y: 0, scale: 1.0 });
        nodes.insert("abcdef0123456789".into(), NodePos { x: 1920, y: 0, scale: 1.0 });
        let canvas_msg = Msg::Canvas { rev: 42, nodes };
        assert_eq!(rt(&canvas_msg), canvas_msg);
        let ar_msg = Msg::AudioRoute { target: "all".into(), rev: 7 };
        assert_eq!(rt(&ar_msg), ar_msg);
        let ar_json = serde_json::to_string(&ar_msg).unwrap();
        assert_eq!(ar_json, r#"{"type":"AudioRoute","target":"all","rev":7}"#);
        // 键盘跟随的消息往返
        for m in [Msg::Active { epoch: 7 }, Msg::KbdEnter { epoch: 8, prev: 3 }, Msg::KbdLeave { epoch: 8 }, Msg::KbdTip] {
            assert_eq!(rt(&m), m);
        }
        // 旧版本的 Hello（没有 dpis）照样能解，dpis 为空
        let old = br#"{"type":"Hello","ver":2,"name":"A","monitors":[{"l":0,"t":0,"r":10,"b":10}],"udp_port":1,"id":3}"#;
        let mut f = vec![FRAME_MSG];
        f.extend_from_slice(old);
        match decode_frame(&f) {
            Some(Frame::Msg(Msg::Hello { dpis, monitors, caps, .. })) => {
                assert!(dpis.is_empty() && monitors.len() == 1 && caps == 0)
            }
            _ => panic!(),
        }
        // 旧版本按自己的定义解新 Hello：多出的 dpis 字段被忽略（serde 默认不拒未知字段）
        #[derive(Deserialize)]
        #[allow(dead_code)]
        #[serde(tag = "type")]
        enum OldMsg {
            Hello { ver: u32, name: String, monitors: Vec<Rect>, udp_port: u16, #[serde(default)] id: u64 },
        }
        let s = serde_json::to_string(&h).unwrap();
        assert!(matches!(serde_json::from_str::<OldMsg>(&s), Ok(OldMsg::Hello { id: 5, .. })));
        // 旧版本不认识 Rename：解析失败（net 记一行日志后忽略）
        let rn = Msg::Rename { name: "客厅".into() };
        assert_eq!(rt(&rn), rn);
        assert!(serde_json::from_str::<OldMsg>(&serde_json::to_string(&rn).unwrap()).is_err());
        for m in [Msg::Audio { mode: "both".into(), rev: 9 }, Msg::AudioAck { playing: true }, Msg::Share { mouse: false, kbd: true, rev: 7 }] {
            assert_eq!(rt(&m), m);
            assert!(serde_json::from_str::<OldMsg>(&serde_json::to_string(&m).unwrap()).is_err());
        }
    }
}
