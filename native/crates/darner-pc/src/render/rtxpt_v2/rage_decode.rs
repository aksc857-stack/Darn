//! Pure, side-effect-free GTA VI RAGE decoders verified 1:1 against decompiled GTA VI shaders:
//! - `2561af9577c47289.compute.hlsl`: 512B local lights, 136B shadow table, sky cubemap frame
//! - `07c93bfb77fecebb.compute.hlsl`: local-light `owner_key52/53` and `shadow_near_bias`
//! - `d45b2b89640bf050.pixel.asm` & `002e93a6cc2aa355.compute.hlsl`: G-buffer → PBR material decode
//!
//! Because every function here is pure Rust with zero GPU dependency, we can test every single
//! material/light/shadow formula offline in milliseconds (including against dumped raw frames).

/// Decodes IEEE-754 binary16 (half-float) to `f32`.
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);
    let f32_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(f32_bits)
}

/// Encodes `f32` to IEEE-754 binary16 (round-to-nearest-even).
pub fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127;
    let mant = bits & 0x007F_FFFF;
    if exp == 128 {
        return sign | 0x7C00 | if mant != 0 { 0x0200 } else { 0 };
    }
    if exp > 15 {
        return sign | 0x7BFF;
    }
    if exp < -24 {
        return sign;
    }
    if exp < -14 {
        let shift = (-14 - exp) as u32;
        let sub = (0x0080_0000 | mant) >> (shift + 13);
        return sign | (sub as u16);
    }
    let h_exp = ((exp + 15) as u16) << 10;
    let h_mant = ((mant + 0x0000_1000) >> 13) as u16;
    sign | h_exp.wrapping_add(h_mant)
}

/// Encodes a unit 3D vector into unmodified upstream `RTXPT-v2`'s exact `NDirToOctUnorm32`
/// format (`RTXPT-v2/Rtxpt/Shaders/PathTracer/Utils/Utils.hlsli:156-169`).
/// Note: upstream `Encode_Oct` already maps to `[0, 1]`, and `NDirToOctUnorm32` applies a second
/// `* 0.5 + 0.5` paired with `OctToNDirUnorm32`'s `p = p * 2.0 - 1.0` before `Decode_Oct(p)`!
pub fn oct_encode_unorm32(dir: [f32; 3]) -> u32 {
    let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    let (x, y, z) = if len > 1e-8 {
        (dir[0] / len, dir[1] / len, dir[2] / len)
    } else {
        (0.0, 0.0, 1.0)
    };
    let inv_l1 = 1.0 / (x.abs() + y.abs() + z.abs()).max(1e-8);
    let mut ox = x * inv_l1;
    let mut oy = y * inv_l1;
    if z < 0.0 {
        let nx = (1.0 - oy.abs()) * if ox >= 0.0 { 1.0 } else { -1.0 };
        let ny = (1.0 - ox.abs()) * if oy >= 0.0 { 1.0 } else { -1.0 };
        ox = nx;
        oy = ny;
    }
    // `Encode_Oct(n)` in [0, 1], then `NDirToOctUnorm32`'s `p = saturate(p * 0.5 + 0.5)` in [0.5, 1.0].
    let ex = ox * 0.5 + 0.5;
    let ey = oy * 0.5 + 0.5;
    let px = (ex * 0.5 + 0.5).clamp(0.0, 1.0);
    let py = (ey * 0.5 + 0.5).clamp(0.0, 1.0);
    let ux = ((px * 65534.0).round() as u32).min(0xFFFE);
    let uy = ((py * 65534.0).round() as u32).min(0xFFFE);
    (ux & 0xFFFF) | ((uy & 0xFFFF) << 16)
}

/// Decodes GTA VI's 24-bit octahedral world normal (`GBuffer1.gba` / `Extra4.gba`).
pub fn decode_rage_oct24(gba_unorm: [f32; 3]) -> [f32; 3] {
    let bx = (gba_unorm[0].clamp(0.0, 1.0) * 255.0).round() as u32;
    let by = (gba_unorm[1].clamp(0.0, 1.0) * 255.0).round() as u32;
    let bz = (gba_unorm[2].clamp(0.0, 1.0) * 255.0).round() as u32;
    let p = bx | (by << 8) | (bz << 16);
    // GTA VI G-buffer oct24 (`GBuffer1.gba`): X in lower 12 bits, Y in upper 12 bits!
    let ex = ((p & 0xFFF) as f32) / 2047.5 - 1.0;
    let ey = (((p >> 12) & 0xFFF) as f32) / 2047.5 - 1.0;
    let mut nx = ex;
    let mut ny = ey;
    let nz = 1.0 - ex.abs() - ey.abs();
    let t = (-nz).clamp(0.0, 1.0);
    nx -= if nx >= 0.0 { t } else { -t };
    ny -= if ny >= 0.0 { t } else { -t };
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if len > 1e-6 {
        [nx / len, ny / len, nz / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Decodes GTA VI's 16-bit octahedral world normal (`Extra4.ba` on `matId == 6` hair,
/// `002e93a6cc2aa355.compute.hlsl:1678-1701`, `1846-1860`).
pub fn decode_rage_oct16(ba_unorm: [f32; 2]) -> [f32; 3] {
    let ex = ba_unorm[0].clamp(0.0, 1.0) * 2.0 - 1.0;
    let ey = ba_unorm[1].clamp(0.0, 1.0) * 2.0 - 1.0;
    let mut nx = ex;
    let mut ny = ey;
    let nz = 1.0 - ex.abs() - ey.abs();
    let t = (-nz).clamp(0.0, 1.0);
    nx -= if nx >= 0.0 { t } else { -t };
    ny -= if ny >= 0.0 { t } else { -t };
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if len > 1e-6 {
        [nx / len, ny / len, nz / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Decodes GTA VI's RGB9E5 emissive stored in `Extra4` (`1b14318ca02eeada.pixel.asm`).
pub fn decode_rage_rgb9e5(extra4_unorm: [f32; 4]) -> [f32; 3] {
    let b0 = (extra4_unorm[0].clamp(0.0, 1.0) * 255.0).round() as u32;
    let b1 = (extra4_unorm[1].clamp(0.0, 1.0) * 255.0).round() as u32;
    let b2 = (extra4_unorm[2].clamp(0.0, 1.0) * 255.0).round() as u32;
    let b3 = (extra4_unorm[3].clamp(0.0, 1.0) * 255.0).round() as u32;
    let raw = b0 | (b1 << 8) | (b2 << 16) | (b3 << 24);
    let exp = ((raw >> 27) & 0x1F) as i32 - 24;
    let scale = 2.0_f32.powi(exp);
    [
        ((raw & 0x1FF) as f32) * scale,
        (((raw >> 9) & 0x1FF) as f32) * scale,
        (((raw >> 18) & 0x1FF) as f32) * scale,
    ]
}

/// GTA VI material flags lookup table (`002e93a6cc2aa355.compute.hlsl`).
pub const RAGE_MAT_CLEARCOAT: u32 = 1 << 0;
pub const RAGE_MAT_SHEEN_FOL: u32 = 1 << 2;
pub const RAGE_MAT_CLOTH: u32 = 1 << 3;
pub const RAGE_MAT_TRANSLUCENT: u32 = 1 << 4;
pub const RAGE_MAT_SSS: u32 = 1 << 5;
pub const RAGE_MAT_HAIR: u32 = 1 << 7;
pub const RAGE_MAT_EYE_CORNEA: u32 = 1 << 10;
pub const RAGE_MAT_SKIN: u32 = 1 << 13;
pub const RAGE_MAT_HAZE: u32 = 1 << 14;
pub const RAGE_MAT_PACKED_A4: u32 = 1 << 17;
pub const RAGE_MAT_BLUR_TRANS: u32 = 1 << 18;

fn iec_srgb_to_linear(c: f32) -> f32 {
    let s = c.clamp(0.0, 1.0);
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

pub fn decode_rage_mat_flags(mat_id: u32) -> u32 {
    const TABLE: [u32; 32] = [
        0, 1, 4, 2, 64, 16, 128, 8,
        4096, 512, 16384, 32768, 98304, 5, 32769, 98305,
        3, 4097, 12, 44, 10, 1058, 1570, 576,
        32832, 33280, 135168, 135184, 262144, 8224, 0, 0,
    ];
    TABLE[(mat_id & 31) as usize]
}

/// Exact CPU mirror of `RageMaterial.hlsli` — decodes one G-buffer pixel into pure PBR parameters.
/// Zero per-scene or per-material clamping hacks!
#[derive(Clone, Copy, Debug)]
pub struct DecodedRageMaterial {
    pub mat_id: u32,
    pub mat_flags: u32,
    pub diffuse_albedo: [f32; 3],
    pub specular_f0: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
    pub normal_w: [f32; 3],
    pub clearcoat_weight: f32,
    pub clearcoat_roughness: f32,
    pub clearcoat_f0: f32,
    pub translucency: f32,
    pub emissive_pre_exposed: [f32; 3],
}

pub fn decode_rage_gbuffer_pixel(
    gbuf0: [f32; 4],
    gbuf1: [f32; 4],
    gbuf2: [f32; 4],
    extra3: [f32; 4],
    extra4: [f32; 4],
) -> DecodedRageMaterial {
    let mat_id = ((gbuf0[3].clamp(0.0, 1.0) * 255.0).round() as u32) & 31;
    let mat_flags = decode_rage_mat_flags(mat_id);
    let has_clearcoat = (mat_flags & RAGE_MAT_CLEARCOAT) != 0;
    let is_emissive = (mat_flags & (1 << 6)) != 0; // matId 4, 23, 24
    let is_skin = (mat_flags & RAGE_MAT_SKIN) != 0;
    let is_eye = (mat_flags & RAGE_MAT_EYE_CORNEA) != 0;
    let is_cloth = (mat_flags & RAGE_MAT_CLOTH) != 0;
    let is_cloth_sheen = (mat_flags & (RAGE_MAT_CLOTH | RAGE_MAT_SHEEN_FOL)) == (RAGE_MAT_CLOTH | RAGE_MAT_SHEEN_FOL);
    let is_cloth_sss = is_cloth_sheen && (mat_flags & RAGE_MAT_SSS) != 0;

    // `GBuffer1.gba` (Oct24) always holds the primary shading normal (`N_strand` on `matId == 6` hair,
    // verified in `a944b2f732760372.pixel.asm:335-414`); `Extra4.ba` (Oct16) holds macro `N_head`.
    let normal_w = decode_rage_oct24([gbuf1[1], gbuf1[2], gbuf1[3]]);
    let raw_rough = (1.0 - gbuf1[0].clamp(0.0, 1.0)).clamp(0.0, 1.0);

    // Exact GTA VI F0 curve (`d45b2b89` / `002e93a6` / `5a53c4e2`): `x2 = spec^2`, `f0 = x2 * (2 - x2)`.
    let spec_in = if is_skin || is_eye || is_cloth_sss {
        [gbuf2[0], gbuf2[0], gbuf2[0]]
    } else {
        [gbuf2[0], gbuf2[1], gbuf2[2]]
    };
    let f0 = [
        {
            let x2 = spec_in[0].clamp(0.0, 1.0).powi(2);
            (x2 * (2.0 - x2)).clamp(0.0, 1.0)
        },
        {
            let x2 = spec_in[1].clamp(0.0, 1.0).powi(2);
            (x2 * (2.0 - x2)).clamp(0.0, 1.0)
        },
        {
            let x2 = spec_in[2].clamp(0.0, 1.0).powi(2);
            (x2 * (2.0 - x2)).clamp(0.0, 1.0)
        },
    ];
    let f0_max = f0[0].max(f0[1]).max(f0[2]);
    let metallic = if is_skin || is_eye || (mat_flags & (RAGE_MAT_HAIR | RAGE_MAT_CLOTH)) != 0 {
        0.0
    } else {
        ((f0_max - 0.16) / 0.64).clamp(0.0, 1.0)
    };

    let (clearcoat_weight, clearcoat_roughness, clearcoat_f0) = if has_clearcoat {
        let g2a = (gbuf2[3].clamp(0.0, 1.0) * 255.0).round() as u32;
        let e4g = (extra4[1].clamp(0.0, 1.0) * 255.0).round() as u32;
        let packed44 = mat_id == 15 || mat_id == 16;
        let cf0 = if if packed44 { (e4g & 0x80) != 0 } else { (g2a & 0x80) != 0 } {
            0.08
        } else {
            0.04
        };
        let raw_coat = if packed44 {
            ((g2a & 0x0F) as f32) / 15.0
        } else {
            ((g2a & 0x7F) as f32) / 127.0
        };
        let cw = (raw_coat * (1.0 - extra3[1].clamp(0.0, 1.0))).clamp(0.0, 1.0);
        let cr = if packed44 {
            (((g2a >> 4) & 0x0F) as f32) / 15.0
        } else if mat_id == 1 {
            extra4[0].clamp(0.0, 1.0)
        } else if mat_id == 14 {
            extra4[3].clamp(0.0, 1.0)
        } else {
            extra4[1].clamp(0.0, 1.0)
        };
        (cw, cr, cf0)
    } else {
        (0.0, 0.08, 0.04)
    };

    let has_haze = (mat_flags & RAGE_MAT_HAZE) != 0;
    let has_blur_trans = (mat_flags & RAGE_MAT_BLUR_TRANS) != 0;

    let translucency = if has_blur_trans {
        ((1.0 - extra3[1].clamp(0.0, 1.0)) * gbuf2[3].clamp(0.0, 1.0)).clamp(0.0, 1.0)
    } else if (mat_flags & RAGE_MAT_PACKED_A4) != 0 {
        let a8 = (gbuf2[3].clamp(0.0, 1.0) * 255.0).round() as u32;
        if (mat_flags & RAGE_MAT_TRANSLUCENT) != 0 {
            (((a8 >> 4) & 0xF) as f32) / 15.0
        } else {
            0.0
        }
    } else if (mat_flags & RAGE_MAT_TRANSLUCENT) != 0 {
        gbuf2[3].clamp(0.0, 1.0)
    } else {
        0.0
    };

    let emissive_pre_exposed = if is_emissive && !has_clearcoat {
        decode_rage_rgb9e5(extra4)
    } else {
        [0.0; 3]
    };

    let mut diffuse_albedo = [
        gbuf0[0].clamp(0.0, 1.0),
        gbuf0[1].clamp(0.0, 1.0),
        gbuf0[2].clamp(0.0, 1.0),
    ];
    let mut specular_f0 = f0;
    let mut roughness = if has_clearcoat && clearcoat_weight > 0.004 {
        // Exact `d45b2b89:0009e8`: rough coat blurs under-coat base (`max`, NEVER `min`).
        raw_rough + (raw_rough.max(clearcoat_roughness) - raw_rough) * clearcoat_weight
    } else if has_haze {
        // Exact `be640574:0007d0`: sharp primary lobe (0.045) + haze lobe clamp(raw_rough, 0, 0.2).
        0.045
    } else {
        raw_rough
    };
    let mut translucency = translucency;
    if has_blur_trans && translucency > 0.004 {
        // Exact `0e44bcc5:000920`: `diffScale = 1 - 0.6 * saturate(2 * trans)`.
        let diff_scale = 1.0 - 0.6 * (2.0 * translucency).clamp(0.0, 1.0);
        for ch in &mut diffuse_albedo {
            *ch *= diff_scale;
        }
    }

    if mat_id == 20 {
        // Exact retail `95088e9dd85295fd` (`SHEEN_IRIDESCENCE`): `GBuf1.r` = `1 - baseRough`!
        let dryness = 1.0 - extra3[1].clamp(0.0, 1.0);
        roughness = raw_rough.clamp(0.045, 1.0);
        let cloth_trans = (gbuf2[3].clamp(0.0, 1.0) * dryness).clamp(0.0, 1.0);
        if normal_w[2].abs() < 0.65 && cloth_trans > 0.004 {
            translucency = cloth_trans;
            let diff_scale = 1.0 - 0.6 * (2.0 * cloth_trans).clamp(0.0, 1.0);
            for ch in &mut diffuse_albedo {
                *ch *= diff_scale;
            }
        }
    } else if is_cloth && !is_cloth_sheen {
        // Exact retail `78a7a69c077ecfdc` (`TL_PS_PBR_MATERIAL_SHEEN`, `matId 7`):
        // `GBuffer1.r = 1 - sheenRough`, `Extra4.a = baseRoughDry = max(0.1, Extra4.a)`,
        // `baseRough = lerp(sheenRough, baseRoughDry, dryness)`, `trans = dryness * gbuf2.a`.
        let dryness = 1.0 - extra3[1].clamp(0.0, 1.0);
        let base_rough_dry = extra4[3].clamp(0.0, 1.0).max(0.1);
        roughness = (raw_rough + (base_rough_dry - raw_rough) * dryness).clamp(0.045, 1.0);
        let cloth_trans = (gbuf2[3].clamp(0.0, 1.0) * dryness).clamp(0.0, 1.0);
        if normal_w[2].abs() < 0.65 && cloth_trans > 0.004 {
            translucency = cloth_trans;
            let diff_scale = 1.0 - 0.6 * (2.0 * cloth_trans).clamp(0.0, 1.0);
            for ch in &mut diffuse_albedo {
                *ch *= diff_scale;
            }
        }
    } else if is_cloth_sheen {
        // Mirror `RageMaterial.hlsli` (`e719b4c6e4da60b5` & `5a53c4e2b9144bea`):
        // `1 - gbuf1.r` is Charlie sheen roughness (smooth ~0.17 on satin quilts, ~0.80 on matte cotton).
        // Preserve satin sheen roughness when strong `sheen_color` drives `specular_f0`.
        let dryness = 1.0 - extra3[1].clamp(0.0, 1.0);
        let eb = (extra4[2].clamp(0.0, 1.0) * 255.0).round() as u32;
        let ea = (extra4[3].clamp(0.0, 1.0) * 255.0).round() as u32;
        let u16_val = (ea << 8) | eb;
        let sheen_color = [
            iec_srgb_to_linear(((u16_val & 31) as f32) / 31.0) * dryness,
            iec_srgb_to_linear((((u16_val >> 5) & 31) as f32) / 31.0) * dryness,
            iec_srgb_to_linear((((u16_val >> 10) & 31) as f32) / 31.0) * dryness,
        ];
        let sheen_max = sheen_color[0].max(sheen_color[1]).max(sheen_color[2]);
        let base_rough_dry = if is_cloth_sss {
            gbuf2[1].clamp(0.0, 1.0)
        } else {
            0.88
        };
        let sheen_lobe_rough = (raw_rough * 1.25 + 0.04).clamp(0.20, 0.92);
        let dry_rough = if is_cloth_sss {
            base_rough_dry
        } else {
            let st = ((sheen_max - 0.02) / 0.16).clamp(0.0, 1.0);
            let sw = st * st * (3.0 - 2.0 * st);
            base_rough_dry + (sheen_lobe_rough - base_rough_dry) * sw
        };
        roughness = (raw_rough + (dry_rough - raw_rough) * dryness).clamp(0.045, 1.0);
        let mut sheen_spec_f0 = [
            (25.0 * f0[0] * sheen_color[0]).clamp(0.0, 1.0),
            (25.0 * f0[1] * sheen_color[1]).clamp(0.0, 1.0),
            (25.0 * f0[2] * sheen_color[2]).clamp(0.0, 1.0),
        ];
        if !is_cloth_sss && (u16_val & 0x8000) != 0 {
            let luma = 0.2125 * sheen_spec_f0[0] + 0.7154 * sheen_spec_f0[1] + 0.0721 * sheen_spec_f0[2];
            for ch in &mut sheen_spec_f0 {
                *ch = *ch + (luma - *ch) * 0.5;
            }
        }
        let w_sheen = if is_cloth_sss {
            let t = (33.333 * sheen_max).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t) * dryness
        } else {
            dryness
        };
        for i in 0..3 {
            specular_f0[i] = f0[i] + (sheen_spec_f0[i] - f0[i]) * w_sheen;
        }
        let f0_eff_max = specular_f0[0].max(specular_f0[1]).max(specular_f0[2]);
        let alb_scale = (1.0 - f0_eff_max).clamp(0.0, 1.0) / (1.0 - f0_max).max(1e-4);
        for ch in &mut diffuse_albedo {
            *ch = (*ch * alb_scale).clamp(0.0, 1.0);
        }
        translucency *= dryness;
        if translucency > 0.004 {
            let atten = 1.0 - 0.6 * (2.0 * translucency).clamp(0.0, 1.0);
            for ch in &mut diffuse_albedo {
                *ch *= atten;
            }
        }
    }

    DecodedRageMaterial {
        mat_id,
        mat_flags,
        diffuse_albedo,
        specular_f0,
        roughness,
        metallic,
        normal_w,
        clearcoat_weight,
        clearcoat_roughness,
        clearcoat_f0,
        translucency,
        emissive_pre_exposed,
    }
}

/// Decoded 136-byte local-light shadow map descriptor (`tl_255_0` in `2561af9577c47289:5841-5989`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ShadowMapEntry {
    pub flags: u32,
    pub tex_slot: u32,
    pub pos_offset: [f32; 3],
    pub depth_scale: f32,
    pub depth_bias: f32,
    pub z_near: f32,
    pub z_far: f32,
}

pub fn decode_shadow_table_136b(bytes: &[u8]) -> Vec<ShadowMapEntry> {
    let count = (bytes.len() / 136).min(384);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let rec = &bytes[i * 136..(i + 1) * 136];
        let ru = |off: usize| u32::from_le_bytes([rec[off], rec[off + 1], rec[off + 2], rec[off + 3]]);
        let rf = |off: usize| f32::from_bits(ru(off));
        let flags = ru(0);
        let tex_slot = (ru(4) << 5) >> 5;
        let pos_offset = [rf(52), rf(56), rf(60)];
        let depth_scale = rf(92);
        let depth_bias = rf(100);
        let (z_near, z_far) = if depth_scale.is_finite() && depth_bias.is_finite() && depth_scale.abs() > 1e-6 {
            if depth_scale > 0.0 {
                (depth_bias / depth_scale, (1.0 + depth_bias) / depth_scale)
            } else {
                ((1.0 + depth_bias) / depth_scale, depth_bias / depth_scale)
            }
        } else {
            (0.0, 0.0)
        };
        out.push(ShadowMapEntry {
            flags,
            tex_slot,
            pos_offset,
            depth_scale,
            depth_bias,
            z_near,
            z_far,
        });
    }
    out
}

/// Decoded GTA VI 512-byte local analytic light record (`d45b2b89` + `2561af95` + `07c93bfb`).
#[derive(Clone, Copy, Debug, Default)]
pub struct RageLocalLight {
    pub slot_idx: u16,
    pub pos_raw: [f32; 3],
    pub dir: [f32; 3],
    pub tangent_a: [f32; 3],
    pub color_intensity: [f32; 3],
    pub kind: u8,
    pub flags_r18: u32,
    pub radius: f32,
    pub raw_radius: f32,
    pub hs_lo: f32,
    pub hs_hi: f32,
    pub shadow_lo: f32,
    pub shadow_hi: f32,
    pub w58: f32,
    pub r_max: f32,
    pub outer_cos: f32,
    pub inner_cos: f32,
    pub fade_slope: f32,
    pub fade_bias: f32,
    pub emitter_shift: f32,
    pub barn_doors: [f32; 4],
    pub spot_beam: [f32; 4],
    pub clip_planes: u8,
    pub clip_invert: bool,
    pub clip_plane_data: [[f32; 4]; 12],
    pub shadow_idx: u16,
    pub raster_shadow_idx: u16,
    pub shadow_strength: u8,
    pub gobo_max_mip: u8,
    pub owner_key52: u32,
    pub owner_key53: u32,
    pub shadow_near_bias: f32,
    // Retail 2D/Cube Gobo (`+0x30`, `+0x28`, `+0x70`, `+0x50`, `+0x40`, `+0x34`, `+0x64`) & `+0x4C` matte roughness boost:
    pub gobo_srv_idx: u32,
    pub capsule_gobo_blend: u8,
    pub gobo_proj_xy_z: [f32; 2],
    pub gobo_uv_scale: [f32; 2],
    pub proj_mip_scale_xy: [f32; 2],
    pub gobo_tint_rgb24: u32,
    pub gobo_fade_slope: f32,
    pub gobo_fade_bias: f32,
    pub min_roughness_boost: u8,
    pub spec_emit_radius: f32,
    /// Exact retail `d45b2b89640bf050` `+0x4C` textured area/emissive light SRV (`rec[+0x4C] & 0x00FF_FFFF`,
    /// `Texture2D` for Spot/Rect e.g. live Bink TV `li=3`, `TextureCube` for Point/Capsule).
    pub area_tex_srv_idx: u32,
    /// Exact retail `rec[+0x54][16:9]` diffuse modulation blend (`0` = specular-only fixture, `255` = full diffuse+spec).
    pub area_tex_diff_blend: u8,
    /// Raw `rec[+0x74]` (`fp16x2` UV scale), `rec[+0x78]` (`fp16x2` UV bias), and `rec[+0x50]` (`fp16x2` proj mip scale).
    pub area_tex_uv_scale_raw: u32,
    pub area_tex_uv_bias_raw: u32,
    pub proj_mip_scale_raw: u32,
    /// Exact retail `a9a0b814:@004870` & `78a7a69c:@005048` per-light backlit translucency scale (`rec[+0x3C][23:16]`).
    pub translucent_scale: u8,
}

pub fn parse_rage_512b_lights(recs: &[u8], cols: &[u8]) -> Vec<RageLocalLight> {
    let count = (recs.len() / 512).min(512);
    let color_entries = cols.len() / 16;
    if count == 0 || color_entries == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    let ru = |b: &[u8], off: usize| u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
    let rf = |b: &[u8], off: usize| f32::from_bits(ru(b, off));

    for i in 0..count {
        let rec = &recs[i * 512..(i + 1) * 512];
        let r10 = ru(rec, 0x10);
        let r14 = ru(rec, 0x14);
        let r18 = ru(rec, 0x18);
        let r1c = ru(rec, 0x1C);
        // `2561af9577c47289:5740` (RTGI surfel bounce) skips bits 17|25 (`0x0202_0000`), whereas
        // `d45b2b89` (deferred direct lighting) DOES shade bit-25 lights on primary surfaces and gates
        // bit 17 (`PED_ONLY`), bit 26 (`EXCLUDE_PEDS`), bit 20/21 (`INTERIOR/EXTERIOR`). Keep them in
        // `flags_r18` so `RageEvalLightClipAtten` applies the exact retail primary vs bounce gate!
        if r10 == 0 && r14 == 0 && r18 == 0 && r1c == 0 {
            continue;
        }
        let pos_raw = [rf(rec, 0x00), rf(rec, 0x04), rf(rec, 0x08)];
        if !pos_raw.iter().all(|v| v.is_finite())
            || (pos_raw[0] == 0.0 && pos_raw[1] == 0.0 && pos_raw[2] == 0.0)
        {
            continue;
        }
        // Color index is `(r10 & 0x1FF)` into `a240` (`16B` per entry: `rgb * w`).
        let ci = (r10 & 0x1FF) as usize;
        if ci >= color_entries {
            continue;
        }
        let col = &cols[ci * 16..(ci + 1) * 16];
        let intensity = rf(col, 12);
        if !intensity.is_finite() || intensity <= 0.0 {
            continue;
        }
        let color_intensity = [
            (rf(col, 0) * intensity).max(0.0),
            (rf(col, 4) * intensity).max(0.0),
            (rf(col, 8) * intensity).max(0.0),
        ];
        if !color_intensity.iter().all(|v| v.is_finite())
            || color_intensity[0].max(color_intensity[1]).max(color_intensity[2]) <= 1e-3
        {
            continue;
        }

        // `0` = point/sphere, `1` = spot, `2` = line/capsule, `3` = rectangle area.
        let kind = ((r18 >> 30) & 3) as u8;
        let dir_raw = [
            f16_to_f32((r14 & 0xFFFF) as u16),
            f16_to_f32((r14 >> 16) as u16),
            f16_to_f32((r18 & 0xFFFF) as u16),
        ];
        let dl = (dir_raw[0] * dir_raw[0] + dir_raw[1] * dir_raw[1] + dir_raw[2] * dir_raw[2]).sqrt();
        let dir = if dl.is_finite() && dl > 1e-4 {
            [dir_raw[0] / dl, dir_raw[1] / dl, dir_raw[2] / dl]
        } else {
            [0.0, 0.0, -1.0]
        };

        let r20 = ru(rec, 0x20);
        let r24 = ru(rec, 0x24);
        let tan_raw = [
            f16_to_f32((r20 & 0xFFFF) as u16),
            f16_to_f32((r20 >> 16) as u16),
            f16_to_f32((r24 & 0xFFFF) as u16),
        ];
        let tl = (tan_raw[0] * tan_raw[0] + tan_raw[1] * tan_raw[1] + tan_raw[2] * tan_raw[2]).sqrt();
        let tangent_a = if tl.is_finite() && tl > 1e-4 {
            [tan_raw[0] / tl, tan_raw[1] / tl, tan_raw[2] / tl]
        } else if dir[2].abs() < 0.9 {
            let cx = -dir[1];
            let cy = dir[0];
            let cl = (cx * cx + cy * cy).sqrt().max(1e-6);
            [cx / cl, cy / cl, 0.0]
        } else {
            [1.0, 0.0, 0.0]
        };

        // `r1c` = `(scale, bias)` for spot cone (`cosOuter = -bias/scale`, `cosInner = (1-bias)/scale`)
        // or rect barn-door A; `r28` = rect barn-door C (`2561af9577c47289`).
        let r28 = ru(rec, 0x28);
        let spot_scale = f16_to_f32((r1c & 0xFFFF) as u16);
        let spot_bias = f16_to_f32((r1c >> 16) as u16);
        let barn_c_scale = f16_to_f32((r28 & 0xFFFF) as u16);
        let barn_c_bias = f16_to_f32((r28 >> 16) as u16);
        let barn_doors = if kind == 3
            && spot_scale.is_finite()
            && spot_bias.is_finite()
            && barn_c_scale.is_finite()
            && barn_c_bias.is_finite()
        {
            [spot_scale, spot_bias, barn_c_scale, barn_c_bias]
        } else {
            [0.0; 4]
        };
        let (outer_cos, inner_cos) = if kind == 1
            && spot_scale.is_finite()
            && spot_bias.is_finite()
            && spot_scale > 1e-4
        {
            let co = (-spot_bias / spot_scale).clamp(-0.99, 0.995);
            let ci = ((1.0 - spot_bias) / spot_scale).clamp(co + 1e-3, 1.0);
            (co, ci)
        } else {
            (-1.0, -1.0)
        };

        // Half-sizes (`0x2C`): `hs_lo = radius / halfWidth`, `hs_hi = tubeLength / halfHeight`.
        // RT shadow-penumbra emitter dimensions (`0x80`, `07c93bfb77fecebb.compute.hlsl:1776,1808-1834`):
        // `shadow_lo = max(0.01, f16(r80 lo16))` (sphere/disk/capsule radius or rect half-width),
        // `shadow_hi = max(0.01, f16(r80 hi16))` (capsule length or rect half-height).
        let r2c = ru(rec, 0x2C);
        let raw_lo = f16_to_f32((r2c & 0xFFFF) as u16);
        let raw_hi = f16_to_f32((r2c >> 16) as u16);
        let hs_lo = if raw_lo.is_finite() && raw_lo > 1e-4 { raw_lo } else { 0.035 };
        let hs_hi = if raw_hi.is_finite() && raw_hi > 1e-4 { raw_hi } else { 0.0 };
        let r80 = ru(rec, 0x80);
        let raw_sh_lo = f16_to_f32((r80 & 0xFFFF) as u16);
        let raw_sh_hi = f16_to_f32((r80 >> 16) as u16);
        let shadow_lo = if raw_sh_lo.is_finite() && raw_sh_lo > 0.01 {
            raw_sh_lo
        } else {
            hs_lo
        };
        let shadow_hi = if raw_sh_hi.is_finite() && raw_sh_hi > 0.01 {
            raw_sh_hi
        } else {
            hs_hi
        };
        let radius = if kind == 3 && shadow_lo.is_finite() && shadow_hi.is_finite() && shadow_lo > 0.01 && shadow_hi > 0.01 {
            (shadow_lo * shadow_hi).sqrt().clamp(0.035, 0.85)
        } else if shadow_lo.is_finite() && shadow_lo > 0.005 {
            shadow_lo.clamp(0.035, 0.85)
        } else {
            0.035
        };
        let (raw_radius, w58) = {
            let w58_raw = rf(rec, 0x58);
            if !w58_raw.is_finite() || w58_raw <= 0.0 {
                continue;
            }
            if kind == 3 && raw_lo.is_finite() && raw_hi.is_finite() && raw_lo > 0.005 && raw_hi > 0.005 {
                ((raw_lo * raw_hi).sqrt(), w58_raw.min(1.0e5))
            } else if raw_lo.is_finite() && raw_lo > 1e-4 {
                // Conserve exact GTA VI physical flux (`w58 * raw_lo^2 == 1.0`) even for
                // small point/capsule bulbs (`raw_lo = 0.001..0.015 m`, `w58 = 4,449..999,999`).
                (raw_lo, w58_raw.min(1.0e7))
            } else {
                (radius, w58_raw.min(1.0 / (radius * radius)))
            }
        };

        // Surface light finite range `1 / R_max^2` is in low 16 bits of `0x0C` (`2561af9577c47289`).
        let r0c = ru(rec, 0x0C);
        let inv_rmax_sq = f16_to_f32((r0c & 0xFFFF) as u16);
        let r_max = if inv_rmax_sq.is_finite() && inv_rmax_sq > 1e-6 {
            (1.0 / inv_rmax_sq.sqrt()).clamp(0.5, 400.0)
        } else {
            100.0
        };

        let w38_raw = rf(rec, 0x38);
        let w3c = ru(rec, 0x3C);
        let translucent_scale = ((w3c >> 16) & 0xFF) as u8;
        let fade_slope_raw = f16_to_f32((w3c & 0xFFFF) as u16);
        let (fade_slope, fade_bias) = if w38_raw.is_finite()
            && fade_slope_raw.is_finite()
            && (w38_raw != 0.0 || fade_slope_raw != 0.0)
        {
            (fade_slope_raw, w38_raw)
        } else {
            (0.0, 1.0)
        };

        let emitter_shift = if kind == 1 {
            ((ru(rec, 0x40) >> 24) & 0xFF) as f32 / 255.0
        } else {
            0.0
        };

        let w44 = ru(rec, 0x44);
        let w5c = ru(rec, 0x5C);
        let sb = [
            f16_to_f32((w44 & 0xFFFF) as u16),
            f16_to_f32((w44 >> 16) as u16),
            f16_to_f32((w5c & 0xFFFF) as u16),
            f16_to_f32((w5c >> 16) as u16),
        ];
        let spot_beam = if kind == 1 && sb.iter().all(|v| v.is_finite()) { sb } else { [0.0; 4] };

        // Exact clip-plane count (`d45b2b89:002ca8..002d60`, BUG-15):
        // bit 24 of `r18` enables up to 11 clip planes; count lives in upper byte of `0x3C`, planes at `0xA0 + k*32`.
        let clip_planes = if (r18 & (1 << 24)) != 0 {
            ((w3c >> 24) & 0xFF).min(11) as u8
        } else {
            0
        };
        let clip_invert = ((r18 >> 27) & 1) != 0;
        let mut clip_plane_data = [[0.0f32; 4]; 12];
        for k in 0..usize::from(clip_planes) {
            let base = 0xA0 + k * 32;
            clip_plane_data[k] = [rf(rec, base), rf(rec, base + 4), rf(rec, base + 8), rf(rec, base + 12)];
        }

        // Exact retail screen-space shadow mask slot (`d45b2b89:@002DD8..@002DFC`): `rec[+0x54] & 0x1FF` (`0x1FF` = unshadowed).
        // Exact retail 136B raster shadow table slot (`2561af95:5835`): `(r10 >> 9) & 0x1FF` (`0x1FF` = none).
        // Exact retail gobo mip count (`d45b2b89:@003144..@003758`): `(r10 >> 18) & 0xF` (0..15, NOT a specular multiplier!).
        let shadow_idx = (ru(rec, 0x54) & 0x1FF) as u16;
        let raster_shadow_idx = ((r10 >> 9) & 0x1FF) as u16;
        let shadow_strength = ((ru(rec, 0x60) >> 24) & 0xFF) as u8;
        let gobo_max_mip = ((r10 >> 18) & 0xF) as u8;
        let w68 = ru(rec, 0x68);
        let w6c = ru(rec, 0x6C);
        let w8c = ru(rec, 0x8C);
        let owner_key52 = ((r24 << 5) & 0xFFE0_0000) | (w6c & 0x001F_FFFF);
        let owner_key53 = (((w6c >> 23) & 1) << 31) | ((w8c >> 3) & 0x001F_FFFF);
        let raw_bias = f16_to_f32((w68 & 0xFFFF) as u16);
        let shadow_near_bias = if raw_bias.is_finite() && raw_bias > 0.0 {
            raw_bias.min(2.0)
        } else {
            0.0
        } + emitter_shift;

        // Retail 2D/Cube Gobo (`d45b2b89:003120..003678, 0048f8..004b5c`) & `+0x4C` matte roughness boost:
        let r30 = ru(rec, 0x30);
        let gobo_srv_idx = r30 & 0x00FF_FFFF;
        let capsule_gobo_blend = ((r30 >> 24) & 0xFF) as u8;
        let r34 = ru(rec, 0x34);
        let raw_gfs = f16_to_f32((r34 & 0xFFFF) as u16);
        let gobo_fade_slope = if raw_gfs.is_finite() { raw_gfs } else { 0.0 };
        let raw_gfb = rf(rec, 0x64);
        let gobo_fade_bias = if raw_gfb.is_finite() { raw_gfb } else { 0.0 };
        let gobo_tint_rgb24 = ru(rec, 0x40) & 0x00FF_FFFF;
        let r4c = ru(rec, 0x4C);
        let area_tex_srv_idx = r4c & 0x00FF_FFFF;
        let min_roughness_boost = ((r4c >> 24) & 0xFF) as u8;
        let area_tex_diff_blend = ((ru(rec, 0x54) >> 9) & 0xFF) as u8;
        let area_tex_uv_scale_raw = ru(rec, 0x74);
        let area_tex_uv_bias_raw = ru(rec, 0x78);
        // Exact retail `a944b2f7:@001D30, @003C6C..@003C9C` hair Karis area-light emitter radius `f16(rec[+0x4A])`:
        let raw_ser = f16_to_f32((ru(rec, 0x48) >> 16) as u16);
        let spec_emit_radius = if raw_ser.is_finite() && raw_ser > 0.0 {
            raw_ser.min(32.0)
        } else {
            0.0
        };
        let gobo_proj_xy_z = if kind == 1 && barn_c_scale.is_finite() && barn_c_bias.is_finite() {
            [barn_c_scale, barn_c_bias]
        } else {
            [0.0, 0.0]
        };
        let r50 = ru(rec, 0x50);
        let pmx = f16_to_f32((r50 & 0xFFFF) as u16);
        let pmy = f16_to_f32((r50 >> 16) as u16);
        let proj_mip_scale_xy = [
            if pmx.is_finite() { pmx } else { 0.0 },
            if pmy.is_finite() { pmy } else { 0.0 },
        ];
        let r70 = ru(rec, 0x70);
        let gsu = f16_to_f32((r70 & 0xFFFF) as u16);
        let gsv = f16_to_f32((r70 >> 16) as u16);
        let gobo_uv_scale = [
            if gsu.is_finite() { gsu } else { 1.0 },
            if gsv.is_finite() { gsv } else { 1.0 },
        ];

        out.push(RageLocalLight {
            slot_idx: i as u16,
            pos_raw,
            dir,
            tangent_a,
            color_intensity,
            kind,
            flags_r18: r18,
            radius,
            raw_radius,
            hs_lo,
            hs_hi,
            shadow_lo,
            shadow_hi,
            w58,
            r_max,
            outer_cos,
            inner_cos,
            fade_slope,
            fade_bias,
            emitter_shift,
            barn_doors,
            spot_beam,
            clip_planes,
            clip_invert,
            clip_plane_data,
            shadow_idx,
            raster_shadow_idx,
            shadow_strength,
            gobo_max_mip,
            owner_key52,
            owner_key53,
            shadow_near_bias,
            gobo_srv_idx,
            capsule_gobo_blend,
            gobo_proj_xy_z,
            gobo_uv_scale,
            proj_mip_scale_xy,
            gobo_tint_rgb24,
            gobo_fade_slope,
            gobo_fade_bias,
            min_roughness_boost,
            spec_emit_radius,
            area_tex_srv_idx,
            area_tex_diff_blend,
            area_tex_uv_scale_raw,
            area_tex_uv_bias_raw,
            proj_mip_scale_raw: r50,
            translucent_scale,
        });
    }
    out
}

/// One decoded 92-byte distant LOD light (`b0f711280e298008` `roots[1] + 0`, stride `0x5C`).
#[derive(Clone, Copy, Debug, Default)]
pub struct RageLodLight {
    pub pos_raw: [f32; 3],
    pub range: f32,
    pub dir: [f32; 3],
    pub is_spot: bool,
    pub cos_outer: f32,
    pub cos_inner: f32,
    pub color_intensity: [f32; 3],
    pub clip_plane: [f32; 4],
    pub has_clip_plane: bool,
}

/// Decodes GTA VI's 92-byte distant LOD light buffer (`b0f711280e298008`: `roots[0] + 70*32`
/// config CBV + `roots[1] + 0` 92B records). Returns `(lights, min_dist, max_dist)`.
pub fn parse_rage_92b_lod_lights(cfg: Option<&[u8]>, recs: &[u8]) -> (Vec<RageLodLight>, f32, f32) {
    let ru = |b: &[u8], off: usize| u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
    let rf = |b: &[u8], off: usize| f32::from_bits(ru(b, off));

    let max_recs = recs.len() / 92;
    if max_recs == 0 {
        return (Vec::new(), 0.0, 0.0);
    }
    let (count, min_dist, max_dist) = if let Some(c) = cfg.filter(|b| b.len() >= 0x88) {
        let cnt = (ru(c, 0x3C) as usize).min(max_recs);
        let d_min = rf(c, 0x80);
        let d_max = rf(c, 0x84);
        (
            cnt,
            if d_min.is_finite() && d_min >= 0.0 { d_min } else { 0.0 },
            if d_max.is_finite() && d_max > 0.0 { d_max } else { 500.0 },
        )
    } else {
        (max_recs, 0.0, 500.0)
    };
    let mut out = Vec::with_capacity(count.min(512));
    for i in 0..count {
        let rec = &recs[i * 92..(i + 1) * 92];
        let pos_raw = [rf(rec, 0x00), rf(rec, 0x04), rf(rec, 0x08)];
        let range = rf(rec, 0x0C);
        let intensity = rf(rec, 0x38);
        if !pos_raw.iter().all(|v| v.is_finite())
            || (pos_raw[0] == 0.0 && pos_raw[1] == 0.0 && pos_raw[2] == 0.0)
            || !range.is_finite()
            || range < 0.25
            || range > 1000.0
            || !intensity.is_finite()
            || intensity <= 1e-4
        {
            continue;
        }
        let packed_col = ru(rec, 0x50);
        let scale = intensity * (1.0 / 255.0);
        let color_intensity = [
            ((packed_col & 0xFF) as f32) * scale,
            (((packed_col >> 8) & 0xFF) as f32) * scale,
            (((packed_col >> 16) & 0xFF) as f32) * scale,
        ];
        if !color_intensity.iter().all(|v| v.is_finite())
            || color_intensity[0].max(color_intensity[1]).max(color_intensity[2]) <= 1e-3
        {
            continue;
        }
        let dir_raw = [rf(rec, 0x10), rf(rec, 0x14), rf(rec, 0x18)];
        let dlen = (dir_raw[0] * dir_raw[0] + dir_raw[1] * dir_raw[1] + dir_raw[2] * dir_raw[2]).sqrt();
        let (is_spot, dir, cos_outer, cos_inner) = if dlen.is_finite() && dlen > 1e-3 {
            let d = [dir_raw[0] / dlen, dir_raw[1] / dlen, dir_raw[2] / dlen];
            let co = rf(rec, 0x2C);
            let inv_delta = rf(rec, 0x34);
            let co_c = if co.is_finite() { co.clamp(-0.99, 0.995) } else { 0.0 };
            let ci_c = if inv_delta.is_finite() && inv_delta > 1e-4 {
                (co_c + 1.0 / inv_delta).clamp(co_c + 1e-3, 1.0)
            } else {
                (co_c + 0.1).min(1.0)
            };
            (true, d, co_c, ci_c)
        } else {
            (false, [0.0, 0.0, -1.0], -1.0, -1.0)
        };
        let cp = [rf(rec, 0x40), rf(rec, 0x44), rf(rec, 0x48), rf(rec, 0x4C)];
        let has_clip_plane = cp.iter().all(|v| v.is_finite())
            && (cp[0].abs() > 1e-5 || cp[1].abs() > 1e-5 || cp[2].abs() > 1e-5);
        out.push(RageLodLight {
            pos_raw,
            range,
            dir,
            is_spot,
            cos_outer,
            cos_inner,
            color_intensity,
            clip_plane: if has_clip_plane { cp } else { [0.0; 4] },
            has_clip_plane,
        });
    }
    (out, min_dist, max_dist)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oct24_and_f16_roundtrip_cleanly() {
        for v in [0.0_f32, 0.04, 0.18, 1.0, -3.5, 64.0] {
            let h = f32_to_f16(v);
            let back = f16_to_f32(h);
            assert!((back - v).abs() <= v.abs() * 0.002 + 1e-4, "{v} -> {back}");
        }
        // Encode (0, 0, 1) -> oct24 (0.5, 0.5) -> [2047.5/4095, 2047.5/4095]
        let n = decode_rage_oct24([128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0]);
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        assert!((len - 1.0).abs() < 1e-5);
        // Measured `car-palms` sunlit car hood `gbuf1.gba = (152, 58, 66)` must face (+X, -Y, +Z) toward sun!
        let hood = decode_rage_oct24([152.0 / 255.0, 58.0 / 255.0, 66.0 / 255.0]);
        assert!(hood[0] > 0.45 && hood[1] < -0.70 && hood[2] > 0.25, "car_hood oct24 X/Y order: {hood:?}");
    }

    #[test]
    fn decodes_chrome_and_clearcoat_without_binary_cliffs() {
        // Sweep chrome -> dusty chrome smoothly: verify metallic & roughness stay continuous!
        let mut prev_metal = 1.0_f32;
        for step in 0..=20 {
            let dust = step as f32 / 20.0;
            let spec = 0.95 * (1.0 - dust) + 0.25 * dust;
            let rough = 0.05 * (1.0 - dust) + 0.55 * dust;
            let m = decode_rage_gbuffer_pixel(
                [dust * 0.2, dust * 0.18, dust * 0.15, 1.0 / 255.0],
                [1.0 - rough, 0.5, 0.5, 0.5],
                [spec, spec, spec, 127.0 / 255.0],
                [0.0, dust, 0.0, 0.0],
                [0.08, 0.5, 0.5, 0.5],
            );
            assert!(m.metallic <= prev_metal + 1e-5);
            assert!((m.clearcoat_weight - (1.0 - dust)).abs() < 0.02);
            prev_metal = m.metallic;
        }
    }

    #[test]
    fn oct_unorm32_matches_upstream_rtxpt_v2_oct_to_ndir() {
        // Exact mirror of `OctToNDirUnorm32` in `RTXPT-v2/Rtxpt/Shaders/PathTracer/Utils/Utils.hlsli:163-170`.
        let decode_upstream = |packed: u32| -> [f32; 3] {
            let px = ((packed & 0xFFFF) as f32 / 65534.0).clamp(0.0, 1.0) * 2.0 - 1.0;
            let py = (((packed >> 16) & 0xFFFF) as f32 / 65534.0).clamp(0.0, 1.0) * 2.0 - 1.0;
            let fx = px * 2.0 - 1.0;
            let fy = py * 2.0 - 1.0;
            let nz = 1.0 - fx.abs() - fy.abs();
            let t = (-nz).clamp(0.0, 1.0);
            let nx = fx + if fx >= 0.0 { -t } else { t };
            let ny = fy + if fy >= 0.0 { -t } else { t };
            let len = (nx * nx + ny * ny + nz * nz).sqrt();
            [nx / len, ny / len, nz / len]
        };
        let dirs = [
            [-0.673_785_15, 0.528_592_65, -0.516_336_56], // water-deck dir_from
            [-0.255_441_3, 0.628_885_57, -0.734_338_3],   // car-palms dir_from
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
            [0.577_350_26, 0.577_350_26, 0.577_350_26],
            [-0.577_350_26, -0.577_350_26, -0.577_350_26],
            [0.8, -0.4, 0.447_213_6],
            [-0.3, -0.7, 0.648_074_07],
        ];
        for d in dirs {
            let packed = oct_encode_unorm32(d);
            let back = decode_upstream(packed);
            let dot = d[0] * back[0] + d[1] * back[1] + d[2] * back[2];
            assert!(dot > 0.9999, "oct_unorm32 mismatch for {d:?} -> {back:?} (dot={dot})");
        }
    }

    #[test]
    fn decodes_shadow_table_forward_and_reverse_z() {
        let mut raw = vec![0u8; 2 * 136];
        let wf = |buf: &mut [u8], base: usize, off: usize, v: f32| {
            buf[base + off..base + off + 4].copy_from_slice(&v.to_bits().to_le_bytes());
        };
        wf(&mut raw, 0, 92, 0.25);
        wf(&mut raw, 0, 100, 0.001);
        wf(&mut raw, 136, 92, -0.25);
        wf(&mut raw, 136, 100, -1.001);
        let s = decode_shadow_table_136b(&raw);
        assert_eq!(s.len(), 2);
        assert!((s[0].z_near - 0.004).abs() < 1e-5);
        assert!((s[0].z_far - 4.004).abs() < 1e-5);
        assert!((s[1].z_near - 0.004).abs() < 1e-5);
        assert!((s[1].z_far - 4.004).abs() < 1e-5);
    }

    #[test]
    fn preserves_bit17_character_lights_and_conserves_small_bulb_flux() {
        let mut recs = vec![0u8; 3 * 512];
        let mut cols = vec![0u8; 3 * 16];
        let wu = |buf: &mut [u8], base: usize, off: usize, v: u32| {
            buf[base + off..base + off + 4].copy_from_slice(&v.to_le_bytes());
        };
        let wf = |buf: &mut [u8], base: usize, off: usize, v: f32| {
            wu(buf, base, off, v.to_bits());
        };
        for i in 0..3usize {
            wf(&mut cols, i * 16, 0, 1.0);
            wf(&mut cols, i * 16, 4, 0.8);
            wf(&mut cols, i * 16, 8, 0.6);
            wf(&mut cols, i * 16, 12, 100.0);
        }
        // Light 0: bit 17 set (character rig spot) -> MUST be kept!
        wf(&mut recs, 0, 0x00, 1.13);
        wf(&mut recs, 0, 0x04, -0.23);
        wf(&mut recs, 0, 0x08, 1.35);
        wu(&mut recs, 0, 0x10, 0);
        wu(&mut recs, 0, 0x18, 0x6003_B819);
        wu(&mut recs, 0, 0x2C, (f32_to_f16(0.30) as u32) | ((f32_to_f16(0.001) as u32) << 16));
        wf(&mut recs, 0, 0x58, 1.0 / (0.30 * 0.30));

        // Light 1: small bulb (raw_lo = 0.013, w58 = 5923.7) -> flux w58 * raw_radius^2 == 1.0!
        wf(&mut recs, 512, 0x00, 5.0);
        wf(&mut recs, 512, 0x04, 1.0);
        wf(&mut recs, 512, 0x08, 2.0);
        wu(&mut recs, 512, 0x10, 1);
        wu(&mut recs, 512, 0x18, 0x0001_0000);
        wu(&mut recs, 512, 0x2C, (f32_to_f16(0.013) as u32) | ((f32_to_f16(0.001) as u32) << 16));
        wf(&mut recs, 512, 0x58, 1.0 / (0.013 * 0.013));

        // Light 2: bit 25 (`NO_GI_BOUNCE`) set -> preserved for primary direct lighting (gated out on secondary bounces in HLSL),
        // with retail 2D Spot Gobo (`+0x30` SRV, `+0x40` tint, `+0x70` UV scale, `+0x4C` matte roughness boost)!
        wf(&mut recs, 1024, 0x00, 2.0);
        wf(&mut recs, 1024, 0x04, 2.0);
        wf(&mut recs, 1024, 0x08, 2.0);
        wu(&mut recs, 1024, 0x10, 2);
        wu(&mut recs, 1024, 0x18, 0x4200_0000); // kind=1 (spot) | bit 25 (NO_GI_BOUNCE)
        wu(&mut recs, 1024, 0x30, 512 | (128 << 24));
        wu(&mut recs, 1024, 0x40, 0x00FF_8040);
        wu(&mut recs, 1024, 0x48, (f32_to_f16(0.35) as u32) << 16);
        wu(&mut recs, 1024, 0x4C, 255 << 24);
        wu(&mut recs, 1024, 0x70, (f32_to_f16(1.5) as u32) | ((f32_to_f16(2.0) as u32) << 16));
        wf(&mut recs, 1024, 0x58, 10.0);

        let parsed = parse_rage_512b_lights(&recs, &cols);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].flags_r18, 0x6003_B819);
        let flux_factor = parsed[1].w58 * parsed[1].raw_radius * parsed[1].raw_radius;
        assert!((flux_factor - 1.0).abs() < 0.05, "flux_factor={flux_factor}");
        assert_eq!(parsed[2].flags_r18 & 0x0200_0000, 0x0200_0000);
        assert_eq!(parsed[2].gobo_srv_idx, 512);
        assert_eq!(parsed[2].gobo_tint_rgb24, 0x00FF_8040);
        assert_eq!(parsed[2].min_roughness_boost, 255);
        assert!((parsed[2].spec_emit_radius - 0.35).abs() < 0.01);
        assert!((parsed[2].gobo_uv_scale[0] - 1.5).abs() < 0.02);
        assert!((parsed[2].gobo_uv_scale[1] - 2.0).abs() < 0.02);

        // Verify `PathTracerBridgeDonut.hlsli::RageIsPedPrimarySurface` bitmask (`0x207C_00C0`)
        // matches GTA VI's exact `RAGE_MAT_SKIN | RAGE_MAT_HAIR | RAGE_MAT_CLOTH | RAGE_MAT_EYE_CORNEA`.
        let ped_flags = RAGE_MAT_SKIN | RAGE_MAT_HAIR | RAGE_MAT_CLOTH | RAGE_MAT_EYE_CORNEA;
        let mut mask = 0u32;
        for mat_id in 0..32u32 {
            if (decode_rage_mat_flags(mat_id) & ped_flags) != 0 {
                mask |= 1u32 << mat_id;
            }
        }
        assert_eq!(mask, 0x207C_00C0);
    }

    #[test]
    fn decodes_hair_strand_and_head_normals_and_preserves_mirror_clearcoat_roughness() {
        // `matId == 6` (`RAGE_MAT_HAIR`, `a944b2f732760372.pixel.asm:335-414, 702-837`):
        // `GBuffer1.gba` (Oct24) = `N_strand`, `Extra4.ba` (Oct16) = `N_head`.
        let hair = decode_rage_gbuffer_pixel(
            [0.2, 0.15, 0.1, 6.0 / 255.0],
            [0.65, 0.0, 8.0 / 255.0, 128.0 / 255.0],
            [0.15, 0.15, 0.15, 1.0],
            [0.5, 0.0, 0.0, 0.0],
            [0.5, 0.25, 0.5, 0.5],
        );
        assert_eq!(hair.mat_id, 6);
        assert!(hair.normal_w[2] > 0.99, "hair N_strand should decode from GBuffer1.gba Oct24, got {:?}", hair.normal_w);
        let head_n = decode_rage_oct16([0.5, 0.5]);
        assert!(head_n[2] > 0.99, "hair N_head should decode from Extra4.ba Oct16, got {:?}", head_n);

        // `matId == 1` (`RAGE_MAT_CLEARCOAT`, `d45b2b89:000ad0`): preserves exact unclamped `Extra4.r`
        // for the 2-lobe coat (`alphaCoat = max(0.001, coatRough^2)`) and never artificially polishes base roughness.
        let car = decode_rage_gbuffer_pixel(
            [0.58, 0.0, 0.0, 1.0 / 255.0],
            [0.59, 0.5, 0.5, 0.5],
            [0.13, 0.13, 0.13, 127.0 / 255.0],
            [0.5, 0.0, 1.0, 0.07],
            [2.0 / 255.0, 0.5, 0.5, 0.5],
        );
        assert_eq!(car.mat_id, 1);
        assert!(
            (car.clearcoat_roughness - 2.0 / 255.0).abs() < 1e-4,
            "expected unclamped retail Extra4.r clearcoat roughness (~0.00784), got {}",
            car.clearcoat_roughness
        );
        assert!(
            (car.roughness - 0.41).abs() < 0.01,
            "smooth coat must not artificially polish rough base (max, never min): got {}",
            car.roughness
        );

        // `matId == 10` (`HAZE`, `be640574`) & `matId == 28` (`BLURTRANSMISSION`, `0e44bcc5`):
        let haze = decode_rage_gbuffer_pixel(
            [0.8, 0.8, 0.8, 10.0 / 255.0],
            [0.85, 0.0, 8.0 / 255.0, 128.0 / 255.0],
            [0.9, 0.9, 0.9, 0.5],
            [0.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
        );
        assert_eq!(haze.mat_id, 10);
        assert!((haze.roughness - 0.045).abs() < 1e-4);

        let bt = decode_rage_gbuffer_pixel(
            [1.0, 1.0, 1.0, 28.0 / 255.0],
            [0.6, 0.0, 8.0 / 255.0, 128.0 / 255.0],
            [0.2, 0.2, 0.2, 0.5],
            [0.0, 0.0, 0.0, 0.0],
            [0.9, 0.7, 0.5, 0.0],
        );
        assert_eq!(bt.mat_id, 28);
        assert!((bt.translucency - 0.5).abs() < 1e-4);
        assert!((bt.diffuse_albedo[0] - 0.4).abs() < 1e-4, "expected diffScale = 1 - 0.6*1.0 = 0.4");
    }

    #[test]
    fn decodes_cloth_sheen_satin_bedspread_and_matte_cotton_separately() {
        // Real `ch2-sarc0001` satin bedspread pixel (`matId == 18 = RAGE_MAT_CLOTH | RAGE_MAT_SHEEN_FOL`):
        // `gbuf1.r = 0.8275` (`1 - r = 0.1725`) is Charlie sheen roughness with strong golden sheen
        // (`extra4.ba = 0xba, 0x3a`, `u16 = 0x3aba` -> RGB555 `(26, 21, 14)/31`), preserving silky
        // satin diamond-stitch highlights (`roughness ~0.255`) while zero-sheen dry cloth stays matte (`0.88`).
        let bed = decode_rage_gbuffer_pixel(
            [0x79 as f32 / 255.0, 0x2f as f32 / 255.0, 0x09 as f32 / 255.0, 18.0 / 255.0],
            [0xd3 as f32 / 255.0, 0xc1 as f32 / 255.0, 0x08 as f32 / 255.0, 0x51 as f32 / 255.0],
            [0x1f as f32 / 255.0, 0x1f as f32 / 255.0, 0x1f as f32 / 255.0, 0.0],
            [0x7f as f32 / 255.0, 0.0, 0xcb as f32 / 255.0, 0x11 as f32 / 255.0],
            [0xab as f32 / 255.0, 0xef as f32 / 255.0, 0xba as f32 / 255.0, 0x3a as f32 / 255.0],
        );
        assert_eq!(bed.mat_id, 18);
        assert_eq!(bed.metallic, 0.0);
        assert!(
            bed.roughness > 0.22 && bed.roughness < 0.30,
            "satin bedspread with strong golden sheen must keep crisp sheen roughness (~0.255), got {}",
            bed.roughness
        );
        assert!(
            bed.specular_f0[0] > 0.45 && bed.specular_f0[0] > bed.specular_f0[1] && bed.specular_f0[1] > bed.specular_f0[2],
            "expected warm orange-tinted sheen F0_eff, got {:?}",
            bed.specular_f0
        );
        assert!(
            bed.diffuse_albedo[0] > 0.20 && bed.diffuse_albedo[0] < 0.30,
            "expected energy-conserved diffuse_albedo ~0.25, got {:?}",
            bed.diffuse_albedo
        );

        // Zero-sheen `matId == 18` cloth must still stay matte (`~0.88`).
        let matte = decode_rage_gbuffer_pixel(
            [0.3, 0.3, 0.3, 18.0 / 255.0],
            [0xd3 as f32 / 255.0, 0.5, 0.5, 0.5],
            [0x1f as f32 / 255.0, 0x1f as f32 / 255.0, 0x1f as f32 / 255.0, 0.0],
            [0.5, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0],
        );
        assert!(matte.roughness > 0.85, "zero-sheen matId=18 cloth must stay matte (~0.88), got {}", matte.roughness);

        // `matId == 19` (`SSS | CLOTH | SHEEN_FOL`): `gbuf2.g` carries per-pixel dry base GGX roughness.
        let cloth19 = decode_rage_gbuffer_pixel(
            [0.4, 0.2, 0.1, 19.0 / 255.0],
            [0.85, 0.5, 0.5, 0.5],
            [0.12, 0.72, 0.0, 0.0],
            [0.5, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0xba as f32 / 255.0, 0x3a as f32 / 255.0],
        );
        assert_eq!(cloth19.mat_id, 19);
        assert!((cloth19.roughness - 0.72).abs() < 1e-3, "matId=19 dry roughness must read gbuf2.g=0.72, got {}", cloth19.roughness);

        // Live `ch1-sarc0000` `matId == 7` (`TL_PS_PBR_MATERIAL_SHEEN`, `78a7a69c077ecfdc`) pixel:
        // `gbuf0 = 0x079da8a6`, `gbuf1 = 0xec06c75d` (`sheenRough = 1 - 93/255 = 0.6353`),
        // `gbuf2 = 0x5e1f1f1f` (`trans = 94/255 = 0.3686`), `extra3 = 0x11e20081` (`dryness = 1.0`),
        // `extra4 = 0xda505352` (`baseRoughDry = 218/255 = 0.8549`).
        let sheen7 = decode_rage_gbuffer_pixel(
            [0.3813, 0.3916, 0.3372, 7.0 / 255.0],
            [0x5d as f32 / 255.0, 0xc7 as f32 / 255.0, 0x06 as f32 / 255.0, 0xec as f32 / 255.0],
            [0x1f as f32 / 255.0, 0x1f as f32 / 255.0, 0x1f as f32 / 255.0, 0x5e as f32 / 255.0],
            [0x81 as f32 / 255.0, 0x00 as f32 / 255.0, 0xe2 as f32 / 255.0, 0x11 as f32 / 255.0],
            [0x52 as f32 / 255.0, 0x53 as f32 / 255.0, 0x50 as f32 / 255.0, 0xda as f32 / 255.0],
        );
        assert_eq!(sheen7.mat_id, 7);
        assert_eq!(sheen7.metallic, 0.0);
        assert!((sheen7.roughness - 218.0 / 255.0).abs() < 1e-3, "matId=7 dry base roughness must use Extra4.a=0.8549, got {}", sheen7.roughness);
        assert!((sheen7.translucency - 94.0 / 255.0).abs() < 1e-3, "matId=7 translucency must match gbuf2.a*dryness, got {}", sheen7.translucency);
        assert!((sheen7.diffuse_albedo[0] - 0.3813 * (1.0 - 0.6 * (2.0 * 94.0 / 255.0))).abs() < 1e-3);
    }

    #[test]
    fn decodes_92b_distant_lod_lights() {
        let mut cfg = vec![0u8; 0x90];
        cfg[0x3C..0x40].copy_from_slice(&2u32.to_le_bytes());
        cfg[0x80..0x84].copy_from_slice(&70.0f32.to_le_bytes());
        cfg[0x84..0x88].copy_from_slice(&400.0f32.to_le_bytes());

        let mut recs = vec![0u8; 2 * 92];
        let wf = |buf: &mut [u8], base: usize, off: usize, v: f32| {
            buf[base + off..base + off + 4].copy_from_slice(&v.to_le_bytes());
        };
        let wu = |buf: &mut [u8], base: usize, off: usize, v: u32| {
            buf[base + off..base + off + 4].copy_from_slice(&v.to_le_bytes());
        };
        // Record 0: omnidirectional warm orange dock lantern at 137.5 m.
        wf(&mut recs, 0, 0x00, -115.0);
        wf(&mut recs, 0, 0x04, -75.0);
        wf(&mut recs, 0, 0x08, -4.8);
        wf(&mut recs, 0, 0x0C, 22.0);
        wf(&mut recs, 0, 0x38, 120.0);
        wu(&mut recs, 0, 0x50, 0x0040_90FF); // R=255, G=144, B=64

        // Record 1: downward spotlight with clip plane.
        wf(&mut recs, 92, 0x00, 80.0);
        wf(&mut recs, 92, 0x04, 40.0);
        wf(&mut recs, 92, 0x08, 6.0);
        wf(&mut recs, 92, 0x0C, 30.0);
        wf(&mut recs, 92, 0x18, -1.0);
        wf(&mut recs, 92, 0x2C, 0.5);
        wf(&mut recs, 92, 0x34, 4.0);
        wf(&mut recs, 92, 0x38, 255.0);
        wf(&mut recs, 92, 0x48, 1.0);
        wf(&mut recs, 92, 0x4C, 2.0);
        wu(&mut recs, 92, 0x50, 0x00FF_FFFF);

        let (parsed, d_min, d_max) = parse_rage_92b_lod_lights(Some(&cfg), &recs);
        assert_eq!(parsed.len(), 2);
        assert!((d_min - 70.0).abs() < 1e-5 && (d_max - 400.0).abs() < 1e-5);
        assert!(!parsed[0].is_spot);
        assert!((parsed[0].color_intensity[0] - 120.0).abs() < 0.1);
        assert!(parsed[0].color_intensity[0] > parsed[0].color_intensity[1] && parsed[0].color_intensity[1] > parsed[0].color_intensity[2]);
        assert!(parsed[1].is_spot && parsed[1].has_clip_plane);
        assert!((parsed[1].cos_inner - 0.75).abs() < 1e-4);
    }
}
