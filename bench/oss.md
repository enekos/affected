# Replaying real OSS commits

The corpus in `cases/` is synthetic: each case is a few files written to show one behaviour. Real
repositories find the behaviours nobody thought to write down. This page describes how to replay the
history of a public project through `affected` and compare the selection with an oracle. It is manual
and offline: you make the clone, and CI never runs it.

## Recipe

1. Clone the project and install its dependencies (lockfile resolution and `exports` need
   `node_modules`).
2. Build the binary: `cargo build --release -p affected-ts`.
3. Replay the last N commits:

   ```sh
   node bench/oss.mjs --repo ../date-fns --commits 200 --out date-fns.json -- -e 'src/*/index.ts'
   ```

   Each record holds the commit, its changed files and the entries hit.
4. Build the oracle for the same commits. Two work well:
   - **Bundler graph.** Bundle every entry with `esbuild --metafile` at the commit and at its parent; an
     entry is truly affected when a changed file is in either metafile's `inputs`. This checks the
     import graph, not test behaviour.
   - **Real failures.** Run the full suite at each commit and keep the suites that fail; every one of
     them must be selected. This is what the ROADMAP's "recall vs. real failures" means.
5. Diff the two. A miss (oracle says affected, `affected` did not select it) is a bug: reduce it to a
   case in `cases/` (see the [Selection Bench guide](../docs/guides/selection-bench.md)).

## Prior results

| Project | Oracle | Result |
|---|---|---|
| [date-fns](https://github.com/date-fns/date-fns) | esbuild metafile | 735/735 selections agree |
| [nanoid](https://github.com/ai/nanoid) | full test run | one miss: the CLI test checks help text no import names (fix with a `links` entry or `-i`) |

The exact commit ranges were not recorded; the next replay should record them here.

The nanoid miss is the kind the bench exists for: not a resolver bug but a dependency no import shows.
It is fixed in configuration (`links`), and the guide's recipes cover it.

## Adding a project

Good candidates are small TypeScript projects with many entries and a fast test suite. Record the
exact `--entry` arguments and the commit range next to the result, so anyone can rerun it.
