# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""
Shared utilities for parser components.

Provides common functionality like memory-mapped file handling used
across scanner and parser implementations.
"""

import contextlib
import mmap
from pathlib import Path
from typing import Iterator

__all__ = ["open_mmap"]


@contextlib.contextmanager
def open_mmap(filepath: str | Path) -> Iterator[mmap.mmap]:
    """
    Opens a file as a read-only memory-mapped object.

    :param filepath: Path to the file to map.
    :return: Context manager yielding a readable mmap.
    """
    with open(filepath, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as mm:
        yield mm
