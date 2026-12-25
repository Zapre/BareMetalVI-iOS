# tools/phone-swap: replace packed archives on the phone, with a way back

`swap.py` replaces archives in the app's `bootpack` folder over USB, while the game is closed. It was made because the
phone has no room for a second copy of the whole game, and because a broken cable must never leave a set that is half
old and half new.

- `make` writes a plan on the PC: which archive becomes which, what fits, what is short. It changes nothing.
- `look` compares the phone with the last receipt. `saves` copies the game's saves to the PC.
- `next` writes the archives of the plan one after another, reads each back in full, and only then renames it in.
- `back` brings the old files in again. `delete` is the only command that deletes, one archive at a time, by name.

The whole list is in the head of `swap.py`. The connection is [tools/ios/usb](../ios/usb/README.md). `folder_phone.py`
plays the phone with a folder on the PC, and the tests use it to break every step:

```
cd tools/phone-swap
python -B -m unittest test_swap
```

Receipts go to `PHONE_RECEIPTS` (default: `BareMetalVI-iOS-work/phone-files` in your home folder), or to `--store`.
