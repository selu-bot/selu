# Setting up and understanding Selu

This is the developer's map: how to run Selu, how it is put together, and where
things live. The rules for changing it are in [AGENTS.md](AGENTS.md); what it
should feel like is in [identity_and_design.md](identity_and_design.md). People
who only want to *use* Selu should read [docs.selu.bot](https://docs.selu.bot).

## 1. Three ways to run it

### The installer (what most people use)

`curl -fsSL https://selu.bot/install.sh | bash` writes a `.env` and a
`docker-compose.yml` with released images, a small updater beside Selu, and a
Docker volume for the data. Updates then happen from the web app.

### This checkout, in Docker

For running `main` or a branch on a machine of your own:

```sh
cp .env.example .env
# put a key into SELU__ENCRYPTION_KEY:  openssl rand -base64 32
docker compose up -d --build
```

Open `http://localhost:3000`. To update: `git pull && docker compose up -d --build`.

To run the checkout on the data of an installer setup, stop that setup, copy
its `SELU__ENCRYPTION_KEY` and `SELU_DATA_VOLUME` into this `.env`, and start.
**Back the volume up first** — a newer Selu changes the database on start and
an older one cannot read it afterwards:

```sh
docker run --rm -v <volume>:/data -v "$PWD":/out debian:trixie-slim \
  cp /data/selu.db /out/selu-backup-$(date +%F).db
```

### From source, without Docker for Selu itself

You need Rust (stable), Node 22, `protoc`, `sqlx-cli`
(`cargo install sqlx-cli --no-default-features --features sqlite`) and a
running Docker (Selu starts the containers its skills run in).

```sh
cp .env.example .env                  # set SELU__ENCRYPTION_KEY and DATABASE_URL=sqlite://selu.db
git config core.hooksPath .githooks   # keeps .sqlx/ fresh on commit
cargo sqlx database create
cargo sqlx migrate run --source crates/selu-orchestrator/migrations
(cd ui && npm ci && npm run build)    # the server serves ui/dist
cargo run -p selu-orchestrator
```

While working on the web app, `cd ui && npm run dev` gives you a reloading
copy that talks to the running server.

Checks before a commit:

```sh
cargo fmt --all
cargo test --workspace
cargo sqlx prepare --workspace        # after any query or migration change
(cd ui && npx tsc -b && npx vitest run && npm run build)
```

## 2. First start

The web app leads through these (`/app/welcome` after the account exists):

1. The web app asks for the first account. That person is the administrator.
2. Connect an AI service (Anthropic, OpenAI, Amazon Bedrock) or a model on your
   own machine — any server that speaks the OpenAI protocol, such as Ollama or
   LM Studio.
3. Meet your Selu: name, look, how forward it should be.
4. Pair a phone (the iOS app scans a code), or connect Telegram or iMessage, so
   your Selu can reach you when the browser is closed.

## 3. Reaching Selu from outside your home

The phone talks to your machine directly. On the same network that works by
itself. Away from home, give Selu an address the phone can reach:

- **Tailscale** (recommended): install it on the machine and the phone, run
  `tailscale serve --bg 3000` on the machine, and add the `https://….ts.net`
  address it shows as an additional address. Nothing is exposed to the
  internet.
- **Your own HTTPS address** behind a reverse proxy. Set `SELU__EXTERNAL_URL`
  (and `SELU__BASE_PATH` when Selu lives under a sub-path).

The web app shows what each phone found when it tried its addresses, and the
Tailscale steps, under Your Selu → "Away from home". An administrator adds
further addresses there; phones pick them up by themselves.

The phone app only uses `https://` addresses.

Notifications do not need either: they travel through the relay
(`SELU__PUSH__RELAY_URL`). The relay only sees sealed envelopes; title and text
are readable on the phone alone. That is `SELU__PUSH__RELAY_PROTOCOL=v2`, the
default. `v1` — the relay as first released, which reads title and text — is
only used when you set it; widgets, the Lock Screen and silent sync need v2.

When a notification is given up because of the relay, the log says so (`A
notification for a phone was given up`, with a code such as
`relay.signature_rejected` or `relay.rejected`), and Your Selu → "Away from
home" says that the last notification did not get through.

If you build the phone app yourself, its notifications need a push key from
your own developer account: set the four `SELU__PUSH__APNS_*` settings (see
`.env.example`) and this machine sends straight to Apple, without the relay.

## 4. How it is put together

One Rust process (`selu-orchestrator`) with a SQLite file, a React web app it
serves, and Docker containers for skills.

```
            phone (iOS app)          web app            Telegram / iMessage
                  │  sync, cards        │ /api/v1            │ pipes
                  ▼                     ▼                    ▼
 ┌──────────────────────────────────────────────────────────────────────┐
 │ api/        devices/        pipes/ + channels/                       │
 │                                                                      │
 │ persona/  one Selu per person: name, look, voice, quiet hours        │
 │ agents/   a turn: prompt, model call, tool loop, sessions            │
 │ proactive/  signals → triage → a closer look → cards → delivery      │
 │ providers/  what skills and core offer: tools, watches, listeners    │
 │ notifications/  outbox, relay, sealed pushes, widgets, Lock Screen   │
 │ permissions/  secrets at rest, Allow / Ask / Block                   │
 │ capabilities/  skill containers, gRPC, egress proxy                  │
 │ llm/        AI services and local models                             │
 └──────────────────────────────────────────────────────────────────────┘
                  │ SQLite (persistence/, migrations/)
```

### The words we use

| Word | Meaning | In code |
| --- | --- | --- |
| **Selu** | The one assistant a person has. Never "agent" or "bot" in anything a person reads. | `persona/`, `selu_persona` |
| **Skill** | A package that gives the Selu tools, things to watch, and knowledge. | `agents/` loader, `installed_agents/`, `agent.yaml`, `manifest.yaml` |
| **Signal** | Something that happened: a mail arrived, an event moved, you got home. Internal only. | `signals`, `providers/ingest.rs` |
| **Card** | What the Selu puts in front of you: a heads-up, a question, a result. | `proactive/cards.rs` |
| **Watch / listener** | A skill tool core calls on its own pace, or a stream it keeps open. People see "What I watch". | `providers/watch.rs`, `providers/listen.rs` |
| **Device** | A paired phone: receives cards, sends what it knows (calendar, reminders, place), carries out commands. | `devices/` |
| **Concept** | A shared shape — event, task, person, thing, media — so two skills' data can be compared. | `providers/concepts.rs` |
| **Open loop** | Something the person is waiting for. Drives what is watched and how often. | `proactive/open_loops.rs` |
| **Rule / lesson** | What the person told the Selu about its attention / what it learned from corrections. | `proactive/rules.rs`, `agents/improvement.rs` |

Words people never see: agent, trigger, schedule, source, connector, plugin,
signal.

### What happens when something comes in

1. A watch, a listener, the phone's sync, a share or the inbound door hands an
   item to `providers/ingest.rs`. It becomes a **signal** (deduplicated, marked
   private when private mode is on) and, where it fits a concept, an entry in
   the context store.
2. **Triage** (`proactive/triage.rs`): tier 0 is rules and arithmetic — no
   model. What survives goes to a small model (tier 1) that answers "does this
   need the person?".
3. Worth it → a **closer look** (`proactive/deliberate.rs`): a full turn with
   tools, which ends in a card, an action that needs a tap, or nothing.
4. **Delivery** (`proactive/delivery.rs`) decides now, later or in the digest —
   quiet hours, focus, how forward the person wants their Selu.
5. The **outbox** (`notifications/outbox.rs`) sends to paired phones through
   the relay, or to a messenger when no phone is paired. Cards are always in
   the web app.
6. What the person does with the card feeds **learning**
   (`proactive/learning.rs`).

### What happens when the person writes

`api/` (web, phone) or `pipes/ingest.rs` (Telegram, iMessage) resolve the
person and the conversation, then `agents/engine.rs` runs the turn: the
persona's prompt, the tools of installed skills (each under its Allow / Ask /
Block policy), the built-in notebook tools, and the model the person chose.

## 5. Where things are

```
crates/
  selu-core/            shared types and errors
  selu-orchestrator/
    migrations/         SQLite schema, forward only
    proto/              the gRPC contract skill containers implement
    src/
      api/              /api/v1 handlers
      web/              serves the React app, base path
      services/         reusable operations behind the handlers
      persona/          the Selu itself
      agents/           skill loading, sessions, the turn engine, lessons
      proactive/        triage, closer look, cards, delivery, rules, learning
      providers/        skill contract, ingest, watches, listeners, concepts
      devices/          pairing, sync, commands to the phone
      notifications/    outbox, relay, encryption, widgets, Lock Screen
      activity/         what the Selu did, undo, retention
      permissions/      secret store, tool policies, approvals
      capabilities/     containers, gRPC, egress proxy
      llm/              AI services, local models, model choice
      pipes/ channels/  messages from and to messengers
      telegram/ bluebubbles/   the two messengers
      updater/          talks to the updater beside Selu
  selu-updater/         the small updater the installer runs beside Selu
ui/                     the web app (React, Vite, TanStack)
agents/default/         what every Selu starts with
.sqlx/                  cached query checks — commit it
DOCS_IMPACT.yaml        what the docs must catch up on
```

Related repositories: `selu-ios` (the phone app), `selu-site` (website, docs,
installer, marketplace, push relay), and one repository per skill
(`selu-agent-*`).

## 6. Tools for looking inside

```sh
# Reset a password
echo 'new-long-password' | selu-orchestrator reset-password --username alice --password-stdin

# Write what really came in during the last two weeks as a file …
selu-orchestrator proactive record two-weeks.json --days 14

# … and play it through triage and the closer look. Nothing is sent, the real
# database is not changed, and without --live no AI service is asked.
selu-orchestrator proactive replay two-weeks.json
```

In Docker: `docker compose exec selu /app/selu-orchestrator …`.

## 7. Data and secrets

- Everything is in one SQLite file (`/app/data/selu.db` in Docker). Back it up
  together with `SELU__ENCRYPTION_KEY`; one is useless without the other.
- Stored secrets are encrypted with AES-256-GCM. They are never logged and
  never returned by the API.
- Migrations run on start and only go forward. Before trying a newer build on
  real data, copy the database.
