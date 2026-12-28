//! What the card brings back for the title's processor, by a queue of its own (`docs/PC_RENDER.md`, "The title's processor reads some textures").
//!
//! The title's memory lies behind the bus, and a queue that copies there does nothing else until the last byte is over. So the graphics queue copies the
//! rows into memory of the card's ([`Room`]), which is quick, and goes on; from there a queue for copies takes them over the bus meanwhile.
//! Nobody is told that a batch is through before its rows are there ([`super::submit`]), so whoever reads them waits for the same as before.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::d3d::err;

/// Whether rows go this way: where the processor cannot write the card's memory in place (`copies`), as it was only measured there.
/// `DARNER_PC_RENDER_ROWS_BY_QUEUE=1` has it everywhere, `0` nowhere.
pub(super) fn wanted(copies: bool) -> bool {
    said(std::env::var("DARNER_PC_RENDER_ROWS_BY_QUEUE").ok().as_deref()).unwrap_or(copies)
}

fn said(what: Option<&str>) -> Option<bool> {
    match what.map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

/// Memory of the card where rows wait.
pub(crate) struct Room {
    pub(crate) buffer: ID3D12Resource,
    bytes: u64,
}

/// Bytes that go from there into the title's memory when the list that put them there has run.
pub(crate) struct Row {
    /// `None`: that list copied them there itself, for want of a room. Then it must not run before older ones for the same place are over
    /// ([`Back::older`]).
    pub(crate) room: Option<Arc<Room>>,
    pub(crate) from: u64,
    pub(crate) to: ID3D12Resource,
    pub(crate) at: u64,
    pub(crate) bytes: u64,
}

/// All such memory. Who has rows in a piece holds it, and it serves the next one when nobody does.
#[derive(Default)]
pub(crate) struct Rooms(Mutex<Vec<Arc<Room>>>);

impl Rooms {
    /// No more pieces than this: a frame needs one, and few frames are on their way at once.
    const MOST: usize = 5;
    /// They come in multiples of this.
    const STEP: u64 = 1 << 20;

    /// `None`: all are in use, or the card has no memory, or is `full`: no more is made then, and those that are too small go back all the same. (The rows
    /// go the straight way then.)
    pub(crate) fn take(&self, device: &ID3D12Device, bytes: u64, full: bool) -> Option<Arc<Room>> {
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // (Others get one only here, under this lock.)
        let idle = |r: &Arc<Room>| Arc::strong_count(r) == 1;
        if let Some(r) = all.iter().find(|r| idle(r) && r.bytes >= bytes) {
            return Some(r.clone());
        }
        // Those are too small.
        all.retain(|r| !idle(r));
        if full || all.len() >= Self::MOST {
            return None;
        }
        let bytes = bytes.next_multiple_of(Self::STEP);
        let r = Arc::new(Room { buffer: buffer(device, bytes).ok()?, bytes });
        all.push(r.clone());
        Some(r)
    }

    #[cfg(test)]
    pub(super) fn first(&self) -> ID3D12Resource {
        self.0.lock().unwrap()[0].buffer.clone()
    }

    /// For the log: how many pieces, and their bytes.
    pub(crate) fn there(&self) -> (usize, u64) {
        let all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        (all.len(), all.iter().map(|r| r.bytes).sum())
    }
}

fn buffer(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut b: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut b) }.map_err(err("memory for rows"))?;
    b.ok_or_else(|| "memory for rows: none".into())
}

struct List {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
}

#[derive(Default)]
struct Under {
    value: u64,
    sent: VecDeque<(u64, List, Vec<Row>)>,
    lists: Vec<List>,
}

/// The queue that takes them.
pub(crate) struct Back {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    /// How far the lists are that put rows into rooms, and how far we are.
    ready: ID3D12Fence,
    pub(crate) done: ID3D12Fence,
    under: Mutex<Under>,
}

impl Back {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Back, String> {
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
        // SAFETY: plain creations.
        unsafe {
            let fence = || device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a fence for rows"));
            Ok(Back {
                device: device.clone(),
                queue: device.CreateCommandQueue(&desc).map_err(err("a queue for rows"))?,
                ready: fence()?,
                done: fence()?,
                under: Mutex::default(),
            })
        }
    }

    /// `queue` was given the list that fills the rooms: the rows go on when it has run. `mapped` lets our queue wait for memory behind addresses.
    /// Gives the value [`Self::done`] has when they are there.
    pub(crate) fn goes(&self, queue: &ID3D12CommandQueue, rows: Vec<Row>, mapped: impl FnOnce(&ID3D12CommandQueue) -> Result<(), String>) -> Result<u64, String> {
        let mut u = self.under.lock().unwrap_or_else(|e| e.into_inner());
        self.land_in(&mut u);
        let l = u.lists.pop().map_or_else(|| self.list(), Ok)?;
        let value = u.value + 1;
        // SAFETY: a list the card is through with; places inside rooms and buffers that live until the card is through.
        unsafe {
            l.allocator.Reset().map_err(err("memory for a list of rows"))?;
            l.list.Reset(&l.allocator, None).map_err(err("a list of rows"))?;
            for (r, room) in rows.iter().filter_map(|r| Some((r, r.room.as_ref()?))) {
                l.list.CopyBufferRegion(&r.to, r.at, &room.buffer, r.from, r.bytes);
            }
            l.list.Close().map_err(err("a list of rows"))?;
            mapped(&self.queue)?;
            queue.Signal(&self.ready, value).map_err(err("a signal for rows"))?;
            self.queue.Wait(&self.ready, value).map_err(err("a wait for rows"))?;
            self.queue.ExecuteCommandLists(&[Some(l.list.cast().map_err(err("a list of rows"))?)]);
            self.queue.Signal(&self.done, value).map_err(err("a signal behind rows"))?;
        }
        u.value = value;
        u.sent.push_back((value, l, rows));
        Ok(value)
    }

    /// What [`Self::done`] has to come to before a list of a queue may write to these places itself. `None`: nothing for them is under way.
    pub(crate) fn older(&self, straight: &[Row]) -> Option<u64> {
        if straight.is_empty() {
            return None;
        }
        let mut u = self.under.lock().unwrap_or_else(|e| e.into_inner());
        self.land_in(&mut u);
        let meets = |a: &Row, b: &Row| a.to == b.to && a.at < b.at + b.bytes && b.at < a.at + a.bytes;
        u.sent.iter().rev().find(|(_, _, rows)| rows.iter().any(|r| straight.iter().any(|s| meets(r, s)))).map(|s| s.0)
    }

    /// What is sent from now on waits until `gate` is at one.
    ///
    /// # Safety
    /// The fence lives until then.
    #[cfg(test)]
    pub(super) unsafe fn hold(&self, gate: &ID3D12Fence) {
        // SAFETY: the caller's.
        unsafe { self.queue.Wait(gate, 1) }.unwrap();
    }

    #[cfg(test)]
    pub(super) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    fn list(&self) -> Result<List, String> {
        // SAFETY: plain creations. (Closed, as one that comes back is.)
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).map_err(err("memory for a list of rows"))?;
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None).map_err(err("a list of rows"))?;
            list.Close().map_err(err("a list of rows"))?;
            Ok(List { allocator, list })
        }
    }

    /// Lets go of the rooms whose rows are over. How far we are.
    pub(crate) fn land(&self) -> u64 {
        self.land_in(&mut self.under.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn land_in(&self, u: &mut Under) -> u64 {
        // SAFETY: a plain query. (A card that is gone says it is through with everything.)
        let done = unsafe { self.done.GetCompletedValue() };
        while u.sent.front().is_some_and(|s| s.0 <= done)
            && let Some((_, list, _rows)) = u.sent.pop_front()
        {
            u.lists.push(list);
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::said;

    #[test]
    fn rows_go_by_the_queue_only_without_resizable_bar_unless_somebody_says_so() {
        for copies in [false, true] {
            assert_eq!([None, Some("1"), Some(" 0 "), Some("x")].map(|w| said(w).unwrap_or(copies)), [copies, true, false, copies]);
        }
    }
}
