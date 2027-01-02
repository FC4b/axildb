# Code Search

Code-aware retrieval over a project that has been indexed with
`axil index`. These commands query `_idx_code_proxies` (structure-aware
proxies for files / symbols / sections) plus the SCIP code-graph when
present.

For a deep dive on the retrieval pipeline behind these, see
[Retrieval Pipeline](../advanced/retrieval-pipeline.md). For when to
re-index and how it scales, see [Indexing & Scale](../advanced/indexing-and-scale.md).

## Generating the SCIP code-graph

The `--trace-graph` / cross-reference features above need a **SCIP index**
(call/reference/implements edges). One command generates *and* ingests it:

```bash
axil scip refresh        # detect language(s) → run the indexer → ingest, in one step
axil scip status         # what's detected, which indexers are on PATH, file age
```

> **One call for both layers:** [`axil reindex`](#refresh-everything-axil-reindex)
> rebuilds the structural proxy index (what `code-search` queries) **and** the
> SCIP graph together — use it when you just want "make my code-knowledge
> current" without remembering two commands.

**Is it automatic?** Mostly, yes:

- `axil install --claude-code --bootstrap` builds the initial index at install time.
  Code can be searched by its words when the command ends. The vectors for search by
  meaning follow in the background
  ([how long it takes](../advanced/indexing-and-scale.md#the-first-index-of-a-project)).
- The brain hook then runs `axil scip refresh --if-stale --in-background --quiet` when
  each session starts — opportunistic, non-blocking, and a no-op
  (<50ms) when the index is fresh (≤14 days old).

**The one prerequisite:** `scip refresh` orchestrates an *external* indexer that
must be on your `PATH`. If it's missing, that language is skipped with an install
hint (no error) — so auto-refresh only kicks in after you've installed the
indexer for your language once:

| Language | Indexer binary | Install |
|----------|----------------|---------|
| Rust | `rust-analyzer` | `rustup component add rust-analyzer` |
| TypeScript / JS | `scip-typescript` | `npm install -g @sourcegraph/scip-typescript` |
| Python | `scip-python` | `pipx install scip-python` |
| Go | `scip-go` | `go install github.com/sourcegraph/scip-go/cmd/scip-go@latest` |
| Java | `scip-java` | `brew install sourcegraph/scip/scip-java` |

Run `axil scip status` or `axil doctor` to see which indexers are present and the
exact install command for any that are missing. SCIP is **optional** — `code-search`
and `code-context` work on the `axil index` proxy layer alone; SCIP just adds the
graph edges that power `--trace-graph` and `recall-for-entity`. Full reference:
[Diagnostics → scip](./diagnostics.md#scip).

## Refresh everything: `axil reindex`

Code-knowledge lives in two layers — the **structural proxy index** (`axil index`,
what `code-search` queries) and the **SCIP graph** (`axil scip refresh`, the
call/reference edges). `axil reindex` refreshes both in one call so you don't
have to run — or remember — two commands.

```bash
axil reindex            # proxy index (incremental, foreground) + scip refresh --if-stale (background)
axil reindex --full     # full proxy rebuild + unconditional scip refresh
axil reindex --no-scip  # proxy index only (skip the graph)
axil reindex --wait     # block until the SCIP refresh finishes (foreground)
```

By default the proxy index runs in the **foreground** (fast, incremental) and the
heavier SCIP refresh is **spawned in the background** — so the command returns in
seconds and the graph edges become current a moment later. Pass `--wait` when you
need the graph guaranteed up to date before the command returns (e.g. a deliberate
pre-work refresh).

### Flags

| Flag | Default | Effect |
|------|---------|--------|
| `[PATH]` | `.` | Project directory to index |
| `--full` | off | Force a full proxy re-index **and** an unconditional SCIP refresh (skip incremental + staleness detection) |
| `--no-scip` | off | Only rebuild the proxy index; skip the SCIP graph refresh |
| `--wait` | off | Run the SCIP refresh in the foreground and block until it finishes, instead of spawning it in the background |

The output is a combined JSON object — `proxies` (the index result) and `scip`
(the refresh status: `spawned`, `skipped`, or the full ingest report under
`--wait`). SCIP still requires its [external indexer](#generating-the-scip-code-graph)
on `PATH`; when one is missing, `reindex` still rebuilds the proxy layer and the
`scip` block reports the skip.

> When to use which: reach for `axil reindex` for the everyday "refresh my
> code-knowledge" sweep; drop to `axil index` or `axil scip refresh` when you want
> to refresh exactly one layer (e.g. `axil scip refresh --language typescript`).

## `code-search`

Find file/symbol/section proxies matching a query. Compact, token-efficient
output suitable for agent context injection.

```bash
axil code-search "auth timeout" --top-k 5
axil code-search "WriteBuffer" --top-k 3 --trace-graph
axil code-search "RRF fusion" --json
```

### What is in the index

- Files, and the functions and types in them (Rust, TypeScript, JavaScript,
  Python; other languages have their files only). Each has its name,
  signature and description, but not its code.
- A method has the name of its type too: `Store::open` in Rust, `Store.open` in
  Python, TypeScript and JavaScript.
- In TypeScript and JavaScript also the functions that an object or an assignment
  gives a name: `routes.remove` of `const routes = { remove() {…} }`,
  `Server.listen` of `Server.prototype.listen = function …`, `close` of
  `exports.close = …`. The functions inside another function are there only if that
  one has 100 lines or more (`setup.patch`).
- Private functions and types too. They are found by their names and words;
  no vector is made for them, so they cost little time and public ones rank
  first. `index_private = false` under `[index]` leaves them out.
- The sections of Markdown and of settings files (TOML, YAML, and JSON such as
  `package.json`, `tsconfig.json`, `*.config.json` or any in the root folder).
  Other JSON files hold data, and are left out.
- Not constants, fields, variables, or the unit tests inside a Rust file.

An update of Axil that changes this list builds the index again on the next
`axil index`.

### Searching for one name

A query that is one name (`parse_config`, `URLResolver`, `Pool::get`) asks where
that name is. The answer holds what has this name, then similar names, and
nothing that is only related in meaning. For `Pool::get` or `Pool.get`, the `get`
of `Pool` comes before any other `get`. When nothing has the name, the first line
says so:

```
(no function or type named 'parse_config_file' is indexed; constants, fields and variables never are, so search the text for it. Similar names:)
src/config.rs:88 parse_config — matched via full-text proxy
```

With `--json` and in the MCP tool, an unknown name gives the similar names, or
`[]`. `--trace-graph` doesn't filter by name.

### Asking a question

For a query of several words, the first search is for the words themselves, in
the names, paths, signatures and descriptions of the index. Names count as the
words they are made of, and simple English endings don't matter: "where is the
session cookie saved?" finds `SessionCookieStore.save`. A function or type whose
own name begins with a capital letter (mostly a type), whole files, settings (JSON, TOML, YAML), type declarations
(`.d.ts`), and code in folders such as `scripts`, `tools`, `docs` and `website` rank
lower. So do documentation, tests, and the folders for examples, demos, mocks and
benchmarks, unless the query is about documentation or about tests, demos, mocks or
benchmarks. This needs no embedding model. It goes through the words of every place, which
an index run stores ready for it, so it is quick in a very large project too. An index made
by an older version gets them with the next `axil index` or `axil maintain`. Until then one
of more than 40,000 entries is searched the old way only, and no code is shown at a prompt.

These hits are the answer if the best one has a word of the query in its name
and one of these is true:

- it has at least two of the query's words, and they are half of the query or
  more. A rare word counts for more than a common one. Of a query of two or three
  such words it must be three quarters
- it has four of the query's words or more
- it has three, and the query has all the words of its own name (two or more)

If not, the search goes by meaning and full text. Words such as "how" and "where"
don't count, nor does a word that most of the index has, such as the project's
name in every path.

If the query has sentences with a question mark, only these are searched for. So a
story before the question, a pasted log or a wish such as "answer in two
sentences" does no harm. Of a text without a question that has more than 32 words
that count, only the last sentences are searched for.

### Questions in other languages

A question in Chinese, Japanese, Korean, Thai, Russian, German, French, Spanish or
Portuguese is searched for with the English words that code has for it, in
`axil code-search` as in the hints at a prompt. "关闭下拉菜单", "Закрыть выпадающий список"
and "Das Dropdown schließen" all find `closeDropdown`.

- The words come from lists in the program, with about 3,500 English words each that are
  common in the names of public projects. No model and no service is asked
- Often several words fit, such as `select`, `choose` and `pick`. Then the one is taken
  that the most files of the project have
- Names, paths, and what stands in backticks stay as they are
- A word that isn't in the list, such as a term of your trade, is searched for only if the
  project has it. So "กระทบยอด" doesn't find `reconcile`. The English word in the question
  helps then: "reconcile ทำที่ไหน"
- English questions get the same answers as before

Of 1,383 bug reports that people wrote in Chinese or Japanese for 16 public projects, this
many got code at the prompt, and this many a right place, which is a function that the
repair changed:

| | Axil 4.14.0 | now | the same titles in English |
|---|--:|--:|--:|
| Only the title: code shown | 23 % | 68 % | 69 % |
| Only the title: a right place | 12 % | 29 % | 31 % |
| Title and text: code shown | 59 % | 88 % | |
| Title and text: a right place | 29 % | 40 % | |

An agent [makes fewer calls](../advanced/context-economics.md#questions-in-chinese-and-japanese-2027-01-02)
with them, too.

For the other languages there is only a weaker test: 330 titles that were written in
English, translated by a language model. A right place was shown for so many:

| | English | zh | ja | ko | th | ru | de | fr | es | pt |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| Axil 4.14.0 | 32 % | 20 % | 18 % | 14 % | 26 % | 21 % | 20 % | 22 % | 17 % | 19 % |
| now | 32 % | 30 % | 30 % | 33 % | 31 % | 31 % | 29 % | 31 % | 30 % | 29 % |

The same kind of model wrote the word lists, so questions of people can do less well. More
prompts about no code, such as "commit this" or "thank you", get some now: 5 to 11 in 100,
by language, where it was 0 to 6, and is 9 in English. Data:
[`benchmarks/results/other-languages-2027-01-02.json`](https://github.com/FC4b/axildb/blob/main/benchmarks/results/other-languages-2027-01-02.json).

### Code hints at a prompt

The prompt hook searches for the same words, but looks closer. It reads the code of
the 40 best places and searches it too, which `axil code-search` doesn't do. So "how
is a password hash upgraded at login?" finds `check_password`, though its name and
description don't speak of an upgrade. Of a file that changed since the last index
run, the code isn't read. A long function counts for a little more than one of a few
lines, and so does a function or type if another one in its file fits as well.

A prompt can be a whole bug report, or have a log pasted in it. All of its words
count, but not equally:

- A word that the text repeats counts for more
- So does one in the title, which is the first line with two words that count, and
  one in a question or, if there is none, in the last sentences
- A function or type named in the prompt (`parse_config`, `URLResolver`, `Pool::get`,
  but not a plain word such as `Session`) counts nearly as much as a rare word, unless
  more than three places have that name. `os.path.join` doesn't count for a `join` of the
  project: before a plain word must stand its type or module
- So does a line, as compilers, traces and links write it: `src/cart.rs:12`,
  `cart.py", line 12`, `cart.js#L12`. A line in a package of others
  (`node_modules/react/src/index.js:9`) counts only if that package is this project

From the second line on, some things don't count, because forms for bug reports are full
of them: a hidden comment that begins its line (`<!-- … -->`), ticked lines (`- [x] I
searched for similar reports`), and web addresses, except right after a quotation mark.
Of a link to a file in a repository (`…/blob/main/src/cart.rs#L12`) and of an address
with a file and a line (`http://localhost:5173/src/cart.ts:12:5`), the file and the line
stay.

If the prompt has more than 24 words that count, the 24 that say most are searched
for, of those that the index has in a name, a path or a description.

Most prompts that are about no code should get none, so there is none unless the best
place meets all of these:

- Its words are worth at least 0.68 of a word that only this place has, or 0.98 if
  none of them is in its name
- In a prompt of up to 16 words that count, they are at least 0.2 of what all its words
  are worth. If such a prompt is no question, the limits above are 0.85 and 1.02: "commit
  the changes with a good message" has words of some function, too. If it has fewer than
  four words that count, such as "which files did you change?", the limits are 1.2 times
  as high. This rule doesn't count for a place that the prompt names
- It stands out: its score is at least 1.15 times that of the fourth best place in
  other files. If places all over the project fit about equally, the words don't say
  which is meant

In a project with fewer than 800 places in the index (functions, types, files, and
sections of documentation and settings), a smaller part of a short prompt is enough: 0.1
instead of 0.2 with 100 places or fewer. In between, it grows with the project. Most words
of "a cart that was shown in euro has a wrong total" are in no file of a small shop, and
that says little there.

If there is none, and the project has at least six of the words searched for, an agent
with Axil's instructions is told so in one line: "Axil has searched the code for this
prompt: no place stands out, and `axil code-search` would find no more." Without it, the
agent searched for the same words again ([what the line
saves](../advanced/context-economics.md#when-no-place-stands-out)). Of 86 bug reports for
which no place stood out, 82 have six such words; of the prompts about something else, such
as "commit the changes", 9 in 100 do.

At most five places are shown, and none with less than half of the best score. In a
prompt of up to 32 words that count, a named function or type, or the one at a
written line, is shown in any case, and first.

How well this works was measured on texts whose right answer is known: the functions
that were changed for them.

| Texts | Blocks shown | With a right place | The same with Axil 4.10.0 |
|---|---|---|---|
| 156 bug reports of TypeScript, JavaScript and Rust projects, not used in making the rule | 125 | 73 | 69 of 116 |
| 273 bug reports of such projects | 220 | 98 | 92 of 202 |
| 71 bug reports of eleven Python projects | 65 | 40 | 40 of 64 |
| 409 bug reports of eight Python projects | 393 | 235 | 232 of 383 |
| 2,482 commit messages of six TypeScript and JavaScript projects | 1,942 | 1,395 | 1,288 of 1,720 |
| 1,965 commit messages of six Rust projects | 1,661 | 1,093 | 1,054 of 1,542 |
| The titles of 1,154 issues of eleven other projects with 800 places or more | 792 | 488 | 420 of 653 |
| The same issues, title and text | 1,041 | 641 | 624 of 1,002 |
| The titles of 589 issues of 21 projects, from the time when they had fewer than 800 places | 290 | 142 | 136 of 266 |
| The same issues, title and text | 493 | 264 | 257 of 471 |
| 1,089 commit messages of 24 such projects | 425 | 299 | 296 of 420 |
| 90,946 times a prompt that is about no code, such as "write a short summary for my boss", in all of these projects | 5,059 | | 3,039 |

Of the 156, the first place shown was a right one for 51. So for a bug report, take a
block as a first guess: 52 of the 125 had no right place in them. An agent still [made
fewer calls](../advanced/context-economics.md#the-whole-use-before-2026-12-30)
with such blocks. Of the 304 beside a title in the larger projects, 158 had a place in a
file that the repair changed.

The Python bug reports are those of [SWE-bench Verified](https://www.swebench.com/)
whose repair changed a function. The others are of
[SWE-bench Multilingual](https://www.swebench.com/multilingual.html). A block can be
of use without a changed function in it, so this is no measure of how many are useful.

### The code beside a prompt

The prompt hook shows the code itself, not only its place, so the agent needn't
open the file for it:

````
<context source="axil">
  # Relevant code, as it is in the files now
  [code] src/session.py:12-15 SessionStore.save
  ```
    def save(self, session):
        """Keep the session for the next request. …"""
        self.backend.set(session.id, session.data)
  ```
  [code] src/session.py:40-131 SessionStore.load
</context>
````

- At most 1,500 tokens of code come with one prompt (estimated at 4 bytes per
  token). A function that doesn't fit is shown by its place alone, as the second
  one above
- The code is read from the file at that moment, and only from a file that the index
  has as it is. If it changed since the last index run, only the place is shown
- It is unchanged, but a documentation string of several lines keeps only its first
  one, with `…`
- Of a class only the part before its first method is shown, with `…` below it. The
  methods are hits of their own
- A session gets the code of a function once, and again after a compaction

`AXIL_PROMPT_CODE_TOKENS` sets a lower limit. `AXIL_PROMPT_CODE_TOKENS=0` shows
places only. In a script, `axil recall "<question>" --recall-format context-block --code-tokens
1500` prints the same block; without `--code-tokens` it has places only.

Where a function ends is read from the layout of the code, not by a parser: the
closing brace, or the end of the indented block. In code that isn't laid out this way
the end can be wrong.

### Flags

| Flag | Default | Effect |
|------|---------|--------|
| `--top-k <N>` | `5` | Max results to return |
| `--trace-graph` | off | Walk SCIP edges (`calls`, `references`, `implements`, `type_of`, `defined_in`) from matched proxies; each neighbor's `why` field shows whether it came from direct search or graph expansion |
| `--json` | off | Emit raw JSON instead of the compact text table |

### Output format

Default text mode emits one line per hit:

```
src/scoring.rs:43 ScoreWeights — matched via vector
src/scoring.rs:255 fuse_signals — matched via full-text proxy
docs/src/api/query-builder.md:64 Scoring — matched via full-text proxy
```

Each line includes the file path, line number, breadcrumb/symbol, and
the retrieval source that placed it in the result set. JSON mode adds
the full proxy payload (proxy_id, canonical_id, score, kind, etc.).

## `code-context`

Assemble a coding-task context block — code proxies + relevant memories
+ rules + recent changes — within a token budget. Use this when starting
work on a task and you want a single recall call that returns
everything an agent needs.

```bash
axil code-context --task "add retry logic to the HTTP fetcher" --budget 2000
```

### Flags

| Flag | Default | Effect |
|------|---------|--------|
| `--task <STR>` | required | Task description / question |
| `--budget <N>` | `2000` | Token budget for the assembled context |
| `--context-format <FMT>` | `compact` | `compact` = lean pointer lines; `json` = full bundle |

By default the output is a **compact** block — ranked `path:line symbol — why`
pointer lines for the relevant code, graph neighbors (callers/callees), and
pointer-attached memories. This is ~10× smaller than the full JSON and is the
right shape for locating code (see [Context Economics](../advanced/context-economics.md)).

Pass `--context-format json` for the full structured bundle, which also
includes vector-similar context, keyword module matches, active rules,
recent changes, and per-section token accounting (this is what the MCP
`code_context` tool returns).

For pure "where is X" lookups, prefer [`code-search`](#code-search) /
[`fts`](./diagnostics.md) — one compact line per hit. Reserve `code-context`
for assembling a one-shot task brief.

## `explain-code-hit`

Explain *why* a particular proxy matched a query. Useful when a
recall result looks surprising or when tuning the index.

```bash
# By proxy record id
axil explain-code-hit 01KQ58XC15HKS9AZ3JVXZE4S50 --query "WriteBuffer"

# Or by data-field proxy_id
axil explain-code-hit 35231d68c38b6bb49859f205b8617b48
```

### Flags

| Flag | Effect |
|------|--------|
| `--query <STR>` | Original query used at recall time; omitting limits the explanation to per-proxy facts |

Output shows the score breakdown (vector similarity, FTS BM25, keyword
overlap, recency, graph boost), the proxy's breadcrumb, and any
attached `code_refs` from memory records.

## `recall-for-file`

Surface memories (decisions, errors, context) relevant to a specific
file path. Designed for hooks that want to inject context when the
agent opens or edits a file.

```bash
axil recall-for-file src/scoring.rs --top-k 5
axil recall-for-file src/auth.rs --symbol Session::renew --only-symbols
```

### Flags

| Flag | Default | Effect |
|------|---------|--------|
| `--top-k <N>` | `5` | Max results to return |
| `--symbol <NAME>` | (repeatable) | A function or type of the file that is going to change, `name` or `Type::name`. Memories about it come first, the newest before the others, with `"match": "symbol"` |
| `--only-symbols` | off | Only those, nothing about the file as a whole |

A memory is about a `--symbol` if it names it within its first 200 characters
and isn't a commit. That needs an ingested SCIP index, as it goes by the same
links as [`recall-for-entity`](#recall-for-entity). The output has
`symbols_skipped` with the reason if the graph could not be asked.

The pre-edit hook passes the functions the edit is in, for Rust, Python,
TypeScript/JavaScript, Go and Java. It reads them off the file itself, so the
index may be older than the last edits. It asks once per file and session, and
once more for each further function: at most 3 lines each time.

Searches the `decisions`, `errors`, and `context` tables for mentions
of the file path or filename, plus memories with `code_refs` pointing
to proxies in this file. With SCIP enabled, the result set also
includes memories about symbols defined in the file (via the canonical
entity bridge) and about their callers and callees. A symbol that other files
define too, such as `main`, is left out: what is linked to it may be about any
of them.

Each memory hit carries `summary` (its main field) and `line`: the
same bounded one-line rendering the prompt hook's `<context>` block uses,
which keeps what a bare summary drops (an error as `error → fix (root
cause)`, a decision as `summary — reason`, a commit as its subject), at most
240 bytes across the parts. The pre-edit hook shows `line`.

## `recall-for-entity`

Surface memories about a symbol — and, with `--trace-graph`, memories
about its callers, callees, and impls.

```bash
axil recall-for-entity login --top-k 10
axil recall-for-entity WriteBuffer --trace-graph --depth 2
axil recall-for-entity recall --scope cargo:axildb --scope npm:axil-ui
axil recall-for-entity AxilBuilder::build
```

A memory is about a symbol when it names it: `` `check_login` `` or
`Session::check_login` in its text is enough, `--code-ref` is not needed. Every
ingest of an index links the names in memories to the functions, types and
macros they mean, but only where a single one fits. A name that several
symbols have, or that is an everyday word like `` `run` ``, is linked to none of
them. The links say how they came about (`"matched_by_name": true`) and are
made anew each time, so they follow a function that moves. `axil maintain`
does the same for memories stored since the last ingest. Names are taken from
the first text field of a record, such as `summary`.

Several symbols can have the name you ask for. The result then has the
likeliest one as `canonical_id` and the others under `candidates`; use
`Type::name` or a canonical id to pick another. Memories that another one
replaced or that have expired are left out.

### Flags

| Flag | Default | Effect |
|------|---------|--------|
| `--top-k <N>` | `10` | Max records to return |
| `--depth <N>` | `1` | Max hop depth for graph traversal |
| `--edge-types <CSV>` | `calls,references,implements,type_of` | Which SCIP edge types to follow |
| `--scope <STR>` | (repeatable) | Resolve the display name through these scopes — useful for cross-language disambiguation (`cargo:axildb` vs `npm:axil-ui`) |
| `--trace-graph` | off | Annotate each hop with the layer (`_idx_files` or `_entities`) and confidence |

The nearest symbols come first, so `--top-k` cuts off the farthest. The walk
reaches symbols from outside the project, such as `unwrap`, but does not go on
from there to everything else that calls them. It stops in the same way at a
symbol that several files define, such as a helper that each test file has for
itself. Ask for one of those by name to get its callers.

### Cross-language disambiguation

When the same symbol name exists across languages (e.g. Rust `login` vs
Python `login`), the SCIP index stores a `lang_hint` on each entity.
`--scope` filters by the canonical scope (e.g. `cargo:my-crate`,
`npm:my-package`, `pypi:my-module`) so you get the right hit.

## MCP parity

`code-search` and `code-context` are also surfaced as MCP tools
(`code_search`, `code_context`) for agents speaking the MCP protocol.
The flag set and semantics match the CLI.

## See also

- [Retrieval Pipeline](../advanced/retrieval-pipeline.md) — fusion + scoring underneath
- [Indexing & Scale](../advanced/indexing-and-scale.md) — when to re-index, how it scales
- [Memory Commands](./memory.md) — non-code recall (`axil recall`, `axil boot`)
- [Diagnostics](./diagnostics.md) — `axil doctor`, SCIP status checks
