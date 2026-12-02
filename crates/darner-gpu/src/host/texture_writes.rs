//! Publish copied mip ownership after this list's prelude is planned, so an
//! upload preceding a copy in the same list still reads its CPU-authored data.
use super::*;
use crate::texture::writes::{Pending, Ticket};

impl HostList {
    pub(crate) fn note_texture_copy(&self, copy: std::sync::Arc<crate::resource::HostTexture>, ticket: Ticket) {
        let mut deferred = self.deferred();
        if deferred.texture_writes.last_mut().is_some_and(|last| last.join(&copy, ticket)) { return; }
        deferred.texture_writes.push(Pending { copy, ticket });
    }

    pub(super) fn publish_texture_copies(&self) {
        if !crate::texture::writes::on() { return; }
        for pending in &self.deferred().texture_writes { pending.copy.gpu_written.submit(pending.ticket); }
    }
}
