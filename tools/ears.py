#!/usr/bin/env python3
"""Give gen's model its ears (docs/voice.md), so that gen takes speech.

  tools/ears.py MODEL.gguf OUT.gguf     # MODEL.gguf is tools/fetch_model.py's

Gemma 4 E2B comes with an encoder for sound, which Docker publishes next to
the language model (docker.io/ai/gemma4:e2b-qat) together with the one for
pictures. This takes the part for sound, packs its matrices into 4 bits
(616 MB become 174), and writes the model with the ears right behind it,
on the next 4 KiB boundary: OUT.gguf goes wherever the model alone went
(tools/qemu.py --local-model, tools/model_image.py). `--ears FILE` keeps the
ears alone too, for llm/examples/listen.rs.

Needs numpy.
"""

import argparse
import hashlib
import json
import os
import shutil
import struct
import sys
import urllib.request

import numpy as np

REPOSITORY = "ai/gemma4"
SHA256 = "13c8966d1635d02e6727f27402880614906fa291850c07feda18dbcddf2291b6"
SIZE = 985654080
PAGE = 4096
F32, F16, Q4_0 = 0, 1, 2


def fetch(path):
    if os.path.exists(path) and os.path.getsize(path) == SIZE:
        return
    auth = f"https://auth.docker.io/token?service=registry.docker.io&scope=repository:{REPOSITORY}:pull"
    with urllib.request.urlopen(auth) as r:
        token = json.load(r)["token"]
    request = urllib.request.Request(f"https://registry-1.docker.io/v2/{REPOSITORY}/blobs/sha256:{SHA256}")
    # Not passed on when the registry redirects to its storage.
    request.add_unredirected_header("Authorization", f"Bearer {token}")
    done = 0
    with urllib.request.urlopen(request) as r, open(path + ".part", "wb") as out:
        while chunk := r.read(1 << 20):
            out.write(chunk)
            done += len(chunk)
            print(f"\r{done >> 20} of {SIZE >> 20} MB", end="", file=sys.stderr)
    print(file=sys.stderr)
    os.rename(path + ".part", path)


def digest(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 22):
            h.update(chunk)
    return h.hexdigest()


class Gguf:
    """The parts of a GGUF file this needs: raw values, and tensors."""

    SIZES = {0: 1, 1: 1, 2: 2, 3: 2, 4: 4, 5: 4, 6: 4, 7: 1, 10: 8, 11: 8, 12: 8}

    def __init__(self, path):
        self.data = np.memmap(path, mode="r")
        self.at = 0
        magic, _, tensors, values = self.take("<4sIQQ")
        if magic != b"GGUF":
            raise SystemExit(f"{path} is not a GGUF file")
        self.values = {}
        for _ in range(values):
            key = self.text()
            start = self.at
            self.skip(self.take("<I")[0])
            self.values[key] = self.data[start:self.at].tobytes()
        found = []
        for _ in range(tensors):
            name = self.text()
            shape = self.take(f"<{self.take('<I')[0]}Q")
            kind, offset = self.take("<IQ")
            found.append((name, shape, kind, offset))
        start = -(-self.at // 32) * 32
        self.tensors = {name: (shape, kind, start + offset) for name, shape, kind, offset in found}

    def take(self, form):
        n = struct.calcsize(form)
        out = struct.unpack(form, self.data[self.at:self.at + n].tobytes())
        self.at += n
        return out

    def text(self):
        n = self.take("<Q")[0]
        self.at += n
        return self.data[self.at - n:self.at].tobytes().decode()

    def skip(self, kind):
        if kind == 8:
            self.text()
        elif kind == 9:
            inner, n = self.take("<IQ")
            for _ in range(n):
                self.skip(inner)
        else:
            self.at += self.SIZES[kind]

    def numbers(self, name):
        shape, kind, at = self.tensors[name]
        dtype = {F32: "<f4", F16: "<f2"}[kind]
        n = int(np.prod(shape))
        return self.data[at:at + n * np.dtype(dtype).itemsize].view(dtype).reshape(shape[::-1]).astype("<f4")


def pack(matrix):
    """Q4_0: for every 32 values a half-precision scale, then 4 bits each."""
    x = matrix.reshape(-1, 32)
    peak = np.take_along_axis(x, np.abs(x).argmax(axis=1, keepdims=True), axis=1)
    scale = peak / np.float32(-8)
    inverse = np.divide(np.float32(1), scale, out=np.zeros_like(scale), where=scale != 0)
    q = np.clip(np.floor(x * inverse + np.float32(8.5)), 0, 15).astype(np.uint8)
    out = np.empty((len(x), 18), np.uint8)
    out[:, :2] = scale.astype("<f2").view(np.uint8).reshape(-1, 2)
    out[:, 2:] = q[:, :16] | q[:, 16:] << 4
    return out.tobytes()


def text(s):
    return struct.pack("<Q", len(s.encode())) + s.encode()


def ears(source):
    """The encoder for sound alone, as a GGUF file."""
    values = {k: v for k, v in source.values.items() if k.startswith("clip.audio.")}
    names = sorted(n for n in source.tensors if n.startswith(("a.", "mm.a.")))
    info, blobs, offset = [], [], 0
    for name in names:
        shape = source.tensors[name][0]
        numbers = source.numbers(name)
        matrix = name.endswith(".weight") and len(shape) == 2 and min(shape) >= 32
        blob = pack(numbers) if matrix else numbers.tobytes()
        info.append(text(name) + struct.pack(f"<I{len(shape)}QIQ", len(shape), *shape, Q4_0 if matrix else F32, offset))
        blobs.append(blob.ljust(-(-len(blob) // 32) * 32, b"\0"))
        offset += len(blobs[-1])
    head = struct.pack("<4sIQQ", b"GGUF", 3, len(names), len(values))
    head += b"".join(text(k) + v for k, v in sorted(values.items())) + b"".join(info)
    return b"".join([head.ljust(-(-len(head) // 32) * 32, b"\0"), *blobs])


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("model")
    ap.add_argument("out")
    ap.add_argument("--encoders", default="tmp/gemma-4-E2B-it-mmproj.gguf", metavar="FILE",
                    help="where the download is kept (default %(default)s)")
    ap.add_argument("--ears", metavar="FILE", help="write the ears alone to this file too")
    args = ap.parse_args()
    os.makedirs(os.path.dirname(args.encoders) or ".", exist_ok=True)
    fetch(args.encoders)
    if digest(args.encoders) != SHA256:
        raise SystemExit(f"{args.encoders} is not the file gen expects")
    made = ears(Gguf(args.encoders))
    if args.ears:
        with open(args.ears, "wb") as f:
            f.write(made)
    shutil.copyfile(args.model, args.out)
    with open(args.out, "r+b") as out:
        out.seek(-(-os.path.getsize(args.model) // PAGE) * PAGE)
        out.write(made)
    print(f"{args.out}: {len(made) >> 20} MB of ears, SHA-256 {hashlib.sha256(made).hexdigest()}")


if __name__ == "__main__":
    main()
