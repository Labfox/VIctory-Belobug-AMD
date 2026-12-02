# Ray tracing in this fork: what the title does and what has been built

Status, 2026-11-25, midday: **with `VICTORY_BVH_BUILDER=1` rooms get their
indirect light** (runs light-10, light-11, n19), for some 40 ms more of the
card's time a frame (the dorm: 75 of 90 ms busy against 34 of 64). Off by
default. **`VICTORY_AMBIENT=1`** puts an estimate of that light in its place
for next to nothing (below).

## What the title does

The title's indirect light (probes, bounce, reflections) and the
shadows of its lamps and sun are ray traced. Without them, anything the sun
does not hit directly is black: interiors, the shadowed side of a face, rooms
lit only by lamps.

The title does not use a ray-tracing API:

- Traversal is ordinary compute-shader code: a per-thread stack in shared
  memory, and loads through raw 40-bit addresses of title memory.
- The static world's acceleration structures ship pre-built in the title's
  data, in the console GPU's native node format (64-byte nodes: box nodes with
  four children and 16-bit float bounds, 128-byte box nodes with 32-bit float
  bounds, triangle nodes, instance nodes). They are unpacked on the GPU.
- A set of builder programs (from the title's `XboxBvhBuilder.dll`, 52 compute
  programs) builds and refits the dynamic structures on the GPU every frame.
- Only the per-node test is hardware: the instructions
  `image_bvh64_intersect_ray` and `image_bvh_intersect_ray`. One call tests a
  ray against a box node's four children (returning the hit children, nearest
  first) or against a triangle node (returning the intersection's numerator,
  denominator and barycentric numerators).

So mapping this onto the host's own ray tracing (DXR) is not practical: the
layer would have to know the geometry behind structures the title never
describes to it, and the traversal loops live in 64 of the title's own
programs. This fork runs the title's builder and traversal as translated
shaders and emulates the one instruction.

## What this fork adds

1. **The builder programs translate** (all 52, with host pipelines on the RX
   7900 XTX; the title creates 53 such pipelines). They pass buffer addresses in a spilled parameter table
   rather than in descriptors. Added: the spilled user-data table, root
   unordered-access views (translator and host binding), byte and 16-bit buffer
   accesses, and several control-flow shapes.
2. **Title memory by raw address from shaders.** A directory with one entry per
   64 KiB of title address space leads a shader to the layer's host copy of
   that memory; loads, stores, atomic add/sub and float min/max go through it.
   Before a dispatch the host makes ready the memory its root views and root
   constants name.
3. **The ray test, emulated in DXIL.** Four slab tests and a sorting network
   for box nodes; a watertight ray/triangle test for triangle nodes; both forms
   of the instruction. A plain Rust reference lives in
   `crates/victory-shader/src/bvh.rs`; tests run the emitted DXIL on the GPU
   over 311 ray/node cases and compare with the reference bit for bit.
4. **The trace and shading programs translate** (59 of 64 trace programs, and
   the irradiance-cache shading program). This needed lane masks treated as
   plain numbers on some paths, and exact forms for programs written for
   64-lane waves running on a GPU with 32-lane waves.
5. **A safety rule on the host side.** The builder's stages run only while
   every builder pipeline the title has created has a host pipeline; otherwise
   none run (`VICTORY_BVH_BUILDER=1` asks for it; `VICTORY_BVH_QUARANTINE=1`
   also keeps the builder's stores out of title memory, for a first test). A
   partly working builder wrote garbage bounds into title memory and crashed
   the title.

## The structures (from dumps of the arenas, `VICTORY_MEMORY_DUMP`)

- Header, 64 bytes: dword 0 the version 6 in the low half and marks in the high
  (0x8000 bottom level, 0x4 updateable, 0x2 built offline, 0x100 still packed;
  names per the SDK traversal code, see `xbox-api-notes.md`),
  dword 1 the size in 64-byte nodes, 3 the number of elements, 4-9 the bounds,
  10 the offset of the box nodes, 12 the root's node pointer, 13 the offset of
  the elements, 14 the offset of the parent table (from the header; the static
  ones' index counts the leaves too, so it is negative).
- An instance is 128 bytes at the top level's offset 13: a 3x4 matrix in dwords
  0-11, id and mask, flags, the root pointer (bit 30, "scaled local space", set
  for static ones), the
  bottom level's address in 256-byte units.
- The static world's structures are shipped **packed ("dehydrated")** and
  unpacked in place, once, by DecompressHeader, Box32/Box16Rehydration and
  LeafRehydration when they have been streamed in (3,000 in the opening).
- Dynamic ones are built, their compacted size read back by the title from a
  small buffer, and copied to a place of that size.

## How title memory by address is held (`memory.rs`)

Pages of 64 KiB in arenas on the card, whole title buffers in their own copies,
pages with small title buffers as windows of title memory. The module's
comment has the rules. In short: what the builder stores stays on the card
(only small title buffers it was given to write come back); a packed structure
goes up whole when the builder comes to it; title buffers take its stores only
after it was given them as an unordered access view.

| variable | does |
|---|---|
| `VICTORY_BVH_BUILDER=1` | the builder's stages run |
| `VICTORY_BVH_FENCES=0` | no fences around the builder's buffer atomics (beloooo's 72e748ea has them too) |
| `VICTORY_BVH_SIZES_WAIT=1` | submissions that ask for structures' sizes are waited for (off: no help, slow) |
| `VICTORY_BVH_BOUNDS=0` | the builder's accesses are not bounded |
| `VICTORY_BVH_TRACE=1` | logs what sizes are asked, when they came, and the copies (diagnostics) |
| `VICTORY_BVH_QUARANTINE=1` | nothing it stores comes back to title memory |
| `VICTORY_MEMORY_CARD_MB` | the most of it on the card (4096) |
| `VICTORY_MEMORY_CARD_SHARE` | on the card only while the card's memory is under this share of its budget, in percent (97) |
| `VICTORY_UP_QUEUE_KEEP_MB` | the up queue's buffers (`-Fast`) hold at most so much (256; `0` unbounded): unbounded they grew to 2.3 GB with the builder and put the card over its budget (`docs/ray-tracing-cost.md`) |
| `VICTORY_MEMORY_DUMP=<folder>` | a file `go` there writes the arenas out (diagnostics) |
| `VICTORY_BVH_PROBE` | the title's calls of its builder DLL counted (builds and refits by level, triangles, instances, flags, copies, rehydrations), a line every 5 s; on with the builder, `0` off (`victory-hle` `bvh_probe.rs`) |
| `VICTORY_RT_STAMPS=1` | timestamps around every builder and structure-reading dispatch in an ordinary run: the card's ms a frame of each, with the costliest programs, every 5 s (diagnostics; `host/rtstamps.rs`) |
| `VICTORY_BVH_PAGE_REUSE=0` | the node test looks the second half of a 128-byte box node up in the directory again, as before (default: read through the first half's copy unless the node crosses a 64 KiB page; a translation change) |
| `VICTORY_UPLOAD_LOW=0`, `VICTORY_LENT_HEAP=0` | lists' upload memory above 2^40, no view heap for lists without one, as before |

Every ten seconds the log has a line "title memory by address: ..." with pages,
dispatches, faults and what came.

## Known gaps

- Dynamic structures overlap each other (8 of 65 good in run light-10, 48 of
  275 in light-15). Part of the cause, run light-11's trace (`VICTORY_BVH_TRACE=1`): the title asks for a new
  structure's compacted size, reads it one or two frames later without looking
  whether it is there, takes memory of that size and has the structure copied
  into it. Our submissions land up to two frames late; the title read what the
  slot held before, another structure's size, and the copy wrote over the
  neighbours. Waiting for a submission that asks (`VICTORY_BVH_SIZES_WAIT=1`)
  did not mend it and costs some 20 ms a frame (light-15): the title asks in
  every frame, and what it read was as old as before. Open.
- What a structure that was written over says of its size sent the builder's
  copy of it through gigabytes of other structures; bounded now
  (`VICTORY_BVH_BOUNDS`). Pages touched that are not there: 2,500 a frame
  before, 90 after (the dorm).
- The card's time in the dorm with the builder (timing run light-13, title's
  commands 84 ms): `CopyForBVHUpdate` 13.3 ms in 63 dispatches (before the
  bound), traces 24 ms (`RaytraceVBuffer` 7.9, screen probes 6.4, irradiance
  cache 3.5, primary probes 2.3, shadows 1.6).
- Captures made on 2026-11-25 (builder on or off) hang the card in a replay
  (cause unknown; do not try).
- Five shadow-mask trace programs do not translate (a structure's address out
  of a descriptor picked from the heap by a computed index: the host would have
  to give a table of addresses by slot). The title did not create them in any
  run so far.
- An access to a page that is not there is lost (a read gives zero, a store is
  dropped).
- Not publicly documented, and assumed: the instruction's rounding, the order
  of two boxes entered at the same distance, and the result for a ray exactly
  through an edge.

## Without rays: the stand-in (`crates/victory-gpu/src/ambient.rs`)

Without structures every ray misses. The title's program that resolves the
diffuse light of its screen probes (`CS_ScreenProbes_TemporalResolve_*`, list
184 of a frame) then leaves the sky's light outdoors, nothing indoors, and in
blocks of tiles what the probes' memory held. `VICTORY_AMBIENT=<share>` raises
it to an estimate right after that program: the title keeps, for its own screen
traces, the light visible surfaces send out (`CS_CacheScreenSpaceRadiance`,
1280x720, the frame before); its mean in 64x36 cells is gathered at 160x90
points, each cell weighted by the share of the surroundings it covers, as a
directional value; each pixel takes it between the points by depth, with its
normal and a shade in creases. So level and tint follow the hour, the room and
its lamps.

The estimate is only what the screen shows: out of doors, looking down at the
road, it falls to dark asphalt while the title's probes still hold the sky's
light, and bounding the title's light by four times the estimate made car,
road and trucks nearly black. So the title's own light decides: each frame
the median of what its resolve left on the surfaces seen (the "typical
light": about 0 indoors, where it leaves black; 2.6 by day in capture-3,
against a screen mean of 1.9) is taken, and what the program left counts up
to four times the estimate or the typical light, whichever is more. It is
raised only by the share of the estimate the typical light does not give
(all of it indoors, as before) and where it is far below its typical light
(blocks left black). In capture-3 with the estimate cut to a tenth (the
replay's `--ambient 0.08`, a view that shows only asphalt) the old rule
darkens 10.8 % of the pixels by more than a tenth (37 dB against the
presented frame); the new one none (the same picture as the title's own).

At night the title's light is low and the estimate fills most of it, so a
lit sign or sculpture coming into view lifted the light everywhere, then
the slow mean let it sink back ("pumping"). Now no cell counts for more
than the tenth brightest cell or four times the middle one, whichever is
more; what it has above that lights only points near it. Rises of the slow
mean take four times as long as falls, and while the cells are brighter
than the slow mean they are scaled down to it. In capture-1 (night) a bright
region of 1 % of the screen (the replay's `--ambient 0.8,light=2`) raised
the fill light away from it by 51 % with the rule before (`,before`) and
by 4.5 % now, while next to it the fill light still rises (0.018 to 0.032).
The bright cells already in view count for less too: the fill light there
is 13 % lower than before without the added region.

Where it can be put, and the crease shade, are beloooo's (VIctory-Belobug-AMD
06031237, 4f45ab88, cd9f78ce); `VICTORY_AMBIENT=constant:<level>` is that
fork's constant.

| variable | does |
|---|---|
| `VICTORY_AMBIENT=<share>` | the estimate, 1 all of it (unset: the title's own) |
| `VICTORY_AMBIENT=constant:<level>` | the same light everywhere |
| `VICTORY_AMBIENT_CAMERA` | on: read each view's near plane and vertical field of view from its view constants; `0` or `off`: fixed 0.1 m and 0.45 as before |
| `VICTORY_AMBIENT_SHADE=<strength>,<metres>` | the creases (1,0.3 with real camera; 1,0.6 with `VICTORY_AMBIENT_CAMERA=0`) |
| `VICTORY_AMBIENT_ALPHA=<multiple>` | bounds the alpha light froxels (`CS_SpatialFilterAlpha`, glass, smoke, particles, haze) indoors to a multiple of the light around, leaving outdoors, windows and zeros alone (default/on: 2; `0` or `off`: off) |
| `VICTORY_AMBIENT_AIR=<multiple>` | what the air scatters is bounded by a multiple of the light around (off: the brown veil in the day room stays with it, light-14) |

It is off while the builder runs.

### Reflections

What surfaces reflect is one image of the picture's size (R9G9B9E5; capture-2
#2361, copied to #2314 that lighting reads). The probes' resolve
(`CS_ScreenProbes_TemporalResolve_ReflectiveCaustics`, list 215) writes it for
rough surfaces; for smooth ones the title marches rays on screen and traces
the rest (`CS_RayPrePass_Opaque_SSR`, `CS_RaytraceVBuffer_*`, list 203), shades
hits (`CS_RaytracingResolve`, 236 material variants) and misses
(`CS_RayMiss`, the sky probe), takes the screen's hits (`CS_ResolveScreenSpace`,
list 212), filters (`CS_SpatialFilter_Std`, `CS_SpatialFilter`) and resolves
them over time (`CS_TemporalResolve2_Opaque_FrameStatistics`, list 218, run
indirectly), then blurs and keeps history (`CS_BilateralBlur`,
`CS_UpdateHistory`). Without rays every miss is the sky: indoors a glossy floor
shows a bright, speckled blue-white sky.

`VICTORY_REFLECT_STANDIN=<share>` (off by default; the overlay's Lighting tab:
"Reflection stand-in", "limit", "floor") runs right after that resolve: what
each pixel reflects is bounded by a multiple of the light the estimate has for
the reflected direction (its harmonics at the 160x90 points, taken along the
reflection of the view about the normal from depth), except the share of that
direction where the sky is seen (cells at the far plane, by the points around
for directions into the picture and by eight bands of height of the view for
those back towards the eye: then the title's value stays). In a view with sky
in more than a few hundredths of it (out of doors) the title's reflections
stay altogether: its sky probe is roughly what is seen there, and what lies
behind the eye is unknown. Looking down at the road there is no sky in the
view, so the view also counts as out of doors where the title's typical
diffuse light (above) is from a tenth to a quarter of the screen's slow mean
or more (1.4 by day in capture-3, about 0.4 at night in capture-1, about 0
indoors), and the bound is never below twice the typical light. So outdoors it changes nothing (capture-2, street
at sunset: 74.9 dB against the replay without it, which differs from itself by
~70 dB between runs); without that rule (the replay's `--reflect 1,2,0,0`, what
it does indoors) the metal pole and the shaded truck reflect the warm street
around instead of a pink sky (33 dB, 4.4 % of pixels). It needs the estimate
(`VICTORY_AMBIENT=<share>`).

Indoors, the out-of-doors rules failed in a cutscene (capture-1 of D:, a dim,
warm room with a window; characters' eyes a glowing blue-white strip, right
with the builder on). Eyes are lit by their material's tiled-lighting program
(`TL_PS_NoDir_PBR_MATERIAL_EYE_WETNESS`, then `PS_SSSResolve`), which reads
the reflections image at its pixel: the eye is smooth, its reflection a traced
ray's, and without rays a miss, the sky (3.56, 8.44, 21.6 at the left eye,
against a warm diffuse light of 0.13, 0.11, 0.09). The bound did not act
because the title's typical light (0.094: its screen traces find the lamp-lit
room) was 0.38 of the screen's slow mean, so the view counted as out of doors.
Against the title's sky probe (the cube `CS_RayMiss` samples, at (0, 832) of
the resolve's table; its mean over all directions, no sample above eight times
the median) the two differ by two orders: the street at sunset (capture-2) 0.75
against 1.64, 0.46; the cutscene 0.094 against 50.4, 0.0019. Now both rules
(sky in the view, the title's light) count only by that share, from 0.02 to
0.06 (`VICTORY_REFLECT_SKYLIT`, on; the overlay's "Reflections: sky-lit
test"). The eye's reflection is bounded to (0.22, 0.52, 1.34) and its lit
value goes from (0.30, 0.37, 0.84) to (0.11, 0.10, 0.11); capture-2 is as with
the rule before (66.0 and 65.9 dB against the unchanged replay with this
build's `--ambient recorded`; the indoor bound alone, 37 dB).

The estimate's depth was the stencil's view until 2026-11-28: at (0, 464) of
the resolve's table the title has the stencil plane of the depth buffer
(X32_TYPELESS_G8X24_UINT); read as depth it put every point at the far plane,
so the stand-in had no normals (no directional term), no creases and no
places for its cells. The depth plane's view is at (0, 688) (and (0, 752) in
the reflections' resolve). Outdoors in capture-2 that changes 0.35 % of the
pixels (55 dB, the replay's `--ambient-depth 688`); indoors the creases now
shade corners (`VICTORY_AMBIENT_SHADE`, F8 turns them off).

| variable | does |
|---|---|
| `VICTORY_REFLECT_STANDIN=<share>` | on, the estimate times `<share>` (unset, 0: the title's reflections) |
| `VICTORY_REFLECT_GLASS=<share>` | bounds indoor glass reflections (`CS_TemporalResolve1_Alpha`, default/on: 1, `0` or `off`: off; shares limit, floor and sky-lit test) |
| `VICTORY_REFLECT_WATER=<share>` | bounds covered water reflections (`CS_TemporalResolve*Water*`, default/on: 1, `0` or `off`: off; shares limit, floor and sky-lit test) |
| `VICTORY_REFLECT_RAYMISS=<share>` | bounds missed reflection rays right after `CS_RayMiss` (1280x720, before denoising) using each ray's own packed direction (default/on: 1, `0` or `off`: off) |
| `VICTORY_AMBIENT_LIGHTS=<share>` | gathers nearby off-screen local lights from `CS_ShadowTileBalanceRTCost` into the ambient estimate so behind-camera lamps/signs still contribute (default/on: 1, `0` or `off`: off) |
| `VICTORY_AMBIENT_SECONDARY=<share>` | fills black probe misses and bounds indoor sky spikes in secondary views (`CS_ApplyProbeIrradiance`: pause menu, wardrobe, mirrors; default/on: 1, `0` or `off`: off) |
| `VICTORY_LASER_DEPTH` | on: marches weapon laser sights (`CS_LaserLightShadowRaytracing`) against cached 640x360 scene depth so lasers stop at walls (`0` or `off`: off) |
| `VICTORY_PARTICLE_DEPTH` | on: bounces ray-traced GPU particles (`CS_CollisionRaytraced`) off cached 640x360 scene depth (`0` or `off`: off) |
| `VICTORY_REFLECT_STANDIN_MOST=<multiple>` | the most a pixel reflects, times the estimate for its direction (2) |
| `VICTORY_REFLECT_STANDIN_LEAST=<multiple>` | darker than that times the estimate is raised to it (0: never) |
| `VICTORY_REFLECT_SKYLIT` | on: a view counts as out of doors only where the title's own light is a fair part of its sky probe's; `0` or `off`: by sky in the view or the title's light against the screen's alone, as before |
| `VICTORY_AMBIENT_LOCAL_GATE` | on: reflections and alpha froxels evaluate the outdoors/sky-lit gate per place from depth-aware smoothed local diffuse light (tunnel mouths, open garages, under bridges); `0` or `off`: whole-view median as before |
| `VICTORY_GLASS_SSR` | off by default (`1` or `on`: patches the title's reflection pre-pass mask `0x05 -> 0x07` at `+0x3592854` so glass can use `CS_RayPrePass_Alpha_SSR`; experimental) |

The frame replayer puts it into a capture recorded with `VICTORY_AMBIENT`:
`victory replay <capture> --reflect <share>[,<most>[,<least>[,<outdoors>[,<skylit>]]]]`,
with `--ambient-depth 688` for captures made before the depth fix.

## Where to look

- `crates/victory-shader/src/bvh.rs`: the reference for the node test.
- `crates/victory-shader/src/emit/lower.rs`: the lowering of the two
  instructions and of memory by address (`Lower::memory`).
- `crates/victory-shader/src/resource.rs`: address tracking for descriptors
  and raw addresses.
- `crates/victory-gpu/src/pipeline.rs`, `draw.rs`: the builder rule and the
  host side of root views and title memory.
