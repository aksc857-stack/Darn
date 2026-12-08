# Ray tracing in this fork: what the title does and what has been built

Status, 2026-11-25, midday: **with `DARNER_BVH_BUILDER=1` rooms get their
indirect light** (runs light-10, light-11, n19), for some 40 ms more of the
card's time a frame (the dorm: 75 of 90 ms busy against 34 of 64). Off by
default. **`DARNER_AMBIENT=1`** puts an estimate of that light in its place
for next to nothing (below).

## On the card's ray-tracing hardware (`DARNER_HW_RT=1`, off)

In place of `DARNER_BVH_BUILDER=1`, on a card with DXR 1.1 (ported from
Leslie-d-a/VIctory-NVIDIA-HWRT 61e389e0 and 5f55bca8; original by dakisback2,
ecc49d5b and 72f8316a):

- the title's `XboxBvhBuilder.dll` is ours (`darner-hle` `xboxbvh.rs`): its
  calls become host DXR 1.1 bottom and top levels keyed by the console
  structure's address (`darner-gpu` `hwrt.rs`), with refits, a scratch pool,
  the instances' addresses remapped on the card, and eviction when the title
  frees the memory. The title's own builder programs do not run; with both
  switches set, the hardware path is kept and the builder is turned off.
- the translator lifts the traversal loops of the trace programs to
  `RayQuery` (`darner-shader` `emit/rayquery.rs`) where every value a loop
  leaves behind is accounted for. A loop that is not keeps the software walk
  below; a program whose lifted form is refused is translated again without
  lifting. The structure is bound as root SRV `t230..t241`.
- the light stand-ins (`DARNER_AMBIENT`, the reflection estimate) stand aside,
  as with the title's builder.
- the log has, per ray-tracing program, "ray queries lifted N of M ..., fell
  back: <reason>", and every 5 s "ray queries: lifted shaders N, partly N,
  fell back N (software)" and "hardware RT: BLAS live ...".

`DARNER_HW_RT_REFIT=0` builds dynamic bottom levels whole every time instead
of refitting them; `DARNER_HW_RT_WHY=1` (`=2`: more) logs why a loop is not
lifted. `DARNER_HW_RT_LIFT=0` (diagnostic, #3706) keeps all of the
hardware path's structure work (the HLE builder, bottom/top level builds and
refits, the instances' remap, the index/vertex copies) but lifts no loop, so
every ray takes the software walk's forced miss: a device removal that stays
with it is in the structure work, one that goes is in the lifted traversal
(read in `darner-shader` `emit/mod.rs` `hw_rt_lift`, in the shader-cache key
when set). On an RTX 4090 (house scene, 300 s): Series S 35 to 37 ms a frame
against 43 to 94 for the builder and the software walk, Series X 1440p 46
against 70.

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
   `crates/darner-shader/src/bvh.rs`; tests run the emitted DXIL on the GPU
   over 311 ray/node cases and compare with the reference bit for bit.
4. **The trace and shading programs translate** (59 of 64 trace programs, and
   the irradiance-cache shading program). This needed lane masks treated as
   plain numbers on some paths, and exact forms for programs written for
   64-lane waves running on a GPU with 32-lane waves.
5. **A safety rule on the host side.** The builder's stages run only while
   every builder pipeline the title has created has a host pipeline; otherwise
   none run (`DARNER_BVH_BUILDER=1` asks for it; `DARNER_BVH_QUARANTINE=1`
   also keeps the builder's stores out of title memory, for a first test). A
   partly working builder wrote garbage bounds into title memory and crashed
   the title.

## The structures (from dumps of the arenas, `DARNER_MEMORY_DUMP`)

- Header, 64 bytes: dword 0 the version 6 in the low half and marks in the high
  (0x8000 bottom level, 0x4 compacted, 0x2 rehydrated, 0x100 still packed),
  dword 1 the size in 64-byte nodes, 3 the number of elements, 4-9 the bounds,
  10 the offset of the box nodes, 12 the root's node pointer, 13 the offset of
  the elements, 14 the offset of the parent table (from the header; the static
  ones' index counts the leaves too, so it is negative).
- An instance is 128 bytes at the top level's offset 13: a 3x4 matrix in dwords
  0-11, id and mask, flags, the root pointer (bit 30 set for static ones), the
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
| `DARNER_BVH_BUILDER=1` | the builder's stages run |
| `DARNER_HW_RT=1` | the card's ray-tracing hardware in its place (above) |
| `DARNER_BVH_FENCES=0` | no fences around the builder's buffer atomics (beloooo's 72e748ea has them too) |
| `DARNER_BVH_SIZES_WAIT=1` | submissions that ask for structures' sizes are waited for (off: no help, slow) |
| `DARNER_BVH_BOUNDS=0` | the builder's accesses are not bounded |
| `DARNER_BVH_TRACE=1` | logs what sizes are asked, when they came, and the copies (diagnostics); every 600 frames a line "bvh trace summary" counts, for the whole run, the copies made while the size's place held another value and the copies that land on another |
| `DARNER_BVH_TRACE=1` | logs what sizes are asked, when they came, and the copies (diagnostics) |
| `DARNER_BVH_SIZE_ANSWER=0` | leaves compacted-size slots to the builder's own late store (on by default) |
| `DARNER_BVH_QUARANTINE=1` | nothing it stores comes back to title memory |
| `DARNER_RT_FAULT_MB` | the budget for pages taken by faults (1024 MiB) |
| `DARNER_RT_FAULT_KEEP=0` | keep the old, once-only count of 2048 faulted pages |
| `DARNER_MEMORY_CARD_MB` | the most of it on the card (4096) |
| `DARNER_MEMORY_OWNED=0` | the kernel is asked what was written in the arenas and the directory, as before (on: `memory.rs` tells its own writes) |
| `DARNER_MEMORY_DUMP=<folder>` | a file `go` there writes the arenas out (diagnostics) |
| `DARNER_UPLOAD_LOW=0`, `DARNER_LENT_HEAP=0` | lists' upload memory above 2^40, no view heap for lists without one, as before |

Every ten seconds the log has a line "title memory by address: ..." with pages,
dispatches, faults and what came.

## The title's denoisers and Ray Reconstruction (F1: PICTURE > RAY RECONSTRUCTION)

The title filters its ray-traced reflections (`sr_denoising`), sun and lamp
shadows (`shadowmask`) and GI (`indirect_diffuse_lighting`) itself. No setting
of the title leaves them out, but each has a path that does
(`darner_game::KnownBuild`):

| Group | Effect | Path | Code |
| --- | --- | --- | --- |
| `denoiser_filters` | Reflections, spatial filter | the settings loader writes 0 to the spatial-filter bool: `TemporalResolveOpaque` in place of `SpatialFilter_Std`, `SpatialFilter` and `TemporalResolve2` | `0x15eb674` |
| `denoiser_filters` | Reflections, blur | the profile's blur count is 0: no `BilateralBlur`, no `UpdateHistory` | `0x1eed726` |
| `denoiser_filters` | Shadows | the mask's denoise stage (passes 12 to 21, in place) is not called; the lighting reads the traced checkerboard mask | `0x1428187`, `0x14281d4` |
| `reflection_history_bypass` | Reflections, history | The reflection resolve uses its camera-cut path. The history lengths stay at the title's values: they also set the period of the per-pixel ray sample sequence | `0x22af09` |
| `probe_history_bypass` | GI, history | The probe resolve uses its camera-cut path and one-frame history | `0x22a3e9` |

On a supported title build, an RR launch selects the reflection camera-cut path and keeps probe GI history. The title skips the separate reflection filters and the shadow denoiser. These settings also apply during SR fallback. An SR launch keeps the title denoisers. Set `DARNER_TITLE_DENOISERS=1` to keep them with RR. Set `DARNER_TITLE_DENOISERS=0` to bypass all listed filters and histories for diagnostics.

With RR on a supported title build, the opaque reflections take this route by default (`DARNER_RR_FULL_GRID`, `DARNER_RR_OPAQUE_SSR` and `DARNER_RR_OWN_RAYS` in [DLSS](dlss.md#switches)):

1. The title traces at the DLSS input size, without opaque screen-space tracing (title patches `rr_full_grid`, `rr_opaque_no_ssr`).
2. Every reflective pixel that the title traces at all traces its own ray in every frame. `tiled_lighting:CS_GenerateMaterialMasks` (f0c91b4d2578f5bf) sets stencil bit 2 where `saturate(a·roughness + b)` (constants at bytes 0x100..0x10c of the frame constants), or a view term, is above an interleaved gradient noise of pixel and frame; `CS_RayPrePass_Opaque` gives such a pixel no ray, and `PS_TiledUpscale` fills it from traced neighbours. On the bench floor the title traces every pixel at roughness 0.2 and none at 0.4. The route keeps the bit only where the term is 1 ([`REFLECTION_DITHER_TESTS`](../crates/darner-shader/src/emit/mod.rs)). A tile with no pixel left to trace is not listed by `CS_Tiling_Generate_Opaque`; there the reflection target keeps the screen-probe term of `CS_ScreenProbes_TemporalResolve_ReflectiveCaustics`. In a listed tile the opaque resolve skips a pixel with the bit (`CS_TemporalResolveOpaque` 0x02fc) or with hit distance 0 (0x0334), so that pixel keeps the screen-probe term too. A rough patch in the bench floor view mixes both kinds of pixel (0.185 against 4.1 for the raw samples), and its traced pixels give RR 349 specks per million with the raw sample. With `DARNER_RR_LIMIT_BLEND=1` the opaque resolve stores `(1 - t)·raw + t·P` at a traced pixel: `t` is the masks term of that pixel, with `a` and `b` chosen by bit 3 of the stencil the masks pass reads, and `P` the current screen-probe term. `CS_FinalGather` (2dc364df5d3278b8, 940c2635dc1312f4) samples that term only where stencil bit 2 is set and stores 0 elsewhere (0x1ff4, 0x2cd4); the switch lowers that test to false. In the bench floor view the stored value per roughness bin follows the term: at roughness 0.30 to 0.35 raw 3.60, `P` 0.137, stored 1.43 (`t` 0.63); the polished floor (roughness below 0.2) stores the raw sample, and the specks at rest go from 59 per million to 0. `DARNER_RR_ROUGH_RAYS=1` sets the bit for no pixel: 0 specks, at 11 to 20 ms of GPU time a frame in the bench room (hit shading 18.6 to 27.6 ms against 6.3 to 7.7 ms). The route also keeps every ray of the title's budget cull (`CS_RayBudgeting_Cull_RayBinning` 0x0a4c).
3. The two random numbers of each ray are a PCG3D hash of pixel, frame and try, in place of the title's 128x128x8 table (`CS_RayPrePass_Opaque` 0x1ab8).
4. The opaque resolve stores the raw radiance of the pixel's own ray in RR Color Input ([`reflection_color.rs`](../crates/darner-shader/src/emit/lower/reflection_color.rs)).
5. RR receives the hit distance of that ray and specular motion vectors made from it.
6. The water chain takes the same route. `CS_RayPrePass_Water_SSR` (11276d0c8bbe180a) hashes its two numbers from the table word, its index, the thread and the frame: on a 32-lane host it is translated from the folded program, whose offsets are not the console's. `CS_TemporalResolveWater` (441c0b3940ddfa2d) stores the sample of the pixel's own ray (table dword 72) where its ray word (dword 40) is not -1. The title's resolve takes the ray word's bits 24 and 25 as the traced pixel of a 2x2 block, which the prepass leaves 0 on the full grid, so it fills three of four pixels from a random texel within 1.5 texels. On the water-deck walk the water's output error is 0.0215, 0.0244 and 0.0102 (moving, follow turn, rest), against 0.0248, 0.0369 and 0.0135 with the title's numbers and resolve, and 0.0332, 0.0323 and 0.0337 with stock SR.
7. The glass chain stores the same way. `CS_TemporalResolveAlpha` (1069ceb574bc92ca) has the water resolve's table layout. The store takes the current sample of each pixel that has a ray word. The budget cull runs once for each layer (s6: 0 opaque, 1 glass, 2 water), and the route keeps every opaque and glass ray. With the title's cull at a window that reflects a tree at 2 m (porch of the stilt house, deck save), the title traces one glass ray for four pixels and the other three hold a copy of its sample, which shows as steps in a camera pan. Output error at that pane, median (p90), at rest and in a pan (best common shift of the pane): 0.0019 and 0.033 (0.25) with every glass ray traced, 0.0060 and 0.044 (0.37) with the title's cull, 0.0103 and 0.024 (0.12) with stock SR. Every glass ray makes the frame at that view 45.5 ms long against 41.1 ms with the title's cull (RTX 5070 Ti).

On the bench floor, RR Color Input correlates with its neighbour at most 0.033 (1 to 4 px); with the ratio store below, 0.55. Measured at rest against the title's dither in the same run, the floor input is 1.10, 1.26 and 1.66 times brighter at roughness 0.25-0.30, 0.30-0.35 and 0.35-0.40: there the upscale's fill gives 0.76 to 0.54 of the own-ray mean. Against stock SR (title denoisers on), the floor is 3.6 times brighter at rest. Glass keeps the title's prepass and ray numbers. The specular motion vectors hold camera motion only.

With `DARNER_RR_OWN_RAYS=0`, the opaque resolve stores the current reflection sample of each pixel it writes, scaled by `(1 + s·Y(T)) / (1 + s·Y(x))`. `T` is the value the resolve computed for that pixel, `s` its own compression scale, `Y` its luma. The resolve averages `x / (1 + s·Y(x))` over its neighbourhood, so the scaled samples keep the resolve's expected energy and each pixel keeps its own sample. Pixels outside the resolve's tile and material coverage keep the probe caustics in the shared target. `DARNER_DIAG_RR_RAW_REFLECTION=1` stores the unscaled sample; `DARNER_DIAG_RR_TITLE_RESOLVE=1` keeps the resolve's own value.

RR receives specular motion vectors for the opaque reflections ([`specular_motion.rs`](../crates/darner-gpu/src/streamline/rr/specular_motion.rs)). They come from the title's ray distance in the reflection tile (`x` of the R16G16F hit texture). On the full grid, each pixel takes the distance of the ray whose sample it shows: its own or the one it borrows. The title's `-1` (a ray that left the scene) becomes the far value 65504. NVIDIA's RTXPT sample tags specular motion vectors and disables its hit-distance path with the code comment `// it's buggy` (`Rtxpt/Sample.cpp:3740`, tag v.1.9.0, commit 303b408a); the reasons are in [DLSS](dlss.md#switches). `DARNER_RR_HIT_DISTANCE=1` tags the distance itself.

Measured with DLSS SR on an RTX 5070 Ti (4K output, DLSS Performance), with
`DARNER_TITLE_DENOISERS=0` and `DARNER_TITLE_DENOISERS=1`:

- Night parking lot, static view: the change between captures 500 ms apart
  in the bush shadow on a pillar goes from 1.81 to 4.01 (0 to 255); the
  shadow is sharp and grainy where it was a soft blur. With RR the same
  shadow goes from 1.61 to 2.29 and keeps more of the leaf shapes than the
  title's denoise gives.
- House window by day: the reflection loses the blocks of the spatial filter.
- Police cutscene, cafe: the window and the notice board behind glass are
  dark panels with the denoisers and show what is behind them without
  (`TemporalResolve1_Alpha` does not translate and its draws are dropped;
  `TemporalResolveAlpha` takes its place).
- No pass left out is among the 60 most costly pipelines
  (`DARNER_CARD_METER_PIPELINES=1`, 0.06 ms a frame each at most); the card's
  time a frame (24.5 to 29.2 ms) and the frame rate do not change beyond
  run-to-run spread.

## Known gaps

- Dynamic structures overlap each other (8 of 65 good in run light-10, 48 of
  275 in light-15). Part of the cause, run light-11's trace (`DARNER_BVH_TRACE=1`): the title asks for a new
  structure's compacted size, reads it one or two frames later without looking
  whether it is there, takes memory of that size and has the structure copied
  into it. Our submissions land up to two frames late; the title read what the
  slot held before, another structure's size, and the copy wrote over the
  neighbours. Waiting for a submission that asks (`DARNER_BVH_SIZES_WAIT=1`)
  did not mend it and costs some 20 ms a frame (light-15): the title asks in
  every frame, and what it read was as old as before. Open. With
  `DARNER_THIN` the title's submit calls return at once
  (`DARNER_ASYNC_SUBMIT`) and the title runs up to a frame ahead of our
  submitting thread, so a wait there comes after the title has read the slot;
  the slot is reused by the next frame's asking, and the title reads it in
  the same frame. Holding the title at its present did not change it;
  holding its submit of the asking list until the size had landed gave up
  (30-150 ms): the asking submission is not sent while the title is held,
  and it runs behind the frame before on the one host queue (runs of
  2026-11-28, RTX 5080, the summary line of `DARNER_BVH_TRACE`: hundreds of
  copies landing on others right after loading and at cutscene changes, next
  to none in a steady scene).
- Dynamic structures could overlap each other (8 of 65 good in run light-10,
  48 of 275 in light-15): the title asks for a new structure's compacted
  size, reads it one or two frames later without looking whether it is there,
  takes memory of that size and has the structure copied into it. Our
  submissions land late, so it could read another structure's size. With
  `DARNER_BVH_SIZE_ANSWER` (on unless `0`), the builder's prebuild and
  batched-build methods are watched and its own maximum size for those inputs
  is in the slot when the title reads it. A slot that holds such an answer
  keeps it against the builder's late store until the title asks for another
  kind of information there. Waiting for a submission that asks
  (`DARNER_BVH_SIZES_WAIT=1`) did not mend it and cost some 20 ms a frame
  (light-15).
- What a structure that was written over says of its size sent the builder's
  copy of it through gigabytes of other structures; bounded now
  (`DARNER_BVH_BOUNDS`). Pages touched that are not there: 2,500 a frame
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
  dropped). Pages taken by faults are now kept under a byte budget: the oldest
  that no structure owns and no shader has looked at lately go back first, so
  later faults can still be mapped.
- Not publicly documented, and assumed: the instruction's rounding, the order
  of two boxes entered at the same distance, and the result for a ray exactly
  through an edge.

## Without rays: the stand-in (`crates/darner-gpu/src/ambient.rs`)

Without structures every ray misses. The title's program that resolves the
diffuse light of its screen probes (`CS_ScreenProbes_TemporalResolve_*`, list
184 of a frame) then leaves the sky's light outdoors, nothing indoors, and in
blocks of tiles what the probes' memory held. `DARNER_AMBIENT=<share>` raises
it to an estimate right after that program: the title keeps, for its own screen
traces, the light visible surfaces send out (`CS_CacheScreenSpaceRadiance`,
1280x720, the frame before); its mean in 64x36 cells is gathered at 160x90
points, each cell weighted by the share of the surroundings it covers, as a
directional value; each pixel takes it between the points by depth, with its
normal and a shade in creases. So level and tint follow the hour, the room and
its lamps. What the program left counts up to four times the estimate.

Where it can be put, and the crease shade, are beloooo's (VIctory-Belobug-AMD
06031237, 4f45ab88, cd9f78ce); `DARNER_AMBIENT=constant:<level>` is that
fork's constant.

| variable | does |
|---|---|
| `DARNER_AMBIENT=<share>` | the estimate, 1 all of it (unset: the title's own) |
| `DARNER_AMBIENT=constant:<level>` | the same light everywhere |
| `DARNER_AMBIENT_SHADE=<strength>,<metres>` | the creases (1,0.6) |
| `DARNER_AMBIENT_AIR=<multiple>` | what the air scatters is bounded by a multiple of the light around (off: the brown veil in the day room stays with it, light-14) |

It is off while the builder runs.

## Where to look

- `crates/darner-shader/src/bvh.rs`: the reference for the node test.
- `crates/darner-shader/src/emit/lower.rs`: the lowering of the two
  instructions and of memory by address (`Lower::memory`).
- `crates/darner-shader/src/resource.rs`: address tracking for descriptors
  and raw addresses.
- `crates/darner-gpu/src/pipeline.rs`, `draw.rs`: the builder rule and the
  host side of root views and title memory.
