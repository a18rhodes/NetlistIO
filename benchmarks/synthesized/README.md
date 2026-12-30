# Synthesized netlist benchmarks

Transistor-level SPICE netlists built from a real design: picorv32 synthesized with Yosys to SKY130 high-density standard cells, then expanded with the SkyWater cell netlists and replicated to reach a target size.

## Results

Measured on a small cloud VM (2 cores, 8 GiB RAM) with two workers. Native rows are the best of two or three runs, Python rows a single run. Times cover parse and link; peak is resident memory above the interpreter baseline.

| Netlist | Size | Python | Native | Python peak | Native peak |
|---|---:|---:|---:|---:|---:|
| `cellflat_x78` | 62 MiB | 48.9 s | 0.5 s | 2.7 GiB + 3.9 GiB worker | 232 MiB |
| `xtorflat_x6` | 56 MiB | 27.6 s | 0.5 s | 1.7 GiB + 2.1 GiB worker | 175 MiB |
| `xtorflat_x109` | 1.0 GiB | not run | 10.1 s | | 1.4 GiB |
| `cellflat_x1335` | 1.1 GiB | not run | 13.1 s | | 1.9 GiB |

The native column is `read_view`, which keeps the data in the native store. Reading into Python objects (`native-objects`) takes 4.8 s and 3.0 s on the first two netlists.

Peak memory depends on what the netlist holds, not only on its size. Shorter lines and more unique names cost more per byte of input:

| Contents | Size | Native peak / file size |
|---|---:|---:|
| Replicated picorv32, transistor-flat | 1.0 GiB | 1.4x |
| Extracted RC, DSPF-like | 500 MiB | 2.8x |
| Extracted RC, DSPF-like | 100 MiB | 4.1x |
| Every name unique | 100 MiB | 6.6x |
| Nine-character lines (`R1 1 2 1`) | 100 MiB | 9.7x |

Limitations:

- Replicated cores repeat the same structure; a real SoC has more varied names and fanout. The RC netlists above are synthetic.
- Scanning and merging are serial, so extra threads help parsing only.
- The Python figures were not rerun for this version of the native engine.

## Shapes

- `hier`: cell library include, one core subcircuit, and a top instantiating it N times. Small on disk; exercises linking.
- `cellflat`: every standard-cell instance of every core in one top subcircuit, like a block-level LVS netlist.
- `xtorflat`: every transistor of every core in one top subcircuit, like a fully flattened extracted netlist.

## Running

Requires `git` and `yosys`; the native engine must be built (`maturin develop --release -m rust/Cargo.toml`). `bench.py` runs only on Linux because it reads memory use from `/proc`.

```bash
bash benchmarks/synthesized/prepare.sh            # fetch inputs, synthesize to work/picorv32.json

python benchmarks/synthesized/build_netlists.py \
    --json benchmarks/synthesized/work/picorv32.json \
    --cells benchmarks/synthesized/work/sky130_fd_sc_hd/cells \
    --shape xtorflat --target-mb 1024 --out /scratch/nio_bench

python benchmarks/synthesized/bench.py /scratch/nio_bench/picorv32_xtorflat_x*.sp --engines native --workers 16
```

`bench.py` runs every read in a fresh interpreter. Engines: `python` (`SpiceReader`), `native` (`read_view`, data stays in the native store) and `native-objects` (`read`, materialized into Python objects).
