# Context Economics

Axil's first job is to keep an agent's **working context small**. An agent
that has to *discover* the relevant code by reading files drags a large
amount of text into its context window; an agent that asks Axil gets a
compact, pointer-shaped answer instead. A smaller working context is
cheaper, faster, and — because there is less irrelevant text to
misattribute — measurably less prone to hallucination.

This page explains the mechanisms, shows how to measure the saving on your
own repo, and records the numbers from Axil's own codebase.

## Numbers integrity (policy)

Every savings, compression, speed-up, or reduction figure Axil surfaces —
in the README, in these docs, or in CLI/MCP output — must be one of:

1. **Measured** against a real, named baseline, or
2. **Labeled an estimate**, naming the heuristic that produced it, or
3. **Sourced** to a committed, reproducible benchmark.

Never print a bare multiplier or percentage a reader (or an agent) could
mistake for a measured result. The honest pattern is used throughout this
page: the synthetic `context-savings` figure is always tagged "optimistic
ceiling," the A/B number is "equal-correctness, conditional," and every table
states what it does *not* cover. When in doubt, **show the inputs** so the
figure can be checked (e.g. `~{ratio}:1 (N index tokens vs M source tokens)`),
and mark anything derived from the `~4 chars/token` heuristic with a `~` or
`est.` rather than presenting it as a real count.

This is a contributor *and* agent rule, not a style note: a surfaced number
that can't be traced to (1), (2), or (3) is a bug — fix the number or fix the
label.

## Why smaller context helps

- **Less distractor text.** When the answer is 80 relevant tokens instead
  of 30k tokens with the right line buried inside, the model has less to
  misread. Retrieval that returns *pointers* keeps the signal-to-noise
  ratio high.
- **Headroom.** Staying off the context ceiling avoids mid-task
  compaction/truncation — the point where agents "forget" earlier
  decisions and start contradicting themselves.
- **Cost and latency.** Fewer input tokens per turn is directly fewer
  tokens billed and less to process.

## The five mechanisms

| Mechanism | Command | What it replaces |
|-----------|---------|------------------|
| Indexed summaries (~15:1) | `axil context` | Reading whole files to learn structure |
| Code proxies (structural recall) | `axil code-search`, `axil code-context` | `grep` + reading candidate files |
| Compact recall + near-dup collapse | `axil recall` (compact by default; `--budget N`) | Full-payload JSON dumps |
| Boot context | `axil boot --budget N` | Re-grepping the repo to reconstruct "where were we" |
| Persistence across sessions | any recall, next session | Re-reading everything every session |

The biggest lever is the last one: without memory, *every* session re-pays
the discovery cost. With Axil, session 2+ pays a few hundred tokens for
`axil recall "topic"` instead of tens of thousands re-reading files.

## What your sessions really took: `axil economics`

```bash
axil economics --format table        # the last 10 Claude Code sessions of this project
axil economics --sessions 3          # the same as JSON, with models and commands
```

Claude Code keeps a file for each session, with the tokens of every request as
its API counted them. `axil economics` reads these files on your computer:

| Column | Meaning |
|---|---|
| New input | What the model read for the first time (`input_tokens` and `cache_creation_input_tokens`). Measured |
| Re-read | The conversation so far, which is sent again with every request (`cache_read_input_tokens`). Measured |
| Output | What the model wrote. Measured |
| Axil's part | How much of the input is text from Axil: what its hooks added and what its commands printed, counted again for each later request until the conversation is compacted. An estimate, ~4 chars/token |
| Late hooks | Axil's hooks that Claude Code stopped because they took too long, so their text never arrived |

- **It doesn't say what Axil saved.** Nobody knows what the agent would have read
  without it. The experiment below is for that.
- Axil's part is rather too high: when a command line runs `axil` and other
  programs, all of its output is counted.
- Re-reading is usually most of the input. In one long session of Axil's own
  repository (2,728 requests, December 2026) it was 760M of 773M tokens, about
  278,000 for each request, and Axil's part was ~1.9 %. So a new session with
  `axil checkpoint` before it does more than shorter answers from Axil.
- Most of the input isn't most of the cost: a re-read token is billed at a small
  part of the price of a new one. In nine sessions (9,403 requests) re-reading was
  ~44 % of the cost, an estimate from the counted tokens and the list prices of
  Claude Opus 5.6 in December 2026.
- Nothing is stored, and no text of a session is shown. Claude Code deletes old
  session files by itself, so old sessions disappear from the report.
- Only the sessions of Claude Code are read so far. `--sessions-dir` names another
  folder with its files.

`axil analytics` counts Axil's commands from the same files, as `agent_commands`.

## What Axil adds to each request

An agent sends the whole conversation with every request, so a text from Axil at the
start of a session is paid for again and again. Input tokens of one request in Claude
Code ("Say ok."), as the API counted them, on 2027-01-01:

| Project | Without Axil | Axil 4.8.0 adds | 4.9.0 adds |
|---|---|---|---|
| new, nothing stored | 25,556 | 1,068 | 610 (−43%) |
| 12 records | 25,556 | 1,592 | 967 (−39%) |
| in use for three weeks | 25,554 | 2,200 | 1,376 (−37%) |

What is shorter:

- The instructions in `.claude/CLAUDE.md`
- The session start: at most ~500 tokens beside your pinned rules instead of ~800
  (estimated as bytes/4), without the ids of the rows, and nothing in a new project
- Four skills that only you start no longer describe themselves to the agent

The memories beside a prompt come on top (this one was too short to get any). They have
to [fit the prompt](../agents/claude-code.md#which-memories-a-prompt-gets) now. For 320
real prompts of two projects, a model rated each memory without knowing which version
showed it:

| 320 prompts | 4.8.0 | 4.9.0 |
|---|---|---|
| Memories shown | 1,600 | 1,145 (−28%) |
| Their size | 421 KB | 316 KB (−25%) |
| Useful ones among them | 270 | 251 (−7%) |
| Prompts with a useful one | 169 | 167 |

So most memories beside a prompt are still of no use for it, and a few useful ones are
lost. The limits were chosen with these prompts, so other projects can differ.

Shorter instructions could make an agent work worse, and one more request costs more
than they save. So Sonnet got a small project with a bug to find and repair:

| 14 runs each, mean | 4.8.0 | 4.9.0 |
|---|---|---|
| Bug repaired, and stored in Axil | 14 and 11 runs | 14 and 11 runs |
| Tool calls, requests | 9.5, 8.4 | 9.8, 8.3 |
| All tokens | 250,881 | 244,158 |

No harm was seen. The difference in tokens is no proof of a saving: it is smaller than
the chance between two such tests.

Data: [`benchmarks/results/request-overhead-2027-01-01.json`](https://github.com/FC4b/axildb/blob/main/benchmarks/results/request-overhead-2027-01-01.json).

## Two ways to measure — and why they disagree

There is a quick *estimate* and a real *experiment*. They give very
different numbers, and the gap is itself the lesson.

### Quick estimate: `axil context-savings`

`context-savings` runs **real recall** per task, then compares the compact
pointer block Axil returns against an **upper-bound** baseline: the full
source of every file the hits point at — i.e. *if the unaided agent read
those whole files*.

```bash
axil context-savings                       # built-in dogfood tasks
axil context-savings --task "where is auth handled"
axil context-savings --tasks tasks.json --format markdown
```

Here `--format` picks the report: `text` (the default), `markdown` (or `md`),
or `json`, the same report `--save <FILE>` writes.

On Axil's own repo this reports ~99% reduction (~557 vs ~70k tokens). **Treat
that as an optimistic ceiling, not a real-world figure.** Its baseline
assumes whole-file reads; a competent agent greps to a ~15-line range, so
the realistic baseline is far smaller. Token counts use the shared
`~4 chars/token` heuristic.

### Real experiment: same task, two sandboxes, real agents

The honest test clones one repo into two byte-identical sandboxes
(`without/` plain, `withdb/` Axil-indexed), has a **real agent** answer the
same task in each (one restricted to `grep`/read, one to the `axil` CLI),
verifies both answers against ground truth, and recomputes tokens
**mechanically** from what each agent actually consulted — counting only
tasks where *both* answers are correct.

```bash
scripts/context-ab-setup.sh        # clone flask → without/ + withdb/, index withdb
# run the scripts/context-ab.workflow.js workflow (real agents, per task)
scripts/context-ab-score.py --manifest experiments/context-ab/run.json \
  --without-root experiments/context-ab/without/flask \
  --withdb-root  experiments/context-ab/withdb/flask
```

## What the real experiment found

### The whole use: 2027-01-01 (Claude Code with and without Axil)

The other tests on this page count the text that *searching* brings into the
context, and give each agent one way to search. This one asks what a user gets:
Claude Code with Claude Sonnet 5.6, in a plain project and in one with the published
Axil 4.11.0 installed, with all its own tools in both, and every token counted, also
those that it reads again at each step. One question ran at a time, without code graphs.

| Questions | Runs | Tool calls | All tokens | Seconds | Expected places named |
|---|--:|---|---|---|---|
| 24 everyday questions (Flask, FastAPI, Django) | 48 | 3.5 → 1.5 (**−55%**, −66 to −45) | 95,727 → 69,033 (**−28%**, −36 to −18) | 9.9 → 9.2 (−7%, −13 to 0) | 48 → 48 of 48 |
| 12 Python bug reports of SWE-bench Verified | 48 | 3.3 → 2.3 (**−31%**, −47 to −16) | 100,499 → 88,741 (−12%, −24 to +2) | 12.5 → 11.5 (−8%, −17 to 0) | 47 → 49 of 52 |
| 24 TypeScript, JavaScript and Rust bug reports of SWE-bench Multilingual | 96 | 4.1 → 3.0 (**−26%**, −41 to −10) | 107,878 → 105,086 (−3%, −15 to +11) | 13.0 → 13.5 (+4%, −6 to +14) | 72 → 72 of 82 |
| all 60, each counted once | 192 | 3.7 → 2.3 (**−38%**, −46 to −29) | 101,542 → 87,396 (**−14%**, −21 to −6) | 11.7 → 11.4 (−2%, −8 to +3) | 167 → 169 of 182 |

The ranges hold 90% of 4,000 draws of the questions with replacement; what is bold is
more than chance. So for bug reports alone no saving of tokens is proven, and no saving
of time for any of them. All of these questions had been asked before, while Axil was
being improved (the older tests are [below](#the-whole-use-before-2026-12-30)), so new
ones could gain less. Data:
[`benchmarks/results/agent-ab-2027-01-01.json`](https://github.com/FC4b/axildb/blob/main/benchmarks/results/agent-ab-2027-01-01.json).

### When no place stands out

For nine of these 60 questions, all of them bug reports, Axil found no place that stands
out, and showed no code. There 4.11.0 cost tokens. Axil's instructions say that
`axil code-search` finds code, so the agent asked that first, in 44 of 45 runs. But that
searches for the same words, so nothing clearer came of it, and the agent then searched
with its own tools as it does without Axil.

Later versions say so at the prompt, in [one
line](../cli/code-search.md#code-hints-at-a-prompt). Eight of the nine were asked again, 14
times each, the three groups mixed:

| 8 bug reports without a hint, 112 runs | Tool calls | All tokens | Seconds | Expected places named |
|---|---|---|---|---|
| without Axil | 3.6 | 99,040 | 11.1 | 82 of 85 |
| with 4.11.0 | 3.6 | 114,370 (**+15%**, +5 to +26) | 13.1 (**+19%**, +6 to +31) | 78 of 85 |
| with the line | 3.6 | 102,743 (+4%, −7 to +15) | 11.8 (+7%, −1 to +15) | 67 of 68 |

Against 4.11.0 the line took 10% off the tokens (−18 to −3) and 10% off the time (−15 to
−4). With it no agent ran `axil code-search`. For this test a second hook printed the
line. The ninth project, code-server, has more than 40,000 entries in the index. These
versions searched no project so large at a prompt, so they said nothing there.
[Later ones do](#very-large-projects-2027-01-02).

Two other texts were tried before, both in the instructions instead of at the prompt:
"if no code is shown, use your own search". With one of them the other 51 questions were
asked, too. They took 18% more calls and 7% more tokens (0 to +14) than with 4.11.0 an hour
before. So the instructions stayed as they are.

### Questions in Chinese and Japanese: 2027-01-02

Up to 4.14.0, a question in another language got code only if it had the code's English
words in it. Later versions [change its words into
those](../cli/code-search.md#questions-in-other-languages). The same kind of test with the
titles of 24 real issues, 18 in Chinese and 6 in Japanese, of 12 public projects. They were
chosen at random, and the agent was asked in the same language which functions have to be
changed:

| 24 titles, 144 runs | without Axil | with Axil 4.14.0 | with the version after it | Change from without Axil |
|---|--:|--:|--:|---|
| Tool calls | 5.3 | 4.5 | 3.8 | **−29%** (−41 to −17) |
| All tokens | 128,155 | 121,776 | 114,749 | −10% (−21 to 0) |
| Seconds | 13.4 | 14.5 | 13.7 | +2% (−7 to +11) |
| Expected places named | 42 of 74 | 43 of 74 | 43 of 74 | |

From 4.14.0 to the version after it, the calls changed by **−17%** (−28 to −3) and the
tokens by −6% (−15 to +4). For six of the 24 the code shown was a right place. There the
agent made 54% fewer calls than without Axil (−73 to −28) and used 27% fewer tokens (−41 to
−12). For the Japanese titles alone nothing can be said: they are six. The agent was not
tested in the other languages. Data:
[`benchmarks/results/other-languages-2027-01-02.json`](https://github.com/FC4b/axildb/blob/main/benchmarks/results/other-languages-2027-01-02.json).

### In Codex: 2027-01-02

Up to 4.15.0, Codex got no code at the prompt from Axil: Axil's MCP server, which `axil
install --codex` registers, kept the database open for the whole session, and that locked
out the hooks. Later versions open it for each request. Eight questions of the kind "where
does this project do X?" on the source of Flask, written for this test, asked in Codex CLI
0.177.4 (gpt-6.3-astra, low effort) on Windows, with web search off:

| 8 questions | without Axil (16 runs) | with Axil 4.15.0 (8 runs) | with the version after it (16 runs) | Change from without Axil |
|---|--:|--:|--:|---|
| Shell commands | 2.4 | 2.8 | 0.5 | **−79%** (−100 to −47) |
| All tokens | 44,849 | 51,082 | 21,198 | **−53%** (−70 to −29) |
| Seconds | 14.4 | 19.7 | 8.6 | **−40%** (−56 to −18) |

Every answer named what was expected. In 12 of the 16 runs with the later version, the
agent answered from the code it got with the prompt and ran no command. Most of what it
saves is text that a request repeats and the provider reads from its cache: the tokens not
from the cache were 12,983 against 13,088. With 4.15.0 nothing was saved, and the answers
took longer than without Axil (+42% in the same round, +26 to +63).

This is the best case: one small project of 8,251 lines, and questions that code at the
prompt can answer. Real bug reports gain less, as the other tests here show. Data:
[`benchmarks/results/codex-ab-2027-01-02.json`](https://github.com/FC4b/axildb/blob/main/benchmarks/results/codex-ab-2027-01-02.json).

### Very large projects: 2027-01-02

Up to 4.13.0, a project with more than 40,000 entries in the index got no code at the
prompt. Later versions show it there, too. The same kind of test on two such projects: 24
real bug reports, 12 each of Home Assistant (4.9 million lines) and VS Code (3.3 million),
chosen at random, and asked on the code from before they were fixed. The expected places
are the functions that the fix changed. 21 of the 24 reports got code in both runs, and two
more in one of them.

| 24 bug reports, 96 runs | without Axil | with Axil 4.14.0 | |
|---|--:|--:|---|
| Tool calls | 5.5 | 3.8 | **−30%** (−42 to −18) |
| All tokens | 154,222 | 138,016 | −11% (−24 to +5) |
| Seconds | 17.4 | 19.5 | +12% (−1 to +28) |
| Expected places named | 78 of 104 | 74 of 104 | |

So it saves calls there. A saving of tokens isn't proven, and the answers rather took
longer: to find the code for a prompt took 1.0 s (Home Assistant) and 0.7 s (VS Code) in the
middle run, with four questions at a time. The places missing with Axil are all from two
reports of VS Code, and the difference is at the edge of chance. For the other 22 reports
the answers named exactly as many.

The questions ran without code graphs, and with the vector engine off. Data:
[`benchmarks/results/agent-ab-2027-01-02.json`](https://github.com/FC4b/axildb/blob/main/benchmarks/results/agent-ab-2027-01-02.json).

**This is a correction.** With 4.14.0, other figures stood here (calls −26%, tokens −7%,
seconds −4%). In those runs Axil's hooks didn't start, because of [a fault on
Windows](../getting-started/installation.md#hooks-on-windows), so the agent had Axil's
commands and instructions, but no code at the prompt. They are still in the data, marked.
The tests of 2027-01-01 and before had hooks that worked.

### The whole use before: 2026-12-30

The same test with earlier versions:

| Questions | Runs | Tool calls | All tokens | Expected places named |
|---|--:|---|---|---|
| 24 everyday questions (Flask, FastAPI, Django) | 48 | 3.5 → 2.0 (**−42%**, −53 to −29) | 97,525 → 81,792 (**−16%**, −26 to −5) | 48 → 47 of 48 |
| 12 bug reports of SWE-bench Verified, with 4.5.0 | 48 | 3.75 → 2.75 (**−27%**, −34 to −18) | 102,132 → 93,011 (**−9%**, −16 to −1) | 46 → 50 of 52 |
| the same, with the hints of 4.6.0 | 48 | 3.75 → 2.25 (**−40%**, −55 to −26) | 102,132 → 90,559 (**−11%**, −24 to 0) | 46 → 49 of 52 |

The two rows of bug reports share their 24 runs without Axil. That 4.6.0 saves more than
4.5.0 is not proven: the difference in tokens is within the noise.

**Time.** The everyday questions took 10.7 s with and without Axil. The bug
reports took 17.0 s without and 22.0 s with it, because Axil was indexing the code
of up to six projects at once in the background, and the whole PC had to wait for
that. Since then such builds take turns and let other programs go first. On
2026-12-31 the bug reports were asked again with that repair, one at a time and
with the code graphs already built:

| 12 bug reports, 48 runs each | Seconds | Tool calls | All tokens | Expected places named |
|---|---|---|---|---|
| Claude Sonnet 5.6 | 11.9 → 11.2 (−6%, −13 to +1) | 3.4 → 1.9 (**−44%**, −57 to −32) | 96,902 → 81,721 (**−16%**, −26 to −7) | 48 → 49 of 52 |
| Claude Sonnet 5.5 | 8.5 → 8.2 (−3%, −12 to +7) | 2.5 → 1.1 (**−56%**, −76 to −32) | 81,299 → 60,000 (**−26%**, −42 to −10) | 42 → 39 of 52 |

So Axil no longer makes the answers slower, but that it makes them quicker is not
proven: both ranges include no change. While a graph is being built in the
background, everything can still take longer.

**TypeScript, JavaScript and Rust.** On 2026-12-31 the same was asked about 24 bug
reports of SWE-bench Multilingual, 12 of TypeScript and JavaScript projects and 12 of
Rust projects, drawn at random and not looked at before. Axil was a build after 4.7.0,
whose hints at a prompt find the right place more often, without code graphs:

| 24 bug reports, 96 runs | Tool calls | All tokens | Seconds | Expected places named |
|---|---|---|---|---|
| all | 4.1 → 2.6 (**−36%**, −47 to −24) | 105,017 → 97,537 (**−7%**, −14 to 0) | 12.2 → 12.7 (+4%, −1 to +10) | 71 → 69 of 82 |
| TypeScript and JavaScript | 4.7 → 3.1 (**−34%**, −50 to −17) | 112,194 → 104,252 (−7%, −17 to +4) | 13.0 → 14.0 (+7%, 0 to +13) | 29 → 28 of 40 |
| Rust | 3.6 → 2.2 (**−40%**, −53 to −25) | 97,840 → 90,822 (−7%, −16 to +2) | 11.4 → 11.5 (+1%, −7 to +10) | 42 → 41 of 42 |

The saving of tokens is only just more than chance: its range ends at 0. What it depends
on is the code beside the prompt:

| Code beside the prompt | Reports | Tool calls | All tokens |
|---|---|---|---|
| with a place that the repair changed | 9 | 3.8 → 2.1 (−44%, −65 to −24) | 101,411 → 84,241 (−17%, −31 to +1) |
| without one | 7 | 3.9 → 2.6 (−31%, −46 to −13) | 103,652 → 99,734 (−4%, −10 to +4) |
| none shown | 8 | 4.8 → 3.2 (−33%, −50 to −10) | 110,268 → 110,574 (0%, −6 to +8) |

The first place that an answer named was an expected one in 36 of 48 answers with Axil
and 34 of 48 without.

**Against 4.7.0.** For 13 of the 24 reports, 4.7.0 shows other code. It was asked those
too: 3.1 → 2.4 tool calls (−22%, −44 to +5), 105,032 → 92,763 tokens (−12%, −24 to +3)
and 13.0 → 12.0 seconds (**−8%**, −14 to −2) from 4.7.0 to the new build. Against no
Axil, 4.7.0 took as many tokens for these 13.

**An earlier test, with other reports.** 24 other reports of such projects were asked
on the same day with a build after 4.6.1:

| 24 bug reports, 96 runs | Tool calls | All tokens | Seconds | Expected places named |
|---|---|---|---|---|
| all | 3.7 → 2.6 (**−29%**, −42 to −14) | 97,672 → 92,297 (−6%, −13 to +4) | 12.6 → 14.0 (+11%, 0 to +21) | 89 → 80 of 104 |
| TypeScript and JavaScript | 3.7 → 2.4 (**−36%**, −55 to −10) | 94,618 → 90,421 (−4%, −13 to +6) | 12.8 → 15.0 (+17%, +4 to +29) | 33 → 31 of 40 |
| Rust | 3.7 → 2.8 (**−23%**, −38 to −6) | 100,726 → 94,173 (−7%, −19 to +9) | 12.5 → 13.0 (+4%, −10 to +22) | 56 → 49 of 64 |

There a saving of all tokens was not proven. Two reasons could be seen in the runs:

- The agent sends its own instructions with each request, about 26,000 tokens here. It
  often puts several calls into one request, so 29% fewer calls were only 9% fewer
  requests (3.17 → 2.90). Axil added about 830 tokens to each, and the code beside the
  prompt. ([It adds less now](#what-axil-adds-to-each-request).)
- Axil showed code beside 16 of the 24 reports, and only for 5 of them a place that the
  repair changed. Those 5 took 24% fewer tokens than without Axil, the 11 others 4%
  more (from −29% to +80%), and the 8 without a block 7% fewer.

The first place that an answer named was an expected one in 39 of 48 answers with Axil
and 40 of 48 without. With Axil they named fewer further places. The hints were improved
after this test, with these reports among others, so they can't be asked again.

**Small projects.** In a project of a few files, 4.8.0 and 4.9.0 often show no code beside
a prompt although they have found the right place. 4.10.0 asks for less there. Against
4.9.0, with Claude Sonnet 5.6:

| Task | Runs | Tool calls | All tokens | Seconds |
|---|--:|---|---|---|
| Repair a bug in a web shop of five files | 24 | 8.9 → 6.8 (**−24%**, −31 to −17) | 239,569 → 199,700 (**−17%**, −22 to −11) | 22.3 → 20.7 (−7%, −13 to −1) |
| Name the functions that have to change, 24 texts | 96 | 3.5 → 1.8 (**−48%**, −57 to −38) | 115,996 → 77,476 (**−33%**, −40 to −27) | 11.5 → 9.3 (**−19%**, −24 to −14) |
| of these, 12 with a place that the repair changed in the code shown | 48 | 2.9 → 1.0 (−67%, −76 to −57) | 100,136 → 55,199 (−45%, −53 to −36) | 10.3 → 7.5 (−28%, −33 to −22) |
| and 12 without one | 48 | 4.0 → 2.6 (−34%, −44 to −22) | 131,857 → 99,754 (−24%, −32 to −16) | 12.7 → 11.1 (−12%, −18 to −6) |

The bug was repaired in all 24 runs, and both builds named 64 of 74 expected places. The
24 texts are issue titles and commit messages of public projects from the time when those
were small, drawn at random from the 137 of 1,682 for which only the new build shows code.
For the other 1,545 texts both builds show the same, so these figures are no average of
all prompts. Data:
[`benchmarks/results/small-projects-2027-01-01.json`](https://github.com/FC4b/axildb/blob/main/benchmarks/results/small-projects-2027-01-01.json).

**Larger projects.** The build after 4.10.0 asks for less [in every
project](../cli/code-search.md#code-hints-at-a-prompt), so it shows code beside 792 of
1,154 issue titles instead of 653. Against 4.10.0, in projects of 800 to 2,500 places, on
2027-01-01 with Claude Sonnet 5.6:

| Name the functions that have to change | Runs | Tool calls | All tokens | Seconds |
|---|--:|---|---|---|
| 22 issue titles | 88 | 3.3 → 1.7 (**−49%**, −58 to −40) | 101,253 → 75,016 (**−26%**, −33 to −19) | 11.9 → 10.0 (**−16%**, −21 to −11) |
| of these, 12 with a place that the repair changed in the code shown | 48 | 3.0 → 1.5 (−51%, −63 to −38) | 92,494 → 66,359 (−28%, −38 to −18) | 11.0 → 9.3 (−16%, −22 to −8) |
| and 10 without one | 40 | 3.6 → 1.9 (−47%, −60 to −33) | 111,764 → 85,404 (−24%, −33 to −14) | 12.9 → 10.9 (−16%, −23 to −8) |

4.10.0 named 61 of 78 expected places, the new build 60. The titles were drawn at random
from those for which only the new build shows code, or more than the type that the title
names. So these figures are no average of all prompts either.

The price is more code beside prompts that are about none: 5.6 of 100 get some instead of
3.3 (74 such prompts, asked in all states of the projects that the rule was made with). Ten
of them were given to the agent four times with each build, and no cost could be measured:
3.4 → 3.2 tool calls, 107,810 → 94,293 tokens (−13%, −30 to +7), 14.1 → 14.2 seconds.
One got a worse answer: a bare "can you explain that in simple words?" at the start of a
session was taken for the code shown in 3 of 4 runs. Prompts of so few words get code less
often since then, and this one gets none. Data:
[`benchmarks/results/larger-projects-2027-01-01.json`](https://github.com/FC4b/axildb/blob/main/benchmarks/results/larger-projects-2027-01-01.json).

Not covered: other languages than these, models other than Sonnet, long sessions. The first
version of this test, on 2026-12-29 with 4.2.0, found that Axil *cost* tokens
(+61%, part of it a fault of the test): its installed instructions were long and
asked for a note after each question. That was repaired in 4.3.0.

Questions, script and data: [`benchmarks/agent-ab/`](https://github.com/FC4b/axildb/tree/main/benchmarks/agent-ab).

### Search text only: v2.1.1, 2026-07-13 (three repos, tokens *and* steps)

The baseline for the search alone, measured end-to-end on **axil v2.1.1** with
disciplined Opus 4.8 agents on three public repos. Committed data:
[`benchmarks/results/context-ab/`](https://github.com/FC4b/axildb/tree/main/benchmarks/results/context-ab);
task fixtures: `benchmarks/context-ab/`. This run also measures
**steps-to-finish** (consulted tool round-trips ≈ agent turns):

Figures **pool two same-day runs** per corpus — v2 (index at the old
100 KB default cap) and v3 (index at the fixed 512 KB default) — per-run
splits are in the committed artifact:

| Corpus | task-runs (both-correct) | no Axil tok | w/ Axil tok | Token reduction | Steps |
|--------|--:|--:|--:|--:|:--|
| flask (24 files) | 20 | 22,190 | 10,476 | **52.8%** | 38 → 34 (**10% fewer**) |
| fastapi (mid) | 19 | 87,951 | **5,384** | **93.9%** | 56 → 32 (**43% fewer**) |
| **django (906 files)** | 20 | 32,978 | **8,102** | **75.4%** | 59 → 36 (**39% fewer**) |

**Sensitivity (read before quoting fastapi's 94%):** one v3 task — "where
does FastAPI run sync endpoints in a threadpool?" — cost the unaided agent
**63,311 tokens** (it read `fastapi/routing.py`, 253 KB, *whole*) versus
Axil's **94**. Excluding that single pair, fastapi is **78.5%**. It is
included because it is real behavior: whole-file reads of large files are
exactly the discovery cost a code index removes — but it shows discovery
costs are heavy-tailed and single-run aggregates are fragile.

The aggregates include per-task losses (fastapi's `APIRouter`, django's
`SQLCompiler.as_sql` — cases where a verbose fallback beat a tight grep) —
measured, not cherry-picked. Two cautionary tales on sample size: flask
read **−20%** (Axil worse) on its first 3 tasks, **+50%** at n=7, **+42%**
at n=11, and **+53%** pooled over 20 task-runs; per-run reductions ranged
flask 42–69%, fastapi 75–98%, django 72–78%. Quote the committed n and
pooling alongside any figure.

**Retrieval recall on the same tasks**: a
mechanical replay of every Axil lookup the agents actually ran, testing
whether the ground-truth answer file surfaced — flask **91%**, fastapi
**83%**, django **77%** (n = 11/12/13, index cap 512 KB;
`benchmarks/results/context-ab/code-recall-agent-queries-512k-2026-07-13.json`).
Two instructive companion artifacts are committed alongside: the
**default-config run** (fastapi drops to **58%** because the indexer's
old 100 KB default **silently skipped** `fastapi/routing.py`, 253 KB —
found by this measurement, fixed to 512 KB + a loud skip warning), and a
**verbatim-question diagnostic** (25–38%: pasting the full natural-language
question as the query underperforms badly vs the short symbol/keyphrase
queries agents actually issue — query *like an agent*).

**Released fixes re-measured (2026-07-14,
`code-recall-agent-queries-methodproxies-2026-07-14.json`).** Two index
fixes — method-level Python proxies (`Class.method` symbols) and the
ignore-boundary fix (a nested project no longer inherits its *parent*
repo's `.gitignore`, which had silently excluded Django's entire
`db/models/` subtree from every earlier run) — shipped in
**axil-indexer 2.2.0 / axildb 2.1.2** and move the same replay to flask
**91%**, fastapi **75%**, django **100%** (aggregate 83%→89%). These are
the figures the README showed until 4.5.0. Django's perfect score is both fixes
working; the fastapi/flask dips are **ranking dilution**: ~4× more symbol
proxies now compete, so broad queries can crowd the file-level answer out
of the top-5 (`fa1`, `fl10`). Result diversification across proxy kinds is
the tracked follow-up.

**SCIP does not move these numbers (yet).** Ingesting scip-python indexes
(django: 43,902 entities, 152k call edges) leaves the replay recall
identical — plain `code-search`/`fts` operate over the structural proxy
table, which gains no method-level entries from SCIP (`proxy_backfill`
upgrades only *provisional* regex entities, absent in a fresh index). The
remaining misses (`SQLCompiler.as_sql`, `QuerySet._fetch_all`) are a
proxy-granularity gap; minting method-level proxies from SCIP definitions
is the tracked next step
(`code-recall-agent-queries-scip-2026-07-13.json`).

### Earlier runs — 2026-06, flask + django only (the discipline lesson)

The original three runs, each counting only tasks both agents answered
correctly:

| Run | Corpus | Agent | no Axil | w/ Axil | Result |
|-----|--------|-------|--:|--:|:--|
| 1 | flask (24 files) | naive | 3,018 | 7,525 | Axil **2.5× worse** |
| 2 | flask (24 files) | disciplined | 4,695 | 5,519 | ~parity |
| 3 | **django (906 files)** | disciplined | 11,218 | **3,006** | **Axil 3.7× cheaper (73%)** |

"disciplined" = the agent leads with cheap `code-search`/`fts` and uses the
heavy `code-context` bundle at most once.

**The saving is real but conditional:**

1. **Axil wins big on large codebases + semantic questions** ("where does
   the ORM compile a QuerySet to SQL?"). The unaided agent has no obvious
   symbol to grep, so it greps several guesses and reads multi-hundred-line
   ranges across the tree (Django URL resolver: 2,250 tok); Axil answers
   from two `code-search` calls (193 tok). Per-task savings on Django ran
   35–95%.
2. **On a tiny idiomatic repo it only ties.** When the agent knows to
   `rg "def jsonify"` and read 15 lines, grep is near-free — Axil's compact
   lookup matches it but can't beat it, and a single `code-context`
   fallback tips a couple of tasks negative.
3. **Usage discipline matters** (run 1 → 2: −149% → parity). `code-search`/
   `fts` cost ~80 tok/hit; `code-context` is a 0.5–2.2k-token JSON
   *task-brief assembler*, not a symbol locator. Lead with the former.

> **The synthetic `context-savings` ~99% is an optimistic ceiling** — its
> baseline assumes reading whole files. The defensible, equal-correctness
> numbers (v2.1.1, 2026-07-13, 39 pooled task-runs) are **~75% on a large
> repo, ~94% mid-size (~78% excluding one whole-file-read outlier), ~53%
> on a tiny one** — smallest on tiny repos where a tight `grep`+range-read
> is already cheap, largest wherever unaided discovery hits big files.

## Fixing the conditional: lean `code-context`

Every Axil *loss* above was the same line item — a `code-context` call,
which returned a fat JSON bundle (`relevant_code` + `graph_neighbors` +
`similar_context` + `recent_changes` + scores/ids/nulls) at 0.5–2.2k tokens.
As a *symbol locator* that is mostly noise. `code-context` now defaults to a
**compact** output — just the ranked `path:line symbol — why` pointer lines
(use `--context-format json` for the full bundle). On the same query that
cost 900 tokens of JSON, the compact form is **145 tokens (−84%)**.

Re-scoring the same agent trajectories with the lean output flips the
result:

| Run | before | after lean `code-context` |
|-----|--:|--:|
| flask (small) disciplined | −18% (Axil worse) | **+14% (Axil wins)** |
| django (large) disciplined | +73% | **+80%** |

So the conditional is largely closed: with compact output Axil is
net-cheaper on **both** small and large repos. The remaining per-task
negatives are recall *misses* — the agent pays for extra queries when the
first lookup doesn't surface the answer.

The 2026-07-13 v2.1.1 live runs (fresh agents, not re-scored
trajectories — see the current headline above) confirm the direction of
this prediction and land higher: flask **+53%**, django **+75%** (pooled).

## Recall output discipline: compact default + near-dup collapse

The `code-context` fix above made *one* command compact by default. The same
discipline now applies to `axil recall` itself:

- **Compact is the default.** `axil recall` returns `{id, score, table,
  summary}` per hit instead of the full record JSON. The dropped detail is
  one call away — every hit carries its `id`, and `axil get <id>` (or
  `--recall-format full`) expands it. Lossy on the wire, lossless on demand.
- **Near-duplicate collapse.** Before truncating to `top_k`, recall collapses
  near-identical, **same-table** hits (a lexical 64-bit SimHash, Hamming ≤ 3)
  into the highest-scored representative, so the scarce slots aren't spent on
  near-exact restatements. It is deliberately conservative — only near-*exact*
  redundancy collapses, never distinct content — and it is scoped to a single
  table so a downstream `--table` filter can't silently lose a record. Needs no
  vector index. Disable with `--no-dedup`.

**Measured on the same Django + Flask `context-ab` corpora**, routing the 15
ground-truth questions through `axil recall` and comparing the old default
(full + no-dedup) against the new default (compact + dedup), same binary and
DB, back-to-back. Ranking and ids are identical across the two, so correctness
is held equal *by construction*:

| Corpus | recall, old (full) | recall, new (compact+dedup) | Reduction |
|--------|-------------------:|----------------------------:|----------:|
| **Django** (8 questions) | 9,192 tok | **1,720 tok** | **81.3%** |
| **Flask** (7 questions) | 8,780 tok | **1,530 tok** | **82.6%** |
| **Both** | 17,972 tok | **3,250 tok** | **81.9%** |

Attribution from a three-way split (full → compact → compact+dedup): essentially
**all** of the win is the compact projection. On these freshly-indexed code
repos same-table near-duplicate collapse contributes **~0%** — their apparent
near-dups are *cross-table* (a file proxy and its symbol proxy, in different
`_idx_*` tables), which collapse deliberately does **not** merge (doing so would
let a `--table` filter silently drop a record). Same-table near-exact dups are
rare in a fresh index, so dedup stays a quiet safety net here.

> **Scope — read this before quoting the number.** This measures the **`axil
> recall` surface specifically**, *not* the grep-vs-Axil A/B above. The
> headline 73–80% figures came from `code-search`/`fts`, which were already
> pointer-shaped and are unchanged by this work. Quote 81.9% as "how much
> compact-default recall saves over the old full-JSON recall," not as a new
> grep-vs-Axil number.

One honest detail: same-table near-dup collapse found **0** duplicates on Axil's
own maintained `.axil` (insert-time supersede already keeps it dup-light) and
**~0** on these fresh external repos (their redundancy was cross-table, which it
correctly leaves alone). It is a zero-cost safety net that earns its keep only
when a single table accumulates genuine near-exact restatements — common on an
un-curated store written via raw `store` without embedding.

## Recall quality: why misses happen, and the fix

Measuring recall@k on the ground-truth tasks (`scripts/recall-quality.py`)
exposed the real gap. On the large corpus, semantic queries had **recall@1
= 0%** — and the cause was *not* a reranker. Three root causes, fixed in
order of leverage:

1. **Text-sparse symbol proxies.** A class with no docstring embedded as
   *just its breadcrumb* (`URLResolver` → 13 tokens), so a conceptual query
   had nothing to match. **Fix:** the parser adds the class's base classes
   and a **method-name digest** to the proxy text — the method names
   (`resolve`, `compile`, `as_sql`) *are* the concept terms.
2. **CamelCase-blind, single-token name boost.** `"url resolver"` couldn't
   boost `URLResolver` because the boost matched the whole query as one
   token and never split CamelCase. **Fix:** a per-term, CamelCase-aware
   **identity boost** rewards a proxy for each query content-word in its
   symbol/path/breadcrumb, over a larger candidate pool.
3. **Raw-similarity-polluted fusion (the big one).** The RRF fusion seeded
   each entry with the backend's *raw* score (vector cosine ~0.7 vs BM25
   ~0.9–15, different scales) and only *added* the rank term + boost on top
   — so raw magnitudes dominated and both RRF and the boost were rounding
   errors. **Fix:** fusion is now **pure RRF** (entries start at 0), so rank
   + boost actually decide. Plus **query-side expansion** — the query's
   content words concatenated (`"url resolver"` → `"urlresolver"`, which the
   embedder matches to `URLResolver`) and a small synonym/abbrev bridge.

Result — recall@k jumped:

| Metric | before | after |
|--------|-------:|------:|
| django file recall@3 | 38% | **62%** |
| django file recall@5 | 50% | **75%** |
| django clean queries hitting top-5 | 1/6 | **5/6** |
| flask file recall@1 | 29% | **71%** |
| dogfood gate top-3 symbol | 20% | **40%** |

No regression (fixture 100/100, dogfood improved). `"url resolver"`,
`"migration autodetector"`, and `"WSGI handler"` now rank **0**. Remaining
hard case: short queries with many same-named classes (`"SQL compiler"` —
django ships a base plus per-backend compilers). Memory recall is a separate
path (`fuse_signals` in `src/scoring.rs`) and is unaffected.

> **Takeaway for agents:** for "where is X" use `axil code-search` / `axil
> fts` (now boosted on symbol-name matches); `axil code-context` is lean by
> default and safe to use as a one-shot task brief.

Full write-up, per-task traces, and caveats live in
`experiments/context-ab/report.md` after a run.

See also: [Performance](./performance.md), [Retrieval Pipeline](./retrieval-pipeline.md),
[Indexing & Scale](./indexing-and-scale.md).
