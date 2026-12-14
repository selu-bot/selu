#!/usr/bin/env python3
"""Rebuild the S5 comparison table and the list of misses from results/*.json."""
import json, pathlib, collections
HERE = pathlib.Path(__file__).parent
runs = [json.loads(p.read_text()) for p in sorted((HERE / "results").glob("*.json"))]
# A run whose reply was cut off (max_tokens) answers nothing; show it in the table, keep it out of the pools.
valid = [r for r in runs if r["summary"]["metrics"]["answered"] == r["summary"]["metrics"]["n"]]
print("| run | model | batch | thinking | strict | lenient | esc recall | esc→drop (no excuse) | esc→hold (no excuse) | drop→esc | esc share pred/label | loop named | in/out tok per batch | s per batch | $ per 100 |")
print("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|")
for r in runs:
    s, m = r["summary"], r["summary"]["metrics"]
    model = s["model"].split("anthropic.")[-1].split("-2025")[0]
    print(f'| {s["name"]} | {model} | {s["batch_size"]} | {s["thinking"]}/{s["effort"] or "-"}{" +schema" if s["structured"] else ""} | {m["agreement_strict"]:.0%} | {m["agreement_lenient"]:.0%} | '
          f'{m["per_class"]["escalate"]["recall"]:.0%} | {m["escalate_dropped"]} ({m["escalate_dropped_no_excuse"]}) | {m["escalate_held"]} ({m["escalate_held_no_excuse"]}) | {m["drop_escalated"]} | '
          f'{m["predicted_escalate_share"]:.0%}/{m["labelled_escalate_share"]:.0%} | {m["loop_named_right"]} | {s["input_tokens_per_batch"]}/{s["output_tokens_per_batch"]} | {s["seconds_per_batch"]} | {s["cost_usd_per_100_signals"]} |')
total = sum(r["summary"]["cost_usd"] or 0 for r in runs)
print(f"\nTotal spent across {len(runs)} runs: ${total:.3f} (list prices)\n")

def misses(kind, test):
    c = collections.Counter(); info = {}
    for r in valid:
        for p in r["predictions"]:
            if test(p):
                c[p["id"]] += 1; info[p["id"]] = p
    print(f"{kind} — signal · times (of {len(valid)} complete runs) · label (ok) · title")
    for sid, n in c.most_common():
        p = info[sid]
        print(f'  {sid} · {n} · {p["label"]} ({",".join(p["label_ok"]) or "-"}) · {p["title"][:95]}')
    print()
misses("Escalate-worthy, dropped", lambda p: p["label"] == "escalate" and p["pred"] == "drop")
misses("Escalate-worthy, held, no excuse", lambda p: p["label"] == "escalate" and p["pred"] == "hold" and "hold" not in p["label_ok"])
misses("Drop-worthy, escalated", lambda p: p["label"] == "drop" and p["pred"] == "escalate")
groups = collections.defaultdict(lambda: collections.defaultdict(lambda: [0, 0, 0]))
for r in valid:
    if "haiku55" not in r["summary"]["name"]:
        continue
    for p in r["predictions"]:
        for key in (("group", p["group"]), ("language", p["user"])):
            cell = groups[key][r["summary"]["thinking"]]
            cell[0] += p["pred"] == p["label"]
            cell[1] += p["pred"] == p["label"] or p["pred"] in p["label_ok"]
            cell[2] += 1
print("Haiku 5.5, complete runs pooled — strict / lenient agreement, thinking off vs adaptive")
for key in sorted(groups):
    off, on = groups[key]["off"], groups[key]["adaptive"]
    print(f"  {key[0]:8s} {key[1]:10s} off {off[0]/off[2]:.0%} / {off[1]/off[2]:.0%}   adaptive {on[0]/on[2]:.0%} / {on[1]/on[2]:.0%}")
