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

Nobody can tell whose the memory is, only how long it stays. All of it counts, as without the switch,

- once wired memory was past the ceiling for 60 s with no break of 5 s: that is more likely our own. The longest
  rise for iOS's model stood for 25 s in lines 5 s apart, 36 at the most;
- for 60 s after the GPU failed a command buffer for want of memory. That is taken as a sign of a shortage, not as proof:
  run 1797574374 failed 149 of them with 1,642 to 1,723 MiB wired and more than 5,000 available, where nothing is past the
  ceiling anyway.

While none of it counts, and for 5 s after, nothing that was made smaller comes back, and the budget of
[`BAREMETAL_STREAM_GROW`](BAREMETAL_STREAM_GROW.md) goes neither up nor down. One case is left out: a warning of the
system while the app itself has less than 1,536 MiB below its own limit takes back what nobody uses, as ever.

After a memory warning of the system shown textures give what is short and no more, the longest unnamed first, after what
nobody sees. Short is what the phone lacks of this room, or what the app lacks of 1,536 MiB below its own limit, whichever
is more (iOS warns an app at four fifths of its limit too), by the worst reading of the last 5 s. All shown textures are
made coarse, as without the switch, after a failure of the GPU, a refused allocation, or a warning with more than 8,192 MiB
wired.

## In the log

One pair of lines when some of it does not count, at most once a minute (here made from the rows of a run):

```
foreign memory: the phone's wired memory went from 5752 to 7197 MiB, past the ceiling of 7168, with 2099 MiB still free or in file pages (1280 are to stay): 29 MiB of it are not counted as ours, for 60 s at the most. Whose they are the phone does not say; our own graphics memory is 2408 MiB (BAREMETAL_WIRED_ROOM_MB)
foreign memory: over, 1 time(s), 10 s in all: the phone's wired memory was 5752 MiB before, 7448 at the most and is 4110; our own graphics memory was 2408 MiB and is 2279; 1667 MiB were free or in file pages at the least. Without BAREMETAL_WIRED_ROOM_MB up to 280 MiB more would have counted as ours
```

"Over" with "It is still past the ceiling and counts again:" at the end says why it counts from then on.

## With it: the last resort off

Set `BAREMETAL_COLD_HEAP_EVICT=0`. Leaving the line out is not enough: the app's `phone-defaults.txt` sets it to 1.

## Why 1280

On 23 December 2026 (build 2141) wired memory rose 13 times by 1.0 to 1.8 GB for 5 to 30 s when iOS loaded its own language
model. In the five-second lines the phone kept 1,997 MiB or more with a streaming budget of 2,048 MiB, 1,232 with 3,072.
In six runs of 15 to 19 December the GPU failed for want of memory. The lower of the two lines around the first failure had
728, 920, 964, 1,067, 1,304 and 1,809 MiB. Run 1797392410 is the last one, with 200 failures: there only the failure itself
makes all of it count. Builds of 20 and 22 December stood at 638 to 1,061 for minutes without a failure.

What is left is room against a failure, not against a slow spell. File pages are also those of our own pools: iOS takes
them for its model, and the title reads them back.

**The known bad case** is run 1797659158 (19 December): wired memory went from 5,912 to 8,561 MiB between two lines while
our own graphics memory fell. iOS warned and one command buffer failed, with 1,067 MiB available in the next line. Whose
memory it was is not known. No rule can act before a jump of 2.6 GB: what is past 8,192 MiB counts, and the failure and
the warning make all shown textures coarse.

## Effect

Not measured on a phone yet. Replayed on logs of 23 December, by the best and the worst guess of what was available at
readings that logged wired memory alone: `ownlight-max` counted as too much 2 times before, 0 to 1 now (at most 314 MiB
instead of 467); `light-2` 3 times before, 1 to 3 now (4 to 7 s instead of 14); `cuts-1` 1 and 0. So fewer and shorter, not
none. The runs had the old rule: without what it gave back wired memory would have been some hundred MiB higher.
In the four older runs with a failure in which memory counted before the first one, it still does, 1 to 18 s later.
