#!/usr/bin/env bash
set -euo pipefail
if [ "$#" -ne 1 ]; then echo 'Usage: build-renderer-kit.sh OUTPUT_DIRECTORY' >&2; exit 2; fi
out=$(mkdir -p "$1" && cd "$1" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
repo=inscriptum/obsidian-plugin
if [ -n "${INSUM_RENDERER_RELEASE:-}" ]; then
  release=$(gh api "repos/$repo/releases/tags/$INSUM_RENDERER_RELEASE")
else
  release=$(gh api "repos/$repo/releases/latest")
fi
tag=$(printf '%s' "$release" | node -pe 'JSON.parse(require("fs").readFileSync(0,"utf8")).tag_name')
case "$tag" in ''|*[!A-Za-z0-9._-]*) echo 'Invalid release tag' >&2; exit 1;; esac
revision=$(gh api "repos/$repo/commits/$tag" --jq .sha)
if [ -n "${INSUM_RENDERER_REVISION:-}" ] && [ "$revision" != "$INSUM_RENDERER_REVISION" ]; then
  echo 'Renderer release revision changed during this build' >&2; exit 1
fi
unset GH_TOKEN GITHUB_TOKEN
case "$revision" in *[!a-f0-9]*|'') echo 'Invalid commit SHA' >&2; exit 1;; esac
[ "${#revision}" -eq 40 ] || { echo 'Invalid commit SHA length' >&2; exit 1; }
git init -q "$work/source"
git -C "$work/source" remote add origin "https://github.com/$repo.git"
git -C "$work/source" fetch -q --depth 1 origin "refs/tags/$tag"
actual=$(git -C "$work/source" rev-parse 'FETCH_HEAD^{commit}')
[ "$actual" = "$revision" ] || { echo 'Release tag does not match API commit' >&2; exit 1; }
git -C "$work/source" -c core.autocrlf=false checkout -q --detach "$actual"
# Node on Windows cannot directly spawn npm.cmd. Patch only the temporary
# build driver's process invocation; the renderer sources remain unchanged.
if [ "${RUNNER_OS:-}" = Windows ]; then
  # Git for Windows supplies GNU tar, which otherwise treats C: as a remote host.
  export TAR_OPTIONS="${TAR_OPTIONS:+$TAR_OPTIONS }--force-local"
  node - "$work/source/scripts/build-export-node-kit.mjs" <<'NODE'
const fs = require('fs');
const file = process.argv[2];
const source = fs.readFileSync(file, 'utf8');
const needle = /(    encoding: "utf8",)(\r?\n)(  \}\);)/;
if (!needle.test(source)) throw new Error('Unsupported renderer build driver');
fs.writeFileSync(file, source.replace(needle, '$1$2    shell: process.platform === "win32" && command === "npm",$2$3'));
NODE
fi
(cd "$work/source" && npm ci --ignore-scripts && node scripts/build-export-node-kit.mjs)
set -- "$work"/source/dist/inscriptum-export-node-kit-*.tar.gz
[ "$#" -eq 1 ] && [ -f "$1" ] || { echo 'Expected one renderer kit archive' >&2; exit 1; }
kit_archive=$1
sha256=$(node -e 'const fs=require("fs"),c=require("crypto");console.log(c.createHash("sha256").update(fs.readFileSync(process.argv[1])).digest("hex"))' "$kit_archive")
mkdir -p "$work/extracted"
tar -xzf "$kit_archive" -C "$work/extracted"
kit="$work/extracted/export-node-kit"
[ -f "$kit/MANIFEST.json" ] && [ -f "$kit/entry.mjs" ] || { echo 'Kit archive layout is unsupported' >&2; exit 1; }
(cd "$kit" && npm ci --omit=dev --ignore-scripts && node -e 'import("./entry.mjs")')
node - "$kit" "$tag" "$actual" "$sha256" <<'NODE'
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const [dir, release, revision, sha256] = process.argv.slice(2);
const manifest = JSON.parse(fs.readFileSync(path.join(dir, 'MANIFEST.json')));
if (manifest.sourceRevision !== revision || manifest.kitVersion !== release.replace(/^v/, '') || manifest.schema?.plugin_version !== manifest.kitVersion) throw new Error('Kit provenance does not match release');
if (!manifest.supportedPageSchemaVersions || !Object.keys(manifest.supportedPageSchemaVersions).length) throw new Error('Missing supported page schema versions');
for (const [name, expected] of Object.entries(manifest.checksums)) {
  if (path.basename(name) !== name) throw new Error('Invalid manifest path');
  const actual = 'sha256:' + crypto.createHash('sha256').update(fs.readFileSync(path.join(dir, name))).digest('hex');
  if (actual !== expected) throw new Error(`Kit checksum mismatch: ${name}`);
}
fs.writeFileSync(path.join(dir, 'INSUM-BUILD.json'), JSON.stringify({release, revision, archiveSha256: sha256, supportedPageSchemaVersions: manifest.supportedPageSchemaVersions}, null, 2) + '\n');
NODE
node "$(dirname "$0")/verify-renderer.mjs" "$kit"
rm -rf "$out/renderer"
mv "$kit" "$out/renderer"
printf 'Renderer %s at %s (%s)\n' "$tag" "$actual" "$sha256"
