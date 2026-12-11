// @ts-check
// What the Action scripts share: workflow commands, Markdown helpers, starting the CLI without a shell,
// and keeping one pull request comment up to date. Plain JavaScript: it runs on whatever Node the
// workflow set up.
import { spawnSync } from 'node:child_process'
import { appendFileSync, realpathSync, statSync } from 'node:fs'
import { delimiter, extname, join } from 'node:path'

/**
 * Workflow command text: a message ends at a newline.
 * @param {string} text
 */
export function commandData(text) {
  return text.replace(/%/g, '%25').replace(/\r/g, '%0D').replace(/\n/g, '%0A')
}

/**
 * A workflow command property, which also ends at `,` and `:`.
 * @param {string} text
 */
export function commandProperty(text) {
  return commandData(text).replace(/:/g, '%3A').replace(/,/g, '%2C')
}

/**
 * Inline code that survives a Markdown table cell.
 * @param {string} text
 */
export function code(text) {
  return '`' + text.replace(/`/g, "'").replace(/\|/g, '\\|').replace(/\n/g, ' ') + '`'
}

/** @param {number} count @param {string} one @param {string} [many] */
export function plural(count, one, many = `${one}s`) {
  return `${count.toLocaleString('en-US')} ${count === 1 ? one : many}`
}

/** @param {string} summary @param {string} body */
export function details(summary, body) {
  return `<details><summary>${summary}</summary>\n\n${body}\n\n</details>`
}

/**
 * A comment's first line, by which the next run finds it. Neither part can end the HTML comment early.
 * @param {string} kind such as `affected-coverage`
 * @param {string} key
 */
export function commentTag(kind, key) {
  return `<!-- ${kind}:${key.replace(/[<>\r\n]/g, '_').replace(/-{2,}/g, '-')} -->`
}

/** The login that comments under the token GitHub Actions gives a workflow. */
const ACTIONS_BOT = 'github-actions[bot]'

/**
 * Updates the comment that starts with `tag` on the pull request, or adds one. Only a comment the
 * token's own identity wrote counts: anyone can start a comment with the tag.
 * @param {{ api: string, repository: string, issue: number, token: string, tag: string, body: string,
 *   fetch?: typeof globalThis.fetch }} options
 * @returns {Promise<string>} the comment's URL
 */
export async function upsertOwnComment({ api, repository, issue, token, tag, body, fetch = globalThis.fetch }) {
  const headers = {
    accept: 'application/vnd.github+json',
    authorization: `Bearer ${token}`,
    'content-type': 'application/json',
    'user-agent': 'enekos/affected',
    'x-github-api-version': '2022-11-28',
  }
  /** @param {string} url @param {RequestInit} [init] */
  const call = async (url, init) => {
    const response = await fetch(url, { ...init, headers })
    if (!response.ok) throw new Error(`${init?.method ?? 'GET'} ${url}: ${response.status} ${await response.text()}`)
    return /** @type {Promise<any>} */ (response.json())
  }
  // A workflow's own token cannot read `/user`: its comments are the Actions bot's.
  /** @type {string} */
  let author = ACTIONS_BOT
  try {
    const user = await call(`${api}/user`)
    if (typeof user?.login === 'string') author = user.login
  } catch {}
  /** @param {{ user?: { login?: string, type?: string } | null }} comment */
  const ours = comment => comment.user?.login === author && (author !== ACTIONS_BOT || comment.user?.type === 'Bot')
  /** @type {{ id: number } | undefined} */
  let existing
  // Past 50 pages of 100, add a new comment rather than page on.
  for (let page = 1; !existing && page <= 50; page++) {
    /** @type {{ id: number, body?: string, user?: { login?: string, type?: string } | null }[]} */
    const comments = await call(`${api}/repos/${repository}/issues/${issue}/comments?per_page=100&page=${page}`)
    existing = comments.find(comment => comment.body?.startsWith(tag) && ours(comment))
    if (comments.length < 100) break
  }
  const comment = existing
    ? await call(`${api}/repos/${repository}/issues/comments/${existing.id}`, { method: 'PATCH', body: JSON.stringify({ body }) })
    : await call(`${api}/repos/${repository}/issues/${issue}/comments`, { method: 'POST', body: JSON.stringify({ body }) })
  return comment.html_url
}

/** @param {string | undefined} text */
export function words(text) {
  return (text ?? '').split(/\s+/).filter(Boolean)
}

/** @param {string} text */
export function parseJson(text) {
  try {
    return text.trim() ? JSON.parse(text) : undefined
  } catch {
    return undefined
  }
}

/** Characters cmd.exe treats specially; each is escaped with `^`. */
const CMD_META = /([()\][%!^"`<>&|;, *?])/g
/** npm and pnpm shims in node_modules/.bin, which run the command line through cmd.exe a second time. */
const CMD_SHIM = /node_modules[\\/]\.bin[\\/][^\\/]+\.cmd$/i

/** @param {string} arg @param {boolean} shim */
function quoteCmdArgument(arg, shim) {
  const quoted = `"${arg.replace(/(\\*)"/g, '$1$1\\"').replace(/(\\*)$/, '$1$1')}"`.replace(CMD_META, '^$1')
  return shim ? quoted.replace(CMD_META, '^$1') : quoted
}

/** @param {string} path */
function isFile(path) {
  try {
    return statSync(path).isFile()
  } catch {
    return false
  }
}

/**
 * How to start `program` without a shell interpreting its arguments: on Windows a .cmd or .bat shim
 * (npx, pnpm) runs through cmd.exe with every argument quoted. A copy of src/spawn.ts's spawnCommand,
 * since this script runs without a build; test/coverage-action.test.ts keeps the two in step.
 * @param {string} program @param {readonly string[]} args
 * @param {NodeJS.Platform} [platform] @param {NodeJS.ProcessEnv} [env] @param {(path: string) => boolean} [exists]
 * @returns {{ file: string, args: readonly string[], windowsVerbatimArguments: boolean }}
 */
export function spawnCommand(program, args, platform = process.platform, env = process.env, exists = isFile) {
  if (platform !== 'win32') return { file: program, args, windowsVerbatimArguments: false }
  const extensions = (env.PATHEXT ?? '.COM;.EXE;.BAT;.CMD').split(';').filter(Boolean)
  /** @param {string} path */
  const candidates = path => [...(extname(path) ? [path] : []), ...extensions.map(ext => path + ext)]
  const dirs = /[\\/:]/.test(program) ? [] : (env.PATH ?? env.Path ?? '').split(delimiter).filter(Boolean)
  const resolved = /[\\/:]/.test(program)
    ? candidates(program).find(exists)
    : dirs.map(dir => candidates(join(dir, program)).find(exists)).find(Boolean)
  if (!resolved || !/\.(cmd|bat)$/i.test(resolved)) return { file: resolved ?? program, args, windowsVerbatimArguments: false }
  const shim = CMD_SHIM.test(resolved)
  const line = [resolved.replace(CMD_META, '^$1'), ...args.map(arg => quoteCmdArgument(arg, shim))].join(' ')
  return { file: env.ComSpec ?? 'cmd.exe', args: ['/d', '/s', '/c', `"${line}"`], windowsVerbatimArguments: true }
}

/**
 * Runs `command` plus `args` without a shell; stdout is captured.
 * @param {readonly string[]} command
 * @param {readonly string[]} args
 * @param {{ stderr?: boolean, stdout?: boolean }} [options] `stdout: true` passes stdout through instead
 */
export function cli(command, args, { stderr = true, stdout = false } = {}) {
  const [program, ...rest] = command
  if (!program) throw new Error('no affected command')
  // No shell: arguments reach the CLI as they are, on Windows too.
  const start = spawnCommand(program, [...rest, ...args])
  return spawnSync(start.file, start.args, {
    encoding: 'utf8',
    maxBuffer: 1 << 30,
    stdio: ['inherit', stdout ? 'inherit' : 'pipe', stderr ? 'inherit' : 'pipe'],
    windowsVerbatimArguments: start.windowsVerbatimArguments,
  })
}

/** @param {string} variable @param {string} text */
export function append(variable, text) {
  const file = process.env[variable]
  if (file) appendFileSync(file, text)
}

/** @param {string} path */
export function real(path) {
  try {
    return realpathSync(path)
  } catch {
    return path
  }
}
