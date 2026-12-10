//! The start's questions to the player at a console: one reader for all of them. Ported from the
//! fork's `play.rs` (trustno1/main 98a3c911a, 9d3ede121).
//!
//! A question that gives up waiting leaves its thread in `read_line`, which holds the console's
//! input. A read started after it would get only the line after the next one, so the next question
//! would answer with the line typed for the one before it. Every question therefore asks through
//! [`answer`], which keeps a read that timed out for the next question and drops what was typed
//! before a question was shown.

use std::io::IsTerminal;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::sync::Mutex;
use std::time::Duration;

/// Whether a question can be asked and answered: a console on both ends. A launcher that reads
/// our output line by line would show a question without its line's end only later, and the
/// start would wait unseen for an answer. Not asked, each question's own no-console path runs.
pub fn can_ask() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// A console read that a question started and gave up on.
type Unanswered = Mutex<Option<Receiver<String>>>;
static UNANSWERED: Unanswered = Mutex::new(None);

/// The line the player types for the question just printed, or `None` when `wait` ran out
/// (`None`: wait for ever). Every question of the start asks here, so one given up on never takes
/// the next one's answer.
pub fn answer(wait: Option<Duration>) -> Option<String> {
    answer_from(&UNANSWERED, wait, |typed_early| {
        if typed_early {
            use windows_sys::Win32::System::Console::{FlushConsoleInputBuffer, GetStdHandle, STD_INPUT_HANDLE};
            // SAFETY: the process's own input handle; one that is no console's only makes the call fail.
            unsafe { FlushConsoleInputBuffer(GetStdHandle(STD_INPUT_HANDLE)) };
        }
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        line
    })
}

/// [`answer`], with the place the unanswered read is kept and the way a line is read given.
/// `read` is told whether to drop what is typed and not read yet.
fn answer_from(kept: &Unanswered, wait: Option<Duration>, read: impl FnOnce(bool) -> String + Send + 'static) -> Option<String> {
    // A line that is already there was typed before this question was shown: not its answer,
    // and neither are the lines typed after it, which no read has taken yet.
    let unanswered = kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let early = unanswered.as_ref().map(|rx| rx.try_recv());
    let typed_early = matches!(early, Some(Ok(_)));
    let waiting = unanswered.filter(|_| matches!(early, Some(Err(TryRecvError::Empty))));
    let rx = match (waiting, wait) {
        (Some(rx), _) => rx,
        (None, None) => return Some(read(typed_early)),
        (None, Some(_)) => {
            let (tx, rx) = channel();
            std::thread::Builder::new()
                .name("console-answer".into())
                .spawn(move || {
                    let _ = tx.send(read(typed_early));
                })
                .ok()?;
            rx
        }
    };
    let Some(wait) = wait else {
        return rx.recv().ok();
    };
    match rx.recv_timeout(wait) {
        Ok(line) => Some(line),
        Err(RecvTimeoutError::Timeout) => {
            *kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rx);
            None
        }
        Err(RecvTimeoutError::Disconnected) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_that_timed_out_answers_the_next_question() {
        let kept: Unanswered = Mutex::new(None);
        let first = answer_from(&kept, Some(Duration::from_millis(10)), |_| {
            std::thread::sleep(Duration::from_millis(300));
            "typed for the first\n".to_owned()
        });
        assert_eq!(first, None);
        // The second question starts no read of its own: it takes the first one's line when it comes.
        let second = answer_from(&kept, Some(Duration::from_secs(5)), |_| "never read\n".to_owned());
        assert_eq!(second.as_deref(), Some("typed for the first\n"));
    }

    #[test]
    fn a_line_typed_before_the_question_is_dropped() {
        let kept: Unanswered = Mutex::new(None);
        let (tx, rx) = channel();
        tx.send("typed early\n".to_owned()).unwrap();
        *kept.lock().unwrap() = Some(rx);
        let got = answer_from(&kept, None, |typed_early| {
            assert!(typed_early, "told to drop what is typed");
            "the answer\n".to_owned()
        });
        assert_eq!(got.as_deref(), Some("the answer\n"));
        assert!(kept.lock().unwrap().is_none());
    }

    #[test]
    fn an_answer_in_time_is_returned_and_nothing_is_kept() {
        let kept: Unanswered = Mutex::new(None);
        let got = answer_from(&kept, Some(Duration::from_secs(5)), |_| "y\n".to_owned());
        assert_eq!(got.as_deref(), Some("y\n"));
        assert!(kept.lock().unwrap().is_none());
    }
}
