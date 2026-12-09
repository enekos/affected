// @ts-check
// The coverage Action's step: measure coverage, work out which tests the change reaches, and keep one
// pull request comment up to date with both. Inputs arrive as INPUT_* variables; see coverage/action.yml.
// Plain JavaScript: it runs on whatever Node the workflow set up.
import { spawnSync } from 'node:child_process'
import { appendFileSync, readFileSync, realpathSync, statSync } from 'node:fs'
import { delimiter, dirname, extname, join, relative, resolve, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

/**
 * @typedef {import('../src/coverage.ts').CoverageReport} CoverageReport
 * @typedef {import('../src/coverage.ts').CoverageCounter} CoverageCounter
 * @typedef {import('../src/coverage.ts').LineRange} LineRange
 * @typedef {{ name: string, hit: boolean, status: 'affected' | 'unknown' | 'unaffected', hits: string[], chain: string[],
 *   diagnostics: { file?: string, expression?: string }[] }} SelectionEntry
 * @typedef {{ changed: string[], entries: SelectionEntry[] }} Selection
 * @typedef {{ diff?: number, lines?: number, functions?: number, branches?: number }} Minimums
 * @typedef {{ server: string, repository: string, sha: string }} Links
 * @typedef {{
 *   title: string, key: string, coverage: CoverageReport | undefined, selection: Selection | undefined,
 *   selectionError?: string | undefined, mermaid?: string | undefined, minimums: Minimums, failure?: string | undefined,
 *   links?: Links | undefined, prefix?: string, version?: string,
 * }} ReportInput
 */

const DOCS = 'https://enekos.github.io/affected/guides/coverage.html'
/** GitHub refuses comments over 65,536 characters. */
const COMMENT_LIMIT = 65_000
const FILE_ROWS = 50
const WHY_ROWS = 100
const RANGES_SHOWN = 8
const PARTIAL_SHOWN = 3
/** Mermaid stops rendering long before GitHub's comment limit. */
const GRAPH_LIMIT = 30_000
const EMPTY_REPORT = '(empty-report)'
/** Expected with Jest and Vitest, and says nothing about the numbers. */
const READ_WARNING = /^Node's own coverage holds nothing that matches the files here: read the reports/

/**
 * The comment's first line, by which the next run finds it. The key cannot end the HTML comment early.
 * @param {string} key
 */
export function marker(key) {
  return `<!-- affected-coverage:${key.replace(/[<>\r\n]/g, '_').replace(/-{2,}/g, '-')} -->`
}

/**
 * Workflow command text: a message ends at a newline.
 * @param {string} text
 */
function commandData(text) {
  return text.replace(/%/g, '%25').replace(/\r/g, '%0D').replace(/\n/g, '%0A')
}

/**
 * A workflow command property, which also ends at `,` and `:`.
 * @param {string} text
 */
function commandProperty(text) {
  return commandData(text).replace(/:/g, '%3A').replace(/,/g, '%2C')
}

/** @param {CoverageCounter | undefined | null} counter */
export function percent(counter) {
  return counter && counter.total ? (counter.covered / counter.total) * 100 : undefined
}

/**
 * Rounded down, so 99.95% never reads as 100%.
 * @param {number} value
 */
export function formatPercent(value) {
  return `${(Math.floor(value * 10) / 10).toFixed(1)}%`
}

/** @param {CoverageReport} coverage @param {Minimums} minimums */
export function shortfalls(coverage, minimums) {
  /** @type {[string, number | undefined, number | undefined][]} */
  const checks = [
    ['coverage of changed lines', percent(coverage.diff?.lines), minimums.diff],
    ['line coverage', percent(coverage.totals.lines), minimums.lines],
    ['function coverage', percent(coverage.totals.functions), minimums.functions],
    ['branch coverage', percent(coverage.totals.branches), minimums.branches],
  ]
  return checks.flatMap(([name, value, minimum]) =>
    value !== undefined && minimum !== undefined && value < minimum
      ? [`${name} ${formatPercent(value)} is under the minimum ${minimum}%`]
      : [])
}

/** @param {readonly LineRange[]} ranges */
function lineCount(ranges) {
  return ranges.reduce((sum, [start, end]) => sum + end - start + 1, 0)
}

/** @param {string} text */
function code(text) {
  return '`' + text.replace(/`/g, "'").replace(/\|/g, '\\|').replace(/\n/g, ' ') + '`'
}

/** @param {number} count @param {string} one @param {string} [many] */
function plural(count, one, many = `${one}s`) {
  return `${count.toLocaleString('en-US')} ${count === 1 ? one : many}`
}

/** @param {Links | undefined} links @param {string} path @param {number} start @param {number} [end] */
function lineLink(links, path, start, end = start) {
  const label = start === end ? `L${start}` : `L${start}–${end}`
  if (!links) return label
  const anchor = start === end ? `L${start}` : `L${start}-L${end}`
  // Each segment whole: `#` and `?` are file name characters here, not the URL's.
  const href = path.split('/').map(encodeURIComponent).join('/')
  return `[${label}](${links.server}/${links.repository}/blob/${links.sha}/${href}#${anchor})`
}

/** @param {Links | undefined} links @param {string} path @param {readonly LineRange[]} ranges */
function rangeLinks(links, path, ranges) {
  const shown = ranges.slice(0, RANGES_SHOWN).map(([start, end]) => lineLink(links, path, start, end))
  if (ranges.length > RANGES_SHOWN) shown.push(`+${ranges.length - RANGES_SHOWN} more`)
  return shown.join(', ')
}

/**
 * Selection paths are relative to the working directory, coverage paths to the repository root.
 * @param {string} prefix the working directory relative to the root, `''` at the root
 * @param {string} path
 */
function fromRoot(prefix, path) {
  return prefix ? `${prefix}/${path}` : path
}

/**
 * Which tests each changed file reaches.
 * @param {Selection} selection
 * @param {string} prefix
 */
export function blastRadius(selection, prefix = '') {
  /** @type {Map<string, number>} */
  const reached = new Map()
  for (const entry of selection.entries) {
    if (!entry.hit) continue
    for (const path of entry.hits) {
      const key = fromRoot(prefix, path)
      reached.set(key, (reached.get(key) ?? 0) + 1)
    }
  }
  const hit = selection.entries.filter(entry => entry.hit)
  return {
    changed: selection.changed.map(path => fromRoot(prefix, path)),
    reached,
    hit: hit.length,
    total: selection.entries.length,
    unknown: hit.filter(entry => entry.status === 'unknown').length,
  }
}

/**
 * @typedef {{ path: string, tests?: number, measured: string, missing: number, cell: string }} FileRow
 * @param {ReportInput} input
 * @returns {FileRow[]}
 */
function fileRows({ coverage, selection, links, prefix = '' }) {
  const radius = selection && blastRadius(selection, prefix)
  /** @type {Map<string, FileRow>} */
  const rows = new Map()
  const row = (/** @type {string} */ path) => {
    let found = rows.get(path)
    if (!found) {
      found = { path, measured: '', missing: 0, cell: '' }
      if (radius) found.tests = radius.reached.get(path) ?? 0
      rows.set(path, found)
    }
    return found
  }
  for (const file of coverage?.diff?.files ?? []) {
    const entry = row(file.path)
    const missing = lineCount(file.uncovered)
    entry.missing = missing
    if (file.unknown === 'never-loaded') entry.measured = `never loaded · 0 / ${missing}`
    else if (file.unknown === 'stale') entry.measured = `stale report · 0 / ${missing}`
    else entry.measured = `${file.covered} / ${file.covered + missing}`
    const parts = []
    if (file.uncovered.length) parts.push(rangeLinks(links, file.path, file.uncovered))
    // Partly run lines are secondary: a few get links, more just a count.
    if (file.partial.length > PARTIAL_SHOWN) parts.push(`${file.partial.length} partly run`)
    else if (file.partial.length) {
      parts.push(`partly: ${rangeLinks(links, file.path, file.partial.map(line => /** @type {LineRange} */ ([line, line])))}`)
    }
    entry.cell = parts.join(' · ')
  }
  for (const path of coverage?.diff?.unmeasured ?? []) row(path).measured = 'not measured'
  if (radius) {
    for (const path of radius.changed) if ((radius.reached.get(path) ?? 0) > 0) row(path)
  }
  return [...rows.values()].sort((a, b) =>
    b.missing - a.missing || (b.tests ?? 0) - (a.tests ?? 0) || (a.path < b.path ? -1 : a.path > b.path ? 1 : 0))
}

/** @param {ReportInput} input */
function headline({ title, coverage, minimums, failure }) {
  if (!coverage) return `### ⚠️ ${title}: no report`
  const diff = percent(coverage.diff?.lines)
  const short = shortfalls(coverage, minimums)
  const icon = failure || short.length ? '❌' : Object.values(minimums).some(value => value !== undefined) ? '✅' : '📊'
  if (!coverage.diff) return `### ${icon} ${title}: ${formatPercent(percent(coverage.totals.lines) ?? 100)} of lines`
  if (diff === undefined) return `### ${icon} ${title}: no executable line changed`
  return `### ${icon} ${title}: ${formatPercent(diff)} of changed lines ran`
}

/** @param {ReportInput} input */
function totalsTable({ coverage, minimums }) {
  if (!coverage) return ''
  const showMinimum = Object.values(minimums).some(value => value !== undefined)
  /** @type {[string, CoverageCounter | undefined, number | undefined][]} */
  const rows = [
    ['Changed lines', coverage.diff?.lines, minimums.diff],
    ['Lines', coverage.totals.lines, minimums.lines],
    ['Functions', coverage.totals.functions, minimums.functions],
    ['Branches', coverage.totals.branches, minimums.branches],
  ]
  const lines = [showMinimum ? '| | Ran | Coverage | Minimum |' : '| | Ran | Coverage |', showMinimum ? '|---|--:|--:|--:|' : '|---|--:|--:|']
  for (const [name, counter, minimum] of rows) {
    if (!counter) continue
    const value = percent(counter)
    const shown = value === undefined ? '—' : formatPercent(value)
    let cells = `| ${name} | ${counter.covered.toLocaleString('en-US')} / ${counter.total.toLocaleString('en-US')} | ${shown} |`
    if (showMinimum) {
      cells += minimum === undefined ? ' |' : ` ${minimum}% ${value === undefined || value >= minimum ? '✅' : '❌'} |`
    }
    lines.push(cells)
  }
  return lines.join('\n')
}

/** @param {ReportInput} input @param {number} [listed] how many changed files get a row */
function radiusSection(input, listed = FILE_ROWS) {
  const { selection, selectionError, coverage, prefix = '' } = input
  const lines = ['#### Blast radius', '']
  if (selection) {
    const radius = blastRadius(selection, prefix)
    const share = radius.total ? ` (${formatPercent((radius.hit / radius.total) * 100)})` : ''
    const reaching = radius.changed.filter(path => radius.reached.has(path)).length
    lines.push(`The change reaches **${radius.hit.toLocaleString('en-US')} of ${plural(radius.total, 'test')}**${share} ` +
      `through ${reaching.toLocaleString('en-US')} of its ${plural(radius.changed.length, 'changed file')}.` +
      (radius.unknown ? ` ${plural(radius.unknown, 'test')} with incomplete analysis ${radius.unknown === 1 ? 'is' : 'are'} counted in.` : ''))
  } else if (selectionError) {
    lines.push(`Not worked out: ${selectionError}`)
  }
  const rows = fileRows(input)
  if (rows.length) {
    const tests = Boolean(selection)
    lines.push('', tests ? '| Changed file | Tests | Changed lines ran | Not run |' : '| Changed file | Changed lines ran | Not run |',
      tests ? '|---|--:|--:|---|' : '|---|--:|---|')
    for (const row of rows.slice(0, listed)) {
      // A changed file with code that no test reaches is the finding worth seeing first.
      const reach = row.tests === 0 && row.missing ? '0 ⚠️' : row.tests?.toLocaleString('en-US') ?? ''
      lines.push(tests
        ? `| ${code(row.path)} | ${reach} | ${row.measured || '—'} | ${row.cell} |`
        : `| ${code(row.path)} | ${row.measured || '—'} | ${row.cell} |`)
    }
    const more = rows.length - Math.min(rows.length, listed)
    if (more) lines.push(tests ? `| … | | | ${more} more files |` : `| … | | ${more} more files |`)
  }
  if (selection && coverage?.diff) {
    const inTable = new Set(rows.map(row => row.path))
    const rest = selection.changed.filter(path => !inTable.has(fromRoot(prefix, path))).length
    if (rest) lines.push('', `${plural(rest, 'other changed file')}: no test reaches ${rest === 1 ? 'it' : 'them'} and no report measures ${rest === 1 ? 'it' : 'them'}.`)
  }
  return lines.join('\n')
}

/** @param {string} summary @param {string} body */
function details(summary, body) {
  return `<details><summary>${summary}</summary>\n\n${body}\n\n</details>`
}

/** @param {ReportInput} input */
function whySection({ selection }) {
  const hit = selection?.entries.filter(entry => entry.hit) ?? []
  if (!hit.length) return ''
  const lines = ['| Test | Reached through |', '|---|---|']
  for (const entry of hit.slice(0, WHY_ROWS)) {
    const why = entry.status === 'unknown'
      ? `incomplete analysis: ${code(entry.diagnostics[0]?.expression ?? '')} in ${code(entry.diagnostics[0]?.file ?? '')}`
      : [...entry.chain].reverse().map(code).join(' → ')
    lines.push(`| ${code(entry.name)} | ${why} |`)
  }
  if (hit.length > WHY_ROWS) lines.push(`| … | ${hit.length - WHY_ROWS} more |`)
  return details(hit.length === 1 ? 'Why this test' : `Why these ${plural(hit.length, 'test')}`, lines.join('\n'))
}

/** @param {ReportInput} input */
function uncalledSection({ coverage, links }) {
  const changed = new Set(coverage?.diff?.files.map(file => file.path) ?? [])
  const lines = []
  for (const file of coverage?.files ?? []) {
    if (!changed.has(file.path)) continue
    for (const fn of file.uncalled) {
      // Vitest's stand-in for a file no test loaded, not a function.
      if (fn.name === EMPTY_REPORT) continue
      lines.push(`- ${code(fn.name)} in ${code(file.path)} ${lineLink(links, file.path, fn.line)}`)
    }
  }
  if (!lines.length) return ''
  return details(`${plural(lines.length, 'function')} in changed files never called`, lines.join('\n'))
}

/** @param {ReportInput} input */
function notesSection({ coverage }) {
  const warnings = coverage?.warnings.filter(warning => !READ_WARNING.test(warning)) ?? []
  const stale = coverage?.files.filter(file => file.stale) ?? []
  const lines = warnings.map(warning => `- ${warning}`)
  for (const file of stale.slice(0, 20)) lines.push(`- ${code(file.path)}: ${file.stale}`)
  if (stale.length > 20) lines.push(`- ${stale.length - 20} more stale files`)
  return lines.length ? details('Notes', lines.join('\n')) : ''
}

/** @param {ReportInput} input */
function footer({ coverage, links, version }) {
  const parts = []
  if (coverage?.diff) parts.push(`compared with ${code(coverage.diff.base)}`)
  if (links) parts.push(`at ${code(links.sha.slice(0, 7))}`)
  if (coverage) parts.push(`${plural(coverage.files.length, 'file')} from ${plural(coverage.inputs.length, 'report')}`)
  parts.push(`[affected coverage](${DOCS})${version ? ` ${version}` : ''}`)
  return `<sub>${parts.join(' · ')}</sub>`
}

/**
 * The comment: a headline, the totals, the blast radius, then folded detail.
 * @param {ReportInput} input
 */
export function renderReport(input) {
  const required = [marker(input.key), headline(input)]
  if (input.failure) required.push(`> [!CAUTION]\n> ${input.failure}`)
  if (input.coverage) {
    const short = shortfalls(input.coverage, input.minimums)
    if (short.length) required.push(short.map(text => `- ${text[0]?.toUpperCase()}${text.slice(1)}`).join('\n'))
  }
  required.push(totalsTable(input))
  const optional = [whySection(input), uncalledSection(input), notesSection(input)]
  if (input.mermaid && input.mermaid.length < GRAPH_LIMIT) optional.splice(1, 0, details('Impact diagram', input.mermaid.trim()))
  const tail = footer(input)
  const join = (/** @type {string[]} */ parts) => parts.filter(Boolean).join('\n\n') + '\n'
  let listed = FILE_ROWS
  let body = join([...required, radiusSection(input, listed), ...optional, tail])
  // Fold away detail from the end, then list fewer files, until it fits.
  while (body.length > COMMENT_LIMIT && optional.length) {
    optional.pop()
    body = join([...required, radiusSection(input, listed), ...optional, tail])
  }
  while (body.length > COMMENT_LIMIT && listed > 0) {
    listed = Math.floor(listed / 2)
    body = join([...required, radiusSection(input, listed), tail])
  }
  if (body.length <= COMMENT_LIMIT) return body
  const cut = '\n\n…cut to fit a comment.\n\n'
  return body.slice(0, Math.max(0, COMMENT_LIMIT - cut.length - tail.length - 1)) + cut + tail + '\n'
}

/**
 * `::warning` commands for changed lines no test ran.
 * @param {CoverageReport} coverage
 */
export function annotations(coverage) {
  const lines = []
  for (const file of coverage.diff?.files ?? []) {
    const message = file.unknown === 'never-loaded' ? 'No test loaded this file'
      : file.unknown === 'stale' ? 'The coverage report describes an older version of this file'
        : undefined
    const path = commandProperty(file.path)
    if (message) {
      lines.push(`::warning file=${path},title=Not covered::${message}`)
      continue
    }
    for (const [start, end] of file.uncovered) {
      lines.push(`::warning file=${path},line=${start},endLine=${end},title=Not covered::Changed ${start === end ? 'line' : 'lines'} no test ran`)
    }
  }
  return lines
}

/** The login that comments under the token GitHub Actions gives a workflow. */
const ACTIONS_BOT = 'github-actions[bot]'

/**
 * Updates this key's comment on the pull request, or adds it. Only a comment the token's own identity
 * wrote counts: anyone can start a comment with the marker.
 * @param {{ api: string, repository: string, issue: number, token: string, key: string, body: string,
 *   fetch?: typeof globalThis.fetch }} options
 * @returns {Promise<string>} the comment's URL
 */
export async function upsertComment({ api, repository, issue, token, key, body, fetch = globalThis.fetch }) {
  const headers = {
    accept: 'application/vnd.github+json',
    authorization: `Bearer ${token}`,
    'content-type': 'application/json',
    'user-agent': 'enekos/affected',
    'x-github-api-version': '2022-11-28',
  }
  /** @param {string} url @param {RequestInit} [init] */
  const call = async (url, init) => {
    const response = await fetch(url, { ...init, headers })
    if (!response.ok) throw new Error(`${init?.method ?? 'GET'} ${url}: ${response.status} ${await response.text()}`)
    return /** @type {Promise<any>} */ (response.json())
  }
  const tag = marker(key)
  // A workflow's own token cannot read `/user`: its comments are the Actions bot's.
  /** @type {string} */
  let author = ACTIONS_BOT
  try {
    const user = await call(`${api}/user`)
    if (typeof user?.login === 'string') author = user.login
  } catch {}
  /** @param {{ user?: { login?: string, type?: string } | null }} comment */
  const ours = comment => comment.user?.login === author && (author !== ACTIONS_BOT || comment.user?.type === 'Bot')
  /** @type {{ id: number } | undefined} */
  let existing
  // Past 50 pages of 100, add a new comment rather than page on.
  for (let page = 1; !existing && page <= 50; page++) {
    /** @type {{ id: number, body?: string, user?: { login?: string, type?: string } | null }[]} */
    const comments = await call(`${api}/repos/${repository}/issues/${issue}/comments?per_page=100&page=${page}`)
    existing = comments.find(comment => comment.body?.startsWith(tag) && ours(comment))
    if (comments.length < 100) break
  }
  const comment = existing
    ? await call(`${api}/repos/${repository}/issues/comments/${existing.id}`, { method: 'PATCH', body: JSON.stringify({ body }) })
    : await call(`${api}/repos/${repository}/issues/${issue}/comments`, { method: 'POST', body: JSON.stringify({ body }) })
  return comment.html_url
}

/** @param {string | undefined} text */
function words(text) {
  return (text ?? '').split(/\s+/).filter(Boolean)
}

/** @param {string | undefined} text @param {string} name */
function minimum(text, name) {
  if (!text) return undefined
  const value = Number(text.replace(/%$/, ''))
  if (!(value >= 0 && value <= 100)) throw new Error(`${name} takes a percentage from 0 to 100, not '${text}'`)
  return value
}

/** @param {string} text */
function parseJson(text) {
  try {
    return text.trim() ? JSON.parse(text) : undefined
  } catch {
    return undefined
  }
}

/** Characters cmd.exe treats specially; each is escaped with `^`. */
const CMD_META = /([()\][%!^"`<>&|;, *?])/g
/** npm and pnpm shims in node_modules/.bin, which run the command line through cmd.exe a second time. */
const CMD_SHIM = /node_modules[\\/]\.bin[\\/][^\\/]+\.cmd$/i

/** @param {string} arg @param {boolean} shim */
function quoteCmdArgument(arg, shim) {
  const quoted = `"${arg.replace(/(\\*)"/g, '$1$1\\"').replace(/(\\*)$/, '$1$1')}"`.replace(CMD_META, '^$1')
  return shim ? quoted.replace(CMD_META, '^$1') : quoted
}

/** @param {string} path */
function isFile(path) {
  try {
    return statSync(path).isFile()
  } catch {
    return false
  }
}

/**
 * How to start `program` without a shell interpreting its arguments: on Windows a .cmd or .bat shim
 * (npx, pnpm) runs through cmd.exe with every argument quoted. A copy of src/spawn.ts's spawnCommand,
 * since this script runs without a build; test/coverage-action.test.ts keeps the two in step.
 * @param {string} program @param {readonly string[]} args
 * @param {NodeJS.Platform} [platform] @param {NodeJS.ProcessEnv} [env] @param {(path: string) => boolean} [exists]
 * @returns {{ file: string, args: readonly string[], windowsVerbatimArguments: boolean }}
 */
export function spawnCommand(program, args, platform = process.platform, env = process.env, exists = isFile) {
  if (platform !== 'win32') return { file: program, args, windowsVerbatimArguments: false }
  const extensions = (env.PATHEXT ?? '.COM;.EXE;.BAT;.CMD').split(';').filter(Boolean)
  /** @param {string} path */
  const candidates = path => [...(extname(path) ? [path] : []), ...extensions.map(ext => path + ext)]
  const dirs = /[\\/:]/.test(program) ? [] : (env.PATH ?? env.Path ?? '').split(delimiter).filter(Boolean)
  const resolved = /[\\/:]/.test(program)
    ? candidates(program).find(exists)
    : dirs.map(dir => candidates(join(dir, program)).find(exists)).find(Boolean)
  if (!resolved || !/\.(cmd|bat)$/i.test(resolved)) return { file: resolved ?? program, args, windowsVerbatimArguments: false }
  const shim = CMD_SHIM.test(resolved)
  const line = [resolved.replace(CMD_META, '^$1'), ...args.map(arg => quoteCmdArgument(arg, shim))].join(' ')
  return { file: env.ComSpec ?? 'cmd.exe', args: ['/d', '/s', '/c', `"${line}"`], windowsVerbatimArguments: true }
}

/**
 * @param {string[]} command
 * @param {string[]} args
 * @param {{ stderr?: boolean }} [options]
 */
function cli(command, args, { stderr = true } = {}) {
  const [program, ...rest] = command
  if (!program) throw new Error('no affected command')
  // No shell: arguments reach the CLI as they are, on Windows too.
  const start = spawnCommand(program, [...rest, ...args])
  return spawnSync(start.file, start.args, {
    encoding: 'utf8',
    maxBuffer: 1 << 30,
    stdio: ['inherit', 'pipe', stderr ? 'inherit' : 'pipe'],
    windowsVerbatimArguments: start.windowsVerbatimArguments,
  })
}

/** @param {string} variable @param {string} text */
function append(variable, text) {
  const file = process.env[variable]
  if (file) appendFileSync(file, text)
}

/** @param {string} path */
function real(path) {
  try {
    return realpathSync(path)
  } catch {
    return path
  }
}

async function main() {
  const env = process.env
  const here = dirname(fileURLToPath(import.meta.url))
  const actionRoot = resolve(here, '..')
  const minimums = /** @type {Minimums} */ (Object.fromEntries(Object.entries({
    diff: minimum(env.INPUT_MIN_DIFF, 'min-diff'),
    lines: minimum(env.INPUT_MIN_LINES, 'min-lines'),
    functions: minimum(env.INPUT_MIN_FUNCTIONS, 'min-functions'),
    branches: minimum(env.INPUT_MIN_BRANCHES, 'min-branches'),
  }).filter(([, value]) => value !== undefined)))
  if (env.INPUT_RUN && env.INPUT_REPORTS) throw new Error('set run or reports, not both')

  const base = spawnSync('bash', [resolve(here, 'base.sh')], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }).stdout.trim() || 'auto'
  const version = env.INPUT_VERSION || JSON.parse(readFileSync(resolve(actionRoot, 'package.json'), 'utf8')).version
  const affected = env.AFFECTED_BIN ? words(env.AFFECTED_BIN) : ['npx', '--yes', `@enekos/affected@${version}`]
  const root = real(spawnSync('git', ['rev-parse', '--show-toplevel'], { encoding: 'utf8' }).stdout.trim() || process.cwd())
  const prefix = relative(root, real(process.cwd())).split(sep).join('/')

  // The blast radius comes first, so nothing the tests write can count as a change.
  /** @type {Selection | undefined} */
  let selection
  let selectionError
  let mermaid
  const mode = env.INPUT_SELECTION || 'tests'
  if (mode !== 'none') {
    const args = [...(mode === 'tests' ? ['tests'] : []), '--base', base, '--committed', ...words(env.INPUT_SELECTION_ARGS)]
    const result = cli(affected, [...args, '--json'], { stderr: false })
    selection = result.status === 0 ? parseJson(result.stdout) : undefined
    if (!selection) {
      selectionError = (result.stderr || result.error?.message || `exit ${result.status}`).trim().split('\n')[0]
      console.log(`::warning title=affected::${commandData(`the blast radius failed: ${selectionError}`)}`)
    } else if (env.INPUT_GRAPH !== 'false') {
      const graph = cli(affected, [...args, '--graph', 'mermaid'], { stderr: false })
      if (graph.status === 0) mermaid = graph.stdout
    }
  }

  // The minimums are held here, so the exit code is the test command's alone.
  const coverageArgs = ['coverage', '--json', '--base', base, '--committed', ...words(env.INPUT_COVERAGE_ARGS)]
  if (env.INPUT_RUN) coverageArgs.push('--', 'bash', '-c', env.INPUT_RUN)
  else coverageArgs.push(...words(env.INPUT_REPORTS))
  const measured = cli(affected, coverageArgs)
  /** @type {CoverageReport | undefined} */
  const coverage = parseJson(measured.stdout)
  const code = measured.status ?? 1
  const short = coverage ? shortfalls(coverage, minimums) : []
  let failure
  if (!coverage) {
    failure = code === 0 ? 'affected coverage printed no report.' : `${env.INPUT_RUN ? 'The test command' : 'affected coverage'} failed (exit ${code}) before a report was written. See the job log.`
  } else if (code !== 0) {
    failure = `${env.INPUT_RUN ? 'The test command' : 'affected coverage'} failed (exit ${code}). The numbers cover the tests that ran.`
  }
  for (const text of short) console.log(`::error title=affected::${commandData(text)}`)

  const event = env.GITHUB_EVENT_PATH ? parseJson(readFileSync(env.GITHUB_EVENT_PATH, 'utf8')) : undefined
  // The commit the diff was taken at: on a pull request, the merge commit, not the branch's head.
  const sha = spawnSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).stdout?.trim() || env.GITHUB_SHA
  const links = env.GITHUB_REPOSITORY && sha
    ? { server: env.GITHUB_SERVER_URL || 'https://github.com', repository: env.GITHUB_REPOSITORY, sha }
    : undefined
  const body = renderReport({
    title: env.INPUT_TITLE || 'Coverage', key: env.INPUT_KEY || 'default', coverage, selection, selectionError,
    mermaid, minimums, failure, links, prefix, version,
  })

  if (env.INPUT_SUMMARY !== 'false') append('GITHUB_STEP_SUMMARY', body)
  if (coverage && env.INPUT_ANNOTATIONS !== 'false') for (const line of annotations(coverage)) console.log(line)

  let url = ''
  const issue = Number(env.INPUT_PULL_REQUEST || event?.pull_request?.number || event?.issue?.number || 0)
  if (env.INPUT_COMMENT !== 'false' && issue && env.INPUT_TOKEN && env.GITHUB_REPOSITORY) {
    try {
      url = await upsertComment({
        api: env.GITHUB_API_URL || 'https://api.github.com', repository: env.GITHUB_REPOSITORY, issue,
        token: env.INPUT_TOKEN, key: env.INPUT_KEY || 'default', body,
      })
      console.log(`affected: comment ${url}`)
    } catch (error) {
      // A pull request from a fork gets a read-only token: the report stays in the job summary.
      console.log(`::warning title=affected::${commandData(`could not comment on #${issue}: ${error instanceof Error ? error.message : String(error)}`)}`)
    }
  }

  const value = (/** @type {CoverageCounter | undefined} */ counter) => {
    const p = percent(counter)
    return p === undefined ? '' : String(Math.floor(p * 10) / 10)
  }
  const radius = selection && blastRadius(selection, prefix)
  append('GITHUB_OUTPUT', [
    `diff=${value(coverage?.diff?.lines)}`,
    `lines=${value(coverage?.totals.lines)}`,
    `functions=${value(coverage?.totals.functions)}`,
    `branches=${value(coverage?.totals.branches)}`,
    `tests-hit=${radius?.hit ?? ''}`,
    `tests-total=${radius?.total ?? ''}`,
    `comment-url=${url}`,
  ].join('\n') + '\n')
  process.exitCode = coverage ? code || (short.length ? 1 : 0) : code || 1
}

if (process.argv[1] && real(process.argv[1]) === real(fileURLToPath(import.meta.url))) {
  main().catch(error => {
    console.log(`::error title=affected::${commandData(error instanceof Error ? error.message : String(error))}`)
    process.exitCode = 2
  })
}
