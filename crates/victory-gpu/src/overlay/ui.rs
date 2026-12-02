//! What the overlay shows: the compact HUD in the upper left corner and the
//! F1 on-screen menu (Performance, Game Settings, Lighting, Runtime, Tools,
//! and optional Cheats), built with egui from a [`Stats`] snapshot taken by
//! the presenter's panel (`host/panel.rs`).
//!
//! Visual style: matched to the game's native dusk-plum settings interface —
//! atmospheric violet-to-plum translucent backdrop, uppercase top tab bar with
//! a crisp white active tab block, flat hairline-separated setting rows with a
//! white-to-transparent horizontal selection bar, rose-pink toggles and inline
//! `< Value >` steppers, a right-hand contextual inspector with a fading rose
//! rule, and a sticky bottom keycap legend bar.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use egui::epaint::{CornerRadius, Mesh, Shadow};
use egui::{Align, Align2, Color32, FontId, Key, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use super::feed::TitleKnob;
use crate::live::{Entry, Kind};

/// egui has a text field's keyboard focus (Esc is then its, not the menu's).
static WANTS_KEYBOARD: AtomicBool = AtomicBool::new(false);

pub(crate) fn wants_keyboard() -> bool {
    WANTS_KEYBOARD.load(Relaxed)
}

pub(crate) fn set_wants_keyboard(wants: bool) {
    WANTS_KEYBOARD.store(wants, Relaxed);
}

/// The seconds of frames the graph shows.
pub(crate) const GRAPH_SECONDS: f32 = 10.0;

/// Const-friendly unmultiplied-to-premultiplied RGBA color constructor.
const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let a16 = a as u16;
    Color32::from_rgba_premultiplied(
        ((r as u16 * a16 + 127) / 255) as u8,
        ((g as u16 * a16 + 127) / 255) as u8,
        ((b as u16 * a16 + 127) / 255) as u8,
        a,
    )
}

// Native dusk violet-plum palette inspired by the game's Settings & Pause UI.
const SCRIM: Color32 = rgba(14, 8, 24, 124);
const SHELL_TL: Color32 = rgba(46, 26, 66, 238);
const SHELL_TR: Color32 = rgba(102, 46, 90, 232);
const SHELL_BL: Color32 = rgba(28, 16, 44, 244);
const SHELL_BR: Color32 = rgba(70, 32, 68, 238);

const PANEL_DARK: Color32 = rgba(18, 10, 30, 126);
const PANEL_INNER: Color32 = rgba(14, 8, 24, 142);
const FOOTER_BG: Color32 = rgba(16, 9, 26, 138);
const HUD_BG: Color32 = rgba(22, 13, 36, 224);

const INK_DARK: Color32 = Color32::from_rgb(24, 16, 32);
const TEXT: Color32 = Color32::from_rgb(246, 242, 250);
const SUBTEXT: Color32 = Color32::from_rgb(208, 196, 222);
const DIM: Color32 = Color32::from_rgb(176, 162, 194);
const FAINT: Color32 = Color32::from_rgb(144, 130, 164);

// Signature rose-pink accents + semantic telemetry colors.
const ROSE: Color32 = Color32::from_rgb(246, 138, 178);
const ROSE_TOGGLE: Color32 = Color32::from_rgb(248, 152, 182);
const ROSE_BRIGHT: Color32 = Color32::from_rgb(255, 114, 168);
const ORANGE: Color32 = Color32::from_rgb(255, 158, 92);
const TEAL: Color32 = Color32::from_rgb(68, 218, 202);
const AMBER: Color32 = Color32::from_rgb(255, 198, 96);
const BAD: Color32 = Color32::from_rgb(255, 102, 128);
const BLUE_ACCENT: Color32 = Color32::from_rgb(122, 180, 255);
const VIOLET_ACCENT: Color32 = Color32::from_rgb(184, 148, 255);

const HAIRLINE: Color32 = rgba(255, 255, 255, 36);
const HAIRLINE_SOFT: Color32 = rgba(255, 255, 255, 24);
const BORDER_CRISP: Color32 = rgba(255, 255, 255, 44);

const fn white_alpha(alpha: u8) -> Color32 {
    rgba(255, 255, 255, alpha)
}

/// The overlay's look, put on a context once.
pub(crate) fn apply_style(ctx: &egui::Context) {
    use egui::TextStyle;
    ctx.set_visuals(egui::Visuals::dark());
    ctx.style_mut(|s| {
        s.text_styles.insert(TextStyle::Heading, FontId::proportional(19.0));
        s.text_styles.insert(TextStyle::Body, FontId::proportional(13.5));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(12.5));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(11.0));
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(11.5));
        let sp = &mut s.spacing;
        sp.item_spacing = vec2(8.0, 6.0);
        sp.button_padding = vec2(10.0, 5.0);
        sp.window_margin = Margin::same(0);
        sp.interact_size = vec2(32.0, 24.0);
        sp.slider_width = 130.0;
        sp.combo_width = 148.0;
        sp.icon_width = 14.0;
        sp.scroll.bar_width = 4.0;
        sp.scroll.floating = false;
        sp.scroll.foreground_color = false;

        let v = &mut s.visuals;
        v.window_fill = Color32::TRANSPARENT;
        v.panel_fill = Color32::TRANSPARENT;
        v.window_stroke = Stroke::NONE;
        v.window_corner_radius = CornerRadius::same(4);
        v.menu_corner_radius = CornerRadius::same(3);
        v.window_shadow = Shadow { offset: [0, 14], blur: 36, spread: 0, color: Color32::from_black_alpha(150) };
        v.popup_shadow = Shadow { offset: [0, 8], blur: 20, spread: 0, color: Color32::from_black_alpha(140) };
        v.extreme_bg_color = Color32::from_rgba_unmultiplied(16, 10, 26, 200);
        v.faint_bg_color = white_alpha(12);
        v.code_bg_color = white_alpha(16);
        v.hyperlink_color = ROSE;
        v.selection.bg_fill = ROSE.gamma_multiply(0.75);
        v.selection.stroke = Stroke::new(1.0f32, Color32::WHITE);
        v.slider_trailing_fill = true;
        v.handle_shape = egui::style::HandleShape::Circle;

        let radius = CornerRadius::same(2);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = PANEL_DARK;
        w.noninteractive.weak_bg_fill = PANEL_DARK;
        w.noninteractive.bg_stroke = Stroke::new(1.0f32, HAIRLINE);
        w.noninteractive.fg_stroke = Stroke::new(1.0f32, TEXT);
        w.noninteractive.corner_radius = radius;

        w.inactive.bg_fill = white_alpha(24);
        w.inactive.weak_bg_fill = white_alpha(20);
        w.inactive.bg_stroke = Stroke::new(1.0f32, white_alpha(44));
        w.inactive.fg_stroke = Stroke::new(1.0f32, TEXT);
        w.inactive.corner_radius = radius;

        w.hovered.bg_fill = white_alpha(44);
        w.hovered.weak_bg_fill = white_alpha(38);
        w.hovered.bg_stroke = Stroke::new(1.0f32, white_alpha(110));
        w.hovered.fg_stroke = Stroke::new(1.25f32, Color32::WHITE);
        w.hovered.corner_radius = radius;
        w.hovered.expansion = 0.0;

        w.active.bg_fill = Color32::WHITE;
        w.active.weak_bg_fill = Color32::WHITE;
        w.active.bg_stroke = Stroke::new(1.0f32, Color32::WHITE);
        w.active.fg_stroke = Stroke::new(1.5f32, INK_DARK);
        w.active.corner_radius = radius;
        w.active.expansion = 0.0;

        w.open = w.hovered;
    });
}

/// The translator threads' numbers, per frame over the last second
/// (`crate::list::thin`).
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Translators {
    pub(crate) calls: f64,
    pub(crate) ms: f64,
    pub(crate) lists: f64,
    pub(crate) abandoned: f64,
    pub(crate) late_lists: f64,
    pub(crate) late_ms: f64,
    pub(crate) latest_ms: f64,
}

/// Frame generation's rates over the last second (`crate::framegen`).
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Generation {
    /// Frames the swap chain presented, real and generated.
    pub(crate) presented_fps: f64,
    /// The game's own frames.
    pub(crate) real_fps: f64,
    /// `presented_fps` is the swap chain's count, not real frames times the
    /// share of them a frame was generated for.
    pub(crate) measured: bool,
    /// The share of real frames a frame was generated before.
    pub(crate) share: f64,
    /// The share of generated frames given the HUD-less picture (the
    /// title's UI kept out of interpolation).
    pub(crate) hudless: f64,
}

/// What the overlay shows, taken a few times a second.
#[derive(Clone, Default)]
pub(crate) struct Stats {
    pub(crate) fps: f64,
    pub(crate) frame_ms: f64,
    pub(crate) p90_ms: f64,
    pub(crate) low1_fps: f64,
    pub(crate) max_ms: f64,
    /// The card's busy share (percent) and the milliseconds that is a frame.
    pub(crate) card_busy: f64,
    pub(crate) card_ms: f64,
    /// The submitting thread's work per frame.
    pub(crate) submit_ms: f64,
    /// Copies and texture refreshes per frame (ms).
    pub(crate) copies_ms: f64,
    pub(crate) textures_ms: f64,
    /// Recording the title's lists into ours per frame, all threads
    /// (diagnostics builds: `crate::copystat`).
    pub(crate) record_ms: Option<f64>,
    pub(crate) draws: u64,
    pub(crate) dropped: u64,
    pub(crate) size: (u32, u32),
    pub(crate) gpu_name: String,
    pub(crate) cpu_name: String,
    pub(crate) cpu_pct: f32,
    pub(crate) cores_pct: Vec<f32>,
    /// Bytes. A failed query is `None`, not 0.
    pub(crate) vram_local: Option<(u64, u64)>,
    pub(crate) vram_reserved: Option<u64>,
    pub(crate) vram_dedicated: Option<u64>,
    pub(crate) vram_shared: Option<u64>,
    pub(crate) vram_parts: [u64; 4],
    pub(crate) vram_other: Option<u64>,
    /// Other processes on the same adapter: `(estimated_total_bytes, top_processes)`.
    pub(crate) vram_others: Option<(u64, Vec<(String, u64)>)>,
    pub(crate) commit: u64,
    pub(crate) ram_used: u64,
    pub(crate) ram_total: u64,
    pub(crate) commit_used: u64,
    pub(crate) commit_total: u64,
    pub(crate) translators: Option<Translators>,
    /// Slots, due, waiting for memory, partly uploaded, oldest due (frames);
    /// uploads and bytes since the start.
    pub(crate) texture_queue: [u64; 5],
    pub(crate) texture_uploads: (u64, u64),
    /// Being made; made, loaded, started early (since the start); by path
    /// (library, library recompiled, driver cache, fresh): count, us, longest
    /// us; shader cache hits and misses.
    pub(crate) pipelines_making: u64,
    pub(crate) pipelines: [u64; 3],
    pub(crate) pipeline_paths: [[u64; 3]; 4],
    pub(crate) shader_cache: (u64, u64),
    /// Our frame clock's interval and the title's (ms).
    pub(crate) interval_ms: Option<f64>,
    pub(crate) title_interval_ms: Option<f64>,
    /// Frame times (ms) and when (seconds since the overlay began).
    pub(crate) history: VecDeque<(f32, f32)>,
    pub(crate) now: f32,
    /// With FSR frame generation's swap chain: its rates (`fps` above is the
    /// game's frames).
    pub(crate) generation: Option<Generation>,
}

/// The frame rate the HUD shows big, and what it says under "FPS": the
/// presented frames while frames are generated (the game's below), else the
/// game's.
pub(crate) fn shown_rate(s: &Stats) -> (f64, Option<String>) {
    match s.generation {
        Some(g) if g.share > 0.0 => {
            let estimated = if g.measured { "" } else { " · est." };
            (g.presented_fps, Some(format!("real {:.0}{estimated}", g.real_fps)))
        }
        _ => (s.fps, None),
    }
}

/// What the menu asks the presenter to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Action {
    /// The counters to the log now.
    DumpCounters,
    /// The video memory's use to the log now.
    LogVideoMemory,
    /// The pipeline library saved now.
    SavePipelines,
    /// A frame recorded (`VICTORY_RECORD`'s trigger file).
    Record,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Tab {
    #[default]
    Stats,
    Title,
    Lighting,
    Switches,
    Diagnostics,
    Cheats,
}

const TABS: [(Tab, &str); 6] = [
    (Tab::Stats, "PERFORMANCE"),
    (Tab::Title, "GAME SETTINGS"),
    (Tab::Lighting, "LIGHTING"),
    (Tab::Switches, "RUNTIME"),
    (Tab::Diagnostics, "TOOLS"),
    (Tab::Cheats, "CHEATS"),
];

/// The tabs shown: the Cheats tab only once it is switched on
/// (`VICTORY_CHEATS`, Runtime → Overlay).
fn shown_tabs() -> impl Iterator<Item = (Tab, &'static str)> {
    let cheats = crate::live::CHEATS.get();
    TABS.into_iter().filter(move |(t, _)| *t != Tab::Cheats || cheats)
}

/// Right-hand contextual inspector content for the currently focused setting.
#[derive(Clone, Default)]
struct InspectorInfo {
    title: String,
    body: String,
    meta: Vec<(String, String, Color32)>,
    reset_entry: Option<&'static str>,
}

/// The menu's own state between frames.
#[derive(Default)]
pub(crate) struct MenuState {
    pub(crate) tab: Tab,
    pub(crate) note: Option<(String, f32)>,
    /// The title's levels chosen and not applied yet.
    pub(crate) title_edits: Vec<(&'static str, u32)>,
    /// Kept for compatibility with existing callers.
    pub(crate) content_height: f32,
    /// The FSR upscaler chosen for the next start: profile (`off`,
    /// `quality`, `balanced`, `performance`) and version (`3`, `4`), read
    /// from the saved settings once.
    pub(crate) fsr_next: Option<(String, String)>,
    /// Optional filter on the Runtime tab's launch variables list.
    pub(crate) env_filter: String,
    /// Last hovered or clicked item key on the active tab (drives both the
    /// white horizontal highlight bar and the right-hand inspector).
    pub(crate) selected_key: String,
    /// Tracks which tab `selected_key` belongs to so switching tabs resets cleanly.
    pub(crate) selected_tab: Tab,
}

/// The FSR profiles the menu offers for the next start: saved value, label.
const FSR_PROFILES: [(&str, &str); 4] = [
    ("off", "Off (Native)"),
    ("quality", "Quality · 1440p"),
    ("balanced", "Balanced · 1270p"),
    ("performance", "Performance · 1080p"),
];
const FSR_VERSIONS: [(&str, &str); 2] = [("3", "FSR 3.1"), ("4", "FSR 4 (auto)")];

/// What the saved settings say for the next start (`fsr_profile`,
/// `fsr_version`), with the defaults (off, 3) for anything else.
pub(crate) fn fsr_next(profile: Option<&str>, version: Option<&str>) -> (String, String) {
    let pick = |v: Option<&str>, choices: &[(&str, &str)], default: &str| {
        let v = v.map(str::trim).unwrap_or(default);
        choices.iter().find(|(k, _)| *k == v).map_or(default, |(k, _)| *k).to_owned()
    };
    (pick(profile, &FSR_PROFILES, "off"), pick(version, &FSR_VERSIONS, "3"))
}

pub(crate) fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

/// "UMA" on an integrated GPU, whose memory is the PC's (no VRAM of its own),
/// "VRAM" otherwise.
fn vram_label() -> &'static str {
    if crate::host::architecture().uma { "UMA" } else { "VRAM" }
}

fn gib_or(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "N/A".to_owned(), |b| format!("{:.1}", gib(b)))
}

/// The video memory lines: the process's use against the system's budget,
/// and the card's capacity and the shared memory used.
pub(crate) fn video_memory_lines(local: Option<(u64, u64)>, dedicated: Option<u64>, shared: Option<u64>) -> [String; 2] {
    [
        format!("{} of {} GiB budget", gib_or(local.map(|s| s.0)), gib_or(local.map(|s| s.1))),
        format!("capacity {} GiB · shared {} GiB", gib_or(dedicated), gib_or(shared)),
    ]
}

/// Good, so so, bad: for frames a second.
fn fps_color(fps: f64) -> Color32 {
    if fps >= 28.0 {
        TEAL
    } else if fps >= 18.0 {
        AMBER
    } else {
        BAD
    }
}

/// For a frame time (ms).
fn frame_color(ms: f32) -> Color32 {
    if ms <= 38.0 {
        TEAL
    } else if ms <= 72.0 {
        AMBER
    } else {
        BAD
    }
}

/// For a share that is worse as it grows (percent): warn and bad from.
fn share_color(pct: f64, warn: f64, bad: f64) -> Color32 {
    if pct >= bad {
        BAD
    } else if pct >= warn {
        AMBER
    } else {
        TEXT
    }
}

/// A horizontal band from `left` to `right` colour.
fn gradient(painter: &egui::Painter, rect: Rect, left: Color32, right: Color32) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), left);
    mesh.colored_vertex(rect.right_top(), right);
    mesh.colored_vertex(rect.right_bottom(), right);
    mesh.colored_vertex(rect.left_bottom(), left);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
}

/// Four-corner gradient quad for the atmospheric dusk violet-to-plum backdrop.
fn quad_gradient(painter: &egui::Painter, rect: Rect, tl: Color32, tr: Color32, br: Color32, bl: Color32) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), tl);
    mesh.colored_vertex(rect.right_top(), tr);
    mesh.colored_vertex(rect.right_bottom(), br);
    mesh.colored_vertex(rect.left_bottom(), bl);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
}

/// Signature GTA VI white-to-lavender horizontal highlight bar (crisp white on
/// the left fading smoothly to soft translucent mauve-white on the right).
fn paint_selection_bar(painter: &egui::Painter, rect: Rect) {
    let x0 = rect.left();
    let x1 = rect.left() + rect.width() * 0.56;
    let x2 = rect.left() + rect.width() * 0.78;
    let x3 = rect.right();
    let y0 = rect.top();
    let y1 = rect.bottom();

    let c0 = Color32::from_rgba_unmultiplied(255, 255, 255, 252);
    let c1 = Color32::from_rgba_unmultiplied(255, 255, 255, 248);
    let c2 = Color32::from_rgba_unmultiplied(238, 224, 242, 168);
    let c3 = Color32::from_rgba_unmultiplied(222, 198, 228, 128);

    let mut mesh = Mesh::default();
    for (x, c) in [(x0, c0), (x1, c1), (x2, c2), (x3, c3)] {
        mesh.colored_vertex(pos2(x, y0), c);
        mesh.colored_vertex(pos2(x, y1), c);
    }
    for i in 0..3u32 {
        let a = i * 2;
        mesh.add_triangle(a, a + 2, a + 1);
        mesh.add_triangle(a + 2, a + 3, a + 1);
    }
    painter.add(egui::Shape::mesh(mesh));
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0f32, white_alpha(120)), StrokeKind::Inside);
}

/// Signature fading rose-pink horizontal rule (used under Inspector titles &
/// section headers).
fn rose_rule(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.5), Sense::hover());
    gradient(ui.painter(), rect, ROSE_TOGGLE, Color32::TRANSPARENT);
}

/// Subtle translucent white horizontal hairline.
fn hairline(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, HAIRLINE);
}

/// Uppercase section heading matching GTA VI's Settings screen (`SETUP`, `VOLUME`).
fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title).size(13.5).strong().color(TEXT));
    ui.add_space(3.0);
}

/// Keycap badge (crisp white rounded-square chip with dark charcoal text, like
/// the console/PC prompt icons in the bottom-right legend).
fn keycap(ui: &mut egui::Ui, key: &str) {
    egui::Frame::new()
        .fill(Color32::WHITE)
        .corner_radius(3.0)
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(key).size(10.0).strong().color(INK_DARK));
        });
}

/// Clickable footer legend item (`LABEL [KEY]`). Must be called inside a
/// `right_to_left` row so emitting the keycap before the label places the
/// label on the left and the keycap badge on the right without expanding width.
fn legend_action(ui: &mut egui::Ui, label: &str, key: Option<&str>, emphasized: bool, enabled: bool) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| {
        let (fill, border, fg) = if !enabled {
            (Color32::TRANSPARENT, Stroke::NONE, FAINT)
        } else if emphasized {
            (Color32::WHITE, Stroke::new(1.0f32, Color32::WHITE), INK_DARK)
        } else {
            (white_alpha(20), Stroke::new(1.0f32, white_alpha(48)), TEXT)
        };
        let resp = egui::Frame::new()
            .fill(fill)
            .stroke(border)
            .corner_radius(2.0)
            .inner_margin(Margin::symmetric(9, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if let Some(k) = key {
                        if emphasized {
                            egui::Frame::new()
                                .fill(INK_DARK)
                                .corner_radius(2.0)
                                .inner_margin(Margin::symmetric(4, 1))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(k).size(9.5).strong().color(Color32::WHITE));
                                });
                        } else {
                            keycap(ui, k);
                        }
                    }
                    ui.label(RichText::new(label).size(11.5).strong().color(fg));
                });
            })
            .response
            .interact(Sense::click());
        if resp.hovered() && enabled && !emphasized {
            ui.painter().rect_filled(resp.rect, 2.0, white_alpha(28));
        }
        resp
    })
    .inner
}

/// Compact pill button for presets and inline actions (active = crisp white block).
fn gta_chip(ui: &mut egui::Ui, text: &str, active: bool, enabled: bool) -> egui::Response {
    let (fill, stroke, color) = if !enabled {
        (white_alpha(10), Stroke::new(1.0f32, white_alpha(20)), FAINT)
    } else if active {
        (Color32::WHITE, Stroke::new(1.0f32, Color32::WHITE), INK_DARK)
    } else {
        (white_alpha(22), Stroke::new(1.0f32, white_alpha(48)), TEXT)
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).size(11.5).strong().color(color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(2.0)
            .min_size(vec2(0.0, 24.0)),
    )
}

/// Soft tinted notice banner inside inspector or list.
fn note(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.14))
        .stroke(Stroke::new(1.0f32, color.gamma_multiply(0.38)))
        .corner_radius(3.0)
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).size(11.5).color(TEXT));
        });
}

/// GTA VI pill toggle switch: soft rose-pink track with white knob when ON,
/// translucent track with white knob when OFF.
fn gta_toggle(ui: &mut egui::Ui, on: &mut bool, on_light: bool) -> egui::Response {
    let size = vec2(36.0, 18.0);
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(response.id, *on);
        let radius = rect.height() / 2.0;
        let off_fill = if on_light {
            rgba(64, 42, 74, 96)
        } else {
            white_alpha(46)
        };
        let fill = lerp_color(off_fill, ROSE_TOGGLE, t);
        let border = if *on {
            rgba(46, 20, 38, 145)
        } else if on_light {
            rgba(46, 28, 56, 150)
        } else {
            white_alpha(120)
        };
        let p = ui.painter();
        p.rect(rect, radius, fill, Stroke::new(1.0f32, border), StrokeKind::Inside);
        let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
        let knob_r = radius - 2.5;
        p.circle(pos2(x, rect.center().y), knob_r, Color32::WHITE, Stroke::new(0.8f32, rgba(40, 22, 46, 120)));
    }
    response
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// Custom flat GTA VI slider rail with rose-pink active fill and crisp white knob.
fn gta_slider(ui: &mut egui::Ui, value: &mut f32, min: f32, max: f32, on_light: bool) -> egui::Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(114.0, 20.0), Sense::click_and_drag());
    let span = (max - min).max(f32::EPSILON);
    if response.dragged() || response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let t = ((pos.x - (rect.left() + 6.0)) / (rect.width() - 12.0)).clamp(0.0, 1.0);
            let next = min + t * span;
            if (next - *value).abs() > f32::EPSILON {
                *value = next;
                response.mark_changed();
            }
        }
    }
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let t = ((*value - min) / span).clamp(0.0, 1.0);
        let rail = Rect::from_min_max(pos2(rect.left() + 6.0, rect.center().y - 2.0), pos2(rect.right() - 6.0, rect.center().y + 2.0));
        let track_bg = if on_light { rgba(44, 24, 54, 90) } else { white_alpha(52) };
        p.rect_filled(rail, 2.0, track_bg);
        let fill_x = rail.left() + rail.width() * t;
        if fill_x > rail.left() + 1.0 {
            let filled = Rect::from_min_max(rail.min, pos2(fill_x, rail.bottom()));
            p.rect_filled(filled, 2.0, ROSE_BRIGHT);
        }
        p.circle(
            pos2(fill_x, rect.center().y),
            5.5,
            Color32::WHITE,
            Stroke::new(1.0f32, rgba(36, 18, 44, 150)),
        );
    }
    response
}

/// Inline GTA VI `<  >` stepper (`Value  i / N  < >`), returns `-1`, `0`, or `+1`.
fn gta_stepper(
    ui: &mut egui::Ui,
    value_text: &str,
    index_text: Option<&str>,
    on_light: bool,
    accent_value: bool,
    enabled: bool,
) -> i32 {
    let mut delta = 0;
    let fg = if !enabled {
        FAINT
    } else if accent_value {
        if on_light { Color32::from_rgb(176, 26, 92) } else { ROSE_BRIGHT }
    } else if on_light {
        INK_DARK
    } else {
        TEXT
    };
    let muted_fg = if on_light { Color32::from_rgba_unmultiplied(32, 20, 44, 175) } else { DIM };

    let arrow = |ui: &mut egui::Ui, glyph: &str| -> bool {
        let (r, resp) = ui.allocate_exact_size(vec2(18.0, 22.0), if enabled { Sense::click() } else { Sense::hover() });
        if resp.hovered() && enabled {
            ui.painter().rect_filled(r, 2.0, if on_light { Color32::from_rgba_unmultiplied(24, 16, 32, 28) } else { white_alpha(34) });
        }
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            glyph,
            FontId::proportional(14.0),
            if enabled { fg } else { FAINT },
        );
        resp.clicked() && enabled
    };

    // Drawn inside a right-to-left layout, so we emit right-to-left: `>`, `<`, `i / N`, `Value`.
    if arrow(ui, "›") {
        delta = 1;
    }
    if arrow(ui, "‹") {
        delta = -1;
    }
    if let Some(idx) = index_text {
        ui.add_space(4.0);
        ui.label(RichText::new(idx).size(11.5).color(muted_fg));
    }
    ui.add_space(4.0);
    let val_resp = ui.add(egui::Label::new(RichText::new(value_text).size(12.5).strong().color(fg)).sense(if enabled {
        Sense::click()
    } else {
        Sense::hover()
    }));
    if val_resp.clicked() && enabled {
        delta = 1;
    }
    delta
}

/// Core GTA VI flat setting row: thin bottom hairline, full-width hover/select
/// hit area, signature white-to-transparent horizontal highlight bar with dark
/// text on the left, and custom right-side control.
fn setting_row(
    ui: &mut egui::Ui,
    state: &mut MenuState,
    key: &str,
    label: &str,
    modified: bool,
    control: impl FnOnce(&mut egui::Ui, bool),
) -> bool {
    if state.selected_key.is_empty() {
        state.selected_key = key.to_owned();
    }
    let width = ui.available_width();
    let height = 36.0;
    let (rect, row_resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let pointer_in = ui.rect_contains_pointer(rect);
    if pointer_in || row_resp.clicked() {
        state.selected_key = key.to_owned();
    }
    let highlighted = state.selected_key == key;

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if highlighted {
            paint_selection_bar(p, rect);
        } else {
            p.line_segment([pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())], Stroke::new(1.0f32, HAIRLINE));
        }
    }

    let inner = rect.shrink2(vec2(10.0, 0.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)));
    let fg = if highlighted { INK_DARK } else { TEXT };
    child.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new(label).size(13.0).color(fg));
        if modified {
            let (dot, _) = ui.allocate_exact_size(vec2(6.0, 6.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 3.0, if highlighted { Color32::from_rgb(200, 32, 102) } else { ROSE_BRIGHT });
        }
    });
    child.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        control(ui, highlighted);
    });
    highlighted
}

/// Renders the right-hand contextual inspector (exact match to GTA VI's
/// `MUTE LICENSED MUSIC` panel: uppercase heading + fading rose-pink rule +
/// clean description + optional key-value details and reset button).
fn render_inspector(ui: &mut egui::Ui, info: &InspectorInfo) {
    if info.title.is_empty() {
        return;
    }
    ui.label(RichText::new(info.title.to_ascii_uppercase()).size(14.5).strong().color(TEXT));
    ui.add_space(1.0);
    rose_rule(ui);
    ui.add_space(8.0);
    if !info.body.is_empty() {
        ui.label(RichText::new(&info.body).size(12.5).color(SUBTEXT));
    }
    if !info.meta.is_empty() {
        ui.add_space(10.0);
        hairline(ui);
        ui.add_space(4.0);
        for (k, v, col) in &info.meta {
            ui.horizontal(|ui| {
                ui.label(RichText::new(k).size(11.5).color(DIM));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(v).size(11.5).color(*col));
                });
            });
        }
    }
    if let Some(entry_name) = info.reset_entry
        && let Some(e) = crate::live::entries().iter().find(|e| e.name() == entry_name)
        && e.changed()
    {
        ui.add_space(10.0);
        if gta_chip(ui, "RESTORE DEFAULT", false, true).clicked() {
            e.reset();
        }
    }
}

/// Clean translucent dusk-plum container used on the Performance dashboard.
fn dash_panel<R>(ui: &mut egui::Ui, title: &str, meta: Option<&str>, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(PANEL_DARK)
        .stroke(Stroke::new(1.0f32, HAIRLINE))
        .corner_radius(3.0)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            if !title.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title).size(11.5).strong().color(TEXT));
                    if let Some(meta) = meta {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(meta).size(10.5).color(DIM));
                        });
                    }
                });
                rose_rule(ui);
                ui.add_space(1.0);
            }
            add(ui)
        })
        .inner
}

/// A row of a name (muted) and a value (right-aligned).
fn kv(ui: &mut egui::Ui, key: &str, value: impl Into<String>, color: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(key).size(12.0).color(DIM));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value.into()).size(12.0).color(color));
        });
    });
}

/// Progress bar filled with `color`.
fn bar(ui: &mut egui::Ui, share: f64, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 5.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 2.0, white_alpha(24));
    let w = rect.width() * share.clamp(0.0, 1.0) as f32;
    if w >= 1.0 {
        let filled = Rect::from_min_size(rect.min, vec2(w, rect.height()));
        p.rect_filled(filled, 2.0, color);
    }
}

/// Stacked bar showing VRAM breakdown (targets, textures, buffers, BVH, other).
fn stacked_vram_bar(ui: &mut egui::Ui, parts: [u64; 4], other: u64, budget: u64) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 2.0, white_alpha(24));
    let denom = budget.max(1) as f64;
    let segments = [
        (parts[0], ROSE_BRIGHT),
        (parts[1], TEAL),
        (parts[2], BLUE_ACCENT),
        (parts[3], VIOLET_ACCENT),
        (other, white_alpha(150)),
    ];
    let mut x = rect.left();
    for (bytes, color) in segments {
        if bytes == 0 || x >= rect.right() {
            continue;
        }
        let w = (rect.width() * (bytes as f64 / denom) as f32).min(rect.right() - x);
        if w >= 1.0 {
            let seg = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
            p.rect_filled(seg, 1.0, color);
            x += w;
        }
    }
}

/// Frame-time line graph styled in Vice rose-pink over translucent dusk plum.
fn graph(ui: &mut egui::Ui, stats: &Stats, height: f32, guides: bool) {
    let width = ui.available_width().max(120.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect(rect, 2.0, PANEL_INNER, Stroke::new(1.0f32, HAIRLINE_SOFT), StrokeKind::Inside);
    let peak = stats.history.iter().map(|h| h.1).fold(40.0f32, f32::max).min(250.0);
    let top = [50.0f32, 100.0, 133.0, 200.0, 250.0].into_iter().find(|t| peak <= *t).unwrap_or(250.0);
    let y = |ms: f32| rect.bottom() - 4.0 - (ms / top).clamp(0.0, 1.0) * (rect.height() - 8.0);
    for (ms, text) in [(16.7f32, "60 FPS"), (33.3, "30 FPS"), (66.7, "15 FPS")] {
        if ms < top {
            let at = y(ms);
            painter.line_segment([pos2(rect.left() + 4.0, at), pos2(rect.right() - 4.0, at)], Stroke::new(1.0f32, white_alpha(26)));
            if guides && (ms / top > 0.16) {
                painter.text(pos2(rect.right() - 6.0, at - 2.0), Align2::RIGHT_BOTTOM, text, FontId::proportional(9.5), DIM);
            }
        }
    }
    let x = |t: f32| rect.right() - 3.0 - (stats.now - t) / GRAPH_SECONDS * (rect.width() - 6.0);
    let points: Vec<Pos2> = stats
        .history
        .iter()
        .filter(|(t, _)| stats.now - t <= GRAPH_SECONDS)
        .map(|&(t, ms)| pos2(x(t), y(ms)))
        .collect();
    if points.len() >= 2 {
        let mut fill = Mesh::default();
        let base = rect.bottom() - 2.0;
        for p in &points {
            fill.colored_vertex(*p, ROSE_BRIGHT.gamma_multiply(0.32));
            fill.colored_vertex(pos2(p.x, base), ROSE_BRIGHT.gamma_multiply(0.0));
        }
        for i in 0..points.len() as u32 - 1 {
            let (a, b, c, d) = (2 * i, 2 * i + 1, 2 * i + 2, 2 * i + 3);
            fill.add_triangle(a, b, c);
            fill.add_triangle(c, b, d);
        }
        painter.add(egui::Shape::mesh(fill));
        painter.add(egui::Shape::line(points, Stroke::new(1.6f32, ROSE)));
    }
    for &(t, ms) in stats.history.iter().filter(|(t, ms)| stats.now - t <= GRAPH_SECONDS && *ms > 72.0) {
        painter.circle_filled(pos2(x(t), y(ms)), 2.4, frame_color(ms));
    }
}

/// The compact HUD in the upper left corner (matching the Night minimap glass).
pub(crate) fn hud(ctx: &egui::Context, stats: &Stats) {
    egui::Area::new(egui::Id::new("victory hud"))
        .anchor(Align2::LEFT_TOP, vec2(16.0, 16.0))
        .interactable(false)
        .order(egui::Order::Background)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(HUD_BG)
                .stroke(Stroke::new(1.0f32, BORDER_CRISP))
                .corner_radius(6.0)
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(214.0);
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.horizontal(|ui| {
                        let (fps, real) = shown_rate(stats);
                        ui.label(RichText::new(format!("{fps:.0}")).size(29.0).strong().color(fps_color(fps)));
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.add_space(if real.is_some() { 3.0 } else { 6.0 });
                            ui.label(RichText::new("FPS").size(10.0).strong().color(ROSE));
                            if let Some(real) = real {
                                ui.label(RichText::new(real).size(9.5).color(DIM));
                            }
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.vertical(|ui| {
                                ui.with_layout(Layout::top_down(Align::Max), |ui| {
                                    ui.label(RichText::new(format!("{:.1} ms", stats.frame_ms)).size(13.0).color(TEXT));
                                    ui.label(
                                        RichText::new(format!("p90 {:.0} · max {:.0}", stats.p90_ms, stats.max_ms))
                                            .size(10.0)
                                            .color(DIM),
                                    );
                                });
                            });
                        });
                    });
                    graph(ui, stats, 34.0, false);
                    ui.add_space(3.0);
                    let row = |ui: &mut egui::Ui, key: &str, value: String, color: Color32| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(key).size(11.5).color(DIM));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new(value).size(11.5).color(color));
                            });
                        });
                    };
                    row(ui, "GPU busy", format!("{:.0}% · {:.1} ms", stats.card_busy, stats.card_ms), share_color(stats.card_busy, 90.0, 99.0));
                    row(ui, "Submit", format!("{:.1} ms", stats.submit_ms), if stats.submit_ms > 30.0 { AMBER } else { TEXT });
                    if let Some((used, budget)) = stats.vram_local {
                        let pct = used as f64 * 100.0 / budget.max(1) as f64;
                        let warn = crate::vram::warn_percent() as f64;
                        row(ui, vram_label(), format!("{:.1} / {:.1} GB · {pct:.0}%", gib(used), gib(budget)), share_color(pct, warn, 100.0));
                    }
                    if let Some(t) = stats.translators {
                        row(ui, "Late lists", format!("{:.1} · {:.0} ms", t.late_lists, t.latest_ms), if t.late_lists >= 1.0 { AMBER } else { TEXT });
                    }
                    if stats.pipelines_making > 0 {
                        row(ui, "Pipelines", format!("{} compiling", stats.pipelines_making), AMBER);
                    }
                });
        });
}

/// The frame recording's mark in the upper right corner (diagnostics builds).
pub(crate) fn rec_mark(ctx: &egui::Context, text: &str) {
    egui::Area::new(egui::Id::new("victory recording"))
        .anchor(Align2::RIGHT_TOP, vec2(-16.0, 16.0))
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new().fill(HUD_BG).corner_radius(6.0).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.label(RichText::new(text).size(18.0).strong().color(Color32::from_rgb(255, 70, 70)));
            });
        });
}

/// Top KPI stat tile on the Performance tab.
fn kpi_tile(ui: &mut egui::Ui, width: f32, value: String, unit: &str, label: &str, accent: Color32) {
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        let resp = egui::Frame::new()
            .fill(PANEL_DARK)
            .stroke(Stroke::new(1.0f32, HAIRLINE))
            .corner_radius(3.0)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width((width - 24.0).max(60.0));
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.label(RichText::new(value).size(22.0).strong().color(accent));
                    ui.label(RichText::new(unit).size(10.5).strong().color(DIM));
                });
                ui.label(RichText::new(label).size(10.0).strong().color(DIM));
            })
            .response;
        // Subtle top accent hairline matching the metric health color.
        let top_bar = Rect::from_min_size(resp.rect.left_top(), vec2(resp.rect.width(), 2.0));
        gradient(ui.painter(), top_bar, accent.gamma_multiply(0.95), Color32::TRANSPARENT);
    });
}

fn stats_tab(ui: &mut egui::Ui, s: &Stats) {
    let gap = 8.0;
    let avail = ui.available_width();
    let tile_w = (avail - 3.0 * gap) / 4.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        match shown_rate(s) {
            (fps, Some(_)) => kpi_tile(ui, tile_w, format!("{fps:.0}"), "FPS", "PRESENTED", fps_color(fps)),
            _ => kpi_tile(ui, tile_w, format!("{:.0}", s.fps), "FPS", "FRAME RATE", fps_color(s.fps)),
        }
        kpi_tile(ui, tile_w, format!("{:.1}", s.frame_ms), "MS", "FRAME TIME", frame_color(s.frame_ms as f32));
        kpi_tile(ui, tile_w, format!("{:.0}", s.p90_ms), "MS", "90TH PERCENTILE", frame_color(s.p90_ms as f32));
        kpi_tile(ui, tile_w, format!("{:.0}", s.low1_fps), "FPS", "1% LOW", fps_color(s.low1_fps));
    });

    let worst_meta = format!("LAST {GRAPH_SECONDS:.0}S  ·  WORST {:.0} MS", s.max_ms);
    dash_panel(ui, "FRAME TIME HISTORY", Some(&worst_meta), |ui| {
        graph(ui, s, 66.0, true);
    });

    let col_gap = 10.0;
    let col_w = (ui.available_width() - col_gap) * 0.5;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = col_gap;
        ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            dash_panel(ui, "FRAME PIPELINE", None, |ui| {
                let gpu_col = share_color(s.card_busy, 90.0, 99.0);
                kv(ui, "GPU busy", format!("{:.0}% · {:.1} ms", s.card_busy, s.card_ms), gpu_col);
                bar(ui, s.card_busy / 100.0, if s.card_busy >= 95.0 { AMBER } else { ROSE_BRIGHT });
                ui.add_space(2.0);
                kv(ui, "Submit thread", format!("{:.1} ms", s.submit_ms), if s.submit_ms > 30.0 { AMBER } else { TEXT });
                kv(ui, "Copies / textures", format!("{:.1} / {:.1} ms", s.copies_ms, s.textures_ms), TEXT);
                if let Some(ms) = s.record_ms {
                    kv(ui, "List recording", format!("{ms:.1} ms (all threads)"), TEXT);
                }
                kv(ui, "Resolution & draws", format!("{}×{} · {}", s.size.0, s.size.1, s.draws), TEXT);
                kv(ui, "Upscaler", super::upscaler().unwrap_or_else(|| "Native".to_owned()), TEXT);
                if let Some(g) = s.generation {
                    let presented = if g.measured { format!("{:.0}", g.presented_fps) } else { format!("~{:.0}", g.presented_fps) };
                    kv(ui, "Frame generation", format!("{presented} fps ({:.0} real · {:.0}%)", g.real_fps, g.share * 100.0), TEAL);
                    if g.share > 0.0 {
                        kv(ui, "HUD-less UI pass", format!("{:.0}%", g.hudless * 100.0), if g.hudless < 0.5 { AMBER } else { DIM });
                    }
                }
                if s.dropped > 0 {
                    kv(ui, "Draws skipped", format!("{} / frame", s.dropped), AMBER);
                }
                let clock = match (s.interval_ms, s.title_interval_ms) {
                    (Some(now), Some(title)) if (now - title).abs() > 0.01 => format!("{now:.1} ms (game {title:.1})"),
                    (Some(now), _) => format!("{now:.2} ms"),
                    _ => "Off".to_owned(),
                };
                kv(ui, "Frame clock", clock, DIM);
            });

            dash_panel(ui, "COMMAND TRANSLATORS", None, |ui| match s.translators {
                Some(t) => {
                    kv(ui, "Translated calls", format!("{:.0} ({:.1} ms)", t.calls, t.ms), TEXT);
                    kv(ui, "Command lists", format!("{:.1} · {:.2} abandoned", t.lists, t.abandoned), TEXT);
                    kv(
                        ui,
                        "Submitted late",
                        format!("{:.1} ({:.1} ms)", t.late_lists, t.late_ms),
                        if t.late_lists >= 1.0 { AMBER } else { TEXT },
                    );
                    kv(ui, "Worst late list", format!("{:.1} ms", t.latest_ms), if t.latest_ms >= 8.0 { AMBER } else { DIM });
                }
                None => {
                    ui.label(RichText::new("Inactive or waiting for first sample.").size(11.5).color(FAINT));
                }
            });

            dash_panel(ui, "HARDWARE & CPU", None, |ui| {
                kv(ui, "CPU load", format!("{:.0}%", s.cpu_pct), share_color(f64::from(s.cpu_pct), 80.0, 95.0));
                if !s.cpu_name.is_empty() {
                    ui.label(RichText::new(&s.cpu_name).size(10.5).color(FAINT));
                }
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                let painter = ui.painter_at(rect);
                let n = s.cores_pct.len().max(1);
                let w = rect.width() / n as f32;
                for (i, pct) in s.cores_pct.iter().enumerate() {
                    let x = rect.left() + i as f32 * w;
                    let column = Rect::from_min_max(pos2(x + 1.0, rect.top()), pos2(x + w - 1.0, rect.bottom()));
                    painter.rect_filled(column, 1.0, white_alpha(18));
                    let h = column.height() * (*pct / 100.0).clamp(0.0, 1.0);
                    if h >= 1.0 {
                        let fill = Rect::from_min_max(pos2(column.left(), column.bottom() - h), column.max);
                        painter.rect_filled(fill, 1.0, if *pct >= 85.0 { ORANGE } else { ROSE });
                    }
                }
                if !s.gpu_name.is_empty() {
                    ui.add_space(2.0);
                    kv(ui, "GPU", s.gpu_name.clone(), DIM);
                }
            });
        });

        ui.allocate_ui_with_layout(vec2(col_w, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            dash_panel(ui, "MEMORY & VRAM", None, |ui| {
                let [local, capacity] = video_memory_lines(s.vram_local, s.vram_dedicated, s.vram_shared);
                let vram_pct = s.vram_local.map_or(0.0, |(u, b)| u as f64 * 100.0 / b.max(1) as f64);
                let warn = crate::vram::warn_percent() as f64;
                kv(ui, vram_label(), local, share_color(vram_pct, warn, 100.0));
                if let Some((_, budget)) = s.vram_local {
                    stacked_vram_bar(ui, s.vram_parts, s.vram_other.unwrap_or(0), budget);
                }
                let [rt, tex, buf, bvh] = s.vram_parts;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 2.0);
                    let legend = |ui: &mut egui::Ui, dot: Color32, name: &str, val: String| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            let (r, _) = ui.allocate_exact_size(vec2(6.0, 6.0), Sense::hover());
                            ui.painter().circle_filled(r.center(), 3.0, dot);
                            ui.label(RichText::new(format!("{name} {val}")).size(10.5).color(DIM));
                        });
                    };
                    legend(ui, ROSE_BRIGHT, "RT", format!("{:.1}G", gib(rt)));
                    legend(ui, TEAL, "Tex", format!("{:.1}G", gib(tex)));
                    legend(ui, BLUE_ACCENT, "Buf", format!("{:.1}G", gib(buf)));
                    legend(ui, VIOLET_ACCENT, "BVH", format!("{:.1}G", gib(bvh)));
                    legend(ui, white_alpha(165), "Other", format!("{}G", gib_or(s.vram_other)));
                });
                let cap_line = match s.vram_reserved {
                    Some(res) if res > 0 => format!("{capacity} · reserved {:.1} GiB", gib(res)),
                    _ => capacity,
                };
                ui.label(RichText::new(cap_line).size(10.5).color(FAINT));
                if let Some((others_bytes, top)) = &s.vram_others
                    && *others_bytes >= (64 << 20)
                {
                    let detail = if top.is_empty() {
                        format!("Other apps {:.1} GiB", gib(*others_bytes))
                    } else {
                        let names = top.iter().map(|(n, b)| format!("{n} {:.1}G", gib(*b))).collect::<Vec<_>>().join(", ");
                        format!("Other apps {:.1} GiB · {names}", gib(*others_bytes))
                    };
                    let col = if *others_bytes >= (1536 << 20) { AMBER } else { DIM };
                    ui.label(RichText::new(detail).size(10.5).color(col));
                }
                ui.add_space(2.0);
                hairline(ui);
                ui.add_space(2.0);
                let ram_share = s.ram_used as f64 / s.ram_total.max(1) as f64;
                kv(ui, "System RAM", format!("{:.1} / {:.1} GiB", gib(s.ram_used), gib(s.ram_total)), TEXT);
                bar(ui, ram_share, if ram_share >= 0.9 { AMBER } else { BLUE_ACCENT });
                kv(ui, "Process commit", format!("{:.1} GiB", gib(s.commit)), DIM);
                kv(ui, "System commit", format!("{:.1} / {:.1} GiB", gib(s.commit_used), gib(s.commit_total)), DIM);
            });

            dash_panel(ui, "TEXTURES & PIPELINES", None, |ui| {
                let q = s.texture_queue;
                kv(
                    ui,
                    "Texture queue",
                    format!("{} due · {} waiting · {} partial", q[1], q[2], q[3]),
                    if q[2] > 0 || q[1] > 500 { AMBER } else { TEXT },
                );
                kv(ui, "Oldest due", format!("{} frames", q[4]), if q[4] > 60 { AMBER } else { DIM });
                kv(ui, "Uploaded total", format!("{} ({:.1} GiB)", s.texture_uploads.0, gib(s.texture_uploads.1)), TEXT);
                ui.add_space(2.0);
                hairline(ui);
                ui.add_space(2.0);
                kv(
                    ui,
                    "Compiling now",
                    s.pipelines_making.to_string(),
                    if s.pipelines_making > 0 { AMBER } else { TEAL },
                );
                let [made, loaded, early] = s.pipelines;
                kv(ui, "Pipelines", format!("{loaded} cached · {made} new · {early} early"), TEXT);
                kv(ui, "Shader cache", format!("{} hits · {} misses", s.shader_cache.0, s.shader_cache.1), TEXT);
                let names = ["Library", "Library recompiled", "Driver cache", "Fresh compile"];
                for (name, [n, us, most]) in names.iter().zip(s.pipeline_paths) {
                    if n > 0 {
                        kv(
                            ui,
                            name,
                            format!("{n} · {:.1} ms avg · {:.0} ms max", us as f64 / n as f64 / 1e3, most as f64 / 1e3),
                            FAINT,
                        );
                    }
                }
            });
        });
    });
}

/// Renders a live [`Entry`] as a GTA VI setting row and populates `inspector`
/// when this row is currently selected/hovered.
fn entry_row(ui: &mut egui::Ui, state: &mut MenuState, e: &Entry, inspector: &mut InspectorInfo) {
    let mut changed = false;
    let key = e.name();
    let highlighted = setting_row(ui, state, key, e.label, e.changed(), |ui, on_light| {
        let val_fg = if on_light { INK_DARK } else { TEXT };
        match e.kind {
            Kind::Bool(b) => {
                let mut on = b.get();
                if gta_toggle(ui, &mut on, on_light).changed() {
                    b.set(on);
                    changed = true;
                }
                ui.label(RichText::new(if on { "On" } else { "Off" }).size(12.5).color(val_fg));
            }
            Kind::Number { value, min, max, decimals, unit } => {
                let mut v = value.get();
                let formatted = if e.name() == "VICTORY_FRAME_INTERVAL_MS" && v <= 0.05 {
                    "Uncapped".to_owned()
                } else if unit.is_empty() {
                    format!("{v:.decimals$}")
                } else {
                    format!("{v:.decimals$} {unit}")
                };
                ui.allocate_ui_with_layout(vec2(66.0, 20.0), Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(formatted).size(12.0).strong().color(val_fg));
                });
                let resp = gta_slider(ui, &mut v, min, max, on_light);
                if resp.changed() {
                    value.store(v);
                    changed = true;
                }
                if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                    tracing::info!("menu: {} = {}", value.name, value.get());
                }
            }
        }
    });
    if changed && let Some(apply) = e.apply {
        apply();
    }
    if highlighted {
        let mut meta = vec![("Variable".to_owned(), e.name().to_owned(), DIM)];
        match e.kind {
            Kind::Bool(b) => {
                meta.push(("Current".to_owned(), if b.get() { "On" } else { "Off" }.to_owned(), TEXT));
            }
            Kind::Number { value, decimals, unit, .. } => {
                let v = value.get();
                let s = if unit.is_empty() { format!("{v:.decimals$}") } else { format!("{v:.decimals$} {unit}") };
                meta.push(("Current".to_owned(), s, TEXT));
                if e.name() == "VICTORY_FRAME_INTERVAL_MS" {
                    let fps = if v > 0.05 { format!("{:.1} fps", 1000.0 / v) } else { "Uncapped".to_owned() };
                    meta.push(("Target rate".to_owned(), fps, ROSE));
                }
            }
        }
        if e.changed() {
            meta.push(("Status".to_owned(), "Modified from launch".to_owned(), ROSE));
        }
        *inspector = InspectorInfo {
            title: e.label.to_owned(),
            body: e.description.to_owned(),
            meta,
            reset_entry: Some(e.name()),
        };
    }
}

fn entry_row_by_name(ui: &mut egui::Ui, state: &mut MenuState, name: &str, inspector: &mut InspectorInfo) {
    if let Some(e) = crate::live::entries().iter().find(|e| e.name() == name) {
        entry_row(ui, state, e, inspector);
    }
}

/// Two-column GTA VI Settings layout: scrollable flat list on the left (`55%`),
/// clean vertical separator, and right-hand contextual inspector (`45%`).
fn split_settings_view<R>(
    ui: &mut egui::Ui,
    state: &mut MenuState,
    tab: Tab,
    body_h: f32,
    left: impl FnOnce(&mut egui::Ui, &mut MenuState) -> R,
    right: impl FnOnce(&mut egui::Ui, &mut MenuState, R),
) {
    let total_w = ui.available_width();
    let left_w = (total_w * 0.55).floor();
    let gap = 24.0;
    let right_w = (total_w - left_w - gap - 1.0).max(180.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let out = ui
            .allocate_ui_with_layout(vec2(left_w, body_h), Layout::top_down(Align::Min), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("gta list", tab as u8))
                    .auto_shrink([false, false])
                    .min_scrolled_height(body_h)
                    .max_height(body_h)
                    .show(ui, |ui| {
                        ui.set_width((left_w - 10.0).max(160.0));
                        ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                        let res = left(ui, state);
                        ui.add_space(12.0);
                        res
                    })
                    .inner
            })
            .inner;

        // Subtle vertical divider (matches the clean scrollbar/rail separator in GTA VI).
        ui.add_space(gap * 0.45);
        let (sep, _) = ui.allocate_exact_size(vec2(1.0, (body_h - 8.0).max(40.0)), Sense::hover());
        ui.painter().rect_filled(sep, 0.0, HAIRLINE_SOFT);
        ui.add_space(gap * 0.55);

        ui.allocate_ui_with_layout(vec2(right_w, body_h), Layout::top_down(Align::Min), |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("gta inspector", tab as u8))
                .auto_shrink([false, false])
                .min_scrolled_height(body_h)
                .max_height(body_h)
                .show(ui, |ui| {
                    ui.set_width((right_w - 6.0).max(160.0));
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    ui.add_space(6.0);
                    right(ui, state, out);
                    ui.add_space(10.0);
                });
        });
    });
}

fn lighting_tab(ui: &mut egui::Ui, state: &mut MenuState, ambient_on: bool, body_h: f32) {
    split_settings_view(
        ui,
        state,
        Tab::Lighting,
        body_h,
        |ui, state| {
            let mut inspector = InspectorInfo::default();
            if !ambient_on {
                note(
                    ui,
                    "Indirect light stand-in is inactive this run (VICTORY_AMBIENT unset at launch, or ray tracing active).",
                    AMBER,
                );
                ui.add_space(6.0);
            }
            section_heading(ui, "INDIRECT LIGHT");
            for name in [
                "VICTORY_AMBIENT",
                "VICTORY_AMBIENT_CAMERA",
                "VICTORY_AMBIENT_LIGHTS",
                "VICTORY_AMBIENT_SECONDARY",
                "VICTORY_AMBIENT_ALPHA",
                "VICTORY_AMBIENT_AIR",
                "VICTORY_AMBIENT_SETTLE ms",
                "VICTORY_AMBIENT_SETTLE jump",
            ] {
                entry_row_by_name(ui, state, name, &mut inspector);
            }
            section_heading(ui, "CREASE SHADING");
            for name in ["VICTORY_AMBIENT_SHADE on", "VICTORY_AMBIENT_SHADE strength", "VICTORY_AMBIENT_SHADE radius"] {
                entry_row_by_name(ui, state, name, &mut inspector);
            }
            section_heading(ui, "INDOOR REFLECTIONS");
            for name in [
                "VICTORY_REFLECT_STANDIN",
                "VICTORY_REFLECT_GLASS",
                "VICTORY_REFLECT_WATER",
                "VICTORY_REFLECT_RAYMISS",
                "VICTORY_REFLECT_STANDIN_MOST",
                "VICTORY_REFLECT_STANDIN_LEAST",
                "VICTORY_REFLECT_SKYLIT",
                "VICTORY_AMBIENT_LOCAL_GATE",
            ] {
                entry_row_by_name(ui, state, name, &mut inspector);
            }
            section_heading(ui, "DEPTH STAND-INS");
            for name in ["VICTORY_LASER_DEPTH", "VICTORY_PARTICLE_DEPTH"] {
                entry_row_by_name(ui, state, name, &mut inspector);
            }
            inspector
        },
        |ui, _state, inspector| {
            render_inspector(ui, &inspector);
            ui.add_space(18.0);
            ui.label(RichText::new("LIVE HOTKEYS").size(12.0).strong().color(ROSE));
            ui.add_space(2.0);
            hairline(ui);
            ui.add_space(4.0);
            kv(ui, "Adjust indirect light", "F6 / F7", TEXT);
            kv(ui, "Toggle crease shading", "F8", TEXT);
            kv(ui, "Restore launch lighting", "F9", TEXT);
        },
    );
}

fn switches_tab(ui: &mut egui::Ui, state: &mut MenuState, body_h: f32) {
    split_settings_view(
        ui,
        state,
        Tab::Switches,
        body_h,
        |ui, state| {
            let mut inspector = InspectorInfo::default();
            section_heading(ui, "FRAME PACING");
            entry_row_by_name(ui, state, "VICTORY_FRAME_INTERVAL_MS set", &mut inspector);
            entry_row_by_name(ui, state, "VICTORY_FRAME_INTERVAL_MS", &mut inspector);

            section_heading(ui, "TEXTURES & STREAMING");
            for e in crate::live::entries().iter().filter(|e| e.group == "Textures") {
                entry_row(ui, state, e, &mut inspector);
            }

            section_heading(ui, "PIPELINES");
            for e in crate::live::entries().iter().filter(|e| e.group == "Pipelines") {
                entry_row(ui, state, e, &mut inspector);
            }

            section_heading(ui, "OVERLAY & INTERFACE");
            for e in crate::live::entries().iter().filter(|e| e.group == "Overlay") {
                entry_row(ui, state, e, &mut inspector);
            }
            inspector
        },
        |ui, state, inspector| {
            render_inspector(ui, &inspector);

            ui.add_space(16.0);
            ui.label(RichText::new("QUICK FPS CAP").size(12.0).strong().color(ROSE));
            ui.add_space(2.0);
            hairline(ui);
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                let current_ms = crate::live::FRAME_INTERVAL_MS.get();
                let capped = crate::live::FRAME_INTERVAL_SET.get();
                for (label, ms) in [("30 FPS", 33.333f32), ("40 FPS", 25.0), ("60 FPS", 16.667), ("UNCAPPED", 0.0)] {
                    let active = capped && (current_ms - ms).abs() < 0.25;
                    if gta_chip(ui, label, active, true).clicked() {
                        crate::live::FRAME_INTERVAL_SET.set(true);
                        crate::live::FRAME_INTERVAL_MS.set(ms);
                        crate::frame::interval_changed();
                    }
                }
            });

            let env = crate::live::environment();
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("LAUNCH ENVIRONMENT").size(12.0).strong().color(ROSE));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("{} active", env.len())).size(11.0).color(FAINT));
                });
            });
            ui.add_space(2.0);
            hairline(ui);
            ui.add_space(4.0);
            if env.is_empty() {
                ui.label(RichText::new("No VICTORY_* launch variables set.").size(11.5).color(FAINT));
            } else {
                egui::CollapsingHeader::new(RichText::new("Inspect VICTORY_* variables").size(12.0).color(SUBTEXT))
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut state.env_filter)
                                    .hint_text("Filter (e.g. VRAM, WIDE...)")
                                    .desired_width(190.0),
                            );
                            if !state.env_filter.is_empty() && gta_chip(ui, "CLEAR", false, true).clicked() {
                                state.env_filter.clear();
                            }
                        });
                        ui.add_space(4.0);
                        let needle = state.env_filter.trim().to_ascii_lowercase();
                        for (name, value) in env {
                            if !needle.is_empty()
                                && !name.to_ascii_lowercase().contains(&needle)
                                && !value.to_ascii_lowercase().contains(&needle)
                            {
                                continue;
                            }
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(name).size(10.5).monospace().color(DIM));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(RichText::new(value).size(10.5).monospace().color(TEXT));
                                });
                            });
                        }
                    });
            }
        },
    );
}

fn diagnostics_tab(ui: &mut egui::Ui, actions: &mut Vec<Action>, state: &mut MenuState, now: f32, body_h: f32) {
    let record_enabled = std::env::var_os("VICTORY_RECORD").is_some_and(|v| !v.is_empty());

    let tool_row = |ui: &mut egui::Ui,
                    state: &mut MenuState,
                    inspector: &mut InspectorInfo,
                    actions: &mut Vec<Action>,
                    key: &str,
                    title: &str,
                    desc: &str,
                    btn: &str,
                    action: Action,
                    enabled: bool| {
        let mut clicked = false;
        let highlighted = setting_row(ui, state, key, title, false, |ui, on_light| {
            let fg = if !enabled {
                DIM
            } else if on_light {
                INK_DARK
            } else {
                TEXT
            };
            let fill = if !enabled {
                white_alpha(12)
            } else if on_light {
                rgba(24, 16, 32, 28)
            } else {
                white_alpha(26)
            };
            let stroke = if enabled {
                Stroke::new(1.0f32, if on_light { rgba(24, 16, 32, 95) } else { white_alpha(70) })
            } else {
                Stroke::new(1.0f32, white_alpha(34))
            };
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new(RichText::new(btn).size(11.0).strong().color(fg))
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(2.0)
                        .min_size(vec2(78.0, 22.0)),
                )
                .clicked()
            {
                clicked = true;
            }
        });
        if clicked {
            actions.push(action);
            state.note = Some((format!("{title} — written to log."), now));
        }
        if highlighted {
            let mut meta = vec![(
                "Status".to_owned(),
                if enabled { "Ready" } else { "Requires VICTORY_RECORD" }.to_owned(),
                if enabled { TEAL } else { AMBER },
            )];
            if key == "tool.record" {
                meta.push(("Variable".to_owned(), "VICTORY_RECORD=<folder>".to_owned(), DIM));
            }
            *inspector = InspectorInfo {
                title: title.to_owned(),
                body: desc.to_owned(),
                meta,
                reset_entry: None,
            };
        }
    };

    split_settings_view(
        ui,
        state,
        Tab::Diagnostics,
        body_h,
        |ui, state| {
            let mut inspector = InspectorInfo::default();
            section_heading(ui, "TELEMETRY & LOGGING");
            tool_row(
                ui,
                state,
                &mut inspector,
                actions,
                "tool.counters",
                "Dump performance counters",
                "Writes a full Stats snapshot (frametimes, GPU/CPU timings, draw counts, and translator stats) directly to the session log file.",
                "DUMP",
                Action::DumpCounters,
                true,
            );
            tool_row(
                ui,
                state,
                &mut inspector,
                actions,
                "tool.vram",
                "Log video memory breakdown",
                "Records DXGI local/shared budget, residency pressure, and per-subsystem VRAM allocations (render targets, textures, buffers, BVH) into the log.",
                "LOG VRAM",
                Action::LogVideoMemory,
                true,
            );
            section_heading(ui, "CACHES & CAPTURE");
            tool_row(
                ui,
                state,
                &mut inspector,
                actions,
                "tool.pipelines",
                "Save pipeline library",
                "Flushes all newly compiled D3D12 host pipelines to disk immediately so they are ready on the next launch even if the process exits unexpectedly.",
                "SAVE CACHE",
                Action::SavePipelines,
                true,
            );
            if cfg!(feature = "diagnostics") {
                tool_row(
                    ui,
                    state,
                    &mut inspector,
                    actions,
                    "tool.record",
                    "Record a frame",
                    "Captures a single frame's command stream and render targets into the folder specified by VICTORY_RECORD for offline inspection.",
                    "CAPTURE",
                    Action::Record,
                    record_enabled,
                );
            }
            inspector
        },
        |ui, state, inspector| {
            render_inspector(ui, &inspector);
            if let Some((text, at)) = &state.note
                && now - at < 4.5
            {
                ui.add_space(14.0);
                note(ui, text, TEAL);
            }
        },
    );
}

/// What the menu calls a quality level of the title's, and what its values
/// mean where that is known.
fn knob_label(name: &str) -> &'static str {
    match name {
        "ambientLightingQuality" => "Ambient lighting",
        "directionalShadowQuality" => "Sun shadows",
        "globalIlluminationQuality" => "Global illumination",
        "hairQuality" => "Hair",
        "lightingQuality" => "Lighting",
        "localShadowQuality" => "Local light shadows",
        "mirrorQuality" => "Mirrors",
        "particleQuality" => "Particles",
        "reflectionQuality" => "Reflections",
        "tessellation" => "Tessellation",
        "textureQuality" => "Textures",
        "volumetricsQuality" => "Volumetrics",
        "waterQuality" => "Water",
        "decalQuality" => "Decals",
        "particleLightingQuality" => "Particle lighting",
        "scatteringVolumeQuality" => "Light scattering",
        "terrainQuality" => "Terrain",
        "terrainShadowQuality" => "Terrain shadows",
        "treeQuality" => "Trees",
        "imposterQuality" => "Far trees",
        "volumetricsLightingQuality" => "Volumetric lighting",
        "waterLightingQuality" => "Water lighting",
        "waterReflectionQuality" => "Water reflections",
        "waterRefractionQuality" => "Water refraction",
        "waterSimulationQuality" => "Water simulation",
        "waterTessellationQuality" => "Water tessellation",
        _ => "",
    }
}

fn knob_description(name: &str) -> &'static str {
    match name {
        "directionalShadowQuality" => "Controls the cascade resolution of sunlight shadows across the city and terrain. Lowering this saves significant GPU shadow-pass time.",
        "localShadowQuality" => "Controls the shadow map tile resolution for headlights, streetlamps, and indoor point/spot lights.",
        "globalIlluminationQuality" => "Controls bounce-lighting fidelity across interiors and streets. High GPU cost in dense urban areas.",
        "ambientLightingQuality" => "Controls ambient sky and bounce fill quality across world geometry.",
        "reflectionQuality" => "Controls reflection resolution and update fidelity on glass, water, and vehicles.",
        "textureQuality" => "Controls streaming mip bias and surface detail resolution. Directly affects VRAM usage and streaming pressure.",
        "volumetricsQuality" => "Controls volumetric fog, clouds, and atmospheric light shafts.",
        "treeQuality" => "Controls near-field foliage density, branches, and leaf geometry detail.",
        "imposterQuality" => "Controls distant tree and foliage billboard quality.",
        "waterQuality" => "Controls ocean and water surface shading and detail.",
        _ => "Adjusts this in-game graphics quality tier. Stage one or more changes, then press APPLY below to trigger a live settings rebuild.",
    }
}

/// The text of value `v` of a level.
pub(crate) fn knob_value(name: &str, v: u32) -> String {
    match (name, v) {
        ("directionalShadowQuality", 0) => "1536 px cascades".to_owned(),
        ("directionalShadowQuality", 1) => "1280 px cascades".to_owned(),
        ("directionalShadowQuality", 2) => "2048 px cascades".to_owned(),
        ("directionalShadowQuality", 3) => "4096 px cascades".to_owned(),
        ("localShadowQuality", 0) => "384 px tiles".to_owned(),
        ("localShadowQuality", 1 | 2) => format!("512 px tiles ({v})"),
        ("localShadowQuality", 3) => "1024 px tiles".to_owned(),
        _ => format!("Level {v}"),
    }
}

/// Short display label inside the compact inline stepper.
fn knob_short_value(name: &str, v: u32) -> String {
    match (name, v) {
        ("directionalShadowQuality", 0) => "1536 px".to_owned(),
        ("directionalShadowQuality", 1) => "1280 px".to_owned(),
        ("directionalShadowQuality", 2) => "2048 px".to_owned(),
        ("directionalShadowQuality", 3) => "4096 px".to_owned(),
        ("localShadowQuality", 0) => "384 px".to_owned(),
        ("localShadowQuality", 1 | 2) => format!("512 px ({v})"),
        ("localShadowQuality", 3) => "1024 px".to_owned(),
        _ => format!("Level {v}"),
    }
}

/// The values offered for a level: up to 3 (the values seen and decoded
/// stay within it), or up to what it holds or held.
fn knob_choices(k: &TitleKnob) -> std::ops::RangeInclusive<u32> {
    0..=k.max.min(3).max(k.value).max(k.start)
}

fn title_tab(ui: &mut egui::Ui, state: &mut MenuState, body_h: f32) {
    let settings = super::feed::title_settings();
    let active_upscaler = super::upscaler().unwrap_or_else(|| "Game native".to_owned());
    let (fg_line, fg_live) = crate::framegen::status_line();

    let (profile, version) = state
        .fsr_next
        .get_or_insert_with(|| fsr_next(super::saved("fsr_profile").as_deref(), super::saved("fsr_version").as_deref()))
        .clone();
    let mut picked = (profile.clone(), version.clone());

    split_settings_view(
        ui,
        state,
        Tab::Title,
        body_h,
        |ui, state| {
            let mut inspector = InspectorInfo::default();
            section_heading(ui, "UPSCALING & FRAME GENERATION");
            if let Some(e) = crate::live::entries().iter().find(|e| e.group == "Frame generation") {
                entry_row(ui, state, e, &mut inspector);
            }

            // PC FSR Profile inline stepper.
            let prof_idx = FSR_PROFILES.iter().position(|(k, _)| *k == picked.0).unwrap_or(0);
            let prof_highlighted = setting_row(ui, state, "fsr.profile", "PC FSR upscaler", picked.0 != "off", |ui, on_light| {
                let idx_lbl = format!("{} / {}", prof_idx + 1, FSR_PROFILES.len());
                let delta = gta_stepper(ui, FSR_PROFILES[prof_idx].1, Some(&idx_lbl), on_light, false, true);
                if delta != 0 {
                    let next = (prof_idx as i32 + delta).rem_euclid(FSR_PROFILES.len() as i32) as usize;
                    picked.0 = FSR_PROFILES[next].0.to_owned();
                }
            });
            if prof_highlighted {
                inspector = InspectorInfo {
                    title: "PC FSR Upscaler".to_owned(),
                    body: "Replaces the console upscaler with AMD FidelityFX PC upscaling (3840×2160 output). Saved for the next launch unless overridden by command-line flags.".to_owned(),
                    meta: vec![
                        ("Active now".to_owned(), active_upscaler.clone(), TEXT),
                        ("Next launch".to_owned(), FSR_PROFILES[prof_idx].1.to_owned(), ROSE),
                        ("Variables".to_owned(), "VICTORY_FSR_4K, VICTORY_FSR_VERSION".to_owned(), DIM),
                    ],
                    reset_entry: None,
                };
            }

            // PC FSR Version inline stepper.
            let ver_idx = FSR_VERSIONS.iter().position(|(k, _)| *k == picked.1).unwrap_or(0);
            let ver_highlighted = setting_row(ui, state, "fsr.version", "FSR version", false, |ui, on_light| {
                let idx_lbl = format!("{} / {}", ver_idx + 1, FSR_VERSIONS.len());
                let delta = gta_stepper(ui, FSR_VERSIONS[ver_idx].1, Some(&idx_lbl), on_light, false, true);
                if delta != 0 {
                    let next = (ver_idx as i32 + delta).rem_euclid(FSR_VERSIONS.len() as i32) as usize;
                    picked.1 = FSR_VERSIONS[next].0.to_owned();
                }
            });
            if ver_highlighted {
                inspector = InspectorInfo {
                    title: "FSR Version".to_owned(),
                    body: "FSR 3.1, or FSR 4 where the graphics card has it. Changes at once in a run with the PC upscaler; a short hitch while it is made.".to_owned(),
                    meta: vec![
                        ("Selected".to_owned(), FSR_VERSIONS[ver_idx].1.to_owned(), TEXT),
                        ("Variable".to_owned(), "VICTORY_FSR_VERSION".to_owned(), DIM),
                    ],
                    reset_entry: None,
                };
            }

            section_heading(ui, "GRAPHICS QUALITY");
            let Some(settings) = settings.as_ref() else {
                ui.add_space(6.0);
                ui.label(RichText::new("Waiting for the game to publish its graphics settings...").size(12.0).color(FAINT));
                return inspector;
            };
            let editable = settings.edit.is_ok();
            if let Err(why) = &settings.edit {
                note(ui, why, AMBER);
                ui.add_space(4.0);
            }
            for k in &settings.knobs {
                let chosen = state.title_edits.iter().find(|(n, _)| *n == k.name).map_or(k.value, |e| e.1);
                let edited = chosen != k.value;
                let nice = knob_label(k.name);
                let display = if nice.is_empty() { k.name } else { nice };
                let choices: Vec<u32> = knob_choices(k).collect();
                let pos = choices.iter().position(|&v| v == chosen).unwrap_or(0);
                let idx_text = format!("{} / {}", pos + 1, choices.len());
                let short = knob_short_value(k.name, chosen);
                let mut next_pick = chosen;

                let highlighted = setting_row(ui, state, k.name, display, edited || k.value != k.start, |ui, on_light| {
                    let delta = gta_stepper(ui, &short, Some(&idx_text), on_light, edited, editable);
                    if delta != 0 && !choices.is_empty() {
                        let next_idx = (pos as i32 + delta).rem_euclid(choices.len() as i32) as usize;
                        next_pick = choices[next_idx];
                    }
                });
                if next_pick != chosen {
                    state.title_edits.retain(|(n, _)| *n != k.name);
                    if next_pick != k.value {
                        state.title_edits.push((k.name, next_pick));
                    }
                }
                if highlighted {
                    let mut meta = vec![
                        ("Live value".to_owned(), knob_value(k.name, k.value), TEXT),
                        ("At launch".to_owned(), knob_value(k.name, k.start), DIM),
                        ("Engine key".to_owned(), k.name.to_owned(), FAINT),
                    ];
                    if edited {
                        meta.insert(0, ("Pending".to_owned(), knob_value(k.name, chosen), ROSE_BRIGHT));
                    }
                    inspector = InspectorInfo {
                        title: display.to_owned(),
                        body: knob_description(k.name).to_owned(),
                        meta,
                        reset_entry: None,
                    };
                }
            }
            inspector
        },
        |ui, _state, inspector| {
            render_inspector(ui, &inspector);

            ui.add_space(16.0);
            ui.label(RichText::new("SESSION STATUS").size(12.0).strong().color(ROSE));
            ui.add_space(2.0);
            hairline(ui);
            ui.add_space(4.0);
            kv(ui, "Active upscaler", active_upscaler.clone(), TEXT);
            kv(ui, "Frame generation", if fg_live { "Available" } else { "Inactive" }, if fg_live { TEAL } else { DIM });
            if !fg_live {
                ui.label(RichText::new(&fg_line).size(11.0).color(FAINT));
            }
            if let Some(s) = settings.as_ref() {
                kv(ui, "Quality knobs", format!("{} ({:.0} s ago)", s.knobs.len(), s.at.elapsed().as_secs_f32()), DIM);
                if let Some((outcome, what, at)) = &s.done {
                    use super::feed::Outcome;
                    let age = at.elapsed().as_secs_f32();
                    match outcome {
                        Outcome::Waiting => {
                            ui.add_space(4.0);
                            note(ui, &format!("{what} ({age:.0} s)"), AMBER);
                        }
                        Outcome::Refused => {
                            ui.add_space(4.0);
                            note(ui, what, BAD);
                        }
                        Outcome::Applied if age < 20.0 => {
                            ui.add_space(4.0);
                            note(ui, what, TEAL);
                        }
                        Outcome::Applied => {}
                    }
                }
            }

            for (name, age, rows) in super::feed::sections() {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name.to_ascii_uppercase()).size(11.5).strong().color(ROSE));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("{age:.0} s ago")).size(10.5).color(FAINT));
                    });
                });
                hairline(ui);
                for (k, v) in &rows {
                    kv(ui, k, v.clone(), TEXT);
                }
            }
        },
    );

    if picked != (profile, version.clone()) {
        super::save("fsr_profile", &picked.0);
        super::save("fsr_version", &picked.1);
        if picked.1 != version {
            super::choose_fsr_version(&picked.1);
        }
        tracing::info!("menu: FSR for the next start = {} (version {})", picked.0, picked.1);
        state.fsr_next = Some(picked);
    }
}

/// What each cheat does, shown in the right-hand inspector.
fn cheat_description(cheat: super::feed::Cheat) -> &'static str {
    use super::feed::Cheat;
    match cheat {
        Cheat::Heal => "Refills the player's health to full using the game's native refill routine on the next simulation tick.",
        Cheat::ClearWanted => "Clears all active wanted stars immediately.",
        Cheat::WantedUp => "Raises the current wanted level by one star.",
        Cheat::WantedDown => "Lowers the current wanted level by one star.",
        Cheat::RepairVehicle => "Restores the current vehicle's body and engine health.",
        Cheat::NextWeather => "Advances the world to the next weather state.",
        Cheat::SetHour(_) => "Skips the in-game clock forward to the chosen time of day.",
        Cheat::SpawnVehicle(_) => "Spawns a dormant cheat vehicle roughly 10 m ahead of the player.",
        Cheat::AddCash => "Grants ~$100,000 through the game's reward transaction.",
        Cheat::GodMode(_) => "Continuously refills health every update tick. Instant-kill hits can still kill the player.",
    }
}

/// The hours the time-of-day buttons offer.
const CHEAT_HOURS: [(u8, &str); 4] = [(6, "06:00"), (12, "12:00"), (19, "19:00"), (0, "00:00")];

fn cheats_tab(ui: &mut egui::Ui, state: &mut MenuState, body_h: f32) {
    use super::feed::{Cheat, Outcome};
    let cheats = super::feed::cheats();
    let Some(each) = cheats.each.as_ref() else {
        note(
            ui,
            "Verifying game code once loaded: each cheat is enabled only if its native game function matches.",
            AMBER,
        );
        return;
    };

    let allowed_of = |c: Cheat| each.iter().find(|e| e.0 == c).map_or(Err("Not checked.".to_owned()), |e| e.1.clone());

    let cheat_row = |ui: &mut egui::Ui,
                     state: &mut MenuState,
                     inspector: &mut InspectorInfo,
                     focused_cheat: &mut Option<Cheat>,
                     key: &str,
                     c: Cheat,
                     btn: &str| {
        let allowed = allowed_of(c);
        let highlighted = setting_row(ui, state, key, c.label(), false, |ui, on_light| {
            let enabled = allowed.is_ok();
            let fg = if !enabled { FAINT } else if on_light { INK_DARK } else { TEXT };
            let fill = if !enabled { Color32::TRANSPARENT } else if on_light { rgba(24, 16, 32, 28) } else { white_alpha(26) };
            let stroke = Stroke::new(1.0f32, if on_light { rgba(24, 16, 32, 95) } else { white_alpha(64) });
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new(RichText::new(btn).size(11.0).strong().color(fg))
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(2.0)
                        .min_size(vec2(72.0, 22.0)),
                )
                .clicked()
            {
                super::feed::request_cheat(c);
            }
        });
        if highlighted {
            *focused_cheat = Some(c);
            *inspector = InspectorInfo {
                title: c.label().to_owned(),
                body: cheat_description(c).to_owned(),
                meta: vec![(
                    "Status".to_owned(),
                    if allowed.is_ok() { "Verified".to_owned() } else { "Unavailable".to_owned() },
                    if allowed.is_ok() { TEAL } else { BAD },
                )],
                reset_entry: None,
            };
        }
    };

    split_settings_view(
        ui,
        state,
        Tab::Cheats,
        body_h,
        |ui, state| {
            let mut inspector = InspectorInfo::default();
            let mut focused_cheat: Option<Cheat> = None;
            section_heading(ui, "PLAYER");
            let god_allowed = allowed_of(Cheat::GodMode(false));
            let mut god = super::feed::god_mode();
            let god_hl = setting_row(ui, state, "cheat.god", Cheat::GodMode(false).label(), god, |ui, on_light| {
                let fg = if on_light { INK_DARK } else { TEXT };
                ui.add_enabled_ui(god_allowed.is_ok(), |ui| {
                    if gta_toggle(ui, &mut god, on_light).changed() {
                        super::feed::request_cheat(Cheat::GodMode(god));
                    }
                    ui.label(RichText::new(if god { "On" } else { "Off" }).size(12.5).color(fg));
                });
            });
            if god_hl {
                focused_cheat = Some(Cheat::GodMode(false));
                inspector = InspectorInfo {
                    title: Cheat::GodMode(false).label().to_owned(),
                    body: cheat_description(Cheat::GodMode(false)).to_owned(),
                    meta: vec![("Status".to_owned(), if god_allowed.is_ok() { "Verified" } else { "Unavailable" }.to_owned(), if god_allowed.is_ok() { TEAL } else { BAD })],
                    reset_entry: None,
                };
            }
            cheat_row(ui, state, &mut inspector, &mut focused_cheat, "cheat.heal", Cheat::Heal, "HEAL");
            cheat_row(ui, state, &mut inspector, &mut focused_cheat, "cheat.cash", Cheat::AddCash, "+$100K");

            section_heading(ui, "WANTED LEVEL");
            cheat_row(ui, state, &mut inspector, &mut focused_cheat, "cheat.clear_wanted", Cheat::ClearWanted, "CLEAR");
            cheat_row(ui, state, &mut inspector, &mut focused_cheat, "cheat.wanted_up", Cheat::WantedUp, "+1 STAR");
            cheat_row(ui, state, &mut inspector, &mut focused_cheat, "cheat.wanted_down", Cheat::WantedDown, "-1 STAR");

            section_heading(ui, "WORLD & VEHICLE");
            cheat_row(ui, state, &mut inspector, &mut focused_cheat, "cheat.repair", Cheat::RepairVehicle, "REPAIR");
            cheat_row(ui, state, &mut inspector, &mut focused_cheat, "cheat.weather", Cheat::NextWeather, "NEXT");

            let time_allowed = allowed_of(Cheat::SetHour(0));
            let time_hl = setting_row(ui, state, "cheat.time", "Time of day", false, |ui, _| {
                for (hour, text) in CHEAT_HOURS.into_iter().rev() {
                    if gta_chip(ui, text, false, time_allowed.is_ok()).clicked() {
                        super::feed::request_cheat(Cheat::SetHour(hour));
                    }
                }
            });
            if time_hl {
                focused_cheat = Some(Cheat::SetHour(0));
                inspector = InspectorInfo {
                    title: "Time of Day".to_owned(),
                    body: cheat_description(Cheat::SetHour(0)).to_owned(),
                    meta: vec![],
                    reset_entry: None,
                };
            }

            section_heading(ui, "SPAWN VEHICLE");
            let spawn_allowed = allowed_of(Cheat::SpawnVehicle(0));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (i, (_, text)) in super::feed::CHEAT_VEHICLES.iter().enumerate() {
                    let resp = gta_chip(ui, text, false, spawn_allowed.is_ok());
                    if resp.hovered() {
                        state.selected_key = "cheat.spawn".to_owned();
                    }
                    if resp.clicked() {
                        super::feed::request_cheat(Cheat::SpawnVehicle(i as u8));
                    }
                }
            });
            if state.selected_key == "cheat.spawn" {
                focused_cheat = Some(Cheat::SpawnVehicle(0));
                inspector = InspectorInfo {
                    title: "Spawn Vehicle".to_owned(),
                    body: cheat_description(Cheat::SpawnVehicle(0)).to_owned(),
                    meta: vec![],
                    reset_entry: None,
                };
            }
            (inspector, focused_cheat)
        },
        |ui, _state, (inspector, focused_cheat)| {
            render_inspector(ui, &inspector);
            if let Some(c) = focused_cheat {
                if let Err(why) = allowed_of(c) {
                    ui.add_space(10.0);
                    note(ui, &why, BAD);
                }
                if let Some((_, outcome, what, at)) = cheats.done.iter().find(|d| d.0.kind() == c) {
                    let age = at.elapsed().as_secs_f32();
                    match outcome {
                        Outcome::Waiting => {
                            ui.add_space(10.0);
                            note(ui, &format!("{what} ({age:.0} s)"), AMBER);
                        }
                        Outcome::Refused if age < 60.0 => {
                            ui.add_space(10.0);
                            note(ui, what, BAD);
                        }
                        Outcome::Applied if age < 60.0 => {
                            ui.add_space(10.0);
                            note(ui, what, TEAL);
                        }
                        _ => {}
                    }
                }
            }
            ui.add_space(16.0);
            ui.label(RichText::new("Story mode only. Disable under Runtime → Overlay & Interface → Cheats tab.").size(11.0).color(FAINT));
        },
    );
}

/// Top header: `REVICTORY` title (with rose-pink `VI`), live telemetry chip,
/// and the iconic GTA VI horizontal uppercase tab strip with crisp white active tab.
fn top_header(ui: &mut egui::Ui, stats: &Stats, state: &mut MenuState, width: f32) {
    let shown: Vec<_> = shown_tabs().collect();
    if !shown.iter().any(|(t, _)| *t == state.tab) {
        state.tab = Tab::Stats;
    }

    // Q / E keyboard tab cycling when no text field is focused.
    if !wants_keyboard() {
        let prev = ui.input(|i| i.key_pressed(Key::Q));
        let next = ui.input(|i| i.key_pressed(Key::E));
        if (prev || next) && let Some(pos) = shown.iter().position(|(t, _)| *t == state.tab) {
            let delta = if next { 1i32 } else { -1 };
            let idx = (pos as i32 + delta).rem_euclid(shown.len() as i32) as usize;
            state.tab = shown[idx].0;
        }
    }

    egui::Frame::new()
        .fill(Color32::TRANSPARENT)
        .inner_margin(Margin { left: 22, right: 22, top: 16, bottom: 10 })
        .show(ui, |ui| {
            ui.set_width((width - 44.0).max(200.0));
            ui.spacing_mut().item_spacing.y = 10.0;

            // Row 1: Title + live FPS/VRAM status readout.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(RichText::new("RE").size(20.0).strong().color(Color32::WHITE));
                ui.label(RichText::new("VI").size(20.0).strong().color(ROSE_BRIGHT));
                ui.label(RichText::new("CTORY").size(20.0).strong().color(Color32::WHITE));
                ui.add_space(10.0);
                ui.label(RichText::new("SETTINGS").size(13.0).strong().color(DIM));

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    if let Some((used, budget)) = stats.vram_local {
                        let pct = used as f64 * 100.0 / budget.max(1) as f64;
                        let warn = crate::vram::warn_percent() as f64;
                        ui.label(
                            RichText::new(format!("{} {:.1} / {:.1}G", vram_label(), gib(used), gib(budget)))
                                .size(11.5)
                                .strong()
                                .color(share_color(pct, warn, 100.0)),
                        );
                    }
                    let (fps, _) = shown_rate(stats);
                    ui.label(RichText::new(format!("{:.1} ms", stats.frame_ms)).size(11.5).color(SUBTEXT));
                    ui.label(RichText::new(format!("{fps:.0} FPS")).size(12.5).strong().color(fps_color(fps)));
                });
            });

            // Row 2: Horizontal GTA VI uppercase tab strip with [Q] ... [E] caps.
            let pending_edits = state.title_edits.len();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                // [Q] previous tab button.
                let q_resp = egui::Frame::new()
                    .fill(Color32::WHITE)
                    .corner_radius(3.0)
                    .inner_margin(Margin::symmetric(6, 2))
                    .show(ui, |ui| {
                        ui.label(RichText::new("Q").size(10.5).strong().color(INK_DARK));
                    })
                    .response
                    .interact(Sense::click());
                if q_resp.clicked()
                    && let Some(pos) = shown.iter().position(|(t, _)| *t == state.tab)
                {
                    let idx = (pos as i32 - 1).rem_euclid(shown.len() as i32) as usize;
                    state.tab = shown[idx].0;
                }

                // Continuous translucent strip with crisp vertical dividers & solid white active tab.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for (i, (tab, name)) in shown.iter().enumerate() {
                        let selected = state.tab == *tab;
                        let label = if *tab == Tab::Title && pending_edits > 0 {
                            format!("{name} ({pending_edits})")
                        } else {
                            (*name).to_owned()
                        };
                        let text_w = label.len() as f32 * 7.2 + 24.0;
                        let (rect, resp) = ui.allocate_exact_size(vec2(text_w.max(76.0), 25.0), Sense::click());
                        if resp.clicked() {
                            state.tab = *tab;
                        }
                        let p = ui.painter();
                        if selected {
                            p.rect_filled(rect, 2.0, Color32::WHITE);
                        } else {
                            let fill = if resp.hovered() { white_alpha(44) } else { white_alpha(20) };
                            p.rect_filled(rect, 0.0, fill);
                            if i > 0 && shown[i - 1].0 != state.tab {
                                p.line_segment([pos2(rect.left(), rect.top() + 4.0), pos2(rect.left(), rect.bottom() - 4.0)], Stroke::new(1.0f32, white_alpha(55)));
                            }
                        }
                        p.text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            label,
                            FontId::proportional(11.5),
                            if selected { INK_DARK } else { TEXT },
                        );
                    }
                });

                // [E] next tab button.
                let e_resp = egui::Frame::new()
                    .fill(Color32::WHITE)
                    .corner_radius(3.0)
                    .inner_margin(Margin::symmetric(6, 2))
                    .show(ui, |ui| {
                        ui.label(RichText::new("E").size(10.5).strong().color(INK_DARK));
                    })
                    .response
                    .interact(Sense::click());
                if e_resp.clicked()
                    && let Some(pos) = shown.iter().position(|(t, _)| *t == state.tab)
                {
                    let idx = (pos + 1) % shown.len();
                    state.tab = shown[idx].0;
                }
            });
        });
}

/// Sticky bottom action & keycap legend bar (matching GTA VI's bottom-right bar).
fn bottom_bar(ui: &mut egui::Ui, state: &mut MenuState, width: f32, open: &mut bool) {
    hairline(ui);
    egui::Frame::new()
        .fill(FOOTER_BG)
        .corner_radius(CornerRadius { nw: 0, ne: 0, sw: 4, se: 4 })
        .inner_margin(Margin::symmetric(22, 9))
        .show(ui, |ui| {
            ui.set_width((width - 44.0).max(200.0));
            ui.horizontal(|ui| {
                // Left side: contextual status.
                match state.tab {
                    Tab::Title => {
                        let pending = state.title_edits.len();
                        if pending > 0 {
                            ui.label(
                                RichText::new(format!("{pending} PENDING CHANGE{}", if pending == 1 { "" } else { "S" }))
                                    .size(11.0)
                                    .strong()
                                    .color(ROSE_BRIGHT),
                            );
                        } else if let Some(s) = super::feed::title_settings() {
                            let status = match s.update {
                                (0, _) | (_, None) => "SETTINGS IDLE · QUEUED UNTIL ACTIVE".to_owned(),
                                (n, Some(ago)) if ago < 2.0 => format!("SETTINGS SYNC ACTIVE ({n})"),
                                (n, Some(ago)) => format!("LAST SYNC {ago:.0}S AGO ({n})"),
                            };
                            ui.label(RichText::new(status).size(10.5).color(DIM));
                        }
                    }
                    Tab::Lighting => {
                        ui.label(RichText::new("F6 / F7 AMBIENT  ·  F8 CREASES  ·  F9 RESET").size(10.5).color(DIM));
                    }
                    _ => {
                        ui.label(RichText::new("Q / E SWITCH TABS").size(10.5).color(FAINT));
                    }
                }

                // Right side: crisp GTA VI uppercase action legend.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    if legend_action(ui, "BACK", Some("ESC"), false, true).clicked() {
                        *open = false;
                    }

                    let hud_on = super::hud_shown();
                    if legend_action(ui, if hud_on { "HUD ON" } else { "HUD OFF" }, Some("F3"), false, true).clicked() {
                        super::toggle_hud();
                    }

                    if state.tab == Tab::Lighting
                        && legend_action(ui, "RESET LIGHTING", Some("F9"), false, true).clicked()
                    {
                        crate::ambient::reset();
                        tracing::info!("menu: lighting back to what the run started with");
                    }

                    if state.tab == Tab::Title {
                        let settings = super::feed::title_settings();
                        let editable = settings.as_ref().is_some_and(|s| s.edit.is_ok());
                        let waiting = settings.as_ref().is_some_and(|s| matches!(s.done, Some((super::feed::Outcome::Waiting, _, _))));
                        let changed_from_launch: Vec<(&'static str, u32)> = settings
                            .as_ref()
                            .map(|s| s.knobs.iter().filter(|k| k.value != k.start).map(|k| (k.name, k.start)).collect())
                            .unwrap_or_default();
                        let pending = state.title_edits.len();

                        let apply_lbl = if pending > 0 { format!("APPLY ({pending})") } else { "APPLY".to_owned() };
                        if legend_action(ui, &apply_lbl, None, editable && pending > 0, editable && pending > 0).clicked() {
                            super::feed::request_title_settings(std::mem::take(&mut state.title_edits));
                        }
                        if pending > 0 && legend_action(ui, "REVERT", None, false, true).clicked() {
                            state.title_edits.clear();
                        }
                        if editable
                            && waiting
                            && !super::feed::title_settings_forced()
                            && legend_action(ui, "FORCE APPLY", None, false, true).clicked()
                        {
                            super::feed::force_title_settings();
                        }
                        if editable
                            && !changed_from_launch.is_empty()
                            && legend_action(ui, "RESTORE ALL", None, false, true).clicked()
                        {
                            super::feed::request_title_settings(changed_from_launch);
                        }
                    }
                });
            });
        });
}

/// The menu's width in points.
pub(crate) const MENU_WIDTH: f32 = 980.0;
const MENU_HEIGHT: f32 = 648.0;

/// The menu; what it asks the presenter to do goes to `actions`. False once
/// closed by its button.
pub(crate) fn menu(ctx: &egui::Context, stats: &Stats, state: &mut MenuState, ambient_on: bool, actions: &mut Vec<Action>) -> bool {
    let mut open = true;
    let screen = ctx.content_rect();
    let margin = 24.0;
    let width = MENU_WIDTH.min((screen.width() - 2.0 * margin).max(600.0));
    let height = MENU_HEIGHT.min((screen.height() - 2.0 * margin).max(380.0));

    // Subtle dusk-violet scrim BEHIND the menu window (Order::Background) so
    // the menu's pure white active tab and rose-pink controls stay full-bright.
    ctx.layer_painter(egui::LayerId::new(egui::Order::Background, egui::Id::new("victory scrim")))
        .rect_filled(screen, 0.0, SCRIM);

    egui::Window::new("ReVIctory")
        .id(egui::Id::new("victory menu"))
        .title_bar(false)
        .resizable(false)
        .movable(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .fixed_size(vec2(width, height))
        .frame(egui::Frame::window(&ctx.style()).inner_margin(Margin::same(0)))
        .show(ctx, |ui| {
            let shell = ui.max_rect();
            // Paint the signature Vice-City dusk violet-to-plum atmospheric wash.
            quad_gradient(ui.painter(), shell, SHELL_TL, SHELL_TR, SHELL_BR, SHELL_BL);
            ui.painter().rect_stroke(shell, 4.0, Stroke::new(1.0f32, BORDER_CRISP), StrokeKind::Inside);

            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);

            // Top brand + horizontal GTA VI tab bar.
            top_header(ui, stats, state, width);
            hairline(ui);

            // Reset selected row when switching tabs so each tab highlights its first item.
            if state.selected_tab != state.tab {
                state.selected_tab = state.tab;
                state.selected_key.clear();
            }

            let header_used = (ui.cursor().top() - shell.top()).max(82.0);
            let footer_h = 44.0;
            let body_h = (height - header_used - footer_h).max(160.0);

            egui::Frame::new()
                .fill(Color32::TRANSPARENT)
                .inner_margin(Margin { left: 22, right: 22, top: 10, bottom: 8 })
                .show(ui, |ui| {
                    let inner_h = (body_h - 18.0).max(120.0);
                    ui.set_width((width - 44.0).max(200.0));
                    match state.tab {
                        Tab::Stats => {
                            let scrolled = egui::ScrollArea::vertical()
                                .id_salt("stats scroll")
                                .auto_shrink([false, false])
                                .min_scrolled_height(inner_h)
                                .max_height(inner_h)
                                .show(ui, |ui| {
                                    ui.set_width((width - 54.0).max(200.0));
                                    ui.spacing_mut().item_spacing = vec2(8.0, 9.0);
                                    stats_tab(ui, stats);
                                    ui.add_space(6.0);
                                });
                            state.content_height = scrolled.content_size.y;
                        }
                        Tab::Title => title_tab(ui, state, inner_h),
                        Tab::Lighting => lighting_tab(ui, state, ambient_on, inner_h),
                        Tab::Switches => switches_tab(ui, state, inner_h),
                        Tab::Diagnostics => diagnostics_tab(ui, actions, state, stats.now, inner_h),
                        Tab::Cheats => cheats_tab(ui, state, inner_h),
                    }
                });

            // Sticky bottom action & keycap legend bar.
            bottom_bar(ui, state, width, &mut open);
        });
    open
}

/// What the startup card says: from the first present until the title
/// draws its world (`host/panel.rs` decides when).
#[derive(Clone, Default, Debug)]
pub(crate) struct Startup {
    /// Seconds since the process began.
    pub(crate) elapsed: f32,
    /// Shaders found in the cache and translated, and how many a second
    /// became ready lately.
    pub(crate) shaders: (u64, u64),
    pub(crate) shaders_per_s: f64,
    /// Title pipelines started early, and how many the early list names.
    pub(crate) early: (u64, u64),
    /// Host pipelines made or loaded, those still being made, and those
    /// compiled afresh (not from a cache).
    pub(crate) pipelines_ready: u64,
    pub(crate) making: u64,
    pub(crate) compiled: u64,
    /// Bytes the title's DirectStorage reads delivered, and lately a second.
    pub(crate) data: u64,
    pub(crate) data_per_s: f64,
    /// Draws in the title's frames lately.
    pub(crate) draws: u64,
    /// 1 shown; down to 0 as it goes.
    pub(crate) opacity: f32,
}

/// The step the start is at, and its progress (0..1) where a total is known.
pub(crate) fn startup_step(s: &Startup) -> (String, Option<f32>) {
    let mb = |b: f64| b / 1e6;
    let pipelines_total = s.pipelines_ready + s.making;
    if s.making > 16 || (s.making > 0 && s.compiled > 0) {
        let progress = (pipelines_total > 0).then(|| s.pipelines_ready as f32 / pipelines_total as f32);
        return (format!("Compiling pipelines: {} left", s.making), progress);
    }
    if s.shaders_per_s > 20.0 {
        let (hits, translated) = s.shaders;
        let progress = (s.early.1 > 0).then(|| (s.pipelines_ready as f32 / s.early.1 as f32).min(1.0));
        let text = if s.early.1 > 0 {
            format!("Preparing shaders: {} ready ({translated} translated) · pipelines {} of {}", hits + translated, s.pipelines_ready.min(s.early.1), s.early.1)
        } else {
            format!("Preparing shaders: {} ready ({translated} translated)", hits + translated)
        };
        return (text, progress);
    }
    if s.data_per_s > 1e6 {
        return (format!("The game is loading its data: {:.0} MB read, {:.0} MB/s", mb(s.data as f64), mb(s.data_per_s)), None);
    }
    if s.elapsed < 1.5 && s.draws == 0 && s.shaders == (0, 0) {
        return ("Starting the GPU".to_owned(), None);
    }
    if s.shaders == (0, 0) && s.pipelines_ready == 0 {
        return ("Loading the pipeline cache".to_owned(), None);
    }
    ("The game is starting".to_owned(), None)
}

/// A line on the caches: warm, or a first start that takes long.
pub(crate) fn startup_caches(s: &Startup) -> (&'static str, Color32) {
    if s.shaders.1 > 64 || s.compiled > 32 {
        ("First start or a new translator: shaders and pipelines are being made, this can take a few minutes.", AMBER)
    } else if s.shaders.0 > 0 || s.pipelines_ready > 0 {
        ("Caches warm: shaders and pipelines from earlier runs.", TEAL)
    } else {
        ("Reading the caches.", DIM)
    }
}

/// The startup card, small, in the top right corner.
pub(crate) fn startup_card(ctx: &egui::Context, s: &Startup) {
    let time = ctx.input(|i| i.time) as f32;
    egui::Area::new(egui::Id::new("victory startup"))
        .anchor(Align2::RIGHT_TOP, vec2(-20.0, 20.0))
        .interactable(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.multiply_opacity(s.opacity.clamp(0.0, 1.0));
            egui::Frame::new()
                .fill(HUD_BG)
                .stroke(Stroke::new(1.0f32, BORDER_CRISP))
                .corner_radius(5.0)
                .inner_margin(Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.set_width(300.0);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label(RichText::new("STARTING RE").size(12.0).strong().color(TEXT));
                        ui.label(RichText::new("VI").size(12.0).strong().color(ROSE_BRIGHT));
                        ui.label(RichText::new("CTORY").size(12.0).strong().color(TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let t = s.elapsed.max(0.0) as u32;
                            ui.label(RichText::new(format!("{}:{:02}", t / 60, t % 60)).size(11.5).color(DIM));
                        });
                    });
                    let (text, progress) = startup_step(s);
                    ui.label(RichText::new(text).size(11.5).color(TEXT));
                    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, 2.0, white_alpha(26));
                    match progress {
                        Some(done) => {
                            let fill = Rect::from_min_size(rect.min, vec2(rect.width() * done.clamp(0.0, 1.0), rect.height()));
                            if fill.width() >= 1.0 {
                                gradient(p, fill, ROSE_BRIGHT, ORANGE);
                            }
                        }
                        None => {
                            let width = rect.width() * 0.3;
                            let x = rect.left() - width + (time * 0.45).fract() * (rect.width() + width);
                            let band = Rect::from_min_max(pos2(x.max(rect.left()), rect.top()), pos2((x + width).min(rect.right()), rect.bottom()));
                            if band.width() >= 1.0 {
                                gradient(p, band, ROSE_BRIGHT.gamma_multiply(0.3), ORANGE);
                            }
                        }
                    }
                    let (hits, translated) = s.shaders;
                    ui.label(
                        RichText::new(format!(
                            "shaders {} · pipelines {} ready · data {:.1} GB read",
                            hits + translated,
                            s.pipelines_ready,
                            s.data as f64 / 1e9
                        ))
                        .size(10.0)
                        .color(FAINT),
                    );
                    let (caches, color) = startup_caches(s);
                    ui.label(RichText::new(caches).size(10.0).color(color));
                });
        });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A plausible frame's numbers for pictures of the overlay.
    pub(crate) fn sample_stats() -> Stats {
        let mut s = Stats {
            fps: 31.4,
            frame_ms: 31.8,
            p90_ms: 38.0,
            low1_fps: 17.0,
            max_ms: 81.0,
            card_busy: 88.0,
            card_ms: 28.0,
            submit_ms: 19.6,
            copies_ms: 1.4,
            textures_ms: 3.1,
            draws: 8903,
            size: (1920, 1080),
            gpu_name: "AMD Radeon RX 9070 XT".into(),
            cpu_name: "AMD Ryzen 7 9800X3D".into(),
            cpu_pct: 41.0,
            cores_pct: (0..16).map(|i| [62.0, 35.0, 91.0, 20.0, 48.0, 12.0, 70.0, 30.0][i % 8]).collect(),
            vram_local: Some((11_800 << 20, 13_400 << 20)),
            vram_reserved: Some(7_700 << 20),
            vram_dedicated: Some(16 << 30),
            vram_shared: Some(900 << 20),
            vram_parts: [2_900 << 20, 4_100 << 20, 1_300 << 20, 800 << 20],
            vram_other: Some(2_700 << 20),
            vram_others: None,
            commit: 33 << 30,
            ram_used: 41 << 30,
            ram_total: 64 << 30,
            commit_used: 52 << 30,
            commit_total: 80 << 30,
            translators: Some(Translators { calls: 61_000.0, ms: 14.2, lists: 23.0, abandoned: 0.1, late_lists: 0.4, late_ms: 1.3, latest_ms: 2.8 }),
            texture_queue: [4096, 12, 0, 3, 2],
            texture_uploads: (182_000, 31 << 30),
            pipelines_making: 2,
            pipelines: [412, 6_900, 1_200],
            pipeline_paths: [[6_900, 6_900 * 2_000, 15_000], [0, 0, 0], [380, 380 * 9_000, 140_000], [32, 32 * 700_000, 1_900_000]],
            shader_cache: (7_350, 12),
            interval_ms: Some(33.333),
            title_interval_ms: Some(33.333),
            now: 12.0,
            ..Default::default()
        };
        s.history.extend((0..360).map(|i| {
            let t = 2.0 + i as f32 * (10.0 / 360.0);
            let wobble = ((i as f32) * 0.37).sin() * 3.0 + ((i as f32) * 0.11).cos() * 2.0;
            let spike = if i % 97 == 40 { 45.0 } else if i % 53 == 7 { 18.0 } else { 0.0 };
            (t, 31.5 + wobble + spike)
        }));
        s
    }

    #[test]
    fn video_memory_keeps_budget_capacity_and_usage_distinct() {
        let lines = video_memory_lines(Some((17 << 30, 16 << 30)), Some(24 << 30), Some(1 << 29));
        assert_eq!(lines, ["17.0 of 16.0 GiB budget", "capacity 24.0 GiB · shared 0.5 GiB"]);
        assert_eq!(video_memory_lines(None, None, Some(0))[0], "N/A of N/A GiB budget");
    }

    #[test]
    fn the_start_says_its_step() {
        let mut s = Startup { elapsed: 0.5, ..Default::default() };
        assert_eq!(startup_step(&s), ("Starting the GPU".to_owned(), None));
        s.elapsed = 3.0;
        assert_eq!(startup_step(&s).0, "Loading the pipeline cache");
        s.shaders = (900, 4);
        s.shaders_per_s = 500.0;
        s.early = (3000, 4000);
        s.pipelines_ready = 1000;
        let (text, progress) = startup_step(&s);
        assert_eq!(text, "Preparing shaders: 904 ready (4 translated) · pipelines 1000 of 4000");
        assert_eq!(progress, Some(0.25));
        s.making = 300;
        s.compiled = 5;
        assert_eq!(startup_step(&s), ("Compiling pipelines: 300 left".to_owned(), Some(1000.0 / 1300.0)));
        s.making = 0;
        s.shaders_per_s = 0.0;
        s.data = 2_000_000_000;
        s.data_per_s = 300e6;
        assert_eq!(startup_step(&s), ("The game is loading its data: 2000 MB read, 300 MB/s".to_owned(), None));
        assert_eq!(startup_caches(&s).1, TEAL);
        s.shaders.1 = 2000;
        assert_eq!(startup_caches(&s).1, AMBER);
    }

    #[test]
    fn levels_are_named() {
        assert_eq!(knob_value("directionalShadowQuality", 3), "4096 px cascades");
        assert_eq!(knob_value("treeQuality", 2), "Level 2");
        assert_eq!(knob_label("imposterQuality"), "Far trees");
        let k = TitleKnob { name: "treeQuality", value: 5, start: 0, max: 7 };
        assert_eq!(knob_choices(&k), 0..=5);
        let k = TitleKnob { name: "treeQuality", value: 0, start: 1, max: 7 };
        assert_eq!(knob_choices(&k), 0..=3);
    }

    /// The HUD and every tab of the menu are built without a panic.
    #[test]
    fn every_tab_builds() {
        let ctx = egui::Context::default();
        apply_style(&ctx);
        let stats = sample_stats();
        let mut state = MenuState::default();
        for (tab, _) in TABS {
            state.tab = tab;
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))),
                    ..Default::default()
                };
                let out = ctx.run(input, |ctx| {
                    hud(ctx, &stats);
                    let mut actions = Vec::new();
                    assert!(menu(ctx, &stats, &mut state, false, &mut actions));
                });
                assert!(!out.shapes.is_empty());
            }
        }
        // The Cheats tab (shown only with VICTORY_CHEATS, a switch another
        // test changes: built here directly).
        let out = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| cheats_tab(ui, &mut state, 400.0));
        });
        assert!(!out.shapes.is_empty());
        // The HUD with frame generation's rates.
        let mut stats = stats;
        stats.generation = Some(Generation { presented_fps: 118.0, real_fps: 60.0, measured: true, share: 1.0, hudless: 1.0 });
        let out = ctx.run(egui::RawInput::default(), |ctx| hud(ctx, &stats));
        assert!(!out.shapes.is_empty());
    }

    /// Generating, the big number is the presented frames and the game's
    /// are said under it; not generating, the game's as before.
    #[test]
    fn the_fps_shown_follows_frame_generation() {
        let mut s = sample_stats();
        assert_eq!(shown_rate(&s), (s.fps, None));
        s.generation = Some(Generation { presented_fps: 118.0, real_fps: 60.0, measured: true, share: 1.0, hudless: 1.0 });
        assert_eq!(shown_rate(&s), (118.0, Some("real 60".to_owned())));
        s.generation = Some(Generation { presented_fps: 90.0, real_fps: 60.0, measured: false, share: 0.5, hudless: 0.0 });
        assert_eq!(shown_rate(&s), (90.0, Some("real 60 · est.".to_owned())));
        // Its swap chain, generation switched off.
        s.generation = Some(Generation { presented_fps: 60.0, real_fps: 60.0, measured: true, share: 0.0, hudless: 0.0 });
        assert_eq!(shown_rate(&s), (s.fps, None));
    }

    #[test]
    fn the_next_starts_fsr_choice_reads_back_with_defaults() {
        assert_eq!(fsr_next(None, None), ("off".to_owned(), "3".to_owned()));
        assert_eq!(fsr_next(Some("balanced"), Some("4")), ("balanced".to_owned(), "4".to_owned()));
        assert_eq!(fsr_next(Some(" performance "), Some("5")), ("performance".to_owned(), "3".to_owned()));
        assert_eq!(fsr_next(Some("ultra"), None), ("off".to_owned(), "3".to_owned()));
    }
}
