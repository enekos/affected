import type { Affected, EntryInput } from './index.ts'

export const FORMATS = ['text', 'json', 'names', 'paths', 'vitest', 'jest', 'playwright'] as const
export type Format = (typeof FORMATS)[number]

/** A filter that matches no test file, so the runner exits 0 having run nothing. */
const NO_TESTS = '__affected_no_tests__'

/** The first root of an entry: the test file of a test entry, the tsconfig of a project entry. */
export function firstRoot(input: EntryInput): string | undefined {
  if (typeof input === 'string') return input
  if ('from' in input) return firstRoot(input.from)
  return input[0]
}

/** Every root of an entry: its files, or its tsconfig. */
export function entryRoots(input: EntryInput): string[] {
  if (typeof input === 'string') return [input]
  if ('from' in input) return entryRoots(input.from)
  return [...input]
}

/**
 * Which roots of an entry stand for it in `{files}`, `--format paths` and the `files` output: `all` of
 * them, as the CLI passes on, or only the `first`, the test file of a `testEntries` entry whose
 * other roots are setup files. The helpers default to `first`.
 */
export type Roots = 'all' | 'first'

function roots(input: EntryInput, which: Roots): string[] {
  if (which === 'all') return entryRoots(input)
  const first = firstRoot(input)
  return first === undefined ? [] : [first]
}

/** The roots of every entry in `names`, in order, without repeats. */
export function entryPaths<Name extends string>(names: readonly Name[], entries: Readonly<Record<Name, EntryInput>>, which: Roots = 'first'): string[] {
  return [...new Set(names.flatMap(name => roots(entries[name], which)))]
}

/** The roots of every hit entry, in entry order: the first of each by default, or all of them. */
export function selectedPaths<Name extends string>(result: Affected<Name>, entries: Readonly<Record<Name, EntryInput>>, which: Roots = 'first'): string[] {
  return entryPaths(result.hit, entries, which)
}

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

/** Arguments that make a test runner run exactly `paths`, or nothing when `paths` is empty. */
export function runnerArgs(format: 'vitest' | 'jest' | 'playwright', paths: readonly string[]): string[] {
  switch (format) {
    case 'vitest':
      return ['--passWithNoTests', ...(paths.length ? paths : [NO_TESTS])]
    case 'jest':
      return ['--passWithNoTests', '--runTestsByPath', ...(paths.length ? paths : [NO_TESTS])]
    case 'playwright':
      // Playwright filters are regular expressions over the absolute file path: anchor both ends of
      // the relative path at a separator so `a.spec.ts` does not also match `xa.spec.ts`.
      return ['--pass-with-no-tests', ...(paths.length ? paths.map(path => `(^|[\\\\/])${path.split('/').map(escapeRegExp).join('[\\\\/]')}$`) : [NO_TESTS])]
  }
}

/** Formats that print a list, one item per line, or NUL-terminated with `-z`. */
export const LIST_FORMATS = ['names', 'paths', 'vitest', 'jest', 'playwright'] as const satisfies readonly Format[]
export type ListFormat = (typeof LIST_FORMATS)[number]

/** The items a list format prints. */
export function renderList<Name extends string>(result: Affected<Name>, entries: Readonly<Record<Name, EntryInput>>, format: ListFormat, which: Roots = 'first'): string[] {
  switch (format) {
    case 'names':
      return result.hit
    case 'paths':
      return selectedPaths(result, entries, which)
    case 'vitest':
    case 'jest':
    case 'playwright':
      return runnerArgs(format, selectedPaths(result, entries, which))
  }
}

/** The selection as text in `format`, one item per line. `onlyHits` is the `affected tests` text view. */
export function render<Name extends string>(result: Affected<Name>, entries: Readonly<Record<Name, EntryInput>>, format: Format, onlyHits = false, which: Roots = 'first'): string {
  switch (format) {
    case 'json':
      return JSON.stringify(result, null, 2)
    case 'names':
    case 'paths':
    case 'vitest':
    case 'jest':
    case 'playwright':
      return renderList(result, entries, format, which).join('\n')
    case 'text': {
      if (!onlyHits) return result.toString()
      const lines = result.toString().split('\n').filter((_, i) => result.entries[i]?.hit)
      lines.push(`${result.hit.length} of ${result.entries.length} affected`)
      return lines.join('\n')
    }
  }
}

/**
 * `command` with `{files}` and `{names}` replaced; the files go last when neither appears. An argument
 * that only contains a placeholder, such as `--include={files}`, repeats once per item.
 */
export function substitute(command: readonly string[], files: readonly string[] | undefined, names: readonly string[] | undefined): string[] {
  const placeholder = command.some(arg => arg.includes('{files}') || arg.includes('{names}'))
  const out = command.flatMap(arg => {
    if (arg.includes('{files}')) return (files ?? []).map(file => arg.replaceAll('{files}', file))
    if (arg.includes('{names}')) return (names ?? []).map(name => arg.replaceAll('{names}', name))
    return [arg]
  })
  return placeholder || !files ? out : [...out, ...files]
}

/** `name=value` lines for $GITHUB_OUTPUT. */
export function githubOutput<Name extends string>(result: Affected<Name>, entries: Readonly<Record<Name, EntryInput>>, which: Roots = 'first'): string {
  return outputLines(result.hit, selectedPaths(result, entries, which), result.entries.length)
}

/**
 * `$GITHUB_OUTPUT` lines that select every entry, for when the analysis failed and everything runs.
 * `any` is true even with no entries: an unknown test suite still runs.
 */
export function githubOutputEverything<Name extends string>(entries: Readonly<Record<Name, EntryInput>>, which: Roots = 'first'): string {
  const names = Object.keys(entries) as Name[]
  return outputLines(names, entryPaths(names, entries, which), names.length, true)
}

function outputLines(hit: readonly string[], files: readonly string[], total: number, any = hit.length > 0): string {
  return [
    `affected=${JSON.stringify(hit)}`,
    `any=${any}`,
    `files=${JSON.stringify(files)}`,
    `matrix=${JSON.stringify({ entry: hit })}`,
    `count=${hit.length}`,
    `total=${total}`,
  ].join('\n') + '\n'
}

const SUMMARY_ROWS = 200

function cell(text: string): string {
  return text.replace(/\|/g, '\\|').replace(/\n/g, ' ')
}

/** A Markdown job summary: what was hit and why. */
export function githubSummary<Name extends string>(result: Affected<Name>, base: string | undefined): string {
  const hit = result.entries.filter(entry => entry.hit)
  const unknown = result.entries.filter(entry => entry.status === 'unknown')
  const lines = [
    `### affected: ${hit.length} of ${result.entries.length} selected`,
    '',
    `${result.changed.length} changed file${result.changed.length === 1 ? '' : 's'}${base ? ` since the fork point with \`${base}\`` : ''}.` +
      (unknown.length ? ` ${unknown.length} with incomplete analysis.` : ''),
  ]
  if (hit.length) {
    lines.push('', '| Entry | Why |', '|---|---|')
    for (const entry of hit.slice(0, SUMMARY_ROWS)) {
      const why = entry.status === 'unknown'
        ? `unknown: \`${cell(entry.diagnostics[0]?.expression ?? '')}\` in ${cell(entry.diagnostics[0]?.file ?? '')}`
        : entry.chain.map(path => `\`${cell(path)}\``).join(' → ')
      lines.push(`| \`${cell(entry.name)}\` | ${why} |`)
    }
    if (hit.length > SUMMARY_ROWS) lines.push(`| … | ${hit.length - SUMMARY_ROWS} more |`)
  }
  return lines.join('\n') + '\n'
}
