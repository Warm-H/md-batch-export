//! 通用工具：时间格式化、路径规范化、原子写、缓冲日志、文件比对与目录扫描。
use chrono::{DateTime, Local};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

pub type Logger = Arc<dyn Fn(&str) + Send + Sync>;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

// ---------------- 时间 ----------------
pub fn now_hm() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

pub fn now_stamp() -> String {
    Local::now().format("%Y%m%d_%H%M%S").to_string()
}

pub fn now_full() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn datetime_of(t: SystemTime) -> String {
    let dt: DateTime<Local> = t.into();
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn hms(sec: f64) -> String {
    let s = sec.max(0.0) as i64;
    if s >= 3600 {
        format!("{} 小时 {:02} 分", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{} 分 {:02} 秒", s / 60, s % 60)
    } else {
        format!("{} 秒", s)
    }
}

pub fn format_bytes(b: u64) -> String {
    let f = b as f64;
    if f >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} GB", f / 1024.0 / 1024.0 / 1024.0)
    } else if f >= 1024.0 * 1024.0 {
        format!("{:.1} MB", f / 1024.0 / 1024.0)
    } else if f >= 1024.0 {
        format!("{:.1} KB", f / 1024.0)
    } else {
        format!("{} B", b)
    }
}

// ---------------- 字符串安全截断 ----------------
pub fn clip(s: &str, max_chars: usize) -> String {
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let ch: Vec<char> = s.chars().collect();
    if ch.len() <= max_chars {
        return s.to_string();
    }
    let tail: String = ch[ch.len() - (max_chars - 1)..].iter().collect();
    format!("…{}", tail)
}

pub fn mid(s: &str, max_chars: usize) -> String {
    if max_chars <= 4 {
        return s.chars().take(max_chars).collect();
    }
    let ch: Vec<char> = s.chars().collect();
    if ch.len() <= max_chars {
        return s.to_string();
    }
    let half = (max_chars - 1) / 2;
    let head: String = ch[..half].iter().collect();
    let tail: String = ch[ch.len() - (max_chars - 1 - half)..].iter().collect();
    format!("{}…{}", head, tail)
}

// ---------------- 路径处理 ----------------
/// 规整为绝对路径（手工消除 `.` / `..` 并去除 `\\?\` 前缀）。
/// Windows 上不能直接用 `fs::canonicalize`，其返回的 `\\?\C:\...` 会让 Typora 拼出
/// `file:////?/C:/...` 导致本地图片全部裂图。
pub fn absolute(p: &Path) -> PathBuf {
    let base = if p.is_absolute() {
        p.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(c) => c.join(p),
            Err(_) => p.to_path_buf(),
        }
    };
    let mut out = PathBuf::new();
    for comp in base.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Prefix(pre) => {
                let s = pre.as_os_str().to_string_lossy();
                let clean = s.strip_prefix(r"\\?\").unwrap_or(&s);
                out.push(clean);
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// 统一比较用的 Windows 路径规范化形式（小写 + 反斜杠）
pub fn norm_key(p: &str) -> String {
    let s = p
        .trim()
        .trim_start_matches(r"\\?\")
        .replace('/', "\\");
    s.trim_end_matches('\\').to_lowercase()
}

pub fn ext_of(p: &Path) -> String {
    p.extension()
        .map(|x| x.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

pub fn stem_of(p: &str) -> String {
    Path::new(p)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

pub fn file_time(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).ok().and_then(|m| m.modified().ok())
}

pub fn file_size(p: &Path) -> u64 {
    fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

pub fn work_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
    let d = PathBuf::from(base).join("TyporaBatchExportRS");
    let _ = fs::create_dir_all(d.join("logs"));
    d
}

pub fn with_ext(md: &str, ext: &str) -> PathBuf {
    let p = Path::new(md);
    let parent = p.parent().map(|x| x.to_path_buf()).unwrap_or_default();
    parent.join(format!("{}.{}", stem_of(md), ext))
}

/// 计算某个 Markdown 文档对应的导出目标路径。
/// 当 `out_dir` 为空时与原 `.md` 同目录；否则按相对目录结构落到 `out_dir`。
pub fn export_target_path(md: &str, ext: &str, out_dir: Option<&Path>, root_dir: &Path) -> PathBuf {
    let Some(out_root) = out_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return with_ext(md, ext);
    };
    let md_path = Path::new(md);
    let rel = md_path
        .strip_prefix(root_dir)
        .unwrap_or_else(|_| Path::new(md_path.file_name().unwrap_or_default()));
    let target_parent = out_root.join(rel.parent().unwrap_or_else(|| Path::new("")));
    target_parent.join(format!("{}.{}", stem_of(md), ext))
}

pub fn rel_display(base: &str, target: &str) -> String {
    let b = absolute(Path::new(base.trim_end_matches(['\\', '/'])));
    let t = absolute(Path::new(target));
    t.strip_prefix(&b)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| target.to_string())
}

pub const DEFAULT_IGNORED_DIRS: &[&str] = &[
    ".git",
    ".svn",
    ".hg",
    "node_modules",
    ".obsidian",
    ".trash",
    "$recycle.bin",
    "system volume information",
    "整理报告",
];

pub fn parse_exclude_patterns(raw: &str) -> Vec<String> {
    raw.split([',', ';', '，', '；'])
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn is_dir_excluded(dir_name: &str, custom: &[String]) -> bool {
    let low = dir_name.to_lowercase();
    if DEFAULT_IGNORED_DIRS.contains(&low.as_str()) {
        return true;
    }
    if low.ends_with("-纯pdf版本上传网盘") || low.ends_with("-纯html版本上传官网") {
        return true;
    }
    for pat in custom {
        if let Some(sub) = pat.strip_prefix('*').and_then(|s| s.strip_suffix('*')) {
            if !sub.is_empty() && low.contains(sub) {
                return true;
            }
        } else if let Some(suf) = pat.strip_prefix('*') {
            if low.ends_with(suf) {
                return true;
            }
        } else if let Some(pre) = pat.strip_suffix('*') {
            if low.starts_with(pre) {
                return true;
            }
        } else if low == *pat {
            return true;
        }
    }
    false
}

pub fn scan_markdown(root: &str, recursive: bool, custom_excludes: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let p = Path::new(root.trim_end_matches(['\\', '/']));
    if p.is_file() {
        if ext_of(p) == "md" {
            out.push(absolute(p).to_string_lossy().to_string());
        }
        return out;
    }
    if !p.is_dir() {
        return out;
    }
    let mut stack: Vec<PathBuf> = vec![absolute(p)];
    while let Some(dir) = stack.pop() {
        let rd = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for e in rd.flatten() {
            let path = e.path();
            if path.is_dir() {
                if recursive {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if !is_dir_excluded(&name, custom_excludes) {
                        stack.push(path);
                    }
                }
            } else if ext_of(&path) == "md" {
                out.push(absolute(&path).to_string_lossy().to_string());
            }
        }
    }
    out.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    out
}

// ---------------- 原子写与文件比对 ----------------
/// 原子写入：先落同目录临时文件再覆盖重命名，避免中途断电或崩溃破坏目标文件。
pub fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".wtx{}_{}", std::process::id(), seq));
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, data)?;
    match fs::rename(&tmp, path) {
        Ok(_) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// 比较两个文件内容是否完全一致（先比体积再分块比对字节）。
pub fn files_equal(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (File::open(a), File::open(b)) else {
        return false;
    };
    let mut ba = [0u8; 8192];
    let mut bb = [0u8; 8192];
    loop {
        let (Ok(na), Ok(nb)) = (fa.read(&mut ba), fb.read(&mut bb)) else {
            return false;
        };
        if na != nb {
            return false;
        }
        if na == 0 {
            return true;
        }
        if ba[..na] != bb[..nb] {
            return false;
        }
    }
}

// ---------------- 缓冲日志器 ----------------
/// 持有持久化 `BufWriter<File>`，避免每条日志都反复 open/close 文件句柄。
pub fn make_file_logger<F>(log_path: PathBuf, on_line: F) -> Logger
where
    F: Fn(String) + Send + Sync + 'static,
{
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let writer = OpenOptions::new()
        .append(true)
        .create(true)
        .open(&log_path)
        .ok()
        .map(BufWriter::new);
    let writer = Mutex::new(writer);
    Arc::new(move |msg: &str| {
        let line = format!("[{}] {}", now_hm(), msg);
        on_line(line.clone());
        if let Ok(mut guard) = writer.lock() {
            if let Some(w) = guard.as_mut() {
                let _ = w.write_all(line.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            }
        }
    })
}

/// 轮转清理旧日志，保留最近 `keep` 份
pub fn prune_old_logs(dir: &Path, keep: usize) {
    let mut items: Vec<(SystemTime, PathBuf)> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| ext_of(p) == "log")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_strips_extended_prefix_and_dots() {
        let p = absolute(Path::new(r"\\?\C:\docs\sub\..\a\.\b.md"));
        let s = p.to_string_lossy();
        assert!(!s.starts_with(r"\\?\"), "{}", s);
        assert!(s.ends_with(r"docs\a\b.md"), "{}", s);
    }

    #[test]
    fn utf8_safe_truncation() {
        let s = "这是一个包含中文字符的超长路径文件名测试文档.md";
        let m = mid(s, 12);
        assert!(m.contains('…'));
        assert!(m.chars().count() <= 12);

        let c = clip(s, 10);
        assert!(c.starts_with('…'));
        assert!(c.chars().count() <= 10);
    }

    #[test]
    fn atomic_write_and_files_equal() {
        let dir = std::env::temp_dir().join(format!("typora_batch_util_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        atomic_write(&a, b"hello world 123").unwrap();
        atomic_write(&b, b"hello world 123").unwrap();
        assert!(files_equal(&a, &b));
        atomic_write(&b, b"hello world 456").unwrap();
        assert!(!files_equal(&a, &b));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_markdown_skips_ignored_and_custom_dirs() {
        let dir = std::env::temp_dir().join(format!("typora_batch_scan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("chapter1")).unwrap();
        fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::create_dir_all(dir.join("drafts_old")).unwrap();
        fs::write(dir.join("index.md"), "# root").unwrap();
        fs::write(dir.join("chapter1/a.md"), "# a").unwrap();
        fs::write(dir.join("node_modules/pkg/README.md"), "# skip").unwrap();
        fs::write(dir.join(".git/info.md"), "# skip").unwrap();
        fs::write(dir.join("drafts_old/wip.md"), "# skip").unwrap();

        let custom = parse_exclude_patterns("drafts*, temp");
        let found = scan_markdown(&dir.to_string_lossy(), true, &custom);
        assert_eq!(found.len(), 2, "{:?}", found);
        assert!(found.iter().any(|p| p.ends_with("index.md")));
        assert!(found.iter().any(|p| p.ends_with("a.md")));
        let _ = fs::remove_dir_all(&dir);
    }
}
