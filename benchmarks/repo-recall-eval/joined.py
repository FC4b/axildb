#!/usr/bin/env python3
"""Records joined through a link or a span in each build's top K, how many of
them are relevant (labels from queries.json), and the relevant records one
build holds in its top K and the other does not.
Usage: joined.py QUERIES CORPUS K NAME=BIN:DB [NAME=BIN:DB]"""
import json
import re
import subprocess
import sys

qp, cdir, k = sys.argv[1:4]
k = int(k)
builds = [a.split("=", 1) for a in sys.argv[4:]]
keys = json.load(open(f"{cdir}/keys.json"))
meta = {}
for line in open(f"{cdir}/corpus.jsonl"):
    r = json.loads(line)
    if r.get("kind") == "record":
        meta[r["id"]] = dict(table=r["table"], date=r["created_at"][:10],
                             subject=r["data"].get("subject") or r["data"].get("summary"))


def relevant(q):
    if "keys" in q:
        return {keys[x] for x in q["keys"] if x in keys}
    rule = q["rule"]
    rx = re.compile(rule["re"], re.I)
    return {rid for rid, m in meta.items()
            if m["table"] == "commits" and rule["from"] <= m["date"] <= rule["to"]
            and rx.search(m["subject"] or "")}


def run(spec, q):
    b, db = spec.split(":", 1)
    p = subprocess.run([b, "--db", db, "recall", q, "--top-k", str(k), "--explain",
                        "--recall-format", "full", "--no-widen"], capture_output=True, text=True)
    rows = json.loads(p.stdout) if p.stdout.strip() else []
    return [(r["id"], (r.get("explanation") or {}).get("joined_via")) for r in rows]


tot = {n: {"graph": 0, "window": 0, "graph_rel": 0, "window_rel": 0} for n, _ in builds}
for q in json.load(open(qp))["queries"]:
    rel = relevant(q)
    got = {n: run(spec, q["q"]) for n, spec in builds}
    line = [q["id"]]
    for n, rows in got.items():
        j = [(i + 1, via, rid in rel) for i, (rid, via) in enumerate(rows) if via]
        for _, via, r in j:
            tot[n][via] += 1
            tot[n][via + "_rel"] += r
        line.append(f"{n}: joined {len(j)} rel {[(i, v) for i, v, r in j if r]}")
    names = list(got)
    if len(names) == 2:
        a = {rid for rid, _ in got[names[0]]} & rel
        b = {rid for rid, _ in got[names[1]]} & rel
        line.append(f"relevant only in {names[0]} {len(a - b)}, only in {names[1]} {len(b - a)}")
    print(" | ".join(line))
print("totals in top", k, json.dumps(tot))
