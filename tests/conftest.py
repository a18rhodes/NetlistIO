# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Shared pytest configuration and fixtures."""

# pylint: disable=missing-function-docstring,import-outside-toplevel,redefined-outer-name

from pathlib import Path

import pytest

from netlistio.models.spice import Model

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


def _canonical_model(model) -> tuple:
    return (model.name, model.base_type, sorted(model.params.items()))


def _canonical_definition(definition) -> tuple | None:
    if definition is None:
        return None
    detail = _canonical_model(definition) if isinstance(definition, Model) else [p.name for p in definition.ports]
    return (type(definition).__name__, definition.name, detail)


def _canonical_macro(macro) -> dict:
    return {
        "ports": [p.name for p in macro.ports],
        "instances": [_canonical_instance(i) for i in macro.instances],
        "models": [_canonical_model(c) for c in macro.children if isinstance(c, Model)],
    }


def _canonical_instance(inst) -> tuple:
    nets = tuple((net, port.name if port else None) for net, port in inst.nets)
    return (
        inst.name,
        _canonical_definition(inst.definition),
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
            "macros": {name: _canonical_macro(m) for name, m in netlist.macros.items()},
            "top": [_canonical_instance(i) for i in netlist.top_instances],
            "primitives": sorted(netlist.primitives),
        }

    return _canonical
