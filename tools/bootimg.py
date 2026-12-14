"""Android boot images, header versions 0 to 2 (AOSP's bootimg.h).

Enough to take a phone's stock boot.img apart and put it back together
with another kernel; tools/pixel4_bootimg_check.py compares the result with
AOSP's own mkbootimg and unpack_bootimg.

Layout: one header page, then the kernel, ramdisk, second stage, recovery
DTBO (v1+) and DTB (v2), each starting on a page boundary.
"""

import hashlib
import struct

MAGIC = b"ANDROID!"
# magic, kernel size/addr, ramdisk size/addr, second size/addr, tags addr,
# page size, header version, os version, name, cmdline, id, extra cmdline
V0 = struct.Struct("<8s10I16s512s32s1024s")
V1 = struct.Struct("<IQI")  # recovery dtbo size, offset; header size
V2 = struct.Struct("<IQ")   # dtb size, dtb addr
PARTS = ("kernel", "ramdisk", "second", "recovery_dtbo", "dtb")


def _pad(n, page):
    return (page - n % page) % page


def parse(data):
    """The header fields and the parts of a boot image."""
    if data[:8] != MAGIC:
        raise ValueError("not an Android boot image (no ANDROID! magic)")
    (_, kernel_size, kernel_addr, ramdisk_size, ramdisk_addr, second_size, second_addr, tags_addr,
     page_size, header_version, os_version, name, cmdline, image_id, extra_cmdline) = V0.unpack_from(data)
    if header_version > 2:
        raise ValueError(f"header version {header_version} is not supported here")
    h = dict(kernel_addr=kernel_addr, ramdisk_addr=ramdisk_addr, second_addr=second_addr, tags_addr=tags_addr,
             page_size=page_size, header_version=header_version, os_version=os_version, name=name,
             cmdline=cmdline, id=image_id, extra_cmdline=extra_cmdline)
    sizes = dict(kernel=kernel_size, ramdisk=ramdisk_size, second=second_size, recovery_dtbo=0, dtb=0)
    if header_version >= 1:
        sizes["recovery_dtbo"], h["recovery_dtbo_offset"], h["header_size"] = V1.unpack_from(data, V0.size)
    if header_version >= 2:
        sizes["dtb"], h["dtb_addr"] = V2.unpack_from(data, V0.size + V1.size)
    parts, at = {}, page_size
    for p in PARTS:
        parts[p] = data[at:at + sizes[p]]
        if len(parts[p]) != sizes[p]:
            raise ValueError(f"boot image truncated in {p}")
        at += sizes[p] + _pad(sizes[p], page_size)
    return h, parts


def image_id(header_version, parts):
    """The SHA-1 mkbootimg stores in the header's id field."""
    sha = hashlib.sha1()
    for p in PARTS[:3] + ((PARTS[3],) if header_version >= 1 else ()) + ((PARTS[4],) if header_version >= 2 else ()):
        sha.update(parts[p])
        sha.update(struct.pack("<I", len(parts[p])))
    return sha.digest().ljust(32, b"\0")


def build(h, parts):
    """A boot image from header fields and parts (as `parse` returns)."""
    v, page = h["header_version"], h["page_size"]
    header = V0.pack(MAGIC, len(parts["kernel"]), h["kernel_addr"], len(parts["ramdisk"]), h["ramdisk_addr"],
                     len(parts["second"]), h["second_addr"], h["tags_addr"], page, v, h["os_version"], h["name"],
                     h["cmdline"], image_id(v, parts), h["extra_cmdline"])
    if v >= 1:
        header += V1.pack(len(parts["recovery_dtbo"]), h["recovery_dtbo_offset"], V0.size + V1.size + (V2.size if v >= 2 else 0))
    if v >= 2:
        header += V2.pack(len(parts["dtb"]), h["dtb_addr"])
    out = bytearray(header + b"\0" * _pad(len(header), page))
    for p in PARTS:
        out += parts[p] + b"\0" * _pad(len(parts[p]), page)
    return bytes(out)
