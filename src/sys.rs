//! 少量公用的 Win32 小工具。

use crate::geom::{Desk, Rect};
use std::ffi::c_void;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, E_ACCESSDENIED, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INVALID_HANDLE,
    ERROR_SUCCESS, GetLastError, LPARAM, RECT, WIN32_ERROR,
};
use windows::Win32::Graphics::Gdi::{
    CDS_NORESET, CDS_TYPE, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
    DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, DMDO_90, DMDO_180, DMDO_270, DMDO_DEFAULT,
    ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    MONITORINFOEXW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SAM_FLAGS, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::core::{BOOL, PCWSTR, w};

/// 主程序的单实例互斥量（main.rs 建，设置窗口拿来判断主程序在不在）。
pub const DAEMON_MUTEX: PCWSTR = w!("Local\\kmlink-daemon");
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("kmlink");

/// 必须在创建任何窗口之前调用：之后所有坐标都是物理像素。
pub fn dpi_aware() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// 本机所有显示器（物理像素，虚拟桌面坐标），按 (左, 上) 排序。
#[cfg(test)]
pub fn monitors() -> Desk {
    monitors_dpi().0
}

/// 单块显示器的完整系统快照（矩形 + 有效 DPI + 旋转角 0/90/180/270 + Win32 设备名）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayInfo {
    pub rect: Rect,
    pub dpi: u32,
    pub orientation: u16,
    pub primary: bool,
    pub device: String,
}

/// 一次待确认的系统屏幕旋转记录（支持 15 秒超时自动还原或立即持久化）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedOrientation {
    pub device: String,
    pub prev_orientation: u16,
    pub new_orientation: u16,
    pub prev_width: u32,
    pub prev_height: u32,
    pub prev_key: String,
}

/// Win32 `dmDisplayOrientation` (DMDO_*) ↔ 标准角度（0/90/180/270）。
pub fn dmdo_to_deg(dmdo: u32) -> u16 {
    if dmdo == DMDO_90.0 {
        90
    } else if dmdo == DMDO_180.0 {
        180
    } else if dmdo == DMDO_270.0 {
        270
    } else {
        0
    }
}

pub fn deg_to_dmdo(deg: u16) -> windows::Win32::Graphics::Gdi::DEVMODE_DISPLAY_ORIENTATION {
    match deg {
        90 => DMDO_90,
        180 => DMDO_180,
        270 => DMDO_270,
        _ => DMDO_DEFAULT,
    }
}

/// 旋转角度是否跨横竖轴（0/180 与 90/270 互转时需要交换分辨率宽高）。
pub fn orientation_swaps_axes(from_deg: u16, to_deg: u16) -> bool {
    let from_portrait = matches!(from_deg, 90 | 270);
    let to_portrait = matches!(to_deg, 90 | 270);
    from_portrait != to_portrait
}

fn query_device_orientation(device_w: &[u16]) -> u16 {
    unsafe {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if EnumDisplaySettingsW(PCWSTR(device_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            dmdo_to_deg(dm.Anonymous1.Anonymous2.dmDisplayOrientation.0)
        } else {
            0
        }
    }
}

/// 枚举本机全部显示器的完整系统信息（矩形、有效 DPI、朝向角度、主屏标志、设备名），按 `(l, t)` 排序。
pub fn displays_full() -> Vec<DisplayInfo> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(data.0 as *mut Vec<DisplayInfo>);
            let mut mi = MONITORINFOEXW {
                monitorInfo: MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            if GetMonitorInfoW(h, &mut mi.monitorInfo as *mut MONITORINFO).as_bool() {
                let r = mi.monitorInfo.rcMonitor;
                let (mut dx, mut dy) = (0u32, 0u32);
                let dpi = match GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) {
                    Ok(()) if dx > 0 => dx,
                    _ => 96,
                };
                let nul = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
                let device = String::from_utf16_lossy(&mi.szDevice[..nul]);
                let orientation = query_device_orientation(&mi.szDevice);
                v.push(DisplayInfo {
                    rect: Rect::new(r.left, r.top, r.right, r.bottom),
                    dpi,
                    orientation,
                    primary: mi.monitorInfo.dwFlags & 1 != 0,
                    device,
                });
            }
        }
        BOOL(1)
    }
    let mut v: Vec<DisplayInfo> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|d| (d.rect.l, d.rect.t));
    v
}

/// 按本机已屏蔽集合将本机显示器拆分为：
/// `(活跃桌面, 活跃 DPI, 活跃朝向, 已屏蔽矩形, 已屏蔽 DPI, 已屏蔽朝向)`。
pub fn active_monitors_full(
    hidden_keys: &std::collections::BTreeSet<String>,
) -> (Desk, Vec<u32>, Vec<u16>, Vec<Rect>, Vec<u32>, Vec<u16>) {
    let all = displays_full();
    let rects: Vec<Rect> = all.iter().map(|d| d.rect).collect();
    let dpis: Vec<u32> = all.iter().map(|d| d.dpi).collect();
    let orients: Vec<u16> = all.iter().map(|d| d.orientation).collect();
    crate::config::split_monitors_full(&rects, &dpis, &orients, hidden_keys)
}

/// 按本机已屏蔽集合过滤后的本机活跃显示器（保证至少保留 1 块活跃屏）。
pub fn active_monitors(hidden_keys: &std::collections::BTreeSet<String>) -> Desk {
    active_monitors_dpi(hidden_keys).0
}

/// 按本机已屏蔽集合将本机显示器拆分为 `(活跃桌面, 活跃 DPI, 已屏蔽矩形, 已屏蔽 DPI)`。
pub fn active_monitors_dpi(
    hidden_keys: &std::collections::BTreeSet<String>,
) -> (Desk, Vec<u32>, Vec<Rect>, Vec<u32>) {
    let (d, dpis, _, hm, hd, _) = active_monitors_full(hidden_keys);
    (d, dpis, hm, hd)
}

/// 本机显示器 + 每块的有效 DPI（96 = 100%，和 monitors 一一对应，顺序同 `monitors()`）。取不到 DPI 的按 96。
pub fn monitors_dpi() -> (Desk, Vec<u32>) {
    let all = displays_full();
    let rects: Vec<Rect> = all.iter().map(|d| d.rect).collect();
    let dpis: Vec<u32> = all.iter().map(|d| d.dpi).collect();
    (Desk::new(rects), dpis)
}

/// 将指定几何键 `"l,t,r,b"` 的本机 Windows 显示器旋转至 `target_deg`（0/90/180/270）。
/// `persist = false` 时仅做动态生效（供 15 秒安全确认，崩退/重启不锁死倒置）；确认后调 `persist_monitor_orientation`。
pub fn set_monitor_orientation(key: &str, target_deg: u16, persist: bool) -> Result<AppliedOrientation, String> {
    let target_deg = crate::proto::sanitize_orientation(target_deg);
    let displays = displays_full();
    let target = displays
        .iter()
        .find(|d| crate::config::monitor_key(d.rect) == key)
        .ok_or_else(|| "未找到对应的本机显示器".to_string())?;
    let device_w = wide(&target.device);
    unsafe {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !EnumDisplaySettingsW(PCWSTR(device_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            return Err("无法读取显示器当前设置".into());
        }
        let prev_deg = dmdo_to_deg(dm.Anonymous1.Anonymous2.dmDisplayOrientation.0);
        let prev_w = dm.dmPelsWidth;
        let prev_h = dm.dmPelsHeight;
        if prev_deg == target_deg {
            return Ok(AppliedOrientation {
                device: target.device.clone(),
                prev_orientation: prev_deg,
                new_orientation: target_deg,
                prev_width: prev_w,
                prev_height: prev_h,
                prev_key: key.to_string(),
            });
        }
        if orientation_swaps_axes(prev_deg, target_deg) {
            std::mem::swap(&mut dm.dmPelsWidth, &mut dm.dmPelsHeight);
        }
        dm.Anonymous1.Anonymous2.dmDisplayOrientation = deg_to_dmdo(target_deg);
        dm.dmFields |= DM_DISPLAYORIENTATION | DM_PELSWIDTH | DM_PELSHEIGHT;
        let flags = if persist { CDS_UPDATEREGISTRY } else { CDS_TYPE(0) };
        let res = ChangeDisplaySettingsExW(PCWSTR(device_w.as_ptr()), Some(&dm), None, flags, None);
        if res != DISP_CHANGE_SUCCESSFUL {
            return Err(format!("系统拒绝旋转显示器（错误码 {}）", res.0));
        }
        Ok(AppliedOrientation {
            device: target.device.clone(),
            prev_orientation: prev_deg,
            new_orientation: target_deg,
            prev_width: prev_w,
            prev_height: prev_h,
            prev_key: key.to_string(),
        })
    }
}

/// 持久化已确认的显示器旋转（写入注册表，重启不丢失）。
pub fn persist_monitor_orientation(applied: &AppliedOrientation) -> Result<(), String> {
    let device_w = wide(&applied.device);
    unsafe {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !EnumDisplaySettingsW(PCWSTR(device_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            return Err("无法读取显示器当前设置".into());
        }
        dm.dmFields |= DM_DISPLAYORIENTATION | DM_PELSWIDTH | DM_PELSHEIGHT;
        let res = ChangeDisplaySettingsExW(PCWSTR(device_w.as_ptr()), Some(&dm), None, CDS_UPDATEREGISTRY, None);
        if res != DISP_CHANGE_SUCCESSFUL {
            return Err(format!("写入显示器方向失败（错误码 {}）", res.0));
        }
        Ok(())
    }
}

/// 立即还原一次待确认的显示器旋转（恢复原方向与原宽高）。
pub fn revert_monitor_orientation(applied: &AppliedOrientation) -> Result<(), String> {
    let device_w = wide(&applied.device);
    unsafe {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !EnumDisplaySettingsW(PCWSTR(device_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            return Err("无法读取显示器当前设置".into());
        }
        dm.Anonymous1.Anonymous2.dmDisplayOrientation = deg_to_dmdo(applied.prev_orientation);
        dm.dmPelsWidth = applied.prev_width;
        dm.dmPelsHeight = applied.prev_height;
        dm.dmFields |= DM_DISPLAYORIENTATION | DM_PELSWIDTH | DM_PELSHEIGHT;
        let res = ChangeDisplaySettingsExW(PCWSTR(device_w.as_ptr()), Some(&dm), None, CDS_TYPE(0), None);
        if res != DISP_CHANGE_SUCCESSFUL {
            return Err(format!("还原显示器方向失败（错误码 {}）", res.0));
        }
        Ok(())
    }
}

/// 批量应用本机多块显示器的系统虚拟桌面位置（`[(旧几何键 "l,t,r,b", 新 x, 新 y)]`），并持久写入 Windows 注册表。
pub fn set_monitors_positions(updates: &[(String, i32, i32)]) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let displays = displays_full();
    let mut staged = 0usize;
    unsafe {
        for (old_key, new_x, new_y) in updates {
            let Some(disp) = displays.iter().find(|d| crate::config::monitor_key(d.rect) == *old_key) else {
                continue;
            };
            if disp.rect.l == *new_x && disp.rect.t == *new_y {
                continue;
            }
            let device_w = wide(&disp.device);
            let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            if !EnumDisplaySettingsW(PCWSTR(device_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
                return Err(format!("无法读取显示器 {} 设置", disp.device));
            }
            dm.Anonymous1.Anonymous2.dmPosition.x = *new_x;
            dm.Anonymous1.Anonymous2.dmPosition.y = *new_y;
            dm.dmFields = DM_POSITION;
            let res = ChangeDisplaySettingsExW(
                PCWSTR(device_w.as_ptr()),
                Some(&dm),
                None,
                CDS_UPDATEREGISTRY | CDS_NORESET,
                None,
            );
            if res != DISP_CHANGE_SUCCESSFUL {
                return Err(format!("写入显示器 {} 位置失败（错误码 {}）", disp.device, res.0));
            }
            staged += 1;
        }
        if staged > 0 {
            let res = ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None);
            if res != DISP_CHANGE_SUCCESSFUL {
                return Err(format!("应用多屏排布失败（错误码 {}）", res.0));
            }
        }
    }
    Ok(())
}

/// 进程优先级提到“高于正常”。计划任务启动的进程默认是“低于正常”，对方电脑一忙，
/// 收包、注入鼠标的线程就排在普通程序后面（实测“在另一台上操作时卡”）。
pub fn raise_process_priority() {
    use windows::Win32::System::Threading::{ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass};
    if let Err(e) = unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) } {
        crate::log!("提高进程优先级失败：{e}");
    }
}

/// 当前线程的优先级：critical = 最高（只给几乎总在等、一来活就要立刻处理的线程），否则 HIGHEST。
pub fn boost_thread(critical: bool) {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL,
    };
    let p = if critical { THREAD_PRIORITY_TIME_CRITICAL } else { THREAD_PRIORITY_HIGHEST };
    if let Err(e) = unsafe { SetThreadPriority(GetCurrentThread(), p) } {
        crate::log!("设置线程优先级失败：{e}");
    }
}

/// UTF-16 + 结尾 0。
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 单实例：创建命名互斥量 name，已有同名的返回 true（本进程该退出）。
/// 另一个实例以管理员身份运行时，普通权限打开它会被拒绝访问（ERROR_ACCESS_DENIED），也算“已在运行”。
/// 句柄不关，进程结束时系统回收。
pub fn already_running(name: PCWSTR, own: bool) -> bool {
    let (created, err) = unsafe {
        match CreateMutexW(None, own, name) {
            Ok(_) => (true, GetLastError()),
            Err(e) => (false, WIN32_ERROR::from_error(&e).unwrap_or(ERROR_INVALID_HANDLE)),
        }
    };
    if !created && err != ERROR_ACCESS_DENIED {
        crate::log!("创建互斥量失败：{}", err.0);
    }
    mutex_taken(created, err)
}

/// 互斥量是否已被别的实例占着：创建成功但已存在，或者没权限打开。
fn mutex_taken(created: bool, err: WIN32_ERROR) -> bool {
    if created { err == ERROR_ALREADY_EXISTS } else { err == ERROR_ACCESS_DENIED }
}

/// 命名互斥量现在有没有（只打开、不创建）。别的实例以管理员身份运行时打开会被拒绝，也算有。
fn mutex_exists(name: PCWSTR) -> bool {
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(e) => e.code() == E_ACCESSDENIED,
        }
    }
}

/// 主程序（守护进程）在不在运行：看它的单实例互斥量。
pub fn daemon_running() -> bool {
    mutex_exists(DAEMON_MUTEX)
}

// ---------- 开机自启（HKCU\...\Run 的 "kmlink" 值） ----------

/// 开机自启的注册表值：带引号的 exe 路径 + `--autostart`（开机静默驻留托盘，手动双击才弹设置窗）。
pub(crate) fn run_value(exe: &Path) -> String {
    format!("\"{}\" --autostart", exe.display())
}

fn open_run_key(sam: REG_SAM_FLAGS) -> Option<HKEY> {
    let mut k = HKEY::default();
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, sam, &mut k) };
    (r == ERROR_SUCCESS).then_some(k)
}

/// 当前 Run 里 "kmlink" 的值（没有则 None）。
pub(crate) fn autostart_get() -> Option<String> {
    let k = open_run_key(KEY_QUERY_VALUE)?;
    let mut out = None;
    unsafe {
        let mut len = 0u32;
        if RegQueryValueExW(k, RUN_VALUE, None, None, None, Some(&mut len)) == ERROR_SUCCESS {
            let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
            let mut bytes = (buf.len() * 2) as u32;
            if RegQueryValueExW(k, RUN_VALUE, None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut bytes))
                == ERROR_SUCCESS
            {
                let n = (bytes as usize / 2).min(buf.len());
                out = Some(crate::clip::utf16_until_nul(&buf[..n]));
            }
        }
        let _ = RegCloseKey(k);
    }
    out
}

/// 写/删 Run 值（写的是当前 exe 的路径）。成功返回 true。
pub(crate) fn autostart_set(on: bool) -> bool {
    let Some(k) = open_run_key(KEY_SET_VALUE) else {
        crate::log!("开机自启：打开注册表失败");
        return false;
    };
    let ok = unsafe {
        if on {
            match std::env::current_exe() {
                Ok(exe) => {
                    let bytes: Vec<u8> = wide(&run_value(&exe)).iter().flat_map(|u| u.to_le_bytes()).collect();
                    RegSetValueExW(k, RUN_VALUE, None, REG_SZ, Some(&bytes)) == ERROR_SUCCESS
                }
                Err(e) => {
                    crate::log!("开机自启：取 exe 路径失败：{e}");
                    false
                }
            }
        } else {
            let r = RegDeleteValueW(k, RUN_VALUE);
            r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND
        }
    };
    unsafe {
        let _ = RegCloseKey(k);
    }
    if !ok {
        crate::log!("开机自启：{}失败", if on { "写入" } else { "删除" });
    }
    ok
}

// ---------- Wi-Fi 低延迟流模式（抑制 802.11 闲置省电与后台扫描抖动） ----------

const WLAN_INTERFACE_STATE_CONNECTED: u32 = 1;
const WLAN_INTF_OPCODE_MEDIA_STREAMING_MODE: u32 = 3;
const WIFI_SCAN_EVERY: Duration = Duration::from_secs(30);

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct WlanGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct WlanInterfaceInfo {
    guid: WlanGuid,
    desc: [u16; 256],
    state: u32,
}

#[repr(C)]
struct WlanInterfaceInfoList {
    count: u32,
    index: u32,
    items: [WlanInterfaceInfo; 1],
}

type WlanOpenHandleFn = unsafe extern "system" fn(u32, *mut c_void, *mut u32, *mut *mut c_void) -> u32;
type WlanCloseHandleFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type WlanEnumInterfacesFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut WlanInterfaceInfoList) -> u32;
type WlanFreeMemoryFn = unsafe extern "system" fn(*mut c_void);
type WlanSetInterfaceFn =
    unsafe extern "system" fn(*mut c_void, *const WlanGuid, u32, u32, *const c_void, *mut c_void) -> u32;

struct WlanApi {
    open_handle: WlanOpenHandleFn,
    close_handle: WlanCloseHandleFn,
    enum_interfaces: WlanEnumInterfacesFn,
    free_memory: WlanFreeMemoryFn,
    set_interface: WlanSetInterfaceFn,
}

fn wlan_api() -> Option<&'static WlanApi> {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::s;
    static API: OnceLock<Option<WlanApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("wlanapi.dll")).ok()?;
        let open = GetProcAddress(lib, s!("WlanOpenHandle"))?;
        let close = GetProcAddress(lib, s!("WlanCloseHandle"))?;
        let enum_if = GetProcAddress(lib, s!("WlanEnumInterfaces"))?;
        let free = GetProcAddress(lib, s!("WlanFreeMemory"))?;
        let set_if = GetProcAddress(lib, s!("WlanSetInterface"))?;
        Some(WlanApi {
            open_handle: std::mem::transmute(open),
            close_handle: std::mem::transmute(close),
            enum_interfaces: std::mem::transmute(enum_if),
            free_memory: std::mem::transmute(free),
            set_interface: std::mem::transmute(set_if),
        })
    })
    .as_ref()
}

/// 持有 WLAN 句柄并启用 Media Streaming Mode；句柄关闭（断开/暂停/退出）时 Windows 自动恢复省电模式。
#[derive(Default)]
pub struct WifiLowLatency {
    handle: *mut c_void,
    enabled: Vec<WlanGuid>,
    last_scan: Option<Instant>,
}

impl WifiLowLatency {
    pub fn sync(&mut self, active: bool) {
        if !active {
            self.close();
            return;
        }
        let now = Instant::now();
        if !self.handle.is_null() && self.last_scan.is_some_and(|t| now.saturating_duration_since(t) < WIFI_SCAN_EVERY) {
            return;
        }
        if self.handle.is_null() && self.last_scan.is_some_and(|t| now.saturating_duration_since(t) < WIFI_SCAN_EVERY) {
            return;
        }
        self.last_scan = Some(now);
        let Some(api) = wlan_api() else {
            return;
        };
        if self.handle.is_null() {
            let mut neg = 0u32;
            let mut h: *mut c_void = std::ptr::null_mut();
            let r = unsafe { (api.open_handle)(2, std::ptr::null_mut(), &mut neg, &mut h) };
            if r != 0 || h.is_null() {
                return;
            }
            self.handle = h;
        }
        let mut list: *mut WlanInterfaceInfoList = std::ptr::null_mut();
        let r = unsafe { (api.enum_interfaces)(self.handle, std::ptr::null_mut(), &mut list) };
        if r != 0 || list.is_null() {
            return;
        }
        let mut connected = Vec::new();
        let mut added = 0usize;
        unsafe {
            let count = (*list).count as usize;
            let base = (&raw const (*list).items) as *const WlanInterfaceInfo;
            for i in 0..count {
                let info = &*base.add(i);
                if info.state == WLAN_INTERFACE_STATE_CONNECTED {
                    connected.push(info.guid);
                    if !self.enabled.contains(&info.guid) {
                        let on: i32 = 1;
                        let sr = (api.set_interface)(
                            self.handle,
                            &info.guid,
                            WLAN_INTF_OPCODE_MEDIA_STREAMING_MODE,
                            std::mem::size_of::<i32>() as u32,
                            &on as *const i32 as *const c_void,
                            std::ptr::null_mut(),
                        );
                        if sr == 0 {
                            self.enabled.push(info.guid);
                            added += 1;
                        }
                    }
                }
            }
            (api.free_memory)(list as *mut c_void);
        }
        self.enabled.retain(|g| connected.contains(g));
        if added > 0 {
            crate::log!("Wi-Fi：已为 {added} 个无线网卡启用低延迟流模式");
        }
    }

    fn close(&mut self) {
        if !self.handle.is_null() {
            if let Some(api) = wlan_api() {
                unsafe {
                    let _ = (api.close_handle)(self.handle, std::ptr::null_mut());
                }
            }
            if !self.enabled.is_empty() {
                crate::log!("Wi-Fi：已恢复无线网卡默认省电模式");
            }
            self.handle = std::ptr::null_mut();
            self.enabled.clear();
        }
        self.last_scan = None;
    }
}

impl Drop for WifiLowLatency {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_instance_rules() {
        assert!(!mutex_taken(true, ERROR_SUCCESS));
        assert!(mutex_taken(true, ERROR_ALREADY_EXISTS));
        assert!(mutex_taken(false, ERROR_ACCESS_DENIED));
        // 其它失败：照常运行
        assert!(!mutex_taken(false, ERROR_INVALID_HANDLE));
        // 真实互斥量：同一进程再建一次也是“已存在”
        let name = wide(&format!("Local\\kmlink-test-{}", std::process::id()));
        assert!(!already_running(PCWSTR(name.as_ptr()), false));
        assert!(already_running(PCWSTR(name.as_ptr()), false));
    }

    #[test]
    fn mutex_probe() {
        let name = wide(&format!("Local\\kmlink-probe-{}", std::process::id()));
        assert!(!mutex_exists(PCWSTR(name.as_ptr())));
        // 只打开不创建：探测本身不会让它存在
        assert!(!mutex_exists(PCWSTR(name.as_ptr())));
        assert!(!already_running(PCWSTR(name.as_ptr()), false));
        assert!(mutex_exists(PCWSTR(name.as_ptr())));
    }

    #[test]
    fn run_value_quoted() {
        let p = Path::new(r"C:\Program Files\kmlink\kmlink.exe");
        assert_eq!(run_value(p), "\"C:\\Program Files\\kmlink\\kmlink.exe\" --autostart");
    }

    #[test]
    fn monitors_with_dpi() {
        let (d, dpis) = monitors_dpi();
        assert_eq!(d, monitors());
        assert_eq!(dpis.len(), d.monitors.len());
        assert!(dpis.iter().all(|&x| x > 0));
        let full = displays_full();
        assert_eq!(full.len(), d.monitors.len());
        assert!(full.iter().all(|x| matches!(x.orientation, 0 | 90 | 180 | 270)));
    }

    #[test]
    fn orientation_helpers_consistent() {
        for deg in [0u16, 90, 180, 270] {
            assert_eq!(dmdo_to_deg(deg_to_dmdo(deg).0), deg);
        }
        assert!(!orientation_swaps_axes(0, 180));
        assert!(!orientation_swaps_axes(90, 270));
        assert!(orientation_swaps_axes(0, 90));
        assert!(orientation_swaps_axes(180, 270));
    }

    #[test]
    fn wlan_struct_abi_matches_win32() {
        assert_eq!(std::mem::size_of::<WlanGuid>(), 16);
        assert_eq!(std::mem::size_of::<WlanInterfaceInfo>(), 532);
        assert_eq!(std::mem::offset_of!(WlanInterfaceInfo, state), 528);
    }
}
