//! The launcher's window, drawn by us (GDI+ for artwork, translucent dusk-plum
//! layers, and vector shapes; GDI for ClearType text). Styled after GTA VI's
//! native Settings & Pause UI over the Vice City waterfront illustration, with
//! the GTA VI-styled ReVIctory emblem centered on Home and a persistent bottom
//! launch dock with Play on the right.

use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::Result;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::EM_SETCUEBANNER;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OPENFILENAMEW,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, GetDpiForSystem, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, ReleaseCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::Shell::SHCreateMemStream;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::choices::{
    CAPS, Choices, INPLACE_MODES, PROFILES, THREAD_PROFILES, extra, logical_cpus, thread_counts, threads_for,
};
use super::{
    BUSY, CANCELLED_CODE, CacheHealth, Job, Progress, TITLE, cancel, fmt_num, home, keep, kept, probe_cache, start, wide,
};

/// A job is over: its exit code, and what it was.
pub(super) const DONE: u32 = WM_APP + 1;
const MOUSE_LEAVE: u32 = 0x2a3;
const EXE: i32 = 100;
const EXTRA: i32 = 101;

const WIDTH: i32 = 1152;
const HEIGHT: i32 = 648;
const TOP_H: i32 = 52;
const BOTTOM_Y: i32 = 560;
const BOTTOM_H: i32 = HEIGHT - BOTTOM_Y;

// No pictures are embedded: ReVIctory's launcher carried a background in the
// title's style and an emblem on the title's logo, which this repository's
// asset policy keeps out (`docs/asset-policy.md`). The home page shows the
// name as text on a plain backdrop instead.

// GTA VI dusk violet-plum palette (matched to the in-game F1 overlay & GTA VI menus).
// 0xRRGGBB for GDI text; 0xAARRGGBB for GDI+ alpha-blended fills & gradients.
const NIGHT_RGB: u32 = 0x161022;
const FIELD_RGB: u32 = 0x231736;
const INK: u32 = 0xf6f2fa;
const SUBTEXT: u32 = 0xd0c4de;
const DIM: u32 = 0xb0a2c2;
const FAINT: u32 = 0x8b7ca1;
const INK_DARK: u32 = 0x181020;

const ROSE: u32 = 0xf68ab2;
const ROSE_TOGGLE: u32 = 0xf898b6;
const ROSE_BRIGHT: u32 = 0xff72a8;
const ROSE_HOT: u32 = 0xff8bbd;
const ORANGE: u32 = 0xff9e5c;
const ORANGE_HOT: u32 = 0xffb77d;
const TEAL: u32 = 0x44daca;
const AMBER: u32 = 0xffc660;
const CLOSE_HOT: u32 = 0xd9385e;

const TOP_BAR_ARGB: u32 = 0xd8171124;
const BOTTOM_BAR_ARGB: u32 = 0xe8140d20;
const SHELL_TOP_ARGB: u32 = 0xe02c1840;
const SHELL_BOT_ARGB: u32 = 0xde642c60;
const HAIRLINE_ARGB: u32 = 0x2cffffff;
const HAIRLINE_SOFT_ARGB: u32 = 0x1effffff;
const BORDER_CRISP_ARGB: u32 = 0x44ffffff;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Home,
    Graphics,
    Performance,
    Tools,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::Home, Tab::Graphics, Tab::Performance, Tab::Tools];

    fn prev(self) -> Tab {
        let i = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(i + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    fn next(self) -> Tab {
        let i = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Global,
    Tab(Tab),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum What {
    // Top bar & window controls
    TabHome,
    TabGraphics,
    TabPerformance,
    TabTools,
    Minimize,
    Close,
    // Home screen
    HomeSummary,
    // Graphics tab
    Fsr,
    FsrVersion,
    Framegen,
    FramegenVersion,
    Cap,
    Console,
    Borderless,
    RayTracing,
    // Performance tab
    Fast,
    Stream,
    Soft,
    Log,
    GpuOpt,
    Inplace,
    Threads,
    Safe,
    Defaults,
    // Game & Tools tab
    Browse,
    Prepare,
    SkipIntro,
    Shaders,
    Warm,
    WarmAll,
    ToolsLogs,
    // Bottom launch dock
    StatusArea,
    Play,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tab,
    WinBtn,
    HomePill,
    /// A GTA VI flat row with `< Value >` stepping.
    Step,
    /// A GTA VI flat row with a rose-pink pill switch.
    Switch,
    Button,
    BottomLink,
}

struct Widget {
    what: What,
    scope: Scope,
    kind: Kind,
    label: &'static str,
    help: &'static str,
    at: [i32; 4],
}

const fn row(what: What, tab: Tab, kind: Kind, label: &'static str, y: i32, help: &'static str) -> Widget {
    Widget { what, scope: Scope::Tab(tab), kind, label, help, at: [42, y, 640, 40] }
}

const fn perf_row(what: What, kind: Kind, label: &'static str, y: i32, help: &'static str) -> Widget {
    Widget { what, scope: Scope::Tab(Tab::Performance), kind, label, help, at: [42, y, 640, 36] }
}

const fn button(what: What, scope: Scope, label: &'static str, at: [i32; 4], help: &'static str) -> Widget {
    Widget { what, scope, kind: Kind::Button, label, help, at }
}

const WIDGETS: [Widget; 33] = [
    // --- Global top bar ---
    Widget { what: What::TabHome, scope: Scope::Global, kind: Kind::Tab, label: "HOME", help: "Launcher home screen.", at: [331, 12, 96, 28] },
    Widget { what: What::TabGraphics, scope: Scope::Global, kind: Kind::Tab, label: "GRAPHICS", help: "Upscaling, frame generation, frame cap, and display options.", at: [429, 12, 116, 28] },
    Widget { what: What::TabPerformance, scope: Scope::Global, kind: Kind::Tab, label: "PERFORMANCE", help: "Renderer optimizations, presets, and launch overrides.", at: [547, 12, 136, 28] },
    Widget { what: What::TabTools, scope: Scope::Global, kind: Kind::Tab, label: "GAME & TOOLS", help: "Game executable location, shader translation, and pipeline warming.", at: [685, 12, 136, 28] },
    Widget { what: What::Minimize, scope: Scope::Global, kind: Kind::WinBtn, label: "\u{2014}", help: "Minimize launcher.", at: [1068, 12, 34, 28] },
    Widget { what: What::Close, scope: Scope::Global, kind: Kind::WinBtn, label: "\u{2715}", help: "Save settings and close launcher.", at: [1106, 12, 34, 28] },
    // --- Home tab ---
    Widget { what: What::HomeSummary, scope: Scope::Tab(Tab::Home), kind: Kind::HomePill, label: "Profile", help: "Click to configure Graphics and Performance settings.", at: [266, 456, 620, 40] },
    // --- Graphics tab ---
    row(What::Fsr, Tab::Graphics, Kind::Step, "Upscaler", 104, "AMD's PC upscaler in place of the game's own. Lower profiles free up the graphics card, not the processor."),
    row(What::FsrVersion, Tab::Graphics, Kind::Step, "FSR version", 146, "FSR 4 where the graphics card has it, or FSR 3.1. Can also be changed in game (F1)."),
    row(What::Framegen, Tab::Graphics, Kind::Switch, "Frame generation", 188, "A frame made between each two of the game's. Needs the FSR upscaler. Can be switched in game (F1)."),
    row(What::FramegenVersion, Tab::Graphics, Kind::Step, "Generated by", 230, "FSR 4's frame generation ghosts less; FSR 3.1's is there for cards without it."),
    row(What::Cap, Tab::Graphics, Kind::Step, "Frame cap", 320, "The game's frame rate. Can be changed in game (F1), and is kept."),
    row(What::Console, Tab::Graphics, Kind::Step, "Console", 362, "The console the game believes it runs on: it picks its resolution and memory by it."),
    row(What::Borderless, Tab::Graphics, Kind::Switch, "Borderless full screen", 404, "The picture over the whole screen, without a window frame."),
    row(What::RayTracing, Tab::Graphics, Kind::Switch, "Ray-traced lighting", 446, "The game's own ray-traced indirect light: better lit interiors, about a third slower."),
    // --- Performance tab ---
    perf_row(What::Fast, Kind::Switch, "Fast renderer", 90, "The renderer settings measured to save time. Recommended."),
    perf_row(What::Stream, Kind::Switch, "Larger streaming limits", 128, "The game's streaming limits raised from the console's. Recommended."),
    perf_row(What::Soft, Kind::Switch, "Software page table", 166, "Streams through a page table of ours: no freezes while driving. Recommended."),
    perf_row(What::Log, Kind::Switch, "Write a log", 204, "A log of each run in the logs folder."),
    perf_row(What::GpuOpt, Kind::Switch, "Extra GPU optimizations", 242, "Enables submission-time prep (full), aggressive barrier joining, enhanced target barriers, 256 KiB VRAM buffer placement, and fast legacy-mul shaders (requires Translate + Warm Used)."),
    perf_row(What::Inplace, Kind::Step, "In-place memory", 280, "Exposes title RAM directly to the GPU (ID3D12Device13) instead of shadow-copying it. Pins up to 4 GiB of RAM up front; no shader rebuild needed."),
    perf_row(What::Threads, Kind::Step, "Worker threads", 318, "Command-list translator (thin) and host-copy refresh (wide) threads. Auto scales to your CPU core count."),
    button(What::Safe, Scope::Tab(Tab::Performance), "SAFE SETTINGS", [42, 392, 312, 36], "Turns the newer, faster ways off: the first thing to try when something is wrong."),
    button(What::Defaults, Scope::Tab(Tab::Performance), "RESTORE DEFAULTS", [370, 392, 312, 36], "Everything as it is recommended. The game's place stays."),
    // --- Game & Tools tab ---
    button(What::Browse, Scope::Tab(Tab::Tools), "BROWSE", [572, 106, 110, 40], "Where the game is. Found by itself if this program is in the game's folder."),
    row(What::Prepare, Tab::Tools, Kind::Switch, "Translate and warm before playing", 198, "Does both before every start. Quick when there is nothing new."),
    row(What::SkipIntro, Tab::Tools, Kind::Switch, "Skip starting intro", 240, "Skips only the game's 4K startup intro movie. In-game cutscenes, TVs, phone calls, and menu backgrounds still play normally."),
    button(What::Shaders, Scope::Tab(Tab::Tools), "TRANSLATE", [42, 336, 204, 42], "Translates the game's shaders ahead of time. Once after each update; may take a while."),
    button(What::Warm, Scope::Tab(Tab::Tools), "WARM USED", [260, 336, 204, 42], "Compiles what you have met so far, so it does not stutter next time."),
    button(What::WarmAll, Scope::Tab(Tab::Tools), "WARM ALL", [478, 336, 204, 42], "Compiles everything ever recorded. Long the first time; goes on where it was stopped."),
    button(What::ToolsLogs, Scope::Tab(Tab::Tools), "OPEN LOGS FOLDER", [42, 438, 240, 40], "Opens the folder where run logs and launcher output are kept."),
    // --- Global bottom bar ---
    Widget { what: What::StatusArea, scope: Scope::Global, kind: Kind::BottomLink, label: "System status", help: "Click to open Game & Tools or locate the game executable.", at: [28, 572, 850, 64] },
    button(What::Play, Scope::Global, "PLAY", [896, 578, 228, 52], "Starts the game. This window comes back when it ends."),
];

/// Decoded GDI+ bitmaps kept for the process's life.
struct Assets {
    background: usize,
    logo: usize,
    logo_w: u32,
    logo_h: u32,
}

static ASSETS: OnceLock<Assets> = OnceLock::new();

#[allow(dead_code)] // For pictures of one's own ([`assets`]).
fn decode_bitmap(bytes: &[u8]) -> (usize, u32, u32) {
    // SAFETY: `SHCreateMemStream` copies `bytes` into an in-memory COM IStream;
    // GDI+ decodes the image and takes its own ref if needed, then we release ours.
    unsafe {
        let stream = SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32);
        if stream.is_null() {
            return (0, 0, 0);
        }
        let mut bmp: *mut GpBitmap = null_mut();
        let ok = GdipCreateBitmapFromStream(stream, &mut bmp) == Ok && !bmp.is_null();
        // Release our IStream reference (COM IUnknown::Release is vtable slot 2).
        let vtbl = *(stream as *const *const *const c_void);
        let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
        release(stream);
        if !ok {
            return (0, 0, 0);
        }
        let (mut w, mut h) = (0u32, 0u32);
        GdipGetImageWidth(bmp.cast(), &mut w);
        GdipGetImageHeight(bmp.cast(), &mut h);
        (bmp as usize, w, h)
    }
}

fn assets() -> &'static Assets {
    ASSETS.get_or_init(|| Assets { background: 0, logo: 0, logo_w: 0, logo_h: 0 })
}

struct State {
    choices: Choices,
    tab: Tab,
    hot: Option<usize>,
    /// Last focused/hovered setting on the active settings tab (drives both the
    /// GTA VI white selection bar and the right-hand contextual inspector).
    selected: Option<usize>,
    status: String,
    cache: CacheHealth,
    progress: Option<Progress>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static DPI: AtomicU32 = AtomicU32::new(96);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(f)
}

fn px(v: i32) -> i32 {
    v * DPI.load(Ordering::Relaxed) as i32 / 96
}

fn colour(rgb: u32) -> COLORREF {
    (rgb & 0xff) << 16 | rgb & 0xff00 | rgb >> 16
}

fn first_inspectable(tab: Tab) -> Option<usize> {
    WIDGETS.iter().position(|w| {
        w.scope == Scope::Tab(tab) && matches!(w.kind, Kind::Step | Kind::Switch | Kind::Button)
    })
}

/// The texts a [`Kind::Step`] goes through, and which is shown.
fn values(what: What, c: &Choices) -> (Vec<String>, usize) {
    let fixed = |names: &[&str], at: usize| (names.iter().map(|n| (*n).to_owned()).collect(), at);
    match what {
        What::Fsr => fixed(&PROFILES.map(|(_, name)| name), c.fsr),
        What::FsrVersion => fixed(&["FSR 4", "FSR 3.1"], usize::from(!c.fsr4)),
        What::FramegenVersion => fixed(&["FSR 4", "FSR 3.1"], usize::from(c.framegen_3)),
        What::Console => fixed(&["Xbox Series X", "Xbox Series S"], usize::from(c.series_s)),
        What::Inplace => fixed(&INPLACE_MODES, usize::from(c.inplace.min(2))),
        What::Threads => {
            let cpus = logical_cpus();
            let names: Vec<String> = THREAD_PROFILES
                .iter()
                .enumerate()
                .map(|(i, (_, label))| {
                    let (thin, wide) = threads_for(i, cpus);
                    format!("{label} ({thin} thin \u{00b7} {wide} wide)")
                })
                .collect();
            (names, c.threads.min(THREAD_PROFILES.len() - 1))
        }
        What::Cap => {
            let near = |v: &str| matches!((v.parse::<f64>(), c.cap.parse::<f64>()), (Result::Ok(a), Result::Ok(b)) if (a - b).abs() < 0.05);
            match CAPS.iter().position(|(v, _)| near(v)) {
                Some(at) => fixed(&CAPS.map(|(_, name)| name), at),
                // One the menu in the game was set to.
                None => {
                    let mut all: Vec<String> = CAPS.iter().map(|(_, n)| (*n).to_owned()).collect();
                    let ms = c.cap.parse::<f64>().unwrap_or(0.0);
                    all.push(format!("{:.0} fps", 1000.0 / ms.max(1.0)));
                    let at = all.len() - 1;
                    (all, at)
                }
            }
        }
        _ => (Vec::new(), 0),
    }
}

fn choose(what: What, at: usize, c: &mut Choices) {
    match what {
        What::Fsr => c.fsr = at.min(PROFILES.len() - 1),
        What::FsrVersion => c.fsr4 = at == 0,
        What::FramegenVersion => c.framegen_3 = at == 1,
        What::Console => c.series_s = at == 1,
        What::Inplace => c.inplace = at.min(2) as u8,
        What::Threads => c.threads = at.min(THREAD_PROFILES.len() - 1),
        What::Cap => {
            if let Some((v, _)) = CAPS.get(at) {
                c.cap = (*v).to_owned();
            }
        }
        _ => {}
    }
}

fn switch_of(what: What, c: &mut Choices) -> Option<&mut bool> {
    Some(match what {
        What::Framegen => &mut c.framegen,
        What::Borderless => &mut c.borderless,
        What::RayTracing => &mut c.ray_tracing,
        What::Fast => &mut c.fast,
        What::Stream => &mut c.stream,
        What::Soft => &mut c.soft,
        What::Log => &mut c.log,
        What::GpuOpt => &mut c.gpu_opt,
        What::Prepare => &mut c.prepare,
        What::SkipIntro => &mut c.skip_intro,
        _ => return None,
    })
}

/// Whether it can be used: some need the upscaler, some nothing running
/// (except `Play`, which acts as `CANCEL` while a build/warm progress job runs).
fn usable(what: What, c: &Choices, has_progress: bool) -> bool {
    match what {
        What::Fsr => !c.series_s,
        What::FsrVersion | What::Framegen => !c.series_s && c.fsr != 0,
        What::FramegenVersion => !c.series_s && c.fsr != 0 && c.framegen,
        What::Threads => c.fast,
        What::Play => !BUSY.load(Ordering::Acquire) || has_progress,
        What::Shaders | What::Warm | What::WarmAll => !BUSY.load(Ordering::Acquire),
        _ => true,
    }
}

fn cache_summary(health: CacheHealth) -> (String, u32) {
    match health {
        CacheHealth::Checking => ("Checking cache...".into(), SUBTEXT),
        CacheHealth::Cold => ("Cache empty — run Translate, then Warm Used".into(), AMBER),
        CacheHealth::NeedsWork(c) => match (!c.shaders_fresh, c.used_missing > 0) {
            (true, true) => (
                format!(
                    "Rebuild needed: shaders stale  \u{00b7}  {} used pipelines to warm",
                    fmt_num(c.used_missing)
                ),
                AMBER,
            ),
            (true, false) => ("Shaders out of date for current settings".into(), AMBER),
            (false, true) => (
                format!(
                    "{} of {} used pipelines need warming",
                    fmt_num(c.used_missing),
                    fmt_num(c.used_total)
                ),
                AMBER,
            ),
            (false, false) => ("Up to date".into(), TEAL),
        },
        CacheHealth::Warm(c) => {
            if c.used_total > 0 {
                (format!("Up to date  \u{00b7}  {} used pipelines warm", fmt_num(c.used_total)), TEAL)
            } else {
                (format!("Shaders up to date ({})", fmt_num(c.shaders_count)), TEAL)
            }
        }
    }
}

fn short_profile_summary(c: &Choices) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(if c.series_s { "SERIES S".into() } else { "SERIES X".into() });
    let fsr_on = c.fsr != 0 && !c.series_s;
    if !fsr_on {
        parts.push("NATIVE UPSCALER".into());
    } else {
        let ver = if c.fsr4 { "FSR 4" } else { "FSR 3.1" };
        let tier = match c.fsr {
            1 => "QUALITY",
            2 => "BALANCED",
            _ => "PERFORMANCE",
        };
        parts.push(format!("{ver} {tier}"));
    }
    if c.framegen && fsr_on {
        parts.push(if c.framegen_3 { "FG 3.1".into() } else { "FRAME GEN".into() });
    }
    let (caps, cap_i) = values(What::Cap, c);
    if let Some(cap) = caps.get(cap_i) {
        parts.push(cap.to_ascii_uppercase());
    }
    if c.ray_tracing {
        parts.push("RT".into());
    }
    parts.push(if c.safe() { "SAFE MODE".into() } else { "FAST".into() });
    parts.join("  \u{00b7}  ")
}

/// The shapes and text of one painting pass.
struct Canvas {
    graphics: *mut GpGraphics,
    dc: HDC,
}

impl Canvas {
    fn path(&self, at: [i32; 4], radius: i32, f: impl FnOnce(*mut GpPath)) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let r = (px(radius) as f32).min(w / 2.0).min(h / 2.0);
        let mut path = null_mut();
        // SAFETY: a path of ours, closed, used and released.
        unsafe {
            GdipCreatePath(FillModeAlternate, &mut path);
            if r <= 0.5 {
                let rect = RectF { X: x, Y: y, Width: w, Height: h };
                GdipAddPathRectangle(path, rect.X, rect.Y, rect.Width, rect.Height);
            } else {
                let d = r * 2.0;
                GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
                GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
                GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
                GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
                GdipClosePathFigure(path);
            }
            f(path);
            GdipDeletePath(path);
        }
    }

    fn fill_rect_argb(&self, at: [i32; 4], argb: u32) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let mut brush = null_mut();
        // SAFETY: a brush of ours on a live canvas.
        unsafe {
            GdipCreateSolidFill(argb, &mut brush);
            GdipFillRectangle(self.graphics, brush.cast(), x, y, w, h);
            GdipDeleteBrush(brush.cast());
        }
    }

    fn round_argb(&self, at: [i32; 4], radius: i32, argb: u32) {
        self.path(at, radius, |path| {
            let mut brush = null_mut();
            // SAFETY: a brush of ours on a live canvas.
            unsafe {
                GdipCreateSolidFill(argb, &mut brush);
                GdipFillPath(self.graphics, brush.cast(), path);
                GdipDeleteBrush(brush.cast());
            }
        });
    }

    fn stroke_round_argb(&self, at: [i32; 4], radius: i32, width: f32, argb: u32) {
        self.path(at, radius, |path| {
            let mut pen = null_mut();
            // SAFETY: a pen of ours on a live canvas.
            unsafe {
                GdipCreatePen1(argb, width * DPI.load(Ordering::Relaxed) as f32 / 96.0, UnitPixel, &mut pen);
                GdipDrawPath(self.graphics, pen, path);
                GdipDeletePen(pen);
            }
        });
    }

    fn line_argb(&self, x1: i32, y1: i32, x2: i32, y2: i32, width: f32, argb: u32) {
        let mut pen = null_mut();
        // SAFETY: a pen of ours on a live canvas.
        unsafe {
            GdipCreatePen1(argb, width * DPI.load(Ordering::Relaxed) as f32 / 96.0, UnitPixel, &mut pen);
            GdipDrawLine(self.graphics, pen, px(x1) as f32, px(y1) as f32, px(x2) as f32, px(y2) as f32);
            GdipDeletePen(pen);
        }
    }

    fn gradient_h_argb(&self, at: [i32; 4], radius: i32, left: u32, right: u32) {
        self.path(at, radius, |path| {
            let [x, y, w, _] = at.map(|v| px(v) as f32);
            let (from, to) = (PointF { X: x - 0.5, Y: y }, PointF { X: x + w + 0.5, Y: y });
            let mut brush = null_mut();
            // SAFETY: a brush of ours on a live canvas.
            unsafe {
                GdipCreateLineBrush(&from, &to, left, right, WrapModeTileFlipXY, &mut brush);
                GdipFillPath(self.graphics, brush.cast(), path);
                GdipDeleteBrush(brush.cast());
            }
        });
    }

    fn gradient_v_argb(&self, at: [i32; 4], top: u32, bottom: u32) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let (from, to) = (PointF { X: x, Y: y - 0.5 }, PointF { X: x, Y: y + h + 0.5 });
        let mut brush = null_mut();
        // SAFETY: a brush of ours on a live canvas.
        unsafe {
            GdipCreateLineBrush(&from, &to, top, bottom, WrapModeTileFlipXY, &mut brush);
            GdipFillRectangle(self.graphics, brush.cast(), x, y, w, h);
            GdipDeleteBrush(brush.cast());
        }
    }

    fn gradient_diag_argb(&self, at: [i32; 4], tl: u32, br: u32) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let (from, to) = (PointF { X: x, Y: y }, PointF { X: x + w, Y: y + h });
        let mut brush = null_mut();
        // SAFETY: a brush of ours on a live canvas.
        unsafe {
            GdipCreateLineBrush(&from, &to, tl, br, WrapModeTileFlipXY, &mut brush);
            GdipFillRectangle(self.graphics, brush.cast(), x, y, w, h);
            GdipDeleteBrush(brush.cast());
        }
    }

    /// Signature GTA VI 4-stop white-to-lavender horizontal highlight bar.
    fn selection_bar(&self, at: [i32; 4]) {
        let [x, y, w, h] = at.map(|v| px(v) as f32);
        let (from, to) = (PointF { X: x - 0.5, Y: y }, PointF { X: x + w + 0.5, Y: y });
        let stops: [u32; 4] = [0xfcffffff, 0xf8ffffff, 0xa8eee0f2, 0x7cdec6e4];
        let pos: [f32; 4] = [0.0, 0.56, 0.78, 1.0];
        let mut brush = null_mut();
        // SAFETY: valid 4-stop preset blend on a live GDI+ linear gradient brush.
        unsafe {
            GdipCreateLineBrush(&from, &to, stops[0], stops[3], WrapModeTileFlipXY, &mut brush);
            GdipSetLinePresetBlend(brush, stops.as_ptr(), pos.as_ptr(), stops.len() as i32);
            GdipFillRectangle(self.graphics, brush.cast(), x, y, w, h);
            GdipDeleteBrush(brush.cast());
        }
        self.stroke_round_argb(at, 0, 1.0, 0x70ffffff);
    }

    /// Soft radial dusk-plum backdrop glow behind the centered logo on Home.
    fn radial_glow(&self, cx: i32, cy: i32, rx: i32, ry: i32, center_argb: u32) {
        let (cx, cy, rx, ry) = (px(cx) as f32, px(cy) as f32, px(rx) as f32, px(ry) as f32);
        let mut path = null_mut();
        let mut brush = null_mut();
        // SAFETY: path + path-gradient brush created, drawn, and deleted here.
        unsafe {
            GdipCreatePath(FillModeAlternate, &mut path);
            GdipAddPathEllipse(path, cx - rx, cy - ry, rx * 2.0, ry * 2.0);
            if GdipCreatePathGradientFromPath(path, &mut brush) == Ok && !brush.is_null() {
                GdipSetPathGradientCenterColor(brush, center_argb);
                let surround = [0x00180e28u32];
                let mut count = 1i32;
                GdipSetPathGradientSurroundColorsWithCount(brush, surround.as_ptr(), &mut count);
                GdipFillPath(self.graphics, brush.cast(), path);
                GdipDeleteBrush(brush.cast());
            }
            GdipDeletePath(path);
        }
    }

    fn circle_argb(&self, cx: i32, cy: i32, r: i32, argb: u32) {
        let (cx, cy, r) = (px(cx) as f32, px(cy) as f32, px(r) as f32);
        let mut brush = null_mut();
        // SAFETY: a brush of ours on a live canvas.
        unsafe {
            GdipCreateSolidFill(argb, &mut brush);
            GdipFillEllipse(self.graphics, brush.cast(), cx - r, cy - r, r * 2.0, r * 2.0);
            GdipDeleteBrush(brush.cast());
        }
    }

    fn triangle_argb(&self, pts: [(f32, f32); 3], argb: u32) {
        let scale = DPI.load(Ordering::Relaxed) as f32 / 96.0;
        let poly = pts.map(|(x, y)| PointF { X: x * scale, Y: y * scale });
        let mut brush = null_mut();
        // SAFETY: 3-point polygon on a live canvas.
        unsafe {
            GdipCreateSolidFill(argb, &mut brush);
            GdipFillPolygon(self.graphics, brush.cast(), poly.as_ptr(), 3, FillModeAlternate);
            GdipDeleteBrush(brush.cast());
        }
    }

    /// Draws the signature GTA VI hollow rose-pink `VI` monogram in the top-left.
    fn draw_vi_monogram(&self, x: f32, y: f32, h: f32, argb: u32) {
        let s = DPI.load(Ordering::Relaxed) as f32 / 96.0;
        let p = |dx: f32, dy: f32| PointF { X: (x + dx * h) * s, Y: (y + dy * h) * s };
        let v_pts = [
            p(0.00, 0.00),
            p(0.28, 0.00),
            p(0.47, 0.56),
            p(0.66, 0.00),
            p(0.94, 0.00),
            p(0.56, 1.00),
            p(0.38, 1.00),
        ];
        let i_pts = [p(1.04, 0.00), p(1.30, 0.00), p(1.30, 1.00), p(1.04, 1.00)];
        let mut pen = null_mut();
        // SAFETY: vector polygon outlines drawn and released here.
        unsafe {
            GdipCreatePen1(argb, 1.35 * s, UnitPixel, &mut pen);
            GdipDrawPolygon(self.graphics, pen, v_pts.as_ptr(), v_pts.len() as i32);
            GdipDrawPolygon(self.graphics, pen, i_pts.as_ptr(), i_pts.len() as i32);
            GdipDeletePen(pen);
        }
    }

    fn image(&self, bitmap: usize, at: [i32; 4]) {
        if bitmap == 0 {
            return;
        }
        let [x, y, w, h] = at.map(px);
        // SAFETY: valid process-lifetime GpBitmap drawn onto a live GpGraphics.
        unsafe {
            GdipDrawImageRectI(self.graphics, bitmap as *mut GpImage, x, y, w, h);
        }
    }

    fn text(&self, text: &str, at: [i32; 4], size: i32, weight: i32, rgb: u32, format: DRAW_TEXT_FORMAT) {
        let [x, y, w, h] = at.map(px);
        let mut rect = RECT { left: x, top: y, right: x + w, bottom: y + h };
        let mut line = wide(text);
        line.pop();
        // SAFETY: a font of ours, restored and deleted; `line` has `line.len()` UTF-16 units.
        unsafe {
            let font = CreateFontW(-px(size), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
            let old = SelectObject(self.dc, font);
            SetTextColor(self.dc, colour(rgb));
            DrawTextW(self.dc, line.as_mut_ptr(), line.len() as i32, &mut rect, format | DT_NOPREFIX);
            SelectObject(self.dc, old);
            DeleteObject(font);
        }
    }
}

const LINE: DRAW_TEXT_FORMAT = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;

fn tab_of(what: What) -> Option<Tab> {
    match what {
        What::TabHome => Some(Tab::Home),
        What::TabGraphics => Some(Tab::Graphics),
        What::TabPerformance => Some(Tab::Performance),
        What::TabTools => Some(Tab::Tools),
        _ => None,
    }
}

fn draw_top_bar(c: &Canvas, s: &State) {
    c.fill_rect_argb([0, 0, WIDTH, TOP_H], TOP_BAR_ARGB);
    c.line_argb(0, TOP_H, WIDTH, TOP_H, 1.0, HAIRLINE_ARGB);

    // Top-left signature hollow rose-pink VI monogram + wordmark.
    c.draw_vi_monogram(22.0, 15.0, 22.0, 0xee00_0000 | ROSE);
    c.text("ReVIctory", [62, 12, 78, 28], 15, 700, INK, LINE);
    c.text(concat!("v", env!("CARGO_PKG_VERSION")), [140, 14, 60, 26], 11, 400, FAINT, LINE);

    // Top-bar widgets (GTA VI tab strip and window controls).
    for (n, w) in WIDGETS.iter().enumerate() {
        if w.scope != Scope::Global || w.at[1] >= TOP_H {
            continue;
        }
        let hot = s.hot == Some(n);
        match w.kind {
            Kind::Tab => {
                let selected = tab_of(w.what) == Some(s.tab);
                if selected {
                    c.round_argb(w.at, 2, 0xffffffff);
                    c.text(w.label, w.at, 12, 700, INK_DARK, LINE | DT_CENTER);
                } else {
                    c.fill_rect_argb(w.at, if hot { 0x34ffffff } else { 0x16ffffff });
                    c.text(w.label, w.at, 12, 600, if hot { 0xffffff } else { SUBTEXT }, LINE | DT_CENTER);
                }
            }
            Kind::WinBtn => {
                let bg = if !hot {
                    0x00000000
                } else if w.what == What::Close {
                    0xe800_0000 | CLOSE_HOT
                } else {
                    0x28ffffff
                };
                if bg != 0 {
                    c.round_argb(w.at, 3, bg);
                }
                c.text(w.label, w.at, 13, 600, if hot { 0xffffff } else { SUBTEXT }, LINE | DT_CENTER);
            }
            _ => {}
        }
    }
}

fn draw_home(c: &Canvas, s: &State, a: &Assets) {
    // Subtle top and bottom atmospheric dusk-plum vignettes so chrome and dock blend smoothly.
    c.gradient_v_argb([0, TOP_H, WIDTH, 68], 0x62140c20, 0x00140c20);
    c.gradient_v_argb([0, BOTTOM_Y - 96, WIDTH, 96], 0x00140c20, 0x94140c20);

    // The name, centred (no emblem is embedded, [`assets`]).
    let (draw_w, draw_h) = if a.logo_w > 0 && a.logo_h > 0 {
        let w = 532i32;
        let h = ((a.logo_h as f64 * w as f64) / a.logo_w as f64).round() as i32;
        (w, h)
    } else {
        (532, 312)
    };
    let lx = (WIDTH - draw_w) / 2;
    let ly = TOP_H + (BOTTOM_Y - TOP_H - draw_h) / 2 - 26;

    // Gentle dusk-plum depth halo so the white block lettering and gold border pop off the sky.
    c.radial_glow(WIDTH / 2, ly + draw_h / 2 + 8, draw_w / 2 + 56, draw_h / 2 + 34, 0x481a0e2c);
    if a.logo != 0 {
        c.image(a.logo, [lx, ly, draw_w, draw_h]);
    } else {
        c.text("VIctory", [lx, ly + draw_h / 2 - 48, draw_w, 96], 72, 800, INK, LINE | DT_CENTER);
    }

    // Sleek floating launch-profile pill below the logo.
    if let Some((n, pill)) = WIDGETS.iter().enumerate().find(|(_, w)| w.what == What::HomeSummary) {
        let hot = s.hot == Some(n);
        let missing_exe = !Path::new(&s.choices.exe).is_file();
        let bg = if hot { 0xdc241638 } else { 0xc6180f28 };
        let border = if missing_exe {
            0x9000_0000 | AMBER
        } else if hot {
            0xa800_0000 | ROSE
        } else {
            BORDER_CRISP_ARGB
        };
        c.round_argb(pill.at, 4, bg);
        c.stroke_round_argb(pill.at, 4, 1.0, border);
        // Thin signature rose or amber accent bar on the left edge of the pill.
        c.fill_rect_argb(
            [pill.at[0] + 1, pill.at[1] + 5, 3, pill.at[3] - 10],
            0xff00_0000 | if missing_exe { AMBER } else { ROSE_BRIGHT },
        );
        let text = if missing_exe {
            "SELECT GAME_SCARLETT_MASTER.EXE TO PLAY  \u{00b7}  CLICK TO BROWSE".to_owned()
        } else {
            short_profile_summary(&s.choices)
        };
        c.text(&text, [pill.at[0] + 14, pill.at[1], pill.at[2] - 28, pill.at[3]], 12, 600, if missing_exe { AMBER } else { INK }, LINE | DT_CENTER);
    }
}

fn draw_inspector(c: &Canvas, s: &State, active_idx: Option<usize>) {
    // Vertical GTA VI divider rule between left list and right inspector.
    c.line_argb(708, TOP_H + 22, 708, BOTTOM_Y - 24, 1.0, HAIRLINE_ARGB);

    let x = 734;
    let w = WIDTH - x - 42;
    let y = TOP_H + 24;

    let Some(wgt) = active_idx.and_then(|i| WIDGETS.get(i)) else {
        return;
    };

    // Uppercase setting heading + signature fading rose-pink rule (exact match to GTA VI Settings).
    c.text(&wgt.label.to_ascii_uppercase(), [x, y, w, 26], 16, 700, INK, LINE);
    c.gradient_h_argb([x, y + 30, w, 2], 0, 0xff00_0000 | ROSE_TOGGLE, ROSE_TOGGLE);

    // Description body.
    c.text(wgt.help, [x, y + 44, w, 120], 13, 400, SUBTEXT, DT_WORDBREAK);

    // Contextual metadata block underneath a subtle hairline.
    let my = y + 178;
    c.line_argb(x, my, x + w, my, 1.0, HAIRLINE_ARGB);

    let mut meta: Vec<(&str, String, u32)> = Vec::new();
    match wgt.what {
        What::Fsr | What::FsrVersion | What::Framegen => {
            if s.choices.series_s {
                meta.push(("REQUIRES", "Xbox Series X mode".into(), AMBER));
            } else {
                meta.push(("IN-GAME SYNC", "Shared with F1 menu".into(), ROSE));
            }
        }
        What::Cap => {
            meta.push(("IN-GAME SYNC", "Shared with F1 menu".into(), ROSE));
        }
        What::FramegenVersion => {
            if s.choices.series_s {
                meta.push(("REQUIRES", "Xbox Series X mode".into(), AMBER));
            } else {
                meta.push(("REQUIRES", "FSR + Frame generation".into(), SUBTEXT));
            }
        }
        What::Fast | What::Stream | What::Soft | What::GpuOpt | What::Safe | What::Defaults => {
            let mode = if s.choices.safe() { ("SAFE MODE", AMBER) } else { ("FAST MODE", TEAL) };
            meta.push(("RENDERER MODE", mode.0.into(), mode.1));
            if wgt.what == What::GpuOpt && s.choices.gpu_opt && !matches!(s.cache, CacheHealth::Warm(_)) {
                meta.push(("CACHE", "Needs Translate + Warm".into(), AMBER));
            }
        }
        What::Inplace => {
            meta.push(("MEMORY IMPACT", if s.choices.inplace > 0 { "Pins up to 4 GiB RAM".into() } else { "No extra RAM pinned".into() }, if s.choices.inplace > 0 { AMBER } else { SUBTEXT }));
            meta.push(("SHADER CACHE", "No rebuild needed".into(), TEAL));
        }
        What::Threads => {
            let cpus = logical_cpus();
            let (thin, wide) = thread_counts(s.choices.threads);
            meta.push(("DETECTED CPUS", format!("{cpus} logical threads"), SUBTEXT));
            meta.push(("ACTIVE POOL", if s.choices.fast { format!("{thin} thin \u{00b7} {wide} wide") } else { "Safe mode (default)".into() }, if s.choices.fast { TEAL } else { DIM }));
        }
        What::SkipIntro => {
            meta.push(("SCOPE", "Startup intro only (4K)".into(), TEAL));
            meta.push(("CUTSCENES", "Preserved".into(), SUBTEXT));
        }
        What::Browse | What::Prepare | What::Shaders | What::Warm | What::WarmAll | What::ToolsLogs => {
            let found = Path::new(&s.choices.exe).is_file();
            meta.push(("GAME BINARY", if found { "Located".into() } else { "Not selected".into() }, if found { TEAL } else { AMBER }));
            match s.cache {
                CacheHealth::Checking => {
                    meta.push(("SHADERS", "Checking...".into(), SUBTEXT));
                }
                CacheHealth::Cold => {
                    meta.push(("SHADERS", "Not translated".into(), AMBER));
                    meta.push(("USED PIPELINES", "None recorded".into(), DIM));
                }
                CacheHealth::NeedsWork(c) | CacheHealth::Warm(c) => {
                    let (sh_lbl, sh_col) = if c.shaders_fresh {
                        (format!("Up to date ({})", fmt_num(c.shaders_count)), TEAL)
                    } else if c.shaders_any {
                        ("Rebuild needed".into(), AMBER)
                    } else {
                        ("Not translated".into(), AMBER)
                    };
                    meta.push(("SHADERS", sh_lbl, sh_col));
                    let (pl_lbl, pl_col) = if c.used_total == 0 {
                        ("None recorded yet".into(), DIM)
                    } else if c.used_missing > 0 {
                        (format!("{} to warm / {}", fmt_num(c.used_missing), fmt_num(c.used_total)), AMBER)
                    } else {
                        (format!("{} / {} warm", fmt_num(c.used_total), fmt_num(c.used_total)), TEAL)
                    };
                    meta.push(("USED PIPELINES", pl_lbl, pl_col));
                }
            }
        }
        _ => {}
    }

    if wgt.kind == Kind::Step {
        let (all, at) = values(wgt.what, &s.choices);
        if let Some(cur) = all.get(at) {
            meta.push(("CURRENT", cur.clone(), INK));
        }
    } else if wgt.kind == Kind::Switch {
        let mut copy = s.choices.clone();
        let on = switch_of(wgt.what, &mut copy).is_some_and(|b| *b);
        meta.push(("STATE", if on { "Enabled".into() } else { "Disabled".into() }, if on { ROSE } else { DIM }));
    }

    let mut ry = my + 14;
    for (k, v, col) in meta {
        c.text(k, [x, ry, 130, 22], 11, 600, DIM, LINE);
        c.text(&v, [x + 130, ry, w - 130, 22], 12, 600, col, LINE | DT_RIGHT);
        ry += 26;
    }

    // Compact hint footer in the inspector, tailored per tab.
    let footer_hint = match s.tab {
        Tab::Graphics => "Click a row to toggle or step. Right-click a stepper to step back.",
        Tab::Performance => "Click a row to toggle or step. Right-click a stepper to step back.",
        Tab::Tools => "Enter launches the game  \u{00b7}  Esc returns Home.",
        Tab::Home => "",
    };
    c.text(footer_hint, [x, BOTTOM_Y - 56, w, 34], 11, 400, FAINT, DT_WORDBREAK);
}

fn draw_settings_stage(c: &Canvas, s: &State) {
    // Translucent dusk violet-to-plum GTA VI glass wash over the waterfront art.
    c.gradient_diag_argb([0, TOP_H, WIDTH, BOTTOM_Y - TOP_H], SHELL_TOP_ARGB, SHELL_BOT_ARGB);

    // Section headings & native EDIT frames per tab.
    match s.tab {
        Tab::Graphics => {
            c.text("UPSCALING & FRAME GENERATION", [42, 74, 640, 22], 13, 700, INK, LINE);
            c.text("DISPLAY & CONSOLE", [42, 290, 640, 22], 13, 700, INK, LINE);
        }
        Tab::Performance => {
            c.text("RENDERER & STREAMING", [42, 66, 640, 20], 13, 700, INK, LINE);
            c.text("PRESETS", [42, 368, 640, 20], 13, 700, INK, LINE);
            c.text("LAUNCH OVERRIDES", [42, 442, 640, 20], 13, 700, INK, LINE);
            c.round_argb([42, 466, 640, 34], 3, 0xff00_0000 | FIELD_RGB);
            c.stroke_round_argb([42, 466, 640, 34], 3, 1.0, BORDER_CRISP_ARGB);
            c.text("Semicolon-separated VICTORY_* variables applied over all other settings.", [42, 504, 640, 20], 11, 400, DIM, LINE);
        }
        Tab::Tools => {
            c.text("GAME EXECUTABLE", [42, 74, 640, 22], 13, 700, INK, LINE);
            c.round_argb([42, 106, 518, 40], 3, 0xff00_0000 | FIELD_RGB);
            c.stroke_round_argb([42, 106, 518, 40], 3, 1.0, BORDER_CRISP_ARGB);
            c.text("BEFORE PLAYING", [42, 170, 640, 22], 13, 700, INK, LINE);
            c.text("SHADERS & PIPELINE CACHE", [42, 306, 260, 22], 13, 700, INK, LINE);
            let (summary, scol) = cache_summary(s.cache);
            c.text(&summary, [306, 306, 376, 22], 12, 600, scol, LINE | DT_RIGHT);
            c.text("DIAGNOSTICS", [42, 408, 640, 22], 13, 700, INK, LINE);
        }
        Tab::Home => return,
    }

    // Determine which widget is highlighted (hovered tab widget, else remembered selection).
    let active_idx = s
        .hot
        .filter(|&i| WIDGETS[i].scope == Scope::Tab(s.tab))
        .or_else(|| s.selected.filter(|&i| WIDGETS[i].scope == Scope::Tab(s.tab)))
        .or_else(|| first_inspectable(s.tab));

    let mut choices = s.choices.clone();
    let has_progress = s.progress.is_some();
    for (n, w) in WIDGETS.iter().enumerate() {
        if w.scope != Scope::Tab(s.tab) {
            continue;
        }
        let on = usable(w.what, &s.choices, has_progress);
        let highlighted = active_idx == Some(n);
        let hot = on && s.hot == Some(n);
        let [x, y, wide, h] = w.at;

        match w.kind {
            Kind::Step => {
                if highlighted {
                    c.selection_bar(w.at);
                } else {
                    c.line_argb(x, y + h, x + wide, y + h, 1.0, HAIRLINE_ARGB);
                }
                let label_col = if !on {
                    if highlighted { 0x6c5e78 } else { FAINT }
                } else if highlighted {
                    INK_DARK
                } else {
                    INK
                };
                c.text(w.label, [x + 12, y, 210, h], 14, if highlighted { 600 } else { 400 }, label_col, LINE);

                let (all, at) = values(w.what, &s.choices);
                let value = all.get(at).map_or("", String::as_str);
                let count = format!("{} / {}", at + 1, all.len().max(1));

                let val_col = if !on {
                    if highlighted { 0x6c5e78 } else { FAINT }
                } else if highlighted {
                    INK_DARK
                } else {
                    INK
                };
                let idx_col = if highlighted { 0x4b3b5a } else { DIM };
                c.text(value, [x + 216, y, wide - 318, h], 13, 600, val_col, LINE | DT_RIGHT);
                c.text(&count, [x + wide - 96, y, 42, h], 12, 400, idx_col, LINE | DT_RIGHT);
                c.text("\u{2039}", [x + wide - 48, y - 2, 20, h], 19, 600, val_col, LINE | DT_CENTER);
                c.text("\u{203a}", [x + wide - 26, y - 2, 20, h], 19, 600, val_col, LINE | DT_CENTER);
            }
            Kind::Switch => {
                if highlighted {
                    c.selection_bar(w.at);
                } else {
                    c.line_argb(x, y + h, x + wide, y + h, 1.0, HAIRLINE_ARGB);
                }
                let set = switch_of(w.what, &mut choices).is_some_and(|b| *b);
                let label_col = if !on {
                    if highlighted { 0x6c5e78 } else { FAINT }
                } else if highlighted {
                    INK_DARK
                } else {
                    INK
                };
                c.text(w.label, [x + 12, y, wide - 80, h], 14, if highlighted { 600 } else { 400 }, label_col, LINE);

                // Authentic GTA VI pill toggle (rose-pink track when ON, translucent track when OFF).
                let track = [x + wide - 48, y + (h - 18) / 2, 36, 18];
                let track_fill = if set && on {
                    0xff00_0000 | ROSE_TOGGLE
                } else if highlighted {
                    0x583c2648
                } else {
                    0x2effffff
                };
                let track_border = if set && on {
                    0x902e1426
                } else if highlighted {
                    0x902e1c38
                } else {
                    0x70ffffff
                };
                c.round_argb(track, 9, track_fill);
                c.stroke_round_argb(track, 9, 1.0, track_border);
                let knob_cx = if set { track[0] + track[2] - 9 } else { track[0] + 9 };
                c.circle_argb(knob_cx, track[1] + 9, 6, if on { 0xffffffff } else { 0xff8b7ca1 });
            }
            Kind::Button => {
                let needs_action = on
                    && ((w.what == What::Shaders && s.cache.needs_shaders())
                        || (w.what == What::Warm && s.cache.needs_warm()));
                let (fill, border, fg) = if !on {
                    (0x14ffffff, HAIRLINE_SOFT_ARGB, FAINT)
                } else if hot {
                    (0xffffffff, 0xffffffff, INK_DARK)
                } else if needs_action {
                    (0x2800_0000 | AMBER, 0xaa00_0000 | AMBER, AMBER)
                } else {
                    (0x1effffff, BORDER_CRISP_ARGB, INK)
                };
                c.round_argb(w.at, 3, fill);
                c.stroke_round_argb(w.at, 3, 1.0, border);
                c.text(w.label, w.at, 12, 700, fg, LINE | DT_CENTER);
            }
            _ => {}
        }
    }

    draw_inspector(c, s, active_idx);
}

fn draw_bottom_bar(c: &Canvas, s: &State) {
    c.fill_rect_argb([0, BOTTOM_Y, WIDTH, BOTTOM_H], BOTTOM_BAR_ARGB);
    c.line_argb(0, BOTTOM_Y, WIDTH, BOTTOM_Y, 1.0, HAIRLINE_ARGB);
    // Subtle GTA VI rose-pink shimmer accent fading across the left half of the dock edge.
    c.gradient_h_argb([0, BOTTOM_Y + 1, 460, 2], 0, 0x9000_0000 | ROSE_TOGGLE, ROSE_TOGGLE);

    // Left: live system & launcher status strip (status headline + compact status chips + telemetry line).
    let exe_ok = Path::new(&s.choices.exe).is_file();
    let busy = BUSY.load(Ordering::Acquire);
    let is_error = s.status.starts_with("Ended with") || s.status.starts_with("Not started");
    let (dot_col, state_label, state_col) = if busy {
        (ROSE_BRIGHT, "WORKING", ROSE_BRIGHT)
    } else if !exe_ok {
        (AMBER, "GAME MISSING", AMBER)
    } else if is_error {
        (AMBER, "LAST RUN ERROR", AMBER)
    } else {
        (TEAL, "READY TO PLAY", INK)
    };

    if let Some((n, area)) = WIDGETS.iter().enumerate().find(|(_, w)| w.what == What::StatusArea) {
        if let Some(p) = &s.progress {
            // Live embedded progress bar for shader translation & pipeline warming.
            let x = area.at[0] + 6;
            let w = area.at[2] - 16;
            let row1_y = area.at[1] + 2;
            c.circle_argb(x + 4, row1_y + 10, 4, 0xff00_0000 | ROSE_BRIGHT);
            let heading = if p.steps > 1 {
                format!("STEP {}/{}  \u{00b7}  {}", p.step, p.steps, p.title.to_ascii_uppercase())
            } else {
                p.title.to_ascii_uppercase()
            };
            c.text(&heading, [x + 16, row1_y, w - 116, 20], 12, 700, INK, LINE);
            let pct_text = if p.total > 0 {
                format!("{}%", (p.done.min(p.total) * 100) / p.total)
            } else {
                "WORKING".to_owned()
            };
            let pct_col = if p.total > 0 && p.done >= p.total { TEAL } else { ROSE_BRIGHT };
            c.text(&pct_text, [x + w - 96, row1_y, 96, 20], 12, 700, pct_col, LINE | DT_RIGHT);

            let bar = [x, area.at[1] + 27, w, 10];
            c.round_argb(bar, 5, 0x24ffffff);
            c.stroke_round_argb(bar, 5, 1.0, 0x40ffffff);
            let fill_w = if p.total > 0 {
                let ratio = p.done.min(p.total) as f64 / p.total as f64;
                ((w as f64) * ratio).round() as i32
            } else {
                (w / 4).max(40)
            };
            if fill_w > 0 {
                let fill = [bar[0], bar[1], fill_w.clamp(10, w), bar[3]];
                if p.total > 0 && p.done >= p.total {
                    c.round_argb(fill, 5, 0xff00_0000 | TEAL);
                } else {
                    c.gradient_h_argb(fill, 5, 0xff00_0000 | ROSE_BRIGHT, 0xff00_0000 | ORANGE);
                }
            }
            c.text(&p.detail, [x, area.at[1] + 42, w, 20], 12, 400, SUBTEXT, LINE);
        } else {
            let hot = s.hot == Some(n);
            if hot {
                c.round_argb(area.at, 4, 0x14ffffff);
            }
            let row1_y = area.at[1] + 5;
            c.circle_argb(area.at[0] + 10, row1_y + 11, 4, 0xff00_0000 | dot_col);
            c.text(state_label, [area.at[0] + 22, row1_y, 122, 22], 12, 700, state_col, LINE);

            // Compact status badges along row 1.
            let mut cx = area.at[0] + 148;
            let cache_badge = match s.cache {
                CacheHealth::Checking => ("CHECKING...", SUBTEXT, 86),
                CacheHealth::Cold => ("CACHE COLD", AMBER, 86),
                CacheHealth::NeedsWork(_) => ("REBUILD CACHE", AMBER, 104),
                CacheHealth::Warm(_) => ("CACHE WARM", TEAL, 88),
            };
            let badges: [(&str, u32, i32); 3] = [
                cache_badge,
                if s.choices.safe() { ("SAFE MODE", AMBER, 80) } else { ("FAST MODE", TEAL, 80) },
                if s.choices.prepare {
                    ("AUTO-WARM", ROSE, 84)
                } else if s.choices.log {
                    ("LOGS ON", SUBTEXT, 68)
                } else {
                    ("LOGS OFF", FAINT, 72)
                },
            ];
            for (label, col, bw) in badges {
                let chip = [cx, row1_y + 1, bw, 20];
                c.round_argb(chip, 3, 0x2200_0000 | col);
                c.stroke_round_argb(chip, 3, 1.0, 0x5500_0000 | col);
                c.text(label, chip, 10, 700, col, LINE | DT_CENTER);
                cx += bw + 8;
            }

            // Row 2: hover help, active job / post-run message, cache alert, or live telemetry.
            let has_live_msg = !s.status.is_empty()
                && s.status != "Ready."
                && !s.status.starts_with("Choose the game");
            let hovered_help = s
                .hot
                .map(|idx| &WIDGETS[idx])
                .filter(|w| w.what != What::StatusArea && (w.scope == Scope::Global || s.tab == Tab::Home))
                .map(|w| w.help);

            let (detail, detail_col): (String, u32) = if let Some(help) = hovered_help {
                (help.to_owned(), DIM)
            } else if busy {
                (s.status.clone(), ROSE)
            } else if is_error {
                (s.status.clone(), AMBER)
            } else if has_live_msg {
                (s.status.clone(), TEAL)
            } else if !exe_ok {
                (format!("Click here to locate {TITLE} and enable launch."), AMBER)
            } else if matches!(s.cache, CacheHealth::Cold | CacheHealth::NeedsWork(_)) {
                let (msg, col) = cache_summary(s.cache);
                (format!("{msg}  \u{00b7}  Click here to open Game & Tools"), col)
            } else {
                let overrides = extra(&s.choices.extra).len();
                let mut parts = vec!["FidelityFX 2.4.0 bundled".to_owned(), "In-game F1 sync active".to_owned()];
                if overrides > 0 {
                    parts.push(format!("{overrides} override{}", if overrides == 1 { "" } else { "s" }));
                } else {
                    parts.push("Game binary verified".to_owned());
                }
                (parts.join("  \u{00b7}  "), SUBTEXT)
            };
            c.text(&detail, [area.at[0] + 6, area.at[1] + 34, area.at[2] - 12, 22], 12, 400, detail_col, LINE);
        }
    }

    // Far-right hero PLAY button (or CANCEL while a build/warm job runs).
    if let Some((n, w)) = WIDGETS.iter().enumerate().find(|(_, w)| w.what == What::Play) {
        let has_progress = s.progress.is_some();
        let on = usable(w.what, &s.choices, has_progress);
        let hot = on && s.hot == Some(n);
        if has_progress {
            let (fill, border, fg) = if hot {
                (0xff00_0000 | CLOSE_HOT, 0xffffffff, INK)
            } else {
                (0x3000_0000 | CLOSE_HOT, 0xcc00_0000 | ROSE_BRIGHT, ROSE_BRIGHT)
            };
            c.round_argb(w.at, 4, fill);
            c.stroke_round_argb(w.at, 4, 1.0, border);
            c.text("CANCEL", w.at, 17, 700, fg, LINE | DT_CENTER);
        } else if on {
            let (l, r) = if hot { (ROSE_HOT, ORANGE_HOT) } else { (ROSE_BRIGHT, ORANGE) };
            c.gradient_h_argb(w.at, 4, 0xff00_0000 | l, 0xff00_0000 | r);
            c.stroke_round_argb(w.at, 4, 1.0, if hot { 0x90ffffff } else { 0x44ffffff });
            // Crisp vector play triangle.
            let tx = w.at[0] as f32 + 72.0;
            let ty = w.at[1] as f32 + (w.at[3] as f32) * 0.5;
            c.triangle_argb([(tx, ty - 7.5), (tx, ty + 7.5), (tx + 12.5, ty)], 0xff00_0000 | INK_DARK);
            c.text("PLAY", [w.at[0] + 20, w.at[1], w.at[2] - 20, w.at[3]], 19, 700, INK_DARK, LINE | DT_CENTER);
        } else {
            c.round_argb(w.at, 4, 0xff2b1f3f);
            c.stroke_round_argb(w.at, 4, 1.0, HAIRLINE_ARGB);
            c.text("BUSY...", w.at, 17, 700, FAINT, LINE | DT_CENTER);
        }
    }
}

fn draw(c: &Canvas, s: &State) {
    let a = assets();
    // Full-bleed Vice City sunset waterfront illustration.
    if a.background != 0 {
        c.image(a.background, [0, 0, WIDTH, HEIGHT]);
    } else {
        c.fill_rect_argb([0, 0, WIDTH, HEIGHT], 0xff00_0000 | NIGHT_RGB);
    }

    match s.tab {
        Tab::Home => draw_home(c, s, a),
        Tab::Graphics | Tab::Performance | Tab::Tools => draw_settings_stage(c, s),
    }

    draw_top_bar(c, s);
    draw_bottom_bar(c, s);

    // Subtle crisp outer border around the frameless window.
    c.stroke_round_argb([0, 0, WIDTH - 1, HEIGHT - 1], 0, 1.0, 0x38ffffff);
}

fn paint(window: HWND) {
    let mut p = PAINTSTRUCT::default();
    // SAFETY: one off-screen painting of our window, blitted once to prevent flicker.
    unsafe {
        let dc = BeginPaint(window, &mut p);
        let (w, h) = (px(WIDTH), px(HEIGHT));
        let memory = CreateCompatibleDC(dc);
        let bitmap = CreateCompatibleBitmap(dc, w, h);
        let old = SelectObject(memory, bitmap);
        let night = CreateSolidBrush(colour(NIGHT_RGB));
        FillRect(memory, &RECT { left: 0, top: 0, right: w, bottom: h }, night);
        DeleteObject(night);
        SetBkMode(memory, TRANSPARENT as i32);
        let mut graphics = null_mut();
        if GdipCreateFromHDC(memory, &mut graphics) == Ok {
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
            let canvas = Canvas { graphics, dc: memory };
            with(|s| draw(&canvas, s));
            GdipDeleteGraphics(graphics);
        }
        BitBlt(dc, 0, 0, w, h, memory, 0, 0, SRCCOPY);
        SelectObject(memory, old);
        DeleteObject(bitmap);
        DeleteDC(memory);
        EndPaint(window, &p);
    }
}

fn again(window: HWND) {
    // SAFETY: our window.
    unsafe { InvalidateRect(window, null(), 0) };
}

fn sync_edits(window: HWND, tab: Tab) {
    // SAFETY: child EDIT controls of our window; only shown on the tab that hosts them.
    unsafe {
        let exe = GetDlgItem(window, EXE);
        let extra = GetDlgItem(window, EXTRA);
        if !exe.is_null() {
            ShowWindow(exe, if tab == Tab::Tools { SW_SHOW } else { SW_HIDE });
        }
        if !extra.is_null() {
            ShowWindow(extra, if tab == Tab::Performance { SW_SHOW } else { SW_HIDE });
        }
    }
}

fn switch_tab(window: HWND, tab: Tab) {
    let leaving_perf = with(|s| s.tab == Tab::Performance && tab != Tab::Performance).unwrap_or(false);
    let changed = with(|s| {
        if s.tab == tab {
            return false;
        }
        s.tab = tab;
        s.hot = None;
        s.selected = first_inspectable(tab);
        true
    })
    .unwrap_or(false);
    if changed {
        if leaving_perf {
            let typed = text(window, EXTRA).trim().to_owned();
            let extra_changed = with(|s| {
                if s.choices.extra != typed {
                    s.choices.extra = typed;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if extra_changed {
                refresh_cache(window);
            }
        }
        sync_edits(window, tab);
        // SAFETY: return focus to main window so Q/E/Enter/Esc keep working cleanly.
        unsafe { SetFocus(window) };
        again(window);
    }
}

fn text(window: HWND, id: i32) -> String {
    let mut buffer = vec![0u16; 4096];
    // SAFETY: a control of our window, and the buffer's length.
    let n = unsafe { GetWindowTextW(GetDlgItem(window, id), buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..n.max(0) as usize])
}

fn set_text(window: HWND, id: i32, text: &str) {
    // SAFETY: a control of our window, a NUL-terminated text.
    unsafe { SetWindowTextW(GetDlgItem(window, id), wide(text).as_ptr()) };
}

pub(super) fn status(window: HWND, text: &str) {
    with(|s| s.status = text.to_owned());
    again(window);
}

pub(super) fn progress(window: HWND, p: Option<Progress>) {
    with(|s| s.progress = p);
    again(window);
}

pub(super) fn cache_updated(window: HWND, health: CacheHealth) {
    with(|s| s.cache = health);
    again(window);
}

fn refresh_cache(window: HWND) {
    with(|s| s.cache = CacheHealth::Checking);
    again(window);
    probe_cache(window, chosen(window));
}

pub(super) fn say(window: HWND, text: &str) {
    // SAFETY: NUL-terminated texts.
    unsafe { MessageBoxW(window, wide(text).as_ptr(), wide("ReVIctory").as_ptr(), MB_OK | MB_ICONWARNING) };
}

pub(super) fn hide(window: HWND) {
    // SAFETY: our window.
    unsafe { ShowWindow(window, SW_HIDE) };
}

pub(super) fn done(window: HWND, code: u32, job: Job) {
    // SAFETY: a message to our window (gone: not delivered).
    unsafe { PostMessageW(window, DONE, code as WPARAM, job as LPARAM) };
}

/// What the window shows, with what is typed in.
fn chosen(window: HWND) -> Choices {
    let (exe, extra) = (text(window, EXE), text(window, EXTRA));
    with(|s| {
        s.choices.exe = exe.trim().trim_matches('"').to_owned();
        s.choices.extra = extra.trim().to_owned();
        s.choices.clone()
    })
    .unwrap_or_default()
}

fn show(window: HWND, c: Choices) {
    set_text(window, EXE, &c.exe);
    set_text(window, EXTRA, &c.extra);
    with(|s| s.choices = c);
    again(window);
}

fn browse(window: HWND) {
    let mut file = vec![0u16; 1024];
    let filter = wide(&format!("The game ({TITLE})\0{TITLE}\0Programs\0*.exe\0"));
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: window,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: a filled description whose buffers outlive the call.
    if unsafe { GetOpenFileNameW(&mut dialog) } != 0 {
        let n = file.iter().position(|&c| c == 0).unwrap_or(0);
        let picked = String::from_utf16_lossy(&file[..n]);
        set_text(window, EXE, &picked);
        with(|s| {
            s.choices.exe = picked;
            if s.status.starts_with("Choose the game") {
                s.status = "Ready.".to_owned();
            }
        });
        again(window);
    }
}

/// The visible widget at `(x, y)` (96-DPI logical coordinates) for `tab`.
fn under(tab: Tab, x: i32, y: i32) -> Option<usize> {
    WIDGETS.iter().position(|w| {
        (w.scope == Scope::Global || w.scope == Scope::Tab(tab))
            && (w.at[0]..w.at[0] + w.at[2]).contains(&x)
            && (w.at[1]..w.at[1] + w.at[3]).contains(&y)
    })
}

fn pressed(window: HWND, n: usize, x: i32, back: bool) {
    let w = &WIDGETS[n];
    if !with(|s| usable(w.what, &s.choices, s.progress.is_some())).unwrap_or(false) {
        return;
    }
    match w.kind {
        Kind::Tab => {
            if let Some(tab) = tab_of(w.what) {
                switch_tab(window, tab);
            }
            return;
        }
        Kind::WinBtn => {
            // SAFETY: our own window.
            unsafe {
                match w.what {
                    What::Minimize => {
                        ShowWindow(window, SW_MINIMIZE);
                    }
                    What::Close => {
                        PostMessageW(window, WM_CLOSE, 0, 0);
                    }
                    _ => {}
                }
            }
            return;
        }
        Kind::HomePill => {
            let missing = with(|s| !Path::new(&s.choices.exe).is_file()).unwrap_or(false);
            if missing {
                browse(window);
            } else {
                switch_tab(window, Tab::Graphics);
            }
            return;
        }
        Kind::BottomLink => {
            if with(|s| s.progress.is_some()).unwrap_or(false) {
                return;
            }
            let missing = with(|s| !Path::new(&s.choices.exe).is_file()).unwrap_or(false);
            if missing {
                browse(window);
            } else {
                switch_tab(window, Tab::Tools);
            }
            return;
        }
        Kind::Step => {
            // Clicking the left arrow (`‹`) steps back; clicking the right arrow (`›`) or value steps forward.
            let left_arrow = x >= w.at[0] + w.at[2] - 50 && x < w.at[0] + w.at[2] - 26;
            let back = back || left_arrow;
            with(|s| {
                s.selected = Some(n);
                let (all, at) = values(w.what, &s.choices);
                let len = all.len().max(1);
                choose(w.what, if back { (at + len - 1) % len } else { (at + 1) % len }, &mut s.choices);
            });
        }
        Kind::Switch => {
            with(|s| {
                s.selected = Some(n);
                if let Some(b) = switch_of(w.what, &mut s.choices) {
                    *b = !*b;
                }
            });
            if matches!(w.what, What::Fast | What::GpuOpt) {
                refresh_cache(window);
            }
        }
        Kind::Button => act(window, w.what),
    }
    again(window);
}

fn act(window: HWND, what: What) {
    let jobs = match what {
        What::Browse => return browse(window),
        What::Defaults => {
            let exe = chosen(window).exe;
            show(window, Choices { exe, ..Choices::default() });
            refresh_cache(window);
            return;
        }
        What::Safe => {
            with(|s| {
                let c = &mut s.choices;
                (c.fast, c.stream, c.soft, c.gpu_opt, c.inplace) = (false, false, false, false, 0);
            });
            refresh_cache(window);
            return;
        }
        What::ToolsLogs => {
            if let Result::Ok(home) = home() {
                let _ = std::fs::create_dir_all(home.join("logs"));
                let _ = std::process::Command::new("explorer.exe").arg(home.join("logs")).spawn();
            }
            return;
        }
        What::Shaders => vec![Job::Shaders],
        What::Warm => vec![Job::Warm],
        What::WarmAll => vec![Job::WarmAll],
        What::Play if with(|s| s.progress.is_some()).unwrap_or(false) => {
            cancel();
            status(window, "Cancelling...");
            return;
        }
        What::Play if with(|s| s.choices.prepare).unwrap_or(false) => vec![Job::Shaders, Job::Warm, Job::Play],
        What::Play => vec![Job::Play],
        _ => return,
    };
    let c = chosen(window);
    if !Path::new(&c.exe).is_file() {
        return say(window, &format!("Choose the game's {TITLE} first (or put this program into its folder)."));
    }
    if let Err(e) = keep(&c) {
        say(window, &format!("The settings could not be saved: {e:#}"));
    }
    start(window, jobs, c);
}

unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let place = || {
        let dpi = DPI.load(Ordering::Relaxed) as i32;
        let [x, y] = [l & 0xffff, l >> 16 & 0xffff].map(|v| i32::from(v as u16 as i16) * 96 / dpi);
        (x, y)
    };
    match message {
        WM_PAINT => {
            paint(window);
            0
        }
        WM_ERASEBKGND => 1,
        WM_MOUSEMOVE => {
            let (x, y) = place();
            let now = with(|s| under(s.tab, x, y)).flatten();
            let changed = with(|s| {
                let prev = std::mem::replace(&mut s.hot, now);
                if let Some(i) = now
                    && WIDGETS[i].scope == Scope::Tab(s.tab)
                    && matches!(WIDGETS[i].kind, Kind::Step | Kind::Switch | Kind::Button)
                {
                    s.selected = Some(i);
                }
                prev != now
            })
            .unwrap_or(false);
            if changed {
                again(window);
            }
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: window,
                dwHoverTime: 0,
            };
            // SAFETY: a filled description of our window.
            unsafe { TrackMouseEvent(&mut track) };
            0
        }
        MOUSE_LEAVE => {
            with(|s| s.hot = None);
            again(window);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN => {
            let (x, y) = place();
            // SAFETY: our window.
            unsafe { SetFocus(window) };
            let hit = with(|s| under(s.tab, x, y)).flatten();
            if let Some(n) = hit {
                let back = message == WM_RBUTTONDOWN;
                if !back || WIDGETS[n].kind == Kind::Step {
                    pressed(window, n, x, back);
                }
            } else if message == WM_LBUTTONDOWN && y < TOP_H {
                // Drag the frameless launcher by any empty region of the top bar.
                // SAFETY: standard Win32 title-bar drag initiation for our window.
                unsafe {
                    ReleaseCapture();
                    SendMessageW(window, WM_NCLBUTTONDOWN, HTCAPTION as WPARAM, 0);
                }
            }
            0
        }
        WM_SETCURSOR if (l & 0xffff) as u32 == HTCLIENT => {
            if w as HWND != window {
                // SAFETY: let child EDIT controls keep their I-beam cursor.
                return unsafe { DefWindowProcW(window, message, w, l) };
            }
            let mut at = POINT::default();
            // SAFETY: pointer position in our window's client space.
            let hand = unsafe {
                GetCursorPos(&mut at);
                ScreenToClient(window, &mut at);
                let dpi = DPI.load(Ordering::Relaxed) as i32;
                let (cx, cy) = (at.x * 96 / dpi, at.y * 96 / dpi);
                with(|s| {
                    under(s.tab, cx, cy).is_some_and(|n| {
                        let w = &WIDGETS[n];
                        if w.what == What::StatusArea && s.progress.is_some() {
                            return false;
                        }
                        usable(w.what, &s.choices, s.progress.is_some())
                    })
                })
                .unwrap_or(false)
            };
            // SAFETY: a standard system cursor.
            unsafe { SetCursor(LoadCursorW(null_mut(), if hand { IDC_HAND } else { IDC_ARROW })) };
            1
        }
        WM_CTLCOLOREDIT => {
            static BRUSH: OnceLock<usize> = OnceLock::new();
            // SAFETY: the edit's own device context; a brush for the process's life.
            unsafe {
                SetTextColor(w as HDC, colour(INK));
                SetBkColor(w as HDC, colour(FIELD_RGB));
                *BRUSH.get_or_init(|| CreateSolidBrush(colour(FIELD_RGB)) as usize) as LRESULT
            }
        }
        WM_COMMAND if (w >> 16) as u32 == EN_CHANGE => {
            // Keep bottom bar status live as the user edits the game path.
            let id = (w & 0xffff) as i32;
            if id == EXE {
                let exe = text(window, EXE);
                with(|s| s.choices.exe = exe.trim().trim_matches('"').to_owned());
                again(window);
            }
            0
        }
        WM_KEYDOWN if w == usize::from(VK_RETURN) => {
            if !BUSY.load(Ordering::Acquire) {
                act(window, What::Play);
            }
            0
        }
        WM_KEYDOWN if w == usize::from(VK_ESCAPE) => {
            let on_home = with(|s| s.tab == Tab::Home).unwrap_or(true);
            if on_home {
                // SAFETY: a message to our window.
                unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
            } else {
                switch_tab(window, Tab::Home);
            }
            0
        }
        WM_KEYDOWN if w == usize::from(b'Q') || w == usize::from(b'E') => {
            if let Some(cur) = with(|s| s.tab) {
                switch_tab(window, if w == usize::from(b'Q') { cur.prev() } else { cur.next() });
            }
            0
        }
        DONE => {
            let (code, play) = (w as u32, l == Job::Play as LPARAM);
            show(window, kept());
            refresh_cache(window);
            // SAFETY: our window.
            unsafe {
                ShowWindow(window, SW_SHOW);
                SetForegroundWindow(window);
            }
            match code {
                0 => status(window, if play { "The game has ended." } else { "Done." }),
                CANCELLED_CODE => status(window, "Cancelled."),
                u32::MAX => status(window, "Not started."),
                _ => status(window, &format!("Ended with {code:#010X}. Check logs: launcher-output.txt and the newest play log.")),
            }
            0
        }
        WM_CLOSE => {
            if BUSY.load(Ordering::Acquire) {
                let msg = if with(|s| s.progress.is_some()).unwrap_or(false) {
                    "A shader or pipeline build is running. Click CANCEL first, or wait for it to finish."
                } else {
                    "Wait until what is running has ended (or close its window)."
                };
                say(window, msg);
                return 0;
            }
            let _ = keep(&chosen(window));
            // SAFETY: our window.
            unsafe { DestroyWindow(window) };
            0
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        // SAFETY: as the system called us.
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

/// The two editable fields (shown only on the tab that owns them).
fn edits(window: HWND) {
    for (id, [x, y, w, h], size, hint) in [
        (EXE, [54, 117, 494, 18], 14, "game_scarlett_master.exe"),
        (EXTRA, [54, 474, 616, 18], 13, "VICTORY_NAME=value; VICTORY_OTHER=value"),
    ] {
        // SAFETY: a control in our window, with a font for the process's life.
        unsafe {
            let edit = CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                wide("").as_ptr(),
                WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32,
                px(x),
                px(y),
                px(w),
                px(h),
                window,
                id as usize as _,
                GetModuleHandleW(null()),
                null(),
            );
            let font = CreateFontW(-px(size), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
            SendMessageW(edit, WM_SETFONT, font as usize, 1);
            SendMessageW(edit, EM_SETCUEBANNER, 1, wide(hint).as_ptr() as isize);
            EnableWindow(edit, 1);
        }
    }
}

/// Shows the launcher until it is closed.
pub(super) fn run() -> Result<()> {
    let mut processes = [0u32; 4];
    let mut token = 0;
    let startup = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
    // SAFETY: a buffer of that length. Started from Explorer the console is
    // ours alone, and not needed. GDI+ for the life of the process.
    unsafe {
        if GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) == 1 {
            FreeConsole();
        }
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        DPI.store(GetDpiForSystem().max(96), Ordering::Relaxed);
        anyhow::ensure!(GdiplusStartup(&mut token, &startup, null_mut()) == Ok, "GDI+ could not be started");
    }
    let first = kept();
    let ready = if first.exe.is_empty() { "Choose the game's executable to begin." } else { "Ready." };
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State {
        choices: first.clone(),
        tab: Tab::Home,
        hot: None,
        selected: None,
        status: ready.to_owned(),
        cache: CacheHealth::Checking,
        progress: None,
    });
    let class = wide("ReVIctoryLauncher");
    // SAFETY: a window class and frameless launcher window; messages are handled on this thread.
    unsafe {
        let instance = GetModuleHandleW(null());
        let description = WNDCLASSW {
            style: CS_DBLCLKS | CS_DROPSHADOW,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        anyhow::ensure!(RegisterClassW(&description) != 0, "the launcher's window class was refused");
        let style = WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU | WS_CLIPCHILDREN;
        let (w, h) = (px(WIDTH), px(HEIGHT));
        let x = (GetSystemMetrics(SM_CXSCREEN) - w) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - h) / 2;
        let name = wide("ReVIctory");
        let window =
            CreateWindowExW(0, class.as_ptr(), name.as_ptr(), style, x, y, w, h, null_mut(), null_mut(), instance, null());
        anyhow::ensure!(!window.is_null(), "the launcher's window could not be made");
        // Windows 11 rounded corners + dark dusk-plum border.
        let corner_round = 2i32; // DWMWCP_ROUND
        let border = colour(0x4a2968);
        DwmSetWindowAttribute(window, 33, (&raw const corner_round).cast(), 4);
        DwmSetWindowAttribute(window, 34, (&raw const border).cast(), 4);
        edits(window);
        sync_edits(window, Tab::Home);
        show(window, first);
        refresh_cache(window);
        ShowWindow(window, SW_SHOW);
        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            // Return and Escape in a text field go to the window; Q/E stay free for typing.
            if message.message == WM_KEYDOWN
                && message.hwnd != window
                && (message.wParam == usize::from(VK_RETURN) || message.wParam == usize::from(VK_ESCAPE))
            {
                SendMessageW(window, WM_KEYDOWN, message.wParam, message.lParam);
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Result::Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_lies_over_anything_else_or_outside() {
        for tab in Tab::ALL {
            let visible: Vec<(usize, &Widget)> = WIDGETS
                .iter()
                .enumerate()
                .filter(|(_, w)| w.scope == Scope::Global || w.scope == Scope::Tab(tab))
                .collect();
            for (pos, &(n, a)) in visible.iter().enumerate() {
                let [x, y, w, h] = a.at;
                assert!(x >= 0 && y >= 0 && x + w <= WIDTH && y + h <= HEIGHT, "{tab:?} {:?}", a.what);
                for &(_, b) in &visible[pos + 1..] {
                    let apart = x + w <= b.at[0]
                        || b.at[0] + b.at[2] <= x
                        || y + h <= b.at[1]
                        || b.at[1] + b.at[3] <= y;
                    assert!(apart, "{tab:?}: {:?} and {:?}", a.what, b.what);
                }
                assert_eq!(under(tab, x + w / 2, y + h / 2), Some(n), "{tab:?} {:?}", a.what);
            }
        }
    }

    #[test]
    fn values_are_gone_through() {
        let mut c = Choices::default();
        for what in [
            What::Fsr,
            What::FsrVersion,
            What::FramegenVersion,
            What::Cap,
            What::Console,
            What::Inplace,
            What::Threads,
        ] {
            let all = values(what, &c).0.len();
            for at in 0..all {
                choose(what, at, &mut c);
                assert_eq!(values(what, &c).1, at, "{what:?}");
            }
        }
        // One of the menu's own is shown, and left by the next press.
        c.cap = "20.000".into();
        assert_eq!(values(What::Cap, &c).0.last().unwrap(), "50 fps");
    }

    #[test]
    fn embedded_assets_decode_and_tabs_render() {
        let mut token = 0;
        let startup = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        // SAFETY: initialize GDI+ for headless bitmap verification.
        unsafe {
            assert_eq!(GdiplusStartup(&mut token, &startup, null_mut()), Ok);
        }
        let a = assets();
        assert_eq!((a.background, a.logo), (0, 0), "no pictures are embedded");

        let dump_dir = std::env::var_os("VICTORY_LAUNCHER_SHOTS").map(std::path::PathBuf::from);
        let sample = Choices {
            exe: r"C:\Games\GTA6\game_scarlett_master.exe".into(),
            fsr: 1,
            fsr4: true,
            framegen: true,
            cap: "16.667".into(),
            ..Choices::default()
        };

        for tab in Tab::ALL {
            let state = State {
                choices: sample.clone(),
                tab,
                hot: None,
                selected: first_inspectable(tab),
                status: "Ready.".into(),
                cache: CacheHealth::Warm(crate::launcher::CacheCounts {
                    shaders_fresh: true,
                    shaders_any: true,
                    shaders_count: 15_000,
                    used_total: 2_100,
                    used_missing: 0,
                    known_total: 84_000,
                    known_missing: 81_900,
                }),
                progress: None,
            };
            // SAFETY: render into a 32-bit DIB section via our exact `draw()` path.
            unsafe {
                let screen = GetDC(null_mut());
                let dc = CreateCompatibleDC(screen);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: WIDTH,
                        biHeight: -HEIGHT,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits: *mut c_void = null_mut();
                let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
                assert!(!dib.is_null() && !bits.is_null());
                let old = SelectObject(dc, dib);
                SetBkMode(dc, TRANSPARENT as i32);
                let mut graphics = null_mut();
                assert_eq!(GdipCreateFromHDC(dc, &mut graphics), Ok);
                GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
                GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
                let canvas = Canvas { graphics, dc };
                draw(&canvas, &state);
                GdipDeleteGraphics(graphics);
                GdiFlush();

                if let Some(dir) = &dump_dir {
                    let _ = std::fs::create_dir_all(dir);
                    let len = (WIDTH * HEIGHT * 4) as usize;
                    let raw = std::slice::from_raw_parts(bits as *const u8, len);
                    let name = format!("{tab:?}.bgra").to_ascii_lowercase();
                    let _ = std::fs::write(dir.join(name), raw);
                }

                SelectObject(dc, old);
                DeleteObject(dib);
                DeleteDC(dc);
                ReleaseDC(null_mut(), screen);
            }
        }

        // Also exercise the stale-cache alert and live progress bar + CANCEL button paths.
        for extra_state in [
            State {
                choices: sample.clone(),
                tab: Tab::Tools,
                hot: None,
                selected: first_inspectable(Tab::Tools),
                status: "Ready.".into(),
                cache: CacheHealth::NeedsWork(crate::launcher::CacheCounts {
                    shaders_fresh: false,
                    shaders_any: true,
                    shaders_count: 0,
                    used_total: 2_100,
                    used_missing: 1_842,
                    known_total: 84_000,
                    known_missing: 84_000,
                }),
                progress: None,
            },
            State {
                choices: sample,
                tab: Tab::Home,
                hot: None,
                selected: None,
                status: "Warming the pipelines you have used ...".into(),
                cache: CacheHealth::Checking,
                progress: Some(Progress {
                    step: 2,
                    steps: 2,
                    title: "Warming the pipelines you have used".into(),
                    done: 1_280,
                    total: 2_000,
                    detail: "1,280 / 2,000  \u{00b7}  420 cached, 860 compiled  \u{00b7}  14s".into(),
                }),
            },
        ] {
            // SAFETY: headless 32-bit DIB render of the extra UI states.
            unsafe {
                let screen = GetDC(null_mut());
                let dc = CreateCompatibleDC(screen);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: WIDTH,
                        biHeight: -HEIGHT,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits: *mut c_void = null_mut();
                let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
                assert!(!dib.is_null() && !bits.is_null());
                let old = SelectObject(dc, dib);
                SetBkMode(dc, TRANSPARENT as i32);
                let mut graphics = null_mut();
                assert_eq!(GdipCreateFromHDC(dc, &mut graphics), Ok);
                GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
                GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
                let canvas = Canvas { graphics, dc };
                draw(&canvas, &extra_state);
                GdipDeleteGraphics(graphics);
                GdiFlush();
                SelectObject(dc, old);
                DeleteObject(dib);
                DeleteDC(dc);
                ReleaseDC(null_mut(), screen);
            }
        }
    }
}
