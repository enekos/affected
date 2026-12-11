import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'

const require = createRequire(import.meta.url)
const jest = require.resolve('jest/bin/jest')
const plugin = require('@enekos/affected/jest')

test('Jest worker collection preserves TypeScript coverage across suites, resets and workers', t => {
  const cwd = realpathSync(mkdtempSync(join(tmpdir(), 'affected-jest-')))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const source = join(cwd, 'choose.ts')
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
    return report[source]
  }
  const stock = run('stock', true, '--runInBand')
  assert.deepEqual(run('serial', false, '--runInBand'), stock)
  assert.deepEqual(run('parallel', false, '--maxWorkers=2'), stock)
})
