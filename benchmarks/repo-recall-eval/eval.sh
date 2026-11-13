#!/bin/bash
# The repository recall eval, end to end: a store built from this
# repository's history, 29 labelled queries (queries.json), and recall@k /
# NDCG@k for each build compared, every build on its own fresh copy of one
# store and with recall's clock pinned to one instant.
#
#   eval.sh store <workdir> <repo> <rev> <axil>
#       Clone <repo> into <workdir>/repo at <rev>, write the corpus
#       (gen_corpus.py: commits and doc sections, with edges) to
#       <workdir>/corpus, and import it with the CLI <axil> (`axil init`,
#       then `axil import`) into <workdir>/store/master.axil. Use one CLI for
#       every comparison: the import path is the same on every build
#       compared, so one store serves them all. The 2026-11 rounds used the
#       a5e39c5 CLI on a clone at ffed2c5 (1,657 records, 1,107 edges
#       imported; 1,047 recall chunks, 2,704 vectors).
#
#   eval.sh run <workdir> <now> <outdir> NAME=AXIL [NAME=AXIL ...]
#       For each build, a fresh copy of the store under <workdir>/runs, then
#       metrics.py (each query at --top-k 5, 10 and 20) into
#       <outdir>/NAME.json, which also records <now>, the clock method and
#       the binary's sha256. Recall measures recency and the span a query
#       names from its clock, so a run moved with the time it ran (base
#       NDCG@20 0.7138 at 00:58, 0.7157 at 14:45 the same day). <now>
#       pins it, as a full RFC 3339 instant with seconds and an offset
#       (2026-11-01T00:58:00+07:00 or ...Z; anything else is refused): a
#       build that has `recall --now` gets it; an older one runs under the
#       LD_PRELOAD shim fakenow.c (built here with cc), which shifts the wall
#       clock. CLOCK=shim forces the shim on every build, to check the two
#       agree. A build whose `recall --now` rejects <now> stops the run
#       rather than fall back to the shim.
#
# Linux only: GNU `date -d`, LD_PRELOAD and `cc ... -ldl` for the shim.
#
# The other scripts here take the same binaries and stores: deep.py
# (joined records per depth), joined.py (joined records in the top K and how
# many are relevant), ftsonly.py (full-text-only hits), cosdist.py,
# show.py, probe_top5.py, latency.py and spanlat.py (one-shot wall time;
# these run on the real clock), mcp_probe.py (the MCP recall tool, which
# has no --now: run it under the shim to pin it). Give the scripts that run
# recall directly the wrappers `run` writes (<workdir>/wrap/axil-NAME) to
# pin their clock as well.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

usage() { sed -n '2,41p' "$0"; exit 2; }

case "${1:-}" in
store)
    [ $# -eq 5 ] || usage
    work=$2 repo=$3 rev=$4 axil=$5
    mkdir -p "$work"
    [ -d "$work/repo" ] || git clone -q "$repo" "$work/repo"
    git -C "$work/repo" checkout -q --detach "$rev"
    mkdir -p "$work/corpus" "$work/store"
    python3 -I "$here/gen_corpus.py" "$work/repo" "$work/corpus"
    [ ! -e "$work/store/master.axil" ] || { echo "store exists: $work/store" >&2; exit 1; }
    "$axil" init "$work/store/master.axil" > "$work/store.log"
    "$axil" --db "$work/store/master.axil" import "$work/corpus/corpus.jsonl" >> "$work/store.log"
    "$axil" --db "$work/store/master.axil" stats >> "$work/store.log"
    sha256sum "$work/corpus/corpus.jsonl" "$axil" >> "$work/store.log"
    echo "store: $work/store/master.axil (log $work/store.log)"
    ;;
run)
    [ $# -ge 5 ] || usage
    work=$2 now=$3 outdir=$4
    shift 4
    rfc3339='^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?(Z|[+-][0-9]{2}:[0-9]{2})$'
    [[ $now =~ $rfc3339 ]] || {
        echo "<now> must be an RFC 3339 instant with seconds and an offset," \
            "e.g. 2026-11-01T00:58:00+07:00; got: $now" >&2
        exit 2
    }
    epoch=$(date -d "$now" +%s)
    mkdir -p "$outdir" "$work/runs" "$work/wrap"
    shim=$work/fakenow.so
    [ -e "$shim" ] || cc -shared -fPIC -O2 -o "$shim" "$here/fakenow.c" -ldl
    for build in "$@"; do
        name=${build%%=*} axil=${build#*=}
        copy=$(mktemp -d "$work/runs/$name.XXXXXX")
        cp -r "$work/store/." "$copy/"
        wrap=$work/wrap/axil-$name
        # A build without --now refuses it as an unexpected argument (exit
        # 2) before it opens a database; one with it fails to open this one
        # (exit 1). Any other refusal is of <now> itself: stop, since the
        # shim would pin a clock the build was never asked about.
        set +e
        refusal=$("$axil" --db "$work/no-such-dir/x.axil" recall q --now "$now" 2>&1 > /dev/null)
        parsed=$?
        set -e
        has_now=yes
        if [ "$parsed" -eq 2 ]; then
            case $refusal in
            *"unexpected argument '--now'"*) has_now=no ;;
            *)
                echo "$name: recall --now $now refused:" >&2
                echo "$refusal" >&2
                exit 1
                ;;
            esac
        fi
        if [ "${CLOCK:-}" != shim ] && [ "$has_now" = yes ]; then
            clock=recall-now
            printf '#!/bin/sh\nif [ "$1" = --db ] && [ "$3" = recall ]; then exec "%s" "$@" --now "%s"; fi\nexec "%s" "$@"\n' \
                "$axil" "$now" "$axil" > "$wrap"
        else
            clock=fakenow-shim
            printf '#!/bin/sh\nFAKE_NOW_EPOCH=%s LD_PRELOAD="%s" exec "%s" "$@"\n' \
                "$epoch" "$shim" "$axil" > "$wrap"
        fi
        chmod +x "$wrap"
        echo "== $name ($clock) $(date -Is)"
        python3 -I "$here/metrics.py" "$wrap" "$copy/master.axil" "$here/queries.json" \
            "$work/corpus" "$outdir/$name.json"
        python3 -I - "$outdir/$name.json" "$name" "$now" "$clock" \
            "$(sha256sum "$axil" | cut -d' ' -f1)" <<'EOF'
import json, sys
p, name, now, clock, sha = sys.argv[1:6]
d = json.load(open(p))
d = {"build": name, "now": now, "clock": clock, "binary_sha256": sha, **d}
json.dump(d, open(p, "w"), indent=1)
EOF
    done
    ;;
*)
    usage
    ;;
esac
