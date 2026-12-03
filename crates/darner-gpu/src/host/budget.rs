//! Indirect-work accounting and its existing confirmed-completion readback.
//! Kept beside the host so opt-in fusion observations can extend every reset,
//! copy and collection path together without exceeding host.rs's policy limit.
use super::*;

impl HostList {
    /// The resource and host address of the list's indirect-work budget,
    /// zeroed at each submission of the list from the first use after a reset on.
    pub(crate) fn budget(&self) -> Option<(&ID3D12Resource, u64)> {
        // (`DARNER_BUDGET_PACK=1`: a slot of a shared buffer; memory stack by skornuta,
        // skornuta/victory-memory-stack 57fb136, GPL-3.0.)
        let budget = self.budget.get_or_init(Budget::new).as_ref()?;
        let (buffer, offset) = budget.place();
        let data = budget.data();
        let card = self.card_budget.get_or_init(|| self.make_card_budget()).as_ref();
        if let Some(card) = card {
            // The clamp's notes are written through it (`crate::indirect`): a
            // use, for the card ledger's list of the largest. The list keeps it
            // while it is alive, so nothing else would tell that frame.
            crate::cardledger::touch(card);
        }
        let mut deferred = self.deferred();
        if !deferred.budget_zeroed {
            deferred.budget_zeroed = true;
            let at = data;
            // SAFETY: the list's own mapped words, written before it runs.
            // The words after the budget hold what the clamp noted about the
            // list's last run (mesh dispatches: the largest group count
            // asked for, the groups asked in all; the records refused, the
            // largest cost; with the card's copy, as
            // the list's end copied them here): taken, then zeroed.
            let notes = Box::new(move || unsafe {
                let words = at as *mut u32;
                let (largest, all) = (words.add(1).read_volatile(), words.add(2).read_volatile());
                MESH_GROUPS[0].fetch_max(u64::from(largest), Ordering::Relaxed);
                MESH_GROUPS[1].fetch_add(u64::from(all), Ordering::Relaxed);
                let (refused, biggest) = (words.add(3).read_volatile(), words.add(4).read_volatile());
                BUDGET_NOTES[0].fetch_add(u64::from(refused), Ordering::Relaxed);
                BUDGET_NOTES[1].fetch_max(u64::from(biggest), Ordering::Relaxed);
                crate::indirect::fusion::probe::collect(words);
                for k in 0..crate::indirect::fusion::probe::budget_words() {
                    words.add(k).write_volatile(0);
                }
            });
            deferred.copies.push(Step::Host(notes, (0, 0)));
            drop(deferred);
            if let Some(card) = card {
                self.zero_card_budget(card);
            }
        }
        // SAFETY: a live buffer; a packed budget lies `offset` into its own.
        let (resource, gpu) = unsafe {
            card.map_or_else(
                || (buffer, buffer.GetGPUVirtualAddress() + offset),
                |card| (card, card.GetGPUVirtualAddress()),
            )
        };
        Some((resource, gpu))
    }

    /// The budget's words in the card's own memory ([`card_budget`]), if
    /// the list can zero them itself (`WriteBufferImmediate`).
    fn make_card_budget(&self) -> Option<ID3D12Resource> {
        if !card_budget() {
            return None;
        }
        self.list.cast::<ID3D12GraphicsCommandList2>().ok()?;
        let buffer = uav_pool::take_uav(host()?, uav_pool::CARD_BUDGET_BYTES)?;
        name(&buffer, || "indirect budget".to_owned());
        crate::cardledger::retag(&buffer, crate::cardledger::Kind::Indirect);
        crate::cardledger::asked(&buffer, crate::indirect::fusion::probe::budget_words() as u64 * 4);
        Some(buffer)
    }

    /// Records, before the list's first clamp, the zeroing of the card's
    /// copy of the budget: common, written as a copy, then left for
    /// unordered access until the list closes ([`HostList::card_budget_out`]).
    fn zero_card_budget(&self, card: &ID3D12Resource) {
        let Ok(list2) = self.list.cast::<ID3D12GraphicsCommandList2>() else {
            return;
        };
        // SAFETY: a live buffer.
        let at = unsafe { card.GetGPUVirtualAddress() };
        let zeros: [_; crate::indirect::fusion::probe::START + crate::indirect::fusion::probe::COUNT] =
            std::array::from_fn(|i| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: at + i as u64 * 4,
            Value: 0,
        });
        // SAFETY: an open list; the buffer is the list's own and in the
        // common state at the start of every recording.
        unsafe {
            crate::barstat::rb(&self.list, &[transition(
                card,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list2.WriteBufferImmediate(crate::indirect::fusion::probe::budget_words() as u32, zeros.as_ptr(), None);
            crate::barstat::rb(&self.list, &[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }

    /// Before the list closes, if this recording charged the card's copy
    /// of the budget: its notes on mesh records go to the mapped words
    /// (read at the next submission), and it goes back to common.
    pub(super) fn card_budget_out(&self) {
        if !self.deferred().budget_zeroed || close_lean() >= 1 {
            return;
        }
        let (Some(Some(card)), Some(Some(budget))) =
            (self.card_budget.get(), self.budget.get())
        else {
            return;
        };
        let (mapped, offset) = budget.place();
        // SAFETY: an open list; both buffers are the list's own. The
        // mapped one is promoted from common to the copy destination.
        unsafe {
            crate::barstat::rb(&self.list, &[transition(
                card,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            {
                let _m = crate::marks::copy(&*self.list, "ours: card budget out");
                self.list.CopyBufferRegion(mapped, offset + 4, card, 4,
                    (crate::indirect::fusion::probe::budget_words() as u64 - 1) * 4);
            }
            crate::barstat::rb(&self.list, &[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }

    /// Read only after synchronous execution in the isolated software fixture.
    #[cfg(test)]
    pub(crate) unsafe fn fusion_budget_observed(&self) -> [u32; crate::indirect::fusion::probe::COUNT] {
        let budget=self.budget.get().unwrap().as_ref().unwrap();
        // SAFETY: caller completed this list; Budget owns an initialized256-byte mapping.
        std::array::from_fn(|i| unsafe { (budget.data() as *const u32)
            .add(crate::indirect::fusion::probe::START+i).read_volatile() })
    }
}
