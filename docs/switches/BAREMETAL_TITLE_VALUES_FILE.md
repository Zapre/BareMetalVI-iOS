# `BAREMETAL_TITLE_VALUES_FILE`

A text file with more items for [`BAREMETAL_TITLE_VALUES`](BAREMETAL_TITLE_VALUES.md), read again in play when it
changes. The numbers can be tuned while the title runs, without a new launch or install.

## Default

On iOS `title-values.txt` in the app's Documents folder, elsewhere none. Without the file nothing happens.

## Values

- A path; one that is not absolute starts at the data folder (on iOS Documents).
- `off`, `0` or empty: no file is looked at.

`BAREMETAL_TITLE_VALUES=off` turns the file off as well.

## The file

One item or more on a line, written as in the switch; `#` starts a comment:

```
# cheaper frames, 23 December
rt_off=1
cascades = 0xF3          # the two near ones
lod0=0.8 lod1=0.8 lod2=0.8
@A95E010:f32=0.5         # any place of the title's writable data
reflections=title        # not the switch's: the title's own
```

An item here wins over the switch's item for the same place. The word `off` alone gives every place back to
the title while it stands in the file. When an item goes, or the whole file, the place gets the switch's value,
else the one the title had there.

The file is looked at every two seconds (one `stat`, on a thread of its own). A change counts when the file
stands the same at two looks on end, so that half of a copy is never taken: it takes effect after two to four
seconds. The log has one line for each change, and one warning for each item that cannot be used (the first 16). A file of more
than 64 KiB changes nothing; one that cannot be read just then is tried again at every look.

## Measured

Not on a phone yet.
