# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""
Native SPICE ingestion engine for NetlistIO.

Views share one immutable store and are cheap to create; compare them with
``==`` rather than ``is``. Views cannot be pickled; use
``netlistio.ingestor.native.materialize`` to obtain plain Python objects.
"""

from os import PathLike

__all__ = ["Instance", "Macro", "Netlist", "read"]

ModelInfo = tuple[str, str, dict[str, str]]

class Netlist:
    """A linked netlist backed by the native store."""

    @property
    def name(self) -> str:
        """File name of the root netlist."""

    @property
    def macros(self) -> dict[str, Macro]:
        """Linked subcircuits keyed by name, dependencies before dependents."""

    @property
    def top_instances(self) -> list[Instance]:
        """Instances outside any subcircuit, in source order."""

    @property
    def primitives(self) -> list[str]:
        """Names of the primitive device types referenced by linked instances."""

    @property
    def link_errors(self) -> dict[str, int]:
        """Link problem counts: ``undefined``, ``duplicate``, ``port_mismatch`` and ``cycle``."""

    @property
    def warnings(self) -> list[str]:
        """Messages for every skipped include and the first few link problems of each kind."""

    def heap_bytes(self) -> int:
        """Bytes allocated by the store's columns and name table."""

    def stats(self) -> dict[str, int]:
        """Row counts of the main store tables."""

class Macro:
    """A subcircuit definition."""

    @property
    def name(self) -> str:
        """Subcircuit name."""

    @property
    def ports(self) -> list[str]:
        """Formal port names in declaration order."""

    @property
    def instances(self) -> list[Instance]:
        """Instances defined in the subcircuit body, in source order."""

    @property
    def models(self) -> list[ModelInfo]:
        """Local ``.model`` cards as ``(name, base_type, params)`` tuples."""

    def to_dict(self) -> dict[str, object]:
        """Plain-data snapshot for printing and debugging."""

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class Instance:
    """A device or subcircuit instance."""

    @property
    def name(self) -> str:
        """Instance name as written, including its prefix letter."""

    @property
    def kind(self) -> str:
        """Element kind from the prefix: ``subckt``, ``nmos``, ``resistor``, ..."""

    @property
    def definition_name(self) -> str | None:
        """Model or subcircuit name as written on the line, if any."""

    @property
    def definition(self) -> str | None:
        """Name of the resolved definition, or ``None`` when unresolved."""

    @property
    def definition_kind(self) -> str | None:
        """What the definition resolved to: ``macro``, ``model``, ``primitive`` or ``None``."""

    @property
    def model(self) -> ModelInfo | None:
        """The resolved ``.model`` card as ``(name, base_type, params)``, if any."""

    @property
    def nets(self) -> list[tuple[str, str | None]]:
        """``(net, port)`` pairs; ``port`` is ``None`` when the port count did not match."""

    @property
    def params(self) -> dict[str, str]:
        """Instance parameters as written (``key=value``)."""

    def to_dict(self) -> dict[str, object]:
        """Plain-data snapshot for printing and debugging."""

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

def read(
    path: str | PathLike[str],
    num_threads: int | None = None,
    max_region_bytes: int | None = None,
) -> Netlist:
    """
    Parses and links a SPICE netlist and every file it includes.

    :param path: Root netlist file.
    :param num_threads: Worker threads for region parsing (default: all cores).
    :param max_region_bytes: Regions larger than this are parsed as several pieces.
    :return: The linked netlist.
    :raises OSError: If a file cannot be read; ``filename`` names it.
    :raises OverflowError: If the netlist exceeds the store's id space.
    """
