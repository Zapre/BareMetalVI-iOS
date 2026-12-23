# gpk-check

The phone's pack reader (`crates/baremetal-hle/src/modules/gpk.rs` and `gpk/`), built for the PC as it is, to prove
offline game files before they are copied to a phone. `baremetal-hle` itself does not build on Windows; this program
takes the reader's source files with `#[path]`, so there is no second copy that could drift.

```bash
cargo build --release --locked --offline --manifest-path tools/gpk-check/Cargo.toml
gpk_check <pack.gpk> <overlay.gpk.more> <original archive> [<threads>] < commands
```

The reader runs in its offline mode: `.gpk.add`, `.gpk.more` and `.gpk.extra` are taken from beside the second path
(a layer that is not there counts as absent), nothing is fetched and no file is written. The commands are in the head
of `src/main.rs`: a range must be missing at a given first byte, or must equal the original archive, read plain,
decoded, or as a span in windows that cross every record boundary. The last line is `ok ...` or `FAILED ...`; the
lines before it are what the reader logged, so a layer it refuses or a torn tail does not pass unseen.

`cargo test` here also runs the reader's own unit tests, which nothing else can run on Windows.

`echo whole | gpk_check ...` checks a pack of a whole archive without a list of commands: every byte range and every
stream the pack keeps must equal the original's, every row it gave up on purpose (LOSSY, DROPPED, REPLACED, MOVIE) must
answer both kinds of request, and a missing range fails. `tools/gpk-pack/make_set.py` makes a set of packs and
runs this on each of them.

The program needs your own copy of the game. Packs, layers and command lists are game data: they stay outside the
repository.
