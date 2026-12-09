import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, statSync, writeFileSync } from 'node:fs'
import { isAbsolute, join, relative, resolve, sep } from 'node:path'
import { fileURLToPath } from 'node:url'
import type { Page, TestInfo, TestType } from '@playwright/test'

/** One observed test: the spec's test-list line and every repository file its pages loaded. */
export interface Observation {
  readonly name: string
  readonly files: readonly string[]
}

/** Set to a directory to record observations; unset, the fixture does nothing. */
export const OBSERVE_ENV = 'AFFECTED_OBSERVE_DIR'

const SOURCE_MAP = /[#@]\s*sourceMappingURL=([^\s'"*]+)\s*(?:\*\/)?\s*$/m

interface SourceMap {
  sourceRoot?: string
  sources?: (string | null)[]
}

/** The repository file a served URL or source-map source stands for, if any. */
export function localFile(source: string, root: string): string | undefined {
  let path = source
  if (/^webpack:\/\/[^/]*\//.test(path)) path = path.replace(/^webpack:\/\/[^/]*\//, '')
  else if (path.startsWith('file://')) path = fileURLToPath(path)
  else if (/^[a-z][a-z0-9+.-]*:/i.test(path)) {
    try {
      path = decodeURIComponent(new URL(path).pathname)
    } catch {
      return undefined
    }
  }
  path = path.replace(/[?#].*$/, '')
  // Vite serves files outside its root under /@fs/ and prefixes virtual modules with /@id/.
  if (path.startsWith('/@fs/')) path = path.slice('/@fs'.length)
  if (path.startsWith('/@id/') || path.startsWith('/@vite/') || path.includes('\0')) return undefined
  const candidates = isAbsolute(path) && path.startsWith(root + sep) ? [path] : [join(root, path), join(root, 'public', path)]
  for (const candidate of candidates) {
    const rel = relative(root, resolve(candidate))
    if (!rel || rel.startsWith('..') || isAbsolute(rel) || rel.split(sep).includes('node_modules')) continue
    try {
      if (statSync(candidate).isFile()) return rel.split(sep).join('/')
    } catch {}
  }
  return undefined
}

async function sourceMap(text: string, url: string): Promise<{ map: SourceMap; base: string } | undefined> {
  const match = SOURCE_MAP.exec(text.slice(-4096))
  if (!match?.[1]) return undefined
  try {
    const target = new URL(match[1], url)
    if (target.protocol === 'data:') {
      const comma = target.href.indexOf(',')
      const body = target.href.slice(comma + 1)
      const json = /;base64/.test(target.href.slice(0, comma)) ? Buffer.from(body, 'base64').toString('utf8') : decodeURIComponent(body)
      return { map: JSON.parse(json), base: url }
    }
    const response = await fetch(target)
    return response.ok ? { map: await response.json() as SourceMap, base: target.href } : undefined
  } catch {
    return undefined
  }
}

/** The repository files behind a loaded script or stylesheet: its source-map sources, else its URL. */
async function filesOf(url: string, text: string, root: string): Promise<string[]> {
  const mapped = await sourceMap(text, url)
  const files = new Set<string>()
  if (mapped) {
    for (const source of mapped.map.sources ?? []) {
      if (!source) continue
      const full = mapped.map.sourceRoot ? mapped.map.sourceRoot.replace(/\/?$/, '/') + source : source
      let resolved: string
      try {
        resolved = /^[a-z][a-z0-9+.-]*:/i.test(full) ? full : new URL(full, mapped.base).href
      } catch {
        continue
      }
      // Vite and esbuild write absolute file-system paths, which URL resolution keeps as a path.
      const file = localFile(full.startsWith('/') && existsSync(full) ? full : resolved, root)
      if (file) files.add(file)
    }
  }
  const direct = localFile(url, root)
  if (direct) files.add(direct)
  return [...files]
}

class Recorder {
  readonly #urls = new Set<string>()
  readonly #root: string
  #coverage = false

  constructor(readonly page: Page, root: string) {
    this.#root = root
    // Images, fonts and fetched JSON served from the repository count as loaded files too.
    page.on('response', response => {
      if (response.ok()) this.#urls.add(response.url())
    })
  }

  async start(browserName: string) {
    // Script and stylesheet coverage is Chromium-only; other browsers record responses alone.
    if (browserName !== 'chromium') return
    await Promise.all([
      this.page.coverage.startJSCoverage({ resetOnNavigation: false, reportAnonymousScripts: false }),
      this.page.coverage.startCSSCoverage({ resetOnNavigation: false }),
    ])
    this.#coverage = true
  }

  async stop(): Promise<string[]> {
    const files = new Set<string>()
    const loaded: { url: string; text?: string }[] = [...this.#urls].map(url => ({ url }))
    if (this.#coverage && !this.page.isClosed()) {
      const [js, css] = await Promise.all([this.page.coverage.stopJSCoverage(), this.page.coverage.stopCSSCoverage()])
      loaded.push(...js.map(entry => ({ url: entry.url, ...(entry.source !== undefined && { text: entry.source }) })))
      loaded.push(...css.map(entry => ({ url: entry.url, ...(entry.text !== undefined && { text: entry.text }) })))
    }
    for (const { url, text } of loaded) {
      for (const file of text ? await filesOf(url, text, this.#root) : [localFile(url, this.#root)].filter(f => f !== undefined)) files.add(file)
    }
    return [...files].sort()
  }
}

function testListName(info: TestInfo): string {
  return '[' + info.project.name + '] › ' + relative(info.config.rootDir, info.file).split(sep).join('/')
}

function write(directory: string, info: TestInfo, files: readonly string[]) {
  mkdirSync(directory, { recursive: true })
  const observation: Observation = { name: testListName(info), files }
  const id = createHash('sha256').update(info.testId + '\0' + info.retry + '\0' + info.repeatEachIndex).digest('hex').slice(0, 16)
  writeFileSync(join(directory, `${info.workerIndex}-${id}.json`), JSON.stringify(observation))
}

/**
 * Record which repository files each test's page loads, for `affected observations` to merge.
 * Records only when `AFFECTED_OBSERVE_DIR` is set; otherwise `page` is untouched.
 *
 * ```ts
 * import { test as base } from '@playwright/test'
 * import { observe } from '@enekos/affected/playwright'
 * export const test = observe(base)
 * ```
 *
 * Paths are relative to `root` (default: the working directory Playwright runs in), which must be
 * the directory `affected` runs in.
 */
export function observe<T extends TestType<any, any>>(test: T, options: { root?: string } = {}): T {
  const root = resolve(options.root ?? process.cwd())
  return test.extend({
    page: async ({ page, browserName }: { page: Page; browserName: string }, use: (page: Page) => Promise<void>, info: TestInfo) => {
      const directory = process.env[OBSERVE_ENV]
      if (!directory) return use(page)
      const recorder = new Recorder(page, root)
      await recorder.start(browserName)
      await use(page)
      write(resolve(directory), info, await recorder.stop())
    },
  }) as unknown as T
}
