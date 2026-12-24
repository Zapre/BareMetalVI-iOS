# `BAREMETAL_TRACE_GROUND`

Says what was wrong with the layers of the ground when the title composed its pages of them. A page is composed once and
kept, so a layer that is right a moment later does not mend it, and a trace of what is there after the submission does not
show it. This looks at the layers before the scan that repairs them, and again after the submission.

## Default

Off: the lists that ran are not kept for it, and nothing is read or written.

## Values

`1` turns it on. It works with [`BAREMETAL_TEXTURE_RECORDS`](BAREMETAL_TEXTURE_RECORDS.md) on or `0`: with `0` nothing
is repaired, and what it names is in the pages. It sees nothing with `BAREMETAL_TEXTURE_WORDS=0`.

The lines:

- `ground: table` once a table: its records, numbers and textures.
- `ground: record ... r=<record>:<old entry>-><new entry>` when the title writes other numbers into it.
- `ground: layer picture=... before|after r=<record> n=<entry> key=... address=... <size> f<format> dropped=<levels left off>
  uploads=... state=... was=...` when the state of a layer changes, `before` the scan or `after` the submission.
- `ground: pages picture=... submission=... pages=<composing draws> layers=<looked at> repaired: <state>=<n> ...; wrong:
  <state>=<n> ...` for a submission that composed pages while a layer was not right. `repaired` would have been in the pages without
  the scan; `wrong` is. It counts the layers of the whole table: which of them a page uses is in the title's own maps.
- `ground: 10 s: ...` the same counted, the layers' memory on the host (`host_mib`) and the trace's own cost.

The states: `emptied_as_covered`, `given_up`, `never_made`, `entry_empty` give black. `other_texture`, `old_texture`,
`written_not_read` (heard of, not read again yet) and `other_bytes_unheard` (no write was heard of) give another
texture's picture. `unfilled` gives black.

At most 6 lines a second; what is left out is counted, and kept for 15 s for the owner's mark (both sticks held in for a second),
which also writes every layer that is not right.

## Measured effect

None on a phone yet. It takes at most 600 microseconds a picture before the scan and about as much after a submission with
pages.

## Added by

The branch `energy/ground-swap`.
