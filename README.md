# NetlistIO

Parallel SPICE netlist parser with a bipartite graph builder and PyTorch Geometric export.

NetlistIO reads SPICE netlists, including multi-file hierarchies resolved through `.include` and `.lib` directives, and produces a linked object model. From that model you can build a bipartite net/instance graph and export it as a `HeteroData` object for graph neural network workflows.

## Motivation

This is the data pipeline layer for a GNN-based circuit topology classifier. The target corpora are SKY130 standard cells, OpenCores gate-level Verilog, and open analog datasets (AnalogGenie, AMSNet). See [docs/architecture.md](docs/architecture.md) for the design and [docs/roadmap.md](docs/roadmap.md) for what is planned.

## Features

- Memory-maps input files and splits them into independently parseable byte ranges, then dispatches those ranges to a worker pool.
- Resolves the include graph iteratively: `.include`, `.lib file section`, and Cadence `[! ...]` / `[? ...]` variants. Already-visited regions are deduplicated to prevent infinite loops on circular includes.
- Links instances to definitions: tree-shaking from top-level instances, topological sort, cycle detection.
- Infers NMOS/PMOS type from model name before `.model` resolution.
- Builds a bipartite net/instance graph. Each net and each device instance is a node; each terminal connection is an edge. Terminal roles (gate, drain, source, bulk) are encoded as edge features.
- Exports to `HeteroData` via `to_pyg()`. Instance features are one-hot over model vocabulary; net features encode fanout and net type (port/signal/power/ground); edge features are one-hot over terminal name. The representation matches the bipartite multigraph used in GANA (Kunal et al., DATE 2020).
- `ScanStrategy`, `LineParser`, `ChunkParser`, and `LibraryProcessor` are abstract base classes. Adding a new format means implementing those four interfaces.

## Installation

Not yet on PyPI. Install from source:

```bash
git clone https://github.com/a18rhodes/NetlistIO
cd NetlistIO
poetry install                      # core only
poetry install --extras pyg         # + CPU torch + torch_geometric
```

For GPU (CUDA) builds, reinstall torch after the `--extras pyg` step:

```bash
# CUDA 12.4
poetry run pip install torch --index-url https://download.pytorch.org/whl/cu124

# CUDA 11.8
poetry run pip install torch --index-url https://download.pytorch.org/whl/cu118
```

`torch_geometric` stays as-is regardless of CUDA variant.

## Example output

Five-transistor OTA from the [ALIGN benchmark suite](https://github.com/ALIGN-analoglayout/ALIGN-public).

**Bipartite graph** (net nodes left, device nodes right — the DS/GNN view):

![Five-transistor OTA bipartite graph](docs/img/five_transistor_ota_bipartite.png)

**Device projection** (instance-only, edge width = number of shared nets — the EE view):

![Five-transistor OTA device graph](docs/img/five_transistor_ota_device.png)

## Usage

### Python API

```python
from netlistio import SpiceReader

netlist = SpiceReader().read("path/to/top.sp")

for name, subckt in netlist.macros.items():
    print(f"{name}: {len(list(subckt.instances))} instances")

from netlistio.graph_analysis import CircuitGraph

cg = CircuitGraph.from_macro(netlist.macros["my_ota"])
data = cg.to_pyg()   # torch_geometric.data.HeteroData
```

### Native engine (experimental)

`rust/` holds an optional Rust implementation of the scanner, parser and linker (`netlistio-core`). It produces the same linked result as `SpiceReader` while keeping data in a columnar store, which is much faster and smaller on large netlists. It supports Linux and macOS. Build it into the current environment with:

```bash
poetry run pip install maturin
poetry run maturin develop --release -m rust/Cargo.toml
```

```python
from netlistio.ingestor.native import NativeSpiceReader

netlist = NativeSpiceReader().read("path/to/top.sp")       # same SpiceNetlist as SpiceReader
view = NativeSpiceReader().read_view("path/to/top.sp")     # stays in the native store
print(view.macros["my_ota"].instances[0].nets)
```

`read_view` returns lightweight views (`Netlist`, `Macro`, `Instance`) over the store; `materialize()` converts them to the regular object model when downstream code needs it. [docs/native-engine.md](docs/native-engine.md) explains how the engine works for readers who do not know Rust. Benchmarks against synthesized SKY130 netlists live in [benchmarks/synthesized](benchmarks/synthesized/README.md).

### CLI

```bash
# Scanner output: byte-range regions discovered in the file
netlistio regions top.sp

# Parse, link, and summarize
netlistio parse top.sp

# Full linked tree dump
netlistio dump top.sp

# Connectivity statistics
netlistio graph top.sp --stats

# Render the graph (requires matplotlib)
netlistio graph top.sp --output topology.svg
netlistio graph top.sp --subckt my_ota --output ota.png

# Export a PyG HeteroData file
netlistio to-pyg top.sp output.pt
netlistio to-pyg top.sp output.pt --subckt my_ota
```

Use `-v` / `-vv` for verbose logging, `-q` to suppress warnings.

## License

Mozilla Public License 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

You can use NetlistIO anywhere, including inside commercial and closed-source tools. If you distribute a modified version of its files, those files must stay available under the same license.

Version 0.2.0 and earlier were released under Apache 2.0 and stay under it. The circuits in `tests/fixtures/align/` come from ALIGN-public and are also Apache 2.0.
