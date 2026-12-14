//! Typora 引擎：配置注入、启停、文档就绪判定、导出。
use crate::cdp::{cdp_alive, list_pages, Cdp};
use serde_json::{json, Value};
use std::fs;
use std::io::Write as _;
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

/// 保证配置文件里有 remote-debugging-port=<port>，返回 (是否改动, 说明)
pub fn ensure_debug_flag(port: u16) -> (bool, String) {
    let p = conf_path();
    if !p.exists() {
        return (false, format!("未找到配置文件：{}", p.display()));
    }
    let text = match fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) => return (false, format!("读取配置失败：{}", e)),
    };
    let need = port.to_string();
    match flags_span(&text) {
        Some((a, b)) => {
            let raw = strip_jsonc(&text[a..b]);
            let mut flags: Vec<Value> = serde_json::from_str(&raw).unwrap_or_default();
            let mut found: Option<usize> = None;
            for (i, f) in flags.iter().enumerate() {
                if let Some(name) = f.get(0).and_then(|x| x.as_str()) {
                    if name == "remote-debugging-port" {
                        found = Some(i);
                    }
                }
            }
            let mut changed = false;
            match found {
                Some(i) => {
                    let cur = flags[i].get(1).and_then(|x| x.as_str()).unwrap_or("");
                    if cur != need {
                        flags[i] = json!(["remote-debugging-port", need]);
                        changed = true;
                    }
                }
                None => {
                    flags.push(json!(["remote-debugging-port", need]));
                    changed = true;
                }
            }
            if !changed {
                return (false, format!("配置已包含调试端口 {}", port));
            }
            let new_txt = serde_json::to_string(&flags).unwrap_or_else(|_| "[]".into());
            let out = format!("{}{}{}", &text[..a], new_txt, &text[b..]);
            let bak = p.with_extension("json.bak-typora-rust");
            if !bak.exists() {
                let _ = fs::copy(&p, &bak);
            }
            let mut f = match fs::File::create(&p) {
                Ok(f) => f,
                Err(e) => return (false, format!("写入配置失败：{}", e)),
            };
            if f.write_all(out.as_bytes()).is_err() {
                return (false, "写入配置失败".into());
            }
            (true, format!("已向 {} 写入调试端口 {}", p.display(), port))
        }
        None => (false, format!("配置里没有 flags 字段，请手动加入：{}", p.display())),
    }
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

pub fn kill_typora(force: bool, log: &Logger) {
    let mut c = Command::new("taskkill");
    c.args(["/IM", "Typora.exe"]);
    if force {
        c.arg("/F");
    }
    c.creation_flags(CREATE_NO_WINDOW);
    let _ = c.output();
    for _ in 0..30 {
        if !typora_running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    log("已关闭 Typora");
}

/// 优先复用已经开着调试端口的 Typora，否则挑一个空闲端口。
/// 注意：9222 上如果是别的 Electron 应用（VS Code 之类），不能复用，
/// 否则会连到别人身上，最后误报"文档未能就绪"。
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
            self.say("检测到残留的 Typora（未开调试端口），先关掉再启动");
            kill_typora(true, &self.log);
        }
        if let Err(e) = self.spawn_typora(md) {
            return Err(EngineError::Msg(format!("启动 Typora 失败：{}", e)));
        }
        // 从这一刻起，Typora 是本程序拉起来的，后续可以放心关掉重启
        self.allow_kill = true;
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
        for c in self.sessions.iter_mut() {
            let _ = c.js("ClientCommand.close();'x'");
        }
        self.sessions.clear();
        self.main = None;
        std::thread::sleep(Duration::from_millis(800));
        kill_typora(true, &self.log);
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
