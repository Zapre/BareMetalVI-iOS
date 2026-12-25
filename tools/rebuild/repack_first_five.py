#!/usr/bin/env python3
"""repack.py as it was for the first five picture archives of 23 December: the dictionaries of small streams are stored as xz. Some
minutes later it learned to store them as zstd, and all other picture archives were made that way. Both are right for the app; this
one gives the bytes of the present set. Lies in tools/stage2, beside repack.py; the recipe says for which archives ("dictionaries")."""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import repack

begin, hot = repack.start, repack.hot


def hot_with_xz(o, group):
    fast, repack.FAST = repack.FAST, ''  # (`hot` asks it for nothing but the form of the dictionary)
    try:
        hot(o, group)
    finally:
        repack.FAST = fast


def start(*a):
    """In each helper process."""
    begin(*a)
    repack.hot = hot_with_xz


if __name__ == '__main__':
    repack.start = start
    repack.main()
