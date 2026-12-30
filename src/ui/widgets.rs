//! 可复用 UI 组件（卡片、输入框、自绘复选框、按钮、导航项、徽章、无边框窗口按钮）。
use crate::ui::theme::Palette;
use eframe::egui::{self, Align, Color32, FontId, Layout, RichText, Rounding, Stroke};

#[derive(Clone, Copy)]
pub enum Icon {
    Export,
    Organize,
    Check,
    Log,
}

pub fn draw_icon(painter: &egui::Painter, r: egui::Rect, kind: Icon, c: Color32) {
    let s = Stroke::new(1.4_f32, c);
    let cx = r.center().x;
    match kind {
        Icon::Export => {
            painter.line_segment(
                [egui::pos2(cx, r.top() + 1.0), egui::pos2(cx, r.bottom() - 7.0)],
                s,
            );
            painter.line_segment(
                [
                    egui::pos2(cx - 3.0, r.bottom() - 10.0),
                    egui::pos2(cx, r.bottom() - 7.0),
                ],
                s,
            );
            painter.line_segment(
                [
                    egui::pos2(cx + 3.0, r.bottom() - 10.0),
                    egui::pos2(cx, r.bottom() - 7.0),
                ],
                s,
            );
            painter.line_segment(
                [
                    egui::pos2(r.left() + 1.0, r.bottom() - 1.5),
                    egui::pos2(r.right() - 1.0, r.bottom() - 1.5),
                ],
                s,
            );
        }
        Icon::Organize => {
            painter.rect_stroke(
                egui::Rect::from_min_size(
                    egui::pos2(r.left() + 1.0, r.top() + 1.5),
                    egui::vec2(r.width() - 2.0, 5.5),
                ),
                1.5,
                s,
            );
            painter.rect_stroke(
                egui::Rect::from_min_size(
                    egui::pos2(r.left() + 1.0, r.top() + 9.5),
                    egui::vec2(r.width() - 2.0, 5.5),
                ),
                1.5,
                s,
            );
        }
        Icon::Check => {
            painter.circle_stroke(r.center(), 6.5, s);
            painter.add(egui::Shape::line(
                vec![
                    egui::pos2(r.center().x - 3.0, r.center().y),
                    egui::pos2(r.center().x - 0.8, r.center().y + 2.4),
                    egui::pos2(r.center().x + 3.4, r.center().y - 2.6),
                ],
                s,
            ));
        }
        Icon::Log => {
            for i in 0..3 {
                let y = r.top() + 3.5 + i as f32 * 4.5;
                painter.line_segment(
                    [egui::pos2(r.left() + 1.0, y), egui::pos2(r.right() - 1.0, y)],
                    s,
                );
            }
        }
    }
}

pub fn card<R>(
    ui: &mut egui::Ui,
    p: &Palette,
    title: &str,
    sub: &str,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    egui::Frame::none()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.line))
        .rounding(Rounding::same(10.0))
        .inner_margin(egui::Margin::same(16.0))
        .shadow(egui::epaint::Shadow {
            offset: egui::vec2(0.0, 1.0),
            blur: 2.0,
            spread: 0.0,
            color: if p.dark {
                Color32::from_rgba_unmultiplied(0, 0, 0, 45)
            } else {
                Color32::from_rgba_unmultiplied(28, 25, 23, 10)
            },
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(RichText::new(title).size(15.0).strong().color(p.text));
                if !sub.is_empty() {
                    ui.add_space(2.0);
                    ui.label(RichText::new(sub).size(12.5).color(p.muted));
                }
                ui.add_space(10.0);
            }
            add(ui)
        })
        .inner
}

pub fn row_label(ui: &mut egui::Ui, p: &Palette, t: &str) {
    ui.add_sized(
        [76.0, 30.0],
        egui::Label::new(RichText::new(t).size(13.5).color(p.muted)),
    );
}

pub fn text_field(ui: &mut egui::Ui, p: &Palette, val: &mut String, hint: &str, w: f32) {
    egui::Frame::none()
        .fill(p.field)
        .stroke(Stroke::new(1.0_f32, p.line))
        .rounding(Rounding::same(6.0))
        .inner_margin(egui::Margin::symmetric(8.0, 5.0))
        .show(ui, |ui| {
            ui.add_sized(
                [(w - 18.0).max(80.0), 20.0],
                egui::TextEdit::singleline(val)
                    .frame(false)
                    .hint_text(RichText::new(hint).size(13.5).color(p.muted))
                    .font(FontId::proportional(14.0)),
            );
        });
}

pub fn check(ui: &mut egui::Ui, p: &Palette, v: &mut bool, label: &str) -> bool {
    let h = 20.0;
    let color = if *v { p.soft } else { p.muted };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(13.5), color);
    let w = 18.0 + 7.0 + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
    let box_r = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - 8.0),
        egui::vec2(16.0, 16.0),
    );
    if *v {
        ui.painter().rect_filled(box_r, Rounding::same(4.0), p.accent);
        let c = box_r.center();
        let stroke = Stroke::new(1.8_f32, Color32::WHITE);
        ui.painter().line_segment(
            [egui::pos2(c.x - 3.6, c.y + 0.2), egui::pos2(c.x - 0.8, c.y + 3.0)],
            stroke,
        );
        ui.painter().line_segment(
            [egui::pos2(c.x - 0.8, c.y + 3.0), egui::pos2(c.x + 4.0, c.y - 3.2)],
            stroke,
        );
    } else {
        ui.painter().rect(
            box_r,
            Rounding::same(4.0),
            p.card,
            Stroke::new(1.0_f32, if resp.hovered() { p.accent } else { p.line2 }),
        );
    }
    ui.painter().galley(
        egui::pos2(box_r.right() + 7.0, rect.center().y - galley.size().y * 0.5),
        galley,
        color,
    );
    let on = resp.clicked() && ui.is_enabled();
    if on {
        *v = !*v;
    }
    on
}

pub fn ghost(ui: &mut egui::Ui, p: &Palette, text: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new(text)
                .size(13.5)
                .color(if enabled { p.soft } else { p.muted }),
        )
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.line))
        .rounding(Rounding::same(6.0))
        .min_size(egui::vec2(0.0, 30.0)),
    )
    .clicked()
}

pub fn primary(ui: &mut egui::Ui, p: &Palette, text: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new(text)
                .size(14.5)
                .color(if enabled { Color32::WHITE } else { p.muted }),
        )
        .fill(if enabled { p.accent } else { p.hover })
        .stroke(Stroke::NONE)
        .rounding(Rounding::same(6.0))
        .min_size(egui::vec2(104.0, 34.0)),
    )
    .clicked()
}

pub fn danger(ui: &mut egui::Ui, p: &Palette, text: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new(text)
                .size(13.5)
                .color(if enabled { p.err } else { p.muted }),
        )
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, if enabled { p.err } else { p.line }))
        .rounding(Rounding::same(6.0))
        .min_size(egui::vec2(72.0, 34.0)),
    )
    .clicked()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WinBtn {
    Min,
    Max,
    Close,
}

pub fn win_btn(ui: &mut egui::Ui, p: &Palette, kind: WinBtn, ctx: &egui::Context) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(38.0, 32.0), egui::Sense::click());
    let hot = resp.hovered();
    if hot {
        let bg = if kind == WinBtn::Close {
            Color32::from_rgb(196, 43, 28)
        } else {
            p.hover
        };
        ui.painter().rect_filled(rect, Rounding::same(6.0), bg);
    }
    let c = if hot && kind == WinBtn::Close {
        Color32::WHITE
    } else {
        p.soft
    };
    let s = Stroke::new(1.3_f32, c);
    let ctr = rect.center();
    match kind {
        WinBtn::Min => {
            ui.painter().line_segment(
                [egui::pos2(ctr.x - 5.5, ctr.y), egui::pos2(ctr.x + 5.5, ctr.y)],
                s,
            );
        }
        WinBtn::Max => {
            ui.painter().rect_stroke(
                egui::Rect::from_center_size(ctr, egui::vec2(10.5, 9.5)),
                1.0,
                s,
            );
        }
        WinBtn::Close => {
            ui.painter().line_segment(
                [
                    egui::pos2(ctr.x - 4.8, ctr.y - 4.8),
                    egui::pos2(ctr.x + 4.8, ctr.y + 4.8),
                ],
                s,
            );
            ui.painter().line_segment(
                [
                    egui::pos2(ctr.x + 4.8, ctr.y - 4.8),
                    egui::pos2(ctr.x - 4.8, ctr.y + 4.8),
                ],
                s,
            );
        }
    }
    if resp.clicked() {
        match kind {
            WinBtn::Min => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
            WinBtn::Max => {
                let maxed = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
            }
            WinBtn::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
        return true;
    }
    false
}

pub fn chip(ui: &mut egui::Ui, p: &Palette, on: &mut bool, text: &str) -> bool {
    let (fill, fg, t) = if *on {
        (p.accent_soft, p.accent_deep, format!("●  {}", text))
    } else {
        (p.field, p.muted, format!("    {}", text))
    };
    let b = egui::Button::new(RichText::new(t).size(13.5).color(fg))
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, if *on { p.accent } else { p.line }))
        .rounding(Rounding::same(14.0))
        .min_size(egui::vec2(88.0, 28.0));
    if ui.add(b).clicked() {
        *on = !*on;
        return true;
    }
    false
}

pub fn nav_item(ui: &mut egui::Ui, p: &Palette, label: &str, icon: Icon, selected: bool) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 34.0), egui::Sense::click());
    if selected {
        ui.painter()
            .rect_filled(rect, Rounding::same(6.0), p.accent_soft);
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() - 6.0, rect.top() + 8.0),
            egui::vec2(3.0, 18.0),
        );
        ui.painter().rect_filled(bar, Rounding::same(2.0), p.accent);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, Rounding::same(6.0), p.hover);
    }
    let ir = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 8.0, rect.top() + 9.0),
        egui::vec2(16.0, 16.0),
    );
    draw_icon(
        ui.painter(),
        ir,
        icon,
        if selected { p.accent } else { p.muted },
    );
    ui.painter().text(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.5),
        if selected { p.accent_deep } else { p.soft },
    );
    resp.clicked()
}

pub fn nav_group(ui: &mut egui::Ui, p: &Palette, text: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(text).size(12.5).color(p.muted));
    ui.add_space(2.0);
}

pub fn link_row(ui: &mut egui::Ui, p: &Palette, text: &str) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 25.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, Rounding::same(5.0), p.hover);
    }
    ui.painter().text(
        egui::pos2(rect.left() + 6.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        FontId::proportional(13.5),
        p.muted,
    );
    resp.clicked()
}

pub fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(12.5), fg);
    let pad = egui::vec2(8.0, 2.0);
    let (rect, _) = ui.allocate_exact_size(galley.size() + pad * 2.0, egui::Sense::hover());
    ui.painter().rect_filled(rect, Rounding::same(9.0), bg);
    ui.painter().galley(
        egui::pos2(rect.left() + pad.x, rect.top() + pad.y),
        galley,
        fg,
    );
}

pub fn kv(ui: &mut egui::Ui, p: &Palette, k: &str, v: &str, c: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(k).size(13.0).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(v).size(13.5).color(c));
        });
    });
}
