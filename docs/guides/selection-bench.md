---
title: Selection Bench
parent: Guides
nav_order: 5
---

# Selection Bench
{: .no_toc }

A test selector earns trust by never skipping a test it should have run. The Selection Bench is the
corpus that holds `affected` to that: each case is a tiny repository, a change, and the entries the
change must select. **Every miss is a bug report** — reduce it to a case and add it here.

1. TOC
{:toc}

## Run it

```sh
cargo build -p affected-ts
pnpm bench                       # or: node bench/run.mjs
node bench/run.mjs --case rename --keep   # one case, keep its temp repo to poke at
```

The runner has no dependencies. It finds the binary in `$CARGO_TARGET_DIR` or `target/` (newest of
`release` and `debug`), or takes `--bin <path>` / `AFFECTED_BIN`. For each case it commits the base
files into a temporary git repository, commits the change on top, runs
`affected --base <base> --committed --json` with the case's entries, and scores the selection.
`--json-out <file>` writes the summary as JSON; under GitHub Actions the table also goes to the job
summary. CI runs it on the release binaries it already builds.

## Outcomes

| Outcome | Meaning | Fails the run |
|---|---|---|
| pass | every must-hit entry selected, no must-not-hit entry selected | no |
| miss | a must-hit entry was not selected | **yes** |
| over-select | a must-not-hit entry was selected | **yes** |
| error | the case could not be materialised, or `affected` printed no JSON | **yes** |
| known miss | the case carries a `known` marker and still fails | no |
| unexpectedly passing | the case carries a `known` marker and now passes | no — remove the marker |

Recall is must-hit entries found over must-hit entries expected; precision is must-hit entries found
over every labelled entry selected. Both are reported for required cases (what CI gates on) and for all
cases, known misses included (the honest number).

## Add a case

Write `bench/cases/<id>.json`:

```json
{
  "description": "A transitive static import reaches the changed file.",
  "base": {
    "tsconfig.json": "{}\n",
    "src/a.ts": "import { b } from './b'\nexport const a = b\n",
    "src/b.ts": "export const b = 1\n",
    "src/z.ts": "export const z = 1\n"
  },
  "change": [{ "op": "edit", "path": "src/b.ts", "content": "export const b = 2\n" }],
  "entries": { "a": "src/a.ts", "z": "src/z.ts" },
  "expect": { "hit": ["a"], "notHit": ["z"] }
}
```

| Field | |
|---|---|
| `base` | Files at the base revision, path to contents. A JSON object as contents is written pretty-printed. |
| `symlinks` | Optional, link path to target, e.g. `{ "node_modules/@acme/ui": "../../pkgs/ui" }` for workspaces. |
| `change` | Ops applied in order and committed: `edit` / `add` (`path`, `content`; `edit` without `content` appends a line), `delete` (`path`), `rename` (`from`, `to`, optional new `content`). |
| `entries` | Entry name to `--entry` value: a file, comma-separated files, or a `tsconfig.json`. |
| `args` | Optional extra CLI arguments, e.g. `["-g", ".github/workflows/*.yml"]`. |
| `expect.hit` | Entries the change must select. |
| `expect.notHit` | Optional entries it must not select. Add one where it is cheap: a selector that selects everything has perfect recall. |
| `known` | Optional marker naming the branch or issue that fixes a known miss. |

Put `node_modules` in a `.gitignore` under `base` when the case needs installed packages: their files
are written but not committed, as in a real checkout.

A case for a bug that is not fixed yet gets `"known": "<branch or issue>"`, so it documents the miss
without failing CI. When the fix lands the case reports "unexpectedly passing"; delete the marker in the
same pull request and the case becomes required.

## Real repositories

`bench/oss.md` describes replaying the history of public projects (date-fns, nanoid) with
`bench/oss.mjs` and comparing the selection with an esbuild metafile or with the tests that really
failed. It is manual and needs a clone, so CI does not run it.
