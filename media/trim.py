#!/usr/bin/env python3
"""Keeps the frames of a recording worth showing: a still screen lasts at most `--still`
seconds, except the last one, which holds for `--tail` seconds.

    python3 trim.py FRAMES_DIR GRAY_RAW WIDTH HEIGHT --fps 15 > keep.txt

FRAMES_DIR holds the PNG frames in order; GRAY_RAW is the same video as small 8-bit gray frames
(ffmpeg -f rawvideo -pix_fmt gray), compared to find what did not change. Prints the frames
to keep, one path per line.
"""

import argparse
from pathlib import Path


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("frames", type=Path)
    parser.add_argument("gray", type=Path)
    parser.add_argument("width", type=int)
    parser.add_argument("height", type=int)
    parser.add_argument("--fps", type=int, default=15)
    parser.add_argument("--still", type=float, default=1.2)
    parser.add_argument("--tail", type=float, default=3.0)
    args = parser.parse_args()

    frames = sorted(args.frames.glob("*.png"))
    size = args.width * args.height
    data = args.gray.read_bytes()
    count = min(len(frames), len(data) // size)
    moved = [True]
    for index in range(1, count):
        a = data[(index - 1) * size : index * size]
        b = data[index * size : (index + 1) * size]
        # A pixel that changes by more than a little: the cursor, a character, a spinner.
        moved.append(a != b and sum(1 for x, y in zip(a, b) if abs(x - y) > 24) > 2)

    limit = round(args.still * args.fps)
    keep, still = [], 0
    last_motion = max((i for i in range(count) if moved[i]), default=0)
    for index in range(count):
        still = 0 if moved[index] else still + 1
        if index > last_motion:
            if index - last_motion <= round(args.tail * args.fps):
                keep.append(frames[index])
        elif still <= limit:
            keep.append(frames[index])
    print("\n".join(str(path) for path in keep))


if __name__ == "__main__":
    main()
