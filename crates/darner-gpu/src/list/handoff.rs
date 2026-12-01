//! Return from external work to the title's command-list bindings.
//!
//! An SDK callback can set a pipeline and a static depth SRV before it
//! reports failure. Treating false as "no bindings changed" left the next
//! title dispatch using that SRV (SDK 1003, synthetic WARP regression in
//! the earlier stability work, 2026-11-30). The current alias tracker also
//! needs the callback attributed to the layer and its scope left before
//! title state is replayed. Keep that boundary testable without a device.

pub(super) fn run(work: impl FnOnce() -> bool, replay: impl FnOnce()) {
    // Completion does not say whether the callback changed any bindings.
    // Leave the external alias scope before restoring the caller's state.
    let _ = crate::alias_rt::layer(crate::alias_rt::Site::External, work);
    replay();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alias_rt::{self, Site, Via};
    use std::cell::Cell;

    #[test]
    fn bindings_are_restored_once_after_either_completion_result() {
        for completed in [false, true] {
            let title = [11, 22, 33];
            let external = [44, 55, 66];
            let bindings = Cell::new(title);
            let replays = Cell::new(0);
            run(
                || {
                    assert_eq!(alias_rt::current_via(), Via::Layer);
                    assert_eq!(alias_rt::current_site(), Site::External);
                    bindings.set(external);
                    completed
                },
                || {
                    assert_eq!(bindings.get(), external, "replay must follow the callback");
                    assert_eq!(alias_rt::current_via(), Via::Other);
                    assert_eq!(alias_rt::current_site(), Site::Unnamed);
                    bindings.set(title);
                    replays.set(replays.get() + 1);
                },
            );
            assert_eq!(bindings.get(), title, "completion={completed}");
            assert_eq!(replays.get(), 1, "completion={completed}");
        }
    }

    #[test]
    fn replay_resumes_the_callers_alias_scope_after_failed_work() {
        let replayed = Cell::new(false);
        alias_rt::layer(Site::Dlss, || {
            run(
                || {
                    assert_eq!(alias_rt::current_via(), Via::Layer);
                    assert_eq!(alias_rt::current_site(), Site::External);
                    false
                },
                || {
                    assert_eq!(alias_rt::current_via(), Via::Layer);
                    assert_eq!(alias_rt::current_site(), Site::Dlss);
                    replayed.set(true);
                },
            );
            assert_eq!(alias_rt::current_site(), Site::Dlss);
        });
        assert!(replayed.get());
        assert_eq!(alias_rt::current_via(), Via::Other);
        assert_eq!(alias_rt::current_site(), Site::Unnamed);
    }
}
