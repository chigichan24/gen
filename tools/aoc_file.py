#!/usr/bin/env python3
"""Hand a running gen the firmware of the Pixel 8's audio processor (the
AoC), over the debug bridge, so that gen can use the phone's microphones.

    tools/aoc_file.py [--serial S] [--up] AOC_BIN

AOC_BIN is `firmware/aoc.bin` of the vendor partition in the phone's own
stock image. The file is the phone owner's and is never committed here; gen
puts it into the audio processor's memory, where it stays until gen restarts,
and never writes it to the phone's storage. `--up` also starts it
(kernel/src/zuma_aoc.rs, docs/voice.md).
"""

import argparse
import hashlib
import subprocess
import sys
import time


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("file")
    ap.add_argument("--serial")
    ap.add_argument("--up", action="store_true", help="start the audio processor too")
    args = ap.parse_args()
    with open(args.file, "rb") as f:
        data = f.read()
    adb = ["adb"] + (["-s", args.serial] if args.serial else [])

    def shell(*a):
        return subprocess.run(adb + ["shell", *a], capture_output=True, text=True).stdout.strip()

    if not shell("aoc", "state").startswith("aoc:"):
        sys.exit("gen does not answer, or is not on a Pixel 8")
    start = time.time()
    subprocess.run(adb + ["exec-in", f"aoc load {len(data)}"], input=data, check=True)
    whole = f"firmware {len(data)} {hashlib.sha256(data).hexdigest()}"
    for _ in range(50):
        state = shell("aoc", "state")
        if whole in state:
            break
        time.sleep(0.2)
    else:
        sys.exit(f"the file did not arrive whole, or gen cannot use it (see `adb shell dmesg`):\n{state}")
    print(f"{len(data)} bytes in {time.time() - start:.1f} s")
    if args.up:
        said = shell("aoc", "up")
        print(said)
        if "running after" not in said:
            sys.exit(1)


if __name__ == "__main__":
    main()
