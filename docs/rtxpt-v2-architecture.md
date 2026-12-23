# RTXPT v2 — Clean Architecture Specification

## Core Principle
**GTA VI provides the 3D world; unmodified NVIDIA RTXPT v1.9.0 + NVIDIA DLSS Ray Reconstruction do 100% of rendering and denoising; GTA VI performs tonemapping and HUD.**

Zero custom ReSTIR-GI rewrites, zero 3,000-line post-PT composite overrides, zero per-scene (`isIndoorRoom`) or per-material hacks, and **zero modifications** to upstream `RTXPT-v2/`.

## Strict Layer Boundaries

### 1. Rust Frame Input Extraction (`crates/darner-gpu/src/rtxpt_v2/`)
- `abi.rs`: Byte-exact Rust mirrors of upstream `RTXPT-v2` `SampleConstants`, `PathTracerConstants`, `SimpleViewConstants`, `PolymorphicLightInfo`, `NEEAT::ControlData`, `SharcConstants` (compile-time & unit-test size/offset assertions).
- `frame_inputs.rs`: Immutable per-frame `FrameInputs` snapshot captured strictly in GPU submission order:
  - Camera (`view`, `prev_view`, jitter, `eye_world`, `delta_camera_world`)
  - Primary raster G-buffer (`GBuffer0..2`, `Extra3`, `Extra4`, `Depth`, `Motion`)
  - RT acceleration structures (`SceneBVH`, `instance_descs`, `t_RageRouting`, `t_RageAttributes`, `positions_pool`)
  - Lighting (`SkyCube`, directional sun + transmittance LUT + cloud shadow map, 512B local lights + 16B HDR colors + 136B shadow table)
  - Exposure (`t_TitleExposure` + live `InvPreExposure` buffer)
- `dumper.rs`: 1-shot **Offline Raw Frame Dumper** (`DARNER_RTXPT_V2_DUMP=<dir>`) writing 1 frozen frame's GPU inputs (`meta.json`, G-buffers, lights, shadow table, camera/exposure, stock HDR) so translation bugs are debugged offline in `< 1 s` without relaunching GTA VI.
- `offline_verify.rs`: Sub-second `cargo test` harness verifying RAGE 512B light decoding, 136B shadow table decoding, G-buffer → `StandardBSDF` parity against GTA VI's decompiled `d45b2b89` / `002e93a6`, and RR guide invariants on dumped frames.
- `resources.rs`, `pipelines.rs`, `execute.rs`: Clean D3D12 root signature, PSOs/RTPSO, and exact official NVIDIA RTXPT pass graph.

### 2. Minimal HLSL Bridge (`crates/darner-gpu/shaders/rtxpt-v2/`, target < 1,000 lines total)
Overrides only the `Donut` bridge headers via DXC `-I` include precedence while compiling **100% unmodified** upstream `RTXPT-v2` shaders:
1. `RageMaterial.hlsli`: Single Source of Truth decoding GTA VI G-buffer (`d45b2b89` / `002e93a6`) → `StandardBSDFData` (albedo, F0, roughness, metallic, emission, thin translucency). Identical for V-buffer, PathTracer, and DLSS-RR guides.
2. `RageGeometry.hlsli`: Exact `t_RageRouting` (116B) + format-53 packed IB + UV/smooth-normal/albedo/alpha-test decoder + GTA VI visibility/scatter ray contracts (`1250dc0656b3c091` sun `0xE5` + bit-13, `trace_shadow_rays` local `0xD5` + `CULL_BACK_FACING` + owner-ID + `0x3C000`, `08e50a381bf0a55d` reflection `CULL_BACK_FACING`).
3. `RageLighting.hlsli`: Exact GTA VI `2561af9577c47289` light attenuation, clip planes, spot beam, rect barn doors, gobo, and volumetric cloud shadow evaluation.
4. `PathTracerBridgeDonut.hlsli` + `PathTracerSurfaceBridgeDonut.hlsli` + `Bindings/*.hlsli`: Minimal implementation of upstream `Bridge::*` + `DarnerV2PrimaryVBuffer.hlsl` (populate `DenoisingLayer[0]` via `RageMaterial.hlsli`) + 1-pixel diagnostic probe (`DARNER_RTXPT_V2_PROBE=x,y`).

### 3. Official NVIDIA RTXPT Pass Graph (Exact `AdvancedSample.cpp` order)
1. `EnvMapImportance` (`RTXPT-v2` official)
2. `PrimaryVBuffer` (`gbuffer` mode) OR `BuildLayers` (`bvh` mode — A/B oracle!)
3. `SharcUpdate` + `SharcResolve` (`RTXPT-v2` official)
4. `PathTracerFill` (`PT_DENOISING_LAYERS_FILL`) OR `PathTracerReference` (`DARNER_RTXPT_V2=reference`)
5. `DenoiseSpecHitT` (`RTXPT-v2` official, 2-pass ping-pong)
6. `PrepareDLSSRRGuides` (`RTXPT-v2` official, unmodified!) → outputs `u_OutputColor`, `u_RRDiffuseAlbedo`, `u_RRSpecAlbedo`, `u_RRNormalsAndRoughness`, `u_RRSpecMotionVectors`, `u_SpecularHitT`, `u_Depth`, `u_MotionVectors`
7. **Direct NGX DLSS Ray Reconstruction** in `dlss.rs` (bypassing legacy `rr::gather()` completely) → output straight into GTA VI's HDR target before tonemapping/HUD!

## Milestones
- **M1 (Offline + Primary Oracle):** Clean ABI + `frame_inputs` + 1-shot frame dumper + `PrimaryVBuffer` & `PathTracerReference` (`DARNER_RTXPT_V2=reference`) compiling and passing offline tests.
- **M2 (Full Standard RTXPT + Direct DLSS-RR):** `Fill` + `SHaRC` + `NEE-AT` + `DenoiseSpecHitT` + `PrepareDLSSRRGuides` → direct NGX DLSS-RR.
- **M3 (Verify on `car-palms` & `ch2-sarc0001`):** Run 1-shot frame dump + live `Reference` vs `Direct DLSS-RR` comparison; verify chrome (`CP-02`), indoor lamps (`ch2-sarc0001`), and speckles with zero hacks.
