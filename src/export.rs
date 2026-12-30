//! 批量导出任务：极速预扫描 → 断点续跑 → 逐篇导出 → 报告生成。
use crate::config::ExportFormat;
use crate::typora::{
    check_artifact, cleanup_legacy_injection, conf_debug_port, ensure_debug_flag, prepare_port,
    restore_debug_flag, DebugPortGuard, Engine, EngineError,
};
use crate::util::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

pub const APP_NAME: &str = "Markdown 批量导出（Typora 版 · 非官方）";
pub const APP_VER: &str = "3.1.1 (Rust)";

pub type Emit = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Debug, Clone)]
pub enum Event {
    Log(String),
    /// (已完成数, 总数, 预计剩余秒数, 当前正在处理的相对路径)
    Prog(usize, usize, f64, String),
    Done(Box<Summary>),
}

#[derive(Debug, Clone, Serialize)]
pub struct ImgSkip {
    pub md: String,
    pub note: String,
    pub detail: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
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
    pub json_report: String,
}

impl Summary {
    pub fn headline(&self) -> String {
        let mut s = format!(
            "总数 {} · 待处理 {} · 成功 {} · 失败 {} · 跳过(已最新) {}",
            self.total,
            self.pending,
            self.ok,
            self.fail.len(),
            self.skipped
        );
        if !self.img_skip.is_empty() {
            s.push_str(&format!(" · 图片未加载跳过 {}", self.img_skip.len()));
        }
        s.push_str(&format!(" · 耗时 {}", hms(self.elapsed)));
        s
    }

    pub fn failed_mds(&self) -> Vec<String> {
        self.fail.iter().map(|(md, _)| md.clone()).collect()
    }
}

#[derive(Debug, Clone)]
pub struct JobCfg {
    pub folder: String,
    pub typora: String,
    /// 可选自定义输出目录；为空则输出到 `.md` 同目录
    pub output_dir: String,
    /// 额外排除目录模式（小写）
    pub exclude_dirs: Vec<String>,
    pub formats: Vec<ExportFormat>,
    pub recursive: bool,
    pub skip_existing: bool,
    pub strict_img: bool,
    /// 只预扫描并输出计划，不启动 Typora
    pub plan_only: bool,
    /// 允许关闭"不是本程序启动的" Typora
    pub allow_kill: bool,
    /// 是否同时输出 JSON 格式报告（便于 CI / 自动化消费）
    pub emit_json_report: bool,
    /// 仅处理指定的 `.md` 列表（用于“重试失败项” / “重导过期文档” / “精确断点续跑”）
    pub only_files: Option<Vec<String>>,
}

impl JobCfg {
    pub fn root_dir(&self) -> PathBuf {
        let p = Path::new(self.folder.trim_end_matches(['\\', '/']));
        if p.is_dir() {
            absolute(p)
        } else {
            p.parent()
                .map(absolute)
                .unwrap_or_else(|| absolute(p))
        }
    }

    pub fn out_dir_opt(&self) -> Option<PathBuf> {
        let t = self.output_dir.trim();
        if t.is_empty() {
            None
        } else {
            Some(absolute(Path::new(t)))
        }
    }
}

// ---------------- 预扫描计划（可供 GUI 实时预览，不碰 Typora） ----------------
#[derive(Debug, Clone, Default)]
pub struct ScanPlan {
    pub total: usize,
    pub skipped: usize,
    pub missing_entries: usize,
    pub invalid_entries: usize,
    pub stale_entries: usize,
    pub items: Vec<(String, Vec<ExportFormat>)>,
}

/// 判断某个导出产物是否「已存在、完整且不早于文档」。返回 `(可用?, 原因)`
pub fn fresh(
    md: &str,
    fmt: ExportFormat,
    out_dir: Option<&Path>,
    root_dir: &Path,
) -> (bool, &'static str) {
    let p = export_target_path(md, fmt.ext(), out_dir, root_dir);
    if !p.exists() {
        return (false, "missing");
    }
    let md_size = file_size(Path::new(md));
    let md_ts = file_time(Path::new(md)).unwrap_or(SystemTime::UNIX_EPOCH);
    if !check_artifact(&p, fmt, md_size).0 {
        return (false, "invalid");
    }
    match file_time(&p) {
        Some(t) => {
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

pub fn prescan(cfg: &JobCfg) -> ScanPlan {
    let files: Vec<String> = match &cfg.only_files {
        Some(list) => list
            .iter()
            .filter(|p| Path::new(p).is_file())
            .cloned()
            .collect(),
        None => scan_markdown(&cfg.folder, cfg.recursive, &cfg.exclude_dirs),
    };
    let root_dir = cfg.root_dir();
    let out_dir = cfg.out_dir_opt();
    let total = files.len();

    let eval_one = |md: &String| -> (Vec<ExportFormat>, usize, usize, usize) {
        let mut todo = Vec::new();
        let (mut m, mut inv, mut st) = (0usize, 0usize, 0usize);
        for &fmt in &cfg.formats {
            if cfg.skip_existing {
                let (ok, why) = fresh(md, fmt, out_dir.as_deref(), &root_dir);
                if !ok {
                    match why {
                        "missing" => m += 1,
                        "invalid" => inv += 1,
                        _ => st += 1,
                    }
                    todo.push(fmt);
                }
            } else {
                todo.push(fmt);
            }
        }
        (todo, m, inv, st)
    };

    // 文件数 >= 32 时启用多线程并发预扫描，大幅加速大文档库的产物校验
    let results: Vec<(String, Vec<ExportFormat>, usize, usize, usize)> = if total >= 32 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8);
        let chunk_size = (total + workers - 1) / workers;
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in files.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|md| {
                            let (todo, m, inv, st) = eval_one(md);
                            (md.clone(), todo, m, inv, st)
                        })
                        .collect::<Vec<_>>()
                }));
            }
            let mut merged = Vec::with_capacity(total);
            for h in handles {
                if let Ok(part) = h.join() {
                    merged.extend(part);
                }
            }
            merged
        })
    } else {
        files
            .iter()
            .map(|md| {
                let (todo, m, inv, st) = eval_one(md);
                (md.clone(), todo, m, inv, st)
            })
            .collect()
    };

    let mut plan = ScanPlan {
        total,
        ..Default::default()
    };
    for (md, todo, m, inv, st) in results {
        plan.missing_entries += m;
        plan.invalid_entries += inv;
        plan.stale_entries += st;
        if todo.is_empty() {
            plan.skipped += 1;
        } else {
            plan.items.push((md, todo));
        }
    }
    plan
}

// ---------------- 断点续跑 ----------------
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeInfo {
    pub status: String,
    pub folder: String,
    #[serde(default)]
    pub output_dir: String,
    pub kinds: Vec<String>,
    pub recursive: bool,
    pub total: usize,
    #[serde(default)]
    pub done: usize,
    pub remaining: Vec<String>,
    #[serde(default)]
    pub started: String,
}

impl ResumeInfo {
    pub fn formats(&self) -> Vec<ExportFormat> {
        let out: Vec<ExportFormat> = self
            .kinds
            .iter()
            .filter_map(|k| ExportFormat::from_key(k))
            .collect();
        if out.is_empty() {
            vec![ExportFormat::Pdf, ExportFormat::Html]
        } else {
            out
        }
    }
}

pub fn resume_path() -> PathBuf {
    work_dir().join("resume.json")
}

struct ResumeTracker {
    path: PathBuf,
    info: ResumeInfo,
}

impl ResumeTracker {
    fn new(cfg: &JobCfg, remaining: Vec<String>) -> Self {
        let info = ResumeInfo {
            status: "running".into(),
            folder: cfg.folder.clone(),
            output_dir: cfg.output_dir.clone(),
            kinds: cfg.formats.iter().map(|f| f.key().to_string()).collect(),
            recursive: cfg.recursive,
            total: remaining.len(),
            done: 0,
            remaining,
            started: now_full(),
        };
        let tracker = Self {
            path: resume_path(),
            info,
        };
        tracker.save();
        tracker
    }

    fn mark_done(&mut self, md: &str) {
        if let Some(pos) = self.info.remaining.iter().position(|x| x == md) {
            self.info.remaining.remove(pos);
        }
        self.info.done += 1;
        self.save();
    }

    fn save(&self) {
        if let Ok(txt) = serde_json::to_string_pretty(&self.info) {
            let _ = atomic_write(&self.path, txt.as_bytes());
        }
    }

    fn remaining(&self) -> usize {
        self.info.remaining.len()
    }

    fn finalize(&mut self) {
        if self.info.remaining.is_empty() {
            let _ = fs::remove_file(&self.path);
        } else {
            self.info.status = "interrupted".into();
            self.save();
        }
    }
}

pub fn load_resume() -> Option<ResumeInfo> {
    let txt = fs::read_to_string(resume_path()).ok()?;
    let info: ResumeInfo = serde_json::from_str(&txt).ok()?;
    if info.status != "running" && info.status != "interrupted" {
        return None;
    }
    if info.remaining.is_empty() || !Path::new(&info.folder).is_dir() {
        return None;
    }
    Some(info)
}

pub fn drop_resume() {
    let _ = fs::remove_file(resume_path());
}

// ---------------- 主流程 ----------------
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

fn restart(
    engine: &mut Engine,
    cfg: &JobCfg,
    port: u16,
    cancel: &Arc<AtomicBool>,
    log: &Logger,
) -> bool {
    engine.shutdown();
    *engine = make_engine(cfg, port, cancel, log);
    engine.set_allow_kill(true);
    match engine.ensure_typora() {
        Ok(_) => true,
        Err(e) => {
            log(&format!("重启 Typora 失败：{}", e.text()));
            false
        }
    }
}

pub fn run(cfg: JobCfg, cancel: Arc<AtomicBool>, emit: Emit) {
    let t_all = Instant::now();
    let log_dir = work_dir().join("logs");
    let log_path = log_dir.join(format!("export_{}.log", now_stamp()));
    let em = emit.clone();
    let logger = make_file_logger(log_path.clone(), move |line| {
        (em)(Event::Log(line));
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
    let mut resume: Option<ResumeTracker> = None;
    let mut engine: Option<Engine> = None;

    // RAII 守卫：无论任务正常结束、报错返回还是取消，都保证还原 conf.user.json
    let _conf_guard = DebugPortGuard::new(Some(logger.clone()));

    let result = (|| -> Result<(), String> {
        let plan = prescan(&cfg);
        if plan.total == 0 {
            log("目标目录里没有找到 .md 文件");
            return Ok(());
        }

        let fmt_names: Vec<&str> = cfg.formats.iter().map(|f| f.label()).collect();
        log(&format!(
            "共 {} 个 .md 文件 · 格式：{}{}",
            plan.total,
            fmt_names.join(" + "),
            if cfg.only_files.is_some() {
                "（指定清单）"
            } else if cfg.recursive {
                "（含子文件夹）"
            } else {
                "（仅当前层）"
            }
        ));
        if let Some(out) = cfg.out_dir_opt() {
            log(&format!("自定义输出目录：{}", out.display()));
        }
        log(&format!(
            "跳过已存在且最新：{} · 图片必须全部加载：{}",
            if cfg.skip_existing { "开" } else { "关" },
            if cfg.strict_img { "是" } else { "否" }
        ));

        st.total = plan.total;
        st.skipped = plan.skipped;
        st.pending = plan.items.len();

        if st.skipped > 0 {
            log(&format!(
                "其中 {} 个文件的目标格式已存在且为最新，将跳过；实际待处理 {} 个",
                st.skipped, st.pending
            ));
        }
        if cfg.skip_existing
            && (plan.missing_entries + plan.invalid_entries + plan.stale_entries) > 0
        {
            let mut parts = Vec::new();
            if plan.missing_entries > 0 {
                parts.push(format!("缺失 {}", plan.missing_entries));
            }
            if plan.invalid_entries > 0 {
                parts.push(format!("残缺/空白 {}", plan.invalid_entries));
            }
            if plan.stale_entries > 0 {
                parts.push(format!("文档更新后未重导 {}", plan.stale_entries));
            }
            log(&format!("需补导原因（按格式条目计）：{}", parts.join("，")));
        }

        if plan.items.is_empty() {
            drop_resume();
            log("没有需要导出或补全的文件，Typora 未被启动/干扰。");
            emit(Event::Prog(st.total, st.total, 0.0, String::new()));
            return Ok(());
        }

        let root_dir = cfg.root_dir();
        let out_dir = cfg.out_dir_opt();

        if cfg.plan_only {
            for (md, todo) in &plan.items {
                log(&format!(
                    "  待导出 {}  [{}]",
                    rel_display(&root_dir.to_string_lossy(), md),
                    todo.iter()
                        .map(|f| f.label())
                        .collect::<Vec<_>>()
                        .join("+")
                ));
            }
            log("只检测模式：以上是需要导出的文件，本次未启动 Typora。");
            emit(Event::Prog(st.pending, st.pending, 0.0, String::new()));
            return Ok(());
        }

        emit(Event::Prog(0, st.pending, 0.0, String::new()));

        // 建立断点记录
        let remaining_mds: Vec<String> = plan.items.iter().map(|(m, _)| m.clone()).collect();
        resume = Some(ResumeTracker::new(&cfg, remaining_mds));
        log(&format!(
            "已建立断点记录：中途停止后，下次打开程序可继续未完成的 {} 个",
            st.pending
        ));

        // 启动前清理可能残留的旧配置注入
        if let Some(msg) = cleanup_legacy_injection() {
            log(&format!("配置清理：{}", msg));
        }
        if let Some(msg) = restore_debug_flag() {
            if !msg.contains("无需还原") {
                log(&format!("配置还原：{}", msg));
            }
        }

        let port = conf_debug_port().unwrap_or_else(prepare_port);
        let (_changed, note) = ensure_debug_flag(port);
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
        log(&format!("Typora 已就绪，调试端口 {}", port));

        let mut consec_fails = 0usize;

        for (idx, (md, todo)) in plan.items.iter().enumerate() {
            let i = idx + 1;
            if cancel.load(Ordering::SeqCst) {
                log("已停止");
                break;
            }
            // 每 10 个体检一次调试端口
            if i > 1 && i % 10 == 1 && !crate::cdp::cdp_alive(port) {
                log("检测到 Typora 调试端口无响应，正在重启…");
                if !restart(&mut eng, &cfg, port, &cancel, &logger) {
                    log("无法恢复 Typora，任务提前结束");
                    break;
                }
            }

            let rel = rel_display(&root_dir.to_string_lossy(), md);
            // 开始处理前即汇报当前文件名，让界面状态栏与右侧面板实时可见
            let cur_eta = if idx > 0 {
                (t_all.elapsed().as_secs_f64() / idx as f64) * (st.pending - idx) as f64
            } else {
                0.0
            };
            emit(Event::Prog(idx, st.pending, cur_eta, rel.clone()));
            let t0 = Instant::now();
            let mut err: Option<EngineError> = None;
            let mut res: Option<Vec<(ExportFormat, bool, String, u64)>> = None;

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
                        if cancel.load(Ordering::SeqCst) || attempt == 2 {
                            break;
                        }
                        log(&format!(
                            "[{}/{}] 首次打开失败（{}），重启 Typora 再试一次",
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

                let out = eng.export(md, todo, out_dir.as_deref(), &root_dir);
                let bad: Vec<String> = out
                    .iter()
                    .filter(|(_, ok, _, _)| !ok)
                    .map(|(f, _, n, _)| format!("{} {}", f.label(), n))
                    .collect();
                if bad.is_empty() {
                    res = Some(out);
                    err = None;
                    break;
                }
                err = Some(EngineError::Msg(bad.join("；")));
                if cancel.load(Ordering::SeqCst) || attempt == 2 {
                    break;
                }
                log(&format!(
                    "[{}/{}] 首次导出失败（{}），重启 Typora 再试一次",
                    i,
                    st.pending,
                    err.as_ref().map(|x| x.text()).unwrap_or_default()
                ));
                if !restart(&mut eng, &cfg, port, &cancel, &logger) {
                    break;
                }
            }

            if cancel.load(Ordering::SeqCst) {
                if todo
                    .iter()
                    .all(|&f| fresh(md, f, out_dir.as_deref(), &root_dir).0)
                {
                    st.ok += 1;
                    if let Some(rr) = resume.as_mut() {
                        rr.mark_done(md);
                    }
                    log(&format!("已停止（{} 已完成导出）", rel));
                } else {
                    log("已停止（当前文件未完成）");
                }
                break;
            }

            match (err, res) {
                (None, Some(out)) => {
                    consec_fails = 0;
                    st.ok += 1;
                    if let Some(rr) = resume.as_mut() {
                        rr.mark_done(md);
                    }
                    for (f, ok, _, _) in &out {
                        if *ok {
                            *st.ok_kinds.entry(f.label().to_string()).or_insert(0) += 1;
                        }
                    }
                    let detail: Vec<String> = out
                        .iter()
                        .map(|(f, _, n, _)| format!("{} {}", f.label(), n))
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
                    emit(Event::Prog(i, st.pending, eta, rel.clone()));
                }
                (Some(EngineError::Image(_)), _) => {
                    consec_fails = 0;
                    emit(Event::Prog(i, st.pending, 0.0, rel.clone()));
                }
                (Some(e), _) => {
                    st.fail.push((md.clone(), e.text()));
                    consec_fails += 1;
                    log(&format!(
                        "[{}/{}] 失败  {}  ← {}",
                        i,
                        st.pending,
                        rel,
                        e.text()
                    ));
                    emit(Event::Prog(i, st.pending, 0.0, rel.clone()));
                    if consec_fails >= 3 {
                        log(&format!("连续 {} 个失败，重启 Typora 后继续", consec_fails));
                        consec_fails = 0;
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
    if let Err(e) = result {
        log(&format!("任务中断：{}", e));
    }

    let remaining = if let Some(rr) = resume.as_mut() {
        rr.finalize();
        rr.remaining()
    } else {
        0
    };

    let mut summary = Summary {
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
        json_report: String::new(),
    };
    write_report(&mut summary, cfg.emit_json_report);
    prune_old_logs(&log_dir, 40);
    emit(Event::Done(Box::new(summary)));
}

fn write_report(s: &mut Summary, emit_json: bool) {
    let dir = work_dir().join("logs");
    let stamp = now_stamp();
    let path = dir.join(format!("report_{}.txt", stamp));
    let mut t = String::new();
    t.push_str(&format!("{} {}\n", APP_NAME, APP_VER));
    t.push_str(&format!("目录：{}\n", s.folder));
    t.push_str(&format!("时间：{}\n", now_full()));
    t.push_str(&format!(
        "总数 {}，待处理 {}，成功 {}，失败 {}，跳过(已最新) {}，图片未加载跳过 {}，耗时 {:.1} 分钟\n",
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
            .map(|(k, v)| format!("{} {} 个", k, v))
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
        t.push_str(&format!(
            "\n任务被手动停止，剩余 {} 个未完成（下次启动可续跑）\n",
            s.remaining
        ));
    }
    let _ = fs::write(&path, t);
    s.report = path.to_string_lossy().to_string();
    if emit_json {
        let jpath = dir.join(format!("report_{}.json", stamp));
        if let Ok(jtxt) = serde_json::to_string_pretty(s) {
            if fs::write(&jpath, jtxt).is_ok() {
                s.json_report = jpath.to_string_lossy().to_string();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_prescan_matches_exact_counts_and_order() {
        let dir = std::env::temp_dir().join(format!("typora_batch_prescan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // 生成 40 篇文档以触发多线程预扫描路径
        for i in 0..40 {
            let md = dir.join(format!("doc_{:02}.md", i));
            fs::write(&md, format!("# Doc {}\n\nBody text.", i)).unwrap();
            if i % 2 == 0 {
                let mut pdf = b"%PDF-1.7\n".to_vec();
                pdf.resize(2048, b'x');
                pdf.extend_from_slice(b"\n%%EOF\n");
                fs::write(dir.join(format!("doc_{:02}.pdf", i)), pdf).unwrap();
            }
        }
        let cfg = JobCfg {
            folder: dir.to_string_lossy().to_string(),
            typora: String::new(),
            output_dir: String::new(),
            exclude_dirs: vec![],
            formats: vec![ExportFormat::Pdf],
            recursive: true,
            skip_existing: true,
            strict_img: true,
            plan_only: true,
            allow_kill: false,
            emit_json_report: false,
            only_files: None,
        };
        let plan = prescan(&cfg);
        assert_eq!(plan.total, 40);
        assert_eq!(plan.skipped, 20);
        assert_eq!(plan.items.len(), 20);
        assert_eq!(plan.missing_entries, 20);
        // 结果顺序保持严格递增
        let names: Vec<String> = plan
            .items
            .iter()
            .map(|(p, _)| stem_of(p))
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
        let _ = fs::remove_dir_all(&dir);
    }
}
