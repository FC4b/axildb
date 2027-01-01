# An agent with and without Axil

What does a user of an AI coding tool get from Axil? This test puts the same
questions to Claude Code in two copies of a project: a plain one, and one with
Axil installed. In both, the agent has all its own tools to read and search. All
tokens are counted, not only those of the search.

- `everyday.json`: 24 questions about Flask, FastAPI and Django, written before the
  runs. `expect` lists what a good answer names: each entry is one place, with the
  texts that count for it.
- `bug-reports.json`: 12 bug reports of
  [SWE-bench Verified](https://www.swebench.com/), drawn at random, at most two per project, from 71 that were
  not used in making Axil's rules. `expect` names what the real repair changed.
  The text of a report is the `problem_statement` of its `instance` there; add it as
  `task`, and the folder of the project as `project`.
- `bug-reports-ts-rust.json`: 24 bug reports of
  [SWE-bench Multilingual](https://www.swebench.com/multilingual.html), 12 of TypeScript
  and JavaScript projects and 12 of Rust projects, drawn at random from those not used in
  making Axil's rules. `expect` was settled before the first run: the functions and types
  that the real repair changed, without tests. Where it only added some, it is the file.
- `bug-reports-ts-rust-2.json`: 24 others, drawn in the same way from 156 that were kept
  closed until the rules were ready. The first 24 had been used by then to improve them.
- [`../results/agent-ab-2026-12-30.json`](../results/agent-ab-2026-12-30.json): every
  run that was counted, without the texts of the answers.
- [`../results/agent-ab-2026-12-31.json`](../results/agent-ab-2026-12-31.json): the bug
  reports once more, to measure the time, with Claude Sonnet 5.6 and 5.5.
- [`../results/agent-ab-2026-12-31-ts-rust.json`](../results/agent-ab-2026-12-31-ts-rust.json):
  the reports of TypeScript, JavaScript and Rust projects.
- [`../results/agent-ab-2026-12-31-ts-rust-2.json`](../results/agent-ab-2026-12-31-ts-rust-2.json):
  the second 24. The group `axil-4.7.0` has only the 13 reports for which that version
  shows other code at the prompt than the new build.

- [`../results/agent-ab-2027-01-01.json`](../results/agent-ab-2027-01-01.json): all but the
  first 24 reports of TypeScript, JavaScript and Rust projects, with the published 4.11.0,
  and the eight reports for which it showed no code once more, with and without the line
  that says so.

The figures in the README come from

```bash
python scripts/agent-ab-score.py benchmarks/results/agent-ab-2027-01-01.json
python scripts/agent-ab-score.py benchmarks/results/agent-ab-2027-01-01.json \
  --together everyday,bug-reports,bug-reports-ts-rust-2
```

## Run it yourself

It needs Claude Code, signed in with a subscription. The script takes keys for paid
access out of the environment and stops at a usage limit.

1. Put the source of each project into `ab/without/<project>` and again into
   `ab/with/<project>`, each a git repository of its own.
2. In `ab/with/<project>`: `axil install --claude-code`, then `axil index`.
3. Start it from the root of this repository:

```bash
python scripts/agent-ab.py --questions benchmarks/agent-ab/everyday.json \
  --without ab/without --with ab/with --axil "$(command -v axil)" --out runs.jsonl
python scripts/agent-ab-score.py runs.jsonl
```

With your own project, write a dozen questions of your own in the same form. A
few questions alone say little: look at the range that the script prints.

## What to know about the published runs

- On 1 January 2027 it was Claude Code 2.1.358 with Claude Sonnet 5.6, on the same PC as
  before, one run at a time, both groups mixed. The projects were indexed before, and no
  indexer for code graphs was on the `PATH`. The eight reports without a hint ran up to
  three at a time. All of these questions had been asked before.
- The first runs, on 30 December 2026: Claude Code 2.1.346 with Claude Sonnet 5.6, on one
  Windows 11 PC. They went through an earlier form of `agent-ab.py`; this one asks the same in the
  same way and is easier to read.
- The everyday questions ran once per group, twelve with a build shortly before
  4.4.0 and twelve with a later one. The first twelve did better than the second:
  −19% and −13% of all tokens.
- The bug reports ran twice per group, up to three at a time. In the second round
  Axil itself kept the PC busy: it was building the code graphs of up to six projects
  at once. Two hints came too late to be used, and the times of that round say nothing
  about a quiet PC.
- On 31 December they ran one at a time, with the graphs already built and a build of
  Axil in which such builds take turns.
- The reports of TypeScript, JavaScript and Rust projects ran one at a time on 31
  December, without code graphs: no indexer for these languages was on the `PATH`.
  rust-analyzer would have run the build scripts of the projects. For these runs the
  request at the end of each report lost its `.py`, in both groups. So it was for the
  second 24, which ran in the evening of the same day. The runs of three groups came
  from a small script around the functions of `agent-ab.py`.
- `--model sonnet` can be another model from one day to the next. Give the full name,
  such as `claude-sonnet-5-6`; each run records which one answered.
- An answer that names the expected places is not proven right, only likely so.
