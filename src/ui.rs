//! Settings window. Inset setting groups, a shared visual rhythm, explicit Apply.
//!
//! The window runs in its own process: closing it never stops the engine, and
//! its GPU/UI resources are released with the process. Nothing here polls the
//! backend or the file system from the per-frame path.

use std::io::Read;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::OnceLock;

use eframe::egui::{self, Color32, FontFamily, FontId, RichText, Stroke, Vec2};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD,
};

use crate::brand;
use crate::config::{self, Config};
use crate::engine;
use crate::runtime::{self, Request, Response, Stats};
use crate::update::{self, CheckOutcome, UpdateError};

const MAX_EXCLUSION_BYTES: usize = 64 * 1024;
const MAX_EXCLUSIONS: usize = 128;
const MAX_EXCLUSION_CHARS: usize = 260;
const COLUMN_WIDTH: f32 = 672.0;
const LABEL_WIDTH: f32 = 96.0;
const VALUE_WIDTH: f32 = 82.0;
const CONTROL_HEIGHT: f32 = 28.0;
const ROW_HEIGHT: f32 = 36.0;
const GROUP_GAP: f32 = 16.0;
const CARD_RADIUS: u8 = 12;
const TUNING_GAP: f32 = 18.0;
const TUNING_MIN_WIDTH: f32 = 304.0;
const CHART_MIN_WIDTH: f32 = 216.0;
const CONTROL_RADIUS: u8 = 6;
const BODY_SIZE: f32 = 14.0;
const SMALL_SIZE: f32 = 12.0;
const PRESETS: [(&str, &str, &str); 3] = [
    ("reading", "细腻", "过渡柔和，关闭加速，适合逐段阅读"),
    ("balanced", "平衡", "轻快与平滑恰到好处"),
    ("fast", "快速", "长页穿梭，更快抵达"),
];

pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("winMoos")
            .with_inner_size([720.0, 800.0])
            .with_min_inner_size([640.0, 600.0])
            .with_clamp_size_to_monitor_size(true)
            .with_icon(window_icon()),
        renderer: eframe::Renderer::Glow,
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "winMoos",
        options,
        Box::new(|cc| Ok(Box::new(SettingsApp::new(cc)))),
    )
}

fn window_icon() -> egui::IconData {
    let size = 128;
    egui::IconData {
        rgba: brand::icon_rgba(size),
        width: size,
        height: size,
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Palette {
    bg: Color32,
    surface: Color32,
    hover: Color32,
    hairline: Color32,
    text: Color32,
    muted: Color32,
    accent: Color32,
    accent_soft: Color32,
    on_accent: Color32,
    plot_bg: Color32,
    plot_fill: Color32,
    danger: Color32,
    danger_soft: Color32,
    /// Unfilled slider rail. Slightly stronger than `surface` so the rail reads
    /// at the same weight as its accent-filled part.
    track: Color32,
}

impl Palette {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                bg: Color32::from_rgb(0x13, 0x17, 0x1B),
                surface: Color32::from_rgb(0x1D, 0x23, 0x29),
                hover: Color32::from_rgb(0x28, 0x31, 0x38),
                hairline: Color32::from_rgb(0x32, 0x3B, 0x43),
                text: Color32::from_rgb(0xE6, 0xED, 0xEF),
                muted: Color32::from_rgb(0xA5, 0xB3, 0xBA),
                accent: Color32::from_rgb(0x6A, 0xDC, 0xC6),
                accent_soft: Color32::from_rgb(0x21, 0x40, 0x3E),
                on_accent: Color32::from_rgb(0x10, 0x2D, 0x2B),
                plot_bg: Color32::from_rgb(0x17, 0x21, 0x26),
                plot_fill: Color32::from_rgba_unmultiplied(0x57, 0xD5, 0xBD, 36),
                danger: Color32::from_rgb(0xFF, 0xAB, 0xA8),
                danger_soft: Color32::from_rgb(0x3D, 0x29, 0x31),
                track: Color32::from_rgb(0x42, 0x4B, 0x5B),
            }
        } else {
            Self {
                bg: Color32::from_rgb(0xF0, 0xF4, 0xF4),
                surface: Color32::from_rgb(0xFE, 0xFF, 0xFF),
                hover: Color32::from_rgb(0xE5, 0xEE, 0xED),
                hairline: Color32::from_rgb(0xD7, 0xE1, 0xE0),
                text: Color32::from_rgb(0x1B, 0x2A, 0x30),
                muted: Color32::from_rgb(0x55, 0x68, 0x70),
                accent: Color32::from_rgb(0x00, 0x70, 0x62),
                accent_soft: Color32::from_rgb(0xDE, 0xF2, 0xED),
                on_accent: Color32::WHITE,
                plot_bg: Color32::from_rgb(0xF0, 0xF7, 0xF6),
                plot_fill: Color32::from_rgba_unmultiplied(0x14, 0x9C, 0x82, 31),
                danger: Color32::from_rgb(0xB1, 0x3E, 0x46),
                danger_soft: Color32::from_rgb(0xFF, 0xEF, 0xF0),
                track: Color32::from_rgb(0xCC, 0xD4, 0xE1),
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum NoticeKind {
    Success,
    Info,
    Error,
}

struct Notice {
    kind: NoticeKind,
    text: String,
}

/// Fields a preset or "restore defaults" is allowed to change. Everything
/// else (enable, direction, input protection, startup, theme, app lists) is
/// the user's own setting and is never reset by them.
fn apply_tuning(target: &mut Config, source: &Config) {
    target.smooth_time_ms = source.smooth_time_ms;
    target.speed_mul = source.speed_mul;
    target.accel_enabled = source.accel_enabled;
    target.accel_min_rate = source.accel_min_rate;
    target.accel_max_rate = source.accel_max_rate;
    target.accel_max_gain = source.accel_max_gain;
    target.accel_gamma = source.accel_gamma;
    target.min_interval_ms = source.min_interval_ms;
    target.min_delta = source.min_delta;
    target.max_pending_units = source.max_pending_units;
    target.max_tail_ms = source.max_tail_ms;
}

fn same_tuning(a: &Config, b: &Config) -> bool {
    a.smooth_time_ms == b.smooth_time_ms
        && a.speed_mul == b.speed_mul
        && a.accel_enabled == b.accel_enabled
        && a.accel_min_rate == b.accel_min_rate
        && a.accel_max_rate == b.accel_max_rate
        && a.accel_max_gain == b.accel_max_gain
        && a.accel_gamma == b.accel_gamma
        && a.min_interval_ms == b.min_interval_ms
        && a.min_delta == b.min_delta
        && a.max_pending_units == b.max_pending_units
        && a.max_tail_ms == b.max_tail_ms
}

fn system_apps_use_light_theme() -> Option<u32> {
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let name: Vec<u16> = "AppsUseLightTheme".encode_utf16().chain(Some(0)).collect();
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let mut kind = 0u32;
    // SAFETY: all three strings are owned and NUL-terminated; `value` and `size`
    // describe one u32 for the duration of the synchronous call.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            &mut kind,
            std::ptr::addr_of_mut!(value).cast(),
            &mut size,
        )
    };
    (status == 0 && kind == REG_DWORD && size == 4).then_some(value)
}

fn prefers_dark(apps_use_light: Option<u32>) -> bool {
    matches!(apps_use_light, Some(0))
}

fn system_prefers_dark() -> bool {
    static VALUE: OnceLock<bool> = OnceLock::new();
    *VALUE.get_or_init(|| prefers_dark(system_apps_use_light_theme()))
}

struct SettingsApp {
    draft: Config,
    saved: Config,
    exclusions: String,
    advanced_open: bool,
    load_error: Option<String>,
    notice: Option<Notice>,
    connected: bool,
    stats: Option<Stats>,
    font_available: bool,
    applied_dark: Option<bool>,
    // This receiver is also the per-window single-flight guard. No JoinHandle
    // is retained: closing the settings process never waits for the network.
    update_pending: Option<Receiver<Result<CheckOutcome, UpdateError>>>,
    update_result: Option<Result<CheckOutcome, UpdateError>>,
}

impl SettingsApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let font_available = install_chinese_font(&cc.egui_ctx);
        let (draft, load_error) = match config::load() {
            Ok(config) => (config, None),
            Err(error) => (Config::default(), Some(error)),
        };
        let mut app = Self {
            exclusions: draft.excluded_apps.join("\n"),
            saved: draft.clone(),
            draft,
            advanced_open: false,
            load_error,
            notice: None,
            connected: false,
            stats: None,
            font_available,
            applied_dark: None,
            update_pending: None,
            update_result: None,
        };
        // One bounded startup request; nothing is requested per frame.
        match runtime::request(&Request::GetStatus) {
            Ok(response) if response.ok => {
                // A running instance is authoritative, but a failed disk read
                // stays visible and is never silently replaced.
                if app.load_error.is_none() {
                    if let Some(config) = &response.config {
                        app.replace_draft(config.clone());
                        app.saved = config.clone();
                    }
                }
                app.accept_status(response);
            }
            Ok(response) => {
                app.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: format!("无法读取后台状态：{}", response.message),
                });
            }
            Err(error) => {
                app.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: format!("后台未连接，设置尚未应用。{error}"),
                });
            }
        }
        app.apply_theme(&cc.egui_ctx);
        app
    }

    fn replace_draft(&mut self, config: Config) {
        self.exclusions = config.excluded_apps.join("\n");
        self.draft = config;
    }

    fn is_dirty(&self) -> bool {
        if self.draft != self.saved {
            return true;
        }
        match parse_exclusions(&self.exclusions) {
            Ok(list) => list != self.saved.excluded_apps,
            Err(_) => true,
        }
    }

    fn resolved_dark(&self) -> bool {
        if self.draft.follow_system {
            system_prefers_dark()
        } else {
            self.draft.dark_mode
        }
    }

    fn preset_index(&self) -> Option<usize> {
        PRESETS
            .iter()
            .position(|(name, _, _)| same_tuning(&self.draft, &Config::preset(name)))
    }

    fn accept_status(&mut self, response: Response) {
        self.connected = true;
        self.stats = response.stats;
    }

    fn apply(&mut self) {
        if self.load_error.is_some() {
            self.notice = Some(Notice {
                kind: NoticeKind::Error,
                text: "原配置读取失败，为保护原文件，暂不允许应用。请修复配置后重新读取。".into(),
            });
            return;
        }
        let exclusions = match parse_exclusions(&self.exclusions) {
            Ok(exclusions) => exclusions,
            Err(error) => {
                self.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: error,
                });
                self.advanced_open = true;
                return;
            }
        };
        let mut candidate = self.draft.clone();
        candidate.excluded_apps = exclusions;
        if let Err(error) = candidate.validate() {
            self.notice = Some(Notice {
                kind: NoticeKind::Error,
                text: format!("参数未通过校验：{error}"),
            });
            return;
        }
        // The background instance validates, applies and persists atomically.
        // There is deliberately no local save fallback.
        match runtime::request(&Request::Apply(candidate.clone())) {
            Ok(response) if response.ok => {
                let accepted = response.config.clone().unwrap_or(candidate);
                let message = response.message.clone();
                self.accept_status(response);
                self.replace_draft(accepted.clone());
                self.saved = accepted;
                self.notice = Some(Notice {
                    kind: NoticeKind::Success,
                    text: if message.is_empty() || message == "OK" {
                        "设置已生效".into()
                    } else {
                        format!("设置已生效 · {message}")
                    },
                });
            }
            Ok(response) => {
                let message = response.message.clone();
                self.accept_status(response);
                self.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: format!("应用失败，未确认保存：{message}"),
                });
            }
            Err(error) => {
                self.connected = false;
                self.stats = None;
                self.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: format!("应用未获确认：{error}。修改仍保留在此窗口。"),
                });
            }
        }
    }

    fn reload_config(&mut self) {
        match config::load() {
            Ok(config) => {
                self.saved = config.clone();
                self.replace_draft(config);
                self.load_error = None;
                self.notice = Some(Notice {
                    kind: NoticeKind::Info,
                    text: "配置已重新读取，尚未向后台发送修改".into(),
                });
            }
            Err(error) => {
                self.load_error = Some(error);
            }
        }
    }

    fn preset(&mut self, index: usize) {
        let (name, label, _) = PRESETS[index];
        apply_tuning(&mut self.draft, &Config::preset(name));
        self.notice = Some(Notice {
            kind: NoticeKind::Info,
            text: format!("已载入「{label}」手感，点击应用后生效"),
        });
    }

    fn restore_defaults(&mut self) {
        apply_tuning(&mut self.draft, &Config::default());
        self.notice = Some(Notice {
            kind: NoticeKind::Info,
            text: "已恢复默认手感与输出节奏；启用状态、方向、排除名单和外观保持不变".into(),
        });
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let dark = self.resolved_dark();
        if self.applied_dark == Some(dark) {
            return;
        }
        let p = Palette::new(dark);
        let mut visuals = if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.override_text_color = Some(p.text);
        visuals.panel_fill = p.bg;
        visuals.window_fill = p.bg;
        visuals.extreme_bg_color = p.bg;
        visuals.faint_bg_color = p.bg;
        visuals.hyperlink_color = p.accent;
        visuals.selection.bg_fill = p.accent_soft;
        visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);
        visuals.slider_trailing_fill = true;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.hairline);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.muted);
        visuals.widgets.noninteractive.weak_bg_fill = p.surface;
        visuals.widgets.noninteractive.bg_fill = p.surface;
        visuals.widgets.inactive.weak_bg_fill = p.bg;
        visuals.widgets.inactive.bg_fill = p.surface;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.hairline);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
        visuals.widgets.hovered.weak_bg_fill = p.hover;
        visuals.widgets.hovered.bg_fill = p.hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.hairline);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
        visuals.widgets.active.weak_bg_fill = p.accent;
        visuals.widgets.active.bg_fill = p.accent;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.on_accent);
        // Pin the theme before styling: set_visuals alone styles whichever
        // theme is active, which can change after the first native frame.
        let theme = if dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        };
        ctx.set_theme(theme);
        ctx.set_visuals_of(theme, visuals);
        ctx.style_mut_of(theme, |style| {
            style.spacing.item_spacing = Vec2::new(10.0, 0.0);
            style.spacing.button_padding = Vec2::new(12.0, 5.0);
            style.spacing.interact_size.y = CONTROL_HEIGHT;
            style.spacing.slider_rail_height = 3.0;
            style.spacing.scroll.bar_width = 5.0;
            style.interaction.resize_grab_radius_side = 6.0;
            style.interaction.resize_grab_radius_corner = 6.0;
            style
                .text_styles
                .insert(egui::TextStyle::Heading, FontId::proportional(20.0));
            style
                .text_styles
                .insert(egui::TextStyle::Body, FontId::proportional(BODY_SIZE));
            style
                .text_styles
                .insert(egui::TextStyle::Button, FontId::proportional(13.5));
            style
                .text_styles
                .insert(egui::TextStyle::Small, FontId::proportional(12.0));
            style
                .text_styles
                .insert(egui::TextStyle::Monospace, FontId::proportional(12.5));
            for widget in [
                &mut style.visuals.widgets.noninteractive,
                &mut style.visuals.widgets.inactive,
                &mut style.visuals.widgets.hovered,
                &mut style.visuals.widgets.active,
            ] {
                widget.corner_radius = egui::CornerRadius::same(CONTROL_RADIUS);
            }
        });
        ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if dark {
            egui::SystemTheme::Dark
        } else {
            egui::SystemTheme::Light
        }));
        self.applied_dark = Some(dark);
    }

    fn status(&self, p: Palette) -> (Color32, &'static str, &'static str) {
        match &self.stats {
            None => (p.danger, "后台未连接", "请先启动 winMoos"),
            Some(stats) if !stats.running => (p.danger, "后台异常", "滚轮已恢复原生"),
            Some(_) if !self.saved.enabled => (p.muted, "已暂停", "滚轮保持原生"),
            Some(stats) if !stats.hotkey_registered => {
                (p.accent, "运行中", "快捷键被占用，请用托盘菜单")
            }
            Some(_) => (p.accent, "运行中", "Ctrl+Alt+S 可暂停"),
        }
    }

    fn footer_text(&self, p: Palette) -> (&str, Color32) {
        if let Some(notice) = &self.notice {
            let color = match notice.kind {
                NoticeKind::Success => p.accent,
                NoticeKind::Info => p.muted,
                NoticeKind::Error => p.danger,
            };
            return (&notice.text, color);
        }
        if self.is_dirty() {
            ("有未应用的修改", p.accent)
        } else {
            ("无待应用的修改", p.muted)
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, p: Palette) {
        const ENGINE_WIDTH: f32 = 244.0;
        let brand_width = ui.available_width() - ENGINE_WIDTH - ui.spacing().item_spacing.x;
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(brand_width, 0.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_width(brand_width);
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(44.0), egui::Sense::hover());
                    paint_mark(ui, rect);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("winMoos").size(24.0).strong().color(p.text));
                        ui.label(
                            RichText::new("Windows 滚轮平滑工具")
                                .size(13.0)
                                .color(p.muted),
                        );
                    });
                },
            );
            ui.vertical(|ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.hairline))
                    .corner_radius(CARD_RADIUS)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ENGINE_WIDTH - 26.0);
                        let (dot, state, detail) = self.status(p);
                        setting_row(ui, p, "启用平滑", "", |ui| {
                            switch(ui, p, &mut self.draft.enabled)
                        });
                        let pending = self.draft.enabled != self.saved.enabled;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                            ui.painter().circle_filled(rect.center(), 3.0, dot);
                            ui.label(RichText::new(state).size(SMALL_SIZE).color(dot));
                            let text = if pending {
                                "开关改动待应用"
                            } else {
                                detail
                            };
                            let color = if pending { p.accent } else { p.muted };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("· {text}"))
                                        .size(SMALL_SIZE)
                                        .color(color),
                                )
                                .truncate(),
                            );
                        })
                        .response
                        .on_hover_text(format!("{state} · {detail}"));
                    });
            });
        });
        if !self.font_available {
            ui.label(
                RichText::new("未找到中文字体，界面文字可能显示异常")
                    .size(SMALL_SIZE)
                    .color(p.danger),
            );
        }
    }

    fn load_error_banner(&mut self, ui: &mut egui::Ui, p: Palette) {
        let detail: String = self
            .load_error
            .clone()
            .unwrap_or_default()
            .chars()
            .take(240)
            .collect();
        egui::Frame::new()
            .fill(p.danger_soft)
            .stroke(Stroke::new(1.0_f32, p.danger.gamma_multiply(0.3)))
            .corner_radius(CARD_RADIUS)
            .inner_margin(16)
            .show(ui, |ui| {
                ui.label(
                    RichText::new("配置文件无法读取，原文件已保护")
                        .size(13.5)
                        .strong()
                        .color(p.danger),
                );
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(detail).size(12.0).color(p.muted)).wrap());
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("重新读取").clicked() {
                        self.reload_config();
                    }
                });
            });
    }

    fn feel_section(&mut self, ui: &mut egui::Ui, p: Palette) {
        settings_card(ui, p, |ui| {
            let preset_width = 246.0;
            let width = ui.available_width();
            let paired = width >= TUNING_MIN_WIDTH + TUNING_GAP + CHART_MIN_WIDTH;
            let mut selected = self.preset_index().unwrap_or(usize::MAX);
            let heading = |ui: &mut egui::Ui, index: usize| {
                ui.label(RichText::new("滚动手感").size(22.0).strong().color(p.text));
                ui.add_space(4.0);
                let description = PRESETS
                    .get(index)
                    .map_or("自定义 · 当前参数与预设不同", |preset| {
                        preset.2
                    });
                ui.add(
                    egui::Label::new(RichText::new(description).size(13.0).color(p.muted)).wrap(),
                );
            };
            let labels = PRESETS.map(|(_, label, _)| label);
            let changed = if paired {
                ui.horizontal(|ui| {
                    let heading_width = width - preset_width - ui.spacing().item_spacing.x;
                    ui.allocate_ui_with_layout(
                        Vec2::new(heading_width, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(heading_width);
                            heading(ui, selected);
                        },
                    );
                    segmented(ui, p, &labels, &mut selected, preset_width)
                })
                .inner
            } else {
                heading(ui, selected);
                ui.add_space(10.0);
                segmented(ui, p, &labels, &mut selected, preset_width)
            };
            if changed {
                self.preset(selected);
            }
            ui.add_space(14.0);
            row_separator(ui, p);
            ui.add_space(14.0);
            if paired {
                let tuning_width =
                    (width * 0.55).clamp(TUNING_MIN_WIDTH, width - TUNING_GAP - CHART_MIN_WIDTH);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = TUNING_GAP;
                    ui.allocate_ui_with_layout(
                        Vec2::new(tuning_width, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| self.tuning_controls(ui, p),
                    );
                    ui.allocate_ui_with_layout(
                        Vec2::new(width - tuning_width - TUNING_GAP, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| curve_chart(ui, p, &self.draft),
                    );
                });
            } else {
                self.tuning_controls(ui, p);
                ui.add_space(12.0);
                curve_chart(ui, p, &self.draft);
            }
        });
    }

    fn tuning_controls(&mut self, ui: &mut egui::Ui, p: Palette) {
        ui.label(
            RichText::new("基础手感")
                .size(SMALL_SIZE)
                .strong()
                .color(p.muted),
        );
        ui.add_space(5.0);
        slider_row(
            ui,
            p,
            "平滑时长",
            &mut self.draft.smooth_time_ms,
            30.0..=250.0,
            " ms",
            0,
            1.0,
        );
        slider_row(
            ui,
            p,
            "滚动距离",
            &mut self.draft.speed_mul,
            0.25..=3.0,
            " ×",
            2,
            0.01,
        );
        ui.add_space(8.0);
        row_separator(ui, p);
        ui.add_space(5.0);
        setting_row(ui, p, "速度加速", "", |ui| {
            switch(ui, p, &mut self.draft.accel_enabled)
        });
        ui.add_enabled_ui(self.draft.accel_enabled, |ui| {
            slider_row(
                ui,
                p,
                "加速强度",
                &mut self.draft.accel_max_gain,
                1.0..=6.0,
                " ×",
                2,
                0.01,
            );
        });
    }

    fn general_section(&mut self, ui: &mut egui::Ui, p: Palette) {
        section_label(ui, p, "通用");
        settings_card(ui, p, |ui| {
            setting_row(
                ui,
                p,
                "横向滚动",
                "处理左右倾斜滚轮和横向滚轮",
                |ui| switch(ui, p, &mut self.draft.horizontal),
            );
            row_separator(ui, p);
            setting_row(ui, p, "开机自动启动", "", |ui| {
                switch(ui, p, &mut self.draft.autostart)
            });
            row_separator(ui, p);
            setting_row_with_width(ui, p, "外观", "", 240.0, |ui| {
                let mut choice = if self.draft.follow_system {
                    0
                } else if self.draft.dark_mode {
                    2
                } else {
                    1
                };
                let changed = segmented(ui, p, &["跟随系统", "浅色", "深色"], &mut choice, 240.0);
                if changed {
                    self.draft.follow_system = choice == 0;
                    self.draft.dark_mode = choice == 2;
                }
                changed
            });
        });
    }

    fn advanced_section(&mut self, ui: &mut egui::Ui, p: Palette) {
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), egui::Sense::click());
        if response.clicked() || keyboard_activate(ui, &response) {
            self.advanced_open = !self.advanced_open;
        }
        let painter = ui.painter();
        painter.rect_filled(
            rect,
            CARD_RADIUS,
            if response.hovered() {
                p.hover
            } else {
                p.surface
            },
        );
        painter.rect_stroke(
            rect,
            CARD_RADIUS,
            Stroke::new(
                1.0_f32,
                if response.has_focus() {
                    p.accent
                } else {
                    p.hairline
                },
            ),
            egui::StrokeKind::Inside,
        );
        painter.text(
            egui::pos2(rect.left() + 16.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "高级设置",
            FontId::proportional(BODY_SIZE),
            p.text,
        );
        painter.text(
            egui::pos2(rect.right() - 36.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            "输出节奏、方向与排除应用",
            FontId::proportional(SMALL_SIZE),
            p.muted,
        );
        let tip = egui::pos2(rect.right() - 18.0, rect.center().y);
        let stroke = Stroke::new(1.5_f32, p.muted);
        let chevron = if self.advanced_open {
            vec![
                egui::pos2(tip.x - 4.0, tip.y - 2.0),
                egui::pos2(tip.x, tip.y + 2.0),
                egui::pos2(tip.x + 4.0, tip.y - 2.0),
            ]
        } else {
            vec![
                egui::pos2(tip.x - 2.0, tip.y - 4.0),
                egui::pos2(tip.x + 2.0, tip.y),
                egui::pos2(tip.x - 2.0, tip.y + 4.0),
            ]
        };
        painter.add(egui::Shape::line(chevron, stroke));
        if !self.advanced_open {
            return;
        }

        ui.add_space(12.0);
        section_label(ui, p, "输出节奏");
        settings_card(ui, p, |ui| {
            slider_row(
                ui,
                p,
                "最小间隔",
                &mut self.draft.min_interval_ms,
                1..=32,
                " ms",
                0,
                1.0,
            );
            slider_row(
                ui,
                p,
                "最小增量",
                &mut self.draft.min_delta,
                1..=120,
                "",
                0,
                1.0,
            );
            let mut notches = self.draft.max_pending_units / 120.0;
            if slider_row(ui, p, "最大积压", &mut notches, 1.0..=50.0, " 格", 0, 0.1) {
                self.draft.max_pending_units = notches * 120.0;
            }
            slider_row(
                ui,
                p,
                "尾巴时长",
                &mut self.draft.max_tail_ms,
                50..=1500,
                " ms",
                0,
                5.0,
            );
        });
        ui.add_space(GROUP_GAP);
        section_label(ui, p, "方向与保护");
        settings_card(ui, p, |ui| {
            setting_row(
                ui,
                p,
                "反转纵向",
                "向上滚轮时内容向下移动",
                |ui| switch(ui, p, &mut self.draft.invert_y),
            );
            row_separator(ui, p);
            setting_row(ui, p, "反转横向", "", |ui| {
                switch(ui, p, &mut self.draft.invert_x)
            });
            setting_row(
                ui,
                p,
                "放行精细输入",
                "非整格的细增量交给应用原生处理，避免触控板被二次平滑",
                |ui| switch(ui, p, &mut self.draft.bypass_fine_input),
            );
        });
        ui.add_space(GROUP_GAP);
        section_label(ui, p, "排除应用");
        settings_card(ui, p, |ui| {
            egui::Frame::new()
                .fill(p.surface)
                .corner_radius(8)
                .stroke(Stroke::new(1.0_f32, p.hairline))
                .inner_margin(10)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.exclusions)
                            .desired_rows(4)
                            .desired_width(f32::INFINITY)
                            .frame(false)
                            .hint_text("每行一个，例如 game.exe"),
                    );
                });
            ui.add_space(4.0);
            let count = parse_exclusions(&self.exclusions).map_or(0, |list| list.len());
            ui.label(
                RichText::new(format!(
                    "{count} / {MAX_EXCLUSIONS} 个 · 可执行文件名或绝对路径，不支持通配符"
                ))
                .size(12.0)
                .color(if count > MAX_EXCLUSIONS {
                    p.danger
                } else {
                    p.muted
                }),
            );
            if !self.draft.per_app.is_empty() {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("逐应用配置（只读，可在 config.json 中编辑）")
                        .size(12.0)
                        .color(p.muted),
                );
                for (name, app) in &self.draft.per_app {
                    let state = if app.enabled { "启用" } else { "停用" };
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{name} · {state} · 间隔 {} ms · 最小增量 {}",
                                app.min_interval_ms, app.min_delta
                            ))
                            .size(SMALL_SIZE)
                            .color(p.muted),
                        )
                        .wrap(),
                    );
                }
            }
        });
    }

    fn start_update_check(&mut self, ctx: &egui::Context) {
        self.start_update_check_with(ctx, update::is_configured(), update::check);
    }

    fn start_update_check_with(
        &mut self,
        ctx: &egui::Context,
        configured: bool,
        check: impl FnOnce() -> Result<CheckOutcome, UpdateError> + Send + 'static,
    ) {
        if !configured || self.update_pending.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let ctx = ctx.clone();
        self.update_result = None;
        self.update_pending = Some(receiver);
        // Dropping the JoinHandle detaches the bounded worker. The UI never
        // joins it, and a dropped receiver makes a late result harmless.
        if std::thread::Builder::new()
            .name("winmoos-update-check".into())
            .spawn(move || {
                let result = check();
                let _ = sender.send(result);
                ctx.request_repaint();
            })
            .is_err()
        {
            self.update_pending = None;
            self.update_result = Some(Err(UpdateError::WorkerUnavailable));
        }
    }

    fn poll_update_check(&mut self) {
        let Some(receiver) = &self.update_pending else {
            return;
        };
        match receiver.try_recv() {
            Ok(result) => {
                self.update_pending = None;
                self.update_result = Some(result);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.update_pending = None;
                self.update_result = Some(Err(UpdateError::WorkerUnavailable));
            }
        }
    }

    fn version_section(&mut self, ui: &mut egui::Ui, p: Palette) {
        row_separator(ui, p);
        ui.add_space(4.0);
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 0))
            .show(ui, |ui| {
                let configured = update::is_configured();
                let checking = self.update_pending.is_some();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("版本与更新").size(13.0).color(p.text));
                    ui.label(
                        RichText::new(format!("v{}", update::CURRENT_VERSION))
                            .size(SMALL_SIZE)
                            .color(p.muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                configured && !checking,
                                egui::Button::new(if checking {
                                    "正在检查…"
                                } else {
                                    "检查更新"
                                }),
                            )
                            .clicked()
                        {
                            self.start_update_check(ui.ctx());
                        }
                    });
                });
                let (message, color) = if !configured {
                    (
                        "此构建尚未配置官方更新仓库，不会发送网络请求".to_owned(),
                        p.muted,
                    )
                } else if self.update_pending.is_some() {
                    ("正在向 GitHub 查询最新正式稳定版…".to_owned(), p.muted)
                } else {
                    match &self.update_result {
                        Some(Ok(CheckOutcome::Available(release))) => (
                            format!("发现新版本 {}，可手动前往官方发布页", release.version),
                            p.accent,
                        ),
                        Some(Ok(CheckOutcome::UpToDate { latest })) => (
                            format!("未发现更高的正式稳定版（最新正式版 {latest}）"),
                            p.muted,
                        ),
                        Some(Ok(CheckOutcome::NoStableRelease)) => (
                            "尚无可用的公开正式稳定版（或仓库暂不可访问）".to_owned(),
                            p.muted,
                        ),
                        Some(Ok(CheckOutcome::NotConfigured)) => (
                            "此构建尚未配置官方更新仓库，不会发送网络请求".to_owned(),
                            p.muted,
                        ),
                        Some(Err(error)) => (format!("检查更新失败：{error}"), p.danger),
                        None => (
                            "仅点击时联网检查正式稳定版；不会自动下载或安装".to_owned(),
                            p.muted,
                        ),
                    }
                };
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(RichText::new(message).size(SMALL_SIZE).color(color)).wrap(),
                );
                if configured {
                    ui.horizontal(|ui| {
                        // egui opens these only after a separate, explicit link click.
                        ui.hyperlink_to(
                            "项目主页",
                            format!("https://github.com/{}", update::GITHUB_REPOSITORY),
                        );
                        if let Some(Ok(CheckOutcome::Available(release))) = &self.update_result {
                            ui.hyperlink_to("打开官方发布页", &release.page_url);
                        }
                    });
                }
            });
    }

    fn column(&mut self, ui: &mut egui::Ui, p: Palette) {
        if self.load_error.is_some() {
            self.load_error_banner(ui, p);
            ui.add_space(GROUP_GAP);
        }
        self.feel_section(ui, p);
        ui.add_space(GROUP_GAP);
        self.general_section(ui, p);
        ui.add_space(GROUP_GAP);
        self.advanced_section(ui, p);
        ui.add_space(GROUP_GAP);
        self.version_section(ui, p);
    }

    fn footer(&mut self, ctx: &egui::Context, p: Palette) -> egui::Rect {
        egui::TopBottomPanel::bottom("footer")
            .resizable(false)
            .exact_height(60.0)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .inner_margin(egui::Margin::symmetric(24, 12)),
            )
            .show(ctx, |ui| {
                content_column(ui, |ui| {
                    let rect = ui.max_rect();
                    ui.painter().hline(
                        rect.x_range(),
                        rect.top() - 12.0,
                        Stroke::new(1.0_f32, p.hairline),
                    );
                    ui.horizontal(|ui| {
                        let status_width = (ui.available_width() - 220.0).max(0.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(status_width, 36.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.set_width(status_width);
                                let (text, color) = self.footer_text(p);
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let (rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                                ui.painter().circle_stroke(
                                    rect.center(),
                                    3.0,
                                    Stroke::new(1.5_f32, color),
                                );
                                ui.add(
                                    egui::Label::new(RichText::new(text).size(13.0).color(color))
                                        .truncate(),
                                );
                            },
                        )
                        .response
                        .on_hover_text(self.footer_text(p).0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let ready = self.is_dirty() && self.load_error.is_none();
                            let apply = egui::Button::new(
                                RichText::new("应用设置")
                                    .size(BODY_SIZE)
                                    .strong()
                                    .color(if ready { p.on_accent } else { p.muted }),
                            )
                            .fill(if ready { p.accent } else { p.bg })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if ready { p.accent } else { p.hairline },
                            ))
                            .corner_radius(CONTROL_RADIUS)
                            .min_size(Vec2::new(106.0, 36.0));
                            if ui.add_enabled(ready, apply).clicked() {
                                self.apply();
                            }
                            let reset = egui::Button::new(RichText::new("恢复默认").size(13.0))
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE)
                                .min_size(Vec2::new(84.0, 36.0));
                            let response = ui.add(reset);
                            if response.hovered() || response.has_focus() {
                                ui.painter().rect_stroke(
                                    response.rect,
                                    CONTROL_RADIUS,
                                    Stroke::new(
                                        1.0_f32,
                                        if response.has_focus() {
                                            p.accent
                                        } else {
                                            p.hairline
                                        },
                                    ),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            if response.clicked() {
                                self.restore_defaults();
                            }
                        });
                    });
                });
            })
            .response
            .rect
    }

    fn show(&mut self, ctx: &egui::Context) -> WindowLayout {
        self.apply_theme(ctx);
        let p = Palette::new(self.resolved_dark());
        let footer = self.footer(ctx, p);
        let header = egui::TopBottomPanel::top("header")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(p.bg)
                    .inner_margin(egui::Margin::symmetric(24, 12)),
            )
            .show(ctx, |ui| {
                content_column(ui, |ui| self.header(ui, p));
            })
            .response
            .rect;
        let body = egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin {
                left: 24,
                right: 24,
                top: 8,
                bottom: 12,
            }))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("settings_body")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        content_column(ui, |ui| self.column(ui, p));
                    })
            })
            .inner;
        WindowLayout {
            header,
            footer,
            body: body.inner_rect,
            scroll_offset: body.state.offset.y,
        }
    }
}

impl eframe::App for SettingsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_update_check();
        if self.update_pending.is_some() {
            // Only poll the local channel while a user-started job is alive;
            // also recover if a worker exits without sending its result.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.show(ctx);
    }
}

#[cfg_attr(not(test), allow(dead_code))]
struct WindowLayout {
    header: egui::Rect,
    footer: egui::Rect,
    body: egui::Rect,
    scroll_offset: f32,
}

fn content_column<R>(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let width = ui.available_width().min(COLUMN_WIDTH);
    let pad = ((ui.available_width() - width) / 2.0).max(0.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(pad);
        ui.allocate_ui_with_layout(
            Vec2::new(width, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.x = 10.0;
                content(ui)
            },
        )
        .inner
    })
    .inner
}

fn settings_card<R>(
    ui: &mut egui::Ui,
    p: Palette,
    content: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.hairline))
        .corner_radius(CARD_RADIUS)
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui)
        })
}

fn section_label(ui: &mut egui::Ui, p: Palette, text: &str) {
    ui.label(RichText::new(text).size(SMALL_SIZE).strong().color(p.muted));
    ui.add_space(8.0);
}

fn row_separator(ui: &mut egui::Ui, p: Palette) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0_f32, p.hairline),
    );
}

fn keyboard_activate(ui: &egui::Ui, response: &egui::Response) -> bool {
    response.has_focus()
        && ui.input(|input| {
            input.key_pressed(egui::Key::Space) || input.key_pressed(egui::Key::Enter)
        })
}

/// Compact paint, full-height hit target; Tab then Space/Enter also works.
fn switch(ui: &mut egui::Ui, p: Palette, value: &mut bool) -> bool {
    let response = switch_control(ui, p, value);
    response.changed()
}

fn switch_control(ui: &mut egui::Ui, p: Palette, value: &mut bool) -> egui::Response {
    let (hit_rect, mut response) =
        ui.allocate_exact_size(Vec2::new(36.0, CONTROL_HEIGHT), egui::Sense::click());
    if response.clicked() || keyboard_activate(ui, &response) {
        *value = !*value;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *value, "")
    });
    let rect = egui::Rect::from_center_size(hit_rect.center(), Vec2::new(34.0, 20.0));
    let progress = ui.ctx().animate_bool(response.id, *value);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        10,
        if *value {
            p.accent
        } else if response.hovered() {
            p.muted
        } else {
            p.track
        },
    );
    if response.has_focus() {
        painter.rect_stroke(
            rect.expand(3.0),
            13,
            Stroke::new(1.5_f32, p.accent),
            egui::StrokeKind::Outside,
        );
    }
    let x = egui::emath::lerp(rect.left() + 10.0..=rect.right() - 10.0, progress);
    let knob = if *value { p.on_accent } else { Color32::WHITE };
    painter.circle_filled(egui::pos2(x, rect.center().y), 7.0, knob);
    response
}

/// A compact segmented control. `selected == usize::MAX` means none.
fn segmented(
    ui: &mut egui::Ui,
    p: Palette,
    labels: &[&str],
    selected: &mut usize,
    width: f32,
) -> bool {
    let mut changed = false;
    let width = width.min(ui.available_width());
    egui::Frame::new()
        .fill(p.bg)
        .corner_radius(CONTROL_RADIUS + 2)
        .inner_margin(3)
        .show(ui, |ui| {
            let gap = 3.0;
            let segment_width =
                (width - 6.0 - gap * (labels.len() as f32 - 1.0)) / labels.len() as f32;
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (index, label) in labels.iter().enumerate() {
                    let active = *selected == index;
                    let button =
                        egui::Button::new(RichText::new(*label).size(13.0).color(if active {
                            p.accent
                        } else {
                            p.muted
                        }))
                        .fill(if active {
                            p.accent_soft
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if active {
                                p.accent.gamma_multiply(0.35)
                            } else {
                                Color32::TRANSPARENT
                            },
                        ))
                        .corner_radius(CONTROL_RADIUS);
                    let response = ui.add_sized(Vec2::new(segment_width, CONTROL_HEIGHT), button);
                    if response.hovered() || response.has_focus() {
                        ui.painter().rect_stroke(
                            response.rect,
                            CONTROL_RADIUS,
                            Stroke::new(
                                1.0_f32,
                                if response.has_focus() {
                                    p.accent
                                } else {
                                    p.hairline
                                },
                            ),
                            egui::StrokeKind::Inside,
                        );
                    }
                    if response.clicked() {
                        *selected = index;
                        changed = true;
                    }
                }
            });
        });
    changed
}

fn setting_row(
    ui: &mut egui::Ui,
    p: Palette,
    label: &str,
    hint: &str,
    control: impl FnOnce(&mut egui::Ui) -> bool,
) -> bool {
    setting_row_with_width(ui, p, label, hint, 36.0, control)
}

fn setting_row_with_width(
    ui: &mut egui::Ui,
    p: Palette,
    label: &str,
    hint: &str,
    control_width: f32,
    control: impl FnOnce(&mut egui::Ui) -> bool,
) -> bool {
    let label_width = (ui.available_width() - control_width - ui.spacing().item_spacing.x).max(0.0);
    let label_height = ui
        .painter()
        .layout(
            label.to_owned(),
            FontId::proportional(BODY_SIZE),
            p.text,
            label_width,
        )
        .size()
        .y;
    let hint_height = if hint.is_empty() {
        0.0
    } else {
        3.0 + ui
            .painter()
            .layout(
                hint.to_owned(),
                FontId::proportional(SMALL_SIZE),
                p.muted,
                label_width,
            )
            .size()
            .y
    };
    let text_height = label_height + hint_height;
    let row_height = ROW_HEIGHT.max(text_height + 12.0);
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(label_width, row_height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(label_width);
                ui.add_space((row_height - text_height) / 2.0);
                ui.add(egui::Label::new(RichText::new(label).size(BODY_SIZE).color(p.text)).wrap());
                if !hint.is_empty() {
                    ui.add_space(3.0);
                    ui.add(
                        egui::Label::new(RichText::new(hint).size(SMALL_SIZE).color(p.muted))
                            .wrap(),
                    );
                }
                ui.add_space((row_height - text_height) / 2.0);
            },
        );
        ui.allocate_ui_with_layout(
            Vec2::new(control_width, row_height),
            egui::Layout::right_to_left(egui::Align::Center),
            control,
        )
        .inner
    })
    .inner
}

// The three trailing arguments are the number's suffix, decimals and drag
// speed; keeping them separate reads better at the call sites than a wrapper.
#[allow(clippy::too_many_arguments)]
fn slider_row<V: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    p: Palette,
    label: &str,
    value: &mut V,
    range: std::ops::RangeInclusive<V>,
    suffix: &str,
    decimals: usize,
    speed: f64,
) -> bool {
    let mut changed = false;
    let (label_width, value_width) = if ui.available_width() < 390.0 {
        (72.0, 70.0)
    } else {
        (LABEL_WIDTH, VALUE_WIDTH)
    };
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(label_width, ROW_HEIGHT),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_width(label_width);
                ui.label(RichText::new(label).size(BODY_SIZE).color(p.text));
            },
        );
        ui.spacing_mut().slider_width =
            (ui.available_width() - value_width - ui.spacing().item_spacing.x).max(80.0);
        changed |= tuning_slider(ui, p, value, range.clone()).changed();
        // Out-of-range values from a hand-edited config are shown, not clamped.
        let number = egui::DragValue::new(value)
            .speed(speed)
            .suffix(suffix)
            .fixed_decimals(decimals)
            .range(range)
            .clamp_existing_to_range(false);
        changed |= ui
            .add_sized(Vec2::new(value_width, CONTROL_HEIGHT), number)
            .changed();
    });
    changed
}

fn tuning_slider<V: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    p: Palette,
    value: &mut V,
    range: std::ops::RangeInclusive<V>,
) -> egui::Response {
    let min = range.start().to_f64();
    let max = range.end().to_f64();
    // Keep egui's numeric, pointer and keyboard behavior, but paint a smaller
    // handle without shrinking the slider's full-height interaction rectangle.
    let response = ui
        .scope(|ui| {
            ui.set_opacity(0.0);
            ui.add(
                egui::Slider::new(value, range)
                    .show_value(false)
                    .clamping(egui::SliderClamping::Edits),
            )
        })
        .inner;
    let rect = response.rect;
    let rail = egui::Rect::from_center_size(
        rect.center(),
        Vec2::new(rect.width() - rect.height() * 0.8, 3.0),
    );
    let fraction = ((value.to_f64() - min) / (max - min)).clamp(0.0, 1.0) as f32;
    let center = egui::pos2(egui::lerp(rail.x_range(), fraction), rail.center().y);
    let painter = ui.painter();
    painter.rect_filled(rail, 2, p.track);
    painter.rect_filled(
        egui::Rect::from_min_max(rail.min, egui::pos2(center.x, rail.bottom())),
        2,
        p.accent,
    );
    if response.hovered() || response.dragged() || response.has_focus() {
        painter.circle_filled(center, 10.0, p.accent_soft);
    }
    painter.circle_filled(center, 6.0, p.surface);
    painter.circle_stroke(center, 6.0, Stroke::new(2.0_f32, p.accent));
    if response.has_focus() {
        painter.rect_stroke(
            rect.expand(1.0),
            CONTROL_RADIUS,
            Stroke::new(1.0_f32, p.accent),
            egui::StrokeKind::Outside,
        );
    }
    response
}

fn paint_mark(ui: &egui::Ui, rect: egui::Rect) {
    let id = egui::Id::new("brand_texture");
    let texture = ui
        .ctx()
        .data_mut(|data| data.get_temp::<egui::TextureHandle>(id))
        .unwrap_or_else(|| {
            let image = egui::ColorImage::from_rgba_unmultiplied([80, 80], &brand::icon_rgba(80));
            let texture =
                ui.ctx()
                    .load_texture("winMoos mark", image, egui::TextureOptions::LINEAR);
            ui.ctx()
                .data_mut(|data| data.insert_temp(id, texture.clone()));
            texture
        });
    ui.painter().image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

/// Preview the acceleration multiplier alone, not the base scroll distance.
fn curve_chart(ui: &mut egui::Ui, p: Palette, config: &Config) {
    egui::Frame::new()
        .fill(p.plot_bg)
        .corner_radius(CARD_RADIUS - 2)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("加速曲线")
                        .size(BODY_SIZE)
                        .strong()
                        .color(p.text),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (text, color) = if config.accel_enabled {
                        ("参数预览", p.accent)
                    } else {
                        ("已关闭 · 固定 1×", p.muted)
                    };
                    ui.label(RichText::new(text).size(SMALL_SIZE).color(color));
                });
            });
            ui.add_space(8.0);
            ui.label(RichText::new("加速倍率").size(11.0).color(p.muted));
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 88.0), egui::Sense::hover());
            let plot = egui::Rect::from_min_max(
                egui::pos2(rect.left() + 36.0, rect.top() + 10.0),
                egui::pos2(rect.right() - 12.0, rect.bottom() - 20.0),
            );
            let painter = ui.painter();
            let font = FontId::proportional(11.0);
            let grid = Stroke::new(1.0_f32, p.hairline);
            let top = config.accel_max_gain.clamp(1.1, 20.0);
            let max_rate = (config.accel_max_rate.clamp(0.0, 2000.0) / 10.0)
                .ceil()
                .max(3.0)
                * 10.0;
            for fraction in [0.0, 0.5, 1.0] {
                let y = egui::lerp(plot.y_range(), fraction);
                painter.hline(plot.x_range(), y, grid);
                let x = egui::lerp(plot.x_range(), fraction);
                painter.vline(x, plot.y_range(), grid);
                painter.text(
                    egui::pos2(x, plot.bottom() + 6.0),
                    egui::Align2::CENTER_TOP,
                    format!("{:.0}", max_rate * f64::from(fraction)),
                    font.clone(),
                    p.muted,
                );
            }
            for (y, label) in [
                (plot.bottom(), "1×".to_owned()),
                (plot.top(), format!("{top:.1}×")),
            ] {
                painter.text(
                    egui::pos2(rect.left(), y),
                    egui::Align2::LEFT_CENTER,
                    label,
                    font.clone(),
                    p.muted,
                );
            }
            let points: Vec<egui::Pos2> = (0..=60)
                .map(|step| {
                    let fraction = f64::from(step) / 60.0;
                    let gain = engine::gain_for(max_rate * fraction, config);
                    let y = ((gain - 1.0) / (top - 1.0)).clamp(0.0, 1.0) as f32;
                    egui::pos2(
                        egui::lerp(plot.x_range(), fraction as f32),
                        plot.bottom() - plot.height() * y,
                    )
                })
                .collect();
            let color = if config.accel_enabled {
                p.accent
            } else {
                p.muted
            };
            if config.accel_enabled {
                let mut fill = egui::Mesh::default();
                for (index, point) in points.iter().enumerate() {
                    fill.colored_vertex(*point, p.plot_fill);
                    fill.colored_vertex(egui::pos2(point.x, plot.bottom()), Color32::TRANSPARENT);
                    let i = index as u32 * 2;
                    if i > 0 {
                        fill.add_triangle(i - 2, i - 1, i);
                        fill.add_triangle(i, i - 1, i + 1);
                    }
                }
                painter.add(egui::Shape::mesh(fill));
            }
            let end = points.last().copied();
            painter.add(egui::Shape::line(points, Stroke::new(2.0_f32, color)));
            if let Some(end) = end {
                painter.circle_filled(end, 4.0, p.plot_bg);
                painter.circle_stroke(end, 3.0, Stroke::new(1.5_f32, color));
            }
            ui.add_space(5.0);
            ui.label(RichText::new("滚轮速度（格/秒）").size(11.0).color(p.muted));
        });
}

fn parse_exclusions(text: &str) -> Result<Vec<String>, String> {
    if text.len() > MAX_EXCLUSION_BYTES {
        return Err("排除清单过长，最多允许 64 KiB 文本。".into());
    }
    let mut entries = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (index, line) in text.lines().enumerate() {
        let item = line.trim();
        if item.is_empty() {
            continue;
        }
        if item.chars().count() > MAX_EXCLUSION_CHARS || item.chars().any(char::is_control) {
            return Err(format!(
                "排除清单第 {} 行无效：每项最多 {} 字符，且不可包含控制字符。",
                index + 1,
                MAX_EXCLUSION_CHARS
            ));
        }
        if seen.insert(item.to_lowercase()) {
            entries.push(item.to_owned());
        }
        if entries.len() > MAX_EXCLUSIONS {
            return Err(format!("排除清单最多允许 {} 个不同应用。", MAX_EXCLUSIONS));
        }
    }
    Ok(entries)
}

fn install_chinese_font(ctx: &egui::Context) -> bool {
    const MAX_FONT_BYTES: u64 = 32 * 1024 * 1024;
    for path in [r"C:\Windows\Fonts\msyh.ttc", r"C:\Windows\Fonts\simhei.ttf"] {
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let Ok(metadata) = file.metadata() else {
            continue;
        };
        if metadata.len() == 0 || metadata.len() > MAX_FONT_BYTES {
            continue;
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        if file
            .take(MAX_FONT_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.is_empty()
            || bytes.len() as u64 > MAX_FONT_BYTES
        {
            continue;
        }
        let mut fonts = egui::FontDefinitions::default();
        let name = "windows_chinese".to_owned();
        fonts
            .font_data
            .insert(name.clone(), egui::FontData::from_owned(bytes).into());
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, name.clone());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .push(name);
        ctx.set_fonts(fonts);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> SettingsApp {
        SettingsApp {
            draft: Config::default(),
            saved: Config::default(),
            exclusions: String::new(),
            advanced_open: false,
            load_error: None,
            notice: None,
            connected: false,
            stats: None,
            font_available: true,
            applied_dark: None,
            update_pending: None,
            update_result: None,
        }
    }

    #[test]
    fn update_checks_start_idle_and_unconfigured_clicks_do_nothing() {
        let mut app = app();
        assert!(app.update_pending.is_none() && app.update_result.is_none());
        app.start_update_check_with(&egui::Context::default(), false, || {
            panic!("an unconfigured build must not start a worker")
        });
        assert!(app.update_pending.is_none() && app.update_result.is_none());
        assert!(!app.is_dirty());
    }

    #[test]
    fn update_check_is_single_flight_and_results_do_not_replace_settings_notice() {
        let mut app = app();
        app.notice = Some(Notice {
            kind: NoticeKind::Info,
            text: "keep this notice".into(),
        });
        let (sender, receiver) = mpsc::sync_channel(1);
        app.update_pending = Some(receiver);
        app.start_update_check_with(&egui::Context::default(), true, || {
            panic!("a pending check must prevent a second worker")
        });
        app.poll_update_check();
        assert!(app.update_pending.is_some());
        sender.send(Err(UpdateError::Timeout)).unwrap();
        app.poll_update_check();
        assert!(app.update_pending.is_none());
        assert_eq!(app.update_result, Some(Err(UpdateError::Timeout)));
        assert_eq!(app.notice.as_ref().unwrap().text, "keep this notice");
        assert!(!app.is_dirty());
        assert_eq!(app.draft, Config::default());
    }

    #[test]
    fn disconnected_update_worker_recovers_and_closed_window_discards_late_result() {
        let mut app = app();
        let (sender, receiver) = mpsc::sync_channel(1);
        app.update_pending = Some(receiver);
        drop(sender);
        app.poll_update_check();
        assert!(app.update_pending.is_none());
        assert_eq!(app.update_result, Some(Err(UpdateError::WorkerUnavailable)));
        let (sender, receiver) = mpsc::sync_channel(1);
        app.update_pending = Some(receiver);
        drop(app);
        assert!(sender.send(Ok(CheckOutcome::NoStableRelease)).is_err());
    }

    #[test]
    fn background_check_returns_a_message_without_touching_config() {
        let mut app = app();
        app.start_update_check_with(&egui::Context::default(), true, || {
            Ok(CheckOutcome::NoStableRelease)
        });
        let receiver = app.update_pending.take().expect("worker started");
        assert_eq!(
            receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            Ok(CheckOutcome::NoStableRelease)
        );
        assert_eq!(app.draft, Config::default());
        assert!(!app.is_dirty());
    }

    #[test]
    fn version_section_renders_offline_at_supported_widths_in_both_themes() {
        fn collect_text(shape: &egui::epaint::Shape, texts: &mut Vec<String>) {
            match shape {
                egui::epaint::Shape::Text(text) => texts.push(text.galley.text().to_owned()),
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect_text(shape, texts);
                    }
                }
                _ => {}
            }
        }

        for width in [640.0, 720.0] {
            for dark in [false, true] {
                let ctx = egui::Context::default();
                let mut app = app();
                app.draft.follow_system = false;
                app.draft.dark_mode = dark;
                app.notice = Some(Notice {
                    kind: NoticeKind::Info,
                    text: "settings notice must survive rendering".into(),
                });
                let draft_before = app.draft.clone();
                let saved_before = app.saved.clone();
                let exclusions_before = app.exclusions.clone();
                let dirty_before = app.is_dirty();
                app.apply_theme(&ctx);

                // No native window, backend, font-file lookup or pointer/key
                // events: exercise the real section in two ordinary UI frames.
                for _ in 0..2 {
                    let output = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                Vec2::new(width, 800.0),
                            )),
                            ..Default::default()
                        },
                        |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| {
                                app.version_section(ui, Palette::new(dark));
                            });
                        },
                    );
                    let mut texts = Vec::new();
                    for shape in &output.shapes {
                        collect_text(&shape.shape, &mut texts);
                    }
                    let rendered = texts.join("\n");
                    assert!(
                        rendered.contains("版本与更新"),
                        "{width}, dark={dark}: {rendered}"
                    );
                    assert!(rendered.contains(&format!("v{}", update::CURRENT_VERSION)));
                    assert!(rendered.contains("检查更新"));
                    if !update::is_configured() {
                        assert!(rendered.contains("此构建尚未配置官方更新仓库，不会发送网络请求"));
                        assert!(!rendered.contains("项目主页"));
                    } else {
                        // Keep the test offline when release CI supplies a
                        // repository too; configured builds must stay idle.
                        assert!(rendered.contains("仅点击时联网检查正式稳定版"));
                        assert!(rendered.contains("项目主页"));
                    }
                    assert!(!output
                        .platform_output
                        .commands
                        .iter()
                        .any(|command| { matches!(command, egui::OutputCommand::OpenUrl(_)) }));
                    assert_eq!(ctx.style().visuals.dark_mode, dark);
                    assert!(
                        app.update_pending.is_none(),
                        "rendering must not start a request"
                    );
                    assert!(app.update_result.is_none());
                    assert_eq!(app.draft, draft_before);
                    assert_eq!(app.saved, saved_before);
                    assert_eq!(app.exclusions, exclusions_before);
                    assert_eq!(app.is_dirty(), dirty_before);
                    let notice = app.notice.as_ref().expect("notice preserved");
                    assert!(notice.kind == NoticeKind::Info);
                    assert_eq!(notice.text, "settings notice must survive rendering");
                }
            }
        }
    }

    #[test]
    fn advanced_row_opens_and_closes_with_pointer_input() {
        let ctx = egui::Context::default();
        let mut app = app();
        let position = egui::pos2(30.0, 24.0);
        let mut frame = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::new(720.0, 800.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        app.advanced_section(ui, Palette::new(false));
                    });
                },
            );
            app.advanced_open
        };
        assert!(!frame(vec![]));
        for expected in [true, false] {
            frame(vec![
                egui::Event::PointerMoved(position),
                egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
            assert_eq!(
                frame(vec![egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }]),
                expected
            );
        }
    }

    #[test]
    fn theme_switch_selects_the_matching_style() {
        let ctx = egui::Context::default();
        ctx.set_theme(egui::Theme::Light);
        let mut app = app();
        app.draft.follow_system = false;
        app.draft.dark_mode = true;
        app.apply_theme(&ctx);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        assert!(ctx.style().visuals.dark_mode);
        assert_eq!(
            ctx.style().visuals.override_text_color,
            Some(Palette::new(true).text)
        );
        app.draft.dark_mode = false;
        app.apply_theme(&ctx);
        assert_eq!(ctx.theme(), egui::Theme::Light);
        assert!(!ctx.style().visuals.dark_mode);
    }

    #[test]
    fn follow_system_wins_over_the_manual_choice() {
        let mut app = app();
        app.draft.follow_system = true;
        app.draft.dark_mode = true;
        assert_eq!(app.resolved_dark(), system_prefers_dark());
        app.draft.follow_system = false;
        assert!(app.resolved_dark());
        assert!(prefers_dark(Some(0)));
        assert!(!prefers_dark(Some(1)));
        assert!(!prefers_dark(None));
    }

    #[test]
    fn presets_keep_the_users_own_settings() {
        let mut app = app();
        app.draft.enabled = true;
        app.draft.dark_mode = true;
        app.draft.horizontal = false;
        app.draft.excluded_apps.push("example.exe".into());
        app.draft
            .per_app
            .insert("legacy.exe".into(), Default::default());
        app.preset(2);
        assert!(app.draft.enabled && app.draft.dark_mode && !app.draft.horizontal);
        assert_eq!(app.draft.excluded_apps, ["example.exe"]);
        assert!(app.draft.per_app.contains_key("legacy.exe"));
        assert_eq!(app.preset_index(), Some(2));
        app.draft.smooth_time_ms += 1.0;
        assert_eq!(app.preset_index(), None);
    }

    #[test]
    fn restore_defaults_never_touches_enable_or_compatibility() {
        let mut app = app();
        app.draft.enabled = true;
        app.draft.autostart = true;
        app.draft.invert_y = true;
        app.draft.excluded_apps.push("game.exe".into());
        app.preset(2);
        app.restore_defaults();
        assert!(app.draft.enabled && app.draft.autostart && app.draft.invert_y);
        assert_eq!(app.draft.excluded_apps, ["game.exe"]);
        assert!(same_tuning(&app.draft, &Config::default()));
    }

    #[test]
    fn exclusions_are_trimmed_and_deduplicated() {
        assert_eq!(
            parse_exclusions(" app.exe\nAPP.EXE\n\nother.exe ").unwrap(),
            ["app.exe", "other.exe"]
        );
    }

    #[test]
    fn exclusions_have_hard_size_limits() {
        assert!(parse_exclusions(&"a".repeat(MAX_EXCLUSION_BYTES + 1)).is_err());
        assert!(parse_exclusions(&"a".repeat(MAX_EXCLUSION_CHARS + 1)).is_err());
        let many = (0..129)
            .map(|i| format!("app{i}.exe"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(parse_exclusions(&many).is_err());
    }

    #[test]
    fn unsaved_state_covers_the_exclusion_editor() {
        let mut app = app();
        assert!(!app.is_dirty());
        app.exclusions.push_str("game.exe\n");
        assert!(app.is_dirty());
        app.exclusions.clear();
        app.draft.speed_mul = 1.2;
        assert!(app.is_dirty());
    }

    fn regression_input(
        ctx: &egui::Context,
        size: Vec2,
        events: Vec<egui::Event>,
    ) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: Some(ctx.input(|input| input.time) + 1.0 / 60.0),
            focused: true,
            events,
            ..Default::default()
        }
    }

    fn regression_key(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn regression_window_frame(
        ctx: &egui::Context,
        app: &mut SettingsApp,
        size: Vec2,
        events: Vec<egui::Event>,
    ) -> WindowLayout {
        let mut layout = None;
        let output = ctx.run(regression_input(ctx, size, events), |ctx| {
            layout = Some(app.show(ctx));
        });
        assert!(
            !output
                .platform_output
                .commands
                .iter()
                .any(|command| { matches!(command, egui::OutputCommand::OpenUrl(_)) }),
            "rendering must not open a browser"
        );
        layout.expect("window rendered")
    }

    fn regression_widget_frame<R>(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        mut draw: impl FnMut(&mut egui::Ui) -> R,
    ) -> R {
        let mut result = None;
        let _ = ctx.run(
            regression_input(ctx, Vec2::new(640.0, 600.0), events),
            |ctx| {
                result = Some(egui::CentralPanel::default().show(ctx, |ui| draw(ui)).inner);
            },
        );
        result.expect("widgets rendered")
    }

    fn regression_rect_close(actual: egui::Rect, expected: egui::Rect) {
        assert!(
            (actual.min - expected.min).length() <= 1.0,
            "{actual:?} != {expected:?}"
        );
        assert!(
            (actual.max - expected.max).length() <= 1.0,
            "{actual:?} != {expected:?}"
        );
    }

    #[test]
    fn full_window_geometry_and_rendering_are_offline_and_non_mutating() {
        for size in [Vec2::new(640.0, 600.0), Vec2::new(720.0, 800.0)] {
            for dark in [false, true] {
                for advanced_open in [false, true] {
                    let ctx = egui::Context::default();
                    let mut app = app();
                    app.draft.follow_system = false;
                    app.draft.dark_mode = dark;
                    // Rendering must not clamp hand-edited values to the narrower UI ranges.
                    app.draft.smooth_time_ms = 300.0;
                    app.draft.speed_mul = 4.0;
                    app.draft.accel_enabled = false;
                    app.advanced_open = advanced_open;
                    app.exclusions = " game.exe\nGAME.EXE\neditor.exe\n".into();
                    app.notice = Some(Notice {
                        kind: NoticeKind::Error,
                        text: "A long settings notice must not push the action buttons outside the footer. ".repeat(4),
                    });
                    app.update_result = Some(Err(UpdateError::Timeout));
                    let draft = app.draft.clone();
                    let saved = app.saved.clone();
                    let exclusions = app.exclusions.clone();
                    let dirty = app.is_dirty();
                    let notice = app.notice.as_ref().unwrap().text.clone();
                    let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                    for _ in 0..3 {
                        let layout = regression_window_frame(&ctx, &mut app, size, vec![]);
                        for rect in [layout.header, layout.footer, layout.body] {
                            assert!(
                                rect.is_finite() && rect.width() > 0.0 && rect.height() > 0.0,
                                "size={size:?}, dark={dark}, advanced={advanced_open}: {rect:?}"
                            );
                            assert!(
                                viewport.expand(1.0).contains_rect(rect),
                                "{rect:?} outside {viewport:?}"
                            );
                        }
                        assert!(layout.header.bottom() <= layout.body.top() + 1.0);
                        assert!(layout.body.bottom() <= layout.footer.top() + 1.0);
                        assert!(layout.scroll_offset.abs() <= 1.0);
                        assert_eq!(ctx.style().visuals.dark_mode, dark);
                        assert_eq!(app.draft, draft);
                        assert_eq!(app.saved, saved);
                        assert_eq!(app.exclusions, exclusions);
                        assert_eq!(app.is_dirty(), dirty);
                        assert_eq!(app.advanced_open, advanced_open);
                        assert_eq!(app.notice.as_ref().unwrap().text, notice);
                        assert_eq!(app.update_result, Some(Err(UpdateError::Timeout)));
                        assert!(
                            app.update_pending.is_none(),
                            "rendering must not start a network worker"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn workbench_keeps_preview_in_view_and_separates_draft_from_backend_status() {
        for (width, height, dark) in [(640.0, 600.0, false), (720.0, 800.0, true)] {
            let ctx = egui::Context::default();
            let mut app = app();
            app.stats = Some(Stats {
                running: true,
                hotkey_registered: true,
                ..Default::default()
            });
            app.draft.follow_system = false;
            app.draft.dark_mode = dark;
            app.draft.enabled = true;
            app.draft.accel_enabled = false;
            let size = Vec2::new(width, height);
            regression_window_frame(&ctx, &mut app, size, vec![]);
            let mut layout = None;
            let output = ctx.run(regression_input(&ctx, size, vec![]), |ctx| {
                layout = Some(app.show(ctx));
            });
            let layout = layout.expect("window rendered");
            let labels: std::collections::BTreeMap<_, _> = output
                .shapes
                .into_iter()
                .filter_map(|shape| {
                    let egui::epaint::Shape::Text(text) = shape.shape else {
                        return None;
                    };
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    Some((text.galley.text().to_owned(), rect))
                })
                .collect();
            assert!(layout.header.contains_rect(labels["已暂停"]));
            assert!(layout.header.contains_rect(labels["· 开关改动待应用"]));
            assert!(!labels.contains_key("运行中"));
            assert!(layout.footer.contains_rect(labels["应用设置"]));
            for label in [
                "滚动手感",
                "平滑时长",
                "加速强度",
                "加速曲线",
                "已关闭 · 固定 1×",
            ] {
                assert!(
                    layout.body.contains_rect(labels[label]),
                    "{label} at {:?} outside the initial viewport {:?} ({size:?})",
                    labels[label],
                    layout.body,
                );
            }
            assert!(labels["加速曲线"].left() > labels["平滑时长"].right());
            assert!(!app.saved.enabled && app.draft.enabled);
        }
    }

    #[test]
    fn wheel_scroll_moves_only_the_body_not_the_fixed_chrome() {
        for size in [Vec2::new(640.0, 600.0), Vec2::new(720.0, 800.0)] {
            for dark in [false, true] {
                let ctx = egui::Context::default();
                let mut app = app();
                app.draft.follow_system = false;
                app.draft.dark_mode = dark;
                app.advanced_open = true;
                let draft = app.draft.clone();
                let saved = app.saved.clone();
                regression_window_frame(&ctx, &mut app, size, vec![]);
                let before = regression_window_frame(&ctx, &mut app, size, vec![]);
                let position = before.body.center();
                regression_window_frame(
                    &ctx,
                    &mut app,
                    size,
                    vec![egui::Event::PointerMoved(position)],
                );
                let mut after = regression_window_frame(
                    &ctx,
                    &mut app,
                    size,
                    vec![egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: Vec2::new(0.0, -360.0),
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
                // egui smooths wheel input over several frames; no wall-clock sleeps.
                let mut largest_offset = after.scroll_offset;
                for _ in 0..12 {
                    regression_rect_close(after.header, before.header);
                    regression_rect_close(after.footer, before.footer);
                    regression_rect_close(after.body, before.body);
                    largest_offset = largest_offset.max(after.scroll_offset);
                    after = regression_window_frame(&ctx, &mut app, size, vec![]);
                }
                assert!(
                    largest_offset > before.scroll_offset + 1.0,
                    "wheel did not scroll size={size:?}, dark={dark}"
                );
                assert_eq!(app.draft, draft);
                assert_eq!(app.saved, saved);
                assert!(app.advanced_open && app.update_pending.is_none());
            }
        }
    }

    #[test]
    fn cards_keep_controls_contained_and_aligned_at_supported_widths() {
        for width in [640.0, 720.0] {
            for dark in [false, true] {
                let ctx = egui::Context::default();
                let mut app = app();
                app.draft.follow_system = false;
                app.draft.dark_mode = dark;
                app.apply_theme(&ctx);
                let p = Palette::new(dark);
                let mut values = [false, true];
                let mut slider_value = 50;
                for _ in 0..3 {
                    let mut cards = Vec::new();
                    let _ = ctx.run(
                        regression_input(&ctx, Vec2::new(width, 600.0), vec![]),
                        |ctx| {
                            cards.clear();
                            egui::CentralPanel::default().show(ctx, |ui| {
                            content_column(ui, |ui| {
                                for (index, value) in values.iter_mut().enumerate() {
                                    let card = settings_card(ui, p, |ui| {
                                        let mut control = None;
                                        setting_row(ui, p, "放行精细输入", if index == 0 {
                                            "非整格的细增量交给应用原生处理，避免触控板被二次平滑"
                                        } else { "" }, |ui| {
                                            let response = switch_control(ui, p, value);
                                            let changed = response.changed();
                                            control = Some(response.rect);
                                            changed
                                        });
                                        control.unwrap()
                                    });
                                    cards.push((card.response.rect, card.inner));
                                }
                                let card = settings_card(ui, p, |ui| {
                                    tuning_slider(ui, p, &mut slider_value, 0..=100).rect
                                });
                                cards.push((card.response.rect, card.inner));
                            });
                        });
                        },
                    );
                    let viewport =
                        egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(width, 600.0));
                    assert_eq!(cards.len(), 3);
                    for (card, control) in &cards {
                        assert!(viewport.expand(1.0).contains_rect(*card));
                        assert!(card.contains_rect(*control), "{control:?} outside {card:?}");
                        assert!(control.width() > 0.0 && control.height() > 0.0);
                    }
                    for pair in cards.windows(2) {
                        assert!((pair[0].0.left() - pair[1].0.left()).abs() <= 1.0);
                        assert!((pair[0].0.right() - pair[1].0.right()).abs() <= 1.0);
                        assert!(pair[0].0.bottom() <= pair[1].0.top() + 1.0);
                    }
                    assert!(
                        (cards[0].1.right() - cards[1].1.right()).abs() <= 1.0,
                        "{cards:?}"
                    );
                    assert_eq!(values, [false, true]);
                    assert_eq!(slider_value, 50);
                }
            }
        }
    }

    #[test]
    fn right_aligned_settings_center_labels_and_keep_segment_order() {
        for dark in [false, true] {
            let ctx = egui::Context::default();
            let mut app = app();
            app.draft.follow_system = false;
            app.draft.dark_mode = dark;
            app.apply_theme(&ctx);
            let mut selected = 0;
            let mut enabled = false;
            for _ in 0..3 {
                let mut switch_rect = egui::Rect::NOTHING;
                let output = ctx.run(
                    regression_input(&ctx, Vec2::new(640.0, 600.0), vec![]),
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            settings_card(ui, Palette::new(dark), |ui| {
                                setting_row(ui, Palette::new(dark), "Enabled", "", |ui| {
                                    let response =
                                        switch_control(ui, Palette::new(dark), &mut enabled);
                                    switch_rect = response.rect;
                                    response.changed()
                                });
                                setting_row_with_width(
                                    ui,
                                    Palette::new(dark),
                                    "Appearance",
                                    "",
                                    240.0,
                                    |ui| {
                                        segmented(
                                            ui,
                                            Palette::new(dark),
                                            &["Follow", "Light", "Dark"],
                                            &mut selected,
                                            240.0,
                                        )
                                    },
                                );
                            });
                        });
                    },
                );
                let mut positions = std::collections::BTreeMap::new();
                for clipped in output.shapes {
                    if let egui::epaint::Shape::Text(text) = clipped.shape {
                        positions.insert(
                            text.galley.text().to_owned(),
                            egui::Rect::from_min_size(text.pos, text.galley.size()),
                        );
                    }
                }
                assert!((positions["Enabled"].center().y - switch_rect.center().y).abs() <= 1.0);
                assert!(positions["Follow"].left() < positions["Light"].left());
                assert!(positions["Light"].left() < positions["Dark"].left());
                assert_eq!(selected, 0);
                assert!(!enabled);
            }
        }
    }

    #[test]
    fn segmented_control_supports_tab_and_keyboard_selection() {
        for dark in [false, true] {
            let ctx = egui::Context::default();
            let mut app = app();
            app.draft.follow_system = false;
            app.draft.dark_mode = dark;
            app.apply_theme(&ctx);
            let p = Palette::new(dark);
            let mut selected = usize::MAX;
            regression_widget_frame(&ctx, vec![], |ui| {
                segmented(ui, p, &["One", "Two", "Three"], &mut selected, 240.0)
            });
            for (index, key) in [(0, egui::Key::Enter), (1, egui::Key::Space)] {
                for pressed in [true, false] {
                    regression_widget_frame(
                        &ctx,
                        vec![regression_key(egui::Key::Tab, pressed)],
                        |ui| segmented(ui, p, &["One", "Two", "Three"], &mut selected, 240.0),
                    );
                }
                assert!(ctx.memory(|memory| memory.focused().is_some()));
                let changed =
                    regression_widget_frame(&ctx, vec![regression_key(key, true)], |ui| {
                        segmented(ui, p, &["One", "Two", "Three"], &mut selected, 240.0)
                    });
                assert!(changed);
                assert_eq!(selected, index);
                let released =
                    regression_widget_frame(&ctx, vec![regression_key(key, false)], |ui| {
                        segmented(ui, p, &["One", "Two", "Three"], &mut selected, 240.0)
                    });
                assert!(!released);
            }
        }
    }

    #[test]
    fn focused_switch_accepts_space_and_enter_once_per_press() {
        for dark in [false, true] {
            let ctx = egui::Context::default();
            let mut app = app();
            app.draft.follow_system = false;
            app.draft.dark_mode = dark;
            app.apply_theme(&ctx);
            let p = Palette::new(dark);
            let mut value = false;
            let response =
                regression_widget_frame(&ctx, vec![], |ui| switch_control(ui, p, &mut value));
            ctx.memory_mut(|memory| memory.request_focus(response.id));
            let focused =
                regression_widget_frame(&ctx, vec![], |ui| switch_control(ui, p, &mut value));
            assert!(focused.has_focus());
            for key in [egui::Key::Space, egui::Key::Enter] {
                let expected = !value;
                let pressed =
                    regression_widget_frame(&ctx, vec![regression_key(key, true)], |ui| {
                        switch_control(ui, p, &mut value)
                    });
                assert_eq!(value, expected);
                assert!(pressed.changed());
                let released =
                    regression_widget_frame(&ctx, vec![regression_key(key, false)], |ui| {
                        switch_control(ui, p, &mut value)
                    });
                assert_eq!(value, expected);
                assert!(!released.changed(), "key release must not toggle again");
            }
            ctx.memory_mut(|memory| memory.surrender_focus(response.id));
            regression_widget_frame(&ctx, vec![regression_key(egui::Key::Space, true)], |ui| {
                switch_control(ui, p, &mut value)
            });
            assert!(!value, "unfocused switch must ignore activation keys");
        }
    }

    #[test]
    fn slider_arrow_keys_change_focused_value_but_preserve_disabled_values() {
        for dark in [false, true] {
            let ctx = egui::Context::default();
            let mut app = app();
            app.draft.follow_system = false;
            app.draft.dark_mode = dark;
            app.apply_theme(&ctx);
            let p = Palette::new(dark);
            let mut value = 50;
            let mut disabled_value = 73;
            let mut draw = |ui: &mut egui::Ui| {
                let active = tuning_slider(ui, p, &mut value, 0..=100);
                let disabled = ui
                    .add_enabled_ui(false, |ui| {
                        tuning_slider(ui, p, &mut disabled_value, 0..=100)
                    })
                    .inner;
                (active, disabled, value, disabled_value)
            };
            let (active, disabled, _, _) = regression_widget_frame(&ctx, vec![], &mut draw);
            assert!(!disabled.enabled());
            ctx.memory_mut(|memory| memory.request_focus(active.id));
            let (focused, _, _, _) = regression_widget_frame(&ctx, vec![], &mut draw);
            assert!(focused.has_focus());
            let (right, _, after_right, untouched) = regression_widget_frame(
                &ctx,
                vec![regression_key(egui::Key::ArrowRight, true)],
                &mut draw,
            );
            assert!(right.changed() && after_right > 50);
            assert_eq!(untouched, 73);
            regression_widget_frame(
                &ctx,
                vec![regression_key(egui::Key::ArrowRight, false)],
                &mut draw,
            );
            let (left, _, after_left, untouched) = regression_widget_frame(
                &ctx,
                vec![regression_key(egui::Key::ArrowLeft, true)],
                &mut draw,
            );
            assert!(left.changed() && after_left < after_right);
            assert_eq!(untouched, 73);
            regression_widget_frame(
                &ctx,
                vec![regression_key(egui::Key::ArrowLeft, false)],
                &mut draw,
            );
            ctx.memory_mut(|memory| memory.request_focus(disabled.id));
            regression_widget_frame(&ctx, vec![], &mut draw);
            regression_widget_frame(
                &ctx,
                vec![regression_key(egui::Key::ArrowRight, true)],
                &mut draw,
            );
            regression_widget_frame(
                &ctx,
                vec![regression_key(egui::Key::ArrowRight, false)],
                &mut draw,
            );
            assert_eq!(
                disabled_value, 73,
                "disabled slider must ignore keyboard edits"
            );
            assert!((0..=100).contains(&value));
        }
    }
}
