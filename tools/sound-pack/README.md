# sound-pack

Makes the sound of a finished phone pack smaller: Opus streams are encoded again at a lower rate, in the title's own
container, packet for packet at the same place in time. Runs on the PC; the app reads the result as it is.

```bash
# 1. encode: INDEX has one line per sound file, {"off", "size", "cats": {"sfx/Opus-VBR/48000/2ch": [...]}}
python -B awc_reencode.py batch INDEX.jsonl ORIGINAL OUTDIR --dialogue-kbps 6 [--multi-kbps 24] [--seconds N]
# 2. put them into the pack (IN is only read; stops and goes on)
python -B sound_pack.py IN.gpk ORIGINAL OUT.gpk --awc OUTDIR [--seconds N]
# 3. prove it, with ../gpk-check
echo whole | gpk_check OUT.gpk OUT.gpk.more ORIGINAL 4
gpk_check OUT.gpk OUT.gpk.more ORIGINAL 4 < OUT.gpk.new.cmd      # the reader gives the encoder's files
sound_check OUT.gpk ORIGINAL 4 < OUT.gpk.new.cmd                 # lengths, blocks, levels and clicks, by the phone's decoder
# 4. files sound_check refuses: take their lines out of OUTDIR/manifest.jsonl, encode them at a higher rate, exchange them
python -B sound_patch.py OUT.gpk ORIGINAL --awc OUTDIR OFFSET ... [--original OFFSET ...]
python -B test_sound_pack.py                                     # no game data
```

- Rates are per channel: effects and music in one stream 12 kb/s, music in several streams 24, speech 6. A stream whose
  1/3-octave levels come out more than 3 dB off on average gets two and three times that, or stays as it is.
- A looping effect keeps the rate of the original in the few packets around both ends, and its first packet needs none before it:
  or the coding errors of the two ends meet in a click each time round.
  In the head the loop's start counts one channel, the length all of them.
- Containers with header flag 0x400000 (one more word in the head: where their second part begins) are not touched.
- The encoder needs libopus (`LIBOPUS`, a path to the library), numpy and zstandard.
- What goes in and comes out is made from your own copy of the game: it stays outside the repository.
