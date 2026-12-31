# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""
Builds transistor-level SPICE benchmark netlists from a Yosys-synthesized design.

The input is a flattened gate-level netlist in Yosys JSON form, mapped to the
SKY130 high-density standard cells, plus the per-cell SPICE files from the
SkyWater library. Three shapes are emitted, each replicating the core ``N``
times so file size can be scaled to a target:

* ``hier``: cell library include, one core subcircuit, and a top that
  instantiates it ``N`` times. Small on disk; exercises linking.
* ``cellflat``: every standard-cell instance of every core inside one top
  subcircuit, the shape of a block-level LVS netlist.
* ``xtorflat``: every transistor of every core inside one top subcircuit, the
  shape of a fully flattened extracted netlist.

Output is streamed, so netlists larger than memory can be produced.
"""

import argparse
import json
import re
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import TextIO

__all__ = ["CellLibrary", "Core", "build", "main"]

_POWER_NETS = {"VPWR": "VPWR", "VPB": "VPWR", "VGND": "VGND", "VNB": "VGND"}
_SHARED_PORTS = {"clk", "resetn"}
_UNSAFE = re.compile(r"[\s=]")


def _sanitize(name: str) -> str:
    """Makes a Yosys identifier safe as a single SPICE token."""
    return _UNSAFE.sub("_", name.lstrip("\\"))


@dataclass(frozen=True, slots=True)
class CellDef:
    """A standard cell's port order and transistor-level body."""

    name: str
    ports: tuple[str, ...]
    body: tuple[tuple[str, ...], ...]


class CellLibrary:
    """
    Standard-cell SPICE definitions keyed by cell name.

    :param cells_dir: The ``cells`` directory of the SkyWater library checkout.
    """

    def __init__(self, cells_dir: Path):
        self.cells: dict[str, CellDef] = {}
        self.sources: list[Path] = sorted(cells_dir.glob("*/*.spice"))
        for path in self.sources:
            self._load(path)

    def _load(self, path: Path) -> None:
        """Parses one cell file into a :class:`CellDef`."""
        lines = _logical_lines(path.read_text())
        header = next(tokens for tokens in lines if tokens[0].lower() == ".subckt")
        body = tuple(tokens for tokens in lines if not tokens[0].startswith("."))
        self.cells[header[1]] = CellDef(header[1], header[2:], body)

    def device_models(self) -> dict[str, int]:
        """
        Collects device models referenced by cell bodies with their port count.

        :return: Mapping of model name to number of terminals.
        """
        return {
            model: len(nets)
            for cell in self.cells.values()
            for line in cell.body
            for model, nets in [_split_device(line)]
            if model not in self.cells
        }


def _logical_lines(text: str) -> list[tuple[str, ...]]:
    """Tokenizes SPICE text into logical lines, joining ``+`` continuations and dropping comments."""
    lines: list[list[str]] = []
    for raw in text.splitlines():
        if not (stripped := raw.strip()) or stripped.startswith("*"):
            continue
        if stripped.startswith("+") and lines:
            lines[-1].extend(stripped[1:].split())
        else:
            lines.append(stripped.split())
    return [tuple(tokens) for tokens in lines]


def _split_device(tokens: tuple[str, ...]) -> tuple[str, list[str]]:
    """Splits a device line into its model name and terminal nets."""
    positional = [t for t in tokens[1:] if "=" not in t]
    return positional[-1], positional[:-1]


@dataclass(frozen=True, slots=True)
class Core:
    """
    One synthesized core: its ports and cell instances with resolved net names.

    :param name: Module name.
    :param ports: Bit-level port names in declaration order.
    :param instances: ``(name, cell_type, {pin: net})`` per cell instance.
    """

    name: str
    ports: tuple[str, ...]
    instances: tuple[tuple[str, str, dict[str, str]], ...]

    @classmethod
    def from_yosys_json(cls, json_path: Path, top: str) -> "Core":
        """
        Loads a flattened module from Yosys ``write_json`` output.

        :param json_path: Yosys JSON netlist.
        :param top: Name of the synthesized module.
        :return: The core with every connection resolved to a net name.
        """
        module = json.loads(json_path.read_text())["modules"][top]
        bit_names = _name_bits(module)
        ports = tuple(
            _port_name(name, i, len(info["bits"]))
            for name, info in module["ports"].items()
            for i in range(len(info["bits"]))
        )
        instances = tuple(
            (
                f"_{index}_",
                cell["type"],
                {pin: _bit_net(bit_names, bits[0]) for pin, bits in cell["connections"].items()},
            )
            for index, cell in enumerate(module["cells"].values())
        )
        return cls(top, ports, instances)


def _port_name(name: str, index: int, width: int) -> str:
    """Bit-level name for a port, indexed only when wider than one bit."""
    return _sanitize(name) if width == 1 else f"{_sanitize(name)}[{index}]"


def _name_bits(module: dict) -> dict[int, str]:
    """Assigns each bit the first visible net name, ports taking precedence."""
    names: dict[int, str] = {}
    visible = [*module["ports"].items(), *((n, i) for n, i in module["netnames"].items() if not i.get("hide_name"))]
    for name, info in visible:
        for i, bit in enumerate(info["bits"]):
            names.setdefault(bit, _port_name(name, i, len(info["bits"])))
    return names


def _bit_net(bit_names: dict[int, str], bit: int | str) -> str:
    """Resolves a Yosys bit (or constant) to a net name."""
    if bit in ("0", "x", "z"):
        return "VGND"
    if bit == "1":
        return "VPWR"
    return bit_names.get(bit, f"_n{bit}_")


def _cell_nets(library: CellLibrary, cell_type: str, pins: dict[str, str]) -> list[str]:
    """Orders an instance's connections by the cell's SPICE port list; unconnected pins get a private net."""
    return [_POWER_NETS.get(port) or pins.get(port, f"_nc_{port}_") for port in library.cells[cell_type].ports]


def _scoped(prefix: str, net: str) -> str:
    """Prefixes a net with a hierarchy path unless it is global power or shared by every core."""
    return net if net in ("VPWR", "VGND") or net in _SHARED_PORTS else f"{prefix}/{net}"


def write_library(library: CellLibrary, out: TextIO) -> None:
    """
    Writes the device stand-ins and every standard cell definition.

    :param library: Parsed cell library.
    :param out: Destination stream.
    """
    out.write("* SKY130 hd cell library with device stand-ins\n")
    for model, arity in sorted(library.device_models().items()):
        ports = " ".join(f"t{i}" for i in range(arity))
        device = f"M0 {ports} {model.removeprefix('sky130_fd_pr__')}" if arity == 4 else f"D0 t0 t1 {model}"
        out.write(f".subckt {model} {ports}\n{device}\n.ends {model}\n")
    for path in library.sources:
        out.write(path.read_text())
        out.write("\n")


def _core_subckt(library: CellLibrary, core: Core, out: TextIO) -> None:
    """Writes the core as a subcircuit of standard-cell instances."""
    out.write(f".subckt {core.name} {' '.join(core.ports)} VPWR VGND\n")
    for name, cell_type, pins in core.instances:
        out.write(f"X{name} {' '.join(_cell_nets(library, cell_type, pins))} {cell_type}\n")
    out.write(f".ends {core.name}\n")


def _core_port_nets(core: Core, index: int) -> list[str]:
    """Top-level nets connected to one core instance's ports."""
    return [port if port in _SHARED_PORTS else f"core{index}_{port}" for port in core.ports]


def write_hier(library_name: str, library: CellLibrary, core: Core, copies: int, out: TextIO) -> None:
    """
    Writes the hierarchical shape: include, core subcircuit, top with ``copies`` cores.

    :param library_name: File name of the cell library to include.
    :param library: Parsed cell library.
    :param core: Synthesized core.
    :param copies: Number of core instances.
    :param out: Destination stream.
    """
    out.write(f'* {core.name} x{copies}, hierarchical\n.include "{library_name}"\n')
    _core_subckt(library, core, out)
    out.write(".subckt top clk resetn VPWR VGND\n")
    for i in range(copies):
        out.write(f"Xcore{i} {' '.join(_core_port_nets(core, i))} VPWR VGND {core.name}\n")
    out.write(".ends top\n")


def _cellflat_lines(library: CellLibrary, core: Core, index: int) -> Iterator[str]:
    """Yields one core's standard-cell instances flattened into the top scope."""
    prefix = f"c{index}"
    for name, cell_type, pins in core.instances:
        nets = " ".join(_scoped(prefix, net) for net in _cell_nets(library, cell_type, pins))
        yield f"X{prefix}/{name} {nets} {cell_type}\n"


def _expand(library: CellLibrary, cell: CellDef, mapping: dict[str, str], scope: str) -> Iterator[str]:
    """Yields a cell's devices with ports mapped and internal nets scoped, recursing into nested cells."""
    for tokens in cell.body:
        model, nets = _split_device(tokens)
        flat = [mapping.get(n) or f"{scope}/{n}" for n in nets]
        if (child := library.cells.get(model)) is not None:
            yield from _expand(library, child, dict(zip(child.ports, flat)), f"{scope}/{tokens[0]}")
            continue
        params = " ".join(t for t in tokens[1:] if "=" in t)
        yield f"X{scope}/{tokens[0]} {' '.join(flat)} {model} {params}\n"


def _xtorflat_lines(library: CellLibrary, core: Core, index: int) -> Iterator[str]:
    """Yields one core's transistors flattened into the top scope."""
    prefix = f"c{index}"
    for name, cell_type, pins in core.instances:
        cell = library.cells[cell_type]
        mapping = dict(zip(cell.ports, (_scoped(prefix, n) for n in _cell_nets(library, cell_type, pins))))
        yield from _expand(library, cell, mapping, f"{prefix}/{name}")


def write_flat(library_name: str, library: CellLibrary, core: Core, copies: int, shape: str, out: TextIO) -> None:
    """
    Writes a flattened shape: every instance of every core inside one top subcircuit.

    :param library_name: File name of the cell library to include.
    :param library: Parsed cell library.
    :param core: Synthesized core.
    :param copies: Number of core replicas.
    :param shape: ``"cellflat"`` or ``"xtorflat"``.
    :param out: Destination stream.
    """
    lines = _cellflat_lines if shape == "cellflat" else _xtorflat_lines
    out.write(f'* {core.name} x{copies}, {shape}\n.include "{library_name}"\n')
    out.write(".subckt top clk resetn VPWR VGND\n")
    for i in range(copies):
        out.writelines(lines(library, core, i))
    out.write(".ends top\n")


def build(library: CellLibrary, core: Core, shape: str, copies: int, out_dir: Path) -> Path:
    """
    Writes one benchmark netlist and the shared cell library next to it.

    :param library: Parsed cell library.
    :param core: Synthesized core.
    :param shape: ``"hier"``, ``"cellflat"`` or ``"xtorflat"``.
    :param copies: Number of core replicas.
    :param out_dir: Output directory.
    :return: Path of the generated top-level netlist.
    """
    out_dir.mkdir(parents=True, exist_ok=True)
    library_name = "sky130_fd_sc_hd.sp"
    if not (library_path := out_dir / library_name).exists():
        partial_path = library_path.with_suffix(".partial")
        with partial_path.open("w") as out:
            write_library(library, out)
        partial_path.replace(library_path)
    target = out_dir / f"{core.name}_{shape}_x{copies}.sp"
    with target.open("w", buffering=1 << 20) as out:
        if shape == "hier":
            write_hier(library_name, library, core, copies, out)
        else:
            write_flat(library_name, library, core, copies, shape, out)
    return target


def _copies_for(library: CellLibrary, core: Core, shape: str, target_mb: float) -> int:
    """Estimates the replica count that reaches ``target_mb`` for a flat shape."""
    lines = _cellflat_lines if shape == "cellflat" else _xtorflat_lines
    per_copy = sum(len(line) for line in lines(library, core, 0))
    return max(1, round(target_mb * 2**20 / per_copy))


def main() -> None:
    """Command-line entry point."""
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", maxsplit=1)[0])
    parser.add_argument("--json", type=Path, required=True, help="Yosys write_json output")
    parser.add_argument("--top", default="picorv32", help="synthesized module name")
    parser.add_argument("--cells", type=Path, required=True, help="SkyWater sky130_fd_sc_hd cells directory")
    parser.add_argument("--shape", choices=["hier", "cellflat", "xtorflat"], required=True)
    size = parser.add_mutually_exclusive_group(required=True)
    size.add_argument("--copies", type=int, help="number of core replicas")
    size.add_argument("--target-mb", type=float, help="approximate output size for flat shapes")
    parser.add_argument("--out", type=Path, required=True, help="output directory")
    args = parser.parse_args()
    library, core = CellLibrary(args.cells), Core.from_yosys_json(args.json, args.top)
    copies = args.copies or _copies_for(library, core, args.shape, args.target_mb)
    path = build(library, core, args.shape, copies, args.out)
    print(f"{path} ({path.stat().st_size / 2**20:.1f} MiB, {copies} copies)")


if __name__ == "__main__":
    main()
