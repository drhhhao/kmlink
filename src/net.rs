//! 网络：多机全连接网格（每台对端 = 一条独立 TCP 控制/剪贴板连接 + 共享 UDP 端口复用的鼠标/声音通道）。
//!
//! 线程：
//! - net-listener：TcpListener 绑 0.0.0.0:cfg.port；按魔数分流 KML2（主会话）与 KMLF（文件连接）。
//! - net-dialer：周期扫描配置对端（cfg.peers）与 gossip 发现对端（Msg::Peers），按对端退避并行拨号，
//!   互不阻塞；USB 线可用时优先走线或自动升级。
//! - 每个会话：独立 reader 线程（net-conn）+ 独立 writer 线程（net-tcp），单台慢 WiFi 绝不阻塞其它机器。
//! - net-out（常驻，独占 hub 的 net 通道）：按目标 node_id 分发鼠标移动（独立 Mover 节流与补发）、
//!   定向消息、能力过滤/旧版桥接广播、以及零拷贝 fanout 剪贴板流；每秒驱动全部活跃会话 Ping / UDP Hi / 失联检测。
//! - net-udp（常驻，最高优先级）：单一 UDP 端口按会话密钥尝试解密分流鼠标 Move 与音频包，
//!   同时兼容 USB 线缆数据报回调。

use crate::config::{self, CanvasCfg, ClipCfg, Config};
use crate::crypto::{self, AudioOpener, AudioSealer, Opener, Sealer, UdpOpener, UdpSealer};
use crate::geom::{Desk, Layout, NodePos};
use crate::hub::{Hub, Out, PeerRuntime, Piece, StreamRx, ToDesktop, ToInput};
use crate::inject::Injector;
use crate::proto::{
    self, CAP_CALIBRATE, CAP_DISPLAY_ROTATE, CAP_FILES, CAP_KBD, CAP_MONITOR_SHIELD, CAP_MULTI, CAP_PEER_PAUSE,
    CAP_SHARE, CAP_UPDATE, Frame, MAGIC, MAGIC_V1, MAX_PEERS, Msg, PeerGossip, PROTO_VERSION, UdpMsg,
};
use crossbeam_channel::{Receiver, RecvTimeoutError};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// 帧（密文）长度上限。
const MAX_FRAME: usize = 4 * 1024 * 1024;
/// 认证前的第一帧上限（Hello 很小）。
const MAX_FIRST_FRAME: usize = 64 * 1024;
/// 明文上限（密文 = 明文 + 16 字节 tag）。
const MAX_PLAIN: usize = MAX_FRAME - 16;
/// 握手 + 第一帧的绝对期限。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const READ_TIMEOUT: Duration = Duration::from_secs(6);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const PING_EVERY: Duration = Duration::from_secs(1);
const DIAL_TIMEOUT: Duration = Duration::from_secs(2);
const TIE_WINDOW: Duration = Duration::from_secs(2);
/// 旧会话这么久内收到过帧 = 仍活跃。
const ALIVE_WINDOW: Duration = Duration::from_secs(2);
/// 这么久没收到对方任何帧（对方每秒 Ping）：抬起本机按着的键和按钮（会话不断）。
const STALE_AFTER: Duration = Duration::from_millis(1500);
/// 这么久没收到对方任何帧：本机若正在控制该对端，先回到本机（会话不断）。
const GOHOME_AFTER: Duration = Duration::from_millis(2500);
/// 鼠标回落到 TCP 且正在移动时，图片分片的发送速率上限（字节/秒）；UDP 正常时不限速，免得截图在路上拖慢粘贴。
const PACE_BPS: f64 = 4.0 * 1024.0 * 1024.0;
/// 最近这么久内有鼠标移动经过本机，就算“鼠标正在移动”。
const MOUSE_ACTIVE_MS: u64 = 500;
/// 最近一次有鼠标移动或按键经过本机（发出或收到）的时间（mono_ms，全进程一份）：文件传输据此给键鼠让路。
static INPUT_AT: AtomicU64 = AtomicU64::new(0);

/// 500ms 内有鼠标移动或按键经过本机（键鼠正在跨屏用）。
pub fn input_active() -> bool {
    let t = INPUT_AT.load(Ordering::Relaxed);
    t != 0 && mono_ms().saturating_sub(t) < MOUSE_ACTIVE_MS
}

/// 进程内单调毫秒（从第一次调用起算，+1 保证不为 0）。
fn mono_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// 同时进行中的入站握手上限。
const MAX_PENDING_HANDSHAKES: usize = 16;
/// 同一源 IP 同时进行中的入站握手上限。
const MAX_PENDING_PER_IP: u8 = 2;
/// 回环地址每 IP 的名额（USB 线 + 本地测试多节点）。
const MAX_PENDING_LOOPBACK: u8 = 16;
/// 同一 IP 的同类错误日志至多每分钟一次。
const IP_LOG_EVERY: Duration = Duration::from_secs(60);
/// 最后一个 Move 之后多久补发一次。
const REPAIR_AFTER: Duration = Duration::from_millis(100);
/// 最后一个 Move 之后多久内还补发。
const REPAIR_FOR: Duration = Duration::from_secs(3);
/// 两次发鼠标位置的最小间隔。
const MOVE_GAP: Duration = Duration::from_millis(2);
/// 蓝牙兜底模式下的鼠标发包最小间隔（~125Hz，配合覆盖合并避免 RFCOMM 队列堆积）。
const MOVE_GAP_BT: Duration = Duration::from_millis(8);
/// 蓝牙 RFCOMM 拨号超时（需大于 5.12s 蓝牙基带 Page Timeout，给 SDP 查询留余量）。
const BT_DIAL_TIMEOUT: Duration = Duration::from_secs(8);
/// 当前走蓝牙兜底时，探测局域网恢复的最大退避间隔（秒）。
const BT_LAN_RETRY_MAX_SECS: u64 = 10;
/// UDP 保活 Hi 间隔：比 1s 更密，减少 Wi-Fi 省电/NAT 闲置时丢包导致的误回落 TCP。
const UDP_HI_EVERY: Duration = Duration::from_millis(500);
/// 会话建立后这么久还没收到对方 UDP 包：报 UDP 不通。
const UDP_GRACE: Duration = Duration::from_secs(3);
const UDP_RETRY: Duration = Duration::from_secs(5);
/// 这么久没收到认证通过的 UDP 包（对方每 500ms 发 Hi）：鼠标位置回落到 TCP。
const UDP_STALE: Duration = Duration::from_millis(4500);
/// 边缘靠近 / 刚跨屏时补发 UDP Hi 预热的间隔（快速叫醒对端 802.11 PSM）。
const WARM_GAPS: [Duration; 3] = [
    Duration::from_millis(20),
    Duration::from_millis(30),
    Duration::from_millis(40),
];
/// 同一对端两次预热脉冲的最小间隔。
const WARM_MIN_GAP: Duration = Duration::from_millis(300);
/// 收到对方 Ping 时顺手回发 UDP Hi 的最小间隔（毫秒）。
const PING_HI_MIN_GAP_MS: u64 = 200;
/// 合法 UDP 包长度：8 字节计数器 + 明文（Hi 1 字节 / Move 21 字节，旧版 17）+ 16 字节 tag。
const UDP_MIN_PKT: usize = 8 + 1 + 16;
const UDP_MAX_PKT: usize = 64;
/// 声音包（计数器最高位为 1）。
const AUDIO_MIN_PKT: usize = 8 + 10 + 16;
const AUDIO_MAX_PKT: usize = 1232;
const UDP_BUF: usize = 2048;
const UDP_RCVBUF: i32 = 256 * 1024;
/// 发现连到自己后多久内不再拨同一个地址。
const SELF_BACKOFF: Duration = Duration::from_secs(60);
/// 记住本机作为客户端发出的 nonce_c 多久 / 最多几个。
const SENT_NC_KEEP: Duration = Duration::from_secs(10);
const SENT_NC_MAX: usize = 32;
/// 半截的接收传输这么久没进展就释放。
const CLIP_STALL: Duration = Duration::from_secs(30);
/// peers.json / config.toml 每秒至多写一次。
const PERSIST_EVERY: Duration = Duration::from_secs(1);
/// 对方排布 / 画布的 rev 至多比本机时间超前这么多（毫秒）。
const MAX_REV_AHEAD: u64 = 24 * 3600 * 1000;
/// Gossip 发现的对端，ID 较大的一方延迟这么久再拨号（让小 ID 先拨，同时兼容单向防火墙）。
const GOSSIP_GRACE: Duration = Duration::from_secs(3);
/// Gossip 发现记录多久未刷新则过期。
const GOSSIP_TTL: Duration = Duration::from_secs(120);
/// Gossip 表上限。
const MAX_DISCOVERED: usize = 32;

const DECRYPT_FAIL: &str = "解密失败";
const ERR_REFLECT: &str = "收到本机自己发出的握手";
const ERR_PEER_KEY: &str = "对方的临时公钥无效";
pub const ERR_SELF: &str = "对方地址指向本机";
pub const ERR_OLD: &str = "对方版本太旧，请两台都更新";
pub const ERR_UDP_DOWN: &str = "UDP 不可用，已改走 TCP";
/// 经线连着时状态里的“对方地址”。
pub const CABLE_ADDR: &str = "USB 线";
/// 经蓝牙兜底连着时状态里的“对方地址”。
pub const BT_ADDR: &str = "蓝牙";

pub fn spawn(hub: Arc<Hub>, rx: Receiver<Out>, injector: Arc<Injector>, audio: Arc<crate::audio::Port>) {
    let opts = Opts {
        bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        persist: true,
        dial_every: Duration::from_secs(2),
        gossip_grace: GOSSIP_GRACE,
        id: proto::instance_id(),
        audio: Some(audio),
        cable: crate::cable::start(hub.clone()),
        bt: crate::bt::start(hub.clone()),
    };
    crate::files::start(hub.clone(), opts.cable.clone());
    start(hub, rx, injector, opts);
}

struct Opts {
    bind_ip: IpAddr,
    /// 是否写盘（config.toml / peer.json / peers.json）。测试里关掉。
    persist: bool,
    dial_every: Duration,
    gossip_grace: Duration,
    /// Hello 里的 instance id（正式运行 = proto::instance_id()；测试里每个节点不同）。
    id: u64,
    /// 声音（测试里没有）。
    audio: Option<Arc<crate::audio::Port>>,
    /// USB 键鼠线（测试里没有；KMLINK_CABLE=off 时也没有）。
    cable: Option<Arc<crate::cable::Cable>>,
    /// 蓝牙 RFCOMM 兜底链路（测试里没有；KMLINK_BT=off 时也没有）。
    bt: Option<Arc<crate::bt::Bt>>,
}

type SessionHandle = Arc<Session>;

#[derive(Clone, Debug)]
struct DiscoveredPeer {
    name: String,
    addrs: Vec<String>,
    first_seen: Instant,
    last_seen: Instant,
}

struct Net {
    hub: Arc<Hub>,
    injector: Arc<Injector>,
    opts: Opts,
    /// 当前所有已建立的活跃会话，按对端持久化 `node_id` 索引（上限 MAX_PEERS=8）。
    sessions: Mutex<HashMap<String, SessionHandle>>,
    /// 反向索引：`sid -> node_id`。
    sid_index: Mutex<HashMap<u64, String>>,
    /// Gossip（`Msg::Peers`）发现的对端表，按 `node_id` 索引。
    discovered: Mutex<HashMap<String, DiscoveredPeer>>,
    /// 正在拨号中的目标键（配置 addr 或 discovered node_id），避免重复并发拨同一目标。
    dialing: Mutex<HashSet<String>>,
    /// 按目标键记录拨号退避：(连续失败次数, 下次允许拨号时间)。
    dial_backoff: Mutex<HashMap<String, (u32, Instant)>>,
    /// 绑定成功后才有（失败时 net-udp 线程每 5 秒重试）。
    udp: OnceLock<UdpSocket>,
    next_id: AtomicU64,
    /// 认证前的入站连接（每 IP / 总数）。
    admit: Mutex<Admission>,
    key_warned: AtomicBool,
    /// 最近一次记下的错误（相同错误不重复写日志）。
    last_err: Mutex<String>,
    /// 发现“连到了自己”的地址 → 到期时间：到期前不再拨。
    self_addrs: Mutex<HashMap<String, Instant>>,
    /// 本机作为客户端最近发出的 nonce_c（listener 收到相同的 = 连到了自己 / 被反射）。
    sent_nc: Mutex<SentNonces>,
    /// dialer 解析出的已知对端 IP 集合。
    peer_ips: Mutex<Vec<IpAddr>>,
    /// 最近成功连过的对端 IP 集合。
    last_ok: Mutex<Vec<IpAddr>>,
    /// (IP, 类别) → 上次写日志的时间。
    ip_log: Mutex<HashMap<(IpAddr, &'static str), Instant>>,
    /// 每次 Out::CancelClip 加一：所有 reader 看到变化就丢掉正在接收的对方图片。
    clip_gen: AtomicU64,
    /// 最近一次有鼠标移动经过本机（发出或收到）的时间（mono_ms）。
    mouse_at: AtomicU64,
    /// 叫醒 dialer（会话断了 / 配置改了 / 发现新对端 / 线通了）。
    dial_wake: Mutex<bool>,
    dial_cv: Condvar,
    #[cfg(test)]
    stats: TestStats,
}

#[cfg(test)]
#[derive(Default)]
struct TestStats {
    tcp_moves: std::sync::atomic::AtomicU32,
    udp_moves: std::sync::atomic::AtomicU32,
    reflect_rejects: std::sync::atomic::AtomicU32,
    stales: std::sync::atomic::AtomicU32,
}

/// 全局网络参数签名：只有密钥或监听端口变更时才重置所有会话（增删对端不打断其它连接）。
#[derive(Clone, PartialEq, Eq, Debug)]
struct CfgSig {
    key: Option<[u8; 32]>,
    port: u16,
}

impl CfgSig {
    fn of(cfg: &Config) -> CfgSig {
        CfgSig { key: cfg.key_bytes(), port: cfg.port }
    }
}

struct Session {
    id: u64,
    /// 对端持久化节点 ID（旧版 2-PC 对端为 `legacy:<ip>`）。
    node_id: String,
    /// 发现来源：`"configured" | "discovered" | "inbound"`。
    source: String,
    /// 主动拨号时使用的配置地址（若为空则是被动连入或 gossip）。
    dialed_addr: String,
    started: Instant,
    nonce_c: [u8; 32],
    peer: SocketAddr,
    /// 对方的 instance id（旧版本为 0）。
    peer_id: u64,
    /// 经 USB 线。
    cable: bool,
    /// 经蓝牙 RFCOMM 兜底。
    bt: bool,
    sig: CfgSig,
    /// 对端能力位（Hello 更新）。
    caps: AtomicU32,
    /// 对端监听端口（Hello.listen_port 或 peer.port）。
    listen_port: AtomicU16,
    /// 对端名字（Hello 更新）。
    peer_name: Mutex<String>,
    /// 对端桌面几何（Hello 更新）。
    peer_desk: Mutex<Desk>,
    /// 对端自报的局域网 IPv4 列表（Hello.lan_ips）。
    peer_lan_ips: Mutex<Vec<String>>,
    /// 最近一次收到帧的时间。
    last_rx: Mutex<RxClock>,
    /// 最近一次因收到对方 Ping 顺手回发 UDP Hi 的时间（mono_ms）。
    last_ping_hi_ms: AtomicU64,
    /// 本会话已记过“UDP 不通”的日志。
    udp_warned: AtomicBool,
    /// 只用来 shutdown。
    ctl: TcpStream,
    tx: Mutex<TcpTx>,
    /// 每会话独立可靠发送队列与条件变量（彻底消除多机队头阻塞）。
    tq: Mutex<OutQueue>,
    tq_cv: Condvar,
    udp_tx: Mutex<UdpSealer>,
    udp_rx: Mutex<UdpOpener>,
    udp_peer: Mutex<UdpPeer>,
    /// 声音：audio-cap 加密发送 / net-udp 解密。
    audio_tx: Mutex<AudioSealer>,
    audio_rx: Mutex<AudioOpener>,
    /// 文件连接票据（两边相同，只在本会话有效）。
    file_ticket: [u8; 32],
    /// 本机是这条会话的客户端（拨号的一方）。
    client: bool,
}

struct RxClock {
    at: Instant,
    staled: bool,
    homed: bool,
}

struct TcpTx {
    stream: TcpStream,
    sealer: Sealer,
}

#[derive(Default)]
struct UdpPeer {
    addr: Option<SocketAddr>,
    learned: bool,
    last: Option<Instant>,
}

impl UdpPeer {
    fn heard(&mut self, src: SocketAddr, now: Instant) {
        self.addr = Some(src);
        self.learned = true;
        self.last = Some(now);
    }

    fn heard_cable(&mut self, now: Instant) {
        self.learned = true;
        self.last = Some(now);
    }

    fn live(&mut self, now: Instant) -> bool {
        if self.learned && self.last.is_none_or(|t| now.saturating_duration_since(t) > UDP_STALE) {
            self.learned = false;
        }
        self.learned
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    match std::thread::Builder::new().name(name.into()).spawn(f) {
        Ok(_) => true,
        Err(e) => {
            crate::log!("net：创建线程 {name} 失败：{e}");
            false
        }
    }
}

fn bind_udp(ip: IpAddr, port: u16) -> io::Result<UdpSocket> {
    let s = UdpSocket::bind((ip, port))?;
    set_rcvbuf(&s, UDP_RCVBUF);
    Ok(s)
}

fn set_rcvbuf(s: &UdpSocket, bytes: i32) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{SO_RCVBUF, SOCKET, SOL_SOCKET, setsockopt};
    let v = bytes.to_le_bytes();
    // SAFETY：s 存活期间套接字句柄有效；optval 指向 4 字节的 int
    unsafe {
        let _ = setsockopt(SOCKET(s.as_raw_socket() as usize), SOL_SOCKET, SO_RCVBUF, Some(&v));
    }
}

const TCP_SNDBUF: i32 = 64 * 1024;

pub(crate) fn set_sndbuf(s: &TcpStream, bytes: i32) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{SO_SNDBUF, SOCKET, SOL_SOCKET, setsockopt};
    let v = bytes.to_le_bytes();
    // SAFETY：s 存活期间套接字句柄有效；optval 指向 4 字节的 int
    unsafe {
        let _ = setsockopt(SOCKET(s.as_raw_socket() as usize), SOL_SOCKET, SO_SNDBUF, Some(&v));
    }
}

/// 枚举本机可用的局域网 IPv4 地址（复用 ipc::lan_ips，供 `Hello.lan_ips` 广播给多机 gossip）。
pub fn local_lan_ips() -> Vec<String> {
    let mut ips = crate::ipc::lan_ips();
    ips.truncate(8);
    ips
}

fn start(hub: Arc<Hub>, rx: Receiver<Out>, injector: Arc<Injector>, opts: Opts) -> Arc<Net> {
    let port = hub.cfg().port;
    let udp = OnceLock::new();
    match bind_udp(opts.bind_ip, port) {
        Ok(s) => {
            let _ = udp.set(s);
        }
        Err(e) => {
            crate::log!("UDP 端口 {port} 绑定失败：{e}（鼠标移动改走 TCP，每 5 秒重试）");
            hub.set_status(|s| s.last_error = ERR_UDP_DOWN.into());
        }
    }
    let net = Arc::new(Net {
        hub,
        injector,
        opts,
        sessions: Mutex::new(HashMap::new()),
        sid_index: Mutex::new(HashMap::new()),
        discovered: Mutex::new(HashMap::new()),
        dialing: Mutex::new(HashSet::new()),
        dial_backoff: Mutex::new(HashMap::new()),
        udp,
        next_id: AtomicU64::new(1),
        admit: Mutex::new(Admission::default()),
        key_warned: AtomicBool::new(false),
        last_err: Mutex::new(String::new()),
        self_addrs: Mutex::new(HashMap::new()),
        sent_nc: Mutex::new(SentNonces::default()),
        peer_ips: Mutex::new(Vec::new()),
        last_ok: Mutex::new(Vec::new()),
        ip_log: Mutex::new(HashMap::new()),
        clip_gen: AtomicU64::new(0),
        mouse_at: AtomicU64::new(0),
        dial_wake: Mutex::new(false),
        dial_cv: Condvar::new(),
        #[cfg(test)]
        stats: TestStats::default(),
    });
    let n = net.clone();
    spawn_named("net-out", move || n.run_out(rx));
    let n = net.clone();
    spawn_named("net-listener", move || n.run_listener());
    let n = net.clone();
    spawn_named("net-dialer", move || n.run_dialer());
    let n = net.clone();
    spawn_named("net-udp", move || n.run_udp(port));
    if let Some(a) = &net.opts.audio {
        let w = Arc::downgrade(&net);
        a.set_sender(Box::new(move |sid, plain| w.upgrade().is_some_and(|n| n.send_audio(sid, plain))));
    }
    if let Some(c) = &net.opts.cable {
        let w = Arc::downgrade(&net);
        c.set_sink(Box::new(move |pkt| {
            if let Some(n) = w.upgrade() {
                n.on_dgram(pkt, None);
            }
        }));
        let w = Arc::downgrade(&net);
        c.set_notify(Box::new(move || {
            if let Some(n) = w.upgrade() {
                n.wake_dialer();
            }
        }));
    }
    net
}

// ---------------------------------------------------------------- 握手与分帧

struct Chans {
    nonce_c: [u8; 32],
    tx: Sealer,
    rx: Opener,
    utx: UdpSealer,
    urx: UdpOpener,
    atx: AudioSealer,
    arx: AudioOpener,
    ticket: [u8; 32],
}

struct Deadline<'a> {
    s: &'a mut TcpStream,
    until: Instant,
}

impl Deadline<'_> {
    fn left(&self) -> io::Result<Duration> {
        let d = self.until.saturating_duration_since(Instant::now());
        if d.is_zero() { Err(io::Error::new(io::ErrorKind::TimedOut, "握手超时")) } else { Ok(d) }
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let d = self.left()?;
        self.s.set_read_timeout(Some(d))?;
        self.s.read(buf)
    }
}

impl Write for Deadline<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let d = self.left()?;
        self.s.set_write_timeout(Some(d))?;
        self.s.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.s.flush()
    }
}

fn err(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn is_err(e: &io::Error, msg: &str) -> bool {
    e.kind() == io::ErrorKind::InvalidData && e.to_string() == msg
}

fn is_closed(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted)
}

fn read_hs<S: Read>(s: &mut S, want: &[u8; 4], pre: Option<[u8; 4]>) -> io::Result<([u8; 32], [u8; 32])> {
    let m = match pre {
        Some(m) => m,
        None => {
            let mut m = [0u8; 4];
            s.read_exact(&mut m)?;
            m
        }
    };
    if &m == MAGIC_V1 {
        return Err(err(ERR_OLD));
    }
    if &m != want {
        return Err(err("握手魔数不对"));
    }
    let mut b = [0u8; 64];
    s.read_exact(&mut b)?;
    let (mut n, mut pk) = ([0u8; 32], [0u8; 32]);
    n.copy_from_slice(&b[..32]);
    pk.copy_from_slice(&b[32..]);
    Ok((n, pk))
}

enum Role<'a> {
    Client([u8; 32]),
    Server(&'a dyn Fn(&[u8; 32]) -> bool),
}

fn exchange<S: Read + Write>(
    s: &mut S,
    magic: &[u8; 4],
    role: Role,
    pre: Option<[u8; 4]>,
) -> io::Result<([u8; 32], [u8; 32], [u8; 32], bool)> {
    let eph = crypto::Ephemeral::new();
    let client = matches!(role, Role::Client(_));
    let mine = match role {
        Role::Client(n) => n,
        Role::Server(_) => crypto::random32(),
    };
    let mut hello = [0u8; 68];
    hello[..4].copy_from_slice(magic);
    hello[4..36].copy_from_slice(&mine);
    hello[36..].copy_from_slice(&eph.pk);
    let (nc, ns, their_pk) = match role {
        Role::Client(_) => {
            s.write_all(&hello)?;
            let (ns, pk) = read_hs(s, magic, None)?;
            (mine, ns, pk)
        }
        Role::Server(seen) => {
            let (nc, pk) = read_hs(s, magic, pre)?;
            if seen(&nc) {
                return Err(err(ERR_REFLECT));
            }
            s.write_all(&hello)?;
            (nc, mine, pk)
        }
    };
    let dh = eph.agree(&their_pk).ok_or_else(|| err(ERR_PEER_KEY))?;
    Ok((nc, ns, dh, client))
}

#[cfg(test)]
fn handshake<S: Read + Write>(s: &mut S, psk: &[u8; 32], role: Role) -> io::Result<Chans> {
    handshake_pre(s, psk, role, None)
}

fn handshake_pre<S: Read + Write>(s: &mut S, psk: &[u8; 32], role: Role, pre: Option<[u8; 4]>) -> io::Result<Chans> {
    let (nc, ns, mut dh, client) = exchange(s, MAGIC, role, pre)?;
    let k = crypto::derive(psk, &dh, &nc, &ns);
    crypto::wipe(&mut dh);
    Ok(if client {
        Chans {
            nonce_c: nc,
            tx: Sealer::new(&k.c2s),
            rx: Opener::new(&k.s2c),
            utx: UdpSealer::new(&k.udp_c2s),
            urx: UdpOpener::new(&k.udp_s2c),
            atx: AudioSealer::new(&k.audio_c2s),
            arx: AudioOpener::new(&k.audio_s2c),
            ticket: k.file_ticket,
        }
    } else {
        Chans {
            nonce_c: nc,
            tx: Sealer::new(&k.s2c),
            rx: Opener::new(&k.c2s),
            utx: UdpSealer::new(&k.udp_s2c),
            urx: UdpOpener::new(&k.udp_c2s),
            atx: AudioSealer::new(&k.audio_s2c),
            arx: AudioOpener::new(&k.audio_c2s),
            ticket: k.file_ticket,
        }
    })
}

pub(crate) fn file_handshake(s: &mut TcpStream, psk: &[u8; 32], client: bool, pre: Option<[u8; 4]>) -> io::Result<(Sealer, Opener)> {
    let mut dl = Deadline { s, until: Instant::now() + HANDSHAKE_TIMEOUT };
    let no_reflect = |_: &[u8; 32]| false;
    let role = if client { Role::Client(crypto::random32()) } else { Role::Server(&no_reflect) };
    let (nc, ns, mut dh, client) = exchange(&mut dl, proto::FILE_MAGIC, role, pre)?;
    let (c2s, s2c) = crypto::derive_file(psk, &dh, &nc, &ns);
    crypto::wipe(&mut dh);
    Ok(if client { (Sealer::new(&c2s), Opener::new(&s2c)) } else { (Sealer::new(&s2c), Opener::new(&c2s)) })
}

pub(crate) fn write_frame<W: Write>(w: &mut W, sealer: &mut Sealer, plain: &[u8]) -> io::Result<()> {
    if plain.len() > MAX_PLAIN {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "帧太大"));
    }
    let ct = sealer.seal(plain).ok_or_else(|| io::Error::other("发送计数器用尽"))?;
    let mut buf = Vec::with_capacity(4 + ct.len());
    buf.extend_from_slice(&(ct.len() as u32).to_le_bytes());
    buf.extend_from_slice(&ct);
    w.write_all(&buf)
}

pub(crate) fn read_frame<R: Read>(r: &mut R, opener: &mut Opener, max: usize) -> io::Result<Vec<u8>> {
    let mut lb = [0u8; 4];
    r.read_exact(&mut lb)?;
    let len = u32::from_le_bytes(lb) as usize;
    if !(16..=max).contains(&len) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("帧长度不合法：{len}")));
    }
    let mut ct = vec![0u8; len];
    r.read_exact(&mut ct)?;
    opener.open(&ct).ok_or_else(|| err(DECRYPT_FAIL))
}

fn is_auth_fail(e: &io::Error) -> bool {
    is_err(e, DECRYPT_FAIL)
}

fn keep_old(old_age: Duration, old_nonce_c: &[u8; 32], new_nonce_c: &[u8; 32]) -> bool {
    old_age < TIE_WINDOW && old_nonce_c > new_nonce_c
}

fn other_peer_busy(old_id: u64, new_id: u64, old_idle: Duration) -> bool {
    old_id != 0 && new_id != 0 && old_id != new_id && old_idle < ALIVE_WINDOW
}

fn adopt_layout(cur_rev: u64, cur: &Layout, theirs: &Layout, rev: u64, my_id: u64, peer_id: u64) -> bool {
    rev > cur_rev || (rev == cur_rev && cur != theirs && peer_id != 0 && my_id < peer_id)
}

/// 多机 2D 画布 LWW 裁决：rev 大的赢；rev 相同内容不同时，node_id 字典序小的一方采用对方（确定性收敛）。
fn adopt_canvas(
    cur_rev: u64,
    cur_nodes: &BTreeMap<String, NodePos>,
    rev: u64,
    theirs: &BTreeMap<String, NodePos>,
    my_node_id: &str,
    peer_node_id: &str,
    my_id: u64,
    peer_id: u64,
) -> bool {
    if rev != cur_rev {
        return rev > cur_rev;
    }
    if cur_nodes == theirs {
        return false;
    }
    if !my_node_id.is_empty() && !peer_node_id.is_empty() && my_node_id != peer_node_id {
        my_node_id < peer_node_id
    } else {
        peer_id != 0 && my_id < peer_id
    }
}

fn layout_sane(l: &Layout, rev: u64, now_ms: u64) -> bool {
    rev <= now_ms.saturating_add(MAX_REV_AHEAD)
        && l.offset.unsigned_abs() <= proto::MAX_COORD as u32
        && l.scale.is_finite()
        && l.scale > 0.0
        && l.scale < 1000.0
}

fn sanitize_canvas(nodes: &BTreeMap<String, NodePos>, rev: u64, now_ms: u64) -> Option<BTreeMap<String, NodePos>> {
    if rev > now_ms.saturating_add(MAX_REV_AHEAD) || nodes.len() > 32 {
        return None;
    }
    let mut clean = BTreeMap::new();
    for (k, v) in nodes {
        let id = proto::sanitize_node_id(k);
        if id.is_empty() || !v.sane() {
            return None;
        }
        clean.insert(id, NodePos { x: v.x, y: v.y, scale: v.clean_scale() });
    }
    Some(clean)
}

fn self_blocked(map: &mut HashMap<String, Instant>, peer: &str, now: Instant) -> bool {
    match map.get(peer) {
        Some(&until) if now < until => true,
        Some(_) => {
            map.remove(peer);
            false
        }
        None => false,
    }
}

fn show_notice(has_session: bool, no_peer_cfg: bool, known_ip: bool) -> bool {
    !has_session && (no_peer_cfg || known_ip)
}

fn peer_literal_ip(peer: &str) -> Option<IpAddr> {
    let p = peer.trim();
    if let Ok(sa) = p.parse::<SocketAddr>() {
        return Some(sa.ip());
    }
    p.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(p).parse().ok()
}

fn move_route(udp_bound: bool, udp_live: bool) -> (bool, bool) {
    (udp_bound, !(udp_bound && udp_live))
}

/// 链路优先级：USB 线（2）> 局域网（1）> 蓝牙兜底（0）。
fn transport_tier(cable: bool, bt: bool) -> u8 {
    if cable {
        2
    } else if bt {
        0
    } else {
        1
    }
}

fn clip_limit(c: &ClipCfg, format: u32) -> Option<usize> {
    if !c.enabled {
        None
    } else if format == crate::clip::CF_UNICODETEXT {
        Some((c.max_text_kb as usize * 1024 + 1) * 2)
    } else if c.images {
        Some(c.max_image_mb as usize * 1024 * 1024)
    } else {
        None
    }
}

fn per_datagram_err(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::Interrupted)
        || matches!(e.raw_os_error(), Some(10040 | 10054))
}

fn resolve_peer(peer: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let p = peer.trim();
    if let Ok(sa) = p.parse::<SocketAddr>() {
        return Ok(vec![sa]);
    }
    let bare = p.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(p);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let (host, port) = match p.rsplit_once(':') {
        Some((h, ps)) if !h.contains(':') => {
            (h, ps.parse::<u16>().map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "端口不对"))?)
        }
        _ => (p, port),
    };
    Ok((host, port).to_socket_addrs()?.collect())
}

// ---------------------------------------------------------------- 认证前的防护（纯逻辑）

#[derive(Default)]
struct Admission {
    per_ip: HashMap<IpAddr, u8>,
    total: usize,
}

impl Admission {
    fn admit(&mut self, ip: IpAddr, reserved: bool) -> bool {
        let n = self.per_ip.get(&ip).copied().unwrap_or(0);
        let (max, reserved) = if ip.is_loopback() { (MAX_PENDING_LOOPBACK, true) } else { (MAX_PENDING_PER_IP, reserved) };
        if n >= max || (self.total >= MAX_PENDING_HANDSHAKES && !reserved) {
            return false;
        }
        self.per_ip.insert(ip, n + 1);
        self.total += 1;
        true
    }

    fn release(&mut self, ip: IpAddr) {
        if let Some(n) = self.per_ip.get_mut(&ip) {
            *n -= 1;
            if *n == 0 {
                self.per_ip.remove(&ip);
            }
            self.total -= 1;
        }
    }
}

struct SentNc {
    nc: [u8; 32],
    at: Instant,
    hit: bool,
}

#[derive(Default)]
struct SentNonces(VecDeque<SentNc>);

impl SentNonces {
    fn remember(&mut self, nc: [u8; 32], now: Instant) {
        self.0.retain(|x| now.saturating_duration_since(x.at) < SENT_NC_KEEP);
        if self.0.len() >= SENT_NC_MAX {
            self.0.pop_front();
        }
        self.0.push_back(SentNc { nc, at: now, hit: false });
    }

    fn reflected(&mut self, nc: &[u8; 32], now: Instant) -> bool {
        match self.0.iter_mut().find(|x| x.nc == *nc && now.saturating_duration_since(x.at) < SENT_NC_KEEP) {
            Some(x) => {
                x.hit = true;
                true
            }
            None => false,
        }
    }

    fn hit(&self, nc: &[u8; 32]) -> bool {
        self.0.iter().any(|x| x.nc == *nc && x.hit)
    }
}

// ---------------------------------------------------------------- 鼠标位置（纯逻辑）

struct LastMove {
    sid: u64,
    mv: UdpMsg,
    at: Instant,
    repaired: bool,
}

impl LastMove {
    fn due(&self, now: Instant, tick: bool) -> bool {
        let age = now.saturating_duration_since(self.at);
        age < REPAIR_FOR && ((!self.repaired && age >= REPAIR_AFTER) || tick)
    }
}

#[derive(Default)]
struct Mover {
    pending: Option<UdpMsg>,
    sent: Option<Instant>,
    last: Option<LastMove>,
    gap: Option<Duration>,
}

impl Mover {
    fn gap(&self) -> Duration {
        self.gap.unwrap_or(MOVE_GAP)
    }

    fn set_gap(&mut self, gap: Duration) {
        self.gap = Some(gap);
    }

    fn push(&mut self, m: UdpMsg) {
        self.pending = Some(m);
    }

    fn wake(&self) -> Option<Instant> {
        if self.pending.is_some() {
            return Some(self.sent.map_or_else(Instant::now, |t| t + self.gap()));
        }
        self.last.as_ref().filter(|l| !l.repaired).map(|l| l.at + REPAIR_AFTER)
    }

    fn poll(&mut self, now: Instant, tick: bool, sid: u64) -> Option<UdpMsg> {
        if self.last.as_ref().is_some_and(|l| l.sid != sid || now.saturating_duration_since(l.at) >= REPAIR_FOR) {
            self.last = None;
        }
        if let Some(m) = self.pending {
            if self.sent.is_some_and(|t| now < t + self.gap()) {
                return None;
            }
            self.pending = None;
            self.sent = Some(now);
            self.last = Some(LastMove { sid, mv: m, at: now, repaired: false });
            return Some(m);
        }
        let l = self.last.as_mut()?;
        if l.due(now, tick) {
            l.repaired = true;
            self.sent = Some(now);
            return Some(l.mv);
        }
        None
    }
}

/// 鼠标靠近边界或刚跨屏时的短脉冲 UDP 预热器（把对端无线网卡从省电模式提前叫醒）。
struct WarmPulse {
    last_start: Instant,
    next: Option<Instant>,
    step: usize,
}

impl WarmPulse {
    fn trigger(map: &mut HashMap<String, WarmPulse>, target: &str, now: Instant) -> bool {
        if let Some(w) = map.get_mut(target) {
            if now.saturating_duration_since(w.last_start) < WARM_MIN_GAP {
                return false;
            }
            w.last_start = now;
            w.next = Some(now + WARM_GAPS[0]);
            w.step = 0;
            return true;
        }
        map.insert(
            target.to_string(),
            WarmPulse { last_start: now, next: Some(now + WARM_GAPS[0]), step: 0 },
        );
        true
    }

    fn wake(&self) -> Option<Instant> {
        self.next
    }

    fn poll(&mut self, now: Instant) -> bool {
        let Some(t) = self.next else { return false };
        if now < t {
            return false;
        }
        self.step += 1;
        self.next = WARM_GAPS.get(self.step).map(|&g| now + g);
        true
    }
}

// ---------------------------------------------------------------- 会话

impl Session {
    fn send_plain(&self, plain: &[u8]) -> io::Result<()> {
        let mut tx = lock(&self.tx);
        let TcpTx { stream, sealer } = &mut *tx;
        let r = write_frame(stream, sealer, plain);
        if let Err(e) = &r {
            if e.kind() != io::ErrorKind::InvalidInput {
                self.close();
            }
        }
        r
    }

    fn close(&self) {
        {
            let mut q = lock(&self.tq);
            q.quit = true;
            q.clear();
        }
        self.tq_cv.notify_all();
        let _ = self.ctl.shutdown(Shutdown::Both);
    }

    fn enqueue_msg(&self, m: Msg) {
        lock(&self.tq).push_msg(m);
        self.tq_cv.notify_one();
    }

    fn enqueue_move(&self, epoch: u32, seq: u32, x: i32, y: i32) {
        lock(&self.tq).push_move(epoch, seq, x, y);
        self.tq_cv.notify_one();
    }

    fn enqueue_stream(self: &Arc<Self>, format: u32, raw_len: u32, data: StreamRx) {
        let w = Arc::downgrade(self);
        data.set_waker(Arc::new(move || {
            if let Some(s) = w.upgrade() {
                drop(lock(&s.tq));
                s.tq_cv.notify_one();
            }
        }));
        lock(&self.tq).push_stream(format, raw_len, data);
        self.tq_cv.notify_one();
    }

    fn cancel_clip(&self) {
        lock(&self.tq).drop_img();
        self.tq_cv.notify_one();
    }

    fn send_udp(&self, sock: &UdpSocket, m: &UdpMsg) {
        let Some(addr) = lock(&self.udp_peer).addr else { return };
        let Some(pkt) = lock(&self.udp_tx).seal(&m.encode()) else { return };
        let _ = sock.send_to(&pkt, addr);
    }

    fn udp_live(&self) -> bool {
        lock(&self.udp_peer).live(Instant::now())
    }

    fn caps(&self) -> u32 {
        self.caps.load(Ordering::Acquire)
    }

    fn name(&self) -> String {
        lock(&self.peer_name).clone()
    }

    /// 供 gossip 广播给其它节点的可达地址列表（优先使用对端 TCP 源 IP + 对端 listen_port，其次 Hello.lan_ips）。
    fn advertise_addrs(&self) -> Vec<String> {
        let port = self.listen_port.load(Ordering::Acquire);
        if port == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        if !self.cable && !self.bt && self.peer.ip().is_ipv4() {
            let a = SocketAddr::new(self.peer.ip(), port).to_string();
            out.push(a);
        }
        for ip_s in lock(&self.peer_lan_ips).iter() {
            if let Ok(ip) = ip_s.parse::<Ipv4Addr>() {
                let a = SocketAddr::new(IpAddr::V4(ip), port).to_string();
                if !out.contains(&a) {
                    out.push(a);
                }
            }
        }
        out.truncate(8);
        out
    }

    /// 每会话独立 TCP 写线程：阻塞写 TCP，绝不拖慢其它对端。
    fn run_tcp(self: Arc<Self>, net: Arc<Net>) {
        crate::sys::boost_thread(false);
        let mut img_id = u32::from_le_bytes([crypto::random32()[0], 0, 0, 0]);
        let mut next_chunk = Instant::now();
        loop {
            // 仅在 UDP 不通（鼠标回落走 TCP）且鼠标正在移动时对图片分片限速；UDP 正常时全速发完图片，避免对端按下 Ctrl+V 时还没传到
            let need_pace = || net.mouse_active() && !self.udp_live();
            let allow_chunk;
            {
                let mut q = lock(&self.tq);
                loop {
                    if q.quit {
                        return;
                    }
                    let now = Instant::now();
                    let paced = now < next_chunk && need_pace();
                    if q.has_msgs() {
                        allow_chunk = !paced;
                        break;
                    }
                    if q.has_work() {
                        if paced {
                            q = self.tq_cv.wait_timeout(q, next_chunk - now).unwrap_or_else(|e| e.into_inner()).0;
                            continue;
                        }
                        allow_chunk = true;
                        break;
                    }
                    q = self.tq_cv.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            }
            let (frames, chunk) = lock(&self.tq).take_batch_paced(self.id, &mut img_id, allow_chunk);
            if chunk > 0 && need_pace() {
                next_chunk = Instant::now() + Duration::from_secs_f64(chunk as f64 / PACE_BPS);
            }
            for f in frames {
                if let Err(e) = self.send_plain(&f) {
                    if e.kind() == io::ErrorKind::InvalidInput {
                        crate::log!("丢弃过大的消息（{} 字节）", f.len());
                        continue;
                    }
                    crate::log!("向 {} 发送失败：{e}", self.peer);
                    lock(&self.tq).clear();
                    return;
                }
            }
        }
    }
}

fn layout_msg(cfg: &Config) -> Msg {
    let l = cfg.layout.layout;
    Msg::Layout { side: l.side, offset: l.offset, scale: l.scale, rev: cfg.layout.rev }
}

pub fn share_msg(cfg: &Config) -> Msg {
    Msg::Share { mouse: cfg.share.mouse, kbd: cfg.share.keyboard, rev: cfg.share.rev }
}

pub fn canvas_msg(cfg: &Config) -> Msg {
    Msg::Canvas { rev: cfg.canvas.rev, nodes: cfg.canvas.nodes.clone() }
}

fn on_off(b: bool) -> &'static str {
    if b { "开" } else { "关" }
}

fn adopt_share(cur: &config::ShareCfg, mouse: bool, kbd: bool, rev: u64, my_id: u64, peer_id: u64) -> bool {
    rev > cur.rev || (rev == cur.rev && (cur.mouse, cur.keyboard) != (mouse, kbd) && peer_id != 0 && my_id < peer_id)
}

struct RxDeskCache {
    node_id: String,
    name: String,
    desk: Desk,
    dpis: Vec<u32>,
    orientations: Vec<u16>,
    hidden_monitors: Vec<crate::geom::Rect>,
    hidden_dpis: Vec<u32>,
    hidden_orientations: Vec<u16>,
    addr: String,
}

#[derive(Default)]
struct RxState {
    clip: ClipRx,
    clip_seen: u64,
    desk: Option<RxDeskCache>,
    desk_at: Option<Instant>,
    layout: Option<(Layout, u64)>,
    layout_at: Option<Instant>,
    canvas: Option<(u64, BTreeMap<String, NodePos>)>,
    canvas_at: Option<Instant>,
}

impl Net {
    fn all_sessions(&self) -> Vec<SessionHandle> {
        lock(&self.sessions).values().cloned().collect()
    }

    fn session_by_id(&self, node_id: &str) -> Option<SessionHandle> {
        lock(&self.sessions).get(node_id).cloned()
    }

    fn session_by_sid(&self, sid: u64) -> Option<SessionHandle> {
        let nid = lock(&self.sid_index).get(&sid).cloned()?;
        lock(&self.sessions).get(&nid).filter(|s| s.id == sid).cloned()
    }

    fn has_any_session(&self) -> bool {
        !lock(&self.sessions).is_empty()
    }

    fn is_current(&self, s: &Session) -> bool {
        lock(&self.sessions).get(&s.node_id).is_some_and(|c| c.id == s.id)
    }

    #[cfg(test)]
    fn current(&self) -> Option<SessionHandle> {
        let g = lock(&self.sessions);
        let mut keys: Vec<&String> = g.keys().collect();
        keys.sort();
        keys.first().and_then(|k| g.get(*k).cloned())
    }

    fn note_err(&self, msg: String) {
        {
            let mut last = lock(&self.last_err);
            if *last == msg {
                return;
            }
            last.clone_from(&msg);
        }
        crate::log!("{msg}");
        self.hub.set_status(|s| s.last_error = msg);
    }

    fn clear_err(&self) {
        lock(&self.last_err).clear();
    }

    fn log_ip(&self, ip: IpAddr, kind: &'static str, msg: String, status: bool) {
        {
            let mut m = lock(&self.ip_log);
            let now = Instant::now();
            if m.get(&(ip, kind)).is_some_and(|t| now.duration_since(*t) < IP_LOG_EVERY) {
                return;
            }
            if m.len() >= 256 {
                m.retain(|_, t| now.duration_since(*t) < IP_LOG_EVERY);
            }
            m.insert((ip, kind), now);
        }
        crate::log!("{msg}");
        if status {
            self.hub.set_status(|s| s.last_error = msg);
        }
    }

    fn configured_addrs(cfg: &Config) -> Vec<String> {
        let mut out: Vec<String> = cfg
            .peers
            .iter()
            .map(|p| p.addr.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect();
        let legacy = cfg.peer.trim();
        if !legacy.is_empty() && !out.iter().any(|a| a == legacy) {
            out.insert(0, legacy.to_string());
        }
        out
    }

    fn known_ip(&self, ip: IpAddr, cfg: &Config) -> bool {
        if Self::configured_addrs(cfg).iter().any(|p| peer_literal_ip(p) == Some(ip)) {
            return true;
        }
        if lock(&self.peer_ips).contains(&ip) || lock(&self.last_ok).contains(&ip) {
            return true;
        }
        lock(&self.discovered)
            .values()
            .flat_map(|d| d.addrs.iter())
            .any(|a| peer_literal_ip(a) == Some(ip))
    }

    fn peer_notice(&self, ip: IpAddr, kind: &'static str, msg: String) {
        let cfg = self.hub.cfg();
        let no_cfg = Self::configured_addrs(&cfg).is_empty();
        let show = show_notice(self.has_any_session(), no_cfg, self.known_ip(ip, &cfg));
        self.log_ip(ip, kind, msg, show);
    }

    fn psk(&self, cfg: &Config) -> Option<[u8; 32]> {
        match cfg.key_bytes() {
            Some(k) => {
                self.key_warned.store(false, Ordering::Relaxed);
                Some(k)
            }
            None => {
                if !self.key_warned.swap(true, Ordering::Relaxed) {
                    crate::log!("配置里的密钥无效（需要 64 个十六进制字符），不连接");
                    self.hub.set_status(|s| s.last_error = "密钥无效".into());
                }
                None
            }
        }
    }

    fn advertised_lan_ips(&self) -> Vec<String> {
        if self.opts.bind_ip.is_loopback() {
            vec![self.opts.bind_ip.to_string()]
        } else {
            local_lan_ips()
        }
    }

    fn hello(&self, cfg: &Config) -> Msg {
        let udp_port = self.udp.get().and_then(|u| u.local_addr().ok()).map(|a| a.port()).unwrap_or(cfg.port);
        let (desk, dpis, orientations, hidden_monitors, hidden_dpis, hidden_orientations) =
            crate::sys::active_monitors_full(&cfg.hidden_monitors);
        Msg::Hello {
            ver: PROTO_VERSION,
            name: cfg.name.clone(),
            monitors: desk.monitors,
            udp_port,
            id: self.opts.id,
            dpis,
            caps: proto::CAPS,
            num: cfg.num,
            app: crate::update::VERSION.into(),
            node_id: cfg.node_id.clone(),
            listen_port: cfg.port,
            lan_ips: self.advertised_lan_ips(),
            hidden_monitors,
            hidden_dpis,
            orientations,
            hidden_orientations,
        }
    }

    fn settle_num(&self, theirs: u8, peer_id: u64) {
        let cfg = self.hub.cfg();
        let n = config::resolve_num(cfg.num, theirs, cfg.layout.layout.side, self.opts.id, peer_id);
        if n == cfg.num {
            return;
        }
        crate::log!("本机编号定为 {n}（对方报 {theirs}）");
        if let Err(e) = config::update(&cfg, |c| c.num = n) {
            crate::log!("保存编号失败：{e}");
        }
    }

    /// 握手初始只发 v0.1.5 兼容消息（Hello / Layout / Share）；Canvas 与 Peers 在读取对方 Hello 确认 CAP_MULTI 后再发。
    fn send_hello<W: Write>(&self, w: &mut W, tx: &mut Sealer, cfg: &Config) -> io::Result<()> {
        write_frame(w, tx, &proto::encode_msg(&self.hello(cfg)))?;
        write_frame(w, tx, &proto::encode_msg(&layout_msg(cfg)))?;
        write_frame(w, tx, &proto::encode_msg(&share_msg(cfg)))
    }

    fn self_detected(&self, peer: &str) {
        lock(&self.self_addrs).insert(peer.to_string(), Instant::now() + SELF_BACKOFF);
        self.note_err(ERR_SELF.into());
    }

    fn handshake_failed(&self, e: &io::Error, peer: SocketAddr, dialed: Option<&str>, my_nc: &[u8; 32]) {
        let ip = peer.ip();
        match dialed {
            Some(p) => {
                if lock(&self.sent_nc).hit(my_nc) {
                    self.self_detected(p);
                } else if is_err(e, ERR_OLD) {
                    self.note_err(ERR_OLD.into());
                } else if is_closed(e) {
                    self.note_err(format!("与 {peer} 握手失败：对方断开了连接（若对方是旧版本，请两台都更新）"));
                } else {
                    self.note_err(format!("与 {peer} 握手失败：{e}"));
                }
            }
            None => {
                if is_err(e, ERR_REFLECT) {
                    #[cfg(test)]
                    self.stats.reflect_rejects.fetch_add(1, Ordering::Relaxed);
                    self.log_ip(ip, "self", format!("{ip} 发来的握手是本机刚发出的（连到了自己），拒绝"), false);
                } else if is_err(e, ERR_OLD) {
                    self.peer_notice(ip, "old", ERR_OLD.into());
                } else {
                    self.log_ip(ip, "hs", format!("{ip} 入站握手失败：{e}"), false);
                }
            }
        }
    }

    /// 检测到克隆配置（对方与本机 `node_id` 相同但进程 `instance_id` 不同）：小 ID 一方自动重生成 `node_id` 并重连。
    fn handle_cloned_node_id(&self, old_id: &str, peer_id: u64) {
        if self.opts.id < peer_id {
            let new_id = config::new_node_id();
            crate::log!("检测到重复 node_id={old_id}（疑似复制了配置文件），自动重生成为 {new_id} 并重连");
            let new_cfg = {
                let mut c = self.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
                c.node_id = new_id.clone();
                if let Some(pos) = c.canvas.nodes.remove(old_id) {
                    c.canvas.nodes.insert(new_id.clone(), pos);
                    c.canvas.rev = config::now_ms().max(c.canvas.rev + 1);
                }
                if c.audio.target == old_id {
                    c.audio.target = new_id.clone();
                }
                if c.audio.last_target == old_id {
                    c.audio.last_target = new_id.clone();
                }
                c.clone()
            };
            if self.opts.persist {
                let old_owned = old_id.to_string();
                let new_owned = new_id.clone();
                let _ = config::update(&new_cfg, move |c| {
                    c.node_id = new_owned.clone();
                    if let Some(pos) = c.canvas.nodes.remove(&old_owned) {
                        c.canvas.nodes.insert(new_owned.clone(), pos);
                    }
                    if c.audio.target == old_owned {
                        c.audio.target = new_owned.clone();
                    }
                    if c.audio.last_target == old_owned {
                        c.audio.last_target = new_owned.clone();
                    }
                });
            }
            self.hub.to_input(ToInput::Config(Box::new(new_cfg)));
            for s in self.all_sessions() {
                self.end_session(&s, "重生成本机 node_id，重新连接");
            }
            self.wake_dialer();
        } else {
            crate::log!("检测到重复 node_id={old_id}，拒绝本次握手等待对方自动重生成");
        }
    }

    fn establish(
        self: &Arc<Self>,
        mut stream: TcpStream,
        dialed: Option<&str>,
        dial_source: &str,
        pre: Option<[u8; 4]>,
    ) -> Option<(SessionHandle, TcpStream, Opener, Msg)> {
        let client = dialed.is_some();
        let cfg = self.hub.cfg();
        let psk = self.psk(&cfg)?;
        let peer = stream.peer_addr().ok()?;
        let ip = peer.ip();
        let via_cable = self.opts.cable.as_ref().is_some_and(|c| c.owns(peer));
        let via_bt = !via_cable && self.opts.bt.as_ref().is_some_and(|b| b.owns(peer));
        let _ = stream.set_nodelay(true);
        set_sndbuf(&stream, TCP_SNDBUF);

        let mut dl = Deadline { s: &mut stream, until: Instant::now() + HANDSHAKE_TIMEOUT };
        let my_nc = crypto::random32();
        let seen = |nc: &[u8; 32]| lock(&self.sent_nc).reflected(nc, Instant::now());
        let role = if client {
            lock(&self.sent_nc).remember(my_nc, Instant::now());
            Role::Client(my_nc)
        } else {
            Role::Server(&seen)
        };
        let ch = match handshake_pre(&mut dl, &psk, role, pre) {
            Ok(c) => c,
            Err(e) => {
                self.handshake_failed(&e, peer, dialed, &my_nc);
                return None;
            }
        };
        let Chans { nonce_c, mut tx, mut rx, utx, urx, atx, arx, ticket } = ch;
        if client {
            if let Err(e) = self.send_hello(&mut dl, &mut tx, &cfg) {
                self.note_err(format!("向 {peer} 发送 Hello 失败：{e}"));
                return None;
            }
        }
        let first = match read_frame(&mut dl, &mut rx, MAX_FIRST_FRAME) {
            Ok(p) => p,
            Err(e) if is_auth_fail(&e) => {
                self.peer_notice(ip, "auth", format!("与 {ip} 认证失败：两边的配对密钥不一致"));
                return None;
            }
            Err(e) if client && is_closed(&e) => {
                self.log_ip(
                    ip,
                    "auth",
                    format!("与 {ip} 认证失败：对方断开了连接（多半是两边的配对密钥不一致）"),
                    !self.has_any_session(),
                );
                return None;
            }
            Err(e) => {
                self.log_ip(ip, "hello", format!("等待 {ip} 的 Hello 失败：{e}"), false);
                return None;
            }
        };
        let hello = match proto::decode_frame(&first) {
            Some(Frame::Msg(m @ Msg::Hello { .. })) => m,
            _ => {
                self.log_ip(ip, "first", format!("{ip} 的第一帧不是 Hello，断开"), false);
                return None;
            }
        };
        let Msg::Hello {
            ver,
            udp_port,
            id: peer_id,
            caps: peer_caps,
            node_id: raw_node_id,
            listen_port: peer_listen_port,
            lan_ips: peer_lan_ips,
            name: peer_name_raw,
            ..
        } = &hello
        else {
            return None;
        };
        if *ver != PROTO_VERSION {
            self.note_err(format!("对方协议版本 {ver} 与本机 {PROTO_VERSION} 不同，请两边升级到同一版本"));
            return None;
        }
        if *peer_id == self.opts.id {
            match dialed {
                Some(p) => self.self_detected(p),
                None => self.note_err(ERR_SELF.into()),
            }
            return None;
        }
        let clean_nid = proto::sanitize_node_id(raw_node_id);
        let node_id = if clean_nid.is_empty() {
            format!("legacy:{ip}")
        } else {
            clean_nid.clone()
        };
        if !clean_nid.is_empty() && !cfg.node_id.is_empty() && node_id == cfg.node_id {
            // 服务端若不负责重生成，仍须回发 Hello 让客户端读到重复 node_id 与本机 id，从而客户端自动重生成
            if !client && self.opts.id >= *peer_id {
                let _ = write_frame(&mut dl, &mut tx, &proto::encode_msg(&self.hello(&cfg)));
            }
            self.handle_cloned_node_id(&cfg.node_id, *peer_id);
            return None;
        }
        if !client {
            if let Err(e) = self.send_hello(&mut dl, &mut tx, &cfg) {
                self.log_ip(ip, "send", format!("向 {ip} 发送 Hello 失败：{e}"), false);
                return None;
            }
        }
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        let ctl = stream.try_clone().ok()?;
        let wstream = stream.try_clone().ok()?;
        let is_configured = dial_source == "configured"
            || cfg.peers.iter().any(|p| p.node_id == node_id || (!via_cable && !via_bt && peer_literal_ip(&p.addr) == Some(ip)))
            || (!via_cable && !via_bt && peer_literal_ip(&cfg.peer) == Some(ip));
        if is_configured {
            // 用户显式在配置中添加了该地址：若此前曾被加入静音名单，自动解封
            let unblocked = {
                let mut c = self.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
                let p = c.port;
                c.unblock_peer(&node_id, dialed.unwrap_or(""), p).is_some()
            };
            if unblocked && self.opts.persist {
                let c2 = self.hub.cfg();
                let nid2 = node_id.clone();
                let d_addr = dialed.unwrap_or("").to_string();
                let _ = config::update(&c2, move |d| {
                    let p = d.port;
                    d.unblock_peer(&nid2, &d_addr, p);
                });
            }
        } else if cfg.is_peer_blocked(&node_id, if via_cable || via_bt { None } else { Some(ip) }, cfg.port) {
            self.log_ip(ip, "blocked", format!("已拦截手动断开设备 {ip}({node_id}) 的自动重连"), false);
            return None;
        }
        let source = if is_configured {
            "configured"
        } else if dial_source == "discovered" || lock(&self.discovered).contains_key(&node_id) {
            "discovered"
        } else {
            "inbound"
        };
        let effective_listen = if *peer_listen_port > 0 { *peer_listen_port } else if client { peer.port() } else { cfg.port };
        let sess = Arc::new(Session {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            node_id: node_id.clone(),
            source: source.to_string(),
            dialed_addr: dialed.unwrap_or("").to_string(),
            started: Instant::now(),
            nonce_c,
            peer,
            peer_id: *peer_id,
            cable: via_cable,
            bt: via_bt,
            sig: CfgSig::of(&cfg),
            caps: AtomicU32::new(*peer_caps),
            listen_port: AtomicU16::new(effective_listen),
            peer_name: Mutex::new(proto::sanitize_name(peer_name_raw.clone())),
            peer_desk: Mutex::new(Desk::default()),
            peer_lan_ips: Mutex::new(peer_lan_ips.clone()),
            last_rx: Mutex::new(RxClock { at: Instant::now(), staled: false, homed: false }),
            last_ping_hi_ms: AtomicU64::new(0),
            udp_warned: AtomicBool::new(false),
            ctl,
            tx: Mutex::new(TcpTx { stream: wstream, sealer: tx }),
            tq: Mutex::new(OutQueue::default()),
            tq_cv: Condvar::new(),
            udp_tx: Mutex::new(utx),
            udp_rx: Mutex::new(urx),
            udp_peer: Mutex::new(UdpPeer { addr: Some(SocketAddr::new(ip, *udp_port)), ..Default::default() }),
            audio_tx: Mutex::new(atx),
            audio_rx: Mutex::new(arx),
            file_ticket: ticket,
            client,
        });
        if let Err(why) = self.install(&sess) {
            self.log_ip(ip, "yield", format!("与 {ip}({node_id}) 的新连接被拒：{why}"), false);
            sess.close();
            return None;
        }
        if via_bt
            && let Some(bt) = &self.opts.bt
            && let Some(mac) = bt.peer_bt_addr(peer)
        {
            bt.remember_node(mac, &node_id);
        }
        self.clear_err();
        let via = if via_cable { "，经 USB 线" } else if via_bt { "，经蓝牙兜底" } else { "" };
        crate::log!("已连接 {peer}（node_id={node_id}，{}{via}）", if client { "主动" } else { "被动" });
        Some((sess, stream, rx, hello))
    }

    fn install(self: &Arc<Self>, new: &SessionHandle) -> Result<(), String> {
        let mut upgraded_from_bt = false;
        {
            let mut sessions = lock(&self.sessions);
            let mut sid_index = lock(&self.sid_index);
            if let Some(old) = sessions.get(&new.node_id) {
                let new_tier = transport_tier(new.cable, new.bt);
                let old_tier = transport_tier(old.cable, old.bt);
                if new_tier < old_tier {
                    return Err("已有更优链路（局域网/USB 线）".into());
                }
                let upgrade_wins = new_tier > old_tier;
                if !upgrade_wins
                    && old.peer.ip() != new.peer.ip()
                    && other_peer_busy(old.peer_id, new.peer_id, lock(&old.last_rx).at.elapsed())
                {
                    return Err(format!("同 node_id 已在 {} 上活跃", old.peer.ip()));
                }
                if !upgrade_wins && keep_old(old.started.elapsed(), &old.nonce_c, &new.nonce_c) {
                    return Err("让位给已有连接".into());
                }
                upgraded_from_bt = old.bt && !new.bt;
                if let Some(a) = &self.opts.audio {
                    a.session_down(old.id);
                }
                sid_index.remove(&old.id);
                old.close();
            } else if sessions.len() >= MAX_PEERS {
                return Err(format!("已达最大连接数（{MAX_PEERS}）"));
            }
            let replaced = sessions.insert(new.node_id.clone(), new.clone()).is_some();
            sid_index.insert(new.id, new.node_id.clone());
            self.hub.to_desktop(ToDesktop::ClipForget);
            self.injector.begin_session(new.id, new.node_id.clone());
            if !new.bt {
                crate::files::session_up(crate::files::SessInfo {
                    sid: new.id,
                    node_id: new.node_id.clone(),
                    client: new.client,
                    peer: new.peer,
                    cable: new.cable,
                    peer_id: new.peer_id,
                    ticket: new.file_ticket,
                });
            }
            if replaced {
                if upgraded_from_bt {
                    crate::log!("对端 {} 局域网/有线已恢复，从蓝牙兜底切回", new.node_id);
                } else {
                    crate::log!("对端 {} 新连接替换旧连接", new.node_id);
                }
                self.hub.to_input(ToInput::PeerDown { node_id: new.node_id.clone() });
            }
        }
        {
            let mut ok = lock(&self.last_ok);
            if !ok.contains(&new.peer.ip()) {
                if ok.len() >= 16 {
                    ok.remove(0);
                }
                ok.push(new.peer.ip());
            }
        }
        if !new.dialed_addr.is_empty() {
            lock(&self.self_addrs).remove(&new.dialed_addr);
            lock(&self.dial_backoff).remove(&new.dialed_addr);
        }
        lock(&self.dial_backoff).remove(&new.node_id);
        let s2 = new.clone();
        let n2 = self.clone();
        if !spawn_named(&format!("net-tcp-{}", new.id), move || s2.run_tcp(n2)) {
            self.end_session(new, "创建发送线程失败");
            return Err("创建发送线程失败".into());
        }
        Ok(())
    }

    fn end_session(&self, sess: &Session, why: &str) {
        sess.close();
        {
            let mut sessions = lock(&self.sessions);
            if !sessions.get(&sess.node_id).is_some_and(|c| c.id == sess.id) {
                return;
            }
            sessions.remove(&sess.node_id);
            lock(&self.sid_index).remove(&sess.id);
            crate::log!("与 {}({}) 的连接断开：{why}", sess.peer, sess.node_id);
            if let Some(a) = &self.opts.audio {
                a.session_down(sess.id);
            }
            self.injector.end_session(sess.id);
            self.hub.to_input(ToInput::PeerDown { node_id: sess.node_id.clone() });
            crate::files::session_down(&sess.node_id, sess.id);
            self.hub.set_status(|s| {
                s.peers.remove(&sess.node_id);
                s.refresh_summary(None);
            });
        }
        self.broadcast_peers_gossip();
        self.wake_dialer();
    }

    /// 把当前已连接的所有 `CAP_MULTI` 对端广播给每个 `CAP_MULTI` 对端（排除对方自己）。
    fn broadcast_peers_gossip(&self) {
        let sessions = self.all_sessions();
        let multi: Vec<SessionHandle> = sessions.into_iter().filter(|s| s.caps() & CAP_MULTI != 0).collect();
        if multi.len() < 2 {
            return;
        }
        for dst in &multi {
            let peers: Vec<PeerGossip> = multi
                .iter()
                .filter(|src| src.node_id != dst.node_id)
                .filter_map(|src| {
                    let addrs = src.advertise_addrs();
                    if addrs.is_empty() {
                        return None;
                    }
                    Some(PeerGossip { node_id: src.node_id.clone(), name: src.name(), addrs })
                })
                .collect();
            if !peers.is_empty() {
                dst.enqueue_msg(Msg::Peers { peers });
            }
        }
    }

    fn run_reader(&self, sess: SessionHandle, mut stream: TcpStream, mut opener: Opener, first: Msg) {
        crate::sys::boost_thread(false);
        let mut st = RxState { clip_seen: self.clip_gen.load(Ordering::Relaxed), ..Default::default() };
        self.handle(&sess, first, &mut st);
        self.flush(&mut st, false);
        let why = loop {
            let plain = match read_frame(&mut stream, &mut opener, MAX_FRAME) {
                Ok(p) => p,
                Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {
                    break "超过 6 秒没有收到数据".to_string();
                }
                Err(e) => break e.to_string(),
            };
            if !self.is_current(&sess) {
                break "已被新连接替换".to_string();
            }
            {
                let mut c = lock(&sess.last_rx);
                c.at = Instant::now();
                c.staled = false;
                c.homed = false;
            }
            let g = self.clip_gen.load(Ordering::Relaxed);
            if g != st.clip_seen {
                st.clip_seen = g;
                st.clip.reset();
            }
            match proto::decode_frame(&plain) {
                Some(Frame::Msg(m)) => self.handle(&sess, m, &mut st),
                Some(Frame::Chunk { id, offset, data }) => st.clip.chunk(id, offset, data),
                Some(Frame::End { id, total }) => {
                    if let Some(blob) = st.clip.end(id, total) {
                        crate::log!("收到 {} 的剪贴板数据（格式 {}）", sess.node_id, blob.format);
                        self.hub.to_desktop(ToDesktop::ClipData {
                            from_id: sess.node_id.clone(),
                            from_name: sess.name(),
                            blob,
                        });
                    }
                }
                Some(Frame::Abort { id }) => st.clip.abort(id),
                None => crate::log!("忽略无法解析的帧（{} 字节）", plain.len()),
            }
            drop(plain);
            st.clip.expire(Instant::now());
            if std::mem::take(&mut st.clip.lost) {
                self.clip_lost(&sess);
            }
            self.flush(&mut st, false);
        };
        self.flush(&mut st, true);
        self.end_session(&sess, &why);
    }

    fn handle(&self, sess: &Session, m: Msg, st: &mut RxState) {
        match m {
            Msg::Hello {
                ver,
                name,
                monitors,
                udp_port,
                dpis,
                caps,
                num,
                app,
                listen_port,
                lan_ips,
                hidden_monitors,
                hidden_dpis,
                orientations,
                hidden_orientations,
                ..
            } => {
                if ver != PROTO_VERSION {
                    crate::log!("对方协议版本 {ver} 与本机 {PROTO_VERSION} 不同");
                }
                sess.caps.store(caps, Ordering::Release);
                if listen_port > 0 {
                    sess.listen_port.store(listen_port, Ordering::Release);
                }
                if !lan_ips.is_empty() {
                    *lock(&sess.peer_lan_ips) = lan_ips;
                }
                let name = proto::sanitize_name(name);
                *lock(&sess.peer_name) = name.clone();
                let n_in = monitors.len();
                let (monitors, dpis, orientations) = proto::sanitize_desk_orient(monitors, dpis, orientations);
                let (hidden_monitors, hidden_dpis, hidden_orientations) =
                    proto::sanitize_desk_orient(hidden_monitors, hidden_dpis, hidden_orientations);
                if monitors.len() != n_in {
                    crate::log!("对方报来 {n_in} 块显示器，有效的 {} 块", monitors.len());
                }
                let desk = Desk::new(monitors.clone());
                *lock(&sess.peer_desk) = desk.clone();
                let addr_str = if sess.cable {
                    CABLE_ADDR.to_string()
                } else if sess.bt {
                    BT_ADDR.to_string()
                } else {
                    sess.peer.to_string()
                };
                let eff_listen = sess.listen_port.load(Ordering::Acquire);
                let dial_addr = if sess.cable {
                    CABLE_ADDR.to_string()
                } else if sess.bt {
                    BT_ADDR.to_string()
                } else if eff_listen > 0 {
                    SocketAddr::new(sess.peer.ip(), eff_listen).to_string()
                } else {
                    sess.peer.to_string()
                };
                if self.opts.persist {
                    if caps & CAP_MULTI == 0 && lock(&self.sessions).len() <= 1 {
                        self.settle_num(num, sess.peer_id);
                    }
                    st.desk = Some(RxDeskCache {
                        node_id: sess.node_id.clone(),
                        name: name.clone(),
                        desk: desk.clone(),
                        dpis: dpis.clone(),
                        orientations: orientations.clone(),
                        hidden_monitors: hidden_monitors.clone(),
                        hidden_dpis: hidden_dpis.clone(),
                        hidden_orientations: hidden_orientations.clone(),
                        addr: dial_addr.clone(),
                    });
                }
                {
                    let mut u = lock(&sess.udp_peer);
                    if !u.learned {
                        u.addr = Some(SocketAddr::new(sess.peer.ip(), udp_port));
                    }
                }
                let udp_down = !sess.cable && !sess.bt && self.udp.get().is_none();
                let app = proto::sanitize_name(app);
                // 确保本机画布包含本机和该对端的默认落位（不自增 rev，允许远端更高 rev 覆盖）
                self.ensure_canvas_entry(sess, &desk);
                // 若该对端对应 config.peers 中尚未绑定 node_id 的条目，回填 node_id 与 name；同时迁移 addr:<ip> 单机暂停标记
                self.bind_configured_peer_meta(sess, &name);
                let rt = PeerRuntime {
                    id: sess.node_id.clone(),
                    sid: sess.id,
                    name: name.clone(),
                    addr: addr_str,
                    dial_addr,
                    connected: true,
                    via_usb: sess.cable,
                    source: sess.source.clone(),
                    caps,
                    app_version: app,
                    monitors,
                    dpis,
                    orientations,
                    hidden_monitors,
                    hidden_dpis,
                    hidden_orientations,
                    monitors_known: !desk.is_empty(),
                    client: sess.client,
                    last_error: if udp_down { ERR_UDP_DOWN.into() } else { String::new() },
                };
                self.hub.set_status(|s| {
                    s.peers.insert(sess.node_id.clone(), rt);
                    if udp_down {
                        s.last_error = ERR_UDP_DOWN.into();
                    } else if s.last_error != ERR_UDP_DOWN {
                        s.last_error.clear();
                    }
                    s.refresh_summary(None);
                });
                let cur_cfg = self.hub.cfg();
                let peer_paused = cur_cfg.is_peer_paused(&sess.node_id, &sess.dialed_addr);
                let pause_rev = cur_cfg.peer_pause_rev(&sess.node_id);
                if let Some(a) = &self.opts.audio {
                    let g = lock(&self.sessions);
                    if g.get(&sess.node_id).is_some_and(|c| c.id == sess.id) {
                        a.session_up(sess.id, &sess.node_id, caps, sess.peer_id, &name);
                        if peer_paused {
                            a.notify_pause_changed();
                        }
                    }
                }
                self.hub.to_input(ToInput::PeerUp { node_id: sess.node_id.clone(), name, desk, caps });
                if peer_paused {
                    self.hub.to_input(ToInput::PeerPause { node_id: sess.node_id.clone(), paused: true });
                }
                if caps & CAP_PEER_PAUSE != 0 && (peer_paused || pause_rev > 0) {
                    sess.enqueue_msg(Msg::PeerPause { paused: peer_paused, rev: pause_rev });
                }
                if caps & CAP_MULTI != 0 {
                    if cur_cfg.canvas.rev > 0 || !cur_cfg.canvas.nodes.is_empty() {
                        sess.enqueue_msg(canvas_msg(&cur_cfg));
                    }
                    self.broadcast_peers_gossip();
                }
            }
            Msg::Peers { peers } => self.on_peers_gossip(sess, peers),
            Msg::Canvas { rev, nodes } => self.apply_canvas(sess, rev, nodes, st),
            Msg::Layout { side, offset, scale, rev } => self.apply_layout(sess, Layout { side, offset, scale }, rev, st),
            Msg::Enter { epoch, x, y, prev } => self.injector.enter_from(sess.id, epoch, x, y, prev),
            Msg::Leave { epoch } => self.injector.leave(sess.id, epoch),
            Msg::Button { epoch, x, y, button, down } => self.injector.button(sess.id, epoch, x, y, button, down),
            Msg::Wheel { epoch, x, y, delta, horizontal } => self.injector.wheel(sess.id, epoch, x, y, delta, horizontal),
            Msg::Key { epoch, scan, ext, vk, down } => {
                INPUT_AT.store(mono_ms(), Ordering::Relaxed);
                self.injector.key(sess.id, epoch, scan, ext, vk, down)
            }
            Msg::Move { epoch, seq, x, y } => {
                self.mark_mouse();
                #[cfg(test)]
                self.stats.tcp_moves.fetch_add(1, Ordering::Relaxed);
                self.injector.moved(sess.id, epoch, seq, x, y, 0)
            }
            Msg::Yield { epoch } => self.hub.to_input(ToInput::Yield { node_id: sess.node_id.clone(), epoch }),
            Msg::Active { epoch } => self.hub.to_input(ToInput::PeerActive { node_id: sess.node_id.clone(), epoch }),
            Msg::KbdEnter { epoch, prev } => self.injector.kbd_enter_from(sess.id, epoch, prev),
            Msg::KbdLeave { epoch } => self.injector.kbd_leave(sess.id, epoch),
            Msg::ClipForget => self.hub.to_desktop(ToDesktop::PeerForget),
            Msg::ClipNote { kind, detail } => {
                let status = self.hub.status();
                let cfg = self.hub.cfg();
                if cfg.clipboard.enabled && !status.paused && !cfg.is_peer_paused(&sess.node_id, &sess.dialed_addr) {
                    use crate::island::{DETAIL_MAX, Kind, Note, clean};
                    let n = Note { who: sess.name(), kind: Kind::from_code(kind), detail: clean(&detail, DETAIL_MAX), ok: false };
                    self.hub.to_desktop(ToDesktop::Note(n));
                }
            }
            Msg::ClipText { text } => {
                let cfg = self.hub.cfg();
                let c = &cfg.clipboard;
                if cfg.is_peer_paused(&sess.node_id, &sess.dialed_addr) {
                    self.hub.to_desktop(ToDesktop::ClipForget);
                    return;
                }
                if c.enabled
                    && !self.hub.status().paused
                    && text.len() <= c.max_text_kb as usize * 1024
                {
                    self.hub.to_desktop(ToDesktop::ClipText {
                        from_id: sess.node_id.clone(),
                        from_name: sess.name(),
                        text,
                    });
                } else {
                    self.clip_lost(sess);
                }
            }
            Msg::ClipStart { id, format, raw_len } => {
                let cfg = self.hub.cfg();
                if cfg.is_peer_paused(&sess.node_id, &sess.dialed_addr) {
                    st.clip.reset();
                    self.hub.to_desktop(ToDesktop::ClipForget);
                    return;
                }
                if self.hub.status().paused {
                    st.clip.reset();
                    self.clip_lost(sess);
                    return;
                }
                match clip_limit(&cfg.clipboard, format) {
                    Some(max) => {
                        if let Err(e) = st.clip.start(id, format, raw_len, max) {
                            crate::log!("忽略对方的剪贴板数据（格式 {format}，{raw_len} 字节，{e}）");
                            self.clip_lost(sess);
                        }
                    }
                    None => {
                        st.clip.reset();
                        self.clip_lost(sess);
                    }
                }
            }
            Msg::Ping { t } => {
                sess.enqueue_msg(Msg::Pong { t });
                if !sess.cable && !sess.bt {
                    let now = mono_ms();
                    let prev = sess.last_ping_hi_ms.load(Ordering::Relaxed);
                    if prev == 0 || now.saturating_sub(prev) >= PING_HI_MIN_GAP_MS {
                        sess.last_ping_hi_ms.store(now, Ordering::Relaxed);
                        self.send_udp(sess, &UdpMsg::Hi);
                    }
                }
            }
            Msg::Rename { name } => self.hub.to_desktop(ToDesktop::Rename(name)),
            Msg::KbdTip => self.hub.to_desktop(ToDesktop::KbdTipGone),
            Msg::Update { version } => crate::update::peer_asks(version),
            Msg::UpdTip { version } => self.hub.to_desktop(ToDesktop::UpdTipSeen(proto::sanitize_name(version))),
            Msg::Audio { mode, rev } => {
                if let Some(a) = &self.opts.audio {
                    a.peer_mode(sess.id, &sess.node_id, sess.peer_id, mode, rev);
                }
            }
            Msg::AudioRoute { target, rev } => {
                if let Some(a) = &self.opts.audio {
                    a.peer_route(sess.id, &sess.node_id, sess.peer_id, target, rev);
                }
            }
            Msg::Share { mouse, kbd, rev } => self.apply_share(sess, mouse, kbd, rev),
            Msg::AudioAck { playing } => {
                if let Some(a) = &self.opts.audio {
                    a.peer_ack(sess.id, playing);
                }
            }
            Msg::Pong { .. } => {}
            Msg::ClipFiles { mid, count, bytes, tops, dirs, top, digest } => {
                let cfg = self.hub.cfg();
                if cfg.is_peer_paused(&sess.node_id, &sess.dialed_addr) {
                    self.hub.to_desktop(ToDesktop::ClipForget);
                    return;
                }
                if self.hub.status().paused {
                    self.clip_lost(sess);
                    return;
                }
                let summary =
                    crate::files::Summary { mid, count, bytes, tops, dirs, top: proto::sanitize_name(top), digest };
                self.hub.to_desktop(ToDesktop::ClipFiles {
                    from_id: sess.node_id.clone(),
                    from_name: sess.name(),
                    summary,
                });
            }
            Msg::FileDial => crate::files::dial_asked(&sess.node_id, sess.id),
            Msg::PeerPause { paused, rev } => self.apply_peer_pause(sess, paused, rev),
            Msg::SetMonitorHidden { key, hidden, restore_all } => {
                self.hub.to_desktop(ToDesktop::SetMonitorHidden { key, hidden, restore_all });
            }
            Msg::SetMonitorOrientation { key, orientation, revert_after_ms } => {
                self.hub.to_desktop(ToDesktop::SetMonitorOrientation { key, orientation, revert_after_ms });
            }
            Msg::ConfirmMonitorOrientation { keep } => {
                self.hub.to_desktop(ToDesktop::ConfirmMonitorOrientation { keep });
            }
            m @ Msg::Calibrate { .. } => {
                self.hub.to_desktop(ToDesktop::Calibrate {
                    from_id: sess.node_id.clone(),
                    from_name: sess.name(),
                    msg: m,
                });
            }
            Msg::CalibrateLocal { axis } => {
                self.hub.to_desktop(ToDesktop::CalibrateLocal { axis });
            }
        }
    }

    fn apply_peer_pause(&self, sess: &Session, paused: bool, rev: u64) {
        if rev > config::now_ms().saturating_add(MAX_REV_AHEAD) {
            crate::log!("忽略对端 {} 不合理的单机暂停版本 {rev}", sess.node_id);
            return;
        }
        let (adopted, reply, new_cfg) = {
            let mut c = self.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
            let cur_paused = c.is_peer_paused(&sess.node_id, &sess.dialed_addr);
            let cur_rev = c.peer_pause_rev(&sess.node_id);
            let my_nid = c.node_id.as_str();
            let win = rev > cur_rev
                || (rev == cur_rev
                    && cur_paused != paused
                    && ((!my_nid.is_empty() && !sess.node_id.is_empty() && my_nid < sess.node_id.as_str())
                        || (sess.peer_id != 0 && self.opts.id < sess.peer_id)));
            if !win {
                let rep = (cur_paused != paused).then_some(Msg::PeerPause { paused: cur_paused, rev: cur_rev });
                (false, rep, None)
            } else {
                c.set_peer_paused(&sess.node_id, &sess.dialed_addr, paused, rev);
                (true, None, Some(c.clone()))
            }
        };
        if !adopted {
            if let Some(m) = reply {
                sess.enqueue_msg(m);
            }
            return;
        }
        let Some(cfg) = new_cfg else { return };
        crate::log!("采用对端 {} 的单机暂停状态：{}（rev {rev}）", sess.node_id, if paused { "已暂停" } else { "已继续" });
        if self.opts.persist {
            let nid = sess.node_id.clone();
            let _ = config::update(&cfg, move |d| {
                if d.peer_pause_rev(&nid) <= rev {
                    d.set_peer_paused(&nid, "", paused, rev);
                }
            });
        }
        if paused {
            self.injector.evict_peer(&sess.node_id);
        } else {
            self.hub.to_desktop(ToDesktop::ClipForget);
        }
        self.hub.to_input(ToInput::PeerPause { node_id: sess.node_id.clone(), paused });
        if let Some(a) = &self.opts.audio {
            a.notify_pause_changed();
        }
        self.hub.to_desktop(ToDesktop::Status);
    }

    fn bind_configured_peer_meta(&self, sess: &Session, name: &str) {
        if sess.node_id.starts_with("legacy:") {
            return;
        }
        let updated = {
            let mut c = self.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
            let mut hit = false;
            for p in &mut c.peers {
                let matched = p.node_id == sess.node_id
                    || (p.node_id.is_empty()
                        && ((!sess.dialed_addr.is_empty() && p.addr.trim() == sess.dialed_addr)
                            || peer_literal_ip(&p.addr) == Some(sess.peer.ip())));
                if matched && (p.node_id != sess.node_id || p.name != name) {
                    p.node_id = sess.node_id.clone();
                    p.name = name.to_string();
                    hit = true;
                }
            }
            if !sess.dialed_addr.is_empty() {
                let addr_key = format!("addr:{}", sess.dialed_addr);
                if c.paused_peers.remove(&addr_key) {
                    c.paused_peers.insert(sess.node_id.clone());
                    if let Some(r) = c.paused_peer_revs.remove(&addr_key) {
                        c.paused_peer_revs.insert(sess.node_id.clone(), r);
                    }
                    hit = true;
                }
            }
            hit.then(|| c.clone())
        };
        if let Some(cfg) = updated
            && self.opts.persist
        {
            let peers = cfg.peers.clone();
            let paused_peers = cfg.paused_peers.clone();
            let paused_revs = cfg.paused_peer_revs.clone();
            let _ = config::update(&cfg, move |d| {
                for p in &mut d.peers {
                    if let Some(src) = peers.iter().find(|x| x.addr.trim() == p.addr.trim()) {
                        if !src.node_id.is_empty() {
                            p.node_id = src.node_id.clone();
                        }
                        if !src.name.is_empty() {
                            p.name = src.name.clone();
                        }
                    }
                }
                d.paused_peers = paused_peers;
                d.paused_peer_revs = paused_revs;
            });
        }
    }

    /// 确保本机与新连入对端在 `hub.cfg.canvas.nodes` 中都有坐标（不改 rev，供自动布局和输入状态机使用）。
    fn ensure_canvas_entry(&self, sess: &Session, peer_desk: &Desk) {
        let local_desk = crate::sys::active_monitors(&self.hub.cfg().hidden_monitors);
        let peer_desks: HashMap<String, Desk> = self
            .all_sessions()
            .into_iter()
            .map(|s| (s.node_id.clone(), lock(&s.peer_desk).clone()))
            .collect();
        let new_cfg = {
            let mut c = self.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
            if c.node_id.is_empty() {
                return;
            }
            let mut changed = false;
            let my_id = c.node_id.clone();
            if !c.canvas.nodes.contains_key(&my_id) {
                c.canvas.nodes.insert(my_id.clone(), NodePos::default());
                changed = true;
            }
            // 已有正式画布（canvas.rev > 0）且对端支持 CAP_MULTI 时，不在 Hello 阶段静默改写本地 nodes
            // （避免同 rev 下的分叉）；由即将交换的 Msg::Canvas 由新节点自落位并递增 rev 统一同步全网。
            let allow_local_place = c.canvas.rev == 0 || (sess.caps() & CAP_MULTI == 0);
            if allow_local_place && !c.canvas.nodes.contains_key(&sess.node_id) && !peer_desk.is_empty() {
                let local_pos = c.canvas.nodes.get(&my_id).copied().unwrap_or_default();
                let pos = if c.canvas.nodes.len() == 1 && c.canvas.rev == 0 {
                    crate::geom::layout_to_peer_pos(&local_desk, peer_desk, &c.layout.layout, local_pos)
                } else {
                    let mut all_desks = peer_desks.clone();
                    all_desks.insert(my_id.clone(), local_desk.clone());
                    crate::geom::auto_place_node(&c.canvas.nodes, &all_desks, 1920)
                };
                c.canvas.nodes.insert(sess.node_id.clone(), pos);
                changed = true;
            }
            changed.then(|| c.clone())
        };
        if let Some(cfg) = new_cfg {
            self.hub.to_input(ToInput::Config(Box::new(cfg)));
        }
    }

    fn on_peers_gossip(&self, _sess: &Session, peers: Vec<PeerGossip>) {
        let cfg = self.hub.cfg();
        let my_id = cfg.node_id.as_str();
        let my_ips = self.advertised_lan_ips();
        let my_port = cfg.port;
        let now = Instant::now();
        let mut added_new = false;
        {
            let mut disc = lock(&self.discovered);
            disc.retain(|_, d| now.saturating_duration_since(d.last_seen) < GOSSIP_TTL);
            for p in peers.into_iter().take(MAX_DISCOVERED) {
                let nid = proto::sanitize_node_id(&p.node_id);
                if nid.is_empty() || nid == my_id || cfg.is_peer_blocked(&nid, None, my_port) {
                    continue;
                }
                let mut addrs: Vec<String> = Vec::new();
                for a in p.addrs.into_iter().take(8) {
                    let Ok(sa) = a.trim().parse::<SocketAddr>() else { continue };
                    if !sa.is_ipv4() {
                        continue;
                    }
                    // 跳过指向本机自身监听地址的条目
                    if sa.port() == my_port && (sa.ip().is_loopback() && self.opts.bind_ip.is_loopback() || my_ips.contains(&sa.ip().to_string())) {
                        continue;
                    }
                    let s = sa.to_string();
                    if !addrs.contains(&s) {
                        addrs.push(s);
                    }
                }
                if addrs.is_empty() {
                    continue;
                }
                let name = proto::sanitize_name(p.name);
                if let Some(existing) = disc.get_mut(&nid) {
                    existing.name = name;
                    existing.addrs = addrs;
                    existing.last_seen = now;
                } else if disc.len() < MAX_DISCOVERED {
                    disc.insert(nid, DiscoveredPeer { name, addrs, first_seen: now, last_seen: now });
                    added_new = true;
                }
            }
        }
        if added_new {
            self.wake_dialer();
        }
    }

    /// 处理多机 2D 画布 LWW 同步：采纳后转发给其它多机节点并桥接给旧版节点；若缺少本机则自动落位并自增 rev 广播。
    fn apply_canvas(&self, sess: &Session, rev: u64, nodes: BTreeMap<String, NodePos>, st: &mut RxState) {
        let Some(mut clean) = sanitize_canvas(&nodes, rev, config::now_ms()) else {
            crate::log!("忽略对端 {} 不合理的画布（rev {rev}）", sess.node_id);
            return;
        };
        let local_desk = crate::sys::active_monitors(&self.hub.cfg().hidden_monitors);
        let peer_desks: HashMap<String, Desk> = self
            .all_sessions()
            .into_iter()
            .map(|s| (s.node_id.clone(), lock(&s.peer_desk).clone()))
            .collect();
        let mut final_rev = rev;
        let mut auto_placed_self = false;
        let (adopted, reply, new_cfg) = {
            let mut c = self.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
            let my_id = c.node_id.clone();
            if !adopt_canvas(c.canvas.rev, &c.canvas.nodes, rev, &clean, &my_id, &sess.node_id, self.opts.id, sess.peer_id) {
                let rep = (c.canvas.nodes != clean).then(|| canvas_msg(&c));
                (false, rep, None)
            } else {
                if !my_id.is_empty() && !clean.contains_key(&my_id) {
                    let pos = if clean.is_empty() {
                        NodePos::default()
                    } else {
                        crate::geom::auto_place_node(&clean, &peer_desks, 1920)
                    };
                    clean.insert(my_id.clone(), pos);
                    final_rev = config::now_ms().max(rev.saturating_add(1));
                    auto_placed_self = true;
                }
                c.canvas = CanvasCfg { rev: final_rev, nodes: clean.clone() };
                // 将主对端相对位置镜像回旧版 layout 字段，保持 2-PC UI/状态兼容
                if let Some(&lp) = c.canvas.nodes.get(&my_id) {
                    let mut peer_ids: Vec<&String> = peer_desks.keys().collect();
                    peer_ids.sort();
                    if let Some(pid) = peer_ids.first()
                        && let Some(&pp) = c.canvas.nodes.get(*pid)
                        && let Some(pd) = peer_desks.get(*pid)
                        && !pd.is_empty()
                    {
                        c.layout.layout = crate::geom::canvas_to_layout(&local_desk, lp, pd, pp);
                        c.layout.rev = c.layout.rev.max(final_rev);
                    }
                }
                (true, None, Some(c.clone()))
            }
        };
        if !adopted {
            if let Some(m) = reply {
                sess.enqueue_msg(m);
            }
            return;
        }
        let Some(cfg) = new_cfg else { return };
        crate::log!("采用对端 {} 的多机画布（rev {final_rev}，{} 台）", sess.node_id, cfg.canvas.nodes.len());
        if self.opts.persist {
            st.canvas = Some((final_rev, cfg.canvas.nodes.clone()));
            st.layout = Some((cfg.layout.layout, cfg.layout.rev));
        }
        // 中继给其它多机对端（若本机刚自动落位，也回发给来源对端），并桥接给旧版 2-PC 对端
        let msg = canvas_msg(&cfg);
        let lp = cfg.canvas.nodes.get(&cfg.node_id).copied().unwrap_or_default();
        for other in self.all_sessions() {
            if !auto_placed_self && other.node_id == sess.node_id {
                continue;
            }
            if other.caps() & CAP_MULTI != 0 {
                other.enqueue_msg(msg.clone());
            } else if let Some(&pp) = cfg.canvas.nodes.get(&other.node_id) {
                let pd = lock(&other.peer_desk).clone();
                if !pd.is_empty() {
                    let lay = crate::geom::canvas_to_layout(&local_desk, lp, &pd, pp);
                    other.enqueue_msg(Msg::Layout { side: lay.side, offset: lay.offset, scale: lay.scale, rev: final_rev });
                }
            }
        }
        self.hub.to_input(ToInput::Config(Box::new(cfg)));
        self.hub.to_desktop(ToDesktop::Status);
    }

    /// 处理旧版 `Msg::Layout`：镜像后采用，并同步更新 `canvas.nodes[sess.node_id]`；
    /// 仅对无 `CAP_MULTI` 的旧版对端推进 `canvas.rev` 并向其它多机节点中继 `Canvas`，
    /// 避免新加入的多机节点在收到 `Msg::Canvas` 前被握手伴随的 `Msg::Layout` 抬高 `canvas.rev` 而误覆盖已有集群画布。
    fn apply_layout(&self, sess: &Session, theirs: Layout, rev: u64, st: &mut RxState) {
        if !layout_sane(&theirs, rev, config::now_ms()) {
            crate::log!("忽略对方不合理的排布（rev {rev}，错开 {}，缩放 {}）", theirs.offset, theirs.scale);
            return;
        }
        let is_multi_peer = sess.caps() & CAP_MULTI != 0;
        let mine = theirs.mirrored();
        let local_desk = crate::sys::active_monitors(&self.hub.cfg().hidden_monitors);
        let peer_desk = lock(&sess.peer_desk).clone();
        let new_cfg = {
            let mut c = self.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
            if (is_multi_peer && c.canvas.rev > 0) || rev < c.canvas.rev {
                return;
            }
            if !adopt_layout(c.layout.rev, &c.layout.layout, &mine, rev, self.opts.id, sess.peer_id) {
                return;
            }
            c.layout.layout = mine;
            c.layout.rev = rev;
            if !c.node_id.is_empty() && !peer_desk.is_empty() {
                let my_id = c.node_id.clone();
                let lp = *c.canvas.nodes.entry(my_id).or_default();
                let pp = crate::geom::layout_to_peer_pos(&local_desk, &peer_desk, &mine, lp);
                c.canvas.nodes.insert(sess.node_id.clone(), pp);
                if !is_multi_peer {
                    c.canvas.rev = c.canvas.rev.max(rev);
                }
            }
            c.clone()
        };
        crate::log!("采用对方 {} 的排布（rev {rev}）：对方在本机{}，错开 {}", sess.node_id, mine.side.label_zh(), mine.offset);
        if self.opts.persist {
            st.layout = Some((mine, rev));
            if !is_multi_peer {
                st.canvas = Some((new_cfg.canvas.rev, new_cfg.canvas.nodes.clone()));
            }
        }
        if !is_multi_peer {
            let cmsg = canvas_msg(&new_cfg);
            for other in self.all_sessions() {
                if other.node_id != sess.node_id && other.caps() & CAP_MULTI != 0 {
                    other.enqueue_msg(cmsg.clone());
                }
            }
        }
        self.hub.to_input(ToInput::Config(Box::new(new_cfg)));
    }

    fn apply_share(&self, sess: &Session, mouse: bool, kbd: bool, rev: u64) {
        if rev > config::now_ms().saturating_add(MAX_REV_AHEAD) {
            crate::log!("忽略对方不合理的开关版本 {rev}");
            return;
        }
        let new_cfg = {
            let mut c = self.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
            if !adopt_share(&c.share, mouse, kbd, rev, self.opts.id, sess.peer_id) {
                if (c.share.mouse, c.share.keyboard) != (mouse, kbd) {
                    let m = share_msg(&c);
                    drop(c);
                    sess.enqueue_msg(m);
                }
                return;
            }
            c.share = config::ShareCfg { mouse, keyboard: kbd, rev };
            c.clone()
        };
        crate::log!("采用对方 {} 的开关：鼠标{} 键盘{}", sess.node_id, on_off(mouse), on_off(kbd));
        if self.opts.persist {
            let r = config::update(&new_cfg, |c| {
                if c.share.rev <= rev {
                    c.share = config::ShareCfg { mouse, keyboard: kbd, rev };
                }
            });
            if let Err(e) = r {
                crate::log!("保存配置失败：{e}");
            }
        }
        let smsg = share_msg(&new_cfg);
        for other in self.all_sessions() {
            if other.node_id != sess.node_id && other.caps() & CAP_SHARE != 0 {
                other.enqueue_msg(smsg.clone());
            }
        }
        self.hub.to_input(ToInput::Config(Box::new(new_cfg)));
        self.hub.to_desktop(ToDesktop::Status);
    }

    fn flush(&self, st: &mut RxState, force: bool) {
        let now = Instant::now();
        let due = |at: Option<Instant>| force || at.is_none_or(|t| now.saturating_duration_since(t) >= PERSIST_EVERY);
        if st.desk.is_some() && due(st.desk_at) {
            if let Some(d) = st.desk.take() {
                config::save_peer_cache_entry(
                    &d.node_id,
                    config::CachedPeer {
                        name: d.name.clone(),
                        monitors: d.desk.monitors.clone(),
                        dpis: d.dpis.clone(),
                        orientations: d.orientations,
                        hidden_monitors: d.hidden_monitors,
                        hidden_dpis: d.hidden_dpis,
                        hidden_orientations: d.hidden_orientations,
                        last_addr: d.addr,
                    },
                );
                // 保持旧版 peer.json 更新（兼容设置页/离线回退）
                config::save_peer_desk(&d.name, &d.desk, &d.dpis);
                st.desk_at = Some(now);
            }
        }
        if st.layout.is_some() && due(st.layout_at) {
            if let Some((mine, rev)) = st.layout.take() {
                let r = config::update(&self.hub.cfg(), move |c| {
                    if c.layout.rev <= rev {
                        c.layout.layout = mine;
                        c.layout.rev = rev;
                    }
                });
                if let Err(e) = r {
                    crate::log!("保存配置失败：{e}");
                }
                st.layout_at = Some(now);
            }
        }
        if st.canvas.is_some() && due(st.canvas_at) {
            if let Some((rev, nodes)) = st.canvas.take() {
                let r = config::update(&self.hub.cfg(), move |c| {
                    if c.canvas.rev <= rev {
                        c.canvas.rev = rev;
                        c.canvas.nodes = nodes.clone();
                    }
                });
                if let Err(e) = r {
                    crate::log!("保存配置失败：{e}");
                }
                st.canvas_at = Some(now);
            }
        }
    }

    // ------------------------------------------------------------ 线程

    fn run_listener(self: Arc<Self>) {
        let port = self.hub.cfg().port;
        let listener = loop {
            match TcpListener::bind((self.opts.bind_ip, port)) {
                Ok(l) => break l,
                Err(e) => {
                    self.note_err(format!("TCP 端口 {port} 监听失败：{e}"));
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
        };
        crate::log!("监听端口 {port}");
        for conn in listener.incoming() {
            let stream = match conn {
                Ok(s) => s,
                Err(e) => {
                    crate::log!("accept 失败：{e}");
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            let Ok(peer) = stream.peer_addr() else { continue };
            let ip = peer.ip();
            let cfg = self.hub.cfg();
            let reserved = self.known_ip(ip, &cfg);
            if !lock(&self.admit).admit(ip, reserved) {
                continue;
            }
            let me = self.clone();
            let ok = spawn_named("net-conn", move || {
                let mut stream = stream;
                let mut m = [0u8; 4];
                let got = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).is_ok() && stream.read_exact(&mut m).is_ok();
                if got && &m == proto::FILE_MAGIC {
                    crate::files::accept(stream, m);
                    lock(&me.admit).release(ip);
                    return;
                }
                let est = if got { me.establish(stream, None, "inbound", Some(m)) } else { None };
                lock(&me.admit).release(ip);
                if let Some((sess, s, opener, first)) = est {
                    me.run_reader(sess, s, opener, first);
                }
            });
            if !ok {
                lock(&self.admit).release(ip);
            }
        }
    }

    fn wake_dialer(&self) {
        *lock(&self.dial_wake) = true;
        self.dial_cv.notify_all();
    }

    fn dial_one(self: &Arc<Self>, addr: SocketAddr, dialed: &str, source: &str) -> bool {
        match TcpStream::connect_timeout(&addr, DIAL_TIMEOUT) {
            Ok(s) => {
                let Some((sess, s, opener, first)) = self.establish(s, Some(dialed), source, None) else { return false };
                let me = self.clone();
                let sess2 = sess.clone();
                if !spawn_named("net-conn", move || me.run_reader(sess, s, opener, first)) {
                    self.end_session(&sess2, "创建线程失败");
                }
                true
            }
            Err(e) => {
                if !self.has_any_session() {
                    self.note_err(format!("连接 {addr} 失败：{e}"));
                } else {
                    crate::log!("连接 {addr} 失败：{e}");
                }
                false
            }
        }
    }

    fn want_upgrade(&self, cur: &Session) -> bool {
        if cur.cable || cur.peer_id == 0 || self.opts.id < cur.peer_id || cur.started.elapsed() < Duration::from_secs(3) {
            return false;
        }
        let st = self.hub.status();
        !(self.mouse_active() || st.driving || st.driven)
    }

    fn record_backoff_capped(&self, key: &str, max_secs: u64) {
        let mut m = lock(&self.dial_backoff);
        let entry = m.entry(key.to_string()).or_insert((0, Instant::now()));
        entry.0 = entry.0.saturating_add(1);
        let secs = (2u64 << (entry.0 - 1).min(4)).min(max_secs);
        let delay = if self.opts.dial_every < Duration::from_secs(1) {
            self.opts.dial_every
        } else {
            Duration::from_secs(secs)
        };
        entry.1 = Instant::now() + delay;
    }

    fn record_backoff(&self, key: &str) {
        self.record_backoff_capped(key, 30);
    }

    fn in_backoff(&self, key: &str, now: Instant) -> bool {
        lock(&self.dial_backoff).get(key).is_some_and(|(_, until)| now < *until)
    }

    fn has_backoff(&self, key: &str) -> bool {
        lock(&self.dial_backoff).contains_key(key)
    }

    fn spawn_bt_dial(self: &Arc<Self>, bt: Arc<crate::bt::Bt>, peer: crate::bt::PeerBt) {
        let key = format!("bt:{}", crate::bt::format_mac(peer.addr));
        {
            let mut d = lock(&self.dialing);
            if !d.insert(key.clone()) {
                return;
            }
        }
        let me = self.clone();
        let key2 = key.clone();
        let ok = spawn_named("net-bt-dial", move || {
            let mut connected = false;
            match bt.connect(peer.addr, BT_DIAL_TIMEOUT) {
                Ok(s) => {
                    if let Some((sess, s, opener, first)) = me.establish(s, Some(BT_ADDR), "bt", None) {
                        let me2 = me.clone();
                        let sess2 = sess.clone();
                        if !spawn_named("net-conn", move || me2.run_reader(sess, s, opener, first)) {
                            me.end_session(&sess2, "创建线程失败");
                        } else {
                            connected = true;
                        }
                    }
                }
                Err(e) => {
                    crate::log!("蓝牙兜底：连接 {}（{}）失败：{e}", peer.name, crate::bt::format_mac(peer.addr));
                }
            }
            if !connected {
                me.record_backoff(&key);
            } else {
                lock(&me.dial_backoff).remove(&key);
            }
            lock(&me.dialing).remove(&key);
        });
        if !ok {
            lock(&self.dialing).remove(&key2);
        }
    }

    fn spawn_dial_target(self: &Arc<Self>, key: String, addrs: Vec<String>, port: u16, source: &'static str) {
        {
            let mut d = lock(&self.dialing);
            if !d.insert(key.clone()) {
                return;
            }
        }
        let me = self.clone();
        let key2 = key.clone();
        let ok = spawn_named("net-dial", move || {
            let mut connected = false;
            for raw in &addrs {
                if self_blocked(&mut lock(&me.self_addrs), raw, Instant::now()) {
                    continue;
                }
                let resolved = match resolve_peer(raw, port) {
                    Ok(a) => a,
                    Err(e) => {
                        if !me.has_any_session() {
                            me.note_err(format!("对方地址 {raw} 解析失败：{e}"));
                        }
                        continue;
                    }
                };
                let v4: Vec<SocketAddr> = resolved.into_iter().filter(|a| a.is_ipv4()).collect();
                if v4.is_empty() {
                    if !me.has_any_session() {
                        me.note_err(format!("对方地址 {raw} 只有 IPv6，kmlink 只支持 IPv4，请填对方的 IPv4 地址"));
                    }
                    continue;
                }
                {
                    let mut pips = lock(&me.peer_ips);
                    for a in &v4 {
                        if !pips.contains(&a.ip()) {
                            if pips.len() >= 64 {
                                pips.remove(0);
                            }
                            pips.push(a.ip());
                        }
                    }
                }
                for sa in v4 {
                    if me.dial_one(sa, raw, source) {
                        connected = true;
                        break;
                    }
                }
                if connected {
                    break;
                }
            }
            if !connected {
                let on_bt = me.all_sessions().iter().any(|s| s.bt);
                me.record_backoff_capped(&key, if on_bt { BT_LAN_RETRY_MAX_SECS } else { 30 });
                if me.opts.bt.is_some() && !on_bt {
                    me.wake_dialer();
                }
            }
            lock(&me.dialing).remove(&key);
        });
        if !ok {
            lock(&self.dialing).remove(&key2);
        }
    }

    fn run_dialer(self: Arc<Self>) {
        loop {
            let jitter = if self.opts.dial_every >= Duration::from_secs(1) {
                Duration::from_millis(crypto::random32()[0] as u64 * 500 / 256)
            } else {
                Duration::ZERO
            };
            {
                let mut w = lock(&self.dial_wake);
                if !*w {
                    w = self.dial_cv.wait_timeout(w, self.opts.dial_every + jitter).unwrap_or_else(|e| e.into_inner()).0;
                }
                *w = false;
            }
            let cfg = self.hub.cfg();
            if self.psk(&cfg).is_none() {
                continue;
            }
            let sessions = self.all_sessions();
            let has_cable = sessions.iter().any(|s| s.cable);
            let now = Instant::now();
            // 1) USB 线缆（优先连接或平滑升级；若对端在静音名单中则退避不循环重拨）
            if let Some(a) = self.opts.cable.as_ref().and_then(|c| c.dial_addr()) {
                if !has_cable && !self.in_backoff(CABLE_ADDR, now) {
                    if sessions.is_empty() {
                        if self.dial_one(a, CABLE_ADDR, "cable") {
                            continue;
                        } else {
                            self.record_backoff(CABLE_ADDR);
                        }
                    } else if sessions.len() == 1 && self.want_upgrade(&sessions[0]) {
                        crate::log!("USB 线通了，改走线");
                        if !self.dial_one(a, CABLE_ADDR, "cable") {
                            self.record_backoff(CABLE_ADDR);
                        }
                        continue;
                    }
                }
            }
            if sessions.len() >= MAX_PEERS {
                continue;
            }
            // 2) 配置的对端（cfg.peers + 兼容 cfg.peer）
            //    已走蓝牙兜底的对端仍持续探测局域网恢复；局域网已失败且仍未连上的对端触发蓝牙兜底。
            let mut cfg_targets: Vec<(String, String)> = Vec::new(); // (key, addr)
            let mut need_bt_fallback = false;
            for p in &cfg.peers {
                let addr = p.addr.trim();
                if addr.is_empty() {
                    continue;
                }
                let matches_sess = |s: &SessionHandle| {
                    (!p.node_id.is_empty() && s.node_id == p.node_id)
                        || s.dialed_addr == addr
                        || (!s.bt
                            && peer_literal_ip(addr) == Some(s.peer.ip())
                            && (resolve_peer(addr, cfg.port).ok().is_some_and(|v| {
                                v.iter().any(|sa| sa.port() == s.listen_port.load(Ordering::Acquire))
                            })))
                };
                let already_lan = sessions.iter().any(|s| !s.bt && matches_sess(s));
                if already_lan {
                    continue;
                }
                let already_any = sessions.iter().any(matches_sess);
                if !already_any && self.has_backoff(addr) {
                    need_bt_fallback = true;
                }
                if !self.in_backoff(addr, now) {
                    cfg_targets.push((addr.to_string(), addr.to_string()));
                }
            }
            let legacy_peer = cfg.peer.trim();
            if !legacy_peer.is_empty() && !cfg.peers.iter().any(|p| p.addr.trim() == legacy_peer) {
                let already_lan = sessions.iter().any(|s| {
                    !s.bt
                        && (s.dialed_addr == legacy_peer
                            || (peer_literal_ip(legacy_peer) == Some(s.peer.ip())
                                && resolve_peer(legacy_peer, cfg.port).ok().is_some_and(|v| {
                                    v.iter().any(|sa| sa.port() == s.listen_port.load(Ordering::Acquire))
                                })))
                });
                if !already_lan {
                    if sessions.is_empty() && self.has_backoff(legacy_peer) {
                        need_bt_fallback = true;
                    }
                    if !self.in_backoff(legacy_peer, now) {
                        cfg_targets.push((legacy_peer.to_string(), legacy_peer.to_string()));
                    }
                }
            }
            for (key, addr) in cfg_targets {
                self.spawn_dial_target(key, vec![addr], cfg.port, "configured");
            }
            // 3) Gossip 发现的对端（自动补齐全网格）
            let disc_targets: Vec<(String, Vec<String>)> = {
                let mut disc = lock(&self.discovered);
                disc.retain(|_, d| now.saturating_duration_since(d.last_seen) < GOSSIP_TTL);
                let mut out = Vec::new();
                for (nid, d) in disc.iter() {
                    if nid == &cfg.node_id
                        || sessions.iter().any(|s| !s.bt && &s.node_id == nid)
                        || cfg.is_peer_blocked(nid, None, cfg.port)
                    {
                        continue;
                    }
                    // ID 较小的一方立刻拨；较大的一方等 GOSSIP_GRACE 后再补拨（兼容单向防火墙）
                    let my_turn = cfg.node_id.as_str() < nid.as_str()
                        || now.saturating_duration_since(d.first_seen) >= self.opts.gossip_grace;
                    if !my_turn || self.in_backoff(nid, now) {
                        continue;
                    }
                    out.push((nid.clone(), d.addrs.clone()));
                }
                out
            };
            for (nid, addrs) in disc_targets {
                self.spawn_dial_target(nid, addrs, cfg.port, "discovered");
            }
            // 4) 蓝牙兜底：仅当配置的对端局域网连不上且当前未经蓝牙连上时，向已配对电脑发起 RFCOMM 兜底连接
            if need_bt_fallback && let Some(bt) = &self.opts.bt {
                let connected_nodes: HashSet<&str> = sessions.iter().map(|s| s.node_id.as_str()).collect();
                for cand in bt.candidates(&connected_nodes) {
                    let key = format!("bt:{}", crate::bt::format_mac(cand.addr));
                    if !self.in_backoff(&key, now) {
                        self.spawn_bt_dial(bt.clone(), cand);
                    }
                }
            }
        }
    }

    fn run_udp(self: Arc<Self>, port: u16) {
        crate::sys::boost_thread(true);
        let sock = loop {
            if let Some(s) = self.udp.get() {
                break s;
            }
            std::thread::sleep(UDP_RETRY);
            match bind_udp(self.opts.bind_ip, port) {
                Ok(s) => {
                    crate::log!("UDP 端口 {port} 绑定成功");
                    let _ = self.udp.set(s);
                }
                Err(_) => continue,
            }
        };
        let mut buf = [0u8; UDP_BUF];
        let mut fails = 0u32;
        loop {
            let (n, src) = match sock.recv_from(&mut buf) {
                Ok(x) => {
                    fails = 0;
                    x
                }
                Err(e) if per_datagram_err(&e) => continue,
                Err(e) => {
                    fails = fails.saturating_add(1);
                    if fails >= 16 {
                        if fails == 16 {
                            crate::log!("UDP 接收持续出错：{e}");
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    continue;
                }
            };
            self.on_dgram(&buf[..n], Some(src));
        }
    }

    /// 多机 UDP 解密分流：`UdpOpener::open` / `AudioOpener::open` 解密失败时不改任何状态，
    /// 因此先按源 IP 匹配候选会话，再回退遍历全部活跃会话（≤ 8）是完全安全且 O(1) 的。
    fn on_dgram(&self, pkt: &[u8], src: Option<SocketAddr>) {
        let n = pkt.len();
        let audio = crypto::is_audio(pkt);
        let ok_len = if audio {
            (AUDIO_MIN_PKT..=AUDIO_MAX_PKT).contains(&n)
        } else {
            (UDP_MIN_PKT..=UDP_MAX_PKT).contains(&n)
        };
        if !ok_len {
            return;
        }
        let all = self.all_sessions();
        if all.is_empty() {
            return;
        }
        let mut candidates: Vec<SessionHandle> = Vec::with_capacity(all.len());
        match src {
            Some(a) => {
                for s in &all {
                    if !s.cable && s.peer.ip() == a.ip() {
                        candidates.push(s.clone());
                    }
                }
                for s in &all {
                    if !s.cable && s.peer.ip() != a.ip() {
                        candidates.push(s.clone());
                    }
                }
            }
            None => {
                for s in &all {
                    if s.cable {
                        candidates.push(s.clone());
                    }
                }
            }
        }
        let heard = |sess: &Session| {
            let mut u = lock(&sess.udp_peer);
            match src {
                Some(a) => u.heard(a, Instant::now()),
                None => u.heard_cable(Instant::now()),
            }
        };
        if audio {
            let Some(a) = &self.opts.audio else { return };
            let arrive = crate::smooth::now_us() as u32;
            for sess in candidates {
                if let Some(plain) = lock(&sess.audio_rx).open(pkt) {
                    heard(&sess);
                    a.packet(sess.id, &plain, arrive);
                    return;
                }
            }
            return;
        }
        for sess in candidates {
            if let Some(plain) = lock(&sess.udp_rx).open(pkt) {
                heard(&sess);
                if let Some(UdpMsg::Move { epoch, seq, x, y, t }) = UdpMsg::decode(&plain) {
                    self.mark_mouse();
                    #[cfg(test)]
                    self.stats.udp_moves.fetch_add(1, Ordering::Relaxed);
                    self.injector.moved(sess.id, epoch, seq, x, y, t);
                }
                return;
            }
        }
    }

    fn dgram_bound(&self, s: &Session) -> bool {
        if s.bt {
            false
        } else if s.cable {
            self.opts.cable.as_ref().is_some_and(|c| c.ready())
        } else {
            self.udp.get().is_some()
        }
    }

    fn send_audio(&self, sid: u64, plain: &[u8]) -> bool {
        let Some(sess) = self.session_by_sid(sid) else { return false };
        if sess.bt || !sess.udp_live() {
            return false;
        }
        if sess.cable {
            let Some(c) = &self.opts.cable else { return false };
            let Some(pkt) = lock(&sess.audio_tx).seal(plain) else { return false };
            return c.send_dgram(&pkt);
        }
        let Some(sock) = self.udp.get() else { return false };
        let Some(addr) = lock(&sess.udp_peer).addr else { return false };
        let Some(pkt) = lock(&sess.audio_tx).seal(plain) else { return false };
        sock.send_to(&pkt, addr).is_ok()
    }

    fn send_udp(&self, s: &Session, m: &UdpMsg) {
        if s.bt {
            return;
        }
        if s.cable {
            if let Some(c) = &self.opts.cable {
                if let Some(pkt) = lock(&s.udp_tx).seal(&m.encode()) {
                    c.send_dgram(&pkt);
                }
            }
            return;
        }
        if let Some(sock) = self.udp.get() {
            s.send_udp(sock, m);
        }
    }

    fn clip_lost(&self, sess: &Session) {
        self.hub.to_desktop(ToDesktop::ClipForget);
        sess.enqueue_msg(Msg::ClipForget);
    }

    fn mark_mouse(&self) {
        self.mouse_at.store(mono_ms(), Ordering::Relaxed);
        INPUT_AT.store(mono_ms(), Ordering::Relaxed);
    }

    fn mouse_active(&self) -> bool {
        let t = self.mouse_at.load(Ordering::Relaxed);
        t != 0 && mono_ms().saturating_sub(t) < MOUSE_ACTIVE_MS
    }

    fn send_move(&self, s: &Session, m: &UdpMsg) {
        let UdpMsg::Move { epoch, seq, x, y, .. } = *m else { return };
        let (udp, tcp) = move_route(self.dgram_bound(s), s.udp_live());
        if udp {
            self.send_udp(s, m);
        }
        if tcp {
            s.enqueue_move(epoch, seq, x, y);
        }
    }

    fn check_udp(&self, s: &Session) {
        if s.bt {
            return;
        }
        let bound = self.dgram_bound(s);
        let live = s.udp_live();
        if !bound || (!live && s.started.elapsed() >= UDP_GRACE) {
            if !s.udp_warned.swap(true, Ordering::Relaxed) {
                crate::log!("与 {} 的 UDP 不通（本机{}绑定），鼠标移动改走 TCP", s.peer, if bound { "已" } else { "未" });
            }
            self.hub.set_status(|st| {
                if let Some(p) = st.peers.get_mut(&s.node_id) {
                    p.last_error = ERR_UDP_DOWN.into();
                }
                if st.last_error.is_empty() {
                    st.last_error = ERR_UDP_DOWN.into();
                }
            });
        } else if live {
            if s.udp_warned.swap(false, Ordering::Relaxed) {
                crate::log!("与 {} 的 UDP 已恢复，鼠标移动切回 UDP", s.peer);
            }
            self.hub.set_status(|st| {
                if let Some(p) = st.peers.get_mut(&s.node_id)
                    && p.last_error == ERR_UDP_DOWN
                {
                    p.last_error.clear();
                }
                if st.last_error == ERR_UDP_DOWN && st.peers.values().all(|p| p.last_error != ERR_UDP_DOWN) {
                    st.last_error.clear();
                }
            });
        }
    }

    fn check_stale(&self, s: &Session, now: Instant) {
        let mut c = lock(&s.last_rx);
        if !c.staled && now.saturating_duration_since(c.at) >= STALE_AFTER {
            c.staled = true;
            #[cfg(test)]
            self.stats.stales.fetch_add(1, Ordering::Relaxed);
            self.injector.stale(s.id);
            self.hub.to_input(ToInput::PeerStale { node_id: s.node_id.clone() });
        }
        if !c.homed && now.saturating_duration_since(c.at) >= GOHOME_AFTER {
            c.homed = true;
            self.hub.to_input(ToInput::GoHome { node_id: Some(s.node_id.clone()) });
        }
    }

    fn on_tick(&self, s: &Session, global_sig: &CfgSig) {
        if global_sig != &s.sig {
            self.end_session(s, "密钥/端口已修改，用新设置重连");
            return;
        }
        s.enqueue_msg(Msg::Ping { t: config::now_ms() });
        self.check_udp(s);
    }

    /// 过滤能力位并在多机与旧版 2-PC 之间自动桥接 `Canvas ↔ Layout`、`AudioRoute ↔ Audio`。
    fn send_filtered(&self, sess: &Session, m: &Msg, cfg: &Config) {
        let caps = sess.caps();
        match m {
            Msg::Peers { .. } => {
                if caps & CAP_MULTI != 0 {
                    sess.enqueue_msg(m.clone());
                }
            }
            Msg::Canvas { rev, nodes } => {
                if caps & CAP_MULTI != 0 {
                    sess.enqueue_msg(m.clone());
                } else if let (Some(&lp), Some(&pp)) = (nodes.get(&cfg.node_id), nodes.get(&sess.node_id)) {
                    let pd = lock(&sess.peer_desk).clone();
                    if !pd.is_empty() {
                        let lay = crate::geom::canvas_to_layout(
                            &crate::sys::active_monitors(&cfg.hidden_monitors),
                            lp,
                            &pd,
                            pp,
                        );
                        sess.enqueue_msg(Msg::Layout { side: lay.side, offset: lay.offset, scale: lay.scale, rev: *rev });
                    }
                }
            }
            Msg::AudioRoute { target, rev } => {
                if caps & CAP_MULTI != 0 {
                    sess.enqueue_msg(m.clone());
                } else {
                    let legacy = config::target_for_legacy_peer(target, &cfg.node_id, &sess.node_id);
                    sess.enqueue_msg(Msg::Audio { mode: legacy.as_str().into(), rev: *rev });
                }
            }
            Msg::Active { .. } => {
                if caps & CAP_KBD != 0 {
                    sess.enqueue_msg(m.clone());
                }
            }
            Msg::Share { .. } => {
                if caps & CAP_SHARE != 0 {
                    sess.enqueue_msg(m.clone());
                }
            }
            Msg::Update { .. } | Msg::UpdTip { .. } => {
                if caps & CAP_UPDATE != 0 {
                    sess.enqueue_msg(m.clone());
                }
            }
            Msg::ClipFiles { .. } => {
                if caps & CAP_FILES != 0 {
                    sess.enqueue_msg(m.clone());
                }
            }
            Msg::PeerPause { .. } => {
                if caps & CAP_PEER_PAUSE != 0 {
                    sess.enqueue_msg(m.clone());
                }
            }
            Msg::SetMonitorHidden { .. } => {
                if caps & CAP_MONITOR_SHIELD != 0 {
                    sess.enqueue_msg(m.clone());
                }
            }
            Msg::SetMonitorOrientation { .. } | Msg::ConfirmMonitorOrientation { .. } => {
                if caps & CAP_DISPLAY_ROTATE != 0 {
                    sess.enqueue_msg(m.clone());
                }
            }
            Msg::Calibrate { .. } | Msg::CalibrateLocal { .. } => {
                if caps & CAP_CALIBRATE != 0 {
                    sess.enqueue_msg(m.clone());
                }
            }
            _ => sess.enqueue_msg(m.clone()),
        }
    }

    fn route(&self, o: Out, movers: &mut HashMap<String, Mover>, warms: &mut HashMap<String, WarmPulse>) {
        match o {
            Out::Move { target, epoch, seq, x, y } => {
                self.mark_mouse();
                movers.entry(target).or_default().push(UdpMsg::Move { epoch, seq, x, y, t: crate::smooth::stamp() });
            }
            Out::WarmPeer { target } => {
                if let Some(sess) = self.session_by_id(&target)
                    && !sess.cable
                    && !sess.bt
                    && WarmPulse::trigger(warms, &target, Instant::now())
                {
                    sess.enqueue_msg(Msg::Ping { t: config::now_ms() });
                    self.send_udp(&sess, &UdpMsg::Hi);
                }
            }
            Out::To { target, msg } => {
                if matches!(msg, Msg::Key { .. }) {
                    INPUT_AT.store(mono_ms(), Ordering::Relaxed);
                }
                let is_enter = matches!(msg, Msg::Enter { .. });
                if let Some(sess) = self.session_by_id(&target) {
                    let cfg = self.hub.cfg();
                    self.send_filtered(&sess, &msg, &cfg);
                    if is_enter && !sess.cable && !sess.bt {
                        self.send_udp(&sess, &UdpMsg::Hi);
                        WarmPulse::trigger(warms, &target, Instant::now());
                    }
                }
            }
            Out::Broadcast(msg) => {
                if matches!(msg, Msg::Key { .. }) {
                    INPUT_AT.store(mono_ms(), Ordering::Relaxed);
                }
                let cfg = self.hub.cfg();
                let skip_paused = matches!(
                    msg,
                    Msg::ClipText { .. }
                        | Msg::ClipFiles { .. }
                        | Msg::ClipNote { .. }
                        | Msg::ClipForget
                        | Msg::Active { .. }
                        | Msg::KbdTip
                );
                for sess in self.all_sessions() {
                    if skip_paused && cfg.is_peer_paused(&sess.node_id, &sess.dialed_addr) {
                        continue;
                    }
                    self.send_filtered(&sess, &msg, &cfg);
                }
            }
            Out::ClipStream { format, raw_len, data } => {
                let cfg = self.hub.cfg();
                let sessions: Vec<SessionHandle> = self
                    .all_sessions()
                    .into_iter()
                    .filter(|s| !s.bt && !cfg.is_peer_paused(&s.node_id, &s.dialed_addr))
                    .collect();
                if sessions.is_empty() {
                    drop(data);
                    return;
                }
                let rxs = data.fanout(sessions.len());
                for (sess, rx) in sessions.into_iter().zip(rxs) {
                    sess.enqueue_stream(format, raw_len, rx);
                }
            }
            Out::CancelClip => {
                self.clip_gen.fetch_add(1, Ordering::Relaxed);
                for sess in self.all_sessions() {
                    sess.cancel_clip();
                }
            }
            Out::CancelClipSend => {
                for sess in self.all_sessions() {
                    sess.cancel_clip();
                }
            }
            Out::DisconnectPeer { node_id } => {
                lock(&self.discovered).remove(&node_id);
                if let Some(sess) = self.session_by_id(&node_id) {
                    self.end_session(&sess, "用户移除了该设备");
                }
                if let Some(a) = &self.opts.audio {
                    a.notify_pause_changed();
                }
            }
            Out::ReconnectPeer { node_id, addrs } => {
                {
                    let mut b = lock(&self.dial_backoff);
                    b.remove(&node_id);
                    b.remove(CABLE_ADDR);
                    b.retain(|k, _| !k.starts_with("bt:"));
                    for a in &addrs {
                        b.remove(a);
                    }
                }
                if !node_id.is_empty() && !addrs.is_empty() {
                    let port = self.hub.cfg().port;
                    let mut dial_addrs = Vec::new();
                    for raw in &addrs {
                        if raw == CABLE_ADDR || raw == BT_ADDR {
                            continue;
                        }
                        if let Ok(list) = resolve_peer(raw, port) {
                            for sa in list {
                                if sa.is_ipv4() {
                                    let s = sa.to_string();
                                    if !dial_addrs.contains(&s) {
                                        dial_addrs.push(s);
                                    }
                                }
                            }
                        }
                    }
                    if !dial_addrs.is_empty() {
                        let now = Instant::now();
                        let immediate_seen = now
                            .checked_sub(self.opts.gossip_grace + Duration::from_secs(1))
                            .unwrap_or(now);
                        lock(&self.discovered).insert(
                            node_id,
                            DiscoveredPeer {
                                name: String::new(),
                                addrs: dial_addrs,
                                first_seen: immediate_seen,
                                last_seen: now,
                            },
                        );
                    }
                }
                self.wake_dialer();
            }
            Out::NotifyPauseChanged { evicted_node } => {
                if let Some(nid) = evicted_node {
                    self.injector.evict_peer(&nid);
                }
                if let Some(a) = &self.opts.audio {
                    a.notify_pause_changed();
                }
            }
            Out::WakeDialer => {
                let mut b = lock(&self.dial_backoff);
                b.remove(CABLE_ADDR);
                b.retain(|k, _| !k.starts_with("bt:"));
                drop(b);
                self.wake_dialer();
            }
        }
    }

    fn run_out(self: Arc<Self>, rx: Receiver<Out>) {
        crate::sys::boost_thread(true);
        let now0 = Instant::now();
        let mut next_tick = now0 + PING_EVERY;
        let mut next_hi = now0 + UDP_HI_EVERY;
        let mut movers: HashMap<String, Mover> = HashMap::new();
        let mut warms: HashMap<String, WarmPulse> = HashMap::new();
        let mut wifi = crate::sys::WifiLowLatency::default();
        loop {
            let mut wake = next_tick.min(next_hi);
            for mv in movers.values() {
                if let Some(t) = mv.wake() {
                    wake = wake.min(t);
                }
            }
            for w in warms.values() {
                if let Some(t) = w.wake() {
                    wake = wake.min(t);
                }
            }
            let sessions = self.all_sessions();
            for s in &sessions {
                let c = lock(&s.last_rx);
                if !c.staled {
                    wake = wake.min(c.at + STALE_AFTER);
                } else if !c.homed {
                    wake = wake.min(c.at + GOHOME_AFTER);
                }
            }
            match rx.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(o) => {
                    self.route(o, &mut movers, &mut warms);
                    while let Ok(o) = rx.try_recv() {
                        self.route(o, &mut movers, &mut warms);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    for s in self.all_sessions() {
                        s.close();
                    }
                    return;
                }
            }

            let now = Instant::now();
            let tick = now >= next_tick;
            let hi_tick = now >= next_hi;
            let sessions = self.all_sessions();
            let active_ids: HashSet<&str> = sessions.iter().map(|s| s.node_id.as_str()).collect();
            movers.retain(|k, _| active_ids.contains(k.as_str()));
            warms.retain(|k, _| active_ids.contains(k.as_str()));
            for s in &sessions {
                if let Some(mv) = movers.get_mut(&s.node_id) {
                    mv.set_gap(if s.bt { MOVE_GAP_BT } else { MOVE_GAP });
                    if let Some(m) = mv.poll(now, tick, s.id) {
                        self.send_move(s, &m);
                    }
                }
                if let Some(w) = warms.get_mut(&s.node_id) {
                    if w.poll(now) {
                        self.send_udp(s, &UdpMsg::Hi);
                    }
                }
                self.check_stale(s, now);
            }
            if hi_tick {
                next_hi = now + UDP_HI_EVERY;
                for s in &sessions {
                    self.send_udp(s, &UdpMsg::Hi);
                }
            }
            if tick {
                next_tick = now + PING_EVERY;
                if self.opts.persist {
                    let want_wifi = !self.hub.status().paused && sessions.iter().any(|s| !s.cable && !s.bt);
                    wifi.sync(want_wifi);
                }
                let global_sig = CfgSig::of(&self.hub.cfg());
                for s in &sessions {
                    self.on_tick(s, &global_sig);
                }
            }
        }
    }
}

// ---------------------------------------------------------------- 发送队列（纯逻辑）

struct ImgTx {
    sess: Option<u64>,
    id: u32,
    format: u32,
    raw_len: u32,
    data: StreamRx,
    header_sent: bool,
    off: usize,
}

#[derive(Default)]
struct OutQueue {
    msgs: VecDeque<Msg>,
    img: Option<ImgTx>,
    abort: Option<(u64, u32)>,
    quit: bool,
}

impl OutQueue {
    fn push_msg(&mut self, m: Msg) {
        if matches!(m, Msg::ClipText { .. }) {
            self.drop_img();
        }
        self.msgs.push_back(m);
    }

    fn push_move(&mut self, epoch: u32, seq: u32, x: i32, y: i32) {
        self.msgs.retain(|m| !matches!(m, Msg::Move { .. }));
        self.msgs.push_back(Msg::Move { epoch, seq, x, y });
    }

    fn push_stream(&mut self, format: u32, raw_len: u32, data: StreamRx) {
        self.drop_img();
        if raw_len == 0 {
            return;
        }
        self.img = Some(ImgTx { sess: None, id: 0, format, raw_len, data, header_sent: false, off: 0 });
    }

    fn drop_img(&mut self) {
        if let Some(i) = self.img.take()
            && i.header_sent
            && let Some(s) = i.sess
        {
            self.abort = Some((s, i.id));
        }
    }

    fn has_msgs(&self) -> bool {
        !self.msgs.is_empty() || self.abort.is_some()
    }

    fn has_work(&self) -> bool {
        !self.msgs.is_empty() || self.abort.is_some() || self.img.as_ref().is_some_and(|i| !i.header_sent || i.data.ready())
    }

    fn clear(&mut self) {
        self.msgs.clear();
        self.img = None;
        self.abort = None;
        if self.msgs.capacity() > 256 {
            self.msgs.shrink_to_fit();
        }
    }

    #[cfg(test)]
    fn take_batch(&mut self, sess_id: u64, img_id: &mut u32) -> Vec<Vec<u8>> {
        self.take_batch_paced(sess_id, img_id, true).0
    }

    fn take_batch_paced(&mut self, sess_id: u64, img_id: &mut u32, allow_chunk: bool) -> (Vec<Vec<u8>>, usize) {
        let frames = self.take_inner(sess_id, img_id, allow_chunk);
        let chunk = frames.iter().filter(|f| f.first() == Some(&proto::FRAME_CHUNK)).map(|f| f.len()).sum();
        (frames, chunk)
    }

    fn take_inner(&mut self, sess_id: u64, img_id: &mut u32, allow_chunk: bool) -> Vec<Vec<u8>> {
        let mut frames: Vec<Vec<u8>> = self.msgs.drain(..).map(|m| proto::encode_msg(&m)).collect();
        if self.msgs.capacity() > 256 {
            self.msgs.shrink_to_fit();
        }
        if let Some((s, id)) = self.abort.take()
            && s == sess_id
        {
            frames.push(proto::encode_abort(id));
        }
        if self.img.as_ref().is_some_and(|i| i.sess.is_some_and(|s| s != sess_id)) {
            self.img = None;
        }
        let Some(img) = self.img.as_mut() else { return frames };
        img.sess = Some(sess_id);
        if !img.header_sent {
            *img_id = img_id.wrapping_add(1);
            img.id = *img_id;
            img.header_sent = true;
            frames.push(proto::encode_msg(&Msg::ClipStart { id: img.id, format: img.format, raw_len: img.raw_len }));
            return frames;
        }
        if !allow_chunk {
            return frames;
        }
        match img.data.take() {
            Piece::Data(v) => match u32::try_from(img.off) {
                Ok(off) if u32::try_from(img.off + v.len()).is_ok() => {
                    frames.push(proto::encode_chunk(img.id, off, &v));
                    img.off += v.len();
                }
                _ => {
                    frames.push(proto::encode_abort(img.id));
                    self.img = None;
                }
            },
            Piece::End => {
                frames.push(proto::encode_end(img.id, img.off as u32));
                self.img = None;
            }
            Piece::Gone => {
                frames.push(proto::encode_abort(img.id));
                self.img = None;
            }
            Piece::Wait => {}
        }
        frames
    }
}

// ---------------------------------------------------------------- 剪贴板压缩流的接收（纯逻辑）

struct Incoming {
    id: u32,
    format: u32,
    raw_len: usize,
    mem: crate::clip::Global,
    z: proto::Inflater,
    digest: crate::clip::Digest,
    off: usize,
    at: Instant,
}

impl Incoming {
    fn max_compressed(&self) -> usize {
        self.raw_len + self.raw_len / 16 + 4096
    }

    fn feed(&mut self, offset: u32, data: &[u8]) -> Result<(), &'static str> {
        if offset as usize != self.off {
            return Err("分片错位");
        }
        self.off += data.len();
        if self.off > self.max_compressed() {
            return Err("压缩数据过长");
        }
        let Incoming { mem, z, digest, raw_len, .. } = self;
        mem.with(|b| {
            let out = &mut b[..*raw_len];
            z.feed(data, out)?;
            digest.update(&out[..z.written()])
        })
        .ok_or("内存锁定失败")??;
        self.at = Instant::now();
        Ok(())
    }

    fn finish(self, total: u32) -> Result<crate::clip::Blob, &'static str> {
        if total as usize != self.off {
            return Err("压缩数据总长不符");
        }
        if !self.z.done() || self.z.written() != self.raw_len {
            return Err("解压后的长度不符");
        }
        let Incoming { format, raw_len, mut mem, digest, .. } = self;
        let (hash, text_len) = mem
            .with(|b| {
                let data = &b[..raw_len];
                if format != crate::clip::CF_UNICODETEXT {
                    crate::clip::dib(data)?;
                }
                digest.finish(data)
            })
            .ok_or("内存锁定失败")??;
        Ok(crate::clip::Blob { format, mem, hash, text_len })
    }
}

#[derive(Default)]
struct ClipRx {
    cur: Option<Incoming>,
    lost: bool,
}

impl ClipRx {
    fn reset(&mut self) {
        self.cur = None;
    }

    fn start(&mut self, id: u32, format: u32, raw_len: u32, max: usize) -> Result<(), &'static str> {
        use crate::clip::{CF_DIB, CF_DIBV5, CF_UNICODETEXT, Digest, Global};
        self.cur = None;
        let raw_len = raw_len as usize;
        let text = format == CF_UNICODETEXT;
        if !text && format != CF_DIB && format != CF_DIBV5 {
            return Err("格式不支持");
        }
        if raw_len == 0 || raw_len > max {
            return Err("超过上限");
        }
        if text && raw_len % 2 != 0 {
            return Err("文字长度不对");
        }
        let size = if text { raw_len + 2 } else { raw_len };
        let mut mem = Global::alloc(size).ok_or("内存分配失败")?;
        if text {
            mem.with(|b| b[raw_len..].fill(0)).ok_or("内存锁定失败")?;
        }
        let digest = if text { Digest::text() } else { Digest::image(raw_len) };
        self.cur = Some(Incoming { id, format, raw_len, mem, z: proto::Inflater::new(), digest, off: 0, at: Instant::now() });
        Ok(())
    }

    fn expire(&mut self, now: Instant) {
        if self.cur.as_ref().is_some_and(|c| now.saturating_duration_since(c.at) >= CLIP_STALL) {
            crate::log!("对方的剪贴板数据 30 秒没有进展，丢弃");
            self.cur = None;
            self.lost = true;
        }
    }

    fn chunk(&mut self, id: u32, offset: u32, data: &[u8]) {
        let Some(inc) = self.cur.as_mut() else { return };
        if inc.id != id {
            return;
        }
        if let Err(e) = inc.feed(offset, data) {
            crate::log!("对方的剪贴板数据有误（{e}），丢弃");
            self.cur = None;
            self.lost = true;
        }
    }

    fn end(&mut self, id: u32, total: u32) -> Option<crate::clip::Blob> {
        if self.cur.as_ref()?.id != id {
            return None;
        }
        match self.cur.take()?.finish(total) {
            Ok(b) => Some(b),
            Err(e) => {
                crate::log!("对方的剪贴板数据有误（{e}），丢弃");
                self.lost = true;
                None
            }
        }
    }

    fn abort(&mut self, id: u32) {
        if self.cur.as_ref().is_some_and(|c| c.id == id) {
            self.cur = None;
        }
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Side;
    use crate::hub::{HubRx, ToDesktop, ToInput};
    use crate::proto::CHUNK;

    fn psk() -> [u8; 32] {
        [0x42; 32]
    }

    fn no_reflect(_: &[u8; 32]) -> bool {
        false
    }

    fn tcp_pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (b, _) = l.accept().unwrap();
        a.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        b.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        (a, b)
    }

    fn hs_pair(kc: [u8; 32], ks: [u8; 32]) -> (TcpStream, Chans, TcpStream, Chans) {
        let (mut c, mut s) = tcp_pair();
        let t = std::thread::spawn(move || {
            let ch = handshake(&mut s, &ks, Role::Server(&no_reflect)).unwrap();
            (s, ch)
        });
        let cc = handshake(&mut c, &kc, Role::Client(crypto::random32())).unwrap();
        let (s, sc) = t.join().unwrap();
        (c, cc, s, sc)
    }

    #[test]
    fn handshake_and_framing_over_tcp() {
        let (mut c, mut cc, mut s, mut sc) = hs_pair(psk(), psk());
        assert_eq!(cc.nonce_c, sc.nonce_c);
        let m = Msg::Key { epoch: 3, scan: 0x1e, ext: false, vk: 0x41, down: true };
        write_frame(&mut c, &mut cc.tx, &proto::encode_msg(&m)).unwrap();
        write_frame(&mut c, &mut cc.tx, &proto::encode_chunk(9, 0, &[7u8; CHUNK])).unwrap();
        match proto::decode_frame(&read_frame(&mut s, &mut sc.rx, MAX_FRAME).unwrap()) {
            Some(Frame::Msg(d)) => assert_eq!(d, m),
            _ => panic!("expected msg"),
        }
        match proto::decode_frame(&read_frame(&mut s, &mut sc.rx, MAX_FRAME).unwrap()) {
            Some(Frame::Chunk { id, offset, data }) => assert_eq!((id, offset, data.len()), (9, 0, CHUNK)),
            _ => panic!("expected chunk"),
        }
        write_frame(&mut s, &mut sc.tx, &proto::encode_msg(&Msg::Yield { epoch: 0 })).unwrap();
        assert!(matches!(
            proto::decode_frame(&read_frame(&mut c, &mut cc.rx, MAX_FRAME).unwrap()),
            Some(Frame::Msg(Msg::Yield { .. }))
        ));
        let mut fresh = Sealer::new(&crypto::derive(&psk(), &[0; 32], &cc.nonce_c, &[0; 32]).c2s);
        write_frame(&mut c, &mut fresh, b"\0{}").unwrap();
        assert_eq!(read_frame(&mut s, &mut sc.rx, MAX_FRAME).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    struct Tap<S> {
        s: S,
        wrote: Vec<u8>,
        read: Vec<u8>,
    }
    impl<S: Read> Read for Tap<S> {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let n = self.s.read(b)?;
            self.read.extend_from_slice(&b[..n]);
            Ok(n)
        }
    }
    impl<S: Write> Write for Tap<S> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            let n = self.s.write(b)?;
            self.wrote.extend_from_slice(&b[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.s.flush()
        }
    }

    #[test]
    fn kml2_handshake_forward_secrecy() {
        let (c, mut s) = tcp_pair();
        let t = std::thread::spawn(move || handshake(&mut s, &psk(), Role::Server(&no_reflect)).unwrap());
        let mut tap = Tap { s: c, wrote: Vec::new(), read: Vec::new() };
        let mut cc = handshake(&mut tap, &psk(), Role::Client(crypto::random32())).unwrap();
        let mut sc = t.join().unwrap();
        assert_eq!((tap.wrote.len(), tap.read.len()), (68, 68));
        assert_eq!(&tap.wrote[..4], b"KML2");
        assert_eq!(&tap.read[..4], b"KML2");
        let nc: [u8; 32] = tap.wrote[4..36].try_into().unwrap();
        let ns: [u8; 32] = tap.read[4..36].try_into().unwrap();
        let (pkc, pks): ([u8; 32], [u8; 32]) = (tap.wrote[36..].try_into().unwrap(), tap.read[36..].try_into().unwrap());
        assert_eq!(nc, cc.nonce_c);
        assert_ne!(pkc, pks);
        let msg = proto::encode_msg(&Msg::Yield { epoch: 7 });
        let mut ct = Vec::new();
        write_frame(&mut ct, &mut cc.tx, &msg).unwrap();
        for guess in [[0u8; 32], pkc, pks] {
            let k = crypto::derive(&psk(), &guess, &nc, &ns);
            assert!(read_frame(&mut &ct[..], &mut Opener::new(&k.c2s), MAX_FRAME).is_err());
        }
        assert_eq!(read_frame(&mut &ct[..], &mut sc.rx, MAX_FRAME).unwrap(), msg);
        let (_, mut cc2, _, _) = hs_pair(psk(), psk());
        let mut ct2 = Vec::new();
        write_frame(&mut ct2, &mut cc2.tx, &msg).unwrap();
        assert_ne!(ct, ct2);
    }

    #[test]
    fn old_version_magic_reported() {
        let (mut c, mut s) = tcp_pair();
        c.write_all(b"KML1").unwrap();
        c.write_all(&[0u8; 32]).unwrap();
        let e = handshake(&mut s, &psk(), Role::Server(&no_reflect)).err().unwrap();
        assert!(is_err(&e, ERR_OLD), "{e:?}");
    }

    #[test]
    fn reflected_nonce_rejected_before_auth() {
        let t0 = Instant::now();
        let mut sent = SentNonces::default();
        let nc = crypto::random32();
        sent.remember(nc, t0);
        assert!(!sent.hit(&nc));
        assert!(!sent.reflected(&[1u8; 32], t0));
        assert!(sent.reflected(&nc, t0 + Duration::from_secs(5)));
        assert!(sent.hit(&nc));
        assert!(!sent.reflected(&nc, t0 + SENT_NC_KEEP));
        for i in 0..40u8 {
            sent.remember([i; 32], t0);
        }
        assert_eq!(sent.0.len(), SENT_NC_MAX);

        let shared = Arc::new(Mutex::new(SentNonces::default()));
        let nc = crypto::random32();
        lock(&shared).remember(nc, Instant::now());
        let (mut c, mut s) = tcp_pair();
        let sh = shared.clone();
        let t = std::thread::spawn(move || {
            let seen = |n: &[u8; 32]| lock(&sh).reflected(n, Instant::now());
            handshake(&mut s, &psk(), Role::Server(&seen)).err().unwrap()
        });
        let ce = handshake(&mut c, &psk(), Role::Client(nc)).err().unwrap();
        let se = t.join().unwrap();
        assert!(is_err(&se, ERR_REFLECT), "{se:?}");
        assert!(is_closed(&ce), "{ce:?}");
        assert!(lock(&shared).hit(&nc));
    }

    #[test]
    fn wrong_key_fails_first_frame() {
        let (mut c, mut cc, mut s, mut sc) = hs_pair(psk(), [0x43; 32]);
        write_frame(&mut c, &mut cc.tx, &proto::encode_msg(&Msg::Yield { epoch: 0 })).unwrap();
        assert_eq!(read_frame(&mut s, &mut sc.rx, MAX_FRAME).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn oversized_and_bad_magic_rejected() {
        let (mut c, mut s) = tcp_pair();
        c.write_all(&((MAX_FRAME as u32) + 1).to_le_bytes()).unwrap();
        let mut o = Opener::new(&psk());
        assert_eq!(read_frame(&mut s, &mut o, MAX_FRAME).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut sealer = Sealer::new(&psk());
        assert_eq!(write_frame(&mut c, &mut sealer, &vec![0u8; MAX_PLAIN + 1]).unwrap_err().kind(), io::ErrorKind::InvalidInput);

        let (mut c, mut s) = tcp_pair();
        c.write_all(b"XXXX").unwrap();
        c.write_all(&[0u8; 64]).unwrap();
        assert!(handshake(&mut s, &psk(), Role::Server(&no_reflect)).is_err());
        let (mut c, mut s) = tcp_pair();
        c.write_all(MAGIC).unwrap();
        c.write_all(&[0u8; 64]).unwrap();
        let e = handshake(&mut s, &psk(), Role::Server(&no_reflect)).err().unwrap();
        assert!(is_err(&e, ERR_PEER_KEY), "{e:?}");
    }

    #[test]
    fn udp_seal_open_over_sockets() {
        let (_, cc, _, sc) = hs_pair(psk(), psk());
        let (mut utx, mut urx) = (cc.utx, sc.urx);
        let a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").unwrap();
        b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mv = UdpMsg::Move { epoch: 1, seq: 5, x: 100, y: -20, t: 7 };
        let p1 = utx.seal(&mv.encode()).unwrap();
        let p2 = utx.seal(&UdpMsg::Hi.encode()).unwrap();
        assert!((UDP_MIN_PKT..=UDP_MAX_PKT).contains(&p1.len()));
        assert!((UDP_MIN_PKT..=UDP_MAX_PKT).contains(&p2.len()));
        a.send_to(&p2, b.local_addr().unwrap()).unwrap();
        a.send_to(&p1, b.local_addr().unwrap()).unwrap();
        let mut buf = [0u8; 2048];
        let (n, src) = b.recv_from(&mut buf).unwrap();
        assert_eq!(src, a.local_addr().unwrap());
        assert_eq!(UdpMsg::decode(&urx.open(&buf[..n]).unwrap()), Some(UdpMsg::Hi));
        let (n, _) = b.recv_from(&mut buf).unwrap();
        assert!(urx.open(&buf[..n]).is_none());
        let mut wrong = UdpOpener::new(&[0u8; 32]);
        assert!(wrong.open(&p1).is_none());
    }

    #[test]
    fn tie_break() {
        let big = [9u8; 32];
        let small = [1u8; 32];
        assert!(keep_old(Duration::from_millis(500), &big, &small));
        assert!(!keep_old(Duration::from_millis(500), &small, &big));
        assert!(!keep_old(Duration::from_secs(3), &big, &small));
    }

    fn kinds(frames: &[Vec<u8>]) -> Vec<String> {
        frames
            .iter()
            .map(|f| match proto::decode_frame(f) {
                Some(Frame::Msg(Msg::ClipStart { .. })) => "hdr".into(),
                Some(Frame::Msg(Msg::Ping { t })) => format!("p{t}"),
                Some(Frame::Msg(Msg::Move { seq, .. })) => format!("m{seq}"),
                Some(Frame::Msg(_)) => "msg".into(),
                Some(Frame::Chunk { offset, .. }) => format!("c{offset}"),
                Some(Frame::End { total, .. }) => format!("end{total}"),
                Some(Frame::Abort { id }) => format!("abort{id}"),
                None => "?".into(),
            })
            .collect()
    }

    fn queued_stream(pieces: &[Vec<u8>], finish: bool) -> (Option<crate::hub::FanoutTx>, StreamRx) {
        let (tx, fan) = crate::hub::fanout_stream(usize::MAX);
        let rx = fan.fanout(1).into_iter().next().unwrap();
        for p in pieces {
            assert!(tx.send(p.clone(), &|| true));
        }
        if finish {
            tx.finish();
            (None, rx)
        } else {
            (Some(tx), rx)
        }
    }

    #[test]
    fn queue_priority_and_coalescing() {
        let mut q = OutQueue::default();
        let mut id = 0u32;
        let pieces = vec![vec![1u8; CHUNK], vec![2u8; CHUNK], vec![3u8; 10]];
        q.push_stream(8, 999, queued_stream(&pieces, true).1);
        q.push_move(1, 1, 1, 0);
        q.push_msg(Msg::Ping { t: 1 });
        q.push_move(1, 2, 2, 0);
        q.push_msg(Msg::Ping { t: 2 });
        assert_eq!(kinds(&q.take_batch(7, &mut id)), ["p1", "m2", "p2", "hdr"]);
        assert_eq!(kinds(&q.take_batch(7, &mut id)), ["c0"]);
        q.push_msg(Msg::Ping { t: 3 });
        q.push_move(1, 3, 3, 0);
        assert_eq!(kinds(&q.take_batch(7, &mut id)), ["p3".to_string(), "m3".into(), format!("c{CHUNK}")]);
        assert_eq!(kinds(&q.take_batch(7, &mut id)), [format!("c{}", CHUNK * 2)]);
        assert_eq!(kinds(&q.take_batch(7, &mut id)), [format!("end{}", CHUNK * 2 + 10)]);
        assert!(q.img.is_none());
        assert!(!q.has_work());
        assert!(q.take_batch(7, &mut id).is_empty());
        q.push_stream(8, 999, queued_stream(&pieces, true).1);
        q.drop_img();
        assert!(!q.has_work());
    }

    #[test]
    fn queue_waits_for_stream() {
        let mut q = OutQueue::default();
        let mut id = 0u32;
        let (tx, rx) = queued_stream(&[], false);
        let tx = tx.unwrap();
        q.push_stream(17, 100, rx);
        assert!(q.has_work());
        assert_eq!(kinds(&q.take_batch(1, &mut id)), ["hdr"]);
        assert!(!q.has_work());
        assert!(q.take_batch(1, &mut id).is_empty());
        assert!(tx.send(vec![5; 100], &|| true));
        assert!(q.has_work());
        q.push_msg(Msg::Ping { t: 9 });
        assert_eq!(kinds(&q.take_batch(1, &mut id)), ["p9", "c0"]);
        assert!(!q.has_work());
        tx.finish();
        assert!(q.has_work());
        assert_eq!(kinds(&q.take_batch(1, &mut id)), ["end100"]);
        assert!(!q.has_work());

        let (tx, rx) = queued_stream(&[vec![1; 10]], false);
        q.push_stream(17, 100, rx);
        assert_eq!(kinds(&q.take_batch(1, &mut id)), ["hdr"]);
        assert_eq!(kinds(&q.take_batch(1, &mut id)), ["c0"]);
        drop(tx);
        assert!(q.has_work());
        assert_eq!(kinds(&q.take_batch(1, &mut id)), ["abort2"]);
        assert!(!q.has_work());

        for cancel_by_text in [false, true] {
            let (tx, rx) = queued_stream(&[vec![1; 10]], false);
            let tx = tx.unwrap();
            q.push_stream(8, 100, rx);
            assert_eq!(kinds(&q.take_batch(1, &mut id)), ["hdr"]);
            let n = id;
            if cancel_by_text {
                q.push_msg(Msg::ClipText { text: "新".into() });
            } else {
                q.drop_img();
            }
            assert!(!tx.send(vec![1], &|| true), "流已被丢弃");
            let k = kinds(&q.take_batch(1, &mut id));
            assert_eq!(k.last().unwrap(), &format!("abort{n}"));
            assert!(!q.has_work());
        }
    }

    #[test]
    fn transport_tier_priority() {
        assert!(transport_tier(true, false) > transport_tier(false, false));
        assert!(transport_tier(false, false) > transport_tier(false, true));
        assert!(transport_tier(true, false) > transport_tier(false, true));
    }

    #[test]
    fn warm_pulse_schedules_burst_and_dedups() {
        let mut warms = HashMap::new();
        let t0 = Instant::now();
        assert!(WarmPulse::trigger(&mut warms, "peer-a", t0));
        // 冷却期内重复触发被忽略
        assert!(!WarmPulse::trigger(&mut warms, "peer-a", t0 + Duration::from_millis(100)));
        let w = warms.get_mut("peer-a").unwrap();
        assert_eq!(w.wake(), Some(t0 + WARM_GAPS[0]));
        assert!(!w.poll(t0 + Duration::from_millis(10)));
        let t1 = t0 + WARM_GAPS[0];
        assert!(w.poll(t1));
        let t2 = t1 + WARM_GAPS[1];
        assert!(w.poll(t2));
        let t3 = t2 + WARM_GAPS[2];
        assert!(w.poll(t3));
        assert_eq!(w.wake(), None);
        assert!(!w.poll(t3 + Duration::from_secs(1)));
        // 超过 WARM_MIN_GAP 后允许重新触发
        assert!(WarmPulse::trigger(&mut warms, "peer-a", t0 + WARM_MIN_GAP + Duration::from_millis(1)));
    }

    #[test]
    fn queue_drops_image_on_session_change() {
        let mut q = OutQueue::default();
        let mut id = 0u32;
        let (tx, rx) = queued_stream(&[vec![1; CHUNK]], false);
        let tx = tx.unwrap();
        q.push_stream(8, 1, rx);
        assert_eq!(kinds(&q.take_batch(1, &mut id)), ["hdr"]);
        assert!(q.take_batch(2, &mut id).is_empty());
        assert!(q.img.is_none());
        assert!(!tx.send(vec![1], &|| true));
        q.push_stream(8, 999, queued_stream(&[vec![1; 10]], true).1);
        assert_eq!(kinds(&q.take_batch(2, &mut id)), ["hdr"]);
        q.push_stream(17, 999, queued_stream(&[vec![2; 10]], true).1);
        let f = q.take_batch(2, &mut id);
        assert_eq!(kinds(&f), ["abort2", "hdr"]);
        match proto::decode_frame(&f[1]) {
            Some(Frame::Msg(Msg::ClipStart { id, format, raw_len })) => assert_eq!((id, format, raw_len), (3, 17, 999)),
            _ => panic!(),
        }
        q.clear();
        assert!(!q.has_work());
    }

    #[test]
    fn mover_throttles_but_keeps_latest() {
        let ms = Duration::from_millis;
        let m_ = |s: u32| UdpMsg::Move { epoch: 1, seq: s, x: s as i32, y: 0, t: s };
        let t = Instant::now();
        let mut m = Mover::default();
        assert!(m.wake().is_none());
        m.push(m_(1));
        assert_eq!(m.poll(t, false, 1), Some(m_(1)));
        m.push(m_(2));
        m.push(m_(3));
        assert_eq!(m.poll(t + ms(1), false, 1), None);
        assert_eq!(m.wake(), Some(t + MOVE_GAP));
        assert_eq!(m.poll(t + MOVE_GAP, false, 1), Some(m_(3)));
        let t2 = t + MOVE_GAP;
        assert_eq!(m.poll(t2 + ms(1), false, 1), None);
        assert_eq!(m.wake(), Some(t2 + REPAIR_AFTER));
        assert_eq!(m.poll(t2 + REPAIR_AFTER, false, 1), Some(m_(3)));
        assert_eq!(m.poll(t2 + REPAIR_AFTER + ms(1), false, 1), None);
        assert!(m.wake().is_none());
        assert_eq!(m.poll(t2 + ms(1000), true, 1), Some(m_(3)));
        assert_eq!(m.poll(t2 + ms(1500), true, 2), None);
        m.push(m_(4));
        assert_eq!(m.poll(t2 + ms(2000), false, 2), Some(m_(4)));
    }

    #[test]
    fn udp_falls_back_to_tcp_and_back() {
        let t0 = Instant::now();
        let src: SocketAddr = "10.0.0.2:5000".parse().unwrap();
        let mut u = UdpPeer::default();
        assert!(!u.live(t0));
        u.heard(src, t0);
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        assert!(u.live(at(4400)));
        assert_eq!(move_route(true, u.live(at(4400))), (true, false));
        assert!(!u.live(at(4600)));
        assert!(!u.learned);
        assert_eq!(move_route(true, u.live(at(4600))), (true, true));
        assert_eq!(u.addr, Some(src));
        u.heard(src, at(5000));
        assert_eq!(move_route(true, u.live(at(5000))), (true, false));
    }

    #[test]
    fn per_ip_handshake_quota() {
        let ip = |i: u8| IpAddr::V4(Ipv4Addr::new(10, 0, 0, i));
        let mut a = Admission::default();
        assert!(a.admit(ip(1), false));
        assert!(a.admit(ip(1), false));
        assert!(!a.admit(ip(1), false));
        assert!(!a.admit(ip(1), true));
        for i in 2..16 {
            assert!(a.admit(ip(i), false));
        }
        assert_eq!(a.total, MAX_PENDING_HANDSHAKES);
        assert!(!a.admit(ip(20), false));
        assert!(a.admit(ip(30), true));
        a.release(ip(1));
        assert!(!a.admit(ip(21), false));
        a.release(ip(30));
        assert!(a.admit(ip(21), false));
        a.release(ip(99));
        for i in 1..16 {
            a.release(ip(i));
        }
        a.release(ip(21));
        assert_eq!(a.total, 0);
        assert!(a.per_ip.is_empty());
    }

    fn deflate(raw: &[u8]) -> Vec<Vec<u8>> {
        crate::proto::tests::deflate_pieces(raw, 0)
    }

    fn test_dib(n: usize) -> Vec<u8> {
        let w = 100;
        let n = n / (w * 4) * (w * 4);
        let mut d = crate::clip::tests::make_dib(40, w as i32, (n / (w * 4)) as i32, 32, 0, 0, 0, n);
        let k = d.len() / 3;
        getrandom::fill(&mut d[k..]).unwrap();
        d
    }

    fn feed_all(rx: &mut ClipRx, id: u32, pieces: &[Vec<u8>]) -> Option<crate::clip::Blob> {
        let mut off = 0;
        for p in pieces {
            rx.chunk(id, off as u32, p);
            off += p.len();
        }
        rx.end(id, off as u32)
    }

    fn bytes(b: &mut crate::clip::Blob) -> Vec<u8> {
        b.mem.with(|m| m.to_vec()).unwrap()
    }

    #[test]
    fn clip_stream_receive() {
        use crate::clip::{CF_DIB, CF_DIBV5, hash_image};
        let raw = test_dib(300_000);
        let z = deflate(&raw);
        assert!(z.len() > 3);
        let mut rx = ClipRx::default();
        assert!(rx.start(5, CF_DIB, raw.len() as u32, 1 << 20).is_ok());
        assert_eq!(rx.cur.as_ref().unwrap().mem.len(), raw.len());
        let mut b = feed_all(&mut rx, 5, &z).expect("收齐");
        assert!(rx.cur.is_none());
        assert_eq!((b.format, b.text_len), (CF_DIB, 0));
        assert_eq!(b.hash, hash_image(CF_DIB, &raw));
        assert!(bytes(&mut b) == raw);
        let all = z.concat();
        for cut in [1, 333, CHUNK - 1, CHUNK, CHUNK + 1] {
            if all.len() / cut > 50_000 {
                continue;
            }
            let re: Vec<Vec<u8>> = all.chunks(cut).map(|c| c.to_vec()).collect();
            assert!(rx.start(6, CF_DIBV5, raw.len() as u32, 1 << 20).is_ok());
            let mut b = feed_all(&mut rx, 6, &re).expect("收齐");
            assert!(bytes(&mut b) == raw);
        }
        assert!(rx.start(6, CF_DIB, raw.len() as u32, 1000).is_err());
        assert!(rx.cur.is_none());
        assert!(rx.start(6, 2, 100, 1 << 20).is_err());
        assert!(rx.start(6, CF_DIB, 0, 1 << 20).is_err());
        assert!(rx.start(6, 13, 101, 1 << 20).is_err());
        assert!(rx.start(7, CF_DIB, raw.len() as u32, 1 << 20).is_ok());
        rx.chunk(7, 0, &z[0]);
        assert!(rx.start(8, CF_DIBV5, raw.len() as u32, 1 << 20).is_ok());
        rx.chunk(7, z[0].len() as u32, &z[1]);
        assert!(rx.end(7, 0).is_none());
        assert!(rx.cur.is_some());
        let mut b = feed_all(&mut rx, 8, &z).expect("收齐");
        assert_eq!(b.format, CF_DIBV5);
        assert!(bytes(&mut b) == raw);
    }

    #[test]
    fn clip_stream_rejects_and_frees() {
        use crate::clip::CF_DIB;
        let raw = test_dib(100_000);
        let z = deflate(&raw);
        let all = z.concat();
        let n = raw.len() as u32;
        let mut rx = ClipRx::default();
        assert!(rx.start(9, CF_DIB, n, 1 << 20).is_ok());
        rx.chunk(9, 5, &all[..10]);
        assert!(rx.cur.is_none());
        assert!(rx.start(10, CF_DIB, n - 1, 1 << 20).is_ok());
        rx.chunk(10, 0, &all);
        assert!(rx.cur.is_none());
        assert!(rx.start(12, CF_DIB, n + 1, 1 << 20).is_ok());
        assert!(feed_all(&mut rx, 12, &z).is_none());
        assert!(rx.cur.is_none());
        assert!(rx.start(13, CF_DIB, n, 1 << 20).is_ok());
        rx.chunk(13, 0, &all);
        assert!(rx.end(13, all.len() as u32 + 1).is_none());
        assert!(rx.start(14, CF_DIB, n, 1 << 20).is_ok());
        rx.chunk(14, 0, &all[..all.len() - 20]);
        assert!(rx.cur.is_some());
        assert!(rx.end(14, all.len() as u32 - 20).is_none());
        assert!(rx.start(11, CF_DIB, 100, 1 << 20).is_ok());
        rx.chunk(11, 0, &[0xff; 64]);
        assert!(rx.cur.is_none());
        let mut bad = raw.clone();
        bad[12] = 2;
        let zb = deflate(&bad).concat();
        assert!(rx.start(15, CF_DIB, n, 1 << 20).is_ok());
        rx.chunk(15, 0, &zb[..zb.len().min(4096)]);
        assert!(rx.cur.is_none());
        assert!(rx.start(16, CF_DIB, n, 1 << 20).is_ok());
        rx.chunk(16, 0, &all[..10]);
        rx.abort(15);
        assert!(rx.cur.is_some());
        rx.abort(16);
        assert!(rx.cur.is_none());
        assert!(rx.start(17, CF_DIB, 10, 1 << 20).is_ok());
        let max = rx.cur.as_ref().unwrap().max_compressed();
        rx.chunk(17, 0, &vec![0u8; max + 1]);
        assert!(rx.cur.is_none());
    }

    #[test]
    fn clip_cancel_and_stall() {
        let raw = test_dib(50_000);
        let z = deflate(&raw).concat();
        let mut rx = ClipRx::default();
        assert!(rx.start(3, 8, raw.len() as u32, 1 << 20).is_ok());
        rx.chunk(3, 0, &z[..10]);
        rx.reset();
        rx.chunk(3, 10, &z[10..]);
        assert!(rx.end(3, z.len() as u32).is_none());
        assert!(rx.cur.is_none());
        assert!(rx.start(4, 8, raw.len() as u32, 1 << 20).is_ok());
        rx.expire(Instant::now() + Duration::from_secs(20));
        assert!(rx.cur.is_some());
        rx.expire(Instant::now() + CLIP_STALL + Duration::from_secs(1));
        assert!(rx.cur.is_none());
    }

    #[test]
    fn clip_limits() {
        let mut c = ClipCfg { enabled: true, images: false, max_text_kb: 1, max_image_mb: 1, notify: true, files: true };
        assert_eq!(clip_limit(&c, 13), Some(2050));
        assert_eq!(clip_limit(&c, 8), None);
        c.images = true;
        assert_eq!(clip_limit(&c, 17), Some(1 << 20));
        c.enabled = false;
        assert_eq!(clip_limit(&c, 13), None);
        assert_eq!(clip_limit(&c, 8), None);
        let text = "大段文字😀".repeat(100);
        let raw = crate::clip::utf16le(&text);
        let mut rx = ClipRx::default();
        assert!(rx.start(1, 13, raw.len() as u32, 1 << 20).is_ok());
        let mut b = feed_all(&mut rx, 1, &deflate(&raw)).expect("收齐");
        assert_eq!(b.format, 13);
        assert_eq!(b.text_len, text.len());
        assert_eq!(b.hash, crate::clip::hash_text(&text));
        let m = bytes(&mut b);
        assert_eq!(m.len(), raw.len() + 2);
        assert_eq!(&m[..raw.len()], &raw[..]);
        assert_eq!(&m[raw.len()..], &[0, 0]);
    }

    // ------------------------------------------------ 进程内多节点端到端测试

    fn free_port() -> u16 {
        loop {
            let u = UdpSocket::bind("127.0.0.1:0").unwrap();
            let p = u.local_addr().unwrap().port();
            if TcpListener::bind(("127.0.0.1", p)).is_ok() {
                return p;
            }
        }
    }

    struct Node {
        id_str: String,
        net: Arc<Net>,
        hub: Arc<Hub>,
        input: Receiver<ToInput>,
        desktop: Receiver<ToDesktop>,
    }

    fn node(name: &str, port: u16, peer: String, key: &str, layout: Layout, rev: u64) -> Node {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).unwrap();
        let nid = format!("node-{}-{:08x}", name.to_lowercase(), u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        node_with_id(name, nid, port, peer, key, layout, rev, u64::from_le_bytes(b) | 1)
    }

    fn node_with_id(
        name: &str,
        node_id_str: String,
        port: u16,
        peer: String,
        key: &str,
        layout: Layout,
        rev: u64,
        id: u64,
    ) -> Node {
        let mut cfg = Config { name: name.into(), port, peer: peer.clone(), key: key.into(), ..Default::default() };
        cfg.node_id = node_id_str.clone();
        if !peer.is_empty() {
            cfg.peers.push(config::PeerCfg { addr: peer, node_id: String::new(), name: String::new() });
        }
        cfg.layout.layout = layout;
        cfg.layout.rev = rev;
        let (hub, HubRx { input, desktop, net }) = Hub::new(cfg);
        let hub = Arc::new(hub);
        let injector = Arc::new(Injector::new(hub.clone()));
        let opts = Opts {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            persist: false,
            dial_every: Duration::from_millis(100),
            gossip_grace: Duration::from_millis(200),
            id,
            audio: None,
            cable: None,
            bt: None,
        };
        let net = start(hub.clone(), net, injector, opts);
        Node { id_str: node_id_str, net, hub, input, desktop }
    }

    fn pair() -> (Node, Node) {
        let key = config::new_key_hex();
        let (pa, pb) = (free_port(), free_port());
        let a = node("A", pa, String::new(), &key, Layout::default(), 0);
        let b = node("B", pb, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0);
        wait("双方连上", 10, || a.hub.status().connected && b.hub.status().connected);
        (a, b)
    }

    fn wait(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("超时：{what}");
    }

    fn send_stream(hub: &Arc<Hub>, format: u32, raw: Vec<u8>) -> std::thread::JoinHandle<bool> {
        let (tx, rx) = crate::hub::fanout_stream(1 << 20);
        hub.to_net(Out::ClipStream { format, raw_len: raw.len() as u32, data: rx });
        std::thread::spawn(move || {
            let mut z = proto::Deflater::new();
            let mut ok = true;
            let mut it = raw.chunks(64 * 1024).peekable();
            while ok && let Some(b) = it.next() {
                ok = z.write(b, it.peek().is_none(), &mut |p| tx.send(p, &|| true));
            }
            if ok {
                tx.finish();
            }
            ok
        })
    }

    fn next_desktop(rx: &Receiver<ToDesktop>, secs: u64) -> ToDesktop {
        next_desktop_opt(rx, secs).expect("desktop 消息超时")
    }

    fn next_desktop_opt(rx: &Receiver<ToDesktop>, secs: u64) -> Option<ToDesktop> {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(ToDesktop::Status | ToDesktop::ClipForget) => continue,
                Ok(m) => return Some(m),
                Err(_) => return None,
            }
        }
    }

    #[test]
    fn two_peers_end_to_end() {
        let key = config::new_key_hex();
        let (pa, pb) = (free_port(), free_port());
        let a = node("A", pa, String::new(), &key, Layout::default(), 0);
        let b_layout = Layout { side: Side::Left, offset: 100, scale: 1.0 };
        let b = node("B", pb, format!("127.0.0.1:{pa}"), &key, b_layout, 5);

        wait("双方连上", 10, || a.hub.status().connected && b.hub.status().connected);
        assert_eq!(a.hub.status().peer_name, "B");
        assert_eq!(b.hub.status().peer_name, "A");

        let mut got_up = false;
        let mut got_cfg = false;
        let end = Instant::now() + Duration::from_secs(5);
        while !(got_up && got_cfg) && Instant::now() < end {
            match a.input.recv_timeout(Duration::from_millis(200)) {
                Ok(ToInput::PeerUp { name, .. }) => {
                    assert_eq!(name, "B");
                    got_up = true;
                }
                Ok(ToInput::Config(c)) => {
                    if c.layout.rev == 5 {
                        assert_eq!(c.layout.layout, b_layout.mirrored());
                        got_cfg = true;
                    }
                }
                _ => {}
            }
        }
        assert!(got_up && got_cfg);
        assert_eq!(a.hub.cfg().layout.layout, Layout { side: Side::Right, offset: -100, scale: 1.0 });
        assert_eq!(b.hub.cfg().layout.layout, b_layout);

        a.hub.send(Msg::ClipText { text: "你好 kmlink".into() });
        match next_desktop(&b.desktop, 5) {
            ToDesktop::ClipText { text, .. } => assert_eq!(text, "你好 kmlink"),
            m => panic!("{m:?}"),
        }

        let raw = test_dib(300_000);
        assert!(deflate(&raw).len() > 1);
        let t = send_stream(&b.hub, 17, raw.clone());
        b.hub.send_to(&a.id_str, Msg::Yield { epoch: 0 });
        wait("Yield 先到", 10, || matches!(a.input.try_recv(), Ok(ToInput::Yield { .. })));
        match next_desktop(&a.desktop, 10) {
            ToDesktop::ClipData { blob: mut d, .. } => {
                assert_eq!(d.format, 17);
                assert_eq!(d.hash, crate::clip::hash_image(17, &raw));
                assert!(bytes(&mut d) == raw);
            }
            m => panic!("{m:?}"),
        }
        assert!(t.join().unwrap());

        let text = "大段文字 abc\n".repeat(20_000);
        let t = send_stream(&b.hub, 13, crate::clip::utf16le(&text));
        match next_desktop(&a.desktop, 10) {
            ToDesktop::ClipData { blob: d, .. } => {
                assert_eq!((d.format, d.text_len, d.hash), (13, text.len(), crate::clip::hash_text(&text)));
            }
            m => panic!("{m:?}"),
        }
        assert!(t.join().unwrap());

        let t = send_stream(&b.hub, 17, raw.clone());
        b.hub.send(Msg::ClipText { text: "插队".into() });
        loop {
            match next_desktop(&a.desktop, 10) {
                ToDesktop::ClipText { text, .. } => {
                    assert_eq!(text, "插队");
                    break;
                }
                ToDesktop::ClipData { .. } => continue,
                m => panic!("{m:?}"),
            }
        }
        assert!(next_desktop_opt(&a.desktop, 1).is_none(), "文字之后不应再收到旧图片");
        let _ = t.join().unwrap();

        let learned = |n: &Node| n.net.current().is_some_and(|s| lock(&s.udp_peer).learned);
        wait("UDP 打通", 5, || learned(&a) && learned(&b));
        let sa = a.net.current().unwrap();
        assert_eq!(lock(&sa.udp_peer).addr.unwrap().port(), pb);

        b.hub.to_net(Out::Move { target: a.id_str.clone(), epoch: 1, seq: 1, x: 5, y: 5 });
        wait("UDP Move 到达", 5, || a.net.stats.udp_moves.load(Ordering::Relaxed) >= 2);
        assert_eq!(a.net.stats.tcp_moves.load(Ordering::Relaxed), 0);

        let id_before = sa.id;
        std::thread::sleep(Duration::from_millis(1500));
        assert!(a.hub.status().connected && b.hub.status().connected);
        assert_eq!(a.net.current().unwrap().id, id_before);
    }

    #[test]
    fn mouse_moves_not_blocked_by_image() {
        let (a, b) = pair();
        let learned = |n: &Node| n.net.current().is_some_and(|s| lock(&s.udp_peer).learned);
        wait("UDP 打通", 5, || learned(&a) && learned(&b));
        let sb = b.net.current().unwrap();
        let raw = test_dib(4_000_000);
        let u0 = a.net.stats.udp_moves.load(Ordering::Relaxed);
        let t;
        {
            let _g = lock(&sb.tx);
            t = send_stream(&b.hub, 8, raw.clone());
            std::thread::sleep(Duration::from_millis(50));
            b.hub.to_net(Out::Move { target: a.id_str.clone(), epoch: 1, seq: 1, x: 1, y: 1 });
            wait("TCP 卡着时 UDP Move 照样到", 2, || a.net.stats.udp_moves.load(Ordering::Relaxed) > u0);
            std::thread::sleep(Duration::from_millis(300));
            assert!(!t.is_finished());
        }
        match next_desktop(&a.desktop, 20) {
            ToDesktop::ClipData { blob: mut d, .. } => assert!(bytes(&mut d) == raw),
            m => panic!("{m:?}"),
        }
        assert!(t.join().unwrap());
    }

    #[test]
    fn stream_stops_when_session_drops() {
        let (_a, b) = pair();
        let sb = b.net.current().unwrap();
        let raw = test_dib(8_000_000);
        let t;
        {
            let _g = lock(&sb.tx);
            t = send_stream(&b.hub, 8, raw);
            std::thread::sleep(Duration::from_millis(300));
            assert!(!t.is_finished(), "应在等 net 发走");
            sb.close();
        }
        let t0 = Instant::now();
        assert!(!t.join().unwrap());
        assert!(t0.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn udp_stall_falls_back_to_tcp() {
        let (a, b) = pair();
        let learned = |n: &Node| n.net.current().is_some_and(|s| lock(&s.udp_peer).learned);
        wait("UDP 打通", 5, || learned(&a) && learned(&b));
        let sa = a.net.current().unwrap();
        let tcp0 = b.net.stats.tcp_moves.load(Ordering::Relaxed);
        {
            let _g = lock(&sa.udp_rx);
            wait("A 发现 UDP 不通", 5, || !sa.udp_live());
            a.hub.to_net(Out::Move { target: b.id_str.clone(), epoch: 1, seq: 1, x: 5, y: 5 });
            wait("Move 改走 TCP", 5, || b.net.stats.tcp_moves.load(Ordering::Relaxed) > tcp0);
        }
        wait("A 的 UDP 恢复", 5, || sa.udp_live());
        std::thread::sleep(Duration::from_millis(300));
        let (tcp1, udp1) = (b.net.stats.tcp_moves.load(Ordering::Relaxed), b.net.stats.udp_moves.load(Ordering::Relaxed));
        a.hub.to_net(Out::Move { target: b.id_str.clone(), epoch: 1, seq: 2, x: 6, y: 6 });
        wait("UDP Move 到达", 5, || b.net.stats.udp_moves.load(Ordering::Relaxed) > udp1);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(b.net.stats.tcp_moves.load(Ordering::Relaxed), tcp1);
    }

    #[test]
    fn quiet_peer_releases_keys_but_keeps_session() {
        let (a, b) = pair();
        let sb = b.net.current().unwrap();
        let id = a.net.current().unwrap().id;
        let s0 = a.net.stats.stales.load(Ordering::Relaxed);
        let t0 = Instant::now();
        {
            let _g = lock(&sb.tx);
            wait("A 抬起按键", 4, || a.net.stats.stales.load(Ordering::Relaxed) > s0);
        }
        assert!(t0.elapsed() >= Duration::from_millis(1000));
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(a.net.current().unwrap().id, id, "会话不应断开");
        assert_eq!(a.net.stats.stales.load(Ordering::Relaxed), s0 + 1);
    }

    #[test]
    fn cancel_clip_drops_incoming_image() {
        let (a, b) = pair();
        let sb = b.net.current().unwrap();
        let raw = test_dib(100_000);
        let z = deflate(&raw).concat();
        assert!(z.len() > CHUNK);
        let hdr = |id: u32| proto::encode_msg(&Msg::ClipStart { id, format: 8, raw_len: raw.len() as u32 });
        sb.send_plain(&hdr(777)).unwrap();
        sb.send_plain(&proto::encode_chunk(777, 0, &z[..CHUNK])).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        a.hub.to_net(Out::CancelClip);
        wait("A 处理取消", 5, || a.net.clip_gen.load(Ordering::Relaxed) == 1);
        sb.send_plain(&proto::encode_chunk(777, CHUNK as u32, &z[CHUNK..])).unwrap();
        sb.send_plain(&proto::encode_end(777, z.len() as u32)).unwrap();
        assert!(next_desktop_opt(&a.desktop, 1).is_none(), "取消后不应再拼出这张图");
        sb.send_plain(&hdr(778)).unwrap();
        sb.send_plain(&proto::encode_chunk(778, 0, &z[..CHUNK])).unwrap();
        sb.send_plain(&proto::encode_abort(778)).unwrap();
        sb.send_plain(&proto::encode_chunk(778, CHUNK as u32, &z[CHUNK..])).unwrap();
        sb.send_plain(&proto::encode_end(778, z.len() as u32)).unwrap();
        assert!(next_desktop_opt(&a.desktop, 1).is_none(), "作废后不应再拼出这张图");
        sb.send_plain(&hdr(779)).unwrap();
        sb.send_plain(&proto::encode_chunk(779, 0, &z)).unwrap();
        sb.send_plain(&proto::encode_end(779, z.len() as u32)).unwrap();
        match next_desktop(&a.desktop, 5) {
            ToDesktop::ClipData { blob: mut d, .. } => {
                assert_eq!(d.format, 8);
                assert!(bytes(&mut d) == raw);
            }
            m => panic!("{m:?}"),
        }
    }

    #[test]
    fn wrong_key_does_not_connect() {
        let (pa, pb) = (free_port(), free_port());
        let a = node("A", pa, String::new(), &config::new_key_hex(), Layout::default(), 0);
        let b = node("B", pb, format!("127.0.0.1:{pa}"), &config::new_key_hex(), Layout::default(), 0);
        wait("报告密钥不一致", 10, || b.hub.status().last_error.contains("密钥") && a.hub.status().last_error.contains("密钥"));
        assert!(!a.hub.status().connected && !b.hub.status().connected);
        assert!(a.net.current().is_none() && b.net.current().is_none());
    }

    #[test]
    fn invalid_key_never_dials() {
        let (pa, pb) = (free_port(), free_port());
        let a = node("A", pa, String::new(), &config::new_key_hex(), Layout::default(), 0);
        let b = node("B", pb, format!("127.0.0.1:{pa}"), "not-a-key", Layout::default(), 0);
        wait("报告密钥无效", 5, || b.hub.status().last_error == "密钥无效");
        std::thread::sleep(Duration::from_millis(500));
        assert!(a.net.current().is_none());
        assert!(a.hub.status().last_error.is_empty());
    }

    #[test]
    fn handshake_deadline_is_absolute() {
        let (mut c, mut s) = tcp_pair();
        let t = std::thread::spawn(move || {
            for i in 0..40 {
                if c.write_all(&[MAGIC.get(i).copied().unwrap_or(0)]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let t0 = Instant::now();
        let mut dl = Deadline { s: &mut s, until: Instant::now() + Duration::from_millis(300) };
        let e = handshake(&mut dl, &psk(), Role::Server(&no_reflect)).err().expect("应超时");
        assert!(matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock), "{e:?}");
        assert!(t0.elapsed() < Duration::from_millis(1000));
        drop(s);
        let _ = t.join();
    }

    #[test]
    fn first_frame_cap_and_auth_fail_kind() {
        let (mut c, mut s) = tcp_pair();
        c.write_all(&((MAX_FIRST_FRAME as u32) + 1).to_le_bytes()).unwrap();
        let e = read_frame(&mut s, &mut Opener::new(&psk()), MAX_FIRST_FRAME).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(!is_auth_fail(&e));
        let (mut c, mut cc, mut s, mut sc) = hs_pair(psk(), [0x43; 32]);
        write_frame(&mut c, &mut cc.tx, &proto::encode_msg(&Msg::Yield { epoch: 0 })).unwrap();
        assert!(is_auth_fail(&read_frame(&mut s, &mut sc.rx, MAX_FIRST_FRAME).unwrap_err()));
    }

    #[test]
    fn pure_rules() {
        assert_eq!(move_route(true, true), (true, false));
        assert_eq!(move_route(true, false), (true, true));
        assert_eq!(move_route(false, false), (false, true));
        assert_eq!(move_route(false, true), (false, true));
        let t = Instant::now();
        let l = LastMove { sid: 1, mv: UdpMsg::Hi, at: t, repaired: false };
        assert!(!l.due(t + Duration::from_millis(50), false));
        assert!(l.due(t + REPAIR_AFTER, false));
        assert!(l.due(t + Duration::from_millis(10), true));
        assert!(!l.due(t + REPAIR_FOR, true));
        let r = LastMove { repaired: true, ..l };
        assert!(!r.due(t + Duration::from_millis(500), false));
        assert!(r.due(t + Duration::from_millis(2500), true));
        let x = Layout::default();
        let y = Layout { side: Side::Left, offset: 10, scale: 1.0 };
        assert!(adopt_layout(1, &x, &y, 2, 5, 9));
        assert!(!adopt_layout(2, &x, &y, 2, 9, 5));
        assert!(adopt_layout(2, &x, &y, 2, 5, 9));
        assert!(!adopt_layout(2, &x, &x, 2, 5, 9));
        assert!(!adopt_layout(2, &x, &y, 2, 5, 0));
        assert!(!adopt_layout(3, &x, &y, 2, 5, 9));
        // 画布 LWW + node_id tie-break
        let mut na = BTreeMap::new();
        na.insert("a".into(), NodePos { x: 0, y: 0, scale: 1.0 });
        let mut nb = BTreeMap::new();
        nb.insert("a".into(), NodePos { x: 100, y: 0, scale: 1.0 });
        assert!(adopt_canvas(1, &na, 2, &nb, "node-b", "node-a", 9, 1));
        assert!(!adopt_canvas(2, &na, 1, &nb, "node-a", "node-b", 1, 9));
        assert!(adopt_canvas(2, &na, 2, &nb, "node-a", "node-b", 9, 1));
        assert!(!adopt_canvas(2, &na, 2, &nb, "node-b", "node-a", 1, 9));
        assert!(!adopt_canvas(2, &na, 2, &na, "node-a", "node-b", 1, 9));

        let s = config::ShareCfg { mouse: true, keyboard: true, rev: 2 };
        assert!(adopt_share(&s, false, true, 3, 9, 5));
        assert!(!adopt_share(&s, false, true, 1, 5, 9));
        assert!(adopt_share(&s, false, true, 2, 5, 9));
        assert!(!adopt_share(&s, false, true, 2, 9, 5));
        assert!(!adopt_share(&s, true, true, 2, 5, 9));
        assert!(!adopt_share(&s, false, true, 2, 5, 0));
        let now = 1_700_000_000_000u64;
        assert!(layout_sane(&y, now + 1000, now));
        assert!(layout_sane(&y, now + MAX_REV_AHEAD, now));
        assert!(!layout_sane(&y, now + MAX_REV_AHEAD + 1, now));
        assert!(!layout_sane(&y, u64::MAX, now));
        assert!(!layout_sane(&Layout { offset: i32::MIN, ..y }, now, now));
        assert!(!layout_sane(&Layout { scale: f64::NAN, ..y }, now, now));
        assert!(!layout_sane(&Layout { scale: 0.0, ..y }, now, now));
        let mut map = HashMap::new();
        map.insert("1.2.3.4".to_string(), t + SELF_BACKOFF);
        assert!(self_blocked(&mut map, "1.2.3.4", t));
        assert!(!self_blocked(&mut map, "1.2.3.4", t + SELF_BACKOFF));
        assert!(map.is_empty());
        assert!(show_notice(false, true, false));
        assert!(show_notice(false, false, true));
        assert!(!show_notice(false, false, false));
        assert!(!show_notice(true, true, true));
        assert_eq!(peer_literal_ip(" 10.0.0.2:5 "), Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2))));
        assert_eq!(peer_literal_ip("10.0.0.2"), Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2))));
        assert!(peer_literal_ip("[::1]").is_some());
        assert_eq!(peer_literal_ip("my-pc"), None);
        assert!(other_peer_busy(1, 2, Duration::from_millis(500)));
        assert!(!other_peer_busy(1, 2, Duration::from_secs(3)));
        assert!(!other_peer_busy(1, 1, Duration::from_millis(500)));
        assert!(!other_peer_busy(0, 2, Duration::from_millis(500)));
        assert!(per_datagram_err(&io::Error::from_raw_os_error(10040)));
        assert!(per_datagram_err(&io::Error::from(io::ErrorKind::ConnectionReset)));
        assert!(!per_datagram_err(&io::Error::from_raw_os_error(10038)));
        let mut c = Config { key: config::new_key_hex(), ..Default::default() };
        let sig = CfgSig::of(&c);
        c.name = "别的名字".into();
        assert_eq!(CfgSig::of(&c), sig);
        c.port += 1;
        assert_ne!(CfgSig::of(&c), sig);
    }

    #[test]
    fn resolve_peer_literals() {
        let v = |p: &str| resolve_peer(p, 47900).unwrap();
        let sa = |s: &str| vec![s.parse::<SocketAddr>().unwrap()];
        assert_eq!(v("10.0.0.2"), sa("10.0.0.2:47900"));
        assert_eq!(v(" 10.0.0.2:5 "), sa("10.0.0.2:5"));
        assert_eq!(v("fe80::1"), sa("[fe80::1]:47900"));
        assert_eq!(v("[::1]"), sa("[::1]:47900"));
        assert_eq!(v("[::1]:9"), sa("[::1]:9"));
        assert!(resolve_peer("host:notaport", 1).is_err());
    }

    #[test]
    fn self_connect_detected() {
        let key = config::new_key_hex();
        let p = free_port();
        let peer = format!("127.0.0.1:{p}");
        let a = node("A", p, peer.clone(), &key, Layout::default(), 0);
        wait("报告连到自己", 10, || a.hub.status().last_error == ERR_SELF);
        assert!(lock(&a.net.self_addrs).get(&peer).is_some_and(|&until| until > Instant::now()));
        let n = a.net.stats.reflect_rejects.load(Ordering::Relaxed);
        assert!(n >= 1);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(a.net.stats.reflect_rejects.load(Ordering::Relaxed), n);
        assert!(a.net.current().is_none());
        assert!(!a.hub.status().connected);
        assert!(!a.input.try_iter().any(|m| matches!(m, ToInput::PeerUp { .. })));
    }

    #[test]
    fn moves_fall_back_to_tcp_without_udp() {
        let key = config::new_key_hex();
        let (pa, pb) = (free_port(), free_port());
        let _block = UdpSocket::bind(("127.0.0.1", pb)).unwrap();
        let a = node("A", pa, String::new(), &key, Layout::default(), 0);
        let b = node("B", pb, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0);
        assert!(b.net.udp.get().is_none());
        wait("双方连上", 10, || a.hub.status().connected && b.hub.status().connected);
        wait("B 报 UDP 不可用", 5, || b.hub.status().last_error == ERR_UDP_DOWN);
        a.hub.to_net(Out::Move { target: b.id_str.clone(), epoch: 1, seq: 1, x: 5, y: 5 });
        wait("TCP Move 到达并补发", 5, || b.net.stats.tcp_moves.load(Ordering::Relaxed) >= 2);
        wait("A 报 UDP 不通", 6, || a.hub.status().last_error == ERR_UDP_DOWN);
        assert!(a.hub.status().connected);
    }

    #[test]
    fn config_change_restarts_session() {
        let key = config::new_key_hex();
        let (pa, pb) = (free_port(), free_port());
        let a = node("A", pa, String::new(), &key, Layout::default(), 0);
        let b = node("B", pb, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0);
        wait("双方连上", 10, || a.net.current().is_some() && b.net.current().is_some());
        let old = a.net.current().unwrap().id;
        // 换配对密钥：旧会话断开，两端同时换新密钥后重连为新会话
        let new_key = config::new_key_hex();
        a.hub.cfg.write().unwrap().key = new_key.clone();
        b.hub.cfg.write().unwrap().key = new_key;
        wait("用新密钥重连", 10, || a.net.current().is_some_and(|s| s.id != old) && a.hub.status().connected);
    }

    // ───── 多机（Issue #3）端到端测试 ─────

    #[test]
    fn three_node_gossip_auto_mesh_canvas_lww_and_broadcast() {
        // 拓扑：B 只配置了 A，C 只配置了 A；A 收到两者后通过 Msg::Peers gossip 让 B ↔ C 自动建连形成全网格！
        let key = config::new_key_hex();
        let (pa, pb, pc) = (free_port(), free_port(), free_port());
        let a = node_with_id("A", "node-0001".into(), pa, String::new(), &key, Layout::default(), 0, 1001);
        let b = node_with_id("B", "node-0002".into(), pb, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0, 1002);
        let c = node_with_id("C", "node-0003".into(), pc, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0, 1003);

        // 等待 3 节点全部互相连上（每台 connected_count == 2）
        wait("3 机通过 gossip 自动形成全网格", 15, || {
            a.hub.status().connected_count() == 2
                && b.hub.status().connected_count() == 2
                && c.hub.status().connected_count() == 2
        });

        // Canvas LWW 收敛：A 修改画布并广播，B 与 C 全部收敛到相同坐标与 rev
        let mut nodes = BTreeMap::new();
        nodes.insert("node-0001".into(), NodePos { x: 0, y: 0, scale: 1.0 });
        nodes.insert("node-0002".into(), NodePos { x: 1920, y: 0, scale: 1.0 });
        nodes.insert("node-0003".into(), NodePos { x: 3840, y: 120, scale: 1.25 });
        let rev = config::now_ms().max(100);
        {
            let mut cfg = a.hub.cfg.write().unwrap();
            cfg.canvas = CanvasCfg { rev, nodes: nodes.clone() };
        }
        a.hub.broadcast(Msg::Canvas { rev, nodes: nodes.clone() });
        wait("B/C 画布收敛到最新 rev", 10, || {
            b.hub.cfg().canvas.rev == rev
                && c.hub.cfg().canvas.rev == rev
                && b.hub.cfg().canvas.nodes == nodes
                && c.hub.cfg().canvas.nodes == nodes
        });

        // 剪贴板文字广播：B 复制一次，A 与 C 都直接收到，且携带来源 node-0002
        b.hub.broadcast(Msg::ClipText { text: "三机同步测试".into() });
        match next_desktop(&a.desktop, 5) {
            ToDesktop::ClipText { from_id, text, .. } => {
                assert_eq!(from_id, "node-0002");
                assert_eq!(text, "三机同步测试");
            }
            m => panic!("A expected ClipText, got {m:?}"),
        }
        match next_desktop(&c.desktop, 5) {
            ToDesktop::ClipText { from_id, text, .. } => {
                assert_eq!(from_id, "node-0002");
                assert_eq!(text, "三机同步测试");
            }
            m => panic!("C expected ClipText, got {m:?}"),
        }

        // UDP 多会话分流：B 和 C 同时向 A 发 UDP Move，A 能分别解密并投递
        wait("三机 UDP 打通", 8, || {
            b.net.session_by_id("node-0001").is_some_and(|s| s.udp_live())
                && c.net.session_by_id("node-0001").is_some_and(|s| s.udp_live())
        });
        let u0 = a.net.stats.udp_moves.load(Ordering::Relaxed);
        b.hub.to_net(Out::Move { target: "node-0001".into(), epoch: 1, seq: 1, x: 10, y: 20 });
        c.hub.to_net(Out::Move { target: "node-0001".into(), epoch: 1, seq: 1, x: 30, y: 40 });
        wait("A 收到来自 B 与 C 的 UDP Move", 5, || a.net.stats.udp_moves.load(Ordering::Relaxed) >= u0 + 2);
    }

    #[test]
    fn legacy_v015_peer_interop_and_bridge() {
        // 模拟一台旧版 v0.1.5 客户端（不带 node_id、caps 无 CAP_MULTI）连入新版多机节点 A
        let key = config::new_key_hex();
        let psk_bytes = config::parse_key(&key).unwrap();
        let pa = free_port();
        let a = node_with_id("A", "node-new-a".into(), pa, String::new(), &key, Layout::default(), 0, 2001);
        wait("A 监听就绪", 5, || TcpStream::connect(("127.0.0.1", pa)).is_ok());

        let mut s = TcpStream::connect(("127.0.0.1", pa)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut ch = handshake(&mut s, &psk_bytes, Role::Client(crypto::random32())).unwrap();
        // 旧版 Hello（node_id 为空、caps 无 CAP_MULTI）
        let legacy_hello = Msg::Hello {
            ver: PROTO_VERSION,
            name: "LegacyPC".into(),
            monitors: vec![crate::geom::Rect::new(0, 0, 1920, 1080)],
            udp_port: 0,
            id: 9999,
            dpis: vec![96],
            caps: proto::CAP_KBD | proto::CAP_AUDIO | proto::CAP_SHARE,
            num: 2,
            app: "0.1.5".into(),
            node_id: String::new(),
            listen_port: 0,
            lan_ips: Vec::new(),
            hidden_monitors: Vec::new(),
            hidden_dpis: Vec::new(),
            orientations: Vec::new(),
            hidden_orientations: Vec::new(),
        };
        write_frame(&mut s, &mut ch.tx, &proto::encode_msg(&legacy_hello)).unwrap();

        // 应分配合成 node_id = "legacy:127.0.0.1"
        wait("A 识别旧版对端并上线", 5, || a.hub.status().peers.contains_key("legacy:127.0.0.1"));
        let peer_rt = a.hub.status().peers.get("legacy:127.0.0.1").unwrap().clone();
        assert_eq!(peer_rt.name, "LegacyPC");
        assert_eq!(peer_rt.caps & CAP_MULTI, 0);

        // 广播 Msg::AudioRoute("all") 与 Msg::Canvas：旧版对端必须只收到桥接后的 Msg::Audio("both") 与 Msg::Layout，绝不收到 AudioRoute / Canvas / Peers
        a.hub.broadcast(Msg::AudioRoute { target: "all".into(), rev: 50 });
        a.hub.broadcast(Msg::Peers {
            peers: vec![PeerGossip { node_id: "node-x".into(), name: "X".into(), addrs: vec!["127.0.0.1:47900".into()] }],
        });
        let mut saw_audio_both = false;
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !saw_audio_both {
            let plain = read_frame(&mut s, &mut ch.rx, MAX_FRAME).unwrap();
            match proto::decode_frame(&plain) {
                Some(Frame::Msg(Msg::Audio { mode, rev })) => {
                    assert_eq!(mode, "both");
                    assert_eq!(rev, 50);
                    saw_audio_both = true;
                }
                Some(Frame::Msg(Msg::Peers { .. } | Msg::Canvas { .. } | Msg::AudioRoute { .. })) => {
                    panic!("绝不能向不支持 CAP_MULTI 的旧版对端发送多机专用消息");
                }
                _ => {}
            }
        }
        assert!(saw_audio_both, "应收到桥接后的 Msg::Audio(both)");
    }

    #[test]
    fn cloned_node_id_auto_heals_and_connects() {
        // 模拟两台机器复制了同一份 config.toml（相同的 node_id，不同的进程 instance_id）：
        // 服务端（id=4002）回发 Hello 后拒绝，客户端（id=4001 < 4002）收到后自动重生成 node_id 并成功建连！
        let key = config::new_key_hex();
        let (pa, pb) = (free_port(), free_port());
        let dup_id = "deadbeefcafebabe".to_string();
        let a = node_with_id("A", dup_id.clone(), pa, String::new(), &key, Layout::default(), 0, 4002);
        let b = node_with_id("B", dup_id.clone(), pb, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0, 4001);
        wait("克隆 node_id 自动自愈并建连", 10, || {
            a.hub.status().connected && b.hub.status().connected && a.hub.cfg().node_id != b.hub.cfg().node_id
        });
        assert_eq!(a.hub.cfg().node_id, dup_id);
        assert_ne!(b.hub.cfg().node_id, dup_id);
        assert_eq!(b.hub.cfg().node_id.len(), 16);
    }

    #[test]
    fn fresh_high_node_id_joining_existing_3pc_canvas_does_not_clobber_cluster() {
        // 回归测试（#38 Bug 1）：
        // 已有集群 B ("1111...") + C ("2222...") 拥有稳定画布（canvas.rev == layout.rev == rev0 > 0）。
        // 全新节点 A（node_id "ffff..." > B, C；canvas.rev == 0；layout.rev == 0）连入 B 时，
        // B 会先发 Msg::Layout(rev0) 再发 Msg::Canvas(rev0, {B, C})。
        // A 绝不能在 apply_layout 里把自己的 canvas.rev 抬高到 rev0 进而借高 node_id 覆写 B/C 抹掉 C！
        let key = config::new_key_hex();
        let (pb, pc, pa) = (free_port(), free_port(), free_port());
        let id_b = "1111111111111111".to_string();
        let id_c = "2222222222222222".to_string();
        let id_a = "ffff000000000000".to_string();

        let rev0 = config::now_ms().saturating_sub(2_000).max(5_000);
        let pos_b = NodePos { x: 0, y: 0, scale: 1.0 };
        let pos_c = NodePos { x: 1920, y: 240, scale: 1.25 };
        let mut init_nodes = BTreeMap::new();
        init_nodes.insert(id_b.clone(), pos_b);
        init_nodes.insert(id_c.clone(), pos_c);

        let b = node_with_id("B", id_b.clone(), pb, String::new(), &key, Layout::default(), 0, 5001);
        let c = node_with_id("C", id_c.clone(), pc, format!("127.0.0.1:{pb}"), &key, Layout::default(), 0, 5002);
        wait("B 与 C 先建连", 10, || b.hub.status().connected_count() == 1 && c.hub.status().connected_count() == 1);
        {
            let mut gb = b.hub.cfg.write().unwrap();
            gb.canvas = CanvasCfg { rev: rev0, nodes: init_nodes.clone() };
            gb.layout.rev = rev0;
        }
        b.hub.broadcast(Msg::Canvas { rev: rev0, nodes: init_nodes.clone() });
        wait("B 与 C 画布及 layout.rev 收敛到 rev0", 10, || {
            c.hub.cfg().canvas.rev == rev0 && c.hub.cfg().canvas.nodes == init_nodes && c.hub.cfg().layout.rev == rev0
        });

        // 新节点 A（高 node_id，canvas.rev=0，layout.rev=0）加入连向 B
        let a = node_with_id("A", id_a.clone(), pa, format!("127.0.0.1:{pb}"), &key, Layout::default(), 0, 5003);
        wait("三机全部成网且画布包含 A/B/C 且保留 B/C 原始坐标", 15, || {
            let ca = a.hub.cfg().canvas;
            let cb = b.hub.cfg().canvas;
            let cc = c.hub.cfg().canvas;
            a.hub.status().connected_count() == 2
                && b.hub.status().connected_count() == 2
                && c.hub.status().connected_count() == 2
                && ca.rev > rev0
                && ca.rev == cb.rev
                && cb.rev == cc.rev
                && ca.nodes == cb.nodes
                && cb.nodes == cc.nodes
                && ca.nodes.get(&id_b) == Some(&pos_b)
                && ca.nodes.get(&id_c) == Some(&pos_c)
                && ca.nodes.contains_key(&id_a)
        });
    }

    #[test]
    fn blocked_peer_never_auto_reconnects_via_inbound_or_gossip_until_reconnected() {
        // 回归测试：3 机网格 A + B + C 下，A 手动点 `×` 断开 C 后：
        // 1) C 主动回拨（inbound）被拒绝；
        // 2) B 向 A 广播 Peers gossip 也被过滤；
        // 3) A ↔ B 正常保持在线，A 不会在 1~2 秒后重新自动连上 C；
        // 4) 用户在连接页点「重连」后，A 解除拦截并立即重连 C。
        let key = config::new_key_hex();
        let (pa, pb, pc) = (free_port(), free_port(), free_port());
        let a = node_with_id("A", "node-0001".into(), pa, String::new(), &key, Layout::default(), 0, 6001);
        let b = node_with_id("B", "node-0002".into(), pb, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0, 6002);
        let c = node_with_id("C", "node-0003".into(), pc, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0, 6003);

        wait("3 机初始成网", 15, || {
            a.hub.status().connected_count() == 2
                && b.hub.status().connected_count() == 2
                && c.hub.status().connected_count() == 2
        });

        // A 手动断开 C 并写入 blocked_peers
        {
            let mut cfg = a.hub.cfg.write().unwrap();
            cfg.blocked_peers.push(config::BlockedPeer {
                node_id: "node-0003".into(),
                name: "C".into(),
                config_addr: String::new(),
                addr: format!("127.0.0.1:{pc}"),
                source: "inbound".into(),
                hidden: false,
            });
        }
        a.hub.to_net(Out::DisconnectPeer { node_id: "node-0003".into() });
        wait("A 已断开 C", 5, || !a.hub.status().peers.contains_key("node-0003"));

        // 显式触发 B 向 A 重发 gossip，并等待 2.8 秒（足以覆盖 C 的 2 秒自动重拨周期）
        b.hub.send_to(
            "node-0001",
            Msg::Peers {
                peers: vec![PeerGossip {
                    node_id: "node-0003".into(),
                    name: "C".into(),
                    addrs: vec![format!("127.0.0.1:{pc}")],
                }],
            },
        );
        std::thread::sleep(Duration::from_millis(2800));
        assert_eq!(a.hub.status().connected_count(), 1, "A 应仅保持与 B 连接，绝不自动重连 C");
        assert!(a.hub.status().peers.contains_key("node-0002"));
        assert!(!a.hub.status().peers.contains_key("node-0003"));

        // 用户在连接页点「重连」：解封并发 Out::ReconnectPeer
        {
            let mut cfg = a.hub.cfg.write().unwrap();
            cfg.unblock_peer("node-0003", "", pa);
        }
        a.hub.to_net(Out::ReconnectPeer {
            node_id: "node-0003".into(),
            addrs: vec![format!("127.0.0.1:{pc}")],
        });
        wait("点重连后 A 与 C 立即恢复连接", 10, || {
            a.hub.status().connected_count() == 2 && a.hub.status().peers.contains_key("node-0003")
        });
    }

    #[test]
    fn peer_pause_syncs_bidirectionally_and_isolates_clipboard_to_unpaused_peers() {
        let key = config::new_key_hex();
        let (pa, pb, pc) = (free_port(), free_port(), free_port());
        let a = node_with_id("A", "node-0001".into(), pa, String::new(), &key, Layout::default(), 0, 7001);
        let b = node_with_id("B", "node-0002".into(), pb, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0, 7002);
        let c = node_with_id("C", "node-0003".into(), pc, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0, 7003);

        wait("3 机成网", 15, || {
            a.hub.status().connected_count() == 2
                && b.hub.status().connected_count() == 2
                && c.hub.status().connected_count() == 2
        });

        // A 单独暂停与 C 的共享，发送 Msg::PeerPause 给 C
        let rev = config::now_ms().max(100);
        {
            let mut cfg = a.hub.cfg.write().unwrap();
            cfg.set_peer_paused("node-0003", "", true, rev);
        }
        a.hub.send_to("node-0003", Msg::PeerPause { paused: true, rev });

        wait("C 自动同步与 A 的单机暂停状态", 5, || {
            c.hub.cfg().is_peer_paused("node-0001", "") && !b.hub.cfg().is_peer_paused("node-0001", "")
        });

        // 清空可能积压的 Status 事件后测试剪贴板广播隔离：A 复制文字，B 收到，已暂停的 C 不收到
        while a.desktop.recv_timeout(Duration::from_millis(20)).is_ok() {}
        while b.desktop.recv_timeout(Duration::from_millis(20)).is_ok() {}
        while c.desktop.recv_timeout(Duration::from_millis(20)).is_ok() {}

        a.hub.broadcast(Msg::ClipText { text: "仅发未暂停节点".into() });
        let mut b_got_clip = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !b_got_clip {
            if let Ok(ToDesktop::ClipText { from_id, text, .. }) = b.desktop.recv_timeout(Duration::from_millis(200)) {
                assert_eq!(from_id, "node-0001");
                assert_eq!(text, "仅发未暂停节点");
                b_got_clip = true;
            }
        }
        assert!(b_got_clip, "未暂停节点 B 应收到剪贴板同步");

        let end_c = Instant::now() + Duration::from_millis(400);
        while Instant::now() < end_c {
            if let Ok(ToDesktop::ClipText { text, .. }) = c.desktop.recv_timeout(Duration::from_millis(50)) {
                panic!("已暂停节点 C 不应收到剪贴板文字：{text}");
            }
        }
    }

    #[test]
    fn three_node_clipboard_image_mouse_and_pause_stress() {
        // 3 机网格并发高压回归测试：
        //   1) A 在活跃 UDP 鼠标移动流（300 帧）期间连续广播 5 张 2 MB 压缩 CF_DIBV5 图片；
        //      验证 UDP 存活时剪贴板图片不被错误限速且 B / C 均完整逐字节收到；
        //   2) 途中 A 暂停 C 再恢复 C，验证暂停期间不误发 ClipForget、恢复后重发立刻到达 B 与 C；
        //   3) 全程 3 机零断连、零死锁。
        let key = config::new_key_hex();
        let (pa, pb, pc) = (free_port(), free_port(), free_port());
        let a = node_with_id("A", "node-s001".into(), pa, String::new(), &key, Layout::default(), 0, 8001);
        let b = node_with_id("B", "node-s002".into(), pb, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0, 8002);
        let c = node_with_id("C", "node-s003".into(), pc, format!("127.0.0.1:{pa}"), &key, Layout::default(), 0, 8003);

        wait("3 机网格就绪", 15, || {
            a.hub.status().connected_count() == 2
                && b.hub.status().connected_count() == 2
                && c.hub.status().connected_count() == 2
        });

        while a.desktop.try_recv().is_ok() {}
        while b.desktop.try_recv().is_ok() {}
        while c.desktop.try_recv().is_ok() {}

        let make_dib = |seed: u8| -> Vec<u8> {
            let (w, h) = (768i32, 680i32); // ~2.09 MB raw DIBV5
            let mut v = vec![0u8; 124 + (w as usize) * (h as usize) * 4];
            v[0..4].copy_from_slice(&124u32.to_le_bytes());
            v[4..8].copy_from_slice(&w.to_le_bytes());
            v[8..12].copy_from_slice(&(-h).to_le_bytes());
            v[12..14].copy_from_slice(&1u16.to_le_bytes());
            v[14..16].copy_from_slice(&32u16.to_le_bytes());
            v[16..20].copy_from_slice(&3u32.to_le_bytes());
            v[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
            v[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
            v[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
            v[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
            for (idx, px) in v[124..].chunks_exact_mut(4).enumerate() {
                px[0] = ((idx.wrapping_mul(3) ^ (seed as usize)) & 0xFF) as u8;
                px[1] = (((idx >> 6) + seed as usize) & 0xFF) as u8;
                px[2] = seed;
                px[3] = 0xFF;
            }
            v
        };

        let send_img = |hub: &Arc<Hub>, raw: Vec<u8>| {
            let raw_len = raw.len() as u32;
            let (tx, rx) = crate::hub::fanout_stream(1024 * 1024);
            hub.to_net(Out::ClipStream { format: crate::clip::CF_DIBV5, raw_len, data: rx });
            std::thread::spawn(move || {
                let comp = miniz_oxide::deflate::compress_to_vec(&raw, 1);
                for chunk in comp.chunks(32 * 1024) {
                    if !tx.send(chunk.to_vec(), &|| true) {
                        return;
                    }
                }
                tx.finish();
            });
        };

        // 后台向 B 持续发 300 帧活跃鼠标移动，验证 UDP 存活时大图照常高速送达
        let hub_mv = a.hub.clone();
        let mv_handle = std::thread::spawn(move || {
            for seq in 1..=300u32 {
                hub_mv.to_net(Out::Move {
                    target: "node-s002".into(),
                    epoch: 1,
                    seq,
                    x: (seq % 1000) as i32,
                    y: (seq % 600) as i32,
                });
                std::thread::sleep(Duration::from_millis(4));
            }
        });

        let wait_img = |rx: &crossbeam_channel::Receiver<ToDesktop>, want_hash: u64, label: &str| {
            let deadline = Instant::now() + Duration::from_secs(12);
            while Instant::now() < deadline {
                if let Ok(ToDesktop::ClipData { blob, .. }) = rx.recv_timeout(Duration::from_millis(100)) {
                    if blob.hash == want_hash {
                        return;
                    }
                }
            }
            panic!("{label} 未在时限内收到预期图片");
        };

        // 连续 4 张 2 MB 大图在鼠标活跃期间同时送达 B 与 C
        for round in 1..=4u8 {
            let raw = make_dib(round.wrapping_mul(37));
            let want = crate::clip::hash_image(crate::clip::CF_DIBV5, &raw);
            send_img(&a.hub, raw);
            wait_img(&b.desktop, want, &format!("B round {round}"));
            wait_img(&c.desktop, want, &format!("C round {round}"));
        }
        let _ = mv_handle.join();

        // 单机暂停 C -> 发第 5 张大图 -> 仅 B 收到，A 不收到 C 误回的 PeerForget
        let rev1 = config::now_ms().max(200);
        {
            let mut cfg = a.hub.cfg.write().unwrap();
            cfg.set_peer_paused("node-s003", "", true, rev1);
        }
        a.hub.send_to("node-s003", Msg::PeerPause { paused: true, rev: rev1 });
        wait("C 进入单机暂停", 5, || c.hub.cfg().is_peer_paused("node-s001", ""));

        while a.desktop.try_recv().is_ok() {}
        let raw5 = make_dib(205);
        let want5 = crate::clip::hash_image(crate::clip::CF_DIBV5, &raw5);
        send_img(&a.hub, raw5);
        wait_img(&b.desktop, want5, "B round 5 (C paused)");
        let check_end = Instant::now() + Duration::from_millis(250);
        while Instant::now() < check_end {
            if let Ok(ToDesktop::PeerForget) = a.desktop.try_recv() {
                panic!("单机暂停的 C 不应向 A 回发 ClipForget");
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        // 恢复 C -> 重发文本 -> B 与 C 均立即收到
        let rev2 = config::next_rev(rev1);
        {
            let mut cfg = a.hub.cfg.write().unwrap();
            cfg.set_peer_paused("node-s003", "", false, rev2);
        }
        a.hub.send_to("node-s003", Msg::PeerPause { paused: false, rev: rev2 });
        wait("C 恢复单机共享", 5, || !c.hub.cfg().is_peer_paused("node-s001", ""));

        a.hub.broadcast(Msg::ClipText { text: "stress-resumed-all-ok".into() });
        for (rx, name) in [(&b.desktop, "B"), (&c.desktop, "C")] {
            let mut got = false;
            let dl = Instant::now() + Duration::from_secs(5);
            while Instant::now() < dl && !got {
                if let Ok(ToDesktop::ClipText { text, .. }) = rx.recv_timeout(Duration::from_millis(100)) {
                    if text == "stress-resumed-all-ok" {
                        got = true;
                    }
                }
            }
            assert!(got, "恢复后 {name} 应立即收到剪贴板文字");
        }

        assert_eq!(a.hub.status().connected_count(), 2);
        assert_eq!(b.hub.status().connected_count(), 2);
        assert_eq!(c.hub.status().connected_count(), 2);
    }
}
