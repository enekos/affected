import { realpathSync } from 'node:fs'
import { basename, dirname, join, relative, resolve, sep } from 'node:path'
import type { Affected, EntryInput } from './index.ts'
import { firstRoot } from './select.ts'

export interface ShadowPlan {
  version: 1
  /** Playwright plans match results by project-qualified test-list line (`[project] › file`) rather than by path. */
  runner?: 'playwright'
  entries: { name: string; path: string; selected: boolean; reason: string | null; diagnostics?: readonly { file: string; expression: string; revision: string }[] }[]
}

// Runners can report /var/... while process.cwd() uses /private/var/... on macOS.
function canonical(path: string): string {
  try {
    return realpathSync.native(path)
  } catch (error) {
    if (!(error instanceof Error) || !('code' in error) || error.code !== 'ENOENT') throw error
    const parent = dirname(path)
    if (parent === path) throw error
    return join(canonical(parent), basename(path))
  }
}

function pathFrom(cwd: string, path: string): string {
  return relative(canonical(resolve(cwd)), canonical(resolve(cwd, path))).split(sep).join('/')
}

/** The first source root of each entry is its test file. Additional roots are supporting inputs. */
export function shadowPlan<Name extends string>(result: Affected<Name>, entries: Record<Name, EntryInput>, cwd = process.cwd(), options: { runner?: string } = {}): ShadowPlan {
  const tests = result.entries.map(entry => {
    const path = firstRoot(entries[entry.name])
    if (!path || path.endsWith('.json')) throw new Error('Shadow comparison needs a test file as the first root of ' + entry.name)
    return { name: entry.name, path: pathFrom(cwd, path), selected: entry.hit, reason: entry.reason ?? null,
      ...(entry.status === 'unknown' && { diagnostics: entry.diagnostics }) }
  })
  return { version: 1, ...(options.runner === 'playwright' && { runner: 'playwright' as const }), entries: tests }
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null
}

// Jest reports a suite that ran with `.only` inside as `focused`; its assertions still say what failed.
const EXECUTED = ['failed', 'passed', 'focused']
const SUITE_STATUSES = [...EXECUTED, 'skipped', 'pending', 'disabled', 'todo']

interface Outcome {
  key: string
  ran: boolean
  failed: boolean
  flaky?: boolean
  /** Milliseconds the runner spent on it, when the report says. */
  ms?: number
}

function finite(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : undefined
}

/** A Jest or Vitest suite's time: its start and end, else the sum of its assertions. */
function suiteMs(suite: Record<string, unknown>): number | undefined {
  const start = finite(suite.startTime)
  const end = finite(suite.endTime)
  if (start !== undefined && end !== undefined && end >= start && start > 0) return end - start
  const perfStats = record(suite.perfStats) ? suite.perfStats : undefined
  const runtime = finite(perfStats?.runtime)
  if (runtime !== undefined) return runtime
  if (!Array.isArray(suite.assertionResults)) return undefined
  const times = suite.assertionResults.map(a => record(a) ? finite(a.duration) : undefined)
  return times.length && times.every(t => t !== undefined) ? times.reduce((sum: number, t) => sum + (t ?? 0), 0) : undefined
}

function jestOutcomes(results: Record<string, unknown>, cwd: string): Outcome[] {
  if (!Array.isArray(results.testResults) || !results.testResults.length) {
    throw new Error('Expected nonempty JSON testResults from a full test run')
  }
  const outcomes = results.testResults.map(suite => {
    if (!record(suite) || typeof suite.name !== 'string' || !suite.name ||
        !SUITE_STATUSES.includes(String(suite.status))) {
      throw new Error('Incomplete suite in runner JSON')
    }
    // Suite setup can fail before the runner collects individual assertions.
    const failed = suite.status === 'failed' || (Array.isArray(suite.assertionResults) &&
      suite.assertionResults.some(a => record(a) && a.status === 'failed'))
    const ms = suiteMs(suite)
    return { key: pathFrom(cwd, suite.name), ran: EXECUTED.includes(String(suite.status)), failed, ...(ms !== undefined && { ms }) }
  })
  if ((results.success === false || Number(results.numFailedTests) > 0 || Number(results.numFailedTestSuites) > 0) && !outcomes.some(o => o.failed)) {
    throw new Error('Runner reported a failure without identifying a failing suite')
  }
  return outcomes
}

/** Playwright's JSON reporter: suites nest by file and describe block; each test carries its project. */
function playwrightOutcomes(results: Record<string, unknown>): Outcome[] {
  if (!Array.isArray(results.suites) || !results.suites.length) throw new Error('Expected nonempty Playwright JSON suites from a full test run')
  const outcomes = new Map<string, Outcome>()
  const visit = (suite: unknown, file: string | undefined) => {
    if (!record(suite)) throw new Error('Incomplete suite in Playwright JSON')
    const here = typeof suite.file === 'string' && suite.file ? suite.file : file
    for (const spec of Array.isArray(suite.specs) ? suite.specs : []) {
      if (!record(spec) || !Array.isArray(spec.tests)) throw new Error('Incomplete spec in Playwright JSON')
      const specFile = typeof spec.file === 'string' && spec.file ? spec.file : here
      for (const test of spec.tests) {
        if (!record(test) || typeof test.projectName !== 'string' || !specFile ||
            !['expected', 'unexpected', 'flaky', 'skipped'].includes(String(test.status))) {
          throw new Error('Incomplete test in Playwright JSON')
        }
        const key = '[' + test.projectName + '] › ' + specFile.split(sep).join('/')
        const previous = outcomes.get(key) ?? { key, ran: false, failed: false }
        const ms = (Array.isArray(test.results) ? test.results : []).reduce((sum: number, result: unknown) =>
          sum + (record(result) ? finite(result.duration) ?? 0 : 0), previous.ms ?? 0)
        outcomes.set(key, {
          key,
          ran: previous.ran || test.status !== 'skipped',
          failed: previous.failed || test.status === 'unexpected',
          ...((previous.flaky || test.status === 'flaky') && { flaky: true }),
          ...(ms > 0 && { ms }),
        })
      }
    }
    for (const child of Array.isArray(suite.suites) ? suite.suites : []) visit(child, here)
  }
  for (const suite of results.suites) visit(suite, undefined)
  const stats = record(results.stats) ? results.stats : {}
  const errors = Array.isArray(results.errors) ? results.errors.length : 0
  if ((Number(stats.unexpected) > 0 || errors > 0) && ![...outcomes.values()].some(o => o.failed)) {
    throw new Error('Runner reported a failure without identifying a failing suite')
  }
  return [...outcomes.values()]
}

/**
 * Compare a saved selection with the JSON reporter output of a full run: Vitest or Jest
 * (`testResults`), or Playwright (`suites`) for a plan written from Playwright discovery.
 */
export function compareShadow(plan: unknown, results: unknown, cwd = process.cwd()) {
  if (!record(plan) || plan.version !== 1 || !Array.isArray(plan.entries)) throw new Error('Invalid shadow plan')
  const byName = plan.runner === 'playwright'
  const candidates = new Set<string>()
  const selected = new Set<string>()
  for (const entry of plan.entries) {
    if (!record(entry) || typeof entry.path !== 'string' || !entry.path || typeof entry.selected !== 'boolean' ||
        (byName && (typeof entry.name !== 'string' || !entry.name))) {
      throw new Error('Invalid shadow entry')
    }
    const key = byName ? entry.name as string : pathFrom(cwd, entry.path)
    candidates.add(key)
    if (entry.selected) selected.add(key)
  }
  if (!record(results)) throw new Error('Expected runner JSON results')
  if (byName !== Array.isArray(results.suites)) {
    throw new Error(byName ? 'A Playwright plan needs Playwright JSON results (--reporter=json)' : 'Expected Vitest or Jest JSON results for this plan')
  }
  const outcomes = byName ? playwrightOutcomes(results) : jestOutcomes(results, cwd)
  const failed = new Set(outcomes.filter(o => o.failed).map(o => o.key))
  const seen = new Set(outcomes.filter(o => o.ran).map(o => o.key))
  const flaky = outcomes.filter(o => o.flaky && !o.failed).map(o => o.key).sort()
  // Time spent on suites, and on the ones the selection would have run: what skipping could save.
  const timed = outcomes.filter(o => o.ran && o.ms !== undefined)
  const durations = timed.length ? {
    totalMs: Math.round(timed.reduce((sum, o) => sum + (o.ms ?? 0), 0)),
    selectedMs: Math.round(timed.filter(o => selected.has(o.key)).reduce((sum, o) => sum + (o.ms ?? 0), 0)),
    timedSuites: timed.length,
  } : undefined
  return { candidates: candidates.size, selected: selected.size, executedSuites: seen.size, failed: [...failed].sort(),
    missed: [...failed].filter(key => !selected.has(key)).sort(),
    missingResults: [...candidates].filter(key => !seen.has(key)).sort(),
    ...(flaky.length && { flaky }),
    ...(durations && { durations }) }
}
