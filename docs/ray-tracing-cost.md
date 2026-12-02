# What the title's ray tracing costs, and where

Measured on 2026-11-27 from the logs of four runs of `scripts\play.ps1 -Fast`
on the RX 9070 XT (16 GB, budget 12.5 GB) and the 9950X3D: two with the
structure builder (`-RayTracing`, `VICTORY_BVH_BUILDER=1`:
`play-20261127-182840-fast.log`, `play-20261127-183100-fast.log`) and two
without (`play-20261127-182610-fast.log`, `play-20261127-175338-fast.log`),
and a CPU profile of the 183100 run (54 s). Medians of the log's lines over
the stretch named. How ray tracing is run at all: `docs/fork-ray-tracing.md`.

## In short

The card is what the frame waits for, with and without rays. With the builder
the card's busy time goes from **24-30 ms to about 46 ms** a frame while the
card's memory stays within its budget, and to **about 107 ms** once it is over
it. The runs went over the budget within half a minute of play, mostly because
of a buffer pool of ours that the builder's uploads made grow to 2.3 GB; that
is mended (below, `VICTORY_UP_QUEUE_KEEP_MB`). What remains is some 20 ms of
the card (the builder's ~400 dispatches and the traces) and some 10 ms of the
submitting thread.

## The frame

| | without rays | rays, card within budget | rays, card over budget |
|---|---:|---:|---:|
| stretch | 182610 from 00:26:55, 175338 from 23:54:40 | 183100 00:31:44-52 | 183100 from 00:32:00, 182840 from 00:29:49 |
| frame rate (median) | 27.8-28.9 fps | 19.2 fps | 8.4-8.5 fps |
| frame | 34.6-36.0 ms | 52 ms | 118-119 ms |
| card busy (frame x busy share of the card's clock line) | 24-30 ms (69-82%) | 46 ms (88%) | 106-109 ms (89-92%) |
| card idle behind the submitting thread | 6.5-11 ms | 6 ms | 10-12 ms |
| submitting thread waiting for the card ("title memory read") | 0.5-1.4 ms | 6 ms | 49-63 ms |
| card memory in use, share of budget | 89-91% | 98-101% | 102-108% |
| preparing, submitting thread | 20-25 ms | 32 ms | 44-48 ms |
| of it asking the write watch | 4.5-5.2 ms | 9.7 ms | 13-14.5 ms |
| of it the lists' steps | 12-15 ms | 15 ms | 21-22 ms |
| uploads (frame line "copies") | 40-44 MB, 7-10 ms | 68 MB, 9 ms | 97-102 MB, 15-17 ms |
| copied back to title memory | 4 MB | 12 MB | 15-19 MB |
| copies by our threads (sum over threads) | 18-22 ms, 36-40 MB | 29 ms, 60 MB | 57-60 ms, 91-95 MB |
| title memory by address (`memory.rs`, per frame) | - | 2.6 ms | 7-9 ms |

182840's stretch at 99-100% of the budget (00:29:30-46) is in between: 81 ms
a frame, 71 ms of the card.

### When the frame got slow

In both runs with rays the frame rate fell from 12-20 fps to 8 at the very
line where the card's memory went past its budget (the video memory line,
every 5 s):

| 183100 | memory in use | our upload buffers (`upq.rs:159`) | frame |
|---|---:|---:|---:|
| 00:31:46 | 100% | 1,556 MB in 12 | 51 ms |
| 00:31:52 | 101% | 1,556 MB in 12 | 96 ms |
| 00:32:03 | 104% | 1,928 MB in 13 | 119 ms |
| 00:32:26 | 108% | 2,288 MB in 15 | 120 ms |

(182840: 99% and 80 ms at 00:29:37, 102% and 119 ms at 00:29:48, 103% and
139 ms at 00:30:01.) Over the budget the system moves memory to the PC's and
single passes take 20-30 times longer (`docs/card-time.md`, the replay showed
the same). The card's busy share hardly changes, its work takes longer.

What the card held more with rays than without (end of 183100 against end of
182610, the video memory ledger): our upload buffers **2,288 MB against
536**, the ray-tracing arenas 849 MB against 80, copies of title buffers on
the card 1,490 MB against 766; 13,627 MB in use against 11,224.

The upload buffers are the up queue's (`crates/victory-gpu/src/host/upq.rs`,
`VICTORY_UP_QUEUE=1`, in `-Fast`): one per submission in flight, each kept at
the biggest size it ever needed, in powers of two. The up queue carried
5.5-6.9 MB a frame (1 MB a submission) with rays, 2 MB without; packed
structures that go up whole (54-93 MB of them every ten seconds) make single
submissions of tens of MB, and every slot ended up holding 128 or 256 MB.
Making them was also waited for 31-46 times since the start, 91-135 ms in
all, the longest 47 ms ("new card memory waited for until it is mapped",
`upq.rs:159`).

## The card, by program

No run with rays has per-program times yet (the logs have none; the captures
of 2026-11-25 with rays hang the card in a replay, `docs/fork-ray-tracing.md`).
What is known:

- **Without rays** (capture-2, `docs/card-time.md`): the 13 trace programs take
  0.12 ms in 17 dispatches; the lighting around them that does not trace
  2.6 ms.
- **With rays** (timing run light-13, 2026-11-25, an older build, before the
  builder's accesses were bounded): `CopyForBVHUpdate` 13.3 ms in 63
  dispatches, traces 24 ms (`RaytraceVBuffer` 7.9, screen probes 6.4,
  irradiance cache 3.5, primary probes 2.3, shadows 1.6).
- **What runs** (183100, the memory line): 350-400 builder dispatches and
  40-74 dispatches that read title memory by address (the traces) a frame;
  1,700-1,850 pages of 64 KiB looked at, 3-5 MB of title memory changed and
  sent up for them; 260-530 pages a frame that shaders touched without a copy
  (the fault notes are capped at 2,048 in all, reached in this run: those
  accesses read zeros from then on).

So the 20-odd ms of the card that rays cost within the budget are the builder's
dispatches (small ones, one after the other through the title's barriers) and
the software traversal (every node a directory lookup and a view picked from
the heap per lane, the node test emulated in DXIL). Which of the two weighs
more needs the timing run below.

## The CPU

Not what the frame waits for (the submitting thread was busy 25-40% of the
time in the profile, the card 88-99%), but it grows:

- **The write watch** (submitting thread): 9.7-14.5 ms against 4.5-5.2. Most
  of the growth is a run of 64 MiB title buffers (`0x107ce30000` to
  `0x10cfa30000`; the builder is given one such, `0x100b620000`, to write),
  each asked about on its own 5-6 times a frame with 3-20 pages found written:
  5.3-6.4 ms against 0.55 without rays, where the one of them asked about had
  none ("ranges a submission's asking asks about alone"). In the
  profile `GetWriteWatch` is 29% of the submitting thread.
- **Title memory by address** (`memory::ready`, on the list threads, under one
  lock): 20.9 s of the list threads' wall time in the 54 s profile, 11.2 s of
  it waiting for the lock (`Mutex::lock_contended`), 3.2 s in `bring` (packed
  structures sent up), 1.9 s in `possible`. Lists with builder dispatches wait
  for each other there.
- **Copies by our threads**: 29-60 ms a frame summed over threads against
  18-22, most of it windows of title memory outside buffers (33-37 ms).

## What was changed

| switch | default | does |
|---|---|---|
| `VICTORY_UP_QUEUE_KEEP_MB` | 256 | the up queue's buffers hold at most this much in all, idle or in use; a slot takes the smallest idle buffer that holds what it sends, idle buffers are let go (the biggest first) to stay within the bound, sizes past 32 MiB grow in 8 MiB steps instead of to the next power of two; a submission that would need more than the bound goes as before (copied on the drawing queue from the PC's memory). `0`: unbounded, as before |
| `VICTORY_MEMORY_CARD_SHARE` | 97 | up to what share of the card's budget, in percent, copies of title memory by address (the arenas) are made on the card; past it in the PC's memory. 97 as before; 90 keeps the room the video memory policy aims for |

Counters: the up queue's line (every second, "copies in the card's memory
brought up on a copy queue") now says how many submissions went as before to
stay within the bound, our buffers' MB and the idle ones let go; the memory
line (every 10 s, "title memory by address") ends with the copies by address on
the card and in the PC's memory.

Expected: at the point where 183100 ended, 13.6 GB in use less some 2 GB
(2,288 MB of buffers down to at most 256) is 11.6 GB, 92-93% of the budget:
the frame should stay in the 50-80 ms band of the runs' first stretch instead
of falling to 100-140 ms, and without rays the up queue gives back some
280 MB. Not measured in game yet. The arenas may grow into the room given
back (they are made on the card up to 97% of the budget and never given back);
if the memory line shows the card near 97% again, try
`VICTORY_MEMORY_CARD_SHARE=90`.

Tests: `cargo test -p victory-gpu --lib upq` (sizes, picking the smallest
buffer that holds a submission, letting idle buffers go biggest first, sixteen
slots with 130 MB spikes staying within 256 MB).

## What to run

1. The same run as before, with the change (diag build,
   `cargo build --profile diag -p victory --features diagnostics`):

        scripts\play.ps1 -Exe <your copy> -Fast -RayTracing -Log

   Play two minutes or more in the same places. In the log: the frame line
   (fps), "video memory policy ... in use ... MB (..% of the budget)" (it
   should stay at or under 95%), the up queue's line ("our buffers N MB, at
   most 256 MB"), and the memory line's last words. To compare with the old
   behaviour in the same session layout:
   `-More @{VICTORY_UP_QUEUE_KEEP_MB='0'}`.

2. If the card is still near or over its budget after a few minutes:
   `-More @{VICTORY_MEMORY_CARD_SHARE='90'}`, and compare the frame rate.

3. Per-program card time with rays (the timing run that gave light-13's
   numbers; slow, each list runs and is timed on its own; about a minute in
   the dorm, then the same without `-RayTracing`):

        scripts\play.ps1 -Exe <your copy> -Fast -RayTracing -Log -More @{VICTORY_GPU_TIMING='1'; VICTORY_D3D12_DRED='1'}

   The log then has "the card's time by command (timing run)" lines every
   few seconds: the forty costliest pipelines with their ms a frame. Those
   two logs are what the next step needs.

## Next steps, by what they may save

1. **Per-program times with rays** (run 3): which of the builder and the
   traces holds the remaining ~20 ms.
2. **The builder's dispatches** if they weigh most: the title rebuilds or
   refits each frame what it does on the console; ours adds nothing between
   them but the title's barriers (with `VICTORY_PRECISE_BARRIERS=1`). Merging
   the title's barriers between builder dispatches that touch other
   structures is the lever, but needs to know which structures each touches
   (the memory trace, `VICTORY_BVH_TRACE=1`, has it).
3. **The traversal** if the traces weigh most: every access by address picks
   its copy's view from the heap per lane (a loop over the distinct copies on
   AMD) after a directory lookup. One copy for all arenas (one reserved buffer
   with the arenas as its tiles) would make that view the same for every lane
   reading structures; a change in `memory.rs` and `shadow::by_address`, none
   in the translation. The builder's accesses are globally coherent (they go
   past the caches); the trace programs' are not.
4. **CPU**: ask the write watch once per submission for those 64 MiB
   buffers (5-6 ms a frame); take what `memory::ready` looks up out of its
   lock (11 s of 54 waiting for it on the list threads).
5. **The fault cap** (2,048 pages in all): reached within a minute; rays that
   reach pages taken after that read zeros. A picture matter, not a cost one;
   raising it costs card memory.

### Host ray tracing (DXR)?

Not now. What it would take: the static world's structures come pre-built and
packed in the title's data, with no geometry descriptions; their triangles
would have to be read out of the console's triangle nodes after the builder
unpacks them (3,000 structures in the opening) to build host structures; the
dynamic ones from the inputs the title gives the builder (its own programs,
not an API we see); and in each of the 59 trace programs the traversal loop
would have to be found and replaced by an inline ray query, with what the
title reads from leaf nodes after a hit made up from the host's hit. Weeks of
work and a second copy of every structure in the card's memory, which is the
resource that ran out here. What it could save is at most the traversal part
of the ~20 ms (the builder's programs would still run for the title's own
reads, or the host's builds would replace them), and RDNA4's ray accelerator
already does the node test the title's code emulates. Measure the split first
(run 3); if the traces are most of it, the single-copy change of point 3 is
the cheaper try.

## Second look (2026-11-28): the runs 033118 (rays) and 032748 (none)

`play-20261128-033118-fast-softpages.log` (`-Fast -Stream -SoftPages
-RayTracing`, diag, 30 fps cap), its CPU profile (44 s), and
`play-20261128-032748-fast-softpages.log` / `032500` without rays, same
session. Means over 09:32:05-09:33:00 and 09:28:30-09:30:25.

| | without rays | rays |
|---|---:|---:|
| frame | 33.3 ms (the 30 fps cap) | 62-74 ms (13.6-16.1 fps) |
| card busy (share of the card's clock line) | 85% = **~28 ms** | 87% = **~57 ms** |
| card idle behind the submitting thread | 4.8 ms | 8.3 ms |
| submitting thread waiting for the card ("title memory read") | 0-0.7 ms | 40-57 ms |
| asking the write watch (submitting thread) | 4.7 ms | 10.3 ms |
| the lists' steps / their refreshes | 12.8 / 7.7 ms | 14.9 / 9.3 ms |
| taking pages in refresh flushes (threads' sum) | 11.8 ms | 25.6 ms |
| uploads (frame line "copies") | 9-10 ms, 45 MB | 10-12 ms, 77-84 MB |
| lists submitted before translated (lateness summed) | 36 ms | 576 ms |
| card memory | | 95-96% of an 11.4 GB budget; arenas 1,105 MB, growing ~64 MB per 10 s; 2,100-3,500 textures let go per 5 s; at the end 64 MB of arenas in the PC's memory |
| per frame, memory line | | 172-325 builder dispatches, 48-113 that read by address, 1,150-1,800 pages looked at, 1.0-1.8 MB changed, 3.3-4.2 ms; the fault cap (2,048) reached |

So rays add **~29 ms of the card a frame**, and 3.5 ms more of it idle.
The card is what the frame waits for: the submitting thread waits 40-57 ms
for it and works ~30% of the time (13 s of 44 in the profile). The CPU's
extra work (write watch +5.6 ms, refreshes +1.6 ms, page taking +14 ms over
threads, `memory::ready` ~5 s of the list threads' 76 s, its lock no longer
the 11 s of the 183100 profile) can shorten the frame only by what the card
stands idle behind it (8 ms at most). The card's memory is at the edge: at
97% the arenas go to the PC's memory, and over the budget passes get 20-30
times slower (above); `VICTORY_MEMORY_CARD_SHARE=90` is worth a run.

**Which of the builder and the traces holds the 29 ms is still not
measured** on the current build (the timing run light-13, before the
builder's bounds: `CopyForBVHUpdate` 13.3 ms in 63 dispatches, traces
24 ms). No capture with rays exists, and replaying one is a risk (the
2026-11-25 ones hung the card). Hence two counters that need only an
ordinary run:

- `VICTORY_RT_STAMPS=1` (diagnostics): two timestamps around each dispatch
  of a builder stage or of a program that reads title memory by address,
  read when its list is reset. Every 5 s: "ray tracing on the card per
  frame: the structure builder N ms in M dispatches, programs reading
  structures by address N ms in M; costliest: ..." (program names from
  their containers). A dispatch counts from the end of the work before it
  to its own end. Cost: two bottom-of-pipe timestamps per such dispatch
  (some 400 a frame); nothing with it off.
- `VICTORY_BVH_PROBE` (on with the builder): the title's three imports of
  `XboxBvhBuilder.dll` (`BuildRaytracingAccelerationStructureBatched2X`,
  `CopyRaytracingAccelerationStructure`, `Rehydrate...Batched2X`) go
  through wrappers that count what each call asks and call the DLL as
  before. Every 5 s: "structure builder calls per frame: ... bottom levels
  N built and N refitted, top levels ..., triangles (of them refitted), the
  largest level, instances, build flags, sizes asked, copies by mode,
  rehydrations"; each new vertex and index format once. That is how often
  the title rebuilds and refits.

### What the console's own traversal says (GDK 261000, reference only)

The title's trace programs carry the SDK's standalone traversal
(`XDXRStandaloneTraverse*.hlsli`): a short stack of 16 entries per lane in
group-shared memory plus a few in registers, one node test per loop
iteration, the test asked for every node kind with box sorting always on,
the leaf's metadata read with a second load, an optional iteration limit,
`ACCEPT_FIRST_HIT_AND_END_SEARCH` honoured by the loop. So:

- ray flags, masks and early outs are the title's code and run as written;
  nothing the node test ignores would end rays sooner;
- our emulation does the console's work plus, per node, a look in the
  directory, a view picked from the heap per lane (on AMD a loop over the
  distinct copies the wave's lanes touch) and plain loads instead of the
  texture unit's fetch. For a 128-byte box node the directory and the view
  were taken twice; now once unless the node crosses a 64 KiB page
  (`VICTORY_BVH_PAGE_REUSE`, on; the same bytes; tested on the card with a
  node across two pages);
- AMD's AGS 6.3.1 has no intrinsic for the hardware node test (its only
  ray item is DXR's hit token): the RX 9070 XT's ray accelerators cannot
  take the instruction outside DXR.

### The title's quality presets for its GI (Ghidra)

`globalIlluminationQuality` (live 1 on Series X, per the settings probe)
indexes a table of four 256-byte presets at title+0x6b4d760 (getter
title+0x5451e10, live level at title+0x6b4def4). Preset 0 halves two counts
of preset 1 (+0x4: 2 against 4, +0x40: 12 against 24), switches off five
feature bytes (+0xbc..+0xc0; title+0x3598fe0 runs its pass only where their
bits match the frame), and lowers +0xf8 from 5 to 3 (buffer sizes in the GI
listener, title+0xcd3b40). It is the title's own cheaper GI, a picture
change, so not a default; A/B with
`-More @{VICTORY_TITLE_QUALITY='globalIlluminationQuality=0'}`.
`reflectionQuality` is already 0. Nothing found changes the rays per pixel
or the rebuild rate without changing the picture.

### Host ray tracing (DXR), revised

The section above was wrong on one point: the dynamic structures' inputs
are an API we see. The title calls its builder DLL with the standard D3D12
build descriptions (geometries with vertex and index buffers by address,
formats, transforms; instance descriptions by address; build flags), which
the probe now reads. Host bottom levels for the dynamic structures could be
built from them at the same place in the list (vertex data from our copies
of title memory), and a top level from the instance descriptions with each
console bottom-level address rewritten to the host one (a small pass). What
stays hard:

- the static world (3,000 packed structures in the opening; `Rehydrate`
  gets the packed blob only): triangles would have to be read out of the
  console's leaf nodes after rehydration to build host ones, and every
  structure would be held twice on a card already at 95%;
- the traversal: in each trace program the SDK's loop would have to be
  found and replaced by an inline ray query, and what the title reads after
  a hit (the committed leaf node, from which it loads the geometry index
  and primitive; the instance node) made up from the host's hit (a
  per-structure table from geometry and primitive to leaf node).

Scope: four to eight weeks for the dynamic structures and one program
family's traces, more for the static world; it gains at most the
traversal's share of the 29 ms, not measured yet. First step: the
`VICTORY_RT_STAMPS` run (is it the traces?) and the probe's line (how many
dynamic levels and triangles a frame: is a host build per frame
affordable?). If the traces dominate, a prototype for one program
(`CS_RaytraceVBuffer_*`) tracing the dynamic structures through a host top
level beside the title's own, compared hit by hit in a debug pass.

### What to run

    scripts\play.ps1 -Fast -Stream -Shaders -Exe <your copy>
    scripts\play.ps1 -Fast -Stream -SoftPages -RayTracing -Log -Exe <your copy> -More @{ VICTORY_RT_STAMPS='1' }

(the first once: the node test's translation changed). In the log: "ray
tracing on the card per frame" and "structure builder calls per frame"
beside the frame line. Then, as A/B in the same place,
`VICTORY_MEMORY_CARD_SHARE='90'` and
`VICTORY_TITLE_QUALITY='globalIlluminationQuality=0'`.
