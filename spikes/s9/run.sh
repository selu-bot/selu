#!/usr/bin/env bash
# M0 spike S9 — run the polled-watcher and held-stream measurements.
#
#   spikes/s9/run.sh <name> [harness options…]
#
# Examples
#   spikes/s9/run.sh hold60 --minutes 62 --gaps 0,60,180,300,600,900,1200
#   spikes/s9/run.sh hold24h --minutes 1445 --repeat \
#        --gaps 0,60,300,900,1800,3600,7200,14400,21600        # the full 24 h hold
#   spikes/s9/run.sh first150 --minutes 4 --no-polls --first-delay 150 --gaps 0,5
#
# Uses its own database and package directory under spikes/s9 — never selu.db.
# Needs Docker. Writes spikes/s9/results/<name>.jsonl (harness events) and
# spikes/s9/results/<name>.stats.jsonl (docker stats every 30 s).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
name="${1:?name of the run}"; shift
mkdir -p "$here/data" "$here/results"

docker info >/dev/null 2>&1 || { echo "Docker is not running"; exit 1; }
docker build -q -t selu-cap-spike-s9:latest "$here/skill" >/dev/null
(cd "$root" && SQLX_OFFLINE=true cargo build -q -p selu-orchestrator)

source "$here/env.sh"

out="$here/results/$name.jsonl"
stats="$here/results/$name.stats.jsonl"

# docker stats sampler — keeps going across harness restarts (see restart.sh)
(
  while true; do
    ts=$(date +%s)
    docker stats --no-stream --format '{{json .}}' 2>/dev/null | grep 'selu-cap-.*spike' \
      | sed "s/^{/{\"unix\":$ts,/" >> "$stats" || true
    sleep 30
  done
) &
sampler=$!
trap 'kill $sampler 2>/dev/null || true' EXIT

"$root/target/debug/selu-orchestrator" spike-s9 run --out "$out" "$@" 2> "$here/results/$name.log" | grep -v '"event":"listen_chunk"' || true
