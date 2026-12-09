#!/usr/bin/env bash
# Resolves the ref to compare against and makes it available: fetches it into refs/remotes/origin/
# when it is a branch the checkout lacks, and on a shallow checkout fetches history until HEAD and it
# share a commit. Prints the ref. Inputs: INPUT_BASE, INPUT_FETCH, EVENT_BEFORE, EVENT_DEFAULT_BRANCH;
# see action.yml.
set -euo pipefail

base=$INPUT_BASE
if [ "$base" = auto ] && [ -z "${AFFECTED_BASE:-}" ] && [ -z "${GITHUB_BASE_REF:-}" ] && [ -n "${EVENT_BEFORE:-}" ]; then
  if [ "${EVENT_BEFORE//0/}" != "" ]; then
    # A push has no target branch: compare with the commit the branch pointed at before it.
    base=$EVENT_BEFORE
  else
    # A push that creates a branch has no previous commit: compare with the default branch.
    default=${EVENT_DEFAULT_BRANCH:-}
    if [ -z "$default" ]; then
      default=$(git ls-remote --symref origin HEAD 2>/dev/null | sed -n 's|^ref: refs/heads/\(.*\)[[:space:]]HEAD$|\1|p' || true)
    fi
    [ -n "$default" ] && base=origin/$default
  fi
fi

# What `auto` stands for in CI; empty outside it, where the CLI decides.
target=$base
if [ "$base" = auto ]; then
  if [ -n "${AFFECTED_BASE:-}" ]; then
    target=$AFFECTED_BASE
  elif [ -n "${GITHUB_BASE_REF:-}" ]; then
    target=origin/$GITHUB_BASE_REF
  else
    target=
  fi
fi

commit() {
  git rev-parse --verify --quiet "$1^{commit}" >/dev/null
}

shallow=$(git rev-parse --is-shallow-repository)
# A branch to fetch into refs/remotes/origin/: origin/<branch>, or a plain name the checkout cannot
# resolve. actions/checkout creates neither a local `main` nor `origin/main` on a shallow clone.
branch=
case $target in
  '') ;;
  origin/HEAD) ;;
  origin/*) branch=${target#origin/} ;;
  *) [[ $target =~ ^[0-9a-f]{7,40}$ ]] || commit "$target" || branch=$target ;;
esac

if [ -n "$branch" ]; then
  if [ "$INPUT_FETCH" = true ] && ! commit "refs/remotes/origin/$branch"; then
    depth=()
    [ "$shallow" = true ] && depth=(--depth=1)
    git fetch --no-tags --quiet ${depth[@]+"${depth[@]}"} origin "+refs/heads/$branch:refs/remotes/origin/$branch" >&2 || true
  fi
  if commit "refs/remotes/origin/$branch"; then
    # Hand the CLI what git resolves: origin/main, not main.
    if [ "$target" != "origin/$branch" ]; then
      base=origin/$branch
      target=$base
    fi
  fi
fi

if [ -n "$target" ] && [ "$INPUT_FETCH" = true ] && [ "$shallow" = true ]; then
  # Deepen both sides until they share a commit.
  if [ -n "$branch" ]; then
    refspec=("+refs/heads/$branch:refs/remotes/origin/$branch")
  else
    refspec=("$target")
    commit "$target" || git fetch --no-tags --quiet --depth=1 origin "$target" >&2 || true
  fi
  head=$(git rev-parse HEAD)
  for depth in 50 200 1000; do
    git merge-base HEAD "$target" >/dev/null 2>&1 && break
    git fetch --no-tags --quiet --deepen="$depth" origin "$head" "${refspec[@]}" >&2 || true
  done
  git merge-base HEAD "$target" >/dev/null 2>&1 || git fetch --no-tags --quiet --unshallow origin >&2 || true
fi

printf '%s\n' "$base"
