#!/usr/bin/env node
import { spawnSync } from 'node:child_process'
import { appendFileSync, mkdtempSync, readFileSync, writeFileSync, renameSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { randomUUID } from 'node:crypto'
import { parseArgs } from 'node:util'
import { affected, compareShadow, detectBase, expandGlobs, formatExplanation, isGlob, shadowPlan, type Affected, type EntryInput, type EntryPaths, type TraceEdge } from './index.ts'
import { coverageCli } from './coverage.ts'
import { mcpCli } from './mcp.ts'
import { loadConfig, type AffectedConfig, type Runner } from './config.ts'
import { detectRunner, discoverTests, testEntries } from './tests.ts'
import { APP_ENTRY, selectThroughApp, withApp } from './app.ts'
import { blobsAt, diffBase, mergeObservations, parseObserved } from './observed.ts'
import { FORMATS, LIST_FORMATS, entryPaths, githubOutput, githubOutputEverything, githubSummary, render, renderList, selectedPaths, substitute, type Format, type ListFormat, type Roots } from './select.ts'
import { spawnCommand } from './spawn.ts'

const usage = `Usage:
  affected [options]                  Which entries does the diff reach?
  affected tests [options]            Which test files does it reach? The project’s runner lists them.
  affected observations <dir> [--out <file>]
                                      Merge what the @enekos/affected/playwright fixture recorded
                                      into observed edges for --observed
  affected [tests] [options] -- <command…>
                                      Run <command> with the selection: {files} and {names}
                                      expand to it, and the files go last without either; an
                                      argument such as --x={files} repeats per file. An empty
                                      selection skips the command; a failed analysis, or a
                                      runner that cannot list its tests, runs it on everything.
  affected coverage [reports…] [options] [-- <command…>]
                                      Line, function, branch and changed-line coverage from V8,
                                      Istanbul or lcov reports; \`affected coverage --help\`.
  affected mcp [--cwd <dir>]          Serve the Model Context Protocol on stdio for coding agents;
                                      \`affected mcp --help\`.

Entries:
  --entry, -e <name>=<paths>  Entry to check: a tsconfig.json, or files and globs, comma-separated
  --entry, -e <glob>          One entry per matching file, named by its path; repeat for several
  --config <file>             Read entries and defaults (default: affected.config.{ts,mts,js,mjs,json})
  --no-config                 Ignore affected.config.*
  --runner <vitest|jest|playwright>      With tests: the runner to ask (default: the one the test script runs)
  With Playwright, --names emits project-qualified lines. Use --test-list {test-list} after --.
  --runner-config <file>      With tests: the runner's config file

Diff:
  --base, -b <ref>            Compare against the fork point of <ref> (default: auto, the CI target branch)
  --changed, -c <file>        A changed file; repeat for several, or pass - to read lines from stdin
  --committed                 With --base, ignore uncommitted and untracked files
  --no-types, --types         Do not follow \`import type\`, or do despite the config
  --global, -g <glob>         A changed file matching <glob> hits every entry; repeat for several
  --input, -i <name>=<glob>   A changed file matching <glob> hits entry <name>; repeat for several
  --strict                    Select entries with incomplete analysis (default with tests, commands,
                              and the paths and runner formats)
  --no-strict                 Do not select entries with incomplete analysis
  --trace <file>              Read traced edges [{from,to,revision?}] from JSON
  --observed <file>           With Playwright tests: narrow app changes to the specs that loaded them

Output:
  --graph <format>            mermaid: a fenced PR impact diagram (also included with --github-summary);
                              dot or json: every entry's whole import graph, for Graphviz or other tools
  --explain <name>            Every import chain from entry <name> to the changed files, shortest
                              first, on both sides of the diff (text, or JSON with --json)
  --explain-limit <n>         Chains per changed file and side (default: 20)
  --format, -f <format>       ${FORMATS.join(', ')}.
                              The runner formats print arguments that run exactly the hit test files
  -z, --null                  With a list format: end each item with NUL instead of a newline
  --json, --names             Short for --format json, --format names
  --github-output             Append affected, any, files, matrix, count and total to $GITHUB_OUTPUT
  --github-summary            Append a Markdown table of hits to $GITHUB_STEP_SUMMARY
  --exit-code                 Exit 0 when an entry is hit, 1 when none is
  --shadow-out <file>         Save the proposed test selection for comparison with a full run;
                              with a command after --, run it on everything
  --compare-shadow <file> --results <file>   Compare a plan with full Vitest, Jest or Playwright JSON results
  --order                     With a command: run the hit tests first, then the rest in a second
                              run. Nothing is skipped; failures in the selection surface sooner.
                              With --format paths or names: hit entries first, closest first, then the rest
  --help, -h                  Show this help
  --version, -V               Print the version`

class UsageError extends Error {}

function fail(message: string): never {
  throw new UsageError(message)
}

function pair(spec: string, flag: string): [string, string] {
  const separator = spec.indexOf('=')
  if (separator <= 0) fail(`expected ${flag} <name>=<value>, got "${spec}"`)
  return [spec.slice(0, separator), spec.slice(separator + 1)]
}

function json(file: string): unknown {
  return JSON.parse(readFileSync(file, 'utf8'))
}

function traceEdges(file: string): TraceEdge[] {
  const edges = json(file)
  if (!Array.isArray(edges) || !edges.every(e => e && typeof e.from === 'string' && typeof e.to === 'string' &&
      (e.revision === undefined || e.revision === 'head' || e.revision === 'base'))) {
    throw new Error('Expected trace array of {from, to, revision?}')
  }
  return edges
}

function cliEntries(specs: readonly string[]): Record<string, EntryPaths> {
  const entries: Record<string, EntryPaths> = Object.create(null)
  for (const spec of specs) {
    if (!spec.includes('=') && isGlob(spec)) {
      const files = expandGlobs(spec)
      if (!files.length) fail(`--entry ${spec} matches no files`)
      for (const file of files) entries[file] = file
      continue
    }
    const [name, list] = pair(spec, '--entry')
    const paths = list.split(',').flatMap(path => isGlob(path) ? expandGlobs(path) : [path])
    if (!paths.length) fail(`--entry ${spec} matches no files`)
    entries[name] = paths
  }
  return entries
}

function writeAtomic(file: string, contents: string) {
  const tmp = file + '.' + randomUUID() + '.tmp'
  try {
    writeFileSync(tmp, contents, { flag: 'wx' })
    renameSync(tmp, file)
  } finally {
    rmSync(tmp, { force: true })
  }
}

type GithubFile = 'GITHUB_OUTPUT' | 'GITHUB_STEP_SUMMARY'

/** The file a --github-* flag appends to; checked before the analysis so a report is never half written. */
function githubFile(variable: GithubFile): string {
  const file = process.env[variable]
  if (!file) throw new Error(`--${variable === 'GITHUB_OUTPUT' ? 'github-output' : 'github-summary'} needs $${variable}`)
  return file
}

function append(variable: GithubFile, text: string) {
  appendFileSync(githubFile(variable), text)
}

function spawn(command: readonly string[], testList?: readonly string[]): number {
  const [program, ...args] = command
  if (!program) fail('missing command after --')
  const directory = testList && mkdtempSync(join(tmpdir(), 'affected-run-'))
  try {
    let argv = args
    if (directory && testList) {
      const path = join(directory, 'tests.txt')
      writeFileSync(path, testList.join('\n') + '\n')
      argv = args.map(arg => arg === '{test-list}' ? path : arg)
    }
    // No shell: arguments reach the program as they are, on Windows too.
    const start = spawnCommand(program, argv)
    const child = spawnSync(start.file, start.args, { stdio: 'inherit', windowsVerbatimArguments: start.windowsVerbatimArguments })
    if (child.error) throw child.error
    return child.status ?? 1
  } finally {
    if (directory) rmSync(directory, { recursive: true, force: true })
  }
}

function exec(command: readonly string[], testList?: readonly string[]): never {
  process.exit(spawn(command, testList))
}

/** Hit entries first, the shortest chain first, then the rest in declaration order. */
function ordered(result: Affected): { first: string[]; rest: string[] } {
  const first = result.entries.filter(entry => entry.hit).sort((a, b) => (a.chain.length || Infinity) - (b.chain.length || Infinity)).map(entry => entry.name)
  return { first, rest: result.entries.filter(entry => !entry.hit).map(entry => entry.name) }
}

let suiteResult = (result: Affected) => result

function observations(args: string[]) {
  const { values, positionals } = parseArgs({ args, allowPositionals: true, options: { out: { type: 'string', short: 'o' } } })
  if (positionals.length !== 1) fail('expected affected observations <dir> [--out <file>]')
  const edges = JSON.stringify(mergeObservations(positionals[0] as string)) + '\n'
  if (values.out) writeAtomic(values.out, edges)
  else process.stdout.write(edges)
}

function version(): string {
  const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as { version: string }
  return pkg.version
}

/** Which of two flags came last in `args`; `undefined` when neither appears. */
function lastOf(args: readonly string[], yes: string, no: string): boolean | undefined {
  const at = (flag: string) => args.findLastIndex(arg => arg === flag || arg.startsWith(flag + '='))
  const [y, n] = [at(yes), at(no)]
  return y === -1 && n === -1 ? undefined : y > n
}

async function main(argv: string[]) {
  if (argv[0] === 'coverage') {
    process.exitCode = coverageCli(argv.slice(1), detectBase())
    return
  }
  if (argv[0] === 'observations') return observations(argv.slice(1))
  if (argv[0] === 'mcp') return mcpCli(argv.slice(1))
  const separator = argv.indexOf('--')
  const command = separator === -1 ? undefined : argv.slice(separator + 1)
  const args = separator === -1 ? argv : argv.slice(0, separator)
  const tests = args[0] === 'tests'
  const { values, positionals } = parseArgs({
    args: tests ? args.slice(1) : args,
    allowPositionals: true,
    options: {
      entry: { type: 'string', short: 'e', multiple: true },
      config: { type: 'string' },
      'no-config': { type: 'boolean' },
      runner: { type: 'string' },
      'runner-config': { type: 'string' },
      base: { type: 'string', short: 'b' },
      changed: { type: 'string', short: 'c', multiple: true },
      committed: { type: 'boolean' },
      types: { type: 'boolean' },
      'no-types': { type: 'boolean' },
      strict: { type: 'boolean' },
      'no-strict': { type: 'boolean' },
      trace: { type: 'string' },
      observed: { type: 'string' },
      'shadow-out': { type: 'string' },
      'compare-shadow': { type: 'string' },
      results: { type: 'string' },
      global: { type: 'string', short: 'g', multiple: true },
      input: { type: 'string', short: 'i', multiple: true },
      format: { type: 'string', short: 'f' },
      graph: { type: 'string' },
      explain: { type: 'string' },
      'explain-limit': { type: 'string' },
      json: { type: 'boolean' },
      names: { type: 'boolean' },
      'github-output': { type: 'boolean' },
      'github-summary': { type: 'boolean' },
      'exit-code': { type: 'boolean' },
      null: { type: 'boolean', short: 'z' },
      order: { type: 'boolean' },
      help: { type: 'boolean', short: 'h' },
      version: { type: 'boolean', short: 'V' },
    },
  })

  if (values.help) {
    console.log(usage)
    return
  }
  if (values.version) {
    console.log(`affected ${version()}`)
    return
  }
  if (positionals.length) fail(`unexpected argument "${positionals[0]}"`)
  if (command && !command.length) fail('missing command after --')

  const graph = values.graph
  if (graph !== undefined && graph !== 'mermaid' && graph !== 'dot' && graph !== 'json') fail('expected --graph mermaid, dot or json')
  if (graph && (values.format || values.json || values.names || command || values['compare-shadow'] || values.explain !== undefined)) fail('--graph cannot be combined with other output formats, --explain or a command')
  const explainLimit = values['explain-limit'] === undefined ? undefined : Number(values['explain-limit'])
  if (explainLimit !== undefined && !(Number.isSafeInteger(explainLimit) && explainLimit > 0)) fail(`expected --explain-limit <positive number>, got "${values['explain-limit']}"`)
  if (explainLimit !== undefined && values.explain === undefined) fail('--explain-limit needs --explain <name>')

  if (values['compare-shadow'] || values.results) {
    if (!values['compare-shadow'] || !values.results) fail('--compare-shadow and --results must be used together')
    const report = compareShadow(json(values['compare-shadow']), json(values.results))
    console.log(JSON.stringify(report, null, 2))
    if (report.missed.length || report.missingResults.length) process.exitCode = 1
    return
  }
  if (values['shadow-out'] && (values['exit-code'] || values['github-output'])) fail('--shadow-out cannot gate a full run')
  if (command && (values['exit-code'] || values.format || values.json || values.names || values.null)) fail('a command after -- cannot be combined with output flags')
  if (values.order && !command && !['paths', 'names'].includes(values.format ?? (values.names ? 'names' : ''))) fail('--order needs a command after --, or --format paths or names')
  if (values.order && values['shadow-out']) fail('--order runs everything; use --shadow-out with the full run instead')

  const format = (values.format ?? (values.json ? 'json' : values.names ? 'names' : 'text')) as Format
  if (!FORMATS.includes(format)) fail(`unknown --format "${values.format}"`)
  const list = (LIST_FORMATS as readonly string[]).includes(format)
  if (values.explain !== undefined && (command || list || values.order || values['shadow-out'])) fail('--explain prints text or JSON and cannot be combined with a command')
  if (values.null && (!list || values.graph)) fail(`-z needs a list format: ${LIST_FORMATS.join(', ')}`)
  if (values['github-output']) githubFile('GITHUB_OUTPUT')
  if (values['github-summary']) githubFile('GITHUB_STEP_SUMMARY')
  const runner = values.runner
  if (runner !== undefined && runner !== 'vitest' && runner !== 'jest' && runner !== 'playwright') fail(`unknown --runner "${runner}"`)

  const config: AffectedConfig = values['no-config'] ? {} : (await loadConfig(process.cwd(), values.config))?.config ?? {}

  const changed = values.changed?.flatMap(file =>
    file === '-' ? readFileSync(0, 'utf8').split(/\r?\n/).filter(Boolean) : [file],
  )
  const base = values.base ?? config.base ?? (changed ? undefined : 'auto')
  let entries: Record<string, EntryInput>
  const globals = [...(config.globals ?? []), ...(values.global ?? [])]
  // An `affected tests` entry is its test file plus setup files; only the test file is passed on.
  const roots: Roots = tests ? 'first' : 'all'
  let suite: Awaited<ReturnType<typeof discoverTests>> | undefined
  if (tests) {
    if (values.entry) fail('tests finds its own entries; drop --entry')
    const chosen: Runner = runner ?? config.tests?.runner ?? detectRunner()
    const runnerConfig = values['runner-config'] ?? config.tests?.config
    try {
      suite = await discoverTests({
        runner: chosen, ...(runnerConfig && { config: runnerConfig }),
        ...(base && { base: base === 'auto' ? detectBase() : base }),
        ...(changed && { changed }), uncommitted: !values.committed,
      })
    } catch (error) {
      if (!command) throw error
      // Without a test list nothing can be selected; the runner alone runs its whole suite.
      const listArg = command.indexOf('{test-list}')
      if (listArg >= 0 && command[listArg - 1] !== '--test-list') throw error
      const full = listArg < 0 ? command : [...command.slice(0, listArg - 1), ...command.slice(listArg + 1)]
      console.error(`affected: ${error instanceof Error ? error.message : String(error)}\naffected: running everything`)
      if (values['github-output']) append('GITHUB_OUTPUT', githubOutputEverything({}))
      exec(substitute(full, undefined, undefined))
    }
    entries = withApp(testEntries(suite), suite, config.tests?.app)
    globals.push(...suite.globals)
  } else {
    // A flag entry replaces the config entry of the same name; config and binary CLI agree on this.
    entries = { ...config.entries, ...(values.entry && cliEntries(values.entry)) }
  }
  if (!Object.keys(entries).length) fail('pass at least one --entry, or add entries to affected.config')
  if (values.explain !== undefined && !(values.explain in entries)) fail(`--explain names unknown entry "${values.explain}"`)

  if (values.observed && !suite?.e2e) fail('--observed needs Playwright end-to-end discovery: affected tests --runner playwright')
  if (suite) {
    const discovered = suite
    const observed = values.observed ? parseObserved(json(values.observed)) : undefined
    suiteResult = result => selectThroughApp(result, discovered, observed ? {
      observed, baseBlobs: blobsAt(diffBase(base === 'auto' ? detectBase() : base), result.changed),
    } : {})
  }
  const wantsList = command?.includes('{test-list}')
  if (wantsList && (suite?.runner !== 'playwright' || command?.some(arg => arg === '{files}' || arg === '{names}'))) {
    fail('{test-list} requires Playwright discovery and cannot be mixed with {files} or {names}')
  }
  const inputs: Record<string, string[]> = Object.create(null)
  for (const spec of values.input ?? []) {
    const [name, glob] = pair(spec, '--input')
    if (!(name in entries)) fail(`--input names unknown entry "${name}"`)
    ;(inputs[name] ??= []).push(glob)
  }
  for (const [name, globs] of Object.entries(inputs)) {
    const input = entries[name] as EntryInput
    entries[name] = typeof input === 'object' && 'from' in input
      ? { from: input.from, inputs: [...(input.inputs ?? []), ...globs] }
      : { from: input, inputs: globs }
  }

  // Every entry a run can name; the app under test is only a way to reach the specs.
  const specs = Object.fromEntries(Object.entries(entries).filter(([name]) => name !== APP_ENTRY))
  // Test runners run everything without file arguments; other commands get every entry.
  const everything = (cmd: readonly string[]) => tests
    ? substitute(cmd, undefined, undefined)
    : substitute(cmd, entryPaths(Object.keys(entries), entries, roots), Object.keys(entries))

  // A selection that runs something includes what the analysis could not rule out.
  const runs = tests || Boolean(command) || (list && format !== 'names')
  const strict = values['no-strict'] ? false : Boolean(values.strict || config.strict || runs)
  // Playwright specs reach the app through the browser, so type-only imports add nothing by default.
  const types = lastOf(args, '--types', '--no-types') ?? config.types ?? (suite?.runner !== 'playwright')

  let result: Affected
  try {
    result = suiteResult(affected({
      entries,
      ...(base && { base }),
      ...(changed && { changed }),
      ...(globals.length && { globals }),
      ...(config.links && { links: config.links }),
      ...(config.repos && { repos: config.repos }),
      uncommitted: !values.committed,
      types,
      ...(graph && { graph }),
      ...(values.explain !== undefined && { explain: [values.explain] }),
      ...(explainLimit !== undefined && { explainLimit }),
      ...(strict && { strict: true }),
      ...(values.trace && { trace: traceEdges(values.trace) }),
    }))
  } catch (error) {
    if (!command) throw error
    console.error(`affected: ${error instanceof Error ? error.message : String(error)}\naffected: running everything`)
    if (values['github-output']) append('GITHUB_OUTPUT', githubOutputEverything(specs, roots))
    if (wantsList) exec(command, Object.keys(specs))
    exec(everything(command))
  }

  if (values['shadow-out']) writeAtomic(values['shadow-out'], JSON.stringify(shadowPlan(result, entries, process.cwd(), suite ? { runner: suite.runner } : {})) + '\n')
  if (values['github-output']) append('GITHUB_OUTPUT', githubOutput(result, entries, roots))
  if (values['github-summary']) append('GITHUB_STEP_SUMMARY', githubSummary(result, base === 'auto' ? detectBase() : base))

  if (values['github-summary'] && result.mermaid) append('GITHUB_STEP_SUMMARY', '\n' + result.mermaid + '\n')

  if (command && values['shadow-out']) {
    console.error(`affected: ${result.hit.length} of ${result.entries.length} entries affected; shadow run, running everything`)
    if (wantsList) exec(command, Object.keys(specs))
    exec(everything(command))
  }

  if (command && values.order) {
    const { first, rest } = ordered(result)
    if (!first.length || !rest.length) {
      console.error(`affected: ${first.length} of ${result.entries.length} entries affected; running everything once`)
      exec(wantsList ? command : everything(command), wantsList ? Object.keys(specs) : undefined)
    }
    console.error(`affected: running the ${first.length} affected first, then the other ${rest.length}`)
    const status = wantsList ? spawn(command, first) : spawn(substitute(command, entryPaths(first, entries, roots), first))
    const after = wantsList ? spawn(command, rest) : spawn(substitute(command, entryPaths(rest, entries, roots), rest))
    process.exit(status || after)
  }

  if (command) {
    const hit = result.hit.length
    const total = result.entries.length
    if (!hit) {
      console.error(`affected: none of ${total} entries affected; skipping ${command.join(' ')}`)
      return
    }
    console.error(`affected: ${hit} of ${total} entries affected`)
    if (wantsList) exec(command, result.hit)
    exec(hit === total ? everything(command) : substitute(command, selectedPaths(result, entries, roots), result.hit))
  }

  if (format === 'playwright' && suite?.runner === 'playwright') {
    const paths = new Set(selectedPaths(result, entries, roots))
    if (suite.files.some(file => paths.has(file.path) && !result.has(file.name ?? file.path))) {
      fail('This selection differs by project. Use --names for a Playwright --test-list file.')
    }
  }
  if (format === 'playwright' && !suite) {
    console.error('affected: Playwright specs load the app through the browser, not through imports, so an app change reaches none of these entries.\n' +
      'affected: use `affected tests --runner playwright`, or add the app with --global/--input.')
  }
  if (values.order) {
    const { first, rest } = ordered(result)
    const names = [...first, ...rest]
    const items = format === 'names' ? names : entryPaths(names, entries, roots)
    process.stdout.write(items.map(item => item + (values.null ? '\0' : '\n')).join(''))
    if (values['exit-code']) process.exitCode = result.any ? 0 : 1
    return
  }
  if (values.null) {
    process.stdout.write(renderList(result, entries, format as ListFormat, roots).map(item => item + '\0').join(''))
  } else {
    const explanation = values.explain === undefined ? undefined : result.explain(values.explain)
    const text = explanation ? (format === 'json' ? JSON.stringify(explanation, null, 2) : formatExplanation(explanation))
      : graph === 'json' ? JSON.stringify(result.graph, null, 2)
      : result.mermaid ?? result.dot ?? render(result, entries, format, tests, roots)
    if (text) console.log(text)
  }
  if (values['exit-code']) process.exitCode = result.any ? 0 : 1
}

main(process.argv.slice(2)).catch((error: unknown) => {
  const message = error instanceof Error ? error.message : String(error)
  console.error(`affected: ${message}${error instanceof UsageError ? `\n\n${usage}` : ''}`)
  process.exit(2)
})
