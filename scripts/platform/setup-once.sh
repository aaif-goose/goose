#!/usr/bin/env bash
# One-time git/GitHub setup for the platform fork. Run it in your own terminal
# (not from an agent): it writes .git/config and changes GitHub settings.
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
cd "$root"
# shellcheck source=scripts/platform/lib.sh
source scripts/platform/lib.sh
require_human

require_fork_origin
repo="$REPO"
keep="platform-ci.yml"

ask() { read -r -p "$1 [s/N] " a; [[ "$a" == [sSyY]* ]]; }

echo "== A. Blindaje local"
git remote set-url --push upstream no_push
git config core.hooksPath scripts/platform/hooks
echo "upstream push -> no_push; hooks -> scripts/platform/hooks (encadenan los globales)"

echo "== C. Credenciales"
if ! gh auth status >/dev/null 2>&1; then
  echo "gh sin sesión. Corré: gh auth login" >&2
  exit 1
fi
gh auth setup-git
gh repo set-default "$repo"
echo "gh OK; default repo = $repo (los PR van al fork, no a upstream)"

echo "== B. Actions en el fork"
if ask "¿Habilitar Actions en $repo?"; then
  gh api -X PUT "repos/$repo/actions/permissions" -F enabled=true -f allowed_actions=selected
  gh api -X PUT "repos/$repo/actions/permissions/selected-actions" --input - <<'JSON'
{"github_owned_allowed": true, "verified_allowed": false,
 "patterns_allowed": ["actions-rust-lang/setup-rust-toolchain@*", "Swatinem/rust-cache@*"]}
JSON
fi
echo "Desactivando workflows de upstream (todos salvo $keep)..."
workflows="$(gh workflow list --repo "$repo" --all --limit 500 --json path,state -q '.[] | select(.state=="active") | .path')"
failed=0
while read -r path; do
  [[ -z "$path" || "$(basename "$path")" == "$keep" ]] && continue
  if gh workflow disable --repo "$repo" "$(basename "$path")"; then
    echo "  off: $path"
  else
    echo "  FALLÓ: $path" >&2
    failed=1
  fi
done <<< "$workflows"
if [[ "$failed" -eq 1 ]]; then
  echo "ERROR: quedaron workflows de upstream activos; no pusheo." >&2
  exit 1
fi

echo "== Primer push"
branch="$(git rev-parse --abbrev-ref HEAD)"
if [[ "$branch" == "platform" ]] && ask "¿Pushear platform a origin ahora (dispara Platform CI)?"; then
  git push -u origin platform
  echo "CI: gh run watch --repo $repo"
fi
echo "Listo."
