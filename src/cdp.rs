//! 极简 CDP 客户端：HTTP 取 /json/list + 手写 WebSocket 帧。
//! 只跑本机 ws://127.0.0.1，不涉及 TLS，所以不需要任何第三方 WS 库。
use serde_json::{json, Value};
use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub fn http_get(port: u16, path: &str) -> Option<String> {
    let addr = format!("127.0.0.1:{}", port);
    let sock: std::net::SocketAddr = addr.parse().ok()?;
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
    let text = String::from_utf8_lossy(&buf).to_string();
    let idx = text.find("\r\n\r\n")?;
    Some(text[idx + 4..].to_string())
}

/// Typora 是否已经在监听调试端口
pub fn cdp_alive(port: u16) -> bool {
    http_get(port, "/json/version").is_some()
}

/// 端口后面到底是哪个程序？
/// 三种结论：确认是 Typora / 确认是别人 / 看不出来（别乱下结论，按 Typora 处理，保持原行为）
pub enum PortOwner {
    Typora(String),
    Other(String),
    Unknown,
}

/// 谁在监听这个端口？Windows 上可以直接问系统要 PID，比看 User-Agent 靠谱。
/// 只在 IPv4 (AF_INET) 上找 LISTEN 状态的连接，够覆盖 Electron 的 127.0.0.1 绑定。
fn port_pid(port: u16) -> Option<u32> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    const AF_INET: u32 = 2;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    let mut size: u32 = 0;
    let ret = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != ERROR_INSUFFICIENT_BUFFER && ret != 0 {
        return None;
    }
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let ret = unsafe {
        GetExtendedTcpTable(
            buf.as_mut_ptr() as *mut _,
            &mut size,
            0,
            AF_INET,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != 0 {
        return None;
    }
    if buf.len() < std::mem::size_of::<MIB_TCPTABLE_OWNER_PID>() {
        return None;
    }
    let table = unsafe { &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID) };
    let n = table.dwNumEntries as usize;
    if n == 0 {
        return None;
    }
    let rows = unsafe { std::slice::from_raw_parts(table.table.as_ptr(), n) };
    rows.iter()
        // dwLocalPort 的端口号在网络字节序里
        .find(|r| u16::from_be((r.dwLocalPort & 0xffff) as u16) == port)
        .map(|r| r.dwOwningPid)
}

/// PID → 可执行文件全路径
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

    // 一、先问系统：监听这个端口的到底是哪个进程。这是硬证据，
    //    不会再出现"把别的 Electron 认成 Typora 然后杀错人"这种事。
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

    // 二、拿不到 PID（权限/系统调用失败）才退回看 HTTP 自报身份
    let mut desc = String::new();
    if let Some(body) = http_get(port, "/json/version") {
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            let ua = v.get("User-Agent").and_then(|x| x.as_str()).unwrap_or("");
            let br = v.get("Browser").and_then(|x| x.as_str()).unwrap_or("");
            if has_ty(ua) || has_ty(br) {
                let d = if ua.is_empty() { br.to_string() } else { ua.to_string() };
                return PortOwner::Typora(d);
            }
            if !ua.is_empty() {
                desc = ua.to_string();
            } else if !br.is_empty() {
                desc = br.to_string();
            }
        }
    }
    let pages = list_pages(port);
    if pages.is_empty() {
        return PortOwner::Unknown;
    }
    let ty = pages.iter().any(|p| {
        let u = p.get("url").and_then(|x| x.as_str()).unwrap_or("");
        let t = p.get("title").and_then(|x| x.as_str()).unwrap_or("");
        has_ty(u) || has_ty(t)
    });
    if ty {
        return PortOwner::Typora(if desc.is_empty() {
            "Typora（按页面地址判定）".to_string()
        } else {
            desc
        });
    }
    // 有页面、但都不像 Typora：判断是别人家的 Electron
    let sample = pages
        .iter()
        .find_map(|p| p.get("url").and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string();
    let text = if desc.is_empty() { sample } else { desc };
    PortOwner::Other(if text.is_empty() { "未知程序".to_string() } else { text })
}

pub fn is_typora_port(port: u16) -> bool {
    matches!(port_owner(port), PortOwner::Typora(_))
}

/// 列出所有页面（target）
pub fn list_pages(port: u16) -> Vec<Value> {
    let body = match http_get(port, "/json/list") {
        Some(b) => b,
        None => return vec![],
    };
    match serde_json::from_str::<Value>(&body) {
        Ok(Value::Array(v)) => v
            .into_iter()
            .filter(|x| {
                x.get("webSocketDebuggerUrl")
                    .and_then(|u| u.as_str())
                    .is_some()
            })
            .collect(),
        _ => vec![],
    }
}

pub struct Cdp {
    reader: BufReader<TcpStream>,
    next_id: u64,
}

const WS_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

impl Cdp {
    pub fn connect(ws_url: &str) -> Option<Cdp> {
        let rest = ws_url.strip_prefix("ws://")?;
        let (hostport, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => return None,
        };
        let sock: std::net::SocketAddr = hostport.parse().ok()?;
        let mut s = TcpStream::connect_timeout(&sock, Duration::from_millis(1500)).ok()?;
        s.set_nodelay(true).ok();
        s.set_read_timeout(Some(Duration::from_millis(60000))).ok()?;
        let req = format!(
            "GET /{} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            path, hostport, WS_KEY
        );
        s.write_all(req.as_bytes()).ok()?;

        // 读到空行为止（握手响应头）
        let mut reader = BufReader::new(s);
        let mut head = Vec::new();
        let mut one = [0u8; 1];
        loop {
            match reader.read(&mut one) {
                Ok(0) => return None,
                Ok(_) => {
                    head.push(one[0]);
                    if head.len() >= 4 && &head[head.len() - 4..] == b"\r\n\r\n" {
                        break;
                    }
                    if head.len() > 8192 {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
        let resp = String::from_utf8_lossy(&head).to_string();
        if !resp.starts_with("HTTP/1.1 101") {
            return None;
        }
        Some(Cdp {
            reader,
            next_id: 0,
        })
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Option<()> {
        let mut hdr = Vec::with_capacity(14);
        hdr.push(0x80 | opcode);
        let len = payload.len();
        let mask_bit = 0x80u8;
        if len < 126 {
            hdr.push(mask_bit | (len as u8));
        } else if len <= 0xFFFF {
            hdr.push(mask_bit | 126);
            hdr.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            hdr.push(mask_bit | 127);
            hdr.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        hdr.extend_from_slice(&mask);
        let mut body = Vec::with_capacity(len);
        for (i, b) in payload.iter().enumerate() {
            body.push(b ^ mask[i % 4]);
        }
        let w = self.reader.get_mut();
        w.write_all(&hdr).ok()?;
        w.write_all(&body).ok()?;
        w.flush().ok()?;
        Some(())
    }

    fn read_n(&mut self, n: usize) -> Option<Vec<u8>> {
        let mut buf = vec![0u8; n];
        self.reader.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    /// 读一条完整消息（自动拼接分片）；返回 (opcode, payload)
    fn read_message(&mut self) -> Option<(u8, Vec<u8>)> {
        let mut acc: Vec<u8> = Vec::new();
        let mut first_op: Option<u8> = None;
        loop {
            let b0 = self.read_n(2)?;
            let fin = b0[0] & 0x80 != 0;
            let op = b0[0] & 0x0F;
            let masked = b0[1] & 0x80 != 0;
            let mut len = (b0[1] & 0x7F) as usize;
            if len == 126 {
                let ext = self.read_n(2)?;
                len = u16::from_be_bytes([ext[0], ext[1]]) as usize;
            } else if len == 127 {
                let ext = self.read_n(8)?;
                len = u64::from_be_bytes([
                    ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
                ]) as usize;
            }
            let mut mask = [0u8; 4];
            if masked {
                let m = self.read_n(4)?;
                mask.copy_from_slice(&m);
            }
            let mut data = if len > 0 { self.read_n(len)? } else { Vec::new() };
            if masked {
                for (i, b) in data.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            if op == 0x9 {
                // ping -> pong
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

    pub fn call(&mut self, method: &str, params: Value) -> Option<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let msg = json!({"id": id, "method": method, "params": params});
        self.write_frame(0x1, msg.to_string().as_bytes())?;
        for _ in 0..2000 {
            let (_op, payload) = self.read_message()?;
            let v: Value = serde_json::from_slice(&payload).ok()?;
            if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                if v.get("error").is_some() {
                    return None;
                }
                return Some(v.get("result").cloned().unwrap_or(Value::Null));
            }
        }
        None
    }

    /// 执行一段 JS，返回其结果（按值返回）
    pub fn js(&mut self, expr: &str) -> Option<Value> {
        let r = self.call(
            "Runtime.evaluate",
            json!({"expression": expr, "returnByValue": true, "awaitPromise": true}),
        )?;
        Some(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_lookup_finds_our_own_listener() {
        // 自己开一个 127.0.0.1 监听，系统应该能告诉我们是哪个 PID
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = l.local_addr().unwrap().port();
        let pid = port_pid(port).expect("应当能查到监听该端口的 PID");
        assert_eq!(pid, std::process::id());
        let img = image_name(pid).expect("应当能取到自己的映像路径");
        assert!(img.to_lowercase().ends_with(".exe"), "{}", img);
    }

    #[test]
    fn pid_lookup_reports_nobody_for_closed_port() {
        // 拿一个刚释放的端口，不应该有主
        let port = {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            l.local_addr().unwrap().port()
        };
        assert!(port_pid(port).is_none());
    }
}
