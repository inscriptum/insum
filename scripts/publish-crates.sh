#!/usr/bin/env bash
set -euo pipefail
version=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; d=json.load(sys.stdin); print(next(p["version"] for p in d["packages"] if p["name"] == "insum"))')
response=$(mktemp)
trap 'rm -f "$response"' EXIT
for crate in insum-core insum; do
  status=$(curl --silent --show-error --user-agent 'insum-release (https://github.com/inscriptum/insum)' --output "$response" --write-out '%{http_code}' "https://crates.io/api/v1/crates/$crate/$version")
  case "$status" in
    200)
      cargo package --locked -p "$crate"
      expected=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"]["checksum"])' "$response")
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
