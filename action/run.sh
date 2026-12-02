#!/usr/bin/env bash
# The GitHub Action's step. Inputs arrive as INPUT_* variables; see action.yml.
set -euo pipefail

base=$(bash "$GITHUB_ACTION_PATH/action/base.sh")

if [ -n "${AFFECTED_BIN:-}" ]; then
  read -ra cli <<<"$AFFECTED_BIN"
else
  version=${INPUT_VERSION:-$(node -p "require(process.env.GITHUB_ACTION_PATH + '/package.json').version")}
  cli=(npx --yes "@enekos/affected@$version")
fi

args=()
[ "$INPUT_ENTRIES" = tests ] && args+=(tests)
args+=(--base "$base" --github-output)
[ "$INPUT_SUMMARY" = true ] && args+=(--github-summary)
read -ra extra <<<"$INPUT_ARGS"
args+=(${extra[@]+"${extra[@]}"})

if [ -n "$INPUT_RUN" ]; then
  read -ra command <<<"$INPUT_RUN"
  exec "${cli[@]}" "${args[@]}" -- "${command[@]}"
fi
exec "${cli[@]}" "${args[@]}"
