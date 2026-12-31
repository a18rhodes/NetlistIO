// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Region parsing: logical-line assembly and SPICE line classification.
//!
//! Semantics intentionally mirror ``SpiceChunkParser``/``SpiceLineParser``
//! so results can be compared one-to-one with the Python implementation.

use crate::columns::{InstCols, Kind, ModelCols};
use crate::interner::{Interner, NONE};
use smallvec::SmallVec;
use std::borrow::Cow;

/// Sized so that typical device lines stay on the stack.
type Tokens<'a> = SmallVec<[&'a str; 24]>;
type Pairs<'a> = SmallVec<[(&'a str, &'a str); 16]>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Directive {
    Include { path: String, strict: bool },
    Lib { path: String, section: Option<String> },
}

pub struct Chunk {
    pub names: Interner,
    pub macro_def: Option<(u32, Vec<u32>)>,
    pub insts: InstCols,
    pub models: ModelCols,
    pub includes: Vec<Directive>,
    /// Normalized text of the current line, reused to avoid an allocation per line.
    scratch: String,
}

fn decode(raw: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(raw) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => Cow::Owned(String::from_utf8_lossy(raw).replace('\u{FFFD}', "")),
    }
}

fn is_comment(line: &str) -> bool {
    line.is_empty() || line.starts_with('*') || line.starts_with('$')
}

struct Accumulator {
    buf: String,
    pieces: usize,
}

impl Accumulator {
    fn push(&mut self, piece: &str) {
        if self.pieces > 0 {
            self.buf.push(' ');
        }
        self.buf.push_str(piece);
        self.pieces += 1;
    }

    fn take(&mut self, chunk: &mut Chunk) {
        if self.pieces > 0 {
            chunk.process_line(&self.buf);
        }
        self.buf.clear();
        self.pieces = 0;
    }
}

/// Parses one region's bytes into a self-contained chunk with local name ids.
pub fn parse_region(data: &[u8], at_file_start: bool) -> Chunk {
    let mut chunk = Chunk {
        names: Interner::default(),
        macro_def: None,
        insts: InstCols::new(),
        models: ModelCols::default(),
        includes: Vec::new(),
        scratch: String::new(),
    };
    let mut acc = Accumulator {
        buf: String::with_capacity(256),
        pieces: 0,
    };
    let mut lines = data.split(|&b| b == b'\n');
    if at_file_start {
        let Some(first) = lines.next() else {
            return chunk;
        };
        let first = decode(first);
        let first = first.trim();
        if !is_comment(first) && first.starts_with('.') {
            acc.push(first);
        }
    }
    for raw in lines {
        let decoded = decode(raw);
        let line = decoded.trim();
        if is_comment(line) {
            continue;
        }
        if let Some(rest) = line.strip_prefix('+') {
            acc.push(rest.trim());
            continue;
        }
        acc.take(&mut chunk);
        acc.push(line);
    }
    acc.take(&mut chunk);
    chunk
}

/// Copies ``s`` into ``out`` with whitespace around every ``=`` removed.
fn normalize_equals(s: &str, out: &mut String) {
    out.clear();
    let mut rest = s;
    while let Some(at) = rest.find('=') {
        out.push_str(&rest[..at]);
        out.truncate(out.trim_end().len());
        out.push('=');
        rest = rest[at + 1..].trim_start();
    }
    out.push_str(rest);
}

fn is_value(token: &str) -> bool {
    token
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+') || (!c.is_ascii() && c.is_numeric()))
}

fn classify_mosfet(model: &str) -> Kind {
    let lower = model.to_lowercase();
    if lower.contains("nmos") || lower.contains("nfet") || lower.starts_with('n') {
        Kind::Nmos
    } else if lower.contains("pmos") || lower.contains("pfet") || lower.starts_with('p') {
        Kind::Pmos
    } else {
        Kind::Mosfet
    }
}

fn first_token_is(line: &str, word: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    let offset = line.len() - trimmed.len();
    let end = trimmed.find(char::is_whitespace)?;
    trimmed[..end].eq_ignore_ascii_case(word).then_some(offset + end)
}

fn quoted_filename(rest: &str) -> Option<(&str, &str)> {
    let first = rest.chars().next()?;
    if first != '"' && first != '\'' {
        return None;
    }
    let body = &rest[1..];
    let stop = body.find(['"', '\''])?;
    (stop > 0).then(|| (&body[..stop], &body[stop + 1..]))
}

fn unquoted_filename(rest: &str) -> (&str, &str) {
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    (&rest[..end], &rest[end..])
}

fn lib_tail_section(tail: &str) -> Option<Option<&str>> {
    if tail.trim().is_empty() {
        return Some(None);
    }
    let stripped = tail.trim_start();
    if stripped.len() == tail.len() {
        return None;
    }
    let mut parts = stripped.split_whitespace();
    let section = parts.next()?;
    parts.next().is_none().then_some(Some(section))
}

fn parse_lib(rest: &str) -> Option<Directive> {
    let candidates = quoted_filename(rest)
        .into_iter()
        .chain(std::iter::once(unquoted_filename(rest)));
    for (file, tail) in candidates {
        if file.is_empty() {
            continue;
        }
        if let Some(section) = lib_tail_section(tail) {
            return Some(Directive::Lib {
                path: file.to_string(),
                section: section.map(str::to_string),
            });
        }
    }
    None
}

fn parse_cadence(line: &str) -> Option<Directive> {
    let trimmed = line.trim_start();
    let strict = match trimmed.get(..2)? {
        "[!" => true,
        "[?" => false,
        _ => return None,
    };
    let rest = &trimmed[2..];
    let stop = rest.find(['"', ']'])?;
    if !rest[stop..].starts_with(']') {
        return None;
    }
    let content = &rest[..stop];
    let name = match content.trim_start() {
        "" => content.chars().last()?.to_string(),
        n => n.to_string(),
    };
    Some(Directive::Include {
        path: name.trim_matches(['"', '\'']).to_string(),
        strict,
    })
}

fn parse_include(line: &str) -> Option<Directive> {
    if let Some(end) = first_token_is(line, ".include") {
        let rest = line[end..].trim_start();
        if !rest.is_empty() {
            let (file, _) = quoted_filename(rest).unwrap_or_else(|| unquoted_filename(rest));
            return Some(Directive::Include {
                path: file.to_string(),
                strict: true,
            });
        }
    }
    if let Some(end) = first_token_is(line, ".lib") {
        if let Some(d) = parse_lib(line[end..].trim_start()) {
            return Some(d);
        }
    }
    parse_cadence(line)
}

impl Chunk {
    fn intern(&mut self, s: &str) -> u32 {
        self.names.intern(s)
    }

    fn process_line(&mut self, line: &str) {
        if self.try_subckt(line) || self.try_model(line) {
            return;
        }
        if let Some(d) = parse_include(line) {
            self.includes.push(d);
            return;
        }
        self.with_normalized(line, Self::push_instance_line);
    }

    fn try_subckt(&mut self, line: &str) -> bool {
        let starts = line
            .trim_start()
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case(".SUBCKT"));
        let mut tokens = line.split_whitespace();
        let (true, Some(_), Some(name)) = (starts, tokens.next(), tokens.next()) else {
            return false;
        };
        let name = self.intern(name);
        let ports = tokens
            .filter(|t| !t.contains('='))
            .map(|t| self.names.intern(t))
            .collect();
        self.insts.clear();
        self.models.clear();
        self.macro_def = Some((name, ports));
        true
    }

    fn try_model(&mut self, line: &str) -> bool {
        let Some(end) = first_token_is(line, ".model") else {
            return false;
        };
        let mut rest = line[end..].split_whitespace();
        let (Some(name), Some(ty)) = (rest.next(), rest.next()) else {
            return false;
        };
        let ty_end = ty.as_ptr() as usize - line.as_ptr() as usize + ty.len();
        let params_str = line[ty_end..].trim_start();
        let (name, ty) = (self.intern(name), self.intern(ty));
        self.with_normalized(params_str, Self::push_model_params);
        self.models.push(name, ty);
        true
    }

    fn with_normalized(&mut self, line: &str, parse: fn(&mut Self, &str)) {
        let mut scratch = std::mem::take(&mut self.scratch);
        normalize_equals(line, &mut scratch);
        parse(self, &scratch);
        self.scratch = scratch;
    }

    fn push_model_params(&mut self, params: &str) {
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        for token in params.split_whitespace() {
            let (k, v) = token.split_once('=').unwrap_or((token, "true"));
            let (k, v) = (self.names.intern(k), self.names.intern(v));
            match pairs.iter_mut().find(|(pk, _)| *pk == k) {
                Some(pair) => pair.1 = v,
                None => pairs.push((k, v)),
            }
        }
        for (k, v) in pairs {
            self.models.params.key.push(k);
            self.models.params.val.push(v);
        }
    }

    fn push_instance_line(&mut self, line: &str) {
        let mut tokens: Tokens = line.split_whitespace().collect();
        if tokens.len() < 2 {
            return;
        }
        let Some(kind) = tokens[0].chars().next().and_then(Kind::from_prefix) else {
            return;
        };
        let name = tokens.remove(0);
        let mut pairs = Pairs::new();
        if kind.is_passive() && tokens.last().is_some_and(|t| is_value(t)) {
            pairs.push(("value", tokens.pop().unwrap_or_default()));
        }
        let mut explicit = Pairs::new();
        tokens.retain(|t| match t.split_once('=') {
            Some(kv) => {
                explicit.push(kv);
                false
            }
            None => true,
        });
        let mut seen = Tokens::new();
        for (k, v) in explicit {
            if seen.contains(&k) {
                continue;
            }
            seen.push(k);
            match pairs.iter().position(|(pk, _)| *pk == k) {
                Some(i) => pairs[i].1 = v,
                None => pairs.push((k, v)),
            }
        }
        let def_name = if kind.is_passive() { None } else { tokens.pop() };
        let kind = match (kind, def_name) {
            (Kind::Mosfet, Some(m)) if !m.is_empty() => classify_mosfet(m),
            (k, _) => k,
        };
        self.push_instance(name, kind, def_name, &tokens, &pairs);
    }

    fn push_instance(&mut self, name: &str, kind: Kind, def_name: Option<&str>, nets: &[&str], pairs: &[(&str, &str)]) {
        let name = self.intern(name);
        let def_name = def_name.map_or(NONE, |d| self.names.intern(d));
        for net in nets {
            let id = self.names.intern(net);
            self.insts.net.push(id);
        }
        for (k, v) in pairs {
            let (k, v) = (self.names.intern(k), self.names.intern(v));
            self.insts.params.key.push(k);
            self.insts.params.val.push(v);
        }
        self.insts.push(name, kind, def_name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(chunk: &Chunk, ids: &[u32]) -> Vec<String> {
        ids.iter().map(|&i| chunk.names.resolve(i).to_string()).collect()
    }

    fn params(chunk: &Chunk) -> Vec<(String, String)> {
        names(chunk, &chunk.insts.params.key)
            .into_iter()
            .zip(names(chunk, &chunk.insts.params.val))
            .collect()
    }

    #[test]
    fn passive_value_is_taken_from_last_token() {
        let chunk = parse_region(b"R1 a b tc = 2 1k\n", false);
        assert_eq!(names(&chunk, &chunk.insts.net), ["a", "b"]);
        assert_eq!(
            params(&chunk),
            [("value".into(), "1k".into()), ("tc".into(), "2".into())]
        );
    }

    #[test]
    fn value_before_params_is_read_as_a_net_like_the_python_reader() {
        let chunk = parse_region(b"R1 a b 1k tc=2\n", false);
        assert_eq!(names(&chunk, &chunk.insts.net), ["a", "b", "1k"]);
        assert_eq!(params(&chunk), [("tc".into(), "2".into())]);
    }

    #[test]
    fn mosfet_kind_comes_from_model_name() {
        let chunk = parse_region(b"M1 d g s b pfet_lvt w=1u\nM2 d g s b nch\nM3 d g s b rf\n", false);
        let kinds: Vec<Kind> = chunk.insts.kind.iter().map(|&k| Kind::from_u8(k)).collect();
        assert_eq!(kinds, [Kind::Pmos, Kind::Nmos, Kind::Mosfet]);
    }

    #[test]
    fn continuation_lines_join_across_comments() {
        let chunk = parse_region(b".subckt s a b c\nX1 a\n* c\n+ b c\n+ sub\n.ends\n", false);
        let (name, ports) = chunk.macro_def.as_ref().expect("macro");
        assert_eq!(chunk.names.resolve(*name), "s");
        assert_eq!(ports.len(), 3);
        assert_eq!(names(&chunk, &chunk.insts.def_name), ["sub"]);
    }

    #[test]
    fn title_line_is_dropped_only_at_file_start() {
        assert_eq!(parse_region(b"R1 a b 1\nR2 a b 1\n", true).insts.len(), 1);
        assert_eq!(parse_region(b"R1 a b 1\nR2 a b 1\n", false).insts.len(), 2);
    }

    #[test]
    fn include_forms() {
        let chunk = parse_region(
            b".include 'a b.sp'\n.lib \"m.lib\" tt\n.lib other.lib\n[! x.sp ]\n",
            false,
        );
        assert_eq!(
            chunk.includes,
            [
                Directive::Include {
                    path: "a b.sp".into(),
                    strict: true
                },
                Directive::Lib {
                    path: "m.lib".into(),
                    section: Some("tt".into())
                },
                Directive::Lib {
                    path: "other.lib".into(),
                    section: None
                },
                Directive::Include {
                    path: "x.sp ".into(),
                    strict: true
                },
            ]
        );
    }

    #[test]
    fn normalize_equals_collapses_spacing() {
        let mut out = String::from("stale");
        for (raw, expected) in [
            ("w = 1u  l= 2u", "w=1u  l=2u"),
            ("a b", "a b"),
            ("= = x", "==x"),
            ("k\t=", "k="),
        ] {
            normalize_equals(raw, &mut out);
            assert_eq!(out, expected);
        }
    }
}
