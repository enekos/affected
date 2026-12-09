---
title: Coding agents
parent: Guides
nav_order: 6
---

# Coding agents and git hooks
{: .no_toc }

A coding agent edits code and then guesses what to test: the whole suite, which is slow, or nothing,
which is wrong. `affected` gives it the exact test files its edit reaches and the import chain that
explains each one.

1. TOC
{:toc}

## The MCP server

`affected mcp` serves the [Model Context Protocol](https://modelcontextprotocol.io) over stdio
(protocol revision 2025-06-18) with four tools:

| Tool | Arguments | Returns |
|---|---|---|
| `affected_tests` | `base?`, `uncommitted?`, `changed?` | The test files the changes reach, each with its import chain; uncertain ones with the reason; a ready-to-run command for the project's runner |
| `why` | `entry`, `base?`, `uncommitted?` | The shortest chain from a test file or entry to a changed file, every changed file that reaches it, and diagnostics |
| `blast_radius` | `file` | The test files or entries that reach `file`, as if it were about to change. Ask before editing |
| `entries` | | The entries of `affected.config.*`, or every test file the runner finds |

Tests come from the project's Vitest, Jest or Playwright config, as with `affected tests`. `why`,
`blast_radius` and `entries` use the config file's `entries` when it declares any. The repository is the
directory the agent starts the server in; pass `--cwd <dir>` to pick another, and `--config <file>` or
`--no-config` as with the CLI.

Without arguments, `affected_tests` compares with the fork point of the CI target branch or
`origin/HEAD`, uncommitted and untracked files included. `uncommitted: true` counts only what is not
committed yet; `base: "main"` picks the branch.

Errors, such as a missing runner or an unknown ref, come back as tool errors (`isError: true`) that the
agent can read; the server keeps running.

### Claude Code

```sh
claude mcp add affected -- npx -y @enekos/affected mcp
# shared with everyone who clones the repository, through .mcp.json:
claude mcp add --scope project affected -- npx -y @enekos/affected mcp
```

### Codex

```sh
codex mcp add affected -- npx -y @enekos/affected mcp
```

or in `~/.codex/config.toml`:

```toml
[mcp_servers.affected]
command = "npx"
args = ["-y", "@enekos/affected", "mcp"]
```

### Cursor

`.cursor/mcp.json` in the repository, or `~/.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "affected": { "command": "npx", "args": ["-y", "@enekos/affected", "mcp"] }
  }
}
```

With `@enekos/affected` in the project's `devDependencies`, `npx` finds the installed version and
starts faster.

## A Claude Code hook that runs the affected tests

The MCP server answers when the agent asks. A hook runs the tests whether it asks or not. This `Stop`
hook runs the affected tests when Claude is about to finish; when one fails it sends the output back
and Claude keeps working.

`.claude/hooks/affected-tests.sh`:

```sh
#!/bin/sh
# Claude Code Stop hook: run the tests the changes reach before Claude finishes.
input=$(cat)
# Already continuing because of this hook: let Claude stop rather than loop.
echo "$input" | grep -Eq '"stop_hook_active" *: *true' && exit 0
cd "$CLAUDE_PROJECT_DIR" || exit 0
if ! output=$(npx affected tests -- npx vitest run 2>&1); then
  echo "The tests your changes reach fail. Fix them before finishing:" >&2
  echo "$output" | tail -n 80 >&2
  exit 2
fi
```

`.claude/settings.json`:

```json
{
  "hooks": {
    "Stop": [
      { "hooks": [{ "type": "command", "command": "\"$CLAUDE_PROJECT_DIR\"/.claude/hooks/affected-tests.sh" }] }
    ]
  }
}
```

Make the script executable (`chmod +x`). Replace `npx vitest run` with `npx jest` or
`npx playwright test`. Exit code 2 blocks the stop and hands stderr to Claude. An empty selection skips
the command and exits 0; a failed analysis runs the whole suite. Remove the `stop_hook_active` line to
keep blocking until the tests pass (Claude Code caps consecutive blocks).

To run them after every edit instead, register the same script under `PostToolUse` with
`"matcher": "Edit|Write"`. Exit code 2 there shows the failure to Claude right after the edit. It
runs often, so keep it to fast unit tests.

## An AGENTS.md snippet

For agents without hooks, or alongside them, in `AGENTS.md` or `CLAUDE.md`:

```markdown
## Tests

- Before editing a file, ask the `affected` MCP tool `blast_radius` which tests reach it.
- After editing, run only the tests your changes reach: `npx affected tests -- npx vitest run`
  (or call `affected_tests` and run the `command` it returns). An empty selection means no test
  reaches your change; say so instead of running the whole suite.
- When a test you did not expect is selected, `why` (or `npx affected tests --format json`) shows
  the import chain from it to your change.
- Do not say you are done while an affected test fails.
```

## Pre-commit and pre-push

`affected tests --base HEAD` selects the tests that uncommitted changes (staged, unstaged and untracked)
reach, which is what a pre-commit hook checks. It may select more than the staged files alone need,
never less. Before a push, `--committed` drops uncommitted files and compares with the target branch.

### lefthook

`lefthook.yml`:

```yaml
pre-commit:
  commands:
    affected-tests:
      run: npx affected tests --base HEAD -- npx vitest run
pre-push:
  commands:
    affected-tests:
      run: npx affected tests --committed -- npx vitest run
```

### husky

`.husky/pre-commit`:

```sh
npx affected tests --base HEAD -- npx vitest run
```

`.husky/pre-push`:

```sh
npx affected tests --committed -- npx vitest run
```

Both pass the runner's exit code through, so a failing affected test stops the commit or push. When
nothing is affected the command is skipped and the hook passes.
