import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { fileURLToPath } from 'node:url'
import { coverage } from '../src/index.ts'

const cli = fileURLToPath(new URL('../src/cli.ts', import.meta.url))

const files = {
  'package.json': '{ "type": "module" }',
  '.gitignore': 'cov/\n',
  'src/math.js': "export function add(a, b) {\n  return a + b;\n}\n\nexport function unused() {\n  return 'never';\n}\n",
  'test/run.mjs': "import { add } from '../src/math.js';\nadd(1, 2);\n",
}

function repo(t: TestContext) {
  const root = mkdtempSync(join(tmpdir(), 'affected-coverage-'))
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
  // The test run records its own coverage when it is itself measured: the child must not add to it.
  const env = { ...process.env, NODE_V8_COVERAGE: '' }
  const run = (args: string[]) => spawnSync(process.execPath, [cli, 'coverage', ...args], { cwd: root, encoding: 'utf8', env })
  return { root, write, run }
}

test('coverage runs a command and measures what it recorded', t => {
  const { run } = repo(t)
  const result = run(['--base', 'none', '--json', '--', process.execPath, 'test/run.mjs'])
  assert.equal(result.status, 0, result.stderr)
  const report = JSON.parse(result.stdout)
  assert.deepEqual(report.totals.lines, { covered: 2, total: 4 })
  assert.deepEqual(report.files.map((file: { path: string }) => file.path), ['src/math.js'])
  assert.deepEqual(report.files[0].uncovered, [[5, 6]])
})

test('coverage gates on changed lines', t => {
  const { run, write } = repo(t)
  write({ 'src/math.js': files['src/math.js'].replace("'never'", "'still never'") })
  const result = run(['--base', 'main', '--min-diff', '80', '--', process.execPath, 'test/run.mjs'])
  assert.equal(result.status, 1)
  assert.match(result.stdout, /Changed lines since main: +0\.0%/)
  assert.match(result.stderr, /coverage of changed lines 0\.0% is under the minimum 80%/)
})

test('the measured command keeps its input, output and exit code', t => {
  const { root, write } = repo(t)
  write({ 'echo.cjs': "process.stderr.write(require('node:fs').readFileSync(0, 'utf8'))\nprocess.exitCode = 7\n" })
  const result = spawnSync(process.execPath, [cli, 'coverage', '--base', 'none', '--json', '--', process.execPath, 'echo.cjs'], {
    cwd: root,
    encoding: 'utf8',
    input: 'from stdin',
    env: { ...process.env, NODE_V8_COVERAGE: '' },
  })
  assert.equal(result.status, 7)
  assert.equal(result.stderr, 'from stdin')
  assert.deepEqual(JSON.parse(result.stdout).files.map((file: { path: string }) => file.path), ['echo.cjs'])
})

test('coverage reports usage errors with its own usage', t => {
  const { run } = repo(t)
  const result = run(['--format', 'xml'])
  assert.equal(result.status, 2)
  assert.match(result.stderr, /Usage: affected coverage/)
  assert.match(run(['--help']).stdout, /Usage: affected coverage/)
})

test('coverage() reads reports into a typed report', t => {
  const { root, write } = repo(t)
  write({ 'coverage/lcov.info': 'SF:src/math.js\nFN:1,add\nFNDA:1,add\nDA:1,1\nDA:2,1\nDA:5,1\nDA:6,0\nend_of_record\n' })
  const report = coverage({ cwd: root, reports: ['coverage/lcov.info'], base: 'main' })
  assert.deepEqual(report.totals.lines, { covered: 3, total: 4 })
  assert.deepEqual(report.files[0]?.uncovered, [[6, 6]])
  assert.equal(report.diff?.base, 'main')
  const before = process.env.AFFECTED_BASE
  t.after(() => (before === undefined ? delete process.env.AFFECTED_BASE : (process.env.AFFECTED_BASE = before)))
  process.env.AFFECTED_BASE = 'main'
  assert.equal(coverage({ cwd: root, reports: ['coverage/lcov.info'], base: 'auto' }).diff?.base, 'main')
  process.env.AFFECTED_BASE = 'no-such-ref'
  assert.equal(coverage({ cwd: root, reports: ['coverage/lcov.info'], base: 'auto' }).diff, null)
  assert.throws(() => coverage({ cwd: root, reports: ['package.json'] }), /package\.json/)
})
