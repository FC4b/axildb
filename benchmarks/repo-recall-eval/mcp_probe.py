#!/usr/bin/env python3
"""MCP recall through `axil mcp` (stdio JSON-RPC), base vs head: same ids and keys?
Usage: mcp_probe.py BASE_BIN BASE_DB HEAD_BIN HEAD_DB query..."""
import json, subprocess, sys
bb, bdb, hb, hdb = sys.argv[1:5]
qs = sys.argv[5:]
def call(b, db):
    msgs = [{"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0"}}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"}]
    for i, q in enumerate(qs):
        msgs.append({"jsonrpc": "2.0", "id": i + 1, "method": "tools/call", "params": {"name": "recall", "arguments": {"query": q, "top_k": 5}}})
    p = subprocess.run([b, "--db", db, "mcp"], input="\n".join(json.dumps(m) for m in msgs) + "\n", capture_output=True, text=True, timeout=120)
    out = {}
    for line in p.stdout.splitlines():
        try:
            m = json.loads(line)
        except json.JSONDecodeError:
            continue
        if m.get("id", 0) >= 1:
            content = m.get("result", {}).get("content", [{}])
            text = content[0].get("text", "") if content else ""
            try:
                rows = json.loads(text)
            except json.JSONDecodeError:
                rows = text
            out[m["id"]] = rows
    return out, p.stderr[-300:]
b, be = call(bb, bdb); h, he = call(hb, hdb)
for i, q in enumerate(qs, 1):
    bi = [r["id"] for r in b.get(i, [])] if isinstance(b.get(i), list) else b.get(i)
    hi = [r["id"] for r in h.get(i, [])] if isinstance(h.get(i), list) else h.get(i)
    bk = sorted({k for r in b.get(i, []) for k in r}) if isinstance(b.get(i), list) else None
    hk = sorted({k for r in h.get(i, []) for k in r}) if isinstance(h.get(i), list) else None
    print(q, "| ids same:", bi == hi, "| keys same:", bk == hk, hk, "| n", len(bi or []))
if not b or not h:
    print("stderr base:", be, "head:", he)
