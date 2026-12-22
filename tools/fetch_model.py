#!/usr/bin/env python3
"""Fetch the model gen runs on the device (docs/llm.md) and check it.

  tools/fetch_model.py [FILE]     # default: tmp/gemma-4-E2B-it-qat.gguf

It is Google's Gemma 4 E2B, 4-bit from quantization-aware training, as
Docker publishes it (docker.io/ai/gemma4:e2b-qat). gen names the exact file
by its SHA-256, so another file under the same tag is refused.
"""

import hashlib
import json
import os
import sys
import urllib.request

REPOSITORY = "ai/gemma4"
SHA256 = "e531007218dfab990486a5de7676a6932d6ea8dea233d1f698d7c21cf8a16889"
SIZE = 2620370976


def digest(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 22):
            h.update(chunk)
    return h.hexdigest()


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else "tmp/gemma-4-E2B-it-qat.gguf"
    if os.path.exists(path) and os.path.getsize(path) == SIZE and digest(path) == SHA256:
        print(f"{path}: already here")
        return
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    auth = f"https://auth.docker.io/token?service=registry.docker.io&scope=repository:{REPOSITORY}:pull"
    with urllib.request.urlopen(auth) as r:
        token = json.load(r)["token"]
    request = urllib.request.Request(
        f"https://registry-1.docker.io/v2/{REPOSITORY}/blobs/sha256:{SHA256}")
    # Not passed on when the registry redirects to its storage.
    request.add_unredirected_header("Authorization", f"Bearer {token}")
    part, done = path + ".part", 0
    with urllib.request.urlopen(request) as r, open(part, "wb") as out:
        while chunk := r.read(1 << 20):
            out.write(chunk)
            done += len(chunk)
            print(f"\r{done >> 20} of {SIZE >> 20} MB", end="", file=sys.stderr)
    print(file=sys.stderr)
    if digest(part) != SHA256:
        os.remove(part)
        raise SystemExit("the file is not the one gen expects; removed")
    os.rename(part, path)
    print(path)


if __name__ == "__main__":
    main()
