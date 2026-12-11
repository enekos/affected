import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { coverage } from '../src/coverage.ts'

const require = createRequire(import.meta.url)
const jest = require.resolve('jest/bin/jest')
const plugin = require('@enekos/affected/jest')

test('Jest worker collection preserves TypeScript coverage across suites, resets and workers', t => {
  const cwd = realpathSync.native(mkdtempSync(join(tmpdir(), 'affected-jest-')))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const source = join(cwd, 'choose.ts')
  writeFileSync(source, 'type Value = number\n')
  execFileSync('git', ['init', '-q'], { cwd })
  execFileSync('git', ['add', 'choose.ts'], { cwd })
  execFileSync('git', ['-c', 'user.name=Test', '-c', 'user.email=test@example.com', 'commit', '-qm', 'base'], { cwd })
  writeFileSync(source, [
    'type Value = number',
    'export function choose(value: Value) {',
    "  if (value > 0) return 'positive'",
    "  return 'other'",
    '}',
    "export function unused(): string { return 'never' }",
  ].join('\n'))
  for (let index = 0; index < 4; index++) {
    writeFileSync(join(cwd, `${index}.test.js`), `test('positive', () => {
      expect(require('./choose').choose(2)).toBe('positive');
      jest.resetModules();
      expect(require('./choose').choose(1)).toBe('positive');
    });`)
  }
  const common = { rootDir: cwd, coverageProvider: 'v8', coverageReporters: ['json'],
    transform: { '^.+\\.ts$': [require.resolve('@swc/jest'), { jsc: { parser: { syntax: 'typescript' } }, module: { type: 'commonjs' } }] } }
  const run = (name: string, stock: boolean, workers: string) => {
    const directory = join(cwd, name)
    const config = { ...common, coverageDirectory: directory, collectCoverage: stock, ...(!stock && { ...plugin.project, reporters: [plugin.reporter] }) }
    const outcome = spawnSync(process.execPath, [jest, '--config', JSON.stringify(config), workers], { cwd, encoding: 'utf8' })
    assert.equal(outcome.status, 0, outcome.stdout + outcome.stderr)
    const report = JSON.parse(readFileSync(join(directory, 'coverage-final.json'), 'utf8'))
    assert.deepEqual(Object.keys(report), [source])
    assert.ok(Object.values(report[source].f).includes(0))
    assert.ok(Object.values(report[source].f).includes(8))
    const diff = coverage({ cwd, reports: [join(directory, 'coverage-final.json')], base: 'HEAD' }).diff
    assert.ok(diff && diff.lines.covered > 0 && diff.lines.covered < diff.lines.total)
    assert.deepEqual(diff.files.map(file => file.path), ['choose.ts'])
    return { file: report[source], diff }
  }
  const stock = run('stock', true, '--runInBand')
  assert.deepEqual(run('serial', false, '--runInBand'), stock)
  assert.deepEqual(run('parallel', false, '--maxWorkers=2'), stock)
})

test('Jest reports an unmappable transform and an unconfigured project', t => {
  const cwd = mkdtempSync(join(tmpdir(), 'affected-jest-unmapped-'))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  writeFileSync(join(cwd, 'value.ts'), 'export const value: number = 1')
  writeFileSync(join(cwd, 'transform.cjs'), "exports.process = () => ({ code: 'exports.value = 1' });")
  writeFileSync(join(cwd, 'value.test.js'), "test('value', () => expect(require('./value.ts').value).toBe(1))")
  for (const [options, expected] of [[plugin.project, 'without a source map'], [{}, 'Missing worker coverage']] as const) {
    const config = { ...options, rootDir: cwd, coverageDirectory: join(cwd, 'coverage'), reporters: ['default', plugin.reporter],
      transform: { '^.+\\.ts$': join(cwd, 'transform.cjs') } }
    const outcome = spawnSync(process.execPath, [jest, '--config', JSON.stringify(config), '--runInBand'], { cwd, encoding: 'utf8' })
    assert.notEqual(outcome.status, 0)
    assert.ok(outcome.stderr.includes(expected), outcome.stderr)
  }
})
