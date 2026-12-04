# Synthesized netlist benchmarks

Transistor-level SPICE netlists built from a real design: picorv32 synthesized with Yosys to SKY130 high-density standard cells, then expanded with the SkyWater cell netlists and replicated to reach a target size.

## Results

On a small cloud VM (2 cores, 7 GiB RAM), two workers, one run each. Times cover parse and link; peak is resident memory above the interpreter baseline.

| Netlist | Size | Python | Native | Python peak | Native peak |
|---|---:|---:|---:|---:|---:|
| `cellflat_x78` | 62 MiB | 48.9 s | 0.53 s | 2.7 GiB + 3.9 GiB worker | 180 MiB |
| `xtorflat_x6` | 56 MiB | 27.6 s | 0.55 s | 1.7 GiB + 2.1 GiB worker | 127 MiB |
| `xtorflat_x109` | 1.05 GiB | not run | 9.3 s | (~45 GiB extrapolated) | 2.1 GiB |
| `cellflat_x1335` | 1.1 GiB | not run | 11.8 s | | 2.5 GiB |

Materializing the native result into the Python object model (`native-objects`) took 10.8 s / 1.4 GiB and 6.6 s / 1.0 GiB on the two 60 MiB netlists, so drop-in use is still several times faster than the Python reader.

Native output matches the Python reader exactly on every shape, with and without forced region splitting. Native time scales linearly from 56 MiB to 1 GiB; splitting large regions gives 1.56x on two threads for the flat case.

Limitations:

- Native peak memory is about 2x the file size at 1 GiB (store columns are about 1x; the rest is allocator overhead), so tens of GiB still need a large machine.
- Replicated cores repeat the same structure; a real SoC has more varied names and fanout.
- Only two cores were available, so thread scaling beyond that is unmeasured.

## Shapes

- `hier`: cell library include, one core subcircuit, and a top instantiating it N times. Small on disk; exercises linking.
- `cellflat`: every standard-cell instance of every core in one top subcircuit, like a block-level LVS netlist.
- `xtorflat`: every transistor of every core in one top subcircuit, like a fully flattened extracted netlist.

## Running

Requires `git` and `yosys`; the native engine must be built (`maturin develop --release -m rust/Cargo.toml`).

```bash
bash benchmarks/synthesized/prepare.sh            # fetch inputs, synthesize to work/picorv32.json

python benchmarks/synthesized/build_netlists.py \
    --json benchmarks/synthesized/work/picorv32.json \
    --cells benchmarks/synthesized/work/sky130_fd_sc_hd/cells \
    --shape xtorflat --target-mb 1024 --out /scratch/nio_bench

python benchmarks/synthesized/bench.py /scratch/nio_bench/picorv32_xtorflat_x*.sp --engines native --workers 16
```

`bench.py` runs every read in a fresh interpreter. Engines: `python` (`SpiceReader`), `native` (`read_view`, data stays in the native store) and `native-objects` (`read`, materialized into Python objects).
