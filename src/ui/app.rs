//! 主应用控制器：状态管理、后台任务通信、无边框布局、拖拽、明暗主题切换与安全退出。
use crate::cdp::{port_owner, PortOwner};
use crate::config::AppConfig;
use crate::export;
use crate::organize;
use crate::typora::{conf_debug_port, probe_env, typora_running, EnvStatus};
use crate::ui::modals;
use crate::ui::pages;
use crate::ui::theme::{apply_style, install_fonts, Palette};
use crate::ui::widgets::*;
use crate::ui::win32::{dwm_round, hwnd_of, open_path, region_round};
use crate::updater::{self, CheckOutcome, ReleaseInfo, UpdateEvent};
use crate::util::{format_bytes, hms, mid, parse_exclude_patterns, work_dir};
use eframe::egui::{self, Align, Color32, Layout, RichText, Rounding, Stroke};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

pub const APP_TITLE: &str = "Markdown 批量导出（Typora 版 · 非官方）";
const MAX_LOG_LINES: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Export,
    Organize,
    Check,
    Log,
}

impl Page {
    pub fn title(&self) -> &'static str {
        match self {
            Page::Export => "导出",
            Page::Organize => "整理",
            Page::Check => "检查",
            Page::Log => "运行日志",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Ok,
    Warn,
    Error,
}

pub struct LogEntry {
    pub text: String,
    pub level: LogLevel,
}

impl LogEntry {
    pub fn from_line(text: String) -> Self {
        let level = if text.contains("失败")
            || text.contains("中断")
            || text.contains("错误")
            || text.contains("无法")
        {
            LogLevel::Error
        } else if text.contains('⚠')
            || text.contains("跳过（图片")
            || text.contains("已停止")
            || text.contains("已取消")
            || text.contains("重开")
            || text.contains("重启")
        {
            LogLevel::Warn
        } else if text.contains("完成 ") || text.contains("已就绪") || text.contains("整理完成") {
            LogLevel::Ok
        } else {
            LogLevel::Info
        };
        Self { text, level }
    }

    pub fn color(&self, p: &Palette) -> Color32 {
        match self.level {
            LogLevel::Info => p.soft,
            LogLevel::Ok => p.ok,
            LogLevel::Warn => p.warn,
            LogLevel::Error => p.err,
        }
    }
}

enum Msg {
    Batch(export::Event),
    Org(organize::Event),
}

pub(crate) enum UpdateUiState {
    Idle,
    Checking,
    UpToDate {
        latest: String,
        html_url: String,
        via: String,
    },
    Available(ReleaseInfo),
    Downloading {
        info: ReleaseInfo,
        via: String,
        got: u64,
        total: u64,
    },
    Installing(ReleaseInfo),
    Installed(String),
    Error(String),
}

pub struct App {
    pub(crate) cfg: AppConfig,
    pub(crate) page: Page,
    pub(crate) running: bool,
    pub(crate) phase: String,
    pub(crate) cancel: Arc<AtomicBool>,
    rx: Option<mpsc::Receiver<Msg>>,
    env_rx: Option<mpsc::Receiver<EnvStatus>>,
    upd_rx: Option<mpsc::Receiver<UpdateEvent>>,
    pub(crate) upd_cancel: Arc<AtomicBool>,
    pub(crate) upd_state: UpdateUiState,
    pub(crate) show_update: bool,
    upd_silent: bool,
    pub(crate) logs: VecDeque<LogEntry>,
    pub(crate) log_filter: String,
    pub(crate) log_only_issues: bool,
    pub(crate) done: usize,
    pub(crate) total: usize,
    pub(crate) eta: f64,
    pub(crate) current_file: String,
    pub(crate) summary: Option<export::Summary>,
    pub(crate) org: Option<organize::Summary>,
    pub(crate) scan_preview: Option<export::ScanPlan>,
    pub(crate) env_status: Option<EnvStatus>,
    pub(crate) resume_prompt: Option<export::ResumeInfo>,
    pub(crate) show_summary: bool,
    pub(crate) show_org: bool,
    pub(crate) show_info: bool,
    pub(crate) show_extra_formats: bool,
    pub(crate) dry_img: bool,
    pub(crate) err: String,
    hwnd: Option<isize>,
    round_key: (bool, i32, i32),
    dwm_ok: bool,
    applied_dark: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_fonts(&cc.egui_ctx);
        let cfg = AppConfig::load();
        let dark = cfg.dark_mode;
        apply_style(&cc.egui_ctx, &Palette::of(dark));
        let extra = cfg.html_plain || cfg.image || cfg.docx;
        let mut app = Self {
            cfg,
            page: Page::Export,
            running: false,
            phase: String::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            env_rx: None,
            upd_rx: None,
            upd_cancel: Arc::new(AtomicBool::new(false)),
            upd_state: UpdateUiState::Idle,
            show_update: false,
            upd_silent: false,
            logs: VecDeque::with_capacity(512),
            log_filter: String::new(),
            log_only_issues: false,
            done: 0,
            total: 0,
            eta: 0.0,
            current_file: String::new(),
            summary: None,
            org: None,
            scan_preview: None,
            env_status: None,
            resume_prompt: export::load_resume(),
            show_summary: false,
            show_org: false,
            show_info: true,
            show_extra_formats: extra,
            dry_img: true,
            err: String::new(),
            hwnd: None,
            round_key: (false, 0, 0),
            dwm_ok: false,
            applied_dark: dark,
        };
        app.refresh_env();
        if app.cfg.auto_check_update {
            app.check_updates(true);
        }
        app
    }

    pub(crate) fn check_updates(&mut self, silent: bool) {
        if matches!(
            self.upd_state,
            UpdateUiState::Checking
                | UpdateUiState::Downloading { .. }
                | UpdateUiState::Installing(_)
        ) {
            return;
        }
        self.upd_silent = silent;
        self.upd_state = UpdateUiState::Checking;
        if !silent {
            self.show_update = true;
        }
        let repo = self.cfg.update_repo.clone();
        let mirror = self.cfg.update_mirror.clone();
        let (tx, rx) = mpsc::channel();
        self.upd_rx = Some(rx);
        std::thread::spawn(move || {
            let out = updater::check_latest(&repo, &mirror);
            let _ = tx.send(UpdateEvent::Checked(out));
        });
    }

    pub(crate) fn start_update_download(&mut self, info: ReleaseInfo) {
        self.upd_cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.upd_cancel.clone();
        let mirror = self.cfg.update_mirror.clone();
        self.upd_state = UpdateUiState::Downloading {
            info: info.clone(),
            via: "正在优选加速源…".to_string(),
            got: 0,
            total: info.asset_size,
        };
        let (tx, rx) = mpsc::channel();
        self.upd_rx = Some(rx);
        std::thread::spawn(move || {
            let tx2 = tx.clone();
            match updater::download_and_install(&info, &mirror, &cancel, move |ev| {
                let _ = tx2.send(ev);
            }) {
                Ok(msg) => {
                    let _ = tx.send(UpdateEvent::Installed(msg));
                }
                Err(e) => {
                    let _ = tx.send(UpdateEvent::Failed(e));
                }
            }
        });
    }

    pub(crate) fn update_badge_version(&self) -> Option<&str> {
        match &self.upd_state {
            UpdateUiState::Available(info)
            | UpdateUiState::Downloading { info, .. }
            | UpdateUiState::Installing(info) => Some(info.version.as_str()),
            _ => None,
        }
    }

    pub(crate) fn palette(&self) -> Palette {
        Palette::of(self.cfg.dark_mode)
    }

    pub(crate) fn product(&self) -> String {
        if self.cfg.product.trim().is_empty() {
            organize::product_of(&self.cfg.folder)
        } else {
            self.cfg.product.trim().to_string()
        }
    }

    pub(crate) fn say(&mut self, line: &str) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(LogEntry::from_line(line.to_string()));
    }

    /// 异步探测 Typora 环境，避免在 UI 主线程阻塞
    pub(crate) fn refresh_env(&mut self) {
        let typora = self.cfg.typora.clone();
        let (tx, rx) = mpsc::channel();
        self.env_rx = Some(rx);
        std::thread::spawn(move || {
            let st = probe_env(&typora);
            let _ = tx.send(st);
        });
    }

    pub(crate) fn run_prescan(&mut self) {
        self.err.clear();
        let formats = self.cfg.selected_formats();
        if formats.is_empty() {
            self.err = "至少要选择一种输出格式".into();
            return;
        }
        if self.cfg.folder.trim().is_empty() {
            self.err = "请先选择素材目录".into();
            return;
        }
        let job = export::JobCfg {
            folder: self.cfg.folder.trim().replace('/', "\\"),
            typora: self.cfg.typora.trim().replace('/', "\\"),
            output_dir: self.cfg.output_dir.trim().replace('/', "\\"),
            exclude_dirs: parse_exclude_patterns(&self.cfg.exclude_dirs),
            formats,
            recursive: self.cfg.recursive,
            skip_existing: self.cfg.skip,
            strict_img: self.cfg.strict,
            plan_only: true,
            allow_kill: self.cfg.kill_ok,
            emit_json_report: false,
            only_files: None,
        };
        self.scan_preview = Some(export::prescan(&job));
    }

    fn begin_job(&mut self) -> mpsc::Sender<Msg> {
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
        self.current_file.clear();
        self.err.clear();
        self.logs.clear();
        self.say(&format!("{} {}", export::APP_NAME, export::APP_VER));
        tx
    }

    pub(crate) fn start_export(
        &mut self,
        ctx: &egui::Context,
        only_files: Option<Vec<String>>,
        force_no_skip: bool,
    ) {
        if self.running {
            return;
        }
        self.err.clear();
        let formats = self.cfg.selected_formats();
        if formats.is_empty() {
            self.err = "至少要选择一种输出格式（PDF / HTML 等）".into();
            return;
        }
        if self.cfg.folder.trim().is_empty() {
            self.err = "请先选择素材目录".into();
            return;
        }
        if !Path::new(&self.cfg.typora).is_file() {
            self.err = "Typora.exe 路径无效，请重新指定".into();
            return;
        }
        // 使用实际配置的调试端口（而非硬编码 9222）检测 Typora 是否已就绪
        let active_port = conf_debug_port().unwrap_or(9222);
        if !self.cfg.kill_ok
            && typora_running()
            && !matches!(port_owner(active_port), PortOwner::Typora(_))
        {
            self.err = format!(
                "Typora 正在运行但未开启调试端口 {}。请先自行退出 Typora，\
                 或勾选「允许自动关闭重启」后再开始。",
                active_port
            );
            return;
        }
        self.cfg.save();

        let job = export::JobCfg {
            folder: self.cfg.folder.trim().replace('/', "\\"),
            typora: self.cfg.typora.trim().replace('/', "\\"),
            output_dir: self.cfg.output_dir.trim().replace('/', "\\"),
            exclude_dirs: parse_exclude_patterns(&self.cfg.exclude_dirs),
            formats,
            recursive: self.cfg.recursive,
            skip_existing: if force_no_skip { false } else { self.cfg.skip },
            strict_img: self.cfg.strict,
            plan_only: false,
            allow_kill: self.cfg.kill_ok,
            emit_json_report: false,
            only_files,
        };
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        self.phase = "导出".into();
        self.scan_preview = None;
        let tx = self.begin_job();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let emit: export::Emit = Arc::new(move |e: export::Event| {
                let _ = tx.send(Msg::Batch(e));
                ctx2.request_repaint();
            });
            export::run(job, cancel, emit);
        });
    }

    pub(crate) fn start_org(&mut self, ctx: &egui::Context, mode: organize::Mode) {
        if self.running {
            return;
        }
        self.err.clear();
        if self.cfg.folder.trim().is_empty() {
            self.err = "请先选择素材目录".into();
            return;
        }
        if !Path::new(&self.cfg.folder).is_dir() {
            self.err = "素材目录不存在".into();
            return;
        }
        if self.cfg.product.trim().is_empty() {
            self.cfg.product = organize::product_of(&self.cfg.folder);
        }
        self.cfg.save();

        let job = organize::Cfg {
            src: self.cfg.folder.trim().replace('/', "\\"),
            product: self.cfg.product.trim().to_string(),
            mode,
            drop_nonweb: self.cfg.drop_nonweb,
            link: self.cfg.link,
            clean_stale: self.cfg.clean_stale,
            prune_no_html_dirs: self.cfg.prune_no_html_dirs,
            convert_webp: self.cfg.convert_webp,
            webp_quality: self.cfg.webp_quality,
            dry: self.dry_img,
        };
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        self.phase = mode.tag().to_string();
        let tx = self.begin_job();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let emit: organize::Emit = Arc::new(move |e: organize::Event| {
                let _ = tx.send(Msg::Org(e));
                ctx2.request_repaint();
            });
            organize::run(job, cancel, emit);
        });
    }

    pub(crate) fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.say("[停止] 正在安全结束当前文件并还原配置…");
    }

    fn poll(&mut self) {
        if let Some(urx) = self.upd_rx.take() {
            let mut keep = true;
            loop {
                match urx.try_recv() {
                    Ok(UpdateEvent::Checked(outcome)) => {
                        match outcome {
                            CheckOutcome::UpToDate {
                                latest,
                                html_url,
                                via,
                                ..
                            } => {
                                self.upd_state = UpdateUiState::UpToDate {
                                    latest,
                                    html_url,
                                    via,
                                };
                            }
                            CheckOutcome::Available(info) => {
                                self.upd_state = UpdateUiState::Available(info);
                            }
                            CheckOutcome::Error(e) => {
                                if self.upd_silent {
                                    // 启动静默检查遇到离线/限流不打扰用户
                                    self.upd_state = UpdateUiState::Idle;
                                } else {
                                    self.upd_state = UpdateUiState::Error(e);
                                }
                            }
                        }
                        keep = false;
                        break;
                    }
                    Ok(UpdateEvent::DownloadSource(via)) => {
                        if let UpdateUiState::Downloading {
                            info, got, total, ..
                        } = &self.upd_state
                        {
                            self.upd_state = UpdateUiState::Downloading {
                                info: info.clone(),
                                via,
                                got: *got,
                                total: *total,
                            };
                        }
                    }
                    Ok(UpdateEvent::DownloadProg(got, total)) => {
                        if let UpdateUiState::Downloading { info, via, .. } = &self.upd_state {
                            self.upd_state = UpdateUiState::Downloading {
                                info: info.clone(),
                                via: via.clone(),
                                got,
                                total,
                            };
                        }
                    }
                    Ok(UpdateEvent::Installing) => {
                        if let UpdateUiState::Downloading { info, .. } = &self.upd_state {
                            self.upd_state = UpdateUiState::Installing(info.clone());
                        }
                    }
                    Ok(UpdateEvent::Installed(msg)) => {
                        self.upd_state = UpdateUiState::Installed(msg);
                        keep = false;
                        break;
                    }
                    Ok(UpdateEvent::Failed(e)) => {
                        self.upd_state = UpdateUiState::Error(e);
                        keep = false;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        keep = false;
                        break;
                    }
                }
            }
            if keep {
                self.upd_rx = Some(urx);
            }
        }
        if let Some(erx) = self.env_rx.take() {
            match erx.try_recv() {
                Ok(st) => self.env_status = Some(st),
                Err(mpsc::TryRecvError::Empty) => self.env_rx = Some(erx),
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        let Some(rx) = self.rx.take() else {
            return;
        };
        let mut bdone: Option<export::Summary> = None;
        let mut odone: Option<organize::Summary> = None;
        let mut disc = false;
        loop {
            match rx.try_recv() {
                Ok(Msg::Batch(export::Event::Log(l))) => self.say(&l),
                Ok(Msg::Batch(export::Event::Prog(d, t, e, cur))) => {
                    self.done = d;
                    self.total = t;
                    self.eta = e;
                    self.current_file = cur;
                }
                Ok(Msg::Batch(export::Event::Done(s))) => {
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
            self.refresh_env();
            return;
        }
        if let Some(s) = bdone {
            self.say(&s.headline());
            self.done = s.pending;
            self.total = s.pending;
            self.eta = 0.0;
            self.current_file.clear();
            self.summary = Some(s);
            self.show_summary = true;
            self.running = false;
            self.refresh_env();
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
            let cur = if !self.current_file.is_empty() {
                format!(" · {}", mid(&self.current_file, 44))
            } else {
                String::new()
            };
            let eta = if self.eta > 0.5 {
                format!(" · 预计剩余 {}", hms(self.eta))
            } else {
                String::new()
            };
            format!("{}中 · {}/{}{}{}", self.phase, self.done, self.total, cur, eta)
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
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.applied_dark != self.cfg.dark_mode {
            self.applied_dark = self.cfg.dark_mode;
            apply_style(ctx, &self.palette());
            self.cfg.save();
        }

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

        // 窗口关闭时若后台有任务运行，立即发取消信号
        if ctx.input(|i| i.viewport().close_requested()) && self.running {
            self.cancel.store(true, Ordering::SeqCst);
        }

        self.poll();
        if self.running || self.env_rx.is_some() || self.upd_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }

        // 拖放文件夹直接载入
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if let Some(path) = dropped.first() {
            if path.is_dir() && !self.running {
                self.cfg.folder = path.to_string_lossy().to_string();
                self.cfg.product = organize::product_of(&self.cfg.folder);
                self.scan_preview = None;
            }
        }

        self.side_panel(ctx);
        self.top_panel(ctx);
        self.status_panel(ctx);
        if self.show_info {
            self.info_panel(ctx);
        }
        self.body(ctx);
        modals::show(self, ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.cancel.store(true, Ordering::SeqCst);
        self.cfg.save();
    }
}

impl App {
    fn side_panel(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        let mut go: Option<Page> = None;
        let mut pick = false;
        let logs_dir = work_dir().join("logs");
        let report_dir = if self.cfg.folder.trim().is_empty() {
            logs_dir.clone()
        } else {
            organize::sibling_out(&self.cfg.folder, organize::REPORT_DIR_NAME)
        };

        egui::SidePanel::left("nav")
            .exact_width(196.0)
            .resizable(false)
            .frame(
                egui::Frame::none().fill(p.nav).inner_margin(egui::Margin {
                    left: 8.0,
                    right: 8.0,
                    top: 12.0,
                    bottom: 10.0,
                }),
            )
            .show(ctx, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 34.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                        ui.painter()
                            .rect_filled(r, Rounding::same(5.0), p.accent);
                        ui.add_space(2.0);
                        ui.label(RichText::new("批量导出").size(15.0).strong().color(p.text));
                        ui.label(RichText::new("v3").size(12.0).color(p.muted));
                    },
                );
                ui.add_space(12.0);
                nav_group(ui, &p, "任务");
                if nav_item(ui, &p, "导出", Icon::Export, self.page == Page::Export) {
                    go = Some(Page::Export);
                }
                if nav_item(ui, &p, "整理", Icon::Organize, self.page == Page::Organize) {
                    go = Some(Page::Organize);
                }
                if nav_item(ui, &p, "检查", Icon::Check, self.page == Page::Check) {
                    go = Some(Page::Check);
                }
                nav_group(ui, &p, "记录");
                if nav_item(ui, &p, "运行日志", Icon::Log, self.page == Page::Log) {
                    go = Some(Page::Log);
                }

                let rest = ui.available_height() - 150.0;
                if rest > 0.0 {
                    ui.add_space(rest);
                }
                ui.separator();
                ui.add_space(2.0);
                if let Some(ver) = self.update_badge_version().map(|s| s.to_string()) {
                    let label = format!("⬆ 发现新版本 v{}", ver);
                    let w = ui.available_width();
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(w, 26.0), egui::Sense::click());
                    ui.painter()
                        .rect_filled(rect, Rounding::same(6.0), p.accent_soft);
                    ui.painter().text(
                        egui::pos2(rect.left() + 8.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        label,
                        egui::FontId::proportional(13.0),
                        p.accent_deep,
                    );
                    if resp.clicked() {
                        self.show_update = true;
                    }
                } else if link_row(ui, &p, "检查更新") {
                    self.show_update = true;
                    if matches!(self.upd_state, UpdateUiState::Idle | UpdateUiState::Error(_)) {
                        self.check_updates(false);
                    }
                }
                if link_row(
                    ui,
                    &p,
                    if self.cfg.dark_mode {
                        "☀ 切换浅色主题"
                    } else {
                        "☾ 切换深色主题"
                    },
                ) {
                    self.cfg.dark_mode = !self.cfg.dark_mode;
                }
                if link_row(ui, &p, "整理报告") {
                    open_path(&report_dir.to_string_lossy());
                }
                if link_row(ui, &p, "日志目录") {
                    open_path(&logs_dir.to_string_lossy());
                }
                if link_row(ui, &p, "选择素材目录") {
                    pick = true;
                }
            });

        if pick {
            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                self.cfg.folder = path.to_string_lossy().to_string();
                self.cfg.product = organize::product_of(&self.cfg.folder);
                self.scan_preview = None;
            }
        }
        if let Some(page) = go {
            self.page = page;
        }
    }

    fn top_panel(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        let mut pick = false;
        egui::TopBottomPanel::top("top")
            .exact_height(46.0)
            .frame(
                egui::Frame::none().fill(p.bg).inner_margin(egui::Margin {
                    left: 18.0,
                    right: 6.0,
                    top: 0.0,
                    bottom: 0.0,
                }),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new(self.page.title())
                            .size(16.5)
                            .strong()
                            .color(p.text),
                    );
                    ui.label(RichText::new("/").size(14.0).color(p.line2));
                    let dir = if self.cfg.folder.trim().is_empty() {
                        "未选择素材目录".to_string()
                    } else {
                        mid(&self.cfg.folder, 52)
                    };
                    ui.label(RichText::new(dir).size(13.5).color(p.muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        win_btn(ui, &p, WinBtn::Close, ctx);
                        win_btn(ui, &p, WinBtn::Max, ctx);
                        win_btn(ui, &p, WinBtn::Min, ctx);
                        ui.add_space(4.0);
                        let sep = egui::Rect::from_min_size(
                            egui::pos2(ui.cursor().left(), ui.cursor().top() + 4.0),
                            egui::vec2(1.0, 18.0),
                        );
                        ui.painter().rect_filled(sep, 0.0, p.line);
                        ui.add_space(10.0);

                        if ghost(
                            ui,
                            &p,
                            if self.show_info { "隐藏信息" } else { "显示信息" },
                            true,
                        ) {
                            self.show_info = !self.show_info;
                        }
                        if ghost(ui, &p, "打开目录", !self.cfg.folder.trim().is_empty()) {
                            open_path(&self.cfg.folder);
                        }
                        if ghost(ui, &p, "选择目录", !self.running) {
                            pick = true;
                        }

                        // 空白拖拽区
                        let rest = ui.available_width();
                        if rest > 24.0 {
                            let (_r, resp) = ui.allocate_exact_size(
                                egui::vec2(rest, 34.0),
                                egui::Sense::click_and_drag(),
                            );
                            if resp.drag_started() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                            }
                            if resp.double_clicked() {
                                let maxed =
                                    ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                            }
                        }
                    });
                });
                let rr = ui.max_rect();
                ui.painter()
                    .hline(rr.x_range(), rr.bottom(), Stroke::new(1.0_f32, p.line));
            });

        if pick {
            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                self.cfg.folder = path.to_string_lossy().to_string();
                self.cfg.product = organize::product_of(&self.cfg.folder);
                self.scan_preview = None;
            }
        }
    }

    fn status_panel(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        let frac = self.frac();
        egui::TopBottomPanel::bottom("status")
            .exact_height(30.0)
            .frame(
                egui::Frame::none().fill(p.nav).inner_margin(egui::Margin {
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
                ui.painter().rect_filled(track, 0.0, p.line);
                if frac > 0.0 {
                    let fill = egui::Rect::from_min_size(
                        track.min,
                        egui::vec2(track.width() * frac, 2.0),
                    );
                    ui.painter().rect_filled(fill, 0.0, p.accent);
                }
                ui.horizontal_centered(|ui| {
                    let c = if self.running {
                        p.accent
                    } else if !self.err.is_empty() {
                        p.err
                    } else {
                        p.ok
                    };
                    let (dr, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(dr.center(), 3.0, c);
                    ui.add_space(2.0);
                    let txt = self.status_text();
                    ui.label(
                        RichText::new(mid(&txt, 110))
                            .size(12.5)
                            .color(if self.err.is_empty() { p.soft } else { p.err }),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(export::APP_VER).size(12.5).color(p.muted));
                        if self.running || self.total > 0 {
                            ui.label(
                                RichText::new(format!("{} / {}", self.done, self.total))
                                    .size(12.5)
                                    .color(p.muted),
                            );
                        }
                    });
                });
            });
    }

    fn info_panel(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        let mut open_out = String::new();
        let mut open_rep = String::new();
        let mut open_log = String::new();
        let mut retry_failed: Option<Vec<String>> = None;

        egui::SidePanel::right("info")
            .exact_width(284.0)
            .resizable(false)
            .frame(
                egui::Frame::none().fill(p.bg).inner_margin(egui::Margin {
                    left: 14.0,
                    right: 14.0,
                    top: 10.0,
                    bottom: 10.0,
                }),
            )
            .show(ctx, |ui| {
                let r = ui.max_rect();
                ui.painter()
                    .vline(r.left() - 14.0, r.y_range(), Stroke::new(1.0_f32, p.line));
                ui.label(RichText::new("本次任务").size(14.0).strong().color(p.text));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if self.running {
                        badge(ui, "进行中", p.accent_deep, p.accent_soft);
                    } else if !self.err.is_empty() {
                        badge(ui, "需要处理", p.err, p.err_soft);
                    } else if self.summary.is_some() || self.org.is_some() {
                        badge(ui, "已完成", p.ok, p.ok_soft);
                    } else {
                        badge(ui, "就绪", p.muted, p.hover);
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(if self.phase.is_empty() {
                            "尚未开始".to_string()
                        } else {
                            self.phase.clone()
                        })
                        .size(12.5)
                        .color(p.muted),
                    );
                });

                ui.add_space(8.0);
                let (tr, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 6.0),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(tr, Rounding::same(3.0), p.line);
                let f = self.frac();
                if f > 0.0 {
                    let fr = egui::Rect::from_min_size(
                        tr.min,
                        egui::vec2(tr.width() * f, tr.height()),
                    );
                    ui.painter()
                        .rect_filled(fr, Rounding::same(3.0), p.accent);
                }
                ui.add_space(10.0);

                if self.running && !self.current_file.is_empty() {
                    ui.label(
                        RichText::new(format!("当前：{}", mid(&self.current_file, 32)))
                            .size(12.5)
                            .color(p.soft),
                    );
                    ui.add_space(4.0);
                }

                if let Some(s) = &self.summary {
                    kv(ui, &p, "成功", &s.ok.to_string(), p.ok);
                    kv(
                        ui,
                        &p,
                        "失败",
                        &s.fail.len().to_string(),
                        if s.fail.is_empty() { p.muted } else { p.err },
                    );
                    kv(
                        ui,
                        &p,
                        "图片未加载",
                        &s.img_skip.len().to_string(),
                        if s.img_skip.is_empty() { p.muted } else { p.warn },
                    );
                    kv(ui, &p, "已最新跳过", &s.skipped.to_string(), p.muted);
                    kv(ui, &p, "耗时", &hms(s.elapsed), p.muted);
                    if !s.report.is_empty() {
                        open_rep = s.report.clone();
                    }
                    open_log = s.log.clone();
                    if !s.fail.is_empty() {
                        ui.add_space(6.0);
                        if ghost(
                            ui,
                            &p,
                            &format!("重试失败项 ({})", s.fail.len()),
                            !self.running,
                        ) {
                            retry_failed = Some(s.failed_mds());
                        }
                    }
                } else if let Some(s) = &self.org {
                    if s.mode_tag.contains("日期") {
                        kv(ui, &p, "文档", &s.total.to_string(), p.soft);
                        kv(
                            ui,
                            &p,
                            "需重导文档",
                            &s.stale_mds.len().to_string(),
                            if s.stale_mds.is_empty() { p.ok } else { p.warn },
                        );
                    } else if s.mode_tag.contains("断图") {
                        kv(ui, &p, "文档", &s.total.to_string(), p.soft);
                        kv(ui, &p, "本地图片引用", &s.copied.to_string(), p.soft);
                        kv(
                            ui,
                            &p,
                            "断图",
                            &s.removed.to_string(),
                            if s.removed == 0 { p.ok } else { p.err },
                        );
                    } else if s.mode_tag.contains("图片") {
                        kv(ui, &p, "HTML", &s.total.to_string(), p.soft);
                        kv(ui, &p, "修复引用", &s.copied.to_string(), p.ok);
                        kv(ui, &p, "补图", &s.n_copy.to_string(), p.muted);
                        kv(
                            ui,
                            &p,
                            "缺失",
                            &s.removed.to_string(),
                            if s.removed == 0 { p.muted } else { p.err },
                        );
                    } else {
                        kv(ui, &p, "新建", &s.n_copy.to_string(), p.ok);
                        kv(ui, &p, "未变化", &s.n_same.to_string(), p.muted);
                        kv(ui, &p, "硬链接", &s.n_link.to_string(), p.muted);
                        kv(ui, &p, "过滤", &s.removed.to_string(), p.warn);
                        if s.cleaned > 0 {
                            kv(ui, &p, "清理陈旧", &s.cleaned.to_string(), p.warn);
                        }
                        if s.pruned_dirs > 0 {
                            kv(ui, &p, "删无HTML目录", &s.pruned_dirs.to_string(), p.warn);
                        }
                        if s.webp_converted > 0 {
                            let saved = s.webp_src_bytes.saturating_sub(s.webp_out_bytes);
                            kv(
                                ui,
                                &p,
                                "WebP 压缩",
                                &format!("{} 张（省 {}）", s.webp_converted, format_bytes(saved)),
                                p.ok,
                            );
                        }
                        kv(ui, &p, "体积", &format_bytes(s.bytes), p.soft);
                    }
                    kv(
                        ui,
                        &p,
                        "失败",
                        &s.fails.len().to_string(),
                        if s.fails.is_empty() { p.muted } else { p.err },
                    );
                    kv(ui, &p, "耗时", &hms(s.elapsed), p.muted);
                    if !s.out.is_empty() {
                        open_out = s.out.clone();
                    }
                    open_rep = s.report.clone();
                    open_log = s.log.clone();
                } else {
                    ui.label(
                        RichText::new("执行任务后，这里会实时展示进度、统计指标和快捷入口。")
                            .size(12.5)
                            .color(p.muted),
                    );
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);
                ui.label(RichText::new("快捷操作").size(12.5).color(p.muted));
                ui.add_space(4.0);
                if !open_out.is_empty() && ghost(ui, &p, "打开输出目录", true) {
                    open_path(&open_out);
                }
                if !open_rep.is_empty() && ghost(ui, &p, "打开报告", true) {
                    open_path(&open_rep);
                }
                if !open_log.is_empty() && ghost(ui, &p, "打开日志", true) {
                    open_path(&open_log);
                }
                if open_out.is_empty() && open_rep.is_empty() && open_log.is_empty() {
                    ui.label(RichText::new("暂无产物").size(12.5).color(p.muted));
                }
            });

        if let Some(files) = retry_failed {
            self.start_export(ctx, Some(files), true);
        }
    }

    fn body(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(p.bg).inner_margin(egui::Margin {
                left: 18.0,
                right: 18.0,
                top: 8.0,
                bottom: 12.0,
            }))
            .show(ctx, |ui| match self.page {
                Page::Export => pages::export::show(self, ui),
                Page::Organize => pages::organize::show(self, ui),
                Page::Check => pages::check::show(self, ui),
                Page::Log => pages::log::show(self, ui),
            });
    }
}
