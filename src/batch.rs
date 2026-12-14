//! 批量导出任务：预扫描 → 逐个导出 → 断点续跑 → 报告。
use crate::engine::{check_html, check_pdf, prepare_port, Engine, EngineError, Logger};
use crate::util::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

pub const APP_NAME: &str = "Markdown 批量导出（Typora 版，非官方）";
pub const APP_VER: &str = "2.0 (Rust)";

pub type Emit = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Debug, Clone)]
pub enum Event {
    Log(String),
    Prog(usize, usize, f64),
    Done(Box<Summary>),
}

#[derive(Debug, Clone)]
pub struct ImgSkip {
    pub md: String,
    pub note: String,
    pub detail: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub folder: String,
    pub total: usize,
    pub pending: usize,
    pub ok: usize,
    pub skipped: usize,
    pub fail: Vec<(String, String)>,
    pub img_skip: Vec<ImgSkip>,
    pub ok_kinds: BTreeMap<String, usize>,
    pub elapsed: f64,
    pub cancelled: bool,
    pub remaining: usize,
    pub log: String,
    pub report: String,
}

impl Summary {
    pub fn headline(&self) -> String {
        let mut s = format!(
            "总数 {} · 待处理 {} · 成功 {} · 失败 {} · 跳过(已存在) {}",
            self.total, self.pending, self.ok, self.fail.len(), self.skipped
        );
        if !self.img_skip.is_empty() {
            s.push_str(&format!(" · 图片未加载跳过 {}", self.img_skip.len()));
        }
        s.push_str(&format!(" · 耗时 {}", hms(self.elapsed)));
        s
    }
}

#[derive(Debug, Clone)]
pub struct JobCfg {
    pub folder: String,
    pub typora: String,
    pub kinds: Vec<String>,
    pub recursive: bool,
    pub skip_existing: bool,
    pub strict_img: bool,
    /// 只预扫描、打印计划，不启动 Typora
    pub plan_only: bool,
    /// 允许关闭"不是本程序启动的" Typora（界面上确认过才为 true）
    pub allow_kill: bool,
}

// ---------------------------------------------------------------- 断点
pub fn resume_path() -> PathBuf {
    work_dir().join("resume.json")
}

pub struct Resume {
    path: PathBuf,
    meta: Value,
}

impl Resume {
    fn new(cfg: &JobCfg) -> Resume {
        Resume {
            path: resume_path(),
            meta: json!({
                "status": "running",
                "folder": cfg.folder,
                "kinds": cfg.kinds,
                "recursive": cfg.recursive,
                "total": 0, "done": 0, "remaining": [],
                "started": now_full(),
            }),
        }
    }

    fn begin(&mut self, total: usize, remaining: &[String]) {
        self.meta["total"] = json!(total);
        self.meta["done"] = json!(0);
        self.meta["remaining"] = json!(remaining);
        self.save();
    }

    fn mark_done(&mut self, md: &str) {
        if let Some(arr) = self.meta["remaining"].as_array_mut() {
            if let Some(i) = arr.iter().position(|x| x.as_str() == Some(md)) {
                arr.remove(i);
            }
        }
        let d = self.meta["done"].as_u64().unwrap_or(0) + 1;
        self.meta["done"] = json!(d);
        self.save();
    }

    fn save(&self) {
        let tmp = self.path.with_extension("json.tmp");
        let txt = match serde_json::to_string(&self.meta) {
            Ok(t) => t,
            Err(_) => return,
        };
        if fs::write(&tmp, txt).is_ok() {
            let _ = fs::rename(&tmp, &self.path);
        }
    }

    fn remaining(&self) -> usize {
        self.meta["remaining"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0)
    }

    fn interrupt(&mut self) {
        if self.remaining() == 0 {
            return self.finish();
        }
        self.meta["status"] = json!("interrupted");
        self.save();
    }

    fn finish(&mut self) {
        self.meta["status"] = json!("done");
        self.meta["remaining"] = json!([]);
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug, Clone)]
pub struct ResumeInfo {
    pub folder: String,
    pub kinds: Vec<String>,
    pub recursive: bool,
    pub total: usize,
    pub remaining: Vec<String>,
}

pub fn load_resume() -> Option<ResumeInfo> {
    let txt = fs::read_to_string(resume_path()).ok()?;
    let m: Value = serde_json::from_str(&txt).ok()?;
    let status = m.get("status").and_then(|x| x.as_str()).unwrap_or("");
    if status != "running" && status != "interrupted" {
        return None;
    }
    let remaining: Vec<String> = m
        .get("remaining")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if remaining.is_empty() {
        return None;
    }
    let folder = m.get("folder").and_then(|x| x.as_str()).unwrap_or("").to_string();
    if !Path::new(&folder).is_dir() {
        return None;
    }
    Some(ResumeInfo {
        folder,
        kinds: m
            .get("kinds")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_else(|| vec!["pdf".into(), "html".into()]),
        recursive: m.get("recursive").and_then(|x| x.as_bool()).unwrap_or(true),
        total: m.get("total").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
        remaining,
    })
}

pub fn drop_resume() {
    let _ = fs::remove_file(resume_path());
}

// ---------------------------------------------------------------- 产物校验
/// 判断某个导出产物是否「已存在且可信任」。返回 (可用?, 原因)
pub fn fresh(md: &str, kind: &str) -> (bool, &'static str) {
    let p = with_ext(md, kind);
    if !p.exists() {
        return (false, "missing");
    }
    let md_size = file_size(Path::new(md));
    let md_ts = file_time(Path::new(md)).unwrap_or(SystemTime::UNIX_EPOCH);
    let ok = if kind == "pdf" {
        check_pdf(&p, md_size).0
    } else {
        check_html(&p, md_size).0
    };
    if !ok {
        return (false, "invalid");
    }
    match file_time(&p) {
        Some(t) => {
            // 产物时间不得早于文档时间（留 1 秒误差）
            let floor = md_ts
                .checked_sub(Duration::from_secs(1))
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if t < floor {
                (false, "stale")
            } else {
                (true, "ok")
            }
        }
        None => (false, "invalid"),
    }
}

// ---------------------------------------------------------------- 日志轮转
fn prune_logs(keep: usize) {
    let dir = work_dir().join("logs");
    let mut items: Vec<(SystemTime, PathBuf)> = match fs::read_dir(&dir) {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .map(|x| x.to_string_lossy().to_lowercase() == "log")
                    .unwrap_or(false)
            })
            .map(|p| (file_time(&p).unwrap_or(SystemTime::UNIX_EPOCH), p))
            .collect(),
        Err(_) => return,
    };
    if items.len() <= keep {
        return;
    }
    items.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in items.into_iter().skip(keep) {
        let _ = fs::remove_file(p);
    }
}

// ---------------------------------------------------------------- 主流程
struct Stats {
    ok: usize,
    skipped: usize,
    total: usize,
    pending: usize,
    ok_kinds: BTreeMap<String, usize>,
    fail: Vec<(String, String)>,
    img_skip: Vec<ImgSkip>,
}

fn make_engine(cfg: &JobCfg, port: u16, cancel: &Arc<AtomicBool>, log: &Logger) -> Engine {
    let mut e = Engine::new(&cfg.typora, port, cfg.strict_img, cancel.clone(), log.clone());
    e.set_allow_kill(cfg.allow_kill);
    e
}

fn restart(engine: &mut Engine, cfg: &JobCfg, port: u16, cancel: &Arc<AtomicBool>, log: &Logger) -> bool {
    engine.shutdown();
    *engine = make_engine(cfg, port, cancel, log);
    // 重启时 Typora 一定是本程序拉起来的，可以直接关
    engine.set_allow_kill(true);
    match engine.ensure_typora() {
        Ok(_) => true,
        Err(e) => {
            (log)(&format!("重启 Typora 失败：{}", e.text()));
            false
        }
    }
}

pub fn run(cfg: JobCfg, cancel: Arc<AtomicBool>, emit: Emit) {
    let t_all = Instant::now();
    let log_path = work_dir()
        .join("logs")
        .join(format!("export_{}.log", now_stamp()));
    let lp = log_path.clone();
    let em = emit.clone();
    let logger: Logger = Arc::new(move |m: &str| {
        let line = format!("[{}] {}", now_hm(), m);
        (em)(Event::Log(line.clone()));
        if let Ok(mut f) = fs::OpenOptions::new().append(true).create(true).open(&lp) {
            let _ = f.write_all(line.as_bytes());
            let _ = f.write_all(b"\n");
        }
    });
    let log = logger.clone();

    let mut st = Stats {
        ok: 0,
        skipped: 0,
        total: 0,
        pending: 0,
        ok_kinds: BTreeMap::new(),
        fail: vec![],
        img_skip: vec![],
    };
    let mut resume: Option<Resume> = None;
    let mut engine: Option<Engine> = None;

    let result = (|| -> Result<(), String> {
        let files = scan_markdown(&cfg.folder, cfg.recursive);
        if files.is_empty() {
            log("目标目录里没有找到 .md 文件");
            return Ok(());
        }
        let kn: Vec<String> = cfg.kinds.iter().map(|k| k.to_uppercase()).collect();
        log(&format!(
            "共 {} 个 .md 文件 · 格式：{}{}",
            files.len(),
            kn.join(" + "),
            if cfg.recursive { "（含子文件夹）" } else { "（仅当前层）" }
        ));
        log(&format!(
            "跳过已存在的文件：{}",
            if cfg.skip_existing { "开" } else { "关" }
        ));

        // ---- 预扫描 ----
        if files.len() > 500 {
            log(&format!("文件较多（{} 个），正在预扫描以判断哪些需要导出…", files.len()));
        }
        let mut plan: Vec<(String, Vec<String>)> = vec![];
        let mut skipped = 0usize;
        let (mut c_missing, mut c_invalid, mut c_stale) = (0usize, 0usize, 0usize);
        for (n, md) in files.iter().enumerate() {
            let mut todo: Vec<String> = vec![];
            for k in &cfg.kinds {
                if cfg.skip_existing {
                    let (ok, why) = fresh(md, k);
                    if !ok {
                        match why {
                            "missing" => c_missing += 1,
                            "invalid" => c_invalid += 1,
                            _ => c_stale += 1,
                        }
                        todo.push(k.clone());
                    }
                } else {
                    todo.push(k.clone());
                }
            }
            if todo.is_empty() {
                skipped += 1;
            } else {
                plan.push((md.clone(), todo));
            }
            if files.len() > 500 && (n + 1) % 500 == 0 {
                log(&format!("  预扫描 {}/{} …", n + 1, files.len()));
            }
        }
        st.skipped = skipped;
        st.total = files.len();
        st.pending = plan.len();
        if skipped > 0 {
            log(&format!(
                "其中 {} 个文件的目标格式已存在且为最新，将跳过；实际待处理 {} 个",
                st.skipped, st.pending
            ));
        }
        if cfg.skip_existing && (c_missing + c_invalid + c_stale) > 0 {
            let mut parts: Vec<String> = vec![];
            if c_missing > 0 {
                parts.push(format!("缺失 {}", c_missing));
            }
            if c_invalid > 0 {
                parts.push(format!("产物残缺/空白 {}", c_invalid));
            }
            if c_stale > 0 {
                parts.push(format!("文档更新后未重导 {}", c_stale));
            }
            log(&format!("需补导的原因：{}（按格式计）", parts.join("，")));
        }
        if plan.is_empty() {
            drop_resume();
            log("没有需要导出或补全的文件，Typora 未被启动/干扰。");
            emit(Event::Prog(st.total, st.total, 0.0));
            return Ok(());
        }
        if cfg.plan_only {
            for (md, todo) in &plan {
                log(&format!(
                    "  待导出 {}  [{}]",
                    rel_display(&cfg.folder, md),
                    todo.iter()
                        .map(|k| k.to_uppercase())
                        .collect::<Vec<_>>()
                        .join("+")
                ));
            }
            log("只检测模式：以上是需要导出的文件，本次未做任何改动。");
            emit(Event::Prog(st.pending, st.pending, 0.0));
            return Ok(());
        }
        emit(Event::Prog(0, st.pending, 0.0));

        let mut r = Resume::new(&cfg);
        r.begin(st.pending, &plan.iter().map(|(m, _)| m.clone()).collect::<Vec<_>>());
        log(&format!(
            "已建立断点记录：中途停止后，下次打开本程序可继续未完成的 {} 个",
            st.pending
        ));
        resume = Some(r);

        // 上次异常退出可能把端口留在配置里，先还原（正常退出的不会有残留）
        if let Some(msg) = crate::engine::restore_debug_flag() {
            log(&format!("配置还原：{}", msg));
        }
        // 用户自己配过端口就沿用；没有才挑一个
        let port = crate::engine::conf_debug_port().unwrap_or_else(prepare_port);
        let (_changed, note) = crate::engine::ensure_debug_flag(port);
        log(&format!("调试端口：{}", note));
        if !note.starts_with("配置已包含") && !note.starts_with("已临时写入") {
            log("⚠ 无法写入调试端口，若导出失败请检查 Typora 配置文件");
        }

        let mut eng = make_engine(&cfg, port, &cancel, &logger);
        if let Err(e) = eng.ensure_typora() {
            let msg = e.text();
            eng.shutdown();
            return Err(msg);
        }
        log(&format!(
            "Typora 已就绪，调试端口 {} · 图片必须全部加载：{}",
            port,
            if cfg.strict_img { "是" } else { "否" }
        ));

        let mut consec = 0usize;
        let root_dir = if Path::new(&cfg.folder).is_dir() {
            cfg.folder.clone()
        } else {
            Path::new(&cfg.folder)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        };

        for (i, (md, todo)) in plan.iter().enumerate() {
            let i = i + 1;
            if cancel.load(Ordering::SeqCst) {
                log("已停止");
                break;
            }
            // 每 10 个体检一次，Typora 挂了就自动拉起来
            if i > 1 && i % 10 == 1 && !crate::cdp::cdp_alive(port) {
                log("检测到 Typora 调试端口无响应，正在重启…");
                if !restart(&mut eng, &cfg, port, &cancel, &logger) {
                    log("无法恢复 Typora，任务提前结束");
                    break;
                }
            }
            let rel = rel_display(&root_dir, md);
            let t0 = Instant::now();
            let mut err: Option<EngineError> = None;
            let mut res: Option<Vec<(String, bool, String, u64)>> = None;

            for attempt in 1..=2 {
                if cancel.load(Ordering::SeqCst) {
                    break;
                }
                match eng.open(md) {
                    Err(EngineError::Image(info)) => {
                        err = Some(EngineError::Image(info.clone()));
                        if !cancel.load(Ordering::SeqCst) {
                            st.img_skip.push(ImgSkip {
                                md: md.clone(),
                                note: info.message(),
                                detail: info.detail(),
                            });
                            log(&format!("[{}/{}] 跳过（图片未加载）  {}", i, st.pending, rel));
                        }
                        break;
                    }
                    Err(e) => {
                        err = Some(e);
                        if cancel.load(Ordering::SeqCst) {
                            break;
                        }
                        if attempt == 2 {
                            break;
                        }
                        log(&format!(
                            "[{}/{}] 首次失败（{}），重开文档再试一次",
                            i,
                            st.pending,
                            err.as_ref().map(|x| x.text()).unwrap_or_default()
                        ));
                        if !restart(&mut eng, &cfg, port, &cancel, &logger) {
                            break;
                        }
                        continue;
                    }
                    Ok(_) => {}
                }

                let kinds: Vec<&str> = todo.iter().map(|s| s.as_str()).collect();
                let out = eng.export(md, &kinds);
                let bad: Vec<String> = out
                    .iter()
                    .filter(|(_, ok, _, _)| !ok)
                    .map(|(k, _, n, _)| format!("{} {}", k.to_uppercase(), n))
                    .collect();
                if bad.is_empty() {
                    res = Some(out);
                    err = None;
                    break;
                }
                err = Some(EngineError::Msg(bad.join("；")));
                if cancel.load(Ordering::SeqCst) {
                    break;
                }
                if attempt == 2 {
                    break;
                }
                log(&format!(
                    "[{}/{}] 首次失败（{}），重开文档再试一次",
                    i,
                    st.pending,
                    err.as_ref().map(|x| x.text()).unwrap_or_default()
                ));
                if !restart(&mut eng, &cfg, port, &cancel, &logger) {
                    break;
                }
            }

            if cancel.load(Ordering::SeqCst) {
                // 停止信号可能来得比导出完成晚，按实际产物判定，别把已完成的算成未完成
                if todo.iter().all(|k| fresh(md, k).0) {
                    st.ok += 1;
                    if let Some(rr) = resume.as_mut() {
                        rr.mark_done(md);
                    }
                    log(&format!("已停止（{} 其实已经导出完成）", rel));
                } else {
                    log("已停止（当前文件未完成）");
                }
                break;
            }

            match (err, res) {
                (None, Some(out)) => {
                    consec = 0;
                    st.ok += 1;
                    if let Some(rr) = resume.as_mut() {
                        rr.mark_done(md);
                    }
                    for (k, ok, _, _) in &out {
                        if *ok {
                            *st.ok_kinds.entry(k.clone()).or_insert(0) += 1;
                        }
                    }
                    let detail: Vec<String> = out
                        .iter()
                        .map(|(k, _, n, _)| format!("{} {}", k.to_uppercase(), n))
                        .collect();
                    let avg = t_all.elapsed().as_secs_f64() / i as f64;
                    let eta = avg * (st.pending - i) as f64;
                    log(&format!(
                        "[{}/{}] 完成 {:.1}s  {}   [{}]",
                        i,
                        st.pending,
                        t0.elapsed().as_secs_f64(),
                        rel,
                        detail.join("  ")
                    ));
                    emit(Event::Prog(i, st.pending, eta));
                }
                (Some(EngineError::Image(_)), _) => {
                    // 文档问题，不是引擎问题：不重启 Typora，继续下一个
                    consec = 0;
                    emit(Event::Prog(i, st.pending, 0.0));
                }
                (Some(e), _) => {
                    st.fail.push((md.clone(), e.text()));
                    consec += 1;
                    log(&format!("[{}/{}] 失败  {}  ← {}", i, st.pending, rel, e.text()));
                    emit(Event::Prog(i, st.pending, 0.0));
                    if consec >= 3 {
                        log(&format!("连续 {} 个失败，重启 Typora 后继续", consec));
                        consec = 0;
                        if !restart(&mut eng, &cfg, port, &cancel, &logger) {
                            log("无法恢复 Typora，任务提前结束");
                            break;
                        }
                    }
                }
                (None, None) => {}
            }
        }
        engine = Some(eng);
        Ok(())
    })();

    if let Some(mut eng) = engine.take() {
        eng.shutdown();
    }
    // 万一中途临时改过配置（命令行开关被忽略时的退路），收尾还原
    if let Some(msg) = crate::engine::restore_debug_flag() {
        log(&format!("配置还原：{}", msg));
    }
    if let Err(e) = result {
        log(&format!("任务中断：{}", e));
    }
    let remaining = if let Some(rr) = resume.as_mut() {
        rr.interrupt();
        rr.remaining()
    } else {
        0
    };

    let mut s = Summary {
        folder: cfg.folder.clone(),
        total: st.total,
        pending: st.pending,
        ok: st.ok,
        skipped: st.skipped,
        fail: st.fail,
        img_skip: st.img_skip,
        ok_kinds: st.ok_kinds,
        elapsed: t_all.elapsed().as_secs_f64(),
        cancelled: cancel.load(Ordering::SeqCst),
        remaining,
        log: log_path.to_string_lossy().to_string(),
        report: String::new(),
    };
    write_report(&mut s);
    prune_logs(40);
    emit(Event::Done(Box::new(s)));
}

fn write_report(s: &mut Summary) {
    let dir = work_dir().join("logs");
    let path = dir.join(format!("report_{}.txt", now_stamp()));
    let mut t = String::new();
    t.push_str(&format!("{} {}\n", APP_NAME, APP_VER));
    t.push_str(&format!("目录：{}\n", s.folder));
    t.push_str(&format!("时间：{}\n", now_full()));
    t.push_str(&format!(
        "总数 {}，待处理 {}，成功 {}，失败 {}，跳过(已存在) {}，图片未加载跳过 {}，耗时 {:.1} 分钟\n",
        s.total,
        s.pending,
        s.ok,
        s.fail.len(),
        s.skipped,
        s.img_skip.len(),
        s.elapsed / 60.0
    ));
    if !s.ok_kinds.is_empty() {
        let parts: Vec<String> = s
            .ok_kinds
            .iter()
            .map(|(k, v)| format!("{} {} 个", k.to_uppercase(), v))
            .collect();
        t.push_str(&format!("产出：{}\n", parts.join("，")));
    }
    t.push('\n');
    if !s.fail.is_empty() {
        t.push_str("失败清单：\n");
        for (k, v) in &s.fail {
            t.push_str(&format!("  {}\n    原因：{}\n", k, v));
        }
    }
    if !s.img_skip.is_empty() {
        t.push_str(&format!(
            "\n图片没有全部加载，已跳过导出（请修好文档后重跑）{} 个：\n",
            s.img_skip.len()
        ));
        for it in &s.img_skip {
            t.push_str(&format!("  {}\n    原因：{}\n", it.md, it.note));
            for d in it.detail.iter().take(8) {
                t.push_str(&format!("      {}\n", d));
            }
        }
    }
    if s.cancelled {
        t.push_str(&format!("\n任务被手动停止，剩余 {} 个未完成（下次启动可续跑）\n", s.remaining));
    }
    let _ = fs::write(&path, t);
    s.report = path.to_string_lossy().to_string();
}
