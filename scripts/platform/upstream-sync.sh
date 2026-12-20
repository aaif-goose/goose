#!/usr/bin/env bash
# Sync the fork's `platform` branch with upstream `aaif-goose/goose` `main`.
# Runs inside the sandbox: it fetches and commits locally but NEVER pushes and
# NEVER changes `platform` or `main`. See docs/upstream-sync.md for the runbook.
#
# Usage: upstream-sync.sh [--check | --continue | --abort]
#                         [--upstream-ref upstream/main] [--base platform]
#                         [--report PATH]
#
# Exit codes:
#   0  ok / up to date
#   10 behind (--check only)
#   3  conflict
#   2  usage or guard failure
#   1  unexpected error
#
# Test-only hooks (never set in real use; the default code path ignores them):
#   UPSTREAM_SYNC_ALLOW_ANY_UPSTREAM=1  skip the "upstream == aaif-goose/goose" guard
#   UPSTREAM_SYNC_ALLOW_ANY_ORIGIN=1    skip the "origin == fork" guard
set -euo pipefail

UPSTREAM_REPO="aaif-goose/goose"
FORK_SUFFIX="/goose_platform"

EXIT_OK=0
EXIT_ERROR=1
EXIT_GUARD=2
EXIT_CONFLICT=3
EXIT_BEHIND=10

MODE="prepare"
UPSTREAM_REF="upstream/main"
BASE="platform"
REPORT=""

usage() {
  cat >&2 <<'EOF'
Usage: upstream-sync.sh [--check | --continue | --abort]
                        [--upstream-ref upstream/main] [--base platform]
                        [--report PATH]
Modes: prepare (default, merge upstream/main into sync/upstream-YYYYMMDD),
       --check (read-only drift report), --continue, --abort.
EOF
}

die() { echo "ERROR: $*" >&2; exit "$EXIT_GUARD"; }
fail() { echo "ERROR: $*" >&2; exit "$EXIT_ERROR"; }

remote_repo() {
  # $1 = remote name, optional $2 = --push. Prints owner/repo (lowercased, no .git).
  local url
  url="$(git remote get-url ${2:+"$2"} "$1" 2>/dev/null)" || return 1
  sed -E 's#^(git@github\.com:|https://github\.com/|ssh://git@github\.com/|git://github\.com/)##; s#\.git$##' \
    <<< "$url" | tr '[:upper:]' '[:lower:]'
}

require_clean_tree() {
  if [[ -n "$(git status --porcelain --untracked-files=no)" ]]; then
    die "work tree has uncommitted tracked changes; commit or stash them first"
  fi
}

require_upstream() {
  if [[ "${UPSTREAM_SYNC_ALLOW_ANY_UPSTREAM:-0}" == "1" ]]; then
    return 0
  fi
  local repo
  repo="$(remote_repo upstream)" || die "no 'upstream' remote (see docs/upstream-sync.md)"
  if [[ "$repo" != "$UPSTREAM_REPO" ]]; then
    die "upstream remote is '$repo', expected '$UPSTREAM_REPO'"
  fi
}

require_origin() {
  if [[ "${UPSTREAM_SYNC_ALLOW_ANY_ORIGIN:-0}" == "1" ]]; then
    return 0
  fi
  local fetch push
  fetch="$(remote_repo origin)" || die "no 'origin' remote"
  push="$(remote_repo origin --push)" || die "origin has no push URL"
  if [[ "$fetch" != "$push" || "$fetch" != *"$FORK_SUFFIX" || "$fetch" == "aaif-goose/"* ]]; then
    die "origin ($fetch) is not the fork (…$FORK_SUFFIX)"
  fi
}

require_platform_sync() {
  # Local $BASE must match origin/$BASE (fetched first by the caller).
  local base="$1" local_tip remote_tip
  if ! git show-ref --verify --quiet "refs/heads/$base"; then
    die "local branch '$base' does not exist"
  fi
  if ! git show-ref --verify --quiet "refs/remotes/origin/$base"; then
    die "no 'origin/$base' ref; fetch origin first"
  fi
  local_tip="$(git rev-parse "refs/heads/$base")"
  remote_tip="$(git rev-parse "refs/remotes/origin/$base")"
  if [[ "$local_tip" != "$remote_tip" ]]; then
    die "local '$base' ($(git rev-parse --short "$local_tip")) differs from origin/$base ($(git rev-parse --short "$remote_tip"))"
  fi
}

sync_branch_name() {
  echo "sync/upstream-$(date +%Y%m%d)"
}

require_no_sync_branch() {
  local branch
  branch="$(sync_branch_name)"
  if git show-ref --verify --quiet "refs/heads/$branch"; then
    die "branch '$branch' already exists; run --continue or --abort, or use a fresh date"
  fi
}

list_count() {
  # $1 = newline-delimited list; prints the number of non-empty lines.
  printf '%s\n' "$1" | sed '/^$/d' | wc -l | tr -d '[:space:]'
}

run_check() {
  local upstream_remote upstream_branch
  upstream_remote="${UPSTREAM_REF%%/*}"
  upstream_branch="${UPSTREAM_REF#*/}"
  if [[ -z "$upstream_remote" || -z "$upstream_branch" || "$upstream_remote" == "$UPSTREAM_REF" ]]; then
    die "invalid --upstream-ref '$UPSTREAM_REF' (expected REMOTE/BRANCH)"
  fi

  git fetch --no-tags "$upstream_remote" "$upstream_branch" \
    || fail "fetch '$UPSTREAM_REF' failed"
  git fetch origin "$BASE" || fail "fetch 'origin $BASE' failed"
  require_platform_sync "$BASE"

  local upstream_sha platform_sha merge_base
  upstream_sha="$(git rev-parse "$UPSTREAM_REF")" || fail "cannot resolve '$UPSTREAM_REF'"
  platform_sha="$(git rev-parse "$BASE")" || fail "cannot resolve '$BASE'"
  if ! merge_base="$(git merge-base "$platform_sha" "$upstream_sha" 2>/dev/null)"; then
    fail "no merge base between '$BASE' and '$UPSTREAM_REF'"
  fi

  local behind ahead
  behind="$(git rev-list --count "$platform_sha..$upstream_sha")"
  ahead="$(git rev-list --count "$upstream_sha..$platform_sha")"

  local upstream_files platform_files shared_files
  upstream_files="$(git diff --name-only "$merge_base" "$upstream_sha")"
  platform_files="$(git diff --name-only "$merge_base" "$platform_sha")"
  shared_files="$(comm -12 \
    <(printf '%s\n' "$upstream_files" | sort) \
    <(printf '%s\n' "$platform_files" | sort))"

  echo "upstream: $UPSTREAM_REF @ $(git rev-parse --short "$upstream_sha")"
  echo "platform: $BASE @ $(git rev-parse --short "$platform_sha")"
  echo "merge base: $(git rev-parse --short "$merge_base")"
  echo "behind: $behind"
  echo "ahead: $ahead"
  echo
  echo "files upstream changed since merge base ($(list_count "$upstream_files")):"
  printf '%s\n' "$upstream_files" | sed '/^$/d' | sed 's/^/  /'
  echo
  echo "files platform changed since merge base ($(list_count "$platform_files")):"
  printf '%s\n' "$platform_files" | sed '/^$/d' | sed 's/^/  /'
  echo
  echo "files changed on both sides ($(list_count "$shared_files")):"
  printf '%s\n' "$shared_files" | sed '/^$/d' | sed 's/^/  /'

  if [[ "$behind" -eq 0 ]]; then
    echo
    echo "up to date"
    return "$EXIT_OK"
  fi
  echo
  echo "platform is $behind commit(s) behind upstream $UPSTREAM_REF"
  return "$EXIT_BEHIND"
}

short() { git rev-parse --short "$1"; }

report_path() {
  if [[ -n "$REPORT" ]]; then
    echo "$REPORT"
  else
    echo ".handoff/upstream-sync/sync-$(date +%Y%m%d).md"
  fi
}

state_file() { echo "$(report_path).state"; }

changed_files() {
  git diff --name-only "$1" "$2" | sed '/^$/d' | sort -u
}

shared_files() {
  local mb="$1" up="$2" pl="$3"
  comm -12 <(changed_files "$mb" "$up") <(changed_files "$mb" "$pl")
}

changed_vs_base() {
  { git diff --name-only "$BASE" HEAD 2>/dev/null; git diff --name-only "$BASE" 2>/dev/null; } \
    | sed '/^$/d' | sort -u
}

is_protected_path() {
  local p="$1" base_name
  case "$p" in
    .github/*|.claude/*|.githooks|.githooks/*|scripts/platform/*) return 0 ;;
  esac
  base_name="$(basename "$p")"
  [[ "$base_name" == "CODEOWNERS" ]] && return 0
  return 1
}

protected_paths() {
  local p
  for p in $(changed_vs_base); do
    if is_protected_path "$p"; then echo "$p"; fi
  done
}

conflict_line_counts() {
  awk '
    /^<<<<<<</ { hunks++; inhunk = 1 }
    inhunk { lines++ }
    /^>>>>>>>/ { inhunk = 0 }
    END { printf "%d %d\n", hunks + 0, lines + 0 }
  ' "$1"
}

classify_file() {
  local f="$1" mb="$2" up="$3" pl="$4"
  if grep -qxF "$f" <(changed_files "$mb" "$up") \
     && grep -qxF "$f" <(changed_files "$mb" "$pl"); then
    echo "shared"
  else
    echo "fork-owned"
  fi
}

resolve_kind() {
  local f="$1" up="$2" pl="$3" u p m
  u="$(git show "$up:$f" 2>/dev/null || true)"
  p="$(git show "$pl:$f" 2>/dev/null || true)"
  m="$(git show "HEAD:$f" 2>/dev/null || true)"
  if [[ "$m" == "$u" ]]; then echo "took upstream version"
  elif [[ "$m" == "$p" ]]; then echo "kept fork version"
  else echo "merged both versions"; fi
}

merge_message() {
  local up="$1" mb="$2"
  {
    echo "Merge upstream aaif-goose/goose main ($(short "$up")) into platform"
    echo
    echo "Upstream range:"
    git log --oneline "$mb..$up" | sed 's/^/- /'
  }
}

write_report() {
  local state="$1" mb="$2" up="$3" pl="$4"
  local rpt branch date_str shared prot cls f files line hunks lines sf
  rpt="$(report_path)"
  branch="$(sync_branch_name)"
  date_str="$(date +%Y-%m-%d)"
  shared="$(shared_files "$mb" "$up" "$pl")"

  mkdir -p "$(dirname "$rpt")"

  {
    echo "# Upstream sync report"
    echo
    echo "- Date: $date_str"
    echo "- Branch: $branch"
    echo "- Base: $BASE"
    echo "- Upstream ref: $UPSTREAM_REF"
    echo "- Merge base: $(short "$mb")"
    echo "- Upstream tip: $(short "$up")"
    echo "- Platform tip: $(short "$pl")"
    echo
    echo "## Status"
    case "$state" in
      clean) echo "clean merge" ;;
      conflict) echo "conflicts pending" ;;
      merged) echo "merged" ;;
    esac
    echo
    echo "## Upstream range merged"
    git log --oneline "$mb..$up" | sed 's/^/- /'
    echo
    echo "## Fork files touched by upstream"
    if [[ -z "$shared" ]]; then
      echo "none"
    else
      printf '%s\n' "$shared" | sed 's/^/- /'
    fi
    echo
    echo "## Conflicts"
    if [[ "$state" == "clean" ]]; then
      echo "none"
    elif [[ "$state" == "conflict" ]]; then
      files="$(git diff --name-only --diff-filter=U)"
      for f in $files; do
        cls="$(classify_file "$f" "$mb" "$up" "$pl")"
        read -r hunks lines < <(conflict_line_counts "$f")
        echo "- \`$f\` ($cls) — $hunks hunk(s), $lines line(s) — pending"
      done
    else
      sf="$(state_file)"
      if [[ -f "$sf" ]]; then
        while IFS= read -r line; do
          [[ "$line" == conflict=* ]] || continue
          f="${line#conflict=}"
          echo "- \`$f\` ($(classify_file "$f" "$mb" "$up" "$pl")) — resolved: $(resolve_kind "$f" "$up" "$pl")"
        done < "$sf"
      else
        echo "none"
      fi
    fi
    echo
    echo "## Verification"
    echo "Next: run the factory full gate against the baseline (\`run-change.sh --full\`)."
    echo "Do not merge until it passes with no new failures."
    echo
    echo "## Protected paths"
    prot="$(protected_paths)"
    if [[ -z "$prot" ]]; then
      echo "none"
    else
      printf '%s\n' "$prot" | sed 's/^/- /'
    fi
    echo
    echo "## Shipping route"
    if [[ -z "$prot" ]]; then
      echo "No protected paths changed; the ship-agent can ship this branch."
    else
      echo "Protected paths changed; ship with \`scripts/platform/ship.sh --watch\` from the architect's terminal."
    fi
  } > "$rpt"
}

run_prepare() {
  local upstream_remote upstream_branch branch start_branch
  upstream_remote="${UPSTREAM_REF%%/*}"
  upstream_branch="${UPSTREAM_REF#*/}"
  if [[ -z "$upstream_remote" || -z "$upstream_branch" || "$upstream_remote" == "$UPSTREAM_REF" ]]; then
    die "invalid --upstream-ref '$UPSTREAM_REF' (expected REMOTE/BRANCH)"
  fi

  branch="$(sync_branch_name)"

  git fetch --no-tags "$upstream_remote" "$upstream_branch" \
    || fail "fetch '$UPSTREAM_REF' failed"
  git fetch origin "$BASE" || fail "fetch 'origin $BASE' failed"
  require_platform_sync "$BASE"

  local upstream_sha platform_sha merge_base behind
  upstream_sha="$(git rev-parse "$UPSTREAM_REF")" || fail "cannot resolve '$UPSTREAM_REF'"
  platform_sha="$(git rev-parse "$BASE")" || fail "cannot resolve '$BASE'"
  if ! merge_base="$(git merge-base "$platform_sha" "$upstream_sha" 2>/dev/null)"; then
    fail "no merge base between '$BASE' and '$UPSTREAM_REF'"
  fi
  behind="$(git rev-list --count "$platform_sha..$upstream_sha")"

  if [[ "$behind" -eq 0 ]]; then
    echo "up to date: $BASE already contains $UPSTREAM_REF"
    return "$EXIT_OK"
  fi

  start_branch="$(git rev-parse --abbrev-ref HEAD)"
  git switch -c "$branch" "$BASE" || fail "cannot create branch '$branch' from '$BASE'"

  local sf
  sf="$(state_file)"
  mkdir -p "$(dirname "$sf")"
  echo "start=$start_branch" > "$sf"

  local msg merge_out f
  msg="$(merge_message "$upstream_sha" "$merge_base")"
  if ! merge_out="$(git -c rerere.enabled=true -c rerere.autoupdate=false \
       merge --no-ff -m "$msg" "$upstream_sha" 2>&1)"; then
    while IFS= read -r f; do
      [[ -n "$f" ]] && echo "conflict=$f" >> "$sf"
    done < <(git diff --name-only --diff-filter=U)
    write_report "conflict" "$merge_base" "$upstream_sha" "$platform_sha"
    echo "$merge_out" >&2
    echo "ERROR: merge conflict on branch '$branch'; see $(report_path)" >&2
    exit "$EXIT_CONFLICT"
  fi

  write_report "clean" "$merge_base" "$upstream_sha" "$platform_sha"
  echo "sync branch '$branch' created with merge commit $(short HEAD)"
  echo "report: $(report_path)"
  return "$EXIT_OK"
}

run_continue() {
  local sf upstream_sha platform_sha merge_base
  sf="$(state_file)"

  if ! git rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then
    die "no merge in progress (nothing to --continue)"
  fi
  if [[ -n "$(git ls-files -u)" ]]; then
    die "unmerged paths remain; resolve and 'git add' them first (git ls-files -u)"
  fi
  if ! git diff --check --quiet; then
    die "conflict markers or whitespace errors remain; resolve them first (git diff --check)"
  fi

  upstream_sha="$(git rev-parse MERGE_HEAD)"
  platform_sha="$(git rev-parse "$BASE")" || fail "cannot resolve '$BASE'"
  if ! merge_base="$(git merge-base HEAD "$upstream_sha" 2>/dev/null)"; then
    fail "no merge base"
  fi

  git commit --no-edit || fail "merge commit failed"

  write_report "merged" "$merge_base" "$upstream_sha" "$platform_sha"

  echo "merge commit created: $(short HEAD)"
  echo "report updated: $(report_path)"
  return "$EXIT_OK"
}

run_abort() {
  local sf branch start_branch current
  branch="$(sync_branch_name)"
  sf="$(state_file)"
  start_branch="$(sed -n 's/^start=//p' "$sf" 2>/dev/null | head -1)"
  [[ -z "$start_branch" ]] && start_branch="$BASE"

  if git rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then
    git merge --abort || fail "git merge --abort failed"
  fi

  current="$(git rev-parse --abbrev-ref HEAD)"
  if [[ "$current" == "$branch" ]]; then
    if git show-ref --verify --quiet "refs/heads/$start_branch"; then
      git switch "$start_branch" || fail "cannot switch back to '$start_branch'"
    else
      git switch --detach "$(git rev-parse "$BASE")" || fail "cannot detach to '$BASE'"
    fi
  fi

  if git show-ref --verify --quiet "refs/heads/$branch"; then
    git branch -D "$branch" || fail "cannot delete branch '$branch'"
  fi

  rm -f "$sf"
  echo "aborted; deleted branch '$branch'; now on $(git rev-parse --abbrev-ref HEAD)"
  return "$EXIT_OK"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --check) MODE="check"; shift ;;
    --continue) MODE="continue"; shift ;;
    --abort) MODE="abort"; shift ;;
    --upstream-ref) UPSTREAM_REF="$2"; shift 2 ;;
    --base) BASE="$2"; shift 2 ;;
    --report) REPORT="$2"; shift 2 ;;
    -h|--help) usage; exit "$EXIT_OK" ;;
    *) echo "unknown option: $1" >&2; usage; exit "$EXIT_GUARD" ;;
  esac
done

case "$MODE" in
  check)
    require_clean_tree
    require_upstream
    require_origin
    run_check
    exit "$?"
    ;;
  prepare)
    require_clean_tree
    require_upstream
    require_origin
    require_no_sync_branch
    run_prepare
    exit "$?"
    ;;
  continue)
    run_continue
    exit "$?"
    ;;
  abort)
    run_abort
    exit "$?"
    ;;
esac
