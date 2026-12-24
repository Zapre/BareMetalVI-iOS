/* Our changes to the title's code for steps of its world that are longer than its own longest (1/15 s). step_patch.py
 * puts this text behind #include "rt.h" of the lifted units that hold the three functions, and the SP_* lines at their
 * anchors. Numbers are guest addresses.
 *
 * f_102ffa0 keeps a point for each person (at +0x13f0 of the person, handed out at +0x13e0) and takes it towards its
 * goal once a frame: 18 times the frame's step of the way, without a limit. The step is the main clock's
 * (0x14abbef4c); the 18 is at 0x14615d84c and has 44 other readers, so it stays. At 1/18 s that is the whole way. Beyond
 * it the point passes its goal, and from 1/9 s on it lands as far behind the goal as it was in front of it, or
 * further: it never comes to rest, and the title cuts it to 0.75 from the goal, so it swings by that much in every
 * frame. The title's own longest step already passes the goal by a fifth.
 *
 *   SP_WHOLE_WAY  the share of the way is min(1, 18 * step). Up to 1/18 s nothing changes, bit for bit. From there on
 *                 the point is at its goal after the frame: what the title's own code does at 1/18 s.
 *
 * f_4b4fc60 turns whoever follows a line of points towards the line's direction: 10 times the step of the way from
 * its heading, as a share it hands to f_43bebf0 (0x146159bd0 is the 10, which has many readers). f_43bebf0 turns one
 * direction into another by the share it is given, and past the second one by a share over 1. At 1/10 s the share is
 * the whole way, so up to the 100 ms that were the longest step until now the heading never passed the line. Beyond it
 * it does, and from 1/5 s on it lands as far on the other side of the line as it was on this one, or further, in
 * every frame.
 *
 *   SP_WHOLE_TURN  the share is min(1, 10 * step). Up to 1/10 s nothing changes, bit for bit.
 *
 * f_2c8fe70 keeps a direction (at +0x3140 of what it is given): between where somebody looks and where he goes, turned
 * ahead by two steps of his turning, and once a frame the kept one goes 10 times the step of the way there, or 2 times
 * for some (0x146159bd0 and 0x146159bd4), and is made one long again. With the 10 it passes its goal beyond 1/10 s;
 * from 1/5 s on it hardly settles any more, and at 1/4 s it swings by 34 degrees to either side, in every frame.
 *
 *   SP_WHOLE_AIM  the share is min(1, rate * step). Up to 1/10 s nothing changes, bit for bit, and with the 2 never.
 *
 * rt_step_most_ms tells the host: the longest step, in milliseconds, this library's code was made for. The host asks a
 * library without it for no step over 100 ms (crates/baremetal-hle/src/modules/title_clock.rs). */
#ifdef SP_SMOOTH_UNIT
__attribute__((used, visibility("default"))) const unsigned int rt_step_most_ms = 250;
/* x1 holds 18 * step in its lowest float, which the title's next lines spread over all four. A step that is no number
 * stays what it is. */
#define SP_WHOLE_WAY() do { if (x1.f[0] > 1.0f) x1.f[0] = 1.0f; } while (0)
#endif
#ifdef SP_TURN_UNIT
/* x1 holds 10 * step in its lowest float: the share the call that follows takes in xmm1. */
#define SP_WHOLE_TURN() do { if (x1.f[0] > 1.0f) x1.f[0] = 1.0f; } while (0)
#endif
#ifdef SP_AIM_UNIT
/* x0 holds the rate times the step in its lowest float, which the title's next line spreads over all four. */
#define SP_WHOLE_AIM() do { if (x0.f[0] > 1.0f) x0.f[0] = 1.0f; } while (0)
#endif
