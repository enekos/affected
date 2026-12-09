#!/usr/bin/env node
// Selection Bench: replay declarative selection cases against the built `affected` binary.
//
//   node bench/run.mjs [--bin <path>] [--case <id>]… [--json-out <file>] [--md-out <file>] [--keep]
//
// Each case in bench/cases/*.json is a tiny repository: files at the base revision, a change, the
// entries to check and the entries the change must (and must not) select. The runner commits the base
// and the change into a temporary git repository, runs `affected --base <base> --json`, and scores it.
//
// Exit 1 when a required case misses a must-hit entry, selects a must-not-hit entry or errors.
// Cases marked `known` are expected to fail: they are reported, never fail the run, and show up as
// "unexpectedly passing" once they pass, so the marker can be removed.
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
const root = path.dirname(here)

function parseArgs(argv) {
  const opts = { bin: process.env.AFFECTED_BIN, cases: [], jsonOut: null, mdOut: null, keep: false }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]
    if (a === '--bin') opts.bin = argv[++i]
    else if (a === '--case') opts.cases.push(argv[++i])
    else if (a === '--json-out') opts.jsonOut = argv[++i]
    else if (a === '--md-out') opts.mdOut = argv[++i]
    else if (a === '--keep') opts.keep = true
    else if (a === '-h' || a === '--help') {
      console.log('usage: node bench/run.mjs [--bin <affected>] [--case <id>]… [--json-out <file>] [--md-out <file>] [--keep]')
      process.exit(0)
    } else {
      console.error(`unknown argument: ${a}`)
      process.exit(2)
    }
  }
  return opts
}

function findBin(explicit) {
  if (explicit) return path.resolve(explicit)
  const exe = process.platform === 'win32' ? 'affected.exe' : 'affected'
  const targets = [process.env.CARGO_TARGET_DIR, path.join(root, 'target')].filter(Boolean)
  const found = targets
    .flatMap((t) => ['release', 'debug'].map((p) => path.join(t, p, exe)))
    .filter((p) => fs.existsSync(p))
    .sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)
  if (!found.length) {
    console.error('no affected binary: run `cargo build -p affected-ts` or pass --bin / AFFECTED_BIN')
    process.exit(2)
  }
  return found[0]
}

function loadCases(filter) {
  const dir = path.join(here, 'cases')
  const cases = fs
    .readdirSync(dir)
    .filter((f) => f.endsWith('.json'))
    .sort()
    .map((f) => {
      const c = JSON.parse(fs.readFileSync(path.join(dir, f), 'utf8'))
      c.id ??= f.replace(/\.json$/, '')
      validate(c, f)
      return c
    })
  return filter.length ? cases.filter((c) => filter.includes(c.id)) : cases
}

function validate(c, file) {
  const fail = (msg) => {
    throw new Error(`${file}: ${msg}`)
  }
  if (!c.base || typeof c.base !== 'object') fail('`base` must map paths to contents')
  if (!Array.isArray(c.change) || !c.change.length) fail('`change` must be a nonempty list')
  if (!c.entries || !Object.keys(c.entries).length) fail('`entries` must name at least one entry')
  if (!c.expect?.hit?.length) fail('`expect.hit` must name at least one entry')
  for (const name of [...c.expect.hit, ...(c.expect.notHit ?? [])]) {
    if (!(name in c.entries)) fail(`expected entry ${name} is not in \`entries\``)
  }
  for (const op of c.change) {
    if (!['edit', 'add', 'delete', 'rename'].includes(op.op)) fail(`unknown change op ${op.op}`)
  }
}

const text = (content) => (typeof content === 'string' ? content : JSON.stringify(content, null, 2) + '\n')

function write(dir, rel, content) {
  const file = path.join(dir, rel)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, text(content))
}

function git(dir, ...args) {
  const r = spawnSync('git', args, { cwd: dir, encoding: 'utf8' })
  if (r.status !== 0) throw new Error(`git ${args.join(' ')}: ${r.stderr.trim()}`)
  return r.stdout.trim()
}

function materialise(c, dir) {
  for (const [rel, content] of Object.entries(c.base)) write(dir, rel, content)
  for (const [link, target] of Object.entries(c.symlinks ?? {})) {
    const file = path.join(dir, link)
    fs.mkdirSync(path.dirname(file), { recursive: true })
    fs.symlinkSync(target, file, 'dir')
  }
  const env = ['-c', 'user.email=bench@localhost', '-c', 'user.name=bench', '-c', 'commit.gpgsign=false']
  git(dir, 'init', '-q', '-b', 'main')
  git(dir, 'add', '-A')
  git(dir, ...env, 'commit', '-q', '-m', 'base')
  const base = git(dir, 'rev-parse', 'HEAD')
  for (const op of c.change) {
    if (op.op === 'edit' || op.op === 'add') {
      const prev = fs.existsSync(path.join(dir, op.path)) ? fs.readFileSync(path.join(dir, op.path), 'utf8') : ''
      write(dir, op.path, op.content ?? `${prev}\n// changed\n`)
    } else if (op.op === 'delete') {
      git(dir, 'rm', '-q', op.path)
    } else if (op.op === 'rename') {
      fs.mkdirSync(path.dirname(path.join(dir, op.to)), { recursive: true })
      git(dir, 'mv', op.from, op.to)
      if (op.content !== undefined) write(dir, op.to, op.content)
    }
  }
  git(dir, 'add', '-A')
  git(dir, ...env, 'commit', '-q', '-m', 'change')
  return base
}

function runCase(c, bin) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), `affected-bench-${c.id}-`))
  const started = performance.now()
  try {
    const base = materialise(c, dir)
    const args = ['--base', base, '--committed', '--json', ...(c.args ?? [])]
    for (const [name, paths] of Object.entries(c.entries)) args.push('-e', `${name}=${paths}`)
    const r = spawnSync(bin, args, { cwd: dir, encoding: 'utf8' })
    const ms = Math.round(performance.now() - started)
    let report
    try {
      report = JSON.parse(r.stdout)
    } catch {
      return { error: (r.stderr || r.stdout || `exit ${r.status}`).trim().split('\n')[0], ms, dir }
    }
    const hit = report.entries.filter((e) => e.hit).map((e) => e.name)
    const diagnostics = report.entries.flatMap((e) => e.diagnostics ?? []).length
    return { hit, diagnostics, ms, dir }
  } catch (err) {
    return { error: String(err.message ?? err), ms: Math.round(performance.now() - started), dir }
  }
}

function score(c, run) {
  const mustHit = c.expect.hit
  const mustNotHit = c.expect.notHit ?? []
  const base = { id: c.id, known: c.known ?? null, mustHit: mustHit.length, mustNotHit: mustNotHit.length, ms: run.ms }
  if (run.error) return { ...base, outcome: c.known ? 'known-miss' : 'error', error: run.error, found: 0, missed: mustHit, overSelected: [], selected: [] }
  const missed = mustHit.filter((n) => !run.hit.includes(n))
  const overSelected = mustNotHit.filter((n) => run.hit.includes(n))
  const ok = !missed.length && !overSelected.length
  const outcome = ok ? (c.known ? 'unexpectedly-passing' : 'pass') : c.known ? 'known-miss' : missed.length ? 'miss' : 'over-select'
  return { ...base, outcome, found: mustHit.length - missed.length, missed, overSelected, selected: run.hit, diagnostics: run.diagnostics }
}

function summarise(results, bin) {
  const sum = (rs, k) => rs.reduce((n, r) => n + r[k], 0)
  const count = (o) => results.filter((r) => r.outcome === o).length
  const required = results.filter((r) => !r.known)
  const labelledHits = (rs) => rs.reduce((n, r) => n + r.found + r.overSelected.length, 0)
  const ratio = (a, b) => (b ? +(a / b).toFixed(4) : 1)
  return {
    binary: path.relative(root, bin) || bin,
    cases: results.length,
    pass: count('pass'),
    knownMiss: count('known-miss'),
    unexpectedlyPassing: count('unexpectedly-passing'),
    miss: count('miss'),
    overSelect: count('over-select'),
    error: count('error'),
    // Required cases only: what CI gates on.
    recall: ratio(sum(required, 'found'), sum(required, 'mustHit')),
    precision: ratio(sum(required, 'found'), labelledHits(required)),
    // Every case, known misses included: the honest number.
    recallAll: ratio(sum(results, 'found'), sum(results, 'mustHit')),
    precisionAll: ratio(sum(results, 'found'), labelledHits(results)),
    results,
  }
}

const icon = { pass: 'pass', 'known-miss': 'known miss', 'unexpectedly-passing': '**unexpectedly passing**', miss: '**MISS**', 'over-select': '**OVER-SELECT**', error: '**ERROR**' }

function markdown(s) {
  const lines = [
    '| Case | Outcome | Must-hit found | Over-selected | Known | Notes |',
    '|---|---|---|---|---|---|',
  ]
  for (const r of s.results) {
    const notes = r.error ? `error: ${r.error}` : r.missed.length ? `missed ${r.missed.join(', ')}` : ''
    lines.push(`| \`${r.id}\` | ${icon[r.outcome]} | ${r.found}/${r.mustHit} | ${r.overSelected.length ? r.overSelected.join(', ') : '-'} | ${r.known ? `\`${r.known}\`` : '-'} | ${notes.replaceAll('|', '\\|')} |`)
  }
  const pct = (x) => `${(x * 100).toFixed(1)}%`
  lines.push(
    '',
    `**${s.cases} cases:** ${s.pass} pass, ${s.knownMiss} known miss, ${s.unexpectedlyPassing} unexpectedly passing, ${s.miss} miss, ${s.overSelect} over-select, ${s.error} error.`,
    `Recall ${pct(s.recall)} and precision ${pct(s.precision)} on required cases; ${pct(s.recallAll)} and ${pct(s.precisionAll)} counting known misses.`,
  )
  return lines.join('\n') + '\n'
}

const opts = parseArgs(process.argv.slice(2))
const bin = findBin(opts.bin)
const cases = loadCases(opts.cases)
const results = cases.map((c) => {
  const run = runCase(c, bin)
  if (!opts.keep) fs.rmSync(run.dir, { recursive: true, force: true })
  else console.error(`${c.id}: ${run.dir}`)
  return score(c, run)
})
const summary = summarise(results, bin)
const md = markdown(summary)
process.stdout.write(md)
if (opts.jsonOut) fs.writeFileSync(opts.jsonOut, JSON.stringify(summary, null, 2) + '\n')
if (opts.mdOut) fs.writeFileSync(opts.mdOut, md)
if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `## Selection Bench\n\n${md}`)
for (const r of results.filter((r) => r.outcome === 'unexpectedly-passing')) {
  console.error(`${r.id} passes: remove its \`known\` marker so it becomes required.`)
}
const failed = results.filter((r) => ['miss', 'over-select', 'error'].includes(r.outcome))
for (const r of failed) console.error(`${r.id}: ${r.outcome}${r.error ? ` (${r.error})` : r.missed.length ? ` (missed ${r.missed.join(', ')})` : ` (selected ${r.overSelected.join(', ')})`}`)
process.exit(failed.length ? 1 : 0)
