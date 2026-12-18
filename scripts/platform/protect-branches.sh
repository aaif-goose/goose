#!/usr/bin/env bash
# Option E: GitHub branch protection for the fork. Run once in your terminal.
# platform: Platform CI checks required to merge PRs (enables ship.sh --auto-merge).
# main and platform: no force-push, no deletion.
# Admins (you) are not enforced, so your own direct pushes still go through.
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
cd "$root"
# shellcheck source=scripts/platform/lib.sh
source scripts/platform/lib.sh
require_human
require_fork_origin
repo="$REPO"

visibility="$(gh repo view "$repo" --json visibility -q .visibility)"
echo "repo=$repo visibility=$visibility"

protect() {
  local branch="$1" checks_json="$2"
  gh api -X PUT "repos/$repo/branches/$branch/protection" --input - <<JSON
{
  "required_status_checks": $checks_json,
  "enforce_admins": false,
  "required_pull_request_reviews": null,
  "restrictions": null,
  "allow_force_pushes": false,
  "allow_deletions": false
}
JSON
}

if ! protect platform '{"strict": false, "contexts": ["cargo fmt", "clippy + tests (goose, goose-cli)"]}' >/dev/null \
   || ! protect main null >/dev/null; then
  echo "ERROR: GitHub rechazó la protección. Si el repo es privado en plan Free, branch protection requiere repo público o GitHub Pro." >&2
  exit 1
fi
echo "protegidas: platform (checks requeridos), main (sin force-push ni borrado)"

gh api -X PATCH "repos/$repo" -F allow_auto_merge=true >/dev/null
echo "auto-merge habilitado en el repo (solo actúa con ship.sh --auto-merge)"

echo "Verificación:"
gh api "repos/$repo/branches/platform/protection/required_status_checks" -q '.contexts[]' | sed 's/^/  check requerido: /'
