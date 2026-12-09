import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import type { AddressInfo } from 'node:net'
import { tmpdir } from 'node:os'
import { dirname, join, sep } from 'node:path'
import test, { type TestContext } from 'node:test'
import { fileURLToPath } from 'node:url'
import { annotations, blastRadius, formatPercent, marker, renderReport, shortfalls, spawnCommand as actionSpawn, upsertComment } from '../action/coverage.mjs'
import { spawnCommand } from '../src/spawn.ts'
import type { CoverageReport } from '../src/coverage.ts'

/** The suite may run inside an Action step itself (the coverage job): that step's inputs must not reach the Action under test. */
const hostEnv = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('INPUT_')))

const counter = (covered: number, total: number) => ({ covered, total })

const coverage: CoverageReport = {
  root: '/repo',
  inputs: ['istanbul coverage/coverage-final.json'],
  totals: { lines: counter(7, 10), functions: counter(3, 5), branches: counter(3, 5) },
  diff: {
    base: 'origin/main',
    lines: counter(2, 6),
    files: [
      { path: 'app/src/tax.ts', covered: 2, uncovered: [[3, 3], [9, 10]], partial: [2], unknown: null },
      { path: 'app/src/ship.ts', covered: 0, uncovered: [[1, 1]], partial: [], unknown: 'never-loaded' },
    ],
    unmeasured: ['app/vite.config.ts'],
  },
  files: [
    { path: 'app/src/tax.ts', lines: counter(4, 6), functions: counter(1, 2), branches: counter(1, 2), uncovered: [[3, 3], [9, 10]],
      partial: [2], uncalled: [{ name: 'discount', line: 8, hits: 0 }], stale: null, unloaded: false },
    { path: 'app/src/ship.ts', lines: counter(0, 1), functions: counter(0, 1), branches: counter(0, 1), uncovered: [[1, 1]],
      partial: [], uncalled: [{ name: '(empty-report)', line: 1, hits: 0 }], stale: null, unloaded: false },
  ],
  warnings: ["Node's own coverage holds nothing that matches the files here: read the reports the command wrote"],
}

const entry = (name: string, hits: string[], chain: string[]) =>
  ({ name, hit: hits.length > 0, status: hits.length ? 'affected' as const : 'unaffected' as const, hits, chain, diagnostics: [] })

// Selection paths are relative to the working directory `app`.
const selection = {
  changed: ['src/tax.ts', 'src/ship.ts', 'vite.config.ts', 'README.md'],
  entries: [
    entry('test/price.test.ts', ['src/tax.ts'], ['test/price.test.ts', 'src/price.ts', 'src/tax.ts']),
    entry('test/tax.test.ts', ['src/tax.ts'], ['test/tax.test.ts', 'src/tax.ts']),
    entry('test/name.test.ts', [], []),
  ],
}

const links = { server: 'https://github.com', repository: 'o/r', sha: 'abcdef0123456789' }

test('the report leads with changed-line coverage and ranks files by what did not run', () => {
  const body = renderReport({ title: 'Coverage', key: 'default', coverage, selection, minimums: { diff: 80 }, links, prefix: 'app',
    mermaid: '```mermaid\nflowchart LR\n```\n', version: '9.9.9' })
  assert.ok(body.startsWith(`${marker('default')}\n\n### ❌ Coverage: 33.3% of changed lines ran`), body)
  assert.match(body, /- Coverage of changed lines 33\.3% is under the minimum 80%/)
  assert.match(body, /\| Changed lines \| 2 \/ 6 \| 33\.3% \| 80% ❌ \|/)
  assert.match(body, /The change reaches \*\*2 of 3 tests\*\* \(66\.6%\) through 1 of its 4 changed files\./)
  const rows = body.split('\n').filter(line => line.startsWith('| `app/'))
  assert.deepEqual(rows.map(row => row.split(' | ')[0]), ['| `app/src/tax.ts`', '| `app/src/ship.ts`', '| `app/vite.config.ts`'])
  assert.match(rows[0] ?? '', /\| 2 \| 2 \/ 5 \| \[L3\]\(https:\/\/github\.com\/o\/r\/blob\/abcdef0123456789\/app\/src\/tax\.ts#L3\), \[L9–10\]\(.*#L9-L10\) · partly: \[L2\]/)
  assert.match(rows[1] ?? '', /\| 0 ⚠️ \| never loaded · 0 \/ 1 \|/)
  assert.match(rows[2] ?? '', /\| 0 \| not measured \|/)
  assert.match(body, /1 other changed file: no test reaches it/)
  assert.match(body, /`src\/tax\.ts` → `src\/price\.ts` → `test\/price\.test\.ts`/)
  assert.match(body, /<summary>Impact diagram<\/summary>/)
  assert.match(body, /1 function in changed files never called<\/summary>\n\n- `discount` in `app\/src\/tax\.ts`/)
  assert.doesNotMatch(body, /empty-report|Notes/)
  assert.match(body, /compared with `origin\/main` · at `abcdef0` · 2 files from 1 report · \[affected coverage\]\(.*\) 9\.9\.9/)
})

test('the report says what it could not measure instead of failing', () => {
  const noReport = renderReport({ title: 'Coverage', key: 'k', coverage: undefined, selection: undefined, selectionError: 'no jest config',
    minimums: {}, failure: 'The test command failed (exit 1) before a report was written.' })
  assert.match(noReport, /### ⚠️ Coverage: no report/)
  assert.match(noReport, /> \[!CAUTION\]\n> The test command failed/)
  assert.match(noReport, /Not worked out: no jest config/)

  const untouched = renderReport({ title: 'Server', key: 'k', selection: undefined, minimums: { diff: 90 },
    coverage: { ...coverage, diff: { base: 'main', lines: counter(0, 0), files: [], unmeasured: [] } } })
  assert.match(untouched, /### ✅ Server: no executable line changed/)
  assert.match(untouched, /\| Changed lines \| 0 \/ 0 \| — \| 90% ✅ \|/)
})

test('a huge report folds its detail away to fit a comment', () => {
  const many = Array.from({ length: 3000 }, (_, i) => `src/file-${i}.ts`)
  const big = renderReport({ title: 'Coverage', key: 'k', minimums: {}, links,
    coverage: { ...coverage, diff: { base: 'main', lines: counter(0, 3000), unmeasured: [],
      files: many.map(path => ({ path, covered: 0, uncovered: [[1, 1]] as [number, number][], partial: [], unknown: null })) } },
    selection: { changed: many, entries: many.map(path => entry(`${path}.test.ts`, [path], [`${path}.test.ts`, path])) } })
  assert.ok(big.length <= 65_000, String(big.length))
  assert.match(big, /\| … \| \| \| 2950 more files \|/)

  // Rows too wide for fifty of them: fewer rows, and the table and footer stay whole.
  const wide = Array.from({ length: 60 }, (_, i) => `src/${'deep/'.repeat(150)}file-${i}.ts`)
  const ranges = Array.from({ length: 8 }, (_, i) => [i * 3 + 1, i * 3 + 1] as [number, number])
  const cut = renderReport({ title: 'Coverage', key: 'k', minimums: {}, links, selection: undefined, version: '9.9.9',
    coverage: { ...coverage, diff: { base: 'main', lines: counter(0, 480), unmeasured: [],
      files: wide.map(path => ({ path, covered: 0, uncovered: ranges, partial: [], unknown: null })) } } })
  assert.ok(cut.length <= 65_000, String(cut.length))
  assert.doesNotMatch(cut, /cut to fit/)
  const shown = cut.split('\n').filter(line => line.startsWith('| `src/'))
  assert.ok(shown.length > 0 && shown.length < 50, String(shown.length))
  assert.match(cut, new RegExp(`\\| … \\| \\| ${60 - shown.length} more files \\|`))
  assert.match(cut, /\[affected coverage\]\(.*\) 9\.9\.9<\/sub>\n$/)
  assert.match(renderReport({ title: 'C', key: 'k', minimums: {}, coverage: undefined, selection: { changed: ['a.ts'],
    entries: Array.from({ length: 1200 }, (_, i) => entry(`t${i}.test.ts`, ['a.ts'], [`t${i}.test.ts`, 'a.ts'])) } }), /\| `a\.ts` \| 1,200 \|/)
})

test('helpers: percentages round down, minimums, blast radius, annotations', () => {
  assert.equal(formatPercent(99.96), '99.9%')
  const busy = renderReport({ title: 'Coverage', key: 'k', selection: undefined, minimums: {}, coverage: { ...coverage, diff: { base: 'main',
    lines: counter(4, 4), unmeasured: [], files: [{ path: 'a.ts', covered: 4, uncovered: [], partial: [1, 2, 3, 4], unknown: null }] } } })
  assert.match(busy, /\| `a\.ts` \| 4 \/ 4 \| 4 partly run \|/)
  assert.deepEqual(shortfalls(coverage, { lines: 70, branches: 61 }), ['branch coverage 60.0% is under the minimum 61%'])
  const radius = blastRadius(selection, 'app')
  assert.equal(radius.hit, 2)
  assert.equal(radius.reached.get('app/src/tax.ts'), 2)
  assert.deepEqual(annotations(coverage), [
    '::warning file=app/src/tax.ts,line=3,endLine=3,title=Not covered::Changed line no test ran',
    '::warning file=app/src/tax.ts,line=9,endLine=10,title=Not covered::Changed lines no test ran',
    '::warning file=app/src/ship.ts,title=Not covered::No test loaded this file',
  ])
})

test('the comment is updated in place, found past the first page', async () => {
  const calls: string[] = []
  const reply = (body: unknown) => new Response(JSON.stringify(body), { status: 200 })
  const bot = { login: 'github-actions[bot]', type: 'Bot' }
  const page = (n: number) => Array.from({ length: n }, (_, i) => ({ id: i, body: 'other', user: bot }))
  const fetch = async (url: string | URL | Request, init?: RequestInit) => {
    calls.push(`${init?.method ?? 'GET'} ${String(url)}`)
    if (String(url).endsWith('/user')) return new Response('{"message":"Resource not accessible by integration"}', { status: 403 })
    const number = new URL(String(url)).searchParams.get('page')
    if (number === '1') return reply(page(100))
    if (number === '2') return reply([{ id: 6, body: `${marker('web')}\nplanted`, user: { login: 'mallory', type: 'User' } },
      { id: 7, body: `${marker('web')}\nold`, user: bot }])
    return reply({ html_url: 'https://github.com/o/r/pull/3#issuecomment-7' })
  }
  const url = await upsertComment({ api: 'https://api', repository: 'o/r', issue: 3, token: 't', key: 'web', body: 'new', fetch })
  assert.equal(url, 'https://github.com/o/r/pull/3#issuecomment-7')
  assert.deepEqual(calls, [
    'GET https://api/user',
    'GET https://api/repos/o/r/issues/3/comments?per_page=100&page=1',
    'GET https://api/repos/o/r/issues/3/comments?per_page=100&page=2',
    'PATCH https://api/repos/o/r/issues/comments/7',
  ])
})

test('a comment someone else started with the marker is left alone', async () => {
  const calls: string[] = []
  const reply = (body: unknown) => new Response(JSON.stringify(body), { status: 200 })
  const fetch = async (url: string | URL | Request, init?: RequestInit) => {
    calls.push(`${init?.method ?? 'GET'} ${String(url)}`)
    if (String(url).endsWith('/user')) return reply({ login: 'ci-user' })
    if (init?.method === 'POST') return reply({ html_url: 'https://github.com/o/r/pull/3#issuecomment-9' })
    return reply([{ id: 6, body: `${marker('web')}\nplanted`, user: { login: 'github-actions[bot]', type: 'Bot' } },
      { id: 8, body: `${marker('web')}\nplanted`, user: { login: 'mallory', type: 'User' } }])
  }
  const url = await upsertComment({ api: 'https://api', repository: 'o/r', issue: 3, token: 't', key: 'web', body: 'new', fetch })
  assert.equal(url, 'https://github.com/o/r/pull/3#issuecomment-9')
  assert.deepEqual(calls.at(-1), 'POST https://api/repos/o/r/issues/3/comments')
  assert.equal(marker('a --> <b>\n'), '<!-- affected-coverage:a -_ _b__ -->')
})

test('paths are escaped where they go: annotations and links', () => {
  const odd = 'src/a,b:c%#?.ts'
  const report: CoverageReport = { ...coverage, diff: { base: 'main', lines: counter(0, 1), unmeasured: [],
    files: [{ path: odd, covered: 0, uncovered: [[2, 2]], partial: [], unknown: null },
      { path: 'x\ny.ts', covered: 0, uncovered: [], partial: [], unknown: 'stale' }] } }
  assert.deepEqual(annotations(report), [
    '::warning file=src/a%2Cb%3Ac%25#?.ts,line=2,endLine=2,title=Not covered::Changed line no test ran',
    '::warning file=x%0Ay.ts,title=Not covered::The coverage report describes an older version of this file',
  ])
  const body = renderReport({ title: 'Coverage', key: 'k', minimums: {}, links, selection: undefined, coverage: report })
  assert.match(body, /\[L2\]\(https:\/\/github\.com\/o\/r\/blob\/abcdef0123456789\/src\/a%2Cb%3Ac%25%23%3F\.ts#L2\)/)
})

function repo(t: TestContext, files: Record<string, string>) {
  const root = mkdtempSync(join(tmpdir(), 'affected-coverage-action-'))
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }))
  const git = (...args: string[]) => execFileSync('git', ['-C', root, ...args], { stdio: 'pipe' })
  const write = (changes: Record<string, string>) => {
    for (const [path, contents] of Object.entries(changes)) {
      mkdirSync(dirname(join(root, path)), { recursive: true })
      writeFileSync(join(root, path), contents)
    }
  }
  git('init', '-q', '-b', 'main')
  git('config', 'user.email', 'test@localhost')
  git('config', 'user.name', 'Test')
  write(files)
  git('add', '-A')
  git('commit', '-qm', 'base')
  return { root, git, write }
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

test('the Action measures a run, comments on the pull request and updates the comment', { skip: process.platform === 'win32' }, async t => {
  const { root, git, write } = repo(t, {
    'package.json': '{ "type": "module" }',
    'src/price.js': "export function price(amount) {\n  return amount * 2\n}\n",
    'src/name.js': 'export const name = s => s.trim()\n',
    'test/price.test.js': "import test from 'node:test'\nimport { price } from '../src/price.js'\ntest('price', () => price(1))\n",
    'test/name.test.js': "import test from 'node:test'\nimport { name } from '../src/name.js'\ntest('name', () => name(' a '))\n",
  })
  git('checkout', '-qb', 'feature')
  write({
    'src/price.js': "export function price(amount) {\n  if (amount < 0) {\n    throw new Error('negative')\n  }\n  return amount * 2\n}\n",
    'src/ship.js': 'export const ship = w => w * 2\n',
  })
  git('add', '-A')
  git('commit', '-qm', 'change')

  const comments = new Map<number, string>()
  const requests: string[] = []
  const server = createServer((request, response) => {
    let body = ''
    request.on('data', chunk => { body += chunk })
    request.on('end', () => {
      requests.push(`${request.method} ${request.url} ${request.headers.authorization}`)
      response.setHeader('content-type', 'application/json')
      if (request.url === '/user') return response.end(JSON.stringify({ login: 'ci-user' }))
      if (request.method === 'GET') {
        return response.end(JSON.stringify([...comments].map(([id, text]) => ({ id, body: text, user: { login: 'ci-user', type: 'User' } }))))
      }
      const id = request.method === 'POST' ? comments.size + 1 : Number(request.url?.split('/').at(-1))
      comments.set(id, JSON.parse(body).body)
      response.end(JSON.stringify({ html_url: `https://github.com/o/r/pull/5#issuecomment-${id}` }))
    })
  })
  await new Promise<void>(done => server.listen(0, '127.0.0.1', done))
  t.after(() => server.close())

  const output = join(root, '.git', 'output')
  const summary = join(root, '.git', 'summary')
  const event = join(root, '.git', 'event.json')
  writeFileSync(event, JSON.stringify({ pull_request: { number: 5, head: { sha: 'feedface00' } } }))
  const cli = fileURLToPath(new URL('../src/cli.ts', import.meta.url))
  const env = {
    // The nested `node --test` must not think it reports to this test runner.
    ...hostEnv, NODE_TEST_CONTEXT: undefined, GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: summary, GITHUB_EVENT_PATH: event,
    GITHUB_REPOSITORY: 'o/r', GITHUB_API_URL: `http://127.0.0.1:${(server.address() as AddressInfo).port}`,
    AFFECTED_BIN: `${process.execPath} ${cli}`, INPUT_BASE: 'main', INPUT_FETCH: 'true', INPUT_RUN: `${process.execPath} --test`,
    INPUT_MIN_DIFF: '30', INPUT_SELECTION: 'config', INPUT_SELECTION_ARGS: '-e test/*.test.js', INPUT_TOKEN: 'secret',
  }
  const action = fileURLToPath(new URL('../action/coverage.mjs', import.meta.url))
  const first = await run(process.execPath, [action], { cwd: root, env })
  assert.equal(first.code, 0, first.stdout + first.stderr)
  const body = comments.get(1) ?? ''
  assert.ok(body.startsWith(marker('default')), body)
  assert.match(body, /### ✅ Coverage: 33\.3% of changed lines ran/)
  assert.match(body, /The change reaches \*\*1 of 2 tests\*\* \(50\.0%\) through 1 of its 2 changed files\./)
  assert.match(body, /\| `src\/ship\.js` \| 0 ⚠️ \| never loaded · 0 \/ 1 \|/)
  assert.match(body, /<summary>Why this test<\/summary>/)
  // Lines are linked at the commit the diff was taken at, not the head the event names.
  const head = git('rev-parse', 'HEAD').toString().trim()
  assert.match(body, new RegExp(`\\[L3\\]\\(https://github\\.com/o/r/blob/${head}/src/price\\.js#L3\\)`))
  assert.match(first.stdout, /::warning file=src\/ship\.js,title=Not covered::No test loaded this file/)
  assert.match(readFileSync(output, 'utf8'), /^diff=33\.3\nlines=80\nfunctions=100\nbranches=50\ntests-hit=1\ntests-total=2\ncomment-url=https:\/\/github\.com\/o\/r\/pull\/5#issuecomment-1\n$/m)
  assert.equal(readFileSync(summary, 'utf8'), body)

  // A stricter minimum on the next push fails the step and rewrites the same comment.
  const second = await run(process.execPath, [action], { cwd: root, env: { ...env, INPUT_MIN_DIFF: '90' } })
  assert.equal(second.code, 1, second.stdout + second.stderr)
  assert.equal(comments.size, 1)
  assert.match(comments.get(1) ?? '', /### ❌ Coverage: 33\.3% of changed lines ran/)
  assert.match(second.stdout, /::error title=affected::coverage of changed lines 33\.3%25 is under the minimum 90%25/)
  assert.deepEqual(requests.map(line => line.split(' ').slice(0, 2).join(' ')),
    ['GET /user', 'GET /repos/o/r/issues/5/comments?per_page=100&page=1', 'POST /repos/o/r/issues/5/comments',
      'GET /user', 'GET /repos/o/r/issues/5/comments?per_page=100&page=1', 'PATCH /repos/o/r/issues/comments/1'])
  assert.ok(requests.every(line => line.endsWith('Bearer secret')))

  // A failing test run shows next to a minimum it also misses, and its exit code is the step's.
  const third = await run(process.execPath, [action], { cwd: root, env: { ...env, INPUT_MIN_DIFF: '90', INPUT_RUN: `${process.execPath} --test && exit 3` } })
  assert.equal(third.code, 3, third.stdout + third.stderr)
  const failed = comments.get(1) ?? ''
  assert.match(failed, /> \[!CAUTION\]\n> The test command failed \(exit 3\)/)
  assert.match(failed, /- Coverage of changed lines 33\.3% is under the minimum 90%/)
})

test('the Action starts the CLI without a shell, as the CLI starts commands', () => {
  const env = { PATH: ['C:\\bin', 'C:\\node'].join(';'), PATHEXT: '.EXE;.CMD' }
  const files = new Set([join('C:\\node', 'npx.CMD'), join('C:\\bin', 'affected.EXE'), 'C:\\node/node_modules/.bin/affected.cmd'])
  const exists = (path: string) => files.has(path)
  const cases: [string, string[]][] = [
    ['npx', ['--yes', '@enekos/affected@0.6.0', 'tests', '--base', 'origin/main', 'a b', 'x&y', '"q"', 'd\\', '%PATH%']],
    ['affected', ['--json']],
    ['C:\\node/node_modules/.bin/affected', ['|']],
    ['missing', ['a b']],
  ]
  for (const platform of ['win32', 'linux'] as const) {
    for (const [program, args] of cases) {
      assert.deepEqual(actionSpawn(program, args, platform, env, exists), spawnCommand(program, args, platform, env, exists), `${platform} ${program}`)
    }
  }
  // PATH splits on ';' only where Windows paths resolve.
  if (sep === '\\') assert.equal(actionSpawn('npx', ['a b'], 'win32', env, exists).file, 'cmd.exe')
})
