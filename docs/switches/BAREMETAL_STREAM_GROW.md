# `BAREMETAL_STREAM_GROW`

The title's budget for streamed textures and models grows in play, 128 MiB at a time, while the title refuses its own
requests for want of it and the phone has room. A phone starts with 2,048 MiB (`BAREMETAL_STREAM_BUDGET_MIB`); a scene
of the city wants 2,109 to 2,317 MiB. At a full budget the title drops textures and loads them again.

## Default

Off: the budget stays what it was at the start, or what `tex_budget` of
[`BAREMETAL_TITLE_VALUES`](BAREMETAL_TITLE_VALUES.md) and its file ask for.

## Values

The most MiB it may grow to, 2048 to 3977. Use `2560`: with room for it the scenes on record came to rest at 2,104 to
2,430 MiB. What the title has filled is not taken back while it draws its world, whatever the phone's memory does
later, so do not ask for all there is. Unset, empty, `0` or `off`: it does not grow.
`BAREMETAL_TITLE_VALUES=off` turns it off as well, since the values it switches off are held by the same code.

## The rule

Looked at every two seconds. A raise of 128 MiB needs all of this:

- 45 s in the world. That is where frames draw 300 or more: before the first frame of a world none had more than 53
  (start, films, menu, loading screens), and that frame had 2,102 at the least. A frame that stands does not count.
- The title refused its streaming in at least half of the last ten seconds, and does now, with less than 128 MiB of its
  budget left.
  With `BAREMETAL_STREAM_MARGIN_MIB=<n>` the title's textures leave <n> MiB free and nothing is refused: a budget used up
  to <n> * 1.5 + 16 MiB counts as a refusal then.
- Room in all of the last ten seconds: wired memory 512 MiB under `BAREMETAL_TEXTURE_WIRED_CEILING_MB`, and 1,280 MiB
  left for the app. And no look that found wired memory past its ceiling for 60 s.
- Ten seconds since the last raise, and the relief of `BAREMETAL_STREAM_RELIEF` not at work.

In play the budget never goes below what is in use. It is lowered to the use and 128 MiB, or to where it started:

- in a load or the menu: no frame of a world for 20 s, or a frame that stands for as long with less than half of the
  budget in use. The next world is entered with the budget the first one had, and the 45 s start again;
- when the system warns that memory is short, or the wired memory was past its ceiling for 30 of the last 40 s. No raise
  for 60 s then.

`tex_budget=<n>` and the growth: the larger counts, to any size. `tex_budget=title` in the file ends the growth and
gives the title's own back.

Only the budget of the pool grows. The ten category budgets below it stay as `BAREMETAL_STREAM_BUDGET_MIB` set them.

## In the log

One line for each step, none otherwise:

```
streamed memory: pool raised from 2048 to 2176 MiB (at most 2560): the title refused its streaming in 5 of the last 5 looks (10 s) with 2048 MiB in use, 46 s in the world; wired 5997 MiB of 7168, 2049 MiB left for the app (BAREMETAL_STREAM_GROW)
streamed memory: pool back from 2432 to 2048 MiB: no frame of a world for 20 s (a load, or the menu), 537 MiB in use; the next raise comes after 45 s in the world (BAREMETAL_STREAM_GROW)
```

## Effect

Not measured on a phone yet. Replayed with `2560` on the logs of six runs of 23 December 2026 (build 2141): three or
four raises, the first 45 to 50 s into the world, and no refusal in the last minute of any. In the run that never had
room the title refused in 83 of the 91 looks after the first raise; with the growth in 4 (a model of the use, from what
the same scene took with room).
