# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""
Measures parse-and-link time and memory for the Python and native engines.

Each measurement runs in a fresh interpreter so peak resident memory belongs
to that read alone. Engines:

* ``python``: :class:`~netlistio.ingestor.reader.SpiceReader`.
* ``native``: :meth:`~netlistio.ingestor.native.NativeSpiceReader.read_view`
  (data stays in the native store).
* ``native-objects``: :meth:`~netlistio.ingestor.native.NativeSpiceReader.read`
  (materialized into the Python object model).
"""

import argparse
import gc
import json
import logging
import resource
import subprocess
import sys
import time
from pathlib import Path

from netlistio.ingestor.native import NativeSpiceReader
from netlistio.ingestor.reader import SpiceReader

__all__ = ["main", "measure"]

_ENGINES = ("python", "native", "native-objects")


def _rss_mib() -> float:
    """Current resident set size of this process in MiB."""
    with open("/proc/self/statm", encoding="ascii") as statm:
        return int(statm.read().split()[1]) * resource.getpagesize() / 2**20


def _reader(engine: str):
    """Returns a callable ``(path, workers) -> result`` for the engine."""
    if engine == "python":
        return lambda path, n: SpiceReader().read(path, num_workers=n)
    reader = NativeSpiceReader()
    return reader.read_view if engine == "native" else reader.read


def _child(engine: str, path: Path, workers: int) -> None:
    """Performs one read and prints its cost as JSON."""
    logging.disable(logging.WARNING)
    read = _reader(engine)
    gc.collect()
    baseline = _rss_mib()
    start = time.perf_counter()
    result = read(path, workers)
    seconds = time.perf_counter() - start
    gc.collect()
    usage = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024
    children = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss / 1024
    print(
        json.dumps(
            {
                "seconds": seconds,
                "peak_mib": usage - baseline,
                "worker_peak_mib": children,
                "retained_mib": _rss_mib() - baseline,
                "store_mib": result.heap_bytes() / 2**20 if engine == "native" else None,
            }
        )
    )


def measure(engine: str, path: Path, workers: int) -> dict:
    """
    Runs one read in a fresh interpreter.

    :param engine: One of ``python``, ``native`` or ``native-objects``.
    :param path: Netlist to read.
    :param workers: Worker processes or threads.
    :return: Timing and memory figures for the read.
    """
    cmd = [sys.executable, __file__, "--child", engine, str(path), str(workers)]
    return json.loads(subprocess.run(cmd, check=True, capture_output=True, text=True).stdout)


def main() -> None:
    """Command-line entry point."""
    if sys.argv[1:2] == ["--child"]:
        _child(sys.argv[2], Path(sys.argv[3]), int(sys.argv[4]))
        return
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", maxsplit=1)[0])
    parser.add_argument("netlists", type=Path, nargs="+")
    parser.add_argument("--engines", nargs="+", choices=_ENGINES, default=list(_ENGINES))
    parser.add_argument("--workers", type=int, default=2)
    parser.add_argument("--repeats", type=int, default=1, help="keep the fastest of N runs")
    parser.add_argument("--json", type=Path, help="also write results here")
    args = parser.parse_args()
    rows = []
    print(f"{'netlist':40s} {'MiB':>7s} {'engine':15s} {'sec':>8s} {'peak':>8s} {'workers':>8s} {'retain':>8s}")
    for path in args.netlists:
        size = path.stat().st_size / 2**20
        for engine in args.engines:
            runs = [measure(engine, path, args.workers) for _ in range(args.repeats)]
            best = min(runs, key=lambda r: r["seconds"])
            rows.append({"netlist": path.name, "size_mib": size, "engine": engine, **best})
            print(
                f"{path.name:40s} {size:7.1f} {engine:15s} {best['seconds']:8.2f} {best['peak_mib']:8.0f}"
                f" {best['worker_peak_mib']:8.0f} {best['retained_mib']:8.0f}",
                flush=True,
            )
    if args.json:
        args.json.write_text(json.dumps(rows, indent=1))


if __name__ == "__main__":
    main()
