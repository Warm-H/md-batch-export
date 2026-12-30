//! Typora CDP 导出引擎。
//!
//! 相比 v2.0 的关键优化：
//! 1. **零连接泄漏会话池**：用 `HashMap<target_id, Cdp>` 精确管理页面连接，不再在每次
//!    `wait_ready()` 时重复建立冗余 WebSocket 连接。
//! 2. **精确路径匹配**：优先比对 `File.filePath`（Windows 规范化路径），避免不同子目录下
//!    同名文件（如多个 `README.md`）互相串页；读不到路径时再回退到 `File.getSuggestedFileName()`。
//! 3. **极速头部校验**：`check_pdf` / `check_html` / `check_artifact` 只读文件头尾少量字节，
//!    不再把动辄几十 MB 的 PDF 整本读进内存，预扫描速度提升百倍以上。
//! 4. **多格式支持**：支持 PDF、HTML、HTML(无样式)、PNG 图片、Word(DOCX) 及可选自定义输出目录。
//! 5. **取消感知与自适应轮询**：等待循环均支持秒级中断。
use crate::cdp::{cdp_alive, list_pages, port_owner, Cdp, PortOwner};
use crate::config::ExportFormat;
use crate::typora::conf::conf_path;
use crate::typora::process::{kill_typora, typora_running, CREATE_NO_WINDOW};
use crate::util::{clip, export_target_path, norm_key, stem_of, Logger};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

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
            format!(
                "图片未能全部加载（{} 张卡住，共 {} 张）",
                self.pending.len(),
                self.total
            )
        } else if !self.broken.is_empty() {
            format!("有 {} 张图片不在（共 {} 张）", self.broken.len(), self.total)
        } else {
            format!("图片未能全部加载（共 {} 张）", self.total)
        }
    }

    pub fn detail(&self) -> Vec<String> {
        let mut v = Vec::with_capacity(self.broken.len() + self.pending.len());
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

// ---------------- 快速产物校验（仅读头/尾字节，不把大文件读入内存） ----------------
fn read_head(path: &Path, max_bytes: usize) -> Result<(u64, Vec<u8>), String> {
    let mut f = File::open(path).map_err(|e| format!("读取失败：{}", e))?;
    let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
    let take = std::cmp::min(sz as usize, max_bytes);
    let mut buf = vec![0u8; take];
    if take > 0 {
        f.read_exact(&mut buf)
            .map_err(|e| format!("读取失败：{}", e))?;
    }
    Ok((sz, buf))
}

fn read_tail(path: &Path, max_bytes: usize) -> Vec<u8> {
    let Ok(mut f) = File::open(path) else {
        return vec![];
    };
    let Ok(sz) = f.metadata().map(|m| m.len()) else {
        return vec![];
    };
    let take = std::cmp::min(sz, max_bytes as u64);
    if take == 0 {
        return vec![];
    }
    if f.seek(SeekFrom::End(-(take as i64))).is_err() {
        return vec![];
    }
    let mut buf = vec![0u8; take as usize];
    if f.read_exact(&mut buf).is_err() {
        return vec![];
    }
    buf
}

pub fn check_pdf(path: &Path, md_size: u64) -> (bool, String) {
    let (sz, head) = match read_head(path, 16) {
        Ok(x) => x,
        Err(e) => return (false, e),
    };
    if !head.starts_with(b"%PDF") {
        return (false, "不是有效 PDF".into());
    }
    if sz < 1600 && md_size >= 300 {
        return (false, format!("疑似空白页（仅 {} 字节）", sz));
    }
    // 校验尾部 %%EOF，发现被截断的残缺 PDF
    let tail = read_tail(path, 1024);
    if !tail.windows(5).any(|w| w == b"%%EOF") {
        return (false, "PDF 尾部残缺（缺少 %%EOF）".into());
    }
    (true, format!("{} KB", std::cmp::max(1, sz / 1024)))
}

pub fn check_html(path: &Path, md_size: u64) -> (bool, String) {
    let (sz, head_bytes) = match read_head(path, 512) {
        Ok(x) => x,
        Err(e) => return (false, e),
    };
    if sz < 300 {
        return (false, format!("文件过小（{} 字节）", sz));
    }
    let head = String::from_utf8_lossy(&head_bytes).to_lowercase();
    if !head.contains("<!doctype html") && !head.contains("<html") {
        return (false, "内容不是 HTML".into());
    }
    if sz < 800 && md_size >= 300 {
        return (false, format!("疑似空导出（{} 字节）", sz));
    }
    (true, format!("{} KB", std::cmp::max(1, sz / 1024)))
}

pub fn check_png(path: &Path) -> (bool, String) {
    let (sz, head) = match read_head(path, 16) {
        Ok(x) => x,
        Err(e) => return (false, e),
    };
    const PNG_SIG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if !head.starts_with(PNG_SIG) || sz < 256 {
        return (false, "不是有效 PNG 图片".into());
    }
    (true, format!("{} KB", std::cmp::max(1, sz / 1024)))
}

pub fn check_docx(path: &Path) -> (bool, String) {
    let (sz, head) = match read_head(path, 8) {
        Ok(x) => x,
        Err(e) => return (false, e),
    };
    // DOCX 本质是 ZIP 归档（PK\x03\x04）
    if !head.starts_with(&[0x50, 0x4B, 0x03, 0x04]) || sz < 1024 {
        return (false, "不是有效 DOCX 文档".into());
    }
    (true, format!("{} KB", std::cmp::max(1, sz / 1024)))
}

pub fn check_artifact(path: &Path, fmt: ExportFormat, md_size: u64) -> (bool, String) {
    match fmt {
        ExportFormat::Pdf => check_pdf(path, md_size),
        ExportFormat::Html | ExportFormat::HtmlWithoutStyle => check_html(path, md_size),
        ExportFormat::Image => check_png(path),
        ExportFormat::Docx => check_docx(path),
    }
}

// ---------------- 就绪判定 JS（含图片、Mermaid/流程图与 MathJax 公式渲染探测） ----------------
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
 var diagPend=0;
 var diags=w.querySelectorAll('.md-diagram-panel-preview');
 for(var d=0;d<diags.length;d++){
   var el=diags[d];
   var hasRender=el.querySelector('svg,img,canvas,.md-diagram-panel-error');
   if(!hasRender && (el.textContent||'').trim()===''){diagPend++;}
 }
 var mathPend=0;
 var maths=w.querySelectorAll('.md-math-block .md-mathjax-preview');
 for(var m=0;m<maths.length;m++){
   if(!maths[m].querySelector('mjx-container,svg,.MathJax') && (maths[m].textContent||'').trim()===''){mathPend++;}
 }
 var fp=(typeof File!=='undefined'&&typeof File.filePath==='string')?File.filePath:'';
 var name=(typeof File!=='undefined'&&typeof File.getSuggestedFileName==='function')?File.getSuggestedFileName():'';
 var loading=(typeof File!=='undefined'&&typeof File.isFileLoading==='function')?!!File.isFileLoading():false;
 var r={ok:true,path:fp,name:name,loading:loading,
   kids:w.children.length,imgs:imgs.length,imgsDone:ok,
   imgsPending:pend,imgsBroken:nb,badSrc:bad,pendSrc:pendSrc,
   diagPending:diagPend,mathPending:mathPend};
 r.ready=!r.loading&&r.kids>0&&r.imgsPending===0;
 r.readyStrict=r.ready&&r.imgsBroken===0;
 return r;
}catch(e){return {ok:false,reason:String(e)}}})()"#;

#[derive(Debug, Clone, Default)]
struct PageState {
    ok: bool,
    path: String,
    name: String,
    loading: bool,
    kids: u32,
    imgs: u32,
    pending: u32,
    broken: u32,
    diag_pending: u32,
    math_pending: u32,
    bad: Vec<String>,
    pend_src: Vec<String>,
    ready: bool,
    ready_strict: bool,
}

impl PageState {
    fn from_value(v: &Value) -> Self {
        let gs = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let gu = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        let gb = |k: &str| v.get(k).and_then(|x| x.as_bool()).unwrap_or(false);
        let arr = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .map(|s| s.as_str().unwrap_or("").to_string())
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            ok: gb("ok"),
            path: gs("path"),
            name: gs("name"),
            loading: gb("loading"),
            kids: gu("kids"),
            imgs: gu("imgs"),
            pending: gu("imgsPending"),
            broken: gu("imgsBroken"),
            diag_pending: gu("diagPending"),
            math_pending: gu("mathPending"),
            bad: arr("badSrc"),
            pend_src: arr("pendSrc"),
            ready: gb("ready"),
            ready_strict: gb("readyStrict"),
        }
    }

    fn matches_doc(&self, md_key: &str, stem: &str) -> bool {
        if !self.path.is_empty() {
            return norm_key(&self.path) == md_key;
        }
        self.name == stem
    }
}

// ---------------- 引擎 ----------------
pub struct Engine {
    pub typora: PathBuf,
    pub port: u16,
    pub strict: bool,
    pub cancel: Arc<AtomicBool>,
    pub log: Logger,
    /// 按 target_id 去重管理的 CDP 会话池（彻底杜绝重复连接泄漏）
    sessions: HashMap<String, Cdp>,
    main_id: Option<String>,
    allow_kill: bool,
    /// 该 Typora 实例是否由本程序拉起（复用的实例不主动关闭）
    owns: bool,
}

impl Engine {
    pub fn new(
        typora: &str,
        port: u16,
        strict: bool,
        cancel: Arc<AtomicBool>,
        log: Logger,
    ) -> Engine {
        Engine {
            typora: PathBuf::from(typora),
            port,
            strict,
            cancel,
            log,
            sessions: HashMap::new(),
            main_id: None,
            allow_kill: false,
            owns: false,
        }
    }

    pub fn set_allow_kill(&mut self, v: bool) {
        self.allow_kill = v;
    }

    fn say(&self, m: &str) {
        (self.log)(m);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn sleep_cancelable(&self, dur: Duration) -> bool {
        let t0 = Instant::now();
        while t0.elapsed() < dur {
            if self.is_cancelled() {
                return true;
            }
            let rem = dur.saturating_sub(t0.elapsed());
            std::thread::sleep(std::cmp::min(rem, Duration::from_millis(80)));
        }
        self.is_cancelled()
    }

    /// 同步当前 `/json/list` 页面目标：只连接新页面，移除已关闭页面
    fn sync_sessions(&mut self) {
        let pages = list_pages(self.port);
        let live_ids: HashSet<String> = pages.iter().map(|p| p.id.clone()).collect();
        self.sessions.retain(|id, _| live_ids.contains(id));
        if let Some(mid) = &self.main_id {
            if !live_ids.contains(mid) {
                self.main_id = None;
            }
        }
        for p in pages {
            if self.sessions.contains_key(&p.id) {
                continue;
            }
            if let Some(c) = Cdp::connect(&p.ws_url) {
                self.sessions.insert(p.id, c);
            }
        }
    }

    fn state_of(&mut self, id: &str) -> Option<PageState> {
        let c = self.sessions.get_mut(id)?;
        let v = c.js(STATE_JS, Some(self.cancel.as_ref()))?;
        Some(PageState::from_value(&v))
    }

    pub fn ensure_typora(&mut self) -> EResult<()> {
        if cdp_alive(self.port) {
            match port_owner(self.port) {
                PortOwner::Other(who) => {
                    return Err(EngineError::Msg(format!(
                        "端口 {} 被别的程序占用了（{}），请先关掉它再试",
                        self.port,
                        clip(&who, 80)
                    )));
                }
                PortOwner::Typora(info) => {
                    self.say(&format!(
                        "复用已开启调试端口的 Typora（{}）· {}",
                        self.port,
                        clip(&info, 90)
                    ));
                }
                PortOwner::Unknown => {
                    self.say(&format!("复用调试端口 {}", self.port));
                }
            }
            return Ok(());
        }
        if typora_running() {
            if !self.allow_kill {
                return Err(EngineError::Msg(
                    "Typora 正在运行但没开调试端口。为避免关掉你正在编辑的文档，请先自己退出 Typora，\
                     或在界面上勾选「允许自动关闭正在运行的 Typora」后再开始"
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
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.spawn().map(|_| ())
    }

    pub fn start(&mut self, md: &str) -> EResult<()> {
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
        self.allow_kill = true;
        self.owns = true;
        let t0 = Instant::now();
        let mut respawned = false;
        while t0.elapsed() < Duration::from_secs(90) {
            if self.is_cancelled() {
                return Err(EngineError::Msg("已取消".into()));
            }
            if cdp_alive(self.port) {
                return self.wait_ready(md);
            }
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
            if self.sleep_cancelable(Duration::from_millis(250)) {
                return Err(EngineError::Msg("已取消".into()));
            }
        }
        Err(EngineError::Msg(format!(
            "Typora 启动后调试端口未就绪，请检查配置文件：{}",
            conf_path().display()
        )))
    }

    pub fn open(&mut self, md: &str) -> EResult<()> {
        if self.main_id.is_none() {
            return self.start(md);
        }
        let ok = {
            let id = self.main_id.clone().unwrap();
            match self.sessions.get_mut(&id) {
                Some(c) => c
                    .js(
                        &format!(
                            "ClientCommand.openWithPath({});'fired'",
                            serde_json::to_string(md).unwrap_or_default()
                        ),
                        Some(self.cancel.as_ref()),
                    )
                    .is_some(),
                None => false,
            }
        };
        if !ok {
            self.sessions.clear();
            self.main_id = None;
            return self.start(md);
        }
        self.wait_ready(md)?;
        self.close_extras(md);
        Ok(())
    }

    /// 关掉除当前文档外由本程序打开的多余窗口，避免内存膨胀
    fn close_extras(&mut self, current_md: &str) {
        if !self.owns {
            return;
        }
        let md_key = norm_key(current_md);
        let stem = stem_of(current_md);
        let keep_id = self.main_id.clone();
        let ids: Vec<String> = self.sessions.keys().cloned().collect();
        let mut to_remove = Vec::new();
        for id in ids {
            if Some(&id) == keep_id.as_ref() {
                continue;
            }
            if let Some(st) = self.state_of(&id) {
                if !st.matches_doc(&md_key, &stem) {
                    if let Some(c) = self.sessions.get_mut(&id) {
                        let _ = c.js("ClientCommand.close();'x'", Some(self.cancel.as_ref()));
                    }
                    to_remove.push(id);
                }
            } else {
                to_remove.push(id);
            }
        }
        for id in to_remove {
            self.sessions.remove(&id);
        }
    }

    fn warn_imgs(&self, stem: &str, st: &PageState) {
        if st.broken > 0 {
            (self.log)(&format!(
                "  ⚠ 文档「{}」有 {} 张图片加载失败（共 {} 张）—— 请检查文档图片路径",
                stem, st.broken, st.imgs
            ));
        }
        if st.pending > 0 {
            (self.log)(&format!(
                "  ⚠ 文档「{}」有 {} 张图片超时未加载（共 {} 张）—— 请检查图片或网络",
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

    pub fn wait_ready(&mut self, md: &str) -> EResult<()> {
        let md_key = norm_key(md);
        let stem = stem_of(md);
        let timeout = Duration::from_secs(50);
        let img_wait = Duration::from_secs(20);
        let soft = Duration::from_secs(15);
        let t0 = Instant::now();
        let mut base: Option<(String, PageState)> = None;
        let mut base_since: Option<Instant> = None;
        let mut last_sync = Instant::now() - Duration::from_secs(10);

        while t0.elapsed() < timeout {
            if self.is_cancelled() {
                return Err(EngineError::Msg("已取消".into()));
            }
            if last_sync.elapsed() >= Duration::from_millis(600) || self.sessions.is_empty() {
                self.sync_sessions();
                last_sync = Instant::now();
            }

            let ids: Vec<String> = self.sessions.keys().cloned().collect();
            let mut dead_ids = Vec::new();
            let mut hit: Option<String> = None;

            for id in ids {
                let Some(st) = self.state_of(&id) else {
                    dead_ids.push(id);
                    continue;
                };
                if !st.ok || !st.matches_doc(&md_key, &stem) || st.loading || st.kids == 0 {
                    continue;
                }
                base = Some((id.clone(), st.clone()));
                if base_since.is_none() {
                    base_since = Some(Instant::now());
                }
                if self.strict && st.broken > 0 {
                    if self.sleep_cancelable(Duration::from_millis(250)) {
                        return Err(EngineError::Msg("已取消".into()));
                    }
                    if let Some(st2) = self.state_of(&id) {
                        if st2.ok && st2.matches_doc(&md_key, &stem) && st2.broken > 0 {
                            self.main_id = Some(id);
                            self.warn_imgs(&stem, &st2);
                            return Err(EngineError::Image(ImageInfo {
                                stem,
                                broken: st2.bad,
                                pending: st2.pend_src,
                                total: st2.imgs,
                                timed_out: false,
                            }));
                        }
                    }
                    continue;
                }
                let want = if self.strict {
                    st.ready_strict
                } else {
                    st.ready
                };
                // 若含 Mermaid 图表或 MathJax 公式仍在异步渲染，最多额外等待 5 秒待其落定
                let extras_pending = st.diag_pending > 0 || st.math_pending > 0;
                let extras_ok = !extras_pending
                    || base_since
                        .map(|t| t.elapsed() >= Duration::from_secs(5))
                        .unwrap_or(false);
                if want && extras_ok {
                    // 二次确认防抖（避免刚打开瞬间的空渲染态）
                    if self.sleep_cancelable(Duration::from_millis(160)) {
                        return Err(EngineError::Msg("已取消".into()));
                    }
                    if let Some(st2) = self.state_of(&id) {
                        let ok2 = if self.strict {
                            st2.ready_strict
                        } else {
                            st2.ready
                        };
                        if st2.ok && st2.matches_doc(&md_key, &stem) && ok2 {
                            hit = Some(id);
                            break;
                        }
                    }
                }
            }

            for d in dead_ids {
                self.sessions.remove(&d);
            }

            if let Some(id) = hit {
                self.main_id = Some(id.clone());
                if let Some(st) = self.state_of(&id) {
                    self.warn_imgs(&stem, &st);
                }
                return Ok(());
            }

            if let Some((id, st)) = base.clone() {
                if self.strict {
                    if t0.elapsed() >= img_wait {
                        self.main_id = Some(id);
                        self.warn_imgs(&stem, &st);
                        return Err(EngineError::Image(ImageInfo {
                            stem,
                            broken: st.bad,
                            pending: st.pend_src,
                            total: st.imgs,
                            timed_out: true,
                        }));
                    }
                } else if t0.elapsed() >= soft {
                    self.main_id = Some(id);
                    self.warn_imgs(&stem, &st);
                    return Ok(());
                }
            }

            let step = if t0.elapsed() < Duration::from_secs(2) {
                Duration::from_millis(100)
            } else {
                Duration::from_millis(200)
            };
            if self.sleep_cancelable(step) {
                return Err(EngineError::Msg("已取消".into()));
            }
        }

        if let Some((id, st)) = base {
            self.main_id = Some(id);
            self.warn_imgs(&stem, &st);
            if self.strict {
                return Err(EngineError::Image(ImageInfo {
                    stem,
                    broken: st.bad,
                    pending: st.pend_src,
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
            for c in self.sessions.values_mut() {
                let _ = c.js("ClientCommand.close();'x'", None);
            }
        }
        self.sessions.clear();
        self.main_id = None;
        if !self.owns {
            if cdp_alive(self.port) {
                self.say("Typora 是你原本开着的实例，保留原样不动");
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(600));
        kill_typora(false, &self.log);
    }

    fn fire(&mut self, fmt: ExportFormat, target: &str) -> EResult<()> {
        let expr = format!(
            "(function(){{try{{if(typeof File!=='undefined'&&File.option){{File.option.noWarningForExportOverwrite=true;}}\
             ClientCommand.export({{type:'{}',path:{},overwrite:true}});return 'fired'}}\
             catch(e){{return 'ERR '+e}}}})()",
            fmt.typora_type(),
            serde_json::to_string(target).unwrap_or_default()
        );
        let Some(id) = self.main_id.clone() else {
            return Err(EngineError::Msg("没有可用的 Typora 会话".into()));
        };
        let r = self
            .sessions
            .get_mut(&id)
            .and_then(|c| c.js(&expr, Some(self.cancel.as_ref())));
        let s = r
            .and_then(|v| v.as_str().map(|x| x.to_string()))
            .unwrap_or_default();
        if s != "fired" {
            return Err(EngineError::Msg(format!("导出调用失败：{}", s)));
        }
        Ok(())
    }

    fn wait_file(
        &mut self,
        path: &Path,
        prev: (Option<SystemTime>, u64),
        timeout: Duration,
    ) -> (Option<u64>, String) {
        let t0 = Instant::now();
        let mut last: i64 = -1;
        let mut stable = 0;
        let mut probe_at = Instant::now();
        let mut idle = 0usize;

        while t0.elapsed() < timeout {
            if self.is_cancelled() {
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
                if let Some(id) = self.main_id.clone() {
                    if let Some(st) = self.state_of(&id) {
                        busy = st.loading || st.pending > 0 || st.kids == 0;
                    }
                }
                idle = if busy { 0 } else { idle + 1 };
                if idle >= 3 {
                    return (
                        None,
                        "导出迟迟没开始，疑似 Typora 弹了对话框（试用提示 / Pandoc 缺失 / 文件被外部修改等），已跳过"
                            .into(),
                    );
                }
            }
            let step = if t0.elapsed() < Duration::from_secs(3) {
                Duration::from_millis(80)
            } else {
                Duration::from_millis(150)
            };
            if self.sleep_cancelable(step) {
                return (None, "已取消".into());
            }
        }
        (None, String::new())
    }

    pub fn export(
        &mut self,
        md: &str,
        formats: &[ExportFormat],
        out_dir: Option<&Path>,
        root_dir: &Path,
    ) -> Vec<(ExportFormat, bool, String, u64)> {
        let md_size = fs::metadata(md).map(|m| m.len()).unwrap_or(0);
        let mut out = Vec::with_capacity(formats.len());

        for &fmt in formats {
            let target = export_target_path(md, fmt.ext(), out_dir, root_dir);
            if let Some(parent) = target.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let prev = match fs::metadata(&target) {
                Ok(m) => (m.modified().ok(), m.len()),
                Err(_) => (None, 0),
            };
            let mut ok = false;
            let mut note = String::new();
            let mut size = 0u64;
            let mut prev2 = prev;

            for attempt in 0..2 {
                if let Err(e) = self.fire(fmt, &target.to_string_lossy()) {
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
                        let (o, n) = check_artifact(&target, fmt, md_size);
                        ok = o;
                        note = n;
                        size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                    }
                }
                if ok || note.starts_with("疑似") || note == "已取消" {
                    break;
                }
                if self.sleep_cancelable(Duration::from_millis(800)) {
                    note = "已取消".into();
                    break;
                }
                prev2 = if attempt == 0 {
                    (None, 0)
                } else {
                    match fs::metadata(&target) {
                        Ok(m) => (m.modified().ok(), m.len()),
                        Err(_) => (None, 0),
                    }
                };
            }
            out.push((fmt, ok, note, size));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_pdf_validation_checks_header_size_and_eof() {
        let dir = std::env::temp_dir().join(format!("typora_batch_eng_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        let good = dir.join("good.pdf");
        let mut content = b"%PDF-1.7\n".to_vec();
        content.resize(2048, b'a');
        content.extend_from_slice(b"\n%%EOF\n");
        fs::write(&good, &content).unwrap();
        assert!(check_pdf(&good, 500).0);

        let truncated = dir.join("trunc.pdf");
        let mut bad = b"%PDF-1.7\n".to_vec();
        bad.resize(2048, b'a');
        fs::write(&truncated, &bad).unwrap();
        assert!(!check_pdf(&truncated, 500).0);

        let fake = dir.join("fake.pdf");
        fs::write(&fake, vec![b'x'; 2048]).unwrap();
        assert!(!check_pdf(&fake, 500).0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_html_validation_works() {
        let dir = std::env::temp_dir().join(format!("typora_batch_html_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        let good = dir.join("good.html");
        let mut content = b"<!doctype html><html><body>".to_vec();
        content.resize(1200, b'p');
        content.extend_from_slice(b"</body></html>");
        fs::write(&good, &content).unwrap();
        assert!(check_html(&good, 500).0);

        let empty = dir.join("empty.html");
        fs::write(&empty, b"<!doctype html><html></html>").unwrap();
        assert!(!check_html(&empty, 500).0);

        let _ = fs::remove_dir_all(&dir);
    }
}
