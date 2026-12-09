#!/usr/bin/env node
// Replay real commits of a local OSS checkout through `affected` (see bench/oss.md).
//
//   node bench/oss.mjs --repo <checkout> [--commits 50] [--bin <affected>] [--out <file.json>] -- <affected args…>
//
// For each of the last N non-merge commits on HEAD, checks the commit out in a detached worktree and
// runs `affected --base <sha>^ --committed --json <affected args…>` there. It writes one record per
// commit: the changed files and the entries hit. Comparing those records with an oracle (a bundler
// metafile, or the tests that actually failed) is the manual step oss.md describes.
//
// Never runs in CI: it needs a clone the caller made, and nothing here touches the network.
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'

const argv = process.argv.slice(2)
const split = argv.indexOf('--')
const own = split < 0 ? argv : argv.slice(0, split)
const affectedArgs = split < 0 ? [] : argv.slice(split + 1)
const opt = (name, fallback) => {
  const i = own.indexOf(name)
  return i < 0 ? fallback : own[i + 1]
}
const repo = opt('--repo')
const commits = Number(opt('--commits', '50'))
const bin = path.resolve(opt('--bin', process.env.AFFECTED_BIN ?? 'target/release/affected'))
const out = opt('--out')
if (!repo || !affectedArgs.length) {
  console.error('usage: node bench/oss.mjs --repo <checkout> [--commits N] [--bin <affected>] [--out <file>] -- <affected args…>')
  process.exit(2)
}

const git = (cwd, ...args) => {
  const r = spawnSync('git', args, { cwd, encoding: 'utf8' })
  if (r.status !== 0) throw new Error(`git ${args.join(' ')}: ${r.stderr.trim()}`)
  return r.stdout.trim()
}

const shas = git(repo, 'rev-list', '--no-merges', `--max-count=${commits}`, 'HEAD').split('\n').filter(Boolean)
const records = []
for (const sha of shas) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'affected-oss-'))
  try {
    git(repo, 'worktree', 'add', '--detach', '-q', dir, sha)
    const r = spawnSync(bin, ['--base', `${sha}^`, '--committed', '--json', ...affectedArgs], { cwd: dir, encoding: 'utf8' })
    let report = null
    try {
      report = JSON.parse(r.stdout)
    } catch {}
    records.push({
      sha,
      subject: git(repo, 'log', '-1', '--format=%s', sha),
      changed: report?.changed ?? [],
      hit: report?.entries.filter((e) => e.hit).map((e) => e.name) ?? [],
      error: report ? null : (r.stderr || `exit ${r.status}`).trim().split('\n')[0],
    })
    console.error(`${sha.slice(0, 8)} ${records.at(-1).hit.length} hit${records.at(-1).error ? ` (error: ${records.at(-1).error})` : ''}`)
  } finally {
    spawnSync('git', ['worktree', 'remove', '--force', dir], { cwd: repo })
    fs.rmSync(dir, { recursive: true, force: true })
  }
}
const json = JSON.stringify({ repo: path.resolve(repo), args: affectedArgs, records }, null, 2) + '\n'
if (out) fs.writeFileSync(out, json)
else process.stdout.write(json)
