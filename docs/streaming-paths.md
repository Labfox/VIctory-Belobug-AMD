# Streaming paths: 11:55 and the software page table

Two implementations of the title's texture streaming are built in, and
`VICTORY_SOFT_PAGES` picks one once at start. Both the runtime (`victory-hle`)
and the GPU side (`victory-gpu`) read it through `victory_gpu::soft_pages_level`,
so they always take the same path. The log's first `xmem` line says which one
runs.

| | Soft pages off (default) | Soft pages on (`VICTORY_SOFT_PAGES=1`) |
|---|---|---|
| What it is | the streaming code of the build of 2026-11-27 11:55 (commit `c84dac9f`) | today's code: the software page table and the copier rework it builds on |
| Launcher | `scripts\play.ps1 -Fast -Stream`; portable `victory-play.cmd` | `scripts\play.ps1 -Fast -Stream -SoftPages`; portable `victory-play.cmd softpages` |
| `-Fast` sets | the switches of `c84dac9f`'s `play.ps1` | those, plus `VICTORY_INDIRECT_BATCH_WIDE=1`, `VICTORY_CLAMP_SCAN=1`, `VICTORY_JOIN_SEND=1` |

`-More` still overrides any of these.

## Why there are two

The user's runs of the 11:55 build streamed well: textures loaded fast and
nothing froze. Every build from 16:22 on streamed badly with the soft pages
off, because the page copier and page mapping were reworked after 11:55. The
software page table (`VICTORY_SOFT_PAGES=1`) was built on that rework.
`backup/a-publier-11-55-port-20261128` holds a full port of the 11:55 code
onto today's, which the user played and which streamed well. With the soft
pages off, this build runs that code.

## Soft pages off: the 11:55 path

The code that runs is `c84dac9f`'s, kept as its own modules or branches:

- `crates/victory-hle/src/modules/xmem/legacy.rs`: the title's maps
  (`XMemMapPhysicalPages`) wait for every page-mapping copy asked before
  them and always unmap and map again. The page-mapping copies (`map_alias`,
  `map_aliases`, `map_aliases_later`) look up their sources in the views
  alone. The copier takes copies in the order they were asked, in groups of
  64 pages. Each group's system calls run under the page lock and the change
  of mapping, and each copy is marked done in order. `xmem.rs` hands those
  calls to it when `xmem::streaming_1155()` is true. That mode also skips
  the table's reservation and free notes, the one-cut-at-a-time lock in
  `split`, and the mapping before a kernel write.
- `crates/victory-hle/src/modules/dstorage.rs`: a status entry waits for
  every copy asked before it, as at 11:55 (no `status_needs` or out-of-order
  completion). A compressed request's source and inflated bytes go into
  buffers made for that request (no per-thread kept buffers). The
  queued-with-idle-workers count is not taken.
- `crates/victory-gpu/src/texback/legacy.rs`: textures copied back keep
  their tickets in one list. A copy waits for the mapping change under way.
  The relay lands each copy itself, under the mapping and the tickets' lock.
  It does not use the thread of its own (`VICTORY_TEXBACK_ASIDE`), the
  tiling before the lock (`VICTORY_TEXBACK_TILE_FIRST`) or the no-wait
  (`VICTORY_TEXBACK_NOWAIT`).
- `victory-gpu`'s caches from after 11:55 are off whatever their switches
  say:
  - read-back buffers are made for each read-back (`VICTORY_READ_BACK_POOL`,
    `host.rs`);
  - textures' mapped bytes are asked every time (`VICTORY_MAPPED_CACHE`,
    `texture.rs`);
  - lists' maps of table entries are let go with their list
    (`VICTORY_MEMO_ROOMS`, `draw.rs`).

The GPU side's half of the soft page table (`crate::soft`) does nothing on
this path: no page is ever put in the table.

Kept from today on both paths, because they change nothing the title does
with the default switches:

- the DirectStorage queue options are read: auto-submission off matters only
  with `VICTORY_DSTORAGE_HALF=1`;
- the queue interface has 14 slots instead of 12, so that a call to a newer
  slot logs instead of jumping past the table;
- the 11:55 port's startup-card data counter;
- counters and log lines.

## Soft pages on: today's path

`xmem.rs`, `xmem/soft.rs`, `dstorage.rs`, `texback.rs` and the GPU side's
`soft.rs` run as they did before the two paths existed. That covers the
copier rework (out-of-order picks, folds, waits for a map's own pages only,
the page lock let go for the system calls) and the caches and switches
above, at their own defaults. docs/xbox-api-notes.md, "The soft page table's
invariant", describes the table.

Two DirectStorage scheduling switches are on by default on this path only
(`dstorage.rs`; the log's "dstorage: workers" line says which run):

- `VICTORY_DSTORAGE_ORDER=oldest`: the workers start the oldest submitted
  batch first, and its costliest reads first, instead of sharing the
  workers fairly between the queues (`fair`, the 11:55 path's). The title
  retires its batch ring in order, once or twice a frame (+0x65c0), so a
  batch done before an older one is not seen until that one is.
- `VICTORY_DSTORAGE_WAKE=one`: a submit wakes one idle worker per read it
  adds instead of all of them (`all`). The 32 workers spent 8.4 s of their
  44.7 s of processor time in such wake-ups in the release profile of
  2026-11-28 02:30.

The 5-second "dstorage: last" line also gives `read_ms_mean` (a file read's
mean time) and `longest_request` (the request that ran longest, its reading
part, its codec and size), on both paths.

## Tests

`cargo test -p victory-hle` runs the 11:55 path. With `VICTORY_SOFT_PAGES=1`
it runs today's path. The table's test that goes through the title's maps
and frees (`one_page_at_two_addresses_and_the_title_taking_one_back`) runs
only then. In `victory-gpu`, the test of the lists' kept maps
(`maps_of_lists_gone_are_taken_by_the_next`) likewise runs only with the soft
pages on. The texture-ticket tests cover both ways.
