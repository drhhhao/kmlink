//! 线程之间的连接点。三个常驻线程：
//!   - input（主线程）：低级键鼠钩子 + 控制端状态机（多机 2D 跨屏、虚拟光标）。回调里只做判断、发消息，不阻塞。
//!   - desktop：隐藏窗口 + 消息循环：剪贴板监听/读写、托盘、显示器变化、配置文件变化、IPC 命令处理。
//!   - net：多会话网格（每对端独立 TCP 写线程 + 共享 UDP 端口解复用），以及被控端的注入（`inject::Injector`）。
//! 发给 input/desktop 的消息走 channel，再 PostThreadMessage/PostMessage(WM_APP_WAKE) 叫醒对方的消息循环。
//!
//! 剪贴板图片 / 大段文字的发送是一条“扇出压缩流”（`fanout_stream` / `clip_stream`）：
//! 1 个 `clip-work` 压缩线程边压缩边把零拷贝 `Arc<[u8]>` 分片扇出给 N 条对端会话管道；
//! 单条慢链路不会阻塞快链路，全部对端都满时才施加背压，超限的慢对端单独作废。

use crate::config::Config;
use crate::geom::{Desk, Rect};
use crate::proto::Msg;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};

/// 叫醒线程消息循环：收到后去 drain 自己的 channel。
pub const WM_APP_WAKE: u32 = WM_APP + 1;

/// 发给 input 线程（控制端状态机）。
#[derive(Debug)]
pub enum ToInput {
    /// 某个对端会话建立/显示器变化。
    PeerUp {
        node_id: String,
        #[allow(dead_code)]
        name: String,
        desk: Desk,
        /// 对方 Hello 里的能力位（proto::CAP_*）
        caps: u32,
    },
    /// 某个对端会话断开：若正在驱动它或只转发键盘给它，立刻收回。
    PeerDown { node_id: String },
    /// 本机显示器变化（desktop 线程检测到 WM_DISPLAYCHANGE 后发）。
    LocalDesk(Desk),
    /// 排布、画布或输入设置变化（配置重新加载、对方同步来的排布/画布）。
    Config(Box<Config>),
    /// 指定对端请求放手（暂停/远控/安全桌面/注入失败）。
    Yield { node_id: String, epoch: u32 },
    /// 指定对端的鼠标真的在用（键盘跟随）。
    PeerActive {
        node_id: String,
        #[allow(dead_code)]
        epoch: u32,
    },
    /// 对方的键盘开始/结束注入本机（injector 在持锁时通知）。
    KbdIn { active: bool, node_id: Option<String> },
    /// 指定对端 1.5 秒没有任何帧：若只转发键盘给它，立刻收回。
    PeerStale { node_id: String },
    /// 立刻回到本机：`Some(node_id)` 仅当正在驱动该对端时回家；`None`（睡眠/注销）无条件回家。
    GoHome { node_id: Option<String> },
    /// 本机正在被控制 / 控制结束（附带当前控制者 node_id）。
    Driven { active: bool, node_id: Option<String> },
    /// 托盘“暂停共享”（全部暂停）。
    Pause(bool),
    /// 单台对端指定暂停/继续（仅锁止该对端跨屏与键盘跟随）。
    PeerPause { node_id: String, paused: bool },
    Quit,
}

/// 发给 desktop 线程。
#[derive(Debug)]
#[allow(dead_code)] // HideCursor/ShowCursor/Quit：现由 cursor 工作线程 / 托盘直接处理，保留以兼容
pub enum ToDesktop {
    /// 某对端发来的剪贴板文字。
    ClipText { from_id: String, from_name: String, text: String },
    /// 对方剪贴板已和本机不一致：清掉“已同步”记录。
    ClipForget,
    /// 某对端发来的图片（CF_DIB / CF_DIBV5，已校验）或大段文字（CF_UNICODETEXT）。
    ClipData { from_id: String, from_name: String, blob: crate::clip::Blob },
    /// 隐藏本机系统光标（开始驱动对方）/ 恢复（回到本机）。
    HideCursor,
    ShowCursor,
    /// 连接状态变化（刷新托盘提示与 IPC 快照）。
    Status,
    /// 对方发来 ClipForget：清“已同步”记录；本机正显示着自己的“已同步”就改成“未同步”。
    PeerForget,
    /// 弹剪贴板同步提示（灵动岛）。
    Note(crate::island::Note),
    /// 键盘跟随提示。
    KbdNote(bool),
    /// 对方在它的设置窗口里给本机改了名（未清理）：写进本机 config.toml。
    Rename(String),
    /// 对方在空间页请求屏蔽或恢复本机的某块显示器（或一键全部恢复）。
    SetMonitorHidden { key: String, hidden: bool, restore_all: bool },
    /// 对方请求旋转本机指定显示器（附安全自动还原超时）。
    SetMonitorOrientation { key: String, orientation: u16, revert_after_ms: u32 },
    /// 对方确认或立即还原最近一次待确认的本机屏幕旋转。
    ConfirmMonitorOrientation { keep: bool },
    /// 收到对端的跨屏位置校准同步消息。
    Calibrate { from_id: String, from_name: String, msg: Msg },
    /// 对端请求本机启动「同机多屏位置校准」。
    CalibrateLocal { axis: String },
    /// 收起正显示的“键盘 <本机名>”提示。
    KbdTipGone,
    /// 检查更新 / 更新的状态变了（update::state()）。
    Update,
    /// 对方已经为这个版本弹过“新版”提示。
    UpdTipSeen(String),
    /// 某对端复制了文件（摘要）。
    ClipFiles { from_id: String, from_name: String, summary: crate::files::Summary },
    /// 本机复制的文件展开完了（g = 当时的剪贴板代次）。
    FilesScanned { g: u64, r: Result<crate::files::scan::Scanned, &'static str> },
    /// 对方的完整清单拉到了（g / ver = 收到摘要时的代次和 ClipSync.ver）。
    FilesReady {
        #[allow(dead_code)]
        from_id: String,
        from_name: String,
        g: u64,
        ver: u64,
        r: Result<std::sync::Arc<crate::files::fetch::Remote>, &'static str>,
    },
    /// 虚拟文件写进剪贴板的结果。
    FilesWritten(crate::files::ole::Written),
    /// 剪贴板换成了带真文件路径的对象（预取完）：新的序号。
    FilesSeq(u32),
    /// 粘贴进度 / 结果（谁的清单、什么）。
    FilesNote(std::sync::Arc<crate::files::fetch::Remote>, crate::files::fetch::Note),
    /// Tauri UI 通过 Named Pipe 发来的命令（附带一次性回复通道）。
    IpcCmd(crate::ipc::UiCmd, crossbeam_channel::Sender<crate::ipc::CmdReply>),
    Quit,
}

/// 发给 net 线程（定向或广播）。
#[derive(Debug)]
pub enum Out {
    /// 可靠通道：定向发给指定 `node_id`。
    To { target: String, msg: Msg },
    /// 可靠通道：广播给所有已连接对端（多机专属消息由 net 自动过滤只发给带 `CAP_MULTI` 的对端）。
    Broadcast(Msg),
    /// UDP：发往指定 `node_id` 的光标绝对位置。net 线程对每个目标只发最新的一个。
    Move { target: String, epoch: u32, seq: u32, x: i32, y: i32 },
    /// 鼠标靠近跨屏边界时提前预热对端无线/UDP/TCP 链路，减少长时间闲置后跨屏卡顿。
    WarmPeer { target: String },
    /// 剪贴板图片 / 大段文字广播流：net 为当前所有已连接对端分别订阅。
    ClipStream { format: u32, raw_len: u32, data: FanoutRx },
    /// 剪贴板已被更新的内容取代：丢掉待发和正在接收的剪贴板流。
    CancelClip,
    /// 只丢掉本机待发的剪贴板流（刚写入了对方内容）。
    CancelClipSend,
    /// 断开指定对端（如用户删除了对端配置）。
    DisconnectPeer { node_id: String },
    /// 重新连接之前手动断开的对端（注入已知地址并立即唤醒拨号器）。
    ReconnectPeer { node_id: String, addrs: Vec<String> },
    /// 暂停状态变化：立即唤醒音频控制线程，并在指定对端被单机暂停时踢出其正在注入本机的键鼠。
    NotifyPauseChanged { evicted_node: Option<String> },
    /// 立即唤醒拨号器（新增对端或配置变更）。
    WakeDialer,
}

// ---------- 剪贴板压缩流（单管道 + 多对端扇出，零拷贝 Arc<[u8]>） ----------

/// 压缩线程等 net 发走数据时，每隔这么久看一次内容是否已过时。
const STREAM_POLL: Duration = Duration::from_millis(100);
/// 这么久一片都没发出去：放弃（正常情况下会话早已因写超时断开）。
const STREAM_STALL: Duration = Duration::from_secs(30);

/// 叫醒对端写线程（有新分片 / 流结束了）。
pub type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct PipeState {
    q: VecDeque<Arc<[u8]>>,
    /// q 里的字节数。
    bytes: usize,
    /// 压缩线程已送完全部分片。
    done: bool,
    /// 压缩线程没送完就放弃了。
    tx_gone: bool,
    /// net 不要了（StreamRx 已丢弃）。
    rx_gone: bool,
    waker: Option<Waker>,
}

struct Pipe {
    limit: usize,
    st: Mutex<PipeState>,
    /// 压缩线程在这里等 net 取走分片（单流模式）或通知 Fanout。
    cv: Condvar,
    /// 扇出模式下，消费者取走分片时也唤醒 Fanout 的共享条件变量。
    fanout_cv: Option<Arc<Condvar>>,
}

impl Pipe {
    fn lock(&self) -> MutexGuard<'_, PipeState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 一条单对端剪贴板压缩流（兼容单测和底层 per-session 管道）。
#[allow(dead_code)]
pub fn clip_stream(limit: usize) -> (StreamTx, StreamRx) {
    let p = Arc::new(Pipe { limit, st: Mutex::new(PipeState::default()), cv: Condvar::new(), fanout_cv: None });
    (StreamTx(p.clone()), StreamRx(p))
}

/// 单流压缩端（测试用）。
#[allow(dead_code)]
pub struct StreamTx(Arc<Pipe>);

/// 单会话 net 消费端。丢弃 = 不要了：通知压缩端停止/移除该订阅者。
pub struct StreamRx(Arc<Pipe>);

/// `StreamRx::take` 的结果。
#[derive(Debug, PartialEq, Eq)]
pub enum Piece {
    Data(Arc<[u8]>),
    /// 全部送完。
    End,
    /// 压缩线程中途放弃了。
    Gone,
    /// 暂时没有。
    Wait,
}

#[allow(dead_code)]
impl StreamTx {
    pub fn send(&self, piece: Vec<u8>, live: &dyn Fn() -> bool) -> bool {
        let piece: Arc<[u8]> = Arc::from(piece);
        let len = piece.len();
        let mut moved = Instant::now();
        let mut g = self.0.lock();
        loop {
            if g.rx_gone {
                return false;
            }
            if g.bytes == 0 || g.bytes + len <= self.0.limit {
                break;
            }
            let before = g.bytes;
            g = self.0.cv.wait_timeout(g, STREAM_POLL).unwrap_or_else(|e| e.into_inner()).0;
            if g.bytes < before {
                moved = Instant::now();
            }
            if g.rx_gone || moved.elapsed() >= STREAM_STALL {
                return false;
            }
            drop(g);
            if !live() {
                return false;
            }
            g = self.0.lock();
        }
        g.q.push_back(piece);
        g.bytes += len;
        let w = g.waker.clone();
        drop(g);
        if let Some(w) = w {
            w();
        }
        true
    }

    pub fn finish(self) {
        self.0.lock().done = true;
    }
}

impl Drop for StreamTx {
    fn drop(&mut self) {
        let w = {
            let mut g = self.0.lock();
            if !g.done {
                g.tx_gone = true;
            }
            g.waker.clone()
        };
        if let Some(w) = w {
            w();
        }
    }
}

impl StreamRx {
    /// 登记叫醒该会话写线程的办法。
    pub fn set_waker(&self, w: Waker) {
        self.0.lock().waker = Some(w);
    }

    /// 有东西可取（分片、结束或放弃）。
    pub fn ready(&self) -> bool {
        let g = self.0.lock();
        !g.q.is_empty() || g.done || g.tx_gone
    }

    /// 排队中（还没取走）的压缩字节数。
    #[cfg(test)]
    pub fn queued(&self) -> usize {
        self.0.lock().bytes
    }

    /// 取一片；取走后叫醒可能在等的压缩线程。
    pub fn take(&self) -> Piece {
        let mut g = self.0.lock();
        if let Some(v) = g.q.pop_front() {
            g.bytes -= v.len();
            drop(g);
            self.0.cv.notify_all();
            if let Some(cv) = &self.0.fanout_cv {
                cv.notify_all();
            }
            return Piece::Data(v);
        }
        if g.done {
            Piece::End
        } else if g.tx_gone {
            Piece::Gone
        } else {
            Piece::Wait
        }
    }
}

impl Drop for StreamRx {
    fn drop(&mut self) {
        {
            let mut g = self.0.lock();
            g.rx_gone = true;
            g.q = VecDeque::new();
            g.bytes = 0;
            g.waker = None;
        }
        self.0.cv.notify_all();
        if let Some(cv) = &self.0.fanout_cv {
            cv.notify_all();
        }
    }
}

impl std::fmt::Debug for StreamRx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.0.lock();
        write!(f, "StreamRx {{ queued: {}, done: {}, gone: {} }}", g.bytes, g.done, g.tx_gone)
    }
}

// ---------- 1→N 扇出压缩流（FanoutStream） ----------

struct FanoutState {
    /// `net-out` 尚未完成订阅前暂存的分片。
    pending: VecDeque<Arc<[u8]>>,
    pending_bytes: usize,
    /// 已由 `net-out` 完成订阅（之后新分片直接喂给各 `subs`）。
    sealed: bool,
    /// `FanoutRx` 已丢弃且没有任何订阅者。
    dropped: bool,
    done: bool,
    tx_gone: bool,
    subs: Vec<Arc<Pipe>>,
}

struct Fanout {
    limit: usize,
    hard_limit: usize,
    st: Mutex<FanoutState>,
    cv: Arc<Condvar>,
}

impl Fanout {
    fn lock(&self) -> MutexGuard<'_, FanoutState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 创建一条 1→N 扇出剪贴板压缩流：`limit` 为单对端软上限（同时是 1 对端时的背压阈值），
/// 多对端时慢对端最多积压 `4 * limit`，超过则只放弃该慢对端而不阻塞快对端。
pub fn fanout_stream(limit: usize) -> (FanoutTx, FanoutRx) {
    let f = Arc::new(Fanout {
        limit,
        hard_limit: limit.saturating_mul(16).max(limit),
        st: Mutex::new(FanoutState {
            pending: VecDeque::new(),
            pending_bytes: 0,
            sealed: false,
            dropped: false,
            done: false,
            tx_gone: false,
            subs: Vec::new(),
        }),
        cv: Arc::new(Condvar::new()),
    });
    (FanoutTx(f.clone()), FanoutRx(f))
}

pub struct FanoutTx(Arc<Fanout>);
pub struct FanoutRx(Arc<Fanout>);

impl FanoutTx {
    /// 发送一片压缩数据（零拷贝 `Arc<[u8]>` 共享给所有订阅会话）。
    /// - 全部订阅者都丢弃、内容过时、或停滞超过 `STREAM_STALL` 返回 `false`。
    /// - 单对端或全部对端都达到 `limit` 时施加背压；存在快对端且某慢对端积压超过 `hard_limit` 时，仅中止该慢对端。
    pub fn send(&self, piece: Vec<u8>, live: &dyn Fn() -> bool) -> bool {
        let piece: Arc<[u8]> = Arc::from(piece);
        let len = piece.len();
        let mut moved = Instant::now();
        let mut last_min = usize::MAX;
        let mut g = self.0.lock();
        loop {
            if g.dropped {
                return false;
            }
            if !g.sealed {
                if g.pending_bytes == 0 || g.pending_bytes + len <= self.0.limit {
                    g.pending.push_back(piece);
                    g.pending_bytes += len;
                    return true;
                }
                let before = g.pending_bytes;
                g = self.0.cv.wait_timeout(g, STREAM_POLL).unwrap_or_else(|e| e.into_inner()).0;
                if g.pending_bytes < before || g.sealed {
                    moved = Instant::now();
                }
                if g.dropped || moved.elapsed() >= STREAM_STALL {
                    return false;
                }
                drop(g);
                if !live() {
                    return false;
                }
                g = self.0.lock();
                continue;
            }
            // 已封口：清理已经断开的订阅者
            g.subs.retain(|p| !p.lock().rx_gone);
            if g.subs.is_empty() {
                return false;
            }
            // 检查各订阅者的积压量
            let mut min_b = usize::MAX;
            let mut any_ready = false;
            for p in &g.subs {
                let b = p.lock().bytes;
                if b < min_b {
                    min_b = b;
                }
                if b == 0 || b + len <= self.0.limit {
                    any_ready = true;
                }
            }
            if any_ready {
                break;
            }
            if min_b < last_min {
                moved = Instant::now();
            }
            last_min = min_b;
            g = self.0.cv.wait_timeout(g, STREAM_POLL).unwrap_or_else(|e| e.into_inner()).0;
            if g.dropped || moved.elapsed() >= STREAM_STALL {
                return false;
            }
            drop(g);
            if !live() {
                return false;
            }
            g = self.0.lock();
        }
        // 分发给所有存活订阅者；严重落后的慢对端（超 hard_limit 且存在其他快对端）单独中止
        let mut wakers = Vec::with_capacity(g.subs.len());
        let multi = g.subs.len() > 1;
        g.subs.retain(|p| {
            let mut ps = p.lock();
            if ps.rx_gone {
                return false;
            }
            if multi && ps.bytes > 0 && ps.bytes + len > self.0.hard_limit {
                ps.tx_gone = true;
                if let Some(w) = ps.waker.clone() {
                    wakers.push(w);
                }
                return false;
            }
            ps.q.push_back(piece.clone());
            ps.bytes += len;
            if let Some(w) = ps.waker.clone() {
                wakers.push(w);
            }
            true
        });
        let ok = !g.subs.is_empty();
        drop(g);
        for w in wakers {
            w();
        }
        ok
    }

    /// 全部送完。
    pub fn finish(self) {
        let mut wakers = Vec::new();
        {
            let mut g = self.0.lock();
            g.done = true;
            for p in &g.subs {
                let mut ps = p.lock();
                ps.done = true;
                if let Some(w) = ps.waker.clone() {
                    wakers.push(w);
                }
            }
        }
        for w in wakers {
            w();
        }
    }
}

impl Drop for FanoutTx {
    fn drop(&mut self) {
        let mut wakers = Vec::new();
        {
            let mut g = self.0.lock();
            if !g.done {
                g.tx_gone = true;
                for p in &g.subs {
                    let mut ps = p.lock();
                    if !ps.done {
                        ps.tx_gone = true;
                    }
                    if let Some(w) = ps.waker.clone() {
                        wakers.push(w);
                    }
                }
            }
        }
        for w in wakers {
            w();
        }
    }
}

impl FanoutRx {
    /// 一次性为 `count` 个对端创建独立 `StreamRx` 并封口（将之前暂存的分片零拷贝分发给所有订阅者）。
    pub fn fanout(self, count: usize) -> Vec<StreamRx> {
        let mut g = self.0.lock();
        if count == 0 {
            g.dropped = true;
            g.pending.clear();
            g.pending_bytes = 0;
            drop(g);
            self.0.cv.notify_all();
            return Vec::new();
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let mut ps = PipeState::default();
            for chunk in &g.pending {
                ps.bytes += chunk.len();
                ps.q.push_back(chunk.clone());
            }
            ps.done = g.done;
            ps.tx_gone = g.tx_gone;
            let pipe = Arc::new(Pipe {
                limit: self.0.limit,
                st: Mutex::new(ps),
                cv: Condvar::new(),
                fanout_cv: Some(self.0.cv.clone()),
            });
            g.subs.push(pipe.clone());
            out.push(StreamRx(pipe));
        }
        g.pending.clear();
        g.pending_bytes = 0;
        g.sealed = true;
        drop(g);
        self.0.cv.notify_all();
        out
    }
}

impl Drop for FanoutRx {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        if !g.sealed {
            g.dropped = true;
            g.pending.clear();
            g.pending_bytes = 0;
            drop(g);
            self.0.cv.notify_all();
        }
    }
}

impl std::fmt::Debug for FanoutRx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.0.lock();
        write!(f, "FanoutRx {{ pending: {}, subs: {}, done: {} }}", g.pending_bytes, g.subs.len(), g.done)
    }
}

// ---------- 运行态状态（多机 + 兼容旧版 2-PC 摘要字段） ----------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerRuntime {
    pub id: String,
    pub sid: u64,
    pub name: String,
    pub addr: String,
    /// 对端可回拨监听地址（`ip:listen_port` 或 `"USB 线"`），供缓存与手动断开后一键重连使用。
    pub dial_addr: String,
    pub connected: bool,
    pub client: bool,
    pub via_usb: bool,
    /// `"configured"` | `"discovered"` | `"inbound"`
    pub source: String,
    pub app_version: String,
    pub caps: u32,
    pub monitors: Vec<Rect>,
    pub dpis: Vec<u32>,
    pub orientations: Vec<u16>,
    pub hidden_monitors: Vec<Rect>,
    pub hidden_dpis: Vec<u32>,
    pub hidden_orientations: Vec<u16>,
    pub monitors_known: bool,
    pub last_error: String,
}

/// 待确认的显示器旋转（用于 15 秒安全倒计时确认条，超时自动还原）。
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub connected: bool,
    /// 主会话是否为主动拨号方（兼容字段；多机剪贴板决胜改用 node_id 字典序）
    pub client: bool,
    pub peer_name: String,
    pub peer_addr: String,
    /// 正在控制对方 / 被对方控制
    pub driving: bool,
    pub driven: bool,
    pub paused: bool,
    /// 本机键盘正打到对方（键盘跟随，只转发键盘）
    pub kbd_out: bool,
    pub last_error: String,
    /// 主对端 Hello 里的能力位和程序版本（没连上 = 0 / 空）
    pub peer_caps: u32,
    pub peer_app: String,
    /// 多机运行态：按 `node_id` 索引的所有活跃/已发现对端状态
    pub peers: BTreeMap<String, PeerRuntime>,
    /// 当前正在驱动的目标 `node_id`
    pub driving_id: Option<String>,
    /// 当前正在控制本机的对端 `node_id`
    pub driven_by: Option<String>,
    /// 当前键盘跟随输出的目标 `node_id`
    pub kbd_out_id: Option<String>,
    /// 当前正在把键盘打进本机的对端 `node_id`
    pub kbd_in_id: Option<String>,
    /// 当前待确认的显示器旋转（本地或由本机发起的远程旋转，15s 倒计时内展示确认条）
    pub pending_rotation: Option<PendingRotationInfo>,
}

impl Status {
    /// 已连接对端数量。
    pub fn connected_count(&self) -> u32 {
        self.peers.values().filter(|p| p.connected).count() as u32
    }

    /// 任一已连接对端具备指定能力位（兼容单对端回退 `peer_caps`）。
    pub fn any_peer_cap(&self, cap: u32) -> bool {
        if self.peers.values().any(|p| p.connected && (p.caps & cap) != 0) {
            return true;
        }
        self.connected && (self.peer_caps & cap) != 0
    }

    /// 根据 `peers` 刷新旧版 2-PC 摘要字段（保持旧 UI / 托盘 / status.json 兼容）。
    pub fn refresh_summary(&mut self, primary_id: Option<&str>) {
        self.driving = self.driving_id.is_some();
        self.driven = self.driven_by.is_some();
        self.kbd_out = self.kbd_out_id.is_some();
        let chosen = primary_id
            .and_then(|id| self.peers.get(id))
            .filter(|p| p.connected)
            .or_else(|| self.peers.values().find(|p| p.connected));
        if let Some(p) = chosen.cloned() {
            self.connected = true;
            self.client = p.client;
            self.peer_name = p.name;
            self.peer_addr = p.addr;
            self.peer_caps = p.caps;
            self.peer_app = p.app_version;
        } else {
            self.connected = false;
            self.client = false;
            self.peer_addr.clear();
            self.peer_caps = 0;
            self.peer_app.clear();
        }
    }
}

pub struct Hub {
    pub cfg: RwLock<Config>,
    pub cfg_path: PathBuf,
    pub status: Mutex<Status>,
    input_tx: Sender<ToInput>,
    input_tid: AtomicU32,
    desktop_tx: Sender<ToDesktop>,
    desktop_tid: AtomicU32,
    /// desktop 线程的隐藏窗口：有了它就用 PostMessage 叫醒（托盘菜单等模态循环里线程消息会丢）。
    desktop_hwnd: std::sync::atomic::AtomicIsize,
    net_tx: Sender<Out>,
}

pub struct HubRx {
    pub input: Receiver<ToInput>,
    pub desktop: Receiver<ToDesktop>,
    pub net: Receiver<Out>,
}

impl Hub {
    pub fn new(cfg: Config) -> (Hub, HubRx) {
        let (input_tx, input) = unbounded();
        let (desktop_tx, desktop) = unbounded();
        let (net_tx, net) = unbounded();
        let hub = Hub {
            cfg: RwLock::new(cfg),
            cfg_path: crate::config::path(),
            status: Mutex::new(Status::default()),
            input_tx,
            input_tid: AtomicU32::new(0),
            desktop_tx,
            desktop_tid: AtomicU32::new(0),
            desktop_hwnd: std::sync::atomic::AtomicIsize::new(0),
            net_tx,
        };
        (hub, HubRx { input, desktop, net })
    }

    pub fn cfg(&self) -> Config {
        self.cfg.read().unwrap().clone()
    }

    /// 线程启动时登记自己的线程 id（GetCurrentThreadId），之后才能被叫醒。
    pub fn set_input_tid(&self, tid: u32) {
        self.input_tid.store(tid, Ordering::SeqCst);
        wake(tid);
    }
    pub fn set_desktop_tid(&self, tid: u32) {
        self.desktop_tid.store(tid, Ordering::SeqCst);
        wake(tid);
    }

    /// desktop 线程创建好隐藏窗口后登记（窗口过程要处理 WM_APP_WAKE）。
    pub fn set_desktop_hwnd(&self, hwnd: isize) {
        self.desktop_hwnd.store(hwnd, Ordering::SeqCst);
        wake_desktop(hwnd, self.desktop_tid.load(Ordering::SeqCst));
    }

    pub fn to_input(&self, m: ToInput) {
        let _ = self.input_tx.send(m);
        wake(self.input_tid.load(Ordering::SeqCst));
    }
    pub fn to_desktop(&self, m: ToDesktop) {
        let _ = self.desktop_tx.send(m);
        wake_desktop(self.desktop_hwnd.load(Ordering::SeqCst), self.desktop_tid.load(Ordering::SeqCst));
    }
    pub fn to_net(&self, m: Out) {
        let _ = self.net_tx.send(m);
    }
    /// 定向发送消息给指定对端 `node_id`。
    pub fn send_to(&self, target: impl Into<String>, m: Msg) {
        self.to_net(Out::To { target: target.into(), msg: m });
    }
    /// 广播消息给所有已连接对端。
    pub fn broadcast(&self, m: Msg) {
        self.to_net(Out::Broadcast(m));
    }
    /// 兼容入口：等同于 `broadcast`（定向消息请用 `send_to`）。
    pub fn send(&self, m: Msg) {
        self.broadcast(m);
    }

    pub fn set_status(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap());
        self.to_desktop(ToDesktop::Status);
    }
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
}

fn wake(tid: u32) {
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

fn wake_desktop(hwnd: isize, tid: u32) {
    if hwnd != 0 {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void)),
                WM_APP_WAKE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    } else {
        wake(tid);
    }
}
