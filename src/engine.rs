//! Typora 引擎：配置注入、启停、文档就绪判定、导出。
use crate::cdp::{cdp_alive, list_pages, Cdp};
use serde_json::{json, Value};
use std::fs;
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub type Logger = Arc<dyn Fn(&str) + Send + Sync>;

pub fn now_hm() -> String {
    // 只用来打日志前缀，取本地时间
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let local = crate::util::unix_to_local_hms(secs);
    local
}

#[derive(Debug, Clone)]
pub struct ImageInfo {
    pub stem: String,
    pub broken: Vec<String>,
    pub pending: Vec<String>,
    pub total: u32,
    pub timed_out: bool,
}

impl ImageInfo {
    pub fn message(&self) -> String {
        if self.timed_out && self.broken.is_empty() {
            format!("图片未能全部加载（{} 张卡住，共 {} 张）", self.pending.len(), self.total)
        } else if !self.broken.is_empty() {
            format!("有 {} 张图片不在（共 {} 张）", self.broken.len(), self.total)
        } else {
            format!("图片未能全部加载（共 {} 张）", self.total)
        }
    }
    pub fn detail(&self) -> Vec<String> {
        let mut v = vec![];
        for x in &self.broken {
            v.push(format!("缺：{}", x));
        }
        for x in &self.pending {
            v.push(format!("卡住未加载：{}", x));
        }
        v
    }
}

#[derive(Debug, Clone)]
pub enum EngineError {
    Msg(String),
    Image(ImageInfo),
}

impl EngineError {
    pub fn text(&self) -> String {
        match self {
            EngineError::Msg(s) => s.clone(),
            EngineError::Image(i) => format!("{}：{}", i.stem, i.message()),
        }
    }
}

pub type EResult<T> = Result<T, EngineError>;

// ---------------- 配置 ----------------
pub fn conf_path() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    PathBuf::from(appdata).join("Typora").join("conf").join("conf.user.json")
}

fn strip_jsonc(s: &str) -> String {
    let b: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '/' {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    // 去掉数组/对象里的尾逗号
    let mut res = String::with_capacity(out.len());
    let chars: Vec<char> = out.chars().collect();
    let mut k = 0;
    let mut in_s = false;
    let mut e2 = false;
    while k < chars.len() {
        let c = chars[k];
        if in_s {
            res.push(c);
            if e2 {
                e2 = false;
            } else if c == '\\' {
                e2 = true;
            } else if c == '"' {
                in_s = false;
            }
            k += 1;
            continue;
        }
        if c == '"' {
            in_s = true;
            res.push(c);
            k += 1;
            continue;
        }
        if c == ',' {
            let mut j = k + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == ']' || chars[j] == '}') {
                k += 1;
                continue;
            }
        }
        res.push(c);
        k += 1;
    }
    res
}

/// 找到 "flags" 键对应数组的 [起, 止) 字节区间
fn flags_span(text: &str) -> Option<(usize, usize)> {
    let key = "\"flags\"";
    let mut from = 0usize;
    let (kpos, after) = loop {
        let p = text[from..].find(key)? + from;
        let mut j = p + key.len();
        let bs = text.as_bytes();
        while j < bs.len() && (bs[j] as char).is_whitespace() {
            j += 1;
        }
        if bs.get(j) == Some(&b':') {
            break (p, j);
        }
        from = p + key.len();
    };
    let _ = kpos;
    let bs = text.as_bytes();
    let mut j = after + 1;
    while j < bs.len() && (bs[j] as char).is_whitespace() {
        j += 1;
    }
    if bs.get(j) != Some(&b'[') {
        return None;
    }
    let start = j;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut k = j;
    while k < bs.len() {
        let c = bs[k] as char;
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
        } else if c == '[' {
            depth += 1;
        } else if c == ']' {
            depth -= 1;
            if depth == 0 {
                return Some((start, k + 1));
            }
        }
        k += 1;
    }
    None
}

pub fn read_conf_flags(text: &str) -> Vec<Value> {
    match flags_span(text) {
        Some((a, b)) => {
            let raw = strip_jsonc(&text[a..b]);
            serde_json::from_str::<Vec<Value>>(&raw).unwrap_or_default()
        }
        None => vec![],
    }
}

// ---------------- 调试端口注入（用完还原） ----------------
const FLAG_NAME: &str = "remote-debugging-port";

/// 旁注文件：记录"这一项原本是什么"，退出或下次启动时按它还原。
/// 内容为原端口值；`ABSENT` 表示原本没有这一项。
fn orig_sidecar() -> PathBuf {
    let mut s = conf_path().into_os_string();
    s.push(".typora-rust-orig");
    PathBuf::from(s)
}

fn flag_index(flags: &[Value]) -> Option<usize> {
    flags
        .iter()
        .position(|f| f.get(0).and_then(|x| x.as_str()) == Some(FLAG_NAME))
}

fn flag_value(flags: &[Value]) -> String {
    flag_index(flags)
        .and_then(|i| flags[i].get(1).and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string()
}

/// flags 数组里那一项自己的 `[ ... ]` 文本范围（不含前后逗号）
fn entry_span(text: &str, a: usize, b: usize) -> Option<(usize, usize)> {
    let p = text[a..b].find(&format!("\"{}\"", FLAG_NAME))? + a;
    let start = text[..p].rfind('[')?;
    if start < a {
        return None;
    }
    let bs = text.as_bytes();
    let (mut depth, mut in_str, mut esc) = (0i32, false, false);
    for k in start..b {
        let c = bs[k] as char;
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
        } else if c == '[' {
            depth += 1;
        } else if c == ']' {
            depth -= 1;
            if depth == 0 {
                return Some((start, k + 1));
            }
        }
    }
    None
}

/// 只动这一项的文本级改动，其余字节（含 JSONC 注释）原样保留。
/// `port = None` 表示把这一项删掉。
fn patch_flag(text: &str, port: Option<&str>) -> Option<String> {
    let (a, b) = flags_span(text)?;
    let entry = entry_span(text, a, b);
    match (entry, port) {
        (Some((s, e)), None) => {
            let bs = text.as_bytes();
            let (mut ds, mut de) = (s, e);
            // 优先吞掉前面的逗号；是第一项就吞后面的逗号
            let mut i = s;
            while i > a && (bs[i - 1] as char).is_whitespace() {
                i -= 1;
            }
            if i > a && bs[i - 1] == b',' {
                ds = i - 1;
            } else {
                let mut j = e;
                while j < b && (bs[j] as char).is_whitespace() {
                    j += 1;
                }
                if j < b && bs[j] == b',' {
                    de = j + 1;
                }
            }
            Some(format!("{}{}", &text[..ds], &text[de..]))
        }
        (Some((s, e)), Some(p)) => {
            let seg = &text[s..e];
            let q1 = seg.find('"')?;
            let q2 = seg[q1 + 1..].find('"')? + q1 + 1; // 名字的收尾引号
            let q3 = seg[q2 + 1..].find('"')? + q2 + 1; // 值的起始引号
            let q4 = seg[q3 + 1..].find('"')? + q3 + 1; // 值的收尾引号
            // 名字与值之间只能是空白和逗号，否则说明结构不常见，交给回退分支
            if !seg[q2 + 1..q3].chars().all(|c| c.is_whitespace() || c == ',') {
                return None;
            }
            Some(format!("{}\"{}\"{}", &text[..s + q3 + 1], p, &text[s + q4..]))
        }
        (None, None) => Some(text.to_string()),
        (None, Some(p)) => {
            let bs = text.as_bytes();
            let close = b - 1;
            let mut k = close;
            while k > a + 1 && (bs[k - 1] as char).is_whitespace() {
                k -= 1;
            }
            if k == a + 1 {
                Some(format!(
                    "{}[\"{}\", \"{}\"]{}",
                    &text[..a + 1],
                    FLAG_NAME,
                    p,
                    &text[a + 1..]
                ))
            } else {
                let sep = if bs[k - 1] == b',' { "" } else { "," };
                Some(format!(
                    "{}{}[\"{}\", \"{}\"]{}",
                    &text[..k],
                    sep,
                    FLAG_NAME,
                    p,
                    &text[k..]
                ))
            }
        }
    }
}

/// 备份只有几 KB，但别无限堆：只留最近 3 份
fn prune_backups(dir: &Path) {
    let mut items: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().starts_with("conf.user.json.bak-typora-rust-"))
                    .unwrap_or(false)
            })
            .collect(),
        Err(_) => return,
    };
    if items.len() <= 3 {
        return;
    }
    items.sort(); // 文件名里带时间戳，字典序＝时间序
    for p in items.into_iter().rev().skip(3) {
        let _ = fs::remove_file(p);
    }
}

/// 临时把 remote-debugging-port 写进配置——实测 Typora 不认命令行开关，只有这一条路。
/// 改动前记录原值、做唯一命名备份，退出时用 [`restore_debug_flag`] 还原。
/// 返回 (是否改动, 说明)
pub fn ensure_debug_flag(port: u16) -> (bool, String) {
    let p = conf_path();
    if !p.exists() {
        return (false, format!("未找到配置文件：{}", p.display()));
    }
    let text = match fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) => return (false, format!("读取配置失败：{}", e)),
    };
    if flags_span(&text).is_none() {
        return (
            false,
            format!("配置里没有 flags 字段，请手动加入：{}", p.display()),
        );
    }
    let flags = read_conf_flags(&text);
    let need = port.to_string();
    let cur = flag_value(&flags);
    if cur == need {
        return (false, format!("配置已包含调试端口 {}", port));
    }
    let sc = orig_sidecar();
    if !sc.exists() {
        let orig = if cur.is_empty() {
            "ABSENT".to_string()
        } else {
            cur.clone()
        };
        if let Err(e) = fs::write(&sc, orig.as_bytes()) {
            return (
                false,
                format!("无法记录原配置（{}），已放弃改动配置", e),
            );
        }
    }
    let bak = p.with_extension(format!("json.bak-typora-rust-{}", crate::util::now_stamp()));
    let _ = fs::copy(&p, &bak);
    prune_backups(p.parent().unwrap_or(Path::new(".")));
    let out = patch_flag(&text, Some(&need)).unwrap_or_else(|| {
        // 兜底：结构太怪就整体重写 flags 数组（会丢这一小段里的注释）
        let mut f2: Vec<Value> = flags.clone();
        match flag_index(&f2) {
            Some(i) => f2[i] = json!([FLAG_NAME, need]),
            None => f2.push(json!([FLAG_NAME, need])),
        }
        let (a, b) = flags_span(&text).unwrap_or((0, 0));
        let new_txt = serde_json::to_string(&f2).unwrap_or_else(|_| "[]".into());
        format!("{}{}{}", &text[..a], new_txt, &text[b..])
    });
    if let Err(e) = crate::util::atomic_write(&p, out.as_bytes()) {
        return (false, format!("写入配置失败：{}", e));
    }
    (
        true,
        format!(
            "已临时写入调试端口 {}（退出时还原，备份 {}）",
            port,
            bak.file_name()
                .map(|x| x.to_string_lossy().to_string())
                .unwrap_or_default()
        ),
    )
}

/// 配置里本来就写着的调试端口（用户自己设过就沿用，不来回改）。
pub fn conf_debug_port() -> Option<u16> {
    let text = fs::read_to_string(conf_path()).ok()?;
    let v = flag_value(&read_conf_flags(&text));
    v.parse::<u16>().ok().filter(|p| *p > 1024)
}

/// 旧版本（2.0.0）会把 9222 永久写进配置且从不还原。这里做一次性清理：
/// 只认"原值就是 9222 且没有旁注文件"这种情况——那基本只能是本工具留下的。
pub fn cleanup_legacy_injection() -> Option<String> {
    if orig_sidecar().exists() {
        return None; // 有旁注说明是新版本注入的，交给 restore_debug_flag
    }
    let p = conf_path();
    let text = fs::read_to_string(&p).ok()?;
    let flags = read_conf_flags(&text);
    if flag_value(&flags) != "9222" {
        return None;
    }
    let out = patch_flag(&text, None)?;
    if out == text {
        return None;
    }
    let bak = p.with_extension(format!("json.bak-typora-rust-{}", crate::util::now_stamp()));
    let _ = fs::copy(&p, &bak);
    prune_backups(p.parent().unwrap_or(Path::new(".")));
    crate::util::atomic_write(&p, out.as_bytes()).ok()?;
    Some("检测到旧版本常驻在 Typora 配置里的调试端口 9222，已移除（如需保留请自行加回）".into())
}

/// 把配置还原成注入前的样子。没有旁注文件就什么都不做（说明没改过配置）。
pub fn restore_debug_flag() -> Option<String> {
    let sc = orig_sidecar();
    let orig = fs::read_to_string(&sc).ok()?.trim().to_string();
    let p = conf_path();
    let mut msg = String::new();
    if let Ok(text) = fs::read_to_string(&p) {
        let want = if orig.is_empty() || orig == "ABSENT" {
            None
        } else {
            Some(orig.as_str())
        };
        if let Some(out) = patch_flag(&text, want) {
            if out != text {
                if let Err(e) = crate::util::atomic_write(&p, out.as_bytes()) {
                    // 写不进去就留着旁注，下次再试
                    return Some(format!("还原 Typora 配置失败：{}", e));
                }
                msg = if want.is_none() {
                    "已从 Typora 配置里移除临时调试端口".into()
                } else {
                    format!("已把 Typora 配置的调试端口还原为 {}", orig)
                };
            }
        }
    }
    let _ = fs::remove_file(&sc);
    Some(if msg.is_empty() {
        "Typora 配置无需还原".into()
    } else {
        msg
    })
}

// ---------------- 环境 ----------------
pub fn find_typora() -> String {
    let mut cands: Vec<String> = vec![
        r"D:\Program Files\Typora\Typora.exe".into(),
        r"C:\Program Files\Typora\Typora.exe".into(),
        r"C:\Program Files (x86)\Typora\Typora.exe".into(),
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
    String::new()
}

pub fn typora_running() -> bool {
    let out = Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq Typora.exe", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains("Typora.exe"),
        Err(_) => false,
    }
}

/// 关 Typora 分两步：先 `taskkill`（不带 /F，等于给窗口发 WM_CLOSE，让 Typora 自己
/// 处理未保存的改动），等 8 秒还不退才（且仅当 force）强杀。
/// 强杀会丢掉用户没保存的编辑，所以日志里必须说清楚。
pub fn kill_typora(force: bool, log: &Logger) {
    if !typora_running() {
        log("Typora 未在运行");
        return;
    }
    let mut c = Command::new("taskkill");
    c.args(["/IM", "Typora.exe"]);
    c.creation_flags(CREATE_NO_WINDOW);
    let _ = c.output();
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
    let mut c = Command::new("taskkill");
    c.args(["/IM", "Typora.exe", "/F"]);
    c.creation_flags(CREATE_NO_WINDOW);
    let _ = c.output();
    for _ in 0..30 {
        if !typora_running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    log("Typora 已强制结束");
}

/// 挑一个调试端口：9222 上已经是 Typora（或看不出来是谁）就复用，
/// 确认被别的程序占着才换一个空闲端口。
/// 注意：端口靠 PID + 映像名核实（见 `cdp::port_owner`），不是靠猜。
pub fn prepare_port() -> u16 {
    // 9222 上是 Typora（或者看不出来是谁）就复用；确认是别的程序才换端口
    if !matches!(crate::cdp::port_owner(9222), crate::cdp::PortOwner::Other(_)) {
        return 9222;
    }
    for p in 9222u16..9241 {
        if TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
    9222
}

// ---------------- 就绪判定 ----------------
const STATE_JS: &str = r#"(function(){try{
 var w=document.getElementById('write');
 if(!w) return {ok:false,reason:'no-write'};
 var imgs=w.querySelectorAll('img'), ok=0, pend=0, nb=0, bad=[], pendSrc=[];
 for(var i=0;i<imgs.length;i++){
   var im=imgs[i], src=im.getAttribute('src')||'';
   if(!im.complete){pend++; if(pendSrc.length<6) pendSrc.push(src);}
   else if(im.naturalWidth>0){ok++;}
   else {nb++; if(bad.length<6) bad.push(src);}
 }
 var r={ok:true,
   name:(typeof File.getSuggestedFileName==='function'?File.getSuggestedFileName():''),
   loading:(typeof File.isFileLoading==='function')?!!File.isFileLoading():false,
   kids:w.children.length,imgs:imgs.length,imgsDone:ok,
   imgsPending:pend,imgsBroken:nb,badSrc:bad,pendSrc:pendSrc};
 r.ready=!r.loading&&r.kids>0&&r.imgsPending===0;
 r.readyStrict=r.ready&&r.imgsBroken===0;
 return r;
}catch(e){return {ok:false,reason:String(e)}}})()"#;

#[derive(Debug, Clone, Default)]
pub struct State {
    pub ok: bool,
    pub name: String,
    pub loading: bool,
    pub kids: u32,
    pub imgs: u32,
    pub pending: u32,
    pub broken: u32,
    pub bad: Vec<String>,
    pub pend_src: Vec<String>,
    pub ready: bool,
    pub ready_strict: bool,
}

fn parse_state(v: &Value) -> State {
    let gs = |k: &str| -> String {
        v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
    };
    let gu = |k: &str| -> u32 { v.get(k).and_then(|x| x.as_u64()).unwrap_or(0) as u32 };
    let gb = |k: &str| -> bool { v.get(k).and_then(|x| x.as_bool()).unwrap_or(false) };
    let arr = |k: &str| -> Vec<String> {
        v.get(k)
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .map(|s| s.as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    State {
        ok: gb("ok"),
        name: gs("name"),
        loading: gb("loading"),
        kids: gu("kids"),
        imgs: gu("imgs"),
        pending: gu("imgsPending"),
        broken: gu("imgsBroken"),
        bad: arr("badSrc"),
        pend_src: arr("pendSrc"),
        ready: gb("ready"),
        ready_strict: gb("readyStrict"),
    }
}

// ---------------- 校验 ----------------
pub fn check_pdf(path: &Path, md_size: u64) -> (bool, String) {
    let (sz, head) = match fs::read(path) {
        Ok(b) => (b.len() as u64, b.into_iter().take(8).collect::<Vec<u8>>()),
        Err(e) => return (false, format!("读取失败：{}", e)),
    };
    if !head.starts_with(b"%PDF") {
        return (false, "不是有效 PDF".into());
    }
    if sz < 1600 && md_size >= 300 {
        return (false, format!("疑似空白页（仅 {} 字节）", sz));
    }
    (true, format!("{} KB", std::cmp::max(1, sz / 1024)))
}

pub fn check_html(path: &Path, md_size: u64) -> (bool, String) {
    let data = match fs::read(path) {
        Ok(b) => b,
        Err(e) => return (false, format!("读取失败：{}", e)),
    };
    let sz = data.len() as u64;
    if sz < 300 {
        return (false, format!("文件过小（{} 字节）", sz));
    }
    let head: String = String::from_utf8_lossy(&data[..std::cmp::min(300, data.len())])
        .to_lowercase();
    if !head.contains("<!doctype html") && !head.contains("<html") {
        return (false, "内容不是 HTML".into());
    }
    if sz < 800 && md_size >= 300 {
        return (false, format!("疑似空导出（{} 字节）", sz));
    }
    (true, format!("{} KB", std::cmp::max(1, sz / 1024)))
}

pub fn check_pdf_path(path: &Path, md_size: u64) -> (bool, String) {
    check_pdf(path, md_size)
}

// ---------------- 引擎 ----------------
pub struct Engine {
    pub typora: PathBuf,
    pub port: u16,
    pub strict: bool,
    pub cancel: Arc<AtomicBool>,
    pub log: Logger,
    sessions: Vec<Cdp>,
    main: Option<usize>,
    allow_kill: bool,
    /// 这个 Typora 实例是不是本程序拉起来的（不是就不去关它）
    owns: bool,
}

impl Engine {
    pub fn new(typora: &str, port: u16, strict: bool, cancel: Arc<AtomicBool>, log: Logger) -> Engine {
        Engine {
            typora: PathBuf::from(typora),
            port,
            strict,
            cancel,
            log,
            sessions: vec![],
            main: None,
            allow_kill: false,
            owns: false,
        }
    }

    /// 是否允许关闭"不是本程序启动的" Typora 实例。
    /// 默认不允许，免得把用户手头没保存的文档一起关掉。
    pub fn set_allow_kill(&mut self, v: bool) {
        self.allow_kill = v;
    }

    fn say(&self, m: &str) {
        (self.log)(m);
    }

    fn attach_all(&mut self) {
        let pages = list_pages(self.port);
        for p in pages {
            let url = p
                .get("webSocketDebuggerUrl")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if url.is_empty() {
                continue;
            }
            if let Some(c) = Cdp::connect(url) {
                self.sessions.push(c);
            }
        }
    }

    fn state_of(&mut self, i: usize) -> Option<State> {
        let c = self.sessions.get_mut(i)?;
        let v = c.js(STATE_JS)?;
        Some(parse_state(&v))
    }

    pub fn ensure_typora(&mut self) -> EResult<()> {
        if cdp_alive(self.port) {
            match crate::cdp::port_owner(self.port) {
                crate::cdp::PortOwner::Other(who) => {
                    return Err(EngineError::Msg(format!(
                        "端口 {} 被别的程序占用了（{}），请先关掉它再试",
                        self.port,
                        clip(&who, 80)
                    )))
                }
                crate::cdp::PortOwner::Typora(info) => {
                    self.say(&format!(
                        "复用已开启调试端口的 Typora（{}）· {}",
                        self.port,
                        clip(&info, 90)
                    ));
                }
                crate::cdp::PortOwner::Unknown => self.say(&format!("复用调试端口 {}", self.port)),
            }
            return Ok(());
        }
        if typora_running() {
            if !self.allow_kill {
                return Err(EngineError::Msg(
                    "Typora 正在运行但没开调试端口。为避免关掉你正在编辑的文档，请先自己退出 Typora，\
                     或在界面上允许「自动关闭 Typora」后再开始"
                        .into(),
                ));
            }
            self.say("检测到 Typora 正在运行但未开启调试端口，正在重启…");
            kill_typora(false, &self.log);
        }
        if !self.typora.is_file() {
            return Err(EngineError::Msg(format!(
                "Typora 路径无效：{}",
                self.typora.display()
            )));
        }
        Ok(())
    }

    fn spawn_typora(&self, md: &str) -> std::io::Result<()> {
        // 注意：实测 Typora 不认命令行里的 --remote-debugging-port（传了也不开端口），
        // 所以端口只能走 conf.user.json；注入与还原见 ensure_debug_flag / restore_debug_flag。
        let mut cmd = Command::new(&self.typora);
        cmd.arg(md);
        cmd.env_remove("ELECTRON_RUN_AS_NODE");
        cmd.env_remove("ELECTRON_NO_ATTACH_CONSOLE");
        // 别让 Electron 的调试输出混进我们的日志/控制台
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.spawn().map(|_| ())
    }

    pub fn start(&mut self, md: &str) -> EResult<()> {
        let stem = stem_of(md);
        // 刚停止/被杀掉的实例可能还挂着，先把没开调试端口的残留清干净。
        // 但只有"允许关闭"时才动手（那说明界面上已经确认过，或这个实例是本程序起的）。
        if typora_running() && !cdp_alive(self.port) {
            if !self.allow_kill {
                return Err(EngineError::Msg(
                    "Typora 正在运行但没开调试端口，需要先退出它（未保存的内容请先保存）".into(),
                ));
            }
            self.say("检测到残留的 Typora（未开调试端口），先请它正常退出");
            kill_typora(false, &self.log);
        }
        if let Err(e) = self.spawn_typora(md) {
            return Err(EngineError::Msg(format!("启动 Typora 失败：{}", e)));
        }
        // 从这一刻起，Typora 是本程序拉起来的，后续可以放心关掉重启
        self.allow_kill = true;
        self.owns = true;
        let t0 = Instant::now();
        let mut respawned = false;
        while t0.elapsed() < Duration::from_secs(90) {
            if self.cancel.load(Ordering::SeqCst) {
                return Err(EngineError::Msg("已取消".into()));
            }
            if cdp_alive(self.port) {
                return self.wait_ready(&stem);
            }
            // 20 秒还没起来：多半是被上一个实例吞掉了，清干净重试一次
            if !respawned && t0.elapsed() > Duration::from_secs(20) {
                respawned = true;
                self.say("Typora 未在 20 秒内开启调试端口，清理后重试启动…");
                if typora_running() {
                    kill_typora(true, &self.log);
                }
                if let Err(e) = self.spawn_typora(md) {
                    return Err(EngineError::Msg(format!("启动 Typora 失败：{}", e)));
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        Err(EngineError::Msg(format!(
            "Typora 启动后调试端口未就绪，请检查配置文件：{}",
            conf_path().display()
        )))
    }

    pub fn open(&mut self, md: &str) -> EResult<()> {
        let stem = stem_of(md);
        if self.main.is_none() {
            return self.start(md);
        }
        let ok = {
            let idx = self.main.unwrap();
            let c = match self.sessions.get_mut(idx) {
                Some(c) => c,
                None => {
                    self.sessions.clear();
                    self.main = None;
                    return self.start(md);
                }
            };
            c.js(&format!(
                "ClientCommand.openWithPath({});'fired'",
                serde_json::to_string(md).unwrap_or_default()
            ))
            .is_some()
        };
        if !ok {
            self.sessions.clear();
            self.main = None;
            return self.start(md);
        }
        self.wait_ready(&stem)?;
        self.close_extras(&stem);
        Ok(())
    }

    fn close_extras(&mut self, keep: &str) {
        let mut keep_idx = self.main;
        for i in 0..self.sessions.len() {
            if Some(i) == keep_idx {
                continue;
            }
            let name = match self.state_of(i) {
                Some(s) => s.name,
                None => continue,
            };
            if name != keep {
                if let Some(c) = self.sessions.get_mut(i) {
                    let _ = c.js("ClientCommand.close();'x'");
                }
                if let Some(m) = keep_idx {
                    if i < m {
                        keep_idx = Some(m - 1);
                    }
                }
                self.sessions.remove(i);
                break;
            }
        }
        self.main = keep_idx;
    }

    fn warn_imgs(&self, stem: &str, st: &State) {
        if st.broken > 0 {
            (self.log)(&format!(
                "  ⚠ 文档「{}」有 {} 张图片不在（共 {} 张）—— 图片不在，请检查文档",
                stem, st.broken, st.imgs
            ));
        }
        if st.pending > 0 {
            (self.log)(&format!(
                "  ⚠ 文档「{}」有 {} 张图片未能加载（共 {} 张）—— 请检查文档里的图片引用或网络",
                stem, st.pending, st.imgs
            ));
        }
        for s in st.bad.iter().take(5) {
            (self.log)(&format!("      缺：{}", clip(s, 220)));
        }
        for s in st.pend_src.iter().take(3) {
            (self.log)(&format!("      慢：{}", clip(s, 220)));
        }
    }

    pub fn wait_ready(&mut self, stem: &str) -> EResult<()> {
        let timeout = Duration::from_secs(50);
        let img_wait = Duration::from_secs(20);
        let soft = Duration::from_secs(15);
        let t0 = Instant::now();
        let mut base: Option<(usize, State)> = None;
        self.attach_all();
        while t0.elapsed() < timeout {
            if self.cancel.load(Ordering::SeqCst) {
                return Err(EngineError::Msg("已取消".into()));
            }
            let n = self.sessions.len();
            let mut hit: Option<usize> = None;
            for i in 0..n {
                let st = match self.state_of(i) {
                    Some(s) => s,
                    None => continue,
                };
                if !st.ok || st.name != stem || st.loading || st.kids == 0 {
                    continue;
                }
                base = Some((i, st.clone()));
                if self.strict && st.broken > 0 {
                    std::thread::sleep(Duration::from_millis(250));
                    if let Some(st2) = self.state_of(i) {
                        if st2.ok && st2.name == stem && st2.broken > 0 {
                            self.main = Some(i);
                            self.warn_imgs(stem, &st2);
                            return Err(EngineError::Image(ImageInfo {
                                stem: stem.to_string(),
                                broken: st2.bad.clone(),
                                pending: st2.pend_src.clone(),
                                total: st2.imgs,
                                timed_out: false,
                            }));
                        }
                    }
                    continue;
                }
                let want = if self.strict { st.ready_strict } else { st.ready };
                if want {
                    std::thread::sleep(Duration::from_millis(200));
                    if let Some(st2) = self.state_of(i) {
                        let ok2 = if self.strict {
                            st2.ready_strict
                        } else {
                            st2.ready
                        };
                        if st2.ok && st2.name == stem && ok2 {
                            hit = Some(i);
                            break;
                        }
                    }
                }
            }
            if let Some(i) = hit {
                self.main = Some(i);
                if let Some(st) = self.state_of(i) {
                    self.warn_imgs(stem, &st);
                }
                return Ok(());
            }
            if let Some((i, st)) = base.clone() {
                if self.strict {
                    if t0.elapsed() >= img_wait {
                        self.main = Some(i);
                        self.warn_imgs(stem, &st);
                        return Err(EngineError::Image(ImageInfo {
                            stem: stem.to_string(),
                            broken: st.bad.clone(),
                            pending: st.pend_src.clone(),
                            total: st.imgs,
                            timed_out: true,
                        }));
                    }
                } else if t0.elapsed() >= soft {
                    self.main = Some(i);
                    self.warn_imgs(stem, &st);
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if let Some((i, st)) = base {
            self.main = Some(i);
            self.warn_imgs(stem, &st);
            if self.strict {
                return Err(EngineError::Image(ImageInfo {
                    stem: stem.to_string(),
                    broken: st.bad.clone(),
                    pending: st.pend_src.clone(),
                    total: st.imgs,
                    timed_out: true,
                }));
            }
            return Ok(());
        }
        Err(EngineError::Msg(format!("文档未能就绪：{}", stem)))
    }

    pub fn shutdown(&mut self) {
        if self.owns {
            for c in self.sessions.iter_mut() {
                let _ = c.js("ClientCommand.close();'x'");
            }
        }
        self.sessions.clear();
        self.main = None;
        if !self.owns {
            // 复用用户自己开着的 Typora 时，只断开连接，不替人家关窗口
            // （里面有他没保存的东西，关掉就是事故）
            if cdp_alive(self.port) {
                self.say("Typora 是你自己开着的，保留原样不动");
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(800));
        // 只请求正常退出：万一用户在里面改了东西，留给它自己弹保存框
        kill_typora(false, &self.log);
    }

    fn fire(&mut self, kind: &str, target: &str) -> EResult<()> {
        let expr = format!(
            "(function(){{try{{File.option.noWarningForExportOverwrite=true;\
             ClientCommand.export({{type:'{}',path:{},overwrite:true}});return 'fired'}}\
             catch(e){{return 'ERR '+e}}}})()",
            kind,
            serde_json::to_string(target).unwrap_or_default()
        );
        let idx = match self.main {
            Some(i) => i,
            None => return Err(EngineError::Msg("没有可用的 Typora 会话".into())),
        };
        let r = match self.sessions.get_mut(idx) {
            Some(c) => c.js(&expr),
            None => None,
        };
        let s = r.and_then(|v| v.as_str().map(|x| x.to_string())).unwrap_or_default();
        if s != "fired" {
            return Err(EngineError::Msg(format!("导出调用失败：{}", s)));
        }
        Ok(())
    }

    /// 等文件写稳（mtime 变化 + 大小连续 3 次不变）。
    /// 返回 (大小, 说明)。说明非空表示是提前放弃的，附原因。
    fn wait_file(
        &mut self,
        path: &Path,
        prev: (Option<SystemTime>, u64),
        timeout: Duration,
    ) -> (Option<u64>, String) {
        let t0 = Instant::now();
        let mut last: i64 = -1;
        let mut stable = 0;
        // 卡死探测：文件迟迟不出现、而文档又已经"闲着"（没在加载、图片也不在等），
        // 十有八九是 Typora 弹了对话框（试用提示、文件被外部修改等），早点收手别白等 200 秒
        let mut probe_at = Instant::now();
        let mut idle = 0usize;
        while t0.elapsed() < timeout {
            if self.cancel.load(Ordering::SeqCst) {
                return (None, "已取消".into());
            }
            let (mt, sz) = match fs::metadata(path) {
                Ok(m) => (m.modified().ok(), m.len()),
                Err(_) => (None, 0),
            };
            let fresh = mt.is_some() && (prev.0.is_none() || mt != prev.0);
            if fresh && sz > 0 && sz as i64 == last {
                stable += 1;
                if stable >= 3 {
                    return (Some(sz), String::new());
                }
            } else {
                stable = 0;
            }
            last = if fresh { sz as i64 } else { -1 };

            if t0.elapsed() > Duration::from_secs(25)
                && probe_at.elapsed() > Duration::from_secs(3)
                && !fresh
            {
                probe_at = Instant::now();
                let mut busy = true;
                if let Some(idx) = self.main {
                    if let Some(st) = self.state_of(idx) {
                        // 文档已加载完、图片不在等待 → 正常导出早该出文件了
                        busy = st.loading || st.pending > 0 || st.kids == 0;
                    }
                }
                idle = if busy { 0 } else { idle + 1 };
                if idle >= 3 {
                    return (
                        None,
                        "导出迟迟没开始，疑似 Typora 弹了对话框（试用提示 / 文件被外部修改等），已跳过".into(),
                    );
                }
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        (None, String::new())
    }

    pub fn export(&mut self, md: &str, kinds: &[&str]) -> Vec<(String, bool, String, u64)> {
        let md_size = fs::metadata(md).map(|m| m.len()).unwrap_or(0);
        let base = Path::new(md).with_extension("");
        let mut out = vec![];
        for kind in kinds {
            let target = PathBuf::from(format!("{}.{}", base.display(), kind));
            let prev = match fs::metadata(&target) {
                Ok(m) => (m.modified().ok(), m.len()),
                Err(_) => (None, 0),
            };
            let mut ok = false;
            let mut note = String::new();
            let mut size = 0u64;
            let mut prev2 = prev;
            for attempt in 0..2 {
                let fired = self.fire(kind, &target.to_string_lossy());
                if let Err(e) = fired {
                    note = e.text();
                    break;
                }
                let got = self.wait_file(&target, prev2, Duration::from_secs(200));
                match got.0 {
                    None => {
                        note = if got.1.is_empty() {
                            "文件未生成".to_string()
                        } else {
                            got.1
                        };
                    }
                    Some(_) => {
                        let (o, n) = if *kind == "pdf" {
                            check_pdf(&target, md_size)
                        } else {
                            check_html(&target, md_size)
                        };
                        ok = o;
                        note = n;
                        size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                    }
                }
                if ok {
                    break;
                }
                // 疑似对话框/卡死：重试也没用，直接交回上层（连续失败会触发重启 Typora）
                if note.starts_with("疑似") || note == "已取消" {
                    break;
                }
                std::thread::sleep(Duration::from_millis(900));
                prev2 = if attempt == 0 {
                    (None, 0)
                } else {
                    match fs::metadata(&target) {
                        Ok(m) => (m.modified().ok(), m.len()),
                        Err(_) => (None, 0),
                    }
                };
            }
            out.push((kind.to_string(), ok, note, size));
        }
        out
    }
}

pub fn stem_of(md: &str) -> String {
    Path::new(md)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

pub fn clip(s: &str, n: usize) -> String {
    let ch: Vec<char> = s.chars().collect();
    if ch.len() <= n {
        return s.to_string();
    }
    let tail: String = ch[ch.len() - (n - 3)..].iter().collect();
    format!("…{}", tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_inserts_into_nonempty_flags() {
        let t = "{\n  \"flags\": [\n    [\"a\", \"1\"]\n  ]\n}\n";
        let out = patch_flag(t, Some("9222")).unwrap();
        assert!(out.contains("[\"remote-debugging-port\", \"9222\"]"), "{}", out);
        // 其余内容原样保留
        assert!(out.contains("[\"a\", \"1\"]"));
        assert_eq!(read_conf_flags(&out).len(), 2);
    }

    #[test]
    fn patch_inserts_into_empty_flags() {
        let t = "{\"flags\": []}";
        let out = patch_flag(t, Some("9222")).unwrap();
        assert_eq!(out, "{\"flags\": [[\"remote-debugging-port\", \"9222\"]]}");
        assert_eq!(read_conf_flags(&out).len(), 1);
    }

    #[test]
    fn patch_replaces_value_and_keeps_comments() {
        let t = "{\n  \"flags\": [\n    // 我自己的开关\n    [\"remote-debugging-port\", \"9222\"]\n  ]\n}\n";
        let out = patch_flag(t, Some("9300")).unwrap();
        assert!(out.contains("\"9300\""), "{}", out);
        assert!(out.contains("// 我自己的开关"), "注释被吃掉了: {}", out);
        assert!(!out.contains("9222"));
    }

    #[test]
    fn patch_removes_entry_and_commas() {
        let t = "{\n  \"flags\": [\n    [\"a\", \"1\"],\n    [\"remote-debugging-port\", \"9222\"]\n  ]\n}";
        let out = patch_flag(t, None).unwrap();
        assert!(!out.contains("remote-debugging-port"), "{}", out);
        // 剩下的数组仍然能被解析
        assert_eq!(read_conf_flags(&out).len(), 1);

        let t2 = "{\"flags\": [[\"remote-debugging-port\", \"9222\"], [\"b\", \"2\"]]}";
        let out2 = patch_flag(t2, None).unwrap();
        assert!(!out2.contains("remote-debugging-port"), "{}", out2);
        assert_eq!(read_conf_flags(&out2).len(), 1);
    }

    #[test]
    fn patch_restores_to_original_value() {
        let t = "{\"flags\": [[\"remote-debugging-port\", \"9300\"]]}";
        let out = patch_flag(t, Some("9222")).unwrap();
        assert!(out.contains("9222"));
        // 还原成"原本没有"则整项消失
        let out2 = patch_flag(&out, None).unwrap();
        assert!(!out2.contains("remote-debugging-port"), "{}", out2);
        assert_eq!(read_conf_flags(&out2).len(), 0);
    }
}
