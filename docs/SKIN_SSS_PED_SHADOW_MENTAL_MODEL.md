# GTA VI Skin SSS & Ped Shadow Mental Model & Engineering History (`Darner-rtxpt-v2`)

> **Status:** **IMPLEMENTED (`pass56`) — VERIFYING AT 3× ZOOM ON `bridge-water` & `ch2-sarc0000`.**
> **Purpose:** Complete reverse-engineering & historical reference for GTA VI's Human Skin (`matId == 29`), Screen-Space Subsurface Scattering (`PS_SSSResolve_44ece319`), Ped Sun Shadow Cone (`cb[12]`), and Ped `SceneBVH` LOD (`rt_ped_collect` `0x143266D10`), explaining why character shadows remained hard, plastic, and blocky through `pass54-exact-ports` — and how to fix all 4 root causes structurally.
> See also: [`RTXPT_V2_MENTAL_MODEL.md`](RTXPT_V2_MENTAL_MODEL.md), [`RTXPT_V2_LEDGER.md`](RTXPT_V2_LEDGER.md), and [`HAIR_MENTAL_MODEL.md`](HAIR_MENTAL_MODEL.md).

---

## 1. Exact GTA VI Human Skin & SSS Architecture (Verified from Retail ISA & DXIL)

Verified directly from retail `Game\shaders.rpf` (`TL_PS_PBR_MATERIAL_SKIN_42ad1e50`, `PS_SSSResolve_44ece319` / `e070816c3b889df0`, `CS_SSSTileClassification/Prefilter/Dilate`), `01999631eaafe981.pixel.asm`, `002e93a6cc2aa355.compute.hlsl`, `1250dc0656b3c091.compute.dxil`, and `ffd9788ba9fec033.compute.dxil`.

### 1A. Primary G-Buffer Decode (`matId == 29`, `matFlags == 8224 = (1<<13)|(1<<5)`)
| Buffer | `*scene` Offset | Channels | Exact GTA VI Decoded Meaning |
| :--- | :--- | :--- | :--- |
| **`GBuffer0`** (`t20`, sRGB) | `+0x0920` (`2336`) | `.rgb`, `.a` | Linear skin albedo `baseAlb`; `matId = round(a*255) & 31 == 29`. |
| **`GBuffer1`** (`t21`) | `+0x1240` (`4672`) | `.r`, `.gba` | Primary specular lobe roughness `rough1 = 1.0 - gbuf1.r` (no artificial floor!). Oct24 world normal `N`. |
| **`GBuffer2`** (`t22`) | `+0x0BC0` (`3008`) | `.rgb`, `.a` | Shared specular `F0 = gbuf2^2 * (2 - gbuf2^2)`. `.a` → `lobe2Mask = 1.0 - gbuf2.a`. |
| **`Extra3`** (`t25`) | `+0x0FA0` (`4000`) | `.r`, `.g`, `.ba` | **6-bit Baked Cavity/Socket AO (`PS_DeferredPedTexturedNC_e02782fe @826C`, `TL_PS_PBR_MATERIAL_SKIN @0690/@5D68`):** When `(Extra4.r & 0x80) != 0` & `(Extra3.r & 0x80) != 0`, `bakedAO = (Extra3.r & 63) / 63.0` (eye sockets, nostril rims, lip crease, ear folds; Stock applies `indirectDiff *= bakedAO`, `indirectSpec *= pow(bakedAO, 0.25)`). When `bakedAO == 1.0`, bit 7 = `0` and `Extra3.rg` encodes tangent-space micro-normal `N2` (`0x3F, 0x3F` = identity `N2 == N`). `.ba` = 16-bit entity ID. |
| **`Extra4`** (`t26`) | `+0x13C0` (`5056`) | `.r`, `.g`, `.b`, `.a` | **`.r`:** `sssProfileId = uint(r*255) & 127` (0..127), bit 7 (`0x80`) = `bakedAO < 1.0`.<br>**`.g`:** secondary skin GGX roughness `rough2` (Jason `0.576`, Lucia `0.463`).<br>**`.b`:** **`sqrt(sssStrength)`** (`PS_SSSResolve_44ece319 @0A58`: **`sssStrength = Extra4.b * Extra4.b`** — Jason `0.561`, Lucia `0.821`! NEVER read `.a` for front-lit SSS!).<br>**`.a`:** **Backlit thinness `[0..1]`** (`0.0` on thick cheeks/nose, `> 0` ONLY on thin ears/nostril rims; drives `1250dc06` `backOffset` push along `-N`!). |
| **`GBuffer5`** (`t38`) | `+0x0DA0` (`3488`) | `.rgb`, `.a` | Sweat / wetness normal (`Oct24 N_wet`) blended onto `N` by `wetCoat = saturate((1 - gbuf5.a) * (255 / 128.5))`. |

### 1B. Dual-Lobe Skin Specular + MRT0/MRT1 Split (`TL_PS_PBR_MATERIAL_SKIN_42ad1e50` / `01999631eaafe981`)
- **Dual-lobe GGX specular** (already ported & verified in `RageMaterial.hlsli:400-423` + `StandardBSDF.hlsli:88-107`):
  - Lobe 1: `rough1 = 1 - gbuf1.r`, Lobe 2: `rough2 = extra4.g`, shared `F0 = gbuf2^2 * (2 - gbuf2^2)`, combined via `lerp(spec1, spec2, 0.25 * lobe2Mask)` with Turquin multi-scatter energy compensation.
- **MRT Split (`@6218..@62B4`) — Critical for Crisp Pores + Soft Diffuse SSS:**
  - **`SV_Target0` (`MRT0`, RGBA16F HDR):** receives **dual-lobe GGX specular + non-SSS ONLY** so fine skin pores & specular highlights are **never** blurred!
  - **`SV_Target1` (`MRT1`, `R32_UINT`):** receives **skin diffuse irradiance ONLY** (pre-multiplied by `sqrt(albedo)` when `profileFlags & 2`), custom-packed as **3× 10-bit truncated FP16** (`& 0x7FE0`) + 2-bit validity mask.

### 1C. 48-Byte Live SSS Profile Table (`*scene + 20*32` in CS / `+0x5A0` in PS, stride 48B)
```hlsl
struct RageSssProfile48B {
    float3 invD_mm;         // +0..+11 : 1.0 / Burley_d_rgb (1/mm; R < G < B so red scatters farthest!)
    float  worldRadius_mm;  // +12     : max scatter scale in mm (scaled by Extra4.a)
    float4 _reserved16;     // +16..+31
    uint   profileFlags;    // +32     : bit 1 (& 2) = split sqrt(albedo) pre/post scatter
    float  backOffsetGamma; // +36     : backlit shadow-ray inward push exponent
    float  minBackOffset;   // +40     : min backlit inward offset (m)
    float  maxBackOffset;   // +44     : max backlit inward offset (m)
    // Backlit ray push (1250dc06 %2809..%2853):
    //   backOffset = lerp(minBackOffset, maxBackOffset, pow(1.0 - Extra4.a, backOffsetGamma));
    //   backRayOrigin = posW - N * backOffset;
};
```

### 1D. Stock GTA VI 4-Pass Screen-Space SSS (`PS_SSSResolve_44ece319` / `e070816c3b889df0`)
Stock GTA VI executes:
1. `CS_SSSTileClassification_be29fabb` (8×8 tile classify + 4×4 validity bitmask).
2. `CS_SSSPrefilterFull_892603fe` (unpacks `MRT1` + linear depth into 4-level `RGBA16F` mip chain).
3. `CS_SSSDilateFull_MipMaps_ae0509e1` (boundary dilation across mips 0..3 so silhouette taps never bleed background).
4. `PS_SSSResolve_44ece319` (`e070816c3b889df0`) / `PS_SSSResolve_bd146321` (`3fda18401a281695`): **exact Golubev (SIGGRAPH 2018) / Christensen-Burley (2015) Importance-Sampled Normalized Diffusion**, additively blended (`ONE, ONE`) onto `MRT0`:
   - `radius_mm = prof.worldRadius_mm * sssScale`, `invD_mm = prof.invD_mm / sssScale`.
   - Adaptive `N ∈ {0, 4, 8}` taps with dual temporal Interleaved Gradient Noise (`jitterR`, `jitterPhi`).
   - Exact inverse-CDF disk sampling (`G = 1 + 4u(2u + sqrt(1 + 4u^2))`, `rNorm = 3 * ln((1 + G^-1/3 + G^1/3) / (4u))`).
   - Reconstructs 3D view-space position at each tap → true 3D Euclidean distance `dist3D_mm` rejects depth jumps cleanly!
   - Evaluates exact `R_rgb(dist3D_mm) * invPdf` (`exp2(-dist3D_mm * invD_mm / ln2) + exp2(-dist3D_mm * invD_mm / (3*ln2))`) → warms shadow boundaries with red/orange subsurface bleed while keeping pores sharp!
   - Feeds exact pre/post-SSS luminance delta to **`DLSSD.ScreenSpaceSubsurfaceScatteringGuide`** (`color_guides.rs:623-650`) so DLSS-RR preserves the soft SSS glow instead of re-sharpening it back to hard G-buffer edges!

### 1E. Stock GTA VI Dedicated Ped Sun Shadow Cone & Terminator Bias (`ffd9788ba9fec033` & `1250dc0656b3c091`)
- `*scene + 70*32` provides **TWO** sun shadow cones:
  - **`+176` (`cb[11]`):** World sun cone half-angle.
  - **`+192` (`cb[12]`):** **Wider dedicated PED sun cone half-angle** — Stock lerps toward `cb[12]` whenever G-buffer `isPed` (bit 3) or ped shadow mask (`*scene + 59*32`) is set!
- Stock also applies a smooth-normal terminator bias along `N`: `max(baseBias * (1 + distScale) * (1 - (N·L)^4), 0.0025 * dist)`.

---

## 2. Exact 4 Root Causes of Hard, Plastic & Blocky Ped Shadows in RTXPT v2

| # | Root Cause (Verified in Disassembly & Source) | Visual Symptom |
| :--- | :--- | :--- |
| **1** | **`rt_ped_collect` (`0x143266D10`) & `SelectPedComponentDrawable` (`0x1402A8970`) are UNHOOKED in `hooks.rs`!**<br>`rt_scene_collect` (`0x1432628CD`) dispatches peds (`etype == 0x15 \|\| 0`) directly to `0x143266D10`. Inside `0x143266DC1`:<br>`ped_bvh_lod = max(entry_lod, *(u8*)(pedDraw + 0xCC))`.<br>`hooks.rs` hooked `rt_vehicle_collect` (`0x6A8870`) to force LOD0, **but never hooked `rt_ped_collect`!** So even when `0x22C3E0` sets `entry_lod = 0`, `rt_ped_collect` overrides it right back up to coarse SD (`[comp+0x18]`) or LD (`[comp+0x00]`) triangles! Furthermore, when `lod_mask_ptr == NULL` at `0x22C3E0`, `hooks.rs:4378` passes `NULL` through → `0x14022C481` sets `entry_lod = 7`! | **Blocky, faceted triangle shadows** on character noses, cheeks, eye sockets, arms, and shoulders (G-buffer renders HD LOD0 `[comp+0x30]`, while `SceneBVH` casts shadows from coarse SD/LD triangles!). |
| **2** | **Zero Skin Shadow-Terminator Bias / `TMin` (`PathTracerSurfaceBridgeDonut.hlsli:697`, `PathTracerBridgeDonut.hlsli:555-586`):**<br>Curved primary skin (`matId == 29`) uses `ShadowTerminatorK = 0.03`, sub-mm `faceN` origin offset, and **ZERO** shadow-ray `TMin` (only hair, veg, and thin cloth got `TMin` clearance). | Adjacent flat BVH triangles on noses/arms protrude across grazing shadow rays where `dot(N_smooth, L) > 0`, creating hard faceted self-shadow polygons. |
| **3** | **Missing Live Ped Sun Cone (`rt_cone = None` & `ang_ped` Discarded):**<br>All 7 `pass54` logs show `rt_cone=None` (falling back to razor-hard `1.0744°` from `s48`), because `draw.rs:5679` missed capturing `*scene + 70*32` on active passes — AND `frame_inputs.rs:2332` explicitly threw away `ang_ped` (`\|(ang_clear, _, ...)\| ang_clear`)! | Sun shadow edge across faces, noses, and arms is razor-sharp instead of Stock's soft ped sun penumbra (`cb[12]`). |
| **4** | **Zero Front-Lit Lateral Skin SSS + `sss_guide: None`:**<br>`mod.rs:1001` skips `PS_SSSResolve` (`e070816c`, `3fda1840`), `execute.rs:3261` passes `sss_guide: None` to DLSS-RR, and `StandardBSDF.hlsli` only implements **backlit-only** (`wo.z < 0`) transmission. | Front-lit shadow edges (nose bridge onto cheek, arm/deltoid terminator in `bridge-water`) look like **hard opaque plastic** with zero warm subsurface bleed across the terminator. |

---

## 3. Chronological History of Skin SSS & Ped Shadow Attempts in `Darner-rtxpt-v2`

| Pass / Transcript | User Feedback / Symptom | What Was Tried | Why It Failed / Partial Result |
| :--- | :--- | :--- | :--- |
| **Early RTXPT v2 (`pass30–pass46`)** | General skin look + BVH LOD hooks | Added `hooks.rs` `0x22C3E0` (`bvh_scene_add_entity_detour`) and `0x6A8870` (`rt_vehicle_collect`) to promote BVH meshes to LOD0; treated skin `matId == 29` as single-lobe `StandardBSDF` with an arbitrary `roughness >= 0.26` floor. | Vehicles got LOD0 in BVH, **but peds were missed** (`rt_ped_collect` `0x3266D10` overrode `entry_lod` back to SD/LD!). Skin looked sweaty/oily in spots and completely lacked SSS. |
| **`pass51–pass53` (`dc6ef2de`)** | Oily/sweaty skin sheen on Jason & Lucia + hard shadows on characters | Tweaked `matId == 29` roughness/sebum heuristics and added translucent skin `0x01` hair-shadow transmittance (`65%`). | User rightly pushed back: *"Waarom zit je huid sebum te tweaken? Port de GTA 6 shader!"* — tweaking roughness never fixed specular accuracy OR hard/blocky shadows. |
| **`pass54-exact-ports` (`eff9bdf7`)** | Port exact `01999631eaafe981` Skin BRDF | Decompiled `01999631eaafe981.pixel.asm` and ported **exact dual-lobe GGX specular** (`rough1 = 1-gbuf1.r`, `rough2 = extra4.g`, `lobe2Mask = 1-gbuf2.a`, `F0 = gbuf2^2*(2-gbuf2^2)`, `gbuf5` sweat normal blend) + **backlit-only** Burley transmission (`wo.z < 0`, modified HG phase). | **Skin specular became 10/10** (zero oiliness/sweatiness!), **BUT** user reported for the 4th time (with `bridge-water` photo proof) that nose/face/arm shadows were STILL hard, plastic, and blocky — because `01999631` relies on `PS_SSSResolve`, `cb[12]` ped sun cone, and HD LOD0 ped BVH! |
| **Current Decompile (`93fa6334`)** | *"De shadows op de karakters zijn keihard alsof het hard plastic is EN blocky — hoe pakt GTA 6 dit aan?"* | Disassembled `PS_SSSResolve_44ece319` RDNA2 ISA, `rt_ped_collect` (`0x143266D10`), `SelectPedComponentDrawable` (`0x1402A8970`), and `ffd9788b` sun cone logic. | **All 4 structural root causes proven 1:1** (see §2) — zero guesswork left! |

---

## 4. Clean Structural Implementation Plan (Zero `RTXPT-v2/` Edits)

1. **Ped BVH HD LOD0 (`apps/darner/src/hooks.rs` + `crates/darner-game/src/hooks.rs`):**
   - Hook `rt_ped_collect` (`0x3266D10`) / `SelectPedComponentDrawable` (`0x2A8970`) to force `ped_bvh_lod = 0` when `ped_bvh_lod <= 2` on `main_scene` (so `[comp + 0x30]` HD LOD0 is used whenever resident, keeping RAGE's native `test r11, r11; je` fallback to `[comp + 0x18]`).
   - Fix `lod_mask_ptr == NULL` pass-through in `0x22C3E0` (`bvh_scene_add_entity_detour`) so peds never fall back to `entry_lod = 7`.
2. **Curved Skin Shadow-Terminator Bias & `TMin` (`PathTracerSurfaceBridgeDonut.hlsli` + `PathTracerBridgeDonut.hlsli`):**
   - On primary `matId == 29` skin hits: raise `ShadowTerminatorK` from `0.03` to `0.15` (Chiang/Estevez curved-terminator smoothing), add smooth-normal origin offset scaled by `(1 - saturate(dot(N, L))^4)` + camera distance (`0.004..0.012 m`), and grant skin shadow rays `TMin = 0.008 m` so adjacent flat BVH triangles cannot self-occlude smooth curved noses/arms.
3. **Live Ped Sun Cone (`draw.rs`, `frame_inputs.rs`, `V2LightsBaker.hlsl` / `PathTracerBridgeDonut.hlsli`):**
   - Capture `*scene + 70*32` (`cb[11]` world + `cb[12]` ped sun cone) on active/skipped RT shadow dispatches, keep BOTH `sun_half_angle_rad` and `ped_sun_half_angle_rad` in `FrameSnapshot`, and apply `ped_sun_half_angle_rad` when sampling sun shadow rays on `matId == 29` / ped surfaces.
4. **Native-Parity Golubev-Burley `V2SkinSssCS` + `DLSSD.ScreenSpaceSubsurfaceScatteringGuide`:**
   - Capture GTA VI's live 48B SSS Profile Buffer (`*scene + 20*32` / `+0x5A0`, 128 × 48B) in `frame_inputs.rs`.
   - Record diffuse-only skin radiance cleanly (separating specular so crisp pores are NEVER blurred).
   - Run `V2SkinSssCS` right after `PrepareDLSSRRGuides` (before `V2SkyHandoffCS` & DLSS-RR) using the exact Golubev 2018 inverse-CDF disk kernel + 3D view-space distance rejection + `sqrt(albedo)` split, update `u_OutputColor`, and write the **SIGNED** R16F luminance delta to **`fr.rr_sss_guide`** passed into `dlss.rs` (`sss_guide: Some(...)`)!

---

## 5. Exact Retail Eye Shader Contract (`TL_PS_PBR_MATERIAL_EYE_42ad1e50_Wrapped`, `matId == 21/22`)

Verified directly from retail RDNA2 ISA (`@0xB1A6516`, 12,782 lines) and 12 live `material_audit.json` eye captures:
- **`Extra3.r` bits `[0..5]` (when bit 7 `0x80` set):** **Baked Eyelid / Eye-Socket AO** (`eyeAO = (u8 & 63) / 63.0` — `0.317..0.556` on Jason's & Lucia's sclera/iris under the eyelids!). Stock multiplies direct light by `saturate(eyeAO + 0.2)`, indirect diffuse by `saturate(eyeAO + 0.5)`, and indirect specular by `saturate(pow(eyeAO, 1.5) + 0.25)`.
- **`Extra4.b` (`Extra4.g & 8 == 0`):** exact **`irisMask`** (`0` = sclera, `1` = iris/pupil).
- **`GBuffer2.a`:** `corneaCoatW = 1.0 - gbuf2.a` (`1.0` in all captures). Outer cornea is a smooth wet clearcoat (`F0 = 0.04`) over matte sclera (`fUnder = 0`) and pupil-crushed / metallic-attenuated concave iris (`pupilRamp = saturate((luma - 0.002) * 333.33)`).
- **Sclera SSS:** `matId == 21/22` carries `RAGE_MAT_SSS (1 << 5)` and participates in `PS_SSSResolve` (`scleraMask = 1 - irisMask`).

## 6. Live Capture Notes (`draw.rs`)
- On Performance / Series S preset, `RTShadowTrace32` (`1250dc06` / `ffd9788b`) never dispatches — GTA VI dispatches **`a1b20bc47e3c9597`** (`draw.rs` section `4a`), which binds the exact same `*scene + 70*32` dual sun-cone CBV (`cb[11]` world + `cb[12]` ped sun cone).
- **`t_RageSssProfiles`** (48B stride) is bound every frame on **`01999631eaafe981`** (`TL_PS_PBR_MATERIAL_SKIN_42ad1e50`) at **`*scene + 0x5A0` (`45 * 32`)** (`draw.rs:3408`).
- **`DLSSD.ScreenSpaceSubsurfaceScatteringGuide` (`color_guides.rs:891`):** MUST be **SIGNED** `SssLuma(after) - SssLuma(before)` (NEVER `abs(...)`!).

---

## 7. Live GPU Readback Verification (`pass57–pass66`, Verified 2026-12-23)

Live 6,144-byte GPU readback of `t_RageSssProfiles[0..15]` (`*scene + 0x5A0` on `05a8a301c0003780`) confirmed exact Christensen-Burley (2015) **millimeter (`mm`)** units:

| Profile | Character / Surface | `w0.xyz` (`invD_mm`, `1/mm`) | `w0.w` (`worldRadius_mm`) | `w1_16` (`d_rgb`, `mm`) | `flags` (`+32`) | Backlit (`+36..+44`) |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `0` | OFF / Default | — | `1e-5` | — | `0` | — |
| `4` | Eye Sclera | `[2.500, 4.105, 4.105]` | `0.40 mm` | `[0.40, 0.244, 0.244]` | `0x1` | — |
| `6` | Jason Skin | `[0.556, 2.880, 4.561]` | `1.80 mm` | `[1.80, 0.347, 0.219]` | `0x1` | `gamma=1.30`, `min=0.0005 m`, `max=0.040 m` |
| `8` | Lucia Skin | `[0.667, 39.807, 256.509]` | `1.50 mm` | `[1.50, 0.025, 0.004]` | `0x1` | `gamma=1.30`, `min=0.0005 m`, `max=0.040 m` |

### Critical Verified Findings (Do Not Regress)
1. **`flags == 0x1` (Jason & Lucia):** Full-albedo split — prefilter divides by `baseAlb`, Burley integrates raw diffuse irradiance, resolve multiplies back by full `baseAlb` (`flags == 2` = `sqrt(albedo)`, `flags == 0` = none).
2. **Lucia `invD_B = 256.5 mm⁻¹`:** Bounds check in `SssLoadProfile` MUST allow `< 1000.0` (earlier `< 50.0` rejected Lucia's live profile!), AND `V2SkinSssResolveCS` MUST include the analytical inner-pixel Burley integral `cdfCenter = 1 - 0.25*exp(-rPx/d) - 0.75*exp(-rPx/(3d))` so sharp green/blue channels (`0.025 mm` / `0.004 mm`) never underflow and create a red-only chromatic fringe on hair shadows.
3. **Backlit Ear NEE Selection (`StandardBSDF.hlsli::evalPdf`):** `PathTracerNEE::EvalSampleWeight` weights candidates by `max3(Li) * evalPdf(wi, wo)`. Keeping `base.pDiffuseTransmission = 0` for GI while returning `0.08 * skinBackTrans * |wo.z| / PI` in `evalPdf` for `wo.z < -kMinCosTheta` lets direct backlit sunlight penetrate thin ears/nostrils (`Extra4.a > 0`) without shooting GI rays into the hollow skull.
4. **Eye Sclera & Upper Eyelid (`RageMaterial.hlsli` + `V2SkinSss.hlsl`):** Sclera uses `profile 4` (`0.40 mm`, NOT `profile 0` which is OFF!), and `matId == 21/22` applies physical upper-eyelid sphere shadow `lerp(1.0, 0.50, smoothstep(-0.08, 0.42, n.z))` (replacing skipped forward `ped_standard_eye_cap_decal`).
