//! `victory replay`: a captured frame run again (docs/replay.md).

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use victory_hle::replay::play::{self, Options};

#[derive(Clone, Copy, ValueEnum)]
enum Timing {
    /// Each list.
    Lists,
    /// Each command (adds some time of its own).
    Detailed,
}

#[derive(Clone, Copy, ValueEnum)]
enum Buffers {
    AsRecorded,
    /// All in the card's memory.
    Vram,
    /// All in the PC's memory.
    Sysmem,
}

#[derive(Args)]
pub(crate) struct Replay {
    /// The folder given as VICTORY_RECORD (its last capture) or a capture.
    folder: PathBuf,
    /// How often the frame is run.
    #[arg(long, default_value_t = 5)]
    loops: u32,
    /// Do not put back, between runs, what a run changed.
    #[arg(long)]
    no_restore: bool,
    #[arg(long, value_enum, default_value_t = Timing::Lists)]
    timing: Timing,
    /// Pipelines listed with detailed timing.
    #[arg(long, default_value_t = 20)]
    top: usize,
    /// Where the picture goes (default: replay.png in the capture).
    #[arg(long)]
    image: Option<PathBuf>,
    /// Run the frame unchanged first, and print both.
    #[arg(long)]
    compare: bool,
    /// Leave out unordered-access barriers.
    #[arg(long)]
    no_barriers: bool,
    /// Join barrier calls with no work between them.
    #[arg(long)]
    merge_barriers: bool,
    /// Leave out the argument clamps: what they bound is kept from a first run.
    #[arg(long)]
    skip_clamps: bool,
    /// The argument clamps in batches, as VICTORY_INDIRECT_BATCH does (2:
    /// a wait before every indirect dispatch).
    #[arg(long, num_args = 0..=1, default_missing_value = "1", default_value_t = 0)]
    batch_clamps: u32,
    /// Leave out the hash and compare passes over card buffers.
    #[arg(long)]
    skip_hash_passes: bool,
    /// Where buffers lie.
    #[arg(long, value_enum, default_value_t = Buffers::AsRecorded)]
    buffers: Buffers,
    /// With --buffers, only the buffers all of these match: `name=<text>`,
    /// `min=<bytes>`, `max=<bytes>`, `seen=<No, Cached, Combined>`,
    /// `id=<a>..<b>`, or `!` and one of those (may be given several times).
    #[arg(long)]
    only_buffers: Vec<String>,
    /// One ExecuteCommandLists for the whole frame.
    #[arg(long)]
    one_submit: bool,
    /// Submissions with no copies of what the CPU wrote before them joined to
    /// the one before, with a full wait between (VICTORY_JOIN_SEND).
    #[arg(long)]
    join_quiet: bool,
    /// 1: the copies of what the CPU wrote in the call of the submission
    /// after them; more: so many submissions in one call, a full wait
    /// between two (VICTORY_JOIN_SEND with VICTORY_JOIN_PARTS).
    #[arg(long, default_value_t = 0)]
    join_parts: u32,
    /// Leave out the clamp passes wide batches would join to the one before
    /// (VICTORY_INDIRECT_BATCH_WIDE); what they bound is kept from a first run.
    #[arg(long)]
    join_clamps: bool,
    /// The batched clamps run by this build's pass of one group
    /// (VICTORY_CLAMP_SCAN).
    #[arg(long)]
    clamp_scan: bool,
    /// Join the clamps' barrier calls to the call right before them
    /// (VICTORY_JOIN_CLAMP_BARRIERS).
    #[arg(long)]
    merge_clamp_barriers: bool,
    /// The reflections' stand-in (VICTORY_REFLECT_STANDIN) after each
    /// CS_TemporalResolve2_Opaque: <share>[,<most>[,<least>[,<outdoors>[,<skylit>]]]]
    /// (most 2, least 0; outdoors 1: views with sky or the title's own light out
    /// of doors keep the title's, 0: only by the title's own light, as when
    /// looking down, -1: none; skylit 1: either only where the title's own light
    /// is the sky's, VICTORY_REFLECT_SKYLIT, 0: as before), with the stand-in's
    /// cells and points of a capture recorded with VICTORY_AMBIENT=<share> (the
    /// title's own light needs --ambient)
    #[arg(long, value_name = "SHARE[,MOST[,LEAST[,OUTDOORS[,SKYLIT]]]]")]
    reflect: Option<String>,
    /// The indirect light's stand-in of the capture reads the depth this many
    /// dwords into the title's table of root parameter 0 (688: the depth plane)
    #[arg(long, value_name = "DWORDS")]
    ambient_depth: Option<u32>,
    /// This build's stand-in for the diffuse light in place of the one the
    /// capture has: `recorded` (its share as recorded) or the estimate's
    /// share (small: a view whose estimate fell, as when looking down at the
    /// road; 0: the title's own light); `,old`: the capture's own passes with
    /// that share; `,light=<light>`: a bright region of that light (1 % of
    /// the screen, right of the middle) added to what the stand-in sees, as a
    /// sign coming into view; `,before`: the estimate as before it was made
    /// robust to bright regions. The report gives the title's own light and
    /// the fill light it found
    #[arg(long, value_name = "SHARE|recorded[,old][,light=L][,before]")]
    ambient: Option<String>,

    /// Let copies of what the CPU wrote also overwrite what the card wrote in
    /// the replay (as the recorded commands say).
    #[arg(long)]
    no_merge: bool,
    /// A full wait after every draw, dispatch, copy and clear.
    #[arg(long)]
    wait_all: bool,
    /// Each list sent on its own, and waited for.
    #[arg(long)]
    wait_lists: bool,
    /// Milliseconds to wait after sending each submission: the card stands
    /// idle between them, as it does while the title prepares the next.
    #[arg(long, default_value_t = 0.0)]
    pace: f64,
    /// Keep the card's clocks up meanwhile (VICTORY_CARD_AWAKE=1).
    #[arg(long)]
    awake: bool,
    /// The system's breadcrumbs after every command (VICTORY_D3D12_DRED=light).
    #[arg(long)]
    breadcrumbs: bool,
    /// Put bytes over a buffer wherever the capture's copies bring them (its
    /// contents at the start and what the CPU wrote between submissions):
    /// `<resource>:<offset>:<bytes>`, offset and bytes in hexadecimal, the
    /// bytes in memory order (`3c00` is the half 0x003c); `*<n>` after the
    /// bytes repeats them (repeatable).
    #[arg(long)]
    poke: Vec<String>,
    /// Run only these lists, by their place in the frame (`3..7`, or `5`);
    /// of the others only barriers.
    #[arg(long)]
    only: Option<String>,
    /// Leave out what runs a pipeline whose name or DXIL hash has this in it
    /// (may be given several times).
    #[arg(long = "skip-shader")]
    skip_shader: Vec<String>,
    /// Find the commands that make identical runs differ: each list is run
    /// this often from the same memory.
    #[arg(long, num_args = 0..=1, default_missing_value = "3")]
    diverge: Option<u32>,
    /// Find where the picture's variants are decided: from each list on, the
    /// rest of the frame is run this often from the same memory.
    #[arg(long, num_args = 0..=1, default_missing_value = "5")]
    diverge_picture: Option<u32>,
    /// Run each draw of one list (--lists) whose pipeline's name has this in
    /// it alone, --diverge times: how many outcomes it has.
    #[arg(long)]
    draws: Option<String>,
    /// Say which lists (with --lists: commands) change words of buffers:
    /// `<resource>:<offset>:<bytes>` (hexadecimal; repeatable).
    #[arg(long)]
    watch: Vec<String>,
    /// With --watch: the copies of what the CPU wrote are merged as in a
    /// plain run (words the card wrote in this run kept), not run as
    /// recorded: what the frame's draws read in a run that draws its
    /// picture.
    #[arg(long)]
    watch_merged: bool,
    /// With --diverge-picture and one list in --lists: its commands (`0..900`)
    /// and how many are stepped over at a time.
    #[arg(long)]
    commands: Option<String>,
    #[arg(long, default_value_t = 1)]
    step: usize,
    /// With --diverge and --diverge-picture: only these lists (`3..7`).
    #[arg(long)]
    lists: Option<String>,
    /// With --diverge: the most commands named of one list.
    #[arg(long, default_value_t = 4)]
    roots: u32,
    /// Name resources the frame changes that the replay does not put back.
    #[arg(long)]
    check_written: bool,
    /// Run the frame twice and say which words the copies of the CPU's sides
    /// of card buffers bring that the card holds another value of, and what
    /// shaders wrote that was not declared as written.
    #[arg(long)]
    upcopies: bool,
    /// Name what the heap slots hold that a command's constants name:
    /// `<list>:<command>`.
    #[arg(long)]
    slots: Option<String>,
    /// Only write the DXIL of pipelines with this in their name to the
    /// capture's `shaders` folder.
    #[arg(long)]
    dump: Option<String>,
    /// Only write the frame's buffers and the commands of these lists (`3..7`).
    #[arg(long)]
    listing: Option<String>,
    /// Only write what the dispatches of these lists have bound (`3..7`).
    #[arg(long)]
    flow: Option<String>,
    /// With --flow: draws too.
    #[arg(long)]
    flow_draws: bool,
    /// With --flow: heap slots shown from each place named.
    #[arg(long, default_value_t = 40)]
    flow_slots: u32,
    /// With --flow: these heap slots (of the view heap), as each list's
    /// submission has them, at the list's start (`1,2,3`): views shaders
    /// pick by an index they read, which no table names.
    #[arg(long, value_delimiter = ',')]
    flow_at: Vec<u32>,
    /// Run the frame once and save textures as pictures in this folder, with
    /// what values they hold (see --texture, --until).
    #[arg(long)]
    images: Option<PathBuf>,
    /// With --images: `<resource>[.<subresource>]` (repeatable); none: all
    /// that the frame's shaders write.
    #[arg(long)]
    texture: Vec<String>,
    /// With --images and no --texture: from this many texels on.
    #[arg(long, default_value_t = 4096)]
    least: u64,
    /// With --images: the widest picture.
    #[arg(long, default_value_t = 960)]
    width: u32,
    /// With --images: the values too.
    #[arg(long)]
    raw: bool,
    /// The last command that runs, `<list>:<command>`; after it only barriers.
    #[arg(long)]
    until: Option<String>,
    /// Say which commands change the pixel: `<x>,<y>` of the presented
    /// picture, or `<resource>[.<subresource>]:<x>,<y>` of a texture
    /// (repeatable). With --lists, only those are looked into.
    #[arg(long)]
    pixel: Vec<String>,
    /// With --pixel: the size of the picture the points are of (`1280x720`),
    /// if it is another than the presented one's.
    #[arg(long)]
    of: Option<String>,
    /// With --pixel: depth targets too.
    #[arg(long)]
    depth: bool,
    /// With --pixel: leave out textures that shaders may write (unordered
    /// access).
    #[arg(long)]
    targets_only: bool,
    /// With --pixel: indirect calls whose draws are run one by one:
    /// `<list>:<command>` (repeatable).
    #[arg(long)]
    split: Vec<String>,
    /// Take shaders from this folder where it has them (`<hash>.dxil`, by the
    /// hash the runtime names the title's shader by).
    #[arg(long)]
    shaders: Option<PathBuf>,
    /// With --compare: the folder the second run's shaders are from.
    #[arg(long)]
    shaders_b: Option<PathBuf>,
    /// Only translate the capture's shaders, into this folder (for --shaders),
    /// with the translator's settings of this run. Containers are looked up in
    /// `containers` beside the capture, and first collected there from the
    /// title's files.
    #[arg(long)]
    retranslate: Option<PathBuf>,
    /// With --retranslate: the view heap's null slot, and where raw twins of
    /// views start, as the capture's shaders have them (0: none).
    #[arg(long, default_value_t = 0)]
    view_limit: u32,
    #[arg(long, default_value_t = 0)]
    raw_views: u32,
    /// Use the D3D12 debug layer (slow).
    #[arg(long)]
    debug_layer: bool,
    /// Only make the frame's objects and put their contents back (copies
    /// alone): a first step that runs none of the title's commands.
    #[arg(long)]
    load_only: bool,
    /// Only write `names.txt` in the capture: the program name of each of
    /// the title's shaders the frame runs, and whether it traces rays, from
    /// the containers in this file (the cache's
    /// `pipelines\known-shaders.bin`). Reports then name pipelines by them,
    /// and `--skip-shader` takes them.
    #[arg(long)]
    names: Option<PathBuf>,
}

/// `3..7` (both included) or `5`.
fn range(text: &str) -> Option<(u32, u32)> {
    match text.split_once("..") {
        Some((a, b)) => Some((a.trim().parse().ok()?, b.trim().parse().ok()?)),
        None => text.trim().parse().ok().map(|n| (n, n)),
    }
}

/// `--reflect`: the share, the most (2), the least (0) and what says the view
/// is out of doors (1: sky in it or the title's own light; 0: only the
/// latter, as when looking down; -1: nothing), and whether that counts only
/// where the title's own light is the sky's (1; 0: as before the sky-lit test).
fn reflect_set(text: &str) -> Result<[f32; 5]> {
    let mut set = [1.0, 2.0, 0.0, 1.0, 1.0];
    for (i, (to, part)) in set.iter_mut().zip(text.split(',')).enumerate() {
        *to = part
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && (*v >= 0.0 || i == 3))
            .with_context(|| format!("--reflect {text}"))?;
    }
    Ok(set)
}

/// `--ambient`: `recorded` (the share as recorded) or the estimate's share,
/// then `old` (the capture's own passes), `light=<light>` (a bright region)
/// or `before` (the estimate's rule before it was made robust to bright
/// regions), by commas.
fn ambient_set(text: &str) -> Result<play::AmbientEdit> {
    let bad = || anyhow::anyhow!("--ambient {text}");
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0);
    let mut parts = text.split(',').map(str::trim);
    let mut edit = play::AmbientEdit::default();
    match parts.next() {
        Some("recorded") => {}
        Some(share) => edit.level = Some(number(share).ok_or_else(bad)?),
        None => return Err(bad()),
    }
    for part in parts {
        match part {
            "old" => edit.old = true,
            "before" => edit.before = true,
            _ => edit.light = part.strip_prefix("light=").and_then(number).ok_or_else(bad)?,
        }
    }
    Ok(edit)
}

/// Two numbers with `by` between them.
fn pair(text: &str, by: char) -> Option<(u32, u32)> {
    let (a, b) = text.split_once(by)?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// `--poke <resource>:<offset>:<bytes>[*<n>]` (offset and bytes in
/// hexadecimal, bytes in memory order).
fn poke(text: &str) -> Option<play::Poke> {
    let mut parts = text.splitn(3, ':');
    let res = parts.next()?.trim().trim_start_matches('#').parse().ok()?;
    let at = u64::from_str_radix(parts.next()?.trim().trim_start_matches("0x"), 16).ok()?;
    let rest = parts.next()?;
    let (hex, times) = match rest.split_once('*') {
        Some((hex, n)) => (hex, n.trim().parse::<usize>().ok()?),
        None => (rest, 1),
    };
    let hex = hex.trim();
    if hex.is_empty() || hex.len() % 2 != 0 {
        return None;
    }
    let one: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect::<Option<_>>()?;
    Some(play::Poke { res, at, bytes: one.repeat(times) })
}

pub(crate) fn run(r: Replay) -> Result<()> {
    if let Some(text) = &r.dump {
        for line in play::dump(&r.folder, text)? {
            println!("{line}");
        }
        return Ok(());
    }
    if let Some(text) = &r.listing {
        let lists = range(text).with_context(|| format!("--listing {text}"))?;
        return play::listing(&r.folder, lists, &mut |line| println!("{line}"));
    }
    if let Some(text) = &r.flow {
        let lists = range(text).with_context(|| format!("--flow {text}"))?;
        return play::look::flow(&r.folder, lists, r.flow_draws, r.flow_slots, &r.flow_at, &mut |line| println!("{line}"));
    }
    if let Some(known) = &r.names {
        return names(&r.folder, known);
    }
    if let Some(into) = &r.retranslate {
        return retranslate(&r.folder, into, r.view_limit, r.raw_views);
    }
    let until = match &r.until {
        Some(text) => Some(
            text.split_once(':')
                .and_then(|(l, c)| Some((l.parse().ok()?, c.parse().ok()?)))
                .with_context(|| format!("--until {text}: not <list>:<command>"))?,
        ),
        None => None,
    };
    let only = match &r.only {
        Some(text) => Some(
            range(text)
                .with_context(|| format!("--only {text}: not a list or a range of lists (3..7)"))?,
        ),
        None => None,
    };
    let options = Options {
        loops: r.loops.max(1),
        restore: !r.no_restore,
        detailed: matches!(r.timing, Timing::Detailed),
        top: r.top,
        image: r.image,
        buffers: match r.buffers {
            Buffers::AsRecorded => play::Buffers::AsRecorded,
            Buffers::Vram => play::Buffers::Card,
            Buffers::Sysmem => play::Buffers::Pc,
        },
        only_buffers: r.only_buffers,
        no_barriers: r.no_barriers,
        merge_barriers: r.merge_barriers,
        skip_clamps: r.skip_clamps,
        batch_clamps: r.batch_clamps,
        skip_hash_passes: r.skip_hash_passes,
        one_submit: r.one_submit,
        join_quiet: r.join_quiet,
        join_parts: r.join_parts,
        join_clamps: r.join_clamps,
        clamp_scan: r.clamp_scan,
        merge_clamp_barriers: r.merge_clamp_barriers,
        reflect: r.reflect.as_deref().map(reflect_set).transpose()?,
        ambient_depth: r.ambient_depth,
        ambient: r.ambient.as_deref().map(ambient_set).transpose()?,

        merge: !r.no_merge,
        wait_all: r.wait_all,
        wait_lists: r.wait_lists,
        pace: r.pace,
        awake: r.awake,
        only,
        until,
        skip_shaders: r.skip_shader,
        shaders: r.shaders,
        shaders_b: r.shaders_b,
        compare: r.compare,
        debug: r.debug_layer,
        breadcrumbs: r.breadcrumbs,
        pokes: r
            .poke
            .iter()
            .map(|text| poke(text).with_context(|| format!("--poke {text}: not <resource>:<offset>:<bytes>[*<n>]")))
            .collect::<Result<_>>()?,
    };
    if r.load_only {
        let player = play::Player::load(&r.folder, &options)?;
        for n in player.notes() {
            println!("{n}");
        }
        return Ok(());
    }
    if let Some(text) = &r.slots {
        let (list, command) = text
            .split_once(':')
            .and_then(|(l, c)| Some((l.parse().ok()?, c.parse().ok()?)))
            .with_context(|| format!("--slots {text}: not <list>:<command>"))?;
        let player = play::Player::load(&r.folder, &options)?;
        return player.slots(list, command, &mut |line| println!("{line}"));
    }
    if let Some(folder) = &r.images {
        let mut which = Vec::new();
        for text in &r.texture {
            let (id, sub) = text.split_once('.').unwrap_or((text, "0"));
            let bad = || format!("--texture {text}");
            which.push((id.parse().with_context(bad)?, sub.parse().with_context(bad)?));
        }
        let images = play::look::Images {
            which,
            least: r.least,
            folder: folder.clone(),
            width: r.width,
            raw: r.raw,
        };
        let mut player = play::Player::load(&r.folder, &options)?;
        return player.images(&options, &images, &mut |line| println!("{line}"));
    }
    if !r.pixel.is_empty() {
        let mut player = play::Player::load(&r.folder, &options)?;
        let mut pixels = play::pixel::Pixels {
            depth: r.depth,
            written: !r.targets_only,
            ..Default::default()
        };
        if let Some(text) = &r.lists {
            pixels.lists = Some(range(text).with_context(|| format!("--lists {text}"))?);
        }
        let of = match &r.of {
            Some(text) => Some(pair(text, 'x').with_context(|| format!("--of {text}"))?),
            None => None,
        };
        for text in &r.pixel {
            let bad = || format!("--pixel {text}");
            match text.split_once(':') {
                Some((what, at)) => {
                    let (id, sub) = what.split_once('.').unwrap_or((what, "0"));
                    let (x, y) = pair(at, ',').with_context(bad)?;
                    let id = id.parse().with_context(bad)?;
                    let sub = sub.parse().with_context(bad)?;
                    pixels.texels.push((id, sub, x, y));
                }
                None => {
                    let (mut x, mut y) = pair(text, ',').with_context(bad)?;
                    if let (Some((w, h)), Some((pw, ph))) = (of, player.picture_size()) {
                        x = x * pw / w.max(1);
                        y = y * ph / h.max(1);
                    }
                    pixels.points.push((x, y));
                }
            }
        }
        for text in &r.split {
            pixels
                .split
                .push(pair(text, ':').with_context(|| format!("--split {text}"))?);
        }
        return player.pixel(&options, &pixels, &mut |line| println!("{line}"));
    }
    if r.check_written {
        let mut player = play::Player::load(&r.folder, &options)?;
        return player.check_written(&mut |line| println!("{line}"));
    }
    if r.upcopies {
        let mut player = play::Player::load(&r.folder, &options)?;
        return player.upcopies(&options, &mut |line| println!("{line}"));
    }
    let mut watched = Vec::new();
    for text in &r.watch {
        let mut n = text
            .split(':')
            .map(|p| u64::from_str_radix(p.trim_start_matches("0x"), 16));
        let mut next = || {
            n.next()
                .and_then(Result::ok)
                .with_context(|| format!("--watch {text}"))
        };
        let id = text
            .split(':')
            .next()
            .and_then(|p| p.parse().ok())
            .with_context(|| format!("--watch {text}"))?;
        let _ = next();
        watched.push((id, next()?, next()?));
    }
    if let Some(runs) = r
        .diverge
        .or(r.diverge_picture)
        .or((!watched.is_empty()).then_some(2))
    {
        let lists = match &r.lists {
            Some(text) => Some(range(text).with_context(|| format!("--lists {text}"))?),
            None => None,
        };
        let search = play::diverge::Search {
            runs: runs.max(2),
            lists,
            roots: r.roots,
            wait_all: options.wait_all,
            merged: r.watch_merged,
            options: options.clone(),
        };
        let mut player = play::Player::load(&r.folder, &options)?;
        if !watched.is_empty() {
            return player.watch(&search, &watched, &mut |line| println!("{line}"));
        }
        if let Some(text) = &r.draws {
            return player.diverge_draws(&search, text, &mut |line| println!("{line}"));
        }
        if r.diverge_picture.is_some() {
            let commands = match &r.commands {
                Some(text) => Some(range(text).with_context(|| format!("--commands {text}"))?),
                None => None,
            };
            return player
                .diverge_picture(&search, commands, r.step, &mut |line| println!("{line}"));
        }
        return player.diverge(&search, &mut |line| println!("{line}"));
    }
    let reports = play::replay(&r.folder, &options)?;
    for (what, report) in &reports {
        println!("{}", report.text(what));
    }
    if let [(_, before), (_, after)] = &reports[..] {
        println!("{:+.2} ms", after.median_ms() - before.median_ms());
    }
    Ok(())
}

/// Writes the capture's `names.txt` from the containers of a
/// `known-shaders.bin` (entries of a stage byte, a 32-byte hash, a length
/// and the container).
fn names(folder: &std::path::Path, known: &std::path::Path) -> Result<()> {
    let wanted: std::collections::HashMap<String, String> =
        play::title_shaders(folder)?.into_iter().map(|(stage, hash)| (hash, stage)).collect();
    let bytes = std::fs::read(known).with_context(|| format!("{}", known.display()))?;
    let mut lines = std::collections::BTreeMap::new();
    let mut at = 0usize;
    while let Some(head) = bytes.get(at..at + 37) {
        let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]) as usize;
        let Some(container) = bytes.get(at + 37..at + 37 + size) else { break };
        at += 37 + size;
        let hash = blake3::hash(container).to_hex()[..16].to_owned();
        if let Some(stage) = wanted.get(&hash) {
            let traces = if traces_rays(container) { " traces" } else { "" };
            lines.insert(hash.clone(), format!("{hash} {stage} {}{traces}", program_name(container)));
        }
    }
    // The others (the title's mesh programs are not in that file) from the
    // title's files, as `--retranslate` finds them.
    if lines.len() < wanted.len() {
        println!("{} of {} shaders are looked for in the title's files", wanted.len() - lines.len(), wanted.len());
        for root in crate::default_paths(Vec::new()).unwrap_or_default() {
            for entry in walkdir::WalkDir::new(root).into_iter().filter_map(std::result::Result::ok) {
                let size = entry.metadata().map_or(0, |m| m.len());
                if lines.len() == wanted.len() || !entry.file_type().is_file() || size > crate::shader::MAX_FILE {
                    continue;
                }
                let Ok(data) = std::fs::read(entry.path()) else { continue };
                for source in crate::shader::sources(&data) {
                    let Some(bytes) = source.bytes() else { continue };
                    let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
                    if let Some(stage) = wanted.get(&hash)
                        && !lines.contains_key(&hash)
                    {
                        let traces = if traces_rays(&bytes) { " traces" } else { "" };
                        lines.insert(hash.clone(), format!("{hash} {stage} {}{traces}", program_name(&bytes)));
                    }
                }
            }
        }
    }
    let path = play::find(folder)?.join("names.txt");
    let text: Vec<&String> = lines.values().collect();
    std::fs::write(&path, text.iter().map(|l| format!("{l}\n")).collect::<String>())?;
    println!(
        "{} of {} shaders named, {} trace rays: {}",
        lines.len(),
        wanted.len(),
        lines.values().filter(|l| l.ends_with(" traces")).count(),
        path.display()
    );
    Ok(())
}

/// The program's name in its container (`CS_Name_1234abcd_Wrapped`, without
/// the hash and the end), or `unnamed`.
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

/// Whether a program of the container runs the ray-tracing node test.
fn traces_rays(container: &[u8]) -> bool {
    let Ok(c) = victory_shader::Container::parse(container) else { return false };
    let Some(part) = c.part(victory_shader::FourCC::DXIL) else { return false };
    let Ok(programs) = victory_shader::native_programs(part.data) else { return false };
    programs.iter().any(|p| {
        victory_shader::gfx10::decode(&p.code)
            .is_ok_and(|all| all.iter().any(|i| i.name().is_some_and(|n| n.starts_with("image_bvh"))))
    })
}

/// Translates the capture's shaders into `into`.
fn retranslate(folder: &std::path::Path, into: &std::path::Path, view_limit: u32, raw_views: u32) -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let wanted = play::title_shaders(folder)?;
    let kept = play::find(folder)?.with_file_name("containers");
    std::fs::create_dir_all(&kept)?;
    std::fs::create_dir_all(into)?;
    let mut missing: std::collections::HashSet<&str> = wanted
        .iter()
        .map(|w| w.1.as_str())
        .filter(|h| !kept.join(format!("{h}.cdxil")).exists())
        .collect();
    // `VICTORY_RETRANSLATE_KEPT=1`: only the containers kept beside the
    // capture (a second translation with other switches; the title's files
    // are not read again for the few that are in none of them).
    let kept_only = std::env::var_os("VICTORY_RETRANSLATE_KEPT").is_some_and(|v| v == "1");
    if !missing.is_empty() && !kept_only {
        println!("{} of {} containers are looked for in the title's files", missing.len(), wanted.len());
        for root in crate::default_paths(Vec::new())? {
            for entry in walkdir::WalkDir::new(root).into_iter().filter_map(std::result::Result::ok) {
                let size = entry.metadata().map_or(0, |m| m.len());
                if missing.is_empty() || !entry.file_type().is_file() || size > crate::shader::MAX_FILE {
                    continue;
                }
                let Ok(data) = std::fs::read(entry.path()) else { continue };
                for source in crate::shader::sources(&data) {
                    let Some(bytes) = source.bytes() else { continue };
                    let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
                    if missing.remove(hash.as_str()) {
                        std::fs::write(kept.join(format!("{hash}.cdxil")), &bytes[..])?;
                    }
                }
            }
        }
    }
    println!("{} containers not found", missing.len());
    victory_shader::emit::set_host_max_wave(64);
    victory_shader::emit::set_host_rdna(true);
    victory_shader::emit::set_view_heap_limit(view_limit);
    victory_shader::emit::set_raw_views(raw_views);
    let all: Vec<_> = wanted.iter().collect();
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let started = std::time::Instant::now();
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            s.spawn(|| {
                while let Some((stage, hash)) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let Ok(bytes) = std::fs::read(kept.join(format!("{hash}.cdxil"))) else { continue };
                    match victory_shader::emit::translate(&bytes) {
                        Ok(t) => {
                            if std::fs::write(into.join(format!("{hash}.dxil")), &t.dxil).is_ok() {
                                done.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        Err(e) => println!("{stage} {hash}: {e}"),
                    }
                }
            });
        }
    });
    println!("{} of {} shaders translated, {:.1} s", done.into_inner(), all.len(), started.elapsed().as_secs_f64());
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn ranges() {
        assert_eq!(super::range("3..7"), Some((3, 7)));
        assert_eq!(super::range("5"), Some((5, 5)));
        assert_eq!(super::range("x"), None);
        assert_eq!(super::pair("12,7", ','), Some((12, 7)));
        assert_eq!(super::pair("12", ','), None);
        assert_eq!(super::range("1..x"), None);
    }

    #[test]
    fn program_names() {
        assert_eq!(super::program_name(b"\0\x01CS_TraceRays_Mixed_a911b49c_Wrapped\0"), "CS_TraceRays_Mixed");
        assert_eq!(super::program_name(b"x PS_Clear_Wrapped y"), "PS_Clear");
        assert_eq!(super::program_name(b"nothing here"), "unnamed");
        assert!(!super::traces_rays(b"not a container"));
    }

    #[test]
    fn pokes() {
        use super::play::Poke;
        let p = super::poke("56405:1a:003c*3").unwrap();
        assert_eq!(p, Poke { res: 56405, at: 0x1a, bytes: vec![0, 0x3c, 0, 0x3c, 0, 0x3c] });
        assert_eq!(super::poke("#7:0x10:ff").unwrap(), Poke { res: 7, at: 0x10, bytes: vec![0xff] });
        assert_eq!(super::poke("7:10:f"), None, "half a byte");
        assert_eq!(super::poke("7:10"), None, "no bytes");
        assert_eq!(super::poke("x:10:ff"), None);
    }
}
