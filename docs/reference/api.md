---
title: JavaScript API
parent: Reference
nav_order: 1
---

# JavaScript API
{: .no_toc }

1. TOC
{:toc}

## `affected(options)` / `affectedAsync(options)`

```ts
import { affected, affectedAsync } from '@enekos/affected'
```

`affected` runs synchronously; `affectedAsync` runs on the libuv thread pool and returns a promise. Both
throw on invalid input (see [errors](#errors)).

## Options

| Option | Type | Default | |
|---|---|---|---|
| `entries` | `Record<Name, Entry>` | — | Named starting points. See [entries](#entries). |
| `base` | `string` | — | Compare against the merge base of this ref and `HEAD`; changed files come from git. `'auto'` picks the CI target branch ([detection order](../guides/ci.html#base-detection)). |
| `changed` | `string[]` | — | The changed files, relative to `cwd`. Required without `base`; with `base` it replaces git's list while the fork-point graph is still built. |
| `cwd` | `string` | `process.cwd()` | Paths in and out are relative to it. |
| `uncommitted` | `boolean` | `true` | With `base`, include uncommitted and untracked files. |
| `types` | `boolean` | `true` | Follow `import type` edges. Set `false` for runtime-only reachability. |
| `strict` | `boolean` | `false` | Include uncertain entries on a nonempty diff. |
| `trace` | `TraceEdge[]` | `[]` | Additional parent-to-child dependencies, optionally bound to a revision. |
| `globals` | `string[]` | `[]` | Globs (relative to `cwd`) whose changes hit **every** entry. |
| `links` | `Link[]` | `[]` | Dependencies no import shows: `{ from, to }`, `{ import, to }` or `{ from, match, to }`. See [links](../guides/links.html). |
| `graph` | `'mermaid' \| 'dot' \| 'json'` | — | Include the PR diagram as `r.mermaid`, or every entry's whole graph as `r.dot` (Graphviz) or `r.graph` (nodes and edges, the [`--graph json` schema](cli.html#graph-json)). |
| `explain` | `boolean \| Name[]` | — | Keep the whole graph of these entries (all with `true`) so `r.explain(name)` lists every chain. |
| `explainLimit` | `number` | `20` | Chains per changed file and side for `explain`. |
| `repos` | `Record<string, string \| { path, base?, changed? }>` | `{}` | Other checkouts, relative to `cwd`. A link target `'<name>:<glob>'` sees their changes. See [other repositories](../guides/links.html#other-repositories). |

## Selection policy and traced inputs

`strict: true` selects entries with incomplete analysis when the diff contains changes. With the default `strict: false`, inspect `entry.status` and `entry.diagnostics` before skipping an entry. Diagnostics identify the file, expression and graph revision. A definite hit remains selected even when other imports in that entry are unresolved.

Lockfile changes follow resolved packages and transitive consumers on both revisions: npm package-lock and shrinkwrap v2/v3, pnpm v6 and v9 (peer-suffixed snapshots included), and Yarn Berry (v2+; a peer dependency counts as every locked package of that name). Adding or deleting a standalone npm v2/v3 lockfile in a subdirectory selects entries reaching that directory on either revision. Other missing snapshots, unsupported formats or versions, unresolved required lockfile dependencies and changes to lockfile settings, overrides or patches select every entry. Yarn classic (v1) and Bun lockfiles always select every entry. A global glob for a lockfile explicitly selects every entry.

Pass observed dependencies as `trace: [{ from, to, revision }]`. Paths are relative to `cwd`. Use `head` or `base` to bind an observation to its snapshot. Omitting the revision applies the edge to both. `why(name)` returns the existing path array. `explain(name)` returns every chain, `{ entry, chains: [{ side, files }], truncated }` (the [`--explain` schema](cli.html#explain-json)), for an entry the `explain` option names, and throws otherwise. `why(name, { details: true })` adds `reason` (`graph`, `link`, `trace`, `input`, `lockfile` or `unknown`), `revision` and `traceSteps` (the target of each traced edge along the chain). A strict fallback has reason `unknown` and an empty chain.

```ts
import { nodeFileTrace } from '@vercel/nft'
import { affected, fromNftTrace } from '@enekos/affected'

const cwd = process.cwd()
const test = 'test/bin.test.js'
const trace = await nodeFileTrace([test], { base: cwd, processCwd: cwd })
const result = affected({ cwd, entries: { cli: test }, base: 'auto', strict: true,
  trace: fromNftTrace(trace, 'head') })
console.log(result.why('cli', { details: true }))
```

## Entries

```ts
type EntryPaths = string | readonly string[]
type Entry = EntryPaths | { from: EntryPaths; inputs?: readonly string[] }
```

- A single path ending in `.json` is a **tsconfig**: its roots are `files` + `include` and every
  referenced project, resolved with its `paths` and `customConditions`.
- Anything else is a list of **source files**, each resolved with its nearest tsconfig.
- A path that does not exist but contains glob characters expands to the files it matches that git does
  not ignore, as with `--entry`; a path that exists is literal, so `app/[id]/page.tsx` stays itself.
- `inputs` are globs (relative to `cwd`) whose changes hit this entry although no import reaches them.

Entry names are inferred as a union of string literals, so `has`, `why` and `entry` only accept names
you declared.

## Result

| Member | Type | |
|---|---|---|
| `hit` | `Name[]` | Hit entries, in declaration order. |
| `any` | `boolean` | Whether any entry is hit. |
| `has(name)` | `boolean` | Whether `name` is hit. |
| `why(name)` | `string[] \| undefined` | Shortest chain from an entry root to a changed file; for an input or global, just the changed file. |
| `entry(name)` | `Entry` | `{ name, hit, hits, chain, files }`. `files` is everything the entry reaches on either revision. |
| `entries` | `Entry[]` | All entries. |
| `changed` | `string[]` | The changed files considered. |
| `toString()` | `string` | One line per entry. |

`hits` and `chain` can contain dependency nodes such as `package.json#zod` — the version range of an
installed package. See [how it works](../how-it-works.html#packages-and-manifests).

## `detectBase(env?)`

Returns the ref `base: 'auto'` resolves to for the given environment (default `process.env`).

## `coverage(options?)`

Measures coverage from reports a test run left behind and returns a `CoverageReport`. It does not run
anything; see the [coverage guide](../guides/coverage.html) for what the counts mean.

```ts
import { coverage } from '@enekos/affected'

const report = coverage({ reports: ['coverage'], base: 'auto' })
for (const file of report.diff?.files ?? []) console.log(file.path, file.uncovered)
```

| Option | | |
|---|---|---|
| `cwd` | `string` | Paths are relative to it. Default `process.cwd()`. |
| `reports` | `string[]` | Files and directories: raw V8 output, Istanbul JSON or lcov. Default: the directory `NODE_V8_COVERAGE` names, then coverage directories at and below `cwd`. |
| `base` | `string` | Also report the lines changed since the fork from this ref. `'auto'` as in `affected`; a guessed ref that does not exist gives `diff: null`. |
| `committed` | `boolean` | With `base`, compare it with `HEAD` rather than the working tree. |
| `include`, `exclude` | `string[]` | Globs that narrow the files measured. |
| `all` | `boolean` | Count source files no test loaded as uncovered. |
| `allowStale` | `boolean` | Place counts on files that changed after they were recorded. |

| Result | | |
|---|---|---|
| `totals` | `{ lines, functions, branches }` | Each `{ covered, total }`. |
| `files` | `FileCoverage[]` | Per file: the three counters, `uncovered` line ranges, `partial` lines, `uncalled` functions, `stale` (the reason, or `null`) and `unloaded`. |
| `diff` | `ChangedCoverage \| null` | `base`, `lines`, per-file `covered`, `uncovered`, `partial` and `unknown` (`'never-loaded'`, `'stale'` or `null`), and `unmeasured` paths. |
| `inputs`, `warnings`, `root` | | The reports read, what could not be placed, and the repository root. |

## Glob entries

`globEntries(patterns, cwd?)` returns one entry per matching file, named by its path:
`affected({ entries: globEntries('src/**/*.test.ts'), base: 'auto' })`. `expandGlobs(patterns, cwd?)`
returns just the paths. Patterns starting with `!` exclude. In a git work tree only files git does not
ignore match, untracked ones included.

## Test discovery

`discoverTests({ cwd?, runner?, config? })` asks Vitest (3 or later, through `vitest/node`) or Jest
(`--listTests`, `--showConfig`), resolved from `cwd`, for the test files and setup files it would load.
It resolves to `{ runner, files: [{ path, setup }], globals }`. `testEntries(suite)` turns that into
entries: each test file first, its setup files after. Add `suite.globals` (the runner configs) to
`globals`.

```ts
const suite = await discoverTests()
const entries = testEntries(suite)
const result = affected({ entries, globals: [...suite.globals], base: 'auto', strict: true })
const files = selectedPaths(result, entries)
```

## Config and output helpers

| | |
|---|---|
| `defineConfig(config)` | Types an `affected.config.ts`; entry names stay literal. |
| `loadConfig(cwd?, file?)` | Loads `file` or the `affected.config.*` in `cwd`: `{ path, config }` or `undefined`. |
| `selectedPaths(result, entries, roots?)` | The first root of each hit entry, or every root with `'all'`, as the CLI's `{files}` without `tests`. |
| `runnerArgs('vitest' \| 'jest' \| 'playwright', paths)` | Arguments that run exactly `paths`, or nothing when it is empty. |
| `observe(test, { root? })` from `@enekos/affected/playwright` | Wrap a Playwright `test` so each test records the repository files its pages load when `AFFECTED_OBSERVE_DIR` is set. |
| `mergeObservations(dir, cwd?)`, `parseObserved(json)`, `blobsAt(rev, paths, cwd?)`, `diffBase(base?, cwd?)` | Merge recorded observations with the blob each file had, and read back the base blobs `selectThroughApp(result, suite, { observed, baseBlobs })` compares them with. |
| `withApp(entries, suite, app)`, `selectThroughApp(result, suite)` | Add the app under test to a Playwright end-to-end suite's entries, then select every spec when the app is hit. Without `app`, any changed file outside the test directories counts. |
| `render(result, entries, format)` | The CLI's `--format` output. |
| `githubOutput(result, entries, roots?)` / `githubSummary(result, base?)` | The CLI's `$GITHUB_OUTPUT` lines and job summary. |
| `substitute(command, files, names)` | A command with `{files}` and `{names}` expanded, as the CLI runs it. |
| `entryRoots(entry)` | Every root of an entry. |

## Errors

| Message | Cause |
|---|---|
| `pass \`base\` or \`changed\`` | Neither was given. |
| `entry not found: …` | An entry path exists on neither side of the diff. |
| `no merge base with …: this is a shallow clone` | Fetch history (`fetch-depth: 0`). |
| `git merge-base … failed` | The base ref does not exist locally. |
| `invalid tsconfig …` / `invalid glob …` | Unparseable input. |
