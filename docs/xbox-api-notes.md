# Xbox API notes: an audit against the GDK

This audit compares our emulation with the Microsoft GDK the user installed
(261000: `xbox\include\gen9\d3d12_xs.h`, `xg_xs.h`, `dstorage_xs.h`,
`mf_x\xdspaudio.h`, `shapexmacontext.h`, `acphal.h`, and the docs shipped in
`documentation\GDKDocumentationMarkdown.zip`). The SDK was used only as a
reference. Everything here is in our own words. No SDK header, struct or doc
text is copied into the repo, and no SDK binary is linked or shipped.

One local experiment fixed the DSP's impulse response format: the SDK's
`TransformImpulseResponseTool.exe` was run on WAV files of known impulses
made for the purpose, and its output was read back.

Findings are ranked by likely impact on what the user sees or hears. Each
one says whether it is **fixed** (commit and switch) or **open**.

## Ranked findings

### 1. Fixed: convolution streams were silent (reverb, TV and phone speakers)

- **Where:** `crates/victory-hle/src/modules/dsp.rs` and `dsp/convolve.rs`.
- **What the logs showed:** every activation logged "impulse response layout
  not recognised; this convolution stays silent ... finite=false" (72 times
  in the last logs). That silenced everything routed through a submix's
  convolution effect.
- **Cause, part 1: wrong partition size.** We expected partitions of `P + 1`
  bins. The header defines a response block as `P` complex values (half the
  float count, divided by the block frame count).
- **Cause, part 2: the NaN.** The title's responses end in a reduction table
  block whose first word is `0xFFFFACE1`. As a float that is a NaN, so the
  whole response read as "not finite".
- **Fix:** responses are read as the DSP's blocks; see "XDSP convolution" below
  for the exact format. Each block repeats the previous partition, so the taps
  are recovered exactly, and the left-out Nyquist bin is solved from the
  repeat. The taps are then convolved as before.
  - Checked against the tool's real output: taps came back to 1e-7, with a
    reduction table present.
- **Also fixed from the header contract:**
  - **Stereo response length.** With a stereo response (option 8) the
    response length is per channel, channels one after the other. We read
    only half.
  - **The two command scales.** `beginScale` and `endScale` are a linear ramp
    over the block's frames, applied to every channel. We applied them as one
    gain per channel, so a fade silenced or boosted one side.
  - **Interleaving.** Stereo blocks are interleaved unless the stream was
    activated with option 2 (deinterleaved). We always assumed
    deinterleaved.
  - **Unrecognised responses.** A response we cannot read now passes its sound
    through unchanged instead of silencing the submix.
- **Switch:** `VICTORY_DSP_CONVOLUTION`.
  - `auto` (the default) reads blocks, then falls back to a guess, then to dry.
  - `samples` treats the response as plain taps.
  - `dry` passes the sound through.
  - `0` restores the old silence.
- **Not emulated:**
  - The reduction table, which is a hardware speed trade. The hardware may
    skip high bins of late blocks; we always convolve the full response,
    which is slightly brighter.
  - `XDspSubmitCommandWithEnvelope` (per-block gains). The title does not
    import it.

### 2. Fixed: command queue slot 0xb8 (`SuspendX`) returned E_NOTIMPL

- **Where:** `crates/victory-gpu/src/queue.rs`.
- **What:** the game logs `method not implemented object="command queue"
  slot=0xb8 caller=+0x24900a5` once per session. In the gen9 header's queue
  table, 0xb8 is `SuspendX(flags)`, the PLM suspend hook.
  - On the console it drains the queue, saves GPU state and drops the frame
    schedule before the title acknowledges a suspend.
  - No D3D call is allowed until `ResumeX` (0xc0).
  - After resuming, the title schedules its frames again.
  - Returning E_NOTIMPL can make the title treat the suspend as failed.
- **Fix:** `SuspendX` and `ResumeX` return S_OK and log.
  `VICTORY_QUEUE_SUSPEND=0` makes both answer E_NOTIMPL again. Also added, by
  their header slots:
  - `SignalX(fence, value, flush)` (0xc8).
  - `GetClockCalibration` (0x98).
  - Kickoff and TLB invalidation as no-ops (0xd0, 0xd8).
  - `WaitX(fence, value, sync)` (0x128).
  - The newer layout's two marker inserts (0x70, 0x78).
- **Table length:** the table was 36 slots long. The header has 38, so
  `WaitX` would have jumped past the table. It is now 44.
- **Still missing, never called:**
  - Tile mappings (0x40, 0x48).
  - PIX capture (0xa0 to 0xb0).
  - `CopyPageMappingsX` (0xe8) and `ClearPageMappingsX` (0xf0). Only the batch
    form is used. These belong with the page-table redesign.
  - HDR tone mapper (0x108) and live debugging (0x120).

### 3. Fixed: pipeline streams stopped at the console's own subobjects

- **Where:** `crates/victory-gpu/src/pipeline.rs`.
- **What:** subobject types 25 to 29 are pixel shader options, depth stencil
  options, graphics shader limits, tessellation parameters and compute
  shader limits. They had no size, so a stream holding one dropped every
  subobject after it: shaders, formats, rasterizer, depth.
- **Fix:** sized from the header. Each subobject is the type followed by
  4-byte-aligned data, padded to 8 bytes: 40, 32, 64, 16 and 32 bytes.
- **Not seen:** the logs never showed the "unknown size" warning, so this is
  latent for this title.
- **Open:** the depth stencil options carry back-face stencil read/write
  masks, back-face references and a back-face disable flag. We do not
  forward them.
- **Open:** types 100 to 102 (depth stencil 2, rasterizer 1 and 2) have no
  struct in this header.

### 4. Fixed: the console's PRESENT state reached the host

- **Where:** `crates/victory-gpu/src/host.rs` (`pc_state`).
- **What:** on the console PRESENT is `0x100000`. On PC that bit is internal
  and PRESENT is 0. Barriers and initial states named an invalid host state.
- **Fix:** the bit is dropped, which leaves the host's PRESENT (0).

### 5. Fixed: `Wait32BitValueX` ignored its mask

- **Where:** `crates/victory-gpu/src/list.rs` and `list/thin.rs`.
- **What:** the header signature is (address, comparison, u32 reference,
  u32 mask, flags). The mask was never read. A wait on part of a shared word
  could be met early or never: a race or a hang.
- **Fix:** the value is compared under the mask. 64-bit waits have no mask.
  A mask of 0 compares all 32 bits: it would otherwise compare nothing, and
  a caller built for a layout without the mask would pass its flags there.
- **Switch:** `VICTORY_WAIT_MASK=0` compares all 32 bits as before. The first
  masked waits are logged.

### 6. Fixed, texture layouts: bank rotation, tiled resources and three formats

- **Where:** `crates/victory-formats/src/texture.rs` (`layout_mode`, `format`),
  `crates/victory-gpu/src/resource.rs` and `crates/victory-hle/src/modules/xg.rs`.
- **Bank rotation.** A layout value is `0x100 | mode`, with an optional bank
  rotation in bits 12 to 15 (the mode mask is `0x11f`). Rotated values were
  refused, so the footprint fell back to a packed guess and the XG computer
  returned E_INVALIDARG.
  - The rotation only moves slice bases while bound as a render target, so it
    is ignored.
- **Layout 2 (64 KiB undefined swizzle).** This is how a title marks a reserved
  or tiled resource. Its default mode is 64 KiB display (64KB_D) according
  to the texture layouts doc. Now mapped, also in `XGSuggestSwizzleMode`.
- **Formats.** R10G10B10_SNORM_A2_UNORM (189), R4G4_UNORM (190) and
  R24G8_UNORM (191) now have element sizes.
  - **Open:** they still have no host format.

### 7. Fixed: unbounded sampler heaps (heap type 4) were refused

- **Where:** `crates/victory-gpu/src/descriptor.rs`.
- **What:** this is the console-only sampler heap with no size limit and
  table border colours. Creating one failed with E_INVALIDARG.
- **Fix:** it is now created as a plain sampler heap, with 16-byte
  descriptors.
- **Not seen:** the title has not been seen to create one.

### 8. Open, high impact: XOR swizzle modes are not addressed

- **Where:** `crates/victory-formats/src/texture.rs`.
- **What:** every mode from 16 up (`*_X`, `*_T`) has no pattern, so these all
  give up or return Unsupported:
  - `offset()`, `tile()` and `detile()`;
  - `gpu/texture.rs` ("texture contents in an XOR mode not uploaded");
  - texback ("a texture copied back could not be tiled e=Unsupported", 6
    times in the last logs);
  - the XG `CopyInto`/`CopyFrom` calls.
- **Which textures use them:** according to the layouts doc, 64KB_R_X is the
  default for render targets *and UAVs*, and 64KB_Z_X is the only depth mode.
  64KB_S_X, 64KB_D_X, 4KB_S_X and 64KB_S_T are legal for ordinary and 3D
  textures.
- **Likely symptoms:** black textures the title fills itself in an XOR mode
  (UAV-written and video textures), and failed copy-backs.
- **Why it stays open:** the XOR equations depend on pipe and packer counts,
  which differ between Series X and S (`XG_HARDWARE_VERSION`). The SDK does
  not give them.
- **Ways forward:**
  - (a) Address XOR modes with their non-XOR pattern. That makes our own
    tiler, texback and XG agree with each other, but it is wrong for data
    swizzled offline.
  - (b) Port addrlib's GFX10 RB+ XOR patterns and calibrate the pipe and
    packer counts against a pre-swizzled XOR asset.
- **Note:** sizes and mip placement are the same for XOR and non-XOR modes,
  so footprints are already right.

### 9. Open: smaller D3D12.X gaps

- `OMSetSampleMaskX(u64 quad mask)` is list slot 0x470 (newer layout). It is
  ignored today. When all four 16-bit lanes are equal, it could set the
  pipeline's sample mask.
- The buffer view flag `STRIDED_TYPED` (0x2) is forwarded to PC, which has no
  such flag. With it, the element fields are byte offsets.
- The RTV descriptor is 112 bytes on the console; we report 128. This is
  self-consistent while descriptor creation goes through our table (device
  byte 0x18).
- Command list type 16 (DMA) has its own 34-slot table. We hand every list
  type the graphics table. This only matters if the title creates DMA lists.
- Indirect arguments: only single-argument signatures of types 0, 1, 2, 10
  and 105 run. The Xbox types 100 to 109 and multi-argument signatures are
  skipped.
- Enhanced barrier layouts: the console has PRESENT = 31 and a
  queue-accessible generic read = 32. PC numbers them 0 and 31. Layouts are
  not forwarded today.
- Unimplemented list methods, none in the logs: ClearState, CopyTiles,
  ExecuteBundle, SetPredication, SO targets, ClearUAV uint/float,
  DiscardResource, FillMemoryWith{32,64,128}BitValueX, DrawIndexedX,
  RSSetDepthBiasX, OMSetDepthBounds, WriteBufferImmediate,
  RSSetShadingRateX, ResourceBarrierX.
- Unimplemented device methods, none in the logs: CreateReservedResource,
  GetResourceTiling, CreatePlacedResourceX, CreatePlacedResource1 and 2,
  CreateSampler2. Also `GetSamplerBorderColorTableX` on descriptor heaps,
  which returns a struct, so the E_NOTIMPL stub would hand back garbage.
- DirectStorage queues: `EnqueueSignal` (0x28, a D3D12 fence signalled in
  completion order) and `CancelRequestsWithTag` (0x38) are not implemented;
  the title has not been seen to call them. The table now reaches 0x68
  (the newer interfaces' event set and second query), so such a call logs.

### 10. Fixed: XG texture computer slots

- **Where:** `crates/victory-hle/src/modules/xg.rs`.
- **What:** the table had 13 slots where the header has 14 (the swizzle
  pattern query at 0x68), and the size, base alignment and mip offset slots
  (0x18 to 0x28), which return 64-bit values, answered a 32-bit E_NOTIMPL,
  so a caller would have read a garbage size. The tiled resource query
  (0x60) returns a bool.
- **Fix:** size, alignment and mip offset (the layout's, plus its plane's)
  are answered from the layout; the tiled query says whether the layout is
  the 64 KiB undefined one; 0x68 logs. The title has not been seen to call
  any of them.

## Checked and matching

- **Vtables.**
  - Device: base table plus Device1 to 11; 0x3e0 to 0x3f0 are Device9,
    0x3f8 to 0x408 Device10, 0x410 to 0x450 Device11.
  - Graphics list, newer layout: 146 slots, plus Barrier 0x490 and the CL8
    slots.
  - Fence, resource, heap, descriptor heap and allocator.
  - Our "newer" queue and list layout is exactly this header's.
- **Structs.**
  - Resource desc 56 bytes, resource desc 1 72 bytes, heap desc 48, heap
    properties 20.
  - SRV/UAV descs 40 bytes; the Xbox SRV/UAV descs are 64 bytes with the
    address at +0x28.
  - CBV 16, RTV/DSV 24, sampler 52, Xbox sampler 108 bytes.
  - Root signature 1.0 and 1.1 with console flags `0xff000000`. The header
    has no 1.2.
  - Command signature 24 and argument desc 16 bytes.
  - Barrier, group, buffer and texture structs: 32, 16, 40 and 64 bytes.
  - Page mapping range and batch, present plane (72 bytes), queue descs,
    query heap desc.
- **Pipeline subobjects:** 0 to 24, with the console's AS and MS at 23 and
  24.
- **Texture layout maths (non-XOR):**
  - Mip order with the tail at offset 0 and tail mips 256-byte aligned.
  - Arrays as whole mip chains; 256-byte linear pitch.
  - BC element sizes; thick vs thin 3D; MSAA block shrink.
  - XG output struct sizes (0x70, 0x6c8, 0x1b40).
  - Default modes: 4KB_S for ordinary textures, 64KB_Z_X for depth,
    64KB_R_X for render targets.
- **Audio.**
  - SHAPE XMA context: every bit field matches `shapexmacontext.h`.
  - ACP command numbers: the title sends 2, 5, 7 and 18 (register messages,
    enable XMA, disable XMA, advance XMA read). All are handled.
  - `XDspCommand` is 32 bytes and `XDspActivationParameters` is packed with
    the pointer at +20.
- **DirectStorage request.**
  - Option bits: zlib bit 0, BCPack 1 to 4, swizzle 5 to 20, physical-page
    destination 21, memory source 22, physical-page source 23.
  - Request field order and the physical-page destination union (page array,
    then a 16-bit offset into the first page).

## XDSP convolution: the impulse response format

The format was found by running the SDK tool on known impulses. It matches
the header's arithmetic.

- **Overall shape.** For a stream of `P`-frame blocks (512 or 1024), a
  response is per channel, one channel after the other for a stereo
  response. Each channel is a run of blocks of `P` complex values: real then
  imaginary, `2P` floats.
- **What a block holds.** Block `k` holds bins `0..P` of the unnormalised
  `2P`-point FFT, with an `e^{-i}` forward kernel, of the taps from
  `(k-1)P` to `(k+1)P`: the previous partition followed by this one. Taps
  before 0 are zero.
- **Missing bins.**
  - The Nyquist bin is omitted.
  - Bin 0's imaginary slot is 0.
  - A unit impulse at tap 0 gives block 0 = (+1, -1, +1, ...) and block 1 =
    all +1.
- **Block count.** A response of `S` partitions has `S + 2` blocks. The last
  one is zero.
- **Reduction table.** When the tool's quality option is used, one more
  block follows: the reduction table.
  - It starts with the word `0xFFFFACE1`.
  - Up to 15 pairs of 16-bit values follow: a cut-off in bins and a block
    index from which it applies.
  - The rest of the block is zero.
- **The length field.** `impulseResponseLengthInFloats` counts one channel,
  table included.
- **Command scales.** `out[i] *= begin + i * (end - begin) / P`, for each
  channel. A ramp from 1 to 1 is the identity.
- **Completion.** A status block's second word is the last completed
  sequence and its fourth word the error. Commands may finish late on the
  hardware; ours finish at submit.

## DirectStorage: ordering and visibility contract

Distilled from `dstorage_xs.h` and the DirectStorage overview and white
paper. Written for the page-mapping redesign (`VICTORY_SOFT_PAGES`).

1. **Start order is not guaranteed.** Requests on a queue may start, and
   finish, in any order. The runtime promises nothing about when a request
   begins.
   - So no request may depend on another pending one: A's destination may be
     B's source only if B was enqueued after A completed.
   - An emulation may run requests in parallel and in any order.
2. **Completion notifications are FIFO.** These are status array entries,
   fence signals and event sets.
   - A notification fires only when every request enqueued before it on the
     same queue has finished.
   - When it fires, all their destination bytes are fully written and visible
     to the CPU, and to the GPU through the fence.
   - Notifications are tied to their position in the queue, not to Submit
     calls.
   - A status entry reports the first failure, in enqueue order, among the
     requests since the previous status entry. If any of them is still
     pending it reads E_PENDING.
   - Enqueuing a status entry resets it to pending. A fence keeps its value
     until the signal.
3. **Queues are independent.**
   - Ordering holds within one queue only. Two queues, including the file and
     memory source types, run fully in parallel.
   - Priorities are weighted round-robin, about 100:10:1 between levels.
4. **Submission.**
   - Requests wait in the queue until `Submit`, or until the unsubmitted
     entries fill half the queue's capacity, which auto-submits.
   - Every Enqueue method can trigger that auto-submit. Queue options can
     disable it.
   - On the console, results arrive at a hardware heartbeat, up to about 8 ms
     later.
5. **Destinations are written in place.**
   - The hardware writes straight into the title's buffer, and decompression
     may run in place.
   - With "destination is physical pages" (bit 21), the destination is an
     array of 64 KiB page numbers plus a byte offset into the first page. The
     write goes to those physical pages, wherever they are mapped, or even if
     they are not mapped at all.
   - **For page mapping:** every virtual alias of those pages must show the
     data. That includes CPU views, GPU views, and mappings made after the
     write.
   - A source can also be physical pages (bit 23).
6. **Size limits.** A request's destination may be up to 32 MiB. Above that,
   up to 1 GiB counting source plus destination, but buffers over 32 MiB must
   use 64 KiB or 2 MiB pages.
7. **Cancellation is best effort.**
   - `CancelRequestsWithTag(mask, value)` matches `(tag & mask) == value`.
   - A cancelled request may still write some or all of its destination, and
     it completes as a success.
   - The title must wait for a later notification before reusing the
     buffers.
   - Requests enqueued after the cancel call are not affected.
8. **Closing.**
   - Closing a file blocks until its outstanding I/O is done.
   - Closing a queue stops all further completions, even of requests already
     submitted.
9. **Swizzle modes 1 to 4.** These interleave the output in 4/8/12/24 KiB
   chunk patterns, a memory channel interleave. Requests that use them fail
   here (`dstorage.rs`); the title's packages do not use them.

## XMem physical pages and GPU page mapping: the contract

Distilled from the XMem and D3D12.X docs. Written for the page-mapping
redesign.

1. **Reservations.** Physical pages are mapped only into reservations made by
   `XMemVirtualAlloc` with `MEM_RESERVE`, `MEM_64K_PAGES` or `MEM_2MB_PAGES`,
   and `XMEM_MAPPABLE`.
   - `XMEM_GRAPHICS` makes committed memory part of the GPU page tables.
   - One map call must stay inside one reservation. Adjacent reservations
     are separate as far as the OS is concerned, and a call spanning two is
     undefined.
2. **`XMemMapPhysicalPages(va, n, pages)`.**
   - **Remapping.** Pages already mapped in the range are first unmapped,
     then the new ones are mapped. A null page array unmaps and keeps the
     reservation.
   - **Aliases.** The same physical page may be mapped at several addresses,
     and all mappings must use the same cache attributes. Writes through
     one alias are the same bytes as through another: they are one
     physical page, not copies.
   - **Page sizes.** 2 MiB reservations take only the first page of each
     32-page cluster, allocated with `XMEM_2MB_CLUSTERS`.
3. **`XMemMapPhysicalPagesScatter(vas, n, pages)`.** Maps page `i` at address
   `i` (64 KiB reservations only).
   - A null array unmaps all of them.
   - A null entry unmaps that one address.
4. **`XMemAllocatePhysicalPages`.**
   - Returns 64 KiB page numbers, possibly fewer than asked.
   - The numbers are opaque to the title.
   - With `XMEM_2MB_CLUSTERS`, pages come in aligned runs of 32.
5. **GPU page tables are separate from the CPU's.**
   - `CopyPageMappingsX`, `CopyPageMappingsBatchX` and `ClearPageMappingsX`
     run on a graphics or DMA queue, at that point on the GPU timeline, and
     change only the GPU page tables. The CPU still sees what `XMem*`
     mapped.
   - The source pages come from a "page pool": a GPU range already mapped
     with system memory (or ESRAM on Xbox One), registered once with
     `RegisterPagePoolX`, which pins those pages.
   - The title must keep the pool mapped as long as copied mappings are in
     use. There is no reference counting.
6. **Ordering of a page-mapping copy.**
   - The GPU pipeline is idled before the update.
   - The update itself is ordered with the queue's other work.
   - The GPU TLBs are flushed after it.
   - So work submitted earlier on that queue sees the old mappings, and work
     after it sees the new ones.
   - Flag `NO_HAZARD` (1) skips the idle: the title promises nothing in
     flight uses the range.
   - Flag `2MB_PAGES` (2) maps 2 MiB GPU pages.
   - Other queues are ordered only through fences.
7. **Range types.**
   - Type 0 maps pool pages `start..start+count` in increasing order.
   - Type 1 maps the same pool page `count` times.
   - Type 2 maps null pages, which read as zero and drop writes on the GPU.
   - Type 3 skips: the destination does not advance and nothing is
     touched.
   - A batch is a list of `(destination, ranges)` pairs sharing one pool.
   - `ClearPageMappingsX(dst, count, flags)` is one null range.
8. **What this means for an emulation that copies pages instead of aliasing
   them:**
   - **Writes reach every alias.** A write through any alias must reach
     every other alias before anything that is ordered after the write reads
     it. That covers CPU writes, GPU writes, DirectStorage writes to physical
     pages, and both directions.
   - **"Ordered after" means:** the same GPU queue after the write; a fence
     wait; a DirectStorage notification; or plain program order on the CPU
     thread.
   - **A GPU remap takes effect at its point on the queue,** not when the CPU
     calls it. A soft page table therefore has to apply GPU remaps in queue
     order. It must keep the CPU's view, which `XMem*` set, apart from the
     GPU's, which the queue copies set.

## The soft page table's invariant (`VICTORY_SOFT_PAGES`)

(Without the switch, the default, streaming takes the path of the build of
2026-11-27 11:55 instead, table and copier rework both left out:
docs/streaming-paths.md.)

With the switch, a page-mapping copy does not map anything: the runtime
notes which physical page each destination address shows (a *table page*,
`crates/victory-hle/src/modules/xmem/soft.rs`), and the GPU side reads and
writes those addresses through the table (`crates/victory-gpu/src/soft.rs`).
Nothing is mapped at a table page, so nothing faults there and the guards
never see it. What keeps the GPU side right is one invariant.

**The invariant.** A table page T shows physical page X. When the bytes T
shows may have changed (T's mapping changed, or X's bytes were written by
anyone, through any view of X or none), then before anything ordered after
that change reads T:

1. every host copy of title memory over T (buffer copies, windows, texture
   staging) takes T again: T's stamp is newer than the asking at which the
   copy last took it (`soft::writes`, `soft::merge`, `watch::parts_written`);
2. every texture slot over T is due again: the texture pass was told of T
   (`descriptor::host::remapped`; `page_written` makes nothing due by
   default);
3. and every read of T, anywhere, goes through the table, never the address
   (`soft::through`; `host::read_sparse` reads table pages through it, never
   as holes).

**The one way in.** Every source ends in `soft::note`, as one of three:

- *Done*, the bytes are there: stamped and told now.
- *Opening*, another view of X was opened for writing: nothing is stamped
  yet, since the writes go on unseen; T is pending. The view is made
  read-only again at the next asking about T or the next frame
  (`soft::each_frame`, from the texture pass), whichever is first, and T is
  stamped and told then. Whoever made the view read-only: an ordinary
  asking about the view's own memory (or another view of X, whose guards
  cover every view) guards it too and knows nothing of the table, so T,
  still pending, is stamped at that next look all the same. T leaves the
  pending set only once stamped, and not if a view was opened again
  meanwhile. (Before 2026-11-28 such a T was dropped unstamped: what the
  title wrote through the pool until the other asking guarded it never
  reached the copies; `soft::tests::writes_through_a_view_another_asking_guarded_again_are_still_taken`.)
- *Open*, the view cannot be made read-only now (it rests open after the
  title's last write, the kernel writes it, another holds its claim): T
  counts as written at every asking (as the guards count a block they cannot
  cover), and is told once a frame until the view is guarded again.

**The sources, and how each comes in.**

| Source | Seen as | Where |
|---|---|---|
| A page-mapping copy re-points T (`CopyPageMappingsBatchX`) | Done | `title_memory_soft`, and the runtime's mapping notes |
| DirectStorage writes physical pages (bit 21) | Done, at every address showing them (`xmem::pages_written` → `watch::writing`) | `bytes_changed` |
| DirectStorage into an address in the pool | Opening (the view is opened for the write), then Done (the notice after the bytes) | `view_opened`, `bytes_changed` |
| `ReadFile`, `fread` into the pool (no notice after) | Opening; Done when the view is guarded again | `view_opened`, `each_frame` |
| The title's processor through the pool or another alias | Opening (the fault on the guard set for T); Done when guarded again | `open_given` → `view_opened` |
| The same while the view rests open, or the kernel writes it | Open | `guard_views` |
| A store done beside a guard (`titlewrite`) | Done | `put_beside` → `bytes_changed` |
| A page mapped at a fault (T becomes a view) | Opening, for the other table pages of X | `title_memory_soft_mapped` |
| Our own writes through the table (`write_mapped`) | Done | `through` |
| Our landings (relay, beside or through the title's address) | Done, and Opening for the views opened | `landed_beside`, `watch::writing` |

The other views are guarded for T at every asking about T, and once when a
texture picked by index is filled (`soft::guard_for_upload`: such a texture
is filled once and asks nothing after, `texture.rs` `once`). The census of
views (`inplace`) finds them however many views show a page.

Not covered: the GPU writing T itself. Shader writes land in the host copies
and reach title memory through the landings above.

Tests: `soft::tests::every_change_of_a_table_page_reaches_the_copies_and_the_texture_pass`
checks each source end to end (a copy's asking, and the texture pass told).
Keep it passing when a source is added.

## Residency: the card's memory against the budget (`VICTORY_VRAM_POLICY`)

**What the console does.** The title owns residency. Physical pages are
mapped into its virtual ranges and taken out again by the title itself
(`XMem` page mapping, and on the queue `CopyPageMappingsX` /
`CopyPageMappingsBatchX` from a page pool and `ClearPageMappingsX`). There
is no paging by the system and no budget that moves: what is mapped is in
memory, and a texture whose pages are cleared is gone, contents and all.
The only residency query in `d3d12_xs.h` is for DXGI surfaces. So a title
texture's pages being mapped *is* the title's residency decision, and the
layer mirrors it: a host copy of a texture the title fills is a cache of
title memory, let go when its memory goes (`texture_slot_gone`) and
whenever the card needs the room, and made again from title memory at its
next use.

**What the PC does.** Windows gives the process a budget of the card's
memory (`IDXGIAdapter3::QueryVideoMemoryInfo`, local) that other programs
shrink while the title runs: 15.4 GB at the start of the 2026-11-28
sessions, 11.2 to 12.2 GB minutes later. Past it the system moves memory to
the PC's and the card reads it over the bus (12-15 fps, play-20261127-233336
at 99 %). Memory in the PC's shared with the card (non-local: upload,
read-back and shared buffers, the windows of title memory, 6-7 GB in the
soft-pages sessions) has a budget of its own and does not take the card's.

**Where the card's memory went** (play-20261127-233336, 11,858 MB in use of
11,875): targets, depth and textures the card writes 4,609 MB; blocks of
textures the title fills 2,944 MB; card copies of buffers 762 MB, ray
tracing arenas 80 MB; the rest 3,462 MB, of which the ledger noted 850 MB of
the layer's other card buffers, leaving 2,617 MB the ledger did not note
(the driver, 4,200 host pipelines, descriptor heaps, the swap chain, the
upscaler's own textures). With `VICTORY_WAITING_AGAIN` making every texture
written into a slot again, the targets were 4.3 GB in 1,170 copies against
2.6 GB in 734 without; the saved FSR profile (4K output) added 2.1 GB.

**The design.** Three classes, each with its own rule:

1. *The host's own* (targets, depth, textures the card writes): their
   contents exist on the host alone, so they are never let go while the
   title holds them; they get the high residency priority (`keep_first`) so
   the system moves them out last, and are made only when a pass renders or
   copies into them in a recorded command (a draw or dispatch through a
   table, a clear, a copy). A slot that reads or could write one does not
   make it (`VICTORY_WAITING_AGAIN_TARGETS=1`, `VICTORY_WAITING_AGAIN_WRITES=1`
   do): it would be empty, and 856 such copies took 2.6 GB in
   play-20261128-014226.
2. *Caches of title memory* (textures the title fills, in blocks): drained
   to a line under the budget as it is now (`VICTORY_VRAM_TARGET_PERCENT`,
   85; new textures are made up to `VICTORY_TEXTURE_ROOM_PERCENT`, 93, always
   at least three points above it, `VICTORY_VRAM_GAP`), asked again within a tenth of a second of the system saying the
   budget changed (`RegisterVideoMemoryBudgetChangeNotificationEvent`).
   Over the line, copies nothing holds go (`vram::plan`, `drain_order`):
   with `VICTORY_VRAM_TITLE_FREES` first what the title let go of (memory not
   mapped any more, then changed since the copy was used, then the largest
   levels' pages gone), then the longest unused, the block deciding among
   copies of one age; and copies slots hold lose the levels the title let go
   of (`vram::shrink_order`). Blocks are
   32 MiB (`VICTORY_POOL_BLOCK_MB`), and holes are worked out of them: from
   80 % of the budget to the line, whole sparse blocks are emptied of what
   nothing holds (`VICTORY_POOL_EVACUATE`); from 80 % on, the copies of
   whole sparse blocks that slots hold are replaced by copies cut from the
   fullest block with room, filled from the old one on the card, the slots
   moving to them once filled (`VICTORY_POOL_REPACK`, `vram::repack_order`,
   a block's bytes every half second).
3. *Everything else the layer makes*: noted by maker in the ledger
   (`VICTORY_VRAM_LEDGER`); what is made outside the layer (the swap
   chain, FidelityFX contexts) is measured around its call
   (`ledger::measured`).

Under pressure, in this order, and never someone else's bytes:

- *Fewer levels first*: from halfway between the line and where new textures
  stop (89 %) a new copy of a streamed placed texture gets at most 512 texels
  a side, from where they stop (`vram::room_percent`, 93 %) 256
  (`resource::pressure_side`). The title writes
  the view again as it streams levels in; once the card is back under the
  line the textures made small are made due and get their levels
  (`draw::regrow_small`).
- *Made small rather than held back*: on a full card a texture the title
  fills whose copy at those levels takes at most `VICTORY_FULL_SMALL_KB`
  (1,024) is made all the same (64 MB a pass at most, never past the budget
  itself): the right texture, blurrier.
- *Evict, then refuse*: a texture held back asks the next sweep to let go of
  as much of copies nothing holds and nothing used for half a second
  (`VICTORY_EVICT_FOR_ROOM`, `vram::urgent`); it is looked at again when the
  card has room.
- *The stand-in, never nothing nor another texture*: while it waits, a slot
  shows the gray stand-in (`VICTORY_WAIT_STANDIN`), not nothing, and not the texture of the same description it showed before
  (`VICTORY_FULL_STANDIN`; `VICTORY_KEEP_SHOWN_FULL=1` brings that back).
  Of the same description is most often another texture streamed into the
  place: roads showed other roads' surfaces in play-20261128-011753.

**Why the budget falls** (play-20261128-105108-fast-softpages). The budget
was 15,419 MB of the card's 16,191 until frame 639, the first world frame,
when our own use went from 3,479 to 8,979 MB in five seconds; it fell to
11,810 MB there and stayed at 11,538 to 11,849. 16,191 - 11,810 = 4,381 MB,
and the desktop, a chat program, a browser and a local assistant held
3,699 MB of the card later that day with the title not running (the
system's "GPU Adapter Memory" counter). The fit is a budget of the card less
a reserve less what other programs hold, applied once our demand makes the
system share the card. Our memory in the PC's shared with the card does not
enter it: that went from 7.3 to 14.1 GB and back to 11.6 GB while the budget
stayed within 300 MB. `VICTORY_VRAM_OTHERS` (on) reads the counters on a
thread of its own and says, every five seconds and right after a budget
change, the card's memory in use by every program, ours, the others', and
the four other programs that hold the most. Closing or turning off hardware
acceleration in those programs is what gives the title the card back; the
layer cannot take it.

**What feeds the blur after the cut** (same session). 11,337 of the
session's 11,989 small copies were made in the 32 seconds after the cut;
10,924 got their levels by 16:52:19.
- The room kept for render targets not made yet (3,072 MB less what the
  targets hold) still counted 761 MB as used a minute after the world's
  first frame, which alone closed the room line (10,173 + 761 MB against
  10,635). `VICTORY_TARGETS_ROOM_SETTLE` (on): ten seconds after the
  targets reach half of it, at most 256 MB is kept (the most they grew by
  in any five seconds after that frame); all of it again if they fall under
  half (a new world).
- A small copy asked the sweep for nothing (10 sweeps for room in four
  minutes). `VICTORY_SMALL_ASKS_ROOM` (on): its levels ask the next sweep to
  let go of as much of copies nothing holds and nothing used for half a
  second, as a texture held back does. What a slot shows now wins over what
  nothing showed.
- The small ones got their levels only under the policy's line, where the
  card seldom was (85 to 88 % for minutes). `VICTORY_REGROW_BY_ROOM` (on):
  as many as half the room left before new textures stop takes, at most 256
  at a time, latest first; the other half stays for new textures, so they do
  not fill the card back to where copies are made small again.
- The 512-texel step begins at the policy's line, so every copy made while
  the card sat just over it got at most 512 texels a side and kept that
  until it was let go. `VICTORY_LEVELS_MIDWAY` (on with the gap) moves the
  step halfway to the room's line; the residency line counts the copies held
  down at each step.

**What nothing needs goes back** (`VICTORY_TRIM_IDLE`). Buffers the layer
kept at the most it ever needed go after ten seconds unused: what goes up is
copied through (`host/upq.rs`), what submissions send from (`host/send.rs`),
what views of targets in another format are copied through
(`texture::alias`), spare batch buffers never taken lately, staging blocks
past four empty ones. Windows of title memory unused for a minute go while
they come to more than 4 GB (`VICTORY_WINDOW_IDLE_S`): one taken again is made
on the draw's thread that asks (a buffer, 1 to 3 ms, and a copy of up to
4 MiB), so eight go at a time, every two seconds, and none for a minute once
more than eight were asked for again within ten seconds.

**What small textures take.** A texture of 64 KiB or less takes 64 KiB
(`VICTORY_POOL_SMALL` off: two device losses of 2026-11-25 faulted in textures
at 4 KiB steps, the cause not proven, before `VICTORY_SHOW_NEW_LATER`). The
copies of play-20261128-164643-fast-softpages took 70 KB in the mean
(17,972 MB in 263,769), so most are such. Diagnostics builds count what 4 KiB
steps would give them (the "buffers of ours given back" line).

**What to read in the log.** The policy's line every five seconds (budget,
the line, in use and its percentage, each class, "the rest" with how much of
it the ledger notes as ours and how much nobody notes); the residency line
under it (copies made and left waiting by `VICTORY_WAITING_AGAIN`, textures
made small, sweeps for room, slots given the stand-in, copies held down by
pressure at each step); `VICTORY_VRAM_OTHERS`' line (other programs' use of
the card beside the budget); with the ledger, what each maker holds
(shader-visible descriptor heaps among them now) and what was measured.

## Second sweep: every value as the compiler sees it

The first audit read the headers by eye. The second compiled them: a
scratch script (kept outside the repo) collected the names of every enum
value, `#define`, struct member, D3D function-table member and C++ virtual
method in the gen9 headers, `xmem.h`, the audio headers (`apu.h`,
`mf_x\xapu.h`, `mf_x\xdspaudio.h`, `acphal.h`, `shape*.h`), the runtime
headers (`XGameRuntime*.h`, `XSystem.h`, `XTaskQueue.h`, `XAsync*.h`,
`XGameSave*.h`, `XUser.h`, `XPackage.h`, `XStore.h`, `XDisplay.h`,
`XGameUI.h`, `XNetworking.h`, `GameInput.h`, ...) and `aco_*.h`. A
generated C++ program, built with MSVC against the installed SDK, printed
each value, size and offset; virtual slots were read from the compiler's
own call thunks. That gave about 6,300 values, 710 structs (3,500
members) and 740 method slots, compared area by area with ours below.

### Fixed in this sweep

1. **32-bit bottom-of-pipe writes ignored their timestamp flags.**
   `Write32BitValueBottomOfPipeX` takes the same flags as the 64-bit form
   (1 GPU timestamp, 2 system timestamp). We stored the value argument
   whatever the flags said; a title timing GPU work with 32-bit stamps read
   a constant. Now the low half of the timestamp is stored.
   `VICTORY_WRITE32_TIMESTAMPS=0` stores the value as before.
2. **`AllocateFromCommandAllocatorX` (list 0x4a0) read its arguments as
   64-bit.** Both are 32-bit in the header, so the upper register halves are
   not the caller's to set. Garbage there failed the allocation (the title's
   BVH builder writes through the pointer) or asked for a huge block. Both
   list tables now read 32 bits.
3. **Console sampler border modes.** The header's address mode enum has
   three console values after the host's five: 6 half border, 7 mirror once
   then border, 8 mirror once then half border. `CreateSamplerX` descriptions
   with 7 or 8 clamped. They now mirror once, as the shader translator
   already decodes the same hardware modes in immediate samplers. 6 still
   clamps, as there.
4. **DirectStorage queue options.** The field the title sets to 1 after the
   queue name is the queue options, and bit 0 disables auto-submission. It is
   now kept per queue: with `VICTORY_DSTORAGE_HALF=1`, a queue that disabled
   auto-submission waits for its submit, as on the console. The default (no
   half submits) is unchanged.
5. **GameInput device table one slot short.** The header's device interface
   ends at 0xa8 (exclusive raw access given back). Ours ended at 0xa0, so a
   call there would have jumped past the table. Now it logs and answers
   E_NOTIMPL like its neighbours.

### Checked and matching in this sweep

- **List, newer layout:** every slot we implement names the method we think
  it does, from QueryInterface to 0x4a0. That includes 0x1e8 ExecuteIndirect,
  0x230 depth bounds, 0x238/0x240 writes, 0x248/0x250 waits, 0x280
  DispatchX, 0x2a8/0x2b0 copies, 0x320 DispatchMeshX, 0x3f0 shading rate,
  0x408 DispatchMesh, 0x418/0x420 syncs, 0x458 ResetX, 0x490 Barrier and
  0x4a0. The argument lists of all of them match too, apart from fix 2.
  Dispatch flag 0x20 is the header's thread-dimensions flag.
- **Device:** all 48 slots we fill, Device11's included. 0x230/0x238 are the
  placed *raw* views, 0x428 is `CreatePlacedResourceX1` (GPU address,
  resource desc 1, barrier layout), as `create_at_address` assumed.
- **Small object tables:** fence (incl. 0x60 GPU address), allocator,
  descriptor heap, heap, resource, pipeline, query heap, command signature
  and root signature. Also DXGI's device, adapter, factory and output, with
  `GetDisplayModeListX` at 0xa8.
- **Frame pacing:** the arguments of `SetFrameIntervalX`, `ScheduleFrameEventX`,
  `WaitFrameEventX` (token-on-time-out flag 2) and `GetFrameStatisticsX`. The
  event types are origin 0, vblank 1, flip 2.
- **Structs:** resource desc 1 (64 bytes; the mip region at 0x34), heap
  properties, clear value and allocation info 1. The console view descs carry
  the address at 0x28 and an image format at 0x30. The sampler desc's 27
  words and all its enums match, and so do feature query numbering and the
  sizes of the five feature structs we answer.
- **Barriers:** the sync and access bits are the PC's, value for value, as
  `groups.rs` assumes. The console's resource-state extras (the compression
  hints from bit 25 up) are dropped by `pc_state`. Its resource-flag extras
  include 0x80, 0x100 and 0x200, which mean other things on PC (0x100 is
  PC's acceleration-structure flag); `host_texture_as` keeps only the low
  four bits.
- **XG:** the mip layout struct field for field (112 bytes, bank rotation at
  0x50, tail position bit fields 11/11/10). Also the swizzle mode and layout
  enums (mask 0x11f), the plane usages, and the 14 computer slots. The BVH
  computer's table has a virtual destructor at 0x00 and its two
  `DecompressBVH` overloads at 0x20/0x28. We do not implement it.
- **Formats:** every DXGI value in our element table, including 115 to 120
  and 189 to 191. The 156 hardware image formats are not used by our code.
- **DirectStorage:** request, queue desc and desc 1, stats and error record.
  Also the four interfaces (factory to 0x50, queue to 0x68) and the BCPack
  mode numbers. Priorities are low -1 to real-time 2; we serve real-time
  as high.
- **XMem/XAlloc:** the attribute bit fields (object type 14, page size 2,
  allocator 8, alignment 5 at bit 24, memory type 4, 32-bit at bit 33), the
  address-width field at bit 12, `MEM_64K_PAGES`/`MEM_2MB_PAGES` and the
  graphics flags.
- **Audio:** the XApu connect, command, activate, process and result structs
  (all packed, every offset as ours), the command and option numbers, and
  the ACP command and message numbers.
- **Runtime:** async block (56 bytes), provider data, game save container
  and blob info, the store's game licence (104 bytes), analytics info (144),
  installation progress, local storage space info and the connectivity hint.
  The device types, user, store and package enums match too.
- **GameInput:** the input (22 slots), reading (25) and device tables, apart
  from fix 5. The device info is 320 bytes with the id at 0x20, and the key
  and pad states are 12 and 28 bytes.
- **AMD compiler containers (`aco_compute_pso.h`):** the compute container's
  magic, 16-byte header, 16-byte entries and entry kinds (0 packet, 1
  metadata, 6 code, 7 code metadata) are exactly what `native.rs` reads
  from `ACCC` parts as "FSPX". Graphics stages compiled that way go in an
  `ACGS` part *added* to a DXIL container, so the DXIL we translate is still
  there.

### Open, found in this sweep

- **Placed shader views' image format.** The console view desc (64 bytes)
  has a hardware image format at 0x30 and a memory type at 0x34. We build
  the view from its DXGI format only. A title that leaves the DXGI format
  unknown and names the image format would get a wrong view. Nothing so far
  shows the title does.
- **Default swizzle of unordered-access textures.** The texture layouts doc
  gives 64KB_R_X as the default for render targets *and UAVs*. We pick
  4KB_S for a UAV-only texture with layout 0, in `resource.rs` and in XG.
  The October 2023 GDK moved 3D textures that are not render targets to
  4KB_S, which we already do. Left alone: switching would move more textures
  into the XOR gap (finding 8), where nothing can tile them, and change
  their sizes. It belongs with the XOR work.
- **XG tail position of 3D mips.** The header's tail position has a 10-bit
  z at bit 22. We fill only x and y, because our layout has no z for tail
  mips.
- **`XMEM_2MB_ALIGN` (0x40)** in the XMem flags is ignored. Its meaning is
  not documented beyond the name.
- **Frame event object lists.** `ScheduleFrameEventX` takes a list of
  objects to signal, and `WaitFrameEventX` a list to wait for, with the
  index that ended the wait. Both are ignored. A title that relies on them
  would hang or not pace; this one does neither.
- **Heap method 0x50** (`GetGpuAddressX`) is missing from our heap table,
  and **query type 12** (predication status) gets the 16-byte default
  stride. Neither is called.
- **The DSP status block's third word** is the first failed command
  sequence; we leave it 0. The command's last field is a second input for
  forward FFTs only, which we do not run.

### What the console's traversal code says about BVH nodes

`XDXRStandaloneTraverse*.hlsli` are the SDK's software traversals for the
console's own node format. Compared with `victory-shader/src/bvh.rs` (our
emulation of the node test) and `fork-ray-tracing.md` (what the dumps
showed):

- **Node pointers, kinds and box nodes** are exactly as `bvh.rs` has them:
  the node is at `(pointer >> 3) * 64`, kinds 0-3 are triangles, 4 is a
  16-bit box, 5 a 32-bit box (128 bytes, the last 16 unused), 6 an instance
  and 7 a procedural primitive. A missing child is `0xffff_ffff`, and bounds
  start at byte 16.
- **Triangle (leaf) nodes hold four vertices, not five.** Bytes 0-47 are
  the vertices, so only triangles 0 and 1 of the node exist. Bytes 48-59,
  where the instruction's fifth vertex would be, hold the geometry index
  and flags (flags in the low byte), the first primitive index and a second
  one. Byte 60 is the barycentric remap, one byte per triangle. Our test
  agrees: a builder of this format makes no kind 2 or 3 pointers, and the
  metadata bytes are never read as a vertex.
- **Instances are 128 bytes:** object-to-world at 0, id and mask at 48,
  hit group offset and flags at 52, and at 56 the root node pointer (29
  bits) with internal flags above. Bit 31 means an identity rotation and
  bit 30 a scaled local space. The bottom level's address is at 60,
  world-to-object at 64, then the instance index, parent and compression
  parameters at 112 to 120. `fork-ray-tracing.md` read bit 30 as "static";
  per the header it is the scaled-local-space flag. That the static ones
  have it is an observation, not its meaning.
- **The 64-byte header:** flags, size in 64-byte nodes, a CRC, element
  count, scene bounds, node offset, a *signed* primitive remap offset, root
  pointer, element offset, parent offset and compression parameters. In the
  flags, the low half is the version (6 is the current one). In the high
  half, 0x8000 is a bottom level, 0x1 compressed, 0x2 built offline, 0x4
  updateable, 0x8 compressed for the GPU, 0xf0 a k-DOP level and 0x100
  dehydrated. `memory.rs`'s packed test (bottom level and dehydrated) is
  right. `fork-ray-tracing.md`'s names for 0x2 ("rehydrated") and 0x4
  ("compacted") were guesses and are corrected there.
- **Implication:** the node format our test emulates is the console's, with
  no gap. The open question stays rounding and tie order, which no header
  answers. List method 0x4a8 (rehydrate batched) exists. The title rehydrates
  with its own compute programs instead, and the logs never show 0x4a8.

### What the swizzle constants say about the XOR modes (finding 8)

- The mode numbers are addrlib's GFX10 order (Z_X 24, S_X 25, D_X 26,
  R_X 27) and `Swizzle` uses them already. The layout value is
  `0x100 | mode`, mask 0x11f.
- No header gives the pipe, packer or render-backend counts. The GPU
  hardware configuration struct has only a frequency and a hardware
  version, both deprecated on Series. The XG swizzle-pattern query returns
  an "internal" equation index with no table. The layouts doc says only
  that X and T patterns depend on the model (Anaconda or Lockhart), and that
  X spans several blocks while T stays inside one.
- So the open item stands as written: (a) address XOR modes with their
  non-XOR pattern, or (b) port addrlib's GFX10.3 RB+ equations and
  calibrate the pipe and packer counts on a pre-swizzled XOR asset. Nothing
  in the SDK shortens (b). The DirectStorage "swizzle" modes are memory
  channel interleaves, not texture XOR.

## Third pass: what the GDK says about frame time

The headers and the docs in `Documentation\GDK.chm` (GPU synchronization on
Series X|S, enhanced barriers, the sync and flush flags, `WaitX`, `SignalX`,
`SetFrameIntervalX`) read for hints the host honours at a cost or ignores.
Ranked by what they could save, with what was done:

1. **Pipeline syncs by their flags** (`list/syncs.rs`). A sync is separate
   operations: waits for work (partial flushes, idle, copy engine,
   coherency, target blocks) and GCR cache operations, which wait for
   nothing. The title's `0xc280`/`0xc380`/`0xc3c0` are cache operations
   only, put after its partial flushes. Each was a full wait on the host;
   now nothing (`VICTORY_SYNC_CACHE_ONLY`, on). A second null UAV barrier
   back to back costs ~0.45 us on the RX 9070 XT, and `JOIN_BARRIERS`
   already joins most of them: ~0.1 ms a frame, less CPU on the translators.
   The barrier line counts them.
2. **Argument clamp batches and the prefetch parser** (`VICTORY_BATCH_PFP=1`,
   off). Indirect arguments are read by the prefetch parser, which runs ahead
   of the micro-engine; only waits that hold it make shader-written arguments
   readable (`WaitX`'s remarks, the barriers' sync table: only
   `EXECUTE_INDIRECT` blocks the parser; `PFP_SYNC_ME` and the parser engine
   controls in syncs). With `VICTORY_INDIRECT_BATCH=2` the batch now ends
   only at those, not at every wait between compute passes. Saving: the
   clamp passes and full waits not made; up to some of the ~100 a frame
   card-time.md counts after the title's waits (~9 us each). Not measurable
   in a replay (the capture's batches are already made). Risk: a title
   barrier without the parser before an indirect command that reads what
   was just written; it would read the batch's clamped (older, bounded)
   records: objects late by a frame or missing.
3. **Partial flushes as waits for their own stages** (an enhanced global
   barrier, compute before, everything after), so the title's draws run past
   its compute partial flushes as on the console. Measured on the card (200
   dependent compute passes): the same 4.7 us as the full wait with shader
   accesses after, 1.1 us more each with the copy and indirect accesses the
   host's copies need. Not done.
4. **Frame pipeline depth.** `SetFrameIntervalX`'s period (1 to 4) is how
   far the CPU may run ahead of the display. The host keeps one present in
   its line (`VICTORY_SUBMIT_FRAMES=1`); the title's thread waited 5 ms a
   frame at presents in the last logs, while the submitting thread worked 31
   of 33 ms: more depth would add latency, not frames, until that thread is
   lighter. Not changed.
5. **Queue waits and signals with flush flags** (`SignalX`, `Signal2X`,
   `WaitX`): the host adds no wait of its own for them; nothing to take
   away. **Page-mapping copies** run at once (no idle), so `NO_HAZARD` saves
   nothing either.
6. **Shaders.** The console compiler's options (`aco_compile_options`) say
   nothing about float modes; the legacy products stay a question of data
   (`VICTORY_LEGACY_MUL=data`, card-time.md). Wave sizes measured nothing
   before (findings.md). Descriptor sizes and layouts were matched by the
   first two passes.

## What to test

- **Pipeline syncs** (`VICTORY_SYNC_CACHE_ONLY`, on). The barrier line now
  says "pipeline syncs per frame: N, of them M cache operations only, left
  out". Look for flicker or stale data in compute-driven effects (culling,
  lighting, particles) that `VICTORY_SYNC_CACHE_ONLY=0` does not show;
  `VICTORY_AB=<s>,VICTORY_SYNC_CACHE_ONLY` swaps it while playing.
- **Clamp batches** (`VICTORY_BATCH_PFP=1`, with `-Fast`). The same line
  counts the waits the batch was kept open across. Compare GPU busy and,
  in a diagnostics build, the clamp passes ("indirect commands bounded" on
  the line of waits for shader writes, 195 a frame in the last logs) with
  and without; look for objects that pop in a frame late or vanish.
- **GPU timing and dynamic resolution.** With 32-bit timestamp writes now
  real (fix 1), watch whether the title's resolution or quality scaling
  behaves differently from before (sharper or blurrier over time, or
  pulsing). `VICTORY_WRITE32_TIMESTAMPS=0` gives the old behaviour to
  compare.
- **Ray-traced lighting and the BVH builder** (`VICTORY_BVH_BUILDER=1`).
  Fix 2 only matters if the builder's allocations ever failed. Look for
  fewer null-pointer faults in the builder's stage.
- **Texture edges.** Samplers with the console's mirror-once border modes
  now mirror once instead of clamping. Look at decals and projected
  textures at their edges.

- **Sound.** Reverb in interiors and tunnels, and TV, radio and phone
  speakers in the world.
  - The log should now say "audio DSP convolution stream ...
    layout=Some(Blocks) blocks=Some((n, true, ~0)) what="convolved"" for each
    activation.
  - It should no longer log "not recognised".
  - `VICTORY_DSP_CONVOLUTION=dry` gives the unconvolved sound to compare.
  - `=0` gives the old silence.
  - Listen for overload or clicks. Stereo streams and fades changed too.
- **Suspend.** The once-per-session queue 0xb8 warning should be gone,
  replaced by "the title suspends a queue (SuspendX)". Check whether the
  title behaves differently at that point (it is the PLM suspend path).
  `VICTORY_QUEUE_SUSPEND=0` restores the old E_NOTIMPL to compare.
- **Masked waits.** Look for "a list waits for a memory value under a mask".
  If waits hang or the picture tears at the GPU's sync points, try
  `VICTORY_WAIT_MASK=0`.
- **Presentation and swap-chain textures.** Barriers to PRESENT no longer
  carry an invalid host bit. Look for fewer host debug-layer errors around
  present.
