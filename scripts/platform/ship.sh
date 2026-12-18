#!/usr/bin/env bash
# Push a change branch to the fork and open (or reuse) its PR against platform.
# Usage: ship.sh [--branch B] [--base platform] [--title T] [--watch] [--auto-merge]
# Merge stays manual unless --auto-merge is given, and then only if the base
# branch requires the Platform CI checks.
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
cd "$root"
# shellcheck source=scripts/platform/lib.sh
source scripts/platform/lib.sh
require_human
require_fork_origin
repo="$REPO"
required_checks=("cargo fmt" "clippy + tests (goose, goose-cli)")

branch="$(git rev-parse --abbrev-ref HEAD)"
base="platform"
title=""
watch=0
auto_merge=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --branch) branch="$2"; shift 2 ;;
    --base) base="$2"; shift 2 ;;
    --title) title="$2"; shift 2 ;;
    --watch) watch=1; shift ;;
    --auto-merge) auto_merge=1; shift ;;
    *) echo "opción desconocida: $1" >&2; exit 2 ;;
  esac
done

for b in "$branch" "$base"; do
  if [[ "$b" == "main" ]] || ! git check-ref-format --branch "$b" >/dev/null 2>&1 \
     || ! git show-ref --verify --quiet "refs/heads/$b"; then
    echo "ERROR: '$b' no es una rama local válida (main no se envía)." >&2
    exit 1
  fi
done
if [[ -n "$(git status --porcelain --untracked-files=no)" ]]; then
  echo "ERROR: hay cambios sin commit." >&2
  exit 1
fi

pr_url=""
if [[ "$branch" != "$base" ]]; then
  pr_url="$(gh pr view "$branch" --repo "$repo" --json url -q .url 2>/dev/null || true)"
  if [[ -n "$pr_url" ]]; then
    pr_base="$(gh pr view "$pr_url" --json baseRefName -q .baseRefName)"
    if [[ "$pr_base" != "$base" ]]; then
      echo "ERROR: PR existente $pr_url apunta a $pr_base, no a $base." >&2
      exit 1
    fi
  fi
fi

if [[ "$auto_merge" -eq 1 ]]; then
  contexts="$(gh api "repos/$repo/branches/$base/protection/required_status_checks" -q '.contexts[]' 2>/dev/null || true)"
  for c in "${required_checks[@]}"; do
    if ! grep -qxF "$c" <<< "$contexts"; then
      echo "ERROR: $base no exige el check '$c'; --auto-merge no espera CI. Fusioná a mano." >&2
      exit 1
    fi
  done
fi

git push -u origin "refs/heads/$branch:refs/heads/$branch"

if [[ "$branch" == "$base" ]]; then
  echo "Push de $base hecho; no hay PR (es la rama base)."
  if [[ "$watch" -eq 1 ]]; then
    sleep 5
    gh run watch --repo "$repo" "$(gh run list --repo "$repo" --branch "$branch" --limit 1 --json databaseId -q '.[0].databaseId')"
  fi
  exit 0
fi

if [[ -z "$pr_url" ]]; then
  [[ -z "$title" ]] && title="$(git log -1 --format=%s "$branch")"
  body_file="$(mktemp)"
  proposal="$(find openspec/changes -path "*$branch/proposal.md" 2>/dev/null | head -1)"
  {
    echo "Cambio: \`$branch\` -> \`$base\`"
    echo
    [[ -n "$proposal" ]] && sed -n '1,60p' "$proposal"
    echo
    echo "Commits:"
    git log --format='- %h %s' "origin/$base..$branch" 2>/dev/null || git log --format='- %h %s' "$base..$branch"
  } > "$body_file"
  pr_url="$(gh pr create --repo "$repo" --base "$base" --head "$branch" --title "$title" --body-file "$body_file")"
  rm -f "$body_file"
fi
echo "PR: $pr_url"

if [[ "$auto_merge" -eq 1 ]]; then
  gh pr merge "$pr_url" --auto --merge
  echo "Auto-merge activado: se fusiona cuando Platform CI pase."
fi
if [[ "$watch" -eq 1 ]]; then
  gh pr checks "$pr_url" --watch
fi
