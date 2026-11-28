//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex (or mesh) plus pixel pipelines from streams, with
//! a geometry stage or not, and compute pipelines get host pipelines;
//! tessellation stages and the plain graphics description keep their
//! containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    /// In memory backed by a file ([`spool`]).
    container: &'static [u8],
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// Its part in the light probe (`crate::lightprobe`).
    #[cfg(windows)]
    pub(crate) probe: Option<crate::lightprobe::Role>,
    /// Its part in the title's UI composite, before which frame generation
    /// takes the HUD-less picture (`crate::framegen::ui_part`).
    #[cfg(windows)]
    pub(crate) ui_part: Option<crate::framegen::UiPart>,
    /// Whether its draws are watched (`crate::watchdraw`).
    #[cfg(all(windows, feature = "diagnostics"))]
    pub(crate) watched: bool,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table and the pipeline library keep in memory:
/// containers and their bytes, translations and their bytes, the bytes of
/// the library's file (kept whole while the library lives) and what its
/// last save wrote.
#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: spool::keep(bytes),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                probe: crate::lightprobe::on().then(|| crate::lightprobe::role(bytes)).flatten(),
                #[cfg(windows)]
                ui_part: crate::framegen::ui_part(stage, bytes),
                #[cfg(all(windows, feature = "diagnostics"))]
                watched: crate::watchdraw::watched(bytes, stage, &full.to_hex()[..16]),
                #[cfg(windows)]
                translated: OnceLock::new(),
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: victory_shader::emit::HostShader,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
}

#[cfg(windows)]
impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let done = {
                    let _translation = crate::timeline::span("pipeline: translate a shader");
                    translate(&self.container)
                };
                // `VICTORY_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                if let Ok(t) = &done {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader translated"
                    ),
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader does not translate; its pipelines' draws are dropped"
                    ),
                }
                done.ok()
            })
            .as_ref()
    }
}

#[cfg(all(windows, feature = "diagnostics"))]
impl Shader {
    /// The program's name in its container (`CS_Name_1234abcd_Wrapped`
    /// without the hash and the end), or `unnamed` (as the replayer's
    /// `names.txt` names it).
    pub(crate) fn program_name(&self) -> String {
        program_name(&self.container)
    }
}

/// [`Shader::program_name`] of `container`.
#[cfg(any(test, all(windows, feature = "diagnostics")))]
fn program_name(container: &[u8]) -> String {
    for run in container.split(|b| !(b.is_ascii_alphanumeric() || *b == b'_')) {
        if run.len() > 8 && run.ends_with(b"_Wrapped") {
            let text = String::from_utf8_lossy(&run[..run.len() - 8]).into_owned();
            // (The 8 hexadecimal digits before the end are a hash.)
            return match text.rsplit_once('_') {
                Some((name, hash)) if hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => name.to_owned(),
                _ => text,
            };
        }
    }
    "unnamed".to_owned()
}

#[cfg(test)]
#[test]
fn program_names_come_from_the_container() {
    assert_eq!(program_name(b"..\0MS_TreeLeaves_1234abcd_Wrapped\0.."), "MS_TreeLeaves");
    assert_eq!(program_name(b"PS_Odd_xyz_Wrapped"), "PS_Odd_xyz");
    assert_eq!(program_name(b"nothing here"), "unnamed");
}

#[cfg(windows)]
impl Shader {
    /// A shader of ours, not the title's, already translated: the pull vertex shader of an
    /// emulated mesh pipeline.
    pub(crate) fn synthetic(stage: &'static str, hash: String, host: victory_shader::emit::HostShader) -> Arc<Shader> {
        let tables = crate::draw::TablePlan::new(&[], &host.root_indexed_views);
        let t = Translated {
            host,
            threads: None,
            used: Vec::new(),
            tables,
            stores: false,
            stores_by_address: false,
            picks: Default::default(),
        };
        Arc::new(Shader {
            stage,
            hash,
            container: &[],
            ambient: None,
            probe: None,
            ui_part: None,
            #[cfg(feature = "diagnostics")]
            watched: false,
            translated: OnceLock::from(Some(t)),
        })
    }

    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<victory_shader::NativeProgram>> {
        use victory_shader::{Container, FourCC};
        let c = Container::parse(&self.container).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        victory_shader::native_programs(part.data).ok()
    }
}

#[cfg(windows)]
fn translate(container: &[u8]) -> Result<Translated, String> {
    use victory_shader::{Container, FourCC, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = crate::shader_cache::host_shader(container)?;
    let stores = programs.is_empty() || programs.iter().any(stores);
    let threads = programs.iter().find_map(|p| match &p.io {
        victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs | HwStage::Gs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views);
    Ok(Translated {
        host,
        threads,
        used,
        tables,
        stores,
        stores_by_address,
        picks: Default::default(),
    })
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline; the first builder dispatch makes them
/// all on the spot instead of over the next frames (a stage "still being
/// made" would be a dropped stage). While one cannot be made the builder
/// is off; it is looked at again when the title creates another. A stage
/// that could not be bound stops the stages after it for the rest of that
/// frame and the next ([`builder_rests`]); it turned the builder off for the
/// rest of the run at first.
///
/// shortcut: and only with `VICTORY_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// One could not be made, of so many (0: none).
    off: usize,
    /// No stage runs before this frame.
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder {
    pipelines: Vec::new(),
    whole: false,
    off: 0,
    rests: 0,
});

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use victory_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| victory_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(victory_shader::spill::is_spilled))
}

/// `VICTORY_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    if !*ALLOWED.get_or_init(|| std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1")) {
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return true;
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
#[cfg(windows)]
fn stores(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to memory through raw addresses
/// (`crate::memory`): a flat or global store or atomic, or code that does
/// not decode. The programs that only walk ray-tracing structures do not,
/// whatever they store through views.
#[cfg(windows)]
fn stores_by_address(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Flat | Encoding::Global)
            && i.name()
                .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
    /// Its draws and dispatches are left out ([`skipped_hash`]).
    #[cfg(windows)]
    skip: bool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    // Looked at first: every SetPipelineState of all the list threads comes
    // here, and a swap would write the pipeline's line each time.
    if p.bound.load(std::sync::atomic::Ordering::Relaxed) || p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(windows)]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "VICTORY_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

/// The first pass of the title's motion blur, its downsample
/// (`CS_MotionBlurDownSample*`, four variants): left out unless
/// `VICTORY_MOTION_BLUR=1`, so the later passes find no movement and blur
/// nothing. The title blurs by one frame's movement, so below its 30 fps the
/// smears grow, and its tiles paste blocks of an older picture on camera
/// turns; leaving out a later pass instead pastes stale tiles
/// (`PS_MotionBlurLowRes`) or keeps old movement (`ProcessNeighborhood`).
/// After ProjectLeonida/mandy 504ea0e41 and voidopcode/vilocity a0aa988.
#[cfg(windows)]
const MOTION_BLUR: [&str; 4] = ["51e19585b4753814", "aaabcd7a8ec90db8", "9f3ecb8d133084bf", "2a00e6082220d9a5"];

/// The shader hashes whose pipelines are left out: `VICTORY_SKIP_PIPELINES`,
/// and [`MOTION_BLUR`] unless `VICTORY_MOTION_BLUR=1`.
#[cfg(windows)]
fn skip_hashes() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let value = std::env::var("VICTORY_SKIP_PIPELINES").unwrap_or_default();
        let mut hashes = parse_skip_hashes(&value);
        if std::env::var_os("VICTORY_MOTION_BLUR").is_none_or(|v| v != "1") {
            hashes.extend(MOTION_BLUR.iter().map(|h| (*h).to_owned()));
        }
        hashes
    })
}

/// Which of `shaders` puts its pipeline among those left out
/// ([`skip_hashes`]).
#[cfg(windows)]
fn skipped_hash(shaders: &[Arc<Shader>]) -> Option<&str> {
    let hashes = skip_hashes();
    shaders.iter().find(|shader| hashes.contains(&shader.hash)).map(|shader| shader.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    skipped_hash(&p.shaders)
}

/// Whether the draws and dispatches of `this` are left out (in every build:
/// [`MOTION_BLUR`]).
#[cfg(windows)]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && pipeline(this).skip
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    #[cfg(windows)]
    let host = Arc::new(make::Pending::new(shaders.clone(), graphics));
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(windows)]
    make::early(&host);
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        builder,
        #[cfg(windows)]
        skip: skipped_hash(&shaders).is_some(),
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method 0x218's description: the root signature, then the four
/// sections of a compute program as the console's FSPX format has them, each
/// a pointer and a size: the pipeline registers (0x1c bytes), the pipeline
/// metadata (0x14, a hash), the GFX10 code, and the program metadata (0x18
/// bytes and 32 a record). Found by the sizes and their order, which match
/// the FSPX programs of the AMD upscaler's containers exactly
/// (`victory_shader::native::fspx_program`); the title calls it from
/// title+0x24800d5 with the description at a map node of its own.
#[repr(C)]
pub(crate) struct SectionsHead {
    _root: This,
    sections: [Bytecode; 4],
}

/// The FSPX kinds of [`SectionsHead::sections`], in order.
const FSPX_KINDS: [u32; 4] = [0, 1, 6, 7];

/// An `FSPX` part of the four sections (`kinds`), as the upscaler's `ACCC`
/// parts carry it: "FSPX", version 1, the entry count, the size; entries of
/// kind, offset, size and 0 from +0x10; the sections after them.
fn fspx(sections: &[Vec<u8>; 4]) -> Vec<u8> {
    let header = 0x10 + 16 * sections.len();
    let size = header + sections.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(b"FSPX");
    for word in [1u32, sections.len() as u32, size as u32] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    let mut at = header;
    for (kind, section) in FSPX_KINDS.iter().zip(sections) {
        for word in [*kind, at as u32, section.len() as u32, 0] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        at += section.len();
    }
    for section in sections {
        out.extend_from_slice(section);
    }
    out
}

/// Whether `sections` look like an FSPX program: registers of 0x1c bytes, a
/// hash of 0x14, code, and program metadata of 0x18 + 32n bytes whose third
/// word is the code's size in dwords.
fn fspx_shaped(sections: &[Vec<u8>; 4]) -> bool {
    let [packet, hash, code, meta] = sections;
    let word = |b: &[u8], at: usize| b.get(at..at + 4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
    packet.len() == 0x1c
        && hash.len() == 0x14
        && !code.is_empty()
        && code.len() % 4 == 0
        && meta.len() >= 0x18
        && (meta.len() - 0x18) % 32 == 0
        && word(meta, 8) == Some((code.len() / 4) as u32)
}

/// Device method 0x218: a compute pipeline from the sections of an FSPX
/// program ([`SectionsHead`]), made into a container with an `ACCC` part as
/// the upscaler's are, and then as [`create_compute`]. A description of
/// another shape stays refused, as before (`device::unknown_pipeline`).
pub(crate) extern "system" fn create_compute_sections(
    this: This,
    desc: *const SectionsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // Off unless `VICTORY_FSPX_SECTIONS=1`: of the programs that translate,
    // some draw wrong. On the Vega 7 the opening scenes came out flat grey
    // with it (run 23) and drew with it off (run 24), the title going its
    // own way without these pipelines, as it always did.
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("VICTORY_FSPX_SECTIONS").is_some_and(|v| v == "1"));
    #[cfg(windows)]
    if on {
        // SAFETY: the title passes a description (null is tolerated).
        if let Some(head) = unsafe { desc.as_ref() } {
            let read = |b: &Bytecode| -> Option<Vec<u8>> {
                if b.code.is_null() || b.size == 0 || b.size > 1 << 20 {
                    return None;
                }
                let mut bytes = vec![0u8; b.size];
                crate::host::read_into(b.code, &mut bytes).then_some(bytes)
            };
            let sections = [0, 1, 2, 3].map(|i| read(&head.sections[i]));
            if let [Some(a), Some(b), Some(c), Some(d)] = sections {
                let sections = [a, b, c, d];
                if fspx_shaped(&sections) {
                    let part = fspx(&sections);
                    let container = victory_shader::dxbc::build(&[(victory_shader::FourCC::ACCC, &part)]);
                    let made = shader("compute", &container);
                    // Only a program that translates: refused, the title goes
                    // its own way without it (as before this method was
                    // written); made but not translated, its dispatches were
                    // dropped and the frames came out black (run 22: 419 of
                    // them "an FSPX resource of an unknown root type").
                    if made.translated().is_none() {
                        return crate::device::unknown_pipeline::<0x218>(this, desc.cast(), iid, out);
                    }
                    use std::sync::atomic::{AtomicU32, Ordering};
                    static MADE: AtomicU32 = AtomicU32::new(0);
                    let n = MADE.fetch_add(1, Ordering::Relaxed) + 1;
                    if n <= 4 || n.is_power_of_two() {
                        tracing::info!(made = n, shader = ?made, code = sections[2].len(), records = (sections[3].len() - 0x18) / 32, "a compute pipeline from FSPX sections (device method 0x218)");
                    }
                    return hand_out(
                        vec![made],
                        None,
                        iid,
                        out,
                    );
                }
            }
        }
    }
    crate::device::unknown_pipeline::<0x218>(this, desc.cast(), iid, out)
}

/// Device method 0x1c8: a graphics pipeline from the stages of native code
/// a console pipeline description holds (`victory_shader::sections`): the
/// root signature (word 0), the register packet (words 1-2), a header
/// (3-4), then seven stage slots of (code, size, metadata, size) from word
/// 5: slot 0 the pixel program, 1 a vertex program, 2 a mesh program. Made
/// into containers and handed out as `create_stream` does a mesh pipeline;
/// a description the containers cannot be made of, or one of whose
/// shaders does not translate, stays refused, as before
/// (`device::unknown_pipeline`): the title then draws with others.
///
/// `VICTORY_1C8_SKIP_FIRST=<hex digits>`: pipelines one of whose shaders'
/// hashes begins with one of them are not made (to find, halving, the one
/// that draws something wrong: run 48's haze).
///
/// shortcut: on only with `VICTORY_1C8=1` until a run has shown what the
/// pipelines draw (run 34: 7,132 of the 10,277 descriptions in the first
/// 2.5 minutes were mesh + pixel ones, drawing the world).
#[cfg(windows)]
fn skipped_by_first(shaders: &[Arc<Shader>]) -> bool {
    static FIRST: OnceLock<String> = OnceLock::new();
    let first = FIRST.get_or_init(|| std::env::var("VICTORY_1C8_SKIP_FIRST").unwrap_or_default().to_ascii_lowercase());
    !first.is_empty() && shaders.iter().any(|s| s.hash.chars().next().is_some_and(|c| first.contains(c)))
}

pub(crate) extern "system" fn create_graphics_sections(
    this: This,
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("VICTORY_1C8").is_some_and(|v| v == "1"));
    #[cfg(windows)]
    if on && let Some(shaders) = sections_shaders(desc).filter(|s| !skipped_by_first(s)) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static MADE: AtomicU32 = AtomicU32::new(0);
        let n = MADE.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 4 || n.is_power_of_two() {
            tracing::info!(made = n, ?shaders, "a graphics pipeline from a console description (device method 0x1c8)");
        }
        return hand_out(shaders, None, iid, out);
    }
    #[cfg(not(windows))]
    let _ = on;
    crate::device::unknown_pipeline::<0x1c8>(this, desc, iid, out)
}

/// The shaders of a 0x1c8 description, or `None` (logged, the first of
/// each reason and then at powers of two).
#[cfg(windows)]
fn sections_shaders(desc: *const u8) -> Option<Vec<Arc<Shader>>> {
    use std::sync::atomic::{AtomicU32, Ordering};
    let mut head = [0u8; 21 * 8];
    if desc.is_null() || !crate::host::read_into(desc, &mut head) {
        return None;
    }
    let w = |i: usize| u64::from_le_bytes(head[i * 8..i * 8 + 8].try_into().unwrap_or_default());
    let block = |at: u64, size: u64| -> Option<Vec<u8>> {
        if at < 0x10000 || size == 0 || size > 1 << 20 {
            return None;
        }
        let mut bytes = vec![0u8; size as usize];
        crate::host::read_into(at as *const u8, &mut bytes).then_some(bytes)
    };
    let packet = block(w(1), w(2))?;
    let slot = |s: usize| Some((block(w(5 + 4 * s), w(6 + 4 * s))?, block(w(7 + 4 * s), w(8 + 4 * s))?));
    let [pixel, vertex, mesh] = [0, 1, 2].map(slot);
    fn as_slot(s: &Option<(Vec<u8>, Vec<u8>)>) -> Option<victory_shader::sections::Slot<'_>> {
        s.as_ref().map(|(code, meta)| victory_shader::sections::Slot { code, meta })
    }
    let root = crate::root::blob(w(0) as This).unwrap_or(&[]);
    match victory_shader::sections::containers(root, &packet, as_slot(&pixel), as_slot(&vertex), as_slot(&mesh)) {
        Ok(containers) => {
            let shaders: Vec<Arc<Shader>> = containers.iter().map(|(stage, c)| shader(stage, c)).collect();
            // Only pipelines whose every shader translates: refused, the
            // title draws those objects another way (run 36, handing out
            // 273 mesh programs that did not translate: the character's
            // body, the walls' textures and the window went missing).
            if let Some(failed) = shaders.iter().find(|s| s.translated().is_none()) {
                if let Some(dir) = std::env::var_os("VICTORY_1C8_FAILED") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::fs::write(dir.join(format!("{}.{}.cdxil", failed.hash, failed.stage)), &failed.container);
                }
                return None;
            }
            Some(shaders)
        }
        Err(e) => {
            static REFUSED: AtomicU32 = AtomicU32::new(0);
            let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(refused = n, error = %e, "a console pipeline description refused (device method 0x1c8)");
            }
            None
        }
    }
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types 25 to 29 (pixel shader options, depth
/// stencil options, graphics shader limits, tessellation parameters,
/// compute shader limits; sized from the GDK's gen9 header, data at +4)
/// are skipped: hardware hints, except the depth stencil options' back face
/// stencil masks and references, not taken yet. 100 to 102 (depth stencil
/// 2, rasterizer 1 and 2) have no sizes in the header.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        25 => Some((40, None)),
        26 | 29 => Some((32, None)),
        27 => Some((64, None)),
        28 => Some((16, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    let mut at = 0;
    while at + 8 <= desc.size {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        #[cfg(windows)]
        // SAFETY: a whole subobject of this kind lies at `at`.
        unsafe {
            graphics.read(kind, desc.stream.add(at))
        };
        at += size;
    }
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        iid,
        out,
    )
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

mod spool;
#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
mod library;
#[cfg(windows)]
mod make;

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(windows)]
pub(crate) fn trim_library() {
    library::trim();
}

/// For the overlay: host pipelines made, loaded and started early since the
/// start, and the early list's length; and by where they came from (count,
/// us in all, longest us).
#[cfg(windows)]
pub(crate) fn library_counts() -> ([u64; 4], [[u64; 3]; 4]) {
    use std::sync::atomic::Ordering::Relaxed;
    (
        [library::MADE.load(Relaxed), library::LOADED.load(Relaxed), library::EARLY.load(Relaxed), library::EARLY_LISTED.load(Relaxed)],
        library::PATHS.each_ref().map(|p| p.each_ref().map(|v| v.load(Relaxed))),
    )
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    library::use_pipeline_cache(dir);
}

/// Saves the pipeline cache now if anything was added (at the end of a run).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    library::save(true);
    known::flush();
}

#[cfg(test)]
mod tests {
    /// The console's own subobjects (type then 4-byte aligned data, padded
    /// to 8) are stepped over instead of ending the stream.
    #[test]
    fn console_subobjects_have_sizes() {
        for (kind, size) in [(25, 40), (26, 32), (27, 64), (28, 16), (29, 32)] {
            assert_eq!(super::subobject(kind), Some((size, None)), "type {kind}");
        }
        assert_eq!(super::subobject(100), None);
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    /// The FSPX part the sections make reads back as the upscaler's do.
    #[test]
    fn fspx_sections_make_an_fspx_part() {
        let mut meta = vec![0u8; 0x18 + 32];
        meta[8..12].copy_from_slice(&2u32.to_le_bytes());
        let sections = [vec![1u8; 0x1c], vec![2u8; 0x14], vec![3u8; 8], meta];
        assert!(fspx_shaped(&sections));
        let part = fspx(&sections);
        assert_eq!(&part[..4], b"FSPX");
        let word = |at: usize| u32::from_le_bytes(part[at..at + 4].try_into().unwrap());
        assert_eq!((word(4), word(8), word(12) as usize), (1, 4, part.len()));
        // The code entry: kind 6, after the header and the first two sections.
        assert_eq!((word(0x30), word(0x34), word(0x38)), (6, 0x50 + 0x1c + 0x14, 8));
        assert_eq!(part[word(0x34) as usize], 3);
        let mut wrong = sections.clone();
        wrong[3][8] = 3;
        assert!(!fspx_shaped(&wrong));
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.to_vec()))
            .collect()
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout the title builds (title+0x86f090): root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }
}
