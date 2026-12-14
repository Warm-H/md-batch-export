//! 杂项：时间格式、目录扫描、路径处理。
use chrono::{DateTime, Local};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub fn now_hm() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

pub fn now_stamp() -> String {
    Local::now().format("%Y%m%d_%H%M%S").to_string()
}

pub fn now_full() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn unix_to_local_hms(secs: u64) -> String {
    let dt: DateTime<Local> = DateTime::from(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs));
    dt.format("%H:%M:%S").to_string()
}

pub fn day_of(t: SystemTime) -> String {
    let dt: DateTime<Local> = t.into();
    dt.format("%Y-%m-%d").to_string()
}

pub fn hms(sec: f64) -> String {
    let s = sec as i64;
    if s >= 3600 {
        format!("{} 小时 {:02} 分", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{} 分 {:02} 秒", s / 60, s % 60)
    } else {
        format!("{} 秒", s)
    }
}

pub fn scan_markdown(root: &str, recursive: bool) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let p = Path::new(root);
    if p.is_file() {
        if root.to_lowercase().ends_with(".md") {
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
                    stack.push(path);
                }
            } else if path
                .extension()
                .map(|x| x.to_string_lossy().to_lowercase() == "md")
                .unwrap_or(false)
            {
                out.push(absolute(&path).to_string_lossy().to_string());
            }
        }
    }
    out.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    out
}

pub fn absolute(p: &Path) -> PathBuf {
    // 注意：不能用 fs::canonicalize —— Windows 上它会返回 \\?\C:\... 这种
    // 超长路径前缀，把它交给 Typora 后图片 URL 会变成 file:////?/C:/...
    // 导致文档里所有本地图片都加载不出来。这里手工规整 . 与 ..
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
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Prefix(pre) => {
                // 去掉 \\?\ 前缀，只保留盘符
                let s = pre.as_os_str().to_string_lossy().to_string();
                let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
                out.push(s);
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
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

pub fn with_ext(md: &str, kind: &str) -> PathBuf {
    let p = Path::new(md);
    let stem = p.parent().map(|x| x.to_path_buf()).unwrap_or_default();
    stem.join(format!(
        "{}.{}",
        p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        kind
    ))
}

pub fn rel_display(base: &str, target: &str) -> String {
    Path::new(target)
        .strip_prefix(base)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| target.to_string())
}

/// 先写临时文件再改名：中途崩溃/断电也不会把原文件写坏（Windows 上
/// std 的 rename 走 MoveFileEx(MOVEFILE_REPLACE_EXISTING)，可以直接覆盖）。
pub fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".wtx{}", std::process::id()));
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
