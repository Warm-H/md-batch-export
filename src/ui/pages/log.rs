//! 「运行日志」页面：分级着色、实时关键词过滤、仅看告警/错误、一键复制与打开目录。
use crate::ui::app::{App, LogLevel};
use crate::ui::widgets::*;
use crate::ui::win32::open_path;
use crate::util::work_dir;
use eframe::egui::{self, Align, Layout, RichText, Rounding, Stroke};

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let p = app.palette();

    ui.horizontal(|ui| {
        ui.label(RichText::new("运行日志").size(15.0).strong().color(p.text));
        ui.add_space(8.0);
        text_field(ui, &p, &mut app.log_filter, "关键词过滤…", 200.0);
        check(ui, &p, &mut app.log_only_issues, "仅看警告/错误");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ghost(ui, &p, "清空", !app.logs.is_empty()) {
                app.logs.clear();
            }
            if ghost(ui, &p, "复制全部", !app.logs.is_empty()) {
                let all: String = app
                    .logs
                    .iter()
                    .map(|e| e.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                ui.ctx().copy_text(all);
            }
            if ghost(ui, &p, "打开日志目录", true) {
                open_path(&work_dir().join("logs").to_string_lossy());
            }
        });
    });

    ui.add_space(8.0);
    let h = (ui.available_height() - 4.0).max(120.0);
    let filter_low = app.log_filter.trim().to_lowercase();

    egui::Frame::none()
        .fill(p.field)
        .stroke(Stroke::new(1.0_f32, p.line))
        .rounding(Rounding::same(8.0))
        .inner_margin(egui::Margin::same(10.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(h);
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if app.logs.is_empty() {
                        ui.label(RichText::new("运行日志会实时显示在这里").size(13.5).color(p.muted));
                        return;
                    }
                    let mut shown = 0usize;
                    for entry in &app.logs {
                        if app.log_only_issues
                            && !matches!(entry.level, LogLevel::Warn | LogLevel::Error)
                        {
                            continue;
                        }
                        if !filter_low.is_empty()
                            && !entry.text.to_lowercase().contains(&filter_low)
                        {
                            continue;
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(&entry.text)
                                    .monospace()
                                    .size(13.0)
                                    .color(entry.color(&p)),
                            )
                            .selectable(true),
                        );
                        shown += 1;
                    }
                    if shown == 0 {
                        ui.label(
                            RichText::new("当前筛选条件下没有匹配的日志行")
                                .size(13.0)
                                .color(p.muted),
                        );
                    }
                });
        });
}
