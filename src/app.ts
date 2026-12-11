import { Affected, type Entry, type EntryInput } from './index.ts'
import type { ObservedEdges } from './observed.ts'
import type { TestSuite } from './tests.ts'

/** The entry name under which the app under test joins an analysis: neither a path nor a test-list line. */
export const APP_ENTRY = 'app under test'

function within(path: string, dir: string): boolean {
  return path.startsWith(dir + '/')
}

/**
 * Entries plus the app under test, when the suite drives a browser and `app` names it.
 * Pass the result to `affected()`, then the report to {@link selectThroughApp}.
 */
export function withApp(entries: Record<string, EntryInput>, suite: TestSuite, app: EntryInput | undefined): Record<string, EntryInput> {
  return suite.e2e && app !== undefined ? { ...entries, [APP_ENTRY]: app } : entries
}

/**
 * Browser specs never import the app they load, so an app change selects every one of them.
 * The app is the `app` entry when one was added; otherwise it is every changed file outside the
 * Playwright test directories that is not itself a spec. Entries the import graph already hit
 * keep their own chain. The app entry is dropped from the returned report.
 *
 * With `observed` edges and the diff base's blobs, an app change selects only the specs that loaded
 * the changed file in the observed run (reason `observed`). Every spec is still selected when a
 * changed file was never observed or has changed since (a new file, server code, a stale record),
 * when a spec has no observation, or when the app's own analysis is incomplete.
 */
export function selectThroughApp<Name extends string>(result: Affected<Name>, suite: TestSuite,
  options: { observed?: ObservedEdges; baseBlobs?: ReadonlyMap<string, string> } = {}): Affected<Name> {
  if (!suite.e2e) return result
  const app = result.entries.find(entry => entry.name === APP_ENTRY)
  const specs = new Set(suite.files.map(file => file.path))
  const outside = result.changed.filter(file => !specs.has(file) && !suite.e2e!.testDirs.some(dir => within(file, dir)))
  const appHits = app ? (app.hit ? app.hits : []) : outside
  const appChain = app ? app.chain : outside.slice(0, 1)
  const appHit = app ? app.hit : outside.length > 0
  const pathOf = new Map(suite.files.map(file => [file.name ?? file.path, file.path]))
  const { observed, baseBlobs } = options
  const appUncertain = app?.status === 'unknown' && !app.hits.length
  const unobserved = observed && baseBlobs ? appHits.filter(file => observed.files[file] === undefined || observed.files[file] !== baseBlobs.get(file)) : appHits
  const narrow = observed !== undefined && baseBlobs !== undefined && !appUncertain && !unobserved.length
  const entries = result.entries.filter(entry => entry !== app).map(entry => {
    if (entry.hit || !appHit) return stored(entry)
    const spec = pathOf.get(entry.name)
    const loaded = narrow ? observed.specs[entry.name] : undefined
    if (loaded) {
      const seen = appHits.filter(file => loaded.includes(file))
      if (!seen.length) return stored(entry)
      return { ...stored(entry), selected: true, hits: seen, chain: spec ? [spec, seen[0] as string] : [seen[0] as string], reason: 'observed' }
    }
    return {
      ...stored(entry),
      selected: true,
      hits: [...appHits],
      chain: spec ? [spec, ...appChain] : [...appChain],
      reason: app?.status === 'unknown' && !app.hits.length ? 'unknown' : 'app',
      diagnostics: app?.status === 'unknown' ? [...app.diagnostics] : [...entry.diagnostics],
    }
  })
  const viaApp = entries.filter(entry => entry.reason === 'app' || entry.reason === 'observed' || (appHit && entry.reason === 'unknown' && !entry.hits.length)).length
  const mermaid = result.mermaid?.replace(`Selected · ${APP_ENTRY}`, `App under test · selects ${viaApp} spec${viaApp === 1 ? '' : 's'}`)
  return new Affected({
    changed: [...result.changed], entries, ...(mermaid !== undefined && { mermaid }),
    ...(result.dot !== undefined && { dot: result.dot }), ...(result.graph !== undefined && { graph: result.graph }),
  })
}

function stored(entry: Entry) {
  return {
    name: entry.name, files: [...entry.files], hits: [...entry.hits], chain: [...entry.chain], diagnostics: [...entry.diagnostics],
    selected: entry.hit, traceSteps: [...entry.traceSteps],
    ...(entry.reason !== undefined && { reason: entry.reason }), ...(entry.revision !== undefined && { revision: entry.revision }),
    ...(entry.explanation !== undefined && { explanation: entry.explanation }),
  }
}
