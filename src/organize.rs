//! 整理：生成纯 PDF 版（传网盘）与纯 HTML 版（传官网），含增量跳过、硬链接与可选陈旧文件清理。
use crate::util::*;
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

pub const VIDEO_EXT: &[&str] = &[
    "mp4", "avi", "mov", "mkv", "wmv", "flv", "webm", "m4v", "rmvb", "rm", "mpg", "mpeg", "ts",
    "3gp", "ogv", "vob", "f4v",
];

/// 非网页资产（可选排除：压缩包、数据库、办公文档、可执行文件等）
pub const NONWEB_EXT: &[&str] = &[
    "zip", "rar", "7z", "tar", "gz", "db", "sqlite", "exe", "msi", "bkp", "bak", "xlsx", "xls",
    "docx", "doc", "pptx", "ppt", "psd", "ai", "torrent", "ini", "log", "tmp",
];

pub const REPORT_DIR_NAME: &str = "整理报告";

pub type Emit = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Debug, Clone)]
pub enum Event {
    Log(String),
    Prog(usize, usize),
    Done(Box<Summary>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Pdf,
    Html,
    Dates,
    FixImg,
    CheckMdImg,
}

impl Mode {
    pub fn tag(&self) -> &'static str {
        match self {
            Mode::Pdf => "纯PDF版",
            Mode::Html => "纯HTML版",
            Mode::Dates => "日期检测",
            Mode::FixImg => "图片路径检查",
            Mode::CheckMdImg => "MD断图预检",
        }
    }

    pub fn out_dir_name(&self, product: &str) -> String {
        match self {
            Mode::Pdf => format!("{}-纯PDF版本上传网盘", product),
            Mode::Html => format!("{}-纯HTML版本上传官网", product),
            _ => String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Cfg {
    pub src: String,
    pub product: String,
    pub mode: Mode,
    /// HTML 模式：额外排除压缩包/数据库等非网页文件
    pub drop_nonweb: bool,
    /// 硬链接代替复制，省空间
    pub link: bool,
    /// 镜像清理：删除输出目录中源目录已不再保留的陈旧文件
    pub clean_stale: bool,
    /// HTML 模式：若输出目录中某文件夹（含其全部子文件夹）下无任何 HTML，则删除该文件夹（保留被 HTML 引用的资源子目录）
    pub prune_no_html_dirs: bool,
    /// HTML 模式：自动将 PNG/JPG/BMP/TIFF 图片转为 WebP 压缩并同步改写 HTML 引用
    pub convert_webp: bool,
    /// WebP 有损压缩质量（10~100，推荐 82）
    pub webp_quality: u8,
    /// 图片检查：只检测不改
    pub dry: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub mode_tag: String,
    pub out: String,
    pub copied: usize,
    pub removed: usize,
    pub cleaned: usize,
    pub pruned_dirs: usize,
    pub webp_converted: usize,
    pub webp_src_bytes: u64,
    pub webp_out_bytes: u64,
    pub webp_html_refs: usize,
    pub total: usize,
    pub bytes: u64,
    pub fails: Vec<(String, String)>,
    pub n_copy: usize,
    pub n_same: usize,
    pub n_link: usize,
    pub elapsed: f64,
    pub cancelled: bool,
    pub log: String,
    /// 自定义一行摘要（日期检测/图片检查用）
    pub line: String,
    /// 报告文件路径
    pub report: String,
    /// 附带说明
    pub notes: Vec<String>,
    /// 明细清单（文件, 说明）
    pub items: Vec<(String, String)>,
    /// 日期检测产出的待重导 `.md` 路径列表（供界面一键“重导过期文档”）
    pub stale_mds: Vec<String>,
}

impl Summary {
    pub fn headline(&self) -> String {
        if !self.line.is_empty() {
            return self.line.clone();
        }
        let mut s = format!(
            "{}：处理 {} 个文件 · {} · 过滤 {} 个 · 失败 {}",
            self.mode_tag,
            self.copied,
            format_bytes(self.bytes),
            self.removed,
            self.fails.len()
        );
        s.push_str(&format!(
            " · 新建 {} / 未变化 {} / 硬链接 {}",
            self.n_copy, self.n_same, self.n_link
        ));
        if self.cleaned > 0 {
            s.push_str(&format!(" · 清理陈旧 {}", self.cleaned));
        }
        if self.pruned_dirs > 0 {
            s.push_str(&format!(" · 删无HTML目录 {}", self.pruned_dirs));
        }
        if self.webp_converted > 0 {
            let saved = self.webp_src_bytes.saturating_sub(self.webp_out_bytes);
            s.push_str(&format!(
                " · WebP {} 张(省 {})",
                self.webp_converted,
                format_bytes(saved)
            ));
        }
        s.push_str(&format!(" · 耗时 {}", hms(self.elapsed)));
        s
    }
}

/// 源目录最后一段作为默认「产品名」
pub fn product_of(src: &str) -> String {
    let t = src.trim_end_matches(['\\', '/']);
    Path::new(t)
        .file_name()
        .map(|x| x.to_string_lossy().to_string())
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| "产品".to_string())
}

/// 输出目录默认放在源目录同级
pub fn sibling_out(src: &str, name: &str) -> PathBuf {
    let p = absolute(Path::new(src.trim_end_matches(['\\', '/'])));
    match p.parent() {
        Some(par) if !par.as_os_str().is_empty() && par != p.as_path() => par.join(name),
        _ => p.join(name),
    }
}

/// 递归列出目录下所有文件：`(绝对路径, 相对路径)`
pub fn walk(root: &str) -> Vec<(PathBuf, String)> {
    let base = absolute(Path::new(root.trim_end_matches(['\\', '/'])));
    let mut out: Vec<(PathBuf, String)> = vec![];
    if base.is_file() {
        let n = base
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        out.push((base, n));
        return out;
    }
    let mut stack: Vec<PathBuf> = vec![base.clone()];
    while let Some(dir) = stack.pop() {
        let rd = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                if !is_dir_excluded(&name, &[]) {
                    stack.push(path);
                }
            } else {
                let rel = path
                    .strip_prefix(&base)
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_else(|_| {
                        path.file_name()
                            .map(|x| x.to_string_lossy().to_string())
                            .unwrap_or_default()
                    });
                out.push((path, rel));
            }
        }
    }
    out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    out
}

fn prepare_out(out: &Path, log: &Logger) {
    if out.is_dir() {
        let n = fs::read_dir(out).map(|r| r.count()).unwrap_or(0);
        if n > 0 {
            log(&format!(
                "输出目录已存在且非空，将增量合并并覆盖更新的文件：{}",
                out.display()
            ));
        }
    } else if fs::create_dir_all(out).is_ok() {
        log(&format!("已创建输出目录：{}", out.display()));
    }
}

fn copy_one(
    src: &Path,
    dst: &Path,
    link: bool,
    fails: &mut Vec<(String, String)>,
    log: &Logger,
) -> (u64, &'static str) {
    let ssize = file_size(src);
    if dst.exists() {
        let dsz = fs::metadata(dst).map(|m| m.len()).unwrap_or(u64::MAX);
        let dts = file_time(dst).unwrap_or(SystemTime::UNIX_EPOCH);
        let sts = file_time(src).unwrap_or(SystemTime::UNIX_EPOCH);
        let floor = sts
            .checked_sub(Duration::from_secs(1))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if dsz == ssize && dts >= floor {
            return (ssize, "same");
        }
    }
    if let Some(d) = dst.parent() {
        let _ = fs::create_dir_all(d);
    }
    if link {
        let mut tmp = dst.to_path_buf();
        let name = dst
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        tmp.set_file_name(format!("{}.lk{}", name, std::process::id()));
        let _ = fs::remove_file(&tmp);
        if fs::hard_link(src, &tmp).is_ok() {
            if fs::rename(&tmp, dst).is_ok() {
                return (ssize, "link");
            }
            let _ = fs::remove_file(&tmp);
        }
    }
    match fs::copy(src, dst) {
        Ok(n) => (n, "copy"),
        Err(e) => {
            fails.push((src.to_string_lossy().to_string(), format!("{}", e)));
            log(&format!("  复制失败：{} ← {}", src.display(), e));
            (0, "fail")
        }
    }
}

/// 删除 `out_dir` 中不在 `expected_rels` 集合里的陈旧文件，并回收空子目录
fn cleanup_stale_files(out_dir: &Path, expected_rels: &HashSet<String>, log: &Logger) -> usize {
    if !out_dir.is_dir() {
        return 0;
    }
    let existing = walk(&out_dir.to_string_lossy());
    let mut removed = 0usize;
    for (p, rel) in existing {
        if !expected_rels.contains(&rel.to_lowercase()) && fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    // 自底向上清理空目录
    let _ = prune_empty_dirs(out_dir, false);
    if removed > 0 {
        log(&format!("已清理输出目录中 {} 个源目录已删除的陈旧文件", removed));
    }
    removed
}

fn prune_empty_dirs(dir: &Path, remove_self: bool) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    let mut empty = true;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if !prune_empty_dirs(&p, true) {
                empty = false;
            }
        } else {
            empty = false;
        }
    }
    if empty && remove_self {
        let _ = fs::remove_dir(dir);
    }
    empty
}

fn re_html_ref() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:\b(?:src|href|poster|data-src|data-original)\s*=\s*(?:"([^"]*)"|'([^']*)')|url\(\s*(?:"([^"]*)"|'([^']*)'|([^)"']*))\s*\))"#,
        )
        .unwrap()
    })
}

fn pct_decode_simple(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = |c: u8| match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            };
            if let (Some(x), Some(y)) = (h(b[i + 1]), h(b[i + 2])) {
                out.push(x * 16 + y);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn mark_ancestors(keep_dirs: &mut HashSet<String>, mut dir: &Path, root_abs: &Path) {
    let root_key = norm_key(&root_abs.to_string_lossy());
    loop {
        let cur = absolute(dir);
        let key = norm_key(&cur.to_string_lossy());
        keep_dirs.insert(key.clone());
        if key == root_key {
            break;
        }
        match dir.parent() {
            Some(par) if !par.as_os_str().is_empty() && par != dir => dir = par,
            _ => break,
        }
    }
}

/// 删除输出目录中「本身及其全部子文件夹下均无 `.html`/`.htm`」的文件夹。
/// 若某个无 HTML 的资源子目录（例如 `doc.assets/` 或 `images/`）正被其他 HTML 引用，则自动保护保留。
fn prune_dirs_without_html(out_dir: &Path, log: &Logger) -> usize {
    if !out_dir.is_dir() {
        return 0;
    }
    let root_abs = absolute(out_dir);
    let root_key = norm_key(&root_abs.to_string_lossy());
    let mut keep_dirs: HashSet<String> = HashSet::new();
    keep_dirs.insert(root_key.clone());

    let files = walk(&root_abs.to_string_lossy());
    let html_files: Vec<PathBuf> = files
        .into_iter()
        .filter(|(p, _)| matches!(ext_of(p).as_str(), "html" | "htm"))
        .map(|(p, _)| p)
        .collect();

    for html in &html_files {
        if let Some(par) = html.parent() {
            mark_ancestors(&mut keep_dirs, par, &root_abs);
            // 扫描该 HTML 引用的本地相对资源，保护其所在的资源子目录（如 *.assets / images）
            if let Ok(text) = fs::read_to_string(html) {
                for cap in re_html_ref().captures_iter(&text) {
                    let Some(m) = cap
                        .get(1)
                        .or_else(|| cap.get(2))
                        .or_else(|| cap.get(3))
                        .or_else(|| cap.get(4))
                        .or_else(|| cap.get(5))
                    else {
                        continue;
                    };
                    let val = m.as_str().trim();
                    let low = val.to_lowercase();
                    if val.is_empty()
                        || low.starts_with("http://")
                        || low.starts_with("https://")
                        || low.starts_with("data:")
                        || low.starts_with("//")
                        || low.starts_with('#')
                        || low.starts_with("mailto:")
                        || low.starts_with("javascript:")
                        || low.starts_with("file:")
                    {
                        continue;
                    }
                    let clean = val
                        .split('?')
                        .next()
                        .unwrap_or(val)
                        .split('#')
                        .next()
                        .unwrap_or(val);
                    let decoded = pct_decode_simple(clean).replace('/', "\\");
                    let target = if decoded.starts_with('\\') {
                        absolute(&root_abs.join(decoded.trim_start_matches('\\')))
                    } else {
                        absolute(&par.join(decoded))
                    };
                    if target.exists() && norm_key(&target.to_string_lossy()).starts_with(&root_key)
                    {
                        let target_dir = if target.is_dir() {
                            target.as_path()
                        } else {
                            target.parent().unwrap_or(par)
                        };
                        mark_ancestors(&mut keep_dirs, target_dir, &root_abs);
                    }
                }
            }
        }
    }

    fn sweep(dir: &Path, root_abs: &Path, keep_dirs: &HashSet<String>, log: &Logger) -> usize {
        let Ok(rd) = fs::read_dir(dir) else {
            return 0;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        let mut pruned = 0usize;
        for p in entries {
            if !p.is_dir() {
                continue;
            }
            let key = norm_key(&absolute(&p).to_string_lossy());
            if !keep_dirs.contains(&key) {
                let rel = p
                    .strip_prefix(root_abs)
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_else(|_| p.to_string_lossy().to_string());
                match fs::remove_dir_all(&p) {
                    Ok(_) => {
                        pruned += 1;
                        log(&format!("  已删除无 HTML 文件夹：{}", rel));
                    }
                    Err(e) => {
                        log(&format!("  删除文件夹失败：{} ← {}", rel, e));
                    }
                }
            } else {
                pruned += sweep(&p, root_abs, keep_dirs, log);
            }
        }
        pruned
    }

    let pruned = sweep(&root_abs, &root_abs, &keep_dirs, log);
    if pruned > 0 {
        log(&format!("已清理 {} 个不含 HTML 的文件夹", pruned));
    }
    pruned
}

/// 并发批量复制/硬链接（文件数 >= 16 时自动启用 4 线程 I/O 池）
fn copy_batch_parallel(
    files: &[(PathBuf, String)],
    out: &Path,
    link: bool,
    cancel: &Arc<AtomicBool>,
    log: &Logger,
    emit: &Emit,
) -> (usize, u64, usize, usize, usize, Vec<(String, String)>, bool) {
    let total = files.len();
    if total == 0 {
        return (0, 0, 0, 0, 0, vec![], false);
    }
    let workers = if total >= 16 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 6)
    } else {
        1
    };

    let next_idx = AtomicUsize::new(0);
    let done_cnt = AtomicUsize::new(0);
    let stats_lock = Mutex::new((0usize, 0u64, 0usize, 0usize, 0usize, Vec::<(String, String)>::new()));

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut local_copied = 0usize;
                let mut local_bytes = 0u64;
                let mut local_copy = 0usize;
                let mut local_same = 0usize;
                let mut local_link = 0usize;
                let mut local_fails: Vec<(String, String)> = Vec::new();

                loop {
                    if cancel.load(Ordering::SeqCst) {
                        break;
                    }
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let (src, rel) = &files[idx];
                    let (sz, how) = copy_one(src, &out.join(rel), link, &mut local_fails, log);
                    local_bytes += sz;
                    local_copied += 1;
                    match how {
                        "copy" => local_copy += 1,
                        "same" => local_same += 1,
                        "link" => local_link += 1,
                        _ => {}
                    }
                    let d = done_cnt.fetch_add(1, Ordering::Relaxed) + 1;
                    if d == total || d % 4 == 0 {
                        (emit)(Event::Prog(d, total));
                    }
                    if d % 100 == 0 {
                        log(&format!("  已处理 {}/{}", d, total));
                    }
                }
                let mut g = stats_lock.lock().unwrap();
                g.0 += local_copied;
                g.1 += local_bytes;
                g.2 += local_copy;
                g.3 += local_same;
                g.4 += local_link;
                g.5.extend(local_fails);
            });
        }
    });

    let cancelled = cancel.load(Ordering::SeqCst);
    let (copied, bytes, n_copy, n_same, n_link, fails) = stats_lock.into_inner().unwrap();
    (copied, bytes, n_copy, n_same, n_link, fails, cancelled)
}

pub fn run(cfg: Cfg, cancel: Arc<AtomicBool>, emit: Emit) {
    let t0 = Instant::now();
    let log_dir = sibling_out(&cfg.src, REPORT_DIR_NAME);
    let _ = fs::create_dir_all(&log_dir);
    let log_dir = if log_dir.is_dir() {
        log_dir
    } else {
        work_dir().join("logs")
    };
    let log_path = log_dir.join(format!("处理日志_{}_{}.log", cfg.mode.tag(), now_stamp()));
    let em = emit.clone();
    let logger = make_file_logger(log_path.clone(), move |line| {
        (em)(Event::Log(line));
    });
    let log = logger.clone();

    let out_name = cfg.mode.out_dir_name(&cfg.product);
    let out = sibling_out(&cfg.src, &out_name);
    let out_disp = if out_name.is_empty() {
        String::new()
    } else {
        out.to_string_lossy().to_string()
    };

    let mut s = Summary {
        mode_tag: cfg.mode.tag().to_string(),
        out: out_disp,
        log: log_path.to_string_lossy().to_string(),
        ..Default::default()
    };

    let mut fails: Vec<(String, String)> = vec![];
    let mut bytes = 0u64;

    match cfg.mode {
        Mode::Pdf => {
            let files: Vec<(PathBuf, String)> = walk(&cfg.src)
                .into_iter()
                .filter(|(p, _)| ext_of(p) == "pdf")
                .collect();
            log(&format!("开始整理纯 PDF 版：发现 {} 个 PDF", files.len()));
            log(&format!("输出到：{}", out.display()));
            if files.is_empty() {
                log("没有找到 .pdf 文件，请先跑一遍导出。");
            } else {
                prepare_out(&out, &log);
            }
            s.total = files.len();
            let expected: HashSet<String> = files.iter().map(|(_, r)| r.to_lowercase()).collect();
            let (copied, b, n_copy, n_same, n_link, f, cancelled) =
                copy_batch_parallel(&files, &out, cfg.link, &cancel, &log, &emit);
            s.copied = copied;
            bytes = b;
            s.n_copy = n_copy;
            s.n_same = n_same;
            s.n_link = n_link;
            fails = f;
            s.cancelled = cancelled;
            if s.cancelled {
                log("已取消");
            }
            if !s.cancelled && cfg.clean_stale && out.is_dir() {
                s.cleaned = cleanup_stale_files(&out, &expected, &log);
            }
            if s.total > 0 {
                log(&format!(
                    "PDF 整理完成：{} 个文件，{}，失败 {}（新建 {} / 未变化跳过 {} / 硬链接 {}）",
                    s.copied,
                    format_bytes(bytes),
                    fails.len(),
                    s.n_copy,
                    s.n_same,
                    s.n_link
                ));
            }
        }
        Mode::Dates => {
            let ep = emit.clone();
            let r = crate::checks::check_dates(&cfg.src, &log, &cancel, &move |d, t| {
                (ep)(Event::Prog(d, t));
            });
            s.total = r.md_total;
            s.copied = r.exports;
            s.report = r.report.clone();
            s.removed = r.missing;
            s.stale_mds = r.stale_mds.clone();
            s.line = format!(
                "日期检测：文档 {} 个 · 产物 {} 个 · 需重导 {} 条（{} 篇文档）· 正常 {} 个 · 缺产物 {} 条",
                r.md_total,
                r.exports,
                r.early.len(),
                r.stale_mds.len(),
                r.late.len(),
                r.missing
            );
            if r.early.is_empty() {
                s.notes
                    .push("没有需要重导的文件，所有产物都不早于文档。".into());
            }
            for it in r.early.iter().take(200) {
                s.items.push((
                    it.file.clone(),
                    format!("文档 {} · 产物 {}（{}）", it.doc_time, it.ex_time, it.kind),
                ));
            }
        }
        Mode::FixImg => {
            let ep = emit.clone();
            let r = crate::checks::fix_images(&cfg.src, !cfg.dry, &log, &cancel, &move |d, t| {
                (ep)(Event::Prog(d, t));
            });
            s.total = r.html_total;
            s.copied = r.fixed;
            s.removed = r.missing.len();
            s.report = r.report.clone();
            s.n_copy = r.copied;
            s.line = format!(
                "图片路径检查：HTML {} 个 · 引用 {} 处 · {} {} 处 · 补图 {} 个 · 缺失 {} 处",
                r.html_total,
                r.refs,
                if r.applied { "已修复" } else { "需修复" },
                r.fixed,
                r.copied,
                r.missing.len()
            );
            if r.fixed == 0 && r.missing.is_empty() {
                s.notes
                    .push("所有图片引用都是可用的相对路径，未做改动。".into());
            }
            for it in r.missing.iter().take(200) {
                s.items
                    .push((it.html.clone(), format!("{} ← {}", it.r#ref, it.why)));
            }
        }
        Mode::CheckMdImg => {
            let ep = emit.clone();
            let r = crate::checks::check_md_images(&cfg.src, &log, &cancel, &move |d, t| {
                (ep)(Event::Prog(d, t));
            });
            s.total = r.md_total;
            s.copied = r.refs;
            s.removed = r.missing.len();
            s.report = r.report.clone();
            s.line = format!(
                "MD 断图预检：文档 {} 篇 · 本地图片引用 {} 处 · 断图 {} 处（涉及 {} 篇文档）",
                r.md_total,
                r.refs,
                r.missing.len(),
                r.broken_docs
            );
            if r.missing.is_empty() {
                s.notes.push("所有 Markdown 本地图片引用均存在，无断图。".into());
            }
            for it in r.missing.iter().take(200) {
                s.items
                    .push((format!("{}:{}", it.md, it.line), format!("缺失：{}", it.r#ref)));
            }
        }
        Mode::Html => {
            let mut excluded: HashSet<&'static str> = HashSet::from(["md", "pdf"]);
            excluded.extend(VIDEO_EXT.iter().copied());
            if cfg.drop_nonweb {
                excluded.extend(NONWEB_EXT.iter().copied());
            }
            let all = walk(&cfg.src);
            let mut keep: Vec<(PathBuf, String)> = Vec::with_capacity(all.len());
            let mut skip: Vec<(PathBuf, String)> = Vec::new();
            for (p, rel) in all {
                let ext = ext_of(&p);
                if excluded.contains(ext.as_str()) {
                    skip.push((p, rel));
                } else {
                    keep.push((p, rel));
                }
            }
            log(&format!(
                "开始整理纯 HTML 版：共 {} 个文件，保留 {} 个，过滤 {} 个（.md / .pdf / 视频{}）",
                keep.len() + skip.len(),
                keep.len(),
                skip.len(),
                if cfg.drop_nonweb {
                    " / 压缩包数据库等非网页文件"
                } else {
                    ""
                }
            ));
            let mut by_ext: BTreeMap<String, usize> = BTreeMap::new();
            for (p, _) in &skip {
                *by_ext.entry(format!(".{}", ext_of(p))).or_insert(0) += 1;
            }
            if !by_ext.is_empty() {
                let detail: Vec<String> = by_ext
                    .iter()
                    .map(|(k, v)| format!("{} {} 个", k, v))
                    .collect();
                log(&format!("过滤明细：{}", detail.join("，")));
            }
            log(&format!("输出到：{}", out.display()));
            if keep.is_empty() {
                log("没有可保留的文件，请先跑一遍导出。");
            } else {
                prepare_out(&out, &log);
            }
            s.total = keep.len();
            s.removed = skip.len();

            let expected: HashSet<String>;
            if cfg.convert_webp && !keep.is_empty() {
                let quality = if cfg.webp_quality == 0 {
                    82
                } else {
                    cfg.webp_quality.clamp(10, 100)
                };
                let webp_plan = crate::webp_conv::plan_webp_targets(&keep);
                log(&format!(
                    "已开启 WebP 图片压缩（质量 {}）：计划评估 {} 张光栅图片（自动跳过 GIF/SVG/ICO/WebP）",
                    quality,
                    webp_plan.len()
                ));

                let total = keep.len();
                let workers = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(2, 8);
                let next_idx = AtomicUsize::new(0);
                let done_cnt = AtomicUsize::new(0);
                let out_abs = absolute(&out);
                let agg_lock = Mutex::new((
                    0usize,
                    0u64,
                    0usize,
                    0usize,
                    0usize,
                    0usize,
                    0u64,
                    0u64,
                    Vec::<(String, String)>::new(),
                    HashSet::<String>::with_capacity(total),
                    std::collections::HashMap::<String, String>::new(),
                ));

                std::thread::scope(|scope| {
                    for _ in 0..workers {
                        scope.spawn(|| {
                            let mut l_copied = 0usize;
                            let mut l_bytes = 0u64;
                            let mut l_copy = 0usize;
                            let mut l_same = 0usize;
                            let mut l_link = 0usize;
                            let mut l_webp = 0usize;
                            let mut l_wsrc = 0u64;
                            let mut l_wout = 0u64;
                            let mut l_fails: Vec<(String, String)> = Vec::new();
                            let mut l_expected: Vec<String> = Vec::new();
                            let mut l_conv_map: Vec<(String, String)> = Vec::new();

                            loop {
                                if cancel.load(Ordering::SeqCst) {
                                    break;
                                }
                                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                                if idx >= total {
                                    break;
                                }
                                let (src, rel) = &keep[idx];
                                let rel_low = rel.to_lowercase();
                                if let Some(webp_rel) = webp_plan.get(&rel_low) {
                                    let dst_webp = out.join(webp_rel);
                                    let dst_orig = out.join(rel);
                                    match crate::webp_conv::convert_image_to_webp(
                                        src, &dst_webp, &dst_orig, quality,
                                    ) {
                                        Ok(crate::webp_conv::ConvertOutcome::Converted {
                                            src_bytes,
                                            webp_bytes,
                                        }) => {
                                            l_bytes += webp_bytes;
                                            l_copied += 1;
                                            l_copy += 1;
                                            l_webp += 1;
                                            l_wsrc += src_bytes;
                                            l_wout += webp_bytes;
                                            l_expected.push(webp_rel.to_lowercase());
                                            let orig_key = norm_key(
                                                &absolute(&out_abs.join(rel)).to_string_lossy(),
                                            );
                                            let new_fname = Path::new(webp_rel)
                                                .file_name()
                                                .map(|x| x.to_string_lossy().to_string())
                                                .unwrap_or_default();
                                            l_conv_map.push((orig_key, new_fname));
                                        }
                                        Ok(crate::webp_conv::ConvertOutcome::SkippedSame {
                                            src_bytes,
                                            webp_bytes,
                                        }) => {
                                            l_bytes += webp_bytes;
                                            l_copied += 1;
                                            l_same += 1;
                                            l_webp += 1;
                                            l_wsrc += src_bytes;
                                            l_wout += webp_bytes;
                                            l_expected.push(webp_rel.to_lowercase());
                                            let orig_key = norm_key(
                                                &absolute(&out_abs.join(rel)).to_string_lossy(),
                                            );
                                            let new_fname = Path::new(webp_rel)
                                                .file_name()
                                                .map(|x| x.to_string_lossy().to_string())
                                                .unwrap_or_default();
                                            l_conv_map.push((orig_key, new_fname));
                                        }
                                        Ok(crate::webp_conv::ConvertOutcome::KeptOriginal)
                                        | Err(_) => {
                                            let (sz, how) = copy_one(
                                                src,
                                                &dst_orig,
                                                cfg.link,
                                                &mut l_fails,
                                                &log,
                                            );
                                            l_bytes += sz;
                                            l_copied += 1;
                                            match how {
                                                "copy" => l_copy += 1,
                                                "same" => l_same += 1,
                                                "link" => l_link += 1,
                                                _ => {}
                                            }
                                            l_expected.push(rel_low);
                                        }
                                    }
                                } else {
                                    let (sz, how) =
                                        copy_one(src, &out.join(rel), cfg.link, &mut l_fails, &log);
                                    l_bytes += sz;
                                    l_copied += 1;
                                    match how {
                                        "copy" => l_copy += 1,
                                        "same" => l_same += 1,
                                        "link" => l_link += 1,
                                        _ => {}
                                    }
                                    l_expected.push(rel_low);
                                }

                                let d = done_cnt.fetch_add(1, Ordering::Relaxed) + 1;
                                if d == total || d % 4 == 0 {
                                    emit(Event::Prog(d, total));
                                }
                                if d % 100 == 0 {
                                    log(&format!("  已处理 {}/{}", d, total));
                                }
                            }

                            let mut g = agg_lock.lock().unwrap();
                            g.0 += l_copied;
                            g.1 += l_bytes;
                            g.2 += l_copy;
                            g.3 += l_same;
                            g.4 += l_link;
                            g.5 += l_webp;
                            g.6 += l_wsrc;
                            g.7 += l_wout;
                            g.8.extend(l_fails);
                            g.9.extend(l_expected);
                            for (k, v) in l_conv_map {
                                g.10.insert(k, v);
                            }
                        });
                    }
                });

                let (
                    copied,
                    b,
                    n_copy,
                    n_same,
                    n_link,
                    w_cnt,
                    w_src,
                    w_out,
                    f,
                    exp,
                    converted_abs_map,
                ) = agg_lock.into_inner().unwrap();
                s.copied = copied;
                bytes = b;
                s.n_copy = n_copy;
                s.n_same = n_same;
                s.n_link = n_link;
                s.webp_converted = w_cnt;
                s.webp_src_bytes = w_src;
                s.webp_out_bytes = w_out;
                fails = f;
                expected = exp;
                s.cancelled = cancel.load(Ordering::SeqCst);

                if !s.cancelled && !converted_abs_map.is_empty() && out.is_dir() {
                    let htmls: Vec<PathBuf> = walk(&out_abs.to_string_lossy())
                        .into_iter()
                        .filter(|(p, _)| matches!(ext_of(p).as_str(), "html" | "htm"))
                        .map(|(p, _)| p)
                        .collect();
                    let ref_total = AtomicUsize::new(0);
                    let next_h = AtomicUsize::new(0);
                    let h_workers = workers.min(htmls.len().max(1));
                    std::thread::scope(|scope| {
                        for _ in 0..h_workers {
                            scope.spawn(|| loop {
                                if cancel.load(Ordering::SeqCst) {
                                    break;
                                }
                                let idx = next_h.fetch_add(1, Ordering::Relaxed);
                                if idx >= htmls.len() {
                                    break;
                                }
                                if let Ok(n) = crate::webp_conv::rewrite_html_file(
                                    &htmls[idx],
                                    &out_abs,
                                    &converted_abs_map,
                                ) {
                                    ref_total.fetch_add(n, Ordering::Relaxed);
                                }
                            });
                        }
                    });
                    s.webp_html_refs = ref_total.load(Ordering::Relaxed);
                }

                if s.webp_converted > 0 {
                    let saved = s.webp_src_bytes.saturating_sub(s.webp_out_bytes);
                    let pct = if s.webp_src_bytes > 0 {
                        (saved as f64 / s.webp_src_bytes as f64) * 100.0
                    } else {
                        0.0
                    };
                    log(&format!(
                        "WebP 图片压缩：{} 张（原 {} → {}，节省 {} / {:.1}%），同步改写 HTML 引用 {} 处",
                        s.webp_converted,
                        format_bytes(s.webp_src_bytes),
                        format_bytes(s.webp_out_bytes),
                        format_bytes(saved),
                        pct,
                        s.webp_html_refs
                    ));
                }
            } else {
                expected = keep.iter().map(|(_, r)| r.to_lowercase()).collect();
                let (copied, b, n_copy, n_same, n_link, f, cancelled) =
                    copy_batch_parallel(&keep, &out, cfg.link, &cancel, &log, &emit);
                s.copied = copied;
                bytes = b;
                s.n_copy = n_copy;
                s.n_same = n_same;
                s.n_link = n_link;
                fails = f;
                s.cancelled = cancelled;
            }
            if s.cancelled {
                log("已取消");
            }
            if !s.cancelled && cfg.clean_stale && out.is_dir() {
                s.cleaned = cleanup_stale_files(&out, &expected, &log);
            }
            if !s.cancelled && cfg.prune_no_html_dirs && out.is_dir() {
                s.pruned_dirs = prune_dirs_without_html(&out, &log);
            }
            if s.total > 0 {
                log(&format!(
                    "HTML 整理完成：保留 {} 个文件，{}，过滤 {} 个，删除无 HTML 目录 {} 个，失败 {}（新建 {} / 未变化跳过 {} / 硬链接 {}）",
                    s.copied,
                    format_bytes(bytes),
                    s.removed,
                    s.pruned_dirs,
                    fails.len(),
                    s.n_copy,
                    s.n_same,
                    s.n_link
                ));
            }
        }
    }

    s.bytes = bytes;
    s.fails = fails;
    s.elapsed = t0.elapsed().as_secs_f64();
    emit(Event::Done(Box::new(s)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn organize_pdf_incremental_and_clean_stale() {
        let root = std::env::temp_dir().join(format!("typora_batch_org_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("docs");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.pdf"), b"%PDF-1.7 a").unwrap();
        fs::write(src.join("sub/b.pdf"), b"%PDF-1.7 b").unwrap();
        fs::write(src.join("a.md"), b"# hello").unwrap();

        let out_dir = root.join("docs-纯PDF版本上传网盘");
        fs::create_dir_all(&out_dir).unwrap();
        fs::write(out_dir.join("stale.pdf"), b"old").unwrap();

        let done: Arc<Mutex<Option<Summary>>> = Arc::new(Mutex::new(None));
        let done2 = done.clone();
        run(
            Cfg {
                src: src.to_string_lossy().to_string(),
                product: "docs".into(),
                mode: Mode::Pdf,
                drop_nonweb: false,
                link: false,
                clean_stale: true,
                prune_no_html_dirs: false,
                convert_webp: false,
                webp_quality: 82,
                dry: false,
            },
            Arc::new(AtomicBool::new(false)),
            Arc::new(move |ev| {
                if let Event::Done(s) = ev {
                    *done2.lock().unwrap() = Some(*s);
                }
            }),
        );

        let s = done.lock().unwrap().clone().unwrap();
        assert_eq!(s.copied, 2);
        assert_eq!(s.n_copy, 2);
        assert_eq!(s.cleaned, 1);
        assert!(!out_dir.join("stale.pdf").exists());
        assert!(out_dir.join("sub/b.pdf").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn organize_html_prunes_dirs_without_html_and_keeps_referenced_assets() {
        let root = std::env::temp_dir().join(format!("typora_batch_html_prune_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("docs");

        // 1. 含嵌套 HTML 的目录：父目录本身无 html，但子目录有 html -> 保留整条路径
        fs::create_dir_all(src.join("chapter1/section1")).unwrap();
        fs::write(
            src.join("chapter1/section1/index.html"),
            "<!doctype html><html><body><img src=\"index.assets/pic.png\"></body></html>",
        )
        .unwrap();
        // 2. 被 HTML 引用的资源子目录 -> 保护保留
        fs::create_dir_all(src.join("chapter1/section1/index.assets")).unwrap();
        fs::write(src.join("chapter1/section1/index.assets/pic.png"), b"PNG").unwrap();
        // 3. 同级未被引用的无 HTML 子目录 -> 删除
        fs::create_dir_all(src.join("chapter1/orphan_sub")).unwrap();
        fs::write(src.join("chapter1/orphan_sub/unused.png"), b"PNG").unwrap();
        // 4. 整棵子树均无 HTML（仅含图片/子目录/视频）-> 整棵删除
        fs::create_dir_all(src.join("video_only/nested")).unwrap();
        fs::write(src.join("video_only/demo.mp4"), b"MP4").unwrap();
        fs::write(src.join("video_only/nested/cover.jpg"), b"JPG").unwrap();

        let out_dir = root.join("docs-纯HTML版本上传官网");
        let done: Arc<Mutex<Option<Summary>>> = Arc::new(Mutex::new(None));
        let done2 = done.clone();
        run(
            Cfg {
                src: src.to_string_lossy().to_string(),
                product: "docs".into(),
                mode: Mode::Html,
                drop_nonweb: false,
                link: false,
                clean_stale: false,
                prune_no_html_dirs: true,
                convert_webp: false,
                webp_quality: 82,
                dry: false,
            },
            Arc::new(AtomicBool::new(false)),
            Arc::new(move |ev| {
                if let Event::Done(s) = ev {
                    *done2.lock().unwrap() = Some(*s);
                }
            }),
        );

        let s = done.lock().unwrap().clone().unwrap();
        assert_eq!(s.pruned_dirs, 2); // orphan_sub + video_only
        assert!(out_dir.join("chapter1/section1/index.html").is_file());
        assert!(out_dir.join("chapter1/section1/index.assets/pic.png").is_file());
        assert!(!out_dir.join("chapter1/orphan_sub").exists());
        assert!(!out_dir.join("video_only").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn organize_html_converts_images_to_webp_and_keeps_referenced_assets() {
        let root = std::env::temp_dir().join(format!("typora_batch_org_webp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("docs");
        fs::create_dir_all(src.join("post/post.assets")).unwrap();

        let mut img = image::RgbaImage::new(256, 256);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgba([
                ((x * 5) % 256) as u8,
                ((y * 3) % 256) as u8,
                ((x + y) % 256) as u8,
                255,
            ]);
        }
        img.save(src.join("post/post.assets/shot.png")).unwrap();
        fs::write(
            src.join("post/index.html"),
            "<!doctype html><html><body><img src=\"post.assets/shot.png\"></body></html>",
        )
        .unwrap();

        let out_dir = root.join("docs-纯HTML版本上传官网");
        let done: Arc<Mutex<Option<Summary>>> = Arc::new(Mutex::new(None));
        let done2 = done.clone();
        run(
            Cfg {
                src: src.to_string_lossy().to_string(),
                product: "docs".into(),
                mode: Mode::Html,
                drop_nonweb: false,
                link: false,
                clean_stale: true,
                prune_no_html_dirs: true,
                convert_webp: true,
                webp_quality: 80,
                dry: false,
            },
            Arc::new(AtomicBool::new(false)),
            Arc::new(move |ev| {
                if let Event::Done(s) = ev {
                    *done2.lock().unwrap() = Some(*s);
                }
            }),
        );

        let s = done.lock().unwrap().clone().unwrap();
        assert_eq!(s.webp_converted, 1);
        assert!(s.webp_out_bytes < s.webp_src_bytes);
        assert_eq!(s.webp_html_refs, 1);
        assert!(out_dir.join("post/post.assets/shot.webp").is_file());
        assert!(!out_dir.join("post/post.assets/shot.png").exists());
        let html = fs::read_to_string(out_dir.join("post/index.html")).unwrap();
        assert!(html.contains("post.assets/shot.webp"), "{}", html);

        let _ = fs::remove_dir_all(&root);
    }
}
