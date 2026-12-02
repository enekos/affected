#!/usr/bin/env bash
# Resolves the ref to compare against and, on a shallow checkout, fetches history until HEAD and it
# share a commit. Prints the ref. Inputs: INPUT_BASE, INPUT_FETCH, EVENT_BEFORE; see action.yml.
set -euo pipefail

base=$INPUT_BASE
if [ "$base" = auto ] && [ -z "${AFFECTED_BASE:-}" ] && [ -z "${GITHUB_BASE_REF:-}" ] &&
  [ -n "${EVENT_BEFORE:-}" ] && [ "${EVENT_BEFORE//0/}" != "" ]; then
  # A push has no target branch: compare with the commit the branch pointed at before it.
  base=$EVENT_BEFORE
fi

if [ "$INPUT_FETCH" = true ] && [ "$(git rev-parse --is-shallow-repository)" = true ]; then
  # Fetch the base, then deepen both sides until they share a commit.
  case $base in
    auto) branch=${GITHUB_BASE_REF:-} ;;
    origin/*) branch=${base#origin/} ;;
    *) branch= ;;
  esac
  if [ -n "$branch" ]; then
    refspec=("+refs/heads/$branch:refs/remotes/origin/$branch")
    target=origin/$branch
  elif [ "$base" != auto ]; then
    refspec=("$base")
    target=$base
  else
    refspec=()
    target=
  fi
  if [ -n "$target" ]; then
    head=$(git rev-parse HEAD)
    git fetch --no-tags --quiet --depth=1 origin "${refspec[@]}" >&2 || true
    for depth in 50 200 1000; do
      git merge-base HEAD "$target" >/dev/null 2>&1 && break
      git fetch --no-tags --quiet --deepen="$depth" origin "$head" "${refspec[@]}" >&2 || true
    done
    git merge-base HEAD "$target" >/dev/null 2>&1 || git fetch --no-tags --quiet --unshallow origin >&2 || true
  fi
fi

printf '%s\n' "$base"
