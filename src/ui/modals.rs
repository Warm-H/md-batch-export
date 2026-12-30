//! 弹窗：断点续跑确认、导出结果汇总（支持一键重试失败项）、整理/检查结果（支持一键重导过期文档）。
use crate::config::ExportFormat;
use crate::export;
use crate::organize;
use crate::ui::app::{App, Page, UpdateUiState};
use crate::ui::widgets::*;
use crate::ui::win32::open_path;
use crate::updater::{self, CURRENT_VERSION};
use crate::util::{clip, format_bytes, mid, rel_display};
use eframe::egui::{self, Align, Color32, Layout, RichText, Rounding, Stroke};
use std::sync::atomic::Ordering;

pub fn show(app: &mut App, ctx: &egui::Context) {
    let p = app.palette();
    let modal_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 6.0),
        blur: 18.0,
        spread: 0.0,
        color: if p.dark {
            Color32::from_rgba_unmultiplied(0, 0, 0, 90)
        } else {
            Color32::from_rgba_unmultiplied(28, 25, 23, 28)
        },
    };

    // 1. 断点续跑提示
    if let Some(info) = app.resume_prompt.clone() {
        let mut close = false;
        let mut go = false;
        egui::Window::new("发现上次未完成的任务")
            .id(egui::Id::new("resume_win"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .frame(
                egui::Frame::none()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0_f32, p.line))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(egui::Margin::same(18.0))
                    .shadow(modal_shadow),
            )
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.label(
                    RichText::new(format!(
                        "上次导出中途停止，还剩 {} 个文件未完成（共 {} 个）。",
                        info.remaining.len(),
                        info.total
                    ))
                    .size(14.5)
                    .color(p.text),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(mid(&info.folder, 64))
                        .size(12.5)
                        .color(p.muted),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if primary(ui, &p, "继续未完成的", true) {
                        go = true;
                    }
                    if ghost(ui, &p, "暂不继续（保留记录）", true) {
                        close = true;
                    }
                    if ghost(ui, &p, "清除记录", true) {
                        export::drop_resume();
                        close = true;
                    }
                });
            });
        if go {
            app.cfg.folder = info.folder.clone();
            app.cfg.output_dir = info.output_dir.clone();
            app.cfg.recursive = info.recursive;
            let fmts = info.formats();
            app.cfg.pdf = fmts.contains(&ExportFormat::Pdf);
            app.cfg.html = fmts.contains(&ExportFormat::Html);
            app.cfg.html_plain = fmts.contains(&ExportFormat::HtmlWithoutStyle);
            app.cfg.image = fmts.contains(&ExportFormat::Image);
            app.cfg.docx = fmts.contains(&ExportFormat::Docx);
            app.cfg.skip = true;
            app.cfg.product = organize::product_of(&info.folder);
            app.resume_prompt = None;
            // 仅在真正启动成功时覆写断点，启动校验不通过时不丢原记录
            let remaining = info.remaining.clone();
            app.start_export(ctx, Some(remaining), false);
        } else if close {
            app.resume_prompt = None;
        }
    }

    // 2. 导出结果弹窗
    if app.show_summary {
        if let Some(s) = app.summary.clone() {
            let mut want_close = false;
            let mut retry_list: Option<Vec<String>> = None;
            egui::Window::new("导出结果")
                .id(egui::Id::new("summary_win"))
                .collapsible(false)
                .resizable(false)
                .default_width(640.0)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::none()
                        .fill(p.card)
                        .stroke(Stroke::new(1.0_f32, p.line))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(egui::Margin::same(18.0))
                        .shadow(modal_shadow),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(600.0);
                    ui.label(RichText::new(s.headline()).size(14.5).color(p.text));
                    if !s.img_skip.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!(
                                "图片未全部加载，已跳过 {} 个（补好图片后重跑）：",
                                s.img_skip.len()
                            ))
                            .size(13.5)
                            .color(p.warn),
                        );
                        egui::ScrollArea::vertical()
                            .max_height(170.0)
                            .show(ui, |ui| {
                                for it in &s.img_skip {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}  ← {}",
                                            rel_display(&s.folder, &it.md),
                                            it.note
                                        ))
                                        .size(12.5)
                                        .color(p.soft),
                                    );
                                    for d in it.detail.iter().take(3) {
                                        ui.label(
                                            RichText::new(format!("    {}", clip(d, 92)))
                                                .size(12.0)
                                                .color(p.muted),
                                        );
                                    }
                                }
                            });
                    }
                    if !s.fail.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("失败 {} 个：", s.fail.len()))
                                .size(13.5)
                                .color(p.err),
                        );
                        egui::ScrollArea::vertical()
                            .max_height(120.0)
                            .show(ui, |ui| {
                                for (k, v) in &s.fail {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}  ← {}",
                                            rel_display(&s.folder, k),
                                            v
                                        ))
                                        .size(12.5)
                                        .color(p.muted),
                                    );
                                }
                            });
                    }
                    if s.cancelled {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!(
                                "已停止，剩余 {} 个，下次打开可续跑。",
                                s.remaining
                            ))
                            .size(12.5)
                            .color(p.warn),
                        );
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if !s.fail.is_empty()
                            && ghost(
                                ui,
                                &p,
                                &format!("仅重试失败项 ({})", s.fail.len()),
                                !app.running,
                            )
                        {
                            retry_list = Some(s.failed_mds());
                        }
                        if !s.report.is_empty() && ghost(ui, &p, "打开报告", true) {
                            open_path(&s.report);
                        }
                        if ghost(ui, &p, "打开日志", true) {
                            open_path(&s.log);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if primary(ui, &p, "关闭", true) {
                                want_close = true;
                            }
                        });
                    });
                });
            if let Some(files) = retry_list {
                app.show_summary = false;
                app.start_export(ctx, Some(files), true);
            } else if want_close {
                app.show_summary = false;
            }
        }
    }

    // 3. 整理 / 检查结果弹窗
    if app.show_org {
        if let Some(s) = app.org.clone() {
            let mut want_close = false;
            let mut reexport_stale: Option<Vec<String>> = None;
            egui::Window::new("任务结果")
                .id(egui::Id::new("org_win"))
                .collapsible(false)
                .resizable(false)
                .default_width(640.0)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::none()
                        .fill(p.card)
                        .stroke(Stroke::new(1.0_f32, p.line))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(egui::Margin::same(18.0))
                        .shadow(modal_shadow),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(600.0);
                    ui.label(RichText::new(s.headline()).size(14.5).color(p.text));
                    if !s.out.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("输出：{}", mid(&s.out, 72)))
                                .size(12.5)
                                .color(p.muted),
                        );
                    }
                    for n in &s.notes {
                        ui.add_space(4.0);
                        ui.label(RichText::new(n).size(12.5).color(p.soft));
                    }
                    if !s.items.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("明细（{} 条）：", s.items.len()))
                                .size(13.5)
                                .color(p.warn),
                        );
                        egui::ScrollArea::vertical()
                            .max_height(210.0)
                            .show(ui, |ui| {
                                for (a, b) in &s.items {
                                    ui.label(RichText::new(mid(a, 74)).size(12.5).color(p.soft));
                                    ui.label(
                                        RichText::new(format!("    {}", b))
                                            .size(12.0)
                                            .color(p.muted),
                                    );
                                }
                            });
                    }
                    if !s.fails.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("失败 {} 个：", s.fails.len()))
                                .size(13.5)
                                .color(p.err),
                        );
                        egui::ScrollArea::vertical()
                            .max_height(120.0)
                            .show(ui, |ui| {
                                for (k, v) in &s.fails {
                                    ui.label(
                                        RichText::new(format!("{}  ← {}", clip(k, 60), v))
                                            .size(12.5)
                                            .color(p.muted),
                                    );
                                }
                            });
                    }
                    if s.cancelled {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("已停止。再次点击同一按钮即可增量续做，未变化的文件会自动跳过。")
                                .size(12.5)
                                .color(p.warn),
                        );
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if !s.stale_mds.is_empty()
                            && ghost(
                                ui,
                                &p,
                                &format!("一键重导这 {} 篇", s.stale_mds.len()),
                                !app.running,
                            )
                        {
                            reexport_stale = Some(s.stale_mds.clone());
                        }
                        if !s.out.is_empty() && ghost(ui, &p, "打开输出目录", true) {
                            open_path(&s.out);
                        }
                        if !s.report.is_empty() && ghost(ui, &p, "打开清单", true) {
                            open_path(&s.report);
                        }
                        if ghost(ui, &p, "打开日志", true) {
                            open_path(&s.log);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if primary(ui, &p, "关闭", true) {
                                want_close = true;
                            }
                        });
                    });
                });
            if let Some(files) = reexport_stale {
                app.show_org = false;
                app.page = Page::Export;
                app.start_export(ctx, Some(files), true);
            } else if want_close {
                app.show_org = false;
            }
        }
    }

    // 4. GitHub 检查与安装更新弹窗
    if app.show_update {
        let mut want_close = false;
        let mut want_recheck = false;
        let mut want_download: Option<updater::ReleaseInfo> = None;
        let mut want_cancel_dl = false;
        let mut want_relaunch = false;

        egui::Window::new("检查更新（GitHub Releases）")
            .id(egui::Id::new("update_win"))
            .collapsible(false)
            .resizable(false)
            .default_width(540.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .frame(
                egui::Frame::none()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0_f32, p.line))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(egui::Margin::same(18.0))
                    .shadow(modal_shadow),
            )
            .show(ctx, |ui| {
                ui.set_min_width(500.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("当前版本：v{}", CURRENT_VERSION))
                            .size(14.0)
                            .strong()
                            .color(p.text),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if check(ui, &p, &mut app.cfg.auto_check_update, "启动时静默检查") {
                            app.cfg.save();
                        }
                    });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    row_label(ui, &p, "更新仓库");
                    let w = (ui.available_width() - 96.0).max(160.0);
                    text_field(ui, &p, &mut app.cfg.update_repo, "owner/repo", w);
                    if ghost(
                        ui,
                        &p,
                        "立即检查",
                        !matches!(
                            app.upd_state,
                            UpdateUiState::Checking
                                | UpdateUiState::Downloading { .. }
                                | UpdateUiState::Installing(_)
                        ),
                    ) {
                        app.cfg.save();
                        want_recheck = true;
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    row_label(ui, &p, "加速源");
                    let w = (ui.available_width() - 160.0).max(140.0);
                    text_field(
                        ui,
                        &p,
                        &mut app.cfg.update_mirror,
                        "auto（自动优选国内镜像） / direct / 自定义镜像前缀",
                        w,
                    );
                    if ghost(ui, &p, "自动优选", true) {
                        app.cfg.update_mirror = "auto".into();
                        app.cfg.save();
                    }
                    if ghost(ui, &p, "直连", true) {
                        app.cfg.update_mirror = "direct".into();
                        app.cfg.save();
                    }
                });
                ui.horizontal(|ui| {
                    ui.add_space(84.0);
                    ui.label(
                        RichText::new("auto 模式自动轮询 ghfast.top / gh-proxy.com / ghproxy.net / gh.llkk.cc 并做 SHA-256 校验，失败自动回退直连。")
                            .size(11.5)
                            .color(p.muted),
                    );
                });
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(10.0);

                match &app.upd_state {
                    UpdateUiState::Idle => {
                        ui.label(
                            RichText::new("点击「立即检查」通过加速源查询 GitHub 最新 Release。")
                                .size(13.5)
                                .color(p.muted),
                        );
                    }
                    UpdateUiState::Checking => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("正在通过加速源查询最新版本…")
                                    .size(13.5)
                                    .color(p.soft),
                            );
                        });
                    }
                    UpdateUiState::UpToDate {
                        latest,
                        html_url,
                        via,
                    } => {
                        ui.horizontal(|ui| {
                            badge(ui, "已是最新", p.ok, p.ok_soft);
                            ui.label(
                                RichText::new(format!(
                                    "GitHub 最新版本为 v{}（通道：{}），无需更新。",
                                    latest, via
                                ))
                                .size(13.5)
                                .color(p.soft),
                            );
                        });
                        if !html_url.is_empty() {
                            ui.add_space(8.0);
                            if ghost(ui, &p, "在浏览器查看 Release 页面", true) {
                                open_path(html_url);
                            }
                        }
                    }
                    UpdateUiState::Available(info) => {
                        ui.horizontal(|ui| {
                            badge(
                                ui,
                                &format!("新版本 v{}", info.version),
                                p.accent_deep,
                                p.accent_soft,
                            );
                            ui.label(RichText::new(&info.name).size(14.0).strong().color(p.text));
                            if !info.published_at.is_empty() {
                                ui.label(
                                    RichText::new(&info.published_at)
                                        .size(12.5)
                                        .color(p.muted),
                                );
                            }
                        });
                        if let Some(asset) = &info.asset_name {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "安装包：{}（{} · 检查通道：{}）",
                                    asset,
                                    format_bytes(info.asset_size),
                                    info.via
                                ))
                                .size(12.5)
                                .color(p.muted),
                            );
                        }
                        if !info.body.trim().is_empty() {
                            ui.add_space(8.0);
                            egui::Frame::none()
                                .fill(p.field)
                                .stroke(Stroke::new(1.0_f32, p.line))
                                .rounding(Rounding::same(6.0))
                                .inner_margin(egui::Margin::same(10.0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    egui::ScrollArea::vertical()
                                        .max_height(180.0)
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(info.body.trim())
                                                    .size(12.5)
                                                    .color(p.soft),
                                            );
                                        });
                                });
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if info.asset_url.is_some()
                                && primary(ui, &p, "立即加速下载并更新", !app.running)
                            {
                                want_download = Some(info.clone());
                            }
                            if !info.html_url.is_empty()
                                && ghost(ui, &p, "打开发布页手动下载", true)
                            {
                                open_path(&info.html_url);
                            }
                        });
                    }
                    UpdateUiState::Downloading {
                        info,
                        via,
                        got,
                        total,
                    } => {
                        ui.label(
                            RichText::new(format!(
                                "正在通过「{}」下载 v{}：{} / {}",
                                via,
                                info.version,
                                format_bytes(*got),
                                if *total > 0 {
                                    format_bytes(*total)
                                } else {
                                    "未知大小".to_string()
                                }
                            ))
                            .size(13.5)
                            .color(p.soft),
                        );
                        ui.add_space(6.0);
                        let frac = if *total > 0 {
                            (*got as f32 / *total as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let (tr, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 8.0),
                            egui::Sense::hover(),
                        );
                        ui.painter()
                            .rect_filled(tr, Rounding::same(4.0), p.line);
                        if frac > 0.0 {
                            let fr = egui::Rect::from_min_size(
                                tr.min,
                                egui::vec2(tr.width() * frac, tr.height()),
                            );
                            ui.painter()
                                .rect_filled(fr, Rounding::same(4.0), p.accent);
                        }
                        ui.add_space(10.0);
                        if danger(ui, &p, "取消下载", true) {
                            want_cancel_dl = true;
                        }
                    }
                    UpdateUiState::Installing(info) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new(format!("正在校验并替换 v{} 可执行文件…", info.version))
                                    .size(13.5)
                                    .color(p.soft),
                            );
                        });
                    }
                    UpdateUiState::Installed(msg) => {
                        ui.horizontal(|ui| {
                            badge(ui, "更新成功", p.ok, p.ok_soft);
                            ui.label(RichText::new(msg).size(13.5).color(p.text));
                        });
                        ui.add_space(10.0);
                        if primary(ui, &p, "立即重启生效", true) {
                            want_relaunch = true;
                        }
                    }
                    UpdateUiState::Error(err) => {
                        ui.horizontal(|ui| {
                            badge(ui, "检查失败", p.err, p.err_soft);
                            ui.label(RichText::new(err).size(13.0).color(p.err));
                        });
                        ui.add_space(8.0);
                        let repo_url = format!(
                            "https://github.com/{}/releases",
                            app.cfg.update_repo.trim().trim_matches('/')
                        );
                        if ghost(ui, &p, "在浏览器打开发布页", true) {
                            open_path(&repo_url);
                        }
                    }
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ghost(ui, &p, "关闭", true) {
                            want_close = true;
                        }
                    });
                });
            });

        if want_recheck {
            app.check_updates(false);
        }
        if let Some(info) = want_download {
            app.start_update_download(info);
        }
        if want_cancel_dl {
            app.upd_cancel.store(true, Ordering::SeqCst);
        }
        if want_relaunch {
            if updater::relaunch_self().is_ok() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if want_close {
            app.show_update = false;
        }
    }
}
