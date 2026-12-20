#!/bin/bash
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

assert_not_contains() {
  local haystack="$1" needle="$2" msg="$3"
  if [[ "$haystack" != *"$needle"* ]]; then
    ok
  else
    bad "$msg (unexpected: $needle)"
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
    /bin/bash "$SCRIPT" "$@" 2>&1)"
  STATUS=$?
  set -e
}

# Run the script in $CLONE with the real guards active (fixture URLs are rejected).
run_guarded() {
  set +e
  OUTPUT="$(cd "$CLONE" && env -u UPSTREAM_SYNC_ALLOW_ANY_UPSTREAM -u UPSTREAM_SYNC_ALLOW_ANY_ORIGIN \
    /bin/bash "$SCRIPT" "$@" 2>&1)"
  STATUS=$?
  set -e
}

# Run the script in $CLONE with the fixture hooks plus a fixed date for the
# branch name (simulates prepare/continue/abort spanning midnight).
run_hooked_date() {
  local date="$1"
  shift
  set +e
  OUTPUT="$(cd "$CLONE" && UPSTREAM_SYNC_ALLOW_ANY_UPSTREAM=1 UPSTREAM_SYNC_ALLOW_ANY_ORIGIN=1 \
    UPSTREAM_SYNC_DATE="$date" /bin/bash "$SCRIPT" "$@" 2>&1)"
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
  # File-protocol remotes are local paths; allow them explicitly (design D-E).
  git -C "$1" config protocol.file.allow always
}

git_clone() {
  # $1 source, $2 dest, optional $3 = branch name. Sets protocol.file.allow per
  # command and in the clone so the script's own local-path fetches are allowed.
  local src="$1" dst="$2" branch="${3:-}"
  if [[ -n "$branch" ]]; then
    git -c protocol.file.allow=always clone -q -b "$branch" "$src" "$dst"
  else
    git -c protocol.file.allow=always clone -q "$src" "$dst"
  fi
  git -C "$dst" config protocol.file.allow always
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

  git_clone "$UPSTREAM" "$FORK"
  git -C "$FORK" checkout -qb platform
  write_file "$FORK" shared.txt $'v1\nfork-line2\n'
  write_file "$FORK" fork-only.txt 'fork'
  commit_all "$FORK" 'fork: change shared + add fork-only'

  git_clone "$FORK" "$CLONE" platform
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

  git_clone "$UPSTREAM" "$FORK"
  git -C "$FORK" checkout -qb platform
  write_file "$FORK" fork-only.txt 'fork'
  commit_all "$FORK" 'fork: add fork-only file'

  git_clone "$FORK" "$CLONE" platform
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

  git_clone "$UPSTREAM" "$FORK"
  git -C "$FORK" checkout -qb platform
  write_file "$FORK" fork-only.txt 'fork'
  commit_all "$FORK" 'fork: add fork-only'

  git_clone "$FORK" "$CLONE" platform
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

  git_clone "$UPSTREAM" "$FORK"
  git -C "$FORK" checkout -qb platform
  write_file "$FORK" shared.txt 'fork-v1'
  commit_all "$FORK" 'fork: change shared'

  git_clone "$FORK" "$CLONE" platform
  git -C "$CLONE" remote add upstream "$UPSTREAM"

  write_file "$UPSTREAM" shared.txt 'upstream-v1'
  commit_all "$UPSTREAM" 'upstream: change shared'

  capture_refs
}

# Upstream adds a protected path and a non-protected path, both with spaces in
# their names, on top of an untouched fork: a clean merge that exercises
# NUL-safe path handling and fail-closed protected-path detection.
setup_space_paths() {
  ROOT="$(mktemp -d "$TMP_ROOT/space.XXXXXX")"
  UPSTREAM="$ROOT/upstream"
  FORK="$ROOT/fork"
  CLONE="$ROOT/clone"

  git_init "$UPSTREAM" main
  write_file "$UPSTREAM" README.md 'readme'
  commit_all "$UPSTREAM" 'base'

  git_clone "$UPSTREAM" "$FORK"
  git -C "$FORK" checkout -qb platform
  write_file "$FORK" fork-only.txt 'fork'
  commit_all "$FORK" 'fork: add fork-only'

  git_clone "$FORK" "$CLONE" platform
  git -C "$CLONE" remote add upstream "$UPSTREAM"

  write_file "$UPSTREAM" ".github/work flows/a b.yml" 'name: ci'
  write_file "$UPSTREAM" "upstream note.txt" 'note'
  commit_all "$UPSTREAM" 'upstream: add space paths'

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

# 7.3 upstream and platform change disjoint files: check reports an empty
# shared list and exits 10 without tripping `set -u` on the empty array.
test_check_no_shared_files() {
  setup_clean_merge

  run_hooked --check

  assert_eq "$STATUS" 10 "no shared files: check behind"
  assert_contains "$OUTPUT" "files changed on both sides (0):" "no shared files reported"
  assert_not_contains "$OUTPUT" "unbound variable" "no unbound variable error"
  assert_no_push
}

# 7.3 the shared-file list is non-empty when both sides changed the same file.
test_check_shared_files() {
  setup_behind

  run_hooked --check

  assert_eq "$STATUS" 10 "shared files: check behind"
  assert_contains "$OUTPUT" "files changed on both sides (1):" "one shared file reported"
  assert_contains "$OUTPUT" "  shared.txt" "shared file listed"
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

# 6.1 --continue must refuse unless the current branch is the recorded sync
# branch; never commit on platform/main or any other branch.
test_continue_refuses_wrong_branch() {
  setup_conflict
  local branch before
  branch="sync/upstream-$(date +%Y%m%d)"

  run_hooked --report "$CLONE/report.md"
  assert_eq "$STATUS" 3 "wrong-branch setup: conflict exit"

  printf 'resolved\n' > "$CLONE/shared.txt"
  git -C "$CLONE" add shared.txt

  # Simulate being on another branch while a merge is still in progress: git
  # blocks a normal checkout during a merge, so repoint HEAD to 'platform'
  # while MERGE_HEAD stays behind (exactly the state --continue must refuse).
  git -C "$CLONE" symbolic-ref HEAD refs/heads/platform
  before="$(platform_head)"

  run_hooked --continue --report "$CLONE/report.md"

  assert_eq "$STATUS" 2 "wrong branch: refused"
  assert_contains "$OUTPUT" "sync branch" "wrong branch message"
  assert_eq "$(git -C "$CLONE" rev-parse HEAD)" "$before" "no commit on platform"
  assert_no_push
}

# 6.2 --continue must detect conflict markers that are already staged.
test_continue_refuses_staged_markers() {
  setup_conflict
  local branch before
  branch="sync/upstream-$(date +%Y%m%d)"

  run_hooked --report "$CLONE/report.md"
  assert_eq "$STATUS" 3 "staged-markers setup: conflict exit"
  before="$(git -C "$CLONE" rev-parse "refs/heads/$branch")"

  # "Resolve" by staging content that still contains conflict markers.
  printf '<<<<<<< ours\nkeep fork\n=======\nupstream\n>>>>>>> theirs\n' > "$CLONE/shared.txt"
  git -C "$CLONE" add shared.txt

  run_hooked --continue --report "$CLONE/report.md"

  assert_eq "$STATUS" 2 "staged markers: refused"
  assert_contains "$OUTPUT" "shared.txt" "staged marker file listed"
  assert_eq "$(git -C "$CLONE" rev-parse "refs/heads/$branch")" "$before" "no merge commit created"
  assert_no_push
}

# 6.3 continue/abort must read only the fixed state file, not today's date.
test_continue_date_independent() {
  setup_conflict
  local branch upstream_sha report
  branch="sync/upstream-20261219"
  upstream_sha="$(git -C "$UPSTREAM" rev-parse refs/heads/main)"

  run_hooked_date 20261219 --report "$CLONE/report.md"
  assert_eq "$STATUS" 3 "date test: conflict exit"
  assert_eq "$(git -C "$CLONE" rev-parse "refs/heads/$branch")" "$(platform_head)" "branch uses override date"

  printf 'resolved\n' > "$CLONE/shared.txt"
  git -C "$CLONE" add shared.txt

  # Continue on a different date and a different --report; both must be ignored
  # in favour of the state file's recorded values.
  run_hooked_date 20261220 --continue --report "$CLONE/report-ignored.md"

  assert_eq "$STATUS" 0 "date test: continue exit"
  assert_eq "$(git -C "$CLONE" rev-parse "$(git -C "$CLONE" rev-parse "refs/heads/$branch")^2")" "$upstream_sha" "continue: merge second parent = upstream"
  report="$(cat "$CLONE/report.md")"
  assert_contains "$report" "merged" "report updated at recorded path"
  assert_contains "$report" "shared.txt" "report keeps conflict list"
  assert_eq "$(test -f "$CLONE/report-ignored.md" && echo yes || echo no)" "no" "ignored --report not created"
  assert_no_push
}

test_abort_date_independent() {
  setup_conflict
  local branch
  branch="sync/upstream-20261219"

  run_hooked_date 20261219 --report "$CLONE/report.md"
  assert_eq "$STATUS" 3 "abort date test: conflict exit"

  run_hooked_date 20261220 --abort --report "$CLONE/report-ignored.md"

  assert_eq "$STATUS" 0 "abort date test: exit"
  assert_eq "$(git -C "$CLONE" branch --list "$branch")" "" "abort: recorded branch deleted"
  assert_eq "$(git -C "$CLONE" rev-parse --abbrev-ref HEAD)" "platform" "abort: back on recorded start branch"
  assert_no_push
}

# 6.4 origin guard accepts only jestebanvelasquez/goose_platform (GitHub URLs).
test_guard_wrong_origin() {
  setup_behind
  # Make upstream look correct (GitHub) so the upstream guard passes without
  # the hook; the guard fails before any fetch, so these URLs are never hit.
  git -C "$CLONE" remote set-url upstream "https://github.com/aaif-goose/goose.git"

  git -C "$CLONE" remote set-url origin "https://github.com/other/goose_platform.git"
  run_guarded --check
  assert_eq "$STATUS" 2 "wrong owner: exit 2"
  assert_contains "$OUTPUT" "not the fork" "wrong owner message"
  assert_no_sync_branch "$CLONE"

  git -C "$CLONE" remote set-url origin "/tmp/x/goose_platform"
  run_guarded --check
  assert_eq "$STATUS" 2 "local path origin: exit 2"
  assert_contains "$OUTPUT" "not the fork" "local path origin message"
  assert_no_sync_branch "$CLONE"
  assert_no_push
}

# 6.5 a failing merge without conflicts is an error (1), not a conflict (3).
test_merge_failure_not_conflict() {
  setup_clean_merge
  # An untracked file that upstream also adds makes the merge fail before it
  # starts, with no unmerged paths.
  write_file "$CLONE" .github/workflows/ci.yml 'local-untracked'

  run_hooked --report "$CLONE/report.md"

  assert_eq "$STATUS" 1 "merge failure: exit 1 (not 3)"
  assert_contains "$OUTPUT" "without conflicts" "merge failure message"
  assert_no_push
}

# 6.6 NUL-safe path lists: spaces in protected and non-protected paths.
test_space_paths() {
  setup_space_paths

  run_hooked --check
  assert_eq "$STATUS" 10 "space paths: check behind"
  assert_contains "$OUTPUT" ".github/work flows/a b.yml" "protected space path listed intact (check)"
  assert_contains "$OUTPUT" "upstream note.txt" "non-protected space path listed intact (check)"

  run_hooked --report "$CLONE/report.md"
  assert_eq "$STATUS" 0 "space paths: clean merge"
  local report
  report="$(cat "$CLONE/report.md")"
  assert_contains "$report" ".github/work flows/a b.yml" "protected space path in report"
  assert_contains "$report" "ship.sh" "shipping route = architect terminal"
  assert_not_contains "$report" "upstream note.txt" "non-protected space path not flagged"
  assert_no_push
}

# 6.7 fixtures set protocol.file.allow explicitly; options without a value
# exit 2 with a usage message.
test_protocol_file_allow() {
  setup_behind
  assert_eq "$(git -C "$CLONE" config protocol.file.allow)" "always" "clone sets protocol.file.allow"
  assert_eq "$(git -C "$FORK" config protocol.file.allow)" "always" "fork sets protocol.file.allow"
  assert_eq "$(git -C "$UPSTREAM" config protocol.file.allow)" "always" "upstream sets protocol.file.allow"
  assert_no_push
}

test_options_require_value() {
  setup_behind

  run_hooked --check --report
  assert_eq "$STATUS" 2 "--report without value: exit 2"
  assert_contains "$OUTPUT" "requires a value" "--report message"

  run_hooked --check --base
  assert_eq "$STATUS" 2 "--base without value: exit 2"
  assert_contains "$OUTPUT" "requires a value" "--base message"

  run_hooked --check --upstream-ref
  assert_eq "$STATUS" 2 "--upstream-ref without value: exit 2"
  assert_contains "$OUTPUT" "requires a value" "--upstream-ref message"
  assert_no_push
}

# --- runner -----------------------------------------------------------------

test_check_behind
test_check_uptodate
test_check_no_shared_files
test_check_shared_files
test_guard_dirty_tree
test_guard_wrong_upstream
test_guard_existing_sync_branch
test_prepare_clean_merge
test_prepare_conflict
test_continue_refuses_then_commits
test_abort
test_continue_refuses_wrong_branch
test_continue_refuses_staged_markers
test_continue_date_independent
test_abort_date_independent
test_guard_wrong_origin
test_merge_failure_not_conflict
test_space_paths
test_protocol_file_allow
test_options_require_value

echo
echo "pass: $PASS  fail: $FAIL"
if [[ "$FAIL" -gt 0 ]]; then
  exit 1
fi
