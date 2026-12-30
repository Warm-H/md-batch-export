#![windows_subsystem = "windows"]

mod cdp;
mod checks;
mod cli;
mod config;
mod export;
mod organize;
mod typora;
mod ui;
mod updater;
mod util;
mod webp_conv;

use eframe::egui;
use ui::win32::{attach_parent_console, say_box, single_instance};
use ui::{App, APP_TITLE};

fn main() {
    std::panic::set_hook(Box::new(|info| {
        let p = util::work_dir().join("crash.log");
        let _ = std::fs::write(&p, format!("{}\n{}\n\n", util::now_full(), info));
        // 即使发生意外 panic，也尝试还原 Typora 调试端口配置
        let _ = typora::restore_debug_flag();
    }));

    // 清理上次就地更新留下的 .exe.old 备份文件
    updater::cleanup_old_binary();

    // 清理旧版本（2.0.0）可能常驻在 Typora 配置里的 9222 端口
    if let Some(msg) = typora::cleanup_legacy_injection() {
        let _ = std::fs::write(
            util::work_dir().join("last_cleanup.txt"),
            format!("{}\n{}\n", util::now_full(), msg),
        );
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| {
        a == "--cli"
            || a == "--help"
            || a == "-h"
            || a == "--version"
            || a == "-V"
            || a == "--check-update"
    }) {
        attach_parent_console();
        let code = cli::run(&args);
        let _ = typora::restore_debug_flag();
        std::process::exit(code);
    }

    if !single_instance() {
        say_box(
            "程序已经在运行中，请勿重复打开。\n\n（如果看不到窗口，请检查任务栏或是否被其他窗口遮挡）",
            APP_TITLE,
        );
        return;
    }

    let opt = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1140.0, 790.0])
            .with_min_inner_size([920.0, 620.0])
            .with_decorations(false)
            .with_icon(egui::IconData {
                rgba: include_bytes!("../app64.rgba").to_vec(),
                width: 64,
                height: 64,
            })
            .with_title(APP_TITLE),
        persist_window: false,
        ..Default::default()
    };

    if let Err(e) = eframe::run_native(APP_TITLE, opt, Box::new(|cc| Ok(Box::new(App::new(cc))))) {
        let p = util::work_dir().join("crash.log");
        let _ = std::fs::write(
            &p,
            format!("{}\n图形界面启动失败：{}\n\n", util::now_full(), e),
        );
        say_box(&format!("窗口没能创建出来：\n\n{}", e), APP_TITLE);
    }

    if let Some(msg) = typora::restore_debug_flag() {
        if !msg.contains("无需还原") {
            let _ = std::fs::write(
                util::work_dir().join("last_cleanup.txt"),
                format!("{}\n{}\n", util::now_full(), msg),
            );
        }
    }
}
