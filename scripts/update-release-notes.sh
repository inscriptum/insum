#!/usr/bin/env bash
set -euo pipefail
if [ "$#" -ne 2 ]; then echo 'Usage: update-release-notes.sh TAG ARTIFACT_DIRECTORY' >&2; exit 2; fi
tag=$1
artifacts=$2
root=$(cd "$(dirname "$0")/.." && pwd)
test -s "$artifacts/insum-installer.sh"
test -s "$artifacts/insum-installer.ps1"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
gh release view "$tag" --json body --jq .body > "$work/current"
node "$root/scripts/release-notes.mjs" "$tag" < "$work/current" > "$work/updated"
if ! cmp -s "$work/current" "$work/updated"; then
  gh release edit "$tag" --notes-file "$work/updated"
fi
