import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import type { AddressInfo } from 'node:net'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { fileURLToPath } from 'node:url'
import { aggregate, buildRecord, fullOn, headlineFor, ledgerMarkdown, parseLedger, savedMs, type LedgerRecord } from '../action/ledger.mjs'
import { renderComment } from '../action/main.mjs'
import { compareShadow } from '../src/index.ts'

const cli = fileURLToPath(new URL('../src/cli.ts', import.meta.url))
/** The suite may run inside an Action step itself (the coverage job): that step's inputs must not reach the Action under test. */
const hostEnv = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('INPUT_')))

const record = (over: { [K in keyof LedgerRecord]?: LedgerRecord[K] | undefined } = {}): LedgerRecord => ({
  version: 1, at: '2026-12-09T00:00:00.000Z', sha: 'abcdef0123', base: 'origin/main', mode: 'shadow', full: true,
  selected: 2, total: 10, uncertain: 0, analysis: 'ok', wallMs: 600_000, exitCode: 0, savedMs: 480_000,
  compared: { failed: 0, missed: [], caught: [], missingResults: 0 }, ...over,
} as LedgerRecord)

test('the ledger aggregates recall, precision and minutes saved over the trailing window', () => {
  const caughtRun = record({ exitCode: 1, compared: { failed: 2, missed: [], caught: [{ entry: 'a', chain: ['a', 'b'] }, { entry: 'c', chain: ['c'] }], missingResults: 0 } })
  const missRun = record({ sha: 'deadbeef00', exitCode: 1, compared: { failed: 1,
    missed: [{ entry: 'z', path: 'z.test.ts', status: 'unaffected', changed: ['src/b.ts'] }], caught: [], missingResults: 0 } })
  const selectRun = record({ mode: 'select', full: false, compared: undefined, savedMs: undefined, wallMs: 60_000 })
  const stats = aggregate([missRun, ...Array.from({ length: 49 }, () => record()), caughtRun, selectRun], 50)
  assert.equal(stats.runs, 52)
  assert.equal(stats.compared, 50, 'select runs are counted but compare nothing')
  assert.equal(stats.missed, 0, 'the miss fell out of the window')
  assert.equal(stats.failed, 2)
  assert.equal(stats.recall, 1)
  assert.equal(stats.precision, 1)
  assert.equal(stats.savedMs, 50 * 480_000)
  assert.match(headlineFor(stats), /^\*\*0 misses over 50 runs\*\*: selection would have run every failing test and would have saved 400 min of 500 min \(80\.0%\)\.$/)

  const all = aggregate([missRun, caughtRun], 50)
  assert.equal(all.missed, 1)
  assert.equal(all.recall, 2 / 3)
  assert.equal(all.precision, 2 / 4)
  assert.match(headlineFor(all), /^\*\*1 missed failure over 2 runs\*\* \(in 1 run\)/)
  const markdown = ledgerMarkdown(all)
  assert.match(markdown, /\| Recall \| 66\.6% \|/)
  assert.match(markdown, /Last miss: `z` at `deadbee`, unaffected, with `src\/b\.ts` changed\./)
  assert.equal(headlineFor(aggregate([selectRun])), 'No full run compared with the selection yet.')
})

test('ledger lines that are not records are skipped, not fatal', () => {
  const { records, skipped } = parseLedger(`${JSON.stringify(record())}\nnot json\n{"version":2}\n\n${JSON.stringify(record({ sha: 'x' }))}`)
  assert.deepEqual(records.map(r => r.sha), ['abcdef0123', 'x'])
  assert.equal(skipped, 2)
})

test('time saved scales the wall time by the skipped share of suite time, else of tests', () => {
  assert.equal(savedMs(100_000, { selected: 1, candidates: 4, durations: { totalMs: 1000, selectedMs: 100 } }), 90_000)
  assert.equal(savedMs(100_000, { selected: 1, candidates: 4 }), 75_000)
  assert.equal(savedMs(100_000, { selected: 0, candidates: 0 }), 0)
})

test('full-on matches events, and branches outside pull requests', () => {
  assert.equal(fullOn('main, merge_group', 'merge_group', 'gh-readonly-queue/main/pr-1'), 'event merge_group')
  assert.equal(fullOn('main,merge_group', 'push', 'main'), 'branch main')
  assert.equal(fullOn('release/*', 'push', 'release/1.2'), 'branch release/1.2')
  assert.equal(fullOn('main', 'pull_request', 'main'), '', 'a pull request is never a branch match')
  assert.equal(fullOn('main', 'push', 'feature'), '')
  assert.equal(fullOn('', 'push', 'main'), '')
})

test('a ledger record maps missed results back to entries and keeps caught chains', () => {
  const selection = { changed: ['src/b.ts'], entries: [
    { name: 'src/a.test.ts', hit: true, status: 'affected', chain: ['src/a.test.ts', 'src/a.ts', 'src/b.ts'] },
    { name: 'src/c.test.ts', hit: false, status: 'unaffected', chain: [] },
    { name: 'src/d.test.ts', hit: true, status: 'unknown', reason: 'dynamic import', chain: [] },
  ] }
  const plan = { entries: [
    { name: 'src/a.test.ts', path: 'src/a.test.ts', selected: true },
    { name: 'src/c.test.ts', path: 'src/c.test.ts', selected: false },
    { name: 'src/d.test.ts', path: 'src/d.test.ts', selected: true },
  ] }
  const result = buildRecord({ sha: 'abc', base: 'origin/main', mode: 'shadow', full: true, selection, plan, wallMs: 1000, exitCode: 1,
    report: { candidates: 3, selected: 2, executedSuites: 3, failed: ['src/a.test.ts', 'src/c.test.ts'], missed: ['src/c.test.ts'], missingResults: [],
      durations: { totalMs: 400, selectedMs: 100 } } })
  assert.equal(result.selected, 2)
  assert.equal(result.uncertain, 1)
  assert.equal(result.savedMs, 750)
  assert.deepEqual(result.compared, { failed: 2, missingResults: 0, suiteMs: 400, selectedSuiteMs: 100,
    missed: [{ entry: 'src/c.test.ts', path: 'src/c.test.ts', status: 'unaffected', changed: ['src/b.ts'] }],
    caught: [{ entry: 'src/a.test.ts', chain: ['src/a.test.ts', 'src/a.ts', 'src/b.ts'] }] })

  const body = renderComment({ key: 'web', selection, record: result, stats: aggregate([result]) })
  assert.ok(body.startsWith('<!-- affected-tests:web -->\n### affected: 2 of 3 tests reached (66.6%)'), body)
  assert.match(body, /\*\*Shadow run\*\* \(mode: shadow\): every test ran in 0\.0 min; the selection would have skipped 0\.0 min\./)
  assert.match(body, /> - `src\/c\.test\.ts` \(unaffected\)/)
  assert.match(body, /\| `src\/a\.test\.ts` \| `src\/b\.ts` → `src\/a\.ts` → `src\/a\.test\.ts` \|/)
  assert.match(body, /<summary>1 uncertain test<\/summary>[\s\S]*\| `src\/d\.test\.ts` \| yes \| dynamic import \|/)
  assert.match(body, /\*\*1 missed failure over 1 run\*\*/)
})

test('shadow comparison adds up suite time from Jest, Vitest and Playwright reports', () => {
  const plan = { version: 1, entries: [
    { name: 'a', path: 'a.test.ts', selected: true, reason: null },
    { name: 'b', path: 'b.test.ts', selected: false, reason: null },
  ] }
  const jest = { testResults: [
    { name: join(process.cwd(), 'a.test.ts'), status: 'passed', startTime: 1_000, endTime: 1_300 },
    { name: join(process.cwd(), 'b.test.ts'), status: 'passed', assertionResults: [{ status: 'passed', duration: 500 }, { status: 'passed', duration: 200 }] },
  ] }
  assert.deepEqual(compareShadow(plan, jest).durations, { totalMs: 1000, selectedMs: 300, timedSuites: 2 })
  const pw = { version: 1, runner: 'playwright', entries: [
    { name: '[a] › x.spec.ts', path: 'x.spec.ts', selected: false, reason: null },
  ] }
  const results = { suites: [{ file: 'x.spec.ts', specs: [{ file: 'x.spec.ts', tests: [{ projectName: 'a', status: 'flaky', results: [{ duration: 40 }, { duration: 60 }] }] }] }] }
  assert.deepEqual(compareShadow(pw, results).durations, { totalMs: 100, selectedMs: 0, timedSuites: 1 })
})

// A stand-in for Vitest's discovery and its JSON reporter: FAIL names a test that fails.
const fakeVitest = {
  'node_modules/vitest/package.json': JSON.stringify({ name: 'vitest', exports: { './node': './node.mjs' } }),
  'node_modules/vitest/node.mjs': `import { join } from 'node:path'
export async function createVitest(mode, options) {
  const root = options.root
  const project = { config: { setupFiles: [], globalSetup: [] }, vite: { config: { configFile: join(root, 'vitest.config.ts') } } }
  return {
    vite: project.vite,
    async globTestSpecifications() {
      return ['src/a.test.ts', 'src/c.test.ts'].map(file => ({ moduleId: join(root, file), project }))
    },
    async close() {},
  }
}`,
  'vitest.config.ts': 'export default {}',
  'package.json': JSON.stringify({ devDependencies: { vitest: '5.0.0' } }),
  'runner.cjs': `const { writeFileSync, appendFileSync } = require('node:fs')
const { join } = require('node:path')
const files = process.argv.slice(2)
appendFileSync('.git/calls', JSON.stringify(files) + '\\n')
const all = files.length ? files : ['src/a.test.ts', 'src/c.test.ts']
const failing = process.env.FAIL || ''
writeFileSync('results.json', JSON.stringify({ success: !failing, testResults: all.map(file => ({
  name: join(process.cwd(), file), status: file === failing ? 'failed' : 'passed', startTime: 1000, endTime: 1000 + (file === 'src/a.test.ts' ? 100 : 300),
})) }))
process.exit(failing ? 1 : 0)
`,
}

const source = {
  'src/a.ts': "import { b } from './b'\nexport const a = b",
  'src/b.ts': 'export const b = 1',
  'src/c.ts': 'export const c = 1',
  'src/a.test.ts': "import { a } from './a'",
  'src/c.test.ts': "import { c } from './c'",
}

function run(command: string, args: string[], options: { cwd: string, env: NodeJS.ProcessEnv }) {
  return new Promise<{ code: number | null, stdout: string, stderr: string }>((done, fail) => {
    const child = spawn(command, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] })
    let stdout = ''
    let stderr = ''
    child.stdout.on('data', chunk => { stdout += chunk })
    child.stderr.on('data', chunk => { stderr += chunk })
    child.on('error', fail)
    child.on('close', code => done({ code, stdout, stderr }))
  })
}

/** An origin whose `feature` branch changes src/b.ts; the Action runs in a depth-1 clone of it, as in CI. */
function actionOrigin(t: TestContext) {
  const origin = mkdtempSync(join(tmpdir(), 'affected-shadow-'))
  t.after(() => rmSync(origin, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }))
  const git = (...args: string[]) => execFileSync('git', ['-C', origin, ...args], { encoding: 'utf8', stdio: 'pipe' })
  const write = (files: Record<string, string>) => {
    for (const [path, contents] of Object.entries(files)) {
      mkdirSync(dirname(join(origin, path)), { recursive: true })
      writeFileSync(join(origin, path), contents)
    }
  }
  git('init', '-q', '-b', 'main')
  git('config', 'user.email', 'test@localhost')
  git('config', 'user.name', 'Test')
  write({ ...source, ...fakeVitest, '.gitignore': 'results.json\n' })
  git('add', '-A')
  git('commit', '-qm', 'base')
  git('checkout', '-qb', 'feature')
  write({ 'src/b.ts': 'export const b = 2' })
  git('commit', '-qam', 'change b')
  git('checkout', '-q', 'main')

  return async (inputs: Record<string, string>) => {
    const clone = mkdtempSync(join(tmpdir(), 'affected-shadow-clone-'))
    t.after(() => rmSync(clone, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }))
    execFileSync('git', ['clone', '-q', '--depth=1', '--branch', 'feature', `file://${origin}`, clone], { stdio: 'pipe' })
    execFileSync('git', ['-C', clone, 'remote', 'set-head', 'origin', '-d'], { stdio: 'pipe' })
    const output = join(clone, '.git', 'output')
    const summary = join(clone, '.git', 'summary')
    const env = {
      ...hostEnv, GITHUB_ACTION_PATH: fileURLToPath(new URL('..', import.meta.url)), RUNNER_TEMP: clone + '/.git',
      GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: summary, AFFECTED_BIN: `'${process.execPath}' '${cli}'`,
      INPUT_RUN: `'${process.execPath}' runner.cjs {files}`, INPUT_RESULTS: 'results.json',
      INPUT_ENTRIES: 'tests', INPUT_ARGS: '', INPUT_BASE: 'auto', INPUT_SUMMARY: 'true', INPUT_FETCH: 'true', INPUT_VERSION: '',
      EVENT_BEFORE: '', EVENT_DEFAULT_BRANCH: '', GITHUB_BASE_REF: 'main', AFFECTED_BASE: '', GITHUB_EVENT_NAME: 'pull_request',
      GITHUB_REF_NAME: '1/merge', GITHUB_EVENT_PATH: '', INPUT_MODE: 'select', INPUT_FULL_ON: '', INPUT_LEDGER: '', INPUT_LEDGER_BRANCH: '',
      INPUT_COMMENT: 'false', INPUT_TOKEN: '', INPUT_KEY: '', INPUT_PULL_REQUEST: '', FAIL: '', ...inputs,
    }
    const result = await run('bash', [fileURLToPath(new URL('../action/run.sh', import.meta.url))], { cwd: clone, env })
    const read = (file: string) => { try { return readFileSync(file, 'utf8') } catch { return '' } }
    return { ...result, clone, origin: git, output: read(output), summary: read(summary), calls: read(join(clone, '.git', 'calls')) }
  }
}

test('mode: shadow runs everything, records a skipped failure as a miss and appends to the ledger', { skip: process.platform === 'win32' }, async t => {
  const action = actionOrigin(t)
  const shadow = await action({ INPUT_MODE: 'shadow', INPUT_LEDGER: '.git/ledger.jsonl', FAIL: 'src/c.test.ts' })
  assert.equal(shadow.code, 1, 'the run command\'s exit code is the step\'s: ' + shadow.stderr + shadow.stdout)
  assert.equal(shadow.calls, '[]\n', 'a shadow run passes no files: the runner runs everything')
  assert.match(shadow.output, /^affected=\["src\/a.test.ts"\]\nany=true\n/m)
  assert.match(shadow.output, /^full=true\nmissed=1\nsaved-minutes=\d+\.\d\d\nrecall=0\.0000\ncomment-url=\n$/m)
  assert.match(shadow.stdout, /::warning title=affected missed a failure::src\/c\.test\.ts failed, and the selection would have skipped it \(unaffected\)/)
  assert.match(shadow.summary, /1 of 2 selected/)
  assert.match(shadow.summary, /Selection would have run 1 of 2 tests/)
  assert.match(shadow.summary, /❌ 1 failing test the selection would have skipped:\n\n- `src\/c\.test\.ts`: unaffected; no chain from `src\/b\.ts`/)
  assert.match(shadow.summary, /\*\*1 missed failure over 1 run\*\*/)
  const [line] = parseLedger(readFileSync(join(shadow.clone, '.git/ledger.jsonl'), 'utf8')).records
  assert.equal(line?.mode, 'shadow')
  assert.deepEqual([line?.selected, line?.total, line?.compared?.failed, line?.compared?.suiteMs, line?.compared?.selectedSuiteMs], [1, 2, 1, 400, 100])
  assert.deepEqual(line?.compared?.missed.map(miss => [miss.entry, miss.changed]), [['src/c.test.ts', ['src/b.ts']]])

  const clean = await action({ INPUT_MODE: 'shadow', INPUT_LEDGER: '.git/ledger.jsonl', INPUT_SUMMARY: 'false' })
  assert.equal(clean.code, 0, clean.stderr)
  assert.match(clean.output, /^missed=0$/m)
  assert.equal(clean.summary, '', 'summary: false writes nothing')

  const missing = await action({ INPUT_MODE: 'shadow', INPUT_RESULTS: '' })
  assert.equal(missing.code, 0)
  assert.match(missing.stdout, /shadow comparison skipped: set `results`/)
  assert.match(missing.summary, /Everything ran \(mode: shadow\) but was not compared/)
})

test('full-on runs everything on a push to main and keeps selecting on pull requests', { skip: process.platform === 'win32' }, async t => {
  const action = actionOrigin(t)
  const pr = await action({ INPUT_FULL_ON: 'main, merge_group' })
  assert.equal(pr.code, 0, pr.stderr)
  assert.equal(pr.calls, '["src/a.test.ts"]\n')
  assert.match(pr.output, /^full=false\nmissed=\n/m)
  const push = await action({ INPUT_FULL_ON: 'main, merge_group', GITHUB_EVENT_NAME: 'push', GITHUB_REF_NAME: 'main', FAIL: 'src/c.test.ts' })
  assert.equal(push.code, 1)
  assert.equal(push.calls, '[]\n')
  assert.match(push.stderr, /full-on matched branch main; running everything/)
  assert.match(push.summary, /Everything ran \(branch main\)/)
  assert.match(push.output, /^missed=1$/m)
})

test('mode: order runs the selection first, then the rest', { skip: process.platform === 'win32' }, async t => {
  const action = actionOrigin(t)
  const ordered = await action({ INPUT_MODE: 'order' })
  assert.equal(ordered.code, 0, ordered.stderr)
  assert.equal(ordered.calls, '["src/a.test.ts"]\n["src/c.test.ts"]\n')
  assert.match(ordered.output, /^affected=\["src\/a.test.ts"\]/)
  const bad = await action({ INPUT_MODE: 'skip' })
  assert.equal(bad.code, 2)
  assert.match(bad.stderr, /mode takes select, shadow or order, not 'skip'/)
})

test('ledger-branch keeps the ledger on an orphan branch of origin, one commit per run', { skip: process.platform === 'win32' }, async t => {
  const action = actionOrigin(t)
  for (const fail of ['', 'src/a.test.ts', '']) {
    const result = await action({ INPUT_MODE: 'shadow', INPUT_LEDGER_BRANCH: 'affected-ledger', FAIL: fail })
    assert.equal(result.code, fail ? 1 : 0, result.stdout + result.stderr)
    assert.doesNotMatch(result.stdout, /could not write the ledger/)
  }
  const last = await action({ INPUT_MODE: 'shadow', INPUT_LEDGER_BRANCH: 'affected-ledger' })
  assert.match(last.summary, /\*\*0 misses over 4 runs\*\*/)
  assert.match(last.summary, /\| Recall \| 100\.0% \|/)
  assert.match(last.output, /^recall=1\.0000$/m)
  const ledger = last.origin('show', 'affected-ledger:affected-ledger.jsonl')
  assert.equal(parseLedger(ledger).records.length, 4)
  assert.equal(last.origin('rev-list', '--count', 'affected-ledger').trim(), '4')
  assert.equal(last.origin('ls-tree', '--name-only', 'affected-ledger').trim(), 'affected-ledger.jsonl', 'nothing else on the branch')
  assert.equal(last.origin('log', '-1', '--format=%an', 'affected-ledger').trim(), 'github-actions[bot]')
})

test('comment: true upserts only its own blast-radius comment', { skip: process.platform === 'win32' }, async t => {
  const comments = new Map<number, { body: string, login: string }>([[1, { body: '<!-- affected-tests:default -->\nplanted', login: 'mallory' }]])
  const requests: string[] = []
  const server = createServer((request, response) => {
    let body = ''
    request.on('data', chunk => { body += chunk })
    request.on('end', () => {
      requests.push(`${request.method} ${request.url}`)
      response.setHeader('content-type', 'application/json')
      if (request.url === '/user') return response.end(JSON.stringify({ login: 'ci-user' }))
      if (request.method === 'GET') {
        return response.end(JSON.stringify([...comments].map(([id, c]) => ({ id, body: c.body, user: { login: c.login, type: 'User' } }))))
      }
      const id = request.method === 'POST' ? comments.size + 1 : Number(request.url?.split('/').at(-1))
      comments.set(id, { body: JSON.parse(body).body, login: 'ci-user' })
      response.end(JSON.stringify({ html_url: `https://github.com/o/r/pull/5#issuecomment-${id}` }))
    })
  })
  await new Promise<void>(done => server.listen(0, '127.0.0.1', done))
  t.after(() => server.close())
  const eventDir = mkdtempSync(join(tmpdir(), 'affected-event-'))
  t.after(() => rmSync(eventDir, { recursive: true, force: true }))
  const event = join(eventDir, 'event.json')
  writeFileSync(event, JSON.stringify({ pull_request: { number: 5 } }))
  const action = actionOrigin(t)
  const inputs = { INPUT_COMMENT: 'true', INPUT_TOKEN: 'secret', GITHUB_EVENT_PATH: event, GITHUB_REPOSITORY: 'o/r',
    GITHUB_API_URL: `http://127.0.0.1:${(server.address() as AddressInfo).port}` }
  const selected = await action(inputs)
  assert.equal(selected.code, 0, selected.stdout + selected.stderr)
  assert.equal(selected.calls, '["src/a.test.ts"]\n', 'select mode still runs only the selection')
  assert.equal(comments.get(1)?.body, '<!-- affected-tests:default -->\nplanted', 'a comment someone else wrote is left alone')
  const body = comments.get(2)?.body ?? ''
  assert.match(body, /^<!-- affected-tests:default -->\n### affected: 1 of 2 tests reached \(50\.0%\)/)
  assert.match(body, /\| `src\/a\.test\.ts` \| `src\/b\.ts` → `src\/a\.ts` → `src\/a\.test\.ts` \|/)
  assert.match(selected.output, /comment-url=https:\/\/github\.com\/o\/r\/pull\/5#issuecomment-2/)

  const shadow = await action({ ...inputs, INPUT_MODE: 'shadow' })
  assert.equal(shadow.code, 0, shadow.stdout + shadow.stderr)
  assert.equal(comments.size, 2, 'the second run updates its comment')
  assert.match(comments.get(2)?.body ?? '', /\*\*Shadow run\*\* \(mode: shadow\): every test ran in/)
  assert.deepEqual(requests.filter(line => !line.startsWith('GET')), ['POST /repos/o/r/issues/5/comments', 'PATCH /repos/o/r/issues/comments/2'])
})
