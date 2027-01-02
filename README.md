<div align="center">

<pre>
 █████╗  ██╗  ██╗ ██╗ ██╗     
██╔══██╗ ╚██╗██╔╝ ██║ ██║     
███████║  ╚███╔╝  ██║ ██║     
██╔══██║  ██╔██╗  ██║ ██║     
██║  ██║ ██╔╝ ██╗ ██║ ███████╗
╚═╝  ╚═╝ ╚═╝  ╚═╝ ╚═╝ ╚══════╝
</pre>

### Agent memory in one local file. No server, no cloud, no LLM.

*A memory that compounds: every session it learns, links, and prunes — so your agent starts tomorrow smarter than it ended today.*

**Built in Rust · local-first · single binary · vector + graph + full-text + time-series · MCP · 38% fewer tool calls and 14% fewer tokens over 60 questions about open-source projects ([measured](#token-savings--real-savings))**

[![CI](https://github.com/FC4b/axildb/actions/workflows/ci.yml/badge.svg)](https://github.com/FC4b/axildb/actions/workflows/ci.yml)
[![License: PolyForm NC](https://img.shields.io/badge/license-PolyForm--NC-blue.svg)](LICENSE)
![Built with Rust](https://img.shields.io/badge/built_with-Rust-dea584.svg?logo=rust&logoColor=white)
![No LLM required](https://img.shields.io/badge/LLM-not_required-2ea44f.svg)
![Runs offline](https://img.shields.io/badge/runs-offline_·_one_binary-8a2be2.svg)

[**Quick start**](#quick-start) · [**Why Axil**](#why-axil) · [**Token savings**](#token-savings--real-savings) · [**Benchmarks**](#benchmarks) · [**Extensible**](#extensible-by-design) · [**Docs**](#documentation)

</div>

---

Your coding agent is brilliant and amnesiac. Every session it re-reads the same files, re-learns the same architecture, repeats the same mistakes — and **burns tokens (your money) doing it.** Axil is the second brain that fixes this: it remembers your decisions, gotchas, and code structure across sessions, then hands the agent the *right* memory at the right moment instead of dumping the whole repo into context. When your agent outgrows a markdown notes file, the next step isn't a cloud platform — it's a smarter file.

> **Your agent stops searching and starts answering.** Axil puts the right code beside your prompt before the agent goes looking for it. Asked the same 60 questions about open-source projects, Claude Code with Axil made **38% fewer tool calls** and used **14% fewer tokens in total**, and its answers named the right places just as often. Everyday questions gain the most: 55% fewer calls and 28% fewer tokens. For bug reports in TypeScript, JavaScript and Rust projects it made 26% fewer calls, but a saving of tokens isn't proven there. → [the numbers & caveats](#token-savings--real-savings)

<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/hero-benchmarks-dark.png">
    <img alt="The same questions to Claude Code without and with Axil. Tool calls per question: 3.5 and 1.5 for 24 everyday questions, 3.3 and 2.3 for 12 Python bug reports, 4.1 and 3.0 for 24 TypeScript, JavaScript and Rust bug reports. All tokens: 96k and 69k, 100k and 89k, 108k and 105k. Expected places named in the answers: 100% and 100%, 90% and 94%, 88% and 88%." src="assets/hero-benchmarks-light.png" width="920">
  </picture>
</div>

Good agent memory has to be four things — navigable, fast, fresh, and compounding. Axil is all four, locally, for the code domain:

- 🕸️ **Navigable** — not a flat log but a graph you can walk: a knowledge graph of typed edges, a SCIP **code-graph** (real callers/callees, not keyword guesses), and **version-pinned dependency-doc memory** (your *exact* lib versions, zero network) — fused with vector, full-text, and time-series in one `.axil` file. Ask "where is X" and get a pointer in **~100 tokens**, not a stack of file reads.
- ⚡ **Fast** — a file you embed, not a server you run: no Postgres, no cloud, no daemon. One local binary over one local file, zero network hop, fully offline.
- 🔄 **Fresh** — memory that keeps up with the code: background hooks auto-capture decisions and errors as you work, and SCIP + dep-doc **drift detection** refreshes indexes only when they've gone stale (`--if-stale`) — recall tracks the code as it moves.
- 🧠 **Compounding** — memory that gets *better* across sessions, not just bigger: active forgetting (decay + reinforcement), a belief system, consolidation that supersedes near-duplicates and nominates conflicting updates for review, and structured checkpoints — all rule-based, **no LLM required**.
- 🔗 **One memory, every tool** — the same portable `.axil` brain is read *and* written by Claude Code, OpenAI Codex, GitHub Copilot CLI, Factory Droid, Google Antigravity, Qwen Code, OpenCode, Cursor, any MCP client, or your own Rust. No vendor lock-in.

## Quick start

**The fastest path: let your agent install it.** Axil is agent-first, so the quickest setup is to paste the prompt below into your AI coding tool (Claude Code, Codex, Copilot CLI, Cursor, …). The agent installs the binary, wires the hooks for *itself*, and indexes your code — you run nothing by hand:

<details open>
<summary><b>📋 Copy-paste install prompt</b> — drop into any AI coding agent, hit enter, done</summary>

```text
Set up Axil (a local, single-file agent-memory database — https://github.com/FC4b/axildb) in
this project so you gain persistent, cross-session memory. Do every step yourself with your
shell tools; don't ask me to run anything.

1. Check for an existing install: run `axil --version`. If it prints a version, skip to step 3.

2. Install the `axil` binary — try these in order until one succeeds on this OS:
   a. `cargo binstall axildb`  (prebuilt, no compile; if cargo-binstall is missing, first run
      `cargo install cargo-binstall`)
   b. else download the archive for this platform from
      https://github.com/FC4b/axildb/releases/latest and extract it, keeping the bundled
      onnxruntime library next to the `axil` binary
   c. else `cargo install axildb`  (builds from source, needs a C toolchain). On Windows this
      omits the ONNX runtime — put a matching onnxruntime.dll (ORT >= 1.22) next to axil.exe.
   Re-run `axil --version` to confirm it's on PATH (otherwise call it by full path, e.g.
   ~/.cargo/bin/axil).

3. Wire Axil into THIS project and index the code. Pass the flag for the assistant you are,
   plus --bootstrap to build the code index:
     Claude Code -> `axil install --claude-code --bootstrap`
     Codex -> --codex | Copilot CLI -> --copilot | Factory Droid -> --droid |
     Google Antigravity -> --antigravity | Qwen Code -> --qwen | OpenCode -> --opencode |
     Cursor -> --cursor | Windsurf -> --windsurf | Aider -> --aider
   Unsure which you are? Run `axil install --all --bootstrap` (sets up every detected agent).

4. Verify: run `axil doctor` (health check), `axil boot` (prints a fresh "resume here" block),
   and `axil code-search "<a symbol you know is in this repo>" --top-k 3` (retrieval works).

5. From now on, follow the memory rules the installer wrote into CLAUDE.md / AGENTS.md: run
   `axil boot` at session start; `axil recall "<topic>"` or `axil code-search "<symbol>"`
   before grepping; `axil store …` and `axil checkpoint …` after each unit of work.

Report the install method you used and the verification output when done.
```

</details>

**Prefer to run it yourself?** The same thing by hand, in two steps:

**1. Install** — a prebuilt `axil` binary, no toolchain, no ~3-min compile. The archives **bundle a known-good ONNX runtime next to the binary**, so vector search and embeddings work out of the box (including on Windows):

```bash
# One line, no toolchain (Linux/macOS; Windows: scripts/install.ps1 via irm | iex):
curl -fsSL https://raw.githubusercontent.com/FC4b/axildb/main/scripts/install.sh | sh

# …or prebuilt via cargo — fetches the platform archive from the releases page.
cargo binstall axildb          # https://github.com/cargo-bins/cargo-binstall

# …or download an archive for your platform from the releases page and extract it
# (keep the bundled onnxruntime library next to `axil`):
#   https://github.com/FC4b/axildb/releases/latest
```

<details>
<summary><b>Build from source instead</b> (needs a C toolchain; <code>cargo install</code> compiles ONNX)</summary>

```bash
cargo install axildb                     # installs the `axil` binary · default features ≈ everything
# or: git clone https://github.com/FC4b/axildb.git && cd axildb && cargo build --release -p axildb
```

`cargo install` builds from source and copies only the binary to `~/.cargo/bin` — on Windows it leaves the `download-binaries` `onnxruntime.dll` behind in `target/`, so the embedder fails ONNX init at first use. Prefer `cargo binstall` above, which bundles the runtime. If you must `cargo install`, drop a matching `onnxruntime.dll` (ORT ≥ 1.22) next to `axil.exe`. See [Installation](docs/src/getting-started/installation.md#windows--onnx).

</details>

**2. Wire it into your project** (recommended — agent memory). One command wires Axil into your coding-agent project and indexes your code. From there the agent does the work: hooks inject context before each turn, capture decisions and errors as you go, and write a checkpoint at the end.

```bash
axil install                               # interactive: detects the agents in your project and wires them
axil install --claude-code --bootstrap     # or name one: wire hooks + skills AND index your code, in one shot
```

That's the whole setup. To *see the payoff immediately*, ask "where is X" the frugal way:

```bash
axil code-search "login handler"           # token-frugal "where is X?" — a pointer in ~100 tokens, not a file dump
```

Everything else runs itself, but you can drive it by hand any time:

```bash
axil boot                                  # "resume here" — recent decisions, errors, open threads
axil recall "auth timeout" --top-k 5       # cognitive recall (vector + graph + recency + keyword)
axil store decisions '{"summary":"Use JWT","reason":"simpler than OAuth","files":["auth.rs"]}'
axil checkpoint      '{"goal":"ship auth","state":"tests green","next_steps":["wire refresh"]}'
```

The DB auto-detects at `.axil/memory.axil`, so everyday commands need no `--db`.

→ Full install options (feature flags, SCIP indexers, manual setup): [Installation](docs/src/getting-started/installation.md).

**Using another agent?** The same one command wires the full memory loop — the same brain, spoken in each tool's hook dialect — for **seven terminal agents**: `--claude-code`, `--codex` (OpenAI Codex), `--copilot` (GitHub Copilot CLI), `--droid` (Factory Droid), `--antigravity` (Google Antigravity), `--qwen` (Qwen Code), and `--opencode`. IDE rules files are one command too: `--cursor` (`.cursor/rules/`), `--windsurf` (`.windsurfrules`), or `--aider` (`CONVENTIONS.md`). `--all` sets up every detected agent at once. See the **[Terminal Agents guide](docs/src/agents/terminal-agents.md)**. For any MCP client, register the stdio server in one step — see the **[MCP Server guide](docs/src/agents/mcp.md)**:

```bash
claude mcp add axil -- axil --db ./.axil/memory.axil mcp   # the DB is the global --db flag, not positional
```

<details>
<summary><b>Path B — standalone CLI</b> (drive Axil directly as a memory store)</summary>

Set `AXIL_DB` once and skip `--db` on every command:

```bash
axil init ./memory.axil                              # create a database
export AXIL_DB=./memory.axil                          # so the rest need no --db

axil store decisions '{"choice":"Use JWT"}'          # store (any table + JSON)
axil recall "auth issues" --top-k 5                   # semantic recall (local ONNX, no key)
axil fts "timeout error"                              # full-text search
axil link <a> mentions <b>                            # knowledge-graph edge
axil traverse <a> "->mentions->entity"                # multi-hop walk
axil ql 'RECALL "auth error" TOP 5'                   # AxilQL one-shot
```

`axil --help` lists every command; `axil doctor` checks health. → [Quick Start](docs/src/getting-started/quick-start.md) · [CLI reference](docs/src/cli/data.md).

</details>

<details>
<summary><b>Use it from Rust</b> (embed the engine directly)</summary>

```rust
use axildb::Axil;
use axildb::vector::{models::EmbeddingModel, AxilBuilderVectorExt};
use axildb::graph::AxilBuilderGraphExt;
use axildb::fts::AxilBuilderFtsExt;

let db = Axil::open("./memory.axil")
    .with_embedder_model(EmbeddingModel::BgeSmall)?  // Engine: vector
    .with_graph_engine()?                            // Engine: graph
    .with_fts_engine()?                              // Engine: full-text
    .build()?;

let session = db.insert("sessions", serde_json::json!({ "summary": "Fixed auth timeout" }))?;
db.embed_field(&session.id, "summary")?;
let hits = db.query().similar_to("auth error", 5).exec()?;
```

→ [Embedded Usage](docs/src/api/embedded.md) · [Query Builder](docs/src/api/query-builder.md) · [Plugin Traits](docs/src/api/plugin-traits.md)

</details>

## Why Axil?

The honest version — what you'd otherwise reach for, what it costs you, and where Axil fits:

| You could reach for… | What it costs you | Axil |
|----------------------|-------------------|------|
| **A markdown notes file** | No retrieval or ranking — it grows unbounded and you paste the *whole* thing into context every turn | Ranked recall + active forgetting; hands the agent the *right* memory, not all of it |
| **A vector DB** (pgvector, Chroma) | A service to run, and vectors *only* — no graph, no full-text, no cognition; you bolt an LLM on for extraction | One embedded file fuses vector + graph + full-text + time-series; rule-based cognition, **no LLM required** |
| **An LLM-memory framework** (Mem0, Zep, Letta) | Needs an LLM **and** external databases just to store a memory; lower recall in our tests ([below](#benchmarks)) | No LLM, no server, no daemon — a single binary, 100% offline, higher recall |
| **A managed context engine** (Redis Iris / Agent Memory) | A cloud account and four managed services — or self-hosting Python + Docker + Redis + background workers — plus an LLM key just to extract memories | One offline binary, algorithmic extraction — no account, no cloud, no LLM |
| **A single-file doc store** (Memvid) | Local and single-file like Axil — but a smart *doc* store: no knowledge graph, no entity extraction, no memory types | Structured agent memory: code-graph, entity inference, 5 memory types, consolidation |

## Token savings = real savings

**We count everything the agent reads and writes, not only the search.** The same questions went to Claude Code (Claude Sonnet 5.6) in two copies of each project: one plain, one with Axil installed. In both, the agent could use all its own tools.

| Questions | | Without Axil | With Axil | Change (90% range) |
|---|---|---:|---:|---:|
| **24 everyday questions** about Flask, FastAPI and Django | tool calls | 3.5 | 1.5 | **−55%** (−66 to −45) |
| | all tokens | 95,700 | 69,000 | **−28%** (−36 to −18) |
| | expected places named | 48 of 48 | 48 of 48 | |
| **12 bug reports** of Python projects from SWE-bench Verified, two runs each | tool calls | 3.3 | 2.3 | **−31%** (−47 to −16) |
| | all tokens | 100,500 | 88,700 | −12% (−24 to +2) |
| | expected places named | 47 of 52 | 49 of 52 | |
| **24 bug reports** of TypeScript, JavaScript and Rust projects from SWE-bench Multilingual, two runs each | tool calls | 4.1 | 3.0 | **−26%** (−41 to −10) |
| | all tokens | 107,900 | 105,100 | −3% (−15 to +11) |
| | expected places named | 72 of 82 | 72 of 82 | |
| **All 60**, each question counted once | tool calls | 3.7 | 2.3 | **−38%** (−46 to −29) |
| | all tokens | 101,500 | 87,400 | **−14%** (−21 to −6) |
| | expected places named | 167 of 182 | 169 of 182 | |

Bold is what is more than chance. So for bug reports alone, a saving of tokens isn't proven; the saving of calls is.

**Where it comes from:** when your prompt is about code that Axil knows, the code is already there, and the agent doesn't have to look for it. For nine of the 60 questions no place stood out, and there Axil 4.11.0 cost tokens instead (+15%, +5 to +26, when eight of them were asked again): the agent searched for the same words once more. Later versions tell it that this finds nothing clearer, which took 10% off (−18 to −3). The tokens fall less than the calls because the agent reads its own instructions again at every step, and no memory can make those smaller.

**In your language:** since the version after 4.14.0, you can also ask in Chinese, Japanese, Korean, Thai, Russian, German, French, Spanish or Portuguese. Axil has the English words for yours and looks for those in the code. Asked the titles of 24 issues in Chinese and Japanese, the agent made 29% fewer tool calls than without Axil (−41 to −17), and its tokens fell by 10% (−21 to 0) ([measured](docs/src/advanced/context-economics.md#questions-in-chinese-and-japanese-2027-01-02)).

> ⚠️ **What this doesn't show.** Other programming languages, other models, hours of work instead of single questions, another PC. All of this ran with the published 4.11.0 on 1 January 2027, with the projects already indexed. They aren't fresh questions: all had been asked before, while Axil was being improved, so new ones could gain less. Axil doesn't save time: 11.4 s per question with it, 11.7 s without, which is within chance. Your project will differ, so measure it: questions, script and every run are in [`benchmarks/agent-ab/`](benchmarks/agent-ab/README.md).

### Search text only (v2.1.1, July 2026)

An earlier test counted just the text that searching brings into the context, and gave each agent one way to search: `grep` and file reads, or Axil. That shows how compact Axil's answers are. It is **not** what your whole use goes down by.

| Corpus | Repo size | Less search text | Fewer steps |
|--------|-----------|------------------------:|----------------:|
| **FastAPI** | mid-size | ~94% *(~78% without one outlier)* | 43% |
| **Django** | 906 source files | ~75% | 39% |
| **Flask** | 24 source files | ~53% | 10% |

39 task-runs that both agents (Opus 4.8) answered correctly. The outlier: for one question the agent without Axil read `routing.py` (253 KB) whole, 63,311 tokens, where Axil's answer had 94. Data: [`benchmarks/results/context-ab/`](benchmarks/results/context-ab/). Method and earlier runs: [Context Economics](docs/src/advanced/context-economics.md).

## What you get

Everything below normally means standing up a vector DB **and** Neo4j **and** Elasticsearch **and** an LLM extraction pipeline. Axil is all of it in **one binary, no server, no LLM** — with real agent cognition, not just storage:

**🧠 Cognitive memory (no LLM required)** — 5 memory types (working, semantic, episodic, procedural, preference) · auto-importance scoring · active forgetting (decay + reinforcement) · belief system · auto-capture of errors & decisions · near-duplicate superseding & conflict candidates.

**🔎 Multi-model retrieval** — HNSW vector search (local ONNX/BGE) · a **temporal knowledge graph** (typed edges, traversal, entity extraction + inference, time-aware `as_of` queries — no Neo4j) · Tantivy full-text · time-series. One `recall()` fuses them all (RRF) with per-result score explanations.

**💻 Built for code agents** — structural code index + `code-search` / `code-context` (pointer-shaped, token-frugal) · SCIP cross-reference graph · version-pinned dependency-doc memory · structured session checkpoints · a **semantic answer cache** that invalidates itself when the referenced code changes (not just a TTL) · portable memory **export/import** (mergeable JSONL — share memory with a teammate or another machine) · AxilQL · MCP server (full CLI parity).

**📄 Answers from your files** — `axil files add ./reports`, then ask. PDF, Word, Excel, PowerPoint, OpenDocument, HTML, CSV and text; each passage comes back with its file and its page, sheet or section, also when the question is in another language than the document. `axil files table` calculates sums, averages and counts from the rows themselves. Documents have a database of their own and never crowd your memories. → [Questions About Your Files](docs/src/cli/files.md)

**🔌 Optional LLM upgrade** — plug in Claude / GPT / Ollama (or Claude Code skills) to sharpen entity extraction & consolidation beyond the algorithmic defaults. Everything above runs without it.

## Benchmarks

**Top-tier retrieval recall — with no LLM and no server.** On LongMemEval retrieval recall@5, Axil is the strongest *structured* memory among no-LLM, no-server systems — 96.3%, 0.3 points below the published figure of MemPalace (a verbatim-text + ChromaDB config near the retrieval ceiling) and ahead of Memvid — from a file you embed. The LLM/server systems (Hindsight, Mem0, Zep) report end-to-end QA accuracy, a different and always-lower metric, so they're landscape context, not a head-to-head. SQLite-shaped accuracy, no daemon to run.

**LongMemEval** — 500 questions, grouped by metric (recall@5 is always higher than QA accuracy — compare within a metric, not across):

<div align="center">
  <img src="assets/longmemeval-recall.png" alt="LongMemEval (500 questions), grouped by metric. Retrieval recall@5, no LLM: MemPalace 96.6, Axil Recall-QTC 96.3, Axil Recall-fusion 92.7, Memvid 85.7. End-to-end QA accuracy, LLM+server: Hindsight 91.4, Mem0 68.4, Zep 66.0." width="840">
</div>

| System | Score | Metric | No LLM | No server |
|--------|------:|--------|:------:|:--------:|
| MemPalace | 96.6% | recall@5 | ✅ | ✅ |
| **Axil — Recall-QTC** | **96.3%** | recall@5 | ✅ | ✅ |
| **Axil — Recall (fusion)** | **92.7%** | recall@5 | ✅ | ✅ |
| Memvid | 85.7% | recall@5 | ✅ | ✅ |
| Hindsight | 91.4% | QA accuracy | ❌ | ❌ (PostgreSQL) |
| Mem0 | 68.4% | QA accuracy | ❌ | ❌ (3 DBs) |
| Zep | 66.0% | QA accuracy | ❌ | ❌ |

> **Two metrics — don't cross-compare.** Retrieval recall@5 asks *did the answer-bearing session land in the top-5?*; end-to-end QA accuracy asks *did the system answer correctly?* — and recall is always the higher number. Axil, MemPalace, and Memvid are no-LLM systems measured on recall; Hindsight, Mem0, and Zep report QA accuracy. MemPalace's 96.6% is a verbatim-text + ChromaDB recall config near this dataset's ~96% retrieval ceiling.

And it's small and fast where it counts:

- **100% needle-recall (31/31), CI-enforced** — every PR runs [`scripts/needle-recall-gate.sh`](scripts/needle-recall-gate.sh): each of the 31 planted facts must come back in the top-5, and at least 90% of them with their distinctive token intact, or the build fails *(31/31 recalled and intact on the current build; the script prints the counts)*.
- **~173× faster vector search** than SQLite + sqlite-vec at 100k vectors, once a long-lived process (the HTTP server) has built the HNSW graph; the MCP server, and a one-shot CLI call up to 100k vectors, scan exactly instead *(in-tree [`sqlite-compare`](benchmarks/sqlite-compare) harness; CI gates a reduced-n speedup floor, the 100k figure is a local run)*.
- Competitive recall at a fraction of the per-query token budget *(estimate — assumes ~950 tokens/query; see [methodology](docs/src/advanced/benchmarks.md))*.
- **One offline binary** — no LLM call, no network hop, no daemon to keep running.

> *Competitor figures (MemPalace, Hindsight, Mem0, Zep, Memvid) are cited from the published LongMemEval landscape as of April 2026 — recall@5 for the no-LLM systems, end-to-end QA accuracy for the LLM/server ones — not measured by Axil.* Axil's LongMemEval harness is **in-tree** at [`benchmarks/longmemeval`](benchmarks/longmemeval); both Axil figures are committed 500-question baselines — Recall-QTC **96.3%** ([`qtc-500.json`](benchmarks/results/qtc-500.json)) and Recall-fusion **92.7%** ([`fusion-500.json`](benchmarks/results/fusion-500.json)) — re-measured 2026-12-26 on the 3.0.0 code (`bge-small`, top-k 5, ONNX Runtime CUDA on an RTX 3080). Recall-QTC is what `axil recall` and the MCP tools use. The LongMemEval-S dataset is out-of-tree, so the CI gate skips-loud (a green run never means it re-verified); re-run locally with the dataset present. Search is an exact scan below 20k vectors (100k in a one-shot CLI call), so a rerun reproduces these figures. The `sqlite-compare`, **needle-recall**, and Criterion hot-path harnesses are all in-tree (the first two CI-gated). → Full tables, per-category breakdown, and methodology: **[Benchmarks](docs/src/advanced/benchmarks.md)**.

## How it works

After the one-command setup above, **the loop runs itself** — every session, with zero prompting from you:

<div align="center">
<pre>
   ┌───────────────┐      ┌────────────────────┐      ┌─────────────────────┐
   │   1. BOOT     │ ───▶ │    2. WORK         │ ───▶ │   3. CHECKPOINT     │
   │ inject recent │      │ recall on demand   │      │ write "resume here" │
   │ context from  │      │ + auto-capture     │      │ so the next session │
   │ the .axil file│      │ decisions &amp; errors │      │ resumes, not restart│
   └───────────────┘      └────────────────────┘      └─────────────────────┘
          ▲                                                       │
          ╰──────────────  next session boots from it  ◀──────────╯

   one .axil file · no server · no LLM · no daemon · 100% offline
</pre>
</div>

A **PreToolUse** hook boots context before the agent's first move, file edits and fixes are auto-captured as they happen, and a **Stop** hook checkpoints at the end. No prompts to write, no memory tool to remember to call — your agent just stops re-discovering the same codebase every session.

## Extensible by design

The headline features aren't bolted on — they're plugins. The SCIP code-graph and dependency-doc memory are *Extensions*, built on the same public API you'd use. So the plugin model isn't a diagram; it's load-bearing.

That tiered, sandboxable plugin architecture is something **no other agent-memory system ships** — Memvid, Mem0, Hindsight, HelixDB, and Zep are all fixed feature sets. Axil is a small core in three tiers, each a Cargo feature, so you build exactly what you need:

```bash
# default = everything; or compose your own — a lean code-agent build:
cargo install axildb --no-default-features \
  --features "core,vector,embed,graph,fts,timeseries,memory,scip,deps,checkpoint,mcp,ql"
#   Engines    (Tier 1 · storage)      : vector embed graph fts timeseries
#   Extensions (Tier 2 · capabilities) : memory indexer scip deps files checkpoint rerank
#   Adapters   (Tier 3 · surfaces)     : mcp ql http
```

- **Engines** — storage substrates; each owns a companion file beside your `.axil`.
- **Extensions** — capabilities on top (memory, SCIP code-graph, dependency-doc memory, documents, rerank, checkpoints). Add your own without forking the core.
- **Adapters** — how the world talks to it (CLI, MCP, AxilQL) — same engine underneath. The MCP server mirrors the full CLI; AxilQL is the query surface.

**Drop a feature and it compiles out** — its commands vanish, but your `.axil` **data stays compatible and dormant**. Re-add the feature later and it's live again, no migration. That's build-time. **Run-time** behavior is tuned in an optional `axil.toml` (project root, or `~/.config/axil/axil.toml`):

```toml
[database]
path = "./.axil/memory.axil"
embedding_model = "bge-small-en-v1.5"    # local ONNX, auto-downloaded

[fts]
default_limit = 10

[llm]                                     # optional — Axil works fully without it
endpoint = "https://api.openai.com/v1"
model = "gpt-4o-mini"                     # api_key via AXIL_LLM_API_KEY env var
```

→ Build your own: [Three Tiers](docs/src/extending/overview.md) · [Engines](docs/src/extending/engines.md) · [Extensions](docs/src/extending/extensions.md) · [Adapters](docs/src/extending/adapters.md) · [Configuration](docs/src/getting-started/configuration.md)

## Documentation

| Topic | Pages |
|-------|-------|
| **Getting started** | [Install](docs/src/getting-started/installation.md) · [Quick Start](docs/src/getting-started/quick-start.md) · [Configuration](docs/src/getting-started/configuration.md) |
| **Concepts** | [Architecture](docs/src/concepts/architecture.md) · [Memory Types](docs/src/concepts/memory-types.md) · [Engines](docs/src/concepts/plugins.md) · [Storage Model](docs/src/concepts/storage.md) |
| **CLI reference** | [Data](docs/src/cli/data.md) · [Memory](docs/src/cli/memory.md) · [Code Search](docs/src/cli/code-search.md) · [Answer Cache](docs/src/cli/cache.md) · [Export & Import](docs/src/cli/export-import.md) · [Diagnostics](docs/src/cli/diagnostics.md) · [AxilQL](docs/src/cli/axilql.md) · [Dependency Docs](docs/src/cli/dependency-docs.md) · [Your Files](docs/src/cli/files.md) |
| **Agent integration** | [Claude Code](docs/src/agents/claude-code.md) · [Terminal Agents](docs/src/agents/terminal-agents.md) · [MCP Server](docs/src/agents/mcp.md) · [Multi-Agent](docs/src/agents/multi-agent.md) |
| **Deep dives** | [Benchmarks](docs/src/advanced/benchmarks.md) · [Context Economics](docs/src/advanced/context-economics.md) · [Retrieval Pipeline](docs/src/advanced/retrieval-pipeline.md) · [Cognitive Memory](docs/src/advanced/cognitive.md) |
| **Extending Axil** | [Three Tiers](docs/src/extending/overview.md) · [Engines](docs/src/extending/engines.md) · [Extensions](docs/src/extending/extensions.md) · [Adapters](docs/src/extending/adapters.md) |

## Status & license

**Usable today.** The core engine, every plugin, agent memory, and diagnostics are implemented and run — it's a single offline binary you can install and point at a real project right now. CI builds and tests every PR and gates recall quality (needle retention) and vector-search speed (SQLite-compare); release-plz publishes releases. Every benchmark harness (LoCoMo, LongMemEval, SQLite-compare, Criterion) lives in-tree under [`benchmarks/`](benchmarks/); the LoCoMo and LongMemEval datasets are out-of-tree, so re-run those locally. Still in progress: more examples and a hosted docs site (the docs themselves are linked above).

**Free for noncommercial use.** Axil is source-available under the [PolyForm Noncommercial License 1.0.0](LICENSE):

- **Free** — personal projects, research, education, nonprofits, and evaluation.
- **Commercial license** — required for commercial use; see [LICENSING.md](LICENSING.md).

**Axil Atlas** (the multi-database team/sync control plane) is a separate commercial product. The engine here runs fully standalone — no Atlas, no server, no cloud dependency.

## Star history

If Axil saves your agents tokens, a star helps others find it. ⭐

<a href="https://star-history.com/#FC4b/axildb&Date">
  <img src="https://api.star-history.com/svg?repos=FC4b/axildb&type=Date" alt="Star History Chart" width="600">
</a>

## Contributing

Issues, feedback, and PRs are all welcome — open an issue to start a discussion. Try it first, then tell us where it surprised you:

```bash
git clone https://github.com/FC4b/axildb.git && cd axildb
cargo build && cargo test
axil install --claude-code --bootstrap   # wire it into a real project and see the loop run
```
