# RTXPT v2 Master Mental Model — Complete GTA VI (RAGE) ↔ Darner ↔ NVIDIA RTXPT v1.9.0 Reference

> **Purpose:** Complete architectural & reverse-engineering reference so any session or post-compaction turn has a 100% accurate mental model of the entire system **without re-grepping code or repeating old mistakes**.
> Keep this file synchronized whenever a structural bridge layer or decompiled shader truth changes.
> See also: [`RTXPT_V2_LEDGER.md`](RTXPT_V2_LEDGER.md) for current task status and open root causes.

---

## 0. Core Mental Model (One-Paragraph Summary)

GTA VI runs its full Xbox Series X engine inside Darner (`game_scarlett_master.exe` → `darner-gpu`). We intercept GTA VI **after** it builds its raster primary G-buffer (`GBuffer0..5`, `Depth`, `Motion`, `Water`, `Glass`), its `SceneBVH` TLAS/BLASes, its 116-byte `t_RageRouting` hit table, and its sky/sun/cloud/512B-local/92B-LOD light tables — and **before** GTA VI runs DLSS upscaling, tonemapping, and HUD. Inside `dlss.rs` (when `rtxpt_v2::is_enabled()`), we execute **100% unmodified upstream NVIDIA RTXPT v1.9.0** (`RTXPT-v2/`) + optional **NVIDIA RTXDI ReSTIR DI/GI/PT** (`RTXPT/`) via our thin Donut bridge headers (`crates/darner-gpu/shaders/rtxpt-v2/`), render directly in GTA VI's pre-exposed HDR space (`pre_exp = 1 / inv_pre_exp`), feed RTXPT's official `PrepareDLSSRRGuides` straight to **NGX DLSS Ray Reconstruction**, and write the denoised 4K HDR output back into GTA VI's native post-FX/tonemap/HUD pipeline.

**Therefore:** Whenever an artifact appears, it is almost NEVER a bug inside NVIDIA RTXPT itself — it is a mismatch in one of the **5 bridge layers** between GTA VI (RAGE) and RTXPT:
1. **Layer A — Secondary-Ray Hit Reconstruction** (`t_RageRouting` 116B + `RageGeometry.hlsli` + `hooks.rs` `0x4EE0570` / `0x6A87C0` + `material_sidecar`).
2. **Layer B — Primary-Surface Material & Skin SSS Bridge** (`GBuffer0..5` → `RageMaterial.hlsli` → `StandardBSDF.hlsli` + Skin SSS pass).
3. **Layer C — Lighting, Sky, Clouds, Exposure & Distant Handoff** (`frame_inputs.rs`, `rage_decode.rs`, `RageLighting.hlsli`, `V2SkyHandoff.hlsl`, `mod.rs` RAGE skip list).
4. **Layer D — Denoiser / Post-FX Contract** (`PrepareDLSSRRGuides`, `dlss.rs`, `V2SyncNativeHdrCS`, `V2WaterReflCS`, glass smudge/transmittance).
5. **Layer E — Hardware Execution & Performance** (`omm_baker.rs`, `host.rs` queue sync, `execute.rs` 4-ring persistent descriptors, `rt.rs` targeted barriers).

---

## 1. End-to-End Frame Graph (Exact Execution Order)

```
[GTA VI CPU / Title Recording Threads]
  ├── hooks.rs: 0x4EE0570 (rt_build_hit_record) & 0x6A87C0 (rt_patch_ped_hit_record)
  │     └── Populates `material_sidecar` (32B/routeIdx: bump/spec/emissive/tint/CBV-tint)
  ├── hooks.rs: 0x22C3E0 / 0x6A8870 / 0x3261FD0 / 0x3266DC3 (Surgical PT-only HD LOD0 for Peds, MLO Composites & Nearby Vehicles; 100% vanilla Stock Tier-2 config & `s.omm_override` isolation when `Mode::Off`)
  └── Title submits Compute + Graphics command lists to Darner Host (`host.rs`)

[Darner GPU Command Interception (`draw.rs`, `rt.rs`, `mod.rs`)]
  ├── COMPUTE queue:
  │     ├── `rt.rs`: Builds/updates BLASes + `SceneBVH` TLAS (substituting baked DXR 1.2 OMM BLASes via `Structure::omm_override`)
  │     ├── `draw.rs::capture_rtxpt_v2`:
  │     │     ├── `559d9f01` / `002e93a6` (*scene): captures `Extra3 (+0x0FA0)`, `Extra4 (+0x13C0)`, `GBuffer5 (+0x0DA0)`, and 4 static Hair LUTs (`+0x0960/+0x09C0/+0x0D60/+0x0760` via `texevents::lookup`)
  │     │     ├── `93cbd0fb` (`roots[0]+4*32`): captures live GPU `inv_pre_exposure`
  │     │     ├── `06bb6e72` / `b48d48f8`: captures live HDR Sky Cubemap (`t_RageSkyA`, stored at 1/8 SI -> `* 8.0`)
  │     │     ├── `2561af95`: captures sun (`s48`/`s61`), cloud shadow map (`172*32`) + projection matrix (`roots[1]+15*32 +528`), 512B local lights, 16B colors, 136B shadow table
  │     │     └── `rtxpt_v2::mod.rs` (`DECOMM_COMPUTE_REDUNDANT`): SKIPS redundant RAGE GI, SSAO, irradiance cache, 31 RT shadow raytracers, 12 sun-CSM shadow-mask compute passes, SSR/voxel/planar mirror resolves!
  │     └── `host.rs::submit`: publishes per-list `RtxptV2ListBindings` strictly in GPU submission order!
  │
  └── GRAPHICS queue:
        ├── GTA VI renders primary raster G-Buffer (`GBuffer0..5`, `Depth`, `Motion`), `WaterSurface`, `GlassLayer`, `GlassTrans`
        ├── `draw.rs` (`DECOMM_GRAPHICS_MIRROR` / `DECOMM_GRAPHICS_DEAD_PASS`): skips redundant planar mirror draws & dead deferred passes
        ├── `draw.rs` (`441c0b3940ddfa2d`): replaces RAGE water reflection resolve with `execute::execute_water_reflections` (`V2WaterReflCS`)
        ├── `draw.rs` (`00fae01469d3945d`): injects RTXPT SI luminance into 1x1 `t_AvgLuminance` (when active) or probes Stock `t_AvgLuminance` (when Stock)
        └── `dlss.rs` (at upscale point, BEFORE tonemapping & HUD):
              ├── `host.rs::submit` applies `RtxptV2SubmitPatch` (binds submit-ordered TLAS/routing/attrs/positions/shadow_cards/studio_ped_mat/sky/exposure/cloud_shadow)
              ├── `host.rs`: `rtxpt_graphics_submit` synchronizes `GRAPHICS` after prior `COMPUTE` TLAS/routing and records `rtxpt_graphics_fence` so next frame `COMPUTE` waits before overwriting TLAS!
              └── `rtxpt_v2::execute::execute_frame`:
                    0. Live DXIL Hot-Reload check (polls `<shader_dir>/reload.stamp` every 30 frames)
                    1. `omm_baker::bake_pending` (if pending; 0 work steady-state once converged!)
                    2. `lights_baker` (EnvMap quadtree amortized + NEE-AT local light sampling / feedback)
                    3. `PrimaryVBuffer` (`BuildLayers` in G-buffer mode → populates `DenoisingLayer[0]` via `RageMaterial.hlsli`)
                    4. Mode dispatch:
                         - **NEE-AT / UltraPerf / Balanced (`restir=Off`):** `SharcTrain` → `SharcResolve` → `PathTracerFill` (1 spp / 3/4 / 1/2 Sobol)
                         - **ReSTIR DI+GI (`restir=Both`):** `RtxdiPass` (Presample → DI Initial/Temp/Spat → GI Temp/Spat → FusedDIGIFinal) + `Fill`
                         - **ReSTIR PT (`restir=Pt`):** `RtxdiPass` (DI + PT Initial → WaveMatch Duplication → PT Temporal → PT Spatial → PT Final)
                         - **Reference (`Mode::Reference`):** `PathTracerReference` (unbiased multi-spp burst) → `V2RefAccumCS`
                    5. `DenoiseSpecHitT` (2-pass ping-pong)
                    6. `PrepareDLSSRRGuides` (unmodified upstream RTXPT → outputs `output_color`, `rr_diffuse_albedo`, `rr_spec_albedo`, `rr_normals_and_roughness`, `rr_spec_motion_vectors`, `specular_hitt`)
                    7. `V2SkyHandoffCS` (shades distant beyond-BVH opaque pixels `hwDepth > 0 && ptDepth == 0` directly from live sun/cloud shadow + `t_EnvMap` + Beer-Lambert horizon fog, composites underwater seabed + Beer-Lambert coastal scattering, and hands off sky cleanly with zero stale-buffer ghosting)
                    8. `V2SyncNativeHdrCS` (computes SI luminance histogram & syncs HDR target)
                    9. **Direct NGX DLSS Ray Reconstruction** (`dlss.rs`) → 4K HDR → GTA VI Tonemapping & HUD!
```

---

## 2. Exact D3D12 Descriptor & Binding Map (`root_sig.rs` + `Bindings/SceneBindings.hlsli`)

4-ring persistent descriptor slices inside GTA VI's live shader-visible `HostHeap` (`RING_SLOTS = 4`, `TOTAL_FRAME_DESCRIPTORS` contiguous slots per ring). Global root signature uses `D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` so all rays can index `ResourceDescriptorHeap[slot]` directly for bindless RAGE textures/VBs/IBs.

### Root Parameters (Global RS)
| RP | Register | Contents |
| :--- | :--- | :--- |
| `0` | `b0` | `SampleConstants` (1456 B CBV) |
| `1` | `b1` | `SampleMiniConstants` (16 root 32-bit constants) |
| `2` | `t0..t42` | Main SRV table (43 descriptors) |
| `3` | `u0..u8` | Output UAVs (`output_color`, `throughput`, `motion_vectors`, `depth`, `specular_hitt`, `scratch_float1`) |
| `4` | `u20..u21` | NEE-AT Light feedback UAVs |
| `5` | `u40..u45` | `DenoisingLayers` header (`Texture2DArray` 4 slices), buffer, `stable_radiance`, RTXDI `SurfaceData` |
| `6` | `u51..u54` | Debug UAVs |
| `7` | `u60..u65` | `u60/u61` ReSTIR GI, `u62` `u_ProbeBuffer` (256B), `u63` `u_WaterReflRgb9e5`, `u64` `u_WaterHitTOut`, `u65` `u_NativeHdrSync` |
| `8` | `u70..u76` | DLSS-RR Guides (`rr_diffuse_albedo`, `rr_spec_albedo`, `rr_normals_and_roughness`, `rr_spec_motion_vectors`) |
| `9` | `u126` | `u_DebugOut` |
| `10` | `b6` | Extra CBV |
| `11` | `t49..t55` | Unified Stage-2 live GPU material tables (`MAT_TABLES_COUNT = 7`; RTXDI RS param 16) |

### SRV Table (`t0..t42`, plus `t43..t48` G-buffer mirror in RTXDI RS)
| Slot | HLSL Name | Source / Format |
| :--- | :--- | :--- |
| `t0` | `SceneBVH` | Live camera-relative TLAS (`submit_patch` when live) |
| `t1` | `t_RageRouting` | 116-byte per-geometry RT hit records (`submit_patch`) |
| `t2` | `t_RageInstances` | 64-byte DXR instance descriptors (`submit_patch`) |
| `t3` | `t_RageAttributes` | Per-instance RT attributes (`submit_patch`) |
| `t4` | `t_ViewShifts` | Per-heap-slot byte-offset shifts for bindless VB/IB reads |
| `t5` | `t_RtPositionsPool` | Sparse pool holding vertex positions for every live BLAS (`submit_patch`) |
| `t6` | `t_RageShadowCards` | Shadow cards buffer (`submit_patch`) |
| `t7` | `t_RtInstanceOffsets` | Per-instance offset table into `t_RtPositionsPool` (`submit_patch`) |
| `t8` | `t_RageMaterialSidecar` | 32B/routeIdx CPU-hooked PBR sidecar (`0x4EE0570` / `0x6A87C0`, dirty-chunk synced to VRAM) |
| `t9` | `t_StudioPedMat` | Studio ped material buffer (`submit_patch`) |
| `t10` | `t_EnvMap` / Sky | Live GTA VI HDR sky cubemap `t_RageSkyA` (`* 8.0 * pre_exp`) |
| `t11..t19` | Lights / NEE-AT | `PolymorphicLightInfo`, `PolymorphicLightInfoEx`, env importance map, local light sampling buffers |
| `t20` | `t_RageAlbedo` | `GBuffer0` (sRGB `R8G8B8A8_UNORM_SRGB` — base albedo, porosity already baked in!) |
| `t21` / `t43` | `t_RageNormals` | `GBuffer1` (R = smoothness `1 - rough1`, GBA = Oct24 world normal / strand normal) |
| `t22` / `t44` | `t_RageSpecular` | `GBuffer2` (RGB = specular/F0/metallic encoding, A = `1 - lobe2Mask` on skin / mask) |
| `t23` / `t45` | `t_RageDepth` | Reverse-Z hardware depth |
| `t24` / `t46` | `t_RageMotion` | `RG16F` title motion vectors |
| `t25` / `t47` | `t_RageExtra3` | `*scene + 0x0FA0` (`matId` + foliage/skin/material flags) |
| `t26` / `t48` | `t_RageExtra4` | `*scene + 0x13C0` (G = skin `rough2`, BA = head normal `N_head` on hair, SSS/sheen data) |
| `t27` | `t_TitleExposure` | Live title exposure texture (`submit_patch`) |
| `t28` | `t_RageStockColor` | GTA VI native pre-tonemap HDR color buffer (for distant sky/water handoff) |
| `t29` | `t_CloudShadowMap` | Live volumetric cloud shadow map (`*scene + 172*32`, `submit_patch`) |
| `t30` | `t_CloudShadowParams` | Volumetric cloud projection matrix (`roots[1] slot 15 +528`) |
| `t31..t32` | `t_RageWater` / `Depth` | Native water surface normal/params & water depth |
| `t33` | `t_RageLightClips` | 160B per-light clip planes, `1/r_max^2`, rect barn doors, owner-fixture shadow keys |
| `t34` | `t_WaterHitT` | Water reflection hitT for DLSS-RR |
| `t35..t37` | `t_RageGlassLayer/Trans/Smudge` | Forward transparent glass geometry (`R32G32_UINT`), Beer-Lambert transmittance, smudges |
| `t38` | `t_RageWetness` | **`GBuffer5` (`*scene + 0x0DA0`, `1920x1088 fmt=28`)** — RGB = Oct24 `N_wet`, A = `1.0` dry / `< 1.0` wet/puddle |
| `t39..t41` | `t_EntityTintTable` / `t_TintRowTable` / `t_RageSssProfiles` | Live 1D tint indirection (`3592426e` `*scene+36*32/+29*32`, 48B/8B) + live 48B Skin SSS profile table (`1250dc06` `*scene+20*32` / `05a8a301` `*scene+0x5A0`); `t42` spare. (DLSS-RR SSS guide bound at `u74` = `u_RRSssGuide` `R16_FLOAT`.) |
| `t49..t55` | `t_RageMatHeap`, `t_VehPaintMat`, `t_VehPaintFlags`, `t_VehInst`, `t_VehDecal`, `t_EntityEmissive`, `t_PedTint2D` | Unified Stage-2 `*scene` live GPU material tables (`+0x0A20/+0x0560/+0x0A00/+0x0900/+0x05A0/+0x0580/+0x04C0`), live hardware strides `[76, 100, 1580, 64, 24, 48]` + 16B-aligned dword shifts packed in `g_MiniConst.params.yzw`. **Hard D3D12 Rule:** Always create via `crate::byteviews::srv` (`ID3D12Device15`) with 16B-aligned raw offsets (`write_raw_srv_aligned`) because Darner host copies exceed 4 GiB and `t_VehInst` sits at 4B alignment! |

---

## 3. Primary-Surface Material Contracts (`RageMaterial.hlsli` + `StandardBSDF.hlsli`)

Every primary surface comes from GTA VI's G-buffer (`matId` decoded from `Extra3`). All BSDF classes live in `DarnerFalcorBSDF` (`PathTracer/BSDFs/StandardBSDF.hlsli`):

| `bsdfClass` | Material | Source Shader Decompiled | Exact Verified Formula / Status |
| :--- | :--- | :--- | :--- |
| `0` | Standard PBR + Foliage (`matId 2/5/27`) | `d45b2b89`, `002e93a6` | Verified. Foliage (`matId 2/5/27`) uses thin-leaf sun transmittance (`0.42` through `0x10` leaves), NO bogus `extra3.a > 0.55` entity-ID check. |
| `1` | Hair (`matId 6`) | `a944b2f732760372.pixel.asm`, `002e93a6` | **VERIFIED (`pass60–pass66`):** Preserves `T_strand` (`ignoreExistingTangent = false`), 72/28 diffuse/spec importance sampling (eliminating 1-spp beard blotching), Stock `5 mm` `TMin` + `85%` solid `0x01` + `2–4 mm` `N_head` lift, `N_head` macro head shadowing + bright white grazing Fresnel `R` rim. Zero ginger-orange crown wash, crisp dark curls & beards matching Stock 1:1. |
| `2` | Skin (`matId 29`) & Eyes (`matId 21/22`) | `01999631eaafe981`, `PS_SSSResolve_44ece319`, `TL_PS_PBR_MATERIAL_EYE_42ad1e50`, `PS_DeferredPedTexturedNC_e02782fe` | **VERIFIED (`pass60–pass72` — 3×/6× ZOOM + LIVE GPU PROBES):** Live 6,144B `t_RageSssProfiles` (`*scene+0x5A0`) verified in Christensen-Burley **millimeters** (`prof 0` = OFF `1e-5`; `prof 4` Eye Sclera = `0.40 mm`; `prof 6` Jason = `1.80 mm`, `invD=[0.556, 2.880, 4.561] mm⁻¹`, `gamma=1.30`, `min/max=0.5/40 mm`, `flags=1`; `prof 8` Lucia = `1.50 mm`, `invD=[0.667, 39.8, 256.5] mm⁻¹`, `flags=1`). `V2SkinSssCS` uses exact `Extra4.b^2` `sssStrength`, exact `flags == 1` full-albedo split (`origDiff / baseAlb` → Burley → `* baseAlb`), exact pinhole `0.5 * proj / linearDepth_m` `uvPerMeter`, exact analytical center-pixel Burley `CDF(r_pixel; d)` (zero chromatic red fringe on Lucia `prof 8`!), and **SIGNED** `u_RRSssGuide` (`u74`). Backlit ears (`Extra4.a > 0`) use live `t_RageSssProfiles[profId]` millimeter `invD_mm`/`backOffsetGamma`/`min..maxBackOffset_mm` at exact `1.0×` retail scale (deep crimson-red, no yellow-orange clipping), non-zero `evalPdf` for `wo.z < 0`, `termK = 0.0`, and cartilage-clearing `backOffset` push. Eyes (`matId 21/22`) use exact `eyeAO` (`Extra3.r[0..5]/63`), `irisMask` (`Extra4.b`), pupil crush, physical upper-eyelid sphere shadow (`n.z > 0`), wet cornea coat, and `profile 4` sclera SSS. |
| `3` | Wetness & Standing Puddles | `05a8a301c0003780.pixel.asm` | **100% VERIFIED:** NEVER darken `gbuf0.rgb` (porosity already baked in!). `wetCoat = saturate((1 - gbuf5.a) * (255.0 / 128.5))`, `puddleMask = smoothstep(0.99, 1.0, pow(saturate(N_wet.z), 10.0) * wetCoat)`, `r_wet = lerp(r_base, 0.14 * (1 - puddleMask), wetCoat^2)`, air→water IOR 1.33 substrate F0 transform, 2-lobe BSDF: wet substrate attenuated by `1 - F_water * wetCoat` + smooth dielectric water coat (`F0 = 0.02`, `r_wet`). |

---

## 4. Secondary-Ray Hit Reconstruction (`RageGeometry.hlsli` + `t_RageRouting` 116B)

*Verified 1:1 from retail `game_scarlett_master.exe` (`sub_144EE0570`, `sub_1406A87C0`, `sub_14325D710`, `sub_1450B6D20`), `6d7fe7745ab9c6d8`, `3592426e3e9142d8`, and `c2d3fdeffa839418`.*

### How Stock GTA VI Actually Shades RT Hits (2-Stage Shader-Binning)
1. **Stage 1 — V-Buffer Trace & Shader Binning** (`6d7fe7745ab9c6d8` reflections, `3592426e3e9142d8` RTGI/probes): traces rays, alpha-tests using `R[+0x34, +0x44..+0x54]`, computes motion vectors from `R[+0x14, +0x58]`, and bins hits by `shader_bin_id = R[+0x00] >> 22` (10-bit bin index, `0x3FF` = fallback).
2. **Stage 2 — Per-Material RT Material Resolve** (1,004 retail `CS_RaytracingResolve` shaders across 264 material families — e.g. `standard_vehicle_2lyr*`, `standard`, `standard_emissive_layer`, `terrain_lod_2lyr`, `ped_standard*` — ALL sharing one unified `*scene` (`roots[0]`) descriptor table):
   - Reads the global GPU material heap (`*scene + 0x0A20` → `t_RageMatHeap` `t49`, ~174 MiB `only_held=true`) via `R[+0x40]` (material texture-index table), `R[+0x60]` / `R[+0x38]` (material CBVs).
   - **Vehicles/Boats (`standard_vehicle_2lyr*`):** do NOT read `R[+0x3C]` as a flat vehicle CBV! Instead: `vcol0.a` (`paintId`) → `t_RageAttributes[entitySlot][+48]` (`paintLutSrv` bindless `ByteAddressBuffer` with `t_ViewShifts[srv*4]`) → `paintSlot = baseIdx + localIdx` → `t_VehPaintFlags[paintSlot]` (`*scene + 0x0A00`, `t51`, stride `100B`, `+48` bitmask) & `t_VehPaintMat[paintSlot*3 + 0..2]` (`*scene + 0x0560`, `t50`, stride `76B`: `+16` RGBA8 sRGB, `+4` 3-stop gradient, `+20` 2D_ARRAY finish LUT packed row/slice, `+24` metal/rough min/max, `+60` clearcoat weight/roughness/override), PRM texture at `t_RageMatHeap[R[+0x40] + 0x44]`. Also `*scene + 0x0900` (`t_VehInst` `t52`, stride `1580B`), `*scene + 0x05A0` (`t_VehDecal` `t53`, stride `64B`).
   - **Per-entity live emissives:** `t_RageAttributes[+20]` → `t_EntityTintTable[+16] >> 16` (`emSlot`) → `t_EntityEmissive[emSlot]` (`*scene + 0x0580`, `t54`, stride `24B`: `+0` mult/255, `+4` RGBA8, `+16` override SRV). Gated on `emSlot > 0 && instMult > 0.01` so switched-off fixtures stay dark.
   - **Ped 2D tint:** `((attr[+52] >> 13) & 0x1FFF) + ((R[+0x5C] >> 8) & 0xFF)` → `t_PedTint2D` (`*scene + 0x04C0`, `t55`, stride `48B`, `+4` rows) + `R[+0x3C]` palette SRV.
   - **2-layer terrain (`schema_kind == 2`):** `t_RageMatHeap[R[+0x40] + 4 / +28]` blended by `vcol0.g` (`RageLoadVtxColor0Word`).

### Complete 116-Byte (`0x00..0x73`) `t_RageRouting` Layout
| Byte Off | Field | Exact Meaning (Retail `sub_144EE0570`) |
| :--- | :--- | :--- |
| `+0x00` (0) | `word0` | `[0..7]`: `ctx+0x8A` (`4` if `schema_kind==2`); `bit 8 (0x100)`: alpha-tested; `bit 13 (0x2000)`: LOD0 dynamic backface skip; **`bit 14 (0x4000)`: transparent/emissive glass**; **`bit 16 (0x10000)`: has 1D vertex-color tint palette**; **`[22..31]`: `shader_bin_id`** |
| `+0x04` (4) | `routeFlags` | `[0..27]`: `0x08`=strand hair, `0x20`=2D shadow card, `0x40`=swap winding, `0x110`=3D impostor; `[28..31]`: diffuse mip clamp |
| `+0x08` (8) | `frameTag` | `*(u32*)0x1477AE494` (velocity freshness) |
| `+0x0C..+0x10` | `ibSlot` / `vbSlot` | Index & vertex buffer SRV slots |
| `+0x14` (20) | `prevSkinVbSlot` | Skinned previous-frame VB SRV (`0` if static) |
| `+0x18..+0x30` | `ibFlags` + streams `0..2` | `0x80000000`=packed fmt-53 IB; `stream0/1/2` offset & stride |
| `+0x34` (52) | `diffuseSrv` | Primary diffuse texture SRV (`ctx+0x50` / `g_bvhShaderTable+0x08` / StudioPed / white) |
| `+0x38` (56) | `cbv1OrStudioOff` | `schema_kind==3` (StudioPed): `t_StudioPedMat` byte offset; else if `cbv_count >= 2`: **`heapOff(r13->cbvs[1])` (Material CBV #1)** |
| `+0x3C` (60) | `tintOrVehCbv` | **`schema_kind==1` (Vehicle/Boat): `heapOff(*(ctx+0x28))` = Live Vehicle Instance CBV** (`+0x0E4` primary, `+0x0F4` secondary); Ped: 2D `TintPaletteTex` SRV; `word0 & 0x10000`: 1D `TintPaletteTex` SRV |
| `+0x40` (64) | `matTexTableOff` | **`heapOff(r13->cbvs[cbv_count])` = Full Material Texture-Index Table** (diffuse, bump, spec, detail, livery, layers 1..5, lookup). If `word0 & 0x4000` (glass): `(entry_flags & 0x10000) \| fp16(param[+0x2C] * 1.5f)` |
| `+0x44..+0x53` | `uvScaleBias` | `float4` (`uv * xy + zw`) |
| `+0x54` (84) | `alphaCutoff` | Alpha-test cutoff (`0.0`, `0.1`, `0.5`, `1/255`, `0.4` impostor) |
| `+0x58` (88) | `rigidBodyVel9e5` | **`*(u32*)(entity+0xF4)` = Signed-magnitude RGB9E5 3D rigid-body velocity — NEVER ALBEDO!** |
| `+0x5C` (92) | `pedCompOrGlassRG` | Ped component idx, OR **fp16x2 `(R,G)` of glass/emissive tint** (`param[+0x2A]`) when `word0 & 0x4000` |
| `+0x60` (96) | `matCbv0Off` | **`heapOff(r13->cbvs[0])` = Material CBV #0** (if glass `word0 & 0x4000`: **fp16x2 `(B,A)` of tint**) |
| `+0x64..+0x68` | `entityCbv0/1Off` | `heapOff(*(ctx+0x18 / +0x20))` = Entity/Draw CBVs #0 and #1 |
| `+0x6C` (108) | `tintEntIdx` | If `word0 & 0x10000`: **entity index into 48B `t_EntityTintTable` (`slot_4_1152`) → `u16 tintSlot` → 8B `t_TintRowTable` (`slot_4_928`) live row float!** (Glass: emissive SRV `+0x0B`; Ped: aux tex) |
| `+0x70` (112) | `tintFallbackRow` | If `word0 & 0x10000`: **lo16 = fp16 fallback row ONLY when `t_TintRowTable[tintSlot] < 0.0f`!** (Ped: `ctx+0x48` SRV) |

### Exact `g_bvhShaderTable` Schemas (`[0x148420A48]`, `0x30`B stride) & Vehicle Paint Offsets
- `schema_kind`: `0` = General/Prop/Env, `1` = Vehicle/Boat (`0x7D4F12E2` 2-layer vehicle shader family), `2` = Multi-Layer Terrain/Layered (`+0x08` = `DiffuseTexture_layer0`, `+0x09` = `BumpTexture_layer0`, `+0x0A..+0x0D` = higher layers, `+0x0F` = `LookupTexture` JOAAT `0xC075F9B6`), `3` = StudioPed.
- **`CCustomShaderEffectVehicle` (`sub_1450B6D20` / `sub_1450B6E40`):** paint layers live at `fx + 0x128`, stride `0xB8` (184B):
  - **Slot 0 (Primary):** `fx + 0x154` → Vehicle GPU CBV `+0x0E4` (`float4`)
  - **Slot 1 (Secondary):** **`fx + 0x20C`** → Vehicle GPU CBV `+0x0F4` (`float4`) *(NOT `+0x134`!)*
- **1D Tint Indirection (`3592426e3e9142d8:7874-8154`, bound on ALL 4 RTGI gather shaders `3592426e` / `b58eb3ca` / `aeb93e08` / `a74a0746` at `roots_ref(true)[0]` `*scene`):**
  - `t_EntityTintTable` (`t39`) = `*scene + 36*32` (`+1152`, 48B stride, `u16 tintSlot` at `+0`)
  - `t_TintRowTable` (`t40`) = `*scene + 29*32` (`+928`, 8B stride, `float liveRow` at `+0`; fall back to `f16tof32(R[+0x70] & 0xFFFF)` ONLY if `< 0.0f`)
  - Column index = `(vcol >> 16) & 0xFF` from `vb[+4]` header (`off = (hdr>>7)&0x1FFFFFC`, `stride = (hdr>>3)&0x3C`), interpolated across triangle barycentrics.
  - **CRITICAL WARNING on `vb[+4]`:** On standard `schema_kind == 0` props, Byte 0 (`R`) and Byte 1 (`G`) are baked AO and Byte 2 (`B`) is the 1D palette column index — **NEVER multiply `vb[+4]` RGB onto diffuse albedo!**

### Known Root Causes of Missing Secondary-Ray Colors in RTXPT v2 (ALL FIXED `pass55–pass72`)
1. **1D tint ignored live entity row (FIXED `pass55`):** `RageGeometry.hlsli` now follows `t_EntityTintTable` (`t39`) → `t_TintRowTable` (`t40`) with barycentric interpolation.
2. **Vehicle/Boat procedural paint (`standard_vehicle_2lyr*`, FIXED `pass72`):** `RageEvaluateVehiclePaintGpu` now evaluates live GPU `t_VehPaintMat` (`t50`), `t_VehPaintFlags` (`t51`), `t_RageMatHeap` (`t49`) PRM & 2D_ARRAY LUTs directly from `vcol0.a` → `attr[+48]` `paintLutSrv` (primary, secondary, trim, matte, metallic, pearlescent, clearcoat — zero CPU-sidecar misses!).
3. **Per-entity live emissives, Ped 2D tint & 2-layer terrain (FIXED `pass72`):** live GPU `t_EntityEmissive` (`t54`), `t_PedTint2D` (`t55`), and `t_RageMatHeap` (`t49`) 2-layer terrain blending wired across PathTracer, ReSTIR PT, and `V2WaterReflCS`.
4. **Bug in `RageMaterial.hlsli` (`RageDecodePackedRoutingColor`, REMOVED `pass55`):** previously decoded `R[+0x58]` (RGB9E5 rigid-body velocity) as flat albedo.
5. **Glass/emissive tint (`word0 & 0x4000`, FIXED `pass55`):** `R[+0x5C..+0x63]` fp16x4 tint + `R[+0x40]` intensity + `R[+0x6C]` emissive SRV.
6. **D3D12 Raw SRV 4 GiB & 16B Alignment Invariant (`pass72`):** `write_raw_srv` MUST go through `crate::byteviews::srv` (`ID3D12Device15`) and `t50..t55` MUST use `write_raw_srv_aligned` (16B-aligned offset + 2-bit dword shift in `g_MiniConst.params.yzw`), because Darner host copies exceed 4 GiB and `t_VehInst` sits at 4B alignment (`0xa6ef384`).

### Known Ray Masks & Contracts (Verified)
- **Sun shadow ray (`1250dc0656b3c091`):** mask `0xE5`, bit-13 check, `0x3C000` (with explicit cutoff) / `0x3DA00` (without), foliage default cutoff `0.15` when `instanceId & 0x800000 != 0`.
- **Local light shadow ray (`trace_shadow_rays`):** mask `0xD5`, `CULL_BACK_FACING`, owner-fixture self-shadow skip (`owner_key52/53`), `0x3C000`.
- **Reflection / scatter ray (`08e50a381bf0a55d`):** `CULL_BACK_FACING`, rejects shadow-only cards (`0x1A00`).
- **Tree impostor cards (`routeFlags & 0x130`):** opaque on shadow rays, skipped on scatter rays (`OMM_SPECIAL_UNKNOWN_OPAQUE` in `V2BakeOmm.hlsl`).

---

## 5. Character Skin SSS & Ped Shadow Architecture

*Verified 1:1 from retail `Game\shaders.rpf` (`TL_PS_PBR_MATERIAL_SKIN_42ad1e50`, `PS_SSSResolve_44ece319` / `e070816c3b889df0`, `CS_SSSTileClassification/Prefilter/Dilate`), retail `game_scarlett_master.exe` (`rt_ped_collect` `0x143266D10`, `SelectPedComponentDrawable` `0x1402A8970`), and disassembled DXIL (`1250dc0656b3c091`, `ffd9788ba9fec033`). Full historical & technical deep-dive in [`SKIN_SSS_PED_SHADOW_MENTAL_MODEL.md`](SKIN_SSS_PED_SHADOW_MENTAL_MODEL.md).*

### How Stock GTA VI Renders Character Skin & Soft Shadows
1. **Diffuse vs. Specular MRT Split (`TL_PS_PBR_MATERIAL_SKIN_42ad1e50`):**
   - `SV_Target0` (`MRT0`, RGBA16F): dual-lobe GGX specular + non-SSS ONLY (crisp pores NEVER blurred).
   - `SV_Target1` (`MRT1`, `R32_UINT`): skin diffuse irradiance ONLY (pre-multiplied by `sqrt(albedo)` when `profileFlags & 2`), packed as 3× 10-bit truncated FP16 (`& 0x7FE0`) + 2-bit validity mask.
2. **Exact `Extra4` & 48-Byte SSS Profile Buffer (`*scene + 20*32` in CS / `+0x5A0` in PS, stride 48B):**
   - `Extra4.r`: `sssProfileId = uint(Extra4.r * 255) & 127` (0..127), `flagBit7 = (b & 128) != 0`.
   - `Extra4.g`: `rough2` (secondary skin GGX lobe).
   - `Extra4.b`: normal-blend / detail factor.
   - `Extra4.a`: `sssScale` (`0..1` per-pixel scatter radius & backlit transmission scale).
   - `RageSssProfile48B`: `+0..+11` `invD_mm` (`1 / Burley_d_rgb`, `R < G < B` so red scatters farthest!), `+12` `worldRadius_mm`, `+32` `profileFlags` (`& 2` = `sqrt(albedo)` split), `+36..+44` backlit offset params.
3. **Golubev 2018 / Christensen-Burley Screen-Space SSS (`PS_SSSResolve_44ece319`):**
   - 4-to-8-tap importance-sampled inverse-CDF Burley disk kernel with dual temporal Interleaved Gradient Noise, 4x4 SSS validity mask, 3D view-space Euclidean distance rejection (`dist3D_mm`), exact Burley `R_rgb * invPdf` weighting, and post-scatter `sqrt(albedo)` multiply — additively blended (`ONE, ONE`) onto `MRT0` specular.
   - Stock feeds the exact pre/post-SSS luminance delta to **`DLSSD.ScreenSpaceSubsurfaceScatteringGuide`** (`color_guides.rs:623-650`) so DLSS-RR preserves the soft warm SSS glow instead of re-sharpening it back to hard G-buffer edges!
4. **Dedicated Wider Ped Sun Shadow Cone (`*scene + 70*32` in `ffd9788b` / `1250dc06`):**
   - Stock reads TWO sun cones: world cone at `+176` (`cb[11]`) AND a wider **ped sun cone at `+192` (`cb[12]`)**, lerping toward `cb[12]` on ped pixels (`GBuffer isPed` bit 3).
   - Stock also applies a smooth-normal terminator bias `max(baseBias * (1 + distScale) * (1 - (N·L)^4), 0.0025 * dist)` along `N`.

### Exact Root Causes of Hard, Plastic & Blocky Ped Shadows in RTXPT v2 (4 Bugs Found)
1. **Blocky Ped BVH Triangles (`rt_ped_collect` at `0x143266D10` Unhooked!):**
   - `hooks.rs` hooked `rt_vehicle_collect` (`0x6A8870`) for LOD0, but NEVER hooked `rt_ped_collect` (`0x3266D10`) or `SelectPedComponentDrawable` (`0x2A8970`)!
   - Inside `0x143266DC1`, `ped_bvh_lod = max(entry_lod, *(u8*)(pedDraw + 0xCC))` overrides `0x22C3E0`'s `entry_lod = 0` back up to coarse SD/LD ped meshes (`[comp + 0x18]` / `[comp + 0x00]`), while the G-buffer rasterizes HD LOD0 (`[comp + 0x30]`). Also `lod_mask_ptr == NULL` at `0x22C3E0` sets `entry_lod = 7`.
2. **Zero Skin Shadow-Terminator Bias / `TMin`:**
   - Primary skin hits (`matId == 29`) have `ShadowTerminatorK = 0.03` and **ZERO** shadow-ray `TMin` (`PathTracerBridgeDonut.hlsli:555-586`), so flat BVH triangles on curved noses/cheeks/shoulders self-intersect along the terminator.
3. **Missing Ped Sun Cone (`rt_cone = None` & `ang_ped` Discarded):**
   - `frame_inputs.rs:2332` explicitly discards `ang_ped`, and `draw.rs:5679` missed capturing `*scene + 70*32` on active passes → falls back to razor-sharp `1.0744°` sun on faces/arms.
4. **Zero Front-Lit Lateral Skin SSS + `sss_guide: None`:**
   - `mod.rs:1001` skips `PS_SSSResolve`, `execute.rs:3261` passes `sss_guide: None` to DLSS-RR, and `StandardBSDF.hlsli` only implements backlit (`wo.z < 0`) transmission — zero lateral Burley scatter across front-lit shadow edges.

### Structural Fix Plan (Layer B — Skin SSS & Ped Shadows)
1. Hook `rt_ped_collect` (`0x3266D10`) / `SelectPedComponentDrawable` (`0x2A8970`) in `hooks.rs` to force `ped_bvh_lod = 0` (HD LOD0 `[comp + 0x30]` with native fallback to `[comp + 0x18]`), and handle `lod_mask_ptr == NULL` in `0x22C3E0`.
2. Add curved skin smooth-normal shadow-terminator bias + `TMin` (`~0.006–0.010 m`) + `ShadowTerminatorK` (~`0.12–0.18`) for `matId == 29`.
3. Capture `*scene + 70*32` (`cb[11]` world + `cb[12]` ped sun cone) and apply `ped_sun_half_angle_rad` on `matId == 29` / ped surfaces.
4. Capture GTA VI's live 48B SSS Profile Buffer (`*scene + 20*32` / `+0x5A0`), record diffuse-only skin irradiance cleanly without blurring specular pores, run `V2SkinSssCS` (exact Golubev-Burley inverse-CDF disk kernel) after `PrepareDLSSRRGuides`, and pass the luminance delta to **`DLSSD.ScreenSpaceSubsurfaceScatteringGuide`** (`fr.rr_sss_guide`).

---

## 6. Lighting, Sky, Exposure & RAGE Pass Skip List

- **Coordinate Space:** `SceneBVH` TLAS and `view.world_to_view` are **camera-relative** (`origin = (0, 0, 0)`). Camera movement between frames shifts `prev_view` by `delta_cam = eye_world - prev_eye_world`.
- **Working HDR Units:** Everything inside RTXPT runs in GTA VI's pre-exposed HDR space: `pre_exp = 1.0 / inv_pre_exp` (from `93cbd0fbe56c13e3` `g_LuxCompressionInfo[0].x`).
  - Sky cubemap `t_RageSkyA` (`R11G11B10_FLOAT`): stored at `1 / g_LuxCompressionInfo[0].z` SI → multiply by live `sky_cube_inv_scale = g_LuxCompressionInfo[0].z` (`RING_INV_PRE_EXP` bytes `8..12`, verified live = `8.0`) × `pre_exp`.
  - Auto-Exposure (`00fae01469d3945d` = `PS_CalculateExposure`): reads ONLY `t_AvgLuminance(0,0).yw` (`dmask:0xa`). Retail `TL_PS_PBR_MATERIAL_STANDARD` + `ComputeSceneHistogramCS` meter **albedo-free luminance** (`lerp(rgbLum, L_spec + s0 * E_diff, cb[+0x78])`), NOT reflected RGB luminance. `V2SyncNativeHdrCS` demodulates primary opaque pixels (`t_RageDepth > 0`) by `u_RRDiffuseAlbedo + u_RRSpecAlbedo` (keeping sky `1.0×`), writes albedo-free luminance to `u_NativeHdrSync.a`, and feeds the `[20%, 92%]` trimmed band mean to `t_AvgLuminance.y`.
  - Sun irradiance: full unattenuated SI lux × `pre_exp`, with continuous Beer-Lambert `RageEvalCloudShadow(posW)` at every primary & bounce vertex.
  - Local lights (`512B` records) + Distant LOD lights (`92B` records, 2m spatial-hash deduplicated against local lights): scaled by `pre_exp`, minimum penumbra radius floor `0.035 m` (`rage_decode.rs`).
- **RAGE Passes Skipped Under RTXPT v2 (`mod.rs`):**
  - All screen-probe GI, bent-cone SSAO, irradiance cache, surface radiance cache passes.
  - All 31 RT shadow raytracers + 10 local tiled deferred shadow-mask rasterizers + **all 12 sun-CSM shadow-mask compute passes** (NEVER re-enable RAGE sun-CSM in a path tracer!).
  - All RT/SSR/voxel reflection resolves, planar mirror compute + mirror graphics draws, and orphaned combined-reflection temporal/gloss passes (`8c8c2931614f0d21`, `112d8fa8007c97d4`, `d8d977cfe2e84172`).
  - Orphaned 3D alpha irradiance volume downstream filters (`b80cd30e37e3fa05`, `5964b734c70b91eb`, `0b922bb75dab88ed`) whose gather producers (`36f04a4ed0ad1d9b`, `3d121c93c7f9a057`) are already skipped.
  - Water reflection resolve (`441c0b3940ddfa2d`) is replaced by `V2WaterReflCS` with dedicated `water_frame_index` ring + submit-ordered `RtxptV2SubmitPatch` (`srv_offset: 0`, `is_water_pass: true`) & `rtxpt_v2_graphics_submit` queue sync (`host.rs::rtxpt_v2_submit_patches: Vec<...>`).
  - Starved RAGE water transmission passes (`5dc3b25986622949`, `6f225b641c5b0708`, `c7fd991b910dc7fe`, `cad2edef5ecea3ba` — `CS_Transmission_ce7846c1`, 100% water-only!) + 8 upstream water transmission volume passes (`6871d6e4b3ac9a10`, `a10179ab7eda0dc3`, `926c46bab3b86bd6`, `bf111839da8168bc`, `1aa247ed3653b616`, `9e27bded35fe7c33`, `5c79138e77a33090`, `0dec87e3f4dc77a5`; frame-0 sun capture kept in `DECOMM_COMPUTE_CAPTURE` on `6871d6e4`/`a10179ab`) are retired, `cad2edef5ecea3ba`'s `u53` output (`roots[1] + 64*4`) is deterministically zero-cleared in `draw.rs::clear_water_transmission_output` (eliminating pitch-black direct-boot seabed + stale Stock VRAM bleed), and `V2SkyHandoff.hlsl` composites RTXPT v2's already-path-traced underwater seabed (`u_OutputColor[px]` before overwrite) + closed-form Beer-Lambert coastal volume scattering (live `t_EnvMap` sky + live `t_CloudShadowParams[4..5]` sun × `RageEvalCloudShadow` × `HandoffTraceSunVisibility`, weighted by exact `1 - RageWaterEnvBRDF`).
  - All 14 RAGE `subsurfacescatter` compute passes (`6f3102255ddcda63`..`f8e2389f6320108d`), `e3bcc5316b65b7b0` (skin tiled deferred pixel pass), and 4 deferred opaque lighting `TL_PS_*` pixel passes (`48e74d16cbfa45e3`, `1702071f810bed34`, `1cd9bc634417a981`, `a9a0b814cd938ec0` — **`-1.0 ms` in `draws`**; `V2SkyHandoff.hlsl` shades distant beyond-BVH opaque pixels directly from live sun/cloud/`t_EnvMap` + Beer-Lambert horizon fog with zero stale-buffer ghosting).

---

## 7. Hardware OMM Baker & Performance Architecture

- **DXR 1.2 Hardware OMM (`omm_baker.rs` + `V2BakeOmm.hlsl`):**
  - Evaluates RAGE bindless alpha-test textures along DXR 1.2 Bird Curve (`subdiv=3` for `<= 4096` tris, `subdiv=2` otherwise), emits `OC1_4_STATE` micromaps + per-triangle special-index collapsing (`-1..-4`), compacts BLASes (>=10% shrinkage) after 2 frames, installs into `rt.rs::Structure::omm_override`.
  - **Hard Invariant:** Use **per-task barriers** around `BuildRaytracingAccelerationStructure` for `OPACITY_MICROMAP_ARRAY` and **committed buffers** (`CreateCommittedResource`) — concurrent un-barriered `OPACITY_MICROMAP_ARRAY` builds sharing `scratch_buf` hang NVIDIA driver (`0x887A0006` at DRED `op 31`).
  - Livelock fix (`wants_scan(bottoms_gen)` + `SEEN_FRAME_TOLERANCE = 16` + `MAX_BAKES_PER_FRAME_WARMUP = 16`) converges 384–1100+ foliage BLASes cleanly in ~1s, then costs **0 ms** steady-state.
- **Queue Sync (`host.rs`):**
  - Removed blanket `GRAPHICS <-> COMPUTE` lockstep serialization.
  - Synchronizes strictly on `rtxpt_graphics_submit` (set via `set_rtxpt_v2_submit_patch` on live frames AND `mark_rtxpt_v2_graphics_submit` on frozen frames) and `rtxpt_graphics_fence`.
- **Vanilla Stock Isolation & Surgical HD PT BVH (`hooks.rs`, `rt.rs`, `mod.rs` — `pass73–pass74`):**
  - `Mode::Off` (Stock) restores GTA VI's exact `0x170`B `SceneBVH` config, `soft_cap`, code patches (`0x3264C25`, `0x3266DC3`), and bypasses DXR 1.2 `s.omm_override` so Stock runs 100% vanilla.
  - **Hard Performance + Visual Invariant (`SceneBVH`):** NEVER globally force Tier 4, `grid_cell_m = 0.0`, or `cull_deg = 0.65` — those doubled `SceneBVH` `entity_count` (`2002 -> 4212`) and caused a **`+4.5 ms` CPU wall** on the title's BVH scene-collect thread! Conversely, NEVER drop `proxy_flags = 0`, `impostor_cull_deg = 2.5`, `near_tree_outer_cull` (`0x3264C25`), `high_lod_cap = 128`, `lod_scale = 1.8`, or `range_m = 220` — dropping them turned reflected trees into blocky cross-cards (`ch2-sarc0003`) and culled tall palm fronds from motel wall shadows (`car-palms`), while keeping them with Stock Tier-2 `grid_cell_m = 5.0` & `cull_deg = 1.5` keeps `entity_count = 2000` and costs only `~0.2–0.4 ms`! Also keep surgical HD LOD0 promotions for Peds (`0 | 0x15` + `0x3266DC3` + `ped_bias=0`), MLO/Composite interiors (`0x19`), and Nearby Vehicles (`1` + `0x6A8870`), plus 1536 MiB BVH arena / 24 MiB dyn VB VRAM headroom (0 ms CPU).
- **DXR Shader Occupancy & Ray Budget (`pass73`):**
  - **Hard Register-Pressure Rule (RTX 5090 / Blackwell):** Keep `rtxpt_fill_rgs` tiny (`<= 52 KB`, never inline Vertex 1 into RayGen — inlining bloated RGS to `195 KB` and cost `+0.74 ms`) and keep `rtxpt_fill_chs` compact (`<= 205 KB`) with ONE unified `TraceRayInline` loop in `traceVisibilityRay` using DXR 1.2 `RAY_FLAG_FORCE_OMM_2_STATE` (`0x400u`) and `maxAttempts = 1` fast-exit on secondary bounce shadows (`pathVertexIndex > 1`).
  - `MaxPayloadSizeInBytes = 80` (exact `sizeof(PathPayload)`), `-DRTXPT_USE_APPROXIMATE_MIS=1` on real-time `Fill` & `SHaRC Train` (`= 0` on `Reference`), SHaRC `6×6` grid + `terminate_threshold = 1.5` + `bounce_count = 5` / `diffuse_bounce_count = 2` + sky early-out, `Preset::Full` `nee_candidate_samples = 5`, `nee_full_samples = 1`, `BuildLayers` primary `TMin = max(TMin, gbufDist - 0.38 m)`, `DARNER_ENABLE_FORENSIC_PROBE=0` in release shaders.
- **Descriptor & Memory Optimizations:**
  - Persistent 4-ring descriptor slices inside GTA VI's `HostHeap` (0 per-frame `SetDescriptorHeaps` WFI stalls).
  - ReBAR `GPU_UPLOAD` / VRAM buffers, dirty-chunk `material_sidecar` sync, `RG16F` motion vectors, lazy `ref_accum`, targeted UAV barriers in `rt.rs`, `-all_resources_bound`, `WaveMatch` ReSTIR PT duplication, envmap quadtree amortization.

---

## 8. Fast Iteration & Live Hot-Reload Workflow

1. **Interactive Session (Unlocked Menu, Starts in NEE-AT Full):**
   ```powershell
   & .\Darner-rtxpt-v2\scripts\play-v2-scene.ps1 -Scene bridge-water
   ```
   Writes `rtxpt_v2_mode = neeat` to `menu_style.ini` and `frame_rate = unlimited`, `upscaler = dlss`, `upscaler_mode = performance` to `settings.ini` — NO env locks, so F1/F10 live mode switching (`Stock ↔ NEE-AT ↔ Balanced ↔ ReSTIR DI+GI ↔ ReSTIR PT ↔ Reference`) always works!
2. **Live DXIL Shader Hot-Reload (Zero Game Restarts!):**
   While GTA VI is running, edit any `.hlsl`/`.hlsli` under `Darner-rtxpt-v2\crates\darner-gpu\shaders\rtxpt-v2\`, then run:
   ```powershell
   & .\Darner-rtxpt-v2\scripts\build-rtxpt-v2-shaders.ps1 -Dxr12
   ```
   `build-rtxpt-v2-shaders.ps1` updates `<shader_dir>\reload.stamp`; `execute.rs` detects the stamp within ~30 frames (~0.5 s), hot-swaps all RTXPT + RTXDI pipelines while keeping old COM objects alive on `list.hold(...)`, resets temporal history, and logs `"RTXPT v2 LIVE SHADER HOT-RELOAD succeeded!"`.
   *(Always also rebuild DXR 1.1 without `-Dxr12` before committing!)*
3. **Suite Captures (`capture-v2-suite.ps1` / `capture-v2-all9.ps1`):**
   - Boots in **NEE-AT Full** so intro sequences are visible in NEE-AT Full and OMM converges before stage 0.
   - Default is **live (no `-FreezeFrame`)** so motion, jitter, water waves, and clouds stay representative.
   - Never run multi-scene suites during active shader iteration — use live hot-reload or 1 targeted scene first!
