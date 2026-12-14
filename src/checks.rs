//! 日期检测 + 图片路径检查。
//! 日期口径（用户确认过）：产物比文档新＝正常；产物比文档旧＝文档改过没重导，需要重导。
//! 图片检查：把绝对路径 / file:// 引用改成与 HTML 同目录的相对引用，并把图片放到 HTML 旁边。
use crate::engine::Logger;
use crate::organize::{sibling_out, walk, REPORT_DIR_NAME, VIDEO_EXT};
use crate::util::*;
use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

fn ext_of(p: &Path) -> String {
    p.extension()
        .map(|x| x.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn report_dir(src: &str) -> PathBuf {
    let d = sibling_out(src, REPORT_DIR_NAME);
    let _ = fs::create_dir_all(&d);
    if d.is_dir() {
        d
    } else {
        work_dir().join("logs")
    }
}

// ============================================================ 日期检测
#[derive(Debug, Clone)]
pub struct DateItem {
    pub file: String,
    pub doc_date: String,
    pub ex_date: String,
    pub kind: String,
}

#[derive(Debug, Clone, Default)]
pub struct DateResult {
    pub md_total: usize,
    pub exports: usize,
    pub early: Vec<DateItem>,
    pub late: Vec<DateItem>,
    pub missing: usize,
    pub report: String,
}

pub fn check_dates(
    src: &str,
    log: &Logger,
    cancel: &Arc<AtomicBool>,
    prog: &dyn Fn(usize, usize),
) -> DateResult {
    let mut r = DateResult::default();
    let mds: Vec<(PathBuf, String)> = walk(src)
        .into_iter()
        .filter(|(p, _)| ext_of(p) == "md")
        .collect();
    r.md_total = mds.len();
    log(&format!("开始日期检测：{} 个 .md 文档", mds.len()));
    log("判定口径：产物日期早于文档日期 → 文档改过但没重新导出（需重导）");

    for (i, (md, _rel)) in mds.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            log("已取消");
            break;
        }
        let md_ts = match file_time(md) {
            Some(t) => t,
            None => continue,
        };
        let base = md.with_extension("");
        for kind in ["pdf", "html"] {
            let target = PathBuf::from(format!("{}.{}", base.display(), kind));
            if !target.exists() {
                r.missing += 1;
                continue;
            }
            r.exports += 1;
            let ex_ts = file_time(&target).unwrap_or(SystemTime::UNIX_EPOCH);
            let item = DateItem {
                file: target.to_string_lossy().to_string(),
                doc_date: day_of(md_ts),
                ex_date: day_of(ex_ts),
                kind: kind.to_uppercase(),
            };
            if ex_ts < md_ts {
                r.early.push(item);
            } else {
                r.late.push(item);
            }
        }
        if i % 20 == 0 || i + 1 == mds.len() {
            prog(i + 1, mds.len());
        }
    }

    log(&format!(
        "比对完成：{} 个产物文件；需重导 {} 个；正常（产物不早于文档）{} 个；缺产物条目 {} 个",
        r.exports,
        r.early.len(),
        r.late.len(),
        r.missing
    ));
    if r.early.is_empty() {
        log("所有已导出的文件都不早于文档，不需要重导。");
    }

    // ---- 报告 ----
    let path = report_dir(src).join(format!("日期检测清单_{}.txt", now_stamp()));
    let mut t = String::new();
    t.push_str("日期检测清单\n");
    t.push_str(&format!("目录：{}\n", src));
    t.push_str(&format!("时间：{}\n", now_full()));
    t.push_str("口径：产物日期早于文档日期 → 文档改过但没重新导出\n\n");
    t.push_str(&format!(
        "文档 {} 个，产物 {} 个，需重导 {} 个，正常 {} 个，缺产物 {} 个\n\n",
        r.md_total,
        r.exports,
        r.early.len(),
        r.late.len(),
        r.missing
    ));
    if !r.early.is_empty() {
        t.push_str("需要重新导出的文件（导出早于文档）：\n");
        for it in &r.early {
            t.push_str(&format!(
                "  {}\n    文档 {} · 产物 {}（{}）\n",
                it.file, it.doc_date, it.ex_date, it.kind
            ));
        }
        t.push('\n');
    }
    if !r.late.is_empty() {
        t.push_str(&format!(
            "导出晚于文档（{} 个，批量导出后必然如此，仅供参考，不用处理）\n\n",
            r.late.len()
        ));
    }
    let _ = fs::write(&path, t);
    r.report = path.to_string_lossy().to_string();
    log(&format!("清单已写入：{}", r.report));
    r
}

// ============================================================ 图片路径检查
const IMG_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "svg", "webp", "bmp", "ico", "avif", "tif", "tiff", "jfif",
    "apng",
];

// 注意：Rust 的 regex 不支持反向引用（\1），所以引号用「双引号 / 单引号」两支
// 交替来表达，取到的值在组 1 或组 2。
fn re_attr() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(?:src|data-src|data-original|poster|href)\s*=\s*(?:"([^"]*)"|'([^']*)')"#,
        )
        .unwrap()
    })
}

fn re_srcset() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"(?i)\bsrcset\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
    })
}

fn re_css_url() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"(?i)url\(\s*(?:"([^"]*)"|'([^']*)'|([^)"']*))\s*\)"#).unwrap()
    })
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = |c: u8| -> Option<u8> {
                match c {
                    b'0'..=b'9' => Some(c - b'0'),
                    b'a'..=b'f' => Some(c - b'a' + 10),
                    b'A'..=b'F' => Some(c - b'A' + 10),
                    _ => None,
                }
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

/// 把引用值解析成本地绝对路径；解析不了返回 None（外链、data: 等）
fn resolve(html_dir: &Path, src_root: &Path, val: &str) -> Option<PathBuf> {
    let v = val.trim();
    if v.is_empty() {
        return None;
    }
    let low = v.to_lowercase();
    if ["http://", "https://", "//", "data:", "mailto:", "#", "javascript:"]
        .iter()
        .any(|p| low.starts_with(p))
    {
        return None;
    }
    if low.starts_with("file:") {
        let mut s = &v[5..];
        while s.starts_with('/') {
            s = &s[1..];
        }
        let s = s.strip_prefix("?/").unwrap_or(s);
        let s = pct_decode(s).replace('/', "\\");
        return Some(PathBuf::from(s.trim_start_matches('\\')));
    }
    if v.len() > 2 && v.as_bytes()[1] == b':' && v.is_char_boundary(2) {
        return Some(PathBuf::from(pct_decode(&v.replace('/', "\\"))));
    }
    if v.starts_with('/') {
        return Some(src_root.join(pct_decode(v.trim_start_matches('/'))));
    }
    Some(html_dir.join(pct_decode(&v.replace('/', "\\"))))
}

fn is_img(v: &str) -> bool {
    let s = v.trim().split('?').next().unwrap_or("").split('#').next().unwrap_or("");
    let e = Path::new(s)
        .extension()
        .map(|x| x.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    IMG_EXT.contains(&e.as_str())
}

#[derive(Debug, Clone)]
pub struct ImgItem {
    pub html: String,
    pub r#ref: String,
    pub why: String,
}

#[derive(Debug, Clone, Default)]
pub struct ImgResult {
    pub html_total: usize,
    pub refs: usize,
    pub fixed: usize,
    pub copied: usize,
    pub missing: Vec<ImgItem>,
    pub skipped_enc: usize,
    pub report: String,
    pub applied: bool,
}

pub fn fix_images(
    src: &str,
    apply: bool,
    log: &Logger,
    cancel: &Arc<AtomicBool>,
    prog: &dyn Fn(usize, usize),
) -> ImgResult {
    let mut r = ImgResult {
        applied: apply,
        ..Default::default()
    };
    let src_root = absolute(Path::new(src.trim_end_matches(['\\', '/'])));
    let htmls: Vec<(PathBuf, String)> = walk(src)
        .into_iter()
        .filter(|(p, _)| ext_of(p) == "html")
        .collect();
    r.html_total = htmls.len();
    log(&format!(
        "开始检查图片路径：{} 个 HTML（{}）",
        htmls.len(),
        if apply { "检查并修复" } else { "只检查不改" }
    ));

    for (i, (html, rel)) in htmls.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            log("已取消");
            break;
        }
        let bytes = match fs::read(html) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
        let body = if bom { &bytes[3..] } else { &bytes[..] };
        let text = match std::str::from_utf8(body) {
            Ok(t) => t.to_string(),
            Err(_) => {
                r.skipped_enc += 1;
                log(&format!("  跳过（不是 UTF-8，未改动）：{}", rel));
                continue;
            }
        };
        let html_dir = html.parent().unwrap_or(&src_root).to_path_buf();
        // (起, 止, 新值)
        let mut edits: Vec<(usize, usize, String)> = vec![];

        let mut handle = |val: &str, start: usize, end: usize, edits: &mut Vec<(usize, usize, String)>| {
            let v = val.trim();
            if v.is_empty() {
                return;
            }
            let low = v.to_lowercase();
            if low.starts_with("http") || low.starts_with("data:") || low.starts_with("//") {
                return;
            }
            // 只关心图片；绝对/文件协议无论扩展名都看一眼
            let looks_abs = low.starts_with("file:") || (v.len() > 2 && v.as_bytes()[1] == b':');
            if !is_img(v) && !looks_abs {
                return;
            }
            r.refs += 1;
            let target = match resolve(&html_dir, &src_root, v) {
                Some(t) => t,
                None => return,
            };
            if !target.is_file() {
                r.missing.push(ImgItem {
                    html: rel.clone(),
                    r#ref: v.to_string(),
                    why: "引用的图片不存在".into(),
                });
                return;
            }
            let same_dir = target.parent() == Some(html_dir.as_path());
            if same_dir && !looks_abs {
                return; // 已经是同目录相对引用，不用动
            }
            let fname = target
                .file_name()
                .map(|x| x.to_string_lossy().to_string())
                .unwrap_or_default();
            if fname.is_empty() {
                return;
            }
            let mut final_name = fname.clone();
            if !same_dir {
                // 目标不在同目录：复制到 HTML 旁边（重名且内容不同就加序号）
                let mut dst = html_dir.join(&final_name);
                if dst.exists() {
                    let same = fs::metadata(&dst).map(|m| m.len()).ok()
                        == fs::metadata(&target).map(|m| m.len()).ok();
                    if !same {
                        let stem = Path::new(&fname)
                            .file_stem()
                            .map(|x| x.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let ext = Path::new(&fname)
                            .extension()
                            .map(|x| x.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let mut n = 1;
                        loop {
                            final_name = format!("{}_{}.{}", stem, n, ext);
                            dst = html_dir.join(&final_name);
                            if !dst.exists() {
                                break;
                            }
                            n += 1;
                        }
                    }
                }
                if apply && !dst.exists() {
                    match fs::copy(&target, &dst) {
                        Ok(_) => r.copied += 1,
                        Err(e) => {
                            r.missing.push(ImgItem {
                                html: rel.clone(),
                                r#ref: v.to_string(),
                                why: format!("复制失败：{}", e),
                            });
                            return;
                        }
                    }
                }
            }
            let newv = if v.starts_with("./") {
                format!("./{}", final_name)
            } else {
                final_name.clone()
            };
            edits.push((start, end, newv));
            r.fixed += 1;
        };

        for c in re_attr().captures_iter(&text) {
            if let Some(m) = c.get(1).or_else(|| c.get(2)) {
                handle(m.as_str(), m.start(), m.end(), &mut edits);
            }
        }
        for c in re_css_url().captures_iter(&text) {
            if let Some(m) = c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)) {
                handle(m.as_str(), m.start(), m.end(), &mut edits);
            }
        }
        for c in re_srcset().captures_iter(&text) {
            if let Some(m) = c.get(1).or_else(|| c.get(2)) {
                let whole = m.as_str();
                for part in whole.split(',') {
                    let p = part.trim();
                    let url = p.split_whitespace().next().unwrap_or("");
                    if url.is_empty() {
                        continue;
                    }
                    let off = m.start() + (p.as_ptr() as usize - whole.as_ptr() as usize);
                    handle(url, off, off + url.len(), &mut edits);
                }
            }
        }

        if apply && !edits.is_empty() {
            edits.sort_by(|a, b| b.0.cmp(&a.0));
            let mut out = text.clone();
            for (s, e, v) in edits {
                if s <= out.len() && e <= out.len() {
                    out.replace_range(s..e, &v);
                }
            }
            let mut data = Vec::with_capacity(out.len() + 3);
            if bom {
                data.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            data.extend_from_slice(out.as_bytes());
            // 原子写：先落临时文件再改名，避免改到一半崩溃把 HTML 写坏
            if let Err(e) = crate::util::atomic_write(html, &data) {
                log(&format!("  写回失败：{} ← {}", rel, e));
            }
        }
        if i % 50 == 0 || i + 1 == htmls.len() {
            prog(i + 1, htmls.len());
        }
    }

    log(&format!(
        "检查完成：{} 个 HTML，图片引用 {} 处，{} {} 处，补图 {} 个，图片缺失 {} 处{}",
        r.html_total,
        r.refs,
        if apply { "已修复" } else { "需修复" },
        r.fixed,
        r.copied,
        r.missing.len(),
        if r.skipped_enc > 0 {
            format!("，编码非 UTF-8 跳过 {} 个", r.skipped_enc)
        } else {
            String::new()
        }
    ));

    // ---- 报告 ----
    let path = report_dir(src).join(format!("图片路径清单_{}.txt", now_stamp()));
    let mut t = String::new();
    t.push_str("图片路径清单\n");
    t.push_str(&format!("目录：{}\n", src));
    t.push_str(&format!("时间：{}\n", now_full()));
    t.push_str(&format!(
        "模式：{}\n\n",
        if apply { "检查并修复" } else { "只检查不改" }
    ));
    t.push_str(&format!(
        "HTML {} 个，图片引用 {} 处，{} {} 处，补图 {} 个，缺失 {} 处，编码跳过 {} 个\n\n",
        r.html_total,
        r.refs,
        if apply { "已修复" } else { "需修复" },
        r.fixed,
        r.copied,
        r.missing.len(),
        r.skipped_enc
    ));
    if !r.missing.is_empty() {
        t.push_str("图片找不到（需要你手动补）：\n");
        for it in r.missing.iter().take(200) {
            t.push_str(&format!("  {}\n    {}\n    {}\n", it.html, it.r#ref, it.why));
        }
        if r.missing.len() > 200 {
            t.push_str(&format!("  …还有 {} 条\n", r.missing.len() - 200));
        }
    }
    let _ = fs::write(&path, t);
    r.report = path.to_string_lossy().to_string();
    log(&format!("清单已写入：{}", r.report));
    let _ = VIDEO_EXT; // 保持与整理模块的引用关系（避免未使用告警）
    r
}
