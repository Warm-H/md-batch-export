//! 整理：生成纯 PDF 版（传网盘）与纯 HTML 版（传官网），含增量跳过与硬链接。
use crate::engine::Logger;
use crate::util::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

pub const VIDEO_EXT: &[&str] = &[
    "mp4", "avi", "mov", "mkv", "wmv", "flv", "webm", "m4v", "rmvb", "rm", "mpg", "mpeg", "ts",
    "3gp", "ogv", "vob", "f4v",
];
/// 非网页资产（可选排除：压缩包、数据库、可执行文件等）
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
}

impl Mode {
    pub fn tag(&self) -> &'static str {
        match self {
            Mode::Pdf => "纯PDF版",
            Mode::Html => "纯HTML版",
            Mode::Dates => "日期检测",
            Mode::FixImg => "图片路径检查",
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
    /// 图片检查：只检测不改
    pub dry: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub mode_tag: String,
    pub out: String,
    pub copied: usize,
    pub removed: usize,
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
    /// 附带说明（如「需重导 0 个」）
    pub notes: Vec<String>,
    /// 明细清单（文件, 说明）
    pub items: Vec<(String, String)>,
}

impl Summary {
    pub fn headline(&self) -> String {
        if !self.line.is_empty() {
            return self.line.clone();
        }
        let mut s = format!(
            "{}：处理 {} 个文件 · {} · 清理 {} 个 · 失败 {}",
            self.mode_tag,
            self.copied,
            mb(self.bytes),
            self.removed,
            self.fails.len()
        );
        s.push_str(&format!(
            " · 新建 {} / 未变化 {} / 硬链接 {}",
            self.n_copy, self.n_same, self.n_link
        ));
        s.push_str(&format!(" · 耗时 {}", hms(self.elapsed)));
        s
    }
}

pub fn mb(b: u64) -> String {
    let m = b as f64 / 1024.0 / 1024.0;
    if m >= 1024.0 {
        format!("{:.2} GB", m / 1024.0)
    } else {
        format!("{:.1} MB", m)
    }
}

/// 源目录的最后一段名字，作为「产品名」默认值
pub fn product_of(src: &str) -> String {
    let t = src.trim_end_matches(['\\', '/']);
    Path::new(t)
        .file_name()
        .map(|x| x.to_string_lossy().to_string())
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

fn ext_of(p: &Path) -> String {
    p.extension()
        .map(|x| x.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// 递归列出目录下所有文件：(绝对路径, 相对路径)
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
                stack.push(path);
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
                "输出目录已存在且非空，将合并并覆盖同名文件：{}",
                out.display()
            ));
        }
    } else if fs::create_dir_all(out).is_ok() {
        log(&format!("已创建输出目录：{}", out.display()));
    }
}

/// 复制单个文件；返回 (字节数, 状态 copy/same/link/fail)
fn copy_one(
    src: &Path,
    dst: &Path,
    link: bool,
    fails: &mut Vec<(String, String)>,
    log: &Logger,
) -> (u64, &'static str) {
    let ssize = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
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
        // 先链到临时名再原子替换，避免留下半成品
        let mut tmp = dst.to_path_buf();
        let name = dst
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        tmp.set_file_name(format!("{}.lk", name));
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
            fails.push((
                src.to_string_lossy().to_string(),
                format!("{}", e),
            ));
            log(&format!("  复制失败：{} ← {}", src.display(), e));
            (0, "fail")
        }
    }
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
    let lp = log_path.clone();
    let em = emit.clone();
    let logger: Logger = Arc::new(move |m: &str| {
        let line = format!("[{}] {}", now_hm(), m);
        (em)(Event::Log(line.clone()));
        if let Ok(mut f) = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&lp)
        {
            use std::io::Write as _;
            let _ = f.write_all(line.as_bytes());
            let _ = f.write_all(b"\n");
        }
    });
    let log = logger.clone();

    let out_name = cfg.mode.out_dir_name(&cfg.product);
    let out = sibling_out(&cfg.src, &out_name);
    // 日期检测 / 图片检查不产出目录，这里留空，免得界面上显示一个无关的路径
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
            log(&format!(
                "开始整理纯 PDF 版：发现 {} 个 PDF",
                files.len()
            ));
            log(&format!("输出到：{}", out.display()));
            if files.is_empty() {
                log("没有找到 .pdf 文件，请先跑一遍导出。");
            } else {
                prepare_out(&out, &log);
            }
            s.total = files.len();
            for (i, (src, rel)) in files.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    log("已取消");
                    s.cancelled = true;
                    break;
                }
                let (sz, how) = copy_one(src, &out.join(rel), cfg.link, &mut fails, &log);
                bytes += sz;
                s.copied += 1;
                match how {
                    "copy" => s.n_copy += 1,
                    "same" => s.n_same += 1,
                    "link" => s.n_link += 1,
                    _ => {}
                }
                emit(Event::Prog(i + 1, files.len()));
                if (i + 1) % 50 == 0 {
                    log(&format!("  已处理 {}/{}", i + 1, files.len()));
                }
            }
            if s.total > 0 {
                log(&format!(
                    "PDF 整理完成：{} 个文件，{}，失败 {}（新建 {} / 未变化跳过 {} / 硬链接 {}）",
                    s.copied,
                    mb(bytes),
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
            s.line = format!(
                "日期检测：文档 {} 个 · 产物 {} 个 · 需重导 {} 个 · 正常 {} 个 · 缺产物 {} 个",
                r.md_total,
                r.exports,
                r.early.len(),
                r.late.len(),
                r.missing
            );
            if r.early.is_empty() {
                s.notes.push("没有需要重导的文件，所有产物都不早于文档。".into());
            }
            for it in r.early.iter().take(200) {
                s.items.push((
                    it.file.clone(),
                    format!("文档 {} · 产物 {}（{}）", it.doc_date, it.ex_date, it.kind),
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
                s.notes.push("所有图片引用都是可用的相对路径，未做改动。".into());
            }
            for it in r.missing.iter().take(200) {
                s.items.push((it.html.clone(), format!("{} ← {}", it.r#ref, it.why)));
            }
        }
        Mode::Html => {
            let mut excluded: Vec<String> =
                vec!["md".into(), "pdf".into()];
            excluded.extend(VIDEO_EXT.iter().map(|x| x.to_string()));
            if cfg.drop_nonweb {
                excluded.extend(NONWEB_EXT.iter().map(|x| x.to_string()));
            }
            let all = walk(&cfg.src);
            let mut keep: Vec<(PathBuf, String)> = vec![];
            let mut skip: Vec<(PathBuf, String)> = vec![];
            for (p, rel) in all {
                if excluded.contains(&ext_of(&p)) {
                    skip.push((p, rel));
                } else {
                    keep.push((p, rel));
                }
            }
            log(&format!(
                "开始整理纯 HTML 版：共 {} 个文件，保留 {} 个，清理 {} 个（.md / .pdf / 视频{}）",
                keep.len() + skip.len(),
                keep.len(),
                skip.len(),
                if cfg.drop_nonweb {
                    " / 压缩包数据库等非网页文件"
                } else {
                    ""
                }
            ));
            let mut by_ext: std::collections::BTreeMap<String, usize> = Default::default();
            for (p, _) in &skip {
                *by_ext.entry(format!(".{}", ext_of(p))).or_insert(0) += 1;
            }
            let detail: Vec<String> = by_ext
                .iter()
                .map(|(k, v)| format!("{} {} 个", k, v))
                .collect();
            log(&format!("清理明细：{}", detail.join("，")));
            log(&format!("输出到：{}", out.display()));
            if keep.is_empty() {
                log("没有可保留的文件，请先跑一遍导出。");
            } else {
                prepare_out(&out, &log);
            }
            s.total = keep.len();
            s.removed = skip.len();
            for (i, (src, rel)) in keep.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    log("已取消");
                    s.cancelled = true;
                    break;
                }
                let (sz, how) = copy_one(src, &out.join(rel), cfg.link, &mut fails, &log);
                bytes += sz;
                s.copied += 1;
                match how {
                    "copy" => s.n_copy += 1,
                    "same" => s.n_same += 1,
                    "link" => s.n_link += 1,
                    _ => {}
                }
                emit(Event::Prog(i + 1, keep.len()));
                if (i + 1) % 100 == 0 {
                    log(&format!("  已处理 {}/{}", i + 1, keep.len()));
                }
            }
            if s.total > 0 {
                log(&format!(
                    "HTML 整理完成：保留 {} 个文件，{}，清理 {} 个，失败 {}（新建 {} / 未变化跳过 {} / 硬链接 {}）",
                    s.copied,
                    mb(bytes),
                    s.removed,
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
