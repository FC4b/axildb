---
name: axil-autoagent
description: "Work with Axil's project memory: what to look up, what to store, what to leave out"
disable-model-invocation: true
---

# Working with Axil's Memory

Axil keeps this project's memory and code index in `.axil/memory.axil`, found on its own (no `--db` needed). Use it where it saves a search or a guess. Every command costs a request, so one good lookup is better than three.

## Look up

| Need | Command |
|------|---------|
| Where a symbol, module or feature is | `axil code-search "<name or question>" --top-k 5` |
| Past decisions, gotchas, errors on a topic | `axil recall "<topic>" --top-k 5` |
| What is known about a file you will change | `axil recall-for-file "<path>" --top-k 5` |
| Exact words in docs or config | `axil fts "<term>" --limit 5` |
| Anything in another project on this computer | the same with `--project <name>`; `axil projects` lists the names |
| Where the last session stopped, recent work | `axil boot`; `axil since 7d --limit 20` |

Open the places Axil names and trust the current code over a record. If you know the file, or a plain search is quicker, do that instead. The session start and every prompt already bring records that may fit; don't fetch the same ones again.

## Store

Store what the next session would have to find out again, when the work that showed it is done:

```bash
axil store decisions '{"summary":"<what>","reason":"<why>","files":["<path>"]}'
axil store errors '{"error":"<what broke>","root_cause":"<why>","fix":"<how>"}'
axil store context '{"type":"gotcha","summary":"<trap or fact>"}' --code-ref src/config.rs:42
axil resolve <error-id> --by <id>            # an open error is fixed now
axil link <new_id> "supersedes" <old_id>     # a decision replaces an older one
```

If the work goes on in another session, write a checkpoint (see `axil-checkpoint`).

## Leave out

- Answers to questions, and what you read to answer them: `code-search` finds it again
- File contents, small edits, debugging output, anything already in CLAUDE.md
- How the user likes you to work. Claude Code's auto-memory (`MEMORY.md`) keeps that; Axil keeps the project. Don't mirror one into the other.

Keep a record to one fact in under 200 characters, with file and function names.
