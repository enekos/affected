---
title: How it works
nav_order: 4
---

# How it works
{: .no_toc }

1. TOC
{:toc}

## Two graphs

For each entry, `affected` builds the import graph twice:

- **Head** — the working tree on disk (including uncommitted and untracked files, unless `--committed`).
- **Base** — the merge base of `base` and `HEAD`, read straight from the object database through
  `git ls-tree` and long-lived `git cat-file --batch` processes. Nothing is checked out.

A changed file hits an entry when **either** graph reaches it. That is what makes removed imports and
deleted files count: the PR's own diff can no longer reach them, but the fork point can.

Files that the diff did not touch are parsed once and shared between both graphs. Each breadth-first
frontier is resolved in parallel, and the breadth-first parent of each file gives the shortest chain.

`--explain` and `--graph dot|json` also keep every edge, not only the breadth-first tree, for the entries
they need. `--explain` then lists the simple paths from an entry's roots to each changed file it
reaches, per revision: a best-first search backwards from the changed file, ordered by the chain so far
plus the distance to the nearest root, so the shortest chains come first. A chain stops at the first
root it meets. Because simple paths grow combinatorially, each changed file gets at most
`--explain-limit` chains (20) per revision, the search has a fixed work bound, and either cap sets
`truncated`. A base chain made only of head edges is head's; the rest are imports the change removed.

## Entries

| Entry | Roots | Resolution |
|---|---|---|
| `tsconfig.json` | `files` + `include` − `exclude`, merged through `extends` (relative or package), plus every project in `references`, transitively | that tsconfig's `paths`, `baseUrl` and `customConditions` |
| `['a.ts', 'b.ts']` | the files | each file's nearest tsconfig |

Every config in the `extends` chain is a node of the graph, so editing a shared base config hits. A
package `extends` is found in `node_modules` or through the package's `exports`
(`"@acme/tsconfig/base"`), and `${configDir}` in a shared config's `files`, `include`, `exclude` and
`outDir` stands for the directory of the config being built. A wildcard-free `include` entry matches a file
or a directory of that name, so `src/lib.v2` and `.` inside `my.app` include the trees below them.

## Edges

| Kind | Examples |
|---|---|
| Modules | `import`/`export … from`, `import()`/`require()` with a literal, `import x = require()`, `import('…')` types, `require.resolve()`, `module.require()`, `createRequire(import.meta.url)` and the functions it returns, aliases of either (`const r = require`), `import.meta.resolve()`, `/// <reference types>`, `jest.mock`/`vi.mock` and `requireActual`/`importActual` |
| JSX runtime | every `.tsx`/`.jsx` file under `jsx: react-jsx`/`react-jsxdev` imports `<jsxImportSource>/jsx-runtime` (`react` by default, `jsx-dev-runtime` for `react-jsxdev`); a `@jsxImportSource` pragma names the package for its file |
| Globs | `import.meta.glob` (with `base`, `/src/…` relative to the nearest tsconfig's directory, or the repository root without one, and aliases such as `@/pages/*` mapped through the file's tsconfig `paths` or `baseUrl` to every target), `require.context` |
| Computed requests | `` import(`./locales/${l}.json`) ``, `import('./pages/' + name)`, the same in `require()`, `import.meta.resolve()` and `new URL(…, import.meta.url)`: the computed part matches across directories, like a webpack context |
| Files | `/// <reference path>`, `new URL('./worker.ts', import.meta.url)` (also `'worker.ts'`), `join(__dirname, 'prompts', 'a.md')`, `path.resolve(import.meta.dirname, …)` |
| Components | `<script>` blocks of `.vue` and `.svelte` files and their `src`, Astro frontmatter |

A glob is matched against each revision's file list, so a file the PR **adds** under a glob hits. A path
that names a directory stands for everything below it, except a directory that contains the importing
file (that is a base for further path building, not an asset).

Dynamic requests with no static directory — `import(name)`, `` import(`${x}`) ``, `new URL(name,
import.meta.url)`, an alias glob no tsconfig `paths` key maps — are not edges: each is a
diagnostic, so the entry is uncertain and `--strict` selects it. Declare what they load with
[`inputs`](reference/api.html#entries).

## Links

Some dependencies are not in the code at all: generated files and their schema, a module that exists
only after a build, a template named by a string, a package built from another repository. A
[link](guides/links.html) declares them as a rule — files matching this depend on files matching that —
and each match becomes an edge like any other: followed on both revisions, chained with imports, shown
in `why`.

## Packages and manifests

- **Workspace packages** resolve through their `node_modules` symlink to their source in the repository
  and are followed like any other file. Their `package.json` joins the graph, so retargeting `exports`
  hits. Every target an `exports` or `imports` entry names is an edge, whichever condition selects it
  (`browser`, `development`, …), except the module kind and declaration conditions the importer rules out
  (`require` for an ESM import, `types` without type imports).
- **Workspaces** are read from each revision's own `pnpm-workspace.yaml`, or `workspaces` in its root
  `package.json` (npm, Yarn), so a package the change adds, removes or renames resolves on each side as
  that side declares it. A bare import of a workspace package that does not resolve (before `install`),
  resolves into a build output directory git ignores (`dist`, `build`, `lib`, or the package tsconfig's
  `outDir`), or resolves outside the package this revision declares under that name, is followed to its
  source: the `exports` targets or `main`/`module`/`types` that are source; an output path mapped back
  through the tsconfig's `outDir` → `rootDir` (or the directory its `include` covers), else `src/`; else
  `src/index.*`. When nothing maps, the import is a diagnostic, never a silent leaf. A `packageSource`
  link naming the package overrides all of this.
- **Installed packages** are leaves. Each stands for its version range in the nearest `package.json` that
  declares it — a node shown as `package.json#zod`. A diff hits that node only when the range changes,
  so bumping `zod` hits exactly the files importing `zod`, and editing `scripts` hits nothing. A package
  no manifest declares but the install hoisted where the file can load it is a node such as
  `package.json#hoisted:debug`, which any lockfile change to an installed `debug` hits.
- **Lockfile** changes are compared on both revisions for npm (`package-lock.json`, v2/v3), pnpm
  (`pnpm-lock.yaml`, v6 and v9) and Yarn Berry (`yarn.lock`, v2+). A dependency hits when its own
  resolution changes or anything it transitively reaches does, peer-resolved snapshots included, so a
  transitive bump hits the files importing the package that pulls it in.
  Settings, overrides, patches, an unknown format version, Yarn classic (v1, which records no peer
  or workspace information) and Bun lockfiles select every entry.
- **pnpm workspace links** use the source reached by each import on each revision. If only
  `@ws/ui/icon` imports `lucide-react`, a bump to `lucide-react` can skip tests that import only
  `@ws/ui/button`. A dev-only bump likewise hits only the files that import that dependency. If a
  requested export or condition cannot be traced to source, the test still counts as a consumer of
  every dependency of the linked package, dev ones included, transitively and across dev links:
  libraries often install their peers only as dev dependencies, and build output loads them through
  the link's real path. Changes to the link itself always count. Yarn Berry keeps propagating
  through every workspace link.
- **Submodules**: a diff that moves a submodule pointer lists only the submodule's directory, so that
  directory counts as every file below it changed: an entry reaching any of them is hit, with the
  submodule as the changed input. Both graphs read submodule files from its checkout, since the base
  revision's objects do not hold them; a submodule that is not checked out leaves its imports
  unresolved, which is reported as a diagnostic.

## Limits

- The base graph reads `node_modules` from the working tree's install, not the base revision's. Workspace
  packages are the exception: their names and locations come from the base revision's workspace globs.
- An import whose case differs from the file (`./Foo` for `foo.ts`) resolves on macOS but is not matched
  to the changed path.
- Bundler-only aliases (Vite/webpack `resolve.alias`) are not read; mirror them in tsconfig `paths`, or
  declare them as an [`import` link](guides/links.html).
- A tsconfig that extends a file a build generates (`.svelte-kit/tsconfig.json`, `.nuxt/tsconfig.json`)
  cannot be loaded before that step. As an entry it is an error; for file entries its directory resolves
  without it, so relative imports are still followed, `paths` aliases are not, and each file reports the
  missing config as a diagnostic.
- A workspace package whose source is not where `exports`, its tsconfig or `src/` say (a generated
  package, a custom build layout) is a diagnostic. A [`packageSource` link](guides/links.html#workspace-packages-consumed-through-their-build-output)
  points it at the source.

See the [roadmap](https://github.com/enekos/affected/blob/main/ROADMAP.md) for what is planned.
