// @ts-check
// The savings and safety ledger: one JSON line per Action run, and the trailing numbers over it.
// Plain JavaScript: it runs on whatever Node the workflow set up.

/**
 * A test the full run failed that the selection would have skipped.
 * @typedef {{ entry: string, path: string, status: string, reason?: string, changed: string[] }} Miss
 * @typedef {{ entry: string, chain: string[] }} Caught
 * @typedef {{
 *   failed: number, missed: Miss[], caught: Caught[], missingResults: number, flaky?: number,
 *   suiteMs?: number, selectedSuiteMs?: number,
 * }} Compared
 * @typedef {{
 *   version: 1, at: string, sha: string, base: string, event?: string, ref?: string,
 *   mode: 'shadow' | 'select' | 'order', full: boolean, fullReason?: string,
 *   selected: number, total: number, uncertain: number, analysis: 'ok' | 'failed',
 *   wallMs: number, exitCode: number, savedMs?: number, compared?: Compared, compareError?: string,
 * }} LedgerRecord
 * @typedef {{ name: string, hit: boolean, status: string, reason?: string, chain: string[], hits?: string[],
 *   diagnostics?: { file?: string, expression?: string }[] }} SelectionEntry
 * @typedef {{ changed: string[], entries: SelectionEntry[] }} Selection
 * @typedef {{ name: string, path: string, selected: boolean }} PlanEntry
 * @typedef {{ candidates: number, selected: number, executedSuites: number, failed: string[], missed: string[],
 *   missingResults: string[], flaky?: string[], durations?: { totalMs: number, selectedMs: number } }} ShadowReport
 */

/** Changed files kept with each miss: enough to find the missing edge, not the whole diff. */
const MISS_CHANGED = 20

/**
 * The time a selective run would not have spent: the full run's wall time, scaled by the share of
 * suite time that went to tests the selection skipped (or, without timings, the share of tests).
 * @param {number} wallMs
 * @param {{ selected: number, candidates: number, durations?: { totalMs: number, selectedMs: number } }} report
 */
export function savedMs(wallMs, report) {
  const { durations } = report
  const skipped = durations && durations.totalMs > 0
    ? 1 - durations.selectedMs / durations.totalMs
    : report.candidates > 0 ? 1 - report.selected / report.candidates : 0
  return Math.max(0, Math.round(wallMs * Math.min(1, Math.max(0, skipped))))
}

/**
 * A shadow report's result keys (paths, or Playwright's `[project] › file`) back to entry names.
 * @param {readonly PlanEntry[]} plan
 * @param {boolean} byName
 */
function keyToEntry(plan, byName) {
  return new Map(plan.map(entry => [byName ? entry.name : entry.path, entry]))
}

/**
 * The ledger line for one run.
 * @param {{
 *   at?: Date, sha: string, base: string, event?: string, ref?: string, mode: LedgerRecord['mode'],
 *   fullReason?: string, full: boolean, selection?: Selection, plan?: { runner?: string, entries: PlanEntry[] },
 *   report?: ShadowReport, compareError?: string, wallMs: number, exitCode: number,
 * }} run
 * @returns {LedgerRecord}
 */
export function buildRecord(run) {
  const { selection, plan, report } = run
  const entries = selection?.entries ?? []
  const byEntry = new Map(entries.map(entry => [entry.name, entry]))
  const total = selection ? entries.length : plan?.entries.length ?? 0
  const selected = selection ? entries.filter(entry => entry.hit).length : plan?.entries.filter(e => e.selected).length ?? total
  /** @type {LedgerRecord} */
  const record = {
    version: 1,
    at: (run.at ?? new Date()).toISOString(),
    sha: run.sha,
    base: run.base,
    ...(run.event && { event: run.event }),
    ...(run.ref && { ref: run.ref }),
    mode: run.mode,
    full: run.full,
    ...(run.fullReason && { fullReason: run.fullReason }),
    selected,
    total,
    uncertain: entries.filter(entry => entry.status === 'unknown').length,
    analysis: selection || plan ? 'ok' : 'failed',
    wallMs: Math.round(run.wallMs),
    exitCode: run.exitCode,
  }
  if (report && plan) {
    const keys = keyToEntry(plan.entries, plan.runner === 'playwright')
    const changed = (selection?.changed ?? []).slice(0, MISS_CHANGED)
    const missedKeys = new Set(report.missed)
    record.compared = {
      failed: report.failed.length,
      missed: report.missed.map(key => {
        const name = keys.get(key)?.name ?? key
        const entry = byEntry.get(name)
        return { entry: name, path: keys.get(key)?.path ?? key, status: entry?.status ?? 'unaffected',
          ...(entry?.reason && { reason: entry.reason }), changed }
      }),
      caught: report.failed.filter(key => !missedKeys.has(key)).map(key => {
        const name = keys.get(key)?.name ?? key
        return { entry: name, chain: [...(byEntry.get(name)?.chain ?? [])] }
      }),
      missingResults: report.missingResults.length,
      ...(report.flaky?.length && { flaky: report.flaky.length }),
      ...(report.durations && { suiteMs: report.durations.totalMs, selectedSuiteMs: report.durations.selectedMs }),
    }
    record.savedMs = savedMs(run.wallMs, report)
  }
  if (run.compareError) record.compareError = run.compareError
  return record
}

/**
 * Ledger lines, oldest first. A line that is not a record is skipped and counted.
 * @param {string} text
 * @returns {{ records: LedgerRecord[], skipped: number }}
 */
export function parseLedger(text) {
  /** @type {LedgerRecord[]} */
  const records = []
  let skipped = 0
  for (const line of text.split('\n')) {
    if (!line.trim()) continue
    try {
      const value = JSON.parse(line)
      if (value && typeof value === 'object' && value.version === 1 && typeof value.selected === 'number' && typeof value.total === 'number') {
        records.push(value)
      } else skipped++
    } catch {
      skipped++
    }
  }
  return { records, skipped }
}

/**
 * @typedef {{
 *   runs: number, compared: number, window: number, failingRuns: number, failed: number, missed: number,
 *   missRuns: number, caught: number, recall: number | undefined, precision: number | undefined,
 *   selectedShare: number | undefined, savedMs: number, fullMs: number, lastMiss: LedgerRecord | undefined,
 * }} LedgerStats
 */

/**
 * Trailing numbers over the last `window` runs that compared a full run with the selection.
 * Recall is the share of failed tests the selection would have run; precision the share of selected
 * tests that failed, over runs with a failure.
 * @param {readonly LedgerRecord[]} records
 * @param {number} [window]
 * @returns {LedgerStats}
 */
export function aggregate(records, window = 50) {
  const compared = records.filter(record => record.compared).slice(-window)
  let failed = 0, missed = 0, missRuns = 0, failingRuns = 0, selectedInFailing = 0, savedTotal = 0, fullMs = 0, selected = 0, total = 0
  /** @type {LedgerRecord | undefined} */
  let lastMiss
  for (const record of compared) {
    const result = /** @type {Compared} */ (record.compared)
    failed += result.failed
    missed += result.missed.length
    if (result.missed.length) {
      missRuns++
      lastMiss = record
    }
    if (result.failed) {
      failingRuns++
      selectedInFailing += record.selected
    }
    savedTotal += record.savedMs ?? 0
    fullMs += record.wallMs
    selected += record.selected
    total += record.total
  }
  const caught = failed - missed
  return {
    runs: records.length,
    compared: compared.length,
    window,
    failingRuns,
    failed,
    missed,
    missRuns,
    caught,
    recall: failed ? caught / failed : undefined,
    precision: selectedInFailing ? caught / selectedInFailing : undefined,
    selectedShare: total ? selected / total : undefined,
    savedMs: savedTotal,
    fullMs,
    lastMiss,
  }
}

/** @param {number} ms */
export function minutes(ms) {
  const value = ms / 60_000
  return value >= 10 ? `${Math.round(value)} min` : `${value.toFixed(1)} min`
}

/** @param {number | undefined} share */
function percentage(share) {
  return share === undefined ? '—' : `${(Math.floor(share * 1000) / 10).toFixed(1)}%`
}

/**
 * The line that gets the flag flipped, or the one that says why not yet.
 * @param {LedgerStats} stats
 */
export function headlineFor(stats) {
  if (!stats.compared) return 'No full run compared with the selection yet.'
  const runs = `${stats.compared} ${stats.compared === 1 ? 'run' : 'runs'}`
  const saved = stats.fullMs ? ` and would have saved ${minutes(stats.savedMs)} of ${minutes(stats.fullMs)} (${percentage(stats.savedMs / stats.fullMs)})` : ''
  if (!stats.missed) return `**0 misses over ${runs}**: selection would have run every failing test${saved}.`
  return `**${stats.missed} missed ${stats.missed === 1 ? 'failure' : 'failures'} over ${runs}** (in ${stats.missRuns} ${stats.missRuns === 1 ? 'run' : 'runs'})${saved}.`
}

/**
 * The job summary's ledger section.
 * @param {LedgerStats} stats
 */
export function ledgerMarkdown(stats) {
  const lines = ['#### Savings and safety ledger', '', headlineFor(stats)]
  if (stats.compared) {
    lines.push('', '| | Last ' + stats.compared + ' compared runs |', '|---|--:|',
      `| Runs with a failure | ${stats.failingRuns} |`,
      `| Failed tests | ${stats.failed} |`,
      `| Missed (failed, not selected) | ${stats.missed} |`,
      `| Recall | ${percentage(stats.recall)} |`,
      `| Precision | ${percentage(stats.precision)} |`,
      `| Selected share | ${percentage(stats.selectedShare)} |`,
      `| Minutes saved | ${minutes(stats.savedMs)} |`)
  }
  if (stats.lastMiss?.compared) {
    const miss = stats.lastMiss.compared.missed[0]
    if (miss) {
      lines.push('', `Last miss: \`${miss.entry}\` at \`${stats.lastMiss.sha.slice(0, 7)}\`, ${miss.status}` +
        (miss.changed.length ? `, with ${miss.changed.map(path => '`' + path + '`').slice(0, 5).join(', ')}${miss.changed.length > 5 ? ', …' : ''} changed` : '') + '.')
    }
  }
  lines.push('', `<sub>${stats.runs} ${stats.runs === 1 ? 'run' : 'runs'} in the ledger; the table covers the last ${stats.window} that ran everything.</sub>`)
  return lines.join('\n')
}

/**
 * Whether a `full-on` preset matches this run: an event name (`push`, `merge_group`, `schedule`), or
 * a branch name or `prefix/*` glob matched against the ref of a run that is not a pull request.
 * @param {string | undefined} spec comma- or space-separated
 * @param {string | undefined} event GITHUB_EVENT_NAME
 * @param {string | undefined} ref GITHUB_REF_NAME
 * @returns {string} why everything runs, or `''`
 */
export function fullOn(spec, event, ref) {
  const tokens = (spec ?? '').split(/[\s,]+/).filter(Boolean)
  for (const token of tokens) {
    if (event && token === event) return `event ${event}`
  }
  if (!ref || !event || event.startsWith('pull_request')) return ''
  for (const token of tokens) {
    const match = token.endsWith('*') ? ref.startsWith(token.slice(0, -1)) : ref === token
    if (match) return `branch ${ref}`
  }
  return ''
}
