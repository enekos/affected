---
title: CLI
parent: Reference
nav_order: 2
---

# CLI

```
affected [options]                         which entries does the diff reach?
affected tests [options]                   which test files? Vitest, Jest or Playwright lists them
affected observations <dir> [--out <file>]  merge what the @enekos/affected/playwright fixture recorded
affected [tests] [options] -- <command…>   run <command> with the selection
affected coverage [reports…] [options] [-- <command…>]   measure coverage; see below
affected mcp [--cwd <dir>] [--config <file> | --no-config]   MCP server on stdio; see the agents guide
```

After `--`, `{files}` expands to every root of each hit entry (only the test file with `tests`) and
`{names}` to the hit names; without either, the files go last. An argument that holds a placeholder
among other text, such as `--include={files}`, repeats once per item. An empty selection skips the
command and exits 0. When every entry is hit, `tests` runs the command without file arguments. When the
analysis fails, or with `tests` the runner cannot list its test files, the command runs on everything
and `--github-output` still writes outputs, with `any=true`. Its exit code becomes affected's. The
command starts without a shell, on Windows too: `pnpm` finds `pnpm.cmd`, and its arguments are quoted
for cmd.exe.

| Flag | |
|---|---|
| `-e, --entry <name>=<paths>` | An entry; repeat for several. Comma-separate several files; globs expand. |
| `-e, --entry <glob>` | One entry per matching file, named by its path. Matches files git does not ignore. |
| `--runner vitest\|jest\|playwright` | With `tests`: the runner to ask. Defaults to the one the `test` script in `package.json` calls, else the one it depends on (Vitest when it lists both, Playwright when it lists neither). |
| `--runner-config <file>` | With `tests`: the runner's config file. |
| `-b, --base <ref>` | Compare against the fork point of `<ref>`. Defaults to `auto`, the CI target branch, unless `--changed` is given. |
| `-c, --changed <file>` | A changed file; repeat, or `-` to read lines from stdin. |
| `--committed` | With `--base`, ignore uncommitted and untracked files. |
| `--no-types` / `--types` | Do not follow `import type`, or do although the config says `types: false`. The last one wins. |
| `-g, --global <glob>` | A changed file matching `<glob>` hits every entry. |
| `-i, --input <name>=<glob>` | A changed file matching `<glob>` hits entry `<name>`. |
| `--strict` / `--no-strict` | Select entries with unresolved dependencies on a nonempty diff. On by default with `tests`, with a command and with `--format paths\|vitest\|jest\|playwright`, so what runs is what a command would run. `--no-strict` turns it off. |
| `--config <file>` | Read entries, globals and defaults. Defaults to `affected.config.{ts,mts,js,mjs,json}` in the working directory (JSON only in the standalone binary). |
| `--no-config` | Ignore the config file. |
| `--observed <file>` | With Playwright end-to-end discovery: narrow an app change to the specs that loaded the changed file in an observed full run. Unobserved or since-changed files still select every spec. |
| `--trace <file>` | Load a JSON array of dependency edges with `from`, `to` and optional `revision` (`head` or `base`). Paths are relative to the working directory. |
| `--shadow-out <file>` | Save the proposed test selection. Use the test file as the first root of each entry. With a command after `--`, run it on everything: a shadow run. |
| `--compare-shadow <plan> --results <runner.json>` | Compare against a full Vitest, Jest or Playwright (`--reporter=json`) JSON report. A plan from Playwright discovery matches by project and file and lists flaky specs separately. Exit 1 for missed failures or missing candidate results, 2 for invalid input, and 0 for agreement. |
| `-f, --format <format>` | `text`, `json`, `names`, `paths` (every root of each hit entry; the test file with `tests`), or `vitest`, `jest`, `playwright`: runner arguments, one per line, that run exactly the hit files or nothing. |
| `-z, --null` | With `names`, `paths` or a runner format, and with `--order`: end each item with NUL, not a newline, for `xargs -0` and paths with spaces. |
| `--json`, `--names` | Short for `--format json` and `--format names`. |
| `--github-output` | Append `affected` (JSON array of hit names), `any`, `files` (as `{files}`), `matrix` (`{"entry": [...]}`), `count` and `total` to `$GITHUB_OUTPUT`. An unset `$GITHUB_OUTPUT` fails before anything is printed. |
| `--github-summary` | Append a Markdown table of hits and their chains to `$GITHUB_STEP_SUMMARY`. |
| `--exit-code` | Exit `0` when an entry is hit, `1` when none is. |
| `--graph mermaid\|dot\|json` | `mermaid`: a fenced PR impact diagram (also appended with `--github-summary`). `dot`: every entry's whole import graph for Graphviz, changed files filled red, base-only edges dashed, head-only edges bold. `json`: the same graph as nodes and edges ([schema](#graph-json)). Not with another format, `--explain` or a command. |
| `--explain <name>` | Every import chain from entry `<name>` to the changed files it reaches, shortest first, on both sides of the diff. Text, or JSON with `--json` ([schema](#explain-json)). Not with a list format or a command. |
| `--explain-limit <n>` | With `--explain`: at most `<n>` chains per changed file and side (default 20). |
| `--order` | With a command: run the hit entries first, then the rest in a second run of the same command, and exit with the first failure. Nothing is skipped. With `--format paths\|names`: hit entries first, closest chain first, then the rest (NUL-terminated with `-z`). |
| `-h, --help` | Help. |
| `-V, --version` | Version. |

Errors always exit `2`.

## Explain JSON

`--explain <name> --json` prints one object; both CLIs print it byte for byte the same:

```json
{
  "entry": "app",
  "chains": [
    { "side": "head", "files": ["src/main.ts", "src/a.ts", "src/util.ts"] },
    { "side": "base", "files": ["src/main.ts", "src/old.ts", "src/util.ts"] }
  ],
  "truncated": false
}
```

- `files` runs from an entry root to a changed file; `chains` is sorted shortest first.
- `side` is `head` (the working tree) or `base` (the fork point). A chain on both sides is listed once,
  as `head`, so a `base` chain goes through an import the change removed.
- Simple paths grow combinatorially, so each changed file gets at most `--explain-limit` chains per side.
  `truncated` is `true` when some changed file has more, or the search hit its work bound.
- Changes that hit through `--input`, `--global` or a lockfile have no import chain; the entry's
  `reason` in `--json` says which. Chains follow file edges (imports, links, traces); the runtime
  re-export filtering of `--no-types` may leave an entry unaffected that still has chains.

## Graph JSON

`--graph json` prints the graph of every entry, merged by path:

```json
{
  "entries": [{ "name": "app", "roots": ["src/main.ts"] }],
  "nodes": [{ "path": "src/main.ts", "kind": "entry", "changed": false }],
  "edges": [{ "from": "src/main.ts", "to": "src/a.ts", "kind": "import", "side": "both" }]
}
```

Node `kind` is `entry` (a root), `file`, or `dependency` (a package a `package.json` declares, as
`<dir>/package.json#<name>`). Edge `kind` is `import`, `link` or `trace`; `side` is `head`, `base` or
`both`. Nodes are sorted by path, edges by `from`, `to`, `kind`.

## `affected coverage`

Reads raw V8 output, Istanbul JSON or lcov, or runs a command and measures what Node recorded.
See the [coverage guide](../guides/coverage.html).

| Flag | |
|---|---|
| `[reports…]` | Report files and directories. Default: the directory `NODE_V8_COVERAGE` names, then coverage directories at and below the working directory. |
| `-- <command…>` | Run the command with `NODE_V8_COVERAGE` set and measure it. Its output goes to stderr and its exit code is kept. When Node recorded nothing that fits the files (Vitest, Jest), the reports the command wrote are read. Not with named reports. |
| `-b, --base <ref\|auto\|none>` | Also report the lines changed since the fork from `<ref>`. Default `auto`. |
| `--committed` | Compare the base with `HEAD`, not the working tree. |
| `--include <glob>`, `--exclude <glob>` | Narrow the files measured; repeatable. |
| `--all` | Count source files no test loaded as uncovered. |
| `--allow-stale` | Place counts on files that changed after they were recorded. |
| `--files` | List every file, not only the summary. |
| `--format <format>` | `text`, `json`, `lcov`, `github` (annotations) or `markdown`. `--json` is short for `--format json`. |
| `--lcov-out <file>` | Also write an lcov tracefile. |
| `--github-summary` | Also append the Markdown report to `$GITHUB_STEP_SUMMARY`. |
| `--min-lines`, `--min-functions`, `--min-branches`, `--min-diff <percent>` | Exit 1 under the minimum. `--min-diff` applies to changed lines. |
| `--cwd <dir>` | Run as if started in `<dir>`. |

## Config file

`affected.config.json` (or `.ts`, `.mts`, `.js`, `.mjs` for the Node CLI) holds what CI and local
runs share. In TypeScript, `defineConfig` keeps entry names typed:

```ts
import { defineConfig } from '@enekos/affected'
export default defineConfig({ entries: { api: 'apps/api/tsconfig.json' }, globals: ['.github/workflows/test.yml'] })
```

A `tests` key (`{ "runner": "jest", "config": "jest.ci.config.js" }`) configures `affected tests`.
`links` and `repos` declare [dependencies no import shows](../guides/links.html), such as generated code
and its schema or a client package and the repository it is built from. They are config only.

```json
{
  "entries": {
    "api": "apps/api/tsconfig.json",
    "web": ["src/main.ts", "src/worker.ts"],
    "prompts": { "from": "packages/prompts/tsconfig.json", "inputs": ["packages/prompts/**/*.md"] }
  },
  "globals": [".github/workflows/test.yml"],
  "base": "auto",
  "strict": true
}
```

Every key is optional; `types: false` matches `--no-types`. Paths are relative to the working
directory. Flags win: `--entry` replaces a config entry of the same name (its inputs too) or adds one,
`--input` and `--global` add to the config's, and `--base`, `--strict` and `--no-types` override it.
Unknown keys are errors.

## Examples

```sh
# Human-readable
npx affected -e jobs=packages/jobs/tsconfig.json -e web=src/main.ts -b origin/main
# jobs  ← server/jobs/limits.ts  via packages/jobs/index.ts → packages/jobs/build.ts
# web  unaffected

# Gate a step
status=0
npx affected --strict -e jobs=packages/jobs/tsconfig.json -b auto --exit-code || status=$?
case "$status" in
  0) pnpm eval ;;
  1) : ;;
  *) exit "$status" ;;
esac

# Changed files from anywhere (Bash)
set -o pipefail
git diff --name-only HEAD~3 | npx affected -e jobs=packages/jobs/tsconfig.json -c -

# Feed another tool
npx affected -e a=apps/a/tsconfig.json -e b=apps/b/tsconfig.json -b auto --names | xargs -I{} pnpm --filter {} build

# Paths with spaces
npx affected -e 'test/**/*.test.ts' -b auto -f paths -z | xargs -0 node --test
```

## Install without Node

The standalone `affected` binary has the same flags, output and exit codes as `npx affected`, commands
after `--` included, except for what needs Node: `affected tests` (it asks Vitest or Jest), `--runner`,
`--runner-config`, `--shadow-out`, `--compare-shadow`, and config files other than
`affected.config.json` (it says so when it finds only `affected.config.ts` or `.js`). Use it on Bun, Deno
or CI images without Node, with glob entries in place of `tests`:
`affected -e 'src/**/*.test.ts' -b auto -- bun test {files}`.

Each [GitHub release](https://github.com/enekos/affected/releases) has `affected-<target>.tar.gz`
(`.zip` on Windows) with a `.sha256` next to it, for `x86_64-unknown-linux-musl` and
`aarch64-unknown-linux-musl` (static, any Linux), `aarch64-apple-darwin`, `x86_64-apple-darwin` and
`x86_64-pc-windows-msvc`.

```sh
# Linux x64, any distribution
version=0.6.0
curl -fsSLO "https://github.com/enekos/affected/releases/download/v$version/affected-x86_64-unknown-linux-musl.tar.gz"
curl -fsSL "https://github.com/enekos/affected/releases/download/v$version/affected-x86_64-unknown-linux-musl.tar.gz.sha256" | sha256sum -c
tar -xzf affected-x86_64-unknown-linux-musl.tar.gz affected && sudo mv affected /usr/local/bin/

# With cargo-binstall: downloads the release binary
cargo binstall --git https://github.com/enekos/affected affected-ts

# From source (Rust 1.98+)
cargo install --locked --git https://github.com/enekos/affected affected-ts
```
