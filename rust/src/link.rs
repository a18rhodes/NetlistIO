//! Tree-shaking linker: resolves definitions, assigns formal ports, orders macros.

use crate::columns::Kind;
use crate::compile::{CellRef, Store};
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

fn definitions(store: &Store) -> (Vec<(u32, Def)>, usize) {
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    let mut duplicates = 0;
    let mut add = |name: u32, def: Def| {
        if seen.insert(name) {
            ordered.push((name, def));
        } else {
            duplicates += 1;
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

fn seed_macros(store: &Store) -> Vec<u32> {
    let mut order: Vec<u32> = Vec::new();
    let mut slot: HashMap<u32, usize> = HashMap::new();
    for cell in &store.cells {
        let CellRef::Macro(m) = cell else { continue };
        let name = store.macros[*m as usize].name;
        match slot.get(&name) {
            Some(&i) => order[i] = *m,
            None => {
                slot.insert(name, order.len());
                order.push(*m);
            }
        }
    }
    order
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

    fn assign_ports(&mut self, inst: u32, ports: &[u32]) {
        let conns = self.store.insts.conns(inst);
        if conns.len() != ports.len() {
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
            self.store.errors.undefined += 1;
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
                self.assign_ports(inst, &ports);
                self.mark_macro(m);
            }
            Some(Def::Builtin(k)) => {
                if !self.used_prims.contains(&k) {
                    self.used_prims.push(k);
                }
                let ports: Vec<u32> = k.ports().iter().map(|p| self.port_ids[p]).collect();
                self.assign_ports(inst, &ports);
            }
            Some(Def::Model(_)) | None => {}
        }
    }
}

fn topo_order(store: &Store, used: &[u32]) -> Option<Vec<u32>> {
    let pos: HashMap<u32, usize> = used.iter().enumerate().map(|(i, &m)| (m, i)).collect();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); used.len()];
    let mut indegree = vec![0usize; used.len()];
    for (parent, &m) in used.iter().enumerate() {
        let deps: HashSet<usize> = store.macros[m as usize]
            .insts
            .iter()
            .filter(|&i| store.def_tag[i as usize] == TAG_MACRO)
            .filter_map(|i| pos.get(&store.def_idx[i as usize]).copied())
            .collect();
        for dep in deps {
            children[dep].push(parent);
            indegree[parent] += 1;
        }
    }
    let mut ready: VecDeque<usize> = (0..used.len()).filter(|&i| indegree[i] == 0).collect();
    let mut order = Vec::with_capacity(used.len());
    while let Some(i) = ready.pop_front() {
        order.push(used[i]);
        for &c in &children[i] {
            indegree[c] -= 1;
            if indegree[c] == 0 {
                ready.push_back(c);
            }
        }
    }
    (order.len() == used.len()).then_some(order)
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
    let seeds = if store.top_insts.is_empty() {
        seed_macros(store)
    } else {
        Vec::new()
    };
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
        Some(order) => store.used_macros = order,
        None => {
            store.errors.cycle = true;
            store.used_macros = used;
        }
    }
    store.used_prims = prims;
}
