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

# whole_check

Is a folder of packs the whole game? It opens every archive of the original with the reader above and asks for
everything, in each shape the title uses: every zlib stream as a zlib request, every BCPack record of a `.ttpf` as a
BCPack request, and every byte as a plain read, in windows that cross every entry border. Requests go the way
`dstorage.rs` sends them (`request_view`, then a plain read of the packed bytes).

```bash
whole_check --packs <folder> [--packs <folder> ...] --game <original folder> --index <folder> --state <folder> \
            [--threads N] [--seconds N] [--only <part of a name> ...] [--allow <reduction,...>] \
            [--layers <folder>] [--unseen <folder>] [--sound <archive>=<folder>] [--deflate <libdeflate.dll>]
```

- `--packs`: the set. The first folder with `<archive>.gpk` counts; a pack without its `.done`, or with a marker of
  another size, is refused as the app refuses it. Layers are taken from beside the pack or from `--layers`.
- `--index`: packs whose entry tables name every zlib stream (the full index). A `.ttpf` uses the original's own
  record table for that. Bytes the index calls plain are still read, so a gap in the index cannot hide a gap in the set.
- `--state`: journals, one per archive. A run that was stopped goes on where it was; a changed file, option or tool
  version starts that archive again. `--seconds` ends a run cleanly.
- `--allow`: answers that are not the original's pass only as one of these: `texture-top` (a dropped level, rebuilt),
  `texture-blocks` (packed with loss), `texture-unseen` (levels the app never shows, answered empty; only streams
  listed in `--unseen`, one offset per line in `<archive with _ for />.txt`), `bvh-zero` (checked: only the tree's
  bytes are zero), `sound` (with `--sound`: checked against the encoder's file), `film`, `film-file` (a film that was
  cut out of the archive and is whole only in the film file). A reduced answer must also be the very one the pack in
  `--index` gives, so `--index` has to be the finished packs the set was made from; levels never shown must be zeros.
- `--films`: the film file that goes with the set. All its checksums are compared and each clip's first page is held
  against the original; a cut film passes only if this file holds that clip and the pack has its first 64 KB.
- `--deflate`: also give the reader a libdeflate 12 compressor. The app has none unless it calls `set_deflater`, and
  without one a plain read over a stream that is stored decoded fails (`needs-compressor`).

Output: a line per archive, then `COMPLETE`, `NOT COMPLETE` or `NOT FINISHED`; also in `<state>/verdict.txt`. The
exact list is `<state>/<archive>.missing.txt`: shape, original offset, length, reason. Exit status 0 only for
`COMPLETE`. What it cannot say: whether a rebuilt texture, a new sound file or a film is good enough to look at or
listen to, and whether the phone's decoder plays the film file. A set with `film-file` needs `films.bin`, `films.alone`
and `BAREMETAL_FILMS=on` on the phone too; `whole_set.py seal` puts the film file on its list. It holds about 200 MB of memory for each thread.

`whole_set.py seal` writes the list of the proven files with their SHA-256, `whole_set.py check` compares a receipt of
what is on the phone with it (see its head).
