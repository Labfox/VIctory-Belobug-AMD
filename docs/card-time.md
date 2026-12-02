# Where the card's time goes (capture-2)

Measured on 2026-11-27 by replaying `C:\victory-captures\capture-2` (one frame
of the dorm, recorded with `VICTORY_RECORD_ALWAYS=1`, `-Fast -Stream`,
`VICTORY_PRECISE_BARRIERS=0`) on the RX 9070 XT (RDNA4, 16 GB, driver
32.0.32029.2010), game closed. `victory replay` (docs/replay.md), `diag`
build, program names from `--names`. The title's lists of other queues (1,145
relay copies) are not in the capture.

## How to measure

    victory replay <capture> --names <cache>\pipelines\known-shaders.bin   # once
    victory replay <capture> --awake --loops 9 --timing detailed --top 40
    victory replay <capture> --awake --loops 9 --compare <experiment>

**`--awake` is needed.** Without it the card's clocks fall between the
replay's runs and submissions: the same frame took 49-51 ms (loops from 43 to
56 ms) instead of 33.9 ms, and differences of a few ms were noise. The first
two or three loops are still slow (50, 41, 36 ms); use the median of 9.

**The card's memory budget must not be exceeded.** With its copies to
restore from on the card the replay used 14.4 GB of a 13.3 GB budget; the
system then moved memory to the PC's, and one dispatch of the title,
`CS_ScreenProbes_ActivateRays`, took 22.8 ms instead of 0.8 (frame 74-83 ms).
The copies lie in the PC's memory now (11.7 GB used). The report says when it
is over the budget: such times are not the card's.

## The frame

| | ms |
|---|---:|
| frame on the card, first list's start to last list's end (median of 9, `--awake`) | **33.9** |
| lists of the frame running | 29.3 |
| copies that stand for what the CPU wrote between submissions (the replay's) | 2.6 |
| card idle between the 50 submissions | 2.1 |

The game's own figure for these settings is ~30 ms (34 ms busy median in the
smoothest runs of 2026-11-27 with precise barriers); the replay agrees.

By kind of command (detailed timing, a command's time from the end of the one
before; timestamps add a little):

| kind | ms | commands |
|---|---:|---:|
| dispatches | 7.92 | 1,713 |
| indirect mesh draws | 6.68 | 6,673 |
| indirect dispatches | 3.52 | 1,239 |
| draws | 3.40 | 2,564 |
| indirect draws | 2.02 | 1,064 |
| barriers | 1.58 | 2,507 |
| argument clamps (ours) | 1.26 | 218 |
| copies of textures, card to card | 1.16 | 266 |
| hash and compare passes (ours) | 0.58 | 50 |
| clears, other copies, our lists' barriers and copies | 0.8 | |

By group of programs (sums over all 1,633 pipelines the frame runs):

| group | ms | commands |
|---|---:|---:|
| title compute (all `CS_*`) | 10.84 | 2,947 |
| mesh pipelines | 8.69 | 8,394 |
| vertex pipelines | 3.49 | 1,905 |
| shadows (cascades, paraboloid, tiled) | 2.09 | 2,687 |
| ray-traced lighting that does not trace (screen probes, irradiance cache, ray and shader binning, ray-miss shading) | 2.59 | 969 |
| ours (clamps, compare passes) | 1.83 | 268 |
| post (TAA, temporal, bloom, blur, composite) | 1.80 | 60 |
| final gather, raymarched lights | 1.41 | 68 |
| tiled lighting | 1.09 | 192 |
| culling | 0.86 | 190 |
| `PedTransform` mesh programs | 0.48 | 304 |
| compute skinning | 0.28 | 227 |
| programs that trace rays (13) | 0.12 | 17 |

No single pass dominates. The costliest pipelines:

| ms | commands | pipeline |
|---:|---:|---|
| 1.26 | 218 | victory: argument clamp (ours) |
| 0.73 | 1 | `CS_ScreenProbes_ActivateRays` (compute 39f0e9aeb156a61c, DXIL b89d09bf82c48e70) |
| 0.60 | 38 | `MS_VS_TransformLit` + `PS_TexturedDeferred` (mesh da22b2adfd4f76d3) |
| 0.58 | 50 | victory: card compare (ours) |
| 0.48 | 342 | `MSR_VS_TransformSkinD_DetailMapsOff_NoDeform` + `PS_VehicleLiveryOffDetailMapsOffDeferred_NoDeform` |
| 0.46 | 1 | `CS_Gather_Classified_1` (compute bc6ca78d5425c179) |
| 0.43 | 1 | `CS_FinalGather_0_1_1_0` (compute 2dc364df5d3278b8) |
| 0.41 | 1 | `CS_TAA2_Resolve` (compute df11dcd012cd7382) |
| 0.40 | 1 | `VS_TiledLighting` + `TL_PS_PBR_MATERIAL_TERRAIN_GLINTS` |
| 0.35 | 127 | `VS_draw_screen_space` + `PS_draw_screen_space` |
| 0.35 | 1 | `CS_ScreenProbes_TemporalResolve_ReflectiveCaustics` |
| 0.30 | 1 | `CS_FinalGather_1_1_1_0` |
| 0.25 | 1 | `CS_ScreenProbes_RadianceSpatialFilter` |
| 0.25 | 7 | `CS_GenerateShaderBinOffsets` |

The costliest lists (place in the frame): 203 (2.14 ms: `ActivateRays`,
`GenerateMaterialMasks`), 87 (2.07: vehicles, G-buffer), 215 (1.74: final
gather, probe resolve), 212 (1.35: probe filter, ray miss), 276 (1.31: gather
classified), 163 (1.27: skinned cascade shadows), 235 (1.26: tiled lighting).

## Experiments

Each `--compare --awake --loops 9`: the frame unchanged and changed, turn by
turn. Saving = median frame unchanged minus changed (lists busy in brackets).
The replay's loops differ by about 0.3 ms.

| experiment | saving, ms | what it says |
|---|---:|---|
| `--skip-clamps` (218 batched clamp passes and their scratch barriers left out; draws read arguments kept from a first run; same picture) | **1.96** (2.0) | our argument clamps cost 2 ms: 1.3 ms of passes and the full waits before them |
| `--one-submit` (the 50 submissions as one) | **1.80** (0.1) | idle between submissions: 1.96 ms down to 0.33 |
| `--merge-barriers` (943 barrier calls joined to the one before) | 0.85 (0.6) | barrier calls with no work between them, even with `VICTORY_JOIN_BARRIERS=1` in the capture |
| `--no-barriers` (1,124 unordered-access barriers out; upper bound, another picture) | 0.84 (1.0) | waits for shader writes cost at most 1 ms (with legacy barriers; precise barriers already cut drains in game) |
| `--skip-hash-passes` (50 compare/rehash dispatches out) | 0.64 (0.6) | our compare passes |
| `--skip-shader PedTransform` (304 ped draws out; upper bound) | 1.01 (0.67) | all of the peds' mesh work, so the mesh split's 4x groups cost less than 0.7 ms |
| `--skip-shader "(traces)"` (the 13 programs that trace rays; 17 dispatches) | 0.35 (0.35) | the trace passes cost almost nothing with the structure builder off |
| `--buffers vram` (all buffers on the card) | not measurable | 21 GB on a 13 GB budget: 63.5 ms, the system's moves |
| `--buffers vram --only-buffers seen=Combined` (1.9 GB) | not measurable | 13.5 GB on a 12.9 GB budget: 59 ms (dispatches 30.5 ms) |
| `--batch-clamps` | does not apply | the host batches its clamps already (`VICTORY_INDIRECT_BATCH` default); before this fix the replay batched them again into passes that clamped nothing (picture 19.7 dB, 7 ms "saved") |

What the card reads from the PC's memory could not be isolated: the frame
does not fit in the card's budget with the title's buffers moved there (7.3 GB
of buffers the CPU sees as cached, 1.9 GB write-combined). The budget is the
limit: over it by 0.5-1 GB, single passes become 20-30x slower.

## The ray-trace passes (structure builder off)

With `VICTORY_BVH_BUILDER` unset every ray misses, yet the title dispatches its
trace programs every frame. In capture-2 the 13 programs that run the node
test (`--names` marks them; `CS_ScreenProbes_TraceRays_*`,
`CS_RaytraceVBuffer_*`, `CS_RTDistantShadowTrace*`, `CS_RaytraceShadows_Mixed`,
`CS_*GatherVBuffer_WithFar`, `CS_IrradianceCache_ShadowTrace_WithFar`,
`CS_TraceShadowRays_Checkerboard`, `CS_LaserLightShadowRaytracing`) take
**0.12 ms in 17 dispatches**, and leaving them all out saves 0.35 ms. Their
indirect dispatches are sized by the title's ray budgets and end at the first
node. Skipping them in the renderer is not worth it (where it would go:
`pipeline.rs`'s builder rule and the dispatch in `draw.rs`, writing what a
miss writes).

The passes around them, which do not trace (screen probes, irradiance cache,
ray and shader binning, `CS_ScreenProbe_RayMiss`, `CS_RayMiss`), take 2.6 ms,
and final gather and raymarched lights 1.4 ms more. Their results are the
lighting (with misses: the sky's light, and `VICTORY_AMBIENT`'s estimate built
after `CS_ScreenProbes_TemporalResolve_*`), so they matter for the picture.
With the builder off, what can be dropped without a change: nothing measurable.

## What to change in the renderer, by what it saves

1. **Keep the card's clocks up in game** (`VICTORY_CARD_AWAKE=1`,
   `crates/victory-gpu/src/host/awake.rs`; off by default). In the replay the
   same frame is 49-51 ms without and 33.9 ms with it. The title leaves the card
   idle part of every frame; measure in game whether it lowers busy time there
   as it did here (the replay idles more between its runs than the game does).
2. **Argument clamps: 2.0 ms** (`crates/victory-gpu/src/indirect.rs`,
   `indirect/batch.rs`, `draw.rs` `batches()`). 218 batched passes per frame,
   each behind a full unordered-access wait. Try `VICTORY_INDIRECT_BATCH=2`
   (a dispatch does not end a batch before the title waits) in game; skip the
   wait before a batch when nothing wrote arguments since the last one; leave
   out clamps of records only the title's own culling passes write once those
   passes are known to translate.
3. **Idle between submissions: 1.8 ms** (50 submissions a frame,
   `crates/victory-gpu/src/host/send_stage.rs`, `queue/behind.rs`): fewer,
   larger `ExecuteCommandLists` where the title's submissions follow each other
   without a wait, or item 1 to keep the card busy meanwhile.
4. **Barriers: 0.85 ms joined, 1 ms at most for all unordered-access waits**
   (`crates/victory-gpu/src/host/rec.rs`, `list/groups.rs`). Joining across the
   boundaries `VICTORY_JOIN_BARRIERS` keeps (our own commands between title
   barriers) saves 0.85 ms with legacy barriers; with
   `VICTORY_PRECISE_BARRIERS=1` (as `-Fast` plays) less is left. A capture with
   precise barriers now replays them (enhanced barriers are recorded).
5. **Compare/rehash passes: 0.64 ms** (`crates/victory-gpu/src/host.rs`,
   `CARD_COMPARE`, 50 dispatches): run them only for buffers the frame's
   shaders may have written, or less often.
6. **Mesh split of ped programs: under 0.7 ms** (`draw.rs` `mesh_split`,
   `victory_shader::emit::USER_MESH_SPLIT`): leaving out all ped mesh work
   saves 0.67 ms of busy time; the 4x groups are a part of that. Low priority.
7. **Ray-trace passes with the builder off: 0.1-0.35 ms.** Not worth it.
8. **Card memory**: stay well under the budget. Over it by 1 GB, single passes
   became 28x slower in the replay; the host's VRAM policy
   (`crates/victory-gpu/src/vram.rs`, `VICTORY_VRAM_TARGET_PERCENT`) is what
   keeps the game there.

Our own work in the frame is ~5.5 ms of 33.9 (clamps 2.0, gaps 1.8, extra
barrier calls 0.85, compare passes 0.64, our lists' copies and barriers 0.3);
the rest is the title's (~24 ms of lists), led by its compute (10.8 ms) and
mesh draws (8.7 ms).

## What was changed (second pass, 2026-11-27)

Measured the same way (`--compare --awake --loops 9` or 11, turn by turn),
on a later session where the same unchanged frame took **56-57 ms** on the
card instead of 33.9 (busy 52 ms instead of 29.3: every list slower; nothing
else used the card, the budget was the same, so the times below are
differences in that state). The replay edits that stand for the renderer's
switches are in docs/replay.md.

| switch (renderer) | replay edit | saving, ms | what |
|---|---|---:|---|
| `VICTORY_CLAMP_SCAN=1` | `--clamp-scan` | 0.66, 1.06 (2.39 with tests of another program on the card) | the batched clamp in one group: the table's count and job read at once, the budget's words beside them, which records fit from a prefix sum; plain reads and writes of the budget (the passes of a list are ordered by the waits before each). Before: count, then job, then records, then an atomic read and a compare and swap per group, one trip after the other. Same records, same charges (WARP tests against the passes of 64; `VICTORY_INDIRECT_REST=0` keeps those) |
| `VICTORY_INDIRECT_BATCH_WIDE=1` | `--join-clamps` (30 of 218 passes left out) | 0.79, 0.78 | tables of 1,024 jobs from 8 host copies: 24 passes followed a full table of 256 and 7 a fifth source, with nothing of the title's between them |
| both | `--clamp-scan --join-clamps` | 1.26; 0.90 on top of `--join-parts 1` | |
| `VICTORY_JOIN_SEND=1` | `--join-parts 2` / `8` against `--join-parts 1` | ~0.6 / ~0.8 (idle 0.58 → 0.33 / 0.26) | parts a submission prepared together (`VICTORY_JOIN_PARTS`, 21.8 of 38 a frame in the run of 2026-11-27) in one `ExecuteCommandLists`, a list of ours with a full wait between two (`host/joints.rs`); the debug layer finds nothing new with the capture's lists so joined |
| `VICTORY_JOIN_CLAMP_BARRIERS=1` | `--merge-clamp-barriers` (156 calls) | 0.90 (with those tests on the card), then -0.18 | the wait before a batch held with the title's barriers (`VICTORY_JOIN_BARRIERS`); not shown to save, and with precise barriers the title's waits are enhanced ones it cannot join: off, not in `-Fast` |
| (none) | 32 loads at once in the compare | -0.19 | the compare passes do not wait on their loads' round trips: dropped |

**The replay's own gaps.** Most of the 2.1 ms "between submissions" is the
replay's: its copies of what the CPU wrote go in calls of their own, 44 more
calls a frame. With them in the call of the submission after them
(`--join-parts 1`, as the host's own copies are, in its lists) the card is idle
0.55-0.58 ms between the 50 submissions, and the frame 1.3-2.4 ms shorter. So
what joining submissions saves in game is ~12 µs a call: `VICTORY_JOIN_SEND`
some 0.3-0.6 ms, not the 1.8 ms `--one-submit` suggested.

Not changed:

- **Skipping clamps of arguments nothing wrote since.** Of the 218 passes, 60
  are a list's first, ~100 follow the title's own wait after dispatches (its
  chains of passes that write the next pass's dispatch arguments, then wait),
  15 come where indirect draws follow the title's indirect dispatches with no
  wait of its own between (the host takes it that a draw waits for them), 31
  were the wide tables' and the rest had other ends (copies, draws whose
  shaders store to buffers). Leaving a batch open over
  writers that do not write its sources would need every write known when the
  list is recorded: views shaders pick from the heap (`VICTORY_PICKED_WRITES`)
  and raw address stores are not, and a miss draws from stale (still bounded)
  arguments.
- **Compare passes (0.64 ms)**: they hash the ranges the submission's shaders
  may write; fewer bytes means finer declared ranges (`draw.rs` tables, another
  agent's work at the time).
- **The card's sync list** (copies to copies in the card's memory before a
  submission) is a call of its own; capture-2 has 3 a frame: ~0.04 ms.

## What the translation adds to the title's programs (third pass, 2026-11-27)

Capture-2 again, `--awake --loops 9`, the game closed (runs it overlapped
were thrown away), the translations made by `--retranslate` (with
`--view-limit 2097151 --raw-views 2097152` they are byte for byte the
captured ones). Card memory 11.7 GB of a budget of 11.9 to 12.8 GB (it moves
with what other programs hold; the one run over it is not counted).

### The baseline is ActivateRays

The unchanged frame took **56.7 to 59.1 ms** (busy 52 to 54), the state the
second pass saw. Of that, **`CS_ScreenProbes_ActivateRays` alone is 22.7 to
24.8 ms** (one dispatch of 3,600 groups of 32); everything else is busy
**29.4 to 29.7 ms**, as in the first pass. The program's time follows the
data it is given, not its translation: 0.12 ms when its list runs alone
(`--only 203`, the frame's start as memory), 0.73 ms in the first pass, 36 ms
with `--no-merge`, and the same 23 to 25 ms with every loop cut at 1,024
iterations (`VICTORY_SHADER_LOOP_LIMIT`). It reads 30 buffers, most of them
in the PC's memory, and loops over counts from them. So the replay's
ActivateRays is not the game's (whose whole frame is ~30 ms); the numbers
below leave it out ("busy without ActivateRays").

The costliest pipelines otherwise are those of the first pass (TransformLit
+ TexturedDeferred 0.57 ms, vehicle G-buffer 0.48, Gather_Classified_1 0.45,
FinalGather_0_1_1_0 0.43, TAA2_Resolve 0.41, terrain glints 0.40...).

### Where the translation adds instructions

DXIL of the 1,811 programs of the frame (`dxc -dumpbin`), against the
console code (`victory shader-info --disasm`):

| what | DXIL in the frame's programs | cost |
|---|---:|---|
| **legacy products**: the title's compiler writes every product as `v_mul_legacy_f32` (0 × anything = 0; PS_TexturedDeferred: 976 of them, no `v_mul_f32`), DXIL has none; each became a product, the minimum of the factors' sizes, a comparison and a select | **759,000** (of 1.07 M products, 0.98 M FMads) | 3 more instructions each, the largest by far |
| view index clamps (`umin` to the null slot, samplers to 2,047) | 118,000 | one scalar operation on a uniform index |
| f16 results rounded through f32 (`f32tof16`/`f16tof32`) | 84,000 | |
| first-lane reads (the console's `v_readfirstlane`) | 27,500 | the console's own |
| interpolation by `attributeAtVertex` and FMAs where the console interpolates itself | 5,100 | as the hardware's |

Wave sizes: compute programs keep the console's (WaveSize only where they
read other lanes); nothing else stood out.

### Experiments (A side of `--compare`, median of 3 runs against 3)

**`--compare --shaders-b` puts ~5.3 ms on the second side** with the very same
shaders (`shaders-b` a copy of `shaders`: mesh draws 6.8 → 9.2 ms, draws 3.6 →
4.5, indirect 2.0 → 2.7). So a set is measured on the first side (`--shaders`)
across runs, and the second side ignored. (And `replay-unchanged.png` was
the second side's picture: fixed, the first side's report and picture are now
taken before the second's last loop.) Pictures were compared from runs of
their own (`--loops 3`, no compare): two runs of the unchanged set differ by
71.7 dB (24,552 pixels, two by more than 32 of 255).

| `VICTORY_LEGACY_MUL` | busy without ActivateRays | what |
|---|---:|---|
| unset (exact, as before) | 29.66 ms | |
| `plain` (the host's product; wrong) | dispatches −1.63, draws −0.34, indirect draws −0.31; but +5 ms | upper bound: the ALU-bound passes 25 to 40 % faster (Gather_Classified 0.45 → 0.31, TAA2_Resolve 0.41 → 0.30, FinalGather 0.43 → 0.33, TransformLit + TexturedDeferred 0.57 → 0.44, SpotLightAtmosphericVolumetric 0.28 → 0.17, terrain glints 0.40 → 0.31). 0 × an infinity gives no number: `CS_GatherRaymarchedLocalLightsClassified16` takes 5.4 ms instead of 0.1 and foliage culling lets more through. Not usable |
| `or` (exact: two comparisons, each factor's shared) | +0.1 (noise) | the driver makes the same of both forms: only fewer tests help |
| **`data`** | **28.20 ms (−1.46, −5 %)** | dispatches −0.87, mesh draws −0.29, indirect dispatches −0.23, draws −0.11, indirect draws −0.10; the passes above 10 to 20 % faster. Pictures 70.8 and 73.4 dB from the unchanged runs (within their noise); no pass slower |

`data` (`bitcode/opt.rs`, `Module::nonfinite`, `Module::legacy_product`):
what a program reads (memory, constants, inputs, other lanes) is taken to be
finite, and sums and products of finite values too (no overflow); what it
computes by a quotient, a reciprocal square root, a logarithm or a square
root of what may be 0 or below, or a power may not be (a fixpoint over the
finished module, so registers' joins and loops count). Saturations, clamps
between constants, sums of squares under a square root and normalisations
(a component times the reciprocal length of its vector, 0 only where the
component is) are numbers. A legacy product loses the test of each finite
factor: none left where both are, one where one is. 30 % of the tests go
(759,000 → 531,000); what is left is products with reciprocals (`x / y` as
`x × 1/y`, 0 / 0 = 0 on the console) and reciprocal square roots, where the
legacy product is what the title relies on.

Risk of `data`: 0 times an infinity or no number **read from memory** (a
render target or buffer holding one, an input) gives no number where the
console gives 0; so do products that overflow in sums of finite values.
Capture-2 shows no such case, but one frame proves little: **off by default**,
not in `-Fast`. The default translation is unchanged (byte for byte for the
1,811 programs), so the translator's version stays 6. With
`VICTORY_LEGACY_MUL=data` the 19,112 programs of `known-shaders.bin` all
translate, validate and make a pipeline (`translate --validate --pipelines`);
the ISA tests run the `or` form too, and
`legacy_products_test_the_factors_each_form_asks` checks on the card that 0
times `1 / 0` stays 0 with `data`.

To try it in game (its translations are cached under a key of their own):

    scripts\play.ps1 -Fast -Shaders -More @{VICTORY_LEGACY_MUL='data'}
    scripts\play.ps1 -Fast -WarmAll -More @{VICTORY_LEGACY_MUL='data'}
    scripts\play.ps1 -Fast -More @{VICTORY_LEGACY_MUL='data'} -Exe ...

Black or flashing pixels that the unset switch does not show would be such a
case. Not tried: a range analysis that proves divisors away from 0 (most of
the remaining tests), and f16 arithmetic as DXIL halves instead of rounded
f32 (84,000 conversions, small).

## Capture-3 (fourth pass, 2026-11-28)

`D:\victory-captures\capture-3` (daylight, `-Fast -Stream -SoftPages`,
precise barriers, builder off; 21 submissions, 318 lists, 29 lists not
recorded whole), `diag` build, `--awake --loops 9`, the game closed. The
unchanged frame: 55.3 to 57.5 ms on the card, of it
`CS_ScreenProbes_ActivateRays` 24.6 ms (the replay's, as in the third pass);
busy without it ~28 ms. Ours: argument clamps 0.66 ms (193), compare passes
0.61 ms (46), 2,589 barrier calls 2.19 ms.

| experiment | saving, ms | what |
|---|---:|---|
| `--skip-shader "(traces)"` (13 programs, 17 dispatches) | 0.09 (busy 0.15) | the trace passes with no structure to hit cost next to nothing; the picture changes (49.8 dB) as nothing writes what a miss writes. Not worth a switch: candidate H1 of `title-patch-candidates.md` (7.9 ms and more) was with the builder on |
| `--skip-hash-passes` | 0.65 | as in the first pass |
| `--skip-clamps` | 0.94 | upper bound (draws read arguments kept from a first run) |
| `--merge-barriers` (624 calls joined) | 1.20 | the picture the same (83.1 dB, unchanged 82.8) |
| `--merge-barriers` with `VICTORY_REPLAY_MERGE_QUIET=1` (293 calls) | **1.34** | what `VICTORY_JOIN_BARRIERS_MORE` joins: as much as all 624 |

Of the 624 barrier calls with no work before the next one: 144 take a depth
target from depth writes to shader reads and back with only root constants
set between (a draw's table showing its own depth target; on this card such
a change of a depth target is a decompression), 39 a buffer from unordered
access to shader reads and back, 64 of other resources have a pipeline and
root signature between, 23 root constants; 301 come right after one another
on other resources (the host's own passes call `ResourceBarrier` directly:
uploads, twins, clamps). `VICTORY_JOIN_BARRIERS_MORE=1` (`host/rec.rs`, with
`VICTORY_JOIN_BARRIERS=1`; off by default, not yet measured in game) folds a
held change of a resource with the next (`A -> B -> C` is `A -> C`; there and
back is nothing, or a wait for unordered writes) and keeps barriers held
while a draw sets its root signature, pipeline, heaps and constants
(`Rec::quiet`). To measure it in game, both sides in one run (a `diag`
build, uncapped so that a faster side shows):

    scripts\play.ps1 -Fast -Stream -SoftPages -Log -Exe <exe> -More @{VICTORY_AB='20,VICTORY_JOIN_BARRIERS_MORE'; VICTORY_FRAME_INTERVAL_MS='0'}

## The hang that blocked these measurements

Every replay of capture-2 lost the card while loading, before a line was
printed. The host layer makes its memory with `D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT`
and makes it resident on a queue of its own (`VICTORY_WAIT_RESIDENT`,
`host.rs` `not_resident`); the replay made 712 of the capture's committed
textures with the recorded flags and never resident, so the first copy of the
capture's contents into one (texture 17, 3840x2160) was a page fault, which
hangs this card. The replay now drops the flag (`play.rs` `heap_flags`).
Loading waits for each stage, and a lost card is reported with the stage, the
debug layer's errors and the device-removed data (fault address, resources
there by capture id, where lists stopped).
