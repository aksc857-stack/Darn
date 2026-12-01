# Lightweight command validation

Build with `cargo build --release --locked -p darner --features gpu-validation`
to include D3D12 command validation without the per-command tracing enabled by
`diagnostics`. The feature itself does not switch validation on.

`DARNER_D3D12_ERROR_ABORT=1` requests strict validation. It enables the debug
layer even if `DARNER_D3D12_DEBUG` is unset, requires an info queue, and refuses
host initialisation if either is unavailable. A known API error stops further
host queue submissions. `DARNER_D3D12_DEBUG=1` without strict mode retains the
ordinary diagnostic logging behaviour.

Strict mode stores errors and corruption messages; nonfatal severities are
filtered from this bounded history. A cold pipeline library can otherwise fill
it with expected cache-miss warnings before the scene loads. Ordinary non-strict
debug logging retains warnings. Command validation itself remains enabled.

Strict mode retains the first error and reads the queue with a cursor. It never
clears messages while other threads may be recording. The history is limited
to 1024 messages; overflow, an unreadable message, or detected external clearing
also refuses submission because the validation record is incomplete. This uses
`ID3D12InfoQueue`: `ID3D12InfoQueue1` was unavailable on the local test setup,
including with the private Agility 614 runtime.

`DARNER_D3D12_WARP=1` selects software. The selected adapter must have DXGI's
software flag before device creation. A build without `gpu-validation` or
`diagnostics` refuses a debug, strict or software request instead of silently
ignoring it. This is particularly important for isolated software regressions.

Device-removal reporting stays enabled as before. `DARNER_D3D12_DRED=light`
also works with the smaller feature; detailed per-command markers still require
`diagnostics`. Shader instrumentation remains separately opt-in through
`DARNER_D3D12_GBV`.

GPU timing is separate from command validation. Normal builds do not insert
per-list timestamps unless `DARNER_CARD_METER=1`, `DARNER_CARD_TIMES=1` or
`DARNER_CARD_METER_PIPELINES=1` requests them. Diagnostic builds still enable
them by default; explicit `DARNER_CARD_METER=0` disables them in either build.
The benchmark CSV leaves unavailable card-meter columns empty. Optional
`DARNER_CARD_METER_SAMPLE=N` reduces pipeline-query frequency and reports
weighted estimates; whole-list timings remain unsampled.

## Regression checks

`host::validation::tests::requests_cannot_silently_fall_back_in_an_ordinary_build`
is CPU-only. Four ignored tests need a separate process each, with
`DARNER_D3D12_WARP=1`, `DARNER_D3D12_DEBUG=1` and
`DARNER_D3D12_ERROR_ABORT=1`:

- `drained_validation_errors_still_refuse_submission`
- `full_validation_history_refuses_unobserved_commands`
- `reporting_preserves_messages_from_another_recording_thread`
- `nonfatal_messages_cannot_exhaust_fatal_validation_history`

They use the host's real D3D12 info queue and synthetic application messages.
They assert software selection, submit no invalid GPU commands, and cover
retained errors, bounded-history failure and concurrent reporting. They are
guard tests, not evidence of game performance or a diagnosis of a driver reset.

For tests using an already available private Agility runtime, set
`DARNER_TEST_AGILITY=1` only while compiling with
`cargo test --no-run --locked -p darner-gpu --lib --features gpu-validation`.
This exports the SDK 614 declarations at normal link time. Matching Microsoft
DLLs must be in `D3D12` beside the test executable; keep them outside tracked
source. Unset the build variable for normal application builds and checks.
Use an external timeout when running an ignored test.
