//! An event wake is not proof that the GPU finished a readback.
//!
//! The saved renderer already checked its main submission waits, but relay
//! fetches, direct card fetches and settling still discarded wait failures.
//! They now use the same checked wait before publishing bytes or recycling
//! recordings. Keep its decision testable without a device or a failed driver.

use windows::Win32::Foundation::{WAIT_EVENT, WAIT_OBJECT_0};

pub(super) fn checked(
    status: WAIT_EVENT, completed: impl FnOnce() -> u64, target: u64, context: &str,
) -> Result<(), String> {
    if status != WAIT_OBJECT_0 {
        return Err(format!("{context}: fence wait failed: {status:?}"));
    }
    let completed = completed();
    if !super::fence_reached(completed, target) {
        return Err(super::fence_short(context, completed, target));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{WAIT_FAILED, WAIT_TIMEOUT};

    #[test]
    fn failed_waits_do_not_query_the_driver_again() {
        for status in [WAIT_FAILED, WAIT_TIMEOUT] {
            assert!(checked(status, || panic!("failed wait queried the driver"), 7, "fetch").is_err());
        }
    }

    #[test]
    fn a_signalled_event_cannot_publish_unfinished_or_removed_work() {
        // Device removal signals events and makes all fence queries read MAX,
        // including targets that were never submitted or never completed.
        for completed in [0, 6, u64::MAX] {
            let mut published = false;
            if checked(WAIT_OBJECT_0, || completed, 7, "fetch").is_ok() {
                published = true;
            }
            assert!(!published, "completed={completed}");
        }
        for completed in [7, 8] {
            assert!(checked(WAIT_OBJECT_0, || completed, 7, "fetch").is_ok());
        }
    }
}
