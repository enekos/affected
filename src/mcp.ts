import { readFileSync } from 'node:fs'
import { isAbsolute, relative, resolve, sep } from 'node:path'
import { createInterface } from 'node:readline'
import type { Readable, Writable } from 'node:stream'
import { parseArgs } from 'node:util'
import { affectedAsync, type Affected, type Entry, type EntryInput } from './index.ts'
import { loadConfig, type AffectedConfig } from './config.ts'
import { detectRunner, discoverTests, testEntries, type TestSuite } from './tests.ts'
import { APP_ENTRY, selectThroughApp, withApp } from './app.ts'
import { entryRoots, firstRoot, runnerArgs } from './select.ts'

/** The newest MCP revision this server speaks; older ones it also accepts are echoed back. */
export const MCP_PROTOCOL_VERSION = '2025-06-18'
const PROTOCOL_VERSIONS = [MCP_PROTOCOL_VERSION, '2025-03-26', '2024-11-05']

export interface McpOptions {
  /** The repository root analyses run in. Defaults to `process.cwd()`. */
  cwd?: string
  /** A config file, relative to `cwd`; `false` ignores `affected.config.*`. */
  config?: string | false
  input?: Readable
  output?: Writable
}

type Json = null | boolean | number | string | Json[] | { [key: string]: Json }
type Args = Record<string, unknown>

/** A failure the calling agent should see as a tool error, not a crash. */
class ToolError extends Error {}

const INSTRUCTIONS = `affected maps a git diff onto the import graph of a TypeScript/JavaScript repository.
Use affected_tests after editing code to get the exact test files your changes reach and a command that runs them.
Use blast_radius before editing a file to see which tests or entries depend on it.
Use why to explain an unexpected selection. Entries that the analysis could not rule out are listed as uncertain; run them.`

const DIFF_PROPERTIES = {
  base: {
    type: 'string',
    description: 'Git ref to compare with, at its fork point with HEAD (for example "origin/main"). Defaults to the config\'s base, else the CI target branch or origin/HEAD.',
  },
  uncommitted: {
    type: 'boolean',
    description: 'true: only changes not committed yet (staged, unstaged and untracked), as if base were HEAD. false: only committed changes since base. Omit to count both.',
  },
  changed: {
    type: 'array',
    items: { type: 'string' },
    description: 'Changed files relative to the repository root. Overrides git; use it to ask about specific files.',
  },
} as const

export const TOOLS = [
  {
    name: 'affected_tests',
    title: 'Tests affected by the current changes',
    description: 'Which test files do the current changes reach through imports? Asks the project\'s test runner (Vitest, Jest or Playwright) for its test files, follows every import from each, and returns the ones that reach a changed file, each with the import chain that explains it, plus a ready-to-run command for exactly those tests. Call it after editing code and before saying you are done. Tests listed under "uncertain" could not be ruled out (for example a computed import) and are included in the command. An empty selection means no test reaches the changes.',
    inputSchema: { type: 'object', properties: DIFF_PROPERTIES, additionalProperties: false },
    annotations: { readOnlyHint: true, idempotentHint: true, openWorldHint: false },
  },
  {
    name: 'why',
    title: 'Why an entry or test is affected',
    description: 'Explain why one entry or test file is affected by the current changes: the shortest import chain from it to a changed file, every changed file that reaches it, and any diagnostics that made the analysis uncertain. Pass a test file path or an entry name as returned by affected_tests or entries.',
    inputSchema: {
      type: 'object',
      properties: {
        entry: { type: 'string', description: 'A test file path (relative to the repository root) or an entry name from the entries tool.' },
        base: DIFF_PROPERTIES.base,
        uncommitted: DIFF_PROPERTIES.uncommitted,
      },
      required: ['entry'],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: true, idempotentHint: true, openWorldHint: false },
  },
  {
    name: 'blast_radius',
    title: 'What depends on a file',
    description: 'Which entries or test files reach a given file through imports, as if that file were about to change? Call it before editing a file to learn which tests cover it and what else could break, each with the import chain. Works without any git diff. Config files and setup files reach every test.',
    inputSchema: {
      type: 'object',
      properties: {
        file: { type: 'string', description: 'The file, relative to the repository root (an absolute path inside it also works). It need not exist yet.' },
      },
      required: ['file'],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: true, idempotentHint: true, openWorldHint: false },
  },
  {
    name: 'entries',
    title: 'Configured entries',
    description: 'List what affected analyses in this repository: the entries of affected.config.* when it declares any, otherwise every test file the project\'s test runner finds, with its setup files. Names returned here are valid for why.',
    inputSchema: { type: 'object', properties: {}, additionalProperties: false },
    annotations: { readOnlyHint: true, idempotentHint: true, openWorldHint: false },
  },
] as const

interface Project {
  config: AffectedConfig
  kind: 'config' | 'tests'
  entries: Record<string, EntryInput>
  globals: string[]
  suite?: TestSuite
}

function version(): string {
  try {
    return (JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as { version: string }).version
  } catch {
    return '0.0.0'
  }
}

function optionalString(args: Args, key: string): string | undefined {
  const value = args[key]
  if (value === undefined || value === null) return undefined
  if (typeof value !== 'string' || !value) throw new ToolError(`"${key}" must be a non-empty string`)
  return value
}

function optionalBoolean(args: Args, key: string): boolean | undefined {
  const value = args[key]
  if (value === undefined || value === null) return undefined
  if (typeof value !== 'boolean') throw new ToolError(`"${key}" must be a boolean`)
  return value
}

function optionalStrings(args: Args, key: string): string[] | undefined {
  const value = args[key]
  if (value === undefined || value === null) return undefined
  if (!Array.isArray(value) || !value.every(item => typeof item === 'string')) throw new ToolError(`"${key}" must be a list of file paths`)
  return value
}

function checkKeys(args: Args, allowed: readonly string[]) {
  for (const key of Object.keys(args)) if (!allowed.includes(key)) throw new ToolError(`unknown argument "${key}"; expected ${allowed.length ? allowed.join(', ') : 'none'}`)
}

/** A repository-relative, forward-slash path; absolute paths must lie inside `cwd`. */
function repoPath(cwd: string, file: string): string {
  const rel = isAbsolute(file) ? relative(cwd, file) : file
  const clean = rel.split(sep).join('/').replace(/^(\.\/)+/, '')
  if (!clean || clean === '..' || clean.startsWith('../') || isAbsolute(clean)) throw new ToolError(`"${file}" is outside the repository ${cwd}`)
  return clean
}

function quote(arg: string): string {
  return /^[\w@%+=:,./-]+$/.test(arg) ? arg : `'${arg.replaceAll("'", `'\\''`)}'`
}

function diagnostics(entry: Entry): Json[] {
  return entry.diagnostics.map(d => ({ file: d.file, expression: d.expression, revision: d.revision }))
}

function uncertainReason(entry: Entry): string {
  const d = entry.diagnostics[0]
  if (d) return `could not resolve ${d.expression} in ${d.file} (${d.revision}); included to be safe`
  return entry.reason ? `selected by ${entry.reason}` : 'analysis incomplete; included to be safe'
}

export function createMcpServer(options: Omit<McpOptions, 'input' | 'output'> = {}) {
  const cwd = resolve(options.cwd ?? process.cwd())

  async function config(): Promise<AffectedConfig> {
    if (options.config === false) return {}
    return (await loadConfig(cwd, options.config))?.config ?? {}
  }

  async function tests(config: AffectedConfig, diff: { base?: string; changed?: string[]; uncommitted?: boolean } = {}): Promise<Project> {
    let suite: TestSuite
    try {
      suite = await discoverTests({
        cwd,
        runner: config.tests?.runner ?? detectRunner(cwd),
        ...(config.tests?.config && { config: config.tests.config }),
        ...(diff.base && { base: diff.base }),
        ...(diff.changed && { changed: diff.changed }),
        ...(diff.uncommitted !== undefined && { uncommitted: diff.uncommitted }),
      })
    } catch (error) {
      throw new ToolError(`test discovery failed: ${error instanceof Error ? error.message : String(error)}. ` +
        'Install the runner, set tests.runner in affected.config, or declare entries there.')
    }
    return {
      config, kind: 'tests', suite,
      entries: withApp(testEntries(suite), suite, config.tests?.app),
      globals: [...(config.globals ?? []), ...suite.globals],
    }
  }

  /** The config's entries when it declares any, else the test suite. */
  async function project(): Promise<Project> {
    const loaded = await config()
    if (loaded.entries && Object.keys(loaded.entries).length) {
      return { config: loaded, kind: 'config', entries: { ...loaded.entries }, globals: [...(loaded.globals ?? [])] }
    }
    return tests(loaded)
  }

  async function analyze(p: Project, diff: { base?: string; changed?: readonly string[]; uncommitted?: boolean }): Promise<Affected> {
    const { config } = p
    const types = config.types ?? (p.suite?.runner !== 'playwright')
    let result: Affected
    try {
      result = await affectedAsync({
        cwd,
        entries: p.entries,
        ...(diff.base && { base: diff.base }),
        ...(diff.changed && { changed: diff.changed }),
        ...(diff.uncommitted !== undefined && { uncommitted: diff.uncommitted }),
        ...(p.globals.length && { globals: p.globals }),
        ...(config.links && { links: config.links }),
        ...(config.repos && { repos: config.repos }),
        types,
        strict: true,
      })
    } catch (error) {
      throw new ToolError(`analysis failed: ${error instanceof Error ? error.message : String(error)}`)
    }
    return p.suite ? selectThroughApp(result, p.suite) : result
  }

  /** The diff an affected_tests or why call describes. */
  function diffOf(args: Args, config: AffectedConfig): { base?: string; changed?: string[]; uncommitted?: boolean } {
    const changed = optionalStrings(args, 'changed')?.map(file => repoPath(cwd, file))
    const uncommitted = optionalBoolean(args, 'uncommitted')
    const base = optionalString(args, 'base') ?? (changed ? undefined : uncommitted ? 'HEAD' : config.base ?? 'auto')
    return { ...(base && { base }), ...(changed && { changed }), ...(uncommitted !== undefined && { uncommitted }) }
  }

  function pathOf(p: Project, name: string): string {
    const file = p.suite?.files.find(f => (f.name ?? f.path) === name)
    if (file) return file.path
    const input = p.entries[name]
    return (input !== undefined && firstRoot(input)) || name
  }

  function command(p: Project, paths: readonly string[], all: boolean): { command: string | null; argv: string[] | null } {
    if (!p.suite) return { command: null, argv: null }
    if (!paths.length) return { command: null, argv: null }
    const prefix = p.suite.runner === 'vitest' ? ['npx', 'vitest', 'run'] : p.suite.runner === 'jest' ? ['npx', 'jest'] : ['npx', 'playwright', 'test']
    const argv = all ? prefix : [...prefix, ...runnerArgs(p.suite.runner, paths)]
    return { command: argv.map(quote).join(' '), argv }
  }

  function chainOf(entry: Entry): string[] {
    return [...entry.chain]
  }

  const handlers: Record<string, (args: Args) => Promise<Json>> = {
    async affected_tests(args) {
      checkKeys(args, ['base', 'uncommitted', 'changed'])
      const loaded = await config()
      const diff = diffOf(args, loaded)
      const p = await tests(loaded, diff)
      const result = await analyze(p, diff)
      const specs = result.entries.filter(entry => entry.name !== APP_ENTRY)
      const hit = specs.filter(entry => entry.hit)
      const paths = [...new Set(hit.map(entry => pathOf(p, entry.name)))]
      const run = command(p, paths, hit.length === specs.length && specs.length > 0)
      return {
        runner: p.suite?.runner ?? null,
        base: diff.base ?? null,
        changed: [...result.changed],
        summary: `${hit.length} of ${specs.length} test files affected by ${result.changed.length} changed file${result.changed.length === 1 ? '' : 's'}` +
          (run.command ? '' : '; nothing to run'),
        selected: hit.filter(entry => entry.status !== 'unknown').map(entry => ({
          test: entry.name, path: pathOf(p, entry.name), chain: chainOf(entry), ...(entry.reason && { reason: entry.reason }),
        })),
        uncertain: specs.filter(entry => entry.status === 'unknown').map(entry => ({
          test: entry.name, path: pathOf(p, entry.name), selected: entry.hit, reason: uncertainReason(entry), diagnostics: diagnostics(entry),
        })),
        files: paths,
        command: run.command,
        argv: run.argv,
      }
    },

    async why(args) {
      checkKeys(args, ['entry', 'base', 'uncommitted'])
      const wanted = optionalString(args, 'entry')
      if (!wanted) throw new ToolError('"entry" is required')
      const p = await project()
      const diff = diffOf(args, p.config)
      const names = Object.keys(p.entries).filter(name => name !== APP_ENTRY)
      const asPath = isAbsolute(wanted) ? repoPath(cwd, wanted) : wanted.replace(/^(\.\/)+/, '')
      const name = names.find(n => n === wanted) ?? names.find(n => n === asPath) ?? names.find(n => pathOf(p, n) === asPath)
      if (!name) {
        const close = names.filter(n => n.includes(asPath) || asPath.includes(n)).slice(0, 10)
        throw new ToolError(`unknown entry "${wanted}".${close.length ? ` Did you mean: ${close.join(', ')}?` : ''} Call entries to list them.`)
      }
      // The app under test is the only way a browser spec is reached, so it stays in the analysis.
      const entries: Record<string, EntryInput> = { [name]: p.entries[name] as EntryInput }
      if (p.entries[APP_ENTRY] !== undefined) entries[APP_ENTRY] = p.entries[APP_ENTRY]
      const result = await analyze({ ...p, entries }, diff)
      const entry = result.entry(name)
      const explanation = entry.status === 'unknown'
        ? uncertainReason(entry)
        : entry.hit
          ? `${name} reaches ${entry.chain.at(-1)}${entry.chain.length > 2 ? ` via ${entry.chain.slice(1, -1).join(' → ')}` : ''}`
          : `no changed file reaches ${name}`
      return {
        entry: name,
        status: entry.status,
        hit: entry.hit,
        explanation,
        chain: chainOf(entry),
        hits: [...entry.hits],
        ...(entry.reason && { reason: entry.reason }),
        diagnostics: diagnostics(entry),
        base: diff.base ?? null,
        changed: [...result.changed],
      }
    },

    async blast_radius(args) {
      checkKeys(args, ['file'])
      const raw = optionalString(args, 'file')
      if (!raw) throw new ToolError('"file" is required')
      const file = repoPath(cwd, raw)
      const p = await project()
      const result = await analyze(p, { changed: [file] })
      const entries = result.entries.filter(entry => entry.name !== APP_ENTRY)
      const reached = entries.filter(entry => entry.hit && entry.status !== 'unknown')
      const paths = [...new Set(reached.map(entry => pathOf(p, entry.name)))]
      const run = command(p, paths, reached.length === entries.length && entries.length > 0)
      return {
        file,
        kind: p.kind,
        summary: `${reached.length} of ${entries.length} ${p.kind === 'tests' ? 'test files' : 'entries'} reach ${file}`,
        reached: reached.map(entry => ({ name: entry.name, path: pathOf(p, entry.name), chain: chainOf(entry), ...(entry.reason && { reason: entry.reason }) })),
        uncertain: entries.filter(entry => entry.status === 'unknown').map(entry => ({ name: entry.name, reason: uncertainReason(entry), diagnostics: diagnostics(entry) })),
        command: run.command,
        argv: run.argv,
      }
    },

    async entries(args) {
      checkKeys(args, [])
      const p = await project()
      const names = Object.keys(p.entries).filter(name => name !== APP_ENTRY)
      return {
        source: p.kind === 'config' ? 'affected.config' : `${p.suite?.runner} test discovery`,
        ...(p.suite && { runner: p.suite.runner }),
        count: names.length,
        entries: names.map(name => {
          const input = p.entries[name] as EntryInput
          const roots = entryRoots(input)
          return {
            name,
            paths: roots,
            ...(typeof input === 'object' && 'from' in input && input.inputs && { inputs: [...input.inputs] }),
          }
        }),
        globals: p.globals,
      }
    },
  }

  async function callTool(name: string, args: Args): Promise<Json> {
    const handler = Object.hasOwn(handlers, name) ? handlers[name] : undefined
    if (!handler) return { content: [{ type: 'text', text: `Unknown tool "${name}". Tools: ${TOOLS.map(t => t.name).join(', ')}` }], isError: true }
    try {
      const structured = await handler(args)
      return { content: [{ type: 'text', text: JSON.stringify(structured, null, 2) }], structuredContent: structured }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error)
      return { content: [{ type: 'text', text: `affected: ${message}` }], isError: true }
    }
  }

  /** The response to one JSON-RPC message, or `undefined` for a notification. */
  async function handle(message: unknown): Promise<Json | undefined> {
    if (typeof message !== 'object' || message === null || Array.isArray(message)) {
      return { jsonrpc: '2.0', id: null, error: { code: -32600, message: 'Invalid Request: expected one JSON-RPC object per line' } }
    }
    const { id, method, params } = message as { id?: string | number | null; method?: unknown; params?: unknown }
    if (typeof method !== 'string') {
      // A response to a request this server never sends.
      if (id !== undefined && !('result' in message || 'error' in message)) {
        return { jsonrpc: '2.0', id: id ?? null, error: { code: -32600, message: 'Invalid Request: missing method' } }
      }
      return undefined
    }
    const notification = id === undefined
    const reply = (result: Json): Json => ({ jsonrpc: '2.0', id: id as string | number, result })
    const error = (code: number, text: string): Json => ({ jsonrpc: '2.0', id: id as string | number, error: { code, message: text } })
    const p = (typeof params === 'object' && params !== null ? params : {}) as Record<string, unknown>
    switch (method) {
      case 'initialize': {
        const requested = typeof p.protocolVersion === 'string' ? p.protocolVersion : MCP_PROTOCOL_VERSION
        return reply({
          protocolVersion: PROTOCOL_VERSIONS.includes(requested) ? requested : MCP_PROTOCOL_VERSION,
          capabilities: { tools: { listChanged: false } },
          serverInfo: { name: 'affected', title: 'affected', version: version() },
          instructions: INSTRUCTIONS,
        })
      }
      case 'ping':
        return notification ? undefined : reply({})
      case 'tools/list':
        return reply({ tools: TOOLS as unknown as Json })
      case 'tools/call': {
        if (typeof p.name !== 'string') return error(-32602, 'Invalid params: "name" must be a string')
        const args = p.arguments ?? {}
        if (typeof args !== 'object' || args === null || Array.isArray(args)) return error(-32602, 'Invalid params: "arguments" must be an object')
        if (!TOOLS.some(tool => tool.name === p.name)) return error(-32602, `Unknown tool: ${p.name}`)
        return reply(await callTool(p.name, args as Args))
      }
      default:
        if (notification) return undefined
        return error(-32601, `Method not found: ${method}`)
    }
  }

  return { cwd, handle, callTool }
}

/** Serve MCP over newline-delimited JSON-RPC on stdio until the input closes. */
export function serveMcp(options: McpOptions = {}): Promise<void> {
  const input = options.input ?? process.stdin
  const output = options.output ?? process.stdout
  const server = createMcpServer(options)
  const send = (message: Json) => output.write(JSON.stringify(message) + '\n')
  const pending = new Set<Promise<void>>()
  const lines = createInterface({ input, crlfDelay: Infinity })
  lines.on('line', line => {
    if (!line.trim()) return
    let message: unknown
    try {
      message = JSON.parse(line)
    } catch {
      send({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } })
      return
    }
    const work: Promise<void> = server.handle(message)
      .then(response => { if (response !== undefined) send(response) })
      .catch((error: unknown) => {
        const id = (message as { id?: string | number }).id
        if (id !== undefined) send({ jsonrpc: '2.0', id, error: { code: -32603, message: error instanceof Error ? error.message : String(error) } })
      })
      .finally(() => pending.delete(work))
    pending.add(work)
  })
  return new Promise(done => lines.on('close', () => { void Promise.allSettled([...pending]).then(() => done()) }))
}

export const MCP_USAGE = `Usage: affected mcp [--cwd <dir>] [--config <file> | --no-config]

Serve the Model Context Protocol over stdio for coding agents. Tools: affected_tests, why,
blast_radius, entries. Add it to Claude Code with:
  claude mcp add affected -- npx @enekos/affected mcp`

/** `affected mcp [options]`. */
export async function mcpCli(args: string[]): Promise<void> {
  const { values, positionals } = parseArgs({
    args,
    allowPositionals: true,
    options: {
      cwd: { type: 'string' },
      config: { type: 'string' },
      'no-config': { type: 'boolean' },
      help: { type: 'boolean', short: 'h' },
    },
  })
  if (values.help) {
    console.log(MCP_USAGE)
    return
  }
  if (positionals.length) throw new Error(`unexpected argument "${positionals[0]}"\n\n${MCP_USAGE}`)
  if (values.config && values['no-config']) throw new Error('--config and --no-config cannot be combined')
  // stdout carries the protocol: anything a config file or runner logs goes to stderr.
  console.log = console.info = console.debug = console.error
  await serveMcp({
    ...(values.cwd && { cwd: values.cwd }),
    ...(values['no-config'] ? { config: false } : values.config ? { config: values.config } : {}),
  })
}
