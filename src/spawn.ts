import { statSync } from 'node:fs'
import { delimiter, extname, join } from 'node:path'

/** How to start a command: the file to run, its arguments, and whether Node must pass them unquoted. */
export interface Spawn {
  readonly file: string
  readonly args: readonly string[]
  readonly windowsVerbatimArguments: boolean
}

/** Characters cmd.exe treats specially; each is escaped with `^`. */
const CMD_META = /([()\][%!^"`<>&|;, *?])/g

/** npm and pnpm shims in node_modules/.bin, which run the command line through cmd.exe a second time. */
const CMD_SHIM = /node_modules[\\/]\.bin[\\/][^\\/]+\.cmd$/i

/**
 * One argument quoted for `cmd.exe /d /s /c "…"` running a .cmd or .bat file: quoted for the
 * program's own command-line parser, then every cmd.exe metacharacter escaped with `^`, twice for a
 * node_modules/.bin shim that passes its arguments through cmd.exe again. The same rules as cross-spawn.
 */
export function quoteCmdArgument(arg: string, shim = false): string {
  let quoted = arg
    // Backslashes before a quote double, and the quote is escaped.
    .replace(/(\\*)"/g, '$1$1\\"')
    // Backslashes at the end double, since a quote follows them.
    .replace(/(\\*)$/, '$1$1')
  quoted = `"${quoted}"`.replace(CMD_META, '^$1')
  return shim ? quoted.replace(CMD_META, '^$1') : quoted
}

function isFile(path: string): boolean {
  try {
    return statSync(path).isFile()
  } catch {
    return false
  }
}

/**
 * Where Windows finds `program`: the path itself when it has a directory or an extension that exists,
 * else the first `PATH` directory holding it with a `PATHEXT` extension. The working directory is not
 * searched.
 */
export function whichWindows(program: string, env: NodeJS.ProcessEnv, exists: (path: string) => boolean = isFile): string | undefined {
  const extensions = (env.PATHEXT ?? '.COM;.EXE;.BAT;.CMD').split(';').filter(Boolean)
  const candidates = (path: string) => [...(extname(path) ? [path] : []), ...extensions.map(ext => path + ext)]
  if (/[\\/:]/.test(program)) return candidates(program).find(exists)
  const dirs = (env.PATH ?? env.Path ?? '').split(delimiter).filter(Boolean)
  for (const dir of dirs) {
    const found = candidates(join(dir, program)).find(exists)
    if (found) return found
  }
  return undefined
}

/**
 * How to start `program` with `args` without a shell interpreting them. On Windows, .cmd and .bat
 * files (pnpm, npx and other shims) only start through cmd.exe, so they run through it with every
 * argument quoted; everything else starts directly.
 */
export function spawnCommand(program: string, args: readonly string[], platform: NodeJS.Platform = process.platform, env: NodeJS.ProcessEnv = process.env, exists?: (path: string) => boolean): Spawn {
  if (platform !== 'win32') return { file: program, args, windowsVerbatimArguments: false }
  const resolved = whichWindows(program, env, exists)
  if (!resolved || !/\.(cmd|bat)$/i.test(resolved)) return { file: resolved ?? program, args, windowsVerbatimArguments: false }
  const shim = CMD_SHIM.test(resolved)
  const line = [resolved.replace(CMD_META, '^$1'), ...args.map(arg => quoteCmdArgument(arg, shim))].join(' ')
  return { file: env.ComSpec ?? 'cmd.exe', args: ['/d', '/s', '/c', `"${line}"`], windowsVerbatimArguments: true }
}
