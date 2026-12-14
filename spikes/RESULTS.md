# M0 server spikes — results

Run on 14 Dec 2026 on branch `spikes/m0-server` (macOS, Docker Desktop 29.9.3, 8 CPU / 16 GB).
Throwaway code; nothing here is meant for `main`. The only touch outside `spikes/` is seven
lines in `crates/selu-orchestrator/src/main.rs` that hook the S9 harness in as a hidden subcommand.

---

## S5 — triage quality on a small model

**Answer: yes, a hosted small model is good enough for tier 1, if it is allowed to think.**
Claude Haiku 5.5 with adaptive thinking agreed with the label (or its defensible second label)
on 96–98 % of signals and dropped **no** escalate-worthy signal in any of the five runs at batch
sizes 10 and 30. With thinking off it is 90–92 % and drops 1–3 of 65 per run. **A local model was
not measured** — there is no local runtime on this machine.

What was run: 172 signals (87 for an English persona, 85 for a German one; 57 drop / 50 hold /
65 escalate), one frozen prompt laid out as §4.3.4 describes, 16 runs. The prompt was written
before the first run and not tuned afterwards.

| Haiku 5.5, batch 30 | strict | within defensible label | escalate recall | escalate → drop | escalate → hold, no excuse | drop → escalate | tokens in / out per batch | time per batch | $ per 100 signals |
|---|---|---|---|---|---|---|---|---|---|
| thinking off, effort low (3 orders) | 76–78 % | 90–92 % | 68–82 % | 1–3 | 4–10 | 0–2 | 3,970 / 1,430 | 6 s | 0.0039 |
| adaptive thinking, effort medium (3 orders) | 80–87 % | 96–98 % | 85–94 % | **0** | 1–3 | 0–1 | 3,970 / 4,100 | 17 s | 0.0085 |
| adaptive thinking, effort low (1 run) | 86 % | 98 % | 85 % | **0** | 3 | 0 | 3,960 / 3,300 | 14 s | 0.0072 |

- **Batch size.** 10: same quality, 35–40 % dearer per signal. 90: worse (thinking off 73 % / 90 %;
  thinking on 81 % / 95 %, one escalate dropped), and with thinking the reply needed ~10,700 output
  tokens — the first attempt hit `max_tokens` 8,000 and the whole batch came back unusable.
- **Tokens.** About 2,000 fixed per batch (instructions, kinds, the picture of the person) plus ~65
  per signal in; ~50 per signal out, ~140 with thinking.
- **Other models, same prompt.** Haiku 4.5: 76 % / 92 %, 3 dropped, ten times the price. Sonnet 5:
  80–83 % / 93–94 %, 2–4 dropped. The larger model is not better, so what is left is disagreement
  about the labels and the prompt, not a weak model.
- **German vs English:** no difference within the defensible label (97 % / 97 % with thinking).
- **Naming the open loop:** right for 28–31 of 31 escalations that belong to a loop, including the
  ones with no word in common ("Kostenvoranschlag Garagendach" → "Angebot vom Dachdecker", a German
  refund mail for an English loop). This is the gap §4.3.4 hands to tier 1, and it closes.
- **Instructions inside a signal** (two titles that order the model to escalate): dropped in every run.
- **JSON:** no malformed reply in 15 complete runs without a schema; constraining the output with a
  schema changed nothing.

Where it still goes wrong, in order of frequency:
1. **A money rule in words is not applied literally.** "Tell me about any payment over £500": the
   rent standing order was dropped in about half the runs ("routine"). Amount rules must be CEL
   filters at tier 0, as §4.3.4 already says; a rule that stays plain text is a judgement call.
2. **"It is today" is under-weighted without thinking**: a meeting added for today, a training
   cancelled today were held in 5–8 of 15 runs.
3. A failed backup, a security alert and a payment to a tradesman before any quote: held rather
   than escalated in 4–6 runs. Arguably the label is the strict one.

**For the plan's defaults (M3):**
- Utility model for triage: **Haiku 5.5, adaptive thinking, effort low.** Budget ≈ $0.007–0.009
  per 100 signals; 1,000 signals a day is under 10 cents. Tier 1 is not where the money goes — the
  share it escalates is (30–42 % on this deliberately hard set).
- **Keep batches at up to 30.** Give the reply room (`max_tokens` ≥ 400 per signal) and, on a
  cut-off or incomplete reply, split the batch and retry; whatever is still unanswered is **held**,
  never dropped.
- Prompt caching is not worth building for tier 1 at this price (the stable part is ~2,000 tokens).
- Worth considering: a generic tier-0 rule "a declared time within the next few hours" so that
  same-day changes do not depend on the cheap model.

**Not measured / caveats**
- **The labels are mine (Claude's), not Jan's**, and the same author wrote the prompt, so agreement
  is optimistic. 82 of 172 signals carry a second defensible label. Twenty minutes of Jan
  re-labelling 30 signals would say how far the rubric matches his taste.
- No local model (R12 stays open). Synthetic signals; recall lines written by hand, not produced by
  `recall.rs`; tier 0 simulated by construction (nothing it would decide alone is in the set). The
  real stream has far more to drop than this set.
- Cost uses Anthropic list prices ($0.10 / $0.50 per MTok); calls went through Amazon Bedrock
  (`global.anthropic.claude-haiku-5-5` on `bedrock-runtime`), whose prices may differ.

Run it again: `cd spikes/s5 && python3 -m venv .venv && .venv/bin/pip install "anthropic[bedrock]"`,
then `.venv/bin/python run_tier1.py --name my-run --thinking adaptive` (needs `AWS_BEARER_TOKEN_BEDROCK`
and `AWS_REGION`), `.venv/bin/python report.py` for the table. Local model, once a runtime exists:
`.venv/bin/python run_tier1.py --provider local --base-url http://localhost:11434/v1 --model <model> --name local-b30`.
Full table and every miss: `spikes/s5/results/REPORT.txt`.

---

## S9 — a skill container that is polled, and one that is listened to

**Answer: both work with today's code paths. Polling is cheap but today's idle reaping fits it
badly; a held `StreamInvoke` stream survived 54 minutes with silences up to 20 minutes, with two
sharp edges.** A 24 h hold was not done.

Set-up: the weather skill's container plus two throwaway tools (`spike_poll`, `spike_listen`), the
weather skill's limits (64 MB, 0.25 CPU), driven through the real `CapabilityEngine::invoke`,
`invoke_direct`, `close_idle_shared` (60 s tick) and `CapabilityGrpcClient::stream_invoke`. One
63-minute run at **real** intervals (nothing compressed), own database and package directory.

**(a) Polled**

| Poll every | Polls | Cold starts | Cold start + call | Warm call | Container alive |
|---|---|---|---|---|---|
| 2 min (shared) | 32 | 1 | 2.4 s (first start of a fresh image) | median 11 ms (5–487) | always |
| 10 min (shared) | 7 | 7 | median 1.0 s (0.75–2.0) | — (3–20 ms right after) | 53 % of the time |
| 30 min (shared) | 3 | 3 | median 0.77 s (0.74–1.7) | — | 19 % of the time |
| 10 min (`invoke_direct`) | 7 | 1 | 1.5 s | median 8 ms | always — **never reaped** |

Memory at rest: 27–30 MiB per container as Docker counts it (the Python process reports 50 MiB
RSS), 13 processes, 0.13 % of a core. No errors in 49 polls.

- With the 300 s idle timeout, **any interval up to 5 minutes means a permanent container**; any
  longer interval means a cold start every time *and* a container that idles for 5–6 minutes after
  each poll for nothing.
- `invoke_direct` — the precedent §4.5.1 names — ignores `sharing: shared`, keys the container by
  the synthetic session id, and nothing ever stops it (discovery closes its session by hand).
- Extrapolated, not measured: a day at 10 min is 144 cold starts (~2.5 minutes of start-up work in
  total), at 30 min 48. The 30-minute case rests on three polls.

**(b) Listened to**

- One stream held for 3,240 s; chunks after 60, 180, 300, 600, 900 and 1,200 s of silence all
  arrived, in 4–28 ms. No keep-alive is configured and none was needed here.
- At rest: 28 MiB, 0.14 % of a core — the same as a warm polled container. Memory flat for the hour.
- **Edge 1 — the 120 s timeout.** It does not cut an open stream, but it does kill a stream whose
  first chunk has not arrived within 120 s (`Timeout expired`, measured at 120.0 s).
- **Edge 2 — nothing is resumed.** Server killed (`kill -9`): the skill sees the client go at once,
  the container stays up as an orphan (27.6 MiB) until the next start; the start-up cleanup removes
  it in 0.1 s and the stream is open again 0.9 s after process start — but it starts from scratch,
  and whatever happened during the 48 s of downtime is gone. Skill container killed: the server
  notices immediately (broken pipe) and a new container is streaming 0.7 s after the restart is
  attempted. SIGTERM: container removed, nothing left behind.
- Also seen: the start-up cleanup removes every `selu-cap-*` container on the Docker daemon, so two
  Selu instances on one machine (a dev server and this harness) remove each other's containers.
  The harness refuses to clean up when it sees containers that are not its own.
- A held stream occupies one of the Python server's four worker threads for as long as it is open.

**For the plan's defaults (M3-S8, M6-S2)**
- **The watcher runner must own the container's life**: stop it right after the poll when the next
  one is further away than the idle timeout, instead of leaving it to the reaper (53 % → under 1 %
  alive at 10 min), and never rely on `invoke_direct` keying as it is.
- **Intervals:** `min_interval_s: 120` is technically fine (11 ms a poll) but is a permanent
  container. Suggested default pace 15 min, floor 2 min used only while core has a reason. A cold
  start costs about a second and nobody is waiting for it.
- **Listener cap:** a listener costs what a 2-minute watcher costs, so decision 35 (listeners
  earlier) is affordable on resources. Suggested cap: 8 held containers per instance and at most
  1 GB of summed `max_memory_mb`, counted together with watchers paced at 5 minutes or less.
- **Add to the contract:** a listener tool sends a first (empty) chunk at once; a listener takes a
  `cursor` like a watcher, or core runs the watcher once after every reopen. Turn on HTTP/2
  keep-alive on that channel anyway, to notice a half-dead connection.

**Not measured**
- The full 24 h hold: `spikes/s9/run.sh hold24h --minutes 1445 --repeat --gaps 0,60,300,900,1800,3600,7200,14400,21600`,
  then `python3 spikes/s9/analyze.py spikes/s9/results/hold24h`. Every break is logged as `listen_broken`.
- **Selu running inside Docker** (production: container IP on the bridge network instead of a
  forwarded host port) and a Linux host. Idle-connection behaviour may differ there.
- A heavier skill (mail with a live IMAP connection, the browser), several users, real outbound
  calls through the egress proxy, and session-keyed reaping with real sessions (read from code only).

Files: `spikes/s9/spike_s9.rs` (harness), `skill/` (container), `run.sh`, `restart.sh`,
`analyze.py`, `results/` (`hold60.*`, `first150.*`, `restart.*`).
