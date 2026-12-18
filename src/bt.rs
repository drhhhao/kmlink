//! 蓝牙 RFCOMM 兜底链路（Windows 原生 Winsock AF_BTH，无需配虚拟串口、无需管理员权限）。
//!
//! 定位：仅作“局域网断网兜底”——平时局域网正常时只被动监听 SDP 服务，绝不抢占局域网；
//! 一旦配置的电脑局域网连不上，dialer 自动扫描已配对的电脑（仅查本机配对表，不做蓝牙广播扫描），
//! 经 RFCOMM 建立加密会话（沿用同一套 X25519 + PSK + ChaCha20-Poly1305 握手）；
//! 局域网恢复后，net 层自动用局域网连接替换蓝牙连接，无缝切回高速链路。
//!
//! 环境变量：
//! - `KMLINK_BT=off`：关闭蓝牙兜底。
//! - `KMLINK_BT=D0:57:7E:D1:16:AD`（可逗号分隔多个）：额外指定对端蓝牙 MAC。

use crate::hub::Hub;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use windows::Win32::Networking::WinSock::{
    CSADDR_INFO, FD_SET, FIONBIO, INVALID_SOCKET, RNRSERVICE_DELETE, RNRSERVICE_REGISTER, SD_BOTH, SOCK_STREAM,
    SOCKADDR, SOCKET, SOCKET_ADDRESS, SOCKET_ERROR, SOL_SOCKET, SO_ERROR, TIMEVAL, WSADATA, WSAGetLastError,
    WSAQUERYSETW, WSASetServiceW, WSAStartup, accept, bind, closesocket, connect, getsockname, getsockopt,
    ioctlsocket, listen, recv, select, send, shutdown, socket,
};
use windows::core::{GUID, PWSTR, w};

const AF_BTH: u16 = 32;
const BTHPROTO_RFCOMM: i32 = 3;
const NS_BTH: u32 = 16;
const BT_PORT_ANY: u32 = 0xFFFF_FFFF;
const COD_MAJOR_COMPUTER: u32 = 0x01;
const LISTEN_RETRY: Duration = Duration::from_secs(15);
const LOCAL_DIAL_TIMEOUT: Duration = Duration::from_secs(2);
const RELAY_BUF: usize = 4096;

/// kmlink 蓝牙 RFCOMM 专用 SDP 服务 UUID：`{6b6d6c69-6e6b-4b4d-8c69-6e6b72666301}`。
const KMLINK_BT_UUID: GUID = GUID::from_values(
    0x6b6d_6c69,
    0x6e6b,
    0x4b4d,
    [0x8c, 0x69, 0x6e, 0x6b, 0x72, 0x66, 0x63, 0x01],
);

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct SockAddrBth {
    address_family: u16,
    bt_addr: u64,
    service_class_id: GUID,
    port: u32,
}

impl SockAddrBth {
    fn listen_any() -> Self {
        Self {
            address_family: AF_BTH,
            bt_addr: 0,
            service_class_id: GUID::zeroed(),
            port: BT_PORT_ANY,
        }
    }

    fn connect_uuid(bt_addr: u64) -> Self {
        Self {
            address_family: AF_BTH,
            bt_addr,
            service_class_id: KMLINK_BT_UUID,
            port: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemTimeRaw {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[repr(C)]
struct BluetoothDeviceSearchParams {
    dw_size: u32,
    f_return_authenticated: i32,
    f_return_remembered: i32,
    f_return_unknown: i32,
    f_return_connected: i32,
    f_issue_inquiry: i32,
    c_timeout_multiplier: u8,
    h_radio: *mut c_void,
}

#[repr(C)]
struct BluetoothDeviceInfo {
    dw_size: u32,
    address: u64,
    ul_class_of_device: u32,
    f_connected: i32,
    f_remembered: i32,
    f_authenticated: i32,
    st_last_seen: SystemTimeRaw,
    st_last_used: SystemTimeRaw,
    sz_name: [u16; 248],
}

type BtFindFirstFn =
    unsafe extern "system" fn(*const BluetoothDeviceSearchParams, *mut BluetoothDeviceInfo) -> *mut c_void;
type BtFindNextFn = unsafe extern "system" fn(*mut c_void, *mut BluetoothDeviceInfo) -> i32;
type BtFindCloseFn = unsafe extern "system" fn(*mut c_void) -> i32;

struct BthPropsApi {
    find_first: BtFindFirstFn,
    find_next: BtFindNextFn,
    find_close: BtFindCloseFn,
}

fn bth_props_api() -> Option<&'static BthPropsApi> {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::s;
    static API: OnceLock<Option<BthPropsApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("bthprops.cpl"))
            .or_else(|_| LoadLibraryW(w!("BluetoothAPIs.dll")))
            .ok()?;
        let first = GetProcAddress(lib, s!("BluetoothFindFirstDevice"))?;
        let next = GetProcAddress(lib, s!("BluetoothFindNextDevice"))?;
        let close = GetProcAddress(lib, s!("BluetoothFindDeviceClose"))?;
        Some(BthPropsApi {
            find_first: std::mem::transmute(first),
            find_next: std::mem::transmute(next),
            find_close: std::mem::transmute(close),
        })
    })
    .as_ref()
}

fn ensure_wsa() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| unsafe {
        let mut data = WSADATA::default();
        let _ = WSAStartup(0x0202, &mut data);
    });
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 已配对的蓝牙候选电脑。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerBt {
    pub addr: u64,
    pub name: String,
}

/// 格式化 48 位蓝牙地址为 `AA:BB:CC:DD:EE:FF`。
pub fn format_mac(addr: u64) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        (addr >> 40) & 0xFF,
        (addr >> 32) & 0xFF,
        (addr >> 24) & 0xFF,
        (addr >> 16) & 0xFF,
        (addr >> 8) & 0xFF,
        addr & 0xFF,
    )
}

/// 解析蓝牙 MAC（支持 `AA:BB:CC:DD:EE:FF`、`AA-BB-...` 或 12 位十六进制）。
pub fn parse_mac(s: &str) -> Option<u64> {
    let hex: String = s.chars().filter(|c| !matches!(c, ':' | '-' | ' ')).collect();
    if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u64::from_str_radix(&hex, 16).ok()?;
    (v != 0).then_some(v)
}

fn parse_forced_env(raw: &str) -> Option<Vec<u64>> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("off") || trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
        return None;
    }
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        if let Some(m) = parse_mac(part.trim())
            && !out.contains(&m)
        {
            out.push(m);
        }
    }
    Some(out)
}

fn is_computer_cod(cod: u32) -> bool {
    ((cod >> 8) & 0x1F) == COD_MAJOR_COMPUTER
}

/// 安全包装原始 Winsock `SOCKET`：双向共享，退出时只关闭一次。
struct BtSock(SOCKET);

// SAFETY: Winsock SOCKET 句柄在 Windows 上可跨线程并发 recv/send/shutdown。
unsafe impl Send for BtSock {}
unsafe impl Sync for BtSock {}

impl BtSock {
    fn shutdown_both(&self) {
        unsafe {
            let _ = shutdown(self.0, SD_BOTH);
        }
    }
}

impl Drop for BtSock {
    fn drop(&mut self) {
        if self.0 != INVALID_SOCKET {
            unsafe {
                let _ = closesocket(self.0);
            }
            self.0 = INVALID_SOCKET;
        }
    }
}

struct OwnedGuard {
    bt: Arc<Bt>,
    addr: SocketAddr,
}

impl Drop for OwnedGuard {
    fn drop(&mut self) {
        lock(&self.bt.owned).remove(&self.addr);
    }
}

/// SDP 服务注册守护：离开作用域自动注销。
struct SdpReg {
    sa: Box<SockAddrBth>,
    uuid: Box<GUID>,
    name: Vec<u16>,
    comment: Vec<u16>,
    cs: Box<CSADDR_INFO>,
    registered: bool,
}

impl SdpReg {
    fn register(sa: SockAddrBth) -> Self {
        let mut reg = Self {
            sa: Box::new(sa),
            uuid: Box::new(KMLINK_BT_UUID),
            name: crate::sys::wide("kmlink"),
            comment: crate::sys::wide("kmlink Bluetooth fallback"),
            cs: Box::new(CSADDR_INFO::default()),
            registered: false,
        };
        let addr_ref = SOCKET_ADDRESS {
            lpSockaddr: (&mut *reg.sa as *mut SockAddrBth).cast::<SOCKADDR>(),
            iSockaddrLength: std::mem::size_of::<SockAddrBth>() as i32,
        };
        reg.cs.LocalAddr = addr_ref;
        reg.cs.RemoteAddr = addr_ref;
        reg.cs.iSocketType = SOCK_STREAM.0;
        reg.cs.iProtocol = BTHPROTO_RFCOMM;
        let qs = reg.query_set();
        let r = unsafe { WSASetServiceW(&qs, RNRSERVICE_REGISTER, 0) };
        if r == 0 {
            reg.registered = true;
        } else {
            let err = unsafe { WSAGetLastError().0 };
            crate::log!("蓝牙兜底：注册 SDP 服务失败（WSA {err}）");
        }
        reg
    }

    fn query_set(&mut self) -> WSAQUERYSETW {
        WSAQUERYSETW {
            dwSize: std::mem::size_of::<WSAQUERYSETW>() as u32,
            lpszServiceInstanceName: PWSTR(self.name.as_mut_ptr()),
            lpServiceClassId: &mut *self.uuid,
            lpszComment: PWSTR(self.comment.as_mut_ptr()),
            dwNameSpace: NS_BTH,
            dwNumberOfCsAddrs: 1,
            lpcsaBuffer: &mut *self.cs,
            ..Default::default()
        }
    }
}

impl Drop for SdpReg {
    fn drop(&mut self) {
        if self.registered {
            let qs = self.query_set();
            unsafe {
                let _ = WSASetServiceW(&qs, RNRSERVICE_DELETE, 0);
            }
            self.registered = false;
        }
    }
}

pub struct Bt {
    hub: Arc<Hub>,
    forced: Vec<u64>,
    local_addr: AtomicU64,
    /// 本机 loopback 桥接地址 -> 对端蓝牙 MAC（入站与出站共用，`net::establish` 据此识别 `via_bt`）。
    owned: Mutex<HashMap<SocketAddr, u64>>,
    /// 已握手成功的对端蓝牙 MAC -> node_id（避免局域网已连上时重复拨蓝牙）。
    known_nodes: Mutex<HashMap<u64, String>>,
}

/// 启动蓝牙兜底监听（`KMLINK_BT=off` 时返回 None）。
pub fn start(hub: Arc<Hub>) -> Option<Arc<Bt>> {
    let forced = match std::env::var("KMLINK_BT") {
        Ok(v) if !v.trim().is_empty() => match parse_forced_env(&v) {
            None => {
                crate::log!("蓝牙兜底：已用 KMLINK_BT=off 关闭");
                return None;
            }
            Some(list) => list,
        },
        _ => Vec::new(),
    };
    let bt = Arc::new(Bt {
        hub,
        forced,
        local_addr: AtomicU64::new(0),
        owned: Mutex::new(HashMap::new()),
        known_nodes: Mutex::new(HashMap::new()),
    });
    let me = bt.clone();
    let _ = std::thread::Builder::new().name("bt-listen".into()).spawn(move || me.run_listen());
    Some(bt)
}

impl Bt {
    /// 判断一条入站/出站 loopback TCP 连接是否由蓝牙桥接。
    pub fn owns(&self, peer: SocketAddr) -> bool {
        lock(&self.owned).contains_key(&peer)
    }

    /// 取出该蓝牙桥接连接对应的对端蓝牙 MAC。
    pub fn peer_bt_addr(&self, peer: SocketAddr) -> Option<u64> {
        lock(&self.owned).get(&peer).copied()
    }

    /// 记住某蓝牙 MAC 对应的 `node_id`（握手成功后由 net 调用）。
    pub fn remember_node(&self, bt_addr: u64, node_id: &str) {
        if bt_addr != 0 && !node_id.is_empty() {
            lock(&self.known_nodes).insert(bt_addr, node_id.to_string());
        }
    }

    /// 枚举可作为兜底拨号目标的已配对电脑（瞬间读本机配对表，不做蓝牙射频扫描）。
    pub fn candidates(&self, connected_nodes: &HashSet<&str>) -> Vec<PeerBt> {
        let local_mac = self.local_addr.load(Ordering::Relaxed);
        let known = lock(&self.known_nodes).clone();
        let mut out: Vec<PeerBt> = Vec::new();
        let mut seen: HashSet<u64> = HashSet::new();

        let skip = |addr: u64| -> bool {
            addr == 0
                || (local_mac != 0 && addr == local_mac)
                || known.get(&addr).is_some_and(|nid| connected_nodes.contains(nid.as_str()))
        };

        for &addr in &self.forced {
            if !skip(addr) && seen.insert(addr) {
                out.push(PeerBt { addr, name: format_mac(addr) });
            }
        }

        if let Some(api) = bth_props_api() {
            let params = BluetoothDeviceSearchParams {
                dw_size: std::mem::size_of::<BluetoothDeviceSearchParams>() as u32,
                f_return_authenticated: 1,
                f_return_remembered: 1,
                f_return_unknown: 0,
                f_return_connected: 1,
                f_issue_inquiry: 0,
                c_timeout_multiplier: 0,
                h_radio: std::ptr::null_mut(),
            };
            let mut info = BluetoothDeviceInfo {
                dw_size: std::mem::size_of::<BluetoothDeviceInfo>() as u32,
                address: 0,
                ul_class_of_device: 0,
                f_connected: 0,
                f_remembered: 0,
                f_authenticated: 0,
                st_last_seen: SystemTimeRaw::default(),
                st_last_used: SystemTimeRaw::default(),
                sz_name: [0u16; 248],
            };
            let h = unsafe { (api.find_first)(&params, &mut info) };
            if !h.is_null() {
                loop {
                    let addr = info.address;
                    if info.f_authenticated != 0
                        && is_computer_cod(info.ul_class_of_device)
                        && !skip(addr)
                        && seen.insert(addr)
                    {
                        let end = info.sz_name.iter().position(|&c| c == 0).unwrap_or(info.sz_name.len());
                        let name = String::from_utf16_lossy(&info.sz_name[..end]).trim().to_string();
                        out.push(PeerBt {
                            addr,
                            name: if name.is_empty() { format_mac(addr) } else { name },
                        });
                    }
                    if unsafe { (api.find_next)(h, &mut info) } == 0 {
                        break;
                    }
                }
                unsafe {
                    let _ = (api.find_close)(h);
                }
            }
        }
        out
    }

    /// 主动经蓝牙 RFCOMM 连接指定已配对电脑，并桥接为本地 `TcpStream` 交给 `net::establish`。
    pub fn connect(self: &Arc<Self>, bt_addr: u64, timeout: Duration) -> io::Result<TcpStream> {
        ensure_wsa();
        let sock = connect_rfcomm(bt_addr, timeout)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let laddr = listener.local_addr()?;
        let client = TcpStream::connect_timeout(&laddr, LOCAL_DIAL_TIMEOUT)?;
        let (bridge, _) = listener.accept()?;
        let _ = client.set_nodelay(true);
        let _ = bridge.set_nodelay(true);
        let peer_for_net = client.peer_addr()?;
        lock(&self.owned).insert(peer_for_net, bt_addr);
        let guard = Arc::new(OwnedGuard { bt: self.clone(), addr: peer_for_net });
        spawn_relay(sock, bridge, guard);
        Ok(client)
    }

    fn run_listen(self: Arc<Self>) {
        ensure_wsa();
        let mut logged_err = false;
        loop {
            match open_rfcomm_listener() {
                Ok((lsock, local_sa)) => {
                    logged_err = false;
                    let local_mac = { local_sa.bt_addr };
                    let port = { local_sa.port };
                    if local_mac != 0 {
                        self.local_addr.store(local_mac, Ordering::Relaxed);
                    }
                    let _sdp = SdpReg::register(local_sa);
                    crate::log!(
                        "蓝牙兜底：已就绪（RFCOMM 通道 {port}，本机 {}），局域网断开时自动接管",
                        format_mac(local_mac)
                    );
                    loop {
                        let mut peer_sa = SockAddrBth::listen_any();
                        let mut peer_len = std::mem::size_of::<SockAddrBth>() as i32;
                        let accepted = match unsafe {
                            accept(
                                lsock.0,
                                Some((&mut peer_sa as *mut SockAddrBth).cast::<SOCKADDR>()),
                                Some(&mut peer_len),
                            )
                        } {
                            Ok(s) if s != INVALID_SOCKET => s,
                            _ => {
                                let err = unsafe { WSAGetLastError().0 };
                                crate::log!("蓝牙兜底：accept 异常（WSA {err}），稍后重建监听");
                                break;
                            }
                        };
                        let remote_mac = { peer_sa.bt_addr };
                        let bt_sock = Arc::new(BtSock(accepted));
                        let cfg_port = self.hub.cfg().port;
                        let target = SocketAddr::from((Ipv4Addr::LOCALHOST, cfg_port));
                        match TcpStream::connect_timeout(&target, LOCAL_DIAL_TIMEOUT) {
                            Ok(local_tcp) => {
                                let _ = local_tcp.set_nodelay(true);
                                if let Ok(local_ep) = local_tcp.local_addr() {
                                    lock(&self.owned).insert(local_ep, remote_mac);
                                    let guard = Arc::new(OwnedGuard { bt: self.clone(), addr: local_ep });
                                    spawn_relay(bt_sock, local_tcp, guard);
                                }
                            }
                            Err(e) => {
                                crate::log!("蓝牙兜底：转接本地端口 {cfg_port} 失败：{e}");
                            }
                        }
                    }
                }
                Err(e) => {
                    if !logged_err {
                        crate::log!("蓝牙兜底：监听暂不可用（{e}），每 15 秒重试");
                        logged_err = true;
                    }
                }
            }
            std::thread::sleep(LISTEN_RETRY);
        }
    }
}

fn open_rfcomm_listener() -> io::Result<(BtSock, SockAddrBth)> {
    let s = match unsafe { socket(AF_BTH as i32, SOCK_STREAM, BTHPROTO_RFCOMM) } {
        Ok(s) if s != INVALID_SOCKET => s,
        _ => {
            let err = unsafe { WSAGetLastError().0 };
            return Err(io::Error::from_raw_os_error(err));
        }
    };
    let sock = BtSock(s);
    let mut sa = SockAddrBth::listen_any();
    let len = std::mem::size_of::<SockAddrBth>() as i32;
    if unsafe { bind(sock.0, (&sa as *const SockAddrBth).cast::<SOCKADDR>(), len) } == SOCKET_ERROR {
        let err = unsafe { WSAGetLastError().0 };
        return Err(io::Error::from_raw_os_error(err));
    }
    let mut got_len = len;
    if unsafe { getsockname(sock.0, (&mut sa as *mut SockAddrBth).cast::<SOCKADDR>(), &mut got_len) } == SOCKET_ERROR {
        let err = unsafe { WSAGetLastError().0 };
        return Err(io::Error::from_raw_os_error(err));
    }
    if unsafe { listen(sock.0, 4) } == SOCKET_ERROR {
        let err = unsafe { WSAGetLastError().0 };
        return Err(io::Error::from_raw_os_error(err));
    }
    Ok((sock, sa))
}

fn connect_rfcomm(bt_addr: u64, timeout: Duration) -> io::Result<Arc<BtSock>> {
    let s = match unsafe { socket(AF_BTH as i32, SOCK_STREAM, BTHPROTO_RFCOMM) } {
        Ok(s) if s != INVALID_SOCKET => s,
        _ => {
            let err = unsafe { WSAGetLastError().0 };
            return Err(io::Error::from_raw_os_error(err));
        }
    };
    let sock = Arc::new(BtSock(s));
    let mut nonblock: u32 = 1;
    if unsafe { ioctlsocket(sock.0, FIONBIO, &mut nonblock) } == SOCKET_ERROR {
        let err = unsafe { WSAGetLastError().0 };
        return Err(io::Error::from_raw_os_error(err));
    }
    let sa = SockAddrBth::connect_uuid(bt_addr);
    let len = std::mem::size_of::<SockAddrBth>() as i32;
    let r = unsafe { connect(sock.0, (&sa as *const SockAddrBth).cast::<SOCKADDR>(), len) };
    if r == SOCKET_ERROR {
        let err = unsafe { WSAGetLastError().0 };
        // WSAEWOULDBLOCK = 10035, WSAEINPROGRESS = 10036
        if err != 10035 && err != 10036 {
            return Err(io::Error::from_raw_os_error(err));
        }
        let mut wfds = FD_SET { fd_count: 1, fd_array: [SOCKET(0); 64] };
        wfds.fd_array[0] = sock.0;
        let mut efds = FD_SET { fd_count: 1, fd_array: [SOCKET(0); 64] };
        efds.fd_array[0] = sock.0;
        let tv = TIMEVAL {
            tv_sec: timeout.as_secs() as i32,
            tv_usec: timeout.subsec_micros() as i32,
        };
        let sel = unsafe { select(0, None, Some(&mut wfds), Some(&mut efds), Some(&tv)) };
        if sel == 0 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "蓝牙 RFCOMM 连接超时"));
        }
        if sel == SOCKET_ERROR {
            let e = unsafe { WSAGetLastError().0 };
            return Err(io::Error::from_raw_os_error(e));
        }
        let mut so_err: i32 = 0;
        let mut opt_len = std::mem::size_of::<i32>() as i32;
        let gr = unsafe {
            getsockopt(
                sock.0,
                SOL_SOCKET,
                SO_ERROR,
                windows::core::PSTR(&mut so_err as *mut i32 as *mut u8),
                &mut opt_len,
            )
        };
        if gr == SOCKET_ERROR {
            let e = unsafe { WSAGetLastError().0 };
            return Err(io::Error::from_raw_os_error(e));
        }
        if so_err != 0 {
            return Err(io::Error::from_raw_os_error(so_err));
        }
        if wfds.fd_count == 0 {
            return Err(io::Error::new(io::ErrorKind::ConnectionRefused, "蓝牙对端拒绝连接"));
        }
    }
    let mut block: u32 = 0;
    if unsafe { ioctlsocket(sock.0, FIONBIO, &mut block) } == SOCKET_ERROR {
        let err = unsafe { WSAGetLastError().0 };
        return Err(io::Error::from_raw_os_error(err));
    }
    Ok(sock)
}

fn spawn_relay(bt_sock: Arc<BtSock>, tcp: TcpStream, guard: Arc<OwnedGuard>) {
    let Ok(mut tcp_rx) = tcp.try_clone() else {
        bt_sock.shutdown_both();
        let _ = tcp.shutdown(Shutdown::Both);
        return;
    };
    let mut tcp_tx = tcp;
    let bt_rx = bt_sock.clone();
    let guard_rx = guard.clone();
    let _ = std::thread::Builder::new().name("bt-rx".into()).spawn(move || {
        crate::sys::boost_thread(false);
        let _g = guard_rx;
        let mut buf = [0u8; RELAY_BUF];
        loop {
            let n = unsafe { recv(bt_rx.0, &mut buf, Default::default()) };
            if n <= 0 {
                break;
            }
            if tcp_tx.write_all(&buf[..n as usize]).is_err() {
                break;
            }
        }
        bt_rx.shutdown_both();
        let _ = tcp_tx.shutdown(Shutdown::Both);
    });
    let _ = std::thread::Builder::new().name("bt-tx".into()).spawn(move || {
        crate::sys::boost_thread(false);
        let _g = guard;
        let mut buf = [0u8; RELAY_BUF];
        loop {
            let n = match tcp_rx.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut off = 0;
            while off < n {
                let sent = unsafe { send(bt_sock.0, &buf[off..n], Default::default()) };
                if sent <= 0 {
                    bt_sock.shutdown_both();
                    let _ = tcp_rx.shutdown(Shutdown::Both);
                    return;
                }
                off += sent as usize;
            }
        }
        bt_sock.shutdown_both();
        let _ = tcp_rx.shutdown(Shutdown::Both);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win32_bt_struct_abi_sizes() {
        assert_eq!(std::mem::size_of::<SockAddrBth>(), 30);
        assert_eq!(std::mem::size_of::<BluetoothDeviceSearchParams>(), 40);
        assert_eq!(std::mem::size_of::<BluetoothDeviceInfo>(), 560);
    }

    #[test]
    fn mac_parse_and_format_roundtrip() {
        let mac = parse_mac("D0:57:7E:D1:16:AD").unwrap();
        assert_eq!(mac, 0xD057_7ED1_16AD);
        assert_eq!(format_mac(mac), "D0:57:7E:D1:16:AD");
        assert_eq!(parse_mac("d0-57-7e-d1-16-ad"), Some(mac));
        assert_eq!(parse_mac("d0577ed116ad"), Some(mac));
        assert_eq!(parse_mac("00:00:00:00:00:00"), None);
        assert_eq!(parse_mac("not-a-mac"), None);
    }

    #[test]
    fn forced_env_parsing() {
        assert_eq!(parse_forced_env("off"), None);
        assert_eq!(parse_forced_env("OFF"), None);
        assert_eq!(parse_forced_env("0"), None);
        assert_eq!(
            parse_forced_env("D0:57:7E:D1:16:AD, 58-02-05-F0-1A-F0, D0577ED116AD"),
            Some(vec![0xD057_7ED1_16AD, 0x5802_05F0_1AF0])
        );
    }

    #[test]
    fn computer_cod_filter() {
        assert!(is_computer_cod(0x2A410C)); // DESKTOP-5KP5N07
        assert!(!is_computer_cod(0x240404)); // 耳机
        assert!(!is_computer_cod(0x5A020C)); // 手机
    }
}
