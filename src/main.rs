#![windows_subsystem = "windows"]

mod batch;
mod cdp;
mod checks;
mod engine;
mod organize;
mod util;

use eframe::egui;
use egui::{Align, Color32, FontId, Layout, RichText, Stroke};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// 窗口标题/弹窗标题：名字不带 Typora 打头，同时明确"非官方"，避免被当成官方出品
const APP_TITLE: &str = "Markdown 批量导出（Typora 版 · 非官方）";


// ---------------- 窗口圆角 ----------------
#[repr(C)]
struct WRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(hwnd: isize, attr: u32, pv: *const u8, cb: u32) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> isize;
    fn DeleteObject(o: isize) -> i32;
}

extern "system" {
    fn SetWindowRgn(hwnd: isize, hrgn: isize, redraw: i32) -> i32;
    fn GetWindowRect(hwnd: isize, r: *mut WRect) -> i32;
}

/// Win11 原生圆角；返回 true 表示系统支持
fn dwm_round(hwnd: isize) -> bool {
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: i32 = 2;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &DWMWCP_ROUND as *const i32 as *const u8,
            4,
        ) == 0
    }
}

/// Win10 退路：把窗口区域裁成圆角矩形
fn region_round(hwnd: isize, maximized: bool) {
    unsafe {
        if maximized {
            SetWindowRgn(hwnd, 0, 1);
            return;
        }
        let mut r = WRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(hwnd, &mut r) == 0 {
            return;
        }
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w <= 4 || h <= 4 {
            return;
        }
        let d = 26; // 直径 ≈ 2 × 13px 半径
        let hrgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
        if hrgn != 0 {
            if SetWindowRgn(hwnd, hrgn, 1) == 0 {
                DeleteObject(hrgn);
            }
        }
    }
}

fn hwnd_of(frame: &eframe::Frame) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
        _ => None,
    }
}

// ---------------- 配色（Arke 风：暖白底 + 橙强调） ----------------
const BG: Color32 = Color32::from_rgb(255, 255, 255);
const NAV: Color32 = Color32::from_rgb(250, 250, 249);
const CARD: Color32 = Color32::from_rgb(255, 255, 255);
const FIELD: Color32 = Color32::from_rgb(250, 250, 249);
const LINE: Color32 = Color32::from_rgb(231, 229, 228);
const LINE2: Color32 = Color32::from_rgb(214, 211, 209);
const TEXT: Color32 = Color32::from_rgb(28, 25, 23);
const SOFT: Color32 = Color32::from_rgb(87, 83, 78);
const MUTED: Color32 = Color32::from_rgb(120, 113, 108);
const ACCENT: Color32 = Color32::from_rgb(234, 88, 12);
const ACCENT_DEEP: Color32 = Color32::from_rgb(194, 65, 12);
const ACCENT_SOFT: Color32 = Color32::from_rgb(255, 247, 237);
const HOVER: Color32 = Color32::from_rgb(245, 245, 244);
const OKC: Color32 = Color32::from_rgb(21, 128, 61);
const WARNC: Color32 = Color32::from_rgb(180, 83, 9);
const ERRC: Color32 = Color32::from_rgb(185, 28, 28);

fn install_fonts(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    // 优先微软雅黑（.ttc 里第 0 个字面就是 Microsoft YaHei），
    // 比黑体精致得多；找不到再退等线 / 黑体。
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

fn install_style(ctx: &egui::Context) {
    let mut st = (*ctx.style()).clone();
    st.visuals = egui::Visuals::light();
    st.visuals.override_text_color = Some(TEXT);
    st.visuals.panel_fill = BG;
    st.visuals.window_fill = CARD;
    st.visuals.extreme_bg_color = FIELD;
    st.visuals.window_stroke = Stroke::new(1.0_f32, LINE);
    st.visuals.widgets.noninteractive.bg_fill = CARD;
    st.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    st.visuals.widgets.inactive.bg_fill = CARD;
    st.visuals.widgets.inactive.weak_bg_fill = CARD;
    st.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE2);
    st.visuals.widgets.hovered.bg_fill = HOVER;
    st.visuals.widgets.hovered.weak_bg_fill = HOVER;
    st.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, LINE2);
    st.visuals.widgets.active.bg_fill = Color32::from_rgb(238, 236, 234);
    st.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    for w in [
        &mut st.visuals.widgets.noninteractive,
        &mut st.visuals.widgets.inactive,
        &mut st.visuals.widgets.hovered,
        &mut st.visuals.widgets.active,
        &mut st.visuals.widgets.open,
    ] {
        w.rounding = egui::Rounding::same(6.0);
    }
    // 勾选框用强调色填充 + 白色对勾，比默认的浅灰清楚得多
    st.visuals.selection.bg_fill = ACCENT;
    st.visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    st.spacing.item_spacing = egui::vec2(8.0, 6.0);
    st.spacing.button_padding = egui::vec2(10.0, 5.0);
    st.spacing.interact_size = egui::vec2(0.0, 30.0);
    st.text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(15.0));
    st.text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(15.0));
    st.text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(13.0));
    st.text_styles
        .insert(egui::TextStyle::Heading, FontId::proportional(17.0));
    st.text_styles
        .insert(egui::TextStyle::Monospace, FontId::monospace(14.0));
    ctx.set_style(st);
}

// ---------------- 页面 ----------------
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Export,
    Organize,
    Check,
    Log,
}

impl Page {
    fn title(&self) -> &'static str {
        match self {
            Page::Export => "导出",
            Page::Organize => "整理",
            Page::Check => "检查",
            Page::Log => "运行日志",
        }
    }
}

// ---------------- 侧边栏图标 ----------------
#[derive(Clone, Copy)]
enum Icon {
    Export,
    Organize,
    Check,
    Log,
}

fn draw_icon(p: &egui::Painter, r: egui::Rect, kind: Icon, c: Color32) {
    let s = Stroke::new(1.4_f32, c);
    let cx = r.center().x;
    match kind {
        Icon::Export => {
            p.line_segment(
                [egui::pos2(cx, r.top() + 1.0), egui::pos2(cx, r.bottom() - 7.0)],
                s,
            );
            p.line_segment(
                [
                    egui::pos2(cx - 3.0, r.bottom() - 10.0),
                    egui::pos2(cx, r.bottom() - 7.0),
                ],
                s,
            );
            p.line_segment(
                [
                    egui::pos2(cx + 3.0, r.bottom() - 10.0),
                    egui::pos2(cx, r.bottom() - 7.0),
                ],
                s,
            );
            p.line_segment(
                [
                    egui::pos2(r.left() + 1.0, r.bottom() - 1.5),
                    egui::pos2(r.right() - 1.0, r.bottom() - 1.5),
                ],
                s,
            );
        }
        Icon::Organize => {
            p.rect_stroke(
                egui::Rect::from_min_size(egui::pos2(r.left() + 1.0, r.top() + 1.5), egui::vec2(r.width() - 2.0, 5.5)),
                1.5,
                s,
            );
            p.rect_stroke(
                egui::Rect::from_min_size(egui::pos2(r.left() + 1.0, r.top() + 9.5), egui::vec2(r.width() - 2.0, 5.5)),
                1.5,
                s,
            );
        }
        Icon::Check => {
            p.circle_stroke(r.center(), 6.5, s);
            p.add(egui::Shape::line(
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
                p.line_segment(
                    [egui::pos2(r.left() + 1.0, y), egui::pos2(r.right() - 1.0, y)],
                    s,
                );
            }
        }
    }
}

// ---------------- 配置 ----------------
struct Cfg {
    folder: String,
    typora: String,
    pdf: bool,
    html: bool,
    recursive: bool,
    skip: bool,
    strict: bool,
    product: String,
    drop_nonweb: bool,
    link: bool,
    /// Typora 在跑（且没开调试端口）时，允许直接关掉它再启动。
    /// 默认关：免得把用户正在编辑、没保存的文档一起关掉。
    kill_ok: bool,
}

fn cfg_path() -> std::path::PathBuf {
    util::work_dir().join("cfg.json")
}

fn load_cfg() -> Cfg {
    let fallback_ty = engine::find_typora();
    let d = Cfg {
        folder: String::new(),
        typora: fallback_ty.clone(),
        pdf: true,
        html: true,
        recursive: true,
        skip: true,
        strict: true,
        product: String::new(),
        drop_nonweb: false,
        link: false,
        kill_ok: false,
    };
    let txt = match std::fs::read_to_string(cfg_path()) {
        Ok(t) => t,
        Err(_) => return d,
    };
    let v: serde_json::Value = match serde_json::from_str(&txt) {
        Ok(v) => v,
        Err(_) => return d,
    };
    let s = |k: &str, fb: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(|x| x.to_string())
            .unwrap_or_else(|| fb.to_string())
    };
    let b = |k: &str, fb: bool| v.get(k).and_then(|x| x.as_bool()).unwrap_or(fb);
    let ty = s("typora", "");
    Cfg {
        folder: s("folder", ""),
        typora: if ty.is_empty() || !std::path::Path::new(&ty).is_file() {
            fallback_ty
        } else {
            ty
        },
        pdf: b("pdf", true),
        html: b("html", true),
        recursive: b("recursive", true),
        skip: b("skip", true),
        strict: b("strict", true),
        product: s("product", ""),
        drop_nonweb: b("drop_nonweb", false),
        link: b("link", false),
        kill_ok: b("kill_ok", false),
    }
}

fn save_cfg(c: &Cfg) {
    let v = serde_json::json!({
        "folder": c.folder, "typora": c.typora,
        "pdf": c.pdf, "html": c.html,
        "recursive": c.recursive, "skip": c.skip, "strict": c.strict,
        "product": c.product, "drop_nonweb": c.drop_nonweb, "link": c.link,
        "kill_ok": c.kill_ok,
    });
    if let Ok(t) = serde_json::to_string_pretty(&v) {
        let _ = std::fs::write(cfg_path(), t);
    }
}

fn open_path(p: &str) {
    use std::os::windows::process::CommandExt as _;
    let _ = std::process::Command::new("explorer")
        .arg(p)
        .creation_flags(0x0800_0000)
        .spawn();
}

fn mid(s: &str, n: usize) -> String {
    let ch: Vec<char> = s.chars().collect();
    if ch.len() <= n {
        return s.to_string();
    }
    let head: String = ch[..(n / 2 - 1)].iter().collect();
    let tail: String = ch[ch.len() - (n / 2 - 1)..].iter().collect();
    format!("{}…{}", head, tail)
}

// ---------------- 应用 ----------------
enum Msg {
    Batch(batch::Event),
    Org(organize::Event),
}

struct App {
    cfg: Cfg,
    page: Page,
    running: bool,
    phase: String,
    cancel: Arc<AtomicBool>,
    rx: Option<mpsc::Receiver<Msg>>,
    log: String,
    done: usize,
    total: usize,
    eta: f64,
    summary: Option<batch::Summary>,
    org: Option<organize::Summary>,
    resume_prompt: Option<batch::ResumeInfo>,
    show_summary: bool,
    show_org: bool,
    show_info: bool,
    dry_img: bool,
    err: String,
    hwnd: Option<isize>,
    round_key: (bool, i32, i32),
    dwm_ok: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> App {
        install_fonts(&cc.egui_ctx);
        install_style(&cc.egui_ctx);
        App {
            cfg: load_cfg(),
            page: Page::Export,
            running: false,
            phase: String::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            log: String::new(),
            done: 0,
            total: 0,
            eta: 0.0,
            summary: None,
            org: None,
            resume_prompt: batch::load_resume(),
            show_summary: false,
            show_org: false,
            show_info: true,
            dry_img: true,
            err: String::new(),
            hwnd: None,
            round_key: (false, 0, 0),
            dwm_ok: false,
        }
    }

    fn say(&mut self, line: &str) {
        self.log.push_str(line);
        self.log.push('\n');
        if self.log.len() > 400_000 {
            let cut = self.log.len() - 300_000;
            let idx = self.log[cut..]
                .find('\n')
                .map(|i| cut + i + 1)
                .unwrap_or(cut);
            self.log = self.log[idx..].to_string();
        }
    }

    fn begin_job(&mut self, ctx: &egui::Context) -> Option<(mpsc::Sender<Msg>, Arc<AtomicBool>)> {
        let (tx, rx) = mpsc::channel::<Msg>();
        self.rx = Some(rx);
        self.running = true;
        self.summary = None;
        self.show_summary = false;
        self.org = None;
        self.show_org = false;
        self.done = 0;
        self.total = 0;
        self.eta = 0.0;
        self.err.clear();
        self.log.clear();
        self.say(&format!("{} {}", batch::APP_NAME, batch::APP_VER));
        let _ = ctx;
        Some((tx, self.cancel.clone()))
    }

    fn start(&mut self, ctx: &egui::Context) {
        if self.running {
            return;
        }
        self.err.clear();
        if !self.cfg.pdf && !self.cfg.html {
            self.err = "至少要选一种输出格式（PDF / HTML）".into();
            return;
        }
        if self.cfg.folder.trim().is_empty() {
            self.err = "请先选择素材目录".into();
            return;
        }
        if !std::path::Path::new(&self.cfg.typora).is_file() {
            self.err = "Typora.exe 路径无效，请重新指定".into();
            return;
        }
        // 不动用户手头正在编辑的 Typora：先问一句，别默默杀掉
        if !self.cfg.kill_ok
            && engine::typora_running()
            && !matches!(crate::cdp::port_owner(9222), crate::cdp::PortOwner::Typora(_))
        {
            self.err = "Typora 正在运行但没有开启调试端口。请先退出 Typora，\
                        或勾选「Typora 正在运行就先关掉它」后再开始。"
                .into();
            return;
        }
        save_cfg(&self.cfg);

        let mut kinds: Vec<String> = vec![];
        if self.cfg.pdf {
            kinds.push("pdf".into());
        }
        if self.cfg.html {
            kinds.push("html".into());
        }
        let job = batch::JobCfg {
            folder: self.cfg.folder.trim().replace('/', "\\"),
            typora: self.cfg.typora.trim().replace('/', "\\"),
            kinds,
            recursive: self.cfg.recursive,
            skip_existing: self.cfg.skip,
            strict_img: self.cfg.strict,
            plan_only: false,
            allow_kill: self.cfg.kill_ok,
        };
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        self.phase = "导出".into();
        let (tx, _) = match self.begin_job(ctx) {
            Some(x) => x,
            None => return,
        };
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let emit: batch::Emit = Arc::new(move |e: batch::Event| {
                let _ = tx.send(Msg::Batch(e));
                ctx2.request_repaint();
            });
            batch::run(job, cancel, emit);
        });
    }

    fn start_org(&mut self, ctx: &egui::Context, mode: organize::Mode) {
        if self.running {
            return;
        }
        self.err.clear();
        if self.cfg.folder.trim().is_empty() {
            self.err = "请先选择素材目录".into();
            return;
        }
        if !std::path::Path::new(&self.cfg.folder).is_dir() {
            self.err = "素材目录不存在".into();
            return;
        }
        if self.cfg.product.trim().is_empty() {
            self.cfg.product = organize::product_of(&self.cfg.folder);
        }
        save_cfg(&self.cfg);
        let job = organize::Cfg {
            src: self.cfg.folder.trim().replace('/', "\\"),
            product: self.cfg.product.trim().to_string(),
            mode,
            drop_nonweb: self.cfg.drop_nonweb,
            link: self.cfg.link,
            dry: self.dry_img,
        };
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        self.phase = mode.tag().to_string();
        let (tx, _) = match self.begin_job(ctx) {
            Some(x) => x,
            None => return,
        };
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let emit: organize::Emit = Arc::new(move |e: organize::Event| {
                let _ = tx.send(Msg::Org(e));
                ctx2.request_repaint();
            });
            organize::run(job, cancel, emit);
        });
    }

    fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.say("[停止] 正在结束当前文件后收尾…");
    }

    fn poll(&mut self) {
        let rx = match self.rx.take() {
            Some(r) => r,
            None => return,
        };
        let mut bdone: Option<batch::Summary> = None;
        let mut odone: Option<organize::Summary> = None;
        let mut disc = false;
        loop {
            match rx.try_recv() {
                Ok(Msg::Batch(batch::Event::Log(l))) => self.say(&l),
                Ok(Msg::Batch(batch::Event::Prog(d, t, e))) => {
                    self.done = d;
                    self.total = t;
                    self.eta = e;
                }
                Ok(Msg::Batch(batch::Event::Done(s))) => {
                    bdone = Some(*s);
                    break;
                }
                Ok(Msg::Org(organize::Event::Log(l))) => self.say(&l),
                Ok(Msg::Org(organize::Event::Prog(d, t))) => {
                    self.done = d;
                    self.total = t;
                    self.eta = 0.0;
                }
                Ok(Msg::Org(organize::Event::Done(s))) => {
                    odone = Some(*s);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disc = true;
                    break;
                }
            }
        }
        if disc {
            self.running = false;
            return;
        }
        if let Some(s) = bdone {
            self.say(&s.headline());
            self.done = s.pending;
            self.total = s.pending;
            self.eta = 0.0;
            self.summary = Some(s);
            self.show_summary = true;
            self.running = false;
        } else if let Some(s) = odone {
            self.say(&s.headline());
            self.done = s.total;
            self.total = s.total;
            self.eta = 0.0;
            self.org = Some(s);
            self.show_org = true;
            self.running = false;
        } else {
            self.rx = Some(rx);
        }
    }

    fn frac(&self) -> f32 {
        if self.total > 0 {
            (self.done as f32 / self.total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn status_text(&self) -> String {
        if self.running {
            let eta = if self.eta > 0.5 {
                format!(" · 剩余 {}", util::hms(self.eta))
            } else {
                String::new()
            };
            format!("{}中 · {}/{}{}", self.phase, self.done, self.total, eta)
        } else if !self.err.is_empty() {
            self.err.clone()
        } else if let Some(s) = &self.summary {
            s.headline()
        } else if let Some(s) = &self.org {
            s.headline()
        } else {
            "就绪".to_string()
        }
    }

    fn product(&self) -> String {
        if self.cfg.product.trim().is_empty() {
            organize::product_of(&self.cfg.folder)
        } else {
            self.cfg.product.trim().to_string()
        }
    }
}

// ---------------- 组件 ----------------
fn card<R>(ui: &mut egui::Ui, title: &str, sub: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::none()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, LINE))
        .rounding(egui::Rounding::same(10.0))
        .inner_margin(egui::Margin::same(18.0))
        .shadow(egui::epaint::Shadow {
            offset: egui::vec2(0.0, 1.0),
            blur: 2.0,
            spread: 0.0,
            color: Color32::from_rgba_unmultiplied(28, 25, 23, 10),
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(RichText::new(title).size(15.0).strong());
                if !sub.is_empty() {
                    ui.add_space(3.0);
                    ui.label(RichText::new(sub).size(13.0).color(MUTED));
                }
                ui.add_space(12.0);
            }
            add(ui)
        })
        .inner
}

fn row_label(ui: &mut egui::Ui, t: &str) {
    ui.add_sized(
        [74.0, 30.0],
        egui::Label::new(RichText::new(t).size(14.0).color(MUTED)),
    );
}

fn text_field(ui: &mut egui::Ui, val: &mut String, hint: &str, w: f32) {
    egui::Frame::none()
        .fill(FIELD)
        .stroke(Stroke::new(1.0_f32, LINE))
        .rounding(egui::Rounding::same(6.0))
        .inner_margin(egui::Margin::symmetric(8.0, 6.0))
        .show(ui, |ui| {
            ui.add_sized(
                [(w - 18.0).max(80.0), 20.0],
                egui::TextEdit::singleline(val)
                    .frame(false)
                    .hint_text(RichText::new(hint).size(14.0).color(MUTED))
                    .font(FontId::proportional(15.0)),
            );
        });
}

// 自绘勾选框：选中的用强调色底 + 白色对勾，未选中的白底细边，比 egui 默认清楚
fn check(ui: &mut egui::Ui, v: &mut bool, label: &str) -> bool {
    let h = 20.0;
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        FontId::proportional(14.0),
        if *v { SOFT } else { MUTED },
    );
    let w = 18.0 + 7.0 + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
    let box_r = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - 8.0),
        egui::vec2(16.0, 16.0),
    );
    if *v {
        ui.painter()
            .rect_filled(box_r, egui::Rounding::same(4.0), ACCENT);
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
            egui::Rounding::same(4.0),
            CARD,
            Stroke::new(1.0_f32, if resp.hovered() { LINE2 } else { LINE2 }),
        );
    }
    ui.painter().galley(
        egui::pos2(box_r.right() + 7.0, rect.center().y - galley.size().y * 0.5),
        galley,
        if *v { SOFT } else { MUTED },
    );
    let on = resp.clicked() && ui.is_enabled();
    if on {
        *v = !*v;
    }
    on
}

fn ghost(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).size(14.0).color(if enabled { SOFT } else { MUTED }))
            .fill(BG)
            .stroke(Stroke::new(1.0_f32, LINE))
            .rounding(egui::Rounding::same(6.0))
            .min_size(egui::vec2(0.0, 30.0)),
    )
    .clicked()
}

fn primary(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            RichText::new(text)
                .size(15.0)
                .color(if enabled { Color32::WHITE } else { MUTED }),
        )
        .fill(if enabled { ACCENT } else { HOVER })
        .stroke(Stroke::NONE)
        .rounding(egui::Rounding::same(6.0))
        .min_size(egui::vec2(108.0, 34.0)),
    )
    .clicked()
}

fn danger(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).size(14.0).color(if enabled { ERRC } else { MUTED }))
            .fill(BG)
            .stroke(Stroke::new(1.0_f32, if enabled { ERRC } else { LINE }))
            .rounding(egui::Rounding::same(6.0))
            .min_size(egui::vec2(74.0, 34.0)),
    )
    .clicked()
}


#[derive(Clone, Copy, PartialEq, Eq)]
enum WinBtn {
    Min,
    Max,
    Close,
}

fn win_btn(ui: &mut egui::Ui, kind: WinBtn, ctx: &egui::Context) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(40.0, 34.0), egui::Sense::click());
    let hot = resp.hovered();
    if hot {
        let bg = if kind == WinBtn::Close {
            Color32::from_rgb(196, 43, 28)
        } else {
            HOVER
        };
        ui.painter().rect_filled(rect, egui::Rounding::same(6.0), bg);
    }
    let c = if hot && kind == WinBtn::Close {
        Color32::WHITE
    } else {
        Color32::from_rgb(96, 92, 88)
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
                egui::Rect::from_center_size(ctr, egui::vec2(11.0, 10.0)),
                1.0,
                s,
            );
        }
        WinBtn::Close => {
            ui.painter().line_segment(
                [
                    egui::pos2(ctr.x - 5.0, ctr.y - 5.0),
                    egui::pos2(ctr.x + 5.0, ctr.y + 5.0),
                ],
                s,
            );
            ui.painter().line_segment(
                [
                    egui::pos2(ctr.x + 5.0, ctr.y - 5.0),
                    egui::pos2(ctr.x - 5.0, ctr.y + 5.0),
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

fn chip(ui: &mut egui::Ui, on: &mut bool, text: &str) {
    let (fill, fg, t) = if *on {
        (ACCENT_SOFT, ACCENT_DEEP, format!("●  {}", text))
    } else {
        (FIELD, MUTED, format!("    {}", text))
    };
    let b = egui::Button::new(RichText::new(t).size(14.0).color(fg))
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, if *on { ACCENT } else { LINE }))
        .rounding(egui::Rounding::same(14.0))
        .min_size(egui::vec2(98.0, 30.0));
    if ui.add(b).clicked() {
        *on = !*on;
    }
}

fn nav_item(ui: &mut egui::Ui, label: &str, icon: Icon, selected: bool) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 34.0), egui::Sense::click());
    if selected {
        ui.painter().rect_filled(rect, egui::Rounding::same(6.0), ACCENT_SOFT);
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(6.0), HOVER);
    }
    if selected {
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() - 8.0, rect.top() + 8.0),
            egui::vec2(3.0, 16.0),
        );
        ui.painter().rect_filled(bar, egui::Rounding::same(2.0), ACCENT);
    }
    let ir = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 8.0, rect.top() + 8.0),
        egui::vec2(16.0, 16.0),
    );
    draw_icon(
        ui.painter(),
        ir,
        icon,
        if selected { ACCENT } else { Color32::from_rgb(146, 140, 134) },
    );
    ui.painter().text(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(15.0),
        if selected { ACCENT_DEEP } else { SOFT },
    );
    resp.clicked()
}

fn nav_group(ui: &mut egui::Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(text).size(13.0).color(MUTED));
    ui.add_space(2.0);
}

fn link_row(ui: &mut egui::Ui, text: &str) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 24.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(5.0), HOVER);
    }
    ui.painter().text(
        egui::pos2(rect.left() + 4.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        FontId::proportional(14.0),
        MUTED,
    );
    resp.clicked()
}

fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        FontId::proportional(13.0),
        fg,
    );
    let pad = egui::vec2(7.0, 2.0);
    let (rect, _) = ui.allocate_exact_size(galley.size() + pad * 2.0, egui::Sense::hover());
    ui.painter().rect_filled(rect, egui::Rounding::same(9.0), bg);
    ui.painter().galley(
        egui::pos2(rect.left() + pad.x, rect.top() + pad.y),
        galley,
        fg,
    );
}

fn kv(ui: &mut egui::Ui, k: &str, v: &str, c: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(k).size(13.0).color(MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(v).size(14.0).color(c));
        });
    });
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.hwnd.is_none() {
            self.hwnd = hwnd_of(frame);
            if let Some(h) = self.hwnd {
                self.dwm_ok = dwm_round(h);
            }
        }
        if let Some(h) = self.hwnd {
            let maxed = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            let sz = ctx.input(|i| {
                i.viewport()
                    .inner_rect
                    .map(|r| (r.width() as i32, r.height() as i32))
                    .unwrap_or((0, 0))
            });
            let key = (maxed, sz.0, sz.1);
            if self.round_key != key {
                self.round_key = key;
                if !self.dwm_ok {
                    region_round(h, maxed);
                }
            }
        }
        self.poll();
        if self.running {
            ctx.request_repaint_after(Duration::from_millis(120));
        }

        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if let Some(p) = dropped.first() {
            if p.is_dir() {
                self.cfg.folder = p.to_string_lossy().to_string();
                self.cfg.product = organize::product_of(&self.cfg.folder);
            }
        }

        self.side_panel(ctx);
        self.top_panel(ctx);
        self.status_panel(ctx);
        if self.show_info {
            self.info_panel(ctx);
        }
        self.body(ctx);
        self.modals(ctx);
    }
}

impl App {
    fn side_panel(&mut self, ctx: &egui::Context) {
        let mut go: Option<Page> = None;
        let mut pick = false;
        let logs_dir = util::work_dir().join("logs");
        let report_dir = if self.cfg.folder.trim().is_empty() {
            logs_dir.clone()
        } else {
            organize::sibling_out(&self.cfg.folder, organize::REPORT_DIR_NAME)
        };
        egui::SidePanel::left("nav")
            .exact_width(196.0)
            .resizable(false)
            .frame(
                egui::Frame::none().fill(NAV).inner_margin(egui::Margin {
                    left: 8.0,
                    right: 8.0,
                    top: 12.0,
                    bottom: 10.0,
                }),
            )
            .show(ctx, |ui| {
                // 品牌区和右上的标题栏同高，视觉上连成一条
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 34.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                        ui.painter()
                            .rect_filled(r, egui::Rounding::same(5.0), ACCENT);
                        ui.add_space(2.0);
                        ui.label(RichText::new("批量导出").size(15.0).strong());
                        ui.label(RichText::new("Rust").size(12.0).color(MUTED));
                    },
                );
                ui.add_space(12.0);
                nav_group(ui, "任务");
                if nav_item(ui, "导出", Icon::Export, self.page == Page::Export) {
                    go = Some(Page::Export);
                }
                if nav_item(ui, "整理", Icon::Organize, self.page == Page::Organize) {
                    go = Some(Page::Organize);
                }
                if nav_item(ui, "检查", Icon::Check, self.page == Page::Check) {
                    go = Some(Page::Check);
                }
                nav_group(ui, "记录");
                if nav_item(ui, "运行日志", Icon::Log, self.page == Page::Log) {
                    go = Some(Page::Log);
                }

                let rest = ui.available_height() - 96.0;
                if rest > 0.0 {
                    ui.add_space(rest);
                }
                ui.separator();
                ui.add_space(2.0);
                if link_row(ui, "整理报告") {
                    open_path(&report_dir.to_string_lossy());
                }
                if link_row(ui, "日志目录") {
                    open_path(&logs_dir.to_string_lossy());
                }
                ui.add_space(2.0);
                if link_row(ui, "选择素材目录") {
                    pick = true;
                }
                if pick {
                    if let Some(p) = rfd::FileDialog::new().pick_folder() {
                        self.cfg.folder = p.to_string_lossy().to_string();
                        self.cfg.product = organize::product_of(&self.cfg.folder);
                    }
                }
            });
        if let Some(p) = go {
            self.page = p;
        }
    }

    fn top_panel(&mut self, ctx: &egui::Context) {
        let mut pick = false;
        egui::TopBottomPanel::top("top")
            .exact_height(46.0)
            .frame(
                egui::Frame::none().fill(BG).inner_margin(egui::Margin {
                    left: 18.0,
                    right: 6.0,
                    top: 0.0,
                    bottom: 0.0,
                }),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new(self.page.title()).size(17.0).strong());
                    ui.label(RichText::new("/").size(14.0).color(LINE2));
                    let dir = if self.cfg.folder.trim().is_empty() {
                        "未选择素材目录".to_string()
                    } else {
                        mid(&self.cfg.folder, 52)
                    };
                    ui.label(RichText::new(dir).size(14.0).color(MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if win_btn(ui, WinBtn::Close, ctx) {}
                        if win_btn(ui, WinBtn::Max, ctx) {}
                        if win_btn(ui, WinBtn::Min, ctx) {}
                        ui.add_space(4.0);
                        let sep = egui::Rect::from_min_size(
                            egui::pos2(ui.cursor().left(), ui.cursor().top() + 4.0),
                            egui::vec2(1.0, 18.0),
                        );
                        ui.painter().rect_filled(sep, 0.0, LINE);
                        ui.add_space(10.0);

                        let mut info = self.show_info;
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(if info { "隐藏信息" } else { "显示信息" })
                                        .size(13.0)
                                        .color(MUTED),
                                )
                                .fill(BG)
                                .stroke(Stroke::new(1.0_f32, LINE))
                                .rounding(egui::Rounding::same(6.0))
                                .min_size(egui::vec2(0.0, 30.0)),
                            )
                            .clicked()
                        {
                            info = !info;
                        }
                        self.show_info = info;
                        if ghost(ui, "打开目录", !self.cfg.folder.trim().is_empty()) {
                            open_path(&self.cfg.folder);
                        }
                        if ghost(ui, "选择目录", !self.running) {
                            pick = true;
                        }

                        // 剩余空白当标题栏拖拽区
                        let rest = ui.available_width();
                        if rest > 24.0 {
                            let (r, resp) = ui.allocate_exact_size(
                                egui::vec2(rest, 34.0),
                                egui::Sense::click_and_drag(),
                            );
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
                            }
                            if resp.drag_started() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                            }
                            if resp.double_clicked() {
                                let maxed =
                                    ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                            }
                            let _ = r;
                        }
                    });
                });
                let rr = ui.max_rect();
                ui.painter()
                    .hline(rr.x_range(), rr.bottom(), Stroke::new(1.0_f32, LINE));
            });
        if pick {
            if let Some(p) = rfd::FileDialog::new().pick_folder() {
                self.cfg.folder = p.to_string_lossy().to_string();
                self.cfg.product = organize::product_of(&self.cfg.folder);
            }
        }
    }

    fn status_panel(&mut self, ctx: &egui::Context) {
        let frac = self.frac();
        egui::TopBottomPanel::bottom("status")
            .exact_height(30.0)
            .frame(
                egui::Frame::none().fill(NAV).inner_margin(egui::Margin {
                    left: 18.0,
                    right: 18.0,
                    top: 0.0,
                    bottom: 0.0,
                }),
            )
            .show(ctx, |ui| {
                let r = ui.max_rect();
                let track = egui::Rect::from_min_size(
                    egui::pos2(r.left(), r.top()),
                    egui::vec2(r.width(), 2.0),
                );
                ui.painter().rect_filled(track, 0.0, LINE);
                if frac > 0.0 {
                    let fill = egui::Rect::from_min_size(
                        track.min,
                        egui::vec2(track.width() * frac, 2.0),
                    );
                    ui.painter().rect_filled(fill, 0.0, ACCENT);
                }
                ui.horizontal_centered(|ui| {
                    let c = if self.running {
                        ACCENT
                    } else if !self.err.is_empty() {
                        ERRC
                    } else {
                        OKC
                    };
                    let (dr, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(dr.center(), 3.0, c);
                    ui.add_space(2.0);
                    let txt = self.status_text();
                    ui.label(
                        RichText::new(mid(&txt, 110))
                            .size(13.0)
                            .color(if self.err.is_empty() { SOFT } else { ERRC }),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} {}", batch::APP_VER, ""))
                                .size(13.0)
                                .color(MUTED),
                        );
                        if self.running || self.total > 0 {
                            ui.label(
                                RichText::new(format!("{} / {}", self.done, self.total))
                                    .size(13.0)
                                    .color(MUTED),
                            );
                        }
                    });
                });
            });
    }

    fn info_panel(&mut self, ctx: &egui::Context) {
        let mut open_out = String::new();
        let mut open_rep = String::new();
        let mut open_log = String::new();
        egui::SidePanel::right("info")
            .exact_width(284.0)
            .resizable(false)
            .frame(
                egui::Frame::none().fill(BG).inner_margin(egui::Margin {
                    left: 14.0,
                    right: 14.0,
                    top: 10.0,
                    bottom: 10.0,
                }),
            )
            .show(ctx, |ui| {
                let r = ui.max_rect();
                ui.painter().vline(
                    r.left() - 14.0,
                    r.y_range(),
                    Stroke::new(1.0_f32, LINE),
                );
                ui.label(RichText::new("本次任务").size(14.0).strong());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if self.running {
                        badge(ui, "进行中", ACCENT_DEEP, ACCENT_SOFT);
                    } else if !self.err.is_empty() {
                        badge(ui, "需要处理", ERRC, Color32::from_rgb(254, 242, 242));
                    } else if self.summary.is_some() || self.org.is_some() {
                        badge(ui, "已完成", OKC, Color32::from_rgb(240, 253, 244));
                    } else {
                        badge(ui, "就绪", MUTED, HOVER);
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(if self.phase.is_empty() {
                            "尚未开始".to_string()
                        } else {
                            self.phase.clone()
                        })
                        .size(13.0)
                        .color(MUTED),
                    );
                });
                ui.add_space(8.0);
                let (tr, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 6.0),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(tr, egui::Rounding::same(3.0), LINE);
                let f = self.frac();
                if f > 0.0 {
                    let fr = egui::Rect::from_min_size(
                        tr.min,
                        egui::vec2(tr.width() * f, tr.height()),
                    );
                    ui.painter()
                        .rect_filled(fr, egui::Rounding::same(3.0), ACCENT);
                }
                ui.add_space(10.0);

                if let Some(s) = &self.summary {
                    kv(ui, "成功", &s.ok.to_string(), OKC);
                    kv(
                        ui,
                        "失败",
                        &s.fail.len().to_string(),
                        if s.fail.is_empty() { MUTED } else { ERRC },
                    );
                    kv(
                        ui,
                        "图片未加载",
                        &s.img_skip.len().to_string(),
                        if s.img_skip.is_empty() { MUTED } else { WARNC },
                    );
                    kv(ui, "已存在跳过", &s.skipped.to_string(), MUTED);
                    kv(ui, "耗时", &util::hms(s.elapsed), MUTED);
                    if !s.report.is_empty() {
                        open_rep = s.report.clone();
                    }
                    open_log = s.log.clone();
                } else if let Some(s) = &self.org {
                    if s.mode_tag.contains("日期") {
                        kv(ui, "文档", &s.total.to_string(), SOFT);
                        kv(ui, "需重导", &s.items.len().to_string(), if s.items.is_empty() { OKC } else { WARNC });
                    } else if s.mode_tag.contains("图片") {
                        kv(ui, "HTML", &s.total.to_string(), SOFT);
                        kv(ui, "已修复引用", &s.copied.to_string(), OKC);
                        kv(ui, "补图", &s.n_copy.to_string(), MUTED);
                        kv(ui, "缺失", &s.removed.to_string(), if s.removed == 0 { MUTED } else { ERRC });
                    } else {
                        kv(ui, "新建", &s.n_copy.to_string(), OKC);
                        kv(ui, "未变化", &s.n_same.to_string(), MUTED);
                        kv(ui, "硬链接", &s.n_link.to_string(), MUTED);
                        kv(ui, "清理", &s.removed.to_string(), WARNC);
                        kv(ui, "体积", &organize::mb(s.bytes), SOFT);
                    }
                    kv(ui, "失败", &s.fails.len().to_string(), if s.fails.is_empty() { MUTED } else { ERRC });
                    kv(ui, "耗时", &util::hms(s.elapsed), MUTED);
                    if !s.out.is_empty() {
                        open_out = s.out.clone();
                    }
                    open_rep = s.report.clone();
                    open_log = s.log.clone();
                } else {
                    ui.label(
                        RichText::new("跑一次任务后，这里会显示成功数、失败数、输出位置。")
                            .size(13.0)
                            .color(MUTED),
                    );
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);
                ui.label(RichText::new("快捷操作").size(13.0).color(MUTED));
                ui.add_space(4.0);
                if !open_out.is_empty() && ghost(ui, "打开输出目录", true) {
                    open_path(&open_out);
                }
                if !open_rep.is_empty() && ghost(ui, "打开报告", true) {
                    open_path(&open_rep);
                }
                if !open_log.is_empty() && ghost(ui, "打开日志", true) {
                    open_path(&open_log);
                }
                if open_out.is_empty() && open_rep.is_empty() && open_log.is_empty() {
                    ui.label(RichText::new("暂无产物").size(13.0).color(MUTED));
                }
            });
    }

    fn body(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin {
                        left: 18.0,
                        right: 18.0,
                        top: 2.0,
                        bottom: 12.0,
                    }),
            )
            .show(ctx, |ui| match self.page {
                Page::Export => self.page_export(ui),
                Page::Organize => self.page_organize(ui),
                Page::Check => self.page_check(ui),
                Page::Log => self.page_log(ui),
            });
    }

    fn page_export(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card(ui, "目录与程序", "Typora 命令行导出，产物与手动导出一致", |ui| {
                    ui.horizontal(|ui| {
                        row_label(ui, "素材目录");
                        let w = (ui.available_width() - 96.0).max(160.0);
                        text_field(ui, &mut self.cfg.folder, "选择文件夹，或把文件夹拖进窗口", w);
                        if ghost(ui, "浏览…", !self.running) {
                            if let Some(p) = rfd::FileDialog::new().pick_folder() {
                                self.cfg.folder = p.to_string_lossy().to_string();
                                self.cfg.product = organize::product_of(&self.cfg.folder);
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        row_label(ui, "Typora");
                        let w = (ui.available_width() - 96.0).max(160.0);
                        text_field(ui, &mut self.cfg.typora, "Typora.exe 的完整路径", w);
                        if ghost(ui, "浏览…", !self.running) {
                            if let Some(p) =
                                rfd::FileDialog::new().add_filter("Typora", &["exe"]).pick_file()
                            {
                                self.cfg.typora = p.to_string_lossy().to_string();
                            }
                        }
                    });
                });
                ui.add_space(10.0);
                card(ui, "输出与选项", "", |ui| {
                    ui.horizontal(|ui| {
                        row_label(ui, "输出格式");
                        ui.add_enabled_ui(!self.running, |ui| {
                            chip(ui, &mut self.cfg.pdf, "PDF");
                            chip(ui, &mut self.cfg.html, "HTML");
                        });
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        row_label(ui, "选项");
                        ui.add_enabled_ui(!self.running, |ui| {
                            check(ui, &mut self.cfg.recursive, "含子文件夹");
                            check(ui, &mut self.cfg.skip, "跳过已存在的");
                            check(ui, &mut self.cfg.strict, "图片全部加载才导出");
                        });
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(82.0);
                        ui.add_enabled_ui(!self.running, |ui| {
                            check(
                                ui,
                                &mut self.cfg.kill_ok,
                                "Typora 正在运行就先关掉它（未保存的内容会丢）",
                            );
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("有图片加载不出来时，该文档整篇跳过，结束时列出清单，程序不会改你的文档。")
                                .size(13.0)
                                .color(MUTED),
                        );
                    });
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if primary(ui, if self.running { "导出中…" } else { "开始导出" }, !self.running) {
                            self.start(ui.ctx());
                        }
                        if danger(ui, "停止", self.running) {
                            self.stop();
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(s) = &self.summary {
                                if !s.report.is_empty() && ghost(ui, "打开报告", true) {
                                    open_path(&s.report);
                                }
                            }
                        });
                    });
                });
                ui.add_space(10.0);
                if !self.log.is_empty() {
                    card(ui, "最近输出", "", |ui| {
                        let tail: Vec<&str> = self.log.lines().rev().take(6).collect();
                        for l in tail.into_iter().rev() {
                            ui.label(RichText::new(mid(l, 120)).size(13.0).color(MUTED));
                        }
                    });
                }
            });
    }

    fn page_organize(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card(ui, "产品名", "决定输出目录的名字，默认取素材目录文件夹名", |ui| {
                    ui.horizontal(|ui| {
                        row_label(ui, "产品名");
                        let w = (ui.available_width() - 120.0).max(160.0);
                        let mut p = self.cfg.product.clone();
                        text_field(ui, &mut p, &organize::product_of(&self.cfg.folder), w);
                        self.cfg.product = p;
                        if ghost(ui, "用文件夹名", !self.running) {
                            self.cfg.product = organize::product_of(&self.cfg.folder);
                        }
                    });
                });
                ui.add_space(10.0);

                let prod = self.product();
                card(ui, "纯 PDF 版", "传网盘：所有 PDF 按原目录结构复制", |ui| {
                    ui.label(
                        RichText::new(format!("输出到  {}", organize::Mode::Pdf.out_dir_name(&prod)))
                            .size(13.0)
                            .color(MUTED),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!self.running, |ui| {
                            check(ui, &mut self.cfg.link, "硬链接省空间（同盘时几乎不占空间）");
                        });
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary(ui, "生成纯 PDF 版", !self.running && !self.cfg.folder.is_empty()) {
                            self.start_org(ui.ctx(), organize::Mode::Pdf);
                        }
                        if danger(ui, "停止", self.running) {
                            self.stop();
                        }
                    });
                });
                ui.add_space(10.0);

                card(ui, "纯 HTML 版", "传官网：只留 HTML 与图片，图片为相对路径", |ui| {
                    ui.label(
                        RichText::new(format!(
                            "输出到  {}",
                            organize::Mode::Html.out_dir_name(&prod)
                        ))
                        .size(13.0)
                        .color(MUTED),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!self.running, |ui| {
                            check(ui, &mut self.cfg.drop_nonweb, "额外排除压缩包/数据库等非网页文件");
                        });
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary(
                            ui,
                            "生成纯 HTML 版",
                            !self.running && !self.cfg.folder.is_empty(),
                        ) {
                            self.start_org(ui.ctx(), organize::Mode::Html);
                        }
                        if danger(ui, "停止", self.running) {
                            self.stop();
                        }
                    });
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("两种整理都是增量的：再点一次只补新增或改过的文件，没变化的直接跳过。")
                            .size(13.0)
                            .color(MUTED),
                    );
                });
            });
    }

    fn page_check(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card(ui, "日期检测", "产物比文档旧，说明文档改过但没重新导出", |ui| {
                    ui.label(
                        RichText::new("逐篇比对 .md 与它对应的 .pdf / .html 修改时间，列出需要重导的文件。")
                            .size(13.0)
                            .color(MUTED),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary(ui, "开始检测", !self.running && !self.cfg.folder.is_empty()) {
                            self.start_org(ui.ctx(), organize::Mode::Dates);
                        }
                    });
                });
                ui.add_space(10.0);
                card(ui, "图片路径检查", "防止上传后图片失效：绝对路径改成同目录相对引用", |ui| {
                    ui.label(
                        RichText::new("扫描 HTML 里的图片引用，把 file:// 和盘符绝对路径换成相对路径，并把图片复制到 HTML 旁边。")
                            .size(13.0)
                            .color(MUTED),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!self.running, |ui| {
                            check(ui, &mut self.dry_img, "只检测不改");
                        });
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if primary(
                            ui,
                            if self.dry_img { "只检测" } else { "检查并修复" },
                            !self.running && !self.cfg.folder.is_empty(),
                        ) {
                            self.start_org(ui.ctx(), organize::Mode::FixImg);
                        }
                        if danger(ui, "停止", self.running) {
                            self.stop();
                        }
                    });
                });
                if let Some(s) = &self.org {
                    if !s.notes.is_empty() {
                        ui.add_space(10.0);
                        card(ui, "", "", |ui| {
                            for n in &s.notes {
                                ui.label(RichText::new(n).size(13.0).color(SOFT));
                            }
                        });
                    }
                }
            });
    }

    fn page_log(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("运行日志").size(15.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ghost(ui, "清空", !self.log.is_empty()) {
                    self.log.clear();
                }
                if ghost(ui, "打开日志目录", true) {
                    open_path(&util::work_dir().join("logs").to_string_lossy());
                }
            });
        });
        ui.add_space(8.0);
        let h = ui.available_height() - 4.0;
        egui::Frame::none()
            .fill(FIELD)
            .stroke(Stroke::new(1.0_f32, LINE))
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(10.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(h);
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.log.is_empty() {
                            ui.label(RichText::new("日志会显示在这里").size(14.0).color(MUTED));
                        } else {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&self.log)
                                        .monospace()
                                        .size(14.0)
                                        .color(SOFT),
                                )
                                .selectable(true),
                            );
                        }
                    });
            });
    }

    fn modals(&mut self, ctx: &egui::Context) {
        // 断点提示
        if let Some(info) = self.resume_prompt.clone() {
            let mut close = false;
            let mut go = false;
            egui::Window::new("发现上次未完成的任务")
                .id(egui::Id::new("resume_win"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::none()
                        .fill(CARD)
                        .stroke(Stroke::new(1.0_f32, LINE))
                        .rounding(egui::Rounding::same(10.0))
                        .inner_margin(egui::Margin::same(18.0)),
                )
                .show(ctx, |ui| {
                    ui.set_width(420.0);
                    ui.label(
                        RichText::new(format!(
                            "上次导出中途停止，还剩 {} 个文件没导完。",
                            info.remaining.len()
                        ))
                        .size(15.0),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(mid(&info.folder, 62))
                            .size(13.0)
                            .color(MUTED),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if primary(ui, "继续未完成的", true) {
                            go = true;
                        }
                        if ghost(ui, "不继续（删除记录）", true) {
                            batch::drop_resume();
                            close = true;
                        }
                    });
                });
            if go {
                self.cfg.folder = info.folder.clone();
                self.cfg.recursive = info.recursive;
                self.cfg.pdf = info.kinds.iter().any(|k| k == "pdf");
                self.cfg.html = info.kinds.iter().any(|k| k == "html");
                self.cfg.skip = true;
                self.cfg.product = organize::product_of(&info.folder);
                batch::drop_resume();
                self.resume_prompt = None;
                self.start(ctx);
            } else if close {
                self.resume_prompt = None;
            }
        }

        // 导出结果
        if self.show_summary {
            if let Some(s) = self.summary.clone() {
                let mut want_close = false;
                egui::Window::new("导出结果")
                    .id(egui::Id::new("summary_win"))
                    .collapsible(false)
                    .resizable(false)
                    .default_width(640.0)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .frame(
                        egui::Frame::none()
                            .fill(CARD)
                            .stroke(Stroke::new(1.0_f32, LINE))
                            .rounding(egui::Rounding::same(10.0))
                            .inner_margin(egui::Margin::same(18.0))
                            .shadow(egui::epaint::Shadow {
                                offset: egui::vec2(0.0, 6.0),
                                blur: 18.0,
                                spread: 0.0,
                                color: Color32::from_rgba_unmultiplied(28, 25, 23, 26),
                            }),
                    )
                    .show(ctx, |ui| {
                        ui.set_min_width(600.0);
                        ui.label(RichText::new(s.headline()).size(15.0));
                        if !s.img_skip.is_empty() {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!(
                                    "图片没有全部加载，已跳过 {} 个（补好图片后重跑）：",
                                    s.img_skip.len()
                                ))
                                .size(14.0)
                                .color(WARNC),
                            );
                            egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                                for it in &s.img_skip {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}  ← {}",
                                            util::rel_display(&s.folder, &it.md),
                                            it.note
                                        ))
                                        .size(13.0)
                                        .color(SOFT),
                                    );
                                    for d in it.detail.iter().take(3) {
                                        ui.label(
                                            RichText::new(format!("    {}", engine::clip(d, 92)))
                                                .size(13.0)
                                                .color(MUTED),
                                        );
                                    }
                                }
                            });
                        }
                        if !s.fail.is_empty() {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!("失败 {} 个：", s.fail.len()))
                                    .size(14.0)
                                    .color(ERRC),
                            );
                            egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                                for (k, v) in &s.fail {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}  ← {}",
                                            util::rel_display(&s.folder, k),
                                            v
                                        ))
                                        .size(13.0)
                                        .color(MUTED),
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
                                .size(13.0)
                                .color(WARNC),
                            );
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if !s.report.is_empty() && ghost(ui, "打开报告", true) {
                                open_path(&s.report);
                            }
                            if ghost(ui, "打开日志", true) {
                                open_path(&s.log);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if primary(ui, "关闭", true) {
                                    want_close = true;
                                }
                            });
                        });
                    });
                if want_close {
                    self.show_summary = false;
                }
            }
        }

        // 整理 / 检查结果
        if self.show_org {
            if let Some(s) = self.org.clone() {
                let mut want_close = false;
                egui::Window::new("任务结果")
                    .id(egui::Id::new("org_win"))
                    .collapsible(false)
                    .resizable(false)
                    .default_width(640.0)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .frame(
                        egui::Frame::none()
                            .fill(CARD)
                            .stroke(Stroke::new(1.0_f32, LINE))
                            .rounding(egui::Rounding::same(10.0))
                            .inner_margin(egui::Margin::same(18.0))
                            .shadow(egui::epaint::Shadow {
                                offset: egui::vec2(0.0, 6.0),
                                blur: 18.0,
                                spread: 0.0,
                                color: Color32::from_rgba_unmultiplied(28, 25, 23, 26),
                            }),
                    )
                    .show(ctx, |ui| {
                        ui.set_min_width(600.0);
                        ui.label(RichText::new(s.headline()).size(15.0));
                        if !s.out.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("输出：{}", mid(&s.out, 72)))
                                    .size(13.0)
                                    .color(MUTED),
                            );
                        }
                        for n in &s.notes {
                            ui.add_space(4.0);
                            ui.label(RichText::new(n).size(13.0).color(SOFT));
                        }
                        if !s.items.is_empty() {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!("明细（{} 条）：", s.items.len()))
                                    .size(14.0)
                                    .color(WARNC),
                            );
                            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                                for (a, b) in &s.items {
                                    ui.label(
                                        RichText::new(mid(a, 74)).size(13.0).color(SOFT),
                                    );
                                    ui.label(
                                        RichText::new(format!("    {}", b))
                                            .size(13.0)
                                            .color(MUTED),
                                    );
                                }
                            });
                        }
                        if !s.fails.is_empty() {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!("复制失败 {} 个：", s.fails.len()))
                                    .size(14.0)
                                    .color(ERRC),
                            );
                            egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                                for (k, v) in &s.fails {
                                    ui.label(
                                        RichText::new(format!("{}  ← {}", engine::clip(k, 60), v))
                                            .size(13.0)
                                            .color(MUTED),
                                    );
                                }
                            });
                        }
                        if s.cancelled {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("已停止。再点一次同样的按钮即可续做，未变化的会自动跳过。")
                                    .size(13.0)
                                    .color(WARNC),
                            );
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if !s.out.is_empty() && ghost(ui, "打开输出目录", true) {
                                open_path(&s.out);
                            }
                            if !s.report.is_empty() && ghost(ui, "打开清单", true) {
                                open_path(&s.report);
                            }
                            if ghost(ui, "打开日志", true) {
                                open_path(&s.log);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if primary(ui, "关闭", true) {
                                    want_close = true;
                                }
                            });
                        });
                    });
                if want_close {
                    self.show_org = false;
                }
            }
        }
    }
}

// ---------------- 单实例 / 简单弹窗 ----------------
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn say_box(text: &str, caption: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND};
    let t = wide(text);
    let c = wide(caption);
    unsafe {
        MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND);
    }
}

/// 命名互斥体做单实例保护；拿不到说明已经有一个在跑。
fn single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name = wide("Local\\TyporaBatchExportRS_SingleInstance");
    let h = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    if h.is_null() {
        return true; // 创建失败就别拦着人家用了
    }
    unsafe { GetLastError() != ERROR_ALREADY_EXISTS }
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        let p = util::work_dir().join("crash.log");
        let _ = std::fs::write(&p, format!("{}\n{}\n\n", util::now_full(), info));
    }));
    // 旧版本（2.0.0）会把调试端口永久写进 Typora 配置、从不还原；启动时清一次
    if let Some(msg) = engine::cleanup_legacy_injection() {
        let _ = std::fs::write(
            util::work_dir().join("last_cleanup.txt"),
            format!("{}\n{}\n", util::now_full(), msg),
        );
        eprintln!("{}", msg);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--cli") {
        run_cli(&args);
        return;
    }
    // 只允许开一个窗口：两开会各自去抢同一个调试端口、互相把 Typora 杀掉
    if !single_instance() {
        say_box(
            "程序已经开着呢，不要在任务栏里点两次。\n\n（如果窗口看不见，检查一下是不是被最小化或挡在别的窗口后面）",
            APP_TITLE,
        );
        return;
    }
    let opt = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 780.0])
            .with_min_inner_size([900.0, 600.0])
            .with_decorations(false)
            // 黄色圆角底 + 白色 T，和 exe 里的图标资源同一张图（64×64 RGBA）
            .with_icon(egui::IconData {
                rgba: include_bytes!("../app64.rgba").to_vec(),
                width: 64,
                height: 64,
            })
            .with_title(APP_TITLE),
        persist_window: false,
        ..Default::default()
    };
    if let Err(e) = eframe::run_native(
        APP_TITLE,
        opt,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    ) {
        let p = util::work_dir().join("crash.log");
        let _ = std::fs::write(&p, format!("{}\n图形界面启动失败：{}\n\n", util::now_full(), e));
        say_box(
            &format!("窗口没能创建出来：\n\n{}", e),
            APP_TITLE,
        );
    }
    // 关窗口退出时也还原一次：即使任务跑到一半被关，也不给用户留一个常驻的调试端口
    if let Some(msg) = engine::restore_debug_flag() {
        if !msg.contains("无需还原") {
            let _ = std::fs::write(
                util::work_dir().join("last_cleanup.txt"),
                format!("{}\n{}\n", util::now_full(), msg),
            );
        }
    }
}

/// 无界面模式（便于自动化/排错）：
/// typora_batch.exe --cli --folder <目录> [--typora <exe>] [--pdf] [--html]
///                  [--no-recursive] [--no-skip] [--no-strict]
fn run_cli(args: &[String]) {
    if let Some(m) = args
        .iter()
        .position(|a| a == "--organize")
        .and_then(|i| args.get(i + 1))
    {
        run_cli_org(args, m);
        return;
    }
    let get = |k: &str| -> Option<String> {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .map(|s| s.replace('/', "\\"))
    };
    let folder = match get("--folder") {
        Some(f) => f,
        None => {
            println!("用法：typora_batch.exe --cli --folder <目录> [--typora <exe>] [--pdf] [--html]");
            return;
        }
    };
    let has = |k: &str| args.iter().any(|a| a == k);
    let mut kinds: Vec<String> = vec![];
    if has("--pdf") || !has("--html") {
        kinds.push("pdf".into());
    }
    if has("--html") || !has("--pdf") {
        kinds.push("html".into());
    }
    let typora = get("--typora").unwrap_or_else(engine::find_typora);
    let job = batch::JobCfg {
        folder,
        typora,
        kinds,
        recursive: !has("--no-recursive"),
        skip_existing: !has("--no-skip"),
        strict_img: !has("--no-strict"),
        plan_only: has("--dry-run"),
        // 命令行默认不动用户正在开的 Typora，要关得显式加 --kill-typora
        allow_kill: has("--kill-typora"),
    };
    println!("[cli] 目录 {} · Typora {}", job.folder, job.typora);
    let cancel = Arc::new(AtomicBool::new(false));
    let emit: batch::Emit = Arc::new(move |e: batch::Event| match e {
        batch::Event::Log(l) => println!("{}", l),
        batch::Event::Prog(d, t, eta) => {
            if d == 0 || d == t {
                println!("[cli] 进度 {}/{}", d, t);
            }
            let _ = eta;
        }
        batch::Event::Done(s) => {
            println!("{}", s.headline());
            println!("[cli] 报告 {}", s.report);
            println!("[cli] 完成");
        }
    });
    batch::run(job, cancel, emit);
}

/// typora_batch.exe --cli --organize pdf|html|dates|fiximg --folder <目录> [--product 名称]
///                  [--drop-nonweb] [--link] [--dry-run]
fn run_cli_org(args: &[String], mode_s: &str) {
    let get = |k: &str| -> Option<String> {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .map(|s| s.trim_matches('"').to_string())
    };
    let has = |k: &str| args.iter().any(|a| a == k);
    let mode = match mode_s {
        "html" => organize::Mode::Html,
        "pdf" => organize::Mode::Pdf,
        "dates" => organize::Mode::Dates,
        "fiximg" => organize::Mode::FixImg,
        other => {
            println!(
                "--organize 只支持 pdf / html / dates / fiximg，收到：{}",
                other
            );
            return;
        }
    };
    let src = match get("--folder") {
        Some(f) => f,
        None => {
            println!("用法：typora_batch.exe --cli --organize pdf|html|dates|fiximg --folder <目录> [--product 名称]");
            return;
        }
    };
    let product = get("--product")
        .filter(|x| !x.trim().is_empty())
        .unwrap_or_else(|| organize::product_of(&src));
    let out_name = mode.out_dir_name(&product);
    if out_name.is_empty() {
        println!("[cli] {} · 源 {}", mode.tag(), src);
    } else {
        let out = organize::sibling_out(&src, &out_name);
        println!(
            "[cli] {} · 源 {} · 输出 {}",
            mode.tag(),
            src,
            out.display()
        );
    }
    let cfg = organize::Cfg {
        src,
        product,
        mode,
        drop_nonweb: has("--drop-nonweb"),
        link: has("--link"),
        dry: has("--dry-run"),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let emit: organize::Emit = Arc::new(move |e: organize::Event| match e {
        organize::Event::Log(l) => println!("{}", l),
        organize::Event::Prog(_, _) => {}
        organize::Event::Done(s) => {
            println!("{}", s.headline());
            if !s.out.is_empty() {
                println!("[cli] 输出 {}", s.out);
            }
            println!("[cli] 日志 {}", s.log);
            println!("[cli] 完成");
        }
    });
    organize::run(cfg, cancel, emit);
}
