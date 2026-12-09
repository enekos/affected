import { createRequire } from 'node:module'
import type * as Native from '../native.cjs'

const native: typeof Native = createRequire(import.meta.url)('../native.cjs')

import { toNativeLink, toNativeRepo, type Link, type RepoInput } from './links.ts'

export { links, type Link, type RepoInput } from './links.ts'
export { compareShadow, shadowPlan, type ShadowPlan } from './shadow.ts'
export { defineConfig, findConfig, loadConfig, parseConfig, type AffectedConfig, type Runner } from './config.ts'
export { detectRunner, discoverTests, testEntries, type DiscoverOptions, type TestFile, type TestSuite } from './tests.ts'
export { coverage, type ChangedCoverage, type ChangedFileCoverage, type CoverageCounter, type CoverageOptions, type CoverageReport, type CoverageTotals, type FileCoverage, type LineRange } from './coverage.ts'
export { APP_ENTRY, selectThroughApp, withApp } from './app.ts'
export { blobsAt, diffBase, mergeObservations, parseObserved, type ObservedEdges } from './observed.ts'
export { FORMATS, entryRoots, firstRoot, githubOutput, githubSummary, render, runnerArgs, selectedPaths, substitute, type Format, type Roots } from './select.ts'

export interface TraceEdge {
  readonly from: string
  readonly to: string
  readonly revision?: 'head' | 'base'
}

/** Convert @vercel/nft's reasons map. Set nft's base to the same directory as affected's cwd. */
export function fromNftTrace(trace: { reasons: ReadonlyMap<string, { parents: ReadonlySet<string>; ignored?: boolean }> }, revision?: TraceEdge['revision']): TraceEdge[] {
  const edges: TraceEdge[] = []
  for (const [to, reason] of trace.reasons) {
    if (reason.ignored) continue
    for (const from of reason.parents) edges.push({ from, to, ...(revision && { revision }) })
  }
  return edges
}

const GLOB = /[*?[\]{}]/

/** Whether `path` is a glob rather than a literal path. */
export function isGlob(path: string): boolean {
  return GLOB.test(path)
}

/**
 * Files matching the globs, relative to `cwd`, sorted. A pattern starting with `!` excludes.
 * In a git work tree only files git does not ignore match.
 */
export function expandGlobs(patterns: string | readonly string[], cwd = process.cwd()): string[] {
  const list = typeof patterns === 'string' ? [patterns] : patterns
  const include = list.filter(pattern => !pattern.startsWith('!'))
  const exclude = list.filter(pattern => pattern.startsWith('!')).map(pattern => pattern.slice(1))
  return native.expand(cwd, include, exclude)
}

/** One entry per matching file, named by its path: `entries: globEntries('src/**\/*.test.ts')`. */
export function globEntries(patterns: string | readonly string[], cwd = process.cwd()): Record<string, string> {
  return Object.fromEntries(expandGlobs(patterns, cwd).map(path => [path, path]))
}

/** A tsconfig path, or one or more source files resolved with their nearest tsconfig. */
export type EntryPaths = string | readonly string[]

/**
 * An entry's paths, or its paths plus `inputs`: globs (relative to `cwd`) whose changes hit
 * the entry although no import reaches them, such as templates read at runtime.
 */
export type EntryInput = EntryPaths | { readonly from: EntryPaths; readonly inputs?: readonly string[] }

export interface AffectedOptions<Name extends string = string> {
  /** Named starting points of the import graph. */
  entries: Readonly<Record<Name, EntryInput>>
  /**
   * Compare against the fork point of this ref. Changed files come from git unless `changed` is set.
   * `'auto'` picks the CI pull request's target branch; see {@link detectBase}.
   */
  base?: string
  /** The changed files, relative to `cwd`. Required without `base`. */
  changed?: readonly string[]
  /** Directory paths are relative to. Defaults to `process.cwd()`. */
  cwd?: string
  /** With `base`, also count uncommitted and untracked files. Defaults to `true`. */
  uncommitted?: boolean
  /** Follow `import type` edges. Defaults to `true`. */
  types?: boolean
  /** Select uncertain entries on a nonempty diff. */
  strict?: boolean
  /**
   * `'mermaid'`: include the fenced PR impact diagram as `mermaid`. `'dot'` or `'json'`: include
   * every entry's whole import graph as `dot` (Graphviz) or `graph` (nodes and edges).
   */
  graph?: 'mermaid' | 'dot' | 'json'
  /** Keep the whole graph of these entries (or all with `true`) so {@link Affected.explain} lists every chain. */
  explain?: boolean | readonly NoInfer<Name>[]
  /** With `explain`: chains per changed file and side, shortest first. Defaults to 20. */
  explainLimit?: number
  trace?: readonly TraceEdge[]
  /** Globs (relative to `cwd`) whose changes hit every entry, such as a shared config. */
  globals?: readonly string[]
  /** Dependencies no import shows, such as generated code and the schema it comes from. */
  links?: readonly Link[]
  /** Other checkouts by name, relative to `cwd`: a link target `'<name>:<glob>'` sees their changes. */
  repos?: Readonly<Record<string, RepoInput>>
}

export interface Entry<Name extends string = string> {
  readonly name: Name
  /** Whether any changed file reaches this entry. */
  readonly hit: boolean
  readonly status: 'affected' | 'unknown' | 'unaffected'
  readonly diagnostics: readonly Native.NativeDiagnostic[]
  readonly reason?: string
  readonly revision?: string
  readonly traceSteps: readonly string[]
  /** Changed inputs that affect this entry, after runtime re-export filtering. */
  readonly hits: readonly string[]
  /** The shortest import chain from an entry root to a changed file. Empty when not hit. */
  readonly chain: readonly string[]
  /** Every file the entry reaches on either side of the diff. */
  readonly files: readonly string[]
  /** Every chain to the changed files, when the `explain` option names this entry. */
  readonly explanation?: Explanation<Name>
}

/** One import chain, entry root first, changed file last. A `base` chain only exists at the fork point: a removed import. */
export interface Chain {
  readonly side: 'head' | 'base'
  readonly files: readonly string[]
}

/** Every chain from an entry to the changed files it reaches through imports, links and traces. */
export interface Explanation<Name extends string = string> {
  readonly entry: Name
  /** Shortest first. A chain on both sides is listed once, as `head`. */
  readonly chains: readonly Chain[]
  /** Whether some changed file has more chains than `explainLimit` allowed. */
  readonly truncated: boolean
}

/** Every kept entry graph merged by path: what `graph: 'json'` returns. */
export interface Graph {
  readonly entries: readonly { readonly name: string; readonly roots: readonly string[] }[]
  readonly nodes: readonly { readonly path: string; readonly kind: 'entry' | 'file' | 'dependency'; readonly changed: boolean }[]
  readonly edges: readonly { readonly from: string; readonly to: string; readonly kind: 'import' | 'link' | 'trace'; readonly side: 'head' | 'base' | 'both' }[]
}

type StoredEntry = Pick<Native.NativeEntryReport, 'name' | 'hits' | 'files' | 'chain'> &
  Partial<Omit<Native.NativeEntryReport, 'explanation'>> & { explanation?: Native.NativeExplanation | Explanation | null }

export class Affected<Name extends string = string> {
  /** The changed files considered, relative to `cwd`. */
  readonly changed: readonly string[]
  readonly entries: readonly Entry<Name>[]
  readonly #byName: ReadonlyMap<Name, Entry<Name>>

  readonly mermaid?: string
  /** The Graphviz graph, with `graph: 'dot'`. */
  readonly dot?: string
  /** Nodes and edges, with `graph: 'json'`. */
  readonly graph?: Graph

  constructor(report: { changed: string[]; entries: StoredEntry[]; mermaid?: string | null; dot?: string | null; graph?: Native.NativeGraph | Graph | null }) {
    if (report.mermaid != null) this.mermaid = report.mermaid
    if (report.dot != null) this.dot = report.dot
    if (report.graph != null) this.graph = report.graph as Graph

    this.changed = report.changed
    this.entries = report.entries.map(entry => ({
      name: entry.name as Name,
      hit: entry.selected ?? entry.hits.length > 0,
      status: entry.hits.length ? 'affected' : entry.diagnostics?.length ? 'unknown' : 'unaffected',
      diagnostics: entry.diagnostics ?? [],
      ...(entry.reason && { reason: entry.reason }),
      ...(entry.revision && { revision: entry.revision }),
      traceSteps: entry.traceSteps ?? [],
      hits: entry.hits,
      chain: entry.chain,
      files: entry.files,
      ...(entry.explanation && { explanation: toExplanation<Name>(entry.explanation) }),
    }))
    this.#byName = new Map(this.entries.map(entry => [entry.name, entry]))
  }

  /** The names of the entries the diff reaches, in declaration order. */
  get hit(): Name[] {
    return this.entries.filter(entry => entry.hit).map(entry => entry.name)
  }

  /** Whether the diff reaches any entry. */
  get any(): boolean {
    return this.entries.some(entry => entry.hit)
  }

  has(name: Name): boolean {
    return this.entry(name).hit
  }

  /** The import chain explaining why `name` is hit, or `undefined` when it is not. */
  why(name: Name): readonly string[] | undefined
  why(name: Name, options: { details: true }): Entry<Name>
  why(name: Name, options?: { details: true }): readonly string[] | Entry<Name> | undefined {
    if (options?.details) return this.entry(name)
    const { chain } = this.entry(name)
    return chain.length ? chain : undefined
  }

  /**
   * Every import chain from `name` to the changed files, on both sides of the diff. Needs the
   * `explain` option; configured inputs, globals and lockfiles hit without a chain.
   */
  explain(name: Name): Explanation<Name> {
    const { explanation } = this.entry(name)
    if (!explanation) throw new Error(`Entry "${name}" was not explained; pass explain: true or explain: ['${name}']`)
    return explanation
  }

  entry(name: Name): Entry<Name> {
    const entry = this.#byName.get(name)
    if (!entry) throw new Error(`Unknown entry "${name}"`)
    return entry
  }

  /** One line per entry: `name ← changed file (via a → b)`. */
  toString(): string {
    return this.entries.map(describe).join('\n')
  }
}

function describe(entry: Entry): string {
  if (entry.status === 'unknown') {
    const d = entry.diagnostics[0]
    return `${entry.name}  unknown${entry.hit ? ' (selected)' : ''}  ${d?.file}: ${d?.expression} [${d?.revision}]`
  }
  if (!entry.hit) return `${entry.name}  unaffected`
  const changed = entry.chain.at(-1)
  const via = entry.chain.slice(0, -1)
  const others = entry.hits.length > 1 ? ` (+${entry.hits.length - 1} more)` : ''
  return `${entry.name}  ← ${changed}${others}${via.length ? `  via ${via.join(' → ')}` : ''}`
}

function toExplanation<Name extends string>(native: Native.NativeExplanation | Explanation): Explanation<Name> {
  return {
    entry: native.entry as Name,
    chains: native.chains.map(chain => ({ side: chain.side as Chain['side'], files: [...chain.files] })),
    truncated: native.truncated,
  }
}

/** Text for an explanation, as `affected --explain` prints it. */
export function formatExplanation(explanation: Explanation): string {
  const count = explanation.chains.length
  const lines = [`${explanation.entry}  ${count} chain${count === 1 ? '' : 's'}`]
  for (const chain of explanation.chains) {
    lines.push(`  ${chain.side}  ${chain.files.join(' → ')}${chain.side === 'base' ? '  (removed import)' : ''}`)
  }
  if (explanation.truncated) lines.push('  … more chains exist; raise --explain-limit')
  return lines.join('\n')
}

function toPaths(paths: EntryPaths): string[] {
  return typeof paths === 'string' ? [paths] : [...paths]
}

function toNativeEntry([name, input]: [string, EntryInput]): Native.NativeEntry {
  if (typeof input === 'string' || Array.isArray(input)) return { name, paths: toPaths(input as EntryPaths) }
  const { from, inputs } = input as Exclude<EntryInput, EntryPaths>
  return { name, paths: toPaths(from), ...(inputs !== undefined && { inputs: [...inputs] }) }
}

function toNative({ cwd, entries, base, changed, uncommitted, types, globals, strict, trace, graph, explain, explainLimit, links, repos }: AffectedOptions): Native.NativeOptions {
  const explained = explain === true ? Object.keys(entries) : explain ? [...explain] : []
  return {
    cwd: cwd ?? process.cwd(),
    entries: Object.entries<EntryInput>(entries).map(toNativeEntry),
    ...(base !== undefined && { base: base === 'auto' ? detectBase(process.env, cwd ?? process.cwd()) : base }),
    ...(changed !== undefined && { changed: [...changed] }),
    ...(uncommitted !== undefined && { uncommitted }),
    ...(types !== undefined && { types }),
    ...(strict !== undefined && { strict }),
    ...(graph === 'mermaid' && { mermaid: true }),
    ...((graph === 'dot' || graph === 'json') && { graph }),
    ...(explained.length && { explain: explained }),
    ...(explainLimit !== undefined && { explainLimit }),
    ...(trace && { trace: [...trace] }),
    ...(globals !== undefined && { globals: [...globals] }),
    ...(links && { links: links.map(toNativeLink) }),
    ...(repos && { repos: Object.entries(repos).map(toNativeRepo) }),
  }
}

/**
 * The base `base: 'auto'` stands for: `AFFECTED_BASE`, else the target branch of the pull
 * or merge request CI is building, else the layer below the checked-out branch of a
 * `gh stack` stack, else `origin/HEAD`.
 */
export function detectBase(env: NodeJS.ProcessEnv = process.env, cwd: string = process.cwd()): string {
  if (env.AFFECTED_BASE) return env.AFFECTED_BASE
  const target =
    env.GITHUB_BASE_REF ||
    env.CI_MERGE_REQUEST_TARGET_BRANCH_NAME ||
    env.BUILDKITE_PULL_REQUEST_BASE_BRANCH ||
    env.BITBUCKET_PR_DESTINATION_BRANCH ||
    env.SYSTEM_PULLREQUEST_TARGETBRANCH?.replace(/^refs\/heads\//, '')
  return target ? `origin/${target}` : (native.stackParent(cwd) ?? 'origin/HEAD')
}

/**
 * Which entries does the diff reach?
 *
 * ```ts
 * const r = affected({ entries: { jobs: 'packages/jobs/tsconfig.json' }, base: 'origin/main' })
 * if (r.has('jobs')) console.log(r.why('jobs'))
 * ```
 */
export function affected<const Name extends string>(options: AffectedOptions<Name>): Affected<Name> {
  return new Affected(native.analyze(toNative(options)))
}

/** {@link affected} off the main thread. */
export async function affectedAsync<const Name extends string>(options: AffectedOptions<Name>): Promise<Affected<Name>> {
  return new Affected(await native.analyzeAsync(toNative(options)))
}
