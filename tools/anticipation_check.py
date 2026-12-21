#!/usr/bin/env python3
"""Check anticipation (docs/anticipation.md) end to end on QEMU.

Boots gen with the fake model and the debug bridge, then plays the parts
of an app and the user: a notification comes in (`adb shell notify`), gen
asks once whether it may read notifications, proposes an Intent, and runs
it only when the user taps the proposal. Also: a notification that calls
for nothing proposes nothing, "Not now" runs nothing, and after "Don't
allow" gen never reads or asks again.

  cargo build --manifest-path kernel/Cargo.toml
  tools/anticipation_check.py [--shots DIR]
"""

import argparse
import os
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import bridge_check as b  # noqa: E402

# Where gen's own screens put their buttons (360 x 720 surface).
ALLOW, DENY = (180, 178), (180, 278)
FIRST_PROPOSAL, NOT_NOW = (180, 78), (180, 186)


def boot():
    port = b.free_port()
    proc = subprocess.Popen([sys.executable, "tools/qemu.py", "--model", "fake", "--bridge", str(port),
                             "--seconds", "300"], cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    d = b.connect(port)
    b.wait_for(d, "gen: nothing is installed", 60)
    return proc, d


def log(d):
    return d.shell("dmesg").decode(errors="replace")


def tap(d, xy):
    d.shell("input", "tap", str(xy[0]), str(xy[1]))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shots", help="save the screens here")
    args = ap.parse_args()

    def shot(d, name):
        if args.shots:
            time.sleep(1)
            os.makedirs(args.shots, exist_ok=True)
            b.png(d.exec_out("screencap", "-p")).save(os.path.join(args.shots, name + ".png"))

    proc, d = boot()
    try:
        d.shell("notify", "冷蔵庫", "牛乳が残りわずかです")
        b.check("asks before reading", b.wait_for(d, "asking the user whether gen may read notifications"))
        b.check("nothing read before the answer", "anticipation:" not in log(d))
        shot(d, "1-ask")
        tap(d, ALLOW)
        b.check("proposes after allow", b.wait_for(d, "anticipation: 1 signal(s), 1 proposal(s)"))
        b.check("nothing runs on its own", "accepted the proposal" not in log(d) and "model calls" not in log(d))
        shot(d, "2-proposals")
        tap(d, FIRST_PROPOSAL)
        b.check("a tap runs the proposal", b.wait_for(d, 'accepted the proposal "買い物リストを作って"'))
        shot(d, "3-result")

        d.shell("notify", "天気", "明日は晴れです")
        b.check("no proposal for a plain notification", b.wait_for(d, "anticipation: 1 signal(s), 0 proposal(s)"))
        b.check("asked only once", log(d).count("asking the user whether gen may read") == 1)

        d.shell("notify", "家族", "牛乳も買ってきて")
        b.wait_for(d, "anticipation: 1 signal(s), 1 proposal(s)")
        before = log(d).count("accepted the proposal")
        tap(d, NOT_NOW)
        time.sleep(2)
        b.check("not now runs nothing", log(d).count("accepted the proposal") == before)
    finally:
        proc.kill()
        proc.wait()

    proc, d = boot()
    try:
        d.shell("notify", "冷蔵庫", "牛乳が残りわずかです")
        b.wait_for(d, "asking the user whether gen may read notifications")
        tap(d, DENY)
        b.check("deny is recorded", b.wait_for(d, "answered Deny for notifications"))
        d.shell("notify", "冷蔵庫", "卵もありません")
        time.sleep(3)
        text = log(d)
        b.check("after deny: no read, no second prompt",
                "anticipation:" not in text and text.count("asking the user whether gen may read") == 1)
    finally:
        proc.kill()
        proc.wait()

    if b.FAILED:
        print("FAILED:", ", ".join(b.FAILED))
        sys.exit(1)
    print("anticipation: all checks passed")


if __name__ == "__main__":
    main()
