#!/usr/bin/env python3
"""The look of the Mac disk image: Finder's window, the places of the icons, the picture behind them.

    tools/disk_image.py MOUNTPOINT VOLUME

MOUNTPOINT is where tools/release.sh has the still writable image, VOLUME its name. Writes .DS_Store there,
the file in which Finder keeps how a folder looks; Finder itself (and so a screen) isn't needed. The picture
(brand/scripts/disk-image.mjs) has its arrow and words where the icons below leave room.

The format isn't documented by Apple. This writes the little of it that is needed, as Finder does: one
B-tree leaf in a file of buddy blocks, and an old-style alias that names the picture.
"""
import os
import plistlib
import struct
import sys

BACKGROUND = ".background.tiff"
SIZE = (660, 400)
TITLE_BAR = 32  # part of the bounds; 28 before macOS 26, the picture is higher than the window
ICON = 128
PLACES = {
    "Glide.app": (180, 228),
    "Applications": (480, 228),
    # Only seen by those who have Finder show hidden files: below the window's edge.
    BACKGROUND: (180, 620),
    ".VolumeIcon.icns": (330, 620),
    ".DS_Store": (480, 620),
    ".fseventsd": (630, 620),
}
MAC_EPOCH = 2082844800  # 1904 to 1970, in seconds


def alias(volume, volume_born, name, file_id, born, folder_id=2):
    """An alias record (version 2) for a file at the top of an HFS+ volume."""
    v, n = volume.encode(), name.encode()
    volume_born, born = int(volume_born) + MAC_EPOCH, int(born) + MAC_EPOCH
    out = struct.pack(">h28pI2shI64pII4s4shhI2s10s", 0, v, volume_born, b"H+", 0, folder_id, n, file_id, born,
                      bytes(4), bytes(4), -1, -1, 0, bytes(2), bytes(10))

    def tag(kind, data):
        return struct.pack(">hh", kind, len(data)) + data + bytes(len(data) & 1)

    def text(s):
        return struct.pack(">h", len(s)) + s.encode("utf-16-be")

    out += tag(0, v)
    out += tag(16, struct.pack(">Q", volume_born << 16)) + tag(17, struct.pack(">Q", born << 16))
    out += tag(2, v + b":" + n) + tag(14, text(name)) + tag(15, text(volume))
    out += tag(18, b"/" + n) + tag(19, b"/Volumes/" + v)
    out += struct.pack(">hh", -1, 0)
    return struct.pack(">4shh", bytes(4), len(out) + 8, 2) + out


def records(picture):
    """What Finder is told about the window, as (file name, code, type, value), in Finder's order."""
    window = {
        "WindowBounds": "{{390, 240}, {%d, %d}}" % (SIZE[0], SIZE[1] + TITLE_BAR),
        "ContainerShowSidebar": False, "ShowSidebar": False, "SidebarWidth": 0, "PreviewPaneVisibility": False,
        "ShowToolbar": False, "ShowStatusBar": False, "ShowPathbar": False, "ShowTabView": False,
    }
    icons = {
        "viewOptionsVersion": 1, "arrangeBy": "none", "iconSize": float(ICON), "textSize": 13.0,
        "labelOnBottom": True, "showIconPreview": True, "showItemInfo": False,
        "gridOffsetX": 0.0, "gridOffsetY": 0.0, "gridSpacing": 100.0, "scrollPositionX": 0.0, "scrollPositionY": 0.0,
        "backgroundType": 2, "backgroundImageAlias": picture,
        "backgroundColorRed": 1.0, "backgroundColorGreen": 1.0, "backgroundColorBlue": 1.0,
    }

    def blob(b):
        return struct.pack(">I", len(b)) + b

    def plist(d):
        return blob(plistlib.dumps(d, fmt=plistlib.FMT_BINARY))

    out = [(".", "bwsp", "blob", plist(window)), (".", "icvl", "type", b"icnv"), (".", "icvp", "blob", plist(icons)),
           (".", "vSrn", "long", struct.pack(">I", 1))]
    out += [(name, "Iloc", "blob", blob(struct.pack(">IIII", x, y, 0xFFFFFFFF, 0xFFFF0000)))
            for name, (x, y) in PLACES.items()]
    return sorted(out, key=lambda r: (r[0].lower(), r[1]))


def ds_store(entries):
    """The file: a header, then blocks whose sizes are powers of two, each at a multiple of its size."""
    leaf = struct.pack(">II", 0, len(entries))
    for name, code, kind, value in entries:
        leaf += struct.pack(">I", len(name)) + name.encode("utf-16-be") + code.encode() + kind.encode() + value
    page = 4096
    if len(leaf) > page:
        raise ValueError("more than one page of records")
    # Block number: (offset, power). The header is the block of 32 bytes at 0.
    index, tree, node = (2048, 11), (32, 5), (4096, 12)
    blocks = [index, tree, node]
    free = [[1 << p] if 6 <= p <= 30 and p not in (11, 12) else [] for p in range(32)]
    top = struct.pack(">II", len(blocks), 0)
    top += b"".join(struct.pack(">I", at | power) for at, power in blocks) + bytes(4 * (256 - len(blocks)))
    top += struct.pack(">IB4sI", 1, 4, b"DSDB", 1)
    top += b"".join(struct.pack(">%dI" % (1 + len(f)), len(f), *f) for f in free)
    out = bytearray(4 + node[0] + page)
    out[0:36] = struct.pack(">I4sIII16s", 1, b"Bud1", index[0], 1 << index[1], index[0],
                            bytes.fromhex("0000100c000000870000200b00000000"))
    for (at, _), data in ((index, top), (tree, struct.pack(">IIIII", 2, 0, len(entries), 1, page)), (node, leaf)):
        out[4 + at:4 + at + len(data)] = data
    return bytes(out)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    mount, volume = sys.argv[1:]
    root, picture = os.stat(mount), os.stat(os.path.join(mount, BACKGROUND))
    for name in ("Glide.app", "Applications"):
        if not os.path.lexists(os.path.join(mount, name)):
            sys.exit(f"disk_image.py: no {name} in {mount}")
    a = alias(volume, root.st_birthtime, BACKGROUND, picture.st_ino, picture.st_birthtime, root.st_ino)
    with open(os.path.join(mount, ".DS_Store"), "wb") as f:
        f.write(ds_store(records(a)))


if __name__ == "__main__":
    main()
