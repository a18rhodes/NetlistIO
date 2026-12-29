//! Append-only string interner storing all names in one contiguous buffer.
//!
//! Ids are ``u32`` because every connection stores one; byte offsets are ``u64``
//! because the text of a large netlist outgrows 4 GiB long before its ids run out.

use hashbrown::{DefaultHashBuilder, HashTable};
use std::hash::BuildHasher;

pub const NONE: u32 = u32::MAX;

#[derive(Default)]
pub struct Interner {
    bytes: String,
    ends: Vec<u64>,
    table: HashTable<u32>,
    hasher: DefaultHashBuilder,
}

fn slice<'a>(bytes: &'a str, ends: &[u64], id: u32) -> &'a str {
    let id = id as usize;
    let start = if id == 0 { 0 } else { ends[id - 1] as usize };
    &bytes[start..ends[id] as usize]
}

impl Interner {
    pub fn intern(&mut self, s: &str) -> u32 {
        let hash = self.hasher.hash_one(s);
        let (bytes, ends) = (&self.bytes, &self.ends);
        if let Some(&id) = self.table.find(hash, |&id| slice(bytes, ends, id) == s) {
            return id;
        }
        let id = self.ends.len() as u32;
        self.bytes.push_str(s);
        self.ends.push(self.bytes.len() as u64);
        let (bytes, ends, hasher) = (&self.bytes, &self.ends, &self.hasher);
        self.table
            .insert_unique(hash, id, |&id| hasher.hash_one(slice(bytes, ends, id)));
        id
    }

    pub fn resolve(&self, id: u32) -> &str {
        slice(&self.bytes, &self.ends, id)
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn heap_bytes(&self) -> usize {
        self.bytes.capacity() + self.ends.capacity() * 8 + self.table.capacity() * 5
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
