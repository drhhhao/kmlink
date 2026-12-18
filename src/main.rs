//! kmlink：多台电脑共用一套键鼠 + 剪贴板/文件同步 + 声音互通。单 exe 分发，UI 与后台进程隔离。
//!
//! 用法：
//!   kmlink.exe              运行（后台托盘与键鼠钩子）
//!   kmlink.exe --console    运行并把日志打到控制台
//!   kmlink.exe settings     打开设置窗口（排布、对端 IP、配对密钥）
//!   kmlink.exe ui ...       （内部）独立子进程运行内嵌 Tauri WebView2 界面
//!   kmlink.exe keygen       打印一个新密钥
//!   kmlink.exe guard <pid>  （内部）主程序退出后恢复系统光标

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod audio_cap;
mod audio_play;
mod audio_probe;
mod bt;
mod cable;
mod calibrate;
mod clip;
mod config;
mod crypto;
mod cursor;
mod desktop;
mod elev;
mod files;
mod geom;
mod glass;
mod hub;
mod inject;
mod input;
mod ipc;
mod jitter;
mod island;
mod log;
mod net;
mod panel;
mod proto;
mod settings;
mod smooth;
mod sys;
mod ui;
mod update;

use std::sync::Arc;
use windows::Win32::Media::timeBeginPeriod;
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("guard") => {
            if let Some(pid) = args.get(2).and_then(|s| s.parse().ok()) {
                cursor::guard_main(pid);
            }
        }
        Some("ui") => {
            sys::dpi_aware();
            kmlink_ui_lib::run_from_args(&args[2..]);
        }
        Some("settings") => {
            sys::dpi_aware();
            log::init("settings");
            if !ipc::launch_settings_standalone() {
                ui::load_fonts();
                settings::run();
            }
        }
        Some("audio-probe") => {
            console();
            audio_probe::run();
        }
        // 测试工具：kmlink audio-rec <pid> <秒> <输出.csv> / kmlink audio-tone <秒> [频率] [幅度]
        Some("audio-rec") => {
            console();
            audio_probe::rec(&args[2..]);
        }
        Some("audio-sim") => {
            console();
            audio_probe::sim(&args[2..]);
        }
        Some("audio-tone") => {
            console();
            audio_probe::tone(&args[2..]);
        }
        // 调试截图：kmlink panel-demo <状态> [秒]
        Some("panel-demo") => {
            sys::dpi_aware();
            ui::load_fonts();
            panel::demo(args.get(2).map(String::as_str).unwrap_or("idle"), args.get(3).and_then(|s| s.parse().ok()).unwrap_or(6));
        }
        Some("keygen") => {
            console();
            println!("{}", config::new_key_hex());
        }
        _ => daemon(&args),
    }
}

fn console() {
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            let _ = AllocConsole();
        }
    }
}

fn should_open_settings_on_start(first_run: bool, is_autostart: bool, updated: bool) -> bool {
    first_run || (!is_autostart && !updated)
}

fn daemon(args: &[String]) {
    let with_console = args.iter().any(|a| a == "--console");
    let is_autostart = args.iter().any(|a| a == "--autostart");
    if with_console {
        console();
        log::CONSOLE.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    sys::dpi_aware();
    log::init("kmlink");
    // 最先设 COM 安全（之后任何线程一用 COM 就设不了了）：管理员身份运行时资源管理器才能粘贴对方的文件
    files::ole::init();
    ui::load_fonts();

    // 刚被旧版本更新换上来：先等旧进程退出（它还占着单实例互斥量）
    let updated_from = update::after_update(args);
    // 只允许一个实例（另一个以管理员身份运行时也算）；再次手动双击时自动唤起设置窗口而非静默退出
    if sys::already_running(sys::DAEMON_MUTEX, true) {
        if is_autostart {
            log!("已经在运行（开机自启跳过），退出");
        } else if ipc::wake_running_settings() {
            log!("已经在运行，已唤起设置窗口");
        } else {
            log!("已经在运行，但唤起设置窗口失败，退出");
        }
        log::flush(500);
        return;
    }
    unsafe {
        let _ = timeBeginPeriod(1);
        no_power_throttling();
    }
    sys::raise_process_priority();

    let (cfg, first_run) = config::Config::load_or_create();
    let show_settings_on_start = should_open_settings_on_start(first_run, is_autostart, updated_from.is_some());
    if let Some(old) = &updated_from {
        log!("更新：{old} → {}", update::VERSION);
    }
    log!(
        "kmlink {} 启动：本机 {}（node_id={}），端口 {}，已配置对端 {} 台{}",
        env!("CARGO_PKG_VERSION"),
        cfg.name,
        cfg.node_id,
        cfg.port,
        cfg.peers.len(),
        if cfg.peer.is_empty() { String::new() } else { format!("（主：{}）", cfg.peer) }
    );

    // 上次若异常退出，光标可能还是透明的
    cursor::show();
    cursor::spawn_guard();

    let (hub, rx) = hub::Hub::new(cfg);
    let hub = Arc::new(hub);
    let injector = Arc::new(inject::Injector::new(hub.clone()));
    injector.start();
    desktop::spawn(hub.clone(), rx.desktop, show_settings_on_start);
    let audio = audio::Port::new(hub.clone());
    audio::spawn(audio.clone());
    net::spawn(hub.clone(), rx.net, injector.clone(), audio.clone());
    update::spawn(hub.clone(), updated_from);
    input::run(hub.clone(), rx.input); // 阻塞到“退出”

    // 剪贴板上的虚拟文件换成真文件或清空（退出后没人能提供内容）
    files::shutdown(std::time::Duration::from_secs(1));
    injector.release_all();
    audio.shutdown();

    cursor::show();
    ipc::shutdown_ui();
    desktop::save_exit_status(&hub);
    log!("退出");
    log::flush(500);
    std::process::exit(0);
}

/// Windows 11 对没有可见窗口的后台进程：会忽略 timeBeginPeriod（计时退回 15.6ms），还可能放进“效率模式”
/// （EcoQoS，排到小核、降频）。这两样都会让鼠标转发变钝，明确声明本进程不要这两种节能限制。
fn no_power_throttling() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
        SetProcessInformation,
    };
    let st = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0, // 0 = 这两项都“不节流”
    };
    let r = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &st as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if let Err(e) = r {
        log!("关闭电源节流失败：{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::should_open_settings_on_start;

    #[test]
    fn start_settings_window_policy() {
        // 手动双击启动（无论是否首次创建配置）都唤起设置窗口
        assert!(should_open_settings_on_start(true, false, false));
        assert!(should_open_settings_on_start(false, false, false));
        // 开机自启与自动更新重启默认静默驻留托盘（除非尚未生成配置）
        assert!(!should_open_settings_on_start(false, true, false));
        assert!(!should_open_settings_on_start(false, false, true));
        assert!(should_open_settings_on_start(true, true, false));
    }
}
