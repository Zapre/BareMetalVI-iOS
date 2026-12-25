# Lifting and building the lifted code on a Windows PC (no Mac, no Apple SDK)

The Windows counterpart of `tools/macos/lift-all.sh`. Owner: the lifter track (`docs/history/port-start.md`).

```
set BAREMETAL_RENDER_SCALE=0.5                    (the phone's display values: see below)
python tools\lift-win\lift_win.py "<game folder>" D:\bmvi\lift-work\lift --jobs 6
```

| step | what | tool |
|---|---|---|
| `tools` | builds `baremetal-recomp` and `lift_input` for Windows | cargo (`CARGO_TARGET_DIR`, default the repository's `target`) |
| `input` | the main executable with the load-time patches applied, `<lift>\input\` | `tools/lift-win` (`lift_input`) |
| `lift` | `lift-split` per image into `<lift>\<stem>\` | `baremetal-recomp` |
| `runtime` | `<lift>\rt\librt.dylib` (`rt_host.c`, `-DRT_MULTI`) | clang, ld64.lld |
| `compile` | every `tu_*.c`, `table.c`, `rt_unit.c` to an arm64 Mach-O object | clang `--target=arm64-apple-ios17.0`, upstream's flags |
| `link` | `<lift>\<stem>\lib<stem>.dylib`, against `librt.dylib` and stubs from `tools/ios/link_stubs.py` | ld64.lld |
| `--dist DIR` | copies `librt.dylib` and every `lib<stem>.dylib` into one flat folder: the app's `Frameworks/` (`tools/ios/build_ipa.py --lift DIR`) | |

`--steps a,b` runs some of them, `--only stem,stem` some images, `--sample K` compiles every K-th unit
(to measure). Incremental like the Mac script: `lift-split` rewrites only changed units and only objects
older than their unit or `rt.h` are compiled. `<lift>\build.json` records CPU seconds, object size and
code size per unit, and the size of each dylib.

Differences from the Mac build, all in `lift_win.py`:

- **No SDK.** The C library declarations come from `tools/ios/sysroot` (`-isysroot`), the one set shared
  with the app build; the headers the lifted code and its runtime need (`setjmp.h`, `pthread.h`,
  `signal.h`, `sys/ucontext.h`, `sys/mman.h`, `time.h`, `dlfcn.h`) carry layout asserts. System symbols
  bind through the `.tbd` stubs `tools/ios/link_stubs.py` writes from each dylib's own import list
  (the lifted units need `memcpy`, `_setjmp`, the 128-bit division helpers `__udivti3`/`__divti3`/...,
  which libSystem exports).
- **Explicit linking.** Each image links against `librt.dylib` (install name `@rpath/librt.dylib`)
  instead of `-undefined dynamic_lookup`; install names are `@rpath/lib<stem>.dylib`. The app bundle
  needs those on its rpath (or loads `librt.dylib` first by path, as the Mac host does).
- **`lift_input`** is a package of its own here (`tools/lift-win/src/main.rs`): the example in
  `apps/baremetal` uses `baremetal_loader::resolution::{write, apply_asked}`, which are compiled for
  Apple targets only although they are plain byte edits. If their `cfg` is widened, this package can
  include the example instead. Until then the two must be kept in step.

## The checks-stage proof

`tools/lift-win/check/lift_check.rs` is a function for the app's "Run checks" stage: it opens `librt.dylib`
and one 118 KB lifted image from `Frameworks/` and calls one lifted function through the runtime
(expected result 1). Make the two dylibs with

```
python tools\lift-win\lift_win.py "<game folder>" D:\bmvi\lift-work\check-lift --only msvcp140_codecvt_ids --jobs 1 --dist D:\bmvi\lift-work\dist-check
```

and bundle them with `build_ipa.py --lift D:\bmvi\lift-work\dist-check`. It proves dlopen of lifted
code under the app's signature, `@rpath/librt.dylib`, thread-locals across the two dylibs and execution
of lifted arm64 code, before the large image exists.

## The lift bench: speed and results of lift options

`tools/lift-win/bench/` builds one small image per lift option set from the same four units of the main
executable, and `lift_bench.rs` (std only, like `lift_check.rs`) runs them in the app's "Run checks"
stage: `let s = lift_bench::bench(frameworks_dir, &mut |line| log(line));` (`s.result` is the line for
the log, `s.failed` the number of variants with a wrong result or a load error). Each
image holds the same cases, functions the lifted C shows to be self-contained (no indirect call, no
loop, no `gs:`, no write to a global). Every case runs once and its result (rax, xmm0, 64 KiB of scratch
memory) is compared with a hash recorded on this PC from an x86-64 build of the same C; then the cases
that are right in every variant are timed. One line per variant: cases that match, differ or fault (with
their addresses), nanoseconds for one pass over the timed cases, and that as a share of the `base` variant.

```
python tools\lift-win\bench\make_bench.py select        # the candidate cases, from the default lift
set BENCH_ONLY=base & python tools\lift-win\bench\make_bench.py ref   # an x86-64 DLL of the default lift
rustc -O --edition 2024 tools\lift-win\bench\bench_pc.rs -o D:\bmvi\lift-work\bench\bench_pc.exe
D:\bmvi\lift-work\bench\bench_pc.exe record D:\bmvi\lift-work\bench\ref\bench_ref_base.dll D:\bmvi\lift-work\bench\record.txt
python tools\lift-win\bench\make_bench.py expect D:\bmvi\lift-work\bench\record.txt
python tools\lift-win\bench\make_bench.py ref           # every lift for x86-64, with the expected hashes
D:\bmvi\lift-work\bench\bench_pc.exe run D:\bmvi\lift-work\bench\ref   # the PC's check: every lift gives the recorded results
python tools\lift-win\bench\make_bench.py ios           # libbench_<variant>.dylib in D:\bmvi\lift-work\bench\dist
```

The lifts it reads (`D:\bmvi\lift-work\opt\<name>\`, `BENCH_LIFTS`) are `lift-split` outputs of the main
executable, one per option set. The recorder runs the cases in child processes and drops the ones that
trap, fault or hang on the synthetic input, or whose result does not repeat.

The cases' guest memory is one block (304 MiB of address space, almost none of it touched) wherever the
system puts it; the first build asked for fixed addresses, and the phone had something there. Its
address has the same low 32 bits on every machine (it is cut out of 4 GiB of address space asked for
first), so a case that reads half a pointer or uses one as a 32-bit number sees the same value
everywhere. Results are hashed with pointers into the block as offsets, and of the scratch memory only
what the case changed. The recorder runs every case at twelve placements of the block (among them where
the phone has been seen to map) and keeps the cases that give one result at all of them: 688 of the 834
that finish. A case that still behaves otherwise at a machine's placement differs or faults the same
way in every variant: the bench reports those apart, leaves them out, and does not count them against a
variant. A fault or trap inside a case is caught by the image itself (`bench_call` in the generated
`bench_table.c`: signal handlers for the length of one call, `sigsetjmp`, the runtime's thread state put
back), so it is a line in the log, not the end of the app. The stand-in for the title's image is
read-only zeros. Everything under
`D:\bmvi\lift-work\bench` is game-derived and stays out of the repository.

## Lift options

The lifter reads three options from the environment (`docs/switches.md`); with none set it writes what it
always wrote. A lift made with options is another lift: it gets its own lift folder and its own `--dist`
folder, `lift_win.py` records the options in `<lift>\.settings` and refuses a folder made with others.

| option | what changes in the lifted C |
|---|---|
| `BAREMETAL_LIFT_ABI_SPILL=1` | a call stores and reloads only the registers the Windows x64 ABI lets the callee read or change; the full spill stays in functions with landing pads, at import calls and for callees that read a saved register on entry |
| `BAREMETAL_LIFT_WRITE_SPILL=1` | a spill stores only the registers its function assigns; `=check` stores all and reports a register the narrow form would have left out wrongly |
| `BAREMETAL_LIFT_TSO=relaxed` | 128-bit shared accesses are plain, with a barrier only where x86 ordering needs one (measured: nothing on the phone; not used) |

```
set BAREMETAL_RENDER_SCALE=0.5
set BAREMETAL_LIFT_ABI_SPILL=1
set BAREMETAL_LIFT_WRITE_SPILL=1
python tools\lift-win\lift_win.py "D:\Games\...\game" D:\bmvi\lift-work\lift-aw --jobs 4 --dist D:\bmvi\lift-work\dist-aw
```

Measured on the title (2026-12-11, 4 jobs beside other builds), the default lift beside `ABI_SPILL=1
WRITE_SPILL=1`:

| | default (`lift`, `dist`) | both options (`lift-aw`, `dist-aw`) |
|---|---|---|
| lifted C, 332 units | 1,754 MB | 2,065 MB (the stores are written out) |
| compile, CPU | 20,308 s (5.6 h) | 11,774 s (3.3 h), 58 % |
| the slowest unit | 178 s | 103 s |
| whole run, wall | about 1 h at 6 jobs | 52 min at 4 jobs (compile 50 min) |
| objects | 1,493 MB | 679 MB |
| code (`__text`), all images | 1,309 MB | 551 MB, 42 % |
| the 18 dylibs | 1,286 MiB | 561 MiB |
| the main executable's dylib | 1,262 MiB | 549 MiB |

The app's build takes one or the other with `build_ipa.py --lift <dist folder>`; the two `librt.dylib`
differ by one function, so a dist folder is used whole. `rt.h` changed when the options went in: a
default lift made from now on recompiles every unit once (the objects come out the same, checked on one
unit), so the default `lift` folder of 2026-12-10 is best left as it is.

Checks for a lift made with the options, all on this PC:

```
rem the differential suites with the options, and with the check form (0 reports)
set BAREMETAL_LIFT_ABI_SPILL=1 & set BAREMETAL_LIFT_WRITE_SPILL=1
cargo test --release -p baremetal-recomp --no-fail-fast --test diff --test diff_vex --test diff_bits --test diff_legacy --test kat --test diff_forms
rem every spill of every function, without running any: clang expands the macros, the tool reads the result
rustc -O --edition 2024 tools\lift-win\check\spill_check.rs -o D:\bmvi\lift-work\checks-aw\spill_check.exe
spill_check.exe --jobs 2 D:\bmvi\lift-work\lift-aw\game_scarlett_master ... -- clang.exe --target=arm64-apple-ios17.0 -DRT_TSO -DRT_NEON_HELPERS -isysroot tools\ios\sysroot
rem the bench cases from the new lift and from a WRITE_SPILL=check lift of it (BENCH_LIFTS, BENCH_WORK, BENCH_ONLY=aw,base)
python tools\lift-win\bench\make_bench.py ref  &  bench_pc.exe run <folder of the DLLs>
```

`spill_check` is a second reading of the question `write_spill.rs` answers from the unexpanded C: after
`clang -E`, a register is written when it is assigned or its address is taken (a load from its own `Cpu`
slot does not count), and every spill must store the written ones: all of them before a return, a jump or
a runtime call, those the ABI spill names at a call that is followed by the ABI reload. The spill inside
`RT_DE` never held the ymm upper halves and is asked only for the rest.

## Building again after a change

`lift_win.py` on an existing lift folder does only what changed: `lift-split` leaves a unit's file alone
when its text is the same, a unit compiles when its `.c` or `rt.h` is newer than its object, an image
links when an object or `librt.dylib` is newer than its dylib, and `--dist` copies the dylibs that
changed. Measured on a copy of the phone's lift (4 jobs, beside other builds):

| | wall |
|---|---|
| nothing changed | 52 s (49 s of it the lifter going over the main executable again) |
| one unit of the main executable changed | 93 s (lift 56 s, the unit 29 s, link and nm 5 s, copy 2 s) |
| n units changed | about 60 s + 60 CPU s a unit (the slowest unit 178 s) |
| `rt.h` changed, or a lift option | every unit: 5.6 CPU-hours, an hour at 6 jobs |

## A variant of a built lift: other baked values, the lift left as it is

`variant.py` makes a second dist folder from a lift that is already built, for a change in what
`lift_input` bakes (`BAREMETAL_STREAM_POOL_MIB`, an output size), without writing to the lift folder or
its dist folder:

    python tools/lift-win/variant.py <game folder> D:\bmvi\lift-work\lift D:\bmvi\lift-work\dist ^
        D:\bmvi\lift-work\p2048\a D:\bmvi\lift-work\dist-p2048 --set BAREMETAL_STREAM_POOL_MIB=2048

It lifts the changed input into the work folder, takes the units whose text differs from the lift's,
compiles those with the lift's own `rt.h` and flags (`build.json`), links the image from the lift's other
objects, and copies every other dylib. It stops unless each of these holds: `lift_input` with the lift's
settings still writes the lift's input byte for byte; the lift's source of each such unit, compiled here,
gives the lift's object byte for byte; the lift's objects, linked here, give the dist folder's image byte
for byte. So the new image differs from the old by the changed units and nothing else. `<work>\report.txt`
has the SHA-256 of every file in both folders and the lines that differ. A lift option
(`BAREMETAL_LIFT_*`) is refused: it changes every unit and is a lift of its own.

A changed unit that comes out a few bytes shorter or longer moves all the code after it, so the two
images cannot be compared byte by byte: the linker also places some of its branch thunks elsewhere. Compare
the unit's two objects function by function instead (`llvm-objdump -d -r`, addresses left out).

Measured 2026-12-11 for a streaming pool of 2,048 MiB, 4 jobs: one unit of 282 (`tu_00096.c`, 13 lines), 5
minutes for the default lift (the unit compiles twice, 90 s each) and 3 for the lift with both options.

## A built lift compiled with another build flag: `-DRT_LOCK_FENCE`

`recompile.py` makes a dist folder from a lift that is already built, compiled again with a build flag of
`rt.h`, without lifting anything and without writing to the lift folder or its dist folder:

    python tools/lift-win/recompile.py D:\bmvi\lift-work\lift D:\bmvi\lift-work\dist-p2048 ^
        D:\bmvi\lift-work\p2048-fence\a D:\bmvi\lift-work\dist-p2048-fence ^
        --define RT_LOCK_FENCE --overlay D:\bmvi\lift-work\p2048\a\build --jobs 6

`RT_LOCK_FENCE` puts a full barrier (`dmb ish`) after every locked instruction and every `xchg` with memory, a
failed compare-exchange included (`rt.h`, the block between `RT_LOCK_FENCE begin` and `end`: macros around the
seven builtins the lifter writes them as). The block is passed with `-include`, so a lift made before the block
existed is compiled with its own `rt.h`. `--overlay` is the `build` folder of a `variant.py` run: its units
replace the lift's, and the base dist folder is that variant's. A unit that names none of the builtins keeps the
base's object. The tool stops unless two such units, compiled with the flag, give the base's objects byte for
byte, and unless the base's objects, linked here, give the base dist folder's images byte for byte.
`<work>\report.txt` has the sites and units per image, CPU seconds and code size beside the base's, and the
SHA-256 of every file of both dist folders.

`check/fence_cmp.py <base.o> <new.o> ...` says what the flag changed in an object. The compiler takes a barrier
for a statement that may touch any memory, so a function with a locked instruction comes out with other
registers and frame sizes, not with the barrier alone; the two objects cannot be compared as a whole. The tool
compares them function by function (disassembled with relocations, addresses dropped): every function
without an atomic must be the base's instruction for instruction, and from every atomic of the new object
every path must reach `dmb ish` before a load, a store, a call, a return or an indirect branch (the
compiler's own reloads from the native stack frame and GOT loads may come first). It also counts the atomics
by mnemonic and the exclusive loads and stores (none: no load-linked loop).

## Cheaper loops for the title's sound mixer: `sound_patch.py`

The title's mixer makes a block of 256 samples 187.5 times a second at any frame rate. Its inner loops (filters, reverbs,
resampling, adding voices to buses, loudness meters) are about a third of a core on the phone, over the two
threads that mix.
`sound_patch.py` writes six changed units:

```
python tools\lift-win\sound_patch.py --units <units> [--units <other patched units>] <lift input>\<stem>.exe <patched>
python tools\lift-win\rebuild.py <work> <base dist> <new dist> --units ... --units <patched>
python tools\lift-win\check\sound_check.py <units> <patched> <lift input>\<stem>.exe <check folder> --runtime <folder with rt.h>
```

`sound_patch.h` holds the code. In 13 functions the float helpers leave out the test for NaN and the accesses are plain,
with one barrier before each call and return; five loops are written by hand in the title's order of operations. Results
have the same bits, except that a NaN can have another sign or payload. Nothing changes in a lift the tool was not run
for. It takes the lifter's units or `tighten.py`'s and checks a digest of the title's functions the changes were derived
from. Two threads mix in turn, so it also stops if the places where they hand each other a block are not in their ordered
forms (`sound_patch.h` says why; `check/sound_patch_test.py` tests it). `check/sound_check.py` compares the functions before and after on this PC over random and sound-like inputs;
`--time` gives the time of a call on this PC.

## A finished lift with cheaper accesses and today's header: `tighten.py` and `rebuild.py`

`rt.h` and `rt_vec.h` can change without a new lift: the helper names the units use stay the same. `rebuild.py` compiles
the units of a finished lift with the header of this checkout and packs a dist folder; `tighten.py` first writes a copy
of the units whose accesses use the cheaper forms of `rt.h` (docs/recompiler.md, "Access forms").

```
python tools\lift-win\tighten.py <lift>\<stem> <lift input>\<stem>.exe <tight> [--replace <variant units>]
python tools\lift-win\rebuild.py <work> <base dist> <new dist> --units <lift>\<stem> --units <variant units> --units <tight>
```

The folders after `--units` are layers: the lift's own folder gives `table.c` and `rt_unit.c`, a later folder replaces
units of the same name. A second run in the same work folder compiles only what changed, so a unit with a title patch
costs a minute, not the whole build. `--drop=-DRT_TSO_ALL` gives the build without ordered stack accesses. Both tools
print counts; `tighten.py --self-test` checks its rules on small texts, and it never writes a unit whose replacements
cannot be undone to the input.

## Our changes to the title's streaming thread: `stream_patch.py`

The thread that loads streamed textures and geometry sleeps on an event only while no request waits for memory. On the
phone the lowered budget is used up during play, so a request always waits, and the thread repeats the same refused
requests and the same walk over all groups 600 to 700 times a second. `stream_patch.py` writes four changed units:

```
python tools\lift-win\stream_patch.py <units> <lift input>\<stem>.exe <patched>
python tools\lift-win\rebuild.py <work> <base dist> <new dist> --units ... --units <patched>
python tools\lift-win\check\stream_check.py <units> <patched> <check folder>
```

`stream_patch.h` holds the code and says what each change does. In short: a request that must be refused is refused
before the title maps a part of it and unmaps it again; a pass that changed nothing waits for up to 4 ms in steps of
1 ms, and ends the wait when the manager's event is signalled, an object is marked, a read finishes, memory is freed or
a group is added; the two walks skip groups they would leave as they are. `BAREMETAL_STREAM_WAIT_MS` sets the wait;
unset or 0 gives the title's own loop. The tool checks a digest of the title's functions the changes were derived from.
`check/stream_check.py` runs the changed functions beside the unchanged ones on this PC, with models in place of the
functions they call.

The fourth unit, and a line in the third, change why requests are refused at all. In every pass the title gives its textures the highest levels
the budget has room for (f_3e44840), so the free room it aims at is 0: on a place that wants more than the budget the
next request of any kind is refused, a level is lowered for it, given back two pictures later, and raised again with the
first room there is. With `BAREMETAL_STREAM_MARGIN_MIB=32` the fit leaves 32 MiB free, counts what waiting jobs will give
back as free, and leaves the levels alone while the room is within 16 MiB of that. It still fits at once when a request
was refused, under the title's pressure state, and otherwise at least every 8 pictures, so that levels follow the view.
Unset or 0 gives the title's own fit. The price is texture detail worth 32 to 48 MiB of the budget, and what else the
title then finds room for. One thing larger than the margin still needs the title's pressure state, as without it: the
check's `large` cases show both.

The title makes no fit at all while no level is lowered, unless its pressure byte is set, and that byte can stay clear
while a full pool refuses for minutes. With the margin the first fit comes as soon as less than half of it is free.

Two units hold this: `--only tu_00003.c,tu_00167.c` writes just these, for a lift whose other units stay as they are. A
unit that has an earlier form of the changes (`hot_patch.py` keeps them) gets the new one in its place.

## The title's garbage collector: `gc_patch.py`

**Every lift made with `BAREMETAL_LIFT_ABI_SPILL` needs this change.** The title's script machine moves young objects.
Its native code may hold a pointer to one over an allocation, because the collector first looks through each thread's
stack and registers and leaves alone what they point to. With the option a caller's rbx, rsi, rdi and r12-r15 stay in
arm64 registers and on the host's stack, where the collector does not look: the object moves, its old place is cleared,
and the caller goes on with the old address. Seen on the phone while a save was loading (a read of 0x6c in `f_53c7f30`,
three starts, each with the object of r12 at its new place already).

```
python tools\lift-win\gc_patch.py <units> [<other patched units> ...] <lift input>\<stem>.exe <patched>
python tools\lift-win\rebuild.py <work> <base dist> <new dist> --units <units> [--units ...] --units <patched> --reuse <lift folder>
python tools\lift-win\check\gc_check.py <base dist>\lib<stem>.dylib <new dist>\lib<stem>.dylib <lift input>\<stem>.exe <check folder>
```

A thread that writes itself down for the collector now also keeps the words of its host registers and host stack that
can be pointers, and the collector pins what they point to, by the title's own functions (`gc_patch.h`). Nothing else
changes, no switch belongs to it, and it needs nothing new of the app. `check/gc_check.py` runs the arm64 code of both
finished libraries with a made-up heap: the one before must lose the object as on the phone, the one after must keep it.

## Long steps of the title's world: `step_patch.py`

The host can let the title's world step by the time a frame took, up to 250 ms (`BAREMETAL_WORLD_STEP_MS`,
`crates/baremetal-hle/src/modules/title_clock.rs`). The title's own longest step is 1/15 s, and three of its functions are
only right for short steps: they go a rate times the step of the way to a goal, without a limit.

- f_102ffa0 takes a point it keeps for each person 18 times the step of the way to its goal. Past 1/18 s the point
  passes the goal; from 1/9 s on it never comes to rest and swings by 0.75 around its goal in every frame.
- f_4b4fc60 turns whoever follows a line of points 10 times the step of the way towards the line's direction. Past
  1/10 s the heading passes the line; from 1/5 s on it lands as far on the other side, or further, in every frame.
- f_2c8fe70 keeps a direction and takes it 10 times the step of the way (2 times for some) to where its owner looks and
  goes. Past 1/10 s it passes that; from 1/5 s on it hardly settles, and at 1/4 s it swings by 34 degrees to either side.

`step_patch.py` writes the three changed units:

```
python tools\lift-win\step_patch.py --units <units> [--units <other patched units>] <lift input>\<stem>.exe <patched>
python tools\lift-win\rebuild.py <work> <base dist> <new dist> --units ... --units <patched> --reuse <work of the base's build> --as-reused
python tools\lift-win\check\step_check.py --units <the same folders> <patched> <lift input>\<stem>.exe <check folder> --dylib <new dist>\lib<stem>.dylib
python tools\lift-win\check\step_objects.py <a unit's object in the base's build> <work>\obj\<the unit>.o   (a pair a unit)
```

`step_patch.h` holds the changes: the share of the way is min(1, rate * step). The smoothing is the same up to 1/18 s,
bit for bit, the turn and the direction up to 1/10 s, which is every step the host gave until now; beyond that the value is at its
goal after the frame, which is what the title's own code gives at just that step. Between 1/18 and 1/9 s the title's
smoothing passes the goal and swings back to it over some frames; the changed code does not. The changed library exports
`rt_step_most_ms` (250), and the host asks only a library that has it for a step over 100 ms: with any other library a
longer step asked for is cut to 100 ms, with a line in the log.

The tool checks a digest of the title's functions and of the constants the changes rest on, takes a unit in the
lifter's, `tighten.py`'s or `hot_patch.py`'s form, and stops unless the product of step and rate is there once and is
used as the share of the way (`check/step_patch_test.py` tests the refusals on text written for it).
`check/step_check.py` runs the title's own x86-64 code, its lifted C and the changed lifted C on this PC, with models in
place of the functions they call: the lifted C is the title's code bit for bit, the change is the unchanged code
wherever rate * step is 1 or less, and beyond it the title's code at the step that is the whole way; frames in a row
show the swing before and the rest after. Given the unchanged units for both sides, or units that lack one of the changes, it fails. With `--dylib <the finished
library>` the arm64 code of the three functions and of the two below them is taken out of the library, written as C
instruction by instruction (`check/a64run.py`'s reading) and run as one more side of every case, which must give the
changed lifted C's bytes: what is compared is what ships. Given the library without the changes it fails.
`check/step_objects.py` says what the changes did to the three objects: one function each, a compare and a select.
`check/a64run.py` now follows every island the linker puts in front of a far function (it read only the first one behind
a name, and stopped a case at a call through a later one).

`rebuild.py --reuse` may be given several times, for a base that itself reused another build's objects: the first folder
that has a unit's object gives it. `--as-reused` compiles a changed unit with the header and flags of the build that
made its base object, so that the object differs only where the unit's text does: without it the unit gets this
checkout's header, and every function that uses a helper the header has changed since comes out different.

## An entry probe in a few lifted functions: `probe.py`

`probe.py` makes a dist folder in which a few lifted functions log their guest registers, and memory reached from
them, when they are entered. Only the units that define those functions are compiled again, with `-DRT_PROBE`;
nothing is lifted, and the lift and the folders the base was built from are only read:

    python tools/lift-win/probe.py D:\bmvi\lift-work\lift D:\bmvi\lift-work\dist-p2048-fence ^
        D:\bmvi\lift-work\probe-7645f0\work D:\bmvi\lift-work\probe-7645f0\dist ^
        --rva game_scarlett_master:7645f0 --overlay D:\bmvi\lift-work\p2048\a\build ^
        --base-build D:\bmvi\lift-work\p2048-fence\a

`--base-build` is the work folder of the `recompile.py` run that made the base dist folder: the probed units are
compiled with its flags (here `-DRT_LOCK_FENCE`) and linked with its objects. Each unit gets the `rt.h` block
between `RT_PROBE begin` and `end` after its `#include "rt.h"`, and `RT_PROBE_ENTRY(<rva>)` first in each listed
function. The tool stops unless the base's objects, linked here, give the base image byte for byte, and unless
the new object differs from the base's only in the listed functions (each calling `rt_probe_hit`) and the
probe's own functions. A listed function gains one call at entry; every other function's code is unchanged.

At run time (`baremetal.env` on the phone) the probe logs nothing unless `BAREMETAL_PROBE` names the function:

    BAREMETAL_PROBE=7645f0:rcx+0x340:0x18,7645f0:rcx+0x348*:0x40,7645f0:rcx+0x350*:0x40,7645f0:rcx+0x348**,7645f0:rcx+0x350**
    BAREMETAL_PROBE_WHEN=unreadable
    BAREMETAL_PROBE_HITS=8

An item is `<rva>` (the registers and `[rsp]`, the return address) or `<rva>:<expr>[:<len>]`, which adds `<len>`
bytes (default 8, at most 0x100) at `<expr>`: a register, then any of `+<n>`, `-<n>` and `*`, where `*` reads
the qword at the address so far (a pointer to follow). Memory is read through the kernel, so an unmapped address
is logged as unreadable instead of faulting, and a null pointer followed as null. With
`BAREMETAL_PROBE_WHEN=unreadable` a hit is logged only when one of its items has an address that cannot be read:
for a function entered often (a destructor), the call that would fault is the one logged. Each function logs
its first `BAREMETAL_PROBE_HITS` hits (default 8) to stderr, which is the run log: `probe: f_7645f0 hit 1 of 16, cpu ...: rax=... [rsp]=image+0x7645a0`, then one
`probe:   <item> at <address> <qwords>` line per item.

`check/probe_test.py` tests both halves on a unit written for it: compiled for the phone, only the listed
function changes; run on this PC, the log has the registers, a pointer followed, a null one, the hit limit and
the items it cannot read, and with `BAREMETAL_PROBE_WHEN=unreadable` only the calls with an unmapped pointer.
Measured 2026-12-15 for f_7645f0: one unit (`tu_00016.c`, 2,027 functions) compiled in 121 CPU s, about 4
minutes in all with the control link and the new link.

## Display values baked into the lift

`lift_input` bakes `BAREMETAL_OUTPUT`, `BAREMETAL_UPSCALER`, `BAREMETAL_RENDER_SCALE` and the watchdog
patch into the main executable; a run that asks for other values needs another lift (the changed units
only). The phone lift uses the GPU track's `crates/baremetal-metal/ios/phone-defaults.txt`:
`BAREMETAL_OUTPUT=1280x720`, `BAREMETAL_RENDER_SCALE=0.5`, and the title's own upscaler
(`BAREMETAL_UPSCALER=6`, the script's default). They are recorded in `<lift>\.settings`.

## Where the phone's CPU time goes: `check/metrickit_profile.py`

When the app has used 90 s of CPU within a few minutes, iOS writes a `metrickit-diagnostics-*.json` with
`cpuExceptionDiagnostics`: a sampled call tree of the whole process, which the app uploads beside its logs. The
script names those samples:

    python tools/lift-win/check/metrickit_profile.py "D:\bmvi\lift-work\dist-p2048-fence;<folder with BareMetal>" ^
        <report.json> [<report.json> ...] [--pcs]

The first argument holds `;`-separated folders. It finds each frame's binary by UUID among their Mach-O files (a dist
folder of the lift, and the app's `BareMetal` taken from the .ipa of the same build), and names the frame after the
nearest symbol: a lifted `_f_<rva>`, a runtime function or a host Rust function. It prints samples by binary, self and inclusive samples by function, and the callers of the top
functions. `--pcs` also classes each leaf sample in a lifted image by the instruction at the pc: a barrier, an atomic, an
acquire or release access, a plain load or store with its base register (`sp`, or the `Cpu` pointer), `yield` or other.
`--self-test` builds a two-function dylib and a report for it. Keep its output with the logs, outside the repo.

## Integer helpers in clang's vector types: `RT_GV`

`rt_vec.h` writes 40 integer helpers with clang's target-independent vector types and builtins (adds and subtracts with and
without saturation, `pmullw`, `pmulhw`, `pmulhuw`, `pmulhrsw`, `pmaddubsw`, `pavgb`/`w`, min/max, compares, packs to bytes, byte and
word unpacks, word shifts). They compile to NEON on the phone and to SSE on this PC. The scalar loops took 27-112 arm64
instructions each; these take 6-16. The scalar bodies stay as `<name>_scalar`. `-DRT_SCALAR_INT_HELPERS` keeps the
scalar ones, and then a unit compiles to the objects it gave before (checked on bink's unit). `tests/vec_generic.rs`
compares the two forms bit for bit, at -O2 and -O1, over edge and random inputs. `diff_vex` and `diff_forms` compare
the lifted helpers with the CPU. A change to `rt_vec.h` changes `rt.h`, so the next `lift_win.py` run compiles every unit again.

## Lifted `monitorx`/`mwaitx`, and a lift with them changed in one unit

`monitorx` calls `rt_monitorx(rax)`, which records the 8-byte word there. `mwaitx` calls `rt_mwaitx(ecx, ebx)`, which
parks until that word changes or its timer runs out. The timer is ebx rdtsc ticks (nanoseconds) when ecx bit 1 is
set, and at most 1 ms. On the phone it parks in `os_sync_wait_on_address_with_timeout`; where that is missing it
naps. The lifted unit declares both helpers itself, so `rt.h` does not change. The title has them in one function
only, its wait for a GPU fence value (f_4fb0ad0), and only that unit compiles differently.
`dist-aw-p2048-fence-mw` is `dist-aw-p2048-fence` with this change. It was built without `lift_win.py`, as follows:
- The main image was lifted again into a scratch folder. All 281 other C files matched `lift-aw`'s.
- As controls, the old unit compiled with the fence build's flags gave its object byte for byte, and the base
  objects linked again gave the base image byte for byte.
- The one new object was linked in. `librt.dylib` was rebuilt from `rt_host.c`, and the HEAD runtime linked the
  same way gives the base's byte for byte. It adds two exports.
- The other 16 dylibs are the base's.

## Differential tests on this PC

`crates/baremetal-recomp/tests/win-compat/README.md`: the same snippets as on the Mac, with the real
CPU as the oracle instead of Rosetta 2.

### One function of the title against its x86 code: `check/fndiff.py`

The snippet tests check instruction forms. `check/fndiff.py` checks whole functions of a built lift: a function
and every function it calls directly, as lifted C, against the title's own x86-64 code on this PC's CPU.

    python tools/lift-win/check/fndiff.py D:\bmvi\lift-work\lift-aw D:\bmvi\lift-work\fndiff\aw ^
        4d9da60 50f6bb0@71bfd00:100 --cases 1000 --timeout 100 ^
        --define RT_TSO --define RT_LOCK_FENCE --include D:\bmvi\lift-work\p2048-fence\aw\rt_flag.h

How a run is set up:
- **The image.** It is laid out by RVA and mapped at its preferred base. Every IAT slot points at an address of its
  own that is not mapped.
- **The original build.** `check/fndiff_driver.c` calls the x86 code at its address.
- **The lifted build.** The same driver is built with `-DLIFTED`. It links the function's direct-call closure, taken
  from the lift's units with the lift's own `rt.h`, a dispatch table of just those functions, and the crate's runtime
  with the `tests/win-compat` shims. The defines are the build flags the phone build used.
- **The cases.** Both builds run the same cases. A 4 MiB arena at a fixed address holds random words: pointers
  into it, small numbers, zero, and words related to one just before them (equal, one more, 0x800 more), so that
  checks like "a sequence word equals the position plus one" are met. Global ranges given after `@` are filled the
  same way. The four argument registers get arena pointers. The stack is zeroed.
- **The output.** One line per case: how the case ended (returned and with what, faulted where, called an address
  outside the closure or an import, trapped, timed out), and every page of the image and the arena it changed, with a
  hash of each. A fault is compared by its code and address, not its access kind: an x86 read-modify-write
  instruction faults as a write, while its lifted C loads first and faults as a read at the same address. A call to
  a non-canonical address faults on x86 with address -1, and the lifted runtime reports the call: these match.
- **The environment.** The two builds are two processes, so for the length of a case both read the same TLS array
  (the arena's start) and fixed process and thread ids, and the function starts with rax 0.
- **Stability.** Each build runs the cases twice. A case whose two runs of one build differ (it reached memory outside
  the arena and the image, which the process may or may not have mapped, or it depends on timing) is left out and
  counted as unstable.
- **What a difference means.** A line that differs between the builds is a lift bug, with two exceptions, counted
  apart: a call into image code outside the closure, which the lifted build reports as a call and stops; and a fault
  at an address outside the arena and the image, where the two programs have different memory mapped (their heaps,
  their own code). A load through a non-canonical pointer is reported by Windows as a fault at -1 or, for some
  instructions, with access 3 at 0: these match.

What it does not check:
- concurrency: there is one thread, and the memory order the phone build gives is not exercised;
- paths the generated memory does not reach: the report gives the end counts per function;
- the process's own TEB and TLS: the lifted build gets the same TEB, but a TLS block's contents can differ.

A bug planted in the lifted C (one constant of `f_4d9da60`) shows as differing lines in the cases that reach it.

`FNDIFF_NUMBERS=1` in the environment fills memory with ordinary finite floats only. A function of vector code that
differs on random words and not on these differs in which NaN it hands on, not in its numbers.

### The arm64 code of two dylibs against each other: `check/a64run.py`

`check/fndiff.py` runs the lifted C as x86 code. `check/a64run.py` runs the arm64 code of the linked dylibs on this PC:
it writes each arm64 instruction of the functions asked for (and of what they call) as C and runs that on the cases of
`check/fndiff_driver.c`. Use it before a new lift dylib ships, with the shipping one as A:

    python tools/lift-win/check/a64run.py <lift input exe> <work folder> <shipping dylib> <new dylib> ^
        --table <units>\table.c --list <file of rvas> --cases 400 --closure 700 --jobs 6

Per function it prints how the cases ended, where A, B and the title's x86 code differ, and the instructions, barriers,
loads and stores both dylibs executed. "A = B, x86 not" is a difference the shipping dylib has too (mostly cases where a
call leaves the functions translated, faults after different partial writes, and signalling NaNs). It exits 1 when B
differs from A and does not side with the x86 code. It says nothing about time or about the order other threads see.
Allow a minute of clang per hundred functions and side at 8 jobs.

### A finished library against its DLL: `check/dll_run.c`

`check/dll_run.c` plays real clips through the video decoder DLL and prints a hash of every decoded picture, of the sound
and of the picture copied out. Built three ways it runs the DLL's own x86-64 code (`-DORIG`), the lifted C (`-DLIFT`), or
the arm64 machine code of the finished library (`-DARM`), which `check/a64_to_c.py` translates to C instruction by
instruction. So what is compared is the file that goes to the phone, not a build that resembles it.

    clang --target=x86_64-pc-windows-msvc -O2 -w -DORIG dll_run.c -o orig.exe
    python a64_to_c.py <libname.dylib> lib.c -v
    clang --target=x86_64-pc-windows-msvc -O1 -fno-strict-aliasing -w -mcx16 -msse4.1 -DARM -I . dll_run.c lib.c -o arm.exe
    clang --target=x86_64-pc-windows-msvc -O2 -w -mcx16 -msse4.1 -mf16c -DLIFT -DRT_TSO -DRT_NEON_HELPERS ^
        -isystem ..\..\..\crates\baremetal-recomp\tests\win-compat -I <folder of the lift's rt.h> dll_run.c <tu_*.c> <table.c> win_compat.c -o lift.exe
    orig.exe <dll> <file> <start> <end> 40 threads=2            and the same for the others (arm.exe also takes dylib=<path>)

- An output counts only if it has picture lines: two programs that both stop at once print the same line too.
- Compare without `mem=1`, unless `threads=0`, and even then the reading thread can be at another place in one run of many.
- Plant a fault now and then. Two of the four tried on the decoder changed no picture, for a reason: it averages only
  even numbers, so the rounding of `vpavgw` cannot show, and its filters never reach the saturation of `vpmaddubsw`.
  Pictures do not prove a helper; `check/vec_arm64.py` does.
- The PC orders memory more strictly than the phone. Nothing here tests order.
- `prof=1` counts instructions, barriers and ordered accesses for each function of the arm64 code.

`check/vec_arm64.py <work folder>` runs the arm64 code of the integer vector helpers against this PC's SSE instructions:
edge values and random bits, every word in every lane for the packs, and all 2^32 inputs a result word of `vpmaddubsw`
depends on.

## The hot units

`hot_patch.py <out> --units <layer> ... [--only a.c,b.c] [--skip vector]` rewrites units of lifted C: plain 128-bit
accesses to the stack, tables for sparse switches, a yield in the title's job queue (`BAREMETAL_QUEUE_YIELD=0` spins as
before), and, unless `--skip vector`, one barrier for a run of 128-bit accesses. That last rule gives up the order among
128-bit accesses and float loads themselves; the order to whole-number accesses, calls and locks stays. `crt_patch.py`
does `memcpy` and `memset` of vcruntime140. Rebuild with `rebuild.py --units <out>`.

Checks: `hot_patch.py --self-test`, `check/jump_check.py` (every table against its switch), `check/queue_check.py`,
`check/crt_check.py`, `check/a64run.py`. An order file must name the per-unit helpers (`_nl_*`, `_nh_*`, `_h_*`,
`_nanfix*`) too: left out, they end up out of a call's reach and each call to one goes through a stub.

## Measured (2026-12-10, this PC, 6 jobs beside other work)

| | |
|---|---|
| lift, 17 images | about 2 minutes (the main executable: 440,610 functions, 280 units, 1.7 GB of C) |
| compile, main executable | 5.55 CPU-hours, 1 hour wall; mean 71 CPU s a unit, slowest 178 s; 1.46 GB of objects |
| compile, 16 DLLs | 325 CPU s |
| link (`ld64.lld`) | 3 to 6 s for the main image, under a second for each DLL |
| `libgame_scarlett_master.dylib` | 1,323,289,832 bytes; 1,285,853,404 of code; 18 imported symbols |
| all 18 dylibs (`--dist`) | 1,348.6 MB |
