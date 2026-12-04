# Known issues

Parser and linker bugs found so far. The native engine (`rust/`) deliberately reproduces each of these so parity tests stay meaningful; fix both engines in the same change and update the parity tests with it.

## High

**Passive value only recognized in last position.** `R1 a b 1k tc1=0.1` reads `1k` as a third net, so the resistor gets three connections and port mapping is skipped. Breaks DSPF/SPEF-derived netlists, which routinely put `TC1`/`TC2` and other parameters after the value. Cause: `SpiceLineParser` pops the value before extracting `key=value` tokens and only checks `tokens[-1]`. Fix: extract parameters first, then take the value from the remaining positional tokens.

**`.lib` section with several `.subckt` keeps only the last.** Earlier subcircuits in the section, and any `.model` cards before them, are dropped; instances of them become undefined. Cause: `Compiler._parse_slice` parses a section as one flat region and `SpiceChunkParser.parse` overwrites `macro` on every `.SUBCKT`. Fix: scan section regions into macro regions like whole files, or parse with a scope stack (see nesting below).

**Inline `$` comments become tokens.** `R1 p q 1k $ note` yields nets `1k`, `$`, `note`. Only full-line `*`/`$` comments are stripped. Fix: cut at an unquoted `$` preceded by whitespace before tokenizing.

## Medium

**Spaces around `=` on `.SUBCKT` lines become ports.** `.subckt a p q W = 1u` declares ports `p q W 1u`. `_parse_subckt` filters tokens containing `=` without first normalizing `\s*=\s*` as instance lines do.

**`params:` keyword becomes a port.** `.subckt b p q params: w=1` declares port `params:`. Should end the port list.

**Nested `.SUBCKT` silently drops the outer definition.** The inner definition replaces the outer one for the whole region. Target behavior (ngspice): lexical scopes, innermost definition wins, sibling locals visible, local `.model` cards scoped the same way, first definition wins within a scope with a duplicate error, real cycle detection with no depth cap. Test decks for these cases exist and can become fixtures.

**Local `.model` cards are never registered.** Models inside a subcircuit end up in `children` but the linker only registers top-level definitions, so references to them are undefined. Falls out of the scoping work above.

**Cadence include filenames keep trailing whitespace.** `[! inc.sp ]` looks for `"inc.sp "` and silently fails to resolve. Strip the captured name.

## Low

**Duplicate-definition precedence is nondeterministic.** Include directives are collected in a `set` and region results arrive via `imap_unordered`, so which duplicate wins can change between runs (`PYTHONHASHSEED`, worker scheduling). Keep source order. *(From code reading; not yet reproduced.)*

**Unsupported elements are dropped without a warning.** `V`, `I`, `E`, `F`, `G`, `H`, `B`, `K`, `Q`, `J` lines vanish from the netlist. At minimum log a count per prefix.

## Cleanups

- Drop `mmap`: access is sequential in the scanner and non-overlapping per worker, so buffered reads and `os.pread` do the same job. `docs/architecture.md` needs the rationale updated with it.
- Native store memory is about 2x file size at 1 GiB (allocator slack on top of ~1x columns). Candidates: `shrink_to_fit` after linking, per-macro `u16` net ids.
