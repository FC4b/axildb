# Claude Code Integration

Axil is designed as the memory backend for Claude Code agents.

## Installation

```bash
cd your-project
axil install
```

Run bare on a terminal, this opens an interactive wizard: it detects the
agent tooling already in the project (`.claude/`, `.cursor/`, …),
pre-selects those integrations, and offers bootstrap (index the codebase
now) and repo-local skills as toggles. In scripts/CI — or whenever any
flag is passed — there is no prompt; use flags explicitly:

```bash
axil install --claude-code --bootstrap
```

This creates:
- `.axil/memory.axil` — the database
- Hook wiring in `.claude/settings.json` — every lifecycle event runs
  `axil hook run --dialect claude` (the brain lives in the binary; no
  bash/jq needed, works natively on Windows)
- `.claude/CLAUDE.md` — a short part between `<!-- AXIL:BEGIN -->` and
  `<!-- AXIL:END -->` that says what Axil is for. Your own text around it stays
- Seven skills in `~/.claude/skills/` (in the project with `--local`). Claude uses
  `axil`, `axil-checkpoint` and `axil-files` when they fit. `axil-brief`, `axil-retro`,
  `axil-learn` and `axil-autoagent` are started only by you, such as with `/axil-brief`,
  and add nothing to a request until then
- `AGENTS.md` managed block — the cross-tool memory contract (also read
  by Codex, OpenCode, Qwen Code, Droid, …); skip with `--no-agents-md`

## How it works

1. **Boot**: `axil boot` runs automatically when the session starts (and again after a compaction) and says where the work stands: the last checkpoint, your pinned rules, and the most important open errors and decisions, in at most ~500 tokens (estimated as bytes/4). Your pinned rules have room beside these, up to ~800 tokens for everything. Every later request carries this text, so it is short. In a project without records it says nothing
2. **Auto-capture**: Hooks detect file changes and store them automatically
3. **Manual store**: The agent stores decisions and fixed errors via `axil store`. An answer to a question is not stored
4. **Recall**: `axil recall` retrieves relevant context using vector + graph + recency scoring
5. **Injected context**: each prompt gets a `<context>` block of the memories that fit it ([which ones](#which-memories-a-prompt-gets)), and a file edit gets the memories about the file. A record is injected once per session: later injections leave out the records already shown. A memory carries its `id`, which `axil get` expands; a code hit is `path:first-last name` with the code below it, at most 1,500 tokens for one prompt ([more about it](../cli/code-search.md#the-code-beside-a-prompt); `AXIL_PROMPT_CODE_TOKENS=0` leaves the code out). Code is shown only when the prompt clearly means a place in the code. If none does, but the prompt has words of the code, one line says that it was searched. The prompt can be a whole bug report. See [Code hints at a prompt](../cli/code-search.md#code-hints-at-a-prompt)

## Which memories a prompt gets

A search by meaning always finds something, also for "yes, go on". A memory beside a
prompt stays in the conversation and is paid for with every later request, so up to
five are shown, and only those that fit:

- The similarity to the prompt is at least 0.62, and at most 0.06 below the best one's.
  For a prompt without a common English word it is at least 0.55: to the default model,
  which learned English, a question in German or Thai lies further from notes in English
- Commits are left out; `git log` has them
- With another embedding model, or without one, only the commits are left out: the
  limits were measured with `bge-small-en-v1.5` (and are used for its int8 version too)

If none fits, the prompt gets none. `axil recall "<question>"` has no such limits;
only its format for prompts, `--recall-format context-block`, has them. With
`--rerank` even that leaves out just the commits.

## Compaction

Claude Code sends `SessionStart` again after a compaction (source `compact`,
auto or manual) and after `/clear`. Axil registers `SessionStart` with no
matcher, so every source reaches the hook, which re-injects `axil boot`,
including the latest checkpoint's "Resume Here" block, as
`additionalContext`. It also forgets which records, files and searches the
session has injected, since the compacted or cleared context no longer holds
them. `PostCompact` is not registered: Claude Code documents
no `additionalContext` for it, so it has no way to put the boot in front of
the model.

## Coexisting with auto-memory

Claude Code keeps its own auto-memory: notes indexed by a `MEMORY.md` that is
loaded into every conversation. The installed `CLAUDE.md` section and the
skills split the work so nothing is written twice:

| Axil | Claude Code auto-memory |
|------|------------------------|
| Architecture: how modules connect | How the user likes to work |
| Gotchas and facts tied to a file or symbol (`--code-ref`) | Corrections of the agent's behavior |
| Errors with root cause and fix; decisions with their reason | Standing personal preferences |
| The code graph (`code-search`, SCIP edges) | |

Preference and feedback notes stay in auto-memory and are not mirrored into
Axil, and Axil writes nothing there. Versions up to 4.2.0 left one note
(`feedback_axil_proactive.md`, indexed from `MEMORY.md`); the next
`axil install --claude-code`, `axil sync` or `axil install --uninstall`
removes it.

## Agent workflow

```
Session starts → axil boot (auto via hook)
Working...     → axil store decisions/errors/context
Need context?  → axil recall "topic" --top-k 5
Session ends   → session record + maintenance (auto via hook)
```

## Skill integration

Axil provides Claude Code skills for structured workflows:

```
/axil-checkpoint  # Write down where the work stands, for the next session
/axil-learn       # Store what this session decided and found out
```

`report`, `diagnose` and `optimize` are for work on Axil itself and come only
when asked for: `axil skill install --only report`.

## Configuration

Axil auto-detects the database at `.axil/memory.axil`. Override with:

```bash
export AXIL_DB="/path/to/memory.axil"
```
