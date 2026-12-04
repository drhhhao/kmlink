//! 声音同步（支持双机与多机混音）：控制线程 + 采集发送线程 + 接收播放线程。
//!
//! 路由目标（config [audio] target，集群全局一致，通过 Msg::AudioRoute LWW 同步）：
//!   - `"off"`：关闭声音同步
//!   - `"all"`：全部播放（每台采集并向所有支持声音的对端发送，同时混音播放收到的全部对端流）
//!   - `<node_id>`：指定一台主机播放（仅该主机混音播放，其余已连接主机采集并定向发送给该主机；
//!     发送端在目标确认正在播放（AudioAck）且 UDP 发送成功时自动静音本机输出，断开/切换/超时立即恢复）。
//!   与旧版 2-PC 对端（无 CAP_MULTI）自动桥接 Msg::Audio（off/here/there/both）。
//!   “暂停共享”暂停本机采集与播放，不改变路由设置。

use crate::audio_cap::{self, Capture};
use crate::audio_play::{self, Render};
use crate::config::{self, AudioMode};
use crate::hub::Hub;
use crate::jitter::{self, FLAG_START, Jitter, MAX_PLAIN, SAMPLES};
use crate::proto::{self, CAP_AUDIO, CAP_MULTI, Msg};
use std::cell::UnsafeCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};

/// 控制线程多久看一次。
const TICK: Duration = Duration::from_millis(200);
/// 播放端多久回一次 Ack；发送端多久收不到就恢复本机声音。
const ACK_EVERY: Duration = Duration::from_secs(1);
const ACK_STALE: Duration = Duration::from_secs(3);
/// 静音门限（峰值，约 -80 dBFS）和挂起时间（包数：200ms）。
const GATE: f32 = 1e-4;
const GATE_HANG: u32 = 40;
/// 这么久没收到包且缓冲放空：关掉输出流（不占声卡）。
const PLAY_IDLE: Duration = Duration::from_secs(2);
/// 打开采集/输出失败后多久重试。
const RETRY: Duration = Duration::from_secs(2);
/// 收包环：256 包（8 路对端各 32 包 = 160ms，play 线程每包唤醒取走）。
const RING: usize = 256;
/// 无锁活跃音频会话槽位数（远大于 MAX_PEERS=8）。
const ACTIVE_SLOTS: usize = 16;
/// 对方的 rev 至多比本机时间超前这么多（毫秒）。
const MAX_REV_AHEAD: u64 = 24 * 3600 * 1000;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    crate::smooth::now_us() as u64 / 1000
}

// ---------- net-udp → audio-play 的无锁单生产者单消费者环 ----------

struct Slot {
    sid: u64,
    len: usize,
    arrive_us: u32,
    data: [u8; MAX_PLAIN],
}

struct Ring {
    slots: Box<[UnsafeCell<Slot>]>,
    /// 写过的总数 / 读过的总数。
    head: AtomicUsize,
    tail: AtomicUsize,
}

// 只有 net-udp 写、只有当前 play 线程读（换 play 线程前旧的已 join）
unsafe impl Sync for Ring {}

impl Ring {
    fn new() -> Ring {
        let slots = (0..RING)
            .map(|_| UnsafeCell::new(Slot { sid: 0, len: 0, arrive_us: 0, data: [0; MAX_PLAIN] }))
            .collect();
        Ring { slots, head: AtomicUsize::new(0), tail: AtomicUsize::new(0) }
    }
    /// 满了返回 false（丢这一包）。
    fn push(&self, sid: u64, data: &[u8], arrive_us: u32) -> bool {
        if data.len() > MAX_PLAIN {
            return false;
        }
        let h = self.head.load(Ordering::Relaxed);
        if h.wrapping_sub(self.tail.load(Ordering::Acquire)) >= RING {
            return false;
        }
        // SAFETY：单生产者；这个槽读者已经读完（tail 之后）
        let s = unsafe { &mut *self.slots[h % RING].get() };
        s.sid = sid;
        s.len = data.len();
        s.arrive_us = arrive_us;
        s.data[..data.len()].copy_from_slice(data);
        self.head.store(h.wrapping_add(1), Ordering::Release);
        true
    }
    fn pop(&self, f: impl FnOnce(u64, &[u8], u32)) -> bool {
        let t = self.tail.load(Ordering::Relaxed);
        if t == self.head.load(Ordering::Acquire) {
            return false;
        }
        // SAFETY：单消费者；head 之前的槽写者已经写完
        let s = unsafe { &*self.slots[t % RING].get() };
        f(s.sid, &s.data[..s.len], s.arrive_us);
        self.tail.store(t.wrapping_add(1), Ordering::Release);
        true
    }
    fn clear(&self) {
        while self.pop(|_, _, _| {}) {}
    }
}

/// 将多路对端音频流混音相加并应用软限幅（单路保持线性，多路超过 ±0.8 平滑 tanh 过渡到 ±1.0）。
pub fn mix_streams(streams: &[&[f32]], vol: f32, out: &mut [f32]) {
    out.fill(0.0);
    let v = vol.clamp(0.0, 1.0);
    if streams.is_empty() || v <= 0.0 {
        return;
    }
    if streams.len() == 1 {
        let s = streams[0];
        let n = out.len().min(s.len());
        for i in 0..n {
            out[i] = (s[i] * v).clamp(-1.0, 1.0);
        }
        return;
    }
    for &s in streams {
        let n = out.len().min(s.len());
        for i in 0..n {
            out[i] += s[i];
        }
    }
    for sample in out.iter_mut() {
        let x = *sample * v;
        *sample = if x.abs() <= 0.8 {
            x
        } else {
            x.signum() * (0.8 + 0.2 * ((x.abs() - 0.8) / 0.2).tanh())
        };
    }
}

// ---------- 对外接口 ----------

enum Note {
    Up { sid: u64, node_id: String, caps: u32, peer_id: u64, name: String },
    Down { sid: u64 },
    PeerMode { sid: u64, node_id: String, peer_id: u64, mode: String, rev: u64 },
    PeerRoute { sid: u64, node_id: String, peer_id: u64, target: String, rev: u64 },
    PeerAck { sid: u64, playing: bool },
    Quit(std::sync::mpsc::Sender<()>),
}

type SendFn = Box<dyn Fn(u64, &[u8]) -> bool + Send + Sync>;

/// net 和声音线程之间的接口。正式运行一个进程一个（main 里建）。
pub struct Port {
    hub: Arc<Hub>,
    /// 当前支持声音的活跃会话号集合（0 表示空槽）。net-udp 无锁查表放行。
    active_sids: [AtomicU64; ACTIVE_SLOTS],
    /// 当前采集发送目标会话号列表与版本号（audio-cap 只在版本号变化时读取）。
    send_targets: Mutex<Vec<u64>>,
    send_targets_ver: AtomicU64,
    /// 正在放（play 线程开着），net-udp 才往环里放。
    accept: AtomicBool,
    ring: OnceLock<Ring>,
    /// 有包到了：唤醒 play 线程（自动复位事件）。
    wake: OnceLock<isize>,
    notes: Mutex<VecDeque<Note>>,
    cv: Condvar,
    sender: OnceLock<SendFn>,
    /// play 线程能放（收到过对端包，且输出流开着或空闲关着但没打开失败）：控制线程据此回 Ack。
    playing: AtomicBool,
    /// 本机采集在发、最近一次发送成功了（单目标转发时据此决定是否静音本机）。
    send_ok: AtomicBool,
    pub tx_packets: AtomicU64,
    pub rx_packets: AtomicU64,
}

impl Port {
    pub fn new(hub: Arc<Hub>) -> Arc<Port> {
        Arc::new(Port {
            hub,
            active_sids: std::array::from_fn(|_| AtomicU64::new(0)),
            send_targets: Mutex::new(Vec::new()),
            send_targets_ver: AtomicU64::new(0),
            accept: AtomicBool::new(false),
            ring: OnceLock::new(),
            wake: OnceLock::new(),
            notes: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            sender: OnceLock::new(),
            playing: AtomicBool::new(false),
            send_ok: AtomicBool::new(false),
            tx_packets: AtomicU64::new(0),
            rx_packets: AtomicU64::new(0),
        })
    }

    /// net 启动时登记发送函数：(会话号, 明文) → 是否发出去了（加密、send_to 都在 net 里）。
    pub fn set_sender(&self, f: SendFn) {
        let _ = self.sender.set(f);
    }

    fn note(&self, n: Note) {
        lock(&self.notes).push_back(n);
        self.cv.notify_one();
    }

    fn add_active_sid(&self, sid: u64) {
        if sid == 0 {
            return;
        }
        if self.active_sids.iter().any(|a| a.load(Ordering::Acquire) == sid) {
            return;
        }
        for slot in &self.active_sids {
            if slot.compare_exchange(0, sid, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return;
            }
        }
    }

    fn remove_active_sid(&self, sid: u64) {
        if sid == 0 {
            return;
        }
        for slot in &self.active_sids {
            let _ = slot.compare_exchange(sid, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    fn has_active_sid(&self, sid: u64) -> bool {
        sid != 0 && self.active_sids.iter().any(|a| a.load(Ordering::Acquire) == sid)
    }

    fn set_send_targets(&self, targets: &[u64]) {
        let mut g = lock(&self.send_targets);
        if g.as_slice() != targets {
            g.clear();
            g.extend_from_slice(targets);
            self.send_ok.store(false, Ordering::Release);
            self.send_targets_ver.fetch_add(1, Ordering::Release);
        }
    }

    /// 收到对方 Hello（reader 线程）。
    pub fn session_up(&self, sid: u64, node_id: &str, caps: u32, peer_id: u64, name: &str) {
        if caps & CAP_AUDIO == 0 {
            self.remove_active_sid(sid);
            self.note(Note::Down { sid });
            return;
        }
        self.add_active_sid(sid);
        self.note(Note::Up {
            sid,
            node_id: node_id.to_string(),
            caps,
            peer_id,
            name: name.to_string(),
        });
    }

    /// 会话结束（任意 net 线程）。
    pub fn session_down(&self, sid: u64) {
        self.remove_active_sid(sid);
        self.note(Note::Down { sid });
    }

    /// 收到旧版 `Msg::Audio`（2-PC 模式）。
    pub fn peer_mode(&self, sid: u64, node_id: &str, peer_id: u64, mode: String, rev: u64) {
        self.note(Note::PeerMode { sid, node_id: node_id.to_string(), peer_id, mode, rev });
    }

    /// 收到多机 `Msg::AudioRoute`（`off | all | <node_id>`）。
    pub fn peer_route(&self, sid: u64, node_id: &str, peer_id: u64, target: String, rev: u64) {
        self.note(Note::PeerRoute { sid, node_id: node_id.to_string(), peer_id, target, rev });
    }

    pub fn peer_ack(&self, sid: u64, playing: bool) {
        self.note(Note::PeerAck { sid, playing });
    }

    /// net-udp 线程：解密后的声音包。只放进环、置事件，不阻塞。
    pub fn packet(&self, sid: u64, plain: &[u8], arrive_us: u32) {
        if !self.has_active_sid(sid) || !self.accept.load(Ordering::Acquire) {
            return;
        }
        let (Some(r), Some(&w)) = (self.ring.get(), self.wake.get()) else { return };
        if r.push(sid, plain, arrive_us) {
            self.rx_packets.fetch_add(1, Ordering::Relaxed);
            unsafe {
                let _ = SetEvent(HANDLE(w as *mut _));
            }
        }
    }

    fn send(&self, sid: u64, plain: &[u8]) -> bool {
        let ok = self.sender.get().is_some_and(|f| f(sid, plain));
        if ok {
            self.tx_packets.fetch_add(1, Ordering::Relaxed);
        }
        ok
    }

    /// 暂停状态变化时立刻唤醒声音控制线程重新计算采集/播放目标。
    pub fn notify_pause_changed(&self) {
        self.cv.notify_one();
    }

    /// 退出前：停线程、恢复本机静音（最多等 1 秒）。
    pub fn shutdown(&self) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.note(Note::Quit(tx));
        let _ = rx.recv_timeout(Duration::from_secs(1));
    }
}

/// 起控制线程。
pub fn spawn(port: Arc<Port>) {
    let r = std::thread::Builder::new().name("audio-ctl".into()).stack_size(256 * 1024).spawn(move || Ctl::new(port).run());
    if let Err(e) = r {
        crate::log!("声音：控制线程启动失败：{e}");
    }
}

// ---------- 控制线程 ----------

struct Worker {
    stop: Arc<AtomicBool>,
    join: JoinHandle<()>,
}

impl Worker {
    fn start(name: &str, f: impl FnOnce(Arc<AtomicBool>) + Send + 'static) -> Option<Worker> {
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        match std::thread::Builder::new().name(name.into()).stack_size(256 * 1024).spawn(move || f(s2)) {
            Ok(join) => Some(Worker { stop, join }),
            Err(e) => {
                crate::log!("声音：{name} 线程启动失败：{e}");
                None
            }
        }
    }
    fn stop(self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.join.join();
    }
}

struct AudioPeer {
    sid: u64,
    node_id: String,
    peer_id: u64,
    name: String,
    caps: u32,
    playing_at: Option<Instant>,
    /// 本会话已发给对方的 (target, rev)
    sent: Option<(String, u64)>,
}

struct Ctl {
    port: Arc<Port>,
    peers: HashMap<u64, AudioPeer>,
    cap: Option<Worker>,
    play: Option<Worker>,
    ack_at: Option<Instant>,
    mute: Muter,
    my_id: u64,
}

impl Ctl {
    fn new(port: Arc<Port>) -> Ctl {
        Ctl {
            port,
            peers: HashMap::new(),
            cap: None,
            play: None,
            ack_at: None,
            mute: Muter::default(),
            my_id: proto::instance_id(),
        }
    }

    fn primary_peer_id(&self) -> Option<String> {
        let mut ids: Vec<&str> = self.peers.values().map(|p| p.node_id.as_str()).collect();
        ids.sort_unstable();
        ids.first().map(|s| (*s).to_string())
    }

    fn run(mut self) {
        audio_cap::com_init();
        self.mute.recover();
        self.claim_hand_edit();
        loop {
            let notes: Vec<Note> = {
                let g = lock(&self.port.notes);
                let (mut g, _) = self.port.cv.wait_timeout_while(g, TICK, |q| q.is_empty()).unwrap_or_else(|e| e.into_inner());
                g.drain(..).collect()
            };
            for n in notes {
                match n {
                    Note::Up { sid, node_id, caps, peer_id, name } => {
                        // 同一会话重发 Hello（显示器/名字变了）：保留 playing_at，避免单目标静音闪断
                        if let Some(p) = self.peers.get_mut(&sid) {
                            p.node_id = node_id;
                            p.caps = caps;
                            p.peer_id = peer_id;
                            p.name = name;
                        } else {
                            // 若同一 node_id 有旧 sid，替换之
                            self.peers.retain(|_, p| p.node_id != node_id);
                            self.peers.insert(
                                sid,
                                AudioPeer { sid, node_id, peer_id, name, caps, playing_at: None, sent: None },
                            );
                        }
                    }
                    Note::Down { sid } => {
                        self.peers.remove(&sid);
                    }
                    Note::PeerMode { sid, node_id, peer_id, mode, rev } => self.peer_mode(sid, &node_id, peer_id, &mode, rev),
                    Note::PeerRoute { sid, node_id, peer_id, target, rev } => {
                        self.peer_route(sid, &node_id, peer_id, &target, rev)
                    }
                    Note::PeerAck { sid, playing } => {
                        if let Some(p) = self.peers.get_mut(&sid) {
                            p.playing_at = playing.then(Instant::now);
                        }
                    }
                    Note::Quit(done) => {
                        // 先恢复静音再停线程：线程可能卡在打开设备里（最多 5 秒），进程马上就退出了
                        self.mute.retry_at = None;
                        self.mute.unmute();
                        let _ = done.send(());
                        self.peers.clear();
                        self.apply("off", "", &std::collections::BTreeSet::new());
                        return;
                    }
                }
            }
            let cfg = self.port.hub.cfg();
            let my_node_id = cfg.node_id.clone();
            let primary = self.primary_peer_id();
            let active_target = if self.port.hub.status().paused {
                "off".to_string()
            } else {
                cfg.audio.effective_target(&my_node_id, primary.as_deref())
            };
            self.sync_mode(&cfg.node_id, primary.as_deref());
            self.apply(&active_target, &my_node_id, &cfg.paused_peers);
        }
    }

    /// 启动时：kmlink 没在跑时手改了模式 → rev 变新（不然连上后可能被对方的旧模式盖掉）。
    fn claim_hand_edit(&mut self) {
        let new_cfg = {
            let mut c = self.port.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
            if !c.audio.claim_hand_edit() {
                return;
            }
            c.clone()
        };
        let a = new_cfg.audio.clone();
        let r = config::update(&new_cfg, |d| {
            if d.audio.mode == a.mode {
                d.audio.rev = d.audio.rev.max(a.rev);
                d.audio.rev_mode = a.rev_mode;
            }
        });
        if let Err(e) = r {
            crate::log!("保存配置失败：{e}");
        }
    }

    /// 把本机音频路由同步给所有支持声音的对端（多机发 `AudioRoute`，旧版 2-PC 桥接发 `Audio`）。
    fn sync_mode(&mut self, my_node_id: &str, primary_peer_id: Option<&str>) {
        if self.peers.is_empty() {
            return;
        }
        let a = self.port.hub.cfg().audio;
        let target = a.effective_target(my_node_id, primary_peer_id);
        let rev = a.rev;
        for peer in self.peers.values_mut() {
            if peer.sent.as_ref().is_some_and(|(t, r)| t == &target && *r == rev) {
                continue;
            }
            peer.sent = Some((target.clone(), rev));
            if peer.caps & CAP_MULTI != 0 {
                self.port.hub.send_to(&peer.node_id, Msg::AudioRoute { target: target.clone(), rev });
            } else {
                let legacy = config::target_for_legacy_peer(&target, my_node_id, &peer.node_id);
                self.port.hub.send_to(&peer.node_id, Msg::Audio { mode: legacy.as_str().into(), rev });
            }
        }
    }

    /// 收到旧版 `Msg::Audio`：若恰好是本机同 `rev` 桥接投影的回声（如 3 机路由到第三台 C 时对旧版 B 投影为 `off`），
    /// 直接记为已同步并返回，避免旧版 `legacy:<ip>` 借字典序决胜覆盖多机路由目标；否则换算为规范 `target` 走 `peer_route`。
    fn peer_mode(&mut self, sid: u64, node_id: &str, peer_id: u64, mode: &str, rev: u64) {
        let cur = self.port.hub.cfg();
        let my_node_id = cur.node_id;
        let theirs_local = AudioMode::parse(mode).mirrored();
        let primary = self.primary_peer_id();
        let mine = cur.audio.effective_target(&my_node_id, primary.as_deref());
        if legacy_mode_matches_route(cur.audio.rev, &mine, &my_node_id, node_id, theirs_local, rev) {
            if let Some(p) = self.peers.get_mut(&sid) {
                p.sent = Some((mine, rev));
            }
            return;
        }
        let target = config::mode_to_target(theirs_local, &my_node_id, Some(node_id));
        self.peer_route(sid, node_id, peer_id, &target, rev);
    }

    /// 收到多机 `Msg::AudioRoute`（或由旧版 `Msg::Audio` 桥接而来）：LWW 采用并转发给其它对端。
    fn peer_route(&mut self, sid: u64, node_id: &str, peer_id: u64, raw_target: &str, rev: u64) {
        if rev > config::now_ms().saturating_add(MAX_REV_AHEAD) {
            crate::log!("声音：忽略对方不合理的模式版本 {rev}");
            return;
        }
        let theirs = config::normalize_audio_target(raw_target);
        let primary = self.primary_peer_id();
        let new_cfg = {
            let mut c = self.port.hub.cfg.write().unwrap_or_else(|e| e.into_inner());
            let my_node_id = c.node_id.clone();
            let mine = c.audio.effective_target(&my_node_id, primary.as_deref());
            if !adopt_route(c.audio.rev, &mine, &theirs, rev, &my_node_id, node_id, self.my_id, peer_id) {
                if mine != theirs {
                    // 本机赢：清掉该对端已发送标记，下次 sync_mode 回发本机胜出版本
                    if let Some(p) = self.peers.get_mut(&sid) {
                        p.sent = None;
                    }
                }
                return;
            }
            c.audio.set_target(&theirs, &my_node_id);
            c.audio.rev = rev;
            c.audio.rev_mode = Some(c.audio.mode);
            c.clone()
        };
        // 刚从 sid 采用的不回发给 sid；其余对端 sent 不匹配，sync_mode 会自动转发（gossip relay）
        if let Some(p) = self.peers.get_mut(&sid) {
            p.sent = Some((theirs.clone(), rev));
        }
        crate::log!("声音：采用对端 {node_id} 的路由 → {theirs}（rev={rev}）");
        let my_node_id = new_cfg.node_id.clone();
        let r = config::update(&new_cfg, |c| {
            if c.audio.rev <= rev {
                c.audio.set_target(&theirs, &my_node_id);
                c.audio.rev = rev;
                c.audio.rev_mode = Some(c.audio.mode);
            }
        });
        if let Err(e) = r {
            crate::log!("保存配置失败：{e}");
        }
    }

    /// 按当前目标路由、单机暂停集合和连接状态开关采集/播放线程、回 Ack、静音。
    fn apply(&mut self, target: &str, my_node_id: &str, paused_peers: &std::collections::BTreeSet<String>) {
        // 同步刷新无锁 active_sids：被单机暂停的对端立刻从接收白名单摘除，恢复后重新放回
        for p in self.peers.values() {
            if paused_peers.contains(&p.node_id) {
                self.port.remove_active_sid(p.sid);
            } else {
                self.port.add_active_sid(p.sid);
            }
        }
        let unpaused_count = self.peers.values().filter(|p| !paused_peers.contains(&p.node_id)).count();
        let (send_sids, want_play, mute_target_sid): (Vec<u64>, bool, Option<u64>) = if target == "off" || unpaused_count == 0 {
            (Vec::new(), false, None)
        } else if target == "all" {
            let mut sids: Vec<u64> = self
                .peers
                .values()
                .filter(|p| !paused_peers.contains(&p.node_id))
                .map(|p| p.sid)
                .collect();
            sids.sort_unstable();
            (sids, true, None)
        } else if target == my_node_id {
            (Vec::new(), true, None)
        } else if let Some(p) = self
            .peers
            .values()
            .find(|p| p.node_id == target && !paused_peers.contains(&p.node_id))
        {
            (vec![p.sid], false, Some(p.sid))
        } else {
            (Vec::new(), false, None)
        };

        // 更新采集目标会话列表；无需因对端增减反复重启采集线程
        self.port.set_send_targets(&send_sids);
        let want_cap = !send_sids.is_empty();
        if self.cap.is_some() != want_cap {
            if let Some(w) = self.cap.take() {
                w.stop();
                self.port.send_ok.store(false, Ordering::Release);
                crate::log!("声音：停止发送（共发 {} 包）", self.port.tx_packets.load(Ordering::Relaxed));
            } else {
                let port = self.port.clone();
                if let Some(w) = Worker::start("audio-cap", move |stop| capture_main(port, stop)) {
                    crate::log!("声音：开始发送本机声音（目标 {} 路）", send_sids.len());
                    self.cap = Some(w);
                }
            }
        }

        // 播放线程
        if self.play.is_some() != want_play {
            if let Some(w) = self.play.take() {
                self.port.accept.store(false, Ordering::Release);
                w.stop();
                self.port.playing.store(false, Ordering::Release);
                crate::log!("声音：停止播放对方声音（共收 {} 包）", self.port.rx_packets.load(Ordering::Relaxed));
            } else if self.init_ring() {
                if let Some(r) = self.port.ring.get() {
                    r.clear();
                }
                let port = self.port.clone();
                let name = if self.peers.len() == 1 {
                    format!("{} 的声音", self.peers.values().next().map(|p| p.name.as_str()).unwrap_or("对方"))
                } else {
                    "KMLink 多机声音".to_string()
                };
                if let Some(w) = Worker::start("audio-play", move |stop| play_main(port, stop, name)) {
                    self.port.accept.store(true, Ordering::Release);
                    crate::log!("声音：准备播放对端声音");
                    self.play = Some(w);
                }
            }
        }

        // Ack：本机作为播放端时，每秒向所有未单机暂停的对端回报 playing 状态
        if want_play && self.ack_at.is_none_or(|t| t.elapsed() >= ACK_EVERY) {
            self.ack_at = Some(Instant::now());
            let playing = self.port.playing.load(Ordering::Acquire);
            for p in self.peers.values() {
                if !paused_peers.contains(&p.node_id) {
                    self.port.hub.send_to(&p.node_id, Msg::AudioAck { playing });
                }
            }
        }

        // 单目标指向另一台主机时：目标确认正在放且发送成功 → 静音本机；其余情况一律恢复
        let peer_ok = mute_target_sid
            .and_then(|sid| self.peers.get(&sid))
            .and_then(|p| p.playing_at)
            .is_some_and(|t| t.elapsed() < ACK_STALE);
        let sending = self.cap.is_some() && self.port.send_ok.load(Ordering::Acquire);
        if mute_target_sid.is_some() && peer_ok && sending {
            self.mute.mute();
        } else {
            self.mute.unmute();
        }
    }

    fn init_ring(&self) -> bool {
        self.port.ring.get_or_init(Ring::new);
        if self.port.wake.get().is_none() {
            match unsafe { CreateEventW(None, false, false, None) } {
                Ok(h) => {
                    let _ = self.port.wake.set(h.0 as isize);
                }
                Err(e) => {
                    crate::log!("声音：建事件失败：{e}");
                    return false;
                }
            }
        }
        true
    }
}

/// 采用对方的音频路由吗：rev 大的赢；rev 相同且目标不同，node_id 字典序小的让（兼容空 ID 时退化为 instance_id）。
fn adopt_route(
    my_rev: u64,
    mine: &str,
    theirs: &str,
    rev: u64,
    my_node_id: &str,
    peer_node_id: &str,
    my_id: u64,
    peer_id: u64,
) -> bool {
    if rev != my_rev {
        return rev > my_rev;
    }
    if theirs == mine {
        return false;
    }
    if !my_node_id.is_empty() && !peer_node_id.is_empty() && my_node_id != peer_node_id {
        my_node_id < peer_node_id
    } else {
        my_id < peer_id
    }
}

/// 判断旧版 v0.1.5 对端在同 `rev` 下回报的镜像模式是否恰好等于本机发给它的桥接投影。
fn legacy_mode_matches_route(
    cur_rev: u64,
    cur_target: &str,
    my_node_id: &str,
    peer_node_id: &str,
    theirs_local: AudioMode,
    rev: u64,
) -> bool {
    rev == cur_rev && theirs_local == config::target_for_legacy_peer(cur_target, my_node_id, peer_node_id)
}

/// 兼容旧版单元测试的纯模式裁决函数。
#[cfg(test)]
fn adopt(my_rev: u64, mine: AudioMode, theirs: AudioMode, rev: u64, my_id: u64, peer_id: u64) -> bool {
    if rev != my_rev {
        return rev > my_rev;
    }
    theirs != mine && my_id < peer_id
}

// ---------- 采集发送线程 ----------

fn capture_main(port: Arc<Port>, stop: Arc<AtomicBool>) {
    audio_cap::com_init();
    crate::sys::boost_thread(false);
    audio_play::mmcss();
    let mut seq: u32 = 0;
    let mut acc: Vec<f32> = Vec::with_capacity(SAMPLES * 8);
    let mut quiet = GATE_HANG; // 一开始算静音：有声音了才发，第一包带 START
    let mut warned = false;
    let (mut sent, mut failed, mut log_at) = (0u64, 0u64, Instant::now());
    let mut targets: Vec<u64> = Vec::new();
    let mut targets_ver = u64::MAX;
    port.send_ok.store(false, Ordering::Release);
    while !stop.load(Ordering::Acquire) {
        let mut cap = match Capture::open(false) {
            Ok(c) => c,
            Err(e) => {
                port.send_ok.store(false, Ordering::Release);
                if !warned {
                    warned = true;
                    crate::log!("声音：打开采集失败（{e}），稍后重试");
                }
                sleep_unless(&stop, RETRY);
                continue;
            }
        };
        warned = false;
        acc.clear();
        while !stop.load(Ordering::Acquire) {
            if let Err(e) = cap.read(50, |s, _| acc.extend_from_slice(s)) {
                crate::log!("声音：采集出错（{e}），重新打开");
                break;
            }
            let ver = port.send_targets_ver.load(Ordering::Acquire);
            if ver != targets_ver {
                targets_ver = ver;
                targets = lock(&port.send_targets).clone();
            }
            let mut off = 0;
            while acc.len() - off >= SAMPLES {
                let f = &acc[off..off + SAMPLES];
                off += SAMPLES;
                let peak = f.iter().fold(0f32, |m, v| m.max(v.abs()));
                let mut flags = 0;
                if peak > GATE {
                    if quiet >= GATE_HANG {
                        flags = FLAG_START;
                    }
                    quiet = 0;
                } else {
                    quiet = quiet.saturating_add(1);
                }
                if quiet < GATE_HANG && !targets.is_empty() {
                    let p = jitter::encode_pcm(seq, flags, crate::smooth::stamp(), f);
                    let mut any_ok = false;
                    for &sid in &targets {
                        if port.send(sid, &p) {
                            any_ok = true;
                            sent += 1;
                        } else {
                            failed += 1;
                        }
                    }
                    port.send_ok.store(any_ok, Ordering::Release);
                    seq = seq.wrapping_add(1);
                }
            }
            acc.drain(..off);
            if log_at.elapsed() >= Duration::from_secs(60) {
                log_at = Instant::now();
                if sent + failed > 0 {
                    crate::log!("声音：发 {sent} 包，发送失败 {failed}");
                }
                (sent, failed) = (0, 0);
            }
        }
    }
}

fn sleep_unless(stop: &AtomicBool, d: Duration) {
    let t = Instant::now();
    while t.elapsed() < d && !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------- 接收播放线程（多路混音） ----------

struct PeerJitter {
    j: Jitter,
    last_pkt: Instant,
}

fn play_main(port: Arc<Port>, stop: Arc<AtomicBool>, name: String) {
    audio_cap::com_init();
    crate::sys::boost_thread(false);
    audio_play::mmcss();
    let (Some(ring), Some(&wake)) = (port.ring.get(), port.wake.get()) else { return };
    let wake = HANDLE(wake as *mut _);
    let cfg = port.hub.cfg().audio;
    let mut tune = cfg.tune();
    // 上次学到的缓冲深度：从它起步
    let saved = std::fs::read_to_string(target_path()).ok().and_then(|t| t.trim().parse::<u32>().ok());
    if let Some(ms) = saved {
        tune.start_ms = ms;
    }
    let mut saved_ms = saved.unwrap_or(0);
    let mut vol = cfg.volume.clamp(0.0, 1.0);
    let mut streams: HashMap<u64, PeerJitter> = HashMap::new();
    let mut scratch: Vec<Vec<f32>> = Vec::new();
    let mut out: Option<Render> = None;
    let mut last_pkt: Option<Instant> = None;
    let mut retry_at: Option<Instant> = None;
    let mut warned = false;
    let mut cfg_at = Instant::now();
    let mut log_at = Instant::now();
    let mut logged = jitter::Stats::default();
    let mut trace = std::fs::metadata(config::dir().join("audio-trace"))
        .is_ok()
        .then(|| std::fs::File::create(config::dir().join("audio-trace.txt")).ok().map(std::io::BufWriter::new))
        .flatten();
    let mut trace_at = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let mut hs = vec![wake];
        if let Some(r) = &out {
            hs.push(r.event);
        }
        unsafe {
            let _ = WaitForMultipleObjects(&hs, false, 20);
        }
        let now = now_ms();
        let mut got = false;
        while ring.pop(|sid, d, arrive| {
            if let Some((h, data)) = jitter::decode(d) {
                if let Some(t) = &mut trace {
                    use std::io::Write;
                    let _ = writeln!(t, "{} {} {} {} {}", sid, h.seq, h.send_us, arrive, h.flags);
                }
                let entry = streams
                    .entry(sid)
                    .or_insert_with(|| PeerJitter { j: Jitter::new(tune), last_pkt: Instant::now() });
                entry.last_pkt = Instant::now();
                entry.j.push(h, data, arrive, now);
                got = true;
            }
        }) {}
        if let Some(t) = &mut trace {
            if trace_at.elapsed() >= Duration::from_secs(1) {
                trace_at = Instant::now();
                use std::io::Write;
                let _ = t.flush();
            }
        }
        if got {
            last_pkt = Some(Instant::now());
        }
        // 清理长时间静默且缓冲放空的单路抖动器
        streams.retain(|_, st| st.last_pkt.elapsed() < PLAY_IDLE || st.j.depth() > 0);
        // 每秒重读一次音量/缓冲参数
        if cfg_at.elapsed() >= Duration::from_secs(1) {
            cfg_at = Instant::now();
            let c = port.hub.cfg().audio;
            vol = c.volume.clamp(0.0, 1.0);
            let mut t = c.tune();
            t.start_ms = tune.start_ms;
            if t != tune {
                tune = t;
                for st in streams.values_mut() {
                    st.j.set_tune(tune);
                }
            }
        }
        let recent = last_pkt.is_some_and(|t| t.elapsed() < PLAY_IDLE);
        if out.is_none() && recent && retry_at.is_none_or(|t| Instant::now() >= t) {
            match Render::open(&name) {
                Ok(r) => {
                    if !r.rate_adjust() {
                        crate::log!("声音：输出流没有速率微调");
                    }
                    out = Some(r);
                    warned = false;
                    retry_at = None;
                }
                Err(e) => {
                    if !warned {
                        warned = true;
                        crate::log!("声音：打开输出设备失败（{e}），稍后重试");
                    }
                    retry_at = Some(Instant::now() + RETRY);
                }
            }
        }
        if let Some(r) = &mut out {
            let res = r.write(|o| {
                if streams.is_empty() {
                    o.fill(0.0);
                    return;
                }
                if streams.len() == 1 {
                    let st = streams.values_mut().next().unwrap();
                    st.j.pull(o, now);
                    if vol < 1.0 {
                        o.iter_mut().for_each(|v| *v *= vol);
                    }
                    return;
                }
                let n = streams.len();
                if scratch.len() < n {
                    scratch.resize_with(n, Vec::new);
                }
                for (buf, st) in scratch.iter_mut().zip(streams.values_mut()) {
                    if buf.len() != o.len() {
                        buf.resize(o.len(), 0.0);
                    }
                    st.j.pull(buf, now);
                }
                let slices: Vec<&[f32]> = scratch[..n].iter().map(|b| b.as_slice()).collect();
                mix_streams(&slices, vol, o);
            });
            if let Err(e) = res {
                crate::log!("声音：输出出错（{e}），重新打开");
                out = None;
            } else {
                let ratio = if streams.is_empty() {
                    1.0
                } else {
                    streams.values().map(|st| st.j.ratio()).sum::<f64>() / streams.len() as f64
                };
                r.set_ratio(ratio);
                let any_depth = streams.values().any(|st| st.j.depth() > 0);
                if !recent && !any_depth {
                    out = None; // 空闲：关掉输出流
                }
            }
        }
        // “能放”：开着，或空闲关着但上次打开没失败
        port.playing.store(last_pkt.is_some() && (out.is_some() || retry_at.is_none()), Ordering::Release);
        if log_at.elapsed() >= Duration::from_secs(60) {
            log_at = Instant::now();
            let mut total = jitter::Stats::default();
            let mut max_target = 0u32;
            for st in streams.values() {
                total.packets = total.packets.saturating_add(st.j.stats.packets);
                total.late = total.late.saturating_add(st.j.stats.late);
                total.concealed = total.concealed.saturating_add(st.j.stats.concealed);
                total.underruns = total.underruns.saturating_add(st.j.stats.underruns);
                total.dropped = total.dropped.saturating_add(st.j.stats.dropped);
                max_target = max_target.max(st.j.target_ms());
            }
            if total.packets > 0 && max_target != saved_ms {
                saved_ms = max_target;
                let _ = std::fs::write(target_path(), max_target.to_string());
            }
            if total != logged {
                crate::log!(
                    "声音：收 {} 包（{} 路），迟到 {}，补偿 {}，欠载 {}，丢 {}，缓冲 {}ms",
                    total.packets.saturating_sub(logged.packets),
                    streams.len(),
                    total.late.saturating_sub(logged.late),
                    total.concealed.saturating_sub(logged.concealed),
                    total.underruns.saturating_sub(logged.underruns),
                    total.dropped.saturating_sub(logged.dropped),
                    max_target
                );
                logged = total;
            }
        }
    }
    port.playing.store(false, Ordering::Release);
}

/// 学到的缓冲深度（毫秒），下次启动从它起步。
fn target_path() -> std::path::PathBuf {
    config::dir().join("audio-target")
}

// ---------- 本机静音（“对方听”） ----------

#[derive(Default)]
struct Muter {
    /// 当前为“对方听”静音的默认设备 id。
    cur: Option<String>,
    /// 我们静音过、还没成功恢复的设备（含 cur；设备拔掉了恢复不了就留着，插回来再试）。也写在标记文件里，崩溃后下次启动恢复。
    muted: Vec<String>,
    checked: Option<Instant>,
    retry_at: Option<Instant>,
    /// 已记过“拿不到设备 / 用户自己静音了”的设备（同一个只记一次）。
    noted: Option<String>,
}

fn marker() -> std::path::PathBuf {
    config::dir().join("audio-muted")
}

mod ep {
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
    use windows::core::PCWSTR;

    fn en() -> Option<IMMDeviceEnumerator> {
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() }
    }
    fn id(d: &IMMDevice) -> Option<String> {
        unsafe {
            let p = d.GetId().ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
    }
    pub fn default() -> Option<(String, IAudioEndpointVolume)> {
        unsafe {
            let d = en()?.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?;
            Some((id(&d)?, d.Activate(CLSCTX_ALL, None).ok()?))
        }
    }
    pub fn by_id(id: &str) -> Option<IAudioEndpointVolume> {
        let w = crate::sys::wide(id);
        unsafe { en()?.GetDevice(PCWSTR(w.as_ptr())).ok()?.Activate(CLSCTX_ALL, None).ok() }
    }
}

impl Muter {
    fn save(&self) {
        if self.muted.is_empty() {
            let _ = std::fs::remove_file(marker());
        } else {
            let _ = std::fs::write(marker(), self.muted.join("\n"));
        }
    }

    /// 上次崩溃留下的静音：记下来，马上恢复（设备不在就之后再试）。
    fn recover(&mut self) {
        if let Ok(t) = std::fs::read_to_string(marker()) {
            self.muted = t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
            if !self.muted.is_empty() {
                crate::log!("声音：恢复上次留下的本机静音");
            }
            self.restore();
        }
    }

    /// 恢复 muted 里除 cur 以外的设备；成功的移出。
    fn restore(&mut self) {
        let before = self.muted.len();
        let cur = self.cur.clone();
        self.muted.retain(|id| {
            if cur.as_deref() == Some(id.as_str()) {
                return true;
            }
            let ok = ep::by_id(id).is_some_and(|v| unsafe { v.SetMute(false, std::ptr::null()) }.is_ok());
            !ok
        });
        if self.muted.len() != before {
            self.save();
        }
        self.retry_at = (self.muted.len() > usize::from(self.cur.is_some())).then(|| Instant::now() + Duration::from_secs(3));
    }

    fn mute(&mut self) {
        // 每秒看一次默认设备换没换（插耳机）
        if self.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.checked = Some(Instant::now());
        let Some((id, v)) = ep::default() else {
            if self.noted.as_deref() != Some("") {
                self.noted = Some(String::new());
                crate::log!("声音：拿不到默认输出设备，没法静音本机");
            }
            return;
        };
        if self.cur.as_deref() == Some(id.as_str()) {
            return;
        }
        // 默认设备换了：恢复旧的
        self.cur = None;
        self.restore();
        // 用户自己已经静音了：不碰，也不记进标记（恢复时不会替用户打开）
        if unsafe { v.GetMute() }.is_ok_and(|b| b.as_bool()) {
            if self.noted.as_deref() != Some(id.as_str()) {
                crate::log!("声音：本机输出设备本来就是静音，不动它");
                self.noted = Some(id);
            }
            return;
        }
        if unsafe { v.SetMute(true, std::ptr::null()) }.is_ok() {
            crate::log!("声音：对方在放本机声音，本机静音");
            if !self.muted.contains(&id) {
                self.muted.push(id.clone());
            }
            self.cur = Some(id);
            self.save();
        }
    }

    /// 恢复我们静音过的所有设备（没有就什么都不做；失败的每 3 秒重试）。
    fn unmute(&mut self) {
        if self.muted.is_empty() {
            self.cur = None;
            return;
        }
        let was = self.cur.take().is_some();
        if !was && self.retry_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.restore();
        self.checked = None;
        if was {
            crate::log!("声音：恢复本机声音");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_spsc_order_and_full() {
        let r = Ring::new();
        for i in 0..RING {
            assert!(r.push((i % 3 + 1) as u64, &[i as u8; 3], i as u32));
        }
        assert!(!r.push(1, &[0], 0), "满了丢");
        let mut got = Vec::new();
        while r.pop(|sid, d, a| got.push((sid, d[0], d.len(), a))) {}
        assert_eq!(got.len(), RING);
        assert!(got.iter().enumerate().all(|(i, &(sid, b, n, a))| {
            sid == (i % 3 + 1) as u64 && b == i as u8 && n == 3 && a == i as u32
        }));
        assert!(r.push(7, &[9; 2], 1));
        assert!(!r.push(7, &[0; MAX_PLAIN + 1], 0));
    }

    #[test]
    fn ring_threads() {
        let r = Arc::new(Ring::new());
        let w = r.clone();
        let t = std::thread::spawn(move || {
            let mut i = 0u32;
            while i < 20_000 {
                if w.push((i % 8 + 1) as u64, &i.to_le_bytes(), i) {
                    i += 1;
                }
            }
        });
        let mut want = 0u32;
        while want < 20_000 {
            r.pop(|sid, d, a| {
                assert_eq!(sid, (want % 8 + 1) as u64);
                assert_eq!(u32::from_le_bytes(d.try_into().unwrap()), want);
                assert_eq!(a, want);
                want += 1;
            });
        }
        t.join().unwrap();
    }

    #[test]
    fn adopt_rules() {
        use AudioMode::*;
        assert!(adopt(5, Off, Both, 6, 1, 2));
        assert!(!adopt(6, Off, Both, 5, 1, 2));
        assert!(!adopt(5, Both, Both, 5, 1, 2), "一样的不用采用");
        assert!(adopt(5, Here, Both, 5, 1, 2), "rev 相同：id 小的让");
        assert!(!adopt(5, Here, Both, 5, 3, 2));
    }

    #[test]
    fn adopt_route_lww_and_tiebreak() {
        assert!(adopt_route(10, "off", "all", 11, "node-a", "node-b", 1, 2));
        assert!(!adopt_route(11, "off", "all", 10, "node-a", "node-b", 1, 2));
        assert!(!adopt_route(10, "all", "all", 10, "node-a", "node-b", 1, 2));
        // rev 相同且目标不同：node_id 字典序小的让步（收下对方）
        assert!(adopt_route(10, "node-a", "node-b", 10, "node-a", "node-b", 99, 1));
        assert!(!adopt_route(10, "node-a", "node-b", 10, "node-b", "node-a", 1, 99));
    }

    #[test]
    fn mix_streams_single_and_multi_soft_clip() {
        // 空流或零音量输出静音
        let mut out = [1.0f32; 4];
        mix_streams(&[], 1.0, &mut out);
        assert_eq!(out, [0.0; 4]);
        mix_streams(&[&[0.5, -0.5, 0.25, -0.25]], 0.0, &mut out);
        assert_eq!(out, [0.0; 4]);

        // 单路线性缩放
        mix_streams(&[&[0.5, -0.8, 1.2, -1.5]], 0.5, &mut out);
        assert!((out[0] - 0.25).abs() < 1e-6);
        assert!((out[1] + 0.4).abs() < 1e-6);
        assert!((out[2] - 0.6).abs() < 1e-6);
        assert!((out[3] + 0.75).abs() < 1e-6);

        // 多路正常电平线性叠加（|sum| <= 0.8 无非线性失真），中度过载平滑落在 (0.8, 1.0)，重度过载不超 ±1.0
        let s1 = [0.25f32, -0.3, 0.4, -0.4, 0.9, -0.9];
        let s2 = [0.35f32, -0.2, 0.4, -0.4, 0.9, -0.9];
        let s3 = [0.10f32, -0.1, 0.4, -0.4, 0.9, -0.9];
        let mut out6 = [0.0f32; 6];
        mix_streams(&[&s1, &s2, &s3], 1.0, &mut out6);
        assert!((out6[0] - 0.70).abs() < 1e-6);
        assert!((out6[1] + 0.60).abs() < 1e-6);
        // sum = ±1.2：软限幅严格落在 (0.8, 1.0) 且正负对称
        assert!(out6[2] > 0.8 && out6[2] < 1.0, "out6[2]={}", out6[2]);
        assert!(out6[3] < -0.8 && out6[3] > -1.0, "out6[3]={}", out6[3]);
        assert!((out6[2] + out6[3]).abs() < 1e-6);
        // sum = ±2.7：重度过载被平滑压制在 ±1.0 以内不爆音
        assert!(out6[4] > 0.99 && out6[4] <= 1.0, "out6[4]={}", out6[4]);
        assert!(out6[5] < -0.99 && out6[5] >= -1.0, "out6[5]={}", out6[5]);
        assert!((out6[4] + out6[5]).abs() < 1e-6);
    }

    #[test]
    fn legacy_audio_mode_bridge_roundtrip() {
        // 本机 node-a 与旧版对端 legacy:1.2.3.4 桥接
        let local = "node-a";
        let peer = "legacy:1.2.3.4";
        assert_eq!(config::target_for_legacy_peer("off", local, peer), AudioMode::Off);
        assert_eq!(config::target_for_legacy_peer("all", local, peer), AudioMode::Both);
        assert_eq!(config::target_for_legacy_peer(local, local, peer), AudioMode::Here);
        assert_eq!(config::target_for_legacy_peer(peer, local, peer), AudioMode::There);
        // 指向集群里的第三台机器 C 时，旧版对端无法播放 C，对旧版对端表现为关闭
        assert_eq!(config::target_for_legacy_peer("node-c", local, peer), AudioMode::Off);

        assert_eq!(config::mode_to_target(AudioMode::Off, local, Some(peer)), "off");
        assert_eq!(config::mode_to_target(AudioMode::Both, local, Some(peer)), "all");
        assert_eq!(config::mode_to_target(AudioMode::Here, local, Some(peer)), local);
        assert_eq!(config::mode_to_target(AudioMode::There, local, Some(peer)), peer);
    }

    #[test]
    fn legacy_audio_off_echo_does_not_clobber_third_node_target() {
        // 混合集群场景：本机 16-hex node_id ("0123456789abcdef") < 旧版 "legacy:192.168.1.20"（'0' < 'l'），
        // 当前多机路由为第三台 C ("fedcba9876543210", rev=5000)，向旧版 B 桥接下发了 Audio("off", 5000)。
        let mut cfg = config::Config {
            node_id: "0123456789abcdef".into(),
            ..Default::default()
        };
        let node_c = "fedcba9876543210";
        let legacy_b = "legacy:192.168.1.20";
        cfg.audio.set_target(node_c, &cfg.node_id);
        cfg.audio.rev = 5000;
        cfg.audio.rev_mode = Some(cfg.audio.mode);

        // 纯判定函数校验：同 rev 且投影匹配为 true；更高 rev 或不匹配模式为 false
        assert!(legacy_mode_matches_route(5000, node_c, &cfg.node_id, legacy_b, AudioMode::Off, 5000));
        assert!(!legacy_mode_matches_route(5000, node_c, &cfg.node_id, legacy_b, AudioMode::Off, 5001));
        assert!(!legacy_mode_matches_route(5000, node_c, &cfg.node_id, legacy_b, AudioMode::There, 5000));

        // 真实 Ctl::peer_mode 调用：旧版 B 在 rev=5000 回报 "off" 绝不能把 node_c 覆盖成 "off"
        let (hub, _rx) = Hub::new(cfg);
        let port = Port::new(Arc::new(hub));
        let mut ctl = Ctl {
            port: port.clone(),
            my_id: 1,
            peers: HashMap::new(),
            cap: None,
            play: None,
            mute: Muter::default(),
            ack_at: None,
        };
        ctl.peers.insert(
            7,
            AudioPeer {
                sid: 7,
                node_id: legacy_b.into(),
                caps: proto::CAP_AUDIO,
                peer_id: 99,
                name: "LegacyB".into(),
                sent: None,
                playing_at: None,
            },
        );
        ctl.peer_mode(7, legacy_b, 99, "off", 5000);
        let after = port.hub.cfg();
        assert_eq!(after.audio.target, node_c, "旧版同 rev off 回声绝不能覆盖第三台路由目标");
        assert_eq!(after.audio.rev, 5000);
        assert_eq!(ctl.peers.get(&7).and_then(|p| p.sent.as_ref()), Some(&(node_c.to_string(), 5000)));
    }

    #[test]
    fn mode_semantics() {
        use AudioMode::*;
        assert!(Both.send() && Both.play());
        assert!(There.send() && !There.play());
        assert!(!Here.send() && Here.play());
        assert!(!Off.send() && !Off.play());
        assert_eq!(Here.mirrored(), There);
        assert_eq!(Both.mirrored(), Both);
        assert_eq!(AudioMode::parse("whatever"), Off);
        for m in [Off, Here, There, Both] {
            assert_eq!(AudioMode::parse(m.as_str()), m);
        }
    }
}
