//! 配色主题（暖白浅色 & 石墨深色）与中文字体初始化。
use eframe::egui::{self, Color32, FontId, Rounding, Stroke};

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color32,
    pub nav: Color32,
    pub card: Color32,
    pub field: Color32,
    pub line: Color32,
    pub line2: Color32,
    pub text: Color32,
    pub soft: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_deep: Color32,
    pub accent_soft: Color32,
    pub hover: Color32,
    pub ok: Color32,
    pub ok_soft: Color32,
    pub warn: Color32,
    pub warn_soft: Color32,
    pub err: Color32,
    pub err_soft: Color32,
}

impl Palette {
    pub const LIGHT: Palette = Palette {
        dark: false,
        bg: Color32::from_rgb(255, 255, 255),
        nav: Color32::from_rgb(250, 250, 249),
        card: Color32::from_rgb(255, 255, 255),
        field: Color32::from_rgb(250, 250, 249),
        line: Color32::from_rgb(231, 229, 228),
        line2: Color32::from_rgb(214, 211, 209),
        text: Color32::from_rgb(28, 25, 23),
        soft: Color32::from_rgb(87, 83, 78),
        muted: Color32::from_rgb(120, 113, 108),
        accent: Color32::from_rgb(234, 88, 12),
        accent_deep: Color32::from_rgb(194, 65, 12),
        accent_soft: Color32::from_rgb(255, 247, 237),
        hover: Color32::from_rgb(245, 245, 244),
        ok: Color32::from_rgb(21, 128, 61),
        ok_soft: Color32::from_rgb(240, 253, 244),
        warn: Color32::from_rgb(180, 83, 9),
        warn_soft: Color32::from_rgb(255, 251, 235),
        err: Color32::from_rgb(185, 28, 28),
        err_soft: Color32::from_rgb(254, 242, 242),
    };

    pub const DARK: Palette = Palette {
        dark: true,
        bg: Color32::from_rgb(24, 24, 27),
        nav: Color32::from_rgb(28, 28, 32),
        card: Color32::from_rgb(33, 33, 38),
        field: Color32::from_rgb(24, 24, 27),
        line: Color32::from_rgb(52, 52, 60),
        line2: Color32::from_rgb(72, 72, 82),
        text: Color32::from_rgb(244, 244, 245),
        soft: Color32::from_rgb(212, 212, 216),
        muted: Color32::from_rgb(161, 161, 170),
        accent: Color32::from_rgb(249, 115, 22),
        accent_deep: Color32::from_rgb(253, 186, 116),
        accent_soft: Color32::from_rgb(67, 28, 12),
        hover: Color32::from_rgb(45, 45, 52),
        ok: Color32::from_rgb(74, 222, 128),
        ok_soft: Color32::from_rgb(20, 50, 34),
        warn: Color32::from_rgb(251, 191, 36),
        warn_soft: Color32::from_rgb(58, 40, 14),
        err: Color32::from_rgb(248, 113, 113),
        err_soft: Color32::from_rgb(64, 24, 24),
    };

    pub fn of(dark: bool) -> Self {
        if dark {
            Self::DARK
        } else {
            Self::LIGHT
        }
    }
}

pub fn install_fonts(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    for (path, idx) in [
        (r"C:\Windows\Fonts\msyh.ttc", 0u32),
        (r"C:\Windows\Fonts\msyhbd.ttc", 0u32),
        (r"C:\Windows\Fonts\Deng.ttf", 0u32),
        (r"C:\Windows\Fonts\simhei.ttf", 0u32),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fd = egui::FontData::from_owned(bytes);
            fd.index = idx;
            defs.font_data.insert("cjk".to_string(), fd);
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                defs.families
                    .entry(fam)
                    .or_default()
                    .insert(0, "cjk".to_string());
            }
            break;
        }
    }
    ctx.set_fonts(defs);
}

pub fn apply_style(ctx: &egui::Context, p: &Palette) {
    let mut st = (*ctx.style()).clone();
    st.visuals = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    st.visuals.override_text_color = Some(p.text);
    st.visuals.panel_fill = p.bg;
    st.visuals.window_fill = p.card;
    st.visuals.extreme_bg_color = p.field;
    st.visuals.window_stroke = Stroke::new(1.0_f32, p.line);
    st.visuals.widgets.noninteractive.bg_fill = p.card;
    st.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.line);
    st.visuals.widgets.inactive.bg_fill = p.card;
    st.visuals.widgets.inactive.weak_bg_fill = p.card;
    st.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.line2);
    st.visuals.widgets.hovered.bg_fill = p.hover;
    st.visuals.widgets.hovered.weak_bg_fill = p.hover;
    st.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.line2);
    st.visuals.widgets.active.bg_fill = p.hover;
    st.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    for w in [
        &mut st.visuals.widgets.noninteractive,
        &mut st.visuals.widgets.inactive,
        &mut st.visuals.widgets.hovered,
        &mut st.visuals.widgets.active,
        &mut st.visuals.widgets.open,
    ] {
        w.rounding = Rounding::same(6.0);
    }
    st.visuals.selection.bg_fill = p.accent;
    st.visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    st.spacing.item_spacing = egui::vec2(8.0, 6.0);
    st.spacing.button_padding = egui::vec2(10.0, 5.0);
    st.spacing.interact_size = egui::vec2(0.0, 30.0);
    st.text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(14.5));
    st.text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(14.5));
    st.text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(12.5));
    st.text_styles
        .insert(egui::TextStyle::Heading, FontId::proportional(17.0));
    st.text_styles
        .insert(egui::TextStyle::Monospace, FontId::monospace(13.5));
    ctx.set_style(st);
}
