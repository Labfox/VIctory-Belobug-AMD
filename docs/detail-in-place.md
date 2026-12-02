# Low detail always there, detail added in place

What a slot shows while its texture streams in finer: what the title does,
what the layer does about it now, and what the rest would take.

## What the title does

Read from the image (game_scarlett_master.exe 1.0.2.1, image offsets; static
reading only, nothing was run):

- **The view of a level** (+0x4ecc510). When a texture's levels change, the
  title makes its view again in the same descriptor slot: first level and
  level count as they are now, `ResourceMinLODClamp` 0, the memory's address
  from the texture's header (+0x4ecc8f0). So detail is shown by
  `MostDetailedMip`, never by a clamp. A texture with nothing in memory is
  viewed from its last level. A cube is described anew: its width, height and
  level count are cut to the levels there, so a cube's description changes
  with its detail (`Kin::Sized`, a host copy of its own).
- **Two ways of growing** (+0x43c4850, +0x43c4bf0). A texture above a size
  that its class sets grows in place: pages are mapped behind the levels it
  has, the new level is read into them, and the address stays. A smaller one
  moves: a new place is taken, its levels are read there again, the header's
  address is changed once the batch is done, and the old place is freed two
  frames later. `VICTORY_KEEP_MOVED` is the layer's side of the second.
- **When the view changes.** Only once the batch that brings the level has
  been found done (+0x121f20, then +0x43c4bf0). The pages are mapped before
  the read is queued. So a view whose levels are not all mapped is a moment
  the title never shows.
- **Letting a level go** (+0x121c70). The view is made again first, without
  the level, and the level's pages are taken out after (a page operation of
  kind 5 in the batch ring, +0x28cb9b0, applied by +0xf2c470, which clears
  the mapping and gives the physical pages to the free list). A texture that
  shares a 64 KiB page with others gives back its part of the page with no
  change of mapping (+0x3716a0): the page is cleared when its last part is
  free.

The layer sees all of this without a hook: the page operations through the
table of streamed pages (`soft.rs`), the views through the slots, the batches
through DirectStorage. Only the freeing of a small texture's part of a page
has no sign but its view.

How sure: the view's fields, the order of the view and the page operation,
and the two ways of growing are plain in the decompiled routines. That the
texture's class decides which way (the three bits read at +0x18 of the
class's flags) is inferred from the branches, not seen at run time.

## What the layer does now

| What | Switch | State |
|---|---|---|
| A copy with more levels takes the old one's place once it is filled; the slot shows the old one until then | `VICTORY_HELD_LEVELS` | on |
| The levels both have are copied on the card | `VICTORY_KEEP_LEVELS` | on |
| A texture that moved keeps its copy while the new place holds its bytes | `VICTORY_KEEP_MOVED` | on |
| A slot written with a view of a texture the card has whole shows it at the write | `VICTORY_SHOW_KNOWN` | on |
| A view is not shown before all its levels' memory is mapped (500 ms at most) | `VICTORY_WHOLE_LEVELS_MS` | on |
| A submission waits up to 1 ms a frame for uploads on their way | `VICTORY_TEXTURES_LAND_US` | on |
| A slot with nothing to show shows gray, not black | `VICTORY_WAIT_STANDIN` | on |
| A copy the title dropped levels of is made again without them (two looks a second apart agree; the slots keep the old one until the new is filled) | `VICTORY_VRAM_TITLE_FREES` | on |
| Levels given tile by tile | `VICTORY_LEVELS_ON_DEMAND=1` | off |

What is left of the empty moment after these: a texture the card has no copy
of (never shown, or let go), between the write of its view and the end of its
upload. `VICTORY_SHOW_KNOWN` covers the slots whose texture is there.

## Why not `VICTORY_LEVELS_ON_DEMAND` as it is

`tiles.rs` makes a texture that does not hold all its levels a reserved one
and gives each level its tiles at the upload that fills it. It answers the
second half of the goal (no new copy, no descriptor of another texture) and
not the first (the slot's descriptor is still written again when the first
level changes, which is what the title does as well). What keeps it off:

- It turns `VICTORY_HELD_LEVELS` off for every texture (`resource::held_only`),
  not only for those it makes. Small textures then have all their levels.
- Every upload copies every level from the staging buffer again: no
  `VICTORY_KEEP_LEVELS`, no upload ahead (`texture::ahead` refuses them),
  hence no show after upload on the copy queue.
- A tile is 64 KiB: a texture under 256x256 of BC7 is its packed tail, one
  tile, as a 64 KiB placement is. Nothing is won there, and most copies are
  such (263,769 copies of 17,972 MB in the four minutes of
  play-20261128-164643: 70 KB in the mean).
- `UpdateTileMappings` goes on the drawing queue, in order with the lists:
  two calls a texture and level. At the 8 replaced copies a frame of that
  run this is nothing; at the 67 uploads a frame, unmeasured.
- Tiles are not taken back while the copy lives.

## Detail in place: what it would take

For textures of 256x256 and more only (the title grows those in place too):

1. `resource::hosted_with`: choose tiled or not per texture, `held_only` for
   the rest. `base` and `tiled` then exclude each other per copy, not per
   run; the users of `held_only` (12 places) ask the copy.
2. `tiles.rs`: tiles given and taken back by level. Taken back only when the
   submission that last read the level has finished, and the slots were made
   again without it before (`texture_views_remade` gives both moments). A
   level's tiles are given back when `vram::shrink_order` chooses the copy:
   that replaces the copy made again without it.
3. `texture.rs`: an upload of the new levels alone into the same texture
   (`Staging` already reads from `first`; it must not bring the levels
   before it again), on the copy queue. `UpdateTileMappings` on the copy
   queue before it, the fence of both waited for on the CPU, then the slots:
   the order `texture::ahead` has.
4. `descriptor::host::make`: the view from the first level that is filled
   (`first_shown`, exists), made again by the flip that the upload's end
   calls (`texture_slots_flip`, exists).

Never shown before filled: the same gate as now (the flip after the fence).
The risk is the one behind `VICTORY_SHOW_NEW_LATER`: mappings the card does
not have yet when a list reads them. A fence waited for on the CPU before any
descriptor names the level rules it out for lists sent later; lists already
sent do not see the new descriptor's level, as it is written after.

Worth it if the replaced copies cost something: 54,324 in four minutes (8 a
frame), 368,377 of their levels copied on the card and 93,944 uploaded. What
those copies cost the card was not measured. Not the first thing to do.

## Ready ahead of the view

The larger gain, and no change of the texture: the title reads a level in, is
told the batch is done, and writes the view a frame or more later. The layer
sees the pages mapped (`soft::title_memory_soft`) and the read land
(`watch::title_memory_written`, from DirectStorage). When the bytes of the
next larger level of a texture some slot views are all mapped and written
(`Spans::slots_holding` finds the slot, `placed_bytes_from(first - 1)` the
bytes), its copy with that level can be made and filled then, beside the one
shown (`want_level` and `texture::ahead`, as at the view's write), and the
view's write finds it (`VICTORY_SHOW_KNOWN`). It takes a queue of such
candidates taken by the texture pass at the end of what is due, a bound on
bytes made ahead, and the copy let go if no view asks for it in a second. It
needs numbers first: how long the bytes lie there before the view is
written.

Diagnostics builds count that (`VICTORY_LATE_COUNTS=1`, `late.rs`): for each view
that shows levels none before it did, for how many frames their bytes had been
landed and mapped, and why the card had no copy of what a slot was written with.
