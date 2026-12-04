# Preparing a release

The first release is 0.1.0. Configure `CRATES_TOKEN` (with rights to publish
both `insum-core` and `insum`) and `NPM_TOKEN` (with rights to publish
`insum`) as repository Actions secrets. The built-in `GITHUB_TOKEN` needs
contents write permission. Never store credentials in the repository.

The workflow needs Node 24.19.0 and builds the renderer from one resolved
plugin release in the plan and platform jobs. For local cargo-dist commands,
run `scripts/build-renderer-kit.sh target/distribution` first.

Confirm ownership and availability of both names in the registries. Update
workspace version, changelog and lockfile, run CI, then push a matching version
tag only after the release has been approved. The release workflow builds five
targets, uploads GitHub release assets, publishes `insum-core` before `insum`,
waits for crates.io indexing, and publishes the npm tarball. The generated npm
package embeds SHA-256 values computed from the built archives; the installer
checks them before extraction. It needs Node.js and the platform archive tools
used by cargo-dist.

The global build also generates `insum-installer.sh` (macOS and Linux) and
`insum-installer.ps1` (Windows x64), binding each script to the hashes of this
release's platform archives. Both install the binary and renderer together;
the scripts and their checksums are included in the GitHub Release. The CI
matrix tests installation, updates, rejected checksums and the installed
renderer on each supported operating system.

Rerun a failed workflow on the same tag after resolving the error. Existing
GitHub release assets must match the rebuilt files; a mismatch fails rather
than replacing released content. A published npm version is accepted only when
its registry integrity matches the local package. Cargo versions already in
crates.io are skipped only when their archive checksum matches; a mismatch fails.
Verify registry ownership and release provenance before
retrying. Different, nondeterministic rebuilds may require a new version.

Locally run `cargo test --workspace --all-features`, `cargo package -p
insum-core --allow-dirty`, `cargo publish -p insum-core --dry-run`, and
`cargo publish -p insum --dry-run`, and `python3 -m unittest discover -s scripts/tests`. The CLI publish dry-run needs
the matching `insum-core` version to have reached the crates.io index. Inspect
`cargo package --list` for each crate and the release assets before tagging.
