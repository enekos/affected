import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { fileURLToPath } from 'node:url'
import { affected, affectedAsync, detectBase, fromNftTrace, links, shadowPlan, compareShadow } from '../src/index.ts'

const cli = fileURLToPath(new URL('../src/cli.ts', import.meta.url))

function repo(t: TestContext, files: Record<string, string>) {
  const root = mkdtempSync(join(tmpdir(), 'affected-'))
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
  return { root, write }
}

const app = {
  'jobs/tsconfig.json': '{ "include": ["prompts"] }',
  'jobs/prompts/index.ts': "export * from './build.js'",
  'jobs/prompts/build.ts': "import { limit } from '../limits.js'\nexport const build = () => limit",
  'jobs/limits.ts': 'export const limit = 1',
  'web/main.ts': "import './view'",
  'web/view.ts': 'export {}',
}

test('reports which entries a diff reaches and why', t => {
  const { root, write } = repo(t, app)
  write({ 'jobs/limits.ts': 'export const limit = 2' })
  const result = affected({
    cwd: root,
    entries: { jobs: 'jobs/tsconfig.json', web: ['web/main.ts'] },
    base: 'main',
  })
  assert.deepEqual(result.hit, ['jobs'])
  assert.equal(result.any, true)
  assert.equal(result.has('web'), false)
  assert.deepEqual(result.why('jobs'), ['jobs/prompts/build.ts', 'jobs/limits.ts'])
  assert.equal(result.why('web'), undefined)
  assert.deepEqual(result.changed, ['jobs/limits.ts'])
  assert.deepEqual(result.entry('web').files, ['web/main.ts', 'web/view.ts'])
  assert.equal(
    result.toString(),
    'jobs  ← jobs/limits.ts  via jobs/prompts/build.ts\nweb  unaffected',
  )
  // @ts-expect-error entry names are checked at compile time
  assert.throws(() => result.has('jbos'), /Unknown entry "jbos"/)
})

test('accepts explicit changes and runs off the main thread', async t => {
  const { root } = repo(t, app)
  const result = await affectedAsync({ cwd: root, entries: { web: 'web/main.ts' }, changed: ['web/view.ts'] })
  assert.deepEqual(result.why('web'), ['web/main.ts', 'web/view.ts'])
})

test('surfaces errors as exceptions', t => {
  const { root } = repo(t, app)
  assert.throws(() => affected({ cwd: root, entries: { x: 'missing/tsconfig.json' }, base: 'main' }), /entry not found/)
  assert.throws(() => affected({ cwd: root, entries: { x: 'web/main.ts' } }), /pass `base` or `changed`/)
  assert.throws(() => affected({ cwd: root, entries: { x: 'web/main.ts' }, base: 'nope' }), /merge-base/)
})

test('the CLI prints one line per entry and signals hits through the exit code', t => {
  const { root, write } = repo(t, app)
  write({ 'web/view.ts': 'export const v = 1' })
  const run = (...args: string[]) => spawnSync(process.execPath, [cli, ...args], { cwd: root, encoding: 'utf8' })

  const human = run('-e', 'jobs=jobs/tsconfig.json', '-e', 'web=web/main.ts', '-b', 'main', '--exit-code')
  assert.equal(human.status, 0)
  assert.equal(human.stdout, 'jobs  unaffected\nweb  ← web/view.ts  via web/main.ts\n')

  const json = JSON.parse(run('-e', 'web=web/main.ts', '-b', 'main', '--json').stdout)
  assert.deepEqual(json.entries[0].hits, ['web/view.ts'])

  const none = run('-e', 'jobs=jobs/tsconfig.json', '-c', 'README.md', '--exit-code')
  assert.equal(none.status, 1)

  const stdin = spawnSync(process.execPath, [cli, '-e', 'jobs=jobs/tsconfig.json', '-c', '-'], {
    cwd: root,
    encoding: 'utf8',
    input: 'jobs/limits.ts\n',
  })
  assert.match(stdin.stdout, /^jobs {2}← jobs\/limits\.ts/)

  const usage = run('-b', 'main')
  assert.equal(usage.status, 2)
  assert.match(usage.stderr, /pass at least one --entry/)
})

test('inputs and globals hit entries no import reaches', t => {
  const { root, write } = repo(t, { ...app, 'jobs/templates/mail.hbs': 'hi', 'pnpm-lock.yaml': 'v1' })
  write({ 'jobs/templates/mail.hbs': 'hello' })
  const entries = { jobs: { from: 'jobs/tsconfig.json', inputs: ['jobs/templates/**'] }, web: 'web/main.ts' } as const
  const result = affected({ cwd: root, entries, base: 'main' })
  assert.deepEqual(result.hit, ['jobs'])
  assert.deepEqual(result.why('jobs'), ['jobs/templates/mail.hbs'])

  write({ 'pnpm-lock.yaml': 'v2' })
  const all = affected({ cwd: root, entries, base: 'main', globals: ['pnpm-lock.yaml'] })
  assert.deepEqual(all.hit, ['jobs', 'web'])
})

test("base 'auto' follows the CI's pull request target", () => {
  assert.equal(detectBase({ AFFECTED_BASE: 'origin/release' }), 'origin/release')
  assert.equal(detectBase({ GITHUB_BASE_REF: 'main' }), 'origin/main')
  assert.equal(detectBase({ CI_MERGE_REQUEST_TARGET_BRANCH_NAME: 'develop' }), 'origin/develop')
  assert.equal(detectBase({ SYSTEM_PULLREQUEST_TARGETBRANCH: 'refs/heads/main' }), 'origin/main')
  assert.equal(detectBase({}, tmpdir()), 'origin/HEAD')
})

test("base 'auto' outside CI is the layer below in a gh stack", t => {
  const { root } = repo(t, { 'a.ts': 'export const a = 1' })
  const stack = { trunk: { branch: 'main' }, branches: [{ branch: 'one' }, { branch: 'two' }] }
  writeFileSync(join(root, '.git/gh-stack'), JSON.stringify({ schemaVersion: 1, stacks: [stack] }))
  execFileSync('git', ['-C', root, 'switch', '-qc', 'one'])
  assert.equal(detectBase({}, root), 'origin/main')
  execFileSync('git', ['-C', root, 'switch', '-qc', 'two'])
  assert.equal(detectBase({}, root), 'one')
  assert.equal(detectBase({ GITHUB_BASE_REF: 'one' }, root), 'origin/one')
})

test('the CLI lists hit names and writes GitHub outputs', t => {
  const { root, write } = repo(t, app)
  write({ 'web/view.ts': 'export const v = 1', 'global.yml': 'v2' })
  const output = join(root, 'github-output')
  const run = (...args: string[]) =>
    spawnSync(process.execPath, [cli, ...args], { cwd: root, encoding: 'utf8', env: { ...process.env, GITHUB_OUTPUT: output } })

  const names = run('-e', 'jobs=jobs/tsconfig.json', '-e', 'web=web/main.ts', '-b', 'main', '--names', '--github-output')
  assert.equal(names.stdout, 'web\n')
  assert.equal(readFileSync(output, 'utf8'),
    'affected=["web"]\nany=true\nfiles=["web/main.ts"]\nmatrix={"entry":["web"]}\ncount=1\ntotal=2\n')

  const global = run('-e', 'jobs=jobs/tsconfig.json', '-b', 'main', '-g', 'global.yml', '--names')
  assert.equal(global.stdout, 'jobs\n')

  const input = run('-e', 'jobs=jobs/tsconfig.json', '-b', 'main', '-i', 'jobs=web/**', '--names')
  assert.equal(input.stdout, 'jobs\n')
  assert.match(run('-e', 'jobs=jobs/tsconfig.json', '-b', 'main', '-i', 'nope=x').stderr, /unknown entry "nope"/)
})

test('strict selection and revision-specific trace explanations', async t => {
  const { root, write } = repo(t, { 'entry.ts': 'export const load = (id: string) => import(id)', 'real.ts': 'export {}', 'other.ts': '' })
  write({ 'real.ts': 'export const changed = 1' })
  const options = { cwd: root, entries: { app: 'entry.ts', other: 'other.ts' }, base: 'main' }
  const advisory = affected(options)
  assert.deepEqual(advisory.hit, [])
  assert.equal(advisory.entry('app').status, 'unknown')
  assert.ok(advisory.entry('app').diagnostics.some(d => d.file === 'entry.ts' && d.expression === 'import(id)' && d.revision === 'head'))
  assert.deepEqual(affected({ ...options, strict: true }).hit, ['app'])
  assert.deepEqual(affected({ ...options, strict: true, changed: [] }).hit, [])
  const trace = fromNftTrace({ reasons: new Map([['real.ts', { parents: new Set(['entry.ts']) }]]) }, 'base')
  const result = await affectedAsync({ ...options, trace })
  assert.deepEqual(result.why('app'), ['entry.ts', 'real.ts'])
  const why = result.why('app', { details: true })
  assert.equal(why.reason, 'trace')
  assert.equal(why.revision, 'base')
  assert.deepEqual(why.traceSteps, ['real.ts'])
  assert.deepEqual(affected({ cwd: root, entries: options.entries, changed: ['real.ts'], trace }).hit, [])
})

test('links declare the dependencies no import shows', async t => {
  const { root, write } = repo(t, {
    'src/job.test.ts': "import { LineItem } from './generated/LineItem'\nimport '#gen/events'\nrender('offer')",
    'src/generated/LineItem.ts': 'export const LineItem = 1',
    'src/__snapshots__/job.test.ts.snap': 'exports[`a`] = 1',
    'proto/line_item.proto': 'message LineItem {}',
    'schemas/events/created.json': '{}',
    'emails/offer.ejs': '<b>offer</b>',
    'emails/reject.ejs': '<b>no</b>',
  })
  const options = {
    cwd: root,
    entries: { job: 'src/job.test.ts' },
    base: 'main',
    links: [
      { from: 'src/generated/<name>.ts', to: 'proto/<name|snake>.proto' },
      { import: '#gen/<kind>', to: 'schemas/<kind>/**' },
      { from: 'src/**/*.ts', match: /RENDER\('(?<template>\w+)'\)/i, to: 'emails/<template>.ejs' },
      ...links.snapshots(),
    ],
  }
  assert.deepEqual(affected(options).entry('job').diagnostics, [])
  write({ 'emails/reject.ejs': '<b>sorry</b>' })
  assert.deepEqual(affected(options).hit, [])
  for (const [file, chain] of [
    ['proto/line_item.proto', ['src/job.test.ts', 'src/generated/LineItem.ts', 'proto/line_item.proto']],
    ['schemas/events/created.json', ['src/job.test.ts', 'schemas/events/created.json']],
    ['emails/offer.ejs', ['src/job.test.ts', 'emails/offer.ejs']],
    ['src/__snapshots__/job.test.ts.snap', ['src/job.test.ts', 'src/__snapshots__/job.test.ts.snap']],
  ] as const) {
    const why = (await affectedAsync({ ...options, changed: [file] })).why('job', { details: true })
    assert.deepEqual([why.reason, why.chain], ['link', chain])
  }
  // @ts-expect-error the direct API also rejects mixed matchers at runtime
  assert.throws(() => affected({ ...options, links: [{ from: 'src/**', import: '#gen/*', to: 'schemas/**' }] }), /invalid link 0/)
  assert.throws(() => affected({ ...options, links: [{ from: 'a/<name>.ts', to: 'b/<nmae>.ts' }] }), /invalid link 0: `<nmae>` is not captured/)
})

test('a link target in another repo sees that checkout\'s changes', t => {
  const api = repo(t, { 'proto/user.proto': 'message User {}', 'README.md': '' })
  const { root } = repo(t, { 'src/app.ts': "import { User } from '@acme/api-client/user'" })
  const options = {
    cwd: root,
    entries: { app: 'src/app.ts' },
    base: 'main',
    links: links.packageSource('@acme/api-client', 'api:proto/**'),
    repos: { api: api.root },
  }
  api.write({ 'README.md': 'docs' })
  assert.deepEqual(affected(options).hit, [])
  api.write({ 'proto/user.proto': 'message User { string id = 1; }' })
  const result = affected(options)
  assert.deepEqual(result.hit, ['app'])
  assert.match(result.why('app')?.at(-1) ?? '', /^\.\.\/.*\/proto\/user\.proto$/)
  assert.deepEqual(affected({ ...options, repos: { api: { path: api.root, changed: ['README.md'] } } }).hit, [])
  assert.throws(() => affected({ ...options, repos: {} }), /`api` is not in `repos`/)
})

test('globs in entry paths expand, and a path that exists is literal', t => {
  const { root } = repo(t, { 'src/a.ts': 'import "./b"', 'src/b.ts': '', 'src/[id].ts': '', 'src/i.ts': '' })
  const result = affected({ cwd: root, changed: ['src/b.ts'], entries: { all: ['src/a.ts', 'src/[ab]*.ts'], page: 'src/[id].ts' } })
  assert.deepEqual(result.hit, ['all'])
  assert.deepEqual(affected({ cwd: root, changed: ['src/[id].ts'], entries: { page: 'src/[id].ts', glob: ['src/*.ts'] } }).hit, ['page', 'glob'])
  assert.throws(() => affected({ cwd: root, changed: [], entries: { none: ['gone/*.ts'] } }), /entry not found/)
})

test('shadow comparison finds skipped failures and reports incomplete full runs', t => {
  const { root } = repo(t, { 'a.test.ts': 'import "./leaf"', 'b.test.ts': '', 'leaf.ts': '' })
  const entries = { alpha: 'a.test.ts', beta: ['b.test.ts'] }
  const plan = shadowPlan(affected({ cwd: root, entries, changed: ['leaf.ts'] }), entries, root)
  const full = { success: false, testResults: [
    { name: join(root, 'a.test.ts'), status: 'passed' },
    { name: join(root, 'b.test.ts'), status: 'failed' },
  ] }
  assert.deepEqual(compareShadow(plan, full, root), { candidates: 2, selected: 1, executedSuites: 2,
    failed: ['b.test.ts'], missed: ['b.test.ts'], missingResults: [] })
  assert.deepEqual(compareShadow(plan, { testResults: full.testResults.slice(1) }, root).missingResults, ['a.test.ts'])
  assert.throws(() => compareShadow(plan, { success: false, testResults: full.testResults.slice(0, 1) }, root), /without identifying/)
  assert.throws(() => compareShadow({}, full, root), /Invalid shadow plan/)
  const focused = { success: false, testResults: [
    { name: join(root, 'a.test.ts'), status: 'focused', assertionResults: [{ status: 'passed' }, { status: 'pending' }] },
    { name: join(root, 'b.test.ts'), status: 'focused', assertionResults: [{ status: 'failed' }] },
  ] }
  assert.deepEqual(compareShadow(plan, focused, root), { candidates: 2, selected: 1, executedSuites: 2,
    failed: ['b.test.ts'], missed: ['b.test.ts'], missingResults: [] })
  const run = (...args: string[]) => spawnSync(process.execPath, [cli, ...args], { cwd: root, encoding: 'utf8' })
  assert.equal(run('-e','a=a.test.ts','-e','b=b.test.ts','-c','leaf.ts','--shadow-out','plan.json').status, 0)
  const echo = ['--', process.execPath, '-e', 'console.log(JSON.stringify(process.argv.slice(1)))']
  const shadowRun = run('-e','a=a.test.ts','-e','b=b.test.ts','-c','leaf.ts','--shadow-out','plan2.json',...echo,'{files}')
  assert.equal(shadowRun.status, 0)
  assert.equal(shadowRun.stdout, '["a.test.ts","b.test.ts"]\n', 'a shadow run runs every entry')
  assert.match(shadowRun.stderr, /1 of 2 entries affected; shadow run/)
  assert.deepEqual(JSON.parse(readFileSync(join(root, 'plan2.json'), 'utf8')), JSON.parse(readFileSync(join(root, 'plan.json'), 'utf8')))
  assert.equal(run('-e','a=a.test.ts','-c','leaf.ts','--shadow-out','p.json','--exit-code').status, 2)
  writeFileSync(join(root,'results.json'),JSON.stringify(full))
  const compare = run('--compare-shadow','plan.json','--results','results.json')
  assert.equal(compare.status, 1)
  assert.deepEqual(JSON.parse(compare.stdout).missed, ['b.test.ts'])
  assert.equal(run('-e','a=a.test.ts','--misspelled').status, 2)
})

test('Playwright shadow comparison reads nested suites, flaky retries and global errors', () => {
  const plan = { version: 1, runner: 'playwright', entries: [
    { name: '[a] › x.spec.ts', path: 'e2e/x.spec.ts', selected: true, reason: null },
    { name: '[a] › y.spec.ts', path: 'e2e/y.spec.ts', selected: false, reason: null },
    { name: '[a] › z.spec.ts', path: 'e2e/z.spec.ts', selected: false, reason: null },
  ] }
  const test = (projectName: string, status: string) => ({ projectName, status, results: [] })
  const results = { config: {}, errors: [], stats: { unexpected: 1 }, suites: [
    { title: 'x.spec.ts', file: 'x.spec.ts', specs: [], suites: [{ title: 'group', specs: [{ file: 'x.spec.ts', tests: [test('a', 'expected')] }] }] },
    { title: 'y.spec.ts', file: 'y.spec.ts', specs: [{ file: 'y.spec.ts', tests: [test('a', 'unexpected')] }] },
    { title: 'z.spec.ts', file: 'z.spec.ts', specs: [{ file: 'z.spec.ts', tests: [test('a', 'flaky')] }] },
  ] }
  assert.deepEqual(compareShadow(plan, results), { candidates: 3, selected: 1, executedSuites: 3, failed: ['[a] › y.spec.ts'],
    missed: ['[a] › y.spec.ts'], missingResults: [], flaky: ['[a] › z.spec.ts'] })
  assert.throws(() => compareShadow(plan, { suites: [results.suites[0]], errors: [{ message: 'global setup' }] }), /without identifying/)
  assert.throws(() => compareShadow(plan, { testResults: [] }), /needs Playwright JSON/)
  assert.throws(() => compareShadow({ ...plan, runner: undefined }, results), /Vitest or Jest/)
})

test('explain lists every chain when asked, and the graph exports', t => {
  const { root, write } = repo(t, {
    'web/main.ts': "import './a'\nimport './b'",
    'web/a.ts': "import './shared'",
    'web/b.ts': "import './shared'",
    'web/shared.ts': 'export const s = 1',
    'other.ts': 'export {}',
  })
  write({ 'web/shared.ts': 'export const s = 2' })
  const options = { cwd: root, entries: { web: 'web/main.ts', other: 'other.ts' }, base: 'main' }
  const plain = affected(options)
  assert.throws(() => plain.explain('web'), /was not explained/)
  const result = affected({ ...options, explain: ['web'], explainLimit: 5 })
  assert.deepEqual(result.explain('web'), {
    entry: 'web',
    chains: [{ side: 'head', files: ['web/main.ts', 'web/a.ts', 'web/shared.ts'] }, { side: 'head', files: ['web/main.ts', 'web/b.ts', 'web/shared.ts'] }],
    truncated: false,
  })
  assert.throws(() => result.explain('other'), /was not explained/)
  assert.equal(affected({ ...options, explain: true, explainLimit: 1 }).explain('web').truncated, true)
  const dot = affected({ ...options, graph: 'dot' }).dot
  assert.match(dot ?? '', /^digraph affected \{/)
  const graph = affected({ ...options, graph: 'json' }).graph
  assert.deepEqual(graph?.entries.map(entry => entry.name), ['web', 'other'])
  assert.equal(graph?.edges.length, 4)
})
