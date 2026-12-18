//! 控制端：低级键鼠钩子 + 跨屏状态机。跑在主线程，自己的消息循环（GetMessageW）。
//!
//! 启动：hub.set_input_tid(GetCurrentThreadId())；SetWindowsHookExW(WH_MOUSE_LL / WH_KEYBOARD_LL)；
//! SetThreadPriority(THREAD_PRIORITY_TIME_CRITICAL)；本机显示器 = sys::monitors()；cursor::start_worker()（备份系统光标）。
//! 状态放在 thread_local 的 RefCell 里（钩子回调是 extern "system" fn，没有上下文指针）。
//! 回调里绝不阻塞：不打日志、不做文件/网络 IO、不加锁等待、尽量不分配（动作缓冲区预先分配、复用）。
//! 发消息用 hub.to_net / hub.send（无界 channel）；要拿锁的状态更新和 SendInput 推迟到消息循环。
//! 每个非注入（物理）输入事件把 GetTickCount 写进 LAST_PHYSICAL（`last_physical_input()`，被控端 enter 时读）。
//!
//! 模式：
//!   Home：本机在用。鼠标移动时（没有按着鼠标键、未暂停、未被控、对方已连接、对方显示器已知、
//!         距上次接受对方 Yield 已过 YIELD_COOLDOWN_MS）：
//!         光标钳进桌面（Desk::clamp_from：先钳在当前所在显示器里）；
//!         若 layout.exit_to_peer(本机, 对方, pt) 有入口点：
//!           先看前台是不是管理员窗口（是就提示、不跨），再只查 5 个鼠标键（拖动中不跨），
//!           真要跨屏时才扫一遍全部键（GetAsyncKeyState）。开始驱动：
//!           epoch += 1；虚拟光标 = 入口点；记下“出口点”；记下此刻本机按着的键，这些键的抬起放行给本机、不转发；
//!           hub.send(Msg::Enter{epoch, x, y})；cursor::request_hide(本线程, epoch)；吞掉这次移动。
//!           光标此时还留在出口点（看得见也自然），等光标线程隐藏完发回 WM_APP_HIDDEN(epoch)，
//!           消息循环里才 SetCursorPos(停放点 = 本机 Desk::park_point)——先隐藏再停放，屏幕中间不会闪箭头。
//!           光标线程迟迟没回（PARK_WAIT_MS）就在钩子里直接停放兜底。hub.set_status(driving = true)。
//!   Driving：吞掉所有鼠标/键盘事件（我们自己注入的、带 INJECT_MARK 的除外）。
//!         移动：d = pt - 真实光标位置（GetCursorPos；见文末）；
//!               VirtualCursor::step(d, cfg.input.speed) → Moved(p)：hub.to_net(Out::Move{epoch, seq+=1, x, y})
//!                                                      → Return(p)：回到本机（见下），本机光标放到 p。
//!         按钮：hub.send(Msg::Button{epoch, 虚拟光标位置, ..})；记录对方按着的按钮。
//!         滚轮：WM_MOUSEWHEEL / WM_MOUSEHWHEEL，delta = (mouseData >> 16) as i16。
//!         键盘：热键（cfg.input.hotkey_vk）按下 → 回到本机（落点 = 出口点）。其他键 → Msg::Key{scan = scanCode,
//!               ext = flags & LLKHF_EXTENDED, vk, down}；记录对方按着的键。
//!   回到本机：hub.send(Msg::Leave{epoch})；SetCursorPos(落点)；cursor::request_show()（快速恢复，约 1~2ms）；
//!         此刻转发给对方、还没抬起的键/按钮 → 以后在本机的抬起事件要吞掉（本机没见过它们的按下）；
//!         其中 Alt/Win 若自动重复的按下被放行给本机，它的抬起要防菜单（mask_up）。
//!         hub.set_status(driving = false)。
//!   Home 时热键 → 切换暂停（同托盘“暂停共享”），吞掉。
//!   被控（ToInput::Driven(true)）期间：本机物理输入（不带 INJECT_MARK、不是 LLMHF_INJECTED/LLKHF_INJECTED）→
//!         按键/按钮/滚轮立刻、鼠标累计位移超过 YIELD_MOVE_PX（停顿 YIELD_IDLE_MS 清零）才
//!         hub.send(Msg::Yield{epoch = inject::driven_epoch()})（最多每 YIELD_MS 一次），事件放行。被控时不检测跨屏。
//! ToInput：PeerUp 更新对方桌面；PeerDown / Pause(true) / GoHome 时若在驱动 → 回到本机（落点 = 出口点）；
//!          LocalDesk 更新本机桌面（并让光标备份失效）；Config 更新排布/速度/热键；
//!          Yield(epoch) → 在驱动且 epoch 为 0 或等于当前驱动轮次才回到本机，之后 YIELD_COOLDOWN_MS 内不跨屏
//!          （两边同时有人操作时不来回抢）；Quit → 卸钩子、若在驱动先回到本机，然后退出消息循环返回。
//!
//! 实现补充：
//! - 落点往本机内侧挪 1 像素，免得沿边上下移动时立刻又跨过去。
//! - 被控时又收到对方 Enter（双方同时跨屏）：本机放手，避免互相驱动。
//! - 看门狗发现钩子丢了且正在驱动：先回到本机（光标恢复可见），再重装钩子。
//!
//! 后来补的规则（评审修复）：
//! - 定时器 250ms 一次：查前台是否管理员窗口（UIPI，钩子收不到它的输入）和输入桌面是否 Default
//!   （Ctrl+Alt+Del/UAC/锁屏）。前台是管理员窗口时不跨屏（状态栏提示）；驱动中遇到这两种情况立刻回到本机。
//!   因安全桌面回来的：输入桌面切回 Default 且不在驱动时，再停一次落点并补一次显示光标；桌面切换时清 hotkey_held。
//! - 看门狗：输入桌面不是 Default、或前台是管理员窗口时不查（钩子本来就收不到），并把 LAST_HOOK 刷成现在。
//!   驱动中（已停放）每 250ms 查一次：光标离停放点超过 REPARK_DIST、钩子 HOOK_IDLE_MS 没被调用、
//!   且这之后确有输入（GetLastInputInfo，排除别的程序 SetCursorPos）→ 一次就判定钩子丢了：回到本机并重装。
//!   不在驱动时每秒查一次，连续两次“有输入但钩子 1 秒没动静”才重装。
//! - 驱动中移动量 = pt - 钩子回调时的真实光标位置（GetCursorPos）；光标离停放点超过 50 像素就在钩子里重新停放。
//! - 旧坐标：钩子回调里同步 SetCursorPos 后，排队中的事件坐标是按新位置算的（实测确认），不会有旧坐标；
//!   但停放在钩子回调外做（WM_APP_HIDDEN、显示器变化）时，已算好坐标、正等着回调的事件还是停放前的坐标。
//!   所以只在回调外停放后的 STALE_MS 内、头 STALE_EVENTS 个事件里，丢掉“离停放前位置比离停放点还近”的事件
//!   （按距离比较，快速甩动的真实位移不会被吞）。
//! - 对方还按着鼠标键（拖动中）时不回到本机，虚拟光标贴边停住。
//! - 回到本机或被控结束后，要先看到光标离开过跨屏那条边，才允许再次跨屏（防止来回弹）；
//!   但贴着边继续往外推够 REARM_PUSH_PX、或从回来后第一次移动起过了 REARM_MS，也放行
//!  （刚回来又想马上过去时，不必先往回挪一下）。
//! - 跨屏时就按着的 Alt/Win，若驱动期间转发过东西，它在本机的抬起改为：注入 vk 0xE8 按下抬起 + 该键抬起，
//!   免得本机弹出菜单栏/开始菜单（在消息循环里 SendInput，不在钩子回调里）。
//! - 光标隐藏/恢复走 cursor::request_hide/request_show（专用线程）；状态更新和 SendInput 推迟到消息循环执行。
//!
//! 键盘跟随（cfg.input.kbd_follow；对方 Hello.caps 带 CAP_KBD 才生效）：本机键盘打到“最后真正在用的那只鼠标、
//! 它的光标所在的那台”。
//! - 在本机时本机鼠标真的在用（点击/滚轮，或移动累计 > ACTIVE_MOVE_PX）：发 Active{0}（最多每 ACTIVE_RESEND_MS 一次；
//!   对方键盘已在打进本机时不发）；被管理员窗口/安全桌面挡住时记 act_pend，poll 里 1 秒内补发。
//!   被控时本机鼠标在用（8px）改发 Active{driven_epoch}（对方回家，开了跟随还把键盘转过来）。
//! - 收到 Active：在本机、没被控时记 peer_req，满足条件（开了跟随、没暂停、桌面/前台正常、本机打字和鼠标都空闲
//!   ≥ 300ms、没在冷却、没有按着的键）就进入“只转发键盘”（Kvm.kbd）：epoch += 1，发 KbdEnter；光标留在本机照常用，
//!   本机物理按键吞掉并以这一轮 epoch 发 Key。不满足的暂时条件 PEER_REQ_MS 内由 poll 重试。
//!   驱动中收到当前轮次的 Active：光标回家，开了跟随就直接转成只转发键盘（不单发 Leave，KbdEnter.prev = 驱动轮次，
//!   对方把按着的键接过去）。只转发键盘时跨屏：直接转成驱动（Enter.prev = 键盘轮次）。
//! - 收回：本机鼠标真的在用（还有转发的键按着就等它抬起，最多 KBD_STOP_WAIT_MS）、热键（之后 KBD_COOL_MS 冷却）、
//!   对方 Yield{键盘轮次}（冷却 + 提示“已收回”）、对方鼠标跨过来（Driven(true)）、对方 1.5 秒没帧（PeerStale）、
//!   断线、暂停、跟随被关掉、本机锁屏/管理员窗口、钩子丢失。收回时转发出去没抬起的键本机吞掉抬起，Alt/Win 防菜单。
//! - 被控 + 开了跟随：本机按键不再发 Yield（最后在用的鼠标就在本机屏幕上）；热键暂停时照样请对方放手。
//! - 对方的键盘打到本机（kbd_in，injector 通知）：本机暂停、管理员窗口、对方没帧时请对方收回（YieldKbd）。
//!   采样“本机按着的键”时，GetAsyncKeyState 会把注入的键也算上：这时键盘键再对一下钩子看到的 phys_down。
//! - 只按着修饰键（Ctrl/Shift/Alt/Win，钩子见过它们按下）时对方要键盘：照样交，修饰键一起交过去——本机补
//!   [掩码键, 抬起]、对方补按下，后面的键接着打到对方（先按住 Ctrl+Alt 再碰对方鼠标，Ctrl+Alt+A 整个落在对方）。
//!   单按修饰键不算“打字”（不更新 key_at）。按着别的键、鼠标键仍等松开。
//! - 提示：键盘一换到这台就马上弹“键盘”，不等打字——热键把键盘收回本机时在本机弹；本机鼠标在用而收回时，
//!   对方支持跟随就不在这里弹（收回的只是本机键盘），等对方的键盘真跟过来由 injector 弹，对方没跟过来就不弹；
//!   对方的键盘新打到本机时由 injector 弹（inject.rs）。跨屏也弹：跨过去由对方的 injector 弹，跨回本机（推回边、热键）
//!   在本机弹；被对方请回、出错回来不弹。键盘本来就在那台（只转发键盘 ↔ 驱动互转）不弹。意外收回弹“键盘 已收回”。
//! - LAST_PHYSICAL 只记在本机生效（Pass）的按键：转发给对方的按键不算本机在用。
//!
//! 远程控制保护（兼容 UU 远程 VHF 虚拟 HID、ToDesk / 向日葵 / RustDesk 等 SendInput、Windows RDP）：
//! - 三路识别：1) Windows 远程桌面会话（SM_REMOTESESSION）；2) 低级钩子里别的程序注入的鼠标移动/点击（LLMHF_INJECTED）；
//!   3) 本线程隐藏消息窗口收的 Raw Input（WM_INPUT，只看 hDevice != 0 的硬件/虚拟驱动事件，绝不误伤本程序 SendInput）：
//!      识别虚拟 HID 远控驱动（HID_DEVICE_SYSTEM_VHF、RDP_MOU/KBD 等）和绝对坐标鼠标（MOUSE_MOVE_ABSOLUTE，并按句柄记住该设备）。
//! - 触发后进入远程控制保护（remote_guard）：立刻结束驱动（不把远控光标强拉回边上）、停止只转发键盘、被控时发纯 Yield
//!   （不发 Active，免得抢对方键盘）、收到对方键盘时请对方收回（YieldKbd）、拒绝跨屏且忽略 PeerActive；
//!   同时更新 LAST_REMOTE，被控端（inject）在 REMOTE_BUSY_MS 内拒绝对方接管。
//! - 解除：一旦本机真实物理键鼠（WM_INPUT 物理设备按任意键/鼠标按钮/滚轮，或相对位移累计 > PHYSICAL_CLAIM_PX）活动，立刻解除保护。

use crate::config::Config;
use crate::geom::{CanvasNode, Desk, Layout, NodePos, Point, Side, StepMulti, VirtualCursor};
use crate::hub::{Hub, Out, ToInput, WM_APP_WAKE};
use crate::proto::{Button, INJECT_MARK, Msg};
use crossbeam_channel::Receiver;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

// ───────────────────────── 状态机（纯逻辑，可测试） ─────────────────────────

/// 状态机要求外界做的事（钩子回调在释放状态借用之后执行）。
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// 定向发给指定对端 `node_id`（Enter/Leave/Button/Wheel/Key/KbdEnter/KbdLeave）
    SendTo { target: String, msg: Msg },
    /// hub.to_net(Out::Move)
    Move { target: String, epoch: u32, seq: u32, x: i32, y: i32 },
    /// hub.to_net(Out::WarmPeer)：靠近跨屏边界提前预热对端链路
    WarmPeer { target: String },
    /// SetCursorPos
    SetCursor(Point),
    /// cursor::request_hide(本线程, token)：隐藏完成后消息循环收到 WM_APP_HIDDEN(token) → Kvm::hidden
    HideCursor(u32),
    ShowCursor,
    /// hub.send_to(driven_node_id, Msg::Yield{epoch = inject::driven_epoch()})
    Yield,
    /// hub.send_to(kbd_node_id, Msg::Yield{epoch = inject::kbd_epoch()})：请对方收回打到本机的键盘
    YieldKbd,
    /// hub.broadcast(Msg::Active{epoch: 0})：本机鼠标在本机真的在用（广播给支持 CAP_KBD 的对端）
    Active,
    /// hub.set_status(kbd_out_id)
    KbdOut(Option<String>),
    /// 键盘被意外收回：弹提示（hub.to_desktop(KbdNote(false))）
    KbdLost,
    /// 键盘刚回到本机（本机鼠标在用 / 热键收回 / 跨屏回来）：马上在本机弹“键盘”（hub.to_desktop(KbdNote(true))）
    KbdHere,
    /// hub.set_status(driving_id)
    Driving(Option<String>),
    /// hub.set_status(paused)
    Paused(bool),
    /// 热键在「全部在线对端均已被单机暂停」时按下：一键恢复所有单机暂停对端。
    ClearPeerPauses,
    /// on：status.last_error = msg；off：last_error 仍是 msg 时清掉。
    Error { msg: &'static str, on: bool },
    /// 本机 Alt/Win 抬起前先注入 vk 0xE8 按下抬起，防止弹菜单（scan/ext 是原来那次抬起的）。
    Mask { vk: u16, scan: u16, ext: bool },
}

/// 前台是管理员（更高完整性）窗口时的提示。
pub const FG_BLOCKED_MSG: &str = "前台是管理员窗口，无法切换";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Swallow,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MouseKind {
    Move,
    Button(Button, bool),
    Wheel { delta: i32, horizontal: bool },
}

#[derive(Clone, Copy, Debug)]
pub struct MouseEv {
    pub kind: MouseKind,
    pub pt: Point,
    /// 回调时的真实光标位置（GetCursorPos；只有移动事件有，取不到为 None）
    pub cur: Option<Point>,
    /// 事件时间（毫秒，GetTickCount 同一时基）
    pub time: u32,
    /// 别的程序注入的（不是我们自己的）
    pub injected: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct KeyEv {
    pub vk: u32,
    pub scan: u16,
    pub ext: bool,
    pub down: bool,
    pub time: u32,
    pub injected: bool,
    /// Windows 合成的假修饰键（AltGr 的假 LCtrl 0x21D、Shift+小键盘的假 LShift 0x22A / RShift 0x236）：不转发
    pub fake: bool,
}

/// 查本机某个虚拟键此刻是否按着（GetAsyncKeyState）。只在贴边要跨屏时调用。
pub type KeyProbe = Box<dyn Fn(usize) -> bool>;

const MOUSE_VKS: [usize; 5] = [0x01, 0x02, 0x04, 0x05, 0x06];
const VK_PACKET: u32 = 0xE7;
const VK_CANCEL: u32 = 0x03;
const VK_PAUSE: u32 = 0x13;
const VK_SNAPSHOT: u32 = 0x2C;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
const VK_APPS: u32 = 0x5D;
const VK_SLEEP: u32 = 0x5F;
const VK_MULTIPLY: u32 = 0x6A;
const VK_DIVIDE: u32 = 0x6F;
const VK_NUMLOCK: u32 = 0x90;
const VK_SCROLL: u32 = 0x91;
const VK_LSHIFT: u32 = 0xA0;
const VK_RSHIFT: u32 = 0xA1;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_LMENU: u32 = 0xA4;
const VK_RMENU: u32 = 0xA5;
const VK_BROWSER_BACK: u32 = 0xA6;
const VK_LAUNCH_APP2: u32 = 0xB7;
/// 停放 SetCursorPos 后的旧坐标/分裂坐标过滤窗口（覆盖高回报率鼠标队列）。
const STALE_MS: i32 = 80;
/// 停放/回位点与原位置距离超过此阈值才启用旧坐标保护（避开短距微移误判）。
const WARP_GUARD_DIST: i64 = 100;
/// 回到本机后，若残留事件把光标从落点瞬间扯向旧停放点（屏幕中心），直接吞掉。
/// 要求真实光标 `cur` 已在落点侧且 `ev.pt` 更接近停放点（既拦住慢速残留在中心，也拦住快速甩动下的中心偏移）。
const HOME_STALE_MS: i32 = 80;
/// 重新停放的最小间隔（ClipCursor 挡住时避免每个移动都重复 SetCursorPos）。
const REPARK_COOLDOWN_MS: i32 = 50;
/// 光标离停放点超过这个距离就重新停放（看门狗也用它）。
const REPARK_DIST: i64 = 50;
/// 跨屏后等光标线程隐藏完再停放；等这么久还没回就直接停放。
const PARK_WAIT_MS: i32 = 40;
/// 被控时因远控保护发 Yield 的最小间隔。
const YIELD_MS: i32 = 300;
/// 回到本机后光标一直贴着跨屏那条边：从回来后第一次移动起过了这么久，再往外推就放行。
const REARM_MS: i32 = 300;
/// 回到本机后贴着边往外推的累计像素（原始位移）超过这么多，就放行（手抖一两个像素不会弹回去）。
const REARM_PUSH_PX: i64 = 20;
/// 键盘跟随：本机鼠标（在本机时）累计位移超过这么多像素才算“真的在用”（比 YIELD_MOVE_PX 高：键盘被抢走代价更大）。
const ACTIVE_MOVE_PX: i64 = 24;
/// 鼠标停这么久，“在用”的累计位移清零。
const ACTIVE_IDLE_MS: i32 = 300;
/// 本机鼠标在用时，最多每这么久发一次 Active。
const ACTIVE_RESEND_MS: i32 = 300;
/// 对方鼠标在用的请求暂时不能满足（本机在打字、按着键）：这么久内条件满足就补做。
const PEER_REQ_MS: i32 = 1000;
/// 本机打字（键在本机生效）后这么久内不把键盘交给对方。
const KBD_TYPE_IDLE_MS: i32 = 300;
/// 本机鼠标真的在用之后这么久内不把键盘交给对方（两边同时动时别来回抢）。
const KBD_MOUSE_IDLE_MS: i32 = 300;
/// 收回键盘时还有转发出去没抬起的键：等它抬起，最多等这么久。
const KBD_STOP_WAIT_MS: i32 = 500;
/// 对方拒绝 / 热键收回之后这么久内不再把键盘交给对方。
const KBD_COOL_MS: i32 = 1500;
/// 接受对方 Yield 回到本机后，这么久之内不跨屏。
const YIELD_COOLDOWN_MS: i32 = 1500;
/// 鼠标距离外边缘这么近且正朝外移动时，提前触发对端链路预热（叫醒闲置 Wi-Fi/UDP）。
const PREWARM_PX: i32 = 240;
/// 两次边缘预热的最小间隔（毫秒），避免在边缘附近办公时频繁发包。
const PREWARM_COOLDOWN_MS: i32 = 1500;
/// 软件注入（SendInput）的鼠标累计位移超过这么多像素，视为远控操作（避开 0~1px 防休眠抖动）。
const REMOTE_MOVE_PX: i64 = 4;
/// 软件注入鼠标位移累计的停顿清零窗口。
const REMOTE_IDLE_MS: i32 = 500;
/// 本机物理鼠标累计位移超过这么多像素才解除远程控制保护（避开 1~2px 桌面震动）。
const PHYSICAL_CLAIM_PX: i64 = 12;
/// 本机物理鼠标解除远程保护的位移累计窗口。
const PHYSICAL_CLAIM_IDLE_MS: i32 = 500;
/// 远程控制输入后这么久内，被控端拒绝对方跨屏/键盘接管。
const REMOTE_BUSY_MS: u32 = 1500;
/// 驱动中钩子这么久没被调用（而光标被挪走了、也有输入）：钩子丢了。
const HOOK_IDLE_MS: u32 = 250;
/// 最后一次输入比最后一次钩子回调晚这么多才算“钩子之后还有输入”（容掉 GetTickCount 的粒度）。
const INPUT_AFTER_HOOK_MS: i32 = 50;
/// 本机抬起时要防菜单的键：Alt、LAlt、RAlt、LWin、RWin。
const MASK_VKS: [usize; 5] = [0x12, 0xA4, 0xA5, 0x5B, 0x5C];
/// 修饰键（通用 Shift/Ctrl/Alt + 左右 Shift/Ctrl/Alt/Win）：交出键盘时按着它们可以一起交过去。
const MOD_VKS: [usize; 11] = [0x10, 0x11, 0x12, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0x5B, 0x5C];

/// 跨屏防回弹状态：记录哪条边需要离开/推满才能再次跨屏（从右边回来不挡左边）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Disarm {
    Armed,
    Side(Side),
    /// 被控结束：离开当前所在的任何外边缘即就绪。
    Any,
}

#[derive(Clone, Debug)]
struct PeerState {
    desk: Desk,
    caps: u32,
}

fn dist2(a: Point, b: Point) -> i64 {
    let dx = a.x as i64 - b.x as i64;
    let dy = a.y as i64 - b.y as i64;
    dx * dx + dy * dy
}

/// 两个时间点（GetTickCount）的差，后者在前时为负。
fn since(now: u32, then: u32) -> i32 {
    now.wrapping_sub(then) as i32
}

/// then 在 now 之前 ms 毫秒以内。
fn recent(then: Option<u32>, now: u32, ms: i32) -> bool {
    then.is_some_and(|t| (0..ms).contains(&since(now, t)))
}

fn button_index(b: Button) -> usize {
    match b {
        Button::Left => 0,
        Button::Right => 1,
        Button::Middle => 2,
        Button::X1 => 3,
        Button::X2 => 4,
    }
}

/// 本机键盘打到对方期间（驱动 / 只转发键盘）的按键记录。
#[derive(Clone)]
struct KbdFwd {
    /// 开始时本机按着的键：抬起放行给本机，不转发
    local_held: [bool; 256],
    /// 已转发给对方、还没抬起的键
    remote_keys: [bool; 256],
    /// 这一轮转发过按键/按钮/滚轮（决定本机 Alt/Win 抬起要不要防菜单）
    forwarded: bool,
}

impl KbdFwd {
    fn new(local_held: [bool; 256], forwarded: bool) -> Self {
        Self { local_held, remote_keys: [false; 256], forwarded }
    }

    fn remote_any(&self) -> bool {
        self.remote_keys.iter().any(|b| *b)
    }

    /// 开始时就按着的键：抬起还给本机（Alt/Win 防菜单）、自动重复吞掉。不是这种键返回 None。
    fn held(&mut self, ev: &KeyEv, out: &mut Vec<Action>) -> Option<Verdict> {
        let vk = (ev.vk & 0xFF) as usize;
        let held_vk = if self.local_held[vk] {
            vk
        } else if let Some(s) = sibling_vk(vk, ev.ext).filter(|&s| self.local_held[s]) {
            s
        } else {
            return None;
        };
        if ev.down {
            return Some(Verdict::Swallow);
        }
        self.local_held[held_vk] = false;
        if self.forwarded && MASK_VKS.contains(&held_vk) {
            // 本机只看到 Alt/Win 按下又抬起会弹菜单：改成先注入掩码键再抬起
            out.push(mask(ev));
            return Some(Verdict::Swallow);
        }
        Some(Verdict::Pass)
    }

    /// 转发一个按键（吞掉）。swallow_keys：本机不再需要吞它的抬起。
    fn send(&mut self, target: &str, swallow_keys: &mut [bool; 256], epoch: u32, ev: &KeyEv, out: &mut Vec<Action>) -> Verdict {
        if ev.fake || ev.vk == VK_PACKET {
            return Verdict::Swallow;
        }
        let vk = (ev.vk & 0xFF) as usize;
        self.remote_keys[vk] = ev.down;
        swallow_keys[vk] = false;
        if !ev.down {
            if let Some(s) = sibling_vk(vk, ev.ext) {
                self.remote_keys[s] = false;
                swallow_keys[s] = false;
            }
        }
        self.forwarded = true;
        out.push(Action::SendTo {
            target: target.to_string(),
            msg: Msg::Key { epoch, scan: ev.scan, ext: ev.ext, vk: ev.vk as u16, down: ev.down },
        });
        Verdict::Swallow
    }
}

/// 只转发键盘（键盘跟随）：光标留在本机、照常用，本机物理键盘打到指定目标对端。
struct Kbd {
    target_id: String,
    epoch: u32,
    keys: KbdFwd,
    /// 要收回了，但还有转发出去没抬起的键：等它们抬起（最多 KBD_STOP_WAIT_MS）
    stop_at: Option<u32>,
}

/// 驱动某台对端期间的状态。
struct Drive {
    target_id: String,
    vc: VirtualCursor,
    exit: Point,
    exit_side: Side,
    park: Point,
    /// 已停放（跨屏后等光标隐藏完才停放，之前光标还在出口点）
    parked: bool,
    /// 跨屏 / 最近一次停放的时间
    park_time: u32,
    /// 最近一次停放前光标所在的位置（判断旧坐标）
    before: Point,
    /// 停放刚触发：过滤 pt 与 cur 分属 before/park 两侧的分裂旧事件，首帧真正切到 park 侧后自动解除
    park_guard: bool,
    /// 按键记录（跨屏时本机按着的键、已转发没抬起的键）
    keys: KbdFwd,
    /// 已转发给对方、还没抬起的按钮
    remote_buttons: [bool; 5],
}

/// 刚从驱动回到本机：吞掉队列里残留的停放点（屏幕中心）旧移动事件，防止可见光标瞬间跳回屏幕正中。
#[derive(Clone, Copy, Debug)]
struct HomeGuard {
    park: Point,
    land: Point,
    at: u32,
}

impl Drive {
    /// 停放：无论钩子内外，只要确实做了跨距离 SetCursorPos，就启用分裂旧坐标过滤，
    /// 防止高回报率鼠标在停放切换瞬间把 ±半屏位移当成真实移动。
    fn park_now(&mut self, before: Point, time: u32, _outside: bool, out: &mut Vec<Action>) {
        self.parked = true;
        self.park_time = time;
        self.before = before;
        self.park_guard = dist2(before, self.park) > WARP_GUARD_DIST * WARP_GUARD_DIST;
        out.push(Action::SetCursor(self.park));
    }
}

pub struct Kvm {
    /// 最近一次顶在跨屏边上没过去的原因（"" = 没被拒）；refuse_why 是 try_cross_at 的工作变量。
    pub refused: &'static str,
    refuse_why: &'static str,
    /// 诊断（KMLINK_TRACE=1）：跨屏后前 32 个移动事件 (time, pt.x, pt.y, cur.x, cur.y, parked, vc.x)。
    pub trace: [(u32, i32, i32, i32, i32, i32, i32); 32],
    pub trace_n: usize,
    /// 最近一次回到本机是哪行代码触发的、当时对方光标在哪（定时器里写日志，钩子里不写）。
    pub home_note: Option<(&'static std::panic::Location<'static>, Point)>,
    local_id: String,
    mine: Desk,
    peers: BTreeMap<String, PeerState>,
    canvas: BTreeMap<String, NodePos>,
    layout: Layout,
    speed: f64,
    hotkey: u32,
    paused: bool,
    paused_peers: BTreeSet<String>,
    driven: bool,
    driven_by: Option<String>,
    epoch: u32,
    seq: u32,
    drive: Option<Drive>,
    /// 本机没见过按下的键/按钮：之后的抬起要吞掉
    swallow_keys: [bool; 256],
    swallow_buttons: [bool; 5],
    /// 热键按着（防止自动重复反复切换）
    hotkey_held: bool,
    last_yield: Option<u32>,
    /// 最近一次接受某对端 Yield（回到本机）的 (node_id, 时间)：之后 YIELD_COOLDOWN_MS 内不再跨进该对端
    yielded_at: Option<(String, u32)>,
    probe: KeyProbe,
    /// 跨屏防回弹状态：回到本机只撤防对应边（从右边回来不挡左边）
    disarm: Disarm,
    /// 没就绪时：回来后第一次移动的时间、贴边往外推的累计像素
    disarmed_at: Option<u32>,
    push: i64,
    /// 前台是管理员窗口（定时器刷新的缓存）
    fg_blocked: bool,
    /// 已经提示过 FG_BLOCKED_MSG
    warned: bool,
    /// 驱动结束时仍按着的 Alt/Win：本机抬起时要防菜单
    mask_up: [bool; 256],
    /// 输入桌面是 Default（上次 poll 的结果）
    desk_ok: bool,
    /// 因切到安全桌面回到本机时的落点：切回 Default 后再停一次、补一次显示光标
    desk_restore: Option<Point>,
    // ── 键盘跟随 ──
    /// 本机开关（cfg.input.kbd_follow）：本机键盘跟随最后真正在用的鼠标
    follow: bool,
    /// 鼠标、键盘开关（cfg.share，多机同步）：鼠标关 = 不跨屏；键盘关 = 键盘不打到对方（跨过去时按键留在本机）
    mouse_on: bool,
    kbd_on: bool,
    /// 只转发键盘中
    kbd: Option<Kbd>,
    /// 对方的键盘正打到本机（injector 通知）
    kbd_in: bool,
    kbd_in_id: Option<String>,
    /// 已为这次 kbd_in 请过对方收回（管理员窗口/安全桌面）
    kbd_yielded: bool,
    /// 本机鼠标（在本机时）“在用”的累计位移和最后一次移动的时间
    act_acc: i64,
    act_acc_at: Option<u32>,
    /// 本机鼠标最近一次真的在用 / 最近一次发 Active 的时间
    act_at: Option<u32>,
    act_sent: Option<u32>,
    /// 本机最近一次在本机生效的物理按键
    key_at: Option<u32>,
    /// 某对端鼠标在用、还没满足的请求：(node_id, 收到时间)
    peer_req: Option<(String, u32)>,
    /// 对方拒绝 / 热键收回的时间：之后 KBD_COOL_MS 内不交出键盘
    kbd_cool: Option<u32>,
    /// 本机鼠标真的在用、但当时被管理员窗口/安全桌面挡住没发 Active：条件恢复后（1 秒内）补发
    act_pend: Option<u32>,
    /// 钩子看到的按键状态（我们自己注入的不算）：接收对方键盘时，GetAsyncKeyState 会把注入的键也算成按着
    phys_down: [bool; 256],
    /// 钩子最近一次看到各键的 (scan, ext)：交出键盘时把按着的修饰键原样补给对方
    phys_scan: [(u16, bool); 256],
    // ── 远程控制保护 ──
    /// 当前处于 Windows 远程桌面（RDP）会话
    rdp: bool,
    /// 最近收到远程控制输入（SendInput 移动/点击、虚拟 HID、绝对坐标鼠标）：阻止跨屏与键盘抢占，直到本机物理键鼠活动
    remote_guard: bool,
    /// 已启用 Raw Input 硬件来源区分（启用时只有物理设备的 WM_INPUT 能解除 remote_guard，防虚拟 HID 误解除）
    raw_enabled: bool,
    /// 软件注入（injected）鼠标的累计位移和最后一次时间
    inj_move_acc: i64,
    inj_move_at: Option<u32>,
    /// 本机物理鼠标解除 remote_guard 用的累计位移和最后一次时间
    phys_claim_acc: i64,
    phys_claim_at: Option<u32>,
    /// 本机是否屏蔽了至少一块物理显示器（用于防回弹/拖动时阻止光标漏入虚空屏）
    has_shielded_monitors: bool,
    /// 最近一次触发边缘预热的时间（GetTickCount）
    prewarm_at: Option<u32>,
    /// 状态机最近见到的事件时间戳（供 go_home_on 构造 HomeGuard）
    last_time: u32,
    /// 回到本机后的短暂保护：拦截残留的屏幕中心停放点事件
    home_guard: Option<HomeGuard>,
}

impl Kvm {
    pub fn new(mine: Desk, cfg: &Config, epoch: u32, probe: KeyProbe) -> Self {
        let local_id = if cfg.node_id.trim().is_empty() {
            "local".to_string()
        } else {
            cfg.node_id.trim().to_string()
        };
        let mut k = Kvm {
            local_id,
            mine,
            peers: BTreeMap::new(),
            canvas: BTreeMap::new(),
            layout: Layout::default(),
            speed: 1.0,
            hotkey: 0,
            paused: false,
            paused_peers: BTreeSet::new(),
            driven: false,
            driven_by: None,
            epoch,
            seq: 0,
            drive: None,
            swallow_keys: [false; 256],
            swallow_buttons: [false; 5],
            hotkey_held: false,
            last_yield: None,
            yielded_at: None,
            home_note: None,
            refused: "",
            refuse_why: "",
            trace: [(0, 0, 0, 0, 0, 0, 0); 32],
            trace_n: 0,
            probe,
            disarm: Disarm::Armed,
            disarmed_at: None,
            push: 0,
            fg_blocked: false,
            warned: false,
            mask_up: [false; 256],
            desk_ok: true,
            desk_restore: None,
            follow: false,
            mouse_on: true,
            kbd_on: true,
            kbd: None,
            kbd_in: false,
            kbd_in_id: None,
            kbd_yielded: false,
            act_acc: 0,
            act_acc_at: None,
            act_at: None,
            act_sent: None,
            key_at: None,
            peer_req: None,
            kbd_cool: None,
            act_pend: None,
            phys_down: [false; 256],
            phys_scan: [(0, false); 256],
            rdp: false,
            remote_guard: false,
            raw_enabled: false,
            inj_move_acc: 0,
            inj_move_at: None,
            phys_claim_acc: 0,
            phys_claim_at: None,
            has_shielded_monitors: !cfg.hidden_monitors.is_empty(),
            prewarm_at: None,
            last_time: 0,
            home_guard: None,
        };
        k.apply_config(cfg);
        k
    }

    /// 正处于远程控制（RDP 会话或刚收到远控输入）：不跨屏、不转发键盘、不发 Active。
    pub fn remote_blocked(&self) -> bool {
        self.rdp || self.remote_guard
    }

    pub fn set_raw_enabled(&mut self, on: bool) {
        self.raw_enabled = on;
    }

    /// 定时器刷新 Windows 远程桌面会话状态（SM_REMOTESESSION）。
    pub fn poll_rdp(&mut self, rdp: bool, now: u32, out: &mut Vec<Action>) {
        self.rdp = rdp;
        if rdp {
            self.release_for_remote(now, out);
        }
    }

    /// Raw Input 检测到虚拟 HID / 远控设备或绝对坐标鼠标事件。
    pub fn raw_remote(&mut self, now: u32, out: &mut Vec<Action>) {
        self.enter_remote(now, out);
    }

    /// Raw Input 检测到本机物理键鼠按键/按钮/滚轮：立刻解除远程控制保护。
    pub fn raw_physical_active(&mut self) {
        self.remote_guard = false;
        self.phys_claim_acc = 0;
        self.phys_claim_at = None;
    }

    /// Raw Input 检测到本机物理鼠标相对移动：累计超过 PHYSICAL_CLAIM_PX 解除远程控制保护（避开桌面微震）。
    pub fn raw_physical_move(&mut self, dist: i64, now: u32) {
        if !self.remote_guard || dist <= 0 {
            return;
        }
        if self.phys_claim_at.is_some_and(|t| !(0..=PHYSICAL_CLAIM_IDLE_MS).contains(&since(now, t))) {
            self.phys_claim_acc = 0;
        }
        self.phys_claim_at = Some(now);
        self.phys_claim_acc = self.phys_claim_acc.saturating_add(dist);
        if self.phys_claim_acc > PHYSICAL_CLAIM_PX {
            self.raw_physical_active();
        }
    }

    fn enter_remote(&mut self, now: u32, out: &mut Vec<Action>) {
        self.remote_guard = true;
        self.release_for_remote(now, out);
    }

    /// 进入或维持远程控制保护：释放驱动、只转发键盘、被控状态与对方键盘注入，避免远控被吞或抢对方键盘。
    fn release_for_remote(&mut self, now: u32, out: &mut Vec<Action>) {
        self.phys_claim_acc = 0;
        self.phys_claim_at = None;
        self.peer_req = None;
        self.act_pend = None;
        if self.drive.is_some() {
            self.go_home_remote(out);
        }
        if self.kbd.is_some() {
            self.kbd_stop(true, out);
        }
        if self.driven {
            self.yield_now(now, out);
        }
        if self.kbd_in && !self.kbd_yielded {
            self.kbd_yielded = true;
            out.push(Action::YieldKbd);
        }
    }

    #[cfg(test)]
    pub fn driving(&self) -> bool {
        self.drive.is_some()
    }

    #[cfg(test)]
    pub fn driving_target(&self) -> Option<&str> {
        self.drive.as_ref().map(|d| d.target_id.as_str())
    }

    /// 正在驱动且已停放（驱动中看门狗只在这时查）。
    pub fn parked(&self) -> bool {
        self.drive.as_ref().is_some_and(|d| d.parked)
    }

    fn apply_config(&mut self, cfg: &Config) {
        if !cfg.node_id.trim().is_empty() {
            self.local_id = cfg.node_id.trim().to_string();
        }
        self.layout = cfg.layout.layout;
        self.canvas = cfg.canvas.nodes.clone();
        self.paused_peers = cfg.paused_peers.clone();
        let s = cfg.input.speed;
        self.speed = if s.is_finite() && s > 0.0 { s.min(20.0) } else { 1.0 };
        let hotkey = cfg.input.hotkey_vk & 0xFF;
        if hotkey != self.hotkey {
            self.hotkey = hotkey;
            self.hotkey_held = false;
        }
        self.follow = cfg.input.kbd_follow;
        self.mouse_on = cfg.share.mouse;
        self.kbd_on = cfg.share.keyboard;
        self.has_shielded_monitors = !cfg.hidden_monitors.is_empty();
    }

    /// 键盘跟随最后在用的鼠标：键盘开着，且开了跟随或者鼠标关着（鼠标过不去，键盘只能靠跟随过去）。
    fn follow_on(&self) -> bool {
        self.kbd_on && (self.follow || !self.mouse_on)
    }

    fn any_peer_kbd(&self) -> bool {
        self.peers
            .iter()
            .any(|(id, p)| !self.paused_peers.contains(id) && (p.caps & crate::proto::CAP_KBD != 0))
    }

    fn peer_supports_kbd(&self, id: &str) -> bool {
        !self.paused_peers.contains(id)
            && self.peers.get(id).is_some_and(|p| p.caps & crate::proto::CAP_KBD != 0)
    }

    fn evict_peer_pause(&mut self, node_id: &str, out: &mut Vec<Action>) {
        if self.drive.as_ref().is_some_and(|d| d.target_id == node_id) {
            self.go_home_exit(out);
        }
        if self.kbd.as_ref().is_some_and(|k| k.target_id == node_id) {
            self.kbd_stop(true, out);
        }
        if self.peer_req.as_ref().is_some_and(|(id, _)| id == node_id) {
            self.peer_req = None;
        }
        if self.driven && self.driven_by.as_deref() == Some(node_id) {
            out.push(Action::Yield);
        }
        if self.kbd_in && self.kbd_in_id.as_deref() == Some(node_id) && !self.kbd_yielded {
            self.kbd_yielded = true;
            out.push(Action::YieldKbd);
        }
    }

    #[cfg(test)]
    pub fn kbd_out(&self) -> bool {
        self.kbd.is_some()
    }

    #[cfg(test)]
    pub fn kbd_target(&self) -> Option<&str> {
        self.kbd.as_ref().map(|k| k.target_id.as_str())
    }

    /// 构造本机 + 所有未单机暂停的已连接对端的画布节点列表（兼容旧版 2-PC 未填 `canvas` 的配置）。
    fn canvas_nodes(&self) -> (CanvasNode<'_>, Vec<CanvasNode<'_>>) {
        self.canvas_nodes_filtered(true)
    }

    fn canvas_nodes_filtered(&self, skip_paused: bool) -> (CanvasNode<'_>, Vec<CanvasNode<'_>>) {
        let local_pos = self.canvas.get(&self.local_id).copied().unwrap_or_default();
        let local_node = CanvasNode { id: &self.local_id, desk: &self.mine, pos: local_pos };
        let mut all = Vec::with_capacity(self.peers.len() + 1);
        all.push(local_node);
        let mut fallback_r = local_pos.canvas_rect(&self.mine).2;
        for (id, ps) in &self.peers {
            if ps.desk.is_empty() {
                continue;
            }
            let pos = if let Some(&p) = self.canvas.get(id) {
                p
            } else if self.peers.len() == 1 {
                crate::geom::layout_to_peer_pos(&self.mine, &ps.desk, &self.layout, local_pos)
            } else {
                let p = NodePos { x: fallback_r.round() as i32, y: 0, scale: 1.0 };
                fallback_r = p.canvas_rect(&ps.desk).2;
                p
            };
            if skip_paused && self.paused_peers.contains(id) {
                continue;
            }
            all.push(CanvasNode { id, desk: &ps.desk, pos });
        }
        (local_node, all)
    }

    // ── 被控时请对方放手（仅用于远控保护；本地物理输入不再踢回对方，见 Issue #2） ──

    /// 发纯 Yield（最多每 YIELD_MS 一次）。
    fn yield_now(&mut self, time: u32, out: &mut Vec<Action>) {
        let due = match self.last_yield {
            None => true,
            Some(t) => {
                let dt = since(time, t);
                !(0..YIELD_MS).contains(&dt)
            }
        };
        if due {
            self.last_yield = Some(time);
            out.push(Action::Yield);
        }
    }

    // ── 鼠标 ──

    pub fn mouse(&mut self, ev: MouseEv, out: &mut Vec<Action>) -> Verdict {
        self.last_time = ev.time;
        if ev.injected {
            return self.injected_mouse(ev, out);
        }
        if !self.raw_enabled && self.remote_guard {
            match ev.kind {
                MouseKind::Move => {
                    let c = ev.cur.unwrap_or(ev.pt);
                    let d = (ev.pt.x as i64 - c.x as i64).abs() + (ev.pt.y as i64 - c.y as i64).abs();
                    self.raw_physical_move(d, ev.time);
                }
                _ => self.raw_physical_active(),
            }
        }
        if self.remote_blocked() {
            if self.drive.is_some() {
                self.go_home_remote(out);
            }
            if self.driven {
                self.yield_now(ev.time, out);
            }
            return self.pass_mouse_home(ev, true, out);
        }
        if self.drive.is_some() {
            return self.drive_mouse(ev, out);
        }
        if let Some(g) = self.home_guard {
            if ev.kind == MouseKind::Move {
                let dt = since(ev.time, g.at);
                if !(0..HOME_STALE_MS).contains(&dt) {
                    self.home_guard = None;
                } else {
                    let cur_near_land = ev.cur.is_some_and(|c| dist2(c, g.land) < dist2(c, g.park));
                    let pt_near_park = dist2(ev.pt, g.park) < dist2(ev.pt, g.land);
                    if cur_near_land && pt_near_park {
                        return Verdict::Swallow;
                    }
                    self.home_guard = None;
                }
            } else {
                self.home_guard = None;
            }
        }
        // Issue #2：被控期间（self.driven）本机物理鼠标直接放行，绝不发 Yield/Active 踢回控制端；
        // 且 try_cross 内 self.driven 阻止反向跨屏，避免互踢。
        let v = self.pass_mouse_home(ev, true, out);
        // 键盘跟随：本机鼠标在本机真的在用（这一下跨过去了就不算：键盘随驱动走）
        if !self.driven && self.drive.is_none() {
            self.local_active(&ev, out);
        }
        v
    }

    /// 别的程序通过 SendInput 注入的鼠标事件（ToDesk / 向日葵 / RustDesk / 宏工具等）。
    /// - 移动超过 REMOTE_MOVE_PX（避开 0~1px 防休眠抖动）：进入远程控制保护，退出驱动/键盘转发并放行；
    /// - 在本机时的按钮/滚轮：同样进入远程控制保护（兼容触屏远控直接点按），绝不跨屏、不发 Active；
    /// - 驱动中且尚未进入远程保护时的按钮/滚轮：保留给外设驱动宏（如侧键映射），照常转发。
    fn injected_mouse(&mut self, ev: MouseEv, out: &mut Vec<Action>) -> Verdict {
        match ev.kind {
            MouseKind::Move => {
                let c = ev
                    .cur
                    .or_else(|| self.drive.as_ref().map(|d| if d.parked { d.park } else { d.exit }))
                    .unwrap_or(ev.pt);
                let d = (ev.pt.x as i64 - c.x as i64).abs() + (ev.pt.y as i64 - c.y as i64).abs();
                if self.inj_move_at.is_some_and(|t| !(0..=REMOTE_IDLE_MS).contains(&since(ev.time, t))) {
                    self.inj_move_acc = 0;
                }
                self.inj_move_at = Some(ev.time);
                self.inj_move_acc = self.inj_move_acc.saturating_add(d);
                if self.inj_move_acc > REMOTE_MOVE_PX || self.remote_blocked() {
                    self.enter_remote(ev.time, out);
                }
                Verdict::Pass
            }
            MouseKind::Button(..) | MouseKind::Wheel { .. } => {
                if self.drive.is_some() && !self.remote_blocked() {
                    return self.drive_mouse(ev, out);
                }
                self.enter_remote(ev.time, out);
                self.pass_mouse_home(ev, false, out)
            }
        }
    }

    fn pass_mouse_home(&mut self, ev: MouseEv, allow_cross: bool, out: &mut Vec<Action>) -> Verdict {
        match ev.kind {
            MouseKind::Button(b, down) => {
                let i = button_index(b);
                if self.swallow_buttons[i] {
                    self.swallow_buttons[i] = false;
                    // 按下：本机重新看到了完整的一次按键，放行
                    if down { Verdict::Pass } else { Verdict::Swallow }
                } else {
                    Verdict::Pass
                }
            }
            MouseKind::Wheel { .. } => Verdict::Pass,
            MouseKind::Move => {
                if allow_cross && self.try_cross(ev.pt, ev.cur, ev.time, out) {
                    Verdict::Swallow
                } else {
                    Verdict::Pass
                }
            }
        }
    }

    // ── 键盘跟随 ──

    /// 在本机（没驱动、没被控）时本机物理鼠标事件：真的在用 → 收回打到对方的键盘、告诉对方（Active）。
    fn local_active(&mut self, ev: &MouseEv, out: &mut Vec<Action>) {
        let hit = match ev.kind {
            MouseKind::Move => {
                let c = ev.cur.unwrap_or(ev.pt);
                let d = (ev.pt.x as i64 - c.x as i64).abs() + (ev.pt.y as i64 - c.y as i64).abs();
                if self.act_acc_at.is_some_and(|t| !(0..=ACTIVE_IDLE_MS).contains(&since(ev.time, t))) {
                    self.act_acc = 0;
                }
                self.act_acc_at = Some(ev.time);
                self.act_acc = self.act_acc.saturating_add(d);
                self.act_acc > ACTIVE_MOVE_PX
            }
            // 点击、滚轮：立刻算
            _ => true,
        };
        if !hit {
            self.kbd_stop_due(ev.time, out);
            return;
        }
        self.act_at = Some(ev.time);
        self.peer_req = None;
        if let Some(k) = self.kbd.as_mut() {
            if k.keys.remote_any() {
                // 还有转发出去没抬起的键（组合键打到一半）：等它抬起再收回，别把组合键拆到两台上
                k.stop_at.get_or_insert(ev.time);
                self.kbd_stop_due(ev.time, out);
            } else {
                self.kbd_home_mouse(out);
            }
        }
        self.maybe_active(ev.time, out);
    }

    /// 本机鼠标刚真的在用：条件满足就告诉支持键盘跟随的对端（Active，限频）。只被管理员窗口/安全桌面挡住时记下，poll 里补发。
    fn maybe_active(&mut self, now: u32, out: &mut Vec<Action>) {
        if self.remote_blocked()
            || self.kbd.is_some()
            || self.kbd_in
            || !self.kbd_on
            || !self.any_peer_kbd()
            || self.peers.is_empty()
            || self.paused
        {
            self.act_pend = None;
            return;
        }
        if !self.desk_ok || self.fg_blocked {
            self.act_pend = Some(now);
            return;
        }
        self.act_pend = None;
        if !recent(self.act_sent, now, ACTIVE_RESEND_MS) {
            self.act_sent = Some(now);
            out.push(Action::Active);
        }
    }

    /// 本机此刻按着这个键吗。接收对方键盘时注入的键也会让 GetAsyncKeyState 报“按着”：键盘键再对一下钩子看到的。
    fn local_down(&self, v: usize) -> bool {
        (self.probe)(v) && (MOUSE_VKS.contains(&v) || !self.kbd_in || self.phys_down[v])
    }

    /// 等转发的键抬起的收回超时了：直接收回。
    fn kbd_stop_due(&mut self, now: u32, out: &mut Vec<Action>) {
        if self.kbd.as_ref().is_some_and(|k| k.stop_at.is_some_and(|t| !(0..KBD_STOP_WAIT_MS).contains(&since(now, t)))) {
            self.kbd_home_mouse(out);
            // 是本机鼠标在用才要收回的：收回了，告诉对方（对方的键盘跟过来）
            self.maybe_active(now, out);
        }
    }

    /// 对方鼠标在用的请求：条件满足就开始把本机键盘转发给请求的对端（若当前正转发给另一台 C，则切 C→B）。
    fn kbd_try_start(&mut self, now: u32, out: &mut Vec<Action>) {
        let Some((req_id, t)) = self.peer_req.clone() else {
            return;
        };
        // 冷却期间收到的请求，冷却结束后再留一会儿（定时器 250ms 一次，至少能再试一两回）
        let expired =
            !(0..PEER_REQ_MS).contains(&since(now, t)) && !recent(self.kbd_cool, now, KBD_COOL_MS + PEER_REQ_MS / 2);
        if expired
            || self.remote_blocked()
            || !self.follow_on()
            || !self.peer_supports_kbd(&req_id)
            || self.driven
            || self.drive.is_some()
        {
            self.peer_req = None;
            return;
        }
        if let Some(k) = self.kbd.as_ref() {
            if k.target_id == req_id {
                self.peer_req = None;
                return;
            }
            // 当前正转发给另一台对端 C 且还有按着的键：等键抬起再切到 B
            if k.keys.remote_any() {
                return;
            }
        }
        if self.paused
            || !self.desk_ok
            || self.fg_blocked
            || recent(self.key_at, now, KBD_TYPE_IDLE_MS)
            || recent(self.act_at, now, KBD_MOUSE_IDLE_MS)
            || recent(self.kbd_cool, now, KBD_COOL_MS)
        {
            return;
        }
        // 多机切换 kbd C → B：先释放 C（此时 C 上无按着的转发键）
        if self.kbd.is_some() {
            self.kbd_stop(true, out);
        }
        // 按着键（含鼠标键）时不切换：组合键不拆到两台上。只按着修饰键（左手先按住 Ctrl/Alt 再去碰对方鼠标）
        // 例外：修饰键一起交过去（本机补抬起、对方补按下），后面的键接着打到对方，组合键整个落在对方
        let mut hand = [false; 256];
        for v in 1..256 {
            if !self.local_down(v) {
                continue;
            }
            let sides: &[usize] = match v {
                0x10 => &[0xA0, 0xA1],
                0x11 => &[0xA2, 0xA3],
                0x12 => &[0xA4, 0xA5],
                _ if MOD_VKS.contains(&v) => &[v],
                _ => return,
            };
            if !sides.iter().any(|&s| self.local_down(s) && self.phys_down[s]) {
                return;
            }
            for &s in sides {
                if self.local_down(s) && self.phys_down[s] {
                    hand[s] = true;
                }
            }
        }
        self.peer_req = None;
        let mut keys = KbdFwd::new([false; 256], false);
        let handed: Vec<usize> = (0..256).filter(|&v| hand[v]).collect();
        if !handed.is_empty() {
            keys.forwarded = true;
            for &v in &handed {
                keys.remote_keys[v] = true;
            }
        }
        self.kbd_begin(req_id.clone(), keys, 0, out);
        let epoch = self.epoch;
        for v in handed {
            let (scan, ext) = self.phys_scan[v];
            self.swallow_keys[v] = false;
            self.mask_up[v] = false;
            // 本机：先掩码键再抬起（不弹菜单/开始菜单、不切输入法）；对方：补按下
            out.push(Action::Mask { vk: v as u16, scan, ext });
            out.push(Action::SendTo {
                target: req_id.clone(),
                msg: Msg::Key { epoch, scan, ext, vk: v as u16, down: true },
            });
        }
    }

    /// 开始只转发键盘（新一轮）。
    fn kbd_begin(&mut self, target_id: String, keys: KbdFwd, prev: u32, out: &mut Vec<Action>) {
        self.epoch = self.epoch.wrapping_add(1);
        self.kbd = Some(Kbd { target_id: target_id.clone(), epoch: self.epoch, keys, stop_at: None });
        out.push(Action::SendTo { target: target_id.clone(), msg: Msg::KbdEnter { epoch: self.epoch, prev } });
        out.push(Action::KbdOut(Some(target_id)));
    }

    /// 结束只转发键盘。返回之前是否在转发。
    fn kbd_stop(&mut self, send: bool, out: &mut Vec<Action>) -> bool {
        let Some(k) = self.kbd.take() else {
            return false;
        };
        for (s, r) in self.swallow_keys.iter_mut().zip(k.keys.remote_keys.iter()) {
            *s |= *r;
        }
        if k.keys.forwarded {
            for v in MASK_VKS {
                self.mask_up[v] |= k.keys.local_held[v];
            }
        }
        if send {
            out.push(Action::SendTo { target: k.target_id, msg: Msg::KbdLeave { epoch: k.epoch } });
        }
        out.push(Action::KbdOut(None));
        true
    }

    /// 用户要键盘回到本机（热键）：收回，并马上在本机提示“键盘在这台”。
    fn kbd_home(&mut self, out: &mut Vec<Action>) {
        if self.kbd_stop(true, out) {
            out.push(Action::KbdHere);
        }
    }

    /// 本机鼠标在用而收回。
    fn kbd_home_mouse(&mut self, out: &mut Vec<Action>) {
        let peer_kbd = self.kbd.as_ref().is_some_and(|k| self.peer_supports_kbd(&k.target_id));
        if self.kbd_stop(true, out) && !peer_kbd {
            out.push(Action::KbdHere);
        }
    }

    fn outward_px(side: Side, cur: Point, pt: Point) -> i64 {
        match side {
            Side::Left => cur.x as i64 - pt.x as i64,
            Side::Right => pt.x as i64 - cur.x as i64,
            Side::Top => cur.y as i64 - pt.y as i64,
            Side::Bottom => pt.y as i64 - cur.y as i64,
        }
    }

    fn try_cross(&mut self, pt: Point, cur: Option<Point>, time: u32, out: &mut Vec<Action>) -> bool {
        let c = cur.unwrap_or(pt);
        let p = self.mine.clamp_from(c, pt);
        // 更新撤防状态：离开被撤防的那条边即恢复武装；从右边回来绝不挡左边
        match self.disarm {
            Disarm::Armed => {}
            Disarm::Side(s) => {
                if !self.mine.on_outer_edge(s, p) {
                    self.disarm = Disarm::Armed;
                }
            }
            Disarm::Any => {
                if ![Side::Left, Side::Right, Side::Top, Side::Bottom].iter().any(|&s| self.mine.on_outer_edge(s, p)) {
                    self.disarm = Disarm::Armed;
                }
            }
        }
        // 收集 p 贴着的外边缘，按往外推的位移降序排列
        let mut sides: Vec<(Side, i64)> = [Side::Left, Side::Right, Side::Top, Side::Bottom]
            .into_iter()
            .filter(|&s| self.mine.on_outer_edge(s, p))
            .map(|s| (s, Self::outward_px(s, c, pt).max(0)))
            .collect();
        if sides.is_empty() {
            self.refused = "";
            self.try_prewarm(c, pt, p, time, out);
            return false;
        }
        sides.sort_by(|a, b| b.1.cmp(&a.1));

        self.refuse_why = "";
        let mut clamp_shielded = false;
        for &(side, outward) in &sides {
            if self.try_cross_side(p, side, outward, time, out) {
                self.refused = "";
                return true;
            }
            if self.has_shielded_monitors
                && self.mine.contains(c)
                && !self.mine.contains(pt)
                && matches!(self.refuse_why, "刚回到本机，先离开这条边再过去" | "鼠标键按着（拖动中）")
            {
                clamp_shielded = true;
            }
        }
        self.refused = self.refuse_why;
        if clamp_shielded {
            out.push(Action::SetCursor(p));
            return true;
        }
        false
    }

    /// 光标尚未贴边，但在外边缘 PREWARM_PX 以内且正朝外移动：若该方向有在线对端，提前发一次预热通知。
    fn try_prewarm(&mut self, c: Point, pt: Point, p: Point, time: u32, out: &mut Vec<Action>) {
        if !self.mouse_on
            || self.paused
            || self.driven
            || self.disarm != Disarm::Armed
            || self.remote_blocked()
            || self.peers.is_empty()
            || self.mine.is_empty()
            || recent(self.prewarm_at, time, PREWARM_COOLDOWN_MS)
        {
            return;
        }
        let Some(m) = self.mine.monitors.iter().find(|m| m.contains(p)) else {
            return;
        };
        let mut best: Option<(Side, i64, Point)> = None;
        let checks = [
            (Side::Left, p.x - m.l, Point::new(m.l, p.y), Point::new(m.l.saturating_sub(1), p.y)),
            (Side::Right, m.r.saturating_sub(1) - p.x, Point::new(m.r.saturating_sub(1), p.y), Point::new(m.r, p.y)),
            (Side::Top, p.y - m.t, Point::new(p.x, m.t), Point::new(p.x, m.t.saturating_sub(1))),
            (Side::Bottom, m.b.saturating_sub(1) - p.y, Point::new(p.x, m.b.saturating_sub(1)), Point::new(p.x, m.b)),
        ];
        for (side, dist, edge, beyond) in checks {
            if dist <= 0 || dist > PREWARM_PX {
                continue;
            }
            let outward = Self::outward_px(side, c, pt);
            if outward <= 0 || self.mine.contains(beyond) {
                continue;
            }
            if best.is_none_or(|(_, bo, _)| outward > bo) {
                best = Some((side, outward, edge));
            }
        }
        let Some((side, _, edge)) = best else {
            return;
        };
        let crossing = {
            let (local_node, all_nodes) = self.canvas_nodes();
            crate::geom::find_crossing(&local_node, side, edge, &all_nodes)
        };
        if let Some((target_id, _)) = crossing {
            self.prewarm_at = Some(time);
            out.push(Action::WarmPeer { target: target_id });
        }
    }

    fn try_cross_side(&mut self, p: Point, side: Side, outward: i64, time: u32, out: &mut Vec<Action>) -> bool {
        if self.remote_blocked() {
            self.refuse_why = if self.rdp { "远程桌面会话中" } else { "正在远程控制" };
            return false;
        }
        if self.peers.is_empty() {
            if side == self.layout.side {
                self.refuse_why = "还没连上对方";
            }
            return false;
        }
        if self.mine.is_empty() || self.peers.values().all(|ps| ps.desk.is_empty()) {
            if side == self.layout.side {
                self.refuse_why = "不知道对方的显示器";
            }
            return false;
        }
        let crossing = {
            let (local_node, all_nodes) = self.canvas_nodes();
            crate::geom::find_crossing(&local_node, side, p, &all_nodes)
        };
        let Some((target_id, entry)) = crossing else {
            if !self.paused_peers.is_empty() {
                let (local_node, full_nodes) = self.canvas_nodes_filtered(false);
                if let Some((hit_id, _)) = crate::geom::find_crossing(&local_node, side, p, &full_nodes)
                    && self.paused_peers.contains(&hit_id)
                {
                    self.refuse_why = "该设备已暂停共享";
                }
            }
            return false;
        };
        // 仅当这条边正被撤防时，检查离开 / 推满 / 等待
        if self.disarm == Disarm::Side(side) || self.disarm == Disarm::Any {
            let t0 = *self.disarmed_at.get_or_insert(time);
            self.push = self.push.saturating_add(outward);
            let waited = !(0..REARM_MS).contains(&since(time, t0));
            if !(waited && outward > 0) && self.push < REARM_PUSH_PX {
                self.refuse_why = "刚回到本机，先离开这条边再过去";
                return false;
            }
            self.disarm = Disarm::Armed;
        }
        if !self.mouse_on {
            self.refuse_why = "鼠标共享已关";
            return false;
        }
        if self.paused || self.driven {
            self.refuse_why = if self.paused { "已暂停共享" } else { "本机正被对方控制" };
            return false;
        }
        if let Some((ref yid, t)) = self.yielded_at {
            if (0..YIELD_COOLDOWN_MS).contains(&since(time, t)) {
                if yid == &target_id {
                    self.refuse_why = "对方刚请本机放手，1.5 秒内不过去";
                    return false;
                }
            } else {
                self.yielded_at = None;
            }
        }
        if self.fg_blocked {
            self.refuse_why = "前台是管理员窗口";
            self.warn(out);
            return false;
        }
        if MOUSE_VKS.iter().any(|&v| (self.probe)(v)) {
            self.refuse_why = "鼠标键按着（拖动中）";
            return false;
        }
        // 正在只转发键盘给同一目标：无缝转成驱动；若目标不同则先对旧目标发 KbdLeave
        let (carried, prev) = match self.kbd.take() {
            Some(k) if k.target_id == target_id => {
                out.push(Action::KbdOut(None));
                (Some(k.keys), k.epoch)
            }
            Some(k) => {
                self.kbd = Some(k);
                self.kbd_stop(true, out);
                (None, 0)
            }
            None => (None, 0),
        };
        let mut held = [false; 256];
        for v in 1..256 {
            if !MOUSE_VKS.contains(&v) && !carried.as_ref().is_some_and(|c| c.remote_keys[v]) {
                held[v] = self.local_down(v);
            }
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.seq = 0;
        self.desk_restore = None;
        let park = self.mine.park_point();
        let forwarded =
            MASK_VKS.iter().any(|&v| self.mask_up[v] && held[v]) || carried.as_ref().is_some_and(|c| c.forwarded);
        self.mask_up = [false; 256];
        let mut keys = KbdFwd::new(held, forwarded);
        if let Some(c) = carried {
            keys.remote_keys = c.remote_keys;
        }
        self.drive = Some(Drive {
            target_id: target_id.clone(),
            vc: VirtualCursor::new(entry),
            exit: p,
            exit_side: side,
            park,
            parked: false,
            park_time: time,
            before: p,
            park_guard: false,
            keys,
            remote_buttons: [false; 5],
        });
        self.home_guard = None;
        self.prewarm_at = Some(time);
        out.push(Action::SendTo {
            target: target_id.clone(),
            msg: Msg::Enter { epoch: self.epoch, x: entry.x, y: entry.y, prev },
        });
        out.push(Action::HideCursor(self.epoch));
        self.trace_n = 0;
        out.push(Action::Driving(Some(target_id)));
        true
    }

    /// 光标线程隐藏完成（消息循环里调用；cur = 此刻真实光标位置）：停放到屏幕中间。
    pub fn hidden(&mut self, token: u32, cur: Option<Point>, now: u32, out: &mut Vec<Action>) {
        self.last_time = now;
        if token != self.epoch {
            return;
        }
        let Some(d) = self.drive.as_mut() else {
            return;
        };
        if d.parked {
            return;
        }
        let before = cur.unwrap_or(d.exit);
        d.park_now(before, now, true, out);
    }

    fn drive_mouse(&mut self, ev: MouseEv, out: &mut Vec<Action>) -> Verdict {
        let epoch = self.epoch;
        let Some(d) = self.drive.as_mut() else {
            return Verdict::Pass;
        };
        match ev.kind {
            MouseKind::Move => {
                let cur = ev.cur.unwrap_or(if d.parked { d.park } else { d.exit });
                let since_park = since(ev.time, d.park_time);
                if d.park_guard {
                    if !(0..STALE_MS).contains(&since_park) {
                        d.park_guard = false;
                    } else {
                        let pt_near_before = dist2(ev.pt, d.before) < dist2(ev.pt, d.park);
                        let cur_near_before = dist2(cur, d.before) < dist2(cur, d.park);
                        if pt_near_before != cur_near_before {
                            return Verdict::Swallow;
                        }
                        if !pt_near_before {
                            d.park_guard = false;
                        }
                    }
                }
                if !d.parked {
                    if since_park >= PARK_WAIT_MS {
                        d.park_now(cur, ev.time, false, out);
                    }
                } else if dist2(cur, d.park) > REPARK_DIST * REPARK_DIST && since_park >= REPARK_COOLDOWN_MS {
                    d.park_now(cur, ev.time, false, out);
                }
                let dx = ev.pt.x.saturating_sub(cur.x);
                let dy = ev.pt.y.saturating_sub(cur.y);
                if TRACE.load(Ordering::Relaxed) && self.trace_n < self.trace.len() {
                    self.trace[self.trace_n] = (ev.time, ev.pt.x, ev.pt.y, cur.x, cur.y, d.parked as i32, d.vc.pos.x);
                    self.trace_n += 1;
                }
                if dx == 0 && dy == 0 {
                    return Verdict::Swallow;
                }
                let target_id = d.target_id.clone();
                let allow_cross = !d.remote_buttons.iter().any(|b| *b);
                let before = d.vc.pos;
                let mut vc = d.vc.clone();
                let step = {
                    let (_, all_nodes) = self.canvas_nodes();
                    let Some(cur_node) = all_nodes.iter().find(|n| n.id == target_id).copied() else {
                        self.go_home_exit(out);
                        return Verdict::Swallow;
                    };
                    vc.step_multi(dx, dy, self.speed, &cur_node, &self.local_id, &all_nodes, allow_cross)
                };
                match step {
                    StepMulti::Moved(p) => {
                        if let Some(d) = self.drive.as_mut() {
                            d.vc = vc;
                        }
                        if p != before {
                            self.seq = self.seq.wrapping_add(1);
                            out.push(Action::Move { target: target_id, epoch, seq: self.seq, x: p.x, y: p.y });
                        }
                    }
                    StepMulti::ReturnHome { pos, local_side } => {
                        self.go_home_on(pos, local_side, out);
                        if self.kbd_on {
                            out.push(Action::KbdHere);
                        }
                    }
                    StepMulti::SwitchPeer { target_id: next_id, entry } => {
                        // 若目标刚请我们放手且还在冷却期，贴边停住而不串联跨入
                        if let Some((ref yid, t)) = self.yielded_at {
                            if (0..YIELD_COOLDOWN_MS).contains(&since(ev.time, t)) {
                                if yid == &next_id {
                                    return Verdict::Swallow;
                                }
                            } else {
                                self.yielded_at = None;
                            }
                        }
                        // 直接 A→B→C 串联切换：对 B 发 Leave、epoch+1、对 C 发 Enter，本机光标保持隐藏并停放
                        let old_epoch = self.epoch;
                        self.epoch = self.epoch.wrapping_add(1);
                        self.seq = 0;
                        if let Some(d) = self.drive.as_mut() {
                            for (s, r) in self.swallow_keys.iter_mut().zip(d.keys.remote_keys.iter()) {
                                *s |= *r;
                            }
                            d.keys.remote_keys = [false; 256];
                            d.target_id = next_id.clone();
                            d.vc = VirtualCursor::new(entry);
                        }
                        out.push(Action::SendTo { target: target_id, msg: Msg::Leave { epoch: old_epoch } });
                        out.push(Action::SendTo {
                            target: next_id.clone(),
                            msg: Msg::Enter { epoch: self.epoch, x: entry.x, y: entry.y, prev: 0 },
                        });
                        out.push(Action::Driving(Some(next_id)));
                    }
                }
            }
            MouseKind::Button(b, down) => {
                let i = button_index(b);
                d.remote_buttons[i] = down;
                d.keys.forwarded = true;
                self.swallow_buttons[i] = false;
                let p = d.vc.pos;
                let target = d.target_id.clone();
                out.push(Action::SendTo { target, msg: Msg::Button { epoch, x: p.x, y: p.y, button: b, down } });
            }
            MouseKind::Wheel { delta, horizontal } => {
                if delta != 0 {
                    d.keys.forwarded = true;
                    let p = d.vc.pos;
                    let target = d.target_id.clone();
                    out.push(Action::SendTo { target, msg: Msg::Wheel { epoch, x: p.x, y: p.y, delta, horizontal } });
                }
            }
        }
        Verdict::Swallow
    }

    // ── 键盘 ──

    pub fn key(&mut self, ev: KeyEv, out: &mut Vec<Action>) -> Verdict {
        self.last_time = ev.time;
        if ev.fake {
            let vk = (ev.vk & 0xFF) as usize;
            return if self.drive.as_ref().is_some_and(|d| self.kbd_on || d.keys.remote_keys[vk])
                || self.kbd.is_some()
                || self.swallow_keys[vk]
            {
                Verdict::Swallow
            } else {
                Verdict::Pass
            };
        }
        if !self.raw_enabled && self.remote_guard && !ev.injected && ev.down {
            self.raw_physical_active();
        }
        let vk = (ev.vk & 0xFF) as usize;
        let sibling = sibling_vk(vk, ev.ext);
        let was_down = self.phys_down[vk] || sibling.is_some_and(|s| self.phys_down[s]);
        self.phys_down[vk] = ev.down;
        self.phys_scan[vk] = (ev.scan, ev.ext);
        if !ev.down {
            if let Some(s) = sibling {
                self.phys_down[s] = false;
            }
        }
        let hotkey = self.hotkey;
        let hotkey_held = self.hotkey_held;
        let epoch = self.epoch;
        if self.remote_blocked() {
            if self.drive.is_some() {
                self.go_home_remote(out);
            }
            if self.kbd.is_some() {
                self.kbd_stop(true, out);
            }
            if self.driven {
                self.yield_now(ev.time, out);
            }
            if self.hotkey_held && hotkey != 0 && (ev.vk & 0xFF) == hotkey {
                if !ev.down {
                    self.hotkey_held = false;
                }
                return Verdict::Swallow;
            }
            if self.mask_up[vk] && !ev.down {
                self.mask_up[vk] = false;
                out.push(mask(&ev));
                return Verdict::Swallow;
            }
            if self.swallow_keys[vk] || (!ev.down && sibling.is_some_and(|s| self.swallow_keys[s])) {
                self.swallow_keys[vk] = false;
                if !ev.down {
                    if let Some(s) = sibling {
                        self.swallow_keys[s] = false;
                    }
                }
                if ev.down {
                    if MASK_VKS.contains(&vk) {
                        self.mask_up[vk] = true;
                    }
                    return Verdict::Pass;
                }
                return Verdict::Swallow;
            }
            return Verdict::Pass;
        }
        if let Some(d) = self.drive.as_mut() {
            if let Some(v) = d.keys.held(&ev, out) {
                return v;
            }
            let kbd_on = self.kbd_on;
            let kbd_in = self.kbd_in;
            let probe = &self.probe;
            let phys_down = &self.phys_down;
            let swallow_keys = &self.swallow_keys;
            let remote_keys = &d.keys.remote_keys;
            let is_hotkey = is_hotkey_ev(hotkey, hotkey_held, was_down, &ev, || {
                MOD_VKS.iter().any(|&v| remote_keys[v])
                    || (!kbd_on
                        && MOD_VKS
                            .iter()
                            .any(|&v| ((probe)(v) && (!kbd_in || phys_down[v])) || (swallow_keys[v] && phys_down[v])))
            });
            if is_hotkey {
                if ev.down {
                    if !self.hotkey_held {
                        self.go_home_exit(out);
                        if self.kbd_on {
                            out.push(Action::KbdHere);
                        }
                    }
                    self.hotkey_held = true;
                } else {
                    self.hotkey_held = false;
                }
                return Verdict::Swallow;
            }
            if self.kbd_on || d.keys.remote_keys[vk] || (!ev.down && sibling.is_some_and(|s| d.keys.remote_keys[s])) {
                let target = d.target_id.clone();
                return d.keys.send(&target, &mut self.swallow_keys, epoch, &ev, out);
            }
        }
        if let Some(k) = self.kbd.as_mut() {
            let v = match k.keys.held(&ev, out) {
                Some(v) => v,
                None if is_hotkey_ev(hotkey, hotkey_held, was_down, &ev, || MOD_VKS.iter().any(|&v| k.keys.remote_keys[v])) => {
                    if ev.down {
                        if !self.hotkey_held {
                            self.kbd_home(out);
                            self.kbd_cool = Some(ev.time);
                        }
                        self.hotkey_held = true;
                    } else {
                        self.hotkey_held = false;
                    }
                    return Verdict::Swallow;
                }
                None => {
                    let target = k.target_id.clone();
                    let kepoch = k.epoch;
                    k.keys.send(&target, &mut self.swallow_keys, kepoch, &ev, out)
                }
            };
            if !ev.down && self.kbd.as_ref().is_some_and(|k| k.stop_at.is_some() && !k.keys.remote_any()) {
                self.kbd_home_mouse(out);
                self.maybe_active(ev.time, out);
            }
            // 多机场景：若另一个对端 B 在等键盘切换（peer_req），且 C 上最后一个转发键刚抬起，立即切 C→B
            if !ev.down && self.peer_req.is_some() {
                self.kbd_try_start(ev.time, out);
            }
            return v;
        }

        // Issue #2：被控时本机物理按键不再发 Yield（本地键盘与远端控制共存）；
        // 仅明确按暂停热键时才发 Action::Yield 请控制端放手。
        if is_hotkey_ev(hotkey, hotkey_held, was_down, &ev, || {
            MOD_VKS.iter().any(|&v| self.local_down(v) || (self.swallow_keys[v] && self.phys_down[v]))
        }) {
            if ev.down {
                if !self.hotkey_held {
                    let all_single_paused = !self.paused
                        && !self.peers.is_empty()
                        && self.peers.keys().all(|id| self.paused_peers.contains(id));
                    if all_single_paused {
                        self.paused_peers.clear();
                        out.push(Action::ClearPeerPauses);
                    } else {
                        self.paused = !self.paused;
                        out.push(Action::Paused(self.paused));
                        if self.paused && self.driven {
                            out.push(Action::Yield);
                        }
                        if self.paused && self.kbd_in {
                            out.push(Action::YieldKbd);
                        }
                    }
                }
                self.hotkey_held = true;
            } else {
                self.hotkey_held = false;
            }
            return Verdict::Swallow;
        }
        if !ev.injected && !MOD_VKS.contains(&vk) {
            self.key_at = Some(ev.time);
        }
        if self.mask_up[vk] && !ev.down {
            self.mask_up[vk] = false;
            out.push(mask(&ev));
            return Verdict::Swallow;
        }
        if self.swallow_keys[vk] || (!ev.down && sibling.is_some_and(|s| self.swallow_keys[s])) {
            self.swallow_keys[vk] = false;
            if !ev.down {
                if let Some(s) = sibling {
                    self.swallow_keys[s] = false;
                }
            }
            if ev.down {
                if MASK_VKS.contains(&vk) {
                    self.mask_up[vk] = true;
                }
                return Verdict::Pass;
            }
            return Verdict::Swallow;
        }
        Verdict::Pass
    }

    // ── 回到本机 ──

    #[track_caller]
    fn go_home_on(&mut self, land: Point, local_side: Side, out: &mut Vec<Action>) -> Option<Point> {
        let d = self.drive.take()?;
        self.home_note = Some((std::panic::Location::caller(), d.vc.pos));
        for (s, r) in self.swallow_keys.iter_mut().zip(d.keys.remote_keys.iter()) {
            *s |= *r;
        }
        if d.keys.forwarded {
            for v in MASK_VKS {
                self.mask_up[v] = d.keys.local_held[v];
            }
        }
        for (s, r) in self.swallow_buttons.iter_mut().zip(d.remote_buttons.iter()) {
            *s |= *r;
        }
        self.disarm_side(local_side);
        let land = self.inward(land, local_side);
        self.home_guard = if d.parked && dist2(d.park, land) > WARP_GUARD_DIST * WARP_GUARD_DIST {
            Some(HomeGuard { park: d.park, land, at: self.last_time })
        } else {
            None
        };
        out.push(Action::SendTo { target: d.target_id, msg: Msg::Leave { epoch: self.epoch } });
        out.push(Action::SetCursor(land));
        out.push(Action::ShowCursor);
        out.push(Action::Driving(None));
        Some(land)
    }

    /// 因远程控制接管而结束驱动：发 Leave、恢复光标可见，但不 SetCursor 强拉光标回边上。
    #[track_caller]
    fn go_home_remote(&mut self, out: &mut Vec<Action>) {
        let Some(d) = self.drive.take() else {
            return;
        };
        self.home_guard = None;
        self.home_note = Some((std::panic::Location::caller(), d.vc.pos));
        for (s, r) in self.swallow_keys.iter_mut().zip(d.keys.remote_keys.iter()) {
            *s |= *r;
        }
        if d.keys.forwarded {
            for v in MASK_VKS {
                self.mask_up[v] = d.keys.local_held[v];
            }
        }
        for (s, r) in self.swallow_buttons.iter_mut().zip(d.remote_buttons.iter()) {
            *s |= *r;
        }
        self.desk_restore = None;
        self.disarm_side(d.exit_side);
        out.push(Action::SendTo { target: d.target_id, msg: Msg::Leave { epoch: self.epoch } });
        out.push(Action::ShowCursor);
        out.push(Action::Driving(None));
    }

    /// 撤防指定边（从右边回来不挡左边）。
    fn disarm_side(&mut self, side: Side) {
        self.disarm = Disarm::Side(side);
        self.disarmed_at = None;
        self.push = 0;
    }

    /// 被控结束：撤防当前光标所贴的任意边。
    fn disarm_any(&mut self) {
        self.disarm = Disarm::Any;
        self.disarmed_at = None;
        self.push = 0;
    }

    /// 落点钳进本机桌面，再往 `local_side` 内侧挪 1 像素（若还在屏幕上）。
    fn inward(&self, p: Point, local_side: Side) -> Point {
        let p = self.mine.clamp(p);
        let q = match local_side {
            Side::Right => Point::new(p.x.saturating_sub(1), p.y),
            Side::Left => Point::new(p.x.saturating_add(1), p.y),
            Side::Bottom => Point::new(p.x, p.y.saturating_sub(1)),
            Side::Top => Point::new(p.x, p.y.saturating_add(1)),
        };
        if self.mine.contains(q) { q } else { p }
    }

    fn exit_info(&self) -> Option<(Point, Side)> {
        self.drive.as_ref().map(|d| (d.exit, d.exit_side))
    }

    #[track_caller]
    fn go_home_exit(&mut self, out: &mut Vec<Action>) -> Option<Point> {
        let (e, side) = self.exit_info()?;
        self.go_home_on(e, side, out)
    }

    // ── 来自其他线程的消息 ──

    pub fn msg(&mut self, m: ToInput, now: u32, out: &mut Vec<Action>) {
        self.last_time = now;
        match m {
            ToInput::PeerUp { node_id, name: _, desk, caps } => {
                if desk.is_empty() {
                    if self.drive.as_ref().is_some_and(|d| d.target_id == node_id) {
                        self.go_home_exit(out);
                    }
                } else if let Some(d) = self.drive.as_mut()
                    && d.target_id == node_id
                {
                    d.vc.pos = desk.clamp(d.vc.pos);
                }
                self.peers.insert(node_id, PeerState { desk, caps });
            }
            ToInput::PeerDown { node_id } => {
                if self.drive.as_ref().is_some_and(|d| d.target_id == node_id) {
                    self.go_home_exit(out);
                }
                if self.kbd.as_ref().is_some_and(|k| k.target_id == node_id) {
                    self.kbd_stop(true, out);
                }
                self.peers.remove(&node_id);
                if self.kbd_in_id.as_deref() == Some(node_id.as_str()) {
                    self.kbd_in = false;
                    self.kbd_in_id = None;
                }
                if self.driven_by.as_deref() == Some(node_id.as_str()) {
                    self.driven = false;
                    self.driven_by = None;
                }
                if self.peer_req.as_ref().is_some_and(|(id, _)| id == &node_id) {
                    self.peer_req = None;
                }
            }
            ToInput::LocalDesk(desk) => {
                self.mine = desk;
                let park = self.mine.park_point();
                let exit = self.exit_info().map(|(e, _)| self.mine.clamp(e));
                if let (Some(d), Some(exit)) = (self.drive.as_mut(), exit) {
                    let before = if d.parked { d.park } else { d.exit };
                    d.park = park;
                    d.exit = exit;
                    d.park_now(before, now, true, out);
                }
            }
            ToInput::Config(cfg) => {
                let (was_follow, was_mouse, was_kbd) = (self.follow_on(), self.mouse_on, self.kbd_on);
                self.apply_config(&cfg);
                if was_mouse && !self.mouse_on {
                    self.go_home_exit(out);
                }
                if was_kbd && !self.kbd_on && self.kbd_in && !self.kbd_yielded {
                    self.kbd_yielded = true;
                    out.push(Action::YieldKbd);
                }
                if (was_follow && !self.follow_on()) || (was_kbd && !self.kbd_on) {
                    self.kbd_stop(true, out);
                    self.peer_req = None;
                }
                let paused_list: Vec<String> = self.paused_peers.iter().cloned().collect();
                for pid in paused_list {
                    self.evict_peer_pause(&pid, out);
                }
            }
            ToInput::Yield { node_id, epoch } => {
                if self.drive.as_ref().is_some_and(|d| d.target_id == node_id && (epoch == 0 || epoch == self.epoch)) {
                    self.go_home_exit(out);
                    self.yielded_at = Some((node_id, now));
                } else if self.kbd.as_ref().is_some_and(|k| k.target_id == node_id && (epoch == 0 || epoch == k.epoch)) {
                    self.kbd_stop(true, out);
                    self.kbd_cool = Some(now);
                    out.push(Action::KbdLost);
                }
            }
            ToInput::PeerActive { node_id, epoch: _ } => {
                if self.remote_blocked() {
                    return;
                }
                // Issue #2：驱动中收到任意 PeerActive（含在途 Active(0) 或旧版本对方发的 Active(epoch)）
                // 一律忽略，绝不踢回光标、绝不拆成 kbdOut。
                if self.drive.is_some() {
                    return;
                }
                if !self.driven && self.peer_supports_kbd(&node_id) {
                    // 已经在只转发键盘给同一对端时无需重复处理；转发给另一台 C 时可切换 C→B
                    if self.kbd.as_ref().is_some_and(|k| k.target_id == node_id) {
                        return;
                    }
                    self.peer_req = Some((node_id, now));
                    self.kbd_try_start(now, out);
                }
            }
            ToInput::KbdIn { active, node_id } => {
                let peer_is_paused = node_id.as_deref().is_some_and(|id| self.paused_peers.contains(id));
                self.kbd_in = active;
                self.kbd_in_id = if active { node_id } else { None };
                self.kbd_yielded = false;
                if active {
                    self.peer_req = None;
                    self.kbd_stop(true, out);
                    if self.paused || peer_is_paused {
                        self.kbd_yielded = true;
                        out.push(Action::YieldKbd);
                    }
                }
            }
            ToInput::PeerStale { node_id } => {
                if self.kbd.as_ref().is_some_and(|k| k.target_id == node_id) && self.kbd_stop(true, out) {
                    out.push(Action::KbdLost);
                }
                if self.kbd_in && self.kbd_in_id.as_deref() == Some(node_id.as_str()) && !self.kbd_yielded {
                    self.kbd_yielded = true;
                    out.push(Action::YieldKbd);
                }
            }
            ToInput::GoHome { node_id } => {
                let match_drive = match &node_id {
                    None => true,
                    Some(id) => self.drive.as_ref().is_some_and(|d| &d.target_id == id),
                };
                if match_drive {
                    self.go_home_exit(out);
                }
                if node_id.is_none() && self.kbd_stop(true, out) {
                    out.push(Action::KbdLost);
                }
            }
            ToInput::Driven { active, node_id } => {
                self.driven = active;
                self.driven_by = if active { node_id } else { None };
                self.last_yield = None;
                if active {
                    self.go_home_exit(out);
                    self.home_guard = None;
                    self.kbd_stop(true, out);
                    self.peer_req = None;
                } else {
                    self.disarm_any();
                }
            }
            ToInput::Pause(p) => {
                self.paused = p;
                if p {
                    self.go_home_exit(out);
                    self.kbd_stop(true, out);
                    self.peer_req = None;
                    // Issue #2：托盘/UI 暂停时若正被控，明确发 Yield 请控制端放手
                    if self.driven {
                        out.push(Action::Yield);
                    }
                    if self.kbd_in {
                        out.push(Action::YieldKbd);
                    }
                }
                out.push(Action::Paused(p));
            }
            ToInput::PeerPause { node_id, paused } => {
                if paused {
                    self.paused_peers.insert(node_id.clone());
                    self.evict_peer_pause(&node_id, out);
                } else {
                    self.paused_peers.remove(&node_id);
                }
            }
            ToInput::Quit => {
                self.go_home_exit(out);
                self.kbd_stop(true, out);
            }
        }
    }

    /// 看门狗发现钩子被系统摘掉：正在驱动就先回到本机。
    pub fn hooks_lost(&mut self, out: &mut Vec<Action>) {
        self.phys_down = [false; 256];
        self.hotkey_held = false;
        self.go_home_exit(out);
        self.kbd_stop(true, out);
    }

    /// 驱动中看门狗（定时器每 250ms）：cur = 真实光标位置；hook_idle = 距最后一次钩子回调的毫秒数；
    /// input_after_hook = 最后一次钩子回调之后还有过输入（GetLastInputInfo）。
    /// 光标被真实输入挪离了停放点、钩子却没动静 → 钩子丢了：回到本机，返回 true（调用方重装钩子）。
    pub fn hooks_check(&mut self, cur: Option<Point>, hook_idle: u32, input_after_hook: bool, out: &mut Vec<Action>) -> bool {
        if self.fg_blocked {
            return false;
        }
        let (Some(d), Some(c)) = (self.drive.as_ref(), cur) else {
            return false;
        };
        if !d.parked || dist2(c, d.park) <= REPARK_DIST * REPARK_DIST || hook_idle <= HOOK_IDLE_MS || !input_after_hook {
            return false;
        }
        self.phys_down = [false; 256];
        self.hotkey_held = false;
        self.go_home_exit(out);
        true
    }

    /// 定时器（250ms）：fg_blocked = 前台是管理员窗口；desk_ok = 输入桌面是 Default。
    /// 驱动中任一不满足就立刻回到本机（Leave 让对方抬起所有键）。
    pub fn poll(&mut self, fg_blocked: bool, desk_ok: bool, now: u32, out: &mut Vec<Action>) {
        self.last_time = now;
        let prev_fg = self.fg_blocked;
        self.fg_blocked = fg_blocked;
        if (!desk_ok && self.desk_ok) || (fg_blocked && !prev_fg) {
            // 切走输入桌面或进入管理员窗口后钩子收不到抬起：清掉 phys_down 和 hotkey_held，防陈旧按下状态
            self.phys_down = [false; 256];
            self.hotkey_held = false;
        }
        if !desk_ok || fg_blocked {
            // 本机锁屏/安全桌面/管理员窗口：钩子收不到按键，不能再转发
            if self.kbd_stop(true, out) && desk_ok {
                self.warn(out);
            }
            // 对方的键盘打到本机却注入不进来：请它收回（每次只请一回）
            if self.kbd_in && !self.kbd_yielded {
                self.kbd_yielded = true;
                out.push(Action::YieldKbd);
                if desk_ok {
                    out.push(Action::KbdLost); // 管理员窗口：两台都提示（锁屏时这边看不到，不弹）
                }
            }
        }
        if self.drive.is_some() && (!desk_ok || fg_blocked) {
            let land = self.go_home_exit(out);
            if desk_ok {
                self.warn(out);
            } else {
                // 安全桌面上 SetCursorPos/恢复光标可能没生效：切回来后再做一次
                self.desk_restore = land;
            }
        }
        if desk_ok != self.desk_ok {
            self.desk_ok = desk_ok;
            // 安全桌面上钩子收不到热键的抬起
            self.hotkey_held = false;
            if desk_ok && self.drive.is_none() {
                if let Some(p) = self.desk_restore.take() {
                    out.push(Action::SetCursor(p));
                    out.push(Action::ShowCursor);
                }
            }
        }
        if !fg_blocked && self.warned {
            self.warned = false;
            out.push(Action::Error { msg: FG_BLOCKED_MSG, on: false });
        }
        self.kbd_stop_due(now, out);
        self.kbd_try_start(now, out);
        if let Some(t) = self.act_pend {
            if recent(Some(t), now, PEER_REQ_MS) && self.drive.is_none() && !self.driven {
                self.maybe_active(now, out);
            } else {
                self.act_pend = None;
            }
        }
    }

    fn warn(&mut self, out: &mut Vec<Action>) {
        if !self.warned {
            self.warned = true;
            out.push(Action::Error { msg: FG_BLOCKED_MSG, on: true });
        }
    }
}

/// 同一物理键在修饰键或 NumLock 状态变化时对应的成对虚拟键：
/// - Pause/Break：VK_PAUSE ↔ VK_CANCEL（Ctrl 按下与否）；
/// - 小键盘（非扩展）：VK_NUMPAD0..9 / VK_DECIMAL ↔ VK_INSERT..VK_DELETE（Shift / NumLock 状态变化）。
fn sibling_vk(vk: usize, ext: bool) -> Option<usize> {
    if vk == VK_PAUSE as usize {
        return Some(VK_CANCEL as usize);
    }
    if vk == VK_CANCEL as usize {
        return Some(VK_PAUSE as usize);
    }
    if ext {
        return None;
    }
    Some(match vk {
        0x60 => 0x2D,
        0x2D => 0x60,
        0x61 => 0x23,
        0x23 => 0x61,
        0x62 => 0x28,
        0x28 => 0x62,
        0x63 => 0x22,
        0x22 => 0x63,
        0x64 => 0x25,
        0x25 => 0x64,
        0x65 => 0x0C,
        0x0C => 0x65,
        0x66 => 0x27,
        0x27 => 0x66,
        0x67 => 0x24,
        0x24 => 0x67,
        0x68 => 0x26,
        0x26 => 0x68,
        0x69 => 0x21,
        0x21 => 0x69,
        0x6E => 0x2E,
        0x2E => 0x6E,
        _ => return None,
    })
}

/// Windows 合成的假修饰键扫描码：AltGr 的假 LCtrl（0x21D）、Shift+小键盘的假 LShift（0x22A）/ RShift（0x236）。
fn is_fake_scan(scan_code: u32) -> bool {
    matches!(scan_code, 0x21D | 0x22A | 0x236)
}

/// 这次按键是否算作 kmlink 的暂停/回本机热键：
/// - 新按下时若有修饰键按着（如 Ctrl+F8 / Alt+F4 / Shift+Insert / Win+Pause），是应用的组合快捷键，不劫持；
/// - 组合快捷键里先松了修饰键、热键还在自动重复（was_down 为真且 hotkey_held 为假）也不突然劫持；
/// - 已经触发热键的自动重复和抬起继续按热键吞掉；没触发过热键的抬起不吞（免得组合键里的热键卡在对方或本机）。
fn is_hotkey_ev(hotkey: u32, hotkey_held: bool, was_down: bool, ev: &KeyEv, mods_held: impl FnOnce() -> bool) -> bool {
    if hotkey == 0 || (ev.vk & 0xFF) != hotkey {
        return false;
    }
    if ev.down { hotkey_held || (!was_down && !mods_held()) } else { hotkey_held }
}

/// 本机 Alt/Win 的抬起改成“掩码键 + 抬起”。
fn mask(ev: &KeyEv) -> Action {
    Action::Mask { vk: (ev.vk & 0xFF) as u16, scan: ev.scan, ext: ev.ext }
}

/// 钩子给的扫描码：低字节为 0 时用 MapVirtualKey 的结果（低字节 = 扫描码，高字节 0xE0/0xE1 = 扩展键）。
/// - Pause 键的扫描码（0x45）和 NumLock 冲突，改用 vk 注入（scan = 0, ext = false）。
/// - NumLock（VK_NUMLOCK）在钩子里带 LLKHF_EXTENDED（0xE045），但按扫描码注入 0xE045 在 Windows 上映射为 0，
///   改用 vk + 扩展键注入（scan = 0, ext = true）。
/// - PrintScreen（VK_SNAPSHOT）按扫描码注入时（普通 0xE037 / Alt+PrtScn 的 SysRq 0x54）在 Windows 上
///   容易触发不到系统截屏，且先松 Alt 会让按下/抬起扫描码不同，改用 vk + 扩展键注入（scan = 0, ext = true）。
/// - 校正明确非扩展/恒扩展键的扩展标志：
///   - LShift/RShift/LCtrl/LAlt/Multiply/ScrollLock 恒非扩展（0xE036/0xE02A 映射为 0，0xE037 变成 PrintScreen，
///     0xE046 变成 Ctrl+Break）；
///   - Cancel/LWin/RWin/Apps/Sleep/Divide/RCtrl/RAlt/媒体与浏览器键（0xA6..=0xB7）恒为扩展（缺 E0 时
///     0x46 变成 ScrollLock，0x5B..0x5F 变成 OEM 键，0x35 变成主键盘 '/'，0x1D/0x38 变成左修饰键，
///     音量/媒体键会映射成字母或功能键；scan = 0 按 vk 注入时也应带 KEYEVENTF_EXTENDEDKEY）。
fn scan_of(vk: u32, scan_code: u32, ext_flag: bool, mapped: impl FnOnce() -> u32) -> (u16, bool) {
    if vk == VK_PAUSE {
        return (0, false);
    }
    if vk == VK_SNAPSHOT || vk == VK_NUMLOCK {
        return (0, true);
    }
    let lo = (scan_code & 0xFF) as u16;
    let (scan, mut ext) = if lo != 0 {
        (lo, ext_flag)
    } else {
        let m = mapped();
        let hi = m & 0xFF00;
        ((m & 0xFF) as u16, ext_flag || hi == 0xE000 || hi == 0xE100)
    };
    match vk {
        VK_MULTIPLY | VK_SCROLL | VK_LSHIFT | VK_RSHIFT | VK_LCONTROL | VK_LMENU => ext = false,
        VK_CANCEL
        | VK_LWIN
        | VK_RWIN
        | VK_APPS
        | VK_SLEEP
        | VK_DIVIDE
        | VK_RCONTROL
        | VK_RMENU
        | VK_BROWSER_BACK..=VK_LAUNCH_APP2 => ext = true,
        _ => {}
    }
    (scan, ext)
}

/// Raw Input 硬件设备分类（只针对 hDevice != 0 的设备；hDevice == 0 是 SendInput，由低级钩子的 injected 标记处理）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DevKind {
    /// 物理键鼠（USB / 2.4G / 蓝牙 / PS2 / 触控板）
    Physical,
    /// 远控或虚拟 HID 键鼠（UU 远程 VHF、RDP、Parsec、ToDesk/向日葵驱动等，以及发过绝对坐标的鼠标）
    Remote,
    /// 系统虚拟设备（如 Microsoft Keyboard RID）：既不触发远控保护，也不解除远控保护
    Neutral,
}

fn classify_raw_device(name: &str) -> DevKind {
    if name.is_empty() {
        return DevKind::Neutral;
    }
    let u = name.to_ascii_uppercase();
    if u.contains("MICROSOFT KEYBOARD RID") {
        return DevKind::Neutral;
    }
    const REMOTE_TAGS: [&str; 15] = [
        "HID_DEVICE_SYSTEM_VHF",
        "RDP_MOU",
        "RDP_KBD",
        "UUYCINPUT",
        "GAMEVIEWER",
        "PARSEC",
        "TODESK",
        "SUNLOGIN",
        "ORAY",
        "RUSTDESK",
        "ANYDESK",
        "TEAMVIEWER",
        "RAYLINK",
        "SUNSHINE",
        "VIGEM",
    ];
    if REMOTE_TAGS.iter().any(|tag| u.contains(tag)) {
        DevKind::Remote
    } else {
        DevKind::Physical
    }
}

// ───────────────────────── Win32：钩子与消息循环 ─────────────────────────

use std::collections::HashMap;
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, LASTINPUTINFO, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RID_INPUT, RIDEV_DEVNOTIFY, RIDEV_INPUTSINK, RIDI_DEVICENAME, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
    RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetSystemMetrics, HHOOK, HWND_MESSAGE, KBDLLHOOKSTRUCT, KillTimer, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP,
    LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostQuitMessage, PostThreadMessageW, RI_KEY_BREAK,
    RegisterClassW, SM_REMOTESESSION, SetCursorPos, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_INPUT, WM_INPUT_DEVICE_CHANGE, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER,
    WM_USER, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW,
};
use windows::core::w;

/// 看门狗探针（注入 1 像素移动 + 一个空键 vk 0xE8 的抬起，两个钩子认出来就吞掉）：
/// dwExtraInfo 标记、鼠标/键盘钩子是否各自看到了。两个都看到了才算钩子都还在。
const PROBE_MARK: usize = 0x4B4D_5052;
static PROBE_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static KEY_PROBE_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 本机最后一次物理输入（钩子看到的、不是注入的）的 GetTickCount；0 = 还没有。
static LAST_PHYSICAL: AtomicU32 = AtomicU32::new(0);
/// 本机最后一次远程控制输入（SendInput / 虚拟 HID / 绝对坐标鼠标）的 GetTickCount；0 = 还没有。
static LAST_REMOTE: AtomicU32 = AtomicU32::new(0);
/// 本机当前是否处于 Windows 远程桌面（RDP）会话。
static RDP_SESSION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 本机最后一次物理键鼠输入的时间（GetTickCount 时基）。任意线程可读。
#[cfg_attr(test, allow(dead_code))]
pub fn last_physical_input() -> Option<u32> {
    match LAST_PHYSICAL.load(Ordering::Relaxed) {
        0 => None,
        t => Some(t),
    }
}

/// 本机正处于远程桌面会话，或刚刚收到远程控制输入（被控端拒绝对方跨屏/键盘接管用）。
#[cfg_attr(test, allow(dead_code))]
pub fn remote_busy() -> bool {
    if RDP_SESSION.load(Ordering::Relaxed) {
        return true;
    }
    match LAST_REMOTE.load(Ordering::Relaxed) {
        0 => false,
        t => tick().wrapping_sub(t) < REMOTE_BUSY_MS,
    }
}

fn note_physical() {
    LAST_PHYSICAL.store(tick().max(1), Ordering::Relaxed);
}

fn note_remote() {
    LAST_REMOTE.store(tick().max(1), Ordering::Relaxed);
}

fn is_rdp_session() -> bool {
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

thread_local! {
    static ST: RefCell<Option<Kvm>> = const { RefCell::new(None) };
    static HUB: RefCell<Option<Arc<Hub>>> = const { RefCell::new(None) };
    /// 本线程 id（光标线程隐藏完发 WM_APP_HIDDEN 回来）。
    static TID: Cell<u32> = const { Cell::new(0) };
    /// 最后一次钩子回调的 GetTickCount（看门狗用）。
    static LAST_HOOK: Cell<u32> = const { Cell::new(0) };
    /// 状态机输出的动作（复用，钩子回调里不分配）。
    static OUT: RefCell<Vec<Action>> = const { RefCell::new(Vec::new()) };
    /// 推迟到消息循环执行的动作。
    static DEFER: RefCell<Vec<Action>> = const { RefCell::new(Vec::new()) };
    /// 当前是否处于 remote_guard（给 WM_INPUT 物理鼠标热路径快速跳过 dispatch 用）。
    static REMOTE_GUARD: Cell<bool> = const { Cell::new(false) };
    /// Raw Input 设备句柄 → 分类缓存（仅本线程使用；插拔时清理）。
    static RAW_DEVS: RefCell<HashMap<isize, DevKind>> = RefCell::new(HashMap::new());
    /// 最近一次查过的 Raw Input 设备（1 项 MRU，热路径不查 HashMap）。
    static RAW_MRU: Cell<(isize, DevKind)> = const { Cell::new((0, DevKind::Neutral)) };
}

/// 自己发给自己：执行 DEFER 里的动作。
const WM_APP_DEFER: u32 = WM_APP + 2;
/// 未分配的虚拟键，用来打断 Alt/Win 单按（同 AutoHotkey 的 vkE8）。
const VK_MASK: u16 = 0xE8;
/// 定时器周期：前台/桌面检查、驱动中看门狗；不在驱动时看门狗每 WATCHDOG_TICKS 次查一次。
const TICK_MS: u32 = 250;
const WATCHDOG_TICKS: u32 = 4;

fn tick() -> u32 {
    unsafe { GetTickCount() }
}

/// 在状态机上跑一步，释放借用后再执行它要求的动作。借不到（重入）就放行。
fn dispatch(f: impl FnOnce(&mut Kvm, &mut Vec<Action>) -> Verdict) -> Verdict {
    OUT.with(|o| match o.try_borrow_mut() {
        Ok(mut out) => dispatch_into(&mut out, f),
        // 重入（不应发生）：临时缓冲区
        Err(_) => dispatch_into(&mut Vec::new(), f),
    })
}

fn dispatch_into(out: &mut Vec<Action>, f: impl FnOnce(&mut Kvm, &mut Vec<Action>) -> Verdict) -> Verdict {
    let v = ST.with(|st| match st.try_borrow_mut() {
        Ok(mut g) => match g.as_mut() {
            Some(k) => {
                let v = f(k, out);
                REMOTE_GUARD.with(|c| c.set(k.remote_guard));
                v
            }
            None => Verdict::Pass,
        },
        Err(_) => Verdict::Pass,
    });
    if !out.is_empty() {
        execute(out);
    }
    v
}

/// 钩子回调里可能执行：只做不阻塞的事（channel、SetCursorPos）。执行完清空 actions（保留容量）。
/// 要拿锁的状态更新和 SendInput 推迟到消息循环（WM_APP_DEFER）。
fn execute(actions: &mut Vec<Action>) {
    let mut deferred = false;
    HUB.with(|h| {
        let h = h.borrow();
        let Some(hub) = h.as_ref() else {
            actions.clear();
            return;
        };
        for a in actions.drain(..) {
            match a {
                Action::SendTo { target, msg } => hub.send_to(target, msg),
                Action::Move { target, epoch, seq, x, y } => hub.to_net(Out::Move { target, epoch, seq, x, y }),
                Action::WarmPeer { target } => hub.to_net(Out::WarmPeer { target }),
                Action::SetCursor(p) => unsafe {
                    let _ = SetCursorPos(p.x, p.y);
                },
                Action::HideCursor(token) => crate::cursor::request_hide(TID.with(|t| t.get()), token),
                Action::ShowCursor => crate::cursor::request_show(),
                Action::Yield => {
                    if let Some(target) = crate::inject::driven_node_id() {
                        hub.send_to(target, Msg::Yield { epoch: crate::inject::driven_epoch() });
                    }
                }
                Action::YieldKbd => {
                    if let Some(target) = crate::inject::kbd_node_id() {
                        hub.send_to(target, Msg::Yield { epoch: crate::inject::kbd_epoch() });
                    }
                }
                Action::Active => hub.broadcast(Msg::Active { epoch: 0 }),
                a @ (Action::Driving(_)
                | Action::Paused(_)
                | Action::ClearPeerPauses
                | Action::Error { .. }
                | Action::Mask { .. }
                | Action::KbdOut(_)
                | Action::KbdLost
                | Action::KbdHere) => {
                    DEFER.with(|d| d.borrow_mut().push(a));
                    deferred = true;
                }
            }
        }
    });
    if deferred {
        unsafe {
            let _ = PostThreadMessageW(GetCurrentThreadId(), WM_APP_DEFER, WPARAM(0), LPARAM(0));
        }
    }
}

/// 消息循环里执行推迟的动作（DEFER 保留容量，钩子回调里 push 不分配）。
fn run_deferred(hub: &Hub) {
    let list: Vec<Action> = DEFER.with(|d| d.borrow_mut().drain(..).collect());
    for a in list {
        match a {
            Action::Driving(target) => {
                let on = target.is_some();
                hub.set_status(|s| {
                    s.driving = on;
                    s.driving_id = target;
                });
                if on {
                    // 鼠标跨到对方了：本机的“键盘”提示马上收起（对方那台会弹它自己的）
                    hub.to_desktop(crate::hub::ToDesktop::KbdTipGone);
                }
            }
            Action::Paused(b) => hub.set_status(|s| s.paused = b),
            Action::ClearPeerPauses => {
                let cleared: Vec<(String, u64)> = {
                    let mut out_revs = Vec::new();
                    if let Ok(mut g) = hub.cfg.write() {
                        let ids: Vec<String> = g.paused_peers.iter().cloned().collect();
                        g.paused_peers.clear();
                        for id in ids {
                            let rev = crate::config::next_rev(g.peer_pause_rev(&id));
                            g.paused_peer_revs.insert(id.clone(), rev);
                            out_revs.push((id, rev));
                        }
                    }
                    out_revs
                };
                if !cleared.is_empty() {
                    let c = hub.cfg();
                    let revs = c.paused_peer_revs.clone();
                    let _ = crate::config::update(&c, move |d| {
                        d.paused_peers.clear();
                        for (k, v) in &revs {
                            d.paused_peer_revs.insert(k.clone(), *v);
                        }
                    });
                    for (id, rev) in cleared {
                        if !id.starts_with("addr:") {
                            hub.send_to(id, Msg::PeerPause { paused: false, rev });
                        }
                    }
                    hub.to_desktop(crate::hub::ToDesktop::Status);
                }
            }
            Action::KbdOut(target) => {
                let on = target.is_some();
                crate::log!("{}", if on { "键盘跟随：本机键盘打到对方" } else { "键盘跟随：本机键盘回到本机" });
                hub.set_status(|s| {
                    s.kbd_out = on;
                    s.kbd_out_id = target;
                });
            }
            Action::KbdLost => hub.to_desktop(crate::hub::ToDesktop::KbdNote(false)),
            Action::KbdHere => hub.to_desktop(crate::hub::ToDesktop::KbdNote(true)),
            Action::Error { msg, on } => hub.set_status(|s| {
                if on {
                    s.last_error = msg.to_string();
                } else if s.last_error == msg {
                    s.last_error.clear();
                }
            }),
            Action::Mask { vk, scan, ext } => send_mask(vk, scan, ext),
            _ => {}
        }
    }
}

/// 注入 [vk 0xE8 按下, 0xE8 抬起, vk 抬起]（INJECT_MARK，本机钩子不处理），顺序固定：先掩码后抬起。
fn send_mask(vk: u16, scan: u16, ext: bool) {
    let key = |vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: INJECT_MARK },
        },
    };
    let up_flags = if ext { KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY } else { KEYEVENTF_KEYUP };
    let v = [key(VK_MASK, 0, KEYBD_EVENT_FLAGS(0)), key(VK_MASK, 0, KEYEVENTF_KEYUP), key(vk, scan, up_flags)];
    unsafe {
        let _ = SendInput(&v, std::mem::size_of::<INPUT>() as i32);
    }
}

fn cursor_pos() -> Option<Point> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| Point::new(p.x, p.y))
}

fn mouse_event(msg: u32, ms: &MSLLHOOKSTRUCT) -> Option<MouseEv> {
    let hi = (ms.mouseData >> 16) as u16;
    let kind = match msg {
        WM_MOUSEMOVE => MouseKind::Move,
        WM_LBUTTONDOWN => MouseKind::Button(Button::Left, true),
        WM_LBUTTONUP => MouseKind::Button(Button::Left, false),
        WM_RBUTTONDOWN => MouseKind::Button(Button::Right, true),
        WM_RBUTTONUP => MouseKind::Button(Button::Right, false),
        WM_MBUTTONDOWN => MouseKind::Button(Button::Middle, true),
        WM_MBUTTONUP => MouseKind::Button(Button::Middle, false),
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let b = match hi {
                1 => Button::X1,
                2 => Button::X2,
                _ => return None,
            };
            MouseKind::Button(b, msg == WM_XBUTTONDOWN)
        }
        WM_MOUSEWHEEL => MouseKind::Wheel { delta: hi as i16 as i32, horizontal: false },
        WM_MOUSEHWHEEL => MouseKind::Wheel { delta: hi as i16 as i32, horizontal: true },
        _ => return None,
    };
    // 移动事件：此刻真实光标位置（回调时还没被这次事件移动）
    let cur = if kind == MouseKind::Move { cursor_pos() } else { None };
    Some(MouseEv {
        kind,
        pt: Point::new(ms.pt.x, ms.pt.y),
        cur,
        time: ms.time,
        injected: ms.flags & LLMHF_INJECTED != 0,
    })
}

fn key_event(kb: &KBDLLHOOKSTRUCT) -> KeyEv {
    let flags = kb.flags;
    let ext_flag = flags.0 & LLKHF_EXTENDED.0 != 0;
    let (scan, ext) = scan_of(kb.vkCode, kb.scanCode, ext_flag, || unsafe {
        MapVirtualKeyW(kb.vkCode, MAPVK_VK_TO_VSC_EX)
    });
    KeyEv {
        vk: kb.vkCode,
        scan,
        ext,
        down: flags.0 & LLKHF_UP.0 == 0,
        time: kb.time,
        injected: flags.0 & LLKHF_INJECTED.0 != 0,
        fake: is_fake_scan(kb.scanCode),
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && lp.0 != 0 {
        LAST_HOOK.with(|c| c.set(tick()));
        let ms = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        if ms.dwExtraInfo == PROBE_MARK {
            PROBE_SEEN.store(true, Ordering::Relaxed);
            return LRESULT(1);
        }
        if ms.dwExtraInfo != INJECT_MARK {
            if ms.flags & LLMHF_INJECTED == 0 && !REMOTE_GUARD.with(|c| c.get()) {
                note_physical();
            }
            if let Some(ev) = mouse_event(wp.0 as u32, ms) {
                let v = dispatch(|k, out| k.mouse(ev, out));
                if ev.injected && REMOTE_GUARD.with(|c| c.get()) {
                    note_remote();
                }
                if v == Verdict::Swallow {
                    return LRESULT(1);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

unsafe extern "system" fn key_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && lp.0 != 0 {
        LAST_HOOK.with(|c| c.set(tick()));
        let kb = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if kb.dwExtraInfo == PROBE_MARK {
            KEY_PROBE_SEEN.store(true, Ordering::Relaxed);
            return LRESULT(1);
        }
        if kb.dwExtraInfo != INJECT_MARK {
            let ev = key_event(kb);
            let v = dispatch(|k, out| k.key(ev, out));
            if ev.injected && REMOTE_GUARD.with(|c| c.get()) {
                note_remote();
            }
            // 转发给对方的按键不算本机在用（否则本机打字时对方的鼠标 500ms 内过不来）
            if !ev.injected && v == Verdict::Pass && !REMOTE_GUARD.with(|c| c.get()) {
                note_physical();
            }
            if v == Verdict::Swallow {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn query_raw_device_kind(hdev: HANDLE) -> DevKind {
    unsafe {
        let mut chars = 0u32;
        if GetRawInputDeviceInfoW(Some(hdev), RIDI_DEVICENAME, None, &mut chars) == u32::MAX || chars == 0 || chars > 4096 {
            return DevKind::Neutral;
        }
        let mut buf = vec![0u16; chars as usize];
        if GetRawInputDeviceInfoW(Some(hdev), RIDI_DEVICENAME, Some(buf.as_mut_ptr().cast()), &mut chars) == u32::MAX {
            return DevKind::Neutral;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let name = String::from_utf16_lossy(&buf[..n]);
        classify_raw_device(&name)
    }
}

fn raw_device_kind(hdev: HANDLE) -> DevKind {
    let key = hdev.0 as isize;
    let (mru_k, mru_v) = RAW_MRU.with(|c| c.get());
    if mru_k == key {
        return mru_v;
    }
    let kind = RAW_DEVS.with(|m| {
        let mut map = m.borrow_mut();
        *map.entry(key).or_insert_with(|| query_raw_device_kind(hdev))
    });
    RAW_MRU.with(|c| c.set((key, kind)));
    kind
}

fn mark_raw_device_remote(hdev: HANDLE) {
    let key = hdev.0 as isize;
    RAW_DEVS.with(|m| {
        m.borrow_mut().insert(key, DevKind::Remote);
    });
    RAW_MRU.with(|c| c.set((key, DevKind::Remote)));
}

fn handle_raw_input(lp: LPARAM) {
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let mut raw = RAWINPUT::default();
    let n = unsafe {
        GetRawInputData(
            HRAWINPUT(lp.0 as *mut _),
            RID_INPUT,
            Some((&mut raw as *mut RAWINPUT).cast()),
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if n == u32::MAX || (n as usize) < std::mem::size_of::<RAWINPUTHEADER>() {
        return;
    }
    let hdev = raw.header.hDevice;
    // hDevice == 0 是 SendInput 软件注入（含 kmlink 自身注入）：留给低级钩子按 dwExtraInfo/injected 处理，这里一律跳过
    if hdev.0.is_null() {
        return;
    }
    let mut kind = raw_device_kind(hdev);
    let now = tick();
    if raw.header.dwType == RIM_TYPEMOUSE.0 {
        let m = unsafe { raw.data.mouse };
        let abs = (m.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0) != 0;
        let btn = unsafe { m.Anonymous.Anonymous.usButtonFlags };
        if abs && kind != DevKind::Remote {
            // 物理鼠标永远只发相对位移；一旦某设备发过绝对坐标（未知远控驱动/触控屏/数位板），记住该句柄为远控类，
            // 避免它随后发出的普通相对点击误解除保护
            mark_raw_device_remote(hdev);
            kind = DevKind::Remote;
        }
        match kind {
            DevKind::Remote => {
                if abs || btn != 0 || m.lLastX != 0 || m.lLastY != 0 {
                    note_remote();
                    dispatch(|k, out| {
                        k.raw_remote(now, out);
                        Verdict::Pass
                    });
                }
            }
            DevKind::Physical => {
                if !REMOTE_GUARD.with(|c| c.get()) {
                    return;
                }
                if btn != 0 {
                    dispatch(|k, _| {
                        k.raw_physical_active();
                        Verdict::Pass
                    });
                } else if m.lLastX != 0 || m.lLastY != 0 {
                    let dist = (m.lLastX as i64).abs() + (m.lLastY as i64).abs();
                    dispatch(|k, _| {
                        k.raw_physical_move(dist, now);
                        Verdict::Pass
                    });
                }
            }
            DevKind::Neutral => {}
        }
    } else if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        let kb = unsafe { raw.data.keyboard };
        if kb.VKey == 0xFF {
            return;
        }
        match kind {
            DevKind::Remote => {
                note_remote();
                dispatch(|k, out| {
                    k.raw_remote(now, out);
                    Verdict::Pass
                });
            }
            DevKind::Physical => {
                if REMOTE_GUARD.with(|c| c.get()) && (kb.Flags & RI_KEY_BREAK as u16) == 0 {
                    dispatch(|k, _| {
                        k.raw_physical_active();
                        Verdict::Pass
                    });
                }
            }
            DevKind::Neutral => {}
        }
    }
}

unsafe extern "system" fn raw_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_INPUT => {
            handle_raw_input(lp);
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_INPUT_DEVICE_CHANGE => {
            let key = lp.0;
            RAW_DEVS.with(|m| {
                m.borrow_mut().remove(&key);
            });
            RAW_MRU.with(|c| {
                if c.get().0 == key {
                    c.set((0, DevKind::Neutral));
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

struct RawInputGuard {
    hwnd: HWND,
}

impl RawInputGuard {
    fn install() -> Option<Self> {
        unsafe {
            let hinst = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
            let class = w!("kmlink-raw-input");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(raw_wnd_proc),
                hInstance: hinst.unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                hinst,
                None,
            ) {
                Ok(h) => h,
                Err(e) => {
                    crate::log!("创建 Raw Input 窗口失败：{e}");
                    return None;
                }
            };
            let devs = [
                RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x02, // Mouse
                    dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                    hwndTarget: hwnd,
                },
                RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x06, // Keyboard
                    dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                    hwndTarget: hwnd,
                },
            ];
            if let Err(e) = RegisterRawInputDevices(&devs, std::mem::size_of::<RAWINPUTDEVICE>() as u32) {
                crate::log!("注册 Raw Input 失败：{e}");
                let _ = DestroyWindow(hwnd);
                return None;
            }
            Some(Self { hwnd })
        }
    }
}

impl Drop for RawInputGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        RAW_DEVS.with(|m| m.borrow_mut().clear());
        RAW_MRU.with(|c| c.set((0, DevKind::Neutral)));
    }
}

fn probe_key(vk: usize) -> bool {
    (unsafe { GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
}

#[derive(Default)]
struct Hooks {
    mouse: Option<HHOOK>,
    key: Option<HHOOK>,
}

impl Hooks {
    fn install(&mut self) {
        self.uninstall();
        // 看门狗拿“最后一次输入”和“最后一次钩子回调”比：刚装好时算作刚回调过，
        // 否则启动后（或重装后）第一次检查会拿装钩子之前的输入误判成钩子丢了
        LAST_HOOK.with(|c| c.set(tick()));
        unsafe {
            let hinst = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
            match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinst, 0) {
                Ok(h) => self.mouse = Some(h),
                Err(e) => crate::log!("安装鼠标钩子失败：{e}"),
            }
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), hinst, 0) {
                Ok(h) => self.key = Some(h),
                Err(e) => crate::log!("安装键盘钩子失败：{e}"),
            }
        }
        LAST_HOOK.with(|c| c.set(tick()));
    }

    fn uninstall(&mut self) {
        unsafe {
            if let Some(h) = self.mouse.take() {
                let _ = UnhookWindowsHookEx(h);
            }
            if let Some(h) = self.key.take() {
                let _ = UnhookWindowsHookEx(h);
            }
        }
    }
}

/// 在当前（主）线程运行，直到收到 ToInput::Quit。
/// 诊断开关：环境变量 KMLINK_TRACE=1。
pub static TRACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn run(hub: Arc<Hub>, rx: Receiver<ToInput>) {
    TRACE.store(std::env::var_os("KMLINK_TRACE").is_some_and(|v| v == "1"), Ordering::Relaxed);
    let mut msg = MSG::default();
    unsafe {
        // 先建好线程消息队列，PostThreadMessage 才能送达
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        if let Err(e) = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) {
            crate::log!("设置线程优先级失败：{e}");
        }
    }

    let cfg = hub.cfg();
    let (raw_desk, raw_dpis) = crate::sys::monitors_dpi();
    let (mine, _, hidden_mons, _) =
        crate::config::split_monitors_by_hidden(&raw_desk.monitors, &raw_dpis, &cfg.hidden_monitors);
    if hidden_mons.is_empty() {
        crate::log!("本机显示器：{:?}", mine.monitors);
    } else {
        crate::log!("本机活跃显示器：{:?}（已屏蔽 {} 块：{:?}）", mine.monitors, hidden_mons.len(), hidden_mons);
    }
    // epoch 从时间起步，重启后也不会和上一次重复
    let epoch = (crate::config::now_ms() / 1000) as u32;
    ST.with(|s| *s.borrow_mut() = Some(Kvm::new(mine, &cfg, epoch, Box::new(probe_key))));
    HUB.with(|h| *h.borrow_mut() = Some(hub.clone()));
    TID.with(|t| t.set(unsafe { GetCurrentThreadId() }));
    // 钩子回调里 push 不再分配
    OUT.with(|o| o.borrow_mut().reserve(16));
    DEFER.with(|d| d.borrow_mut().reserve(16));

    crate::cursor::start_worker();
    let raw_input = RawInputGuard::install();
    let initial_rdp = is_rdp_session();
    RDP_SESSION.store(initial_rdp, Ordering::Relaxed);
    dispatch(|k, out| {
        k.set_raw_enabled(raw_input.is_some());
        k.poll_rdp(initial_rdp, tick(), out);
        Verdict::Pass
    });
    let mut hooks = Hooks::default();
    hooks.install();
    let timer = unsafe { SetTimer(None, 0, TICK_MS, None) };
    if timer == 0 {
        crate::log!("看门狗定时器创建失败");
    }
    hub.set_input_tid(unsafe { GetCurrentThreadId() });

    let mut ticks: u32 = 0;
    let mut trips: u32 = 0;
    let mut lost_streak: u32 = 0;
    let mut false_alarms: u32 = 0;
    let mut last_refused: &'static str = "";
    let mut desk_was_ok = true;
    let mut remote_was = initial_rdp;
    let mut quitting = false;
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 == 0 || r.0 == -1 {
            break;
        }
        match msg.message {
            WM_APP_WAKE => {}
            WM_APP_DEFER => run_deferred(&hub),
            crate::cursor::WM_APP_HIDDEN => {
                let token = msg.wParam.0 as u32;
                let cur = cursor_pos();
                let now = tick();
                dispatch(|k, out| {
                    k.hidden(token, cur, now, out);
                    Verdict::Pass
                });
            }
            WM_TIMER => {
                ticks = ticks.wrapping_add(1);
                let desk_ok = crate::elev::input_desktop_default();
                if desk_ok != desk_was_ok {
                    desk_was_ok = desk_ok;
                    crate::log!("输入桌面{}", if desk_ok { "回到 Default" } else { "切走了（安全桌面/锁屏）" });
                }
                let rdp = is_rdp_session();
                RDP_SESSION.store(rdp, Ordering::Relaxed);
                let blocked = desk_ok && crate::elev::foreground_blocked();
                let now = tick();
                dispatch(|k, out| {
                    k.poll_rdp(rdp, now, out);
                    k.poll(blocked, desk_ok, now, out);
                    let remote_now = k.remote_blocked();
                    if remote_now != remote_was {
                        remote_was = remote_now;
                        crate::log!(
                            "{}",
                            if remote_now {
                                if rdp { "检测到远程桌面会话，已暂停跨屏与键盘转发" } else { "检测到远程控制输入，已暂停跨屏与键盘转发" }
                            } else {
                                "已切回本机物理键鼠，恢复跨屏与键盘转发"
                            }
                        );
                    }
                    if k.refused != last_refused {
                        if !k.refused.is_empty() {
                            crate::log!("顶在边上没跨过去：{}", k.refused);
                        }
                        last_refused = k.refused;
                    }
                    if let Some((loc, p)) = k.home_note.take() {
                        crate::log!("回到本机（input.rs:{}，对方光标 {},{}）", loc.line(), p.x, p.y);
                        if TRACE.load(Ordering::Relaxed) {
                            for t in &k.trace[..k.trace_n] {
                                crate::log!("  trace t={} pt={},{} cur={},{} parked={} vc.x={}", t.0, t.1, t.2, t.3, t.4, t.5, t.6);
                            }
                            k.trace_n = 0;
                        }
                    }
                    Verdict::Pass
                });
                if !desk_ok || blocked {
                    // 安全桌面 / 前台是管理员窗口：钩子本来就收不到输入，不算，之后也不把这段输入算进去
                    trips = 0;
                    LAST_HOOK.with(|c| c.set(tick()));
                } else if drive_watchdog() {
                    trips = 0;
                    lost_streak += 1;
                    if lost_streak == 1 || lost_streak % 30 == 0 {
                        crate::log!("驱动中钩子没反应、光标被挪离停放点：钩子被系统摘掉了（第 {lost_streak} 次），回到本机并重装");
                    }
                    hooks.install();
                } else if ticks % WATCHDOG_TICKS == 0 {
                    // 连续两次异常才算钩子丢了（避开空闲后第一次输入的竞态）
                    trips = if watchdog_tripped() { trips + 1 } else { 0 };
                    if trips >= 2 && hook_alive() {
                        // 钩子其实还在：那段输入来自钩子看不到的来源（触摸/笔/别的设备），不重装
                        trips = 0;
                        false_alarms += 1;
                        if false_alarms == 1 || false_alarms % 30 == 0 {
                            crate::log!("看门狗误报（第 {false_alarms} 次）：钩子还在，有钩子看不到的输入");
                        }
                        LAST_HOOK.with(|c| c.set(tick()));
                    } else if trips >= 2 {
                        trips = 0;
                        lost_streak += 1;
                        if lost_streak == 1 || lost_streak % 30 == 0 {
                            crate::log!("钩子似乎被系统摘掉了（第 {lost_streak} 次），重装");
                        }
                        dispatch(|k, out| {
                            k.hooks_lost(out);
                            Verdict::Pass
                        });
                        hooks.install();
                    } else if trips == 0 {
                        lost_streak = 0;
                    }
                }
            }
            _ => unsafe {
                DispatchMessageW(&msg);
            },
        }
        if !quitting {
            quitting = drain(&rx);
            if quitting {
                hooks.uninstall();
                unsafe { PostQuitMessage(0) };
            }
        }
    }

    hooks.uninstall();
    drop(raw_input);
    if timer != 0 {
        unsafe {
            let _ = KillTimer(None, timer);
        }
    }
    run_deferred(&hub);
    // 日志是后台线程写的：退出前尽量写完
    crate::log::flush(300);
    ST.with(|s| s.borrow_mut().take());
    HUB.with(|h| h.borrow_mut().take());
}

/// 处理所有待处理的 ToInput；收到 Quit 返回 true。
fn drain(rx: &Receiver<ToInput>) -> bool {
    while let Ok(m) = rx.try_recv() {
        let quit = matches!(m, ToInput::Quit);
        if let ToInput::LocalDesk(d) = &m {
            crate::log!("本机显示器变化：{:?}", d.monitors);
            // DPI/显示器变了：光标备份可能不再合适，下次恢复重新加载
            crate::cursor::invalidate();
        }
        let now = tick();
        dispatch(|k, out| {
            k.msg(m, now, out);
            Verdict::Pass
        });
        if quit {
            return true;
        }
    }
    false
}

/// 先让排队中的钩子调用跑完（PeekMessage 会处理发给本线程的钩子回调）。
fn flush_hook_calls() {
    let mut m = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
    }
}

/// 最后一次输入的时间（GetLastInputInfo）。
fn last_input_time() -> Option<u32> {
    let mut lii = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe { GetLastInputInfo(&mut lii) }.as_bool().then_some(lii.dwTime)
}

/// 驱动中（已停放）的看门狗：钩子丢了就回到本机，返回 true（调用方重装）。
fn drive_watchdog() -> bool {
    let parked = ST.with(|s| s.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|k| k.parked())));
    if !parked {
        return false;
    }
    flush_hook_calls();
    let cur = cursor_pos();
    let last_hook = LAST_HOOK.with(|c| c.get());
    let idle = tick().wrapping_sub(last_hook);
    let input_after = last_input_time().is_some_and(|t| since(t, last_hook) > INPUT_AFTER_HOOK_MS);
    let mut lost = false;
    dispatch(|k, out| {
        lost = k.hooks_check(cur, idle, input_after, out);
        Verdict::Pass
    });
    lost
}

/// 注入探针（1 像素移动 + 空键 vk 0xE8 的抬起），看两个钩子还收不收得到（收到就吞掉，光标不动、没有按键）。
/// 两个都收到才返回 true。最多等 100ms。钩子真丢了时漏到系统的只是 1 像素移动和一个没人用的键的抬起。
fn hook_alive() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT};
    PROBE_SEEN.store(false, Ordering::Relaxed);
    KEY_PROBE_SEEN.store(false, Ordering::Relaxed);
    let m = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx: 1, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: PROBE_MARK },
        },
    };
    let k = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(VK_MASK), wScan: 0, dwFlags: KEYEVENTF_KEYUP, time: 0, dwExtraInfo: PROBE_MARK },
        },
    };
    if unsafe { SendInput(&[m, k], std::mem::size_of::<INPUT>() as i32) } < 2 {
        return false;
    }
    let t0 = tick();
    loop {
        flush_hook_calls();
        if PROBE_SEEN.load(Ordering::Relaxed) && KEY_PROBE_SEEN.load(Ordering::Relaxed) {
            return true;
        }
        if tick().wrapping_sub(t0) > 100 {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// 有输入发生、但钩子 1 秒以上没被调用：钩子丢了。
fn watchdog_tripped() -> bool {
    flush_hook_calls();
    let Some(t) = last_input_time() else {
        return false;
    };
    let last_hook = LAST_HOOK.with(|c| c.get());
    since(t, last_hook) > 1000
}

// ───────────────────────── 测试 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect;
    use std::rc::Rc;

    const E0: u32 = 100;
    const PARK: Point = Point::new(960, 540);
    const EDGE: Point = Point::new(1919, 500);
    const LOCAL_ID: &str = "node-a";
    const PEER_B: &str = "peer-b";
    const PEER_C: &str = "peer-c";

    fn send_b(msg: Msg) -> Action {
        Action::SendTo { target: PEER_B.into(), msg }
    }

    fn send_to(target: &str, msg: Msg) -> Action {
        Action::SendTo { target: target.into(), msg }
    }

    fn move_b(epoch: u32, seq: u32, x: i32, y: i32) -> Action {
        Action::Move { target: PEER_B.into(), epoch, seq, x, y }
    }

    fn peer_up(id: &str, desk: Desk, caps: u32) -> ToInput {
        ToInput::PeerUp { node_id: id.into(), name: id.into(), desk, caps }
    }

    fn peer_up_b(desk: Desk, caps: u32) -> ToInput {
        peer_up(PEER_B, desk, caps)
    }

    fn peer_down_b() -> ToInput {
        ToInput::PeerDown { node_id: PEER_B.into() }
    }

    fn yield_b(epoch: u32) -> ToInput {
        ToInput::Yield { node_id: PEER_B.into(), epoch }
    }

    fn active_b(epoch: u32) -> ToInput {
        ToInput::PeerActive { node_id: PEER_B.into(), epoch }
    }

    fn driven_b(active: bool) -> ToInput {
        ToInput::Driven { active, node_id: if active { Some(PEER_B.into()) } else { None } }
    }

    fn kbd_in_b(active: bool) -> ToInput {
        ToInput::KbdIn { active, node_id: if active { Some(PEER_B.into()) } else { None } }
    }

    fn stale_b() -> ToInput {
        ToInput::PeerStale { node_id: PEER_B.into() }
    }

    fn go_home() -> ToInput {
        ToInput::GoHome { node_id: None }
    }

    fn base_cfg() -> Config {
        let mut cfg = Config::default();
        cfg.node_id = LOCAL_ID.into();
        cfg
    }

    struct T {
        k: Kvm,
        held: Rc<RefCell<[bool; 256]>>,
        /// probe 被调用的次数
        probes: Rc<Cell<u32>>,
        t: u32,
    }

    fn desk() -> Desk {
        Desk::new(vec![Rect::new(0, 0, 1920, 1080)])
    }

    fn setup() -> T {
        let held = Rc::new(RefCell::new([false; 256]));
        let probes = Rc::new(Cell::new(0));
        let (h2, p2) = (held.clone(), probes.clone());
        let cfg = base_cfg(); // 对方在右侧，热键 Scroll Lock
        let probe = move |vk: usize| {
            p2.set(p2.get() + 1);
            h2.borrow()[vk]
        };
        let mut k = Kvm::new(desk(), &cfg, E0, Box::new(probe));
        let mut out = vec![];
        k.msg(peer_up_b(desk(), 0), 0, &mut out);
        assert!(out.is_empty());
        T { k, held, probes, t: 1000 }
    }

    impl T {
        fn mv(&mut self, x: i32, y: i32) -> (Verdict, Vec<Action>) {
            self.t += 8;
            self.mouse(MouseKind::Move, Point::new(x, y), false)
        }
        fn mouse(&mut self, kind: MouseKind, pt: Point, injected: bool) -> (Verdict, Vec<Action>) {
            self.mouse_cur(kind, pt, PARK, injected)
        }
        /// cur：回调时的真实光标位置（默认在停放点）
        fn mouse_cur(&mut self, kind: MouseKind, pt: Point, cur: Point, injected: bool) -> (Verdict, Vec<Action>) {
            let mut out = vec![];
            let v = self.k.mouse(MouseEv { kind, pt, cur: Some(cur), time: self.t, injected }, &mut out);
            (v, out)
        }
        fn poll(&mut self, blocked: bool, desk_ok: bool) -> Vec<Action> {
            let mut out = vec![];
            self.k.poll(blocked, desk_ok, self.t, &mut out);
            out
        }
        fn rel(&mut self, dx: i32, dy: i32) -> (Verdict, Vec<Action>) {
            self.t += 100; // 远离停放时间，避开旧坐标过滤
            self.mouse(MouseKind::Move, Point::new(PARK.x + dx, PARK.y + dy), false)
        }
        fn key(&mut self, vk: u32, down: bool) -> (Verdict, Vec<Action>) {
            self.t += 8;
            let mut out = vec![];
            let ev = KeyEv { vk, scan: 0x10, ext: false, down, time: self.t, injected: false, fake: false };
            let v = self.k.key(ev, &mut out);
            (v, out)
        }
        fn msg(&mut self, m: ToInput) -> Vec<Action> {
            let mut out = vec![];
            self.k.msg(m, self.t, &mut out);
            out
        }
        fn hidden(&mut self, token: u32, cur: Point) -> Vec<Action> {
            self.t += 1;
            let mut out = vec![];
            self.k.hidden(token, Some(cur), self.t, &mut out);
            out
        }
        fn hooks_check(&mut self, cur: Point, idle: u32, input_after: bool) -> (bool, Vec<Action>) {
            let mut out = vec![];
            let lost = self.k.hooks_check(Some(cur), idle, input_after, &mut out);
            (lost, out)
        }
        /// 跨到右边（还没停放）。
        fn cross_unparked(&mut self) {
            // 先离开边缘（回来/被控结束后要重新就绪）
            assert_eq!(self.mv(1000, 500).0, Verdict::Pass);
            let (v, out) = self.mv(EDGE.x, EDGE.y);
            assert_eq!(v, Verdict::Swallow);
            let e = self.k.epoch;
            assert_eq!(
                out,
                vec![
                    send_b(Msg::Enter { epoch: e, x: 0, y: 500, prev: 0 }),
                    Action::HideCursor(e),
                    Action::Driving(Some(PEER_B.into())),
                ]
            );
            assert!(self.k.driving());
            assert!(!self.k.parked());
        }
        /// 跨到右边，光标线程隐藏完后停放。
        fn cross(&mut self) {
            self.cross_unparked();
            let e = self.k.epoch;
            assert_eq!(self.hidden(e, EDGE), vec![Action::SetCursor(PARK)]);
            assert!(self.k.parked());
        }
    }

    fn home_actions(epoch: u32, land: Point) -> Vec<Action> {
        vec![send_b(Msg::Leave { epoch }), Action::SetCursor(land), Action::ShowCursor, Action::Driving(None)]
    }

    /// 用户自己跨回本机（推回边、热键）：回家 + 马上提示“键盘”。
    fn back_actions(epoch: u32, land: Point) -> Vec<Action> {
        let mut v = home_actions(epoch, land);
        v.push(Action::KbdHere);
        v
    }

    #[test]
    fn cross_right_edge_enters_and_parks() {
        let mut t = setup();
        assert_eq!(t.mv(1000, 500), (Verdict::Pass, vec![]));
        t.cross();
        assert_eq!(t.k.epoch, E0 + 1);
    }

    #[test]
    fn cross_with_unclamped_point() {
        let mut t = setup();
        let (v, out) = t.mv(1925, 500);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out[0], send_b(Msg::Enter { epoch: E0 + 1, x: 0, y: 500, prev: 0 }));
    }

    #[test]
    fn crossing_hides_first_then_parks() {
        let mut t = setup();
        t.cross_unparked();
        let e = t.k.epoch;
        // 还没隐藏完：光标仍在出口点，位移按真实光标位置算，照常转发
        let (v, out) = t.mouse_cur(MouseKind::Move, Point::new(1925, 500), EDGE, false);
        assert_eq!((v, out), (Verdict::Swallow, vec![move_b(e, 1, 6, 500)]));
        // 别的轮次的通知不管
        assert!(t.hidden(e.wrapping_sub(1), EDGE).is_empty());
        // 隐藏完：停放，只停一次
        assert_eq!(t.hidden(e, EDGE), vec![Action::SetCursor(PARK)]);
        assert!(t.hidden(e, EDGE).is_empty());
        // 停放前算好坐标的事件（离出口点更近）：丢弃
        t.t += 2;
        assert_eq!(t.mouse(MouseKind::Move, Point::new(1921, 500), false), (Verdict::Swallow, vec![]));
        // 快速甩动：位移很大但离停放点更近，照常转发（旧逻辑会吞掉）
        let (_, out) = t.mouse(MouseKind::Move, Point::new(PARK.x + 400, PARK.y), false);
        assert_eq!(out, vec![move_b(e, 2, 406, 500)]);
        // 停放点附近的小移动照常
        let (_, out) = t.mouse(MouseKind::Move, Point::new(PARK.x + 4, PARK.y), false);
        assert_eq!(out, vec![move_b(e, 3, 410, 500)]);
        // 回家后再收到通知：不停放
        t.key(0x91, true);
        assert!(t.hidden(e, EDGE).is_empty());
    }

    #[test]
    fn park_fallback_when_hide_is_slow() {
        let mut t = setup();
        t.cross_unparked();
        let e = t.k.epoch;
        t.t += 50;
        let (_, out) = t.mouse_cur(MouseKind::Move, Point::new(1922, 500), EDGE, false);
        assert_eq!(out, vec![Action::SetCursor(PARK), move_b(e, 1, 3, 500)]);
        assert!(t.k.parked());
        // 钩子里同步停放，不做旧坐标过滤
        t.t += 1;
        let (_, out) = t.mouse(MouseKind::Move, Point::new(PARK.x + 2, PARK.y), false);
        assert_eq!(out, vec![move_b(e, 2, 5, 500)]);
        // 迟到的通知：已经停放了，不再停
        assert!(t.hidden(e, PARK).is_empty());
    }

    #[test]
    fn moves_send_increasing_seq() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        assert_eq!(t.rel(10, 0), (Verdict::Swallow, vec![move_b(e, 1, 10, 500)]));
        assert_eq!(t.rel(5, 3), (Verdict::Swallow, vec![move_b(e, 2, 15, 503)]));
        // 停放点本身（零位移）不发
        assert_eq!(t.rel(0, 0), (Verdict::Swallow, vec![]));
        // 下一次跨屏：seq 重新开始
        t.rel(-100, 0);
        assert!(!t.k.driving());
        t.cross();
        assert_eq!(t.rel(1, 0), (Verdict::Swallow, vec![move_b(e + 1, 1, 1, 500)]));
    }

    #[test]
    fn return_via_virtual_cursor() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        t.rel(3, 0); // (3, 500)
        let (v, out) = t.rel(-10, 4);
        assert_eq!(v, Verdict::Swallow);
        // 回到 (1919, 504)，往内挪一像素
        assert_eq!(out, back_actions(e, Point::new(1918, 504)));
        assert!(!t.k.driving());
        // 回来后，本机移动放行
        assert_eq!(t.mv(1900, 504), (Verdict::Pass, vec![]));
    }

    #[test]
    fn keys_held_at_crossing_pass_on_key_up() {
        let mut t = setup();
        t.held.borrow_mut()[0xA0] = true; // LShift
        t.cross();
        // 自动重复：吞掉，不转发
        assert_eq!(t.key(0xA0, true), (Verdict::Swallow, vec![]));
        // 抬起：放行给本机，不转发
        assert_eq!(t.key(0xA0, false), (Verdict::Pass, vec![]));
        // 之后再按：正常转发
        let e = t.k.epoch;
        assert_eq!(
            t.key(0xA0, true),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: 0xA0, down: true })])
        );
    }

    #[test]
    fn forwarded_keys_held_at_return_swallow_local_up() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        let (v, out) = t.key(0x41, true);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: 0x41, down: true })]);
        t.key(0x42, true);
        t.key(0x42, false); // B 已经抬起
        t.rel(-100, 0); // 回到本机
        assert!(!t.k.driving());
        assert_eq!(t.key(0x41, false), (Verdict::Swallow, vec![]));
        assert_eq!(t.key(0x42, false), (Verdict::Pass, vec![]));
        // 只吞一次
        assert_eq!(t.key(0x41, true), (Verdict::Pass, vec![]));
        assert_eq!(t.key(0x41, false), (Verdict::Pass, vec![]));
    }

    #[test]
    fn forwarded_alt_autorepeat_at_home_is_masked() {
        let mut t = setup();
        t.cross();
        t.key(0xA4, true); // LAlt 转发给对方
        t.rel(-100, 0); // Alt 还按着就回到本机
        assert!(!t.k.driving());
        // 自动重复的按下放行给本机；之后的抬起改为掩码键 + 抬起
        assert_eq!(t.key(0xA4, true), (Verdict::Pass, vec![]));
        assert_eq!(t.key(0xA4, false), (Verdict::Swallow, vec![Action::Mask { vk: 0xA4, scan: 0x10, ext: false }]));
        // 普通键不需要
        t.cross();
        t.key(0x41, true);
        t.rel(-100, 0);
        assert_eq!(t.key(0x41, true), (Verdict::Pass, vec![]));
        assert_eq!(t.key(0x41, false), (Verdict::Pass, vec![]));
    }

    #[test]
    fn forwarded_buttons_held_at_return_swallow_local_up() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        t.rel(50, 0);
        let (v, out) = t.mouse(MouseKind::Button(Button::Left, true), PARK, false);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out, vec![send_b(Msg::Button { epoch: e, x: 50, y: 500, button: Button::Left, down: true })]);
        let (_, out) = t.mouse(MouseKind::Wheel { delta: -120, horizontal: false }, PARK, false);
        assert_eq!(out, vec![send_b(Msg::Wheel { epoch: e, x: 50, y: 500, delta: -120, horizontal: false })]);
        t.key(0x91, true); // 热键回家
        assert!(!t.k.driving());
        assert_eq!(t.mouse(MouseKind::Button(Button::Left, false), PARK, false), (Verdict::Swallow, vec![]));
        assert_eq!(t.mouse(MouseKind::Button(Button::Left, true), PARK, false), (Verdict::Pass, vec![]));
    }

    #[test]
    fn hotkey_at_home_toggles_pause() {
        let mut t = setup();
        assert_eq!(t.key(0x91, true), (Verdict::Swallow, vec![Action::Paused(true)]));
        assert_eq!(t.key(0x91, true), (Verdict::Swallow, vec![])); // 自动重复不再切换
        assert_eq!(t.key(0x91, false), (Verdict::Swallow, vec![]));
        // 暂停时不跨屏
        assert_eq!(t.mv(1919, 500), (Verdict::Pass, vec![]));
        assert_eq!(t.key(0x91, true), (Verdict::Swallow, vec![Action::Paused(false)]));
        t.key(0x91, false);
        t.cross();
    }

    #[test]
    fn hotkey_while_driving_returns_to_exit() {
        let mut t = setup();
        t.mv(1919, 300);
        assert!(t.k.driving());
        let e = t.k.epoch;
        t.rel(400, 200);
        let (v, out) = t.key(0x91, true);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out, back_actions(e, Point::new(1918, 300)));
        // 热键的自动重复和抬起：吞掉，也不切换暂停
        assert_eq!(t.key(0x91, true), (Verdict::Swallow, vec![]));
        assert_eq!(t.key(0x91, false), (Verdict::Swallow, vec![]));
        assert!(!t.k.paused);
    }

    #[test]
    fn peer_down_while_driving_returns_home() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        t.rel(100, 100);
        assert_eq!(t.msg(peer_down_b()), home_actions(e, Point::new(1918, 500)));
        assert!(!t.k.driving());
        // 没有对方：不再跨屏
        assert_eq!(t.mv(1919, 500), (Verdict::Pass, vec![]));
    }

    #[test]
    fn yield_go_home_pause_and_quit_return_home() {
        for m in [yield_b(0), go_home(), ToInput::Pause(true), ToInput::Quit, driven_b(true)] {
            let mut t = setup();
            t.cross();
            let out = t.msg(m);
            assert_eq!(out[0], send_b(Msg::Leave { epoch: t.k.epoch }));
            assert!(!t.k.driving());
        }
        // 不在驱动时 Yield / GoHome 什么都不做
        let mut t = setup();
        assert!(t.msg(yield_b(0)).is_empty());
        assert!(t.msg(go_home()).is_empty());
    }

    #[test]
    fn yield_only_for_current_epoch() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        // 上一轮晚到的 Yield：不理
        assert!(t.msg(yield_b(e - 1)).is_empty());
        assert!(t.msg(yield_b(e + 1)).is_empty());
        assert!(t.k.driving());
        assert_eq!(t.msg(yield_b(e)), home_actions(e, Point::new(1918, 500)));
    }

    #[test]
    fn no_crossing_soon_after_yield() {
        let mut t = setup();
        t.cross();
        t.msg(yield_b(0));
        assert!(!t.k.driving());
        // 1.5 秒内：离开边再回来也不跨
        assert_eq!(t.mv(1000, 500), (Verdict::Pass, vec![]));
        assert_eq!(t.mv(1919, 500), (Verdict::Pass, vec![]));
        t.t += 1400;
        assert_eq!(t.mv(1919, 501), (Verdict::Pass, vec![]));
        // 过了 1.5 秒：可以
        t.t += 100;
        t.cross();
        // 热键/虚拟光标回来不算 Yield：立刻可以再跨
        t.key(0x91, true);
        t.key(0x91, false);
        t.cross();
    }

    #[test]
    fn no_crossing_while_button_held() {
        let mut t = setup();
        t.held.borrow_mut()[0x01] = true;
        assert_eq!(t.mv(1919, 500), (Verdict::Pass, vec![]));
        t.held.borrow_mut()[0x01] = false;
        t.cross();
    }

    #[test]
    fn refused_crossing_probes_few_keys() {
        let mut t = setup();
        // 不在边上：一个键都不查
        t.mv(1000, 500);
        assert_eq!(t.probes.get(), 0);
        // 前台是管理员窗口：先拒绝，不查键
        t.poll(true, true);
        t.mv(1919, 500);
        assert_eq!(t.probes.get(), 0);
        t.poll(false, true);
        // 拖动中：只查鼠标键
        t.held.borrow_mut()[0x02] = true;
        t.mv(1919, 501);
        assert!(t.probes.get() <= 5, "{}", t.probes.get());
        t.held.borrow_mut()[0x02] = false;
        // 真要跨屏：扫全部键（每个键查一次）
        t.probes.set(0);
        t.mv(1919, 502);
        assert!(t.k.driving());
        assert_eq!(t.probes.get(), 255);
    }

    #[test]
    fn no_crossing_when_paused_no_peer_or_empty_desk() {
        let mut t = setup();
        t.msg(ToInput::Pause(true));
        assert_eq!(t.mv(1919, 500), (Verdict::Pass, vec![]));
        t.msg(ToInput::Pause(false));

        t.msg(peer_down_b());
        assert_eq!(t.mv(1919, 500), (Verdict::Pass, vec![]));

        t.msg(peer_up_b(Desk::default(), 0));
        assert_eq!(t.mv(1919, 500), (Verdict::Pass, vec![]));

        t.msg(peer_up_b(desk(), 0));
        t.cross();
    }

    #[test]
    fn driven_physical_input_does_not_yield_and_remote_still_yields() {
        // Issue #2：被控时本机物理鼠标大位移、点击、滚轮、键盘按键全部放行，绝不发 Yield / Active；
        // 且无论 kbd_follow 或 share.keyboard 开/关都保持共存，不踢回控制端。
        for (kbd_on, follow) in [(true, false), (true, true), (false, false)] {
            let mut t = setup_follow();
            t.msg(ToInput::Config(share_cfg(true, kbd_on, follow)));
            t.msg(driven_b(true));
            // 物理鼠标大位移 / 推边：放行，不跨屏，不 Yield，不 Active
            let (v, out) = t.mouse_cur(MouseKind::Move, Point::new(1919, 500), Point::new(1500, 500), false);
            assert_eq!((v, out), (Verdict::Pass, vec![]));
            t.t += 400;
            assert_eq!(t.mouse(MouseKind::Button(Button::Left, true), PARK, false), (Verdict::Pass, vec![]));
            t.t += 400;
            assert_eq!(t.mouse(MouseKind::Wheel { delta: 120, horizontal: false }, PARK, false), (Verdict::Pass, vec![]));
            t.t += 400;
            assert_eq!(t.key(0x41, true), (Verdict::Pass, vec![]));
            assert_eq!(t.key(0x41, false), (Verdict::Pass, vec![]));
        }

        // 别的远控软件注入（SendInput）：极小抖动（≤ 4px）不算；真实远控位移/点击仍发纯 Yield（保护远控软件）
        let mut t = setup();
        t.msg(driven_b(true));
        t.t += 400;
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(501, 500), Point::new(500, 500), true), (Verdict::Pass, vec![]));
        assert_eq!(
            t.mouse_cur(MouseKind::Move, Point::new(10, 10), Point::new(500, 500), true),
            (Verdict::Pass, vec![Action::Yield])
        );
        t.t += 400;
        assert_eq!(t.mouse(MouseKind::Button(Button::Left, true), PARK, true), (Verdict::Pass, vec![Action::Yield]));
        // 物理点击解除 remote_guard 后，本机继续移动依然不 Yield
        t.t += 400;
        t.k.raw_physical_active();
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(400, 400), Point::new(100, 100), false), (Verdict::Pass, vec![]));
        t.msg(driven_b(false));
        t.cross();
    }

    #[test]
    fn fake_ctrl_and_packet_not_forwarded() {
        let mut t = setup();
        t.cross();
        let mut out = vec![];
        let ev = KeyEv { vk: 0xA2, scan: 0x1D, ext: false, down: true, time: 5000, injected: false, fake: true };
        assert_eq!(t.k.key(ev, &mut out), Verdict::Swallow);
        assert_eq!(t.key(VK_PACKET, true), (Verdict::Swallow, vec![]));
        assert!(out.is_empty());
        // 在本机时假 LCtrl 放行
        t.msg(yield_b(0));
        assert_eq!(t.k.key(ev, &mut out), Verdict::Pass);
    }

    #[test]
    fn local_desk_change_while_driving_reparks() {
        let mut t = setup();
        t.cross();
        let d2 = Desk::new(vec![Rect::new(0, 0, 2560, 1440)]);
        assert_eq!(t.msg(ToInput::LocalDesk(d2)), vec![Action::SetCursor(Point::new(1280, 720))]);
        // 回调外停放：之后紧跟着的、还是旧停放点坐标的事件丢掉
        t.t += 1;
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(962, 540), Point::new(1280, 720), false).1, vec![]);
    }

    #[test]
    fn scan_code_mapping() {
        assert_eq!(scan_of(0x41, 0x1E, false, || unreachable!()), (0x1E, false));
        assert_eq!(scan_of(0x41, 0x21D, false, || unreachable!()), (0x1D, false));
        assert_eq!(scan_of(0x2E, 0, false, || 0xE053), (0x53, true));
        assert_eq!(scan_of(0x41, 0, false, || 0x1E), (0x1E, false));
        assert_eq!(scan_of(VK_PAUSE, 0x45, false, || unreachable!()), (0, false));
    }

    #[test]
    fn no_rearm_until_cursor_leaves_edge() {
        let mut t = setup();
        t.cross();
        t.rel(3, 0);
        t.rel(-10, 0); // 回到本机
        assert!(!t.k.driving());
        // 还贴在边上（沿边移动、往外只推一点）：不跨
        t.t += 8;
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(1919, 500), Point::new(1918, 500), false), (Verdict::Pass, vec![]));
        t.t += 8;
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(1920, 520), Point::new(1919, 519), false), (Verdict::Pass, vec![]));
        // 离开过边以后才跨
        t.t += 8;
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(1918, 520), Point::new(1919, 520), false), (Verdict::Pass, vec![]));
        t.t += 8;
        let (v, _) = t.mouse_cur(MouseKind::Move, Point::new(1920, 520), Point::new(1918, 520), false);
        assert_eq!(v, Verdict::Swallow);
        assert!(t.k.driving());

        // 热键回来也一样
        t.key(0x91, true);
        t.key(0x91, false);
        t.t += 8;
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(1925, 520), Point::new(1919, 520), false), (Verdict::Pass, vec![]));
    }

    #[test]
    fn rearm_by_pushing_or_waiting_at_edge() {
        let mut t = setup();
        let edge = |t: &mut T, dx: i32| {
            t.t += 8;
            t.mouse_cur(MouseKind::Move, Point::new(1919 + dx, 500), Point::new(1919, 500), false).0
        };
        // 刚回来又想马上过去：贴着边继续往外推够 REARM_PUSH_PX 就过去，不用先往回挪
        t.cross();
        t.rel(-10, 0);
        assert!(!t.k.driving());
        assert_eq!(edge(&mut t, 6), Verdict::Pass);
        assert_eq!(edge(&mut t, 6), Verdict::Pass);
        assert_eq!(edge(&mut t, 6), Verdict::Pass);
        assert_eq!(edge(&mut t, 6), Verdict::Swallow);
        assert!(t.k.driving());

        // 停在边上过了 REARM_MS：往外推一下就过去
        t.rel(-10, 0);
        assert!(!t.k.driving());
        assert_eq!(edge(&mut t, 1), Verdict::Pass);
        t.t += REARM_MS as u32;
        assert_eq!(edge(&mut t, 0), Verdict::Pass); // 没往外推：不过去
        assert_eq!(edge(&mut t, 1), Verdict::Swallow);
        assert!(t.k.driving());
    }

    #[test]
    fn driven_end_disarms_crossing() {
        let mut t = setup();
        t.msg(driven_b(true));
        t.msg(driven_b(false));
        // 对方放手时光标停在共用的边上：小动一下不能把本机扔过去
        t.t += 8;
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(1919, 500), Point::new(1919, 499), false), (Verdict::Pass, vec![]));
        t.t += 8;
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(1920, 501), Point::new(1919, 500), false), (Verdict::Pass, vec![]));
        t.cross();
    }

    #[test]
    fn foreground_blocked_refuses_crossing() {
        let mut t = setup();
        assert!(t.poll(true, true).is_empty());
        let warn = Action::Error { msg: FG_BLOCKED_MSG, on: true };
        assert_eq!(t.mv(1919, 500), (Verdict::Pass, vec![warn.clone()]));
        // 只提示一次
        assert_eq!(t.mv(1919, 501), (Verdict::Pass, vec![]));
        assert!(!t.k.driving());
        // 前台换回普通窗口：清掉提示，可以跨
        assert_eq!(t.poll(false, true), vec![Action::Error { msg: FG_BLOCKED_MSG, on: false }]);
        t.cross();
        // 驱动中前台变成管理员窗口：立刻回来并提示
        let e = t.k.epoch;
        let mut want = home_actions(e, Point::new(1918, 500));
        want.push(warn);
        assert_eq!(t.poll(true, true), want);
        assert!(!t.k.driving());
    }

    #[test]
    fn desktop_switch_returns_home_and_restores_after() {
        let mut t = setup();
        t.cross();
        assert!(t.poll(false, true).is_empty());
        let e = t.k.epoch;
        assert_eq!(t.poll(false, false), home_actions(e, Point::new(1918, 500)));
        assert!(!t.k.driving());
        assert!(t.poll(false, false).is_empty());
        // 切回 Default：再停一次落点、补一次显示
        assert_eq!(t.poll(false, true), vec![Action::SetCursor(Point::new(1918, 500)), Action::ShowCursor]);
        assert!(t.poll(false, true).is_empty());
        // 不在驱动时切走再切回：什么都不做
        assert!(t.poll(false, false).is_empty());
        assert!(t.poll(false, true).is_empty());
    }

    #[test]
    fn desktop_switch_clears_hotkey_held() {
        let mut t = setup();
        assert_eq!(t.key(0x91, true), (Verdict::Swallow, vec![Action::Paused(true)]));
        // 热键的抬起落在安全桌面上，钩子没看到
        t.poll(false, false);
        t.poll(false, true);
        assert_eq!(t.key(0x91, true), (Verdict::Swallow, vec![Action::Paused(false)]));
    }

    #[test]
    fn watchdog_detects_lost_hooks_while_driving() {
        let mut t = setup();
        // 不在驱动：不判
        assert_eq!(t.hooks_check(Point::new(100, 100), 5000, true), (false, vec![]));
        t.cross_unparked();
        // 还没停放（光标本来就在出口点）：不判
        assert_eq!(t.hooks_check(Point::new(100, 100), 5000, true), (false, vec![]));
        let e = t.k.epoch;
        t.hidden(e, EDGE);
        // 光标在停放点附近：正常
        assert_eq!(t.hooks_check(Point::new(PARK.x + 30, PARK.y), 5000, true), (false, vec![]));
        // 钩子刚被调用过：正常（马上会重新停放）
        assert_eq!(t.hooks_check(Point::new(100, 100), 200, true), (false, vec![]));
        // 钩子之后没有输入：是别的程序挪了光标，不是钩子丢了
        assert_eq!(t.hooks_check(Point::new(100, 100), 5000, false), (false, vec![]));
        assert!(t.k.driving());
        // 有输入、钩子没动静、光标被挪走：一次就判定，回到本机
        assert_eq!(t.hooks_check(Point::new(100, 100), 300, true), (true, home_actions(e, Point::new(1918, 500))));
        assert!(!t.k.driving());
    }

    #[test]
    fn no_return_while_remote_button_held() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        t.rel(50, 0); // (50, 500)
        t.mouse(MouseKind::Button(Button::Left, true), PARK, false);
        // 拖向本机那条边：贴边停住，不回来
        assert_eq!(t.rel(-100, 0), (Verdict::Swallow, vec![move_b(e, 2, 0, 500)]));
        assert!(t.k.driving());
        // 沿边仍可移动
        assert_eq!(t.rel(-5, 10), (Verdict::Swallow, vec![move_b(e, 3, 0, 510)]));
        assert!(t.k.driving());
        // 松开后再推就回来
        t.mouse(MouseKind::Button(Button::Left, false), PARK, false);
        let (_, out) = t.rel(-5, 0);
        assert_eq!(out, back_actions(e, Point::new(1918, 510)));
    }

    #[test]
    fn delta_measured_from_real_cursor_and_reparks() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        t.t += 100;
        // 别的程序把光标挪到 (100, 100)：位移按真实位置算，并在钩子里重新停放
        let (v, out) = t.mouse_cur(MouseKind::Move, Point::new(103, 100), Point::new(100, 100), false);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out, vec![Action::SetCursor(PARK), move_b(e, 1, 3, 500)]);
        // 钩子里同步停放后，下一个事件就是按停放点算的
        t.t += 2;
        assert_eq!(
            t.mouse(MouseKind::Move, Point::new(PARK.x + 2, PARK.y), false),
            (Verdict::Swallow, vec![move_b(e, 2, 5, 500)])
        );
        // 光标停不回去（ClipCursor）：50ms 内不反复停放，位移仍正确
        t.t += 2;
        let (_, out) = t.mouse_cur(MouseKind::Move, Point::new(101, 100), Point::new(100, 100), false);
        assert_eq!(out, vec![move_b(e, 3, 6, 500)]);
        // 过了一阵仍在 (100, 100)：再停放一次
        t.t += 60;
        let (_, out) = t.mouse_cur(MouseKind::Move, Point::new(101, 101), Point::new(100, 100), false);
        assert_eq!(out, vec![Action::SetCursor(PARK), move_b(e, 4, 7, 501)]);
    }

    #[test]
    fn alt_held_at_crossing_masked_after_forwarding() {
        // 没转发过东西：Alt 抬起照常放行
        let mut t = setup();
        t.held.borrow_mut()[0xA4] = true;
        t.cross();
        assert_eq!(t.key(0xA4, false), (Verdict::Pass, vec![]));

        // 转发过按键：抬起吞掉，改为注入掩码键 + 抬起
        let mut t = setup();
        t.held.borrow_mut()[0xA4] = true;
        t.cross();
        t.key(0x41, true);
        t.key(0x41, false);
        assert_eq!(t.key(0xA4, false), (Verdict::Swallow, vec![Action::Mask { vk: 0xA4, scan: 0x10, ext: false }]));
        // Shift 不需要
        let mut t = setup();
        t.held.borrow_mut()[0xA0] = true;
        t.cross();
        t.key(0x41, true);
        assert_eq!(t.key(0xA0, false), (Verdict::Pass, vec![]));
    }

    #[test]
    fn win_held_through_return_masked_at_home() {
        let mut t = setup();
        t.held.borrow_mut()[0x5B] = true;
        t.cross();
        t.mouse(MouseKind::Wheel { delta: 120, horizontal: false }, PARK, false);
        t.key(0x91, true); // 热键回家，Win 还按着
        t.key(0x91, false);
        assert!(!t.k.driving());
        // 自动重复的按下放行，不取消防菜单
        assert_eq!(t.key(0x5B, true), (Verdict::Pass, vec![]));
        assert_eq!(t.key(0x5B, false), (Verdict::Swallow, vec![Action::Mask { vk: 0x5B, scan: 0x10, ext: false }]));
        // 只处理一次
        assert_eq!(t.key(0x5B, true), (Verdict::Pass, vec![]));
        assert_eq!(t.key(0x5B, false), (Verdict::Pass, vec![]));
    }

    // ───── 键盘跟随 ─────

    /// 开了键盘跟随、对方也支持（caps 带 CAP_KBD）。时间离起点远一点，避开各种“刚刚”。
    fn setup_follow() -> T {
        let mut t = setup();
        let mut cfg = base_cfg();
        cfg.input.kbd_follow = true;
        t.msg(ToInput::Config(Box::new(cfg)));
        t.msg(peer_up_b(desk(), crate::proto::CAP_KBD));
        t.t += 5000;
        t
    }

    fn kbd_enter_to(target: &str, epoch: u32) -> Vec<Action> {
        vec![send_to(target, Msg::KbdEnter { epoch, prev: 0 }), Action::KbdOut(Some(target.into()))]
    }

    fn kbd_enter(epoch: u32) -> Vec<Action> {
        kbd_enter_to(PEER_B, epoch)
    }

    fn kbd_leave_to(target: &str, epoch: u32) -> Vec<Action> {
        vec![send_to(target, Msg::KbdLeave { epoch }), Action::KbdOut(None)]
    }

    fn kbd_leave(epoch: u32) -> Vec<Action> {
        kbd_leave_to(PEER_B, epoch)
    }

    impl T {
        /// 本机鼠标在本机移动一段（远离跨屏那条边）：位移 = |dx| + |dy|。
        fn local_move(&mut self, dx: i32) -> (Verdict, Vec<Action>) {
            self.t += 8;
            let cur = Point::new(800, 500);
            self.mouse_cur(MouseKind::Move, Point::new(800 + dx, 500), cur, false)
        }
        /// 对方鼠标在用，本机开始只转发键盘（断言开始了），返回这一轮的 epoch。
        fn start_kbd(&mut self) -> u32 {
            let e = self.k.epoch + 1;
            assert_eq!(self.msg(active_b(0)), kbd_enter(e));
            assert!(self.k.kbd_out());
            e
        }
    }

    #[test]
    fn peer_active_starts_kbd_forward_and_local_mouse_reclaims() {
        let mut t = setup_follow();
        let e = t.start_kbd();
        // 键盘打到对方，光标照常在本机（不隐藏、不停放）
        assert_eq!(
            t.key(0x41, true),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: 0x41, down: true })])
        );
        t.key(0x41, false);
        // 本机鼠标小动（累计 ≤ 24 像素）：照常放行，不收回
        assert_eq!(t.local_move(10), (Verdict::Pass, vec![]));
        assert_eq!(t.local_move(10), (Verdict::Pass, vec![]));
        assert!(t.k.kbd_out());
        // 累计超过 24：收回并告诉对方本机鼠标在用（“键盘”提示等对方的键盘跟过来再弹）
        let (v, out) = t.local_move(10);
        assert_eq!(v, Verdict::Pass);
        let mut want = kbd_leave(e);
        want.push(Action::Active);
        assert_eq!(out, want);
        assert!(!t.k.kbd_out());
        // 打字时不再弹
        assert_eq!(t.key(0x42, true), (Verdict::Pass, vec![]));
    }

    #[test]
    fn click_reclaims_immediately_and_active_is_rate_limited() {
        let mut t = setup_follow();
        let e = t.start_kbd();
        t.t += 8;
        let (v, out) = t.mouse(MouseKind::Button(Button::Left, true), Point::new(800, 500), false);
        assert_eq!(v, Verdict::Pass);
        let mut want = kbd_leave(e);
        want.push(Action::Active);
        assert_eq!(out, want);
        // 300ms 内不重发；之后再发
        assert_eq!(t.local_move(100).1, vec![]);
        t.t += 300;
        assert_eq!(t.local_move(100).1, vec![Action::Active]);
        // 对方的键盘已经打到本机：不必再发
        t.msg(kbd_in_b(true));
        t.t += 400;
        assert_eq!(t.local_move(100).1, vec![]);
    }

    #[test]
    fn no_active_without_peer_support_or_when_paused() {
        let mut t = setup();
        t.t += 5000;
        // 对方不支持：照旧，什么都不发
        assert_eq!(t.local_move(100).1, vec![]);
        let mut t = setup_follow();
        t.msg(ToInput::Pause(true));
        t.t += 400;
        assert_eq!(t.local_move(100).1, vec![]);
        // 本机关了跟随也照样发 Active（对方的键盘跟不跟由对方的开关定）
        let mut t = setup_follow();
        t.msg(ToInput::Config(Box::new(base_cfg())));
        assert_eq!(t.local_move(100).1, vec![Action::Active]);
        // 但对方的 Active 本机不理
        assert_eq!(t.msg(active_b(0)), vec![]);
        assert!(!t.k.kbd_out());
    }

    #[test]
    fn kbd_start_guards_and_retry() {
        // 本机刚打过字：先不交，300ms 后定时器补做
        let mut t = setup_follow();
        t.key(0x41, true);
        t.key(0x41, false);
        assert_eq!(t.msg(active_b(0)), vec![]);
        assert_eq!(t.poll(false, false), vec![]);
        t.t += 300;
        let e = t.k.epoch + 1;
        assert_eq!(t.poll(false, true), kbd_enter(e));

        // 按着键：不交；键松开后补做
        let mut t = setup_follow();
        t.held.borrow_mut()[0x10] = true;
        assert_eq!(t.msg(active_b(0)), vec![]);
        t.t += 250;
        assert_eq!(t.poll(false, true), vec![]);
        t.held.borrow_mut()[0x10] = false;
        t.t += 250;
        let e = t.k.epoch + 1;
        assert_eq!(t.poll(false, true), kbd_enter(e));

        // 请求过期（1 秒）就作废
        let mut t = setup_follow();
        t.held.borrow_mut()[0x01] = true; // 鼠标左键按着（拖动中）
        assert_eq!(t.msg(active_b(0)), vec![]);
        t.held.borrow_mut()[0x01] = false;
        t.t += 1100;
        assert_eq!(t.poll(false, true), vec![]);

        // 本机鼠标刚在用：不交（两边同时动时别抢）
        let mut t = setup_follow();
        t.local_move(100);
        assert_eq!(t.msg(active_b(0)), vec![]);
        // 之后本机鼠标又动：之前的请求作废
        t.t += 300;
        t.local_move(100);
        t.t += 400;
        assert_eq!(t.poll(false, true), vec![]);

        // 暂停 / 管理员窗口 / 安全桌面 / 没开跟随 / 对方不支持：不交
        for f in [
            |t: &mut T| {
                t.msg(ToInput::Pause(true));
            },
            |t: &mut T| {
                t.poll(true, true);
            },
            |t: &mut T| {
                t.poll(false, false);
            },
            |t: &mut T| {
                t.msg(ToInput::Config(Box::new(base_cfg())));
            },
            |t: &mut T| {
                t.msg(peer_up_b(desk(), 0));
            },
        ] {
            let mut t = setup_follow();
            f(&mut t);
            let out = t.msg(active_b(0));
            assert!(!out.iter().any(|a| matches!(a, Action::SendTo { msg: Msg::KbdEnter { .. }, .. })), "{out:?}");
            assert!(!t.k.kbd_out());
        }
    }

    #[test]
    fn held_modifiers_go_along_when_peer_mouse_takes_keyboard() {
        // 左手先按住 Ctrl+Alt，右手去动对方的鼠标：键盘照样交过去，Ctrl/Alt 一起交（本机补抬起、对方补按下），
        // 接着的 A 打到对方——Ctrl+Alt+A（截图）整个落在对方，不在本机触发
        let mut t = setup_follow();
        t.k.phys_down[0xA2] = false;
        let ev = |vk: u32, scan: u16, ext: bool, time: u32| KeyEv { vk, scan, ext, down: true, time, injected: false, fake: false };
        let mut out = vec![];
        t.t += 8;
        assert_eq!(t.k.key(ev(0xA2, 0x1D, false, t.t), &mut out), Verdict::Pass);
        t.t += 8;
        assert_eq!(t.k.key(ev(0xA5, 0x38, true, t.t), &mut out), Verdict::Pass); // RAlt
        assert!(out.is_empty());
        {
            let mut h = t.held.borrow_mut();
            for v in [0x11, 0xA2, 0x12, 0xA5] {
                h[v] = true;
            }
        }
        // 刚按下修饰键不算“刚打过字”：马上交
        let e = t.k.epoch + 1;
        let mut want = kbd_enter(e);
        want.extend([
            Action::Mask { vk: 0xA2, scan: 0x1D, ext: false },
            send_b(Msg::Key { epoch: e, scan: 0x1D, ext: false, vk: 0xA2, down: true }),
            Action::Mask { vk: 0xA5, scan: 0x38, ext: true },
            send_b(Msg::Key { epoch: e, scan: 0x38, ext: true, vk: 0xA5, down: true }),
        ]);
        assert_eq!(t.msg(active_b(0)), want);
        // A 和之后修饰键的抬起都打到对方（本机吞掉）
        assert_eq!(
            t.key(0x41, true),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: 0x41, down: true })])
        );
        t.key(0x41, false);
        assert_eq!(t.key(0xA2, false).0, Verdict::Swallow);
        assert_eq!(t.key(0xA5, false).0, Verdict::Swallow);
        assert!(!t.k.kbd.as_ref().unwrap().keys.remote_any());

        // 交过去的修饰键还按着时本机收回：本机的抬起吞掉（本机已经补过抬起）
        let mut t = setup_follow();
        t.key(0xA0, true); // LShift
        t.held.borrow_mut()[0x10] = true;
        t.held.borrow_mut()[0xA0] = true;
        let e = t.k.epoch + 1;
        let out = t.msg(active_b(0));
        assert_eq!(out[..2], kbd_enter(e)[..]);
        t.held.borrow_mut()[0x10] = false;
        t.held.borrow_mut()[0xA0] = false;
        t.msg(driven_b(true));
        assert!(!t.k.kbd_out());
        assert_eq!(t.key(0xA0, false), (Verdict::Swallow, vec![]));

        // 按着普通键：不交（组合键不拆到两台上）
        let mut t = setup_follow();
        t.key(0xA2, true);
        t.t += 400;
        t.k.key_at = None;
        t.k.phys_down[0x43] = true;
        for v in [0x11, 0xA2, 0x43] {
            t.held.borrow_mut()[v] = true;
        }
        assert_eq!(t.msg(active_b(0)), vec![]);
        // 钩子没见过按下的修饰键（kmlink 启动前就按着）：不交
        let mut t = setup_follow();
        t.held.borrow_mut()[0x11] = true;
        t.held.borrow_mut()[0xA2] = true;
        assert_eq!(t.msg(active_b(0)), vec![]);
    }

    #[test]
    fn reclaim_waits_for_forwarded_keys() {
        let mut t = setup_follow();
        let e = t.start_kbd();
        t.key(0xA2, true); // LCtrl 转发给对方
        // 本机鼠标在用，但 Ctrl 还按着：先不收回（组合键不拆到两台上）
        assert_eq!(t.local_move(100).1, vec![]);
        assert!(t.k.kbd_out());
        // 组合键照常打到对方
        assert_eq!(t.key(0x43, true).1, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: 0x43, down: true })]);
        t.key(0x43, false);
        // Ctrl 抬起：抬起发给对方，然后收回，并告诉对方本机鼠标在用
        let mut want = vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: 0xA2, down: false })];
        want.extend(kbd_leave(e));
        want.push(Action::Active);
        assert_eq!(t.key(0xA2, false), (Verdict::Swallow, want));
        assert!(!t.k.kbd_out());

        // 一直按着：最多等 500ms
        let mut t = setup_follow();
        let e = t.start_kbd();
        t.key(0xA0, true); // LShift
        t.local_move(100);
        t.t += 400;
        assert_eq!(t.poll(false, true), vec![]);
        t.t += 200;
        let mut want = kbd_leave(e);
        want.push(Action::Active);
        assert_eq!(t.poll(false, true), want);
        // 之后本机看到的 Shift 抬起要吞掉（本机没见过它按下）
        assert_eq!(t.key(0xA0, false), (Verdict::Swallow, vec![]));
    }

    #[test]
    fn hotkey_in_kbd_mode_reclaims_with_cooldown() {
        let mut t = setup_follow();
        let e = t.start_kbd();
        assert_eq!(t.key(0x91, true), (Verdict::Swallow, [kbd_leave(e), vec![Action::KbdHere]].concat()));
        assert_eq!(t.key(0x91, false), (Verdict::Swallow, vec![]));
        assert!(!t.k.paused);
        // 1.5 秒内对方再动也不交；之后可以
        t.t += 500;
        assert_eq!(t.msg(active_b(0)), vec![]);
        t.t += 1100;
        let e = t.k.epoch + 1;
        assert_eq!(t.msg(active_b(0)), kbd_enter(e));
    }

    #[test]
    fn driving_ignores_peer_active_in_all_modes() {
        // Issue #2：驱动中收到 PeerActive（无论 epoch=0 还是当前 epoch，无论 kbd_follow 开还是关）
        // 一律忽略，绝不踢回光标、绝不拆成 kbdOut。
        for follow in [true, false] {
            let mut t = setup_follow();
            t.msg(ToInput::Config(share_cfg(true, true, follow)));
            t.cross();
            let e = t.k.epoch;
            assert_eq!(t.msg(active_b(0)), vec![]);
            assert_eq!(t.msg(active_b(e)), vec![]);
            assert_eq!(t.msg(active_b(e.wrapping_sub(1))), vec![]);
            assert!(t.k.driving());
            assert!(!t.k.kbd_out());
            // 继续移动照常发给对方
            assert_eq!(t.rel(5, 0), (Verdict::Swallow, vec![move_b(e, 1, 5, 500)]));
        }
    }

    #[test]
    fn crossing_from_kbd_mode_carries_keys() {
        let mut t = setup_follow();
        let e = t.start_kbd();
        t.key(0xA2, true); // Ctrl 转发着
        t.held.borrow_mut()[0xA2] = true;
        t.t += 8;
        t.mouse_cur(MouseKind::Move, Point::new(1000, 500), Point::new(1000, 500), false);
        // 顶到边跨过去：只转发键盘直接转成驱动（Enter.prev，对方把 Ctrl 接过去，不单发 KbdLeave）；这一下不发 Active
        t.t += 8;
        let (v, out) = t.mouse_cur(MouseKind::Move, EDGE, Point::new(1900, 500), false);
        assert_eq!(v, Verdict::Swallow);
        let mut want = vec![Action::KbdOut(None)];
        want.extend([
            send_b(Msg::Enter { epoch: e + 1, x: 0, y: 500, prev: e }),
            Action::HideCursor(e + 1),
            Action::Driving(Some(PEER_B.into())),
        ]);
        assert_eq!(out, want);
        // Ctrl 仍算“对方的”：抬起发给对方（不还给本机）
        assert_eq!(
            t.key(0xA2, false),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e + 1, scan: 0x10, ext: false, vk: 0xA2, down: false })])
        );
    }

    #[test]
    fn kbd_forward_ends_on_events() {
        type F = fn(&mut T) -> Vec<Action>;
        let cases: [(F, bool, bool); 8] = [
            // (事件, 发 KbdLeave, 弹“已收回”)
            (|t| t.msg(peer_down_b()), true, false),
            (|t| t.msg(ToInput::Pause(true)), true, false),
            (|t| t.msg(go_home()), true, true),
            (|t| t.msg(stale_b()), true, true),
            (|t| t.msg(driven_b(true)), true, false),
            (|t| t.msg(ToInput::Quit), true, false),
            (|t| t.msg(ToInput::Config(Box::new(base_cfg()))), true, false),
            (|t| t.poll(false, false), true, false),
        ];
        for (f, leave, lost) in cases {
            let mut t = setup_follow();
            let e = t.start_kbd();
            let out = f(&mut t);
            assert!(!t.k.kbd_out(), "{out:?}");
            assert_eq!(out.contains(&send_b(Msg::KbdLeave { epoch: e })), leave, "{out:?}");
            assert!(out.contains(&Action::KbdOut(None)), "{out:?}");
            assert_eq!(out.contains(&Action::KbdLost), lost, "{out:?}");
        }
        // 前台是管理员窗口：收回并提示
        let mut t = setup_follow();
        let e = t.start_kbd();
        let mut want = kbd_leave(e);
        want.push(Action::Error { msg: FG_BLOCKED_MSG, on: true });
        assert_eq!(t.poll(true, true), want);
        // 改排布等重新加载（跟随仍开着）：不打断
        let mut t = setup_follow();
        t.start_kbd();
        let mut cfg = base_cfg();
        cfg.input.kbd_follow = true;
        assert_eq!(t.msg(ToInput::Config(Box::new(cfg))), vec![]);
        assert!(t.k.kbd_out());
    }

    #[test]
    fn peer_yield_for_kbd_round_reclaims_with_cooldown() {
        let mut t = setup_follow();
        let e = t.start_kbd();
        // 旧轮次的不理
        assert_eq!(t.msg(yield_b(e - 1)), vec![]);
        let mut want = kbd_leave(e);
        want.push(Action::KbdLost);
        assert_eq!(t.msg(yield_b(e)), want);
        t.t += 500;
        assert_eq!(t.msg(active_b(0)), vec![]);
    }

    #[test]
    fn kbd_in_race_and_yield_back() {
        // 两边同时开始互相转发：本机收到对方的 KbdEnter（KbdIn）就结束自己的
        let mut t = setup_follow();
        let e = t.start_kbd();
        assert_eq!(t.msg(kbd_in_b(true)), kbd_leave(e));
        // 对方的键盘打到本机时：本机暂停（热键）→ 请对方收回
        let (v, out) = t.key(0x91, true);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out, vec![Action::Paused(true), Action::YieldKbd]);
        // 前台是管理员窗口：请对方收回，只请一回
        let mut t = setup_follow();
        t.msg(kbd_in_b(true));
        assert_eq!(t.poll(true, true), vec![Action::YieldKbd, Action::KbdLost]);
        assert_eq!(t.poll(true, true), vec![]);
        // 锁屏：请对方收回，但本机看不到提示，不弹
        let mut t = setup_follow();
        t.msg(kbd_in_b(true));
        assert_eq!(t.poll(false, false), vec![Action::YieldKbd]);
    }

    #[test]
    fn keyboard_tip_when_keys_come_home() {
        // 本机鼠标在用而收回：对方支持跟随时这边不弹（收回的只是本机键盘；等对方的键盘真跟过来，
        // 由本机 injector 弹），打字时也不弹
        let mut t = setup_follow();
        let e = t.start_kbd();
        let mut want = kbd_leave(e);
        want.push(Action::Active);
        assert_eq!(t.local_move(100).1, want);
        assert_eq!(t.key(0x42, true), (Verdict::Pass, vec![]));
        // 还有转发出去没抬起的键：等它抬起再收回，同样不弹
        let mut t = setup_follow();
        let e = t.start_kbd();
        t.key(0x41, true);
        assert!(!t.local_move(100).1.contains(&Action::KbdHere));
        let (v, out) = t.key(0x41, false);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out[1..3], kbd_leave(e)[..]);
        assert!(!out.contains(&Action::KbdHere));
        // 对方不支持跟随（它的键盘不会跟过来）：收回时这边弹
        let mut t = setup_follow();
        let e = t.start_kbd();
        t.k.peers.get_mut(PEER_B).unwrap().caps = 0;
        assert_eq!(t.local_move(100).1, [kbd_leave(e), vec![Action::KbdHere]].concat());
        // 热键收回：也弹
        let mut t = setup_follow();
        let e = t.start_kbd();
        let hk = t.k.hotkey as u32;
        let (v, out) = t.key(hk, true);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out, [kbd_leave(e), vec![Action::KbdHere]].concat());
        // 对方鼠标过来（提示由本机 injector 弹）、只转发键盘时跨过去（键盘本来就在对方）：input 这边不弹
        let mut t = setup_follow();
        t.start_kbd();
        assert!(!t.msg(driven_b(true)).contains(&Action::KbdHere));
        let mut t = setup_follow();
        t.start_kbd();
        t.cross();
        assert!(t.k.driving());
    }

    #[test]
    fn injected_keys_not_taken_as_local_when_crossing() {
        // 本机正收着对方的键盘（对方按着 Ctrl，注入在本机）：跨屏时这个 Ctrl 不算本机按着的
        let mut t = setup_follow();
        t.msg(kbd_in_b(true));
        t.held.borrow_mut()[0xA2] = true; // GetAsyncKeyState 报 Ctrl 按着（其实是注入的）
        t.held.borrow_mut()[0xA0] = true; // Shift 是本机真按着的
        t.key(0xA0, true);
        t.cross();
        let e = t.k.epoch;
        // 本机自己按 Ctrl：照常转发（不会被当成“跨屏前就按着”吞掉）
        assert_eq!(
            t.key(0xA2, true),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: 0xA2, down: true })])
        );
        // 真按着的 Shift：抬起还给本机
        assert_eq!(t.key(0xA0, false), (Verdict::Pass, vec![]));
    }

    #[test]
    fn pause_while_driven_yields_via_hotkey_and_tray() {
        // 1) 热键暂停：无论 kbd_follow 开/关，被控时都明确发 Action::Yield
        for follow in [true, false] {
            let mut t = setup_follow();
            t.msg(ToInput::Config(share_cfg(true, true, follow)));
            t.msg(driven_b(true));
            let (v, out) = t.key(0x91, true);
            assert_eq!(v, Verdict::Swallow);
            assert_eq!(out, vec![Action::Paused(true), Action::Yield]);
        }
        // 2) 托盘/UI ToInput::Pause(true)：被控时同样明确发 Action::Yield
        let mut t = setup_follow();
        t.msg(driven_b(true));
        let out = t.msg(ToInput::Pause(true));
        assert_eq!(out, vec![Action::Yield, Action::Paused(true)]);
    }

    #[test]
    fn pending_active_sent_after_admin_window_closes() {
        let mut t = setup_follow();
        t.poll(true, true); // 前台是管理员窗口
        t.t += 8;
        // 点一下：被挡住，记下
        assert_eq!(t.mouse(MouseKind::Button(Button::Left, true), Point::new(800, 500), false).1, vec![]);
        // 管理员窗口没了：补发
        t.t += 250;
        let out = t.poll(false, true);
        assert!(out.contains(&Action::Active), "{out:?}");
        // 只补一次
        t.t += 250;
        assert!(!t.poll(false, true).contains(&Action::Active));
        // 超过 1 秒才恢复：不补
        let mut t = setup_follow();
        t.poll(true, true);
        t.t += 8;
        t.mouse(MouseKind::Button(Button::Left, true), Point::new(800, 500), false);
        t.t += 1200;
        assert!(!t.poll(false, true).contains(&Action::Active));
    }

    #[test]
    fn request_during_cooldown_survives_until_cooldown_ends() {
        let mut t = setup_follow();
        let e = t.start_kbd();
        let mut want = kbd_leave(e);
        want.push(Action::KbdLost);
        assert_eq!(t.msg(yield_b(e)), want);
        t.t += 100;
        assert_eq!(t.msg(active_b(0)), vec![]);
        // 1 秒后请求本该过期，但冷却还没结束：留着；冷却一结束就开始
        t.t += 1200;
        assert_eq!(t.poll(false, true), vec![]);
        t.t += 250;
        let e2 = t.k.epoch + 1;
        assert_eq!(t.poll(false, true), kbd_enter(e2));
    }

    #[test]
    fn kbd_in_while_paused_or_stale_asks_peer_to_take_back() {
        let mut t = setup_follow();
        t.msg(ToInput::Pause(true));
        assert_eq!(t.msg(kbd_in_b(true)), vec![Action::YieldKbd]);
        let mut t = setup_follow();
        t.msg(kbd_in_b(true));
        assert_eq!(t.msg(stale_b()), vec![Action::YieldKbd]);
        assert_eq!(t.msg(stale_b()), vec![]);
    }

    fn share_cfg(mouse: bool, keyboard: bool, follow: bool) -> Box<Config> {
        let mut cfg = base_cfg();
        cfg.share.mouse = mouse;
        cfg.share.keyboard = keyboard;
        cfg.input.kbd_follow = follow;
        Box::new(cfg)
    }

    #[test]
    fn mouse_off_refuses_crossing_and_brings_cursor_home() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        let out = t.msg(ToInput::Config(share_cfg(false, true, false)));
        assert!(out.contains(&send_b(Msg::Leave { epoch: e })));
        assert!(!t.k.driving());
        t.t += 5000;
        assert_eq!(t.mv(1000, 500).0, Verdict::Pass);
        assert_eq!(t.mv(EDGE.x, EDGE.y), (Verdict::Pass, vec![]));
        assert_eq!(t.k.refuse_why, "鼠标共享已关");
        // 改排布等重新加载（鼠标一直开着）不打断驱动
        t.msg(ToInput::Config(share_cfg(true, true, false)));
        t.cross();
        assert!(t.msg(ToInput::Config(share_cfg(true, true, false))).is_empty());
        assert!(t.k.driving());
    }

    #[test]
    fn keyboard_off_keys_stay_local_while_driving() {
        let mut t = setup();
        t.msg(ToInput::Config(share_cfg(true, false, false)));
        t.cross();
        let e = t.k.epoch;
        // 按键留在本机，不转发
        assert_eq!(t.key(0x41, true), (Verdict::Pass, vec![]));
        assert_eq!(t.key(0x41, false), (Verdict::Pass, vec![]));
        // 鼠标照常转发
        assert!(matches!(t.rel(5, 0).1.as_slice(), [Action::Move { .. }]));
        // 热键照样回到本机，但不弹“键盘”（键盘本来就在本机）
        let (v, out) = t.key(0x91, true);
        assert_eq!(v, Verdict::Swallow);
        assert!(out.contains(&send_b(Msg::Leave { epoch: e })));
        assert!(!out.contains(&Action::KbdHere));
    }

    #[test]
    fn keyboard_turned_off_mid_drive_finishes_held_keys_remotely() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        assert_eq!(t.key(0x41, true).1, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: 0x41, down: true })]);
        t.msg(ToInput::Config(share_cfg(true, false, false)));
        // 已经转发出去的键：抬起照旧发过去；新的键留在本机
        assert_eq!(t.key(0x41, false).1, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: 0x41, down: false })]);
        assert_eq!(t.key(0x42, true), (Verdict::Pass, vec![]));
    }

    #[test]
    fn keyboard_only_follows_peer_mouse_and_off_does_not() {
        let mut t = setup();
        // 鼠标关、键盘开、没勾跟随：键盘只能靠跟随过去
        t.msg(ToInput::Config(share_cfg(false, true, false)));
        t.msg(peer_up_b(desk(), crate::proto::CAP_KBD));
        t.t += 5000;
        let e = t.start_kbd();
        // 键盘被关掉：收回
        assert_eq!(t.msg(ToInput::Config(share_cfg(false, false, false))), kbd_leave(e));
        t.t += 5000;
        assert_eq!(t.msg(active_b(0)), vec![]);
        assert!(!t.k.kbd_out());
        // 键盘关着时本机鼠标在用也不发 Active
        assert!(!t.local_move(100).1.contains(&Action::Active));
    }

    #[test]
    fn keyboard_off_asks_peer_to_take_back_its_keyboard() {
        let mut t = setup_follow();
        t.msg(kbd_in_b(true));
        assert_eq!(t.msg(ToInput::Config(share_cfg(true, false, true))), vec![Action::YieldKbd]);
    }

    #[test]
    fn scan_of_special_screenshot_and_shift_keys() {
        // PrintScreen（普通 E0 37、Alt+PrtScn 的 SysRq 0x54、scan=0）：统一用 vk + 扩展键
        assert_eq!(scan_of(VK_SNAPSHOT, 0x37, true, || unreachable!()), (0, true));
        assert_eq!(scan_of(VK_SNAPSHOT, 0x54, false, || unreachable!()), (0, true));
        assert_eq!(scan_of(VK_SNAPSHOT, 0, false, || unreachable!()), (0, true));
        // 左右 Shift / 左 Ctrl / 左 Alt / 小键盘乘号 / ScrollLock 误带 LLKHF_EXTENDED（含 scan=0）：去掉扩展标志
        for (vk, scan) in
            [(VK_RSHIFT, 0x36), (VK_LSHIFT, 0x2A), (VK_LCONTROL, 0x1D), (VK_LMENU, 0x38), (VK_MULTIPLY, 0x37), (VK_SCROLL, 0x46)]
        {
            assert_eq!(scan_of(vk, scan, true, || unreachable!()), (scan as u16, false));
            assert_eq!(scan_of(vk, 0, true, || 0), (0, false));
        }
        // 恒扩展键（Ctrl+Break / Win / Apps / Sleep / 小键盘除号 / 右 Ctrl / 右 Alt / 浏览器与音量媒体键）：
        // 无论 scan 是否为 0 或映射缺 E0，都补齐扩展标志
        for (vk, scan) in [
            (VK_CANCEL, 0x46),
            (VK_RCONTROL, 0x1D),
            (VK_RMENU, 0x38),
            (VK_LWIN, 0x5B),
            (VK_RWIN, 0x5C),
            (VK_APPS, 0x5D),
            (VK_SLEEP, 0x5F),
            (VK_DIVIDE, 0x35),
            (VK_BROWSER_BACK, 0x6A),
            (0xAC, 0x32), // VK_BROWSER_HOME
            (0xAD, 0x20), // VK_VOLUME_MUTE
            (0xAE, 0x2E), // VK_VOLUME_DOWN
            (0xAF, 0x30), // VK_VOLUME_UP
            (0xB3, 0x22), // VK_MEDIA_PLAY_PAUSE
            (VK_LAUNCH_APP2, 0x21),
        ] {
            assert_eq!(scan_of(vk, scan, true, || unreachable!()), (scan as u16, true));
            assert_eq!(scan_of(vk, scan, false, || unreachable!()), (scan as u16, true));
            assert_eq!(scan_of(vk, 0, false, || 0), (0, true));
            assert_eq!(scan_of(vk, 0, false, || scan), (scan as u16, true));
            assert_eq!(scan_of(vk, 0, false, || 0xE000 | scan), (scan as u16, true));
        }
        // 共享低字节扫描码的普通键与双态键（主键盘 '/'、'D'、'B'、回车、Insert）：原样保留扩展标志，不误改
        assert_eq!(scan_of(0xBF, 0x35, false, || unreachable!()), (0x35, false));
        assert_eq!(scan_of(0x44, 0x20, false, || unreachable!()), (0x20, false));
        assert_eq!(scan_of(0x42, 0x30, false, || unreachable!()), (0x30, false));
        assert_eq!(scan_of(0x0D, 0x1C, false, || unreachable!()), (0x1C, false));
        assert_eq!(scan_of(0x0D, 0x1C, true, || unreachable!()), (0x1C, true));
        assert_eq!(scan_of(0x2D, 0x52, false, || unreachable!()), (0x52, false));
        assert_eq!(scan_of(0x2D, 0x52, true, || unreachable!()), (0x52, true));
        // scan_code 仅高字节非 0（低字节为 0）：回退到 mapped()，不丢扫描码
        assert_eq!(scan_of(0x41, 0x100, false, || 0x1E), (0x1E, false));
        // NumLock（0xE045 按扫描码注入在 Windows 上映射为 0）：统一用 vk + 扩展键
        assert_eq!(scan_of(VK_NUMLOCK, 0x45, true, || unreachable!()), (0, true));
        assert_eq!(scan_of(VK_NUMLOCK, 0x45, false, || unreachable!()), (0, true));
        assert_eq!(scan_of(VK_NUMLOCK, 0, false, || unreachable!()), (0, true));
        // Pause（扫描码 0x45 与 NumLock 冲突）：统一用 vk 且非扩展
        assert_eq!(scan_of(VK_PAUSE, 0x45, false, || unreachable!()), (0, false));
        assert_eq!(scan_of(VK_PAUSE, 0x45, true, || unreachable!()), (0, false));
    }

    #[test]
    fn modified_hotkey_chord_not_hijacked() {
        // 用 F8（0x77）作暂停/回本机热键：单按生效，带修饰键（Ctrl+F8 / Alt+F8 等）属于应用快捷键，不劫持
        let f8 = 0x77u32;
        let setup_f8 = || {
            let mut t = setup_follow();
            let mut cfg = base_cfg();
            cfg.input.hotkey_vk = f8;
            cfg.input.kbd_follow = true;
            t.msg(ToInput::Config(Box::new(cfg)));
            t
        };

        // 1) 驱动中：Ctrl+F8 正常发给对方，先松 Ctrl 再松 F8 时 F8 的抬起也照常发给对方（不卡键）
        let mut t = setup_f8();
        t.cross();
        let e = t.k.epoch;
        t.key(0xA2, true); // LCtrl
        assert_eq!(
            t.key(f8, true),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: f8 as u16, down: true })])
        );
        assert!(t.k.driving());
        t.key(0xA2, false); // 先松 Ctrl
        assert_eq!(
            t.key(f8, false),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: f8 as u16, down: false })])
        );
        assert!(t.k.driving());
        // 单按 F8 仍回到本机，且即使在松开 F8 前按了 Ctrl，F8 的抬起依然被吞掉
        assert_eq!(t.key(f8, true), (Verdict::Swallow, back_actions(e, Point::new(1918, 500))));
        assert!(!t.k.driving());
        t.held.borrow_mut()[0xA2] = true;
        assert_eq!(t.key(f8, true), (Verdict::Swallow, vec![])); // 自动重复不切暂停
        assert_eq!(t.key(f8, false), (Verdict::Swallow, vec![]));
        assert!(!t.k.paused);

        // 2) 只转发键盘（键盘跟随）：Alt+F8 正常发给对方，不收回键盘；单按 F8 照常收回
        let mut t = setup_f8();
        let e = t.start_kbd();
        t.key(0xA4, true); // LAlt
        assert_eq!(
            t.key(f8, true),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: f8 as u16, down: true })])
        );
        assert!(t.k.kbd_out());
        t.key(0xA4, false);
        assert_eq!(
            t.key(f8, false),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: f8 as u16, down: false })])
        );
        assert_eq!(t.key(f8, true), (Verdict::Swallow, [kbd_leave(e), vec![Action::KbdHere]].concat()));
        assert_eq!(t.key(f8, false), (Verdict::Swallow, vec![]));

        // 3) 在本机：Ctrl+F8 放行给本机应用，不暂停；对方注入的修饰键（kbd_in）不拦本机单按 F8 暂停
        let mut t = setup_f8();
        t.held.borrow_mut()[0xA2] = true;
        t.key(0xA2, true);
        assert_eq!(t.key(f8, true), (Verdict::Pass, vec![]));
        assert!(!t.k.paused);
        t.held.borrow_mut()[0xA2] = false;
        t.key(0xA2, false);
        assert_eq!(t.key(f8, false), (Verdict::Pass, vec![]));
        // 对方键盘正打进本机并按着 Ctrl（不是本机物理按的）：本机单按 F8 照常暂停并请对方收回
        t.msg(kbd_in_b(true));
        t.held.borrow_mut()[0xA2] = true;
        assert_eq!(t.key(f8, true), (Verdict::Swallow, vec![Action::Paused(true), Action::YieldKbd]));
        assert_eq!(t.key(f8, false), (Verdict::Swallow, vec![]));

        // 4) 驱动中但键盘共享关着：本机按 Ctrl+F8 放行给本机，不误回本机
        let mut t = setup_f8();
        let mut cfg = base_cfg();
        cfg.input.hotkey_vk = f8;
        cfg.share.keyboard = false;
        t.msg(ToInput::Config(Box::new(cfg)));
        t.cross();
        t.held.borrow_mut()[0xA2] = true;
        assert_eq!(t.key(f8, true), (Verdict::Pass, vec![]));
        assert!(t.k.driving());
        t.held.borrow_mut()[0xA2] = false;
        assert_eq!(t.key(f8, false), (Verdict::Pass, vec![]));
    }

    #[test]
    fn stale_phys_down_and_fake_altgr_do_not_hand_off_phantom_modifier() {
        // 情形 1：LCtrl 按下后进入管理员窗口松开（钩子漏掉抬起），切回后只按 RCtrl：绝不能把没按着的 LCtrl 交给对方
        let mut t = setup_follow();
        let ev =
            |vk: u32, scan: u16, ext: bool, time: u32| KeyEv { vk, scan, ext, down: true, time, injected: false, fake: false };
        let mut out = vec![];
        t.t += 8;
        t.k.key(ev(0xA2, 0x1D, false, t.t), &mut out);
        t.poll(true, true); // 前台变成管理员窗口：清掉 phys_down
        t.poll(false, true);
        t.t += 8;
        t.k.key(ev(0xA3, 0x1D, true, t.t), &mut out); // 只按了 RCtrl
        {
            let mut h = t.held.borrow_mut();
            h[0x11] = true;
            h[0xA3] = true;
        }
        let e = t.k.epoch + 1;
        let mut want = kbd_enter(e);
        want.extend([
            Action::Mask { vk: 0xA3, scan: 0x1D, ext: true },
            send_b(Msg::Key { epoch: e, scan: 0x1D, ext: true, vk: 0xA3, down: true }),
        ]);
        assert_eq!(t.msg(active_b(0)), want);

        // 情形 2：即使没经过 poll，phys_down[LCtrl] 陈旧为 true 而实际只按着 RCtrl，也只交 RCtrl
        let mut t = setup_follow();
        t.k.phys_down[0xA2] = true;
        t.k.phys_scan[0xA2] = (0x1D, false);
        t.t += 8;
        t.k.key(ev(0xA3, 0x1D, true, t.t), &mut out);
        {
            let mut h = t.held.borrow_mut();
            h[0x11] = true;
            h[0xA3] = true;
        }
        let e = t.k.epoch + 1;
        let got = t.msg(active_b(0));
        assert!(got.contains(&send_b(Msg::Key { epoch: e, scan: 0x1D, ext: true, vk: 0xA3, down: true })), "{got:?}");
        assert!(!got.iter().any(|a| matches!(a, Action::SendTo { msg: Msg::Key { vk: 0xA2, .. }, .. })), "{got:?}");

        // 情形 3：AltGr 的假 LCtrl（fake = true）不污染 phys_down
        let mut t = setup_follow();
        let fake_ctrl = KeyEv { vk: 0xA2, scan: 0x1D, ext: false, down: true, time: t.t, injected: false, fake: true };
        assert_eq!(t.k.key(fake_ctrl, &mut out), Verdict::Pass);
        assert!(!t.k.phys_down[0xA2]);
    }

    #[test]
    fn hotkey_chord_autorepeat_and_state_reset_edge_cases() {
        let f8 = 0x77u32;
        let setup_f8 = || {
            let mut t = setup_follow();
            let mut cfg = base_cfg();
            cfg.input.hotkey_vk = f8;
            cfg.input.kbd_follow = true;
            t.msg(ToInput::Config(Box::new(cfg)));
            t
        };

        // 1) Ctrl+F8 先松 Ctrl、F8 还在自动重复：驱动 / 键盘跟随 / 本机三种模式下都不突然劫持，也不卡键
        // 1a) 驱动中
        let mut t = setup_f8();
        t.cross();
        let e = t.k.epoch;
        t.key(0xA2, true);
        assert_eq!(
            t.key(f8, true),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: f8 as u16, down: true })])
        );
        t.key(0xA2, false);
        assert_eq!(
            t.key(f8, true), // 自动重复：继续发给对方，不回本机
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: f8 as u16, down: true })])
        );
        assert!(t.k.driving());
        assert_eq!(
            t.key(f8, false),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: f8 as u16, down: false })])
        );
        // 1b) 只转发键盘
        let mut t = setup_f8();
        let e = t.start_kbd();
        t.key(0xA4, true);
        t.key(f8, true);
        t.key(0xA4, false);
        assert_eq!(
            t.key(f8, true),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: f8 as u16, down: true })])
        );
        assert!(t.k.kbd_out());
        assert_eq!(
            t.key(f8, false),
            (Verdict::Swallow, vec![send_b(Msg::Key { epoch: e, scan: 0x10, ext: false, vk: f8 as u16, down: false })])
        );
        // 1c) 本机
        let mut t = setup_f8();
        t.held.borrow_mut()[0xA2] = true;
        t.key(0xA2, true);
        assert_eq!(t.key(f8, true), (Verdict::Pass, vec![]));
        t.held.borrow_mut()[0xA2] = false;
        t.key(0xA2, false);
        assert_eq!(t.key(f8, true), (Verdict::Pass, vec![])); // 自动重复不切暂停
        assert_eq!(t.key(f8, false), (Verdict::Pass, vec![])); // 抬起放行不卡键
        assert!(!t.k.paused);

        // 2) 进入管理员窗口（fg_blocked 上升沿）清掉 hotkey_held：切回普通窗口后 Ctrl+F8 不被吞，单按 F8 照常切换
        let mut t = setup_f8();
        assert_eq!(t.key(f8, true), (Verdict::Swallow, vec![Action::Paused(true)]));
        t.poll(true, true); // 在管理员窗口里松开了 F8（钩子收不到抬起）
        t.poll(false, true);
        t.held.borrow_mut()[0xA2] = true;
        t.key(0xA2, true);
        assert_eq!(t.key(f8, true), (Verdict::Pass, vec![]));
        assert_eq!(t.key(f8, false), (Verdict::Pass, vec![]));
        t.held.borrow_mut()[0xA2] = false;
        t.key(0xA2, false);
        assert!(t.k.paused);
        assert_eq!(t.key(f8, true), (Verdict::Swallow, vec![Action::Paused(false)]));
        assert_eq!(t.key(f8, false), (Verdict::Swallow, vec![]));

        // 3) 修改 hotkey_vk 配置、以及 hooks_lost 时清掉 hotkey_held（和 phys_down）
        let mut t = setup_f8();
        assert_eq!(t.key(f8, true), (Verdict::Swallow, vec![Action::Paused(true)]));
        let mut cfg = base_cfg();
        cfg.input.hotkey_vk = 0x78; // F9
        cfg.input.kbd_follow = true;
        t.msg(ToInput::Config(Box::new(cfg)));
        t.held.borrow_mut()[0xA2] = true;
        t.key(0xA2, true);
        assert_eq!(t.key(0x78, true), (Verdict::Pass, vec![])); // Ctrl+F9 不被残留的 hotkey_held 吞掉
        t.held.borrow_mut()[0xA2] = false;
        t.key(0xA2, false);
        t.key(0x78, false);
        assert_eq!(t.key(0x78, true), (Verdict::Swallow, vec![Action::Paused(false)]));
        let mut out = vec![];
        t.k.hooks_lost(&mut out); // 钩子丢失清掉 hotkey_held 和 phys_down
        assert!(!t.k.hotkey_held);
        assert!(!t.k.phys_down[0x78]);
        assert_eq!(t.key(0x78, true), (Verdict::Swallow, vec![Action::Paused(true)]));

        // 4) 本机按热键解除暂停时仍按着热键就跨屏：驱动中的自动重复不立刻把光标踢回本机
        let mut t = setup_f8();
        assert_eq!(t.key(f8, true), (Verdict::Swallow, vec![Action::Paused(true)]));
        assert_eq!(t.key(f8, false), (Verdict::Swallow, vec![]));
        assert_eq!(t.key(f8, true), (Verdict::Swallow, vec![Action::Paused(false)])); // F8 仍按着
        t.cross();
        assert_eq!(t.key(f8, true), (Verdict::Swallow, vec![])); // 自动重复吞掉，不回家
        assert!(t.k.driving());
        assert_eq!(t.key(f8, false), (Verdict::Swallow, vec![]));
        assert!(t.k.driving());

        // 5) 驱动中按着转发的 Ctrl 推边回到本机（swallow_keys[LCtrl] = true，GetAsyncKeyState 为 false）：按 F8 不切暂停
        let mut t = setup_f8();
        t.cross();
        t.key(0xA2, true); // 转发给对方，未抬起
        t.rel(-100, 0); // 推回本机
        assert!(!t.k.driving());
        assert_eq!(t.key(f8, true), (Verdict::Pass, vec![]));
        assert!(!t.k.paused);
        assert_eq!(t.key(f8, false), (Verdict::Pass, vec![]));
        assert_eq!(t.key(0xA2, false), (Verdict::Swallow, vec![]));

        // 6) 驱动中看门狗判定钩子丢失（hooks_check 返回 true）时也清掉 phys_down 和 hotkey_held
        let mut t = setup_f8();
        t.cross();
        t.key(0xA2, true);
        t.k.hotkey_held = true;
        assert_eq!(t.hooks_check(Point::new(100, 100), 300, true).0, true);
        assert!(!t.k.hotkey_held);
        assert!(!t.k.phys_down[0xA2]);

        // 7) 驱动中按着转发的 Ctrl 回到本机后关闭键盘共享再跨过去（swallow_keys[LCtrl] = true，GetAsyncKeyState 为 false）：
        //    此时按 F8 仍属于 Ctrl+F8，不误触发回本机热键
        let mut t = setup_f8();
        t.cross();
        t.key(0xA2, true); // 转发给对方，未抬起
        t.rel(-100, 0); // 推回本机：swallow_keys[LCtrl] = true，phys_down[LCtrl] = true
        assert!(!t.k.driving());
        let mut cfg = base_cfg();
        cfg.input.hotkey_vk = f8;
        cfg.share.keyboard = false;
        t.msg(ToInput::Config(Box::new(cfg)));
        t.mv(100, 500); // 离开边重新 armed
        t.cross();
        assert!(t.k.driving());
        assert_eq!(t.key(f8, true), (Verdict::Pass, vec![]));
        assert!(t.k.driving());
        assert_eq!(t.key(f8, false), (Verdict::Pass, vec![]));
        assert!(t.k.driving());
        assert_eq!(t.key(0xA2, false), (Verdict::Swallow, vec![]));
    }

    #[test]
    fn fake_shift_and_sibling_vk_up_clean_state() {
        // 1) is_fake_scan 覆盖 AltGr 假 LCtrl(0x21D) 和 Shift+小键盘假 LShift(0x22A)/RShift(0x236)
        assert!(is_fake_scan(0x21D));
        assert!(is_fake_scan(0x22A));
        assert!(is_fake_scan(0x236));
        assert!(!is_fake_scan(0x2A));
        assert!(!is_fake_scan(0x36));
        assert!(!is_fake_scan(0x1D));

        // 2) 驱动中跨屏前按着 LShift（local_held[LShift]=true），小键盘触发的假 0x22A 吞掉、不破坏 local_held，也不转发
        let mut t = setup();
        t.held.borrow_mut()[0xA0] = true;
        t.cross();
        let mut out = vec![];
        let fake_up = KeyEv { vk: 0xA0, scan: 0x2A, ext: false, down: false, time: 5000, injected: false, fake: true };
        assert_eq!(t.k.key(fake_up, &mut out), Verdict::Swallow);
        assert!(out.is_empty());
        // 真正的 LShift 抬起仍放行给本机
        let real_up = KeyEv { vk: 0xA0, scan: 0x2A, ext: false, down: false, time: 5010, injected: false, fake: false };
        assert_eq!(t.k.key(real_up, &mut out), Verdict::Pass);
        assert!(out.is_empty());

        // 3) 键盘跟随中 Shift+小键盘4（按下 VK_LEFT 0x25、松 Shift 后抬起 VK_NUMPAD4 0x64）：
        //    假 0x22A 吞掉，抬起后 remote_keys 和 phys_down 两个 vk 都清干净，鼠标收回不等超时
        let mut t = setup_follow();
        let e = t.start_kbd();
        let mk = |vk: u32, scan: u16, ext: bool, down: bool, fake: bool, time: u32| KeyEv {
            vk,
            scan,
            ext,
            down,
            time,
            injected: false,
            fake,
        };
        let mut out = vec![];
        assert_eq!(t.k.key(mk(0xA0, 0x2A, false, true, false, 100), &mut out), Verdict::Swallow);
        out.clear();
        assert_eq!(t.k.key(mk(0xA0, 0x2A, false, false, true, 105), &mut out), Verdict::Swallow);
        assert!(out.is_empty()); // 假 Shift 不发给对方
        assert!(t.k.phys_down[0xA0]); // 不破坏 phys_down
        assert_eq!(t.k.key(mk(0x25, 0x4B, false, true, false, 110), &mut out), Verdict::Swallow);
        assert_eq!(t.k.key(mk(0xA0, 0x2A, false, true, true, 115), &mut out), Verdict::Swallow);
        assert_eq!(t.k.key(mk(0xA0, 0x2A, false, false, false, 120), &mut out), Verdict::Swallow);
        assert_eq!(t.k.key(mk(0x64, 0x4B, false, false, false, 125), &mut out), Verdict::Swallow);
        assert!(!t.k.phys_down[0x25] && !t.k.phys_down[0x64]);
        assert!(!t.k.kbd.as_ref().unwrap().keys.remote_any());
        // 驱动中 Ctrl+Break（VK_CANCEL）按下、先松 Ctrl、再松 Pause（VK_PAUSE）：remote_keys 与 phys_down 都清干净
        let mut t = setup();
        let mut cfg = base_cfg();
        cfg.input.hotkey_vk = VK_PAUSE;
        t.msg(ToInput::Config(Box::new(cfg)));
        t.cross();
        let e2 = t.k.epoch;
        let mut out = vec![];
        assert_eq!(t.k.key(mk(0xA2, 0x1D, false, true, false, 200), &mut out), Verdict::Swallow);
        assert_eq!(t.k.key(mk(VK_CANCEL, 0x46, true, true, false, 210), &mut out), Verdict::Swallow);
        assert_eq!(t.k.key(mk(0xA2, 0x1D, false, false, false, 220), &mut out), Verdict::Swallow);
        out.clear();
        // 先松 Ctrl 后 Pause 自动重复：因为 phys_down[VK_CANCEL] 为真，不误触发 Pause 回本机热键
        assert_eq!(t.k.key(mk(VK_PAUSE, 0, false, true, false, 230), &mut out), Verdict::Swallow);
        assert!(t.k.driving());
        assert_eq!(out, vec![send_b(Msg::Key { epoch: e2, scan: 0, ext: false, vk: VK_PAUSE as u16, down: true })]);
        out.clear();
        assert_eq!(t.k.key(mk(VK_PAUSE, 0, false, false, false, 240), &mut out), Verdict::Swallow);
        assert!(!t.k.phys_down[VK_CANCEL as usize] && !t.k.phys_down[VK_PAUSE as usize]);
        assert!(!t.k.drive.as_ref().unwrap().keys.remote_any());

        // 4) 驱动中按着 LShift/RShift + 小键盘4 后推边回本机：系统在真正松开 Shift 前会补发假 Shift 按下（0x22A/0x236），
        //    必须因 swallow_keys[vk] 为真而吞掉（且不清 swallow_keys），再吞掉真正的 Shift 抬起，避免 Shift 卡死在本机
        for (vk, scan) in [(VK_LSHIFT, 0x2Au16), (VK_RSHIFT, 0x36u16)] {
            let mut t = setup();
            t.cross();
            let mut out = vec![];
            assert_eq!(t.k.key(mk(vk, scan, false, true, false, 300), &mut out), Verdict::Swallow);
            assert_eq!(t.k.key(mk(vk, scan, false, false, true, 305), &mut out), Verdict::Swallow);
            assert_eq!(t.k.key(mk(0x25, 0x4B, false, true, false, 310), &mut out), Verdict::Swallow);
            t.rel(-100, 0); // 推边回本机：swallow_keys[vk] = true
            assert!(!t.k.driving());
            assert!(t.k.swallow_keys[vk as usize]);
            out.clear();
            // 回家后系统补发假 Shift 按下：吞掉且保留 swallow_keys
            assert_eq!(t.k.key(mk(vk, scan, false, true, true, 320), &mut out), Verdict::Swallow);
            assert!(out.is_empty());
            assert!(t.k.swallow_keys[vk as usize]);
            // 真正的 Shift 抬起：吞掉并清掉 swallow_keys
            assert_eq!(t.k.key(mk(vk, scan, false, false, false, 325), &mut out), Verdict::Swallow);
            assert!(out.is_empty());
            assert!(!t.k.swallow_keys[vk as usize]);
            assert_eq!(t.k.key(mk(0x64, 0x4B, false, false, false, 330), &mut out), Verdict::Swallow);
            assert!(!t.k.swallow_keys[0x25] && !t.k.swallow_keys[0x64]);
        }

        // 5) 驱动中按着 LShift + 小键盘4 时关掉键盘共享（kbd_on = false，remote_keys[LShift] 仍为真）：
        //    假 LShift 按下也必须吞掉，不卡在本机，随后真正的 LShift 抬起照常发给对方
        let mut t = setup();
        t.cross();
        let e3 = t.k.epoch;
        let mut out = vec![];
        assert_eq!(t.k.key(mk(VK_LSHIFT, 0x2A, false, true, false, 400), &mut out), Verdict::Swallow);
        assert_eq!(t.k.key(mk(VK_LSHIFT, 0x2A, false, false, true, 405), &mut out), Verdict::Swallow);
        assert_eq!(t.k.key(mk(0x25, 0x4B, false, true, false, 410), &mut out), Verdict::Swallow);
        let mut cfg = base_cfg();
        cfg.share.keyboard = false;
        t.msg(ToInput::Config(Box::new(cfg)));
        out.clear();
        assert_eq!(t.k.key(mk(VK_LSHIFT, 0x2A, false, true, true, 420), &mut out), Verdict::Swallow);
        assert!(out.is_empty());
        assert_eq!(t.k.key(mk(VK_LSHIFT, 0x2A, false, false, false, 425), &mut out), Verdict::Swallow);
        assert_eq!(out, vec![send_b(Msg::Key { epoch: e3, scan: 0x2A, ext: false, vk: VK_LSHIFT as u16, down: false })]);
        let _ = e;
    }

    #[test]
    fn remote_device_classification() {
        // UU 远程 VHF（键/相对鼠/绝对鼠）、RDP、主流远控虚拟驱动 → Remote
        for name in [
            r"\\?\HID#HID_DEVICE_SYSTEM_VHF&Col01#2&10db5edb&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}",
            r"\\?\HID#HID_DEVICE_SYSTEM_VHF&Col02#2&10db5edb&0&0001#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
            r"\\?\HID#HID_DEVICE_SYSTEM_VHF&Col03#2&10db5edb&0&0002#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
            r"\\?\ROOT#RDP_MOU#0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
            r"\\?\ROOT#RDP_KBD#0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}",
            r"\\?\HID#PARSEC_VUSB#1&0&0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
            r"\\?\HID#ToDesk_Mouse#1&0&0000",
            r"\\?\HID#OraySunloginHid#1&0&0000",
            r"\\?\HID#UUYCINPUT#1&0&0000",
        ] {
            assert_eq!(classify_raw_device(name), DevKind::Remote, "{name}");
        }
        // 系统虚拟键盘与空路径 → Neutral（既不触发也不解除远控保护）
        assert_eq!(classify_raw_device(r"\\?\Microsoft Keyboard RID"), DevKind::Neutral);
        assert_eq!(classify_raw_device(""), DevKind::Neutral);
        // 物理 USB / 蓝牙外设 → Physical
        for name in [
            r"\\?\HID#VID_3554&PID_FB2A&MI_02#a&15544ba3&0&0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
            r"\\?\HID#VID_373B&PID_11EB&MI_00&Col01#a&2bc09c8a&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}",
            r"\\?\HID#QUARBORUNIVERSALKEYBOARDOUTPUT&Col03#1&c7b8052&0&0002#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
        ] {
            assert_eq!(classify_raw_device(name), DevKind::Physical, "{name}");
        }
    }

    #[test]
    fn injected_mouse_never_crosses_and_recovers_from_driving_and_kbd() {
        // 1) 在本机：SendInput 远控推到共享边绝不跨屏，也不发 Active
        let mut t = setup_follow();
        let (v, out) = t.mouse_cur(MouseKind::Move, EDGE, Point::new(1500, 500), true);
        assert_eq!((v, out), (Verdict::Pass, vec![]));
        assert!(!t.k.driving());
        assert!(t.k.remote_blocked());
        // 远控期间对方鼠标在用不抢本机键盘
        assert_eq!(t.msg(active_b(0)), vec![]);
        assert!(!t.k.kbd_out());

        // 2) 正在驱动对方时：防休眠 0~1px 抖动不打断驱动，也不发 Move；外设侧键宏照常转发
        let mut t = setup_follow();
        t.cross();
        let e = t.k.epoch;
        t.t += 100;
        assert_eq!(t.mouse_cur(MouseKind::Move, PARK, PARK, true), (Verdict::Pass, vec![]));
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(PARK.x + 1, PARK.y), PARK, true), (Verdict::Pass, vec![]));
        assert!(t.k.driving());
        let (v, out) = t.mouse(MouseKind::Button(Button::X1, true), PARK, true);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out, vec![send_b(Msg::Button { epoch: e, x: 0, y: 500, button: Button::X1, down: true })]);
        // 真正远控移动（> 4px）：立刻退出驱动、恢复光标可见，但不 SetCursor 强拉回边缘
        t.t += 600;
        let (v, out) = t.mouse_cur(MouseKind::Move, Point::new(400, 300), PARK, true);
        assert_eq!(v, Verdict::Pass);
        assert_eq!(out, vec![send_b(Msg::Leave { epoch: e }), Action::ShowCursor, Action::Driving(None)]);
        assert!(!t.k.driving());
        assert!(t.k.remote_blocked());

        // 3) 只转发键盘（kbd_follow）中：远控直接点按（手机触屏）立刻收回本机键盘，不发 Active
        let mut t = setup_follow();
        let e = t.start_kbd();
        t.t += 10;
        let (v, out) = t.mouse(MouseKind::Button(Button::Left, true), Point::new(500, 500), true);
        assert_eq!(v, Verdict::Pass);
        assert_eq!(out, kbd_leave(e));
        assert!(!t.k.kbd_out());
        assert!(t.k.remote_blocked());
        // 随后的远控按键直接落在本机
        let mut out = vec![];
        let kev = KeyEv { vk: 0x41, scan: 0x1E, ext: false, down: true, time: t.t + 10, injected: true, fake: false };
        assert_eq!(t.k.key(kev, &mut out), Verdict::Pass);
        assert!(out.is_empty());
    }

    #[test]
    fn raw_remote_vhf_guards_all_modes_and_physical_input_resumes() {
        // 启用 Raw Input 模式（同线上）：只有物理设备的 Raw Input 能解除 remote_guard，虚拟 HID 非注入事件不能误解除
        let mut t = setup_follow();
        t.k.set_raw_enabled(true);
        t.cross();
        let e = t.k.epoch;
        // 1) 驱动中收到 VHF Raw Input：立刻退出驱动（不强拉光标），后续 VHF 非注入鼠标推边不跨屏、不发 Active
        let mut out = vec![];
        t.k.raw_remote(t.t, &mut out);
        assert_eq!(out, vec![send_b(Msg::Leave { epoch: e }), Action::ShowCursor, Action::Driving(None)]);
        assert!(!t.k.driving());
        assert!(t.k.remote_blocked());
        t.t += 10;
        assert_eq!(t.mouse_cur(MouseKind::Move, EDGE, Point::new(1500, 500), false), (Verdict::Pass, vec![]));
        assert_eq!(t.k.refused, "正在远程控制");
        assert!(!t.k.driving());
        // 远控期间不劫持暂停热键（F8 / ScrollLock 照常打到本机）
        let hk = t.k.hotkey;
        assert_eq!(t.key(hk, true), (Verdict::Pass, vec![]));
        assert!(!t.k.paused);
        // 远控期间对方鼠标在用不抢本机键盘
        assert_eq!(t.msg(active_b(0)), vec![]);
        assert!(!t.k.kbd_out());

        // 2) 物理鼠标轻微桌面震动（≤ 12px 或间隔 > 500ms）不解除保护
        t.t += 10;
        t.k.raw_physical_move(5, t.t);
        t.t += 600;
        t.k.raw_physical_move(8, t.t);
        assert!(t.k.remote_blocked());
        // 物理鼠标真实移动（500ms 内累计 > 12px）立刻解除保护，恢复跨屏
        t.t += 10;
        t.k.raw_physical_move(8, t.t);
        assert!(!t.k.remote_blocked());
        t.cross();

        // 3) 被控 + 收到对方键盘时，VHF 远控进入：发纯 Yield（不发 Active）+ YieldKbd
        let mut t = setup_follow();
        t.k.set_raw_enabled(true);
        t.msg(driven_b(true));
        t.msg(kbd_in_b(true));
        let mut out = vec![];
        t.k.raw_remote(t.t, &mut out);
        assert_eq!(out, vec![Action::Yield, Action::YieldKbd]);
        // 物理键盘按下立刻解除保护
        t.k.raw_physical_active();
        assert!(!t.k.remote_blocked());
    }

    #[test]
    fn rdp_session_blocks_sharing_and_recovers_after_disconnect() {
        let mut t = setup_follow();
        t.k.set_raw_enabled(true);
        t.cross();
        let e = t.k.epoch;
        let mut out = vec![];
        t.k.poll_rdp(true, t.t, &mut out);
        assert_eq!(out, vec![send_b(Msg::Leave { epoch: e }), Action::ShowCursor, Action::Driving(None)]);
        assert!(t.k.remote_blocked());
        // RDP 期间即使收到物理标记也不解除
        t.k.raw_physical_active();
        assert!(t.k.remote_blocked());
        assert_eq!(t.mv(EDGE.x, EDGE.y), (Verdict::Pass, vec![]));
        assert_eq!(t.k.refused, "远程桌面会话中");
        assert_eq!(t.msg(active_b(0)), vec![]);
        // 断开 RDP（切回本地控制台）：立刻恢复
        out.clear();
        t.k.poll_rdp(false, t.t + 250, &mut out);
        assert!(!t.k.remote_blocked());
        t.cross();
    }

    // ───── 多机（Issue #3） ─────

    #[test]
    fn multi_pc_three_node_chain_crossing_and_return_home() {
        // 水平三机：A(0,0) - B(1920,0) - C(3840,0)
        let mut t = setup();
        let mut cfg = base_cfg();
        cfg.canvas.nodes.insert(LOCAL_ID.into(), NodePos { x: 0, y: 0, scale: 1.0 });
        cfg.canvas.nodes.insert(PEER_B.into(), NodePos { x: 1920, y: 0, scale: 1.0 });
        cfg.canvas.nodes.insert(PEER_C.into(), NodePos { x: 3840, y: 0, scale: 1.0 });
        t.msg(ToInput::Config(Box::new(cfg)));
        t.msg(peer_up(PEER_C, desk(), crate::proto::CAP_MULTI));

        // 1) A -> B
        t.cross();
        let e_b = t.k.epoch;
        assert_eq!(t.k.driving_target(), Some(PEER_B));

        // 2) 在 B 推到 B 的右边 → 直接串联切换到 C（不 ShowCursor、不 SetCursor，继续停放）
        t.rel(1910, 0); // B 上到 x=1910
        let (v, out) = t.rel(20, 0);
        assert_eq!(v, Verdict::Swallow);
        let e_c = e_b + 1;
        assert_eq!(
            out,
            vec![
                send_to(PEER_B, Msg::Leave { epoch: e_b }),
                send_to(PEER_C, Msg::Enter { epoch: e_c, x: 0, y: 500, prev: 0 }),
                Action::Driving(Some(PEER_C.into())),
            ]
        );
        assert_eq!(t.k.driving_target(), Some(PEER_C));
        assert!(t.k.parked());

        // 3) 在 C 移动，然后往左推穿 C 左边 → 直接切回 B
        let (_, out) = t.rel(10, 0);
        assert_eq!(out, vec![Action::Move { target: PEER_C.into(), epoch: e_c, seq: 1, x: 10, y: 500 }]);
        let (_, out) = t.rel(-20, 0);
        let e_b2 = e_c + 1;
        assert_eq!(
            out,
            vec![
                send_to(PEER_C, Msg::Leave { epoch: e_c }),
                send_to(PEER_B, Msg::Enter { epoch: e_b2, x: 1919, y: 500, prev: 0 }),
                Action::Driving(Some(PEER_B.into())),
            ]
        );
        assert_eq!(t.k.driving_target(), Some(PEER_B));

        // 4) 从 B 推回左边缘 → 回到 A
        t.rel(-1915, 0); // 到 B x=4
        let (_, out) = t.rel(-10, 0);
        assert_eq!(out, back_actions(e_b2, Point::new(1918, 500)));
        assert!(!t.k.driving());
    }

    #[test]
    fn multi_pc_disarm_side_allows_other_edge() {
        // C(-1920,0) - A(0,0) - B(1920,0)
        let mut t = setup();
        let mut cfg = base_cfg();
        cfg.canvas.nodes.insert(LOCAL_ID.into(), NodePos { x: 0, y: 0, scale: 1.0 });
        cfg.canvas.nodes.insert(PEER_B.into(), NodePos { x: 1920, y: 0, scale: 1.0 });
        cfg.canvas.nodes.insert(PEER_C.into(), NodePos { x: -1920, y: 0, scale: 1.0 });
        t.msg(ToInput::Config(Box::new(cfg)));
        t.msg(peer_up(PEER_C, desk(), crate::proto::CAP_MULTI));

        // 先跨到 B 再推边回到 A 右边：只撤防 Right 边
        t.cross();
        t.rel(-10, 0);
        assert!(!t.k.driving());
        assert_eq!(t.k.disarm, Disarm::Side(Side::Right));
        // 立刻贴着 A 左边跨向 C（直接跳到左边缘）：不被 Right 撤防阻挡
        t.t += 8;
        let (v, out) = t.mouse_cur(MouseKind::Move, Point::new(-5, 500), Point::new(0, 500), false);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(t.k.driving_target(), Some(PEER_C));
        assert!(out.contains(&Action::Driving(Some(PEER_C.into()))));
    }

    #[test]
    fn multi_pc_kbd_switch_and_idle_peer_down_isolation() {
        // B 和 C 都支持 CAP_KBD
        let mut t = setup_follow();
        t.msg(peer_up(PEER_C, desk(), crate::proto::CAP_KBD | crate::proto::CAP_MULTI));
        // 1) C 活跃 → 键盘打到 C
        let e1 = t.k.epoch + 1;
        assert_eq!(t.msg(ToInput::PeerActive { node_id: PEER_C.into(), epoch: 0 }), kbd_enter_to(PEER_C, e1));
        assert_eq!(t.k.kbd_target(), Some(PEER_C));
        // 2) B 活跃 → 释放 C、切到 B
        let e2 = e1 + 1;
        let mut want = kbd_leave_to(PEER_C, e1);
        want.extend(kbd_enter_to(PEER_B, e2));
        assert_eq!(t.msg(active_b(0)), want);
        assert_eq!(t.k.kbd_target(), Some(PEER_B));

        // 3) 驱动 B 期间 C 断线：不打断对 B 的驱动
        t.cross();
        assert_eq!(t.k.driving_target(), Some(PEER_B));
        assert_eq!(t.msg(ToInput::PeerDown { node_id: PEER_C.into() }), vec![]);
        assert_eq!(t.k.driving_target(), Some(PEER_B));
    }

    #[test]
    fn per_peer_pause_isolates_single_peer_while_keeping_other_peers_active() {
        // C(-1920,0) - A(0,0) - B(1920,0)
        let mut t = setup_follow();
        let mut cfg = base_cfg();
        cfg.input.kbd_follow = true;
        cfg.canvas.nodes.insert(LOCAL_ID.into(), NodePos { x: 0, y: 0, scale: 1.0 });
        cfg.canvas.nodes.insert(PEER_B.into(), NodePos { x: 1920, y: 0, scale: 1.0 });
        cfg.canvas.nodes.insert(PEER_C.into(), NodePos { x: -1920, y: 0, scale: 1.0 });
        t.msg(ToInput::Config(Box::new(cfg)));
        t.msg(peer_up(PEER_C, desk(), crate::proto::CAP_KBD | crate::proto::CAP_MULTI));

        // 1) 正在驱动 B 时单独暂停 B：立即退出驱动并归还光标
        t.cross();
        let e_b = t.k.epoch;
        assert_eq!(t.k.driving_target(), Some(PEER_B));
        let pause_actions = t.msg(ToInput::PeerPause { node_id: PEER_B.into(), paused: true });
        assert!(pause_actions.contains(&send_to(PEER_B, Msg::Leave { epoch: e_b })));
        assert!(pause_actions.contains(&Action::ShowCursor));
        assert!(pause_actions.contains(&Action::Driving(None)));
        assert!(!t.k.driving());

        // 2) B 暂停后：推右边缘不再跨入 B（但因未暂停的 C 支持 CAP_KBD，本机物理移动仍向未暂停节点发 Active），
        //    B 发 Active 也不抢键盘；推左边缘仍可正常跨入未暂停的 C
        t.t += 600;
        assert_eq!(t.mv(EDGE.x, EDGE.y), (Verdict::Pass, vec![Action::Active]));
        assert_eq!(t.k.refused, "该设备已暂停共享");
        assert_eq!(t.msg(active_b(0)), vec![]);
        assert!(!t.k.kbd_out());

        let (v_c, out_c) = t.mouse_cur(MouseKind::Move, Point::new(-5, 500), Point::new(0, 500), false);
        assert_eq!(v_c, Verdict::Swallow);
        assert_eq!(t.k.driving_target(), Some(PEER_C));
        assert!(out_c.contains(&Action::Driving(Some(PEER_C.into()))));

        // 3) 回到本机后把 C 也单独暂停（此时已连对端全部被单独暂停）：物理移动不再发 Active，按热键一键解除所有单机暂停
        t.rel(1925, 0);
        assert!(!t.k.driving());
        t.msg(ToInput::PeerPause { node_id: PEER_C.into(), paused: true });
        t.t += 600;
        assert_eq!(t.mv(EDGE.x, EDGE.y), (Verdict::Pass, vec![]));
        let hk = t.k.hotkey;
        assert_eq!(t.key(hk, true), (Verdict::Swallow, vec![Action::ClearPeerPauses]));
        let _ = t.key(hk, false);
        t.t += 400;
        t.cross();
        assert_eq!(t.k.driving_target(), Some(PEER_B));
    }

    #[test]
    fn shielded_phantom_monitor_crosses_directly_to_peer_above_and_clamps_during_disarm() {
        // 真实复现场景：Win 笔记本 [0,0,2560,1600] 上方原本有虚空 4K 屏 [-546,-2160,3294,0]，
        // 屏蔽后本机活跃桌面仅剩 [0,0,2560,1600]，Mac mini [0,0,1920,1080] 摆在正上方 (320, -1080)。
        let mut cfg = base_cfg();
        cfg.hidden_monitors.insert("-546,-2160,3294,0".into());
        cfg.canvas.nodes.insert(LOCAL_ID.into(), NodePos { x: 0, y: 0, scale: 1.0 });
        cfg.canvas.nodes.insert(PEER_B.into(), NodePos { x: 320, y: -1080, scale: 1.0 });
        let active_laptop = Desk::new(vec![Rect::new(0, 0, 2560, 1600)]);
        let mac_desk = Desk::new(vec![Rect::new(0, 0, 1920, 1080)]);
        let mut t = T {
            k: Kvm::new(active_laptop, &cfg, 1, Box::new(|_| false)),
            held: Rc::new(RefCell::new([false; 256])),
            probes: Rc::new(Cell::new(0)),
            t: 1000,
        };
        t.msg(peer_up(PEER_B, mac_desk, crate::proto::CAPS));

        // 1) 光标在笔记本上沿附近向上推入虚空屏区域 y=-12：必须吞掉并直接跨入上方 Mac mini！
        let (v, out) = t.mouse_cur(MouseKind::Move, Point::new(1280, -12), Point::new(1280, 10), false);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(t.k.driving_target(), Some(PEER_B));
        assert!(out.iter().any(|a| matches!(a, Action::SendTo { target, msg: Msg::Enter { y: 1079, .. } } if target == PEER_B)));

        // 2) 从 Mac mini 下沿返回本机笔记本（落点在 (1280, 1)，且上边缘进入 disarm 防回弹窗口）
        t.t += 100;
        let _ = t.rel(0, 20);
        assert!(!t.k.driving());

        // 3) disarm 窗口内轻微上推 4px 到 y=-3（原本会滑进 Windows 虚空 4K 屏）：
        //    因已屏蔽物理屏，必须把光标钳回 (1280, 0) 并吞掉事件，绝不漏入虚空屏！
        t.t += 20;
        let (v2, out2) = t.mouse_cur(MouseKind::Move, Point::new(1280, -3), Point::new(1280, 1), false);
        assert_eq!(v2, Verdict::Swallow);
        assert!(!t.k.driving());
        assert_eq!(out2, vec![Action::SetCursor(Point::new(1280, 0))]);
    }

    #[test]
    fn edge_approach_prewarms_peer_once_per_cooldown() {
        let mut t = setup(); // PEER_B 在右侧 (x=1919)
        // 远离边界：不触发预热
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(1500, 500), Point::new(1400, 500), false), (Verdict::Pass, vec![]));
        // 在边界 240px 内但往左（远离边界）移动：不触发预热
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(1750, 500), Point::new(1800, 500), false), (Verdict::Pass, vec![]));
        // 靠左边界且往左移动，但左侧没有对端：不触发预热
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(100, 500), Point::new(150, 500), false), (Verdict::Pass, vec![]));
        // 靠右边界 240px 内且向右（朝对端）移动：触发一次 WarmPeer
        assert_eq!(
            t.mouse_cur(MouseKind::Move, Point::new(1800, 500), Point::new(1750, 500), false),
            (Verdict::Pass, vec![Action::WarmPeer { target: PEER_B.into() }])
        );
        // 冷却期内继续靠右移动：不重复触发
        t.t += 200;
        assert_eq!(t.mouse_cur(MouseKind::Move, Point::new(1850, 500), Point::new(1800, 500), false), (Verdict::Pass, vec![]));
        // 过冷却期后再次朝边界移动：再次触发
        t.t += PREWARM_COOLDOWN_MS as u32 + 10;
        assert_eq!(
            t.mouse_cur(MouseKind::Move, Point::new(1880, 500), Point::new(1850, 500), false),
            (Verdict::Pass, vec![Action::WarmPeer { target: PEER_B.into() }])
        );
    }

    #[test]
    fn high_polling_park_burst_and_inverted_split_events_do_not_jump_cursor() {
        let mut t = setup();
        t.cross_unparked();
        let e = t.k.epoch;
        assert_eq!(t.hidden(e, EDGE), vec![Action::SetCursor(PARK)]);
        // 模拟高回报率鼠标（1000Hz~4000Hz）在停放后连续到达 10 个残留边缘坐标事件：全部吞掉，绝不产生 ±960px 跳变
        for i in 0..10 {
            t.t += 1;
            assert_eq!(
                t.mouse_cur(MouseKind::Move, Point::new(EDGE.x + (i % 3), EDGE.y), PARK, false),
                (Verdict::Swallow, vec![])
            );
        }
        // 反向分裂事件（pt 已在中心 PARK，但 cur 仍滞留在 EDGE）：同样吞掉，绝不把 +960px 误判成跨屏或回弹
        t.t += 1;
        assert_eq!(
            t.mouse_cur(MouseKind::Move, Point::new(PARK.x + 2, PARK.y), EDGE, false),
            (Verdict::Swallow, vec![])
        );
        // 第一个 pt 与 cur 同在 PARK 侧的真实事件：照常转发并立刻解除 park_guard
        t.t += 1;
        assert_eq!(
            t.mouse_cur(MouseKind::Move, Point::new(PARK.x + 5, PARK.y), PARK, false),
            (Verdict::Swallow, vec![move_b(e, 1, 5, 500)])
        );
    }

    #[test]
    fn return_home_swallows_stale_center_park_events_without_teleporting_to_center() {
        let mut t = setup();
        t.cross();
        let e = t.k.epoch;
        t.rel(5, 0);
        // 滑回本机：应落在本机右边缘内侧 (1918, 500)
        let (v, out) = t.rel(-10, 0);
        assert_eq!(v, Verdict::Swallow);
        assert_eq!(out, back_actions(e, Point::new(1918, 500)));
        assert!(!t.k.driving());
        // 1ms 后队列里残留多个停放点（屏幕中心 PARK，含快速甩动偏移 350px）的旧移动事件（此时 GetCursorPos 已在落点 1918,500）：
        // 必须全部吞掉，绝不能放行把本机光标瞬移回屏幕正中
        for dx in [6, 12, 18, -350] {
            t.t += 1;
            assert_eq!(
                t.mouse_cur(MouseKind::Move, Point::new(PARK.x + dx, PARK.y), Point::new(1918, 500), false),
                (Verdict::Swallow, vec![])
            );
        }
        // 光标真正落回本机边缘 (1918, 500) 附近后，正常移动立即放行并解除保护
        t.t += 1;
        assert_eq!(
            t.mouse_cur(MouseKind::Move, Point::new(1900, 500), Point::new(1918, 500), false),
            (Verdict::Pass, vec![])
        );
    }
}
