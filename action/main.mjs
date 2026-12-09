// @ts-check
// The Action's step when it does more than select: `mode: shadow` and `full-on` run everything and
// compare the runner's report with what the selection would have run; `ledger` keeps one line per run;
// `comment` keeps a blast-radius comment on the pull request. run.sh hands over the CLI, its arguments
// and the command; inputs arrive as INPUT_* variables, see action.yml.
import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { append, cli, code, commandData, commentTag, details, parseJson, plural, real, upsertOwnComment } from './github.mjs'
import { aggregate, buildRecord, fullOn, headlineFor, ledgerMarkdown, minutes, parseLedger } from './ledger.mjs'

/**
 * @typedef {import('./ledger.mjs').Selection} Selection
 * @typedef {import('./ledger.mjs').LedgerRecord} LedgerRecord
 * @typedef {import('./ledger.mjs').LedgerStats} LedgerStats
 * @typedef {import('./ledger.mjs').ShadowReport} ShadowReport
 */

const DOCS = 'https://enekos.github.io/affected/guides/ci.html#prove-it-before-skipping'
/** GitHub refuses comments over 65,536 characters. */
const COMMENT_LIMIT = 65_000
const ROWS = 100
const MODES = ['select', 'shadow', 'order']

/**
 * The pull request comment: what the change reaches and why, what is uncertain, and in a full run what
 * selection would have skipped and missed.
 * @param {{ key: string, selection: Selection | undefined, record: LedgerRecord, stats?: LedgerStats | undefined,
 *   version?: string }} input
 */
export function renderComment({ key, selection, record, stats, version }) {
  const lines = [commentTag('affected-tests', key)]
  const total = record.total
  if (!selection) {
    lines.push('### ⚠️ affected: no selection', '', 'The analysis failed, so every test ran. See the job log.')
  } else {
    const hit = selection.entries.filter(entry => entry.hit)
    const share = total ? ` (${(Math.floor((hit.length / total) * 1000) / 10).toFixed(1)}%)` : ''
    lines.push(`### affected: ${hit.length.toLocaleString('en-US')} of ${plural(total, 'test')} reached${share}`, '',
      `${plural(selection.changed.length, 'changed file')}, compared with ${code(record.base)}.`)
  }
  const compared = record.compared
  if (record.full) {
    lines.push('')
    if (compared) {
      const saved = record.savedMs ?? 0
      lines.push(`**Shadow run** (${record.fullReason ?? 'mode: shadow'}): every test ran in ${minutes(record.wallMs)}; ` +
        `the selection would have skipped ${minutes(saved)}.`)
      if (compared.missed.length) {
        lines.push('', `> [!CAUTION]\n> ${plural(compared.missed.length, 'failing test')} the selection would have skipped:`)
        for (const miss of compared.missed.slice(0, 20)) lines.push(`> - ${code(miss.entry)} (${miss.status}${miss.reason ? `: ${miss.reason}` : ''})`)
      } else if (compared.failed) {
        lines.push('', `The selection would have run all ${plural(compared.failed, 'failing test')}.`)
      }
    } else {
      lines.push(`**Full run** (${record.fullReason ?? 'mode: shadow'}): not compared${record.compareError ? `: ${record.compareError}` : ''}.`)
    }
  }
  if (selection) {
    const hit = selection.entries.filter(entry => entry.hit && entry.status !== 'unknown')
      .sort((a, b) => a.chain.length - b.chain.length || (a.name < b.name ? -1 : 1))
    if (hit.length) {
      const rows = ['| Test | Shortest chain from the change |', '|---|---|']
      for (const entry of hit.slice(0, ROWS)) rows.push(`| ${code(entry.name)} | ${[...entry.chain].reverse().map(code).join(' → ')} |`)
      if (hit.length > ROWS) rows.push(`| … | ${hit.length - ROWS} more |`)
      lines.push('', details(hit.length === 1 ? 'Why this test' : `Why these ${plural(hit.length, 'test')}`, rows.join('\n')))
    }
    const uncertain = selection.entries.filter(entry => entry.status === 'unknown')
    if (uncertain.length) {
      const rows = ['| Test | Selected | Why it is uncertain |', '|---|---|---|']
      for (const entry of uncertain.slice(0, ROWS)) {
        const d = entry.diagnostics?.[0]
        const why = entry.reason ?? (d ? `${code(d.expression ?? '')} in ${code(d.file ?? '')}` : 'incomplete analysis')
        rows.push(`| ${code(entry.name)} | ${entry.hit ? 'yes' : 'no'} | ${why} |`)
      }
      if (uncertain.length > ROWS) rows.push(`| … | | ${uncertain.length - ROWS} more |`)
      lines.push('', details(`${plural(uncertain.length, 'uncertain test')}`, rows.join('\n')))
    }
  }
  if (stats?.compared) lines.push('', headlineFor(stats))
  lines.push('', `<sub>at ${code(record.sha.slice(0, 7))} · [affected](${DOCS})${version ? ` ${version}` : ''}</sub>`)
  const body = lines.join('\n') + '\n'
  if (body.length <= COMMENT_LIMIT) return body
  const cut = '\n\n…cut to fit a comment.\n'
  return body.slice(0, COMMENT_LIMIT - cut.length) + cut
}

/**
 * The job summary's shadow section.
 * @param {LedgerRecord} record
 */
export function shadowMarkdown(record) {
  const lines = ['#### Shadow comparison', '']
  const compared = record.compared
  if (!compared) {
    lines.push(`Everything ran (${record.fullReason ?? 'mode: shadow'}) but was not compared${record.compareError ? `: ${record.compareError}` : ''}.`)
    return lines.join('\n')
  }
  lines.push(`Everything ran (${record.fullReason ?? 'mode: shadow'}) in ${minutes(record.wallMs)}. Selection would have run ` +
    `${record.selected} of ${plural(record.total, 'test')} and skipped about ${minutes(record.savedMs ?? 0)}.`, '')
  if (compared.missed.length) {
    lines.push(`❌ ${plural(compared.missed.length, 'failing test')} the selection would have skipped:`, '')
    for (const miss of compared.missed) {
      lines.push(`- ${code(miss.entry)}: ${miss.status}${miss.reason ? ` (${miss.reason})` : ''}; no chain from ` +
        (miss.changed.length ? miss.changed.slice(0, 5).map(code).join(', ') + (miss.changed.length > 5 ? ', …' : '') : 'the change'))
    }
  } else {
    lines.push(compared.failed ? `✅ All ${plural(compared.failed, 'failing test')} would have run.` : '✅ No test failed.')
  }
  for (const caught of compared.caught.slice(0, 20)) {
    lines.push(`- caught ${code(caught.entry)}${caught.chain.length ? ` via ${[...caught.chain].reverse().map(code).join(' → ')}` : ''}`)
  }
  if (compared.missingResults) lines.push('', `${plural(compared.missingResults, 'test')} had no result in the report.`)
  return lines.join('\n')
}

/** @param {readonly string[]} args @param {{ input?: string, env?: NodeJS.ProcessEnv }} [options] */
function git(args, options = {}) {
  return spawnSync('git', args, { encoding: 'utf8', input: options.input, env: options.env ?? process.env, stdio: ['pipe', 'pipe', 'pipe'] })
}

/** Commits as the Actions bot unless the workflow configured someone. */
function botEnv() {
  const name = 'github-actions[bot]'
  const email = '41898282+github-actions[bot]@users.noreply.github.com'
  return {
    ...process.env,
    GIT_AUTHOR_NAME: process.env.GIT_AUTHOR_NAME || name, GIT_AUTHOR_EMAIL: process.env.GIT_AUTHOR_EMAIL || email,
    GIT_COMMITTER_NAME: process.env.GIT_COMMITTER_NAME || name, GIT_COMMITTER_EMAIL: process.env.GIT_COMMITTER_EMAIL || email,
  }
}

/**
 * Appends `line` to `file` on `branch` of origin, without touching the checkout: fetch the branch tip,
 * write a commit on top of it with git plumbing, push, and on a race start over from the new tip.
 * @param {string} branch @param {string} file @param {string} line
 * @returns {string} the ledger after the append
 */
export function appendToBranch(branch, file, line, attempts = 5) {
  const ref = `refs/affected-ledger/${branch}`
  let lastError = ''
  for (let attempt = 0; attempt < attempts; attempt++) {
    const listed = git(['ls-remote', '--heads', 'origin', `refs/heads/${branch}`])
    if (listed.status !== 0) throw new Error(`cannot reach origin: ${listed.stderr.trim()}`)
    let parent = ''
    let old = ''
    /** @type {string[]} */
    let tree = []
    if (listed.stdout.trim()) {
      const fetched = git(['fetch', '--no-tags', '--quiet', '--depth=1', 'origin', `+refs/heads/${branch}:${ref}`])
      if (fetched.status !== 0) throw new Error(`cannot fetch ${branch}: ${fetched.stderr.trim()}`)
      parent = git(['rev-parse', ref]).stdout.trim()
      const shown = git(['show', `${parent}:${file}`])
      if (shown.status === 0) old = shown.stdout
      tree = git(['ls-tree', parent]).stdout.split('\n').filter(entry => entry && entry.split('\t')[1] !== file)
    }
    const text = (old && !old.endsWith('\n') ? old + '\n' : old) + line
    const blob = git(['hash-object', '-w', '--stdin'], { input: text }).stdout.trim()
    const treeId = git(['mktree'], { input: [...tree, `100644 blob ${blob}\t${file}`].join('\n') + '\n' }).stdout.trim()
    const commit = git(['commit-tree', treeId, ...(parent ? ['-p', parent] : []), '-m', 'affected ledger'], { env: botEnv() })
    if (commit.status !== 0) throw new Error(`cannot commit the ledger: ${commit.stderr.trim()}`)
    const pushed = git(['push', '--quiet', 'origin', `${commit.stdout.trim()}:refs/heads/${branch}`])
    if (pushed.status === 0) return text
    lastError = pushed.stderr.trim()
  }
  throw new Error(`cannot push ${branch}: ${lastError}`)
}

/** @param {string[]} argv `<n> cli… <m> args… command…` */
function parseArgv(argv) {
  const take = () => {
    const count = Number(argv.shift())
    if (!Number.isInteger(count) || count < 0) throw new Error('main.mjs: bad arguments')
    return argv.splice(0, count)
  }
  const affected = take()
  const args = take()
  return { affected, args, command: argv }
}

async function main() {
  const env = process.env
  const { affected, args, command } = parseArgv(process.argv.slice(2))
  const mode = env.INPUT_MODE || 'select'
  if (!MODES.includes(mode)) throw new Error(`mode takes ${MODES.join(', ')}, not '${mode}'`)
  const fullReason = command.length ? fullOn(env.INPUT_FULL_ON, env.GITHUB_EVENT_NAME, env.GITHUB_REF_NAME) : ''
  if (mode === 'shadow' && !command.length) throw new Error('mode: shadow needs a run command')
  const full = mode === 'shadow' || Boolean(fullReason)
  const summary = env.INPUT_SUMMARY !== 'false'
  const wantComment = env.INPUT_COMMENT === 'true'
  const ledgerPath = env.INPUT_LEDGER || (env.INPUT_LEDGER_BRANCH ? 'affected-ledger.jsonl' : '')
  const base = env.AFFECTED_ACTION_BASE || 'auto'
  const github = ['--github-output', ...(summary ? ['--github-summary'] : [])]

  // The selection with its chains, before anything runs. In a full run it also writes the outputs.
  /** @type {Selection | undefined} */
  let selection
  if (full || wantComment || ledgerPath) {
    const analysis = cli(affected, [...args, '--json', ...(full ? github : [])])
    selection = analysis.status === 0 ? parseJson(analysis.stdout) : undefined
    if (!selection) console.log(`::warning title=affected::${commandData('the analysis failed; see the log above')}`)
  }

  const scratch = mkdtempSync(join(env.RUNNER_TEMP || tmpdir(), 'affected-'))
  const plan = join(scratch, 'plan.json')
  const results = env.INPUT_RESULTS ? resolve(env.INPUT_RESULTS) : ''
  // A report left by an earlier run must not pass for this one.
  if (full && results) rmSync(results, { force: true })

  const runArgs = full
    ? [...args, '--shadow-out', plan, '--', ...command]
    : [...args, ...github, ...(command.length ? [...(mode === 'order' ? ['--order'] : []), '--', ...command] : [])]
  if (fullReason) console.error(`affected: full-on matched ${fullReason}; running everything`)
  const started = Date.now()
  const ran = cli(affected, runArgs, { stdout: true })
  const wallMs = Date.now() - started
  const exitCode = ran.status ?? 1

  /** @type {ShadowReport | undefined} */
  let report
  let compareError
  /** @type {{ runner?: string, entries: import('./ledger.mjs').PlanEntry[] } | undefined} */
  let planned
  if (full) {
    planned = existsSync(plan) ? parseJson(readFileSync(plan, 'utf8')) : undefined
    if (!results) compareError = 'set `results` to the JSON report the run command writes'
    else if (!planned) compareError = 'the analysis failed, so there was nothing to compare'
    else if (!existsSync(results)) compareError = `the run wrote no ${code(env.INPUT_RESULTS ?? '')}`
    else {
      const compared = cli(affected, ['--compare-shadow', plan, '--results', results], { stderr: false })
      report = parseJson(compared.stdout)
      if (!report) compareError = (compared.stderr || `exit ${compared.status}`).trim().split('\n')[0]?.replace(/^affected: /, '')
    }
    if (compareError) console.log(`::warning title=affected::${commandData(`shadow comparison skipped: ${compareError}`)}`)
  }
  rmSync(scratch, { recursive: true, force: true })

  const sha = git(['rev-parse', 'HEAD']).stdout.trim() || env.GITHUB_SHA || ''
  const record = buildRecord({
    sha, base, mode: /** @type {LedgerRecord['mode']} */ (mode), full, ...(fullReason && { fullReason }),
    ...(env.GITHUB_EVENT_NAME && { event: env.GITHUB_EVENT_NAME }), ...(env.GITHUB_REF_NAME && { ref: env.GITHUB_REF_NAME }),
    ...(selection && { selection }), ...(planned && { plan: planned }), ...(report && { report }),
    ...(compareError && { compareError }), wallMs, exitCode,
  })
  for (const miss of record.compared?.missed ?? []) {
    console.log(`::warning title=affected missed a failure::${commandData(`${miss.entry} failed, and the selection would have skipped it (${miss.status})`)}`)
  }

  /** @type {LedgerStats | undefined} */
  let stats
  if (ledgerPath) {
    const line = JSON.stringify(record) + '\n'
    let text
    try {
      if (env.INPUT_LEDGER_BRANCH) {
        text = appendToBranch(env.INPUT_LEDGER_BRANCH, basename(ledgerPath), line)
        mkdirSync(dirname(resolve(ledgerPath)), { recursive: true })
        writeFileSync(ledgerPath, text)
      } else {
        mkdirSync(dirname(resolve(ledgerPath)), { recursive: true })
        const old = existsSync(ledgerPath) ? readFileSync(ledgerPath, 'utf8') : ''
        text = (old && !old.endsWith('\n') ? old + '\n' : old) + line
        writeFileSync(ledgerPath, text)
      }
    } catch (error) {
      // A pull request from a fork cannot push: the run still counts in its own summary.
      console.log(`::warning title=affected::${commandData(`could not write the ledger: ${error instanceof Error ? error.message : String(error)}`)}`)
      text = line
    }
    const window = Number(env.INPUT_LEDGER_WINDOW) > 0 ? Number(env.INPUT_LEDGER_WINDOW) : 50
    stats = aggregate(parseLedger(text).records, window)
  }

  if (summary) {
    const sections = [full ? shadowMarkdown(record) : '', stats ? ledgerMarkdown(stats) : ''].filter(Boolean)
    if (sections.length) append('GITHUB_STEP_SUMMARY', '\n' + sections.join('\n\n') + '\n')
  }

  let url = ''
  const event = env.GITHUB_EVENT_PATH && existsSync(env.GITHUB_EVENT_PATH) ? parseJson(readFileSync(env.GITHUB_EVENT_PATH, 'utf8')) : undefined
  const issue = Number(env.INPUT_PULL_REQUEST || event?.pull_request?.number || 0)
  if (wantComment && issue && env.INPUT_TOKEN && env.GITHUB_REPOSITORY) {
    const version = env.INPUT_VERSION || parseJson(readFileSync(resolve(dirname(fileURLToPath(import.meta.url)), '..', 'package.json'), 'utf8'))?.version
    try {
      url = await upsertOwnComment({
        api: env.GITHUB_API_URL || 'https://api.github.com', repository: env.GITHUB_REPOSITORY, issue, token: env.INPUT_TOKEN,
        tag: commentTag('affected-tests', env.INPUT_KEY || 'default'),
        body: renderComment({ key: env.INPUT_KEY || 'default', selection, record, stats, version }),
      })
      console.log(`affected: comment ${url}`)
    } catch (error) {
      // A pull request from a fork gets a read-only token: the report stays in the job summary.
      console.log(`::warning title=affected::${commandData(`could not comment on #${issue}: ${error instanceof Error ? error.message : String(error)}`)}`)
    }
  }

  const compared = record.compared
  append('GITHUB_OUTPUT', [
    `full=${full}`,
    `missed=${compared ? compared.missed.length : ''}`,
    `saved-minutes=${record.savedMs !== undefined ? (record.savedMs / 60_000).toFixed(2) : ''}`,
    `recall=${stats?.recall !== undefined ? stats.recall.toFixed(4) : ''}`,
    `comment-url=${url}`,
  ].join('\n') + '\n')
  process.exitCode = exitCode
}

if (process.argv[1] && real(process.argv[1]) === real(fileURLToPath(import.meta.url))) {
  main().catch(error => {
    console.log(`::error title=affected::${commandData(error instanceof Error ? error.message : String(error))}`)
    process.exitCode = 2
  })
}
