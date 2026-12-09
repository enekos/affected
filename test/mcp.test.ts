import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { createInterface } from 'node:readline'
import test, { type TestContext } from 'node:test'
import { fileURLToPath } from 'node:url'

const cli = fileURLToPath(new URL('../src/cli.ts', import.meta.url))

const files: Record<string, string> = {
  'src/a.ts': "import { b } from './b'\nexport const a = b",
  'src/b.ts': 'export const b = 1',
  'src/c.ts': 'export const c = 1',
  'src/a.test.ts': "import { a } from './a'",
  'src/c.test.ts': "import { c } from './c'",
  'test/setup.ts': 'export {}',
  // A stand-in for Vitest's discovery interface, so the test runs without installing it.
  'node_modules/vitest/package.json': JSON.stringify({ name: 'vitest', exports: { './node': './node.mjs' } }),
  'node_modules/vitest/node.mjs': `import { join } from 'node:path'
export async function createVitest(mode, options) {
  const root = options.root
  console.log('vitest noise on stdout')
  const project = { config: { setupFiles: [join(root, 'test/setup.ts')], globalSetup: [] }, vite: { config: { configFile: join(root, 'vitest.config.ts') } } }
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
  '.gitignore': 'node_modules/\n',
}

function repo(t: TestContext, extra: Record<string, string> = {}) {
  const root = mkdtempSync(join(tmpdir(), 'affected-mcp-'))
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }))
  const write = (changes: Record<string, string>) => {
    for (const [path, contents] of Object.entries(changes)) {
      mkdirSync(dirname(join(root, path)), { recursive: true })
      writeFileSync(join(root, path), contents)
    }
  }
  const git = (...args: string[]) => execFileSync('git', ['-C', root, ...args], { stdio: 'pipe' })
  git('init', '-q', '-b', 'main')
  git('config', 'user.email', 'test@localhost')
  git('config', 'user.name', 'Test')
  write({ ...files, ...extra })
  git('add', '-A')
  git('commit', '-qm', 'base')
  return { root, write }
}

interface Response { id: number | null; result?: any; error?: { code: number; message: string } }

/** Start `affected mcp`, with a request function that resolves with the response of the same id. */
function server(t: TestContext, args: string[]) {
  const child = spawn(process.execPath, [cli, 'mcp', ...args], { stdio: ['pipe', 'pipe', 'pipe'] })
  t.after(() => child.kill())
  let stderr = ''
  child.stderr.on('data', chunk => { stderr += chunk })
  const waiting = new Map<number | null, (response: Response) => void>()
  const lines: string[] = []
  createInterface({ input: child.stdout }).on('line', line => {
    lines.push(line)
    const response = JSON.parse(line) as Response
    waiting.get(response.id)?.(response)
    waiting.delete(response.id)
  })
  let next = 1
  const send = (raw: string) => child.stdin.write(raw + '\n')
  const request = (method: string, params?: object): Promise<Response> => {
    const id = next++
    const done = new Promise<Response>(resolve => waiting.set(id, resolve))
    send(JSON.stringify({ jsonrpc: '2.0', id, method, ...(params && { params }) }))
    return done
  }
  const call = async (name: string, args: object = {}) => {
    const response = await request('tools/call', { name, arguments: args })
    assert.equal(response.error, undefined, JSON.stringify(response.error))
    return response.result as { isError?: boolean; structuredContent?: any; content: { type: string; text: string }[] }
  }
  const raw = (line: string): Promise<Response> => {
    const done = new Promise<Response>(resolve => waiting.set(null, resolve))
    send(line)
    return done
  }
  const notify = (method: string) => send(JSON.stringify({ jsonrpc: '2.0', method }))
  const close = () => new Promise<number | null>(resolve => { child.on('close', resolve); child.stdin.end() })
  return { request, call, raw, notify, close, lines, stderr: () => stderr }
}

test('affected mcp serves the four tools over stdio', async t => {
  const { root, write } = repo(t)
  const mcp = server(t, ['--cwd', root])

  const init = await mcp.request('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'test', version: '0' } })
  assert.equal(init.result.protocolVersion, '2025-06-18')
  assert.equal(init.result.serverInfo.name, 'affected')
  assert.deepEqual(init.result.capabilities, { tools: { listChanged: false } })
  // A notification gets no response: the next line on stdout answers tools/list.
  mcp.notify('notifications/initialized')

  const list = await mcp.request('tools/list')
  assert.deepEqual(list.result.tools.map((tool: { name: string }) => tool.name), ['affected_tests', 'why', 'blast_radius', 'entries'])
  for (const tool of list.result.tools) {
    assert.equal(tool.inputSchema.type, 'object')
    assert.ok(tool.description.length > 80)
  }

  const entries = await mcp.call('entries')
  assert.equal(entries.isError, undefined)
  assert.equal(entries.structuredContent.runner, 'vitest')
  assert.deepEqual(entries.structuredContent.entries.map((e: { name: string }) => e.name), ['src/a.test.ts', 'src/c.test.ts'])
  assert.deepEqual(JSON.parse(entries.content[0]!.text), entries.structuredContent)

  write({ 'src/b.ts': 'export const b = 2' })
  const tests = await mcp.call('affected_tests', { uncommitted: true })
  assert.equal(tests.isError, undefined, tests.content[0]?.text)
  const selection = tests.structuredContent
  assert.deepEqual(selection.changed, ['src/b.ts'])
  assert.deepEqual(selection.files, ['src/a.test.ts'])
  assert.deepEqual(selection.selected, [{ test: 'src/a.test.ts', path: 'src/a.test.ts', chain: ['src/a.test.ts', 'src/a.ts', 'src/b.ts'], reason: 'graph' }])
  assert.deepEqual(selection.uncertain, [])
  assert.equal(selection.command, 'npx vitest run --passWithNoTests src/a.test.ts')

  const base = await mcp.call('affected_tests', { base: 'main' })
  assert.deepEqual(base.structuredContent.files, ['src/a.test.ts'])

  const changed = await mcp.call('affected_tests', { changed: ['src/c.ts'] })
  assert.deepEqual(changed.structuredContent.files, ['src/c.test.ts'])

  const why = await mcp.call('why', { entry: 'src/a.test.ts', uncommitted: true })
  assert.equal(why.structuredContent.hit, true)
  assert.deepEqual(why.structuredContent.chain, ['src/a.test.ts', 'src/a.ts', 'src/b.ts'])
  assert.match(why.structuredContent.explanation, /reaches src\/b\.ts via src\/a\.ts/)

  const notHit = await mcp.call('why', { entry: join(root, 'src/c.test.ts'), uncommitted: true })
  assert.equal(notHit.structuredContent.hit, false)

  const radius = await mcp.call('blast_radius', { file: 'src/c.ts' })
  assert.equal(radius.isError, undefined, radius.content[0]?.text)
  assert.deepEqual(radius.structuredContent.reached.map((e: { name: string }) => e.name), ['src/c.test.ts'])
  assert.equal(radius.structuredContent.command, 'npx vitest run --passWithNoTests src/c.test.ts')

  const config = await mcp.call('blast_radius', { file: 'vitest.config.ts' })
  assert.equal(config.structuredContent.reached.length, 2)
  assert.equal(config.structuredContent.command, 'npx vitest run')

  // Every line on stdout is a protocol message, although the runner printed to stdout.
  assert.ok(mcp.lines.every(line => JSON.parse(line).jsonrpc === '2.0'))
  assert.match(mcp.stderr(), /vitest noise/)
  assert.equal(await mcp.close(), 0)
})

test('affected mcp reports errors without exiting', async t => {
  const { root } = repo(t)
  const mcp = server(t, ['--cwd', root])
  await mcp.request('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'test', version: '0' } })

  const unknownEntry = await mcp.call('why', { entry: 'src/a.test' })
  assert.equal(unknownEntry.isError, true)
  assert.match(unknownEntry.content[0]!.text, /unknown entry "src\/a\.test".*Did you mean: src\/a\.test\.ts/)

  const badBase = await mcp.call('affected_tests', { base: 'no-such-ref' })
  assert.equal(badBase.isError, true)

  const badArgs = await mcp.call('blast_radius', { file: 3 })
  assert.equal(badArgs.isError, true)
  assert.match(badArgs.content[0]!.text, /"file" must be a non-empty string/)

  const outside = await mcp.call('blast_radius', { file: '../elsewhere.ts' })
  assert.equal(outside.isError, true)

  const extra = await mcp.call('entries', { surprise: true })
  assert.equal(extra.isError, true)

  const unknownTool = await mcp.request('tools/call', { name: 'nope', arguments: {} })
  assert.equal(unknownTool.error?.code, -32602)

  const unknownMethod = await mcp.request('resources/list')
  assert.equal(unknownMethod.error?.code, -32601)

  const parse = await mcp.raw('{not json')
  assert.equal(parse.error?.code, -32700)

  assert.deepEqual((await mcp.request('ping')).result, {})
  // Still serving after every error.
  assert.equal((await mcp.call('entries')).isError, undefined)
  assert.equal(await mcp.close(), 0)
})

test('affected mcp reports a repository without a test runner as a tool error', async t => {
  const root = mkdtempSync(join(tmpdir(), 'affected-mcp-empty-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  writeFileSync(join(root, 'package.json'), '{}')
  execFileSync('git', ['init', '-q', root])
  const mcp = server(t, ['--cwd', root])
  const result = await mcp.call('entries')
  assert.equal(result.isError, true)
  assert.match(result.content[0]!.text, /test discovery failed: no Vitest, Jest or Playwright dependency/)
  assert.equal(await mcp.close(), 0)
})

test('affected mcp uses config entries when the config declares them', async t => {
  const { root, write } = repo(t, {
    'affected.config.json': JSON.stringify({ entries: { core: ['src/a.ts'], other: ['src/c.ts'] }, globals: ['.nvmrc'] }),
  })
  const mcp = server(t, ['--cwd', root])
  const entries = await mcp.call('entries')
  assert.equal(entries.structuredContent.source, 'affected.config')
  assert.deepEqual(entries.structuredContent.entries, [{ name: 'core', paths: ['src/a.ts'] }, { name: 'other', paths: ['src/c.ts'] }])
  const radius = await mcp.call('blast_radius', { file: 'src/b.ts' })
  assert.deepEqual(radius.structuredContent.reached, [{ name: 'core', path: 'src/a.ts', chain: ['src/a.ts', 'src/b.ts'], reason: 'graph' }])
  assert.equal(radius.structuredContent.command, null)
  write({ 'src/b.ts': 'export const b = 3' })
  const why = await mcp.call('why', { entry: 'core', uncommitted: true })
  assert.deepEqual(why.structuredContent.hits, ['src/b.ts'])
  assert.equal(await mcp.close(), 0)
})
