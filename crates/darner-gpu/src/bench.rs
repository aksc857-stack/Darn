//! The benchmark record (`DARNER_BENCH_CSV=<file>`): one CSV row for every
//! title Present, for the city camera bench kit's report
//! (`bench-report.py`, which looks its columns up by name and skips the
//! ones a layer does not have). The idea of Darner's main-line `bench.rs`,
//! with the columns this layer can give cheaply; the names are the kit's.
//!
//! With the switch unset nothing here runs but one `OnceLock` read and a
//! branch per Present. With it set the presenting thread builds a small
//! `Copy` row (a few relaxed loads, the tool's tags from `crate::remote`)
//! and hands it to `SyncSender::try_send`; formatting and writing happen on
//! the `darner-bench` thread, which sleeps and drains (a parked receiver
//! would make every send wake it). A full channel drops the row and counts
//! it (`rows_lost`). The file is created new (an existing file is refused:
//! the switch is then ignored, with a warning), and flushed every quarter
//! second: the title exits without the layer's destructors, so the last rows may
//! be lost.
//!
//! The columns, in order (Δ: since the previous row):
//!
//! | Column | Unit | Meaning |
//! |---|---|---|
//! | present | count | the title's Present number (`queue.rs` `FRAMES`) |
//! | host_row | count | this file's row number, from 1 |
//! | unix_us | µs since the Unix epoch | when the row was built |
//! | elapsed_ms | ms | since the first row |
//! | frame_ms | ms | since the previous row: the interval of title Presents |
//! | present_call_ms | ms | this Present's own call into the host (the copy to the window and the swap chain's `Present`) |
//! | rows_lost | count, Δ | rows dropped because the writer was behind |
//! | tag_present | count | the Present at which the tag record below was first taken |
//! | tag_seg, tag_x, tag_y, tag_z, tag_heading, tag_speed, tag_spare, tag_seq | as the tool wrote them | the remote block's tag record (`crate::remote`); empty before the first |
//! | draws, dispatches | count, Δ | draws and dispatches run on the host |
//! | pipe_queued | count | host pipelines queued and not made yet |
//! | pipe_making | count | host pipelines being made now |
//! | pipe_made, pipe_loaded | count, Δ | host pipelines made by the driver, loaded from the library |
//! | shader_misses, shader_hits | count, Δ | shader translations not found / found in the cache |
//! | proc_private_mb, proc_ws_mb | MB (10^6 bytes) | the process's private bytes and working set, read by the writer as it writes every 30th row (empty on the others) |

use std::io::Write;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

/// The header, one line (`bench-report.py --selftest` looks for a string
/// starting `present,host_row,`).
const HEADER: &str = "present,host_row,unix_us,elapsed_ms,frame_ms,present_call_ms,rows_lost,tag_present,tag_seg,tag_x,tag_y,tag_z,tag_heading,tag_speed,tag_spare,tag_seq,draws,dispatches,pipe_queued,pipe_making,pipe_made,pipe_loaded,shader_misses,shader_hits,proc_private_mb,proc_ws_mb";

/// Rows the channel holds before one is dropped.
const ROWS_QUEUED: usize = 4096;
/// How long the writer sleeps between drains.
const SLEEP: Duration = Duration::from_millis(20);
/// How often the file is flushed.
const FLUSH_EVERY: Duration = Duration::from_millis(250);
/// Process memory every this many rows.
const PROCESS_EVERY: u64 = 30;

#[derive(Clone, Copy)]
struct Row {
    present: u64,
    host_row: u64,
    unix_us: u64,
    elapsed_us: u64,
    frame_us: u64,
    call_us: u64,
    lost: u64,
    tags: Option<(u64, crate::remote::Tags)>,
    totals: [u64; 6],
    queued: u64,
    making: u64,
}

struct Bench {
    send: SyncSender<Row>,
    state: std::sync::Mutex<State>,
}

struct State {
    rows: u64,
    first: Option<Instant>,
    last: Option<Instant>,
    epoch_us: u64,
    lost_total: u64,
    lost_written: u64,
    /// The cumulative counters at the last row: draws, dispatches, made,
    /// loaded, shader misses, hits.
    totals: [u64; 6],
}

static BENCH: OnceLock<Option<Bench>> = OnceLock::new();

fn bench() -> Option<&'static Bench> {
    BENCH
        .get_or_init(|| {
            let path = std::env::var_os("DARNER_BENCH_CSV").filter(|v| !v.is_empty())?;
            let file = match std::fs::File::create_new(&path) {
                Ok(file) => file,
                Err(error) => {
                    tracing::warn!(
                        path = %path.to_string_lossy(),
                        %error,
                        "benchmark record not written: the file could not be made new; DARNER_BENCH_CSV ignored"
                    );
                    return None;
                }
            };
            let (send, receive) = std::sync::mpsc::sync_channel(ROWS_QUEUED);
            let spawned = std::thread::Builder::new()
                .name("darner-bench".into())
                .spawn(move || write(file, receive));
            if let Err(error) = spawned {
                tracing::warn!(%error, "benchmark record not written: no writer thread");
                return None;
            }
            tracing::info!(path = %path.to_string_lossy(), "benchmark record: one row per title Present");
            let epoch_us = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_micros() as u64);
            Some(Bench {
                send,
                state: std::sync::Mutex::new(State {
                    rows: 0,
                    first: None,
                    last: None,
                    epoch_us,
                    lost_total: 0,
                    lost_written: 0,
                    totals: totals(),
                }),
            })
        })
        .as_ref()
}

/// Whether the record is being written (opens it on first use).
pub(crate) fn on() -> bool {
    bench().is_some()
}

/// The cumulative counters the Δ columns are taken from.
fn totals() -> [u64; 6] {
    let [made, loaded, _, _] = crate::pipeline::host_counts();
    let (hits, misses) = crate::shader_cache::counts();
    [crate::draw::drawn(), crate::draw::dispatched(), made, loaded, misses, hits]
}

/// The row of title Present `present`, whose call into the host took
/// `call`; on the presenting thread, after that call.
pub(crate) fn presented(present: u64, call: Duration) {
    let Some(bench) = bench() else {
        return;
    };
    let now = Instant::now();
    let now_totals = totals();
    let [_, _, making, queued] = crate::pipeline::host_counts();
    let mut s = bench.state.lock().unwrap_or_else(|e| e.into_inner());
    let first = *s.first.get_or_insert(now);
    let frame_us = s.last.map_or(0, |last| now.duration_since(last).as_micros() as u64);
    s.last = Some(now);
    s.rows += 1;
    let elapsed_us = now.duration_since(first).as_micros() as u64;
    // A total that went back (a counter swapped at a report) gives 0 and
    // keeps the earlier base.
    let mut deltas = [0u64; 6];
    for i in 0..6 {
        let d = now_totals[i].wrapping_sub(s.totals[i]) as i64;
        if d >= 0 {
            deltas[i] = d as u64;
            s.totals[i] = now_totals[i];
        }
    }
    let row = Row {
        present,
        host_row: s.rows,
        unix_us: s.epoch_us + elapsed_us,
        elapsed_us,
        frame_us,
        call_us: call.as_micros() as u64,
        lost: s.lost_total - s.lost_written,
        tags: crate::remote::tags(present),
        totals: deltas,
        queued,
        making,
    };
    match bench.send.try_send(row) {
        Ok(()) => s.lost_written = s.lost_total,
        Err(TrySendError::Full(_)) => s.lost_total += 1,
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// The writer thread: drains the channel into the file.
fn write(file: std::fs::File, receive: Receiver<Row>) {
    let mut out = std::io::BufWriter::with_capacity(1 << 16, file);
    let mut ok = writeln!(out, "{HEADER}").is_ok();
    let mut flushed = Instant::now();
    loop {
        std::thread::sleep(SLEEP);
        loop {
            match receive.try_recv() {
                Ok(row) => {
                    if ok {
                        ok = writeln!(out, "{}", line(&row)).is_ok();
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let _ = out.flush();
                    return;
                }
            }
        }
        if flushed.elapsed() >= FLUSH_EVERY {
            ok &= out.flush().is_ok();
            flushed = Instant::now();
        }
    }
}

fn ms(us: u64) -> String {
    format!("{}.{:03}", us / 1000, us % 1000)
}

/// One row as text.
fn line(r: &Row) -> String {
    let tags = match r.tags {
        Some((at, t)) => {
            let f = |i: usize| f32::from_bits(t[i]);
            format!("{at},{},{},{},{},{},{},{},{}", t[1], f(2), f(3), f(4), f(5), f(6), f(7), t[0])
        }
        None => ",,,,,,,,".into(),
    };
    let process = if r.host_row % PROCESS_EVERY == 1 {
        process_memory().map_or(",".into(), |(private, ws)| format!("{:.1},{:.1}", private as f64 / 1e6, ws as f64 / 1e6))
    } else {
        ",".into()
    };
    let [draws, dispatches, made, loaded, misses, hits] = r.totals;
    format!(
        "{},{},{},{},{},{},{},{tags},{draws},{dispatches},{},{},{made},{loaded},{misses},{hits},{process}",
        r.present,
        r.host_row,
        r.unix_us,
        ms(r.elapsed_us),
        ms(r.frame_us),
        ms(r.call_us),
        r.lost,
        r.queued,
        r.making,
    )
}

/// The process's private bytes and working set.
fn process_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: plain data, filled by the call.
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: our own process; the counters' size is given.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) } != 0;
    ok.then_some((c.PrivateUsage as u64, c.WorkingSetSize as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_has_every_column() {
        let row = Row {
            present: 7,
            host_row: 1,
            unix_us: 1,
            elapsed_us: 1500,
            frame_us: 16_667,
            call_us: 300,
            lost: 0,
            tags: Some((5, [9, 2, 1.5f32.to_bits(), 0, 0, 90f32.to_bits(), 20f32.to_bits(), 8f32.to_bits()])),
            totals: [10, 1, 0, 0, 0, 3],
            queued: 0,
            making: 0,
        };
        let text = line(&row);
        assert_eq!(text.split(',').count(), HEADER.split(',').count(), "{text}");
        assert!(text.starts_with("7,1,1,1.500,16.667,0.300,0,5,2,1.5,0,0,90,20,8,9,10,1,"), "{text}");
        let untagged = Row { tags: None, host_row: 2, ..row };
        assert_eq!(line(&untagged).split(',').count(), HEADER.split(',').count());
    }
}
