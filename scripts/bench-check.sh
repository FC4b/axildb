#!/usr/bin/env bash
# bench-check.sh — Run Criterion benchmarks and detect >5% regressions.
#
# Usage:
#   ./scripts/bench-check.sh              # Run all benchmarks
#   ./scripts/bench-check.sh --save       # Save baseline
#   ./scripts/bench-check.sh --compare    # Compare against saved baseline (fails on a regression)
#   ./scripts/bench-check.sh --watch      # Compare and save in one run (warns on a regression)
#
# Outputs JSON summary for CI integration.
set -euo pipefail

BASELINE_DIR="${BENCH_BASELINE_DIR:-target/criterion-baseline}"
THRESHOLD="${BENCH_THRESHOLD:-5}" # percent

# The benches in benches/ that are watched. Each names the features it needs in
# Cargo.toml; these turn on all of them. The combined `criterion-suite` under
# benchmarks/ is a package of its own — run it via
# `--manifest-path benchmarks/criterion-suite/Cargo.toml` when desired.
BENCHES=(core_benchmarks vector_benchmarks graph_benchmarks fts_benchmarks)
FEATURES=(--no-default-features --features vector,graph,fts)

# Criterion's output on stdin; prints "<benchmark> +<pct>%" for each benchmark
# Criterion calls regressed whose middle change estimate is above THRESHOLD.
# Criterion prints the estimate on a `change: [lo mid hi]` line (or, with a
# throughput, on the `time:` line under a bare `change:`) and its verdict,
# "Performance has regressed.", on a line of its own after it.
regressions_in() {
    awk -v threshold="$THRESHOLD" '
        /^(Benchmarking|Found|Warning|Gnuplot|WARNING)/ { next }
        /^[^ \t]/ { name = $1 }
        /change:/ { pending = 1 }
        pending && /\[.*%.*\]/ {
            inner = substr($0, index($0, "[") + 1)
            inner = substr(inner, 1, index(inner, "]") - 1)
            split(inner, est, " ")
            mid = est[2]
            sub(/%$/, "", mid)
            pending = 0
        }
        /Performance has regressed/ {
            if (mid + 0 > threshold + 0) printf "%s +%s%%\n", name, mid + 0
        }
    '
}

save_baseline() {
    echo "Saving benchmark baseline to $BASELINE_DIR..."
    rm -rf "$BASELINE_DIR"
    for bench in "${BENCHES[@]}"; do
        cargo bench "${FEATURES[@]}" --bench "$bench" -- --save-baseline main 2>&1 | tail -5
    done
    echo '{"status": "saved", "baseline_dir": "'"$BASELINE_DIR"'"}'
}

# Run every suite with the Criterion arguments in "$@" and report the
# regressions above THRESHOLD. With `warn`, a regression is a warning and the
# run still passes; otherwise it fails. A suite that fails to build or run
# always fails the run.
run_and_report() {
    local mode=$1
    shift
    local regressions=0
    local failures=0
    local log found
    log=$(mktemp)
    # shellcheck disable=SC2064 # expand now: $log is local to this function
    trap "rm -f '$log'" EXIT

    for bench in "${BENCHES[@]}"; do
        echo "--- $bench ---"

        # Streamed as it runs, so a run stopped by a timeout shows the
        # benchmark it stopped in; kept in $log for the regression count,
        # which covers the benchmarks a failed suite got through.
        local suite_ok=1
        cargo bench "${FEATURES[@]}" --bench "$bench" -- "$@" 2>&1 | tee "$log" || suite_ok=0
        found=$(regressions_in < "$log")

        while IFS= read -r line; do
            [ -n "$line" ] || continue
            regressions=$((regressions + 1))
            if [ "$mode" = warn ]; then
                echo "::warning::$bench: $line (above ${THRESHOLD}%)"
            else
                echo "REGRESSION: $line"
            fi
        done <<< "$found"

        if [ "$suite_ok" = 0 ]; then
            echo "ERROR: $bench failed to build or run"
            failures=$((failures + 1))
        fi
    done

    if [ "$failures" -gt 0 ]; then
        echo ""
        echo "FAIL: $failures benchmark suite(s) failed to build or run"
        echo '{"status": "error", "failures": '"$failures"', "regressions": '"$regressions"'}'
        exit 1
    elif [ "$regressions" -gt 0 ] && [ "$mode" != warn ]; then
        echo ""
        echo "FAIL: $regressions benchmark(s) regressed by more than ${THRESHOLD}%"
        echo '{"status": "fail", "regressions": '"$regressions"', "threshold_pct": '"$THRESHOLD"'}'
        exit 1
    elif [ "$regressions" -gt 0 ]; then
        echo ""
        echo "WARN: $regressions benchmark(s) regressed by more than ${THRESHOLD}%"
        echo '{"status": "warn", "regressions": '"$regressions"', "threshold_pct": '"$THRESHOLD"'}'
        exit 0
    else
        echo ""
        echo "OK: No regressions above ${THRESHOLD}%"
        echo '{"status": "pass", "regressions": 0, "threshold_pct": '"$THRESHOLD"'}'
        exit 0
    fi
}

compare_baseline() {
    echo "Comparing against baseline (threshold: ${THRESHOLD}%)..."
    # Lenient: a benchmark the baseline doesn't have yet is measured without a
    # comparison instead of aborting its whole suite.
    run_and_report fail --baseline-lenient main
}

# One run that does both: `--save-baseline main` compares each benchmark with
# the `main` baseline already saved (when there is one) before replacing it,
# so the comparison costs no second run of the suites.
watch_baseline() {
    echo "Comparing against baseline and saving this run (threshold: ${THRESHOLD}%)..."
    run_and_report warn --save-baseline main
}

run_all() {
    echo "Running all Criterion benchmarks..."
    for bench in "${BENCHES[@]}"; do
        cargo bench "${FEATURES[@]}" --bench "$bench" 2>&1
    done
    echo '{"status": "complete"}'
}

case "${1:-}" in
    --save)     save_baseline ;;
    --compare)  compare_baseline ;;
    --watch)    watch_baseline ;;
    *)          run_all ;;
esac
