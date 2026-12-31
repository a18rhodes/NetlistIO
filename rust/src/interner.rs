// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Append-only string interner storing all names in one contiguous buffer.
//!
//! Ids are ``u32`` because every connection stores one; byte offsets are ``u64``
//! because the text of a large netlist outgrows 4 GiB long before its ids run out.

use hashbrown::{DefaultHashBuilder, HashTable};
use std::hash::BuildHasher;
use std::sync::LazyLock;

pub const NONE: u32 = u32::MAX;

/// Shared by all interners so a chunk's hashes stay valid when it is merged.
static HASHER: LazyLock<DefaultHashBuilder> = LazyLock::new(DefaultHashBuilder::default);

/// Keeping the hash next to the id lets the table grow, and reject most
/// mismatches, without touching the name bytes.
#[derive(Clone, Copy)]
struct Entry {
    id: u32,
    hash: u32,
}

#[derive(Default)]
pub struct Interner {
    bytes: String,
    ends: Vec<u64>,
    table: HashTable<Entry>,
}

fn slice<'a>(bytes: &'a str, ends: &[u64], id: u32) -> &'a str {
    let id = id as usize;
    let start = if id == 0 { 0 } else { ends[id - 1] as usize };
    &bytes[start..ends[id] as usize]
}

fn short_hash(s: &str) -> u32 {
    let hash = HASHER.hash_one(s);
    (hash ^ (hash >> 32)) as u32
}

/// The table takes its bucket from the low bits and its tag from the high bits.
fn table_hash(hash: u32) -> u64 {
    (hash as u64) << 32 | hash as u64
}

impl Interner {
    pub fn intern(&mut self, s: &str) -> u32 {
        self.intern_hashed(s, short_hash(s))
    }

    fn intern_hashed(&mut self, s: &str, hash: u32) -> u32 {
        let (bytes, ends) = (&self.bytes, &self.ends);
        let same = |e: &Entry| e.hash == hash && slice(bytes, ends, e.id) == s;
        if let Some(entry) = self.table.find(table_hash(hash), same) {
            return entry.id;
        }
        let id = self.ends.len() as u32;
        self.bytes.push_str(s);
        self.ends.push(self.bytes.len() as u64);
        self.table
            .insert_unique(table_hash(hash), Entry { id, hash }, |e| table_hash(e.hash));
        id
    }

    /// Interns every name of ``other`` in id order and returns their ids here.
    pub fn absorb(&mut self, other: &Interner) -> Vec<u32> {
        let mut hashes = vec![0; other.len()];
        for entry in other.table.iter() {
            hashes[entry.id as usize] = entry.hash;
        }
        (0u32..)
            .zip(hashes)
            .map(|(id, hash)| self.intern_hashed(other.resolve(id), hash))
            .collect()
    }

    /// Frees the lookup table once no more names will be interned.
    pub fn release_table(&mut self) {
        self.table = HashTable::new();
    }

    pub fn resolve(&self, id: u32) -> &str {
        slice(&self.bytes, &self.ends, id)
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn heap_bytes(&self) -> usize {
        self.bytes.capacity() + self.ends.capacity() * 8 + self.table.allocation_size()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_is_idempotent_and_round_trips() {
        let mut names = Interner::default();
        let a = names.intern("net_a");
        let b = names.intern("net_b");
        assert_eq!(names.intern("net_a"), a);
        assert_ne!(a, b);
        assert_eq!((names.resolve(a), names.resolve(b)), ("net_a", "net_b"));
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn empty_string_is_a_valid_name() {
        let mut names = Interner::default();
        let empty = names.intern("");
        assert_eq!(names.resolve(empty), "");
        assert_eq!(names.intern(""), empty);
    }

    #[test]
    fn absorbing_maps_ids_and_reuses_known_names() {
        let (mut store, mut chunk) = (Interner::default(), Interner::default());
        let shared = store.intern("vdd");
        store.intern("out");
        let ids = ["in", "vdd", ""].map(|s| chunk.intern(s));
        let table = store.absorb(&chunk);
        assert_eq!(table[ids[1] as usize], shared);
        assert_eq!(ids.map(|id| store.resolve(table[id as usize])), ["in", "vdd", ""]);
        assert_eq!(store.len(), 4);
        assert_eq!(store.intern("in"), table[ids[0] as usize]);
    }

    /// Needs about 5 GiB of memory: ``cargo test --release -- --ignored``.
    #[test]
    #[ignore = "allocates more than 4 GiB"]
    fn names_past_four_gib_resolve_correctly() {
        const NAME_LEN: usize = 1 << 20;
        let padding = "x".repeat(NAME_LEN);
        let name = |i: usize| format!("{i}_{padding}");
        let count = (1usize << 32) / NAME_LEN + 8;
        let mut names = Interner::default();
        let ids: Vec<u32> = (0..count).map(|i| names.intern(&name(i))).collect();
        assert_eq!(names.len(), count);
        for i in [0, 1, count - 9, count - 8, count - 7, count - 1] {
            assert!(names.resolve(ids[i]) == name(i), "name {i} was corrupted");
            assert_eq!(names.intern(&name(i)), ids[i]);
        }
    }
}
