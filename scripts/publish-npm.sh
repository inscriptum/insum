#!/usr/bin/env bash
set -euo pipefail
package=$1
# npm treats a bare relative path with a slash as a GitHub shorthand.
case "$package" in
  /*|./*|../*) ;;
  *) package="./$package" ;;
esac
version=$(tar -xOzf "$package" package/package.json | node -pe 'JSON.parse(require("fs").readFileSync(0, "utf8")).version')
response=$(mktemp)
trap 'rm -f "$response"' EXIT
status=$(curl --silent --show-error --output "$response" --write-out '%{http_code}' "https://registry.npmjs.org/insum/$version")
case "$status" in
  404) npm publish --access public "$package" ;;
  200)
    expected=$(node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).dist.integrity' "$response")
    actual=$(node -p '"sha512-" + require("crypto").createHash("sha512").update(require("fs").readFileSync(process.argv[1])).digest("base64")' "$package")
    if [ "$expected" != "$actual" ]; then echo 'Existing npm package integrity differs' >&2; exit 1; fi
    echo "insum@$version already published with matching integrity" ;;
  *) echo "npm registry returned HTTP $status" >&2; exit 1 ;;
esac
