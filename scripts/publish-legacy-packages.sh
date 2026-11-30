#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage:
  scripts/publish-legacy-packages.sh crates [--publish]
  scripts/publish-legacy-packages.sh pypi WHEEL_DIR [--publish]

Without --publish, run checks only. Use existing Cargo or Twine credentials.
EOF
}

die() { printf 'Error: %s\n' "$*" >&2; exit 1; }

case "${1:-}" in
    -h|--help) usage; exit 0 ;;
    crates|pypi) registry=$1; shift ;;
    *) usage >&2; exit 2 ;;
esac

if [[ "$registry" == pypi ]]; then
    [[ $# -gt 0 && -d "$1" ]] || die 'Provide a directory containing the verified wheels.'
    wheel_dir=$(cd -- "$1" && pwd -P)
    shift
fi

publish=false
if [[ ${1:-} == --publish ]]; then
    publish=true
    shift
fi
[[ $# -eq 0 ]] || die "Unexpected argument: $1"

cd -- "$(dirname -- "$0")/.."

if [[ "$registry" == crates ]]; then
    [[ -z $(git status --porcelain) ]] || die 'Use a clean retirement checkout.'
    release_script=crates/goose-sdk/scripts/gdk-release.py
    crates=$(python3 "$release_script" crates)
    while IFS= read -r crate; do
        grep -qx 'version = "0.1.0-alpha.15"' "crates/$crate/Cargo.toml" || die "Unexpected version for $crate."
    done <<< "$crates"
    python3 "$release_script" check-config
    cargo metadata --locked --no-deps --format-version 1 >/dev/null
    dry_run=true
    if [[ "$publish" == true ]]; then
        dry_run=false
    fi
    exec just --justfile crates/goose-sdk/justfile crates-publish "$dry_run"
fi

shopt -s nullglob
wheels=("$wheel_dir"/*.whl)
[[ ${#wheels[@]} -gt 0 ]] || die 'No wheel files found.'
mac_arm=false mac_intel=false linux=false windows=false
for wheel in "${wheels[@]}"; do
    name=${wheel##*/}
    [[ "$name" == goose_sdk-0.1.0a15-py3-none-*.whl ]] || die "Unexpected wheel: $name"
    case "$name" in
        *-macosx_*_universal2.whl) mac_arm=true; mac_intel=true ;;
        *-macosx_*_arm64.whl) mac_arm=true ;;
        *-macosx_*_x86_64.whl) mac_intel=true ;;
        *-manylinux_2_28_x86_64.whl) linux=true ;;
        *-win_amd64.whl) windows=true ;;
        *) die "Unexpected platform tag: $name" ;;
    esac
done

[[ "$mac_arm" == true && "$mac_intel" == true && "$linux" == true && "$windows" == true ]] ||
    die 'Wheels must cover macOS arm64 and x86_64, manylinux_2_28 x86_64, and Windows x86_64.'

twine check --strict "${wheels[@]}"
if [[ "$publish" == true ]]; then
    exec twine upload --repository-url https://upload.pypi.org/legacy/ "${wheels[@]}"
fi
