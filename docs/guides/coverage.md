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
processes of one run. A named directory without reports of its own is searched below, so a directory of
downloaded CI artifacts with one folder per job can be named as a whole. With nothing named, the command reads the directory `NODE_V8_COVERAGE` points to,
then coverage directories at and below the working directory.

Raw V8 output lists everything a process loaded. Tests, mocks, config files, declaration files,
`node_modules` and coverage directories are left out unless `--include` asks for them; `--exclude`
removes more. Reports another tool wrote already made that choice, and only `--include` and `--exclude`
narrow them, also for the files a report names that are not on disk: by their path in the repository
when they have one, else as the report wrote them.

A report written on another checkout, such as a CI artifact, names files under that checkout's path.
Each is matched to a file here by the longest run of trailing path components that only one file
shares. The files matched that way give the other checkout's root away, which places the rest of that
report's files, including one at the top of the repository whose bare name alone would be a guess.

## How V8 counts become lines

V8 reports byte ranges with counts, nested by function and block. `affected coverage` parses each source
file and places the ranges on its syntax:

- A line counts when a statement or expression that can run starts on it. Comments, blank lines, closing
  punctuation and `import` lines are not executable. Neither is TypeScript that a compiler erases:
  type and ambient declarations, annotations, type arguments, `implements` lists, overload signatures
  and the type side of `as` and `satisfies`.
- Each function, method, accessor, arrow function and class static block is a function. An uncalled one
  is listed with its line.
- Branch arms are the two sides of `if` and `?:`, each `switch` case, the right side of `&&`, `||` and
  `??`. A covered line with an arm that never ran is *partial*.
- TypeScript run through Node's type stripping maps one to one. Bundled or transpiled code is mapped back
  through its source map, inline or beside the file, and counts land on the original source.
- Code a bundler removed as unused is not in the bundle's report at all. Add `--all` to count the files
  it came from as uncovered.

Ignore comments work as in the tools they come from: `/* v8 ignore next */`, `/* c8 ignore start */` …
`/* c8 ignore stop */`, `/* istanbul ignore if */`, `ignore else`, `ignore file`, and
`/* node:coverage disable */` … `enable`.

## Vitest and Jest

Both runners compile each file in memory, so Node's own coverage holds nothing that matches the files
on disk: Vitest leaves no entry for them, and Jest leaves entries for code it rewrote. When the command
after `--` ends and nothing measured fits, `affected coverage` reads the reports that command wrote
(`coverage-final.json`, `lcov.info`) and says so; reports older than the run are ignored. Turn the
runner's coverage on with a `json` or `lcov` reporter:

```sh
affected coverage --min-diff 80 -- vitest run --coverage --coverage.reporter=json
affected coverage --min-diff 80 -- jest --coverage --coverageReporters=json
```

Without such a report the output names the cause instead of reporting every file as stale.

### Collect once per Jest worker

For Jest 30.4.2 and later in the 30.x series with the default runtime and `jest-circus`,
`@enekos/affected/jest` can collect V8 counts for the lifetime of each worker. The runner reads
and resets the counters at suite boundaries. The reporter pairs the ranges with Jest’s transformed
source and source maps, then writes the usual Istanbul JSON for `affected coverage`.

```js
// jest.coverage.config.cjs
const { project, reporter } = require('@enekos/affected/jest')
module.exports = {
  ...require('./jest.config.cjs'),
  ...project,
  collectCoverage: false,
  coverageReporters: ['json'],
  reporters: ['default', reporter],
}
```

```sh
jest --config jest.coverage.config.cjs
affected coverage coverage/coverage-final.json --base auto
```

For multi-project runs, put `...project` in each project and the reporter in the root config.
Transforms that rewrite code must emit source maps. Append `reporter` to any existing test reporters. Give each parallel CI job a separate coverage
directory and pass the reports from the current run to `affected coverage` after the jobs finish.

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
  confirms a change: it differs from `HEAD`, is untracked, or differs between `HEAD` and the commit
  `HEAD` was at when the report was written, which the reflog tells. That covers a commit, a checkout of
  an older commit and a pull alike. A `touch`, or a checkout that leaves the file as it was, does not
  count. Without a reflog entry from before the report, nothing vouches for a modified file and it is
  stale.

A stale file shows in its own section with the reason. `--allow-stale` places the counts anyway.

## In CI

```yaml
- run: npx affected coverage --min-diff 80 --github-summary --format github -- pnpm test
```

`--format github` prints annotations on the uncovered changed lines, `--github-summary` appends a table
to the job summary, `--format markdown` prints the same table for a pull request comment, and
`--lcov-out coverage/lcov.info` writes a tracefile for services that take one. To keep a pull request comment with the
coverage of changed lines and the tests the change reaches, use the
[coverage Action](ci.html#coverage-comment-on-pull-requests). The checkout needs the
base commit, as for `affected`: see [CI](ci.html).

To gate only the changed lines of a pull request and leave the rest of the codebase alone, use
`--min-diff` without the other minimums. A diff with no executable lines passes any minimum.

## Limits

- Default parameter values: V8 gives no block counts for them, so they produce no branch arms. Istanbul
  instruments them and reports one arm each.
- A minified bundle maps back approximately: a minifier rewrites statements (`if (a) continue` into a
  conditional expression) and the arms of the rewritten code are not the arms of the source.
- V8 keeps block counts only for functions that ran; an uncalled function is uncovered as a whole.
- Indexed source maps (`sections`) are read as one map; one whose sections point at other maps by `url`
  is not, and the script is measured as it is. Scripts that are not files (`eval`, `data:` URLs) are
  skipped.
- An edit committed, or a checkout made, in the same second the report was written is not seen as an
  edit.
- Percentages show one decimal rounded down, so 99.96% shows as 99.9%; minimums are held against the
  exact value.
- Only JavaScript and TypeScript are measured. Coverage of code that runs in a browser needs a report in
  one of the formats above.

## Compared with c8, Node and Istanbul

Measured on this repository's own tests (`node --test`, 62 raw V8 files) and on a corpus of branch
shapes, against c8 11, `node --experimental-test-coverage` and Istanbul through nyc and Vitest:

- **Functions** match Istanbul and c8 one for one.
- **Branch arms** match Istanbul, except default parameter values (see Limits).
- **Lines**: no line is covered here and uncovered in c8, or the reverse against Istanbul. c8 and Node
  count every line a range touches, so they report as covered some lines that never ran: a
  `} catch {` or `} else {` never entered, the header of a function never called, and lines after an
  early `return`. They also count comments, blank lines and imports as lines, which raises the
  percentage of a file with many of them. Here those lines are uncovered, or not lines.
- **Sources that are not there**: c8 follows a dependency's source map to files the package does not
  ship and lists them; here the report names the compiled file that exists.
- **Runs through tsx or an esbuild bundle** give the same report as Node's type stripping, apart from
  code the bundler removed.

## Speed

Four V8 reports over TypeScript's own compiler bundle (`_tsc.js`, 6.2 MB, 102,219 executable lines,
10,885 functions, 64,214 branch arms) take 0.06 s and about 88 MB on an Apple M-series laptop.

Turning raw V8 output into lcov, release build, same input for both tools:

| Input | `affected coverage` | `c8 report` |
|---|---|---|
| This repository's tests: 62 raw files, 15 MB | 0.02 s | 0.15 s |
| 471 files of `node_modules`, one 2.2 MB raw file | 0.05 s | 1.05 s |
