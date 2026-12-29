//! Native GTA VI RTXPT v2 engine hooks: secondary-hit PBR material sidecar (`0x4EE0570`, `0x6A87C0`),
//! 360-degree + adjacent-MLO-room local lights (DARNER_LIGHT_OMNI=1), MLO roomId tagging
//! (DARNER_MLO_ROOMID=1), HD BVH LOD0 + < 10 cm clutter promotion, and 100% vanilla Stock auto-revert.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

pub(crate) fn install(base: usize, hooks: &darner_game::hooks::Hooks) {
    darner_input::set_virtual_sticks_provider(|| {
        (
            crate::render::rtxpt_v2::live_suite::virtual_left_stick(),
            crate::render::rtxpt_v2::live_suite::virtual_right_stick(),
        )
    });
    material_sidecar(base, hooks);
    bvh_quality(base, hooks);
}
static MAT_BUILD_HIT_REC_ORIG: AtomicUsize = AtomicUsize::new(0);
static MAT_PED_PATCH_ORIG: AtomicUsize = AtomicUsize::new(0);
static MAT_RESOLVE_TEX_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_PED_HANDLE_IS_NULL_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_PED_HANDLE_RESOLVE_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_SHADER_TABLE_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_TEX_HEAP_BASE_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_ROUTE_IDX_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_HIT_RECORDS_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_SHADER_REG_COUNT_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_SHADER_REG_SLOTS_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static MAT_SHADER_DEF_POOL_GLOBAL: AtomicUsize = AtomicUsize::new(0);

// BUG-17(a): Lock-free type_id -> layered_kind lookup populated once from GTA VI's retail
// shader registry (sub_14325D710: 0x8420AA0, 0x8420AA8, 0xAB83EC0).
//   0 = standard single-layer
//   1 = standard_2lyr* (cbv0 +0x50 = L1 tile)
//   2 = standard_2lyr_pxm* (cbv0 +0x54 = L1 tile)
//   3 = standard_3lyr* (cbv0 +0x50/+0xA4 = L1/L2 tiles)
//   4 = standard_4lyr* (cbv0 +0x50/+0xA4/+0xF4 = L1/L2/L3 tiles)
static SHADER_LAYERED_INIT: AtomicU8 = AtomicU8::new(0);
static SHADER_LAYERED_TABLE: [AtomicU8; 2048] = {
    const ZERO: AtomicU8 = AtomicU8::new(0);
    [ZERO; 2048]
};

#[inline]
fn classify_shader_layered_kind(joaat: u32) -> u8 {
    match joaat {
        // BUG-61 + BUG-54: Restrict hardcoded `standard_{2,3,4}lyr_ground` `t_RageMatHeap` offsets
        // strictly to verified ground/cutout-ground variants — NEVER lump `standard_2lyr_iridescence`,
        // `standard_2lyr_roadsign`, or generic sculptural `standard_2lyr` variants whose shifted
        // `matTexTable` binds linear PRM/normal maps at `+0x00`/`+0x10` (turning reflected sculptures purple!).
        // Family 1: standard_2lyr_ground* (non-PXM, cbv0 +0x50 = L1 tile)
        0xCD8C_EB5E // standard_2lyr_ground
        | 0x4CE5_3879 // standard_2lyr_cutout_hbb_ground
        | 0xB618_26E9 // trunk_2lyr
        => 1,
        // Family 2: standard_2lyr_pxm_ground* (PXM-shifted cbv0 +0x54 = L1 tile)
        0x1251_CAE5 // standard_2lyr_pxm_ground
        => 2,
        // Family 3: standard_3lyr_ground*
        0x1485_1398 // standard_3lyr_ground
        | 0x7C2E_18F4 // standard_3lyr_pxm_ground
        => 3,
        // Family 4: standard_4lyr_ground*
        0x4C8A_2879 // standard_4lyr_ground
        | 0xC197_E6A3 // standard_4lyr_pxm_ground
        => 4,
        // Family 5: standard_uber_2lyr* (R[+0x40] tex + R[+0x38] cbv1 UV tiling + splat/vc1)
        0x86C1_26F5 // standard_uber_2lyr_pxm_hbb
        => 5,
        // Family 6: standard_uber_4lyr* / 8lyr (matId == 26 pebbled parking-lot asphalt!)
        0x88A3_2075 // standard_uber_4lyr
        | 0x388F_8FB6 // standard_uber_4lyr_dfm_dm_hbb
        | 0xF8E1_F225 // standard_uber_4lyr_dfm_dm_hbb_uv3
        | 0x61FA_D45C // standard_uber_4lyr_dpm_dfm_dm_hbb
        | 0x4049_7278 // standard_uber_4lyr_dpm_dfm_dm_hbb_uv3
        | 0x61E0_9DF7 // standard_uber_4lyr_dpm_dm_hbb
        | 0x0AD5_4CB9 // standard_uber_4lyr_dpm_dm_hbb_uv3
        | 0xD5BD_C029 // standard_uber_4lyr_hbo_dm_hbb
        | 0x6F96_8246 // standard_uber_4lyr_mud_dm_hbb
        | 0x1AE1_7FD6 // standard_uber_4lyr_mud_dm_hbb_uv3
        | 0x5A71_E7E1 // standard_uber_4lyr_pxm
        | 0x4A57_9BBF // standard_uber_4lyr_pxm_hbb
        | 0xB21F_1BA5 // standard_uber_4lyr_pxm_hbb_fixuv1
        | 0x27E5_C49D // standard_uber_4lyr_pxm_hbb_uv3
        | 0x1009_8C2C // standard_uber_4lyr_pxm_uv3
        | 0x360E_396B // standard_uber_4lyr_spx_dm_hbb
        | 0x76FC_FF28 // standard_uber_4lyr_spx_dm_hbb_uv3
        | 0x7543_CEFC // standard_uber_4lyr_uv3
        | 0x509A_2E3C // standard_uber_8lyr_pxm_hbb
        => 6,
        _ => 0,
    }
}

/// Returns `true` strictly for GTA VI non-BVH fur-ground & grass-terrain shaders (`standard_fur*`,
/// `terrain_*grass*`, `terrain_uber_*`, `grass_batch*`). Packed into bit 3 of `SHADER_LAYERED_TABLE`
/// -> bit 24 of `RageMaterialSidecar::shader_type_flags`, so screen-space `t_RageBentCones` diffuse
/// micro-occlusion runs ONLY on non-BVH grass/fur terrain and NEVER on buildings, walls, cars,
/// interiors, furniture, asphalt, or 3D BVH props (100% pure Path-Traced GI everywhere else!).
#[inline]
fn is_fur_or_grass_terrain_shader(joaat: u32) -> bool {
    matches!(
        joaat,
        0x4FD1_F714 // standard_fur
        | 0x9B45_DC3D // standard_fur_ground
        | 0x6A00_337C // standard_with_fur
        | 0x375D_7F6F // standard_with_fur_ground
        | 0x3187_3A26 // terrain_lod_2lyr_grass_wetness
        | 0xD76A_D078 // terrain_lod_grass_wetness
        | 0xD0CC_DBFB // terrain_uber_4lyr_dpm_dm_hbb
        | 0x2CB1_9C4A // terrain_uber_4lyr_quicksand_dm_hbb
        | 0x7584_B19B // terrain_uber_4lyr_snow_dm_hbb
        | 0x8A0B_759D // terrain_cb_w_4lyr_2tex_blend
        | 0x10D7_3576 // grass_batch
        | 0xC54B_6CB2 // grass_batch_camera_aligned
        | 0x2719_C90F // grass_batch_camera_facing_wind
        | 0xF309_36D2 // grass_batch_filler
        | 0x4FC7_0B35 // grass_batch_floating_veg
        | 0x453B_500C // grass_batch_floating_veg_tess
        | 0x3917_F504 // grass_batch_floating_veg_wind
        | 0xC2F0_94ED // grass_batch_nobump
        | 0xFFD4_3C48 // grass_batch_underwater
        | 0x3B0C_BEDB // grass_batch_wind
    )
}

/// Lazily scans GTA VI's live shader registry once and returns layered_kind (0..=4) for 	ype_id.
///
/// # Safety
/// Reads validated retail global pointers populated by sub_14325D710.
#[inline]
unsafe fn lookup_shader_layered_kind(type_id: u16) -> u8 {
    if SHADER_LAYERED_INIT.load(Ordering::Acquire) == 0
        && SHADER_LAYERED_INIT.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok()
    {
        let cnt_g = MAT_SHADER_REG_COUNT_GLOBAL.load(Ordering::Acquire);
        let slots_g = MAT_SHADER_REG_SLOTS_GLOBAL.load(Ordering::Acquire);
        let pool_g = MAT_SHADER_DEF_POOL_GLOBAL.load(Ordering::Acquire);
        if cnt_g != 0 && slots_g != 0 && pool_g != 0 {
            // SAFETY: retail globals initialized before any 0x4EE0570 call.
            let count = unsafe { *(cnt_g as *const u32) } as usize;
            // SAFETY: retail pointer to { joaat: u32, def_off: u32 }[count].
            let slots_ptr = unsafe { *(slots_g as *const usize) };
            // SAFETY: retail shader def pool base pointer.
            let pool_base = unsafe { *(pool_g as *const usize) };
            if count > 0 && count <= 16_384 && is_valid_user_ptr(slots_ptr) && is_valid_user_ptr(pool_base) {
                let mut matched = 0u32;
                let mut matched_fur_grass = 0u32;
                let mut f_counts = [0u32; 7];
                for i in 0..count {
                    // SAFETY: i < count within live retail registry array.
                    let pair = unsafe { *((slots_ptr + i * 8) as *const [u32; 2]) };
                    let joaat = pair[0];
                    let def_off = pair[1] as usize;
                    if joaat == 0 || def_off == 0 {
                        continue;
                    }
                    let kind = classify_shader_layered_kind(joaat);
                    let is_fur_grass = is_fur_or_grass_terrain_shader(joaat);
                    if kind == 0 && !is_fur_grass {
                        continue;
                    }
                    let def_addr = pool_base.wrapping_add(def_off);
                    if !is_valid_user_ptr(def_addr) {
                        continue;
                    }
                    // SAFETY: def + 0xCFC active flag & def + 0xD14 	ype_id per sub_14325D710.
                    let active = unsafe { *((def_addr + 0xCFC) as *const u8) };
                    if active == 0 {
                        continue;
                    }
                    // SAFETY: def + 0xD14 holds u16 	ype_id.
                    let tid = unsafe { *((def_addr + 0xD14) as *const u16) } as usize;
                    if tid < SHADER_LAYERED_TABLE.len() {
                        let packed = (kind & 7) | if is_fur_grass { 8 } else { 0 };
                        SHADER_LAYERED_TABLE[tid].store(packed, Ordering::Relaxed);
                        if kind != 0 {
                            matched += 1;
                            f_counts[kind as usize] += 1;
                        }
                        if is_fur_grass {
                            matched_fur_grass += 1;
                        }
                    }
                }
                tracing::info!(
                    registry_count = count,
                    matched_layered = matched,
                    matched_fur_grass,
                    f2 = f_counts[1],
                    f2_pxm = f_counts[2],
                    f3 = f_counts[3],
                    f4 = f_counts[4],
                    f5_uber2 = f_counts[5],
                    f6_uber4 = f_counts[6],
                    "hook: initialized retail multi-layer ground/road & fur-grass shader registry (BUG-17a/36)"
                );
                SHADER_LAYERED_INIT.store(2, Ordering::Release);
            } else {
                SHADER_LAYERED_INIT.store(0, Ordering::Release);
            }
        } else {
            SHADER_LAYERED_INIT.store(0, Ordering::Release);
        }
    }
    let idx = usize::from(type_id);
    if idx < SHADER_LAYERED_TABLE.len() {
        SHADER_LAYERED_TABLE[idx].load(Ordering::Relaxed)
    } else {
        0
    }
}
static MAT_GET_VEH_SHADER_FX_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_GET_VEH_MOD_BY_CAT_FN: AtomicUsize = AtomicUsize::new(0);
static MAT_VEH_GET_PAINT_RGB_FN: AtomicUsize = AtomicUsize::new(0);

static VEH_PAINT_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<usize, [f32; 3]>>> =
    std::sync::OnceLock::new();
static PENDING_VEH_ROUTES: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<usize, Vec<usize>>>> =
    std::sync::OnceLock::new();

fn veh_paint_cache() -> &'static std::sync::Mutex<std::collections::HashMap<usize, [f32; 3]>> {
    VEH_PAINT_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::with_capacity(256)))
}

fn pending_veh_routes() -> &'static std::sync::Mutex<std::collections::HashMap<usize, Vec<usize>>> {
    PENDING_VEH_ROUTES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::with_capacity(64)))
}

#[inline]
fn pack_linear_rgb10(lin_rgb: [f32; 3]) -> u32 {
    let r10 = (lin_rgb[0].clamp(0.0, 1.0) * 1023.0).round() as u32;
    let g10 = (lin_rgb[1].clamp(0.0, 1.0) * 1023.0).round() as u32;
    let b10 = (lin_rgb[2].clamp(0.0, 1.0) * 1023.0).round() as u32;
    (r10 & 1023) | ((g10 & 1023) << 10) | ((b10 & 1023) << 20)
}

static PENDING_VEH_ROUTES_COUNT: AtomicUsize = AtomicUsize::new(0);

fn backfill_pending_vehicle_routes(dh_key: usize, lin_rgb: [f32; 3]) {
    if PENDING_VEH_ROUTES_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let routes = {
        let mut pending = pending_veh_routes().lock().unwrap_or_else(|e| e.into_inner());
        let removed = pending.remove(&dh_key);
        PENDING_VEH_ROUTES_COUNT.store(pending.len(), Ordering::Release);
        removed
    };
    if let Some(routes) = routes {
        let rgb10 = pack_linear_rgb10(lin_rgb);
        let mut patched = 0usize;
        for r in routes {
            if crate::render::rtxpt_v2::material_sidecar::patch_cbv_tint(r, rgb10) {
                patched += 1;
            }
        }
        if patched > 0 {
            static BACKFILL_LOG: AtomicU32 = AtomicU32::new(0);
            if BACKFILL_LOG.fetch_add(1, Ordering::Relaxed) < 12 {
                tracing::info!(
                    dh = format_args!("{dh_key:#x}"),
                    patched_routes = patched,
                    linear_rgb = ?lin_rgb,
                    "hook: backfilled delayed native vehicle paint RGB onto sidecar routes"
                );
            }
        }
    }
}

#[inline]
fn is_valid_user_ptr(addr: usize) -> bool {
    (0x1_0000..0x7FFF_FFFF_FFFF).contains(&addr) && (addr & 7) == 0
}

#[inline]
fn is_unset_veh_shader_rgb(rgb: [f32; 3]) -> bool {
    if !rgb.iter().all(|v| v.is_finite()) {
        return true;
    }
    let r = (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    r >= 253 && g <= 2 && (141..=145).contains(&b)
}

#[inline]
fn srgb_to_linear_f32(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
}

/// Resolves a live vehicle's primary paint RGB in linear space (`[0..1]`) from its `fwDrawData*`
/// (`dh` = `*(CVehicle + 0x28)` = `*(ctx + 0x08)` in `0x4EE0570`) and optional `CVehicle*` (`veh_opt`,
/// available in `0x22C3E0`). Checks `CCustomShaderEffectVehicle + 0x154` first (custom RGB paint),
/// then falls back to the equipped MetaVehicle primary paint swatch (`0xFDB5_08CB`).
///
/// # Safety
/// Caller must pass a valid live `fwDrawData*` (`dh`) for a vehicle (`etype == 1`) and, when
/// `Some`, its owning `CVehicle*`.
unsafe fn resolve_vehicle_primary_paint_linear(
    dh: *const u8,
    veh_opt: Option<*const u8>,
) -> Option<([f32; 3], &'static str)> {
    let dh_addr = dh as usize;
    if !is_valid_user_ptr(dh_addr) {
        return None;
    }
    let get_fx_addr = MAT_GET_VEH_SHADER_FX_FN.load(Ordering::Relaxed);
    if get_fx_addr != 0 {
        type GetFxFn = extern "system" fn(u64) -> u64;
        // SAFETY: `get_veh_shader_effect` (`0x4F5_6F90`) takes `fwDrawData*` (`dh`) directly and returns `CCustomShaderEffectVehicle*`.
        let get_fx: GetFxFn = unsafe { std::mem::transmute(get_fx_addr) };
        let fx = get_fx(dh_addr as u64) as usize;
        if is_valid_user_ptr(fx) {
            // SAFETY: `CCustomShaderEffectVehicle + 0x154` holds primary custom RGB `[f32; 3]` (`veh_shader_rgb`).
            let rgb = unsafe { *((fx + 0x154) as *const [f32; 3]) };
            if rgb.iter().all(|c| c.is_finite() && *c >= 0.0 && *c <= 1.05)
                && (rgb[0] > 0.001 || rgb[1] > 0.001 || rgb[2] > 0.001)
                && !is_unset_veh_shader_rgb(rgb)
            {
                return Some((
                    [
                        srgb_to_linear_f32(rgb[0]),
                        srgb_to_linear_f32(rgb[1]),
                        srgb_to_linear_f32(rgb[2]),
                    ],
                    "shader_fx",
                ));
            }
        }
    }

    let get_mod_addr = MAT_GET_VEH_MOD_BY_CAT_FN.load(Ordering::Relaxed);
    let get_rgb_addr = MAT_VEH_GET_PAINT_RGB_FN.load(Ordering::Relaxed);
    if let Some(veh) = veh_opt
        && is_valid_user_ptr(veh as usize)
        && get_mod_addr != 0
        && get_rgb_addr != 0
    {
        // SAFETY: `CVehicle + 0x9C` holds the live `u32` entity ID (`ped_entity_id`) in retail 1.0.2.1.
        let ent_id = unsafe { *(veh.add(0x9C) as *const u32) };
        if ent_id != 0 {
            type GetModByCatFn = extern "system" fn(*mut u32, u32, u32);
            type GetPaintRgbFn = extern "system" fn(u32, *mut u32, *mut u32, *mut u32) -> u8;
            // SAFETY: both RVAs (`0x124_4DC0`, `0x4AA_DA80`) are verified retail 1.0.2.1 read-only lookups.
            let get_mod: GetModByCatFn = unsafe { std::mem::transmute(get_mod_addr) };
            let get_rgb: GetPaintRgbFn = unsafe { std::mem::transmute(get_rgb_addr) };
            let mut item_hash: u32 = 0;
            // `0xFDB5_08CB` = `veh_paint_cat_primary`.
            get_mod(&mut item_hash, ent_id, 0xFDB5_08CB);
            if item_hash != 0 {
                let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                if get_rgb(item_hash, &mut r, &mut g, &mut b) != 0 {
                    let srgb = [
                        (r.min(255) as f32) / 255.0,
                        (g.min(255) as f32) / 255.0,
                        (b.min(255) as f32) / 255.0,
                    ];
                    return Some((
                        [
                            srgb_to_linear_f32(srgb[0]),
                            srgb_to_linear_f32(srgb[1]),
                            srgb_to_linear_f32(srgb[2]),
                        ],
                        "mod_swatch",
                    ));
                }
            }
        }
    }
    None
}

fn cache_vehicle_paint_if_needed(dh: *const u8, veh: *const u8) {
    let key = dh as usize;
    if !is_valid_user_ptr(key) {
        return;
    }
    let existing = {
        let cache = veh_paint_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.get(&key).copied()
    };
    if let Some(lin_rgb) = existing {
        backfill_pending_vehicle_routes(key, lin_rgb);
        return;
    }
    // SAFETY: `dh` (`*(veh + 0x28)`) and `veh` are live pointers from `0x22C3E0` with `etype == 1`.
    if let Some((lin_rgb, source)) = unsafe { resolve_vehicle_primary_paint_linear(dh, Some(veh)) } {
        {
            let mut cache = veh_paint_cache().lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= 2048 {
                cache.clear();
            }
            cache.insert(key, lin_rgb);
        }
        backfill_pending_vehicle_routes(key, lin_rgb);
        static CACHE_LOG: AtomicU32 = AtomicU32::new(0);
        if CACHE_LOG.fetch_add(1, Ordering::Relaxed) < 16 {
            tracing::info!(
                dh = format_args!("{key:#x}"),
                source,
                linear_rgb = ?lin_rgb,
                "hook: cached native vehicle primary paint RGB (0x22C3E0)"
            );
        }
    } else {
        static CACHE_MISS_LOG: AtomicU32 = AtomicU32::new(0);
        if CACHE_MISS_LOG.fetch_add(1, Ordering::Relaxed) < 8 {
            // SAFETY: `veh` is a valid live `CVehicle*` from `0x22C3E0`.
            let ent_id = if is_valid_user_ptr(veh as usize) {
                unsafe { *(veh.add(0x9C) as *const u32) }
            } else {
                0
            };
            let mut item_hash: u32 = 0;
            let get_mod_addr = MAT_GET_VEH_MOD_BY_CAT_FN.load(Ordering::Relaxed);
            if ent_id != 0 && get_mod_addr != 0 {
                type GetModByCatFn = extern "system" fn(*mut u32, u32, u32);
                // SAFETY: verified retail read-only lookup (`0x124_4DC0`).
                let get_mod: GetModByCatFn = unsafe { std::mem::transmute(get_mod_addr) };
                get_mod(&mut item_hash, ent_id, 0xFDB5_08CB);
            }
            let mut fx_rgb = [-1.0f32; 3];
            let mut fx_rgb2 = [-1.0f32; 3];
            let get_fx_addr = MAT_GET_VEH_SHADER_FX_FN.load(Ordering::Relaxed);
            if get_fx_addr != 0 {
                type GetFxFn = extern "system" fn(u64) -> u64;
                // SAFETY: verified retail `get_veh_shader_effect` (`0x4F5_6F90`).
                let get_fx: GetFxFn = unsafe { std::mem::transmute(get_fx_addr) };
                let fx = get_fx(key as u64) as usize;
                if is_valid_user_ptr(fx) {
                    // SAFETY: `+0x154` / `+0x20C` (stride `0xB8` from `+0x128`) are `CCustomShaderEffectVehicle` primary/secondary RGB.
                    fx_rgb = unsafe { *((fx + 0x154) as *const [f32; 3]) };
                    fx_rgb2 = unsafe { *((fx + 0x20C) as *const [f32; 3]) };
                }
            }
            tracing::info!(
                dh = format_args!("{key:#x}"),
                veh = format_args!("{:#x}", veh as usize),
                ent_id,
                item_hash = format_args!("{item_hash:#x}"),
                fx_rgb = ?fx_rgb,
                fx_rgb2 = ?fx_rgb2,
                "hook: resolve_vehicle_primary_paint_linear returned None (0x22C3E0)"
            );
        }
    }
}

/// Resolves a ped `comp_table` texture handle (`+0x00` diffuse, `+0x08` 2D palette, `+0x18` alt diffuse)
/// into `(srv_slot, desc_ptr, tex_height)` using the exact two retail helpers called by `0x006A87C0`.
///
/// # Safety
/// Caller must guarantee `handle` comes from a valid live ped component entry and `tex_heap_base` is valid.
unsafe fn resolve_ped_comp_handle_srv(handle: u64, tex_heap_base: usize) -> (u32, usize, u16) {
    if handle == 0 || tex_heap_base == 0 {
        return (0, 0, 0);
    }
    let is_null_addr = MAT_PED_HANDLE_IS_NULL_FN.load(Ordering::Relaxed);
    let resolve_addr = MAT_PED_HANDLE_RESOLVE_FN.load(Ordering::Relaxed);
    if is_null_addr == 0 || resolve_addr == 0 {
        return (0, 0, 0);
    }
    type IsNullFn = extern "system" fn(u64) -> u8;
    type ResolveFn = extern "system" fn(u64) -> *const u8;
    // SAFETY: both addresses are verified retail functions with these exact ABIs (`0x006A87EB`, `0x006A87F7`).
    let is_null_fn: IsNullFn = unsafe { std::mem::transmute(is_null_addr) };
    if is_null_fn(handle) != 0 {
        return (0, 0, 0);
    }
    // SAFETY: `is_null_fn(handle) == 0` guarantees `resolve_fn` returns a valid `grcTexture*`.
    let resolve_fn: ResolveFn = unsafe { std::mem::transmute(resolve_addr) };
    let tex = resolve_fn(handle);
    let tex_addr = tex as usize;
    if tex_addr < 0x1_0000 || (tex_addr & 7) != 0 {
        return (0, 0, 0);
    }
    // SAFETY: `grcTexture` layout (`+0x3A` u16 height, `+0x28` view ptr, `view + 0x18` descriptor ptr) verified in `0x006A87FC`.
    unsafe {
        let tex_h = *(tex.add(0x3A) as *const u16);
        let view = *(tex.add(0x28) as *const *const u8);
        let view_addr = view as usize;
        if view_addr < 0x1_0000 || (view_addr & 7) != 0 {
            return (0, 0, tex_h);
        }
        let desc_ptr = *(view.add(0x18) as *const usize);
        if desc_ptr <= tex_heap_base {
            return (0, 0, tex_h);
        }
        let slot = ((desc_ptr - tex_heap_base) >> 5) as u32;
        if (16..1_000_000).contains(&slot) {
            (slot, desc_ptr, tex_h)
        } else {
            (0, 0, tex_h)
        }
    }
}

extern "system" fn mat_build_hit_record_detour(
    ctx: *const u8,
    out_rec: *mut u8,
    mask_a: u32,
    mask_b: u32,
    vb_srv_extra: u32,
    flag: u8,
) {
    type Original = extern "system" fn(*const u8, *mut u8, u32, u32, u32, u8);
    // SAFETY: `MAT_BUILD_HIT_REC_ORIG` holds the original `0x4EE0570` trampoline with this 6-arg ABI.
    let original: Original = unsafe { std::mem::transmute(MAT_BUILD_HIT_REC_ORIG.load(Ordering::Acquire)) };
    original(ctx, out_rec, mask_a, mask_b, vb_srv_extra, flag);

    if !crate::render::rtxpt_v2::is_armed() || ctx.is_null() || out_rec.is_null() {
        return;
    }
    let resolve_addr = MAT_RESOLVE_TEX_FN.load(Ordering::Relaxed);
    let table_global = MAT_SHADER_TABLE_GLOBAL.load(Ordering::Relaxed);
    let heap_global = MAT_TEX_HEAP_BASE_GLOBAL.load(Ordering::Relaxed);
    let route_global = MAT_ROUTE_IDX_GLOBAL.load(Ordering::Relaxed);
    let recs_global = MAT_HIT_RECORDS_GLOBAL.load(Ordering::Relaxed);
    if resolve_addr == 0 || table_global == 0 || heap_global == 0 || route_global == 0 {
        return;
    }

    // SAFETY: all addresses are verified retail globals and `0x4EE0570` just validated `ctx` & filled `out_rec`.
    unsafe {
        let entity = *(ctx.add(0x08) as *const *const u8);
        let recs_base = if recs_global != 0 { *(recs_global as *const usize) } else { 0 };
        let rec_addr = out_rec as usize;
        let in_hit_table = recs_base != 0
            && rec_addr >= recs_base
            && (rec_addr - recs_base) < 16384 * 0x74
            && (rec_addr - recs_base).is_multiple_of(0x74);
        let cached_static_build = !in_hit_table && entity.is_null();
        let route_idx = if in_hit_table {
            (rec_addr - recs_base) / 0x74
        } else if cached_static_build {
            0usize
        } else {
            usize::from(*(route_global as *const u16)) & 0x3FFF
        };
        let out_rec_38 = *(out_rec.add(0x38) as *const u32);
        let diffuse_srv = (*(out_rec.add(0x34) as *const u32)) & 0x07FF_FFFF;
        // Cached static drawables (CBaseModelInfo::BuildCachedHitRecords, 0x1452ED350, entity == NULL)
        // have no per-frame route_idx and are indexed solely via the diffuse_srv hash table (16384..81920).
        if cached_static_build && diffuse_srv < 16 {
            return;
        }
        // During Stock (!is_enabled() while armed), fast-skip already-captured static routes (~1 atomic load)
        // so Stock FPS pays zero steady-state overhead while still capturing boot-time static routes (BUG-35/39)!
        if !crate::render::rtxpt_v2::is_enabled()
            && if cached_static_build {
                crate::render::rtxpt_v2::material_sidecar::has_hash_diff(diffuse_srv)
            } else {
                crate::render::rtxpt_v2::material_sidecar::has_exact_route_diff(route_idx, diffuse_srv)
            }
        {
            return;
        }
        let tex_heap_base = *(heap_global as *const usize);

        let entity_type = if !entity.is_null() { *entity.add(0x138) } else { 0xFF };
        let ped_table_offsets: Option<(usize, usize)> = if entity.is_null() {
            None
        } else {
            match entity_type {
                0 | 0x15 => Some((0x5C0, 0x868)),
                0x12 => Some((0x4C0, 0x768)),
                0x13 => Some((0x660, 0x908)),
                _ => None,
            }
        };
        let is_ped_entity = ped_table_offsets.is_some();
        let ctx_flags = *(ctx.add(0x8C) as *const u32);
        let mut ped_tint_srv = 0u32;
        let mut raw_ped_rows = 0x00FF_FFFFu32;
        let mut pal_desc_ptr = 0usize;
        let mut comp_table: *const u8 = std::ptr::null();
        let mut comp_count: usize = 0;
        let comp_idx = usize::from(*ctx.add(0x92));
        if let Some((tbl_off, cnt_off)) = ped_table_offsets
            && tex_heap_base != 0
        {
            comp_table = *(entity.add(tbl_off) as *const *const u8);
            comp_count = (*(entity.add(cnt_off) as *const u32) as usize).min(64);
            if !comp_table.is_null() && comp_idx < comp_count && !(ctx_flags == 0x1 && comp_idx == 0) {
                let candidate_rows = (*(comp_table.add(comp_idx * 0x80 + 0x54) as *const u32)) & 0x00FF_FFFF;
                if (candidate_rows & 0xFF) != 0xFF {
                    raw_ped_rows = candidate_rows;
                }
            }
            let ped_pal_tex = *(ctx.add(0x70) as *const *const u8);
            let pal_addr = ped_pal_tex as usize;
            if pal_addr >= 0x1_0000 && (pal_addr & 7) == 0 {
                let h = *(ped_pal_tex.add(0x3A) as *const u16);
                let view = *(ped_pal_tex.add(0x28) as *const *const u8);
                let view_addr = view as usize;
                if h > 1 && view_addr >= 0x1_0000 && (view_addr & 7) == 0 {
                    let desc_ptr = *(view.add(0x18) as *const usize);
                    if desc_ptr > tex_heap_base {
                        let slot = ((desc_ptr - tex_heap_base) >> 5) as u32;
                        if (36..1_000_000).contains(&slot) {
                            ped_tint_srv = slot;
                            pal_desc_ptr = desc_ptr;
                        }
                    }
                }
            }
            if ped_tint_srv == 0 {
                let rec_srv = (*(out_rec.add(0x3C) as *const u32)) & 0x07FF_FFFF;
                if (36..1_000_000).contains(&rec_srv) {
                    ped_tint_srv = rec_srv;
                    pal_desc_ptr = tex_heap_base + (rec_srv as usize) * 32;
                }
            }
        }

        let match_ped_comp_rows = |want_diff: u32, want_tint: u32| -> Option<(u32, u32, usize)> {
            if comp_table.is_null() || comp_count == 0 || tex_heap_base == 0 {
                return None;
            }
            let mut tint_only_hit: Option<(u32, u32, usize)> = None;
            for ci in 0..comp_count {
                let entry_ptr = comp_table.add(ci * 0x80);
                let rows = (*(entry_ptr.add(0x54) as *const u32)) & 0x00FF_FFFF;
                if (rows & 0xFF) == 0xFF {
                    continue;
                }
                let pal_hndl = *(entry_ptr.add(0x08) as *const u64);
                let (c_pal_srv, c_pal_desc, c_pal_h) = resolve_ped_comp_handle_srv(pal_hndl, tex_heap_base);
                if c_pal_srv < 36 || (c_pal_h != 0 && c_pal_h <= 1) {
                    continue;
                }
                let diff_hndl0 = *(entry_ptr.add(0x00) as *const u64);
                let diff_hndl1 = *(entry_ptr.add(0x18) as *const u64);
                let (c_diff0, _, _) = resolve_ped_comp_handle_srv(diff_hndl0, tex_heap_base);
                let (c_diff1, _, _) = resolve_ped_comp_handle_srv(diff_hndl1, tex_heap_base);
                if want_diff >= 36 && (c_diff0 == want_diff || c_diff1 == want_diff) {
                    return Some((rows, c_pal_srv, c_pal_desc));
                }
                if want_tint >= 36 && c_pal_srv == want_tint && tint_only_hit.is_none() {
                    tint_only_hit = Some((rows, c_pal_srv, c_pal_desc));
                }
            }
            tint_only_hit
        };

        let mirror_ped_pal = |srv: u32, desc: usize| {
            if srv < 36 || desc == 0 {
                return;
            }
            static MIRRORED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
            let first = {
                let mut seen = MIRRORED.lock().unwrap_or_else(|e| e.into_inner());
                if seen.contains(&srv) {
                    false
                } else {
                    if seen.len() < 128 {
                        seen.push(srv);
                    }
                    true
                }
            };
            if first {
                // Native Views::seen mirrors every title descriptor 1:1 automatically.
            }
        };

        if (ctx_flags & 0x138) != 0 {
            if cached_static_build {
                return;
            }
            if is_ped_entity
                && ((raw_ped_rows & 0xFF) == 0xFF || ped_tint_srv < 36)
                && let Some((rows, srv, desc)) = match_ped_comp_rows(diffuse_srv, ped_tint_srv)
            {
                raw_ped_rows = rows;
                ped_tint_srv = srv;
                pal_desc_ptr = desc;
            }
            let valid_ped_tint = is_ped_entity && ped_tint_srv >= 36 && (raw_ped_rows & 0xFF) != 0xFF;
            let mut flags = 1u32;
            if is_ped_entity {
                flags |= 1 << 6;
            }
            if valid_ped_tint {
                mirror_ped_pal(ped_tint_srv, pal_desc_ptr);
                flags |= (1 << 4) | ((raw_ped_rows & 0x00FF_FFFF) << 8);
            }
            crate::render::rtxpt_v2::material_sidecar::publish(
                route_idx,
                crate::render::rtxpt_v2::material_sidecar::RageMaterialSidecar {
                    tint_srv: if valid_ped_tint { ped_tint_srv } else { 0 },
                    diffuse_srv_check: diffuse_srv,
                    pbr_packed0: flags,
                    ..Default::default()
                },
            );
            return;
        }

        let shader = *(ctx as *const *const u8);
        let table = *(table_global as *const *const u8);
        if shader.is_null() || table.is_null() || tex_heap_base == 0 {
            return;
        }
        let def = *(shader as *const *const u8);
        if def.is_null() {
            return;
        }
        let type_id = *(def.add(0xD14) as *const u16);
        let inner = *(def as *const *const u8);
        let shader_params = *(shader.add(0x10) as *const *const u8);
        if inner.is_null() || shader_params.is_null() {
            return;
        }
        let param_count = usize::from(*inner.add(0x04));
        let param_descs = *(inner.add(0x50) as *const *const u8);
        if param_count == 0 || param_descs.is_null() {
            return;
        }

        let entry = table.add(usize::from(type_id) * 0x30);
        let entry_flags = *(entry as *const u32);
        let schema_kind = entry_flags & 3;
        let draw_bucket_mask = *(shader.add(0x3C) as *const u32);
        let out_rec_word0 = *(out_rec as *const u32);
        let raw_cutoff = *(out_rec.add(0x54) as *const f32);
        let has_alpha_cutoff = raw_cutoff > 0.0 && raw_cutoff.is_finite();
        // Pure forward alpha/glass shader (`RB_ALPHA` bit 1 or `RB_GLASS` bucket 4 without `RB_OPAQUE` bit 0
        // and without an alpha-test cutout threshold — `RB_ALPHA` tree foliage uses `raw_cutoff > 0`)
        // or RAGE native transparent-glass sentinel bit 14 (`word0 & 0x4000`, set from `entry_flags & 0x18000` in `0x4EE0570`).
        let is_alpha_glass = (!has_alpha_cutoff
            && (draw_bucket_mask & 1) == 0
            && (draw_bucket_mask & 0x12) != 0)
            || ((out_rec_word0 & 0x4000) != 0);
        type ResolveTex = extern "system" fn(*const u8, u16) -> *const u8;
        let resolve_tex: ResolveTex = std::mem::transmute(resolve_addr);

        let resolve_slot = |byte_off: usize| -> u32 {
            let idx = usize::from(*entry.add(byte_off));
            if idx == 0 || idx > param_count {
                return 0;
            }
            let pdesc = param_descs.add(idx * 16);
            if *pdesc.sub(4) != 0 {
                return 0;
            }
            let data_off = *(pdesc.sub(8) as *const u16);
            let tex = resolve_tex(shader_params, data_off);
            let tex_addr = tex as usize;
            if tex_addr < 0x1_0000 || (tex_addr & 7) != 0 {
                return 0;
            }
            let desc_ptr = *(tex.add(0x18) as *const usize);
            if desc_ptr <= tex_heap_base {
                return 0;
            }
            let slot = ((desc_ptr - tex_heap_base) >> 5) as u32;
            if (16..1_000_000).contains(&slot) { slot } else { 0 }
        };

        let bump_srv = resolve_slot(0x09);
        // BUG-17(a): On `schema_kind == 2`, `entry[+0x0A..+0x0D]` are higher-layer Diffuse textures, NOT PRM.
        let s0 = if schema_kind == 2 { 0 } else { resolve_slot(0x0A) };
        let s_alt = if schema_kind == 2 { 0 } else { resolve_slot(0x0E) };
        let is_veh_schema1 = schema_kind == 1 && !is_ped_entity;
        let is_world_schema0 = schema_kind == 0 && !is_ped_entity && entity_type != 1;
        let diff_fmt = if (is_veh_schema1 || is_world_schema0) && diffuse_srv >= 36 {
            crate::render::rtxpt_v2::bridge::shader_view_dxgi_format(
                (tex_heap_base + (diffuse_srv as usize) * 32) as u64,
            )
        } else {
            None
        };
        // BUG-61: Reject linear non-sRGB textures (3-channel PRM `BC1_UNORM/BC7_UNORM/RGBA8_UNORM`
        // AND 2-channel BC5/RG normal/mask maps!) as `diff_is_non_albedo` on BOTH vehicle `schema_kind == 1`
        // AND world/prop `schema_kind == 0` (plus `diffuse_srv == s_alt` PRM slot `+0x0E`), preventing
        // bare metallic world sculptures/props with no albedo map from sampling linear PRM `(R=metal,
        // G=rough, B=AO)` as bright glowing violet/magenta diffuse & metallic `specularF0`!
        let diff_is_non_albedo = diffuse_srv >= 16
            && (diffuse_srv == bump_srv
                || diffuse_srv == s0
                || (s_alt != 0 && diffuse_srv == s_alt)
                || ((is_veh_schema1 || is_world_schema0)
                    && diff_fmt.is_some_and(|fmt| !crate::render::rtxpt_v2::bridge::is_srgb_dxgi_format(fmt))));
        // World/prop `schema_kind == 0` sRGB diffuse texture with a multi-bit alpha channel (`BC2`/`BC3`/`BC7`/`RGBA8`):
        // GTA VI encodes glass bottle opacity (`diffuse.a < 0.85`) directly in `diffuse.a` even on `OPAQUE` BLAS
        // geometry (`rawCutoff == 0`), so shadow rays check `diffuse.a` only when this format flag is set.
        let has_diffuse_alpha = is_world_schema0
            && diff_fmt.is_some_and(|fmt| {
                crate::render::rtxpt_v2::bridge::is_srgb_dxgi_format(fmt)
                    && crate::render::rtxpt_v2::bridge::has_multi_bit_alpha_dxgi_format(fmt)
            });
        let spec_srv = if schema_kind == 2 {
            0
        } else if s0 != 0 && (s0 != diffuse_srv || diff_is_non_albedo) {
            s0
        } else {
            s_alt
        };
        let spec2_srv = if schema_kind == 2 { 0 } else if spec_srv == s0 { s_alt } else { 0 };
        let emissive_srv = if schema_kind == 0 { resolve_slot(0x0B) } else { 0 };
        let shader_tint_srv = resolve_slot(0x2D);
        let mut tint_srv = if ped_tint_srv >= 36 {
            ped_tint_srv
        } else if shader_tint_srv >= 36 {
            pal_desc_ptr = tex_heap_base + (shader_tint_srv as usize) * 32;
            shader_tint_srv
        } else {
            0
        };

        let ctx_94 = *(ctx.add(0x94) as *const u32);
        let studio_off = ctx_94 & 0x00FF_FFFF;
        let is_studio_ped = is_ped_entity
            && schema_kind == 3
            && (ctx_flags & 2) != 0
            && ctx_94 != 0xFFFF_FFFF
            && out_rec_38 == studio_off
            && (studio_off as usize) + 3840 <= 4_915_200;

        if is_ped_entity
            && !is_studio_ped
            && ((raw_ped_rows & 0xFF) == 0xFF || tint_srv < 36)
            && let Some((rows, srv, desc)) = match_ped_comp_rows(diffuse_srv, tint_srv)
        {
            raw_ped_rows = rows;
            if srv >= 36 {
                tint_srv = srv;
                pal_desc_ptr = desc;
            }
        }
        let effective_ped_tint = is_ped_entity && !is_studio_ped && tint_srv >= 36 && (raw_ped_rows & 0xFF) != 0xFF;
        if effective_ped_tint {
            mirror_ped_pal(tint_srv, pal_desc_ptr);
        }

        let mut flags = 1u32;
        if bump_srv != 0 {
            flags |= 1 << 1;
        }
        if spec_srv != 0 {
            flags |= 1 << 2;
        }
        if emissive_srv != 0 {
            flags |= 1 << 3;
        }
        if is_ped_entity {
            flags |= 1 << 6;
        }
        if is_studio_ped {
            flags |= 1 << 5;
            static ONCE_SP: std::sync::Once = std::sync::Once::new();
            ONCE_SP.call_once(|| {
                tracing::info!(route_idx, studio_off, diffuse_srv, type_id, "hook: first StudioPed material captured (0x4EE0570)");
            });
        } else if effective_ped_tint {
            flags |= (1 << 4) | ((raw_ped_rows & 0x00FF_FFFF) << 8);
            static ONCE_PT: std::sync::Once = std::sync::Once::new();
            ONCE_PT.call_once(|| {
                tracing::info!(route_idx, tint_srv, raw_ped_rows = format_args!("{raw_ped_rows:#x}"), diffuse_srv, "hook: first ped 2D TintPaletteTex captured (0x4EE0570)");
            });
        }

        // Capture live RGB10 CBV tint for ped hair dye (`[ctx + 0x38]`: `[0..3]` root RGB, `[4..7]` tip RGB).
        let mut out_spec2 = spec2_srv;
        let mut missed_veh_dh: usize = 0;
        let rec_cutoff = *(out_rec.add(0x54) as *const f32);
        if is_ped_entity
            && !is_studio_ped
            && !effective_ped_tint
            && (diffuse_srv == 0 || (rec_cutoff.is_finite() && rec_cutoff > 0.0))
        {
            let hair_cbv = *(ctx.add(0x38) as *const *const f32);
            let haddr = hair_cbv as usize;
            if (0x1_0000..0x7FFF_FFFF_FFFF).contains(&haddr) && (haddr & 3) == 0 {
                let c0 = [*hair_cbv.add(0), *hair_cbv.add(1), *hair_cbv.add(2)];
                let c1 = [*hair_cbv.add(4), *hair_cbv.add(5), *hair_cbv.add(6)];
                if c0.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                    && c1.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                {
                    let tr = c0[0].max(c1[0]);
                    let tg = c0[1].max(c1[1]);
                    let tb = c0[2].max(c1[2]);
                    let tmax = tr.max(tg).max(tb);
                    if tmax > 0.002 && tmax <= 1.0 {
                        let r10 = (tr.clamp(0.0, 1.0) * 1023.0).round() as u32;
                        let g10 = (tg.clamp(0.0, 1.0) * 1023.0).round() as u32;
                        let b10 = (tb.clamp(0.0, 1.0) * 1023.0).round() as u32;
                        out_spec2 = (r10 & 1023) | ((g10 & 1023) << 10) | ((b10 & 1023) << 20);
                        flags |= 1 << 7;
                        static ONCE_HAIR: std::sync::Once = std::sync::Once::new();
                        ONCE_HAIR.call_once(|| {
                            tracing::info!(route_idx, diffuse_srv, rgb = ?[tr, tg, tb], "hook: first ped hair dye CBV captured (0x4EE0570)");
                        });
                    }
                }
            }
        } else if !is_ped_entity
            && (schema_kind == 1 || type_id == 478 || (entity_type == 1 && diffuse_srv == 31))
        {
            let cached = {
                let cache = veh_paint_cache().lock().unwrap_or_else(|e| e.into_inner());
                cache.get(&(entity as usize)).copied()
            };
            let resolved = cached
                .map(|c| (c, "cached"))
                .or_else(|| resolve_vehicle_primary_paint_linear(entity, None));
            if let Some((lin_rgb, source)) = resolved {
                out_spec2 = pack_linear_rgb10(lin_rgb);
                flags |= 1 << 7;
                static VEH_LOG_COUNT: AtomicU32 = AtomicU32::new(0);
                if VEH_LOG_COUNT.fetch_add(1, Ordering::Relaxed) < 6 {
                    tracing::info!(
                        route_idx,
                        entity_type,
                        type_id,
                        schema_kind,
                        diffuse_srv,
                        source,
                        linear_rgb = ?lin_rgb,
                        "hook: native vehicle paint RGB captured (0x4EE0570)"
                    );
                }
            } else {
                missed_veh_dh = entity as usize;
                static VEH_MISS_LOG: AtomicU32 = AtomicU32::new(0);
                if VEH_MISS_LOG.fetch_add(1, Ordering::Relaxed) < 6 {
                    tracing::info!(
                        route_idx,
                        entity = format_args!("{:#x}", entity as usize),
                        entity_type,
                        type_id,
                        schema_kind,
                        diffuse_srv,
                        "hook: vehicle paint lookup missed (0x4EE0570)"
                    );
                }
            }
        }


        // BUG-39: Cached static tinted props (standard, standard_dirt 0ee452e7, etc. built via
        // 0x1452ED350 with entity == NULL) never set word0 & 0x10000 or R[+0x3C], yet their
        // entry[+0x2D] (shader_tint_srv) IS their live 1D TintPaletteTex SRV! Preserve it in
        // sidecar.tint_srv with bit 25 (has_1d_tint_pal) so HLSL resolves live t_EntityTintTable
        // -> t_TintRowTable (fallback t_RageMatHeap[R[+0x60]+0]) 1:1 with retail Stage-2 resolve!
        let has_1d_tint_pal = !is_ped_entity
            && !is_studio_ped
            && !effective_ped_tint
            && entity_type != 1
            && schema_kind == 0
            && shader_tint_srv >= 36;
        let sidecar_entry = crate::render::rtxpt_v2::material_sidecar::RageMaterialSidecar {
            bump_srv,
            spec_srv,
            emissive_srv,
            spec2_srv: out_spec2,
            tint_srv: if is_studio_ped {
                studio_off
            } else if effective_ped_tint {
                tint_srv
            } else if has_1d_tint_pal {
                shader_tint_srv
            } else {
                0
            },
            shader_type_flags: u32::from(type_id)
                | ((schema_kind & 3) << 16)
                | (u32::from(is_alpha_glass) << 18)
                | (u32::from(diff_is_non_albedo) << 19)
                | (u32::from(has_diffuse_alpha) << 20)
                | {
                    let lp = lookup_shader_layered_kind(type_id);
                    (u32::from(if schema_kind == 0 || schema_kind == 2 { lp & 7 } else { 0 }) << 21)
                        | (u32::from((lp >> 3) & 1) << 24)
                }
                | (u32::from(has_1d_tint_pal) << 25),
            pbr_packed0: flags,
            diffuse_srv_check: diffuse_srv,
        };
        if cached_static_build {
            crate::render::rtxpt_v2::material_sidecar::publish_hash_only(sidecar_entry);
        } else {
            crate::render::rtxpt_v2::material_sidecar::publish(route_idx, sidecar_entry);
        }
        if missed_veh_dh != 0 {
            let late_hit = {
                let cache = veh_paint_cache().lock().unwrap_or_else(|e| e.into_inner());
                cache.get(&missed_veh_dh).copied()
            };
            if let Some(lin_rgb) = late_hit {
                crate::render::rtxpt_v2::material_sidecar::patch_cbv_tint(route_idx, pack_linear_rgb10(lin_rgb));
            } else {
                let mut pending = pending_veh_routes().lock().unwrap_or_else(|e| e.into_inner());
                if pending.len() >= 512 {
                    pending.clear();
                }
                let list = pending.entry(missed_veh_dh).or_default();
                if list.len() < 64 && !list.contains(&route_idx) {
                    list.push(route_idx);
                }
                PENDING_VEH_ROUTES_COUNT.store(pending.len(), Ordering::Release);
            }
        }

        static LOG_COUNT: AtomicU64 = AtomicU64::new(0);
        let n = LOG_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n == 2048 || n == 32768 {
            let (writes, with_bump, with_spec, with_emissive, with_ped_tint, with_studio_ped, with_cbv_tint) =
                crate::render::rtxpt_v2::material_sidecar::stats();
            tracing::info!(
                writes,
                with_bump,
                with_spec,
                with_emissive,
                with_ped_tint,
                with_studio_ped,
                with_cbv_tint,
                sample_route = route_idx,
                sample_type_id = type_id,
                sample_diff = diffuse_srv,
                "hook: RTXPT v2 material sidecar capture stats (0x4EE0570)"
            );
        }
    }
}

extern "system" fn mat_ped_patch_hit_record_detour(
    hit_rec: *mut u8,
    table: *const u8,
    count: u32,
    packed: u32,
) {
    type Original = extern "system" fn(*mut u8, *const u8, u32, u32);
    // SAFETY: `MAT_PED_PATCH_ORIG` holds the original `0x006A87C0` trampoline with this 4-arg ABI.
    let original: Original = unsafe { std::mem::transmute(MAT_PED_PATCH_ORIG.load(Ordering::Acquire)) };
    original(hit_rec, table, count, packed);

    if !crate::render::rtxpt_v2::is_armed() || hit_rec.is_null() || table.is_null() {
        return;
    }
    let comp_idx = ((packed >> 16) & 0xFF) as usize;
    if comp_idx >= count as usize {
        return;
    }
    let recs_global = MAT_HIT_RECORDS_GLOBAL.load(Ordering::Relaxed);
    let route_global = MAT_ROUTE_IDX_GLOBAL.load(Ordering::Relaxed);
    // SAFETY: `0x006A87C0` just validated `hit_rec` and `table[comp_idx]`, and both globals are verified retail addresses.
    unsafe {
        let raw_ped_rows = (*(table.add(comp_idx * 0x80 + 0x54) as *const u32)) & 0x00FF_FFFF;
        let diffuse_srv = (*(hit_rec.add(0x34) as *const u32)) & 0x07FF_FFFF;
        let tint_srv = (*(hit_rec.add(0x3C) as *const u32)) & 0x07FF_FFFF;
        if !(36..1_000_000).contains(&tint_srv) || (raw_ped_rows & 0xFF) == 0xFF {
            return;
        }
        let heap_global = MAT_TEX_HEAP_BASE_GLOBAL.load(Ordering::Relaxed);
        if heap_global != 0 {
            let tex_heap_base = *(heap_global as *const usize);
            if tex_heap_base != 0 {
                // Native Views::seen mirrors every title descriptor 1:1 automatically.
            }
        }
        let recs_base = if recs_global != 0 { *(recs_global as *const usize) } else { 0 };
        let rec_addr = hit_rec as usize;
        let route_idx = if recs_base != 0
            && rec_addr >= recs_base
            && (rec_addr - recs_base) < 16384 * 0x74
            && (rec_addr - recs_base).is_multiple_of(0x74)
        {
            (rec_addr - recs_base) / 0x74
        } else if route_global != 0 {
            usize::from(*(route_global as *const u16)) & 0x3FFF
        } else {
            return;
        };
        crate::render::rtxpt_v2::material_sidecar::patch_ped_tint(
            route_idx,
            diffuse_srv,
            tint_srv,
            raw_ped_rows,
        );
    }
}

/// Installs the `0x4EE0570` / `0x006A87C0` material sidecar capture detours whenever RTXPT v2 is armed
/// (including live-suite runs that start in stock and switch to RTXPT v2 mid-session).
fn material_sidecar(base: usize, hooks: &darner_game::hooks::Hooks) {
    if !crate::render::rtxpt_v2::is_armed() {
        return;
    }
    let Some(m) = hooks.material_sidecar else {
        tracing::warn!("hook: none for this build (material_sidecar)");
        return;
    };
    MAT_RESOLVE_TEX_FN.store(base + m.resolve_tex_rva, Ordering::Release);
    MAT_PED_HANDLE_IS_NULL_FN.store(base + m.ped_handle_is_null_rva, Ordering::Release);
    MAT_PED_HANDLE_RESOLVE_FN.store(base + m.ped_handle_resolve_rva, Ordering::Release);
    MAT_SHADER_TABLE_GLOBAL.store(base + m.shader_table_global, Ordering::Release);
    MAT_TEX_HEAP_BASE_GLOBAL.store(base + m.tex_heap_base_global, Ordering::Release);
    MAT_ROUTE_IDX_GLOBAL.store(base + m.route_idx_global, Ordering::Release);
    MAT_HIT_RECORDS_GLOBAL.store(base + m.hit_records_global, Ordering::Release);
    MAT_SHADER_REG_COUNT_GLOBAL.store(base + m.shader_registry_count_global, Ordering::Release);
    MAT_SHADER_REG_SLOTS_GLOBAL.store(base + m.shader_registry_slots_global, Ordering::Release);
    MAT_SHADER_DEF_POOL_GLOBAL.store(base + m.shader_def_pool_base_global, Ordering::Release);
    MAT_GET_VEH_SHADER_FX_FN.store(base + m.get_veh_shader_effect_rva, Ordering::Release);
    MAT_GET_VEH_MOD_BY_CAT_FN.store(base + m.get_veh_mod_by_cat_rva, Ordering::Release);
    MAT_VEH_GET_PAINT_RGB_FN.store(base + m.veh_get_paint_item_rgb_rva, Ordering::Release);

    let hooks = [
        (
            "rt_build_hit_record",
            m.build_hit_record,
            mat_build_hit_record_detour as *const () as usize,
            &MAT_BUILD_HIT_REC_ORIG,
        ),
        (
            "rt_patch_ped_hit_record",
            m.ped_patch_hit_record,
            mat_ped_patch_hit_record_detour as *const () as usize,
            &MAT_PED_PATCH_ORIG,
        ),
    ];
    for (name, f, hook, original) in hooks {
        // SAFETY: verified retail image hash mapped at `base`, before title code starts.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::info!("hook: {name} at title+{:#x} (RTXPT v2 material sidecar)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva),
        }
    }
}

// --- Native GTA VI `SceneBVH` Quality & HD LOD0 Promotion (RTXPT v2) ---

static BVH_BUDGET_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_SCENE_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_ADD_ENTITY_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_COLLECT_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_VEHICLE_COLLECT_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_UNIFIED_MODE: AtomicU32 = AtomicU32::new(0);
static BVH_FORCE_ALWAYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BVH_TARGET_TIER: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_ENTITY_CAP: AtomicU32 = AtomicU32::new(0);
static BVH_STOCK_SOFT_CAP: AtomicU32 = AtomicU32::new(0);
static BVH_APPLIED_PT_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0); // 0=unset, 1=stock, 2=pt
static BVH_CFG_SNAPSHOTS: std::sync::Mutex<Option<([u8; 0x170], [u8; 0x170])>> = std::sync::Mutex::new(None);
static BVH_CODE_PATCHES: std::sync::OnceLock<Vec<(usize, &'static [u8], &'static [u8])>> = std::sync::OnceLock::new();
static BVH_CODE_PATCHES_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline]
fn bvh_tweaks_active() -> bool {
    BVH_UNIFIED_MODE.load(Ordering::Relaxed) != 0
        && (BVH_FORCE_ALWAYS.load(Ordering::Relaxed) || crate::render::rtxpt_v2::is_enabled())
}

fn sync_bvh_code_patches(want_pt: bool) {
    let Some(patches) = BVH_CODE_PATCHES.get() else {
        return;
    };
    let cur = BVH_CODE_PATCHES_ACTIVE.load(Ordering::Acquire);
    if cur == want_pt {
        return;
    }
    let mut all_ok = true;
    for &(addr, old, new) in patches {
        let (from, to) = if want_pt { (old, new) } else { (new, old) };
        // SAFETY: called strictly on the single BVH render thread inside `bvh_scene_collect_detour`
        // before `original(scene)` kicks that frame's collect jobs, on verified retail RVAs.
        if let Err(e) = unsafe { darner_loader::patch(addr, from, to) } {
            tracing::warn!(addr = format_args!("{addr:#x}"), want_pt, error = %e, "hook: live BVH code patch toggle failed");
            all_ok = false;
        }
    }
    if all_ok {
        BVH_CODE_PATCHES_ACTIVE.store(want_pt, Ordering::Release);
    }
}
static BVH_PASS1_GLASS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static BVH_USE_PREBUILT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);
static BVH_GRID_CELL_M_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_PROXY_FLAGS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);
static BVH_IMPOSTOR_CULL_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_DYN_CULL_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_INTERIOR_CULL_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_OUTDOOR_BATCH_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_OUTDOOR_PROP_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_OUTDOOR_OBJECT_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_OUTDOOR_DUMMY_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_GRASS_M_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_GRASS_CULL_DEG_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_WIND_FOLIAGE_M_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_CLOTH_M_BITS: AtomicU32 = AtomicU32::new(u32::MAX);
static BVH_INTERIOR_CULL_FLAG_ADDR: AtomicUsize = AtomicUsize::new(0);
// BUG-46: Exact GTA VI `CPortalTracker` ground-truth camera-in-MLO globals (`0x1404E5AA0` /
// `0x140497024..0x140497053`): `g_camInteriorProxy` (`RVA 0x09F148D8`) + `g_camRoomIdx` (`RVA 0x09E5813C`).
// `room_idx == 0` is MLO limbo / exterior overhang, `1..=30` is a true interior room!
static CAM_INTERIOR_PROXY_ADDR: AtomicUsize = AtomicUsize::new(0);
static CAM_ROOM_IDX_ADDR: AtomicUsize = AtomicUsize::new(0);

/// Returns GTA VI's exact `CPortalTracker` ground truth (`Some(true)` iff the camera is inside a
/// real MLO interior room `roomIdx > 0 && CInteriorProxy->m_pInst != NULL`, `Some(false)` outdoors
/// including under motel overhangs & stilt decks, `None` if hooks are not installed).
pub(crate) fn cam_in_mlo_room() -> Option<bool> {
    let proxy_addr = CAM_INTERIOR_PROXY_ADDR.load(Ordering::Acquire);
    let room_addr = CAM_ROOM_IDX_ADDR.load(Ordering::Acquire);
    if proxy_addr == 0 || room_addr == 0 {
        return None;
    }
    // SAFETY: `proxy_addr` (`base + 0x09F148D8`) and `room_addr` (`base + 0x09E5813C`) are GTA VI's
    // live static globals written once per frame by `0x1404E5AA0` and read by `0x140497024..0x140497053`.
    unsafe {
        let room_idx = *(room_addr as *const i32);
        if room_idx <= 0 {
            return Some(false);
        }
        let proxy = *(proxy_addr as *const *const u8);
        if proxy.is_null() {
            return Some(false);
        }
        let inst = *(proxy.add(0xC8) as *const usize);
        Some(inst != 0)
    }
}
static BVH_MAIN_SCENE_PTR: AtomicUsize = AtomicUsize::new(0);
static BVH_CONFIG_AT: AtomicUsize = AtomicUsize::new(0);
static BVH_PREBUILT_ENABLE: AtomicUsize = AtomicUsize::new(0);
static BVH_ARENA_BYTES_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static BVH_DYN_VB_BYTES_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static BVH_STATIC_SCALE_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static BVH_MAP_LOD_CAP_GLOBAL: AtomicUsize = AtomicUsize::new(0);
static BVH_LOD0_VEHICLE: AtomicU64 = AtomicU64::new(0);
static BVH_LOD0_PED: AtomicU64 = AtomicU64::new(0);
static BVH_LOD0_COMP: AtomicU64 = AtomicU64::new(0);
static BVH_VEH_COLLECT_LOD0: AtomicU64 = AtomicU64::new(0);
static BVH_GRASS_BATCH_ADDED: AtomicU64 = AtomicU64::new(0);
static BVH_ENTITY_BATCH_ADDED: AtomicU64 = AtomicU64::new(0);
static BVH_CLOTH_ADDED: AtomicU64 = AtomicU64::new(0);
static BVH_GRASS_PHASE_VIS_PROMOTED: AtomicU64 = AtomicU64::new(0);
static BVH_TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static BVH_CLUTTER_PROMOTE_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BVH_CLUTTER_INIT_RT_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_CLUTTER_PHASE_VIS_ORIG: AtomicUsize = AtomicUsize::new(0);
static BVH_CLUTTER_GET_DRAWABLE_FN: AtomicUsize = AtomicUsize::new(0);
static BVH_CLUTTER_RT_SHADER_IDX_FN: AtomicUsize = AtomicUsize::new(0);
static BVH_CLUTTER_PROMOTED_MODELS: AtomicU64 = AtomicU64::new(0);
static BVH_CLUTTER_PROMOTED_ENTITIES: AtomicU64 = AtomicU64::new(0);
static BVH_CLUTTER_CALLS: AtomicU64 = AtomicU64::new(0);
static BVH_CLUTTER_RAD_OK: AtomicU64 = AtomicU64::new(0);
static BVH_CLUTTER_MASK_OK: AtomicU64 = AtomicU64::new(0);
/// Live squared-distance threshold (IEEE-754 non-negative `f32` bits) for bypassing `rt_scene_collect`'s
/// `5m x 5m` winner-take-all grid eviction (`0x32635FF`). Updated every frame on the BVH render thread:
/// `0` in vanilla Stock (never bypasses), `15.0^2` outdoors in PT, `1e12` indoors in PT.
static BVH_GRID_BYPASS_DIST_SQ_BITS: AtomicU32 = AtomicU32::new(0);

/// Builds the 35-byte position-independent x86-64 stub for `0x32635FF` (`cmp dword ptr [rsp+0x198], 0`).
/// Sets `ZF = 1` (skipping `5m x 5m` grid eviction) when `distSq < *limit_ptr`; preserves all registers!
fn build_grid_bypass_stub(limit_ptr: usize) -> [u8; 35] {
    let p = (limit_ptr as u64).to_le_bytes();
    [
        0x50, // push rax
        0x48, 0xB8, p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], // movabs rax, limit_ptr
        0x8B, 0x00, // mov eax, dword ptr [rax]
        0x39, 0x84, 0x24, 0x6C, 0x01, 0x00, 0x00, // cmp dword ptr [rsp+0x16C], eax (distSq vs limit)
        0x58, // pop rax (preserves CF)
        0x73, 0x03, // jae .vanilla (+3 -> 0x1A)
        0x39, 0xE4, // cmp esp, esp (ZF = 1 -> bypass grid eviction)
        0xC3, // ret
        // .vanilla (0x1A):
        0x83, 0xBC, 0x24, 0xA0, 0x01, 0x00, 0x00, 0x00, // cmp dword ptr [rsp+0x1A0], 0 (original check)
        0xC3, // ret
    ]
}

/// Promotes small `< 10 cm..3 m` asset-excluded opaque/cutout props (`rt_flags == 0`, e.g. tabletop
/// lighters, mugs, bottles, ashtrays) at model load time before `CBaseModelInfo::InitRaytracingFlags`
/// (`0x52EC7A0`) runs so GTA VI builds real hit records (`0x52ED350`) and on-demand DXR GPU BLASes
/// (`0x291A00`) directly from `grmGeometry` VB/IB.
extern "system" fn clutter_init_rt_flags_detour(model_info: *mut u8) {
    type Orig = extern "system" fn(*mut u8);
    // SAFETY: `BVH_CLUTTER_INIT_RT_ORIG` stores the verified `0x52EC7A0` detour trampoline.
    let original: Orig = unsafe { std::mem::transmute(BVH_CLUTTER_INIT_RT_ORIG.load(Ordering::Acquire)) };
    let mut any_promoted_model = false;
    if BVH_CLUTTER_PROMOTE_ENABLED.load(Ordering::Relaxed) && !model_info.is_null() {
        BVH_CLUTTER_CALLS.fetch_add(1, Ordering::Relaxed);
        let get_drawable_addr = BVH_CLUTTER_GET_DRAWABLE_FN.load(Ordering::Relaxed);
        let rt_shader_idx_addr = BVH_CLUTTER_RT_SHADER_IDX_FN.load(Ordering::Relaxed);
        if get_drawable_addr != 0 && rt_shader_idx_addr != 0 {
            // SAFETY: `model_info` is a live `CBaseModelInfo*` passed to `InitRaytracingFlags`;
            // offsets `+0x2C` (bounding radius), `+0x94` (bucket mask), `+0x99` (type), `+0xBA` (RT bit 7),
            // `rmcDrawable +0x10/+0x50/+0x80`, `grmModel +0x20/+0x34/+0x36`, `grmShader +0x00/+0x3C`,
            // and `grmShaderDef +0xD14` are verified directly from `0x52EC7A0`/`0x52ED040`/`0x52ED350`.
            unsafe {
                let radius = model_info.add(0x2C).cast::<f32>().read();
                let kind_bits = model_info.add(0x99).read() & 7;
                // Gate 3: Widen radius ceiling `3.0 -> 8.0 m` so multi-prop vanity/shelf/counter
                // clutter assemblies whose artists omitted RT flags are also promoted into `SceneBVH`.
                if radius.is_finite() && (0.005..=8.0).contains(&radius) && kind_bits != 4 {
                    BVH_CLUTTER_RAD_OK.fetch_add(1, Ordering::Relaxed);
                    type GetDrawable = extern "system" fn(*mut u8) -> *mut u8;
                    let get_drawable: GetDrawable = std::mem::transmute(get_drawable_addr);
                    let drawable = get_drawable(model_info);
                    if !drawable.is_null() {
                        let lod0_mask = drawable.add(0x80).cast::<u32>().read();
                        let lod1_mask = drawable.add(0x84).cast::<u32>().read();
                        let lod_mask = lod0_mask | lod1_mask;
                        let mi_ba = model_info.add(0xBA).read();
                        // Retail `0x52ED152`/`0x52ED425`: opaque (`0x0001`) or cutout (`0x0008`) on LOD0/LOD1.
                        // Also catch models whose `.ytyp` left `mi+0xBA & 0x80 == 0` even with `0x2000` set.
                        let is_opaque_or_cutout = (lod_mask & 0x0009) != 0;
                        if ((lod_mask & 0x2000) == 0 || (mi_ba & 0x80) == 0) && is_opaque_or_cutout {
                            BVH_CLUTTER_MASK_OK.fetch_add(1, Ordering::Relaxed);
                            let shader_group = drawable.add(0x10).cast::<*const u8>().read();
                            if !shader_group.is_null() {
                                let shaders_arr = shader_group.add(0x10).cast::<*const *mut u8>().read();
                                let shader_count = usize::from(shader_group.add(0x18).cast::<u16>().read());
                                if !shaders_arr.is_null() && shader_count > 0 && shader_count <= 512 {
                                    let mut any_promoted = false;
                                    // Walk LOD0 (+0x50) and LOD1 (+0x58) so small props, potted plants,
                                    // 3D leaf clusters & small `CGrassBatch` models get real hit records!
                                    for lod_idx in 0..2usize {
                                        let lod = drawable.add(0x50 + lod_idx * 8).cast::<*const u8>().read();
                                        if lod.is_null() {
                                            continue;
                                        }
                                        let model_count = usize::from(lod.add(0x08).cast::<u16>().read());
                                        let models_arr = lod.cast::<*const *mut u8>().read();
                                        if models_arr.is_null() || model_count == 0 || model_count > 64 {
                                            continue;
                                        }
                                        let mut lod_promoted = false;
                                        for m in 0..model_count {
                                            let grm_model = *models_arr.add(m);
                                            if grm_model.is_null() {
                                                continue;
                                            }
                                            let m_flags = grm_model.add(0x34).read();
                                            let geom_count = usize::from(grm_model.add(0x36).cast::<u16>().read());
                                            let shader_indices = grm_model.add(0x20).cast::<*const u16>().read();
                                            if shader_indices.is_null() || geom_count == 0 || geom_count > 64 {
                                                continue;
                                            }
                                            let mut model_promoted = false;
                                            for g in 0..geom_count {
                                                let si = usize::from(*shader_indices.add(g));
                                                if si >= shader_count {
                                                    continue;
                                                }
                                                let grm_shader = *shaders_arr.add(si);
                                                if grm_shader.is_null() {
                                                    continue;
                                                }
                                                let sh_mask = grm_shader.add(0x3C).cast::<u32>().read();
                                                // Retail `0x52ED152`/`0x52ED425`: opaque (`0x0001`) or cutout (`0x0008`).
                                                // CRITICAL (`grmModel::ComputeBucketMask` `0x144FF0810`): retail shaders
                                                // ALREADY have `sh_mask & 0x2000` set (`0x7F01`/`0x7F08`) while artists
                                                // exclude clutter by clearing `grmModel+0x34 & 0x20`! Never skip just
                                                // because `(sh_mask & 0x2000) != 0`!
                                                if (sh_mask & 0x0009) == 0 {
                                                    continue;
                                                }
                                                if (m_flags & 0x20) != 0 && (sh_mask & 0x2000) != 0 && (mi_ba & 0x80) != 0 {
                                                    continue;
                                                }
                                                // Gate 3 (`0x1452ED1A1` / `0x1452ED41F` verified disassembly):
                                                // `CountRtHitRecords` & `BuildCachedHitRecords` ALWAYS build hit
                                                // records for any opaque/cutout shader (`sh_mask & 0x0009 != 0`)
                                                // even when `get_rt_shader_idx == 0x3FF` (fallback bin). Previously
                                                // rejecting `0x3FF` dropped 132/326 (40%!) of small clutter models
                                                // and caused `0x144F40295` to strip their `VIS_PHASE_MASK_RT` bit!
                                                let _ = rt_shader_idx_addr;
                                                if (sh_mask & 0x2000) == 0 {
                                                    grm_shader.add(0x3C).cast::<u32>().write(sh_mask | 0x2000);
                                                }
                                                model_promoted = true;
                                            }
                                            if model_promoted {
                                                grm_model.add(0x34).write(m_flags | 0x20);
                                                lod_promoted = true;
                                                any_promoted = true;
                                            }
                                        }
                                        if lod_promoted {
                                            let lm_ptr = drawable.add(0x80 + lod_idx * 4).cast::<u32>();
                                            lm_ptr.write(lm_ptr.read() | 0x2000);
                                        }
                                    }
                                    if any_promoted {
                                        any_promoted_model = true;
                                        let mi_mask = model_info.add(0x94).cast::<u32>().read();
                                        model_info.add(0x94).cast::<u32>().write(mi_mask | 0x2000);
                                        model_info.add(0xBA).write(mi_ba | 0x80);
                                        let n = BVH_CLUTTER_PROMOTED_MODELS.fetch_add(1, Ordering::Relaxed) + 1;
                                        if n == 1 || n == 32 || n.is_multiple_of(512) {
                                            tracing::info!(
                                                promoted_models = n,
                                                radius,
                                                "hook: promoted small clutter drawable into SceneBVH (0x52EC7A0)"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    original(model_info);
    // BUG-26: Re-assert `mi+0xBA` bit 7 & `mi+0x94` bit 0x2000 AFTER `original(model_info)` in case
    // `0x52EC854` cleared RT flags based on asset metadata flags.
    if any_promoted_model && !model_info.is_null() {
        // SAFETY: `model_info` was just validated non-null and initialized by `original(model_info)`.
        unsafe {
            let mi_mask = model_info.add(0x94).cast::<u32>().read();
            model_info.add(0x94).cast::<u32>().write(mi_mask | 0x2000);
            let mi_ba = model_info.add(0xBA).read();
            model_info.add(0xBA).write(mi_ba | 0x80);
        }
    }
}

/// Preserves `CEntity+0x98` bit 7 (`0x0080` = `VIS_PHASE_MASK_RAYTRACING`) for small RT-capable props
/// whose `.ymap` placement omitted `renderFlags & 2` (`0x5291538`).
extern "system" fn clutter_init_phase_vis_detour(entity: *mut u8, a2: u32, a3: u32, a4: u32) {
    type Orig = extern "system" fn(*mut u8, u32, u32, u32);
    // SAFETY: `BVH_CLUTTER_PHASE_VIS_ORIG` holds the verified `0x5291290` detour trampoline.
    let original: Orig = unsafe { std::mem::transmute(BVH_CLUTTER_PHASE_VIS_ORIG.load(Ordering::Acquire)) };
    original(entity, a2, a3, a4);
    if BVH_CLUTTER_PROMOTE_ENABLED.load(Ordering::Relaxed) && !entity.is_null() {
        // SAFETY: `entity` is a live `CEntity*`; `+0x20` is `CBaseModelInfo*` (`0x52912A0`),
        // `+0x30` is `eEntityType` (`13 = CGrassBatch`), and `+0x98` is `u16 m_phaseVisFlags` (`0x529153E`).
        unsafe {
            let vis = entity.add(0x98).cast::<u16>().read();
            let ent_type = entity.add(0x30).read();
            if ent_type == 13 && vis != 0 && (vis & 0x0080) == 0 {
                entity.add(0x98).cast::<u16>().write(vis | 0x0080);
                let n = BVH_GRASS_PHASE_VIS_PROMOTED.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n == 32 || n.is_multiple_of(512) {
                    let mi = entity.add(0x20).cast::<*const u8>().read();
                    let mi_ba = if !mi.is_null() { mi.add(0xBA).read() } else { 0 };
                    tracing::info!(
                        promoted_grass = n,
                        old_vis = format_args!("{vis:#06x}"),
                        mi_ba = format_args!("{mi_ba:#04x}"),
                        "hook: preserved VIS_PHASE_MASK_RAYTRACING on CGrassBatch entity (0x5291290)"
                    );
                }
            } else if vis != 0 && (vis & 0x0080) == 0 {
                // P1 (0x145291290): `.ymap` entities often spawn BEFORE their drawable streams in and
                // runs `0x1452EC7A0`; preserve `entity+0x98 |= 0x0080` and `entity+0x32 |= 0x1000`
                // (`0x14529146C`) without requiring `mi+0xBA & 0x80` yet (`0x144F3FE75` safely strips
                // `0x0080` on stream-in for any model that still lacks RT support).
                let model_info = entity.add(0x20).cast::<*const u8>().read();
                if !model_info.is_null() {
                    let kind_bits = model_info.add(0x99).read() & 7;
                    let radius = model_info.add(0x2C).cast::<f32>().read();
                    if kind_bits != 4 && radius.is_finite() && (0.005..=8.0).contains(&radius) {
                        entity.add(0x98).cast::<u16>().write(vis | 0x0080);
                        let f32_ptr = entity.add(0x32).cast::<u16>();
                        f32_ptr.write(f32_ptr.read() | 0x1000);
                        let n = BVH_CLUTTER_PROMOTED_ENTITIES.fetch_add(1, Ordering::Relaxed) + 1;
                        if n == 1 || n == 64 || n.is_multiple_of(2048) {
                            tracing::info!(
                                promoted_entities = n,
                                radius,
                                "hook: preserved RT phase vis bit on small clutter entity (0x5291290)"
                            );
                        }
                    }
                }
            }
        }
    }
}

fn parse_bvh_tier(raw: &str) -> Option<u32> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "low" => Some(0),
        "1" | "med" | "medium" => Some(1),
        "2" | "high" => Some(2),
        "3" | "ultra" => Some(3),
        "4" | "custom" | "max" | "pt" => Some(4),
        _ => None,
    }
}

fn parse_bvh_bool_env(name: &str) -> Option<bool> {
    match std::env::var(name).ok()?.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" => Some(false),
        "1" | "true" | "on" => Some(true),
        _ => None,
    }
}

fn parse_bvh_f32_env(name: &str, min: f32, max: f32) -> Option<f32> {
    let v: f32 = std::env::var(name).ok()?.trim().parse().ok()?;
    v.is_finite().then(|| v.clamp(min, max))
}

fn parse_bvh_u32_env(name: &str, min: u32, max: u32) -> Option<u32> {
    let v: u32 = std::env::var(name).ok()?.trim().parse().ok()?;
    Some(v.clamp(min, max))
}

extern "system" fn bvh_budget_init_detour(quality: u32) {
    let unified = BVH_UNIFIED_MODE.load(Ordering::Acquire) != 0;
    let target = BVH_TARGET_TIER.load(Ordering::Acquire);
    let effective = if unified {
        3
    } else if target <= 4 {
        if target >= 3 { 3 } else { target }
    } else {
        quality
    };
    type Original = extern "system" fn(u32);
    // SAFETY: `BVH_BUDGET_ORIG` holds the original `budget_init` trampoline with this ABI.
    let original: Original = unsafe { std::mem::transmute(BVH_BUDGET_ORIG.load(Ordering::Acquire)) };
    original(effective);

    let mut arena_mib = if effective == 3 { 700u64 } else if effective == 0 { 250 } else { 500 };
    if unified {
        let desired_mib = u64::from(parse_bvh_u32_env("DARNER_BVH_ARENA_MIB", 700, 2048).unwrap_or(1536));
        let arena_addr = BVH_ARENA_BYTES_GLOBAL.load(Ordering::Acquire);
        if arena_addr != 0 {
            // SAFETY: `arena_addr` is the title's live `u64` BVH arena byte-size global written by `budget_init`.
            unsafe { (arena_addr as *mut u64).write(desired_mib * 1024 * 1024) };
            arena_mib = desired_mib;
        }
        let dyn_vb_addr = BVH_DYN_VB_BYTES_GLOBAL.load(Ordering::Acquire);
        if dyn_vb_addr != 0 {
            // SAFETY: `dyn_vb_addr` is the title's live `u32` dynamic BLAS VB budget (24 MiB prevents OMM BLAS thrash).
            unsafe { (dyn_vb_addr as *mut u32).write(0x180_0000) };
        }
        let map_lod_addr = BVH_MAP_LOD_CAP_GLOBAL.load(Ordering::Acquire);
        if map_lod_addr != 0
            && let Some(cap) = parse_bvh_u32_env("DARNER_BVH_MAP_LOD_CAP", 1, 5)
        {
            // SAFETY: `map_lod_addr` is the title's live `u32` map-LOD tier cap; keep default 1 unless overridden.
            unsafe { (map_lod_addr as *mut u32).write(cap) };
        }
        let scale_addr = BVH_STATIC_SCALE_GLOBAL.load(Ordering::Acquire);
        if scale_addr != 0
            && let Some(scale) = parse_bvh_u32_env("DARNER_BVH_STATIC_SCALE", 0, 8)
        {
            // SAFETY: `scale_addr` is the title's `u8` new-static-BLAS-per-frame multiplier (`0x100 + (v << 8)`).
            unsafe { (scale_addr as *mut u8).write(scale as u8) };
        }
    }
    // NOTE: `BVH_PREBUILT_ENABLE` (`0x840D8E1`) is actually GTA VI's retail GPU skinning shader-table
    // & dynamic-VB hit-record pipeline flag (`0x325E81D`, `0x32612B2`, `0x4EE034D`), set to `1` on
    // ALL retail quality tiers! NEVER clear it to `0` (clearing it dispatches wrong skinning shaders
    // and leaves animated/cloth BLAS hit records pointing at unskinned static VBs).
    let prebuilt = u8::from(parse_bvh_bool_env("DARNER_BVH_PREBUILT").unwrap_or(true));
    BVH_USE_PREBUILT.store(prebuilt, Ordering::Release);
    tracing::info!(
        title_quality = quality,
        effective_budget_tier = effective,
        unified,
        arena_mib,
        use_prebuilt_bvh4 = prebuilt,
        "hook: BVH memory budget initialized"
    );
}

extern "system" fn bvh_scene_apply_detour(quality: u32) {
    let unified = BVH_UNIFIED_MODE.load(Ordering::Acquire) != 0;
    let target = BVH_TARGET_TIER.load(Ordering::Acquire);
    // Stay on Stock's native tier (`quality`) unless explicitly overridden via `DARNER_BVH_TIER`:
    // forcing Tier 4 + `grid_cell_m = 0.0` + `cull_deg = 0.65` + far 3D trees added a +4.5 ms CPU
    // wall on the title's BVH scene-collect thread while Stock Tier 2 + surgical Ped/MLO/Vehicle
    // LOD0 promotion delivers identical visuals and matches Stock's CPU frame time.
    let effective = if target <= 4 { target } else { quality };
    type Original = extern "system" fn(u32);
    // SAFETY: `BVH_SCENE_ORIG` holds the original `scene_apply` trampoline with this ABI.
    let original: Original = unsafe { std::mem::transmute(BVH_SCENE_ORIG.load(Ordering::Acquire)) };

    let ptr_addr = BVH_MAIN_SCENE_PTR.load(Ordering::Acquire);
    let cfg_off = BVH_CONFIG_AT.load(Ordering::Acquire);

    // 1. Run GTA VI's native Stock `scene_apply(quality)` first so we capture the exact vanilla
    //    `0x170`-byte BVH config and `soft_cap` to restore whenever switching back to Stock (`Mode::Off`).
    original(quality);
    let mut stock_cfg = [0u8; 0x170];
    let mut have_stock_cfg = false;
    if ptr_addr != 0 {
        // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global; `original(quality)` just populated it.
        let scene = unsafe { *(ptr_addr as *const *mut u8) };
        if !scene.is_null() {
            // SAFETY: `scene + cfg_off` is the live `0x170`-byte config struct; `+0x104` is Stock's `soft_cap`.
            unsafe {
                std::ptr::copy_nonoverlapping(scene.add(cfg_off), stock_cfg.as_mut_ptr(), 0x170);
                let sc = scene.add(0x104).cast::<u32>().read();
                if sc > 0 {
                    BVH_STOCK_SOFT_CAP.store(sc, Ordering::Release);
                }
            }
            have_stock_cfg = true;
        }
    }

    // 2. Apply explicit target tier (`DARNER_BVH_TIER`) if requested, then apply surgical PT config.
    if effective != quality {
        original(effective);
    }

    if ptr_addr == 0 {
        return;
    }
    // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global; original just ran on it.
    let scene = unsafe { *(ptr_addr as *const *mut u8) };
    if scene.is_null() {
        return;
    }
    // SAFETY: `scene + cfg_off` points to the live `0x170`-byte update-thread config struct.
    let cfg = unsafe { scene.add(cfg_off) };
    let prebuilt = u8::from(parse_bvh_bool_env("DARNER_BVH_PREBUILT").unwrap_or(true));
    BVH_USE_PREBUILT.store(prebuilt, Ordering::Release);
    // SAFETY: offset +0x63 is the `use_prebuilt_bvh4` boolean byte in the config struct.
    unsafe { cfg.add(0x63).write(prebuilt) };
    let pass1_glass = BVH_PASS1_GLASS.load(Ordering::Acquire);
    if unified {
        // SAFETY: verified live config offsets copied to `scene+0x2B0..0x420` on the render thread.
        unsafe {
            cfg.add(0x60).write(pass1_glass); // keep Pass 1 BVH glass off by default (native `t_RageGlassLayer` handles glass)
            cfg.add(0xD0).cast::<u32>().write(0); // clear ped LOD bias (0 CPU cost, crisp HD ped shadows)
        }
    }
    if let Some(grid_cell_m) = parse_bvh_f32_env("DARNER_BVH_GRID_CELL_M", 0.0, 20.0) {
        BVH_GRID_CELL_M_BITS.store(grid_cell_m.to_bits(), Ordering::Release);
        // SAFETY: offset +0x4C holds spatial grid cell size in metres.
        unsafe { cfg.add(0x4C).cast::<f32>().write(grid_cell_m) };
    }
    if let Some(proxy_flags) = std::env::var("DARNER_BVH_PROXY_FLAGS")
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .or_else(|| unified.then_some(0))
    {
        BVH_PROXY_FLAGS.store(proxy_flags, Ordering::Release);
        // SAFETY: offset +0x15A holds tree proxy flags (0 = real HD 3D tree meshes instead of low-res
        // cross-card / 3D canopy impostor blobs). Auto-reverts to Stock Tier-2 snapshot on Stock switch.
        unsafe { cfg.add(0x15A).write(proxy_flags) };
    }
    if let Some(impostor_cull_deg) = parse_bvh_f32_env("DARNER_BVH_IMPOSTOR_DEG", 0.1, 30.0)
        .or_else(|| unified.then_some(2.5))
    {
        BVH_IMPOSTOR_CULL_DEG_BITS.store(impostor_cull_deg.to_bits(), Ordering::Release);
        // SAFETY: offset +0x150 holds tree impostor angular cull threshold (2.5 deg keeps real 3D trees in shadows/reflections).
        unsafe { cfg.add(0x150).cast::<f32>().write(impostor_cull_deg) };
    }
    if let Some(cull_deg) = parse_bvh_f32_env("DARNER_BVH_CULL_DEG", 0.01, 5.0) {
        let count = if unified { 16usize } else { 15usize };
        // SAFETY: offsets +0x00..+0x40 hold the 16 angular cull threshold floats.
        for i in 0..count {
            unsafe { cfg.add(i * 4).cast::<f32>().write(cull_deg) };
        }
        BVH_DYN_CULL_DEG_BITS.store(cull_deg.to_bits(), Ordering::Release);
        if unified {
            BVH_INTERIOR_CULL_DEG_BITS.store(cull_deg.to_bits(), Ordering::Release);
        }
    } else if unified {
        // Surgical interior-only small-prop BVH retention (`0x000A8B99` / `0x055AB63E` exact disassembly):
        // `cfg + 0x00..0x3C` is a 16-entry `f32[16]` per-`VIS_ENTITY_TYPE` angular-cull table.
        // Slot 10 (`cfg + 0x28`) and slot 12 (`cfg + 0x30`) are ALSO indexed outdoors (`0x1455AB73B`),
        // so lowering them unconditionally outdoors explodes `entity_count` (`2000 -> 7058`) and
        // `tlas_instances` (`4000 -> 11008`, overflowing 8192 `t_RageAttributes`!).
        // Instead, `bvh_scene_collect_detour` applies tight interior thresholds (`0x28 = 0.35 deg`,
        // `0x30 = 0.20 deg`, `0x3C = 0.15 deg`) ONLY when live `*(u8*)0x148527E00 != 0` (camera
        // inside an interior), while keeping `0x28`/`0x30` at vanilla Stock (`1.50 deg`) outdoors
        // and lowering only strictly interior-only slot 15 (`0x3C = 0.15 deg`) globally!
        let dyn_cull = parse_bvh_f32_env("DARNER_BVH_DYN_CULL_DEG", 0.01, 5.0).unwrap_or(0.35);
        let int_cull = parse_bvh_f32_env("DARNER_BVH_INTERIOR_CULL_DEG", 0.01, 5.0).unwrap_or(0.20);
        BVH_DYN_CULL_DEG_BITS.store(dyn_cull.to_bits(), Ordering::Release);
        BVH_INTERIOR_CULL_DEG_BITS.store(int_cull.to_bits(), Ordering::Release);
        // SAFETY: `cfg + 0x3C` (slot 15, strictly interior-only override) is a live `f32` in the config.
        unsafe {
            cfg.add(0x3C).cast::<f32>().write(int_cull.min(0.15));
        }
    }
    // Match balanced HD static prop LOD distances (`1.8x` * `[4,8,12,16]` = `[7.2,14.4,21.6,28.8]`)
    // and `high_lod_cap = 128` so foreground slatted chairs & deck props stay LOD0 without
    // inflating distant city BLAS triangle counts.
    if let Some(lod_scale) = parse_bvh_f32_env("DARNER_BVH_LOD_SCALE", 0.25, 8.0)
        .or_else(|| unified.then_some(1.8))
    {
        // SAFETY: offsets +0x90, +0xB0, +0xC0 hold three 4-float LOD distance tables.
        for base_off in [0x90usize, 0xB0, 0xC0] {
            for i in 0..4usize {
                let p = unsafe { cfg.add(base_off + i * 4).cast::<f32>() };
                let v = unsafe { p.read() };
                unsafe { p.write((v * lod_scale).min(1024.0)) };
            }
        }
    }
    if let Some(cap) = parse_bvh_u32_env("DARNER_BVH_HIGH_LOD_CAP", 1, 4096)
        .or_else(|| unified.then_some(128))
    {
        // SAFETY: offsets +0x70 and +0x80 hold the per-scene high-LOD entity caps (Stock Tier 2 is only 8).
        unsafe {
            cfg.add(0x70).cast::<u32>().write(cap);
            cfg.add(0x80).cast::<u32>().write(cap);
        }
    }
    if let Some(range_m) = parse_bvh_f32_env("DARNER_BVH_RANGE_M", 64.0, 1024.0)
        .or_else(|| unified.then_some(180.0))
    {
        // SAFETY: offset +0x74 holds the primary BVH range in metres (`FarSceneBVH` covers 100..10000 m).
        unsafe { cfg.add(0x74).cast::<f32>().write(range_m) };
    }
    // BUG-23: Enable retail Tier-4 native GPU wind-animated foliage RT BLASes (`cfg+0x44=1`,
    // `cfg+0x48=8m`, `ALLOW_UPDATE` + `g_dynSkinQueue`, `InstanceMask=0x60`) at 8 m outdoors
    // so near foreground trees/bushes sway live with wind while keeping Hardware OMM on 8-180 m trees!
    if let Some(wind_m) = parse_bvh_f32_env("DARNER_BVH_WIND_FOLIAGE_M", 0.0, 256.0)
        .or_else(|| parse_bvh_f32_env("DARNER_BVH_DYN_BLAS_M", 0.0, 512.0))
        .or_else(|| unified.then_some(8.0))
    {
        BVH_WIND_FOLIAGE_M_BITS.store(wind_m.to_bits(), Ordering::Release);
        // SAFETY: Retail Tier 4 PC-Max (`0x145C137B0` / `0x143269CD0`): `+0x44` enables wind-animated
        // foliage BLASes (`InstanceMask=0x60`) and `+0x48` sets max radius in metres (Tier 4 = 48m).
        unsafe {
            cfg.add(0x44).write(u8::from(wind_m > 0.0));
            cfg.add(0x48).cast::<f32>().write(wind_m);
        }
    }
    // `CGrassBatch` (`eEntityType 13`) triggers per-frame dynamic BLAS updates costing +9..+19 ms
    // across all modes while retail BentCones (`20b29129`) already provides +0.06 luma lawn parity;
    // keep default `0.0` (override via `DARNER_BVH_GRASS_M` for opt-in grass-clump BVH).
    if let Some(grass_m) = parse_bvh_f32_env("DARNER_BVH_GRASS_M", 0.0, 128.0)
        .or_else(|| parse_bvh_f32_env("DARNER_BVH_DETAIL_M", 0.0, 256.0))
        .or_else(|| unified.then_some(0.0))
    {
        BVH_GRASS_M_BITS.store(grass_m.to_bits(), Ordering::Release);
        // SAFETY: Retail Tier 4 PC-Max (`0x140A1EDD1` `scanDesc+0x790` & `0x143268480` `rt_grass_batch_collect`):
        // `+0x54` sets the native `CGrassBatch` BVH radius in metres (`0.0` disables dynamic grass BLASes).
        unsafe { cfg.add(0x54).cast::<f32>().write(grass_m) };
    }
    if let Some(grass_deg) = parse_bvh_f32_env("DARNER_BVH_GRASS_CULL_DEG", 0.0, 5.0)
        .or_else(|| unified.then_some(0.0))
    {
        BVH_GRASS_CULL_DEG_BITS.store(grass_deg.to_bits(), Ordering::Release);
        // SAFETY: `cfg + 0x2C` (slot 11 = `CGrassBatch`): `0.0` bypasses timecycle-inflated angular cull (`tcMult * 0 == 0`).
        unsafe { cfg.add(0x2C).cast::<f32>().write(grass_deg) };
    }
    if let Some(cloth_m) = parse_bvh_f32_env("DARNER_BVH_CLOTH_M", 0.0, 256.0)
        .or_else(|| parse_bvh_f32_env("DARNER_BVH_NEAR_M", 0.0, 256.0))
        .or_else(|| unified.then_some(24.0))
    {
        BVH_CLOTH_M_BITS.store(cloth_m.to_bits(), Ordering::Release);
        // SAFETY: Retail Tier 4 PC-Max (`0x143268D30` / `0x1432694E0`): `+0x58` enables dynamic cloth /
        // flags / Verlet soft-body BLASes (`InstanceMask=0x04`) and `+0x5C` sets radius.
        unsafe {
            cfg.add(0x58).write(u8::from(cloth_m > 0.0));
            cfg.add(0x5C).cast::<f32>().write(cloth_m);
        }
    }
    if unified {
        // Gate 2 (`0x140A1EEBC..0x140A1F07E` + `0x14326208E..0x143265C85` exact disassembly):
        // Tighter outdoor angular half-angle cull than Stock (`1.50 deg`) across CObject/CDummyObject
        // (`0.75 deg`) and CBuilding/MLO/CEntityBatch (`1.35 deg`), while keeping `tlas_instances`
        // lean (~6k-9k vs 18k-21k) and avoiding unnecessary BLAS updates. Auto-reverts on Stock!
        let out_batch_deg = parse_bvh_f32_env("DARNER_BVH_OUTDOOR_BATCH_DEG", 0.0, 5.0).unwrap_or(1.35);
        let out_prop_deg = parse_bvh_f32_env("DARNER_BVH_OUTDOOR_PROP_DEG", 0.0, 5.0).unwrap_or(1.35);
        let out_obj_deg = parse_bvh_f32_env("DARNER_BVH_OUTDOOR_OBJECT_DEG", 0.0, 5.0).unwrap_or(0.75);
        let out_dummy_deg = parse_bvh_f32_env("DARNER_BVH_OUTDOOR_DUMMY_DEG", 0.0, 5.0).unwrap_or(0.75);
        BVH_OUTDOOR_BATCH_DEG_BITS.store(out_batch_deg.to_bits(), Ordering::Release);
        BVH_OUTDOOR_PROP_DEG_BITS.store(out_prop_deg.to_bits(), Ordering::Release);
        BVH_OUTDOOR_OBJECT_DEG_BITS.store(out_obj_deg.to_bits(), Ordering::Release);
        BVH_OUTDOOR_DUMMY_DEG_BITS.store(out_dummy_deg.to_bits(), Ordering::Release);
        // SAFETY: `cfg + 0x00..0x3C` holds the 16 `f32` per-`VIS_ENTITY_TYPE` angular-cull thresholds.
        unsafe {
            cfg.add(0x00).cast::<f32>().write(out_prop_deg);
            cfg.add(0x08).cast::<f32>().write(out_obj_deg);
            cfg.add(0x0C).cast::<f32>().write(out_dummy_deg);
            cfg.add(0x14).cast::<f32>().write(out_prop_deg);
            cfg.add(0x1C).cast::<f32>().write(out_prop_deg);
            cfg.add(0x20).cast::<f32>().write(out_prop_deg);
            cfg.add(0x24).cast::<f32>().write(out_prop_deg);
            cfg.add(0x28).cast::<f32>().write(out_batch_deg);
            cfg.add(0x30).cast::<f32>().write(out_prop_deg);
        }
    }
    if let Some(fol_m) = parse_bvh_f32_env("DARNER_BVH_FOLIAGE_M", 16.0, 512.0) {
        // SAFETY: offset +0x164 holds the instanced foliage near-detail threshold in metres.
        unsafe { cfg.add(0x164).cast::<f32>().write(fol_m) };
    }
    // Snapshot both Stock & PT `0x170`-byte configs so live `Stock <-> PT` switching restores vanilla
    // GTA VI BVH quality/culling/LOD tables with zero leftover PT tweaks.
    if have_stock_cfg {
        let mut pt_cfg = [0u8; 0x170];
        // SAFETY: `cfg` points to the live `0x170`-byte config struct we just populated.
        unsafe { std::ptr::copy_nonoverlapping(cfg, pt_cfg.as_mut_ptr(), 0x170) };
        *BVH_CFG_SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner()) = Some((stock_cfg, pt_cfg));
        if !bvh_tweaks_active() {
            // SAFETY: restoring Stock's exact `0x170`-byte config when starting in Stock mode.
            unsafe { std::ptr::copy_nonoverlapping(stock_cfg.as_ptr(), cfg, 0x170) };
            BVH_APPLIED_PT_STATE.store(1, Ordering::Release);
        } else {
            BVH_APPLIED_PT_STATE.store(2, Ordering::Release);
        }
    }
    // SAFETY: read back applied config fields for diagnostic logging.
    let (cull_deg, grid_cur, range_m, high_lod_cap, bucket4, prebuilt_cur, imp_cur, proxy_cur) = unsafe {
        (
            cfg.cast::<f32>().read(),
            cfg.add(0x4C).cast::<f32>().read(),
            cfg.add(0x74).cast::<f32>().read(),
            cfg.add(0x80).cast::<u32>().read(),
            cfg.add(0x60).read(),
            cfg.add(0x63).read(),
            cfg.add(0x150).cast::<f32>().read(),
            cfg.add(0x15A).read(),
        )
    };
    let (stock_cull_deg, stock_range_m, stock_imp_deg, stock_proxy_flags) = if have_stock_cfg {
        (
            f32::from_le_bytes([stock_cfg[0], stock_cfg[1], stock_cfg[2], stock_cfg[3]]),
            f32::from_le_bytes([stock_cfg[0x74], stock_cfg[0x75], stock_cfg[0x76], stock_cfg[0x77]]),
            f32::from_le_bytes([stock_cfg[0x150], stock_cfg[0x151], stock_cfg[0x152], stock_cfg[0x153]]),
            stock_cfg[0x15A],
        )
    } else {
        (0.0, 0.0, 0.0, 0)
    };
    tracing::info!(
        title_quality = quality,
        applied_tier = effective,
        unified,
        cull_deg,
        grid_cell_m = grid_cur,
        range_m,
        high_lod_cap,
        wind_m = f32::from_bits(BVH_WIND_FOLIAGE_M_BITS.load(Ordering::Relaxed)),
        pass1_glass = bucket4,
        prebuilt = prebuilt_cur,
        impostor_cull_deg = imp_cur,
        proxy_flags = proxy_cur,
        stock_cull_deg,
        stock_range_m,
        stock_imp_deg,
        stock_proxy_flags,
        stock_soft_cap = BVH_STOCK_SOFT_CAP.load(Ordering::Relaxed),
        "hook: main RT scene BVH config applied"
    );
}

extern "system" fn bvh_scene_add_entity_detour(
    scene: *mut u8,
    entity: *const u8,
    vis_flags: u64,
    lod_mask_ptr: *const u16,
    a5: usize,
    a6: usize,
    a7: usize,
    a8: usize,
) {
    type Original = extern "system" fn(*mut u8, *const u8, u64, *const u16, usize, usize, usize, usize);
    // SAFETY: `BVH_ADD_ENTITY_ORIG` holds the original `0x22C3E0` trampoline with this 8-arg ABI.
    let original: Original = unsafe { std::mem::transmute(BVH_ADD_ENTITY_ORIG.load(Ordering::Acquire)) };
    if BVH_UNIFIED_MODE.load(Ordering::Relaxed) == 0 || scene.is_null() || entity.is_null() {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    // SAFETY: `0x22C405` dereferences `[entity+0x28]` (`CDrawableEntity*`) and `+0x138` (`u8` entity type).
    let cd = unsafe { entity.add(0x28).cast::<*const u8>().read() };
    if cd.is_null() {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    // SAFETY: `cd` is a valid non-null `CDrawableEntity*`; `+0x138` is its `u8` entity type.
    let etype = unsafe { cd.add(0x138).read() };
    match etype {
        0x08 => { BVH_GRASS_BATCH_ADDED.fetch_add(1, Ordering::Relaxed); }
        0x06 => { BVH_ENTITY_BATCH_ADDED.fetch_add(1, Ordering::Relaxed); }
        0x02 | 0x17 => { BVH_CLOTH_ADDED.fetch_add(1, Ordering::Relaxed); }
        _ => {}
    }
    // Fast-path: 95%+ of `0x22C3E0` calls are static world props (`etype` not ped/vehicle/MLO-comp).
    // Tail-call immediately without touching `main_scene`, `soft_cap`, or atomic counters.
    if !matches!(etype, 0 | 1 | 0x15 | 0x19) {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    if !bvh_tweaks_active() {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    if etype == 1 {
        cache_vehicle_paint_if_needed(cd, entity);
    }
    let ptr_addr = BVH_MAIN_SCENE_PTR.load(Ordering::Relaxed);
    // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global.
    let main_scene = if ptr_addr != 0 { unsafe { *(ptr_addr as *const *mut u8) } } else { std::ptr::null_mut() };
    if scene != main_scene {
        original(scene, entity, vis_flags, lod_mask_ptr, a5, a6, a7, a8);
        return;
    }
    let desired_cap = BVH_ENTITY_CAP.load(Ordering::Relaxed);
    if desired_cap > 0 {
        // SAFETY: `scene` is the live `SceneBVH`; `+0x98` is capacity and `+0x104` is soft cap.
        unsafe {
            let cap = scene.add(0x98).cast::<u32>().read();
            let desired = desired_cap.min(cap.max(8192));
            let soft = scene.add(0x104).cast::<u32>();
            let cur_soft = soft.read();
            if BVH_STOCK_SOFT_CAP.load(Ordering::Relaxed) == 0 && cur_soft > 0 && cur_soft < desired {
                BVH_STOCK_SOFT_CAP.store(cur_soft, Ordering::Release);
            }
            if cur_soft < desired {
                soft.write(desired);
            }
        }
    }
    // CRITICAL (`0x22C5A9..0x22C5D6`): NEVER replace a non-null `lod_mask_ptr` with `NULL`!
    // Bits `[12:5]` of `*lod_mask_ptr` carry the entity's live sub-mesh/part visibility bitmask
    // (e.g. active cutscene/prop bed state vs hidden alternate variations), and `NULL` defaults
    // `ebp = 0xFF000000`, spawning ALL 8 hidden variations simultaneously on top of the real mesh!
    // Preserve upper bits `[15:5]` bit-for-bit while promoting bits `[4:0]` (`forced_lod = 0`).
    let forced_lod0: u16 = if lod_mask_ptr.is_null() {
        0x1FE1 // bits [12:5] = 0xFF (matches NULL `ebp = 0xFF000000`), bits [4:0] = 1 (`entry_lod = 0`)
    } else {
        // SAFETY: caller passed a live `*const u16` LOD+flags mask to `0x22C3E0`.
        (unsafe { *lod_mask_ptr } & !0x001F) | 1
    };
    let effective_mask = match etype {
        0x19 => {
            // Composite / MLO interior prop groups (`0x515F6E0`): `forced_lod = 0` selects HD child
            // drawables (`0x5160CB0`) while preserving upper visibility bits `[15:5]`.
            BVH_LOD0_COMP.fetch_add(1, Ordering::Relaxed);
            if lod_mask_ptr.is_null() { lod_mask_ptr } else { &forced_lod0 as *const u16 }
        }
        0 | 0x15 => {
            BVH_LOD0_PED.fetch_add(1, Ordering::Relaxed);
            &forced_lod0 as *const u16
        }
        1 => {
            // Only promote nearby LOD0/LOD1 vehicles (matching `bvh_vehicle_collect_detour`'s `lod == 1`
            // filter) instead of forcing distant 100-180 m traffic cars to 80K-tri dynamic LOD0 BLASes!
            // SAFETY: checked `!lod_mask_ptr.is_null()` before dereferencing the live caller LOD mask.
            let is_nearby = !lod_mask_ptr.is_null() && (unsafe { *lod_mask_ptr } & 0x001F) <= 2;
            if is_nearby {
                BVH_LOD0_VEHICLE.fetch_add(1, Ordering::Relaxed);
                &forced_lod0 as *const u16
            } else {
                lod_mask_ptr
            }
        }
        _ => lod_mask_ptr,
    };
    original(scene, entity, vis_flags, effective_mask, a5, a6, a7, a8);
}

extern "system" fn bvh_scene_collect_detour(scene: *mut u8) {
    type Original = extern "system" fn(*mut u8);
    // SAFETY: `BVH_COLLECT_ORIG` holds the original `0x3261FD0` trampoline (`fn(*mut u8)`).
    let original: Original = unsafe { std::mem::transmute(BVH_COLLECT_ORIG.load(Ordering::Acquire)) };
    if BVH_UNIFIED_MODE.load(Ordering::Relaxed) != 0 && !scene.is_null() {
        let ptr_addr = BVH_MAIN_SCENE_PTR.load(Ordering::Relaxed);
        // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global.
        let main_scene = if ptr_addr != 0 { unsafe { *(ptr_addr as *const *mut u8) } } else { std::ptr::null_mut() };
        if scene == main_scene {
            let want_pt = bvh_tweaks_active();
            let target_state = if want_pt { 2u8 } else { 1u8 };
            let prev_state = BVH_APPLIED_PT_STATE.swap(target_state, Ordering::AcqRel);
            let cfg_off = BVH_CONFIG_AT.load(Ordering::Relaxed);
            if prev_state != target_state {
                sync_bvh_code_patches(want_pt);
                if let Some((stock_cfg, pt_cfg)) = *BVH_CFG_SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner()) {
                    let src = if want_pt { &pt_cfg } else { &stock_cfg };
                    // SAFETY: `scene + cfg_off` (`+0x140`) and the render-thread copy `scene + 0x2B0`
                    // are both live `0x170`-byte BVH config structs owned by the render thread before
                    // `original(scene)`. Copying the FULL `0x170` bytes ensures `high_lod_cap` (8 vs 128),
                    // `range_m` (128 vs 220), and all 3 LOD distance tables (`1.0x` vs `1.8x`) revert
                    // 100% bit-for-bit on Stock switch!
                    unsafe {
                        std::ptr::copy_nonoverlapping(src.as_ptr(), scene.add(cfg_off), 0x170);
                        std::ptr::copy_nonoverlapping(src.as_ptr(), scene.add(0x2B0), 0x170);
                        let cap = scene.add(0x98).cast::<u32>().read();
                        let stock_sc = BVH_STOCK_SOFT_CAP.load(Ordering::Relaxed);
                        let pt_cap = BVH_ENTITY_CAP.load(Ordering::Relaxed);
                        let target_sc = if want_pt && pt_cap > 0 {
                            pt_cap.min(cap.max(8192))
                        } else if stock_sc > 0 {
                            stock_sc
                        } else {
                            cap
                        };
                        scene.add(0x104).cast::<u32>().write(target_sc);
                    }
                    tracing::info!(
                        want_pt,
                        "hook: SceneBVH switched live between vanilla Stock and RTXPT v2 HD LOD0 config"
                    );
                }
            }
            if want_pt {
                let int_flag_addr = BVH_INTERIOR_CULL_FLAG_ADDR.load(Ordering::Relaxed);
                // SAFETY: `int_flag_addr` is GTA VI's live `u8` timecycle exterior-cull flag (`0x148527E00`).
                let tc_in_interior = int_flag_addr != 0 && unsafe { *(int_flag_addr as *const u8) } != 0;
                // BUG-46: Prefer GTA VI's exact `CPortalTracker` room state (`0x140497024`), falling back
                // to timecycle flag, so open-window MLO rooms keep small props & outdoor overhangs stay outdoor!
                let in_interior = cam_in_mlo_room().unwrap_or(tc_in_interior);
                // Bypass `5m x 5m` grid eviction within 8 m indoors (covers the active MLO room +
                // tabletop/bathroom props without pulling 20 m of outdoor city batches through walls!)
                // and 6 m outdoors (foreground clutter & chairs).
                BVH_GRID_BYPASS_DIST_SQ_BITS.store(
                    if in_interior { (8.0f32 * 8.0f32).to_bits() } else { (6.0f32 * 6.0f32).to_bits() },
                    Ordering::Relaxed,
                );
                // SAFETY: `scene` is the live main `SceneBVH`; offsets verified in `0x32621AE`/`0x32620D0`/`0x3263D98`.
                unsafe {
                    let cap = scene.add(0x98).cast::<u32>().read();
                    let count = scene.add(0x9C).cast::<u32>().read();
                    let dyn_cull_bits = BVH_DYN_CULL_DEG_BITS.load(Ordering::Relaxed);
                    let int_cull_bits = BVH_INTERIOR_CULL_DEG_BITS.load(Ordering::Relaxed);
                    // Gate 1 + Gate 2 (`0x144DB8024` / `0x140A1EEBC` / `0x14326208E` exact disassembly):
                    // Mirror angular-cull slots to BOTH Update (`scene + cfg_off`) and Render (`scene + 0x2B0`).
                    // Indoors, `0.25 deg` retains every >= 1.3 cm room prop at 3 m (mugs, bottles, remotes)
                    // while culling 100+ m outdoor city micro-clutter instead of pulling `0.0 deg` junk
                    // from 180 m away! Gate outdoor-only grass/wind/cloth BLAS updates to `0.0` indoors
                    // (outdoor trees still remain in `SceneBVH` as static Hardware-OMM 3D meshes!).
                    let out_batch_bits = BVH_OUTDOOR_BATCH_DEG_BITS.load(Ordering::Relaxed);
                    let out_prop_bits = BVH_OUTDOOR_PROP_DEG_BITS.load(Ordering::Relaxed);
                    let out_obj_bits = BVH_OUTDOOR_OBJECT_DEG_BITS.load(Ordering::Relaxed);
                    let out_dummy_bits = BVH_OUTDOOR_DUMMY_DEG_BITS.load(Ordering::Relaxed);
                    let out_batch_v = if out_batch_bits != u32::MAX { f32::from_bits(out_batch_bits) } else { 1.35 };
                    let out_prop_v = if out_prop_bits != u32::MAX { f32::from_bits(out_prop_bits) } else { 1.35 };
                    let out_obj_v = if out_obj_bits != u32::MAX { f32::from_bits(out_obj_bits) } else { 0.75 };
                    let out_dummy_v = if out_dummy_bits != u32::MAX { f32::from_bits(out_dummy_bits) } else { 0.75 };
                    let int_slot15_v = if in_interior {
                        0.20f32
                    } else if int_cull_bits != u32::MAX {
                        f32::from_bits(int_cull_bits).min(0.15)
                    } else {
                        0.15f32
                    };
                    let v_other = out_prop_v;
                    let v_obj = if in_interior { 0.25f32 } else { out_obj_v };
                    let v_dummy = if in_interior { 0.25f32 } else { out_dummy_v };
                    let v_bldg = out_prop_v;
                    let v_mlo = if in_interior { 0.25f32 } else { out_prop_v };
                    let v_batch = out_batch_v;
                    let v_hilod = out_prop_v;
                    let grass_deg_bits = BVH_GRASS_CULL_DEG_BITS.load(Ordering::Relaxed);
                    let grass_m_bits = BVH_GRASS_M_BITS.load(Ordering::Relaxed);
                    let wind_m_bits = BVH_WIND_FOLIAGE_M_BITS.load(Ordering::Relaxed);
                    let cloth_m_bits = BVH_CLOTH_M_BITS.load(Ordering::Relaxed);
                    let eff_grass_m = if in_interior {
                        0.0f32
                    } else if grass_m_bits != u32::MAX {
                        f32::from_bits(grass_m_bits)
                    } else {
                        -1.0f32
                    };
                    let eff_wind_m = if in_interior {
                        0.0f32
                    } else if wind_m_bits != u32::MAX {
                        f32::from_bits(wind_m_bits)
                    } else {
                        -1.0f32
                    };
                    let eff_cloth_m = if in_interior {
                        0.0f32
                    } else if cloth_m_bits != u32::MAX {
                        f32::from_bits(cloth_m_bits)
                    } else {
                        -1.0f32
                    };
                    for base in [cfg_off, 0x2B0usize] {
                        scene.add(base + 0x00).cast::<f32>().write(v_other);
                        scene.add(base + 0x08).cast::<f32>().write(v_obj);
                        scene.add(base + 0x0C).cast::<f32>().write(v_dummy);
                        scene.add(base + 0x14).cast::<f32>().write(v_bldg);
                        scene.add(base + 0x1C).cast::<f32>().write(v_mlo);
                        scene.add(base + 0x20).cast::<f32>().write(v_other);
                        scene.add(base + 0x24).cast::<f32>().write(v_hilod);
                        scene.add(base + 0x28).cast::<f32>().write(v_batch);
                        scene.add(base + 0x30).cast::<f32>().write(v_hilod);
                        scene.add(base + 0x3C).cast::<f32>().write(int_slot15_v);
                        if grass_deg_bits != u32::MAX {
                            scene.add(base + 0x2C).cast::<f32>().write(f32::from_bits(grass_deg_bits));
                        }
                        if eff_grass_m >= 0.0 {
                            scene.add(base + 0x54).cast::<f32>().write(eff_grass_m);
                        }
                        if eff_wind_m >= 0.0 {
                            scene.add(base + 0x44).write(u8::from(eff_wind_m > 0.0));
                            scene.add(base + 0x48).cast::<f32>().write(eff_wind_m);
                        }
                        if eff_cloth_m >= 0.0 {
                            scene.add(base + 0x58).write(u8::from(eff_cloth_m > 0.0));
                            scene.add(base + 0x5C).cast::<f32>().write(eff_cloth_m);
                        }
                    }
                    let _ = dyn_cull_bits;
                    let grid_bits = BVH_GRID_CELL_M_BITS.load(Ordering::Relaxed);
                    if grid_bits != u32::MAX {
                        scene.add(0x2FC).cast::<f32>().write(f32::from_bits(grid_bits));
                    }
                    scene.add(0x310).write(BVH_PASS1_GLASS.load(Ordering::Relaxed));
                    scene.add(0x313).write(BVH_USE_PREBUILT.load(Ordering::Relaxed));
                    scene.add(0x380).cast::<u32>().write(0);
                    let imp_bits = BVH_IMPOSTOR_CULL_DEG_BITS.load(Ordering::Relaxed);
                    if imp_bits != u32::MAX {
                        scene.add(0x400).cast::<f32>().write(f32::from_bits(imp_bits));
                    }
                    let proxy = BVH_PROXY_FLAGS.load(Ordering::Relaxed);
                    if proxy != u8::MAX {
                        scene.add(0x40A).write(proxy);
                    }

                    static COLLECT_COUNT: AtomicU64 = AtomicU64::new(0);
                    static LAST_INTERIOR_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
                    let n = COLLECT_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                    let cur_int = u8::from(in_interior);
                    let transitioned = LAST_INTERIOR_STATE.swap(cur_int, Ordering::Relaxed) != cur_int;
                    if n == 1 || n == 120 || n == 400 || transitioned {
                        tracing::info!(
                            collect_n = n,
                            in_interior,
                            tc_in_interior,
                            entity_count = count,
                            entity_cap = cap,
                            promoted_ped = BVH_LOD0_PED.load(Ordering::Relaxed),
                            promoted_comp = BVH_LOD0_COMP.load(Ordering::Relaxed),
                            promoted_vehicle = BVH_LOD0_VEHICLE.load(Ordering::Relaxed),
                            veh_collect_lod0 = BVH_VEH_COLLECT_LOD0.load(Ordering::Relaxed),
                            grass_batches = BVH_GRASS_BATCH_ADDED.load(Ordering::Relaxed),
                            entity_batches = BVH_ENTITY_BATCH_ADDED.load(Ordering::Relaxed),
                            cloth_entities = BVH_CLOTH_ADDED.load(Ordering::Relaxed),
                            clutter_models = BVH_CLUTTER_PROMOTED_MODELS.load(Ordering::Relaxed),
                            clutter_entities = BVH_CLUTTER_PROMOTED_ENTITIES.load(Ordering::Relaxed),
                            clutter_calls = BVH_CLUTTER_CALLS.load(Ordering::Relaxed),
                            clutter_rad_ok = BVH_CLUTTER_RAD_OK.load(Ordering::Relaxed),
                            clutter_mask_ok = BVH_CLUTTER_MASK_OK.load(Ordering::Relaxed),
                            "hook: live SceneBVH render config overridden (0x3261FD0)"
                        );
                    }
                }
            } else {
                // Vanilla Stock: never bypass `5m x 5m` grid eviction.
                BVH_GRID_BYPASS_DIST_SQ_BITS.store(0, Ordering::Relaxed);
            }
        }
    }
    original(scene);
}

extern "system" fn bvh_vehicle_collect_detour(
    scene: *mut u8,
    entry: *const u8,
    a3: u32,
    lod: u32,
    a5: u8,
) {
    type Original = extern "system" fn(*mut u8, *const u8, u32, u32, u8);
    // SAFETY: `BVH_VEHICLE_COLLECT_ORIG` holds the original `0x006A8870` trampoline with this 5-arg ABI.
    let original: Original = unsafe { std::mem::transmute(BVH_VEHICLE_COLLECT_ORIG.load(Ordering::Acquire)) };
    let mut effective_lod = lod;
    // Promote nearby LOD 1 vehicles to HD LOD0 (`lod == 2` promoted distant 150 m traffic 3.8x and cost -5 FPS!).
    if bvh_tweaks_active() && !scene.is_null() && lod == 1 {
        let ptr_addr = BVH_MAIN_SCENE_PTR.load(Ordering::Relaxed);
        // SAFETY: `ptr_addr` is the title's live `g_rtMainScene` pointer global.
        let main_scene = if ptr_addr != 0 { unsafe { *(ptr_addr as *const *mut u8) } } else { std::ptr::null_mut() };
        if scene == main_scene {
            effective_lod = 0;
            let n = BVH_VEH_COLLECT_LOD0.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n == 256 || n.is_multiple_of(50_000) {
                tracing::info!(veh_collect_lod0 = n, "hook: promoted nearby vehicle to HD LOD0 in SceneBVH (0x6A8870)");
            }
        }
    }
    original(scene, entry, a3, effective_lod, a5);
}

/// Installs native GTA VI `SceneBVH` quality & LOD0 hooks whenever RTXPT v2 is armed
/// (default ON for RTXPT v2; disable with `DARNER_BVH_QUALITY=0` or `DARNER_BVH_UNIFIED=0`).
fn bvh_quality(base: usize, hooks: &darner_game::hooks::Hooks) {
    let explicit_disable = parse_bvh_bool_env("DARNER_BVH_QUALITY") == Some(false)
        || parse_bvh_bool_env("DARNER_BVH_UNIFIED") == Some(false);
    if explicit_disable {
        return;
    }
    let rtxpt_armed = crate::render::rtxpt_v2::is_armed();
    let explicit_enable = parse_bvh_bool_env("DARNER_BVH_QUALITY") == Some(true)
        || parse_bvh_bool_env("DARNER_BVH_UNIFIED") == Some(true);
    let explicit_tier = std::env::var("DARNER_BVH_TIER").ok().and_then(|v| parse_bvh_tier(&v));
    if !rtxpt_armed && !explicit_enable && explicit_tier.is_none() {
        return;
    }
    let unified = rtxpt_armed || explicit_enable;
    let target = explicit_tier.unwrap_or(u32::MAX);
    let Some(b) = hooks.bvh_quality else {
        tracing::warn!("hook: none for this build (bvh_quality)");
        return;
    };
    let pass1_glass = u8::from(parse_bvh_bool_env("DARNER_BVH_PASS1_GLASS").unwrap_or(false));
    BVH_UNIFIED_MODE.store(u32::from(unified), Ordering::Release);
    BVH_FORCE_ALWAYS.store(explicit_enable || explicit_tier.is_some(), Ordering::Release);
    BVH_TARGET_TIER.store(target, Ordering::Release);
    BVH_PASS1_GLASS.store(pass1_glass, Ordering::Release);
    BVH_ENTITY_CAP.store(parse_bvh_u32_env("DARNER_BVH_ENTITY_CAP", 4096, 16384).unwrap_or(0), Ordering::Release);
    BVH_TITLE_BASE.store(base, Ordering::Release);
    BVH_MAIN_SCENE_PTR.store(base + b.main_scene_ptr, Ordering::Release);
    BVH_CONFIG_AT.store(b.config_at, Ordering::Release);
    BVH_PREBUILT_ENABLE.store(base + b.prebuilt_enable, Ordering::Release);
    BVH_ARENA_BYTES_GLOBAL.store(base + b.arena_bytes_global, Ordering::Release);
    BVH_DYN_VB_BYTES_GLOBAL.store(base + b.dyn_vb_bytes_global, Ordering::Release);
    BVH_STATIC_SCALE_GLOBAL.store(base + b.static_build_scale_global, Ordering::Release);
    BVH_MAP_LOD_CAP_GLOBAL.store(base + b.map_lod_cap_global, Ordering::Release);

    let mut hooks: Vec<(&str, darner_game::hooks::Function, usize, &AtomicUsize)> = vec![
        ("rt_bvh_memory_budget_init", b.budget_init, bvh_budget_init_detour as *const () as usize, &BVH_BUDGET_ORIG),
        ("rt_main_scene_apply_quality", b.scene_apply, bvh_scene_apply_detour as *const () as usize, &BVH_SCENE_ORIG),
    ];
    if unified {
        hooks.push((
            "rt_scene_add_entity",
            b.scene_add_entity,
            bvh_scene_add_entity_detour as *const () as usize,
            &BVH_ADD_ENTITY_ORIG,
        ));
        hooks.push((
            "rt_scene_collect",
            b.scene_collect,
            bvh_scene_collect_detour as *const () as usize,
            &BVH_COLLECT_ORIG,
        ));
        hooks.push((
            "rt_vehicle_collect",
            b.vehicle_collect,
            bvh_vehicle_collect_detour as *const () as usize,
            &BVH_VEHICLE_COLLECT_ORIG,
        ));
        let p = b.near_tree_outer_cull;
        let ped_lod = b.ped_rt_lod_override;
        let mut patches: Vec<(usize, &'static [u8], &'static [u8])> = vec![
            (base + ped_lod.rva, ped_lod.old, ped_lod.new),
            // Retail `0x1450ECFD0` (`0x50ED210`): `je +0x10E` skips ALL exterior entities (beach house
            // exterior roof, porch overhang, eaves, yard shade trees!) whenever `*(f32*)0x14AB48F28 > 0.5`.
            // NOP-ing this jump ONLY while RTXPT v2 is active keeps nearby exterior roofs/overhangs in
            // `SceneBVH` (killing 22x cyan floor leaks & 45x unshadowed exterior porch sun) and auto-reverts
            // to 100% vanilla Stock on mode switch!
            (base + 0x050ED210, &[0x0F, 0x84, 0x0E, 0x01, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]),
        ];
        // Only unmask `CGrassBatch` (`0x006CE010: 0x57 -> 0x5F`) when explicitly opted in via `DARNER_BVH_GRASS_M > 0`,
        // avoiding unnecessary CPU `fwScanNodes` grass-batch scanning and +9..+19 ms dynamic grass BLAS updates!
        if parse_bvh_f32_env("DARNER_BVH_GRASS_M", 0.0, 128.0)
            .or_else(|| parse_bvh_f32_env("DARNER_BVH_DETAIL_M", 0.0, 256.0))
            .unwrap_or(0.0) > 0.0
        {
            patches.push((base + 0x006C_E010, &[0x57], &[0x5F]));
        }
        BVH_INTERIOR_CULL_FLAG_ADDR.store(base + 0x08527E00, Ordering::Release);
        CAM_INTERIOR_PROXY_ADDR.store(base + 0x09F148D8, Ordering::Release);
        CAM_ROOM_IDX_ADDR.store(base + 0x09E5813C, Ordering::Release);
        // Keep `near_tree_outer_cull` (`0x3264C25`) disabled by default when `proxy_flags = 0` so real
        // HD 3D trees stay in `SceneBVH` past `outerDist` instead of falling back to low-res impostors
        // (verified `oracle-v9i` vs `oracle-v9k`). Auto-reverts to vanilla Stock bytes on Stock switch.
        if parse_bvh_bool_env("DARNER_BVH_NEAR_TREE_CULL_OFF").unwrap_or(true) {
            patches.push((base + p.rva, p.old, p.new));
        }
        // Native 360-deg + adjacent-MLO-room local light collection (`0x148FDC530`, 384-light heap):
        // Removes frustum & MLO-portal culling in `CollectLightEntitiesWorker` (`0x14327DD30`) and
        // `CullLightsCore` (`0x144E68F50`) while keeping isotropic 360-deg spherical distance fade
        // (`0x14327E130`) and closest-sphere-distance priority heap eviction (`0x140228A10`), so
        // GTA VI natively emits all nearby interior & off-screen lights on every frame (zero spin
        // dropouts, auto-reverts to 100% vanilla Stock bytes when switching to Stock!).
        if parse_bvh_bool_env("DARNER_LIGHT_OMNI").unwrap_or(true) {
            // 1-3: CollectLightEntitiesWorker (0x14327DD30 -> shadow-caster bitmask 0x148871F40)
            patches.push((base + 0x0327_DFB9, &[0x0F, 0x84, 0xD1, 0x02, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            patches.push((base + 0x0327_E00E, &[0x0F, 0x84, 0x7C, 0x02, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            patches.push((base + 0x0327_E069, &[0x0F, 0x84, 0x21, 0x02, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            // 4-5: CullLightsCore (0x144E68F50 -> 0x1488CDA10): back-plane + 6-plane frustum
            patches.push((base + 0x04E6_919A, &[0x76, 0xAD], &[0x90, 0x90]));
            patches.push((base + 0x04E6_91F3, &[0x0F, 0x85, 0x50, 0xFF, 0xFF, 0xFF], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            // 6: BuildSceneEntityLightsWorker (0x1450B2770): G-buffer phase gate on CLightEntitys
            patches.push((base + 0x050B_2865, &[0x74, 0x99], &[0x90, 0x90]));
            // 7: BuildLightFromEntity (0x1401F01A0): camera back-plane cull on CLightEntitys
            patches.push((base + 0x001F_138B, &[0x0F, 0x83, 0x8B, 0xFE, 0xFF, 0xFF], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            // 8: FilterCulledLightsForGPU (0x14355D470): post-cull MLO portal-frustum occlusion (0x1455BEE50)
            patches.push((base + 0x0355_D547, &[0x0F, 0x85, 0xDB, 0x00, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            // 9: ValidateAndCullSceneLight (0x1402267A0): prop/dynamic frustum + back-plane + occlusion
            patches.push((base + 0x0022_6A89, &[0x0F, 0x95, 0xC0], &[0xB0, 0x01, 0x90]));
            // 10: AddSceneLightWithVisCheck (0x1402264D0): prop/dynamic G-buffer phase gate
            patches.push((base + 0x0022_6621, &[0x0F, 0x83, 0x1C, 0x01, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            // 11: ExtractVisibleLightEntities (0x14546C760): small-radius off-frustum RTGI filter
            patches.push((base + 0x0546_C840, &[0x76, 0x8F], &[0x90, 0x90]));
        }
        // True MLO `roomId` tagging for ALL static indoor props/furniture/cabinets/rafters/lampshades
        // (`CEntityDrawHandler::UpdatePerFrame` `0x14008EEE0`, +0 entities, +0 VRAM, auto-reverts on Stock!)
        // + 100% RT-only flag-4 portal unlock (`CRenderPhaseRaytracing::GetScanFlags` `0x140A1C5E0` bit 8):
        // - `0x0008_EFD0` (5B): always refresh interior status even when static prop ctor left bit 0x40 == 0
        // - `0x0008_F012` / `0x0008_F020` (6B+6B): remove `{1,13,16}` type filter on built-in `CEntity+0xA4` room fallback
        // - `0x00A1_C5EA` (1B): set bit 8 (`0x100`) on `CRenderPhaseRaytracing` ONLY (verified ONLY tested at `0x145240379`)
        if parse_bvh_bool_env("DARNER_MLO_ROOMID").unwrap_or(true) {
            patches.push((base + 0x0008_EFD0, &[0xF6, 0xC2, 0x40, 0x75, 0x0D], &[0x90, 0x90, 0x90, 0xEB, 0x0D]));
            patches.push((base + 0x0008_F012, &[0x0F, 0x87, 0x9F, 0x00, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            patches.push((base + 0x0008_F020, &[0x0F, 0x83, 0x91, 0x00, 0x00, 0x00], &[0x90, 0x90, 0x90, 0x90, 0x90, 0x90]));
            patches.push((base + 0x00A1_C5EA, &[0x00], &[0x01]));
        }
        // Load-time `< 10 cm` clutter BVH promotion (`0x52EC7A0` + `0x5291290`) & near/interior
        // `5m x 5m` grid eviction bypass (`0x32635FF`, 35B zero-clobber stub; auto-disabled on Stock).
        if parse_bvh_bool_env("DARNER_BVH_CLUTTER_PROMOTE").unwrap_or(true) {
            BVH_CLUTTER_PROMOTE_ENABLED.store(true, Ordering::Release);
            BVH_CLUTTER_GET_DRAWABLE_FN.store(base + 0x04E9_1330, Ordering::Release);
            BVH_CLUTTER_RT_SHADER_IDX_FN.store(base + 0x052E_D320, Ordering::Release);
            hooks.push((
                "clutter_init_rt_flags",
                darner_game::hooks::Function {
                    rva: 0x052E_C7A0,
                    entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE],
                    rip_relative: &[],
                },
                clutter_init_rt_flags_detour as *const () as usize,
                &BVH_CLUTTER_INIT_RT_ORIG,
            ));
            hooks.push((
                "clutter_init_phase_vis",
                darner_game::hooks::Function {
                    rva: 0x0529_1290,
                    entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28],
                    rip_relative: &[],
                },
                clutter_init_phase_vis_detour as *const () as usize,
                &BVH_CLUTTER_PHASE_VIS_ORIG,
            ));
            let stub = build_grid_bypass_stub(
                (&BVH_GRID_BYPASS_DIST_SQ_BITS as *const AtomicU32) as usize,
            );
            // SAFETY: verified 8-byte `cmp dword ptr [rsp+0x198], 0` at `0x32635FF` before title code runs;
            // 35-byte stub fits within `SLOT=48` and preserves every register while setting `ZF=1` on bypass.
            match unsafe {
                darner_loader::call_stub(
                    base + 0x0326_35FF,
                    &[0x83, 0xBC, 0x24, 0x98, 0x01, 0x00, 0x00, 0x00],
                    &stub,
                )
            } {
                Ok(()) => tracing::info!("hook: installed near/interior 5m grid bypass stub at title+0x32635ff"),
                Err(e) => tracing::warn!("hook: 5m grid bypass stub at title+0x32635ff not placed: {e}"),
            }
        }
        let _ = BVH_CODE_PATCHES.set(patches);
        if bvh_tweaks_active() {
            sync_bvh_code_patches(true);
            tracing::info!(
                tree_rva = format_args!("{:#x}", p.rva),
                ped_rva = format_args!("{:#x}", ped_lod.rva),
                "hook: RTXPT v2 HD 3D-tree + Ped LOD0 code patches enabled (auto-reverts when switching to Stock)"
            );
        }
    }
    for (name, f, hook, original) in hooks {
        // SAFETY: verified retail image hash mapped at `base`, before title code starts.
        match unsafe { darner_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::info!("hook: {name} at title+{:#x} (BVH tier={target}, unified={unified})", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva),
        }
    }
}


