## Axil Agent Brain

**Axil** is this project's memory and code index (`.axil/memory.axil`, found on its own). Call it in the shell where it saves you a search or a guess. It isn't a step to take before everything else.

- **Where is it in the code?** `axil code-search "<name or question>" --top-k 5` gives file, line and name; then read only those places. One search is enough, Axil's or your own.
- **Why is it so, what broke before, what is still open?** `axil recall "<topic>" --top-k 5`
- **Is it in another project of the user's?** `axil projects` lists those with Axil; `--project <name>` behind a search or recall asks one.
- Lines marked `source="axil"` and Axil's text at the session start are records that may fit. `axil get <id>` opens one.

### What to store

Only what the next session would have to find out again: a decision with its reason, a bug with its cause and fix, a trap. Answering a question needs no record, and neither does a small edit.

```bash
axil store decisions '{"summary":"…","reason":"…","files":["…"]}'
axil store errors '{"error":"…","root_cause":"…","fix":"…"}'
axil store context '{"type":"gotcha","summary":"…"}'
axil resolve <error-id> --by <id>   # an open error that is fixed now
axil checkpoint '{"state":"…","next_steps":["…"]}'   # work that goes on later
```

One fact per record; the table names its kind, not its topic. If it happened on another day, add `"event_time":"2026-03-12"`. Notes on how the user likes you to work go in your own memory, not in Axil.
