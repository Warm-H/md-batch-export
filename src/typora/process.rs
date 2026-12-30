//! Typora 路径自动发现（多盘符 + 环境变量 + Windows 注册表）、进程控制与环境探测。
use crate::cdp::{cdp_alive, port_owner, PortOwner};
use crate::typora::conf::conf_debug_port;
use crate::util::Logger;
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 当前 Typora 运行环境快照（供 GUI 状态条展示）
#[derive(Debug, Clone)]
pub struct EnvStatus {
    pub typora_found: bool,
    pub running: bool,
    pub cdp_ready: bool,
    pub detail: String,
}

pub fn probe_env(typora_path: &str) -> EnvStatus {
    let typora_found = !typora_path.trim().is_empty() && Path::new(typora_path.trim()).is_file();
    let port = conf_debug_port().unwrap_or(9222);
    let running = typora_running();
    let (cdp_ready, detail) = if cdp_alive(port) {
        match port_owner(port) {
            PortOwner::Typora(info) => (true, format!("Typora 调试端口 {} 已就绪（{}）", port, info)),
            PortOwner::Other(who) => (false, format!("端口 {} 被 {} 占用（导出时将自动切换空闲端口）", port, who)),
            PortOwner::Unknown => (true, format!("端口 {} 已响应调试协议", port)),
        }
    } else if running {
        (false, "Typora 运行中（未开调试端口）".to_string())
    } else if typora_found {
        (false, "Typora 已就绪（导出时自动拉起）".to_string())
    } else {
        (false, "未找到 Typora.exe，请手动指定".to_string())
    };
    EnvStatus {
        typora_found,
        running,
        cdp_ready,
        detail,
    }
}

/// 从 Windows 注册表读取字符串值
fn reg_read_string(root: windows_sys::Win32::System::Registry::HKEY, subkey: &str, value: Option<&str>) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, KEY_READ, REG_EXPAND_SZ, REG_SZ,
    };
    let sub_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = std::ptr::null_mut();
    let st = unsafe { RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) };
    if st != 0 || hkey.is_null() {
        return None;
    }
    let val_w: Option<Vec<u16>> =
        value.map(|v| v.encode_utf16().chain(std::iter::once(0)).collect());
    let val_ptr = val_w
        .as_ref()
        .map(|v| v.as_ptr())
        .unwrap_or(std::ptr::null());
    let mut ty: u32 = 0;
    let mut size: u32 = 0;
    let st = unsafe {
        RegQueryValueExW(
            hkey,
            val_ptr,
            std::ptr::null_mut(),
            &mut ty,
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if st != 0 || size == 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
        unsafe { RegCloseKey(hkey) };
        return None;
    }
    let mut buf = vec![0u16; (size as usize + 1) / 2];
    let st = unsafe {
        RegQueryValueExW(
            hkey,
            val_ptr,
            std::ptr::null_mut(),
            &mut ty,
            buf.as_mut_ptr() as *mut u8,
            &mut size,
        )
    };
    unsafe { RegCloseKey(hkey) };
    if st != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]).trim().trim_matches('"').to_string())
}

fn find_typora_in_registry() -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        // App Paths
        if let Some(p) = reg_read_string(
            root,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\Typora.exe",
            None,
        ) {
            if Path::new(&p).is_file() {
                return Some(p);
            }
        }
        // Inno Setup Uninstall 项
        for key in [
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{37771A20-7167-44C0-B322-FD3E54C56156}_is1",
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\{37771A20-7167-44C0-B322-FD3E54C56156}_is1",
        ] {
            if let Some(dir) = reg_read_string(root, key, Some("InstallLocation")) {
                let cand = Path::new(&dir).join("Typora.exe");
                if cand.is_file() {
                    return Some(cand.to_string_lossy().to_string());
                }
            }
        }
    }
    None
}

/// 自动定位本机已安装的 Typora.exe
pub fn find_typora() -> String {
    // 1. 优先查注册表（最准确，覆盖任意自定义安装目录）
    if let Some(p) = find_typora_in_registry() {
        return p;
    }
    // 2. 常见安装路径 + 环境变量
    let mut cands: Vec<String> = vec![
        r"C:\Program Files\Typora\Typora.exe".into(),
        r"D:\Program Files\Typora\Typora.exe".into(),
        r"E:\Program Files\Typora\Typora.exe".into(),
        r"C:\Program Files (x86)\Typora\Typora.exe".into(),
        r"D:\Typora\Typora.exe".into(),
    ];
    for k in ["LOCALAPPDATA", "PROGRAMFILES", "PROGRAMFILES(X86)"] {
        if let Ok(v) = std::env::var(k) {
            cands.push(format!(r"{}\Programs\Typora\Typora.exe", v));
            cands.push(format!(r"{}\Typora\Typora.exe", v));
        }
    }
    for c in cands {
        if Path::new(&c).is_file() {
            return c;
        }
    }
    // 3. 检查 PATH
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(';') {
            let cand = Path::new(dir).join("Typora.exe");
            if cand.is_file() {
                return cand.to_string_lossy().to_string();
            }
        }
    }
    String::new()
}

pub fn typora_running() -> bool {
    let out = Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq Typora.exe", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout)
            .to_lowercase()
            .contains("typora.exe"),
        Err(_) => false,
    }
}

/// 分两步关闭 Typora：先发正常退出（WM_CLOSE），等 8 秒；仍未退出且允许强杀时才 `/F`。
pub fn kill_typora(force: bool, log: &Logger) {
    if !typora_running() {
        log("Typora 未在运行");
        return;
    }
    let _ = Command::new("taskkill")
        .args(["/IM", "Typora.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    for _ in 0..40 {
        if !typora_running() {
            log("Typora 已正常退出");
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if !force {
        log("Typora 8 秒内没有退出（可能有未保存的对话框），保留它继续运行");
        return;
    }
    log("⚠ Typora 未响应正常退出，强制结束——它里面未保存的改动会丢失");
    let _ = Command::new("taskkill")
        .args(["/IM", "Typora.exe", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    for _ in 0..30 {
        if !typora_running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    log("Typora 已强制结束");
}

/// 挑选调试端口：优先沿用配置端口或 9222（若已被非 Typora 程序占用则顺延找空闲端口）。
pub fn prepare_port() -> u16 {
    if let Some(p) = conf_debug_port() {
        if !matches!(port_owner(p), PortOwner::Other(_)) {
            return p;
        }
    }
    if !matches!(port_owner(9222), PortOwner::Other(_)) {
        return 9222;
    }
    for p in 9223u16..9260 {
        if TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
    9222
}
