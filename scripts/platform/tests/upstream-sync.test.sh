#!/usr/bin/env bash
# shellcheck shell=bash
# Tests for scripts/platform/upstream-sync.sh. Builds throwaway fixture repos
# (fake upstream, fork and clone) under mktemp -d with local-path remotes, so
# there is no network access and no push is ever involved. Run with:
#   bash scripts/platform/tests/upstream-sync.test.sh
#
# The fixtures use local paths, which the real-repo guards reject. Tests opt
# into the script's documented test-only hooks (UPSTREAM_SYNC_ALLOW_ANY_UPSTREAM
# and UPSTREAM_SYNC_ALLOW_ANY_ORIGIN) to accept them; those hooks are only set
# here, never by the script's default code path in real use.
set -euo pipefail

SCRIPT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/upstream-sync.sh"
[[ -f "$SCRIPT" ]] || { echo "missing $SCRIPT" >&2; exit 1; }

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/upstream-sync.test.XXXXXX")"
cleanup() { rm -rf "$TMP_ROOT"; }
trap cleanup EXIT

ROOT=""
UPSTREAM=""
FORK=""
CLONE=""
OUTPUT=""
STATUS=0
REFS_UPSTREAM=""
REFS_FORK=""

PASS=0
FAIL=0

# --- test harness -----------------------------------------------------------

ok() { PASS=$((PASS + 1)); }

bad() {
  FAIL=$((FAIL + 1))
  printf 'FAIL: %s\n' "$*" >&2
}

assert_eq() {
  local got="$1" want="$2" msg="$3"
  if [[ "$got" == "$want" ]]; then
    ok
  else
    bad "$msg (got '$got', want '$want')"
  fi
}

assert_contains() {
  local haystack="$1" needle="$2" msg="$3"
  if [[ "$haystack" == *"$needle"* ]]; then
    ok
  else
    bad "$msg (missing: $needle)"
  fi
}

assert_no_sync_branch() {
  local dir="$1" found
  found="$(git -C "$dir" branch --list 'sync/upstream-*')"
  if [[ -z "$found" ]]; then
    ok
  else
    bad "unexpected sync branch in $dir: $found"
  fi
}

platform_head() { git -C "$CLONE" rev-parse refs/heads/platform; }

# Snapshot the fixture remotes' refs so tests can prove nothing was pushed.
capture_refs() {
  REFS_UPSTREAM="$(git -C "$UPSTREAM" for-each-ref --format='%(refname) %(objectname)')"
  REFS_FORK="$(git -C "$FORK" for-each-ref --format='%(refname) %(objectname)')"
}

assert_no_push() {
  local now_u now_f
  now_u="$(git -C "$UPSTREAM" for-each-ref --format='%(refname) %(objectname)')"
  now_f="$(git -C "$FORK" for-each-ref --format='%(refname) %(objectname)')"
  if [[ "$now_u" == "$REFS_UPSTREAM" && "$now_f" == "$REFS_FORK" ]]; then
    ok
  else
    bad "a push happened: remote refs changed"
  fi
}

# Run the script in $CLONE with the fixture hooks set (accept any upstream/origin).
run_hooked() {
  set +e
  OUTPUT="$(cd "$CLONE" && UPSTREAM_SYNC_ALLOW_ANY_UPSTREAM=1 UPSTREAM_SYNC_ALLOW_ANY_ORIGIN=1 \
    bash "$SCRIPT" "$@" 2>&1)"
  STATUS=$?
  set -e
}

# Run the script in $CLONE with the real guards active (fixture URLs are rejected).
run_guarded() {
  set +e
  OUTPUT="$(cd "$CLONE" && env -u UPSTREAM_SYNC_ALLOW_ANY_UPSTREAM -u UPSTREAM_SYNC_ALLOW_ANY_ORIGIN \
    bash "$SCRIPT" "$@" 2>&1)"
  STATUS=$?
  set -e
}

# --- fixture builder --------------------------------------------------------

git_init() {
  git init -q -b "$2" "$1"
  git -C "$1" config user.name "upstream-sync-test"
  git -C "$1" config user.email "upstream-sync-test@example.com"
  git -C "$1" config commit.gpgsign false
  git -C "$1" config tag.gpgsign false
}

write_file() {
  local repo="$1" path="$2" content="$3"
  mkdir -p "$repo/$(dirname "$path")"
  printf '%s\n' "$content" > "$repo/$path"
}

commit_all() {
  git -C "$1" add -A
  git -C "$1" commit -qm "$2"
}

# Fork cut from upstream at a merge base, then both sides advance: upstream
# gains a commit (editing shared.txt and adding a workflow file), platform
# gains a commit (editing shared.txt and adding a fork-only file).
setup_behind() {
  ROOT="$(mktemp -d "$TMP_ROOT/behind.XXXXXX")"
  UPSTREAM="$ROOT/upstream"
  FORK="$ROOT/fork"
  CLONE="$ROOT/clone"

  git_init "$UPSTREAM" main
  write_file "$UPSTREAM" README.md 'readme'
  write_file "$UPSTREAM" shared.txt $'v1\nline2\n'
  write_file "$UPSTREAM" crates/goose/src/agents/services.rs 'service-v1'
  commit_all "$UPSTREAM" 'base'

  git clone -q "$UPSTREAM" "$FORK"
  git -C "$FORK" checkout -qb platform
  write_file "$FORK" shared.txt $'v1\nfork-line2\n'
  write_file "$FORK" fork-only.txt 'fork'
  commit_all "$FORK" 'fork: change shared + add fork-only'

  git clone -q -b platform "$FORK" "$CLONE"
  git -C "$CLONE" remote add upstream "$UPSTREAM"

  write_file "$UPSTREAM" shared.txt $'upstream-line1\nline2\n'
  write_file "$UPSTREAM" .github/workflows/ci.yml 'name: ci'
  commit_all "$UPSTREAM" 'upstream: change shared + add workflow'

  capture_refs
}

# Fork cut from upstream with no upstream advance beyond the merge base.
setup_uptodate() {
  ROOT="$(mktemp -d "$TMP_ROOT/uptodate.XXXXXX")"
  UPSTREAM="$ROOT/upstream"
  FORK="$ROOT/fork"
  CLONE="$ROOT/clone"

  git_init "$UPSTREAM" main
  write_file "$UPSTREAM" README.md 'readme'
  commit_all "$UPSTREAM" 'base'

  git clone -q "$UPSTREAM" "$FORK"
  git -C "$FORK" checkout -qb platform
  write_file "$FORK" fork-only.txt 'fork'
  commit_all "$FORK" 'fork: add fork-only file'

  git clone -q -b platform "$FORK" "$CLONE"
  git -C "$CLONE" remote add upstream "$UPSTREAM"

  capture_refs
}

# Fork cut from upstream; upstream then advances with files the fork does not
# touch (a new workflow under .github/ plus an upstream-only file), so the
# merge is clean.
setup_clean_merge() {
  ROOT="$(mktemp -d "$TMP_ROOT/clean.XXXXXX")"
  UPSTREAM="$ROOT/upstream"
  FORK="$ROOT/fork"
  CLONE="$ROOT/clone"

  git_init "$UPSTREAM" main
  write_file "$UPSTREAM" README.md 'readme'
  write_file "$UPSTREAM" shared.txt $'v1\nline2\n'
  commit_all "$UPSTREAM" 'base'

  git clone -q "$UPSTREAM" "$FORK"
  git -C "$FORK" checkout -qb platform
  write_file "$FORK" fork-only.txt 'fork'
  commit_all "$FORK" 'fork: add fork-only'

  git clone -q -b platform "$FORK" "$CLONE"
  git -C "$CLONE" remote add upstream "$UPSTREAM"

  write_file "$UPSTREAM" .github/workflows/ci.yml 'name: ci'
  write_file "$UPSTREAM" upstream-only.txt 'upstream'
  commit_all "$UPSTREAM" 'upstream: add workflow + upstream-only'

  capture_refs
}

# Fork and upstream both edit the same line of shared.txt, so the merge
# conflicts in a file both sides changed.
setup_conflict() {
  ROOT="$(mktemp -d "$TMP_ROOT/conflict.XXXXXX")"
  UPSTREAM="$ROOT/upstream"
  FORK="$ROOT/fork"
  CLONE="$ROOT/clone"

  git_init "$UPSTREAM" main
  write_file "$UPSTREAM" README.md 'readme'
  write_file "$UPSTREAM" shared.txt 'v1'
  commit_all "$UPSTREAM" 'base'

  git clone -q "$UPSTREAM" "$FORK"
  git -C "$FORK" checkout -qb platform
  write_file "$FORK" shared.txt 'fork-v1'
  commit_all "$FORK" 'fork: change shared'

  git clone -q -b platform "$FORK" "$CLONE"
  git -C "$CLONE" remote add upstream "$UPSTREAM"

  write_file "$UPSTREAM" shared.txt 'upstream-v1'
  commit_all "$UPSTREAM" 'upstream: change shared'

  capture_refs
}

# --- tests ------------------------------------------------------------------

test_check_behind() {
  setup_behind
  local before
  before="$(platform_head)"

  run_hooked --check

  assert_eq "$STATUS" 10 "behind: exit code"
  assert_contains "$OUTPUT" "behind: 1" "behind count"
  assert_contains "$OUTPUT" "ahead: 1" "ahead count"
  assert_contains "$OUTPUT" "files changed on both sides (1):" "shared count"
  assert_contains "$OUTPUT" "  shared.txt" "shared file listed"
  assert_eq "$(platform_head)" "$before" "platform unchanged"
  assert_no_sync_branch "$CLONE"
  assert_no_push
}

test_check_uptodate() {
  setup_uptodate
  local before
  before="$(platform_head)"

  run_hooked --check

  assert_eq "$STATUS" 0 "up to date: exit code"
  assert_contains "$OUTPUT" "behind: 0" "behind count"
  assert_contains "$OUTPUT" "up to date" "up to date message"
  assert_eq "$(platform_head)" "$before" "platform unchanged"
  assert_no_sync_branch "$CLONE"
  assert_no_push
}

test_guard_dirty_tree() {
  setup_behind
  printf 'dirty\n' >> "$CLONE/README.md"

  run_hooked --check

  assert_eq "$STATUS" 2 "dirty tree: exit code"
  assert_contains "$OUTPUT" "uncommitted tracked changes" "dirty tree message"
  assert_no_sync_branch "$CLONE"
  assert_no_push
}

test_guard_wrong_upstream() {
  setup_behind

  run_guarded --check

  assert_eq "$STATUS" 2 "wrong upstream: exit code"
  assert_contains "$OUTPUT" "expected 'aaif-goose/goose'" "wrong upstream message"
  assert_no_sync_branch "$CLONE"
  assert_no_push
}

test_guard_existing_sync_branch() {
  setup_uptodate
  local branch count
  branch="sync/upstream-$(date +%Y%m%d)"
  git -C "$CLONE" branch "$branch"

  run_hooked

  assert_eq "$STATUS" 2 "existing sync branch: exit code"
  assert_contains "$OUTPUT" "already exists" "existing branch message"
  count="$(git -C "$CLONE" branch --list 'sync/upstream-*' | wc -l | tr -d '[:space:]')"
  assert_eq "$count" 1 "no new sync branch created"
  assert_no_push
}

test_prepare_clean_merge() {
  setup_clean_merge
  local before platform_sha upstream_sha branch head p1 p2 report
  before="$(platform_head)"
  platform_sha="$(git -C "$CLONE" rev-parse refs/heads/platform)"
  upstream_sha="$(git -C "$UPSTREAM" rev-parse refs/heads/main)"
  branch="sync/upstream-$(date +%Y%m%d)"

  run_hooked --report "$CLONE/report.md"

  assert_eq "$STATUS" 0 "clean merge: exit code"
  head="$(git -C "$CLONE" rev-parse "refs/heads/$branch")"
  p1="$(git -C "$CLONE" rev-parse "$head^1")"
  p2="$(git -C "$CLONE" rev-parse "$head^2")"
  assert_eq "$p1" "$platform_sha" "merge first parent = platform tip"
  assert_eq "$p2" "$upstream_sha" "merge second parent = upstream tip"
  assert_eq "$(platform_head)" "$before" "platform unchanged"
  report="$(cat "$CLONE/report.md")"
  assert_contains "$report" "clean merge" "report status"
  assert_contains "$report" "scripts/platform/ship.sh" "protected path -> ship.sh route"
  assert_no_push
}

test_prepare_conflict() {
  setup_conflict
  local before platform_sha branch head report
  before="$(platform_head)"
  platform_sha="$(git -C "$CLONE" rev-parse refs/heads/platform)"
  branch="sync/upstream-$(date +%Y%m%d)"

  run_hooked --report "$CLONE/report.md"

  assert_eq "$STATUS" 3 "conflict: exit code"
  head="$(git -C "$CLONE" rev-parse "refs/heads/$branch")"
  assert_eq "$head" "$platform_sha" "conflict: branch HEAD still platform tip (no merge commit)"
  report="$(cat "$CLONE/report.md")"
  assert_contains "$report" "shared.txt" "conflicted file listed"
  assert_contains "$report" "shared" "conflict classified as shared"
  assert_contains "$report" "pending" "conflict marked pending"
  assert_eq "$(platform_head)" "$before" "platform unchanged"
  assert_no_push
}

test_continue_refuses_then_commits() {
  setup_conflict
  local branch head upstream_sha report
  branch="sync/upstream-$(date +%Y%m%d)"
  upstream_sha="$(git -C "$UPSTREAM" rev-parse refs/heads/main)"

  run_hooked --report "$CLONE/report.md"
  assert_eq "$STATUS" 3 "continue setup: conflict exit"

  run_hooked --continue --report "$CLONE/report.md"
  assert_eq "$STATUS" 2 "continue refuses while unresolved"
  assert_contains "$OUTPUT" "resolve" "continue refusal message"

  printf 'resolved\n' > "$CLONE/shared.txt"
  git -C "$CLONE" add shared.txt

  run_hooked --continue --report "$CLONE/report.md"
  assert_eq "$STATUS" 0 "continue after resolve: exit code"
  head="$(git -C "$CLONE" rev-parse "refs/heads/$branch")"
  assert_eq "$(git -C "$CLONE" rev-parse "$head^2")" "$upstream_sha" "continue: merge second parent = upstream"
  report="$(cat "$CLONE/report.md")"
  assert_contains "$report" "merged" "report updated to merged"
  assert_contains "$report" "resolved" "conflict marked resolved"
  assert_no_push
}

test_abort() {
  setup_conflict
  local branch
  branch="sync/upstream-$(date +%Y%m%d)"

  run_hooked --report "$CLONE/report.md"
  assert_eq "$STATUS" 3 "abort setup: conflict exit"

  run_hooked --abort --report "$CLONE/report.md"

  assert_eq "$STATUS" 0 "abort: exit code"
  assert_eq "$(git -C "$CLONE" branch --list "$branch")" "" "abort: sync branch deleted"
  assert_eq "$(git -C "$CLONE" rev-parse --abbrev-ref HEAD)" "platform" "abort: back on platform"
  assert_no_push
}

# --- runner -----------------------------------------------------------------

test_check_behind
test_check_uptodate
test_guard_dirty_tree
test_guard_wrong_upstream
test_guard_existing_sync_branch
test_prepare_clean_merge
test_prepare_conflict
test_continue_refuses_then_commits
test_abort

echo
echo "pass: $PASS  fail: $FAIL"
if [[ "$FAIL" -gt 0 ]]; then
  exit 1
fi
