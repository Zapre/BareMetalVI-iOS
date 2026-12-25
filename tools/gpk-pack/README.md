# gpk-pack: the game's archives, packed for the phone

The app does not read the game's own archives. It reads packs (GPK2), one for each archive, made on a PC from your own
copy of the game. The packs are game data: they stay with you and never enter this repository.

| step | tool | what it does |
|---|---|---|
| 1 | `pack.py` | every `.rpf` and `.ttpf` of the game becomes a pack, without losing a byte. Small, but slow to read on the phone |
| 2 | `make_set.py`, `repack.py` | makes from these the set for the phone: small blocks, and quick packing (zstd) for what a run reads most. Proves every pack |
| 3 | `whole_check` in [`tools/gpk-check`](../gpk-check/README.md) | says whether the set is the whole game |
| 4 | [`tools/phone-swap`](../phone-swap/README.md) | copies the set to the phone over USB, with checks |

```bash
set LIBDEFLATE=D:\bmvi\libdeflate.dll
python tools/gpk-pack/pack.py "<game folder>" D:\bmvi\packs --jobs 8
python tools/gpk-pack/make_set.py --game "<game folder>" --packs D:\bmvi\packs --out D:\bmvi\set --check <gpk_check.exe>
```

You need Python 3.12 or newer with `numpy` and `zstandard`, a libdeflate DLL, and `gpk_check.exe`
(`cargo build --release --manifest-path tools/gpk-check/Cargo.toml`). The game folder is only read. Every step can be
stopped and started again.

## Measured

On 25 December 2026, on one PC with 3 jobs: `pack.py` packed 11 small archives (0.21 GB of the game) in 1 min 46 s, and
`gpk_check` got every byte of them back. `make_set.py` made and proved a set from five of them (0.19 GB) in 1 min 44 s.
Nobody has run the lossless `pack.py` over the whole game in this form.

## The set on our own phone is smaller

The set we play with takes 121.9 GB (measured 25 December 2026). It was made with steps this folder does not hold in
full, and a set made only with the commands above will be larger:

- Large texture levels are left out and made again on the phone. The packer that chose them is not in the repository,
  because it depends on tables read out of the game. The app's reader still understands such packs.
- Levels no recorded run ever showed are answered with zeros (`unshown.py` makes that list from your own runs).
- Sound and films were packed again at lower rates ([`tools/sound-pack`](../sound-pack), [`tools/films`](../films)).

How large the lossless set of the whole game is has not been measured. Look at the size of the `packs` folder before you
plan the room on the phone.

## Tests

`python -B -m unittest discover -s tools/gpk-pack -p "test_*.py"` runs on invented files and needs no game.
