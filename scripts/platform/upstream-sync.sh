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
#   UPSTREAM_SYNC_DATE=YYYYMMDD         override the date used in the sync branch
#                                       name only; the report/state are read from
#                                       the fixed state file
set -euo pipefail

UPSTREAM_REPO="aaif-goose/goose"
FORK_REPO="jestebanvelasquez/goose_platform"
STATE_PATH=".handoff/upstream-sync/state"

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

github_owner_repo() {
  # $1 = remote URL. Prints owner/repo (lowercased, no .git) for a GitHub
  # https/ssh URL; returns 1 for anything else (including local paths).
  local url="$1" path
  case "$url" in
    https://github.com/*|ssh://git@github.com/*|ssh://github.com/*|git://github.com/*)
      path="${url#*github.com/}" ;;
    git@github.com:*)
      path="${url#git@github.com:}" ;;
    *) return 1 ;;
  esac
  path="${path%/}"
  path="${path%.git}"
  case "$path" in
    */*) ;;
    *) return 1 ;;
  esac
  case "$path" in
    */*/*) return 1 ;;
  esac
  printf '%s\n' "$path" | tr '[:upper:]' '[:lower:]'
}

remote_repo() {
  # $1 = remote name, optional $2 = --push. Prints owner/repo (lowercased, no
  # .git) for a GitHub URL; prints the URL unchanged otherwise.
  local url repo
  if [[ "${2:-}" == "--push" ]]; then
    url="$(git remote get-url --push "$1" 2>/dev/null)" || return 1
  else
    url="$(git remote get-url "$1" 2>/dev/null)" || return 1
  fi
  if repo="$(github_owner_repo "$url")"; then
    echo "$repo"
  else
    echo "$url"
  fi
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
  if [[ "$fetch" != "$FORK_REPO" || "$push" != "$FORK_REPO" ]]; then
    die "origin ($fetch / $push) is not the fork '$FORK_REPO'"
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

sync_date() {
  echo "${UPSTREAM_SYNC_DATE:-$(date +%Y%m%d)}"
}

sync_branch_name() {
  echo "sync/upstream-$(sync_date)"
}

require_no_sync_branch() {
  local branch
  branch="$(sync_branch_name)"
  if git show-ref --verify --quiet "refs/heads/$branch"; then
    die "branch '$branch' already exists; run --continue or --abort, or use a fresh date"
  fi
}

# --- path helpers (NUL-delimited; never word-split) -------------------------

changed_files_nul() {
  git -c core.quotePath=false diff --name-only -z "$1" "$2"
}

in_list_nul() {
  # $1 = file of NUL-terminated entries, $2 = entry. Returns 0 if present.
  local file="$1" needle="$2" e
  while IFS= read -r -d '' e; do
    [[ "$e" == "$needle" ]] && return 0
  done < "$file"
  return 1
}

shared_files_nul() {
  # $1 merge base, $2 upstream, $3 platform. Prints NUL-delimited shared paths.
  # Pure-bash intersection (no associative arrays or `sort -z`/`comm -z`) so it
  # runs on the macOS system bash 3.2.
  local mb="$1" up="$2" pl="$3" pl_tmp up_tmp f
  pl_tmp="$(mktemp "${TMPDIR:-/tmp}/upstream-sync.pl.XXXXXX")" || return 1
  up_tmp="$(mktemp "${TMPDIR:-/tmp}/upstream-sync.up.XXXXXX")" || {
    rm -f "$pl_tmp"; return 1
  }
  if ! changed_files_nul "$mb" "$pl" > "$pl_tmp"; then
    rm -f "$pl_tmp" "$up_tmp"; return 1
  fi
  if ! changed_files_nul "$mb" "$up" > "$up_tmp"; then
    rm -f "$pl_tmp" "$up_tmp"; return 1
  fi
  while IFS= read -r -d '' f; do
    [[ -n "$f" ]] || continue
    if in_list_nul "$pl_tmp" "$f"; then
      printf '%s\0' "$f"
    fi
  done < "$up_tmp"
  rm -f "$pl_tmp" "$up_tmp"
  return 0
}

changed_vs_base() {
  # NUL-delimited files changed between $BASE and HEAD, plus the index/worktree.
  # Returns non-zero if either diff fails so callers can fail closed.
  local r1 r2
  git -c core.quotePath=false diff --name-only -z "$BASE" HEAD
  r1=$?
  git -c core.quotePath=false diff --name-only -z "$BASE"
  r2=$?
  if [[ "$r1" -ne 0 || "$r2" -ne 0 ]]; then
    return 1
  fi
  return 0
}

dedupe_nul() {
  # Deduplicate a NUL-delimited list read on stdin, preserving order.
  local tmp p
  tmp="$(mktemp "${TMPDIR:-/tmp}/upstream-sync.dedup.XXXXXX")" || return 1
  while IFS= read -r -d '' p; do
    [[ -n "$p" ]] || continue
    if in_list_nul "$tmp" "$p"; then
      continue
    fi
    printf '%s\0' "$p" >> "$tmp"
    printf '%s\0' "$p"
  done
  rm -f "$tmp"
  return 0
}

is_protected_path() {
  # Fail closed: anything we cannot parse as a normal path is protected.
  local p="$1" base_name
  [[ -n "$p" ]] || return 0
  [[ "$p" == '"'* ]] && return 0
  [[ "$p" == *$'\n'* ]] && return 0
  case "$p" in
    .github/*|.claude/*|.githooks|.githooks/*|scripts/platform/*) return 0 ;;
  esac
  base_name="$(basename "$p")"
  [[ "$base_name" == "CODEOWNERS" ]] && return 0
  return 1
}

protected_paths() {
  local p
  changed_vs_base | dedupe_nul | while IFS= read -r -d '' p; do
    if is_protected_path "$p"; then
      printf '%s\0' "$p"
    fi
  done
}

print_indented() { local e; for e in "$@"; do printf '%s\n' "  $e"; done; }
print_dash() { local e; for e in "$@"; do printf '%s\n' "- $e"; done; }

is_changed_between() {
  # $1 from, $2 to, $3 path. Returns 0 if the path differs between the commits.
  if git diff --quiet "$1" "$2" -- "$3" 2>/dev/null; then
    return 1
  fi
  return 0
}

classify_file() {
  local f="$1" mb="$2" up="$3" pl="$4"
  if is_changed_between "$mb" "$up" "$f" && is_changed_between "$mb" "$pl" "$f"; then
    echo "shared"
  else
    echo "fork-owned"
  fi
}

# --- state file -------------------------------------------------------------

write_state() {
  # $1 branch, $2 start branch, $3 report path, $4 upstream sha
  mkdir -p "$(dirname "$STATE_PATH")"
  {
    printf 'branch=%s\n' "$1"
    printf 'start=%s\n' "$2"
    printf 'report=%s\n' "$3"
    printf 'upstream=%s\n' "$4"
  } > "$STATE_PATH"
}

state_get() {
  # $1 = key (branch|start|report|upstream). Prints value; returns 1 if absent.
  local key="$1" line
  [[ -f "$STATE_PATH" ]] || return 1
  while IFS= read -r line; do
    [[ "$line" == "$key="* ]] || continue
    printf '%s\n' "${line#"$key="}"
    return 0
  done < "$STATE_PATH"
  return 1
}

# --- reports and merge helpers ----------------------------------------------

conflict_line_counts() {
  awk '
    /^<<<<<<</ { hunks++; inhunk = 1 }
    inhunk { lines++ }
    /^>>>>>>>/ { inhunk = 0 }
    END { printf "%d %d\n", hunks + 0, lines + 0 }
  ' "$1"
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

has_marker() {
  # $1 = path. Returns 0 if its STAGED content has conflict markers.
  grep -qE '^(<<<<<<< |=======$|>>>>>>> )' < <(git show ":$1" 2>/dev/null)
}

staged_marker_files() {
  # Prints (newline-delimited, deduped) staged files that still hold markers.
  local f line
  {
    if [[ -f "$STATE_PATH" ]]; then
      while IFS= read -r line; do
        [[ "$line" == conflict=* ]] || continue
        printf '%s\0' "${line#conflict=}"
      done < "$STATE_PATH"
    fi
    git -c core.quotePath=false diff --cached --name-only -z
  } | while IFS= read -r -d '' f; do
    [[ -n "$f" ]] || continue
    if has_marker "$f"; then
      printf '%s\n' "$f"
    fi
  done | sort -u
}

short() { git rev-parse --short "$1"; }

report_path() {
  if [[ -n "$REPORT" ]]; then
    echo "$REPORT"
  else
    echo ".handoff/upstream-sync/sync-$(sync_date).md"
  fi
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
  local state="$1" mb="$2" up="$3" pl="$4" rpt="$5"
  local date_str branch f cls hunks lines line
  local shared_tmp protected_tmp protected_failed
  local -a shared_list protected_list

  date_str="$(date +%Y-%m-%d)"
  branch="$(state_get branch || sync_branch_name)"

  shared_list=()
  protected_list=()
  protected_failed=0

  shared_tmp="$(mktemp "${TMPDIR:-/tmp}/upstream-sync.shared.XXXXXX")" || fail "mktemp failed"
  protected_tmp="$(mktemp "${TMPDIR:-/tmp}/upstream-sync.prot.XXXXXX")" || {
    rm -f "$shared_tmp"; fail "mktemp failed"
  }

  if ! shared_files_nul "$mb" "$up" "$pl" > "$shared_tmp"; then
    rm -f "$shared_tmp" "$protected_tmp"
    fail "failed to compute files changed on both sides"
  fi

  # Protected-path detection must fail closed: if any helper in the pipeline
  # fails, treat the branch as protected and say so instead of missing a path.
  if ! protected_paths > "$protected_tmp"; then
    protected_failed=1
    echo "ERROR: protected-path detection failed; treating the sync branch as protected" >&2
  fi

  while IFS= read -r -d '' f; do shared_list+=("$f"); done < "$shared_tmp"
  while IFS= read -r -d '' f; do protected_list+=("$f"); done < "$protected_tmp"
  rm -f "$shared_tmp" "$protected_tmp"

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
    if [[ ${#shared_list[@]} -eq 0 ]]; then
      echo "none"
    else
      print_dash ${shared_list[@]+"${shared_list[@]}"}
    fi
    echo
    echo "## Conflicts"
    case "$state" in
      clean)
        echo "none" ;;
      conflict)
        while IFS= read -r -d '' f; do
          cls="$(classify_file "$f" "$mb" "$up" "$pl")"
          read -r hunks lines < <(conflict_line_counts "$f")
          echo "- \`$f\` ($cls) — $hunks hunk(s), $lines line(s) — pending"
        done < <(git -c core.quotePath=false diff --name-only --diff-filter=U -z) ;;
      merged)
        if [[ -f "$STATE_PATH" ]]; then
          while IFS= read -r line; do
            [[ "$line" == conflict=* ]] || continue
            f="${line#conflict=}"
            echo "- \`$f\` ($(classify_file "$f" "$mb" "$up" "$pl")) — resolved: $(resolve_kind "$f" "$up" "$pl")"
          done < "$STATE_PATH"
        else
          echo "none"
        fi ;;
    esac
    echo
    echo "## Verification"
    echo "Next: run the factory full gate against the baseline (\`run-change.sh --full\`)."
    echo "Do not merge until it passes with no new failures."
    echo
    echo "## Protected paths"
    if [[ ${#protected_list[@]} -eq 0 ]]; then
      echo "none"
    else
      print_dash ${protected_list[@]+"${protected_list[@]}"}
    fi
    echo
    echo "## Shipping route"
    if [[ "$protected_failed" -eq 1 || ${#protected_list[@]} -gt 0 ]]; then
      echo "Protected paths changed; ship with \`scripts/platform/ship.sh --watch\` from the architect's terminal."
    else
      echo "No protected paths changed; the ship-agent can ship this branch."
    fi
  } > "$rpt"
}

# --- modes ------------------------------------------------------------------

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

  local -a up_files pl_files sh_files
  local f
  up_files=()
  while IFS= read -r -d '' f; do up_files+=("$f"); done < <(changed_files_nul "$merge_base" "$upstream_sha")
  pl_files=()
  while IFS= read -r -d '' f; do pl_files+=("$f"); done < <(changed_files_nul "$merge_base" "$platform_sha")
  sh_files=()
  while IFS= read -r -d '' f; do sh_files+=("$f"); done < <(shared_files_nul "$merge_base" "$upstream_sha" "$platform_sha")

  echo "upstream: $UPSTREAM_REF @ $(git rev-parse --short "$upstream_sha")"
  echo "platform: $BASE @ $(git rev-parse --short "$platform_sha")"
  echo "merge base: $(git rev-parse --short "$merge_base")"
  echo "behind: $behind"
  echo "ahead: $ahead"
  echo
  echo "files upstream changed since merge base (${#up_files[@]}):"
  print_indented ${up_files[@]+"${up_files[@]}"}
  echo
  echo "files platform changed since merge base (${#pl_files[@]}):"
  print_indented ${pl_files[@]+"${pl_files[@]}"}
  echo
  echo "files changed on both sides (${#sh_files[@]}):"
  print_indented ${sh_files[@]+"${sh_files[@]}"}

  if [[ "$behind" -eq 0 ]]; then
    echo
    echo "up to date"
    return "$EXIT_OK"
  fi
  echo
  echo "platform is $behind commit(s) behind upstream $UPSTREAM_REF"
  return "$EXIT_BEHIND"
}

run_prepare() {
  local upstream_remote upstream_branch branch start_branch rpt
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
  rpt="$(report_path)"
  git switch -c "$branch" "$BASE" || fail "cannot create branch '$branch' from '$BASE'"

  write_state "$branch" "$start_branch" "$rpt" "$upstream_sha"

  local msg merge_out f
  msg="$(merge_message "$upstream_sha" "$merge_base")"
  if ! merge_out="$(git -c rerere.enabled=true -c rerere.autoupdate=false \
       merge --no-ff -m "$msg" "$upstream_sha" 2>&1)"; then
    if [[ -n "$(git ls-files -u)" ]]; then
      while IFS= read -r -d '' f; do
        if [[ -n "$f" ]]; then
          printf 'conflict=%s\n' "$f" >> "$STATE_PATH"
        fi
      done < <(git -c core.quotePath=false diff --name-only --diff-filter=U -z)
      write_report "conflict" "$merge_base" "$upstream_sha" "$platform_sha" "$rpt"
      echo "$merge_out" >&2
      echo "ERROR: merge conflict on branch '$branch'; see $rpt" >&2
      exit "$EXIT_CONFLICT"
    fi
    if git rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then
      git merge --abort >/dev/null 2>&1 || true
    fi
    echo "$merge_out" >&2
    fail "merge failed without conflicts"
  fi

  write_report "clean" "$merge_base" "$upstream_sha" "$platform_sha" "$rpt"
  echo "sync branch '$branch' created with merge commit $(short HEAD)"
  echo "report: $rpt"
  return "$EXIT_OK"
}

run_continue() {
  local branch rpt current markers
  branch="$(state_get branch)" || die "no sync state; run prepare first"
  rpt="$(state_get report)" || die "sync state is missing 'report'"

  if ! git rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then
    die "no merge in progress (nothing to --continue)"
  fi

  current="$(git rev-parse --abbrev-ref HEAD)"
  if [[ "$current" != "$branch" ]]; then
    die "current branch is '$current', expected sync branch '$branch'"
  fi

  if [[ -n "$(git ls-files -u)" ]]; then
    die "unmerged paths remain; resolve and 'git add' them first (git ls-files -u)"
  fi

  markers="$(staged_marker_files)"
  if [[ -n "$markers" ]]; then
    echo "ERROR: conflict markers remain in staged files:" >&2
    printf '%s\n' "$markers" | sed 's/^/  /' >&2
    exit "$EXIT_GUARD"
  fi

  if ! git diff --check --quiet; then
    die "conflict markers or whitespace errors remain; resolve them first (git diff --check)"
  fi

  local upstream_sha platform_sha merge_base
  upstream_sha="$(git rev-parse MERGE_HEAD)"
  platform_sha="$(git rev-parse "$BASE")" || fail "cannot resolve '$BASE'"
  if ! merge_base="$(git merge-base HEAD "$upstream_sha" 2>/dev/null)"; then
    fail "no merge base"
  fi

  git commit --no-edit || fail "merge commit failed"

  write_report "merged" "$merge_base" "$upstream_sha" "$platform_sha" "$rpt"

  echo "merge commit created: $(short HEAD)"
  echo "report updated: $rpt"
  return "$EXIT_OK"
}

run_abort() {
  local branch start_branch current
  branch="$(state_get branch)" || die "no sync state; run prepare first"
  start_branch="$(state_get start)" || die "sync state is missing 'start'"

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

  rm -f "$STATE_PATH"
  echo "aborted; deleted branch '$branch'; now on $(git rev-parse --abbrev-ref HEAD)"
  return "$EXIT_OK"
}

# --- argument parsing -------------------------------------------------------

while [[ $# -gt 0 ]]; do
  case "$1" in
    --check) MODE="check"; shift ;;
    --continue) MODE="continue"; shift ;;
    --abort) MODE="abort"; shift ;;
    --upstream-ref|--base|--report)
      if [[ $# -lt 2 ]]; then
        echo "option '$1' requires a value" >&2
        usage
        exit "$EXIT_GUARD"
      fi
      case "$1" in
        --upstream-ref) UPSTREAM_REF="$2" ;;
        --base) BASE="$2" ;;
        --report) REPORT="$2" ;;
      esac
      shift 2
      ;;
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
