//! Typora `conf.user.json` 临时调试端口注入与还原。
//!
//! 相比 v2.0 的关键修复与优化：
//! 1. `flags_span` 严格跳过 `//` 与 `/* */` JSONC 注释，不再误匹配注释里的 `"flags"` 示例。
//! 2. 修复替换已有端口值时多拼出一对引号（`""9300""`）导致 JSON 损坏的 bug。
//! 3. 提供 `DebugPortGuard` RAII 守卫，无论正常完成、出错返回还是取消都能自动还原配置。
use crate::util::{atomic_write, now_stamp};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

const FLAG_NAME: &str = "remote-debugging-port";

pub fn conf_path() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    PathBuf::from(appdata)
        .join("Typora")
        .join("conf")
        .join("conf.user.json")
}

fn orig_sidecar() -> PathBuf {
    let mut s = conf_path().into_os_string();
    s.push(".typora-rust-orig");
    PathBuf::from(s)
}

/// 去除 JSONC 注释（`//`、`/* */`）以及对象/数组尾逗号，便于 serde_json 解析。
pub fn strip_jsonc(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut no_comments = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            no_comments.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            no_comments.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            if i + 1 < chars.len() {
                i += 2;
            } else {
                break;
            }
            continue;
        }
        no_comments.push(c);
        i += 1;
    }

    // 去掉尾逗号
    let chars: Vec<char> = no_comments.chars().collect();
    let mut res = String::with_capacity(no_comments.len());
    let mut k = 0;
    in_str = false;
    esc = false;
    while k < chars.len() {
        let c = chars[k];
        if in_str {
            res.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            k += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            res.push(c);
            k += 1;
            continue;
        }
        if c == ',' {
            let mut j = k + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == ']' || chars[j] == '}') {
                k += 1;
                continue;
            }
        }
        res.push(c);
        k += 1;
    }
    res
}

/// 跳过空白与 JSONC 注释，返回下一个有效字节位置
fn skip_ws_and_comments(bs: &[u8], mut i: usize) -> usize {
    while i < bs.len() {
        if bs[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < bs.len() && bs[i] == b'/' && bs[i + 1] == b'/' {
            i += 2;
            while i < bs.len() && bs[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bs.len() && bs[i] == b'/' && bs[i + 1] == b'*' {
            i += 2;
            while i + 1 < bs.len() && !(bs[i] == b'*' && bs[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < bs.len() { i + 2 } else { bs.len() };
        } else {
            break;
        }
    }
    i
}

/// 扫描一段 `[ ... ]` 数组，跳过字符串与注释，返回其结束位置（闭括号后的字节索引）
fn scan_array_end(bs: &[u8], start: usize) -> Option<usize> {
    if bs.get(start) != Some(&b'[') {
        return None;
    }
    let mut i = start;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    while i < bs.len() {
        let b = bs[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bs.len() && bs[i + 1] == b'/' {
            i += 2;
            while i < bs.len() && bs[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bs.len() && bs[i + 1] == b'*' {
            i += 2;
            while i + 1 < bs.len() && !(bs[i] == b'*' && bs[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < bs.len() { i + 2 } else { bs.len() };
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == b'[' {
            depth += 1;
        } else if b == b']' {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// 注释感知地查找 `"flags": [ ... ]` 中数组部分的 `[start, end)` 字节区间。
fn flags_span(text: &str) -> Option<(usize, usize)> {
    let bs = text.as_bytes();
    let mut i = 0usize;
    while i < bs.len() {
        i = skip_ws_and_comments(bs, i);
        if i >= bs.len() {
            break;
        }
        if bs[i] == b'"' {
            // 读取字符串字面量
            let str_start = i;
            i += 1;
            let mut esc = false;
            while i < bs.len() {
                if esc {
                    esc = false;
                } else if bs[i] == b'\\' {
                    esc = true;
                } else if bs[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            if &text[str_start..i] == "\"flags\"" {
                let after = skip_ws_and_comments(bs, i);
                if bs.get(after) == Some(&b':') {
                    let arr_start = skip_ws_and_comments(bs, after + 1);
                    if let Some(arr_end) = scan_array_end(bs, arr_start) {
                        return Some((arr_start, arr_end));
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

pub fn read_conf_flags(text: &str) -> Vec<Value> {
    match flags_span(text) {
        Some((a, b)) => {
            let raw = strip_jsonc(&text[a..b]);
            serde_json::from_str::<Vec<Value>>(&raw).unwrap_or_default()
        }
        None => vec![],
    }
}

fn flag_index(flags: &[Value]) -> Option<usize> {
    flags
        .iter()
        .position(|f| f.get(0).and_then(|x| x.as_str()) == Some(FLAG_NAME))
}

fn flag_value(flags: &[Value]) -> String {
    flag_index(flags)
        .and_then(|i| flags[i].get(1).and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string()
}

/// 在 flags 数组 `[a, b)` 范围内注释感知地查找 `["remote-debugging-port", ...]` 项的文本范围。
fn entry_span(text: &str, a: usize, b: usize) -> Option<(usize, usize)> {
    let bs = text.as_bytes();
    let mut i = a + 1;
    while i < b {
        i = skip_ws_and_comments(bs, i);
        if i >= b {
            break;
        }
        if bs[i] == b'[' {
            let end = scan_array_end(bs, i)?;
            if end <= b {
                let raw = strip_jsonc(&text[i..end]);
                if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw) {
                    if items.first().and_then(|x| x.as_str()) == Some(FLAG_NAME) {
                        return Some((i, end));
                    }
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    None
}

/// 文本级最小改动 `flags` 中的 `remote-debugging-port` 项，保留所有 JSONC 注释与格式。
/// `port = None` 表示删除该项；`port = Some("9222")` 表示写入或替换该项。
pub fn patch_flag(text: &str, port: Option<&str>) -> Option<String> {
    let (a, b) = flags_span(text)?;
    let entry = entry_span(text, a, b);
    match (entry, port) {
        (Some((s, e)), None) => {
            let bs = text.as_bytes();
            let (mut ds, mut de) = (s, e);
            // 优先吞掉前一个逗号；如果是第一项则吞掉后面的逗号
            let mut i = s;
            while i > a + 1 && bs[i - 1].is_ascii_whitespace() {
                i -= 1;
            }
            if i > a + 1 && bs[i - 1] == b',' {
                ds = i - 1;
            } else {
                let mut j = e;
                while j < b - 1 && bs[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < b - 1 && bs[j] == b',' {
                    de = j + 1;
                }
            }
            Some(format!("{}{}", &text[..ds], &text[de..]))
        }
        (Some((s, e)), Some(p)) => {
            let seg = &text[s..e];
            let q1 = seg.find('"')?;
            let q2 = seg[q1 + 1..].find('"')? + q1 + 1;
            let q3 = seg[q2 + 1..].find('"')? + q2 + 1;
            let q4 = seg[q3 + 1..].find('"')? + q3 + 1;
            if !seg[q2 + 1..q3]
                .chars()
                .all(|c| c.is_whitespace() || c == ',')
            {
                return None;
            }
            // 修复原版双引号 bug：&text[..s + q3] 在开引号前，&text[s + q4 + 1..] 在闭引号后
            Some(format!(
                "{}\"{}\"{}",
                &text[..s + q3],
                p,
                &text[s + q4 + 1..]
            ))
        }
        (None, None) => Some(text.to_string()),
        (None, Some(p)) => {
            let bs = text.as_bytes();
            let close = b - 1;
            let mut k = close;
            while k > a + 1 && bs[k - 1].is_ascii_whitespace() {
                k -= 1;
            }
            if k == a + 1 {
                Some(format!(
                    "{}[\"{}\", \"{}\"]{}",
                    &text[..a + 1],
                    FLAG_NAME,
                    p,
                    &text[a + 1..]
                ))
            } else {
                let sep = if bs[k - 1] == b',' { "" } else { "," };
                Some(format!(
                    "{}{}[\"{}\", \"{}\"]{}",
                    &text[..k],
                    sep,
                    FLAG_NAME,
                    p,
                    &text[k..]
                ))
            }
        }
    }
}

fn prune_backups(dir: &Path) {
    let mut items: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().starts_with("conf.user.json.bak-typora-rust-"))
                    .unwrap_or(false)
            })
            .collect(),
        Err(_) => return,
    };
    if items.len() <= 3 {
        return;
    }
    items.sort();
    for p in items.into_iter().rev().skip(3) {
        let _ = fs::remove_file(p);
    }
}

/// 临时把 `remote-debugging-port` 写入 Typora 配置，并在退出时通过 `restore_debug_flag` 还原。
pub fn ensure_debug_flag(port: u16) -> (bool, String) {
    let p = conf_path();
    if !p.exists() {
        return (false, format!("未找到配置文件：{}", p.display()));
    }
    let text = match fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) => return (false, format!("读取配置失败：{}", e)),
    };
    if flags_span(&text).is_none() {
        return (
            false,
            format!("配置里没有 flags 字段，请手动加入：{}", p.display()),
        );
    }
    let flags = read_conf_flags(&text);
    let need = port.to_string();
    let cur = flag_value(&flags);
    if cur == need {
        return (false, format!("配置已包含调试端口 {}", port));
    }
    let sc = orig_sidecar();
    if !sc.exists() {
        let orig = if cur.is_empty() {
            "ABSENT".to_string()
        } else {
            cur.clone()
        };
        if let Err(e) = atomic_write(&sc, orig.as_bytes()) {
            return (false, format!("无法记录原配置（{}），已放弃改动配置", e));
        }
    }
    let bak = p.with_extension(format!("json.bak-typora-rust-{}", now_stamp()));
    let _ = fs::copy(&p, &bak);
    prune_backups(p.parent().unwrap_or(Path::new(".")));

    let out = patch_flag(&text, Some(&need)).unwrap_or_else(|| {
        let mut f2 = flags.clone();
        match flag_index(&f2) {
            Some(i) => f2[i] = json!([FLAG_NAME, need]),
            None => f2.push(json!([FLAG_NAME, need])),
        }
        let (a, b) = flags_span(&text).unwrap_or((0, 0));
        let new_txt = serde_json::to_string(&f2).unwrap_or_else(|_| "[]".into());
        format!("{}{}{}", &text[..a], new_txt, &text[b..])
    });

    if let Err(e) = atomic_write(&p, out.as_bytes()) {
        return (false, format!("写入配置失败：{}", e));
    }
    (
        true,
        format!(
            "已临时写入调试端口 {}（退出时还原，备份 {}）",
            port,
            bak.file_name()
                .map(|x| x.to_string_lossy().to_string())
                .unwrap_or_default()
        ),
    )
}

/// 读取用户自己预先配置在 `conf.user.json` 里的调试端口（不含旁注临时注入）
pub fn conf_debug_port() -> Option<u16> {
    let text = fs::read_to_string(conf_path()).ok()?;
    let v = flag_value(&read_conf_flags(&text));
    v.parse::<u16>().ok().filter(|p| *p > 1024)
}

/// 清理早期 2.0.0 版本可能遗留的常驻 9222 端口配置
pub fn cleanup_legacy_injection() -> Option<String> {
    if orig_sidecar().exists() {
        return None;
    }
    let p = conf_path();
    let text = fs::read_to_string(&p).ok()?;
    let flags = read_conf_flags(&text);
    if flag_value(&flags) != "9222" {
        return None;
    }
    let out = patch_flag(&text, None)?;
    if out == text {
        return None;
    }
    let bak = p.with_extension(format!("json.bak-typora-rust-{}", now_stamp()));
    let _ = fs::copy(&p, &bak);
    prune_backups(p.parent().unwrap_or(Path::new(".")));
    atomic_write(&p, out.as_bytes()).ok()?;
    Some("检测到旧版本常驻在 Typora 配置里的调试端口 9222，已移除（如需保留请自行加回）".into())
}

/// 根据旁注文件还原 `conf.user.json`
pub fn restore_debug_flag() -> Option<String> {
    let sc = orig_sidecar();
    let orig = fs::read_to_string(&sc).ok()?.trim().to_string();
    let p = conf_path();
    let mut msg = String::new();
    if let Ok(text) = fs::read_to_string(&p) {
        let want = if orig.is_empty() || orig == "ABSENT" {
            None
        } else {
            Some(orig.as_str())
        };
        if let Some(out) = patch_flag(&text, want) {
            if out != text {
                if let Err(e) = atomic_write(&p, out.as_bytes()) {
                    return Some(format!("还原 Typora 配置失败：{}", e));
                }
                msg = if want.is_none() {
                    "已从 Typora 配置里移除临时调试端口".into()
                } else {
                    format!("已把 Typora 配置的调试端口还原为 {}", orig)
                };
            }
        }
    }
    let _ = fs::remove_file(&sc);
    Some(if msg.is_empty() {
        "Typora 配置无需还原".into()
    } else {
        msg
    })
}

/// RAII 守卫：离开作用域时自动还原临时调试端口配置
pub struct DebugPortGuard {
    logger: Option<crate::util::Logger>,
}

impl DebugPortGuard {
    pub fn new(logger: Option<crate::util::Logger>) -> Self {
        Self { logger }
    }
}

impl Drop for DebugPortGuard {
    fn drop(&mut self) {
        if let Some(msg) = restore_debug_flag() {
            if let Some(log) = &self.logger {
                if !msg.contains("无需还原") {
                    log(&format!("配置还原：{}", msg));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_inserts_into_nonempty_flags() {
        let t = "{\n  \"flags\": [\n    [\"a\", \"1\"]\n  ]\n}\n";
        let out = patch_flag(t, Some("9222")).unwrap();
        assert!(out.contains("[\"remote-debugging-port\", \"9222\"]"), "{}", out);
        assert!(serde_json::from_str::<Value>(&strip_jsonc(&out)).is_ok(), "{}", out);
        assert_eq!(read_conf_flags(&out).len(), 2);
    }

    #[test]
    fn patch_inserts_into_empty_flags() {
        let t = "{\"flags\": []}";
        let out = patch_flag(t, Some("9222")).unwrap();
        assert_eq!(out, "{\"flags\": [[\"remote-debugging-port\", \"9222\"]]}");
        assert!(serde_json::from_str::<Value>(&out).is_ok());
    }

    #[test]
    fn patch_replaces_value_without_double_quotes_and_keeps_comments() {
        let t = "{\n  // 示例 \"flags\": []\n  \"flags\": [\n    // 我自己的开关\n    [\"remote-debugging-port\", \"9222\"]\n  ]\n}\n";
        let out = patch_flag(t, Some("9300")).unwrap();
        assert!(out.contains("[\"remote-debugging-port\", \"9300\"]"), "{}", out);
        assert!(!out.contains("\"\"9300\"\""), "不能出现双引号 bug: {}", out);
        assert!(out.contains("// 我自己的开关"), "注释被吃掉了: {}", out);
        assert!(out.contains("// 示例 \"flags\": []"), "前文注释被破坏: {}", out);
        let parsed: Value = serde_json::from_str(&strip_jsonc(&out)).expect("替换后应为合法 JSONC");
        assert_eq!(parsed["flags"][0][1], "9300");
    }

    #[test]
    fn flags_span_skips_commented_out_flags() {
        let t = "{\n  // \"flags\": [[\"fake\", \"1\"]]\n  /* \"flags\": [] */\n  \"flags\": [[\"real\", \"2\"]]\n}\n";
        let flags = read_conf_flags(t);
        assert_eq!(flags.len(), 1);
        assert_eq!(flags[0][0], "real");
    }

    #[test]
    fn patch_removes_entry_and_commas_cleanly() {
        let t = "{\n  \"flags\": [\n    [\"a\", \"1\"],\n    [\"remote-debugging-port\", \"9222\"]\n  ]\n}";
        let out = patch_flag(t, None).unwrap();
        assert!(!out.contains("remote-debugging-port"), "{}", out);
        assert!(serde_json::from_str::<Value>(&strip_jsonc(&out)).is_ok(), "{}", out);
        assert_eq!(read_conf_flags(&out).len(), 1);

        let t2 = "{\"flags\": [[\"remote-debugging-port\", \"9222\"], [\"b\", \"2\"]]}";
        let out2 = patch_flag(t2, None).unwrap();
        assert!(!out2.contains("remote-debugging-port"), "{}", out2);
        assert!(serde_json::from_str::<Value>(&strip_jsonc(&out2)).is_ok(), "{}", out2);
        assert_eq!(read_conf_flags(&out2).len(), 1);
    }

    #[test]
    fn patch_roundtrip_restore() {
        let t = "{\"flags\": [[\"remote-debugging-port\", \"9300\"]]}";
        let patched = patch_flag(t, Some("9222")).unwrap();
        assert_eq!(patched, "{\"flags\": [[\"remote-debugging-port\", \"9222\"]]}");
        let restored = patch_flag(&patched, Some("9300")).unwrap();
        assert_eq!(restored, t);
        let removed = patch_flag(&restored, None).unwrap();
        assert_eq!(read_conf_flags(&removed).len(), 0);
    }
}
