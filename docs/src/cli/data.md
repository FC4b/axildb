# Data Commands

## store

Store a record in a table.

```bash
axil --db <DB> store <TABLE> '<JSON>'
axil --db ./db store sessions '{"summary": "Fixed auth bug"}'
```

Options: `--agent <name>`, `--entities '<json array>'`, `--llm`,
`--embed <fields>` (auto-embed text fields), `--code-ref <ref>`,
`--vector '<json floats>'` + `--space <name>` (attach a raw vector in one
shot — see [Vectors & Similarity](./vectors.md); mutually exclusive with
`--embed`)

## ingest

`axil ingest <dir>` stores the text files of a folder as records, cut into
chunks, so that `recall` and `fts` find them:

```bash
axil ingest ./notes                      # md, txt, org and markdown, into `notes`
axil ingest ./handbook --table policies --ext md,csv
axil ingest ./notes --watch              # again every 2 seconds
```

Run it again after files change. New and changed files are stored, unchanged
ones are skipped, and a changed file's new chunks replace its old ones. The
records say what is stored, so this also holds without
`ingest.state.json`, which only saves reading unchanged files again.

- A database that `ingest` creates gets the same engines as `axil init`
  creates, except those `axil.toml` turns off.
- Chunks of a file that is gone from the folder stay, and the report counts
  them (`files_gone`). `--prune` removes them, unless the folder has no files
  at all: that is what an unplugged drive looks like.
- `--force` stores every file again, for a new `--chunk-bytes` for example.
- It reads UTF-8 text. The report names text files it could not read
  (`unreadable`) and counts documents of other kinds, such as PDF and Excel
  (`files_other_kinds`).

`ingest` is for notes, which become part of the memory. For questions about
documents, PDF and Excel among them, use [`axil files`](./files.md).

## query

Filter a table by field predicates — range and equality filters over the
record's top-level JSON fields.

```bash
axil --db <DB> query <TABLE> --where "oos_sharpe > 0.3 AND family = 'meanrev'"
axil --db <DB> query autopsies --where "trades < 30" --order-by created_at --direction desc
axil --db <DB> query t --where "note contains 'timeout'" --limit 20
```

The `--where` grammar:

- One string may hold several conditions joined by `AND` (case-insensitive);
  an `AND` inside a quoted value does not split it. Repeating `--where`
  composes the same way — everything ANDs. `OR`, parentheses, and nested
  dot-paths are not supported.
- Each condition reads left to right: field, then operator, then value.
  Operators: `=` (or `==`), `!=`, `>`, `<`, `>=`, `<=`, and the word operator
  `contains` (substring for strings, membership for arrays). Because the
  operator is found by position, operator characters inside the value are
  literal: `url contains ?q=1` matches the substring `?q=1`.
- Unquoted values are typed by JSON rules (`0.3` compares numerically,
  `true`/`false`/`null` as themselves); single- or double-quoted values are
  always strings. Numbers compare numerically, never lexicographically.
- A quote starts a quoted value only as the value's first character; an
  apostrophe anywhere else is literal, so `name=O'Brien` needs no quoting.
- Malformed input errors instead of silently matching nothing: an
  unterminated quote is rejected, text after a closing quote other than
  `AND` is rejected, and an unquoted value like `5 oops` (a scalar followed
  by trailing text — usually a missing `AND`) asks you to quote it or split
  the conditions.

Also accepted by `list` and `explain`.

## agg

Aggregate over a table: `count`, `avg`, `min`, `max`, `sum`, with optional
grouping and the same `--where` grammar as `query`.

```bash
# Kill-reason histogram
axil --db <DB> agg autopsies --count --group-by kill_reason

# Average IS→OOS Sharpe decay per strategy family, survivors only
axil --db <DB> agg autopsies --avg sharpe_decay --group-by family \
    --where "oos_sharpe > 0"

# Exact trial accounting (deflated-Sharpe style): count everything, even archived
axil --db <DB> agg autopsies --count --include-archived
```

Metric flags repeat (`--avg a --avg b --min c`). Output is a stable envelope:

```json
{"table": "autopsies", "group_by": "kill_reason",
 "groups": [{"group": "drawdown", "count": 3, "avg_sharpe_decay": -0.42, "skipped": 0}],
 "total_rows": 3}
```

Rows whose field is missing or non-numeric are skipped for that metric and
counted per group in `skipped`; a group with no numeric samples renders the
metric as `null`. Records archived by memory pressure are excluded unless
`--include-archived` is set. The same aggregation is available in AxilQL as
the [`AGG` statement](./axilql.md) and over MCP as the `aggregate` tool.

## get

Retrieve a record by ID.

```bash
axil --db <DB> get <ID>
```

## list

List all records in a table.

```bash
axil --db <DB> list <TABLE>
axil --db <DB> list <TABLE> --limit 10
```

## delete

Delete a record by ID.

```bash
axil --db <DB> delete <ID>
```

## update

Update a record's data.

```bash
axil --db <DB> update <ID> '<JSON>'
```

## tables

List all tables with record counts.

```bash
axil --db <DB> tables
```

## legacy alias

`axil insert` remains available as a compatibility alias for `axil store`.

```bash
axil --db ./db insert context '{"type": "architecture", "summary": "..."}'
```
