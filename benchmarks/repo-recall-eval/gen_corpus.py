#!/usr/bin/env python3
"""Build an axil-export-jsonl corpus from a repo checkout: git commits (the
hook's `commits` schema, created_at = author date) and docs split by heading
(table `docs`, created_at = last commit touching the file), plus edges:
commit -touches-> doc sections of the doc files it changed (heading-word
overlap, max 3 per file; else first section)."""
import json, os, random, re, subprocess, sys
from datetime import datetime, timezone, timedelta

repo, out_dir = sys.argv[1], sys.argv[2]
os.makedirs(out_dir, exist_ok=True)
random.seed(1234)
CROCK = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"

def ulid(ts: datetime) -> str:
    ms = int(ts.timestamp() * 1000)
    rnd = random.getrandbits(80)
    n = (ms << 80) | rnd
    s = []
    for _ in range(26):
        s.append(CROCK[n & 31])
        n >>= 5
    return "".join(reversed(s))

def git(*args):
    return subprocess.run(["git", "-C", repo, *args], capture_output=True, text=True, check=True).stdout

# ---- commits
raw = git("log", "--format=%x1e%H%x1f%aI%x1f%an%x1f%s%x1f%b%x1f", "--name-only")
commits = []
for chunk in raw.split("\x1e")[1:]:
    parts = chunk.split("\x1f")
    sha, date, author, subject, body = parts[:5]
    files = [l for l in parts[5].splitlines() if l.strip()] if len(parts) > 5 else []
    commits.append(dict(sha=sha, date=date, author=author, subject=subject.strip(), body=body.strip(), files=files))

# ---- docs
doc_files = sorted(p for p in git("ls-files", "*.md").splitlines()
                   if p and not p.startswith("tests/fixtures"))

HEAD_RE = re.compile(r"^(#{1,3})\s+(.*)$")
sections = []  # dict(key, path, heading, text, created)
for path in doc_files:
    last = git("log", "-1", "--format=%aI", "--", path).strip()
    if not last:
        continue
    base_ts = datetime.fromisoformat(last).astimezone(timezone.utc)
    text = open(os.path.join(repo, path), encoding="utf-8").read()
    cur_head, cur_lines, idx, in_code = "(intro)", [], 0, False
    def flush():
        global idx
        body = "\n".join(cur_lines).strip()
        if len(body) >= 60:
            sections.append(dict(key=f"{path}#{idx}", path=path, heading=cur_head, text=body,
                                 created=base_ts + timedelta(seconds=idx)))
            idx += 1
    for line in text.splitlines():
        if line.startswith("```"):
            in_code = not in_code
        m = HEAD_RE.match(line) if not in_code else None
        if m:
            flush()
            cur_head, cur_lines = m.group(2).strip(), []
        else:
            cur_lines.append(line)
    flush()

recs = []
key_to_id = {}
for c in commits:
    ts = datetime.fromisoformat(c["date"]).astimezone(timezone.utc)
    rid = ulid(ts)
    key_to_id["commit:" + c["sha"][:10]] = rid
    content = c["subject"] if not c["body"] else f"{c['subject']}\n\n{c['body']}"
    recs.append(dict(kind="record", table="commits", id=rid, created_at=ts.isoformat().replace("+00:00", "Z"),
                     data=dict(sha=c["sha"], summary=c["subject"], content=content, subject=c["subject"],
                               body=c["body"], author=c["author"], committed_at=c["date"], files=c["files"])))
for s in sections:
    rid = ulid(s["created"])
    key_to_id["doc:" + s["key"]] = rid
    recs.append(dict(kind="record", table="docs", id=rid, created_at=s["created"].isoformat().replace("+00:00", "Z"),
                     data=dict(path=s["path"], heading=s["heading"], summary=f"{s['path']} > {s['heading']}",
                               content=f"{s['heading']}\n\n{s['text']}")))

by_path = {}
for s in sections:
    by_path.setdefault(s["path"], []).append(s)
WORD = re.compile(r"[a-z][a-z0-9_-]{3,}")
edges = []
for c in commits:
    cw = set(WORD.findall((c["subject"] + " " + c["body"]).lower()))
    cid = key_to_id["commit:" + c["sha"][:10]]
    for f in c["files"]:
        secs = by_path.get(f)
        if not secs:
            continue
        scored = sorted(secs, key=lambda s: -len(cw & set(WORD.findall(s["heading"].lower()))))
        picked = [s for s in scored[:3] if cw & set(WORD.findall(s["heading"].lower()))] or [secs[0]]
        for s in picked:
            edges.append(dict(kind="edge", **{"from": cid}, edge_type="touches", to=key_to_id["doc:" + s["key"]], props={}))

recs.sort(key=lambda r: r["id"])
with open(os.path.join(out_dir, "corpus.jsonl"), "w") as fh:
    fh.write(json.dumps(dict(kind="header", format="axil-export-jsonl", format_version=1, axil_version="3.0.0",
                             record_count=len(recs), edge_count=len(edges))) + "\n")
    for r in recs:
        fh.write(json.dumps(r) + "\n")
    for e in edges:
        fh.write(json.dumps(e) + "\n")
json.dump(key_to_id, open(os.path.join(out_dir, "keys.json"), "w"), indent=0)
with open(os.path.join(out_dir, "commits.tsv"), "w") as fh:
    for c in commits:
        fh.write(f"{c['sha'][:10]}\t{c['date'][:10]}\t{c['subject']}\t{','.join(f for f in c['files'] if f.startswith('docs/'))}\n")
with open(os.path.join(out_dir, "sections.tsv"), "w") as fh:
    for s in sections:
        fh.write(f"{s['key']}\t{s['created'].date()}\t{s['heading']}\t{len(s['text'])}\n")
print(len(commits), "commits", len(sections), "sections", len(edges), "edges")
