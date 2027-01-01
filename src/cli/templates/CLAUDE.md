## Axil Agent Brain

`axil` in the shell is this project's memory and code index. Use it where it saves a search or a guess, not before everything else.

- Where is it in the code? `axil code-search "<name or question>" --top-k 5`, then read only those places. One search is enough, Axil's or your own.
- Why is it so, what broke before, what is still open? `axil recall "<topic>" --top-k 5`; `axil get <id>` opens a record.
- In another project? `axil projects` lists them; add `--project <name>`.
- Lines marked `source="axil"` are records and places that may fit.

Store only what the next session would have to find out again: a decision, a fixed bug, a trap. No answers, no small edits, and not how the user likes to work. One fact per record:

```bash
axil store decisions '{"summary":"…","reason":"…","files":["…"]}'
axil store errors '{"error":"…","root_cause":"…","fix":"…"}'
axil store context '{"type":"gotcha","summary":"…"}'
axil checkpoint '{"state":"…","next_steps":["…"]}'   # work that goes on later
axil resolve <error-id>   # one from before that is fixed now
```
