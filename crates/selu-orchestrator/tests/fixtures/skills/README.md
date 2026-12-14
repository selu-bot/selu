# Fixture skills

Made-up skills that core has never heard of. The tests load them from here
with the normal skill loader and serve their tools from an in-process
stand-in, so nothing in `src/` may name them: their ids, tools and kinds are
read from these files, and a test fails if one of them appears under `src/`
(see `names.txt`).

- `tallybook` — a ledger with one watcher, one kind, a detail tool, people,
  topic, reference and time fields and a per-item hint.
- `farsight` — declares a contract newer than this core understands.
- `halfright` — one good watcher, one malformed one, one that names a tool
  which is not read-only.

`names.txt` lists every name that must stay out of `src/`: the fixtures' and
those of the published skills (refresh the second part from the marketplace
index when a skill is published).
