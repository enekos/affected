import type * as Native from '../native.cjs'
import { isLink } from './config.ts'

type Targets = string | readonly string[]

/**
 * A dependency no import shows: a file matching the left side depends on every file matching `to`.
 *
 * Patterns are globs relative to `cwd`. `<name>` captures within one path segment and
 * `<**name>` across segments; `to` repeats a capture, optionally recased:
 * `<name|snake>`, `kebab`, `camel`, `pascal`, `lower`, `upper`.
 *
 * A target is relative to `cwd`; to the dependent file's directory when it starts with `./`
 * or `../`; or to another checkout when it starts with `<repo>:` (see `repos`).
 */
export type Link =
  /** Files at a path: generated code and its schema, a test and its snapshot. */
  | { readonly from: string; readonly import?: never; readonly match?: never; readonly to: Targets }
  /** Files importing a module specifier. The import counts as resolved even with no file behind it. */
  | { readonly import: string; readonly from?: never; readonly match?: never; readonly to: Targets }
  /**
   * Files naming a dependency in their text, once per match. `to` reads the groups as `$1`
   * or `<name>`. A string is Rust regex syntax: no lookaround, no backreferences.
   */
  | { readonly from: string; readonly import?: never; readonly match: string | RegExp; readonly to: Targets }

/** Another checkout: its path, or the path with the base to compare against or its changed files. */
export type RepoInput = string | { readonly path: string; readonly base?: string; readonly changed?: readonly string[] }

function pattern(match: string | RegExp): string {
  if (typeof match === 'string') return match
  const flags = [...match.flags].filter(flag => 'ims'.includes(flag)).join('')
  return (flags && `(?${flags})`) + match.source
}

export function toNativeLink(link: Link, index: number): Native.NativeLink {
  if (!isLink(link)) throw new TypeError(`invalid link ${index}: expected { from, to }, { import, to } or { from, match, to }`)
  const to = typeof link.to === 'string' ? [link.to] : [...link.to]
  if (link.import !== undefined) return { specifier: link.import, to }
  return { from: link.from, ...(link.match !== undefined && { pattern: pattern(link.match) }), to }
}

export function toNativeRepo([name, repo]: [string, RepoInput]): Native.NativeRepo {
  if (typeof repo === 'string') return { name, path: repo }
  return { name, path: repo.path, ...(repo.base !== undefined && { base: repo.base }), ...(repo.changed && { changed: [...repo.changed] }) }
}

/** Ready-made links. Each returns plain rules, so they compose with your own: `links: [...links.snapshots(), …]`. */
export const links = {
  /** A test depends on the snapshot a runner stores next to it. */
  snapshots(dir = '__snapshots__'): Link[] {
    return [{ from: '**/<file>', to: `./${dir}/<file>.snap` }]
  },
  /** Importing `name` (or a subpath) depends on its source: `links.packageSource('@acme/data-client', 'data:proto/**')`. */
  packageSource(name: string, to: Targets): Link[] {
    return [{ import: `${name}{,/**}`, to }]
  },
} as const
