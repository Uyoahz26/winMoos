//! Settings window. One quiet column, one accent colour, explicit Apply.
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
const COLUMN_WIDTH: f32 = 600.0;
const LABEL_WIDTH: f32 = 84.0;
const VALUE_WIDTH: f32 = 78.0;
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
    on_accent: Color32,
    danger: Color32,
    knob: Color32,
    /// Unfilled slider rail. Slightly stronger than `surface` so the rail reads
    /// at the same weight as its accent-filled part.
    track: Color32,
}

impl Palette {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                bg: Color32::from_rgb(0x14, 0x17, 0x1A),
                surface: Color32::from_rgb(0x1E, 0x22, 0x26),
                hover: Color32::from_rgb(0x26, 0x2B, 0x30),
                hairline: Color32::from_rgb(0x2C, 0x31, 0x37),
                text: Color32::from_rgb(0xE7, 0xEA, 0xED),
                muted: Color32::from_rgb(0x98, 0xA1, 0xAA),
                accent: Color32::from_rgb(0x3D, 0xD6, 0xBD),
                on_accent: Color32::from_rgb(0x06, 0x21, 0x1D),
                danger: Color32::from_rgb(0xF0, 0x93, 0x8F),
                knob: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                track: Color32::from_rgb(0x30, 0x36, 0x3C),
            }
        } else {
            Self {
                bg: Color32::from_rgb(0xFA, 0xFA, 0xF8),
                surface: Color32::from_rgb(0xF0, 0xF0, 0xEC),
                hover: Color32::from_rgb(0xE6, 0xE6, 0xE1),
                hairline: Color32::from_rgb(0xE3, 0xE3, 0xDE),
                text: Color32::from_rgb(0x1C, 0x20, 0x24),
                muted: Color32::from_rgb(0x6F, 0x77, 0x80),
                accent: Color32::from_rgb(0x0B, 0x7A, 0x6C),
                on_accent: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                danger: Color32::from_rgb(0xB4, 0x42, 0x3E),
                knob: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                track: Color32::from_rgb(0xDD, 0xDD, 0xD7),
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
        visuals.extreme_bg_color = p.surface;
        visuals.faint_bg_color = p.surface;
        visuals.hyperlink_color = p.accent;
        // Also the slider's trailing fill, so it uses the accent.
        visuals.selection.bg_fill = p.accent;
        visuals.selection.stroke = Stroke::new(1.0_f32, p.on_accent);
        visuals.slider_trailing_fill = true;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.hairline);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.muted);
        visuals.widgets.noninteractive.weak_bg_fill = p.bg;
        visuals.widgets.noninteractive.bg_fill = p.bg;
        visuals.widgets.inactive.weak_bg_fill = p.surface;
        visuals.widgets.inactive.bg_fill = p.track;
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
            style.spacing.item_spacing = Vec2::new(8.0, 6.0);
            style.spacing.button_padding = Vec2::new(14.0, 7.0);
            style.spacing.interact_size.y = 28.0;
            style.spacing.slider_rail_height = 3.0;
            style.interaction.resize_grab_radius_side = 6.0;
            style.interaction.resize_grab_radius_corner = 6.0;
            style
                .text_styles
                .insert(egui::TextStyle::Heading, FontId::proportional(20.0));
            style
                .text_styles
                .insert(egui::TextStyle::Body, FontId::proportional(14.0));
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
                widget.corner_radius = egui::CornerRadius::same(6);
            }
        });
        ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if dark {
            egui::SystemTheme::Dark
        } else {
            egui::SystemTheme::Light
        }));
        self.applied_dark = Some(dark);
    }

    fn status(&self, p: Palette) -> (Color32, String) {
        match &self.stats {
            None => (p.danger, "后台未连接 · 请先启动 winMoos".into()),
            Some(stats) if !stats.running => (p.danger, "后台异常 · 滚轮已恢复原生".into()),
            Some(_) if !self.saved.enabled => (p.muted, "已暂停 · 滚轮保持原生".into()),
            Some(stats) if !stats.hotkey_registered => {
                (p.accent, "运行中 · 快捷键被占用，请用托盘菜单".into())
            }
            Some(_) => (p.accent, "运行中 · Ctrl+Alt+S 可随时暂停".into()),
        }
    }

    fn footer_text(&self, p: Palette) -> (String, Color32) {
        if let Some(notice) = &self.notice {
            let color = match notice.kind {
                NoticeKind::Success => p.accent,
                NoticeKind::Info => p.muted,
                NoticeKind::Error => p.danger,
            };
            return (notice.text.clone(), color);
        }
        if self.is_dirty() {
            ("有未应用的修改".into(), p.muted)
        } else {
            ("设置已生效".into(), p.muted)
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, p: Palette) {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(40.0), egui::Sense::hover());
            paint_mark(ui, rect);
            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.add_space(1.0);
                ui.label(RichText::new("winMoos").size(20.0).strong().color(p.text));
                ui.label(
                    RichText::new("平滑滚轮 · 速度加速")
                        .size(12.5)
                        .color(p.muted),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                switch(ui, p, &mut self.draft.enabled);
                ui.add_space(10.0);
                ui.label(RichText::new("启用平滑").size(13.5).color(p.text));
            });
        });
        ui.add_space(10.0);
        let (dot, text) = self.status(p);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 3.5, dot);
            ui.label(RichText::new(text).size(12.5).color(p.muted));
        });
        if !self.font_available {
            ui.label(
                RichText::new("未找到中文字体，界面文字可能显示异常")
                    .size(12.0)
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
            .fill(p.surface)
            .corner_radius(8)
            .inner_margin(12)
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
        section_label(ui, p, "预设");
        let mut selected = self.preset_index().unwrap_or(usize::MAX);
        let width = ui.available_width();
        if segmented(ui, p, &["细腻", "平衡", "快速"], &mut selected, width) {
            self.preset(selected);
        }
        ui.add_space(4.0);
        let description = match self.preset_index() {
            Some(index) => PRESETS[index].2,
            None => "自定义手感",
        };
        ui.label(RichText::new(description).size(12.0).color(p.muted));

        ui.add_space(12.0);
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
        ui.add_space(8.0);
        curve_chart(ui, p, &self.draft);
        ui.add_space(4.0);
        ui.label(
            RichText::new("横轴：滚轮速度　纵轴：每格滚动的距离")
                .size(12.0)
                .color(p.muted),
        );
    }

    fn general_section(&mut self, ui: &mut egui::Ui, p: Palette) {
        section_label(ui, p, "通用");
        setting_row(
            ui,
            p,
            "横向滚动",
            "处理左右倾斜滚轮和横向滚轮",
            |ui| switch(ui, p, &mut self.draft.horizontal),
        );
        setting_row(ui, p, "开机自动启动", "", |ui| {
            switch(ui, p, &mut self.draft.autostart)
        });
        setting_row(ui, p, "外观", "", |ui| {
            let mut choice = if self.draft.follow_system {
                0
            } else if self.draft.dark_mode {
                2
            } else {
                1
            };
            let changed = segmented(ui, p, &["跟随系统", "浅色", "深色"], &mut choice, 252.0);
            if changed {
                self.draft.follow_system = choice == 0;
                self.draft.dark_mode = choice == 2;
            }
            changed
        });
    }

    fn advanced_section(&mut self, ui: &mut egui::Ui, p: Palette) {
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), egui::Sense::click());
        if response.clicked() || keyboard_activate(ui, &response) {
            self.advanced_open = !self.advanced_open;
        }
        let painter = ui.painter();
        painter.hline(rect.x_range(), rect.top(), Stroke::new(1.0_f32, p.hairline));
        painter.text(
            egui::pos2(rect.left(), rect.center().y),
            egui::Align2::LEFT_CENTER,
            "高级",
            FontId::proportional(12.0),
            p.muted,
        );
        let tip = egui::pos2(rect.right() - 7.0, rect.center().y);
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

        ui.add_space(18.0);
        section_label(ui, p, "方向与保护");
        setting_row(
            ui,
            p,
            "反转纵向",
            "向上滚轮时内容向下移动",
            |ui| switch(ui, p, &mut self.draft.invert_y),
        );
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

        ui.add_space(18.0);
        section_label(ui, p, "排除应用");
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
                ui.label(
                    RichText::new(format!(
                        "{name} · {state} · 间隔 {} ms · 最小增量 {}",
                        app.min_interval_ms, app.min_delta
                    ))
                    .size(12.0)
                    .color(p.muted),
                );
            }
        }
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
        section_label(ui, p, "版本与更新");
        let configured = update::is_configured();
        let checking = self.update_pending.is_some();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("当前版本 {}", update::CURRENT_VERSION))
                    .size(13.5)
                    .color(p.text),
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
        ui.add(egui::Label::new(RichText::new(message).size(12.0).color(color)).wrap());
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
    }

    fn column(&mut self, ui: &mut egui::Ui, p: Palette) {
        ui.add_space(24.0);
        self.header(ui, p);
        if self.load_error.is_some() {
            ui.add_space(16.0);
            self.load_error_banner(ui, p);
        }
        ui.add_space(14.0);
        self.feel_section(ui, p);
        ui.add_space(14.0);
        self.general_section(ui, p);
        ui.add_space(14.0);
        self.advanced_section(ui, p);
        ui.add_space(14.0);
        self.version_section(ui, p);
        ui.add_space(12.0);
    }

    fn footer(&mut self, ctx: &egui::Context, p: Palette) {
        egui::TopBottomPanel::bottom("footer")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(p.bg)
                    .inner_margin(egui::Margin::symmetric(24, 12)),
            )
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                ui.painter().hline(
                    rect.x_range(),
                    rect.top() + 1.0,
                    Stroke::new(1.0_f32, p.hairline),
                );
                ui.horizontal(|ui| {
                    let left = (ui.available_width() - 190.0).max(120.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(left, 0.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            let (text, color) = self.footer_text(p);
                            ui.add(
                                egui::Label::new(RichText::new(text).size(12.5).color(color))
                                    .wrap(),
                            );
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let apply =
                            egui::Button::new(RichText::new("应用").size(13.5).color(p.on_accent))
                                .fill(p.accent)
                                .corner_radius(8)
                                .min_size(Vec2::new(88.0, 32.0));
                        if ui
                            .add_enabled(self.is_dirty() && self.load_error.is_none(), apply)
                            .clicked()
                        {
                            self.apply();
                        }
                        ui.add_space(4.0);
                        let reset =
                            egui::Button::new(RichText::new("恢复默认").size(13.5).color(p.text))
                                .frame(false)
                                .min_size(Vec2::new(88.0, 32.0));
                        if ui.add(reset).clicked() {
                            self.restore_defaults();
                        }
                    });
                });
            });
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
        self.apply_theme(ctx);
        let p = Palette::new(self.resolved_dark());
        self.footer(ctx, p);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("settings_body")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let width = ui.available_width().min(COLUMN_WIDTH);
                        let pad = ((ui.available_width() - width) / 2.0).max(0.0);
                        ui.horizontal_top(|ui| {
                            ui.add_space(pad);
                            ui.allocate_ui_with_layout(
                                Vec2::new(width, 0.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| self.column(ui, p),
                            );
                        });
                    });
            });
    }
}

fn section_label(ui: &mut egui::Ui, p: Palette, text: &str) {
    ui.label(RichText::new(text).size(12.0).strong().color(p.muted));
    ui.add_space(6.0);
}

fn keyboard_activate(ui: &egui::Ui, response: &egui::Response) -> bool {
    response.has_focus()
        && ui.input(|input| {
            input.key_pressed(egui::Key::Space) || input.key_pressed(egui::Key::Enter)
        })
}

/// An iOS-style toggle. Clickable, keyboard focusable (Tab, then Space/Enter).
fn switch(ui: &mut egui::Ui, p: Palette, value: &mut bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(38.0, 22.0), egui::Sense::click());
    let mut changed = false;
    if response.clicked() || keyboard_activate(ui, &response) {
        *value = !*value;
        changed = true;
    }
    let progress = ui.ctx().animate_bool(response.id, *value);
    let track = if *value { p.accent } else { p.hairline };
    let painter = ui.painter();
    painter.rect_filled(rect, 11, track);
    if response.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            13,
            Stroke::new(1.5_f32, p.accent),
            egui::StrokeKind::Outside,
        );
    }
    let x = egui::emath::lerp(rect.left() + 11.0..=rect.right() - 11.0, progress);
    painter.circle_filled(egui::pos2(x, rect.center().y), 8.0, p.knob);
    changed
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
    egui::Frame::new()
        .fill(p.surface)
        .corner_radius(9)
        .inner_margin(3)
        .show(ui, |ui| {
            let gap = 2.0;
            let segment_width =
                (width - 6.0 - gap * (labels.len() as f32 - 1.0)) / labels.len() as f32;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (index, label) in labels.iter().enumerate() {
                    let (rect, _) = ui
                        .allocate_exact_size(Vec2::new(segment_width, 30.0), egui::Sense::hover());
                    let active = *selected == index;
                    let hovered = ui.rect_contains_pointer(rect);
                    if active || hovered {
                        ui.painter()
                            .rect_filled(rect, 7, if active { p.bg } else { p.hover });
                    }
                    if active {
                        ui.painter().rect_stroke(
                            rect,
                            7,
                            Stroke::new(1.0_f32, p.hairline),
                            egui::StrokeKind::Inside,
                        );
                    }
                    let color = if active || hovered { p.text } else { p.muted };
                    let button = egui::Button::new(RichText::new(*label).size(13.5).color(color))
                        .frame(false)
                        .min_size(rect.size());
                    if ui.put(rect, button).clicked() {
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
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.add_space(1.0);
            ui.label(RichText::new(label).size(13.5).color(p.text));
            if !hint.is_empty() {
                ui.label(RichText::new(hint).size(12.0).color(p.muted));
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control)
    })
    .inner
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
    ui.horizontal(|ui| {
        ui.add_sized(
            Vec2::new(LABEL_WIDTH, 28.0),
            egui::Label::new(RichText::new(label).size(13.5).color(p.text)),
        );
        ui.spacing_mut().slider_width =
            (ui.available_width() - VALUE_WIDTH - ui.spacing().item_spacing.x).max(80.0);
        let slider = egui::Slider::new(value, range.clone())
            .show_value(false)
            .clamping(egui::SliderClamping::Edits)
            .trailing_fill(true)
            .handle_shape(egui::style::HandleShape::Circle);
        changed |= ui.add(slider).changed();
        // Out-of-range values from a hand-edited config are shown, not clamped.
        let number = egui::DragValue::new(value)
            .speed(speed)
            .suffix(suffix)
            .fixed_decimals(decimals)
            .range(range)
            .clamp_existing_to_range(false);
        changed |= ui.add_sized(Vec2::new(VALUE_WIDTH, 28.0), number).changed();
    });
    changed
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

/// Gain curve: how far one notch travels at a given wheel speed.
fn curve_chart(ui: &mut egui::Ui, p: Palette, config: &Config) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 84.0), egui::Sense::hover());
    let plot = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 36.0, rect.top() + 8.0),
        egui::pos2(rect.right() - 8.0, rect.bottom() - 8.0),
    );
    let painter = ui.painter();
    let font = FontId::proportional(11.0);
    let top = config.accel_max_gain.max(1.05);
    painter.hline(
        plot.x_range(),
        plot.bottom(),
        Stroke::new(1.0_f32, p.hairline),
    );
    painter.text(
        egui::pos2(rect.left(), plot.bottom()),
        egui::Align2::LEFT_CENTER,
        "1×",
        font.clone(),
        p.muted,
    );
    painter.text(
        egui::pos2(rect.left(), plot.top()),
        egui::Align2::LEFT_CENTER,
        format!("{top:.1}×"),
        font,
        p.muted,
    );
    let max_rate = 30.0;
    let points: Vec<egui::Pos2> = (0..=60)
        .map(|step| {
            let rate = max_rate * step as f64 / 60.0;
            let gain = engine::gain_for(rate, config);
            let x = plot.left() + plot.width() * step as f32 / 60.0;
            let y =
                plot.bottom() - plot.height() * ((gain - 1.0) / (top - 1.0)).clamp(0.0, 1.0) as f32;
            egui::pos2(x, y)
        })
        .collect();
    painter.add(egui::Shape::line(
        points.clone(),
        Stroke::new(2.0_f32, p.accent),
    ));
    if let Some(end) = points.last() {
        painter.circle_filled(*end, 3.5, p.accent);
    }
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
                    assert!(rendered.contains(&format!("当前版本 {}", update::CURRENT_VERSION)));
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
}
