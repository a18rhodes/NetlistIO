// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Byte-level region discovery: .SUBCKT/.ENDS scanning and .lib section lookup.
//!
//! Mirrors the Python ``Scanner`` and ``LibraryProcessor``, including their
//! regex quirks (``^\s*`` may span blank lines), so both engines agree.

use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

/// A byte range parsed as one unit. ``continues`` marks a piece cut from a
/// larger region; its contents belong to the cell opened by the previous piece.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub start: u64,
    pub end: u64,
    pub continues: bool,
}

fn is_py_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn skip_ws(data: &[u8], mut i: usize) -> usize {
    while i < data.len() && is_py_space(data[i]) {
        i += 1;
    }
    i
}

fn starts_with_ci(data: &[u8], at: usize, pat: &[u8]) -> bool {
    data.len() >= at + pat.len() && data[at..at + pat.len()].eq_ignore_ascii_case(pat)
}

fn is_subckt_start(line: &[u8]) -> bool {
    let i = skip_ws(line, 0);
    if !starts_with_ci(line, i, b".subckt") {
        return false;
    }
    let after = i + 7;
    let name = skip_ws(line, after);
    name > after && name < line.len()
}

fn is_ends(line: &[u8]) -> bool {
    starts_with_ci(line, skip_ws(line, 0), b".ends")
}

/// True when the line opens a new logical line, so a cut before it cannot
/// separate a statement from its ``+`` continuations. Lines opening with a
/// non-ASCII byte never qualify: the parser may strip it and find a ``+``.
fn starts_logical_line(line: &[u8]) -> bool {
    line.get(skip_ws(line, 0))
        .is_some_and(|b| b.is_ascii() && !matches!(b, b'+' | b'*' | b'$'))
}

struct ScanState {
    regions: Vec<Region>,
    region_start: u64,
    piece_start: u64,
    depth: u32,
    limit: u64,
}

impl ScanState {
    fn push_piece(&mut self, end: u64) {
        if end > self.piece_start {
            let continues = self.piece_start != self.region_start;
            self.regions.push(Region {
                start: self.piece_start,
                end,
                continues,
            });
        }
        self.piece_start = end;
    }

    fn start_region(&mut self, at: u64) {
        self.region_start = at;
        self.piece_start = at;
    }

    fn maybe_cut(&mut self, line: &[u8], pos: u64) {
        if pos - self.piece_start >= self.limit && starts_logical_line(line) {
            self.push_piece(pos);
        }
    }

    fn global_line(&mut self, line: &[u8], pos: u64) {
        if !is_subckt_start(line) {
            self.maybe_cut(line, pos);
            return;
        }
        self.push_piece(pos);
        self.start_region(pos);
        self.depth = 1;
    }

    fn macro_line(&mut self, line: &[u8], pos: u64, next: u64) {
        self.maybe_cut(line, pos);
        if is_subckt_start(line) {
            self.depth += 1;
        } else if is_ends(line) {
            self.depth -= 1;
            if self.depth == 0 {
                self.push_piece(next);
                self.start_region(next);
            }
        }
    }
}

/// Splits a file into independently parseable regions, cutting any region
/// larger than ``limit`` bytes into pieces at logical-line boundaries.
pub fn scan(path: &Path, limit: u64) -> io::Result<Vec<Region>> {
    let mut reader = BufReader::with_capacity(1 << 20, File::open(path)?);
    let mut state = ScanState {
        regions: Vec::new(),
        region_start: 0,
        piece_start: 0,
        depth: 0,
        limit: limit.max(1),
    };
    let mut line = Vec::with_capacity(256);
    let mut pos = 0u64;
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        let next = pos + n as u64;
        if state.depth == 0 {
            state.global_line(&line, pos);
        } else {
            state.macro_line(&line, pos, next);
        }
        pos = next;
    }
    state.push_piece(pos);
    Ok(state.regions)
}

fn line_starts(data: &[u8], from: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(from).chain(
        data[from..]
            .iter()
            .enumerate()
            .filter(|(_, &b)| b == b'\n')
            .map(move |(i, _)| from + i + 1),
    )
}

fn match_lib_at(data: &[u8], at: usize) -> Option<(usize, usize)> {
    let i = skip_ws(data, at);
    if !starts_with_ci(data, i, b".lib") {
        return None;
    }
    let name_start = skip_ws(data, i + 4);
    if name_start == i + 4 {
        return None;
    }
    let name_end = name_start
        + data[name_start..]
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
            .count();
    (name_end > name_start).then_some((name_start, name_end))
}

fn find_section_start(data: &[u8], section: &str) -> Option<usize> {
    let mut resume = 0;
    for cand in line_starts(data, 0) {
        if cand < resume {
            continue;
        }
        if let Some((s, e)) = match_lib_at(data, cand) {
            if std::str::from_utf8(&data[s..e]).is_ok_and(|n| n.to_lowercase() == section.to_lowercase()) {
                return Some(e);
            }
            resume = e;
        }
    }
    None
}

fn find_section_end(data: &[u8], start: usize) -> usize {
    line_starts(data, start)
        .find(|&c| starts_with_ci(data, skip_ws(data, c), b".endl"))
        .unwrap_or(data.len())
}

/// Locates the byte range of a ``.lib`` section, as ``LibraryProcessor.find_section`` does.
pub fn find_section(path: &Path, section: &str) -> io::Result<Option<Region>> {
    let data = std::fs::read(path)?;
    Ok(find_section_start(&data, section).map(|start| Region {
        start: start as u64,
        end: find_section_end(&data, start) as u64,
        continues: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_temp(name: &str, text: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("netlistio_core_{}_{name}", std::process::id()));
        File::create(&path)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .expect("write temp netlist");
        path
    }

    fn spans(regions: &[Region]) -> Vec<(u64, u64, bool)> {
        regions.iter().map(|r| (r.start, r.end, r.continues)).collect()
    }

    #[test]
    fn regions_follow_subckt_boundaries() {
        let path = write_temp(
            "regions.sp",
            "* t\nR0 a b 1\n.subckt s a b\nR1 a b 1\n.ends\nR2 a b 1\n",
        );
        let regions = scan(&path, u64::MAX).expect("scan");
        assert_eq!(spans(&regions), vec![(0, 13, false), (13, 42, false), (42, 51, false)]);
    }

    #[test]
    fn nested_subckt_stays_in_one_region() {
        let path = write_temp("nested.sp", ".subckt o a\n.subckt i a\n.ends\n.ends\nR0 a b 1\n");
        let regions = scan(&path, u64::MAX).expect("scan");
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].end, 36);
    }

    #[test]
    fn cuts_never_separate_continuations() {
        let text = ".subckt s a b\nR1 a\n* note\n+ b 1\nR2 a b 1\n.ends\n";
        let path = write_temp("cuts.sp", text);
        let regions = scan(&path, 1).expect("scan");
        let cuts: Vec<&str> = regions
            .iter()
            .map(|r| &text[r.start as usize..r.end as usize])
            .collect();
        assert_eq!(
            cuts,
            vec![".subckt s a b\n", "R1 a\n* note\n+ b 1\n", "R2 a b 1\n", ".ends\n"]
        );
        assert!(!regions[0].continues && regions[1..].iter().all(|r| r.continues));
    }

    #[test]
    fn cuts_avoid_continuations_hidden_by_stripped_bytes() {
        let path = write_temp("stripped.sp", ".subckt s a b\nX1 a b\n\u{a0}+ c inv\n.ends\n");
        let regions = scan(&path, 1).expect("scan");
        assert_eq!(regions.len(), 3);
    }

    #[test]
    fn lib_section_spans_until_endl() {
        let text = "* lib\n.lib tt\nR1 a b 1\n.endl tt\n.lib ff\nR2 a b 2\n.endl\n";
        let path = write_temp("sections.lib", text);
        let tt = find_section(&path, "TT").expect("read").expect("section");
        assert_eq!(&text[tt.start as usize..tt.end as usize], "\nR1 a b 1\n");
        assert!(find_section(&path, "missing").expect("read").is_none());
    }
}
