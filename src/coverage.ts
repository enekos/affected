import { createRequire } from 'node:module'
import type * as Native from '../native.cjs'
import { detectBase } from './index.ts'

const native: typeof Native = createRequire(import.meta.url)('../native.cjs')

export interface CoverageOptions {
  /** Directory paths are relative to. Defaults to `process.cwd()`. */
  cwd?: string
  /**
   * Report files and directories: raw V8 output, Istanbul JSON or lcov. Without any, the
   * directory `NODE_V8_COVERAGE` names, then coverage directories at and below `cwd`.
   */
  reports?: readonly string[]
  /**
   * Also report coverage of the lines changed since the fork from this ref. `'auto'` picks the
   * CI pull request's target branch, and reports no changed lines when that ref does not exist.
   */
  base?: string
  /** With `base`, compare it with `HEAD` rather than the working tree. */
  committed?: boolean
  /** Only measure files matching these globs. */
  include?: readonly string[]
  /** Leave files matching these globs out. */
  exclude?: readonly string[]
  /** Count source files no test loaded as uncovered. */
  all?: boolean
  /** Place counts on files that changed after they were recorded. */
  allowStale?: boolean
}

export interface CoverageCounter {
  readonly covered: number
  readonly total: number
}

export interface CoverageTotals {
  readonly lines: CoverageCounter
  readonly functions: CoverageCounter
  readonly branches: CoverageCounter
}

/** Inclusive 1-based line range. */
export type LineRange = readonly [start: number, end: number]

export interface FileCoverage extends CoverageTotals {
  /** Relative to the repository root, with forward slashes. */
  readonly path: string
  readonly uncovered: readonly LineRange[]
  /** Covered lines with a branch arm that never ran. */
  readonly partial: readonly number[]
  readonly uncalled: readonly { readonly name: string; readonly line: number; readonly hits: number }[]
  /** Why the counts could not be placed on the file as it is now. */
  readonly stale: string | null
  /** No report mentions the file: nothing loaded it. */
  readonly unloaded: boolean
}

export interface ChangedFileCoverage {
  readonly path: string
  readonly covered: number
  /** Changed lines that can run and did not. */
  readonly uncovered: readonly LineRange[]
  readonly partial: readonly number[]
  /** Set when the file counts as uncovered without line counts to show for it. */
  readonly unknown: 'never-loaded' | 'stale' | null
}

export interface ChangedCoverage {
  readonly base: string
  readonly lines: CoverageCounter
  readonly files: readonly ChangedFileCoverage[]
  /** Changed source files the reports say nothing about and cannot be expected to. */
  readonly unmeasured: readonly string[]
}

export interface CoverageReport {
  readonly root: string
  /** The reports read, as `kind path`. */
  readonly inputs: readonly string[]
  readonly totals: CoverageTotals
  /** `null` without `base`. */
  readonly diff: ChangedCoverage | null
  readonly files: readonly FileCoverage[]
  readonly warnings: readonly string[]
}

/**
 * Measures coverage from what a test run left behind.
 *
 * ```ts
 * const report = coverage({ base: 'origin/main' })
 * if (report.diff && report.diff.lines.covered < report.diff.lines.total) process.exitCode = 1
 * ```
 */
export function coverage(options: CoverageOptions = {}): CoverageReport {
  const { cwd, reports, base, committed, include, exclude, all, allowStale } = options
  return JSON.parse(native.measureCoverage({
    cwd: cwd ?? process.cwd(),
    reports: [...(reports ?? [])],
    ...(process.env.NODE_V8_COVERAGE && { nodeV8Coverage: process.env.NODE_V8_COVERAGE }),
    ...(base !== undefined && (base === 'auto' ? { base: detectBase(), guessed: true } : { base })),
    ...(committed !== undefined && { committed }),
    ...(include && { include: [...include] }),
    ...(exclude && { exclude: [...exclude] }),
    ...(all !== undefined && { all }),
    ...(allowStale !== undefined && { allowStale }),
  }))
}

/** `affected coverage <args>`: prints what the command prints and returns its exit code. */
export function coverageCli(args: readonly string[], base: string): number {
  const outcome = native.coverageCli([...args], process.cwd(), base)
  process.stderr.write(outcome.stderr)
  process.stdout.write(outcome.stdout)
  return outcome.code
}
