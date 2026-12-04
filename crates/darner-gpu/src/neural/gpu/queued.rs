//! The gameplay and presentation queues share only private snapshots.
//! Copy the frame's scene and HUD on the gameplay queue; then run NGX
//! on a compute queue and draw on the swap chain's queue. Each queue waits
//! only for its input. The main queue can start the next gameplay frame.

use std::sync::Arc;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use super::{COLOUR, COMMON, COPY_DST, COPY_SRC, Model, Pass, Scene};
use crate::host::{Host, HostList};

pub(crate) const SLOT_COUNT: usize = 3;

#[derive(Default)]
pub(crate) struct Queued {
    fences: Option<Fences>,
    slots: [Option<Slot>; SLOT_COUNT],
    submitted: u64,
    failed: bool,
}

struct Fences {
    copied: ID3D12Fence,
    drawn: ID3D12Fence,
    compute: Compute,
}

struct Compute {
    queue: ID3D12CommandQueue,
    evaluated: ID3D12Fence,
}

impl Compute {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        // SAFETY: plain creation on the host device.
        unsafe {
            Ok(Self {
                queue: device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    ..Default::default()
                })?,
                evaluated: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
            })
        }
    }
}

struct ComputeList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    model: Option<Arc<Model>>,
}

impl ComputeList {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        // SAFETY: plain creation on the host device.
        unsafe {
            let ty = D3D12_COMMAND_LIST_TYPE_COMPUTE;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(ty)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, ty, &allocator, None)?;
            list.Close()?;
            Ok(Self { allocator, list, model: None })
        }
    }

    fn record(
        &mut self, host: &Host, pass: &mut Pass, scene: Scene<'_>,
    ) -> windows::core::Result<Option<ID3D12Resource>> {
        // SAFETY: the slot's previous compute and display are complete.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
        }
        self.model = None;
        let output = pass.record_on(host, &self.list, scene, &mut self.model);
        // SAFETY: this slot owns the open list.
        unsafe { self.list.Close()? };
        Ok(output)
    }
}

struct Plane {
    texture: ID3D12Resource,
    desc: D3D12_RESOURCE_DESC,
}

impl Plane {
    fn new(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, format: DXGI_FORMAT) -> Result<Self, String> {
        let width = u32::try_from(desc.Width).map_err(|err| err.to_string())?;
        let texture = super::make_texture(device, [width, desc.Height], format, D3D12_RESOURCE_FLAG_NONE, COMMON)?;
        // SAFETY: a plain query of the snapshot.
        let desc = unsafe { texture.GetDesc() };
        Ok(Self { texture, desc })
    }

    fn matches(&self, desc: &D3D12_RESOURCE_DESC, format: DXGI_FORMAT) -> bool {
        (self.desc.Width, self.desc.Height, self.desc.Format) == (desc.Width, desc.Height, format)
    }

    fn copy_from(&self, capture: &HostList, source: &ID3D12Resource, state: D3D12_RESOURCE_STATES) {
        capture.keep(source);
        let list = &capture.list;
        // SAFETY: the main queue reads its own scene. The snapshot's previous
        // display has finished and the copy leaves both resources in their
        // incoming states. Copy only subresource 0, as the compositor reads.
        unsafe {
            super::move_to(list, source, state, COPY_SRC);
            super::move_to(list, &self.texture, COMMON, COPY_DST);
            list.CopyTextureRegion(&super::super::sub(&self.texture), 0, 0, 0, &super::super::sub(source), None);
            super::move_to(list, &self.texture, COPY_DST, COMMON);
            super::move_to(list, source, COPY_SRC, state);
        }
    }
}

struct Slot {
    scene: Plane,
    overlay: Option<Plane>,
    snapshot: HostList,
    display: HostList,
    compute: ComputeList,
    drawn: u64,
}

impl Queued {
    fn prepare_slot(
        &mut self,
        host: &Host,
        scene: &D3D12_RESOURCE_DESC,
        overlay: Option<(D3D12_RESOURCE_DESC, DXGI_FORMAT)>,
    ) -> Result<usize, String> {
        if self.fences.is_none() {
            let compute = Compute::new(&host.device).map_err(|err| err.to_string())?;
            // SAFETY: plain creation on the host device.
            let fences: windows::core::Result<Fences> = unsafe {
                (|| Ok(Fences {
                    copied: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                    drawn: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                    compute,
                }))()
            };
            self.fences = Some(fences.map_err(|err| err.to_string())?);
            tracing::info!("neural rendering: separate compute and display queues");
        }
        let index = (self.submitted % SLOT_COUNT as u64) as usize;
        let fences = self.fences.as_ref().ok_or("no neural queue fences")?;
        if let Some(slot) = &self.slots[index] {
            // Reuse is bounded. Only the reuse of a busy slot can block the CPU.
            wait(&fences.drawn, slot.drawn);
        }
        let matches = self.slots[index].as_ref().is_some_and(|slot| {
            slot.scene.matches(scene, COLOUR)
                && match (&slot.overlay, overlay) {
                    (Some(hud), Some((desc, format))) => hud.matches(&desc, format),
                    (None, None) => true,
                    _ => false,
                }
        });
        if !matches {
            let scene = Plane::new(&host.device, scene, COLOUR)?;
            let overlay = overlay.map(|(desc, format)| Plane::new(&host.device, &desc, format)).transpose()?;
            let snapshot = host.new_list().map_err(|err| err.to_string())?;
            snapshot.close();
            let display = host.new_list().map_err(|err| err.to_string())?;
            display.close();
            let compute = ComputeList::new(&host.device).map_err(|err| err.to_string())?;
            self.slots[index] = Some(Slot { scene, overlay, snapshot, display, compute, drawn: 0 });
        }
        Ok(index)
    }

    pub(crate) fn prepare(
        &mut self,
        host: &Host,
        scene: Scene<'_>,
        overlay: Option<(&ID3D12Resource, D3D12_RESOURCE_STATES, DXGI_FORMAT)>,
    ) -> Option<usize> {
        if self.failed || !scene.gameplay || !super::super::asked() || !scene.supported() {
            return None;
        }
        let hud = overlay.map(|(resource, _, format)| {
            // SAFETY: the compositor already validated this live texture.
            (unsafe { resource.GetDesc() }, format)
        });
        match self.prepare_slot(host, scene.desc, hud) {
            Ok(index) => Some(index),
            Err(error) => {
                self.failed = true;
                tracing::warn!(%error, "neural rendering: could not prepare the separate queue; using the main queue");
                None
            }
        }
    }

    pub(crate) fn recording(&mut self, index: usize) -> Option<Recording<'_>> {
        Some(Recording {
            index,
            fences: self.fences.as_ref()?,
            submitted: &mut self.submitted,
            slot: self.slots[index].as_mut()?,
            run_compute: false,
        })
    }

    pub(crate) fn drain(&self) {
        if let Some(fences) = &self.fences {
            wait(&fences.drawn, self.submitted);
        }
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.drain();
    }
}

pub(crate) struct Recording<'a> {
    pub(crate) index: usize,
    fences: &'a Fences,
    submitted: &'a mut u64,
    slot: &'a mut Slot,
    run_compute: bool,
}

impl Recording<'_> {
    pub(crate) fn record_compute(
        &mut self, host: &Host, pass: &mut Pass, scene: Scene<'_>,
    ) -> Option<ID3D12Resource> {
        match self.slot.compute.record(host, pass, scene) {
            Ok(texture) => {
                self.run_compute = pass.available();
                texture
            }
            Err(error) => {
                pass.disable();
                tracing::warn!(%error, "neural rendering: could not record compute; showing the title frame");
                None
            }
        }
    }

    pub(crate) fn display(&self) -> &HostList {
        &self.slot.display
    }

    pub(crate) fn scene(&self) -> (&ID3D12Resource, D3D12_RESOURCE_DESC) {
        (&self.slot.scene.texture, self.slot.scene.desc)
    }

    pub(crate) fn overlay(&self) -> Option<(&ID3D12Resource, D3D12_RESOURCE_STATES, DXGI_FORMAT)> {
        let hud = self.slot.overlay.as_ref()?;
        Some((&hud.texture, COMMON, hud.desc.Format))
    }

    pub(crate) fn snapshot(
        &self,
        scene: (&ID3D12Resource, D3D12_RESOURCE_STATES),
        overlay: Option<(&ID3D12Resource, D3D12_RESOURCE_STATES, DXGI_FORMAT)>,
    ) -> &HostList {
        let capture = &self.slot.snapshot;
        capture.reset();
        self.slot.scene.copy_from(capture, scene.0, scene.1);
        if let (Some(hud), Some((source, state, _))) = (&self.slot.overlay, overlay) {
            hud.copy_from(capture, source, state);
        }
        capture
    }

    pub(crate) fn submit(self, host: &Host, queue: &ID3D12CommandQueue, read_now: bool) -> u64 {
        let value = *self.submitted + 1;
        self.slot.snapshot.close();
        let flown = host.execute_own(&self.slot.snapshot);
        // SAFETY: all lists are closed. The lists and the textures
        // they use stay alive in this slot until the display signals `drawn`.
        let result: windows::core::Result<()> = unsafe {
            (|| {
                host.queue().Signal(&self.fences.copied, value)?;
                if self.run_compute {
                    let compute = &self.fences.compute;
                    compute.queue.Wait(&self.fences.copied, value)?;
                    // One NGX feature, one output texture. The preceding
                    // compositor must finish reading it before the next write.
                    compute.queue.Wait(&self.fences.drawn, value - 1)?;
                    compute.queue.ExecuteCommandLists(&[Some(self.slot.compute.list.cast::<ID3D12CommandList>()?)]);
                    compute.queue.Signal(&compute.evaluated, value)?;
                    queue.Wait(&compute.evaluated, value)?;
                } else {
                    queue.Wait(&self.fences.copied, value)?;
                }
                queue.ExecuteCommandLists(&[Some(self.slot.display.list.cast::<ID3D12CommandList>()?)]);
                queue.Signal(&self.fences.drawn, value)
            })()
        };
        if let Err(err) = result {
            crate::host::fail(format_args!("could not submit the neural display lists: {err}"));
        }
        self.slot.drawn = value;
        *self.submitted = value;
        if read_now {
            wait(&self.fences.drawn, value);
        }
        flown
    }
}

fn wait(fence: &ID3D12Fence, value: u64) {
    // SAFETY: on a live fence, a null event means wait synchronously.
    unsafe {
        if fence.GetCompletedValue() < value
            && let Err(err) = fence.SetEventOnCompletion(value, HANDLE::default())
        {
            crate::host::fail(format_args!("could not wait for the neural display lists: {err}"));
        }
    }
}
