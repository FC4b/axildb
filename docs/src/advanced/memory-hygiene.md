# Memory Hygiene

Long-running Axil databases drift: records get superseded, vector
deletes leave orphans in the HNSW graph, FTS schema changes leave the
old index behind, redb fragments after many writes. This page
documents the maintenance toolkit and when to use each piece.

## The toolkit at a glance

| Command | What it does | Run when |
|---------|--------------|----------|
| `axil doctor` | Health check that changes no memories | Anytime — fast |
| `axil compact` | Purge expired/superseded records, clean orphans | DB feels bloated, after large deletes |
| `axil heal [--reindex] [--orphans] [--dry-run]` | Compact + rebuild drifted companions | After crash, schema change, or `doctor` flags issues |
| `axil maintain [--if-stale] [--dry-run]` | Opportunistic, time-gated snapshot + health-report (additive only) | Auto-fired by the brain hook; never needs cron |
| `axil health-report [--brief] [--save] [--compare]` | Full health snapshot + trend tracking | Weekly / before releases |
| `axil snapshot` | Capture current metrics for trend tracking | Cron'd hourly/daily for trends |
| `axil trends [--days N]` | Show metric history | When investigating regressions |
| `axil detect` | Run deferred problem detectors | Anytime — surfaces issues `doctor` doesn't |
| `axil session-heal` | End-of-session: replay captured failures, auto-fix | Session-close hook job, after every session |
| `axil branch create <name>` | Atomic point-in-time copy | Before risky operations |

## `axil doctor` — health check

Runs a battery of checks and prints a structured report. It changes no
memories, but it opens the database for writing, as nearly every command
does: that repairs a file not closed cleanly and converts a table index
still in the legacy layout. It does neither while the agent hooks run an
axil that may not open the database afterwards; see
[Builds from before the keyed table index](../getting-started/installation.md#builds-from-before-the-keyed-table-index).
Covers:

- Companion file presence + consistency
- Vector dimension mismatch (embedder vs index)
- SCIP index freshness (if a code repo)
- Indexer staleness (files changed since last index)
- Orphaned edges / vectors / FTS entries
- Recent error/healing history

Use `axil doctor` as the first step when something feels off. It tells
you which heavier tool to reach for next.

## `axil compact` — purge + orphan cleanup

`db.compact()` does three things:

1. Purges records with expired `valid_until` timestamps
2. Hard-deletes superseded records in your own tables
3. Cleans orphaned edges, vectors, and FTS entries (those pointing at
   record IDs that no longer exist)

Skipped: pinned records, records with importance ≥ 0.8, and every record
in a table configured `compact = "never"` (see below). Superseded records
in `_`-prefixed system tables are kept: there the supersede marker is
version history — `SemanticMemory::history` and `supersede_chain` return
those facts, and belief-revision explanations follow them — not garbage
(expired records in those tables are still purged). Returns a
`CompactReport` showing counts cleaned. Cheap to run on a healthy DB —
most cleanup paths short-circuit when there's nothing to do.

Compaction also runs *automatically*: the end-of-session heal pass
(`axil session-heal`, run when the brain hook closes a session) and bare `axil heal` both
compact whenever any expired or superseded records exist. Set
`[healing] auto_compact = false` to make compaction strictly manual —
automatic healing then reports what is pending instead of purging, and
only an explicit `axil compact` / `axil heal --compact` deletes.
Orphan cleanup (dangling edges/vectors/FTS entries) still runs either
way — it repairs referential integrity and never deletes records.

After the purge, `axil compact` (the command, not `db.compact()` or
`axil heal --compact`) closes the database and compacts the graph file,
`memory.axil.graph`, when at most 40% of the disk it takes up holds data,
as after many edges were deleted. The output's `graph_file` object reports
the file's length (`size_bytes_*`, what `ls` shows) and disk use
(`disk_bytes_*`, what `du` shows) before and after, or why it was
skipped. The threshold is there because redb doubles a packed file's
length when it closes it: compacting a mostly full file gives back little
disk and leaves it longer (see `axildb::graph::compact_graph_store`).
Compaction needs the file to itself, so while another process has it
open (an MCP server, a hook) it is skipped and reported as such.

## What supersession catches

On insert, a record at similarity ≥ `healing.supersede_similarity_threshold`
(default 0.92) to a same-table record marks the older one superseded. That
collapses near-duplicates and restatements. Real updates ("we dropped the
Intel Mac target" after "releases ship six targets") score much lower —
median ~0.77 under bge-small on the labeled update pairs in
`benchmarks/typed-decisions` — so insert never retires them.

`axil detect-conflicts <id>` looks further: it nominates same-table
candidates down to cosine 0.65 (`Axil::supersede_candidates`; the true
predecessor is among the top 5 for 75–87% of labeled update pairs) and a
rule judge decides — shared entities plus a negation on one side only. The
rule never retired a still-valid record in those sets, but it catches only
1–10% of real updates, so treat supersession as near-duplicate collapse.
The opt-in model judge below flags more of them, for review only.

## Possible contradictions (opt-in)

A build with the `decide` feature (`cargo install axildb --features decide`)
adds a second judge that only suggests. `nli-deberta-v3-xsmall-qint8`, a
small local NLI cross-encoder, reads each new `decisions`, `context` or
`rules` record against the same supersede candidates, as (older, newer), and
scores how likely the newer one replaces, updates or contradicts the older.
At or above its calibrated threshold it writes a `possibly_contradicts` edge
(newer → older) carrying the score, threshold, model and calibration, and
every judged pair, flagged or not, is logged in `_contradiction_reviews`. It
never supersedes, hides or edits a record.

Turn it on per project. The model is a 96 MB download, pinned by Hugging
Face revision and sha256, that never happens on its own:

```bash
axil contradictions model --download
```

```toml
# axil.toml
[decide]
review = true
```

The keys and their defaults are in
[Configuration](../getting-started/configuration.md#possible-contradiction-review-optional).

**Which machines.** Only ones with an arm64 processor, such as a Mac with
Apple silicon: that is where the model was measured. On x86-64 it gives other
scores. On a Ryzen 7 5800X none of the 12 pairs it should flag were flagged
(`benchmarks/results/typed-decisions-u1-x86-2026-12-26.json`), so there Axil
refuses to download or run it, and `axil contradictions` says that new records
are not judged. Reading and closing flags works everywhere.

**Where it runs.** Loading the model is too slow and too heavy for a
foreground command. On a quiet M1 Pro a fresh process took 0.74–1.27 s to
load it (median 0.80 s) and peaked near 430 MB of memory footprint; once
loaded, a pair takes about 19 ms (p50) and 26–31 ms (p95)
(`benchmarks/results/typed-decisions-u1-where-it-runs-2026-10-14.json`; under
heavy load from other jobs the same load took 2.3–4.8 s). So it never loads
in a hook (hooks run under kill timeouts) or in `axil store`. The pass runs in
`axil worker run`, which the hook drainer starts in its own detached process
when a session closes: it judges the records from the last 7 days that were
not judged yet, newest first, up to 20 a pass, and loads the model only when
one is due. `axil contradictions run` runs the same pass on demand. A pass
over 40 new records took about 10 s and peaked near 555 MB of footprint with
the embedder it also loads for candidates, where the worker without review
took 0.2 s and 20 MB (those two runs shared the machine with other jobs,
at a load average of 21–36 on 10 cores). A
long-lived host would pay the load once but keep the model resident, which a
once-per-session pass does not need.

**What an agent sees.** While flags are open, `axil boot` shows one line
under `## Review` with the count. `axil contradictions` lists each pair with
both texts and the score; `accept <newer> <older>` marks the older one
superseded through the normal supersede rules (pins and `supersede = false`
still hold), `dismiss <newer> <older>` closes a flag where both hold, and
`log` shows every judged pair. A flag also closes when the older record is
superseded some other way.

**What to expect.** On the held-out U1 pairs the shipped threshold flags 2.1%
of the pairs that still both hold (2 of 94) and 18.9% of the real updates
(10 of 53), so most updates go unflagged
(`benchmarks/results/typed-decisions-u1-calibration-2026-10-04.json`).
Through the full candidate path it flagged 9 of 20 repo-style updates
against the rule judge's 2, one of 20 still-valid pairs, and about one other
candidate for every two new records; it flagged 1 of 69 LongMemEval
conversation-turn updates
(`benchmarks/results/typed-decisions-u1-review-edge-full-path-2026-10-14.json`).
Read a flag as a prompt to compare two records, not a verdict. Like every
edge, a `possibly_contradicts` edge also counts toward recall's
graph-proximity signal when both records are recall candidates.

## Append-only tables — `[lifecycle.tables.<t>]`

Auto-supersede assumes similar text means *a newer revision of the same
fact*. That is wrong for experiment logs, trade autopsies, and audit
trails, where hundreds of similar-sounding records are **distinct events
that must all survive** (counting every trial, keeping lineage parents
resolvable). Give those tables append-only semantics:

```toml
[lifecycle.tables.autopsies]
supersede = false   # never demote records in this table
decay = false       # importance never decays
compact = "never"   # compact()/heal never delete from this table
```

`compact = "never"` also covers time-series downsampling (the bare
`axil heal` retention purge): protected tables are neither summarized
nor deleted when records age past `full_retention_days`. Protected
records are likewise excluded from the "pending cleanup" counts, so
`doctor` and `session-heal` don't nag (or auto-heal) about records that
are kept by design. The policy is enforced inside the core
insert/compact/downsample paths, so CLI, MCP, and embedded use all
honor it. Every writer that marks a record superseded — insert-path
auto-supersede, `axil detect-conflicts`, the brain pipeline — goes
through one core path (`Axil::mark_superseded`) that checks the policy,
so `supersede = false` alone is enough to keep a table's records live;
`detect-conflicts` records a contradiction for review instead. To scope
it to a single database in a multi-DB project, put the `axil.toml` next
to that `.axil` file — the nearest config wins.

A typo in a policy entry fails **safe**: the table gets the most
protective policy (never supersede, decay, or compact) and `axil doctor`
reports the problem, rather than the entry being dropped and the table
quietly losing its protection. See
[Configuration](../getting-started/configuration.md#per-table-lifecycle-policy).

## `axil heal` — compact + rebuild

The heavier sibling of `compact`. Used when companion files drift from
their canonical records (after crashes, schema migrations, or manual
file mucking).

| Flag | Effect |
|------|--------|
| `--compact` | Just compact (as `axil compact`, but without compacting the graph file) |
| `--reindex` | Rebuild all indexes from the canonical records |
| `--orphans` | Clean orphaned companion entries only |
| `--dry-run` | Print what would be fixed, change nothing |

`axil heal --reindex` is the recovery command — re-embeds every
indexed record, rebuilds FTS from record text, regenerates graph
edges. Slow (it's effectively a full re-index), so run it deliberately
after `doctor` confirms a real problem.

> **Concurrent reads warning** — like `axil index --full`, `heal
> --reindex` clears and rebuilds index tables. Do not run it during an
> active agent session: queries against the partially-rebuilt indexes
> can return incomplete results until the rebuild finishes. Quiesce
> writers and pause read clients, or schedule it between sessions.

## `axil health-report` — comprehensive health + trends

Produces a richer report than `doctor`:

```bash
axil health-report                    # full JSON report
axil health-report --brief            # one-line summary
axil health-report --save             # store the report as _health_reports
axil health-report --compare          # diff against last saved report
```

The `--save` / `--compare` pattern is the trend mechanism: save a
report weekly, compare to see if scoring is drifting up or down over
time.

## `axil snapshot` — metrics snapshot for trends

**This is a metrics snapshot, not a data snapshot.** It records the
current values of internal counters and latency histograms into a
trend-tracking table so `axil trends` can chart drift over time.

```bash
axil snapshot                  # one-shot capture
axil trends --days 30          # chart the last 30 days
```

For a *data* snapshot (atomic copy of the database files), use
`axil branch create <name>` instead.

## `axil detect` — deferred problem detectors

Detectors that are too expensive to run inside `doctor` live here.
Currently:

- Stale sessions (sessions that opened but never closed)
- Slow query log analysis
- Storage growth anomalies
- Embedding drift (when the model changed under the index)

Run periodically; usually surfaces issues that auto-fix on the next
heal.

## `axil session-heal` — end-of-session auto-fix loop

The brain hook captures axil command failures and empty-result misses
to a per-session JSONL file, and runs `session-heal` on it when the
session closes. `axil session-heal` reads that file,
runs `detect_problems()`, applies auto-fixable repairs (compact /
reindex / orphans), classifies misses (e.g. empty `code-search` →
suggests reindex), and writes a `_heal_log` row so the next session
sees what was fixed.

This is the closed-loop: the agent's own failures become the input to
the next session's repair pass.

## Backup & restore

There is no `axil dump` command, and **Axil has no atomic backup
mechanism today**. All three options below require that you quiesce
writers first — otherwise the backup may capture a mixed-time view
across `memory.axil` and its companions.

1. **Quiesce + `axil branch create backup-YYYY-MM-DD`** — sequentially
   copies the main `.axil` and each companion file via `fs::copy`. No
   internal locking or snapshot, so concurrent writers can interleave
   between copies and produce an inconsistent branch. Safe when nothing
   else is writing.
2. **External tools** (rsync, restic, etc.) — copy the explicit file
   list (`memory.axil` + each companion) while no writer is active.
   See [Storage Model](../concepts/storage.md#portability--what-to-copy)
   for the file list.
3. **Snapshot filesystems** (ZFS, Btrfs) — take a filesystem snapshot
   covering the DB directory. This is the only option that's truly
   atomic without quiescing writers, because the filesystem layer
   provides the snapshot boundary Axil doesn't.

A real online-snapshot command is on the roadmap; until then prefer
option 3 if your filesystem supports it.

## `axil maintain` — opportunistic, time-gated maintenance

The daily/weekly cadence below does **not** require a wall-clock cron.
`axil maintain --if-stale` runs each task only when its cadence has
elapsed since the last run (tracked in the `_maintenance_runs` table),
so it's cheap to fire on every session start:

| Task | Cadence key (in `[maintenance]`) | Default |
|------|----------------------------------|---------|
| `snapshot` (trend metrics) | `snapshot_every` | `24h` |
| `health-report --save` | `health_report_every` | `7d` |
| Embedding ahead for recall | `recall_vectors_every` | `1h` |
| Linking new memories to the code they name | `name_links_every` | `24h` |
| Packing a mostly empty graph file | `graph_file_every` | `24h` |

Embedding ahead embeds the text of your newest 10,000 memories that recall would
otherwise embed while you wait for its answer
([query-time chunking](./retrieval-pipeline.md#step-4c--query-time-chunking-qtc)).
A run stops after about a minute and the next one goes on from there. The
database is closed while the model runs, so other commands can use it. In the
daemon, where it stays open, a run stops after about 2 seconds.

If an index run was stopped before it had made all vectors of the code, `maintain`
starts a process that goes on with them (reported as `code_vectors`). It has no cadence:
there is nothing to do once all are made
([source-code index](./indexing-and-scale.md#source-code-index)).

An index of the code that an older version made doesn't have the words of every place
stored for [search by words](../cli/code-search.md#asking-a-question). `maintain` adds them
once (reported as `code_words`).

The links are for [`recall-for-entity`](../cli/code-search.md) and
`recall-for-file`. Every ingest of a code index makes them too, but only for the
memories there are by then.

A refresh of the code graph can leave the `.graph` file mostly empty. When no more
than 40% of it is in use, `maintain` gives the rest back to the filesystem. Unlike
`axil compact` it deletes no records. The daemon keeps the file open, so it leaves
this to a run without it, and reports it as skipped.

The brain hook fires `axil maintain --if-stale --in-background --quiet`
once per session, when the agent first ends a turn, so the cadence is
**automated for agent use with no cron**. (Not when the session starts: the
first prompt needs the database then.) `--in-background` re-execs a detached child —
the lock at `.axil/maintain.lock` is claimed atomically (`O_CREAT|O_EXCL`)
so two concurrent fires can't double-spawn — and it never blocks the
agent; `--dry-run` prints what would run without doing it. An explicit
`axil maintain` (no `--if-stale`) runs every eligible task immediately.

**Only safe, additive tasks auto-run.** Destructive maintenance is
deliberately excluded: downsampling **purges** records past the
retention window, and `heal --reindex` clears/rebuilds indexes — both
stay explicit via `axil heal`, never fired by the hook. Disable the
opportunistic trigger entirely with `[maintenance] auto = false` (then
`--if-stale` is a no-op; explicit `axil maintain` still works).

## A recommended cadence

For a working agent memory DB:

- **Every session end**: `axil session-heal` (the brain hook queues it when a session closes)
- **Opportunistic (automatic via the brain hook)**: `axil maintain
  --if-stale` covers the daily `snapshot` and weekly `health-report
  --save` below — no cron needed when the hook is installed
- **Daily** (if you're *not* using the hook): `axil snapshot` (cron) for trend data
- **Weekly** (if you're *not* using the hook): `axil health-report --save --compare`
- **On demand**: `axil doctor` whenever something feels off; `axil heal
  --reindex` only when doctor flags drift

For a heavy-churn DB (lots of inserts/deletes):
- Lower `[healing] compact_expired_threshold` / `compact_superseded_threshold`
  so `doctor` flags cleanup pressure earlier
- Add `axil compact` to a daily cron
- Snapshot to a branch before bulk imports

For an append-only DB (experiment logs, audit trails):
- Set `[lifecycle.tables.<t>] supersede = false` + `compact = "never"`
  for the append-only tables, or `[healing] auto_compact = false` to make
  all compaction manual

## See also

- [Storage Model](../concepts/storage.md) — what each file holds
- [Indexing & Scale](./indexing-and-scale.md) — when to re-index source code
- [Branching](./branching.md) — full branch lifecycle
- [Diagnostics CLI Reference](../cli/diagnostics.md) — command flags in detail
