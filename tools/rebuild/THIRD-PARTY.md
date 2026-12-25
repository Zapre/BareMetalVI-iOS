# What others made

The builder uses the work of others. Only the two fonts and the text files of their licences lie in this repository. Everything else is fetched by whoever
builds, from the places named here. Whoever hands a ready folder on hands these programs on with it and has to add their licence texts; for the packages of
Python they are in the `dist-info` folders, which `gather.py clean` leaves in.

## In the ready folder

| What | Version | Licence | Where from | Used for |
|---|---|---|---|---|
| Python | 3.14.6, Windows 64 bit | PSF License 2.0 | python.org | runs everything |
| numpy | 2.5.5 (round 1), 2.4.3 (round 2) | BSD-3-Clause, parts 0BSD, MIT, Zlib, CC0-1.0 | PyPI | tables of the packs |
| zstandard (python-zstandard, with zstd) | 0.26.0 (round 1), 0.25.0 (round 2) | BSD-3-Clause | PyPI | packing |
| deflate (with libdeflate) | 0.9.0 | MIT | PyPI | checks that a stream comes out as the game has it |
| libdeflate.dll | build of MSYS2 (GCC 16.2.0); the file does not name its version | MIT | packages.msys2.org, `libdeflate` | the same, in round 2 |
| opus.dll | the one in PyOgg 0.6.14a1 (`win_amd64`); it calls itself "libopus unknown" | BSD-3-Clause | PyPI, `PyOgg` | sound |
| vcruntime140.dll, vcruntime140_1.dll, msvcp140.dll | of the Windows it is put together on | Microsoft's terms for the Visual C++ runtime | Microsoft Visual C++ Redistributable | the programs in C++ and Rust need it |

SHA-256 of the two libraries the present files were made with:

- `libdeflate.dll` `61671be77b3b07ca277133bfce291b1eec356aae42a09ae9c9a40ba31589008e`
- `opus.dll` `5fa25b62f72f880acf420120d8ca32d31997620cadaab26ae798d13355012d1b`

## Built into our programs

| What | Version | Licence | In |
|---|---|---|---|
| bc7enc_rdo by Richard Geldreich (`ert`, `rgbcx`, `bc7decomp`) | commit `b9438627eef73a1157e84201b6fa6eb2ffd6d9f0` of github.com/richgel999/bc7enc_rdo | MIT or public domain | `bcert.dll` |
| intel_tex_2, with Intel's ISPC Texture Compressor | 0.4.0 | MIT or Apache-2.0; the compressor MIT | `halfpack.exe` |
| ispc_rt | 2.0.4 | MIT | `halfpack.exe` |
| bcdec_rs | 0.2.1 | MIT | `halfpack.exe` |
| flate2, miniz_oxide | 1.1.11, 0.9.1 | MIT or Apache-2.0 (miniz_oxide also Zlib) | `halfpack.exe` |
| rayon | 1.12.0 | MIT or Apache-2.0 | `halfpack.exe` |
| rustls, with ring | 0.23.49, 0.17.14 | Apache-2.0, ISC or MIT; ring Apache-2.0 and ISC | `BareMetal VI Setup.exe`, for the cable |
| sha1, sha2, zlib-rs, windows-sys | see `Cargo.lock` | MIT or Apache-2.0; zlib-rs Zlib | `BareMetal VI Setup.exe`, `gpk_check.exe` |
| libdeflate, zstd | in `crates/`, with their licence files | MIT; BSD-3-Clause | `gpk_check.exe`, `dump.exe` |

The two `Cargo.lock` files under `stage1/ttsynth` and the one in the root name every crate with its exact version.

## In this repository

| What | Licence | Where |
|---|---|---|
| Font Antonio | SIL Open Font License 1.1 | `apps/baremetal-setup-pc/web/fonts/display.woff2`, `OFL-Antonio.txt` |
| Font Hanken Grotesk | SIL Open Font License 1.1 | `apps/baremetal-setup-pc/web/fonts/text.woff2`, `OFL-HankenGrotesk.txt` |
| Tables of the BCPack format | not ours; [docs/asset-policy.md](../../docs/asset-policy.md) says why they are here | `crates/baremetal-formats/src/bcpack-tables.bin` |

The layout of the sound files was learned from vgmstream (`awc.c`, ISC licence); no code of it is here.

## To build it, not handed on

- The Rust of `rust-toolchain.toml` (MIT or Apache-2.0)
- Visual Studio 2022 or its Build Tools (Microsoft's terms)
- Pillow, only for `pack_setup.py --icon` (MIT-CMU)
- Apple's Metal Shader Converter 4.0.3, only to prepare graphics programs. Everybody installs it from Apple; Apple's files are never put here or into a folder that is
  handed on.
