use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::host::HostList;

const CAPACITY: usize = 1024;
const REPORTS_PER_PRESENT: u32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Binding {
    gpu: u64,
    build: u64,
    source: Option<u64>,
    order: u64,
}

#[derive(Clone, Copy)]
pub(super) enum Update {
    Build { guest: u64, gpu: u64 },
    Copy { dest: u64, src: u64 },
}

#[derive(Default)]
struct Audit {
    bindings: HashMap<u64, Binding>,
    order: u64,
    present: u64,
    reports: u32,
}

static AUDIT: Mutex<Option<Audit>> = Mutex::new(None);

impl Audit {
    fn update(&mut self, update: Update) {
        self.order += 1;
        let (guest, binding) = match update {
            Update::Build { guest, gpu } => (guest, Binding { gpu, build: guest, source: None, order: self.order }),
            Update::Copy { dest, src } => {
                let Some(source) = self.bindings.get(&src) else {
                    self.bindings.remove(&dest);
                    return;
                };
                (dest, Binding { source: Some(src), order: self.order, ..*source })
            }
        };
        if self.bindings.len() == CAPACITY && !self.bindings.contains_key(&guest)
            && let Some(&oldest) = self.bindings.iter().min_by_key(|(_, entry)| entry.order).map(|(record, _)| record)
        {
            self.bindings.remove(&oldest);
        }
        self.bindings.insert(guest, binding);
    }
}

pub(super) fn note(list: &HostList, update: Update) {
    if crate::asked_for!("DARNER_DIAG_HW_RT_ORDER") {
        list.at_submit(move || {
            AUDIT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Audit::default).update(update);
        });
    }
}

pub(super) fn forget(matches: impl Fn(u64) -> bool) {
    if crate::asked_for!("DARNER_DIAG_HW_RT_ORDER")
        && let Some(audit) = AUDIT.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        audit.bindings.retain(|&guest, _| !matches(guest));
    }
}

pub(crate) fn binding(list: &HostList, slot: u8, guest: u64, selection: Arc<Mutex<Option<(u64, usize)>>>) {
    if guest == 0 || !crate::asked_for!("DARNER_DIAG_HW_RT_ORDER") {
        return;
    }
    let recorded_present = crate::queue::presented();
    let list_id = std::ptr::from_ref(list) as usize;
    list.at_submit(move || {
        let present = crate::queue::presented();
        let mut audit = AUDIT.lock().unwrap_or_else(|e| e.into_inner());
        let audit = audit.get_or_insert_with(Audit::default);
        if audit.present != present {
            audit.present = present;
            audit.reports = 0;
        }
        if audit.reports == REPORTS_PER_PRESENT {
            return;
        }
        audit.reports += 1;
        let gpu = selection.lock().unwrap_or_else(|e| e.into_inner()).map_or(0, |(gpu, _)| gpu);
        let expected = audit.bindings.get(&guest);
        tracing::info!(
            present, recorded_present, list = format_args!("{list_id:#x}"), slot, guest = format_args!("{guest:#x}"),
            bound_gpu = format_args!("{gpu:#x}"), expected_gpu = format_args!("{:#x}", expected.map_or(0, |e| e.gpu)),
            origin = expected.map_or("unknown", |e| if e.source.is_some() { "copy" } else { "build" }),
            build = format_args!("{:#x}", expected.map_or(0, |e| e.build)),
            copy_source = format_args!("{:#x}", expected.and_then(|e| e.source).unwrap_or_default()),
            order = expected.map_or(0, |e| e.order),
            matches = expected.is_some_and(|e| e.gpu == gpu), "hardware RT opaque TLAS order"
        );
    });
}

#[cfg(test)]
#[test]
fn a_copy_keeps_the_build_that_precedes_it_in_submit_order() {
    let mut audit = Audit::default();
    audit.update(Update::Build { guest: 1, gpu: 10 });
    audit.update(Update::Build { guest: 1, gpu: 20 });
    audit.update(Update::Copy { src: 1, dest: 2 });
    audit.update(Update::Build { guest: 1, gpu: 30 });
    assert_eq!(audit.bindings[&1], Binding { gpu: 30, build: 1, source: None, order: 4 });
    assert_eq!(audit.bindings[&2], Binding { gpu: 20, build: 1, source: Some(1), order: 3 });
    audit.update(Update::Copy { src: 3, dest: 2 });
    assert!(!audit.bindings.contains_key(&2));
}
