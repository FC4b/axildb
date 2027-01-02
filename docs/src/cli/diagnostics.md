# Diagnostics, Lifecycle & Maintenance

These health/maintenance commands fall into **three families**, and telling
them apart is the usual source of confusion:

- **Diagnostics** only *read* the DB — they never change your memories.
- **Lifecycle** commands *change or forget* memories.
- **Maintenance** (`maintain`) just *automates* the additive diagnostics.

See the [CLI overview cheat-sheet](./overview.md#diagnostics-vs-lifecycle-vs-maintenance--when-to-use-which)
for a quick "when to use which".

## Diagnostics (read-only — never change memories)

### doctor

Quick health check that changes no memories — "is anything wrong right
now?". For a scored report with fix recommendations, use `health-report`. It
opens the database for writing, as nearly every command does, which repairs a
file not closed cleanly and converts a legacy table index; it does neither
while its `hook_binary` check warns (see below).

```bash
axil doctor
```

Checks: companion-file presence/consistency, the embedding model the vector
store holds vectors of against the configured one (the `vector_index` check
names it as `model=…`; a mismatch is a `vector_engine` error), memory
records missing an embedding (an error once more than 10% of them are), rows
missing an embedding in the internal tables whose writers embed them (code
proxies, file / module / project summaries, dependency docs, recall chunks,
checkpoints; counted per table, a warning, fixed only by
`heal --embed-internal`), SCIP freshness, indexer staleness, orphaned edges,
orphaned vectors (vectors whose record is gone; an error once they are more
than 10% of the index, since recall fetches them and then drops them), the
state of the `_entities` key index, recent error/healing history, and
whether the `axil` the agent hooks run can open this database (`hook_binary`:
a warning for a build too old to, or one that doesn't answer within 5 s,
since its hooks fail without a word, and for one that looks like axil but
that doctor won't run or can't find, such as a path inside the project, a
renamed binary (`axil-old`) or a shim, since which axil the hooks run can't
be verified; a wrapper such as `bash -lc` is listed as not checked; see
[Builds from before the keyed table index](../getting-started/installation.md#builds-from-before-the-keyed-table-index)).
While `hook_binary` warns, doctor leaves a legacy (or not cleanly closed)
database unconverted, reports a `table_index` warning, and runs no other
check.
Exit code: 0 all ok, 1 warnings, 2 errors.

#### A damaged vector store

A process killed mid-write, such as a hook that hit its timeout, can leave
`memory.axil.vec` not closed cleanly. Any command that opens the database
repairs such a file first, running the same crash recovery a write would, and
prints one line to stderr: `vector store … was not closed cleanly; repaired it`.
No memories change.

If the file can't be opened at all, Axil keeps working without vector search
and says so, instead of quietly recalling by keyword only:

- `doctor` reports a `vector_engine` error (exit code 2).
- `heal --dry-run` lists an `engine_unavailable` problem.
- `boot` output gains a `degraded` list (also in `boot --schema v2` and the MCP
  `boot` tool), and narrative boot starts with a `WARNING:` line.
- The recall context block the prompt hook injects starts with a `# Warning:`
  line, and MCP `recall` results carry the warning as a second text block.

To rebuild the store, move the file to another directory (a
`memory.axil.vec.<name>` file next to the database is read as a named vector
space), then run `axil init <db>` and `axil heal --reindex`. `init` sizes the
new store for the embedding model set in `axil.toml`
(`[database] embedding_model`, bge-small when unset).

A record deleted while the store can't be opened, or while `[engines]
disabled` lists `vec`, keeps its vector until the store is back: the delete
leaves a note in the core file, and the next command that opens the database
with the store attached removes those vectors. A memory record re-inserted
under the same id in the meantime is embedded afresh from its new text.
Inspection commands (`doctor`, `detect`, `health-report`, `stats`, `info`,
`heal --dry-run` and `session-heal --dry-run`) leave the notes alone; `doctor`
lists them under `orphaned_vectors`.

`heal` never creates a vector store or rebuilds one under another model. With
no store, `heal --reindex` reports `vector_store: {"status": "missing"}` and
the `init` command to run instead of restoring nothing silently. A store that
holds another model's vectors is refused by every open (see below). The heals
that would embed into it (`--reindex`, `--embed-internal` and `--rechunk`)
then stop and name `axil reembed`, which rebuilds it; any other heal,
`--dry-run` included, runs without the vector engine and lists it under
`degraded`.

#### A vector store built by another model

`memory.axil.vec` records the embedding model whose vectors it holds. When
that is not the model `axil.toml` configures (`[database] embedding_model`,
bge-small when unset), whether the two differ in width or not, the store is
refused rather than mixed with the configured model's vectors:

- every command prints `[axil vector] warning: vector engine unavailable: …`
  once, naming the model the store holds, the configured one, and the fix;
- `doctor`, `info`, `heal`, `boot`, the prompt hook's recall block and MCP
  `recall` report it as for a damaged store (above), and recall ranks without
  vectors;
- nothing is embedded into the store: `store --embed`, `embed` and a raw
  `--vector` for the default space fail with the same message, as do
  `add-vector` and `similar` on the default space, and records stored
  meanwhile get their vectors from the rebuild.

`axil reembed` rebuilds the store under the configured model, re-embedding
every memory record and every row that had a vector, beside the old store,
which it replaces only once the new one is complete; setting
`embedding_model` back to the model the warning names keeps the store as it
is. See [Switching embedding models](../getting-started/installation.md#switching-embedding-models),
which also says how a store from before model records is treated.

#### The `_entities` key index

Auto-linking resolves the entities it extracts through an index in the core
file rather than decoding every `_entities` row on each insert (see
[Storage Model](../concepts/storage.md#the-_entities-key-index)). `doctor`
reports its state from a marker, without reading the rows:

- **ok, not built yet**: the first insert that auto-links builds it.
- **warning, stale**: an axil binary that predates the index added or deleted
  `_entities` rows (which it can do only before a newer binary first opens
  the database writable). Auto-linking scans until the next insert that
  auto-links repairs the index; `axil heal --reindex` repairs it too.
- **warning, build failed on row `<id>`**: that row's body does not decode
  (corrupt, or sealed under an encryption key the process lacks), so
  auto-linking scans every row, as it did before the index. The build is
  retried once `_entities` changes.

`axil detect` (its `entity_key_index` detector) decodes every row, which also
catches an older binary rewriting a row's `canonical_id` or `name` in place,
something the marker cannot show. `health-report` and `heal --dry-run` list
the same findings as `entity_key_index_drift` (repairable) and
`entity_key_index_build_failed` (not). `heal --reindex` and the end-of-session
heal write only the index entries that differ, and nothing when the index is
in step.

### health-report

Scored health assessment (0–100) + fix recommendations — the deeper sibling
of `doctor`. `--save`/`--compare` track the score over time.

```bash
axil health-report            # full report
axil health-report --brief    # one-line summary
axil health-report --save     # store to _health_reports
axil health-report --compare  # diff against the last saved report
```

### snapshot

Record DB metrics (record/vector/edge counts, latencies) for trend charts —
**not** a data backup. (For a data copy, use `axil branch create`.) Aliased
`metrics-snapshot`; feeds `trends`.

```bash
axil snapshot                 # one-shot capture
axil metrics-snapshot         # same command, clearer name
```

### trends

Chart the metric history that `snapshot` records over time.

```bash
axil trends --days 30
```

### detect

Deep / expensive problem scan — the detectors `doctor` skips.

```bash
axil detect
```

Detectors: stale sessions (>24h active), slow queries, storage growth rate,
embedding drift.

### stats

Show database statistics (table counts, sizes).

```bash
axil stats
```

## Memory lifecycle (these CHANGE or forget memories)

### compact

Hard-delete expired/superseded records and clean orphaned edges/vectors/FTS,
reclaiming space. Does **not** downsample. Also runs automatically as part of
the end-of-session heal pass and bare `axil heal` — set
`[healing] auto_compact = false` to keep compaction manual-only, and
`[lifecycle.tables.<t>] compact = "never"` to exempt an append-only table
entirely (see [Memory Hygiene](../advanced/memory-hygiene.md)).

It then compacts the graph file when at most 40% of the disk it takes up
holds data, as after many edges were deleted, and reports the file's length
and disk use before and after in `graph_file`.

```bash
axil compact
```

### heal

Rebuild drifted indexes or roll up old data. Run deliberately — check
`axil doctor` first.

```bash
axil heal --compact     # `axil compact`'s purge, without the graph file
axil heal --reindex     # rebuild all indexes from the canonical records (slow);
                        # also drops vectors whose record is gone
axil heal --orphans     # clean orphaned edges and vectors only
axil heal --embed-internal  # embed code-index / dep-doc / chunk rows left
                        # without a vector (opt-in, see below)
axil heal --rechunk     # re-split long records into recall units with this
                        # version's splitter and re-embed them (opt-in)
axil heal --dry-run     # print what would be fixed, change nothing
axil heal               # also DOWNSAMPLES (see warning below)
```

Rows of the internal tables written while the vector store was unavailable
(a code index built then, for example) have no vector; `doctor` counts them per
table. Nothing embeds them implicitly: not `heal --reindex`, a bare `heal`, the
end-of-session heal, or an incremental `axil index`, because restoring them
changes rankings. Code search ranks code-index rows by their vectors. Memory
recall passes over code-index vectors: on the dogfood eval (snap-prefix,
2026-10-14), restoring 2,962 of them changed no question's ranking
(`benchmarks/results/dogfood-recall-2026-10-14-recall-skips-code-vectors-after.json`
against `…-after-embedded.json`). Before recall passed over them, the same
restore took hit@1 from 0.68 to 0.58, MRR@10 from 0.79 to 0.71 and the prompt
hook's hit rate from 0.89 to 0.84 (`…-before.json` against
`…-before-embedded.json`). Dep-doc, recall-chunk and checkpoint vectors do
compete with memories in recall. `axil heal --embed-internal` embeds them all,
for when code search by meaning matters more. So does `axil index --full`,
which rebuilds the code index with vectors.

Rows whose vector is still to be made by an index run are not among them: `doctor` says
how many wait, and `axil index` goes on with them if no run does
([source-code index](../advanced/indexing-and-scale.md#source-code-index)).

> ⚠️ A bare `axil heal` **downsamples**: it deletes records older than
> `full_retention_days` (default 90d), replacing each day's rows with a single
> count summary. This is irreversible. `axil maintain` deliberately never runs
> it, and `[healing] auto_compact = false` turns it off along with automatic
> compaction, so a bare `heal` then purges no records. Don't run `heal --reindex`
> during an active agent session — it clears/rebuilds index tables and queries
> can return incomplete results mid-rebuild.

### worker

Run background cognitive maintenance: importance **decay**, consolidation, and
connection inference. Run automatically when the brain hook closes a session.

```bash
axil worker run                                    # single run
axil worker status                                 # last run report
axil worker daemon --interval 300 --duration 3600  # background loop
```

## Automation

### maintain

Opportunistic, time-gated maintenance — runs the *additive* tasks
(`snapshot`, `health-report --save`, and embedding ahead for recall) only when
their cadence (`[maintenance]` in `axil.toml`) has elapsed. Fired by the brain hook once per
session, when the agent first ends a turn, non-blocking. Never runs the destructive downsample/reindex.

```bash
axil maintain --dry-run    # show what would run, change nothing
axil maintain --if-stale   # run only what's due (the hook's mode)
axil maintain              # run every eligible task now
```

See [Memory Hygiene](../advanced/memory-hygiene.md) for the full maintenance
toolkit and recommended cadence.

## scip

Manage the SCIP code-graph index. Closes the loop between `doctor` (which warns when SCIP is missing or stale) and `ingest-scip` (which only consumes a pre-existing file).

```bash
axil scip status                              # (language, project dir) pairs, indexer presence, file age
axil scip refresh                             # detect every project → run each indexer → ingest all
axil scip refresh --language typescript       # restrict the sweep to one language's projects
axil scip refresh --if-stale                  # skip in <50ms when every index is fresh (≤14d)
axil scip refresh --if-stale --in-background  # spawn detached refresh, return instantly
axil scip refresh --root path/to/project      # scan this tree instead of the DB-derived root
```

`--root` overrides where projects are detected (output `.scip` files still land
next to the database). It defaults to the repo root derived from the DB location
(`<db>/../..`); set it when the database lives outside the project being indexed.
`axil reindex <path>` passes the indexed path through automatically so its proxy
and SCIP layers always cover the same tree.

`refresh` orchestrates an **external** language indexer that must be on your `PATH`
— `rust-analyzer`, `scip-typescript`, `scip-python`, `scip-go`, or `scip-java`. Run
`axil scip status` to see which are installed and the exact install command for any
that are missing; see the [indexer prerequisites table](./code-search.md#generating-the-scip-code-graph)
for the full list.

Polyglot repos are swept in one run. Detection walks subfolders (depth ≤ 4; `node_modules`, `target`, dot-dirs, and gitignored dirs skipped), so a monorepo with `frontend/package.json` and `backend/pyproject.toml` — even with no marker at the root — gets each indexer run from its own project directory. Single-project repos keep writing `.axil/index.scip`; polyglot repos write one `.axil/index-<lang>-<dir>-<hash>.scip` per project (the short hash keeps lossy-slug siblings like `web-ui` / `web.ui` from sharing a file), and a leftover single-file `index.scip` is retired automatically once a full sweep covers every project. A missing indexer binary skips that project with an install hint instead of failing the sweep; an explicit `--language` keeps the old hard-error contract. `--if-stale` is checked per project, and a project whose indexer isn't installed counts as non-actionable so it can't defeat the fast path. A failed ingest removes its `.scip` so the next refresh retries instead of being masked by freshness.

**What an ingest replaces.** An index is the whole truth about its project, so an
ingest makes the graph match it: edges the code no longer has are removed, and so
are symbols nothing refers to any more. Every edge records the project it came
from (the language and the directory from the repository, such as `rust:.` or
`python:clients/python`; the report calls it `source`), and an ingest leaves
other projects' edges alone. What didn't come from an index always stays, above
all what links memories to code. A release changes the version in every symbol's
name; the ingest renames the rows it has, so memories stay linked.

- `edges_added`, `edges_removed`, `entities_removed` and `entities_carried_over`
  in the report say what changed. `axil ingest-scip --dry-run` says it beforehand.
- Use `axil ingest-scip --partial` for an index that covers only part of its
  project, such as one build target. It only adds.
- `refresh` also removes what is left of projects whose files are all gone
  (`removed_projects` in the output).
- A graph from an older version is cleaned by its first refresh. That one takes
  longer than usual. If it is interrupted, the next one finishes it. The file
  does not get smaller by itself; `axil compact` gives the free space back.

**How large a graph can get.** A database takes 10,000,000 edges. An ingest that
would exceed that adds nothing and says so, and `doctor` warns from 80% on
(`edge_limit`). Leaving generated and vendored code out of what is indexed is the
usual way to stay below. An ingest works in memory: one of a generated project
with 2,000,000 edges took about 2.5 minutes and 7 GB of memory on a desktop PC,
and made a graph file of 2 GB
([measurement](https://github.com/FC4b/axildb/blob/main/benchmarks/results/graph-edge-limit-2026-12-24.json)).
Axil 2.3 and earlier took 1,000,000 edges, and do not open a graph with more.

The brain hook (`axil hook run`) calls `axil scip refresh --if-stale --in-background --quiet` when a session starts, so SCIP stays fresh transparently — in polyglot repos this now keeps *every* language's index fresh, not just the first detected one. Lock file at `.axil/scip-refresh.lock` prevents concurrent spawns, however long a build takes. An indexer can take gigabytes of memory, so a build in the background waits while another project of yours is being indexed (`~/.axil/indexer.lock`), and it runs at low priority. One that you start by hand doesn't wait. The child runs under `nohup` to survive parent shell exit. Staleness threshold (14 days by default) matches `axil doctor`'s SCIP warning.

A build in the background is stopped after an hour. When one fails or is stopped, the index and the graph of before stay as they are, and the next sessions don't try again for a day (after a timeout: for as long as an index counts as fresh, if that is longer). `axil scip status` shows such a project with `last_error` and `retry_in_seconds`. `axil scip refresh` tries it at once, without a time limit.

> To refresh the structural proxy index (`axil index`) **and** the SCIP graph in a single call, use [`axil reindex`](./code-search.md#refresh-everything-axil-reindex) — the proxy layer rebuilds in the foreground and the SCIP refresh is spawned in the background, the same machinery described here.
