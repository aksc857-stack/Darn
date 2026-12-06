use super::*;

pub(crate) struct RrInputCapture {
    name: String,
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

#[derive(Clone, Copy)]
pub(crate) struct RrSequence {
    frame: u64,
    base: [u32; 2],
    pub(crate) roi: [u32; 4],
}

impl RrSequence {
    pub(crate) fn enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| crate::switch::on("DARNER_CAPTURE_RR_SEQUENCE"))
    }

    pub(crate) fn next(frame: u64, base: [u32; 2]) -> Option<Self> {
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
            } else {
                tracing::warn!("Ray Reconstruction capture request needs a frame count and an input rectangle");
            }
        }
        let (start, end, size, roi) = (*sequence)?;
        (frame >= start && frame < end && size == base).then_some(Self { frame, base, roi })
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
        let Some(host) = crate::host::host() else { return };
        let scale = |position, axis: usize| (u64::from(position) * u64::from(size[axis]) / u64::from(self.base[axis])) as u32;
        let [x, y, width, height] = self.roi;
        let region = D3D12_BOX {
            left: scale(x, 0), top: scale(y, 1), front: 0,
            right: scale(x + width, 0), bottom: scale(y + height, 1), back: 1,
        };
        let name = format!("sequence-{:08}-{kind}", self.frame);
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
        if let Some((buffer, footprint)) = read {
            list.note_rr_input(RrInputCapture { name, buffer, footprint });
        }
    }
}

impl RrInputCapture {
    pub(crate) fn save(self) {
        let Some(folder) = folder() else { return };
        let f = self.footprint.Footprint;
        let (pixel_bytes, format) = match f.Format.0 {
            10 => (8, "rgba16f"),
            17..=18 => (8, "rg32bits"),
            26 => (4, "r11g11b10f"),
            34 => (4, "rg16f"),
            41 => (4, "r32f"),
            42 => (4, "r32u"),
            54 => (2, "r16f"),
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
        if let Err(error) = std::fs::write(&file, raw) {
            tracing::warn!(%error, file = %file.display(), "RR capture write failed");
        }
    }
}
