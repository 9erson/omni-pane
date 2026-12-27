"""Makes the Windows icon from PNGs of the shared SVG icon.

    python -I scripts/windows-icon.py ICO RES PNG...

ICO is the icon file. RES is the same icon as a compiled resource with id 1,
which the linker puts into the executable, so no resource compiler is needed.
"""

import struct
import sys


def images(paths):
    for path in paths:
        with open(path, "rb") as file:
            data = file.read()
        if data[:8] != b"\x89PNG\r\n\x1a\n":
            sys.exit(f"{path} is not a PNG")
        width, height = struct.unpack(">II", data[16:24])
        if width != height or width > 256:
            sys.exit(f"{path} is {width}x{height}, not a square of at most 256")
        yield width, data


def resource(kind, name, data):
    """One entry of a .res file; `kind` and `name` are numbers."""
    header = struct.pack("<HHHHIHHII", 0xFFFF, kind, 0xFFFF, name, 0, 0x1030, 0x409, 0, 0)
    entry = struct.pack("<II", len(data), len(header) + 8) + header + data
    return entry + b"\0" * (-len(entry) % 4)


def main(ico, res, *paths):
    found = sorted(images(paths))
    directory = struct.pack("<HHH", 0, 1, len(found))
    offset = len(directory) + 16 * len(found)
    entries, group, icons = b"", b"", b""
    for number, (size, data) in enumerate(found, 1):
        # 256 is written as 0.
        shape = struct.pack("<BBBBHHI", size % 256, size % 256, 0, 0, 1, 32, len(data))
        entries += shape + struct.pack("<I", offset)
        group += shape + struct.pack("<H", number)
        icons += resource(3, number, data)
        offset += len(data)
    with open(ico, "wb") as file:
        file.write(directory + entries + b"".join(data for _, data in found))
    with open(res, "wb") as file:
        # An empty entry starts every 32-bit .res file.
        empty = struct.pack("<IIHHHHIHHII", 0, 32, 0xFFFF, 0, 0xFFFF, 0, 0, 0, 0, 0, 0)
        file.write(empty + icons + resource(14, 1, directory + group))


if len(sys.argv) < 4:
    sys.exit(__doc__)
main(*sys.argv[1:])
