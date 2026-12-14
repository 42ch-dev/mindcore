"""Writes `folder.zip` from `folder/`: the archive the preview acceptance case picks.

The archive is written with Python's `zipfile`, not a system `zip`, because two
properties the fixture must prove are not reachable from Info-ZIP on macOS:

* every non-ASCII name carries general-purpose bit 11, so the archive itself says
  its names are UTF-8 — on the local header and on the central one;
* the non-empty text documents are deflated, so the preview path really inflates
  a member instead of only reading stored bytes.

Every visible name, byte and count is copied unchanged from `folder/`, and one
fixed timestamp keeps two builds of the same contents byte-identical. Dot-prefixed
filesystem entries are not archive members.

Run from anywhere: `python3 fixtures/viewer-intake/build.py`.
"""

import os
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
FOLDER = os.path.join(HERE, "folder")
ARCHIVE = os.path.join(HERE, "folder.zip")

# One fixed stamp, so the archive is a function of the folder's contents alone.
DATE_TIME = (2026, 10, 21, 0, 0, 0)

# The extensions the acceptance case reads as text; these are the deflated members.
TEXT = (".md", ".txt")

# General-purpose bit 11: the file name is UTF-8, in this header and the central one.
UTF8_NAME = 0x800


def names():
    """The folder's entries in the same order the preview sorts them: by code point."""
    listed = os.listdir(FOLDER)
    return sorted(name for name in listed if not name.startswith("."))


def main():
    with zipfile.ZipFile(ARCHIVE, "w") as archive:
        for name in names():
            with open(os.path.join(FOLDER, name), "rb") as handle:
                data = handle.read()
            info = zipfile.ZipInfo(name, DATE_TIME)
            info.create_system = 3  # Unix, so the mode below is the one a reader sees
            info.external_attr = 0o100644 << 16
            info.compress_type = (
                zipfile.ZIP_DEFLATED if data and name.endswith(TEXT) else zipfile.ZIP_STORED
            )
            if not name.isascii():
                info.flag_bits |= UTF8_NAME
            archive.writestr(info, data)
    print(f"wrote {ARCHIVE} from {len(names())} entries")


if __name__ == "__main__":
    main()
