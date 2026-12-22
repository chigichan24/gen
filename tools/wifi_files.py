#!/usr/bin/env python3
"""Hand a running gen the Pixel 8's Wi-Fi firmware files, over the debug bridge.

    tools/wifi_files.py [--serial S] (--sku SKU | --settings FILE) FIRMWARE_DIR

FIRMWARE_DIR is `vendor/firmware` of the phone's own stock image. The files
are the phone owner's and are never committed here; gen keeps them in memory
until it restarts, and never writes them to the phone's storage. Then
`adb shell wifi start` starts the chip (kernel/src/zuma_wifi.rs).

The settings (NVRAM) differ by where the phone was sold: SKU is its
`ro.boot.hardware.sku`. Only the SKUs in SETTINGS are known; for another
one, look at init.shiba.rc in the stock image and give --settings.
"""

import argparse
import hashlib
import os
import subprocess
import sys
import time

SETTINGS = {"GZPF0": "bcmdhd.cal_JP"}
FILES = {
    "firmware": "fw_bcmdhd.bin_4398_d0",
    "clm": "bcmdhd_clm.blob_4398_d0",
    "txcap": "bcmdhd_txcap.blob_4398_d0",
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dir")
    ap.add_argument("--serial")
    which = ap.add_mutually_exclusive_group(required=True)
    which.add_argument("--sku")
    which.add_argument("--settings")
    args = ap.parse_args()
    if args.sku and args.sku not in SETTINGS:
        sys.exit(f"the settings for {args.sku} are not known; see --help")
    files = {n: os.path.join(args.dir, f) for n, f in FILES.items()}
    files["settings"] = args.settings or os.path.join(args.dir, SETTINGS[args.sku])
    data = {n: open(p, "rb").read() for n, p in files.items()}
    adb = ["adb"] + (["-s", args.serial] if args.serial else [])

    def shell(*a):
        return subprocess.run(adb + ["shell", *a], capture_output=True, text=True).stdout.strip()

    if shell("wifi", "clear") != "ok":
        sys.exit("gen does not answer, or is not on a Pixel 8")
    for name, d in data.items():
        subprocess.run(adb + ["exec-in", f"wifi load {name} {len(d)}"], input=d, check=True)
        for _ in range(50):
            if f"{name} {len(d)} {hashlib.sha256(d).hexdigest()}" in shell("wifi", "state"):
                break
            time.sleep(0.1)
        else:
            sys.exit(f"{name} did not arrive whole")
        print(f"{name}: {len(d)} bytes")


if __name__ == "__main__":
    main()
