# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0, minor versions may break the API.

## [Unreleased]

- Reduce unnecessary test selection after pnpm lockfile changes. A workspace package's
  dev-only bumps stay local. For runtime bumps, `affected` follows the imported subpath
  to source and keeps the full `link:` fallback when it cannot trace that subpath.

## [0.7.1] - 2026-12-14

- Docs: examples use a neutral `api` entry.
- Follow aliases of `require` and of `createRequire(…)` results (`const r = require; r('./x')`) like `require` itself; destructuring such as `const { resolve } = require` is not an alias.
- Expand alias globs (`import.meta.glob('@/pages/*.ts')`, `require.context('@/pages')`) through the importing file's tsconfig `paths` (or `baseUrl`), to every target a key lists, so a file a PR adds under the target hits. A pattern no key maps stays a diagnostic.
- On a case-insensitive filesystem (macOS, Windows), an import spelled in another letter case than the file (`./Foo` for `foo.ts`) now reaches the changed file under git's spelling instead of missing it, and reports a diagnostic, so `--strict` treats the entry as uncertain when nothing else hits. The fork point, read from git, still reports the import as unresolved.
- A moved submodule pointer counts as every file below it changed, so entries importing from the submodule are hit. The fork point's graph reads submodule files from the checkout instead of reporting them unresolved.

## [0.7.0] - 2026-12-12

- Add `@enekos/affected/jest` to collect V8 coverage once per Jest worker and report the results against original source locations.
- Read Jest Istanbul reports that use `-1` for an unknown source-map column without dropping the containing file.
- Update oxc to 0.162. Object methods, getters and setters keep the function names and start positions they had in coverage reports.
- CI tests the Jest collector on the newest Jest 30 and on 30.4.2, the oldest its peer range allows.

## [0.6.0] - 2026-12-09

- `--explain <entry>` (both CLIs) lists every import chain from an entry to the changed files, not only the shortest: shortest first, on head and on the fork point (a base-only chain is a removed import), at most `--explain-limit` (20) per changed file and side, with `truncated` saying when more exist. `--json` prints `{ entry, chains: [{ side, files }], truncated }`. The API takes `explain: true | names` and `explainLimit`, and `r.explain(name)` returns the same object; the Rust core has `Options::graphs` and `Report::explain`.
- `--graph dot` and `--graph json` export every entry's whole import graph: Graphviz with changed files highlighted and removed imports dashed, or `{ entries, nodes, edges }`. The API takes `graph: 'dot' | 'json'` and returns `r.dot` or `r.graph`; the Rust core has `Report::dot` and `Report::graph`.
- `affected mcp`: a Model Context Protocol server on stdio (revision 2025-06-18, no new dependencies) for coding agents. Tools: `affected_tests` (the test files the changes reach, each with its chain, the uncertain ones with their reason, and a command for the project's runner), `why` (the chain from one test or entry to a changed file), `blast_radius` (what reaches a file, asked before editing it) and `entries`. It reads `affected.config.*`; `--cwd` picks the repository. Failures are tool errors and the server keeps running.
- Agents guide: `claude mcp add`, Codex and Cursor setup, a Claude Code `Stop` hook that runs the affected tests before Claude finishes, an `AGENTS.md` snippet, and lefthook and husky pre-commit/pre-push hooks.
- GitHub Action `mode: shadow`: runs the whole suite, records what the selection would have run and compares it with the runner's JSON report (`results`), warning on each failing test it would have skipped and estimating the minutes it would have saved. The default stays `mode: select`. `mode: order` runs the selection first, then the rest.
- GitHub Action ledger: `ledger: <file>` appends one JSON line per run (selection, timings, caught failures with their chain, misses with the changed files); `ledger-branch` keeps it on an orphan branch of origin without touching the checkout. The job summary shows trailing recall, precision and minutes saved, led by "0 misses over N runs".
- GitHub Action `full-on: main, merge_group`: run everything on those events or branches and select elsewhere; a miss on such a run lands in the ledger.
- GitHub Action `comment: true`: a blast-radius comment on the pull request with each hit test's shortest chain, uncertain tests with their reason, and in a full run the time skipping would have saved. Only the token's own comment is updated. New outputs: `full`, `missed`, `saved-minutes`, `recall`, `comment-url`.
- Shadow comparison reports `durations` (suite time in all and in the selected tests) from Jest, Vitest and Playwright JSON.
- The coverage Action's comment, CLI and workflow-command helpers moved to `action/github.mjs`, shared by both Actions.
- Selection Bench (`pnpm bench`): a corpus of tiny repositories, each with a change and the entries it must (and must not) select, replayed against the built binary in CI. A missed must-hit fails the run; known misses are marked and report when they start passing. Seeded with 45 cases, 17 of them from the 2026-12-09 audit's silent misses, all passing. See the Selection Bench guide; `bench/oss.md` describes replaying real commits.
- Shadow comparison accepts Jest suites reported as `focused` (a suite with `.only` inside) and counts them as run, instead of failing with "Incomplete suite in runner JSON".
- `affected tests` picks the runner the `test` script in `package.json` calls before looking at dependencies, so a Jest project that also lists Vitest no longer fails with "cannot find vitest".
- `--shadow-out` combines with a command after `--`: it saves the selection and runs the command on everything, so a shadow run is one step.
- `affected coverage` accepts `-b` for `--base`, like `affected` itself.
- Globs in entry paths expand in the API and in `affected.config` (both CLIs), as they already did in `--entry`. A path that exists is still literal, so `app/[id]/page.tsx` stays itself.
- Fixed changes the graph missed without a diagnostic:
  - A workspace package imported before `install`, or whose `main`/`exports` point at an unbuilt or gitignored `dist/` (`build/`, `lib/`, the package tsconfig's `outDir`), was a leaf even under `--strict`. It is now found from the workspace globs (`pnpm-workspace.yaml`, or `workspaces` in `package.json`) and followed to its source: `exports` targets that are source (a `source` condition, say), output mapped back through the tsconfig's `outDir` → `rootDir`, or `src/index.*`. When nothing maps it is a diagnostic. A `packageSource` link still overrides it.
  - Workspace packages on the base revision come from that revision's workspace globs and manifests, not from the working tree's `node_modules`, so a package the change adds, removes or renames resolves on both sides.
  - A wildcard-free tsconfig `include` entry with a dot in its last segment (`src/lib.v2`, or `.` in a directory named `my.app`) included nothing; it now matches a file or a directory of that name.
  - `${configDir}` in an extended tsconfig's `files`, `include`, `exclude` and `outDir` is the directory of the config being built.
  - A tsconfig `extends` naming a package subpath through its `exports` (`"@acme/tsconfig/base"`) or a `#` import is followed.
  - An import of a package no `package.json` declares but the install hoisted (`node_modules/debug` pulled in by another dependency) is reached by lockfile changes to that package, through a `package.json#hoisted:<name>` node.
  - `.tsx`/`.jsx` files depend on the automatic JSX runtime (`jsx: react-jsx`/`react-jsxdev`, `jsxImportSource`, or a `@jsxImportSource` pragma), so a `react` bump reaches components that never import React.
  - `createRequire(import.meta.url)` and the functions it returns, `module.require()`, `import.meta.resolve()` and `new URL('lib/c.ts', import.meta.url)` are edges; computed forms become globs and anything else a diagnostic.
  - `import.meta.glob` follows root-relative patterns (`/src/pages/*.ts`, from the nearest tsconfig's directory) and the `base` option; alias and computed patterns are diagnostics instead of nothing.
  - The computed part of a template-literal or concatenated `import()`/`require()` matches across directories, as in a webpack context, so `` import(`./pages/${p}.ts`) `` reaches `pages/a/b.ts`.
  - Vue `<script src="./a.ts">` is followed, and a `generic="T extends Record<string, number>"` attribute no longer cuts the script short. `<script lang="jsx">` parses as JSX.
  - Every target of a package `exports`/`imports` entry is an edge, whichever condition (`browser`, `development`, …) selects it; only the module kind and `types` the importer rules out are skipped.
  - git paths that are not UTF-8 are kept on Unix instead of dropped; elsewhere they fail the analysis.
  - A glob whose directory lies outside the repository, or that is invalid, is a diagnostic instead of nothing.
- GitHub Action: `run` and `args` split into words like a shell, without running one: quotes and backslashes group words, newlines separate them, and nothing is expanded. Before, quotes reached the CLI as literal characters and every line after the first was dropped.
- GitHub Action: a `base` branch name, or `AFFECTED_BASE`, is fetched into `origin/<branch>` on a shallow checkout and passed on as `origin/<branch>`, so `base: main` works. A push that creates a branch compares with the default branch instead of the `origin/HEAD` that actions/checkout never creates.
- `--format paths|vitest|jest|playwright` select entries with incomplete analysis by default, as a command after `--` does; `--no-strict` opts out.
- `-z`/`--null` ends each item of `names`, `paths` and the runner formats with NUL, for `xargs -0` and paths with spaces. The test-selection guide's `$(…)` recipe, which split such paths, now uses it.
- `{files}`, `--format paths` and the `files` output hold every root of a hit entry, not only the first; `affected tests` still passes only the test file. An argument such as `--include={files}` repeats once per file.
- On Windows a command after `--` starts without a shell: `.cmd` shims such as `pnpm` run through cmd.exe with every argument quoted, so arguments are no longer split or interpreted.
- A failed analysis under a command still writes `$GITHUB_OUTPUT` (`any=true`, every entry). With `tests`, a runner that cannot list its test files runs the command on the full suite instead of exiting 2.
- `--types` overrides `types: false` in the config; the Node CLI prints its version with `-V`; `affected … --` without a command is an error; a missing `$GITHUB_OUTPUT` or `$GITHUB_STEP_SUMMARY` fails with one line before anything is printed.
- The standalone binary gains `--format`, `-z`, `--no-strict`, `--no-config`, `--github-summary` and a command after `--`. `affected tests` and `affected.config.ts` say they need the Node CLI.
- `affected coverage` applies `--include` and `--exclude` to files a report names that are not on disk, by their repository path when they have one, else as written.
- `affected coverage` places a file at the top of the repository named by a report from another checkout (`/home/runner/work/r/r/index.js`): the report's other files give that checkout's root away.
- `affected coverage` counts a file as stale after a checkout or pull of older code, using the reflog to find the commit the report was written at. Without a reflog entry from before the report, a file modified since is stale.
- `affected coverage` no longer allocates a per-line table as long as the last line a report names for a file that is not on disk; `DA:3000000000` used to take gigabytes.
- `affected coverage` reads indexed source maps (`sections`) instead of measuring the bundle they describe.
- `affected coverage` shows percentages rounded down to one decimal, so 99.96% no longer reads "100.0%" next to "under the minimum 100%".
- Coverage Action: annotation paths and command messages are escaped; line links encode `#` and `?` in file names; only a comment the token's own identity wrote is updated, and a `key` can no longer break the marker; links use the commit the diff was taken at (the merge commit on a pull request); a failed test command shows next to an unmet minimum, and the step exits with the command's code; a comment too long for GitHub lists fewer files with a count of the rest instead of being cut mid-table.
- Coverage Action: on Windows the CLI starts without a shell, like a command after `--`, so `selection-args` and paths are no longer split or interpreted by cmd.exe.
- Discover project-qualified Playwright specs and their setup dependencies, and execute the selection with `--test-list {test-list}`.
- Runtime diffs narrow side-effect-free leaf changes through named and star re-exports on both revisions.
- Playwright end-to-end specs are selected by any change to the app under test (`tests.app`; by default any changed file outside the test directories), since they load it through the browser and import graph alone reported them unaffected. Component-testing configs select through imports, with the template's `index.*` as a root and `index.html` as a global.
- `@enekos/affected/playwright` exports `observe(test)`, a fixture that records the files each test's pages load (Chromium coverage through source maps, plus same-origin responses). `affected observations <dir>` merges the records with each file's blob, and `affected tests --observed <file>` narrows an app change to the specs that loaded it. Unobserved, new or since-changed files still select every spec.
- `--compare-shadow` reads Playwright's JSON reporter for plans written by Playwright discovery, matching by project and file and listing flaky specs apart.
- `--order` runs the hit tests first and the rest in a second run of the same command, so nothing is skipped and failures in the selection surface sooner; with `--format paths|names` it prints hits first, closest chain first.
- `--format playwright` anchors each filter at a path separator, so `a.spec.ts` no longer also runs `xa.spec.ts`, and warns that glob entries have no app under test.

## [0.5.0] - 2026-12-03

- Stacked pull requests. Outside CI, `--base auto` compares a `gh stack` layer with the layer below it, not the trunk, so it selects what that layer's pull request changes. With any base, a file counts as changed only when it still differs from the base's tip: once a lower layer is squash-merged and the pull request retargets the trunk, the lower layer's files no longer count. Only files a merge would change are counted.
- On Windows, a file deleted from the working tree reads as missing again; a removed standalone npm lockfile no longer selects every entry.
- Adding or removing a standalone npm v2/v3 lockfile in a subdirectory selects entries that reach that directory on either side of the diff.
- `affected coverage` counts runtime re-exports as executable lines and preserves separate LCOV function counts for same-named functions declared on different lines.

## [0.4.0] - 2026-12-02

- `affected coverage` measures line, function and branch coverage from raw V8 output, Istanbul JSON or lcov, or from a command it runs (`affected coverage -- node --test`). `--base` reports coverage of the changed lines, with files no test loaded counted as uncovered; `--min-lines`, `--min-functions`, `--min-branches` and `--min-diff` gate on it. Bundled code maps back through source maps, counts recorded against an older version of a file are withdrawn, and `--format json|lcov|github|markdown` and `--lcov-out` write it out. Under Vitest and Jest, which hide the code they run from Node, the report the runner wrote is read instead. `coverage()` in the API.
- GitHub Action `enekos/affected/coverage@v0` keeps one pull request comment up to date with the coverage of the changed lines, totals against minimums, and the blast radius: tests reached, per changed file, with links to changed lines no test ran, why each test was reached and the impact diagram. It runs a test command or reads reports from other jobs (sharded runs), writes the job summary, annotates uncovered changed lines, and fails on a failed command or an unmet minimum after commenting.
- `affected coverage <dir>` reads the reports in the directories below a named directory that has none of its own, such as downloaded artifacts with one folder per job.
- Pull requests report new Semgrep Rust findings in GitHub Actions. Changes to the scan workflow and pushes to `main` run a full scan.

## [0.3.0] - 2026-11-29

- `links` declare dependencies no import shows: by path (`{ from, to }`, with `<name>` captures and case rewrites such as `<name|snake>`), by module specifier (`{ import, to }`, which also resolves a module that only exists after a build) or by file contents (`{ from, match, to }`). Links are graph edges on both revisions; `why` reports reason `link`. Presets `links.snapshots()` and `links.packageSource()`.
- `repos` names other checkouts, and a link target `'<repo>:<glob>'` sees their changed files, so a change in one repository selects the entries of another that import its client package.
- Both CLIs support `--graph mermaid` for a bounded PR impact diagram with revision-labelled chains, strict fallbacks and unmatched changes.
- A tsconfig that extends a file a build generates (`.svelte-kit/tsconfig.json`, `.nuxt/tsconfig.json`) no longer stops relative imports from resolving for file entries: its directory resolves without it and reports the missing config as a diagnostic. As an entry it fails with an error that names the missing file instead of `entry not found`.
- The links guide has recipes for protobuf-es, codegen configs, file-based routing, auto-imported components, GraphQL `#import`, template partials, translations and unbuilt workspace packages.

## [0.2.0] - 2026-11-27

- `affected tests` asks Vitest (3+) or Jest which test files and setup files it would run, and makes one entry per test file. Setup files are extra roots of each entry; runner configs are globals.
- A command after `--` runs with the selection: `{files}` and `{names}` expand to it, an empty selection skips it, and a failed analysis runs it on everything. Strict selection is the default with `tests` and with a command.
- `--format paths|vitest|jest|playwright` prints the hit files, or runner arguments that run exactly them or nothing. `--json` and `--names` remain as short forms.
- Glob entries: `-e 'src/**/*.test.ts'` makes one entry per file git does not ignore; globs also expand inside `-e name=…`. `globEntries()` and `expandGlobs()` in the API.
- `affected.config.{ts,mts,js,mjs,json}` holds entries, globals, base, strict, types and test discovery; `defineConfig` keeps entry names typed. Flags replace same-named entries and add to globals.
- GitHub Action `enekos/affected@v0`: fetches the base and deepens shallow checkouts, runs a command on the selection, sets outputs and writes a job summary. Releases move the `v0` tag.
- `--github-output` also writes `files`, `matrix`, `count` and `total`; `--github-summary` writes a Markdown table of hits and chains.
- `--base` defaults to `auto` when `--changed` is not given.

- Added per-entry uncertainty diagnostics, opt-in strict selection, traced dependency edges with a Node File Trace adapter, and shadow comparison against full Vitest or Jest JSON results.
- npm v2/v3 lockfile changes select transitive consumers. Missing or unsupported lockfile information selects all entries.
- pnpm v6/v9 and Yarn Berry lockfile changes select transitive consumers, following pnpm peer-suffixed snapshots and Yarn peer dependencies. Yarn classic and Bun lockfiles, unknown versions, and settings, override or patch changes still select all entries.
- Fixed runtime and declaration export conditions, dynamic import comments, file-entry tsconfig inputs, config parent precedence, tracked symlinks, committed snapshots, module-relative CLI paths and Vite glob exclusions.
- CLI option errors exit 2. CI examples propagate analysis errors.
- Standalone `affected` binary (Rust crate `affected-ts`) for CI without Node: static Linux musl, macOS and Windows builds on each GitHub release with sha256 files, `cargo binstall` metadata and a Homebrew formula template. Same flags and output as the Node CLI except shadow mode; reads `affected.config.json` and adds `--version`.

## [0.1.0] - 2026-11-26

First release. Published to npm only: its tag's Release workflow failed before npm publishing moved to
`scripts/publish.sh`, so it has no GitHub release or binaries.

### Added

- `affected()` / `affectedAsync()` and the `affected` CLI: which named entries (a tsconfig or source
  files) a git diff reaches, with the shortest import chain.
- Import graphs on both sides of the diff; the fork point is read from git objects without a checkout.
- Edges: static and dynamic imports, `require`, `import = require`, `import()` types, triple-slash
  references, `require.resolve`, `jest`/`vi` mocks, `import.meta.glob`, `require.context`, template-literal
  imports as globs, `new URL(…, import.meta.url)` and `join(__dirname, …)` assets, `.vue`/`.svelte`/`.astro`
  scripts.
- tsconfig `paths`, `baseUrl`, `customConditions`, relative and package `extends`, `references`.
- `package.json` dependency nodes: a version bump hits only the files importing that package.
- `globals` and per-entry `inputs`; `base: 'auto'` for GitHub, GitLab, Buildkite, Bitbucket and Azure.
- CLI `--json`, `--names`, `--github-output`, `--exit-code`, stdin changed lists.
- Prebuilt binaries for macOS (arm64, x64), Linux (x64, arm64; glibc and musl) and Windows x64.

[Unreleased]: https://github.com/enekos/affected/compare/v0.7.1...HEAD
[0.7.1]: https://github.com/enekos/affected/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/enekos/affected/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/enekos/affected/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/enekos/affected/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/enekos/affected/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/enekos/affected/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/enekos/affected/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/enekos/affected/tree/v0.1.0
