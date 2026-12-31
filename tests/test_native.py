# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Tests for the native engine: parity with SpiceReader, views and materialization."""

# pylint: disable=missing-class-docstring,missing-function-docstring,redefined-outer-name

import errno
import gc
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

    def test_file_included_under_several_spellings_loads_once(self, write_netlist, tmp_path, canonical):
        write_netlist("* i\nR9 a b 1\n", "i.sp")
        (tmp_path / "sub").mkdir()
        (tmp_path / "link.sp").symlink_to(tmp_path / "i.sp")
        spellings = ["i.sp", "./i.sp", "sub/../i.sp", "link.sp"]
        absolute = [f"{tmp_path}/{s}" for s in [*spellings, "/i.sp"]]
        path = write_netlist("* t\n" + "".join(f'.include "{s}"\n' for s in spellings + absolute))
        netlist = NativeSpiceReader().read(path)
        assert [i.name for i in netlist.top_instances] == ["R9"]
        assert canonical(SpiceReader().read(path, num_workers=1)) == canonical(netlist)

    def test_continuation_hidden_by_stripped_bytes_survives_splitting(self, write_netlist, canonical):
        path = write_netlist(".subckt s a b\nX1 a b\n\u00a0+ c inv\n.ends\n")
        expected = canonical(SpiceReader().read(path, num_workers=1))
        assert canonical(materialize(core.read(str(path), max_region_bytes=1))) == expected

    def test_first_duplicate_wins_in_library_files(self, write_netlist, canonical):
        path = write_netlist(
            "* t\n.subckt top p\nXb p b\n.ends\n.subckt b p\nR1 p q 1\n.ends\n.subckt b x y\nR2 x y 1\n.ends\n"
        )
        netlist = NativeSpiceReader().read(path)
        assert list(netlist.macros) == ["b", "top"]
        assert next(iter(netlist.macros["top"].instances)).definition is netlist.macros["b"]
        assert [i.name for i in netlist.macros["b"].instances] == ["R1"]
        assert canonical(SpiceReader().read(path, num_workers=1)) == canonical(netlist)


class TestMaterialize:
    @pytest.mark.parametrize("enabled", [True, False])
    def test_garbage_collector_setting_is_restored(self, enabled, fixture_path):
        was_enabled = gc.isenabled()
        try:
            (gc.enable if enabled else gc.disable)()
            NativeSpiceReader().read(fixture_path("hierarchy.sp"))
            assert gc.isenabled() is enabled
        finally:
            (gc.enable if was_enabled else gc.disable)()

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
        assert netlist.link_errors == {"undefined": 0, "duplicate": 0, "port_mismatch": 0, "cycle": 0}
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

    def test_params_keep_source_order(self, write_netlist):
        netlist = core.read(str(write_netlist("* t\nX1 a b inv w=1 l=2 m=3 nf=4 as=5 ad=6\n")))
        assert list(netlist.top_instances[0].params) == ["w", "l", "m", "nf", "as", "ad"]

    def test_model_view(self, write_netlist):
        netlist = core.read(str(write_netlist("* t\n.model nch nmos level=1\nX1 a b nch\n")))
        assert netlist.top_instances[0].model == ("nch", "nmos", {"level": "1"})


class TestReaderErrors:
    def test_link_errors_are_logged(self, write_netlist, caplog):
        with caplog.at_level(logging.WARNING, logger="netlistio.ingestor.native"):
            NativeSpiceReader().read(write_netlist("* t\nX1 a b missing\n"))
        assert "undefined=1" in caplog.text

    @pytest.mark.parametrize(
        "body",
        [
            ".subckt inv a b\nR1 a b 1\n.ends\nX1 a b c inv\n",
            "R1 a b 1k tc1=0.1\nX2 a b nmos\n",
            "X1 a b missing\nX2 a b gone\n",
            ".subckt s a\n.ends\n.subckt s a\n.ends\nX1 a s\n",
        ],
    )
    def test_link_problems_are_described_like_the_python_reader(self, body, write_netlist, caplog):
        path = write_netlist(f"* t\n{body}")
        with caplog.at_level(logging.WARNING, logger="netlistio.ingestor"):
            SpiceReader().read(path, num_workers=1)
        described = ("Port count mismatch", "[UNDEFINED_MODEL] ", "[DUPLICATE_DEFINITION] ")
        expected = [m.split("] ", 1)[-1] for m in caplog.messages if m.startswith(described)]
        assert expected
        assert sorted(core.read(str(path)).warnings) == sorted(expected)

    def test_repeated_problems_are_counted_but_not_all_described(self, write_netlist):
        netlist = core.read(str(write_netlist("* t\n" + "".join(f"X{i} a gone\n" for i in range(50)))))
        assert netlist.link_errors["undefined"] == 50
        assert len(netlist.warnings) == 10

    def test_cycle_is_named(self, write_netlist):
        cell = ".subckt {0} p\nX1 p {1}\n.ends\n"
        path = write_netlist("* t\n" + cell.format("a", "b") + cell.format("b", "c") + cell.format("c", "b"))
        netlist = core.read(str(path))
        assert netlist.link_errors["cycle"] == 1
        assert netlist.warnings == ["Circular dependency detected: b -> c -> b"]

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
