use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{
    text::{LayoutJob, TextFormat},
    Align, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Id, Layout, Margin, Modal,
    Rect, RichText, ScrollArea, Sense, Stroke, TextEdit, Ui, UiBuilder, Vec2,
};
use protogrid_core::model::{
    detect_preset, AutoSelectStrategy, CoreCapabilities, CoreKind, CustomProfile, Protocol,
    RoutingPreset, RoutingRule, RuleAction, RuleKind, Security, Server, Settings, Subscription,
    Transport,
};
use protogrid_core::util::clean_label;

use crate::engine::{
    now_ms, strip_conn_prefix, ConnStatus, Engine, LogChannel, LogEntry, Snapshot, ToastEvent,
    ToastKind, TrafficPoint,
};
use crate::installer::CoreFeatures;
use crate::theme::{self, Palette};
use crate::updates::UpdateState;

/* -------------------------------------------------------------------------- */
/* State                                                                      */
/* -------------------------------------------------------------------------- */

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Servers,
    Subscriptions,
    Routing,
    Charts,
    Logs,
    Settings,
    Info,
}

impl Page {
    const ALL: [Page; 8] = [
        Page::Overview,
        Page::Servers,
        Page::Subscriptions,
        Page::Routing,
        Page::Charts,
        Page::Logs,
        Page::Settings,
        Page::Info,
    ];

    fn label(self) -> &'static str {
        match self {
            Page::Overview => "Обзор",
            Page::Servers => "Серверы",
            Page::Subscriptions => "Подписки",
            Page::Routing => "Маршрутизация",
            Page::Charts => "Графики",
            Page::Logs => "Журнал",
            Page::Settings => "Настройки",
            Page::Info => "Информация",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Overview => egui_phosphor::regular::SQUARES_FOUR,
            Page::Servers => egui_phosphor::regular::HARD_DRIVES,
            Page::Subscriptions => egui_phosphor::regular::STACK,
            Page::Routing => egui_phosphor::regular::SIGNPOST,
            Page::Charts => egui_phosphor::regular::CHART_BAR,
            Page::Logs => egui_phosphor::regular::TERMINAL_WINDOW,
            Page::Settings => egui_phosphor::regular::GEAR_SIX,
            Page::Info => egui_phosphor::regular::BOOK_OPEN,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum SortMode {
    #[default]
    Server,
    Name,
    /// Direct TCP RTT.
    Latency,
    /// HTTP TTFB through the node.
    Delay,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    Down,
    Up,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFilter {
    #[default]
    All,
    Debug,
    Info,
    Warn,
    Error,
}

pub struct UiToast {
    pub text: String,
    pub kind: ToastKind,
    pub created: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModalState {
    Server,
    Rule,
    Import,
    Subscription,
    ProfileName,
    NewProfile,
    Confirm,
    Help,
    TunNotice,
}

#[derive(Clone)]
#[allow(clippy::enum_variant_names)]
pub enum ConfirmAction {
    DeleteServer(String),
    DeleteSubscription(String),
    DeleteRule(String),
    DeleteRoutingProfile(String),
}

#[derive(Clone)]
pub struct Confirm {
    pub title: String,
    pub message: String,
    pub label: String,
    pub danger: bool,
    pub action: ConfirmAction,
}

pub struct View {
    pub page: Page,
    pub dark: bool,
    pub search: String,
    pub group: Option<String>,
    pub sort: SortMode,
    pub logs_filter: String,
    pub log_level: LogFilter,
    pub log_channel: Option<LogChannel>,
    pub logs_paused: bool,
    pub auto_scroll: bool,
    pub frozen_logs: Option<Vec<LogEntry>>,
    pub modal: Option<ModalState>,
    pub server_draft: Option<Server>,
    pub rule_draft: Option<RoutingRule>,
    pub import_text: String,
    pub subscription_name: String,
    pub subscription_url: String,
    pub subscription_edit: Option<String>,
    pub confirm: Option<Confirm>,
    /// Id and current name of the routing profile being renamed.
    pub profile_draft: Option<(String, String)>,
    pub settings_draft: Option<Settings>,
    /// Text inputs live apart from the applied settings: they are validated
    /// and committed only when the field loses focus.
    pub settings_text: Option<SettingsTextDraft>,
    pub toasts: Vec<UiToast>,
    pub server_alpn: String,
    pub tray_available: bool,
    pub ov_range: u64,
    pub chart_range: u64,
    pub chart_dir: Direction,
}

/// In-progress values of the settings text fields. Non-text controls apply
/// immediately; these strings are committed on focus loss after validation.
#[derive(Clone, Default)]
pub struct SettingsTextDraft {
    dns_remote: String,
    test_url: String,
    protogrid_path: String,
    protogrid_lite_path: String,
    singbox_path: String,
    xray_path: String,
    errors: HashMap<&'static str, String>,
}

impl SettingsTextDraft {
    fn from_settings(settings: &Settings) -> Self {
        Self {
            dns_remote: settings.dns_remote.clone(),
            test_url: settings.test_url.clone(),
            protogrid_path: settings.protogrid_path.clone(),
            protogrid_lite_path: settings.protogrid_lite_path.clone(),
            singbox_path: settings.singbox_path.clone(),
            xray_path: settings.xray_path.clone(),
            errors: HashMap::new(),
        }
    }
}

impl View {
    /// Deep link (`protogrid://add?url=…`): открыть импорт с подставленной ссылкой.
    pub fn open_import(&mut self, link: String) {
        self.page = Page::Subscriptions;
        self.subscription_edit = None;
        self.import_text = link;
        self.modal = Some(ModalState::Import);
    }

    pub fn new(dark: bool) -> Self {
        Self {
            page: Page::Overview,
            dark,
            search: String::new(),
            group: None,
            sort: SortMode::Server,
            logs_filter: String::new(),
            log_level: LogFilter::All,
            log_channel: None,
            logs_paused: false,
            auto_scroll: true,
            frozen_logs: None,
            modal: None,
            server_draft: None,
            rule_draft: None,
            import_text: String::new(),
            subscription_name: String::new(),
            subscription_url: String::new(),
            subscription_edit: None,
            confirm: None,
            profile_draft: None,
            settings_draft: None,
            settings_text: None,
            toasts: Vec::new(),
            server_alpn: String::new(),
            tray_available: false,
            ov_range: 60,
            chart_range: 60,
            chart_dir: Direction::Down,
        }
    }

    pub fn toast(&mut self, text: impl Into<String>, kind: ToastKind) {
        self.toasts.push(UiToast {
            text: text.into(),
            kind,
            created: Instant::now(),
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    pub fn take_engine_toasts(&mut self, toasts: Vec<ToastEvent>) {
        for toast in toasts {
            self.toast(toast.text, toast.kind);
        }
    }
}

/* -------------------------------------------------------------------------- */
/* Widgets                                                                    */
/* -------------------------------------------------------------------------- */

fn semantics_color(p: &Palette, kind: ToastKind) -> Color32 {
    match kind {
        ToastKind::Success => p.green,
        ToastKind::Error => p.red,
        ToastKind::Warn => p.amber,
        ToastKind::Info => p.accent,
    }
}

fn measure(ui: &Ui, text: &str, font: FontId) -> f32 {
    ui.ctx().fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(text.to_owned(), font, Color32::WHITE)
            .size()
            .x
    })
}

fn medium_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Medium".into()))
}

/// Equal-width grid that always spans the full available width.
///
/// `ui.columns` keeps the outer item spacing out of the last column, which
/// leaves card grids a few pixels short of the content edge. This helper
/// measures the columns explicitly and inserts the gaps itself.
fn card_grid(ui: &mut Ui, columns: usize, gap: f32, mut add: impl FnMut(&mut Ui, usize)) {
    if columns == 0 {
        return;
    }
    let available = ui.available_width();
    let width = ((available - gap * columns.saturating_sub(1) as f32) / columns as f32).max(1.0);
    let inherited_spacing = ui.spacing().item_spacing;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for index in 0..columns {
            if index > 0 {
                ui.add_space(gap);
            }
            ui.allocate_ui_with_layout(Vec2::new(width, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing = inherited_spacing;
                ui.set_min_width(width);
                ui.set_max_width(width);
                add(ui, index);
            });
        }
    });
}

#[derive(Clone, Copy, PartialEq)]
enum BtnKind {
    Primary,
    Ghost,
    Outline,
}

fn action_button(
    ui: &mut Ui,
    p: &Palette,
    icon: &str,
    label: &str,
    kind: BtnKind,
) -> egui::Response {
    let font = medium_font(12.5);
    let text_w = if label.is_empty() {
        0.0
    } else {
        measure(ui, label, font.clone())
    };
    let icon_w = if icon.is_empty() { 0.0 } else { 15.0 };
    let gap = if !icon.is_empty() && !label.is_empty() {
        7.0
    } else {
        0.0
    };
    let width = (24.0 + icon_w + gap + text_w).max(32.0);
    let height = 32.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let hovered = response.hovered() && ui.is_enabled();
    let (fill, stroke, text_color) = match kind {
        BtnKind::Primary => (
            if hovered { p.accent_2 } else { p.accent },
            Stroke::NONE,
            Color32::WHITE,
        ),
        BtnKind::Ghost => (
            if hovered {
                p.panel_2
            } else {
                Color32::TRANSPARENT
            },
            Stroke::NONE,
            if hovered { p.text } else { p.muted },
        ),
        BtnKind::Outline => (
            if hovered {
                p.accent_soft
            } else {
                Color32::TRANSPARENT
            },
            Stroke::new(1.0, p.accent_line),
            p.accent_2,
        ),
    };
    let fill = if ui.is_enabled() {
        fill
    } else {
        Color32::TRANSPARENT
    };
    let text_color = if ui.is_enabled() { text_color } else { p.faint };
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(8),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    let mut x = rect.left() + 12.0;
    if !icon.is_empty() {
        painter.text(
            egui::pos2(x, rect.center().y),
            Align2::LEFT_CENTER,
            icon,
            FontId::new(15.0, FontFamily::Proportional),
            text_color,
        );
        x += icon_w + gap;
    }
    if !label.is_empty() {
        painter.text(
            egui::pos2(x, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            font,
            text_color,
        );
    }
    response
}

fn top_button(
    ui: &mut Ui,
    p: &Palette,
    icon: &str,
    label: &str,
    kind: BtnKind,
    enabled: bool,
) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| action_button(ui, p, icon, label, kind))
        .inner
}

fn round_icon_button(ui: &mut Ui, p: &Palette, icon: &str, tooltip: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
    let hovered = response.hovered();
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(7),
        if hovered {
            p.panel_2
        } else {
            Color32::TRANSPARENT
        },
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon,
        FontId::new(16.0, FontFamily::Proportional),
        if hovered { p.text } else { p.faint },
    );
    response.on_hover_text(tooltip)
}

fn small_ghost(ui: &mut Ui, p: &Palette, icon: &str, tooltip: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
    let enabled = ui.is_enabled();
    let hovered = enabled && response.hovered();
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(6),
        if hovered {
            p.panel_2
        } else {
            Color32::TRANSPARENT
        },
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon,
        FontId::new(14.0, FontFamily::Proportional),
        if !enabled {
            p.faint.gamma_multiply(0.5)
        } else if hovered {
            p.cyan
        } else {
            p.faint
        },
    );
    response.on_hover_text(tooltip)
}

/// Compact action pill: 21 px tall, 7 px horizontal padding, like `.act` in the
/// web concept. Painted manually so the surrounding column layout cannot
/// stretch it to the full row height.
fn pill(ui: &mut Ui, text: &str, color: Color32, fill: Color32, stroke: Stroke) {
    let font = FontId::new(9.5, FontFamily::Name("MonoMedium".into()));
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let size = Vec2::new(galley.size().x + 14.0, 21.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let radius = CornerRadius::same(5);
    ui.painter().rect_filled(rect, radius, fill);
    if stroke.width > 0.0 {
        ui.painter()
            .rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside);
    }
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        color,
    );
}

fn status_color(p: &Palette, status: ConnStatus) -> Color32 {
    match status {
        ConnStatus::Connected => p.green,
        ConnStatus::Connecting => p.amber,
        ConnStatus::Error => p.red,
        ConnStatus::Disconnected => p.faint,
    }
}

fn switch(ui: &mut Ui, p: &Palette, value: &mut bool) -> bool {
    switch_sized(ui, p, value, Vec2::new(34.0, 19.0))
}

fn switch_small(ui: &mut Ui, p: &Palette, value: &mut bool) -> bool {
    switch_sized(ui, p, value, Vec2::new(28.0, 16.0))
}

fn switch_sized(ui: &mut Ui, p: &Palette, value: &mut bool, size: Vec2) -> bool {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *value = !*value;
    }
    let enabled = ui.is_enabled();
    let hovered = enabled && response.hovered();
    let dim = |color: Color32| {
        if enabled {
            color
        } else {
            color.gamma_multiply(0.45)
        }
    };
    let track = dim(if *value {
        p.accent
    } else if hovered {
        p.line_strong
    } else {
        p.line
    });
    let radius = size.y * 0.5;
    ui.painter()
        .rect_filled(rect, CornerRadius::same(radius as u8), track);
    let inset = size.y * 0.16;
    let thumb = size.y * 0.5 - inset;
    let center = if *value {
        egui::pos2(rect.right() - radius, rect.center().y)
    } else {
        egui::pos2(rect.left() + radius, rect.center().y)
    };
    ui.painter()
        .circle_filled(center, thumb, dim(Color32::WHITE));
    response.clicked()
}

fn seg_button(ui: &mut Ui, p: &Palette, text: &str, selected: bool) -> egui::Response {
    let font = medium_font(10.5);
    let width = measure(ui, text, font.clone()) + 16.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 23.0), Sense::click());
    if selected {
        ui.painter().rect(
            rect,
            CornerRadius::same(5),
            p.panel,
            Stroke::new(1.0, p.line),
            egui::StrokeKind::Inside,
        );
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), p.panel_3);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        font,
        if selected { p.text } else { p.faint },
    );
    response
}

fn seg(ui: &mut Ui, p: &Palette, items: &[(u64, &str)], selected: u64) -> Option<u64> {
    let mut chosen = None;
    let mut total = 4.0;
    for (index, (_, label)) in items.iter().enumerate() {
        total += measure(ui, label, medium_font(10.5)) + 16.0;
        if index + 1 < items.len() {
            total += 1.0;
        }
    }
    Frame::new()
        .fill(p.panel_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(7)
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(total, 25.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(total);
                    ui.spacing_mut().item_spacing.x = 1.0;
                    for (value, label) in items {
                        if seg_button(ui, p, label, selected == *value).clicked() {
                            chosen = Some(*value);
                        }
                    }
                },
            );
        });
    chosen
}

fn dashed_round_rect(painter: &egui::Painter, rect: Rect, radius: f32, stroke: Stroke) {
    use std::f32::consts::{FRAC_PI_2, PI};
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let mut points = Vec::with_capacity(40);
    let arcs = [
        (rect.left() + r, rect.top() + r, PI, PI + FRAC_PI_2),
        (rect.right() - r, rect.top() + r, PI + FRAC_PI_2, 2.0 * PI),
        (rect.right() - r, rect.bottom() - r, 0.0, FRAC_PI_2),
        (rect.left() + r, rect.bottom() - r, FRAC_PI_2, PI),
    ];
    for (cx, cy, start, end) in arcs {
        for step in 0..=8 {
            let angle = start + (end - start) * step as f32 / 8.0;
            points.push(egui::pos2(cx + r * angle.cos(), cy + r * angle.sin()));
        }
    }
    if let Some(first) = points.first().copied() {
        points.push(first);
    }
    painter.extend(egui::Shape::dashed_line(&points, stroke, 6.0, 4.0));
}

fn progress_bar(ui: &mut Ui, p: &Palette, fraction: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 5.0), Sense::hover());
    let radius = CornerRadius::same(3);
    ui.painter().rect_filled(rect, radius, p.panel_2);
    let width = rect.width() * fraction.clamp(0.0, 1.0);
    if width > 0.5 {
        let filled = Rect::from_min_size(rect.min, Vec2::new(width, rect.height()));
        ui.painter().rect_filled(filled, radius, color);
    }
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, p.line),
        egui::StrokeKind::Inside,
    );
}

fn icon_box(ui: &mut Ui, _p: &Palette, icon: &str, fg: Color32, bg: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon,
        FontId::new(size * 0.55, FontFamily::Proportional),
        fg,
    );
}

fn paint_area(
    ui: &Ui,
    rect: Rect,
    values: &[f32],
    max: f32,
    color: Color32,
    fill_alpha: u8,
    line_width: f32,
) {
    if values.len() < 2 || rect.width() <= 1.0 {
        return;
    }
    let painter = ui.painter_at(rect);
    let max = max.max(0.001);
    let last = (values.len() - 1).max(1) as f32;
    let mut mesh = egui::epaint::Mesh::default();
    let mut line = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        let x = rect.left() + rect.width() * index as f32 / last;
        let y = rect.bottom() - rect.height() * (*value / max).clamp(0.0, 1.0);
        line.push(egui::pos2(x, y));
        mesh.colored_vertex(
            egui::pos2(x, rect.bottom()),
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 0),
        );
        mesh.colored_vertex(
            egui::pos2(x, y),
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), fill_alpha),
        );
    }
    for index in 0..values.len().saturating_sub(1) {
        let base = (index * 2) as u32;
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base + 1, base + 3, base + 2);
    }
    painter.add(egui::Shape::mesh(mesh));
    painter.add(egui::Shape::line(
        line,
        Stroke::new(line_width, color.gamma_multiply(0.95)),
    ));
}

fn sparkline(ui: &mut Ui, _p: &Palette, values: &[f32], color: Color32, height: f32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let max = values.iter().copied().fold(0.0_f32, f32::max);
    paint_area(ui, rect, values, (max * 1.25).max(1.0), color, 46, 1.6);
}

fn chart_grid(ui: &Ui, p: &Palette, rect: Rect) {
    let painter = ui.painter_at(rect);
    for index in 0..=4 {
        let y = rect.top() + rect.height() * index as f32 / 4.0;
        painter.line_segment(
            [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
            Stroke::new(1.0, p.chart_grid),
        );
    }
}

fn page_head(ui: &mut Ui, p: &Palette, title: &str, subtitle: &str, actions: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(theme::heading(title));
            ui.add_space(1.0);
            ui.label(RichText::new(subtitle).size(12.0).color(p.faint));
        });
        ui.with_layout(Layout::right_to_left(Align::Center), actions);
    });
    ui.add_space(18.0);
}

fn empty_state(
    ui: &mut Ui,
    p: &Palette,
    icon: &str,
    title: &str,
    text: &str,
    actions: impl FnOnce(&mut Ui),
) {
    Frame::new().inner_margin(Margin::same(40)).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(icon)
                    .size(34.0)
                    .color(p.accent_2)
                    .family(FontFamily::Proportional),
            );
            ui.add_space(8.0);
            ui.label(theme::semibold(title, 15.0));
            ui.label(RichText::new(text).size(11.5).color(p.faint));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() / 2.0 - 90.0).max(0.0));
                actions(ui);
            });
        });
    });
}

/* -------------------------------------------------------------------------- */
/* Formatting                                                                 */
/* -------------------------------------------------------------------------- */

fn bytes(value: u64) -> String {
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < 4 {
        size /= 1024.0;
        unit += 1;
    }
    let units = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
    if unit == 0 {
        format!("{size:.0} {}", units[unit])
    } else {
        format!("{size:.1} {}", units[unit])
    }
}

fn bytes_f(value: f64) -> String {
    bytes(value.max(0.0) as u64)
}

/// Integer traffic sizes for compact subscription cards ("224 ГБ").
fn bytes_compact(value: u64) -> String {
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < 4 {
        size /= 1024.0;
        unit += 1;
    }
    let units = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
    format!("{size:.0} {}", units[unit])
}

fn rate(value: f32) -> (String, &'static str) {
    if value >= 1024.0 * 1024.0 {
        (format!("{:.1}", value / (1024.0 * 1024.0)), "МБ/с")
    } else if value >= 1024.0 {
        (format!("{:.0}", value / 1024.0), "КБ/с")
    } else {
        (format!("{value:.0}"), "Б/с")
    }
}

fn rate_plain(value: f32) -> String {
    let (number, unit) = rate(value);
    format!("{number} {unit}")
}

fn date(seconds: i64) -> String {
    if seconds <= 0 {
        return "—".into();
    }
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%d.%m.%Y")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}

fn hhmmss(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn date_ms(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn uptime(ms: i64) -> String {
    let seconds = (ms.max(0) / 1000) as u64;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

fn plural(n: usize, one: &'static str, few: &'static str, many: &'static str) -> &'static str {
    let n100 = n % 100;
    let n10 = n % 10;
    if (11..=19).contains(&n100) {
        many
    } else if n10 == 1 {
        one
    } else if (2..=4).contains(&n10) {
        few
    } else {
        many
    }
}

fn protocol_name(protocol: Protocol) -> &'static str {
    protocol.label()
}

const ALL_PROTOCOLS: [Protocol; 8] = [
    Protocol::Vless,
    Protocol::Vmess,
    Protocol::Trojan,
    Protocol::Shadowsocks,
    Protocol::Hysteria2,
    Protocol::Tuic,
    Protocol::Masque,
    Protocol::OpenVpn,
];

/// One accent per protocol, used for every protocol badge in the app.
fn protocol_color(protocol: Protocol, p: &Palette) -> Color32 {
    let color = match protocol {
        Protocol::Vless => p.violet,
        Protocol::Vmess => p.cyan,
        Protocol::Trojan => p.amber,
        Protocol::Shadowsocks => p.green,
        Protocol::Hysteria2 => p.red,
        Protocol::Tuic => Color32::from_rgb(251, 146, 60),
        Protocol::Masque => Color32::from_rgb(236, 120, 200),
        Protocol::OpenVpn => Color32::from_rgb(45, 212, 191),
    };
    if p.dark {
        color
    } else {
        color.gamma_multiply(0.72)
    }
}

fn tinted(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn protocol_badge(ui: &mut Ui, p: &Palette, protocol: Protocol) {
    let color = protocol_color(protocol, p);
    let fill = tinted(color, if p.dark { 38 } else { 30 });
    let stroke = Stroke::new(1.0, tinted(color, if p.dark { 90 } else { 70 }));
    pill(ui, protocol_name(protocol), color, fill, stroke);
}

fn mini_chip(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    let font = FontId::new(8.5, FontFamily::Name("MonoMedium".into()));
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let size = Vec2::new(galley.size().x + 10.0, 17.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let radius = CornerRadius::same(4);
    ui.painter().rect_filled(rect, radius, bg);
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
}

fn mini_protocol_chip(ui: &mut Ui, p: &Palette, protocol: Protocol) {
    let color = protocol_color(protocol, p);
    mini_chip(
        ui,
        protocol_name(protocol),
        color,
        tinted(color, if p.dark { 34 } else { 26 }),
    );
}

fn mini_feature_chip(ui: &mut Ui, p: &Palette, text: &str) {
    mini_chip(ui, text, p.muted, p.panel_3);
}

/// Protocol selector tab. The selected tab uses the same colour as the
/// protocol badge shown in the server list.
fn protocol_tab(ui: &mut Ui, p: &Palette, protocol: Protocol, selected: bool) -> bool {
    let color = protocol_color(protocol, p);
    let label = protocol_name(protocol);
    let font = medium_font(11.5);
    let width = measure(ui, label, font.clone()) + 26.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());
    let enabled = ui.is_enabled();
    let hovered = enabled && response.hovered();
    let (fill, stroke, text_color) = if selected {
        (
            tinted(color, if p.dark { 38 } else { 26 }),
            Stroke::new(1.0, tinted(color, if p.dark { 110 } else { 80 })),
            color,
        )
    } else if hovered {
        (p.panel_2, Stroke::NONE, p.text)
    } else {
        (
            Color32::TRANSPARENT,
            Stroke::NONE,
            if enabled { p.muted } else { p.faint },
        )
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(8),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        text_color,
    );
    response.clicked()
}

/// Protocols a core build can actually run.
fn core_protocols(kind: CoreKind, features: CoreFeatures) -> Vec<Protocol> {
    ALL_PROTOCOLS
        .iter()
        .copied()
        .filter(|protocol| match kind {
            CoreKind::Xray => matches!(
                protocol,
                Protocol::Vless
                    | Protocol::Vmess
                    | Protocol::Trojan
                    | Protocol::Shadowsocks
                    | Protocol::Masque
            ),
            CoreKind::ProtogridLite => {
                matches!(protocol, Protocol::Vless)
                    || (features.hysteria2 && matches!(protocol, Protocol::Hysteria2))
            }
            CoreKind::Singbox | CoreKind::Protogrid => match protocol {
                Protocol::Masque => features.masque,
                Protocol::OpenVpn => features.openvpn,
                _ => true,
            },
        })
        .collect()
}

/// Features reported by probes against the concrete core binary.
fn core_feature_list(features: CoreFeatures) -> Vec<&'static str> {
    let mut list = Vec::new();
    if features.tun {
        list.push("TUN");
    }
    if features.xhttp {
        list.push("XHTTP");
    }
    if features.kcp {
        list.push("mKCP");
    }
    if features.xdrive {
        list.push("XDRIVE");
    }
    if features.mldsa65 {
        list.push("ML-DSA");
    }
    if features.vless_encryption {
        list.push("VLESS-ENC");
    }
    if features.fakedns {
        list.push("FakeDNS");
    }
    if features.clash_api {
        list.push("Clash");
    }
    if features.noise {
        list.push("noise");
    }
    if features.openvpn {
        list.push("OpenVPN");
    }
    if features.hysteria2 {
        list.push("Hysteria2");
    }
    list
}

fn transport_short(transport: Transport) -> &'static str {
    match transport {
        Transport::Tcp => "raw",
        Transport::Ws => "ws",
        Transport::Grpc => "grpc",
        Transport::Http => "http",
        Transport::HttpUpgrade => "httpup",
        Transport::Xhttp => "xhttp",
        Transport::Kcp => "kcp",
        Transport::XDrive => "xdrive",
    }
}

fn security_short(security: Security) -> &'static str {
    match security {
        Security::None => "none",
        Security::Tls => "tls",
        Security::Reality => "reality",
    }
}

fn security_label(security: Security) -> &'static str {
    match security {
        Security::None => "Без TLS",
        Security::Tls => "TLS",
        Security::Reality => "Reality",
    }
}

fn xhttp_mode_label(mode: &str) -> &'static str {
    match mode {
        "packet-up" => "packet-up (CDN)",
        "stream-up" => "stream-up",
        "stream-one" => "stream-one",
        _ => "auto (stream-one)",
    }
}

fn transport_label(transport: Transport) -> &'static str {
    match transport {
        Transport::Tcp => "TCP",
        Transport::Ws => "WebSocket",
        Transport::Grpc => "gRPC",
        Transport::Http => "HTTP/2",
        Transport::HttpUpgrade => "HTTP Upgrade",
        Transport::Xhttp => "XHTTP",
        Transport::Kcp => "mKCP",
        Transport::XDrive => "XDRIVE",
    }
}

fn country_code(name: &str) -> Option<String> {
    const PLACES: &[(&str, &str)] = &[
        ("нью-йорк", "US"),
        ("нью йорк", "US"),
        ("new york", "US"),
        ("лос-анджелес", "US"),
        ("los angeles", "US"),
        ("сан-франциско", "US"),
        ("san francisco", "US"),
        ("сан-паулу", "BR"),
        ("sao paulo", "BR"),
        ("são paulo", "BR"),
        ("буэнос-айрес", "AR"),
        ("buenos aires", "AR"),
        ("тель-авив", "IL"),
        ("tel aviv", "IL"),
        ("эр-рияд", "SA"),
        ("riyadh", "SA"),
        ("амстердам", "NL"),
        ("amsterdam", "NL"),
        ("франкфурт", "DE"),
        ("frankfurt", "DE"),
        ("хельсинки", "FI"),
        ("helsinki", "FI"),
        ("токио", "JP"),
        ("tokyo", "JP"),
        ("сингапур", "SG"),
        ("singapore", "SG"),
        ("лондон", "GB"),
        ("london", "GB"),
        ("париж", "FR"),
        ("paris", "FR"),
        ("берлин", "DE"),
        ("berlin", "DE"),
        ("варшава", "PL"),
        ("warsaw", "PL"),
        ("стамбул", "TR"),
        ("istanbul", "TR"),
        ("дубай", "AE"),
        ("dubai", "AE"),
        ("сеул", "KR"),
        ("seoul", "KR"),
        ("гонконг", "HK"),
        ("hong kong", "HK"),
        ("тайвань", "TW"),
        ("taiwan", "TW"),
        ("рига", "LV"),
        ("riga", "LV"),
        ("вильнюс", "LT"),
        ("vilnius", "LT"),
        ("таллин", "EE"),
        ("tallinn", "EE"),
        ("киев", "UA"),
        ("kyiv", "UA"),
        ("kiev", "UA"),
        ("москва", "RU"),
        ("moscow", "RU"),
        ("петербург", "RU"),
        ("saint petersburg", "RU"),
        ("алматы", "KZ"),
        ("almaty", "KZ"),
        ("ереван", "AM"),
        ("yerevan", "AM"),
        ("тбилиси", "GE"),
        ("tbilisi", "GE"),
        ("баку", "AZ"),
        ("baku", "AZ"),
        ("сидней", "AU"),
        ("sydney", "AU"),
        ("мельбурн", "AU"),
        ("melbourne", "AU"),
        ("торонто", "CA"),
        ("toronto", "CA"),
        ("монреаль", "CA"),
        ("montreal", "CA"),
        ("чикаго", "US"),
        ("chicago", "US"),
        ("майами", "US"),
        ("miami", "US"),
        ("даллас", "US"),
        ("dallas", "US"),
        ("сиэтл", "US"),
        ("seattle", "US"),
        ("ашберн", "US"),
        ("ashburn", "US"),
        ("финикс", "US"),
        ("phoenix", "US"),
        ("атланта", "US"),
        ("atlanta", "US"),
        ("денвер", "US"),
        ("denver", "US"),
        ("вашингтон", "US"),
        ("washington", "US"),
        ("хьюстон", "US"),
        ("houston", "US"),
        ("нью-джерси", "US"),
        ("new jersey", "US"),
        ("цюрих", "CH"),
        ("zurich", "CH"),
        ("вена", "AT"),
        ("vienna", "AT"),
        ("прага", "CZ"),
        ("prague", "CZ"),
        ("будапешт", "HU"),
        ("budapest", "HU"),
        ("бухарест", "RO"),
        ("bucharest", "RO"),
        ("софия", "BG"),
        ("sofia", "BG"),
        ("афины", "GR"),
        ("athens", "GR"),
        ("мадрид", "ES"),
        ("madrid", "ES"),
        ("лиссабон", "PT"),
        ("lisbon", "PT"),
        ("милан", "IT"),
        ("milan", "IT"),
        ("рим", "IT"),
        ("rome", "IT"),
        ("осло", "NO"),
        ("oslo", "NO"),
        ("стокгольм", "SE"),
        ("stockholm", "SE"),
        ("копенгаген", "DK"),
        ("copenhagen", "DK"),
        ("минск", "BY"),
        ("minsk", "BY"),
        ("кишинёв", "MD"),
        ("кишинев", "MD"),
        ("chisinau", "MD"),
        ("ташкент", "UZ"),
        ("tashkent", "UZ"),
        ("бишкек", "KG"),
        ("bishkek", "KG"),
        ("мумбаи", "IN"),
        ("mumbai", "IN"),
        ("дели", "IN"),
        ("delhi", "IN"),
        ("бангалор", "IN"),
        ("bangalore", "IN"),
        ("джакарта", "ID"),
        ("jakarta", "ID"),
        ("бангкок", "TH"),
        ("bangkok", "TH"),
        ("ханой", "VN"),
        ("hanoi", "VN"),
        ("манила", "PH"),
        ("manila", "PH"),
        ("каир", "EG"),
        ("cairo", "EG"),
        ("йоханнесбург", "ZA"),
        ("johannesburg", "ZA"),
        ("россия", "RU"),
        ("russia", "RU"),
        ("германия", "DE"),
        ("germany", "DE"),
        ("нидерланды", "NL"),
        ("netherlands", "NL"),
        ("финляндия", "FI"),
        ("finland", "FI"),
        ("япония", "JP"),
        ("japan", "JP"),
        ("сша", "US"),
        ("usa", "US"),
        ("united states", "US"),
        ("великобритания", "GB"),
        ("united kingdom", "GB"),
        ("england", "GB"),
        ("франция", "FR"),
        ("france", "FR"),
        ("швейцария", "CH"),
        ("switzerland", "CH"),
        ("швеция", "SE"),
        ("sweden", "SE"),
        ("польша", "PL"),
        ("poland", "PL"),
        ("турция", "TR"),
        ("turkey", "TR"),
    ];
    if let Some(code) = emoji_country_code(name) {
        return Some(code);
    }
    let lower = name.to_lowercase();
    if let Some((_, code)) = PLACES.iter().find(|(needle, _)| lower.starts_with(needle)) {
        return Some((*code).to_string());
    }
    leading_country_code(name)
}

/// Reads a country from the regional-indicator pair of a flag emoji, e.g.
/// `🇩🇪`. Many subscription names carry one even without a city name.
fn emoji_country_code(name: &str) -> Option<String> {
    fn regional(c: char) -> bool {
        ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
    }
    let mut previous = None;
    for current in name.chars() {
        if let Some(previous) = previous {
            if regional(previous) && regional(current) {
                let first = char::from_u32('A' as u32 + (previous as u32 - 0x1F1E6))?;
                let second = char::from_u32('A' as u32 + (current as u32 - 0x1F1E6))?;
                let code = format!("{first}{second}");
                if crate::flags::index(&code).is_some() {
                    return Some(code);
                }
            }
        }
        previous = Some(current);
    }
    None
}

/// Accepts names that start with an ISO code such as `DE-1` or `US Frankfurt`,
/// but not words that merely start with two letters (`Vless-…`).
fn leading_country_code(name: &str) -> Option<String> {
    let mut chars = name.trim_start().chars();
    let first = chars.next()?;
    let second = chars.next()?;
    if !first.is_ascii_alphabetic() || !second.is_ascii_alphabetic() {
        return None;
    }
    let third = chars.next();
    if third.is_some_and(char::is_alphabetic) {
        return None;
    }
    // "DE-1" and "de_2" are codes, "My server" is not.
    let separated = third.is_none()
        || third
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, '-' | '_' | '·' | '|' | ':' | '.'));
    let uppercase = first.is_ascii_uppercase() && second.is_ascii_uppercase();
    if !separated && !uppercase {
        return None;
    }
    let code = format!(
        "{}{}",
        first.to_ascii_uppercase(),
        second.to_ascii_uppercase()
    );
    crate::flags::index(&code).is_some().then_some(code)
}

/// Reads the exit country from names that spell the route out, for example
/// `RU→DE` or `🇷🇺 → 🇩🇪`. Last fallback: only used when neither GeoIP nor
/// the flag emoji / city / prefix in the name produced a code.
fn exit_country_from_name(name: &str) -> Option<String> {
    const ARROWS: &[&str] = &["→", "⟶", "➜", "⇒", "»", "->", "=>"];
    let (index, width) = ARROWS
        .iter()
        .filter_map(|arrow| name.rfind(arrow).map(|index| (index, arrow.len())))
        .max_by_key(|(index, _)| *index)?;
    let suffix = name[index + width..].trim();
    if suffix.is_empty() {
        return None;
    }
    country_code(suffix)
}

fn server_country(server: &Server) -> Option<String> {
    // The address is what other clients use: the flag comes from the GeoIP
    // lookup performed on add/refresh and stored in `country`. Provider names
    // are free-form text and may be stale, renamed or simply wrong, so they are
    // only a fallback while the lookup has not produced a code yet.
    let stored = server.country.trim();
    if stored.len() == 2 && stored.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return Some(stored.to_ascii_uppercase());
    }
    // Name hints run before the route suffix: a flag emoji or a city says more
    // about the node the provider put in the name than "RU → DE" says about
    // the endpoint we are actually going to connect to.
    country_code(&server.name).or_else(|| exit_country_from_name(&server.name))
}

/// Server name for the UI: never includes the provider's flag emoji.
fn plain_name(server: &Server) -> String {
    let name = clean_label(&server.display_name());
    if name.is_empty() {
        server.target()
    } else {
        name
    }
}

fn server_badge(server: &Server) -> String {
    if let Some(code) = server_country(server) {
        return code;
    }
    if let Some(word) = plain_name(server).split_whitespace().next() {
        let letters: String = word.chars().filter(|c| c.is_alphabetic()).take(2).collect();
        if !letters.is_empty() {
            return letters.to_uppercase();
        }
    }
    server
        .protocol
        .label()
        .chars()
        .take(2)
        .collect::<String>()
        .to_uppercase()
}

fn flag_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::new("protogrid-flag-atlas");
    if let Some(texture) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(id)) {
        return texture;
    }
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [
            crate::flags::ATLAS_WIDTH as usize,
            crate::flags::ATLAS_HEIGHT as usize,
        ],
        crate::flags::ATLAS_RGBA,
    );
    let texture = ctx.load_texture("protogrid-flag-atlas", image, egui::TextureOptions::LINEAR);
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

/// Draws the flag of `code` into `rect`. Returns false when the atlas has no
/// flag for the country, so callers can fall back to text.
fn paint_flag(ui: &Ui, rect: Rect, code: &str) -> bool {
    let Some(index) = crate::flags::index(code) else {
        return false;
    };
    let texture = flag_texture(ui.ctx());
    let columns = crate::flags::ATLAS_COLUMNS as usize;
    let column = (index % columns) as f32;
    let row = (index / columns) as f32;
    let atlas_width = crate::flags::ATLAS_WIDTH as f32;
    let atlas_height = crate::flags::ATLAS_HEIGHT as f32;
    let x = column * crate::flags::CELL_WIDTH as f32 + 1.0;
    let y = row * crate::flags::CELL_HEIGHT as f32 + 1.0;
    let uv = Rect::from_min_max(
        egui::pos2(x / atlas_width, y / atlas_height),
        egui::pos2(
            (x + crate::flags::FLAG_WIDTH as f32) / atlas_width,
            (y + crate::flags::FLAG_HEIGHT as f32) / atlas_height,
        ),
    );
    ui.painter().image(texture.id(), rect, uv, Color32::WHITE);
    true
}

fn server_target(server: &Server) -> String {
    format!("{}:{}", server.address, server.port)
}

fn server_group(snapshot: &Snapshot, server: &Server) -> String {
    server
        .subscription_id
        .as_deref()
        .and_then(|id| snapshot.subscription(id))
        .map(|sub| clean_label(&sub.name))
        .unwrap_or_else(|| "Вручную".into())
}

fn rtt_color(p: &Palette, rtt: u32) -> Color32 {
    if rtt < 70 {
        p.green
    } else if rtt < 140 {
        p.amber
    } else {
        p.red
    }
}

/// HTTP TTFB includes the tunnel, TLS and the target site, so the RTT
/// thresholds would paint almost every node red.
fn ttfb_color(p: &Palette, ttfb: u32) -> Color32 {
    if ttfb < 250 {
        p.green
    } else if ttfb < 600 {
        p.amber
    } else {
        p.red
    }
}

fn server_compatible(server: &Server, core: CoreKind, capabilities: CoreCapabilities) -> bool {
    match core {
        CoreKind::Singbox | CoreKind::Protogrid => {
            (server.protocol != Protocol::Masque || capabilities.masque)
                && (server.protocol != Protocol::OpenVpn || capabilities.openvpn)
                && (server.transport != Transport::Xhttp || capabilities.xhttp)
                && (server.transport != Transport::Kcp || capabilities.kcp)
                && (server.transport != Transport::XDrive || capabilities.xdrive)
        }
        CoreKind::ProtogridLite => {
            server.protocol == Protocol::Vless && server.transport == Transport::Tcp
        }
        CoreKind::Xray => {
            matches!(
                server.protocol,
                Protocol::Vless
                    | Protocol::Vmess
                    | Protocol::Trojan
                    | Protocol::Shadowsocks
                    | Protocol::Masque
            ) && server.transport != Transport::Http
        }
    }
}

fn rule_action_label(action: RuleAction) -> &'static str {
    match action {
        RuleAction::Proxy => "Через прокси",
        RuleAction::Direct => "Напрямую",
        RuleAction::Block => "Блокировать",
    }
}

fn rule_kind_label(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::Domain => "Домен",
        RuleKind::DomainSuffix => "Суффикс домена",
        RuleKind::DomainKeyword => "Ключевое слово",
        RuleKind::IpCidr => "IP / CIDR",
        RuleKind::Geoip => "GeoIP",
        RuleKind::Geosite => "GeoSite",
        RuleKind::ProcessName => "Процесс",
    }
}

fn rule_kinds() -> Vec<(RuleKind, &'static str)> {
    vec![
        (RuleKind::Domain, "Домен"),
        (RuleKind::DomainSuffix, "Суффикс домена"),
        (RuleKind::DomainKeyword, "Ключевое слово"),
        (RuleKind::IpCidr, "IP / CIDR"),
        (RuleKind::Geoip, "GeoIP"),
        (RuleKind::Geosite, "GeoSite"),
        (RuleKind::ProcessName, "Процесс"),
    ]
}

fn rule_hint(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::Domain => "example.com",
        RuleKind::DomainSuffix => "example.com",
        RuleKind::DomainKeyword => "google",
        RuleKind::IpCidr => "10.0.0.0/8, 192.168.0.0/16",
        RuleKind::Geoip => "ru",
        RuleKind::Geosite => "category-ru, category-ads-all",
        RuleKind::ProcessName => "chrome.exe",
    }
}

fn action_badge(ui: &mut Ui, p: &Palette, action: RuleAction) {
    let (text, fg, bg, stroke) = match action {
        RuleAction::Proxy => ("PROXY", p.accent_2, p.accent_soft, Stroke::NONE),
        RuleAction::Direct => ("DIRECT", p.muted, p.panel_2, Stroke::new(1.0, p.line)),
        RuleAction::Block => ("BLOCK", p.red, p.red_soft, Stroke::NONE),
    };
    pill(ui, text, fg, bg, stroke);
}

fn level_color(p: &Palette, level: &str) -> Color32 {
    match level {
        "error" => p.red,
        "warn" => p.amber,
        "debug" => p.faint,
        _ => p.accent_2,
    }
}

/* -------------------------------------------------------------------------- */
/* Sidebar & topbar                                                           */
/* -------------------------------------------------------------------------- */

fn brand_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::new("protogrid-brand-icon");
    if let Some(texture) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(id)) {
        return texture;
    }
    let texture = ctx.load_texture(
        "protogrid-brand-icon",
        crate::brand::color_image(),
        egui::TextureOptions::LINEAR,
    );
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

fn logo(ui: &mut Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let texture = brand_texture(ui.ctx());
    ui.painter().image(
        texture.id(),
        rect,
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

fn nav_item(
    ui: &mut Ui,
    p: &Palette,
    icon: &str,
    label: &str,
    selected: bool,
    collapsed: bool,
    badge: Option<usize>,
) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 38.0), Sense::click());
    let hovered = response.hovered();
    if selected {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.accent_soft);
        // Full-height 2 px accent border on the left edge, following the
        // rounded corners (the reference uses `border-left` on the pill).
        // The clip is as wide as the corner radius so the arc at the top and
        // bottom stays visible instead of being cut into a short straight bar.
        let border_clip =
            Rect::from_min_max(rect.min, egui::pos2(rect.left() + 8.0, rect.bottom()));
        ui.painter().with_clip_rect(border_clip).rect_stroke(
            rect,
            CornerRadius::same(8),
            Stroke::new(2.0, p.accent),
            egui::StrokeKind::Inside,
        );
    } else if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.panel_2);
    }
    let color = if selected {
        p.accent_2
    } else if hovered {
        p.text
    } else {
        p.muted
    };
    let icon_color = if selected { p.accent_2 } else { p.faint };
    let icon_x = if collapsed {
        rect.center().x
    } else {
        rect.left() + 19.0
    };
    ui.painter().text(
        egui::pos2(icon_x, rect.center().y),
        Align2::CENTER_CENTER,
        icon,
        FontId::new(17.0, FontFamily::Proportional),
        icon_color,
    );
    if !collapsed {
        ui.painter().text(
            egui::pos2(rect.left() + 36.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            medium_font(13.5),
            color,
        );
        if let Some(count) = badge {
            let text = count.to_string();
            let tw = measure(ui, &text, FontId::new(10.0, FontFamily::Monospace));
            let badge_rect = Rect::from_center_size(
                egui::pos2(rect.right() - 13.0 - tw / 2.0, rect.center().y),
                Vec2::new((tw + 10.0).max(20.0), 18.0),
            );
            ui.painter().rect(
                badge_rect,
                CornerRadius::same(5),
                if selected { p.accent_soft } else { p.panel_2 },
                Stroke::NONE,
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                badge_rect.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::new(10.0, FontFamily::Monospace),
                if selected { p.accent_2 } else { p.faint },
            );
        }
    }
    response
}

fn sidebar(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, collapsed: bool) {
    ui.set_width(ui.available_width());
    ui.horizontal(|ui| {
        logo(ui, 30.0);
        if !collapsed {
            ui.add_space(2.0);
            ui.label(theme::bold("ProtoGrid", 19.0));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let icon = if view.dark {
                egui_phosphor::regular::MOON
            } else {
                egui_phosphor::regular::SUN
            };
            if round_icon_button(ui, p, icon, "Сменить тему").clicked() {
                view.dark = !view.dark;
                theme::install(ui.ctx(), view.dark);
            }
            if !collapsed
                && round_icon_button(ui, p, egui_phosphor::regular::QUESTION, "Справка").clicked()
            {
                view.modal = Some(ModalState::Help);
            }
        });
    });
    ui.add_space(16.0);

    if !collapsed {
        let id = Id::new("side-search");
        let mut submit = false;
        Frame::new()
            .fill(p.panel_2)
            .stroke(Stroke::new(1.0, p.line))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(9, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(egui_phosphor::regular::MAGNIFYING_GLASS)
                            .size(14.0)
                            .color(p.faint),
                    );
                    let response = ui.add(
                        TextEdit::singleline(&mut view.search)
                            .id(id)
                            .hint_text("Поиск…")
                            .frame(egui::Frame::NONE)
                            .desired_width(ui.available_width() - 46.0),
                    );
                    submit = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Frame::new()
                            .stroke(Stroke::new(1.0, p.line))
                            .corner_radius(4)
                            .inner_margin(Margin::symmetric(4, 0))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("Ctrl K")
                                        .size(8.5)
                                        .color(p.faint)
                                        .family(FontFamily::Monospace),
                                );
                            });
                    });
                });
            });
        if !view.search.trim().is_empty() || submit {
            view.page = Page::Servers;
        }
        ui.add_space(14.0);
    }

    ui.spacing_mut().item_spacing.y = 1.0;
    let server_count = snapshot.config.servers.len();
    let subscription_count = snapshot.config.subscriptions.len();
    for (index, page) in Page::ALL.iter().enumerate() {
        let badge = match page {
            Page::Servers if server_count > 0 => Some(server_count),
            Page::Subscriptions if subscription_count > 0 => Some(subscription_count),
            _ => None,
        };
        if nav_item(
            ui,
            p,
            page.icon(),
            page.label(),
            view.page == *page,
            collapsed,
            badge,
        )
        .clicked()
        {
            view.page = *page;
            if *page == Page::Settings {
                view.settings_draft = Some(settings_draft(snapshot));
                view.settings_text = None;
            }
            let _ = index;
        }
    }
    ui.spacing_mut().item_spacing.y = 7.0;

    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
        if !collapsed {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                        .size(10.0)
                        .color(p.faint),
                );
            });
            ui.add_space(8.0);
        }
        let (rect, response) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), if collapsed { 40.0 } else { 54.0 }),
            Sense::click(),
        );
        let hovered = response.hovered();
        ui.painter().rect(
            rect,
            CornerRadius::same(8),
            p.panel_2,
            Stroke::new(1.0, if hovered { p.line_strong } else { p.line }),
            egui::StrokeKind::Inside,
        );
        if collapsed {
            let color = status_color(p, snapshot.status);
            ui.painter().circle_filled(rect.center(), 4.5, color);
        } else {
            let color = status_color(p, snapshot.status);
            let dot_center = egui::pos2(rect.left() + 16.0, rect.top() + 18.0);
            if matches!(
                snapshot.status,
                ConnStatus::Connected | ConnStatus::Connecting
            ) {
                ui.painter().circle_filled(
                    dot_center,
                    7.0,
                    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 28),
                );
            }
            ui.painter().circle_filled(dot_center, 3.5, color);
            ui.painter().text(
                egui::pos2(rect.left() + 28.0, rect.top() + 13.0),
                Align2::LEFT_CENTER,
                snapshot.status_label(),
                medium_font(12.0),
                p.text,
            );
            let subtitle = snapshot
                .connected_server()
                .map(|server| {
                    let ping = snapshot
                        .rtt(&server.id)
                        .or_else(|| snapshot.delay(&server.id))
                        .map(|value| format!(" · {value} мс"))
                        .unwrap_or_default();
                    format!("{}{ping}", plain_name(server))
                })
                .unwrap_or_else(|| "Сервер не выбран".into());
            ui.painter().text(
                egui::pos2(rect.left() + 28.0, rect.top() + 33.0),
                Align2::LEFT_CENTER,
                truncate(&subtitle, 24),
                FontId::proportional(10.0),
                p.faint,
            );
        }
        if response.clicked() {
            view.page = Page::Overview;
        }
    });
}

fn truncate(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        text.to_string()
    } else {
        let mut value: String = text.chars().take(limit.saturating_sub(1)).collect();
        value.push('…');
        value
    }
}

fn status_pill(ui: &mut Ui, p: &Palette, snapshot: &Snapshot) -> egui::Response {
    let label = snapshot.status_label();
    let core = snapshot
        .core(snapshot.config.settings.core)
        .and_then(|info| info.version.as_deref())
        .map(|version| format!("{version}"))
        .unwrap_or_else(|| snapshot.config.settings.core.name().to_string());
    let font = medium_font(12.0);
    let width = 12.0
        + 8.0
        + 9.0
        + measure(ui, label, font.clone())
        + 9.0
        + measure(ui, &core, FontId::monospace(10.0))
        + 12.0;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width.max(110.0), 32.0), Sense::click());
    ui.painter().rect(
        rect,
        CornerRadius::same(99),
        p.panel,
        Stroke::new(1.0, p.line),
        egui::StrokeKind::Inside,
    );
    let color = status_color(p, snapshot.status);
    ui.painter()
        .circle_filled(egui::pos2(rect.left() + 14.0, rect.center().y), 3.5, color);
    let mut x = rect.left() + 24.0;
    ui.painter().text(
        egui::pos2(x, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font.clone(),
        p.muted,
    );
    x += measure(ui, label, font) + 9.0;
    ui.painter().line_segment(
        [
            egui::pos2(x - 5.0, rect.center().y - 8.0),
            egui::pos2(x - 5.0, rect.center().y + 8.0),
        ],
        Stroke::new(1.0, p.line),
    );
    ui.painter().text(
        egui::pos2(x, rect.center().y),
        Align2::LEFT_CENTER,
        &core,
        FontId::monospace(10.0),
        p.faint,
    );
    response
}

fn server_pill(ui: &mut Ui, p: &Palette, snapshot: &Snapshot) -> egui::Response {
    let connected = snapshot.connected_server();
    let name = connected
        .map(|server| truncate(&plain_name(server), 18))
        .unwrap_or_else(|| "Выберите сервер".into());
    let badge = connected.map(server_badge).unwrap_or_else(|| "—".into());
    let font = medium_font(12.5);
    let width = 9.0 + 26.0 + 8.0 + measure(ui, &name, font.clone()).min(170.0) + 8.0 + 14.0 + 9.0;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width.max(150.0), 32.0), Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.panel_2);
    }
    let badge_rect = Rect::from_min_size(
        egui::pos2(rect.left() + 9.0, rect.center().y - 9.0),
        Vec2::new(26.0, 18.0),
    );
    ui.painter().rect(
        badge_rect,
        CornerRadius::same(5),
        p.panel_2,
        Stroke::new(1.0, p.line),
        egui::StrokeKind::Inside,
    );
    let flag_rect = badge_rect.shrink2(Vec2::new(1.0, 0.0));
    if !paint_flag(ui, flag_rect, &badge) {
        ui.painter().text(
            badge_rect.center(),
            Align2::CENTER_CENTER,
            &badge,
            FontId::monospace(9.5),
            p.muted,
        );
    }
    let text_x = badge_rect.right() + 8.0;
    let clip = Rect::from_min_max(
        egui::pos2(text_x, rect.top()),
        egui::pos2(rect.right() - 20.0, rect.bottom()),
    );
    ui.painter().with_clip_rect(clip).text(
        egui::pos2(text_x, rect.center().y),
        Align2::LEFT_CENTER,
        &name,
        font,
        if response.hovered() { p.text } else { p.muted },
    );
    ui.painter().text(
        egui::pos2(rect.right() - 14.0, rect.center().y),
        Align2::CENTER_CENTER,
        egui_phosphor::regular::CARET_DOWN,
        FontId::new(12.0, FontFamily::Proportional),
        p.faint,
    );
    response
}

fn topbar(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    ui.horizontal(|ui| {
        ui.set_height(64.0);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            if status_pill(ui, p, snapshot).clicked() {
                view.page = Page::Overview;
            }
            ui.add_space(2.0);
            if server_pill(ui, p, snapshot).clicked() {
                view.page = Page::Servers;
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if top_button(
                ui,
                p,
                egui_phosphor::regular::GEAR_SIX,
                "Настройки",
                BtnKind::Ghost,
                true,
            )
            .clicked()
            {
                view.page = Page::Settings;
                view.settings_draft = Some(settings_draft(snapshot));
                view.settings_text = None;
            }
            if top_button(
                ui,
                p,
                egui_phosphor::regular::TERMINAL_WINDOW,
                "Логи",
                BtnKind::Ghost,
                true,
            )
            .clicked()
            {
                view.page = Page::Logs;
            }
            let (divider_rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 22.0), Sense::hover());
            ui.painter().rect_filled(divider_rect, 0, p.line);
            if top_button(
                ui,
                p,
                egui_phosphor::regular::ARROWS_CLOCKWISE,
                "Перезапуск",
                BtnKind::Outline,
                snapshot.active_server().is_some(),
            )
            .clicked()
            {
                engine.restart_or_stop();
            }
            if top_button(
                ui,
                p,
                egui_phosphor::regular::ACTIVITY,
                "Замер",
                BtnKind::Ghost,
                !snapshot.config.servers.is_empty(),
            )
            .on_hover_text("TCP RTT напрямую + HTTP TTFB через узел")
            .clicked()
            {
                engine.ping_all();
            }
            let busy = snapshot.busy("connection");
            let label = if busy {
                "Подключение…"
            } else if snapshot.is_connected() {
                "Отключиться"
            } else {
                "Подключиться"
            };
            let kind = BtnKind::Primary;
            let enabled = !busy && (snapshot.active_server().is_some() || snapshot.is_connected());
            let icon = if busy {
                egui_phosphor::regular::CIRCLE_NOTCH
            } else {
                egui_phosphor::regular::POWER
            };
            if top_button(ui, p, icon, label, kind, enabled).clicked() {
                if snapshot.is_connected() || snapshot.is_connecting() {
                    engine.disconnect();
                } else {
                    engine.connect();
                }
            }
        });
    });
}

/* -------------------------------------------------------------------------- */
/* Overview                                                                   */
/* -------------------------------------------------------------------------- */

fn stat_card(
    ui: &mut Ui,
    p: &Palette,
    icon: &str,
    label: &str,
    value: &str,
    unit: &str,
    left_hint: String,
    right_hint: String,
    values: &[f32],
    color: Color32,
    icon_bg: Color32,
) {
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 15,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                icon_box(ui, p, icon, color, icon_bg, 21.0);
                ui.label(
                    RichText::new(label.to_uppercase())
                        .size(10.0)
                        .color(p.faint)
                        .family(FontFamily::Name("Medium".into())),
                );
            });
            ui.add_space(9.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(theme::semibold(value, 32.0));
                ui.label(RichText::new(unit).size(12.0).color(p.faint));
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(left_hint).size(10.0).color(p.faint));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(right_hint).size(10.0).color(p.faint));
                });
            });
            ui.add_space(4.0);
            sparkline(ui, p, values, color, 46.0);
        });
}

/// Shared outer height of the two overview row cards, so they stay level
/// (the web concept uses a flex row and equal-height cards).
const OVERVIEW_ROW_H: f32 = 360.0;

fn overview_page(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    if let Some(error) = &snapshot.error {
        alert_banner(ui, p, error, true, |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("Открыть журнал").size(11.0).color(p.red))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, p.red_soft))
                        .corner_radius(7),
                )
                .clicked()
            {
                view.page = Page::Logs;
            }
        });
        ui.add_space(12.0);
    } else if let Some(warning) = &snapshot.warning {
        alert_banner(ui, p, warning, false, |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("Настройки").size(11.0).color(p.amber))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, p.amber_soft))
                        .corner_radius(7),
                )
                .clicked()
            {
                view.page = Page::Settings;
            }
        });
        ui.add_space(12.0);
    } else if snapshot
        .core(snapshot.config.settings.core)
        .map(|core| !core.found)
        .unwrap_or(true)
    {
        alert_banner(
            ui,
            p,
            "Ядро не найдено. Скачайте sing-box или Xray в настройках.",
            false,
            |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Настроить").size(11.0).color(p.amber))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::new(1.0, p.amber_soft))
                            .corner_radius(7),
                    )
                    .clicked()
                {
                    view.page = Page::Settings;
                }
            },
        );
        ui.add_space(12.0);
    }

    if snapshot.update.available.is_some() || snapshot.update.downloading {
        update_banner(ui, p, snapshot, engine);
        ui.add_space(12.0);
    }

    let points = snapshot.traffic_points(view.ov_range);
    let down = snapshot.last_traffic_point();
    let down_values: Vec<f32> = points.iter().map(|pt| pt.down).collect();
    let up_values: Vec<f32> = points.iter().map(|pt| pt.up).collect();
    let conn_values: Vec<f32> = points.iter().map(|pt| pt.conns).collect();
    let ping_values: Vec<f32> = points.iter().map(|pt| pt.ping).collect();
    let avg = |values: &[f32]| {
        if values.is_empty() {
            0.0
        } else {
            values.iter().sum::<f32>() / values.len() as f32
        }
    };
    let peak = |values: &[f32]| values.iter().copied().fold(0.0_f32, f32::max);
    let (down_value, down_unit) = rate(down.down);
    let (up_value, up_unit) = rate(down.up);
    let active = snapshot.active_server();
    let rtt = active.and_then(|server| snapshot.rtt(&server.id));
    let delay = active.and_then(|server| snapshot.delay(&server.id));
    let api_core = snapshot.config.settings.core.is_singbox_like();

    card_grid(ui, 4, 14.0, |ui, index| match index {
        0 => stat_card(
            ui,
            p,
            egui_phosphor::regular::ARROW_DOWN,
            "Входящий",
            &down_value,
            down_unit,
            format!("среднее {}", rate_plain(avg(&down_values))),
            format!("пик {}", rate_plain(peak(&down_values))),
            &down_values,
            p.accent_2,
            p.accent_soft,
        ),
        1 => stat_card(
            ui,
            p,
            egui_phosphor::regular::ARROW_UP,
            "Исходящий",
            &up_value,
            up_unit,
            format!("среднее {}", rate_plain(avg(&up_values))),
            format!("пик {}", rate_plain(peak(&up_values))),
            &up_values,
            p.cyan,
            p.cyan_soft,
        ),
        2 => stat_card(
            ui,
            p,
            egui_phosphor::regular::ACTIVITY,
            "RTT",
            &rtt.map(|ms| ms.to_string()).unwrap_or_else(|| "—".into()),
            "мс",
            active
                .map(|server| truncate(&plain_name(server), 18))
                .unwrap_or_else(|| "нет сервера".into()),
            delay
                .map(|ms| format!("TTFB {ms} мс"))
                .unwrap_or_else(|| "TTFB —".into()),
            &ping_values,
            p.green,
            p.green_soft,
        ),
        _ => stat_card(
            ui,
            p,
            egui_phosphor::regular::WIFI_HIGH,
            "Соединения",
            &if api_core {
                format!("{:.0}", down.conns)
            } else {
                "—".into()
            },
            if api_core { "шт" } else { "" },
            if api_core {
                "TCP + UDP".into()
            } else {
                "нет API у ядра".into()
            },
            if snapshot.is_connected() {
                "активно".into()
            } else {
                "нет связи".into()
            },
            &conn_values,
            p.violet,
            p.violet_soft,
        ),
    });
    ui.add_space(14.0);

    let available = ui.available_width();
    let gap = 14.0;
    let left = (available - gap) * 0.618;
    let right = available - gap - left;
    let inherited_spacing = ui.spacing().item_spacing;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_ui_with_layout(
            Vec2::new(left, OVERVIEW_ROW_H),
            Layout::top_down(Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing = inherited_spacing;
                ui.set_min_width(left);
                ui.set_max_width(left);
                speed_card(ui, p, view, snapshot, engine, &points);
            },
        );
        ui.add_space(gap);
        ui.allocate_ui_with_layout(
            Vec2::new(right, OVERVIEW_ROW_H),
            Layout::top_down(Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing = inherited_spacing;
                ui.set_min_width(right);
                ui.set_max_width(right);
                route_card(ui, p, view, snapshot);
            },
        );
    });
    ui.add_space(14.0);
    info_card(ui, p, snapshot, engine);
}

fn alert_banner(
    ui: &mut Ui,
    p: &Palette,
    message: &str,
    error: bool,
    actions: impl FnOnce(&mut Ui),
) {
    let color = if error { p.red } else { p.amber };
    let fill = if error { p.red_soft } else { p.amber_soft };
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.35)))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if error {
                        egui_phosphor::regular::X_CIRCLE
                    } else {
                        egui_phosphor::regular::WARNING
                    })
                    .size(16.0)
                    .color(color),
                );
                ui.add(
                    egui::Label::new(RichText::new(message).size(11.5).color(color))
                        .truncate()
                        .selectable(false),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), actions);
            });
        });
}

fn update_banner(ui: &mut Ui, p: &Palette, snapshot: &Snapshot, engine: &Engine) {
    let Some(update) = snapshot.update.available.as_ref() else {
        return;
    };
    let downloaded = snapshot.update.downloaded.is_some();
    let message = if snapshot.update.downloading {
        format!("Скачивание ProtoGrid {}…", update.version)
    } else if downloaded {
        if update.asset_name.to_ascii_lowercase().ends_with(".exe") {
            format!("ProtoGrid {} скачан. Запустите установщик.", update.version)
        } else {
            format!(
                "ProtoGrid {} скачан. Закройте ProtoGrid и распакуйте архив поверх папки с приложением.",
                update.version
            )
        }
    } else {
        format!(
            "Доступна новая версия ProtoGrid {} — сейчас установлена {}.",
            update.version, snapshot.update.current
        )
    };
    alert_banner(ui, p, &message, false, |ui| {
        if snapshot.update.downloading {
            ui.spinner();
            return;
        }
        if downloaded {
            if ui
                .add(
                    egui::Button::new(RichText::new("Открыть папку").size(11.0).color(p.amber))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, p.amber_soft))
                        .corner_radius(7),
                )
                .clicked()
            {
                engine.open_downloaded_update();
            }
            return;
        }
        if ui
            .add(
                egui::Button::new(RichText::new("Скачать").size(11.0).color(p.amber))
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::new(1.0, p.amber_soft))
                    .corner_radius(7),
            )
            .clicked()
        {
            engine.download_update();
        }
        if !update.page_url.trim().is_empty()
            && ui
                .add(
                    egui::Button::new(RichText::new("Что нового").size(11.0).color(p.amber))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, p.amber_soft))
                        .corner_radius(7),
                )
                .clicked()
        {
            engine.open_release_page();
        }
    });
}

fn speed_card(
    ui: &mut Ui,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    engine: &Engine,
    points: &VecDeque<TrafficPoint>,
) {
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(Margin {
            left: 18,
            right: 18,
            top: 16,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.set_min_height(OVERVIEW_ROW_H - 16.0);
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(theme::semibold("Общая скорость", 13.5));
                    let peak = points
                        .iter()
                        .map(|point| point.down.max(point.up))
                        .fold(0.0_f32, f32::max);
                    let source = if snapshot.config.settings.core.is_singbox_like() {
                        "ядро"
                    } else {
                        "интерфейс"
                    };
                    ui.label(
                        RichText::new(format!("{source} · пик {}", rate_plain(peak)))
                            .size(11.0)
                            .color(p.faint),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(range) = seg(
                        ui,
                        p,
                        &[(60, "60 с"), (300, "5 мин"), (900, "15 мин")],
                        view.ov_range,
                    ) {
                        view.ov_range = range;
                    }
                    ui.add_enabled_ui(snapshot.is_connected(), |ui| {
                        if round_icon_button(
                            ui,
                            p,
                            egui_phosphor::regular::ACTIVITY,
                            "HTTP TTFB через текущее соединение",
                        )
                        .clicked()
                        {
                            engine.url_test();
                        }
                    });
                });
            });
            ui.add_space(4.0);
            // Both overview cards share the same outer height, so their charts
            // must also share the same bottom edge. Measure it from the fixed
            // content rect instead of the remaining height: the latter depends
            // on how much content a card happens to have.
            const SPEED_FOOTER_H: f32 = 71.0;
            let chart_top = ui.cursor().top();
            let height = (ui.max_rect().bottom() - SPEED_FOOTER_H - chart_top).max(0.0);
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
            chart_grid(ui, p, rect);
            let down: Vec<f32> = points.iter().map(|point| point.down).collect();
            let up: Vec<f32> = points.iter().map(|point| point.up).collect();
            let max = down
                .iter()
                .chain(up.iter())
                .copied()
                .fold(0.0_f32, f32::max)
                * 1.15;
            paint_area(ui, rect, &down, max, p.accent, 44, 2.0);
            paint_area(ui, rect, &up, max, p.cyan, 38, 1.8);
            ui.add_space(14.0);
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            ui.add_space(10.0);
            let avg_up = if points.is_empty() {
                0.0
            } else {
                points.iter().map(|point| point.up).sum::<f32>() / points.len() as f32
            };
            let avg_down = if points.is_empty() {
                0.0
            } else {
                points.iter().map(|point| point.down).sum::<f32>() / points.len() as f32
            };
            let texts = [
                ("Получено", bytes_f(snapshot.traffic_totals.down)),
                ("Отправлено", bytes_f(snapshot.traffic_totals.up)),
                (
                    "Средняя скорость",
                    format!("↑ {}  ↓ {}", rate_plain(avg_up), rate_plain(avg_down)),
                ),
            ];
            card_grid(ui, 3, 16.0, |ui, index| {
                let (label, value) = &texts[index];
                ui.label(
                    RichText::new(label.to_uppercase())
                        .size(9.5)
                        .color(p.faint)
                        .family(FontFamily::Name("Medium".into())),
                );
                ui.label(theme::semibold(value, 14.0));
            });
            ui.add_space(15.0);
            // `Frame` only wraps its content. Fill the rest of the fixed row
            // height so the card border lands on the same line as the
            // neighbouring card even when its content is shorter.
            ui.allocate_space(Vec2::new(0.0, ui.available_height().max(0.0)));
        });
}

fn route_card(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot) {
    let total = snapshot.traffic_totals.proxy_down
        + snapshot.traffic_totals.proxy_up
        + snapshot.traffic_totals.direct_down
        + snapshot.traffic_totals.direct_up;
    let proxy = snapshot.traffic_totals.proxy_down + snapshot.traffic_totals.proxy_up;
    let share = if total > 0.0 {
        Some((proxy / total * 100.0).round() as u32)
    } else {
        None
    };
    let current = snapshot.last_traffic_point();
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.set_min_height(OVERVIEW_ROW_H - 36.0);
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(theme::semibold("Маршруты", 13.5));
                    ui.label(
                        RichText::new("трафик через прокси и напрямую")
                            .size(11.0)
                            .color(p.faint),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Настроить →").size(11.5).color(p.faint),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        view.page = Page::Routing;
                    }
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(theme::semibold(
                    share
                        .map(|value| format!("{value}%"))
                        .unwrap_or_else(|| "—".into()),
                    40.0,
                ));
                ui.label(RichText::new("через прокси").size(11.5).color(p.faint));
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                if legend(ui, p.accent, "Прокси", &bytes_f(proxy)) {}
                if legend(ui, p.amber, "Напрямую", &bytes_f(total - proxy)) {}
            });
            ui.add_space(6.0);
            const ROUTE_FOOTER_H: f32 = 53.0;
            let chart_top = ui.cursor().top();
            let height = (ui.max_rect().bottom() - ROUTE_FOOTER_H - chart_top).max(0.0);
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
            let points = snapshot.traffic_points(60);
            let proxy_values: Vec<f32> = points
                .iter()
                .map(|point| point.proxy_down + point.proxy_up)
                .collect();
            let stack_values: Vec<f32> = points
                .iter()
                .map(|point| {
                    point.proxy_down + point.proxy_up + point.direct_down + point.direct_up
                })
                .collect();
            let max = stack_values.iter().copied().fold(0.0_f32, f32::max) * 1.2;
            paint_area(ui, rect, &stack_values, max, p.amber, 42, 1.6);
            paint_area(ui, rect, &proxy_values, max, p.accent, 48, 1.6);
            ui.add_space(10.0);
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            ui.add_space(28.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Прокси ↓ {} ↑ {}",
                        rate_plain(current.proxy_down),
                        rate_plain(current.proxy_up)
                    ))
                    .size(10.0)
                    .color(p.faint),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "Напрямую ↓ {} ↑ {}",
                            rate_plain(current.direct_down),
                            rate_plain(current.direct_up)
                        ))
                        .size(10.0)
                        .color(p.faint),
                    );
                });
            });
            ui.allocate_space(Vec2::new(0.0, ui.available_height().max(0.0)));
            let _ = snapshot;
        });
}

fn legend(ui: &mut Ui, color: Color32, label: &str, value: &str) -> bool {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
        ui.painter().rect_filled(rect, CornerRadius::same(2), color);
        ui.label(RichText::new(label).size(11.0).color(p_muted(ui)));
        ui.label(theme::semibold(value, 11.0));
    });
    false
}

fn p_muted(ui: &Ui) -> Color32 {
    Palette::from_ctx(ui.ctx()).muted
}

fn info_card(ui: &mut Ui, p: &Palette, snapshot: &Snapshot, engine: &Engine) {
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let session = snapshot
                .connected_at
                .map(|start| uptime(now_ms() - start))
                .unwrap_or_else(|| "—".into());
            let server = snapshot.active_server();
            let name = server
                .map(|server| plain_name(server))
                .unwrap_or_else(|| "Сервер не выбран".into());
            let meta = server
                .map(|server| {
                    format!(
                        "{} · {} · {}",
                        protocol_name(server.protocol),
                        security_short(server.security),
                        server_target(server)
                    )
                })
                .unwrap_or_else(|| "Добавьте подключение".into());
            let settings = &snapshot.config.settings;
            let ports = match settings.core {
                CoreKind::Singbox | CoreKind::Protogrid | CoreKind::ProtogridLite => {
                    format!("mixed:{}", settings.mixed_port)
                }
                CoreKind::Xray => format!(
                    "socks:{} · http:{}",
                    settings.socks_port, settings.http_port
                ),
            };
            let lan_tun = format!(
                "LAN: {} · TUN: {}",
                if settings.allow_lan {
                    "вкл"
                } else {
                    "нет"
                },
                if settings.tun_active() && !snapshot.tun_suspended {
                    "вкл"
                } else {
                    "нет"
                }
            );
            let core = snapshot.core(settings.core);
            let core_value = format!(
                "{} {}",
                settings.core.name(),
                core.and_then(|core| core.version.clone())
                    .unwrap_or_default()
            );
            let core_hint = format!(
                "{}маршрутизация: {}",
                snapshot
                    .pid
                    .map(|pid| format!("PID {pid} · "))
                    .unwrap_or_default(),
                match settings.final_action {
                    RuleAction::Proxy => "через прокси",
                    RuleAction::Direct => "напрямую",
                    RuleAction::Block => "блокировка",
                }
            );
            let cells = [
                ("Сессия", session.as_str(), "с момента подключения", true),
                ("Активный сервер", name.as_str(), meta.as_str(), false),
                ("Локально", ports.as_str(), lan_tun.as_str(), true),
                ("Ядро", core_value.as_str(), core_hint.as_str(), false),
            ];
            const COLUMNS: usize = 4;
            let start = ui.cursor().min;
            let width = ui.available_width();
            card_grid(ui, COLUMNS, 0.0, |ui, index| {
                let (label, value, hint, mono) = cells[index];
                Frame::new()
                    .inner_margin(Margin::symmetric(18, 15))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        info_cell(ui, p, label, value, hint, mono);
                    });
            });
            let bottom = ui.min_rect().bottom();
            for index in 1..COLUMNS {
                let x = start.x + width * index as f32 / COLUMNS as f32;
                ui.painter().line_segment(
                    [egui::pos2(x, start.y), egui::pos2(x, bottom)],
                    Stroke::new(1.0, p.line),
                );
            }
            let _ = engine;
        });
}

fn info_cell(ui: &mut Ui, p: &Palette, label: &str, value: &str, hint: &str, mono: bool) {
    ui.label(
        RichText::new(label.to_uppercase())
            .size(9.0)
            .color(p.faint)
            .family(FontFamily::Name("Medium".into())),
    );
    ui.add_space(2.0);
    let value_text = if mono {
        RichText::new(value).font(FontId::monospace(13.0))
    } else {
        theme::semibold(value, 14.0)
    };
    ui.add(egui::Label::new(value_text).truncate().selectable(false));
    ui.add_space(1.0);
    ui.add(
        egui::Label::new(RichText::new(hint).size(10.5).color(p.faint))
            .truncate()
            .selectable(false),
    );
}

/* -------------------------------------------------------------------------- */
/* Servers                                                                    */
/* -------------------------------------------------------------------------- */

fn search_box(ui: &mut Ui, p: &Palette, value: &mut String, hint: &str, width: f32) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::click());
    let radius = CornerRadius::same(8);
    ui.painter().rect(
        rect,
        radius,
        p.panel_2,
        Stroke::new(1.0, p.line),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 17.5, rect.center().y),
        Align2::CENTER_CENTER,
        egui_phosphor::regular::MAGNIFYING_GLASS,
        FontId::new(15.0, FontFamily::Proportional),
        p.faint,
    );
    let edit_rect = Rect::from_min_max(
        egui::pos2(rect.left() + 32.0, rect.top() + 3.0),
        egui::pos2(rect.right() - 10.0, rect.bottom() - 3.0),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(edit_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let edit = child.add(
        TextEdit::singleline(value)
            .hint_text(hint)
            .frame(egui::Frame::NONE)
            .desired_width(edit_rect.width()),
    );
    if response.clicked() {
        edit.request_focus();
    }
    edit.changed()
}

fn servers_page(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    let groups: Vec<String> = {
        let mut set = BTreeSet::new();
        for server in &snapshot.config.servers {
            set.insert(server_group(snapshot, server));
        }
        set.into_iter().collect()
    };
    let subtitle = format!(
        "{} подключений · {} {}",
        snapshot.config.servers.len(),
        groups.len(),
        plural(groups.len(), "группа", "группы", "групп")
    );
    page_head(ui, p, "Серверы", &subtitle, |ui| {
        if top_button(
            ui,
            p,
            egui_phosphor::regular::PLUS,
            "Добавить",
            BtnKind::Primary,
            true,
        )
        .clicked()
        {
            view.import_text.clear();
            view.modal = Some(ModalState::Import);
        }
        if top_button(
            ui,
            p,
            egui_phosphor::regular::ACTIVITY,
            "Проверить задержки",
            BtnKind::Ghost,
            !snapshot.config.servers.is_empty(),
        )
        .on_hover_text("TCP RTT напрямую и HTTP TTFB через узел")
        .clicked()
        {
            engine.ping_all();
        }
        search_box(ui, p, &mut view.search, "Поиск сервера…", 250.0);
    });

    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            Frame::new()
                .inner_margin(Margin::symmetric(16, 10))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        if ptab(
                            ui,
                            p,
                            "Все",
                            snapshot.config.servers.len(),
                            view.group.is_none(),
                        )
                        .clicked()
                        {
                            view.group = None;
                        }
                        for sub in &snapshot.config.subscriptions {
                            let count = snapshot
                                .config
                                .servers
                                .iter()
                                .filter(|server| {
                                    server.subscription_id.as_deref() == Some(sub.id.as_str())
                                })
                                .count();
                            if ptab(
                                ui,
                                p,
                                &sub.name,
                                count,
                                view.group.as_deref() == Some(sub.id.as_str()),
                            )
                            .clicked()
                            {
                                view.group = Some(sub.id.clone());
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if small_ghost(
                                ui,
                                p,
                                egui_phosphor::regular::ARROWS_DOWN_UP,
                                "Сортировка",
                            )
                            .clicked()
                            {
                                view.sort = match view.sort {
                                    SortMode::Server => SortMode::Name,
                                    SortMode::Name => SortMode::Latency,
                                    SortMode::Latency => SortMode::Delay,
                                    SortMode::Delay => SortMode::Server,
                                };
                            }
                        });
                    });
                });
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);

            if snapshot.config.servers.is_empty() {
                ui.add_space(10.0);
                empty_state(
                    ui,
                    p,
                    egui_phosphor::regular::HARD_DRIVES,
                    "Пока нет серверов",
                    "Вставьте share-ссылку, добавьте подписку или создайте сервер вручную.",
                    |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Импортировать ссылку")
                                        .size(11.5)
                                        .color(Color32::WHITE),
                                )
                                .fill(p.accent)
                                .corner_radius(8),
                            )
                            .clicked()
                        {
                            view.import_text.clear();
                            view.modal = Some(ModalState::Import);
                        }
                        if ui
                            .add(egui::Button::new("Добавить сервер").corner_radius(8))
                            .clicked()
                        {
                            let server = Server::new(Protocol::Vless);
                            view.server_alpn = server.alpn.join(", ");
                            view.server_draft = Some(server);
                            view.modal = Some(ModalState::Server);
                        }
                    },
                );
                ui.add_space(14.0);
                return;
            }

            let query = view.search.trim().to_lowercase();
            let mut visible: Vec<Server> = snapshot
                .config
                .servers
                .iter()
                .filter(|server| {
                    let group = server_group(snapshot, server);
                    if let Some(selected) = view.group.as_deref() {
                        if server.subscription_id.as_deref() != Some(selected) {
                            return false;
                        }
                    }
                    query.is_empty()
                        || server.name.to_lowercase().contains(&query)
                        || server.address.to_lowercase().contains(&query)
                        || group.to_lowercase().contains(&query)
                        || protocol_name(server.protocol)
                            .to_lowercase()
                            .contains(&query)
                })
                .cloned()
                .collect();
            match view.sort {
                SortMode::Server => {}
                SortMode::Name => visible.sort_by_key(|server| plain_name(server).to_lowercase()),
                SortMode::Latency => visible.sort_by_key(|server| {
                    snapshot
                        .rtt(&server.id)
                        .or_else(|| snapshot.delay(&server.id))
                        .unwrap_or(u32::MAX)
                }),
                SortMode::Delay => {
                    visible.sort_by_key(|server| snapshot.delay(&server.id).unwrap_or(u32::MAX))
                }
            }
            if visible.is_empty() {
                ui.add_space(10.0);
                empty_state(
                    ui,
                    p,
                    egui_phosphor::regular::FUNNEL,
                    "Ничего не найдено",
                    "Измените фильтр или выберите группу «Все».",
                    |ui| {
                        if ui
                            .add(egui::Button::new("Сбросить фильтр").corner_radius(8))
                            .clicked()
                        {
                            view.search.clear();
                            view.group = None;
                        }
                    },
                );
                ui.add_space(14.0);
                return;
            }

            let available = ui.available_width().max(880.0);
            let widths = TableWidths::new(available - 32.0);
            ScrollArea::both()
                .id_salt("servers-table")
                .auto_shrink([false, false])
                .max_height(ui.available_height() - 8.0)
                .show(ui, |ui| {
                    ui.set_min_width(available);
                    // Rows and separators must be flush; the default 7 px item
                    // spacing left gaps above/below the active row fill.
                    ui.spacing_mut().item_spacing.y = 0.0;
                    table_header(ui, p, view, &widths);
                    for (index, server) in visible.iter().enumerate() {
                        server_row(
                            ui,
                            p,
                            view,
                            snapshot,
                            engine,
                            server,
                            index,
                            visible.len(),
                            &widths,
                        );
                    }
                });
            ui.add_space(4.0);
        });
    ui.add_space(8.0);
    ui.label(
        RichText::new(format!(
            "{}  Двойной щелчок по строке выбирает сервер. Кнопка питания подключает ядро.",
            egui_phosphor::regular::INFO
        ))
        .size(10.0)
        .color(p.faint),
    );
}

fn ptab(ui: &mut Ui, p: &Palette, label: &str, count: usize, selected: bool) -> egui::Response {
    let label_font = FontId::proportional(12.0);
    let count_font = FontId::monospace(10.0);
    let count_text = count.to_string();
    let label_width = measure(ui, label, label_font.clone());
    let count_width = measure(ui, &count_text, count_font.clone());
    let width = 10.0 + label_width + 6.0 + count_width + 10.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());
    if selected {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), p.accent_soft);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), p.panel_2);
    }
    let color = if selected {
        p.accent_2
    } else if response.hovered() {
        p.text
    } else {
        p.faint
    };
    let y = rect.center().y;
    ui.painter().text(
        egui::pos2(rect.left() + 10.0, y),
        Align2::LEFT_CENTER,
        label,
        label_font,
        color,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 10.0 + label_width + 6.0, y),
        Align2::LEFT_CENTER,
        count_text,
        count_font,
        color.gamma_multiply(0.65),
    );
    response
}

struct TableWidths {
    index: f32,
    server: f32,
    protocol: f32,
    group: f32,
    rtt: f32,
    ttfb: f32,
    speed: f32,
    status: f32,
}

impl TableWidths {
    fn new(available: f32) -> Self {
        let index = 36.0;
        let protocol = 100.0;
        let group = 96.0;
        let rtt = 58.0;
        let ttfb = 74.0;
        let speed = 84.0;
        // Status owns the right edge (like the reference); row actions sit to
        // its left inside the same column.
        let status = 196.0;
        let server =
            (available - index - protocol - group - rtt - ttfb - speed - status).max(200.0);
        Self {
            index,
            server,
            protocol,
            group,
            rtt,
            ttfb,
            speed,
            status,
        }
    }
}

fn table_header(ui: &mut Ui, p: &Palette, view: &mut View, widths: &TableWidths) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 38.0), Sense::hover());
    ui.painter().rect_filled(rect, 0, p.panel_2);
    let inner = Rect::from_min_max(
        egui::pos2(rect.left() + 16.0, rect.top()),
        egui::pos2(rect.right() - 16.0, rect.bottom()),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 0.0;
    let cell = |ui: &mut Ui, width: f32, text: &str, right: bool| {
        ui.allocate_ui_with_layout(
            Vec2::new(width, 38.0),
            if right {
                Layout::right_to_left(Align::Center)
            } else {
                Layout::left_to_right(Align::Center)
            },
            |ui| {
                ui.set_min_width(width);
                ui.label(
                    RichText::new(text.to_uppercase())
                        .size(10.0)
                        .color(p.faint)
                        .family(FontFamily::Name("Medium".into())),
                );
            },
        );
    };
    cell(&mut child, widths.index, "#", false);
    let server_label = if view.sort == SortMode::Name {
        "Сервер ▾"
    } else {
        "Сервер"
    };
    let response = child.allocate_ui_with_layout(
        Vec2::new(widths.server, 38.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(widths.server);
            ui.label(RichText::new(server_label).size(10.0).color(
                if view.sort == SortMode::Name {
                    p.accent_2
                } else {
                    p.faint
                },
            ));
        },
    );
    if response.response.interact(Sense::click()).clicked() {
        view.sort = if view.sort == SortMode::Name {
            SortMode::Server
        } else {
            SortMode::Name
        };
    }
    cell(&mut child, widths.protocol, "Протокол", false);
    cell(&mut child, widths.group, "Группа", false);
    let rtt_label = if view.sort == SortMode::Latency {
        "RTT ▴"
    } else {
        "RTT"
    };
    let response = child
        .allocate_ui_with_layout(
            Vec2::new(widths.rtt, 38.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(widths.rtt);
                ui.label(RichText::new(rtt_label).size(10.0).color(
                    if view.sort == SortMode::Latency {
                        p.accent_2
                    } else {
                        p.faint
                    },
                ));
            },
        )
        .response
        .on_hover_text(
            "TCP RTT напрямую до адреса сервера: DNS и туннель не входят. \
             При включённом TUN не измеряется; за CDN это RTT до edge.",
        );
    if response.interact(Sense::click()).clicked() {
        view.sort = if view.sort == SortMode::Latency {
            SortMode::Server
        } else {
            SortMode::Latency
        };
    }
    let ttfb_label = if view.sort == SortMode::Delay {
        "TTFB ▴"
    } else {
        "TTFB"
    };
    let response = child
        .allocate_ui_with_layout(
            Vec2::new(widths.ttfb, 38.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(widths.ttfb);
                ui.label(RichText::new(ttfb_label).size(10.0).color(
                    if view.sort == SortMode::Delay {
                        p.accent_2
                    } else {
                        p.faint
                    },
                ));
            },
        )
        .response
        .on_hover_text(
            "HTTP TTFB через узел: полный запрос к URL проверки, а не RTT. \
             Включает установку туннеля, TLS и ответ целевого сайта.",
        );
    if response.interact(Sense::click()).clicked() {
        view.sort = if view.sort == SortMode::Delay {
            SortMode::Server
        } else {
            SortMode::Delay
        };
    }
    cell(&mut child, widths.speed, "Скорость", false);
    cell(&mut child, widths.status, "Статус", true);
    let (line, _) = ui.allocate_exact_size(Vec2::new(rect.width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0, p.line);
}

fn metric_cell(
    ui: &mut Ui,
    p: &Palette,
    width: f32,
    value: Option<u32>,
    loading: bool,
    via_node: bool,
    error: Option<&str>,
    empty_hint: &str,
) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 57.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(width);
            if loading && value.is_none() {
                ui.spinner();
            } else if let Some(value) = value {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let color = if via_node {
                        ttfb_color(p, value)
                    } else {
                        rtt_color(p, value)
                    };
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 3.0, color);
                    ui.label(
                        RichText::new(format!("{value}"))
                            .size(12.0)
                            .color(p.muted)
                            .family(FontFamily::Monospace),
                    );
                    ui.label(RichText::new("мс").size(9.5).color(p.faint));
                });
            } else {
                ui.label(
                    RichText::new("—")
                        .size(11.0)
                        .color(p.faint)
                        .family(FontFamily::Monospace),
                )
                .on_hover_text(error.unwrap_or(empty_hint));
            }
        },
    );
}

fn server_row(
    ui: &mut Ui,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    engine: &Engine,
    server: &Server,
    index: usize,
    total: usize,
    widths: &TableWidths,
) {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 57.0), Sense::click());
    let active = snapshot.config.active_server_id.as_deref() == Some(server.id.as_str());
    let hovered = ui.rect_contains_pointer(rect);
    if active {
        ui.painter().rect_filled(rect, 0, p.accent_soft);
    } else if hovered {
        ui.painter().rect_filled(rect, 0, p.panel_2);
    }
    if index + 1 < total {
        let (line, _) = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover());
        ui.painter().rect_filled(line, 0, p.line);
    }

    if response.double_clicked() {
        engine.set_active_server(&server.id);
    }

    let inner = Rect::from_min_max(
        egui::pos2(rect.left() + 16.0, rect.top()),
        egui::pos2(rect.right() - 16.0, rect.bottom()),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 0.0;

    child.allocate_ui_with_layout(
        Vec2::new(widths.index, 57.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(widths.index);
            ui.label(
                RichText::new(format!("{}", index + 1))
                    .size(11.0)
                    .color(p.faint)
                    .family(FontFamily::Monospace),
            );
        },
    );

    child.allocate_ui_with_layout(
        Vec2::new(widths.server, 57.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(widths.server);
            ui.spacing_mut().item_spacing.x = 11.0;
            let code = server_country(server);
            let flag = code
                .as_deref()
                .filter(|code| crate::flags::index(code).is_some());
            let (badge, _) = if flag.is_some() {
                ui.allocate_exact_size(Vec2::new(52.0, 30.0), Sense::hover())
            } else {
                ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover())
            };
            ui.painter().rect(
                badge,
                CornerRadius::same(9),
                p.panel_2,
                Stroke::new(1.0, p.line),
                egui::StrokeKind::Inside,
            );
            match (flag, code.as_deref()) {
                (Some(_), Some(code)) => {
                    let flag_rect = Rect::from_min_size(
                        egui::pos2(badge.left() + 5.0, badge.center().y - 7.5),
                        Vec2::new(20.0, 15.0),
                    );
                    paint_flag(ui, flag_rect, code);
                    ui.painter().text(
                        egui::pos2(flag_rect.right() + 5.0, badge.center().y),
                        Align2::LEFT_CENTER,
                        code,
                        FontId::monospace(10.0),
                        p.muted,
                    );
                }
                _ => {
                    ui.painter().text(
                        badge.center(),
                        Align2::CENTER_CENTER,
                        server_badge(server),
                        FontId::monospace(10.0),
                        p.muted,
                    );
                }
            }
            let name_font = FontId::new(13.0, FontFamily::Name("Semibold".into()));
            let address_font = FontId::new(10.5, FontFamily::Monospace);
            let name_height = ui.ctx().fonts_mut(|fonts| fonts.row_height(&name_font));
            let address_height = ui.ctx().fonts_mut(|fonts| fonts.row_height(&address_font));
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), name_height + 1.0 + address_height),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(
                        egui::Label::new(theme::semibold(plain_name(server), 13.0))
                            .truncate()
                            .selectable(false),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(server_target(server))
                                .size(10.5)
                                .color(p.faint)
                                .family(FontFamily::Monospace),
                        )
                        .truncate()
                        .selectable(false),
                    );
                },
            );
        },
    );

    child.allocate_ui_with_layout(
        Vec2::new(widths.protocol, 57.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(widths.protocol);
            let sub_font = FontId::new(10.0, FontFamily::Monospace);
            let sub_height = ui.ctx().fonts_mut(|fonts| fonts.row_height(&sub_font));
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 21.0 + 3.0 + sub_height),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    protocol_badge(ui, p, server.protocol);
                    ui.label(
                        RichText::new(format!(
                            "{} · {}",
                            security_short(server.security),
                            transport_short(server.transport)
                        ))
                        .size(10.0)
                        .color(p.faint)
                        .family(FontFamily::Monospace),
                    );
                },
            );
        },
    );

    child.allocate_ui_with_layout(
        Vec2::new(widths.group, 57.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(widths.group);
            ui.add(
                egui::Label::new(
                    RichText::new(server_group(snapshot, server))
                        .size(12.0)
                        .color(p.muted),
                )
                .truncate()
                .selectable(false),
            );
        },
    );

    metric_cell(
        &mut child,
        p,
        widths.rtt,
        snapshot.rtt(&server.id),
        snapshot.loading_pings.contains(&server.id),
        false,
        snapshot.rtt_error(&server.id),
        "RTT не измеряется при включённом TUN, а для UDP-сервера без TCP-порта его нет.",
    );
    metric_cell(
        &mut child,
        p,
        widths.ttfb,
        snapshot.delay(&server.id),
        snapshot.loading_pings.contains(&server.id),
        true,
        snapshot.delay_error(&server.id),
        "HTTP TTFB через узел появляется после подключения.",
    );

    child.allocate_ui_with_layout(
        Vec2::new(widths.speed, 57.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(widths.speed);
            if active && snapshot.is_connected() {
                let (value, unit) = rate(snapshot.traffic.down_bps as f32);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.label(
                        RichText::new(value)
                            .size(12.0)
                            .color(p.muted)
                            .family(FontFamily::Monospace),
                    );
                    ui.label(RichText::new(unit).size(9.5).color(p.faint));
                });
            } else {
                ui.label(
                    RichText::new("—")
                        .size(11.0)
                        .color(p.faint)
                        .family(FontFamily::Monospace),
                );
            }
        },
    );

    child.allocate_ui_with_layout(
        Vec2::new(widths.status, 57.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.set_min_width(widths.status);
            if active && snapshot.is_connected() {
                badge(ui, p, "Активен", p.green, p.green_soft, true);
            } else if active {
                badge(ui, p, "Выбран", p.faint, p.panel_2, true);
            } else {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Подключить").size(11.5).color(p.muted))
                            .fill(p.panel)
                            .stroke(Stroke::new(1.0, p.line))
                            .corner_radius(7)
                            .min_size(Vec2::new(0.0, 28.0)),
                    )
                    .clicked()
                {
                    engine.set_active_server(&server.id);
                }
            }
            // Row actions stay available, placed just left of the status.
            ui.add_space(10.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            if small_ghost(ui, p, egui_phosphor::regular::TRASH, "Удалить").clicked() {
                view.confirm = Some(Confirm {
                    title: "Удалить сервер?".into(),
                    message: format!("«{}» будет удалён из списка.", plain_name(server)),
                    label: "Удалить".into(),
                    danger: true,
                    action: ConfirmAction::DeleteServer(server.id.clone()),
                });
                view.modal = Some(ModalState::Confirm);
            }
            if small_ghost(ui, p, egui_phosphor::regular::PENCIL_SIMPLE, "Изменить").clicked()
            {
                view.server_draft = Some(server.clone());
                view.server_alpn = server.alpn.join(", ");
                view.modal = Some(ModalState::Server);
            }
            if small_ghost(ui, p, egui_phosphor::regular::ACTIVITY, "Замер")
                .on_hover_text("TCP RTT напрямую и HTTP TTFB через узел")
                .clicked()
            {
                engine.ping_server(&server.id);
            }
        },
    );
}

fn badge(ui: &mut Ui, _p: &Palette, text: &str, fg: Color32, bg: Color32, dot: bool) {
    // Fixed 23 px pill (`.badge` in the web concept). Painted manually so the
    // surrounding row layout cannot stretch it vertically.
    let font = FontId::new(10.5, FontFamily::Name("Medium".into()));
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let dot_space = if dot { 10.0 } else { 0.0 };
    let size = Vec2::new(galley.size().x + dot_space + 16.0, 23.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let radius = CornerRadius::same(6);
    ui.painter().rect_filled(rect, radius, bg);
    let mut x = rect.left() + 8.0;
    let center_y = rect.center().y;
    if dot {
        ui.painter()
            .circle_filled(egui::pos2(x + 2.5, center_y), 2.5, fg);
        x += dot_space;
    }
    ui.painter()
        .galley(egui::pos2(x, center_y - galley.size().y * 0.5), galley, fg);
}

/* -------------------------------------------------------------------------- */
/* Subscriptions                                                              */
/* -------------------------------------------------------------------------- */

fn subscriptions_page(
    ui: &mut Ui,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    engine: &Engine,
) {
    page_head(
        ui,
        p,
        "Подписки",
        "Ссылки, лимиты и автообновление",
        |ui| {
            if top_button(
                ui,
                p,
                egui_phosphor::regular::PLUS,
                "Добавить",
                BtnKind::Primary,
                true,
            )
            .clicked()
            {
                view.import_text.clear();
                view.modal = Some(ModalState::Import);
            }
        },
    );

    let subs = snapshot.config.subscriptions.clone();
    if subs.is_empty() {
        empty_state(
            ui,
            p,
            egui_phosphor::regular::STACK,
            "Подписок пока нет",
            "Добавьте ссылку — ProtoGrid загрузит серверы и данные о трафике.",
            |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Добавить").color(Color32::WHITE).size(11.5),
                        )
                        .fill(p.accent)
                        .corner_radius(8),
                    )
                    .clicked()
                {
                    view.import_text.clear();
                    view.modal = Some(ModalState::Import);
                }
            },
        );
        return;
    }

    for pair in subs.chunks(3) {
        card_grid(ui, 3, 14.0, |ui, index| {
            if let Some(sub) = pair.get(index) {
                subscription_card(ui, p, view, snapshot, engine, sub);
            }
        });
        ui.add_space(14.0);
    }
    add_subscription_tile(ui, p, view);
    let _ = engine;
}

fn subscription_card(
    ui: &mut Ui,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    engine: &Engine,
    sub: &Subscription,
) {
    let servers = snapshot
        .config
        .servers
        .iter()
        .filter(|server| server.subscription_id.as_deref() == Some(sub.id.as_str()))
        .count();
    let info = sub.userinfo.as_ref();
    let used = info.map(|info| info.used()).unwrap_or(0);
    let upload = info.map(|info| info.upload).unwrap_or(0);
    let download = info.map(|info| info.download).unwrap_or(0);
    let total = info.map(|info| info.total).unwrap_or(0);
    let remaining = total.saturating_sub(used);
    let percent = if total > 0 {
        (used.saturating_mul(100) / total).min(100)
    } else {
        0
    };
    let now = now_ms() / 1000;
    let expires_in = info
        .filter(|info| info.expire > 0)
        .map(|info| info.expire - now)
        .unwrap_or(0);
    let days_left = expires_in.div_euclid(86400);
    let expired = info
        .map(|info| info.expire > 0 && info.expire < now)
        .unwrap_or(false);
    let expiring = info
        .map(|info| info.expire > 0 && info.expire >= now && info.expire - now < 7 * 86400)
        .unwrap_or(false);
    let (status_text, status_fg, status_bg) = if sub.last_error.is_some() {
        ("Ошибка", p.red, p.red_soft)
    } else if expired {
        ("Истекла", p.red, p.red_soft)
    } else if expiring || (total > 0 && percent >= 90) {
        ("Истекает", p.amber, p.amber_soft)
    } else {
        ("Активна", p.green, p.green_soft)
    };
    let traffic = if used > 0 {
        bytes_compact(used)
    } else {
        "—".into()
    };
    let expires = info
        .map(|info| date(info.expire))
        .unwrap_or_else(|| "—".into());

    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .shadow(egui::epaint::Shadow {
            offset: [0, 1],
            blur: 2,
            spread: 0,
            color: Color32::from_black_alpha(60),
        })
        .inner_margin(Margin::same(17))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(190.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
                ui.painter()
                    .rect_filled(icon_rect, CornerRadius::same(10), p.accent_soft);
                ui.painter().text(
                    icon_rect.center(),
                    Align2::CENTER_CENTER,
                    egui_phosphor::regular::STACK,
                    FontId::new(17.0, FontFamily::Proportional),
                    p.accent_2,
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.add(
                        egui::Label::new(theme::semibold(clean_label(&sub.name), 13.5))
                            .truncate()
                            .selectable(false),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(protogrid_core::subscription::display_url(&sub.url))
                                .size(10.5)
                                .color(p.faint)
                                .family(FontFamily::Monospace),
                        )
                        .truncate()
                        .selectable(false),
                    );
                    if !sub.metadata.description.trim().is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&sub.metadata.description)
                                    .size(10.5)
                                    .color(p.muted),
                            )
                            .truncate()
                            .show_tooltip_when_elided(true)
                            .selectable(false),
                        );
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    badge(ui, p, status_text, status_fg, status_bg, true);
                });
            });
            if !sub.metadata.announce.trim().is_empty() {
                ui.add_space(9.0);
                Frame::new()
                    .fill(p.accent_soft)
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(egui_phosphor::regular::INFO)
                                    .size(11.0)
                                    .color(p.accent_2),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&sub.metadata.announce)
                                        .size(10.5)
                                        .color(p.text),
                                )
                                .truncate()
                                .show_tooltip_when_elided(true)
                                .selectable(false),
                            );
                        });
                    });
            }
            ui.add_space(13.0);
            let boxes = [
                ("Серверы", servers.to_string()),
                ("Трафик", traffic),
                (
                    "Остаток",
                    if total > 0 {
                        bytes_compact(remaining)
                    } else {
                        "—".into()
                    },
                ),
                (
                    "Отдано",
                    if upload > 0 {
                        bytes_compact(upload)
                    } else {
                        "—".into()
                    },
                ),
                (
                    "Получено",
                    if download > 0 {
                        bytes_compact(download)
                    } else {
                        "—".into()
                    },
                ),
                ("До", expires),
            ];
            for row in 0..2 {
                if row > 0 {
                    ui.add_space(7.0);
                }
                card_grid(ui, 3, 7.0, |ui, index| {
                    let (label, value) = &boxes[row * 3 + index];
                    mini_box(ui, p, label, value);
                });
            }
            ui.add_space(13.0);

            let percent_text = if total > 0 {
                format!("{percent}%")
            } else {
                String::new()
            };
            let percent_font = FontId::new(10.5, FontFamily::Monospace);
            let percent_width = if total > 0 {
                measure(ui, &percent_text, percent_font.clone())
            } else {
                0.0
            };
            let left_width = (ui.available_width() - percent_width - 10.0).max(20.0);
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(left_width, 0.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_max_width(left_width);
                        let (text, color) = if let Some(error) = &sub.last_error {
                            (
                                format!("{}  {error}", egui_phosphor::regular::WARNING),
                                p.red,
                            )
                        } else if total > 0 {
                            let mut text = format!(
                                "Лимит {} · осталось {}",
                                bytes_compact(total),
                                bytes_compact(remaining)
                            );
                            if expires_in > 0 {
                                text.push_str(&format!(" · {} дн.", days_left.max(0)));
                            }
                            (text, p.faint)
                        } else if expires_in > 0 {
                            (format!("Осталось {} дн.", days_left.max(0)), p.faint)
                        } else {
                            ("Провайдер не передаёт статистику".into(), p.faint)
                        };
                        let response = ui.add(
                            egui::Label::new(RichText::new(text).size(10.5).color(color))
                                .truncate()
                                // An error gets its own tooltip below; the
                                // built-in "show full text" one would stack on
                                // top of it.
                                .show_tooltip_when_elided(sub.last_error.is_none())
                                .selectable(false),
                        );
                        if let Some(error) = &sub.last_error {
                            response.on_hover_text(error);
                        }
                    },
                );
                if total > 0 {
                    ui.label(
                        RichText::new(percent_text)
                            .font(percent_font)
                            .color(p.muted),
                    );
                }
            });
            ui.add_space(6.0);
            let fraction = if total > 0 {
                used as f32 / total as f32
            } else {
                0.0
            };
            progress_bar(
                ui,
                p,
                fraction,
                if fraction > 0.9 {
                    p.red
                } else if fraction > 0.75 {
                    p.amber
                } else {
                    p.accent
                },
            );
            ui.add_space(6.0);
            let interval = match sub.metadata.update_interval_hours {
                0 => 12,
                hours => hours,
            };
            let mut updated = sub
                .last_updated
                .map(|time| format!("Обновлено {}", date(time)))
                .unwrap_or_else(|| "Ещё не обновлялась".into());
            if sub.auto_update && snapshot.config.settings.auto_update_subscriptions {
                updated.push_str(&format!(" · каждые {interval} ч"));
            }
            ui.add(
                egui::Label::new(RichText::new(updated).size(10.0).color(p.faint))
                    .truncate()
                    .selectable(false),
            );
            ui.add_space(10.0);
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Автообновление").size(11.0).color(p.muted));
                let mut auto = sub.auto_update;
                if switch(ui, p, &mut auto) {
                    engine.set_subscription_auto_update(&sub.id, auto);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    if small_ghost(ui, p, egui_phosphor::regular::TRASH, "Удалить").clicked()
                    {
                        view.confirm = Some(Confirm {
                            title: "Удалить подписку?".into(),
                            message: format!("«{}» и её серверы будут удалены.", sub.name),
                            label: "Удалить".into(),
                            danger: true,
                            action: ConfirmAction::DeleteSubscription(sub.id.clone()),
                        });
                        view.modal = Some(ModalState::Confirm);
                    }
                    if small_ghost(ui, p, egui_phosphor::regular::PENCIL_SIMPLE, "Изменить")
                        .clicked()
                    {
                        view.subscription_edit = Some(sub.id.clone());
                        view.subscription_name = sub.name.clone();
                        view.subscription_url = sub.url.clone();
                        view.modal = Some(ModalState::Subscription);
                    }
                    let busy = snapshot.busy(&format!("sub-{}", sub.id));
                    if small_ghost(
                        ui,
                        p,
                        if busy {
                            egui_phosphor::regular::CIRCLE_NOTCH
                        } else {
                            egui_phosphor::regular::ARROWS_CLOCKWISE
                        },
                        "Обновить",
                    )
                    .clicked()
                    {
                        engine.refresh_subscription(sub.id.clone());
                    }
                    if !sub.metadata.support_url.trim().is_empty()
                        && small_ghost(ui, p, egui_phosphor::regular::QUESTION, "Поддержка")
                            .clicked()
                    {
                        engine.open_url(sub.metadata.support_url.clone());
                    }
                    if !sub.metadata.web_page_url.trim().is_empty()
                        && small_ghost(ui, p, egui_phosphor::regular::GLOBE, "Сайт провайдера")
                            .clicked()
                    {
                        engine.open_url(sub.metadata.web_page_url.clone());
                    }
                });
            });
        });
}

fn add_subscription_tile(ui: &mut Ui, p: &Palette, view: &mut View) {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 74.0), Sense::click());
    let hovered = response.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(14), p.accent_soft);
    }
    dashed_round_rect(
        ui.painter(),
        rect,
        14.0,
        Stroke::new(
            1.0,
            if hovered {
                p.accent_line
            } else {
                p.line_strong
            },
        ),
    );
    let fg = if hovered { p.accent_2 } else { p.faint };
    ui.painter().text(
        egui::pos2(rect.left() + 30.0, rect.center().y),
        Align2::CENTER_CENTER,
        egui_phosphor::regular::PLUS,
        FontId::new(20.0, FontFamily::Proportional),
        fg,
    );
    let label_font = FontId::new(13.0, FontFamily::Name("Medium".into()));
    let hint_font = FontId::new(11.5, FontFamily::Proportional);
    let label = ui
        .painter()
        .layout_no_wrap("Добавить".to_owned(), label_font, fg);
    let hint =
        ui.painter()
            .layout_no_wrap("URL подписки или ссылка".to_owned(), hint_font, p.faint);
    let x = rect.left() + 50.0;
    ui.painter().galley(
        egui::pos2(x, rect.center().y - label.size().y * 0.5),
        label.clone(),
        fg,
    );
    ui.painter().galley(
        egui::pos2(
            x + label.size().x + 12.0,
            rect.center().y - hint.size().y * 0.5,
        ),
        hint.clone(),
        p.faint,
    );
    if response.clicked() {
        view.subscription_edit = None;
        view.import_text.clear();
        view.modal = Some(ModalState::Import);
    }
}

fn mini_box(ui: &mut Ui, p: &Palette, label: &str, value: &str) {
    Frame::new()
        .fill(p.panel_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(8)
        .inner_margin(Margin::symmetric(9, 7))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(
                RichText::new(label.to_uppercase())
                    .size(9.0)
                    .color(p.faint)
                    .family(FontFamily::Name("Medium".into())),
            );
            ui.add(
                egui::Label::new(theme::semibold(value, 12.0))
                    .truncate()
                    .selectable(false),
            );
        });
}

/* -------------------------------------------------------------------------- */
/* Routing                                                                    */
/* -------------------------------------------------------------------------- */

fn routing_page(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    let preset = active_preset(snapshot);
    let locked = preset.is_builtin();
    page_head(
        ui,
        p,
        "Маршрутизация",
        "Профиль решает судьбу всего трафика, правила уточняют её для отдельных сайтов и адресов",
        |ui| {
            let response = top_button(
                ui,
                p,
                egui_phosphor::regular::PLUS,
                "Добавить правило",
                BtnKind::Primary,
                !locked,
            )
            .on_disabled_hover_text("Правила профиля защищены — сначала создайте свой профиль");
            if response.clicked() {
                view.rule_draft = Some(RoutingRule {
                    id: String::new(),
                    name: String::new(),
                    enabled: true,
                    action: RuleAction::Proxy,
                    kind: RuleKind::DomainSuffix,
                    value: String::new(),
                });
                view.modal = Some(ModalState::Rule);
            }
        },
    );

    let cards = routing_cards();
    let profiles = snapshot.config.custom_profiles.as_slice();
    let total = cards.len() + profiles.len() + 1;
    cards_grid(ui, 3, 12.0, total, |ui, index| {
        if index < cards.len() {
            preset_card(ui, p, &cards[index], snapshot, engine);
        } else if index < cards.len() + profiles.len() {
            let profile = &profiles[index - cards.len()];
            custom_profile_card(ui, p, profile, snapshot, engine);
        } else {
            new_profile_card(ui, p, view);
        }
    });
    ui.add_space(14.0);
    let tun_on = tun_active(snapshot);

    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            Frame::new()
                .inner_margin(Margin::symmetric(18, 16))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(theme::semibold("Правила", 13.5));
                            ui.label(
                                RichText::new(
                                    "Применяются сверху вниз, первое совпадение выигрывает",
                                )
                                .size(11.0)
                                .color(p.faint),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(profile) = snapshot.config.active_custom_profile() {
                                badge(ui, p, &profile.name, p.amber, p.amber_soft, true);
                                if small_ghost(
                                    ui,
                                    p,
                                    egui_phosphor::regular::PENCIL_SIMPLE,
                                    "Переименовать",
                                )
                                .clicked()
                                {
                                    view.profile_draft =
                                        Some((profile.id.clone(), profile.name.clone()));
                                    view.modal = Some(ModalState::ProfileName);
                                }
                                if small_ghost(ui, p, egui_phosphor::regular::TRASH, "Удалить")
                                    .clicked()
                                {
                                    view.confirm = Some(Confirm {
                                        title: "Удалить профиль?".into(),
                                        message: format!(
                                            "«{}» и его правила будут удалены. Остальные профили \
                                             останутся.",
                                            profile.name
                                        ),
                                        label: "Удалить".into(),
                                        danger: true,
                                        action: ConfirmAction::DeleteRoutingProfile(
                                            profile.id.clone(),
                                        ),
                                    });
                                    view.modal = Some(ModalState::Confirm);
                                }
                            }
                            badge(
                                ui,
                                p,
                                &format!(
                                    "{} {}",
                                    snapshot.config.rules.len(),
                                    plural(
                                        snapshot.config.rules.len(),
                                        "правило",
                                        "правила",
                                        "правил"
                                    )
                                ),
                                p.accent_2,
                                p.accent_soft,
                                false,
                            );
                        });
                    });
                });
            if locked {
                Frame::new()
                    .fill(p.panel_2)
                    .inner_margin(Margin::symmetric(18, 11))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(egui_phosphor::regular::LOCK_SIMPLE)
                                    .size(14.0)
                                    .color(p.amber),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "Профиль «{}» — готовый набор, правила изменить нельзя",
                                    preset.label()
                                ))
                                .size(12.0)
                                .color(p.muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if action_button(
                                    ui,
                                    p,
                                    egui_phosphor::regular::COPY_SIMPLE,
                                    "Создать свой профиль…",
                                    BtnKind::Outline,
                                )
                                .on_hover_text(
                                    "Откроет выбор: скопировать правила выбранного профиля \
                                     или начать с пустого",
                                )
                                .clicked()
                                {
                                    view.modal = Some(ModalState::NewProfile);
                                }
                            });
                        });
                    });
            }
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            rules_header(ui, p);
            let rules = snapshot.config.rules.clone();
            for (index, rule) in rules.iter().enumerate() {
                rule_row(
                    ui,
                    p,
                    view,
                    engine,
                    &RuleRow {
                        rule,
                        index,
                        total: rules.len(),
                        locked,
                        tun_active: tun_on,
                    },
                );
            }
            if rules.is_empty() {
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("Правил пока нет").size(12.5).color(p.faint));
                });
                ui.add_space(30.0);
            }
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Если ни одно правило не совпало")
                                .size(12.0)
                                .color(p.muted),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_enabled_ui(!locked, |ui| {
                                egui::ComboBox::from_id_salt("final_action")
                                    .selected_text(rule_action_label(
                                        snapshot.config.settings.final_action,
                                    ))
                                    .width(170.0)
                                    .show_ui(ui, |ui| {
                                        for action in [
                                            RuleAction::Proxy,
                                            RuleAction::Direct,
                                            RuleAction::Block,
                                        ] {
                                            if ui
                                                .selectable_label(
                                                    snapshot.config.settings.final_action == action,
                                                    rule_action_label(action),
                                                )
                                                .clicked()
                                            {
                                                engine.set_final_action(action);
                                            }
                                        }
                                    });
                            });
                        });
                    });
                });
        });
}

/// Vertical fade from `color` at the top to transparent at `stop` of the height,
/// clipped to a rounded rectangle. Mirrors the CSS gradient of the active preset
/// card in the web concept (`linear-gradient(180deg, accent-soft, transparent 80%)`).
fn paint_vertical_fade(
    painter: &egui::Painter,
    rect: Rect,
    color: Color32,
    stop: f32,
    radius: f32,
) {
    let height = rect.height();
    if height <= 0.0 || color.a() == 0 {
        return;
    }
    let radius = radius.min(rect.width() * 0.5).min(height * 0.5);
    let stop = stop.clamp(0.01, 1.0);
    // `Color32` stores premultiplied channels; take the straight sRGB values so
    // each strip recomputes the same tint with a lower alpha.
    let [red, green, blue, alpha] = color.to_srgba_unmultiplied();
    let alpha = alpha as f32;
    for row in 0..height.ceil() as usize {
        let y0 = rect.top() + row as f32;
        let y1 = (y0 + 1.0).min(rect.bottom());
        let mid = (y0 + y1) * 0.5;
        let t = ((mid - rect.top()) / height).min(stop) / stop;
        let a = (alpha * (1.0 - t)).round() as u8;
        if a == 0 {
            continue;
        }
        let inset = if mid < rect.top() + radius {
            let dy = rect.top() + radius - mid;
            radius - (radius * radius - dy * dy).max(0.0).sqrt()
        } else if mid > rect.bottom() - radius {
            let dy = mid - (rect.bottom() - radius);
            radius - (radius * radius - dy * dy).max(0.0).sqrt()
        } else {
            0.0
        };
        if rect.width() <= inset * 2.0 {
            continue;
        }
        painter.rect_filled(
            Rect::from_min_max(
                egui::pos2(rect.left() + inset, y0),
                egui::pos2(rect.right() - inset, y1),
            ),
            0,
            Color32::from_rgba_unmultiplied(red, green, blue, a),
        );
    }
}

/// TUN can only intercept traffic with a core that supports it.
fn tun_supported(snapshot: &Snapshot) -> bool {
    let settings = &snapshot.config.settings;
    snapshot
        .core(settings.core)
        .map(|core| core.features.tun)
        .unwrap_or_else(|| settings.core.is_singbox_like())
}

/// TUN is available: the core supports it and the process has the privileges.
fn tun_ready(snapshot: &Snapshot) -> bool {
    tun_supported(snapshot) && crate::engine::is_elevated()
}

/// TUN is on and the selected core can provide it in this session.
fn tun_active(snapshot: &Snapshot) -> bool {
    snapshot.config.settings.tun_enabled && !snapshot.tun_suspended && tun_ready(snapshot)
}

/// The preset the UI should highlight: the stored choice, or a guess for
/// configs written before the choice was persisted.
fn active_preset(snapshot: &Snapshot) -> RoutingPreset {
    snapshot.config.settings.routing_preset.unwrap_or_else(|| {
        detect_preset(
            &snapshot.config.rules,
            snapshot.config.settings.final_action,
        )
    })
}

/// Text shown on a routing preset card. Lives in `routing_page` so the copy
/// stays next to the presets it describes.
struct PresetCard {
    id: &'static str,
    title: &'static str,
    text: String,
    hint: String,
}

/// The three built-in presets. The own profile gets a separate wide card below.
fn routing_cards() -> [PresetCard; 3] {
    [
        PresetCard {
            id: "bypass",
            title: "Жизнь в РФ",
            text: "Сайты РФ и локальная сеть — напрямую, реклама — блок, остальное — через прокси"
                .into(),
            hint: "11 правил, первое совпадение выигрывает:\n\
                   • приватные IP и локальные домены → напрямую\n\
                   • Cloudflare, .market, маркетплейсы аккаунтов и список РКН → через прокси\n\
                   • geoip ru и category-ru → напрямую\n\
                   • category-ads-all → блок\n\
                   • Discord.exe и Telegram.exe → через прокси (нужен TUN)\n\
                   Остальное идёт через активный сервер."
                .into(),
        },
        PresetCard {
            id: "global",
            title: "Глобальный прокси",
            text: "Весь трафик через выбранный сервер, кроме локальной сети".into(),
            hint: "1 правило: приватные IP → напрямую, чтобы работали роутер, \
                   принтеры и локальные сервисы.\n\
                   Всё остальное, включая сайты РФ, идёт через активный сервер. \
                   Блокировка рекламы не включена."
                .into(),
        },
        PresetCard {
            id: "direct",
            title: "Прямой",
            text: "Прокси выключен: весь трафик идёт напрямую".into(),
            hint: "Прокси не используется, маршрутизация не применяется.\n\
                   Список активных правил очищается, но свои профили остаются \
                   и к ним можно вернуться."
                .into(),
        },
    ]
}

/// Grid that lays `count` cards in rows of `columns`, unlike [`card_grid`]
/// which only accepts a fixed cell count.
fn cards_grid(
    ui: &mut Ui,
    columns: usize,
    gap: f32,
    count: usize,
    mut add: impl FnMut(&mut Ui, usize),
) {
    if columns == 0 || count == 0 {
        return;
    }
    let available = ui.available_width();
    let width = ((available - gap * columns.saturating_sub(1) as f32) / columns as f32).max(1.0);
    let inherited_spacing = ui.spacing().item_spacing;
    let mut index = 0;
    while index < count {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for column in 0..columns {
                if index >= count {
                    break;
                }
                if column > 0 {
                    ui.add_space(gap);
                }
                ui.allocate_ui_with_layout(
                    Vec2::new(width, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing = inherited_spacing;
                        ui.set_min_width(width);
                        ui.set_max_width(width);
                        add(ui, index);
                    },
                );
                index += 1;
            }
        });
        if index < count {
            ui.add_space(gap);
        }
    }
}

/// Card for a user-created profile. Same size as the built-in preset cards.
fn custom_profile_card(
    ui: &mut Ui,
    p: &Palette,
    profile: &CustomProfile,
    snapshot: &Snapshot,
    engine: &Engine,
) {
    let active = snapshot.config.settings.routing_preset == Some(RoutingPreset::Custom)
        && snapshot.config.settings.custom_profile_id.as_deref() == Some(profile.id.as_str());
    let count = rules_count_label(profile.rules.len());
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 82.0), Sense::click());
    let radius = CornerRadius::same(12);
    if active {
        paint_vertical_fade(ui.painter(), rect, p.accent_soft, 0.8, 12.0);
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, p.accent),
            egui::StrokeKind::Inside,
        );
    } else {
        ui.painter().rect(
            rect,
            radius,
            p.panel,
            Stroke::new(1.0, p.line),
            egui::StrokeKind::Inside,
        );
    }
    let inner = rect.shrink(15.0);
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Min)),
    );
    child.spacing_mut().item_spacing.x = 12.0;
    let (radio, _) = child.allocate_exact_size(Vec2::splat(19.0), Sense::hover());
    if active {
        child.painter().circle_filled(radio.center(), 9.5, p.accent);
        child.painter().text(
            radio.center(),
            Align2::CENTER_CENTER,
            egui_phosphor::regular::CHECK,
            FontId::new(11.0, FontFamily::Proportional),
            Color32::WHITE,
        );
    } else {
        child
            .painter()
            .circle_stroke(radio.center(), 9.0, Stroke::new(1.5, p.line_strong));
    }
    let remaining = child.available_width();
    child.allocate_ui_with_layout(
        Vec2::new(remaining, 0.0),
        Layout::top_down(Align::Min),
        |ui| {
            ui.set_max_width(remaining);
            ui.add(
                egui::Label::new(theme::semibold(&profile.name, 13.0))
                    .truncate()
                    .selectable(false),
            );
            ui.add(egui::Label::new(RichText::new(count).size(11.0).color(p.faint)).truncate());
        },
    );
    if response.clicked() && !active {
        engine.activate_custom_profile(&profile.id);
    }
    response.on_hover_text(if active {
        "Профиль применяется сейчас. Название и удаление — в строке «Правила» ниже."
    } else {
        "Применит правила этого профиля."
    });
}

/// Dashed-looking "create profile" card, sized like the preset cards.
fn new_profile_card(ui: &mut Ui, p: &Palette, view: &mut View) {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 82.0), Sense::click());
    let radius = CornerRadius::same(12);
    let fill = if response.hovered() {
        p.panel_2
    } else {
        p.panel
    };
    ui.painter().rect(
        rect,
        radius,
        fill,
        Stroke::new(1.0, p.line),
        egui::StrokeKind::Inside,
    );
    let inner = rect.shrink(15.0);
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Min)),
    );
    child.spacing_mut().item_spacing.x = 12.0;
    let (icon, _) = child.allocate_exact_size(Vec2::splat(19.0), Sense::hover());
    child.painter().circle_filled(icon.center(), 9.5, p.panel_2);
    child.painter().text(
        icon.center(),
        Align2::CENTER_CENTER,
        egui_phosphor::regular::PLUS,
        FontId::new(11.0, FontFamily::Proportional),
        p.text,
    );
    let remaining = child.available_width();
    child.allocate_ui_with_layout(
        Vec2::new(remaining, 0.0),
        Layout::top_down(Align::Min),
        |ui| {
            ui.set_max_width(remaining);
            ui.add(
                egui::Label::new(theme::semibold("Новый профиль", 13.0))
                    .truncate()
                    .selectable(false),
            );
            ui.add(
                egui::Label::new(
                    RichText::new("Копия правил или пустой")
                        .size(11.0)
                        .color(p.faint),
                )
                .truncate()
                .selectable(false),
            );
        },
    );
    if response.clicked() {
        view.modal = Some(ModalState::NewProfile);
    }
    response
        .on_hover_text("Откроет выбор: скопировать текущие правила или начать с пустого профиля.");
}

fn rules_count_label(count: usize) -> String {
    format!(
        "{} {}",
        count,
        plural(count, "правило", "правила", "правил")
    )
}

fn preset_card(ui: &mut Ui, p: &Palette, card: &PresetCard, snapshot: &Snapshot, engine: &Engine) {
    let preset = active_preset(snapshot);
    let active = RoutingPreset::from_id(card.id) == Some(preset);
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 82.0), Sense::click());
    let radius = CornerRadius::same(12);
    if active {
        paint_vertical_fade(ui.painter(), rect, p.accent_soft, 0.8, 12.0);
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, p.accent),
            egui::StrokeKind::Inside,
        );
    } else {
        ui.painter().rect(
            rect,
            radius,
            p.panel,
            Stroke::new(1.0, p.line),
            egui::StrokeKind::Inside,
        );
    }
    let inner = rect.shrink(15.0);
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Min)),
    );
    child.spacing_mut().item_spacing.x = 12.0;
    let (radio, _) = child.allocate_exact_size(Vec2::splat(19.0), Sense::hover());
    if active {
        child.painter().circle_filled(radio.center(), 9.5, p.accent);
        child.painter().text(
            radio.center(),
            Align2::CENTER_CENTER,
            egui_phosphor::regular::CHECK,
            FontId::new(11.0, FontFamily::Proportional),
            Color32::WHITE,
        );
    } else {
        child
            .painter()
            .circle_stroke(radio.center(), 9.0, Stroke::new(1.5, p.line_strong));
    }
    let remaining = child.available_width();
    child.allocate_ui_with_layout(
        Vec2::new(remaining, 0.0),
        Layout::top_down(Align::Min),
        |ui| {
            ui.set_max_width(remaining);
            ui.add(egui::Label::new(theme::semibold(card.title, 13.0)).selectable(false));
            ui.add(
                egui::Label::new(RichText::new(&card.text).size(11.0).color(p.faint))
                    .selectable(false),
            );
        },
    );
    let clicked = response.clicked();
    let tip = format!(
        "{}\n\nПравила профиля заменят активные. Свои профили остаются — к ним \
         можно вернуться.",
        card.hint
    );
    response.on_hover_text(tip);
    if clicked && !active {
        engine.apply_routing_preset(card.id);
    }
}

fn rule_display_name(rule: &RoutingRule) -> String {
    let name = rule.name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    let value = rule.value.trim();
    if value.is_empty() {
        return "Без названия".into();
    }
    let first = value.split(',').next().unwrap_or(value).trim();
    format!("{}: {}", rule_kind_label(rule.kind), truncate(first, 26))
}

fn rules_header(ui: &mut Ui, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover());
    ui.painter().rect_filled(rect, 0, p.panel_2);
    let inner = Rect::from_min_max(
        egui::pos2(rect.left() + 16.0, rect.top()),
        egui::pos2(rect.right() - 16.0, rect.bottom()),
    );
    let inner_width = inner.width();
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 0.0;
    let font = FontId::new(10.0, FontFamily::Name("Medium".into()));
    for (width, text) in [
        (160.0, "НАЗВАНИЕ"),
        (110.0, "ТИП"),
        ((inner_width - 586.0).max(160.0), "ЗНАЧЕНИЕ"),
        (120.0, "ДЕЙСТВИЕ"),
        (80.0, "ВКЛЮЧЕНО"),
        (116.0, ""),
    ] {
        child.allocate_ui_with_layout(
            Vec2::new(width, 34.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(width);
                ui.label(
                    RichText::new(text)
                        .size(10.0)
                        .color(p.faint)
                        .font(font.clone()),
                );
            },
        );
    }
    let (line, _) = ui.allocate_exact_size(Vec2::new(rect.width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0, p.line);
}

/// One row of the rules table. Bundled because the row needs both its
/// position and whether the active profile allows edits.
struct RuleRow<'a> {
    rule: &'a RoutingRule,
    index: usize,
    total: usize,
    locked: bool,
    tun_active: bool,
}

fn rule_row(ui: &mut Ui, p: &Palette, view: &mut View, engine: &Engine, row: &RuleRow) {
    let RuleRow {
        rule,
        index,
        total,
        locked,
        tun_active,
    } = *row;
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 50.0), Sense::click());
    if ui.rect_contains_pointer(rect) {
        ui.painter().rect_filled(rect, 0, p.panel_2);
    }
    if index + 1 < total {
        let (line, _) = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover());
        ui.painter().rect_filled(line, 0, p.line);
    }
    let inner = Rect::from_min_max(
        egui::pos2(rect.left() + 16.0, rect.top()),
        egui::pos2(rect.right() - 16.0, rect.bottom()),
    );
    let inner_width = inner.width();
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 0.0;
    child.allocate_ui_with_layout(
        Vec2::new(160.0, 50.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(160.0);
            let title = rule_display_name(rule);
            ui.add(
                egui::Label::new(theme::semibold(&title, 11.5).color(p.text))
                    .truncate()
                    // `Label` already shows its own tooltip when elided; keep a
                    // single one from the explicit `on_hover_text` below.
                    .show_tooltip_when_elided(false)
                    .selectable(false),
            )
            .on_hover_text(title);
        },
    );
    child.allocate_ui_with_layout(
        Vec2::new(110.0, 50.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(110.0);
            let kind_text = if rule.kind == RuleKind::ProcessName {
                format!("{} · TUN", rule_kind_label(rule.kind).to_uppercase())
            } else {
                rule_kind_label(rule.kind).to_uppercase()
            };
            ui.label(
                RichText::new(kind_text)
                    .size(9.5)
                    .color(p.faint)
                    .family(FontFamily::Monospace),
            );
        },
    );
    child.allocate_ui_with_layout(
        Vec2::new((inner_width - 586.0).max(160.0), 50.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(ui.available_width());
            let value = if rule.value.trim().is_empty() {
                "—".to_string()
            } else {
                rule.value.clone()
            };
            ui.add(
                egui::Label::new(
                    RichText::new(value)
                        .size(11.5)
                        .color(p.muted)
                        .family(FontFamily::Monospace),
                )
                .truncate()
                .selectable(false),
            );
        },
    );
    child.allocate_ui_with_layout(
        Vec2::new(120.0, 50.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(120.0);
            action_badge(ui, p, rule.action);
        },
    );
    child.allocate_ui_with_layout(
        Vec2::new(80.0, 50.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(80.0);
            let process_rule = rule.kind == RuleKind::ProcessName;
            let can_toggle = !locked && (!process_rule || tun_active);
            let mut enabled = rule.enabled && (!process_rule || tun_active);
            ui.add_enabled_ui(can_toggle, |ui| {
                if switch_small(ui, p, &mut enabled) {
                    let mut copy = rule.clone();
                    copy.enabled = enabled;
                    engine.save_rule(copy);
                }
            });
        },
    );
    child.allocate_ui_with_layout(
        Vec2::new(116.0, 50.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.set_min_width(116.0);
            ui.spacing_mut().item_spacing.x = 1.0;
            ui.add_enabled_ui(!locked, |ui| {
                if small_ghost(ui, p, egui_phosphor::regular::TRASH, "Удалить")
                    .on_disabled_hover_text(locked_hint())
                    .clicked()
                {
                    view.confirm = Some(Confirm {
                        title: "Удалить правило?".into(),
                        message: format!(
                            "Правило «{}» перестанет применяться.",
                            rule_display_name(rule)
                        ),
                        label: "Удалить".into(),
                        danger: true,
                        action: ConfirmAction::DeleteRule(rule.id.clone()),
                    });
                    view.modal = Some(ModalState::Confirm);
                }
                if small_ghost(ui, p, egui_phosphor::regular::PENCIL_SIMPLE, "Изменить")
                    .on_disabled_hover_text(locked_hint())
                    .clicked()
                {
                    view.rule_draft = Some(rule.clone());
                    view.modal = Some(ModalState::Rule);
                }
            });
            ui.add_enabled_ui(!locked && index + 1 < total, |ui| {
                if small_ghost(ui, p, egui_phosphor::regular::ARROW_DOWN, "Ниже")
                    .on_disabled_hover_text(locked_hint())
                    .clicked()
                {
                    engine.move_rule(&rule.id, "down");
                }
            });
            ui.add_enabled_ui(!locked && index > 0, |ui| {
                if small_ghost(ui, p, egui_phosphor::regular::ARROW_UP, "Выше")
                    .on_disabled_hover_text(locked_hint())
                    .clicked()
                {
                    engine.move_rule(&rule.id, "up");
                }
            });
        },
    );
}

/// Shown on disabled rule controls while a built-in preset is active.
fn locked_hint() -> &'static str {
    "Профиль защищён — создайте свой профиль, чтобы менять правила"
}

/* -------------------------------------------------------------------------- */
/* Charts                                                                     */
/* -------------------------------------------------------------------------- */

fn charts_page(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot) {
    page_head(
        ui,
        p,
        "Графики",
        "Трафик по маршрутам и направлениям",
        |ui| {
            let selected = match view.chart_dir {
                Direction::Down => 1,
                Direction::Up => 2,
            };
            if let Some(value) = seg(ui, p, &[(1, "↓ Входящий"), (2, "↑ Исходящий")], selected)
            {
                view.chart_dir = if value == 1 {
                    Direction::Down
                } else {
                    Direction::Up
                };
            }
        },
    );

    let points = snapshot.traffic_points(view.chart_range);
    let proxy_total = snapshot.traffic_totals.proxy_down + snapshot.traffic_totals.proxy_up;
    let direct_total = snapshot.traffic_totals.direct_down + snapshot.traffic_totals.direct_up;
    let all_total = proxy_total + direct_total;
    let share = if all_total > 0.0 {
        (proxy_total / all_total * 100.0).round() as u32
    } else {
        0
    };
    let peak = snapshot
        .traffic_history
        .iter()
        .map(|point| match view.chart_dir {
            Direction::Down => point.down,
            Direction::Up => point.up,
        })
        .fold(0.0_f32, f32::max);

    card_grid(ui, 4, 12.0, |ui, index| match index {
        0 => mini_stat(
            ui,
            p,
            "Через прокси",
            &bytes_f(proxy_total),
            "за сеанс",
            None,
        ),
        1 => mini_stat(ui, p, "Напрямую", &bytes_f(direct_total), "за сеанс", None),
        2 => mini_stat(
            ui,
            p,
            "Доля прокси",
            &format!("{share}%"),
            "",
            Some((share, p.accent)),
        ),
        _ => mini_stat(
            ui,
            p,
            "Пиковая скорость",
            &rate_plain(peak),
            &format!("за {}", range_label(view.chart_range)),
            None,
        ),
    });
    ui.add_space(14.0);

    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(Margin::symmetric(18, 16))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(theme::semibold("Скорость по маршрутам", 13.5));
                    ui.label(
                        RichText::new(format!(
                            "{} трафик · {}",
                            match view.chart_dir {
                                Direction::Down => "входящий",
                                Direction::Up => "исходящий",
                            },
                            range_label(view.chart_range)
                        ))
                        .size(11.0)
                        .color(p.faint),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(range) = seg(
                        ui,
                        p,
                        &[(60, "60 с"), (300, "5 мин"), (900, "15 мин")],
                        view.chart_range,
                    ) {
                        view.chart_range = range;
                    }
                });
            });
            ui.add_space(6.0);
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 360.0), Sense::hover());
            chart_grid(ui, p, rect);
            let (proxy_values, direct_values): (Vec<f32>, Vec<f32>) = points
                .iter()
                .map(|point| match view.chart_dir {
                    Direction::Down => (point.proxy_down, point.direct_down),
                    Direction::Up => (point.proxy_up, point.direct_up),
                })
                .unzip();
            let stacked: Vec<f32> = proxy_values
                .iter()
                .zip(direct_values.iter())
                .map(|(proxy, direct)| proxy + direct)
                .collect();
            let max = stacked.iter().copied().fold(0.0_f32, f32::max) * 1.15;
            paint_area(ui, rect, &stacked, max, p.amber, 38, 1.7);
            paint_area(ui, rect, &proxy_values, max, p.accent, 50, 2.0);
            ui.add_space(12.0);
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            ui.add_space(10.0);
            let proxy = snapshot.traffic_totals.proxy_down + snapshot.traffic_totals.proxy_up;
            let direct = snapshot.traffic_totals.direct_down + snapshot.traffic_totals.direct_up;
            card_grid(ui, 4, 14.0, |ui, index| match index {
                0 => chart_foot(
                    ui,
                    p,
                    "Прокси ↓ / ↑",
                    &format!(
                        "{} / {}",
                        bytes_f(snapshot.traffic_totals.proxy_down),
                        bytes_f(snapshot.traffic_totals.proxy_up)
                    ),
                ),
                1 => chart_foot(
                    ui,
                    p,
                    "Напрямую ↓ / ↑",
                    &format!(
                        "{} / {}",
                        bytes_f(snapshot.traffic_totals.direct_down),
                        bytes_f(snapshot.traffic_totals.direct_up)
                    ),
                ),
                2 => chart_foot(ui, p, "Всего за сеанс", &bytes_f(proxy + direct)),
                _ => chart_foot(ui, p, "Доля прокси", &format!("{share}%")),
            });
            let _ = snapshot;
        });
}

fn mini_stat(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    value: &str,
    hint: &str,
    progress: Option<(u32, Color32)>,
) {
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(12)
        .inner_margin(Margin::symmetric(15, 13))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(label.to_uppercase())
                    .size(9.5)
                    .color(p.faint)
                    .family(FontFamily::Name("Medium".into())),
            );
            ui.add(
                egui::Label::new(theme::semibold(value, 21.0))
                    .truncate()
                    .selectable(false),
            );
            if hint.is_empty() {
                ui.add_space(3.0);
            } else {
                ui.label(RichText::new(hint).size(10.0).color(p.faint));
            }
            if let Some((share, color)) = progress {
                ui.add_space(6.0);
                progress_bar(ui, p, share as f32 / 100.0, color);
            }
        });
}

fn chart_foot(ui: &mut Ui, p: &Palette, label: &str, value: &str) {
    ui.label(
        RichText::new(label.to_uppercase())
            .size(9.5)
            .color(p.faint)
            .family(FontFamily::Name("Medium".into())),
    );
    ui.label(
        RichText::new(value)
            .size(13.0)
            .color(p.text)
            .family(FontFamily::Monospace),
    );
}

fn range_label(range: u64) -> &'static str {
    match range {
        300 => "5 мин",
        900 => "15 мин",
        _ => "60 с",
    }
}

/* -------------------------------------------------------------------------- */
/* Logs                                                                       */
/* -------------------------------------------------------------------------- */

fn logs_page(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    // Shared, lazily materialized journal. Cloning this `Arc` per frame is
    // free; the 2000-entry vector itself is only rebuilt after a new line.
    let logs_owned = engine.logs();
    page_head(
        ui,
        p,
        "Журнал",
        &format!(
            "{} · {} · вывод в реальном времени",
            snapshot.config.settings.core.name(),
            snapshot
                .core(snapshot.config.settings.core)
                .and_then(|core| core.version.as_deref())
                .unwrap_or("—")
        ),
        |ui| {
            if top_button(
                ui,
                p,
                egui_phosphor::regular::TRASH,
                "Очистить",
                BtnKind::Ghost,
                true,
            )
            .clicked()
            {
                engine.clear_logs();
                view.frozen_logs = None;
            }
            if top_button(
                ui,
                p,
                egui_phosphor::regular::FLOPPY_DISK,
                "Сохранить",
                BtnKind::Ghost,
                true,
            )
            .clicked()
            {
                match engine.save_logs() {
                    Ok(path) => view.toast(format!("Логи сохранены: {path}"), ToastKind::Success),
                    Err(error) => view.toast(error, ToastKind::Error),
                }
            }
            if top_button(
                ui,
                p,
                egui_phosphor::regular::COPY,
                "Копировать",
                BtnKind::Ghost,
                true,
            )
            .clicked()
            {
                let source: &[LogEntry] =
                    view.frozen_logs.as_deref().unwrap_or(logs_owned.as_slice());
                let text = source
                    .iter()
                    .map(|entry| {
                        format!(
                            "{} [{}] {}: {}",
                            date_ms(entry.ts),
                            entry.level,
                            entry.source,
                            entry.line
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                match arboard::Clipboard::new() {
                    Ok(mut clipboard) => {
                        if clipboard.set_text(text).is_ok() {
                            view.toast("Логи скопированы", ToastKind::Success);
                        } else {
                            view.toast("Не удалось скопировать логи", ToastKind::Error);
                        }
                    }
                    Err(_) => view.toast("Буфер обмена недоступен", ToastKind::Error),
                }
            }
            if top_button(
                ui,
                p,
                if view.logs_paused {
                    egui_phosphor::regular::PLAY
                } else {
                    egui_phosphor::regular::PAUSE
                },
                if view.logs_paused {
                    "Продолжить"
                } else {
                    "Пауза"
                },
                BtnKind::Ghost,
                true,
            )
            .clicked()
            {
                view.logs_paused = !view.logs_paused;
                if view.logs_paused {
                    view.frozen_logs = Some(logs_owned.as_ref().clone());
                } else {
                    view.frozen_logs = None;
                }
            }
        },
    );

    let logs: &[LogEntry] = view.frozen_logs.as_deref().unwrap_or(logs_owned.as_slice());
    let query = view.logs_filter.to_lowercase();
    let filtered: Vec<&LogEntry> = logs
        .iter()
        .filter(|entry| {
            if view
                .log_channel
                .is_some_and(|channel| entry.channel != channel)
            {
                return false;
            }
            let level_ok = match view.log_level {
                LogFilter::All => true,
                LogFilter::Debug => entry.level == "debug" || entry.level == "trace",
                LogFilter::Info => entry.level == "info",
                LogFilter::Warn => entry.level == "warn" || entry.level == "warning",
                LogFilter::Error => entry.level == "error",
            };
            if !level_ok {
                return false;
            }
            query.is_empty()
                || entry.line.to_lowercase().contains(&query)
                || entry.level.to_lowercase().contains(&query)
                || entry.source.to_lowercase().contains(&query)
                || entry.channel.tag().to_lowercase().contains(&query)
        })
        .collect();
    let direct = filtered
        .iter()
        .filter(|entry| entry.channel == LogChannel::Direct)
        .count();
    let proxied = filtered
        .iter()
        .filter(|entry| entry.channel == LogChannel::Proxy)
        .count();
    let tun = filtered
        .iter()
        .filter(|entry| entry.channel == LogChannel::Tun)
        .count();
    let inbound = filtered
        .iter()
        .filter(|entry| entry.channel == LogChannel::Inbound)
        .count();
    let dns = filtered
        .iter()
        .filter(|entry| entry.channel == LogChannel::Dns)
        .count();
    let process = filtered
        .iter()
        .filter(|entry| entry.channel == LogChannel::Process)
        .count();
    let system = filtered
        .iter()
        .filter(|entry| entry.channel == LogChannel::System)
        .count();
    let app = filtered
        .iter()
        .filter(|entry| entry.channel == LogChannel::App)
        .count();

    // One measured character cell drives every journal column, so the header
    // and all rows stay on the same monospace grid regardless of text length.
    let grid = LogGrid::new(ui);

    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            Frame::new()
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        search_box(ui, p, &mut view.logs_filter, "Фильтр по тексту…", 260.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let mut auto_scroll = view.auto_scroll;
                            if switch_small(ui, p, &mut auto_scroll) {
                                view.auto_scroll = auto_scroll;
                            }
                            ui.label(RichText::new("Автопрокрутка").size(11.0).color(p.muted));
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        log_group_label(ui, p, "УРОВЕНЬ");
                        ui.add_space(2.0);
                        for (filter, label) in [
                            (LogFilter::All, "Все уровни"),
                            (LogFilter::Debug, "Отладка"),
                            (LogFilter::Info, "Инфо"),
                            (LogFilter::Warn, "Внимание"),
                            (LogFilter::Error, "Ошибки"),
                        ] {
                            if log_chip(ui, p, label, view.log_level == filter).clicked() {
                                view.log_level = filter;
                            }
                        }
                    });
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        log_group_label(ui, p, "КАНАЛ");
                        ui.add_space(2.0);
                        if log_chip(ui, p, "Все каналы", view.log_channel.is_none())
                            .on_hover_text("Показывать все каналы")
                            .clicked()
                        {
                            view.log_channel = None;
                        }
                        for channel in LogChannel::ALL {
                            let selected = view.log_channel == Some(channel);
                            if log_chip(ui, p, channel.tag(), selected)
                                .on_hover_text(channel.description())
                                .clicked()
                            {
                                view.log_channel = if selected { None } else { Some(channel) };
                            }
                        }
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("{} Обозначения", egui_phosphor::regular::INFO))
                                .size(10.0)
                                .color(p.faint),
                        )
                        .on_hover_text(
                            LogChannel::ALL
                                .iter()
                                .map(|channel| channel.description())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                    });
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(
                            "IN вход · TUN туннель · PROXY/DIRECT/BLOCK маршрут · \
                             DNS резолв · PROC процесс · SYS ядро · APP приложение",
                        )
                        .size(9.5)
                        .color(p.faint),
                    );
                });
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            Frame::new()
                .fill(p.code_bg)
                .inner_margin(Margin::symmetric(0, 6))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    log_header(ui, p, &grid);
                    let area = ScrollArea::vertical()
                        .id_salt("log-scroll")
                        .auto_shrink([false, false])
                        .stick_to_bottom(view.auto_scroll)
                        .max_height((ui.available_height() - 70.0).max(300.0));
                    if filtered.is_empty() {
                        area.show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.add_space(28.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("Нет записей по текущему фильтру")
                                        .size(12.5)
                                        .color(p.faint),
                                );
                            });
                            ui.add_space(28.0);
                        });
                    } else {
                        // `log_line` is a fixed 20 px row. Lay out only the
                        // visible ones: the journal holds up to 2000 entries,
                        // and tessellating all of them allocated tens of
                        // megabytes each time the page was opened.
                        area.show_rows(ui, LOG_ROW_HEIGHT, filtered.len(), |ui, rows| {
                            ui.set_min_width(ui.available_width());
                            for index in rows {
                                log_line(ui, p, filtered[index], &grid, index);
                            }
                        });
                    }
                });
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            let mut summary = format!(
                "{} {}",
                filtered.len(),
                plural(filtered.len(), "запись", "записи", "записей")
            );
            if proxied > 0 {
                summary.push_str(&format!(" · прокси {proxied}"));
            }
            if direct > 0 {
                summary.push_str(&format!(" · напрямую {direct}"));
            }
            if tun > 0 {
                summary.push_str(&format!(" · tun {tun}"));
            }
            if inbound > 0 {
                summary.push_str(&format!(" · входящие {inbound}"));
            }
            if dns > 0 {
                summary.push_str(&format!(" · dns {dns}"));
            }
            if process > 0 {
                summary.push_str(&format!(" · proc {process}"));
            }
            if system > 0 {
                summary.push_str(&format!(" · sys {system}"));
            }
            if app > 0 {
                summary.push_str(&format!(" · app {app}"));
            }
            Frame::new()
                .inner_margin(Margin::symmetric(16, 8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&summary)
                                .size(10.0)
                                .color(p.faint)
                                .family(FontFamily::Monospace),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "уровень: {} · канал: {}",
                                    match view.log_level {
                                        LogFilter::All => "все",
                                        LogFilter::Debug => "отладка",
                                        LogFilter::Info => "инфо",
                                        LogFilter::Warn => "внимание",
                                        LogFilter::Error => "ошибки",
                                    },
                                    view.log_channel.map(LogChannel::tag).unwrap_or("все")
                                ))
                                .size(10.0)
                                .color(p.faint)
                                .family(FontFamily::Monospace),
                            );
                        });
                    });
                });
        });
}

fn log_group_label(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(
        RichText::new(text)
            .size(9.0)
            .color(p.faint)
            .family(FontFamily::Monospace),
    );
}

fn log_chip(ui: &mut Ui, p: &Palette, text: &str, selected: bool) -> egui::Response {
    let width = measure(ui, text, FontId::proportional(11.0)) + 20.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click());
    if selected {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), p.accent_soft);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), p.panel_2);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        medium_font(11.0),
        if selected { p.accent_2 } else { p.faint },
    );
    response
}

/// Fixed height of one journal row. `log_line` truncates the message, so rows
/// never wrap and the list can be virtualized by `ScrollArea::show_rows`.
const LOG_ROW_HEIGHT: f32 = 21.0;
const LOG_HEADER_HEIGHT: f32 = 22.0;
const LOG_H_PAD: f32 = 14.0;

/// Horizontal grid shared by the journal header and every log row.
///
/// All columns are derived from one measured monospace cell, so metadata never
/// drifts when a timestamp, level or source changes width.
struct LogGrid {
    char_w: f32,
    gap: f32,
}

impl LogGrid {
    fn new(ui: &Ui) -> Self {
        let char_w = measure(ui, "0", FontId::monospace(11.0)).max(5.0);
        Self {
            char_w,
            gap: (char_w * 1.5).max(10.0),
        }
    }

    fn time_w(&self) -> f32 {
        self.char_w * 8.0
    }

    fn level_w(&self) -> f32 {
        self.char_w * 7.0
    }

    fn source_w(&self) -> f32 {
        self.char_w * 7.0
    }

    fn channel_w(&self) -> f32 {
        self.char_w * 7.0
    }
}

fn log_header(ui: &mut Ui, p: &Palette, grid: &LogGrid) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), LOG_HEADER_HEIGHT),
        Sense::hover(),
    );
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 0, p.panel_2);
    painter.rect_filled(
        Rect::from_min_max(
            egui::pos2(rect.left(), rect.bottom() - 1.0),
            egui::pos2(rect.right(), rect.bottom()),
        ),
        0,
        p.line,
    );

    let x_time = rect.left() + LOG_H_PAD;
    let x_level = x_time + grid.time_w() + grid.gap;
    let x_source = x_level + grid.level_w() + grid.gap;
    let x_channel = x_source + grid.source_w() + grid.gap;
    let x_message = x_channel + grid.channel_w() + grid.gap;
    let font = FontId::new(9.0, FontFamily::Monospace);
    let y = rect.center().y;
    for (x, label) in [
        (x_time, "ВРЕМЯ"),
        (x_level, "УРОВЕНЬ"),
        (x_source, "ИСТОЧНИК"),
        (x_channel, "КАНАЛ"),
        (x_message, "СООБЩЕНИЕ"),
    ] {
        painter.text(
            egui::pos2(x, y),
            Align2::LEFT_CENTER,
            label,
            font.clone(),
            p.faint,
        );
    }
}

fn log_line(ui: &mut Ui, p: &Palette, entry: &LogEntry, grid: &LogGrid, index: usize) {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), LOG_ROW_HEIGHT),
        Sense::hover(),
    );
    let painter = ui.painter().clone();

    // Faint zebra striping: enough to follow a line across the journal, not
    // enough to compete with the channel tint or the coloured tokens.
    if index % 2 == 1 {
        painter.rect_filled(
            rect,
            0,
            if p.dark {
                Color32::from_rgba_unmultiplied(255, 255, 255, 4)
            } else {
                Color32::from_rgba_unmultiplied(15, 23, 42, 3)
            },
        );
    }
    let tint = match entry.channel {
        LogChannel::Direct => Some(p.amber_soft),
        LogChannel::Block => Some(p.red_soft),
        LogChannel::Tun => Some(p.cyan_soft),
        _ => None,
    };
    if let Some(color) = tint {
        painter.rect_filled(rect, 0, color);
    }
    if response.hovered() {
        painter.rect_filled(rect, 0, Color32::from_rgba_unmultiplied(127, 127, 127, 12));
    }

    let x_time = rect.left() + LOG_H_PAD;
    let x_level = x_time + grid.time_w() + grid.gap;
    let x_source = x_level + grid.level_w() + grid.gap;
    let x_channel = x_source + grid.source_w() + grid.gap;
    let x_message = x_channel + grid.channel_w() + grid.gap;
    let y = rect.center().y;
    let mono = FontId::monospace(10.5);

    painter.text(
        egui::pos2(x_time, y),
        Align2::LEFT_CENTER,
        hhmmss(entry.ts),
        mono.clone(),
        p.faint,
    );

    let level_rect = Rect::from_center_size(
        egui::pos2(x_level + grid.level_w() * 0.5, y),
        Vec2::new(grid.level_w() - 4.0, 16.0),
    );
    painter.rect_filled(
        level_rect,
        CornerRadius::same(4),
        level_soft_color(p, &entry.level),
    );
    painter.text(
        level_rect.center(),
        Align2::CENTER_CENTER,
        log_level_label(&entry.level),
        FontId::new(9.0, FontFamily::Name("MonoMedium".into())),
        level_color(p, &entry.level),
    );

    painter.text(
        egui::pos2(x_source, y),
        Align2::LEFT_CENTER,
        &entry.source,
        mono,
        p.faint,
    );

    let (tag, fg, bg) = log_channel_badge(p, entry.channel);
    let channel_rect = Rect::from_center_size(
        egui::pos2(x_channel + grid.channel_w() * 0.5, y),
        Vec2::new(grid.channel_w() - 4.0, 16.0),
    );
    painter.rect_filled(channel_rect, CornerRadius::same(4), bg);
    painter.text(
        channel_rect.center(),
        Align2::CENTER_CENTER,
        tag,
        FontId::new(9.0, FontFamily::Name("MonoMedium".into())),
        fg,
    );

    let message_left =
        x_message.min((rect.right() - LOG_H_PAD - 48.0).max(x_message - grid.char_w * 4.0));
    let message = Rect::from_min_max(
        egui::pos2(message_left, rect.top() + 1.0),
        egui::pos2(rect.right() - LOG_H_PAD, rect.bottom() - 1.0),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(message)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.add(
        egui::Label::new(log_message_job(p, entry))
            .truncate()
            .selectable(false),
    );
}

fn log_level_label(level: &str) -> &'static str {
    match level {
        "error" => "ERROR",
        "warn" | "warning" => "WARN",
        "debug" => "DEBUG",
        "trace" => "TRACE",
        _ => "INFO",
    }
}

fn level_soft_color(p: &Palette, level: &str) -> Color32 {
    match level {
        "error" => p.red_soft,
        "warn" | "warning" => p.amber_soft,
        "debug" | "trace" => p.panel_3,
        _ => p.accent_soft,
    }
}

/// Channel chip colours. Routing decisions reuse the routing-page palette;
/// DNS/PROC/SYS/APP get their own tints so the journal can be scanned quickly.
fn log_channel_badge(p: &Palette, channel: LogChannel) -> (&'static str, Color32, Color32) {
    match channel {
        LogChannel::Direct => ("DIRECT", p.amber, p.amber_soft),
        LogChannel::Proxy => ("PROXY", p.green, p.green_soft),
        LogChannel::Block => ("BLOCK", p.red, p.red_soft),
        LogChannel::Tun => ("TUN", p.cyan, p.cyan_soft),
        // Inbound lines have no route yet, so the chip just says where the
        // connection came from instead of leaving the column blank.
        LogChannel::Inbound => ("IN", p.muted, p.panel_3),
        LogChannel::Dns => ("DNS", p.accent_2, p.accent_soft),
        LogChannel::Process => ("PROC", p.violet, p.violet_soft),
        LogChannel::System => ("SYS", p.faint, p.panel_3),
        LogChannel::App => ("APP", p.muted, p.panel_3),
    }
}

/// Builds the message line with lightweight syntax highlighting: addresses,
/// ports and numbers in cyan, keys in blue, status verbs in green/amber/red,
/// bracketed core tags in violet and profile names in green. The base text
/// stays muted so the coloured tokens are what the eye catches first.
fn log_message_job(p: &Palette, entry: &LogEntry) -> LayoutJob {
    let base = if entry.level == "error" {
        p.red
    } else if entry.level == "warn" || entry.level == "warning" {
        p.amber
    } else {
        p.muted
    };
    let font = FontId::monospace(11.5);
    let mut job = LayoutJob::default();
    // The saved log file keeps the `[id Xms]` prefix; the journal hides it
    // because the time column and the message itself are what matter here.
    let line = if entry.source == "core" {
        strip_conn_prefix(&entry.line)
    } else {
        entry.line.as_str()
    };
    let mut pos = 0;

    while pos < line.len() {
        let rest = &line[pos..];
        let ch = rest.chars().next().unwrap_or(' ');

        if ch.is_whitespace() {
            let end = rest
                .find(|c: char| !c.is_whitespace())
                .map(|offset| pos + offset)
                .unwrap_or(line.len());
            append_log_span(&mut job, &line[pos..end], &font, base, Color32::TRANSPARENT);
            pos = end;
            continue;
        }

        // Core tags such as `[mixed-in]` or `[1082773346_0ms]`.
        if ch == '[' {
            if let Some(offset) = rest.find(']') {
                let end = pos + offset + 1;
                append_log_span(&mut job, &line[pos..end], &font, p.violet, p.violet_soft);
                pos = end;
                continue;
            }
        }

        // Quoted values (config paths, error detail) get a green chip.
        if ch == '"' {
            if let Some(offset) = rest[1..].find('"') {
                let end = pos + 1 + offset + 1;
                append_log_span(&mut job, &line[pos..end], &font, p.green, p.green_soft);
                pos = end;
                continue;
            }
        }

        let skip = ch.len_utf8();
        let tail = &rest[skip..];
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '[' || c == '"')
            .map(|offset| pos + skip + offset)
            .unwrap_or(line.len());
        let token = &line[pos..end];
        let (color, background) = log_token_style(p, token, base);
        append_log_span(&mut job, token, &font, color, background);
        pos = end;
    }

    job
}

fn append_log_span(
    job: &mut LayoutJob,
    text: &str,
    font: &FontId,
    color: Color32,
    background: Color32,
) {
    if text.is_empty() {
        return;
    }
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: font.clone(),
            color,
            background,
            ..Default::default()
        },
    );
}

fn log_token_style(p: &Palette, token: &str, base: Color32) -> (Color32, Color32) {
    let cleaned = token
        .trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | '!' | '?' | '·' | '"' | '\''));
    if cleaned.is_empty() {
        return (base, Color32::TRANSPARENT);
    }

    if let Some((_, rest)) = cleaned.split_once("://") {
        if !rest.is_empty() {
            return (p.accent_2, Color32::TRANSPARENT);
        }
    }

    // `127.0.0.1:2280` — address plus port.
    if let Some((host, port)) = cleaned.rsplit_once(':') {
        if is_ipv4(host) && !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
            return (p.cyan, Color32::TRANSPARENT);
        }
    }

    if is_ipv4(cleaned) || is_mac(cleaned) || is_ipv6(cleaned) {
        return (p.cyan, Color32::TRANSPARENT);
    }

    let word = cleaned.trim_matches(':').to_lowercase();
    if let Some(color) = log_keyword_color(p, &word) {
        return (color, Color32::TRANSPARENT);
    }

    // `network:` / `gateway_mac:` field names.
    if cleaned.ends_with(':') && word.chars().any(|c| c.is_alphanumeric()) {
        return (p.accent_2, Color32::TRANSPARENT);
    }

    if is_number_like(cleaned) {
        return (p.cyan, Color32::TRANSPARENT);
    }
    if looks_like_path(cleaned) {
        return (p.amber, Color32::TRANSPARENT);
    }
    if looks_like_domain(cleaned) {
        return (p.accent_2, Color32::TRANSPARENT);
    }
    // Protocol/profile identifiers such as `vless-Nip4Fun-PC|...`.
    if cleaned.contains('|') {
        return (p.green, Color32::TRANSPARENT);
    }

    (base, Color32::TRANSPARENT)
}

fn log_keyword_color(p: &Palette, word: &str) -> Option<Color32> {
    match word {
        "error"
        | "err"
        | "failed"
        | "fail"
        | "failure"
        | "blocked"
        | "block"
        | "timeout"
        | "ошибка"
        | "ошибки"
        | "недоступен"
        | "недоступно" => Some(p.red),
        "warn" | "warning" | "retry" | "предупреждение" | "найден" | "найдено" => {
            Some(p.amber)
        }
        "started"
        | "start"
        | "listening"
        | "connected"
        | "ready"
        | "ok"
        | "success"
        | "подключено"
        | "запущен"
        | "запущено"
        | "готово"
        | "включено"
        | "успешно" => Some(p.green),
        "updated" | "update" | "loaded" | "запуск" | "обновлено" | "загружено" | "конфиг" => {
            Some(p.accent_2)
        }
        "direct" | "напрямую" => Some(p.amber),
        "proxy" | "прокси" => Some(p.green),
        "tun" => Some(p.cyan),
        "sing-box" | "xray" | "clash" => Some(p.violet),
        _ if word.starts_with("protogrid") => Some(p.accent_2),
        _ if word.starts_with("vless")
            || word.starts_with("vmess")
            || word.starts_with("trojan")
            || word.starts_with("shadowsocks") =>
        {
            Some(p.green)
        }
        _ => None,
    }
}

fn is_ipv4(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.parse::<u8>().is_ok())
}

fn is_mac(text: &str) -> bool {
    let parts: Vec<&str> = text.split(':').collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit()))
}

fn is_ipv6(text: &str) -> bool {
    text.contains(':')
        && text.matches(':').count() >= 2
        && text.chars().all(|c| c.is_ascii_hexdigit() || c == ':')
}

fn is_number_like(text: &str) -> bool {
    let Some(first) = text.chars().next() else {
        return false;
    };
    if !first.is_ascii_digit() {
        return false;
    }
    text.chars().all(|c| {
        c.is_ascii_digit()
            || c.is_ascii_alphabetic()
            || matches!(c, '.' | ',' | '_' | '-' | '/' | '%' | '+' | '~' | ':')
    })
}

fn looks_like_path(text: &str) -> bool {
    if text.starts_with('/')
        || text.starts_with('\\')
        || text.starts_with("~/")
        || text.starts_with("./")
    {
        return true;
    }
    let bytes = text.as_bytes();
    if bytes.len() > 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return true;
    }
    if text.contains('\\') {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    [
        ".exe", ".dll", ".json", ".yaml", ".yml", ".toml", ".log", ".conf", ".db", ".txt",
    ]
    .iter()
    .any(|extension| lower.ends_with(extension))
}

fn looks_like_domain(text: &str) -> bool {
    if text.contains(':') || text.contains('|') || text.contains('@') {
        return false;
    }
    let Some((name, tld)) = text.rsplit_once('.') else {
        return false;
    };
    if name.is_empty() || name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    tld.len() >= 2
        && tld.len() <= 24
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/* -------------------------------------------------------------------------- */
/* Settings                                                                   */
/* -------------------------------------------------------------------------- */

/// Current saved settings. The text fields are never pre-filled with a path
/// that is not persisted: only detection results already written to the config
/// appear here, and the field itself stays empty until the user saves it.
fn settings_draft(snapshot: &Snapshot) -> Settings {
    snapshot.config.settings.clone()
}

fn settings_page(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    if view.settings_draft.is_none() {
        view.settings_draft = Some(settings_draft(snapshot));
    }
    let Some(mut draft) = view.settings_draft.clone() else {
        return;
    };
    let saved = snapshot.config.settings.clone();
    let mut text = view
        .settings_text
        .take()
        .unwrap_or_else(|| SettingsTextDraft::from_settings(&saved));
    // Detection may finish while the settings page is already open. Pick up
    // the newly saved core path without overwriting what the user typed.
    if draft.protogrid_path.trim().is_empty() && !saved.protogrid_path.trim().is_empty() {
        draft.protogrid_path = saved.protogrid_path.clone();
        if text.protogrid_path.trim().is_empty() {
            text.protogrid_path = saved.protogrid_path.clone();
        }
    }
    if draft.protogrid_lite_path.trim().is_empty() && !saved.protogrid_lite_path.trim().is_empty() {
        draft.protogrid_lite_path = saved.protogrid_lite_path.clone();
        if text.protogrid_lite_path.trim().is_empty() {
            text.protogrid_lite_path = saved.protogrid_lite_path.clone();
        }
    }

    page_head(
        ui,
        p,
        "Настройки",
        "Ядро, соединение, DNS и интерфейс — изменения применяются сразу",
        |ui| {
            ui.label(
                RichText::new("Текстовые поля сохраняются после потери фокуса")
                    .size(10.5)
                    .color(p.faint),
            );
        },
    );

    ui.spacing_mut().item_spacing.x = 14.0;
    settings_core(ui, p, view, snapshot, engine, &mut draft, &mut text);
    ui.add_space(14.0);
    card_grid(ui, 2, 14.0, |ui, index| {
        if index == 0 {
            settings_connection(ui, p, view, snapshot, engine, &mut draft);
        } else {
            settings_interface(ui, p, view, snapshot, engine, &mut draft);
        }
    });
    ui.add_space(14.0);
    settings_dns(ui, p, view, snapshot, &mut draft, &mut text, &saved);
    ui.add_space(14.0);
    settings_backup(ui, p, view, engine);
    ui.add_space(14.0);
    settings_about(ui, p, snapshot, engine);

    // Every switch, dropdown and numeric control is applied right away. Text
    // fields already committed their validated value on focus loss.
    draft.sanitize();
    if draft != saved {
        engine.save_settings(draft.clone());
    }
    view.settings_draft = Some(draft);
    view.settings_text = Some(text);
}

fn settings_card(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    subtitle: &str,
    body: impl FnOnce(&mut Ui),
) {
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(14)
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            Frame::new()
                .inner_margin(Margin::symmetric(18, 16))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(theme::semibold(title, 13.5));
                    ui.label(RichText::new(subtitle).size(11.0).color(p.faint));
                });
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            body(ui);
        });
}

fn set_row(ui: &mut Ui, p: &Palette, title: &str, text: &str, control: impl FnOnce(&mut Ui)) {
    set_row_impl(ui, p, title, text, false, true, "", CONTROL_W, control);
}

fn set_row_last(ui: &mut Ui, p: &Palette, title: &str, text: &str, control: impl FnOnce(&mut Ui)) {
    set_row_impl(ui, p, title, text, true, true, "", CONTROL_W, control);
}

/// A row whose control is greyed out when the selected core does not support it.
fn set_row_if(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    text: &str,
    enabled: bool,
    reason: &str,
    control: impl FnOnce(&mut Ui),
) {
    set_row_impl(
        ui, p, title, text, false, enabled, reason, CONTROL_W, control,
    );
}

fn set_row_last_if(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    text: &str,
    enabled: bool,
    reason: &str,
    control: impl FnOnce(&mut Ui),
) {
    set_row_impl(
        ui, p, title, text, true, enabled, reason, CONTROL_W, control,
    );
}

#[allow(clippy::too_many_arguments)]
fn set_row_impl(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    text: &str,
    last: bool,
    enabled: bool,
    reason: &str,
    reserve: f32,
    control: impl FnOnce(&mut Ui),
) {
    Frame::new()
        .inner_margin(Margin::symmetric(18, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_max_width((ui.available_width() - reserve).max(120.0));
                    let title = ui.label(theme::medium(title, 12.5));
                    let hint = ui.label(RichText::new(text).size(10.5).color(p.faint));
                    if !enabled {
                        // The row is greyed out: hovering it explains the missing
                        // dependency instead of leaving the user guessing.
                        title.on_hover_text(reason);
                        hint.on_hover_text(reason);
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let response = ui.add_enabled_ui(enabled, |ui| control(ui)).response;
                    if !enabled {
                        response.on_disabled_hover_text(reason);
                    }
                });
            });
        });
    if !last {
        let (line, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(line, 0, p.line);
    }
}

/// Shared geometry for settings inputs so every field lines up.
const INPUT_W: f32 = 220.0;
const INPUT_H: f32 = 32.0;
/// Room needed by a plain input control (input + spacing).
const CONTROL_W: f32 = INPUT_W + 20.0;
/// Room needed by a path input (input + "browse" button + spacing).
const PATH_CONTROL_W: f32 = INPUT_W + 110.0;

/// Paints a framed, fixed-height control so every field in the app lines up.
fn styled_control_sized(
    ui: &mut Ui,
    p: &Palette,
    width: f32,
    height: f32,
    widget: impl egui::Widget,
) -> egui::Response {
    let frame = Frame::new()
        .fill(p.panel_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(8)
        .inner_margin(Margin::symmetric(10, 5))
        .show(ui, |ui| ui.add_sized([width - 20.0, height - 10.0], widget));
    let response = frame.inner;
    let stroke = if response.has_focus() {
        Stroke::new(1.0, p.accent)
    } else if response.hovered() {
        Stroke::new(1.0, p.line_strong)
    } else {
        Stroke::new(1.0, p.line)
    };
    ui.painter().rect_stroke(
        frame.response.rect,
        CornerRadius::same(8),
        stroke,
        egui::StrokeKind::Inside,
    );
    response
}

fn styled_control(
    ui: &mut Ui,
    p: &Palette,
    width: f32,
    widget: impl egui::Widget,
) -> egui::Response {
    styled_control_sized(ui, p, width, INPUT_H, widget)
}

fn text_edit_widget(value: &mut String) -> TextEdit<'_> {
    TextEdit::singleline(value)
        .frame(Frame::NONE)
        .margin(Margin::ZERO)
        .vertical_align(Align::Center)
}

/// Text field that applies its value only after focus is lost. Invalid input
/// stays in the field with a two-sentence explanation and a one-click revert.
#[allow(clippy::too_many_arguments)]
fn text_setting_row(
    ui: &mut Ui,
    p: &Palette,
    key: &'static str,
    title: &str,
    hint: &str,
    pending: &mut String,
    errors: &mut HashMap<&'static str, String>,
    saved_value: &str,
    validate: fn(&str) -> Result<String, String>,
    browse_title: Option<&str>,
) -> Option<String> {
    let reserve = if browse_title.is_some() {
        PATH_CONTROL_W
    } else {
        CONTROL_W
    };
    let mut commit = None;
    Frame::new()
        .inner_margin(Margin::symmetric(18, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_max_width((ui.available_width() - reserve).max(120.0));
                    ui.label(theme::medium(title, 12.5));
                    ui.label(RichText::new(hint).size(10.5).color(p.faint));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(dialog_title) = browse_title {
                        if action_button(
                            ui,
                            p,
                            egui_phosphor::regular::FOLDER_OPEN,
                            "Обзор",
                            BtnKind::Outline,
                        )
                        .clicked()
                        {
                            let mut dialog = rfd::FileDialog::new().set_title(dialog_title);
                            let current = std::path::Path::new(pending.trim());
                            if let Some(dir) = current.parent().filter(|dir| dir.is_dir()) {
                                dialog = dialog.set_directory(dir);
                            }
                            if let Some(path) = dialog.pick_file() {
                                *pending = path.display().to_string();
                                match validate(pending) {
                                    Ok(value) => {
                                        *pending = value.clone();
                                        errors.remove(key);
                                        commit = Some(value);
                                    }
                                    Err(message) => {
                                        errors.insert(key, message);
                                    }
                                }
                            }
                        }
                    }
                    let response = ui
                        .push_id((key, "edit"), |ui| {
                            styled_control(ui, p, INPUT_W, text_edit_widget(pending))
                        })
                        .inner;
                    if response.lost_focus() {
                        match validate(pending) {
                            Ok(value) => {
                                *pending = value.clone();
                                errors.remove(key);
                                if value != saved_value {
                                    commit = Some(value);
                                }
                            }
                            Err(message) => {
                                errors.insert(key, message);
                            }
                        }
                    }
                });
            });
            if let Some(message) = errors.get(key).cloned() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&message).size(10.0).color(p.red));
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Вернуть прежнее").size(10.0).color(p.muted),
                            )
                            .fill(p.panel_2)
                            .stroke(Stroke::new(1.0, p.line))
                            .corner_radius(6),
                        )
                        .clicked()
                    {
                        *pending = saved_value.to_string();
                        errors.remove(key);
                        commit = None;
                    }
                });
            }
        });
    let (line, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0, p.line);
    commit
}

fn validate_dns(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(
            "Укажите адрес DNS: DoH/DoT URL или IP-адрес. Пустое значение не сохраняется.".into(),
        );
    }
    if value.chars().any(char::is_whitespace) {
        return Err(
            "Адрес DNS не должен содержать пробелов. Укажите DoH/DoT URL или IP-адрес без пробелов."
                .into(),
        );
    }
    if let Some((scheme, rest)) = value.split_once("://") {
        let supported = matches!(
            scheme,
            "https" | "http" | "tls" | "quic" | "h3" | "udp" | "tcp" | "dhcp"
        );
        if !supported || rest.trim().is_empty() {
            return Err(
                "Поддерживаются адреса https://, tls://, quic://, h3://, udp://, tcp:// и dhcp://. \
                 Исправьте схему или укажите IP-адрес."
                    .into(),
            );
        }
    }
    Ok(value.to_string())
}

fn validate_test_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(
            "Укажите URL проверки, например https://www.gstatic.com/generate_204. \
             Пустое значение не сохраняется."
                .into(),
        );
    }
    if value.chars().any(char::is_whitespace) {
        return Err(
            "URL проверки не должен содержать пробелов. Исправьте адрес, например \
             https://www.gstatic.com/generate_204."
                .into(),
        );
    }
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"));
    match rest {
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') => Ok(value.to_string()),
        _ => Err(
            "URL проверки должен начинаться с http:// или https://. Исправьте адрес, например \
             https://www.gstatic.com/generate_204."
                .into(),
        ),
    }
}

fn validate_core_path(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(String::new());
    }
    if !std::path::Path::new(value).is_file() {
        return Err(
            "Файл по указанному пути не найден. Укажите существующий бинарник или оставьте поле \
             пустым для автоматического поиска."
                .into(),
        );
    }
    Ok(value.to_string())
}

fn settings_connection(
    ui: &mut Ui,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    engine: &Engine,
    draft: &mut Settings,
) {
    let core = draft.core;
    let features = snapshot
        .core(core)
        .map(|info| info.features)
        .unwrap_or_default();
    let tun_supported = core.is_singbox_like() && (features.tun || snapshot.core(core).is_none());
    let elevated = crate::engine::is_elevated();
    // Turning TUN off never needs privileges; turning it on does. While the
    // saved preference is suspended we let the user switch it off for good.
    let tun_editable = tun_supported && (elevated || draft.tun_enabled);
    let tun_reason = if !tun_supported {
        "TUN поддерживают только ядра sing-box и ProtoGrid — выберите их в разделе «Ядро»."
    } else {
        "Нужны права администратора: перезапустите ProtoGrid от имени администратора (на Linux — с CAP_NET_ADMIN)."
    };
    if !tun_supported {
        draft.tun_enabled = false;
    }
    settings_card(
        ui,
        p,
        "Соединение",
        "Локальные прокси и перехват трафика",
        |ui| {
            set_row_if(
                ui,
                p,
                "Системный прокси",
                "Прописывать прокси в настройках системы",
                snapshot.proxy_supported,
                "Системный прокси не поддерживается в этом окружении — настройте прокси в приложении вручную.",
                |ui| {
                    switch(ui, p, &mut draft.system_proxy);
                },
            );
            set_row_if(
                ui,
                p,
                "TUN-режим",
                "Перехватывать весь трафик; нужны права администратора",
                tun_editable,
                tun_reason,
                |ui| {
                    switch(ui, p, &mut draft.tun_enabled);
                },
            );
            if snapshot.tun_suspended && draft.tun_enabled {
                Frame::new()
                    .fill(p.amber_soft)
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(18, 10))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(
                                    "TUN сохранён, но временно выключен без прав администратора. \
                                     Сейчас работают системный прокси и локальные порты, \
                                     а правила по процессам не применяются.",
                                )
                                .size(10.0)
                                .color(p.amber),
                            );
                        });
                        ui.add_space(4.0);
                        if action_button(
                            ui,
                            p,
                            egui_phosphor::regular::ARROW_CLOCKWISE,
                            "Перезапустить от администратора",
                            BtnKind::Outline,
                        )
                        .clicked()
                        {
                            if let Err(error) = engine.restart_as_admin() {
                                view.toast(error, ToastKind::Error);
                            }
                        }
                    });
            }
            set_row(
                ui,
                p,
                "Разрешить LAN",
                "Доступ к прокси с других устройств сети",
                |ui| {
                    switch(ui, p, &mut draft.allow_lan);
                },
            );
            if draft.allow_lan {
                ui.label(
                    RichText::new(
                        "Прокси будет доступен всем устройствам в сети без пароля. \
                         Включайте только в доверенной локальной сети.",
                    )
                    .size(10.0)
                    .color(p.amber),
                );
            }
            set_row(
                ui,
                p,
                "Блокировать QUIC",
                "UDP/443 не пойдёт в туннель: браузеры сразу используют TCP. \
                 Защищает от утечки реального IP, когда сервер отклоняет QUIC",
                |ui| {
                    switch(ui, p, &mut draft.block_quic);
                },
            );
            set_row(
                ui,
                p,
                "Автозапуск",
                "Запускать ProtoGrid при входе в систему",
                |ui| {
                    let mut autostart = snapshot.autostart;
                    if switch(ui, p, &mut autostart) {
                        engine.set_autostart(autostart);
                    }
                },
            );
            set_row_if(
                ui,
                p,
                "Порт mixed",
                "sing-box: HTTP и SOCKS одновременно",
                core.is_singbox_like(),
                "Порт mixed есть только у sing-box и ProtoGrid; у Xray отдельные порты SOCKS и HTTP.",
                |ui| {
                    port_input(ui, p, &mut draft.mixed_port);
                },
            );
            set_row_if(
                ui,
                p,
                "Порт SOCKS",
                "Xray-core",
                !core.is_singbox_like(),
                "У sing-box и ProtoGrid HTTP и SOCKS работают на одном порту mixed.",
                |ui| {
                    port_input(ui, p, &mut draft.socks_port);
                },
            );
            set_row_if(
                ui,
                p,
                "Порт HTTP",
                "Xray-core и системный прокси",
                !core.is_singbox_like(),
                "У sing-box и ProtoGrid HTTP и SOCKS работают на одном порту mixed.",
                |ui| {
                    port_input(ui, p, &mut draft.http_port);
                },
            );
            set_row_last_if(
                ui,
                p,
                "Clash API",
                "Проверка задержки и телеметрия sing-box",
                features.clash_api,
                "Clash API есть только у sing-box и ProtoGrid.",
                |ui| {
                    port_input(ui, p, &mut draft.clash_api_port);
                },
            );
            let _ = view;
        },
    );
}

fn port_input(ui: &mut Ui, p: &Palette, value: &mut u16) {
    styled_control(
        ui,
        p,
        110.0,
        egui::DragValue::new(value).range(1..=65535).speed(1.0),
    );
}

fn settings_interface(
    ui: &mut Ui,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    engine: &Engine,
    draft: &mut Settings,
) {
    settings_card(
        ui,
        p,
        "Интерфейс",
        "Тема, запуск и фон",
        |ui| {
            set_row(
                ui,
                p,
                "Тема",
                "Оформление панели",
                |ui| {
                    if theme_choice(ui, p, "Светлая", !view.dark, egui_phosphor::regular::SUN)
                    {
                        view.dark = false;
                        theme::install(ui.ctx(), false);
                    }
                    if theme_choice(ui, p, "Тёмная", view.dark, egui_phosphor::regular::MOON)
                    {
                        view.dark = true;
                        theme::install(ui.ctx(), true);
                    }
                },
            );
            set_row(
                ui,
                p,
                "Автоподключение",
                "Подключаться при старте приложения",
                |ui| {
                    switch(ui, p, &mut draft.auto_connect);
                },
            );
            set_row_if(
                ui,
                p,
                "Сворачивать в трей",
                "Кнопка закрытия скрывает окно",
                view.tray_available,
                "Системный трей недоступен в этом окружении.",
                |ui| {
                    switch(ui, p, &mut draft.close_to_tray);
                },
            );
            set_row(
                ui,
                p,
                "Обновлять подписки",
                "Автоматически раз в 12 часов",
                |ui| {
                    switch(ui, p, &mut draft.auto_update_subscriptions);
                },
            );
            set_row_last(
                ui,
                p,
                "IPv6",
                "Разрешить IPv6 в TUN и DNS",
                |ui| {
                    switch(ui, p, &mut draft.ipv6);
                },
            );
            let _ = (snapshot, engine);
        },
    );
}

fn theme_choice(ui: &mut Ui, p: &Palette, label: &str, selected: bool, icon: &str) -> bool {
    let width = measure(ui, label, FontId::proportional(11.5)) + 48.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());
    ui.painter().rect(
        rect,
        CornerRadius::same(8),
        if selected { p.accent_soft } else { p.panel_2 },
        Stroke::new(1.0, if selected { p.accent } else { p.line }),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        Align2::LEFT_CENTER,
        icon,
        FontId::new(14.0, FontFamily::Proportional),
        if selected { p.accent_2 } else { p.muted },
    );
    ui.painter().text(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        medium_font(11.5),
        if selected { p.accent_2 } else { p.muted },
    );
    response.clicked()
}

fn settings_dns(
    ui: &mut Ui,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    draft: &mut Settings,
    text: &mut SettingsTextDraft,
    saved: &Settings,
) {
    let features = snapshot
        .core(draft.core)
        .map(|info| info.features)
        .unwrap_or_default();
    if snapshot.core(draft.core).is_some() && !features.fakedns {
        draft.fake_dns = false;
    }
    settings_card(
        ui,
        p,
        "DNS и маршрутизация",
        "Как резолвить домены внутри туннеля",
        |ui| {
            if let Some(value) = text_setting_row(
                ui,
                p,
                "dns-remote",
                "Удалённый DNS",
                "DoH, DoT или адрес сервера",
                &mut text.dns_remote,
                &mut text.errors,
                &saved.dns_remote,
                validate_dns,
                None,
            ) {
                draft.dns_remote = value;
            }
            set_row_if(
                ui,
                p,
                "FakeDNS",
                "sing-box: отдавать приложениям фейковые IP",
                features.fakedns,
                "FakeDNS есть только у sing-box и ProtoGrid.",
                |ui| {
                    switch(ui, p, &mut draft.fake_dns);
                },
            );
            set_row(
                ui,
                p,
                "Автовыбор сервера",
                "Держать трафик на лучшем узле, не переключаясь вручную",
                |ui| {
                    switch(ui, p, &mut draft.auto_select);
                },
            );
            if draft.auto_select {
                set_row_if(
                    ui,
                    p,
                    "Стратегия автовыбора",
                    "Xray: по пингу, нагрузке, случайно или по кругу",
                    draft.core == CoreKind::Xray,
                    "У sing-box есть только urltest по задержке.",
                    |ui| {
                        egui::ComboBox::from_id_salt("auto_select_strategy")
                            .selected_text(draft.auto_select_strategy.label())
                            .width(170.0)
                            .show_ui(ui, |ui| {
                                for strategy in AutoSelectStrategy::ALL {
                                    if ui
                                        .selectable_label(
                                            draft.auto_select_strategy == strategy,
                                            strategy.label(),
                                        )
                                        .clicked()
                                    {
                                        draft.auto_select_strategy = strategy;
                                    }
                                }
                            });
                    },
                );
                set_row(
                    ui,
                    p,
                    "Интервал проверки",
                    "Как часто ядро перепроверяет узлы, секунды",
                    |ui| {
                        styled_control(
                            ui,
                            p,
                            110.0,
                            egui::DragValue::new(&mut draft.auto_select_interval_secs)
                                .range(30..=3600)
                                .speed(5.0)
                                .suffix(" с"),
                        );
                    },
                );
                set_row_if(
                    ui,
                    p,
                    "Запас urltest",
                    "Насколько хуже должен стать узел, чтобы sing-box переключился, мс",
                    draft.core.is_singbox_like(),
                    "Параметр есть только у sing-box urltest.",
                    |ui| {
                        styled_control(
                            ui,
                            p,
                            110.0,
                            egui::DragValue::new(&mut draft.auto_select_tolerance_ms)
                                .range(0..=2_000)
                                .speed(5.0)
                                .suffix(" мс"),
                        );
                    },
                );
            }
            set_row(
                ui,
                p,
                "Авто-фейловер",
                "Переключаться на следующий узел, если текущий не отвечает или не пропускает трафик",
                |ui| {
                    switch(ui, p, &mut draft.auto_failover);
                },
            );
            if let Some(value) = text_setting_row(
                ui,
                p,
                "test-url",
                "URL проверки",
                "HTTP TTFB через узел (не RTT); RTT измеряется TCP напрямую",
                &mut text.test_url,
                &mut text.errors,
                &saved.test_url,
                validate_test_url,
                None,
            ) {
                draft.test_url = value;
            }
            set_row_last(
                ui,
                p,
                "Уровень логов",
                "Подробность вывода ядра",
                |ui| {
                    egui::ComboBox::from_id_salt("log_level")
                        .selected_text(&draft.log_level)
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for level in ["trace", "debug", "info", "warn", "error"] {
                                ui.selectable_value(&mut draft.log_level, level.to_string(), level);
                            }
                        });
                },
            );
            let _ = (view, snapshot);
        },
    );
}

fn settings_core(
    ui: &mut Ui,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    engine: &Engine,
    draft: &mut Settings,
    text: &mut SettingsTextDraft,
) {
    let saved = &snapshot.config.settings;
    settings_card(
        ui,
        p,
        "Ядро",
        "ProtoGrid (обычный или Lite), sing-box и Xray-core — у каждого свой бинарник",
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 10))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.spacing_mut().item_spacing.x = 8.0;
                    card_grid(ui, 3, 8.0, |ui, index| match index {
                        0 => protogrid_core_option(ui, p, snapshot, draft),
                        1 => core_option(ui, p, snapshot, CoreKind::Singbox, draft),
                        _ => core_option(ui, p, snapshot, CoreKind::Xray, draft),
                    });
                });
            let (line, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0, p.line);
            if let Some(value) = text_setting_row(
                ui,
                p,
                "path-protogrid",
                "Путь к ProtoGrid (обычный)",
                "Пусто — рядом с приложением",
                &mut text.protogrid_path,
                &mut text.errors,
                &saved.protogrid_path,
                validate_core_path,
                Some("Выберите ядро ProtoGrid"),
            ) {
                draft.protogrid_path = value;
            }
            if let Some(value) = text_setting_row(
                ui,
                p,
                "path-protogrid-lite",
                "Путь к ProtoGrid Lite",
                "Пусто — рядом с приложением",
                &mut text.protogrid_lite_path,
                &mut text.errors,
                &saved.protogrid_lite_path,
                validate_core_path,
                Some("Выберите ядро ProtoGrid Lite"),
            ) {
                draft.protogrid_lite_path = value;
            }
            if let Some(value) = text_setting_row(
                ui,
                p,
                "path-singbox",
                "Путь к sing-box",
                "Пусто — автоматический поиск",
                &mut text.singbox_path,
                &mut text.errors,
                &saved.singbox_path,
                validate_core_path,
                Some("Выберите sing-box"),
            ) {
                draft.singbox_path = value;
            }
            if let Some(value) = text_setting_row(
                ui,
                p,
                "path-xray",
                "Путь к Xray",
                "Пусто — автоматический поиск",
                &mut text.xray_path,
                &mut text.errors,
                &saved.xray_path,
                validate_core_path,
                Some("Выберите Xray-core"),
            ) {
                draft.xray_path = value;
            }
            Frame::new()
                .inner_margin(Margin::symmetric(18, 12))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if action_button(
                            ui,
                            p,
                            egui_phosphor::regular::ARROWS_CLOCKWISE,
                            "Проверить ядра",
                            BtnKind::Ghost,
                        )
                        .clicked()
                        {
                            engine.refresh_cores();
                        }
                        let latest = snapshot
                            .core_update(draft.core)
                            .filter(|update| update.available)
                            .and_then(|update| update.latest.clone());
                        let (icon, label): (&str, String) = if matches!(
                            draft.core,
                            CoreKind::Protogrid | CoreKind::ProtogridLite
                        ) {
                            (
                                egui_phosphor::regular::PACKAGE,
                                "Найти рядом с приложением".into(),
                            )
                        } else if let Some(latest) = latest {
                            (
                                egui_phosphor::regular::ARROW_CIRCLE_UP,
                                format!("Обновить до {latest}"),
                            )
                        } else {
                            (
                                egui_phosphor::regular::DOWNLOAD_SIMPLE,
                                "Скачать обновление".into(),
                            )
                        };
                        if action_button(ui, p, icon, &label, BtnKind::Outline).clicked() {
                            engine.install_core(draft.core);
                        }
                    });
                });
            let _ = view;
        },
    );
}

/// ProtoGrid ships in two builds. They share one card so the core list stays
/// short: the user picks ProtoGrid and then switches between the full and Lite
/// variants.
fn protogrid_core_option(ui: &mut Ui, p: &Palette, snapshot: &Snapshot, draft: &mut Settings) {
    let selected = matches!(draft.core, CoreKind::Protogrid | CoreKind::ProtogridLite);
    let active = if draft.core == CoreKind::ProtogridLite {
        CoreKind::ProtogridLite
    } else {
        CoreKind::Protogrid
    };
    let info = snapshot.core(active);
    let features = info.map(|info| info.features).unwrap_or_default();
    Frame::new()
        .fill(if selected { p.accent_soft } else { p.panel_2 })
        .stroke(Stroke::new(1.0, if selected { p.accent } else { p.line }))
        .corner_radius(10)
        .inner_margin(Margin::same(11))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(theme::medium("ProtoGrid-core", 12.0));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.selectable_value(&mut draft.core, CoreKind::Protogrid, "Обычный");
                        ui.selectable_value(&mut draft.core, CoreKind::ProtogridLite, "Lite");
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            info.and_then(|info| info.version.clone())
                                .map(|version| format!("v{version}"))
                                .unwrap_or_else(|| "не найден".into()),
                        )
                        .size(9.5)
                        .color(p.faint),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (radio, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                    ui.painter().circle_stroke(
                        radio.center(),
                        7.0,
                        Stroke::new(1.5, if selected { p.accent } else { p.line_strong }),
                    );
                    if selected {
                        ui.painter().circle_filled(radio.center(), 4.0, p.accent);
                    }
                });
            });
            ui.add_space(9.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                for protocol in core_protocols(active, features) {
                    mini_protocol_chip(ui, p, protocol);
                }
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                for feature in core_feature_list(features) {
                    mini_feature_chip(ui, p, feature);
                }
            });
        });
}

fn core_option(
    ui: &mut Ui,
    p: &Palette,
    snapshot: &Snapshot,
    kind: CoreKind,
    draft: &mut Settings,
) {
    let selected = draft.core == kind;
    let info = snapshot.core(kind);
    let features = info.map(|info| info.features).unwrap_or_default();
    let card = Frame::new()
        .fill(if selected { p.accent_soft } else { p.panel_2 })
        .stroke(Stroke::new(1.0, if selected { p.accent } else { p.line }))
        .corner_radius(10)
        .inner_margin(Margin::same(11))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(theme::medium(
                        match kind {
                            CoreKind::Protogrid => "ProtoGrid-core",
                            CoreKind::ProtogridLite => "ProtoGrid Lite",
                            CoreKind::Singbox => "sing-box",
                            CoreKind::Xray => "Xray-core",
                        },
                        12.0,
                    ));
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(
                                info.and_then(|info| info.version.clone())
                                    .map(|version| format!("v{version}"))
                                    .unwrap_or_else(|| "не найден".into()),
                            )
                            .size(9.5)
                            .color(p.faint),
                        );
                        if let Some(latest) = snapshot
                            .core_update(kind)
                            .filter(|update| update.available)
                            .and_then(|update| update.latest.as_deref())
                        {
                            ui.label(
                                RichText::new(format!("· есть {latest}"))
                                    .size(9.5)
                                    .color(p.amber),
                            );
                        }
                    });
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (radio, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                    ui.painter().circle_stroke(
                        radio.center(),
                        7.0,
                        Stroke::new(1.5, if selected { p.accent } else { p.line_strong }),
                    );
                    if selected {
                        ui.painter().circle_filled(radio.center(), 4.0, p.accent);
                    }
                });
            });
            ui.add_space(9.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                for protocol in core_protocols(kind, features) {
                    mini_protocol_chip(ui, p, protocol);
                }
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                for feature in core_feature_list(features) {
                    mini_feature_chip(ui, p, feature);
                }
            });
        });
    let response = ui
        .interact(
            card.response.rect,
            ui.id().with(("core", kind.name())),
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        draft.core = kind;
        if !kind.is_singbox_like() {
            draft.tun_enabled = false;
        }
    }
}

fn settings_backup(ui: &mut Ui, p: &Palette, view: &mut View, engine: &Engine) {
    settings_card(
        ui,
        p,
        "Экспорт и импорт",
        "Перенос настроек и профилей маршрутизации между устройствами",
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 12))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if action_button(
                            ui,
                            p,
                            egui_phosphor::regular::FLOPPY_DISK,
                            "Экспорт настроек",
                            BtnKind::Outline,
                        )
                        .clicked()
                        {
                            if let Some(path) = rfd::FileDialog::new()
                                .set_title("Экспорт настроек ProtoGrid")
                                .set_file_name("protogrid-settings.json")
                                .add_filter("JSON", &["json"])
                                .save_file()
                            {
                                engine.export_settings_to(&path);
                            }
                        }
                        if action_button(
                            ui,
                            p,
                            egui_phosphor::regular::ARROWS_DOWN_UP,
                            "Импорт настроек",
                            BtnKind::Ghost,
                        )
                        .clicked()
                        {
                            if let Some(path) = rfd::FileDialog::new()
                                .set_title("Импорт настроек ProtoGrid")
                                .add_filter("JSON", &["json"])
                                .pick_file()
                            {
                                if engine.import_settings_from(&path) {
                                    // Re-read from the next snapshot instead of
                                    // keeping the pre-import draft on screen.
                                    view.settings_draft = None;
                                    view.settings_text = None;
                                }
                            }
                        }
                    });
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Файл содержит только настройки, правила и профили маршрутизации. \
                             Серверы, UUID, пароли и подписки в него не попадают.",
                        )
                        .size(10.5)
                        .color(p.faint),
                    );
                });
        },
    );
}

fn settings_about(ui: &mut Ui, p: &Palette, snapshot: &Snapshot, engine: &Engine) {
    settings_card(
        ui,
        p,
        "О приложении",
        "ProtoGrid · нативный клиент ProtoGrid, sing-box и Xray-core",
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_grid(ui, 3, 0.0, |ui, index| match index {
                        0 => {
                            ui.label(
                                RichText::new("Версия")
                                    .size(9.5)
                                    .color(p.faint)
                                    .family(FontFamily::Name("Medium".into())),
                            );
                            ui.label(theme::medium(
                                format!("{} · {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS),
                                12.5,
                            ));
                        }
                        1 => {
                            ui.label(
                                RichText::new("Папка данных")
                                    .size(9.5)
                                    .color(p.faint)
                                    .family(FontFamily::Name("Medium".into())),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&snapshot.data_dir)
                                        .size(11.0)
                                        .color(p.muted)
                                        .family(FontFamily::Monospace),
                                )
                                .truncate()
                                .selectable(false),
                            );
                            ui.label(
                                RichText::new(&snapshot.config_path)
                                    .size(9.5)
                                    .color(p.faint)
                                    .family(FontFamily::Monospace),
                            );
                        }
                        _ => {
                            ui.label(
                                RichText::new("Данные")
                                    .size(9.5)
                                    .color(p.faint)
                                    .family(FontFamily::Name("Medium".into())),
                            );
                            ui.label(
                                RichText::new("Настройки, подписки и кэш ядер хранятся локально.")
                                    .size(10.5)
                                    .color(p.muted),
                            );
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Открыть папку").size(11.0).color(p.muted),
                                    )
                                    .fill(p.panel_2)
                                    .stroke(Stroke::new(1.0, p.line))
                                    .corner_radius(7),
                                )
                                .clicked()
                            {
                                engine.open_data_dir();
                            }
                        }
                    });
                    ui.add_space(12.0);
                    let (line, _) = ui
                        .allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                    ui.painter().rect_filled(line, 0, p.line);
                    ui.add_space(10.0);
                    settings_updates(ui, p, snapshot, engine);
                });
        },
    );
}

fn settings_updates(ui: &mut Ui, p: &Palette, snapshot: &Snapshot, engine: &Engine) {
    let update: &UpdateState = &snapshot.update;
    let (status, color) = if update.checking {
        ("Проверяем обновления на GitHub…".to_string(), p.faint)
    } else if let Some(available) = update.available.as_ref() {
        let mut status = format!(
            "Доступна ProtoGrid {}. Сейчас установлена {}.",
            available.version, update.current
        );
        if let Some(date) = available.published.as_deref() {
            status.push_str(&format!(" Опубликована {date}."));
        }
        if available.prerelease {
            status.push_str(" public beta.");
        }
        (status, p.amber)
    } else if let Some(error) = update.error.as_ref() {
        (format!("Не удалось проверить обновления: {error}"), p.red)
    } else if update.checked {
        (
            format!("ProtoGrid {} — последняя версия.", update.current),
            p.muted,
        )
    } else {
        ("Проверка ещё не выполнялась.".to_string(), p.muted)
    };
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_max_width((ui.available_width() - 360.0).max(180.0));
            ui.label(theme::medium("Обновления", 12.5));
            ui.label(RichText::new(status).size(10.5).color(color));
            if let Some(available) = update.available.as_ref() {
                let hint = if update.downloading {
                    "Файл скачивается…".to_string()
                } else if let Some(path) = update.downloaded.as_ref() {
                    format!("Файл готов: {}", path.display())
                } else if available.asset_url.is_empty() {
                    "Для этой платформы нет готового файла — откройте страницу релиза."
                        .to_string()
                } else {
                    let action = if cfg!(target_os = "windows") {
                        "Нажмите «Установить»: ProtoGrid закроется, обновится и запустится снова"
                    } else {
                        "Автоустановка сейчас доступна в Windows; откройте папку или страницу релиза"
                    };
                    let size = if available.asset_size > 0 {
                        format!("Файл {}. ", bytes_f(available.asset_size as f64))
                    } else {
                        String::new()
                    };
                    format!(
                        "{size}{action}. Ядро ProtoGrid-core входит в сборку и обновляется вместе с приложением."
                    )
                };
                ui.label(RichText::new(hint).size(10.0).color(p.faint));
                if let Some(error) = update.error.as_deref() {
                    ui.label(
                        RichText::new(format!("Ошибка загрузки: {error}"))
                            .size(10.0)
                            .color(p.red),
                    );
                }
                if let Some(note) = available
                    .notes
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                {
                    ui.label(
                        RichText::new(truncate(note.trim_start_matches('#').trim(), 120))
                            .size(10.0)
                            .color(p.faint),
                    );
                }
            }
            let mut cores = Vec::new();
            let mut core_errors = Vec::new();
            for (name, core) in [
                ("sing-box", &snapshot.core_updates.singbox),
                ("Xray", &snapshot.core_updates.xray),
            ] {
                if let Some(latest) = core.latest.as_deref().filter(|_| core.available) {
                    cores.push(format!("{name} {latest}"));
                }
                if let Some(error) = core.error.as_deref() {
                    core_errors.push(format!("{name}: {error}"));
                }
            }
            if !cores.is_empty() {
                ui.label(
                    RichText::new(format!("Доступны ядра: {}.", cores.join(", ")))
                        .size(10.5)
                        .color(p.amber),
                );
            }
            if !core_errors.is_empty() {
                ui.label(
                    RichText::new(format!("Ядра: {}.", core_errors.join("; ")))
                        .size(9.5)
                        .color(p.faint),
                );
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if action_button(
                ui,
                p,
                egui_phosphor::regular::ARROWS_CLOCKWISE,
                "Проверить",
                BtnKind::Ghost,
            )
            .clicked()
            {
                engine.check_updates();
            }
            let Some(available) = update.available.as_ref() else {
                return;
            };
            if update.downloading {
                ui.spinner();
            } else if update.downloaded.is_some() {
                if cfg!(target_os = "windows")
                    && action_button(
                        ui,
                        p,
                        egui_phosphor::regular::POWER,
                        "Установить и перезапустить",
                        BtnKind::Primary,
                    )
                    .clicked()
                {
                    engine.install_update();
                }
                if action_button(
                    ui,
                    p,
                    egui_phosphor::regular::FOLDER_OPEN,
                    "Открыть папку",
                    BtnKind::Outline,
                )
                .clicked()
                {
                    engine.open_downloaded_update();
                }
            } else if !available.asset_url.is_empty()
                && action_button(
                    ui,
                    p,
                    egui_phosphor::regular::DOWNLOAD_SIMPLE,
                    &format!("Скачать {}", available.version),
                    BtnKind::Primary,
                )
                .clicked()
            {
                engine.download_update();
            }
            if !available.page_url.trim().is_empty()
                && action_button(
                    ui,
                    p,
                    egui_phosphor::regular::ARROW_SQUARE_OUT,
                    "Релиз",
                    BtnKind::Ghost,
                )
                .clicked()
            {
                engine.open_release_page();
            }
        });
    });
}

/* -------------------------------------------------------------------------- */
/* Information                                                                */
/* -------------------------------------------------------------------------- */

fn info_page(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, _engine: &Engine) {
    page_head(
        ui,
        p,
        "Информация",
        "Простыми словами: как работает подключение, зачем три ядра и что выбрать",
        |ui| {
            if action_button(
                ui,
                p,
                egui_phosphor::regular::GEAR_SIX,
                "Настройки ядра",
                BtnKind::Outline,
            )
            .clicked()
            {
                view.page = Page::Settings;
                view.settings_draft = Some(settings_draft(snapshot));
                view.settings_text = None;
            }
        },
    );
    info_route_card(ui, p);
    ui.add_space(14.0);
    info_cheatsheet(ui, p);
    ui.add_space(14.0);
    info_cores_section(ui, p, snapshot);
    ui.add_space(14.0);
    info_protocols_section(ui, p);
    ui.add_space(14.0);
    info_transport_section(ui, p);
    ui.add_space(14.0);
    info_tun_section(ui, p);
    ui.add_space(14.0);
    info_sysproxy_section(ui, p);
    ui.add_space(14.0);
    info_choice_section(ui, p, snapshot);
    ui.add_space(20.0);
}

fn info_route_card(ui: &mut Ui, p: &Palette) {
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(16)
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            Frame::new()
                .inner_margin(Margin::symmetric(20, 18))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(theme::semibold("Как работает подключение", 14.0));
                            ui.label(
                                RichText::new(
                                    "ProtoGrid — посредник между вашим устройством и сервером. \
                                     Он забирает трафик, шифрует его и отправляет по туннелю.",
                                )
                                .size(11.5)
                                .color(p.muted),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            pill(
                                ui,
                                "4 шага",
                                p.accent_2,
                                p.accent_soft,
                                Stroke::new(1.0, p.accent_line),
                            );
                        });
                    });
                    ui.add_space(14.0);
                    paint_route_diagram(ui, p);
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(
                            "Снаружи виден только зашифрованный трафик до сервера. \
                             Провайдер не знает, какие сайты вы открываете.",
                        )
                        .size(10.5)
                        .color(p.faint),
                    );
                });
        });
}

fn paint_route_diagram(ui: &mut Ui, p: &Palette) {
    let width = ui.available_width().max(240.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 116.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let gap = (width * 0.032).clamp(8.0, 24.0);
    let node_w = ((width - gap * 3.0) / 4.0).max(58.0);
    let node_h = 94.0;
    let top = rect.top() + 8.0;
    let nodes = [
        (
            egui_phosphor::regular::DESKTOP,
            "Вы",
            "браузер и игры",
            p.accent,
        ),
        (
            egui_phosphor::regular::SHIELD_CHECK,
            "ProtoGrid",
            "ловит трафик",
            p.cyan,
        ),
        (
            egui_phosphor::regular::LOCK_KEY,
            "Туннель",
            "шифрует данные",
            p.violet,
        ),
        (
            egui_phosphor::regular::GLOBE,
            "Сервер",
            "выход в интернет",
            p.green,
        ),
    ];
    for (index, (icon, title, subtitle, color)) in nodes.iter().enumerate() {
        let left = rect.left() + index as f32 * (node_w + gap);
        let node = Rect::from_min_size(egui::pos2(left, top), Vec2::new(node_w, node_h));
        painter.rect(
            node,
            CornerRadius::same(12),
            p.panel_2,
            Stroke::new(1.0, tinted(*color, if p.dark { 80 } else { 60 })),
            egui::StrokeKind::Inside,
        );
        let center_x = node.center().x;
        painter.circle_filled(
            egui::pos2(center_x, top + 27.0),
            15.0,
            tinted(*color, if p.dark { 34 } else { 24 }),
        );
        painter.text(
            egui::pos2(center_x, top + 27.0),
            Align2::CENTER_CENTER,
            *icon,
            FontId::new(17.0, FontFamily::Proportional),
            *color,
        );
        painter.text(
            egui::pos2(center_x, top + 53.0),
            Align2::CENTER_CENTER,
            truncate(title, 14),
            medium_font(11.5),
            p.text,
        );
        painter.text(
            egui::pos2(center_x, top + 71.0),
            Align2::CENTER_CENTER,
            truncate(subtitle, 17),
            FontId::proportional(9.0),
            p.faint,
        );
        if index + 1 < nodes.len() {
            let y = top + node_h * 0.5;
            let start = egui::pos2(node.right() + 3.0, y);
            let end = egui::pos2(node.right() + gap - 3.0, y);
            painter.line_segment([start, end], Stroke::new(1.5, p.line_strong));
            painter.add(egui::Shape::convex_polygon(
                vec![
                    end,
                    egui::pos2(end.x - 6.0, end.y - 4.0),
                    egui::pos2(end.x - 6.0, end.y + 4.0),
                ],
                p.line_strong,
                Stroke::NONE,
            ));
        }
    }
}

fn info_cheatsheet(ui: &mut Ui, p: &Palette) {
    let terms = [
        (
            egui_phosphor::regular::CUBE,
            "Ядро",
            "Движок, который строит туннель и говорит с сервером.",
            p.accent,
        ),
        (
            egui_phosphor::regular::PLUG,
            "Протокол",
            "Язык общения с сервером: VLESS, VMess, Trojan и другие.",
            p.violet,
        ),
        (
            egui_phosphor::regular::ROAD_HORIZON,
            "Транспорт",
            "Способ доставки: TCP, WebSocket, XHTTP, QUIC.",
            p.cyan,
        ),
        (
            egui_phosphor::regular::SHIELD,
            "TUN",
            "Перехват всего трафика системы. Нужны права администратора.",
            p.amber,
        ),
    ];
    card_grid(ui, 4, 12.0, |ui, index| {
        let (icon, title, text, color) = terms[index];
        info_term_tile(ui, p, icon, title, text, color);
    });
}

fn info_term_tile(ui: &mut Ui, p: &Palette, icon: &str, title: &str, text: &str, color: Color32) {
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(12)
        .inner_margin(Margin::same(13))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(92.0);
            icon_box(
                ui,
                p,
                icon,
                color,
                tinted(color, if p.dark { 32 } else { 22 }),
                30.0,
            );
            ui.add_space(8.0);
            ui.label(theme::semibold(title, 11.5));
            ui.label(RichText::new(text).size(10.0).color(p.muted));
        });
}

fn info_cores_section(ui: &mut Ui, p: &Palette, snapshot: &Snapshot) {
    let selected = snapshot.config.settings.core;
    settings_card(
        ui,
        p,
        "Три ядра — три инструмента",
        "У ProtoGrid-core два варианта: обычный и Lite. Переключить ядро можно в «Настройках».",
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(
                            "Все ядра запускают прокси, но умеют разные протоколы и транспорты. \
                             Поэтому один и тот же сервер может работать в одном ядре и не работать в другом.",
                        )
                        .size(10.5)
                        .color(p.muted),
                    );
                    ui.add_space(12.0);
                    card_grid(ui, 3, 12.0, |ui, index| match index {
                        0 => info_core_tile(
                            ui,
                            p,
                            "ProtoGrid-core",
                            "Обычный и Lite · два варианта",
                            egui_phosphor::regular::ROCKET,
                            p.accent,
                            "Рекомендуется",
                            p.green,
                            &[
                                "Обычный: XHTTP, mKCP, XDRIVE, MASQUE",
                                "Lite: VLESS/Reality по TCP и Hysteria2",
                                "TUN и системный прокси в обоих",
                                "Hysteria2, TUIC и OpenVPN — в обычном",
                            ],
                            "Lite — когда нужен только VLESS и минимальный клиент.",
                            matches!(
                                selected,
                                CoreKind::Protogrid | CoreKind::ProtogridLite
                            ),
                        ),
                        1 => info_core_tile(
                            ui,
                            p,
                            "sing-box",
                            "Стоковый · стабильная база",
                            egui_phosphor::regular::CUBE,
                            p.cyan,
                            "Стабильный",
                            p.cyan,
                            &[
                                "TUN и системный прокси",
                                "Hysteria2 и TUIC",
                                "Clash API и selector",
                                "Без XHTTP, mKCP и VLESS Encryption",
                            ],
                            "Для чистого sing-box-стека.",
                            selected == CoreKind::Singbox,
                        ),
                        _ => info_core_tile(
                            ui,
                            p,
                            "Xray-core",
                            "Эталон Xray-стека",
                            egui_phosphor::regular::ATOM,
                            p.amber,
                            "Для Xray",
                            p.amber,
                            &[
                                "XHTTP, mKCP, XDRIVE",
                                "Reality 26 и VLESS Encryption",
                                "VLESS, VMess, Trojan, SS",
                                "Без TUN, Hysteria2 и TUIC",
                            ],
                            "Для Xray-серверов и тонкой настройки.",
                            selected == CoreKind::Xray,
                        ),
                    });
                    ui.add_space(12.0);
                    info_why_cores(ui, p);
                });
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn info_core_tile(
    ui: &mut Ui,
    p: &Palette,
    title: &str,
    subtitle: &str,
    icon: &str,
    color: Color32,
    tag: &str,
    tag_color: Color32,
    bullets: &[&str],
    footer: &str,
    selected: bool,
) {
    Frame::new()
        .fill(if selected { p.accent_soft } else { p.panel_2 })
        .stroke(Stroke::new(
            1.0,
            if selected { p.accent_line } else { p.line },
        ))
        .corner_radius(12)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(230.0);
            ui.horizontal_top(|ui| {
                icon_box(
                    ui,
                    p,
                    icon,
                    color,
                    tinted(color, if p.dark { 34 } else { 24 }),
                    34.0,
                );
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.label(theme::semibold(title, 12.5));
                    ui.label(RichText::new(subtitle).size(9.5).color(p.faint));
                });
            });
            ui.add_space(8.0);
            if selected {
                pill(
                    ui,
                    "Сейчас выбрано",
                    p.accent_2,
                    p.accent_soft,
                    Stroke::new(1.0, p.accent_line),
                );
            } else {
                pill(
                    ui,
                    tag,
                    tag_color,
                    tinted(tag_color, if p.dark { 28 } else { 18 }),
                    Stroke::new(1.0, tinted(tag_color, if p.dark { 80 } else { 60 })),
                );
            }
            ui.add_space(8.0);
            for bullet in bullets {
                let negative = bullet.starts_with("Без ") || bullet.starts_with("Нет ");
                let (bullet_icon, bullet_color) = if negative {
                    (egui_phosphor::regular::X_CIRCLE, p.red)
                } else {
                    (egui_phosphor::regular::CHECK_CIRCLE, p.green)
                };
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(bullet_icon).size(11.0).color(bullet_color));
                    ui.add(
                        egui::Label::new(RichText::new(*bullet).size(10.0).color(p.muted)).wrap(),
                    );
                });
            }
            ui.add_space(6.0);
            ui.label(RichText::new(footer).size(9.5).color(p.faint));
        });
}

fn info_why_cores(ui: &mut Ui, p: &Palette) {
    Frame::new()
        .fill(p.panel_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(10)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(theme::semibold("Почему ядра разные?", 11.5));
            ui.label(
                RichText::new(
                    "sing-box и Xray — независимые проекты. Они по-разному развивают одни и те же \
                     протоколы, поэтому их возможности не совпадают.",
                )
                .size(10.5)
                .color(p.muted),
            );
            ui.add_space(8.0);
            card_grid(ui, 2, 12.0, |ui, index| {
                let (title, text, color) = if index == 0 {
                    (
                        "sing-box силён",
                        "TUN, Hysteria2, TUIC, selector и Clash API.",
                        p.cyan,
                    )
                } else {
                    (
                        "Xray силён",
                        "XHTTP, mKCP, XDRIVE, VLESS Encryption и Reality 26.",
                        p.amber,
                    )
                };
                Frame::new()
                    .fill(tinted(color, if p.dark { 20 } else { 12 }))
                    .stroke(Stroke::new(
                        1.0,
                        tinted(color, if p.dark { 70 } else { 50 }),
                    ))
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(theme::medium(title, 10.5));
                        ui.label(RichText::new(text).size(10.0).color(p.muted));
                    });
            });
            ui.add_space(8.0);
            Frame::new()
                .fill(p.accent_soft)
                .stroke(Stroke::new(1.0, p.accent_line))
                .corner_radius(8)
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(
                            "ProtoGrid-core = sing-box + недостающие Xray-транспорты. \
                             Одно ядро, которое понимает почти все серверы. \
                             ProtoGrid Lite — тот же VLESS/Reality, но без лишнего кода.",
                        )
                        .size(10.5)
                        .color(p.accent_2),
                    );
                });
        });
}

fn info_protocols_section(ui: &mut Ui, p: &Palette) {
    settings_card(
        ui,
        p,
        "Протоколы простыми словами",
        "Протокол — это язык, на котором клиент договаривается с сервером.",
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(
                            "Вам не нужно выбирать протокол вручную: ProtoGrid определяет его из ссылки \
                             или подписки. Ниже — чтобы понимать, что происходит.",
                        )
                        .size(10.5)
                        .color(p.muted),
                    );
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("КЛАССИЧЕСКИЕ TCP-ПРОТОКОЛЫ")
                            .size(8.5)
                            .color(p.faint)
                            .family(FontFamily::Name("Medium".into())),
                    );
                    ui.add_space(6.0);
                    card_grid(ui, 2, 12.0, |ui, index| {
                        if index == 0 {
                            info_protocol_tile(
                                ui,
                                p,
                                Protocol::Vless,
                                "TCP · TLS/Reality",
                                "Лёгкий и быстрый",
                                "Современный протокол без лишнего: UUID вместо пароля, поддержка Reality, \
                                 Vision и UDP. Обычно самый быстрый выбор для TCP-серверов.",
                                "Если сервер даёт vless:// — берите его.",
                            );
                        } else {
                            info_protocol_tile(
                                ui,
                                p,
                                Protocol::Vmess,
                                "TCP · TLS",
                                "Старый, но живой",
                                "Чуть тяжелее VLESS, зато поддерживается почти везде: UUID, alterId, AEAD. \
                                 Хорошо подходит для старых подписок.",
                                "Когда сервер даёт vmess://.",
                            );
                        }
                    });
                    ui.add_space(12.0);
                    card_grid(ui, 2, 12.0, |ui, index| {
                        if index == 0 {
                            info_protocol_tile(
                                ui,
                                p,
                                Protocol::Trojan,
                                "TCP · TLS",
                                "Маскировка под HTTPS",
                                "Выглядит как обычный HTTPS-сайт. Пароль и TLS, простая настройка, \
                                 неплохая маскировка от фильтрации.",
                                "Когда сервер даёт trojan://.",
                            );
                        } else {
                            info_protocol_tile(
                                ui,
                                p,
                                Protocol::Shadowsocks,
                                "TCP · SIP002",
                                "Простой и быстрый",
                                "Пароль и метод шифрования, без TLS внутри. Поддерживает плагины \
                                 obfs-local и v2ray-plugin.",
                                "Для лёгких серверов и плагинов.",
                            );
                        }
                    });
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("БЫСТРЫЕ QUIC-ПРОТОКОЛЫ")
                            .size(8.5)
                            .color(p.faint)
                            .family(FontFamily::Name("Medium".into())),
                    );
                    ui.add_space(6.0);
                    card_grid(ui, 2, 12.0, |ui, index| {
                        if index == 0 {
                            info_protocol_tile(
                                ui,
                                p,
                                Protocol::Hysteria2,
                                "QUIC",
                                "Скорость на плохой сети",
                                "Работает поверх QUIC, хорошо переживает потери пакетов и высокий пинг. \
                                 Есть маскировка obfs Salamander.",
                                "Только sing-box и ProtoGrid.",
                            );
                        } else {
                            info_protocol_tile(
                                ui,
                                p,
                                Protocol::Tuic,
                                "QUIC",
                                "QUIC с настройками",
                                "Ещё один QUIC-протокол: congestion control, UDP relay и несколько \
                                 режимов передачи.",
                                "Только sing-box и ProtoGrid.",
                            );
                        }
                    });
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("ОСОБЫЕ ПОДКЛЮЧЕНИЯ")
                            .size(8.5)
                            .color(p.faint)
                            .family(FontFamily::Name("Medium".into())),
                    );
                    ui.add_space(6.0);
                    card_grid(ui, 2, 12.0, |ui, index| {
                        if index == 0 {
                            info_protocol_tile(
                                ui,
                                p,
                                Protocol::Masque,
                                "HTTP/3 · QUIC",
                                "Маскировка под HTTP/3",
                                "Трафик выглядит как обычный HTTP/3. Полезно там, где QUIC разрешён, \
                                 а VPN-протоколы фильтруются.",
                                "ProtoGrid и Xray при поддержке ядра.",
                            );
                        } else {
                            info_protocol_tile(
                                ui,
                                p,
                                Protocol::OpenVpn,
                                "UDP/TCP · TLS",
                                "Классический VPN",
                                "Готовый профиль .ovpn: сертификаты, TLS, auth-user-pass. Не прокси- \
                                 протокол, но удобен для корпоративных серверов.",
                                "ProtoGrid и sing-box 1.14+.",
                            );
                        }
                    });
                });
        },
    );
}

fn info_protocol_tile(
    ui: &mut Ui,
    p: &Palette,
    protocol: Protocol,
    transport: &str,
    headline: &str,
    text: &str,
    who: &str,
) {
    Frame::new()
        .fill(p.panel_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(12)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(142.0);
            ui.horizontal(|ui| {
                protocol_badge(ui, p, protocol);
                ui.label(RichText::new(transport).size(9.0).color(p.faint));
            });
            ui.add_space(7.0);
            ui.label(theme::semibold(headline, 11.5));
            ui.label(RichText::new(text).size(10.0).color(p.muted));
            ui.add_space(5.0);
            ui.label(RichText::new(who).size(9.5).color(p.faint));
        });
}

fn info_transport_section(ui: &mut Ui, p: &Palette) {
    settings_card(
        ui,
        p,
        "Транспорт: как везём данные",
        "Протокол отвечает «что», транспорт — «как». Шифрование оборачивает всё сверху.",
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    info_layer_stack(ui, p);
                    ui.add_space(14.0);
                    card_grid(ui, 3, 12.0, |ui, index| {
                        let (icon, title, text, color) = match index {
                            0 => (
                                egui_phosphor::regular::PLUG,
                                "TCP",
                                "База. Быстро и просто, но без маскировки.",
                                p.green,
                            ),
                            1 => (
                                egui_phosphor::regular::BROWSER,
                                "WebSocket",
                                "Маскировка под обычный сайт, дружит с CDN.",
                                p.cyan,
                            ),
                            _ => (
                                egui_phosphor::regular::ARROWS_LEFT_RIGHT,
                                "gRPC",
                                "HTTP/2-транспорт, стабилен у некоторых провайдеров.",
                                p.violet,
                            ),
                        };
                        info_transport_tile(ui, p, icon, title, text, color);
                    });
                    ui.add_space(12.0);
                    card_grid(ui, 3, 12.0, |ui, index| {
                        let (icon, title, text, color) = match index {
                            0 => (
                                egui_phosphor::regular::GLOBE,
                                "XHTTP",
                                "Обычные HTTP-запросы, CDN и HTTP/3. Только ProtoGrid и Xray.",
                                p.accent,
                            ),
                            1 => (
                                egui_phosphor::regular::LIGHTNING,
                                "mKCP",
                                "UDP-транспорт для плохих сетей. Только ProtoGrid и Xray.",
                                p.amber,
                            ),
                            _ => (
                                egui_phosphor::regular::WAVES,
                                "QUIC",
                                "Для Hysteria2 и TUIC. Быстро восстанавливается после потерь.",
                                p.red,
                            ),
                        };
                        info_transport_tile(ui, p, icon, title, text, color);
                    });
                });
        },
    );
}

fn info_layer_stack(ui: &mut Ui, p: &Palette) {
    let layers = [
        (
            egui_phosphor::regular::LIGHTBULB,
            "Что вы делаете",
            "сайты, игры, приложения",
            p.green,
        ),
        (
            egui_phosphor::regular::PLUG,
            "Протокол",
            "VLESS · VMess · Trojan · Shadowsocks",
            p.violet,
        ),
        (
            egui_phosphor::regular::ROAD_HORIZON,
            "Транспорт",
            "XHTTP · WebSocket · gRPC · TCP · mKCP",
            p.cyan,
        ),
        (
            egui_phosphor::regular::LOCK_KEY,
            "Шифрование",
            "TLS · Reality",
            p.amber,
        ),
    ];
    for (index, (icon, title, examples, color)) in layers.iter().enumerate() {
        Frame::new()
            .fill(tinted(*color, if p.dark { 20 } else { 12 }))
            .stroke(Stroke::new(
                1.0,
                tinted(*color, if p.dark { 70 } else { 50 }),
            ))
            .corner_radius(10)
            .inner_margin(Margin::symmetric(14, 9))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    icon_box(
                        ui,
                        p,
                        icon,
                        *color,
                        tinted(*color, if p.dark { 36 } else { 24 }),
                        30.0,
                    );
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.label(theme::medium(*title, 11.5));
                        ui.label(RichText::new(*examples).size(10.0).color(p.muted));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{}/{}", index + 1, layers.len()))
                                .size(9.0)
                                .color(p.faint),
                        );
                    });
                });
            });
        if index + 1 < layers.len() {
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(egui_phosphor::regular::ARROW_DOWN)
                        .size(14.0)
                        .color(p.faint),
                );
            });
        }
    }
}

fn info_transport_tile(
    ui: &mut Ui,
    p: &Palette,
    icon: &str,
    title: &str,
    text: &str,
    color: Color32,
) {
    Frame::new()
        .fill(p.panel_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(12)
        .inner_margin(Margin::same(13))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(86.0);
            ui.horizontal_top(|ui| {
                icon_box(
                    ui,
                    p,
                    icon,
                    color,
                    tinted(color, if p.dark { 32 } else { 22 }),
                    28.0,
                );
                ui.add_space(7.0);
                ui.vertical(|ui| {
                    ui.label(theme::semibold(title, 11.0));
                    ui.add(egui::Label::new(RichText::new(text).size(9.5).color(p.muted)).wrap());
                });
            });
        });
}

fn info_tun_section(ui: &mut Ui, p: &Palette) {
    settings_card(
        ui,
        p,
        "TUN или системный прокси?",
        "Оба режима пускают трафик через прокси, но перехватывают его по-разному.",
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    card_grid(ui, 2, 14.0, |ui, index| {
                        if index == 0 {
                            info_mode_tile(
                                ui,
                                p,
                                egui_phosphor::regular::GLOBE,
                                "Системный прокси",
                                "Без прав администратора",
                                p.green,
                                "Прокси прописывается в настройках ОС. Его используют браузер и \
                                 программы, которые умеют системный прокси.",
                                &[
                                    "Просто и без администратора",
                                    "Хорошо для браузера",
                                    "Игры могут его игнорировать",
                                ],
                            );
                        } else {
                            info_mode_tile(
                                ui,
                                p,
                                egui_phosphor::regular::SHIELD_CHECK,
                                "TUN-режим",
                                "Нужны права администратора",
                                p.amber,
                                "Создаёт виртуальный сетевой адаптер и забирает весь трафик системы — \
                                 даже от программ, которые не знают о прокси.",
                                &[
                                    "Весь трафик, включая игры",
                                    "Работает с любыми приложениями",
                                    "Нужны права администратора",
                                ],
                            );
                        }
                    });
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new("ПРАВА ДЛЯ TUN")
                            .size(8.5)
                            .color(p.faint)
                            .family(FontFamily::Name("Medium".into())),
                    );
                    ui.add_space(6.0);
                    card_grid(ui, 3, 12.0, |ui, index| {
                        let (icon, title, text) = match index {
                            0 => (
                                egui_phosphor::regular::WINDOWS_LOGO,
                                "Windows",
                                "Запустите ProtoGrid от имени администратора. wintun.dll должна лежать \
                                 рядом с ядром (в комплекте — рядом с ProtoGrid.exe).",
                            ),
                            1 => (
                                egui_phosphor::regular::LINUX_LOGO,
                                "Linux",
                                "Запуск от root или с CAP_NET_ADMIN.",
                            ),
                            _ => (
                                egui_phosphor::regular::APPLE_LOGO,
                                "macOS",
                                "Запуск с правами администратора.",
                            ),
                        };
                        info_os_tile(ui, p, icon, title, text, p.amber);
                    });
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(
                            "Если прав нет — выключите TUN и пользуйтесь системным прокси или \
                             локальными HTTP/SOCKS-портами: им администратор не нужен.",
                        )
                        .size(10.0)
                        .color(p.faint),
                    );
                });
        },
    );
}

fn info_sysproxy_section(ui: &mut Ui, p: &Palette) {
    settings_card(
        ui,
        p,
        "Системный прокси на разных ОС",
        "Где он есть, что именно настраивает и какие программы его замечают.",
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(
                            "Системный прокси — это запись в настройках ОС: «HTTP/HTTPS и SOCKS \
                             доступны на 127.0.0.1». Сам по себе он трафик не перехватывает — \
                             приложение должно уметь читать эти настройки.",
                        )
                        .size(10.5)
                        .color(p.muted),
                    );
                    ui.add_space(12.0);
                    card_grid(ui, 2, 12.0, |ui, index| match index {
                        0 => info_os_tile(
                            ui,
                            p,
                            egui_phosphor::regular::WINDOWS_LOGO,
                            "Windows",
                            "Реестр HKCU и WinINet: HTTP/HTTPS/SOCKS указывают на локальные \
                             порты. Работает в Edge, Chrome и WinINet/WinHTTP-приложениях; \
                             игры и консольные утилиты часто его игнорируют.",
                            p.accent,
                        ),
                        1 => info_os_tile(
                            ui,
                            p,
                            egui_phosphor::regular::LINUX_LOGO,
                            "Linux",
                            "GNOME — gsettings (org.gnome.system.proxy), KDE — kioslaverc. \
                             Покрывает GTK/libproxy и KDE/KIO, включая Chromium. Без GNOME/KDE \
                             (i3, Hyprland, WSL) автонастройки нет — укажите прокси вручную.",
                            p.amber,
                        ),
                        2 => info_os_tile(
                            ui,
                            p,
                            egui_phosphor::regular::APPLE_LOGO,
                            "macOS",
                            "networksetup для всех сетевых сервисов: web, secure web и SOCKS \
                             proxy на 127.0.0.1. Используют Safari, Chrome и приложения на \
                             CFNetwork/URLSession. Старые ручные значения не восстанавливаются.",
                            p.cyan,
                        ),
                        _ => info_os_tile(
                            ui,
                            p,
                            egui_phosphor::regular::ANDROID_LOGO,
                            "Android",
                            "В Android-клиенте системного прокси нет: VpnService + TUN (gvisor) \
                             забирает трафик целиком. Настройки Wi-Fi proxy приложение не меняет.",
                            p.green,
                        ),
                    });
                    ui.add_space(10.0);
                    Frame::new()
                        .fill(p.accent_soft)
                        .stroke(Stroke::new(1.0, p.accent_line))
                        .corner_radius(8)
                        .inner_margin(Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new(
                                    "Важно: curl, git, apt, многие игры и часть Electron/Java-\
                                     приложений системный прокси не читают и идут напрямую. \
                                     Переменные http_proxy/https_proxy приложение не выставляет. \
                                     Для перехвата всего трафика нужен TUN.",
                                )
                                .size(10.0)
                                .color(p.accent_2),
                            );
                        });
                });
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn info_mode_tile(
    ui: &mut Ui,
    p: &Palette,
    icon: &str,
    title: &str,
    tag: &str,
    tag_color: Color32,
    text: &str,
    bullets: &[&str],
) {
    Frame::new()
        .fill(p.panel_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(12)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(190.0);
            ui.horizontal_top(|ui| {
                icon_box(
                    ui,
                    p,
                    icon,
                    tag_color,
                    tinted(tag_color, if p.dark { 34 } else { 24 }),
                    34.0,
                );
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.label(theme::semibold(title, 12.0));
                    pill(
                        ui,
                        tag,
                        tag_color,
                        tinted(tag_color, if p.dark { 26 } else { 16 }),
                        Stroke::new(1.0, tinted(tag_color, if p.dark { 70 } else { 50 })),
                    );
                });
            });
            ui.add_space(8.0);
            ui.label(RichText::new(text).size(10.0).color(p.muted));
            ui.add_space(6.0);
            for (index, bullet) in bullets.iter().enumerate() {
                let negative = index + 1 == bullets.len();
                let (bullet_icon, bullet_color) = if negative {
                    (egui_phosphor::regular::X_CIRCLE, p.red)
                } else {
                    (egui_phosphor::regular::CHECK_CIRCLE, p.green)
                };
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(bullet_icon).size(11.0).color(bullet_color));
                    ui.add(
                        egui::Label::new(RichText::new(*bullet).size(9.5).color(p.muted)).wrap(),
                    );
                });
            }
        });
}

fn info_os_tile(ui: &mut Ui, p: &Palette, icon: &str, title: &str, text: &str, color: Color32) {
    Frame::new()
        .fill(p.panel_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(10)
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_top(|ui| {
                icon_box(
                    ui,
                    p,
                    icon,
                    color,
                    tinted(color, if p.dark { 30 } else { 20 }),
                    28.0,
                );
                ui.add_space(7.0);
                ui.vertical(|ui| {
                    ui.label(theme::semibold(title, 10.5));
                    ui.add(egui::Label::new(RichText::new(text).size(9.5).color(p.muted)).wrap());
                });
            });
        });
}

fn info_choice_section(ui: &mut Ui, p: &Palette, snapshot: &Snapshot) {
    let selected = match snapshot.config.settings.core {
        CoreKind::Protogrid => "ProtoGrid-core (обычный)",
        CoreKind::ProtogridLite => "ProtoGrid-core (Lite)",
        CoreKind::Singbox => "sing-box",
        CoreKind::Xray => "Xray-core",
    };
    settings_card(
        ui,
        p,
        "Что выбрать?",
        "Короткая шпаргалка для типичных случаев.",
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    Frame::new()
                        .fill(p.accent_soft)
                        .stroke(Stroke::new(1.0, p.accent_line))
                        .corner_radius(8)
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(egui_phosphor::regular::INFO)
                                        .size(13.0)
                                        .color(p.accent_2),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "Сейчас в настройках выбрано ядро: {selected}"
                                    ))
                                    .size(10.5)
                                    .color(p.accent_2),
                                );
                            });
                        });
                    ui.add_space(10.0);
                    for (icon, condition, answer, color) in [
                        (
                            egui_phosphor::regular::QUESTION,
                            "Не знаю, что выбрать",
                            "ProtoGrid — он понимает почти всё.",
                            p.accent,
                        ),
                        (
                            egui_phosphor::regular::SHIELD_CHECK,
                            "Нужен TUN для игр и всех программ",
                            "ProtoGrid или sing-box.",
                            p.amber,
                        ),
                        (
                            egui_phosphor::regular::LIGHTNING,
                            "Сервер Hysteria2 или TUIC",
                            "ProtoGrid или sing-box.",
                            p.red,
                        ),
                        (
                            egui_phosphor::regular::PLUG,
                            "Сервер Xray-only: XHTTP, mKCP, Reality 26",
                            "ProtoGrid; Xray-core — если нужен именно Xray.",
                            p.cyan,
                        ),
                        (
                            egui_phosphor::regular::LEAF,
                            "Нужен чистый sing-box без форка",
                            "sing-box.",
                            p.green,
                        ),
                        (
                            egui_phosphor::regular::FEATHER,
                            "Есть только VLESS/Reality или Hysteria2",
                            "ProtoGrid-core в режиме Lite — компактнее.",
                            p.green,
                        ),
                    ] {
                        Frame::new()
                            .fill(p.panel_2)
                            .stroke(Stroke::new(1.0, p.line))
                            .corner_radius(9)
                            .inner_margin(Margin::symmetric(11, 8))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal_top(|ui| {
                                    ui.label(RichText::new(icon).size(14.0).color(color));
                                    ui.add_space(2.0);
                                    ui.vertical(|ui| {
                                        ui.label(RichText::new(condition).size(10.5).color(p.text));
                                        ui.label(
                                            RichText::new(format!("→ {answer}"))
                                                .size(10.5)
                                                .color(color),
                                        );
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }
                });
        },
    );
}

/* -------------------------------------------------------------------------- */
/* Modals                                                                     */
/* -------------------------------------------------------------------------- */

pub fn modals(
    ctx: &egui::Context,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    engine: &Engine,
) {
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        if matches!(view.modal, Some(ModalState::TunNotice)) {
            engine.dismiss_tun_notice();
        }
        view.modal = None;
        view.confirm = None;
        return;
    }
    if view.modal.is_none() {
        return;
    }
    let frame = Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.line_strong))
        .corner_radius(16)
        .inner_margin(Margin::same(20));
    let viewport_height = ctx.input(|input| input.viewport_rect().height());
    let max_scroll = (viewport_height - 150.0).clamp(320.0, 720.0);
    let min_scroll = (viewport_height - 260.0).clamp(300.0, 620.0);
    let response = Modal::new(Id::new("protogrid-modal"))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(600.0);
            ScrollArea::vertical()
                .max_height(max_scroll)
                .min_scrolled_height(min_scroll)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .auto_shrink([false, true])
                .show(ui, |ui| match view.modal {
                    Some(ModalState::Import) => import_modal(ui, p, view, snapshot, engine),
                    Some(ModalState::Server) => server_modal(ui, p, view, snapshot, engine),
                    Some(ModalState::Subscription) => subscription_modal(ui, p, view, engine),
                    Some(ModalState::Rule) => rule_modal(ui, p, view, snapshot, engine),
                    Some(ModalState::ProfileName) => profile_name_modal(ui, p, view, engine),
                    Some(ModalState::NewProfile) => {
                        new_profile_modal(ui, p, view, snapshot, engine)
                    }
                    Some(ModalState::Confirm) => confirm_modal(ui, p, view, engine),
                    Some(ModalState::Help) => help_modal(ui, p, view),
                    Some(ModalState::TunNotice) => tun_notice_modal(ui, p, view, engine),
                    None => {}
                });
        });
    if response.should_close() {
        if matches!(view.modal, Some(ModalState::TunNotice)) {
            engine.dismiss_tun_notice();
        }
        view.modal = None;
        view.confirm = None;
    }
}

fn modal_title(ui: &mut Ui, p: &Palette, title: &str, text: &str) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(theme::semibold(title, 16.0));
            if !text.is_empty() {
                ui.label(RichText::new(text).size(10.5).color(p.muted));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if round_icon_button(ui, p, egui_phosphor::regular::X, "Закрыть").clicked() {
                ui.close();
            }
        });
    });
    ui.add_space(12.0);
}

fn tun_notice_modal(ui: &mut Ui, p: &Palette, view: &mut View, engine: &Engine) {
    modal_title(
        ui,
        p,
        "TUN включён, но нет прав администратора",
        "Сохранённые настройки требуют TUN; текущий запуск — без прав администратора.",
    );
    Frame::new()
        .fill(p.amber_soft)
        .corner_radius(8)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(
                    "ProtoGrid не может создать TUN-адаптер без прав администратора. \
                     TUN временно выключен: трафик пойдёт через системный прокси и локальные \
                     порты, а правила по процессам (например, Discord и Telegram) сейчас \
                     не применяются.",
                )
                .size(11.0)
                .color(p.amber),
            );
        });
    ui.add_space(10.0);
    for (title, text) in [
        (
            "Что такое TUN",
            "Это виртуальный сетевой адаптер, через который проходит весь трафик компьютера, \
             включая программы, игнорирующие системный прокси. Он требует прав администратора; \
             правила по процессам работают только вместе с TUN.",
        ),
        (
            "Что такое системный прокси",
            "ProtoGrid прописывает адрес и порт локального HTTP/SOCKS-прокси в настройки \
             операционной системы. Права администратора не нужны, но приложения должны \
             уметь использовать системный прокси.",
        ),
        (
            "Что где работает",
            "Windows и macOS: системный прокси работает без прав, TUN требует администратора. \
             Linux: системный прокси настраивается через GNOME/KDE, TUN требует root или \
             CAP_NET_ADMIN. Android: системного прокси нет, всегда работает VpnService + TUN.",
        ),
    ] {
        Frame::new()
            .fill(p.panel_2)
            .stroke(Stroke::new(1.0, p.line))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(theme::medium(title, 11.5));
                ui.label(RichText::new(text).size(10.5).color(p.muted));
            });
        ui.add_space(6.0);
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if action_button(
            ui,
            p,
            egui_phosphor::regular::ARROW_CLOCKWISE,
            "Перезапустить от администратора",
            BtnKind::Primary,
        )
        .clicked()
        {
            match engine.restart_as_admin() {
                Ok(()) => {}
                Err(error) => view.toast(error, ToastKind::Error),
            }
        }
        if action_button(
            ui,
            p,
            egui_phosphor::regular::PROHIBIT,
            "Продолжить без TUN",
            BtnKind::Ghost,
        )
        .clicked()
        {
            engine.continue_without_tun();
            ui.close();
        }
    });
}

fn help_modal(ui: &mut Ui, p: &Palette, view: &mut View) {
    modal_title(
        ui,
        p,
        "ProtoGrid",
        "Нативный клиент sing-box и Xray-core на egui.",
    );
    ui.label(
        RichText::new(
            "Серверы выбираются двойным щелчком по строке или кнопкой «Подключить». \
             Верхняя панель управляет соединением, пингом и перезапуском ядра.",
        )
        .size(11.5)
        .color(p.muted),
    );
    ui.add_space(10.0);
    for (title, text) in [
        (
            "Группы",
            "Вкладки над таблицей фильтруют серверы по подписке. «Все» показывает полный список.",
        ),
        (
            "Журнал",
            "Вывод приложения и ядра в реальном времени с фильтрами по уровню и тексту.",
        ),
        (
            "Маршрутизация",
            "Пресеты и собственные правила: PROXY, DIRECT или BLOCK.",
        ),
        (
            "Графики",
            "Скорость и распределение трафика по маршрутам за последние 15 минут.",
        ),
        (
            "Данные",
            "Настройки, подписки и кэш ядер хранятся локально в папке данных приложения.",
        ),
    ] {
        Frame::new()
            .fill(p.panel_2)
            .stroke(Stroke::new(1.0, p.line))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(theme::medium(title, 11.5));
                ui.label(RichText::new(text).size(10.5).color(p.muted));
            });
        ui.add_space(6.0);
    }
    Frame::new()
        .fill(p.accent_soft)
        .stroke(Stroke::new(1.0, p.accent_line))
        .corner_radius(8)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(egui_phosphor::regular::BOOK_OPEN)
                        .size(22.0)
                        .color(p.accent_2),
                );
                ui.vertical(|ui| {
                    ui.label(theme::medium("Подробное руководство", 11.5));
                    ui.label(
                        RichText::new(
                            "Ядра, протоколы, транспорты и TUN — отдельная страница с картинками.",
                        )
                        .size(10.5)
                        .color(p.muted),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if action_button(
                        ui,
                        p,
                        egui_phosphor::regular::ARROW_RIGHT,
                        "Открыть",
                        BtnKind::Outline,
                    )
                    .clicked()
                    {
                        view.page = Page::Info;
                        view.modal = None;
                    }
                });
            });
        });
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("Закрыть").size(11.5).color(Color32::WHITE))
                        .fill(p.accent)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                ui.close();
            }
        });
    });
}

fn import_is_subscription(text: &str) -> bool {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    !trimmed.is_empty()
        && !trimmed.contains(['\n', '\r'])
        && (lower.starts_with("http://") || lower.starts_with("https://"))
}

fn import_modal(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    let core = snapshot.config.settings.core;
    let openvpn = snapshot
        .core(core)
        .map(|info| info.features.openvpn)
        .unwrap_or(matches!(core, CoreKind::Protogrid));
    modal_title(
        ui,
        p,
        "Добавить",
        "Ссылка на сервер, подписка, Clash YAML или профиль .ovpn — формат определится сам.",
    );
    let placeholder = if openvpn {
        "vless://…  vmess://…  trojan://…  ss://…\nhysteria2://…  tuic://…  openvpn://…\nhttps://…/sub  ·  Clash YAML  ·  .ovpn\nМожно вставить несколько ссылок сразу"
    } else {
        "vless://…  vmess://…  trojan://…  ss://…\nhysteria2://…  tuic://…\nhttps://…/sub  ·  Clash YAML\nМожно вставить несколько ссылок сразу"
    };
    field_area(
        ui,
        p,
        "Ссылка",
        8,
        TextEdit::multiline(&mut view.import_text).hint_text(placeholder),
    );
    let subscription = import_is_subscription(&view.import_text);
    ui.add_space(6.0);
    ui.label(
        RichText::new(if subscription {
            "Похоже на подписку: серверы загрузятся по HTTPS и будут обновляться автоматически."
        } else if view.import_text.trim().is_empty() {
            "Вставьте ссылку, профиль .ovpn или URL подписки."
        } else {
            "Будет добавлен сервер, несколько ссылок, Clash YAML или профиль .ovpn."
        })
        .size(10.0)
        .color(if subscription { p.accent_2 } else { p.faint }),
    );
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if ui
            .add(
                egui::Button::new(
                    RichText::new(format!(
                        "{}  Вставить из буфера",
                        egui_phosphor::regular::CLIPBOARD
                    ))
                    .size(11.0)
                    .color(p.muted),
                )
                .fill(p.panel_2)
                .stroke(Stroke::new(1.0, p.line))
                .corner_radius(8),
            )
            .clicked()
        {
            match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
                Ok(text) => view.import_text = text,
                Err(_) => view.toast("Буфер обмена недоступен", ToastKind::Warn),
            }
        }
        if ui
            .add(
                egui::Button::new(
                    RichText::new(format!(
                        "{}  QR из изображения",
                        egui_phosphor::regular::QR_CODE
                    ))
                    .size(11.0)
                    .color(p.muted),
                )
                .fill(p.panel_2)
                .stroke(Stroke::new(1.0, p.line))
                .corner_radius(8),
            )
            .clicked()
        {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("Изображения", &["png", "jpg", "jpeg", "bmp", "webp"])
                .pick_file()
            {
                match crate::qr::decode_image(&path) {
                    Ok(text) => {
                        view.import_text = text;
                        view.toast("QR-код распознан", ToastKind::Success);
                    }
                    Err(error) => view.toast(error, ToastKind::Error),
                }
            }
        }
        if openvpn
            && ui
                .add(
                    egui::Button::new(
                        RichText::new(format!(
                            "{}  Открыть .ovpn",
                            egui_phosphor::regular::FOLDER_OPEN
                        ))
                        .size(11.0)
                        .color(p.muted),
                    )
                    .fill(p.panel_2)
                    .stroke(Stroke::new(1.0, p.line))
                    .corner_radius(8),
                )
                .clicked()
        {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("OpenVPN", &["ovpn", "conf"])
                .pick_file()
            {
                match std::fs::read_to_string(&path)
                    .map_err(|error| format!("не удалось прочитать профиль: {error}"))
                    .and_then(|text| protogrid_core::openvpn::import_profile(&text, path.parent()))
                {
                    Ok(server) => {
                        engine.save_server(server);
                        view.toast("Сервер OpenVPN добавлен", ToastKind::Success);
                        view.modal = None;
                    }
                    Err(error) => view.toast(error, ToastKind::Error),
                }
            }
        }
    });
    ui.add_space(6.0);
    ui.label(
        RichText::new(if openvpn {
            "VLESS · VMess · Trojan · SS · Hysteria2 · TUIC · OpenVPN · Clash YAML"
        } else {
            "VLESS · VMess · Trojan · SS · Hysteria2 · TUIC · Clash YAML"
        })
        .size(9.0)
        .color(p.faint),
    );
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        if ui
            .add(
                egui::Button::new(
                    RichText::new("Создать сервер вручную")
                        .size(10.5)
                        .color(p.accent_2),
                )
                .frame(false),
            )
            .clicked()
        {
            let server = Server::new(Protocol::Vless);
            view.server_alpn = server.alpn.join(", ");
            view.server_draft = Some(server);
            view.modal = Some(ModalState::Server);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(if subscription {
                            "Добавить подписку"
                        } else {
                            "Импортировать"
                        })
                        .size(11.5)
                        .color(Color32::WHITE),
                    )
                    .fill(p.accent)
                    .corner_radius(8)
                    .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                if subscription {
                    engine.add_subscription(String::new(), view.import_text.trim().to_string());
                    view.modal = None;
                    view.toast("Загружаем подписку…", ToastKind::Info);
                } else {
                    match engine.import_links(&view.import_text) {
                        Ok(added) => {
                            view.toast(format!("Добавлено серверов: {added}"), ToastKind::Success);
                            view.modal = None;
                        }
                        Err(error) => view.toast(error, ToastKind::Error),
                    }
                }
            }
            if ui
                .add(
                    egui::Button::new(RichText::new("Отмена").size(11.5))
                        .fill(Color32::TRANSPARENT)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                view.modal = None;
            }
        });
    });
}

fn subscription_modal(ui: &mut Ui, p: &Palette, view: &mut View, engine: &Engine) {
    let editing = view.subscription_edit.is_some();
    modal_title(
        ui,
        p,
        if editing {
            "Изменить подписку"
        } else {
            "Новая подписка"
        },
        "ProtoGrid скачает серверы и данные о трафике.",
    );
    field(
        ui,
        p,
        "Название",
        TextEdit::singleline(&mut view.subscription_name)
            .hint_text("Например, Premium")
            .desired_width(f32::INFINITY),
    );
    ui.add_space(8.0);
    field(
        ui,
        p,
        "Ссылка на подписку",
        TextEdit::singleline(&mut view.subscription_url)
            .password(true)
            .hint_text("https://example.com/sub?token=...")
            .desired_width(f32::INFINITY),
    );
    ui.add_space(4.0);
    ui.label(
        RichText::new(
            "Поддерживается только https:// — токен подписки не должен \
             передаваться открытым текстом.",
        )
        .size(9.5)
        .color(p.faint),
    );
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(if editing {
                            "Сохранить"
                        } else {
                            "Загрузить"
                        })
                        .size(11.5)
                        .color(Color32::WHITE),
                    )
                    .fill(p.accent)
                    .corner_radius(8)
                    .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                if view.subscription_url.trim().is_empty() {
                    view.toast("Укажите ссылку на подписку", ToastKind::Warn);
                } else if let Some(id) = view.subscription_edit.clone() {
                    engine.update_subscription(
                        id,
                        view.subscription_name.clone(),
                        view.subscription_url.clone(),
                    );
                    view.subscription_edit = None;
                    view.modal = None;
                } else {
                    engine.add_subscription(
                        view.subscription_name.clone(),
                        view.subscription_url.clone(),
                    );
                    view.modal = None;
                }
            }
            if ui
                .add(
                    egui::Button::new(RichText::new("Отмена").size(11.5))
                        .fill(Color32::TRANSPARENT)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                view.subscription_edit = None;
                view.modal = None;
            }
        });
    });
}

fn rule_modal(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    let Some(mut rule) = view.rule_draft.clone() else {
        view.modal = None;
        return;
    };
    let tun_supported = tun_supported(snapshot);
    let tun_on = tun_active(snapshot);
    let process_locked = rule.kind == RuleKind::ProcessName && !tun_on;
    modal_title(
        ui,
        p,
        if rule.id.is_empty() {
            "Новое правило"
        } else {
            "Изменить правило"
        },
        "Правило сработает только при совпадении условия.",
    );
    field(
        ui,
        p,
        "Название",
        TextEdit::singleline(&mut rule.name)
            .hint_text("Например: «Блокировка рекламы»")
            .desired_width(f32::INFINITY),
    );
    ui.add_space(8.0);
    ui.columns(2, |columns| {
        columns[0].label(RichText::new("Действие").size(10.5).color(p.muted));
        egui::ComboBox::from_id_salt("rule-action")
            .selected_text(rule_action_label(rule.action))
            .width(190.0)
            .show_ui(&mut columns[0], |ui| {
                ui.selectable_value(&mut rule.action, RuleAction::Proxy, "Через прокси");
                ui.selectable_value(&mut rule.action, RuleAction::Direct, "Напрямую");
                ui.selectable_value(&mut rule.action, RuleAction::Block, "Блокировать");
            });
        columns[1].label(RichText::new("Тип").size(10.5).color(p.muted));
        egui::ComboBox::from_id_salt("rule-kind")
            .selected_text(rule_kind_label(rule.kind))
            .width(190.0)
            .show_ui(&mut columns[1], |ui| {
                for (kind, label) in rule_kinds() {
                    ui.selectable_value(&mut rule.kind, kind, label);
                }
            });
    });
    ui.add_space(8.0);
    ui.add_enabled_ui(!process_locked, |ui| {
        field(
            ui,
            p,
            "Значение",
            TextEdit::singleline(&mut rule.value)
                .hint_text(rule_hint(rule.kind))
                .desired_width(f32::INFINITY),
        );
    });
    if process_locked {
        ui.add_space(5.0);
        let reason = if !tun_supported {
            "TUN недоступен для выбранного ядра"
        } else if !crate::engine::is_elevated() {
            "TUN недоступен без прав администратора"
        } else {
            "TUN выключен"
        };
        ui.label(
            RichText::new(format!(
                "{reason} — выбор процесса недоступен. Правило сохранится \
                 выключенным и не заработает, пока TUN не включён."
            ))
            .size(10.0)
            .color(p.amber),
        );
    }
    ui.add_space(6.0);
    ui.add_enabled_ui(!process_locked, |ui| {
        ui.checkbox(&mut rule.enabled, "Правило включено");
    });
    if process_locked {
        rule.enabled = false;
    }
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("Сохранить").size(11.5).color(Color32::WHITE))
                        .fill(p.accent)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                engine.save_rule(rule.clone());
                view.modal = None;
            }
            if ui
                .add(
                    egui::Button::new(RichText::new("Отмена").size(11.5))
                        .fill(Color32::TRANSPARENT)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                view.modal = None;
            }
        });
    });
    view.rule_draft = Some(rule);
}

fn profile_name_modal(ui: &mut Ui, p: &Palette, view: &mut View, engine: &Engine) {
    let Some((id, mut name)) = view.profile_draft.clone() else {
        view.modal = None;
        return;
    };
    modal_title(
        ui,
        p,
        "Название профиля",
        "Так профиль будет виден в списке маршрутизации.",
    );
    let field_id = Id::new("profile-name-field");
    ui.memory_mut(|memory| memory.request_focus(field_id));
    field(
        ui,
        p,
        "Название",
        TextEdit::singleline(&mut name)
            .id(field_id)
            .desired_width(f32::INFINITY),
    );
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("Сохранить").size(11.5).color(Color32::WHITE))
                        .fill(p.accent)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                engine.rename_custom_profile(&id, &name);
                view.modal = None;
            }
            if ui
                .add(
                    egui::Button::new(RichText::new("Отмена").size(11.5))
                        .fill(Color32::TRANSPARENT)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                view.modal = None;
            }
        });
    });
    view.profile_draft = Some((id, name));
}

fn profile_choice(
    ui: &mut Ui,
    p: &Palette,
    icon: &str,
    title: &str,
    text: &str,
    color: Color32,
    icon_bg: Color32,
    choice: &mut Option<bool>,
    value: bool,
) {
    let response = Frame::new()
        .fill(p.panel_2)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                icon_box(ui, p, icon, color, icon_bg, 22.0);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(theme::semibold(title, 12.5));
                    ui.label(RichText::new(text).size(10.5).color(p.muted));
                });
            });
        })
        .response
        .interact(Sense::click());
    if response.hovered() {
        ui.painter().rect_stroke(
            response.rect,
            CornerRadius::same(10),
            Stroke::new(1.0, p.accent_line),
            egui::StrokeKind::Inside,
        );
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.clicked() {
        *choice = Some(value);
    }
}

fn new_profile_modal(
    ui: &mut Ui,
    p: &Palette,
    view: &mut View,
    snapshot: &Snapshot,
    engine: &Engine,
) {
    let source = snapshot
        .config
        .active_custom_profile()
        .map(|profile| profile.name.clone())
        .unwrap_or_else(|| active_preset(snapshot).label().to_string());
    let count = rules_count_label(snapshot.config.rules.len());
    modal_title(
        ui,
        p,
        "Новый профиль",
        &format!("Источник: «{source}» — {count}. С чего начать?"),
    );
    let mut choice = None;
    profile_choice(
        ui,
        p,
        egui_phosphor::regular::COPY_SIMPLE,
        "Скопировать текущие правила",
        "Тот же набор правил и то же действие «если не совпало». Новый профиль можно менять, не трогая исходный.",
        p.accent,
        p.accent_soft,
        &mut choice,
        true,
    );
    ui.add_space(8.0);
    profile_choice(
        ui,
        p,
        egui_phosphor::regular::PLUS,
        "Начать с пустого",
        "Ноль правил. Действие «если не совпало» останется текущим; правила добавите вручную.",
        p.cyan,
        p.cyan_soft,
        &mut choice,
        false,
    );
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("Отмена").size(11.5))
                        .fill(Color32::TRANSPARENT)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                view.modal = None;
            }
        });
    });
    if let Some(copy_rules) = choice {
        engine.create_custom_profile(copy_rules);
        view.modal = None;
    }
}

fn server_modal(ui: &mut Ui, p: &Palette, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    let Some(mut server) = view.server_draft.clone() else {
        view.modal = None;
        return;
    };
    let is_new = snapshot.server(&server.id).is_none();
    let core = snapshot.config.settings.core;
    let features = snapshot
        .core(core)
        .map(|info| info.features)
        .unwrap_or_default();
    modal_title(
        ui,
        p,
        if is_new {
            "Новый сервер"
        } else {
            "Изменить сервер"
        },
        "Параметры можно ввести вручную или импортировать ссылку.",
    );
    ui.horizontal_wrapped(|ui| {
        for protocol in [
            Protocol::Vless,
            Protocol::Vmess,
            Protocol::Trojan,
            Protocol::Shadowsocks,
            Protocol::Hysteria2,
            Protocol::Tuic,
            Protocol::Masque,
            Protocol::OpenVpn,
        ] {
            let supported = protocol.supports(core)
                && match protocol {
                    Protocol::Masque => features.masque,
                    Protocol::OpenVpn => features.openvpn,
                    _ => true,
                };
            let reason = if !protocol.supports(core) {
                "Протокол не поддерживается выбранным ядром"
            } else if protocol == Protocol::Masque && !features.masque {
                "MASQUE доступен только в ядре ProtoGrid"
            } else if protocol == Protocol::OpenVpn && !features.openvpn {
                "OpenVPN доступен в sing-box 1.14+ с with_openvpn (ProtoGrid-core)"
            } else {
                "Протокол не поддерживается выбранным ядром"
            };
            let response = ui.add_enabled_ui(supported, |ui| {
                protocol_tab(ui, p, protocol, server.protocol == protocol)
            });
            if !supported {
                response.response.on_disabled_hover_text(reason);
            }
            if response.inner {
                server.protocol = protocol;
                server.port = protocol.default_port();
                if matches!(
                    protocol,
                    Protocol::Hysteria2 | Protocol::Tuic | Protocol::Masque | Protocol::OpenVpn
                ) {
                    server.security = Security::Tls;
                }
                if protocol == Protocol::Shadowsocks {
                    server.security = Security::None;
                }
            }
        }
    });
    if !server_compatible(
        &server,
        snapshot.config.settings.core,
        snapshot.capabilities(snapshot.config.settings.core),
    ) {
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "{}  Несовместимо с ядром {}",
                egui_phosphor::regular::WARNING,
                snapshot.config.settings.core.name()
            ))
            .size(10.0)
            .color(p.amber),
        );
    }
    ui.add_space(8.0);
    ui.columns(2, |columns| {
        field(
            &mut columns[0],
            p,
            "Название",
            TextEdit::singleline(&mut server.name).desired_width(f32::INFINITY),
        );
        field(
            &mut columns[1],
            p,
            "Адрес",
            TextEdit::singleline(&mut server.address).desired_width(f32::INFINITY),
        );
    });
    ui.add_space(6.0);
    ui.columns(2, |columns| {
        columns[0].label(RichText::new("Порт").size(10.5).color(p.muted));
        drag_input(
            &mut columns[0],
            p,
            egui::DragValue::new(&mut server.port).range(1..=65535),
        );
        match server.protocol {
            Protocol::Vless | Protocol::Vmess => {
                field(
                    &mut columns[1],
                    p,
                    "UUID",
                    TextEdit::singleline(&mut server.uuid)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
            }
            Protocol::Trojan | Protocol::Hysteria2 => {
                field(
                    &mut columns[1],
                    p,
                    "Пароль",
                    TextEdit::singleline(&mut server.password)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
            }
            Protocol::Shadowsocks => {
                field(
                    &mut columns[1],
                    p,
                    "Пароль",
                    TextEdit::singleline(&mut server.password)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
            }
            Protocol::Tuic => {
                field(
                    &mut columns[1],
                    p,
                    "UUID",
                    TextEdit::singleline(&mut server.uuid)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
            }
            Protocol::Masque => {}
            Protocol::OpenVpn => {}
        }
    });
    if server.protocol == Protocol::Tuic {
        field(
            ui,
            p,
            "Пароль",
            TextEdit::singleline(&mut server.password)
                .password(true)
                .desired_width(f32::INFINITY),
        );
    }
    if server.protocol == Protocol::Shadowsocks {
        field(
            ui,
            p,
            "Метод",
            TextEdit::singleline(&mut server.method).desired_width(f32::INFINITY),
        );
    }
    if server.protocol == Protocol::Vless {
        field(
            ui,
            p,
            "Flow",
            TextEdit::singleline(&mut server.flow)
                .hint_text("xtls-rprx-vision")
                .desired_width(f32::INFINITY),
        );
        let response = ui.add_enabled_ui(features.vless_encryption, |ui| {
            field(
                ui,
                p,
                "VLESS Encryption (Xray 26, необязательно)",
                TextEdit::singleline(&mut server.encryption)
                    .hint_text("mlkem768x25519plus...")
                    .desired_width(f32::INFINITY),
            );
        });
        if !features.vless_encryption {
            response
                .response
                .on_disabled_hover_text("VLESS Encryption поддерживают только Xray 26 и ProtoGrid");
        }
    }
    if server.protocol == Protocol::Vmess {
        ui.columns(2, |columns| {
            let security = if server.vmess_security.is_empty() {
                "auto".to_string()
            } else {
                server.vmess_security.clone()
            };
            combo_field(
                &mut columns[0],
                p,
                "VMess security",
                "vmess-security",
                &security,
                |ui| {
                    for value in ["auto", "aes-128-gcm", "chacha20-poly1305", "none", "zero"] {
                        ui.selectable_value(&mut server.vmess_security, value.to_string(), value);
                    }
                },
            );
            columns[1].label(RichText::new("Alter ID").size(10.5).color(p.muted));
            drag_input(
                &mut columns[1],
                p,
                egui::DragValue::new(&mut server.vmess_alter_id).range(0..=65535),
            );
        });
    }
    if server.protocol == Protocol::Masque {
        ui.columns(2, |columns| {
            field(
                &mut columns[0],
                p,
                "User",
                TextEdit::singleline(&mut server.masque_user).desired_width(f32::INFINITY),
            );
            field(
                &mut columns[1],
                p,
                "Password",
                TextEdit::singleline(&mut server.masque_pass)
                    .password(true)
                    .desired_width(f32::INFINITY),
            );
        });
        field(
            ui,
            p,
            "MASQUE host",
            TextEdit::singleline(&mut server.host).desired_width(f32::INFINITY),
        );
        field(
            ui,
            p,
            "MASQUE path",
            TextEdit::singleline(&mut server.path)
                .hint_text("/.well-known/masque/ip/*/*/")
                .desired_width(f32::INFINITY),
        );
        field(
            ui,
            p,
            "Pinned cert SHA256 (hex)",
            TextEdit::singleline(&mut server.pinned_peer_cert_sha256).desired_width(f32::INFINITY),
        );
        field(
            ui,
            p,
            "Remote DNS (через запятую)",
            TextEdit::singleline(&mut server.masque_remote_dns).desired_width(f32::INFINITY),
        );
    }
    if server.protocol == Protocol::OpenVpn {
        ui.add_space(8.0);
        ui.separator();
        ui.label(
            RichText::new("OPENVPN")
                .size(9.0)
                .color(p.faint)
                .family(FontFamily::Name("Medium".into())),
        );
        ui.add_space(4.0);
        if ui
            .add(
                egui::Button::new(
                    RichText::new(format!(
                        "{}  Загрузить .ovpn",
                        egui_phosphor::regular::FOLDER_OPEN
                    ))
                    .size(11.0)
                    .color(p.muted),
                )
                .fill(p.panel_2)
                .stroke(Stroke::new(1.0, p.line))
                .corner_radius(8),
            )
            .clicked()
        {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("OpenVPN", &["ovpn", "conf"])
                .pick_file()
            {
                match std::fs::read_to_string(&path)
                    .map_err(|error| format!("не удалось прочитать профиль: {error}"))
                    .and_then(|text| protogrid_core::openvpn::import_profile(&text, path.parent()))
                {
                    Ok(imported) => {
                        server.openvpn_profile = imported.openvpn_profile;
                        server.address = imported.address;
                        server.port = imported.port;
                        server.security = imported.security;
                        if !imported.openvpn_username.is_empty() {
                            server.openvpn_username = imported.openvpn_username;
                        }
                        if !imported.openvpn_password.is_empty() {
                            server.openvpn_password = imported.openvpn_password;
                        }
                        if server.name.trim().is_empty() {
                            server.name = imported.name;
                        }
                    }
                    Err(error) => view.toast(error, ToastKind::Error),
                }
            }
        }
        field_area(
            ui,
            p,
            "Профиль OpenVPN (.ovpn)",
            8,
            TextEdit::multiline(&mut server.openvpn_profile)
                .hint_text("client\ndev tun\nproto udp\nremote vpn.example.com 1194\n<ca>...</ca>"),
        );
        ui.label(
            RichText::new(
                "Вставьте содержимое .ovpn; inline-сертификаты (<ca>, <cert>, <key>, <tls-auth>) поддерживаются.",
            )
            .size(9.5)
            .color(p.faint),
        );
        ui.add_space(4.0);
        ui.columns(2, |columns| {
            field(
                &mut columns[0],
                p,
                "Логин (auth-user-pass)",
                TextEdit::singleline(&mut server.openvpn_username).desired_width(f32::INFINITY),
            );
            field(
                &mut columns[1],
                p,
                "Пароль (auth-user-pass)",
                TextEdit::singleline(&mut server.openvpn_password)
                    .password(true)
                    .desired_width(f32::INFINITY),
            );
        });
        ui.label(
            RichText::new(
                "Профиль хранится в config.json. Obfuscation/XOR, plugin и TAP не поддерживаются.",
            )
            .size(9.5)
            .color(p.faint),
        );
    }
    if !matches!(server.protocol, Protocol::Shadowsocks | Protocol::OpenVpn) {
        ui.add_space(8.0);
        ui.separator();
        ui.label(
            RichText::new("TLS И МАСКИРОВКА")
                .size(9.0)
                .color(p.faint)
                .family(FontFamily::Name("Medium".into())),
        );
        ui.columns(2, |columns| {
            if matches!(
                server.protocol,
                Protocol::Hysteria2 | Protocol::Tuic | Protocol::Masque
            ) {
                columns[0].label(RichText::new("Защита").size(10.5).color(p.muted));
                columns[0].label("TLS включён");
            } else {
                combo_field(
                    &mut columns[0],
                    p,
                    "Защита",
                    "server-security",
                    security_label(server.security),
                    |ui| {
                        ui.selectable_value(&mut server.security, Security::None, "Без TLS");
                        ui.selectable_value(&mut server.security, Security::Tls, "TLS");
                        if matches!(server.protocol, Protocol::Vless | Protocol::Vmess) {
                            ui.selectable_value(&mut server.security, Security::Reality, "Reality");
                        }
                    },
                );
            }
            field(
                &mut columns[1],
                p,
                "SNI",
                TextEdit::singleline(&mut server.sni).desired_width(f32::INFINITY),
            );
        });
        ui.columns(2, |columns| {
            field(
                &mut columns[0],
                p,
                "ALPN",
                TextEdit::singleline(&mut view.server_alpn).desired_width(f32::INFINITY),
            );
            field(
                &mut columns[1],
                p,
                "Отпечаток",
                TextEdit::singleline(&mut server.fingerprint)
                    .hint_text("chrome")
                    .desired_width(f32::INFINITY),
            );
        });
        ui.checkbox(
            &mut server.allow_insecure,
            "Разрешить недействительный сертификат",
        );
        if server.allow_insecure {
            ui.label(
                RichText::new(
                    "Проверка TLS-сертификата отключена: соединение можно перехватить. \
                     Оставьте выключенным, если сервер не использует самоподписанный сертификат.",
                )
                .size(9.5)
                .color(p.amber),
            );
        }
        if server.security == Security::Reality {
            ui.columns(3, |columns| {
                field(
                    &mut columns[0],
                    p,
                    "Public Key",
                    TextEdit::singleline(&mut server.reality_public_key)
                        .desired_width(f32::INFINITY),
                );
                field(
                    &mut columns[1],
                    p,
                    "Short ID",
                    TextEdit::singleline(&mut server.reality_short_id).desired_width(f32::INFINITY),
                );
                field(
                    &mut columns[2],
                    p,
                    "SpiderX",
                    TextEdit::singleline(&mut server.reality_spider_x).desired_width(f32::INFINITY),
                );
            });
            let response = ui.add_enabled_ui(features.mldsa65, |ui| {
                field(
                    ui,
                    p,
                    "ML-DSA-65 Verify (Xray 26, необязательно)",
                    TextEdit::singleline(&mut server.reality_mldsa65_verify)
                        .hint_text("mldsa65Verify")
                        .desired_width(f32::INFINITY),
                );
            });
            if !features.mldsa65 {
                response
                    .response
                    .on_disabled_hover_text("ML-DSA-65 поддерживают только Xray 26 и ProtoGrid");
            }
        }
    }
    if matches!(
        server.protocol,
        Protocol::Vless | Protocol::Vmess | Protocol::Trojan
    ) {
        ui.add_space(6.0);
        ui.columns(2, |columns| {
            combo_field(
                &mut columns[0],
                p,
                "Транспорт",
                "server-transport",
                transport_label(server.transport),
                |ui| {
                    for (transport, label) in [
                        (Transport::Tcp, "TCP"),
                        (Transport::Ws, "WebSocket"),
                        (Transport::Grpc, "gRPC"),
                        (Transport::Http, "HTTP/2"),
                        (Transport::HttpUpgrade, "HTTP Upgrade"),
                        (Transport::Xhttp, "XHTTP"),
                        (Transport::Kcp, "mKCP"),
                        (Transport::XDrive, "XDRIVE"),
                    ] {
                        let supported = match transport {
                            Transport::Tcp => true,
                            _ if core == CoreKind::ProtogridLite => false,
                            Transport::Http => core != CoreKind::Xray,
                            Transport::Xhttp => features.xhttp,
                            Transport::Kcp => features.kcp,
                            Transport::XDrive => features.xdrive,
                            _ => true,
                        };
                        let reason =
                            if core == CoreKind::ProtogridLite && transport != Transport::Tcp {
                                "ProtoGrid-core Lite поддерживает только TCP"
                            } else {
                                match transport {
                                    Transport::Http => "RAW/HTTP-транспорт недоступен в Xray",
                                    Transport::Xhttp => "XHTTP есть только в ядре ProtoGrid",
                                    Transport::Kcp => "mKCP есть только в ядре ProtoGrid",
                                    Transport::XDrive => "XDRIVE есть только в ядре ProtoGrid",
                                    _ => "",
                                }
                            };
                        let response = ui.add_enabled_ui(supported, |ui| {
                            ui.selectable_value(&mut server.transport, transport, label)
                        });
                        if !supported {
                            response.response.on_disabled_hover_text(reason);
                        }
                    }
                },
            );
            if server.transport == Transport::Grpc {
                field(
                    &mut columns[1],
                    p,
                    "Service Name",
                    TextEdit::singleline(&mut server.service_name).desired_width(f32::INFINITY),
                );
            } else if server.transport == Transport::Kcp {
                columns[1].label(RichText::new("MTU").size(10.5).color(p.muted));
                drag_input(
                    &mut columns[1],
                    p,
                    egui::DragValue::new(&mut server.kcp_mtu).range(21..=1500),
                );
                columns[1].label(RichText::new("TTI").size(10.5).color(p.muted));
                drag_input(
                    &mut columns[1],
                    p,
                    egui::DragValue::new(&mut server.kcp_tti).range(10..=1000),
                );
            } else {
                field(
                    &mut columns[1],
                    p,
                    "Path",
                    TextEdit::singleline(&mut server.path).desired_width(f32::INFINITY),
                );
            }
        });
        if matches!(
            server.transport,
            Transport::Ws | Transport::Http | Transport::HttpUpgrade | Transport::Xhttp
        ) {
            field(
                ui,
                p,
                "Host",
                TextEdit::singleline(&mut server.host).desired_width(f32::INFINITY),
            );
        }
        if server.transport == Transport::Xhttp {
            ui.horizontal(|ui| {
                ui.label(RichText::new("XHTTP mode").size(10.5).color(p.muted));
                egui::ComboBox::from_id_salt("server-xhttp-mode")
                    .selected_text(xhttp_mode_label(server.effective_xhttp_mode()))
                    .width(190.0)
                    .show_ui(ui, |ui| {
                        for mode in ["auto", "packet-up", "stream-up", "stream-one"] {
                            ui.selectable_value(
                                &mut server.xhttp_mode,
                                mode.to_string(),
                                xhttp_mode_label(mode),
                            );
                        }
                    });
            });
            ui.label(
                RichText::new(
                    "packet-up — для CDN; stream-one — для прямого TLS/Reality; auto выбирает stream-one.",
                )
                .size(10.0)
                .color(p.muted),
            );
        }
        if server.transport == Transport::Kcp {
            ui.columns(2, |columns| {
                columns[0].label(RichText::new("Uplink, Мбит/с").size(10.5).color(p.muted));
                drag_input(
                    &mut columns[0],
                    p,
                    egui::DragValue::new(&mut server.kcp_uplink).range(1..=1000),
                );
                columns[1].label(RichText::new("Downlink, Мбит/с").size(10.5).color(p.muted));
                drag_input(
                    &mut columns[1],
                    p,
                    egui::DragValue::new(&mut server.kcp_downlink).range(1..=1000),
                );
            });
            ui.checkbox(&mut server.kcp_congestion, "Congestion control");
            field(
                ui,
                p,
                "Seed",
                TextEdit::singleline(&mut server.kcp_seed).desired_width(f32::INFINITY),
            );
        }
        if server.transport == Transport::XDrive {
            ui.columns(2, |columns| {
                field(
                    &mut columns[0],
                    p,
                    "Service",
                    TextEdit::singleline(&mut server.xdrive_service)
                        .hint_text("local / google-drive / s3")
                        .desired_width(f32::INFINITY),
                );
                field(
                    &mut columns[1],
                    p,
                    "Remote folder",
                    TextEdit::singleline(&mut server.xdrive_remote_folder)
                        .desired_width(f32::INFINITY),
                );
            });
            field(
                ui,
                p,
                "Secrets (через запятую)",
                TextEdit::singleline(&mut server.xdrive_secrets)
                    .password(true)
                    .desired_width(f32::INFINITY),
            );
            if server.xdrive_service == "s3" {
                ui.columns(2, |columns| {
                    field(
                        &mut columns[0],
                        p,
                        "S3 endpoint",
                        TextEdit::singleline(&mut server.xdrive_s3_endpoint)
                            .hint_text("http://127.0.0.1:9000")
                            .desired_width(f32::INFINITY),
                    );
                    field(
                        &mut columns[1],
                        p,
                        "S3 region",
                        TextEdit::singleline(&mut server.xdrive_s3_region)
                            .hint_text("us-east-1")
                            .desired_width(f32::INFINITY),
                    );
                });
                field(
                    ui,
                    p,
                    "S3 bucket",
                    TextEdit::singleline(&mut server.xdrive_s3_bucket).desired_width(f32::INFINITY),
                );
                ui.checkbox(&mut server.xdrive_s3_path_style, "S3 path-style");
            }
        }
    }
    ui.collapsing("Дополнительно", |ui| {
        ui.columns(2, |columns| {
            field(
                &mut columns[0],
                p,
                "Bind interface",
                TextEdit::singleline(&mut server.bind_interface)
                    .hint_text("eth0")
                    .desired_width(f32::INFINITY),
            );
            columns[1].label(RichText::new("Routing mark").size(10.5).color(p.muted));
            drag_input(
                &mut columns[1],
                p,
                egui::DragValue::new(&mut server.routing_mark).range(0..=u32::MAX),
            );
        });
        ui.checkbox(&mut server.tcp_fast_open, "TCP Fast Open");
        ui.checkbox(
            &mut server.fragment_enabled,
            "Fragment (Xray finalmask / sing-box TLS fragment)",
        );
        if server.fragment_enabled {
            ui.columns(2, |columns| {
                field(
                    &mut columns[0],
                    p,
                    "Packets",
                    TextEdit::singleline(&mut server.fragment_packets)
                        .hint_text("tlshello")
                        .desired_width(f32::INFINITY),
                );
                field(
                    &mut columns[1],
                    p,
                    "Length",
                    TextEdit::singleline(&mut server.fragment_length)
                        .hint_text("100-200")
                        .desired_width(f32::INFINITY),
                );
                field(
                    &mut columns[0],
                    p,
                    "Delay",
                    TextEdit::singleline(&mut server.fragment_delay)
                        .hint_text("10-20")
                        .desired_width(f32::INFINITY),
                );
                field(
                    &mut columns[1],
                    p,
                    "Max split",
                    TextEdit::singleline(&mut server.fragment_max_split)
                        .hint_text("3-6")
                        .desired_width(f32::INFINITY),
                );
            });
        }
        let noise = ui.add_enabled_ui(features.noise, |ui| {
            ui.checkbox(&mut server.noise_enabled, "UDP noise (finalmask)");
            if server.noise_enabled {
                ui.columns(2, |columns| {
                    field(
                        &mut columns[0],
                        p,
                        "Noise type",
                        TextEdit::singleline(&mut server.noise_type)
                            .hint_text("str / hex / base64")
                            .desired_width(f32::INFINITY),
                    );
                    field(
                        &mut columns[1],
                        p,
                        "Rand",
                        TextEdit::singleline(&mut server.noise_rand)
                            .hint_text("1-3")
                            .desired_width(f32::INFINITY),
                    );
                });
                field(
                    ui,
                    p,
                    "Noise packet",
                    TextEdit::singleline(&mut server.noise_packet).desired_width(f32::INFINITY),
                );
            }
            field_area(
                ui,
                p,
                "Finalmask TCP (JSON-массив масок, например filter/header-custom)",
                2,
                TextEdit::multiline(&mut server.finalmask_tcp).hint_text(
                    r#"[{"type":"filter","settings":{"blockedSourceIPs":["192.0.2.0/24"]}}]"#,
                ),
            );
            field_area(
                ui,
                p,
                "Finalmask UDP (JSON-массив масок)",
                2,
                TextEdit::multiline(&mut server.finalmask_udp),
            );
        });
        if !features.noise {
            noise
                .response
                .on_disabled_hover_text("UDP noise и finalmask есть только в Xray и ProtoGrid");
            ui.label(
                RichText::new("UDP noise и finalmask доступны только в Xray-core")
                    .size(10.0)
                    .color(p.faint),
            );
        }
        if server.protocol == Protocol::Shadowsocks {
            field(
                ui,
                p,
                "Плагин",
                TextEdit::singleline(&mut server.ss_plugin).desired_width(f32::INFINITY),
            );
            field(
                ui,
                p,
                "Параметры плагина",
                TextEdit::singleline(&mut server.ss_plugin_opts).desired_width(f32::INFINITY),
            );
        }
        if server.protocol == Protocol::Hysteria2 {
            ui.columns(2, |columns| {
                field(
                    &mut columns[0],
                    p,
                    "Obfs",
                    TextEdit::singleline(&mut server.obfs)
                        .hint_text("salamander")
                        .desired_width(f32::INFINITY),
                );
                field(
                    &mut columns[1],
                    p,
                    "Пароль obfs",
                    TextEdit::singleline(&mut server.obfs_password)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
            });
        }
        if server.protocol == Protocol::Tuic {
            ui.columns(2, |columns| {
                field(
                    &mut columns[0],
                    p,
                    "Congestion Control",
                    TextEdit::singleline(&mut server.congestion_control)
                        .desired_width(f32::INFINITY),
                );
                field(
                    &mut columns[1],
                    p,
                    "UDP Relay Mode",
                    TextEdit::singleline(&mut server.udp_relay_mode).desired_width(f32::INFINITY),
                );
            });
        }
    });
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("Сохранить").size(11.5).color(Color32::WHITE))
                        .fill(p.accent)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                let mut blocked = false;
                if server.protocol == Protocol::OpenVpn {
                    if server.openvpn_profile.trim().is_empty() {
                        view.toast("Вставьте или загрузите профиль .ovpn", ToastKind::Warn);
                        blocked = true;
                    } else {
                        match protogrid_core::openvpn::import_profile(&server.openvpn_profile, None)
                        {
                            Ok(imported) => {
                                if server.address.trim().is_empty() {
                                    server.address = imported.address;
                                }
                                if server.port == 0 {
                                    server.port = imported.port;
                                }
                                if server.name.trim().is_empty() {
                                    server.name = imported.name;
                                }
                                server.security = imported.security;
                            }
                            Err(error) => {
                                view.toast(error, ToastKind::Error);
                                blocked = true;
                            }
                        }
                    }
                }
                if blocked {
                    // Keep the modal open so the profile can be fixed.
                } else if server.address.trim().is_empty() {
                    view.toast("Укажите адрес сервера", ToastKind::Warn);
                } else if server.port == 0 {
                    view.toast("Укажите порт", ToastKind::Warn);
                } else {
                    if server.name.trim().is_empty() {
                        server.name = server_target(&server);
                    }
                    server.alpn = view
                        .server_alpn
                        .split(',')
                        .map(|item| item.trim().to_string())
                        .filter(|item| !item.is_empty())
                        .collect();
                    engine.save_server(server.clone());
                    view.modal = None;
                }
            }
            if ui
                .add(
                    egui::Button::new(RichText::new("Отмена").size(11.5))
                        .fill(Color32::TRANSPARENT)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                view.modal = None;
            }
        });
    });
    view.server_draft = Some(server);
}

fn confirm_modal(ui: &mut Ui, p: &Palette, view: &mut View, engine: &Engine) {
    let Some(confirm) = view.confirm.clone() else {
        view.modal = None;
        return;
    };
    modal_title(ui, p, &confirm.title, "");
    ui.label(RichText::new(&confirm.message).size(11.5).color(p.muted));
    ui.add_space(16.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let button = if confirm.danger {
                egui::Button::new(
                    RichText::new(&confirm.label)
                        .size(11.5)
                        .color(Color32::WHITE),
                )
                .fill(p.red)
                .corner_radius(8)
                .min_size(Vec2::new(0.0, 32.0))
            } else {
                egui::Button::new(
                    RichText::new(&confirm.label)
                        .size(11.5)
                        .color(Color32::WHITE),
                )
                .fill(p.accent)
                .corner_radius(8)
                .min_size(Vec2::new(0.0, 32.0))
            };
            if ui.add(button).clicked() {
                match &confirm.action {
                    ConfirmAction::DeleteServer(id) => engine.delete_server(id.as_str()),
                    ConfirmAction::DeleteSubscription(id) => {
                        engine.delete_subscription(id.as_str())
                    }
                    ConfirmAction::DeleteRule(id) => engine.delete_rule(id.as_str()),
                    ConfirmAction::DeleteRoutingProfile(id) => {
                        engine.delete_custom_profile(id.as_str())
                    }
                }
                view.modal = None;
                view.confirm = None;
            }
            if ui
                .add(
                    egui::Button::new(RichText::new("Отмена").size(11.5))
                        .fill(Color32::TRANSPARENT)
                        .corner_radius(8)
                        .min_size(Vec2::new(0.0, 32.0)),
                )
                .clicked()
            {
                view.modal = None;
                view.confirm = None;
            }
        });
    });
}

fn drag_input(ui: &mut Ui, p: &Palette, widget: egui::DragValue<'_>) {
    let width = ui.available_width();
    styled_control(ui, p, width, widget);
}

fn combo_field(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    id: &str,
    selected: &str,
    add_items: impl FnOnce(&mut Ui),
) {
    ui.label(RichText::new(label).size(10.5).color(p.muted));
    let width = ui.available_width();
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = INPUT_H;
        egui::ComboBox::from_id_salt(id)
            .selected_text(selected)
            .width(width)
            .show_ui(ui, add_items);
    });
}

fn field(ui: &mut Ui, p: &Palette, label: &str, widget: TextEdit<'_>) {
    ui.label(RichText::new(label).size(10.5).color(p.muted));
    let width = ui.available_width();
    styled_control(
        ui,
        p,
        width,
        widget
            .frame(Frame::NONE)
            .margin(Margin::ZERO)
            .vertical_align(Align::Center),
    );
}

/// Multi-line text area using the same frame, padding and border as `field`.
fn field_area(ui: &mut Ui, p: &Palette, label: &str, rows: usize, widget: TextEdit<'_>) {
    ui.label(RichText::new(label).size(10.5).color(p.muted));
    let width = ui.available_width();
    let height = INPUT_H + 20.0 * rows.saturating_sub(1) as f32;
    styled_control_sized(
        ui,
        p,
        width,
        height,
        widget.frame(Frame::NONE).margin(Margin::ZERO),
    );
}

/* -------------------------------------------------------------------------- */
/* Toasts                                                                     */
/* -------------------------------------------------------------------------- */

pub fn toasts(ctx: &egui::Context, p: &Palette, view: &mut View) {
    view.toasts
        .retain(|toast| toast.created.elapsed() < Duration::from_secs(6));
    if view.toasts.is_empty() {
        return;
    }
    egui::Area::new(Id::new("toasts"))
        .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-22.0, -22.0))
        .order(egui::Order::Tooltip)
        // Toasts only report status: they must never swallow clicks. The area
        // can be larger than the visible card, so without this it blocks the
        // update controls (and anything else) underneath it.
        .interactable(false)
        .show(ctx, |ui| {
            ui.with_layout(Layout::bottom_up(Align::RIGHT), |ui| {
                for toast in view.toasts.iter().rev() {
                    let color = semantics_color(p, toast.kind);
                    Frame::new()
                        .fill(p.panel)
                        .stroke(Stroke::new(1.0, p.line_strong))
                        .corner_radius(10)
                        .inner_margin(Margin::symmetric(14, 11))
                        .show(ui, |ui| {
                            ui.set_max_width(340.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 9.0;
                                let (strip, _) =
                                    ui.allocate_exact_size(Vec2::new(3.0, 18.0), Sense::hover());
                                ui.painter()
                                    .rect_filled(strip, CornerRadius::same(2), color);
                                ui.label(
                                    RichText::new(match toast.kind {
                                        ToastKind::Success => egui_phosphor::regular::CHECK_CIRCLE,
                                        ToastKind::Error => egui_phosphor::regular::X_CIRCLE,
                                        ToastKind::Warn => egui_phosphor::regular::WARNING,
                                        ToastKind::Info => egui_phosphor::regular::INFO,
                                    })
                                    .size(15.0)
                                    .color(color),
                                );
                                ui.label(RichText::new(&toast.text).size(12.0).color(p.text));
                            });
                        });
                    ui.add_space(8.0);
                }
            });
        });
    ctx.request_repaint_after(Duration::from_millis(300));
}

/* -------------------------------------------------------------------------- */
/* Root                                                                       */
/* -------------------------------------------------------------------------- */

pub fn show(ui: &mut Ui, view: &mut View, snapshot: &Snapshot, engine: &Engine) {
    let p = Palette::from_ctx(ui.ctx());
    if view.page != Page::Logs {
        engine.release_logs();
    }

    let width = ui.ctx().input(|input| input.viewport_rect().width());
    let collapsed = width < 1040.0;

    if ui
        .ctx()
        .input(|input| input.modifiers.command && input.key_pressed(egui::Key::K))
    {
        ui.memory_mut(|memory| memory.request_focus(Id::new("side-search")));
    }
    if ui.ctx().input(|input| input.modifiers.command) {
        for (index, page) in Page::ALL.iter().enumerate() {
            let key = match index {
                0 => egui::Key::Num1,
                1 => egui::Key::Num2,
                2 => egui::Key::Num3,
                3 => egui::Key::Num4,
                4 => egui::Key::Num5,
                5 => egui::Key::Num6,
                6 => egui::Key::Num7,
                _ => egui::Key::Num8,
            };
            if ui.ctx().input(|input| input.key_pressed(key)) {
                view.page = *page;
            }
        }
    }

    let sidebar_margin = if collapsed { 8 } else { 12 };
    egui::Panel::left("sidebar")
        .exact_size(if collapsed { 72.0 } else { 236.0 })
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::new().fill(p.sidebar).inner_margin(Margin {
            left: sidebar_margin,
            right: sidebar_margin,
            top: 16,
            bottom: 12,
        }))
        .show(ui, |ui| {
            let screen = ui.ctx().input(|input| input.viewport_rect());
            let content = ui.max_rect();
            sidebar(ui, &p, view, snapshot, collapsed);
            let x = content.right() + sidebar_margin as f32 - 1.0;
            ui.painter().rect_filled(
                Rect::from_min_size(egui::pos2(x, screen.top()), Vec2::new(1.0, screen.height())),
                0,
                p.line,
            );
        });

    egui::Panel::top("topbar")
        .exact_size(64.0)
        .resizable(false)
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(p.bg)
                .inner_margin(Margin::symmetric(24, 0)),
        )
        .show(ui, |ui| {
            let content = ui.max_rect();
            topbar(ui, &p, view, snapshot, engine);
            let y = content.bottom() - 1.0;
            ui.painter().rect_filled(
                Rect::from_min_size(
                    egui::pos2(content.left() - 24.0, y),
                    Vec2::new(content.width() + 48.0, 1.0),
                ),
                0,
                p.line,
            );
        });

    egui::CentralPanel::default()
        .frame(Frame::new().fill(p.bg).inner_margin(Margin {
            left: 24,
            right: 24,
            top: 22,
            bottom: 30,
        }))
        .show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("main-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    match view.page {
                        Page::Overview => overview_page(ui, &p, view, snapshot, engine),
                        Page::Servers => servers_page(ui, &p, view, snapshot, engine),
                        Page::Subscriptions => subscriptions_page(ui, &p, view, snapshot, engine),
                        Page::Routing => routing_page(ui, &p, view, snapshot, engine),
                        Page::Charts => charts_page(ui, &p, view, snapshot),
                        Page::Logs => logs_page(ui, &p, view, snapshot, engine),
                        Page::Settings => settings_page(ui, &p, view, snapshot, engine),
                        Page::Info => info_page(ui, &p, view, snapshot, engine),
                    }
                });
        });

    if snapshot.tun_notice && view.modal.is_none() {
        view.modal = Some(ModalState::TunNotice);
    }
    modals(ui.ctx(), &p, view, snapshot, engine);
    toasts(ui.ctx(), &p, view);
}

#[cfg(test)]
mod tests {
    use super::{
        exit_country_from_name, plain_name, server_country, validate_core_path, validate_dns,
        validate_test_url, Protocol, Server,
    };
    use protogrid_core::util::clean_label;

    #[test]
    fn dns_accepts_urls_and_bare_addresses() {
        assert_eq!(
            validate_dns(" https://1.1.1.1/dns-query ").unwrap(),
            "https://1.1.1.1/dns-query"
        );
        assert_eq!(validate_dns("1.1.1.1").unwrap(), "1.1.1.1");
        assert!(validate_dns("").is_err());
        assert!(validate_dns("ftp://1.1.1.1").is_err());
    }

    #[test]
    fn test_url_requires_http_scheme() {
        assert!(validate_test_url("https://www.gstatic.com/generate_204").is_ok());
        assert!(validate_test_url("http://example.com").is_ok());
        assert!(validate_test_url("example.com").is_err());
        assert!(validate_test_url("https:///path").is_err());
    }

    #[test]
    fn core_path_may_be_empty_but_must_exist() {
        assert_eq!(validate_core_path("  ").unwrap(), "");
        assert!(validate_core_path("/definitely/missing/protogrid-core").is_err());
    }

    #[test]
    fn country_badge_uses_exit_country_from_route_name() {
        assert_eq!(exit_country_from_name("RU→DE").as_deref(), Some("DE"));
        assert_eq!(exit_country_from_name("RU → US").as_deref(), Some("US"));
        assert_eq!(exit_country_from_name("RU->NL").as_deref(), Some("NL"));
        assert_eq!(
            exit_country_from_name("🇷🇺 → 🇩🇪 Frankfurt").as_deref(),
            Some("DE")
        );
        assert_eq!(
            exit_country_from_name("RU → Germany").as_deref(),
            Some("DE")
        );
        assert_eq!(
            exit_country_from_name("RU → New York").as_deref(),
            Some("US")
        );
        assert_eq!(exit_country_from_name("Frankfurt"), None);
    }

    #[test]
    fn flag_emoji_is_stripped_from_names() {
        let mut server = Server::new(Protocol::Vless);
        server.name = "🇷🇺 RU → DE · vless".into();
        assert_eq!(plain_name(&server), "RU → DE · vless");
        assert_eq!(clean_label("🇩🇪 Frankfurt"), "Frankfurt");
        assert_eq!(clean_label("🇷🇺"), "");
    }

    #[test]
    fn flag_prefers_geolocation_then_name_hints_then_route() {
        let mut server = Server::new(Protocol::Vless);
        server.name = "🇷🇺 RU → DE · vless".into();
        server.country = "NL".into();
        assert_eq!(server_country(&server).as_deref(), Some("NL"));
        // Without GeoIP the flag emoji / prefix in the name wins over the route.
        server.country.clear();
        assert_eq!(server_country(&server).as_deref(), Some("RU"));
        // The route suffix is the last fallback.
        server.name = "Node → DE".into();
        assert_eq!(server_country(&server).as_deref(), Some("DE"));
    }
}
