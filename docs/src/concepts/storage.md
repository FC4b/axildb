# Storage Model

## Core engine

Axil uses [redb](https://github.com/cberner/redb) as its core storage engine — an embedded, ACID-compliant, pure-Rust key-value store. Each database is a single `.axil` file.

## Records

All data is stored as `Record` structs:

- **ID**: ULID (Universally Unique Lexicographically Sortable Identifier) — time-sorted by default
- **Table**: Logical grouping (like a collection or bucket)
- **Data**: JSON payload (`serde_json::Value`)
- **Timestamps**: `created_at` and `updated_at` (UTC)

## Tables

Tables are created on first insert — no schema definition required.
Internal tables (prefixed with `_`) are used by Axil for metadata,
sessions, entities, etc. Tier-2 Extensions own prefixed tables in the
core `.axil` file (e.g. `_checkpoint_records`, `_dep_docs`,
`_idx_code_proxies`).

### Table membership

A table lists its records in the order their ids first joined it: `list`
returns them in that order (a re-insert keeps an id's place; an id moved in
from another table joins last), and `list_newest` reads the end of it
backwards. Record ids do not give that order, since ULIDs made in the same
millisecond sort at random and an import keeps foreign ids, so the core file
keeps it explicitly:

- **One entry per listed id.** `_table_members` maps (table, position) to the
  id and `_table_member_positions` maps (table, id) back to its position;
  `table_index` holds each table's count and next position. An insert or
  delete changes a few entries whatever the table's size. Builds before this
  kept each table's ids as one JSON array, read, deduplicated and rewritten
  whole on every insert and delete. With the array, the median insert into an
  85,000-row table took 19.1 ms against 1.4 ms into a 100-row table in the
  same file, and the median delete 16.1 ms against 1.3 ms
  (`benchmarks/results/write-cost-vs-table-size-2026-10-15.json`). With the
  keyed index the same comparison is 3.3 ms against 3.2 ms and 2.9 ms against
  2.8 ms (`benchmarks/results/write-cost-vs-table-size-2026-10-16-keyed.json`,
  same machine, both runs while other builds were loading it, the second run
  more heavily, so compare the two tables within a run rather than across
  runs).
- **A small fixed cost.** An insert or delete touches three B-trees where the
  array was one entry, so into a table of a few dozen rows the keyed index
  costs a little more than the array did. A CPU-only measurement on tmpfs
  during review, not a committed benchmark, put that at about 9-12 µs per
  insert or delete into an empty table, with the keyed index cheaper from
  about 55 rows; read it as an estimate. Against the 1.3-3.3 ms medians of a
  whole committed write above, it doesn't show on disk.
- **Converted on the first writable open.** The first writable open by a build
  with the keyed index converts the JSON arrays in one write transaction: a
  crash or an error leaves the file as it was, and the next open tries again.
  In the run above it converted a file listing about 85,100 ids in 0.70 s,
  some 120,000 ids a second at a load average of 20, and the next open took
  10 ms (the `migration` objects in
  `benchmarks/results/write-cost-vs-table-size-2026-10-16-keyed.json`). A
  read-only open converts nothing: it reads the arrays as they are.
- **Not under a hook's time limit.** A hook kills its lookup when the hook's
  time runs out (2.5 s for a prompt), so that it answers before the harness
  kills the hook, and a conversion taking longer would be cut off at every
  prompt. So a hook asks first, through a read-only open that writes nothing.
  When the table index is still in the legacy layout, or the file was not
  closed cleanly (a writable open repairs it first, which can take as long),
  the hook starts its detached writer, which no time limit bounds, to open
  the file. A session-start or stop hook, which has time to spare, waits for
  it, until 3 s before its own time runs out, and then looks up as usual. Any
  other hook, and one whose wait ran out, runs no lookup that time and notes
  it in the session's problems (`lookups_skipped`). Writes the hook queued
  run after the conversion as usual. A lookup's own writable open never
  converts a legacy table index or repairs a file either: it fails instead,
  which covers a file the read-only check could not read because another
  process held it, such as a daemon of an older build still running after an
  upgrade. A daemon of a newer build converts the file when it opens it.
- **Older builds refuse a converted file**, with an error saying to upgrade,
  rather than read arrays that no longer change. See
  [Mixing binary versions](../getting-started/installation.md#builds-from-before-the-keyed-table-index).

### The `_entities` key index

Auto-linking resolves each entity it extracts from a new memory against the
`_entities` table. Rather than decode every entity row on each insert, it
looks the keys up in an index kept in the core file (the `_entity_key_index`
and `_entity_key_members` tables, plus a marker in `_storage_markers`). Every
write that changes an `_entities` row updates the index in the same
transaction.

- **Built on first use.** Opening a database never builds it. The first
  insert that auto-links builds it, reading the rows the scan it replaces
  would have read anyway. Lookups (`recall`, `fts`, the hooks' reads) never
  write it. `axil doctor` shows its state.
- **One-time growth of the file's length.** redb grows a file under 4 GiB by
  doubling it when a transaction needs more pages than are free. On a copy of
  the dogfood snapshot (`benchmarks/dogfood-recall/data/snap-prefix`, 30,516
  `_entities` rows) the build took the core file's length from 89.4 MB to
  178.4 MB, while the space allocated for it on APFS grew by 3.0 MB (to
  92.4 MB), since the added length is a sparse hole. A filesystem without
  sparse files, or a backup tool that does not keep them sparse, can store the
  full length. Five later repairs after an older binary's writes did not grow
  it further, because a repair writes only the entries that differ
  (`benchmarks/results/entity-key-index-2026-09-30.json`,
  `scripts/entity-key-index-measure.sh`).
- **Older binaries on the same file.** An `axil` built before the index (for
  example the one on PATH that the hooks run, while an agent runs a newer
  build) writes `_entities` without updating it. Such builds also predate the
  [keyed table index](#table-membership), so they can only write a file a
  newer build has not yet opened writable. The marker holds a fingerprint of
  the `_entities` id list, and converting the table index carries it over
  only when it still matches the list, so once an older binary adds or
  deletes an entity row the index is treated as stale: lookups scan, and the
  next insert that auto-links repairs it. Each row a lookup returns is also
  read back, so a row an older binary rewrote is not trusted either. One
  change stays invisible to lookups: an older binary rewriting some *other*
  row's `canonical_id` or `name` in place to a key being looked up. Until the
  index is repaired, that row can be missed and a duplicate entity created.
  `axil detect` finds it and `axil heal --reindex` repairs it.
- **Encryption.** A handle opened with an encryption key neither uses nor
  maintains the index, since it would hold entity names in cleartext, and its
  first write deletes it (see [Encryption at Rest](../advanced/encryption-at-rest.md)).

## Companion files

Tier-1 Engines store their data in companion files alongside
the main database:

| File | Owner | What it holds | Safe to delete? |
|------|-------|---------------|-----------------|
| `memory.axil` | core (redb) | All records, prefixed internal tables, Extension tables | **No** — the database itself |
| `memory.axil.vec` | `axildb::vector` | HNSW graph + raw embeddings (mmap-friendly) | Yes — re-embed source records via `axil heal --reindex` |
| `memory.axil.graph` | `axildb::graph` | The edges themselves, plus per-node adjacency tables derived from them for neighbor lookup | **No** — edges are stored only here. The adjacency tables rebuild from the edges on their own (see [Mixing binary versions](../getting-started/installation.md#mixing-binary-versions-on-one-database)) |
| `memory.axil.fts/` | `axildb::fts` | Tantivy index directory | Yes — rebuilds from record text via `axil heal --reindex` |
| `memory.axil.ts` | `axildb::timeseries` | Time-series index (created_at b-tree) | Yes — rebuilds on demand |

### Why the split

Companion files exist for two reasons:

1. **Concurrency.** Vector search and FTS commits are expensive
   compared to a redb point-write. Keeping them in separate files lets
   each engine manage its own write path without holding the core redb
   transaction open.
2. **Format independence.** Tantivy needs a directory; HNSW prefers an
   mmap-able binary blob. Forcing them through redb would lose those
   properties.

Conceptually `memory.axil` and its companions are **one logical
database**. `Axil::open()` is the master that creates and coordinates
all of them. You should treat the whole set as a unit.

### Companion file lifecycle

- **Created** by `Axil::open(path).with_vector(...).with_graph()....build()` — the builder calls each engine's `init()` which creates its companion if missing.
- **Opened** read-only or read-write according to how the engine was attached.
- **Closed** when the `Axil` value drops. Cleanup is best-effort; redb's WAL is durable across crashes.

### Portability — what to copy

To move or back up a database, copy **the main file and each
companion** as one unit. Prefer the explicit list — a `memory.axil*`
glob silently over-captures unrelated files (e.g. `memory.axil2`,
`memory.axil.bak`, Tantivy temp files) when the directory holds more
than one database:

```bash
# Recommended — explicit list, no over-capture risk
cp -a memory.axil memory.axil.vec memory.axil.graph memory.axil.fts memory.axil.ts /backup/
```

Copying only `memory.axil` and re-opening will work but you'll lose:
- The HNSW graph structure (rebuilds, but slow on large vector sets)
- The FTS index (rebuilds from record text)
- The graph edge index (rebuilds from `_edges` records)

Axil has no internal atomic snapshot today. `axil branch create <name>`
sequentially `fs::copy`s the main `.axil` and each companion, with no
locking or snapshot boundary, so concurrent writers can produce a
mixed-time branch. Quiesce writers before copying, or use a
filesystem-level snapshot (ZFS, Btrfs) to get true atomicity.
(`axil snapshot` is a metrics-only command for trend tracking, not a
data snapshot — see
[Memory Hygiene](../advanced/memory-hygiene.md).)

## ACID guarantees

- **Atomicity**: Mutations to the core database are atomic via redb transactions
- **Consistency**: Schema-free — JSON records are always valid
- **Isolation**: One writer process at a time. redb takes an **exclusive** OS
  lock when a process opens the core `.axil` for writing, so a second writer
  fails fast with `AxilError::Busy` (`is_busy()` returns true) — there is **no**
  shared-WAL coordinator brokering concurrent writers. The exclusive lock also
  blocks a *read-only* open (redb's shared lock can't coexist with it), so a
  reader cannot read *through* a live writer. Because writers are short-lived,
  the hot read CLI commands (`boot`/`get`/`list`/`recall`/`code-search`) do a
  bounded busy-retry on the writable open first; if the writer is still active
  after the retry budget, they fall back to a read-only open of the last
  committed state (which succeeds only in the gap between writer sessions).
- **Durability**: fsync on commit (redb default)

Companion engines maintain their own consistency relative to the core.
A crash mid-write can leave a companion behind its core; `axil heal
--reindex` rebuilds drifted companions from the canonical records in
`memory.axil`.

## Sizes at scale

Rough magnitudes (see [Indexing & Scale](../advanced/indexing-and-scale.md) for measured numbers):

| Component | What dominates | Typical at 10k records |
|-----------|----------------|------------------------|
| `memory.axil` | record JSON + indexes | 10-50 MB |
| `memory.axil.vec` | 384-dim float32 embeddings | ~15 MB (fp32) / ~4 MB (int8) |
| `memory.axil.graph` | edge JSON, plus two adjacency entries per edge | Depends on edges, not records: about 740 bytes per edge, measured as 119.2 MB of data for the dogfood store's 161,373 edges (`benchmarks/results/graph-adjacency-size-2026-09-30.json`) |
| `memory.axil.fts/` | Tantivy postings + positions | 20-100 MB |

The FTS directory tends to be the largest at scale; `int8` embeddings
cut the vector file by ~4×.

## Branching

Databases can be branched for experimentation:

```bash
axil branch create experiment    # Full copy (all companion files)
axil branch diff experiment      # Compare table counts
axil branch merge experiment     # Merge back with conflict resolution
axil branch delete experiment    # Clean up
```

Branches are independent file copies — no shared state, no soft-links.
Disk-cheap for small DBs, proportional to total companion size for
large ones.
