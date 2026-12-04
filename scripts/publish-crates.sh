#!/usr/bin/env bash
set -euo pipefail
version=$(cargo metadata --no-deps --format-version 1 | node -pe 'JSON.parse(require("fs").readFileSync(0,"utf8")).packages.find(p => p.name === "insum").version')
response=$(mktemp)
trap 'rm -f "$response"' EXIT
for crate in insum-core insum; do
  status=$(curl --silent --show-error --user-agent 'insum-release (https://github.com/inscriptum/insum)' --output "$response" --write-out '%{http_code}' "https://crates.io/api/v1/crates/$crate/$version")
  case "$status" in
    200)
      cargo package --locked -p "$crate"
      expected=$(node -p 'JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")).version.checksum' "$response")
      actual=$(sha256sum "target/package/$crate-$version.crate" | cut -d ' ' -f 1)
      if [ "$expected" != "$actual" ]; then echo "Existing $crate archive checksum differs" >&2; exit 1; fi
      printf '%s %s already published with matching checksum\n' "$crate" "$version" ;;
    404) cargo publish --locked -p "$crate" ;;
    *) printf 'crates.io returned %s for %s\n' "$status" "$crate" >&2; exit 1 ;;
  esac
  if [ "$crate" = insum-core ]; then
    for attempt in $(seq 1 60); do
      if cargo info "insum-core@$version" >/dev/null 2>&1; then break; fi
      if [ "$attempt" = 60 ]; then printf 'insum-core index propagation timed out\n' >&2; exit 1; fi
      sleep 5
    done
  fi
done
