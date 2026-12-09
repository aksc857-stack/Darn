use super::*;

pub(crate) struct RrInputCapture {
    name: String,
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    ray_stride: Option<usize>,
}

#[derive(Clone, Copy)]
pub(crate) struct RrSequence {
    frame: u64,
    base: [u32; 2],
    pub(crate) roi: [u32; 4],
}

struct ReflectionSample {
    requested_present: u64,
    present: Option<u64>,
    base: [u32; 2],
    roi: [u32; 4],
    recorded: u32,
}

static REFLECTIONS: Mutex<Vec<ReflectionSample>> = Mutex::new(Vec::new());
static REFLECTED_HIT_REQUEST: OnceLock<Option<[u32; 2]>> = OnceLock::new();
static REFLECTED_HITS: Mutex<Vec<RrSequence>> = Mutex::new(Vec::new());
static TLAS_WINDOW: Mutex<Option<[u64; 2]>> = Mutex::new(None);

fn reflection_sample(samples: &[ReflectionSample], present: u64, allow_fallback: bool) -> Option<usize> {
    samples.iter().position(|sample| sample.present == Some(present))
        .or_else(|| samples.iter().position(|sample| sample.present.is_none() && sample.requested_present == present))
        .or_else(|| samples.iter().position(|sample| {
            allow_fallback && sample.present.is_none() && (1..=2).contains(&present.saturating_sub(sample.requested_present))
        }))
}

impl ReflectionSample {
    fn claim(&mut self, present: u64) {
        if self.present.is_none() {
            self.present = Some(present);
            tracing::info!(requested_present = self.requested_present, present, "Reflection stage capture claimed");
        }
    }
}

impl RrSequence {
    pub(crate) fn enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| crate::switch::on("DARNER_CAPTURE_RR_SEQUENCE"))
    }

    pub(crate) fn next(frame: u64, present: u64, base: [u32; 2]) -> Option<Self> {
        if !Self::enabled() {
            return None;
        }
        static SEQUENCE: Mutex<Option<(u64, u64, [u32; 2], [u32; 4])>> = Mutex::new(None);
        let folder = folder()?;
        let mut sequence = SEQUENCE.lock().unwrap_or_else(|e| e.into_inner());
        let request = folder.join("rr-sequence.request");
        if sequence.is_none_or(|(_, end, _, _)| frame >= end)
            && let Ok(text) = std::fs::read_to_string(&request)
            && std::fs::remove_file(request).is_ok()
        {
            let values: Vec<_> = text.split_whitespace().map(str::parse::<u32>).collect::<Result<_, _>>().unwrap_or_default();
            if let [count, x, y, width, height] = values.as_slice()
                && (1..=240).contains(count)
                && *width > 0 && *height > 0
                && x.checked_add(*width).is_some_and(|right| right <= base[0])
                && y.checked_add(*height).is_some_and(|bottom| bottom <= base[1])
            {
                let roi = [*x, *y, *width, *height];
                *sequence = Some((frame, frame + u64::from(*count), base, roi));
                tracing::info!(frame, count, ?base, ?roi, "Ray Reconstruction sequence capture started");
                if let Some([offset, length]) = *REFLECTED_HIT_REQUEST.get_or_init(|| {
                    let request = std::env::var("DARNER_CAPTURE_RR_REFLECTED_HITS").ok()?;
                    let parsed = request.split_whitespace().map(str::parse::<u32>).collect::<Result<Vec<_>, _>>().ok()
                        .and_then(|values| <[u32; 2]>::try_from(values).ok())
                        .filter(|[offset, length]| *offset != 0 && (1..=16).contains(length));
                    if parsed.is_none() {
                        tracing::warn!("Reflected hit capture needs a present offset and a count from 1 to 16");
                    }
                    parsed
                }) {
                    let mut hits = REFLECTED_HITS.lock().unwrap_or_else(|e| e.into_inner());
                    hits.clear();
                    let mut tlas = TLAS_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
                    *tlas = None;
                    if offset.checked_add(length).is_some_and(|end| end <= *count) {
                        let first = present + u64::from(offset);
                        let end = first + u64::from(length);
                        hits.extend((first..end).map(|frame| Self { frame, base, roi }));
                        if crate::asked_for!("DARNER_CAPTURE_RR_TLAS") {
                            *tlas = Some([first.saturating_sub(2), end]);
                        }
                        tracing::info!(first, length, ?base, ?roi, "Opaque reflected hit capture armed");
                    } else {
                        tracing::warn!("Reflected hit capture must fit in the requested RR sequence");
                    }
                }
                if crate::asked_for!("DARNER_CAPTURE_REFLECTION_STAGES") {
                    let mut samples = REFLECTIONS.lock().unwrap_or_else(|e| e.into_inner());
                    samples.clear();
                    let marker = folder.join("reflection-stages.request");
                    if let Ok(text) = std::fs::read_to_string(&marker)
                        && std::fs::remove_file(marker).is_ok()
                    {
                        let offsets = text.split_whitespace().map(str::parse::<u32>).collect::<Result<BTreeSet<_>, _>>();
                        match offsets {
                            Ok(offsets) if (1..=48).contains(&offsets.len())
                                && offsets.iter().all(|offset| (1..*count).contains(offset)) => {
                                for offset in offsets {
                                    let target = present + u64::from(offset);
                                    samples.push(ReflectionSample { requested_present: target, present: None, base, roi, recorded: 0 });
                                    tracing::info!(requested_present = target, offset, ?base, ?roi, "Reflection stage capture armed");
                                }
                            }
                            _ => tracing::warn!("Reflection stage capture needs one to 48 nonzero sequence offsets"),
                        }
                    }
                }
            } else {
                tracing::warn!("Ray Reconstruction capture request needs a frame count and an input rectangle");
            }
        }
        let (start, end, size, roi) = (*sequence)?;
        (frame >= start && frame < end && size == base).then_some(Self { frame, base, roi })
    }

    pub(crate) fn reflection_present() -> Option<u64> {
        if !crate::asked_for!("DARNER_CAPTURE_REFLECTION_STAGES") {
            return None;
        }
        let present = crate::queue::presented() + 1;
        let samples = REFLECTIONS.lock().unwrap_or_else(|e| e.into_inner());
        reflection_sample(&samples, present, true).map(|_| present)
    }

    pub(crate) fn reflected_hit_present() -> Option<u64> {
        REFLECTED_HIT_REQUEST.get()?.as_ref()?;
        let frame = crate::queue::presented() + 1;
        REFLECTED_HITS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|sample| sample.frame == frame).then_some(frame)
    }

    pub(crate) fn tlas_capture_window(present: u64) -> bool {
        crate::asked_for!("DARNER_CAPTURE_RR_TLAS")
            && TLAS_WINDOW.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|[first, end]| (first..end).contains(&present))
    }

    pub(crate) fn opaque_hit_records(
        list: &crate::host::HostList, table: u64, arguments: &ID3D12Resource, at: u64, frame: u64,
    ) -> Option<()> {
        use crate::descriptor::{self, View};
        use crate::host::{transition, uav_barrier};

        let mut samples = REFLECTED_HITS.lock().unwrap_or_else(|e| e.into_inner());
        let index = samples.iter().position(|sample| sample.frame == frame)?;
        let sample = samples[index];
        let View::Unordered(owner, _, _) = descriptor::view(table + 160 * 4)? else { return None };
        let View::Unordered(radiance, _, _) = descriptor::view(table + 136 * 4)? else { return None };
        let owner_copy = crate::resource::made_copy(owner as crate::object::This)?;
        let radiance_copy = crate::resource::made_copy(radiance as crate::object::This)?;
        // SAFETY: both textures have live host copies.
        let (desc, radiance_desc) = unsafe { (owner_copy.texture.GetDesc(), radiance_copy.texture.GetDesc()) };
        let grid = [u32::try_from(desc.Width).ok()?, desc.Height];
        if desc.Format != DXGI_FORMAT_R32_UINT || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1
            || radiance_desc.Width != desc.Width || radiance_desc.Height != desc.Height
            || (grid != sample.base && grid != sample.base.map(|pixels| pixels.div_ceil(2)))
        {
            return None;
        }
        let View::Constant(view, 480) = descriptor::view(table + 168 * 4)? else { return None };
        let mut camera = [0; 480];
        if !crate::host::read_into(view as *const u8, &mut camera) {
            return None;
        }
        let camera = crate::streamline::rr::View::of_constants(&camera)?;
        let [x, y, w, h] = sample.roi;
        let scale = |pixel, axis: usize| (u64::from(pixel) * u64::from(grid[axis]) / u64::from(sample.base[axis])) as u32;
        let [left, top] = [scale(x, 0), scale(y, 1)];
        let [width, height] = [scale(x + w, 0) - left, scale(y + h, 1) - top];
        if width == 0 || height == 0 {
            return None;
        }
        let host = crate::host::host()?;
        let inputs = [(128, 3, "opaque-hit-words"), (112, 1, "opaque-hit-companion")];
        let [Some(words), Some(companion)] = inputs.map(|(slot, count, tag)| {
            let view = descriptor::view(table + slot * 4)?;
            let View::Unordered(_, _, Some(words)) = &view else { return None };
            let desc = descriptor::host::uav_desc(words);
            let cells = u64::from(grid[0]) * u64::from(grid[1]);
            if desc.ViewDimension != D3D12_UAV_DIMENSION_BUFFER {
                return None;
            }
            // SAFETY: the view describes a buffer.
            if u64::from(unsafe { desc.Anonymous.Buffer.NumElements }) != cells * u64::from(count) {
                return None;
            }
            let (source, address, bytes) = descriptor::host::buffer_copy(&view)?;
            if bytes != cells * u64::from(count) * 4 {
                return None;
            }
            let row = grid[0] * count * 4;
            let skip = u64::from(top) * u64::from(row) + u64::from(left * count * 4);
            let length = u64::from(height - 1) * u64::from(row) + u64::from(width * count * 4);
            let output = host.read_back_buffer(length)?;
            let capture = RrInputCapture {
                name: format!("reflection-{frame:08}-{tag}"),
                buffer: output,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R32_UINT, Width: width * count, Height: height, Depth: 1, RowPitch: row,
                    },
                },
                ray_stride: None,
            };
            Some((source, address + skip, length, capture))
        }) else { return None };
        let queue = [(16, "opaque-hit-groups"), (24, "opaque-hit-pixels")];
        let [Some(groups), Some(pixels)] = queue.map(|(slot, tag)| {
            let view = descriptor::view(table + slot * 4)?;
            let View::Shader(_, Some(words)) = &view else { return None };
            if words[1] != D3D12_SRV_DIMENSION_BUFFER.0 as u32 || words[6] == 0 {
                return None;
            }
            let (source, address, bytes) = descriptor::host::buffer_copy(&view)?;
            if bytes != u64::from(words[6]) * 4 || bytes > 16 << 20 {
                return None;
            }
            let capture = RrInputCapture::dwords(format!("reflection-{frame:08}-{tag}"), host.read_back_buffer(bytes)?, words[6]);
            Some((source, address, bytes, capture))
        }) else { return None };
        let args_capture = RrInputCapture::dwords(format!("reflection-{frame:08}-opaque-hit-args"), host.read_back_buffer(12)?, 3);
        let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let common = D3D12_RESOURCE_STATE_COMMON;
        let arg_state = D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT;
        let (owner_texture, owner_state) =
            crate::external::host_texture(list, owner as crate::object::This, D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32)?;
        sample.save_named(list, &owner_texture, owner_state, format!("reflection-{frame:08}-opaque-hit-owners"), grid)?;
        for (source, address, length, capture) in [words, companion, groups, pixels] {
            // SAFETY: both buffers cover the copied range and the list is open.
            unsafe {
                crate::barstat::rb(&list.list, &[uav_barrier(&source.buffer), transition(&source.buffer, common, copy)]);
                list.list.CopyBufferRegion(&capture.buffer, 0, &source.buffer, source.offset(address), length);
                crate::barstat::rb(&list.list, &[transition(&source.buffer, copy, common)]);
            }
            list.keep(&source.buffer);
            list.note_rr_input(capture);
        }
        // SAFETY: the single dispatch argument and readback contain three words each.
        unsafe {
            crate::barstat::rb(&list.list, &[transition(arguments, arg_state, copy)]);
            list.list.CopyBufferRegion(&args_capture.buffer, 0, arguments, at, 12);
            crate::barstat::rb(&list.list, &[transition(arguments, copy, arg_state)]);
        }
        list.note_rr_input(args_capture);
        let jitter = [0, 1].map(|axis| camera.jitter[axis] * sample.base[axis] as f32 * [-0.5, 0.5][axis]);
        let forward = [0, 1, 2].map(|axis| -camera.view_to_world[2][axis]);
        tracing::info!(present = frame, ?grid, roi = ?[left, top, width, height], ?jitter, ?forward,
            position = ?camera.position, list = list as *const _ as usize, "Opaque reflected hits captured");
        samples.remove(index);
        Some(())
    }

    pub(crate) fn opaque_ray_queue(list: &crate::host::HostList, table: u64, arguments: &ID3D12Resource, at: u64, frame: u64) -> Option<()> {
        use crate::descriptor::{self, View};
        use crate::host::{transition, uav_barrier};

        let mut samples = REFLECTIONS.lock().unwrap_or_else(|e| e.into_inner());
        let index = reflection_sample(&samples, frame, true)?;
        let sample = &mut samples[index];
        let mask = 1 << 31;
        if sample.recorded & mask != 0 {
            return None;
        }
        let View::Unordered(owner, _, _) = descriptor::view(table + 136 * 4)? else { return None };
        let owner = crate::resource::made_copy(owner as crate::object::This)?;
        // SAFETY: the owner texture has a live host copy.
        let owner = unsafe { owner.texture.GetDesc() };
        let size = [u32::try_from(owner.Width).ok()?, owner.Height];
        let base = sample.base;
        if owner.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || owner.Format != DXGI_FORMAT_R32_UINT
            || (size != base && size != base.map(|n| n.div_ceil(2)))
        {
            return None;
        }
        let view = descriptor::view(table + 16 * 4)?;
        let View::Shader(_, Some(words)) = &view else { return None };
        if words[1] != D3D12_SRV_DIMENSION_BUFFER.0 as u32 || words[6] == 0 {
            return None;
        }
        let (header, address, bytes) = descriptor::host::buffer_copy(&view)?;
        let elements = u64::from(words[6]);
        let stride = bytes / elements;
        if !(4..=16).contains(&stride) || !stride.is_multiple_of(4) || elements * stride != bytes || bytes > 2 << 20 {
            return None;
        }
        let total = bytes + 12;
        let output = crate::host::host()?.read_back_buffer(total)?;
        let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let common = D3D12_RESOURCE_STATE_COMMON;
        let arg_state = D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT;
        // SAFETY: the list is open. The header view and indirect record cover the copied ranges.
        unsafe {
            crate::barstat::rb(&list.list, &[
                uav_barrier(&header.buffer), transition(&header.buffer, common, copy),
                transition(arguments, arg_state, copy),
            ]);
            list.list.CopyBufferRegion(&output, 0, arguments, at, 12);
            list.list.CopyBufferRegion(&output, 12, &header.buffer, header.offset(address), bytes);
            crate::barstat::rb(&list.list, &[
                transition(arguments, copy, arg_state), transition(&header.buffer, copy, common),
            ]);
        }
        sample.claim(frame);
        sample.recorded |= mask;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32_UINT, Width: (total / 4) as u32, Height: 1, Depth: 1, RowPitch: total as u32 },
        };
        list.note_rr_input(RrInputCapture { name: format!("reflection-{frame:08}-opaque-ray-queue"), buffer: output, footprint, ray_stride: Some(stride as usize) });
        Some(())
    }

    pub(crate) fn reflection_stages(list: &crate::host::HostList, hash: &str, table: u64, before: bool, frame: u64) {
        use crate::descriptor::View;

        let tile = [
            ("trace", 64, 26, false, true), ("upsample", 72, 26, true, false),
            ("owners", 32, 42, false, true), ("hit", 8, 34, false, true),
            ("linear-depth", 56, 41, false, true),
        ];
        let spatial = [tile[0], tile[1], tile[2], ("hit", 16, 34, false, true), tile[4]];
        let (first, passes): (usize, &[(&str, u64, i32, bool, bool)]) = match (hash, before) {
            ("b0b1393933688a5a", false) => (0, &tile),
            ("791a92afb55bdaf6", false) => (5, &tile),
            ("4031c6c05fa7ec48", false) => (10, &[("resolve-input", 48, 26, false, false), ("resolve-output", 120, 67, true, false)]),
            ("energy", false) => (29, &[("weighted", 120, 67, true, false)]),
            ("34fb51b8a0312e82", true) => (12, &[("caustics-input", 152, 67, true, false)]),
            ("34fb51b8a0312e82", false) => (13, &[("caustics-output", 152, 67, true, false)]),
            ("63381c3250b287fa", false) => (14, &spatial),
            ("71883e40620a567a", false) => (19, &[("resolve-input", 104, 26, false, false), ("resolve-output", 144, 67, true, false)]),
            ("1069ceb574bc92ca", true) => (21, &[("alpha-resolve-current", 72, 26, false, true), ("alpha-resolve-prior", 56, 67, false, false)]),
            ("1069ceb574bc92ca", false) => (23, &[("alpha-resolve-output", 80, 42, true, false)]),
            ("fd8393c7f4e0e3da", false) => (24, &[("prepass-owners", 136, 42, true, true)]),
            ("11276d0c8bbe180a" | "049459e0c78e0d50", true) => (25, &[("water-hit-prior", 120, 0, true, false)]),
            ("11276d0c8bbe180a" | "049459e0c78e0d50", false) => (26, &[("water-target", 72, 0, false, false), ("water-depth", 24, 0, false, false), ("water-hit", 120, 0, true, false)]),
            _ => return,
        };
        let mut samples = REFLECTIONS.lock().unwrap_or_else(|e| e.into_inner());
        let allow_fallback = !matches!(hash, "34fb51b8a0312e82" | "1069ceb574bc92ca");
        let Some(index) = reflection_sample(&samples, frame, allow_fallback) else { return };
        let sample = &mut samples[index];
        let capture = Self { frame, base: sample.base, roi: sample.roi };
        let read = if matches!(hash, "b0b1393933688a5a" | "791a92afb55bdaf6") {
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
        } else {
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        };
        for (index, &(stage, offset, format, uav, may_be_half_size)) in passes.iter().enumerate() {
            let mask = 1 << (first + index);
            if sample.recorded & mask != 0 {
                continue;
            }
            let Some(view) = crate::descriptor::view(table + offset * 4) else { continue };
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            let (resource, state) = match (view, uav) {
                (View::Shader(resource, _), false) => (resource, read),
                (View::Unordered(resource, _, _), true) => (resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                _ => continue,
            };
            let resource = resource as crate::object::This;
            let Some(copy) = crate::resource::made_copy(resource) else { continue };
            // SAFETY: the title texture has a live host copy.
            let desc = unsafe { copy.texture.GetDesc() };
            let Ok(width) = u32::try_from(desc.Width) else { continue };
            let size = [width, desc.Height];
            let expected_size = size == capture.base || (may_be_half_size && size == capture.base.map(|n| n.div_ceil(2)));
            let packed_colour = format == 67 && desc.Format.0 == 42;
            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || (format != 0 && desc.Format.0 != format && !packed_colour)
                || desc.SampleDesc.Count != 1 || desc.DepthOrArraySize != 1
                || !expected_size
            {
                continue;
            }
            if let Some((texture, state)) = crate::external::host_texture(list, resource, state.0 as u32)
                && capture.save_named(list, &texture, state, format!("reflection-{frame:08}-{hash}-{stage}"), size).is_some()
            {
                sample.claim(frame);
                sample.recorded |= mask;
                let serial = copy.serial;
                tracing::info!(present = frame, hash, stage, serial, ?size, format = desc.Format.0, roi = ?capture.roi, "Reflection stage capture recorded");
            }
        }
    }

    pub(crate) fn alpha(frame: u64, base: [u32; 2]) -> Option<Self> {
        static ROI: OnceLock<Option<[u32; 4]>> = OnceLock::new();
        let roi = (*ROI.get_or_init(|| {
            let text = std::env::var("DARNER_CAPTURE_RR_ALPHA").ok()?;
            let values = text.split_whitespace().map(str::parse::<u32>).collect::<Result<Vec<_>, _>>().ok()?;
            let roi: [u32; 4] = values.try_into().ok()?;
            (roi[2] > 0 && roi[3] > 0 && roi.iter().all(|n| n.is_multiple_of(2))).then_some(roi)
        }))?;
        base.iter().all(|n| n.is_multiple_of(2)).then_some(())?;
        if roi[0].checked_add(roi[2])? > base[0] || roi[1].checked_add(roi[3])? > base[1]
            || !(frame.saturating_sub(1)..=frame + 1).any(super::listed)
        {
            return None;
        }
        Some(Self { frame, base, roi })
    }

    pub(crate) fn save(self, list: &crate::host::HostList, texture: &ID3D12Resource, state: u32, kind: &str, size: [u32; 2]) {
        let _ = self.save_named(list, texture, state, format!("sequence-{:08}-{kind}", self.frame), size);
    }

    fn save_named(self, list: &crate::host::HostList, texture: &ID3D12Resource, state: u32, name: String, size: [u32; 2]) -> Option<()> {
        let host = crate::host::host()?;
        let scale = |position, axis: usize| (u64::from(position) * u64::from(size[axis]) / u64::from(self.base[axis])) as u32;
        let [x, y, width, height] = self.roi;
        let region = D3D12_BOX {
            left: scale(x, 0), top: scale(y, 1), front: 0,
            right: scale(x + width, 0), bottom: scale(y + height, 1), back: 1,
        };
        let state = D3D12_RESOURCE_STATES(state as i32);
        let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: an open list and a live texture in the state prepared for RR.
        let read = unsafe {
            if state != copy {
                crate::barstat::rb(&list.list, &[crate::host::transition(texture, state, copy)]);
            }
            let read = crate::screenshot::read_back_region(&host.device, &list.list, texture, 0, Some(region));
            if state != copy {
                crate::barstat::rb(&list.list, &[crate::host::transition(texture, copy, state)]);
            }
            read
        };
        let (buffer, footprint) = read?;
        list.note_rr_input(RrInputCapture { name, buffer, footprint, ray_stride: None });
        Some(())
    }
}

impl RrInputCapture {
    pub(crate) fn dwords(name: String, buffer: ID3D12Resource, count: u32) -> Self {
        Self {
            name,
            buffer,
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R32_UINT, Width: count, Height: 1, Depth: 1, RowPitch: count * 4,
                },
            },
            ray_stride: None,
        }
    }

    pub(crate) fn save(self) {
        let Some(folder) = folder() else { return };
        let f = self.footprint.Footprint;
        let (pixel_bytes, format) = match f.Format.0 {
            10 => (8, "rgba16f"),
            16 => (8, "rg32f"),
            17..=18 => (8, "rg32bits"),
            26 => (4, "r11g11b10f"),
            34 => (4, "rg16f"),
            41 => (4, "r32f"),
            42 => (4, "r32u"),
            54 => (2, "r16f"),
            28 => (4, "rgba8"),
            39 | 40 => (4, "r32bits"),
            19 | 20 => (8, "rg32bits"),
            67 => (4, "rgb9e5"),
            other => {
                tracing::warn!(format = other, capture = %self.name, "reflection input capture format is unsupported");
                return;
            }
        };
        let bytes_per_row = f.Width as usize * pixel_bytes;
        let pitch = f.RowPitch as usize;
        let height = f.Height as usize;
        let mut data = std::ptr::null_mut();
        let mut raw = Vec::with_capacity(bytes_per_row * height);
        // SAFETY: the list finished. Map the copy's footprint and save only the texture bytes.
        unsafe {
            if self.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
                return;
            }
            let first_row = data.cast::<u8>().add(self.footprint.Offset as usize);
            for y in 0..height {
                raw.extend_from_slice(std::slice::from_raw_parts(first_row.add(y * pitch), bytes_per_row));
            }
            self.buffer.Unmap(0, None);
        }
        let file = folder.join(format!("{}-{}x{}.{}", self.name, f.Width, f.Height, format));
        if let Some(stride) = self.ray_stride {
            if let Some((groups, rays)) = queued_rays(&raw, stride) {
                tracing::info!(capture = %self.name, groups, rays, stride, "Opaque hardware reflection queue");
            } else {
                tracing::warn!(capture = %self.name, "Opaque reflection queue arguments exceed its header table");
            }
        }
        if let Err(error) = std::fs::write(&file, raw) {
            tracing::warn!(%error, file = %file.display(), "RR capture write failed");
        }
    }
}

fn queued_rays(raw: &[u8], stride: usize) -> Option<(u32, u64)> {
    let word = |bytes: &[u8]| u32::from_le_bytes(bytes[..4].try_into().expect("one dword"));
    let (args, headers) = raw.split_at_checked(12)?;
    let groups = word(args);
    let planes = (word(&args[4..]), word(&args[8..]));
    if groups == 0 || planes.0 == 0 || planes.1 == 0 {
        return Some((0, 0));
    }
    if planes != (1, 1) || stride < 4 || groups as usize > headers.len() / stride {
        return None;
    }
    let rays = headers.chunks_exact(stride).take(groups as usize).map(|header| {
        let count = word(header) >> 27;
        u64::from(if count == 0 { 32 } else { count })
    }).sum();
    Some((groups, rays))
}

#[cfg(test)]
mod tests {
    use super::{ReflectionSample, queued_rays, reflection_sample};

    #[test]
    fn assigns_each_physical_present_to_one_request() {
        let mut samples = [100, 101, 105].map(|requested_present| ReflectionSample {
            requested_present, present: None, base: [1920, 1080], roi: [0, 0, 16, 16], recorded: 0,
        });
        assert_eq!(reflection_sample(&samples, 99, true), None);
        assert_eq!(reflection_sample(&samples, 101, true), Some(1));
        samples[1].claim(101);
        assert_eq!(reflection_sample(&samples, 101, true), Some(1));
        assert_eq!(reflection_sample(&samples, 102, false), None);
        assert_eq!(reflection_sample(&samples, 102, true), Some(0));
        samples[0].claim(102);
        assert_eq!(reflection_sample(&samples, 102, false), Some(0));
        assert_eq!(reflection_sample(&samples, 100, true), None);
        assert_eq!(reflection_sample(&samples, 107, true), Some(2));
        assert_eq!(reflection_sample(&samples, 108, true), None);
    }

    #[test]
    fn counts_partial_and_full_groups_in_the_dispatch() {
        let raw: Vec<u8> = [2_u32, 1, 1, (5 << 27) | 101, 0, (17 << 27) | 123]
            .into_iter().flat_map(u32::to_le_bytes).collect();
        assert_eq!(queued_rays(&raw, 4), Some((2, 37)));
        assert_eq!(queued_rays(&raw, 8), None);
    }
}
