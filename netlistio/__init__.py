# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""
NetlistIO: High-performance parallel netlist parser.

Provides efficient parsing of SPICE and other EDA netlist formats
with support for multi-worker parallel processing.
"""

from netlistio.ingestor.native import NativeSpiceReader
from netlistio.ingestor.reader import NetlistReader, SpiceReader
from netlistio.models.format import NetlistFormat
from netlistio.models.generic import Cell, Instance, Macro, Netlist, Port, Primitive
from netlistio.models.spice import SpiceNetlist

__all__ = [
    "NativeSpiceReader",
    "NetlistReader",
    "SpiceReader",
    "NetlistFormat",
    "Cell",
    "Instance",
    "Macro",
    "Netlist",
    "Port",
    "Primitive",
    "SpiceNetlist",
]
