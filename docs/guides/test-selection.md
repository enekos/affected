---
title: Test selection
parent: Guides
nav_order: 2
---

# Run only the tests a diff reaches

`affected tests` makes each test file an entry. It asks the project's own runner which files it would
run: Vitest through `createVitest` (Vitest 3 or later), Jest through `--listTests` and `--showConfig`, and Playwright through `test --list`.
Setup and global-setup files become extra roots of every test entry, so a change behind a setup file
selects every test, and the runner's config file is a global. Entries share resolution work, so a
thousand of them cost little more than one — 1,183 test files resolve in ~220 ms on a 5,000-file service.

```sh
npx affected tests                                   # what would run, and why
npx affected tests -- vitest run {files}             # run it
npx affected tests --runner jest -- jest {files}
vitest run $(npx affected tests --format vitest)     # or splice runner arguments yourself
```

| | |
|---|---|
| Some tests hit | The command runs with `{files}` replaced by them (or the files appended). |
| None hit | The command is skipped and `affected` exits 0. `--format vitest\|jest\|playwright` prints a filter that runs nothing and passes. |
| Every test hit | The command runs without file arguments, which is the full suite. |
| Analysis failed (no merge base, unknown ref) | The command runs on everything. Without a command, `affected` exits 2. |
| An import could not be resolved | Strict is on by default with `tests` and commands: the entry is selected. `--no-strict` turns it off. |

For other runners, use glob entries: `npx affected -e 'test/**/*.test.ts' -b auto -- node --test {files}`.

## From code

```ts
// scripts/affected-tests.ts
import { execFileSync, spawnSync } from 'node:child_process'
import { affected } from '@enekos/affected'

const tests = execFileSync('git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard', '*.test.ts'], { encoding: 'utf8' }).split('\0').filter(Boolean)
const result = affected({
  entries: Object.fromEntries(tests.map(file => [file, [file]])),
  base: 'auto',
  strict: true,
  globals: ['jest.config.*', 'tsconfig*.json'],
})
if (result.any) {
  const run = spawnSync('pnpm', ['exec', 'jest', '--runTestsByPath', ...result.hit], { stdio: 'inherit' })
  if (run.error) throw run.error
  process.exitCode = run.status ?? 1
}
```

Leave lockfiles out of `globals`: a change to `package-lock.json`, `pnpm-lock.yaml` or a Yarn Berry
`yarn.lock` already selects only the tests importing a dependency whose resolution changed, transitively.
Lockfiles the selector cannot compare (Yarn classic, Bun, unknown versions, changed settings or
overrides) select every test.

## Playwright projects and setup

```sh
npx affected tests --runner playwright -b origin/main -- playwright test --test-list {test-list}
```

Each entry identifies a project and a spec file. A temporary Playwright test list preserves that pair when multiple projects share the same file. Playwright runs its usual prerequisites. If a helper declares tests outside their collected spec file, Playwright cannot reliably express that file in a test list. The command falls back to the full run and a plan-only invocation reports the reason. To pass the plan to an existing scheduler, use `--names` for Playwright test-list lines or `--format paths` for a deduplicated file list. Pass the same config to discovery and execution when using a custom config. Test-list execution requires a Playwright version with `--test-list`.

The config and its imports, global setup/teardown and prerequisite project files are roots for the relevant entries. Deleted scripts in a prerequisite project's directory conservatively select its dependents. Playwright discovery defaults to runtime imports. Use `--types` to include type-only imports.

### The app under test

End-to-end specs never import the app: they load it with `page.goto`. The import graph alone would
call every spec unaffected by an app change, so discovery adds the app. A change the app reaches
selects every end-to-end spec, with reason `app`. A change to a spec, a page object or a fixture
under the test directory still selects only the specs that import it.

Without configuration the app is every changed file outside the Playwright test directories, so a
README edit runs the whole suite. Name the app to narrow that:

```json
{ "tests": { "runner": "playwright", "app": { "from": "tsconfig.app.json", "inputs": ["index.html", "public/**"] } } }
```

`app` takes the same shapes as an entry: a tsconfig, entry files, or `{ from, inputs }` for files no
import reaches (HTML, static assets, server code behind an API). A test directory at the repository
root holds the app too, so there only spec files count as test changes.

Component testing (`@playwright/experimental-ct-*`) mounts what each spec imports, so it selects
through the import graph like a unit test. The template's `index.*` script is a root of every spec and
its `index.html` a global. A config is recognised as component testing when it names the package;
one that reaches it through another file is treated as end-to-end, which only selects more.

Glob entries with `--format playwright` get no app and print a warning: use discovery, or add the app
with `--global`/`--input`.

Runtime analysis across a git base can narrow a change to an exported function, class or literal through a barrel of re-exports. Both revisions must preserve the exports and module initialization. A side-effect import, namespace consumer or uncertain change keeps the broader selection. The file inventory still lists all reachable modules.

## Verify selection while running the full suite

Capture one entry per test file. The first root is the path matched against the runner report. In CI store both artifacts outside the working tree and compare results in the same checkout.

```sh
npx affected tests --shadow-out "$RUNNER_TEMP/selection.json"
```

Run the full suite with its JSON reporter. Run the comparison even if the tests fail. In GitHub Actions put each command in a separate step and use `if: always()` on the comparison step.

```sh
pnpm exec vitest run --reporter=json --outputFile="$RUNNER_TEMP/full.json"
npx affected --compare-shadow "$RUNNER_TEMP/selection.json" --results "$RUNNER_TEMP/full.json"
```

The comparison prints candidate and selection counts, failing files missed by the selector, and candidate files missing from the full run. It exits 1 for either disagreement. The full test step retains its own exit status. For programmatic use, call `shadowPlan(result, entries, cwd)` and `compareShadow(plan, runnerJson, cwd)`.


For Playwright, write the plan from discovery and compare it with the JSON reporter. Entries match by
project and file, so a spec skipped for one project and failing there counts as a miss even when it ran
for another. Flaky specs (failed, then passed on retry) are listed apart and are not misses.

```sh
npx affected tests --runner playwright --shadow-out "$RUNNER_TEMP/selection.json"
pnpm exec playwright test --reporter=json > "$RUNNER_TEMP/full.json"
npx affected --compare-shadow "$RUNNER_TEMP/selection.json" --results "$RUNNER_TEMP/full.json"
```

## Run the selection first instead of skipping

`--order` splits one run into two: the hit tests, then the rest. Nothing is skipped, so it cannot miss
a failure, but a broken selection fails minutes sooner. It suits slow browser suites before a team
trusts skipping.

```sh
npx affected tests --runner playwright --order -- playwright test --test-list {test-list}
```

The exit status is the first failing run's. With no hits, or every test hit, the command runs once.
## Explain a selection

```ts
for (const name of result.hit) console.log(name, '←', result.why(name)?.join(' → '))
```

`why` returns the shortest import chain from the test file to a changed file — paste it in a PR comment
when someone asks why their test ran.
