//! 被控端：把对方发来的输入注入本机（SendInput）。可从任意线程调用（内部 Mutex）。
//!
//! 规则：
//! - 所有注入事件的 dwExtraInfo = proto::INJECT_MARK，让本机钩子忽略它们。
//! - 鼠标位置用 MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK，
//!   坐标按虚拟桌面（GetSystemMetrics SM_XVIRTUALSCREEN/SM_YVIRTUALSCREEN/SM_CXVIRTUALSCREEN/SM_CYVIRTUALSCREEN）
//!   归一化到 0..65535：nx = (x - vx) * 65536 / vw + 1（i64 计算，钳在 0..=65535）。
//!   系统反算像素是 nx * vw / 65536 向下取整，+1 保证不会落到前一个像素。
//! - Button/Wheel 先移动到消息里的 (x, y) 再按下/抬起/滚动（同一次 SendInput 里两个 INPUT）。
//! - Key：scan != 0 时用 KEYEVENTF_SCANCODE（ext 时加 KEYEVENTF_EXTENDEDKEY）；scan == 0 时用 vk。
//!   vk > 0xFF 或 scan > 0x1FF 的畸形消息丢弃；按着的键最多记 MAX_KEYS 个，记满了新按下的键不注入。
//! - 记录本机被按下还没抬起的键（(scan, ext, vk)）和鼠标按钮；leave / stale / release_all / 会话断开时全部抬起，
//!   防止卡键。抬起的键里有 Alt/Win 时，先注入掩码键 vk 0xE8 按下抬起，免得弹出菜单栏/开始菜单。
//! - epoch 不等于当前 epoch 的消息丢弃；Move 只接受同一 epoch 内 seq 更大的。
//! - 带时间戳的 Move 进平滑播放（smooth::Playout）：到点的当场在调用线程注入，没到点的由 inject-play 线程
//!   按时注入。Button/Wheel 带着最新位置，先清掉排着的旧位置；enter/leave/会话变化时整个重来。
//! - enter 时通知 input 线程 ToInput::Driven(true)，leave/release_all 时 Driven(false)，并更新 hub.status.driven。
//!   这两个通知在持锁时发出（都不阻塞），并发的 enter/leave 不会把顺序弄反。
//!   当前被接管的轮次记在 DRIVEN_EPOCH，input 线程发 Yield 时带上（`driven_epoch()`）。
//! - enter 时不接管、直接回 Msg::Yield{epoch}（不移动光标）：本机暂停共享；或本机最近 LOCAL_BUSY_MS 内
//!   有物理输入（input 线程记录，`input::last_physical_input`）——两边同时有人操作时别抢。
//! - SendInput 返回 0 / 少于请求数（锁屏/UAC 安全桌面、前台是管理员窗口被 UIPI 拦截）不要重试循环，直接放弃这一次，
//!   并回 Msg::Yield{epoch} 让对方回去（最多每 FAIL_YIELD_MS 一次），免得两边光标脱节；
//!   抬起没注入成功的键/按钮留在记录里，下次 enter/leave/release_all 再抬。
//! - 键盘跟随（只收键盘）：kbd_enter 后接受这一轮（kbd epoch）的 Key，不移动光标、不进入被控状态（本机鼠标照常用、
//!   照常能跨屏）。kbd_leave / enter / 会话变化 / release_all 结束它并抬起按着的键。开始/结束都在持锁时通知
//!   input 线程 ToInput::KbdIn（set_kbd 统一出口，不会漏）。当前轮次记在 KBD_EPOCH（`kbd_epoch()`）。
//!   本机暂停时 kbd_enter 直接回 Yield{epoch}。新的一轮一开始就弹“键盘”提示（ToDesktop::KbdNote），
//!   不等打字；从驱动直接转过来的（prev 接上）键盘本来就在这台，不弹。
//!   对方跨屏过来（enter_from 新的一轮）也弹；从只收键盘转过来的（prev 接上）不弹。

use crate::hub::{Hub, ToInput};
use crate::proto::{Button, INJECT_MARK, Msg};
use crate::smooth::{self, Item, Playout};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// 一个按着的键：(scan, ext, vk)。
type KeyId = (u16, bool, u16);

/// 按着的键最多记这么多个（真键盘不可能更多；防对方畸形数据把表撑大）。
const MAX_KEYS: usize = 64;
const MAX_VK: u16 = 0xFF;
const MAX_SCAN: u16 = 0x1FF;
/// 注入失败时回 Yield 的最小间隔。
const FAIL_YIELD_MS: u32 = 1000;
/// 抬起前要先注入掩码键的 Alt/Win。
const MENU_VKS: [u16; 5] = [0x12, 0xA4, 0xA5, 0x5B, 0x5C];
/// 未分配的虚拟键，用来打断 Alt/Win 单按（同 AutoHotkey 的 vkE8）。
const VK_MASK: u16 = 0xE8;
const VK_CANCEL: u16 = 0x03;
const VK_PAUSE: u16 = 0x13;
const VK_SNAPSHOT: u16 = 0x2C;
const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;
const VK_APPS: u16 = 0x5D;
const VK_SLEEP: u16 = 0x5F;
const VK_MULTIPLY: u16 = 0x6A;
const VK_DIVIDE: u16 = 0x6F;
const VK_NUMLOCK: u16 = 0x90;
const VK_SCROLL: u16 = 0x91;
const VK_LSHIFT: u16 = 0xA0;
const VK_RSHIFT: u16 = 0xA1;
const VK_LCONTROL: u16 = 0xA2;
const VK_RCONTROL: u16 = 0xA3;
const VK_LMENU: u16 = 0xA4;
const VK_RMENU: u16 = 0xA5;
const VK_BROWSER_BACK: u16 = 0xA6;
const VK_LAUNCH_APP2: u16 = 0xB7;

/// 本机正在接收对方键盘的轮次（只收键盘；0 = 没有）。
static KBD_EPOCH: AtomicU32 = AtomicU32::new(0);
static KBD_TARGET: Mutex<Option<String>> = Mutex::new(None);

/// 本机正在接收对方键盘的轮次（0 = 没有）：本机要请对方收回键盘时 Yield 带上它。
pub fn kbd_epoch() -> u32 {
    KBD_EPOCH.load(Ordering::Relaxed)
}

/// 当前正在向本机只转发键盘的对端 `node_id`。
pub fn kbd_node_id() -> Option<String> {
    KBD_TARGET.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 本机当前（或最近一次）被接管的轮次。
static DRIVEN_EPOCH: AtomicU32 = AtomicU32::new(0);
static DRIVEN_TARGET: Mutex<Option<String>> = Mutex::new(None);

/// 本机当前（或最近一次）被接管的轮次：暂停或远控保护发 Yield 时带上它。
pub fn driven_epoch() -> u32 {
    DRIVEN_EPOCH.load(Ordering::Relaxed)
}

/// 当前正在控制本机的对端 `node_id`。
pub fn driven_node_id() -> Option<String> {
    DRIVEN_TARGET.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[derive(Default)]
struct Inner {
    /// 所有活跃会话：sid -> node_id（多机同时连接）。
    sessions: HashMap<u64, String>,
    /// 当前正在驱动本机鼠标的会话号与对端 node_id。
    active_sid: Option<u64>,
    active_node_id: Option<String>,
    epoch: u32,
    /// 当前 epoch 内收到的最大 Move seq。
    seq: u32,
    keys: Vec<KeyId>,
    /// Left, Right, Middle, X1, X2
    buttons: [bool; 5],
    /// 上次因注入失败回 Yield 的时间
    fail_yield: Option<u32>,
    /// 鼠标位置平滑播放
    play: Playout,
    /// `play` 里保留的抖动分布所属会话（换会话时完整清零，同会话再次跨入时保留先验）
    play_sid: Option<u64>,
    /// 正在只收键盘的会话号、对端 node_id 与轮次（键盘跟随）
    kbd_sid: Option<u64>,
    kbd_node_id: Option<String>,
    kbd: Option<u32>,
    /// 这一轮只收键盘已经弹过“键盘 已收回”
    kbd_lost: bool,
}

impl Inner {
    #[cfg(test)]
    fn is_active(&self) -> bool {
        self.active_sid.is_some()
    }

    /// 本条消息属于当前接管（匹配会话与轮次）吗？
    fn current_sid(&self, sid: u64, epoch: u32) -> bool {
        self.active_sid == Some(sid) && epoch == self.epoch
    }

    /// 这个按键属于当前接管或当前只收键盘的会话与轮次吗？
    fn key_ok(&self, sid: u64, epoch: u32) -> bool {
        self.current_sid(sid, epoch) || (self.kbd_sid == Some(sid) && self.kbd == Some(epoch))
    }

    fn session_node(&self, sid: u64) -> Option<String> {
        self.sessions.get(&sid).cloned()
    }

    /// 这个键能按下吗：已经记着（自动重复）或表还没满。
    fn can_press(&self, k: KeyId) -> bool {
        self.keys.len() < MAX_KEYS || self.find_key(k).is_some()
    }

    fn find_key(&self, k: KeyId) -> Option<usize> {
        self.keys.iter().position(|&h| same_key(h, k))
    }

    /// 查找同一物理键的成对按下记录（Pause ↔ Ctrl+Break，先松/后按 Ctrl 时 vk 会切换）。
    fn find_paired(&self, vk: u16) -> Option<KeyId> {
        let other = pause_cancel_pair(vk)?;
        self.keys.iter().copied().find(|h| h.2 == other)
    }

    /// 记录按键状态（没见过按下的抬起照样注入，无害）。
    fn track_key(&mut self, k: KeyId, down: bool) {
        let pos = self.find_key(k);
        match (down, pos) {
            (true, None) if self.keys.len() < MAX_KEYS => self.keys.push(k),
            (false, Some(i)) => {
                self.keys.remove(i);
            }
            _ => {}
        }
    }

    fn holds_any(&self) -> bool {
        !self.keys.is_empty() || self.buttons.iter().any(|b| *b)
    }

    /// 取出所有按着的键（按按下的逆序抬起）和按钮，并清空记录。
    fn take_held(&mut self) -> (Vec<KeyId>, Vec<Button>) {
        let mut keys = std::mem::take(&mut self.keys);
        keys.reverse();
        let mut btns = Vec::new();
        for (i, held) in self.buttons.iter_mut().enumerate() {
            if std::mem::take(held) {
                btns.push(BUTTONS[i]);
            }
        }
        (keys, btns)
    }

    /// 抬起没注入成功：放回记录（keys 是 take_held 的抬起顺序），下次再抬。
    fn put_back(&mut self, keys: &[KeyId], btns: &[Button]) {
        for k in keys {
            if self.find_key(*k).is_none() {
                self.keys.insert(0, *k);
            }
        }
        for b in btns {
            self.buttons[button_index(*b)] = true;
        }
    }
}

const BUTTONS: [Button; 5] = [Button::Left, Button::Right, Button::Middle, Button::X1, Button::X2];

fn button_index(b: Button) -> usize {
    match b {
        Button::Left => 0,
        Button::Right => 1,
        Button::Middle => 2,
        Button::X1 => 3,
        Button::X2 => 4,
    }
}

/// 用到的系统调用（测试时换成假的，不真的注入）。
#[derive(Clone, Copy)]
struct Sys {
    send: fn(&[INPUT]) -> u32,
    /// 本机某虚拟键此刻是否按着（GetAsyncKeyState；小键盘扫描码抬起后检查残留 vk 用）。
    vk_down: fn(u16) -> bool,
    /// 本机正处于远程桌面会话或刚收到远控输入
    remote_busy: fn() -> bool,
    now: fn() -> u32,
}

fn tick() -> u32 {
    unsafe { GetTickCount() }
}

#[cfg_attr(test, allow(dead_code))]
fn vk_down(vk: u16) -> bool {
    (unsafe { GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
}

#[cfg_attr(test, allow(dead_code))]
const REAL: Sys = Sys {
    send,
    vk_down,
    remote_busy: crate::input::remote_busy,
    now: tick,
};

pub struct Injector {
    hub: Arc<Hub>,
    inner: Mutex<Inner>,
    /// 叫醒 inject-play（有排着的位置了）
    play_cv: Condvar,
    sys: Sys,
}

impl Injector {
    pub fn new(hub: Arc<Hub>) -> Self {
        // 测试里（net 的端到端测试也会建 Injector）绝不能真的注入：否则跑 cargo test 会挪动本机光标、往前台窗口打字
        #[cfg(test)]
        let sys = Sys { send: |i| i.len() as u32, vk_down: |_| false, remote_busy: || false, now: tick };
        #[cfg(not(test))]
        let sys = REAL;
        Self { hub, inner: Mutex::new(Inner::default()), play_cv: Condvar::new(), sys }
    }

    /// 起 inject-play 线程：按时注入平滑缓冲里没到点的位置。
    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        let _ = std::thread::Builder::new().name("inject-play".into()).spawn(move || me.run_play());
    }

    fn run_play(&self) {
        crate::sys::boost_thread(true);
        let mut g = self.lock();
        loop {
            let now = smooth::now_us();
            g = match self.play(&mut g, now) {
                None => self.play_cv.wait(g).unwrap_or_else(|e| e.into_inner()),
                Some(w) => {
                    let d = Duration::from_micros((w - now).max(0) as u64);
                    self.play_cv.wait_timeout(g, d).unwrap_or_else(|e| e.into_inner()).0
                }
            };
        }
    }

    /// 推进平滑播放，注入到点的位置（持锁）。返回下次该醒的时刻。
    fn play(&self, g: &mut Inner, now: i64) -> Option<i64> {
        let (it, wake) = g.play.poll(now);
        if let Some(it) = it {
            if let Some(sid) = g.active_sid
                && g.epoch == it.epoch
                && it.seq > g.seq
            {
                g.seq = it.seq;
                if (self.sys.send)(&[move_input(it.x, it.y)]) != 1 {
                    self.failed(g, sid);
                }
            }
        }
        wake
    }

    /// 平滑播放重置（持锁）。`keep_prior` 为 true 时保留同会话已学到的网络抖动分布，减少闲置再跨入时的首秒卡顿。
    fn reset_play(&self, g: &mut Inner, keep_prior: bool) {
        let st = g.play.stats;
        if st.pushed > 0 {
            crate::log!(
                "鼠标平滑：收 {} 个，注入 {} 次，大断流跳过 {} 次，最大缓冲 {:.1}ms",
                st.pushed,
                st.injected,
                st.snapped,
                st.max_delay as f64 / 1000.0
            );
        }
        if keep_prior {
            g.play.soft_reset();
        } else {
            g.play.reset();
            g.play_sid = None;
        }
        g.play.stats = Default::default();
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 持锁时调用（参数只为证明持锁）：通知 input 线程、更新状态，都不阻塞，顺序与锁内变化一致。
    fn set_driven(&self, _g: &MutexGuard<'_, Inner>, node_id: Option<String>) {
        let active = node_id.is_some();
        *DRIVEN_TARGET.lock().unwrap_or_else(|e| e.into_inner()) = node_id.clone();
        self.hub.to_input(ToInput::Driven { active, node_id: node_id.clone() });
        self.hub.set_status(|s| {
            s.driven = active;
            s.driven_by = node_id;
        });
    }

    /// 持锁时调用：只收键盘开始/结束（统一出口，变化时通知 input 线程，顺序与锁内变化一致）。
    fn set_kbd(&self, g: &mut Inner, sid: Option<u64>, node_id: Option<String>, kbd: Option<u32>) {
        let was_active = g.kbd.is_some();
        let was_id = g.kbd_node_id.clone();
        g.kbd_sid = sid;
        g.kbd_node_id = node_id.clone();
        g.kbd = kbd;
        g.kbd_lost = false;
        KBD_EPOCH.store(kbd.unwrap_or(0), Ordering::Relaxed);
        *KBD_TARGET.lock().unwrap_or_else(|e| e.into_inner()) = node_id.clone();
        let now_active = kbd.is_some();
        if was_active != now_active || was_id != node_id {
            self.hub.to_input(ToInput::KbdIn { active: now_active, node_id: node_id.clone() });
            self.hub.set_status(|s| s.kbd_in_id = node_id);
        }
    }

    /// 只收键盘时对方的键盘意外断了（对方没动静、注入失败）：本机也弹“键盘 已收回”，每轮一次。
    fn kbd_lost_note(&self, g: &mut Inner) {
        if g.kbd.is_some() && !g.kbd_lost {
            g.kbd_lost = true;
            self.hub.to_desktop(crate::hub::ToDesktop::KbdNote(false));
        }
    }

    /// 注入失败（安全桌面、UIPI）：请对方回去，最多每 FAIL_YIELD_MS 一次。
    fn failed(&self, g: &mut Inner, sid: u64) {
        let e = g.epoch;
        self.failed_at(g, sid, e);
    }

    /// 同 failed，Yield 定向发往指定会话的对端，带指定轮次（只收键盘时是键盘轮次）。
    fn failed_at(&self, g: &mut Inner, sid: u64, epoch: u32) {
        let now = (self.sys.now)();
        if g.fail_yield.is_some_and(|t| now.wrapping_sub(t) < FAIL_YIELD_MS) {
            return;
        }
        g.fail_yield = Some(now);
        crate::log!("注入失败（前台是管理员窗口、锁屏或 UAC？），请对方放手");
        if let Some(target) = g.session_node(sid) {
            self.hub.send_to(target, Msg::Yield { epoch });
        }
    }

    /// 小键盘非扩展双态键扫描码抬起后，检查本机 GetAsyncKeyState 里是否仍有另一侧 vk 卡着（例如 Shift/NumLock 变化、
    /// 自动重复导致数字 vk 和导航 vk 都被按下、或两端 NumLock 状态不同）。若对应的扩展导航键此刻也按着，不误抬导航 vk。
    fn numpad_stuck_vks(&self, g: &Inner, scan: u16, ext: bool) -> Vec<KeyId> {
        let Some((digit, nav)) = numpad_pair(scan, ext) else {
            return Vec::new();
        };
        let ext_nav_held = g.keys.iter().any(|h| h.0 == scan && h.1);
        let mut out = Vec::new();
        if (self.sys.vk_down)(digit) {
            out.push((0, false, digit));
        }
        if !ext_nav_held && (self.sys.vk_down)(nav) {
            out.push((0, false, nav));
        }
        out
    }

    /// 抬起所有记录中按着的键和按钮（持锁调用）。没注入成功的放回记录。
    fn release(&self, g: &mut Inner) {
        let (keys, btns) = g.take_held();
        let (v, pre) = release_inputs(&keys, &btns);
        if v.is_empty() {
            return;
        }
        let n = ((self.sys.send)(&v) as usize).saturating_sub(pre);
        let (rk, rb) = unsent(&keys, &btns, n);
        g.put_back(rk, rb);
        let nk = n.min(keys.len());
        let mut extras = Vec::new();
        for &k in &keys[..nk] {
            let (scan, ext, _) = normalize_key(k);
            for id in self.numpad_stuck_vks(g, scan, ext) {
                if !extras.contains(&id) {
                    extras.push(id);
                }
            }
        }
        if !extras.is_empty() {
            let inputs: Vec<INPUT> = extras.iter().map(|&id| key_input(id, false)).collect();
            let m = (self.sys.send)(&inputs) as usize;
            if m < extras.len() {
                g.put_back(&extras[m..], &[]);
            }
        }
    }

    #[cfg(test)]
    pub fn enter(&self, sid: u64, epoch: u32, x: i32, y: i32) {
        self.enter_from(sid, epoch, x, y, 0)
    }

    /// 只抬起按着的鼠标按钮（键留着）。
    fn release_buttons(&self, g: &mut Inner) {
        let keys = std::mem::take(&mut g.keys);
        self.release(g);
        g.keys = keys;
    }

    /// 判断全局或指定对端是否处于暂停共享状态。
    fn is_peer_paused(&self, node_id: &str) -> bool {
        if self.hub.status().paused {
            return true;
        }
        self.hub
            .cfg
            .read()
            .map_or(false, |c| c.is_peer_paused(node_id, ""))
    }

    /// 当某台对端被单独暂停时，若其正驱动本机鼠标或只转发键盘到本机，立即释放并回发 Yield 请其放手。
    pub fn evict_peer(&self, node_id: &str) {
        let mut g = self.lock();
        if g.active_node_id.as_deref() == Some(node_id) {
            let epoch = g.epoch;
            self.release(&mut g);
            self.reset_play(&mut g, false);
            g.active_sid = None;
            g.active_node_id = None;
            self.set_driven(&g, None);
            self.hub.send_to(node_id, Msg::Yield { epoch });
        }
        if g.kbd_node_id.as_deref() == Some(node_id) {
            let epoch = g.kbd.unwrap_or(0);
            self.release(&mut g);
            self.set_kbd(&mut g, None, None, None);
            self.hub.send_to(node_id, Msg::Yield { epoch });
        }
    }

    /// 对方接管：光标放到 (x, y)。本机暂停共享、该对端单机暂停或正处于远控保护时不接管，回 Yield（不移动光标）。
    /// 本机物理输入不再阻止跨屏接管（Issue #2：本地键鼠与远端注入共存）。
    /// 若另一台对端（`old_sid != sid`）正控制本机，释放旧对端按着的键/按钮并向旧对端发 `Yield` 后切换给新对端。
    /// prev = 同一对端刚结束的只转发键盘轮次：本机正处在那一轮就把按着的键原样接到这一轮（不先抬起）。
    pub fn enter_from(&self, sid: u64, epoch: u32, x: i32, y: i32, prev: u32) {
        let mut g = self.lock();
        let Some(node_id) = g.session_node(sid) else {
            return;
        };
        let paused = self.is_peer_paused(&node_id);
        let remote = (self.sys.remote_busy)();
        if paused || remote {
            if g.active_sid == Some(sid) {
                self.release(&mut g);
                g.active_sid = None;
                g.active_node_id = None;
                self.set_driven(&g, None);
            }
            // 对方转驱动时不再发 KbdLeave：不接管也要把同一对端的只收键盘那一轮结束掉（抬起按着的键）
            if g.kbd_sid == Some(sid) {
                self.release(&mut g);
                self.set_kbd(&mut g, None, None, None);
            }
            let why = if paused { "本机已暂停共享" } else { "本机正在远程控制" };
            crate::log!("{why}，不接管，请对方回去");
            self.hub.send_to(node_id, Msg::Yield { epoch });
            return;
        }
        // 多机切换控制者：若另一台对端正控制本机，先释放其按着的键/按钮并请其放手
        if let Some(old_sid) = g.active_sid
            && old_sid != sid
        {
            let old_epoch = g.epoch;
            let old_target = g.active_node_id.clone();
            self.release(&mut g);
            self.reset_play(&mut g, false);
            g.active_sid = None;
            g.active_node_id = None;
            if let Some(t) = old_target {
                self.hub.send_to(t, Msg::Yield { epoch: old_epoch });
            }
        }
        // 若另一台对端正在只转发键盘，先释放并请其收回
        if let Some(old_ksid) = g.kbd_sid
            && old_ksid != sid
        {
            let old_kepoch = g.kbd.unwrap_or(0);
            let old_ktarget = g.kbd_node_id.clone();
            self.release(&mut g);
            self.set_kbd(&mut g, None, None, None);
            if let Some(t) = old_ktarget {
                self.hub.send_to(t, Msg::Yield { epoch: old_kepoch });
            }
        }
        // 从同一对端的只转发键盘直接转过来：按着的键原样接到这一轮
        let carry = prev != 0 && g.kbd_sid == Some(sid) && g.kbd == Some(prev);
        // 新的一轮（不是同一对端重复的 Enter）
        let fresh = !(g.active_sid == Some(sid) && g.epoch == epoch);
        // 上一次接管没正常结束，或上次抬起没注入成功：先把残留的按键抬起来
        if !carry && ((g.active_sid == Some(sid) && g.epoch != epoch) || g.holds_any()) {
            self.release(&mut g);
        }
        // 对方的鼠标过来了：只收键盘那一轮结束（按着的键上面已经抬起或接管）
        if g.kbd.is_some() {
            self.set_kbd(&mut g, None, None, None);
        }
        let keep_prior = g.play_sid == Some(sid);
        self.reset_play(&mut g, keep_prior);
        g.play_sid = Some(sid);
        g.active_sid = Some(sid);
        g.active_node_id = Some(node_id.clone());
        g.epoch = epoch;
        g.seq = 0;
        g.fail_yield = None;
        DRIVEN_EPOCH.store(epoch, Ordering::Relaxed);
        let ok = (self.sys.send)(&[move_input(x, y)]) == 1;
        self.set_driven(&g, Some(node_id));
        if !ok {
            self.failed(&mut g, sid);
        } else if fresh && !carry && self.hub.cfg.read().map_or(true, |c| c.share.keyboard) {
            // 对方的鼠标跨过来了，键盘跟着到了这台：马上提示。从只收键盘转过来的键盘本来就在这台，不弹
            self.hub.to_desktop(crate::hub::ToDesktop::KbdNote(true));
        }
    }

    /// 对方放手：抬起所有按着的键和按钮。
    pub fn leave(&self, sid: u64, epoch: u32) {
        let mut g = self.lock();
        if !g.current_sid(sid, epoch) {
            return;
        }
        self.release(&mut g);
        g.active_sid = None;
        g.active_node_id = None;
        self.reset_play(&mut g, true);
        self.set_driven(&g, None);
    }

    /// 对方发来的绝对位置。t = 对方发送时刻（微秒，0 = 没有）：有就进平滑播放，没有就当场注入。
    pub fn moved(&self, sid: u64, epoch: u32, seq: u32, x: i32, y: i32, t: u32) {
        let mut g = self.lock();
        if !g.current_sid(sid, epoch) || seq <= g.seq {
            return;
        }
        if t == 0 {
            g.seq = seq;
            if (self.sys.send)(&[move_input(x, y)]) != 1 {
                self.failed(&mut g, sid);
            }
            return;
        }
        let now = smooth::now_us();
        #[cfg(not(test))]
        smooth::trace(now, t, x, y);
        g.play.push(now, t, Item { epoch, seq, x, y });
        self.play(&mut g, now);
        if g.play.pending() {
            self.play_cv.notify_one();
        }
    }

    pub fn button(&self, sid: u64, epoch: u32, x: i32, y: i32, b: Button, down: bool) {
        let mut g = self.lock();
        if !g.current_sid(sid, epoch) {
            return;
        }
        g.play.flush();
        let ok = (self.sys.send)(&[move_input(x, y), button_input(b, down)]) == 2;
        // 按下总记下；抬起没注入成功就留着，放手时再抬
        if down || ok {
            g.buttons[button_index(b)] = down;
        }
        if !ok {
            self.failed(&mut g, sid);
        }
    }

    pub fn wheel(&self, sid: u64, epoch: u32, x: i32, y: i32, delta: i32, horizontal: bool) {
        let mut g = self.lock();
        if !g.current_sid(sid, epoch) || delta == 0 {
            return;
        }
        g.play.flush();
        let flags = if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL };
        if (self.sys.send)(&[move_input(x, y), mouse(0, 0, delta as u32, flags)]) != 2 {
            self.failed(&mut g, sid);
        }
    }

    pub fn key(&self, sid: u64, epoch: u32, scan: u16, ext: bool, vk: u16, down: bool) {
        let mut g = self.lock();
        if !g.key_ok(sid, epoch) || (scan == 0 && vk == 0) || vk > MAX_VK || scan > MAX_SCAN {
            return;
        }
        let k = normalize_key((scan, ext, vk));
        if down && !g.can_press(k) {
            return; // 表满了：不注入，免得按下去抬不起来
        }
        if !down {
            let pos = g.find_key(k);
            if let Some(other) = g.find_paired(k.2) {
                let to_up: Vec<KeyId> = if pos.is_some() { vec![k, other] } else { vec![other] };
                let inputs: Vec<INPUT> = to_up.iter().map(|&id| key_input(id, false)).collect();
                let n = (self.sys.send)(&inputs) as usize;
                for &id in &to_up[..n.min(to_up.len())] {
                    g.track_key(id, false);
                }
                if n < inputs.len() {
                    self.failed_at(&mut g, sid, epoch);
                    if g.kbd_sid == Some(sid) && g.kbd == Some(epoch) {
                        self.kbd_lost_note(&mut g);
                    }
                }
                return;
            }
            if let Some(i) = pos {
                let held = g.keys[i];
                if numpad_pair(held.0, held.1).is_some() {
                    if (self.sys.send)(&[key_input(k, false)]) != 1 {
                        self.failed_at(&mut g, sid, epoch);
                        if g.kbd_sid == Some(sid) && g.kbd == Some(epoch) {
                            self.kbd_lost_note(&mut g);
                        }
                        return;
                    }
                    g.keys.remove(i);
                    let extras = self.numpad_stuck_vks(&g, held.0, held.1);
                    if !extras.is_empty() {
                        let inputs: Vec<INPUT> = extras.iter().map(|&id| key_input(id, false)).collect();
                        let n = (self.sys.send)(&inputs) as usize;
                        if n < extras.len() {
                            g.put_back(&extras[n..], &[]);
                            self.failed_at(&mut g, sid, epoch);
                            if g.kbd_sid == Some(sid) && g.kbd == Some(epoch) {
                                self.kbd_lost_note(&mut g);
                            }
                        }
                    }
                    return;
                }
                if held.0 != 0 && held.2 != 0 && held.2 != k.2 {
                    let vk_up = (0, held.1, held.2);
                    let n = (self.sys.send)(&[key_input(k, false), key_input(vk_up, false)]);
                    if n == 2 {
                        g.keys.remove(i);
                    } else {
                        if n == 1 {
                            g.keys[i] = vk_up;
                        }
                        self.failed_at(&mut g, sid, epoch);
                        if g.kbd_sid == Some(sid) && g.kbd == Some(epoch) {
                            self.kbd_lost_note(&mut g);
                        }
                    }
                    return;
                }
            }
        }
        let ok = (self.sys.send)(&[key_input(k, down)]) == 1;
        // 同上：抬起失败（Win+L 后进了安全桌面等）留在记录里
        if down || ok {
            g.track_key(k, down);
        }
        if !ok {
            self.failed_at(&mut g, sid, epoch);
            if g.kbd_sid == Some(sid) && g.kbd == Some(epoch) {
                self.kbd_lost_note(&mut g);
            }
        }
    }

    #[cfg(test)]
    pub fn kbd_enter(&self, sid: u64, epoch: u32) {
        self.kbd_enter_from(sid, epoch, 0)
    }

    /// 对方开始把它的键盘打到本机（键盘跟随）：不移动光标、不进入被控状态。本机暂停/远控时回 Yield。
    /// prev = 同一对端刚结束的驱动轮次：本机正被那一轮接管就结束被控，按着的键原样接过来。
    pub fn kbd_enter_from(&self, sid: u64, epoch: u32, prev: u32) {
        let mut g = self.lock();
        let Some(node_id) = g.session_node(sid) else {
            return;
        };
        let paused = self.is_peer_paused(&node_id);
        let carry = prev != 0 && g.active_sid == Some(sid) && g.epoch == prev;
        let remote = (self.sys.remote_busy)();
        if paused || remote {
            crate::log!("{}，不接收对方键盘", if paused { "本机已暂停共享" } else { "本机正在远程控制" });
            if g.active_sid == Some(sid) {
                self.release(&mut g);
                g.active_sid = None;
                g.active_node_id = None;
                self.reset_play(&mut g, false);
                self.set_driven(&g, None);
            }
            if g.kbd_sid == Some(sid) {
                self.release(&mut g);
                self.set_kbd(&mut g, None, None, None);
            }
            self.hub.send_to(node_id, Msg::Yield { epoch });
            return;
        }
        // 另一台对端正在鼠标驱动本机时，不让第三台迟到的 KbdEnter 抢走控制权
        if g.active_sid.is_some_and(|old| old != sid) {
            self.hub.send_to(node_id, Msg::Yield { epoch });
            return;
        }
        // 另一台对端正在只转发键盘：先释放并请其收回
        if let Some(old_ksid) = g.kbd_sid
            && old_ksid != sid
        {
            let old_kepoch = g.kbd.unwrap_or(0);
            let old_ktarget = g.kbd_node_id.clone();
            self.release(&mut g);
            self.set_kbd(&mut g, None, None, None);
            if let Some(t) = old_ktarget {
                self.hub.send_to(t, Msg::Yield { epoch: old_kepoch });
            }
        }
        // 同一对端从驱动转成只转发键盘：结束被控（carry 时键留着，只抬鼠标按钮）
        if g.active_sid == Some(sid) {
            if carry {
                self.release_buttons(&mut g);
            } else {
                self.release(&mut g);
            }
            g.active_sid = None;
            g.active_node_id = None;
            self.reset_play(&mut g, true);
            self.set_driven(&g, None);
        }
        if !carry && g.holds_any() {
            self.release(&mut g);
        }
        g.fail_yield = None;
        let fresh = !(g.kbd_sid == Some(sid) && g.kbd == Some(epoch));
        self.set_kbd(&mut g, Some(sid), Some(node_id), Some(epoch));
        if fresh && !carry {
            self.hub.to_desktop(crate::hub::ToDesktop::KbdNote(true));
        }
    }

    /// 对方收回键盘：抬起这一轮按着的键。
    pub fn kbd_leave(&self, sid: u64, epoch: u32) {
        let mut g = self.lock();
        if g.kbd_sid != Some(sid) || g.kbd != Some(epoch) {
            return;
        }
        self.release(&mut g);
        self.set_kbd(&mut g, None, None, None);
    }

    /// 对方好一阵没有任何消息（net 判断）：会话不断、接管不结束，只把该对端按着的键和按钮抬起来。
    pub fn stale(&self, sid: u64) {
        let mut g = self.lock();
        if g.active_sid == Some(sid) || g.kbd_sid == Some(sid) {
            self.release(&mut g);
            if g.kbd_sid == Some(sid) {
                self.kbd_lost_note(&mut g);
            }
        }
    }

    /// 新会话登记：记录 `sid -> node_id`；仅当同一 `node_id` 替换旧会话时才清理该旧会话遗留状态，不影响其他对端。
    pub fn begin_session(&self, sid: u64, node_id: String) {
        let mut g = self.lock();
        g.sessions.retain(|_, id| id != &node_id);
        if g.active_node_id.as_deref() == Some(node_id.as_str()) && g.active_sid != Some(sid) {
            self.release(&mut g);
            g.active_sid = None;
            g.active_node_id = None;
            self.reset_play(&mut g, false);
            self.set_driven(&g, None);
        }
        if g.kbd_node_id.as_deref() == Some(node_id.as_str()) && g.kbd_sid != Some(sid) {
            self.release(&mut g);
            self.set_kbd(&mut g, None, None, None);
        }
        g.sessions.insert(sid, node_id);
    }

    /// 会话结束：仅当 `sid` 匹配当前 `active_sid` 或 `kbd_sid` 时才清理对应状态。
    pub fn end_session(&self, sid: u64) {
        let mut g = self.lock();
        g.sessions.remove(&sid);
        if g.active_sid == Some(sid) {
            self.release(&mut g);
            g.active_sid = None;
            g.active_node_id = None;
            self.reset_play(&mut g, false);
            self.set_driven(&g, None);
        } else if g.play_sid == Some(sid) {
            self.reset_play(&mut g, false);
        }
        if g.kbd_sid == Some(sid) {
            self.release(&mut g);
            self.set_kbd(&mut g, None, None, None);
        }
    }

    /// 抬起一切，结束被控状态（退出程序时用）。
    pub fn release_all(&self) {
        let mut g = self.lock();
        self.release(&mut g);
        g.active_sid = None;
        g.active_node_id = None;
        self.set_kbd(&mut g, None, None, None);
        self.reset_play(&mut g, false);
        self.set_driven(&g, None);
    }
}

/// 抬起这些键和按钮要注入的事件：有 Alt/Win 时最前面加掩码键按下抬起。返回 (事件, 掩码事件个数)。
fn release_inputs(keys: &[KeyId], btns: &[Button]) -> (Vec<INPUT>, usize) {
    if keys.is_empty() && btns.is_empty() {
        return (Vec::new(), 0);
    }
    let mut v = Vec::with_capacity(keys.len() + btns.len() + 2);
    let mut pre = 0;
    if keys.iter().any(|k| MENU_VKS.contains(&k.2)) {
        v.push(key_input((0, false, VK_MASK), true));
        v.push(key_input((0, false, VK_MASK), false));
        pre = 2;
    }
    v.extend(keys.iter().map(|k| key_input(*k, false)));
    v.extend(btns.iter().map(|b| button_input(*b, false)));
    (v, pre)
}

/// 先键后按钮注入了前 n 个：剩下没注入的键和按钮。
fn unsent<'a>(keys: &'a [KeyId], btns: &'a [Button], n: usize) -> (&'a [KeyId], &'a [Button]) {
    let nk = n.min(keys.len());
    let nb = n.saturating_sub(keys.len()).min(btns.len());
    (&keys[nk..], &btns[nb..])
}

/// 注入，返回实际注入个数；失败（安全桌面等）不重试。少于请求数时记一次日志（恢复正常后再失败会再记）。
#[cfg_attr(test, allow(dead_code))]
fn send(inputs: &[INPUT]) -> u32 {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if (n as usize) < inputs.len() {
        if !WARNED.swap(true, Ordering::Relaxed) {
            crate::log!("注入失败：{n}/{} 个事件（锁屏、UAC 或管理员窗口？）", inputs.len());
        }
    } else {
        WARNED.store(false, Ordering::Relaxed);
    }
    n
}

fn mouse(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: INJECT_MARK } },
    }
}

fn move_input(x: i32, y: i32) -> INPUT {
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let nx = normalize(x, vx, vw);
    let ny = normalize(y, vy, vh);
    mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)
}

/// 虚拟桌面坐标 → 0..65535：(x - origin) * 65536 / size + 1，钳在 0..=65535。
fn normalize(x: i32, origin: i32, size: i32) -> i32 {
    if size <= 0 {
        return 0;
    }
    let (x, o, s) = (x as i64, origin as i64, size as i64);
    let x = x.clamp(o, o + s - 1);
    ((x - o) * 65536 / s + 1).clamp(0, 65535) as i32
}

fn button_input(b: Button, down: bool) -> INPUT {
    let (flags, data) = button_flags(b, down);
    mouse(0, 0, data, flags)
}

fn button_flags(b: Button, down: bool) -> (MOUSE_EVENT_FLAGS, u32) {
    match (b, down) {
        (Button::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (Button::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (Button::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (Button::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (Button::X1, true) => (MOUSEEVENTF_XDOWN, 1),
        (Button::X1, false) => (MOUSEEVENTF_XUP, 1),
        (Button::X2, true) => (MOUSEEVENTF_XDOWN, 2),
        (Button::X2, false) => (MOUSEEVENTF_XUP, 2),
    }
}

fn key_flags(scan: u16, ext: bool, down: bool) -> KEYBD_EVENT_FLAGS {
    let mut f = KEYBD_EVENT_FLAGS(0);
    if scan != 0 {
        f |= KEYEVENTF_SCANCODE;
    }
    if ext {
        f |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        f |= KEYEVENTF_KEYUP;
    }
    f
}

/// 规范化特殊键（同时兼容旧版控制端发来的原始扫描码）：
/// - Pause（VK_PAUSE）：原始扫描码 0x45 在 Windows 上映射到 NumLock，改用 vk 注入（scan = 0, ext = false）。
/// - NumLock（VK_NUMLOCK）：钩子给的 0xE045 按扫描码注入在 Windows 上映射为 0，改用 vk + 扩展键注入（scan = 0, ext = true）。
/// - PrintScreen（VK_SNAPSHOT）：改用 vk + 扩展键注入（scan = 0, ext = true），避免按扫描码注入失效，
///   也让 Alt+PrtScn（0x54）和普通 PrtScn（0xE037）的按下/抬起按同一个键记账，先松 Alt 不卡键。
/// - 校正明确非扩展/恒扩展键的扩展标志：
///   - LShift/RShift/LCtrl/LAlt/Multiply/ScrollLock 恒非扩展（0xE036/0xE02A 映射为 0，0xE037 变成 PrintScreen，
///     0xE046 变成 Ctrl+Break）；
///   - Cancel/LWin/RWin/Apps/Sleep/Divide/RCtrl/RAlt/媒体与浏览器键（0xA6..=0xB7）恒为扩展（缺 E0 时
///     0x46 变成 ScrollLock，0x5B..0x5F 变成 OEM 键，0x35 变成主键盘 '/'，0x1D/0x38 变成左修饰键，
///     音量/媒体键会映射成字母或功能键；scan = 0 按 vk 注入时也应带 KEYEVENTF_EXTENDEDKEY）。
fn normalize_key((scan, ext, vk): KeyId) -> KeyId {
    if vk == VK_PAUSE {
        return (0, false, vk);
    }
    if vk == VK_SNAPSHOT || vk == VK_NUMLOCK {
        return (0, true, vk);
    }
    match vk {
        VK_MULTIPLY | VK_SCROLL | VK_LSHIFT | VK_RSHIFT | VK_LCONTROL | VK_LMENU => (scan, false, vk),
        VK_CANCEL
        | VK_LWIN
        | VK_RWIN
        | VK_APPS
        | VK_SLEEP
        | VK_DIVIDE
        | VK_RCONTROL
        | VK_RMENU
        | VK_BROWSER_BACK..=VK_LAUNCH_APP2 => (scan, true, vk),
        _ => (scan, ext, vk),
    }
}

/// 两次事件是否指向同一个物理键：非零扫描码在 SendInput 里只发 (scan, ext)（wVk = 0），
/// 按下与抬起之间 vk 变化（如 Shift+小键盘、按着小键盘切 NumLock、切键盘布局）仍对应同一个键。
fn same_key(a: KeyId, b: KeyId) -> bool {
    if a.0 != 0 && b.0 != 0 {
        a.0 == b.0 && a.1 == b.1
    } else {
        a == b
    }
}

/// 同一物理 Pause/Break 键在 Ctrl 按下与否时的成对虚拟键。
fn pause_cancel_pair(vk: u16) -> Option<u16> {
    match vk {
        VK_PAUSE => Some(VK_CANCEL),
        VK_CANCEL => Some(VK_PAUSE),
        _ => None,
    }
}

/// 非扩展小键盘双态键（受 Shift / NumLock 影响）对应的 (数字 vk, 导航 vk)。
fn numpad_pair(scan: u16, ext: bool) -> Option<(u16, u16)> {
    if ext {
        return None;
    }
    Some(match scan {
        0x47 => (0x67, 0x24), // Numpad7 / Home
        0x48 => (0x68, 0x26), // Numpad8 / Up
        0x49 => (0x69, 0x21), // Numpad9 / PageUp
        0x4B => (0x64, 0x25), // Numpad4 / Left
        0x4C => (0x65, 0x0C), // Numpad5 / Clear
        0x4D => (0x66, 0x27), // Numpad6 / Right
        0x4F => (0x61, 0x23), // Numpad1 / End
        0x50 => (0x62, 0x28), // Numpad2 / Down
        0x51 => (0x63, 0x22), // Numpad3 / PageDown
        0x52 => (0x60, 0x2D), // Numpad0 / Insert
        0x53 => (0x6E, 0x2E), // Numpad. / Delete
        _ => return None,
    })
}

fn key_input(k: KeyId, down: bool) -> INPUT {
    let (scan, ext, vk) = normalize_key(k);
    let wvk = if scan != 0 { 0 } else { vk };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(wvk),
                wScan: scan,
                dwFlags: key_flags(scan, ext, down),
                time: 0,
                dwExtraInfo: INJECT_MARK,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::{HubRx, Out};
    use std::cell::{Cell, RefCell};

    #[test]
    fn normalize_edges() {
        assert_eq!(normalize(0, 0, 1920), 1);
        assert_eq!(normalize(1919, 0, 1920), 65502);
        // 系统按 nx * w / 65536 向下取整反算：每个像素都回到自己
        for w in [1920, 2560, 3840, 7680] {
            for x in 0..w {
                assert_eq!(normalize(x, 0, w) as i64 * w as i64 / 65536, x as i64, "w={w} x={x}");
            }
        }
        // 虚拟桌面原点为负（左边还有一块屏）
        assert_eq!(normalize(-1920, -1920, 3840), 1);
        assert_eq!(normalize(-1920, -1920, 3840) as i64 * 3840 / 65536 - 1920, -1920);
        assert_eq!(normalize(1919, -1920, 3840) as i64 * 3840 / 65536 - 1920, 1919);
        // 越界钳住；超宽虚拟桌面也不超过 65535
        assert_eq!(normalize(5000, 0, 1920), 65502);
        assert_eq!(normalize(-5, 0, 1920), 1);
        assert_eq!(normalize(40000, 0, 40000), 65535);
        assert!(normalize(39999, 0, 40000) <= 65535);
        assert_eq!(normalize(3, 0, 0), 0);
    }

    #[test]
    fn key_flags_mapping() {
        assert_eq!(key_flags(0x1e, false, true), KEYEVENTF_SCANCODE);
        assert_eq!(key_flags(0x1d, true, false), KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
        assert_eq!(key_flags(0, false, false), KEYEVENTF_KEYUP);
        let i = key_input((0, false, 0x41), true);
        unsafe {
            assert_eq!(i.Anonymous.ki.wVk, VIRTUAL_KEY(0x41));
            assert_eq!(i.Anonymous.ki.dwExtraInfo, INJECT_MARK);
        }
        let i = key_input((0x1e, false, 0x41), true);
        unsafe {
            assert_eq!(i.Anonymous.ki.wVk, VIRTUAL_KEY(0));
            assert_eq!(i.Anonymous.ki.wScan, 0x1e);
        }
    }

    #[test]
    fn button_mapping() {
        assert_eq!(button_flags(Button::X2, true), (MOUSEEVENTF_XDOWN, 2));
        assert_eq!(button_flags(Button::Left, false), (MOUSEEVENTF_LEFTUP, 0));
    }

    #[test]
    fn held_tracking() {
        let mut g = Inner { active_sid: Some(1), epoch: 3, ..Default::default() };
        assert!(g.current_sid(1, 3));
        assert!(!g.current_sid(1, 2));
        assert!(!g.current_sid(2, 3));
        g.track_key((0x1d, false, 0xa2), true);
        g.track_key((0x1e, false, 0x41), true);
        g.track_key((0x1e, false, 0x41), true); // 自动重复不重复记录
        g.track_key((0x30, false, 0x42), false); // 没见过的抬起
        g.buttons[button_index(Button::Right)] = true;
        let (keys, btns) = g.take_held();
        assert_eq!(keys, vec![(0x1e, false, 0x41), (0x1d, false, 0xa2)]);
        assert_eq!(btns, vec![Button::Right]);
        let (keys, btns) = g.take_held();
        assert!(keys.is_empty() && btns.is_empty());
        assert!(!g.holds_any());
    }

    #[test]
    fn failed_release_is_kept() {
        // take_held 的抬起顺序：0x1d 先按，0x1e 后按
        let keys = [(0x1e, false, 0x41), (0x1d, false, 0xa2)];
        let btns = [Button::Left];
        assert_eq!(unsent(&keys, &btns, 0), (&keys[..], &btns[..]));
        assert_eq!(unsent(&keys, &btns, 1), (&keys[1..], &btns[..]));
        assert_eq!(unsent(&keys, &btns, 2), (&keys[2..], &btns[..]));
        assert_eq!(unsent(&keys, &btns, 3), (&keys[2..], &btns[1..]));

        let mut g = Inner::default();
        g.track_key((0x30, false, 0x42), true);
        g.put_back(&keys, &btns);
        assert!(g.holds_any());
        // 放回后仍按原先的按下顺序逆序抬起
        let (k, b) = g.take_held();
        assert_eq!(k, vec![(0x30, false, 0x42), (0x1e, false, 0x41), (0x1d, false, 0xa2)]);
        assert_eq!(b, vec![Button::Left]);
    }

    // ── 用假的 SendInput 测 Injector（每个测试一个线程，thread_local 互不干扰） ──

    // 注入记录：键盘 = (vk 或 scan, 是否抬起)；鼠标按钮 = (0x1000 | flags, true)；移动/滚轮不记。
    thread_local! {
        static SENT: RefCell<Vec<(u32, bool)>> = const { RefCell::new(Vec::new()) };
        static FAIL: Cell<bool> = const { Cell::new(false) };
        static SEND_LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
        static DOWN_VKS: RefCell<[bool; 256]> = const { RefCell::new([false; 256]) };
        static NOW: Cell<u32> = const { Cell::new(10_000) };
        static REMOTE: Cell<bool> = const { Cell::new(false) };
    }

    fn fake_send(inputs: &[INPUT]) -> u32 {
        if FAIL.with(|f| f.get()) {
            return 0;
        }
        let n = SEND_LIMIT.with(|l| l.take().map_or(inputs.len(), |m| m.min(inputs.len())));
        SENT.with(|s| {
            let mut s = s.borrow_mut();
            for i in &inputs[..n] {
                unsafe {
                    if i.r#type == INPUT_KEYBOARD {
                        let k = i.Anonymous.ki;
                        let up = k.dwFlags.0 & KEYEVENTF_KEYUP.0 != 0;
                        let id = if k.wScan != 0 { k.wScan as u32 } else { k.wVk.0 as u32 };
                        if k.wScan == 0 && (k.wVk.0 as usize) < 256 {
                            DOWN_VKS.with(|d| d.borrow_mut()[k.wVk.0 as usize] = !up);
                        }
                        s.push((id, up));
                    } else {
                        let f = i.Anonymous.mi.dwFlags;
                        if f.0 & MOUSEEVENTF_MOVE.0 == 0 && f.0 & (MOUSEEVENTF_WHEEL.0 | MOUSEEVENTF_HWHEEL.0) == 0 {
                            s.push((0x1000 | f.0, true));
                        }
                    }
                }
            }
        });
        n as u32
    }

    fn fake_vk_down(vk: u16) -> bool {
        (vk as usize) < 256 && DOWN_VKS.with(|d| d.borrow()[vk as usize])
    }

    fn sent() -> Vec<(u32, bool)> {
        SENT.with(|s| std::mem::take(&mut *s.borrow_mut()))
    }

    const FAKE: Sys = Sys {
        send: fake_send,
        vk_down: fake_vk_down,
        remote_busy: || REMOTE.with(|c| c.get()),
        now: || NOW.with(|c| c.get()),
    };

    fn injector() -> (Injector, HubRx) {
        let (hub, rx) = Hub::new(crate::config::Config::default());
        let inj = Injector { hub: Arc::new(hub), inner: Mutex::new(Inner::default()), play_cv: Condvar::new(), sys: FAKE };
        inj.begin_session(1, "peer-a".into());
        (inj, rx)
    }

    fn yields(rx: &HubRx) -> Vec<u32> {
        let mut v = vec![];
        while let Ok(m) = rx.net.try_recv() {
            match m {
                Out::To { msg: Msg::Yield { epoch }, .. } | Out::Broadcast(Msg::Yield { epoch }) => {
                    v.push(epoch);
                }
                _ => {}
            }
        }
        v
    }

    fn targeted_yields(rx: &HubRx) -> Vec<(String, u32)> {
        let mut v = vec![];
        while let Ok(m) = rx.net.try_recv() {
            if let Out::To { target, msg: Msg::Yield { epoch } } = m {
                v.push((target, epoch));
            }
        }
        v
    }

    #[test]
    fn stale_releases_held_keys_and_keeps_session() {
        let (inj, rx) = injector();
        inj.enter(1, 5, 10, 10);
        inj.key(1, 5, 0x1e, false, 0x41, true);
        inj.key(1, 5, 0x38, false, 0xA4, true); // LAlt
        inj.button(1, 5, 10, 10, Button::Left, true);
        sent();
        inj.stale(2); // 别的会话：不管
        assert!(sent().is_empty());
        inj.stale(1);
        // 掩码键按下抬起 → 逆序抬起 LAlt、A → 抬起左键
        assert_eq!(
            sent(),
            vec![
                (VK_MASK as u32, false),
                (VK_MASK as u32, true),
                (0x38, true),
                (0x1e, true),
                (0x1000 | MOUSEEVENTF_LEFTUP.0, true)
            ]
        );
        // 接管没结束：之后的按键照常注入
        inj.key(1, 5, 0x1e, false, 0x41, true);
        assert_eq!(sent(), vec![(0x1e, false)]);
        // 再 stale 一次只抬这个键（不需要掩码）
        inj.stale(1);
        assert_eq!(sent(), vec![(0x1e, true)]);
        assert!(yields(&rx).is_empty());
    }

    /// 收到的 input 通知里 KbdIn / Driven 的序列。
    fn input_events(rx: &HubRx) -> Vec<String> {
        rx.input
            .try_iter()
            .filter_map(|m| match m {
                ToInput::KbdIn { active, .. } => Some(format!("kbd:{active}")),
                ToInput::Driven { active, .. } => Some(format!("driven:{active}")),
                _ => None,
            })
            .collect()
    }

    fn kbd_notes(rx: &HubRx) -> Vec<bool> {
        rx.desktop
            .try_iter()
            .filter_map(|m| match m {
                crate::hub::ToDesktop::KbdNote(ok) => Some(ok),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn kbd_enter_accepts_keys_without_being_driven() {
        let (inj, rx) = injector();
        input_events(&rx);
        // 没开始：按键不注入
        inj.key(1, 9, 0x1e, false, 0x41, true);
        assert!(sent().is_empty());
        inj.kbd_enter(1, 9);
        assert_eq!(input_events(&rx), vec!["kbd:true"]);
        assert_eq!(inj.lock().kbd, Some(9));
        // 一开始就弹“键盘”（不等打字）；同一轮重复的 KbdEnter 不再弹
        assert_eq!(kbd_notes(&rx), vec![true]);
        inj.kbd_enter(1, 9);
        assert!(kbd_notes(&rx).is_empty());
        // 不移动光标、不进入被控
        assert!(sent().is_empty());
        assert!(!inj.hub.status().driven);
        // 这一轮的键注入；别的轮次不注入；打字时不再弹
        inj.key(1, 9, 0x1e, false, 0x41, true);
        inj.key(1, 8, 0x30, false, 0x42, true);
        inj.key(1, 9, 0x1e, false, 0x41, false);
        inj.key(1, 9, 0x1f, false, 0x53, true);
        assert_eq!(sent(), vec![(0x1e, false), (0x1e, true), (0x1f, false)]);
        assert!(kbd_notes(&rx).is_empty());
        // 只收键盘时鼠标消息不理
        inj.button(1, 9, 1, 1, Button::Left, true);
        assert!(sent().is_empty());
        // 旧轮次的 KbdLeave 不理；本轮的抬起按着的键
        inj.kbd_leave(1, 8);
        assert!(sent().is_empty());
        inj.kbd_leave(1, 9);
        assert_eq!(sent(), vec![(0x1f, true)]);
        assert_eq!(input_events(&rx), vec!["kbd:false"]);
        assert_eq!(inj.lock().kbd, None);
        inj.key(1, 9, 0x1e, false, 0x41, true);
        assert!(sent().is_empty());
        assert!(yields(&rx).is_empty());
    }

    #[test]
    fn kbd_enter_refused_when_paused_and_cleared_by_enter_and_session() {
        let (inj, rx) = injector();
        inj.hub.set_status(|s| s.paused = true);
        inj.kbd_enter(1, 4);
        assert_eq!(yields(&rx), vec![4]);
        inj.key(1, 4, 0x1e, false, 0x41, true);
        assert!(sent().is_empty());
        inj.hub.set_status(|s| s.paused = false);

        // 对方的鼠标跨过来（enter）：只收键盘结束，按着的键先抬起
        inj.kbd_enter(1, 5);
        inj.key(1, 5, 0x1e, false, 0x41, true);
        sent();
        input_events(&rx);
        inj.enter(1, 6, 10, 10);
        let s = sent();
        assert!(s.contains(&(0x1e, true)), "{s:?}");
        assert_eq!(input_events(&rx), vec!["kbd:false", "driven:true"]);
        inj.key(1, 5, 0x1e, false, 0x41, true);
        assert!(sent().is_empty());

        // 只收键盘时对方发来 KbdEnter 前还在“驱动”（残留）：结束被控
        inj.kbd_enter(1, 7);
        assert_eq!(input_events(&rx), vec!["driven:false", "kbd:true"]);
        // 会话结束：清掉（仅清 kbd；之前已 driven:false，不重复发 driven:false）
        inj.key(1, 7, 0x1e, false, 0x41, true);
        sent();
        inj.end_session(1);
        assert_eq!(sent(), vec![(0x1e, true)]);
        assert_eq!(input_events(&rx), vec!["kbd:false"]);
    }

    #[test]
    fn crossing_in_shows_keyboard_tip_once() {
        let (inj, rx) = injector();
        inj.enter(1, 5, 10, 10);
        assert_eq!(kbd_notes(&rx), vec![true]);
        // 同一轮重复的 Enter 不再弹；新一轮再弹
        inj.enter(1, 5, 10, 10);
        assert!(kbd_notes(&rx).is_empty());
        inj.leave(1, 5);
        inj.enter(1, 6, 10, 10);
        assert_eq!(kbd_notes(&rx), vec![true]);
        // 注入失败（安全桌面）：不弹
        inj.leave(1, 6);
        FAIL.with(|f| f.set(true));
        inj.enter(1, 7, 10, 10);
        FAIL.with(|f| f.set(false));
        assert!(kbd_notes(&rx).is_empty());
    }

    #[test]
    fn switching_rounds_keeps_held_keys() {
        // 驱动 → 只转发键盘（KbdEnter.prev = 驱动轮次）：键留着，鼠标按钮抬起，被控结束
        let (inj, rx) = injector();
        inj.enter(1, 5, 10, 10);
        inj.key(1, 5, 0x2a, false, 0xA0, true); // LShift
        inj.button(1, 5, 10, 10, Button::Left, true);
        sent();
        input_events(&rx);
        // 对方跨屏过来：马上弹“键盘”
        assert_eq!(kbd_notes(&rx), vec![true]);
        inj.kbd_enter_from(1, 6, 5);
        assert_eq!(sent(), vec![(0x1000 | MOUSEEVENTF_LEFTUP.0, true)]);
        assert_eq!(input_events(&rx), vec!["driven:false", "kbd:true"]);
        // 键盘本来就在这台（从驱动转过来）：不弹
        assert!(kbd_notes(&rx).is_empty());
        // 迟到的旧轮次 Leave 不理；新一轮的抬起照常
        inj.leave(1, 5);
        assert!(sent().is_empty());
        inj.key(1, 6, 0x2a, false, 0xA0, false);
        assert_eq!(sent(), vec![(0x2a, true)]);

        // 只转发键盘 → 驱动（Enter.prev = 键盘轮次）：键留着
        let (inj, rx) = injector();
        inj.kbd_enter(1, 7);
        inj.key(1, 7, 0x1d, false, 0xA2, true); // LCtrl
        sent();
        kbd_notes(&rx);
        inj.enter_from(1, 8, 10, 10, 7);
        assert!(sent().iter().all(|k| k.0 != 0x1d), "Ctrl 不该被抬起");
        // 键盘本来就在这台（从只收键盘转过来）：不弹
        assert!(kbd_notes(&rx).is_empty());
        assert!(inj.lock().kbd.is_none());
        inj.key(1, 8, 0x1d, false, 0xA2, false);
        assert_eq!(sent(), vec![(0x1d, true)]);
        // prev 对不上：照旧先抬起残留
        inj.kbd_enter(1, 9);
        inj.key(1, 9, 0x1d, false, 0xA2, true);
        sent();
        inj.enter_from(1, 10, 10, 10, 3);
        assert!(sent().contains(&(0x1d, true)));
        // 暂停时不接管：只收键盘那一轮也结束（对方不会再发 KbdLeave），按着的键抬起
        inj.kbd_enter(1, 11);
        inj.key(1, 11, 0x1d, false, 0xA2, true);
        sent();
        inj.hub.set_status(|s| s.paused = true);
        inj.enter_from(1, 12, 10, 10, 11);
        assert_eq!(sent(), vec![(0x1d, true)]);
        assert!(inj.lock().kbd.is_none());
        assert_eq!(yields(&rx), vec![12]);
    }

    #[test]
    fn kbd_injection_failure_yields_with_kbd_epoch() {
        let (inj, rx) = injector();
        inj.kbd_enter(1, 11);
        assert_eq!(kbd_notes(&rx), vec![true]);
        FAIL.with(|f| f.set(true));
        inj.key(1, 11, 0x1e, false, 0x41, true);
        FAIL.with(|f| f.set(false));
        assert_eq!(yields(&rx), vec![11]);
        assert_eq!(kbd_notes(&rx), vec![false]);
        // 对方没动静：抬起按着的键、提示一次（同一轮不重复）
        inj.kbd_enter(1, 12);
        inj.stale(1);
        inj.stale(1);
        assert_eq!(kbd_notes(&rx), vec![true, false]);
    }

    #[test]
    fn enter_succeeds_immediately_after_local_input_and_still_respects_pause() {
        let (inj, rx) = injector();
        NOW.with(|c| c.set(10_000));
        // Issue #2：本地物理输入不再阻塞跨屏接管（不设 LOCAL_BUSY_MS 拒绝窗口）
        inj.enter(1, 7, 10, 10);
        assert!(yields(&rx).is_empty());
        assert!(inj.lock().is_active());
        inj.key(1, 7, 0x1e, false, 0x41, true);
        assert_eq!(sent(), vec![(0x1e, false)]);
        inj.leave(1, 7);
        sent();

        // 暂停共享仍必须拒绝接管并回 Yield
        inj.hub.set_status(|s| s.paused = true);
        inj.enter(1, 8, 10, 10);
        assert_eq!(yields(&rx), vec![8]);
        assert!(!inj.lock().is_active());
        inj.key(1, 8, 0x1e, false, 0x41, true);
        assert!(sent().is_empty());
        inj.hub.set_status(|s| s.paused = false);
    }

    #[test]
    fn multi_peer_controller_switch_and_end_session_isolation() {
        let (inj, rx) = injector();
        inj.begin_session(2, "peer-b".into());
        // peer-a（sid 1）开始驱动并按住键与左键
        inj.enter(1, 10, 50, 50);
        inj.key(1, 10, 0x1e, false, 0x41, true);
        inj.button(1, 10, 50, 50, Button::Left, true);
        sent();
        assert!(targeted_yields(&rx).is_empty());

        // 无关的 peer-c 连入/断开不影响 peer-a 的驱动
        inj.begin_session(3, "peer-c".into());
        inj.end_session(3);
        assert_eq!(inj.lock().active_sid, Some(1));
        assert!(sent().is_empty());

        // peer-b（sid 2）接管：释放 peer-a 按住的键与鼠标键，并定向给 peer-a 发 Yield(10)
        inj.enter(2, 20, 80, 80);
        let released = sent();
        assert!(released.contains(&(0x1e, true)));
        assert!(released.contains(&(0x1000 | MOUSEEVENTF_LEFTUP.0, true)));
        assert_eq!(targeted_yields(&rx), vec![("peer-a".to_string(), 10)]);
        assert_eq!(inj.lock().active_sid, Some(2));
        assert_eq!(inj.lock().active_node_id.as_deref(), Some("peer-b"));

        // peer-a 断开不影响正在驱动的 peer-b
        inj.end_session(1);
        assert_eq!(inj.lock().active_sid, Some(2));

        // peer-b 断开才释放
        inj.key(2, 20, 0x30, false, 0x42, true);
        sent();
        inj.end_session(2);
        assert_eq!(sent(), vec![(0x30, true)]);
        assert_eq!(inj.lock().active_sid, None);
    }

    #[test]
    fn injection_failure_yields_at_most_once_per_second() {
        let (inj, rx) = injector();
        inj.enter(1, 9, 10, 10);
        FAIL.with(|f| f.set(true));
        inj.moved(1, 9, 1, 20, 20, 0);
        inj.moved(1, 9, 2, 21, 20, 0);
        inj.key(1, 9, 0x1e, false, 0x41, true);
        assert_eq!(yields(&rx), vec![9]);
        NOW.with(|c| c.set(c.get() + 1_100));
        inj.wheel(1, 9, 20, 20, 120, false);
        assert_eq!(yields(&rx), vec![9]);
        // 按下没注入成功也记着，恢复后放手时会抬起
        FAIL.with(|f| f.set(false));
        inj.leave(1, 9);
        assert_eq!(sent(), vec![(0x1e, true)]);
    }

    #[test]
    fn timestamped_moves_play_and_clicks_drop_queued_positions() {
        let (inj, _rx) = injector();
        inj.enter(1, 4, 0, 0);
        // 第一个带时间戳的位置：还没有晚到统计，到了就播
        inj.moved(1, 4, 1, 5, 5, 1_000);
        assert_eq!(inj.lock().seq, 1);
        // 排进去一个还没到点的位置（发送时刻在很久以后），点击带着最新位置：排着的必须扔掉
        {
            let mut g = inj.lock();
            let now = smooth::now_us();
            g.play.push(now, 1_000 + 50_000, Item { epoch: 4, seq: 2, x: 6, y: 6 });
            g.play.push(now, 1_000 + 52_000, Item { epoch: 4, seq: 3, x: 7, y: 7 });
        }
        inj.button(1, 4, 9, 9, Button::Left, true);
        assert!(!inj.lock().play.pending());
        // 新的接管：平滑状态全部重来，seq 从头算
        inj.leave(1, 4);
        inj.enter(1, 5, 0, 0);
        inj.moved(1, 5, 1, 1, 1, 77);
        assert_eq!(inj.lock().seq, 1);
    }

    #[test]
    fn malformed_keys_and_table_limit() {
        let (inj, _rx) = injector();
        inj.enter(1, 3, 0, 0);
        inj.key(1, 3, 0x1e, false, 0x100, true); // vk 越界
        inj.key(1, 3, 0x200, false, 0x41, true); // scan 越界
        assert!(sent().is_empty());
        for i in 0..70u16 {
            inj.key(1, 3, 0x100 + i, false, 0x41, true);
        }
        assert_eq!(sent().len(), MAX_KEYS);
        // 已记着的键自动重复照常；抬起照常
        inj.key(1, 3, 0x100, false, 0x41, true);
        inj.key(1, 3, 0x100, false, 0x41, false);
        assert_eq!(sent(), vec![(0x100, false), (0x100, true)]);
        // 腾出一个位置后又能按
        inj.key(1, 3, 0x150, false, 0x41, true);
        assert_eq!(sent(), vec![(0x150, false)]);
        inj.leave(1, 3);
        assert_eq!(sent().len(), MAX_KEYS);
    }

    #[test]
    fn release_masks_alt_and_win_only() {
        let (v, pre) = release_inputs(&[(0x2a, false, 0xA0)], &[]);
        assert_eq!((v.len(), pre), (1, 0));
        let (v, pre) = release_inputs(&[(0x5b, true, 0x5B)], &[Button::Right]);
        assert_eq!((v.len(), pre), (4, 2));
        let (v, pre) = release_inputs(&[], &[]);
        assert_eq!((v.len(), pre), (0, 0));
    }

    #[test]
    fn special_keys_printscreen_and_shift_normalized() {
        // PrintScreen（含旧版控制端发来的 0xE037 和 Alt+PrtScn 的 0x54）：统一用 wVk = VK_SNAPSHOT + EXTENDEDKEY
        for (scan, ext) in [(0x37, true), (0x54, false), (0, true)] {
            let down = key_input((scan, ext, VK_SNAPSHOT), true);
            let up = key_input((scan, ext, VK_SNAPSHOT), false);
            unsafe {
                assert_eq!(down.Anonymous.ki.wVk, VIRTUAL_KEY(VK_SNAPSHOT));
                assert_eq!(down.Anonymous.ki.wScan, 0);
                assert_eq!(down.Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY);
                assert_eq!(up.Anonymous.ki.wVk, VIRTUAL_KEY(VK_SNAPSHOT));
                assert_eq!(up.Anonymous.ki.wScan, 0);
                assert_eq!(up.Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
            }
        }
        // 左右 Shift / 左 Ctrl / 左 Alt / 小键盘乘号 / ScrollLock 误带 ext（含 scan=0）：去掉 KEYEVENTF_EXTENDEDKEY
        for (scan, vk) in
            [(0x36, VK_RSHIFT), (0x2A, VK_LSHIFT), (0x1D, VK_LCONTROL), (0x38, VK_LMENU), (0x37, VK_MULTIPLY), (0x46, VK_SCROLL)]
        {
            let i = key_input((scan, true, vk), true);
            let vk_down = key_input((0, true, vk), true);
            let vk_up = key_input((0, true, vk), false);
            unsafe {
                assert_eq!(i.Anonymous.ki.wVk, VIRTUAL_KEY(0));
                assert_eq!(i.Anonymous.ki.wScan, scan);
                assert_eq!(i.Anonymous.ki.dwFlags, KEYEVENTF_SCANCODE);
                assert_eq!(vk_down.Anonymous.ki.wVk, VIRTUAL_KEY(vk));
                assert_eq!(vk_down.Anonymous.ki.wScan, 0);
                assert_eq!(vk_down.Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
                assert_eq!(vk_up.Anonymous.ki.wVk, VIRTUAL_KEY(vk));
                assert_eq!(vk_up.Anonymous.ki.wScan, 0);
                assert_eq!(vk_up.Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            }
        }
        // Ctrl+Break / Win / Apps / Sleep / 小键盘除号 / 右 Ctrl / 右 Alt / 浏览器与音量媒体键缺 ext（含 scan=0）：补齐 KEYEVENTF_EXTENDEDKEY
        for (scan, vk) in [
            (0x46, VK_CANCEL),
            (0x5B, VK_LWIN),
            (0x5C, VK_RWIN),
            (0x5D, VK_APPS),
            (0x5F, VK_SLEEP),
            (0x35, VK_DIVIDE),
            (0x1D, VK_RCONTROL),
            (0x38, VK_RMENU),
            (0x6A, VK_BROWSER_BACK),
            (0x20, 0xAD), // VK_VOLUME_MUTE
            (0x30, 0xAF), // VK_VOLUME_UP
            (0x22, 0xB3), // VK_MEDIA_PLAY_PAUSE
            (0x21, VK_LAUNCH_APP2),
        ] {
            let scan_down = key_input((scan, false, vk), true);
            let scan_up = key_input((scan, false, vk), false);
            let vk_down = key_input((0, false, vk), true);
            let vk_up = key_input((0, false, vk), false);
            unsafe {
                assert_eq!(scan_down.Anonymous.ki.wVk, VIRTUAL_KEY(0));
                assert_eq!(scan_down.Anonymous.ki.wScan, scan);
                assert_eq!(scan_down.Anonymous.ki.dwFlags, KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY);
                assert_eq!(scan_up.Anonymous.ki.wVk, VIRTUAL_KEY(0));
                assert_eq!(scan_up.Anonymous.ki.wScan, scan);
                assert_eq!(scan_up.Anonymous.ki.dwFlags, KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
                assert_eq!(vk_down.Anonymous.ki.wVk, VIRTUAL_KEY(vk));
                assert_eq!(vk_down.Anonymous.ki.wScan, 0);
                assert_eq!(vk_down.Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY);
                assert_eq!(vk_up.Anonymous.ki.wVk, VIRTUAL_KEY(vk));
                assert_eq!(vk_up.Anonymous.ki.wScan, 0);
                assert_eq!(vk_up.Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
            }
        }
        // 主键盘 '/'、'D' 以及双态回车保持原扩展标志，不误改
        for (scan, ext, vk) in [(0x35, false, 0xBF), (0x20, false, 0x44), (0x1C, false, 0x0D), (0x1C, true, 0x0D)] {
            let i = key_input((scan, ext, vk), true);
            let want = if ext { KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY } else { KEYEVENTF_SCANCODE };
            unsafe {
                assert_eq!(i.Anonymous.ki.wVk, VIRTUAL_KEY(0));
                assert_eq!(i.Anonymous.ki.wScan, scan);
                assert_eq!(i.Anonymous.ki.dwFlags, want);
            }
        }
        // NumLock（含 0xE045）：改用 wVk = VK_NUMLOCK + EXTENDEDKEY，不走扫描码
        for (scan, ext) in [(0x45, true), (0x45, false), (0, true)] {
            let down = key_input((scan, ext, VK_NUMLOCK), true);
            let up = key_input((scan, ext, VK_NUMLOCK), false);
            unsafe {
                assert_eq!(down.Anonymous.ki.wVk, VIRTUAL_KEY(VK_NUMLOCK));
                assert_eq!(down.Anonymous.ki.wScan, 0);
                assert_eq!(down.Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY);
                assert_eq!(up.Anonymous.ki.wVk, VIRTUAL_KEY(VK_NUMLOCK));
                assert_eq!(up.Anonymous.ki.wScan, 0);
                assert_eq!(up.Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
            }
        }
        // Pause（兼容旧版控制端发来的 0x45，避免被 Windows 映射成 NumLock）：改用 wVk = VK_PAUSE
        let pause_down = key_input((0x45, false, VK_PAUSE), true);
        let pause_up = key_input((0x45, false, VK_PAUSE), false);
        unsafe {
            assert_eq!(pause_down.Anonymous.ki.wVk, VIRTUAL_KEY(VK_PAUSE));
            assert_eq!(pause_down.Anonymous.ki.wScan, 0);
            assert_eq!(pause_down.Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(pause_up.Anonymous.ki.wVk, VIRTUAL_KEY(VK_PAUSE));
            assert_eq!(pause_up.Anonymous.ki.wScan, 0);
            assert_eq!(pause_up.Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
        }
        // Alt+PrtScn 先松 Alt 再松 PrtScn（按下 0x54、抬起 0xE037）：按同一个键记账，不残留卡键
        let (inj, _rx) = injector();
        inj.enter(1, 5, 10, 10);
        inj.key(1, 5, 0x38, false, 0xA4, true); // LAlt down
        inj.key(1, 5, 0x54, false, VK_SNAPSHOT, true); // SysRq down
        inj.key(1, 5, 0x38, false, 0xA4, false); // LAlt up
        inj.key(1, 5, 0x37, true, VK_SNAPSHOT, false); // PrtScn up
        // 恒扩展 / 恒非扩展键按下和抬起 ext 不一致时，规范化后按同一个键记账，不残留卡键
        inj.key(1, 5, 0x35, false, VK_DIVIDE, true);
        inj.key(1, 5, 0x35, true, VK_DIVIDE, false);
        inj.key(1, 5, 0, false, VK_LWIN, true);
        inj.key(1, 5, 0, true, VK_LWIN, false);
        inj.key(1, 5, 0x46, false, VK_CANCEL, true);
        inj.key(1, 5, 0x46, true, VK_CANCEL, false);
        inj.key(1, 5, 0x46, true, VK_SCROLL, true);
        inj.key(1, 5, 0x46, false, VK_SCROLL, false);
        inj.key(1, 5, 0x37, true, VK_MULTIPLY, true);
        inj.key(1, 5, 0x37, false, VK_MULTIPLY, false);
        inj.key(1, 5, 0x30, false, 0xAF, true); // VK_VOLUME_UP
        inj.key(1, 5, 0x30, true, 0xAF, false);
        assert!(!inj.lock().holds_any());
        sent();
        inj.leave(1, 5);
        assert!(sent().is_empty());
    }

    #[test]
    fn pause_cancel_and_scancode_vk_shift_do_not_leak_held_keys() {
        let (inj, _rx) = injector();
        inj.enter(1, 5, 10, 10);
        sent();

        // 1) Ctrl+Break 按下（VK_CANCEL），先松 Ctrl 再松 Pause（抬起变 VK_PAUSE）：
        //    应抬起实际按下去的 VK_CANCEL，不残留卡键
        inj.key(1, 5, 0x1D, false, VK_LCONTROL, true);
        inj.key(1, 5, 0x46, true, VK_CANCEL, true);
        inj.key(1, 5, 0x1D, false, VK_LCONTROL, false);
        sent();
        inj.key(1, 5, 0x45, false, VK_PAUSE, false);
        assert_eq!(sent(), vec![(0x46, true)]); // 注入了 VK_CANCEL 的扫描码抬起，而非孤立的 VK_PAUSE 抬起
        assert!(!inj.lock().holds_any());

        // 2) 反序：Pause 按下（VK_PAUSE），再按 Ctrl 后松开 Pause（抬起变 VK_CANCEL）：
        //    应抬起实际按下去的 VK_PAUSE，不残留卡键
        inj.key(1, 5, 0x45, false, VK_PAUSE, true);
        inj.key(1, 5, 0x1D, false, VK_LCONTROL, true);
        sent();
        inj.key(1, 5, 0x46, true, VK_CANCEL, false);
        assert_eq!(sent(), vec![(VK_PAUSE as u32, true)]);
        inj.key(1, 5, 0x1D, false, VK_LCONTROL, false);
        assert!(!inj.lock().holds_any());

        // 2b) Ctrl+Break 按下，松开 Ctrl 后 Pause 发生自动重复（VK_PAUSE 也按下），再松开 Pause：两个都抬起，不残留
        inj.key(1, 5, 0x1D, false, VK_LCONTROL, true);
        inj.key(1, 5, 0x46, true, VK_CANCEL, true);
        inj.key(1, 5, 0x1D, false, VK_LCONTROL, false);
        inj.key(1, 5, 0x45, false, VK_PAUSE, true); // 自动重复
        sent();
        inj.key(1, 5, 0x45, false, VK_PAUSE, false);
        assert_eq!(sent(), vec![(VK_PAUSE as u32, true), (0x46, true)]);
        assert!(!inj.lock().holds_any());

        // 3) 小键盘非扩展键（0x4B）：
        // 3a) 普通按下再抬起（远端 GetAsyncKeyState 已被扫描码抬起清掉）：不多发额外 vk 抬起
        DOWN_VKS.with(|d| *d.borrow_mut() = [false; 256]);
        inj.key(1, 5, 0x4B, false, 0x64, true);
        sent();
        inj.key(1, 5, 0x4B, false, 0x64, false);
        assert_eq!(sent(), vec![(0x4B, true)]);
        assert!(!inj.lock().holds_any());

        // 3b) Numpad4 → LShift → Numpad4 自动重复 → 松 LShift → 松 Numpad4（发送端 vk 前后相同，但远端同时卡着 0x25）：
        //     扫描码抬起后检查远端 vk_down，发现 VK_LEFT(0x25) 仍按着，立刻补抬 0x25
        inj.key(1, 5, 0x4B, false, 0x64, true);
        inj.key(1, 5, 0x4B, false, 0x25, true); // 自动重复：不占第二槽
        assert_eq!(inj.lock().keys.len(), 1);
        DOWN_VKS.with(|d| d.borrow_mut()[0x25] = true);
        sent();
        inj.key(1, 5, 0x4B, false, 0x64, false); // 发送端 vk 与按下相同，仍能清掉远端卡着的 0x25
        assert_eq!(sent(), vec![(0x4B, true), (0x25, true)]);
        assert!(!fake_vk_down(0x25));
        assert!(!inj.lock().holds_any());

        // 3c) 两端 NumLock 相反 / 按着小键盘4 切 NumLock 后直接 Leave：release 在扫描码抬起后检查远端 vk_down 补抬残留 vk
        inj.key(1, 5, 0x4B, false, 0x64, true);
        DOWN_VKS.with(|d| d.borrow_mut()[0x25] = true);
        sent();
        inj.leave(1, 5);
        assert_eq!(sent(), vec![(0x4B, true), (0x25, true)]);
        assert!(!fake_vk_down(0x25));
        assert!(!inj.lock().holds_any());
        inj.enter(1, 6, 10, 10);

        // 3d) 扩展导航键 (0x4B, true) 与小键盘 (0x4B, false) 同时按着：松开小键盘时不误抬扩展导航键的 VK_LEFT(0x25)
        inj.key(1, 6, 0x4B, true, 0x25, true);
        inj.key(1, 6, 0x4B, false, 0x64, true);
        DOWN_VKS.with(|d| d.borrow_mut()[0x25] = true);
        sent();
        inj.key(1, 6, 0x4B, false, 0x64, false);
        assert_eq!(sent(), vec![(0x4B, true)]); // 不误抬 0x25
        assert!(fake_vk_down(0x25));
        assert_eq!(inj.lock().keys.len(), 1);
        inj.key(1, 6, 0x4B, true, 0x25, false);
        DOWN_VKS.with(|d| d.borrow_mut()[0x25] = false);
        assert!(!inj.lock().holds_any());

        // 3e) 非小键盘扫描码按下与抬起 vk 不同（如切换键盘布局）：抬起补发原 vk，部分发送失败（1/2）保留待补抬项
        inj.key(1, 6, 0x1E, false, 0x41, true);
        sent();
        SEND_LIMIT.with(|l| l.set(Some(1)));
        inj.key(1, 6, 0x1E, false, 0x42, false);
        assert_eq!(sent(), vec![(0x1E, true)]);
        assert_eq!(inj.lock().keys, vec![(0, false, 0x41)]);
        inj.leave(1, 6);
        assert_eq!(sent(), vec![(0x41, true)]);
        assert!(!inj.lock().holds_any());
        inj.enter(1, 7, 10, 10);

        // 3f) 小键盘补抬部分发送失败时，未发出的 vk 留在 keys 里，下次 Leave 补抬
        inj.key(1, 7, 0x4B, false, 0x64, true);
        DOWN_VKS.with(|d| {
            d.borrow_mut()[0x64] = true;
            d.borrow_mut()[0x25] = true;
        });
        sent();
        inj.key(1, 7, 0x4B, false, 0x64, false); // 先清掉两个 vk；下面改测第 2 次 SendInput 失败
        assert_eq!(sent(), vec![(0x4B, true), (0x64, true), (0x25, true)]);
        inj.key(1, 7, 0x4B, false, 0x64, true);
        DOWN_VKS.with(|d| {
            d.borrow_mut()[0x64] = true;
            d.borrow_mut()[0x25] = true;
        });
        // 扫描码抬起 1 个成功，接着 extras 有 2 个；让第一次 release 时 extras 只发 1 个
        sent();
        inj.leave(1, 7);
        assert_eq!(sent(), vec![(0x4B, true), (0x64, true), (0x25, true)]);
        assert!(!inj.lock().holds_any());

        // 3g) Pause/Cancel 自动重复双抬部分失败（1/2）：未抬的留在 keys 里，下次 Leave 补抬
        inj.enter(1, 8, 10, 10);
        inj.key(1, 8, 0x46, true, VK_CANCEL, true);
        inj.key(1, 8, 0x45, false, VK_PAUSE, true);
        sent();
        SEND_LIMIT.with(|l| l.set(Some(1)));
        inj.key(1, 8, 0x45, false, VK_PAUSE, false);
        assert_eq!(sent(), vec![(VK_PAUSE as u32, true)]);
        assert_eq!(inj.lock().keys.len(), 1);
        inj.leave(1, 8);
        assert_eq!(sent(), vec![(0x46, true)]);
        assert!(!inj.lock().holds_any());

        // 4) 扩展导航键 (0x4B, true) 与小键盘 (0x4B, false) 互不混淆
        inj.enter(1, 9, 10, 10);
        inj.key(1, 9, 0x4B, true, 0x25, true);
        inj.key(1, 9, 0x4B, false, 0x64, false);
        assert!(inj.lock().holds_any());
        inj.key(1, 9, 0x4B, true, 0x25, false);
        assert!(!inj.lock().holds_any());

        sent();
        inj.leave(1, 9);
        assert!(sent().is_empty());
    }

    #[test]
    fn remote_busy_refuses_enter_and_kbd_enter() {
        let (inj, rx) = injector();
        REMOTE.with(|r| r.set(true));
        // 正在远程控制时：拒绝跨屏接管和只收键盘，回 Yield，不注入任何按键/移动
        inj.enter(1, 10, 50, 50);
        assert!(!inj.lock().is_active());
        assert_eq!(yields(&rx), vec![10]);
        assert!(sent().is_empty());

        inj.kbd_enter(1, 11);
        assert_eq!(inj.lock().kbd, None);
        assert_eq!(yields(&rx), vec![11]);
        inj.key(1, 11, 0x1e, false, 0x41, true);
        assert!(sent().is_empty());

        // 结束远程控制繁忙窗口后：恢复正常接管
        REMOTE.with(|r| r.set(false));
        inj.enter(1, 12, 50, 50);
        assert!(inj.lock().is_active());
        assert!(yields(&rx).is_empty());
        inj.kbd_enter(1, 13);
        assert_eq!(inj.lock().kbd, Some(13));
        assert!(yields(&rx).is_empty());
    }
}
