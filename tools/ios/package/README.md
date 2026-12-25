# tools/ios/package: the test app's package, from this source to a checked .ipa

| File | What it is |
| --- | --- |
| `package.py` | `build` makes the package, `repack` exchanges single parts of a finished one, `check` looks one over |
| `package.example.toml` | where the output, LLVM and the lifted libraries lie; copy it to `package.toml` (ignored by git) |
| `debug-settings.txt` | the settings the test app ran with on 25 December 2026, each with one line of explanation |
| `macho.py` | reads an iOS program or library: its name, what it needs, its exports |

The test app is the debug build of this port: it shows the start page with the checks and the log, takes all
`BAREMETAL_*` settings from a file, and writes detailed logs. It reads the game files on the phone only (`--offline`).

## Make it

First make the lifted libraries from your own copy of the game ([docs/ios.md](../../../docs/ios.md)). Then:

```powershell
copy tools\ios\package\package.example.toml tools\ios\package\package.toml     # and set your folders
python tools\ios\package\package.py build --dry-run                             # what it would do, what is missing
python tools\ios\package\package.py build
```

The result is `BareMetalVI-<build>.ipa` in your `out` folder, unsigned, with a receipt beside it: commit, SHA-256 of the
package, the program and each library. The build refuses a working tree with changes, because the receipt would name a
commit that is not what was built.

Then give the package to your signing service, install it, and copy `debug-settings.txt` to the app's folder on the
phone under the name `baremetal.env`.

## Repair one library

A new lift of one library does not need a new program:

```powershell
python tools\ios\package\package.py repack old.ipa --out new.ipa --library D:\bmvi\lift-work\dist\libgame_scarlett_master.dylib
python tools\ios\package\package.py check new.ipa --against old.ipa
```

The library must have the same name, need the same libraries and still export everything the old one did. Every other
file stays as it was, byte for byte, and so does the build number. A new program (`--program`) must be newer.

## What was tried

On 25 December 2026, with the real files on the PC: `check` passed the package that is on the phone (build
202612251054), and `repack` made it again from the build before it and the repaired library, with the same SHA-256.
The tests use invented packages and need nothing but Python: `python -m unittest discover -s tools/ios/package`.
