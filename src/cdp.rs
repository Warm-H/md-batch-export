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

pub fn port_owner(port: u16) -> PortOwner {
    let has_ty = |s: &str| s.to_lowercase().contains("typora");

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
