# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""
Optional native ingestion engine backed by the ``netlistio-core`` extension.

The native reader parses and links in Rust and keeps the result in a columnar
store exposed through lightweight views. :func:`materialize` converts those
views into the regular :class:`~netlistio.models.spice.SpiceNetlist` object
model so the rest of NetlistIO works unchanged.
"""

from __future__ import annotations

import gc
import importlib
import logging
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from types import ModuleType
from typing import TYPE_CHECKING

from netlistio.ingestor.reader import NetlistReader
from netlistio.models.generic import Instance, NetConnection, Port, Primitive
from netlistio.models.spice import (
    MOSFET,
    NMOS,
    PMOS,
    Capacitor,
    Diode,
    Inductor,
    Model,
    Resistor,
    SpiceNetlist,
    Subckt,
)

if TYPE_CHECKING:
    import netlistio_core

__all__ = ["NativeSpiceReader", "load_core", "materialize"]

_LOGGER = logging.getLogger(__name__)
_PRIMITIVES: dict[str, type[Primitive]] = {
    cls.name: cls for cls in (Resistor, Capacitor, Inductor, MOSFET, NMOS, PMOS, Diode)
}


def load_core() -> ModuleType:
    """
    Imports the native extension module.

    :return: The ``netlistio_core`` module.
    :raises ImportError: If the extension has not been built or installed.
    """
    try:
        return importlib.import_module("netlistio_core")
    except ImportError as exc:
        raise ImportError(
            "The native engine needs the netlistio-core extension; build it with "
            "`maturin develop --release -m rust/Cargo.toml`."
        ) from exc


def _report_problems(netlist: netlistio_core.Netlist) -> None:
    """Logs each native warning and a one-line summary of link problems."""
    for message in netlist.warnings:
        _LOGGER.warning("%s", message)
    if problems := {kind: count for kind, count in sorted(netlist.link_errors.items()) if count}:
        _LOGGER.warning("Linking completed with errors: %s", ", ".join(f"{k}={v}" for k, v in problems.items()))


@contextmanager
def _gc_paused() -> Iterator[None]:
    """
    Pauses cyclic garbage collection, restoring the caller's setting afterwards.

    Building many long-lived objects makes the collector rescan all of them
    repeatedly without ever finding garbage.
    """
    was_enabled = gc.isenabled()
    gc.disable()
    try:
        yield
    finally:
        if was_enabled:
            gc.enable()


class NativeSpiceReader(NetlistReader):
    """
    SPICE reader that parses and links with the native engine.

    :meth:`read` returns the same :class:`SpiceNetlist` as
    :class:`~netlistio.ingestor.reader.SpiceReader`; :meth:`read_view` keeps the
    result in the native store, which is far smaller for large netlists.
    """

    def read(self, filepath: Path, num_workers: int | None = None) -> SpiceNetlist:
        return materialize(self.read_view(filepath, num_workers))

    def read_view(self, filepath: Path, num_workers: int | None = None) -> netlistio_core.Netlist:
        """
        Reads a netlist into the native store without building Python model objects.

        :param filepath: Root netlist file.
        :param num_workers: Parser threads (default: all cores).
        :return: A view over the linked native netlist.
        :raises OSError: If a file cannot be read; ``filename`` names it.
        """
        netlist = load_core().read(str(filepath), num_threads=num_workers)
        _report_problems(netlist)
        return netlist


class _Materializer:
    """Rebuilds model objects from native views, sharing one object per definition."""

    def __init__(self, netlist: netlistio_core.Netlist):
        self._netlist = netlist
        self._views = netlist.macros
        self._macros = {
            name: Subckt(name=name, ports=tuple(Port(p) for p in v.ports)) for name, v in self._views.items()
        }
        self._models: dict[str, Model] = {}
        self._primitives: dict[str, Primitive] = {}

    def build(self) -> SpiceNetlist:
        """Assembles the complete :class:`SpiceNetlist`."""
        for name, view in self._views.items():
            local_models = [Model(name=n, base_type=t, params=dict(p)) for n, t, p in view.models]
            self._macros[name].children = [self._instance(i) for i in view.instances] + local_models
        return SpiceNetlist(
            name=self._netlist.name,
            primitives={name: self._primitive(name) for name in self._netlist.primitives},
            macros=self._macros,
            _top_instances=[self._instance(i) for i in self._netlist.top_instances],
        )

    def _instance(self, view: netlistio_core.Instance) -> Instance:
        """Converts one instance view."""
        return Instance(
            name=view.name,
            nets=[NetConnection(net, Port(port) if port else None) for net, port in view.nets],
            params=dict(view.params),
            definition=self._definition(view),
            definition_name=view.definition_name if view.kind == "subckt" else None,
        )

    def _definition(self, view: netlistio_core.Instance) -> Subckt | Model | Primitive | None:
        """Resolves an instance's definition to the shared model object."""
        match view.definition_kind:
            case "macro":
                return self._macros[view.definition]
            case "model":
                return self._model(*view.model)
            case "primitive":
                return self._primitive(view.definition)
        return None

    def _model(self, name: str, base_type: str, params: dict[str, str]) -> Model:
        """Returns the shared :class:`Model` for a ``.model`` card."""
        return self._models.get(name) or self._models.setdefault(
            name, Model(name=name, base_type=base_type, params=dict(params))
        )

    def _primitive(self, name: str) -> Primitive:
        """Returns the shared primitive object for a device type."""
        return self._primitives.get(name) or self._primitives.setdefault(name, _PRIMITIVES[name]())


def materialize(netlist: netlistio_core.Netlist) -> SpiceNetlist:
    """
    Converts a native netlist into the Python object model.

    Every instance becomes a Python object, so this suits small and medium
    netlists; keep large ones as views.

    :param netlist: A netlist returned by ``netlistio_core.read``.
    :return: An equivalent :class:`SpiceNetlist`.
    """
    with _gc_paused():
        return _Materializer(netlist).build()
