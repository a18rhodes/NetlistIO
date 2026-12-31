# Roadmap

NetlistIO aims to read SPICE or Verilog into one model that understands the netlist down to the transistor, then let you query it, edit it and write it back out in either format. It has to handle multi-gigabyte netlists.

Nothing below is implemented yet. The order may change.

1. Move the build to uv and ruff, and support Python versions newer than 3.11.
2. Remove the Python parser and make the Rust engine the only one.
3. Parse everything: fix the known parser bugs, link transistors to their `.model` cards, and keep comments and unsupported lines instead of dropping them.
4. Queries that run in Rust, such as "every instance on this net".
5. A SPICE writer.
6. [A saved format that reopens without parsing](#saved-format).
7. A Verilog structural reader and writer.
8. Editing, transistor grouping and gate recognition.

The saved format comes after step 3 because that step changes what the store holds. A prototype to compare the options below can come earlier.

## Saved format

### Goal

Parse a netlist once, save the result, and open it again almost instantly. Opening a saved file should do no text parsing, no linking and no work per instance. Data is read from disk only when something asks for it.

The same format serves two uses:

| Use | Lifetime | If it cannot be read |
|---|---|---|
| Cache: written automatically after a parse | Disposable | Parse the source again |
| Exchange: saved on purpose and shared between people and tools | Long-lived | An error that says why |

### Why it can be fast

The Rust engine already holds a netlist as flat columns of integers, with every name stored once and referred to by number (see [native-engine.md](native-engine.md)). If the file uses the same layout, the operating system can map it into memory and the engine can use the columns where they are. Processes that open the same file then share one copy in memory.

Work this needs in the engine:

- The store owns its columns as `Vec`s. It has to accept columns borrowed from a mapped file as well.
- Finding a name uses a hash table that exists only in memory. Rebuilding it on open would touch every name, so the file needs its own name index.
- Macros, cells and link errors are stored as structs. They need a column layout too.

### Container

| Option | For | Against |
|---|---|---|
| Arrow IPC | Can be memory-mapped and used without decoding; readable from many languages | One schema per file, and the store has several tables of different lengths, so it needs a wrapper or several files |
| Parquet | Smaller files; suited to long-term storage | Has to be decoded on open |
| Custom | Exact fit for the store | We would have to write and maintain the readers for every language |

Arrow IPC is the first choice. Arrow and Parquet are both under Apache 2.0, which is compatible with this project's license. Go custom only if a prototype shows that Arrow is measurably slower or cannot hold the store.

The prototype should use the netlists in [benchmarks/synthesized](../benchmarks/synthesized/README.md) and compare, for each option and for a normal parse: time to open, time to the first query, time to read every instance, peak memory and file size. Measure with the file both in and out of the operating system's cache.

### What the file contains

- A format version, the NetlistIO version that wrote it, and byte order.
- Every column in the store: names, instances, connections, parameters, models, macros, and link results.
- Link errors and warnings, so that reopening reports the same problems as parsing.
- The name index.
- For a cache, a list of every source file that was read, with its size, modification time and content hash.

### Knowing when a cache is out of date

- Compare size and modification time first. Hash a file only when those differ, because hashing gigabytes on each open would cancel the benefit. Offer a strict mode that always hashes.
- Record include files that were looked for and not found, since creating one changes the result.
- Include the parser version and any options that affect the result.
- Let the user choose where caches are stored. Home directories are often small.

### Safety

- Write to a temporary file and rename it, so an interrupted write never leaves a broken file in place.
- Treat the file as untrusted input. A bad offset or row number must produce an error, never a crash or a read outside the file.
- Opening a cache must give the same result as parsing the source. Test this on every fixture and on the SRAM corpus.

### Keeping the format open

The aim is that anyone can read and write these files, including commercial tools, and nobody can lock others out of them.

Before the first stable version:

- Publish a complete specification that anyone may implement at no cost.
- Publish sample files and a checker that define what "compatible" means.
- Reserve a clear way to add extensions. A reader must report an extension it does not know, never ignore it silently.
- Choose a name that is free to use, and publish a short policy for it: a file may carry the name only if the open-source reader can read all of it.

Until then the format may change between versions without notice, and is only suitable as a cache.
