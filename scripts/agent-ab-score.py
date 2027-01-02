#!/usr/bin/env python3
"""What Axil saves an agent, from the runs of scripts/agent-ab.py.

    python scripts/agent-ab-score.py benchmarks/results/agent-ab-2027-01-01.json
    python scripts/agent-ab-score.py --together everyday,bug-reports FILE

With --together, the named tests of the file count as one. Takes a published result file or the runs that agent-ab.py has written. Each
question counts once: the mean of its runs. The range holds 90 % of 4,000 draws
of the questions with replacement, so it says how much hangs on which questions
were asked.
"""

import argparse
import json
import random
from statistics import mean

TOKENS = ("input_tokens", "cache_write_tokens", "cache_read_tokens", "output_tokens")
MEASURES = {
    "all tokens": lambda run: sum(run[k] for k in TOKENS),
    "tool calls": lambda run: run["tool_calls"],
    "text of tool results": lambda run: run["tool_result_chars"],
    "seconds": lambda run: run["seconds"],
}


def load(path):
    text = open(path, encoding="utf-8").read()
    try:
        tests = json.loads(text)["tests"]
        return {name: test["runs"] for name, test in tests.items()}
    except (json.JSONDecodeError, KeyError):
        return {path: [json.loads(line) for line in text.splitlines()]}


def change(means, questions):
    return sum(means[q][1] for q in questions) / sum(means[q][0] for q in questions) - 1


def report(name, runs):
    groups = sorted({run["group"] for run in runs}, key=lambda g: (g != "without", g))
    print(f"\n{name}: {len(runs)} runs")
    for group in groups:
        own = [run for run in runs if run["group"] == group]
        means = [f"{label} {mean(map(f, own)):,.1f}" for label, f in MEASURES.items()]
        found, expected = (sum(run[k] for run in own) for k in ("found", "expected"))
        print(f"  {group}: {', '.join(means)}, expected places named {found} of {expected}")
    for group in groups[1:]:
        for label, f in MEASURES.items():
            means = {}
            for q in {run["question"] for run in runs}:
                pair = [
                    [f(run) for run in runs if run["question"] == q and run["group"] == g]
                    for g in ("without", group)
                ]
                if all(pair):
                    means[q] = [mean(values) for values in pair]
            questions = sorted(means)
            rng = random.Random(1)
            draws = sorted(
                change(means, rng.choices(questions, k=len(questions))) for _ in range(4000)
            )
            print(
                f"  without -> {group}, {label}: {change(means, questions):+.0%} "
                f"(90 % range {draws[200]:+.0%} to {draws[3800]:+.0%}, {len(questions)} questions)"
            )


parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
parser.add_argument("--together", metavar="TEST,TEST", help="count these tests as one")
parser.add_argument("files", nargs="+")
args = parser.parse_args()
for path in args.files:
    tests = load(path)
    if args.together:
        names = args.together.split(",")
        tests = {" + ".join(names): [run for name in names for run in tests[name]]}
    for name, runs in tests.items():
        report(name, runs)
