# Renderer kit

CI resolves the latest non-prerelease GitHub release of
`inscriptum/obsidian-plugin`, resolves its tag to a commit via the GitHub API,
fetches that exact tag, and refuses a mismatch. The kit build uses the
plugin's lockfile and its end-to-end verification; it fails if the release,
its source or verification is unavailable. Run locally with Node 24.19 or
another version supported by the plugin, Git, GitHub CLI and npm:

```sh
scripts/build-renderer-kit.sh target/distribution
```

`target/distribution/renderer` contains the kit and installed runtime
modules; its `INSUM-BUILD.json` records the release, commit, archive SHA-256
and supported page schema versions. The plugin's `MANIFEST.json` records
file checksums, dependencies and licenses. No plugin installation or npm is
needed on the target machine, but a compatible Node.js is needed to run the
renderer. CI uploads the directory beside the platform binary.

The kit size depends on the release and installed dependencies; measure it
with `du -sh target/distribution/renderer` for each build. The plugin's own
README and manifest describe the exact Node range, licenses and dependencies.

On 2026-12-04, plugin 0.20.0 at `4bf9002458e0bcc62cc7e7a5e6bb381466a7b958`
produced a 34 MiB installed kit on macOS. `npm audit --omit=dev` reported two
advisories affecting DOMPurify 3.4.17's `SAFE_FOR_TEMPLATES` mode; the plugin
renderer calls DOMPurify without that mode. This observation is not a security
audit. The dependency is pinned by the plugin release; update it in the plugin
and release a new version rather than silently substituting a different kit.

The tag-triggered cargo-dist workflow resolves one release and commit in the
plan job and rebuilds the same kit for each platform and global packaging job.
The resulting release archives and npm package contain `renderer/` beside the
binary. The npm installer verifies the archive checksum before extraction.
`cargo install insum` installs only the binary: to use the renderer with that
installation, obtain the matching release archive and place its `renderer/`
directory next to the installed binary before using renderer-dependent commands.
