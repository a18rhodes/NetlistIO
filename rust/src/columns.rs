// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Columnar storage for instances and models, shared by chunks and the store.

use crate::error::{ReadError, Result};
use crate::interner::NONE;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Subckt,
    Resistor,
    Capacitor,
    Inductor,
    Mosfet,
    Nmos,
    Pmos,
    Diode,
}

impl Kind {
    pub fn from_prefix(c: char) -> Option<Kind> {
        Some(match c.to_ascii_uppercase() {
            'X' => Kind::Subckt,
            'R' => Kind::Resistor,
            'C' => Kind::Capacitor,
            'L' => Kind::Inductor,
            'M' => Kind::Mosfet,
            'D' => Kind::Diode,
            _ => return None,
        })
    }

    pub fn from_u8(v: u8) -> Kind {
        [
            Kind::Subckt,
            Kind::Resistor,
            Kind::Capacitor,
            Kind::Inductor,
            Kind::Mosfet,
            Kind::Nmos,
            Kind::Pmos,
            Kind::Diode,
        ][v as usize]
    }

    pub fn is_passive(self) -> bool {
        matches!(self, Kind::Resistor | Kind::Capacitor | Kind::Inductor)
    }

    pub fn primitive_name(self) -> &'static str {
        match self {
            Kind::Subckt => "subckt",
            Kind::Resistor => "resistor",
            Kind::Capacitor => "capacitor",
            Kind::Inductor => "inductor",
            Kind::Mosfet => "mosfet",
            Kind::Nmos => "nmos",
            Kind::Pmos => "pmos",
            Kind::Diode => "diode",
        }
    }

    pub fn ports(self) -> &'static [&'static str] {
        match self {
            Kind::Subckt => &[],
            Kind::Resistor | Kind::Capacitor | Kind::Inductor => &["a", "b"],
            Kind::Mosfet | Kind::Nmos | Kind::Pmos => &["d", "g", "s", "b"],
            Kind::Diode => &["a", "k"],
        }
    }
}

/// Half-open index range.
#[derive(Clone, Copy, Debug, Default)]
pub struct Span<T> {
    pub start: T,
    pub end: T,
}

/// Range of row ids (instances, models).
pub type Rows = Span<u32>;

/// Range of positions in a column with several entries per row (nets, params, ports).
pub type Slots = Span<u64>;

impl<T: Copy + Into<u64>> Span<T> {
    pub fn iter(self) -> std::ops::Range<T> {
        self.start..self.end
    }

    pub fn len(self) -> usize {
        (self.end.into() - self.start.into()) as usize
    }
}

/// Fails when adding ``added`` rows to ``used`` would exhaust the ``u32`` id space.
pub fn check_ids(what: &str, used: usize, added: usize) -> Result<()> {
    if used + added <= NONE as usize {
        return Ok(());
    }
    Err(ReadError::TooLarge(format!(
        "netlist too large: more than {NONE} {what} in one store"
    )))
}

fn remap(id: u32, table: &[u32]) -> u32 {
    if id == NONE {
        NONE
    } else {
        table[id as usize]
    }
}

fn extend_offsets(dst: &mut Vec<u64>, src: &[u64], base: u64) {
    dst.extend(src[1..].iter().map(|o| o + base));
}

/// Key/value pairs addressed by a per-row offset column.
pub struct Params {
    pub off: Vec<u64>,
    pub key: Vec<u32>,
    pub val: Vec<u32>,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            off: vec![0],
            key: Vec::new(),
            val: Vec::new(),
        }
    }
}

impl Params {
    pub fn close_row(&mut self) {
        self.off.push(self.key.len() as u64);
    }

    pub fn row(&self, i: u32) -> Slots {
        Slots {
            start: self.off[i as usize],
            end: self.off[i as usize + 1],
        }
    }

    fn extend_remapped(&mut self, other: &Params, table: &[u32]) {
        extend_offsets(&mut self.off, &other.off, self.key.len() as u64);
        self.key.extend(other.key.iter().map(|&k| remap(k, table)));
        self.val.extend(other.val.iter().map(|&v| remap(v, table)));
    }

    fn truncate_rows(&mut self) {
        self.off.truncate(1);
        self.key.clear();
        self.val.clear();
    }

    fn heap_bytes(&self) -> usize {
        self.off.capacity() * 8 + (self.key.capacity() + self.val.capacity()) * 4
    }
}

#[derive(Default)]
pub struct InstCols {
    pub name: Vec<u32>,
    pub kind: Vec<u8>,
    pub def_name: Vec<u32>,
    pub conn_off: Vec<u64>,
    pub net: Vec<u32>,
    pub params: Params,
}

impl InstCols {
    pub fn new() -> Self {
        InstCols {
            conn_off: vec![0],
            ..Default::default()
        }
    }

    pub fn len(&self) -> u32 {
        self.name.len() as u32
    }

    pub fn conns(&self, i: u32) -> Slots {
        Slots {
            start: self.conn_off[i as usize],
            end: self.conn_off[i as usize + 1],
        }
    }

    pub fn push(&mut self, name: u32, kind: Kind, def_name: u32) {
        self.name.push(name);
        self.kind.push(kind as u8);
        self.def_name.push(def_name);
        self.conn_off.push(self.net.len() as u64);
        self.params.close_row();
    }

    pub fn clear(&mut self) {
        self.name.clear();
        self.kind.clear();
        self.def_name.clear();
        self.conn_off.truncate(1);
        self.net.clear();
        self.params.truncate_rows();
    }

    pub fn extend_remapped(&mut self, other: &InstCols, table: &[u32]) -> Rows {
        let start = self.len();
        self.name.extend(other.name.iter().map(|&n| remap(n, table)));
        self.kind.extend_from_slice(&other.kind);
        self.def_name.extend(other.def_name.iter().map(|&n| remap(n, table)));
        extend_offsets(&mut self.conn_off, &other.conn_off, self.net.len() as u64);
        self.net.extend(other.net.iter().map(|&n| remap(n, table)));
        self.params.extend_remapped(&other.params, table);
        Rows { start, end: self.len() }
    }

    pub fn heap_bytes(&self) -> usize {
        (self.name.capacity() + self.def_name.capacity() + self.net.capacity()) * 4
            + self.conn_off.capacity() * 8
            + self.kind.capacity()
            + self.params.heap_bytes()
    }
}

#[derive(Default)]
pub struct ModelCols {
    pub name: Vec<u32>,
    pub base_type: Vec<u32>,
    pub params: Params,
}

impl ModelCols {
    pub fn len(&self) -> u32 {
        self.name.len() as u32
    }

    pub fn push(&mut self, name: u32, base_type: u32) {
        self.name.push(name);
        self.base_type.push(base_type);
        self.params.close_row();
    }

    pub fn clear(&mut self) {
        self.name.clear();
        self.base_type.clear();
        self.params.truncate_rows();
    }

    pub fn extend_remapped(&mut self, other: &ModelCols, table: &[u32]) -> Rows {
        let start = self.len();
        self.name.extend(other.name.iter().map(|&n| remap(n, table)));
        self.base_type.extend(other.base_type.iter().map(|&n| remap(n, table)));
        self.params.extend_remapped(&other.params, table);
        Rows { start, end: self.len() }
    }

    pub fn heap_bytes(&self) -> usize {
        (self.name.capacity() + self.base_type.capacity()) * 4 + self.params.heap_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_exhausted_only_past_the_sentinel() {
        assert!(check_ids("names", NONE as usize - 1, 1).is_ok());
        let err = check_ids("names", NONE as usize, 1).expect_err("must not wrap");
        assert!(matches!(err, ReadError::TooLarge(message) if message.contains("names")));
    }

    #[test]
    fn offsets_extend_past_u32() {
        let mut off = vec![0, u32::MAX as u64];
        extend_offsets(&mut off, &[0, 2, 5], u32::MAX as u64);
        assert_eq!(off[2..], [u32::MAX as u64 + 2, u32::MAX as u64 + 5]);
        assert_eq!(
            Slots {
                start: off[2],
                end: off[3]
            }
            .len(),
            3
        );
    }
}
