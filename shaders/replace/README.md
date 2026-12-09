# Replacement shaders

HLSL of our own for title programs whose translation is the wrong shape. Each file here,
`<hash>.<stage>.hlsl`, is compiled by `darner-gpu`'s build into a DXIL container and built into
`darner.exe`. A run that asks for replacements uses that container in place of the translator's code for
that program. The mechanism, what it checks and what it logs: `crates/darner-gpu/src/pipeline/replace.rs`.
Made from the port source's `shaders/replace/README.md` (v1.1.0, `reference/port-source/shaders/replace/README.md`), for
Darner's loader.

- `<hash>`: the program's 16 lower-case hex digits as Darner's log prints them (`hash=` in "first bind" and
  "shader translated").
- `<stage>`: `compute`, `pixel`, `vertex` or `mesh` (profiles `cs_6_6`, `ps_6_6`, `vs_6_6`, `ms_6_6`; entry
  `main`).
- Nothing taken from the title's files goes in this folder beyond what the HLSL itself states
  (`docs/asset-policy.md`).

## Using them

| `DARNER_SHADER_REPLACE` | What runs |
|---|---|
| unset, empty or `0` | the translations only (the default until roadmap task B9) |
| `1` | the files built into `darner.exe`: unpacked at the first translation into `shader-replace\<set>` in the cache folder (else `%LOCALAPPDATA%\darner\shader-replace\<set>`), then read from there |
| a folder | the `<hash>.<stage>.dxil` files of that folder, compiled by hand (below, "Compiling") |

`<set>` is 16 hex digits naming the built-in files and their bytes, so a build with other replacements
unpacks into a folder of its own. A file already there is written again only when its bytes differ.

## The one rule: you replace the code, not the interface

The translation of the program still runs (or comes from the shader cache, which never holds a
replacement), and the host builds its root signature, fills its user data and binds its views from
**the translation's** binding interface. A replacement may bind any part of that interface and nothing
else. At the program's first use the loader reads the bindings from the container's `PSV0` part and
refuses one that binds more ("shader replacement refused: it binds …"); the translation is used then.

- No root signature in the HLSL (`[RootSignature(...)]`).
- What the host knows of the program's memory writes comes from the console code: write only where the
  console program writes.
- Two additions are declared beside the source, below: ray-tracing structures (`.views`) and the
  interface of a program the translator refuses (`.interface`).

### Bindings

- **User data:** `b0 space0` (`USER_DATA_SPACE`), root constants as the translation lays them out.
- **Root views:** `space1` (`ROOT_CBV_SPACE`), at the register of the title's root parameter.
- **Immediate samplers:** `s<n> space0` (`SAMPLER_SPACE`), as many as the translation declares.
- **Buffer strides:** `t255 space1` (`SLOT_STRIDES`) when the translation declares it.

The constants are in `crates/darner-shader/src/emit/shader.rs`. The `shader replaced` line in the log
prints the interface a program was given.

## Ray tracing: `<hash>.<stage>.views`

A replacement that traces a structure the translation does not bind declares it in a `.views` file beside
its source (built in beside the container). One line per structure, `#` begins a comment:

```
# TLAS index  root table slot  descriptor dword
0 1 24
```

The index `k` binds the structure at `t<230+k> space1` (Darner's `SLOT_TLAS_BASE` to `SLOT_TLAS_MAX`,
`t230` to `t241`); the root table slot must be a view table the translation reads. A line `heap`, with at
least one structure line, says the replacement also takes structures from Darner's hardware ray-tracing
descriptor heap by index. A
replacement with a `.views` file is used only with hardware ray tracing on (`DARNER_HW_RT=1`). The port source's
`positions` (the hit triangle's positions) is refused: Darner's host does not bind them.

## A program that does not translate: `<hash>.<stage>.interface`

Used only when the translator refuses the program. The interface is then made from the console layout
in Darner's descriptor-table layout, and the file adds, one per line:

```
strides                                        # t255, the heap's buffer strides
sampler 0 00000000 00c00000 18500000 00000000  # s0 from the console's four words (hex); `compare` after them
```

Samplers are numbered from 0 without gaps. The port source's `user <n> group-base` is refused: Darner's dispatch does
not give a group base yet, and so are bindings to the port source's table-list and shift views.

## Compiling

`cargo build` of `darner-gpu` (any build of `darner`) compiles this folder (`crates/darner-gpu/build.rs`,
`replacements`): each `<hash>.<stage>.hlsl` whose output is missing or older than it or than any
`*.hlsli` here, with the port source's flags (`-HV 2021 -O3 -Qstrip_reflect -Qstrip_debug`, validation on, so the
container carries the hash native D3D12 checks). `.views` and `.interface` files are built in beside their
container. A misnamed file, or one dxc refuses, fails the build. The compiler is the one `DXC` names,
else the newest in the Windows Kits, else `dxc` on the path; with none found the build goes on without
built-in replacements and says so in a warning.

One file by hand, into a folder of one's own for `DARNER_SHADER_REPLACE=<folder>`:

```
dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug <hash>.compute.hlsl -Fo <folder>\<hash>.compute.dxil
```

The shared heap-layout header (`view_heap_layout.hlsli`, roadmap task B4) and the port source's two heap-size
variants are not here yet.

## What the log says

- `shader replacements: the built-in files unpacked`, with the folder, the files and how many were
  written (`DARNER_SHADER_REPLACE=1`).
- `shader replacements: folder read`, with the folder, the files found, accepted, with an `.interface`,
  and refused; before it, `shader replacement refused: <why>` for each file refused.
- `shader replaced` per program, with its interface; `shader replacement refused: …` at a program's first
  use when its bindings do not fit, and the translation runs instead.
