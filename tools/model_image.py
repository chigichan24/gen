#!/usr/bin/env python3
"""Put gen's model on a disk (docs/llm.md).

  tools/model_image.py MODEL.gguf --out model.disk
      a disk for QEMU: tools/qemu.py --model-disk model.disk
  tools/model_image.py MODEL.gguf --partition-blocks 28746261 --out model.simg
      an Android sparse image that writes only the last 4 GiB of the Pixel
      8's userdata: fastboot flash userdata model.simg
  tools/model_image.py MODEL.gguf --digest
      the number gen checks the weights against (local_model.rs: DIGESTS)

The model's area starts with a 4 KiB header: "GENMODEL", the file's size
(8 bytes, little endian), then the SHA-256 of each 64 MiB of the file. The
file follows 1 MiB after the start of the area. gen knows the SHA-256 of the
header, and so of every byte.
"""

import argparse
import hashlib
import struct

BLOCK = 4096
PIECE = 64 << 20
DATA_AT = 1 << 20
AREA = 4 << 30


def header(path):
    digests, size = [], 0
    with open(path, "rb") as f:
        while chunk := f.read(PIECE):
            digests.append(hashlib.sha256(chunk).digest())
            size += len(chunk)
    h = b"GENMODEL" + struct.pack("<Q", size) + b"".join(digests)
    assert len(h) <= BLOCK and DATA_AT + size <= AREA
    return h.ljust(BLOCK, b"\0"), size


def copy(path, out):
    with open(path, "rb") as f:
        while chunk := f.read(1 << 22):
            out.write(chunk.ljust(-(-len(chunk) // BLOCK) * BLOCK, b"\0"))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("model")
    ap.add_argument("--out")
    ap.add_argument("--partition-blocks", type=int, help="size of the partition in 4 KiB blocks (adb shell ufs gpt)")
    ap.add_argument("--digest", action="store_true")
    args = ap.parse_args()
    head, size = header(args.model)
    print("header SHA-256:", hashlib.sha256(head).hexdigest())
    if args.digest or not args.out:
        return
    blocks = (DATA_AT + size + BLOCK - 1) // BLOCK
    with open(args.out, "wb") as out:
        if args.partition_blocks:
            # Where gen looks: 4 GiB before the end, on a 1 MiB boundary.
            start = (args.partition_blocks - AREA // BLOCK) // 256 * 256
            assert start > 0, "the partition is too small"
            print(f"blocks {start}..{start + blocks} of {args.partition_blocks}")
            out.write(struct.pack("<IHHHHIIII", 0xED26FF3A, 1, 0, 28, 12, BLOCK, start + blocks, 2, 0))
            out.write(struct.pack("<HHII", 0xCAC3, 0, start, 12))  # don't care: left as it is
            out.write(struct.pack("<HHII", 0xCAC1, 0, blocks, 12 + blocks * BLOCK))
        out.write(head.ljust(DATA_AT, b"\0"))
        copy(args.model, out)
    print(args.out)


if __name__ == "__main__":
    main()
