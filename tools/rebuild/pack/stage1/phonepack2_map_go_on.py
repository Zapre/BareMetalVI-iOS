#!/usr/bin/env python3
"""phonepack2_map.py that goes on where it was stopped: how the streams of the map are packed comes from that older tool (it was
made first, and other settings give other bytes), the output file with its journal from phonepack2.py, which learned that later.
Without it a stop after ten hours of the map would cost ten hours. Lies in tools/stage1, beside the two."""
import argparse
import hashlib
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import phonepack2
import phonepack2_map

phonepack2.Region = phonepack2_map.Region  # (at the top: the helper processes load this file, too)

if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('kind', choices=('rpf',))
    p.add_argument('source')
    p.add_argument('target')
    p.add_argument('--jobs', type=int, default=2)
    p.add_argument('--limit-mb', type=int, default=0)
    a = p.parse_args()
    with open(phonepack2_map.__file__, 'rb') as f:  # its own journal only
        phonepack2.build(a.kind, a.source, a.target, a.jobs, a.limit_mb << 20, {'map tool': hashlib.sha256(f.read()).hexdigest()})
