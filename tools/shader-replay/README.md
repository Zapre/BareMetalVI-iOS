# shader-replay

Runs one translated compute program on this PC's D3D12, outside the title, to time it and see what it writes. It finds a shader container in a corpus dump by its short hash and translates it exactly as the phone does. It then binds inputs from a run spec (zeroed, random, chained or loaded from a file, with faults injected) and dispatches in a child process with a deadline. Phase 1 of the Windows replay harness for the iOS port. Windows only.

Everything the tool reads or writes from the game (containers, DXIL, listings, outputs) is game data. It stays under `<BAREMETAL_IOS_WORK>\replay\`: the tool refuses an output folder inside the repository. Specs name shader hashes and numbers only.

## Build

```bash
export PATH="$(rustup run 1.98.1 rustc --print sysroot)/bin:$PATH"
cd tools/shader-replay
CARGO_TARGET_DIR=D:/bmvi/target-replay nice -n 19 cargo build --release -j 4
```

The crate has its own `[workspace]` and `Cargo.lock`, like `tools/lift-win`. `options.rs` is built in with `#[rustfmt::skip]`, so `cargo fmt` here leaves that file (another crate's) alone. It depends on `baremetal-shader` with the features `host` (the translator's own `Host::new`, `root_signature_for`, `compute_pipeline_with`) and `diagnostics`. Without `diagnostics`, a Windows build ignores `BAREMETAL_SHADER_LOOP_LIMIT`. Nothing under `crates/` is changed. The native options come from `crates/baremetal-gpu/src/native/options.rs`, built in through `#[path]`, as `crates/baremetal-metal/examples/translation_map.rs` does.

Two runtime files go beside `shader-replay.exe`, and nothing is installed system-wide:

* `D3D12\D3D12Core.dll`: an Agility SDK runtime of version 1.620. The executable exports `D3D12SDKVersion = 620` and `D3D12SDKPath = ".\D3D12\"` (`build.rs`, `src/agility.rs`). Windows 10's own runtime reports shader model 6.5 at most, and translated programs are SM 6.6. Microsoft gives it out as the NuGet package `Microsoft.Direct3D.D3D12`; version 1.620.2 was used. `d3d12SDKLayers.dll` of the same version, beside it, lets `probe --debug-layer` turn the debug layer on.
* WARP: see "WARP" below.

`shader-replay probe` creates each device without submitting anything. It says whether each one runs SM 6.6 and which `d3d10warp.dll` and `D3D12Core.dll` were loaded.

## Commands

```text
shader-replay find <hash prefix> [--corpus <file>]
shader-replay translate <hash|container file> [--out <dir>] [--no-phone-env] [--env <file>]... [--set NAME=VALUE]...
shader-replay run <spec.toml> [--hardware] [--timeout <s>] [--out <dir>] [--env <file>]... [--set NAME=VALUE]...
shader-replay mesh [<vertices>,<primitives>]... [--out <dir>] [--timeout <s>] [--env <file>]... [--set NAME=VALUE]...
shader-replay mesh-pipelines <folder> <list file> [--out <dir>] [--env <file>]... [--set NAME=VALUE]...
shader-replay diff <run or attempt dir A> <run or attempt dir B>
shader-replay probe [--debug-layer]
```

* The corpus is `<BAREMETAL_IOS_WORK>\created-shaders.bin` by default: an 8-byte tag, then `[u32 LE length][container]` repeated. The short hash is the phone's, `blake3(container)` in hex, its first 16 digits (`baremetal-gpu`'s `prewarm::keep` and `read_kept`, the log's `first bind ... hash=`).
* Settings: the phone's `<BAREMETAL_IOS_WORK>\phone-defaults.txt` applies first, then `<BAREMETAL_IOS_WORK>\baremetal.env` (the order the app applies them in), then the spec's `env` files, `--env`, the spec's `[set]` and `--set`. The later one wins. `--no-phone-env` (or `phone_env = false`) leaves the phone's two files out. Settings are put into the environment before anything reads a switch, and each child process gets the same list.
* `translate` writes into `<out>`: `container.bin`, `shader.dxil`, `summary.txt`, `gfx10.txt` (the GFX10 code in SP3 syntax) and `dxil.txt` (`dxc -dumpbin` from the Windows SDK, when it is installed). `summary.txt` holds the binding summary: group size and wave, the native root layout and used resources, every user-data dword and what fills it, the replay's root parameters, whether the program uses title memory or computed heap indices, and the options, loop limit and switches it was translated with.
* `run` writes `<out>` (default `<BAREMETAL_IOS_WORK>\replay\<hash>\<spec name>\`): `translate/`, one folder per attempt (`result.txt`, `bindings.txt`, `child.log`, `out/*.bin`: every unordered buffer read back) and `report.txt`.
* `diff` compares the `out/*.bin` of two attempts: per file, the dwords that differ and the first offsets.
* `mesh` draws the translator's own counted mesh program (`baremetal_shader::native::synthetic::counted_pair`: no title code or data) on the GPU with `BAREMETAL_SHADER_MESH_COUNTS` off and on, and compares the two pictures byte for byte. The program asks for its output counts the way the console's compiler does, so with the switch it sets them itself and writes nothing past them, and without it it declares the maxima and culls every unused primitive. Each pair `<vertices>,<primitives>` is one program (the counts are constants in its code) and two draws. Without a pair it draws `17,1` (one triangle), `77,50`, `128,128` (the most a group has) and the three requests for nothing (`1,1`, `0,9`, `129,5`). It writes `<out>/<vertices>_<primitives>/{off,on}/` (default `<BAREMETAL_IOS_WORK>\replay\mesh-counts\`) with `mesh.dxil`, `mesh.txt` (its listing), `result.txt` and `target.bin` (the 256 x 256 RGBA32F target), and `report.txt`: per pair whether each translation sets its own counts, its group barriers, the pixels lit and the verdict. It exits 1 unless every pair of pictures is the same. A draw is one `DispatchMesh(1, 1, 1)` of a program without a loop, in a child process under the same job, priority and deadline as a hardware `run`. It says nothing about a title program's picture: those need the title's buffers.
* `mesh-pipelines` translates each mesh container that `<list file>` names (files of `<folder>`, one name a line) with the settings given, and has the GPU's driver build a mesh pipeline from each with a pixel program that reads nothing. It draws and submits nothing: it shows only that the driver takes the DXIL (say with `--set BAREMETAL_SHADER_MESH_COUNTS=1`). It prints the counts and each refusal, writes them to `<out>/pipelines.txt` (default `<BAREMETAL_IOS_WORK>\replay\mesh-pipelines\`) and exits 1 if a pipeline was refused.

Switches that matter here (all in the switch registry):

* `BAREMETAL_SHADER_LOOP_LIMIT`: a translated loop is left after this many turns, per lane and per entry into the loop. The default is 16384 (`baremetal_shader::emit::DEFAULT_LOOP_LIMIT`, 2^14). It applies to every program. `BAREMETAL_SHADER_GEOMETRY_LOOP_LIMIT` lowers it for vertex and mesh programs only. The value is part of the translation, so each limit gives different DXIL (shown in each attempt's `dxil=`).
* `BAREMETAL_SHADER_HEAP_KIND_GUARD` (0/1) and `BAREMETAL_POOL_RUNS_IDLE` (`measure` or a frame count turns use marks on; `off`/`0` leaves them off). Compare `summary.txt` or the DXIL hash to see whether they change a program at all.
* `BAREMETAL_SHADER_MESH_COUNTS` (0/1): a mesh program sets its own output counts and reads uniform first lanes with no exchange. `translate --set BAREMETAL_SHADER_MESH_COUNTS=1` shows a title program's translation with it (`dxil.txt`: the `setMeshOutputCounts` call and the `dx.op.barrier` calls left).

## Run spec (TOML)

```toml
shader = "02384a60fda6f2d0"   # short hash, a prefix naming one container, or a container file
groups = [1, 1, 1]
timeout_s = 10                # the child's deadline after submission
seed = 1                      # for random fills
# phone_env = true            # the phone's two settings files first
# env = ["more.env"]
# max_loop_limit = 16384      # the top of the hardware loop ladder
# hw_budget_ms = 250          # the hardware ladder's budget per dispatch
# ladder_growth = 4.0         # the least growth a limit doubling is predicted with (8 for a nest three deep)
# allow_kinds = ["TypedBuffer<4xF32>"]   # DXIL resource kinds besides raw buffers that the spec's views provide

[set]
BAREMETAL_SHADER_HEAP_KIND_GUARD = "1"

[user_data]                   # the root constants (parameter 0)
fill = "zero"                 # zero | random | const (value = ...)
values = { "5" = 0 }          # dword index = value, applied last
# title_address = [[lo dword, hi dword, offset]]   # a title address into two dwords

[[table]]                     # title slot 1's table starts at heap index 0 (user data = 0 * 32)
slot = 1
base = 0

[[view]]                      # a heap slot
index = 3
kind = "raw_srv"              # raw_srv | raw_uav | raw_pair | structured_srv | typed_srv | typed_uav | texture_srv | texture_uav
dwords = 64
fill = "zero"                 # zero | random | const | file (path) | chain (nodes, node_dwords, next_at)
patch = [[3, [4, 0, 16, 0, 67108864, 1024, 1024, 256]]]   # dwords written over the fill

[title_memory]                # programs with a page table (summary: "title memory ... true")
base = 0x7000000000
pages = 16
fill = "random"
zero_pages = ["3"]            # fault: these pages' bytes zeroed
drop_pages = ["4-7"]          # fault: these pages left out of the page table (null view: reads 0)

[faults]
zero_views = [0]              # heap indices whose buffer is zeroed after the fill
zero_ranges = [[0, 0, 4096]]  # [index, first dword, count]
zero_root_views = []
```

Table resources that the program uses and the spec leaves out get a zeroed raw buffer of `auto_view_dwords` dwords (default 16384, `auto_views = false` turns this off). The heap index of a table entry is the table's base plus its offset in dwords / 8 (console descriptors are 32 bytes). Their view-stride table entry is the title's element size. Every other heap slot holds a null view (`heap_fill`: `raw_srv`, `raw_uav` or `texture2d`). The view-stride table, view addresses, view marks, page table and page marks are bound as root views of full size whenever the program declares them.

## Safety

The owner uses this PC while the tool runs. Nothing may lock it up, flicker the display or change anything system-wide.

* **One dispatch per child process.** Each child is started at idle priority (WARP) or below-normal priority (the GPU). It is placed in a job object that holds it to 4 logical processors (the highest four: the efficiency cores here), caps its memory at 8 GiB and kills it if the parent's handle closes. The parent kills the child at its deadline: 120 s for setup, and `timeout_s` (default 10) after the child prints that it submitted. Only processes the tool started are ever stopped.
* **No admin, no registry, no TDR or driver settings.** The Agility runtime and WARP are files beside the executable.
* **WARP first, when there is a WARP that runs SM 6.6** (`run` without `--hardware`): one group, then the spec's group counts, then doubling if those did not finish.
* **`mesh` reaches the GPU without the ladder**, because what it draws is not a title program: the translator's own counted mesh program has no loop and no resource, and a draw is one thread group into a 256 x 256 target. Each draw is still a child process of its own with the job, the below-normal priority and the deadline (`--timeout`, default 10 s).
* **The hardware ladder** (`run --hardware`) is the only way a title program reaches the GPU:
  1. Loop census first. The program is translated at a sentinel limit and listed with `dxc`. Every loop header (back-edge target) must have its loop-limit compare, or nothing runs. No `dxc`, no hardware.
  2. Resource kinds: a program that reads anything but raw buffers and constants through the heap (textures, typed buffers) is refused, unless the spec's `allow_kinds` names the kind. That is the spec author's statement that its `[[view]]`s give those slots views of that kind (`typed_srv`, `typed_uav`: RGBA32F typed buffers), checked against the `createHandleFromHeap` offsets in `dxil.txt`. A view of another kind in a slot is undefined on a GPU. A program that takes descriptors at computed heap indices is refused when the device's heap is smaller than the translator's 2^21 (NVIDIA allows 1,000,000).
  3. Never without an explicit loop limit. The child refuses a hardware run unless `BAREMETAL_SHADER_LOOP_LIMIT` is set and is the value the translator used.
  4. One group, limit 64 first. The limit doubles (64, 128, ... up to `max_loop_limit`, the phone's 16384) only while the last dispatch finished under `hw_budget_ms` (250 ms; Windows' TDR is 2 s). The predicted next time must also stay under the budget: the last time × max(`ladder_growth`, 4, the last doubling's growth). ×4 covers a loop nest two deep, ×8 three deep.
  5. Then groups, at the largest limit reached: doubling (x, then y, then z) up to the spec's count while the predicted time (linear in groups) stays under the budget.
  6. Any timeout, device removal, crash or error ends that program's hardware runs at once. The report records it.
* The report gives the time at each limit, the largest limit run, and two extrapolations to 16384: linear in the limit, and with the growth exponent of the last doubling (2 would mean a nest two deep).
* Builds run under `nice` with `-j 4` or fewer, into `D:\bmvi\target-replay`.

## WARP

Windows 10's own `d3d10warp.dll` (10.0.19041) stops at SM 6.2, so the WARP path cannot run these programs. A redistributable WARP placed beside the executable is loaded instead of the system's (`probe` shows which file). WARP 1.0.23 is there now, and with the Agility runtime 1.620 its device creation fails ("The specified device interface or feature level is not supported on this system"). It needs a matching `D3D12Core.dll`, or an older WARP that pairs with 1.620. Until then `run` without `--hardware` stops with that message, and only the hardware ladder runs programs.

## Not modelled yet

* **Captured inputs from the phone.** Inputs are synthetic: zeros, random words, chains and hand-written constants. Nothing here is a real frame's buffer, constant block or descriptor table. Times describe what the program does with these inputs only.
* **Texture and typed views.** Views are raw buffers, RGBA32F typed buffers and RGBA32F 2D textures. 3D textures, other formats and heap samplers are not made, and programs that read them are refused on hardware.
* **Per-lane loop counts.** Counting which lanes the loop limit stopped would need the translator instrumented. The replay shows it indirectly: the time grows with the limit, and stores the program makes after its loops are missing when the limit cut a loop.
* **Timing noise.** GPU timestamps include the 3080's clock state. A single short dispatch in a fresh process can read several times slower than the same work in a larger dispatch.
* **Indirect dispatch.** Group counts come from the spec. An indirect dispatch whose arguments read 0 runs nothing on both APIs.
* **Several dispatches in one command buffer**, barriers between them, and the work around them.
* **Metal and Windows differences.** The phone runs the same DXIL through Apple's Metal Shader Converter on an Apple GPU: other wave scheduling, other memory latency, and a watchdog of about 11 s per command buffer instead of Windows' 2 s TDR. A time on the RTX 3080 is not a phone time. Out-of-range raw buffer reads return 0 on both.
* **Title memory as the phone maps it.** The page table maps one span of synthetic pages with a view pair of the replay's own. The phone's runs, chunk views and dropped runs are only approximated by `drop_pages`.
* **The view-address table** gives made-up title addresses (`0x40_0000_0000 + index << 24`) and the views' byte sizes.
