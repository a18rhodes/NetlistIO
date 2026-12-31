# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""
Native engine parity against the external vsdsram_sky130 corpus.

Every SPICE entry point in the corpus is read by both engines and compared in
canonical form. Tests run only when --integration is passed to pytest.
"""

# pylint: disable=missing-function-docstring

from pathlib import Path

import pytest

from netlistio.ingestor.native import NativeSpiceReader
from netlistio.ingestor.reader import SpiceReader

pytest.importorskip("netlistio_core", reason="netlistio-core extension not built")

CORPUS = Path(__file__).parent.parent / "data" / "foundry" / "sram"
ENTRY_POINTS = sorted(p for p in CORPUS.rglob("*") if p.suffix in {".sp", ".spice"} and p.is_file())


@pytest.mark.integration
@pytest.mark.parametrize("path", ENTRY_POINTS, ids=lambda p: str(p.relative_to(CORPUS)))
def test_native_matches_python_reader(path, canonical):
    assert canonical(NativeSpiceReader().read(path, num_workers=1)) == canonical(
        SpiceReader().read(path, num_workers=1)
    )
