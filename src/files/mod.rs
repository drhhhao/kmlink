//! 复制粘贴文件（规格：设计\方案\复制粘贴文件-实现.md）。
//!
//! A 台复制文件：只把摘要（Msg::ClipFiles）发给对方，不传内容。B 台收到后经“文件连接”拉完整清单、校验，
//! 在剪贴板上放一个“虚拟文件”对象（FileGroupDescriptorW + FileContents）。B 上粘贴时，资源管理器逐个要文件流，
//! 流被读的时候才经文件连接向 A 要数据。插着线、总共 ≤ 50 MB 时，B 另外把文件先取到临时目录，
//! 取完再给剪贴板加上 CF_HDROP（微信 / QQ 只认真文件路径）。
//!
//! 模块：
//! - mod.rs：常量、清单（Manifest）、名字清洗、摘要、全局状态（会话、文件连接、拨号）。
//! - conn.rs：文件连接（KMLF 握手、票据、帧、读写线程）。
//! - scan.rs：A 端展开文件夹。serve.rs：A 端清单表、按请求读文件发出。
//! - fetch.rs：B 端拉清单、额度、请求、续传、Read 语义、粘贴进度。
//! - ole.rs：B 端 clip-ole（STA）线程、MTA 里的 IDataObject / IStream。prefetch.rs：预取到临时目录、清理。

pub mod conn;
pub mod fetch;
pub mod ole;
pub mod prefetch;
pub mod scan;
pub mod serve;

use crate::cable::Cable;
use crate::hub::Hub;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// 清单至多这么多项（含文件夹）。
pub const MAX_ITEMS: usize = 10_000;
/// 清单 JSON 解压后至多这么大。
pub const MAX_LIST_RAW: usize = 16 << 20;
/// 相对路径（UTF-16 单元，不含结尾 0）/ 单个组件的上限：FILEDESCRIPTORW.cFileName 是 [u16; 260]。
pub const MAX_PATH_UNITS: usize = 259;
pub const MAX_COMPONENT: usize = 255;
/// 断线后等这么久重连续传，超过就让正在等的 Read 失败。
pub const RESUME_WAIT: Duration = Duration::from_secs(30);
/// 连着但这么久毫无进展：Read 失败。
pub const STALL: Duration = Duration::from_secs(60);
/// 预取到临时目录（微信 / QQ 兜底）的总大小上限（用户定的 50 MB），且只在走线时预取。
pub const PREFETCH_MAX: u64 = 50 * 1000 * 1000;
/// 主会话断了这么久没有同一对方的新会话：关文件连接。
const ORPHAN_AFTER: Duration = Duration::from_secs(30);
/// 文件连接这么久没人用就关。
const IDLE_CLOSE: Duration = Duration::from_secs(300);

/// 只取描述符里这几个属性（只读、隐藏、存档、目录）。
pub const KEEP_ATTRS: u32 = 0x1 | 0x2 | 0x20 | 0x10;
pub const ATTR_DIR: u32 = 0x10;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    match std::thread::Builder::new().name(name.into()).spawn(f) {
        Ok(_) => true,
        Err(e) => {
            crate::log!("文件：创建线程 {name} 失败：{e}");
            false
        }
    }
}

// ---------------------------------------------------------------- 清单

/// 清单里的一项。p = 相对路径（'\' 分隔，第一层是选中的项）；s = 大小；m = LastWriteTime（FILETIME）；
/// a = 属性（只留 KEEP_ATTRS）；d = 是文件夹。顺序：文件夹在它里面的东西之前。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub p: String,
    pub s: u64,
    pub m: u64,
    pub a: u32,
    pub d: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub items: Vec<Item>,
    pub bytes: u64,
    pub count: u32,
}

impl Manifest {
    pub fn new(items: Vec<Item>) -> Manifest {
        let bytes = items.iter().map(|i| i.s).sum();
        let count = items.len() as u32;
        Manifest { items, bytes, count }
    }

    /// 第一层的项。
    pub fn tops(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|i| !i.p.contains('\\'))
    }

    /// 文件（不含文件夹）的个数。
    pub fn files(&self) -> usize {
        self.items.iter().filter(|i| !i.d).count()
    }

    /// 回声摘要：按相对路径（小写）排序后的 (路径, 大小, 修改时间)。B 上把粘出来的同一批文件再复制，摘要相同。
    pub fn digest(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut v: Vec<(String, u64, u64)> = self.items.iter().map(|i| (i.p.to_lowercase(), if i.d { 0 } else { i.s }, if i.d { 0 } else { i.m })).collect();
        v.sort();
        let mut h = std::hash::DefaultHasher::new();
        "kmlink files".hash(&mut h);
        v.hash(&mut h);
        h.finish()
    }

    /// 跨平台 SHA-256 截断摘要（兼容 macOS 端 v0.2.0/v0.2.1 的 FileManifest.digest()）。
    pub fn digest_sha256(&self) -> u64 {
        use sha2::{Digest as _, Sha256};
        let mut v: Vec<(String, u64, u64)> = self
            .items
            .iter()
            .map(|i| (i.p.to_lowercase(), if i.d { 0 } else { i.s }, if i.d { 0 } else { i.m }))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        let mut h = Sha256::new();
        h.update(b"kmlink files");
        for (p, s, m) in v {
            h.update(p.as_bytes());
            h.update(s.to_le_bytes());
            h.update(m.to_le_bytes());
        }
        let d = h.finalize();
        u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]])
    }

    pub fn summary(&self, mid: &[u8; 16]) -> Summary {
        let tops: Vec<&Item> = self.tops().collect();
        Summary {
            mid: hex(mid),
            count: self.count,
            bytes: self.bytes,
            tops: tops.len() as u32,
            dirs: tops.iter().filter(|i| i.d).count() as u32,
            top: if tops.len() == 1 { tops[0].p.chars().take(64).collect() } else { String::new() },
            digest: self.digest(),
        }
    }
}

/// 摘要（Msg::ClipFiles 的内容）。
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub mid: String,
    pub count: u32,
    pub bytes: u64,
    pub tops: u32,
    pub dirs: u32,
    pub top: String,
    pub digest: u64,
}

impl Summary {
    pub fn to_msg(&self) -> crate::proto::Msg {
        crate::proto::Msg::ClipFiles {
            mid: self.mid.clone(),
            count: self.count,
            bytes: self.bytes,
            tops: self.tops,
            dirs: self.dirs,
            top: self.top.clone(),
            digest: self.digest,
        }
    }

    /// 提示里“已复制”后面的话：一项写名字，全是文件写“N 个文件”，全是文件夹写“N 个文件夹”，混着写“N 项”。
    pub fn what(&self) -> String {
        if self.tops == 1 && !self.top.is_empty() {
            return self.top.clone();
        }
        if self.dirs == 0 {
            format!("{} 个文件", self.tops)
        } else if self.dirs == self.tops {
            format!("{} 个文件夹", self.tops)
        } else {
            format!("{} 项", self.tops)
        }
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn parse_mid(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

pub fn new_mid() -> [u8; 16] {
    let r = crate::crypto::random32();
    let mut m = [0u8; 16];
    m.copy_from_slice(&r[..16]);
    m
}

// ---------------------------------------------------------------- 名字清洗（纯函数）

fn bad_char(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\')
        || (c as u32) < 0x20
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

fn reserved(comp: &str) -> bool {
    let base = comp.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
    const FIXED: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    if FIXED.contains(&base.as_str()) {
        return true;
    }
    for p in ["COM", "LPT"] {
        if let Some(rest) = base.strip_prefix(p) {
            let mut it = rest.chars();
            if let (Some(c), None) = (it.next(), it.next()) {
                if c.is_ascii_digit() || matches!(c, '¹' | '²' | '³') {
                    return true;
                }
            }
        }
    }
    false
}

/// 一个路径组件是否合格。
pub fn component_ok(c: &str) -> Result<(), &'static str> {
    if c.is_empty() || c == "." || c == ".." {
        return Err("名字不支持");
    }
    if c.chars().any(bad_char) || c.ends_with('.') || c.ends_with(' ') || reserved(c) {
        return Err("名字不支持");
    }
    if c.encode_utf16().count() > MAX_COMPONENT {
        return Err("路径太长");
    }
    Ok(())
}

/// 整份清单是否合格（A 发出前、B 收到后各查一遍）。任何一项不合格 = 整份不要。
pub fn validate(m: &Manifest) -> Result<(), &'static str> {
    if m.items.is_empty() {
        return Err("没有文件");
    }
    if m.items.len() > MAX_ITEMS || m.count as usize != m.items.len() {
        return Err("文件太多");
    }
    let mut total: u64 = 0;
    let mut seen: std::collections::HashMap<String, bool> = std::collections::HashMap::with_capacity(m.items.len());
    for it in &m.items {
        if it.p.encode_utf16().count() > MAX_PATH_UNITS {
            return Err("路径太长");
        }
        let comps: Vec<&str> = it.p.split('\\').collect();
        for c in &comps {
            component_ok(c)?;
        }
        if it.d && it.s != 0 {
            return Err("清单不对");
        }
        total = total.checked_add(it.s).ok_or("清单不对")?;
        let key = it.p.to_lowercase();
        if comps.len() > 1 {
            let parent = key.rsplit_once('\\').map(|(p, _)| p).unwrap_or("");
            if seen.get(parent) != Some(&true) {
                return Err("清单不对");
            }
        }
        if seen.insert(key, it.d).is_some() {
            return Err("名字重复");
        }
    }
    if total != m.bytes {
        return Err("清单不对");
    }
    Ok(())
}

// ---------------------------------------------------------------- 描述符（FILEGROUPDESCRIPTORW）

const FD_ATTRIBUTES: u32 = 0x4;
const FD_WRITESTIME: u32 = 0x20;
const FD_FILESIZE: u32 = 0x40;
const FD_UNICODE: u32 = 0x8000_0000;
/// sizeof(FILEDESCRIPTORW)（packed(1)）。
pub const FD_SIZE: usize = 592;

/// FILEGROUPDESCRIPTORW 的字节：cItems(u32) + 每项一个 FILEDESCRIPTORW。按字节偏移写，不对 packed 字段取引用。
pub fn descriptor(m: &Manifest) -> Vec<u8> {
    let mut v = vec![0u8; 4 + FD_SIZE * m.items.len()];
    v[..4].copy_from_slice(&(m.items.len() as u32).to_le_bytes());
    for (k, it) in m.items.iter().enumerate() {
        let b = &mut v[4 + k * FD_SIZE..4 + (k + 1) * FD_SIZE];
        let flags = FD_ATTRIBUTES | FD_FILESIZE | FD_WRITESTIME | FD_UNICODE;
        b[0..4].copy_from_slice(&flags.to_le_bytes());
        // clsid 16 + sizel 8 + pointl 8 = 32 字节留 0
        let attrs = (it.a & KEEP_ATTRS) | if it.d { ATTR_DIR } else { 0 };
        b[36..40].copy_from_slice(&attrs.to_le_bytes());
        // ftCreationTime 40..48、ftLastAccessTime 48..56 留 0；ftLastWriteTime 56..64
        b[56..64].copy_from_slice(&it.m.to_le_bytes());
        b[64..68].copy_from_slice(&((it.s >> 32) as u32).to_le_bytes());
        b[68..72].copy_from_slice(&(it.s as u32).to_le_bytes());
        for (j, u) in it.p.encode_utf16().take(MAX_PATH_UNITS).enumerate() {
            b[72 + 2 * j..74 + 2 * j].copy_from_slice(&u.to_le_bytes());
        }
    }
    v
}

// ---------------------------------------------------------------- 全局

/// 主会话的情况（net 在会话建立时交来）。
#[derive(Clone, Debug)]
pub struct SessInfo {
    pub sid: u64,
    /// 对端持久化节点 ID（多机按 node_id 维护独立文件连接）。
    pub node_id: String,
    /// 本机是主会话的客户端：文件连接由本机拨。
    pub client: bool,
    /// 对方地址（客户端 = 拨的地址 = 对方 IP:端口；经线时是本机的桥）。
    pub peer: SocketAddr,
    pub cable: bool,
    pub peer_id: u64,
    pub ticket: [u8; 32],
}

struct Link {
    sess: Option<SessInfo>,
    /// 主会话断开的时间（还没有新会话）。
    sess_lost: Option<Instant>,
    /// 最近一个会话的对方 id（变了 = 对方重启）。
    peer_id: u64,
    conn: Option<Arc<conn::Conn>>,
    /// 当前文件连接建立的时间（收到对方 FileDial 时用于识别已半开的旧连接并强制重拨）。
    conn_at: Option<Instant>,
    /// 有人等着用文件连接（拉清单、读文件、预取）。
    want: bool,
    /// 上次请对方拨（本机是服务端时）。
    asked: Option<Instant>,
    /// 拨号失败次数（退避用）。
    fails: u32,
    /// 最近一次有人用文件连接。
    used: Instant,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            sess: None,
            sess_lost: None,
            peer_id: 0,
            conn: None,
            conn_at: None,
            want: false,
            asked: None,
            fails: 0,
            used: Instant::now(),
        }
    }
}

pub struct Files {
    pub hub: Arc<Hub>,
    pub cable: Option<Arc<Cable>>,
    /// 按对端 `node_id` 索引的文件连接表（锁序：只许 `fetch` → `links`）。
    links: Mutex<HashMap<String, Link>>,
    link_cv: Condvar,
    next_conn: AtomicU64,
    pub serve: serve::Table,
    pub fetch: fetch::Fetcher,
}

static FILES: OnceLock<Arc<Files>> = OnceLock::new();

pub fn get() -> Option<&'static Arc<Files>> {
    FILES.get()
}

/// 用户在灵动岛上点了取消：正在进行的粘贴停下（资源管理器按“用户取消”处理，删半截文件）。
pub fn cancel_paste() -> bool {
    get().is_some_and(|f| f.fetch.cancel_paste())
}

/// 启动（net::spawn 里调用一次）。
pub fn start(hub: Arc<Hub>, cable: Option<Arc<Cable>>) {
    let f = Arc::new(Files {
        hub,
        cable,
        links: Mutex::new(HashMap::new()),
        link_cv: Condvar::new(),
        next_conn: AtomicU64::new(1),
        serve: serve::Table::default(),
        fetch: fetch::Fetcher::default(),
    });
    if FILES.set(f.clone()).is_err() {
        return;
    }
    serve::start(f.clone());
    ole::start();
    prefetch::start();
    let me = f.clone();
    spawn("files-dial", move || me.run_dialer());
    let me = f.clone();
    spawn("files-tick", move || {
        loop {
            std::thread::sleep(Duration::from_millis(250));
            for (r, n) in me.fetch.tick() {
                me.hub.to_desktop(crate::hub::ToDesktop::FilesNote(r, n));
            }
        }
    });
}

/// 本机剪贴板有了新内容：之前发出的清单变旧（10 分钟没人要才作废），对方文件的预取作废。
pub fn local_changed() {
    if let Some(f) = get() {
        f.serve.retire();
    }
    prefetch::cancel();
}

/// 本机复制了文件：在工作线程里展开，结果经 ToDesktop::FilesScanned 回 desktop。
pub fn scan_async(g: u64, paths: Vec<std::path::PathBuf>) {
    let Some(f) = get() else { return };
    let hub = f.hub.clone();
    spawn("files-scan", move || {
        let r = scan::expand(&paths);
        hub.to_desktop(crate::hub::ToDesktop::FilesScanned { g, r });
    });
}

/// 对方复制了文件：在工作线程里向 `from_id` 拉完整清单，结果经 ToDesktop::FilesReady 回 desktop。
pub fn list_async(from_id: String, from_name: String, s: Summary, g: u64, ver: u64) {
    let Some(f) = get() else { return };
    let me = f.clone();
    spawn("files-list", move || {
        let r = me.fetch.get_list(&from_id, &s);
        if let Err(e) = &r {
            crate::log!("文件：拉对端 {from_id} 的清单失败：{e}");
        }
        me.hub.to_desktop(crate::hub::ToDesktop::FilesReady { from_id, from_name, g, ver, r });
    });
}

/// 主会话建立（net::install）。
pub fn session_up(s: SessInfo) {
    let Some(f) = get() else { return };
    let node_id = s.node_id.clone();
    let restarted = {
        let mut links = lock(&f.links);
        let l = links.entry(node_id.clone()).or_default();
        let restarted = l.peer_id != 0 && s.peer_id != 0 && l.peer_id != s.peer_id;
        l.peer_id = s.peer_id;
        l.sess = Some(s);
        l.sess_lost = None;
        l.asked = None;
        l.fails = 0;
        restarted
    };
    if restarted {
        crate::log!("文件：对端 {node_id} 重启了，作废它之前的清单");
        f.close_conn(&node_id, "对方重启");
        f.fetch.peer_restarted(&node_id);
        ole::peer_restarted(&node_id);
    }
    f.link_cv.notify_all();
}

/// 主会话结束（net::end_session）。文件连接先不关：换通道时主会话会很快重建。
pub fn session_down(node_id: &str, sid: u64) {
    let Some(f) = get() else { return };
    let mut links = lock(&f.links);
    if let Some(l) = links.get_mut(node_id) {
        if l.sess.as_ref().is_some_and(|s| s.sid == sid) {
            l.sess = None;
            l.sess_lost = Some(Instant::now());
        }
    }
    drop(links);
    f.link_cv.notify_all();
}

/// 对方请本机拨文件连接（Msg::FileDial）。
/// 对方发来 FileDial 说明对方侧已没有可用文件连接；若本机还挂着超过 1.5 秒的旧半开连接，直接关闭并触发重拨。
pub fn dial_asked(node_id: &str, sid: u64) {
    let Some(f) = get() else { return };
    let mut stale_conn: Option<Arc<conn::Conn>> = None;
    {
        let mut links = lock(&f.links);
        if let Some(l) = links.get_mut(node_id) {
            if l.sess.as_ref().is_some_and(|s| s.sid == sid && s.client) {
                if l.conn.is_some() && l.conn_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(1500)) {
                    stale_conn = l.conn.take();
                    l.conn_at = None;
                }
                l.want = true;
                l.used = Instant::now();
            }
        }
    }
    if let Some(c) = stale_conn {
        crate::log!("文件：收到对端 {node_id} 重拨请求，关闭疑似半开的旧文件连接");
        c.close();
        f.serve.conn_lost(c.id);
    }
    f.link_cv.notify_all();
}

/// listener 收到 KMLF：文件连接的服务端（在 Hello 里按 `(peer_id, ticket)` 匹配对应主会话）。
pub fn accept(stream: TcpStream, magic: [u8; 4]) {
    let Some(f) = get() else { return };
    let peer = stream.peer_addr().ok();
    let via_cable = peer.is_some_and(|p| f.cable.as_ref().is_some_and(|c| c.owns(p)));
    match conn::Conn::handshake_server(f.clone(), stream, magic, via_cable) {
        Ok(c) => f.install(c),
        Err(e) => crate::log!("文件：来自 {} 的文件连接没建成：{e}", peer.map(|p| p.to_string()).unwrap_or_default()),
    }
}

impl Files {
    pub fn conn_id(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }

    /// 服务端握手：在所有活跃主会话中按 `(peer_id, ticket)` 查出对应的 `SessInfo`（含 `node_id`）。
    pub fn find_sess_by_ticket(&self, peer_id: u64, ticket: &[u8; 32]) -> Option<SessInfo> {
        let links = lock(&self.links);
        links
            .values()
            .filter_map(|l| l.sess.as_ref())
            .find(|s| s.peer_id == peer_id && &s.ticket == ticket)
            .cloned()
    }

    /// 指定对端的文件连接（没有就 None，并请拨号线程去建）。
    pub fn conn(&self, node_id: &str) -> Option<Arc<conn::Conn>> {
        let mut links = lock(&self.links);
        let l = links.get_mut(node_id)?;
        l.used = Instant::now();
        if let Some(c) = l.conn.as_ref().filter(|c| c.alive()) {
            return Some(c.clone());
        }
        l.conn = None;
        if !l.want {
            l.want = true;
            drop(links);
            self.link_cv.notify_all();
        }
        None
    }

    /// 指定对端当前文件连接（只看，不请拨号线程去建）。
    pub fn current_conn(&self, node_id: &str) -> Option<Arc<conn::Conn>> {
        lock(&self.links).get(node_id).and_then(|l| l.conn.clone()).filter(|c| c.alive())
    }

    /// 指定对端的文件连接现在走线吗（没有文件连接时看主会话是否走线）。
    pub fn via_cable(&self, node_id: &str) -> bool {
        let links = lock(&self.links);
        let Some(l) = links.get(node_id) else { return false };
        match l.conn.as_ref().filter(|c| c.alive()) {
            Some(c) => c.cable,
            None => l.sess.as_ref().is_some_and(|s| s.cable) && self.cable.as_ref().is_some_and(|c| c.ready()),
        }
    }

    fn install(&self, c: Arc<conn::Conn>) {
        let node_id = c.node_id.clone();
        let mut old = None;
        // 换上新连接和作废旧连接的在途请求在 fetch 锁内一起做：新连接上发出的请求不会被误作废
        self.fetch.on_conn_change(
            &node_id,
            || {
                let mut links = lock(&self.links);
                let l = links.entry(node_id.clone()).or_default();
                l.want = false;
                l.fails = 0;
                l.used = Instant::now();
                l.conn_at = Some(Instant::now());
                l.asked = None;
                old = l.conn.replace(c.clone());
                true
            },
            true,
        );
        if let Some(o) = old {
            o.close();
            self.serve.conn_lost(o.id);
        }
        crate::log!("文件：对端 {node_id} 文件连接已建立（{}）", if c.cable { "经 USB 线" } else { "局域网" });
        self.link_cv.notify_all();
    }

    /// 文件连接断了（conn 的读写线程发现）。
    pub fn conn_lost(&self, node_id: &str, id: u64, why: &str) {
        let mut was = false;
        self.fetch.on_conn_change(
            node_id,
            || {
                let mut links = lock(&self.links);
                let Some(l) = links.get_mut(node_id) else { return false };
                match l.conn.as_ref() {
                    Some(c) if c.id == id => {
                        l.conn = None;
                        l.conn_at = None;
                        was = true;
                        true
                    }
                    Some(_) => false,
                    None => true,
                }
            },
            false,
        );
        self.serve.conn_lost(id);
        if was {
            crate::log!("文件：对端 {node_id} 文件连接断开（{why}）");
        }
        self.link_cv.notify_all();
    }

    fn close_conn(&self, node_id: &str, why: &str) {
        let mut c = None;
        self.fetch.on_conn_change(
            node_id,
            || {
                c = lock(&self.links).get_mut(node_id).and_then(|l| l.conn.take());
                c.is_some()
            },
            false,
        );
        if let Some(c) = c {
            crate::log!("文件：关闭对端 {node_id} 文件连接（{why}）");
            c.close();
            self.serve.conn_lost(c.id);
        }
    }

    fn close_all_conns(&self, why: &str) {
        let ids: Vec<String> = lock(&self.links).keys().cloned().collect();
        for id in ids {
            self.close_conn(&id, why);
        }
    }

    /// 拨号线程：遍历所有需要文件连接的对端，客户端直拨、服务端定向发 `Msg::FileDial`。
    fn run_dialer(self: Arc<Self>) {
        loop {
            // 先问忙不忙再拿 links 锁（保持 fetch → links 锁序）
            let busy = self.fetch.busy() || self.serve.busy(IDLE_CLOSE);
            let mut to_close: Vec<(String, &'static str)> = Vec::new();
            let mut need_list: Vec<(SessInfo, Duration)> = Vec::new();
            {
                let mut links = lock(&self.links);
                for (node_id, l) in links.iter_mut() {
                    let orphan = l.sess.is_none() && l.sess_lost.is_some_and(|t| t.elapsed() > ORPHAN_AFTER);
                    let idle = l.conn.is_some() && l.used.elapsed() > IDLE_CLOSE && !busy;
                    if orphan {
                        to_close.push((node_id.clone(), "主连接已断"));
                        continue;
                    }
                    if idle {
                        to_close.push((node_id.clone(), "闲置"));
                        continue;
                    }
                    if l.conn.as_ref().is_some_and(|c| !c.alive()) {
                        l.conn = None;
                    }
                    if l.want && l.conn.is_none() {
                        if let Some(s) = l.sess.clone() {
                            let backoff = Duration::from_millis((200u64 << l.fails.min(3)).min(1000));
                            need_list.push((s, backoff));
                        }
                    }
                }
                if to_close.is_empty() && need_list.is_empty() {
                    let _ = self.link_cv.wait_timeout(links, Duration::from_secs(1));
                    continue;
                }
            }
            for (node_id, why) in to_close {
                self.close_conn(&node_id, why);
            }
            let mut min_sleep: Option<Duration> = None;
            for (s, backoff) in need_list {
                if s.client {
                    // 仅当该对端的主会话本身走 USB 线时使用线缆大块通道，避免误连到另一台插线的机器
                    let addr = if s.cable {
                        self.cable.as_ref().and_then(|c| c.dial_bulk_addr()).map(|a| (a, true))
                    } else {
                        Some((s.peer, false))
                    };
                    let ok = match addr {
                        Some((a, cable)) => match conn::Conn::dial(self.clone(), a, &s, cable) {
                            Ok(c) => {
                                self.install(c);
                                true
                            }
                            Err(e) => {
                                crate::log!("文件：拨对端 {} 文件连接 {a} 失败：{e}", s.node_id);
                                false
                            }
                        },
                        None => false,
                    };
                    if !ok {
                        if let Some(l) = lock(&self.links).get_mut(&s.node_id) {
                            l.fails = l.fails.saturating_add(1);
                        }
                        min_sleep = Some(min_sleep.map_or(backoff, |m| m.min(backoff)));
                    }
                } else {
                    let ask = {
                        let mut links = lock(&self.links);
                        if let Some(l) = links.get_mut(&s.node_id) {
                            let due = l.asked.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
                            if due {
                                l.asked = Some(Instant::now());
                            }
                            due
                        } else {
                            false
                        }
                    };
                    if ask {
                        self.hub.send_to(&s.node_id, crate::proto::Msg::FileDial);
                    }
                    let d = Duration::from_millis(500);
                    min_sleep = Some(min_sleep.map_or(d, |m| m.min(d)));
                }
            }
            if let Some(d) = min_sleep {
                let links = lock(&self.links);
                let _ = self.link_cv.wait_timeout(links, d);
            }
        }
    }
}

/// 退出前（main）：唤醒所有等着的 Read、停预取、把剪贴板上的虚拟文件换成真文件或清掉。至多等 limit。
pub fn shutdown(limit: Duration) {
    let Some(f) = get() else { return };
    f.fetch.shutdown();
    prefetch::stop();
    ole::shutdown(limit);
    f.close_all_conns("退出");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(p: &str, s: u64, d: bool) -> Item {
        Item { p: p.into(), s, m: 0, a: 0, d }
    }

    #[test]
    fn components() {
        for bad in ["", ".", "..", "a:b", "a.", "a ", "CON", "con.txt", "NUL.txt", "CON .txt", "COM1", "COM¹", "LPT3.log", "CONIN$", "a\u{202E}b", "a\tb", "a?b"] {
            assert!(component_ok(bad).is_err(), "{bad:?} 应拒绝");
        }
        for good in ["a", "a.txt", "COM10", "CONSOLE", "报告.pdf", ".gitignore", "a b"] {
            assert!(component_ok(good).is_ok(), "{good:?} 应接受");
        }
        assert!(component_ok(&"x".repeat(255)).is_ok());
        assert_eq!(component_ok(&"x".repeat(256)), Err("路径太长"));
    }

    #[test]
    fn manifest_rules() {
        let ok = Manifest::new(vec![it("d", 0, true), it("d\\a.txt", 3, false), it("d\\e", 0, true), it("b.txt", 5, false)]);
        assert_eq!(validate(&ok), Ok(()));
        // 子项在父文件夹之前
        assert!(validate(&Manifest::new(vec![it("d\\a.txt", 3, false), it("d", 0, true)])).is_err());
        // 父是文件
        assert!(validate(&Manifest::new(vec![it("d", 1, false), it("d\\a", 1, false)])).is_err());
        // 大小写重名
        assert_eq!(validate(&Manifest::new(vec![it("A.txt", 1, false), it("a.TXT", 1, false)])), Err("名字重复"));
        // 穿越
        assert!(validate(&Manifest::new(vec![it("d", 0, true), it("d\\..\\..\\x", 1, false)])).is_err());
        assert!(validate(&Manifest::new(vec![it("a/../x", 1, false)])).is_err());
        // 总数对不上
        let mut m = ok.clone();
        m.bytes += 1;
        assert!(validate(&m).is_err());
        let mut m = ok.clone();
        m.count += 1;
        assert!(validate(&m).is_err());
        // 溢出
        assert!(validate(&Manifest { items: vec![it("a", u64::MAX, false), it("b", 2, false)], bytes: 1, count: 2 }).is_err());
        // 路径长度边界
        let mid_dir = format!("d\\{}", "y".repeat(200));
        let long = |n: usize| format!("{mid_dir}\\{}", "x".repeat(n - 203));
        assert_eq!(validate(&Manifest::new(vec![it("d", 0, true), it(&mid_dir, 0, true), it(&long(259), 1, false)])), Ok(()));
        assert_eq!(validate(&Manifest::new(vec![it("d", 0, true), it(&mid_dir, 0, true), it(&long(260), 1, false)])), Err("路径太长"));
        // 太多
        let many: Vec<Item> = (0..=MAX_ITEMS).map(|i| it(&format!("f{i}"), 0, false)).collect();
        assert_eq!(validate(&Manifest::new(many)), Err("文件太多"));
    }

    #[test]
    fn digest_ignores_order_and_case() {
        let a = Manifest::new(vec![it("A.txt", 1, false), it("b", 2, false)]);
        let b = Manifest::new(vec![it("b", 2, false), it("a.TXT", 1, false)]);
        assert_eq!(a.digest(), b.digest());
        assert_eq!(a.digest_sha256(), b.digest_sha256());
        let c = Manifest::new(vec![it("b", 2, false), it("a.txt", 9, false)]);
        assert_ne!(a.digest(), c.digest());
        assert_ne!(a.digest_sha256(), c.digest_sha256());
    }

    #[test]
    fn digest_cross_platform_vector() {
        fn siphash13(data: &[u8]) -> u64 {
            let mut v0: u64 = 0x736f6d6570736575;
            let mut v1: u64 = 0x646f72616e646f6d;
            let mut v2: u64 = 0x6c7967656e657261;
            let mut v3: u64 = 0x7465646279746573;
            let round = |v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64| {
                *v0 = v0.wrapping_add(*v1);
                *v1 = v1.rotate_left(13);
                *v1 ^= *v0;
                *v0 = v0.rotate_left(32);
                *v2 = v2.wrapping_add(*v3);
                *v3 = v3.rotate_left(16);
                *v3 ^= *v2;
                *v0 = v0.wrapping_add(*v3);
                *v3 = v3.rotate_left(21);
                *v3 ^= *v0;
                *v2 = v2.wrapping_add(*v1);
                *v1 = v1.rotate_left(17);
                *v1 ^= *v2;
                *v2 = v2.rotate_left(32);
            };
            let chunks = data.chunks_exact(8);
            let rem = chunks.remainder();
            for c in chunks {
                let m = u64::from_le_bytes(c.try_into().unwrap());
                v3 ^= m;
                round(&mut v0, &mut v1, &mut v2, &mut v3);
                v0 ^= m;
            }
            let mut b = ((data.len() as u64) & 0xff) << 56;
            for (i, &byte) in rem.iter().enumerate() {
                b |= (byte as u64) << (8 * i);
            }
            v3 ^= b;
            round(&mut v0, &mut v1, &mut v2, &mut v3);
            v0 ^= b;
            v2 ^= 0xff;
            round(&mut v0, &mut v1, &mut v2, &mut v3);
            round(&mut v0, &mut v1, &mut v2, &mut v3);
            round(&mut v0, &mut v1, &mut v2, &mut v3);
            v0 ^ v1 ^ v2 ^ v3
        }

        let m = Manifest::new(vec![
            Item { p: "a.txt".into(), s: 12, m: 123_456_789, a: 0, d: false },
            Item { p: "sub".into(), s: 0, m: 0, a: 0, d: true },
            Item { p: "sub\\b.bin".into(), s: 5, m: 987_654_321, a: 0, d: false },
        ]);
        // 按 Rust DefaultHasher::write_str / Vec::hash 的精确字节序列拼装，确保与 Swift 端完全一致
        let mut buf = Vec::new();
        buf.extend_from_slice(b"kmlink files");
        buf.push(0xff);
        buf.extend_from_slice(&(3u64).to_le_bytes());
        for (p, s, mt) in [("a.txt", 12u64, 123_456_789u64), ("sub", 0u64, 0u64), ("sub\\b.bin", 5u64, 987_654_321u64)] {
            buf.extend_from_slice(p.as_bytes());
            buf.push(0xff);
            buf.extend_from_slice(&s.to_le_bytes());
            buf.extend_from_slice(&mt.to_le_bytes());
        }
        let sip = siphash13(&buf);
        assert_eq!(m.digest(), sip);
        assert_eq!(m.digest(), 0x02ea_8388_e240_af9f);
        assert_eq!(m.digest_sha256(), 0x8aa3_0de9_5e0e_43fc);
    }

    #[test]
    fn descriptor_layout() {
        let m = Manifest::new(vec![Item { p: "文件夹".into(), s: 0, m: 0, a: 0, d: true }, Item { p: "文件夹\\a.txt".into(), s: 0x1_0000_0002, m: 0x0102_0304_0506_0708, a: 0x1 | 0x800, d: false }]);
        let d = descriptor(&m);
        assert_eq!(FD_SIZE, std::mem::size_of::<windows::Win32::UI::Shell::FILEDESCRIPTORW>());
        assert_eq!(d.len(), 4 + 2 * FD_SIZE);
        assert_eq!(u32::from_le_bytes(d[0..4].try_into().unwrap()), 2);
        let f = &d[4 + FD_SIZE..];
        assert_eq!(u32::from_le_bytes(f[36..40].try_into().unwrap()), 0x1); // 只留 KEEP_ATTRS
        assert_eq!(u64::from_le_bytes(f[56..64].try_into().unwrap()), 0x0102_0304_0506_0708);
        assert_eq!(u32::from_le_bytes(f[64..68].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(f[68..72].try_into().unwrap()), 2);
        let want: Vec<u16> = "文件夹\\a.txt".encode_utf16().chain([0]).collect();
        let name: Vec<u16> = (0..want.len()).map(|j| u16::from_le_bytes([f[72 + 2 * j], f[73 + 2 * j]])).collect();
        assert_eq!(name, want);
        let dir = &d[4..];
        assert_eq!(u32::from_le_bytes(dir[36..40].try_into().unwrap()), ATTR_DIR);
    }

    #[test]
    fn summary_words() {
        let mut s = Manifest::new(vec![it("a.txt", 1, false)]).summary(&[1; 16]);
        assert_eq!(s.what(), "a.txt");
        assert_eq!(parse_mid(&s.mid), Some([1; 16]));
        s.tops = 3;
        assert_eq!(s.what(), "3 个文件");
        s.dirs = 3;
        assert_eq!(s.what(), "3 个文件夹");
        s.dirs = 1;
        assert_eq!(s.what(), "3 项");
    }

    /// 真实 Windows 端到端实测（接触真实系统剪贴板、COM/OLE、加密 KMLF TCP、ProgramData 局域网预取与 CF_HDROP 粘贴）。
    /// 手动运行：`cargo test real_win32_receive_and_paste_e2e -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_win32_receive_and_paste_e2e() {
        use std::io::Read as _;
        use std::net::TcpListener;
        use windows::Win32::Foundation::{HGLOBAL, S_OK};
        use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream};
        use windows::Win32::System::Com::FORMATETC;
        use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
        use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
        use windows::Win32::System::Ole::{OleGetClipboard, OleInitialize, ReleaseStgMedium};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;

        // 0) 模仿 main.rs：任何线程调 OleInitialize 之前先初始化进程级 COM 安全与 files-mta
        ole::init();
        assert!(ole::usable(), "ole::usable() must be true (CoInitializeSecurity succeeded)");

        // 1) 创建真实 Win32 剪贴板测试窗口
        let hwnd = unsafe {
            OleInitialize(None).expect("OleInitialize");
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("kmlink-e2e-test"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .expect("CreateWindowExW")
        };

        // 本测试线程是 STA 且拥有 hwnd（可能是剪贴板主人），等待后台结果时必须泵消息，避免同步 SendMessage(WM_DESTROYCLIPBOARD) 死锁
        fn recv_pumping(
            rx: &crossbeam_channel::Receiver<crate::hub::ToDesktop>,
            timeout: Duration,
            mut pred: impl FnMut(crate::hub::ToDesktop) -> Option<crate::hub::ToDesktop>,
        ) -> Option<crate::hub::ToDesktop> {
            let deadline = Instant::now() + timeout;
            let mut msg = MSG::default();
            while Instant::now() < deadline {
                unsafe {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                while let Ok(ev) = rx.try_recv() {
                    if let Some(hit) = pred(ev) {
                        return Some(hit);
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            None
        }

        // 2) 实测真实 Win32 剪贴板写入与回读：短文本 / 90KB 大文本 / CF_DIBV5(BI_BITFIELDS) / CF_DIB
        let short_txt = "接收端实测：跨机复制粘贴正常 🚀";
        crate::clip::write_text(hwnd, short_txt).expect("write_text short");
        match crate::clip::read(hwnd, 1024 * 1024, true, 16 << 20, true).expect("read short") {
            crate::clip::Content::Text(s) => assert_eq!(s, short_txt),
            _ => panic!("expected short text"),
        }
        println!("[PASS] Win32 接收并粘贴短文本校验通过");

        let big_txt: String = "大段中文与ASCII混合实测-0123456789-".repeat(2500);
        let u16_bytes: Vec<u8> = big_txt.encode_utf16().chain([0]).flat_map(|u| u.to_le_bytes()).collect();
        let mut big_mem = crate::clip::Global::alloc(u16_bytes.len()).unwrap();
        big_mem.with(|b| b.copy_from_slice(&u16_bytes)).unwrap();
        crate::clip::write_owned(hwnd, crate::clip::CF_UNICODETEXT, &mut big_mem).expect("write_owned big text");
        match crate::clip::read(hwnd, 1024 * 1024, true, 16 << 20, true).expect("read big text") {
            crate::clip::Content::Text(s) => assert_eq!(s, big_txt),
            _ => panic!("expected big text"),
        }
        println!("[PASS] Win32 接收并粘贴大段文本（{} KB）校验通过", big_txt.len() / 1024);

        let w_px = 128i32;
        let h_px = 128i32;
        let mut dibv5 = vec![0u8; 124 + (w_px as usize) * (h_px as usize) * 4];
        dibv5[0..4].copy_from_slice(&124u32.to_le_bytes());
        dibv5[4..8].copy_from_slice(&w_px.to_le_bytes());
        dibv5[8..12].copy_from_slice(&(-h_px).to_le_bytes());
        dibv5[12..14].copy_from_slice(&1u16.to_le_bytes());
        dibv5[14..16].copy_from_slice(&32u16.to_le_bytes());
        dibv5[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        dibv5[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        dibv5[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        dibv5[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        dibv5[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        for (idx, chunk) in dibv5[124..].chunks_exact_mut(4).enumerate() {
            chunk[0] = (idx & 0xFF) as u8;
            chunk[1] = ((idx >> 4) & 0xFF) as u8;
            chunk[2] = 0xAA;
            chunk[3] = 0xFF;
        }
        let want_img_hash = crate::clip::hash_image(crate::clip::CF_DIBV5, &dibv5);
        let mut img_mem = crate::clip::Global::alloc(dibv5.len()).unwrap();
        img_mem.with(|b| b.copy_from_slice(&dibv5)).unwrap();
        crate::clip::write_owned(hwnd, crate::clip::CF_DIBV5, &mut img_mem).expect("write_owned dibv5");
        match crate::clip::read(hwnd, 1024 * 1024, true, 16 << 20, true).expect("read dibv5") {
            crate::clip::Content::Image { format, data } => {
                assert_eq!(format, crate::clip::CF_DIBV5);
                assert_eq!(crate::clip::hash_image(format, &data), want_img_hash);
            }
            _ => panic!("expected CF_DIBV5 image"),
        }
        println!("[PASS] Win32 接收并粘贴 CF_DIBV5 (BI_BITFIELDS 128x128) 图片校验通过");

        // 3) 构造真实源目录并启动真实加密 KMLF 服务端（模拟 macOS v0.2.1 用 SHA-256 摘要发文件）
        let src_root = std::env::temp_dir().join(format!("kmlink-e2e-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&src_root);
        std::fs::create_dir_all(src_root.join("sub")).unwrap();
        std::fs::create_dir_all(src_root.join("empty_dir")).unwrap();
        let src_txt = src_root.join("报告_测试.txt");
        let src_bin = src_root.join("sub").join("payload.bin");
        let txt_content = "跨平台 Mac->Win 文件传输端到端实测内容 2026!".as_bytes();
        let bin_content: Vec<u8> = (0..(300 * 1024)).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
        std::fs::write(&src_txt, txt_content).unwrap();
        std::fs::write(&src_bin, &bin_content).unwrap();

        let scan::Scanned { man, paths } = scan::expand(&[src_txt.clone(), src_root.join("sub"), src_root.join("empty_dir")]).expect("scan::expand");
        assert_eq!(man.items.len(), 4); // 报告_测试.txt, sub, sub\payload.bin, empty_dir
        let mid: [u8; 16] = [0x42; 16];
        let mut mac_v021_summary = man.summary(&mid);
        // 故意替换为 macOS v0.2.0/v0.2.1 的 SHA-256 摘要，验证新 Windows 端向后兼容
        mac_v021_summary.digest = man.digest_sha256();
        assert_ne!(mac_v021_summary.digest, man.digest());

        let mut cfg = crate::config::Config::default();
        cfg.key = crate::config::new_key_hex();
        let psk = cfg.key_bytes().unwrap();
        let ticket = [0x7Au8; 32];
        let peer_instance_id = crate::proto::instance_id().wrapping_add(12345).max(1);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let srv_addr = listener.local_addr().unwrap();
        let man_srv = man.clone();
        let paths_srv = paths.clone();
        let srv_handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept kmlf");
            let (mut tx, mut rx) = crate::net::file_handshake(&mut s, &psk, false, None).expect("kmlf server handshake");
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let first = crate::net::read_frame(&mut s, &mut rx, 256).expect("read hello");
            match conn::Frame::decode(&first) {
                Some(conn::Frame::Hello { ver, ticket: t, .. }) => {
                    assert_eq!(ver, conn::VER);
                    assert_eq!(t, ticket);
                }
                other => panic!("unexpected first frame: {other:?}"),
            }
            let reply = conn::Frame::Hello { ver: conn::VER, id: peer_instance_id, ticket }.encode();
            crate::net::write_frame(&mut s, &mut tx, &reply).expect("write hello");

            while let Ok(raw) = crate::net::read_frame(&mut s, &mut rx, 1024) {
                match conn::Frame::decode(&raw) {
                    Some(conn::Frame::Ping(t)) => {
                        let _ = crate::net::write_frame(&mut s, &mut tx, &conn::Frame::Pong(t).encode());
                    }
                    Some(conn::Frame::ListReq { rid, mid: req_mid }) => {
                        assert_eq!(req_mid, mid);
                        let json = serde_json::to_vec(&man_srv).unwrap();
                        let z = miniz_oxide::deflate::compress_to_vec(&json, 6);
                        let f = conn::Frame::List { rid, seq: 0, last: true, z: &z }.encode();
                        crate::net::write_frame(&mut s, &mut tx, &f).unwrap();
                    }
                    Some(conn::Frame::Req { rid, mid: req_mid, index, offset, len }) => {
                        assert_eq!(req_mid, mid);
                        let mut file = std::fs::File::open(&paths_srv[index as usize]).unwrap();
                        use std::io::Seek as _;
                        file.seek(std::io::SeekFrom::Start(offset)).unwrap();
                        let mut rem = len as usize;
                        let mut cur = offset;
                        while rem > 0 {
                            let take = rem.min(conn::BLOCK);
                            let mut buf = vec![0u8; take];
                            file.read_exact(&mut buf).unwrap();
                            let f = conn::Frame::Data { rid, offset: cur, bytes: &buf }.encode();
                            crate::net::write_frame(&mut s, &mut tx, &f).unwrap();
                            cur += take as u64;
                            rem -= take;
                        }
                    }
                    Some(conn::Frame::Cancel { .. }) => {}
                    _ => break,
                }
            }
        });

        // 4) 启动真实的 files + ole + prefetch（cable = None，纯局域网模式）
        let (hub_raw, hub_rx) = crate::hub::Hub::new(cfg);
        let hub = Arc::new(hub_raw);
        start(hub, None);
        session_up(SessInfo {
            sid: 1,
            node_id: "macos-peer-e2e".into(),
            peer_id: peer_instance_id,
            client: true,
            peer: srv_addr,
            cable: false,
            ticket,
        });

        // 4A) 验证跨端拉清单（接受 macOS SHA-256 摘要并归一为 Rust 摘要）
        let remote = get().unwrap().fetch.get_list("macos-peer-e2e", &mac_v021_summary).expect("get_list over KMLF");
        assert_eq!(remote.summary.digest, man.digest(), "normalized digest must match Rust DefaultHasher");
        println!("[PASS] KMLF 加密拉清单 + macOS v0.2.1 SHA-256 摘要兼容校验通过");

        // 4B) 验证 OLE 虚拟文件 IDataObject：QueryGetData(lindex=-1) + GetData + IStream::CopyTo
        assert!(ole::set(remote.clone(), 0, 1, 0), "ole::set queued");
        let written = match recv_pumping(&hub_rx.desktop, Duration::from_secs(5), |ev| {
            matches!(ev, crate::hub::ToDesktop::FilesWritten(_)).then_some(ev)
        })
        .expect("wait FilesWritten")
        {
            crate::hub::ToDesktop::FilesWritten(w) => w,
            _ => unreachable!(),
        };
        assert!(written.r.is_ok(), "OleSetClipboard must succeed: {:?}", written.r);

        let bin_idx = remote.man.items.iter().position(|it| it.p == "sub\\payload.bin").expect("bin idx");
        // 等系统剪贴板监听者（cbdhsvc/Explorer）释放短暂占用
        let wait_end = Instant::now() + Duration::from_millis(250);
        while Instant::now() < wait_end {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe {
            let dobj = {
                let mut got = None;
                for _ in 0..20 {
                    match OleGetClipboard() {
                        Ok(o) => {
                            got = Some(o);
                            break;
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(25)),
                    }
                }
                got.expect("OleGetClipboard")
            };
            let cf_contents = RegisterClipboardFormatW(w!("FileContents")) as u16;
            let probe = FORMATETC { cfFormat: cf_contents, ptd: std::ptr::null_mut(), dwAspect: 1, lindex: -1, tymed: 4 };
            assert_eq!(dobj.QueryGetData(&probe), S_OK, "QueryGetData(FileContents, lindex=-1) must return S_OK");
            let probe_i = FORMATETC { cfFormat: cf_contents, ptd: std::ptr::null_mut(), dwAspect: 1, lindex: bin_idx as i32, tymed: 4 };
            assert_eq!(dobj.QueryGetData(&probe_i), S_OK, "QueryGetData(FileContents, lindex=bin_idx) must return S_OK");

            let req = FORMATETC { cfFormat: cf_contents, ptd: std::ptr::null_mut(), dwAspect: 1, lindex: bin_idx as i32, tymed: 4 };
            let mut med = {
                let mut got = None;
                for _ in 0..20 {
                    match dobj.GetData(&req) {
                        Ok(m) => {
                            got = Some(m);
                            break;
                        }
                        Err(e) if e.code() == windows::Win32::Foundation::CLIPBRD_E_CANT_OPEN => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(e) => panic!("GetData(FileContents) failed: {e:?}"),
                    }
                }
                got.expect("GetData(FileContents) timed out")
            };
            assert_eq!(med.tymed, 4);
            let src_stm = (*med.u.pstm).as_ref().expect("IStream").clone();
            let dst_stm = CreateStreamOnHGlobal(HGLOBAL::default(), true).expect("CreateStreamOnHGlobal");
            let mut cb_read = 0u64;
            let mut cb_written = 0u64;
            src_stm
                .CopyTo(&dst_stm, bin_content.len() as u64, Some(&mut cb_read), Some(&mut cb_written))
                .expect("IStream::CopyTo must succeed");
            assert_eq!(cb_read as usize, bin_content.len());
            assert_eq!(cb_written as usize, bin_content.len());

            let hmem = GetHGlobalFromStream(&dst_stm).expect("GetHGlobalFromStream");
            let sz = GlobalSize(hmem);
            assert!(sz >= bin_content.len());
            let ptr = GlobalLock(hmem) as *const u8;
            let copied = std::slice::from_raw_parts(ptr, bin_content.len()).to_vec();
            let _ = GlobalUnlock(hmem);
            assert_eq!(copied, bin_content, "IStream::CopyTo bytes must match source payload.bin");
            ReleaseStgMedium(&mut med);
        }
        println!("[PASS] OLE 虚拟文件 QueryGetData(lindex=-1) 与 IStream::CopyTo (300 KB) 校验通过");

        // 4C) 验证纯局域网自动预取（≤ 50 MB）并切换为真正的系统级立即 CF_HDROP
        prefetch::begin(remote.clone());
        let upgraded_seq = match recv_pumping(&hub_rx.desktop, Duration::from_secs(10), |ev| {
            matches!(ev, crate::hub::ToDesktop::FilesSeq(_)).then_some(ev)
        })
        .expect("wait LAN prefetch FilesSeq")
        {
            crate::hub::ToDesktop::FilesSeq(seq) => seq,
            _ => unreachable!(),
        };
        assert_ne!(upgraded_seq, 0);

        let pasted_paths = {
            let mut got = None;
            for _ in 0..20 {
                match crate::clip::read(hwnd, 1024 * 1024, true, 16 << 20, true) {
                    Ok(crate::clip::Content::Files(ps)) => {
                        got = Some(ps);
                        break;
                    }
                    Err(crate::clip::Busy) => std::thread::sleep(Duration::from_millis(25)),
                    Ok(_) => panic!("expected upgraded CF_HDROP Content::Files"),
                }
            }
            got.expect("read upgraded CF_HDROP")
        };
        assert_eq!(pasted_paths.len(), 3, "expected 3 top-level pasted paths: {pasted_paths:?}");
        let stage_dir = pasted_paths[0].parent().expect("stage dir").to_path_buf();
        assert!(
            stage_dir.to_string_lossy().to_ascii_lowercase().contains("kmlink-files"),
            "unexpected prefetch root: {}",
            stage_dir.display()
        );
        assert_eq!(std::fs::read(stage_dir.join("报告_测试.txt")).unwrap(), txt_content);
        assert_eq!(std::fs::read(stage_dir.join("sub").join("payload.bin")).unwrap(), bin_content);
        assert!(stage_dir.join("empty_dir").is_dir());
        println!(
            "[PASS] 局域网预取完成并切换为真 CF_HDROP（目录：{}，3 项内容逐字节一致）",
            stage_dir.display()
        );

        // 清理：归还干净剪贴板、主动关闭 KMLF 通道并删临时源目录
        let _ = crate::clip::write_text(hwnd, "kmlink e2e done");
        ole::shutdown(Duration::from_secs(2));
        get().unwrap().close_conn("macos-peer-e2e", "测试结束");
        session_down("macos-peer-e2e", 1);
        let _ = std::fs::remove_dir_all(&src_root);
        let _ = std::fs::remove_dir_all(&stage_dir);
        let _ = srv_handle.join();
    }

    /// 真实 Windows 高压故障注入压测：
    ///   A. 剪贴板高频抢锁风暴下 40 次混合接收写入（文本/大文本/CF_DIBV5/CF_HDROP）
    ///   B. 20 MB 多文件局域网预取途中强制断开 KMLF TCP 两次，验证断点自动重连续传 + 逐字节一致
    ///   C. 10 次连续高频文件复制抢占取消，验证仅最后一次生效且无残余孤儿临时目录
    ///   D. KMLF 静默黑洞（半开假死）下 dial_asked (>1.5s) 强制重置重拨恢复
    ///   E. 并发 OLE IStream::CopyTo (8 MB) 与局域网 prefetch 协同，验证零死锁且双端逐字节一致
    /// 手动运行：`cargo test real_win32_stress_e2e -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_win32_stress_e2e() {
        use std::collections::HashMap;
        use std::io::{Read as _, Seek as _};
        use std::net::TcpListener;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
        use windows::Win32::Foundation::HGLOBAL;
        use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream};
        use windows::Win32::System::Com::FORMATETC;
        use windows::Win32::System::DataExchange::{CloseClipboard, OpenClipboard, RegisterClipboardFormatW};
        use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
        use windows::Win32::System::Ole::{OleGetClipboard, OleInitialize, ReleaseStgMedium};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;

        ole::init();
        assert!(ole::usable(), "ole::usable() must be true");

        let hwnd = unsafe {
            OleInitialize(None).expect("OleInitialize");
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("kmlink-stress-e2e"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .expect("CreateWindowExW")
        };

        fn pump_msgs() {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        fn recv_pumping(
            rx: &crossbeam_channel::Receiver<crate::hub::ToDesktop>,
            timeout: Duration,
            mut pred: impl FnMut(crate::hub::ToDesktop) -> Option<crate::hub::ToDesktop>,
        ) -> Option<crate::hub::ToDesktop> {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                pump_msgs();
                while let Ok(ev) = rx.try_recv() {
                    if let Some(hit) = pred(ev) {
                        return Some(hit);
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            None
        }

        fn retry_delay(n: u32) -> Duration {
            Duration::from_millis(match n {
                1 => 25,
                2 => 45,
                3 => 75,
                4 => 120,
                5 => 180,
                _ => 240,
            })
        }

        // === Scenario A: Hostile clipboard lock storm during 40 mixed receive writes ===
        {
            let stop = Arc::new(AtomicBool::new(false));
            let locks = Arc::new(AtomicU32::new(0));
            let s2 = stop.clone();
            let l2 = locks.clone();
            let hostile = std::thread::spawn(move || {
                while !s2.load(Ordering::Relaxed) {
                    if unsafe { OpenClipboard(None) }.is_ok() {
                        l2.fetch_add(1, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(18));
                        let _ = unsafe { CloseClipboard() };
                    }
                    std::thread::sleep(Duration::from_millis(12));
                }
            });

            let mut ok_writes = 0u32;
            let big_sample: String = "高并发抢锁写入大文本测试-0123456789-".repeat(2200);
            let big_u16: Vec<u8> = big_sample.encode_utf16().chain([0]).flat_map(|u| u.to_le_bytes()).collect();
            let mut dib = vec![0u8; 40 + 64 * 64 * 4];
            dib[0..4].copy_from_slice(&40u32.to_le_bytes());
            dib[4..8].copy_from_slice(&64i32.to_le_bytes());
            dib[8..12].copy_from_slice(&64i32.to_le_bytes());
            dib[12..14].copy_from_slice(&1u16.to_le_bytes());
            dib[14..16].copy_from_slice(&32u16.to_le_bytes());
            let dummy_drop = prefetch::dropfiles(&[PathBuf::from(r"C:\Windows\notepad.exe")]);

            for i in 0..40u32 {
                let mut wrote = false;
                for attempt in 1..=8u32 {
                    pump_msgs();
                    let res = match i % 4 {
                        0 => crate::clip::write_text(hwnd, &format!("stress-rx-short-{i}")),
                        1 => {
                            let mut mem = crate::clip::Global::alloc(big_u16.len()).unwrap();
                            mem.with(|b| b.copy_from_slice(&big_u16)).unwrap();
                            crate::clip::write_owned(hwnd, crate::clip::CF_UNICODETEXT, &mut mem)
                        }
                        2 => {
                            let mut mem = crate::clip::Global::alloc(dib.len()).unwrap();
                            mem.with(|b| b.copy_from_slice(&dib)).unwrap();
                            crate::clip::write_owned(hwnd, crate::clip::CF_DIB, &mut mem)
                        }
                        _ => crate::clip::write_hdrop(hwnd, &dummy_drop),
                    };
                    match res {
                        Ok(_) => {
                            wrote = true;
                            break;
                        }
                        Err(crate::clip::WriteError::Busy) => std::thread::sleep(retry_delay(attempt)),
                        Err(e) => panic!("unexpected write error on iter {i}: {e:?}"),
                    }
                }
                assert!(wrote, "write #{i} failed after 8 retries under contention");
                ok_writes += 1;
                std::thread::sleep(Duration::from_millis(6));
            }
            assert_eq!(ok_writes, 40);
            stop.store(true, Ordering::Relaxed);
            let _ = hostile.join();
            let final_txt = "stress-A-final-verified";
            crate::clip::write_text(hwnd, final_txt).expect("final A write");
            match crate::clip::read(hwnd, 1024 * 1024, true, 16 << 20, true).expect("final A read") {
                crate::clip::Content::Text(s) => assert_eq!(s, final_txt),
                _ => panic!("expected final A text"),
            }
            println!(
                "[PASS] Stress-A 剪贴板抢锁风暴下 {ok_writes}/40 次混合接收写入全部成功（抢锁 {} 次）",
                locks.load(Ordering::Relaxed)
            );
        }

        // === Shared encrypted KMLF fault-injection server for Scenarios B, C, D, E ===
        struct OfferData {
            man: Manifest,
            paths: Vec<PathBuf>,
        }
        let offers: Arc<Mutex<HashMap<[u8; 16], OfferData>>> = Arc::new(Mutex::new(HashMap::new()));
        let srv_stop = Arc::new(AtomicBool::new(false));
        let conn_count = Arc::new(AtomicU32::new(0));
        // Fault controls: drop_after_bytes (if >0, drop TCP once total data sent crosses threshold) & blackhole_next
        let drop_thresholds: Arc<Mutex<std::collections::VecDeque<u64>>> = Arc::new(Mutex::new(std::collections::VecDeque::new()));
        let total_sent = Arc::new(AtomicU64::new(0));
        let blackhole_next = Arc::new(AtomicBool::new(false));

        let mut cfg = crate::config::Config::default();
        cfg.key = crate::config::new_key_hex();
        let psk = cfg.key_bytes().unwrap();
        let ticket = [0x9Bu8; 32];
        let peer_instance_id = crate::proto::instance_id().wrapping_add(54321).max(1);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let srv_addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        let offers_s = offers.clone();
        let stop_s = srv_stop.clone();
        let conn_s = conn_count.clone();
        let drops_s = drop_thresholds.clone();
        let sent_s = total_sent.clone();
        let bh_s = blackhole_next.clone();
        let srv_thread = std::thread::spawn(move || {
            let mut workers = Vec::new();
            while !stop_s.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let offers_c = offers_s.clone();
                        let drops_c = drops_s.clone();
                        let sent_c = sent_s.clone();
                        let stop_c = stop_s.clone();
                        let is_bh = bh_s.swap(false, Ordering::SeqCst);
                        conn_s.fetch_add(1, Ordering::SeqCst);
                        workers.push(std::thread::spawn(move || {
                            let Ok((mut tx, mut rx)) = crate::net::file_handshake(&mut s, &psk, false, None) else {
                                return;
                            };
                            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                            let Ok(first) = crate::net::read_frame(&mut s, &mut rx, 256) else { return };
                            let Some(conn::Frame::Hello { ver: conn::VER, ticket: t, .. }) = conn::Frame::decode(&first) else {
                                return;
                            };
                            if t != ticket {
                                return;
                            }
                            let reply = conn::Frame::Hello { ver: conn::VER, id: peer_instance_id, ticket }.encode();
                            if crate::net::write_frame(&mut s, &mut tx, &reply).is_err() {
                                return;
                            }
                            if is_bh {
                                // 模拟静默半开黑洞：收完握手后保持 socket 打开但不回任何帧，直到客户端断开或测试结束
                                while !stop_c.load(Ordering::Relaxed) {
                                    let mut b = [0u8; 64];
                                    match s.read(&mut b) {
                                        Ok(0) => break,
                                        Ok(_) => continue,
                                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => continue,
                                        Err(_) => break,
                                    }
                                }
                                return;
                            }
                            while !stop_c.load(Ordering::Relaxed) {
                                let raw = match crate::net::read_frame(&mut s, &mut rx, 1024) {
                                    Ok(r) => r,
                                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => continue,
                                    Err(_) => break,
                                };
                                match conn::Frame::decode(&raw) {
                                    Some(conn::Frame::Ping(t)) => {
                                        if crate::net::write_frame(&mut s, &mut tx, &conn::Frame::Pong(t).encode()).is_err() {
                                            break;
                                        }
                                    }
                                    Some(conn::Frame::ListReq { rid, mid }) => {
                                        let json_opt = {
                                            let g = offers_c.lock().unwrap();
                                            g.get(&mid).map(|o| serde_json::to_vec(&o.man).unwrap())
                                        };
                                        let Some(json) = json_opt else {
                                            let _ = crate::net::write_frame(&mut s, &mut tx, &conn::Frame::Err { rid, code: conn::E_EXPIRED }.encode());
                                            continue;
                                        };
                                        let z = miniz_oxide::deflate::compress_to_vec(&json, 1);
                                        let mut off = 0usize;
                                        let mut seq = 0u16;
                                        while off < z.len() {
                                            let end = (off + conn::BLOCK).min(z.len());
                                            let f = conn::Frame::List { rid, seq, last: end >= z.len(), z: &z[off..end] }.encode();
                                            if crate::net::write_frame(&mut s, &mut tx, &f).is_err() {
                                                return;
                                            }
                                            off = end;
                                            seq = seq.wrapping_add(1);
                                        }
                                    }
                                    Some(conn::Frame::Req { rid, mid, index, offset, len }) => {
                                        let path_opt = {
                                            let g = offers_c.lock().unwrap();
                                            g.get(&mid).and_then(|o| o.paths.get(index as usize).cloned())
                                        };
                                        let Some(p) = path_opt else {
                                            let _ = crate::net::write_frame(&mut s, &mut tx, &conn::Frame::Err { rid, code: conn::E_EXPIRED }.encode());
                                            continue;
                                        };
                                        let Ok(mut file) = std::fs::File::open(&p) else {
                                            let _ = crate::net::write_frame(&mut s, &mut tx, &conn::Frame::Err { rid, code: conn::E_GONE }.encode());
                                            continue;
                                        };
                                        if file.seek(std::io::SeekFrom::Start(offset)).is_err() {
                                            let _ = crate::net::write_frame(&mut s, &mut tx, &conn::Frame::Err { rid, code: conn::E_BADREQ }.encode());
                                            continue;
                                        }
                                        let mut rem = len as usize;
                                        let mut cur = offset;
                                        while rem > 0 {
                                            let take = rem.min(conn::BLOCK);
                                            let mut buf = vec![0u8; take];
                                            if file.read_exact(&mut buf).is_err() {
                                                let _ = crate::net::write_frame(&mut s, &mut tx, &conn::Frame::Err { rid, code: conn::E_READ }.encode());
                                                break;
                                            }
                                            let f = conn::Frame::Data { rid, offset: cur, bytes: &buf }.encode();
                                            if crate::net::write_frame(&mut s, &mut tx, &f).is_err() {
                                                return;
                                            }
                                            cur += take as u64;
                                            rem -= take;
                                            let now_total = sent_c.fetch_add(take as u64, Ordering::SeqCst) + take as u64;
                                            let should_drop = {
                                                let mut dg = drops_c.lock().unwrap();
                                                if dg.front().is_some_and(|&th| now_total >= th) {
                                                    dg.pop_front();
                                                    true
                                                } else {
                                                    false
                                                }
                                            };
                                            if should_drop {
                                                // 模拟传输中途 TCP 突然重置断开！
                                                let _ = s.shutdown(std::net::Shutdown::Both);
                                                return;
                                            }
                                        }
                                    }
                                    Some(conn::Frame::Cancel { .. }) => {}
                                    _ => break,
                                }
                            }
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            for w in workers {
                let _ = w.join();
            }
        });

        let (hub_raw, hub_rx) = crate::hub::Hub::new(cfg);
        let hub = Arc::new(hub_raw);
        start(hub, None);
        session_up(SessInfo {
            sid: 1,
            node_id: "stress-peer".into(),
            peer_id: peer_instance_id,
            client: true,
            peer: srv_addr,
            cable: false,
            ticket,
        });

        let src_root = std::env::temp_dir().join(format!("kmlink-stress-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&src_root);
        std::fs::create_dir_all(&src_root).unwrap();
        let mut stage_dirs_to_clean: Vec<PathBuf> = Vec::new();

        // === Scenario B: 20 MB (10x2MB in 3 nested dirs) with TWO forced mid-transfer TCP drops ===
        {
            let b_root = src_root.join("bundle_20mb");
            for d in ["alpha", "beta", "gamma"] {
                std::fs::create_dir_all(b_root.join(d)).unwrap();
            }
            let mut expected_files: Vec<(String, Vec<u8>)> = Vec::new();
            for i in 0..10usize {
                let sub = match i % 3 {
                    0 => "alpha",
                    1 => "beta",
                    _ => "gamma",
                };
                let rel = format!("bundle_20mb\\{sub}\\chunk_{i:02}.bin");
                let data: Vec<u8> = (0usize..(2 * 1024 * 1024)).map(|k| ((k.wrapping_mul(13 + i) ^ (k >> 7)) & 0xFF) as u8).collect();
                std::fs::write(src_root.join(&rel), &data).unwrap();
                expected_files.push((rel, data));
            }
            let scan::Scanned { man, paths } = scan::expand(&[b_root]).expect("scan B");
            assert_eq!(man.bytes, 20 * 1024 * 1024);
            let mid_b = [0xB1u8; 16];
            let summary_b = man.summary(&mid_b);
            offers.lock().unwrap().insert(mid_b, OfferData { man, paths });

            // 注入两次中途断网故障：4 MB 处断一次，11 MB 处再断一次
            total_sent.store(0, Ordering::SeqCst);
            {
                let mut dg = drop_thresholds.lock().unwrap();
                dg.clear();
                dg.push_back(4 * 1024 * 1024);
                dg.push_back(11 * 1024 * 1024);
            }
            let conns_before = conn_count.load(Ordering::SeqCst);
            let t0 = Instant::now();
            let remote_b = get().unwrap().fetch.get_list("stress-peer", &summary_b).expect("get_list B");
            assert!(ole::set(remote_b.clone(), 0, 1, 0));
            let _ = recv_pumping(&hub_rx.desktop, Duration::from_secs(5), |ev| {
                matches!(ev, crate::hub::ToDesktop::FilesWritten(_)).then_some(ev)
            })
            .expect("FilesWritten B");

            prefetch::begin(remote_b);
            let _ = recv_pumping(&hub_rx.desktop, Duration::from_secs(25), |ev| {
                matches!(ev, crate::hub::ToDesktop::FilesSeq(_)).then_some(ev)
            })
            .expect("FilesSeq B after 2 mid-transfer drops");

            let conns_used = conn_count.load(Ordering::SeqCst) - conns_before;
            assert!(conns_used >= 3, "expected >=3 KMLF connections after 2 forced drops, got {conns_used}");
            assert!(drop_thresholds.lock().unwrap().is_empty(), "both drop faults must have fired");

            let pasted = match crate::clip::read(hwnd, 1024 * 1024, true, 16 << 20, true).expect("read CF_HDROP B") {
                crate::clip::Content::Files(ps) => ps,
                _ => panic!("expected CF_HDROP for B"),
            };
            assert_eq!(pasted.len(), 1);
            let stage_b = pasted[0].parent().unwrap().to_path_buf();
            stage_dirs_to_clean.push(stage_b.clone());
            for (rel, want) in &expected_files {
                let got = std::fs::read(stage_b.join(rel)).expect("read prefetched B file");
                assert_eq!(got.len(), want.len(), "size mismatch for {rel}");
                assert_eq!(got, *want, "byte mismatch for {rel}");
            }
            println!(
                "[PASS] Stress-B 20 MB(10文件3目录)局域网预取历经 2 次中途断网自动续传成功（重连 {} 次，耗时 {:.2}s，逐字节一致）",
                conns_used - 1,
                t0.elapsed().as_secs_f32()
            );
        }

        // === Scenario C: 10x rapid file-copy supersede / cancellation storm ===
        {
            let mut last_want = Vec::new();
            let mut last_name = String::new();
            for k in 0..10usize {
                let fname = format!("supersede_{k:02}.bin");
                let fpath = src_root.join(&fname);
                let data: Vec<u8> = (0usize..(2 * 1024 * 1024)).map(|i| ((i.wrapping_add(k * 97)) & 0xFF) as u8).collect();
                std::fs::write(&fpath, &data).unwrap();
                let scan::Scanned { man, paths } = scan::expand(&[fpath]).expect("scan C");
                let mut mid_c = [0xC0u8; 16];
                mid_c[15] = k as u8;
                let summary_c = man.summary(&mid_c);
                offers.lock().unwrap().insert(mid_c, OfferData { man, paths });
                let remote_c = get().unwrap().fetch.get_list("stress-peer", &summary_c).expect("get_list C");
                assert!(ole::set(remote_c.clone(), 0, (10 + k) as u64, 0));
                let _ = recv_pumping(&hub_rx.desktop, Duration::from_secs(5), |ev| {
                    matches!(ev, crate::hub::ToDesktop::FilesWritten(_)).then_some(ev)
                })
                .expect("FilesWritten C");
                prefetch::begin(remote_c);
                if k == 9 {
                    last_want = data;
                    last_name = fname;
                } else {
                    std::thread::sleep(Duration::from_millis(35));
                    // 排干旧通知，确保下面只等第 10 份的最终 FilesSeq
                    while hub_rx.desktop.try_recv().is_ok() {}
                }
            }

            // 等待第 10 份完成预取并切换真 CF_HDROP
            let mut matched_final = false;
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                let got_seq = recv_pumping(&hub_rx.desktop, Duration::from_secs(2), |ev| {
                    matches!(ev, crate::hub::ToDesktop::FilesSeq(_)).then_some(ev)
                });
                if got_seq.is_some() {
                    if let Ok(crate::clip::Content::Files(ps)) = crate::clip::read(hwnd, 1024 * 1024, true, 16 << 20, true) {
                        if ps.len() == 1 && ps[0].file_name().and_then(|n| n.to_str()) == Some(last_name.as_str()) {
                            let stage_c = ps[0].parent().unwrap().to_path_buf();
                            stage_dirs_to_clean.push(stage_c);
                            let got = std::fs::read(&ps[0]).unwrap();
                            assert_eq!(got, last_want, "final supersede file byte mismatch");
                            matched_final = true;
                            break;
                        }
                    }
                }
            }
            assert!(matched_final, "final 10th supersede offer never became CF_HDROP");
            println!("[PASS] Stress-C 10 次连续高频文件抢占取消，仅最终第 10 份 2 MB 文件生效且逐字节一致");
        }

        // === Scenario D: Stale half-open blackhole KMLF recovery via dial_asked (>1.5s) ===
        {
            get().unwrap().close_conn("stress-peer", "准备黑洞故障注入");
            std::thread::sleep(Duration::from_millis(80));
            // 让下一次连接进入静默黑洞（握手成功但不回任何帧）
            blackhole_next.store(true, Ordering::SeqCst);
            let fpath = src_root.join("blackhole_recover.txt");
            let want = b"recovered-after-half-open-blackhole-reset!".to_vec();
            std::fs::write(&fpath, &want).unwrap();
            let scan::Scanned { man, paths } = scan::expand(&[fpath]).expect("scan D");
            let mid_d = [0xD1u8; 16];
            let summary_d = man.summary(&mid_d);
            offers.lock().unwrap().insert(mid_d, OfferData { man, paths });

            // 触发拨号并等待黑洞连接建好
            let _ = get().unwrap().conn("stress-peer");
            let bh_deadline = Instant::now() + Duration::from_secs(3);
            while get().unwrap().current_conn("stress-peer").is_none() && Instant::now() < bh_deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let bh_conn_id = get().unwrap().current_conn("stress-peer").expect("blackhole conn established").id;

            // 等待 >1.5s 使其满足半开旧连接阈值，再调用 dial_asked 触发强制关闭并重拨
            std::thread::sleep(Duration::from_millis(1600));
            dial_asked("stress-peer", 1);

            let new_deadline = Instant::now() + Duration::from_secs(4);
            let mut new_id = bh_conn_id;
            while Instant::now() < new_deadline {
                if let Some(c) = get().unwrap().current_conn("stress-peer") {
                    if c.id != bh_conn_id {
                        new_id = c.id;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            assert_ne!(new_id, bh_conn_id, "dial_asked must replace stale half-open blackhole connection");
            let remote_d = get().unwrap().fetch.get_list("stress-peer", &summary_d).expect("get_list after blackhole recovery");
            assert_eq!(remote_d.man.bytes, want.len() as u64);
            println!(
                "[PASS] Stress-D KMLF 半开黑洞假死经 dial_asked 强制重置重拨（conn {bh_conn_id} -> {new_id}）并成功拉取清单"
            );
        }

        // === Scenario E: Concurrent OLE IStream::CopyTo (8 MB) + LAN prefetch (zero deadlock, both exact) ===
        {
            let fpath = src_root.join("concurrent_8mb.bin");
            let want: Vec<u8> = (0usize..(8 * 1024 * 1024)).map(|i| ((i.wrapping_mul(29) ^ (i >> 9)) & 0xFF) as u8).collect();
            std::fs::write(&fpath, &want).unwrap();
            let scan::Scanned { man, paths } = scan::expand(&[fpath]).expect("scan E");
            let mid_e = [0xE1u8; 16];
            let summary_e = man.summary(&mid_e);
            offers.lock().unwrap().insert(mid_e, OfferData { man, paths });

            while hub_rx.desktop.try_recv().is_ok() {}
            let remote_e = get().unwrap().fetch.get_list("stress-peer", &summary_e).expect("get_list E");
            assert!(ole::set(remote_e.clone(), 0, 99, 0));
            let _ = recv_pumping(&hub_rx.desktop, Duration::from_secs(5), |ev| {
                matches!(ev, crate::hub::ToDesktop::FilesWritten(_)).then_some(ev)
            })
            .expect("FilesWritten E");

            // 等系统监听者释放剪贴板，然后同时启动局域网预取 + 模拟资源管理器立刻读取 8 MB IStream::CopyTo
            let settle = Instant::now() + Duration::from_millis(250);
            while Instant::now() < settle {
                pump_msgs();
                std::thread::sleep(Duration::from_millis(10));
            }
            prefetch::begin(remote_e);

            let copied = unsafe {
                let dobj = {
                    let mut got = None;
                    for _ in 0..20 {
                        match OleGetClipboard() {
                            Ok(o) => {
                                got = Some(o);
                                break;
                            }
                            Err(_) => std::thread::sleep(Duration::from_millis(25)),
                        }
                    }
                    got.expect("OleGetClipboard E")
                };
                let cf_contents = RegisterClipboardFormatW(w!("FileContents")) as u16;
                let req = FORMATETC { cfFormat: cf_contents, ptd: std::ptr::null_mut(), dwAspect: 1, lindex: 0, tymed: 4 };
                let mut med = {
                    let mut got = None;
                    for _ in 0..20 {
                        match dobj.GetData(&req) {
                            Ok(m) => {
                                got = Some(m);
                                break;
                            }
                            Err(e) if e.code() == windows::Win32::Foundation::CLIPBRD_E_CANT_OPEN => {
                                std::thread::sleep(Duration::from_millis(25));
                            }
                            Err(e) => panic!("GetData E failed: {e:?}"),
                        }
                    }
                    got.expect("GetData E timeout")
                };
                let src_stm = (*med.u.pstm).as_ref().expect("IStream E").clone();
                let dst_stm = CreateStreamOnHGlobal(HGLOBAL::default(), true).expect("CreateStreamOnHGlobal E");
                let mut cb_read = 0u64;
                let mut cb_written = 0u64;
                src_stm
                    .CopyTo(&dst_stm, want.len() as u64, Some(&mut cb_read), Some(&mut cb_written))
                    .expect("CopyTo 8MB E");
                assert_eq!(cb_read as usize, want.len());
                assert_eq!(cb_written as usize, want.len());
                let hmem = GetHGlobalFromStream(&dst_stm).unwrap();
                assert!(GlobalSize(hmem) >= want.len());
                let ptr = GlobalLock(hmem) as *const u8;
                let out = std::slice::from_raw_parts(ptr, want.len()).to_vec();
                let _ = GlobalUnlock(hmem);
                ReleaseStgMedium(&mut med);
                out
            };
            assert_eq!(copied, want, "OLE IStream::CopyTo 8MB byte mismatch");

            // IStream 释放后，局域网预取应自动恢复并完成 CF_HDROP 升级
            let _ = recv_pumping(&hub_rx.desktop, Duration::from_secs(15), |ev| {
                matches!(ev, crate::hub::ToDesktop::FilesSeq(_)).then_some(ev)
            })
            .expect("FilesSeq E after concurrent OLE reader finished");
            let pasted_e = match crate::clip::read(hwnd, 1024 * 1024, true, 16 << 20, true).expect("read CF_HDROP E") {
                crate::clip::Content::Files(ps) => ps,
                _ => panic!("expected CF_HDROP E"),
            };
            assert_eq!(pasted_e.len(), 1);
            stage_dirs_to_clean.push(pasted_e[0].parent().unwrap().to_path_buf());
            assert_eq!(std::fs::read(&pasted_e[0]).unwrap(), want, "prefetched 8MB byte mismatch");
            println!("[PASS] Stress-E 8 MB 文件并发 OLE IStream::CopyTo 与局域网预取零死锁，双路逐字节一致");
        }

        // 清理全部临时资源
        let _ = crate::clip::write_text(hwnd, "kmlink stress e2e done");
        ole::shutdown(Duration::from_secs(2));
        srv_stop.store(true, Ordering::SeqCst);
        get().unwrap().close_conn("stress-peer", "压测结束");
        session_down("stress-peer", 1);
        let _ = srv_thread.join();
        let _ = std::fs::remove_dir_all(&src_root);
        for d in stage_dirs_to_clean {
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
