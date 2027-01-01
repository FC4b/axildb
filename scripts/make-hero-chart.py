#!/usr/bin/env python3
"""make-hero-chart.py — render the README's benchmark figure.

An agent with and without Axil, in three panels with one measure each: tool
calls, all tokens, and how many of the expected places its answers name. Every
bar is computed from benchmarks/results/agent-ab-2027-01-01.json, as
scripts/agent-ab-score.py does it.

Renders light and dark PNGs for a GitHub <picture> element.
"""
import json
import os
from statistics import mean

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DATA = os.path.join(ROOT, "benchmarks/results/agent-ab-2027-01-01.json")
OUT_DIR = os.path.join(ROOT, "assets")
TESTS = [
    ("everyday", "24 everyday\nquestions"),
    ("bug-reports", "12 Python\nbug reports"),
    ("bug-reports-ts-rust-2", "24 TS, JS, Rust\nbug reports"),
]
THEMES = {
    "light": dict(surface="#fcfcfb", ink="#0b0b0b", sec="#52514e", muted="#6f6d67",
                  axis="#b6b5ae", accent="#2a78d6", neutral="#b6b5ae"),
    "dark": dict(surface="#1a1a19", ink="#ffffff", sec="#c3c2b7", muted="#a3a198",
                 axis="#55554f", accent="#3987e5", neutral="#6a6a63"),
}


def tokens(run):
    kinds = ("input_tokens", "cache_write_tokens", "cache_read_tokens", "output_tokens")
    return sum(run[kind] for kind in kinds)


def share_named(runs):
    return 100 * sum(r["found"] for r in runs) / sum(r["expected"] for r in runs)


PANELS = [
    ("Tool calls", "searches and reads per question",
     lambda runs: mean(r["tool_calls"] for r in runs), lambda v: f"{v + 1e-9:.1f}", True),
    ("All tokens", "everything the agent reads and writes",
     lambda runs: mean(map(tokens, runs)), lambda v: f"{v / 1000:.0f}k", True),
    ("Answers", "expected places that the answers name",
     share_named, lambda v: f"{v:.0f}%", False),
]


def panel(ax, t, tests, heading, subtitle, measure, show, with_change):
    top = 0
    for i, (name, _) in enumerate(TESTS):
        for k, (who, color) in enumerate((("without", t["neutral"]), ("axil", t["accent"]))):
            runs = [r for r in tests[name]["runs"] if r["group"] == who]
            value = measure(runs)
            top = max(top, value)
            y = -i - (0.17 if k else -0.17)
            ax.barh(y, value, height=0.29, color=color, zorder=3)
            text = show(value)
            if k and with_change:
                text += f"   −{100 * (1 - value / before):.0f}%"
            ax.annotate(text, (value, y), (6, 0), textcoords="offset points", va="center",
                        fontsize=11, fontweight="bold" if k else "normal", color=t["ink"])
            before = value
    ax.set_xlim(0, top * 1.32)
    ax.set_ylim(0.45 - len(TESTS), 0.55)
    labels = [label for _, label in TESTS]
    ax.set_yticks([-i for i in range(len(TESTS))], labels, fontsize=10, color=t["sec"])
    ax.set_xticks([])
    ax.tick_params(axis="y", length=0, pad=8)
    for side in ("top", "right", "bottom"):
        ax.spines[side].set_visible(False)
    ax.spines["left"].set_color(t["axis"])
    ax.text(0, 1.10, heading, transform=ax.transAxes, fontsize=13, fontweight="bold",
            color=t["ink"])
    ax.text(0, 1.02, subtitle, transform=ax.transAxes, fontsize=9, color=t["muted"])


def render(mode, tests):
    t = THEMES[mode]
    plt.rcParams["font.family"] = ["Segoe UI", "DejaVu Sans", "sans-serif"]
    fig, axes = plt.subplots(1, 3, figsize=(12.6, 5.6))
    fig.patch.set_facecolor(t["surface"])
    for ax, spec in zip(axes, PANELS):
        ax.set_facecolor(t["surface"])
        panel(ax, t, tests, *spec)
    fig.text(0.012, 0.94, "The same questions, with and without Axil", fontsize=15,
             fontweight="bold", color=t["ink"])
    keys = [plt.Rectangle((0, 0), 1, 1, color=t[c]) for c in ("neutral", "accent")]
    fig.legend(keys, ["without Axil", "with Axil"], loc="upper right", ncols=2, frameon=False,
               bbox_to_anchor=(0.99, 0.995), fontsize=11, labelcolor=t["sec"],
               handlelength=1, handleheight=1)
    fig.text(0.012, 0.03,
             "Claude Code with Claude Sonnet 5.6 and Axil 4.11.0, 1 January 2027, open-source "
             "projects. Mean per question; both groups could use all their search tools.\n"
             "With another choice of questions the change of tokens would range from −36 to −18 % "
             "(everyday), −24 to +2 % (Python) and −15 to +11 % (TS, JS, Rust), 90 % range. "
             "Data: benchmarks/agent-ab/",
             fontsize=8.5, color=t["muted"], linespacing=1.5)
    fig.subplots_adjust(left=0.1, right=0.99, top=0.76, bottom=0.14, wspace=0.45)
    out = os.path.join(OUT_DIR, f"hero-benchmarks-{mode}.png")
    fig.savefig(out, dpi=200, facecolor=t["surface"])
    plt.close(fig)
    print("wrote", out)


if __name__ == "__main__":
    with open(DATA, encoding="utf-8") as file:
        data = json.load(file)["tests"]
    for theme in THEMES:
        render(theme, data)
