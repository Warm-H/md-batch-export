//! 轻量级 Chromium DevTools Protocol (CDP) 客户端。
//! 特性：
//! - 零第三方 WS 依赖，纯标准库 TCP + RFC 6455 WebSocket 帧实现
//! - 支持 `127.0.0.1` / `localhost` / `[::1]` 地址解析
//! - 支持 IPv4 + IPv6 监听端口 PID 核实（准确区分 Typora 与其他 Electron 应用）
//! - 取消感知的短超时读循环，点击“停止”可立即中断等待
use serde_json::{json, Value};
use std::io::{BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone)]
pub struct TargetInfo {
    pub id: String,
    pub title: String,
    pub url: String,
    pub ws_url: String,
}

/// 端口归属结论
#[derive(Debug, Clone)]
pub enum PortOwner {
    Typora(String),
    Other(String),
    Unknown,
}

fn decode_chunked(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let Some(crlf) = rest.find("\r\n") else {
            break;
        };
        let len_hex = rest[..crlf].split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(len_hex, 16) else {
            return body.to_string();
        };
        rest = &rest[crlf + 2..];
        if len == 0 {
            break;
        }
        if rest.len() < len {
            out.push_str(rest);
            break;
        }
        out.push_str(&rest[..len]);
        rest = &rest[len..];
        if let Some(after) = rest.strip_prefix("\r\n") {
            rest = after;
        }
    }
    out
}

pub fn http_get(port: u16, path: &str) -> Option<String> {
    let sock: SocketAddr = format!("127.0.0.1:{}", port).parse().ok()?;
    let mut s = TcpStream::connect_timeout(&sock, Duration::from_millis(1200)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(2000))).ok()?;
    s.set_write_timeout(Some(Duration::from_millis(2000))).ok()?;
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        path, port
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let idx = text.find("\r\n\r\n")?;
    let headers = &text[..idx];
    let body = &text[idx + 4..];
    if headers.to_lowercase().contains("transfer-encoding: chunked") {
        Some(decode_chunked(body))
    } else {
        Some(body.to_string())
    }
}

/// 调试端口是否存活（响应 `/json/version`）
pub fn cdp_alive(port: u16) -> bool {
    http_get(port, "/json/version").is_some()
}

/// 查询 IPv4 LISTEN 端口的进程 PID
fn port_pid_v4(port: u16) -> Option<u32> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    let mut size: u32 = 0;
    let ret = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if (ret != ERROR_INSUFFICIENT_BUFFER && ret != 0) || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let ret = unsafe {
        GetExtendedTcpTable(
            buf.as_mut_ptr() as *mut _,
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != 0 || buf.len() < std::mem::size_of::<MIB_TCPTABLE_OWNER_PID>() {
        return None;
    }
    let table = unsafe { &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID) };
    let n = table.dwNumEntries as usize;
    if n == 0 {
        return None;
    }
    let rows = unsafe { std::slice::from_raw_parts(table.table.as_ptr(), n) };
    rows.iter()
        .find(|r| u16::from_be((r.dwLocalPort & 0xffff) as u16) == port)
        .map(|r| r.dwOwningPid)
}

/// 查询 IPv6 LISTEN 端口的进程 PID（部分 Electron 版本监听 `[::1]`）
fn port_pid_v6(port: u16) -> Option<u32> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6TABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET6;

    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    let mut size: u32 = 0;
    let ret = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET6 as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if (ret != ERROR_INSUFFICIENT_BUFFER && ret != 0) || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let ret = unsafe {
        GetExtendedTcpTable(
            buf.as_mut_ptr() as *mut _,
            &mut size,
            0,
            AF_INET6 as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != 0 || buf.len() < std::mem::size_of::<MIB_TCP6TABLE_OWNER_PID>() {
        return None;
    }
    let table = unsafe { &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID) };
    let n = table.dwNumEntries as usize;
    if n == 0 {
        return None;
    }
    let rows = unsafe { std::slice::from_raw_parts(table.table.as_ptr(), n) };
    rows.iter()
        .find(|r| u16::from_be((r.dwLocalPort & 0xffff) as u16) == port)
        .map(|r| r.dwOwningPid)
}

pub fn port_pid(port: u16) -> Option<u32> {
    port_pid_v4(port).or_else(|| port_pid_v6(port))
}

fn image_name(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return None;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) };
    unsafe { CloseHandle(h) };
    if ok == 0 || len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn exe_of(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .to_lowercase()
}

pub fn port_owner(port: u16) -> PortOwner {
    let has_ty = |s: &str| s.to_lowercase().contains("typora");

    // 1. 优先系统级 TCP 表 PID -> 映像名（硬证据）
    if let Some(pid) = port_pid(port) {
        if let Some(img) = image_name(pid) {
            let exe = exe_of(&img);
            if exe == "typora.exe" {
                return PortOwner::Typora(format!("Typora.exe (PID {})", pid));
            }
            if !exe.is_empty() {
                return PortOwner::Other(format!("{} (PID {})", exe, pid));
            }
        }
    }

    // 2. 回退：查 /json/version 与 /json/list
    let mut desc = String::new();
    if let Some(body) = http_get(port, "/json/version") {
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            let ua = v.get("User-Agent").and_then(|x| x.as_str()).unwrap_or("");
            let br = v.get("Browser").and_then(|x| x.as_str()).unwrap_or("");
            if has_ty(ua) || has_ty(br) {
                return PortOwner::Typora(if ua.is_empty() { br } else { ua }.to_string());
            }
            desc = if !ua.is_empty() { ua } else { br }.to_string();
        }
    }
    let pages = list_pages(port);
    if pages.is_empty() {
        return PortOwner::Unknown;
    }
    if pages.iter().any(|p| has_ty(&p.url) || has_ty(&p.title)) {
        return PortOwner::Typora(if desc.is_empty() {
            "Typora（按页面地址判定）".to_string()
        } else {
            desc
        });
    }
    let sample = pages.first().map(|p| p.url.clone()).unwrap_or_default();
    let text = if desc.is_empty() { sample } else { desc };
    PortOwner::Other(if text.is_empty() { "未知程序".into() } else { text })
}

pub fn list_pages(port: u16) -> Vec<TargetInfo> {
    let Some(body) = http_get(port, "/json/list") else {
        return vec![];
    };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&body) else {
        return vec![];
    };
    arr.into_iter()
        .filter_map(|x| {
            let ws_url = x.get("webSocketDebuggerUrl")?.as_str()?.to_string();
            let id = x
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or(&ws_url)
                .to_string();
            let target_type = x
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("page")
                .to_string();
            // 只连接 page 类型窗口，忽略 background_page / worker / devtools
            if target_type != "page" {
                return None;
            }
            Some(TargetInfo {
                id,
                title: x
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                url: x
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                ws_url,
            })
        })
        .collect()
}

pub struct Cdp {
    reader: BufReader<TcpStream>,
    next_id: u64,
    mask_state: u32,
}

const WS_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

fn encode_ws_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let len = payload.len();
    let mut out = Vec::with_capacity(14 + len);
    out.push(0x80 | opcode);
    let mask_bit = 0x80u8;
    if len < 126 {
        out.push(mask_bit | (len as u8));
    } else if len <= 0xFFFF {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (i, b) in payload.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    out
}

impl Cdp {
    pub fn connect(ws_url: &str) -> Option<Cdp> {
        let rest = ws_url.strip_prefix("ws://")?;
        let (hostport, path) = rest.split_once('/')?;
        let addr = hostport
            .to_socket_addrs()
            .ok()?
            .next()?;
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).ok()?;
        let _ = s.set_nodelay(true);
        let _ = s.set_read_timeout(Some(Duration::from_millis(2000)));
        let _ = s.set_write_timeout(Some(Duration::from_millis(2000)));
        let req = format!(
            "GET /{} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            path, hostport, WS_KEY
        );
        s.write_all(req.as_bytes()).ok()?;

        let mut reader = BufReader::new(s);
        let mut head = Vec::with_capacity(256);
        let mut one = [0u8; 1];
        loop {
            match reader.read(&mut one) {
                Ok(0) => return None,
                Ok(_) => {
                    head.push(one[0]);
                    if head.ends_with(b"\r\n\r\n") {
                        break;
                    }
                    if head.len() > 8192 {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
        let resp = String::from_utf8_lossy(&head);
        if !resp.starts_with("HTTP/1.1 101") {
            return None;
        }
        // 切换为短读超时，配合 call 内的 deadline + cancel 轮询，实现秒级响应停止
        let _ = reader
            .get_mut()
            .set_read_timeout(Some(Duration::from_millis(300)));
        let seed = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0x1234_5678)
            ^ std::process::id();
        Some(Cdp {
            reader,
            next_id: 0,
            mask_state: if seed == 0 { 0x9E37_79B9 } else { seed },
        })
    }

    fn next_mask(&mut self) -> [u8; 4] {
        // xorshift32 生成每帧不同的 mask key（满足 RFC 6455 客户端掩码要求）
        let mut x = self.mask_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.mask_state = x;
        x.to_be_bytes()
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Option<()> {
        let mask = self.next_mask();
        let frame = encode_ws_frame(opcode, payload, mask);
        let w = self.reader.get_mut();
        w.write_all(&frame).ok()?;
        w.flush().ok()?;
        Some(())
    }

    fn read_n(
        &mut self,
        n: usize,
        deadline: Instant,
        cancel: Option<&AtomicBool>,
    ) -> Option<Vec<u8>> {
        let mut buf = vec![0u8; n];
        let mut got = 0usize;
        while got < n {
            if let Some(c) = cancel {
                if c.load(Ordering::SeqCst) {
                    return None;
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            match self.reader.read(&mut buf[got..]) {
                Ok(0) => return None,
                Ok(k) => got += k,
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(_) => return None,
            }
        }
        Some(buf)
    }

    fn read_message(
        &mut self,
        deadline: Instant,
        cancel: Option<&AtomicBool>,
    ) -> Option<(u8, Vec<u8>)> {
        let mut acc: Vec<u8> = Vec::new();
        let mut first_op: Option<u8> = None;
        loop {
            let b0 = self.read_n(2, deadline, cancel)?;
            let fin = b0[0] & 0x80 != 0;
            let op = b0[0] & 0x0F;
            let masked = b0[1] & 0x80 != 0;
            let mut len = (b0[1] & 0x7F) as usize;
            if len == 126 {
                let ext = self.read_n(2, deadline, cancel)?;
                len = u16::from_be_bytes([ext[0], ext[1]]) as usize;
            } else if len == 127 {
                let ext = self.read_n(8, deadline, cancel)?;
                len = u64::from_be_bytes([
                    ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
                ]) as usize;
            }
            let mut mask = [0u8; 4];
            if masked {
                let m = self.read_n(4, deadline, cancel)?;
                mask.copy_from_slice(&m);
            }
            let mut data = if len > 0 {
                self.read_n(len, deadline, cancel)?
            } else {
                Vec::new()
            };
            if masked {
                for (i, b) in data.iter_mut().enumerate() {
                    *b ^= mask[i & 3];
                }
            }
            if op == 0x9 {
                let _ = self.write_frame(0xA, &data);
                continue;
            }
            if op == 0x8 {
                return None;
            }
            if op == 0xA {
                continue;
            }
            if op == 0 {
                acc.extend_from_slice(&data);
                if fin {
                    return Some((first_op.unwrap_or(0x1), acc));
                }
            } else {
                if first_op.is_none() {
                    first_op = Some(op);
                }
                acc.extend_from_slice(&data);
                if fin {
                    return Some((op, acc));
                }
            }
        }
    }

    pub fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Option<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let msg = json!({"id": id, "method": method, "params": params});
        self.write_frame(0x1, msg.to_string().as_bytes())?;
        let deadline = Instant::now() + timeout;
        for _ in 0..2000 {
            let (_op, payload) = self.read_message(deadline, cancel)?;
            let Ok(v) = serde_json::from_slice::<Value>(&payload) else {
                continue;
            };
            if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                if v.get("error").is_some() {
                    return None;
                }
                return Some(v.get("result").cloned().unwrap_or(Value::Null));
            }
        }
        None
    }

    /// 执行一段 JS，按值返回
    pub fn js(&mut self, expr: &str, cancel: Option<&AtomicBool>) -> Option<Value> {
        let r = self.call_with_timeout(
            "Runtime.evaluate",
            json!({"expression": expr, "returnByValue": true, "awaitPromise": true}),
            Duration::from_secs(15),
            cancel,
        )?;
        Some(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_lookup_finds_our_own_listener() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = l.local_addr().unwrap().port();
        let pid = port_pid(port).expect("应当能查到监听该端口的 PID");
        assert_eq!(pid, std::process::id());
        let img = image_name(pid).expect("应当能取到自己的映像路径");
        assert!(img.to_lowercase().ends_with(".exe"), "{}", img);
    }

    #[test]
    fn pid_lookup_reports_nobody_for_closed_port() {
        let port = {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            l.local_addr().unwrap().port()
        };
        assert!(port_pid(port).is_none());
    }

    #[test]
    fn ws_frame_encode_masks_correctly() {
        let payload = b"{\"id\":1,\"method\":\"Runtime.evaluate\"}";
        let mask = [0xAA, 0x55, 0x0F, 0xF0];
        let frame = encode_ws_frame(0x1, payload, mask);
        assert_eq!(frame[0], 0x81);
        assert_eq!(frame[1], 0x80 | (payload.len() as u8));
        assert_eq!(&frame[2..6], &mask);
        let unmasked: Vec<u8> = frame[6..]
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ mask[i & 3])
            .collect();
        assert_eq!(unmasked, payload);
    }

    #[test]
    fn chunked_decoder_works() {
        let raw = "5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(raw), "hello world");
    }
}
