// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tree-shaking linker: resolves definitions, assigns formal ports, orders macros.

use crate::columns::Kind;
use crate::compile::{CellRef, Problems, Store};
use crate::interner::NONE;
use std::collections::{HashMap, HashSet, VecDeque};

pub const TAG_NONE: u8 = 0;
pub const TAG_MACRO: u8 = 1;
pub const TAG_MODEL: u8 = 2;
pub const TAG_BUILTIN: u8 = 3;

/// Port names of the builtin primitives; the store interns them up front so
/// linking never adds names.
pub const FORMAL_PORTS: [&str; 6] = ["a", "b", "d", "g", "s", "k"];

#[derive(Clone, Copy)]
enum Def {
    Builtin(Kind),
    Model(u32),
    Macro(u32),
}

const BUILTINS: [Kind; 5] = [
    Kind::Resistor,
    Kind::Capacitor,
    Kind::Inductor,
    Kind::Mosfet,
    Kind::Diode,
];

struct Registry {
    prims: HashMap<String, Def>,
    macros: HashMap<String, Def>,
    cache: HashMap<u32, Option<Def>>,
}

impl Registry {
    fn new() -> Self {
        let prims = BUILTINS
            .iter()
            .map(|k| (k.primitive_name().to_string(), Def::Builtin(*k)))
            .collect();
        Registry {
            prims,
            macros: HashMap::new(),
            cache: HashMap::new(),
        }
    }

    fn register(&mut self, name: &str, def: Def) {
        let table = if matches!(def, Def::Macro(_)) {
            &mut self.macros
        } else {
            &mut self.prims
        };
        table.insert(name.to_lowercase(), def);
    }

    fn resolve(&mut self, store: &Store, name: u32) -> Option<Def> {
        if let Some(hit) = self.cache.get(&name) {
            return *hit;
        }
        let key = store.names.resolve(name).to_lowercase();
        let found = self.prims.get(&key).or_else(|| self.macros.get(&key)).copied();
        self.cache.insert(name, found);
        found
    }
}

/// Lists definitions in source order; the first one of a name wins.
fn definitions(store: &Store) -> (Vec<(u32, Def)>, Problems) {
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    let mut duplicates = Problems::default();
    let mut add = |name: u32, def: Def| {
        if seen.insert(name) {
            ordered.push((name, def));
        } else {
            duplicates.add(|| format!("Duplicate definition: {}", store.names.resolve(name)));
        }
    };
    for cell in &store.cells {
        match cell {
            CellRef::Macro(m) => add(store.macros[*m as usize].name, Def::Macro(*m)),
            CellRef::Globals { models, .. } => models
                .iter()
                .for_each(|i| add(store.models.name[i as usize], Def::Model(i))),
        }
    }
    (ordered, duplicates)
}

fn top_instances(store: &Store) -> Vec<u32> {
    store
        .cells
        .iter()
        .filter_map(|c| match c {
            CellRef::Globals { insts, .. } => Some(insts.iter()),
            CellRef::Macro(_) => None,
        })
        .flatten()
        .collect()
}

struct Linker<'a> {
    store: &'a mut Store,
    registry: Registry,
    queue: VecDeque<u32>,
    visited: HashSet<u32>,
    used_macros: Vec<u32>,
    used_prims: Vec<Kind>,
    port_ids: HashMap<&'static str, u32>,
}

impl Linker<'_> {
    fn mark_macro(&mut self, m: u32) {
        let def = &self.store.macros[m as usize];
        if self.visited.insert(def.name) {
            self.used_macros.push(m);
            self.queue.extend(def.insts.iter());
        }
    }

    fn report_port_mismatch(&mut self, inst: u32, conns: usize, ports: usize, def: Def) {
        let Store {
            names,
            insts,
            errors,
            macros,
            ..
        } = &mut *self.store;
        let name = names.resolve(insts.name[inst as usize]);
        errors.port_mismatch.add(|| match def {
            Def::Macro(m) => format!(
                "Port count mismatch on instance '{name}' of '{}': {conns} connection(s) provided, \
                 {ports} port(s) defined. Formal port mapping skipped.",
                names.resolve(macros[m as usize].name)
            ),
            Def::Builtin(kind) => format!(
                "Port count mismatch on primitive instance '{name}' ({}): {conns} connection(s), \
                 {ports} port(s). Formal port mapping skipped.",
                kind.primitive_name()
            ),
            Def::Model(_) => unreachable!("models have no formal ports"),
        });
    }

    fn assign_ports(&mut self, inst: u32, ports: &[u32], def: Def) {
        let conns = self.store.insts.conns(inst);
        if conns.len() != ports.len() {
            self.report_port_mismatch(inst, conns.len(), ports.len(), def);
            return;
        }
        for (c, p) in conns.iter().zip(ports) {
            self.store.conn_port[c as usize] = *p;
        }
    }

    fn resolve(&mut self, inst: u32, kind: Kind) -> Option<Def> {
        if kind != Kind::Subckt {
            return Some(Def::Builtin(kind));
        }
        let name = self.store.insts.def_name[inst as usize];
        if name == NONE {
            return None;
        }
        let found = self.registry.resolve(self.store, name);
        if found.is_none() {
            let Store {
                names, insts, errors, ..
            } = &mut *self.store;
            let (instance, name) = (names.resolve(insts.name[inst as usize]), names.resolve(name));
            errors
                .undefined
                .add(|| format!("Undefined model: {name} (referenced by instance {instance})"));
        }
        found
    }

    fn record(&mut self, inst: u32, def: Option<Def>) {
        let (tag, idx) = match def {
            None => (TAG_NONE, NONE),
            Some(Def::Macro(m)) => (TAG_MACRO, m),
            Some(Def::Model(m)) => (TAG_MODEL, m),
            Some(Def::Builtin(k)) => (TAG_BUILTIN, k as u32),
        };
        self.store.def_tag[inst as usize] = tag;
        self.store.def_idx[inst as usize] = idx;
    }

    fn visit(&mut self, inst: u32) {
        let kind = Kind::from_u8(self.store.insts.kind[inst as usize]);
        let def = self.resolve(inst, kind);
        self.record(inst, def);
        match def {
            Some(Def::Macro(m)) => {
                let ports: Vec<u32> = self.store.macros[m as usize]
                    .ports
                    .iter()
                    .map(|p| self.store.macro_ports[p as usize])
                    .collect();
                self.assign_ports(inst, &ports, Def::Macro(m));
                self.mark_macro(m);
            }
            Some(Def::Builtin(k)) => {
                if !self.used_prims.contains(&k) {
                    self.used_prims.push(k);
                }
                let ports: Vec<u32> = k.ports().iter().map(|p| self.port_ids[p]).collect();
                self.assign_ports(inst, &ports, Def::Builtin(k));
            }
            Some(Def::Model(_)) | None => {}
        }
    }
}

/// Orders macros so dependencies come first, or returns the names along a cycle.
fn topo_order(store: &Store, used: &[u32]) -> Result<Vec<u32>, Vec<u32>> {
    let pos: HashMap<u32, usize> = used.iter().enumerate().map(|(i, &m)| (m, i)).collect();
    let deps: Vec<HashSet<usize>> = used
        .iter()
        .map(|&m| {
            store.macros[m as usize]
                .insts
                .iter()
                .filter(|&i| store.def_tag[i as usize] == TAG_MACRO)
                .filter_map(|i| pos.get(&store.def_idx[i as usize]).copied())
                .collect()
        })
        .collect();
    let mut parents: Vec<Vec<usize>> = vec![Vec::new(); used.len()];
    for (parent, deps) in deps.iter().enumerate() {
        deps.iter().for_each(|&dep| parents[dep].push(parent));
    }
    let mut waiting: Vec<usize> = deps.iter().map(HashSet::len).collect();
    let mut ready: VecDeque<usize> = (0..used.len()).filter(|&i| waiting[i] == 0).collect();
    let mut order = Vec::with_capacity(used.len());
    while let Some(i) = ready.pop_front() {
        order.push(used[i]);
        for &parent in &parents[i] {
            waiting[parent] -= 1;
            if waiting[parent] == 0 {
                ready.push_back(parent);
            }
        }
    }
    if order.len() == used.len() {
        return Ok(order);
    }
    let cycle = find_cycle(&deps, &waiting);
    Err(cycle.iter().map(|&i| store.macros[used[i] as usize].name).collect())
}

/// Every macro still waiting depends on another one that is, so following those
/// dependencies must revisit a macro.
fn find_cycle(deps: &[HashSet<usize>], waiting: &[usize]) -> Vec<usize> {
    let mut path: Vec<usize> = Vec::new();
    let mut next = waiting.iter().position(|&w| w > 0);
    while let Some(i) = next {
        if let Some(start) = path.iter().position(|&seen| seen == i) {
            path.drain(..start);
            path.push(i);
            break;
        }
        path.push(i);
        next = deps[i].iter().copied().filter(|&d| waiting[d] > 0).min();
    }
    path
}

/// Links the store in place, mirroring ``netlistio.ingestor.linker.link``.
pub fn link(store: &mut Store) {
    let (defs, duplicates) = definitions(store);
    store.errors.duplicate = duplicates;
    let mut registry = Registry::new();
    for (name, def) in &defs {
        registry.register(store.names.resolve(*name), *def);
    }
    let n_conn = store.insts.net.len();
    store.conn_port = vec![NONE; n_conn];
    store.def_tag = vec![TAG_NONE; store.insts.len() as usize];
    store.def_idx = vec![NONE; store.insts.len() as usize];
    store.top_insts = top_instances(store);
    let port_ids = FORMAL_PORTS.into_iter().map(|p| (p, store.names.intern(p))).collect();
    let is_library = store.top_insts.is_empty();
    let seeds = defs.iter().filter_map(|(_, def)| match def {
        Def::Macro(m) if is_library => Some(*m),
        _ => None,
    });
    let roots = store.top_insts.clone();
    let mut linker = Linker {
        store,
        registry,
        queue: roots.into(),
        visited: HashSet::new(),
        used_macros: Vec::new(),
        used_prims: Vec::new(),
        port_ids,
    };
    for m in seeds {
        linker.mark_macro(m);
    }
    while let Some(inst) = linker.queue.pop_front() {
        linker.visit(inst);
    }
    let (used, prims) = (linker.used_macros, linker.used_prims);
    match topo_order(store, &used) {
        Ok(order) => store.used_macros = order,
        Err(cycle) => {
            let path: Vec<&str> = cycle.iter().map(|&n| store.names.resolve(n)).collect();
            let message = format!("Circular dependency detected: {}", path.join(" -> "));
            store.errors.cycle.add(|| message);
            store.used_macros = used;
        }
    }
    store.used_prims = prims;
}
