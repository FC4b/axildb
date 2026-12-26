# Configuration

Axil is configured via `axil.toml` files. Configuration is searched in order:

1. The nearest `axil.toml`, walking up from the database's directory
   (CLI/library opens) or the current directory
2. `~/.config/axil/config.toml` (user config)
3. Built-in defaults

Because the *nearest* file wins, a database can carry its own policy: drop an
`axil.toml` in the same directory as the `.axil` file and it overrides the
project-root config for that database only.

## Example `axil.toml`

```toml
[database]
path = "./memory.axil"
embedding_model = "bge-small-en-v1.5"

[runtime]
max_results = 50

[fts]
default_limit = 10

[healing]
auto_compact = true                      # false = compaction is manual-only
supersede_similarity_threshold = 0.92    # auto-supersede above this similarity

[metrics]
enabled = true

[llm]
endpoint = "https://api.openai.com/v1/chat/completions"
model = "gpt-4o-mini"
# api_key = "..." or set AXIL_LLM_API_KEY env var
```

## Configuration keys

### Database

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `database.path` | string | `./memory.axil` | Default database path |
| `database.embedding_model` | string | `bge-small-en-v1.5` | ONNX embedding model; the vector dimensions follow from it |

The registered models are listed under
[Embedding models](installation.md#embedding-models). `granite-small`
(`granite-embedding-small-english-r2`) is experimental, and the default stays
`bge-small-en-v1.5`. The vector store records the model that built it, so a
switch is caught even between two 384-d models such as granite and
bge-small: commands run without vectors until `axil reembed` rebuilds the
store (see [Switching embedding models](installation.md#switching-embedding-models)).
The 0.65
conflict-candidate floor and the 0.92 `healing.supersede_similarity_threshold`
were tuned on bge-small, and granite's same-table cosines run higher (median
0.80 against 0.66 on Axil's own project memory,
`benchmarks/results/embedding-model-ab-2026-10-15.json`).

### Runtime

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `runtime.max_results` | int | `50` | Default max results |

### Healing

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `healing.auto_compact` | bool | `true` | Allow automatic healing (`axil heal`, session-close auto-heal) to purge expired/superseded records. `false` makes compaction manual-only (`axil compact` / `axil heal --compact` still work). |
| `healing.supersede_similarity_threshold` | float | `0.92` | Auto-supersede fires when a new record's vector similarity to a same-table record exceeds this. Values above `1.0` disable auto-supersede globally. |
| `healing.event_log` | bool | `false` | Capture the durable semantic event log (`recall_delta`). Only in builds with the `event-log` feature; ignored otherwise. |

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `debug.slow_query_threshold_ms` | int | `100` | Queries slower than this are recorded in the slow-query log. |

Like the lifecycle policy below, the supersede threshold, `healing.event_log`
and `debug.slow_query_threshold_ms` are read by the core when a database
opens, from the `axil.toml` nearest the database, so the CLI, the MCP server
and embedded use all apply them.

### Per-table lifecycle policy

For tables where similar-sounding records are **distinct events, not
revisions** — experiment logs, trade autopsies, audit trails — opt out of the
memory-hygiene machinery per table:

```toml
[lifecycle.tables.autopsies]
supersede = false   # new similar records never demote existing ones
decay = false       # importance never decays
compact = "never"   # compaction never purges this table (append-only)
```

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `lifecycle.tables.<t>.supersede` | bool | `true` | Allow any writer — insert-path auto-supersede, `axil detect-conflicts`, the brain pipeline — to mark older records in `<t>` as superseded (and the brain pipeline to dedupe near-identical observations). With `false`, a conflict `detect-conflicts` finds is recorded as a contradiction for review instead. |
| `lifecycle.tables.<t>.decay` | bool | `true` | Allow importance decay for `<t>` (false = infinite half-life). |
| `lifecycle.tables.<t>.compact` | string | `"auto"` | `"never"` = `compact()`/`heal` never delete records from `<t>`, and its records are excluded from "pending cleanup" diagnostics. |

The policy is enforced in the core (`AxilBuilder::build` reads the nearest
`axil.toml`), so CLI, MCP server, and embedded library use all honor it.
To scope a policy to one database in a multi-DB project, place the
`axil.toml` next to that `.axil` file — nearest config wins.

Entries are parsed strictly and **fail safe**. A malformed entry — a wrong
value (`compact = "Never"`; the values are lowercase), a wrong type
(`supersede = "false"`), an unknown knob (`supercede = false`), or a
misspelled section (`[lifecycle.table.<t>]`) — gives that table the most
protective policy (`supersede = false`, `decay = false`, `compact = "never"`)
instead of silently dropping it, while valid entries still apply. Each
problem is printed as a warning when the database opens and reported by
`axil doctor` (check `lifecycle_config`) until the file is fixed. If the
whole file is not valid TOML, every table named in a
`[lifecycle.tables.<t>]` header is protected the same way.

### Possible-contradiction review (optional)

Read only by a build with the `decide` feature, and only used on arm64 (see
[Memory Hygiene](../advanced/memory-hygiene.md#possible-contradictions-opt-in)).

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `decide.review` | bool | `false` | Run the review pass in `axil worker run`: judge new records against their supersede candidates and flag possible contradictions. Never supersedes anything. |
| `decide.tables` | string list | `["decisions", "context", "rules"]` | Tables whose new records are judged; `_`-prefixed tables are skipped. |
| `decide.max_records` | int | `20` | Most records judged per pass, newest first; the rest wait for the next pass. |
| `decide.window_days` | int | `7` | Only records created this recently are judged by a pass. |
| `decide.candidates` | int | `5` | Older records judged against each new one, most similar first. |

A malformed `[decide]` section (a wrong type, a value below 1, an unknown
key) prints a warning and turns review off until it is fixed.

### LLM (optional)

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `llm.endpoint` | string | none | OpenAI-compatible endpoint |
| `llm.model` | string | none | Model name |
| `llm.api_key` | string | none | API key (or `AXIL_LLM_API_KEY` env) |

## Environment variables

| Variable | Description |
|----------|-------------|
| `AXIL_DB` | Override the database path |
| `AXIL_LLM_API_KEY` | LLM API key |
| `AXIL_LOG` | Log level (`error`, `warn`, `info`, `debug`, `trace`) |

## CLI configuration

```bash
# View current config
axil config show

# Set a value (a new embedding model then needs `axil reembed`)
axil config set database.embedding_model bge-base-en-v1.5

# Get a value
axil config get database.embedding_model
```
