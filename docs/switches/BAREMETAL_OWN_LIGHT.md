# `BAREMETAL_OWN_LIGHT`

A folder with a text file, `plan.txt`, and Metal source beside it: which of the title's draws and dispatches
are left out, and which passes of ours stand in their place. Both can be changed while the title runs,
without a new app. An example is in `tools/own-light`. To see on a PC whether a folder is read as meant:

```
cargo run --release -p baremetal-backend --example own_light_check -- <folder>
```

## Default

Off: no file is looked at, no command asks for anything.

## Values

- A path. One that is not absolute is in the app's Documents folder on iOS (`light` is `Documents/light`),
  elsewhere in the folder the host was started in.
- `off`, `0` or empty: off.

## When the title's work goes

The title draws all of its own until every pass of the plan was put together once within a frame: its source
compiled, its pipelines made, everything it takes found and of the kind its function expects. Only then is the
listed work left out and ours run. When the passes find nothing for four frames (a menu, a film) the title has
its work back in the next, and ours is tried again at once; when a pass cannot be encoded, after 16 frames, then 32 and so on,
at most eight times. A plan without passes only leaves work out, at once.

When a pass's place comes but something it takes does not (a room without sun maps), the title has its work back
from the next frame it records. The frames recorded before that have no light of the title's any more: in those the
pass reads the texture or the words it last had, for at most 8 frames, and a texture only while the title still has
it. For a buffer, or what the pass writes, nothing stands in, and such a frame stays without the work. Ours runs again
after 8 good frames in a row, after the next loss 16, and so on up to 512; 1,024 frames without a loss start that
over. The log says each time what was missing.

Whatever is wrong with the files is one line in the log ("own light: ..."), and the title draws as without
them. A `plan.txt` with one bad line is refused as a whole, and the log says which.

The files are looked at once a second (two `stat`s, on a thread of their own), and read when they changed and
stand the same at two looks. A new plan counts from the next frame. If only numbers, `leave` lines or what a
pass does changed, but not where it stands, what it takes, its images or the source, ours goes on without a
frame of the title's. `on 0` is the quick way to see the title's own picture for comparison.

## The file

A line is a word and what belongs to it; `#` starts a comment. Before the first pass:

| Line | Meaning |
|---|---|
| `on 1` or `on 0` | whether the plan does anything (1 without the line) |
| `source <file>` | the Metal source, in the same folder; needed when there is a pass |
| `leave <hash>...` | every command of these programs is left out |
| `leave <hash>... into <format> [<w>x<h>]` | only their draws whose first colour target (or depth target, for a depth format) is this |
| `image <name> <format> <w>x<h>` | a texture of ours, kept from frame to frame. What is in it before ours writes it is not said |
| `pass <name>` | starts a pass (at most 8); the lines below belong to it |

A hash is the 16 digits a shader has in the log. A pipeline may be named by any of its shaders, or by several: it is
left out when one of them is, and counts once for a pass. Formats have the names of `Format` in `baremetal-backend`
(`Rg11b10Float`, `Rgba16Float`, `R32Float`, `D32Float`, ...), in any case.

In a pass:

| Line | Meaning |
|---|---|
| `kernel <function>` | a compute pass |
| `group <x> <y> <z>` | its thread group, `8 8 1` without the line |
| `grid <x> <y> <z>`, `grid written`, `grid written/2` | its threads: a number, or as many as the first texture it writes has texels (without the line), or half of that each way |
| `draw <fragment>` or `draw <vertex> <fragment>` | one triangle over the whole target. Without a vertex function ours is used, which gives `float4 [[position]]` and `float2 [[user(uv)]]` |
| `blend none`, `add`, `over`, `multiply` | how a draw goes onto its targets |
| `before <hash> [<n>]`, `after <hash> [<n>]` | where it runs: at the n-th command of that program in the frame (the first without a number; `each`: at every one, for a pass that stands in for a program left out), in the order the queue runs them. The program may be one that is left out. `<hash>\|<hash>`: several, counted together |
| `texture <index> read\|write <what> [if\|unless <word>]` | a texture of the function; `if 18`: it uses it only while word 18 of the constants is not 0, `unless 18`: only while that is 0. Else the title may have none bound there, and the pass runs without it |
| `target <index> <what> [load\|any\|clear]` | a colour target of a draw; `any`: every pixel is drawn, so nothing is read |
| `buffer <index> <hash> <place> [<bytes>]` | a title buffer to read, index 1 or more |
| `number <at> <n>...`, `integer <at> <n>...` | constants from word `at` on |
| `words <at> <count> <hash> <place>` | constants the title has in a buffer or as root constants |
| `frame <at>` | the number of the frame, an integer |

`<what>` is `image <name>`, or `<hash> <place>`: what the last command of that program had bound there, in this
frame or the one before. `<hash>|<hash>` takes the last command of any of them (a program that has variants). A place is

- `r<slot>.<entry>`: an entry of the descriptor table at a root slot, both as the title's root signature counts;
- `r<slot>`: a buffer's address or constants in the root slot itself (for `buffer`, `<bytes>` is then needed);
- `o<n>` or `depth`: a target of the draw (textures only).

`+0x40` behind a place of `words` or `buffer` starts that many bytes later. All constants together are buffer 0
of the function, at most 1,024 words; a word nothing is said about is 0.

## The source

- Constants: `constant Name &c [[buffer(0)]]`. A `float3` in a struct takes four words.
- Samplers are written in the source (`constexpr sampler`); nothing is bound for a `[[sampler(n)]]`.
- A depth target is `depth2d<float>`, a colour one `texture2d<float>`; a `uint` format is `texture2d<uint>`.
  A title texture that is an array can be taken as `texture2d` (its first slice) or `texture2d_array`.
- One index with `access::read_write` works only for the formats Metal allows; give the texture twice, once to read
  and once to write, for the others (`RG11B10Float` among them), and read only the texel that is written.
- A draw cannot read its own target through a texture; take it as `[[color(0)]]`.

What a function expects and the plan does not give, or gives of another kind, is said in the log.

- What the title does to the picture later still happens. A sky that is added to the lit picture needs 0 there from
  ours: write 0 where the depth is 0, unless the plan leaves the title's sky out too.

## The upscale

`tools/own-upscale` is a plan that puts one kernel of ours in the place of the title's last upscale
(`CS_TAA2_Resolve`, programs `22f4971293b8fdcc` and `df11dcd012cd7382`). That program makes the picture at the
output's size, so a smaller render size does not make it cheaper. Copy the folder beside the settings, name it with
the switch, and compare with `on 0` and `on 1` while the title runs.

- For each pixel it reads this frame once between texels and five texels around, five depths, one motion and the
  picture kept of the frame before once: 14 reads for the title's 45. The kept picture is held in the range of the five
  texels, and this frame counts for more where one of its texels lies on the pixel.
- How much of the kept picture may count at most is the title's to say, as in its own program: a texture made before it
  (r1.13, 0 where something has just come into view) times a constant (word 39, 0 after a cut).
- It writes what the title's program writes: the picture, the kept picture in the form the title's flag says (its glow
  and its own next upscale read that), and the two masks. It does not write the title's lock mask, which only the title's
  own upscale reads. The masks are those of this frame, not smoothed over time.
- What the title does and ours does not: colours filtered over nine texels, the frame before filtered over five
  reads, and the rules for hair, thin lines and fast motion. Edges in motion may shimmer more.
- The last line of the plan has its four numbers: the share of this frame far from a texel and on one, how fast
  the one becomes the other, and the sharpening.
- With `BAREMETAL_SMOOTH` on, the depth and motion it needs are kept as behind the title's own program.
- It has not run on a phone yet; `tests/upscale_shader.rs` in `baremetal-metal` runs the kernel's text on the CPU.

## Limits

- A pass writes colour targets and textures, not a depth or stencil target. If a program that is left out filled
  one that later draws test against, keep that program.
- What the title reads later and nobody writes any more keeps the last contents the title gave it, as long as the
  memory is not used for something else.
- The view a table entry has is the one ours gets: colours read through an sRGB view are linear, through the
  title's write view of the same texture they are not.
- Only what the title binds through a root slot can be taken; a texture a shader picks from the heap itself cannot.
- A program that another later one needs (its arguments, what the CPU reads back) must not be left out: the
  host does not check that.
- Passes of ours have no line in `BAREMETAL_PASS_TIMING`.
