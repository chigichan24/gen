"""Android boot images, header versions 0 to 4 (AOSP's bootimg.h), and
the AVB hash footer that signed images carry at the end of the partition.

Enough to take a phone's stock boot.img apart and put it back together
with another kernel; tools/pixel4_bootimg_check.py and
tools/pixel8_bootimg_check.py compare the result with AOSP's own mkbootimg
and unpack_bootimg.

Versions 0-2: one header page, then the kernel, ramdisk, second stage,
recovery DTBO (v1+) and DTB (v2), each starting on a page boundary.
Versions 3-4 (Android 11+, GKI): a fixed 4096-byte page, then the kernel,
the ramdisk and (v4) the boot signature; load addresses, the DTB and the
board's ramdisk live in vendor_boot instead.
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
# magic, kernel size, ramdisk size, os version, header size, reserved x4,
# header version, cmdline; v4 adds the boot signature size.
V3 = struct.Struct("<8s4I4II1536s")
V4 = struct.Struct("<I")
V3_PAGE = 4096
V3_PARTS = ("kernel", "ramdisk", "signature")


def _pad(n, page):
    return (page - n % page) % page


def parse(data):
    """The header fields and the parts of a boot image."""
    if data[:8] != MAGIC:
        raise ValueError("not an Android boot image (no ANDROID! magic)")
    if struct.unpack_from("<I", data, 40)[0] >= 3:  # header_version sits at 40 from v3 on
        return _parse_v3(data)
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


def _parse_v3(data):
    _, kernel_size, ramdisk_size, os_version, header_size, *_, header_version, cmdline = V3.unpack_from(data)
    if header_version > 4:
        raise ValueError(f"header version {header_version} is not supported here")
    sizes = dict(kernel=kernel_size, ramdisk=ramdisk_size, signature=0)
    if header_version == 4:
        sizes["signature"], = V4.unpack_from(data, V3.size)
    h = dict(header_version=header_version, os_version=os_version, cmdline=cmdline, page_size=V3_PAGE)
    parts, at = {}, V3_PAGE
    for p in V3_PARTS:
        parts[p] = data[at:at + sizes[p]]
        if len(parts[p]) != sizes[p]:
            raise ValueError(f"boot image truncated in {p}")
        at += sizes[p] + _pad(sizes[p], V3_PAGE)
    h["size"] = at
    return h, parts


def _build_v3(h, parts):
    v = h["header_version"]
    header = V3.pack(MAGIC, len(parts["kernel"]), len(parts["ramdisk"]), h["os_version"],
                     V3.size + (V4.size if v == 4 else 0), 0, 0, 0, 0, v, h["cmdline"])
    if v == 4:
        header += V4.pack(len(parts["signature"]))
    out = bytearray(header + b"\0" * _pad(len(header), V3_PAGE))
    for p in V3_PARTS:
        out += parts[p] + b"\0" * _pad(len(parts[p]), V3_PAGE)
    return bytes(out)


def image_id(header_version, parts):
    """The SHA-1 mkbootimg stores in the header's id field."""
    sha = hashlib.sha1()
    for p in PARTS[:3] + ((PARTS[3],) if header_version >= 1 else ()) + ((PARTS[4],) if header_version >= 2 else ()):
        sha.update(parts[p])
        sha.update(struct.pack("<I", len(parts[p])))
    return sha.digest().ljust(32, b"\0")


def build(h, parts):
    """A boot image from header fields and parts (as `parse` returns)."""
    if h["header_version"] >= 3:
        return _build_v3(h, parts)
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


# AVB (external/avb, avb_footer.h): the last 64 bytes of a partition image
# signed with `avbtool add_hash_footer`. Big-endian: magic, version major
# and minor, the size of the image it covers, where the vbmeta blob is and
# how big it is.
AVB_FOOTER = struct.Struct(">4sIIQQQ28s")
AVB_MAGIC = b"AVBf"
AVB_BLOCK = 4096


def avb_footer(data):
    """(footer fields, vbmeta blob), or None if `data` has no AVB footer."""
    if len(data) < AVB_FOOTER.size or data[-AVB_FOOTER.size:][:4] != AVB_MAGIC:
        return None
    magic, major, minor, size, offset, vbmeta_size, reserved = AVB_FOOTER.unpack(data[-AVB_FOOTER.size:])
    if offset + vbmeta_size > len(data) - AVB_FOOTER.size or size > offset:
        raise ValueError("AVB footer points outside the image")
    f = dict(major=major, minor=minor, size=size, offset=offset, vbmeta_size=vbmeta_size, reserved=reserved)
    return f, data[offset:offset + vbmeta_size]


def with_avb_footer(image, footer, vbmeta, partition_size):
    """`image` padded to `partition_size`, with the same vbmeta blob after it
    (block aligned, as avbtool puts it) and a footer pointing at both. The
    blob still describes the old image, so its hash no longer matches: an
    unlocked bootloader warns and boots, a locked one refuses."""
    offset = len(image) + _pad(len(image), AVB_BLOCK)
    end = offset + len(vbmeta)
    if end + _pad(end, AVB_BLOCK) + AVB_BLOCK > partition_size:  # avbtool keeps the footer in its own block
        raise ValueError(f"{len(image)} bytes do not fit a {partition_size}-byte partition with AVB metadata")
    out = bytearray(image) + b"\0" * (offset - len(image)) + vbmeta
    out += b"\0" * (partition_size - AVB_FOOTER.size - len(out))
    out += AVB_FOOTER.pack(AVB_MAGIC, footer["major"], footer["minor"], len(image), offset, len(vbmeta),
                           footer["reserved"])
    return bytes(out)
