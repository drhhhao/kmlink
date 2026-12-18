//! desktop 线程：一个隐藏的顶层窗口（WS_EX_TOOLWINDOW，不显示）+ 消息循环。负责：
//!
//! 1. 剪贴板（clip.rs）：AddClipboardFormatListener；WM_CLIPBOARDUPDATE 时若 GetClipboardSequenceNumber()
//!    等于我们自己最后一次写入后的序号 → 忽略；否则 100ms 防抖（SetTimer）后读取（剪贴板被占用则 200ms 后重试，最多 3 次）。
//!    - 回声保护按内容（见 `ClipSync`）：记一个“两边已同步内容的摘要” synced——写入对方内容、或发出本机内容时更新；
//!      本机采集到的内容摘要等于 synced 就不发（对方或本机有程序把同样内容再写一遍也不会来回）；本机出现别的内容
//!      （包括敏感、超限、不支持的内容）时清掉。不设时间窗口、不限次数。写入的对方内容带 CanUploadToCloudClipboard = 0，
//!      切断云剪贴板回路。
//!    - 文字（≤ max_text_kb）→ 先 Out::CancelClip（让 net 丢掉待发的旧图片）再 hub.send(Msg::ClipText)；
//!      超过 32 KiB（UTF-16）的大段文字和图片一样走压缩流（format = CF_UNICODETEXT），不让大帧堵住键鼠消息。
//!      文字超过 max_text_kb 直接跳过（不退而读图片），记一行限频日志。
//!    - 图片（cfg.clipboard.images 且没有文字时；CF_DIBV5 优先，其次 CF_DIB；≤ max_image_mb）→ 交给唯一的、按需启动的
//!      压缩工作线程（`submit`）：摘要、回声判断、CancelClip、Out::ClipStream（开始），然后边压缩（level 1）边把
//!      ≤ 16 KiB 的分片交给 net（`hub::clip_stream`，还没发出的压缩数据至多 1 MiB，满了就等 net 发走）；
//!      内容过时、net 不要了（取消/断开/被顶掉）就中途放弃。压缩完原始数据立刻释放。大段文字边编码成 UTF-16 边压缩，
//!      不另建整段 UTF-16 副本。工作线程只有“最新一条”的槽位，旧任务连同它的大缓冲直接丢弃；空闲 10 秒自己退出。
//!    - 没有连接、暂停共享或 cfg.clipboard.enabled = false 时不发；密码管理器标记的敏感内容
//!      （含 CanUploadToCloudClipboard = 0）不发。
//!    - 收到 ToDesktop::ClipText / ClipData：每轮 drain 只应用最新一条（旧的直接丢弃并释放）；
//!      ClipData 是 net 边收边解压进去的 GlobalAlloc 内存（图片已校验 DIB，摘要已算好），直接交给 SetClipboardData，
//!      不再拷贝；写入后记下序号与摘要、Out::CancelClip（丢掉本机待发的旧图片和对方还在传的旧图片）；
//!      剪贴板被占则只保留最新一条待写内容（连同那块内存），定时器重试 3 次，放弃时释放。
//! 2. 托盘（tray-icon crate）：图标在代码里生成（32x32 RGBA：两个错开的圆角方块，连接时青色、断开时灰色）。
//!    提示文字：“kmlink · 已连接 <对方名字>” / “kmlink · 等待连接”。菜单：
//!      状态行（禁用项）、“屏幕排布与连接设置…”（启动 `<当前exe> settings`）、“暂停共享”（勾选项，hub.to_input(Pause)）、
//!      “开机自启”（勾选项，写/删 HKCU\Software\Microsoft\Windows\CurrentVersion\Run 的 "kmlink" 值，并存 cfg.autostart）、
//!      “打开配置文件夹”（ShellExecuteW explorer config::dir()）、“退出”（hub.to_input(Quit)，然后结束本线程）。
//!    菜单事件用 tray_icon::menu::MenuEvent::set_event_handler 转成本线程消息处理。
//! 3. 显示器变化：WM_DISPLAYCHANGE（和 WM_SETTINGCHANGE 的 SPI_SETWORKAREA）→ 500ms 防抖后 sys::monitors_dpi()，
//!    显示器变了 hub.to_input(LocalDesk)；显示器或 DPI 变了 hub.send(Msg::Hello{..}) 让对方更新。
//! 4. 配置文件变化：每 1 秒看 config.toml 的修改时间；变了且连续两次看到同一个值（防读到写了一半的文件）才 Config::load()；
//!    成功才记下这个修改时间（失败下一秒重试），写回 hub.cfg，hub.to_input(Config(..))；
//!    若 layout.rev 变了 → hub.send(Msg::Layout{.., rev})；名字/端口变了 → 重发 Hello。
//!    这里从不写配置（托盘“开机自启”、对方给本机改名除外）。
//!    同一个定时器里看 rename_peer.json（设置窗口要给对方改名）：读了就删，连着且没过期 → hub.send(Msg::Rename)。
//! 5. ToDesktop::HideCursor / ShowCursor → cursor::hide / show。Quit → 退出循环。
//!    Status → 刷新托盘提示与图标；连接状态（连着、对方名字/地址、暂停）变了就重写 status.json（启动时也写一次，
//!    退出时主线程写 connected = false，见 `save_exit_status`）。
//!    Rename（对方给本机改名）→ config::clean_name 后 config::update 只写 name，不改内存里的 hub.cfg：
//!    让上面的重新加载照常发现名字变了、重发 Hello，对方随之更新。
//! 6. 睡眠/注销：WM_POWERBROADCAST(PBT_APMSUSPEND)、WM_QUERYENDSESSION → hub.to_input(GoHome)；
//!    WM_ENDSESSION（真要结束）→ 发 Quit 让主线程走正常退出（release_all、恢复光标、写完日志），在窗口过程里等它。
//!
//! 叫醒：hub 往隐藏窗口 PostMessage(WM_APP_WAKE)，窗口过程里 drain channel（托盘菜单的模态循环里也能收到）；
//! 线程消息 WM_APP_WAKE（窗口登记前）和每秒的 TIMER_CONFIG 也会 drain 一次兜底。
//! show_settings = true 时（首次运行或手动双击启动）：启动后直接打开设置窗口。
//!
//! 内存：空闲时这里不持有任何剪贴板内容，只留一个 u64 摘要；大缓冲（读出的图片、待写的对方内容）用完即释放。
//! 发一张图片时的峰值 ≈ 读出的一份原始数据 + 压缩器（约 0.3 MiB）+ 未发出的压缩数据（≤ 1 MiB）。

use crate::clip::{hash_image, hash_text};
use crate::config::{AudioMode, Config, StatusFile};
use crate::geom::{Desk, NodePos};
use crate::hub::{self, FanoutTx, Hub, Out, Status, ToDesktop, ToInput, WM_APP_WAKE};
use crate::proto::{self, Msg, PROTO_VERSION};
use crate::island::{self, Kind, Note};
use crate::{clip, config, cursor, log, sys};
use crossbeam_channel::{Receiver, unbounded};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SPI_SETWORKAREA, SW_SHOWNORMAL, SetTimer, WM_CLIPBOARDUPDATE, WM_DISPLAYCHANGE,
    WM_ENDSESSION, WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_POPUP,
};
use windows::core::{PCWSTR, w};

const TIMER_CLIP: usize = 1;
const TIMER_DISPLAY: usize = 2;
const TIMER_CONFIG: usize = 3;
const TIMER_WRITE: usize = 4;
const TIMER_ORIENT_REVERT: usize = 5;
const TIMER_REMOTE_ROT_EXPIRE: usize = 6;
const ORIENT_CONFIRM_MS: u32 = 15_000;

/// 剪贴板变化防抖（毫秒）：合并同一应用连续多次 SetClipboardData，同时尽量短以便快速跨屏粘贴。
const CLIP_DEBOUNCE_MS: u32 = 50;
/// 剪贴板打不开时的最大重试次数（渐进退避约 2 秒）。
const CLIP_RETRIES: u32 = 8;
/// 写入对方内容时剪贴板被占的最大重试次数（渐进退避约 2.5 秒）。
const WRITE_RETRIES: u32 = 8;
/// 双向同时复制时的决胜窗口（必须严格小于 CLIP_DEBOUNCE_MS，
/// 保证对方收到本机内容后再编辑产生的新消息绝不会落入此窗口）。
const RACE_WINDOW: Duration = Duration::from_millis(40);
/// 同一本机应用短时间内连续两次写入相同内容（如 OleFlushClipboard）时的去重窗口；
/// 超过该窗口后用户再次主动 Ctrl+C 同一内容会重新发送（解决上次未粘成功时重复制无反应的问题）。
const LOCAL_DEDUP_WINDOW: Duration = Duration::from_millis(800);

fn retry_delay_ms(tries: u32) -> u32 {
    const TABLE: [u32; 8] = [80, 120, 160, 220, 300, 380, 460, 550];
    TABLE[(tries.saturating_sub(1) as usize).min(TABLE.len() - 1)]
}
/// 超过这么多字节（UTF-16）的文字压缩后走低优先级分片通道。
const BIG_TEXT: usize = 32 * 1024;
/// 压缩工作线程空闲这么久就退出。
const WORKER_IDLE: Duration = Duration::from_secs(10);
/// 每次喂给压缩器的原始数据（块之间看一次内容是否已过时；大段文字的 UTF-16 编码缓冲也是这么大）。
const INPUT_BLOCK: usize = 64 * 1024;
/// 压缩流里还没发出的压缩数据上限：满了压缩线程就等 net 发走。
const STREAM_LIMIT: usize = 1024 * 1024;
/// “内容太大/格式不对，不同步”类日志的最短间隔。
const SKIP_LOG_EVERY: Duration = Duration::from_secs(60);
/// 注销/关机时等主线程走完退出流程的上限。
const END_WAIT: Duration = Duration::from_secs(3);
/// WM_POWERBROADCAST 的“即将睡眠”（Win32_System_Power 里的常量，免得为它多开一个 feature）。
const PBT_APMSUSPEND: usize = 4;

const ICON_SIZE: u32 = 32;

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// 我们自己最后一次写剪贴板后的序号（wndproc 不借 STATE 也能读）。
    static LAST_WRITE: Cell<Option<u32>> = const { Cell::new(None) };
    /// TIMER_CLIP 是否已安排（供 1s 兜底巡检判断是否已有待触发防抖定时器）。
    static CLIP_TIMER_ARMED: Cell<bool> = const { Cell::new(false) };
    /// 睡眠/注销处理用（重入时借不到 STATE 也要能发 GoHome）。
    static HUB: OnceCell<Arc<Hub>> = const { OnceCell::new() };
}

/// 剪贴板同步状态：桌面线程与压缩工作线程共用。
static SYNC: Mutex<ClipSync> = Mutex::new(ClipSync::new());

pub fn spawn(hub: Arc<Hub>, rx: Receiver<ToDesktop>, show_settings: bool) {
    let r = std::thread::Builder::new().name("desktop".into()).spawn(move || run(hub, rx, show_settings));
    if let Err(e) = r {
        log!("desktop 线程启动失败：{e}");
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 代次 g 还是本机剪贴板的最新内容吗（clip-ole 线程放虚拟文件前核对，免得旧文件盖掉刚写的新内容）。
pub(crate) fn clip_current(g: u64) -> bool {
    sync(|s| s.current(g))
}

fn sync<R>(f: impl FnOnce(&mut ClipSync) -> R) -> R {
    f(&mut lock(&SYNC))
}

// ---------- 纯逻辑（可测试） ----------

/// 按内容的回声保护 + 新旧判断。
struct ClipSync {
    /// 本机内容代次：本机采集到新内容、或收到对方内容时 +1；压缩中的旧任务据此作废。
    generation: u64,
    /// 两边已同步内容的摘要（None = 不能确定两边一样）。
    synced: Option<u64>,
    /// synced 是否来源于对端写入（对端写入的始终抑制本地回声；本机发出的仅在 LOCAL_DEDUP_WINDOW 内去重，超时后允许用户主动重复制）。
    synced_remote: bool,
    /// 本机最近一次发起该 synced 摘要的时刻（仅 synced_remote == false 时有效）。
    synced_at: Option<Instant>,
    /// synced 的改动次数：收到对方内容到真正写入（可能要重试）之间 synced 被别处改过，写入后就不再记为已同步。
    ver: u64,
    /// 本机最近一次成功提交发往对方的内容的时刻（用于双向同时复制时由主动方决胜，避免两边内容互换分叉）。
    sent_at: Option<Instant>,
}

impl ClipSync {
    const fn new() -> ClipSync {
        ClipSync {
            generation: 0,
            synced: None,
            synced_remote: false,
            synced_at: None,
            ver: 0,
            sent_at: None,
        }
    }
    /// 本机剪贴板有了新内容（任何种类）：返回新代次，之前的压缩任务作废。
    fn local(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }
    /// 两边不再一致（本机有了不同步的内容、对方内容没写入等）。
    fn forget(&mut self) {
        self.synced = None;
        self.synced_remote = false;
        self.synced_at = None;
        self.sent_at = None;
        self.ver += 1;
    }
    /// 本机内容（代次 g、摘要 h）准备发出：
    /// - 代次已过时 → 不发；
    /// - 与对端刚写入本机的内容相同 → 回声，不发；
    /// - 与本机刚发出且在 LOCAL_DEDUP_WINDOW 内的内容相同 → 同应用重复通知（如 OleFlushClipboard），不发；
    /// - 超过 LOCAL_DEDUP_WINDOW 后用户再次主动复制同一内容 → 允许重发，避免上次未成功粘贴时重按 Ctrl+C 无响应。
    fn offer(&mut self, g: u64, h: u64) -> bool {
        self.offer_at(g, h, Instant::now())
    }
    fn offer_at(&mut self, g: u64, h: u64, now: Instant) -> bool {
        if g != self.generation {
            return false;
        }
        if self.synced == Some(h) {
            if self.synced_remote {
                return false;
            }
            if self.synced_at.is_some_and(|t| now.saturating_duration_since(t) < LOCAL_DEDUP_WINDOW) {
                return false;
            }
        }
        self.synced = Some(h);
        self.synced_remote = false;
        self.synced_at = Some(now);
        self.ver += 1;
        true
    }
    /// 本机内容（摘要 h）已提交发往对方：记下发送时刻，供双向同时复制决胜。
    fn mark_sent(&mut self, h: u64, now: Instant) {
        if self.synced == Some(h) {
            self.sent_at = Some(now);
        }
    }
    /// 距离本机刚发出的内容仍在 RACE_WINDOW 内：说明对方此刻到达的消息一定是在看到本机内容之前发出的（并发冲突）。
    fn in_race_window(&self, now: Instant) -> bool {
        self.sent_at.is_some_and(|t| now.saturating_duration_since(t) < RACE_WINDOW)
    }
    /// 收到对方内容、准备写入：本机压缩中的旧内容作废。返回当前 ver（写入成功后交给 `written`）。
    fn incoming(&mut self) -> u64 {
        self.generation += 1;
        self.ver
    }
    /// 对方内容已写入，摘要 h：期间 synced 没被改过才记为已同步（对端来源）。
    fn written(&mut self, ver: u64, h: u64) {
        if self.ver == ver {
            self.synced = Some(h);
            self.synced_remote = true;
            self.synced_at = None;
            self.sent_at = None;
            self.ver += 1;
        }
    }
    /// 标成已同步的本机内容其实没送到（中途放弃、没连上）：撤销，之后同样内容还能再发。
    fn unoffer(&mut self, h: u64) {
        if self.synced == Some(h) {
            self.synced = None;
            self.synced_remote = false;
            self.synced_at = None;
            self.sent_at = None;
            self.ver += 1;
        }
    }
    fn current(&self, g: u64) -> bool {
        self.generation == g
    }
}

/// 剪贴板打不开：返回这是对 seq 的第几次重试（超过 CLIP_RETRIES 返回 None = 放弃）。
fn next_retry(prev: Option<(u32, u32)>, seq: u32) -> Option<u32> {
    let n = match prev {
        Some((s, n)) if s == seq => n + 1,
        _ => 1,
    };
    (n <= CLIP_RETRIES).then_some(n)
}

/// 文字是否大到要压缩后分片发送。
fn is_big_text(s: &str) -> bool {
    // UTF-8 字节数 ≥ UTF-16 单元数，先粗筛
    s.len() > BIG_TEXT / 2 && s.encode_utf16().count() * 2 > BIG_TEXT
}

fn is_clip(m: &ToDesktop) -> bool {
    matches!(
        m,
        ToDesktop::ClipText { .. } | ToDesktop::ClipData { .. } | ToDesktop::ClipFiles { .. }
    )
}

/// 一轮 drain：剪贴板消息（ClipText / ClipData）只留最新一条，旧的当场丢弃（释放内存）；其余按原顺序。
/// ClipForget 若出现在留下的那条剪贴板消息之后，返回 forget_after = true（写入之后还要再清“已同步”）；
/// 出现在它之前的照常放进 rest（先处理）。
fn latest_clip(it: impl Iterator<Item = ToDesktop>) -> (Vec<ToDesktop>, Option<ToDesktop>, bool) {
    let mut rest = Vec::new();
    let mut clip = None;
    let mut forget_after = false;
    for m in it {
        if is_clip(&m) {
            clip = Some(m);
            forget_after = false;
        } else if matches!(m, ToDesktop::ClipForget) && clip.is_some() {
            forget_after = true;
        } else {
            rest.push(m);
        }
    }
    (rest, clip, forget_after)
}

/// 配置文件修改时间：和已加载的一样 → 不动；变了要连续两次看到同一个值才加载（防读到写了一半的文件）。
/// seen = 上次看到、还没加载的修改时间。返回是否该加载。
fn cfg_due(loaded: Option<SystemTime>, seen: &mut Option<SystemTime>, now: Option<SystemTime>) -> bool {
    if now.is_none() || now == loaded {
        *seen = None;
        return false;
    }
    if *seen != now {
        *seen = now;
        return false;
    }
    true
}

/// 本线程主动写完 `config.toml` 后同步已加载时间戳：
/// - 写前磁盘时间戳与已加载一致且没有待确认外部变动 → 刷新 `loaded = after`、清 `seen`，避免 `check_config()` 1 秒后冗余重载；
/// - 写前已有未加载的外部变动（如对方改名/手改文件）→ 保留旧 `loaded`，让 `check_config()` 照常重载吸收外部变更。
fn ack_self_cfg_write(
    loaded: &mut Option<SystemTime>,
    seen: &mut Option<SystemTime>,
    before: Option<SystemTime>,
    after: Option<SystemTime>,
) {
    if seen.is_none() && before == *loaded && after.is_some() {
        *loaded = after;
        *seen = None;
    }
}

/// 从磁盘重载 `config.toml` 时合并内存状态：
/// - 磁盘缺失 `node_id` 时保留内存中的 `old.node_id`；
/// - 磁盘 `canvas.rev < old.canvas.rev`（例如 1s 节流写盘尚未落盘）时保留 `old.canvas`，绝不回退；
/// - 磁盘 `canvas.rev == old.canvas.rev` 时补回 `old.canvas.nodes` 中尚未落盘的自动落位节点（如 `ensure_canvas_entry`）。
fn merge_reloaded_cfg(old: &Config, reloaded: &mut Config) {
    if reloaded.node_id.trim().is_empty() && !old.node_id.is_empty() {
        reloaded.node_id = old.node_id.clone();
    }
    if reloaded.canvas.rev < old.canvas.rev {
        reloaded.canvas = old.canvas.clone();
    } else if reloaded.canvas.rev == old.canvas.rev {
        for (k, v) in &old.canvas.nodes {
            reloaded.canvas.nodes.entry(k.clone()).or_insert(*v);
        }
    }
    for (k, &old_rev) in &old.paused_peer_revs {
        if reloaded.peer_pause_rev(k) < old_rev {
            let was_paused = old.paused_peers.contains(k);
            reloaded.set_peer_paused(k, "", was_paused, old_rev);
        }
    }
}

/// 计算旧版 `UiCmd::SetPeerAddr` 清除或替换主对端后需要主动断开的旧对端 `node_id` 列表。
fn replaced_primary_peer_ids(
    prev_first: Option<&config::PeerCfg>,
    new_valid_addr: &str,
    new_peers: &[config::PeerCfg],
    st_before: &Status,
    port: u16,
) -> Vec<String> {
    let Some(prev) = prev_first else {
        return Vec::new();
    };
    let prev_canon = crate::ipc::canonical_peer_addr(&prev.addr, port);
    let new_canon = crate::ipc::canonical_peer_addr(new_valid_addr, port);
    if !new_valid_addr.is_empty() && !prev_canon.is_empty() && prev_canon == new_canon {
        return Vec::new();
    }
    let mut candidates: Vec<String> = Vec::new();
    if !prev.node_id.trim().is_empty() {
        candidates.push(prev.node_id.trim().to_string());
    }
    if !prev_canon.is_empty() {
        for (rid, rt) in &st_before.peers {
            if crate::ipc::canonical_peer_addr(&rt.addr, port) == prev_canon
                && !candidates.iter().any(|x| x == rid)
            {
                candidates.push(rid.clone());
            }
        }
    }
    candidates.retain(|rid| {
        let rt_canon = st_before
            .peers
            .get(rid)
            .map(|rt| crate::ipc::canonical_peer_addr(&rt.addr, port))
            .unwrap_or_default();
        !new_peers.iter().any(|p| {
            (!p.node_id.is_empty() && p.node_id == *rid)
                || (!rt_canon.is_empty() && crate::ipc::canonical_peer_addr(&p.addr, port) == rt_canon)
        })
    });
    candidates
}

/// 限频：距上次至少 gap 才返回 true（并记下这次）。
fn every(last: &mut Option<Instant>, now: Instant, gap: Duration) -> bool {
    if last.is_some_and(|t| now.saturating_duration_since(t) < gap) {
        return false;
    }
    *last = Some(now);
    true
}

// ---------- 压缩工作线程（唯一、按需启动、只保留最新任务） ----------

/// 本机内容。
enum Payload {
    Text(String),
    Image(Vec<u8>),
}

impl Payload {
    /// 发送的原始字节数（文字按 UTF-16 LE 算）。
    fn raw_len(&self) -> usize {
        match self {
            Payload::Text(t) => t.encode_utf16().count() * 2,
            Payload::Image(d) => d.len(),
        }
    }
}

/// 本机采集到的图片 / 大段文字：摘要 → 回声判断 → CancelClip → Out::ClipStream → 流式压缩。
struct Job {
    generation: u64,
    format: u32,
    data: Payload,
}

/// 槽位只留最新一条。
struct Work {
    local: Option<Job>,
    running: bool,
}

static WORK: Mutex<Work> = Mutex::new(Work { local: None, running: false });
static WORK_CV: Condvar = Condvar::new();

fn submit(hub: &Arc<Hub>, job: Job) {
    let mut w = lock(&WORK);
    // 槽位里的旧任务直接替换掉，它的大缓冲随之释放
    w.local = Some(job);
    if w.running {
        WORK_CV.notify_one();
        return;
    }
    let h = hub.clone();
    match std::thread::Builder::new().name("clip-work".into()).spawn(move || worker(h)) {
        Ok(_) => w.running = true,
        Err(e) => {
            w.local = None;
            drop(w);
            log!("启动剪贴板工作线程失败：{e}");
        }
    }
}

fn worker(hub: Arc<Hub>) {
    loop {
        let job = {
            let mut w = lock(&WORK);
            loop {
                if let Some(j) = w.local.take() {
                    break j;
                }
                let (g, r) = WORK_CV.wait_timeout(w, WORKER_IDLE).unwrap_or_else(|e| e.into_inner());
                w = g;
                if r.timed_out() && w.local.is_none() {
                    // 空闲：退出，线程栈都还给系统
                    w.running = false;
                    return;
                }
            }
        };
        run_job(&hub, job);
    }
}

fn run_job(hub: &Hub, job: Job) {
    let Job { generation, format, data } = job;
    let h = match &data {
        Payload::Text(t) => hash_text(t),
        Payload::Image(d) => hash_image(format, d),
    };
    let Ok(raw_len) = u32::try_from(data.raw_len()) else { return };
    let connected = hub.status().connected;
    let (tx, rx) = hub::fanout_stream(STREAM_LIMIT);
    // 回声判断、CancelClip、开始发送在同一把锁里：先让 net 丢掉旧图片，再开始新内容；
    // 之后才有的更新内容（代次变了）会在它自己的 CancelClip / 新流里顶掉这一条
    let go = sync(|s| {
        if !s.offer(generation, h) {
            log!("剪贴板{}与对方一致或已过时，不发", describe_format(format));
            return false;
        }
        if !connected {
            s.unoffer(h);
            return false;
        }
        hub.to_net(Out::CancelClip);
        hub.to_net(Out::ClipStream { format, raw_len, data: rx });
        true
    });
    if !go {
        return;
    }
    let (kind, detail) = match &data {
        Payload::Text(t) => (Kind::Text, island::preview(t)),
        Payload::Image(d) => (Kind::Image, island::size_text(d.len())),
    };
    if stream_out(&data, &tx, &|| sync(|s| s.current(generation))) {
        tx.finish();
        sync(|s| s.mark_sent(h, Instant::now()));
        // 交完了才弹（至多还有 1 MiB 没发出）：和对方写入后弹的那颗差不多同时；没发完就不弹
        hub.to_desktop(ToDesktop::Note(Note { who: hub.cfg().name, kind, detail, ok: true }));
        log!("剪贴板{}已发出（{} KB）", describe_format(format), raw_len / 1024);
    } else {
        // 没送到：撤销“已同步”。常见情形：很多程序放图片会连着触发两次剪贴板通知（放入、OleFlushClipboard），
        // 第二次让第一次的发送过时；不撤销的话第二次会被当成回声，结果一次都没发出去。
        sync(|s| s.unoffer(h));
        log!("剪贴板{}没发完就放弃了（更新的内容、断开或对方不要了）", describe_format(format));
    }
    // 没送完就丢弃 tx = 放弃（net 随后告诉对方作废）；原始数据随 data 一起释放
}

/// 把原始数据流式压缩成 ≤ CHUNK 的分片交给 tx（还没发出的满了就等 net 发走）。
/// 内容过时（live 为假）、net 不要了：中途返回 false。文字边编码成 UTF-16 LE 边压缩。
fn stream_out(data: &Payload, tx: &FanoutTx, live: &dyn Fn() -> bool) -> bool {
    let mut z = proto::Deflater::new();
    let mut emit = |piece: Vec<u8>| tx.send(piece, live);
    match data {
        Payload::Image(d) => {
            let mut pos = 0;
            loop {
                if !live() {
                    return false;
                }
                let end = (pos + INPUT_BLOCK).min(d.len());
                let last = end == d.len();
                if !z.write(&d[pos..end], last, &mut emit) {
                    return false;
                }
                if last {
                    return true;
                }
                pos = end;
            }
        }
        Payload::Text(t) => {
            let mut units = t.encode_utf16();
            let mut buf = Vec::with_capacity(INPUT_BLOCK);
            loop {
                if !live() {
                    return false;
                }
                buf.clear();
                for u in units.by_ref().take(INPUT_BLOCK / 2) {
                    buf.extend_from_slice(&u.to_le_bytes());
                }
                let last = buf.len() < INPUT_BLOCK;
                if !z.write(&buf, last, &mut emit) {
                    return false;
                }
                if last {
                    return true;
                }
            }
        }
    }
}

// ---------- 托盘（纯逻辑） ----------

/// 托盘提示文字。
fn tip_text(st: &Status) -> String {
    let mut s = if st.connected {
        let count = st.connected_count();
        if count > 1 {
            format!("kmlink · 已连接 {count} 台")
        } else {
            let name = if st.peer_name.is_empty() {
                "对方".to_string()
            } else {
                st.peer_name.chars().take(40).collect()
            };
            format!("kmlink · 已连接 {name}")
        }
    } else {
        "kmlink · 等待连接".to_string()
    };
    if st.paused {
        s.push_str("（已暂停）");
    } else if st.kbd_out {
        s.push_str(" · 键盘在对方");
    }
    s
}

/// 菜单状态行（去掉 “kmlink · ” 前缀）。
fn status_line(st: &Status) -> String {
    let t = tip_text(st);
    t.strip_prefix("kmlink · ").map(str::to_string).unwrap_or(t)
}

/// 32x32 RGBA 托盘图标：清新青柠方块 KM 几何字标（在线青柠 #C0FF50 / 离线暖石）。
fn icon_rgba(connected: bool) -> Vec<u8> {
    const ON: &[u8] = include_bytes!("../assets/tray-on.rgba");
    const OFF: &[u8] = include_bytes!("../assets/tray-off.rgba");
    (if connected { ON } else { OFF }).to_vec()
}

// ---------- 开机自启（注册表读写在 sys） ----------

/// 启动时：cfg 要求自启则确保注册表指向当前 exe。返回实际是否自启。
fn autostart_sync(want: bool) -> bool {
    let cur = sys::autostart_get();
    if want {
        let expect = std::env::current_exe().ok().map(|e| sys::run_value(&e));
        if cur.is_none() || (expect.is_some() && cur != expect) {
            sys::autostart_set(true);
        }
    }
    sys::autostart_get().is_some()
}

// ---------- 状态 ----------

struct Items {
    status: MenuItem,
    settings: MenuItem,
    pause: CheckMenuItem,
    follow: CheckMenuItem,
    /// “声音”子菜单：四个勾选项当单选用（muda 没有单选项），名字和设置窗口一致。
    audio: Submenu,
    audio_items: [CheckMenuItem; 4],
    autostart: CheckMenuItem,
    folder: MenuItem,
    quit: MenuItem,
}

/// 托盘“声音”四项（和设置窗口的分段一致：关 / 1 号放 / 2 号放 / 两台，见 config::audio_slot_mode）。
/// 托盘里看不到舞台上的大编号，所以 1、2 后面带上那台的名字：“1 机械革命”。
fn audio_labels(c: &Config, peer_name: &str) -> [String; 4] {
    let peer = if peer_name.trim().is_empty() { "对方" } else { peer_name };
    let (one, two) = if c.me_one() { (c.name.as_str(), peer) } else { (peer, c.name.as_str()) };
    ["关".into(), format!("1 {one}"), format!("2 {two}"), "两台".into()]
}

impl Items {
    /// 只勾第 slot 项。
    fn check_audio(&self, slot: usize) {
        for (k, it) in self.audio_items.iter().enumerate() {
            it.set_checked(k == slot);
        }
    }
}

/// 对方发来、要写入本机剪贴板的内容。
enum Incoming {
    Text(String),
    /// 图片 / 大段文字：已在 GlobalAlloc 的内存里，直接交给剪贴板。
    Data(clip::Blob),
    /// 对方复制的文件（已拉到并校验过的清单）：写成剪贴板上的虚拟文件。
    Files(Arc<crate::files::fetch::Remote>),
}

impl Incoming {
    fn describe(&self) -> String {
        match self {
            Incoming::Text(t) => format!("文字 {} 字节", t.len()),
            Incoming::Data(b) if b.format == clip::CF_UNICODETEXT => {
                format!("文字 {} 字节", b.text_len)
            }
            Incoming::Data(b) => format!("图片 {} 字节", b.mem.len()),
            Incoming::Files(r) => format!("文件 {} 项、{} 字节", r.man.items.len(), r.man.bytes),
        }
    }
}

/// 写入对方内容时弹的提示：谁复制的、预览或大小。
fn incoming_note(what: &mut Incoming, who: String) -> Note {
    let (kind, detail) = match what {
        Incoming::Text(t) => (Kind::Text, island::preview(t)),
        Incoming::Data(b) if b.format == clip::CF_UNICODETEXT => {
            // 大段文字：只解开头一小段
            let head = b.mem.with(|m| {
                let n = (m.len() / 2).min(256);
                let units: Vec<u16> = (0..n).map(|i| u16::from_le_bytes([m[2 * i], m[2 * i + 1]])).take_while(|&u| u != 0).collect();
                String::from_utf16_lossy(&units)
            });
            (Kind::Text, island::preview(&head.unwrap_or_default()))
        }
        Incoming::Data(b) => (Kind::Image, island::size_text(b.mem.len())),
        Incoming::Files(r) => (Kind::Files, r.summary.what()),
    };
    Note { who, kind, detail, ok: true }
}

/// 对方内容是否写入本机：剪贴板同步开着（未暂停）、在上限内、不为空；图片还要求开着图片同步、格式是 DIB。
/// 返回 `(from_id, from_name, Incoming)`。
fn accept_incoming(m: ToDesktop, c: &config::ClipCfg, paused: bool) -> Option<(String, String, Incoming)> {
    if !c.enabled || paused {
        return None;
    }
    let max_text = c.max_text_kb as usize * 1024;
    match m {
        ToDesktop::ClipText { from_id, from_name, text } if !text.is_empty() && text.len() <= max_text => {
            Some((from_id, from_name, Incoming::Text(text)))
        }
        // 大段文字：net 已算好 UTF-8 长度
        ToDesktop::ClipData { from_id, from_name, blob } if blob.format == clip::CF_UNICODETEXT => {
            (blob.text_len > 0 && blob.text_len <= max_text).then_some((from_id, from_name, Incoming::Data(blob)))
        }
        // 图片：net 收齐时已校验过 DIB 结构
        ToDesktop::ClipData { from_id, from_name, blob }
            if c.images && (blob.format == clip::CF_DIB || blob.format == clip::CF_DIBV5) =>
        {
            Some((from_id, from_name, Incoming::Data(blob)))
        }
        _ => None,
    }
}

/// 剪贴板被占、还没写进去的对方内容（只留最新一条）。
struct PendingWrite {
    from_id: String,
    from_name: String,
    what: Incoming,
    /// 收到时 ClipSync 的 ver。
    ver: u64,
    tries: u32,
}

struct State {
    hub: Arc<Hub>,
    hwnd: HWND,
    rx: Receiver<ToDesktop>,
    mrx: Receiver<MenuId>,
    /// 托盘图标被点：(图标的矩形（物理像素）, 是否左键)。左键打开设置窗口，右键开关托盘面板
    trx: Receiver<(RECT, bool)>,
    /// 已收到退出：不再处理 channel，等 WM_QUIT。
    quitting: bool,
    tray: Option<TrayIcon>,
    items: Items,
    /// 托盘“声音”子菜单当前勾的那项和四项的文字。
    audio_shown: Option<(usize, [String; 4])>,
    /// 上次处理过的剪贴板序号（同一序号不重复处理）。
    last_seq: Option<u32>,
    /// 剪贴板打不开时的重试：(序号, 已重试次数)。
    retry: Option<(u32, u32)>,
    /// 待重试写入的对方内容。
    pending: Option<PendingWrite>,
    /// 上次“内容太大，不同步”日志的时间（限频）。
    skip_log: Option<Instant>,
    /// 已加载的配置文件修改时间 / 看到但还没加载的 / 上次解析失败的（同一个只报一次）。
    cfg_mtime: Option<SystemTime>,
    cfg_seen: Option<SystemTime>,
    cfg_bad: Option<SystemTime>,
    desk: Desk,
    /// 本机各活跃显示器的有效 DPI 与方向角（和 desk.monitors 一一对应），随 Hello 发给对方。
    dpis: Vec<u32>,
    orientations: Vec<u16>,
    /// 本机已屏蔽（隐藏）的显示器矩形、对应 DPI 与方向角，随 Hello 发给对端展示与远程恢复。
    hidden_monitors: Vec<crate::geom::Rect>,
    hidden_dpis: Vec<u32>,
    hidden_orientations: Vec<u16>,
    /// 本机待确认的系统旋转记录（15 秒内未确认自动还原）。
    local_pending_rot: Option<sys::AppliedOrientation>,
    /// 递增校准会话 ID。
    calib_seq: u64,
    /// 上次写进 status.json 的内容（t = 0；变了才写）。
    status_file: Option<StatusFile>,
    /// 上次写 status.json 失败了（连续失败只记一次日志）。
    status_failed: bool,
    /// 托盘上次显示的内容（变了才刷新）。
    shown: Option<(bool, String)>,
    connected: bool,
    /// 检查更新：上次看到的状态；已弹过“新版”的版本（本机弹过或对方弹过）；等用户回到这台再弹的版本；
    /// 刚从旧版更新上来，这个时刻之后弹“已更新”
    upd_prev: crate::update::State,
    upd_tip_seen: Option<String>,
    upd_pending: Option<String>,
    upd_done_at: Option<Instant>,
    /// 本机局域网 IP 缓存（给 IPC 快照用，每 5 秒刷新一次）。
    local_ips: Vec<String>,
    ips_at: Instant,
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None,
    })
}

/// 用户正在用这台：对方的鼠标在这台上（被控），或者没在控制对方、最近 2 分钟这台有过真人输入。
fn user_here(st: &Status) -> bool {
    if st.driven {
        return true;
    }
    if st.driving {
        return false;
    }
    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount() };
    crate::input::last_physical_input().is_some_and(|t| now.wrapping_sub(t) < 120_000)
}

fn cfg_mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn open_settings() {
    crate::ipc::hide_tray();
    if crate::ipc::open_settings() {
        return;
    }
    match std::env::current_exe() {
        Ok(exe) => {
            // 明确标记 KMLINK_LEGACY_UI=1，确保子进程直走内置 Win32 设置窗，绝不再次回调 IPC 递归拉起
            if let Err(e) = std::process::Command::new(exe).arg("settings").env("KMLINK_LEGACY_UI", "1").spawn() {
                log!("打开设置窗口失败：{e}");
            }
        }
        Err(e) => log!("取 exe 路径失败：{e}"),
    }
}

fn open_config_dir() {
    let dir = config::dir();
    let _ = std::fs::create_dir_all(&dir);
    let param = sys::wide(&format!("\"{}\"", dir.display()));
    unsafe {
        let r = ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(param.as_ptr()), None, SW_SHOWNORMAL);
        if r.0 as isize <= 32 {
            log!("打开配置文件夹失败：{}", r.0 as isize);
        }
    }
}

impl State {
    /// drain 菜单事件和 ToDesktop；收到退出时 PostQuitMessage，由消息循环收尾。
    fn pump(&mut self) {
        while !self.quitting {
            if let Ok((r, left)) = self.trx.try_recv() {
                if left {
                    crate::panel::close();
                    crate::ipc::hide_tray();
                    open_settings();
                } else if !crate::ipc::toggle_tray(r) {
                    crate::panel::toggle(r, self.panel_view());
                }
                continue;
            }
            let cmds = crate::panel::take_cmds();
            if !cmds.is_empty() {
                for c in cmds {
                    if !self.panel_cmd(c) {
                        self.quit();
                        break;
                    }
                }
                crate::panel::refresh(self.panel_view());
                continue;
            }
            if let Ok(id) = self.mrx.try_recv() {
                if !self.menu(&id) {
                    self.quit();
                }
                continue;
            }
            let (rest, clip, forget_after) = latest_clip(self.rx.try_iter());
            if rest.is_empty() && clip.is_none() {
                break;
            }
            for m in rest {
                if !self.handle(m) {
                    self.quit();
                    break;
                }
            }
            if let Some(m) = clip
                && !self.quitting
            {
                self.incoming(m);
                if forget_after {
                    sync(|s| s.forget());
                }
            }
        }
    }

    fn quit(&mut self) {
        self.quitting = true;
        unsafe { PostQuitMessage(0) };
    }

    fn refresh_tray(&mut self) {
        let st = self.hub.status();
        self.write_status(&st);
        if st.connected != self.connected {
            self.connected = st.connected;
            // 连接变化：对方剪贴板可能已变，不再认为两边一致
            sync(|s| s.forget());
        }
        self.items.pause.set_checked(st.paused);
        let tip = tip_text(&st);
        let key = (st.connected, tip.clone());
        if self.shown.as_ref() == Some(&key) {
            return;
        }
        let icon_changed = self.shown.as_ref().map(|s| s.0) != Some(st.connected);
        self.shown = Some(key);
        self.items.status.set_text(status_line(&st));
        if let Some(t) = &self.tray {
            if let Err(e) = t.set_tooltip(Some(&tip)) {
                log!("托盘提示更新失败：{e}");
            }
            if icon_changed {
                match Icon::from_rgba(icon_rgba(st.connected), ICON_SIZE, ICON_SIZE) {
                    Ok(i) => {
                        if let Err(e) = t.set_icon(Some(i)) {
                            log!("托盘图标更新失败：{e}");
                        }
                    }
                    Err(e) => log!("生成托盘图标失败：{e}"),
                }
            }
        }
    }

    /// 连接状态变了才重写 status.json（设置窗口读）。写成功才记下，失败的由每秒的 TIMER_CONFIG 重试；
    /// 连续失败只记第一次日志。
    fn write_status(&mut self, st: &Status) {
        let f = status_file(st, 0);
        if self.status_file.as_ref() == Some(&f) {
            return;
        }
        match config::save_status(&status_file(st, config::now_ms())) {
            Ok(()) => {
                self.status_file = Some(f);
                self.status_failed = false;
            }
            Err(e) => {
                if !self.status_failed {
                    log!("写 status.json 失败：{e}");
                }
                self.status_failed = true;
            }
        }
    }

    /// 对方给本机改名：只写配置文件里的 name，由重新加载去更新 hub.cfg 并重发 Hello。
    fn renamed_by_peer(&self, name: &str) {
        let Some(name) = config::clean_name(name) else {
            log!("对方发来的新名字无效，忽略");
            return;
        };
        log!("对方把本机改名为 {name}");
        if let Err(e) = config::update(&self.hub.cfg(), |c| c.name = name) {
            log!("保存配置失败：{e}");
        }
    }

    /// 设置窗口要给对方改名（rename_peer.json）：连着且没过期才发。
    fn check_rename_peer(&self) {
        let Some(r) = config::take_rename_peer(config::now_ms()) else { return };
        match r {
            Some(name) if self.hub.status().connected => {
                log!("把对方改名为 {name}");
                self.hub.send(Msg::Rename { name });
            }
            Some(name) => log!("没连上对方，不改名（{name}）"),
            None => log!("rename_peer.json 无效或已过期，忽略"),
        }
    }

    /// 处理一条 ToDesktop；返回 false 表示退出。
    /// 检查更新的状态变了：按情况弹灵动岛。
    /// 有新版：只在用户正在用的这台弹、同一版本两台只弹一次（弹了告诉对方 Msg::UpdTip）；用户在另一台就等他回来。
    /// 更新中 / 重启 / 更新失败（下载安装时的）：两台各弹各的。
    fn update_changed(&mut self) {
        use crate::update::State as U;
        let st = crate::update::state();
        let prev = std::mem::replace(&mut self.upd_prev, st.clone());
        match st {
            U::Available(v) => {
                if self.upd_tip_seen.as_deref() != Some(v.as_str()) {
                    self.upd_pending = Some(v);
                    self.update_tick();
                }
            }
            U::Downloading(_, p) => {
                self.upd_pending = None;
                island::update(&island::Upd::Downloading(p));
            }
            U::Restarting(_) => island::update(&island::Upd::Restarting),
            U::Failed(e) if matches!(prev, U::Downloading(..)) => {
                island::update(&island::Upd::Failed(crate::update::short_reason(&e)));
            }
            _ => {}
        }
    }

    /// 每秒：等着弹的“新版”（用户回到这台了就弹）、刚更新上来的“已更新”。
    fn update_tick(&mut self) {
        if let Some(t) = self.upd_done_at
            && Instant::now() >= t
        {
            self.upd_done_at = None;
            if let crate::update::State::Updated(v) = crate::update::state() {
                island::update(&island::Upd::Updated(v));
            }
        }
        let Some(v) = self.upd_pending.clone() else {
            return;
        };
        if !matches!(crate::update::state(), crate::update::State::Available(ref a) if *a == v) {
            self.upd_pending = None;
            return;
        }
        let st = self.hub.status();
        if !user_here(&st) {
            return;
        }
        self.upd_pending = None;
        self.upd_tip_seen = Some(v.clone());
        // 对方不支持一键更新时不给按钮（只更新一台会连不上），去托盘 / 设置窗口里更新本机
        let peer_upd = st.any_peer_cap(crate::proto::CAP_UPDATE);
        let with_button = !st.connected || peer_upd;
        island::update(&island::Upd::Available { version: v.clone(), with_button });
        if st.connected && peer_upd {
            self.hub.send(crate::proto::Msg::UpdTip { version: v });
        }
    }

    fn handle(&mut self, m: ToDesktop) -> bool {
        match m {
            m @ (ToDesktop::ClipText { .. } | ToDesktop::ClipData { .. }) => self.incoming(m),
            ToDesktop::HideCursor => cursor::hide(),
            ToDesktop::ShowCursor => cursor::show(),
            ToDesktop::Status => {
                // 若正在校准的目标对端断线或全局暂停，自动安全关闭校准覆盖层
                if let Some(pid) = crate::calibrate::active_peer_id() {
                    let st = self.hub.status();
                    let still_up = !st.paused && st.peers.get(&pid).is_some_and(|p| p.connected);
                    if !still_up {
                        crate::calibrate::close();
                    }
                }
                self.refresh_tray();
                crate::panel::refresh(self.panel_view());
                self.push_ipc_snapshot();
            }
            ToDesktop::ClipForget => sync(|s| s.forget()),
            ToDesktop::PeerForget => {
                sync(|s| s.forget());
                if self.hub.cfg().clipboard.notify {
                    island::fail_own(&self.hub.cfg().name, "对方未接收");
                }
            }
            ToDesktop::Note(n) => self.note(&n),
            ToDesktop::KbdNote(ok) => self.kbd_note(ok),
            ToDesktop::Rename(name) => self.renamed_by_peer(&name),
            ToDesktop::SetMonitorHidden { key, hidden, restore_all } => {
                if let Err(e) = self.apply_local_monitor_hidden(&key, hidden, restore_all) {
                    log!("对端请求调整本机屏幕屏蔽被拒绝：{e}");
                } else {
                    self.push_ipc_snapshot();
                }
            }
            ToDesktop::SetMonitorOrientation { key, orientation, revert_after_ms } => {
                let ms = if revert_after_ms == 0 { ORIENT_CONFIRM_MS } else { revert_after_ms.clamp(3_000, 60_000) };
                if let Err(e) = self.apply_local_monitor_orientation(&key, orientation, ms, false) {
                    log!("对端请求旋转本机屏幕失败：{e}");
                } else {
                    self.push_ipc_snapshot();
                }
            }
            ToDesktop::ConfirmMonitorOrientation { keep } => {
                self.confirm_local_monitor_orientation(keep);
                self.push_ipc_snapshot();
            }
            ToDesktop::Calibrate { from_id, msg, .. } => {
                let cfg = self.hub.cfg();
                let st = self.hub.status();
                let peer_ids: Vec<String> = st.peers.keys().cloned().collect();
                let (local_num, _) =
                    config::assign_display_nums(&cfg.node_id, cfg.num, cfg.layout.layout.side, &peer_ids);
                crate::calibrate::handle_remote(&from_id, &cfg.name, local_num, &self.desk, msg);
                self.drain_calib_events();
            }
            ToDesktop::CalibrateLocal { axis } => {
                let ax = (!axis.trim().is_empty()).then(|| crate::geom::CalibrationAxis::parse(&axis));
                if let Err(e) = crate::calibrate::start_local_multi(self.desk.monitors.clone(), ax) {
                    log!("对端请求启动本机多屏校准失败：{e}");
                }
            }
            ToDesktop::KbdTipGone => island::keyboard_gone(),
            ToDesktop::Update => {
                self.refresh_tray();
                self.update_changed();
                crate::panel::refresh(self.panel_view());
                self.push_ipc_snapshot();
            }
            ToDesktop::UpdTipSeen(v) => self.upd_tip_seen = Some(v),
            ToDesktop::ClipFiles { from_id, from_name, summary } => self.incoming_files(from_id, from_name, summary),
            ToDesktop::FilesScanned { g, r } => self.files_scanned(g, r),
            ToDesktop::FilesReady { from_id, from_name, g, ver, r } => self.files_ready(from_id, g, ver, from_name, r),
            ToDesktop::FilesWritten(w) => self.files_written(w),
            ToDesktop::FilesSeq(seq) => {
                LAST_WRITE.with(|w| w.set(Some(seq)));
                self.last_seq = Some(seq);
            }
            ToDesktop::FilesNote(r, n) => {
                use crate::files::fetch::Note;
                // 进度只在灵动岛上（资源管理器不弹复制框），所以「提示」关了也照样显示
                match n {
                    Note::Progress { read, total } => island::files_progress(read, total, &r.summary.what(), r.man.files() as u32),
                    Note::Done(k) => island::files_done(k),
                    Note::Failed => island::files_failed(),
                    Note::Cancelled => island::files_cancelled(),
                }
            }
            ToDesktop::IpcCmd(cmd, reply_tx) => return self.handle_ipc_cmd(cmd, reply_tx),
            ToDesktop::Quit => return false,
        }
        true
    }

    /// 键盘跟随提示：键盘换到了这台（“键盘 <本机名>”）/ 被意外收回（“键盘 已收回”，两台都弹）。
    /// 两台同时只留一颗“键盘 <名字>”：本机弹了，就请对方收起它那颗（Msg::KbdTip）。
    fn kbd_note(&self, ok: bool) {
        if ok {
            self.hub.send(Msg::KbdTip);
        } else {
            log!("键盘跟随：键盘被意外收回");
        }
        island::keyboard(ok, &self.hub.cfg().name);
    }

    /// 弹剪贴板同步提示（设置里关了就不弹）。
    fn note(&self, n: &Note) {
        if self.hub.cfg().clipboard.notify {
            island::show(n);
        }
    }

    /// 本机复制的内容没同步（太大 / 敏感）：本机弹“未同步”，也让对方弹。
    /// 对方弹不弹由对方自己的设置决定。
    fn note_unsynced(&self, kind: Kind, detail: String) {
        self.note(&Note { who: self.hub.cfg().name, kind, detail: detail.clone(), ok: false });
        self.hub.send(Msg::ClipNote { kind: kind.code(), detail });
    }

    /// 双向/多机同时复制冲突：在 RACE_WINDOW（< 100ms 防抖）内，按持久化 `node_id` 字典序最小者获胜
    /// （旧版无 node_id 回退主动方优先），保证所有机器收敛到同一份剪贴板内容。
    fn race_wins(&self, from_id: &str) -> bool {
        if !sync(|s| s.in_race_window(Instant::now())) {
            return false;
        }
        let my_id = self.hub.cfg().node_id;
        if !my_id.is_empty() && !from_id.is_empty() && my_id != from_id {
            my_id.as_str() < from_id
        } else {
            self.hub.status().client
        }
    }

    /// 对方发来的剪贴板内容：校验后写入（剪贴板被占则稍后重试）。
    fn incoming(&mut self, m: ToDesktop) {
        if let ToDesktop::ClipFiles { from_id, from_name, summary } = m {
            self.incoming_files(from_id, from_name, summary);
            return;
        }
        let raw_from_id = match &m {
            ToDesktop::ClipText { from_id, .. } | ToDesktop::ClipData { from_id, .. } => from_id.clone(),
            _ => String::new(),
        };
        let cfg = self.hub.cfg();
        let st = self.hub.status();
        let peer_paused = !raw_from_id.is_empty() && cfg.is_peer_paused(&raw_from_id, "");
        let accepted = if peer_paused {
            None
        } else {
            accept_incoming(m, &cfg.clipboard, st.paused)
        };
        if let Some((ref from_id, _, _)) = accepted
            && self.race_wins(from_id)
        {
            log!("剪贴板并发复制冲突：按 node_id 决胜保留本机内容（对方={from_id}）");
            return;
        }
        // 有了更新的对方内容：之前没写进去的那条和尚未触发的本机防抖定时作废
        self.drop_pending();
        let Some((from_id, from_name, what)) = accepted else {
            // 对方剪贴板变了而本机没跟上：两边不再一致
            log!("对方的剪贴板内容没写入（暂停、关闭了同步、类型或大小不符）");
            sync(|s| s.forget());
            if !peer_paused {
                if raw_from_id.is_empty() {
                    self.hub.send(Msg::ClipForget);
                } else {
                    self.hub.send_to(raw_from_id, Msg::ClipForget);
                }
            }
            return;
        };
        self.cancel_local_clip_timer();
        let ver = sync(|s| s.incoming());
        self.try_write(PendingWrite { from_id, from_name, what, ver, tries: 0 });
    }

    /// 取消已排队的本机防抖读取定时器，避免在写入对端内容（尤其是异步拉文件清单）期间旧定时器触发并抬高 generation。
    fn cancel_local_clip_timer(&mut self) {
        self.retry = None;
        CLIP_TIMER_ARMED.with(|a| a.set(false));
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_CLIP);
        }
    }

    /// 写入对方内容；剪贴板被占则留着，定时器重试。
    fn try_write(&mut self, mut p: PendingWrite) {
        if let Incoming::Files(r) = &p.what {
            // 虚拟文件在 clip-ole 线程上写（异步），结果经 ToDesktop::FilesWritten 回来
            let g = sync(|s| s.generation);
            if !crate::files::ole::set(r.clone(), g, p.ver, p.tries) {
                sync(|s| s.forget());
                if p.from_id.is_empty() {
                    self.hub.send(Msg::ClipForget);
                } else {
                    self.hub.send_to(p.from_id, Msg::ClipForget);
                }
            }
            return;
        }
        // 提示要在写入前取（写入成功后那块内存就归系统了）
        let who = if p.from_name.trim().is_empty() {
            self.hub.status().peer_name
        } else {
            p.from_name.clone()
        };
        let note = incoming_note(&mut p.what, who);
        let r = match &mut p.what {
            Incoming::Text(t) => clip::write_text(self.hwnd, t),
            // 成功则这块内存归系统；失败时还在 b.mem 里（Busy 留着重试，放弃时随 p 释放）
            Incoming::Data(b) => clip::write_owned(self.hwnd, b.format, &mut b.mem),
            Incoming::Files(_) => return,
        };
        match r {
            Ok(seq) => {
                LAST_WRITE.with(|w| w.set(Some(seq)));
                self.last_seq = Some(seq);
                // 对方内容已到位：本机待发的旧图片不要了（对方此刻还在传的一定更新，不能丢）
                self.hub.to_net(Out::CancelClipSend);
                // 图片 / 大段文字的摘要 net 收的时候已算好
                let h = match &p.what {
                    Incoming::Text(t) => hash_text(t),
                    Incoming::Data(b) => b.hash,
                    Incoming::Files(r) => r.summary.digest,
                };
                sync(|s| s.written(p.ver, h));
                log!("已写入对方的{}", p.what.describe());
                self.note(&note);
            }
            Err(clip::WriteError::Busy) if p.tries < WRITE_RETRIES => {
                p.tries += 1;
                let delay = retry_delay_ms(p.tries);
                self.pending = Some(p);
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_WRITE, delay, None);
                }
            }
            Err(e) => {
                log!("写剪贴板失败（{}，{e:?}），放弃", p.what.describe());
                sync(|s| s.forget());
                if p.from_id.is_empty() {
                    self.hub.send(Msg::ClipForget);
                } else {
                    self.hub.send_to(p.from_id, Msg::ClipForget);
                }
            }
        }
    }

    fn drop_pending(&mut self) {
        if self.pending.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_WRITE);
            }
        }
    }

    /// 本机有了不同步的内容：待写的对方内容作废（本机的更新），两边不再一致。
    fn local_other(&mut self) {
        self.drop_pending();
        let was_synced = sync(|s| {
            s.local();
            let had = s.synced.is_some();
            s.forget();
            had
        });
        // 告诉对方两边已不一致（只在“已同步 → 不一致”时发一次），免得对方之后复制同样内容时被当成回声不发
        if was_synced && self.hub.status().connected {
            self.hub.send(Msg::ClipForget);
        }
    }

    // ---------- 复制粘贴文件 ----------

    /// 本机复制的文件展开完了：登记清单、发摘要、弹“本机 已复制 …”。展开失败（太多、名字不支持）：不同步。
    fn files_scanned(&mut self, g: u64, r: Result<crate::files::scan::Scanned, &'static str>) {
        if !sync(|s| s.current(g)) {
            return; // 展开期间又复制了别的
        }
        let s = match r {
            Ok(s) => s,
            Err(why) => {
                log!("本机复制的文件不同步：{why}");
                self.local_other();
                self.note_unsynced(Kind::Files, why.into());
                return;
            }
        };
        let Some(f) = crate::files::get() else { return };
        let digest = s.man.digest();
        // 两边已一致（又复制了同一批文件 / 刚粘出来的又被复制）：不发；本机登记过的那份清单重新算“当前”
        if !sync(|x| x.offer(g, digest)) {
            f.serve.revive(digest);
            return;
        }
        let (n, kb) = (s.man.items.len(), s.man.bytes / 1024);
        let sum = f.serve.register(s.man, s.paths);
        log!("本机复制了文件：{n} 项，{kb} KB");
        self.hub.to_net(Out::CancelClip);
        self.hub.send(sum.to_msg());
        sync(|x| x.mark_sent(digest, Instant::now()));
        self.note(&Note { who: self.hub.cfg().name, kind: Kind::Files, detail: sum.what(), ok: true });
    }

    /// 对方复制了文件（摘要）：开着同步就去拉完整清单。
    fn incoming_files(&mut self, from_id: String, from_name: String, s: crate::files::Summary) {
        let cfg = self.hub.cfg();
        let c = &cfg.clipboard;
        let single_paused = cfg.is_peer_paused(&from_id, "");
        let peer_paused = self.hub.status().paused || single_paused;
        if c.enabled && c.files && !peer_paused && self.race_wins(&from_id) {
            log!("剪贴板并发复制冲突（文件）：按 node_id 决胜保留本机内容（对方={from_id}）");
            return;
        }
        self.drop_pending();
        if !c.enabled || !c.files || peer_paused {
            log!("对方复制的文件没接收（暂停或关闭了同步）");
            sync(|x| x.forget());
            if !single_paused {
                self.hub.send_to(from_id, Msg::ClipForget);
            }
            return;
        }
        self.cancel_local_clip_timer();
        crate::files::prefetch::cancel();
        let (g, ver) = sync(|x| {
            let ver = x.incoming();
            (x.generation, ver)
        });
        crate::files::list_async(from_id, from_name, s, g, ver);
    }

    /// 对方的完整清单到了：写成剪贴板上的虚拟文件。
    fn files_ready(
        &mut self,
        from_id: String,
        g: u64,
        ver: u64,
        from_name: String,
        r: Result<Arc<crate::files::fetch::Remote>, &'static str>,
    ) {
        if !sync(|x| x.current(g)) {
            return; // 期间本机复制了别的 / 对方又复制了别的
        }
        match r {
            Ok(remote) => {
                if !crate::files::ole::usable() {
                    log!("kmlink 以管理员身份运行且 COM 安全没设成：资源管理器调不进来，不放虚拟文件");
                    sync(|x| x.forget());
                    self.hub.send_to(from_id, Msg::ClipForget);
                    let who = if from_name.trim().is_empty() {
                        self.hub.status().peer_name
                    } else {
                        from_name
                    };
                    self.note(&Note { who, kind: Kind::Files, detail: "管理员模式".into(), ok: false });
                    return;
                }
                self.try_write(PendingWrite { from_id, from_name, what: Incoming::Files(remote), ver, tries: 0 });
            }
            Err(_) => {
                sync(|x| x.forget());
                self.hub.send_to(from_id, Msg::ClipForget);
            }
        }
    }

    /// 虚拟文件写进剪贴板的结果。
    fn files_written(&mut self, w: crate::files::ole::Written) {
        let src_id = w.remote.source_node_id.clone();
        if !sync(|s| s.current(w.g)) {
            // 期间有了更新的内容（本机复制了别的 / 又复制了同样的文字 / 对方又发来别的）：这次的结果不算数。
            // 两边是否一致已说不准：都撤销“已同步”（最多多发一次），免得之后同样的内容被当回声不发
            if w.r.is_ok() {
                log!("对方的文件写入剪贴板时已有更新的内容");
            }
            sync(|s| s.forget());
            self.hub.send_to(src_id, Msg::ClipForget);
            return;
        }
        let st = self.hub.status();
        let who = st
            .peers
            .get(&w.remote.source_node_id)
            .map(|p| p.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| st.peer_name.clone());
        match w.r {
            Ok(seq) => {
                LAST_WRITE.with(|x| x.set(Some(seq)));
                self.last_seq = Some(seq);
                self.hub.to_net(Out::CancelClipSend);
                sync(|s| s.written(w.ver, w.remote.summary.digest));
                log!("已写入对方的文件（{} 项，{} KB）", w.remote.man.items.len(), w.remote.man.bytes / 1024);
                self.note(&Note { who, kind: Kind::Files, detail: w.remote.summary.what(), ok: true });
                crate::files::prefetch::begin(w.remote);
            }
            Err(clip::WriteError::Busy) if w.tries < WRITE_RETRIES => {
                let next_tries = w.tries + 1;
                let delay = retry_delay_ms(next_tries);
                self.pending = Some(PendingWrite {
                    from_id: src_id,
                    from_name: who,
                    what: Incoming::Files(w.remote),
                    ver: w.ver,
                    tries: next_tries,
                });
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_WRITE, delay, None);
                }
            }
            Err(e) => {
                log!("写入对方的文件失败（{e:?}），放弃");
                sync(|s| s.forget());
                self.hub.send_to(src_id, Msg::ClipForget);
            }
        }
    }

    /// 托盘面板上要显示的东西。
    fn panel_view(&self) -> crate::panel::View {
        let st = self.hub.status();
        let cfg = self.hub.cfg();
        let slot = config::audio_mode_slot(cfg.audio.mode, cfg.me_one());
        let labels = audio_labels(&cfg, &st.peer_name);
        let who = |k: usize| -> String { labels[k].split_once(' ').map(|(_, n)| n).unwrap_or("").chars().take(8).collect() };
        let audio_hint = match slot {
            0 => String::new(),
            1 | 2 => who(slot),
            _ => if st.connected_count() > 1 { "全部都放".to_string() } else { "两台都放".to_string() },
        };
        crate::panel::View {
            connected: st.connected,
            paused: st.paused,
            peer_name: st.peer_name.clone(),
            audio: slot,
            audio_last: config::audio_mode_slot(cfg.audio.on_mode(), cfg.me_one()).max(1),
            audio_hint,
            mouse: cfg.share.mouse,
            kbd: cfg.share.keyboard,
            clip: cfg.clipboard.enabled,
            upd: crate::update::state(),
            peer_upd: st.any_peer_cap(crate::proto::CAP_UPDATE),
        }
    }

    /// 托盘面板上点的动作（和原来菜单项做的一样）；返回 false 表示退出。
    fn panel_cmd(&mut self, c: crate::panel::Cmd) -> bool {
        use crate::panel::Cmd;
        match c {
            Cmd::Pause(on) => {
                self.apply_global_pause(on);
            }
            Cmd::Mouse(on) => {
                let k = self.hub.cfg().share.keyboard;
                self.save_share(on, k);
            }
            Cmd::Kbd(on) => {
                let m = self.hub.cfg().share.mouse;
                self.save_share(m, on);
            }
            Cmd::Audio(k) => {
                let m = config::audio_slot_mode(k, self.hub.cfg().me_one());
                self.items.check_audio(k);
                self.save_audio(m);
            }
            Cmd::Clip(on) => self.save_clip(on),
            Cmd::Check => crate::update::check_now(),
            Cmd::Update => crate::update::update_both(),
            Cmd::Settings => open_settings(),
            Cmd::Quit => {
                log!("托盘：退出");
                self.tray = None;
                self.hub.to_input(ToInput::Quit);
                return false;
            }
        }
        true
    }

    fn ipc_snapshot(&mut self, refresh_ips: bool) -> crate::ipc::AppSnapshot {
        if refresh_ips || self.ips_at.elapsed() >= Duration::from_secs(5) {
            self.local_ips = crate::ipc::lan_ips();
            self.ips_at = Instant::now();
        }
        let cfg = self.hub.cfg();
        let st = self.hub.status();
        crate::ipc::build_snapshot(&cfg, &st, self.local_ips.clone())
    }

    fn push_ipc_snapshot(&mut self) {
        let snap = self.ipc_snapshot(false);
        crate::ipc::push_snapshot(snap);
    }

    /// 持久化由本线程已同步到 `hub.cfg` 的配置修改，并在无并发外部变动时刷新 `cfg_mtime`，
    /// 避免每次 UI 点击/拖拽后 1 秒触发冗余的 `"配置文件已变化，重新加载"`。
    fn persist_cfg(&mut self, base: &Config, err_label: &str, f: impl FnOnce(&mut Config)) {
        let before = cfg_mtime(&self.hub.cfg_path);
        match config::update(base, f) {
            Ok(_) => {
                let after = cfg_mtime(&self.hub.cfg_path);
                ack_self_cfg_write(&mut self.cfg_mtime, &mut self.cfg_seen, before, after);
            }
            Err(e) => log!("{err_label}：{e}"),
        }
    }

    fn primary_peer_id(&self, cfg: &Config, st: &Status) -> Option<String> {
        st.peers
            .values()
            .find(|p| p.connected)
            .map(|p| p.id.clone())
            .or_else(|| {
                cfg.peers.first().and_then(|p| {
                    if !p.node_id.is_empty() {
                        Some(p.node_id.clone())
                    } else if !p.addr.trim().is_empty() {
                        Some(format!("addr:{}", p.addr.trim()))
                    } else {
                        None
                    }
                })
            })
    }

    fn desk_for_peer(&self, peer_id: &str, st: &Status, cache: &BTreeMap<String, config::CachedPeer>) -> Desk {
        if let Some(rt) = st.peers.get(peer_id)
            && rt.monitors_known
            && !rt.monitors.is_empty()
        {
            return Desk::new(rt.monitors.clone());
        }
        if let Some(entry) = cache.get(peer_id)
            && !entry.monitors.is_empty()
        {
            return Desk::new(entry.monitors.clone());
        }
        crate::ipc::load_peer_monitors_info()
            .map(|(_, ms)| crate::ipc::desk_from_monitors(&ms))
            .unwrap_or_else(|| crate::ipc::desk_from_monitors(&crate::ipc::placeholder_peer_monitors()))
    }

    fn sync_layout_from_canvas(&self, cfg: &mut Config, st: &Status, cache: &BTreeMap<String, config::CachedPeer>) {
        let Some(pid) = self.primary_peer_id(cfg, st) else {
            return;
        };
        let Some(&ppos) = cfg.canvas.nodes.get(&pid) else {
            return;
        };
        let lpos = cfg.canvas.nodes.get(&cfg.node_id).copied().unwrap_or_default();
        let pdesk = self.desk_for_peer(&pid, st, cache);
        if self.desk.is_empty() || pdesk.is_empty() {
            return;
        }
        let derived = crate::geom::canvas_to_layout(&self.desk, lpos, &pdesk, ppos);
        cfg.layout.layout = derived;
        cfg.layout.rev = cfg.layout.rev.max(cfg.canvas.rev);
    }

    /// 统一处理全局「暂停 / 继续」总闸：
    /// - 立即通知 `input` 与 `audio-ctl`；
    /// - 当点击「继续」（`on == false`）且当前所有在线对端均处于单机暂停态（例如单对端模式下点了行内暂停后从顶栏恢复），
    ///   一并清除单机暂停并向对端同步恢复，避免出现「点了顶栏继续却仍因单机暂停跨不过去」的状态死角。
    fn apply_global_pause(&mut self, on: bool) {
        self.items.pause.set_checked(on);
        self.hub.to_input(ToInput::Pause(on));
        self.hub.set_status(|s| s.paused = on);
        self.hub.to_net(Out::NotifyPauseChanged { evicted_node: None });
        if !on {
            // 解除暂停后清空已同步标记，确保再次复制同一内容能同步给刚恢复的对端
            sync(|s| s.forget());
            let st = self.hub.status();
            let cur = self.hub.cfg();
            let online_ids: Vec<String> = st.peers.values().filter(|p| p.connected).map(|p| p.id.clone()).collect();
            let should_clear_single = !cur.paused_peers.is_empty()
                && ((online_ids.is_empty() && cur.peers.len() <= 1)
                    || (!online_ids.is_empty() && online_ids.iter().all(|id| cur.is_peer_paused(id, ""))));
            if should_clear_single {
                let mut cleared: Vec<(String, u64)> = Vec::new();
                if let Ok(mut g) = self.hub.cfg.write() {
                    let keys: Vec<String> = g.paused_peers.iter().cloned().collect();
                    g.paused_peers.clear();
                    for k in keys {
                        let rev = config::next_rev(g.peer_pause_rev(&k));
                        g.paused_peer_revs.insert(k.clone(), rev);
                        cleared.push((k, rev));
                    }
                }
                let c2 = self.hub.cfg();
                let revs = c2.paused_peer_revs.clone();
                self.persist_cfg(&c2, "IPC 清除单机暂停失败", move |d| {
                    d.paused_peers.clear();
                    for (k, v) in &revs {
                        d.paused_peer_revs.insert(k.clone(), *v);
                    }
                });
                for (id, rev) in cleared {
                    self.hub.to_input(ToInput::PeerPause { node_id: id.clone(), paused: false });
                    if !id.starts_with("addr:") {
                        self.hub.send_to(id, Msg::PeerPause { paused: false, rev });
                    }
                }
                self.hub.to_net(Out::NotifyPauseChanged { evicted_node: None });
            }
        }
    }

    fn handle_ipc_cmd(
        &mut self,
        cmd: crate::ipc::UiCmd,
        reply_tx: crossbeam_channel::Sender<crate::ipc::CmdReply>,
    ) -> bool {
        use crate::ipc::{CmdReply, UiCmd};
        let mut keep_running = true;
        let res: Result<(), String> = match cmd {
            UiCmd::GetSnapshot => Ok(()),
            UiCmd::SetPause { paused } => {
                self.apply_global_pause(paused);
                Ok(())
            }
            UiCmd::SetShare { mouse, keyboard } => {
                let cur = self.hub.cfg().share;
                self.save_share(mouse.unwrap_or(cur.mouse), keyboard.unwrap_or(cur.keyboard));
                Ok(())
            }
            UiCmd::SetMouseSpeed { speed } => {
                let v = if speed.is_finite() {
                    (speed.clamp(crate::ipc::SPEED_MIN, crate::ipc::SPEED_MAX) * 20.0).round() / 20.0
                } else {
                    1.0
                };
                if let Ok(mut g) = self.hub.cfg.write() {
                    g.input.speed = v;
                }
                let c = self.hub.cfg();
                self.hub.to_input(ToInput::Config(Box::new(c.clone())));
                self.persist_cfg(&c, "IPC 保存速度失败", |d| d.input.speed = v);
                Ok(())
            }
            UiCmd::SetKbdFollow { enabled } => {
                self.items.follow.set_checked(enabled);
                self.save_follow(enabled);
                Ok(())
            }
            UiCmd::SetAudioSlot { slot } => {
                let c = self.hub.cfg();
                let st = self.hub.status();
                let pid = self.primary_peer_id(&c, &st);
                let currently_on = c.audio.effective_target(&c.node_id, pid.as_deref()) != "off";
                let m = config::audio_slot_mode(slot.min(3), c.me_one());
                let t = config::mode_to_target(m, &c.node_id, pid.as_deref());
                if slot == 0 || currently_on {
                    self.items.check_audio(slot.min(3));
                    self.save_audio_target(&t);
                } else {
                    // 声音关着时在设置页预选播放位置：更新 last / last_target，打开时即按此位置放
                    if let Ok(mut g) = self.hub.cfg.write() {
                        g.audio.last = m;
                        if t != "off" {
                            g.audio.last_target = t.clone();
                        }
                    }
                    let c2 = self.hub.cfg();
                    self.persist_cfg(&c2, "IPC 保存声音位置失败", |d| {
                        d.audio.last = m;
                        if t != "off" {
                            d.audio.last_target = t;
                        }
                    });
                }
                Ok(())
            }
            UiCmd::SetAudioToggle { enabled } => {
                let c = self.hub.cfg();
                let st = self.hub.status();
                let pid = self.primary_peer_id(&c, &st);
                let target = if enabled {
                    c.audio.effective_last_target(&c.node_id, pid.as_deref())
                } else {
                    "off".into()
                };
                self.save_audio_target(&target);
                Ok(())
            }
            UiCmd::SetAudioTarget { target } => {
                let t_trim = target.trim();
                if t_trim.is_empty() || t_trim.len() > 64 || t_trim.chars().any(char::is_control) {
                    Err("声音目标无效".into())
                } else {
                    let norm = if t_trim.eq_ignore_ascii_case("off") {
                        "off".to_string()
                    } else if t_trim.eq_ignore_ascii_case("all") {
                        "all".to_string()
                    } else {
                        t_trim.to_string()
                    };
                    let c = self.hub.cfg();
                    let st = self.hub.status();
                    let pid = self.primary_peer_id(&c, &st);
                    let currently_on = c.audio.effective_target(&c.node_id, pid.as_deref()) != "off";
                    if norm == "off" || currently_on {
                        self.save_audio_target(&norm);
                    } else {
                        let m = config::target_to_mode(&norm, &c.node_id);
                        if let Ok(mut g) = self.hub.cfg.write() {
                            g.audio.last_target = norm.clone();
                            g.audio.last = m;
                            g.audio.target = "off".into();
                            g.audio.mode = AudioMode::Off;
                        }
                        let c2 = self.hub.cfg();
                        self.persist_cfg(&c2, "IPC 保存声音目标失败", |d| {
                            d.audio.last_target = norm;
                            d.audio.last = m;
                            d.audio.target = "off".into();
                            d.audio.mode = AudioMode::Off;
                        });
                    }
                    Ok(())
                }
            }
            UiCmd::SetAudioVolume { volume } => {
                let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
                if let Ok(mut g) = self.hub.cfg.write() {
                    g.audio.volume = v;
                }
                let c = self.hub.cfg();
                self.persist_cfg(&c, "IPC 保存音量失败", |d| d.audio.volume = v);
                Ok(())
            }
            UiCmd::SetClipboard { enabled, files, notify } => {
                if let Some(on) = enabled {
                    self.save_clip(on);
                }
                if files.is_some() || notify.is_some() {
                    if let Ok(mut g) = self.hub.cfg.write() {
                        if let Some(f) = files {
                            g.clipboard.files = f;
                        }
                        if let Some(n) = notify {
                            g.clipboard.notify = n;
                        }
                    }
                    let c = self.hub.cfg();
                    self.persist_cfg(&c, "IPC 保存剪贴板设置失败", |d| {
                        if let Some(f) = files {
                            d.clipboard.files = f;
                        }
                        if let Some(n) = notify {
                            d.clipboard.notify = n;
                        }
                    });
                }
                Ok(())
            }
            UiCmd::SetLayout { side, offset, scale } => match crate::ipc::parse_side(&side) {
                None => Err("排布方向无效".into()),
                Some(s) => {
                    let sc = crate::ipc::sanitize_scale(scale);
                    let cur = self.hub.cfg();
                    let st = self.hub.status();
                    let pid = self.primary_peer_id(&cur, &st);
                    let cache = config::load_peers_cache();
                    let pdesk = pid
                        .as_deref()
                        .map(|id| self.desk_for_peer(id, &st, &cache))
                        .unwrap_or_else(|| {
                            crate::ipc::load_peer_monitors_info()
                                .map(|(_, ms)| crate::ipc::desk_from_monitors(&ms))
                                .unwrap_or_else(|| {
                                    crate::ipc::desk_from_monitors(&crate::ipc::placeholder_peer_monitors())
                                })
                        });
                    let pb = pdesk.bounds();
                    let (pw, ph) = (pb.w() as f64 * sc, pb.h() as f64 * sc);
                    let clamped_off = crate::ipc::clamp_offset(self.desk.bounds(), s, pw, ph, offset);
                    let new_l = crate::geom::Layout { side: s, offset: clamped_off, scale: sc };
                    let changed = cur.layout.layout.side != new_l.side
                        || cur.layout.layout.offset != new_l.offset
                        || (cur.layout.layout.scale - new_l.scale).abs() > 1e-9;
                    if changed {
                        let rev = config::next_rev(cur.layout.rev.max(cur.canvas.rev));
                        let mut updated_canvas = None;
                        if let Ok(mut g) = self.hub.cfg.write() {
                            g.layout.layout = new_l;
                            g.layout.rev = rev;
                            if let Some(ref peer_id) = pid {
                                let my_nid = g.node_id.clone();
                                let lpos = *g.canvas.nodes.entry(my_nid).or_default();
                                let ppos = crate::geom::layout_to_peer_pos(&self.desk, &pdesk, &new_l, lpos);
                                g.canvas.nodes.insert(peer_id.clone(), ppos);
                                g.canvas.rev = rev;
                                updated_canvas = Some(g.canvas.clone());
                            }
                        }
                        let c = self.hub.cfg();
                        self.hub.to_input(ToInput::Config(Box::new(c.clone())));
                        if updated_canvas.is_some() {
                            self.hub.broadcast(crate::net::canvas_msg(&c));
                        } else {
                            self.hub.broadcast(Msg::Layout {
                                side: new_l.side,
                                offset: new_l.offset,
                                scale: new_l.scale,
                                rev,
                            });
                        }
                        self.persist_cfg(&c, "IPC 保存排布失败", |d| {
                            d.layout.layout = new_l;
                            d.layout.rev = d.layout.rev.max(rev);
                            if let Some(cv) = updated_canvas {
                                d.canvas = cv;
                            }
                        });
                    }
                    Ok(())
                }
            },
            UiCmd::SetCanvas { nodes } => {
                if nodes.is_empty() || nodes.len() > 32 {
                    Err("排布节点无效".into())
                } else {
                    let mut sanitized: BTreeMap<String, NodePos> = BTreeMap::new();
                    let mut bad = false;
                    for (k, pos) in nodes {
                        let id = k.trim();
                        if id.is_empty() || id.len() > 64 || id.chars().any(char::is_control) || !pos.sane() {
                            bad = true;
                            break;
                        }
                        sanitized.insert(id.to_string(), crate::ipc::sanitize_node_pos(pos));
                    }
                    if bad || sanitized.is_empty() {
                        Err("排布坐标无效".into())
                    } else {
                        let cur = self.hub.cfg();
                        if !cur.node_id.is_empty() && !sanitized.contains_key(&cur.node_id) {
                            let lp = cur.canvas.nodes.get(&cur.node_id).copied().unwrap_or_default();
                            sanitized.insert(cur.node_id.clone(), lp);
                        }
                        let changed = cur.canvas.nodes != sanitized;
                        if changed {
                            let st = self.hub.status();
                            let cache = config::load_peers_cache();
                            let rev = config::next_rev(cur.canvas.rev);
                            let mut saved_canvas = None;
                            let mut saved_layout = None;
                            if let Ok(mut g) = self.hub.cfg.write() {
                                g.canvas.nodes = sanitized;
                                g.canvas.rev = rev;
                                self.sync_layout_from_canvas(&mut g, &st, &cache);
                                saved_canvas = Some(g.canvas.clone());
                                saved_layout = Some(g.layout.clone());
                            }
                            let c = self.hub.cfg();
                            self.hub.to_input(ToInput::Config(Box::new(c.clone())));
                            self.hub.broadcast(crate::net::canvas_msg(&c));
                            self.persist_cfg(&c, "IPC 保存多机排布失败", |d| {
                                if let Some(cv) = saved_canvas {
                                    d.canvas = cv;
                                }
                                if let Some(ly) = saved_layout {
                                    d.layout = ly;
                                }
                            });
                        }
                        Ok(())
                    }
                }
            }
            UiCmd::SetCanvasNode { id, x, y, scale } => {
                let id_trim = id.trim();
                let raw_pos = NodePos { x, y, scale };
                if id_trim.is_empty() || id_trim.len() > 64 || id_trim.chars().any(char::is_control) {
                    Err("节点标识无效".into())
                } else if !raw_pos.sane() {
                    Err("排布坐标无效".into())
                } else {
                    let pos = crate::ipc::sanitize_node_pos(raw_pos);
                    let cur = self.hub.cfg();
                    let changed = cur.canvas.nodes.get(id_trim) != Some(&pos);
                    if changed {
                        let st = self.hub.status();
                        let cache = config::load_peers_cache();
                        let rev = config::next_rev(cur.canvas.rev);
                        let mut saved_canvas = None;
                        let mut saved_layout = None;
                        if let Ok(mut g) = self.hub.cfg.write() {
                            if !g.node_id.is_empty() {
                                let my_nid = g.node_id.clone();
                                g.canvas.nodes.entry(my_nid).or_default();
                            }
                            g.canvas.nodes.insert(id_trim.to_string(), pos);
                            g.canvas.rev = rev;
                            self.sync_layout_from_canvas(&mut g, &st, &cache);
                            saved_canvas = Some(g.canvas.clone());
                            saved_layout = Some(g.layout.clone());
                        }
                        let c = self.hub.cfg();
                        self.hub.to_input(ToInput::Config(Box::new(c.clone())));
                        self.hub.broadcast(crate::net::canvas_msg(&c));
                        self.persist_cfg(&c, "IPC 保存节点排布失败", |d| {
                            if let Some(cv) = saved_canvas {
                                d.canvas = cv;
                            }
                            if let Some(ly) = saved_layout {
                                d.layout = ly;
                            }
                        });
                    }
                    Ok(())
                }
            }
            UiCmd::SetLocalName { name } => match crate::ipc::clean_name(&name) {
                None => Err("名字不能为空且最多 16 字".into()),
                Some(clean) => {
                    let changed = self.hub.cfg().name != clean;
                    if changed {
                        if let Ok(mut g) = self.hub.cfg.write() {
                            g.name = clean.clone();
                        }
                        let c = self.hub.cfg();
                        self.hub.send(hello(
                            &c,
                            self.desk.clone(),
                            self.dpis.clone(),
                            self.orientations.clone(),
                            self.hidden_monitors.clone(),
                            self.hidden_dpis.clone(),
                            self.hidden_orientations.clone(),
                        ));
                        self.persist_cfg(&c, "IPC 保存本机名失败", |d| d.name = clean);
                    }
                    Ok(())
                }
            },
            UiCmd::RenamePeer { name } => match crate::ipc::clean_name(&name) {
                None => Err("名字不能为空且最多 16 字".into()),
                Some(clean) => {
                    let st = self.hub.status();
                    if !st.connected {
                        Err("未连接对方".into())
                    } else {
                        log!("IPC：把对方改名为 {clean}");
                        if let Some(pid) = self.primary_peer_id(&self.hub.cfg(), &st)
                            && st.peers.get(&pid).is_some_and(|p| p.connected)
                        {
                            self.hub.send_to(pid, Msg::Rename { name: clean });
                        } else {
                            self.hub.send(Msg::Rename { name: clean });
                        }
                        Ok(())
                    }
                }
            },
            UiCmd::RenamePeerById { id, name } => match crate::ipc::clean_name(&name) {
                None => Err("名字不能为空且最多 16 字".into()),
                Some(clean) => {
                    let id_trim = id.trim();
                    let cur = self.hub.cfg();
                    if !id_trim.is_empty() && id_trim == cur.node_id {
                        if cur.name != clean {
                            if let Ok(mut g) = self.hub.cfg.write() {
                                g.name = clean.clone();
                            }
                            let c = self.hub.cfg();
                            self.hub.send(hello(
                                &c,
                                self.desk.clone(),
                                self.dpis.clone(),
                                self.orientations.clone(),
                                self.hidden_monitors.clone(),
                                self.hidden_dpis.clone(),
                                self.hidden_orientations.clone(),
                            ));
                            self.persist_cfg(&c, "IPC 保存本机名失败", |d| d.name = clean);
                        }
                        Ok(())
                    } else if self.hub.status().peers.get(id_trim).is_some_and(|p| p.connected) {
                        log!("IPC：把对方 {id_trim} 改名为 {clean}");
                        self.hub.send_to(id_trim, Msg::Rename { name: clean });
                        Ok(())
                    } else {
                        Err("未连接对方".into())
                    }
                }
            },
            UiCmd::SetPeerAddr { peer } => {
                self.local_ips = crate::ipc::lan_ips();
                self.ips_at = Instant::now();
                match crate::ipc::validate_peer_addr(&peer, &self.local_ips) {
                    Err(e) => Err(e.into()),
                    Ok(valid) => {
                        let cache = config::load_peers_cache();
                        let st_before = self.hub.status();
                        let mut changed = false;
                        let mut saved_peers = Vec::new();
                        let mut saved_peer = String::new();
                        let mut disconnect_ids: Vec<String> = Vec::new();
                        if let Ok(mut g) = self.hub.cfg.write() {
                            let port = g.port;
                            let target_canon = crate::ipc::canonical_peer_addr(&valid, port);
                            let before = (g.peer.clone(), g.peers.clone());
                            let prev_first = g.peers.first().cloned().or_else(|| {
                                let t = g.peer.trim();
                                (!t.is_empty()).then(|| config::PeerCfg {
                                    addr: t.to_string(),
                                    node_id: String::new(),
                                    name: String::new(),
                                })
                            });
                            if valid.is_empty() {
                                if !g.peers.is_empty() {
                                    g.peers.remove(0);
                                }
                                g.peer.clear();
                            } else {
                                let matched = cache.iter().find(|(cid, entry)| {
                                    cid.as_str() != g.node_id
                                        && !entry.last_addr.trim().is_empty()
                                        && crate::ipc::canonical_peer_addr(&entry.last_addr, port) == target_canon
                                });
                                g.unblock_peer("", &valid, port);
                                if let Some((cid, _)) = matched {
                                    g.unblock_peer(cid, &valid, port);
                                }
                                if g.peers.is_empty() {
                                    g.peers.push(config::PeerCfg {
                                        addr: valid.clone(),
                                        node_id: matched.map(|(cid, _)| cid.clone()).unwrap_or_default(),
                                        name: matched.map(|(_, e)| e.name.trim().to_string()).unwrap_or_default(),
                                    });
                                } else {
                                    let same = crate::ipc::canonical_peer_addr(&g.peers[0].addr, port) == target_canon;
                                    g.peers[0].addr = valid.clone();
                                    if !same {
                                        g.peers[0].node_id = matched.map(|(cid, _)| cid.clone()).unwrap_or_default();
                                        g.peers[0].name = matched.map(|(_, e)| e.name.trim().to_string()).unwrap_or_default();
                                    }
                                }
                            }
                            g.migrate_peers();
                            disconnect_ids = replaced_primary_peer_ids(
                                prev_first.as_ref(),
                                &valid,
                                &g.peers,
                                &st_before,
                                port,
                            );
                            changed = before.0 != g.peer || before.1 != g.peers;
                            saved_peer = g.peer.clone();
                            saved_peers = g.peers.clone();
                        }
                        if !disconnect_ids.is_empty() {
                            let drop_set: HashSet<&str> = disconnect_ids.iter().map(String::as_str).collect();
                            {
                                let mut st = self.hub.status.lock().unwrap_or_else(|e| e.into_inner());
                                for rid in &disconnect_ids {
                                    st.peers.remove(rid);
                                }
                                if st.driving_id.as_deref().is_some_and(|x| drop_set.contains(x)) {
                                    st.driving_id = None;
                                }
                                if st.driven_by.as_deref().is_some_and(|x| drop_set.contains(x)) {
                                    st.driven_by = None;
                                }
                                if st.kbd_out_id.as_deref().is_some_and(|x| drop_set.contains(x)) {
                                    st.kbd_out_id = None;
                                }
                                if st.kbd_in_id.as_deref().is_some_and(|x| drop_set.contains(x)) {
                                    st.kbd_in_id = None;
                                }
                                st.refresh_summary(None);
                            }
                            for rid in disconnect_ids {
                                self.hub.to_net(Out::DisconnectPeer { node_id: rid });
                            }
                        }
                        if changed {
                            let saved_blocked = self.hub.cfg().blocked_peers;
                            let c = self.hub.cfg();
                            self.persist_cfg(&c, "IPC 保存对方地址失败", |d| {
                                d.peer = saved_peer;
                                d.peers = saved_peers;
                                d.blocked_peers = saved_blocked;
                                d.migrate_peers();
                            });
                            self.hub.to_net(Out::WakeDialer);
                        }
                        Ok(())
                    }
                }
            }
            UiCmd::AddPeer { addr } => {
                self.local_ips = crate::ipc::lan_ips();
                self.ips_at = Instant::now();
                let trimmed = addr.trim();
                if trimmed.is_empty() {
                    Err("请输入对方地址".into())
                } else {
                    match crate::ipc::validate_peer_addr(trimmed, &self.local_ips) {
                        Err(e) => Err(e.into()),
                        Ok(valid) => {
                            let cache = config::load_peers_cache();
                            let mut err_msg: Option<&'static str> = None;
                            let mut saved_peers = Vec::new();
                            let mut saved_peer = String::new();
                            if let Ok(mut g) = self.hub.cfg.write() {
                                let port = g.port;
                                let target_canon = crate::ipc::canonical_peer_addr(&valid, port);
                                if g.peers
                                    .iter()
                                    .any(|p| crate::ipc::canonical_peer_addr(&p.addr, port) == target_canon)
                                {
                                    err_msg = Some("该地址已存在");
                                } else if g.peers.len() >= proto::MAX_PEERS {
                                    err_msg = Some("最多支持 8 台对方电脑");
                                } else {
                                    let matched = cache.iter().find(|(cid, entry)| {
                                        cid.as_str() != g.node_id
                                            && !entry.last_addr.trim().is_empty()
                                            && crate::ipc::canonical_peer_addr(&entry.last_addr, port) == target_canon
                                    });
                                    g.unblock_peer("", &valid, port);
                                    if let Some((cid, _)) = matched {
                                        g.unblock_peer(cid, &valid, port);
                                    }
                                    g.peers.push(config::PeerCfg {
                                        addr: valid,
                                        node_id: matched.map(|(cid, _)| cid.clone()).unwrap_or_default(),
                                        name: matched.map(|(_, e)| e.name.trim().to_string()).unwrap_or_default(),
                                    });
                                    g.migrate_peers();
                                    saved_peer = g.peer.clone();
                                    saved_peers = g.peers.clone();
                                }
                            }
                            if let Some(e) = err_msg {
                                Err(e.into())
                            } else {
                                let saved_blocked = self.hub.cfg().blocked_peers;
                                let c = self.hub.cfg();
                                self.persist_cfg(&c, "IPC 添加对方失败", |d| {
                                    d.peer = saved_peer;
                                    d.peers = saved_peers;
                                    d.blocked_peers = saved_blocked;
                                    d.migrate_peers();
                                });
                                self.hub.to_net(Out::WakeDialer);
                                Ok(())
                            }
                        }
                    }
                }
            }
            UiCmd::RemovePeer { id, addr } => {
                let id_trim = id.trim();
                let addr_trim = addr.as_deref().map(str::trim).unwrap_or("");
                if id_trim.is_empty() && addr_trim.is_empty() {
                    Err("缺少目标标识".into())
                } else {
                    let mut removed_ids: HashSet<String> = HashSet::new();
                    if !id_trim.is_empty() {
                        removed_ids.insert(id_trim.to_string());
                    }
                    let synth_addr = id_trim.strip_prefix("addr:").unwrap_or("");
                    let cur = self.hub.cfg();
                    let port = cur.port;
                    let addr_canon = crate::ipc::canonical_peer_addr(addr_trim, port);
                    let synth_canon = crate::ipc::canonical_peer_addr(synth_addr, port);

                    // 收集被断开设备的完整元信息（真实 node_id、名称、配置地址、可回拨地址、来源），写入静音名单阻止自动重连
                    let mut real_node_id = if !id_trim.is_empty() && !id_trim.starts_with("addr:") {
                        crate::proto::sanitize_node_id(id_trim)
                    } else {
                        String::new()
                    };
                    let mut meta_name = String::new();
                    let mut meta_cfg_addr = addr_trim.to_string();
                    let mut meta_dial_addr = String::new();
                    let mut meta_source = String::new();

                    let st_before = self.hub.status();
                    for (rid, rt) in &st_before.peers {
                        let rt_canon = crate::ipc::canonical_peer_addr(&rt.addr, port);
                        let dial_canon = crate::ipc::canonical_peer_addr(&rt.dial_addr, port);
                        if rid == id_trim
                            || (!addr_canon.is_empty() && (rt_canon == addr_canon || dial_canon == addr_canon))
                            || (!synth_canon.is_empty() && (rt_canon == synth_canon || dial_canon == synth_canon))
                        {
                            removed_ids.insert(rid.clone());
                            if real_node_id.is_empty() {
                                real_node_id = crate::proto::sanitize_node_id(rid);
                            }
                            if meta_name.is_empty() && !rt.name.trim().is_empty() {
                                meta_name = rt.name.trim().to_string();
                            }
                            if meta_dial_addr.is_empty() {
                                meta_dial_addr = if !rt.dial_addr.trim().is_empty() {
                                    rt.dial_addr.trim().to_string()
                                } else {
                                    rt.addr.trim().to_string()
                                };
                            }
                            if meta_source.is_empty() && !rt.source.trim().is_empty() {
                                meta_source = rt.source.trim().to_string();
                            }
                        }
                    }

                    let cache_before = config::load_peers_cache();
                    for (cid, entry) in &cache_before {
                        let e_canon = crate::ipc::canonical_peer_addr(&entry.last_addr, port);
                        if removed_ids.contains(cid)
                            || (!addr_canon.is_empty() && !e_canon.is_empty() && e_canon == addr_canon)
                            || (!synth_canon.is_empty() && !e_canon.is_empty() && e_canon == synth_canon)
                        {
                            removed_ids.insert(cid.clone());
                            if real_node_id.is_empty() {
                                real_node_id = crate::proto::sanitize_node_id(cid);
                            }
                            if meta_name.is_empty() && !entry.name.trim().is_empty() {
                                meta_name = entry.name.trim().to_string();
                            }
                            if meta_dial_addr.is_empty() && !entry.last_addr.trim().is_empty() {
                                meta_dial_addr = entry.last_addr.trim().to_string();
                            }
                        }
                    }

                    let mut audio_changed = false;
                    let mut saved_peer = String::new();
                    let mut saved_peers = Vec::new();
                    let mut saved_paused = std::collections::BTreeSet::new();
                    let mut saved_blocked = Vec::new();
                    let mut saved_canvas_nodes = BTreeMap::new();
                    let mut saved_audio = None;
                    if let Ok(mut g) = self.hub.cfg.write() {
                        g.peers.retain(|p| {
                            let p_canon = crate::ipc::canonical_peer_addr(&p.addr, port);
                            let match_id = !id_trim.is_empty()
                                && ((!p.node_id.is_empty() && p.node_id == id_trim)
                                    || (p.node_id.is_empty() && format!("addr:{}", p.addr) == id_trim))
                                || (!real_node_id.is_empty() && p.node_id == real_node_id);
                            let match_addr = !addr_canon.is_empty() && !p_canon.is_empty() && p_canon == addr_canon;
                            let match_synth = !synth_canon.is_empty() && !p_canon.is_empty() && p_canon == synth_canon;
                            let remove = match_id || match_addr || match_synth;
                            if remove {
                                if !p.node_id.is_empty() {
                                    removed_ids.insert(p.node_id.clone());
                                    if real_node_id.is_empty() {
                                        real_node_id = p.node_id.clone();
                                    }
                                }
                                if !p.addr.is_empty() {
                                    removed_ids.insert(format!("addr:{}", p.addr));
                                    if meta_cfg_addr.is_empty() {
                                        meta_cfg_addr = p.addr.trim().to_string();
                                    }
                                }
                                if meta_name.is_empty() && !p.name.trim().is_empty() {
                                    meta_name = p.name.trim().to_string();
                                }
                                if meta_source.is_empty() {
                                    meta_source = "configured".into();
                                }
                            }
                            !remove
                        });
                        if meta_cfg_addr.is_empty() && !synth_addr.is_empty() {
                            meta_cfg_addr = synth_addr.to_string();
                        }
                        if meta_dial_addr.is_empty() && !meta_cfg_addr.is_empty() {
                            meta_dial_addr = meta_cfg_addr.clone();
                        }
                        if meta_source.is_empty() {
                            meta_source = if !meta_cfg_addr.is_empty() { "configured".into() } else { "discovered".into() };
                        }
                        for rid in &removed_ids {
                            g.paused_peers.remove(rid);
                            g.canvas.nodes.remove(rid);
                        }
                        // 记录进静音名单（不广播删改多机共享 Canvas，避免集群内其余仍相连节点回推 3 机画布）
                        if !real_node_id.is_empty() || !meta_cfg_addr.is_empty() || !meta_dial_addr.is_empty() {
                            g.unblock_peer(&real_node_id, &meta_cfg_addr, port);
                            g.blocked_peers.push(config::BlockedPeer {
                                node_id: real_node_id.clone(),
                                name: meta_name,
                                config_addr: meta_cfg_addr,
                                addr: meta_dial_addr,
                                source: meta_source,
                                hidden: false,
                            });
                        }
                        g.migrate_peers();
                        if removed_ids.contains(g.audio.target.trim()) {
                            let nid = g.node_id.clone();
                            g.audio.set_target("off", &nid);
                            g.audio.rev = config::next_rev(g.audio.rev);
                            g.audio.rev_mode = Some(AudioMode::Off);
                            audio_changed = true;
                        }
                        if removed_ids.contains(g.audio.last_target.trim()) {
                            g.audio.last_target = "all".into();
                            g.audio.last = AudioMode::Both;
                        }
                        saved_peer = g.peer.clone();
                        saved_peers = g.peers.clone();
                        saved_paused = g.paused_peers.clone();
                        saved_blocked = g.blocked_peers.clone();
                        saved_canvas_nodes = g.canvas.nodes.clone();
                        saved_audio = Some(g.audio.clone());
                    }

                    // 同步从运行态 Status 和 peers.json 缓存清除，保证本次 CmdReply 快照立刻不含被删节点
                    {
                        let mut st = self.hub.status.lock().unwrap_or_else(|e| e.into_inner());
                        for rid in &removed_ids {
                            st.peers.remove(rid);
                        }
                        if st.driving_id.as_deref().is_some_and(|x| removed_ids.contains(x)) {
                            st.driving_id = None;
                        }
                        if st.driven_by.as_deref().is_some_and(|x| removed_ids.contains(x)) {
                            st.driven_by = None;
                        }
                        if st.kbd_out_id.as_deref().is_some_and(|x| removed_ids.contains(x)) {
                            st.kbd_out_id = None;
                        }
                        if st.kbd_in_id.as_deref().is_some_and(|x| removed_ids.contains(x)) {
                            st.kbd_in_id = None;
                        }
                        st.refresh_summary(None);
                    }
                    for cid in cache_before.keys() {
                        if removed_ids.contains(cid) {
                            config::remove_peer_cache_entry(cid);
                        }
                    }

                    let c = self.hub.cfg();
                    self.persist_cfg(&c, "IPC 删除对方失败", |d| {
                        d.peer = saved_peer;
                        d.peers = saved_peers;
                        d.paused_peers = saved_paused;
                        d.blocked_peers = saved_blocked;
                        d.canvas.nodes = saved_canvas_nodes;
                        if let Some(au) = saved_audio {
                            d.audio = au;
                        }
                        d.migrate_peers();
                    });
                    self.hub.to_input(ToInput::Config(Box::new(c.clone())));
                    if audio_changed {
                        self.hub.broadcast(Msg::AudioRoute {
                            target: c.audio.target.clone(),
                            rev: c.audio.rev,
                        });
                    }
                    for rid in removed_ids {
                        if !rid.starts_with("addr:") {
                            self.hub.to_net(Out::DisconnectPeer { node_id: rid });
                        }
                    }
                    Ok(())
                }
            }
            UiCmd::SetPeerPause { id, paused } => {
                let id_trim = id.trim();
                if id_trim.is_empty() {
                    Err("缺少目标标识".into())
                } else {
                    let mut cfg_addr = String::new();
                    let mut real_id = id_trim.to_string();
                    let mut rev = 0u64;
                    let mut saved_paused = std::collections::BTreeSet::new();
                    let mut saved_revs = BTreeMap::new();
                    if let Ok(mut g) = self.hub.cfg.write() {
                        if let Some(p) = g.peers.iter().find(|p| {
                            (!p.node_id.is_empty() && p.node_id == id_trim)
                                || format!("addr:{}", p.addr) == id_trim
                        }) {
                            cfg_addr = p.addr.clone();
                            if !p.node_id.is_empty() {
                                real_id = p.node_id.clone();
                            }
                        }
                        rev = config::next_rev(g.peer_pause_rev(&real_id));
                        g.set_peer_paused(&real_id, &cfg_addr, paused, rev);
                        saved_paused = g.paused_peers.clone();
                        saved_revs = g.paused_peer_revs.clone();
                    }
                    let c = self.hub.cfg();
                    self.persist_cfg(&c, "IPC 保存单机暂停失败", move |d| {
                        d.paused_peers = saved_paused;
                        d.paused_peer_revs = saved_revs;
                    });
                    self.hub.to_input(ToInput::PeerPause { node_id: real_id.clone(), paused });
                    self.hub.to_net(Out::NotifyPauseChanged {
                        evicted_node: paused.then(|| real_id.clone()),
                    });
                    if !real_id.starts_with("addr:") {
                        self.hub.send_to(real_id, Msg::PeerPause { paused, rev });
                    }
                    if !paused {
                        sync(|s| s.forget());
                    }
                    // 单对端场景下若之前通过顶栏开启了全局暂停，点击行内「继续」同步解除全局暂停
                    if !paused && self.hub.status().paused && self.hub.status().peers.len() <= 1 && c.peers.len() <= 1 {
                        self.items.pause.set_checked(false);
                        self.hub.to_input(ToInput::Pause(false));
                        self.hub.set_status(|s| s.paused = false);
                        self.hub.to_net(Out::NotifyPauseChanged { evicted_node: None });
                    }
                    Ok(())
                }
            }
            UiCmd::ReconnectPeer { id, addr } => {
                let id_trim = id.trim();
                let addr_trim = addr.as_deref().map(str::trim).unwrap_or("");
                if id_trim.is_empty() && addr_trim.is_empty() {
                    Err("缺少目标标识".into())
                } else {
                    let mut saved_peer = String::new();
                    let mut saved_peers = Vec::new();
                    let mut saved_blocked = Vec::new();
                    let mut reconn_nid = String::new();
                    let mut reconn_name = String::new();
                    let mut reconn_dial = String::new();
                    let mut added_to_cfg = false;

                    if let Ok(mut g) = self.hub.cfg.write() {
                        let port = g.port;
                        let removed = g.unblock_peer(id_trim, addr_trim, port);
                        if let Some(bp) = removed {
                            reconn_nid = bp.node_id;
                            reconn_name = bp.name;
                            let cfg_a = bp.config_addr.trim().to_string();
                            reconn_dial = if !bp.addr.trim().is_empty() {
                                bp.addr.trim().to_string()
                            } else {
                                cfg_a.clone()
                            };
                            if !cfg_a.is_empty() && g.peers.len() < proto::MAX_PEERS {
                                g.peers.push(config::PeerCfg {
                                    addr: cfg_a,
                                    node_id: reconn_nid.clone(),
                                    name: reconn_name.clone(),
                                });
                                added_to_cfg = true;
                            }
                        } else if !addr_trim.is_empty()
                            && addr_trim != crate::net::CABLE_ADDR
                            && addr_trim != crate::net::BT_ADDR
                            && g.peers.len() < proto::MAX_PEERS
                        {
                            reconn_nid = if id_trim.starts_with("addr:") {
                                String::new()
                            } else {
                                crate::proto::sanitize_node_id(id_trim)
                            };
                            reconn_dial = addr_trim.to_string();
                            g.peers.push(config::PeerCfg {
                                addr: addr_trim.to_string(),
                                node_id: reconn_nid.clone(),
                                name: String::new(),
                            });
                            added_to_cfg = true;
                        } else {
                            reconn_nid = crate::proto::sanitize_node_id(id_trim);
                        }
                        g.migrate_peers();
                        saved_peer = g.peer.clone();
                        saved_peers = g.peers.clone();
                        saved_blocked = g.blocked_peers.clone();
                    }

                    // 对于「已发现 / 连入 / USB」设备（无固定 config_addr），先回填一条缓存记录使其立刻回到连接列表
                    if !added_to_cfg && !reconn_nid.is_empty() {
                        config::save_peer_cache_entry(
                            &reconn_nid,
                            config::CachedPeer {
                                name: reconn_name,
                                monitors: Vec::new(),
                                dpis: Vec::new(),
                                orientations: Vec::new(),
                                hidden_monitors: Vec::new(),
                                hidden_dpis: Vec::new(),
                                hidden_orientations: Vec::new(),
                                last_addr: reconn_dial.clone(),
                            },
                        );
                    }

                    let c = self.hub.cfg();
                    self.persist_cfg(&c, "IPC 重连对方失败", |d| {
                        d.peer = saved_peer;
                        d.peers = saved_peers;
                        d.blocked_peers = saved_blocked;
                        d.migrate_peers();
                    });
                    let mut addrs = Vec::new();
                    if !reconn_dial.is_empty() {
                        addrs.push(reconn_dial);
                    }
                    self.hub.to_net(Out::ReconnectPeer { node_id: reconn_nid, addrs });
                    Ok(())
                }
            }
            UiCmd::ForgetDisconnectedPeer { id } => {
                let id_trim = id.trim();
                if id_trim.is_empty() {
                    Err("缺少目标标识".into())
                } else {
                    let mut saved_blocked = Vec::new();
                    if let Ok(mut g) = self.hub.cfg.write() {
                        let clean_nid = crate::proto::sanitize_node_id(id_trim);
                        g.blocked_peers.retain_mut(|bp| {
                            let matched = bp.effective_id() == id_trim
                                || (!clean_nid.is_empty() && bp.node_id == clean_nid);
                            if !matched {
                                return true;
                            }
                            if !bp.node_id.is_empty() {
                                // 对拥有真实 node_id 的局域网设备置 hidden=true：隐藏收纳条但保留后台拦截，防止清除瞬间又被自动连回
                                bp.hidden = true;
                                true
                            } else {
                                false
                            }
                        });
                        saved_blocked = g.blocked_peers.clone();
                    }
                    let c = self.hub.cfg();
                    self.persist_cfg(&c, "IPC 清除断开记录失败", |d| {
                        d.blocked_peers = saved_blocked;
                    });
                    Ok(())
                }
            }
            UiCmd::SetMonitorHidden { node_id, key, hidden } => {
                let target_id = node_id.trim();
                let cur = self.hub.cfg();
                if target_id.is_empty() || target_id == cur.node_id {
                    self.apply_local_monitor_hidden(&key, hidden, false)
                } else {
                    let st = self.hub.status();
                    match st.peers.get(target_id) {
                        Some(p) if p.connected => {
                            if p.caps & crate::proto::CAP_MONITOR_SHIELD == 0 {
                                Err("对方版本过旧，不支持远程屏蔽屏幕".into())
                            } else {
                                log!(
                                    "IPC：请求对端 {target_id} {}屏幕 {key}",
                                    if hidden { "屏蔽" } else { "恢复" }
                                );
                                self.hub.send_to(
                                    target_id,
                                    Msg::SetMonitorHidden {
                                        key: key.trim().to_string(),
                                        hidden,
                                        restore_all: false,
                                    },
                                );
                                Ok(())
                            }
                        }
                        _ => Err("未连接对方".into()),
                    }
                }
            }
            UiCmd::RestoreAllMonitors => {
                if let Err(e) = self.apply_local_monitor_hidden("", false, true) {
                    Err(e)
                } else {
                    let st = self.hub.status();
                    for (pid, p) in &st.peers {
                        if p.connected
                            && !p.hidden_monitors.is_empty()
                            && (p.caps & crate::proto::CAP_MONITOR_SHIELD) != 0
                        {
                            log!("IPC：请求对端 {pid} 恢复全部已屏蔽屏幕");
                            self.hub.send_to(
                                pid.clone(),
                                Msg::SetMonitorHidden { key: String::new(), hidden: false, restore_all: true },
                            );
                        }
                    }
                    Ok(())
                }
            }
            UiCmd::SetMonitorOrientation { node_id, key, orientation } => {
                let target_id = node_id.trim();
                let deg = crate::proto::sanitize_orientation(orientation);
                let cur = self.hub.cfg();
                if target_id.is_empty() || target_id == cur.node_id {
                    self.apply_local_monitor_orientation(&key, deg, ORIENT_CONFIRM_MS, true)
                } else {
                    let st = self.hub.status();
                    match st.peers.get(target_id) {
                        Some(p) if p.connected => {
                            if p.caps & crate::proto::CAP_DISPLAY_ROTATE == 0 {
                                Err("该设备仅支持自动识别朝向，不支持远程旋转".into())
                            } else {
                                let role_label = if key.trim().starts_with("0,0,") {
                                    "主屏".to_string()
                                } else {
                                    "副屏".to_string()
                                };
                                let prev_orientation = p
                                    .monitors
                                    .iter()
                                    .enumerate()
                                    .find(|(_, r)| config::monitor_key(**r) == key.trim())
                                    .and_then(|(i, _)| p.orientations.get(i).copied())
                                    .unwrap_or(0);
                                let peer_ids: Vec<String> = st.peers.keys().cloned().collect();
                                let (_, num_map) = config::assign_display_nums(
                                    &cur.node_id,
                                    cur.num,
                                    cur.layout.layout.side,
                                    &peer_ids,
                                );
                                let peer_num = num_map.get(target_id).copied().unwrap_or(2);
                                log!("IPC：请求对端 {target_id} 将屏幕 {key} 旋转至 {deg}°");
                                self.hub.send_to(
                                    target_id,
                                    Msg::SetMonitorOrientation {
                                        key: key.trim().to_string(),
                                        orientation: deg,
                                        revert_after_ms: ORIENT_CONFIRM_MS,
                                    },
                                );
                                let expires = config::now_ms().saturating_add(ORIENT_CONFIRM_MS as u64);
                                self.hub.set_status(|s| {
                                    s.pending_rotation = Some(crate::hub::PendingRotationInfo {
                                        node_id: target_id.to_string(),
                                        node_num: peer_num,
                                        node_name: p.name.clone(),
                                        role_label,
                                        orientation: deg,
                                        prev_orientation,
                                        expires_at_ms: expires,
                                        total_ms: ORIENT_CONFIRM_MS,
                                    });
                                });
                                unsafe {
                                    SetTimer(Some(self.hwnd), TIMER_REMOTE_ROT_EXPIRE, ORIENT_CONFIRM_MS + 400, None);
                                }
                                Ok(())
                            }
                        }
                        _ => Err("未连接对方".into()),
                    }
                }
            }
            UiCmd::ConfirmMonitorOrientation { node_id, keep } => {
                let cur = self.hub.cfg();
                let pending_id = self
                    .hub
                    .status()
                    .pending_rotation
                    .as_ref()
                    .map(|p| p.node_id.clone())
                    .unwrap_or_default();
                let target_id = if !node_id.trim().is_empty() { node_id.trim() } else { pending_id.as_str() };
                if target_id.is_empty() || target_id == cur.node_id {
                    self.confirm_local_monitor_orientation(keep);
                } else {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_REMOTE_ROT_EXPIRE);
                    }
                    self.hub.send_to(target_id, Msg::ConfirmMonitorOrientation { keep });
                    self.hub.set_status(|s| {
                        s.pending_rotation = None;
                    });
                }
                Ok(())
            }
            UiCmd::StartCalibration { peer_id, axis, dual } => {
                let pid = peer_id.trim();
                let cur = self.hub.cfg();
                let st = self.hub.status();
                match st.peers.get(pid).filter(|p| p.connected) {
                    None => Err("目标电脑未在线".into()),
                    Some(peer) if peer.caps & crate::proto::CAP_CALIBRATE == 0 => {
                        Err("对方版本较旧，请升级后再使用跨屏校准".into())
                    }
                    Some(peer) => {
                        let local_pos = cur.canvas.nodes.get(&cur.node_id).copied().unwrap_or_default();
                        let peer_desk = if peer.monitors.is_empty() {
                            Desk::new(vec![crate::geom::Rect::new(0, 0, 1920, 1080)])
                        } else {
                            Desk::new(peer.monitors.clone())
                        };
                        let peer_pos = cur.canvas.nodes.get(pid).copied().unwrap_or_else(|| {
                            crate::geom::layout_to_peer_pos(&self.desk, &peer_desk, &cur.layout.layout, local_pos)
                        });
                        let cur_layout = crate::geom::canvas_to_layout(&self.desk, local_pos, &peer_desk, peer_pos);
                        let init_axis = match axis.as_deref() {
                            Some(s) => crate::geom::CalibrationAxis::parse(s),
                            None => {
                                if cur_layout.side.horizontal() {
                                    crate::geom::CalibrationAxis::Horizontal
                                } else {
                                    crate::geom::CalibrationAxis::Vertical
                                }
                            }
                        };
                        self.calib_seq = self.calib_seq.wrapping_add(1).max(1);
                        let session_id = (config::now_ms() << 12) ^ self.calib_seq;
                        let start_msg = crate::calibrate::start_host(crate::calibrate::HostInit {
                            session_id,
                            peer_id: pid.to_string(),
                            peer_name: peer.name.clone(),
                            local_desk: self.desk.clone(),
                            local_pos,
                            peer_desk,
                            peer_pos,
                            axis: init_axis,
                            dual: dual.unwrap_or(false),
                            side: cur_layout.side,
                        });
                        log!("IPC：发起与 {pid}（{}）的跨屏位置校准", peer.name);
                        self.hub.send_to(pid, start_msg);
                        Ok(())
                    }
                }
            }
            UiCmd::StartLocalCalibration { node_id, axis } => {
                let target_id = node_id.trim();
                let cur = self.hub.cfg();
                if target_id.is_empty() || target_id == cur.node_id {
                    let ax = axis.as_deref().map(crate::geom::CalibrationAxis::parse);
                    crate::calibrate::start_local_multi(self.desk.monitors.clone(), ax)
                } else {
                    let st = self.hub.status();
                    match st.peers.get(target_id).filter(|p| p.connected) {
                        None => Err("目标电脑未在线".into()),
                        Some(p) if p.caps & crate::proto::CAP_CALIBRATE == 0 => {
                            Err("对方版本较旧，不支持多屏校准".into())
                        }
                        Some(p) if p.monitors.len() < 2 => Err("该电脑仅有 1 块活跃屏幕".into()),
                        Some(_) => {
                            self.hub.send_to(
                                target_id,
                                Msg::CalibrateLocal { axis: axis.unwrap_or_default() },
                            );
                            Ok(())
                        }
                    }
                }
            }
            UiCmd::CancelCalibration => {
                crate::calibrate::cancel_and_notify();
                self.drain_calib_events();
                Ok(())
            }
            UiCmd::SetKey { key } => {
                let k: String = key.chars().filter(|c| !c.is_whitespace()).collect();
                if config::parse_key(&k).is_none() {
                    Err("须为 64 位十六进制".into())
                } else {
                    let lower = k.to_ascii_lowercase();
                    if self.hub.cfg().key != lower {
                        if let Ok(mut g) = self.hub.cfg.write() {
                            g.key = lower.clone();
                        }
                        let c = self.hub.cfg();
                        self.persist_cfg(&c, "IPC 保存密钥失败", |d| d.key = lower);
                    }
                    Ok(())
                }
            }
            UiCmd::RotateKey => {
                let fresh = config::new_key_hex();
                if let Ok(mut g) = self.hub.cfg.write() {
                    g.key = fresh.clone();
                    g.blocked_peers.clear();
                    g.paused_peers.clear();
                }
                let c = self.hub.cfg();
                self.persist_cfg(&c, "IPC 换新密钥失败", |d| {
                    d.key = fresh;
                    d.blocked_peers.clear();
                    d.paused_peers.clear();
                });
                Ok(())
            }
            UiCmd::SetAutostart { enabled } => {
                sys::autostart_set(enabled);
                let actual = sys::autostart_get().is_some();
                self.items.autostart.set_checked(actual);
                self.save_autostart(actual);
                Ok(())
            }
            UiCmd::SetHotkey { vk } => {
                if !crate::ipc::hotkey_ok(vk) {
                    Err("只能用功能键".into())
                } else {
                    if let Ok(mut g) = self.hub.cfg.write() {
                        g.input.hotkey_vk = vk;
                    }
                    let c = self.hub.cfg();
                    self.hub.to_input(ToInput::Config(Box::new(c.clone())));
                    self.persist_cfg(&c, "IPC 保存热键失败", |d| d.input.hotkey_vk = vk);
                    Ok(())
                }
            }
            UiCmd::CheckUpdate => {
                crate::update::check_now();
                Ok(())
            }
            UiCmd::StartUpdate => {
                crate::update::update_both();
                Ok(())
            }
            UiCmd::OpenSettings => {
                open_settings();
                Ok(())
            }
            UiCmd::OpenConfigDir => {
                open_config_dir();
                Ok(())
            }
            UiCmd::Quit => {
                log!("IPC：退出");
                self.tray = None;
                self.hub.to_input(ToInput::Quit);
                keep_running = false;
                Ok(())
            }
        };
        let snap = self.ipc_snapshot(false);
        let reply = match res {
            Ok(()) => CmdReply::ok(snap.clone()),
            Err(e) => CmdReply::err(e),
        };
        let _ = reply_tx.send(reply);
        crate::ipc::push_snapshot(snap);
        crate::panel::refresh(self.panel_view());
        keep_running
    }

    /// 菜单事件；返回 false 表示退出。
    fn menu(&mut self, id: &MenuId) -> bool {
        let it = &self.items;
        if id == it.settings.id() {
            open_settings();
        } else if id == it.pause.id() {
            let on = it.pause.is_checked();
            self.apply_global_pause(on);
        } else if id == it.follow.id() {
            let on = it.follow.is_checked();
            self.save_follow(on);
        } else if let Some(k) = it.audio_items.iter().position(|x| x.id() == id) {
            let m = config::audio_slot_mode(k, self.hub.cfg().me_one());
            it.check_audio(k);
            self.save_audio(m);
        } else if id == it.autostart.id() {
            let want = it.autostart.is_checked();
            sys::autostart_set(want);
            let actual = sys::autostart_get().is_some();
            it.autostart.set_checked(actual);
            self.save_autostart(actual);
        } else if id == it.folder.id() {
            open_config_dir();
        } else if id == it.quit.id() {
            log!("托盘：退出");
            // 先移除托盘图标，免得进程退出后留下残影
            self.tray = None;
            self.hub.to_input(ToInput::Quit);
            return false;
        }
        true
    }

    /// 托盘“键盘跟随”：内存里先改好并立刻通知 input（不等重新加载），再存进配置文件（只动这一项）。
    fn save_follow(&mut self, on: bool) {
        log!("托盘：键盘跟随{}", if on { "开" } else { "关" });
        if let Ok(mut g) = self.hub.cfg.write() {
            g.input.kbd_follow = on;
        }
        let c = self.hub.cfg();
        self.hub.to_input(ToInput::Config(Box::new(c.clone())));
        self.persist_cfg(&c, "保存配置失败", |c| c.input.kbd_follow = on);
    }

    /// 托盘面板的鼠标 / 键盘开关：内存里先改（新 rev），马上通知 input、发给对方，再存进配置文件（只动这一项）。
    fn save_share(&mut self, mouse: bool, keyboard: bool) {
        let cur = self.hub.cfg().share;
        if (cur.mouse, cur.keyboard) == (mouse, keyboard) {
            return;
        }
        log!("托盘：鼠标{} 键盘{}", if mouse { "开" } else { "关" }, if keyboard { "开" } else { "关" });
        let rev = config::next_rev(cur.rev);
        let share = config::ShareCfg { mouse, keyboard, rev };
        if let Ok(mut g) = self.hub.cfg.write() {
            g.share = share.clone();
        }
        let c = self.hub.cfg();
        self.hub.to_input(ToInput::Config(Box::new(c.clone())));
        self.hub.send(crate::net::share_msg(&c));
        self.persist_cfg(&c, "保存配置失败", |d| d.share = share);
    }

    /// 托盘面板的剪贴板开关：内存里先改，再存进配置文件（只动 clipboard.enabled）。
    fn save_clip(&mut self, on: bool) {
        if self.hub.cfg().clipboard.enabled == on {
            return;
        }
        log!("托盘：剪贴板{}", if on { "开" } else { "关" });
        if let Ok(mut g) = self.hub.cfg.write() {
            g.clipboard.enabled = on;
        }
        if !on {
            sync(|s| s.forget());
        }
        let c = self.hub.cfg();
        self.persist_cfg(&c, "保存配置失败", |d| d.clipboard.enabled = on);
    }

    /// 托盘“声音”（旧版 2-PC AudioMode 入口）：转换为多机目标并统一走 `save_audio_target`。
    fn save_audio(&mut self, m: AudioMode) {
        let c = self.hub.cfg();
        let st = self.hub.status();
        let pid = self.primary_peer_id(&c, &st);
        let target = config::mode_to_target(m, &c.node_id, pid.as_deref());
        self.save_audio_target(&target);
    }

    /// 多机声音路由目标保存与广播（同时镜像到旧版 `audio.mode` 与托盘勾选项）。
    fn save_audio_target(&mut self, target: &str) {
        let cur = self.hub.cfg();
        let st = self.hub.status();
        let pid = self.primary_peer_id(&cur, &st);
        let prev_eff = cur.audio.effective_target(&cur.node_id, pid.as_deref());
        let next = if target.trim().eq_ignore_ascii_case("off") || target.trim().is_empty() {
            "off".to_string()
        } else if target.trim().eq_ignore_ascii_case("all") {
            "all".to_string()
        } else {
            target.trim().to_string()
        };
        if prev_eff == next && cur.audio.target == next {
            return;
        }
        log!("声音路由：{next}");
        let rev = config::next_rev(cur.audio.rev);
        let m = config::target_to_mode(&next, &cur.node_id);
        let mut saved_audio = None;
        if let Ok(mut g) = self.hub.cfg.write() {
            let nid = g.node_id.clone();
            g.audio.set_target(&next, &nid);
            g.audio.rev = rev;
            g.audio.rev_mode = Some(m);
            saved_audio = Some(g.audio.clone());
        }
        let c = self.hub.cfg();
        let slot = config::audio_mode_slot(c.audio.mode, c.me_one());
        self.items.check_audio(slot);
        self.hub.broadcast(Msg::AudioRoute { target: next, rev });
        self.persist_cfg(&c, "保存配置失败", |d| {
            if let Some(au) = saved_audio {
                d.audio.mode = au.mode;
                d.audio.last = au.last;
                d.audio.target = au.target;
                d.audio.last_target = au.last_target;
                d.audio.rev = d.audio.rev.max(rev);
                d.audio.rev_mode = Some(m);
            }
        });
    }

    /// 托盘勾选和当前声音模式对齐（设置窗口改的、对方同步过来的都在这里跟上）。
    /// 编号、名字变了（连上对方、改名）也在这里换文字。
    fn sync_audio_menu(&mut self) {
        let c = self.hub.cfg();
        let slot = config::audio_mode_slot(c.audio.mode, c.me_one());
        let labels = audio_labels(&c, &self.hub.status().peer_name);
        if self.audio_shown.as_ref().is_some_and(|(s, l)| *s == slot && *l == labels) {
            return;
        }
        for (it, t) in self.items.audio_items.iter().zip(&labels) {
            it.set_text(t);
        }
        self.items.check_audio(slot);
        self.audio_shown = Some((slot, labels));
    }

    /// 把 autostart 存进配置文件（读-改-写，只动这一项）：若写前磁盘无外部未加载修改，写后刷新 cfg_mtime 避免冗余重载；
    /// 若写前已有外部修改，保留旧 cfg_mtime 让 check_config 照常吸收，绝不吞掉外部修改。
    fn save_autostart(&mut self, on: bool) {
        if let Ok(mut g) = self.hub.cfg.write() {
            g.autostart = on;
        }
        let c = self.hub.cfg();
        self.persist_cfg(&c, "保存配置失败", |c| c.autostart = on);
    }

    fn on_timer(&mut self, id: usize) {
        match id {
            TIMER_CLIP => {
                CLIP_TIMER_ARMED.with(|a| a.set(false));
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_CLIP);
                }
                self.clipboard_changed();
            }
            TIMER_DISPLAY => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_DISPLAY);
                }
                self.display_changed();
            }
            TIMER_CONFIG => {
                self.check_config();
                self.sync_audio_menu();
                self.check_rename_peer();
                match config::take_update_cmd(config::now_ms()).as_deref() {
                    Some("check") => crate::update::check_now(),
                    Some("update") => crate::update::update_both(),
                    // 设置窗口连接页的暂停 / 继续（和托盘同一个动作）
                    Some("pause") => {
                        self.panel_cmd(crate::panel::Cmd::Pause(true));
                    }
                    Some("resume") => {
                        self.panel_cmd(crate::panel::Cmd::Pause(false));
                    }
                    _ => {}
                }
                self.update_tick();
                // status.json 上次没写成就重试（内容没变时是空操作）
                let st = self.hub.status();
                self.write_status(&st);
                self.push_ipc_snapshot();
                // 兜底：万一叫醒消息或 WM_CLIPBOARDUPDATE 丢了（如安全桌面/探索器重启）
                let cur_seq = clip::seq();
                if !CLIP_TIMER_ARMED.with(|a| a.get())
                    && self.retry.is_none()
                    && LAST_WRITE.with(|w| w.get()) != Some(cur_seq)
                    && self.last_seq != Some(cur_seq)
                {
                    self.clipboard_changed();
                }
                self.pump();
            }
            TIMER_WRITE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_WRITE);
                }
                if let Some(p) = self.pending.take() {
                    self.try_write(p);
                }
            }
            TIMER_ORIENT_REVERT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_ORIENT_REVERT);
                }
                log!("本机屏幕旋转 15 秒未确认，自动还原原朝向");
                self.confirm_local_monitor_orientation(false);
                self.push_ipc_snapshot();
            }
            TIMER_REMOTE_ROT_EXPIRE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_REMOTE_ROT_EXPIRE);
                }
                self.hub.set_status(|s| {
                    s.pending_rotation = None;
                });
                self.push_ipc_snapshot();
            }
            _ => {}
        }
    }

    fn clipboard_changed(&mut self) {
        let seq = clip::seq();
        if LAST_WRITE.with(|w| w.get()) == Some(seq) || self.last_seq == Some(seq) {
            return;
        }
        // 剪贴板是我们自己放的虚拟文件（clip-ole 线程）：不读（读延迟渲染的格式会回到自己身上）
        if crate::files::ole::owns_clipboard() {
            self.last_seq = Some(seq);
            return;
        }
        let c = self.hub.cfg();
        let st = self.hub.status();
        let has_unpaused_peer = st.peers.is_empty()
            || st
                .peers
                .values()
                .any(|p| p.connected && !c.is_peer_paused(&p.id, ""));
        if !c.clipboard.enabled || !st.connected || st.paused || !has_unpaused_peer {
            // 不同步，但要记下本机有了别的内容
            self.retry = None;
            self.last_seq = Some(seq);
            crate::files::local_changed();
            self.local_other();
            return;
        }
        let max_text = c.clipboard.max_text_kb as usize * 1024;
        let max_image = c.clipboard.max_image_mb as usize * 1024 * 1024;
        let want_files = c.clipboard.files && st.any_peer_cap(crate::proto::CAP_FILES);
        let content = match clip::read(self.hwnd, max_text, c.clipboard.images, max_image, want_files) {
            Ok(x) => x,
            Err(clip::Busy) => {
                // 打不开：不记 last_seq，渐进退避重试
                match next_retry(self.retry, seq) {
                    Some(n) => {
                        self.retry = Some((seq, n));
                        let delay = retry_delay_ms(n);
                        CLIP_TIMER_ARMED.with(|a| a.set(true));
                        unsafe {
                            SetTimer(Some(self.hwnd), TIMER_CLIP, delay, None);
                        }
                    }
                    None => {
                        log!("剪贴板连续 {CLIP_RETRIES} 次被占用，放弃这次同步");
                        self.retry = None;
                        self.last_seq = Some(seq);
                        self.local_other();
                    }
                }
                return;
            }
        };
        self.retry = None;
        self.last_seq = Some(seq);
        // 本机剪贴板有了新内容：之前发出的文件清单变旧、对方文件的预取作废
        crate::files::local_changed();
        match content {
            clip::Content::Files(paths) => {
                let generation = sync(|s| s.local());
                self.drop_pending();
                crate::files::scan_async(generation, paths);
            }
            clip::Content::Text(text) if !is_big_text(&text) => {
                let h = hash_text(&text);
                // 两边已一致（回声 / 同应用短时间重复写）：不发；待写的对方内容也照常写
                if !sync(|s| {
                    let g = s.local();
                    s.offer(g, h)
                }) {
                    return;
                }
                self.drop_pending();
                let byte_len = text.len();
                let detail = island::preview(&text);
                // 先让 net 丢掉还没发完的旧图片，再发新内容
                self.hub.to_net(Out::CancelClip);
                self.hub.send(Msg::ClipText { text });
                sync(|s| s.mark_sent(h, Instant::now()));
                log!("剪贴板文字已发出（{byte_len} 字节）");
                self.note(&Note { who: c.name.clone(), kind: Kind::Text, detail, ok: true });
            }
            clip::Content::Text(text) => {
                let generation = sync(|s| s.local());
                self.drop_pending();
                submit(&self.hub, Job { generation, format: clip::CF_UNICODETEXT, data: Payload::Text(text) });
            }
            clip::Content::Image { format, data } => {
                log!("本机复制了图片（格式 {format}，{} KB）", data.len() / 1024);
                let generation = sync(|s| s.local());
                self.drop_pending();
                submit(&self.hub, Job { generation, format, data: Payload::Image(data) });
            }
            clip::Content::TooBig { image, size } => {
                if every(&mut self.skip_log, Instant::now(), SKIP_LOG_EVERY) {
                    log!("剪贴板{}太大（约 {} KB），不同步", if image { "图片" } else { "文字" }, size / 1024);
                }
                self.local_other();
                let (kind, limit) = if image {
                    (Kind::Image, format!("{} MB", c.clipboard.max_image_mb))
                } else {
                    (Kind::Text, limit_text(c.clipboard.max_text_kb))
                };
                self.note_unsynced(kind, format!("超过 {limit}"));
            }
            clip::Content::Concealed(reason) => {
                log!("本机剪贴板是敏感内容（{reason}），不同步");
                self.local_other();
                self.note_unsynced(Kind::Secret, "敏感内容".into());
            }
            clip::Content::Other => self.local_other(),
        }
    }

    fn apply_local_monitor_hidden(&mut self, key: &str, hidden: bool, restore_all: bool) -> Result<(), String> {
        let (all_desk, _all_dpis) = sys::monitors_dpi();
        let cur = self.hub.cfg();
        let mut next_hidden = cur.hidden_monitors.clone();
        if restore_all {
            if next_hidden.is_empty() {
                return Ok(());
            }
            next_hidden.clear();
        } else {
            let k = key.trim();
            if k.is_empty() {
                return Err("缺少显示器标识".into());
            }
            if hidden {
                let exists = all_desk.monitors.iter().any(|&r| config::monitor_key(r) == k);
                if !exists {
                    return Err("未找到该显示器".into());
                }
                let remaining = all_desk
                    .monitors
                    .iter()
                    .filter(|&&r| {
                        let mk = config::monitor_key(r);
                        mk != k && !next_hidden.contains(&mk)
                    })
                    .count();
                if remaining == 0 {
                    return Err("至少保留 1 块活跃屏幕".into());
                }
                next_hidden.insert(k.to_string());
            } else {
                next_hidden.remove(k);
            }
        }
        if next_hidden == cur.hidden_monitors {
            return Ok(());
        }
        if let Ok(mut g) = self.hub.cfg.write() {
            g.hidden_monitors = next_hidden.clone();
        }
        let c = self.hub.cfg();
        let saved = next_hidden.clone();
        self.persist_cfg(&c, "保存屏幕屏蔽配置失败", move |d| {
            d.hidden_monitors = saved;
        });
        let (act_desk, act_dpis, act_orients, hid_mons, hid_dpis, hid_orients) =
            sys::active_monitors_full(&c.hidden_monitors);
        self.desk = act_desk.clone();
        self.dpis = act_dpis.clone();
        self.orientations = act_orients.clone();
        self.hidden_monitors = hid_mons.clone();
        self.hidden_dpis = hid_dpis.clone();
        self.hidden_orientations = hid_orients.clone();
        self.hub.to_input(ToInput::Config(Box::new(c.clone())));
        self.hub.to_input(ToInput::LocalDesk(act_desk.clone()));
        self.hub.send(hello(&c, act_desk, act_dpis, act_orients, hid_mons, hid_dpis, hid_orients));
        log!(
            "本机屏幕屏蔽已更新：活跃 {} 块，已屏蔽 {} 块",
            self.desk.monitors.len(),
            self.hidden_monitors.len()
        );
        Ok(())
    }

    fn apply_local_monitor_orientation(
        &mut self,
        key: &str,
        orientation: u16,
        revert_after_ms: u32,
        show_banner: bool,
    ) -> Result<(), String> {
        let key_trim = key.trim();
        let deg = crate::proto::sanitize_orientation(orientation);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ORIENT_REVERT);
        }
        let applied = sys::set_monitor_orientation(key_trim, deg, false)?;
        if applied.prev_orientation == applied.new_orientation {
            return Ok(());
        }
        let role_label = if key_trim.starts_with("0,0,") { "主屏".to_string() } else { "副屏".to_string() };
        let prev_deg = applied.prev_orientation;
        self.local_pending_rot = Some(applied);
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_ORIENT_REVERT, revert_after_ms.max(3_000), None);
        }
        if show_banner {
            let cur = self.hub.cfg();
            let st = self.hub.status();
            let peer_ids: Vec<String> = st.peers.keys().cloned().collect();
            let (local_num, _) =
                config::assign_display_nums(&cur.node_id, cur.num, cur.layout.layout.side, &peer_ids);
            let expires = config::now_ms().saturating_add(revert_after_ms as u64);
            self.hub.set_status(|s| {
                s.pending_rotation = Some(crate::hub::PendingRotationInfo {
                    node_id: cur.node_id.clone(),
                    node_num: local_num,
                    node_name: cur.name.clone(),
                    role_label,
                    orientation: deg,
                    prev_orientation: prev_deg,
                    expires_at_ms: expires,
                    total_ms: revert_after_ms,
                });
            });
        }
        log!("本机屏幕 {key_trim} 已动态旋转至 {deg}°（{}s 内待确认）", revert_after_ms / 1000);
        self.display_changed();
        Ok(())
    }

    fn confirm_local_monitor_orientation(&mut self, keep: bool) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ORIENT_REVERT);
        }
        if let Some(applied) = self.local_pending_rot.take() {
            if keep {
                if let Err(e) = sys::persist_monitor_orientation(&applied) {
                    log!("持久化本机屏幕旋转失败：{e}");
                } else {
                    log!("本机屏幕方向 {}° 已确认保留", applied.new_orientation);
                }
            } else if let Err(e) = sys::revert_monitor_orientation(&applied) {
                log!("还原本机屏幕方向失败：{e}");
            } else {
                log!("本机屏幕方向已还原至 {}°", applied.prev_orientation);
            }
            self.display_changed();
        }
        let local_id = self.hub.cfg().node_id;
        self.hub.set_status(|s| {
            if s.pending_rotation.as_ref().is_some_and(|p| p.node_id.is_empty() || p.node_id == local_id) {
                s.pending_rotation = None;
            }
        });
    }

    fn drain_calib_events(&mut self) {
        for ev in crate::calibrate::take_events() {
            match ev {
                crate::calibrate::CalibEvent::Sync { target_id, msg } => {
                    self.hub.send_to(target_id, msg);
                }
                crate::calibrate::CalibEvent::Cancel { target_id, session_id } => {
                    self.hub.send_to(
                        target_id,
                        Msg::Calibrate {
                            session_id,
                            action: "cancel".into(),
                            axis: String::new(),
                            dual: false,
                            side: String::new(),
                            peer_a: 0,
                            peer_b: 0,
                            peer_touched: false,
                            active_line: 0,
                        },
                    );
                }
                crate::calibrate::CalibEvent::Apply { target_id, result, session_id } => {
                    log!(
                        "跨屏校准完成：对端 {target_id} → pos=({}, {}), scale={:.2}, side={:?}, offset={}",
                        result.peer_pos.x,
                        result.peer_pos.y,
                        result.peer_pos.scale,
                        result.layout.side,
                        result.offset
                    );
                    self.hub.send_to(
                        target_id.clone(),
                        Msg::Calibrate {
                            session_id,
                            action: "apply".into(),
                            axis: String::new(),
                            dual: false,
                            side: String::new(),
                            peer_a: 0,
                            peer_b: 0,
                            peer_touched: false,
                            active_line: 0,
                        },
                    );
                    let rev;
                    let nodes_saved;
                    let layout_saved = result.layout;
                    {
                        let mut g = self.hub.cfg.write().unwrap();
                        rev = config::next_rev(g.canvas.rev.max(g.layout.rev));
                        let my_nid = g.node_id.clone();
                        if !my_nid.is_empty() && !g.canvas.nodes.contains_key(&my_nid) {
                            g.canvas.nodes.insert(my_nid, NodePos::default());
                        }
                        g.canvas.nodes.insert(target_id.clone(), result.peer_pos);
                        g.canvas.rev = rev;
                        g.layout.layout = layout_saved;
                        g.layout.rev = rev;
                        nodes_saved = g.canvas.nodes.clone();
                    }
                    let c = self.hub.cfg();
                    self.persist_cfg(&c, "保存跨屏校准结果失败", move |d| {
                        d.canvas.rev = rev;
                        d.canvas.nodes = nodes_saved;
                        d.layout.layout = layout_saved;
                        d.layout.rev = rev;
                    });
                    self.hub.to_input(ToInput::Config(Box::new(c.clone())));
                    self.hub.broadcast(crate::net::canvas_msg(&c));
                    self.push_ipc_snapshot();
                }
                crate::calibrate::CalibEvent::ApplyLocalMonitors { updates } => {
                    if let Err(e) = sys::set_monitors_positions(&updates) {
                        log!("写入本机多屏校准排布失败：{e}");
                    } else {
                        log!("本机多屏相对位置校准已写入系统并持久化");
                        self.display_changed();
                    }
                }
            }
        }
    }

    fn display_changed(&mut self) {
        let c = self.hub.cfg();
        let (d, dpis, orients, hid_mons, hid_dpis, hid_orients) = sys::active_monitors_full(&c.hidden_monitors);
        if d.is_empty()
            || (d == self.desk
                && dpis == self.dpis
                && orients == self.orientations
                && hid_mons == self.hidden_monitors
                && hid_dpis == self.hidden_dpis
                && hid_orients == self.hidden_orientations)
        {
            return;
        }
        if d != self.desk {
            log!("显示器变化：{:?}（朝向 {orients:?}，已屏蔽 {} 块）", d.monitors, hid_mons.len());
            self.desk = d.clone();
            self.hub.to_input(ToInput::LocalDesk(d.clone()));
        } else {
            log!("显示器缩放或朝向变化：dpi={dpis:?}, orient={orients:?}");
        }
        self.dpis = dpis.clone();
        self.orientations = orients.clone();
        self.hidden_monitors = hid_mons.clone();
        self.hidden_dpis = hid_dpis.clone();
        self.hidden_orientations = hid_orients.clone();
        self.hub.send(hello(&c, d, dpis, orients, hid_mons, hid_dpis, hid_orients));
        self.push_ipc_snapshot();
    }

    fn check_config(&mut self) {
        let m = cfg_mtime(&self.hub.cfg_path);
        if !cfg_due(self.cfg_mtime, &mut self.cfg_seen, m) {
            return;
        }
        let Some(c) = Config::load() else {
            // 不记修改时间：下一秒再试（同一个版本只报一次）
            if self.cfg_bad != m {
                self.cfg_bad = m;
                log!("config.toml 读取/解析失败，稍后重试");
            }
            return;
        };
        self.cfg_mtime = m;
        self.cfg_seen = None;
        self.cfg_bad = None;
        log!("配置文件已变化，重新加载");
        let old = self.hub.cfg();
        let mut c = c;
        if c.audio.claim_hand_edit() {
            // 手改的声音模式：rev 变新，才能同步给对方（对方的 rev 不比它新）
            let a = c.audio.clone();
            self.persist_cfg(&c, "保存配置失败", |d| {
                if d.audio.mode == a.mode {
                    d.audio.rev = d.audio.rev.max(a.rev);
                    d.audio.rev_mode = a.rev_mode;
                }
            });
        }
        if c.share.rev == old.share.rev && (c.share.mouse, c.share.keyboard) != (old.share.mouse, old.share.keyboard) {
            // 手改的鼠标/键盘开关：rev 变新才能同步给对方
            c.share.rev = config::next_rev(c.share.rev);
            let s = c.share.clone();
            self.persist_cfg(&c, "保存配置失败", |d| {
                if (d.share.mouse, d.share.keyboard) == (s.mouse, s.keyboard) {
                    d.share.rev = d.share.rev.max(s.rev);
                }
            });
        }
        merge_reloaded_cfg(&old, &mut c);
        if let Ok(mut g) = self.hub.cfg.write() {
            *g = c.clone();
        }
        self.hub.to_input(ToInput::Config(Box::new(c.clone())));
        if c.share.rev > old.share.rev {
            self.hub.send(crate::net::share_msg(&c));
        }
        // 只在 rev 严格推进时广播：采用对方排布或内存保底合并后不回发、绝不广播退步版本
        if c.canvas.rev > old.canvas.rev {
            self.hub.broadcast(crate::net::canvas_msg(&c));
        } else if c.layout.rev > old.layout.rev {
            let l = c.layout.layout;
            self.hub.send(Msg::Layout { side: l.side, offset: l.offset, scale: l.scale, rev: c.layout.rev });
        }
        if c.audio.rev > old.audio.rev {
            let st = self.hub.status();
            let pid = self.primary_peer_id(&c, &st);
            let target = c.audio.effective_target(&c.node_id, pid.as_deref());
            self.hub.broadcast(Msg::AudioRoute { target, rev: c.audio.rev });
        }
        if c.peers != old.peers || c.peer != old.peer {
            self.hub.to_net(Out::WakeDialer);
        }
        if c.hidden_monitors != old.hidden_monitors {
            let (d, dpis, orients, hid_mons, hid_dpis, hid_orients) = sys::active_monitors_full(&c.hidden_monitors);
            if !d.is_empty() {
                self.desk = d.clone();
                self.dpis = dpis.clone();
                self.orientations = orients.clone();
                self.hidden_monitors = hid_mons.clone();
                self.hidden_dpis = hid_dpis.clone();
                self.hidden_orientations = hid_orients.clone();
                self.hub.to_input(ToInput::LocalDesk(d.clone()));
                self.hub.send(hello(&c, d, dpis, orients, hid_mons, hid_dpis, hid_orients));
            }
        } else if c.name != old.name || c.port != old.port || c.num != old.num {
            self.hub.send(hello(
                &c,
                self.desk.clone(),
                self.dpis.clone(),
                self.orientations.clone(),
                self.hidden_monitors.clone(),
                self.hidden_dpis.clone(),
                self.hidden_orientations.clone(),
            ));
        }
        if c.input.kbd_follow != old.input.kbd_follow {
            self.items.follow.set_checked(c.input.kbd_follow);
        }
        if c.autostart != old.autostart {
            sys::autostart_set(c.autostart);
            self.items.autostart.set_checked(sys::autostart_get().is_some());
        }
        self.push_ipc_snapshot();
    }
}

fn hello(
    c: &Config,
    d: Desk,
    dpis: Vec<u32>,
    orientations: Vec<u16>,
    hidden_monitors: Vec<crate::geom::Rect>,
    hidden_dpis: Vec<u32>,
    hidden_orientations: Vec<u16>,
) -> Msg {
    Msg::Hello {
        ver: PROTO_VERSION,
        name: c.name.clone(),
        monitors: d.monitors,
        udp_port: c.port,
        id: crate::proto::instance_id(),
        dpis,
        caps: crate::proto::CAPS,
        num: c.num,
        app: crate::update::VERSION.into(),
        node_id: c.node_id.clone(),
        listen_port: c.port,
        lan_ips: crate::net::local_lan_ips(),
        hidden_monitors,
        hidden_dpis,
        orientations,
        hidden_orientations,
    }
}

/// status.json 的内容（t = 写入时间）。
fn status_file(st: &Status, t: u64) -> StatusFile {
    StatusFile {
        pid: std::process::id(),
        connected: st.connected,
        peer_name: st.peer_name.clone(),
        peer_addr: st.peer_addr.clone(),
        paused: st.paused,
        t,
        app: crate::update::VERSION.into(),
        peer_app: st.peer_app.clone(),
        peer_upd: st.any_peer_cap(crate::proto::CAP_UPDATE),
        ..crate::update::status_fields()
    }
}

/// 正常退出时（主线程）：status.json 写成没连着。
pub fn save_exit_status(hub: &Hub) {
    let st = Status { connected: false, ..hub.status() };
    if let Err(e) = config::save_status(&status_file(&st, config::now_ms())) {
        log!("写 status.json 失败：{e}");
    }
}

// ---------- 睡眠 / 注销 ----------

fn go_home(why: &str) {
    HUB.with(|h| {
        if let Some(hub) = h.get() {
            log!("{why}：回到本机");
            hub.to_input(ToInput::GoHome { node_id: None });
        }
    });
}

/// 会话真的要结束（注销/关机/安装程序要求退出）：窗口过程一返回系统就可能结束进程，
/// 所以在这里发 Quit 让主线程走正常退出（release_all、恢复光标、写完日志、结束进程），并等它。
fn end_session() {
    let Some(hub) = HUB.with(|h| h.get().cloned()) else { return };
    log!("系统注销/关机：退出");
    // 先移除托盘图标（借不到状态就算了）
    let _ = with_state(|s| s.tray = None);
    hub.to_input(ToInput::GoHome { node_id: None });
    hub.to_input(ToInput::Quit);
    let end = Instant::now() + END_WAIT;
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    // 主线程没走完：至少恢复光标、写完日志
    cursor::show();
    log::flush(300);
}

// ---------- 窗口与消息循环 ----------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            // 自己写入引起的通知：忽略
            if LAST_WRITE.with(|w| w.get()) != Some(clip::seq()) {
                CLIP_TIMER_ARMED.with(|a| a.set(true));
                unsafe {
                    SetTimer(Some(hwnd), TIMER_CLIP, CLIP_DEBOUNCE_MS, None);
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            unsafe {
                SetTimer(Some(hwnd), TIMER_DISPLAY, 500, None);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_SETTINGCHANGE => {
            if wp.0 == SPI_SETWORKAREA.0 as usize {
                unsafe {
                    SetTimer(Some(hwnd), TIMER_DISPLAY, 500, None);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_POWERBROADCAST => {
            if wp.0 == PBT_APMSUSPEND {
                go_home("系统即将睡眠");
            }
            LRESULT(1)
        }
        WM_QUERYENDSESSION => {
            go_home("系统即将注销/关机");
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wp.0 != 0 {
                end_session();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            // 借不到状态（重入）时不处理：一次性定时器没被 Kill，下个周期再来
            let _ = with_state(|s| s.on_timer(wp.0));
            LRESULT(0)
        }
        WM_APP_WAKE => {
            // 借不到状态（重入）时消息留在 channel 里，下次叫醒或 TIMER_CONFIG 再处理
            let _ = with_state(|s| s.pump());
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn create_window() -> Option<HWND> {
    unsafe {
        let hinst = match GetModuleHandleW(None) {
            Ok(h) => HINSTANCE(h.0),
            Err(e) => {
                log!("GetModuleHandleW 失败：{e}");
                return None;
            }
        };
        let class = w!("kmlink-desktop");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class, ..Default::default() };
        if RegisterClassW(&wc) == 0 {
            log!("RegisterClassW 失败");
            return None;
        }
        match CreateWindowExW(WS_EX_TOOLWINDOW, class, w!("kmlink"), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst), None) {
            Ok(h) => Some(h),
            Err(e) => {
                log!("创建隐藏窗口失败：{e}");
                None
            }
        }
    }
}

fn build_tray(items: &Items, st: &Status) -> Option<TrayIcon> {
    let menu = Menu::new();
    let sep1 = PredefinedMenuItem::separator();
    let sep2 = PredefinedMenuItem::separator();
    if let Err(e) = menu.append_items(&[
        &items.status,
        &sep1,
        &items.settings,
        &items.pause,
        &items.follow,
        &items.audio,
        &items.autostart,
        &items.folder,
        &sep2,
        &items.quit,
    ]) {
        log!("托盘菜单创建失败：{e}");
    }
    // 原生菜单不再挂到图标上（右键图标弹自绘的托盘面板，panel.rs）；菜单项仍留作状态记录
    let _ = menu;
    let mut b = TrayIconBuilder::new().with_tooltip(tip_text(st));
    match Icon::from_rgba(icon_rgba(st.connected), ICON_SIZE, ICON_SIZE) {
        Ok(i) => b = b.with_icon(i),
        Err(e) => log!("生成托盘图标失败：{e}"),
    }
    match b.build() {
        Ok(t) => Some(t),
        Err(e) => {
            log!("托盘图标创建失败：{e}");
            None
        }
    }
}

fn run(hub: Arc<Hub>, rx: Receiver<ToDesktop>, show_settings: bool) {
    let Some(hwnd) = create_window() else {
        // 没有窗口也要能响应 Quit 等，最低限度：只 drain channel
        log!("desktop：没有窗口，剪贴板/托盘不可用");
        for m in rx.iter() {
            match m {
                ToDesktop::HideCursor => cursor::hide(),
                ToDesktop::ShowCursor => cursor::show(),
                ToDesktop::Quit => break,
                _ => {}
            }
        }
        return;
    };
    let tid = unsafe { GetCurrentThreadId() };
    HUB.with(|h| {
        let _ = h.set(hub.clone());
    });

    unsafe {
        if let Err(e) = AddClipboardFormatListener(hwnd) {
            log!("AddClipboardFormatListener 失败：{e}");
        }
    }

    // 菜单事件 → 本线程（投给隐藏窗口，模态循环里也不丢）
    let (mtx, mrx) = unbounded::<MenuId>();
    let hv = hwnd.0 as isize;
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
        let _ = mtx.send(e.id);
        unsafe {
            let _ = PostMessageW(Some(HWND(hv as *mut core::ffi::c_void)), WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    })));
    // 托盘图标左键抬起 → 设置窗口；右键抬起 → 托盘面板（panel.rs）；别的鼠标事件丢掉（免得堆在内部无界队列里）
    let (ttx, trx) = unbounded::<(RECT, bool)>();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click { rect, button_state: tray_icon::MouseButtonState::Up, button, .. } = e
            && matches!(button, tray_icon::MouseButton::Left | tray_icon::MouseButton::Right)
        {
            let (x, y) = (rect.position.x.round() as i32, rect.position.y.round() as i32);
            let r = RECT { left: x, top: y, right: x + rect.size.width as i32, bottom: y + rect.size.height as i32 };
            let _ = ttx.send((r, button == tray_icon::MouseButton::Left));
            unsafe {
                let _ = PostMessageW(Some(HWND(hv as *mut core::ffi::c_void)), WM_APP_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }));
    crate::panel::set_wake(hv);

    let cfg = hub.cfg();
    let autostart_on = autostart_sync(cfg.autostart);
    let st = hub.status();
    let slot = config::audio_mode_slot(cfg.audio.mode, cfg.me_one());
    let mut k = 0;
    let audio_items = audio_labels(&cfg, &st.peer_name).map(|t| {
        k += 1;
        CheckMenuItem::new(t, true, k - 1 == slot, None)
    });
    let audio = Submenu::new("声音", true);
    for it in &audio_items {
        if let Err(e) = audio.append(it) {
            log!("托盘菜单创建失败：{e}");
        }
    }
    let items = Items {
        status: MenuItem::new(status_line(&st), false, None),
        settings: MenuItem::new("屏幕排布与连接设置…", true, None),
        pause: CheckMenuItem::new("暂停共享", true, st.paused, None),
        follow: CheckMenuItem::new("键盘跟随", true, cfg.input.kbd_follow, None),
        audio,
        audio_items,
        autostart: CheckMenuItem::new("开机自启", true, autostart_on, None),
        folder: MenuItem::new("打开配置文件夹", true, None),
        quit: MenuItem::new("退出", true, None),
    };
    let tray = build_tray(&items, &st);

    let (desk, dpis, orientations, hidden_monitors, hidden_dpis, hidden_orientations) =
        sys::active_monitors_full(&cfg.hidden_monitors);
    let state = State {
        hub: hub.clone(),
        hwnd,
        rx,
        mrx,
        trx,
        quitting: false,
        tray,
        items,
        audio_shown: None,
        last_seq: Some(clip::seq()), // 启动前已有的剪贴板内容不发
        retry: None,
        pending: None,
        skip_log: None,
        cfg_mtime: cfg_mtime(&hub.cfg_path),
        cfg_seen: None,
        cfg_bad: None,
        desk,
        dpis,
        orientations,
        hidden_monitors,
        hidden_dpis,
        hidden_orientations,
        local_pending_rot: None,
        calib_seq: 0,
        status_file: None,
        status_failed: false,
        shown: Some((st.connected, tip_text(&st))),
        connected: st.connected,
        upd_prev: crate::update::state(),
        upd_tip_seen: None,
        upd_pending: None,
        upd_done_at: matches!(crate::update::state(), crate::update::State::Updated(_)).then(|| Instant::now() + Duration::from_secs(2)),
        local_ips: crate::ipc::lan_ips(),
        ips_at: Instant::now(),
    };
    let init_snap = crate::ipc::build_snapshot(&cfg, &st, state.local_ips.clone());
    STATE.with(|s| *s.borrow_mut() = Some(state));

    unsafe {
        SetTimer(Some(hwnd), TIMER_CONFIG, 1000, None);
    }
    hub.set_desktop_tid(tid);
    hub.set_desktop_hwnd(hwnd.0 as isize);
    crate::ipc::start(hub.clone(), init_snap);
    // 登记前可能已有 Status 等消息：先刷新一次（也写启动时的 status.json）
    let _ = with_state(|s| s.refresh_tray());

    if show_settings {
        open_settings();
    }

    let mut msg = MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 == 0 || r.0 == -1 {
            break;
        }
        if msg.hwnd.is_invalid() && msg.message == WM_APP_WAKE {
            // 线程消息（窗口登记前的叫醒）；退出由 pump 里的 PostQuitMessage 结束循环
            let _ = with_state(|s| s.pump());
            continue;
        }
        unsafe {
            DispatchMessageW(&msg);
        }
        let _ = with_state(|s| s.drain_calib_events());
    }

    // 清理：关闭校准层、还原未确认旋转、之后的叫醒改回线程消息
    crate::calibrate::close();
    let _ = with_state(|s| s.confirm_local_monitor_orientation(false));
    hub.set_desktop_hwnd(0);
    MenuEvent::set_event_handler(None);
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
        let _ = KillTimer(Some(hwnd), TIMER_CONFIG);
        let _ = KillTimer(Some(hwnd), TIMER_CLIP);
        let _ = KillTimer(Some(hwnd), TIMER_DISPLAY);
        let _ = KillTimer(Some(hwnd), TIMER_WRITE);
        let _ = KillTimer(Some(hwnd), TIMER_ORIENT_REVERT);
        let _ = KillTimer(Some(hwnd), TIMER_REMOTE_ROT_EXPIRE);
    }
    let state = STATE.with(|s| s.borrow_mut().take());
    drop(state); // 托盘图标随之移除
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    log!("desktop 线程结束");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::tests::make_dib;

    #[test]
    fn status_file_fields() {
        let st = Status { connected: true, peer_name: "客厅".into(), peer_addr: "10.0.0.2:47900".into(), paused: true, driving: true, ..Default::default() };
        let f = status_file(&st, 9);
        assert_eq!((f.pid, f.connected, f.paused, f.t), (std::process::id(), true, true, 9));
        assert_eq!((f.peer_name.as_str(), f.peer_addr.as_str()), ("客厅", "10.0.0.2:47900"));
        // 只是驱动状态变了：内容不变，不重写
        assert_eq!(status_file(&Status { driving: false, ..st.clone() }, 0), status_file(&st, 0));
    }

    #[test]
    fn aborted_send_is_not_synced() {
        // 同一张图连着两次通知：第一次开始发、被第二次顶掉（没送到）→ 撤销 → 第二次照常发
        let mut s = ClipSync::new();
        let g1 = s.local();
        assert!(s.offer(g1, 7));
        let g2 = s.local();
        assert!(!s.current(g1));
        s.unoffer(7);
        assert!(s.offer(g2, 7));
        // 已经换成别的内容时撤销旧摘要不影响
        let g3 = s.local();
        assert!(s.offer(g3, 8));
        s.unoffer(7);
        assert_eq!(s.synced, Some(8));
    }

    #[test]
    fn echo_by_content() {
        let mut s = ClipSync::new();
        let (a, b, c) = (hash_text("a"), hash_text("b"), hash_text("c"));
        // 本机复制 a：发出
        let g = s.local();
        assert!(s.offer(g, a));
        // 本机有程序把 a 再写一遍（任意次、任意时间）：不发
        for _ in 0..5 {
            let g = s.local();
            assert!(!s.offer(g, a));
        }
        // 收到对方 b 并写入；对方或本机程序把 b 再写回来：不回发
        let v = s.incoming();
        s.written(v, b);
        for _ in 0..5 {
            let g = s.local();
            assert!(!s.offer(g, b));
        }
        // 用户再复制 a：和已同步的不同，发出
        let g = s.local();
        assert!(s.offer(g, a));
        // 本机出现敏感内容等不同步的东西：清掉；之后再复制 a 也要发
        s.local();
        s.forget();
        let g = s.local();
        assert!(s.offer(g, a));
        // 对方内容没写入（暂停、太大）：两边不一致，再复制 a 照发
        s.incoming();
        s.forget();
        let g = s.local();
        assert!(s.offer(g, a));
        // 过时的代次（压缩期间又有新内容）不发
        let g1 = s.local();
        let g2 = s.local();
        assert!(!s.offer(g1, c));
        assert!(s.offer(g2, c));
        assert!(!s.current(g1));
    }

    #[test]
    fn local_recopy_allowed_after_dedup_window_while_remote_echo_blocked() {
        let mut s = ClipSync::new();
        let t0 = Instant::now();
        let (a, b) = (hash_text("a"), hash_text("b"));
        // 本机复制 a：在 800ms 去重窗内重复通知（如 OleFlushClipboard）不重发
        let g1 = s.local();
        assert!(s.offer_at(g1, a, t0));
        let g2 = s.local();
        assert!(!s.offer_at(g2, a, t0 + Duration::from_millis(200)));
        // 超过 800ms 后用户再次主动复制 a：必须允许重发
        let g3 = s.local();
        assert!(s.offer_at(g3, a, t0 + LOCAL_DEDUP_WINDOW + Duration::from_millis(1)));

        // 对端写入的 b：无论过多久本地重复通知都视为回声，不回发
        let v = s.incoming();
        s.written(v, b);
        let g4 = s.local();
        assert!(!s.offer_at(g4, b, t0 + Duration::from_secs(60)));
    }

    #[test]
    fn echo_pending_image_digest() {
        let mut s = ClipSync::new();
        let (img, t) = (hash_image(8, &[1, 2, 3]), hash_text("t"));
        // 对方图片写入后记下（net 收的时候算好的）摘要；本机程序把同一图片再写一遍（代次变了）：回声，不发
        let v = s.incoming();
        let g = s.local();
        s.written(v, img);
        assert!(!s.offer(g, img));
        // 收到对方内容到写入（剪贴板被占要重试）之间本机已复制了新文字：迟到的写入不能覆盖
        let v = s.incoming();
        let g = s.local();
        assert!(s.offer(g, t));
        s.written(v, img);
        let g = s.local();
        assert!(!s.offer(g, t)); // synced 仍是 t
        // 收到对方内容：本机压缩中的旧内容作废
        let g = s.local();
        s.incoming();
        assert!(!s.current(g));
    }

    #[test]
    fn simultaneous_race_window() {
        let mut s = ClipSync::new();
        let t0 = Instant::now();
        let (a, b) = (hash_text("a"), hash_text("b"));
        assert!(!s.in_race_window(t0));
        let g = s.local();
        assert!(s.offer(g, a));
        // offer 还没提交发送时不算进决胜窗口
        assert!(!s.in_race_window(t0));
        s.mark_sent(a, t0);
        // 窗口内（< 40ms，小于 50ms 防抖）：并发冲突命中
        assert!(s.in_race_window(t0 + Duration::from_millis(10)));
        assert!(s.in_race_window(t0 + Duration::from_millis(39)));
        // 窗口外（>= 40ms，对方正常收到后再编辑的合法新内容）：不拦
        assert!(!s.in_race_window(t0 + RACE_WINDOW));
        // forget / unoffer / written 都会清掉决胜窗口
        s.forget();
        assert!(!s.in_race_window(t0 + Duration::from_millis(5)));
        let g2 = s.local();
        assert!(s.offer(g2, a));
        s.mark_sent(a, t0);
        s.unoffer(a);
        assert!(!s.in_race_window(t0 + Duration::from_millis(5)));
        let g3 = s.local();
        assert!(s.offer(g3, a));
        s.mark_sent(a, t0);
        let v = s.incoming();
        s.written(v, b);
        assert!(!s.in_race_window(t0 + Duration::from_millis(5)));
    }

    #[test]
    fn image_digest_ignores_header_version() {
        let dib = make_dib(40, 2, 2, 32, 0, 0, 0, 16);
        let v5 = make_dib(124, 2, 2, 32, 3, 0, 0, 16);
        assert_eq!(hash_image(clip::CF_DIB, &dib), hash_image(clip::CF_DIBV5, &v5));
        let other = make_dib(40, 2, -2, 32, 0, 0, 0, 16);
        assert_ne!(hash_image(clip::CF_DIB, &dib), hash_image(clip::CF_DIB, &other));
        let mut px = dib.clone();
        px[45] ^= 1;
        assert_ne!(hash_image(clip::CF_DIB, &dib), hash_image(clip::CF_DIB, &px));
        // 文字与图片摘要不同；结构不对的按整段算
        assert_ne!(hash_text("x"), hash_image(8, b"x"));
        assert_ne!(hash_image(8, b"x"), hash_image(17, b"x"));
    }

    fn blob(format: u32, len: usize, text_len: usize) -> clip::Blob {
        clip::Blob { format, mem: clip::Global::alloc(len).unwrap(), hash: 1, text_len }
    }

    fn clip_text(s: &str) -> ToDesktop {
        ToDesktop::ClipText { from_id: "peer-a".into(), from_name: "PeerA".into(), text: s.into() }
    }

    fn clip_data(b: clip::Blob) -> ToDesktop {
        ToDesktop::ClipData { from_id: "peer-a".into(), from_name: "PeerA".into(), blob: b }
    }

    #[test]
    fn forget_after_latest_clip() {
        // 先文字后 ClipForget：写入之后还要清
        let (rest, clip, after) = latest_clip(vec![clip_text("x"), ToDesktop::ClipForget].into_iter());
        assert!(rest.is_empty() && clip.is_some() && after);
        // ClipForget 在前：照常先处理，写入后不清
        let (rest, clip, after) = latest_clip(vec![ToDesktop::ClipForget, clip_text("x")].into_iter());
        assert!(matches!(rest[..], [ToDesktop::ClipForget]) && clip.is_some() && !after);
        // 文字、ClipForget、更新的文字：以最新那条为准，不清
        let (_, clip, after) =
            latest_clip(vec![clip_text("a"), ToDesktop::ClipForget, clip_text("b")].into_iter());
        assert!(matches!(clip, Some(ToDesktop::ClipText { ref text, .. }) if text == "b") && !after);
    }

    #[test]
    fn keeps_only_latest_clip() {
        let msgs = vec![
            clip_text("old"),
            ToDesktop::Status,
            clip_data(blob(8, 1000, 0)),
            ToDesktop::HideCursor,
            clip_text("new"),
            ToDesktop::Quit,
        ];
        let (rest, clip, _) = latest_clip(msgs.into_iter());
        assert!(matches!(clip, Some(ToDesktop::ClipText { ref text, .. }) if text == "new"));
        assert_eq!(rest.len(), 3);
        assert!(matches!(rest[0], ToDesktop::Status));
        assert!(matches!(rest[1], ToDesktop::HideCursor));
        assert!(matches!(rest[2], ToDesktop::Quit));
        // 最新的是图片
        let (rest, clip, _) =
            latest_clip(vec![clip_text("a"), clip_data(blob(17, 10, 0))].into_iter());
        assert!(rest.is_empty());
        assert!(matches!(clip, Some(ToDesktop::ClipData { ref blob, .. }) if blob.format == 17));
        let (rest, clip, _) = latest_clip(vec![ToDesktop::Status].into_iter());
        assert_eq!(rest.len(), 1);
        assert!(clip.is_none());
    }

    #[test]
    fn incoming_rules() {
        let mut c = config::ClipCfg { enabled: true, images: true, max_text_kb: 1, max_image_mb: 1, notify: true, files: true };
        let ok = |m: ToDesktop, c: &config::ClipCfg, paused: bool| accept_incoming(m, c, paused).is_some();
        assert!(ok(clip_text("a"), &c, false));
        assert!(!ok(clip_text(""), &c, false));
        assert!(!ok(clip_text(&"a".repeat(1025)), &c, false));
        assert!(!ok(clip_text("a"), &c, true)); // 暂停
        assert!(ok(clip_data(blob(13, 10, 1024)), &c, false));
        assert!(!ok(clip_data(blob(13, 10, 1025)), &c, false)); // UTF-8 超限
        assert!(!ok(clip_data(blob(13, 10, 0)), &c, false)); // 空文字
        assert!(ok(clip_data(blob(8, 10, 0)), &c, false));
        assert!(ok(clip_data(blob(17, 10, 0)), &c, false));
        assert!(!ok(clip_data(blob(2, 10, 0)), &c, false)); // 不认识的格式
        c.images = false;
        assert!(!ok(clip_data(blob(17, 10, 0)), &c, false));
        assert!(ok(clip_data(blob(13, 10, 5)), &c, false));
        c.enabled = false;
        assert!(!ok(clip_data(blob(13, 10, 5)), &c, false));
        assert!(!ok(clip_text("a"), &c, false));
    }

    #[test]
    fn config_mtime_must_settle() {
        let t = |s: u64| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(s));
        let mut seen = None;
        // 没变
        assert!(!cfg_due(t(1), &mut seen, t(1)));
        // 变了：第一次只记下
        assert!(!cfg_due(t(1), &mut seen, t(2)));
        // 又变了（还在写）：重新等
        assert!(!cfg_due(t(1), &mut seen, t(3)));
        // 连续两次一样：加载
        assert!(cfg_due(t(1), &mut seen, t(3)));
        // 加载失败（调用方不更新 loaded）：下一秒再试
        assert!(cfg_due(t(1), &mut seen, t(3)));
        // 加载成功后与已加载的一样：不动
        assert!(!cfg_due(t(3), &mut seen, t(3)));
        assert_eq!(seen, None);
        // 文件不见了
        assert!(!cfg_due(t(3), &mut seen, None));
    }

    #[test]
    fn self_cfg_write_suppresses_spurious_reload_without_swallowing_external_edits() {
        let t = |s: u64| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(s));
        // 1. 磁盘干净时本线程通过 IPC 写配置：刷新 loaded，后续 check_config 不会冗余重载
        let mut loaded = t(10);
        let mut seen = None;
        ack_self_cfg_write(&mut loaded, &mut seen, t(10), t(11));
        assert_eq!(loaded, t(11));
        assert_eq!(seen, None);
        assert!(!cfg_due(loaded, &mut seen, t(11)));
        assert!(!cfg_due(loaded, &mut seen, t(11)));

        // 2. 写前磁盘已被外部修改（before != loaded）：不吞掉外部变动，check_config 照常重载
        let mut loaded = t(10);
        let mut seen = None;
        ack_self_cfg_write(&mut loaded, &mut seen, t(12), t(13));
        assert_eq!(loaded, t(10));
        assert!(!cfg_due(loaded, &mut seen, t(13)));
        assert!(cfg_due(loaded, &mut seen, t(13)));

        // 3. check_config 已看到一次外部修改（seen.is_some()）时发生自写：同样不吞掉
        let mut loaded = t(10);
        let mut seen = t(12);
        ack_self_cfg_write(&mut loaded, &mut seen, t(10), t(13));
        assert_eq!(loaded, t(10));
        assert!(!cfg_due(loaded, &mut seen, t(13)));
        assert!(cfg_due(loaded, &mut seen, t(13)));

        // 4. 写后读取元数据瞬时失败（after == None）：保留旧 loaded，不置空
        let mut loaded = t(10);
        let mut seen = None;
        ack_self_cfg_write(&mut loaded, &mut seen, t(10), None);
        assert_eq!(loaded, t(10));
        assert_eq!(seen, None);
    }

    #[test]
    fn self_cfg_write_real_atomic_rename_on_disk() {
        let dir = std::env::temp_dir().join(format!("kmlink-cfg-mtime-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_p = dir.join("config.toml");
        let atomic_write = |body: &str| {
            let tmp = dir.join("config.toml.tmp");
            std::fs::write(&tmp, body).unwrap();
            std::fs::rename(&tmp, &cfg_p).unwrap();
        };

        atomic_write("name = \"A\"\n");
        let mut loaded = cfg_mtime(&cfg_p);
        let mut seen = None;
        assert!(loaded.is_some());

        // 模拟真实 IPC 自写（等待跨越 NTFS 文件时间刻度）
        std::thread::sleep(Duration::from_millis(30));
        let before = cfg_mtime(&cfg_p);
        atomic_write("name = \"B\"\n");
        let after = cfg_mtime(&cfg_p);
        ack_self_cfg_write(&mut loaded, &mut seen, before, after);
        assert_eq!(loaded, after);
        assert!(!cfg_due(loaded, &mut seen, cfg_mtime(&cfg_p)));
        assert!(!cfg_due(loaded, &mut seen, cfg_mtime(&cfg_p)));

        // 模拟随后的外部手动编辑：连续两次 poll 后必须触发重载
        std::thread::sleep(Duration::from_millis(30));
        atomic_write("name = \"External\"\n");
        let ext = cfg_mtime(&cfg_p);
        assert_ne!(ext, loaded);
        assert!(!cfg_due(loaded, &mut seen, ext));
        assert!(cfg_due(loaded, &mut seen, ext));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rate_limit() {
        let t0 = Instant::now();
        let mut last = None;
        assert!(every(&mut last, t0, Duration::from_secs(60)));
        assert!(!every(&mut last, t0 + Duration::from_secs(10), Duration::from_secs(60)));
        assert!(every(&mut last, t0 + Duration::from_secs(61), Duration::from_secs(60)));
    }

    /// 起一个压缩线程把 data 流进扇出管道（单订阅者）；返回 (接收端, 线程)。线程结果 = stream_out 是否送完。
    fn produce(
        data: Payload,
        limit: usize,
        live: impl Fn() -> bool + Send + 'static,
    ) -> (hub::StreamRx, std::thread::JoinHandle<bool>) {
        let (tx, rx) = hub::fanout_stream(limit);
        let sub = rx.fanout(1).into_iter().next().unwrap();
        let t = std::thread::spawn(move || {
            let ok = stream_out(&data, &tx, &live);
            if ok {
                tx.finish();
            }
            ok
        });
        (sub, t)
    }

    /// 从管道取完并解压。
    fn consume(rx: &hub::StreamRx, raw_len: usize) -> Vec<u8> {
        let mut out = vec![0u8; raw_len];
        let mut z = proto::Inflater::new();
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < end, "超时");
            assert!(rx.queued() <= STREAM_LIMIT);
            match rx.take() {
                hub::Piece::Data(p) => {
                    assert!(!p.is_empty() && p.len() <= proto::CHUNK);
                    z.feed(&p, &mut out).unwrap();
                }
                hub::Piece::End => break,
                hub::Piece::Gone => panic!("压缩线程放弃了"),
                hub::Piece::Wait => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        assert!(z.done() && z.written() == raw_len);
        out
    }

    #[test]
    fn stream_out_roundtrip() {
        let mut noise = vec![0u8; 3 * 1024 * 1024 + 5];
        getrandom::fill(&mut noise).unwrap();
        let mixed: Vec<u8> = (0..INPUT_BLOCK * 7 / 2).map(|i| ((i / 7) ^ (i >> 12)) as u8).collect();
        for data in [noise, mixed, vec![1u8], vec![0u8; INPUT_BLOCK], Vec::new()] {
            let len = data.len();
            let want = data.clone();
            let (rx, t) = produce(Payload::Image(data), STREAM_LIMIT, || true);
            let got = consume(&rx, len);
            assert!(t.join().unwrap());
            assert!(got == want);
        }
        // 大段文字：边编码 UTF-16 边压缩，结果与整段编码一致（含恰好整块、代理对）
        for t in ["大段文字 😀 abc\n".repeat(30_000), "a".repeat(INPUT_BLOCK / 2), String::new()] {
            let want = clip::utf16le(&t);
            let (rx, th) = produce(Payload::Text(t.clone()), STREAM_LIMIT, || true);
            assert_eq!(Payload::Text(t).raw_len(), want.len());
            let got = consume(&rx, want.len());
            assert!(th.join().unwrap());
            assert!(got == want);
        }
    }

    #[test]
    fn stream_backpressure_and_cancel() {
        let mut noise = vec![0u8; 4 * 1024 * 1024];
        getrandom::fill(&mut noise).unwrap();
        // 没人取：压缩线程填满上限后等着，排队的不超过上限
        let limit = 256 * 1024;
        let (tx, fan_rx) = hub::fanout_stream(limit);
        let rx = fan_rx.fanout(1).into_iter().next().unwrap();
        let data = Payload::Image(noise.clone());
        let t = std::thread::spawn(move || stream_out(&data, &tx, &|| true));
        std::thread::sleep(Duration::from_millis(500));
        assert!(!t.is_finished());
        let queued = rx.queued();
        assert!(queued > limit - proto::CHUNK && queued <= limit, "排队 {queued}");
        // net 不要了（取消 / 断开）：压缩线程立刻放弃，不死等
        let t0 = Instant::now();
        drop(rx);
        assert!(!t.join().unwrap());
        assert!(t0.elapsed() < Duration::from_secs(2));

        // 等待期间内容过时：放弃
        let stale = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = stale.clone();
        let (rx, t) =
            produce(Payload::Image(noise.clone()), limit, move || !s2.load(std::sync::atomic::Ordering::Relaxed));
        std::thread::sleep(Duration::from_millis(300));
        let t0 = Instant::now();
        stale.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!t.join().unwrap());
        assert!(t0.elapsed() < Duration::from_secs(2));
        // 压缩线程放弃：接收端看到 Gone（net 据此告诉对方作废）
        let mut last = rx.take();
        while matches!(last, hub::Piece::Data(_)) {
            last = rx.take();
        }
        assert_eq!(last, hub::Piece::Gone);

        // 一开始就过时：不发任何东西
        let (rx, t) = produce(Payload::Image(noise), limit, || false);
        assert!(!t.join().unwrap());
        assert_eq!(rx.take(), hub::Piece::Gone);
    }

    #[test]
    fn clip_retry() {
        assert_eq!(next_retry(None, 5), Some(1));
        assert_eq!(next_retry(Some((5, 1)), 5), Some(2));
        assert_eq!(next_retry(Some((5, CLIP_RETRIES - 1)), 5), Some(CLIP_RETRIES));
        assert_eq!(next_retry(Some((5, CLIP_RETRIES)), 5), None);
        assert_eq!(next_retry(Some((5, CLIP_RETRIES)), 6), Some(1)); // 新内容重新计数
    }

    #[test]
    fn big_text() {
        assert!(!is_big_text(""));
        assert!(!is_big_text(&"a".repeat(BIG_TEXT / 2)));
        assert!(is_big_text(&"a".repeat(BIG_TEXT / 2 + 1)));
        // 中文：UTF-8 3 字节、UTF-16 2 字节
        assert!(!is_big_text(&"中".repeat(BIG_TEXT / 2)));
        assert!(is_big_text(&"中".repeat(BIG_TEXT / 2 + 1)));
    }

    #[test]
    fn icon_shape() {
        for c in [true, false] {
            let v = icon_rgba(c);
            assert_eq!(v.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
            let px = |x: usize, y: usize| &v[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
            assert_eq!(px(0, 0)[3], 0); // 角落透明
            assert_eq!(px(31, 0)[3], 0);
            assert_eq!(px(0, 31)[3], 0);
            assert_eq!(px(31, 31)[3], 0);
            assert_eq!(px(16, 16)[3], 255); // 键帽中心不透明
            assert_eq!(px(16, 27)[3], 255); // 底部陶釉边不透明
            assert!(Icon::from_rgba(v, ICON_SIZE, ICON_SIZE).is_ok());
        }
        assert_ne!(icon_rgba(true), icon_rgba(false));
    }

    #[test]
    fn tips() {
        let mut s = Status::default();
        assert_eq!(tip_text(&s), "kmlink · 等待连接");
        assert_eq!(status_line(&s), "等待连接");
        s.connected = true;
        s.peer_name = "OFFICE".into();
        assert_eq!(tip_text(&s), "kmlink · 已连接 OFFICE");
        s.paused = true;
        assert_eq!(status_line(&s), "已连接 OFFICE（已暂停）");
        s.peer_name = "x".repeat(200);
        assert!(tip_text(&s).chars().count() < 128);
    }

    #[test]
    fn check_config_reload_preserves_canvas_and_prevents_regression() {
        let mut old = Config {
            node_id: "aaaa1111bbbb2222".into(),
            ..Default::default()
        };
        old.canvas.rev = 200;
        old.canvas.nodes.insert("aaaa1111bbbb2222".into(), NodePos { x: 0, y: 0, scale: 1.0 });
        old.canvas.nodes.insert("cccc3333dddd4444".into(), NodePos { x: 1920, y: 0, scale: 1.0 });

        // 1. 磁盘版本落后且缺 node_id：保留内存高版本画布与 node_id，不回退
        let mut stale = Config::default();
        stale.node_id.clear();
        stale.canvas.rev = 100;
        stale.canvas.nodes.insert("aaaa1111bbbb2222".into(), NodePos { x: 10, y: 20, scale: 1.0 });
        merge_reloaded_cfg(&old, &mut stale);
        assert_eq!(stale.node_id, old.node_id);
        assert_eq!(stale.canvas.rev, 200);
        assert_eq!(stale.canvas.nodes, old.canvas.nodes);

        // 2. 同 rev 重载（如 bind_configured_peer_meta 写盘触发）：补回内存自动落位节点
        let mut same = Config {
            node_id: old.node_id.clone(),
            ..Default::default()
        };
        same.canvas.rev = 200;
        same.canvas.nodes.insert("aaaa1111bbbb2222".into(), NodePos { x: 0, y: 0, scale: 1.0 });
        merge_reloaded_cfg(&old, &mut same);
        assert_eq!(same.canvas.rev, 200);
        assert_eq!(
            same.canvas.nodes.get("cccc3333dddd4444"),
            Some(&NodePos { x: 1920, y: 0, scale: 1.0 })
        );

        // 3. 更高 rev 重载：完整采用磁盘新画布
        let mut newer = Config {
            node_id: old.node_id.clone(),
            ..Default::default()
        };
        newer.canvas.rev = 300;
        newer.canvas.nodes.insert("aaaa1111bbbb2222".into(), NodePos { x: 0, y: 0, scale: 1.0 });
        merge_reloaded_cfg(&old, &mut newer);
        assert_eq!(newer.canvas.rev, 300);
        assert!(!newer.canvas.nodes.contains_key("cccc3333dddd4444"));
    }

    #[test]
    fn set_peer_addr_disconnects_replaced_or_cleared_primary() {
        let mut st = Status::default();
        st.peers.insert(
            "peer-old".into(),
            crate::hub::PeerRuntime {
                id: "peer-old".into(),
                addr: "192.168.1.20:47900".into(),
                connected: true,
                ..Default::default()
            },
        );
        let prev = config::PeerCfg {
            addr: "192.168.1.20".into(),
            node_id: String::new(),
            name: String::new(),
        };
        // 清空主地址：通过规范化地址命中活跃会话 peer-old，要求断开
        let dropped = replaced_primary_peer_ids(Some(&prev), "", &[], &st, 47900);
        assert_eq!(dropped, vec!["peer-old".to_string()]);

        // 替换为不同地址：要求断开 peer-old
        let new_peers = vec![config::PeerCfg { addr: "192.168.1.30".into(), node_id: String::new(), name: String::new() }];
        let dropped = replaced_primary_peer_ids(Some(&prev), "192.168.1.30", &new_peers, &st, 47900);
        assert_eq!(dropped, vec!["peer-old".to_string()]);

        // 同地址带端口等价形式：不断开
        let same_peers = vec![config::PeerCfg { addr: "192.168.1.20:47900".into(), node_id: String::new(), name: String::new() }];
        let dropped = replaced_primary_peer_ids(Some(&prev), "192.168.1.20:47900", &same_peers, &st, 47900);
        assert!(dropped.is_empty());

        // 若旧地址仍在 peers[1] 保留，也不断开
        let kept_peers = vec![
            config::PeerCfg { addr: "192.168.1.30".into(), node_id: String::new(), name: String::new() },
            config::PeerCfg { addr: "192.168.1.20".into(), node_id: "peer-old".into(), name: String::new() },
        ];
        let dropped = replaced_primary_peer_ids(Some(&prev), "192.168.1.30", &kept_peers, &st, 47900);
        assert!(dropped.is_empty());
    }
}

/// 文字上限的说法：整 MB 用 MB，否则 KB。
fn limit_text(kb: u32) -> String {
    if kb >= 1024 && kb % 1024 == 0 { format!("{} MB", kb / 1024) } else { format!("{kb} KB") }
}

fn describe_format(format: u32) -> &'static str {
    if format == clip::CF_UNICODETEXT { "大段文字" } else { "图片" }
}
