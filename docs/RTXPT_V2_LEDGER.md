# RTXPT v2 Engineering Ledger (`Darner-rtxpt-v2`)

> **Persistent source of truth** across all sessions and context compactions.
> Read this file before touching any RTXPT v2 shader, Rust pipeline, or capture script.

---

## 1. Hard Working Rules (Non-Negotiable)

1. **Always Decompile Before Fixing Shaders (Subagent Rule):**
   Whenever a shader/material does not behave like Stock GTA VI, **always** dispatch a read-only `research` subagent to locate and decompile the relevant GTA VI DXIL/ASM shader(s) and return clean, complete **pseudocode** + exact descriptor/G-buffer/buffer layouts. Never guess constants, roughness floors, tint multipliers, or ad-hoc heuristics.
2. **Fix Structural Root Causes — Zero Symptom Patching:**
   Never add per-scene or per-object-type band-aids (e.g., "special hack for red cars" or "special hack for one doormat"). Fix the underlying bridge layer so every object/scene using that RAGE mechanism works globally.
3. **Never Mix Performance Changes and Visual Changes in One Build/Run:**
   Benchmark performance commits cleanly on their own against an identical visual baseline; verify visual fixes cleanly on their own.
4. **Fast Single-Scene Verification First — No Blind Multi-Scene Suites:**
   Never run a 7- or 9-scene capture suite until a single targeted scene (or live hot-reload test) proves the fix 100% visually and in logs. Only run a full suite when explicitly requested or at a final milestone.
5. **Interactive Startup via Saved Settings (Never Lock Menu Options with Env Vars):**
   - `play-v2-scene.ps1` writes `rtxpt_v2_mode = neeat` into `menu_style.ini` and `frame_rate = unlimited`, `upscaler = dlss`, `upscaler_mode = performance` into `settings.ini`, and removes the corresponding `DARNER_*` env vars so every F1/F10 menu option stays unlocked and live-switchable.
   - `capture-v2-suite.ps1` boots in **NEE-AT Full** (`DARNER_RTXPT_V2=ultra`, `DARNER_RTXPT_V2_PROFILE=neeat`) so intro sequences are visible in NEE-AT Full and OMM bakes during the intro before cycling through the suite.
   - Default to **no pause/freeze** (`-FreezeFrame` off by default in `capture-v2-all9.ps1`) so live jitter, water, clouds, and motion vectors remain representative of real gameplay.
6. **Repository & Build Hygiene:**
   - Never edit `RTXPT-v2/` or `RTXPT/`.
   - Always rebuild **both** DXR 1.1 (`scripts/build-rtxpt-v2-shaders.ps1`) and DXR 1.2 (`scripts/build-rtxpt-v2-shaders.ps1 -Dxr12`) after any `.hlsl`/`.hlsli` edit.
   - Add `// SAFETY:` comments to every `unsafe` block. Never run workspace-wide `cargo fmt`.

---

## 2. The 5 Structural Bridge Layers (GTA VI RAGE <-> NVIDIA RTXPT v1.9.0)

| Layer | Responsibility | Status | Verified Truth / Open Root Cause |
| :--- | :--- | :--- | :--- |
| **A. Secondary-Ray Hit Reconstruction** | `RageGeometry.hlsli` + `RageMaterial.hlsli` + `draw.rs` (`t49..t55`) + `hooks.rs` (`0x4EE0570` / `0x6A87C0`) | **COMPLETE & VERIFIED (`pass55`, `pass72`)** | **100% Retail Stage-2 GPU Material Resolve (`pass72`):** Disassembled retail `Game\shaders.rpf` GFX10 ISA across 1,004 `CS_RaytracingResolve` shaders; bound all 7 unified `*scene` live GPU tables zero-copy at `t49..t55` (`t_RageMatHeap` 174 MiB `only_held=true`, `t_VehPaintMat` `76B`, `t_VehPaintFlags` `100B`, `t_VehInst` `1580B`, `t_VehDecal` `64B`, `t_EntityEmissive` `24B`, `t_PedTint2D` `48B`) via `crate::byteviews::srv` + 16B-aligned raw SRVs (`write_raw_srv_aligned`, live strides + dword shifts in `g_MiniConst.params.yzw`). `RageEvaluateVehiclePaintGpu` evaluates primary/secondary/trim/matte/metallic/clearcoat + 2D_ARRAY LUTs + PRM directly from GPU memory; live GPU `t_EntityEmissive`, `t_PedTint2D`, and 2-layer terrain blending active across PathTracer, ReSTIR PT, and `V2WaterReflCS`. Zero FPS cost (`car-palms` NEE-AT `36.5 FPS` vs Stock `35.4 FPS`; `bridge-water` `23.8 FPS` vs Stock `23.6 FPS`). |
| **B. Primary-Surface Materials & Skin SSS** | `RageMaterial.hlsli`, `StandardBSDF.hlsli`, `V2SkinSss.hlsl`, `hooks.rs` (`0x3266DC3`) | **VERIFIED (`pass60–pass72` — 3×/6× ZOOM + GPU PROBES)** | **Puddles (`05a8a301`), Palm fronds (`matId 2/5/27`), Hair/Beards (`matId 6`), Skin SSS (`matId 29`), and Eyes (`matId 21/22`) all verified side-by-side vs Stock:** (1) Live 6,144B `t_RageSssProfiles` (`*scene+0x5A0`) verified in mm (`prof 4` sclera `0.40 mm`, `prof 6` Jason `1.80 mm`, `prof 8` Lucia `1.50 mm`, `invD_B=256.5`, `flags=1`); 100% of skin/eye pixels hit live profiles (`live_prof_px == active_sss_px`). (2) `V2SkinSssCS` uses exact `Extra4.b^2` `sssStrength`, exact `flags==1` full-albedo split, exact mm Burley kernel + analytical center-pixel `CDF(r_pixel; d)` (zero red fringe on Lucia `prof 8`), and SIGNED `u_RRSssGuide`. (3) Backlit ears (`Extra4.a > 0`) fixed (`pass72`) to use live `t_RageSssProfiles[profId]` millimeter `invD_mm`/`backOffsetGamma`/`min..maxBackOffset_mm` at exact `1.0×` retail scale (removing bogus `* 5.0f` and 6× oversized hardcoded `d_rgb` that clipped backlit ears yellow-orange). (4) Eyes (`matId 21/22`) verified at 6× zoom on Jason & Lucia. (5) Hair/beards verified crisp with zero ginger-orange crown wash. |
| **C. Lighting, Sky & Distant Handoff** | `mod.rs` (RAGE skip list), `V2SkyHandoff.hlsl`, `frame_inputs.rs`, `draw.rs`, `host.rs` | **VERIFIED (`pass60`, `pass70–pass71`)** | All 12 RAGE sun-CSM passes skipped (`mod.rs`). **Exposure & Sky (`pass60`):** live `g_LuxCompressionInfo[0].z` sky scale + albedo-free luminance metering in `V2SyncNativeHdrCS`. **Opening-Scene Water & Temporal Flicker (`pass70–pass71`):** retail-disassembled full water pipeline (`TL_PS_PBR_MATERIAL_STANDARD` -> `CS_GatherAlphaVBuffer`/`CS_ShadeAlpha` `s0:t135` -> `CS_TransmissionVolumetrics_Tiled` -> `CS_Transmission_ce7846c1` `cad2edef5ecea3ba` `u53` at `roots[1]+64*4` -> `PS_ResolveDeferred_0..3`). Fixed all 4 root causes structurally: (1) added `RtxptV2SubmitPatch` (`Vec` in `host.rs`) + `rtxpt_v2_graphics_submit` sync + monotonic `water_frame_index` to `record_water_reflections`; (2) retired starved water transmission (`5dc3b259`, `6f225b64`, `c7fd991b`, `cad2edef`) and orphaned temporal alpha/combined-reflection passes (`b80cd30e`, `5964b734`, `0b922bb7`, `8c8c2931`, `112d8fa8`, `d8d977cf`) while zero-clearing `cad2edef5ecea3ba`'s `u53` UAV in `draw.rs`; (3) composited RTXPT v2's path-traced seabed (`u_OutputColor[px]`) + Beer-Lambert coastal volume scattering (live `t_EnvMap` + cloud/TLAS-shadowed sun) in `V2SkyHandoff.hlsl`. Verified on `bridge-water` direct NEE-AT boot `f10..f24` & `Stock->NEE-AT` `f75..f84` (zero pitch-black ink, zero flicker) and `water-deck` (`FlkAbsD=1.41` vs Stock `1.44`, `25.6 FPS`). |
| **D. Denoiser & Repro Tooling** | DLSS-RR guides, `live_suite.rs`, Live DXIL Hot-Reload | **DONE & VERIFIED** | Live DXIL Hot-Reload (`reload.stamp`, 30-frame poll) built into release `darner.exe`; `play-v2-scene.ps1` starts unlocked in NEE-AT Full via saved `menu_style.ini`; `DLSSD.ScreenSpaceSubsurfaceScatteringGuide` (`u74`) wired cleanly in `dlss.rs`. |
| **E. Performance (Zero-Visual-Loss)** | `hooks.rs`, `omm_baker.rs`, `host.rs`, `execute.rs`, `rt.rs`, `mod.rs`, shaders | **VERIFIED (`pass73–pass74`) — FULL HD BVH + MATCHES OR BEATS VANILLA STOCK!** | **Vanilla Stock 100% isolated** (`hooks.rs`/`rt.rs`/`mod.rs`). Eliminated both GPU bloat (`-2.5 ms` GPU: HLSL de-bloat `-52%` RGS / `-45%` SHaRC CHS, `MaxPayload=80B`, ApproxMIS, SHaRC 6×6 + `terminate=1.5`, unified DXR 1.2 `0x400u` 2-state OMM shadows, retired 8 water-vol + 14 SSS + 4 deferred `TL_PS_*` passes) AND the `+4.5 ms` `SceneBVH` CPU wall (kept Stock Tier-2 `grid_cell_m=5.0` & `cull_deg=1.5` -> `entity_count 4212 -> 2000` while restoring full HD 3D trees `proxy_flags=0`/`impostor_cull_deg=2.5`/`0x3264C25` + HD static LODs `high_lod_cap=128`/`lod_scale=1.8`/`range_m=220` + Ped/MLO/Vehicle HD LOD0 for only `~0.2–0.4 ms`!). **Verified (`pass74` HD BVH, 4K DLSS-RR, ReBAR ON):** `bridge-water`: Stock `30.0 FPS` vs **NEE-AT `29.0 FPS`**, **Balanced `29.9 FPS`**, **UltraPerf `31.3 FPS`**; `car-palms`: **NEE-AT `39.5 FPS`**, **UltraPerf `44.6 FPS`** (100% palm frond shadows restored); `ch2-sarc0003`: **NEE-AT `34.9 FPS`**, **UltraPerf `39.0 FPS`** (100% 3D reflected trees restored). |

---

## 3. Verified Decompiled GTA VI Truths (Do Not Regress)

- **Puddles / Wetness (`05a8a301c0003780.pixel.asm`):**
  - `GBuffer5` lives at `*scene + 0x0DA0` (`1920x1088 fmt=28`), bound at `t38` (`t_RageWetness`).
  - `gbuf0.rgb` ALREADY has porosity darkening baked in — **never** darken `gbuf0.rgb` again!
  - `wetCoat = saturate((1 - gbuf5.a) * (255.0 / 128.5))`, `puddleMask = smoothstep(0.99, 1.0, pow(saturate(N_wet.z), 10.0) * wetCoat)`, `r_wet = lerp(r_base, 0.14 * (1 - puddleMask), wetCoat^2)`.
  - Two-lobe BSDF (`DARNER_BSDF_CLASS_WETCOAT = 3`): wet substrate attenuated by `1 - F_water * wetCoat` + smooth dielectric water coat (`F0 = 0.02`, `r_wet`).
- **Skin Dual-Lobe Specular (`01999631eaafe981.pixel.asm`):**
  - `rough1 = 1 - gbuf1.r` (no artificial floor), `rough2 = extra4.g`, `lobe2Mask = 1 - gbuf2.a`, shared `F0 = gbuf2^2 * (2 - gbuf2^2)`, `lerp(spec1, spec2, 0.25 * lobe2Mask)`.
  - Backlit SSS uses live `t_RageSssProfiles[profId]` millimeter `invD_mm`/`backOffsetGamma`/`min..maxBackOffset_mm` at `1.0×` retail scale + modified HG phase `0.171820074 * (0.75 * (1.25 + V·L)^-1.5 + 2.0)`.
  - Front-lit lateral SSS (`V2SkinSssCS` + signed `u_RRSssGuide` `u74`) and HD LOD0 ped shadows (`0x3266DC3` + ped sun cone) are all implemented & verified (`pass60–pass72`).
- **Hair (`a944b2f732760372.pixel.asm`) — Full Deep-Dive in [`HAIR_MENTAL_MODEL.md`](HAIR_MENTAL_MODEL.md):**
  - Verified (`pass60–pass66`): preserves `T_strand` (`ignoreExistingTangent = false`), 72/28 diffuse/spec importance sampling, Stock `5 mm` `TMin` + `85%` solid `0x01` + `2–4 mm` `N_head` lift, `N_head` macro shadowing + grazing Fresnel rim, without binding the 4 heavy 3D LUTs in the megakernel.
- **OMM Baker (`omm_baker.rs`):**
  - Must keep per-task barriers around `BuildRaytracingAccelerationStructure` for `OPACITY_MICROMAP_ARRAY` and committed buffers (concurrent un-barriered `OPACITY_MICROMAP_ARRAY` builds sharing `scratch_buf` hung NVIDIA driver with `0x887A0006` at DRED `op 31`).
  - Livelock fix (`wants_scan(bottoms_gen)` + `SEEN_FRAME_TOLERANCE = 16` + `MAX_BAKES_PER_FRAME_WARMUP = 16`) converges all 384–843 foliage BLASes cleanly.
- **Frozen-Frame Sync (`host.rs` + `execute.rs`):**
  - `HostList::mark_rtxpt_v2_graphics_submit()` ensures `GRAPHICS <-> COMPUTE` fence ordering works even on frozen frames.
