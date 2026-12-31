// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native SPICE ingestion engine for NetlistIO.
//!
//! Parsing and linking produce a columnar [`Store`]; Python sees it through
//! lightweight views (`Netlist`, `Macro`, `Instance`) that hold a shared
//! reference to the store and an index, so no per-object state is built.

mod columns;
mod compile;
mod error;
mod interner;
mod link;
mod parse;
mod scan;

use columns::{Kind, Params};
use compile::Store;
use interner::NONE;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

const DEFAULT_REGION_LIMIT: u64 = 8 << 20;

type ModelInfo<'a, 'py> = (&'a str, &'a str, Bound<'py, PyDict>);

fn check_signals() -> error::Result<()> {
    Python::attach(|py| py.check_signals()).map_err(error::ReadError::Interrupted)
}

fn build_store(path: PathBuf, threads: Option<usize>, region_limit: u64) -> error::Result<Store> {
    let mut builder = rayon::ThreadPoolBuilder::new();
    if let Some(n) = threads {
        builder = builder.num_threads(n);
    }
    let pool = builder.build()?;
    let mut store = compile::compile(&path, &pool, region_limit, &check_signals)?;
    link::link(&mut store);
    store.names.release_table();
    Ok(store)
}

fn opt_name(store: &Store, id: u32) -> Option<&str> {
    (id != NONE).then(|| store.names.resolve(id))
}

/// Parameters of one row, in the order they were written.
fn params_dict<'py>(py: Python<'py>, store: &Store, params: &Params, row: u32) -> PyResult<Bound<'py, PyDict>> {
    let out = PyDict::new(py);
    for i in params.row(row).iter() {
        let (key, value) = (params.key[i as usize], params.val[i as usize]);
        out.set_item(store.names.resolve(key), store.names.resolve(value))?;
    }
    Ok(out)
}

fn model_info<'a, 'py>(py: Python<'py>, store: &'a Store, idx: u32) -> PyResult<ModelInfo<'a, 'py>> {
    let models = &store.models;
    Ok((
        store.names.resolve(models.name[idx as usize]),
        store.names.resolve(models.base_type[idx as usize]),
        params_dict(py, store, &models.params, idx)?,
    ))
}

fn view_hash(store: &Arc<Store>, id: u32) -> u64 {
    let mut hasher = DefaultHasher::new();
    (Arc::as_ptr(store) as usize, id).hash(&mut hasher);
    hasher.finish()
}

/// A linked netlist backed by the native store.
///
/// Views returned from it share the store; compare them with ``==``, not ``is``.
#[pyclass(frozen, weakref, module = "netlistio_core")]
struct Netlist {
    store: Arc<Store>,
}

/// A subcircuit definition.
#[pyclass(frozen, weakref, module = "netlistio_core")]
struct Macro {
    store: Arc<Store>,
    id: u32,
}

/// A device or subcircuit instance.
#[pyclass(frozen, weakref, module = "netlistio_core")]
struct Instance {
    store: Arc<Store>,
    id: u32,
}

impl Macro {
    fn def(&self) -> &compile::MacroDef {
        &self.store.macros[self.id as usize]
    }
}

impl Instance {
    fn element(&self) -> Kind {
        Kind::from_u8(self.store.insts.kind[self.id as usize])
    }
}

#[pymethods]
impl Netlist {
    /// File name of the root netlist.
    #[getter]
    fn name(&self) -> &str {
        &self.store.name
    }

    /// Linked subcircuits keyed by name, dependencies before dependents.
    #[getter]
    fn macros<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for &m in &self.store.used_macros {
            let name = self.store.names.resolve(self.store.macros[m as usize].name);
            out.set_item(
                name,
                Macro {
                    store: self.store.clone(),
                    id: m,
                },
            )?;
        }
        Ok(out)
    }

    /// Instances outside any subcircuit, in source order.
    #[getter]
    fn top_instances(&self) -> Vec<Instance> {
        self.store
            .top_insts
            .iter()
            .map(|&i| Instance {
                store: self.store.clone(),
                id: i,
            })
            .collect()
    }

    /// Names of the primitive device types referenced by linked instances.
    #[getter]
    fn primitives(&self) -> Vec<&'static str> {
        self.store.used_prims.iter().map(|k| k.primitive_name()).collect()
    }

    /// Link problem counts: ``undefined``, ``duplicate``, ``port_mismatch`` and ``cycle``.
    #[getter]
    fn link_errors(&self) -> HashMap<&'static str, usize> {
        let by_kind = self.store.errors.by_kind();
        by_kind.map(|(kind, problems)| (kind, problems.count)).into()
    }

    /// Messages for every skipped include and the first few link problems of each kind.
    #[getter]
    fn warnings(&self) -> Vec<String> {
        let by_kind = self.store.errors.by_kind();
        let examples = by_kind.iter().flat_map(|(_, problems)| &problems.examples);
        self.store.warnings.iter().chain(examples).cloned().collect()
    }

    /// Bytes allocated by the store's columns and name table.
    fn heap_bytes(&self) -> usize {
        self.store.heap_bytes()
    }

    /// Row counts of the main store tables.
    fn stats(&self) -> HashMap<&'static str, usize> {
        let s = &self.store;
        HashMap::from([
            ("names", s.names.len()),
            ("instances", s.insts.len() as usize),
            ("connections", s.insts.net.len()),
            ("params", s.insts.params.key.len()),
            ("models", s.models.len() as usize),
            ("macros_parsed", s.macros.len()),
            ("macros_used", s.used_macros.len()),
        ])
    }

    fn __repr__(&self) -> String {
        let s = &self.store;
        format!(
            "Netlist({:?}, macros={}, top_instances={})",
            s.name,
            s.used_macros.len(),
            s.top_insts.len()
        )
    }
}

#[pymethods]
impl Macro {
    /// Subcircuit name.
    #[getter]
    fn name(&self) -> &str {
        self.store.names.resolve(self.def().name)
    }

    /// Formal port names in declaration order.
    #[getter]
    fn ports(&self) -> Vec<&str> {
        self.def()
            .ports
            .iter()
            .map(|p| self.store.names.resolve(self.store.macro_ports[p as usize]))
            .collect()
    }

    /// Instances defined in the subcircuit body, in source order.
    #[getter]
    fn instances(&self) -> Vec<Instance> {
        self.def()
            .insts
            .iter()
            .map(|i| Instance {
                store: self.store.clone(),
                id: i,
            })
            .collect()
    }

    /// Local ``.model`` cards as ``(name, base_type, params)`` tuples.
    #[getter]
    fn models<'py>(&self, py: Python<'py>) -> PyResult<Vec<ModelInfo<'_, 'py>>> {
        let rows = self.def().models.iter();
        rows.map(|i| model_info(py, &self.store, i)).collect()
    }

    /// Plain-data snapshot for printing and debugging.
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("name", self.name())?;
        out.set_item("ports", self.ports())?;
        out.set_item("instances", self.def().insts.len())?;
        out.set_item("models", self.def().models.len())?;
        Ok(out)
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .is_ok_and(|o| Arc::ptr_eq(&self.store, &o.get().store) && self.id == o.get().id)
    }

    fn __hash__(&self) -> u64 {
        view_hash(&self.store, self.id)
    }

    fn __repr__(&self) -> String {
        format!(
            "Macro({:?}, ports={}, instances={})",
            self.name(),
            self.def().ports.len(),
            self.def().insts.len()
        )
    }
}

#[pymethods]
impl Instance {
    /// Instance name as written, including its prefix letter.
    #[getter]
    fn name(&self) -> &str {
        self.store.names.resolve(self.store.insts.name[self.id as usize])
    }

    /// Element kind from the prefix: ``subckt``, ``nmos``, ``resistor``, ...
    #[getter]
    fn kind(&self) -> &'static str {
        self.element().primitive_name()
    }

    /// Model or subcircuit name as written on the line, if any.
    #[getter]
    fn definition_name(&self) -> Option<&str> {
        opt_name(&self.store, self.store.insts.def_name[self.id as usize])
    }

    /// Name of the resolved definition, or ``None`` when unresolved.
    #[getter]
    fn definition(&self) -> Option<&str> {
        let s = &self.store;
        let idx = s.def_idx[self.id as usize];
        match s.def_tag[self.id as usize] {
            link::TAG_MACRO => Some(s.names.resolve(s.macros[idx as usize].name)),
            link::TAG_MODEL => Some(s.names.resolve(s.models.name[idx as usize])),
            link::TAG_BUILTIN => Some(Kind::from_u8(idx as u8).primitive_name()),
            _ => None,
        }
    }

    /// What the definition resolved to: ``macro``, ``model``, ``primitive`` or ``None``.
    #[getter]
    fn definition_kind(&self) -> Option<&'static str> {
        match self.store.def_tag[self.id as usize] {
            link::TAG_MACRO => Some("macro"),
            link::TAG_MODEL => Some("model"),
            link::TAG_BUILTIN => Some("primitive"),
            _ => None,
        }
    }

    /// The resolved ``.model`` card as ``(name, base_type, params)``, if any.
    #[getter]
    fn model<'py>(&self, py: Python<'py>) -> PyResult<Option<ModelInfo<'_, 'py>>> {
        let s = &self.store;
        let is_model = s.def_tag[self.id as usize] == link::TAG_MODEL;
        is_model
            .then(|| model_info(py, s, s.def_idx[self.id as usize]))
            .transpose()
    }

    /// ``(net, port)`` pairs; ``port`` is ``None`` when the port count did not match.
    #[getter]
    fn nets(&self) -> Vec<(&str, Option<&str>)> {
        let s = &self.store;
        s.insts
            .conns(self.id)
            .iter()
            .map(|c| {
                (
                    s.names.resolve(s.insts.net[c as usize]),
                    opt_name(s, s.conn_port[c as usize]),
                )
            })
            .collect()
    }

    /// Instance parameters as written (``key=value``).
    #[getter]
    fn params<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        params_dict(py, &self.store, &self.store.insts.params, self.id)
    }

    /// Plain-data snapshot for printing and debugging.
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("name", self.name())?;
        out.set_item("kind", self.element().primitive_name())?;
        out.set_item("definition", self.definition())?;
        out.set_item("nets", self.nets())?;
        out.set_item("params", self.params(py)?)?;
        Ok(out)
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .is_ok_and(|o| Arc::ptr_eq(&self.store, &o.get().store) && self.id == o.get().id)
    }

    fn __hash__(&self) -> u64 {
        view_hash(&self.store, self.id)
    }

    fn __repr__(&self) -> String {
        let definition = self.definition().map_or("None".to_string(), |d| format!("{d:?}"));
        format!("Instance({:?}, definition={definition})", self.name())
    }
}

/// Parses and links a SPICE netlist and every file it includes.
///
/// :param path: Root netlist file.
/// :param num_threads: Worker threads for region parsing (default: all cores).
/// :param max_region_bytes: Regions larger than this are parsed as several pieces.
/// :return: The linked netlist.
/// :raises OSError: If a file cannot be read; ``filename`` names it.
/// :raises OverflowError: If the netlist exceeds the store's id space.
#[pyfunction]
#[pyo3(signature = (path, num_threads=None, max_region_bytes=None))]
fn read(py: Python<'_>, path: PathBuf, num_threads: Option<usize>, max_region_bytes: Option<u64>) -> PyResult<Netlist> {
    let limit = max_region_bytes.unwrap_or(DEFAULT_REGION_LIMIT);
    let store = py.detach(|| build_store(path, num_threads, limit))?;
    Ok(Netlist { store: Arc::new(store) })
}

#[pymodule]
fn netlistio_core(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(read, m)?)?;
    m.add_class::<Netlist>()?;
    m.add_class::<Macro>()?;
    m.add_class::<Instance>()?;
    Ok(())
}
