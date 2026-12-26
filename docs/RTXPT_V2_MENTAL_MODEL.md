# RTXPT v2 Master Mental Model — Complete GTA VI (RAGE) ↔ Darner ↔ NVIDIA RTXPT v1.9.0 Reference

> **Purpose:** Complete architectural & reverse-engineering reference so any session or post-compaction turn has a 100% accurate mental model of the entire system **without re-grepping code or repeating old mistakes**.
> Keep this file synchronized whenever a structural bridge layer or decompiled shader truth changes.
> See also: [`RTXPT_V2_LEDGER.md`](RTXPT_V2_LEDGER.md) for current task status and open root causes.

---

## 0. Core Mental Model (One-Paragraph Summary)

GTA VI runs its full Xbox Series X engine inside **100% Native Darner** (`Game\native\darner.exe` + `darner_native.dll`, built from `native/crates/darner-pc/src/render/rtxpt_v2/` and `native/crates/darner-pc/src/engine/rtxpt_hooks.rs`). We intercept GTA VI **after** it builds its raster primary G-buffer (`GBuffer0..5`, `Depth` matched strictly via `latest_gbuffer_mrt6_for_gbuf0(g0_id, render)` + `*scene + 0x06C0`, `Motion`, `Water`, `Glass`), its `SceneBVH` TLAS/BLASes, its 116-byte `t_RageRouting` hit table, and its sky/sun/cloud/512B-local/92B-LOD light tables — and **before** GTA VI runs DLSS upscaling, tonemapping, and HUD. Under Arch 2A (`capture.rs::handle_stage3_opaque` using `InterceptAction::{Continue, RebindAndContinue, Skip}` so `rec.aside` splits never draw onto closed lists, with `estimate.rs` gated on `!rtxpt_v2::is_enabled()`), we execute **100% unmodified upstream NVIDIA RTXPT v1.9.0** (`RTXPT-v2/`) + optional **NVIDIA RTXDI ReSTIR DI/GI/PT** (`RTXPT/`) via our thin Donut bridge headers (`crates/darner-gpu/shaders/rtxpt-v2/`) mid-frame directly into GTA VI's pre-exposed HDR buffer (`pre_exp = 1 / inv_pre_exp`), let Stages 4–9 (sky, clouds, water SSS/transmission/caustics, forward glass, decals, particles, lens flares) run natively, finalize DLSS-RR guides in `dlss.rs`, and feed them straight to **NGX DLSS Ray Reconstruction** → GTA VI tonemapping & HUD.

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
| `7` | `u60..u66` | `u60/u61` ReSTIR GI (`u60` also `V2GlassReflCS` temporal refl history), `u62` `u_ProbeBuffer` (256B), `u63` `u_WaterReflRgb9e5`, `u64` `u_WaterHitTOut`, `u65` `u_NativeHdrSync`, `u66` `u_GlassDepthHistOut` |
| `8` | `u70..u76` | DLSS-RR Guides (`rr_diffuse_albedo`, `rr_spec_albedo`, `rr_normals_and_roughness`, `rr_spec_motion_vectors`) |
| `9` | `u126` | `u_DebugOut` |
| `10` | `b6` | Extra CBV |
| `11` | `t49..t65` | Unified Stage-2 live GPU material tables (`t49..t55`) + live 10 km `FarSceneBVH` (`t56`) + live half-res water volumetric transmittance `t_WaterTrans2D` (`t57`, `cad2edef5ecea3ba` `t426`) + live G-buffer stencil plane `t_RageStencil` (`t58`, `*scene+0x06C0` bit 3 = interior) + live full-res interior mask `t_RageInteriorMask` (`t59`, `*scene+0x1400`, `d45b2b89:001278`) + live 4 GTA VI Hair Dual-Scattering LUTs `t_HairLut1_FresnelPath` (`t60`), `t_HairLut3_DualScale` (`t61`), `t_HairLut4_LongM` (`t62`), `t_HairLut5_AzimN` (`t63`) + `t_EmissiveGeomHash` (`t65`, 32 KiB 2048×16B O(1) emissive-mesh MIS hash, `DARNER_EMISSIVE_NEE=1`) (`MAT_TABLES_COUNT = 17`; RTXDI RS param 16) |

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
| `t30` | `t_CloudShadowParams` | Volumetric cloud projection matrix (`[0..3]`), sun/ped-cone/sky `s48` (`[4..8]`, `asuint([8].w)` = distant light count), up to 128 distant LOD & far local lights (`[9..392]`), and live `*scene + 0x2C0` deferred material tuning `[retro_rough=0.75, retro_intensity=1.0, irid_fade=0.05, has_mat_tuning]` at reserved slot `[511]` (8192B/ring = `512 × float4`) |
| `t31..t32` | `t_RageWater` / `Depth` | Native water surface normal/params & water depth |
| `t33` | `t_RageLightClips` | 240B per-light clip planes, `1/r_max^2`, rect barn doors, `+0x30` Gobo, `+0x4C` textured area/emissive light (`area_meta`), owner-fixture shadow keys |
| `t34` | `t_WaterHitT` | Water reflection hitT for DLSS-RR |
| `t35..t37` | `t_RageGlassLayer/Trans/Smudge` | Forward transparent glass geometry (`R32G32_UINT`), Beer-Lambert transmittance, smudges |
| `t38` | `t_RageWetness` | **`GBuffer5` (`*scene + 0x0DA0`, `1920x1088 fmt=28`)** — RGB = Oct24 `N_wet`, A = `1.0` dry / `< 1.0` wet/puddle |
| `t39..t42` | `t_EntityTintTable` / `t_TintRowTable` / `t_RageSssProfiles` / `t_AerialTrans2D` | Live 1D tint indirection (`3592426e` `*scene+36*32/+29*32`, 48B/8B) + live 48B Skin SSS profile table (`1250dc06` `*scene+20*32` / `05a8a301` `*scene+0x5A0`) + live half-res 2D raymarched volumetric aerial perspective transmittance (`577248728544d74b` / `e9f044cc2135ac16` `roots[1]+0x0060`, `720×408 fmt=24`). (DLSS-RR SSS guide bound at `u74` = `u_RRSssGuide` `R16_FLOAT`.) |
| `t49..t59` | `t_RageMatHeap`, `t_VehPaintMat`, `t_VehPaintFlags`, `t_VehInst`, `t_VehDecal`, `t_EntityEmissive`, `t_PedTint2D`, `FarSceneBVH`, `t_WaterTrans2D`, `t_RageStencil`, `t_RageInteriorMask` | Unified Stage-2 `*scene` live GPU material tables (`+0x0A20/+0x0560/+0x0A00/+0x0900/+0x05A0/+0x0580/+0x04C0`), live hardware strides `[76, 100, 1580, 64, 24, 48]` + 16B-aligned dword shifts packed in `g_MiniConst.params.yzw`, live 10 km Far-world TLAS (`FarSceneBVH` at `t56`, captured from `6d7fe7745ab9c6d8` `structure_user[0]` / resolved from persistent `rt::MAP` via `latest_far_top_level_gpu`, signaled via `bridge_flags` bit 13 `8192u`), live half-res water volumetric transmittance (`t_WaterTrans2D` at `t57`, captured from `cad2edef5ecea3ba` `roots[1]+24*4` `t426`, signaled via `bridge_flags` bit 14 `16384u`), live G-buffer stencil plane (`t_RageStencil` at `t58`, `*scene+0x06C0` `X32_TYPELESS_G8X24_UINT` `PlaneSlice=1`, bit 3 = interior), and live full-res interior mask (`t_RageInteriorMask` at `t59`, `*scene+0x1400`, `R8_UNORM`). **Hard D3D12 Rule:** Always create `t49..t55` via `crate::byteviews::srv` (`ID3D12Device15`) with 16B-aligned raw offsets (`write_raw_srv_aligned`) because Darner host copies exceed 4 GiB and `t_VehInst` sits at 4B alignment! |

---

## 3. Primary-Surface Material Contracts (`RageMaterial.hlsli` + `StandardBSDF.hlsli`)

Every primary surface comes from GTA VI's G-buffer (`matId` decoded from `Extra3`). All BSDF classes live in `DarnerFalcorBSDF` (`PathTracer/BSDFs/StandardBSDF.hlsli`):

| `bsdfClass` | Material | Source Shader Decompiled | Exact Verified Formula / Status |
| :--- | :--- | :--- | :--- |
| `0` | Standard PBR + Foliage (`matId 2/27`) | `d45b2b89`, `002e93a6` | Verified. All `matId == 5` (palm fronds, mangrove islands, bamboo blinds, curtains, lampshades) unify onto `DARNER_BSDF_CLASS_SHEEN` (`a9a0b814cd938ec0`, zero fake `isVegTrans` roughness/chroma split!). |
| `1` | Hair (`matId 6`) | `e5a6ec7657990b89`, `a944b2f732760372`, `07c93bfb77fecebb`, `bc76c37f` | **VERIFIED (`arch2a-hair19`, 4 SCENES):** 1:1 retail dual direct/indirect 4-LUT Hair BRDF (`t60..t63`), `T_strand` preserved, `B_strand = cross(T, N) = -Y`, 16-tap reverse-Z `ssHairVis` (`a944b2f7:@000CB0..@000FD0`) modulating `hairDiffAO`/`hairSpecAO`/DLSS-RR guides (`V2Stage3OpaqueOut.hlsl`), `detailFade = 0.0` on local lights (`1.0` on Direct Sun), exact Karis `r0Karis = effRough^2 + 0.1` + live `rec[+0x4A]` `spec_emit_radius` + `kind==3` `rectScale` & `fade_slope/fade_bias`, `RageSetHairNeeParams` in BOTH `DarnerPolymorphicLight::CalcSample` and `traceVisibilityRay`, and `RageVisRayMask` = `hasRtShadow ? 0xD5u : 0xD4u` on `isHairReceiver` local lights (Sun keeps `0xF5`). `rtxpt_fill_chs = 216,332 B` (DXR 1.2) / `218,108 B` (DXR 1.1); `ch2-sarc0001` `37.36 vs 19.71 FPS` (`1.90×`), `car-palms` `54.52 vs 24.30 FPS` (`2.24×`, Oracle #9 10/10). |
| `2` | Skin (`matId 29`) & Eyes (`matId 21/22`) | `01999631eaafe981`, `PS_SSSResolve_44ece319`, `TL_PS_PBR_MATERIAL_EYE_42ad1e50`, `PS_DeferredPedTexturedNC_e02782fe` | **VERIFIED (`pass60–arch2a-hair2` — 3×/6× ZOOM + LIVE GPU PROBES):** Live 6,144B `t_RageSssProfiles` (`*scene+0x5A0`) verified in Christensen-Burley **millimeters** (`prof 0` = OFF `1e-5`; `prof 4` Eye Sclera = `0.40 mm`; `prof 6` Jason = `1.80 mm`, `invD=[0.556, 2.880, 4.561] mm⁻¹`, `gamma=1.30`, `min/max=0.5/40 mm`, `flags=1`; `prof 8` Lucia = `1.50 mm`, `invD=[0.667, 39.8, 256.5] mm⁻¹`, `flags=1`). `V2SkinSssCS` uses exact `Extra4.b^2` `sssStrength`, exact `flags == 1` full-albedo split (`origDiff / baseAlb` → Burley → `* baseAlb`), exact pinhole `0.5 * proj / linearDepth_m` `uvPerMeter`, exact analytical center-pixel Burley `CDF(r_pixel; d)` (zero chromatic red fringe on Lucia `prof 8`!), and **SIGNED** `u_RRSssGuide` (`u74`). Backlit ears (`01999631 @28A8..@2C60`, fixed `arch2a-hair2`) evaluate exact `baseAlb * tBurley * (0.171820074 * phase) * saturate(-wo.z)` (removing spurious second `* Extra4.a` & `* 1/PI` factors!). Eyes (`matId 21/22`) use exact `eyeAO` (`Extra3.r[0..5]/63`), `irisMask` (`Extra4.b`), pupil crush, physical upper-eyelid sphere shadow (`n.z > 0`), wet cornea coat, and `profile 4` sclera SSS. |
| `3` | Wetness & Standing Puddles | `05a8a301c0003780.pixel.asm` | **100% VERIFIED:** NEVER darken `gbuf0.rgb` (porosity already baked in!). `wetCoat = saturate((1 - gbuf5.a) * (255.0 / 128.5))`, `puddleMask = smoothstep(0.99, 1.0, pow(saturate(N_wet.z), 10.0) * wetCoat)`, `r_wet = lerp(r_base, 0.14 * (1 - puddleMask), wetCoat^2)`, air→water IOR 1.33 substrate F0 transform, 2-lobe BSDF: wet substrate attenuated by `1 - F_water * wetCoat` + smooth dielectric water coat (`F0 = 0.02`, `r_wet`). |
| `4` | Clearcoat (`matId 1/13/14/15/16/17`) | `d45b2b89`, `e8452bc8`, `f7856b17` (30/30 retail shaders) | **VERIFIED (`arch2a-s7` + `b2efb4a57`):** Exact per-`matId` clearcoat decode (`matId 1/13/14/15/16/17`), 2-lobe clearcoat (`coatF0 = 0.04/0.08`, `T_coat = 1 - F_coat * coatW`), plus exact retail `f7856b17` (`matId 16` `CLEARCOAT_IRIDESCENCE`) 2-order Belcour-Barla Airy thin-film undercoat Fresnel (`0` extra struct bytes, single-site shared eval in `StandardBSDF.hlsli`). |
| `5` | Sheen (`matId 7/18/19/20`) & Translucent (`matId 5`, `GBuf2.a` on `2/3/11/12/27`) | `78a7a69c077ecfdc`, `a9a0b814cd938ec0`, `95088e9dd85295fd`, `1250dc0656b3c091` | **VERIFIED (`v9h` + `b2efb4a57`):** Exact Estevez-Kulla Charlie microfiber sheen + exact retail `95088e9d` (`matId 20` `SHEEN_IRIDESCENCE`, sentinel `darnerParam6Raw == 63`) + unified `matId == 5` (`a9a0b814cd938ec0` Burley thin-sheet + exact `dot(wi, wo)` HG phase + exact `v65 = 0.5*(1 - 0.5*(1-NoV)^5)` direct backlit + `RTXPT_SHARC_TRAIN` backlit training + retail `1250dc0656b3c091` `0xE5` Direct Sun mask on `isFoliageReceiver` + `V2Stage3OpaqueOut` backlit `v65`). |
| `6` | Haze (`matId 10`), Retroreflection (`matId 9/23/25`) & Standalone Iridescence (`matId 3`) | `be640574342f9145`, `017e20bf5d2a2258`, `c486b5b0998694d8`, `1b86ffadd1d70850` | **VERIFIED (`arch2a-s7` + `b2efb4a57`):** Bit 5 of `darnerParam6Raw` folds `HAZE` (`bit 5 == 0`, dual-lobe GGX), `RETROREFLECTION` (`raw == 32`, exact `017e20bf` IOR-1.5 glass-bead corner-cube using live `*scene+0x2C0` `retro_rough=0.75, retro_intensity=1.0`), and standalone `IRIDESCENCE` (`raw == 48`, exact `c486b5b0`+`1b86ffad` 2-order Airy thin-film using live `irid_fade=0.05`) with **0 extra struct bytes** (`MATID_TRUTH_TABLE.json`: **15/30 handled**). |
| `7` | Blurred Transmission (`matId 28`) | `0e44bcc54eaebe5f` | **VERIFIED (`arch2a-s7`):** Front diffuse/GGX + frosted `Extra4.rgb` + Burley/HG backlit transmission. |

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
  - **CRITICAL WARNING on `pal1D` width (`3592426e:0073f4` / `standard:001cf4`):** Retail shifts by `BASE_LEVEL` (`d3[15:12]`, always `0` on D3D12 SRVs), NOT `levels - 1` (`LAST_LEVEL`) — always use `uint packedW = w;` directly from `pal1D.GetDimensions(0u, w, levels)`, or mipmapped 1D palettes collapse to Row 0 (white/untinted)!
  - **CRITICAL WARNING on `isBc5RgMask` (`RageMaterial.hlsli` + `hooks.rs`):** NEVER reject verified sRGB `schema_kind == 0` diffuse textures via `tc.b <= 1e-6` — pure-red/crimson/orange/yellow/green props (e.g. red duffel bag) routinely quantize `B = 0/255` and got replaced with neutral gray `(0.32, 0.31, 0.29)`! Detect genuine 2-channel BC5/R8G8/R16G16 mask maps cleanly via exact DXGI format (`33..=38 | 48..=52 | 82..=84`) in `hooks.rs` (`diff_is_non_albedo`).
  - **CRITICAL WARNING on `vb[+4]`:** On standard `schema_kind == 0` props, Byte 0 (`R`) and Byte 1 (`G`) are baked AO and Byte 2 (`B`) is the 1D palette column index — **NEVER multiply `vb[+4]` RGB onto diffuse albedo!**

### Known Root Causes of Missing Secondary-Ray Colors in RTXPT v2 (ALL FIXED `pass55–pass72`)
1. **1D tint ignored live entity row (FIXED `pass55`):** `RageGeometry.hlsli` now follows `t_EntityTintTable` (`t39`) → `t_TintRowTable` (`t40`) with barycentric interpolation.
2. **Vehicle/Boat procedural paint (`standard_vehicle_2lyr*`, FIXED `pass72`):** `RageEvaluateVehiclePaintGpu` now evaluates live GPU `t_VehPaintMat` (`t50`), `t_VehPaintFlags` (`t51`), `t_RageMatHeap` (`t49`) PRM & 2D_ARRAY LUTs directly from `vcol0.a` → `attr[+48]` `paintLutSrv` (primary, secondary, trim, matte, metallic, pearlescent, clearcoat — zero CPU-sidecar misses!).
3. **Per-entity live emissives, Ped 2D tint & 2-layer terrain (FIXED `pass72`):** live GPU `t_EntityEmissive` (`t54`), `t_PedTint2D` (`t55`), and `t_RageMatHeap` (`t49`) 2-layer terrain blending wired across PathTracer, ReSTIR PT, and `V2WaterReflCS`.
4. **Bug in `RageMaterial.hlsli` (`RageDecodePackedRoutingColor`, REMOVED `pass55`):** previously decoded `R[+0x58]` (RGB9E5 rigid-body velocity) as flat albedo.
5. **Glass/emissive tint (`word0 & 0x4000`, FIXED `pass55`):** `R[+0x5C..+0x63]` fp16x4 tint + `R[+0x40]` intensity + `R[+0x6C]` emissive SRV.
6. **D3D12 Raw SRV 4 GiB & 16B Alignment Invariant (`pass72`):** `write_raw_srv` MUST go through `crate::byteviews::srv` (`ID3D12Device15`) and `t50..t55` MUST use `write_raw_srv_aligned` (16B-aligned offset + 2-bit dword shift in `g_MiniConst.params.yzw`), because Darner host copies exceed 4 GiB and `t_VehInst` sits at 4B alignment (`0xa6ef384`).

### Known Ray Masks & Contracts (Verified)
- **Sun shadow ray (`1250dc0656b3c091`):** mask `0xE5` (`0xF5` on `isHairReceiver`), bit-13 check (`hitT < 0.04f` skip — NEVER `0.40f`, which leaked outdoor sun under furniture legs/cables/floor seams!), `0x3C000` (with explicit cutoff) / `0x3DA00` (without), foliage default cutoff `0.15` when `instanceId & 0x800000 != 0`. **NEVER** trace `FarSceneBVH (0xA0)` from `TMin = 0.5 m` or add `0x08|0x02` onto Direct Sun visibility rays — `FarSceneBVH` has solid SLOD walls without window cutouts and blocks sunlit interiors (`ch1-sarc0001`).
- **Interior weight stickiness (`PathTracerBridgeDonut.hlsli` + `PathTracerSurfaceBridgeDonut.hlsli`):** `g_DarnerPathInteriorWeight` stays sticky (`max(prev, secIw)`) across indoor `roomId == 0` props/legs/cables unless `g_DarnerLastScatterCrossedPortal` (0x1000 MLO portal or window transmission) was crossed — eliminates outdoor sun/sky leaks under furniture in both `Reference` and `NEE-AT`.
- **Local light shadow ray (`trace_shadow_rays` / `07c93bfb`):** mask `0xD5` (`hasRtShadow ? 0xD5u : 0xD4u` on `isHairReceiver` local lights `TMax <= 250 m` so `!hasRtShadow` raster-shadowed indoor lamps do not `30×` self-blackout recessed 2×2 hair cards), `CULL_BACK_FACING`, `hitT < 0.06f` bit-13 skip, owner-fixture self-shadow skip (`owner_key52/53`), `0x3C000`.
- **Reflection / scatter ray (`08e50a381bf0a55d`):** `CULL_BACK_FACING`, rejects shadow-only cards (`0x1A00`).
- **Tree impostor cards (`routeFlags & 0x130`):** opaque on shadow rays; exact retail `billboard_nobump` (`7f05ddab771799a9`) YCbCr decode (`t_RageAttributes[+16] = (Cb, Cr, smoothness, translucency)`, `[+48] = (depth, AO, Y)`, `[+12]` yaw-rotated normal, 8×8 atlas, `triangleIndex % 288` cross-card UVs) in `RageGeometry.hlsli::RageSampleTreeImpostorSurface` + `V2WaterRefl.hlsl`.
- **3rd TLAS (`view 2` / `t250`, e.g. `6d7fe7745ab9c6d8` view 2, `f22a76fc` view 2, `08e50a38` view 1):** Proven via RDNA2 ISA (`2007e47e:0018a8`, `b48d48f8:000620`, `3592426e:8445`) to be GTA VI's `0x1FFD` (8189) **vehicle-cabin / non-MLO special enclosure volume**, NOT an MLO building volume! MLO building shells (e.g. `ch1-sarc0001` `roomId = 161`) can carry `InstanceMask = 0x60` (`0x40|0x20`, zero `0x80` bit!), so `RageRayHitsMloShell` MUST trace `0xCAu` with `RAY_FLAG_FORCE_NON_OPAQUE` and filter strictly on `(w0 & 0x5100) == 0 && RageReadSecondaryRoomId != 0` inside `Proceed()`.
- **Far-World Occlusion & Window Glass Transmittance (`f22a76fc` + `b48d48f8`):** On Near `SceneBVH` misses, `traceVisibilityRay` (`isSkyNee` `TMin = 100 m`, `isSun` `TMin = 120 m`), `RageIsInteriorDistantLightBlocked`, and `Bridge::traceRay` trace `FarSceneBVH` (`t56`, `0xFAu`) so distant terrain/buildings/islands block horizon-skimming window rays without self-occluding on local SLOD boxes. Architectural `0x4000` window glass applies retail `~0.68×` transmittance on both visibility rays and unbiased stochastic bounce pass-through.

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
  - Sky cubemap `t_RageSkyA` (`R11G11B10_FLOAT`, `06bb6e72` slot 126 / `*scene+0x0FC0`, `b48d48f8` slot 117 / `*scene+0x0EA0`): **ALREADY IS GTA VI's live `128×128×6` composited Sky + Sunlit Volumetric Clouds + Distant Ground/Ocean cubemap** written every frame by the active 3-pass `cf7a9d32 → bf59ac28 → 7ec32976` (`CS_SkyRadianceCache_Camera_*`) pipeline (`(cloudInscatter + cloudTrans * skyOrGround) / 8.0`). Stored at `1 / g_LuxCompressionInfo[0].z` SI → multiply by live `sky_cube_inv_scale = g_LuxCompressionInfo[0].z` (`RING_INV_PRE_EXP` bytes `8..12`, verified live = `8.0`) × `pre_exp`, modulated by live `s48[+0x71C/+0x720/+0x728]` and `s0[+0x148..+0x154]` (`interiorSkyTint`) via `RageEffectiveEnvMapParams()`. *(Note: `slot 104/116` cloud cubes are high-altitude-only `rayOriginAlt > cloudBottomAlt`; what `06bb6e72:0x0d5c..0x2c48` / `b48d48f8:0x257c..0x55xx` adds over `t_RageSkyA` is a 2-slab analytical atmospheric + height-fog + rain + local-fog-volume integrator, NOT cloud raymarching.)*
  - Auto-Exposure (`00fae01469d3945d` = `PS_CalculateExposure`): reads ONLY `t_AvgLuminance(0,0).yw` (`dmask:0xa`). Retail `TL_PS_PBR_MATERIAL_STANDARD` + `ComputeSceneHistogramCS` meter **albedo-free luminance** (`lerp(rgbLum, L_spec + s0 * E_diff, cb[+0x78])`), NOT reflected RGB luminance. Under Arch 2A, `V2Stage3OpaqueOut.hlsl` writes an 8×8 `groupshared` tile-averaged `albedoFreeLum` into `primary_color.a` (leaving `.rgb` 100% untouched for DLSS-RR) so subsampled `Balanced`/`UltraPerf` `[0,0,0]` holes and dark-hair 1-spp zeros never flood Histogram Bin 0 of `ComputeSceneHistogramCS` or trigger `+5×..+6×` auto-exposure spikes during camera motion. Under legacy Arch 1, `V2SyncNativeHdrCS` demodulates primary opaque pixels (`t_RageDepth > 0`) by `u_RRDiffuseAlbedo + u_RRSpecAlbedo` (keeping sky `1.0×`), writes albedo-free luminance to `u_NativeHdrSync.a`, and feeds the `[20%, 92%]` trimmed band mean to `t_AvgLuminance.y`.
  - Sun irradiance: full unattenuated SI lux × `pre_exp`, with continuous Beer-Lambert `RageEvalCloudShadow(posW)` at every primary & bounce vertex.
  - Local lights (`512B` records) + Distant LOD lights (`92B` records, 2m spatial-hash deduplicated against local lights): scaled by `pre_exp`, minimum penumbra radius floor `0.035 m` (`rage_decode.rs`), `!has_rt_shadow && kind != 3` `r_min_no_clamp.clamp(0.015, 0.035)` (`execute.rs`), and exact `2561af95` Capsule inverse-square + `d45b2b89` Cube Gobo. **Exact `2561af95` Compute Camera Eye (`draw.rs`, `frame_inputs.rs`, `v9`):** reads `-eye_world` directly from `*table + 16*32` (`cb0[+0xC0..+0xCC]`, bytes `192..204`) in the exact same `2561af95` dispatch, storing `slot_eyes` on `RING_LIGHT_RECS` / `RING_CLOUD_MAT` / `SYNC_LOCAL_LIGHTS` and passing `live_eye_delta = live_compute_eye - stage3_eye_world` into `V2PatchLocalLightsCS` (eliminating cross-thread `presented()+1` eye skew at the root!). **Stage 6D GPU Frame-N Local-Light Patch (`V2PatchLocalLightsCS`):** snapshots live Frame-N GPU `*scene + 60*32` (`recs`) and `*scene + 63*32` (`cols`) in submission order (`apply_submit_patch`), decodes exact FP16 direction from `+0x14/+0x18` (`r14`/`r18`, NOT `Load3(+16)`!), applies `eyeDelta` to camera-relative positions, and patches Frame-N position, direction, tangent, spot cone, rect geometry, clip planes, color, and motion delta directly into `lights_buf` / `lights_ex_buf` / `light_clips_gpu` inside `LightsBaker::update_begin` BEFORE `ComputeWeights` (0-frame lag for moving vehicle headlights, ~0.005 ms).
  - **Distant Opaque (`> 150–268 m`, `hwDepth > 0 && ptDepth == 0`, `V2Stage3OpaqueOut.hlsl`, `v9`):** compiled on `$waterProfile` (`cs_6_9` + `DARNER_DXR12_OMM=1` on DXR 1.2) so inline `RayQuery` traces real Near `SceneBVH` (`TMax=520`, `0xF5`) + `FarSceneBVH` (`t56`, distance-scaled SLOD `TMin`, `TMax=4096`, `0xF5`) sun shadows, evaluates up to 128 distant LOD & far local lights packed at `t_CloudShadowParams[9..]`, applies exact `s48` sky distance/global scale, height-correlated Smith GGX direct BRDF, energy-conserving mip-5 HDR sky IBL (`Stage3EnvBRDFApprox2`), and `WETCOAT`/`CLEARCOAT` specular coat parity (zero fake `canopyAo`/`backlitOcc` heuristics!).
  - **Covered Exterior Walkways vs Sealed MLO Rooms (`g_DarnerPathInMloRoom`, `v9`):** separates strict MLO room membership (`t_RageStencil` bit 3 / secondary `roomId != 0`, used exclusively for `!crossedPortal` culled-wall sky rejection and interior WRS sky/sun culling) from `g_DarnerPathInteriorWeight` (`max(stencilBit3, t_RageInteriorMask)`, used for `r18` local light gating and `interiorSkyTint`), matching retail `b538852f`/`fd8393c7`/`f22a76fc`/`d45b2b89` so covered outdoor motel walkways/porches never darken.
  - **Forward Glass Ping-Pong Temporal EMA, 2nd-Bounce Water-in-Glass Reflections, `FarSceneBVH` SLOD Guard & Sealed MLO Enclosure (`V2WaterRefl.hlsl`, `resources.rs`, `root_sig.rs`, `execute.rs`, `v9`/`v9f`/`v9h`):** `V2GlassReflCS` uses dedicated `[w, h]` ping-pong `glass_refl_hist` (`RGBA16F`, `t28`/`u60`) + `glass_depth_hist` (`R32_FLOAT`, `t32`/`u66`, `UAV_PROBE_COUNT = 7`) reprojected via shifted `previousView.matWorldToClipNoOffset` (depth `<= 3%` + roughness `< 0.15` validated, exposure-rescaled, soft firefly-clamped, single-flip guarded on `presented()` across dual `[80, 88]` calls), exact `kind == 2` Capsule closest-point segment distance (gate bit 3), **true 2nd-bounce Near+Far TLAS reflections (`glass -> ocean -> yacht/trees/islands/sky`) inside `hitAnalyticOcean`**, `FarSceneBVH` `TMin = 100 m` (glass) / `120 m` (sun shadow) so coarse SLOD building boxes (`~11 cm` outside HD exterior glass doors!) never cause a black horizon cutoff above `R.z = 0`, and `GlassOriginIsInSealedMloRoom` (`+Z` + `>= 3/4` 45°-upward canopy rays hitting `roomId != 0` + portal/glass-skipping `+glassN` probe).
  - **NEE-AT Bounce-1 Coherence & SHaRC Invariants (`lights_baker.rs`, `V2LightsBaker.hlsl`, `V2SharcWorldAnchor.hlsli`):** `screen_space_vs_world_space_threshold = 0.025` (cleanly separates Vertex 0 `~0.001` from Bounce 1+ `>= 0.08`, giving Bounce 1+ all 5/5 global NEE candidates instead of wasting 3/5 on Vertex-0's local tile), `global_feedback_use_weight = 0.35`, Sun `R_eff = 1.10 m` (compensating `LightsBaker::ImportanceBooster` giving `kSphere` Sun `1×` vs `5×` sky / `9×` local lamps), and `V2SharcWorldAnchor.hlsli` rejects literal `[0,0,0]` SHaRC cache hits (`!any(radiance > 1e-5f)`).
  - **Native 360° + Adjacent-MLO-Room Local-Light Collector, True MLO `roomId` Tagging & Interior Clutter (`apps/darner/src/hooks.rs` `BVH_CODE_PATCHES`, auto-reverts on Stock):**
    - `DARNER_LIGHT_OMNI=1` (default): 5 verified NOP patches on System-1 384-light buffer `0x148FDC530` (`0x0327_DFB9`, `0x0327_E00E`, `0x0327_E069`, `0x04E6_919A`, `0x04E6_91F3`) + `SHADOW_TBL_STRIDE = 52_224` (`384 × 136B`) remove camera frustum & MLO-portal room culls while keeping 360° distance fade (`0x14327E130`) and 384-light heap eviction (`0x140228A10`).
    - `DARNER_MLO_ROOMID=1` (default): 3 verified byte patches in `CEntityDrawHandler::UpdatePerFrame` (`0x0008_EFD0` `F6 C2 40 75 0D -> 90 90 90 EB 0D`, `0x0008_F012` `0F 87 9F 00 00 00 -> 90×6`, `0x0008_F020` `0F 83 91 00 00 00 -> 90×6`) make GTA VI's own `compute_room_id` (`0x144F57030`) populate true non-zero `roomId` in `t_RageAttributes[+52] & 0x1FFF` and `interiorWeight = 1.0f` in `t_RageAttributes[+0]` for EVERY static indoor prop/table/couch/cabinet/rafter/lampshade (`+0` entities, `+0` VRAM), plus 1-byte 100% RT-only flag-4 portal unlock (`0x00A1_C5EA` `00 -> 01` sets bit 8 `0x100` in `CRenderPhaseRaytracing::GetScanFlags`, verified ONLY tested at `0x145240379`).
    - Interior angular clutter cull (`0x1400A8B99`): `cfg + 0x00..0x3C` is a 16-entry `f32[16]` per-`VIS_ENTITY_TYPE` table; interior bit-12 clutter uses **`cfg + 0x30` (slot 12)**, `0x28` (slot 10), and `0x3C` (slot 15) — all 3 lowered to `0.05°` (zero outdoor CPU cost; Stock revert copies the FULL `0x170` bytes back to both `scene + 0x140` and `scene + 0x2B0`!).
    - **Textured Area Lights (`512B +0x4C`, `d45b2b89640bf050`):** `RageLightClipData` (`240B`, `area_meta`) + live Frame-N `V2PatchLocalLights.hlsl` patching decode `rec[+0x4C][23:0]` (`Texture2D` on Spot/Rect e.g. `ch1-sarc0001` live Bink TV `li=3`, `TextureCube` on Point/Capsule), `rec[+0x54][16:9]` (`area_tex_diff_blend`), `rec[+0x74/+0x78]` UV scale/bias, `rec[+0x50]` mip scale, and `rec[+0x10][21:18]` mip count (`s_LinearClampSampler`).
    - **Clutter & Procedural Grass Truth (`c65d01ac` -> IMPLEMENTED `c68fc797e`):** GTA VI dynamically builds prop DXR BLASes on demand from `grmGeometry` VB/IB (`0x140291A00`, no baked BLAS files needed); `< 10 cm` asset-excluded props (`rt_flags == 0`) are promoted cleanly via 3 verified hooks in `hooks.rs` (`0x52EC7A0` `CBaseModelInfo::InitRaytracingFlags`, `0x5291290` `CEntity::InitPhaseVisFlags`, `0x32635FF` 35B zero-clobber near/interior `5m×5m` grid bypass stub <= `SLOT=48B`, `clutter_entities = 64`, `radius = 6.78 cm`, `+0.012 ms` BVH build, restoring crisp grounding shadows under tabletop lighter/remote/ashtray/mug). Procedural grass (`CGrassBatch`, `0xD66F8E78`) has **0** native `CS_RaytracingResolve` shaders (`CS_Grass_BatchCull` + Mesh Shaders only; `cfg + 0x164` controls DXR `InstanceID` bit 23 `0x800000` on instanced trees/bushes, NOT grass).
    - **100% GPU Emissive-Mesh Direct NEE-AT Extractor & O(1) MIS Hash (`1cb4d4c85`, `V2EmissiveExtract.hlsl`):** `MAX_BAKER_LIGHTS = 12288` (`MAX_EMISSIVE_TRIS = 4096`), `t65 = t_EmissiveGeomHash` (32 KiB 2048×16B), `DARNER_EMISSIVE_NEE=1` default. Extracts live-gated `t_EntityEmissive` (`instMult > 0.01`) + sidecar `emissiveSrv >= 16` emissive meshes directly into `LightsBaker` `TriangleLight` slots with exact D3D12 winding (`flipWinding = (det < 0) != ((instFlags >> 24 & 2) != 0)`), ping-pong temporal remap, and O(1) 8-probe hash lookup in `PathTracerSurfaceBridgeDonut.hlsli` for exact MIS pairing (`0.025–0.026 ms` GPU across all 9 scenes, exact 1:1 Reference parity, `-33%` `px>=15` flicker on `ch2-sarc0001`). **Never** emit `word0 & 0x4000` architectural windows as emissive NEE lights (`R[+0x40]` lo16 is optical data on clear glass!).
    - **Planar-Mirror Stage-3 Isolation (`7a2235746`, `draw.rs`, `dlss/rr/gbuffer.rs`):** GTA VI renders full-resolution (`1920×1088`) planar mirror G-buffers & depth buffers (e.g., `ch1-sarc0010` bathroom mirror). `gbuffer::latest_depth_title_for_gbuf0(g0_ptr, render, 6)` strictly pairs each Stage-3 draw's `g0_ptr` with its own `D32_FLOAT` depth buffer, and `draw.rs::handle_stage3_opaque` rejects reflected/sub-scissor planar mirror draws (`det3 < 0 || proj00 < 0 || sub_scissor`) BEFORE mutating any shared `frame_inputs` or DLSS-RR state!
  - **Arch 2A Half-Res 3×3 Underwater Seabed Pre-Filter (`V2WaterSeabedDenoiseCS` / `V2WaterSeabedApplyCS` in `V2GlassTransPrefilter.hlsl` + `V2FinalizeRrGuides.hlsl`):** Under Arch 2A, Stage 3 writes raw 1-spp underwater seabed into `primary_color` (`t424`), which retail half-res `cad2edef5ecea3ba` (`roots[1]+0x80`) blurs with 3 per-frame jittered taps and `PS_ResolveDeferred_0` Snell-refracts through waves before overwriting `mrtz = waterDepth`. Right before `cad2edef` dispatches, `draw.rs::try_denoise_water_seabed_before_trans` runs a lightweight half-res (`960×544`, `8 MiB`, `~0.04 ms` on water, `0.00 ms` dry) single-pass 3×3 depth-aware outlier-trimmed spatial filter + motion-reprojected temporal EMA (`water_seabed_hist[2]`) strictly on underwater quads (`waterDepth >= hwDepth * 0.998`), leaving dry pixels and `.a` (`albedoFreeLum`) 100% untouched. In `V2FinalizeRrGuides.hlsl`, water pixels NEVER stamp noisy refracted `stockCol` into `u_RRDiffuseAlbedo` (preserving clean Stage-3 G-buffer albedo when `hwDepth > 0`, constant dark albedo on deep open ocean).
  - **Per-Pass GPU Timestamp Profiler (`DARNER_PROFILE_PASSES=1` in `cardzones.rs`, `host.rs`, `execute.rs`, `lights_baker.rs`, `live_suite.rs`, `capture-v2-suite.ps1`):** Lightweight wait-free `ID3D12QueryHeap` per-frame canonical pass profiler (mean / p50 / p95 / max per pass on graphics & compute queues, immune to `host.rs:16527` 5s wipes and without `DARNER_CARD_TIMES`'s 4095 PSO stamps or collateral diagnostics), exporting `gpu_profile` directly into `suite-done.json` & `summary.json` plus `gpuprofile <frames> <out.json>` control IPC!
  - **Stage-6 `alphaResolve` Frosted-Glass Prefilter (`V2GlassTransPrefilter.hlsl`, `draw.rs::try_replace_glass_trans_prefilter`):** Retail GTA VI's 3 Stage-6 frosted-glass prefilter compute shaders (`2da4beb386509b77` `CS_AlphTransmissionPrefilterMip_610a2fad` 6-mip SPD with non-sequential `roots[1]` UAV offsets `+0xa0/+0xc0/+0x80/+0x100/+0x60/+0xe0`, `3d002bca51069e01` `BlurGaussianX`, `f753697c1c03772b` `BlurGaussianY`) apply nonlinear Karis weighting `rcp(luma * exposure + 1.0)` AND exclude `[0,0,0]` texels. On 1-spp Stage-3 Monte Carlo input (`70%` zeros + `1.1%` warm sunlit bounces), Karis deletes 99.5% of warm sunlight (14×–40× cold-blue collapse!). Under Arch 2A, `try_replace_glass_trans_prefilter` replaces all 3 with 100% unbiased linear `V2GlassTransPrefilter.hlsl` (`Mip 0` verbatim copy for crystal-clear glass, `Mip 1` sliding `4×4` linear box including `[0,0,0]` zeros, `Mip 2..5` linear `2×2` reductions, `BlurX/Y` 13-tap linear Gaussian `k = -6..+6`) via dedicated `glass_trans_rs` + 64-slot descriptor ring, matching 576-spp Reference within 0.4% and cutting frosted-window flicker below Stock. In `V2WaterRefl.hlsl` (`V2GlassReflCS`), `SharcGetCachedRadiance` is gated on `rough > 0.20f` so mirror-smooth glass (`microwave door`, `terrarium`, `clock`) never projects blocky 15-cm SHaRC hash voxels.
- **RAGE Passes Skipped Under RTXPT v2 (`mod.rs`):**
  - All screen-probe GI, bent-cone SSAO, irradiance cache, surface radiance cache passes.
  - All 31 RT shadow raytracers + 10 local tiled deferred shadow-mask rasterizers + **all 12 sun-CSM shadow-mask compute passes** (NEVER re-enable RAGE sun-CSM in a path tracer!).
  - All RT/SSR/voxel reflection resolves, planar mirror compute + mirror graphics draws, and orphaned combined-reflection temporal/gloss passes (`8c8c2931614f0d21`, `112d8fa8007c97d4`, `d8d977cfe2e84172`). When `1069ceb574bc92ca` (`sr_denoising:CS_TemporalResolveAlpha`) is skipped, `draw.rs::clear_alpha_resolve_output` zero-clears its output UAV (`roots[1]+80*4`, `u31`) so GTA VI's forward glass shader writes pure `0 + glassTrans * bg` into `primary_color` (`t_RageStockColor`) with zero stale RAGE reflection bleed.
  - **Live 5-Pass 3D Alpha Irradiance Volume (`*scene + 0x800`, `t135`) KEPT ACTIVE:** `36f04a4ed0ad1d9b` (`CS_GatherAlphaVBuffer_WithFar`), `3d121c93c7f9a057` (`CS_GatherAlphaVBuffer`), `b80cd30e37e3fa05` (`CS_ShadeAlpha`), `5964b734c70b91eb` (`CS_VarianceFilterAlpha`), and `0b922bb75dab88ed` (`CS_SpatialFilterAlpha`) are kept active in BOTH `mod.rs::classify_rage_shader` AND `mod.rs::should_skip_rage_compute_for_level` (verified by unit tests at skip levels 1 and 2). GFX10 ISA of `b80cd30e` verified it reads only live `*scene` inputs (`0x1a0/0x1e0/0x280/0x3a0/0x480`) with zero retired RTGI dependencies, supplying 100% live near-camera (`< 128 m`) ambient irradiance to `CS_TransmissionVolumetrics` (`5dc3b259`) and alpha/smoke.
  - **Live 12-Pass Retail Water Transmission & SSS Pipeline (`water_shading:CS_Transmission*`) KEPT ACTIVE (ZERO Fake Jerlov!):** All 12 passes (`5dc3b25986622949`, `6f225b641c5b0708`, `c7fd991b910dc7fe`, `cad2edef5ecea3ba`, `6871d6e4b3ac9a10`, `a10179ab7eda0dc3`, `926c46bab3b86bd6`, `bf111839da8168bc`, `1aa247ed3653b616`, `9e27bded35fe7c33`, `5c79138e77a33090`, `0dec87e3f4dc77a5`) run live using GTA VI's 4 world-space Leonida Keys biome/optical maps, live caustics, live 4-cascade hardware Sun CSM (`t436` `roots[1]+0xC0`), live cloud shadow (`t147` `*scene+0x680`), heightfield shadow (`t216` `*scene+0x8A0`), live `t_RageWater` foam/zone byte (`roots[1]+0x1C0`, `v23 = ((u8 & 63)/63)^2` blends wake/surface foam into `sigma_s/sigma_t`), and live `t135` + `t31` sky SH.
    - **Verified `t81` Sun-Shadow Mask Contract (`PS_ResolveDeferred_0` `roots[1]+0x160`, `960x544 R8G8_UNORM`):** `5dc3b25986622949` does NOT read `CS_DownsampleAlphaShadowMap` (`t81`); it evaluates live Sun CSM + cloud shadow + heightfield shadow directly. `draw.rs::clear_water_sun_shadow_output` (`191ecaed` `+0x7C0`), `clear_water_sun_shadow_downsampled` (`roots[1]+0x0`), and `clear_water_resolve_sun_shadow_srv` (gated strictly on `is_enabled()`, NEVER `is_armed()`!) all cleanly zero-clear the deferred sun-shadow mask (`[0,0,0,0]`) so `PS_ResolveDeferred_0..3` never injects unshadowed direct sun specular while `V2SkyHandoff.hlsl` adds exact Near+Far TLAS Beckmann sun specular.
    - **Exact Retail Seabed Composite (`cad2edef5ecea3ba` `0003e8..0005d0`, `000d64..000d94`):** `u53 = preExp * (volInscatter + seabed * volTransmittance)` where `seabed` comes from `primary_color` (`t424`), which `V2SyncNativeHdrCS` zeroes on opaque `hwDepth > 0` once `has_rtxpt_avg_lum()` is true (`bridge_flags` bit 15). `draw.rs` captures live half-res `t426` (`volTransmittance.rgb, validWeight`, `roots[1]+24*4`) into `t_WaterTrans2D` (`t57`). `PathTracerBridgeDonut.hlsli` traces primary underwater seabed rays ONLY where live `t_WaterTrans2D` has visible transmittance (`wt.a > 1e-4 && max(wt.rgb) > 0.015`, keeping deep ocean zero-cost), and `V2SkyHandoff.hlsl::SampleWaterTrans2D` performs the exact `t426.a`-weighted 2×2 bilinear upsample (preventing non-water `(1,1,1,0)` edge halos!) to composite `stockCol + (sunSpec + ptSeabed * T_water * (1 - specGuide)) * T_aerial` (skipping `seabedTerm` during the 4-frame switch warmup when `primary_color` is still populated)!
  - **Water Reflections (`V2WaterRefl.hlsl`) & Unified Glass-Over-External-Background (`PathTracerSurfaceBridgeDonut.hlsli` + `V2SkyHandoff.hlsl`):**
    - `V2WaterReflCS` clamps `R.z >= 0.005` without `waveVis` darkening (eliminating black horizontal zebra stripes on back-tilted ocean wave troughs), traces Near TLAS → live 10 km `FarSceneBVH` (`t56`) → Far-SSR → Sky, and reprojects Far-SSR hit positions into frame N-1 `g_Const.previousView.matWorldToClip` (`bridge_flags` bit 15) before sampling frame N-1 `fr.output_color` (`t_RageStockColor`).
    - When primary `glassInFront` covers live water, pure sky (`hwDepth == 0`), or distant beyond-Near-TLAS geometry (`bgDist > 220 m`), `PathTracerSurfaceBridgeDonut.hlsli` sets `transAlbedo = 0` (`dominantDeltaLobe = 2`) so unmodified RTXPT traces ONLY pure 3D Fresnel glass reflection (`F_glass * L_refl_interior`) into `u_OutputColor[px]`, and `V2SkyHandoff.hlsl` composites `ptGlassRefl` + the EXACT unified water / 4K-cloud / distant-island (`t_AerialTrans2D`) radiance (matching open air 1:1 across glass door edges with zero fake mirror or double-applied `glassTrans`, and updating `u_RRDiffuseAlbedo` + fallback glass guides cleanly!).
  - **Live `Stock ↔ NEE-AT` Switching & G-Buffer Lockstep Invariants (`mod.rs`, `queue.rs`, `execute.rs`, `lights_baker.rs`):**
    - Live profile switches are queued in `PENDING_PROFILE` and committed strictly at `queue::present()` (`commit_pending_profile`) so no frame ever runs half-Stock / half-RTXPT.
    - `execute.rs` evaluates `reset_history` BEFORE reading `prev_view` / `prev_cam_data` / `prev_rr_view` (so switch Frame 0 uses zero-delta `cur_view` and immediately seeds `engine.prev_view = Some(cur_view)` for Frame 1), clears all 3 SHaRC UAV buffers (`sharc_hash_entries`, `sharc_accumulation`, `sharc_resolved`) on `sharc_reanchor || reset_history`, resets `prev_output_pre_exp` and `lights_baker.env_baked_once / last_env_bake_frame / last_env_cube_ptr`, and gates `V2SyncNativeHdrCS`'s opaque zero-clear on `frame_inputs::has_rtxpt_avg_lum()` (bit 1 of `sync_mini.y`) so GTA VI's `00fae01469d3945d` auto-exposure never meters pitch-black during the 4-frame switch warmup!
    - `gbuf0..2`, `gbuf_extra3`, `gbuf_extra4`, and `gbuf_wetness` ALL route through `crate::dlss::input_resource(list, res_ptr)` (matching Stock `dlss/rr.rs::prepared_texture`) so Xbox format-aliased placed transient G-buffer targets (`crate::texture::alias`) and `NON_PIXEL_SHADER_RESOURCE` layout synchronization (`crate::list::uses`) always execute before RTXPT v2 samples `t20..t26, t38`. `Extra3/Extra4/GBuffer5` use a self-verifying lockstep matcher that matches verified `*scene` pointers (`+0x0FA0/+0x13C0/+0x0DA0`) against `rr::gbuffer::latest(depth_title)` MRT slots `3..6` at runtime, logs the first 4 frames, caches each verified slot index once positively identified, and then resolves that exact slot in lockstep with `depth_title` (never guessing MRT3/4/5 order!). `mod.rs` also clears `RTXPT_AVG_LUM` on any `Mode` transition (`m == 0 || prev.0 != m`, e.g. `Stock <-> Ultra <-> Reference`).
  - Volumetric aerial perspective (`577248728544d74b` / `e9f044cc2135ac16`): `draw.rs` captures live half-res `t_AerialTrans2D` (`roots[1]+0x0060`) at `t42`, and `V2SyncNativeHdrCS` zeroes `primary_color.rgb` on opaque pixels (`hwDepth > 0`) once `has_rtxpt_avg_lum()` is true so `stockCol` carries pure volumetric inscatter without a `1/(1-T)` feedback loop; `V2SkyHandoff.hlsl` then composites distant beyond-BVH opaque pixels (blimp, far islands) as `surfLit * T.rgb + stockCol.rgb` (and `ptGlassRefl + (surfLit * T.rgb) * glassTrans + stockCol.rgb` behind glass).
  - Direct-boot glass transmittance (`dlss.rs`): `rr::color_guides::note_targets` runs even when `Mode != Off` so `has_glass_trans = true` from frame 0 (never waiting for a Stock frame!).
  - All 14 RAGE `subsurfacescatter` compute passes (`6f3102255ddcda63`..`f8e2389f6320108d`), `e3bcc5316b65b7b0` (skin tiled deferred pixel pass), and 4 deferred opaque lighting `TL_PS_*` pixel passes (`48e74d16cbfa45e3`, `1702071f810bed34`, `1cd9bc634417a981`, `a9a0b814cd938ec0` — **`-1.0 ms` in `draws`**).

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
  - `MaxPayloadSizeInBytes = 80` (exact `sizeof(PathPayload)`), **`-DRTXPT_USE_APPROXIMATE_MIS=0` on ALL shaders (`Fill`, `SHaRC Train`, `Reference`)** — **Hard Correctness Invariant (`pass78`):** upstream `PathTracerHandleHit.hlsli:319-323` with `ApproxMIS=1` omits the `surface.neeTriangleLightIndex == NEEAT_INVALID_LIGHT_INDEX` (`0xFFFFFFFF`) guard and attenuates 100% of GTA VI emissive mesh indirect bounces (warm indoor lamps, TVs, curtains) by `~0.016×` (98.4% energy loss -> severe indoor blue shift!), while `ExactMIS=0` matches unbiased Reference within `0.002 R/B` at zero FPS loss. SHaRC `6×6` grid + `terminate_threshold = 2.5` + `scene_scale = 35.0` + `bounce_count = 5` / `diffuse_bounce_count = 3` + sky early-out, `Preset::Full` `nee_candidate_samples = 5`, `nee_full_samples = 1`, `BuildLayers` primary `TMin = max(TMin, gbufDist - 0.38 m)`, `DARNER_ENABLE_FORENSIC_PROBE=0` in release shaders.
- **Descriptor & Memory Optimizations:**
  - Persistent 4-ring descriptor slices inside GTA VI's `HostHeap` (0 per-frame `SetDescriptorHeaps` WFI stalls).
  - ReBAR `GPU_UPLOAD` / VRAM buffers, dirty-chunk `material_sidecar` sync, `RG16F` motion vectors, lazy `ref_accum`, targeted UAV barriers in `rt.rs`, `-all_resources_bound`, `WaveMatch` ReSTIR PT duplication, envmap quadtree amortization.

---

## 8. Fast Iteration & Live Hot-Reload Workflow

1. **Interactive Session (Unlocked Menu, Starts in NEE-AT Full + DLSS-RR Debug Overlay):**
   ```powershell
   & .\Darner-rtxpt-v2\scripts\play-v2-scene.ps1 -Scene bridge-water
   ```
   Writes `rtxpt_v2_mode = neeat` to `menu_style.ini` and `frame_rate = unlimited`, `upscaler = dlss`, `upscaler_mode = performance` to `settings.ini` — NO env locks, so F1/F10 live mode switching (`Stock ↔ NEE-AT ↔ Balanced ↔ ReSTIR DI+GI ↔ ReSTIR PT ↔ Reference`) always works!
   - **DLSS-RR Development Debug Overlay (Always Enabled by Default, Opt-Out `-NoRrDebug`):** `play-v2-scene.ps1` loads `Game\.tmp\dlss-rr-debug\nvngx_dlssd.dll` (`310.9.16.0` dev SDK). Use in-game hotkeys to inspect raw DLSS-RR inputs directly:
     - `Ctrl+Alt+F11` (1×): fullscreen details view
     - `Ctrl+Alt+F11` (2×): multi-window guide grid (`ParamColor`, `DiffuseAlbedo`, `SpecularAlbedo`, `Normals`, `Roughness`, `ParamDepth`, `ParamMotionVector`, `SpecularMotionVector`, `TransparencyLayer`)
     - `Ctrl+Alt+F12`: cycle individual guide views fullscreen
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
4. **Closed-Loop Exact 360° Yaw & Pitch In-Motion + Flicker Harnesses (`verify-360-harness.ps1`, `verify-5bugs-repro.ps1`, `score-5bugs.ps1`, `live_suite.rs`):**
   - Runs ALL quality modes (`NEE-AT`, `Balanced`, `UltraPerf`, `Stock`, `Reference`) in **one single session** with exact closed-loop live camera-yaw (`spin <deg> <shots> <prefix> <speed>`, `spinErr < 0.8°`) and closed-loop camera-pitch (`pitch <target_deg> <shots> <prefix> <speed>`, auto stick-sign & physical stop detection) plus 8-frame static flicker, binary dumps, and 1-pixel GPU hardware probe (`probe <x> <y> <out.json>`).
   - Examples:
     - `& .\Darner-rtxpt-v2\scripts\verify-360-harness.ps1 -Scene ch2-sarc0001 -Tag v6`
     - `& .\Darner-rtxpt-v2\scripts\verify-5bugs-repro.ps1 -Tag after5`
