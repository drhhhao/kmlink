//! USB 键鼠线（SmartKMLink 这类两头各出一个 CDC 串口的对拷线）：把串口当成第二条通路，线插着就优先走线。
//!
//! 做法：不改会话层。本机在 127.0.0.1 上开一个“桥”端口，net 的 dialer 连它就等于经线连到对方；
//! 桥把这条 TCP 的字节流切成帧经串口送过去，对方的桥再连它自己的 127.0.0.1:cfg.port（kmlink 的监听端口）。
//! 握手、加密、会话替换等全部照旧（线上走的仍是会话层的密文）。鼠标位置 / 声音这类 UDP 包走 DGRAM 帧，不经 TCP。
//!
//! 线上帧：C5 3A | type(1) | id(4, LE) | len(2, LE) | payload(len ≤ 16 KiB) | crc32(4, LE，覆盖 type..payload)。
//!   type 低 7 位：HELLO / OPEN / DATA / CLOSE / DGRAM；最高位 = 这条连接是发送方开的（两边各自编号，互不冲突）。
//!   CRC 不对 / 长度离谱：跳过一个字节重新找帧头（插拔、对方重启时线里残留的半截数据就这样被丢掉）。
//! HELLO 每 250ms 一个，带本进程的 boot id。1.2 秒收不到 = 对方不在（kmlink 没开 / 卡死）：关掉经线的所有连接。
//!   对方 boot id 变了（重启了）同样全关。收到自己的 boot id = 线两头插在同一台电脑上，不算连上。
//! 串口读出错（拔线）：关串口、全关连接，每 2 秒重找一次。
//! 发送：一个写线程，先发 HELLO/OPEN/CLOSE/DGRAM（高优先），再发 DATA；DATA 队列至多 128 KiB，满了 TCP 那头就等着（背压）。
//!   文件连接（本机另开的“大块”桥端口进来的，OPEN 帧带 1 字节 1）的 DATA 进第三个队列（至多 256 KiB）：
//!   只有前两个队列都空时才发，一次至多 16 KiB —— 按键、鼠标永远插在文件数据前面。
//! 接收：cable-rx 只把 DATA 放进这条连接自己的收队列（大块 4 MiB，其他 1 MiB）就返回，由每条连接一个写线程
//!   （cable-lw）写本地 TCP；队列满了 / 写不进去只关这一条 —— 绝不因为一条连接卡住 cable-rx（HELLO、鼠标包都在它上面）。
//! 设备：按 USB 的 VID/PID 在注册表 Enum\USB 下找它的 PortName；环境变量 KMLINK_CABLE=off 关掉，=COMx 指定串口。
//!
//! 可靠传输（线路协议 v2，两头 HELLO 都报 v2 才用；对方是旧版就照旧）：
//!   实测（kmtest\serloss.exe，2026-11-09）这根线（其实是 Windows 的 usbser 驱动）在接收端一时没读、积压超过约 20 KB 时，
//!   会整包（512 字节）地丢 1～4 个 USB 包；积压 ≤ 20 KB 不丢；同时挂多个读请求、把驱动缓冲调大都没用。
//!   所以：OPEN / DATA / CLOSE 包进带序号的 REL 帧（id = 代 << 24 | 序号），对方按序收，收一批回 ACK（下一个想要的序号），
//!   跳号就回 NAK，发送方从那一帧起重发（go-back-N）；40ms 没有确认就试探（翻倍退避到 640ms）。
//!   没确认的数据设上限（窗口：文件数据 48 KB，总共 80 KB），积压多半到不了丢包的程度；重发兜底。
//!   代：本机关掉经线的全部连接（对方没了 / 重启了 / 串口重开 / 对方的接收重来过）就换一代、序号从 0 开始。
//!   同步不靠猜：HELLO 带 [本机发送的代、本机接收端的身份号、对方接收端的身份号（回显）]。
//!     接收端只从“回显了自己身份号”的 HELLO 学对方的代（换了代就关掉本机这头的连接、从 0 收），别的代的 REL 帧一律扔掉；
//!     发送端看到对方接收端换了身份号（它的串口重开了）就换一代。HELLO 里的代由写线程在发出时填（之后的 REL 帧都是这一代）；
//!     换代时立刻补发一个 HELLO，新一代的帧不用等下一个心跳。
//!   超时只重发最早那一帧试探（不整窗重发：对方卡着时整窗重发反而把积压推过丢包线）；5 秒一直没确认（对方 HELLO 照常）= 卡死，换一代。
//!   DGRAM（鼠标位置、声音）、HELLO、ACK/NAK 不编号：丢了就丢了。
//!   写串口不设超时：超时时驱动报“写了 0 字节”其实已经发出去一部分，补发会让对方收到重复的数据（实测）。

use crate::hub::Hub;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// 认得的线（USB 硬件 ID 前缀）。
const KNOWN: &[&str] = &["VID_0EA0&PID_7301"];
const SYNC: [u8; 2] = [0xC5, 0x3A];
const HDR: usize = 2 + 1 + 4 + 2;
const MAX_PAYLOAD: usize = 16 * 1024;
const T_HELLO: u8 = 1;
const T_OPEN: u8 = 2;
const T_DATA: u8 = 3;
const T_CLOSE: u8 = 4;
const T_DGRAM: u8 = 5;
/// 收方丢弃了对不上的数据（多半是收不过来）：请发方把文件数据放慢。老版本不认识，忽略。
const T_SLOW: u8 = 6;
/// 带序号的帧（v2）：id = 代(8 位) << 24 | 序号(24 位)；载荷 = 原帧的 type(1) + id(4, LE) + 载荷。
const T_REL: u8 = 7;
/// 确认（v2）：id = 代 << 24 | 下一个想要的序号（之前的都收到了）。
const T_ACK: u8 = 8;
/// 跳号了（v2）：id 同 ACK，请对方从这个序号起重发。
const T_NAK: u8 = 9;
const SEQ_MASK: u32 = 0xFF_FFFF;
/// 窗口：没确认的数据至多这么多（文件数据单算一个更小的上限：积压超过约 20 KB 线就丢包）。
/// 实测（本机 → 笔记本粘贴 200 MB）：16 KB 要 20 秒；24～128 KB 多数 12 秒、都没丢，但 24 KB 在笔记本忙时偶尔 19～34 秒
/// （回确认慢就卡住）。取 48 KB：对确认慢宽容些；万一积压过线丢了包，重发兜底（至多重发一个窗口）。
const WIN_ALL: usize = 80 * 1024;
const WIN_BULK: usize = 48 * 1024;

/// 文件数据的窗口（KMLINK_CABLE_WIN=<KB> 可改，测试用）；总窗口至少比它大 32 KB（按键、主会话永远有地方）。
fn win_bulk() -> usize {
    static W: OnceLock<usize> = OnceLock::new();
    *W.get_or_init(|| {
        std::env::var("KMLINK_CABLE_WIN").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|&k| (4..=1024).contains(&k)).map_or(WIN_BULK, |k| k * 1024)
    })
}

fn win_all() -> usize {
    WIN_ALL.max(win_bulk() + 32 * 1024)
}
/// 没收到确认多久重发（翻倍退避到 RTO_MAX）。
const RTO_MIN: Duration = Duration::from_millis(40);
const RTO_MAX: Duration = Duration::from_millis(640);
/// 同一个缺口至多隔这么久再要一次。
const NAK_AGAIN: Duration = Duration::from_millis(40);
/// 有没确认的数据、对方 HELLO 照常、却这么久一点确认都没有：卡死了，换一代重来。
const STUCK: Duration = Duration::from_secs(5);
/// HELLO（v2）：boot(8) + 版本(1) + 本机发送的代(1) + 本机接收端身份号(4) + 回显对方接收端身份号(4)。
const HELLO_V2_LEN: usize = 18;
const FLAG_SENDER_OPENED: u8 = 0x80;
const LINK_VER: u8 = 2;
const HELLO_EVERY: Duration = Duration::from_millis(250);
const PEER_DEAD: Duration = Duration::from_millis(1200);
const FIND_EVERY: Duration = Duration::from_secs(2);
/// TCP → 线：每次从本地连接读这么多（一个 DATA 帧），写线程两帧之间就能插进高优先的帧。
const PUMP_CHUNK: usize = 4096;
/// 写线程一次写给串口的量（凑够就写，高优先帧不受这个限制）。
const WRITE_BATCH: usize = 8 * 1024;
/// 排队等着上线的 DATA 至多这么多字节。
const LOW_MAX: usize = 128 * 1024;
/// 文件连接的 DATA 至多排这么多字节。
const BULK_MAX: usize = 256 * 1024;
/// 写线程一次至多取这么多文件数据（30 MB/s 下按键最多多等约 0.55 ms）。
const BULK_BATCH: usize = 16 * 1024;
/// 文件数据的发送速率（字节 / 秒），自适应：线不管流控，收的那台跟不上时（实测笔记本边收边写盘、约 20～30 MB/s）
/// 线里会混进几 KB 乱数据，整条文件连接只能断开重连。收方一发现乱数据就发 T_SLOW，发方降到 70%；
/// 3 秒没再出错就每秒加 1 MB/s，至多 BULK_RATE_MAX。
const BULK_RATE_START: f64 = 16.0 * 1e6;
const BULK_RATE_MAX: f64 = 30.0 * 1e6;
const BULK_RATE_MIN: f64 = 2.0 * 1e6;
const BULK_QUIET: Duration = Duration::from_secs(3);
/// 令牌桶至多攒这么久的额度。
const BULK_SLACK: Duration = Duration::from_millis(2);
/// 每条连接收方向（线 → 本地 TCP）至多排这么多，满了就关这一条。线上没有逐连接的流控，
/// 这里要容得下本地读方短暂卡住时线全速送来的量（30 MB/s × 约 1 秒）；卡太久由本地写 2 秒超时兜底。
/// 文件连接另受 B 端额度（≤ 8 MiB 在途）约束。
const RX_MAX: usize = 32 * 1024 * 1024;
const RX_MAX_BULK: usize = 16 * 1024 * 1024;
/// 高优先队列（主要是鼠标位置 / 声音）至多这么多帧，多了丢新的（对方不在时不会积压）。
const HIGH_MAX: usize = 512;
/// 线 → 本地连接：写不进去这么久就关掉这条连接。
const LOCAL_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- 帧（纯逻辑）

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC: [u32; 256] = crc_table();

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut c = !0u32;
    for p in parts {
        for &b in *p {
            c = CRC[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    !c
}

fn encode(t: u8, id: u32, payload: &[u8]) -> Vec<u8> {
    debug_assert!(payload.len() <= MAX_PAYLOAD);
    let mut v = Vec::with_capacity(HDR + payload.len() + 4);
    v.extend_from_slice(&SYNC);
    v.push(t);
    v.extend_from_slice(&id.to_le_bytes());
    v.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    v.extend_from_slice(payload);
    let c = crc32(&[&v[2..]]);
    v.extend_from_slice(&c.to_le_bytes());
    v
}

#[derive(Debug, PartialEq)]
struct RxFrame {
    t: u8,
    id: u32,
    payload: Vec<u8>,
}

/// b 开头是一个完整、校验正确的帧吗。
fn complete_at(b: &[u8]) -> bool {
    if b.len() < HDR || b[..2] != SYNC {
        return false;
    }
    let len = u16::from_le_bytes([b[7], b[8]]) as usize;
    let total = HDR + len + 4;
    len <= MAX_PAYLOAD
        && b.len() >= total
        && crc32(&[&b[2..HDR + len]]) == u32::from_le_bytes([b[total - 4], b[total - 3], b[total - 2], b[total - 1]])
}

/// 收帧：边收边找帧头，CRC 不对就跳过一个字节重找。
#[derive(Default)]
struct Parser {
    buf: Vec<u8>,
    pos: usize,
    /// 丢掉的字节数（排查用）。
    junk: u64,
}

impl Parser {
    fn push(&mut self, data: &[u8]) {
        if self.pos > 0 && (self.pos >= 64 * 1024 || self.pos == self.buf.len()) {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
    }

    fn skip(&mut self, n: usize) {
        self.pos += n;
        self.junk += n as u64;
    }

    fn next(&mut self) -> Option<RxFrame> {
        loop {
            let b = &self.buf[self.pos..];
            match b.windows(2).position(|w| w == SYNC) {
                Some(0) => {}
                Some(p) => self.skip(p),
                None => {
                    // 保留可能是半个帧头的最后一个字节
                    let keep = usize::from(b.last() == Some(&SYNC[0]));
                    self.skip(b.len() - keep);
                    return None;
                }
            }
            let b = &self.buf[self.pos..];
            if b.len() < HDR {
                return None;
            }
            let len = u16::from_le_bytes([b[7], b[8]]) as usize;
            if len > MAX_PAYLOAD {
                self.skip(1);
                continue;
            }
            let total = HDR + len + 4;
            if b.len() < total {
                // 还没收全。后面若已经有一个完整、校验对的帧，这个就是半截的（对方写到一半重启 / 写超时丢下的），扔掉
                match (1..b.len()).find(|&p| b[p..].starts_with(&SYNC) && complete_at(&b[p..])) {
                    Some(p) => {
                        self.skip(p);
                        continue;
                    }
                    None => return None,
                }
            }
            let want = u32::from_le_bytes([b[total - 4], b[total - 3], b[total - 2], b[total - 1]]);
            if crc32(&[&b[2..HDR + len]]) != want {
                self.skip(1);
                continue;
            }
            let f = RxFrame { t: b[2], id: u32::from_le_bytes([b[3], b[4], b[5], b[6]]), payload: b[HDR..HDR + len].to_vec() };
            self.pos += total;
            return Some(f);
        }
    }
}

// ---------------------------------------------------------------- 串口

mod port {
    use std::io;
    use windows::Win32::Devices::Communication::{COMMTIMEOUTS, PURGE_RXCLEAR, PURGE_TXCLEAR, PurgeComm, SetCommTimeouts};
    use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, ERROR_SEM_TIMEOUT, GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_MODE, OPEN_EXISTING, ReadFile, WriteFile,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::CreateEventW;
    use windows::core::PCWSTR;

    /// 重叠方式打开的串口：读线程和写线程可以同时各做各的（同步句柄上读会挡住写）。
    pub struct Port {
        h: HANDLE,
        rd_ev: HANDLE,
        wr_ev: HANDLE,
    }
    // SAFETY：句柄可以跨线程用；读只在读线程、写只在写线程（各用各的事件）
    unsafe impl Send for Port {}
    unsafe impl Sync for Port {}

    impl Port {
        pub fn open(name: &str) -> io::Result<Port> {
            let path = crate::sys::wide(&format!(r"\\.\{name}"));
            // SAFETY：path 以 0 结尾；返回的句柄由 Port 的 Drop 关
            unsafe {
                let h = CreateFileW(
                    PCWSTR(path.as_ptr()),
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    None,
                )?;
                let ev = |h| CreateEventW(None, true, false, PCWSTR::null()).inspect_err(|_| {
                    let _ = CloseHandle(h);
                });
                let rd_ev = ev(h)?;
                let wr_ev = match ev(h) {
                    Ok(e) => e,
                    Err(e) => {
                        let _ = CloseHandle(rd_ev);
                        return Err(e.into());
                    }
                };
                let p = Port { h, rd_ev, wr_ev };
                // 读：有数据立刻返回，没有就最多等 500ms。写：不设超时 —— 超时时驱动报的“已写字节”不准
                // （实测报 0、其实已经发出去 7 KB），补发会让对方收到重复的数据；对方不收就一直等，拔线 / 关串口时 CancelIoEx 叫醒
                let t = COMMTIMEOUTS {
                    ReadIntervalTimeout: u32::MAX,
                    ReadTotalTimeoutMultiplier: u32::MAX,
                    ReadTotalTimeoutConstant: 500,
                    WriteTotalTimeoutMultiplier: 0,
                    WriteTotalTimeoutConstant: 0,
                };
                SetCommTimeouts(p.h, &t)?;
                let _ = PurgeComm(p.h, PURGE_RXCLEAR | PURGE_TXCLEAR);
                Ok(p)
            }
        }

        fn io(&self, ev: HANDLE, f: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>) -> io::Result<usize> {
            let mut ov = OVERLAPPED { hEvent: ev, ..Default::default() };
            let mut n = 0u32;
            // SAFETY：ov 在操作完成（GetOverlappedResult 等待返回）之前一直有效；缓冲区由调用方借出同样够久
            unsafe {
                // usbser 的读写超时报 ERROR_SEM_TIMEOUT（121），不算出错：返回已传的字节数
                let timeout = |e: &windows::core::Error| e.code() == ERROR_SEM_TIMEOUT.to_hresult();
                if let Err(e) = f(&mut ov) {
                    if timeout(&e) {
                        return Ok(0);
                    }
                    if e.code() != ERROR_IO_PENDING.to_hresult() {
                        return Err(e.into());
                    }
                }
                if let Err(e) = GetOverlappedResult(self.h, &ov, &mut n, true) {
                    if !timeout(&e) {
                        return Err(e.into());
                    }
                }
            }
            Ok(n as usize)
        }

        /// 读到一些就返回；500ms 没有数据返回 0。
        pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
            // SAFETY：见 io
            self.io(self.rd_ev, |ov| unsafe { ReadFile(self.h, Some(buf), None, Some(ov)) })
        }

        /// 写一次；超时时返回已写的字节数（可能少于 buf.len()）。
        pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
            // SAFETY：见 io
            self.io(self.wr_ev, |ov| unsafe { WriteFile(self.h, Some(buf), None, Some(ov)) })
        }

        /// 让正在进行的读写立刻返回（关串口前）。
        pub fn cancel(&self) {
            // SAFETY：句柄有效
            unsafe {
                let _ = CancelIoEx(self.h, None);
            }
        }
    }

    impl Drop for Port {
        fn drop(&mut self) {
            // SAFETY：三个句柄都是本对象独占的
            unsafe {
                let _ = CloseHandle(self.h);
                let _ = CloseHandle(self.rd_ev);
                let _ = CloseHandle(self.wr_ev);
            }
        }
    }

    /// 注册表 Enum\USB 下这几类设备登记过的串口名（插着的、拔掉的都有，打开时再分辨）。
    pub fn candidates(known: &[&str]) -> Vec<String> {
        use windows::Win32::System::Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
        };
        fn subkeys(k: HKEY) -> Vec<String> {
            let mut out = Vec::new();
            let mut i = 0u32;
            loop {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                // SAFETY：name/len 描述同一块缓冲
                let r = unsafe {
                    RegEnumKeyExW(k, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None)
                };
                if r.is_err() {
                    return out;
                }
                out.push(String::from_utf16_lossy(&name[..len as usize]));
                i += 1;
            }
        }
        fn open(parent: HKEY, sub: &str) -> Option<HKEY> {
            let w = crate::sys::wide(sub);
            let mut k = HKEY::default();
            // SAFETY：w 以 0 结尾
            unsafe { RegOpenKeyExW(parent, PCWSTR(w.as_ptr()), None, KEY_READ, &mut k) }.is_ok().then_some(k)
        }
        let mut ports = Vec::new();
        let Some(usb) = open(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Enum\USB") else { return ports };
        for dev in subkeys(usb) {
            let up = dev.to_ascii_uppercase();
            if !known.iter().any(|k| up.starts_with(k)) {
                continue;
            }
            let Some(dk) = open(usb, &dev) else { continue };
            for inst in subkeys(dk) {
                let sub = crate::sys::wide(&format!(r"{inst}\Device Parameters"));
                let val = crate::sys::wide("PortName");
                let mut buf = [0u16; 64];
                let mut len = (buf.len() * 2) as u32;
                // SAFETY：buf/len 描述同一块缓冲
                let r = unsafe {
                    RegGetValueW(
                        dk,
                        PCWSTR(sub.as_ptr()),
                        PCWSTR(val.as_ptr()),
                        RRF_RT_REG_SZ,
                        None,
                        Some(buf.as_mut_ptr().cast()),
                        Some(&mut len),
                    )
                };
                if r.is_ok() {
                    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    let p = String::from_utf16_lossy(&buf[..n]);
                    if p.to_ascii_uppercase().starts_with("COM") && !ports.contains(&p) {
                        ports.push(p);
                    }
                }
            }
            // SAFETY：dk 由 open 打开
            unsafe {
                let _ = RegCloseKey(dk);
            }
        }
        // SAFETY：usb 由 open 打开
        unsafe {
            let _ = RegCloseKey(usb);
        }
        ports
    }
}

// ---------------------------------------------------------------- 线

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    /// 本机开的连接（本机 dialer → 桥端口）。
    mine: bool,
    id: u32,
}

#[derive(Default)]
struct Link {
    /// 打开着的串口（名字）。
    port: Option<String>,
    /// 每次打开串口加一：写线程、桥连接看到它变了就收手。
    ep: u64,
    peer_boot: Option<u64>,
    heard: Option<Instant>,
    /// 对方 kmlink 在线（1.2 秒内收到过它的 HELLO）。
    alive: bool,
    /// 上次打开失败的原因（同样的不重复写日志）。
    last_err: String,
    /// 对方接收端的身份号（HELLO 里报的；变了 = 它的串口重开过，收的状态从头来）
    peer_rx: Option<u32>,
}

#[derive(Default)]
struct TxQ {
    ep: u64,
    high: VecDeque<Vec<u8>>,
    low: VecDeque<Vec<u8>>,
    low_bytes: usize,
    /// 文件连接的 DATA：前两个队列都空时才发。
    bulk: VecDeque<Vec<u8>>,
    bulk_bytes: usize,
    /// 可靠传输（两头都是 v2）。
    rel: bool,
    seq: SeqTx,
}

/// 可靠传输的发送端：编了号、还没被确认的帧（[base, next) 依次排着），send_at = 下一个要（重）发的。
#[derive(Default)]
struct SeqTx {
    /// 这一代的代号
    era: u8,
    base: u32,
    next: u32,
    send_at: u32,
    unacked: VecDeque<Vec<u8>>,
    /// unacked 的总字节
    inflight: usize,
    /// 有没确认的数据时：上次有进展（发出 / 被确认）的时刻
    progress: Option<Instant>,
    rto: Duration,
    /// 重发的次数（日志）
    resent: u64,
    /// 超时了：先只发最早那一帧试探，等到确认 / NAK 再接着发
    probing: bool,
    probe_due: bool,
    /// 有没确认的数据时：上次被确认（或开始有没确认的数据）的时刻（卡死判断）
    acked_at: Option<Instant>,
}

/// a 在 b 前面（24 位序号，绕回也对）。
fn seq_before(a: u32, b: u32) -> bool {
    let d = b.wrapping_sub(a) & SEQ_MASK;
    d != 0 && d < 1 << 23
}

/// HELLO 在写线程发出的那一刻填上：发送的代（之后的 REL 帧都是这一代、之前那一代的都已经发出去了）、
/// 本机接收端身份号、回显的对方接收端身份号。都在发出时填，线上 HELLO 的先后就是状态的先后
/// （别的线程早先组好、晚到队列的 HELLO 不会带着旧的回显把对方的接收状态冲掉）。
fn stamp_hello(f: &[u8], era: u8, token: u32, echo: u32) -> Vec<u8> {
    if f.len() < HDR + HELLO_V2_LEN + 4 {
        return f.to_vec();
    }
    let mut p = f[HDR..f.len() - 4].to_vec();
    p[9] = era;
    p[10..14].copy_from_slice(&token.to_le_bytes());
    p[14..18].copy_from_slice(&echo.to_le_bytes());
    encode(T_HELLO, 0, &p)
}

/// OPEN / DATA / CLOSE 要编号（DGRAM、HELLO 等不编）。
fn sequenced(f: &[u8]) -> bool {
    f.len() > HDR && matches!(f[2] & 0x7F, T_OPEN | T_DATA | T_CLOSE)
}

impl SeqTx {
    fn new(era: u8) -> SeqTx {
        SeqTx { era, rto: RTO_MIN, ..Default::default() }
    }

    fn id(&self, seq: u32) -> u32 {
        (self.era as u32) << 24 | (seq & SEQ_MASK)
    }

    /// 编号排进去（之后由 take 发出）。
    fn wrap(&mut self, f: &[u8]) {
        let mut inner = Vec::with_capacity(f.len() - HDR - 4 + 5);
        inner.push(f[2]);
        inner.extend_from_slice(&f[3..7]);
        inner.extend_from_slice(&f[HDR..f.len() - 4]);
        debug_assert!(inner.len() <= MAX_PAYLOAD);
        let w = encode(T_REL, self.id(self.next), &inner);
        self.inflight += w.len();
        if self.unacked.is_empty() {
            self.acked_at = Some(Instant::now());
        }
        self.unacked.push_back(w);
        self.next = (self.next + 1) & SEQ_MASK;
    }

    /// 还有排着没发的（新的或要重发的；试探中只有那一帧试探）。
    fn pending(&self) -> bool {
        if self.probing { self.probe_due } else { self.send_at != self.next }
    }

    /// 从 send_at 起依次取出要发的帧，至多 max 字节（至少一帧）。试探中：只发最早那一帧。
    fn take(&mut self, out: &mut Vec<u8>, max: usize) {
        if self.probing {
            if self.probe_due && !self.unacked.is_empty() {
                out.extend_from_slice(&self.unacked[0]);
                self.send_at = (self.base + 1) & SEQ_MASK;
                self.progress = Some(Instant::now());
            }
            self.probe_due = false;
            return;
        }
        let mut i = (self.send_at.wrapping_sub(self.base) & SEQ_MASK) as usize;
        let start = out.len();
        while i < self.unacked.len() && (out.len() == start || out.len() - start + self.unacked[i].len() <= max) {
            out.extend_from_slice(&self.unacked[i]);
            i += 1;
        }
        if out.len() > start {
            self.send_at = (self.base + i as u32) & SEQ_MASK;
            self.progress.get_or_insert_with(Instant::now);
        }
    }

    /// 对方说 e 之前的都收到了。Some(有没有进展)；None = e 不在 [base, next] 里（对不上了，只能换一代）。
    fn ack(&mut self, e: u32) -> Option<bool> {
        let n = (e.wrapping_sub(self.base) & SEQ_MASK) as usize;
        if n > self.unacked.len() {
            return None;
        }
        if n == 0 {
            return Some(false);
        }
        for _ in 0..n {
            if let Some(f) = self.unacked.pop_front() {
                self.inflight -= f.len();
            }
        }
        self.base = e;
        if seq_before(self.send_at, e) {
            self.send_at = e;
        }
        let now = Instant::now();
        self.progress = (!self.unacked.is_empty()).then_some(now);
        self.acked_at = (!self.unacked.is_empty()).then_some(now);
        self.rto = RTO_MIN;
        self.probing = false;
        self.probe_due = false;
        Some(true)
    }

    /// 对方说 e 那一帧没收到（e 之前的都收到了）：从 e 起重发。false = e 对不上（只能换一代）。
    fn nak(&mut self, e: u32) -> bool {
        if self.ack(e).is_none() {
            return false;
        }
        // 现在 base == e
        if !self.unacked.is_empty() && (self.probing || self.send_at != self.base) {
            self.resent += 1;
            self.send_at = self.base;
        }
        self.probing = false;
        self.probe_due = false;
        true
    }

    /// 超时没确认：只重发最早那一帧试探（等它的确认 / NAK 再接着发）。返回下一次该检查的时刻。
    fn check_rto(&mut self, now: Instant) -> Option<Instant> {
        let t = self.progress?;
        if self.unacked.is_empty() {
            self.progress = None;
            return None;
        }
        if now >= t + self.rto {
            self.send_at = self.base;
            self.probing = true;
            self.probe_due = true;
            self.resent += 1;
            self.progress = Some(now);
            self.rto = (self.rto * 2).min(RTO_MAX);
            return Some(now + self.rto);
        }
        Some(t + self.rto)
    }

    /// 有没确认的数据、却 STUCK 这么久一点确认都没有。
    fn stuck(&self, now: Instant) -> bool {
        !self.unacked.is_empty() && self.acked_at.is_some_and(|t| now.saturating_duration_since(t) >= STUCK)
    }

    /// 窗口里还能再放 len 字节吗（一帧都没有时总能放一帧）。
    fn room(&self, len: usize, win: usize) -> bool {
        self.inflight == 0 || self.inflight + len <= win
    }
}

/// 可靠传输的接收端（cable-rx 线程自己的）。
#[derive(Default)]
struct SeqRx {
    /// 对方现在的代：只从回显了本机接收端身份号的 HELLO 学（None = 还没对上，REL 帧一律扔掉）
    era: Option<u8>,
    expected: u32,
    /// 收到了新的，该回 ACK
    ack_due: bool,
    /// 上次要的缺口
    nak: Option<(u32, Instant)>,
}

/// 收到一个 REL 帧该怎么办。
#[derive(Debug, PartialEq)]
enum RelIn {
    /// 按序到了：交上去（里面的原帧）
    Deliver(RxFrame),
    /// 跳号：Some = 回 NAK 要这个号
    Gap(Option<u32>),
    /// 重复 / 旧的一代：扔掉
    Drop,
}

impl SeqRx {
    /// 对方的 HELLO 说它现在发的是第 era 代（且回显了本机接收端的身份号）。返回 true = 对方换了代（它那头的连接都没了）。
    fn sync(&mut self, era: u8) -> bool {
        if self.era == Some(era) {
            return false;
        }
        let had = self.era.is_some();
        self.era = Some(era);
        self.expected = 0;
        self.nak = None;
        had
    }

    fn accept(&mut self, f: &RxFrame, now: Instant) -> RelIn {
        let (era, seq) = ((f.id >> 24) as u8, f.id & SEQ_MASK);
        // 不是 HELLO 说好的那一代（旧的残帧 / 新一代的 HELLO 还没到 / 还没对上）：扔掉，对方超时会再发
        if self.era != Some(era) {
            return RelIn::Drop;
        }
        if seq == self.expected {
            self.expected = (seq + 1) & SEQ_MASK;
            self.ack_due = true;
            self.nak = None;
            if f.payload.len() < 5 {
                return RelIn::Drop;
            }
            let inner = RxFrame {
                t: f.payload[0],
                id: u32::from_le_bytes([f.payload[1], f.payload[2], f.payload[3], f.payload[4]]),
                payload: f.payload[5..].to_vec(),
            };
            return RelIn::Deliver(inner);
        }
        if seq_before(self.expected, seq) {
            let ask = self.nak.is_none_or(|(s, t)| s != self.expected || now.duration_since(t) >= NAK_AGAIN);
            if ask {
                self.nak = Some((self.expected, now));
            }
            return RelIn::Gap(ask.then_some(self.expected));
        }
        // 重复（对方重发了已经收到的）：再确认一次
        self.ack_due = true;
        RelIn::Drop
    }

    fn id(&self) -> u32 {
        (self.era.unwrap_or(0) as u32) << 24 | self.expected
    }
}

/// 线 → 本地 TCP 的收队列。
#[derive(Default)]
struct RxQ {
    q: VecDeque<Vec<u8>>,
    bytes: usize,
    closed: bool,
}

/// 一条经线的连接。
struct Conn {
    /// 文件连接（DATA 走大块队列）。
    bulk: bool,
    /// 本地这头的 TCP（对方开的连接要等写线程连上本机端口后才有）。
    stream: OnceLock<Arc<TcpStream>>,
    rx: Mutex<RxQ>,
    rx_cv: Condvar,
}

impl Conn {
    fn new(bulk: bool) -> Arc<Conn> {
        Arc::new(Conn { bulk, stream: OnceLock::new(), rx: Mutex::new(RxQ::default()), rx_cv: Condvar::new() })
    }

    fn shut(&self) {
        lock(&self.rx).closed = true;
        self.rx_cv.notify_all();
        if let Some(s) = self.stream.get() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

type Sink = Box<dyn Fn(&[u8]) + Send + Sync>;
type Notify = Box<dyn Fn() + Send + Sync>;

pub struct Cable {
    hub: Arc<Hub>,
    boot: u64,
    link: Mutex<Link>,
    port: Mutex<Option<Arc<port::Port>>>,
    conns: Mutex<HashMap<Key, Arc<Conn>>>,
    /// 桥连到本机 kmlink 的连接，在 kmlink 那边看到的对端地址（= 这些连接的本地地址）。
    inbound: Mutex<HashSet<SocketAddr>>,
    listen: OnceLock<SocketAddr>,
    /// 文件连接用的桥端口（从这里进来的连接走大块队列）。
    listen_bulk: OnceLock<SocketAddr>,
    next_id: AtomicU32,
    tx: Mutex<TxQ>,
    tx_cv: Condvar,
    sink: OnceLock<Sink>,
    notify: OnceLock<Notify>,
    pace: Mutex<Pace>,
    /// 发送端下一代的代号（每次关掉全部连接加一，进程内一直累加：对方据此认出新的一代）
    era: std::sync::atomic::AtomicU8,
    /// 本机接收端的身份号（每个 cable-rx 线程一个，非 0）
    rx_token: AtomicU32,
}

/// 文件数据的发送速率（见 BULK_RATE_*）。
struct Pace {
    rate: f64,
    /// KMLINK_BULK_PACE=<MB/s> 定死（测试用；0 = 不限）。
    fixed: bool,
    slowed: Option<Instant>,
    raised: Instant,
}

impl Pace {
    fn new() -> Pace {
        let fixed = std::env::var("KMLINK_BULK_PACE").ok().and_then(|v| v.parse::<f64>().ok());
        Pace { rate: fixed.map_or(BULK_RATE_START, |mb| mb * 1e6), fixed: fixed.is_some(), slowed: None, raised: Instant::now() }
    }

    /// 现在的速率（顺带：安静够久就往上加）。
    fn now(&mut self) -> f64 {
        if !self.fixed && self.rate < BULK_RATE_MAX && self.slowed.is_none_or(|t| t.elapsed() > BULK_QUIET) && self.raised.elapsed() >= Duration::from_secs(1) {
            self.rate = (self.rate + 1e6).min(BULK_RATE_MAX);
            self.raised = Instant::now();
        }
        self.rate
    }

    /// 对方说收不过来。返回降到的速率（同一阵乱数据只降一次：300ms 内的重复请求不算）。
    fn slow(&mut self) -> Option<f64> {
        if self.fixed || self.slowed.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return None;
        }
        self.rate = (self.rate * 0.7).max(BULK_RATE_MIN);
        self.slowed = Some(Instant::now());
        self.raised = Instant::now();
        Some(self.rate)
    }
}

/// 启动（KMLINK_CABLE=off 时不启动）。
pub fn start(hub: Arc<Hub>) -> Option<Arc<Cable>> {
    let forced = std::env::var("KMLINK_CABLE").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if forced.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("off")) {
        crate::log!("USB 线：已用 KMLINK_CABLE=off 关闭");
        return None;
    }
    let boot = u64::from_le_bytes(crate::crypto::random32()[..8].try_into().unwrap_or_default());
    let c = Arc::new(Cable {
        hub,
        boot,
        link: Mutex::new(Link::default()),
        port: Mutex::new(None),
        conns: Mutex::new(HashMap::new()),
        inbound: Mutex::new(HashSet::new()),
        listen: OnceLock::new(),
        listen_bulk: OnceLock::new(),
        next_id: AtomicU32::new(1),
        tx: Mutex::new(TxQ::default()),
        tx_cv: Condvar::new(),
        sink: OnceLock::new(),
        notify: OnceLock::new(),
        pace: Mutex::new(Pace::new()),
        era: std::sync::atomic::AtomicU8::new((boot >> 8) as u8),
        rx_token: AtomicU32::new(0),
    });
    for bulk in [false, true] {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) {
            Ok(l) => {
                if let Ok(a) = l.local_addr() {
                    let _ = if bulk { c.listen_bulk.set(a) } else { c.listen.set(a) };
                }
                let me = c.clone();
                spawn("cable-bridge", move || me.run_bridge(l, bulk));
            }
            Err(e) if !bulk => {
                crate::log!("USB 线：本地桥端口打开失败：{e}，不用线");
                return None;
            }
            Err(e) => crate::log!("USB 线：文件用的桥端口打开失败：{e}（文件改走局域网）"),
        }
    }
    let me = c.clone();
    spawn("cable", move || me.run_manager(forced));
    Some(c)
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    match std::thread::Builder::new().name(name.into()).spawn(f) {
        Ok(_) => true,
        Err(e) => {
            crate::log!("USB 线：创建线程 {name} 失败：{e}");
            false
        }
    }
}

impl Cable {
    /// 收到对方经线发来的 UDP 包（鼠标位置 / 声音）交给谁。
    pub fn set_sink(&self, f: Sink) {
        let _ = self.sink.set(f);
    }

    /// 线通了 / 断了时叫一声（net 的 dialer 立刻重拨）。
    pub fn set_notify(&self, f: Notify) {
        let _ = self.notify.set(f);
    }

    /// 线通着（串口开着、对方 kmlink 在线）。
    pub fn ready(&self) -> bool {
        let l = lock(&self.link);
        l.port.is_some() && l.alive
    }

    /// 线通着时，连这个地址 = 经线连到对方。
    pub fn dial_addr(&self) -> Option<SocketAddr> {
        if self.ready() { self.listen.get().copied() } else { None }
    }

    /// 线通着时，文件连接连这个地址（走大块队列，不和按键抢线）。
    pub fn dial_bulk_addr(&self) -> Option<SocketAddr> {
        if self.ready() { self.listen_bulk.get().copied() } else { None }
    }

    /// 这条连接（net 看到的对端地址）是经线的吗。
    pub fn owns(&self, peer: SocketAddr) -> bool {
        self.listen.get() == Some(&peer) || self.listen_bulk.get() == Some(&peer) || lock(&self.inbound).contains(&peer)
    }

    /// 经线发一个 UDP 包；线不通返回 false。
    pub fn send_dgram(&self, pkt: &[u8]) -> bool {
        if pkt.len() > MAX_PAYLOAD || !self.ready() {
            return false;
        }
        self.push_high(encode(T_DGRAM, 0, pkt))
    }

    fn wake_net(&self) {
        if let Some(f) = self.notify.get() {
            f();
        }
    }

    fn push_high(&self, f: Vec<u8>) -> bool {
        let mut q = lock(&self.tx);
        if q.high.len() >= HIGH_MAX {
            return false;
        }
        q.high.push_back(f);
        drop(q);
        self.tx_cv.notify_all();
        true
    }

    /// DATA 进低优先（文件连接：大块）队列；满了就等（背压）。串口换了代 / 连接已关：false。
    fn push_data(&self, ep: u64, key: Key, bulk: bool, f: Vec<u8>) -> bool {
        let mut q = lock(&self.tx);
        loop {
            if q.ep != ep || !lock(&self.conns).contains_key(&key) {
                return false;
            }
            let full = if bulk { q.bulk_bytes >= BULK_MAX } else { q.low_bytes >= LOW_MAX };
            if !full {
                break;
            }
            q = self.tx_cv.wait_timeout(q, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
        }
        if bulk {
            q.bulk_bytes += f.len();
            q.bulk.push_back(f);
        } else {
            q.low_bytes += f.len();
            q.low.push_back(f);
        }
        drop(q);
        self.tx_cv.notify_all();
        true
    }

    fn frame_type(t: u8, key: Key) -> u8 {
        if key.mine { t | FLAG_SENDER_OPENED } else { t }
    }

    /// 关掉经线的全部连接（会话随之断开，net 改走网络重连）；可靠传输换一代、序号从 0 开始。
    fn close_all(&self) {
        self.close_conns(false);
        let mut q = lock(&self.tx);
        q.high.retain(|f| f.get(2).is_some_and(|t| t & 0x7F == T_HELLO));
        q.seq = SeqTx::new(self.next_era());
        drop(q);
        // 马上宣布新的一代（新一代的 REL 帧排在它后面，对方不用等下一个心跳）
        self.push_high(self.hello());
    }

    /// 只关连接、清还没编号的数据（对方换了一代时用：不动本机的序号，免得两头互相触发）。
    /// tell_peer：每条都告诉对方（它重来之后可能已经接下了本机刚开的连接）。
    fn close_conns(&self, tell_peer: bool) {
        let all: Vec<_> = lock(&self.conns).drain().collect();
        lock(&self.inbound).clear();
        for (key, c) in all {
            c.shut();
            if tell_peer {
                self.push_high(encode(Self::frame_type(T_CLOSE, key), key.id, &[]));
            }
        }
        let mut q = lock(&self.tx);
        q.low.clear();
        q.low_bytes = 0;
        q.bulk.clear();
        q.bulk_bytes = 0;
        drop(q);
        self.tx_cv.notify_all();
    }

    /// HELLO（代由写线程发出时填）。
    fn hello(&self) -> Vec<u8> {
        let mut p = Vec::with_capacity(HELLO_V2_LEN);
        p.extend_from_slice(&self.boot.to_le_bytes());
        p.push(LINK_VER);
        p.push(0);
        p.extend_from_slice(&self.rx_token.load(Ordering::Relaxed).to_le_bytes());
        p.extend_from_slice(&lock(&self.link).peer_rx.unwrap_or(0).to_le_bytes());
        encode(T_HELLO, 0, &p)
    }

    fn next_era(&self) -> u8 {
        self.era.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }

    fn close_conn(&self, key: Key, tell_peer: bool) {
        let Some(c) = lock(&self.conns).remove(&key) else { return };
        if let Some(a) = c.stream.get().and_then(|s| s.local_addr().ok()) {
            lock(&self.inbound).remove(&a);
        }
        c.shut();
        if tell_peer {
            self.push_high(encode(Self::frame_type(T_CLOSE, key), key.id, &[]));
        }
        self.tx_cv.notify_all();
    }

    fn epoch(&self) -> u64 {
        lock(&self.link).ep
    }

    // ------------------------------------------------------------ 线程

    /// 找串口、打开、发 HELLO、看对方在不在。
    fn run_manager(self: Arc<Self>, forced: Option<String>) {
        loop {
            if lock(&self.link).port.is_none() {
                if !self.try_open(forced.as_deref()) {
                    std::thread::sleep(FIND_EVERY);
                    continue;
                }
            }
            self.push_high(self.hello());
            let died = {
                let mut l = lock(&self.link);
                if l.alive && l.heard.is_none_or(|t| t.elapsed() > PEER_DEAD) {
                    l.alive = false;
                    true
                } else {
                    false
                }
            };
            if died {
                crate::log!("USB 线：对方 kmlink 没有回应，暂不走线");
                self.close_all();
                self.wake_net();
            }
            std::thread::sleep(HELLO_EVERY);
        }
    }

    fn try_open(self: &Arc<Self>, forced: Option<&str>) -> bool {
        let names = match forced {
            Some(p) => vec![p.to_string()],
            None => port::candidates(KNOWN),
        };
        let mut err = String::new();
        for name in &names {
            match port::Port::open(name) {
                Ok(p) => {
                    let p = Arc::new(p);
                    let ep = {
                        let mut l = lock(&self.link);
                        l.ep += 1;
                        l.port = Some(name.clone());
                        l.peer_boot = None;
                        l.heard = None;
                        l.alive = false;
                        l.last_err.clear();
                        l.peer_rx = None;
                        l.ep
                    };
                    {
                        let mut q = lock(&self.tx);
                        *q = TxQ { ep, seq: SeqTx::new(self.next_era()), ..Default::default() };
                    }
                    *lock(&self.port) = Some(p.clone());
                    // 新的接收端：换个身份号（对方看到就换一代、从 0 发给我们）。要在起读线程、发第一个 HELLO 之前定
                    let t = crate::crypto::random32();
                    self.rx_token.store(u32::from_le_bytes([t[0], t[1], t[2], t[3]]) | 1, Ordering::Relaxed);
                    crate::log!("USB 线：已打开 {name}");
                    let (me, pr) = (self.clone(), p.clone());
                    spawn("cable-rx", move || me.run_reader(pr, ep));
                    let me = self.clone();
                    spawn("cable-tx", move || me.run_writer(p, ep));
                    return true;
                }
                Err(e) => err = format!("{name} 打不开：{e}"),
            }
        }
        // 没插线时注册表里也可能留着旧记录：打不开只在原因变了时记一次
        let mut l = lock(&self.link);
        if !err.is_empty() && l.last_err != err {
            crate::log!("USB 线：{err}");
            l.last_err = err;
        }
        false
    }

    /// 串口坏了（拔线）：关掉，全关连接，等 manager 重找。
    fn port_lost(&self, ep: u64, why: &str) {
        {
            let mut l = lock(&self.link);
            if l.ep != ep || l.port.is_none() {
                return;
            }
            crate::log!("USB 线：{} 断开（{why}）", l.port.as_deref().unwrap_or("?"));
            l.port = None;
            l.alive = false;
            l.peer_boot = None;
            l.ep += 1;
        }
        if let Some(p) = lock(&self.port).take() {
            p.cancel();
        }
        lock(&self.tx).ep = u64::MAX;
        self.close_all();
        self.wake_net();
    }

    fn run_reader(self: Arc<Self>, p: Arc<port::Port>, ep: u64) {
        // 鼠标位置在这里交给注入：一来就要处理
        crate::sys::boost_thread(true);
        let mut buf = vec![0u8; 64 * 1024];
        let mut parser = Parser::default();
        // 丢弃的字节（CRC 不对 / 半截帧）：至多每秒记一次（排查线上丢数据）
        let (mut junk_logged, mut junk_at) = (0u64, Instant::now());
        let mut slow_sent: Option<Instant> = None;
        let mut rx = SeqRx::default();
        // 测试：KMLINK_CABLE_STALL=<毫秒> 每 50ms 故意卡这么久不读（在真线上造丢包，看重发能不能兜住）
        let stall = std::env::var("KMLINK_CABLE_STALL").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&m| m > 0 && m <= 1000);
        let mut stall_at = Instant::now();
        if let Some(ms) = stall {
            crate::log!("USB 线：测试：每 50ms 故意卡 {ms}ms 不读");
        }
        let why = loop {
            if let Some(ms) = stall
                && stall_at.elapsed() >= Duration::from_millis(50)
            {
                std::thread::sleep(Duration::from_millis(ms));
                stall_at = Instant::now();
            }
            if self.epoch() != ep {
                return;
            }
            let n = match p.read(&mut buf) {
                Ok(n) => n,
                Err(e) => break e.to_string(),
            };
            if n == 0 {
                continue;
            }
            let junk0 = parser.junk;
            parser.push(&buf[..n]);
            while let Some(f) = parser.next() {
                self.on_frame(f, ep, &mut rx);
            }
            // 这一批按序收到了新的：回一个确认（一批一个，不是一帧一个）
            if rx.ack_due {
                rx.ack_due = false;
                self.push_high(encode(T_ACK, rx.id(), &[]));
            }
            if parser.junk > junk0 && !lock(&self.tx).rel && slow_sent.is_none_or(|t: Instant| t.elapsed() > Duration::from_millis(200)) {
                // 多半是本机收不过来：请对方放慢文件数据
                self.push_high(encode(T_SLOW, 0, &[]));
                slow_sent = Some(Instant::now());
            }
            if parser.junk > junk_logged && junk_at.elapsed() >= Duration::from_secs(1) {
                crate::log!("USB 线：丢弃了 {} 字节对不上的数据（累计 {}）", parser.junk - junk_logged, parser.junk);
                junk_logged = parser.junk;
                junk_at = Instant::now();
            }
        };
        self.port_lost(ep, &why);
    }

    /// 在 cable-rx 上：绝不阻塞（不写本地 TCP、不 connect）。
    fn on_frame(self: &Arc<Self>, f: RxFrame, ep: u64, rx: &mut SeqRx) {
        let kind = f.t & 0x7F;
        // 发送方开的连接 = 本机看来是对方开的
        let key = Key { mine: f.t & FLAG_SENDER_OPENED == 0, id: f.id };
        match kind {
            T_HELLO => {
                if f.payload.len() < 8 {
                    return;
                }
                let boot = u64::from_le_bytes(f.payload[..8].try_into().unwrap_or_default());
                let ver = f.payload.get(8).copied().unwrap_or(1);
                if boot == self.boot {
                    let mut l = lock(&self.link);
                    if l.last_err != "loop" {
                        crate::log!("USB 线：线的两头插在同一台电脑上，不用");
                        l.last_err = "loop".into();
                    }
                    return;
                }
                let v2 = (ver >= 2 && f.payload.len() >= HELLO_V2_LEN).then(|| {
                    let u = |i: usize| u32::from_le_bytes([f.payload[i], f.payload[i + 1], f.payload[i + 2], f.payload[i + 3]]);
                    (f.payload[9], u(10), u(14))
                });
                {
                    // 两头都是 v2 才走可靠传输。在链路算“通了”之前定下来：之后桥接进来的 OPEN 就按新格式编号。
                    // 只在没有连接时会变（对方换版本必然是重启了，下面会全关）
                    let mut q = lock(&self.tx);
                    let rel = v2.is_some();
                    if q.rel != rel && q.ep == ep {
                        q.rel = rel;
                        q.seq = SeqTx::new(self.next_era());
                        drop(q);
                        crate::log!("USB 线：{}", if rel { "可靠传输（丢了会重发）" } else { "对方是旧版，不用可靠传输" });
                        if rel {
                            self.push_high(self.hello());
                        }
                    }
                }
                let (restarted, up) = {
                    let mut l = lock(&self.link);
                    if l.ep != ep {
                        return;
                    }
                    let restarted = l.peer_boot.is_some_and(|b| b != boot);
                    l.peer_boot = Some(boot);
                    l.heard = Some(Instant::now());
                    let up = !l.alive || restarted;
                    l.alive = true;
                    (restarted, up)
                };
                if restarted {
                    crate::log!("USB 线：对方 kmlink 重启了");
                    lock(&self.link).peer_rx = None;
                    rx.era = None;
                    self.close_all();
                }
                if let Some((era, token, echo)) = v2 {
                    // 对方的接收端换了身份（它的串口重开过）：它收的状态从头来了，本机换一代从 0 发
                    let prev = std::mem::replace(&mut lock(&self.link).peer_rx, Some(token));
                    if prev.is_some_and(|p| p != token) {
                        crate::log!("USB 线：对方的接收重来了，换一代重发");
                        self.close_all();
                    } else if prev.is_none() {
                        // 第一次知道：马上回显，对方不用等下一个心跳
                        self.push_high(self.hello());
                    }
                    // 对方已经认得本机现在的接收端：学它发的代
                    if echo == self.rx_token.load(Ordering::Relaxed) {
                        if rx.sync(era) {
                            crate::log!("USB 线：对方换了新的一代，关掉经线的连接");
                            self.close_conns(true);
                        }
                    } else {
                        rx.era = None;
                    }
                }
                if up {
                    crate::log!("USB 线：已连上对方");
                    self.wake_net();
                }
            }
            T_OPEN if key.mine => {} // 对方不会以本机的名义开连接
            T_OPEN => {
                if !self.ready() {
                    self.push_high(encode(Self::frame_type(T_CLOSE, key), key.id, &[]));
                    return;
                }
                // 重复的 OPEN（协议出岔子时）：不顶掉已有的连接
                if lock(&self.conns).contains_key(&key) {
                    return;
                }
                // 先登记（之后的 DATA 有地方排），由这条连接的写线程去连本机端口
                let c = Conn::new(f.payload.first() == Some(&1));
                lock(&self.conns).insert(key, c.clone());
                let me = self.clone();
                if !spawn("cable-lw", move || me.run_local_writer(key, c, ep, true)) {
                    self.close_conn(key, true);
                }
            }
            T_DATA => {
                let c = lock(&self.conns).get(&key).cloned();
                match c {
                    Some(c) => {
                        let max = if c.bulk { RX_MAX_BULK } else { RX_MAX };
                        let over = {
                            let mut q = lock(&c.rx);
                            if q.bytes + f.payload.len() > max {
                                true
                            } else {
                                q.bytes += f.payload.len();
                                q.q.push_back(f.payload);
                                false
                            }
                        };
                        if over {
                            crate::log!("USB 线：一条连接的本地这头收不过来，关掉它");
                            self.close_conn(key, true);
                        } else {
                            c.rx_cv.notify_all();
                        }
                    }
                    None => {
                        self.push_high(encode(Self::frame_type(T_CLOSE, key), key.id, &[]));
                    }
                }
            }
            T_CLOSE => self.close_conn(key, false),
            T_DGRAM => {
                if let Some(sink) = self.sink.get() {
                    sink(&f.payload);
                }
            }
            T_SLOW => {
                if lock(&self.tx).rel {
                    return;
                }
                if let Some(r) = lock(&self.pace).slow() {
                    crate::log!("USB 线：对方收不过来，文件数据降到 {:.0} MB/s", r / 1e6);
                }
            }
            T_REL => {
                match rx.accept(&f, Instant::now()) {
                    RelIn::Deliver(inner) if matches!(inner.t & 0x7F, T_OPEN | T_DATA | T_CLOSE) => self.on_frame(inner, ep, rx),
                    RelIn::Gap(Some(want)) => {
                        self.push_high(encode(T_NAK, (f.id & !SEQ_MASK) | want, &[]));
                    }
                    _ => {}
                }
            }
            T_ACK | T_NAK => {
                let (era, seq) = ((f.id >> 24) as u8, f.id & SEQ_MASK);
                let mut q = lock(&self.tx);
                if !q.rel || q.ep != ep || era != q.seq.era {
                    return;
                }
                let ok = if kind == T_NAK { q.seq.nak(seq) } else { q.seq.ack(seq).is_some() };
                drop(q);
                if !ok {
                    // 确认号对不上（不在没确认的范围里）：两头的序号乱了，只能换一代重来
                    crate::log!("USB 线：两头的序号对不上了，关掉经线的连接重来");
                    self.close_all();
                    self.wake_net();
                }
                self.tx_cv.notify_all();
            }
            _ => {}
        }
    }

    /// 每条连接一个：（对方开的先连本机端口，）再把收队列里的数据写进本地 TCP。写不进去只关这一条。
    fn run_local_writer(self: Arc<Self>, key: Key, c: Arc<Conn>, ep: u64, connect: bool) {
        if connect {
            let port = self.hub.cfg().port;
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            match TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
                Ok(s) => {
                    if let Ok(a) = s.local_addr() {
                        lock(&self.inbound).insert(a);
                    }
                    let _ = s.set_nodelay(true);
                    let _ = s.set_write_timeout(Some(LOCAL_WRITE_TIMEOUT));
                    let s = Arc::new(s);
                    let _ = c.stream.set(s.clone());
                    // 连上之前就被关了（对方 CLOSE / 线断了）
                    if !lock(&self.conns).contains_key(&key) {
                        let _ = s.shutdown(Shutdown::Both);
                        lock(&self.inbound).remove(&s.local_addr().unwrap_or(addr));
                        return;
                    }
                    let me = self.clone();
                    let bulk = c.bulk;
                    if !spawn("cable-pump", move || me.pump(key, s, ep, bulk)) {
                        self.close_conn(key, true);
                        return;
                    }
                }
                Err(e) => {
                    crate::log!("USB 线：连本机端口 {port} 失败：{e}");
                    self.close_conn(key, true);
                    return;
                }
            }
        }
        let Some(s) = c.stream.get().cloned() else { return };
        loop {
            let data = {
                let mut q = lock(&c.rx);
                loop {
                    if q.closed {
                        return;
                    }
                    if let Some(d) = q.q.pop_front() {
                        q.bytes -= d.len();
                        break d;
                    }
                    q = c.rx_cv.wait_timeout(q, Duration::from_millis(500)).unwrap_or_else(|e| e.into_inner()).0;
                }
            };
            if (&*s).write_all(&data).is_err() {
                self.close_conn(key, true);
                return;
            }
        }
    }

    /// 本地连接 → 线。
    fn pump(self: Arc<Self>, key: Key, s: Arc<TcpStream>, ep: u64, bulk: bool) {
        let mut buf = vec![0u8; PUMP_CHUNK];
        loop {
            let n = match (&*s).read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if !self.push_data(ep, key, bulk, encode(Self::frame_type(T_DATA, key), key.id, &buf[..n])) {
                break;
            }
        }
        self.close_conn(key, true);
    }

    /// 本机连进桥端口 = 要经线连对方（bulk = 文件连接用的那个端口）。
    fn run_bridge(self: Arc<Self>, l: TcpListener, bulk: bool) {
        for c in l.incoming() {
            let Ok(s) = c else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            // 只给本机用
            if !s.peer_addr().is_ok_and(|a| a.ip().is_loopback()) || !self.ready() {
                continue;
            }
            let ep = self.epoch();
            let key = Key { mine: true, id: self.next_id.fetch_add(1, Ordering::Relaxed) };
            // 先登记再发 OPEN：对方回的 DATA 到了就有地方放
            let _ = s.set_nodelay(true);
            let _ = s.set_write_timeout(Some(LOCAL_WRITE_TIMEOUT));
            let s = Arc::new(s);
            let conn = Conn::new(bulk);
            let _ = conn.stream.set(s.clone());
            lock(&self.conns).insert(key, conn.clone());
            self.push_high(encode(Self::frame_type(T_OPEN, key), key.id, if bulk { &[1] } else { &[] }));
            let me = self.clone();
            if !spawn("cable-lw", move || me.run_local_writer(key, conn, ep, false)) {
                self.close_conn(key, true);
                continue;
            }
            let me = self.clone();
            if !spawn("cable-pump", move || me.pump(key, s, ep, bulk)) {
                self.close_conn(key, true);
            }
        }
    }

    fn run_writer(self: Arc<Self>, p: Arc<port::Port>, ep: u64) {
        crate::sys::boost_thread(true);
        let mut out = Vec::with_capacity(WRITE_BATCH + BULK_BATCH + MAX_PAYLOAD + 64);
        // 文件数据的令牌桶：下一批最早什么时候能发（旧版对方；可靠传输靠窗口）
        let mut pace_at = Instant::now();
        let mut resent_logged = (0u64, Instant::now());
        loop {
            out.clear();
            let mut bulk_sent = false;
            {
                let mut q = lock(&self.tx);
                loop {
                    if q.ep != ep {
                        return;
                    }
                    let now = Instant::now();
                    if q.rel && q.seq.stuck(now) && lock(&self.link).alive {
                        drop(q);
                        crate::log!("USB 线：{} 秒没收到确认，关掉经线的连接重来", STUCK.as_secs());
                        self.close_all();
                        self.wake_net();
                        q = lock(&self.tx);
                        continue;
                    }
                    if q.rel {
                        let rto_at = q.seq.check_rto(now);
                        let can_low = q.low.front().is_some_and(|f| q.seq.room(f.len(), win_all()));
                        let can_bulk = q.bulk.front().is_some_and(|f| q.seq.room(f.len(), win_bulk()));
                        if !q.high.is_empty() || q.seq.pending() || can_low || can_bulk {
                            break;
                        }
                        // 等：新数据、确认（窗口腾出来）或者重发的时刻
                        let wait = rto_at.map_or(Duration::from_millis(500), |t| t.saturating_duration_since(now).max(Duration::from_millis(1)));
                        q = self.tx_cv.wait_timeout(q, wait).unwrap_or_else(|e| e.into_inner()).0;
                        continue;
                    }
                    if !q.high.is_empty() || !q.low.is_empty() {
                        break;
                    }
                    if !q.bulk.is_empty() {
                        if now >= pace_at {
                            break;
                        }
                        // 只有文件数据在等：等到令牌够（期间来了按键 / 鼠标照样马上发）
                        q = self.tx_cv.wait_timeout(q, pace_at - now).unwrap_or_else(|e| e.into_inner()).0;
                        continue;
                    }
                    q = self.tx_cv.wait_timeout(q, Duration::from_millis(500)).unwrap_or_else(|e| e.into_inner()).0;
                }
                if q.rel {
                    let q = &mut *q;
                    // 不编号的（HELLO、DGRAM、ACK/NAK…）直接发；OPEN/CLOSE 编号排进去
                    while let Some(f) = q.high.pop_front() {
                        if sequenced(&f) {
                            q.seq.wrap(&f);
                        } else if f[2] == T_HELLO {
                            // 锁的顺序 tx → link（别处没有反过来的）
                            let echo = lock(&self.link).peer_rx.unwrap_or(0);
                            out.extend_from_slice(&stamp_hello(&f, q.seq.era, self.rx_token.load(Ordering::Relaxed), echo));
                        } else {
                            out.extend_from_slice(&f);
                        }
                    }
                    let mut moved = 0;
                    while moved < WRITE_BATCH {
                        let Some(f) = q.low.front() else { break };
                        if !q.seq.room(f.len(), win_all()) {
                            break;
                        }
                        let f = q.low.pop_front().unwrap_or_default();
                        q.low_bytes -= f.len();
                        moved += f.len();
                        q.seq.wrap(&f);
                    }
                    // 文件数据：只有按键、鼠标、主会话、重发都没在排队时才排，一次至多 BULK_BATCH
                    if out.is_empty() && moved == 0 && !q.seq.pending() {
                        while moved < BULK_BATCH {
                            let Some(f) = q.bulk.front() else { break };
                            if !q.seq.room(f.len(), win_bulk()) {
                                break;
                            }
                            let f = q.bulk.pop_front().unwrap_or_default();
                            q.bulk_bytes -= f.len();
                            moved += f.len();
                            q.seq.wrap(&f);
                        }
                    }
                    q.seq.take(&mut out, WRITE_BATCH + BULK_BATCH);
                    if q.seq.resent > resent_logged.0 && resent_logged.1.elapsed() >= Duration::from_secs(1) {
                        crate::log!("USB 线：线上丢了数据，重发了 {} 次（累计 {}）", q.seq.resent - resent_logged.0, q.seq.resent);
                        resent_logged = (q.seq.resent, Instant::now());
                    }
                } else {
                    while let Some(f) = q.high.pop_front() {
                        if f[2] == T_HELLO {
                            let echo = lock(&self.link).peer_rx.unwrap_or(0);
                            out.extend_from_slice(&stamp_hello(&f, q.seq.era, self.rx_token.load(Ordering::Relaxed), echo));
                        } else {
                            out.extend_from_slice(&f);
                        }
                    }
                    while out.len() < WRITE_BATCH {
                        let Some(f) = q.low.pop_front() else { break };
                        q.low_bytes -= f.len();
                        out.extend_from_slice(&f);
                    }
                    // 文件数据：只有按键、鼠标、主会话都没在排队时才发，一次至多 BULK_BATCH
                    if out.is_empty() && Instant::now() >= pace_at {
                        while out.len() < BULK_BATCH {
                            let Some(f) = q.bulk.pop_front() else { break };
                            q.bulk_bytes -= f.len();
                            out.extend_from_slice(&f);
                        }
                        bulk_sent = !out.is_empty();
                    }
                }
            }
            self.tx_cv.notify_all();
            let rate = if bulk_sent { lock(&self.pace).now() } else { 0.0 };
            if bulk_sent && rate > 0.0 {
                // 闲了一阵后至多攒 BULK_SLACK 的额度（不一下子猛发一大串）
                let now = Instant::now();
                let floor = now.checked_sub(BULK_SLACK).unwrap_or(now);
                pace_at = pace_at.max(floor) + Duration::from_secs_f64(out.len() as f64 / rate);
            }
            let mut done = 0;
            while done < out.len() {
                match p.write(&out[done..]) {
                    Ok(n) => done += n,
                    Err(e) => {
                        self.port_lost(ep, &e.to_string());
                        return;
                    }
                }
                if done < out.len() {
                    // 写超时：对方没在收。对方不在线就别硬塞了（残留的半帧对方会按 CRC 丢掉）
                    if self.epoch() != ep {
                        return;
                    }
                    if !lock(&self.link).alive {
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(p: &mut Parser) -> Vec<RxFrame> {
        std::iter::from_fn(|| p.next()).collect()
    }

    #[test]
    fn roundtrip_and_split() {
        let a = encode(T_DATA | FLAG_SENDER_OPENED, 7, b"hello");
        let b = encode(T_DGRAM, 0, &[0xC5; 300]);
        let c = encode(T_CLOSE, 9, &[]);
        let wire: Vec<u8> = [a, b, c].concat();
        // 一次给完
        let mut p = Parser::default();
        p.push(&wire);
        let got = all(&mut p);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], RxFrame { t: T_DATA | FLAG_SENDER_OPENED, id: 7, payload: b"hello".to_vec() });
        assert_eq!(got[1].payload, vec![0xC5; 300]);
        assert_eq!(got[2].t, T_CLOSE);
        assert_eq!(p.junk, 0);
        // 一个字节一个字节地给
        let mut p = Parser::default();
        let mut got = Vec::new();
        for b in &wire {
            p.push(std::slice::from_ref(b));
            got.extend(all(&mut p));
        }
        assert_eq!(got.len(), 3);
        assert_eq!(p.junk, 0);
    }

    #[test]
    fn resync_after_garbage_and_corruption() {
        let good = encode(T_DGRAM, 0, b"move");
        let mut bad = encode(T_DATA, 1, b"broken!");
        bad[12] ^= 0xFF; // 改坏 payload
        let mut half = encode(T_DATA, 2, &[1; 100]);
        half.truncate(40); // 半截（对方重启前残留的）
        let wire: Vec<u8> = [vec![0x00, 0xC5, 0x11, 0x3A], bad, half, good.clone(), vec![0xC5]].concat();
        let mut p = Parser::default();
        p.push(&wire);
        let got = all(&mut p);
        assert_eq!(got, vec![RxFrame { t: T_DGRAM, id: 0, payload: b"move".to_vec() }]);
        assert!(p.junk > 0);
        // 结尾那个 C5 留着，下一帧照样能接上
        p.push(&good[1..]);
        assert_eq!(all(&mut p).len(), 1);
    }

    #[test]
    fn rejects_oversized_length() {
        let mut f = encode(T_DATA, 1, b"x");
        f[7] = 0xFF;
        f[8] = 0xFF; // 长度 65535 > 上限
        let good = encode(T_HELLO, 0, &[1, 2, 3, 4, 5, 6, 7, 8, 1]);
        let mut p = Parser::default();
        p.push(&[f, good].concat());
        let got = all(&mut p);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].t, T_HELLO);
    }

    #[test]
    fn pace_slows_once_per_burst_and_recovers() {
        let mut p = Pace { rate: 20e6, fixed: false, slowed: None, raised: Instant::now() };
        assert_eq!(p.slow(), Some(14e6));
        // 同一阵乱数据的重复请求不再降
        assert_eq!(p.slow(), None);
        assert_eq!(p.now(), 14e6);
        // 很久没出错：每秒加 1 MB/s
        p.slowed = Some(Instant::now() - Duration::from_secs(10));
        p.raised = Instant::now() - Duration::from_secs(2);
        assert_eq!(p.now(), 15e6);
        assert_eq!(p.now(), 15e6);
        // 不低于下限
        p.rate = BULK_RATE_MIN;
        p.slowed = None;
        assert_eq!(p.slow(), Some(BULK_RATE_MIN));
        // 定死的不变
        let mut f = Pace { rate: 5e6, fixed: true, slowed: None, raised: Instant::now() - Duration::from_secs(9) };
        assert_eq!(f.slow(), None);
        assert_eq!(f.now(), 5e6);
    }

    #[test]
    fn seq_order_wraps() {
        assert!(seq_before(1, 2));
        assert!(!seq_before(2, 1));
        assert!(!seq_before(5, 5));
        assert!(seq_before(SEQ_MASK, 0));
        assert!(seq_before(SEQ_MASK - 3, 2));
    }

    /// 丢帧、丢确认的线：重发之后对方按序收全，一个字节不差、不重复。
    #[test]
    fn reliable_over_lossy_line() {
        let mut tx = SeqTx::new(7);
        tx.base = SEQ_MASK - 50; // 顺带测序号绕回
        tx.next = tx.base;
        tx.send_at = tx.base;
        let mut rx = SeqRx { era: Some(7), expected: tx.base, ..Default::default() };
        let mut parser = Parser::default();
        let mut rng = 12345u64;
        let mut rand = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let total = 3000usize;
        let (mut queued, mut got) = (0usize, Vec::new());
        let mut t = Instant::now();
        for round in 0..200_000 {
            if got.len() == total {
                break;
            }
            // 发送方：窗口有地方就排新的（不同长度），再取一批发出
            while queued < total && tx.room(4109, WIN_BULK) {
                let len = 1 + (rand() % 4096) as usize;
                let mut body = vec![(queued % 251) as u8; len.max(4)];
                body[..4].copy_from_slice(&(queued as u32).to_le_bytes());
                tx.wrap(&encode(T_DATA, 3, &body));
                queued += 1;
            }
            let mut wire = Vec::new();
            tx.take(&mut wire, 24 * 1024);
            // 线：按帧随机丢（约 3%）
            parser.push(&wire);
            let mut replies = Vec::new();
            while let Some(f) = parser.next() {
                if rand() % 33 == 0 {
                    continue;
                }
                match rx.accept(&f, t) {
                    RelIn::Deliver(inner) => got.push(inner.payload),
                    RelIn::Gap(Some(want)) => replies.push((T_NAK, want)),
                    _ => {}
                }
            }
            if rx.ack_due {
                rx.ack_due = false;
                replies.push((T_ACK, rx.expected));
            }
            // 回来的确认也会丢（约 10%）
            for (k, e) in replies {
                if rand() % 10 == 0 {
                    continue;
                }
                if k == T_NAK {
                    assert!(tx.nak(e), "round {round}");
                } else {
                    assert!(tx.ack(e).is_some(), "round {round}");
                }
            }
            // 时间往前走；隔一阵没确认就试探
            t += Duration::from_millis(5);
            if round % 20 == 19 {
                tx.check_rto(Instant::now() + Duration::from_millis(5 * round as u64 + 1000));
            }
        }
        assert_eq!(got.len(), total, "没收全");
        for (i, p) in got.iter().enumerate() {
            assert_eq!(&p[..4], &(i as u32).to_le_bytes(), "第 {i} 帧乱了");
            assert!(p[4..].iter().all(|&b| b == (i % 251) as u8));
        }
        assert!(tx.resent > 0);
        // 全部确认之后窗口清空
        let _ = tx.ack(rx.expected);
        assert_eq!(tx.inflight, 0);
        assert!(tx.unacked.is_empty());
    }

    #[test]
    fn era_only_from_hello() {
        let mut rx = SeqRx::default();
        let now = Instant::now();
        let rel = |era: u8, seq: u32| RxFrame { t: T_REL, id: (era as u32) << 24 | seq, payload: vec![T_DATA, 1, 0, 0, 0, 9] };
        // HELLO 还没对上：什么都不收（不猜代、不猜起点）
        assert_eq!(rx.accept(&rel(10, 0), now), RelIn::Drop);
        assert_eq!(rx.accept(&rel(10, 77), now), RelIn::Drop);
        // HELLO 说第 10 代：从 0 收
        assert!(!rx.sync(10));
        assert!(matches!(rx.accept(&rel(10, 0), now), RelIn::Deliver(_)));
        assert!(matches!(rx.accept(&rel(10, 1), now), RelIn::Deliver(_)));
        // 跳号：要 2，40ms 内不重复要
        assert_eq!(rx.accept(&rel(10, 3), now), RelIn::Gap(Some(2)));
        assert_eq!(rx.accept(&rel(10, 4), now), RelIn::Gap(None));
        assert_eq!(rx.accept(&rel(10, 4), now + NAK_AGAIN), RelIn::Gap(Some(2)));
        // 重复：扔掉、再确认
        rx.ack_due = false;
        assert_eq!(rx.accept(&rel(10, 0), now), RelIn::Drop);
        assert!(rx.ack_due);
        // 别的代（HELLO 还没说）：扔掉，不管新旧
        assert_eq!(rx.accept(&rel(11, 0), now), RelIn::Drop);
        assert_eq!(rx.accept(&rel(9, 2), now), RelIn::Drop);
        // HELLO 说换代了：告诉上面（关连接），从 0 收；同一代再说一遍不算
        assert!(rx.sync(11));
        assert!(!rx.sync(11));
        assert!(matches!(rx.accept(&rel(11, 0), now), RelIn::Deliver(_)));
        assert_eq!(rx.accept(&rel(10, 2), now), RelIn::Drop);
    }

    #[test]
    fn rto_probes_one_frame() {
        let mut tx = SeqTx::new(1);
        for _ in 0..4 {
            tx.wrap(&encode(T_DATA, 1, &[7; 1000]));
        }
        let mut w = Vec::new();
        tx.take(&mut w, 1 << 20);
        assert!(!tx.pending());
        // 超时：只发最早那一帧
        let later = Instant::now() + RTO_MIN * 2;
        tx.check_rto(later);
        assert!(tx.pending());
        let mut w = Vec::new();
        tx.take(&mut w, 1 << 20);
        assert_eq!(w.len(), tx.unacked[0].len());
        // 试探发出去之后、确认来之前：不再发
        assert!(!tx.pending());
        // 对方其实全收到了（只是慢）：确认到底，没有要重发的
        assert_eq!(tx.ack(4), Some(true));
        assert!(!tx.pending() && tx.unacked.is_empty());
        // 再来：试探之后对方说缺 5（4 收到了）→ 从 5 接着发
        for _ in 0..3 {
            tx.wrap(&encode(T_DATA, 1, &[7; 1000]));
        }
        let mut w = Vec::new();
        tx.take(&mut w, 1 << 20);
        tx.check_rto(Instant::now() + RTO_MAX * 4);
        tx.take(&mut Vec::new(), 1 << 20);
        assert!(tx.nak(5));
        assert!(tx.pending());
        let mut w = Vec::new();
        tx.take(&mut w, 1 << 20);
        assert_eq!(w.len(), tx.unacked.iter().map(|f| f.len()).sum::<usize>());
        // 卡死判断
        assert!(!tx.stuck(Instant::now()));
        assert!(tx.stuck(Instant::now() + STUCK));
    }

    #[test]
    fn hello_stamped_with_era() {
        let mut p = 42u64.to_le_bytes().to_vec();
        p.extend_from_slice(&[LINK_VER, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        let f = stamp_hello(&encode(T_HELLO, 0, &p), 99, 0x0403_0201, 0x0807_0605);
        let mut parser = Parser::default();
        parser.push(&f);
        let got = parser.next().unwrap();
        assert_eq!(got.payload[9], 99);
        assert_eq!(&got.payload[10..], &[1, 2, 3, 4, 5, 6, 7, 8]);
        // 旧版的短 HELLO 原样
        let old = encode(T_HELLO, 0, &[1; 9]);
        assert_eq!(stamp_hello(&old, 5, 1, 2), old);
    }

    #[test]
    fn nak_for_discarded_frame_means_restart() {
        let mut tx = SeqTx::new(1);
        for _ in 0..5 {
            tx.wrap(&encode(T_DATA, 1, b"x"));
        }
        let mut w = Vec::new();
        tx.take(&mut w, 1 << 20);
        assert!(!tx.pending());
        assert_eq!(tx.ack(3), Some(true));
        // 重复的确认：没进展、不算错
        assert_eq!(tx.ack(3), Some(false));
        // 要 4：从 4 重发
        assert!(tx.nak(4));
        assert!(tx.pending());
        // 要 1：早就确认扔掉了；要还没发到的号：都对不上
        assert!(!tx.nak(1));
        assert!(!tx.nak(9));
        assert_eq!(tx.ack(9), None);
        // OPEN/CLOSE/DATA 编号，别的不编
        assert!(sequenced(&encode(T_CLOSE, 1, &[])));
        assert!(sequenced(&encode(T_OPEN | FLAG_SENDER_OPENED, 1, &[1])));
        assert!(!sequenced(&encode(T_DGRAM, 0, b"m")));
        assert!(!sequenced(&encode(T_ACK, 0, &[])));
    }

    #[test]
    fn crc_matches_reference() {
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
    }
}
