//! 命令行模式（支持 --help、多格式导出、整理/检查、Ctrl+C 优雅停止与规范退出码）。
use crate::config::ExportFormat;
use crate::export::{self, APP_NAME, APP_VER};
use crate::organize;
use crate::typora::process::find_typora;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static CLI_CANCEL: OnceLock<Arc<AtomicBool>> = OnceLock::new();

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> i32 {
    if let Some(c) = CLI_CANCEL.get() {
        c.store(true, Ordering::SeqCst);
        eprintln!("\n[cli] 收到中断信号，正在安全收尾并还原 Typora 配置…");
        return 1;
    }
    0
}

fn install_ctrl_handler(cancel: Arc<AtomicBool>) {
    let _ = CLI_CANCEL.set(cancel);
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    }
}

pub fn print_help() {
    println!("{} {}", APP_NAME, APP_VER);
    println!();
    println!("用法：");
    println!("  typora_batch.exe --cli --folder <目录> [导出选项]");
    println!("  typora_batch.exe --cli --organize <pdf|html|dates|fiximg|mdimg> --folder <目录> [整理选项]");
    println!("  typora_batch.exe --cli --check-update [--repo <owner/repo>] [--mirror <auto|direct|URL>]");
    println!();
    println!("导出选项：");
    println!("  --folder <路径>      素材目录或单个 .md 文件（必填）");
    println!("  --out-dir <路径>     可选自定义输出目录（默认输出到 .md 同目录）");
    println!("  --exclude <目录列表> 额外排除的子目录名/通配符（逗号分隔，已内置排除 .git / node_modules）");
    println!("  --typora <exe路径>   手动指定 Typora.exe（默认自动从注册表/常见路径探测）");
    println!("  --pdf                导出 PDF（未指定任何格式时默认 --pdf --html）");
    println!("  --html               导出 HTML（带主题样式）");
    println!("  --html-plain         导出无样式 HTML（与 --html 互斥时生效）");
    println!("  --image              导出 PNG 长图");
    println!("  --docx               导出 Word (.docx，需本机 Typora 已配置 Pandoc)");
    println!("  --no-recursive       仅扫描当前层目录，不递归子目录");
    println!("  --no-skip            强制重导，不跳过已存在且最新的产物");
    println!("  --no-strict          放宽图片校验（图片缺失时仍继续导出）");
    println!("  --dry-run            仅预扫描并输出待导出清单，不启动 Typora");
    println!("  --json-report        额外输出结构化 JSON 汇总报告（便于 CI/脚本解析）");
    println!("  --kill-typora        若 Typora 正在运行但未开调试端口，允许自动重启它");
    println!();
    println!("整理/检查选项：");
    println!("  --organize <模式>    pdf | html | dates | fiximg | mdimg");
    println!("  --product <名称>     输出目录前缀产品名（默认取源文件夹名）");
    println!("  --drop-nonweb        [html] 额外过滤压缩包/数据库/办公文档等非网页文件");
    println!("  --prune-no-html      [html] 删除无 HTML（含全部子文件夹均无 HTML）的目录");
    println!("  --webp               [html] 将 PNG/JPG/BMP/TIFF 压缩转为 WebP 并同步改写 HTML 引用");
    println!("  --webp-quality <N>   [html] WebP 压缩质量（10~100，默认 82）");
    println!("  --link               [pdf/html] 同盘优先使用硬链接省空间");
    println!("  --clean-stale        [pdf/html] 清理目标目录中源目录已删除的陈旧文件");
    println!("  --dry-run            [fiximg] 只检测图片路径不改写 HTML");
}

fn get_opt(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1))
        .map(|s| s.trim_matches('"').replace('/', "\\"))
}

fn has_flag(args: &[String], key: &str) -> bool {
    args.iter().any(|a| a == key)
}

/// 执行 CLI 并返回进程退出码（0=成功，1=参数或执行存在失败，130=用户中断）
pub fn run(args: &[String]) -> i32 {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        print_help();
        return 0;
    }
    if has_flag(args, "--version") || has_flag(args, "-V") {
        println!("{} {}", APP_NAME, APP_VER);
        return 0;
    }
    if has_flag(args, "--check-update") {
        let repo = get_opt(args, "--repo")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| crate::updater::DEFAULT_UPDATE_REPO.to_string());
        let mirror = get_opt(args, "--mirror")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| crate::updater::DEFAULT_UPDATE_MIRROR.to_string());
        println!(
            "[cli] 正在检查 GitHub 更新（仓库 {} · 加速源 {}）…",
            repo, mirror
        );
        match crate::updater::check_latest(&repo, &mirror) {
            crate::updater::CheckOutcome::UpToDate {
                current,
                latest,
                html_url,
                via,
            } => {
                println!(
                    "当前已是最新版本：v{}（GitHub 最新：v{} · 通道：{}）",
                    current, latest, via
                );
                if !html_url.is_empty() {
                    println!("发布页：{}", html_url);
                }
                return 0;
            }
            crate::updater::CheckOutcome::Available(info) => {
                println!(
                    "发现新版本：v{}（当前 v{}，发布日期 {} · 通道：{}）",
                    info.version,
                    crate::updater::CURRENT_VERSION,
                    info.published_at,
                    info.via
                );
                println!("标题：{}", info.name);
                println!("发布页：{}", info.html_url);
                if let (Some(n), Some(u)) = (&info.asset_name, &info.asset_url) {
                    println!("安装包：{} → {}", n, u);
                }
                return 0;
            }
            crate::updater::CheckOutcome::Error(e) => {
                eprintln!("检查更新失败：{}", e);
                return 1;
            }
        }
    }

    let cancel = Arc::new(AtomicBool::new(false));
    install_ctrl_handler(cancel.clone());

    if let Some(m) = get_opt(args, "--organize") {
        return run_org(args, &m, cancel);
    }

    let Some(folder) = get_opt(args, "--folder") else {
        eprintln!("错误：缺少必填参数 --folder <目录>\n");
        print_help();
        return 2;
    };

    let mut formats = Vec::new();
    let explicit_fmt = has_flag(args, "--pdf")
        || has_flag(args, "--html")
        || has_flag(args, "--html-plain")
        || has_flag(args, "--image")
        || has_flag(args, "--docx");
    if !explicit_fmt {
        formats.push(ExportFormat::Pdf);
        formats.push(ExportFormat::Html);
    } else {
        if has_flag(args, "--pdf") {
            formats.push(ExportFormat::Pdf);
        }
        if has_flag(args, "--html") {
            formats.push(ExportFormat::Html);
        } else if has_flag(args, "--html-plain") {
            formats.push(ExportFormat::HtmlWithoutStyle);
        }
        if has_flag(args, "--image") {
            formats.push(ExportFormat::Image);
        }
        if has_flag(args, "--docx") {
            formats.push(ExportFormat::Docx);
        }
    }

    let typora = get_opt(args, "--typora").unwrap_or_else(find_typora);
    let output_dir = get_opt(args, "--out-dir").unwrap_or_default();
    let exclude_dirs = get_opt(args, "--exclude")
        .map(|s| crate::util::parse_exclude_patterns(&s))
        .unwrap_or_default();
    let job = export::JobCfg {
        folder,
        typora,
        output_dir,
        exclude_dirs,
        formats,
        recursive: !has_flag(args, "--no-recursive"),
        skip_existing: !has_flag(args, "--no-skip"),
        strict_img: !has_flag(args, "--no-strict"),
        plan_only: has_flag(args, "--dry-run"),
        allow_kill: has_flag(args, "--kill-typora"),
        emit_json_report: has_flag(args, "--json-report"),
        only_files: None,
    };

    println!("[cli] 目录 {} · Typora {}", job.folder, job.typora);
    let exit_code = Arc::new(Mutex::new(0i32));
    let ec = exit_code.clone();
    let emit: export::Emit = Arc::new(move |e: export::Event| match e {
        export::Event::Log(l) => println!("{}", l),
        export::Event::Prog(d, t, _eta, _cur) => {
            if d == 0 || d == t {
                println!("[cli] 进度 {}/{}", d, t);
            }
        }
        export::Event::Done(s) => {
            println!("{}", s.headline());
            println!("[cli] 报告 {}", s.report);
            if !s.json_report.is_empty() {
                println!("[cli] JSON报告 {}", s.json_report);
            }
            println!("[cli] 完成");
            let code = if s.cancelled {
                130
            } else if !s.fail.is_empty() {
                1
            } else {
                0
            };
            *ec.lock().unwrap() = code;
        }
    });
    export::run(job, cancel, emit);
    let code = *exit_code.lock().unwrap();
    code
}

fn run_org(args: &[String], mode_s: &str, cancel: Arc<AtomicBool>) -> i32 {
    let mode = match mode_s.to_lowercase().as_str() {
        "html" => organize::Mode::Html,
        "pdf" => organize::Mode::Pdf,
        "dates" => organize::Mode::Dates,
        "fiximg" => organize::Mode::FixImg,
        "mdimg" => organize::Mode::CheckMdImg,
        other => {
            eprintln!(
                "错误：--organize 只支持 pdf / html / dates / fiximg / mdimg，收到：{}",
                other
            );
            return 2;
        }
    };
    let Some(src) = get_opt(args, "--folder") else {
        eprintln!("错误：缺少必填参数 --folder <目录>");
        return 2;
    };
    let product = get_opt(args, "--product")
        .filter(|x| !x.trim().is_empty())
        .unwrap_or_else(|| organize::product_of(&src));
    let out_name = mode.out_dir_name(&product);
    if out_name.is_empty() {
        println!("[cli] {} · 源 {}", mode.tag(), src);
    } else {
        let out = organize::sibling_out(&src, &out_name);
        println!("[cli] {} · 源 {} · 输出 {}", mode.tag(), src, out.display());
    }

    let webp_quality = get_opt(args, "--webp-quality")
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(82)
        .clamp(10, 100);

    let cfg = organize::Cfg {
        src,
        product,
        mode,
        drop_nonweb: has_flag(args, "--drop-nonweb"),
        link: has_flag(args, "--link"),
        clean_stale: has_flag(args, "--clean-stale"),
        prune_no_html_dirs: has_flag(args, "--prune-no-html"),
        convert_webp: has_flag(args, "--webp"),
        webp_quality,
        dry: has_flag(args, "--dry-run"),
    };

    let exit_code = Arc::new(Mutex::new(0i32));
    let ec = exit_code.clone();
    let emit: organize::Emit = Arc::new(move |e: organize::Event| match e {
        organize::Event::Log(l) => println!("{}", l),
        organize::Event::Prog(_, _) => {}
        organize::Event::Done(s) => {
            println!("{}", s.headline());
            if !s.out.is_empty() {
                println!("[cli] 输出 {}", s.out);
            }
            if !s.report.is_empty() {
                println!("[cli] 报告 {}", s.report);
            }
            println!("[cli] 日志 {}", s.log);
            println!("[cli] 完成");
            let code = if s.cancelled {
                130
            } else if !s.fails.is_empty() {
                1
            } else {
                0
            };
            *ec.lock().unwrap() = code;
        }
    });
    organize::run(cfg, cancel, emit);
    let code = *exit_code.lock().unwrap();
    code
}
