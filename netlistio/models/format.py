# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Defines supported netlist format types."""

from enum import Enum, auto

__all__ = ["NetlistFormat"]


class NetlistFormat(Enum):
    """Enumeration of supported netlist file formats."""

    SPICE = auto()
