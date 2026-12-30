//! GitHub Releases 加速源在线检查更新与一键就地自更新模块。
//!
//! 特点：
//! - 使用 Windows 原生 WinHTTP（`winhttp.dll`），零第三方 HTTP/TLS 依赖，自动兼容系统代理与 TLS 1.2/1.3。
//! - 内置国内 GitHub 加速源自动轮询与故障转移（`ghfast.top` / `gh-proxy.com` / `ghproxy.net` / `gh.llkk.cc`），
//!   并支持自定义加速源前缀或纯直连模式。
//! - 检查更新优先走加速源拉取 Release 内置 `latest.json`（免 GitHub API 限流、无梯子可用），
//!   自动回退到 GitHub Releases API。
//! - 内置纯 Rust SHA-256 校验（配合 `latest.json` 中的 `asset_sha256`），防止第三方镜像返回残缺或异常文件。
//! - Windows 无脚本原子就地替换：重命名当前 exe 为 `.exe.old` → 写入新 exe（失败自动回滚）→ 重启生效。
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
pub const DEFAULT_UPDATE_MIRROR: &str = "auto";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 内置国内 GitHub 加速源列表（按推荐顺序自动尝试，失败自动切换下一个并最终回退直连）
pub const BUILTIN_MIRRORS: &[(&str, &str)] = &[
    ("ghfast.top", "https://ghfast.top/"),
    ("gh-proxy.com", "https://gh-proxy.com/"),
    ("ghproxy.net", "https://ghproxy.net/"),
    ("gh.llkk.cc", "https://gh.llkk.cc/"),
];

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
    pub asset_sha256: Option<String>,
    pub via: String,
}

#[derive(Debug, Clone)]
pub enum CheckOutcome {
    UpToDate {
        current: String,
        latest: String,
        html_url: String,
        via: String,
    },
    Available(ReleaseInfo),
    Error(String),
}

#[derive(Debug, Clone)]
pub enum UpdateEvent {
    Checked(CheckOutcome),
    DownloadSource(String),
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

/// 将原始 GitHub URL 拼装为加速镜像 URL
pub fn apply_mirror(prefix: &str, target_url: &str) -> String {
    let p = prefix.trim();
    if p.is_empty() {
        return target_url.to_string();
    }
    if p.ends_with('/') {
        format!("{}{}", p, target_url)
    } else {
        format!("{}/{}", p, target_url)
    }
}

/// 根据用户加速源配置生成有序候选 `(通道显示名, 完整URL)` 列表
pub fn build_candidate_urls(target_url: &str, mirror_cfg: &str) -> Vec<(String, String)> {
    let m = mirror_cfg.trim();
    let low = m.to_lowercase();
    let mut out = Vec::new();
    if low == "direct" || low == "none" || low == "off" {
        out.push(("GitHub 直连".to_string(), target_url.to_string()));
        return out;
    }
    if !m.is_empty() && low != "auto" {
        let label = m
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_string();
        out.push((
            format!("自定义加速源 ({})", label),
            apply_mirror(m, target_url),
        ));
    }
    for &(name, prefix) in BUILTIN_MIRRORS {
        if !m.is_empty() && low != "auto" && m.trim_end_matches('/') == prefix.trim_end_matches('/')
        {
            continue;
        }
        out.push((format!("加速源 {}", name), apply_mirror(prefix, target_url)));
    }
    out.push(("GitHub 直连".to_string(), target_url.to_string()));
    out
}

// ---------------- 纯 Rust SHA-256（用于镜像文件完整性校验，零依赖） ----------------
const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in self.h.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(add);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let take = std::cmp::min(64 - self.buf_len, data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finish_hex(mut self) -> String {
        let bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut hex = String::with_capacity(64);
        for word in self.h {
            hex.push_str(&format!("{:08x}", word));
        }
        hex
    }
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("读取校验文件失败：{}", e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("读取校验文件失败：{}", e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finish_hex())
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
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(default_port)),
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
    connect_ms: i32,
    recv_ms: i32,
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
        WinHttpSetTimeouts(session.0, connect_ms, connect_ms, connect_ms, recv_ms);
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
        WinHttpSendRequest(req.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0)
    };
    if sent == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        return Err(format!("连接失败（WinHTTP {}）", err));
    }

    let recvd = unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) };
    if recvd == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        return Err(format!("响应超时或中断（WinHTTP {}）", err));
    }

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
            || low.ends_with(".json")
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

fn parse_manifest_json(bytes: &[u8], via: String) -> Option<CheckOutcome> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let version_raw = v
        .get("version")
        .or_else(|| v.get("tag"))
        .and_then(|x| x.as_str())?;
    let version = version_raw.trim().trim_start_matches(['v', 'V']).to_string();
    parse_semver(&version)?;
    let html_url = v
        .get("html_url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if !is_newer(&version, CURRENT_VERSION) {
        return Some(CheckOutcome::UpToDate {
            current: CURRENT_VERSION.to_string(),
            latest: version,
            html_url,
            via,
        });
    }
    Some(CheckOutcome::Available(ReleaseInfo {
        version: version.clone(),
        name: v
            .get("name")
            .and_then(|x| x.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&format!("v{}", version))
            .to_string(),
        body: v
            .get("body")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        html_url,
        published_at: v
            .get("published_at")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .chars()
            .take(10)
            .collect(),
        asset_name: v
            .get("asset_name")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
        asset_url: v
            .get("asset_url")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
        asset_size: v.get("asset_size").and_then(|x| x.as_u64()).unwrap_or(0),
        asset_sha256: v
            .get("asset_sha256")
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_lowercase())
            .filter(|s| s.len() == 64),
        via,
    }))
}

fn parse_github_api_json(bytes: &[u8], via: String) -> Result<CheckOutcome, String> {
    let v: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("解析 GitHub 返回数据失败：{}", e))?;
    let tag = v
        .get("tag_name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if tag.is_empty() {
        return Err("Release 信息缺少 tag_name".into());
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
        return Ok(CheckOutcome::UpToDate {
            current: CURRENT_VERSION.to_string(),
            latest: version,
            html_url,
            via,
        });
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

    Ok(CheckOutcome::Available(ReleaseInfo {
        version,
        name,
        body,
        html_url,
        published_at,
        asset_name,
        asset_url,
        asset_size,
        asset_sha256: None,
        via,
    }))
}

/// 查询 GitHub 最新 Release：
/// 1. 优先通过加速源拉取 `releases/latest/download/latest.json`（国内直连快、免 API 403 限流）；
/// 2. 若旧版 Release 尚无 `latest.json`，自动回退到 GitHub API（直连 + 加速源）。
pub fn check_latest(repo: &str, mirror_cfg: &str) -> CheckOutcome {
    let repo = repo.trim().trim_matches('/');
    let repo = if repo.is_empty() {
        DEFAULT_UPDATE_REPO
    } else {
        repo
    };

    // 通道一：通过加速源尝试拉取 latest.json（无 API 速率限制，国内网络最稳）
    let manifest_raw_url = format!(
        "https://github.com/{}/releases/latest/download/latest.json",
        repo
    );
    let mut last_err = String::new();
    for (via, url) in build_candidate_urls(&manifest_raw_url, mirror_cfg) {
        let mut buf = Vec::new();
        match winhttp_fetch(&url, "application/json", 6_000, 8_000, &mut buf, None, |_, _| {}) {
            Ok(200..=299) => {
                if let Some(outcome) = parse_manifest_json(&buf, via) {
                    return outcome;
                }
            }
            Ok(404) => {
                // 该 Release 未附带 latest.json，直接跳到通道二（GitHub API）
                break;
            }
            Ok(sc) => {
                last_err = format!("{} 返回 HTTP {}", via, sc);
            }
            Err(e) => {
                last_err = format!("{}：{}", via, e);
            }
        }
    }

    // 通道二：回退 GitHub Releases API（兼容未附带 latest.json 的 Release）
    let api_url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    let mut api_candidates: Vec<(String, String)> =
        vec![("GitHub API".to_string(), api_url.clone())];
    let mlow = mirror_cfg.trim().to_lowercase();
    if mlow != "direct" && mlow != "none" && mlow != "off" {
        if !mirror_cfg.trim().is_empty() && mlow != "auto" {
            api_candidates.push((
                "自定义加速源 API".to_string(),
                apply_mirror(mirror_cfg, &api_url),
            ));
        }
        for &(name, prefix) in BUILTIN_MIRRORS {
            api_candidates.push((
                format!("加速源 {} API", name),
                apply_mirror(prefix, &api_url),
            ));
        }
    }

    for (via, url) in api_candidates {
        let mut buf = Vec::new();
        match winhttp_fetch(
            &url,
            "application/vnd.github+json",
            6_000,
            10_000,
            &mut buf,
            None,
            |_, _| {},
        ) {
            Ok(200..=299) => {
                if let Ok(outcome) = parse_github_api_json(&buf, via) {
                    return outcome;
                }
            }
            Ok(404) => {
                return CheckOutcome::Error(format!(
                    "仓库 {} 尚未发布任何 Release（HTTP 404）",
                    repo
                ));
            }
            Ok(403) => {
                last_err = "GitHub API 触发频率限制（HTTP 403）".into();
            }
            Ok(sc) => {
                last_err = format!("{} 返回 HTTP {}", via, sc);
            }
            Err(e) => {
                last_err = format!("{}：{}", via, e);
            }
        }
    }

    CheckOutcome::Error(if last_err.is_empty() {
        "所有加速源与 GitHub 直连均无法访问，请检查网络或手动更换加速源".into()
    } else {
        format!("检查更新失败（{}）", last_err)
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

fn verify_archive_or_exe_header(path: &Path, is_zip: bool) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| format!("无法读取下载文件：{}", e))?;
    let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
    if sz < 512 * 1024 {
        return Err(format!("下载文件异常过小（{} 字节）", sz));
    }
    let mut head = [0u8; 4];
    f.read_exact(&mut head)
        .map_err(|e| format!("读取文件头失败：{}", e))?;
    if is_zip {
        if &head != b"PK\x03\x04" {
            return Err("下载的不是有效 ZIP 压缩包（镜像可能返回了错误页面）".into());
        }
    } else if &head[..2] != b"MZ" {
        return Err("下载的不是有效 EXE 文件（镜像可能返回了错误页面）".into());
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

/// 通过加速源自动轮询下载并就地替换当前可执行文件
pub fn download_and_install(
    info: &ReleaseInfo,
    mirror_cfg: &str,
    cancel: &Arc<AtomicBool>,
    on_event: impl Fn(UpdateEvent),
) -> Result<String, String> {
    let Some(asset_url) = info.asset_url.as_deref() else {
        return Err("该 Release 未附带 Windows 可执行文件或压缩包，请打开发布页手动下载".into());
    };
    let asset_name = info.asset_name.as_deref().unwrap_or("update_asset.exe");
    let is_zip = asset_name.to_lowercase().ends_with(".zip");

    let upd_dir = work_dir().join("updates");
    let _ = fs::create_dir_all(&upd_dir);
    let dl_path = upd_dir.join(format!("download_{}", asset_name));

    let candidates = build_candidate_urls(asset_url, mirror_cfg);
    let mut last_err = String::new();
    let mut succeeded_via = String::new();

    for (via, url) in candidates {
        if cancel.load(Ordering::SeqCst) {
            return Err("已取消下载".into());
        }
        on_event(UpdateEvent::DownloadSource(via.clone()));
        on_event(UpdateEvent::DownloadProg(0, info.asset_size));
        let _ = fs::remove_file(&dl_path);

        let dl_res = (|| -> Result<(), String> {
            let mut f =
                File::create(&dl_path).map_err(|e| format!("创建临时下载文件失败：{}", e))?;
            let status = winhttp_fetch(
                &url,
                "application/octet-stream",
                8_000,
                30_000,
                &mut f,
                Some(cancel.as_ref()),
                |got, total| {
                    let eff_total = if total > 0 { total } else { info.asset_size };
                    on_event(UpdateEvent::DownloadProg(got, eff_total));
                },
            )?;
            if status < 200 || status >= 300 {
                return Err(format!("HTTP {}", status));
            }
            drop(f);
            verify_archive_or_exe_header(&dl_path, is_zip)?;
            if let Some(expected) = &info.asset_sha256 {
                let actual = sha256_file(&dl_path)?;
                if actual != *expected {
                    return Err(format!(
                        "SHA-256 校验不一致（期望 {}…，实际 {}…）",
                        &expected[..12],
                        &actual[..12]
                    ));
                }
            }
            Ok(())
        })();

        match dl_res {
            Ok(()) => {
                succeeded_via = via;
                break;
            }
            Err(e) => {
                let _ = fs::remove_file(&dl_path);
                if cancel.load(Ordering::SeqCst) {
                    return Err("已取消下载".into());
                }
                last_err = format!("{} 失败（{}）", via, e);
            }
        }
    }

    if succeeded_via.is_empty() {
        return Err(format!("所有下载源均失败：{}", last_err));
    }

    on_event(UpdateEvent::Installing);

    let new_exe = if is_zip {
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

    fs::rename(&cur_exe, &backup_exe).map_err(|e| {
        format!(
            "无法替换当前程序（权限不足或被占用：{}）。请手动打开发布页下载更新。",
            e
        )
    })?;

    if let Err(e) = fs::copy(&new_exe, &cur_exe) {
        let _ = fs::rename(&backup_exe, &cur_exe);
        return Err(format!("写入新版本失败（已回滚原程序）：{}", e));
    }

    let _ = fs::remove_file(&dl_path);
    Ok(format!(
        "已通过「{}」更新到 v{}，点击「立即重启」即可使用新版本！",
        succeeded_via, info.version
    ))
}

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
    fn asset_picker_prefers_exe_then_zip_and_ignores_json() {
        let assets = vec![
            serde_json::json!({"name": "latest.json", "browser_download_url": "https://x/j", "size": 300}),
            serde_json::json!({"name": "checksums.sha256", "browser_download_url": "https://x/a", "size": 64}),
            serde_json::json!({"name": "MarkdownBatch_v3.2.zip", "browser_download_url": "https://x/z", "size": 2000}),
            serde_json::json!({"name": "MarkdownBatch.exe", "browser_download_url": "https://x/e", "size": 5000}),
        ];
        let picked = pick_best_asset(&assets).unwrap();
        assert_eq!(picked.0, "MarkdownBatch.exe");
    }

    #[test]
    fn mirror_candidate_order_works() {
        let url = "https://github.com/Warm-H/md-batch-export/releases/download/v3.1.1/app.exe";
        let auto = build_candidate_urls(url, "auto");
        assert!(auto.len() == BUILTIN_MIRRORS.len() + 1);
        assert!(auto[0].1.starts_with("https://ghfast.top/https://github.com/"));
        assert_eq!(auto.last().unwrap().1, url);

        let direct = build_candidate_urls(url, "direct");
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].1, url);

        let custom = build_candidate_urls(url, "https://my.mirror.cn");
        assert_eq!(
            custom[0].1,
            "https://my.mirror.cn/https://github.com/Warm-H/md-batch-export/releases/download/v3.1.1/app.exe"
        );
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            h.finish_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let h2 = Sha256::new();
        assert_eq!(
            h2.finish_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
