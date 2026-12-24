# GTA VI Hair Mental Model & Complete Engineering History (`Darner-rtxpt-v2`)

> **Status:** **COMPLETE & VERIFIED (`arch2a-hair19`, 2026-12-24) — 1:1 Retail Dual Direct/Indirect 4-LUT Hair + `ssHairVis` + Exact Local-Light Karis/Macro/Mask Parity Verified Across 4 Scenes (`ch2-sarc0001`, `car-palms`, `ch1-sarc0001`, `ch2-sarc0006`) at `1.49×–2.24×` Stock FPS & 0 DRED!**
> **Purpose:** Complete, zero-loss technical reference synthesizing every decompilation of GTA VI's hair shaders (`a944b2f732760372` NoDir & `e5a6ec7657990b89` Directional Sun), exact live LUT bindings (`t60..t63`), the exact dual direct/indirect architecture (`g_DarnerNeeIsDirectLight`), and live verification results.
> See also: [`RTXPT_V2_MENTAL_MODEL.md`](RTXPT_V2_MENTAL_MODEL.md) and [`RTXPT_V2_LEDGER.md`](RTXPT_V2_LEDGER.md).

---

## 1. Exact GTA VI Hair G-Buffer & Secondary-Ray Encoding (`matId == 6`)

### 1A. Primary G-Buffer Layout (`a944b2f732760372.pixel.asm:120-414, 702-839, 1273-1296`)
Verified 1:1 against `RageMaterial.hlsli:155-221, 336-355`:

| Buffer | `*scene` Offset | Channels | Exact GTA VI Decoded Meaning |
| :--- | :--- | :--- | :--- |
| **`GBuffer0`** (`t20`, sRGB view) | `+0x0920` (`2336`) | `.rgb`<br>`.a` | Linear hair base albedo `baseAlb` (drives Chiang absorption `log2(baseAlb)`, `LUT2`, `LUT3`, and indirect diffuse).<br>`matId = uint(round(a * 255)) & 31` (`== 6` for hair, `kRageMatFlags[6] = 128 = RAGE_MAT_HAIR`). |
| **`GBuffer1`** (`t21`) | `+0x1240` (`4672`) | `.r`<br>`.gba` | Smoothness → `rawRough = 1.0 - gbuf1.r`.<br>**Oct24 per-strand shading normal `N_strand`** (**NOT** tangent!). Lower 12 bits `p & 0xFFF` = `X`, upper 12 bits `(p >> 12) & 0xFFF` = `Y` (verified in `a944b2f7:335-359` & `002e93a6:173-184`; note `dlss/rr/convert.rs:116` has X/Y swapped!). |
| **`GBuffer2`** (`t22`) | `+0x0BC0` (`3008`) | `.r`<br>`.a` | Specular cavity curve: `x2 = r*r; f0 = x2*(2 - x2); specCavity = max(0.5, saturate(21.5234489 * f0))` (`21.5234489 = 1 / 0.0464609563`). Used for indirect IBL `F0_hair = specCavity * 0.0464609563` (air, IOR 1.55) or `0.0058352621` (underwater, IOR 1.165).<br>`gbuf2.a` = **backlit / shadow-wrap translucency strength `[0, 1]`** (used in `macroFactor` when in shadow, L5645-5655). |
| **`Extra3`** (`t25`) | `+0x0FA0` (`4000`) | `.ba` | 16-bit entity/object ID `objId = (uint(a*255)<<8) | uint(b*255)` (`65535` = static world). **NEVER sky visibility!** |
| **`Extra4`** (`t26`) | `+0x13C0` (`5056`) | `.r`<br>`.g`<br>`.ba` | **`.r` + `.g[4..6]`:** 8-octant 2D angle in Duff-2017 ONB of `N_strand` reconstructing unit strand tangent **`T_strand` ⊥ `N_strand`** (L702-824).<br>**`.g[0..3]`:** 4-bit **`hairAO`** (`0..15`, `hairAO = (g8 & 15) / 15.0`), driving dual-scattering density `0.4*hairAO + 0.5` and indirect diffuse AO.<br>**`.ba`:** Oct16 **smooth macro head/limb normal `N_head`**. |
| **Stencil/Flags** | `+0x06C0` (`1728`) | `asuint(G)` | `bits 0..2 == 5`: subtype selecting `N_strand` over `N_head` for `N_macro` (rim/caustics). `bit 3`: AO override flag. |
| **Underwater Mask** | `+0x07A0` (`1952`) | `Texture2D<U32>` | 1-bit-per-row vertical pixel bitmask: switches Fresnel `F` from `LUT1.r` (`0.046461`, air) to `LUT1.g` (`0.005835`, underwater). |

### 1B. Exact `T_strand` Duff-2017 ONB Decode (`a944b2f7:702-824` == `RageMaterial.hlsli:168-184`)
```hlsl
uint  g8     = (uint)round(saturate(extra4.g) * 255.0f);
float hairAO = (float)(g8 & 15u) * (1.0f / 15.0f);
float s      = 0.70710678f * saturate(extra4.r);
float c      = sqrt(saturate(1.0f - s * s));
bool  swapUV = ((g8 >> 4u) & 1u) != 0u;
float u      = swapUV ? c : s;
float v      = swapUV ? s : c;
if (((g8 >> 5u) & 1u) != 0u) u = -u;
if (((g8 >> 6u) & 1u) != 0u) v = -v;

float sgn  = (N_strand.z >= 0.0f) ? 1.0f : -1.0f;
float invZ = rcp(sgn + N_strand.z);
float b    = N_strand.x * N_strand.y * invZ;
float3 e1  = float3(sgn * N_strand.x * N_strand.x * invZ - 1.0f, sgn * b, sgn * N_strand.x);
float3 e2  = float3(b, N_strand.y * N_strand.y * invZ - sgn, N_strand.y);
float3 T_strand = normalize(u * e1 + v * e2);
float3 B_strand = normalize(cross(T_strand, N_strand)); // NOTE: ShadingData::B() = cross(N, T) = -B_strand!
```

### 1C. Secondary-Ray Hair (`SceneBVH` / `t_RageRouting` / `hooks.rs`)
- **Instance mask `0x01`** is 100% exclusive to ped strand hair & beard (`routeFlags == 0x0008`, `diffSlot == 0` for pure strand cards).
- **`apps/darner/src/hooks.rs:3826-3859`** (`0x4EE0570` `rt_build_hit_record`): reads live ped hair dye CBV at `[ctx + 0x38]` (`c0[0..2]` = root RGB, `c1[0..2]` = tip RGB, `max(c0, c1)`), packs as RGB10 into `sidecar.spec2Srv`, sets `flags |= 1 << 7` (`hasCbvTint`).
  - Verified live in `pass54` logs (`bridge-water.log:451`, `car-palms.log:549`): Jason's hair dye CBV = **`[0.07451, 0.05098, 0.03922]`** (warm dark brown linear RGB).
- **`RageMaterial.hlsli:804-813, 909-960, 1044-1048`**: secondary rays use `cbvTint * strandMod * 0.70` (textured) or `cbvTint * 0.65` (untextured strand hair; fallback `(0.06, 0.045, 0.03)`), `metallic = 0`, `roughness = 0.42` (or `specS.g * 0.75` clamped `[0.24, 0.48]`), `specularF0 = clamp(0.03 + diff * 0.04, 0.024, 0.050)`.

---

## 2. Exact 5 GTA VI Hair Dual-Scattering LUT Textures (`*scene` Table)

All 5 LUTs live in `*scene` (`roots_ref(false)[0]` on deferred lighting dispatches such as `559d9f01` / `05a8a301` / `a944b2f7`) as `View::Placed` static textures, resolved via `crate::texevents::lookup(&view)` in `draw.rs:5056-5147` and bound to `t39..t42` in `execute.rs:2323-2334` (Global RS & RTXDI RS):

| LUT | `*scene` Offset | Slot | Live Dims & Format | Bound in RTXPT v2 | Sampling UVW (`a944b2f732760372.pixel.asm`) | Channel Meanings |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **LUT #1** (`t_HairLut1_FresnelPath`) | `+0x0960` (`2400`) | 75 | `Texture2D` **`256 × 2`** `R16G16B16A16_FLOAT` (`fmt=10`) | `t60` (`MAT_TABLES+11`) | `(saturate(sinTheta_o^2), 0.5)` (L1136) | `.r = F_air(sin²θ_o)`, `.g = F_water(sin²θ_o)`, `.a = L_path(sin²θ_o)` |
| **LUT #2** *(Area Scatter — **NOT CAPTURED**)* | `+0x0BA0` (`2976`) | 93 | `Texture2D` `256 × 16` (16³ atlas) | **NOT BOUND** | 3D trilinear in `baseAlb.rgb` (L1140-1166, 1251-1310) | `.rgb / PI` for area-light diffuse hair scatter `(1 - F) * LUT2(baseAlb) / PI` |
| **LUT #3** (`t_HairLut3_DualScale`) | `+0x09C0` (`2496`) | 78 | `Texture3D` **`256 × 32 × 8`** `R16_FLOAT` (`fmt=54`) | `t61` (`MAT_TABLES+12`) | 3 scalar lookups: `(baseAlb.{r,g,b}, 0.4*hairAO + 0.5, rawRough)` (L2498-2503) | `.r` = per-channel dual-scattering energy/multi-scatter gain `dualScale.rgb` |
| **LUT #4** (`t_HairLut4_LongM`) | `+0x0D60` (`3424`) | 107 | `Texture3D` **`32 × 32 × 32`** `R16G16B16A16_FLOAT` (`fmt=10`) | `t62` (`MAT_TABLES+13`) | 3 lookups: `(0.5*sinTheta_i + 0.5, 0.5*sinTheta_o + 0.5, r_k)` for `r0, r1, r2` (L5547-5573) | `.rgba = (M_R, M_TT, M_TRT, M_TRRT)` longitudinal PDFs (cuticle tilt baked in!) |
| **LUT #5** (`t_HairLut5_AzimN`) | `+0x0760` (`1888`) | 59 | `Texture3D` **`32 × 64 × 32`** `R16G16B16A16_FLOAT` (`fmt=10`) | `t63` (`MAT_TABLES+14`) | 2 lookups at `u = saturate(|sinTheta_o|^3)`, `w = saturate(0.5*sinPhi_o + 0.5)`, `v_A = 0.484126985*tPhi + 0.515873015` (upper 32), `v_B = 0.484126985*tPhi` (lower 32), `tPhi = 0.5*cosPhi + 0.5` (L5603-5610) | `.rgb = (N_R, N_TT, N_TRT)` azimuthal distributions with `cosTheta_i` baked in; `30.5/63` & `32.5/63` half-texel seam guard |

---

## 3. Exact Decompiled GTA VI Hair BRDF (`a944b2f732760372.pixel.asm`)

**Critical Architectural Truth:** Stock GTA VI uses **TWO DIFFERENT BRDFs** for hair:
- **Direct sun / local lights (L5515-5748):** Full 4-LUT Marschner/Chiang Dual-Scattering (`LUT1/3/4/5`) multiplied by `macroFactor(N_head, L, cosPhi, gbuf2.a)` + `LUT2` area scatter.
- **Indirect sky / GI / reflections (L5814-5942):** **NEVER uses the 4 LUTs!** Uses isotropic rough-GGX (`rough_ibl = 0.5*rawRough + 0.5 >= 0.5`, `F0 = specCavity * 0.046461`) + pigmented `baseAlb * hairDiffAO * hairGiFactor * RTGI`.

### 3A. Direct Local-Light Dual-Scattering BRDF (L1084-1325, L2488-2503, L5515-5748)
```hlsl
// Exact IEEE-754 constants from a944b2f732760372.pixel.asm:
// 0.0478501208 = ln(2) / d(beta_n=0.90)^2 (Chiang 2016 Eq. 6!)
// 0.4841269851 = 30.5 / 63.0,  0.5158730149 = 32.5 / 63.0

float sinTheta_o  = dot(V, T_strand);
float sinTheta_o2 = saturate(sinTheta_o * sinTheta_o);
float4 lut1   = LUT1.SampleLevel(s_LinearClamp, float2(sinTheta_o2, 0.5), 0);
float F       = isUnderwater ? lut1.g : lut1.r;
float L_path  = lut1.a;

float3 l2     = log2(max(1e-7, baseAlb));
float3 T      = exp2(-0.0478501208 * (l2 * l2) * L_path);
float3 A_TT   = (1.0 - F) * (1.0 - F) * T;
float3 FT     = F * T;
float3 A_TRT  = FT * A_TT;
float3 A_TRRT = (FT * A_TRT) / max(1e-4, 1.0 - FT);

float scatterDensity = 0.4 * hairAO + 0.5;
float3 dualScale = float3(
    LUT3.SampleLevel(s_LinearClamp, float3(baseAlb.r, scatterDensity, rawRough), 0).r,
    LUT3.SampleLevel(s_LinearClamp, float3(baseAlb.g, scatterDensity, rawRough), 0).r,
    LUT3.SampleLevel(s_LinearClamp, float3(baseAlb.b, scatterDensity, rawRough), 0).r);

// Per light direction L in strand frame (T_strand, B_strand = cross(T, N_strand), N_strand):
float V_N = dot(V, N_strand), V_B = dot(V, B_strand);
float L_N = dot(L, N_strand), L_B = dot(L, B_strand);
float sinTheta_i = dot(L, T_strand);
float cosTheta_i = sqrt(saturate(1.0 - sinTheta_i * sinTheta_i));
float sinPhi_o   = clamp(V_B * rsqrt(max(1.1920929e-7, 1.0 - sinTheta_o2)), -1.0, 1.0);
float cosPhi     = clamp((L_N * V_N + L_B * V_B) * rsqrt(max(1.1920929e-7, (V_N*V_N + V_B*V_B)*(L_N*L_N + L_B*L_B))), -1.0, 1.0);

float r0 = lightRough;
float r1 = 0.5 * r0 + 0.25;
float r2 = 0.5 * r1 + 0.25;
float2 uvM = float2(saturate(0.5 * sinTheta_i + 0.5), saturate(0.5 * sinTheta_o + 0.5));
float4 M0 = LUT4.SampleLevel(s_LinearClamp, float3(uvM, r0), 0);
float4 M1 = LUT4.SampleLevel(s_LinearClamp, float3(uvM, r1), 0);
float4 M2 = LUT4.SampleLevel(s_LinearClamp, float3(uvM, r2), 0);

float uN   = saturate(abs(sinTheta_o2) * abs(sinTheta_o));
float wN   = saturate(0.5 * sinPhi_o + 0.5);
float tPhi = saturate(0.5 * cosPhi + 0.5);
float3 N_A = LUT5.SampleLevel(s_LinearClamp, float3(uN, 0.484126985 * tPhi + 0.515873015, wN), 0).rgb;
float3 N_B = LUT5.SampleLevel(s_LinearClamp, float3(uN, 0.484126985 * tPhi,               wN), 0).rgb;

float N_R_1   = lerp(N_A.r, (1.0/PI) * cosTheta_i, 0.333);
float N_R_0   = lerp(N_B.r, N_R_1,                 0.333);
float N_TT_1  = N_A.g;
float N_TT_0  = lerp(N_B.g, N_A.g,                 0.333);
float N_TRT_1 = lerp(N_A.b, cosTheta_i,            0.25);
float N_TRT_0 = lerp(N_B.b, N_TRT_1,               0.25);

float3 S1 = A_TT * scatterDensity;
float3 S2 = S1 * S1;
float  specR      = (M0.r * F) * N_R_0;
float3 order0_col = A_TT*(M0.g*N_TT_0) + A_TRT*(M0.b*N_TRT_0) + A_TRRT*(1/(2*PI)*M0.a);
float3 order1     = F*(M1.r*N_R_1) + A_TT*(M1.g*N_TT_1) + A_TRT*(M1.b*N_TRT_1) + A_TRRT*(1/(2*PI)*M1.a);
float3 order2     = (1/(2*PI)) * (F*M2.r + A_TT*M2.g + A_TRT*M2.b + A_TRRT*M2.a + S2*cosTheta_i);
float3 scatterCol = (order0_col + S1 * order1 + S2 * order2) * dualScale;

// MACRO HEAD-NORMAL & STRAND-WRAP FACTOR (`e5a6ec76 @24E4..@25EC`, `a944b2f7 @2370..@2550, @3E18..@3F34`):
// Verified via retail RDNA2 disassembly (`f647f60e`):
// - Direct RT Sun (`e5a6ec76`): `detailFade = 1.0` -> real strands (`gbuf2.a == 1`) get `wWrap = 1 -> macroFactor = 1.0` (full backlit `TT`).
// - Local lights (`a944b2f7`): `detailFade = 0.0` (whenever unshadowed, RT-shadowed, `shStr < 0.99`, or penumbra `>= 0.01 m`) ->
//   `wWrap = 0 -> macroFactor = 1.5 * saturate(N_head·L) * saturate(cosPhi + 1.0)`, preventing opposite-side lamps from bleeding through the head!
// - Karis `areaNorm` (`a944b2f7 @0B70, @1D30..@1D70, @38F4..@3EA0`): uses `effRough = lerp(rawRough, 1.0, rec[+0x4C].hi8 / 255.0)`,
//   `r0Karis = max(0.001, effRough * effRough) + 0.1` (NOT `rawRough + 0.1`!), `r_emit = f16(rec[+0x4A])` (`spec_emit_radius`, packed in `goboMeta.w >> 16`),
//   and for `kind == 3` Rect lights multiplies by `rectScale = PI / (w58 * 4 * hw * hh)` (packed fp16 in `meta.w >> 16`) plus `fade_slope/fade_bias` in `meta.y`.
float wWrap       = detailFade * gbuf2.a;
float macroFactor = (1.5 - 0.5 * wWrap)
                  * ((1.0 - wWrap) * saturate(dot(N_head, L)) * saturate(cosPhi + 1.0) + wWrap);

spec_accum += lightSpecColor * areaNorm * rectScale * (specR      * macroFactor);
diff_accum += lightDiffColor * areaNorm * rectScale * (scatterCol * macroFactor / max(1e-6, baseAlb));
```

### 3B. Indirect Sky / GI / Reflections Hair Composite (L5814-5942)
```hlsl
float rough_ibl = 0.5 * rawRough + 0.5;   // ALWAYS >= 0.5!
float F0_hair   = specCavity * (isUnderwater ? 0.0058352621 : 0.0464609563);
float F90_hair  = saturate(49.5 * F0_hair);

float2 dfg       = LUT_DFG.SampleLevel(s_LinearClamp, float2(max(1e-4, abs(dot(V, N_strand))), rough_ibl), 0).rg;
float  specEnv   = F0_hair * dfg.g + (F90_hair - F0_hair) * dfg.r;
float  specAO    = (1.4 * hairAO_ssao_sqrt + 0.3) * ...;
float  specWeight = specAO * specEnv;
float  msComp    = 1.0 + F0_hair * (1.0 / dfg.g - 1.0);
indirectSpec     = (specWeight * msComp) * RT_Refl_Color;

// exp2(-7.2134752 * smoothness * x) == exp(-5.0 * smoothness * x)
float cosTheta_o   = sqrt(saturate(1.0 - sinTheta_o2));
float angleAtten   = exp2(-7.2134752 * smoothness * (1.0 - 0.5 * ((1.0 - F) + cosTheta_o)));
float hairGiFactor = lerp(1.0 / PI, 1.0, angleAtten);
float hairDiffAO   = 0.91 * hairAO_ssao_sqrt + 0.195;
float diffWeight   = hairGiFactor * hairDiffAO * (1.0 - specWeight);
indirectDiff       = diffWeight * RT_GI_Color; // multiplied by baseAlb at L6329-6335
```

---

## 4. Exact Root-Cause Diagnosis: Why Hair Turned Silver-Grey in `pass54-exact-ports`

Verified across `pass53-graphics` (warm brown) → `pass54-exact-ports` (silver-grey in **both** `03-neeat` and non-DLSS `06-reference`, even in 100% overcast sky-only `bridge-water`):

1. **Catastrophic Bug #1 — `PathTracerSurfaceBridgeDonut.hlsli:707` destroys `mat.hairTangentW` 100% of the time!**
   - Lines `698-706` carefully write `sd.SetTangentW(float4(surfTangent, 1.0f))`.
   - Line `707` immediately calls `sd.AdjustShadingNormalAndComputeTangentSpace(true, true)` where the 2nd argument is `ignoreExistingTangent = true` → `ShadingData.hlsli:182-191` **unconditionally overwrites `tangentW.xyz = perp_stark(N)`**!
   - On vertical side-of-head hair & beard, bogus `perp_stark(N)` points toward `V`, pushing `|sinTheta_o| -> 0.7..0.99`, which drives **`LUT1.r` (`F_air`) from `0.0465` up to `0.25–0.80` (pure white)** while crushing `(1 - F)^2` (killing brown `A_TT/TRT/TRRT`)!
2. **Architectural Mismatch #2 — Integrating Direct-Only `evalHair` Over the Entire Outdoor Sky Dome:**
   - For dark/medium brown hair (`baseAlb = (0.075, 0.051, 0.039)`): white front-scattering `specR = F * M0.r * N_R_0` integrates over the full bright sky dome (`~0.05–0.35` pure white, zero `hairAO`/`specCavity` attenuation), while pigmented `A_TT` is back-scattering (points into the opaque skull/face → ~0 sky!) and front-scattering `A_TRT` is 10–40× weaker than `F`. Result: `70–90%` white + `10–30%` brown = **flat silver-grey**!
   - Stock GTA VI avoids this because indirect sky/GI uses `baseAlb * hairDiffAO * hairGiFactor` + soft `rough_ibl >= 0.5` GGX (and area lights use uncaptured `LUT #2` at `+0x0BA0`).
3. **Bug #3 — Omitted `macroFactor` (`saturate(dot(N_head, L)) * saturate(cosPhi + 1.0)`):**
   - `StandardBSDF.hlsli:248-255` omits `macroFactor` entirely (`eval(wi, wo)` doesn't receive `N_head` or `gbuf2.a`), letting grazing and back-facing sky/sun directions fire full-strength white `specR` across the silhouette and shadowed side.
4. **Bug #4 — Sampling PDF / `evalHair` Horizon Singularity (`1 / |wo.z|` Blowup):**
   - `DarnerFalcorBSDF::sample` (`StandardBSDF.hlsli:330-335`) and `sampleReference` (`L494-520`) sample cosine-weighted hemispheres around `N_strand` (`pdf ∝ |wo.z| / PI -> 0` at horizon), while `evalHair` uses cylindrical `cosTheta_i ≈ 1`. Near the strand horizon, `evalHair / pdf` spikes 10–100× (clamped at 6.0 / 16.0), creating white grazing haze and mismatched MIS weights.

*(Verified NOT the bug: `LUT1/3/4/5` dimensions, formats, and UVW orders match `a944b2f7` bit-for-bit; `0.0478501208` is exact; `gbuf0` is linear sRGB; `RunCompress`/`RunDecompress` preserves `_T` and `packedData[20..31]`; DLSS-RR is innocent because `06-reference` is identically grey.)*

---

## 5. Complete Chronological History of Hair Engineering in `Darner-rtxpt-v2`

| Phase / Transcript / Commit | Symptom Addressed | What Was Done | Verified Outcome |
| :--- | :--- | :--- | :--- |
| **RTXPT v1** (`7db107071`, `9defed4d8`, `528e0e03b`, `c2fd4c598`) | Silhouette harshness, missing highlight | Early surface-bridge hacks; mistakenly treated `GBuffer1.gba` as `T_strand` and `Extra4.r` as root-to-tip albedo. | Superseded by clean RTXPT v2 architecture. |
| **Transcript `1b447c29`** (Dec 21, 2026) | Full decompile of `a944b2f732760372.pixel.asm` | Proved `GBuffer1.gba` = `N_strand`, `Extra4.ba` = Oct16 `N_head`, `Extra4.r + Extra4.g[4..6]` = Duff-2017 `T_strand`, `Extra4.g[0..3]` = `hairAO`, `GBuffer2.a` = backlit wrap, Chiang `beta_n = 0.90`, indirect `rough_ibl = 0.5*r + 0.5`. | **Exact G-buffer decode** now in `RageMaterial.hlsli:155-195`. |
| **Transcript `9111496e` (`pass46-bed-hair`)** (Dec 22, 2026) | Lucia hair softer than Stock + silvery metallic crown | Audited DLSS-RR guides & ray masks. Proved `RageDecodeOct24` is right (while `dlss/rr/convert.rs` is swapped), `nFiber` blend blurred curls, `effRough < 0.25` broke skinned hair specular MVs (`toPrevPosW = 0`), and `0x01` skip + `TMin = 0.045` killed self-shadowing. | **Fixed:** kept crisp `nStrand`, clamped `effRough >= 0.28` for real skinned MVs, `TMin = 0.025 m`, balanced `0x01` stochastic transmittance (`55%` hair / `65%` skin). |
| **Transcript `dc6ef2de` (`pass51-all9`)** (Dec 22, 2026) | **2x2 diagonal checkerboard grid** on Lucia indoor hair (`ch2-sarc0001`) & Jason forearm hair (`night-deck`) | Proved 2x2 dithered alpha hair cards were trapped inside coarse BVH (`mat.matId != 6u` skipped `recessedInsideCoarseBvh`); also proved `Extra3.ba` is 16-bit Entity ID (not sky vis). | **100% Fixed in `pass53-graphics`:** `faceN = N_head` (`Extra4.ba`) + `recessedInsideCoarseBvh` + `TMin = 2.5 cm` + `50%` `0x01` bounce skip eliminated the 2x2 grid completely while keeping crisp curls! |
| **Transcript `6fc0087a` & `pass54-exact-ports`** (Dec 22, 2026) | 1:1 GTA VI Hair LUT BRDF port | Captured 4 live Hair LUTs (`+0x0960`, `+0x09C0`, `+0x0D60`, `+0x0760`) via `texevents::lookup` in `draw.rs`, bound to `t39..t42`, wired `DarnerFalcorBSDF::evalHair` in `StandardBSDF.hlsli`. | **LUT capture succeeded 100%**, but hair turned **silver-grey** due to the 4 bugs in §4 (`ignoreExistingTangent = true`, direct-only `specR` integrated over sky, missing `macroFactor`, `1/|wo.z|` blowup). |
| **Arch 2A Dual 4-LUT Port + Lucia Sharpness (`arch2a-hair2..hair4b`, `f647f60e`)** (Dec 24, 2026) | Full 1:1 retail hair parity + razor-sharp black-hair highlights & in-hair shadows | Disassembled BOTH `e5a6ec7657990b89` (Sun) and `a944b2f732760372` (Local); bound live `LUT1/3/4/5` at `t60..t63` (`MAT_TABLES+11..14`); fixed `B_strand = cross(T, N) = -Y`, exact `gbuf2.a` `macroFactor` (`detailFade = 1.0`), exact retail **dual direct/indirect split** via `g_DarnerNeeIsDirectLight = (ray.TMax < 25000)`, energy-proportional `pSpec` (`~88%` on jet-black Lucia hair), `specAO` multiplied outside `coatSpec.eval`, 100% solid `0x01` in-hair shadows with per-strand `N_strand` lift (`1–3 mm` front-lit / `0` lift + `1 mm TMin` grooves), and Stock-parity `u_SpecularHitT = 0` + skinned `u_RRSpecMotionVectors` in `V2Stage3OpaqueOut.hlsl` + `abs(t_RageDepth)` in `V2FinalizeRrGuides.hlsl`. | **100% VERIFIED AT 3×/4× ZOOM ACROSS 4 SCENES (`rtxpt_fill_chs = 202,968 B`, 0 DRED):** `car-palms` (`51.15 vs 24.66 FPS`, `2.07×`), `ch1-sarc0001` (`36.61 vs 18.89 FPS`, `1.94×`), `ch2-sarc0006` Lucia (`33.30 vs 20.09 FPS`, `1.66×`, `farHitT = 0.0%`, `PT p95 = 11.60` vs `REF p95 = 11.65`), `night-deck` (`36.70 vs 19.73 FPS`, `1.86×`, `PT vs Ref MAE = 0.00645`, `vs Stock = 0.01192`). |
| **Indoor Motel Hair, Unbiased Firefly Elimination & Translucent Bounce (`arch2a-hair8..hair14`, `f647f60e`)** (Dec 24, 2026) | `ch2-sarc0001` grey-cloud hair washout, indoor fireflies, white-only window bounce, lampshade shadow on `m18` pillows | Upgraded 9-Oracle verifier (`Oracle #9` perceptual material parity). Disassembled `d45b2b89`/`a944b2f7`/`07c93bfb`/`bc76c37f`: removed bogus `g_DarnerNeeSpecMult` (`(r10>>18)&0xF` is `gobo_max_mip`), wired live 136B raster shadow table `z_near`, kept `0xD5` in-hair self-shadowing (`N_strand` ridge lift) on local lights. Fixed 100% unbiased firefly root causes: `LightsBaker` (`distant_vs_local=0.000008`, `V2LightsBaker.hlsl` `R_eff=0.16m` + `1+16/(d²+1)`), portal-aware `RageIsInteriorDistantLightBlocked` (`0x1000` + `0xCA`/`0xC0`) & `RageIsInteriorLocalLightBlocked` (`0xC0`), and unbiased `HAIR`/`SHEEN`/backlit mixture IS in `StandardBSDF.hlsli`. Wired secondary-ray on-screen `matId 5/2/27` translucency + `TMin=4.5cm` (green curtain bounce) and `<28 cm` `matId 5` lampshade shadow pass-through. | **VERIFIED ACROSS 4 SCENES (`rtxpt_fill_chs = 213,420 B` DXR 1.2 / `215,760 B` DXR 1.1, 0 DRED, 992/992 tests):** `ch2-sarc0001` (`36.52 vs 20.06 FPS`, `1.82×`, `m6 ev=0.56, g=1.00`, `m0 ch=0.028, k=1.75`, `m29 ch=0.001, k=1.37`), `car-palms` (`53.66 FPS`, `2.23×`, **Oracle #9 PASS 10/10 mats**), `ch2-sarc0006` (`33.17 FPS`, `1.73×`, `delta_ev=0.077`), `ch1-sarc0001` (`30.47 FPS`, `1.53×`, `delta_ev=0.134`). |
| **Indoor Hair `ssHairVis`, Exact Karis/Macro/Rect & `0xD4` `!hasRtShadow` Mask (`arch2a-hair15..hair19`, `f647f60e`)** (Dec 24, 2026) | `30×` 2×2 salt-and-pepper static forcing DLSS-RR to blur Lucia's indoor hair (`PT p90/p10 = 69.8×`), missing strand guide contrast (`m6 c = 0.42`), hot Karis `areaNorm`, opposite-side lamp bleed | Ported 5 exact retail ISA fixes from `a944b2f7` / `07c93bfb` / `bc76c37f`: (1) 16-tap reverse-Z `ssHairVis` (`a944b2f7:@000CB0..@000FD0`, `s = sqrt(hairAO * ssHairVis)`, weights `0.676634/0.376603/0.209611 * 0.152490`) on `hairDiffAO`, `hairSpecAO`, and DLSS-RR guides (`V2Stage3OpaqueOut.hlsl`); (2) `detailFade = 0.0` on local lights (`detailFade = 1.0` on Direct Sun) + `RageSetHairNeeParams` in BOTH `DarnerPolymorphicLight::CalcSample` (`V2ClosestHit`/`V2RayGen`) and `Bridge::traceVisibilityRay`; (3) exact Karis `effRough`, `r0Karis = effRough^2 + 0.1`, live `f16(rec[+0x4A])` `spec_emit_radius` (`goboMeta.w >> 16`), and `kind == 3` Rect `rectScale = PI / (w58*4*hw*hh)` (`meta.w >> 16`); (4) `RageVisRayMask` on `isHairReceiver` local lights (`TMax <= 250 m`) = `hasRtShadow ? 0xD5u : 0xD4u` (no `0x01` 8 mm hair-card self-blackout on raster-shadowed indoor lamps; Direct Sun keeps `0xF5`); (5) `kind == 3` Rect `fade_slope/fade_bias` (`f16x2` in `meta.y`, `clip_invert` in `meta.x bit 3`). *(Pitfall discovered & reverted in `hair19`: NEVER trace `FarSceneBVH (0xA0)` from `TMin = 0.5 m` or add `0x08\|0x02` on Direct Sun — solid SLOD walls block window sunlight in `ch1-sarc0001`!)* | **VERIFIED ACROSS 4 SCENES (`rtxpt_fill_chs = 216,332 B` DXR 1.2 / `218,108 B` DXR 1.1, 0 DRED, 992/992 tests, 0 guard violations):** `REF p90/p10: 22.1× -> 6.0×`, `<0.0002` blacked-out pixels `10,201 -> 947`; `ch2-sarc0001` (`37.36 vs 19.71 FPS`, **`1.90×`**, **`m6 c: 0.42 -> 0.61, g = 1.01`**); `car-palms` (`54.52 FPS`, `2.24×`, **Oracle #9 PASS 10/10**); `ch2-sarc0006` (`32.92 FPS`, `1.67×`, **`m6 ev: 0.47 -> 0.15, c=1.06, g=1.06`**); `ch1-sarc0001` (`29.77 FPS`, `1.49×`, window sunlight 100% intact). Remaining honest detail: at `+2.5 EV` on `ch2-sarc0001`, Stock's lower horizontal sheen band above Lucia's shoulder is still crisper/warmer than 1-spp `NEE-AT` (and 144-spp `REF` still shows sparse bright specular sparkles from low-SNR `rough_ibl ≈ 0.68` indirect glossy hits). |

---

## 6. Clean Engineering Options (For When Hair Is Un-Parked)

1. **Option 1 — Fix the 4 Bugs on the Exact 4-LUT Path (Testable in <5s via Live Hot-Reload):**
   - 1-line fix at `PathTracerSurfaceBridgeDonut.hlsli:707`: `ignoreExistingTangent = (mat.darnerMatClass != DARNER_BSDF_CLASS_HAIR)`.
   - Restore `macroFactor` using `dot(shadingData.faceNCorrected, wo)` + `gbuf2.a` wrap and `specCavity`/`hairAO` gating.
   - Replace cosine-around-`N_strand` hair sampling PDF with a singularity-free hair/sphere mixture PDF.
   - *Trade-off:* Exact Rockstar direct look, but keeps 4 Texture3D SRVs (`t39..t42`) in the megakernel (register pressure / FPS cost) and still requires careful sky-dome energy balance.

2. **Option 2 — True Physical Path-Tracer Hair BSDF (Analytic Chiang 2016 / d'Eon 2011, Zero 3D LUTs):**
   - Exact analytic Chiang 2016 (`R + TT + TRT` + dual-scatter diffuse using Rockstar's exact `beta_n = 0.90` absorption `0.0478501208`) WITH true Marschner longitudinal/azimuthal importance sampling (`weight <= 1.0`, zero `1/|wo.z|` noise!) and `T_strand` preserved (`ignoreExistingTangent = false`).
   - Unbind `t39..t42` → **0 Texture3D megakernel register pressure**.
   - *Trade-off:* Physically accurate under BOTH direct sun and sky/GI with zero grey washout or fireflies; ~120 lines of clean analytic HLSL.

3. **Option 3 — Hybrid GTA VI Parity (GTA VI Indirect `rough_ibl >= 0.5` Base + Analytic Anisotropic `R + TRT` Highlight, Zero 3D LUTs):**
   - Preserve `T_strand`, use GTA VI's exact indirect GI/sky model (`baseAlb * hairDiffAO * hairGiFactor` + soft `F0 = 0.0465` at `rough_ibl = 0.5*r + 0.5`) as base BSDF (ultra-clean for DLSS-RR!), plus a clean energy-conserving anisotropic `R + TRT` lobe modulated by `saturate(dot(N_head, L))`.
   - Unbind `t39..t42` → **0 Texture3D megakernel register pressure**.
   - *Trade-off:* Zero risk of sky-dome grey washout, lowest 1-spp variance for NEE-AT + DLSS-RR; slightly softer backlit `TT` halo than Option 2.

> **Performance Reminder (While Parked):** `t39..t42` (`t_HairLut1/3/4/5`) are currently still compiled into `StandardBSDF.hlsli` and bound in `execute.rs:2323-2334`. Before running the isolated Tier-1 GPU performance benchmark later, keep in mind their megakernel register-pressure cost (6 `SampleLevel` calls including 3× `Texture3D`).
