# shellcheck shell=bash
# Shared guards for setup-once.sh and ship.sh.

fork_repo() {
  local url
  url="$(git remote get-url ${2:+"$2"} "$1" 2>/dev/null)" || return 1
  sed -E 's#(git@github\.com:|https://github\.com/)##; s#\.git$##' <<< "$url" | tr '[:upper:]' '[:lower:]'
}

require_fork_origin() {
  local fetch push
  fetch="$(fork_repo origin)"
  push="$(fork_repo origin --push)"
  if [[ "$fetch" != "$push" || "$fetch" != */goose_platform || "$fetch" == aaif-goose/* ]]; then
    echo "ERROR: origin (fetch=$fetch push=$push) no es el fork goose_platform." >&2
    exit 1
  fi
  export REPO="$fetch"
}

require_human() {
  if [[ -n "${CLAUDECODE:-}" ]]; then
    echo "ERROR: push reservado al operador humano (gobernanza)." >&2
    exit 1
  fi
}
