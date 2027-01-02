#!/usr/bin/env python3
"""Ask an agent the same questions in a project with and without Axil.

    python scripts/agent-ab.py --questions benchmarks/agent-ab/everyday.json \\
        --without /tmp/ab/without --with /tmp/ab/with --axil ~/.cargo/bin/axil \\
        --out runs.jsonl

`--without` and `--with` each hold one folder per project, named as in the
questions. See benchmarks/agent-ab/README.md for how to make them. The agent is
Claude Code without a window. It may use all it has to read and search in both
folders; in the second one it also has what `axil install` put there.

The runs go through the subscription that Claude Code is signed in with: keys
for paid access are taken out of its environment, and the script stops at a
usage limit. It goes on where it stopped when it is started again.
"""

import argparse
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

PAID = ("ANTHROPIC_", "CLAUDE_CODE_USE_", "AWS_", "OPENAI_", "GOOGLE_API", "GEMINI_API")
SESSION = ("CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SESSION_ID")
TOOLS = ["Read", "Grep", "Glob", "Bash(axil:*)"]
TOOLS += [f"Bash({name}:*)" for name in ("grep", "find", "sed", "head", "cat", "ls", "cd")]
END = {
    "everyday": "\n\nAnswer in at most 120 words. Name each file and function.",
    "bug-reports": "\n\n---\nWhich functions, methods or classes of this project have to be "
    "changed to fix this? Only find them; change nothing. Answer in at most 120 words: at most "
    "5 places, the most likely first, each as `path/file:Class.method`.",
}


def environment(axil):
    """This one without paid access, and with `axil` only for its own group."""
    env = {
        k: v for k, v in os.environ.items() if not k.upper().startswith(PAID) and k not in SESSION
    }
    dirs = [d for d in env["PATH"].split(os.pathsep) if not shutil.which("axil", path=d)]
    env["PATH"] = os.pathsep.join(([str(axil.parent)] if axil else []) + dirs)
    env["AXIL_PROJECTS"] = "off"
    return env


def reset(project, start_states):
    """The database as it was before the first run: no run learns from another."""
    database, start = project / ".axil", start_states / project.name
    if not start.exists():
        shutil.copytree(database, start)
        return
    for _ in range(60):
        try:
            shutil.rmtree(database)
            break
        except FileNotFoundError:
            break
        except OSError:  # a process of the last run still has it open
            time.sleep(1)
    shutil.copytree(start, database)


def is_named(place, answer):
    """A place is one of several texts, or `path/file.py:Class.method`, of which
    the file and the last name count. In `path/file.py:` it is the file alone."""
    answer = answer.replace("\\", "/").lower()
    for text in place:
        path, _, name = text.lower().partition(":")
        if path.split("/")[-1] in answer and name.split(".")[-1] in answer:
            return True
    return False


def ask(claude, question, end, project, env, model):
    cmd = [claude, "-p", "--model", model, "--output-format", "stream-json", "--verbose"]
    cmd += ["--include-hook-events"]
    cmd += ["--setting-sources", "project", "--strict-mcp-config", "--allowedTools", *TOOLS]
    started = time.time()
    done = subprocess.run(
        cmd, cwd=project, env=env, input=question["task"] + end,
        capture_output=True, text=True, encoding="utf-8", timeout=900,
    )
    seconds = round(time.time() - started)
    events = [json.loads(line) for line in done.stdout.splitlines() if line.startswith("{")]
    result = next((e for e in events if e.get("type") == "result"), {})
    parts = {"assistant": [], "user": []}
    for event in events:
        message = event.get("message")
        if isinstance(message, str):  # a notice of the agent, not a turn
            print(f"  notice ({event.get('type')}, {event.get('subtype')}): {message[:300]}", flush=True)
        elif event.get("type") in parts and isinstance((message or {}).get("content"), list):
            parts[event["type"]] += message["content"]
    shown = [p.get("content") for p in parts["user"] if p.get("type") == "tool_result"]
    used = result.get("modelUsage", {}).values()
    tokens = {
        name: sum(model.get(key, 0) for model in used)
        for name, key in (
            ("input_tokens", "inputTokens"),
            ("cache_write_tokens", "cacheCreationInputTokens"),
            ("cache_read_tokens", "cacheReadInputTokens"),
            ("output_tokens", "outputTokens"),
        )
    }
    limits = [e.get("rate_limit_info", {}) for e in events if e.get("type") == "rate_limit_event"]
    start = next((e for e in events if e.get("subtype") == "init"), {})
    key = start.get("apiKeySource")
    stop = key not in ("none", None) or any(
        i.get("isUsingOverage") or i.get("status") not in ("allowed", "allowed_warning", None)
        for i in limits
    )
    if not result or result.get("is_error"):
        return None, stop, done.stderr[-500:] or str(result.get("result"))
    # A hook that fails does so without a word, and then it isn't Axil that is measured.
    failed = [e for e in events if e.get("subtype") == "hook_response" and e.get("exit_code")]
    if failed:
        said = failed[0].get("stderr") or failed[0].get("output")
        return None, stop, f"{len(failed)} hooks failed: {said}"[:500]
    answer = result.get("result") or ""
    row = {
        # A short name such as `sonnet` can be another model tomorrow.
        "model": start.get("model"),
        **tokens,
        "tool_calls": sum(p.get("type") == "tool_use" for p in parts["assistant"]),
        "tool_result_chars": sum(len(s if isinstance(s, str) else json.dumps(s)) for s in shown),
        "seconds": seconds,
        "found": sum(is_named(place, answer) for place in question["expect"]),
        "expected": len(question["expect"]),
    }
    return row, stop, answer


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--questions", type=Path, required=True)
    parser.add_argument("--without", type=Path, required=True)
    parser.add_argument("--with", dest="with_", type=Path, required=True)
    parser.add_argument("--axil", type=Path, required=True, help="the program to test")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--model", default="sonnet", help="best with its full name")
    parser.add_argument("--runs", type=int, default=1, help="per question and group")
    parser.add_argument("--only", help="the id of one question")
    args = parser.parse_args()

    claude = shutil.which("claude") or sys.exit("Claude Code isn't on the PATH")
    questions = json.loads(args.questions.read_text(encoding="utf-8"))
    if args.only:
        questions = [q for q in questions if q["id"] == args.only]
    if any("task" not in q for q in questions):
        sys.exit("a question has no `task`: see benchmarks/agent-ab/README.md")
    kind = "bug-reports" if args.questions.stem.startswith("bug-reports") else "everyday"
    end = END[kind]
    done = set()
    if args.out.exists():
        for line in args.out.read_text(encoding="utf-8").splitlines():
            run = json.loads(line)
            done.add((run["question"], run["group"], run["run"]))
    jobs = [(q, g, r) for r in range(args.runs) for q in questions for g in ("without", "axil")]
    # Mixed, so that a busy hour doesn't fall on one group alone.
    random.Random(1).shuffle(jobs)
    states = Path(tempfile.mkdtemp(prefix="agent-ab-"))
    for question, group, number in jobs:
        if (question["id"], group, number) in done:
            continue
        axil = args.axil.resolve() if group == "axil" else None
        project = (args.with_ if axil else args.without) / question["project"]
        if axil:
            reset(project, states)
        row, stop, said = ask(claude, question, end, project, environment(axil), args.model)
        name = f"{question['id']} {group} {number}"
        if row:
            row = {"question": question["id"], "group": group, "run": number, **row}
            with args.out.open("a", encoding="utf-8") as out:
                out.write(json.dumps(row) + "\n")
            print(name, f"{row['tool_calls']} calls, {row['found']} of {row['expected']}", flush=True)
        else:
            print(name, "FAILED:", said, flush=True)
        if stop:
            sys.exit("stopped: a usage limit, paid usage or an API key")
    shutil.rmtree(states, ignore_errors=True)


if __name__ == "__main__":
    main()
