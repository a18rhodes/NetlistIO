"""Shared pytest configuration and fixtures."""

# pylint: disable=missing-function-docstring,import-outside-toplevel,redefined-outer-name

from pathlib import Path

import pytest

FIXTURES_DIR = Path(__file__).parent / "fixtures"


def pytest_addoption(parser):
    parser.addoption("--integration", action="store_true", default=False, help="Run integration tests")


def pytest_configure(config):
    config.addinivalue_line("markers", "integration: requires external data (run with --integration)")


def pytest_collection_modifyitems(config, items):
    if not config.getoption("--integration"):
        skip = pytest.mark.skip(reason="pass --integration to run")
        for item in items:
            if "integration" in item.keywords:
                item.add_marker(skip)


@pytest.fixture
def fixture_path():
    def _get(name: str) -> Path:
        return FIXTURES_DIR / name

    return _get


@pytest.fixture
def open_fixture_mmap(fixture_path):
    from netlistio.ingestor.common import open_mmap

    def _open(name: str):
        return open_mmap(fixture_path(name))

    return _open


@pytest.fixture
def tmp_spice(tmp_path):
    def _write(content: str) -> Path:
        p = tmp_path / "test.sp"
        p.write_text(content)
        return p

    return _write


@pytest.fixture(autouse=True)
def _patch_plt_show(monkeypatch):
    try:
        import matplotlib.pyplot as plt

        monkeypatch.setattr(plt, "show", lambda: None)
    except ImportError:
        pass


def _canonical_instance(inst) -> tuple:
    definition = inst.definition.name if inst.definition is not None else None
    nets = tuple((net, port.name if port else None) for net, port in inst.nets)
    return (
        inst.name,
        type(inst.definition).__name__,
        definition,
        inst.definition_name,
        nets,
        sorted(inst.params.items()),
    )


@pytest.fixture
def canonical():
    """Reduces a linked netlist to comparable plain data, for cross-engine parity checks."""

    def _canonical(netlist) -> dict:
        return {
            "name": netlist.name,
            "macros": {
                name: ([p.name for p in m.ports], [_canonical_instance(i) for i in m.instances])
                for name, m in netlist.macros.items()
            },
            "top": [_canonical_instance(i) for i in netlist.top_instances],
            "primitives": sorted(netlist.primitives),
        }

    return _canonical
