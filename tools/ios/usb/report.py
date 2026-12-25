"""What one launch of the app did, from its log: frame rate, frame times, memory, heat, faults. Needs nothing but Python."""

import math
import re
import statistics
from collections import deque
from pathlib import Path


class CaptureError(RuntimeError):
    """A controlled error whose message contains no device identifiers or log text."""


START = re.compile(rb"^=== baremetal-ios [^\r\n]*? \(([^,()]+), lift [^\r\n]*"
                   rb"\) started, unix time (\d+) ===\r?$", re.M)
ANCHOR = re.compile(r"(?:native draws so far|frame presented \([^)]*\)) frame=(\d+)\b")
ROW = re.compile(r"frame time: wall=(\d+(?:\.\d+)?)\b")
FIELDS = ("wall", "lock_held", "lock_cpu", "memory_table", "remirror", "hold_sync",
          "hold_list", "pipe_offlock", "gpu_busy")
NUMBER = re.compile(r"\b(" + "|".join(FIELDS) + r")=(\d+(?:\.\d+)?)\b")
TRACE_GAP = "--- omitted USB timing rows ---"
THERMAL = re.compile(r"^thermal: (?:(?:nominal|fair|serious|critical) -> )?"
                     r"(nominal|fair|serious|critical) at frame \d+\b")
TRACE_KEYS = set("""wall draws dispatches ab_phase ab_settled union_lag union_phase union_settled
    union_wall cpu_union gpu_union cpu_gpu_overlap gpu_union_complete queue_union_complete
    queued_idle no_submitted_work""".split())
DECIMAL = re.compile(r"[0-9]{1,15}(?:\.[0-9]{1,6})?")


def _trace_row(line):
    if line.count("frame time: wall=") != 1:
        return {}
    row = {}
    for item in line.split():
        key, _, value = item.partition("=")
        if key not in TRACE_KEYS:
            continue
        if key in row or not DECIMAL.fullmatch(value):
            return {}
        row[key] = float(value)
    return row


def heavy_timing(lines):
    """Match delayed GPU data to its own present. Never turn trace rows into FPS."""
    pending = deque(maxlen=2)
    candidates = 0
    matched, queue = [], []
    for line in lines:
        if line == TRACE_GAP:
            pending.clear()
            continue
        if "frame time:" not in line or line.lstrip().startswith("LAST RUN:"):
            continue
        row = _trace_row(line)
        heavy = row.get("draws", 0) >= 1500 and row.get("dispatches", 0) >= 2500
        candidates += int(heavy)
        old = pending[0] if len(pending) == 2 else None
        pending.append(row if heavy else None)
        if not old or row.get("union_lag") != 2 or row.get("gpu_union_complete") != 1:
            continue
        if (old.get("ab_phase") != row.get("union_phase")
                or old.get("ab_settled") != row.get("union_settled")):
            continue
        wall, cpu, gpu, overlap = (row.get(k, -1) for k in
                                  ("union_wall", "cpu_union", "gpu_union", "cpu_gpu_overlap"))
        if (wall <= 0 or abs(old.get("wall", -1) - wall) >= 0.5
                or not 0 <= overlap <= min(cpu, gpu) <= max(cpu, gpu) <= wall
                or cpu + gpu - overlap > wall + 0.201):
            continue
        matched.append((wall, cpu, gpu, gpu - overlap))
        idle, empty = row.get("queued_idle", -1), row.get("no_submitted_work", -1)
        if (row.get("queue_union_complete") == 1 and min(idle, empty) >= 0
                and abs(gpu + idle + empty - wall) <= 0.201):
            queue.append((idle, empty))
    if not candidates:
        return None
    out = dict(heavy_rows=candidates, aligned_rows=len(matched), queue_rows=len(queue))
    if matched:
        keys = ("wall", "host_scope", "gpu", "gpu_outside_host_scope")
        out["median_ms"] = {key: round(statistics.median(col), 2)
                            for key, col in zip(keys, zip(*matched))}
        out["min_gpu_ms"] = min(r[2] for r in matched)
        out["gpu_over_30fps_budget"] = sum(r[2] > 1000 / 30 for r in matched)
    if queue:
        out["queue_median_ms"] = {key: round(statistics.median(col), 2)
                                  for key, col in zip(("queued_idle", "no_submitted_work"), zip(*queue))}
    return out


def launch_body(log, window=None):
    """Rotation is at startup, so even a crash belongs to baremetal.log until relaunch."""
    path = Path(log)
    if not path.is_file():
        raise CaptureError("Missing current log. No previous log was substituted.")
    data = path.read_bytes()
    starts = list(START.finditer(data))
    if not starts:
        raise CaptureError("No complete BareMetal launch marker in log.")
    if window:
        first, last = window
        current = [m for m in starts if int(m[2]) >= first]
        if len(current) != 1 or current[0] != starts[-1] or int(current[0][2]) > last:
            raise CaptureError("Stale or ambiguous log. Expected exactly one new launch.")
        previous = path.with_name("baremetal-previous.log")
        if previous.is_file() and any(int(m[2]) >= first for m in START.finditer(previous.read_bytes())):
            raise CaptureError("Another launch rotated into the previous log during this test.")
    latest = starts[-1]
    body = data[latest.end():].decode("utf-8", "replace")
    if "=== baremetal-ios " in body:
        raise CaptureError("A truncated launch marker follows the selected launch.")
    build = re.sub(r"[^a-zA-Z0-9_.-]", "_", latest[1].decode("ascii", "replace"))[:80]
    return int(latest[2]), build, len(starts) - 1, body


def report(log, window=None):
    stamp, build, excluded, body = launch_body(log, window)
    result = [f"Build {build} launched at Unix time {stamp}. Ignored {excluded} earlier launch(es)."]
    # A current launch also prints a retrospective verdict. Never count that as a fresh failure.
    lines = [line for line in body.splitlines() if not line.lstrip().startswith("LAST RUN:")]
    tail = deque(maxlen=200)
    walls = []
    anchors = []
    malformed = False
    last_seen = 0
    for line in lines:
        if match := ANCHOR.search(line):
            anchors.append((int(match[1]), len(walls)))
        if "frame time: wall=" not in line:
            if match := re.search(r"\bframe=(\d+)\b", line):
                last_seen = max(last_seen, int(match[1]))
            continue
        match = ROW.search(line)
        if not match or line.count("frame time: wall=") != 1:
            malformed = True
            continue
        wall = float(match[1])
        walls.append(wall)
        tail.append(line)

    result.append(f"Highest frame counter observed {last_seen or 'unknown'}. Timing rows {len(walls)}.")
    # queue.rs emits frame=N BEFORE that present's timing row. native draws so far
    # supplies additional 64-frame anchors. Demand an exact count at both boundaries.
    # Report a named interval only. A stall after its last anchor is still in the tail.
    exact = [(n, k) for n, k in anchors if n == k + 1]
    if len(exact) >= 2:
        end, b = exact[-1]
        start, a = next((p for p in exact if p[0] >= end - 200), exact[-1])
        complete = (not malformed and b - a >= 32 and len(walls) - b <= 66
                    and all(abs(n - k - 1) <= 1 for n, k in anchors if a <= k <= b)
                    and all(math.isfinite(w) and w > 0 for w in walls[a:b]))
    else:
        complete = False
    if complete:
        seconds = math.fsum(walls[a:b]) / 1000
        result.append(f"Present throughput {((b-a)/seconds):.2f} fps for frames {start}–{end-1} "
                      f"({b-a} intervals in {seconds:.3f} s). {len(walls)-b} later timing rows excluded "
                      f"({sum(walls[b:])/1000:.3f} s).")
        result.append("This interval may include loading. The rate excludes unfinished frames and any final freeze.")
    else:
        result.append("Throughput unavailable. No recent interval with verified frame counts.")
    if tail:
        rows = [dict((k, float(v)) for k, v in NUMBER.findall(line)) for line in tail]
        recent = walls[-len(rows):]
        result.append(f"Last {len(rows)} timing rows, including unbracketed rows. "
                      f"Total wall {sum(recent)/1000:.3f} s. "
                      f"{sum(w > 1000/30 for w in recent)} exceeded the 30 fps budget.")
        result.append("Metric (ms)         n       p50       p90       p99       max")
        for name in FIELDS:
            values = sorted(row[name] for row in rows if name in row)
            if values:
                n = len(values)
                result.append(f"{name:<16}{n:5} {statistics.median(values):9.1f} "
                              f"{values[math.ceil(n*.90)-1]:9.1f} {values[math.ceil(n*.99)-1]:9.1f} "
                              f"{values[-1]:9.1f}")
    timing = heavy_timing(lines if body.endswith("\n") else lines[:-1])
    if timing:
        result.append(f"Matched GPU timings for {timing['aligned_rows']} of {timing['heavy_rows']} heavy intervals.")
        if stats := timing.get("median_ms"):
            result.append(f"Median GPU execution {stats['gpu']:.2f} ms. "
                          f"{timing['gpu_over_30fps_budget']} exceeded the 30 fps GPU budget.")
        if stats := timing.get("queue_median_ms"):
            result.append(f"Across {timing['queue_rows']} complete queue intervals, median time outside GPU "
                          f"execution was {stats['queued_idle']:.2f} ms with work outstanding and "
                          f"{stats['no_submitted_work']:.2f} ms without tracked work.")
    events = "\n".join(lines)
    footprint = [int(x) for x in re.findall(r"\bfootprint=(\d+) available=\d+", events)]
    if footprint:
        result.append(f"Peak footprint {max(footprint)} MB.")
    thermal = [m[1] for text in lines if (m := THERMAL.match(text.strip()))]
    if thermal:
        result.append(f"Thermal state changed from {thermal[0]} to {thermal[-1]}."
                      if thermal[0] != thermal[-1]
                      else f"First and last thermal samples were {thermal[0]}.")
    for title, pattern in (("Frame stalls", r"stall: the title's frame count stands"),
                           ("Slow command buffers", r"slow command buffer"),
                           ("Memory warnings", r"memory warning"),
                           ("Fatal or panic lines", r"\bFATAL\b|\bPANIC:|panicked at")):
        result.append(f"{title} {len(re.findall(pattern, events, re.I))}.")
    return "\n".join(result)
