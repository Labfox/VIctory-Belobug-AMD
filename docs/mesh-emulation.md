# Mesh shaders on GPUs without them (research, 2026-11-26)

The title draws its world with mesh shaders. A PC GPU without them (AMD before
RDNA 2, NVIDIA before Turing, and on Linux any AMD GPU before GFX10.3) gets no
mesh pipeline, so every world draw is dropped. This note is the research for
emulating them; steps 1 and 2 are built (see Progress).

## Why it matters

- **The world is mesh draws.** The translator turns 8,765 of the title's
  programs into mesh shaders (README-fxceless: "World: mesh 8,765 of 8,765,
  vertex/pixel 12,550 of 12,592, compute 2,579 of 2,637"). A captured gameplay
  frame has 3,523 indirect mesh draws against 338 indirect draws and 948
  dispatches (`crates/victory-gpu/src/draw.rs`, the comment on
  `INDIRECT_BATCH`).
- **The hardware it would open:** the Vega iGPU of a Ryzen 5600G (the PC
  this was found on), all of GCN, RDNA 1 (RX 5000), NVIDIA Pascal (GTX 10).
- **What happens there today.** vkd3d-proton reports `MeshShaderTier`
  not supported (RADV's `radv_taskmesh_enabled` needs NGG and GFX10.3), the
  runtime refuses mesh pipelines (`Host::mesh_shaders`), and the draws drop.
  Building one anyway reached RADV and ended the process (fixed in 8911686).
- **Measured on the Vega** (`victory translate shaders.rpf --pipelines`,
  GE-Proton11-14, Mesa 26.3.1): all 8,765 mesh programs are refused ("the
  device has no mesh shaders"); 4,870 pixel shaders' pipelines are refused
  ("Invalid parameter" from `CreateGraphicsPipelineState`); 195 programs do
  not translate (geometry stages, as on every GPU). Compute: 2,682 of 2,682.
- **The 4,870 are barycentrics.** Every one of them reads `SV_Barycentrics`
  (and sets the "requires barycentrics" feature flag); none of the 7,186 that
  are made does. RADV enables `VK_KHR_fragment_shader_barycentric` from
  GFX10.3 only (`radv_physical_device.c:722`). They are the world's material
  and G-buffer shaders (`PS_DeferredTextured` 602, `PS_MirrorReflectionDeferredTextured`
  587, `PS_Textured` 350, `PS_AlphaPrepass` 279, ...): the pixel shaders of the
  mesh draws.

## Progress (2026-11-27)

- **Step 1 built** (`lower::with_mesh_as_compute`): 8,765 of 8,765 mesh programs
  translate as compute and make compute pipelines on the Vega
  (`VICTORY_MESH_AS_COMPUTE=only victory translate shaders.rpf --pipelines`).
- **Step 2 built** (`emit::mesh_pull_vs`, `lower::with_pulled_pixel`): with the
  pixel shaders in their pulled form, 12,056 of 12,056 make graphics pipelines
  behind a pull vertex shader on the Vega, the 4,870 barycentric ones included
  (`VICTORY_MESH_AS_COMPUTE=pulled`, each pixel shader behind a pull shader
  whose mesh program writes all it reads: `emit::pull_vs_for_ps`).
- **Step 3 (the runtime) not started**: the game still drops its mesh draws.
  The shader cache will carry the compute form's layout (`MeshForm::to_words`).

## Prior art

- **vkd3d-proton** requires `VK_EXT_mesh_shader` and has no fallback. It does
  emulate D3D12 work graphs with plain compute shaders, and reports that as up
  to 3x faster than some drivers' native support: compute emulation of a
  pipeline stage is a known and workable approach there.
  ([CHANGELOG](https://github.com/HansKristian-Work/vkd3d-proton/blob/master/CHANGELOG.md),
  [Phoronix on work graphs](https://www.phoronix.com/news/VKD3D-Proton-Work-Graphs))
- **RADV** builds mesh shaders on NGG and enables them from GFX10.3 only
  ([radv: VK_EXT_mesh_shader, MR 18367](https://gitlab.freedesktop.org/mesa/mesa/-/merge_requests/18367),
  [MR 13580](https://gitlab.freedesktop.org/mesa/mesa/-/merge_requests/13580)).
  No GFX9 path exists or is planned.
- **Alan Wake 2** has a vertex-shader fallback of its own for GPUs without mesh
  shaders, at a large cost (RX 5700 XT, GTX 1080 Ti)
  ([TechPowerUp](https://techpowerup.com/315149/psa-alan-wake-ii-runs-on-older-gpus-mesh-shaders-not-required),
  [Tom's Hardware](https://www.tomshardware.com/news/alan-wake-2-requires-mesh-shaders-excluding-most-older-gpus)).
  That is a title's own alternative geometry path, which this title does not have.
- **MoltenVK** emulates geometry and tessellation stages with compute on Metal
  (mentioned in [VKD3D-Proton-MacOS #17](https://github.com/metalsharp/VKD3D-Proton-MacOS/pull/17)).

No layer emulates mesh shaders in general. The approach below needs what only
the translator knows: the console's mesh contract.

## The console's mesh contract (what the translator already relies on)

From `crates/victory-shader/src/native.rs` (`MeshIo`) and
`crates/victory-shader/src/emit/lower.rs`:

- A mesh program runs as one NGG stage: **lane n of the group exports vertex n
  and primitive n** (`exp pos`, `exp param`, `exp prim`). Groups are numbered in
  x only. There is no task (amplification) stage; `DispatchMeshX`'s payload is
  unused.
- Limits: up to 128 lanes, 256 vertices, 256 primitives; triangles only
  (`mesh_prologue` refuses anything else).
- Output counts are always the declared maxima (`setMeshOutputCounts`). Every
  primitive starts culled and lane n overwrites primitive n when it exports.
- A primitive is one dword: three 10-bit vertex indices (9 bits read) and the
  sign bit for a null primitive (`emitIndices`, `lower.rs:13140-13175`).
- Vertex outputs are dwords per signature element and column
  (`storeVertexOutput`); per-primitive outputs (`param` bit 7, `PSG1` rows)
  likewise (`storePrimitiveOutput`).
- The translation emits all of it through **four DXIL ops**: `setMeshOutputCounts`
  (`lower.rs:5321`), `emitIndices` (`:5342`, `:13173`), `storeVertexOutput` and
  `storePrimitiveOutput` (`:13066`).

## Proposed design: a compute pass, then a draw that pulls

### 1. The mesh program as a compute shader (translator)

A second form of each mesh program, `cs_6_6`, with the same thread group,
LDS, wave operations and bindings (the translator already emits compute; the
mesh program's lane model is a compute group's). Its four mesh ops become UAV
stores into a buffer laid out per group `g`:

```
group g:  vertices[max_vertices][vertex_dwords]   (storeVertexOutput)
          prim_attrs[max_primitives][prim_dwords]  (storePrimitiveOutput)
          prims[max_primitives]                    (emitIndices: the console's dword, culled = sign bit)
```

The layout is fixed per program, set at translation time and handed to the
runtime with the shader (`HostShader`). `setMeshOutputCounts` disappears (the
counts are the maxima). The "start culled" prologue becomes a store of the
null-primitive dword.

### 2. A pull vertex shader (translator, generated per mesh signature)

A non-indexed draw of `groups × max_primitives × 3` vertices. Vertex `k`:
`p = k / 3`, `corner = k % 3`, `g = p / max_primitives`, `lp = p % max_primitives`.
It reads `prims[g][lp]`; a null primitive gets a NaN position (culled before
rasterisation). Otherwise it reads `vertices[g][index(corner)]` and writes the
mesh program's own output signature, so the title's **pixel shader links as it
is**.

Per-primitive outputs become `nointerpolation` vertex outputs written with the
same value by all three corners. Because every triangle has its own three
vertex invocations, there is no provoking-vertex question. The pixel shader's
`PSG1` inputs move into its input signature as constant-interpolated rows: one
more variant of the pixel shader's translation, keyed on "pulled".

Barycentrics come with it: the same three invocations per triangle write
`(1,0,0)`, `(0,1,0)` and `(0,0,1)` as two extra outputs (one perspective-
interpolated, one `noperspective`), and the pulled pixel shader variant reads
those instead of `SV_Barycentrics`. Without barycentrics in the driver this is
what makes the world's pixel shaders usable at all; it costs two outputs.
(Indexed vertex-shader draws share vertices between triangles and cannot do
this without being expanded; the world's barycentric shaders are mesh ones.)

Order: primitives come out group-major and in primitive order within a group,
which is the order the console rasterises a mesh dispatch in. Blending and
depth-equal passes stay right.

### 3. The runtime

- `draw.rs::dispatch_mesh` (direct): `Dispatch(x, 1, 1)` with the compute form,
  a UAV barrier, then `DrawInstanced(x × max_primitives × 3, 1, 0, 0)` with the
  pull VS and the title's PS.
- Indirect mesh records (argument kind 10, 12 bytes): the argument clamp
  (`indirect.rs`) already rewrites each record on the GPU. It would write two
  records per mesh one: a `Dispatch` and a `DrawInstanced` with the vertex
  count computed from the group count. Both are executed with `ExecuteIndirect`,
  a UAV barrier between.
- Output memory: a ring of buffers. One dispatch of 1,000 groups × 128 vertices
  × 64 dwords is 32 MB. First version: one buffer per mesh draw, reused after
  the draw, with compute → barrier → draw serialised.
- Pipelines: the pull VS + PS pipeline is an ordinary graphics pipeline, built
  in the same worker pool as now. The compute form is a compute pipeline.

### Cost (to be measured)

Each mesh draw becomes a dispatch, a barrier and a draw. The vertex shader runs
three times per primitive slot (no vertex reuse, and unused slots are culled
triangles). Memory traffic is a write and a read of every vertex. On a Vega
iGPU this will be slow; it also opens RDNA 1 and Pascal, where it may be
usable. First optimisation once it is correct: run the compute passes of
consecutive mesh draws together and their draws after one barrier, where the
ring has room.

## What to verify first

1. The existing mesh tests as acceptance on the Vega, emulated:
   `translated_mesh_shaders_draw_as_pc_ones`, `edge_flagged_triangles_draw_as_unflagged_ones`,
   `quad_neighbours_at_a_triangles_edge_are_read` (all skip there today).
2. How many of the title's mesh programs have per-primitive outputs, LDS, or
   cross-lane code (the compute form keeps them all; the count says how much
   of the pulled PS variant is needed).
3. Group counts of real indirect mesh draws, for the ring's size.

## Open questions

- `SV_ViewportArrayIndex` / `SV_RenderTargetArrayIndex` as per-primitive
  outputs: from a vertex shader they need VPAndRTArrayIndexFromAnyShaderFeedingRasterizer
  (RADV has `shaderOutputViewportIndex` / `shaderOutputLayer` on GFX9).
  Whether the title exports them is not known yet.
- Clip and cull distances (`clip_cntl`): a vertex shader writes them as the mesh
  shader does.
- Indirect records whose group count is past 65,535: cut today, the same then.
