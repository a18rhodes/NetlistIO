"""Tests for the native engine: parity with SpiceReader, views and materialization."""

# pylint: disable=missing-class-docstring,missing-function-docstring,redefined-outer-name

import errno
import logging
import sys
import weakref
from pathlib import Path

import pytest

from netlistio.ingestor.native import NativeSpiceReader, load_core, materialize
from netlistio.ingestor.reader import SpiceReader
from netlistio.models.spice import NMOS, Model, Subckt

core = pytest.importorskip("netlistio_core", reason="netlistio-core extension not built")

FIXTURES = sorted(p for p in (Path(__file__).parent / "fixtures").rglob("*") if p.suffix in {".sp", ".cir", ".lib"})


@pytest.fixture
def write_netlist(tmp_path):
    def _write(text: str, name: str = "top.sp") -> Path:
        (path := tmp_path / name).write_text(text)
        return path

    return _write


class TestParity:
    @pytest.mark.parametrize("path", FIXTURES, ids=lambda p: p.name)
    def test_matches_python_reader(self, path, canonical):
        expected = canonical(SpiceReader().read(path, num_workers=1))
        assert canonical(NativeSpiceReader().read(path, num_workers=1)) == expected

    @pytest.mark.parametrize("path", FIXTURES, ids=lambda p: p.name)
    def test_region_splitting_is_transparent(self, path, canonical):
        whole = canonical(materialize(core.read(str(path), num_threads=2)))
        assert canonical(materialize(core.read(str(path), num_threads=2, max_region_bytes=1))) == whole

    def test_nested_subckt_in_later_piece_replaces_outer(self, write_netlist, canonical):
        path = write_netlist(".subckt outer a b\nR1 a b 1k\n.subckt inner a b\nR2 a b 2k\n.ends inner\n.ends outer\n")
        expected = canonical(SpiceReader().read(path, num_workers=1))
        assert canonical(materialize(core.read(str(path), max_region_bytes=1))) == expected

    def test_unclosed_subckt_after_globals(self, write_netlist, canonical):
        path = write_netlist("* title\nR0 x y 1\n.subckt open a b\nR1 a b 1k\n")
        expected = canonical(SpiceReader().read(path, num_workers=1))
        assert canonical(materialize(core.read(str(path), max_region_bytes=1))) == expected


class TestMaterialize:
    def test_definitions_are_shared_objects(self, fixture_path):
        netlist = NativeSpiceReader().read(fixture_path("hierarchy.sp"))
        buf = netlist.macros["buf"]
        assert isinstance(buf, Subckt)
        assert all(i.definition is netlist.macros["inv"] for i in buf.instances)

    def test_model_definitions_and_local_models(self, write_netlist):
        path = write_netlist(
            "* models\n.model nch nmos level=1\nX1 a b nch\n"
            ".subckt cell a b\n.model loc pmos vth=0.4\nM1 a b a a loc\n.ends\n"
            "Xc a b cell\n"
        )
        netlist = NativeSpiceReader().read(path)
        top = {i.name: i for i in netlist.top_instances}
        assert isinstance(top["X1"].definition, Model)
        assert top["X1"].definition.params == {"level": "1"}
        children = netlist.macros["cell"].children
        assert children[0].definition.name == "mosfet"
        assert children[-1] == Model(name="loc", base_type="pmos", params={"vth": "0.4"})

    def test_primitive_objects_reused(self, fixture_path):
        netlist = NativeSpiceReader().read(fixture_path("mosfets.sp"))
        definitions = [i.definition for i in netlist.macros["inv"].instances]
        nmos = [d for d in definitions if isinstance(d, NMOS)]
        assert nmos
        assert all(d is nmos[0] for d in nmos)


class TestViews:
    @pytest.fixture
    def netlist(self, fixture_path):
        return NativeSpiceReader().read_view(fixture_path("hierarchy.sp"), num_workers=1)

    def test_netlist_summary(self, netlist):
        assert netlist.name == "hierarchy.sp"
        assert list(netlist.macros) == ["inv", "buf"]
        assert sorted(netlist.primitives) == ["nmos", "pmos"]
        assert netlist.link_errors == {"undefined": 0, "duplicate": 0, "cycle": 0}
        assert netlist.stats()["macros_used"] == 2
        assert netlist.heap_bytes() > 0
        assert repr(netlist) == 'Netlist("hierarchy.sp", macros=2, top_instances=1)'

    def test_views_compare_by_identity_in_store(self, netlist):
        first, again = netlist.macros["inv"], netlist.macros["inv"]
        assert first is not again
        assert first == again
        assert hash(first) == hash(again)
        assert first != netlist.macros["buf"]
        assert first != "inv"
        assert len({i for _ in range(3) for i in netlist.macros["inv"].instances}) == 2

    def test_views_support_weakrefs(self, netlist):
        inst = netlist.top_instances[0]
        assert weakref.ref(inst)() is inst
        assert weakref.ref(netlist)() is netlist

    def test_macro_view(self, netlist):
        inv = netlist.macros["inv"]
        assert inv.ports == ["in", "out", "vdd", "vss"]
        assert inv.models == []
        assert inv.to_dict() == {"name": "inv", "ports": ["in", "out", "vdd", "vss"], "instances": 2, "models": 0}
        assert repr(inv) == 'Macro("inv", ports=4, instances=2)'

    def test_instance_view(self, netlist):
        top = netlist.top_instances[0]
        assert (top.kind, top.definition, top.definition_kind, top.model) == ("subckt", "buf", "macro", None)
        assert repr(top) == 'Instance("Xbuf_inst", definition="buf")'
        pmos = netlist.macros["inv"].instances[0]
        assert pmos.to_dict()["nets"][0] == ("out", "d")
        assert pmos.definition_kind == "primitive"

    def test_unresolved_instance(self, write_netlist):
        inst = core.read(str(write_netlist("* t\nX1 a b missing\nX2 a\n"))).top_instances
        assert inst[0].definition is None and inst[0].definition_kind is None
        assert repr(inst[0]) == 'Instance("X1", definition=None)'

    def test_model_view(self, write_netlist):
        netlist = core.read(str(write_netlist("* t\n.model nch nmos level=1\nX1 a b nch\n")))
        assert netlist.top_instances[0].model == ("nch", "nmos", {"level": "1"})


class TestReaderErrors:
    def test_link_errors_are_logged(self, write_netlist, caplog):
        with caplog.at_level(logging.WARNING, logger="netlistio.ingestor.native"):
            NativeSpiceReader().read(write_netlist("* t\nX1 a b missing\n"))
        assert "undefined=1" in caplog.text

    def test_missing_file_names_the_path(self, tmp_path):
        with pytest.raises(FileNotFoundError) as excinfo:
            NativeSpiceReader().read(tmp_path / "absent.sp")
        assert excinfo.value.errno == errno.ENOENT
        assert Path(excinfo.value.filename) == tmp_path / "absent.sp"

    def test_unreadable_include_names_the_included_path(self, write_netlist, tmp_path):
        (tmp_path / "models").mkdir()
        with pytest.raises(IsADirectoryError) as excinfo:
            NativeSpiceReader().read(write_netlist('* t\n.include "models"\n'))
        assert Path(excinfo.value.filename).name == "models"

    @pytest.mark.parametrize(
        "directive",
        ['.include "gone.sp"', '.lib "gone.lib" tt', '.lib "corners.lib" ss', "[!gone.sp]", "[?gone.sp]"],
    )
    def test_skipped_includes_warn_like_the_python_reader(self, directive, write_netlist, caplog):
        write_netlist("* corners\n.lib tt\n.endl\n", "corners.lib")
        path = write_netlist(f"* t\n{directive}\nR1 a b 1k\n")
        messages = []
        for reader in (SpiceReader(), NativeSpiceReader()):
            caplog.clear()
            with caplog.at_level(logging.WARNING, logger="netlistio.ingestor"):
                reader.read(path, num_workers=1)
            messages.append(caplog.messages[:])
        assert messages[0] == messages[1]
        assert bool(messages[0]) is (directive != "[?gone.sp]")

    def test_missing_extension_has_build_hint(self, monkeypatch):
        monkeypatch.setitem(sys.modules, "netlistio_core", None)
        with pytest.raises(ImportError, match="maturin develop"):
            load_core()
