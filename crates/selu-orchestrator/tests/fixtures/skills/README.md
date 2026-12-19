# Fixture skills

Made-up skills that core has never heard of. The tests load them from here
with the normal skill loader and serve their tools from an in-process
stand-in, so nothing in `src/` may name them: their ids, tools and kinds are
read from these files, and a test fails if one of them appears under `src/`
(see `names.txt`).

- `ledger/` — a ledger with one watcher, one kind, a detail tool, people,
  topic, reference and time fields and a per-item hint.
- `diary/` — a diary that fills the shared concept `event` and serves two
  of its verbs with its own tools.
- `from-the-future/` — declares a contract newer than this core understands.
- `half-right/` — one good watcher, one malformed one, two that name a tool
  which is not read-only and one that names a kind nobody declared.
- `speaks-up/` — a skill that reports by itself: one listener that stands
  in for its watcher, two that stand alone, a kind that coalesces and a
  kind that may interrupt.
- `keeps-a-link/` — a skill that links a person's account itself: one
  container per person, a private store, a connect step it drives, a tool
  whose text the person may change before allowing it, and "just do it"
  per recipient with recipients it is never offered for.
- `writes-to-you/` — a skill that reports what people write to the user:
  a note from one person to the user alone (with a description that says
  the user has seen it already), a mention on a board many read, and a
  first note from an unknown number that carries no text.
- `plain/` — a skill from before all this: tools with a recommended policy,
  no risk class and no `proactivity` block.

The folders are named after what they are for, not after the skills in
them: tests ask for a fixture by its folder and read everything else from
its files.

`names.txt` lists the names of the published skills, which must stay out of
`src/` just like the fixtures' own (those are read from the fixtures).
Refresh it from the marketplace index when a skill is published.
`not-kinds.txt` lists the dotted texts in core's code that are not the kind
of anything a provider reports.
