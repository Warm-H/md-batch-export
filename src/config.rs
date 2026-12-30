//! 应用配置持久化与导出格式定义。
//! 兼容 v2.0 的 `cfg.json` 字段，新增项均提供默认值。
use crate::typora::process::find_typora;
use crate::util::{atomic_write, work_dir};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 支持的 Typora 导出格式
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExportFormat {
    Pdf,
    Html,
    HtmlWithoutStyle,
    Image,
    Docx,
}

impl ExportFormat {
    /// Typora 内部 `ClientCommand.export({ type })` 使用的格式标识
    pub fn typora_type(&self) -> &'static str {
        match self {
            ExportFormat::Pdf => "pdf",
            ExportFormat::Html => "html",
            ExportFormat::HtmlWithoutStyle => "html-without-style",
            ExportFormat::Image => "image",
            ExportFormat::Docx => "docx",
        }
    }

    /// 输出文件扩展名（不含点号）
    pub fn ext(&self) -> &'static str {
        match self {
            ExportFormat::Pdf => "pdf",
            ExportFormat::Html | ExportFormat::HtmlWithoutStyle => "html",
            ExportFormat::Image => "png",
            ExportFormat::Docx => "docx",
        }
    }

    /// 唯一配置/命令行键值
    pub fn key(&self) -> &'static str {
        match self {
            ExportFormat::Pdf => "pdf",
            ExportFormat::Html => "html",
            ExportFormat::HtmlWithoutStyle => "html-plain",
            ExportFormat::Image => "image",
            ExportFormat::Docx => "docx",
        }
    }

    /// 界面与日志展示名
    pub fn label(&self) -> &'static str {
        match self {
            ExportFormat::Pdf => "PDF",
            ExportFormat::Html => "HTML",
            ExportFormat::HtmlWithoutStyle => "HTML(无样式)",
            ExportFormat::Image => "PNG图片",
            ExportFormat::Docx => "Word(DOCX)",
        }
    }

    pub fn from_key(s: &str) -> Option<ExportFormat> {
        match s.trim().to_lowercase().as_str() {
            "pdf" => Some(ExportFormat::Pdf),
            "html" => Some(ExportFormat::Html),
            "html-plain" | "html-without-style" => Some(ExportFormat::HtmlWithoutStyle),
            "image" | "png" => Some(ExportFormat::Image),
            "docx" | "word" => Some(ExportFormat::Docx),
            _ => None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_update_repo() -> String {
    crate::updater::DEFAULT_UPDATE_REPO.to_string()
}

fn default_update_mirror() -> String {
    crate::updater::DEFAULT_UPDATE_MIRROR.to_string()
}

fn default_webp_quality() -> u8 {
    82
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub folder: String,
    pub typora: String,
    /// 可选自定义输出目录；为空则与原 `.md` 同目录输出（默认行为）
    pub output_dir: String,
    /// 额外排除的子目录名或通配模式（逗号分隔，如 `drafts, tmp*`；已内置跳过 .git / node_modules）
    pub exclude_dirs: String,
    #[serde(default = "default_true")]
    pub pdf: bool,
    #[serde(default = "default_true")]
    pub html: bool,
    pub html_plain: bool,
    pub image: bool,
    pub docx: bool,
    #[serde(default = "default_true")]
    pub recursive: bool,
    #[serde(default = "default_true")]
    pub skip: bool,
    #[serde(default = "default_true")]
    pub strict: bool,
    pub product: String,
    pub drop_nonweb: bool,
    pub link: bool,
    /// 整理时清理目标目录中源目录已不存在的陈旧文件
    pub clean_stale: bool,
    /// 纯 HTML 整理：若文件夹（含其全部子文件夹）下无 HTML，则删除该文件夹
    #[serde(default = "default_true")]
    pub prune_no_html_dirs: bool,
    /// 纯 HTML 整理：自动将 PNG/JPG/BMP/TIFF 转为 WebP 压缩并同步更新 HTML 引用
    #[serde(default = "default_true")]
    pub convert_webp: bool,
    /// WebP 压缩质量（10~100，默认 82）
    #[serde(default = "default_webp_quality")]
    pub webp_quality: u8,
    /// Typora 在跑（且未开调试端口）时允许自动关闭重启
    pub kill_ok: bool,
    /// 深色主题
    pub dark_mode: bool,
    /// GitHub 更新仓库（格式 `owner/repo`）
    #[serde(default = "default_update_repo")]
    pub update_repo: String,
    /// GitHub 加速源（`auto` 自动优选内置国内镜像 / `direct` 直连 / 自定义镜像前缀如 `https://ghfast.top/`）
    #[serde(default = "default_update_mirror")]
    pub update_mirror: String,
    /// 启动时静默检查 GitHub Releases 更新
    #[serde(default = "default_true")]
    pub auto_check_update: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            folder: String::new(),
            typora: find_typora(),
            output_dir: String::new(),
            exclude_dirs: String::new(),
            pdf: true,
            html: true,
            html_plain: false,
            image: false,
            docx: false,
            recursive: true,
            skip: true,
            strict: true,
            product: String::new(),
            drop_nonweb: false,
            link: false,
            clean_stale: false,
            prune_no_html_dirs: true,
            convert_webp: true,
            webp_quality: 82,
            kill_ok: false,
            dark_mode: false,
            update_repo: default_update_repo(),
            update_mirror: default_update_mirror(),
            auto_check_update: true,
        }
    }
}

impl AppConfig {
    pub fn selected_formats(&self) -> Vec<ExportFormat> {
        let mut out = Vec::new();
        if self.pdf {
            out.push(ExportFormat::Pdf);
        }
        if self.html {
            out.push(ExportFormat::Html);
        } else if self.html_plain {
            // HTML 与 HTML(无样式) 扩展名都是 .html，若同时勾选优先带样式的 HTML
            out.push(ExportFormat::HtmlWithoutStyle);
        }
        if self.image {
            out.push(ExportFormat::Image);
        }
        if self.docx {
            out.push(ExportFormat::Docx);
        }
        out
    }

    pub fn config_path() -> PathBuf {
        work_dir().join("cfg.json")
    }

    pub fn load() -> Self {
        let mut cfg = match std::fs::read_to_string(Self::config_path()) {
            Ok(txt) => serde_json::from_str::<AppConfig>(&txt).unwrap_or_default(),
            Err(_) => Self::default(),
        };
        if cfg.typora.trim().is_empty() || !Path::new(&cfg.typora).is_file() {
            let detected = find_typora();
            if !detected.is_empty() {
                cfg.typora = detected;
            }
        }
        cfg
    }

    pub fn save(&self) {
        if let Ok(txt) = serde_json::to_string_pretty(self) {
            let _ = atomic_write(&Self::config_path(), txt.as_bytes());
        }
    }
}
