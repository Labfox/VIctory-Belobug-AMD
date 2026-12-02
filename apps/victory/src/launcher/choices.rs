//! What the launcher's window chooses, and the settings a run gets for it:
//! those of `scripts/play.ps1` (a test holds the two to each other).

use std::collections::BTreeMap;

pub(super) type Set = &'static [(&'static str, &'static str)];

const BASE: Set = &[
    ("VICTORY_TEXTURE_NO_WAIT", "1"),
    ("VICTORY_RELAY", "2"),
    ("VICTORY_WIDE_BACK", "1"),
    ("VICTORY_CARD_REHASH_RUNS", "1"),
    ("VICTORY_JOIN_COPIES", "1"),
    ("VICTORY_INDIRECT_WINDOW", "1"),
    ("VICTORY_RELAY_COPY", "1"),
    ("VICTORY_CARD_STEPS", "2"),
    ("VICTORY_INDIRECT_BATCH", "2"),
    ("VICTORY_MAP_THREADS", "1"),
    ("VICTORY_TITLE_PRIORITIES", "0"),
    ("VICTORY_CARD_AWAKE", "1"),
    ("VICTORY_SHOW_AFTER", "1"),
    ("VICTORY_AMBIENT", "0.8"),
    ("VICTORY_TABLE_TEMPLATES", "0"),
    ("VICTORY_FRAME_INTERVAL_MS", "33.333"),
];
const SAFE: Set = &[("VICTORY_UNDER_WIDE", "0"), ("VICTORY_LAND_ECHO", "0")];
const NOT_SAFE: Set = &[("VICTORY_THIN", "1"), ("VICTORY_JOIN_PARTS", "8"), ("VICTORY_UPLOAD_AHEAD", "1")];
const RAY_TRACING: Set = &[("VICTORY_BVH_BUILDER", "1")];
const BORDERLESS: Set = &[("VICTORY_BORDERLESS", "1")];
const SKIP_INTRO: Set = &[("VICTORY_SKIP_BINK", "intro")];
const FRAMEGEN: Set = &[("VICTORY_FSR_FRAMEGEN", "1")];
const FAST: Set = &[
    ("VICTORY_PORT_GUARD", "1"),
    ("VICTORY_PORT_JOURNAL", "1"),
    ("VICTORY_PORT_DESCRIPTORS", "1"),
    ("VICTORY_PORT_CONSTANTS", "1"),
    ("VICTORY_CARD_BUFFERS_MIN_MB", "1"),
    ("VICTORY_UP_QUEUE", "1"),
    ("VICTORY_JOIN_BARRIERS", "1"),
    ("VICTORY_WIDE_SPIN", "200"),
    ("VICTORY_THIN_THREADS", "12"),
    ("VICTORY_PLACED_ORDER", "1"),
    ("VICTORY_GPU_ONLY", "1"),
    ("VICTORY_ASYNC_ALIAS", "1"),
    ("VICTORY_PIPELINE_WAIT_MS", "50"),
    ("VICTORY_PIPELINE_BOOK", "1"),
    ("VICTORY_DSTORAGE_PRIORITY", "below"),
    ("VICTORY_PICKED_WRITES", "2"),
    ("VICTORY_PRECISE_BARRIERS", "1"),
    ("VICTORY_TITLE_CBV_ALIGN", "256"),
    ("VICTORY_TITLE_RING_PAGES", "64"),
    ("VICTORY_TITLE_PUMP_RETIRE", "1"),
    ("VICTORY_TITLE_PUMP_POLL", "1"),
    ("VICTORY_TITLE_PUMP_WAIT_US", "1500"),
    ("VICTORY_TITLE_POLL_MID", "1"),
    ("VICTORY_SEND_STAGE", "1"),
    ("VICTORY_TITLE_SUBMIT_MERGE", "1"),
];
const GPU_OPT: Set = &[
    ("VICTORY_JOIN_BARRIERS_MORE", "1"),
    ("VICTORY_JOIN_CLAMP_BARRIERS", "1"),
    ("VICTORY_TARGET_BARRIERS", "1"),
    ("VICTORY_CARD_BUFFERS_MIN_KB", "256"),
    ("VICTORY_LEGACY_MUL", "data"),
    ("VICTORY_SUBMIT_PREP", "full"),
];
const FAST_SOFT: Set =
    &[("VICTORY_INDIRECT_BATCH_WIDE", "1"), ("VICTORY_CLAMP_SCAN", "1"), ("VICTORY_JOIN_SEND", "1")];
/// The script's `-Cbv` and `-Memory`, which the launcher does not offer.
#[cfg(test)]
const CBV: Set = &[("VICTORY_PORT_CBV", "1")];
const STREAM: Set = &[("VICTORY_TITLE_STREAM_RING", "32"), ("VICTORY_TITLE_TEX_JOB_CAPS", "2")];
const SOFT: Set =
    &[("VICTORY_SOFT_PAGES", "1"), ("VICTORY_SOFT_TITLE_MAPS", "2"), ("VICTORY_SOFT_WRITE_PAGES", "1")];
#[cfg(test)]
const MEMORY: Set = &[("VICTORY_POOL_BLOCK_MB", "32"), ("VICTORY_POOL_EVACUATE", "1")];
/// Of a diagnostics build, with and without the fast set.
const DRED: &str = "VICTORY_D3D12_DRED";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Choices {
    pub exe: String,
    /// An index of [`PROFILES`].
    pub fsr: usize,
    pub fsr4: bool,
    pub framegen: bool,
    /// Frame generation by FSR 3.1 where FSR 4's is offered too.
    pub framegen_3: bool,
    /// Milliseconds, as `VICTORY_FRAME_INTERVAL_MS` takes them.
    pub cap: String,
    pub series_s: bool,
    pub borderless: bool,
    pub ray_tracing: bool,
    pub fast: bool,
    pub stream: bool,
    pub soft: bool,
    pub gpu_opt: bool,
    /// `VICTORY_INPLACE`: 0 = off, 1 = windows, 2 = windows + title buffers.
    pub inplace: u8,
    /// Index of [`THREAD_PROFILES`] (`VICTORY_THIN_THREADS` / `VICTORY_WIDE_THREADS`).
    pub threads: usize,
    pub log: bool,
    /// Skip only the game's 4K startup intro movie (leaves in-game cutscenes intact).
    pub skip_intro: bool,
    /// Shaders translated and used pipelines warmed before each start.
    pub prepare: bool,
    /// `NAME=value` settings with `;` between them, over all others.
    pub extra: String,
}

pub(super) const PROFILES: [(&str, &str); 4] = [
    ("off", "Game's own upscaler"),
    ("quality", "FSR Quality (1440p to 4K)"),
    ("balanced", "FSR Balanced (1270p to 4K)"),
    ("performance", "FSR Performance (1080p to 4K)"),
];
pub(super) const CAPS: [(&str, &str); 4] =
    [("33.333", "30 fps"), ("25.000", "40 fps"), ("16.667", "60 fps"), ("0.000", "Uncapped")];
pub(super) const INPLACE_MODES: [&str; 3] = ["Off", "Windows (1)", "Windows + Buffers (2)"];
/// Saved keys and display labels for the CPU-scaled worker thread stepper.
pub(super) const THREAD_PROFILES: [(&str, &str); 5] = [
    ("auto", "Auto"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("max", "Max"),
];

/// Logical CPU count used to auto-scale worker threads.
pub(super) fn logical_cpus() -> usize {
    std::thread::available_parallelism().map_or(16, usize::from)
}

/// CPU-scaled `(thin, wide)` worker thread counts for profile `idx` on `logical` CPUs.
pub(super) fn threads_for(idx: usize, logical: usize) -> (usize, usize) {
    let n = logical.max(2);
    match idx {
        1 => ((n * 3 / 8).clamp(2, 8), (n / 5).clamp(1, 4)),        // Low
        2 => ((n / 2).clamp(3, 12), (n / 4).clamp(2, 6)),           // Medium
        3 => ((n * 3 / 4).clamp(4, 16), (n * 3 / 8).clamp(2, 10)),  // High
        4 => (n.clamp(4, 20), (n / 2).clamp(2, 12)),                // Max
        _ => ((n * 3 / 4).clamp(4, 16), (n / 3).clamp(2, 10)),      // Auto
    }
}

/// Effective `(thin, wide)` worker thread counts for profile index `idx` on this PC.
pub(super) fn thread_counts(idx: usize) -> (usize, usize) {
    threads_for(idx, logical_cpus())
}

impl Default for Choices {
    fn default() -> Self {
        Choices {
            exe: String::new(),
            fsr: 0,
            fsr4: true,
            framegen: false,
            framegen_3: false,
            cap: CAPS[0].0.into(),
            series_s: false,
            borderless: false,
            ray_tracing: false,
            fast: true,
            stream: true,
            soft: true,
            gpu_opt: false,
            inplace: 0,
            threads: 0,
            log: true,
            skip_intro: false,
            prepare: false,
            extra: String::new(),
        }
    }
}

/// `key=value` lines.
pub(super) fn lines(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

/// `text` with `key` set to `value`, its other lines as they are.
pub(super) fn with_line(text: &str, key: &str, value: &str) -> String {
    let mut out: Vec<&str> =
        text.lines().filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != key)).collect();
    let line = format!("{key}={value}");
    out.push(&line);
    out.join("\n") + "\n"
}

impl Choices {
    /// From the launcher's own file and the in-game menu's (`overlay.txt`),
    /// which holds what both can change.
    pub(super) fn read(own: &str, menu: &str) -> Choices {
        let (own, menu) = (lines(own), lines(menu));
        let mut c = Choices::default();
        let on = |key: &str, unset: bool| own.get(key).map_or(unset, |v| v == "1");
        c.exe = own.get("exe").cloned().unwrap_or_default();
        c.extra = own.get("extra").cloned().unwrap_or_default();
        c.framegen_3 = on("framegen_3", c.framegen_3);
        c.series_s = on("series_s", c.series_s);
        c.borderless = on("borderless", c.borderless);
        c.ray_tracing = on("ray_tracing", c.ray_tracing);
        c.fast = on("fast", c.fast);
        c.stream = on("stream", c.stream);
        c.soft = on("soft", c.soft);
        c.gpu_opt = on("gpu_opt", c.gpu_opt);
        if let Some(v) = own.get("inplace").and_then(|v| v.parse::<u8>().ok()) {
            c.inplace = v.min(2);
        }
        if let Some(key) = own.get("threads")
            && let Some(pos) = THREAD_PROFILES.iter().position(|(k, _)| k == key)
        {
            c.threads = pos;
        }
        c.log = on("log", c.log);
        c.skip_intro = on("skip_intro", c.skip_intro);
        c.prepare = on("prepare", c.prepare);
        if let Some(profile) = menu.get("fsr_profile") {
            c.fsr = PROFILES.iter().position(|(k, _)| k == profile).unwrap_or(0);
        }
        c.fsr4 = menu.get("fsr_version").map_or(c.fsr4, |v| v == "4");
        c.framegen = menu.get("fsr_framegen").map_or(c.framegen, |v| v == "1");
        if let Some(cap) = menu.get("frame_interval_ms").filter(|v| v.parse::<f64>().is_ok()) {
            c.cap = cap.clone();
        }
        c
    }

    /// The launcher's own file.
    pub(super) fn own(&self) -> String {
        let bit = |b: bool| if b { "1" } else { "0" };
        let inplace = self.inplace.min(2).to_string();
        let threads = THREAD_PROFILES.get(self.threads).map_or("auto", |(k, _)| *k);
        let all = [
            ("exe", self.exe.as_str()),
            ("framegen_3", bit(self.framegen_3)),
            ("series_s", bit(self.series_s)),
            ("borderless", bit(self.borderless)),
            ("ray_tracing", bit(self.ray_tracing)),
            ("fast", bit(self.fast)),
            ("stream", bit(self.stream)),
            ("soft", bit(self.soft)),
            ("gpu_opt", bit(self.gpu_opt)),
            ("inplace", inplace.as_str()),
            ("threads", threads),
            ("log", bit(self.log)),
            ("skip_intro", bit(self.skip_intro)),
            ("prepare", bit(self.prepare)),
            ("extra", self.extra.as_str()),
        ];
        all.iter().map(|(k, v)| format!("{k}={}\n", v.replace(['\r', '\n'], " "))).collect()
    }

    /// The menu's file with what both can change.
    pub(super) fn menu(&self, old: &str) -> String {
        let mut text = with_line(old, "fsr_profile", PROFILES[self.fsr].0);
        text = with_line(&text, "fsr_version", if self.fsr4 { "4" } else { "3" });
        text = with_line(&text, "fsr_framegen", if self.framegen { "1" } else { "0" });
        with_line(&text, "frame_interval_ms", &self.cap)
    }

    /// The settings of a run (as `play.ps1` sets them for the same choices).
    pub(super) fn settings(&self, diagnostics: bool) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let mut put = |set: Set| out.extend(set.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())));
        put(BASE);
        // (The safe mode of play.ps1 is all three of these off.)
        put(if self.safe() { SAFE } else { NOT_SAFE });
        if self.ray_tracing {
            put(RAY_TRACING);
        }
        if self.borderless {
            put(BORDERLESS);
        }
        if self.skip_intro {
            put(SKIP_INTRO);
        }
        if self.fast {
            put(FAST);
            if self.soft {
                put(FAST_SOFT);
            }
        }
        if self.stream {
            put(STREAM);
        }
        if self.soft {
            put(SOFT);
        }
        if self.gpu_opt {
            put(GPU_OPT);
        }
        let fsr_on = self.fsr != 0 && !self.series_s;
        if self.framegen && fsr_on {
            put(FRAMEGEN);
        }
        if self.gpu_opt {
            out.remove("VICTORY_CARD_BUFFERS_MIN_MB");
        }
        let mut set = |k: &str, v: &str| out.insert(k.to_owned(), v.to_owned());
        if self.fast {
            let (thin, wide) = thread_counts(self.threads);
            set("VICTORY_THIN_THREADS", &thin.to_string());
            set("VICTORY_WIDE_THREADS", &wide.to_string());
        }
        if self.inplace > 0 {
            set("VICTORY_INPLACE", &self.inplace.min(2).to_string());
        }
        if diagnostics {
            set(DRED, if self.fast { "faults" } else { "light" });
        }
        // (Named always, so what the menu saved for a next start does not
        // go before what is chosen here. FSR 4K is Series X only.)
        set("VICTORY_FSR_4K", if fsr_on { PROFILES[self.fsr].0 } else { "0" });
        set("VICTORY_FSR_VERSION", if self.fsr4 { "4" } else { "3" });
        if !(self.framegen && fsr_on) {
            set("VICTORY_FSR_FRAMEGEN", "0");
        }
        if self.framegen_3 {
            set("VICTORY_FRAMEGEN_VERSION", "3");
        }
        set("VICTORY_FRAME_INTERVAL_MS", &self.cap);
        out.extend(extra(&self.extra));
        out
    }

    pub(super) fn safe(&self) -> bool {
        !self.fast && !self.stream && !self.soft && !self.gpu_opt
    }
}

/// The settings typed in: `VICTORY_` names only, the rest is left out.
pub(super) fn extra(text: &str) -> BTreeMap<String, String> {
    text.split([';', '\n'])
        .filter_map(|part| part.split_once('='))
        .map(|(k, v)| (k.trim().to_uppercase(), v.trim().to_owned()))
        .filter(|(k, _)| k.strip_prefix("VICTORY_").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `VICTORY_NAME = 'value'` of play.ps1's code.
    fn script() -> std::collections::BTreeSet<(String, String)> {
        let text = include_str!("../../../../scripts/play.ps1");
        let code: String = text.lines().filter(|l| !l.trim_start().starts_with('#')).map(|l| format!("{l}\n")).collect();
        let mut out = std::collections::BTreeSet::new();
        for part in code.split("VICTORY_").skip(1) {
            let name: String = part.chars().take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_').collect();
            let rest = part[name.len()..].trim_start();
            if let Some(value) = rest.strip_prefix('=').map(str::trim_start).and_then(|r| r.strip_prefix('\'')) {
                let value = value.split('\'').next().unwrap_or("");
                out.insert((format!("VICTORY_{name}"), value.to_owned()));
            }
        }
        out
    }

    #[test]
    fn the_settings_are_those_of_the_script() {
        let mut ours: std::collections::BTreeSet<(String, String)> = [
            BASE, SAFE, NOT_SAFE, RAY_TRACING, BORDERLESS, SKIP_INTRO, FRAMEGEN, FAST, FAST_SOFT, GPU_OPT, CBV, STREAM, SOFT, MEMORY,
        ]
        .iter()
        .flat_map(|set| set.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())))
        .collect();
        ours.insert((DRED.into(), "light".into()));
        ours.insert((DRED.into(), "faults".into()));
        assert_eq!(ours, script());
    }

    #[test]
    fn what_is_chosen_is_kept() {
        let c = Choices {
            exe: r"C:\a b\game.exe".into(),
            fsr: 2,
            fsr4: false,
            framegen: true,
            framegen_3: true,
            cap: "16.667".into(),
            series_s: true,
            borderless: true,
            ray_tracing: true,
            fast: false,
            stream: false,
            soft: false,
            gpu_opt: true,
            inplace: 2,
            threads: 4,
            log: false,
            skip_intro: true,
            prepare: true,
            extra: "VICTORY_A=1; VICTORY_B=2=3".into(),
        };
        let menu = c.menu("cheats=1\nfsr_profile=quality\n");
        assert!(menu.contains("cheats=1\n"), "the menu's other settings stay: {menu}");
        assert_eq!(Choices::read(&c.own(), &menu), c);
        assert_eq!(Choices::read("", ""), Choices::default());
    }

    #[test]
    fn what_a_run_gets() {
        let c = Choices { fsr: 1, framegen: true, ..Choices::default() };
        let s = c.settings(false);
        assert_eq!(s["VICTORY_FSR_4K"], "quality");
        assert_eq!(s["VICTORY_FSR_VERSION"], "4");
        assert_eq!(s["VICTORY_FSR_FRAMEGEN"], "1");
        assert_eq!(s["VICTORY_JOIN_SEND"], "1");
        assert_eq!(s["VICTORY_CARD_BUFFERS_MIN_MB"], "1");
        assert!(!s.contains_key("VICTORY_CARD_BUFFERS_MIN_KB"));
        assert!(!s.contains_key("VICTORY_LEGACY_MUL"));
        assert!(!s.contains_key("VICTORY_TARGET_BARRIERS"));
        assert!(!s.contains_key("VICTORY_JOIN_BARRIERS_MORE"));
        assert!(!s.contains_key("VICTORY_JOIN_CLAMP_BARRIERS"));
        assert!(!s.contains_key(DRED));
        // Extra GPU optimizations toggle replaces MIN_MB with MIN_KB=256 and sets the extra switches.
        let opt = Choices { gpu_opt: true, ..Choices::default() }.settings(false);
        assert_eq!(opt["VICTORY_JOIN_BARRIERS_MORE"], "1");
        assert_eq!(opt["VICTORY_JOIN_CLAMP_BARRIERS"], "1");
        assert_eq!(opt["VICTORY_TARGET_BARRIERS"], "1");
        assert_eq!(opt["VICTORY_CARD_BUFFERS_MIN_KB"], "256");
        assert_eq!(opt["VICTORY_LEGACY_MUL"], "data");
        assert_eq!(opt["VICTORY_SUBMIT_PREP"], "full");
        assert!(!opt.contains_key("VICTORY_CARD_BUFFERS_MIN_MB"));
        // In-place memory & CPU-scaled worker thread profiles.
        assert!(!s.contains_key("VICTORY_INPLACE"));
        let ip = Choices { inplace: 1, threads: 4, ..Choices::default() }.settings(false);
        assert_eq!(ip["VICTORY_INPLACE"], "1");
        let (max_thin, max_wide) = thread_counts(4);
        assert_eq!(ip["VICTORY_THIN_THREADS"], max_thin.to_string());
        assert_eq!(ip["VICTORY_WIDE_THREADS"], max_wide.to_string());
        // Scaling across smaller and larger CPUs for every preset.
        assert_eq!(threads_for(0, 8), (6, 2));
        assert_eq!(threads_for(1, 8), (3, 1));
        assert_eq!(threads_for(4, 8), (8, 4));
        assert_eq!(threads_for(0, 16), (12, 5));
        assert_eq!(threads_for(2, 16), (8, 4));
        assert_eq!(threads_for(4, 16), (16, 8));
        assert_eq!(threads_for(0, 32), (16, 10));
        assert_eq!(threads_for(4, 32), (20, 12));
        // Skip intro sets VICTORY_SKIP_BINK=intro (and stays unset when off).
        assert!(!s.contains_key("VICTORY_SKIP_BINK"));
        let skipped = Choices { skip_intro: true, ..Choices::default() }.settings(false);
        assert_eq!(skipped["VICTORY_SKIP_BINK"], "intro");
        // Series S mode forces FSR 4K and frame generation off (FSR 4K is Series X only).
        let ss = Choices { series_s: true, fsr: 1, framegen: true, ..Choices::default() }.settings(false);
        assert_eq!((ss["VICTORY_FSR_4K"].as_str(), ss["VICTORY_FSR_FRAMEGEN"].as_str()), ("0", "0"));
        // Frame generation needs the upscaler.
        let s = Choices { framegen: true, ..Choices::default() }.settings(true);
        assert_eq!((s["VICTORY_FSR_4K"].as_str(), s["VICTORY_FSR_FRAMEGEN"].as_str()), ("0", "0"));
        assert_eq!(s[DRED], "faults");
        let safe = Choices { fast: false, stream: false, soft: false, ..Choices::default() }.settings(false);
        assert_eq!(safe["VICTORY_LAND_ECHO"], "0");
        assert!(!safe.contains_key("VICTORY_THIN"));
        // What is typed in goes over the rest; only our settings.
        let typed = Choices { extra: "victory_relay = 1; PATH=x; VICTORY_=2; VICTORY_A B=1".into(), ..Choices::default() };
        let s = typed.settings(false);
        assert_eq!(s["VICTORY_RELAY"], "1");
        assert!(s.keys().all(|k| k.starts_with("VICTORY_")));
        assert_eq!(extra(&typed.extra).len(), 1);
    }
}
