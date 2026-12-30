//! 官网纯 HTML 版图片 WebP 压缩与 HTML 引用同步改写。
//!
//! 特点：
//! - 仅对输出目录生效，绝不修改源目录文件。
//! - 支持 PNG / JPG / JPEG / BMP / TIFF / JFIF 转有损 WebP（默认质量 82，画质几乎无损、体积通常缩小 60%~85%）。
//! - 自动跳过 GIF（保留动图）、SVG（矢量图）、ICO 与已是 WebP/AVIF 的文件。
//! - 智能体积保护：仅当生成的 WebP 体积确实小于原图时才替换，绝不反向膨胀。
//! - 自动处理同目录同主名冲突（例如同时存在 `fig.png` 与 `fig.jpg`），并同步改写输出目录内所有 HTML 的图片引用
//!   （覆盖 `src` / `data-src` / `data-original` / `poster` / `href` / `srcset` / CSS `url(...)`，保留相对路径前缀与中文 URL 编码）。
use crate::util::{atomic_write, ext_of, file_size, file_time, norm_key};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

/// 适合转 WebP 的静态光栅图片扩展名（刻意排除 gif/svg/ico/webp/avif）
pub const WEBP_SRC_EXT: &[&str] = &["png", "jpg", "jpeg", "bmp", "tif", "tiff", "jfif"];

pub fn is_webp_convertible(p: &Path) -> bool {
    WEBP_SRC_EXT.contains(&ext_of(p).as_str())
}

/// 为每张待转换图片预分配输出相对路径，自动规避同目录同主名冲突（如 `a.png` + `a.jpg`）
pub fn plan_webp_targets(keep: &[(PathBuf, String)]) -> HashMap<String, String> {
    // 收集所有原本就不会被转换的文件路径（防止与已有 `a.webp` 撞名）
    let mut used: HashSet<String> = HashSet::new();
    for (p, rel) in keep {
        if !is_webp_convertible(p) {
            used.insert(rel.to_lowercase());
        }
    }

    let mut map: HashMap<String, String> = HashMap::new();
    for (p, rel) in keep {
        if !is_webp_convertible(p) {
            continue;
        }
        let rel_path = Path::new(rel);
        let parent = rel_path.parent().unwrap_or_else(|| Path::new(""));
        let stem = rel_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if stem.is_empty() {
            continue;
        }
        let orig_ext = ext_of(p);
        let mut cand = parent
            .join(format!("{}.webp", stem))
            .to_string_lossy()
            .to_string();
        if used.contains(&cand.to_lowercase()) {
            cand = parent
                .join(format!("{}_{}.webp", stem, orig_ext))
                .to_string_lossy()
                .to_string();
            let mut n = 1usize;
            while used.contains(&cand.to_lowercase()) {
                cand = parent
                    .join(format!("{}_{}_{}.webp", stem, orig_ext, n))
                    .to_string_lossy()
                    .to_string();
                n += 1;
            }
        }
        used.insert(cand.to_lowercase());
        map.insert(rel.to_lowercase(), cand);
    }
    map
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertOutcome {
    /// 增量命中：目标 WebP 已存在且不早于源文件
    SkippedSame { src_bytes: u64, webp_bytes: u64 },
    /// 新转换为 WebP 且体积更小
    Converted { src_bytes: u64, webp_bytes: u64 },
    /// 转换后未变小（或解码不支持），保留原图格式
    KeptOriginal,
}

/// 将单张源图片直接编码为目标 WebP 文件（含增量跳过与体积保护）。
pub fn convert_image_to_webp(
    src: &Path,
    dst_webp: &Path,
    dst_orig: &Path,
    quality: u8,
) -> Result<ConvertOutcome, String> {
    let src_bytes = file_size(src);
    if dst_webp.is_file() {
        let dts = file_time(dst_webp).unwrap_or(SystemTime::UNIX_EPOCH);
        let sts = file_time(src).unwrap_or(SystemTime::UNIX_EPOCH);
        let floor = sts
            .checked_sub(Duration::from_secs(1))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let wsz = file_size(dst_webp);
        if wsz > 0 && dts >= floor {
            // 若旧原图仍残留在输出目录则顺手清理
            if dst_orig != dst_webp && dst_orig.is_file() {
                let _ = fs::remove_file(dst_orig);
            }
            return Ok(ConvertOutcome::SkippedSame {
                src_bytes,
                webp_bytes: wsz,
            });
        }
    }

    let img = image::open(src).map_err(|e| format!("解码图片失败：{}", e))?;
    let encoder = webp::Encoder::from_image(&img).map_err(|e| format!("初始化 WebP 编码器失败：{}", e))?;
    let q = (quality.clamp(10, 100)) as f32;
    let mem = encoder.encode(q);
    let webp_bytes = mem.len() as u64;

    // 体积保护：如果转完反而比原图更大（例如极小的纯色图或极高压缩比 JPG），保留原图
    if webp_bytes == 0 || (src_bytes > 0 && webp_bytes >= src_bytes) {
        if dst_webp.is_file() {
            let _ = fs::remove_file(dst_webp);
        }
        return Ok(ConvertOutcome::KeptOriginal);
    }

    atomic_write(dst_webp, &mem).map_err(|e| format!("写入 WebP 失败：{}", e))?;
    if dst_orig != dst_webp && dst_orig.is_file() {
        let _ = fs::remove_file(dst_orig);
    }
    Ok(ConvertOutcome::Converted {
        src_bytes,
        webp_bytes,
    })
}

// ---------------- HTML 图片引用同步改写 ----------------
fn re_attr() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"(?i)\b(?:src|data-src|data-original|poster|href)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
            .unwrap()
    })
}

fn re_css_url() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"(?i)url\(\s*(?:"([^"]*)"|'([^']*)'|([^)"']*))\s*\)"#).unwrap()
    })
}

fn re_srcset() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)\bsrcset\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap())
}

fn pct_decode(s: &str) -> String {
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

fn pct_encode_filename_like(orig_raw_name: &str, new_name: &str) -> String {
    // 如果原引用中使用了 % 编码（例如含空格/中文被编码过），则按需编码特殊字符
    let had_pct = orig_raw_name.contains('%');
    let mut out = String::with_capacity(new_name.len());
    for ch in new_name.chars() {
        match ch {
            ' ' => out.push_str("%20"),
            '%' => out.push_str("%25"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            '"' => out.push_str("%22"),
            '\'' => out.push_str("%27"),
            c if had_pct && !c.is_ascii() => {
                let mut buf = [0u8; 4];
                for byte in c.encode_utf8(&mut buf).as_bytes() {
                    out.push_str(&format!("%{:02X}", byte));
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// 将单条 HTML 引用值（如 `./assets/fig%201.png?v=2`）在命中 `converted_abs_map` 时改写为新文件名
fn rewrite_ref_value(
    raw_val: &str,
    html_dir: &Path,
    out_root: &Path,
    converted_abs_map: &HashMap<String, String>,
) -> Option<String> {
    let v = raw_val.trim();
    if v.is_empty() {
        return None;
    }
    let low = v.to_lowercase();
    if low.starts_with("http://")
        || low.starts_with("https://")
        || low.starts_with("//")
        || low.starts_with("data:")
        || low.starts_with("mailto:")
        || low.starts_with('#')
        || low.starts_with("javascript:")
        || low.starts_with("file:")
    {
        return None;
    }

    // 拆分路径部分与 ?query / #hash 后缀
    let split_idx = v.find(['?', '#']).unwrap_or(v.len());
    let path_part = &v[..split_idx];
    let suffix = &v[split_idx..];

    let decoded = pct_decode(path_part).replace('/', "\\");
    let resolved = if decoded.starts_with('\\') {
        crate::util::absolute(&out_root.join(decoded.trim_start_matches('\\')))
    } else {
        crate::util::absolute(&html_dir.join(&decoded))
    };

    let key = norm_key(&resolved.to_string_lossy());
    let new_filename = converted_abs_map.get(&key)?;

    // 保留原引用里的目录前缀与斜杠风格（例如 `./assets/` 或 `../imgs/`）
    let (dir_prefix, raw_fname) = match path_part.rfind(['/', '\\']) {
        Some(pos) => (&path_part[..=pos], &path_part[pos + 1..]),
        None => ("", path_part),
    };
    let encoded_new = pct_encode_filename_like(raw_fname, new_filename);
    let rewritten = format!("{}{}{}", dir_prefix, encoded_new, suffix);
    if rewritten == raw_val {
        None
    } else {
        Some(rewritten)
    }
}

/// 改写单个 HTML 文件内所有指向已转 WebP 图片的引用；返回改写处数。
pub fn rewrite_html_file(
    html_path: &Path,
    out_root: &Path,
    converted_abs_map: &HashMap<String, String>,
) -> Result<usize, String> {
    if converted_abs_map.is_empty() {
        return Ok(0);
    }
    let bytes = fs::read(html_path).map_err(|e| format!("读取 HTML 失败：{}", e))?;
    let bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    let body = if bom { &bytes[3..] } else { &bytes[..] };
    let Ok(text) = std::str::from_utf8(body) else {
        return Ok(0);
    };
    let html_dir = html_path.parent().unwrap_or(out_root);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();

    for c in re_attr().captures_iter(text) {
        if let Some(m) = c.get(1).or_else(|| c.get(2)) {
            if let Some(new_v) = rewrite_ref_value(m.as_str(), html_dir, out_root, converted_abs_map)
            {
                edits.push((m.start(), m.end(), new_v));
            }
        }
    }
    for c in re_css_url().captures_iter(text) {
        if let Some(m) = c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)) {
            if let Some(new_v) = rewrite_ref_value(m.as_str(), html_dir, out_root, converted_abs_map)
            {
                edits.push((m.start(), m.end(), new_v));
            }
        }
    }
    for c in re_srcset().captures_iter(text) {
        if let Some(m) = c.get(1).or_else(|| c.get(2)) {
            let whole = m.as_str();
            for part in whole.split(',') {
                let p = part.trim();
                let url = p.split_whitespace().next().unwrap_or("");
                if url.is_empty() {
                    continue;
                }
                let off = m.start() + (p.as_ptr() as usize - whole.as_ptr() as usize);
                if let Some(new_v) = rewrite_ref_value(url, html_dir, out_root, converted_abs_map) {
                    edits.push((off, off + url.len(), new_v));
                }
            }
        }
    }

    if edits.is_empty() {
        return Ok(0);
    }

    edits.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut safe: Vec<(usize, usize, String)> = Vec::with_capacity(edits.len());
    let mut last_end = 0usize;
    for (s, e, v) in edits {
        if s >= last_end
            && s <= e
            && e <= text.len()
            && text.is_char_boundary(s)
            && text.is_char_boundary(e)
        {
            safe.push((s, e, v));
            last_end = e;
        }
    }
    let count = safe.len();
    let mut out = text.to_string();
    for (s, e, v) in safe.into_iter().rev() {
        out.replace_range(s..e, &v);
    }
    let mut data = Vec::with_capacity(out.len() + 3);
    if bom {
        data.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    data.extend_from_slice(out.as_bytes());
    atomic_write(html_path, &data).map_err(|e| format!("写回 HTML 失败：{}", e))?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn converts_png_to_smaller_webp_and_rewrites_html() {
        let root = std::env::temp_dir().join(format!("typora_batch_webp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let out_dir = root.join("out");
        fs::create_dir_all(src_dir.join("assets")).unwrap();
        fs::create_dir_all(out_dir.join("assets")).unwrap();

        // 生成一张带平滑渐变与纹理的 256x256 PNG（PNG 较大，有损 WebP 可大幅压缩）
        let mut img = RgbaImage::new(256, 256);
        for (x, y, px) in img.enumerate_pixels_mut() {
            let r = ((x * 3 + y) % 256) as u8;
            let g = ((x + y * 5) % 256) as u8;
            let b = (((x ^ y) * 7) % 256) as u8;
            *px = Rgba([r, g, b, 255]);
        }
        let src_png = src_dir.join("assets/demo pic.png");
        img.save(&src_png).unwrap();

        let dst_webp = out_dir.join("assets/demo pic.webp");
        let dst_orig = out_dir.join("assets/demo pic.png");
        let outcome = convert_image_to_webp(&src_png, &dst_webp, &dst_orig, 80).unwrap();
        match outcome {
            ConvertOutcome::Converted {
                src_bytes,
                webp_bytes,
            } => {
                assert!(webp_bytes < src_bytes, "{} vs {}", webp_bytes, src_bytes);
            }
            other => panic!("期望成功压缩为 WebP，收到 {:?}", other),
        }
        assert!(dst_webp.is_file());

        // 写一个引用该图片的 HTML，验证改写后路径、空格编码与 query 参数全部保留
        let html_path = out_dir.join("index.html");
        fs::write(
            &html_path,
            "<!doctype html><html><body>\
             <img src=\"assets/demo%20pic.png?v=1\">\
             <div style=\"background:url('./assets/demo pic.png')\"></div>\
             </body></html>",
        )
        .unwrap();

        let mut map = HashMap::new();
        map.insert(
            norm_key(&crate::util::absolute(&dst_orig).to_string_lossy()),
            "demo pic.webp".to_string(),
        );
        let n = rewrite_html_file(&html_path, &out_dir, &map).unwrap();
        assert_eq!(n, 2);
        let updated = fs::read_to_string(&html_path).unwrap();
        assert!(updated.contains("src=\"assets/demo%20pic.webp?v=1\""), "{}", updated);
        assert!(updated.contains("url('./assets/demo%20pic.webp')"), "{}", updated);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plan_webp_targets_resolves_same_stem_collisions() {
        let keep = vec![
            (PathBuf::from("a.png"), "sub\\a.png".to_string()),
            (PathBuf::from("a.jpg"), "sub\\a.jpg".to_string()),
        ];
        let plan = plan_webp_targets(&keep);
        assert_eq!(plan.get("sub\\a.png").unwrap(), "sub\\a.webp");
        assert_eq!(plan.get("sub\\a.jpg").unwrap(), "sub\\a_jpg.webp");
    }
}
