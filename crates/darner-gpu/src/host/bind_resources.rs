//! Read-only resource lookup for the opt-in prepared-binding report. Bounds
//! come from the existing scratch allocator; no resource is created, mapped,
//! refreshed, made resident or submitted by this lookup.
use super::*;

impl HostList {
    pub(crate) fn binding_profile_scratch(&self, gpu: u64) -> Option<ID3D12Resource> {
        for scratch in [&self.scratch, &self.shared_scratch] {
            let scratch = scratch.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((chunk, _)) = scratch.chunks.iter()
                .find(|(chunk, size)| gpu.checked_sub(chunk.gpu).is_some_and(|at| at < *size))
            { return Some(chunk.buffer.clone()); }
        }
        None
    }
}
