---
title: Coverage
parent: Guides
nav_order: 4
---

# Measure coverage, and coverage of a diff
{: .no_toc }

1. TOC
{:toc}

`affected coverage` reads what a test run left behind and reports lines, functions and branches. It needs
no instrumentation and no runner plugin: Node records execution counts itself when `NODE_V8_COVERAGE` is
set, and the command reads those files against the source as it is now. With a base it also answers the
question a review asks: of the lines this change added, which ran?

```sh
npx affected coverage -- node --test            # run the tests and measure them
npx affected coverage -- vitest run             # any command that starts Node
npx affected coverage coverage/lcov.info        # or read a report another tool wrote
npx affected coverage --min-diff 80 -- pnpm test
```

```
Coverage of 2 files from 1 v8 reports
  lines       40.0%  4 / 10
  functions   33.3%  1 / 3
  branches    16.7%  1 / 6

Changed lines since main: 0.0%  0 / 4
  src/price.js  11–13
  src/tax.js    never loaded: 1
```

The command's output goes to stderr, so stdout holds only the report. Its exit code becomes
`affected coverage`'s; a minimum that is not met exits 1.

## What it reads

| Input | Written by | Detail |
|---|---|---|
| Raw V8 output | `NODE_V8_COVERAGE=<dir>`, `c8` | Lines, functions, branch arms |
| Istanbul JSON (`coverage-final.json`) | `nyc`, Jest, Vitest's `istanbul` provider | Lines, functions, branches as the tool counted them |
| lcov (`lcov.info`) | most tools | Lines, plus `FN` and `BRDA` records when present |

Name files or directories, mixed freely; counts for the same file add up across reports and across the
processes of one run. With nothing named, the command reads the directory `NODE_V8_COVERAGE` points to,
then coverage directories at and below the working directory.

Raw V8 output lists everything a process loaded. Tests, mocks, config files, declaration files,
`node_modules` and coverage directories are left out unless `--include` asks for them; `--exclude`
removes more. Reports another tool wrote already made that choice, and only `--include` and `--exclude`
narrow them.

## How V8 counts become lines

V8 reports byte ranges with counts, nested by function and block. `affected coverage` parses each source
file and places the ranges on its syntax:

- A line counts when a statement or expression that can run starts on it. Comments, blank lines, closing
  punctuation, type declarations and `import` lines are not executable.
- Each function, method, accessor, arrow function and class static block is a function. An uncalled one
  is listed with its line.
- Branch arms are the two sides of `if` and `?:`, each `switch` case, the right side of `&&`, `||` and
  `??`. A covered line with an arm that never ran is *partial*.
- TypeScript run through Node's type stripping maps one to one. Bundled or transpiled code is mapped back
  through its source map, inline or beside the file, and counts land on the original source.

Ignore comments work as in the tools they come from: `/* v8 ignore next */`, `/* c8 ignore start */` …
`/* c8 ignore stop */`, `/* istanbul ignore if */`, `ignore else`, `ignore file`, and
`/* node:coverage disable */` … `enable`.

## Coverage of a diff

`--base <ref>` reports the lines changed since the fork from `<ref>`, like `affected` itself; the default
`auto` is the CI pull request's target branch, and `none` turns the section off. `--committed` compares
the base with `HEAD` and ignores the working tree.

A changed file falls into one of four groups:

| | Counted as |
|---|---|
| Measured | Its changed executable lines, covered or not |
| Never loaded | No test imported it: every changed executable line is uncovered |
| Stale | The reports describe an older version of the file: every changed executable line is uncovered |
| Unmeasured | Not source the reports could cover (a config file, a test, a non-JS file): listed, not counted |

`--all` extends the never-loaded rule to the whole report: every source file git knows that no test loaded
counts as uncovered, which is the honest denominator for a percentage of a codebase.

## Counts that no longer fit the file

Counts recorded against one version of a file mean nothing on another. Three checks withdraw them:

- **V8 output**: the functions V8 reports must sit where the parser finds functions. Moved or resized
  code fails the check.
- **Source maps**: the original source must still be the text that was compiled.
- **Edited after recording**: a file modified after the oldest report that mentions it, where git
  confirms a change (it differs from `HEAD`, is untracked, or a later commit touched it). A checkout or a
  `touch` alone does not count.

A stale file shows in its own section with the reason. `--allow-stale` places the counts anyway.

## In CI

```yaml
- run: npx affected coverage --min-diff 80 --github-summary --format github -- pnpm test
```

`--format github` prints annotations on the uncovered changed lines, `--github-summary` appends a table
to the job summary, `--format markdown` prints the same table for a pull request comment, and
`--lcov-out coverage/lcov.info` writes a tracefile for services that take one. The checkout needs the
base commit, as for `affected`: see [CI](ci.html).

To gate only the changed lines of a pull request and leave the rest of the codebase alone, use
`--min-diff` without the other minimums. A diff with no executable lines passes any minimum.

## Limits

- Default parameter values: V8 gives no block counts for them, so they produce no branch arms.
- V8 keeps block counts only for functions that ran; an uncalled function is uncovered as a whole.
- Indexed source maps (`sections`) and scripts that are not files (`eval`, `data:` URLs) are skipped.
- An edit committed in the same second the report was written is not seen as an edit.
- Only JavaScript and TypeScript are measured. Coverage of code that runs in a browser needs a report in
  one of the formats above.

## Speed

Four V8 reports over TypeScript's own compiler bundle (`_tsc.js`, 6.2 MB, 102,219 executable lines,
10,885 functions, 64,214 branch arms) take 0.06 s and about 88 MB on an Apple M-series laptop.
