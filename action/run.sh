#!/usr/bin/env bash
# The GitHub Action's step. Inputs arrive as INPUT_* variables; see action.yml.
set -euo pipefail

# Splits $1 into the array `words` the way a shell quotes words: whitespace and newlines separate
# them, '…' and "…" group them, and \ outside quotes escapes the next character. Nothing is run: no
# variables, globs, command substitution or redirection. xargs splits; each word comes back
# NUL-terminated with an `x` prefix, so an empty quoted word survives.
split_words() {
  words=()
  [ -n "${1//[[:space:]]/}" ] || return 0
  local parsed word
  parsed=$(mktemp)
  if ! printf '%s\n' "$1" | xargs printf 'x%s\0' >"$parsed"; then
    rm -f "$parsed"
    echo "affected: cannot split into words, check the quotes: $1" >&2
    exit 2
  fi
  while IFS= read -r -d '' word; do
    words+=("${word#x}")
  done <"$parsed"
  rm -f "$parsed"
}

base=$(bash "$GITHUB_ACTION_PATH/action/base.sh")

if [ -n "${AFFECTED_BIN:-}" ]; then
  split_words "$AFFECTED_BIN"
  cli=("${words[@]}")
else
  version=${INPUT_VERSION:-$(node -p "require(process.env.GITHUB_ACTION_PATH + '/package.json').version")}
  cli=(npx --yes "@enekos/affected@$version")
fi

args=()
[ "$INPUT_ENTRIES" = tests ] && args+=(tests)
args+=(--base "$base" --github-output)
[ "$INPUT_SUMMARY" = true ] && args+=(--github-summary)
split_words "$INPUT_ARGS"
args+=(${words[@]+"${words[@]}"})

split_words "$INPUT_RUN"
if [ "${#words[@]}" -gt 0 ]; then
  exec "${cli[@]}" "${args[@]}" -- "${words[@]}"
fi
exec "${cli[@]}" "${args[@]}"
