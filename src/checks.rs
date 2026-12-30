//! 日期检测 + HTML 图片路径检查与修复。
//!
//! 相比 v2.0 的关键修复与优化：
//! 1. **日期检测口径一致**：采用与预扫描一致的 1 秒容差，报告同时精确到时分秒，
//!    并汇总去重后的 `stale_mds` 列表供界面一键重导。
//! 2. **图片重名安全校验**：用真实文件内容比对（`files_equal`）而非仅比文件大小，
//!    防止两张同体积不同内容的图片被误判成同一张。
//! 3. **禁止误搬非图片 `href`**：`<a href="file:///...pdf">` 等非图片链接不再被当图片复制。
//! 4. **安全 URI 编码与防重叠替换**：对空格/`#`/`%`/`?` 做正确百分号编码，且写回前严格排除重叠区间。
use crate::organize::{sibling_out, walk, REPORT_DIR_NAME};
use crate::util::*;
use regex::Regex;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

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
    pub doc_time: String,
    pub ex_time: String,
    pub kind: String,
}

#[derive(Debug, Clone, Default)]
pub struct DateResult {
    pub md_total: usize,
    pub exports: usize,
    pub early: Vec<DateItem>,
    pub late: Vec<DateItem>,
    pub missing: usize,
    /// 去重后的待重导 `.md` 路径列表
    pub stale_mds: Vec<String>,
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
    log("判定口径：产物修改时间早于文档超过 1 秒 → 文档改过但没重新导出（需重导）");

    let mut stale_set: BTreeSet<String> = BTreeSet::new();

    for (i, (md, _rel)) in mds.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            log("已取消");
            break;
        }
        let Some(md_ts) = file_time(md) else {
            continue;
        };
        let floor = md_ts
            .checked_sub(Duration::from_secs(1))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let md_str = md.to_string_lossy().to_string();

        for kind in ["pdf", "html"] {
            let target = with_ext(&md_str, kind);
            if !target.exists() {
                r.missing += 1;
                continue;
            }
            r.exports += 1;
            let ex_ts = file_time(&target).unwrap_or(SystemTime::UNIX_EPOCH);
            let item = DateItem {
                file: target.to_string_lossy().to_string(),
                doc_time: datetime_of(md_ts),
                ex_time: datetime_of(ex_ts),
                kind: kind.to_uppercase(),
            };
            if ex_ts < floor {
                stale_set.insert(md_str.clone());
                r.early.push(item);
            } else {
                r.late.push(item);
            }
        }
        if i % 20 == 0 || i + 1 == mds.len() {
            prog(i + 1, mds.len());
        }
    }

    r.stale_mds = stale_set.into_iter().collect();

    log(&format!(
        "比对完成：{} 个产物文件；需重导 {} 条（涉及 {} 篇文档）；正常 {} 个；缺产物条目 {} 个",
        r.exports,
        r.early.len(),
        r.stale_mds.len(),
        r.late.len(),
        r.missing
    ));
    if r.early.is_empty() {
        log("所有已导出的文件都不早于文档，不需要重导。");
    }

    let path = report_dir(src).join(format!("日期检测清单_{}.txt", now_stamp()));
    let mut t = String::new();
    t.push_str("日期检测清单\n");
    t.push_str(&format!("目录：{}\n", src));
    t.push_str(&format!("时间：{}\n", now_full()));
    t.push_str("口径：产物修改时间早于文档超过 1 秒 → 文档改过但没重新导出\n\n");
    t.push_str(&format!(
        "文档 {} 个，产物 {} 个，需重导 {} 条（{} 篇文档），正常 {} 个，缺产物 {} 条\n\n",
        r.md_total,
        r.exports,
        r.early.len(),
        r.stale_mds.len(),
        r.late.len(),
        r.missing
    ));
    if !r.early.is_empty() {
        t.push_str("需要重新导出的文件（导出早于文档）：\n");
        for it in &r.early {
            t.push_str(&format!(
                "  {}\n    文档 {} · 产物 {}（{}）\n",
                it.file, it.doc_time, it.ex_time, it.kind
            ));
        }
        t.push('\n');
    }
    if !r.late.is_empty() {
        t.push_str(&format!(
            "导出不早于文档（{} 个，正常，不用处理）\n\n",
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

fn re_attr() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(src|data-src|data-original|poster|href)\s*=\s*(?:"([^"]*)"|'([^']*)')"#,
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

/// 对 HTML 属性 / srcset / CSS url 中的文件名进行必要百分号编码（保留中文等可读 UTF-8 字符）
fn encode_html_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            ' ' => out.push_str("%20"),
            '%' => out.push_str("%25"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            '"' => out.push_str("%22"),
            '\'' => out.push_str("%27"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            _ => out.push(ch),
        }
    }
    out
}

fn resolve(html_dir: &Path, src_root: &Path, val: &str) -> Option<PathBuf> {
    let v = val.trim();
    if v.is_empty() {
        return None;
    }
    let low = v.to_lowercase();
    if [
        "http://",
        "https://",
        "//",
        "data:",
        "mailto:",
        "#",
        "javascript:",
    ]
    .iter()
    .any(|p| low.starts_with(p))
    {
        return None;
    }
    // 去掉 query / hash 后再解析本地文件路径
    let clean_v = v.split('?').next().unwrap_or(v).split('#').next().unwrap_or(v);
    let low_clean = clean_v.to_lowercase();
    if low_clean.starts_with("file:") {
        let mut s = &clean_v[5..];
        while s.starts_with('/') {
            s = &s[1..];
        }
        let s = s.strip_prefix("?/").unwrap_or(s);
        let s = pct_decode(s).replace('/', "\\");
        return Some(PathBuf::from(s.trim_start_matches('\\')));
    }
    if clean_v.len() > 2 && clean_v.as_bytes()[1] == b':' && clean_v.is_char_boundary(2) {
        return Some(PathBuf::from(pct_decode(&clean_v.replace('/', "\\"))));
    }
    if clean_v.starts_with('/') {
        return Some(src_root.join(pct_decode(clean_v.trim_start_matches('/'))));
    }
    Some(html_dir.join(pct_decode(&clean_v.replace('/', "\\"))))
}

fn is_img(v: &str) -> bool {
    let s = v
        .trim()
        .split('?')
        .next()
        .unwrap_or("")
        .split('#')
        .next()
        .unwrap_or("");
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
        let Ok(bytes) = fs::read(html) else {
            continue;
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
        let mut edits: Vec<(usize, usize, String)> = Vec::new();

        let mut handle =
            |val: &str,
             start: usize,
             end: usize,
             require_img_ext: bool,
             edits: &mut Vec<(usize, usize, String)>| {
                let v = val.trim();
                if v.is_empty() {
                    return;
                }
                let low = v.to_lowercase();
                if low.starts_with("http://")
                    || low.starts_with("https://")
                    || low.starts_with("data:")
                    || low.starts_with("//")
                    || low.starts_with("mailto:")
                    || low.starts_with('#')
                    || low.starts_with("javascript:")
                {
                    return;
                }
                let looks_abs =
                    low.starts_with("file:") || (v.len() > 2 && v.as_bytes()[1] == b':');
                if require_img_ext {
                    if !is_img(v) {
                        return;
                    }
                } else if !is_img(v) && !looks_abs {
                    return;
                }

                r.refs += 1;
                let Some(target) = resolve(&html_dir, &src_root, v) else {
                    return;
                };
                if !target.is_file() {
                    r.missing.push(ImgItem {
                        html: rel.clone(),
                        r#ref: v.to_string(),
                        why: "引用的图片不存在".into(),
                    });
                    return;
                }
                // 若非严格扩展名模式命中了绝对路径，也只搬运图片文件
                if !is_img(&target.to_string_lossy()) {
                    return;
                }
                let same_dir = target.parent().map(absolute) == Some(absolute(&html_dir));
                if same_dir && !looks_abs {
                    return;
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
                    let mut dst = html_dir.join(&final_name);
                    if dst.exists() && !files_equal(&dst, &target) {
                        let stem = Path::new(&fname)
                            .file_stem()
                            .map(|x| x.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let ext = ext_of(Path::new(&fname));
                        let mut n = 1usize;
                        loop {
                            final_name = if ext.is_empty() {
                                format!("{}_{}", stem, n)
                            } else {
                                format!("{}_{}.{}", stem, n, ext)
                            };
                            dst = html_dir.join(&final_name);
                            if !dst.exists() || files_equal(&dst, &target) {
                                break;
                            }
                            n += 1;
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
                let encoded = encode_html_filename(&final_name);
                let newv = if v.starts_with("./") {
                    format!("./{}", encoded)
                } else {
                    encoded
                };
                edits.push((start, end, newv));
                r.fixed += 1;
            };

        for c in re_attr().captures_iter(&text) {
            let attr_name = c.get(1).map(|m| m.as_str()).unwrap_or("").to_lowercase();
            let is_href = attr_name == "href";
            if let Some(m) = c.get(2).or_else(|| c.get(3)) {
                handle(m.as_str(), m.start(), m.end(), is_href, &mut edits);
            }
        }
        for c in re_css_url().captures_iter(&text) {
            if let Some(m) = c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)) {
                handle(m.as_str(), m.start(), m.end(), true, &mut edits);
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
                    handle(url, off, off + url.len(), false, &mut edits);
                }
            }
        }

        if apply && !edits.is_empty() {
            // 按起始位置升序去重/排除重叠区间，再逆序替换，确保绝不触发切片越界或破坏 UTF-8
            edits.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
            let mut safe: Vec<(usize, usize, String)> = Vec::with_capacity(edits.len());
            let mut last_end = 0usize;
            for (s, e, v) in edits {
                if s >= last_end && s <= e && e <= text.len() && text.is_char_boundary(s) && text.is_char_boundary(e) {
                    safe.push((s, e, v));
                    last_end = e;
                }
            }
            let mut out = text.clone();
            for (s, e, v) in safe.into_iter().rev() {
                out.replace_range(s..e, &v);
            }
            let mut data = Vec::with_capacity(out.len() + 3);
            if bom {
                data.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            data.extend_from_slice(out.as_bytes());
            if let Err(e) = atomic_write(html, &data) {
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
        t.push_str("图片找不到（需要手动补齐）：\n");
        for it in r.missing.iter().take(200) {
            t.push_str(&format!(
                "  {}\n    {}\n    {}\n",
                it.html, it.r#ref, it.why
            ));
        }
        if r.missing.len() > 200 {
            t.push_str(&format!("  …还有 {} 条\n", r.missing.len() - 200));
        }
    }
    let _ = fs::write(&path, t);
    r.report = path.to_string_lossy().to_string();
    log(&format!("清单已写入：{}", r.report));
    r
}

// ============================================================ Markdown 断图离线预检
#[derive(Debug, Clone)]
pub struct MdImgMissing {
    pub md: String,
    pub line: usize,
    pub r#ref: String,
}

#[derive(Debug, Clone, Default)]
pub struct MdImgResult {
    pub md_total: usize,
    pub refs: usize,
    pub broken_docs: usize,
    pub missing: Vec<MdImgMissing>,
    pub report: String,
}

fn re_md_img() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        // 匹配 ![alt](<path with spaces> "title") 或 ![alt](path "title")
        Regex::new(r#"!\[[^\]]*\]\(\s*(?:<([^>]+)>|([^)\s]+))"#).unwrap()
    })
}

fn re_html_img() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"(?i)<img\b[^>]*\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
    })
}

fn strip_inline_code(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    for ch in line.chars() {
        if ch == '`' {
            in_code = !in_code;
        } else if !in_code {
            out.push(ch);
        }
    }
    out
}

/// 离线扫描所有 `.md` 文档中的本地图片引用（自动跳过围栏代码块与行内代码），
/// 在启动 Typora 之前即可秒级发现断图文档。
pub fn check_md_images(
    src: &str,
    log: &Logger,
    cancel: &Arc<AtomicBool>,
    prog: &dyn Fn(usize, usize),
) -> MdImgResult {
    let mut r = MdImgResult::default();
    let src_root = absolute(Path::new(src.trim_end_matches(['\\', '/'])));
    let mds: Vec<(PathBuf, String)> = walk(src)
        .into_iter()
        .filter(|(p, _)| ext_of(p) == "md")
        .collect();
    r.md_total = mds.len();
    log(&format!("开始 Markdown 断图离线预检：{} 篇文档", mds.len()));

    for (i, (md, rel)) in mds.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            log("已取消");
            break;
        }
        let Ok(text) = fs::read_to_string(md) else {
            continue;
        };
        let md_dir = md.parent().unwrap_or(&src_root);
        let mut in_fence: Option<char> = None;
        let mut doc_broken = false;

        for (line_idx, raw_line) in text.lines().enumerate() {
            let trimmed = raw_line.trim_start();
            if let Some(ch) = in_fence {
                if (ch == '`' && trimmed.starts_with("```"))
                    || (ch == '~' && trimmed.starts_with("~~~"))
                {
                    in_fence = None;
                }
                continue;
            }
            if trimmed.starts_with("```") {
                in_fence = Some('`');
                continue;
            }
            if trimmed.starts_with("~~~") {
                in_fence = Some('~');
                continue;
            }

            let clean = strip_inline_code(raw_line);
            let mut refs_in_line: Vec<String> = Vec::new();
            for c in re_md_img().captures_iter(&clean) {
                if let Some(m) = c.get(1).or_else(|| c.get(2)) {
                    refs_in_line.push(m.as_str().to_string());
                }
            }
            for c in re_html_img().captures_iter(&clean) {
                if let Some(m) = c.get(1).or_else(|| c.get(2)) {
                    refs_in_line.push(m.as_str().to_string());
                }
            }

            for val in refs_in_line {
                let Some(target) = resolve(md_dir, &src_root, &val) else {
                    continue; // 外链 / data URI 跳过
                };
                r.refs += 1;
                if !target.is_file() {
                    doc_broken = true;
                    r.missing.push(MdImgMissing {
                        md: rel.clone(),
                        line: line_idx + 1,
                        r#ref: val,
                    });
                }
            }
        }
        if doc_broken {
            r.broken_docs += 1;
        }
        if i % 40 == 0 || i + 1 == mds.len() {
            prog(i + 1, mds.len());
        }
    }

    log(&format!(
        "预检完成：{} 篇文档，本地图片引用 {} 处，断图 {} 处（涉及 {} 篇文档）",
        r.md_total,
        r.refs,
        r.missing.len(),
        r.broken_docs
    ));

    let path = report_dir(src).join(format!("Markdown断图预检_{}.txt", now_stamp()));
    let mut t = String::new();
    t.push_str("Markdown 断图离线预检清单\n");
    t.push_str(&format!("目录：{}\n", src));
    t.push_str(&format!("时间：{}\n\n", now_full()));
    t.push_str(&format!(
        "文档 {} 篇，本地图片引用 {} 处，断图 {} 处（涉及 {} 篇文档）\n\n",
        r.md_total,
        r.refs,
        r.missing.len(),
        r.broken_docs
    ));
    if !r.missing.is_empty() {
        t.push_str("缺失图片明细：\n");
        for it in r.missing.iter().take(500) {
            t.push_str(&format!("  {}:{}  →  {}\n", it.md, it.line, it.r#ref));
        }
        if r.missing.len() > 500 {
            t.push_str(&format!("  …还有 {} 条\n", r.missing.len() - 500));
        }
    }
    let _ = fs::write(&path, t);
    r.report = path.to_string_lossy().to_string();
    log(&format!("清单已写入：{}", r.report));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_images_rewrites_abs_and_skips_non_image_href_and_handles_collisions() {
        let root = std::env::temp_dir().join(format!("typora_batch_img_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let docs = root.join("docs");
        let assets = root.join("assets");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&assets).unwrap();

        // 目标目录已有同名但内容不同、体积相同的 pic.png
        fs::write(docs.join("pic.png"), b"AAAA1111").unwrap();
        fs::write(assets.join("pic.png"), b"BBBB2222").unwrap();
        fs::write(assets.join("my fig.png"), b"IMGSPACE").unwrap();
        fs::write(assets.join("manual.pdf"), b"%PDF-1.7").unwrap();

        let pic_url = format!(
            "file:///{}",
            assets.join("pic.png").to_string_lossy().replace('\\', "/")
        );
        let space_path = assets.join("my fig.png").to_string_lossy().to_string();
        let pdf_url = format!(
            "file:///{}",
            assets.join("manual.pdf").to_string_lossy().replace('\\', "/")
        );

        let html = format!(
            "<!doctype html><html><body>\
             <img src=\"{}\" />\
             <img src=\"{}\" />\
             <a href=\"{}\">PDF</a>\
             </body></html>",
            pic_url, space_path, pdf_url
        );
        let html_path = docs.join("index.html");
        fs::write(&html_path, html).unwrap();

        let logger: Logger = Arc::new(|_| {});
        let res = fix_images(
            &docs.to_string_lossy(),
            true,
            &logger,
            &Arc::new(AtomicBool::new(false)),
            &|_, _| {},
        );
        assert_eq!(res.fixed, 2);
        assert_eq!(res.copied, 2);
        assert!(res.missing.is_empty());

        let updated = fs::read_to_string(&html_path).unwrap();
        // 同体积不同内容应重命名为 pic_1.png
        assert!(updated.contains("src=\"pic_1.png\""), "{}", updated);
        // 含空格的文件名应正确编码为 my%20fig.png
        assert!(updated.contains("src=\"my%20fig.png\""), "{}", updated);
        // 非图片 href 不应被误拷贝也不应被改动
        assert!(updated.contains(&pdf_url), "{}", updated);
        assert!(!docs.join("manual.pdf").exists());
        assert!(docs.join("pic_1.png").is_file());
        assert!(docs.join("my fig.png").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn check_md_images_skips_code_blocks_and_detects_missing_local_imgs() {
        let root = std::env::temp_dir().join(format!("typora_batch_mdimg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("imgs")).unwrap();
        fs::write(root.join("imgs/ok pic.png"), b"PNG").unwrap();

        let md = "# Title\n\
                  ![ok](<imgs/ok pic.png>)\n\
                  ![ok2](imgs/ok%20pic.png \"caption\")\n\
                  ![remote](https://example.com/a.png)\n\
                  `![inline_code](imgs/not_a_real_ref.png)`\n\
                  ```markdown\n\
                  ![in_fence](imgs/fenced_fake.png)\n\
                  ```\n\
                  ![broken](imgs/missing.png)\n\
                  <img src=\"imgs/missing_html.jpg\" />\n";
        fs::write(root.join("doc.md"), md).unwrap();

        let logger: Logger = Arc::new(|_| {});
        let res = check_md_images(
            &root.to_string_lossy(),
            &logger,
            &Arc::new(AtomicBool::new(false)),
            &|_, _| {},
        );
        assert_eq!(res.md_total, 1);
        assert_eq!(res.refs, 4);
        assert_eq!(res.broken_docs, 1);
        assert_eq!(res.missing.len(), 2, "{:?}", res.missing);
        assert_eq!(res.missing[0].r#ref, "imgs/missing.png");
        assert_eq!(res.missing[1].r#ref, "imgs/missing_html.jpg");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn check_dates_detects_missing_and_fresh() {
        let root = std::env::temp_dir().join(format!("typora_batch_dates_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.md"), "# A").unwrap();
        fs::write(root.join("a.pdf"), "%PDF-1.7").unwrap();
        // a.html 刻意缺失
        let logger: Logger = Arc::new(|_| {});
        let res = check_dates(
            &root.to_string_lossy(),
            &logger,
            &Arc::new(AtomicBool::new(false)),
            &|_, _| {},
        );
        assert_eq!(res.md_total, 1);
        assert_eq!(res.exports, 1);
        assert_eq!(res.missing, 1);
        assert!(res.early.is_empty());
        assert_eq!(res.late.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }
}
