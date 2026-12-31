// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Include-graph traversal and chunk merging into the global store.

use crate::columns::{check_ids, InstCols, Kind, ModelCols, Rows, Slots};
use crate::error::{AtPath, ReadError, Result};
use crate::interner::Interner;
use crate::link::FORMAL_PORTS;
use crate::parse::{parse_region, Chunk, Directive};
use crate::scan::{find_section, scan, Region};
use rayon::prelude::*;
use rayon::ThreadPool;
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// Parsed regions wait in memory until their batch is merged, so batches are
/// capped by count, for files of many small cells, and by size, for flat files.
const BATCH_REGIONS: usize = 256;
const MIN_BATCH_BYTES: u64 = 64 << 20;
const BATCH_BYTES_PER_THREAD: u64 = 16 << 20;

/// Ids inside a chunk are ``u32`` and every id consumes at least one input byte,
/// so a region of this size cannot exhaust them.
const MAX_REGION_BYTES: u64 = u32::MAX as u64;

pub struct MacroDef {
    pub name: u32,
    pub ports: Slots,
    pub insts: Rows,
    pub models: Rows,
}

pub enum CellRef {
    Macro(u32),
    Globals { insts: Rows, models: Rows },
}

/// Occurrences of one kind of link problem, with messages for the first few.
#[derive(Default, Debug)]
pub struct Problems {
    pub count: usize,
    pub examples: Vec<String>,
}

impl Problems {
    const MAX_EXAMPLES: usize = 10;

    pub fn add(&mut self, message: impl FnOnce() -> String) {
        self.count += 1;
        if self.examples.len() < Self::MAX_EXAMPLES {
            self.examples.push(message());
        }
    }
}

#[derive(Default, Debug)]
pub struct LinkErrors {
    pub undefined: Problems,
    pub duplicate: Problems,
    pub port_mismatch: Problems,
    pub cycle: Problems,
}

impl LinkErrors {
    pub fn by_kind(&self) -> [(&'static str, &Problems); 4] {
        [
            ("undefined", &self.undefined),
            ("duplicate", &self.duplicate),
            ("port_mismatch", &self.port_mismatch),
            ("cycle", &self.cycle),
        ]
    }
}

pub struct Store {
    pub name: String,
    pub names: Interner,
    pub insts: InstCols,
    pub models: ModelCols,
    pub macros: Vec<MacroDef>,
    pub macro_ports: Vec<u32>,
    pub cells: Vec<CellRef>,
    pub conn_port: Vec<u32>,
    pub def_tag: Vec<u8>,
    pub def_idx: Vec<u32>,
    pub used_macros: Vec<u32>,
    pub used_prims: Vec<Kind>,
    pub top_insts: Vec<u32>,
    pub errors: LinkErrors,
    /// Includes and library sections that were skipped because they do not exist.
    pub warnings: Vec<String>,
}

impl Store {
    fn new(name: String) -> Self {
        let mut names = Interner::default();
        for port in FORMAL_PORTS {
            names.intern(port);
        }
        Store {
            name,
            names,
            insts: InstCols::new(),
            models: ModelCols::default(),
            macros: Vec::new(),
            macro_ports: Vec::new(),
            cells: Vec::new(),
            conn_port: Vec::new(),
            def_tag: Vec::new(),
            def_idx: Vec::new(),
            used_macros: Vec::new(),
            used_prims: Vec::new(),
            top_insts: Vec::new(),
            errors: LinkErrors::default(),
            warnings: Vec::new(),
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.names.heap_bytes()
            + self.insts.heap_bytes()
            + self.models.heap_bytes()
            + self.macros.capacity() * std::mem::size_of::<MacroDef>()
            + self.macro_ports.capacity() * 4
            + self.cells.capacity() * std::mem::size_of::<CellRef>()
            + (self.conn_port.capacity() + self.def_idx.capacity() + self.used_macros.capacity()) * 4
            + self.def_tag.capacity()
            + self.top_insts.capacity() * 4
    }

    fn check_capacity(&self, chunk: &Chunk) -> Result<()> {
        check_ids("names", self.names.len(), chunk.names.len())?;
        check_ids("instances", self.insts.name.len(), chunk.insts.name.len())?;
        check_ids("models", self.models.name.len(), chunk.models.name.len())?;
        check_ids("subcircuits", self.macros.len(), 1)
    }

    fn merge(&mut self, chunk: Chunk, continues: bool) -> Result<()> {
        self.check_capacity(&chunk)?;
        let table = self.names.absorb(&chunk.names);
        let insts = self.insts.extend_remapped(&chunk.insts, &table);
        let models = self.models.extend_remapped(&chunk.models, &table);
        match chunk.macro_def {
            None if continues => self.extend_last(insts, models),
            None => self.cells.push(CellRef::Globals { insts, models }),
            Some((name, ports)) => {
                let def = self.macro_def(table[name as usize], &ports, &table, insts, models);
                self.place_macro(def, continues);
            }
        }
        Ok(())
    }

    fn macro_def(&mut self, name: u32, ports: &[u32], table: &[u32], insts: Rows, models: Rows) -> MacroDef {
        let start = self.macro_ports.len() as u64;
        self.macro_ports.extend(ports.iter().map(|&p| table[p as usize]));
        MacroDef {
            name,
            ports: Slots {
                start,
                end: self.macro_ports.len() as u64,
            },
            insts,
            models,
        }
    }

    /// Appends a continuation piece's contents to the cell opened by the previous piece.
    fn extend_last(&mut self, insts: Rows, models: Rows) {
        match self.cells.last_mut() {
            Some(CellRef::Macro(m)) => {
                let def = &mut self.macros[*m as usize];
                def.insts.end = insts.end;
                def.models.end = models.end;
            }
            Some(CellRef::Globals { insts: i, models: md }) => {
                i.end = insts.end;
                md.end = models.end;
            }
            None => self.cells.push(CellRef::Globals { insts, models }),
        }
    }

    /// Registers a macro; a ``.SUBCKT`` inside a continuation piece replaces the
    /// region's earlier cell, matching the single-region semantics of the Python parser.
    fn place_macro(&mut self, def: MacroDef, continues: bool) {
        match self.cells.last() {
            Some(CellRef::Macro(m)) if continues => self.macros[*m as usize] = def,
            Some(CellRef::Globals { .. }) if continues => {
                self.cells.pop();
                self.push_macro(def);
            }
            _ => self.push_macro(def),
        }
    }

    fn push_macro(&mut self, def: MacroDef) {
        self.cells.push(CellRef::Macro(self.macros.len() as u32));
        self.macros.push(def);
    }
}

/// A file, or one byte range of it.
type RequestKey = (PathBuf, Option<(u64, u64)>);

struct Request {
    path: PathBuf,
    section: Option<Region>,
}

impl Request {
    fn key(&self) -> RequestKey {
        (self.path.clone(), self.section.map(|r| (r.start, r.end)))
    }
}

struct Compiler<'a> {
    root: PathBuf,
    pool: &'a ThreadPool,
    region_limit: u64,
    check_interrupt: &'a dyn Fn() -> Result<()>,
    queue: VecDeque<Request>,
    visited: HashSet<RequestKey>,
    store: Store,
}

fn read_region(path: &Path, region: Region) -> Result<Chunk> {
    let len = region.end - region.start;
    if len > MAX_REGION_BYTES {
        let message = format!("{}: region of {len} bytes exceeds {MAX_REGION_BYTES}", path.display());
        return Err(ReadError::TooLarge(message));
    }
    let mut buf = vec![0u8; len as usize];
    File::open(path)
        .and_then(|file| file.read_exact_at(&mut buf, region.start))
        .at(path)?;
    Ok(parse_region(&buf, region.start == 0))
}

/// Length of the next batch: as many regions as fit the caps, at least one.
fn batch_len(regions: &[Region], max_bytes: u64) -> usize {
    let mut bytes = 0;
    let fitting = regions.iter().take(BATCH_REGIONS).take_while(|r| {
        bytes += r.end - r.start;
        bytes <= max_bytes
    });
    fitting.count().max(1)
}

fn dedupe_into(seen: &mut Vec<Directive>, new: Vec<Directive>) {
    for d in new {
        if !seen.contains(&d) {
            seen.push(d);
        }
    }
}

impl Compiler<'_> {
    fn enqueue(&mut self, req: Request) {
        if self.visited.insert(req.key()) {
            self.queue.push_back(req);
        }
    }

    fn parse_regions(&mut self, path: &Path, mut regions: &[Region]) -> Result<Vec<Directive>> {
        let mut includes = Vec::new();
        let max_bytes = MIN_BATCH_BYTES.max(BATCH_BYTES_PER_THREAD * self.pool.current_num_threads() as u64);
        while !regions.is_empty() {
            (self.check_interrupt)()?;
            let (batch, rest) = regions.split_at(batch_len(regions, max_bytes));
            regions = rest;
            let chunks: Vec<Result<Chunk>> = self
                .pool
                .install(|| batch.par_iter().map(|&r| read_region(path, r)).collect());
            for (chunk, region) in chunks.into_iter().zip(batch) {
                let (mut chunk, continues) = (chunk?, region.continues);
                dedupe_into(&mut includes, std::mem::take(&mut chunk.includes));
                self.store.merge(chunk, continues)?;
            }
        }
        Ok(includes)
    }

    fn process(&mut self, req: &Request) -> Result<Vec<Directive>> {
        match req.section {
            Some(region) => self.parse_regions(&req.path, &[region]),
            None => {
                let regions = scan(&req.path, self.region_limit).at(&req.path)?;
                self.parse_regions(&req.path, &regions)
            }
        }
    }

    /// Finds an included file; canonical paths keep one file from loading twice
    /// when it is spelled in different ways.
    fn resolve_path(&self, filename: &str, base_dir: &Path) -> Option<PathBuf> {
        let root_dir = self.root.parent().unwrap_or(Path::new("/"));
        [base_dir, root_dir]
            .iter()
            .find_map(|dir| dir.join(filename).canonicalize().ok())
    }

    fn warn(&mut self, message: String) {
        self.store.warnings.push(message);
    }

    fn handle_directive(&mut self, directive: Directive, context: &Path) -> Result<()> {
        let (file, section, strict) = match &directive {
            Directive::Include { path, strict } => (path.as_str(), None, *strict),
            Directive::Lib { path, section } => (path.as_str(), section.as_deref(), true),
        };
        let base_dir = context.parent().unwrap_or(Path::new("/"));
        let Some(path) = self.resolve_path(file, base_dir) else {
            if strict {
                let context = context.display();
                self.warn(format!("Could not resolve include '{file}' in {context}"));
            }
            return Ok(());
        };
        let section = match section {
            Some(name) => match find_section(&path, name).at(&path)? {
                Some(region) => Some(region),
                None => {
                    self.warn(format!("Section '{name}' not found in {file}"));
                    return Ok(());
                }
            },
            None => None,
        };
        self.enqueue(Request { path, section });
        Ok(())
    }

    fn run(mut self) -> Result<Store> {
        self.enqueue(Request {
            path: self.root.clone(),
            section: None,
        });
        while let Some(req) = self.queue.pop_front() {
            let includes = self.process(&req)?;
            for directive in includes {
                self.handle_directive(directive, &req.path)?;
            }
        }
        Ok(self.store)
    }
}

/// Parses the root file and everything it includes into one store.
///
/// Regions larger than ``region_limit`` bytes are parsed as several pieces.
/// ``check_interrupt`` runs between batches and can abort the read.
pub fn compile(
    root: &Path,
    pool: &ThreadPool,
    region_limit: u64,
    check_interrupt: &dyn Fn() -> Result<()>,
) -> Result<Store> {
    let root = root.canonicalize().at(root)?;
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let store = Store::new(name);
    Compiler {
        root,
        pool,
        region_limit,
        check_interrupt,
        queue: VecDeque::new(),
        visited: HashSet::new(),
        store,
    }
    .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regions(count: usize, len: u64) -> Vec<Region> {
        let region = Region {
            start: 0,
            end: len,
            continues: false,
        };
        vec![region; count]
    }

    #[test]
    fn batches_are_capped_by_count_and_by_size() {
        assert_eq!(batch_len(&regions(1000, 10), 1 << 20), BATCH_REGIONS);
        assert_eq!(batch_len(&regions(1000, 1 << 18), 1 << 20), 4);
        assert_eq!(batch_len(&regions(3, 10), 1 << 20), 3);
    }

    #[test]
    fn an_oversized_region_still_makes_progress() {
        assert_eq!(batch_len(&regions(2, 1 << 30), 1 << 20), 1);
    }
}
