---
title: Links
parent: Guides
nav_order: 3
---

# Links: dependencies no import shows
{: .no_toc }

Generated code depends on its schema. A module that only exists after a build depends on the files it is
built from. A mailer depends on the template it names in a string. A client package depends on protos in
another repository. None of these is an import, so the graph cannot see them.

A **link** declares one: a file matching the left side depends on every file matching `to`.

```ts
import { defineConfig, links } from '@enekos/affected'

export default defineConfig({
  entries: { api: 'tsconfig.json' },
  links: [
    // Committed generated code → the schema it is generated from.
    { from: 'src/gen/<**dir>/<name>_pb.ts', to: 'proto/<dir>/<name>.proto' },
    // A module that only exists after a build → its sources.
    { import: 'virtual:routes', to: 'src/pages/**' },
    // A name in a string → the file it stands for.
    { from: 'src/**/*.mailer.ts', match: /render\('([^']+)'\)/, to: 'templates/$1.hbs' },
    // …and what that file includes in turn.
    { from: 'templates/**/*.hbs', match: /\{\{>\s*([\w/-]+)/, to: 'templates/partials/$1.hbs' },
    ...links.snapshots(),
  ],
})
```

Links are edges of the graph, not a second mechanism. They are followed on both revisions, chain with
imports and with each other, and show up in `why`: an entry reached through one has reason `link`.
Unlike [`inputs`](../reference/api.html#entries) they are not tied to an entry: every entry that reaches
the left side gets the dependency, and no other.

1. TOC
{:toc}

## The three left sides

| Shape | Matches | Use it for |
|---|---|---|
| `{ from, to }` | Files in the graph whose path matches `from`. | Generated code and its schema, a test and its snapshot or fixtures, a component and its docs. |
| `{ import, to }` | Files importing a module specifier that matches `import`. | Virtual modules (`virtual:routes`), gitignored codegen (`#gen/api`), a package whose build output is not checked in. |
| `{ from, match, to }` | Files whose path matches `from`, once per match of the regex `match` in their text. | Templates named in strings, `#import` in `.graphql`, translation namespaces, auto-imported components. |

An `import` link also marks the request as resolved. A module that is only there after a build no longer
reports `unresolved module`, so `strict` stops selecting everything that imports it.

`from` and `match` links apply to any file the graph reaches, including files that are not code. That
is what lets a template's includes be followed: the first link puts the `.hbs` in the graph, the second
reads it. If a matching file cannot be read as UTF-8, its consumer gets a diagnostic and strict mode
selects it on a nonempty diff.

## Patterns

Patterns are globs relative to `cwd`: `*` and `?` stay within a path segment, `**` crosses segments,
`{a,b}` and `[abc]` work as usual. On top of that:

| | Matches | |
|---|---|---|
| `<name>` | One path segment or part of one. | `src/<name>.test.ts` |
| `<**name>` | Any number of segments; `<**dir>/` also matches none. | `gen/<**dir>/<name>.ts` |

`to` repeats a capture by name. Add a case to rewrite it: `<name|snake>`, `kebab`, `camel`, `pascal`,
`lower`, `upper`. `OrderItem`, `order_item` and `order-item` all split into the same words. Acronyms stay
together, so `HTTPServer` becomes `http_server` with `snake`. A captured value is literal in the target:
a route segment such as `[id]` is not read as a character class.

With `match`, `to` reads the regex groups as `$1`, `$2` … or, for `(?<name>…)`, as `<name>`, which takes
a case too: `<component|kebab>`. A `RegExp` keeps its `i`, `m` and `s` flags. In JSON, `match` is a
string in [Rust regex syntax](https://docs.rs/regex/latest/regex/#syntax): no lookaround, no
backreferences.

## Targets

A target is a path or a glob. A directory stands for everything below it.

| Starts with | Relative to |
|---|---|
| `./` or `../` | The directory of the dependent file. |
| `<repo>:` | Another checkout, see [below](#other-repositories). |
| anything else | `cwd`. |

`to` takes a list when one file depends on several places. A target that matches nothing adds nothing:
a link is a claim about files that exist, so `<RouterLink>` matched by a component rule costs nothing
when there is no `RouterLink.vue`. Targets are matched against each revision's file list, so a schema the
PR adds or deletes still hits. A malformed target glob raises an error identifying the link.

A target outside `cwd` needs a name: `../shared/proto/**` is read from the dependent file's directory, not
from `cwd`. Declare the directory in `repos` (`repos: { shared: '../shared' }`) and write
`shared:proto/**`. This works whether the directory is another checkout or part of the same one.

## Recipes

Each of these was checked against a real project or a fixture of the same shape: a change to the target
selects the consumers with the link and none without it.

### Protobuf, JSON Schema and other committed codegen

```ts
// protobuf-es / connect-es: src/gen/shop/v1/order_pb.ts ← proto/shop/v1/order.proto
{ from: 'src/gen/<**dir>/<name>_pb.ts', to: 'proto/<dir>/<name>.proto' }
// One type per schema file, renamed on the way: src/types/OrderItem.ts ← schemas/order-item.json
{ from: 'src/types/<name>.ts', to: 'schemas/<name|kebab>.json' }
// The generator's own config: a change to it reaches every consumer of its output.
{ from: 'src/gql/**', to: 'codegen.ts' }
```

### File-based routing and other virtual modules

```ts
{ import: 'vue-router/auto-routes', to: 'src/pages/**' }      // unplugin-vue-router
{ import: 'virtual:generated-layouts', to: 'src/layouts/**' }  // vite-plugin-vue-layouts
```

A page the PR adds selects the entry that imports the route table, because targets are read per revision.

### Auto-imported components

Components registered by a resolver (`unplugin-vue-components`, Nuxt) are used without an import:

```ts
{ from: 'src/**/*.vue', match: /<(?<component>[A-Z][A-Za-z0-9]+)/, to: 'src/components/<component>.vue' }
```

Use `<component|kebab>` when the files are named `user-card.vue`.

### GraphQL documents

```ts
{ from: '**/*.graphql', match: /#import\s+"([^"]+)"/, to: './$1' }
```

The `.graphql` file must be in the graph first, through an import (`import Q from './user.graphql'`) or
another link.

### Templates and partials

```ts
{ from: 'src/**/*.mailer.ts', match: /render\('([^']+)'\)/, to: 'templates/$1.hbs' },
{ from: 'templates/**/*.hbs', match: /\{\{>\s*(?:partials\/)?(?<partial>[\w-]+)/, to: 'templates/partials/<partial>.hbs' },
{ from: 'views/**/*.ejs', match: /include\(['"]([^'"]+)['"]/, to: './$1.ejs' },
```

Deleting a template a mailer names hits the mailer on the base revision.

### Translations

```ts
// t('checkout.title') → locales/en/checkout.json, locales/de/checkout.json, …
{ from: 'src/**/*.tsx', match: /\bt\('(?<ns>[a-z]+)\./, to: 'locales/*/<ns>.json' }
```

### Workspace packages consumed through their build output

A workspace package whose `main` or `exports` point at a gitignored `dist/` is followed to its source
through its tsconfig's `outDir` → `rootDir`, or `src/`. When its source lives anywhere else (a package
generated from schemas, a custom build), the import is a diagnostic; point it at the source instead:

```ts
...links.packageSource('@acme/ui', 'packages/ui/src/**')
```

### Snapshots and fixtures

```ts
...links.snapshots(),                                                   // x.test.ts → ./__snapshots__/x.test.ts.snap
{ from: 'test/<**dir>/<name>.test.ts', to: 'test/fixtures/<dir>/<name>/**' },
```

## Other repositories

Name the other checkouts in `repos`, and a target can look into them:

```ts
export default defineConfig({
  entries: { web: 'tsconfig.json' },
  repos: { api: '../api' },
  links: [
    ...links.packageSource('@acme/api-client', 'api:proto/**'),
    ...links.packageSource('@acme/api-events', 'api:schemas/events/**'),
  ],
})
```

Now a change to `../api/proto/user.proto` hits every `web` entry that imports the client, with the chain
ending in `../api/proto/user.proto`. This answers "which of my tests does this change in the other
repository reach", before the client package is published and bumped. After the bump, the version change
in `package.json` and the lockfile selects the same files on its own.

The checkout may also live under the primary repository, for example at `vendor/api`, or be a directory
of the same repository. Its own diff supplies the changed paths, including deletions and committed-only
changes.

Where the other repository's changes come from:

| `repos.api` | Changed files |
|---|---|
| `'../api'` | With `base`: that checkout's diff against the fork point of the same ref (uncommitted work included, unless `uncommitted: false`). Without `base`: none; list them in `changed` as `../api/…`. |
| `{ path, base: 'origin/trunk' }` | The same, against its own ref. Use it when the default branches differ. |
| `{ path, changed: ['proto/user.proto'] }` | Exactly these, relative to `path`. No git. |

What it does not do:

- **It does not walk the other repository.** A `<repo>:` target matches that checkout's *changed files*.
  A change to something those files import is not followed there. Point the target at the files that
  matter (`api:proto/**`), not at a single root.
- **It is as precise as the import.** `import { User } from '@acme/api-client'` says nothing about which
  proto `User` comes from, so every proto counts. Map subpath imports one to one, and keep the barrel as
  a fallback:

  ```ts
  { import: '@acme/api-client/<name>', to: 'api:proto/<name>.proto' },
  { import: '@acme/api-client', to: 'api:proto/**' },
  ```
- **The other checkout must be at the state you compare.** In CI, check out the branch under test next
  to this one.
- The other repository's lockfile and manifests are ordinary changed files there. They say nothing about
  what is installed here.

## Presets

Presets are functions that return rules, so they compose with your own and you can write more:

```ts
links.snapshots(dir = '__snapshots__')     // a test → ./<dir>/<file>.snap
links.packageSource(name, to)              // imports of `name` or a subpath → to
```

```ts
// Your own: one rule set for every service that generates from protos.
export const protoLinks = (generated: string, schemas: string) =>
  [{ from: `${generated}/<**dir>/<name>_pb.ts`, to: `${schemas}/<dir>/<name>.proto` }] as const
```

## JSON

The standalone binary reads the same rules from `affected.config.json`:

```json
{
  "entries": { "web": "tsconfig.json" },
  "repos": { "api": "../api" },
  "links": [
    { "from": "src/gen/<**dir>/<name>_pb.ts", "to": "proto/<dir>/<name>.proto" },
    { "import": "@acme/api-client{,/**}", "to": "api:proto/**" },
    { "from": "views/**/*.ejs", "match": "include\\(['\"]([^'\"]+)['\"]", "to": "./$1.ejs" }
  ]
}
```

## Checking a rule

Touch a file the rule points at and ask for the chains:

```sh
echo '// probe' >> proto/shop/v1/order.proto
npx @enekos/affected -e 'src/**/*.test.ts' --base HEAD --graph mermaid
git checkout proto/shop/v1/order.proto
```

Each selected entry should reach the probed file through the generated one. If nothing is selected, the
left side never matched a file in the graph: check that some entry imports the file it names, or reaches
it through another link.

Links come from the current config for both revisions, so editing a rule does not itself select anything.
Add the config file to `globals` if a rule change should rerun everything.

## Links, inputs, globals or trace?

| You know | Use |
|---|---|
| "Files like this depend on files like that." | `links` |
| "This entry depends on these files", and nothing narrower. | `inputs` |
| "Everything depends on this file." | `globals` |
| An observed edge from a tracer or coverage run. | `trace` |
