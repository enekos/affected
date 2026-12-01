import { execFileSync } from 'node:child_process'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

/**
 * Which repository files each Playwright spec loaded in a full run, with the blob each file had
 * then. Paths are relative to the directory `affected` runs in; spec names are test-list lines.
 */
export interface ObservedEdges {
  version: 1
  /** The commit the observed run checked out. */
  commit: string
  /** Every observed file and its git blob id when observed. */
  files: Record<string, string>
  specs: Record<string, string[]>
}

const MAX_BYTES = 256 * 1024 * 1024

function git(cwd: string, args: string[], input?: string): string {
  return execFileSync('git', args, { cwd, encoding: 'utf8', maxBuffer: MAX_BYTES, ...(input !== undefined && { input }) })
}

/** Merge the fixture's per-test files from `directory` into one record of the current checkout. */
export function mergeObservations(directory: string, cwd = process.cwd()): ObservedEdges {
  const specs = new Map<string, Set<string>>()
  for (const name of readdirSync(directory).filter(name => name.endsWith('.json')).sort()) {
    const observation = JSON.parse(readFileSync(join(directory, name), 'utf8')) as unknown
    if (typeof observation !== 'object' || observation === null) throw new Error(`invalid observation ${name}`)
    const { name: spec, files } = observation as Record<string, unknown>
    if (typeof spec !== 'string' || !Array.isArray(files) || !files.every(file => typeof file === 'string')) throw new Error(`invalid observation ${name}`)
    const set = specs.get(spec) ?? new Set()
    for (const file of files) set.add(file)
    specs.set(spec, set)
  }
  if (!specs.size) throw new Error(`no observations in ${directory}; run Playwright with AFFECTED_OBSERVE_DIR set`)
  const paths = [...new Set([...specs.values()].flatMap(set => [...set]))].sort()
  // hash-object applies the same clean filters as `git add`, so a clean file hashes to its HEAD blob.
  const blobs = paths.length ? git(cwd, ['hash-object', '--stdin-paths'], paths.join('\n') + '\n').trim().split('\n') : []
  return {
    version: 1,
    commit: git(cwd, ['rev-parse', 'HEAD']).trim(),
    files: Object.fromEntries(paths.map((path, i) => [path, blobs[i] as string])),
    specs: Object.fromEntries([...specs].sort(([a], [b]) => a < b ? -1 : 1).map(([spec, set]) => [spec, [...set].sort()])),
  }
}

export function parseObserved(value: unknown): ObservedEdges {
  const strings = (v: unknown): v is string[] => Array.isArray(v) && v.every(item => typeof item === 'string')
  if (typeof value !== 'object' || value === null) throw new Error('invalid observed edges')
  const { version, commit, files, specs } = value as Record<string, unknown>
  if (version !== 1 || typeof commit !== 'string' || typeof files !== 'object' || files === null || typeof specs !== 'object' || specs === null ||
      !Object.values(files).every(oid => typeof oid === 'string') || !Object.values(specs).every(strings)) {
    throw new Error('invalid observed edges: expected { version: 1, commit, files, specs } from `affected observations`')
  }
  return value as ObservedEdges
}

/** The blob each path has at `revision`; a path missing there is left out. Paths are relative to `cwd`. */
export function blobsAt(revision: string, paths: readonly string[], cwd = process.cwd()): Map<string, string> {
  const blobs = new Map<string, string>()
  if (!paths.length) return blobs
  const prefix = git(cwd, ['rev-parse', '--show-prefix']).replace(/\r?\n$/, '')
  const listed = git(cwd, ['ls-tree', '-z', '--full-tree', '-r', revision, '--', ...paths.map(path => ':(top,literal)' + prefix + path)])
  for (const record of listed.split('\0').filter(Boolean)) {
    const tab = record.indexOf('\t')
    const [, type, oid] = record.slice(0, tab).split(' ')
    const path = record.slice(tab + 1)
    if (type === 'blob' && oid && path.startsWith(prefix)) blobs.set(path.slice(prefix.length), oid)
  }
  return blobs
}

/** The revision a diff is taken against: the merge base with `base`, else HEAD. */
export function diffBase(base: string | undefined, cwd = process.cwd()): string {
  if (!base) return 'HEAD'
  return git(cwd, ['merge-base', 'HEAD', base]).trim()
}
