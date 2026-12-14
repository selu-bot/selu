#!/usr/bin/env python3
"""Summarise one S9 run:  python3 spikes/s9/analyze.py spikes/s9/results/hold60"""
import json, re, statistics as st, sys
base = sys.argv[1]
ev = [json.loads(l) for l in open(base + ".jsonl")]
polls = [e for e in ev if e["event"] == "poll"]
def q(xs): 
    xs = sorted(xs)
    return f"n={len(xs)} median {st.median(xs):.0f} ms, min {xs[0]:.0f}, max {xs[-1]:.0f}" if xs else "n=0"
print("Polled watchers (wall time of the whole call as the engine sees it)")
for cap in sorted({p["cap"] for p in polls}):
    mine = [p for p in polls if p["cap"] == cap and p["call"] == "poll"]
    cold = [p["ms"] for p in mine if p["cold"]]; warm = [p["ms"] for p in mine if not p["cold"]]
    follow = [p["ms"] for p in polls if p["cap"] == cap and p["call"] == "warm_followup"]
    print(f"  {cap:16s} every {mine[0]['interval_s']:.0f} s: {len(mine)} polls, {len(cold)} cold")
    print(f"      cold start + call: {q(cold)}")
    print(f"      warm poll:         {q(warm)}")
    print(f"      call right after:  {q(follow)}")
errors = [e for e in ev if e["event"].endswith("error")]
print("  errors:", len(errors), errors[:3])
print("\nHeld stream")
for e in ev:
    if e["event"] in ("listen_open", "listen_closed", "listen_broken", "listen_start_error", "startup_cleanup", "startup_cleanup_skipped", "shutdown"):
        print("  ", {k: v for k, v in e.items() if k != "unix"})
chunks = [e for e in ev if e["event"] == "listen_chunk"]
for c in chunks:
    print(f"   chunk {c['seq']}: after {c['silence_s']:.0f} s of silence (planned {c['gap_s']:.0f}), delivered in {c['delivery_ms']:.1f} ms, stream age {c['stream_age_s']} s, skill RSS {c['rss_kb']/1024:.1f} MiB")
try:
    stats = [json.loads(l) for l in open(base + ".stats.jsonl")]
except FileNotFoundError:
    stats = []
def mib(s):
    m = re.match(r"([\d.]+)([KMG])iB", s["MemUsage"]); v = float(m.group(1))
    return v * {"K": 1/1024, "M": 1, "G": 1024}[m.group(2)]
print("\nContainer memory and CPU (docker stats, every 30 s)")
by = {}
for s in stats:
    name = re.sub(r"-[0-9a-f]{32}$", "", s["Name"]).replace("selu-cap-", "")
    by.setdefault(name, []).append(s)
for name, rows in sorted(by.items()):
    mem = [mib(r) for r in rows]; cpu = [float(r["CPUPerc"].rstrip("%")) for r in rows]
    print(f"  {name:24s} samples {len(rows):3d}  mem median {st.median(mem):.1f} MiB (min {min(mem):.1f}, max {max(mem):.1f})  cpu median {st.median(cpu):.2f} % (max {max(cpu):.2f})  pids {rows[-1]['PIDs']}")
ts = sorted({s["unix"] for s in stats})
if ts:
    per = [sum(1 for s in stats if s["unix"] == t) for t in ts]
    tot = [sum(mib(s) for s in stats if s["unix"] == t) for t in ts]
    print(f"  containers alive at once: median {st.median(per)}, max {max(per)}; total memory median {st.median(tot):.0f} MiB, max {max(tot):.0f} MiB")
