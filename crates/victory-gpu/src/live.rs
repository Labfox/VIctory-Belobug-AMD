//! Switches that can change while the title runs: each starts from its
//! `VICTORY_*` variable (read on first use, as before) and is then an
//! atomic the code reads where it acts, which the overlay's menu sets
//! ([`entries`]; each change logs "menu: NAME = VALUE"). The other switches
//! are read once at the start and the menu only shows them.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

/// An on/off switch.
pub(crate) struct LiveBool {
    pub(crate) name: &'static str,
    init: fn() -> bool,
    /// 0: not read yet; 1: off; 2: on.
    state: AtomicU8,
    /// 0: not read yet; 1: off; 2: on.
    start: AtomicU8,
}

impl LiveBool {
    pub(crate) const fn new(name: &'static str, init: fn() -> bool) -> LiveBool {
        LiveBool { name, init, state: AtomicU8::new(0), start: AtomicU8::new(0) }
    }

    fn begin(&self) -> u8 {
        let at_start = 1 + u8::from((self.init)());
        let _ = self.start.compare_exchange(0, at_start, Relaxed, Relaxed);
        let _ = self.state.compare_exchange(0, at_start, Relaxed, Relaxed);
        self.state.load(Relaxed)
    }

    #[inline]
    pub(crate) fn get(&self) -> bool {
        match self.state.load(Relaxed) {
            0 => self.begin() == 2,
            s => s == 2,
        }
    }

    /// What the run started with.
    pub(crate) fn start(&self) -> bool {
        self.get();
        self.start.load(Relaxed) == 2
    }

    /// Sets it without a line (a hotkey that says its own).
    pub(crate) fn store(&self, on: bool) {
        self.get();
        self.state.store(1 + u8::from(on), Relaxed);
    }

    /// Sets it from the menu.
    pub(crate) fn set(&self, on: bool) {
        if self.get() != on {
            self.store(on);
            tracing::info!("menu: {} = {}", self.name, u8::from(on));
        }
    }
}

/// A number.
pub(crate) struct LiveF32 {
    pub(crate) name: &'static str,
    init: fn() -> f32,
    /// The f32's bits; above `u32::MAX`: not read yet.
    bits: AtomicU64,
    start: AtomicU64,
}

const UNREAD: u64 = u64::MAX;

impl LiveF32 {
    pub(crate) const fn new(name: &'static str, init: fn() -> f32) -> LiveF32 {
        LiveF32 { name, init, bits: AtomicU64::new(UNREAD), start: AtomicU64::new(UNREAD) }
    }

    fn begin(&self) -> u64 {
        let at_start = u64::from((self.init)().to_bits());
        let _ = self.start.compare_exchange(UNREAD, at_start, Relaxed, Relaxed);
        let _ = self.bits.compare_exchange(UNREAD, at_start, Relaxed, Relaxed);
        self.bits.load(Relaxed)
    }

    #[inline]
    pub(crate) fn get(&self) -> f32 {
        let bits = match self.bits.load(Relaxed) {
            UNREAD => self.begin(),
            bits => bits,
        };
        f32::from_bits(bits as u32)
    }

    pub(crate) fn start(&self) -> f32 {
        self.get();
        f32::from_bits(self.start.load(Relaxed) as u32)
    }

    pub(crate) fn store(&self, v: f32) {
        self.get();
        self.bits.store(u64::from(v.to_bits()), Relaxed);
    }

    pub(crate) fn set(&self, v: f32) {
        if self.get() != v {
            self.store(v);
            tracing::info!("menu: {} = {}", self.name, v);
        }
    }
}

fn env_f32(name: &str) -> Option<f32> {
    std::env::var(name).ok()?.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

/// The stand-in's level for the indirect light (`crate::ambient`): the
/// estimate's share or the constant, whichever `VICTORY_AMBIENT` set.
pub(crate) static AMBIENT_LEVEL: LiveF32 = LiveF32::new("VICTORY_AMBIENT", ambient_at_start);

#[cfg(windows)]
fn ambient_at_start() -> f32 {
    crate::ambient::level_at_start()
}

#[cfg(not(windows))]
fn ambient_at_start() -> f32 {
    0.0
}

/// The stand-in reads the camera's near plane and vertical field of view from
/// each view's constants (`crate::ambient`, `VICTORY_AMBIENT_CAMERA`; on, `0`
/// or `off`: the fixed 0.1 m and 0.45 as before).
pub(crate) static AMBIENT_CAMERA: LiveBool = LiveBool::new("VICTORY_AMBIENT_CAMERA", || {
    std::env::var("VICTORY_AMBIENT_CAMERA").map_or(true, |v| !matches!(v.trim(), "0" | "off"))
});

/// The creases' shade is on.
pub(crate) static AMBIENT_SHADED: LiveBool = LiveBool::new("VICTORY_AMBIENT_SHADE on", || true);
/// The creases' shade: strength and radius in metres (`VICTORY_AMBIENT_SHADE`).
pub(crate) static AMBIENT_STRENGTH: LiveF32 = LiveF32::new("VICTORY_AMBIENT_SHADE strength", || shade_set()[0]);
pub(crate) static AMBIENT_RADIUS: LiveF32 = LiveF32::new("VICTORY_AMBIENT_SHADE radius", || shade_set()[1]);
/// The most the air scatters, as a multiple of the light around (0: what the
/// title has; `VICTORY_AMBIENT_AIR`).
pub(crate) static AMBIENT_AIR: LiveF32 =
    LiveF32::new("VICTORY_AMBIENT_AIR", || env_f32("VICTORY_AMBIENT_AIR").filter(|v| *v > 0.0).unwrap_or(0.0));
/// The most the alpha light froxels hold indoors (glass, smoke, particles and
/// haze), as a multiple of the light around (`VICTORY_AMBIENT_ALPHA`, default 2;
/// `0` or `off`: what the title has).
pub(crate) static AMBIENT_ALPHA: LiveF32 = LiveF32::new("VICTORY_AMBIENT_ALPHA", alpha_at_start);

#[cfg(windows)]
fn alpha_at_start() -> f32 {
    crate::ambient::alpha_at_start()
}

#[cfg(not(windows))]
fn alpha_at_start() -> f32 {
    0.0
}
/// How fast the slow mean of the light around follows (time constant in ms;
/// 0: 0.04 of the way a frame) and the factor of a change taken at once
/// (`VICTORY_AMBIENT_SETTLE=<ms>,<jump>`).
pub(crate) static AMBIENT_SETTLE_MS: LiveF32 = LiveF32::new("VICTORY_AMBIENT_SETTLE ms", || settle_set()[0]);
pub(crate) static AMBIENT_JUMP: LiveF32 = LiveF32::new("VICTORY_AMBIENT_SETTLE jump", || settle_set()[1]);

/// The reflections' stand-in (`crate::ambient`, `VICTORY_REFLECT_STANDIN`):
/// the estimate's share (0: the title's reflections), the most a pixel
/// reflects as a multiple of it (`VICTORY_REFLECT_STANDIN_MOST`, 2) and the
/// least (`VICTORY_REFLECT_STANDIN_LEAST`, 0).
pub(crate) static REFLECT_LEVEL: LiveF32 = LiveF32::new("VICTORY_REFLECT_STANDIN", reflect_at_start);
/// The glass reflections' stand-in (`crate::ambient`, `VICTORY_REFLECT_GLASS`,
/// on by default at 1; `0` or `off`: off; shares limit/floor/sky-lit test with
/// opaque).
pub(crate) static REFLECT_GLASS: LiveF32 = LiveF32::new("VICTORY_REFLECT_GLASS", glass_reflect_at_start);
/// The water reflections' stand-in (`crate::ambient`, `VICTORY_REFLECT_WATER`,
/// on by default at 1; `0` or `off`: off; shares limit/floor/sky-lit test with
/// opaque).
pub(crate) static REFLECT_WATER: LiveF32 = LiveF32::new("VICTORY_REFLECT_WATER", water_reflect_at_start);
/// Post-`CS_RayMiss` reflection bound (`crate::ambient`, `VICTORY_REFLECT_RAYMISS`,
/// on by default at 1; `0` or `off`: off; bounds missed rays at half-res before
/// spatial/temporal denoising using the ray's own packed direction).
pub(crate) static REFLECT_RAYMISS: LiveF32 = LiveF32::new("VICTORY_REFLECT_RAYMISS", raymiss_reflect_at_start);
/// Secondary views' ambient stand-in (`crate::ambient`, `VICTORY_AMBIENT_SECONDARY`,
/// on by default at 1; `0` or `off`: off; pause menu, wardrobe, and mirrors via
/// `CS_ApplyProbeIrradiance`).
pub(crate) static AMBIENT_SECONDARY: LiveF32 = LiveF32::new("VICTORY_AMBIENT_SECONDARY", secondary_at_start);
/// Off-screen local light gathering (`crate::ambient`, `VICTORY_AMBIENT_LIGHTS`,
/// on by default at 1; `0` or `off`: off; injects nearby behind-camera lamps and
/// signs from the title's uploaded light list into the ambient estimate).
pub(crate) static AMBIENT_LIGHTS: LiveF32 = LiveF32::new("VICTORY_AMBIENT_LIGHTS", lights_at_start);
/// Depth-buffer ray march for laser sights (`crate::ambient`, `VICTORY_LASER_DEPTH`,
/// on by default; `0` or `off`: off).
pub(crate) static LASER_DEPTH: LiveBool = LiveBool::new("VICTORY_LASER_DEPTH", || {
    std::env::var("VICTORY_LASER_DEPTH").map_or(true, |v| !matches!(v.trim(), "0" | "off"))
});
/// Depth-buffer collision stand-in for GPU particles (`crate::ambient`,
/// `VICTORY_PARTICLE_DEPTH`, on by default; `0` or `off`: off).
pub(crate) static PARTICLE_DEPTH: LiveBool = LiveBool::new("VICTORY_PARTICLE_DEPTH", || {
    std::env::var("VICTORY_PARTICLE_DEPTH").map_or(true, |v| !matches!(v.trim(), "0" | "off"))
});
pub(crate) static REFLECT_MOST: LiveF32 = LiveF32::new("VICTORY_REFLECT_STANDIN_MOST", || {
    env_f32("VICTORY_REFLECT_STANDIN_MOST").filter(|v| *v >= 0.0).unwrap_or(2.0)
});
pub(crate) static REFLECT_LEAST: LiveF32 = LiveF32::new("VICTORY_REFLECT_STANDIN_LEAST", || {
    env_f32("VICTORY_REFLECT_STANDIN_LEAST").filter(|v| *v >= 0.0).unwrap_or(0.0)
});
/// The reflections' stand-in counts a view as out of doors (where the
/// title's reflections stay) only where the title's own diffuse light is
/// the sky's, a fair part of what its sky probe gives (`crate::ambient`,
/// `VICTORY_REFLECT_SKYLIT`; on, `0` or `off`: by sky in the view or the
/// title's light against the screen's alone, as before).
pub(crate) static REFLECT_SKYLIT: LiveBool = LiveBool::new("VICTORY_REFLECT_SKYLIT", || {
    std::env::var("VICTORY_REFLECT_SKYLIT").map_or(true, |v| !matches!(v.trim(), "0" | "off"))
});
/// Reflections and alpha froxels evaluate the outdoors/sky-lit gate per place
/// from the smoothed local title diffuse light (`crate::ambient`,
/// `VICTORY_AMBIENT_LOCAL_GATE`; on, `0` or `off`: whole-view median as before).
pub(crate) static AMBIENT_LOCAL_GATE: LiveBool = LiveBool::new("VICTORY_AMBIENT_LOCAL_GATE", || {
    std::env::var("VICTORY_AMBIENT_LOCAL_GATE").map_or(true, |v| !matches!(v.trim(), "0" | "off"))
});

#[cfg(windows)]
fn reflect_at_start() -> f32 {
    crate::ambient::reflect_at_start()
}

#[cfg(not(windows))]
fn reflect_at_start() -> f32 {
    0.0
}

#[cfg(windows)]
fn glass_reflect_at_start() -> f32 {
    crate::ambient::glass_reflect_at_start()
}

#[cfg(not(windows))]
fn glass_reflect_at_start() -> f32 {
    0.0
}

#[cfg(windows)]
fn water_reflect_at_start() -> f32 {
    crate::ambient::water_reflect_at_start()
}

#[cfg(not(windows))]
fn water_reflect_at_start() -> f32 {
    0.0
}

#[cfg(windows)]
fn raymiss_reflect_at_start() -> f32 {
    crate::ambient::raymiss_reflect_at_start()
}

#[cfg(not(windows))]
fn raymiss_reflect_at_start() -> f32 {
    0.0
}

#[cfg(windows)]
fn secondary_at_start() -> f32 {
    crate::ambient::secondary_at_start()
}

#[cfg(not(windows))]
fn secondary_at_start() -> f32 {
    0.0
}

#[cfg(windows)]
fn lights_at_start() -> f32 {
    crate::ambient::lights_at_start()
}

#[cfg(not(windows))]
fn lights_at_start() -> f32 {
    0.0
}

fn shade_set() -> [f32; 2] {
    // With real camera distances (near 0.05 m in play instead of the old fixed
    // 0.1 m), 0.3 m in real metres matches the reach 0.6 m had before.
    let default_radius = if AMBIENT_CAMERA.start() { 0.3 } else { 0.6 };
    let mut shade = [1.0, default_radius];
    let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
    for (to, v) in shade.iter_mut().zip(set.split(',')) {
        if let Ok(v) = v.trim().parse() {
            *to = v;
        }
    }
    shade
}

fn settle_set() -> [f32; 2] {
    let set = std::env::var("VICTORY_AMBIENT_SETTLE").unwrap_or_else(|_| "250,3".to_owned());
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok());
    let ms = parts.next().flatten().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0);
    let jump = parts.next().flatten().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(3.0);
    [ms, jump]
}

/// Our frame clock's interval in place of the title's (`crate::frame`,
/// `VICTORY_FRAME_INTERVAL_MS`): whether it is used, and the milliseconds.
pub(crate) static FRAME_INTERVAL_SET: LiveBool =
    LiveBool::new("VICTORY_FRAME_INTERVAL_MS set", || crate::frame::asked().is_some());
pub(crate) static FRAME_INTERVAL_MS: LiveF32 = LiveF32::new("VICTORY_FRAME_INTERVAL_MS", || {
    crate::frame::asked().map_or(33.333, |d| d.as_secs_f32() * 1000.0)
});
/// The waiting for host pipelines allowed per title frame
/// (`crate::pipeline` make, `VICTORY_PIPELINE_WAIT_MS`).
pub(crate) static PIPELINE_WAIT_MS: LiveF32 = LiveF32::new("VICTORY_PIPELINE_WAIT_MS", || {
    let millis = std::env::var("VICTORY_PIPELINE_WAIT_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(500);
    tracing::info!(millis, "host pipeline wait budget per frame");
    millis as f32
});
/// Texture refreshes (`crate::texture`): not waiting for the runtime's
/// remapping, and hot textures.
pub(crate) static TEXTURE_NO_WAIT: LiveBool =
    LiveBool::new("VICTORY_TEXTURE_NO_WAIT", || std::env::var_os("VICTORY_TEXTURE_NO_WAIT").is_some_and(|v| v == "1"));
pub(crate) static TEXTURE_HOT: LiveBool =
    LiveBool::new("VICTORY_TEXTURE_HOT", || std::env::var_os("VICTORY_TEXTURE_HOT").is_none_or(|v| v != "0"));
/// The overlay's size (`VICTORY_OVERLAY_SCALE`).
pub(crate) static OVERLAY_SCALE: LiveF32 = LiveF32::new("VICTORY_OVERLAY_SCALE", || {
    env_f32("VICTORY_OVERLAY_SCALE").filter(|v| (0.25..=4.0).contains(v)).unwrap_or(1.0)
});

/// The startup card (`VICTORY_STARTUP_CARD` if set; else what the menu
/// saved last; off by default: the user found it in the way). Saved when
/// changed in the menu.
pub(crate) static STARTUP_CARD: LiveBool = LiveBool::new("VICTORY_STARTUP_CARD", || {
    match std::env::var_os("VICTORY_STARTUP_CARD") {
        Some(v) => v != "0",
        None => crate::overlay::saved("startup_card").is_some_and(|v| v == "1"),
    }
});

fn startup_card_changed() {
    crate::overlay::save("startup_card", if STARTUP_CARD.get() { "1" } else { "0" });
}

/// FSR frame generation (`crate::framegen`): `VICTORY_FSR_FRAMEGEN` if set;
/// else what the menu saved last; off by default. It switches live once the
/// swap chain is FFX's (made at the start when asked for and the DLL is
/// there); otherwise a change applies at the next start. Saved when changed
/// in the menu.
pub(crate) static FRAMEGEN: LiveBool = LiveBool::new("VICTORY_FSR_FRAMEGEN", crate::framegen::asked);

fn framegen_changed() {
    crate::overlay::save("fsr_framegen", if FRAMEGEN.get() { "1" } else { "0" });
}

/// The menu's Cheats tab (`VICTORY_CHEATS` if set; else what the menu saved
/// last; off by default). Saved when changed in the menu.
pub(crate) static CHEATS: LiveBool = LiveBool::new("VICTORY_CHEATS", || match std::env::var_os("VICTORY_CHEATS") {
    Some(v) => v != "0",
    None => crate::overlay::saved("cheats").is_some_and(|v| v == "1"),
});

fn cheats_changed() {
    crate::overlay::save("cheats", if CHEATS.get() { "1" } else { "0" });
}

/// What kind of value an entry has.
pub(crate) enum Kind {
    Bool(&'static LiveBool),
    /// With its range, the decimals shown and its unit ("ms", "×", "m"; ""
    /// for none).
    Number { value: &'static LiveF32, min: f32, max: f32, decimals: usize, unit: &'static str },
}

/// A switch the menu can change.
pub(crate) struct Entry {
    pub(crate) group: &'static str,
    /// What the menu calls it.
    pub(crate) label: &'static str,
    /// One or two sentences, shown when the pointer rests on it.
    pub(crate) description: &'static str,
    pub(crate) kind: Kind,
    /// Run after a change (makes it take effect where a read alone does not).
    pub(crate) apply: Option<fn()>,
}

impl Entry {
    pub(crate) fn name(&self) -> &'static str {
        match self.kind {
            Kind::Bool(b) => b.name,
            Kind::Number { value, .. } => value.name,
        }
    }

    /// Back to what the run started with.
    pub(crate) fn reset(&self) {
        match self.kind {
            Kind::Bool(b) => b.set(b.start()),
            Kind::Number { value, .. } => value.set(value.start()),
        }
        if let Some(apply) = self.apply {
            apply();
        }
    }

    /// Whether it differs from what the run started with.
    pub(crate) fn changed(&self) -> bool {
        match self.kind {
            Kind::Bool(b) => b.get() != b.start(),
            Kind::Number { value, .. } => value.get() != value.start(),
        }
    }
}

fn frame_interval_changed() {
    crate::frame::interval_changed();
}

const fn number(value: &'static LiveF32, min: f32, max: f32, decimals: usize, unit: &'static str) -> Kind {
    Kind::Number { value, min, max, decimals, unit }
}

/// The switches the menu can change, in the order shown.
pub(crate) fn entries() -> &'static [Entry] {
    static ENTRIES: [Entry; 30] = [
        Entry {
            group: "Lighting",
            label: "Indirect light",
            description: "The stand-in for the traced indirect light: the estimate's share, or the constant. 0 leaves the title's own output. F6 / F7 step it.",
            kind: number(&AMBIENT_LEVEL, 0.0, 3.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Real camera",
            description: "Read each view's near plane and vertical field of view from the game's view constants. Off: fixed 0.1 m and 0.45 as before.",
            kind: Kind::Bool(&AMBIENT_CAMERA),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Crease shading",
            description: "Darken the stand-in's light in corners and creases, from the scene's depth (F8).",
            kind: Kind::Bool(&AMBIENT_SHADED),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Crease strength",
            description: "How dark creases get.",
            kind: number(&AMBIENT_STRENGTH, 0.0, 3.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Crease radius",
            description: "How far around a point creases are looked for.",
            kind: number(&AMBIENT_RADIUS, 0.05, 3.0, 2, "m"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Air glow limit",
            description: "The most the air scatters, as a multiple of the light around (the brown veil at sunset). 0 keeps the title's.",
            kind: number(&AMBIENT_AIR, 0.0, 8.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Glass & smoke limit",
            description: "Bounds the alpha light froxels indoors (glass, smoke, particles, haze) to this multiple of the light around, leaving outdoors, windows and zeros alone. 0 keeps the title's.",
            kind: number(&AMBIENT_ALPHA, 0.0, 8.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Light settle time",
            description: "How fast the light around follows when you walk in or out. 0: a fixed share a frame, as before.",
            kind: number(&AMBIENT_SETTLE_MS, 0.0, 5000.0, 0, "ms"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Snap above",
            description: "A change of the light around by more than this factor is taken at once, as a new room is. 0: never.",
            kind: number(&AMBIENT_JUMP, 0.0, 20.0, 1, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Reflection stand-in",
            description: "Without traced rays reflections show the sky, indoors too. Above 0, what a surface reflects is held near the light the estimate has for the reflected direction (where that way is sky, the title's stays). 0 leaves the title's reflections. Needs the indirect light's estimate.",
            kind: number(&REFLECT_LEVEL, 0.0, 3.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Glass reflections",
            description: "Bounds reflections in glass indoors (windows, windscreens, bottles) using the same estimate and sky-lit test as opaque reflections. 0 keeps the title's.",
            kind: number(&REFLECT_GLASS, 0.0, 3.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Water reflections",
            description: "Bounds sky reflections in covered water (under bridges, piers, indoor pools) using the same estimate and sky-lit test as opaque reflections. 0 keeps the title's.",
            kind: number(&REFLECT_WATER, 0.0, 3.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Pre-denoise ray misses",
            description: "Bounds missed reflection rays right after CS_RayMiss (1280x720) before spatial and temporal denoising using each ray's own packed direction. Better normals on curved glass and water. 0 disables.",
            kind: number(&REFLECT_RAYMISS, 0.0, 3.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Off-screen local lights",
            description: "Adds nearby behind-camera lamps and signs from the title's uploaded light list into the ambient estimate so rooms stay warm when lamps leave the screen. 0 disables.",
            kind: number(&AMBIENT_LIGHTS, 0.0, 3.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Secondary views",
            description: "Fills black probe misses and bounds indoor sky spikes in views where screen probes do not run (pause menu, wardrobe, mirrors). 0 leaves the title's.",
            kind: number(&AMBIENT_SECONDARY, 0.0, 3.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Laser depth collisions",
            description: "Marches weapon laser sights against cached scene depth so beams stop at walls and obstacles instead of passing through geometry.",
            kind: Kind::Bool(&LASER_DEPTH),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Particle depth collisions",
            description: "Bounces ray-traced GPU particles (sparks, debris) off cached scene depth instead of passing through floors and walls.",
            kind: Kind::Bool(&PARTICLE_DEPTH),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Reflection limit",
            description: "The most a surface reflects, as a multiple of the light from the reflected direction. Lower: duller floors indoors.",
            kind: number(&REFLECT_MOST, 0.0, 10.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Reflection floor",
            description: "What is darker than this share of the light from the reflected direction is raised to it (reflections left black). 0: none.",
            kind: number(&REFLECT_LEAST, 0.0, 2.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Reflections: sky-lit test",
            description: "A view keeps the title's sky in its reflections (as out of doors) only where the game's own diffuse light is the sky's. Off: a room whose lamps light the screen, or with a window, may count as out of doors, and smooth surfaces there (eyes, glossy floors) reflect the sky.",
            kind: Kind::Bool(&REFLECT_SKYLIT),
            apply: None,
        },
        Entry {
            group: "Lighting",
            label: "Local outdoors gate",
            description: "Evaluate the outdoors and sky-lit gate per place from local diffuse light instead of a single whole-view median, so tunnel mouths, open garages and under-bridge water stay bounded while daylight outside stays untouched.",
            kind: Kind::Bool(&AMBIENT_LOCAL_GATE),
            apply: None,
        },
        Entry {
            group: "Frame pacing",
            label: "Frame rate cap",
            description: "Our frame clock and the game's own limiter go at the interval below, at once, and it is kept for later runs. Without VICTORY_FRAME_INTERVAL_MS at launch the game's own limiter stays at its rate, so only slowing down works.",
            kind: Kind::Bool(&FRAME_INTERVAL_SET),
            apply: Some(frame_interval_changed),
        },
        Entry {
            group: "Frame pacing",
            label: "Frame interval",
            description: "Our frame clock's interval: 16.667 ms is 60 fps, 33.333 is 30, 0 does not wait.",
            kind: number(&FRAME_INTERVAL_MS, 0.0, 100.0, 2, "ms"),
            apply: Some(frame_interval_changed),
        },
        Entry {
            group: "Pipelines",
            label: "Pipeline wait",
            description: "How long a title frame may wait for host pipelines being made (all threads together); past it the draw is skipped this frame.",
            kind: number(&PIPELINE_WAIT_MS, 0.0, 10000.0, 0, "ms"),
            apply: None,
        },
        Entry {
            group: "Textures",
            label: "Don't wait for remaps",
            description: "A texture refresh that finds the runtime remapping memory reads through the kernel instead of waiting; such a texture may show a frame later.",
            kind: Kind::Bool(&TEXTURE_NO_WAIT),
            apply: None,
        },
        Entry {
            group: "Textures",
            label: "Hot textures",
            description: "Textures written through other views (videos, loading screens) are checked every frame for a while, not every eighth.",
            kind: Kind::Bool(&TEXTURE_HOT),
            apply: None,
        },
        Entry {
            group: "Overlay",
            label: "Overlay size",
            description: "The HUD's and the menu's size (it also follows the picture's height).",
            kind: number(&OVERLAY_SCALE, 0.5, 3.0, 2, "×"),
            apply: None,
        },
        Entry {
            group: "Overlay",
            label: "Startup card",
            description: "The small card at the top right that says what the start is doing (shaders, pipelines, the game loading). Remembered for the next runs.",
            kind: Kind::Bool(&STARTUP_CARD),
            apply: Some(startup_card_changed),
        },
        Entry {
            group: "Overlay",
            label: "Cheats tab",
            description: "Shows a Cheats tab in this menu (story mode: heal, wanted level, vehicle repair, weather), made by the game's own functions on its update when you click. Off by default. Remembered for the next runs.",
            kind: Kind::Bool(&CHEATS),
            apply: Some(cheats_changed),
        },
        Entry {
            group: "Frame generation",
            label: "Frame generation",
            description: "AMD FSR frame generation: a frame made between each two of the game's, from the PC upscaler's depth and motion vectors. Live once the run started with it (FFX's swap chain); otherwise from the next start. The game's HUD is kept out of interpolation (VICTORY_FRAMEGEN_HUDLESS). Remembered for the next runs.",
            kind: Kind::Bool(&FRAMEGEN),
            apply: Some(framegen_changed),
        },
    ];
    &ENTRIES
}

/// The `VICTORY_*` variables of the environment, which the menu shows as
/// they were at the start (the ones read once).
pub(crate) fn environment() -> &'static [(String, String)] {
    static ENV: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    ENV.get_or_init(|| {
        let mut all: Vec<(String, String)> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.to_string_lossy().into_owned())))
            .filter(|(k, _)| k.starts_with("VICTORY_"))
            .collect();
        all.sort();
        all
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_starts_from_its_variable_and_changes() {
        static B: LiveBool = LiveBool::new("TEST_B", || true);
        static F: LiveF32 = LiveF32::new("TEST_F", || 1.5);
        assert!(B.get());
        B.set(false);
        assert!(!B.get());
        assert!(B.start());
        assert_eq!(F.get(), 1.5);
        F.set(0.25);
        assert_eq!((F.get(), F.start()), (0.25, 1.5));
        F.set(F.start());
        assert_eq!(F.get(), 1.5);
    }

    #[test]
    fn entries_have_names() {
        for e in entries() {
            assert!(e.name().starts_with("VICTORY_"), "{}", e.name());
            assert!(!e.description.is_empty());
        }
    }
}
