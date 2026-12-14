#!/usr/bin/env bash
# M0 spike S9 — what happens to a held stream when the server goes away.
#
#   spikes/s9/restart.sh
#
# 1. crash:    kill -9 the server while a stream is open; look at the container.
# 2. restart:  start the server again; time until the listener is back.
# 3. skill:    kill the skill's container under a running server.
# 4. graceful: SIGTERM the server.
# Do not run it while run.sh is running: a server start removes every
# selu-cap-* container (that is one of the findings).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
mkdir -p "$here/data" "$here/results"
source "$here/env.sh"
bin="$root/target/debug/selu-orchestrator"
out="$here/results/restart.jsonl"
note="$here/results/restart.notes.txt"
: > "$out"; : > "$note"
say() { echo "[$(date +%H:%M:%S)] $*" | tee -a "$note"; }
containers() { docker ps --filter name=selu-cap- --format '{{.Names}} ({{.Status}})' | tr '\n' ' '; }
start() { "$bin" spike-s9 run --minutes 30 --no-polls --repeat --gaps 0,10 --out "$out" >/dev/null 2>>"$here/results/restart.log" & echo $!; }

say "1. start the server, open the stream (a chunk every 10 s)"
pid=$(start); sleep 35
cid=$(docker ps -q --filter name=selu-cap-shared-spike-listen | head -1)
say "   running: $(containers)"
say "   kill -9 the server (pid $pid)"
kill -9 "$pid"; sleep 2
say "   2 s later: $(containers)"
sleep 40
say "   42 s later: $(containers)"
say "   memory of the orphan: $(docker stats --no-stream --format '{{.MemUsage}}' "$cid" 2>/dev/null || echo gone)"
say "   what the skill saw:"
docker logs "$cid" 2>&1 | grep -E 'spike_listen' | tail -4 | sed 's/^/      /' | tee -a "$note"

say "2. start the server again"
pid=$(start); sleep 35
say "   running: $(containers)"

say "3. kill the skill's container under the running server"
cid=$(docker ps -q --filter name=selu-cap-shared-spike-listen | head -1)
docker kill "$cid" >/dev/null; sleep 30
say "   30 s later: $(containers)"

say "4. SIGTERM the server"
kill -TERM "$pid"; sleep 6
say "   6 s later: $(containers)"
say "events:"
grep -v listen_chunk "$out" | cut -c1-400 | tee -a "$note"
python3 - "$out" <<'PY' | tee -a "$note"
import json, sys
ev = [json.loads(l) for l in open(sys.argv[1])]
chunks = [e for e in ev if e["event"] == "listen_chunk"]
gaps = [(round(b["unix"] - a["unix"], 1), a["seq"], b["seq"]) for a, b in zip(chunks, chunks[1:]) if b["unix"] - a["unix"] > 15]
print("silences longer than 15 s between chunks (seconds, last seq before, first seq after):", gaps)
PY
