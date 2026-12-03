//! Ownership of alternate mesh pipelines and their prefix buffers. The title
//! can release a pipeline before submitting its list; native PSOs, root and
//! command signatures remain owned until the recording is reset. Prefix output
//! uses the existing scratch retirement, after close returns it to COMMON.
//! Kept out of host.rs to stay within the repository's text-file size limit.
use super::*;

impl HostList {
    /// Retain an alternate pipeline without changing the current meter label.
    /// A title can release its pipeline before this list is submitted; optional
    /// fused PSOs need the same ownership as the ordinary one.
    pub(crate) fn keep_pipeline(&self, pso: &ID3D12PipelineState, root: &ID3D12RootSignature) -> bool {
        let mut deferred = self.deferred();
        if !deferred.bound.insert(pso.as_raw() as usize) { return false; }
        deferred.kept.push(pso.clone().into());
        if deferred.bound.insert(root.as_raw() as usize) { deferred.kept.push(root.clone().into()); }
        true
    }

    pub(crate) fn keep_command_signature(&self, signature: &ID3D12CommandSignature) {
        let mut deferred = self.deferred();
        if deferred.bound.insert(signature.as_raw() as usize) { deferred.kept.push(signature.clone().into()); }
    }

    pub(crate) fn fusion_prefix(&self, buffer: &ID3D12Resource) {
        self.deferred().fusion_prefixes.push(buffer.clone());
    }

    pub(super) fn fusion_prefixes_common(&self) {
        let prefixes = std::mem::take(&mut self.deferred().fusion_prefixes);
        if !prefixes.is_empty() {
            let barriers: Vec<_> = prefixes.iter().map(|b| transition(b,
                crate::indirect::fusion::prefix_state(), D3D12_RESOURCE_STATE_COMMON)).collect();
            // SAFETY: list-owned prefix tables are no longer read after close;
            // copy_scratch retains them through completion before pool return.
            unsafe { crate::barstat::rb(&self.list, &barriers) };
        }
    }
}
