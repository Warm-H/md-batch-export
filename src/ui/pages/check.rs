//! 「检查」页面：日期一致性检测 + HTML 图片路径检查与修复。
use crate::organize;
use crate::ui::app::App;
use crate::ui::widgets::*;
use eframe::egui::{self, RichText};

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let p = app.palette();
    let mut run_mode: Option<organize::Mode> = None;
    let mut want_stop = false;
    let mut reexport_stale: Option<Vec<String>> = None;

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            card(
                ui,
                &p,
                "Markdown 断图离线预检",
                "不启动 Typora，秒级扫描全部 .md 的本地图片引用（自动跳过代码块）",
                |ui| {
                    ui.label(
                        RichText::new("在正式批量导出前提前发现缺失图片，避免开启严格模式后中途整篇跳过。")
                            .size(13.0)
                            .color(p.muted),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary(
                            ui,
                            &p,
                            "开始断图预检",
                            !app.running && !app.cfg.folder.trim().is_empty(),
                        ) {
                            run_mode = Some(organize::Mode::CheckMdImg);
                        }
                        if danger(ui, &p, "停止", app.running) {
                            want_stop = true;
                        }
                    });
                },
            );

            ui.add_space(10.0);

            card(
                ui,
                &p,
                "日期检测",
                "产物比文档旧，说明文档改过但未重新导出（1 秒容差，精确到秒）",
                |ui| {
                    ui.label(
                        RichText::new("逐篇比对 .md 与对应 .pdf / .html 的修改时间，列出需重导清单，支持一键重导。")
                            .size(13.0)
                            .color(p.muted),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary(
                            ui,
                            &p,
                            "开始检测",
                            !app.running && !app.cfg.folder.trim().is_empty(),
                        ) {
                            run_mode = Some(organize::Mode::Dates);
                        }
                        if let Some(s) = &app.org {
                            if !s.stale_mds.is_empty()
                                && ghost(
                                    ui,
                                    &p,
                                    &format!("一键重导这 {} 篇过期文档", s.stale_mds.len()),
                                    !app.running,
                                )
                            {
                                reexport_stale = Some(s.stale_mds.clone());
                            }
                        }
                    });
                },
            );

            ui.add_space(10.0);

            card(
                ui,
                &p,
                "图片路径检查",
                "防止上传官网后裂图：把 file:// 与盘符绝对路径改成同目录相对路径",
                |ui| {
                    ui.label(
                        RichText::new("扫描 HTML 里的 img/srcset/CSS url 图片引用（自动跳过非图片链接），图片不在旁边就复制到 HTML 同目录并安全编码文件名；重名文件按真实字节内容校验防覆盖。")
                            .size(13.0)
                            .color(p.muted),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!app.running, |ui| {
                            check(ui, &p, &mut app.dry_img, "只检测不改（安全预演）");
                        });
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary(
                            ui,
                            &p,
                            if app.dry_img { "只检测" } else { "检查并修复" },
                            !app.running && !app.cfg.folder.trim().is_empty(),
                        ) {
                            run_mode = Some(organize::Mode::FixImg);
                        }
                        if danger(ui, &p, "停止", app.running) {
                            want_stop = true;
                        }
                    });
                },
            );

            if let Some(s) = &app.org {
                if !s.notes.is_empty() {
                    ui.add_space(10.0);
                    card(ui, &p, "", "", |ui| {
                        for n in &s.notes {
                            ui.label(RichText::new(n).size(13.0).color(p.soft));
                        }
                    });
                }
            }
        });

    if let Some(m) = run_mode {
        app.start_org(ui.ctx(), m);
    }
    if let Some(files) = reexport_stale {
        app.page = crate::ui::app::Page::Export;
        app.start_export(ui.ctx(), Some(files), true);
    }
    if want_stop {
        app.stop();
    }
}
