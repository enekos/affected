import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, sep } from 'node:path'
import test, { type TestContext } from 'node:test'
import { fileURLToPath } from 'node:url'
import { affected, detectRunner, discoverTests, globEntries, githubSummary, parseConfig, runnerArgs, substitute, testEntries } from '../src/index.ts'
import { quoteCmdArgument, spawnCommand, whichWindows } from '../src/spawn.ts'

const cli = fileURLToPath(new URL('../src/cli.ts', import.meta.url))

function repo(t: TestContext, files: Record<string, string>) {
  const root = mkdtempSync(join(tmpdir(), 'affected-cli-'))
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
  const run = (args: string[], env: Record<string, string> = {}) =>
    spawnSync(process.execPath, [cli, ...args], { cwd: root, encoding: 'utf8', env: { ...process.env, ...env } })
  return { root, write, run }
}

const suite = {
  'src/a.ts': "import { b } from './b'\nexport const a = b",
  'src/b.ts': 'export const b = 1',
  'src/c.ts': 'export const c = 1',
  'src/a.test.ts': "import { a } from './a'",
  'src/c.test.ts': "import { c } from './c'",
  'src/[id].test.ts': "import { c } from './c'",
  'test/setup.ts': "import './helpers'",
  'test/helpers.ts': 'export {}',
  '.gitignore': 'ignored/\n',
  'ignored/x.test.ts': '',
}

// Stand-ins for the runners' discovery interfaces, so tests run without installing them.
const fakeVitest = {
  'node_modules/vitest/package.json': JSON.stringify({ name: 'vitest', exports: { './node': './node.mjs' } }),
  'node_modules/vitest/node.mjs': `import { join } from 'node:path'
export async function createVitest(mode, options) {
  const root = options.root
  const project = { config: { setupFiles: [join(root, 'test/setup.ts')], globalSetup: [] }, vite: { config: { configFile: join(root, 'vitest.config.ts') } } }
  return {
    vite: project.vite,
    async globTestSpecifications() {
      return ['src/a.test.ts', 'src/c.test.ts', 'src/[id].test.ts'].map(file => ({ moduleId: join(root, file), project }))
    },
    async close() {},
  }
}`,
  'vitest.config.ts': 'export default {}',
  'package.json': JSON.stringify({ devDependencies: { vitest: '5.0.0' } }),
}

const fakeJest = {
  'node_modules/jest/package.json': JSON.stringify({ name: 'jest' }),
  'node_modules/jest/bin/jest.js': `const { join } = require('node:path')
const root = process.cwd()
if (process.argv.includes('--listTests')) console.log(JSON.stringify(['src/a.test.ts', 'src/c.test.ts'].map(f => join(root, f))))
else console.log(JSON.stringify({ configs: [{ rootDir: root, setupFiles: [], setupFilesAfterEnv: [join(root, 'test/setup.ts'), join(root, 'node_modules/jest-extended/all.js')] }] }))`,
  'jest.config.js': 'module.exports = {}',
  'package.json': JSON.stringify({ devDependencies: { jest: '30.0.0' } }),
}

test('glob entries make one entry per tracked or untracked file, named by path', t => {
  const { root, write, run } = repo(t, suite)
  write({ 'src/new.test.ts': '' })
  assert.deepEqual(Object.keys(globEntries('src/**/*.test.ts', root)), ['src/[id].test.ts', 'src/a.test.ts', 'src/c.test.ts', 'src/new.test.ts'])
  assert.deepEqual(Object.keys(globEntries(['**/*.test.ts', '!src/new.test.ts', '!src/?id?.test.ts'], root)), ['src/a.test.ts', 'src/c.test.ts'])
  write({ 'src/b.ts': 'export const b = 2' })
  assert.equal(run(['-e', 'src/*.test.ts', '-b', 'main', '--names']).stdout, 'src/a.test.ts\nsrc/new.test.ts\n', 'a new test file is changed')
  assert.equal(run(['-e', 'group=src/a.test.ts,src/c.*', '-b', 'main', '--names']).stdout, 'group\n')
  assert.match(run(['-e', 'nothing/**/*.ts', '-b', 'main']).stderr, /matches no files/)
})

test('runner formats select exactly the hit files, or nothing', t => {
  const { write, run } = repo(t, suite)
  const args = ['-e', 'src/*.test.ts', '-b', 'main']
  assert.equal(run([...args, '-f', 'vitest']).stdout, '--passWithNoTests\n__affected_no_tests__\n')
  write({ 'src/c.ts': 'export const c = 2' })
  assert.equal(run([...args, '-f', 'paths']).stdout, 'src/[id].test.ts\nsrc/c.test.ts\n')
  assert.equal(run([...args, '-f', 'jest']).stdout, '--passWithNoTests\n--runTestsByPath\nsrc/[id].test.ts\nsrc/c.test.ts\n')
  assert.equal(run([...args, '-f', 'playwright']).stdout, '--pass-with-no-tests\nsrc/\\[id\\]\\.test\\.ts$\nsrc/c\\.test\\.ts$\n')
  assert.equal(run([...args, '-f', 'yaml']).status, 2)
  assert.deepEqual(runnerArgs('vitest', ['a.test.ts']), ['--passWithNoTests', 'a.test.ts'])
})

test('a command after -- gets the selection, skips on none and runs everything when analysis fails', t => {
  const { write, run } = repo(t, suite)
  const echo = ['--', process.execPath, '-e', 'console.log(JSON.stringify(process.argv.slice(1)))']
  const args = ['-e', 'src/*.test.ts', '-b', 'main']

  const none = run([...args, ...echo, '{files}'])
  assert.equal(none.status, 0)
  assert.equal(none.stdout, '')
  assert.match(none.stderr, /none of 3 entries affected; skipping/)

  write({ 'src/b.ts': 'export const b = 2' })
  assert.equal(run([...args, ...echo, 'run', '{files}']).stdout, '["run","src/a.test.ts"]\n')
  assert.equal(run([...args, ...echo]).stdout, '["src/a.test.ts"]\n')
  assert.equal(run([...args, ...echo, '{names}']).stdout, '["src/a.test.ts"]\n')

  const failed = run(['-e', 'src/*.test.ts', '-b', 'no-such-ref', ...echo, '{names}'])
  assert.equal(failed.status, 0)
  assert.match(failed.stderr, /running everything/)
  assert.equal(failed.stdout, '["src/[id].test.ts","src/a.test.ts","src/c.test.ts"]\n')

  const exit = run([...args, '--', process.execPath, '-e', 'process.exit(3)'])
  assert.equal(exit.status, 3)
  assert.equal(run([...args, '--names', ...echo]).status, 2)
})

test('the test script picks the runner when package.json lists both', t => {
  const dir = mkdtempSync(join(tmpdir(), 'affected-runner-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const pkg = (scripts: Record<string, string>) => writeFileSync(join(dir, 'package.json'), JSON.stringify({
    scripts, devDependencies: { jest: '^30.0.0', vitest: '^4.0.0' } }))
  pkg({ test: 'pnpm env:test jest --forceExit' })
  assert.equal(detectRunner(dir), 'jest')
  pkg({ test: './node_modules/.bin/vitest run' })
  assert.equal(detectRunner(dir), 'vitest')
  pkg({ test: 'jest-runner-eslint && tsc' })
  assert.equal(detectRunner(dir), 'vitest', 'a word that only contains jest is not jest')
  pkg({ test: 'jest && vitest run' })
  assert.equal(detectRunner(dir), 'vitest', 'two runners fall back to the dependencies')
})

test('affected tests asks Vitest for test files and setup files', async t => {
  const { root, write, run } = repo(t, { ...suite, ...fakeVitest })
  const found = await discoverTests({ cwd: root })
  assert.equal(found.runner, 'vitest')
  assert.deepEqual(found.globals, ['vitest.config.ts'])
  assert.deepEqual(testEntries(found)['src/a.test.ts'], ['src/a.test.ts', 'test/setup.ts'])

  assert.equal(run(['tests', '-b', 'main', '-f', 'paths']).stdout, '')
  write({ 'test/helpers.ts': 'export const h = 1' })
  assert.equal(run(['tests', '-b', 'main', '-f', 'paths']).stdout, 'src/[id].test.ts\nsrc/a.test.ts\nsrc/c.test.ts\n')
  const echo = ['--', process.execPath, '-e', 'console.log(JSON.stringify(process.argv.slice(1)))']
  assert.equal(run(['tests', '-b', 'main', ...echo, 'run', '{files}']).stdout, '["run"]\n', 'all hit runs unfiltered')

  write({ 'test/helpers.ts': 'export {}', 'src/b.ts': 'export const b = 2' })
  const text = run(['tests', '-b', 'main'])
  assert.equal(text.stdout, 'src/a.test.ts  ← src/b.ts  via src/a.test.ts → src/a.ts\n1 of 3 affected\n')
  write({ 'src/b.ts': 'export const b = 1', 'vitest.config.ts': 'export default { test: {} }' })
  assert.equal(run(['tests', '-b', 'main', '--names']).stdout.split('\n').length, 4)
})

test('affected tests asks Jest for test files and in-repo setup files', async t => {
  const { root, write, run } = repo(t, { ...suite, ...fakeJest })
  const found = await discoverTests({ cwd: root })
  assert.equal(found.runner, 'jest')
  assert.deepEqual(found.files.map(file => file.path), ['src/a.test.ts', 'src/c.test.ts'])
  assert.deepEqual(found.files[0]?.setup, ['test/setup.ts'])
  assert.deepEqual(found.globals, ['jest.config.js'])
  write({ 'src/c.ts': 'export const c = 2' })
  assert.equal(run(['tests', '-b', 'main', '-f', 'jest']).stdout, '--passWithNoTests\n--runTestsByPath\nsrc/c.test.ts\n')
  assert.match(run(['tests', '--runner', 'mocha']).stderr, /unknown --runner/)
})

test('affected.config supplies entries and defaults, and flags win', t => {
  const { write, run } = repo(t, {
    ...suite,
    'affected.config.json': JSON.stringify({ entries: { a: 'src/a.test.ts', c: ['src/c.test.ts'] }, base: 'main', globals: ['ci.yml'] }),
    'ci.yml': '',
  })
  write({ 'src/c.ts': 'export const c = 2' })
  assert.equal(run(['--names']).stdout, 'c\n')
  assert.equal(run(['-e', 'c=src/a.test.ts', '--names']).stdout, '', 'a flag replaces the config entry')
  assert.equal(run(['-e', 'extra=src/c.test.ts', '--names']).stdout, 'c\nextra\n')
  assert.equal(run(['--no-config', '--names']).status, 2)
  write({ 'ci.yml': 'changed' })
  assert.equal(run(['--names']).stdout, 'a\nc\n')
  write({ 'affected.config.json': '{"entries":{},"nope":1}' })
  assert.match(run(['--names']).stderr, /unknown key "nope"/)
  write({ 'other.mjs': "export default { entries: { b: 'src/a.test.ts' }, base: 'main' }" })
  assert.equal(run(['--config', 'other.mjs', '--names']).stdout, '')
  assert.throws(() => parseConfig({ entries: { a: 1 } }, 'x.json'), /entry "a" must be/)
  assert.throws(() => parseConfig({ tests: { runner: 'mocha' } }, 'x.json'), /tests.runner/)
  assert.throws(() => parseConfig({ links: [{ from: 'a', import: 'b', to: 'c' }] }, 'x.json'), /links\[0\] must be/)
  assert.throws(() => parseConfig({ repos: { api: { base: 'main' } } }, 'x.json'), /repo "api" must be/)
  write({
    'affected.config.json': JSON.stringify({ entries: { a: 'src/a.test.ts' }, base: 'main', links: [{ from: 'src/<name>.test.ts', to: 'fixtures/<name>/**' }] }),
    'fixtures/a/input.json': '{}',
  })
  assert.equal(run(['--names']).stdout, 'a\n')
})

test('GitHub summary and substitution helpers', t => {
  const { root, write } = repo(t, suite)
  write({ 'src/b.ts': 'export const b = 2' })
  const result = affected({ cwd: root, entries: { a: 'src/a.test.ts', 'c|d': 'src/c.test.ts' }, base: 'main' })
  const summary = githubSummary(result, 'origin/main')
  assert.match(summary, /^### affected: 1 of 2 selected\n\n1 changed file since the fork point with `origin\/main`\./)
  assert.match(summary, /\| `a` \| `src\/a.test.ts` → `src\/a.ts` → `src\/b.ts` \|/)
  assert.deepEqual(substitute(['x', '{files}', 'y'], ['f'], ['n']), ['x', 'f', 'y'])
  assert.deepEqual(substitute(['x'], undefined, undefined), ['x'])
  assert.deepEqual(readFileSync(join(root, 'src/b.ts'), 'utf8'), 'export const b = 2')
})

/** An origin whose `feature` branch is 61 commits past `main`, changing src/b.ts, while `main` moves on. */
function actionOrigin(t: TestContext) {
  const { root: origin, write } = repo(t, { ...suite, ...fakeVitest })
  const git = (...args: string[]) => execFileSync('git', ['-C', origin, ...args], { encoding: 'utf8', stdio: 'pipe' })
  git('checkout', '-qb', 'feature')
  for (let i = 0; i < 60; i++) {
    write({ [`notes/${i}.md`]: String(i) })
    git('add', '-A')
    git('commit', '-qm', `note ${i}`)
  }
  write({ 'src/b.ts': 'export const b = 2' })
  git('commit', '-qam', 'change b')
  git('checkout', '-q', 'main')
  write({ 'main.md': 'moves on' })
  git('add', '-A')
  git('commit', '-qm', 'main moves on')

  /** Runs the Action in a fresh depth-1 clone of `feature`, as actions/checkout leaves it. */
  return (inputs: Record<string, string>) => {
    const clone = mkdtempSync(join(tmpdir(), 'affected-action-'))
    t.after(() => rmSync(clone, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }))
    execFileSync('git', ['clone', '-q', '--depth=1', '--branch', 'feature', `file://${origin}`, clone], { stdio: 'pipe' })
    // actions/checkout fetches one ref: no origin/main, no origin/HEAD.
    execFileSync('git', ['-C', clone, 'remote', 'set-head', 'origin', '-d'], { stdio: 'pipe' })
    const output = join(clone, '.github-output')
    const summary = join(clone, '.github-summary')
    const env = {
      ...process.env, GITHUB_ACTION_PATH: fileURLToPath(new URL('..', import.meta.url)),
      GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: summary, AFFECTED_BIN: `'${process.execPath}' '${cli}'`,
      INPUT_RUN: `'${process.execPath}' -e "console.log(JSON.stringify(process.argv.slice(1)))" {files}`,
      INPUT_ENTRIES: 'tests', INPUT_ARGS: '', INPUT_BASE: 'auto', INPUT_SUMMARY: 'true', INPUT_FETCH: 'true', INPUT_VERSION: '',
      EVENT_BEFORE: '', EVENT_DEFAULT_BRANCH: '', GITHUB_BASE_REF: '', AFFECTED_BASE: '', ...inputs,
    }
    const result = spawnSync('bash', [fileURLToPath(new URL('../action/run.sh', import.meta.url))], { cwd: clone, encoding: 'utf8', env })
    const read = (file: string) => { try { return readFileSync(file, 'utf8') } catch { return '' } }
    return { ...result, output: read(output), summary: read(summary) }
  }
}

test('the GitHub Action deepens a shallow pull request checkout and runs the selection', { skip: process.platform === 'win32' }, t => {
  const action = actionOrigin(t)
  const run = action({ GITHUB_BASE_REF: 'main' })
  assert.equal(run.status, 0, run.stderr)
  assert.equal(run.stdout, '["src/a.test.ts"]\n', run.stderr)
  assert.match(run.output, /^affected=\["src\/a.test.ts"\]\nany=true\nfiles=\["src\/a.test.ts"\]\n/)
  assert.match(run.summary, /1 of 3 selected/)
})

test('the GitHub Action fetches the base it is given into origin/', { skip: process.platform === 'win32' }, t => {
  const action = actionOrigin(t)
  for (const inputs of [
    { INPUT_BASE: 'main' },
    { INPUT_BASE: 'origin/main' },
    { AFFECTED_BASE: 'origin/main' },
    { AFFECTED_BASE: 'main' },
    // A push that creates the branch: no previous commit, and actions/checkout made no origin/HEAD.
    { EVENT_BEFORE: '0000000000000000000000000000000000000000', EVENT_DEFAULT_BRANCH: 'main' },
    { EVENT_BEFORE: '0000000000000000000000000000000000000000' },
  ]) {
    const run = action(inputs)
    assert.equal(run.status, 0, `${JSON.stringify(inputs)}: ${run.stderr}`)
    assert.equal(run.stdout, '["src/a.test.ts"]\n', `${JSON.stringify(inputs)}: ${run.stderr}`)
    assert.match(run.summary, /fork point with `origin\/main`/, JSON.stringify(inputs))
  }
})

test('the GitHub Action splits run and args like a shell, without expanding anything', { skip: process.platform === 'win32' }, t => {
  const action = actionOrigin(t)
  const run = action({
    GITHUB_BASE_REF: 'main', INPUT_ENTRIES: 'config',
    INPUT_ARGS: `-e "a b=src/a.test.ts"\n-e 'c=src/c.test.ts'\n--no-strict`,
    INPUT_RUN: `'${process.execPath}' -e "console.log(JSON.stringify(process.argv.slice(1)))"\n"two words" '$HOME' "$(id)" '' --n={names}`,
  })
  assert.equal(run.status, 0, run.stderr)
  assert.equal(run.stdout, '["two words","$HOME","$(id)","","--n=a b"]\n')
  assert.match(run.output, /^affected=\["a b"\]\n/)
  const unbalanced = action({ GITHUB_BASE_REF: 'main', INPUT_ARGS: '-e "a=src/a.test.ts' })
  assert.equal(unbalanced.status, 2)
  assert.match(unbalanced.stderr, /check the quotes/)
})

test('Mermaid shares dependency nodes, labels base edges and accounts for every changed input', t => {
  const { root, run, write } = repo(t, { ...suite, 'second.ts': "import './src/a'", 'old.ts': 'export {}',
    'removed.ts': "import './old'" })
  write({ 'removed.ts': 'export {}', 'old.ts': 'export const n = 1', 'src/b.ts': 'export const b = 2',
    'readme.md': 'docs', 'any.ts': "import(variable)" })
  const args = ['-e', 'alpha=src/a.test.ts', '-e', 'beta=second.ts', '-e', 'old=removed.ts',
    '-e', 'strict=any.ts', '-e', 'label"\u0060#=src/c.test.ts', '-i', 'label"\u0060#=src/b.ts']
  // Give the uncertain entry an existing root, so selection comes from strict mode.
  execFileSync('git', ['-C', root, 'add', 'any.ts'])
  execFileSync('git', ['-C', root, 'commit', '-qm', 'add unknown entry'])
  const summary = join(root, 'summary.md')
  const result = run([...args, '-b', 'HEAD', '--strict', '--graph', 'mermaid', '--github-summary'], { GITHUB_STEP_SUMMARY: summary })
  assert.equal(result.status, 0, result.stderr)
  assert.match(result.stdout, /^```mermaid\nflowchart LR/)
  assert.equal(result.stdout.match(/Changed · src\/b.ts/g)?.length, 1)
  const baseOnly = run(['-e', 'old=removed.ts', '-b', 'HEAD', '-c', 'old.ts', '--graph', 'mermaid'])
  assert.equal(baseOnly.status, 0, baseOnly.stderr)
  assert.match(baseOnly.stdout, /\|base\|/)
  assert.match(result.stdout, /configured input/)
  assert.match(result.stdout, /Incomplete analysis/)
  assert.match(result.stdout, /No known consumer/)
  assert.match(result.stdout, /label#34;#96;#35;/)
  assert.ok(readFileSync(summary, 'utf8').endsWith(result.stdout))
  assert.equal(run([...args, '-b', 'HEAD', '--graph', 'dot']).status, 2)
})

test('Mermaid bounds fan-out while the JSON report keeps the whole selection', t => {
  const { run } = repo(t, suite)
  const args = Array.from({length: 25}, (_, i) => ['-e', 'app' + i + '=src/a.ts']).flat()
  const graph = run([...args, '-c', 'src/b.ts', '--graph', 'mermaid'])
  assert.equal(graph.status, 0, graph.stderr)
  assert.match(graph.stdout, /5 additional entries/)
  assert.equal(JSON.parse(run([...args, '-c', 'src/b.ts', '--json']).stdout).entries.length, 25)
})

test('paths and runner formats select uncertain entries, and -z separates items with NUL', t => {
  const { root, write, run } = repo(t, { ...suite, 'src/my dir/d.test.ts': 'import(variable)' })
  write({ 'src/b.ts': 'export const b = 2' })
  const args = ['-e', 'src/**/*.test.ts', '-b', 'main']
  assert.equal(run([...args, '-f', 'paths']).stdout, 'src/a.test.ts\nsrc/my dir/d.test.ts\n')
  assert.equal(run([...args, '-f', 'vitest']).stdout, '--passWithNoTests\nsrc/a.test.ts\nsrc/my dir/d.test.ts\n')
  assert.equal(run([...args, '-f', 'paths', '--no-strict']).stdout, 'src/a.test.ts\n')
  assert.equal(run([...args, '--names']).stdout, 'src/a.test.ts\n', 'names reports, it does not run')
  assert.equal(run([...args, '-f', 'paths', '-z']).stdout, 'src/a.test.ts\0src/my dir/d.test.ts\0')
  assert.equal(run([...args, '-f', 'jest', '--null']).stdout, '--passWithNoTests\0--runTestsByPath\0src/a.test.ts\0src/my dir/d.test.ts\0')
  assert.equal(run([...args, '-z']).status, 2, '-z needs a list format')
  if (process.platform === 'win32') return
  // The documented recipe: xargs -0 keeps a path with a space whole.
  write({ 'echo.cjs': 'console.log(JSON.stringify(process.argv.slice(2)))' })
  const xargs = spawnSync('sh', ['-c', `'${process.execPath}' '${cli}' -e 'src/**/*.test.ts' -b main -f vitest -z | xargs -0 '${process.execPath}' echo.cjs`], { cwd: root, encoding: 'utf8' })
  assert.equal(xargs.stdout, '["--passWithNoTests","src/a.test.ts","src/my dir/d.test.ts"]\n', xargs.stderr)
})

test('a command gets every root of a hit entry, and repeats an argument holding a placeholder', t => {
  const { write, run } = repo(t, suite)
  const echo = ['--', process.execPath, '-e', 'console.log(JSON.stringify(process.argv.slice(1)))']
  write({ 'src/c.ts': 'export const c = 2' })
  const args = ['-e', 'group=src/a.test.ts,src/c.test.ts', '-e', 'other=src/a.ts', '-b', 'main']
  assert.equal(run([...args, ...echo, 'x', '--file={files}', '{names}']).stdout, '["x","--file=src/a.test.ts","--file=src/c.test.ts","group"]\n')
  assert.equal(run([...args, '-f', 'paths']).stdout, 'src/a.test.ts\nsrc/c.test.ts\n')
  const output = join(mkdtempSync(join(tmpdir(), 'affected-out-')), 'out')
  t.after(() => rmSync(dirname(output), { recursive: true, force: true }))
  assert.equal(run([...args, '--github-output'], { GITHUB_OUTPUT: output }).status, 0)
  assert.match(readFileSync(output, 'utf8'), /^files=\["src\/a.test.ts","src\/c.test.ts"\]$/m)
  assert.deepEqual(substitute(['--x={files}', '-y'], ['a', 'b'], undefined), ['--x=a', '--x=b', '-y'])
  assert.deepEqual(substitute(['--x={files}'], undefined, undefined), [], 'no file list drops the argument')
})

test('papercuts: version, empty commands, --types over the config, and GitHub files checked first', t => {
  const { write, run } = repo(t, { ...suite, 'src/t.test.ts': "import type { B } from './tb'", 'src/tb.ts': 'export type B = 1',
    'affected.config.json': JSON.stringify({ entries: { t: 'src/t.test.ts' }, base: 'main', types: false }) })
  const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as { version: string }
  assert.equal(run(['-V']).stdout, `affected ${pkg.version}\n`)
  assert.equal(run(['--version']).status, 0)

  const empty = run(['--'])
  assert.equal(empty.status, 2)
  assert.match(empty.stderr, /missing command after --/)

  write({ 'src/tb.ts': 'export type B = 2' })
  assert.equal(run(['--names']).stdout, '', 'the config turns types off')
  assert.equal(run(['--types', '--names']).stdout, 't\n', '--types wins over the config')
  assert.equal(run(['--types', '--no-types', '--names']).stdout, '', 'the last flag wins')

  const unset = run(['--names', '--github-output'], { GITHUB_OUTPUT: '' })
  assert.equal(unset.status, 2)
  assert.equal(unset.stdout, '', 'nothing is printed before the error')
  assert.equal(unset.stderr, 'affected: --github-output needs $GITHUB_OUTPUT\n')
})

test('a failed analysis or runner still writes outputs and runs everything', t => {
  const { root, write, run } = repo(t, { ...suite, ...fakeVitest })
  const echo = ['--', process.execPath, '-e', 'console.log(JSON.stringify(process.argv.slice(1)))']
  const output = join(root, '.out')
  const failed = run(['-e', 'src/*.test.ts', '-b', 'no-such-ref', '--github-output', ...echo, '{files}'], { GITHUB_OUTPUT: output })
  assert.equal(failed.status, 0, failed.stderr)
  assert.equal(failed.stdout, '["src/[id].test.ts","src/a.test.ts","src/c.test.ts"]\n')
  assert.match(readFileSync(output, 'utf8'), /^affected=\["src\/\[id\].test.ts","src\/a.test.ts","src\/c.test.ts"\]\nany=true\nfiles=\[.*\]\nmatrix=.*\ncount=3\ntotal=3\n$/)

  write({ 'node_modules/vitest/node.mjs': 'export async function createVitest() { throw new Error("broken config") }', '.out': '' })
  const broken = run(['tests', '-b', 'main', '--github-output', ...echo, 'run', '{files}'], { GITHUB_OUTPUT: output })
  assert.equal(broken.status, 0, broken.stderr)
  assert.equal(broken.stdout, '["run"]\n', 'the runner runs its whole suite')
  assert.match(broken.stderr, /broken config\naffected: running everything/)
  assert.match(readFileSync(output, 'utf8'), /^affected=\[\]\nany=true\n/)
  assert.equal(run(['tests', '-b', 'main']).status, 2, 'without a command a broken runner is an error')
})

test('Windows commands start without a shell; .cmd shims get cmd.exe quoting', () => {
  assert.equal(quoteCmdArgument('plain'), '^"plain^"')
  assert.equal(quoteCmdArgument('a b&c'), '^"a^ b^&c^"')
  assert.equal(quoteCmdArgument('say "hi"'), '^"say^ \\^"hi\\^"^"')
  assert.equal(quoteCmdArgument('dir\\'), '^"dir\\\\^"', 'trailing backslashes double before the closing quote')
  assert.equal(quoteCmdArgument('%PATH%'), '^"^%PATH^%^"')
  assert.equal(quoteCmdArgument('|', true), '^^^"^^^|^^^"', 'shims escape twice')
  const env = { PATH: ['C:\\bin', 'C:\\node'].join(';'), PATHEXT: '.EXE;.CMD' }
  const files = new Set(['C:\\node/pnpm.CMD', 'C:\\bin/git.EXE', 'C:\\node/node_modules/.bin/vitest.cmd'].map(file => file.replace(/\//g, sep)))
  const exists = (path: string) => files.has(path)
  assert.deepEqual(spawnCommand('pnpm', ['a b', 'x&y'], 'linux', env, exists), { file: 'pnpm', args: ['a b', 'x&y'], windowsVerbatimArguments: false })
  if (sep === '\\') {
    assert.deepEqual(spawnCommand('git', ['a b'], 'win32', env, exists), { file: 'C:\\bin\\git.EXE', args: ['a b'], windowsVerbatimArguments: false })
    const pnpm = spawnCommand('pnpm', ['a b', 'x&y'], 'win32', env, exists)
    assert.equal(pnpm.file, 'cmd.exe')
    assert.deepEqual(pnpm.args, ['/d', '/s', '/c', '"C:\\node\\pnpm.CMD ^"a^ b^" ^"x^&y^""'])
    assert.equal(pnpm.windowsVerbatimArguments, true)
  }
  assert.equal(whichWindows('pnpm', { PATH: '' }, () => true), undefined, 'the working directory is not searched')
})
