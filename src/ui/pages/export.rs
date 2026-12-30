//! 「导出」页面：目录配置、Typora 环境状态、格式选择、预扫描预览与任务启停。
use crate::organize;
use crate::ui::app::App;
use crate::ui::widgets::*;
use crate::ui::win32::open_path;
use crate::util::mid;
use eframe::egui::{self, Align, Layout, RichText};

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let p = app.palette();
    let mut want_start = false;
    let mut want_stop = false;
    let mut want_prescan = false;
    let mut want_refresh_env = false;

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 卡片 1：目录与 Typora
            card(
                ui,
                &p,
                "目录与程序",
                "借用本机已授权安装的 Typora 渲染导出，样式与手动导出完全一致",
                |ui| {
                    ui.horizontal(|ui| {
                        row_label(ui, &p, "素材目录");
                        let w = (ui.available_width() - 88.0).max(160.0);
                        text_field(
                            ui,
                            &p,
                            &mut app.cfg.folder,
                            "选择文件夹，或直接把文件夹拖进窗口",
                            w,
                        );
                        if ghost(ui, &p, "浏览…", !app.running) {
                            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                                app.cfg.folder = path.to_string_lossy().to_string();
                                app.cfg.product = organize::product_of(&app.cfg.folder);
                                app.scan_preview = None;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        row_label(ui, &p, "输出目录");
                        let w = (ui.available_width() - 150.0).max(140.0);
                        text_field(
                            ui,
                            &p,
                            &mut app.cfg.output_dir,
                            "留空 = 与原 .md 同目录输出（默认推荐）",
                            w,
                        );
                        if ghost(ui, &p, "浏览…", !app.running) {
                            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                                app.cfg.output_dir = path.to_string_lossy().to_string();
                                app.scan_preview = None;
                            }
                        }
                        if ghost(
                            ui,
                            &p,
                            "清空",
                            !app.running && !app.cfg.output_dir.trim().is_empty(),
                        ) {
                            app.cfg.output_dir.clear();
                            app.scan_preview = None;
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        row_label(ui, &p, "排除目录");
                        let w = (ui.available_width() - 8.0).max(160.0);
                        text_field(
                            ui,
                            &p,
                            &mut app.cfg.exclude_dirs,
                            "可选，逗号分隔，如 drafts, temp*（已默认忽略 .git / node_modules）",
                            w,
                        );
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        row_label(ui, &p, "Typora");
                        let w = (ui.available_width() - 88.0).max(160.0);
                        text_field(ui, &p, &mut app.cfg.typora, "Typora.exe 完整路径", w);
                        if ghost(ui, &p, "浏览…", !app.running) {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("Typora", &["exe"])
                                .pick_file()
                            {
                                app.cfg.typora = path.to_string_lossy().to_string();
                                want_refresh_env = true;
                            }
                        }
                    });

                    // 环境状态提示条
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(84.0);
                        if let Some(env) = &app.env_status {
                            let (fg, bg, tag) = if env.cdp_ready {
                                (p.ok, p.ok_soft, "调试端口就绪")
                            } else if env.running {
                                (p.warn, p.warn_soft, "运行中")
                            } else if env.typora_found {
                                (p.ok, p.ok_soft, "已检测到")
                            } else {
                                (p.err, p.err_soft, "未找到")
                            };
                            badge(ui, tag, fg, bg);
                            ui.label(RichText::new(&env.detail).size(12.5).color(p.muted));
                        } else {
                            ui.label(RichText::new("正在检测本机 Typora 环境…").size(12.5).color(p.muted));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ghost(ui, &p, "刷新状态", !app.running) {
                                want_refresh_env = true;
                            }
                        });
                    });
                },
            );

            ui.add_space(10.0);

            // 卡片 2：输出格式与选项
            card(ui, &p, "输出与选项", "", |ui| {
                ui.horizontal(|ui| {
                    row_label(ui, &p, "输出格式");
                    ui.add_enabled_ui(!app.running, |ui| {
                        if chip(ui, &p, &mut app.cfg.pdf, "PDF") {
                            app.scan_preview = None;
                        }
                        if chip(ui, &p, &mut app.cfg.html, "HTML") {
                            if app.cfg.html {
                                app.cfg.html_plain = false;
                            }
                            app.scan_preview = None;
                        }
                        if ghost(
                            ui,
                            &p,
                            if app.show_extra_formats {
                                "收起更多格式 ▴"
                            } else {
                                "更多格式 ▾"
                            },
                            true,
                        ) {
                            app.show_extra_formats = !app.show_extra_formats;
                        }
                    });
                });

                if app.show_extra_formats {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(84.0);
                        ui.add_enabled_ui(!app.running, |ui| {
                            if chip(ui, &p, &mut app.cfg.html_plain, "HTML(无样式)") {
                                if app.cfg.html_plain {
                                    app.cfg.html = false;
                                }
                                app.scan_preview = None;
                            }
                            if chip(ui, &p, &mut app.cfg.image, "PNG图片") {
                                app.scan_preview = None;
                            }
                            if chip(ui, &p, &mut app.cfg.docx, "Word(DOCX)") {
                                app.scan_preview = None;
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.add_space(84.0);
                        ui.label(
                            RichText::new("注：Word(DOCX) 需要本机 Typora 已配置 Pandoc；HTML 与 HTML(无样式) 共享 .html 扩展名，互斥生效。")
                                .size(12.0)
                                .color(p.muted),
                        );
                    });
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    row_label(ui, &p, "导出选项");
                    ui.add_enabled_ui(!app.running, |ui| {
                        if check(ui, &p, &mut app.cfg.recursive, "含子文件夹") {
                            app.scan_preview = None;
                        }
                        if check(ui, &p, &mut app.cfg.skip, "跳过已存在且最新") {
                            app.scan_preview = None;
                        }
                        check(ui, &p, &mut app.cfg.strict, "图片全部加载才导出");
                    });
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(84.0);
                    ui.add_enabled_ui(!app.running, |ui| {
                        check(
                            ui,
                            &p,
                            &mut app.cfg.kill_ok,
                            "Typora 正在运行但未开调试端口时，允许自动关闭重启（请先保存文档）",
                        );
                    });
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_space(84.0);
                    ui.label(
                        RichText::new("有图片加载失败时整篇跳过并列出清单，程序不会改写原 Markdown 文档。")
                            .size(12.5)
                            .color(p.muted),
                    );
                });

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if primary(
                        ui,
                        &p,
                        if app.running { "导出中…" } else { "开始导出" },
                        !app.running,
                    ) {
                        want_start = true;
                    }
                    if ghost(
                        ui,
                        &p,
                        "预扫描预览",
                        !app.running && !app.cfg.folder.trim().is_empty(),
                    ) {
                        want_prescan = true;
                    }
                    if danger(ui, &p, "停止", app.running) {
                        want_stop = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(s) = &app.summary {
                            if !s.report.is_empty() && ghost(ui, &p, "打开报告", true) {
                                open_path(&s.report);
                            }
                        }
                    });
                });
            });

            // 预扫描结果卡片
            if let Some(plan) = &app.scan_preview {
                ui.add_space(10.0);
                card(
                    ui,
                    &p,
                    "预扫描预览（未启动 Typora）",
                    "",
                    |ui| {
                        ui.horizontal(|ui| {
                            badge(
                                ui,
                                &format!("共 {} 篇", plan.total),
                                p.soft,
                                p.hover,
                            );
                            badge(
                                ui,
                                &format!("待导出 {} 篇", plan.items.len()),
                                if plan.items.is_empty() { p.ok } else { p.accent_deep },
                                if plan.items.is_empty() { p.ok_soft } else { p.accent_soft },
                            );
                            badge(
                                ui,
                                &format!("已最新跳过 {} 篇", plan.skipped),
                                p.muted,
                                p.hover,
                            );
                            if plan.missing_entries > 0 {
                                badge(
                                    ui,
                                    &format!("缺失 {}", plan.missing_entries),
                                    p.warn,
                                    p.warn_soft,
                                );
                            }
                            if plan.stale_entries > 0 {
                                badge(
                                    ui,
                                    &format!("文档已更新 {}", plan.stale_entries),
                                    p.warn,
                                    p.warn_soft,
                                );
                            }
                            if plan.invalid_entries > 0 {
                                badge(
                                    ui,
                                    &format!("残缺 {}", plan.invalid_entries),
                                    p.err,
                                    p.err_soft,
                                );
                            }
                        });
                        if !plan.items.is_empty() {
                            ui.add_space(6.0);
                            let root = app.cfg.folder.clone();
                            for (md, fmts) in plan.items.iter().take(6) {
                                let tags: Vec<&str> = fmts.iter().map(|f| f.label()).collect();
                                ui.label(
                                    RichText::new(format!(
                                        "  • {}  [{}]",
                                        mid(&crate::util::rel_display(&root, md), 76),
                                        tags.join("+")
                                    ))
                                    .size(12.5)
                                    .color(p.muted),
                                );
                            }
                            if plan.items.len() > 6 {
                                ui.label(
                                    RichText::new(format!("  …以及其余 {} 篇文档", plan.items.len() - 6))
                                        .size(12.5)
                                        .color(p.muted),
                                );
                            }
                        }
                    },
                );
            }

            // 最近日志摘要
            if !app.logs.is_empty() {
                ui.add_space(10.0);
                card(ui, &p, "最近输出", "", |ui| {
                    let tail: Vec<_> = app.logs.iter().rev().take(6).collect();
                    for entry in tail.into_iter().rev() {
                        ui.label(
                            RichText::new(mid(&entry.text, 118))
                                .size(12.5)
                                .color(entry.color(&p)),
                        );
                    }
                });
            }
        });

    if want_refresh_env {
        app.refresh_env();
    }
    if want_prescan {
        app.run_prescan();
    }
    if want_start {
        app.start_export(ui.ctx(), None, false);
    }
    if want_stop {
        app.stop();
    }
}
