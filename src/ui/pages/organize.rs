//! 「整理」页面：纯 PDF 版（上传网盘）与纯 HTML 版（上传官网）。
use crate::organize;
use crate::ui::app::App;
use crate::ui::widgets::*;
use eframe::egui::{self, RichText};

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let p = app.palette();
    let mut run_mode: Option<organize::Mode> = None;
    let mut want_stop = false;

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            card(
                ui,
                &p,
                "产品名",
                "决定输出目录的名称前缀，默认使用素材目录文件夹名",
                |ui| {
                    ui.horizontal(|ui| {
                        row_label(ui, &p, "产品名");
                        let w = (ui.available_width() - 120.0).max(160.0);
                        let mut prod_input = app.cfg.product.clone();
                        text_field(
                            ui,
                            &p,
                            &mut prod_input,
                            &organize::product_of(&app.cfg.folder),
                            w,
                        );
                        app.cfg.product = prod_input;
                        if ghost(ui, &p, "用文件夹名", !app.running) {
                            app.cfg.product = organize::product_of(&app.cfg.folder);
                        }
                    });
                },
            );

            ui.add_space(10.0);
            let prod = app.product();

            card(ui, &p, "纯 PDF 版", "传网盘：按原目录结构收拢所有 PDF", |ui| {
                ui.label(
                    RichText::new(format!("输出到  {}", organize::Mode::Pdf.out_dir_name(&prod)))
                        .size(13.0)
                        .color(p.muted),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!app.running, |ui| {
                        check(
                            ui,
                            &p,
                            &mut app.cfg.link,
                            "同盘优先使用硬链接（不额外占用磁盘空间）",
                        );
                        check(
                            ui,
                            &p,
                            &mut app.cfg.clean_stale,
                            "清理目标目录中源目录已删除的陈旧文件",
                        );
                    });
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if primary(
                        ui,
                        &p,
                        "生成纯 PDF 版",
                        !app.running && !app.cfg.folder.trim().is_empty(),
                    ) {
                        run_mode = Some(organize::Mode::Pdf);
                    }
                    if danger(ui, &p, "停止", app.running) {
                        want_stop = true;
                    }
                });
            });

            ui.add_space(10.0);

            card(
                ui,
                &p,
                "纯 HTML 版",
                "传官网：只保留 HTML 与图片等网页资源，自动剔除 .md / .pdf / 视频",
                |ui| {
                    ui.label(
                        RichText::new(format!(
                            "输出到  {}",
                            organize::Mode::Html.out_dir_name(&prod)
                        ))
                        .size(13.0)
                        .color(p.muted),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!app.running, |ui| {
                            check(
                                ui,
                                &p,
                                &mut app.cfg.drop_nonweb,
                                "额外排除压缩包/数据库/办公文档等非网页文件",
                            );
                        });
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!app.running, |ui| {
                            check(
                                ui,
                                &p,
                                &mut app.cfg.prune_no_html_dirs,
                                "删除无 HTML 的文件夹（含子文件夹均无 HTML 时删除，保留被引用的资源目录）",
                            );
                        });
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!app.running, |ui| {
                            check(
                                ui,
                                &p,
                                &mut app.cfg.convert_webp,
                                "图片转 WebP 压缩（仅作用于输出目录，自动改写 HTML 引用，跳过 GIF/SVG）",
                            );
                        });
                    });
                    if app.cfg.convert_webp {
                        ui.horizontal(|ui| {
                            ui.add_space(24.0);
                            ui.label(
                                RichText::new("压缩质量")
                                    .size(12.5)
                                    .color(p.muted),
                            );
                            ui.add_enabled(
                                !app.running,
                                egui::Slider::new(&mut app.cfg.webp_quality, 50..=95)
                                    .clamping(egui::SliderClamping::Always),
                            );
                            ui.label(
                                RichText::new("（推荐 80~85，兼顾清晰度与体积）")
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        });
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!app.running, |ui| {
                            check(
                                ui,
                                &p,
                                &mut app.cfg.link,
                                "同盘优先使用硬链接",
                            );
                            check(
                                ui,
                                &p,
                                &mut app.cfg.clean_stale,
                                "清理目标目录中陈旧文件（镜像同步）",
                            );
                        });
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary(
                            ui,
                            &p,
                            "生成纯 HTML 版",
                            !app.running && !app.cfg.folder.trim().is_empty(),
                        ) {
                            run_mode = Some(organize::Mode::Html);
                        }
                        if danger(ui, &p, "停止", app.running) {
                            want_stop = true;
                        }
                    });
                },
            );

            ui.add_space(10.0);
            ui.label(
                RichText::new("两种整理均为增量模式：再次执行只同步新增或修改过的文件，未变化的直接跳过。")
                    .size(12.5)
                    .color(p.muted),
            );
        });

    if let Some(m) = run_mode {
        app.start_org(ui.ctx(), m);
    }
    if want_stop {
        app.stop();
    }
}
