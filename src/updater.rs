//! GitHub Releases 在线检查更新与一键就地更新模块。
//!
//! 特点：
//! - 使用 Windows 原生 WinHTTP（`winhttp.dll`），零第三方 HTTP/TLS 依赖，自动兼容系统代理与 TLS 1.2/1.3。
//! - 支持 `.exe` 直链与 `.zip` 发布包自动解压提取。
//! - Windows 安全就地替换：将当前运行中的 exe 重命名为 `.exe.old` → 写入新 exe（失败自动回滚）→ 重启生效；
//!   下次启动自动清理 `.exe.old`。
use crate::typora::process::CREATE_NO_WINDOW;
use crate::util::work_dir;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const DEFAULT_UPDATE_REPO: &str = "Warm-H/md-batch-export";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub version: String,
    pub name: String,
    pub body: String,
    pub html_url: String,
    pub published_at: String,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: u64,
}

#[derive(Debug, Clone)]
pub enum CheckOutcome {
    UpToDate {
        current: String,
        latest: String,
        html_url: String,
    },
    Available(ReleaseInfo),
    Error(String),
}

#[derive(Debug, Clone)]
pub enum UpdateEvent {
    Checked(CheckOutcome),
    DownloadProg(u64, u64),
    Installing,
    Installed(String),
    Failed(String),
}

/// 解析语义化版本（兼容 `v3.1.0` / `3.1` / `v3.1.0-beta.1`）
pub fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    let trimmed = s.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?.trim();
    if core.is_empty() {
        return None;
    }
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// 启动时清理上次就地更新留下的 `.exe.old` 备份文件
pub fn cleanup_old_binary() {
    let Ok(cur) = std::env::current_exe() else {
        return;
    };
    let mut old = cur.into_os_string();
    old.push(".old");
    let old_path = PathBuf::from(old);
    if old_path.is_file() {
        let _ = fs::remove_file(&old_path);
    }
}

// ---------------- WinHTTP 原生 HTTPS 客户端 ----------------
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("不支持的 URL 协议：{}", url));
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let default_port = if https { 443 } else { 80 };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>().unwrap_or(default_port),
        ),
        None => (hostport.to_string(), default_port),
    };
    if host.is_empty() {
        return Err("URL 缺少主机名".into());
    }
    Ok(ParsedUrl {
        https,
        host,
        port,
        path_and_query: path.to_string(),
    })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn winhttp_fetch<W, P>(
    url: &str,
    accept: &str,
    mut writer: W,
    cancel: Option<&AtomicBool>,
    mut on_prog: P,
) -> Result<u32, String>
where
    W: Write,
    P: FnMut(u64, u64),
{
    use windows_sys::Win32::Networking::WinHttp::*;

    let parsed = parse_url(url)?;
    let ua = wide(&format!("typora-batch-export/{}", CURRENT_VERSION));
    let session = WinHttpHandle(unsafe {
        WinHttpOpen(
            ua.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err("初始化 WinHTTP 会话失败".into());
    }

    unsafe {
        // 连接/发送/接收超时设置
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
    }

    let host_w = wide(&parsed.host);
    let conn = WinHttpHandle(unsafe {
        WinHttpConnect(session.0, host_w.as_ptr(), parsed.port, 0)
    });
    if conn.0.is_null() {
        return Err(format!("无法连接到 {}", parsed.host));
    }

    let verb_w = wide("GET");
    let path_w = wide(&parsed.path_and_query);
    let flags = if parsed.https { WINHTTP_FLAG_SECURE } else { 0 };
    let req = WinHttpHandle(unsafe {
        WinHttpOpenRequest(
            conn.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        )
    });
    if req.0.is_null() {
        return Err("创建 HTTP 请求失败".into());
    }

    let headers = wide(&format!("Accept: {}\r\n", accept));
    unsafe {
        WinHttpAddRequestHeaders(
            req.0,
            headers.as_ptr(),
            u32::MAX,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        );
    }

    let sent = unsafe {
        WinHttpSendRequest(
            req.0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            0,
            0,
            0,
        )
    };
    if sent == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        return Err(format!("网络请求发送失败（WinHTTP 错误码 {}），请检查网络或代理设置", err));
    }

    let recvd = unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) };
    if recvd == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        return Err(format!("接收服务器响应失败（WinHTTP 错误码 {}）", err));
    }

    // 读取 HTTP 状态码
    let mut status_code: u32 = 0;
    let mut sc_len: u32 = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            &mut status_code as *mut u32 as *mut _,
            &mut sc_len,
            std::ptr::null_mut(),
        );
    }

    // 读取 Content-Length（可能不存在）
    let mut content_len: u64 = 0;
    let mut cl_buf = [0u16; 32];
    let mut cl_bytes = (cl_buf.len() * 2) as u32;
    let ok_cl = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH,
            std::ptr::null(),
            cl_buf.as_mut_ptr() as *mut _,
            &mut cl_bytes,
            std::ptr::null_mut(),
        )
    };
    if ok_cl != 0 && cl_bytes > 0 {
        let n = (cl_bytes as usize) / 2;
        let s = String::from_utf16_lossy(&cl_buf[..n]);
        content_len = s.trim_matches('\0').trim().parse().unwrap_or(0);
    }

    let mut downloaded: u64 = 0;
    let mut buf = [0u8; 32 * 1024];
    loop {
        if let Some(c) = cancel {
            if c.load(Ordering::SeqCst) {
                return Err("已取消下载".into());
            }
        }
        let mut avail: u32 = 0;
        let ok = unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) };
        if ok == 0 {
            return Err("读取网络数据失败".into());
        }
        if avail == 0 {
            break;
        }
        let to_read = std::cmp::min(avail as usize, buf.len()) as u32;
        let mut read: u32 = 0;
        let ok = unsafe {
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, to_read, &mut read)
        };
        if ok == 0 {
            return Err("读取响应体中断".into());
        }
        if read == 0 {
            break;
        }
        writer
            .write_all(&buf[..read as usize])
            .map_err(|e| format!("写入本地文件失败：{}", e))?;
        downloaded += read as u64;
        on_prog(downloaded, content_len);
    }
    Ok(status_code)
}

fn pick_best_asset(assets: &[Value]) -> Option<(String, String, u64)> {
    let mut candidates: Vec<(i32, String, String, u64)> = Vec::new();
    for a in assets {
        let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let url = a
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let size = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        if name.is_empty() || url.is_empty() {
            continue;
        }
        let low = name.to_lowercase();
        if low.ends_with(".sha256")
            || low.ends_with(".sig")
            || low.ends_with(".txt")
            || low.ends_with(".md")
        {
            continue;
        }
        let score = if low.ends_with(".exe") {
            100
        } else if low.ends_with(".zip") {
            80
        } else {
            continue;
        };
        candidates.push((score, name.to_string(), url.to_string(), size));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.into_iter().next().map(|(_, n, u, s)| (n, u, s))
}

/// 查询 GitHub 最新 Release 并与当前版本比较
pub fn check_latest(repo: &str) -> CheckOutcome {
    let repo = repo.trim().trim_matches('/');
    let repo = if repo.is_empty() {
        DEFAULT_UPDATE_REPO
    } else {
        repo
    };
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    let mut body_bytes = Vec::new();
    let status = match winhttp_fetch(
        &url,
        "application/vnd.github+json",
        &mut body_bytes,
        None,
        |_, _| {},
    ) {
        Ok(s) => s,
        Err(e) => return CheckOutcome::Error(e),
    };
    if status == 404 {
        return CheckOutcome::Error(format!(
            "仓库 {} 尚未发布任何 Release（HTTP 404）",
            repo
        ));
    }
    if status == 403 {
        return CheckOutcome::Error("GitHub API 触发频率限制（HTTP 403），请稍后再试".into());
    }
    if status < 200 || status >= 300 {
        return CheckOutcome::Error(format!("GitHub API 返回异常状态码：HTTP {}", status));
    }

    let v: Value = match serde_json::from_slice(&body_bytes) {
        Ok(v) => v,
        Err(e) => return CheckOutcome::Error(format!("解析 GitHub 返回数据失败：{}", e)),
    };

    let tag = v
        .get("tag_name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if tag.is_empty() {
        return CheckOutcome::Error("Release 信息缺少 tag_name".into());
    }
    let html_url = v
        .get("html_url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&tag)
        .to_string();
    let body = v
        .get("body")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let published_at = v
        .get("published_at")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .chars()
        .take(10)
        .collect::<String>();

    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if !is_newer(&tag, CURRENT_VERSION) {
        return CheckOutcome::UpToDate {
            current: CURRENT_VERSION.to_string(),
            latest: version,
            html_url,
        };
    }

    let assets = v
        .get("assets")
        .and_then(|x| x.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let (asset_name, asset_url, asset_size) = match pick_best_asset(assets) {
        Some((n, u, s)) => (Some(n), Some(u), s),
        None => (None, None, 0),
    };

    CheckOutcome::Available(ReleaseInfo {
        version,
        name,
        body,
        html_url,
        published_at,
        asset_name,
        asset_url,
        asset_size,
    })
}

fn verify_pe_exe(path: &Path) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| format!("无法读取下载的可执行文件：{}", e))?;
    let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
    if sz < 512 * 1024 {
        return Err(format!("下载的文件过小（{} 字节），可能不完整", sz));
    }
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic)
        .map_err(|e| format!("读取文件头失败：{}", e))?;
    if &magic != b"MZ" {
        return Err("下载的文件不是有效的 Windows 可执行文件（缺少 MZ 头）".into());
    }
    Ok(())
}

fn find_exe_recursive(dir: &Path) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .extension()
                .map(|x| x.to_string_lossy().eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
            {
                return Some(p);
            }
        }
    }
    None
}

fn extract_zip_exe(zip_path: &Path, extract_dir: &Path) -> Result<PathBuf, String> {
    let _ = fs::remove_dir_all(extract_dir);
    fs::create_dir_all(extract_dir).map_err(|e| format!("创建解压目录失败：{}", e))?;
    let ps_cmd = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        zip_path.to_string_lossy().replace('\'', "''"),
        extract_dir.to_string_lossy().replace('\'', "''")
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("调用 PowerShell 解压失败：{}", e))?;
    if !out.status.success() {
        return Err(format!(
            "解压更新包失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    find_exe_recursive(extract_dir)
        .ok_or_else(|| "更新压缩包中未找到 .exe 可执行文件".to_string())
}

/// 下载并就地替换当前可执行文件；返回更新后的版本说明
pub fn download_and_install(
    info: &ReleaseInfo,
    cancel: &Arc<AtomicBool>,
    on_event: impl Fn(UpdateEvent),
) -> Result<String, String> {
    let Some(asset_url) = info.asset_url.as_deref() else {
        return Err("该 Release 未附带 Windows 可执行文件或压缩包，请打开发布页手动下载".into());
    };
    let asset_name = info
        .asset_name
        .as_deref()
        .unwrap_or("update_asset.exe");

    let upd_dir = work_dir().join("updates");
    let _ = fs::create_dir_all(&upd_dir);
    let dl_path = upd_dir.join(format!("download_{}", asset_name));
    let _ = fs::remove_file(&dl_path);

    {
        let mut f = File::create(&dl_path).map_err(|e| format!("创建临时下载文件失败：{}", e))?;
        let status = winhttp_fetch(
            asset_url,
            "application/octet-stream",
            &mut f,
            Some(cancel.as_ref()),
            |got, total| {
                let eff_total = if total > 0 { total } else { info.asset_size };
                on_event(UpdateEvent::DownloadProg(got, eff_total));
            },
        )?;
        if status < 200 || status >= 300 {
            let _ = fs::remove_file(&dl_path);
            return Err(format!("下载资产失败：HTTP {}", status));
        }
    }

    on_event(UpdateEvent::Installing);

    let new_exe = if asset_name.to_lowercase().ends_with(".zip") {
        let extract_dir = upd_dir.join("extracted");
        extract_zip_exe(&dl_path, &extract_dir)?
    } else {
        dl_path.clone()
    };

    verify_pe_exe(&new_exe)?;

    let cur_exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径：{}", e))?;
    let mut backup_os = cur_exe.as_os_str().to_owned();
    backup_os.push(".old");
    let backup_exe = PathBuf::from(backup_os);
    let _ = fs::remove_file(&backup_exe);

    // Windows 允许重命名正在运行的 exe，从而实现无脚本原子就地替换
    fs::rename(&cur_exe, &backup_exe).map_err(|e| {
        format!(
            "无法替换当前程序（权限不足或被占用：{}）。请手动打开发布页下载更新。",
            e
        )
    })?;

    if let Err(e) = fs::copy(&new_exe, &cur_exe) {
        // 写回失败则立即回滚
        let _ = fs::rename(&backup_exe, &cur_exe);
        return Err(format!("写入新版本失败（已回滚原程序）：{}", e));
    }

    let _ = fs::remove_file(&dl_path);
    Ok(format!("已更新到 v{}，点击「立即重启」即可使用新版本！", info.version))
}

/// 启动刚刚替换好的新版本进程
pub fn relaunch_self() -> std::io::Result<()> {
    let cur = std::env::current_exe()?;
    Command::new(cur).spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison() {
        assert_eq!(parse_semver("v3.1.0"), Some((3, 1, 0)));
        assert_eq!(parse_semver("3.2"), Some((3, 2, 0)));
        assert_eq!(parse_semver("V3.2.1-rc.1"), Some((3, 2, 1)));
        assert!(is_newer("v3.2.0", "3.1.0"));
        assert!(is_newer("v4.0.0", "3.9.9"));
        assert!(!is_newer("v3.1.0", "3.1.0"));
        assert!(!is_newer("v2.0.0", "3.1.0"));
    }

    #[test]
    fn asset_picker_prefers_exe_then_zip() {
        let assets = vec![
            serde_json::json!({"name": "checksums.sha256", "browser_download_url": "https://x/a", "size": 64}),
            serde_json::json!({"name": "MarkdownBatch_v3.2.zip", "browser_download_url": "https://x/z", "size": 2000}),
            serde_json::json!({"name": "MarkdownBatch.exe", "browser_download_url": "https://x/e", "size": 5000}),
        ];
        let picked = pick_best_asset(&assets).unwrap();
        assert_eq!(picked.0, "MarkdownBatch.exe");

        let zip_only = vec![
            serde_json::json!({"name": "MarkdownBatch_v3.2.zip", "browser_download_url": "https://x/z", "size": 2000}),
        ];
        assert_eq!(pick_best_asset(&zip_only).unwrap().0, "MarkdownBatch_v3.2.zip");
    }
}
