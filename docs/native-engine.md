# How the native engine reads a netlist

This explains the Rust engine in `rust/` to Python developers. No Rust knowledge is needed. It follows one small netlist from file to linked result, with Python pseudocode for each stage.

For the call from Python into Rust, see [native.py](../netlistio/ingestor/native.py) and the typed API in [netlistio_core.pyi](../rust/netlistio_core.pyi).

## Overview

```mermaid
flowchart TD
    A[Root file] --> B["scan.rs: split the file into regions"]
    B --> C["parse.rs: parse each region into a chunk (parallel)"]
    C --> D["compile.rs: merge chunks into the store, in file order"]
    D --> E{"More included files?"}
    E -- yes --> B
    E -- no --> F["link.rs: resolve definitions and ports"]
    F --> G["lib.rs: Python views over the store"]
```

Only parsing runs in parallel. Scanning, merging and linking use one thread.

A `.lib file section` include skips the scan: the section's byte range is looked up and parsed as a single region.

The example used below:

```spice
* two inverters
.subckt inv in out vdd vss
M1 out in vdd vdd pmos w=2u
M2 out in vss vss nmos w=1u
.ends inv
X1 a b vdd vss inv
X2 b c vdd vss
+ inv
```

## 1. Scan: find the regions

[scan.rs](../rust/src/scan.rs), function `scan`

The scanner reads line by line and looks only for `.subckt` and `.ends`. It records byte ranges and keeps no text.

```python
for line in file:
    if depth == 0 and is_subckt(line):
        close_region()              # everything before it is a "globals" region
        depth = 1
    elif depth > 0 and is_subckt(line):
        depth += 1                  # nested: stays in the same region
    elif depth > 0 and is_ends(line):
        depth -= 1
        if depth == 0:
            close_region()
```

The example gives three regions:

| Bytes | Contents |
|---|---|
| 0 to 16 | Title line |
| 16 to 109 | `.subckt inv` through `.ends inv` |
| 109 to 149 | `X1` and `X2` |

A region over 8 MiB is cut into pieces so that one huge subcircuit can still use several threads. Cuts are made only where a new statement starts, never before a `+` line. Later pieces are marked `continues`, which tells the merge step to append them to the previous cell.

## 2. Parse: turn a region into a chunk

[parse.rs](../rust/src/parse.rs), functions `parse_region`, `process_line` and `push_instance_line`

Each thread takes one region and produces a self-contained `Chunk`. Threads share nothing, so no locks are needed.

```python
for line in join_continuations(drop_comments(region)):
    if is_subckt(line):      start_macro(line)
    elif is_model(line):     add_model(line)
    elif is_include(line):   includes.append(line)
    else:                    add_instance(line)   # ignored if the prefix is unknown
```

An instance line is split as follows:

```python
name, *tokens = line.split()                    # "M1 out in vdd vdd pmos w=2u"
kind = KIND_BY_PREFIX[name[0].upper()]          # M -> mosfet
if kind in PASSIVE and is_number(tokens[-1]):
    params["value"] = tokens.pop()              # "R1 a b 1k" -> value=1k
params |= pop_key_value_tokens(tokens)          # w=2u
definition = None if kind in PASSIVE else tokens.pop()   # pmos
nets = tokens                                   # out in vdd vdd
```

For `M` devices the model name then refines the kind to `nmos` or `pmos`.

### Names become numbers

Each distinct string is stored once, in an [Interner](../rust/src/interner.rs), and referred to by a number from then on. In Python it would be:

```python
def intern(name):
    if name not in ids:
        ids[name] = len(names)
        names.append(name)
    return ids[name]
```

The `inv` region ends up with these names:

```text
0 inv   1 in   2 out   3 vdd   4 vss   5 M1   6 pmos   7 w   8 2u   9 M2   10 nmos   11 1u
```

The nets of `M1`, `out in vdd vdd`, are therefore stored as `2 1 3 3`.

## 3. Merge: combine chunks into the store

[compile.rs](../rust/src/compile.rs), functions `Compiler::run`, `parse_regions` and `Store::merge`

Every chunk numbered its names from 0, so the same name has different numbers in different chunks. Merging adds a chunk's names to the store's interner and translates its numbers:

```python
table = [store.intern(name) for name in chunk.names]    # chunk number -> store number
store.net += [table[n] for n in chunk.net]
```

`vdd` is 3 in the `inv` chunk and 4 in the top-level chunk. Both become 9 in the store.

Chunks are merged in file order, so the result does not depend on which thread finished first.

The surrounding loop handles included files. Each file or section is read once, even if it is included several times:

```python
queue = [root]
while queue:
    includes = parse_and_merge(queue.pop(0))
    queue += [f for f in resolve(includes) if f not in visited]
```

### The store is a set of columns

[columns.rs](../rust/src/columns.rs), struct `InstCols`

There is no object per instance. An instance is a row number, and each attribute is an array. This is why the engine needs much less memory than Python objects.

Names are written out here for readability; the store holds their numbers.

| Row | `name` | `kind` | `def_name` | Nets start at | Nets end at |
|---:|---|---|---|---:|---:|
| 0 | M1 | pmos | pmos | 0 | 4 |
| 1 | M2 | nmos | nmos | 4 | 8 |
| 2 | X1 | subckt | inv | 8 | 12 |
| 3 | X2 | subckt | inv | 12 | 16 |

Instances have different numbers of nets, so all nets share one long array and each row owns a slice of it:

```text
position   0    1   2    3    | 4    5   6    7    | 8  9  10   11   | 12 13 14   15
net        out  in  vdd  vdd  | out  in  vss  vss  | a  b  vdd  vss  | b  c  vdd  vss
row        0 (M1)             | 1 (M2)             | 2 (X1)          | 3 (X2)
```

The slice boundaries are stored in `conn_off`, here `[0, 4, 8, 12, 16]`:

```python
nets_of_x1 = net[conn_off[2]:conn_off[3]]       # a b vdd vss
```

Parameters use the same layout. A subcircuit is a name plus a range of rows: `inv` owns rows 0 to 2 (end excluded).

## 4. Link: connect instances to definitions

[link.rs](../rust/src/link.rs), functions `link`, `visit` and `topo_order`

Linking starts from the top-level instances and follows definitions downward. Subcircuits that are never reached are left out of the result. If the file has no top-level instances, it is treated as a library and every subcircuit is kept.

```python
queue = top_instances or instances_of_all_macros
while queue:
    inst = queue.popleft()
    definition = lookup(inst)                   # X: by name; other devices: by kind
    if len(inst.nets) == len(definition.ports):
        assign_ports_by_position(inst, definition)
    else:
        report_port_mismatch(inst)
    if is_macro(definition) and definition not in visited:
        visited.add(definition)
        queue += definition.instances
```

An `X` instance that resolves to a `.model` card skips the port step, because a card has no ports. Name lookup ignores case. If two definitions have the same name, the first one wins and the duplicate is reported. Names that differ only in case are a known exception: the last one wins and nothing is reported.

Linking adds columns next to the existing ones. `def_tag` says what kind of definition was found and `def_idx` says which one. `conn_port` runs parallel to `net`:

```text
           M1                   X1
net        out  in  vdd  vdd    a   b    vdd  vss
conn_port  d    g   s    b      in  out  vdd  vss
```

Finally, subcircuits are sorted so that each comes after the ones it uses. A circular dependency is reported as a link error.

## 5. Read: views from Python

[lib.rs](../rust/src/lib.rs)

A Python `Instance` view holds a reference to the store and a row number. Each property looks up its columns when it is accessed:

```python
class Instance:
    @property
    def nets(self):
        rows = range(store.conn_off[self.id], store.conn_off[self.id + 1])
        return [(names[store.net[i]], names[store.conn_port[i]]) for i in rows]
```

Every access builds a new list, so keep the result in a variable instead of reading the property inside a loop.
