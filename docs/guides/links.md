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
    { from: 'server/generated/proto/<**dir>/<name>.ts', to: 'proto/<dir>/<name|snake>.proto' },
    // A module that only exists after codegen → its sources.
    { import: '#avro/<kind>{,/**}', to: 'schemas/avro/<kind>/**' },
    // A name in a string → the file it stands for.
    { from: 'server/**/*Mailer.ts', match: /templatePath\('([^']+)'\)/, to: 'emails/$1/index.ejs' },
    // …and what that file includes in turn.
    { from: 'emails/**/*.ejs', match: /include\(['"]([^'"]+)['"]/, to: './$1.ejs' },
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
| `{ from, to }` | Files in the graph whose path matches `from`. | Generated code and its schema, a test and its snapshot or fixtures, a story and its assets. |
| `{ import, to }` | Files importing a module specifier that matches `import`. | Gitignored codegen (`#avro/events`), virtual modules, a package built from files you can name. |
| `{ from, match, to }` | Files whose path matches `from`, once per match of the regex `match` in their text. | Templates named in strings, `#import` in `.graphql`, `import "x.proto"`, EJS/Handlebars partials. |

An `import` link also marks the request as resolved. A module that is only there after a build no longer
reports `unresolved module`, so `strict` stops selecting everything that imports it.

`from` and `match` links apply to any file the graph reaches, including files that are not code. That
is what lets a template's includes be followed: the first link puts the `.ejs` in the graph, the second
reads it. If a matching file cannot be read as UTF-8, its consumer gets a diagnostic and strict mode
selects it on a nonempty diff.

## Patterns

Patterns are globs relative to `cwd`: `*` and `?` stay within a path segment, `**` crosses segments,
`{a,b}` and `[abc]` work as usual. On top of that:

| | Matches | |
|---|---|---|
| `<name>` | One path segment or part of one. | `src/<name>.test.ts` |
| `<**name>` | Any number of segments; `<**dir>/` also matches none. | `generated/<**dir>/<name>.ts` |

`to` repeats a capture by name. Add a case to rewrite it: `<name|snake>`, `kebab`, `camel`, `pascal`,
`lower`, `upper`. `CandidateExport`, `candidate_export` and `candidate-export` all split into the same
words. Acronyms stay together, so `HTTPServer` becomes `http_server` with `snake`.

With `match`, `to` reads the regex groups as `$1`, `$2` … or, for `(?<name>…)`, as `<name>`. A `RegExp`
keeps its `i`, `m` and `s` flags. In JSON, `match` is a string in
[Rust regex syntax](https://docs.rs/regex/latest/regex/#syntax): no lookaround, no backreferences.

## Targets

A target is a path or a glob. A directory stands for everything below it.

| Starts with | Relative to |
|---|---|
| `./` or `../` | The directory of the dependent file. |
| `<repo>:` | Another checkout, see [below](#other-repositories). |
| anything else | `cwd`. |

`to` takes a list when one file depends on several places. A target that matches nothing adds nothing:
a link is a claim about files that exist. Targets are matched against each revision's file list, so a
schema the PR adds or deletes still hits. A malformed target glob raises an error identifying the link.

## Other repositories

Name the other checkouts in `repos`, and a target can look into them:

```ts
export default defineConfig({
  entries: { gateway: 'tsconfig.json' },
  repos: { data: '../data' },
  links: [
    ...links.packageSource('@acme/data-client-grpc', 'data:proto/**'),
    ...links.packageSource('@acme/data-client-pubsub', 'data:schemas/avro/**'),
  ],
})
```

Now a change to `../data/proto/job.proto` hits every gateway entry that imports the client, with the
chain ending in `../data/proto/job.proto`. This answers "which of my tests does this change in the other
repository reach", before the client package is published and bumped. After the bump, the version change
in `package.json` and the lockfile selects the same files on its own.

The checkout may also live under the primary repository, for example at `vendor/data`. Its own diff
supplies the changed paths, including deletions and committed-only changes.

Where the other repository's changes come from:

| `repos.data` | Changed files |
|---|---|
| `'../data'` | With `base`: that checkout's diff against the fork point of the same ref (uncommitted work included, unless `uncommitted: false`). Without `base`: none; list them in `changed` as `../data/…`. |
| `{ path, base: 'origin/main' }` | The same, against its own ref. Use it when the default branches differ. |
| `{ path, changed: ['proto/job.proto'] }` | Exactly these, relative to `path`. No git. |

What it does not do:

- **It does not walk the other repository.** A `<repo>:` target matches that checkout's *changed files*.
  A change to something those files import is not followed there. Point the target at the files that
  matter (`data:proto/**`), not at a single root.
- **It is as precise as the import.** `import { Job } from '@acme/data-client-grpc'` says nothing about
  which proto `Job` comes from, so every proto counts. Subpath imports can be mapped one to one:
  `{ import: '@acme/data-client-grpc/build/generated/<**dir>/<name>', to: 'data:proto/<dir>/<name|snake>.proto' }`.
- The other repository's lockfile and manifests are ordinary changed files there. They say nothing about
  what is installed here.

## Presets

Presets are functions that return rules, so they compose with your own and you can write more:

```ts
links.snapshots()                          // a test → ./__snapshots__/<file>.snap
links.packageSource(name, to)              // imports of `name` or a subpath → to
```

```ts
// Your own: one rule set for every service in the fleet.
export const protoLinks = (generated: string, schemas: string) =>
  [{ from: `${generated}/<**dir>/<name>.ts`, to: `${schemas}/<dir>/<name|snake>.proto` }] as const
```

## JSON

The standalone binary reads the same rules from `affected.config.json`:

```json
{
  "entries": { "api": "tsconfig.json" },
  "repos": { "data": "../data" },
  "links": [
    { "from": "server/generated/proto/<**dir>/<name>.ts", "to": "proto/<dir>/<name|snake>.proto" },
    { "import": "#avro/<kind>{,/**}", "to": "schemas/avro/<kind>/**" },
    { "from": "emails/**/*.ejs", "match": "include\\(['\"]([^'\"]+)['\"]", "to": "./$1.ejs" }
  ]
}
```

## Links, inputs, globals or trace?

| You know | Use |
|---|---|
| "Files like this depend on files like that." | `links` |
| "This entry depends on these files", and nothing narrower. | `inputs` |
| "Everything depends on this file." | `globals` |
| An observed edge from a tracer or coverage run. | `trace` |
