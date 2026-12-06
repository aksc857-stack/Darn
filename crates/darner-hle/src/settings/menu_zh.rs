//! Simplified Chinese strings for the settings that are specific to this port.

pub(super) fn advanced(key: &str) -> Option<(&'static str, &'static str)> {
    Some(match key {
        "scaling_mode" => ("游戏原生渲染比例", "使用游戏自身的超分辨率时，设定内部渲染尺寸。开启 DLSS 或 FSR 后改用其模式。"),
        "sync_interval" => ("垂直同步间隔", "基础帧率限制为 0 时才决定游戏目标帧率。"),
        "desired_fps" => ("目标帧率", "游戏记录的目标帧率字段，当前没有确认读取方。"),
        "directional_shadow_quality" => ("阳光阴影质量", "调整太阳形成的阴影质量。"),
        "global_illumination_quality" => ("全局光照质量", "调整间接光照的质量。"),
        "graphics_quality_preset" => ("图形预设编号", "游戏记录的预设编号，当前没有确认读取方。"),
        "lighting_quality" => ("照明质量", "调整场景照明的质量。"),
        "local_shadow_quality" => ("局部阴影质量", "调整局部光源形成的阴影质量。"),
        "mirror_quality" => ("镜面反射质量", "调整镜子等镜面上的反射质量。"),
        "particle_quality" => ("粒子质量", "调整烟尘等粒子效果的质量。"),
        "reflection_quality" => ("反射质量", "调整场景的反射质量。"),
        "subsurface_scatter_quality" => ("次表面散射", "调整光在皮肤等材质内部的散射。"),
        "tessellation" => ("曲面细分", "调整曲面的细分程度。"),
        "texture_quality" => ("游戏纹理质量字段", "当前没有确认此字段的读取方。优先用显存页的流式纹理质量。"),
        "volumetrics_quality" => ("体积效果质量", "调整雾和光柱等效果。"),
        "water_quality" => ("水体质量", "调整游戏中的水体效果。"),
        "async_compute_enabled" => ("异步计算", "允许游戏使用异步计算队列。"),
        "alpha_transmission" => ("薄材质透光", "调整树叶和布料等薄材质的透光效果。"),
        "bvh_quality" => ("光追结构质量", "调整游戏用于光追的场景结构。"),
        "damage_models_enabled" => ("损伤模型", "控制车辆及物件的损伤模型。"),
        "decal_quality" => ("贴花质量", "调整涂鸦和表面痕迹等贴花质量。"),
        "decoration_resolution_shift" => ("装饰纹理分辨率", "每高一档，装饰纹理的边长减半。"),
        "deepsurface_quality" => ("可变形地表质量", "调整泥地、沙地和雪地的变形细节。"),
        "directional_screen_space_shadow_quality" => ("阳光屏幕空间阴影", "调整基于屏幕信息的阳光阴影。"),
        "fur_display_quality" => ("毛皮显示质量", "调整毛皮的显示细节。"),
        "grass_lod" => ("草地细节距离", "调整草地细节的绘制距离倍率。"),
        "hair_gpu_memory_budget" => ("毛发显存预算", "调整毛发可用的显存级别。"),
        "hair_simulation_quality" => ("毛发模拟质量", "调整毛发运动模拟的质量。"),
        "lod_scale" => ("物体细节距离", "调整场景物件的细节切换距离。"),
        "tex_lod_scale_global" => ("全部纹理细节距离", "调整所有纹理的细节距离倍率。"),
        "tex_lod_scale_mat_high" => ("高细节材质纹理距离", "调整高细节材质的纹理距离倍率。"),
        "tex_lod_scale_mat_med" => ("中细节材质纹理距离", "调整中等细节材质的纹理距离倍率。"),
        "tex_lod_scale_mat_low" => ("低细节材质纹理距离", "调整低细节材质的纹理距离倍率。"),
        "tex_lod_scale_buildings" => ("建筑纹理细节距离", "调整建筑纹理的细节距离倍率。"),
        "tex_lod_scale_objects" => ("物体纹理细节距离", "调整物件纹理的细节距离倍率。"),
        "tex_lod_scale_hd" => ("高精度模型纹理距离", "调整高精度模型的纹理细节距离。"),
        "tex_lod_scale_orphan_hd" => ("独立高精度模型纹理距离", "调整无父级高精度模型的纹理细节距离。"),
        "tex_lod_scale_lod" => ("远景模型纹理距离", "调整远景模型的纹理细节距离。"),
        "tex_lod_scale_slod1" => ("远景一级纹理距离", "调整远景一级模型的纹理细节距离。"),
        "tex_lod_scale_slod2" => ("远景二级纹理距离", "调整远景二级模型的纹理细节距离。"),
        "tex_lod_scale_slod3" => ("远景三级纹理距离", "调整远景三级模型的纹理细节距离。"),
        "tex_lod_scale_slod4" => ("远景四级纹理距离", "调整远景四级模型的纹理细节距离。"),
        "small_cull_threshold" => ("小物件剔除阈值", "低于此阈值的小物件会被省略。"),
        "max_tex_upgrades_per_frame" => ("单帧纹理升级上限", "每帧最多升级多少张流式纹理的细节。"),
        "texture_streaming_quality" => ("游戏纹理流送质量", "调整游戏自身纹理流送的质量级别。"),
        "lens_flares_screen_res_div_exponent" => ("镜头光晕分辨率", "每高一档，光晕使用的屏幕分辨率边长减半。"),
        "ped_max_texture_quality" => ("人物纹理上限", "设定行人能使用的最高纹理质量。"),
        "ped_prop_max_texture_quality" => ("人物道具纹理上限", "设定人物道具能使用的最高纹理质量。"),
        "pom_quality" => ("视差遮蔽质量", "调整材质模拟凹凸的视差遮蔽质量。"),
        "rt_directional_shadows" => ("光追阳光阴影", "调整光追计算的阳光阴影质量。"),
        "rt_local_shadows" => ("光追局部阴影", "调整光追计算的局部光源阴影质量。"),
        "rt_lod_light_shadows" => ("远处灯光的光追阴影", "控制远处灯光是否计算光追阴影。"),
        "rt_dynamic_shadows" => ("移动物体的光追阴影", "控制移动物体的光追阴影。"),
        "shadow_alpha_shadow_quality" => ("半透明材质阴影质量", "调整树叶等半透明材质投下的阴影。"),
        "shadow_alpha_tinted_shadows" => ("半透明材质彩色阴影", "允许半透明材质在阴影中保留颜色。"),
        "shadow_grass_shadows" => ("草地阴影", "调整草地阴影的质量。"),
        "shadow_long_shadows" => ("长阴影", "控制游戏中的长阴影。"),
        "shadow_particle_shadows" => ("粒子阴影", "控制粒子效果的阴影。"),
        "shadow_soft_shadows" => ("软阴影", "调整游戏软阴影的质量。"),
        "sharpen_intensity" => ("游戏高级锐化", "游戏记录的第二个锐化强度字段，当前没有确认读取方。"),
        "ssro_sample_count" => ("屏幕空间采样数", "调整屏幕空间反射和遮蔽的采样数。"),
        "transfer_queues_enabled" => ("资源传输队列", "允许游戏使用资源传输队列。"),
        "tree_quality" => ("树木质量", "调整树木的显示细节。"),
        "tree_tessellation_enabled" => ("树木曲面细分", "允许游戏对树木使用曲面细分。"),
        "imposter_quality" => ("远景替代模型质量", "调整远景物件的简化替代模型。"),
        "vehicle_lod_bias" => ("车辆细节偏移", "调整车辆细节切换的偏移量。"),
        "vehicle_max_texture_quality" => ("车辆纹理上限", "设定车辆能使用的最高纹理质量。"),
        "vehicle_hd_count" => ("高细节车辆数量", "限制同时使用高细节模型的车辆数量。"),
        "volumetrics_lighting_quality" => ("体积光照质量", "调整雾和光柱中的光照质量。"),
        "volumetrics_raymarch_resolution_unclamped" => ("体积效果全分辨率", "取消体积效果光线步进的分辨率限制。"),
        "water_lighting_quality" => ("水面光照质量", "调整水面接收的光照。"),
        "water_reflection_res_x" => ("水面反射宽度", "设定水面反射的横向像素数。"),
        "water_reflection_res_y" => ("水面反射高度", "设定水面反射的纵向像素数。"),
        "water_reflection_ssr" => ("水面屏幕空间反射", "控制水面是否使用屏幕空间反射。"),
        "water_simulation_quality" => ("水体模拟质量", "调整水体运动模拟的质量。"),
        "water_surface_wave_sim_quality" => ("水面波浪模拟质量", "调整水面波浪模拟的质量。"),
        "water_tessellation_quality" => ("水面曲面细分", "调整水面几何的细分质量。"),
        "weapon_max_texture_quality" => ("装备纹理上限", "设定装备能使用的最高纹理质量。"),
        "world_height_shadow_quality" => ("地形高度图阴影", "调整基于世界高度图的阴影质量。"),
        "map_msaa" => ("地图多重采样抗锯齿", "控制地图界面是否使用多重采样抗锯齿。"),
        "vrs_enabled" => ("可变速率着色", "允许游戏按区域调整着色速率。"),
        "timecycle_quality" => ("昼夜光照质量", "调整随时间变化的环境效果。"),
        "manual_mip_bias" => ("纹理细节偏移", "数值小于 0 时更锐利，大于 0 时更柔和。"),
        _ => return None,
    })
}

pub(super) fn value(text: &str) -> String {
    match text {
        "ON" => "开启",
        "OFF" => "关闭",
        "ON, STRETCHED" => "开启（拉伸）",
        "SHOWN" => "显示",
        "HIDDEN" => "隐藏",
        "NONE" => "不限",
        "AUTO" => "自动",
        "AUTO (THE MONITOR'S)" => "自动（屏幕比例）",
        "AUTO (BY MODE)" => "自动（按模式）",
        "AS THE RESOLUTION" => "跟随分辨率",
        "SERIES X" => "Series X",
        "SERIES S (FASTER)" => "Series S（流畅）",
        "DLAA (NATIVE)" => "DLAA（原生）",
        "HARDWARE" => "硬件",
        "QUALITY" => "质量",
        "BALANCED" => "平衡",
        "PERFORMANCE" => "性能",
        "ULTRA PERFORMANCE" => "超级性能",
        "FULL" => "最高",
        "1 LEVEL DOWN" => "降一档",
        "2 LEVELS DOWN" => "降两档",
        "PAUSED" => "暂停",
        "ON + BOOST" => "开启并增强",
        "GAMEPAD" => "手柄",
        "MOUSE AND KEYBOARD" => "键鼠",
        "XBOX" => "Xbox",
        "PLAYSTATION" => "PlayStation",
        "KEYS" => "键鼠图标",
        "LOW" => "低",
        "MEDIUM" => "中",
        "HIGH" => "高",
        "ULTRA" => "极高",
        "THE GAME'S" => "游戏默认",
        "0.5 (DEFAULT)" => "0.5（默认）",
        "1 (FULL)" => "1（全速）",
        "DEFAULT CACHE FOLDER" => "默认缓存目录",
        "DEFAULT (APPDATA ON C:)" => "默认（C 盘 AppData）",
        _ => return text.strip_suffix(" (THE GAME)").map_or_else(
            || {
                if text.contains('X') && text.bytes().all(|b| b.is_ascii_digit() || b == b'X' || b == b'.') {
                    text.replace('X', "×")
                } else {
                    text.to_owned()
                }
            },
            |number| format!("{number}（游戏默认）"),
        ),
    }.to_owned()
}

pub(super) fn status(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    for (from, to) in [
        ("Waits for the title's frame reset.", "等待渲染资源重建。"),
        ("Taken at the next start.", "下次启动生效。"),
        ("DLSS answers.", "当前使用 DLSS。"),
        ("FSR answers.", "当前使用 FSR。"),
        ("Given to the driver at the title's next frame.", "下一帧交给显卡驱动。"),
        ("The driver refused the mode.", "显卡驱动拒绝此模式。"),
        ("Needs the layer's upscaler (DLSS or FSR) on.", "请先开启 DLSS 或 FSR 超分辨率。"),
        ("not in effect: the title's band choice is not the layer's on this build", "此版本未接管纹理级别，当前不生效。"),
    ] {
        if text == from {
            return to.to_owned();
        }
    }
    if let Some((generator, mode)) = text.split_once(" generates ")
        && let Some((_, mode)) = mode.split_once('(')
        && let Some((mode, _)) = mode.split_once(')')
    {
        return format!("当前使用 {generator} {} 帧生成。", value(&mode.to_ascii_uppercase()));
    }
    if let Some(generator) = text.strip_suffix(": taken at the title's next present.") {
        return format!("下一次出帧时启用 {generator}。");
    }
    if let Some(why) = text.strip_prefix("Not there: ") {
        return format!("当前不可用（{why}）");
    }
    text.to_owned()
}
