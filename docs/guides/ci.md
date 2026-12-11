---
title: CI
parent: Guides
nav_order: 1
---

# Using affected in CI
{: .no_toc }

1. TOC
{:toc}

## The GitHub Action

```yaml
on: pull_request
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - uses: pnpm/action-setup@v6
      - uses: actions/setup-node@v7
        with: { node-version: 24, cache: pnpm }
      - run: pnpm install --frozen-lockfile
      - uses: enekos/affected@v0
        with:
          run: pnpm vitest run {files}
```

| Input | Default | |
|---|---|---|
| `run` | | Command to run with the selection. `{files}` expands to the hit test files and `{names}` to the hit entries; without either the files go last. Skipped when nothing is hit; run on everything when the analysis fails. Empty: only set outputs. |
| `entries` | `tests` | `tests` asks Vitest or Jest for the test files. `config` uses `affected.config.*` or `-e` flags in `args`. |
| `args` | | Extra CLI flags, such as `--runner jest`, `-g '.github/**'` or `-e "my app=apps/my app/tsconfig.json"`. |
| `base` | `auto` | The pull request's target branch; on a push, the commit before it, or the default branch when the push creates the branch. A branch name such as `main` is fetched and compared as `origin/main`. |
| `working-directory` | `.` | Where to run. |
| `summary` | `true` | Write a job summary with the chain behind each hit. |
| `fetch` | `true` | Fetch the base branch into `origin/<branch>` when the checkout lacks it, and on a shallow checkout deepen until the fork point. |
| `version` | the Action's | `@enekos/affected` version to run. |
| `mode` | `select` | `select` runs `run` on the selection; `shadow` runs it on everything and compares; `order` runs the selection first, then the rest. See [Prove it before skipping](#prove-it-before-skipping). |
| `results` | | The JSON report `run` writes, for comparing a full run with the selection. |
| `full-on` | | Events or branches that run everything, such as `push, merge_group` or `main, release/*`. |
| `ledger`, `ledger-branch`, `ledger-window` | | Keep one JSON line per run and show trailing recall and minutes saved. |
| `comment`, `key`, `token`, `pull-request` | `false` | Keep a blast-radius comment on the pull request. |

`run` and `args` split into words the way a shell does, without running one: `'…'` and `"…"` quote,
`\` outside quotes escapes the next character, and spaces and newlines separate words, so a folded or multi-line value
is one command. Nothing is expanded: `$VAR`, globs and `$(…)` reach the CLI as written. Use
workflow expressions for values from the workflow. An unbalanced quote fails the step.

Outputs: `affected` (JSON array of hit entries), `any`, `files` (JSON array of hit test files),
`matrix` (`{"entry": [...]}`), `count` and `total`; with the inputs below also `full`, `missed`,
`saved-minutes`, `recall` and `comment-url`. The Action needs Node on the runner and the
project's dependencies installed, because it asks the project's own test runner for its test files.

To only decide whether a job runs, leave `run` empty and use the outputs:

```yaml
      - id: affected
        uses: enekos/affected@v0
        with:
          entries: config
          args: -e api=apps/api/tsconfig.json -e prompts=packages/prompts/tsconfig.json
      - run: pnpm eval:prompts
        if: contains(fromJSON(steps.affected.outputs.affected), 'prompts')
```

## Prove it before skipping

Skipping tests is a bet that the import graph saw every dependency. Shadow mode lets the repository
show that before anything is skipped: every test still runs, and each run records what the selection
would have run, whether any failing test was outside it, and how long the skipped tests took.

```yaml
on:
  pull_request:
  push:
    branches: [main]
  merge_group:
permissions:
  contents: write        # ledger-branch pushes the ledger
  pull-requests: write   # comment
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - uses: pnpm/action-setup@v6
      - uses: actions/setup-node@v7
        with: { node-version: 24, cache: pnpm }
      - run: pnpm install --frozen-lockfile
      - uses: enekos/affected@v0
        with:
          mode: shadow
          run: pnpm vitest run --reporter=default --reporter=json --outputFile=affected-results.json {files}
          results: affected-results.json
          ledger-branch: affected-ledger
          comment: true
```

A shadow run passes no files to the runner, so `{files}` drops out and the whole suite runs. After it,
the Action compares the runner's JSON report with the selection (`affected --compare-shadow`) and:

- warns on each **miss**, a failing test the selection would have skipped, with the changed files it
  had no chain from: the bug report for the missing edge;
- adds the comparison and the ledger's trailing numbers to the job summary;
- sets `full=true`, `missed`, `saved-minutes` and, with a ledger, `recall`.

The step's exit code is the test command's. Reports: Vitest `--reporter=json --outputFile=<file>`,
Jest `--json --outputFile=<file>`, Playwright `--reporter=json` with `PLAYWRIGHT_JSON_OUTPUT_NAME=<file>`
(with `affected tests --runner playwright`). The file is deleted before the run, so a stale report
never counts.

Minutes saved are the full run's wall time scaled by the share of suite time spent in tests the
selection would have skipped (by test count when the report has no timings). Runners that run suites in
parallel make this an estimate, not a measurement.

### The ledger

`ledger: <file>` appends one JSON line per run: commit, base, event, mode, selected and total tests,
uncertain tests, wall time, exit code and, on a full run, the failures caught (with their chain) and
missed (with the changed files), suite time and time saved. The job summary reads it back:

> **0 misses over 50 runs**: selection would have run every failing test and would have saved 412 min of 655 min (62.9%).

with recall (failed tests the selection would have run), precision (selected tests that failed, over
runs with a failure), the selected share and minutes saved, over the last `ledger-window` (50) full runs.
That line is the one to read before switching `mode: shadow` to `mode: select`.

The ledger must outlive the job. Two ways:

- **`ledger-branch: affected-ledger`** (built in). The Action fetches the branch, commits the file with
  the new line on top of it using git plumbing (the checkout is not touched), and pushes; a push that
  loses a race starts over from the new tip. The branch starts as an orphan holding only the ledger.
  It needs `contents: write`, which pull requests from forks never get: their runs still report in
  their own summary, with a warning. Protect the branch from deletion, not from the Actions bot.
- **actions/cache**, when the token cannot push. Caches are immutable and scoped to a branch: restore
  the newest by prefix and save under a new key each run. A pull request reads the default branch's
  cache but writes its own, so each pull request sees the default branch's runs plus its own; only
  runs on the default branch add up across pull requests.

  ```yaml
      - uses: actions/cache/restore@v5
        with:
          path: .affected/ledger.jsonl
          key: affected-ledger-${{ github.ref_name }}-${{ github.run_id }}
          restore-keys: |
            affected-ledger-${{ github.ref_name }}-
            affected-ledger-${{ github.event.repository.default_branch }}-
      - uses: enekos/affected@v0
        with:
          mode: shadow
          run: pnpm vitest run --reporter=default --reporter=json --outputFile=affected-results.json
          results: affected-results.json
          ledger: .affected/ledger.jsonl
      - uses: actions/cache/save@v5
        if: always()
        with:
          path: .affected/ledger.jsonl
          key: affected-ledger-${{ github.ref_name }}-${{ github.run_id }}
  ```

  An artifact works the same way for a one-off audit: upload the file and download it in the next run
  with `actions/download-artifact` and a `run-id`.

### Safety net: select on pull requests, everything on main

Once the ledger is convincing, switch to `mode: select` and keep full runs where they matter:

```yaml
      - uses: enekos/affected@v0
        with:
          run: pnpm vitest run --reporter=default --reporter=json --outputFile=affected-results.json {files}
          results: affected-results.json
          full-on: main, merge_group
          ledger-branch: affected-ledger
```

`full-on` takes event names (`push`, `merge_group`, `schedule`, …) and branch names or `prefix/*`
globs, matched against the ref of runs that are not pull requests. A match runs everything and compares
exactly as `mode: shadow` does, so when the merge queue or `main` fails a test that the selection on
the pull request would have skipped, the miss lands in the ledger and the summary with the changed
files behind it. Pull requests keep selecting.

`mode: order` is the other middle ground: it runs the selected tests first, closest chain first, then
the rest, so failures show up sooner and nothing is skipped.

### Blast radius on the pull request

`comment: true` keeps one comment on the pull request with:

- how many tests the change reaches, out of how many;
- each hit test with its shortest import chain from the change;
- uncertain tests (incomplete analysis) with the reason, and whether they were selected anyway;
- in a shadow or `full-on` run, the time the selection would have skipped and any test it would have
  missed;
- the ledger's trailing line, when there is one.

Only a comment the token's own identity wrote is updated, as with the coverage comment; `key` tells
several apart. It needs `pull-requests: write`; with a read-only token (forks) the step warns and
carries on.

## Coverage comment on pull requests

`enekos/affected/coverage@v0` keeps one comment on the pull request up to date with the coverage of the
changed lines and the change's blast radius: how many tests it reaches, through which changed files, and
which changed lines no test ran.

```yaml
on: pull_request
permissions:
  contents: read
  pull-requests: write
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - uses: pnpm/action-setup@v6
      - uses: actions/setup-node@v7
        with: { node-version: 24, cache: pnpm }
      - run: pnpm install --frozen-lockfile
      - uses: enekos/affected/coverage@v0
        with:
          run: pnpm vitest run --coverage --coverage.reporter=json
          min-diff: 80
```

The comment holds:

- a headline with the coverage of changed lines, and ❌ when a minimum is not met;
- lines, functions and branches against their minimums;
- the blast radius: tests reached out of all tests, then one row per changed file with the tests it
  reaches, its changed lines that ran, and links to those that did not. A file with code that no test
  reaches is flagged `0 ⚠️`;
- folded: why each test was reached, the impact diagram, functions in changed files that were never
  called, and stale reports.

The same report goes to the job summary, and changed lines no test ran are annotated on the diff. A
failed test command or an unmet minimum fails the step after the comment is written; the comment shows
both, and the step exits with the command's code, or 1 for a minimum alone. Line links point at the
commit that was checked out and measured: on a pull request, its merge commit.

The comment updated is the one that starts with the `key`'s marker and was written by the token's
identity: the user of a personal access token, or `github-actions[bot]` for `github.token`. A comment
anyone else starts with the marker is left alone. When the report outgrows a comment, the folded
sections go first, then rows of the changed-file table, with a line counting the files left out.

| Input | Default | |
|---|---|---|
| `run` | | Test command to run and measure, as a bash command line. For Jest and Vitest, turn on the runner's coverage with a `json` or `lcov` reporter. |
| `reports` | | Instead of `run`: reports to read, such as the artifacts of sharded test jobs. Counts for the same file add up. |
| `min-diff`, `min-lines`, `min-functions`, `min-branches` | | Minimum percentages. |
| `coverage-args` | | Extra `affected coverage` flags, such as `--exclude **/generated/**`. |
| `selection` | `tests` | Entries for the blast radius: `tests` asks Vitest or Jest, `config` uses `affected.config.*` or `-e` flags in `selection-args`, `none` leaves it out. |
| `selection-args` | | Extra `affected` flags for the blast radius, such as `--runner jest` or `-e 'src/**/*.test.ts'`. |
| `graph` | `true` | Fold the impact diagram into the comment. |
| `key` | `default` | Tells one comment from another on the same pull request, such as one per package. |
| `title` | `Coverage` | Heading of the comment. |
| `comment`, `summary`, `annotations` | `true` | Turn each output off. |
| `pull-request` | the event's | Pull request to comment on, for a `workflow_run` workflow. |
| `token` | `github.token` | Needs `pull-requests: write`. A pull request from a fork gets a read-only token: the report then stays in the job summary. |
| `base`, `working-directory`, `fetch`, `version` | | As for `enekos/affected@v0`. |

Outputs: `diff`, `lines`, `functions`, `branches` (percentages), `tests-hit`, `tests-total` and
`comment-url`. Both sides compare commits (`--committed`), so files a job writes into the checkout are
not changes.

### Sharded test jobs

When tests run across several jobs, have each upload its report and comment from one job after them:

```yaml
jobs:
  test:
    strategy:
      matrix:
        shard: [1, 2, 3]
    steps:
      # checkout, install …
      - run: pnpm jest --shard=${{ matrix.shard }}/3 --coverage --coverageReporters=json
      - uses: actions/upload-artifact@v7
        with:
          name: coverage-${{ matrix.shard }}
          path: coverage/coverage-final.json

  coverage:
    needs: test
    runs-on: ubuntu-latest
    permissions:
      contents: read
      pull-requests: write
    steps:
      # checkout, install: the blast radius asks the test runner for its files
      - uses: actions/download-artifact@v8
        with:
          pattern: coverage-*
          path: ${{ runner.temp }}/coverage
      - uses: enekos/affected/coverage@v0
        with:
          reports: ${{ runner.temp }}/coverage
          min-diff: 80
```

Istanbul reports name files by absolute path, and every job checks out to the same directory, so the
reports line up with the checkout. Keep `if: always()` off the coverage job unless a partial report is
wanted when a shard fails.

## Diagram the changes in a pull request

Run `affected --base origin/main -e 'src/**/*.test.ts' --graph mermaid` to print a fenced Markdown diagram. Supply your own named entries to show app or package impact. Paste the output in a PR, or add `--github-summary` in the Node CLI to append it to the job summary. The JS API accepts `graph: 'mermaid'` and returns the Markdown in `result.mermaid`.

Edges point from the changed input toward its consumers. Each selected entry shows one shortest chain, with base or head labels, plus its other known hits. A strict fallback appears separately from a known dependency. The diagram caps entries, long paths and additional files with counts. Use `--json` for the complete selection.

## Fetch enough history

`affected` needs the merge base of your branch and its target. A default shallow checkout has none, and
`affected` stops with an error rather than guessing:

```
affected: no merge base with origin/main: this is a shallow clone. Fetch history first …
```

The Action fetches what it needs. Without it, use `fetch-depth: 0` on GitHub Actions (add
`filter: blob:none` on large repositories; base blobs are read on demand).

## GitHub Actions: skip a job

```yaml
jobs:
  changes:
    runs-on: ubuntu-latest
    outputs:
      affected: ${{ steps.affected.outputs.affected }}
      any: ${{ steps.affected.outputs.any }}
    steps:
      - uses: actions/checkout@v4
        with: { fetch-depth: 0 }
      - uses: actions/setup-node@v4
        with: { node-version: 22 }
      - id: affected
        run: >
          npx -y @enekos/affected --strict --base auto --github-output
          -e api=apps/api/tsconfig.json
          -e web=apps/web/tsconfig.json
          -e prompts=packages/prompts/tsconfig.json

  prompt-evals:
    needs: changes
    if: contains(fromJSON(needs.changes.outputs.affected), 'prompts')
    runs-on: ubuntu-latest
    steps:
      - run: echo "prompts changed"
```

`--base auto` uses the pull request's target branch (`GITHUB_BASE_REF`), so the same step works on every
PR. `--github-output` writes `affected` (a JSON array of hit entry names), `any` (`true`/`false`),
`files`, `matrix`, `count` and `total`; `--github-summary` adds a Markdown table to the job summary.

## GitHub Actions: a matrix of hit entries

```yaml
  build:
    needs: changes
    if: needs.changes.outputs.any == 'true'
    strategy:
      matrix:
        app: ${{ fromJSON(needs.changes.outputs.affected) }}
    runs-on: ubuntu-latest
    steps:
      - run: echo "building ${{ matrix.app }}"
```

## GitLab CI

```yaml
prompt-evals:
  variables:
    GIT_DEPTH: 0
  script:
    - |
      status=0
      npx -y @enekos/affected --strict --base auto -e prompts=packages/prompts/tsconfig.json --exit-code || status=$?
      case "$status" in
        0) pnpm eval:prompts ;;
        1) : ;;
        *) exit "$status" ;;
      esac
```

`--base auto` reads `CI_MERGE_REQUEST_TARGET_BRANCH_NAME`. With `--exit-code`, the command exits `0`
when an entry is hit, `1` when none is, and `2` on an error — never treat `2` as "skip".

## Base detection

`--base auto` (or `base: 'auto'`) resolves, in order: `AFFECTED_BASE`, `GITHUB_BASE_REF`,
`CI_MERGE_REQUEST_TARGET_BRANCH_NAME`, `BUILDKITE_PULL_REQUEST_BASE_BRANCH`,
`BITBUCKET_PR_DESTINATION_BRANCH`, `SYSTEM_PULLREQUEST_TARGETBRANCH` — each as `origin/<branch>` — and
falls back to the layer below the checked-out branch when [`gh stack`](https://github.com/github/gh-stack)
tracks it (the local branch, else `origin/<branch>`, skipping merged and deleted layers), then to
`origin/HEAD`. On pushes to `main` set `AFFECTED_BASE` to the previous commit (for example
`${{ github.event.before }}`).

### Stacked pull requests

Each layer's pull request targets the branch below it, so in CI `GITHUB_BASE_REF` already names the
right base, and locally `--base auto` finds it from `gh stack`. When a lower layer is squash-merged,
the next pull request is retargeted to the trunk while its fork point still predates the squash. A
changed file therefore counts only when it differs from both the fork point and the base's tip: the
files a merge into the base would change.

## Inputs no import reveals

Declare runtime inputs such as generated code or template directories with per-entry globs.

```sh
npx affected -e api=apps/api/tsconfig.json -i 'api=apps/api/templates/**' -g .nvmrc -b auto
```

`-g` hits every entry; `-i name=glob` hits one.
