# Title patch candidates (game_scarlett_master.exe 1.0.2.1)

Places in the title's code that could be patched at load so it behaves more like a PC game on
this PC (RX 9070 XT 16 GB, Ryzen 9950X3D 16C/32T). Offsets are image offsets (image base
0x140000000). Function names are the `vic_*` names given in the Ghidra project.

What sets the frame today (README, `docs/findings.md`): our submit thread (~40 ms) and the card
(~36 ms). The title's own CPU work is not the wall, so patches that add title threads or title
work do not make frames faster; patches that remove stalls on the title's render thread, or that
make streaming keep up, do. Evidence below marked "run 10:38" comes from the user's log
`play-20261127-103811-fast.log` (`-Fast`, Series X profile): the title's own streaming probe
(`VICTORY_TITLE_STREAM_PROBE`) and our DirectStorage lines, every 5 s.

## Ranked

| # | Candidate | Where | State |
|---|---|---|---|
| 1 | Streaming batch ring 16 -> 32 | +0x28cb7d0 | **Implemented**, `VICTORY_TITLE_STREAM_RING` |
| 2 | Texture job list caps x2 | +0x3bdd9b0 | **Implemented**, `VICTORY_TITLE_TEX_JOB_CAPS` |
| 3 | Texture job list pool 64 -> more | +0x3bddca0 | Candidate (try if lists still run out after 1 and 2) |
| 4 | Batch wait / ring lock `Sleep(1)` polls | +0xe8960, +0x54df0 | Candidate, low value once 1 is on |
| 5 | Texture level pool limit 6,236 MB | +0x2479690 | Not binding (run 10:38): leave |
| 6 | Ring in-flight budget 512 MB | +0x4f2a440 | Not binding (run 10:38): leave |
| 7 | Job system worker counts (8 + 5 + 1 + 1) | +0x6188d28 | **Unsafe**: fixed per-worker arrays |
| 8 | Model streamer "2 frames old" gate | +0x2a8bf10 | Not a gate: it is 2 **ms** (renamed) |
| 9 | Render-phase handshakes with `Sleep(1)` | +0x11fb10, +0x126820 | Suspend/resume only: leave |

## 1. Streaming batch ring: 16 batches -> 32 (implemented)

**What the title does.** `vic_InitStreamBatchRing16` (+0x28cb7d0) allocates an array of 16
batch pointers (`mov ecx, 80h` at +0x28cb7e7) and creates one batch per slot
(`call [device+210h]`, CreateBatch(0x1000, 1, 2, 0)) while the count byte +0x9c3e0bf is below 16
(`cmp cl, 10h` at +0x28cb865). A batch that cannot be created ends the loop (at least two are
required). Every user wraps indexes at that count byte, not at a constant:
`vic_StreamRingGetCurrentBatch` (+0x4f8eca0), `vic_StreamRingWaitOldestBatch` (+0x28c8c90),
`vic_StreamRingRetireCompleted` (+0x65c0), the free-slot count in +0x4f2a4d0 (+0x9c3e0c1).
The two other per-slot arrays (+0x9c3e098, +0x9c3e070) are allocated from the count. The pages'
busy marks (+0x71bfab0) are per page, not per slot. When every slot is in flight,
`vic_StreamRingGetCurrentBatch` calls `vic_StreamRingWaitOldestBatch`, which waits through the
batch's vtable +0x248 (`vic_DsWaitBatchSleepPoll`, +0xe8960: `Sleep(1)` until done). It is
reached from `vic_TextureMipCommitPagesAndRead` (+0x43c4850) through `vic_StreamRingEnqueueRead`
/ `vic_StreamRingEnqueuePageOp`, that is from the texture pump on the render thread, and from the
model streamer.

**Evidence (run 10:38).** While moving: 76-127 batches begun a second, "at most 16 in flight" in
most 5 s windows, the 64 job lists used up ("at least 0 free of 64", up to 63 waiting, i.e.
requests ~3 s late at 22 fps). Our DirectStorage wrote statuses 6-22 ms after enqueue with 2-3.5
of 32 workers busy and no staging waits; the title found them done 5-30 ms later. The ring is
full because the title notices completions late, not because reads are slow.

**Patch.** `VICTORY_TITLE_STREAM_RING=<n>` (16-64): the array allocation becomes `n * 8` and the
loop bound `n`. The 154-byte prefix of the function is compared first.

**Expected effect.** The render thread (and the model streamer) no longer sleep in 1 ms steps for
the oldest batch while streaming; job lists drain faster, so textures of what comes into view
appear sooner. No effect when not streaming.

**Risk.** Low. More DirectStorage queues (ours are dynamic) and n-16 more batch objects from the
title's allocator; if it cannot make them, the title's own loop stops at what it made.

**Verify.** Log: "texture streaming: the title's batch ring holds 32 batches". The probe line:
"at most N in flight" should go above 16 while moving, "job lists ... waiting" should fall and
"free of 64" stay above 0; frame time while driving should not rise.

## 2. Texture job list caps x2 (implemented)

**What the title does.** `vic_SetTexJobListCaps` (+0x3bdd9b0) sets the caps that
`vic_TexRequestSkipForListCaps` (+0xfcf00) checks while the main thread builds a frame's texture
level job list: 1,024 pages of 64 KiB (+0x9c3e1c8), 512 changes (+0x9c3e1c4), 128 new textures
(+0x9c3e1c0) outside loading screens; 0x100000 each in loading screens (`vic_SetTexJobListCaps(1)`
from +0x6ed1c0). The list's entries come from a growing pool (+0x9c3e1a0, grown by +0x3bde340), so
any count fits structurally. One list a frame at most (64 lists, +0x3bddca0).

**Patch.** `VICTORY_TITLE_TEX_JOB_CAPS=<x>` (1-4): the three non-loading immediates
(`mov r9d, 400h`, `mov edx, 200h`, `mov r8d, 80h`) are multiplied by `x`. The whole function
(57 bytes) is compared first. Capped at 4 so a list (at most `x` x 64 MB of pages) stays well
inside the 512 MB in-flight budget it must fit in to be issued (+0x4f2a440).

**Expected effect.** Up to `x` times the texture level changes per frame (at 20-25 fps the title
streams 64 MB of pages a frame at most), fewer lists for the same work, so the 64-list pool runs
out less. Textures sharpen sooner.

**Risk.** Medium-low. Bigger lists mean more page mappings and reads in one frame (render thread
work, our page-mapping copies), so possible hitches; more batches per list, so use it **with**
candidate 1 (`-Stream` sets both).

**Verify.** Log: "a texture job list takes up to 2048 pages, 1024 changes and 256 new textures".
Watch the probe's waiting lists and the frame time (p95) while driving.

## 3. Texture job list pool: 64 lists (candidate)

+0x3bddca0 allocates 64 list records of 0x98 bytes (`0x2600`) and links them with a vectorized
loop (count 0x40, last-element bound 0x3e). When it is used up, `vic_TexJobListTakeFree`
(+0x20cf700) returns null and that frame's requests wait. Raising it means three immediates
(0x2600, 0x40, 0x3e) in a vectorized loop: worth doing only if, with 1 and 2 on, the probe still
shows "at least 0 free of 64". Risk medium (the loop must be re-read instruction by instruction).

**Measured (2026-11-28, `-Fast -Stream -SoftPages`, release run 02:30).** While driving the
probe says "at least 0 free of 64" with 40-56 lists waiting, but also that the first waiting
list was due and still held at 70-93% of looks: the lists wait because the pump will not issue
them (a batch not seen done holds their pages), not because the pool is short. More lists would
only queue more. Not binding; leave it.

## 4. `Sleep(1)` polls in the streaming waits (candidate)

**Measured (same run, its 91 s release profile).** Of 1.48 million samples of the title's threads,
none is in `vic_DsWaitBatchSleepPoll` (+0xe8960), 2 in `vic_StreamRingWaitOldestBatch`, 237 in
`vic_StreamBatchScopeBegin` (+0x54df0), none of them in `Sleep`. With the ring at 32 the most in
flight is 6-12. Not binding; leave it.

What does bind while driving: `vic_StreamRingRetireCompleted` (+0x65c0) retires the ring in order
(it asks the oldest batch whether it is done and stops at the first that is not), from the pump
(+0x121f20) once or twice a frame. Our status entries were written 8-11 ms after their enqueue on
average, but the title found them done 30-76 ms after that (longest 0.2-1 s), so the next list
touching the same pages waits one to three frames. `dstorage.rs` now finishes batches in the
ring's order (`VICTORY_DSTORAGE_ORDER`, docs/streaming-paths.md).

`vic_DsWaitBatchSleepPoll` (+0xe8960) polls a batch with `Sleep(1)`; `vic_StreamBatchScopeBegin`
(+0x54df0) sleeps 1 ms per failed try of the ring lock (+0x78f6940) when called blocking. The
render thread's pump and the model streamer call it non-blocking (block=0 at +0x4fd23d3,
+0x4fd250d, +0x504972f), so only synchronous page allocations/frees wait there
(`vic_AllocTiledPoolPagesSync`, `vic_FreeTiledPoolPages`). With candidate 1 the batch wait is
rare. A patch would replace the `Sleep(1)` with a short spin; measure with `VICTORY_PROFILE`
first.

## 5. Texture level pool limit (not binding)

`vic_InitStreamingBudgets` (+0x2479690): `mov r11, 185c00000h` (6,236 MB; Series S 3,977 MB via
`cmov`), checked in `vic_TexLevelPoolReserve` (+0x221c0c0). Run 10:38: peak 3,673 MB of 6,236,
over-limit mark never seen. The memory behind it is the title's own heaps
(`vic_SelectMemTypeHeapSizes` +0x1e1ced0: table at +0x61862a8, entry 7 = 7,218 MB on Series X,
4,722 MB on Series S), which a higher limit could run past. Leave it; on the Series S profile,
check the probe for the over-limit mark before considering it.

Lowering it is another matter: the card holds copies of what the pool holds, and at 3.0 GB of
levels they do not fit beside the targets on a card with 11 GB for this process. A lower limit
has the title itself choose what to hold. `VICTORY_TITLE_TEX_POOL_MB=<mb>` (1024-6236, off)
changes the two immediates after comparing the function (`stream_limits.rs`). A level past the
limit is not taken and sets the over-limit mark (+0x98d26d0), which +0x9da980 (the texture
manager's frame begin) reads: with it the cut-off at +0x16700 of the manager stays 0xffff, without
it it is the one at +0x16702. Not followed further, so what the title drops first is not known.

## 6. Ring in-flight budget 512 MB (not binding)

`vic_StreamRingReserveBudget` (+0x4f2a440): `cmp rdx, 20000000h` at +0x4f2a483. Run 10:38: at most
90 MB in flight while moving (one 489 MB spike while loading). Leave it.

## 7. Job system worker counts (unsafe)

+0x221edc0 creates the job pools with `vic_JobPoolCreateWorkers` (+0x1ad0d60) from configs at
+0x6188d28 (24 bytes each: depth, workers, priority, pad, affinity table): pool 0 8 workers,
pool 1 5, pool 3 1 (priority 15), pool 2 (+0x6188d70) 1. Affinity is "all logical processors"
(`vic_CountCoresAndLogicalProcessors` +0x1f67680 through GetLogicalProcessorInformation, which the
host answers: 32 here), so the workers already spread over the PC's threads. The worker index
lives in TLS +0x530 (`vic_JobGetWorkerIndexTls530`, +0x502fd60) and indexes fixed static arrays
(+0x87668a0 in +0x52e3b40/+0xc48bd0, object +0x188 in +0x502fd30): more workers would write past
them. Do not raise. (The title's CPU is not the wall anyway.)

## 8. Model streamer flush gate (not a gate)

`vic_StreamerFlushBatchIfTwoMsOld` (+0x2a8bf10, was "...TwoFramesOld"): `cmp eax, 2` compares
`vic_GetTimeMs()` (+0x4e4ba80, QPC to ms) with the batch's start: a partly filled batch is flushed
once it is 2 **milliseconds** old. Nothing to gain.

## 9. Render-phase handshakes (leave)

+0x11fb10 (CAS of the phase +0x745563c with `Sleep(1)` between tries) and +0x126820 (wait for a
phase with `Sleep(1)`) are used by +0x11fa50 / +0x11f920 (phases 1-4: the suspend/resume path),
not every frame.

## Already done elsewhere (for reference)

Frame rate (`frame_rate.rs`), output size/render scale (`resolution.rs`), constant buffers on 256
bytes and a bigger constant ring (`constant_ring.rs`), the pump retiring first (`stream_pump.rs`),
descriptor copies through the device (the device's byte +0x18, read by `vic_CopySrvRecordGated`
+0x4fd2b50, is set by our device so the title calls CopyDescriptorsSimple instead of writing
heap bytes).

# Second pass: GPU work per frame (2026-11-27, afternoon)

The card is now the wall (run 12:57: 95-97 % busy in long stretches, about 30 ms of card time a
frame at 4K output). This pass looks for title-side ways to cut card work. Work in progress:
sections are written as they are found. Tools: Ghidra was unavailable for most of the pass (no
instance until a restart); a small `yaxpeax-x86` disassembler over the PE (xrefs, immediates,
byte patterns, joaat names) did the sweeps.

## A. Render resolution: no dynamic resolution on Series X

- The upscaler the title picks on Series X is its own (kind 6, `+0x7e93f0`; FidelityFX, kind 7,
  only on Series S with a flag). Its object is the static `+0x7b99040`, vtable `+0x6300bf0`.
- Slot +0x48 (`+0x28f1e70`) sets the scale `[obj+0x90] = 2/3` and the largest scale
  `[obj+0x94] = max(2/3, IsSeriesS() ? 1.0 : 2/3)` (`+0x1fb4300`; `IsSeriesS` is `+0x75140`:
  `XSystemGetDeviceType() == 6`, Lockhart, cached in `+0x71b63b0`).
- Slot +0x50 (`+0x7e9440`) is the render size: `size * clamp(scale)` (below 0.2 it is 0.2, above
  1.0 it is 1.0). Slot +0x58 (`+0x7e9380`) the largest size (`+0x94`), which the targets are made at.
- Nothing else writes `+0x90`: the render size is computed once, by `+0x1de4030`, into
  `+0x8fdc558/+0x8fdc55c` (render) from the output size in `+0x8fdc560/+0x91ac9fc`. So at 4K output
  the scene is drawn at 2560x1440 every frame, whatever the card's time. No GPU-time governor
  feeds it.
- `+0x1de4030` also computes a second size, output x `num/den` of the settings' **scalingMode**
  (advancedGraphics +0xb4, copied to `+0x85642b4` by `+0x5eb77a0`; ratio tables `+0x655bc78` /
  `+0x655bcb4`: mode 0 1/1, 1 1/2, 2 2/3, 3 3/4, 4 4/5, 5 5/6, 6 7/8, 7 9/10, 8 11/12, 9 14/15,
  10 29/30, 11 5/4, 12 3/2, 13 7/4, 14 2/1, 15 5/2) into `+0x99fecf8/+0x99fecfc`, read by many
  passes (`+0x13b5a0`, `+0x1f01a0`, `+0x20afa0`, `+0x227b20`, `+0x496260`, `+0x4db220`...).
  Default 0 (1/1). Not yet known what is drawn at that size.

## B. The title's GPU timestamps

The title asks for four GPU timestamps a frame (two pairs, end in the first eight bytes, start
in the second: `crates/victory-gpu/src/queue.rs`, `gpu_load`), written through the list's
bottom-of-pipe 64-bit write (list vtable +0x230, flag 1). Our layer writes all of them when the
frame's last submission lands, so every pair says the card took ~0 ms (`VICTORY_GPU_LOAD_MS`
can fake a value). Since the render scale above is fixed, no dynamic resolution reads them;
the reader was not found yet.

## C. The settings the console build fixes (`settings.xml` and hidden enums)

The title's settings (`Z:\settings\settings.xml`, `rage__fwSystemSettingsCollection`) are parsed
with RAGE parser metadata kept in `.data` (`+0x6c36000..+0x6c39300`): per structure a header
(name hash, size, `80 0d`, then u32 member offsets), a member count and a u16 table of record
offsets, and records of 0x2c bytes (simple members: hash, type 0 bool / 5-6 int / 7 float, the
default as a double at +0xc) or 0x37 bytes (type 0x0e, enums). Member names are joaat hashes
(case kept); names of enum members were recovered by trying `<word><Word>Quality` hashes.

**Enums are not written to settings.xml** (the build has no names for them), so the XML cannot
change them: they keep what the object had before loading. The non-enum members in the XML are
read back and applied.

Layout of the live collection (offsets from the collection; graphics at +0x10, advancedGraphics
at +0x90, video at +0x1d8):

| coll+ | member | type, default |
|---|---|---|
| 0x44 | graphics.ambientLightingQuality | enum, 1 |
| 0x50 | graphics.directionalShadowQuality | enum, 0 |
| 0x58 | graphics.globalIlluminationQuality | enum, 0 |
| 0x60 | graphics.hairQuality | enum, 0 |
| 0x64 | graphics.lightingQuality | enum, 0 |
| 0x68 | graphics.localShadowQuality | enum, 0 |
| 0x6c | graphics.mirrorQuality | enum, 0 |
| 0x70 | graphics.particleQuality | enum, 0 |
| 0x74 | graphics.reflectionQuality | enum, 0 |
| 0x78 | graphics.(hash 0x76e4a5a4) | enum, 1 |
| 0x7c | graphics.taa | enum, 1 |
| 0x80 | graphics.tessellation | enum, 0 |
| 0x84 | graphics.textureQuality | enum, 0 |
| 0x88 | graphics.volumetricsQuality | enum, 0 |
| 0x8c | graphics.waterQuality | enum, 0 |
| 0xa4 / 0xa8 / 0xb8 | advanced (hashes 0xce1eb1e5, 0x630804f1, 0xc2da44e4) | enum, 2 / 0 / 2 |
| 0xb0 | advanced.decalQuality | enum, 2 |
| 0x128 | advanced.particleLightingQuality | enum, 0 |
| 0x138 | advanced.(hash 0x8705a3e2) | enum, 0 |
| 0x141 | advanced.rtDynamicShadows | bool, 1 |
| 0x144 | advanced.scalingMode | enum, 0 |
| 0x148 | advanced.scatteringVolumeQuality | enum, 1 |
| 0x154 | advanced.(hash 0x6dd58bc1) | enum, 1 |
| 0x168 | advanced.ssroSampleCount | int, 2 |
| 0x16c / 0x170 | advanced.terrainQuality / terrainShadowQuality | enum, 0 / 1 |
| 0x178 / 0x180 | advanced.treeQuality / imposterQuality | enum, 0 / 1 |
| 0x190 / 0x194 | advanced.volumetricsLightingQuality / (hash 0xa7b422a1) | enum, 1 / 1 |
| 0x198 | advanced.volumetricsRaymarchResolutionUnclamped | bool, 0 |
| 0x19c | advanced.waterLightingQuality | enum, 0 |
| 0x1a0 / 0x1a4 | advanced.waterReflectionResX / Y | int, 1024 / 512 (XML: 512 / 256) |
| 0x1ac..0x1c0 | advanced.waterReflection / Refraction / Simulation / (0x830ee97f) / Tessellation Quality, (0xfda664e0) | enum, 1 1 2 2 2 1 |
| 0x204 / 0x208 / 0x210 | video.resolutionFullscreen / frameRateLimit | (see `resolution.rs`, `frame_rate.rs`) |

The live collection is a heap object: `GetCurrentSettings` (`+0x504c1b0` -> `+0x504c1c0`,
`(*(*[+0xaad3ce0]+8))->vfunc48() + 0x450`), called from 79 functions. `+0x22434a0` applies it
(it is the function `resolution.rs` and `frame_rate.rs` patch): it copies members into the
renderer's globals or calls their setters, e.g. scalingMode -> `+0x85642b4`, decalQuality ->
`+0xa49ec7c`, lodScale -> `+0xa15e200`, the texture LOD scales -> `+0x7453e20`,
volumetricsLighting / 0xa7b422a1 -> `+0x849ad3c` / `+0x849ad38`, localShadowQuality >= 3 ->
`+0x5edeb90`, and hands the whole object to `+0x58dd9d0` and `+0x5ad09f0`.

**Directional (sun) shadows.** `+0x1ce8bb0(out, directionalShadowQuality, coll+0x138, half)`
gives the cascade size from the table `+0x63deff8`: quality 0 -> 1536, 1 -> 1280, 2 -> 2048,
3 -> 4096 (the atlas is 4 cascades wide: 6144x1536 at 0). Used by `+0x5ad09f0` (texel scale)
and by `+0xcc38a0`, which makes the shadow map target (`+0x501f4a0`) from
`GetCurrentSettings()`; `+0xcc38a0` runs again from `+0x3292f80` / `+0x57060b0` when the settings
change. So quality 0 is the console's own level, 1 is lower.
`+0xcc1a70` (from `GetCurrentSettings()`) makes the local lights' shadow atlases with the tile
size of `+0x5ed7bd0`: `localShadowQuality` 0 -> 384, 1 and 2 -> 512, 3 -> 1024 (table
`+0x63def88`); if an atlas cannot be made it lowers the level by one and tries again (`int3` below
0). So for this one 0 is the lowest.

## D. When settings are applied (for anyone looking at in-game menus)

- `SetSystemSettingsAndApply` (`+0x1d70c40`, Ghidra name; callers `+0x1eb9350`, `+0x22429d0`,
  `+0x5b56420`) copies the new settings into the manager's current copy (`+0x1d70750`, manager
  +0x848; the collection is +0xc98 of the manager), raises the change notification
  (`+0x5bf9da0`, old and new) and calls `ApplySystemSettingsToRenderer` (`+0x22434a0`) on the live
  collection.
- `RegisterSettingsChangedListeners` (`+0x21b7a40`) registers ~50 listeners on the settings-changed
  event (`[+0x75de450]` vfunc +0x68), among them the render size (`+0x26192a0` -> `+0x1de4030`),
  the sun's shadow map target (`+0x3292f80` -> `+0xcc38a0`), GI (`+0x57097c0` -> `+0xcd3b40` with
  `globalIlluminationQuality`), `+0x5c13630`, `+0x570ab60`, `+0x57086f0`, `+0x56f6cc0`... So the
  settings apply **live**: targets are remade when they change, not only at boot.
- Everything that reads settings at run time asks `GetCurrentSystemSettings` (`+0x504c1c0`, through
  the thunk `+0x504c1b0`; 79 calling functions).
- `settings.xml` is read into the same object at start; its non-enum members (`lodScale`,
  `grassLod`, `ssroSampleCount`, `waterReflectionResX/Y`, `rtDynamicShadows`, `motionBlur`...) are
  applied, so editing the file (with the title closed) changes them. The enum members never
  appear in it (section C).

## E. Implemented: `VICTORY_TITLE_QUALITY` (tool, off by default)

`crates/victory-loader/src/title_quality.rs`. `VICTORY_TITLE_QUALITY=name=value,...` (names from
the table in C, enum members only, values range-checked) stores the levels into the live object:
the thunk `+0x504c1b0` becomes a jump to code that calls the getter and stores them into the object
it returns, and the first 8 bytes of `+0x22434a0` (`push rsi/rdi/rbp/rbx ; sub rsp, 38h`) become a
jump to code that stores them into `rcx`, runs those instructions and jumps back. The thunk, the
getter's first 29 bytes and the apply function's first 21 bytes are compared first; another build
is left alone ("quality: not patched"). Because only enums are stored, nothing is written back to
`settings.xml`. Tests: parsing, the stubs' encoding, the layout's displacements (the getter's
global `+0xaad3ce0`, its virtual function `+0x5073a10`), and a run on a fake image (getter and
apply see the levels; a second apply is refused as "differs").

Log: "quality: the title's settings getter and apply at title+site patched to hold the levels
asked". The settings probe (`crates/victory-hle/src/title_settings.rs`,
`VICTORY_TITLE_SETTINGS_PROBE`, on unless `0`, reads only) logs the live levels when they first
appear and whenever one changes: "title settings: the live quality levels". Read that line once to
learn which levels the console build actually runs at before choosing values.

Per the user's call (2026-11-27), no lower preset is wired into `play.ps1`: this is a tool for
measured A/B runs, not a default.

## F. scalingMode is a post-upscale resolution scale (not tried)

`+0x1de4030` (render size, a settings listener) makes the upscaler's output size `+0x99fecf8/c` =
output x scalingMode's ratio, while the render size stays 2/3 of the output. The own upscaler's
slot +0x68 (`+0x28f3d20`) hands both to `+0x575a640` (its resources), and `+0x1edb000`,
`+0x200ebb0`, `+0x5577410` make an extra target and a final pass when that size differs from the
output or scalingMode != 0. So scalingMode 3 (3/4) would upscale 2560x1440 to 2880x1620 and run the
passes after the upscaler at that size, then scale to 4K. A picture change (softer), so not
pursued here; listed because it is the title's own path and needs no code.

## G. The title's GPU-time measurement

Answered in A and B: the render scale is a constant set once (2/3 on Series X), nothing changes it
per frame, and the four GPU timestamps a frame (that our layer makes read ~0 ms) do not feed a
resolution or quality governor that could be found. Nothing to fix there; `VICTORY_GPU_LOAD_MS`
changes nothing visible for the same reason.

## H. Candidates for the same picture at less card time (not implemented)

1. **Ray traces that cannot hit.** Without `VICTORY_BVH_BUILDER` the dynamic structures are never
   built and the packed static ones never unpacked (`docs/fork-ray-tracing.md`), so every ray
   misses, yet the title still dispatches its trace passes every frame (with the builder, in the
   dorm: `RaytraceVBuffer` 7.9 ms, screen probes 6.4, irradiance cache 3.5, primary probes 2.3,
   shadows 1.6). With no hits they end early, but they still run over the screen. Next step: a
   timing run (`VICTORY_GPU_TIMING=1`, builder off) to see what they cost now; if it is several
   ms, the cheapest same-picture cut is in our layer (skip those dispatches when the builder is off
   and write what a miss writes), not in the title. `rtDynamicShadows` (settings.xml) only gates
   the dynamic shadow rays and may bring back raster shadows instead: an experiment, not a fix.
2. **settings.xml members that cost card time** (picture changes, for the user to judge):
   `ssroSampleCount` 2, `waterReflectionResX/Y` 512x256, `volumetricsRaymarchResolutionUnclamped`
   false (already the cheap one), `motionBlur`, `lensFlaresScreenResDivExponent` 2.

## Ranked (second pass)

| # | Candidate | Where | State |
|---|---|---|---|
| 1 | Settings enums out of reach of settings.xml | `+0x504c1b0`, `+0x22434a0` | **Implemented**, `VICTORY_TITLE_QUALITY` (tool, off) |
| 2 | Live settings levels in the log | `[[+0xaad3ce0]+8]+0xc98` | **Implemented**, settings probe (on, read only) |
| 3 | Trace passes with no structures to hit | layer side | Candidate: measure first (H1) |
| 4 | scalingMode post-upscale scale | `+0x1de4030`, `+0x1edb000` | Picture change: not pursued (F) |
| 5 | Dynamic resolution / GPU-time governor | `+0x28f1e70`, `+0x7e9440` | None exists on Series X (A, G) |

# Third pass: what the title decides that our submit thread pays for (2026-11-28)

The submitting thread of ours is the wall now: 33-40 ms of work a frame (`-Fast -Stream
-SoftPages`, runs 02:30, 03:05, 03:39, 03:44), the card 84-95 % busy. Its cost goes by prepared
passes (about 18 a frame for 51-62 title submissions), and a pass ends where the joining of
submissions stops. Averaged over the gameplay lines of those four runs (`what ended the parts
prepared together, per frame`):

| what ended a pass | per frame |
|---|---|
| a wait for a memory value not met | 5.8-6.8 |
| nothing more of the queue in the line | 4.8-6.6 |
| CPU reads of what the parts before write | 1.9-2.2 |
| 8 parts (`VICTORY_JOIN_PARTS`) | 1.6-2.2 |
| 48 lists (`VICTORY_JOIN_LISTS`) | 1.0-1.1 |
| a present | 0.8-1.0 |

Ghidra names given in this pass start with `vic_` as before (`vic_SubmitThreadMain`,
`vic_SubmitCacheFlushListAlone`, `vic_SubmitRingPush`, `vic_QueueKick`, `vic_GfxWaitLabelGE`,
`vic_ComputeWaitLabelGE`, `vic_GfxBeginPassAfterTask`, `vic_ComputeBeginPassAfterTask`). Note for
anyone sweeping the title's list calls: in this build the console part of the list's vtable is two
slots later than the GDK header's order from ExecuteIndirect on (`victory-gpu`'s `newer_slot`):
bottom-of-pipe writes are +0x238/+0x240, waits for memory values +0x248/+0x250.

## Ranked (third pass)

| # | Candidate | Where | State |
|---|---|---|---|
| 1 | Pass dependencies as waits for memory values | +0x2484ad0, +0x248ff40 | Found; no safe title patch (layer-side next step) |
| 2 | The cache-flush list submitted alone, cutting the call | +0x2481e90, +0x2482660 | **Implemented**, `VICTORY_TITLE_SUBMIT_MERGE` (off) |
| 3 | Our own join limits (8 parts, 48 lists) | layer | Switches exist: try `VICTORY_JOIN_PARTS=16` |
| 4 | Kicks as passes finish (line found empty) | +0x50bb280 (10 callers) | Not binding: the line waits for the title |
| 5 | Descriptor tables made afresh every draw | +0x4d9f400, +0x4d9efd0, +0x4eec8e0 | Renderer design: not a load-time patch |
| 6 | CPU reads of GPU-written data | not traced | Next pass |

## 1. Pass dependencies are waits for memory values (found, not patched)

The waits that end 6-7 passes a frame are the title's render-graph dependencies.
`vic_GfxWaitLabelGE` (+0x2484ad0) records `Wait64BitValueX(label, GREATER_EQUAL, frame, flags 1)`
(list slot +0x250; flags 1 is the prefetch parser) into the graphics context (+0x12780 of the
renderer), `vic_ComputeWaitLabelGE` (+0x248ff40) the same with flags 0 into the compute context
(+0x12300). The reference is the frame counter (+0xa9437ac), the label a task object's +0x50
(state +0x20, next +0x28/+0x40, kind +0x48). They are reached from
`vic_GfxBeginPassAfterTask` (+0x4e39d60, 17 callers) and `vic_ComputeBeginPassAfterTask`
(+0x5207e20, 10 callers): a pass first declares its resource transitions through a callback
(+0x5378d50 is one: the depth pyramid and other targets with their states), then waits for the pass
it depends on. Our layer counts a wait as met when the memory holds the value, when a list already
in the pass writes it at its bottom of pipe (32 a frame are met that way), or when a flight's write
will; the 6-7 that are not met are labels written by work not yet in the line, most likely the
other queue's pass, submitted after the waiting one (on the console the waiting queue simply
stalls).

No safe title patch: dropping a wait races the producer; making the producer be submitted first
means reordering the job system's kicks. On the layer side the next steps are a log line of the
unmet waits by queue and address (who writes them, how late), and, if they are the other queue's
bottom-of-pipe writes, letting a pass take in the other queue's parts that are already in the line
and write the label instead of ending. Expected: up to 6 fewer passes a frame (of ~18), each about
1.5-2 ms of the submitting thread's asking, refresh flushes, snapshots and send.

## 2. The cache-flush list: implemented, `VICTORY_TITLE_SUBMIT_MERGE` (off by default)

`crates/victory-loader/src/submit_merge.rs`. The title's submission thread
(`vic_SubmitThreadMain`, +0x2481e90, its ring of 96 records at +0x75df2a8 filled by
`vic_SubmitRingPush` +0x1f6330 from the per-queue kicks) puts lists in a row into one
ExecuteCommandListsX (queue slot +0x118, up to 256 lists, frame token, flags 3). An entry flagged at
+0x28 wants its queue's cache-flush list first: one of five lists recorded once at start
(+0x2478440: a sync with wait flags, slot +0x420 `0x700000`, a GPU cache operation, slot +0x418
`0xc3c0`/`0xc380`, closed; kept at +0x75e7300 by queue). For it the thread submits what it gathered,
then the flush list alone (`vic_SubmitCacheFlushListAlone`, +0x2482660), then goes on: three calls
where one does, since lists of one call run in order as successive calls do.

Evidence: of our submit's samples called from the title in the profiles, 14 of 128
(profile-030558, diagnostics) and 11 of 138 (the release profile) come from +0x2482660, so about a
tenth of the 50-60 submissions a frame are the flush list alone and about as many again are the
calls cut before it. Each is a part for our line (8 parts end 1.6-2.2 passes a frame) and, with
`VICTORY_JOIN_SEND` (38.7 parts a frame sent behind a full wait in run 03:39), a full wait of the
card where the title asked only for its own sync.

Patch: the flag test at +0x248211b (`jnz` flush, `test dil, dil`, `jz` gather: 7 bytes) jumps to
code of ours. For a flagged list entry whose queue has a flush list, with room for two more lists
and the flush list not gathered already, it gathers the flush list (with a do-nothing object for
the title's after-submission call), clears the flag and gathers the entry's list as usual; anything
else (a flagged call entry, no room, the list gathered already, a queue past the five) goes where
the title's bytes went. The window from the type test to the call of the flush list (184 bytes) and
that function's first 25 bytes (its read of +0x75e7300) are compared first. Tests: the layout's
consistency, the stub's targets, and the stub run against a harness that sets the loop's registers
and stack (gathered, flagged, queue without a list, no room, list gathered already).

Expected: 8-12 fewer title submissions a frame (the queue line's "56.5 in 1.0 presents" falls),
fewer passes ended by the 8-part limit, fewer full waits between parts on the card. Probably 1-3 ms
of the submitting thread and a little card time. Risk: low to medium. The order of lists on the
queue is the title's; what changes is that the flush list's sync now stands inside one of our parts
instead of at a part's edge (it is translated like any title sync), and that the after-submission
calls of the lists gathered before a flagged entry run after a later call than before (the same
record).

Verify: log "submissions: the title's submission thread at title+site patched ...". Then the queue
line: submissions per frame down, "8 parts" ends down, "that thread worked" down; the picture as
before (no flicker in compute-driven effects, which would mean a lost wait).

## 3. Our join limits (layer switches, no code)

`-Fast` sets `VICTORY_JOIN_PARTS=8`; lists stay at 48. Together they end 2.6-3.3 passes a frame.
`VICTORY_JOIN_PARTS=16` and `VICTORY_JOIN_LISTS=96` (through `-More`) are the A/B to run next to 2,
with which the number of parts falls anyway.

## 4-6. Not patched

- **Line found empty** (4.8-6.6 a frame): the title kicks each queue as its passes finish
  (`vic_QueueKick`, +0x50bb280, from 10 places; it hands the run to the submission thread and, when
  asked, a fence signal). When our line has nothing more, the submitting thread is ahead of the
  title, not behind it, so fewer kicks would not save its time.
- **Descriptor tables**: 112,754 slots told a frame, 95,079 of them new entries of draws' tables;
  each draw's tables come from the frame allocator (+0x4d9f400) and are filled anew (+0x4d9efd0,
  +0x4eec8e0, `descriptor_sites.rs`), so every frame is all new to us. Keeping tables across frames
  would be a change of the renderer, not of a few bytes; the layer's memo already finds 88k of 152k
  table entries done.
- **CPU reads of GPU-written data** (1.9-2.2 a frame) and the 90 MB range copied 2.9 times a frame
  (0xd6b610000+0x5a00000, 273 MB of refreshes) were not traced to title code in this pass.

# Fourth pass: the waits, the 90 MB buffer, the reads (2026-11-28, later)

`VICTORY_TITLE_SUBMIT_MERGE` measured in game and on with `-Fast` (b6c7701a): median 27.8 -> 29.0
fps, the submitting thread 32-33 -> 29-30 ms a frame. In those runs (041402 on, 041610 off,
042017) the title makes 33-36 submissions a frame, and what ends a pass is, per frame: the line
found empty 5.2-6.2, a wait for a memory value not met 5.0-6.0, CPU reads of what the parts
before write 1.7-2.1, 48 lists 1.8, a present 0.7-0.9.

## 1. Waits for memory values: logged, and taken care of behind `VICTORY_JOIN_BORROW` (layer, off)

`crates/victory-gpu/src/queue/behind.rs`. When a wait for a memory value ends the taking along
(the waiting queue's part is refused because no list taken writes the label), the line now looks,
before the first present in the line, at the other queues' entries from their first, at most 8
each, for a submission whose lists write the label at their bottom of pipe so that the wait holds
(`crate::host::will_meet`, the same test as for the lists already taken). Always, without the
switch:

- the frame-rate line "waits for memory values that ended a pass, per frame: N; of them written by
  another queue's part already in the line M (k of its entries up to it on average) ...";
- the first 24 such waits with the wait (address, comparison, reference), the waiting queue and
  its kind, and the writing queue, its kind and how far it is ("a wait for a memory value ended a
  pass; another queue's part already in the line writes it" / "...; nothing in the line writes
  it").

With `VICTORY_JOIN_BORROW=1` the other queue's entries up to the writer are taken along first, each
as the taking along allows (its own waits met by what is taken, fences signalled by what is taken,
the part and list limits, no step on the CPU, no CPU read of what is taken), in its queue's order;
then the wait again, and the rest of the waiting queue behind it. If an entry cannot be taken the
wait stays where it was (what was taken of the other queue stays taken, in order) and the line says
what stopped it. With the diagnostics build `VICTORY_AB=<s>,VICTORY_JOIN_BORROW` swaps it live.

Why this keeps the console's semantics: `Wait64BitValueX` holds the waiting queue's commands behind
it until the 64 bits at the label compare as asked; the other queue's
`WriteValueBottomOfPipeX`-style write lands when everything before it on that queue is done. All
the title's queues go to the one host queue in the line's order, so running the writer's part (and
the parts before it on its queue) before what is behind the wait is one of the orders the console
allows: the waiting part's work before the wait comes first, the writer's work before the write
next, then the rest. A frame's present is never passed. Tests: `queue::behind`'s new test (said and
not taken without the switch; taken with it; nothing writes it; the writer behind a present; the
other queue standing at a fence; a group full part way).

Expected, if the log shows the writers are in the line: up to 5-6 fewer passes a frame (of ~17),
each 1.5-2 ms of the submitting thread. If it says "nothing in the line writes it" for most, the
labels are written later (a queue submitted after the present, or the CPU), and the switch saves
nothing.

## 2. The 90 MB range 0xd6b610000+0x5a00000

A title buffer: `+0x5701e00` (a settings listener, from `RegisterSettingsChangedListeners` through
`+0x32bbf50` and at start through `+0x56fde20`) makes it with `vic_CreateBufferWithInitData`
(4-byte elements, flags 0x88, kind 0x27; global `+0x7c177f0`) with the size of `+0xcbd480`:
45 MB at level 0, then 60, 90, 120 MB for levels 1-3, from an enum of the settings at
coll+0xcc (not one of the named members; level 2 here). Beside it a buffer of 36-byte records
(150,000 at level 0, `+0x633dea0` for the others; global `+0x7c177e0`). Both are declared as
written by shaders (state 5) by the pass callback `+0x360a0`, which `vic_ComputeBeginPassAfterTask`
runs from `+0x34f7f0`: a compute pass fills them every frame.

On our side the CPU never writes it (0 MB sent up), the card writes it and 0.7-6 MB a frame are
fetched back into title memory; the cost is the refreshes' looking at it: 4.3-4.7 times a frame,
408-440 MB, 1.1-1.2 ms of the threads a frame in the last runs (copystat "copied from"), plus its
write-watch askings (~0.3 ms). A title patch could make it smaller (level 0, 45 MB, halves the
looking) but would change how much the effect holds: not done. The layer-side cut is to skip the
asking for host copies whose title memory the CPU has not written since they were made (a guard
that never faulted), which this buffer is; not done in this pass.

## 3. CPU reads of what the parts before write (logged)

These are not the title's CPU reading GPU data: a part's own steps done on our CPU (a fill of
upload memory, a texture upload, a buffer copy, a copy at its place) read title memory that the
parts before it write with shaders or bottom-of-pipe writes, so they cannot be prepared before
those have run (`crate::host::joinable`). The frame-rate line now counts them by step ("parts not
prepared with those before them for a step of theirs on the CPU that reads what those write, per
frame, by the step ..."), and the first 24 are said with the range read and the written range it
falls in, which names the title's buffers to look for next.

## 4. Descriptor tables, again

Nothing small: each draw's tables are allocated from the frame allocator (+0x4d9f400) and filled
record by record (+0x4d9efd0, +0x4eec8e0). Reusing a table across frames would need the title to
know that a table's records and the frame allocator's memory under it are unchanged a frame later,
which it never tracks (the allocator is reset each frame). The layer's memo (88k of 152k entries)
is the right place for that.

## A/B

- Waits: `-More @{VICTORY_JOIN_BORROW='1'}` against without; in a diagnostics build
  `-More @{VICTORY_AB='20,VICTORY_JOIN_BORROW'}` swaps it every 20 s. Read first the new lines
  without the switch.

# Fifth pass: why the texture streaming queue stalls (2026-11-28, evening)

Seen: with `VICTORY_TITLE_PUMP_RETIRE=1` on, 33 to 53 of the 64 job lists waiting for minutes, none
free, the first one due yet held at 66 to 87 % of looks; the ring 4 to 9 batches deep, at most
154 MB of 512; the DirectStorage workers idle.

Found by reading the title (static):

- A waiting list is held only by an entry that **lowers** a texture's level, when a 64 KiB page the
  entry tests is marked by a read batch that was not found done (+0x4fd26e0). The marks are counted
  per physical page, set at the batch's submission, taken back when a poll finds it done.
- The ring is polled oldest first (+0x65c0) and only under its lock (+0x78f6940), in three places: a
  scope begun with request slots, a batch's submission, and the retire (+0x121f20). The retire
  returns at once when no texture list is issued, and tries the lock once.
- Three threads use the ring: the render thread (the texture pump), the model streamer, and a third
  (+0x2590e60). A batch's page mapping (`XMemMapPhysicalPagesScatter`, then the GPU's copy of the
  mappings) is done at its submission, inside the scope's end, with the lock held. In a profile of
  play that did not stall the third thread was in there for 12 to 26 % of the time, 3 to 4 ms at
  once in the middle and up to 43, 84 % of it in our mapping; but the render thread found the lock
  taken at 0 to 6 % of its passes: that alone is not shown to be the stall.
- The request slots (+0x78f6968 against what the free batches hold, +0x4f2a4d0) can refuse a list
  too, and nothing said so.

Measured over that day's logs (1,588 windows of 5 s; 98 stalled, held at 60 % and more): mappings,
bytes, requests, the longest request (49.5 against 49.9 ms) and the longest status write (51 against
51 ms) do not tell the stalled windows from the flowing ones. The longest time a batch that is done
goes unseen does (243 ms in the middle, against 36 to 54). So what holds the queue looks to be that
nobody looks, or nobody can, not the decode: splitting the 4 MB BCPack decode is not the remedy (and
its blocks refer to the 256 before them, so it does not split by block ranges).

Issuing a later list past a held one was not built: lists of successive frames name the same
textures, an entry's "from" level is the level the list before it leaves, a raise's pages are taken
from what an earlier lowering gave back, and the two-frame wait of a lowering list counts from its
own frame. Nothing found shows that their order does not matter.

Built (`victory_loader::stream_pump`, `victory_hle::title_pump`), each off without its switch:

- `VICTORY_TITLE_PUMP_POLL=1`: the pump polls the ring before its retire, also with no list issued.
- `VICTORY_TITLE_PUMP_WAIT_US=1500`: the pump tries the lock for up to so long first (at most 5,000)
  when the first list is due and another thread has it.
- `VICTORY_TITLE_POLL_MID=1`: the ring is polled once a frame on the main thread too (the job list
  maker's entry, +0x1b2bc0).
- `VICTORY_TITLE_PUMP_WHY=1` (diagnostics builds; off): why
  the first list waits at each pass: the mark's page and batch, whether that is an issued texture
  list's or another user's, whether its reads run, or it is done behind an older one, or done and
  not looked at; the lock (and whose it was), the slots, the bytes, the due frame.

The log's "title pump" line every 5 s has the counts; the "dstorage: last" line how often the title
looked and the longest time it did not. If the POLL switches work: "busy: ... not looked at" gone,
"found done ... longest" at one or two frames, the first list held at a few percent of looks. If
instead "busy: a texture batch's reads run" is most of it, the chain is the reads' own (one list a
frame), and a second issue in the frame would be next; if "the ring's lock held" is, shortening the
mapping under the lock (a range at a time instead of a page) is.

Not patched: an issue in mid frame. A list's due frame and the freeing two frames later are counted
in the render thread's frames; issued from another thread in mid frame, a level could go up to a
frame before the last picture that reads it is done.
