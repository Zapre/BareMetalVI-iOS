# `BAREMETAL_WIRED_ROOM_MB`

Wired memory is the whole phone's, not only ours. Past `BAREMETAL_TEXTURE_WIRED_CEILING_MB` it counts as too much, and we
give textures and other things back for it. With this switch it counts only as far as the phone is short of memory.

## Default

Off: every byte past the ceiling counts, as before.

## Values

The MiB that are to stay free or in file pages on the phone. Use `1280`, with a ceiling below 8,192 (without a ceiling of
its own a phone has 8,192, and the switch changes nothing there but the answer to a warning). Unset, `0` or no number: off.

## The rule

The system is asked at most twice a second, once for all readers (`baremetal_metal::wired_room`). What counts of the
wired memory past the ceiling is the larger of

- what is short: this many MiB, less the free pages and the file pages (pages read ahead are in both, and count once);
- what is past 8,192 MiB.

For 60 s after the GPU failed a command buffer for want of memory all of it counts, as without the switch.

While none of it counts, nothing that was made smaller comes back, and the budget of
[`BAREMETAL_STREAM_GROW`](BAREMETAL_STREAM_GROW.md) goes neither up nor down.

After a memory warning of the system shown textures give what is short and no more, the longest unnamed first, after what
nobody sees. Short is what the phone lacks of this room, or what the app lacks of 1,536 MiB below its own limit, whichever
is more: iOS warns an app at four fifths of its limit too. After a failure of the GPU or a refused allocation all shown
textures are made coarse, as without the switch.

## In the log

One pair of lines when some of it does not count, at most once a minute (here made from the rows of a run):

```
foreign memory: the phone's wired memory went from 5752 to 7197 MiB, past the ceiling of 7168, with 2200 MiB still free or in file pages (1280 are to stay): 29 MiB of it do not count as ours. Our own graphics memory is 2408 MiB (BAREMETAL_WIRED_ROOM_MB)
foreign memory: over, 1 time(s), 10 s in all: the phone's wired memory was 5752 MiB before, 7448 at the most and is 4110; our own graphics memory was 2408 MiB and is 2279; 1949 MiB were free or in file pages at the least. Without BAREMETAL_WIRED_ROOM_MB up to 280 MiB more would have counted as ours
```

## Why 1280

On 23 December 2026 (build 2141) wired memory rose 13 times by 1.0 to 1.8 GB for 5 to 30 s when iOS loaded its own language
model. In the five-second lines the phone kept 1,997 MiB or more with a streaming budget of 2,048 MiB, 1,232 with 3,072.
In six runs of 15 to 19 December the GPU failed for want of memory. The lower of the two lines around the first failure had
728, 920, 964, 1,067, 1,304 and 1,809 MiB; the last one is why a failure itself makes all of it count. Builds of 20 and 22
December stood at 638 to 1,061 for minutes without a failure.

## Effect

Not measured on a phone yet. Replayed on the logs of ten runs of 23 December: memory counted as too much 9 times before,
once with the switch (`light-2`, where iOS warned as well). In the four older runs with a failure in which it counted before
the first one, it still does, 1 to 18 s later.
