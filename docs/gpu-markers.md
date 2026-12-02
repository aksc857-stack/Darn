# GPU profiler command labels

Set `DARNER_GPU_MARKERS=1` before starting a profiling process to label native
draw, indexed draw, compute, mesh and indirect execution calls. The default is
off. The labels contain the existing pipeline name and shader identifiers.
Keep captures outside this repository, as required by the asset policy.

The ranges cover the native command call, after its binding and argument clamp,
and end before subsequent depth-copy and other helper work. Joined indirect
executions retain their original label until the command is recorded; they
produce one range for the joined execution. Indirect root restoration is inside
that range, but adds no separate shader workload. Runtime helper dispatches,
copies, barriers and unsupported/dropped title commands are not labelled by
this switch. Their absence from the label table does not imply zero cost.

The implementation uses the legacy UTF-16 PIX event format. It adds no timestamp
queries, barriers or resource state changes. Text is bounded, and disabled calls
do not look up pipeline names or allocate labels. Validate the marker decoding
in the profiler before relying on its exported range table.

An event duration is not necessarily an isolated shader duration: preceding
work, overlap, the profiler's timestamp method and instrumentation affect it.
Use range counters to locate candidates, then verify a specific change with
matched unprofiled runs. Do not add overlapping counter percentages into a
frame-time budget or equate every load dependency with a PCIe access.

The synthetic software fixture is ignored in ordinary test runs. In an owned,
bounded WARP process with strict D3D12 validation and the matching local Agility
runtime, run `host::markers::tests::marked_direct_and_deferred_commands_preserve_results_and_list_reuse`
once with markers off and once with them on. It checks dispatch results, a held
indirect execution and reuse of the command list. It requires no title data.

For a separate, bounded allocation-property report, set `DARNER_BIND_PROFILE=1`
and `DARNER_BIND_PROFILE_SHADERS` to comma-separated shader hash prefixes (8 to
16 hexadecimal characters). `DARNER_BIND_PROFILE_FRAME` delays observation
until that frame. The default is off. Each of at most 64 pipeline names gets
16 samples, at least 128 frames apart, with at most 96 rows per sample.

This report follows the actual prepared root arguments and resources retained
by descriptor slots. It does not make missing heaps/shadows, read GPU mappings,
or add GPU commands. Resource-property queries occur outside ownership locks.
Heap types describe allocation policy; they do not prove residency or the bytes
accessed. Table rows describe retained primary slots, and dynamically selected
bindless slots remain unobserved. An unknown row is not proof of a null binding.

`DARNER_METADATA_PUBLICATIONS=1` reports cumulative mapped address/stride stores
and identical stores avoided. These count CPU operations, not PCIe transactions
or bytes. CPU write-back stride data is compared directly. A CPU publication
cache is used for mappings that must not be read; `DARNER_METADATA_WRITE_CACHE=0` retains the original store
path for comparisons. It does not bypass the slot lock or the current-record
check, and GPU-local metadata itself remains opt-in.
