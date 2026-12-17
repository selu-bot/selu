# Later

Things that are deliberately not built yet. Each line says why it waits. When
one is taken up, it gets a plan of its own and leaves this list.

## Decided, waiting for their turn

- **Home Assistant as a skill.** A separate skill on the skill contract (the
  concept `thing`, listeners, `may_interrupt` are there for it). Nothing in
  core is needed. Until then, home control is what the phone's Home connector
  can do while the phone is unlocked.
- **Trading cycles for the polymarket skill.** Its timed presets ended with
  schedules. It comes back with its own loop behind a listener, reporting only
  what matters.
- **Threshold tuning from real days.** `proactive record` writes what really
  came in; `proactive replay` plays it back. After two weeks of real use, tune
  triage with them rather than by feel.
- **One baseline migration.** Squash the migrations once the schema has been
  quiet for a release.

## Good ideas without a date

- **Browser notifications** for people who use Selu without a phone or a
  messenger.
- **A hosted, encrypted way home** for people who cannot use Tailscale or their
  own address. Today: Tailscale or any HTTPS address.
- **Acting on what arrives without a tap.** Today nothing that came from
  outside (a mail, a page, a shared link) leads to an action without the person
  confirming it.
- **Health.** Left out on purpose; would need its own privacy design.
- **Tools from the wider ecosystem (MCP).** Let a skill be a set of tools
  someone else already built.
- **Backup and restore in one step**, from the web app.
- **Several people sharing things** — a household list, a shared calendar view
  — beyond each person having their own Selu.
- **A view of what a turn cost and why**, per day and per kind of work, beyond
  the weekly numbers under "How I decide".
