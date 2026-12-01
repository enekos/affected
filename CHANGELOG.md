# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0, minor versions may break the API.

## [Unreleased]

- Pull requests report new Semgrep Rust findings in GitHub Actions. Changes to the scan workflow and pushes to `main` run a full scan.

## [0.3.0] - 2026-11-29

- `links` declare dependencies no import shows: by path (`{ from, to }`, with `<name>` captures and case rewrites such as `<name|snake>`), by module specifier (`{ import, to }`, which also resolves a module that only exists after a build) or by file contents (`{ from, match, to }`). Links are graph edges on both revisions; `why` reports reason `link`. Presets `links.snapshots()` and `links.packageSource()`.
- `repos` names other checkouts, and a link target `'<repo>:<glob>'` sees their changed files, so a change in one repository selects the entries of another that import its client package.
- Both CLIs support `--graph mermaid` for a bounded PR impact diagram with revision-labelled chains, strict fallbacks and unmatched changes.
- A tsconfig that extends a file a build generates (`.svelte-kit/tsconfig.json`, `.nuxt/tsconfig.json`) no longer stops relative imports from resolving for file entries: its directory resolves without it and reports the missing config as a diagnostic. As an entry it fails with an error that names the missing file instead of `entry not found`.
- The links guide has recipes for protobuf-es, codegen configs, file-based routing, auto-imported components, GraphQL `#import`, template partials, translations and unbuilt workspace packages.

- Discover project-qualified Playwright specs and their setup dependencies, and execute the selection with `--test-list {test-list}`.
- Runtime diffs narrow side-effect-free leaf changes through named and star re-exports on both revisions.
- Playwright end-to-end specs are selected by any change to the app under test (`tests.app`; by default any changed file outside the test directories), since they load it through the browser and import graph alone reported them unaffected. Component-testing configs select through imports, with the template's `index.*` as a root and `index.html` as a global.
- `@enekos/affected/playwright` exports `observe(test)`, a fixture that records the files each test's pages load (Chromium coverage through source maps, plus same-origin responses). `affected observations <dir>` merges the records with each file's blob, and `affected tests --observed <file>` narrows an app change to the specs that loaded it. Unobserved, new or since-changed files still select every spec.
- `--compare-shadow` reads Playwright's JSON reporter for plans written by Playwright discovery, matching by project and file and listing flaky specs apart.
- `--order` runs the hit tests first and the rest in a second run of the same command, so nothing is skipped and failures in the selection surface sooner; with `--format paths|names` it prints hits first, closest chain first.
- `--format playwright` anchors each filter at a path separator, so `a.spec.ts` no longer also runs `xa.spec.ts`, and warns that glob entries have no app under test.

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

First release.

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

[Unreleased]: https://github.com/enekos/affected/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/enekos/affected/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/enekos/affected/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/enekos/affected/releases/tag/v0.1.0
