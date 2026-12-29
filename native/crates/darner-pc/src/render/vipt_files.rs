// SPDX-License-Identifier: GPL-3.0-or-later
//! Experimental. See NOTICE.md. A private, typed snapshot of file views.
//! A record may name a null, recycled or differently typed slot. Never use
//! its number to index the live application heap. Files alone are read-only
//! in COMMON for their entire lifetime (files_card.rs).
use super::*;

// Slot zero means absent, including when the bounded heap fills.
const CAPACITY: u32 = 65_536;

#[derive(Default)]
struct Changes {
    dirty: HashSet<u32>,
    // While this snapshot is in flight a file is either in Views::keeps
    // or pinned here, even if its slot has since changed more than once.
    frozen: bool,
    profiles: bool,
    retired: Vec<FileTexture>,
}

#[derive(Default)]
pub(super) struct Watchers(std::sync::OnceLock<Mutex<Vec<Weak<Mutex<Changes>>>>>);

impl Watchers {
    // The writer still holds the slot's shard. The reader never locks a
    // shard while holding a watcher. Nothing is allocated until requested.
    pub(super) fn changed(&self, slot: u32, before: &Option<Keep>) {
        let Some(all) = self.0.get() else { return };
        all.lock().unwrap_or_else(|e| e.into_inner()).retain(|w| {
            let Some(changes) = w.upgrade() else {
                return false;
            };
            let mut c = changes.lock().unwrap_or_else(|e| e.into_inner());
            if c.frozen
                && let Some(Keep::File(t)) = before
                && accepts(&t.words, c.profiles)
            {
                c.retired.push(t.clone());
            }
            c.dirty.insert(slot);
            true
        });
    }
}

fn color(w: &[u32; 10]) -> bool {
    w[1] == D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32
        && w[5] != 0
        && matches!(
            DXGI_FORMAT(w[0] as i32),
            DXGI_FORMAT_R8G8B8A8_UNORM
                | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
                | DXGI_FORMAT_B8G8R8A8_UNORM
                | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                | DXGI_FORMAT_BC1_UNORM
                | DXGI_FORMAT_BC1_UNORM_SRGB
                | DXGI_FORMAT_BC2_UNORM
                | DXGI_FORMAT_BC2_UNORM_SRGB
                | DXGI_FORMAT_BC3_UNORM
                | DXGI_FORMAT_BC3_UNORM_SRGB
                | DXGI_FORMAT_BC7_UNORM
                | DXGI_FORMAT_BC7_UNORM_SRGB
        )
}

// Single- and two-channel projected masks are useful as profiles only.
// Cubes, arrays, integers and typeless views must never reach Texture2D.
fn accepts(w: &[u32; 10], profiles: bool) -> bool {
    color(w)
        || (profiles
            && w[1] == D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32
            && w[5] != 0
            && matches!(
                DXGI_FORMAT(w[0] as i32),
                DXGI_FORMAT_R8_UNORM
                    | DXGI_FORMAT_R8G8_UNORM
                    | DXGI_FORMAT_BC4_UNORM
                    | DXGI_FORMAT_BC5_UNORM
            ))
}

pub(in crate::render) struct Images {
    profiles: bool,
    changes: Arc<Mutex<Changes>>,
    heap: Heap,
    indices: Mapped,
    used: HashMap<u32, u32>,
    free: Vec<u32>,
    next: u32,
}

impl Images {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let heap = Heap::new(device, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, CAPACITY, true)?;
        let indices = Mapped::new(device, u64::from(TITLE) * 4)?;
        // SAFETY: this new mapping spans TITLE words. No reader yet.
        unsafe { std::ptr::write_bytes(indices.cpu as *mut u32, 0, TITLE as usize) };
        Ok(Self {
            profiles: false,
            changes: Arc::default(),
            heap,
            indices,
            used: HashMap::new(),
            free: Vec::new(),
            next: 1,
        })
    }

    #[cfg(test)]
    pub(in crate::render) fn synthetic(device: &ID3D12Device, slot: u32, texture: &ID3D12Resource) -> Self {
        let mut images = Self::new(device).unwrap();
        let mut words = [0u32; 10];
        (words[0], words[1], words[2], words[5]) = (28, 4, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 1);
        images.set(device, slot, Some((texture, &words)));
        images
    }

    pub(in crate::render) fn watch(views: &Views) -> Result<Self, String> {
        Self::watch_for(views, false)
    }

    pub(in crate::render) fn watch_profiles(views: &Views) -> Result<Self, String> {
        Self::watch_for(views, true)
    }

    fn watch_for(views: &Views, profiles: bool) -> Result<Self, String> {
        let mut images = Self::new(&views.device)?;
        images.profiles = profiles;
        images
            .changes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .profiles = profiles;
        views
            .captured_files
            .0
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::downgrade(&images.changes));
        // Register before the initial walk. Any changes during it will
        // also be picked up by freeze, just before the first dispatch.
        for shard in &views.keeps {
            let files: Vec<_> = shard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter_map(|(&s, k)| match k {
                    Keep::File(t) if accepts(&t.words, profiles) => Some((s, t.clone())),
                    _ => None,
                })
                .collect();
            for (s, t) in files {
                images.set(&views.device, s, Some((t.resource(), &t.words)));
            }
        }
        Ok(images)
    }

    fn set(&mut self, device: &ID3D12Device, slot: u32, file: Option<(&ID3D12Resource, &[u32; 10])>) {
        if slot == 0 || slot >= TITLE {
            return;
        }
        let Some((resource, words)) = file.filter(|(_, w)| accepts(w, self.profiles)) else {
            if let Some(i) = self.used.remove(&slot) {
                self.indices.put(slot, 0);
                self.free.push(i);
            }
            return;
        };
        let i = if let Some(i) = self.used.get(&slot) {
            *i
        } else {
            let Some(i) = self.free.pop().or_else(|| {
                if self.next >= CAPACITY {
                    return None;
                }
                self.next += 1;
                Some(self.next - 1)
            }) else {
                return;
            };
            self.used.insert(slot, i);
            i
        };
        let view = as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(words);
        // SAFETY: identical to the validated file SRV. This heap has no
        // pending reader; only indices assigned here are reachable.
        unsafe { device.CreateShaderResourceView(resource, Some(&view), self.heap.at(i)) };
        self.indices.put(slot, i);
    }

    pub(in crate::render) fn freeze(&mut self, views: &Views) {
        let dirty = {
            let mut c = self.changes.lock().unwrap_or_else(|e| e.into_inner());
            debug_assert!(!c.frozen);
            c.frozen = true;
            std::mem::take(&mut c.dirty)
        };
        for s in dirty {
            let shard = views.keeps[s as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner());
            let file = match shard.get(&s) {
                Some(Keep::File(t)) => Some((t.resource(), &t.words)),
                _ => None,
            };
            self.set(&views.device, s, file);
        }
    }

    pub(in crate::render) fn bind(&self, list: &ID3D12GraphicsCommandList7) {
        // SAFETY: the capture kernel binds t1 and the private SRV table
        // at parameters 3 and 4. Both are pinned by the producer's hold.
        unsafe {
            list.SetDescriptorHeaps(&[Some(self.heap.heap.clone())]);
            list.SetComputeRootShaderResourceView(3, self.indices.va);
            list.SetComputeRootDescriptorTable(4, self.heap.card(0));
        }
    }

    pub(in crate::render) fn completed(&self) {
        let retired = {
            let mut c = self.changes.lock().unwrap_or_else(|e| e.into_inner());
            c.frozen = false;
            std::mem::take(&mut c.retired)
        };
        drop(retired);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{
        files_tiles::{self as tiles, tests as painted},
        testgpu::Gpu,
    };

    #[test]
    fn only_typed_color_views_can_enter_the_heap() {
        let mut words = [0; 10];
        (words[0], words[1], words[5]) = (28, 4, u32::MAX);
        assert!(color(&words));
        let mut mask = words;
        mask[0] = DXGI_FORMAT_BC4_UNORM.0 as u32;
        assert!(accepts(&mask, true) && !accepts(&mask, false));
        mask[1] = D3D12_SRV_DIMENSION_TEXTURECUBE.0 as u32;
        assert!(!accepts(&mask, true));
        for (i, value) in [
            (0, 27),
            (0, 30),
            (0, 83),
            (1, 1),
            (1, 2),
            (1, 5),
            (1, 9),
            (5, 0),
        ] {
            let mut other = words;
            other[i] = value;
            assert!(!color(&other));
        }
    }

    #[test]
    fn a_replaced_file_stays_alive_for_the_snapshot_and_then_disappears() {
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let files = Files::new(device).unwrap();
        let v = Views::new(
            device,
            Arc::new(Space::new(device).unwrap()),
            Arc::new(Textures::new(device).unwrap()),
            Arc::new(Mapped::new(device, WORDS + 65536).unwrap()),
            files.clone(),
        )
        .unwrap();
        let key = painted::described(3, 256, 256, 1, 9, 28);
        let layout = tiles::layout(&key).unwrap();
        let (bytes, _) = painted::painted(&layout, 9);
        let record = |at: u64| {
            let mut desc = [0; 16];
            (desc[0], desc[1], desc[2], desc[5]) = (28, 4, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, u32::MAX);
            (desc[10], desc[11]) = (at as u32, (at >> 32) as u32);
            Says::Placed {
                unordered: false,
                resource: key,
                desc,
            }
        };
        let file = record(bytes.as_ptr() as u64);
        v.describe(50, &file);
        files.settle();
        assert!(v.captured_files.0.get().is_none());
        let mut images = Images::watch(&v).unwrap();
        images.freeze(&v);
        let index = images.used[&50];
        assert!((1..CAPACITY).contains(&index));
        v.describe(50, &record(0));
        for _ in 0..=FRAMES {
            v.frame()
        }
        assert_eq!(images.used[&50], index);
        assert_eq!(images.changes.lock().unwrap().retired.len(), 1);
        images.completed();
        assert!(images.changes.lock().unwrap().retired.is_empty());
        images.freeze(&v);
        assert!(!images.used.contains_key(&50));
        assert_eq!(gpu.read_buffer(&images.indices.resource, 50 * 4, 4), [0; 4]);
        images.completed();
        v.describe(51, &file);
        files.settle();
        images.freeze(&v);
        assert_eq!(images.used[&51], index);
        images.completed();
        assert!(gpu.complaints().is_empty());
    }
}
