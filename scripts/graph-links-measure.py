#!/usr/bin/env python3
"""How well the memories of a database are linked to the code they name.

    axil export --include-system --out export.jsonl
    python scripts/graph-links-measure.py export.jsonl [--sample 20]

Run it from the root of the repository the database is about: it reads the
history of the current branch. It only reads. Prints JSON with

- `links`: how many names in memories are linked to a symbol, and how many
  memories that reaches;
- `checked_names`: how the links compare with tests/fixtures/graph-links/names.jsonl,
  names from this repository's memories, each with what a person says it
  means. Many were picked because they are easy to get wrong, so `precision` is
  a lower bound for all links;
- `edited_functions`: for how many past edits of a file a memory about one of
  the functions in the edit existed already;
- `edited_files`: the same question for the whole file, asked of the files that
  were edited most. Only counts memories that don't name the file themselves:
  the others are found without a graph.

`--sample N` prints N of the hits of `edited_functions` to stderr, for reading.
What memories say is private, so don't commit that part.
"""

import argparse
import collections
import datetime
import json
import os
import random
import re
import subprocess
import sys

FIXTURE = os.path.join(
    os.path.dirname(__file__), "..", "tests", "fixtures", "graph-links", "names.jsonl"
)
DAYS = 120
TOP_FILES = 40


def time_of(text):
    text = re.sub(r"\.(\d{6})\d*", r".\1", text).replace("Z", "+00:00")
    return datetime.datetime.fromisoformat(text)


def without_version(symbol):
    parts = symbol.split(" ", 4)
    return f"{parts[2]} {parts[4]}" if len(parts) == 5 else symbol


class Export:
    def __init__(self, path):
        self.rows, edges = {}, []
        with open(path, encoding="utf-8") as lines:
            for line in lines:
                item = json.loads(line)
                if item.get("kind") == "record":
                    self.rows[item["id"]] = item
                elif item.get("kind") == "edge":
                    edges.append(item)
        entity = lambda id: self.rows.get(id, {}).get("table") == "_entities"
        self.symbol_of = {}
        for edge in edges:
            if edge["edge_type"] == "names" and entity(edge["from"]) and entity(edge["to"]):
                self.symbol_of[edge["from"]] = edge["to"]
        # Each memory with the symbols it is linked to, itself or by a name.
        self.about = collections.defaultdict(set)
        self.direct = 0
        for edge in edges:
            if edge["edge_type"] != "mentions" or not self.is_memory(edge["from"]):
                continue
            if self.is_symbol(edge["to"]):
                self.about[edge["from"]].add(edge["to"])
                self.direct += 1
            elif edge["to"] in self.symbol_of:
                self.about[edge["from"]].add(self.symbol_of[edge["to"]])

    def is_memory(self, id):
        row = self.rows.get(id)
        if row is None or row["table"].startswith("_"):
            return False
        return row["data"].get("_origin") != "fallback_capture"

    def is_symbol(self, id):
        row = self.rows.get(id, {"data": {}})["data"]
        return row.get("source_text") == "scip"

    def defined_in(self, id):
        row = self.rows[id]["data"]
        return (row.get("def_path") or "").replace("\\", "/")

    def names_file(self, memory, file):
        return os.path.basename(file).lower() in json.dumps(self.rows[memory]["data"]).lower()

    def summary(self, memory):
        data = self.rows[memory]["data"]
        text = data.get("summary") or data.get("error") or data.get("fact") or json.dumps(data)
        return text.replace("\n", " ")[:300]


def links(export):
    tables = collections.Counter(export.rows[m]["table"] for m in export.about)
    return {
        "memories": sum(export.is_memory(id) for id in export.rows),
        "names_linked_to_a_symbol": len(export.symbol_of),
        "memories_linked_to_a_symbol": len(export.about),
        "links_from_memories": sum(map(len, export.about.values())),
        "of_these_without_a_name_between": export.direct,
        "memories_by_table": dict(tables.most_common()),
    }


def checked_names(export):
    rows = collections.defaultdict(list)
    for id, row in export.rows.items():
        if row["table"] == "_entities" and not export.is_symbol(id):
            for name in {row["data"].get("name"), row["data"].get("source_text")}:
                rows[name].append(id)
    count, wrong, missed = collections.Counter(), [], []
    with open(FIXTURE, encoding="utf-8") as lines:
        checked = [json.loads(line) for line in lines]
    for item in checked:
        ids = rows.get(item["name"])
        if not ids:
            count["not_in_this_database"] += 1
            continue
        got = {export.symbol_of[id] for id in ids if id in export.symbol_of}
        got = {without_version(export.rows[id]["data"]["canonical_id"]) for id in got}
        if got - {item["symbol"]}:
            count["wrong"] += 1
            wrong.append(item["name"])
        elif got:
            count["right"] += 1
        elif item["symbol"] is None:
            count["rightly_not_linked"] += 1
        else:
            count["missed"] += 1
            missed.append(item["name"])
    linked = count["right"] + count["wrong"]
    return {
        "names": len(checked),
        **count,
        "precision": round(count["right"] / linked, 3) if linked else None,
        "wrong_names": wrong,
        "missed_names": missed,
    }


def git(*args):
    out = subprocess.run(["git", *args], capture_output=True, check=True).stdout
    return out.decode("utf-8", "replace").split("\n")


def past_edits():
    """(commit, time, file) with the functions and types its hunks are in."""
    edits, commit, when, file = collections.defaultdict(set), None, None, None
    since = f"--since={DAYS} days ago"
    for line in git("log", "--no-merges", since, "-p", "-U0", "--format=@C@ %H %cI", "--", "*.rs"):
        if line.startswith("@C@ "):
            _, commit, when = line.split()
        elif line.startswith("+++ b/"):
            file = line[6:].strip()
        elif line.startswith("@@"):
            found = re.search(r"@@.*@@.*\b(?:fn|struct|enum|trait)\s+(\w+)", line)
            if found:
                edits[(commit, time_of(when), file)].add(found[1])
    return edits


def edited_functions(export, sample):
    about = collections.defaultdict(set)
    for memory, symbols in export.about.items():
        if export.rows[memory]["table"] == "commits":
            continue
        for symbol in symbols:
            name = export.rows[symbol]["data"].get("name")
            about[(export.defined_in(symbol), name)].add(memory)
    edits, hits, unnamed, shown = past_edits(), 0, 0, []
    for (_, when, file), functions in edits.items():
        found = {
            (memory, function)
            for function in functions
            for memory in about.get((file, function), ())
            if time_of(export.rows[memory]["created_at"]) < when
        }
        hits += bool(found)
        unnamed += any(not export.names_file(memory, file) for memory, _ in found)
        shown += [(file, function, memory) for memory, function in found]
    # The same memory about the same function is one thing to judge.
    shown = sorted(set(shown))
    random.Random(1).shuffle(shown)
    for file, function, memory in shown[:sample]:
        print(f"- {file} {function} | {export.rows[memory]['table']}", file=sys.stderr)
        print(f"    {export.summary(memory)}", file=sys.stderr)
    return {
        "days": DAYS,
        "file_edits": len(edits),
        "with_an_earlier_memory": hits,
        "share": round(hits / len(edits), 3) if edits else None,
        "of_these_with_one_that_does_not_name_the_file": unnamed,
        "different_hits": len(shown),
    }


def edited_files(export):
    since = f"--since={DAYS} days ago"
    changed = git("log", since, "--name-only", "--format=", "--", "*.rs")
    most = [f for f, _ in collections.Counter(filter(None, changed)).most_common()]
    top = [f for f in most if os.path.exists(f)][:TOP_FILES]
    about = collections.defaultdict(set)
    for memory, symbols in export.about.items():
        if export.rows[memory]["table"] != "commits":
            for symbol in symbols:
                about[export.defined_in(symbol)].add(memory)
    more = {f: sum(not export.names_file(m, f) for m in about[f]) for f in top}
    return {
        "files": len(top),
        "with_such_a_memory": sum(map(bool, more.values())),
        "such_memories": sum(more.values()),
        "most": dict(sorted(more.items(), key=lambda item: -item[1])[:4]),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("export")
    parser.add_argument("--sample", type=int, default=0)
    args = parser.parse_args()
    export = Export(args.export)
    result = {
        "commit": git("rev-parse", "--short", "HEAD")[0],
        "links": links(export),
        "checked_names": checked_names(export),
        "edited_functions": edited_functions(export, args.sample),
        "edited_files": edited_files(export),
    }
    print(json.dumps(result, indent=1))


if __name__ == "__main__":
    main()
