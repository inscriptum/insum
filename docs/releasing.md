# Releasing

Start from a clean working tree with unreleased changelog entries. Install Rust (including rustfmt and clippy), Node.js, Git, make, tar and xz. Run `make release` for a patch release, or `make release VERSION=minor` / `VERSION=major`. This updates workspace and dependency versions, Cargo.lock and the changelog, runs checks, and creates a local commit and annotated version tag. A failed check leaves changes for inspection; no push or publication occurs.

Review the result, then explicitly push it:

```sh
git push origin HEAD --follow-tags
```

The workflow builds platform archives and installers, creates a GitHub Release,
and publishes the packages. It adds commands for the custom shell and PowerShell
installers to the cargo-dist release notes after the installers are uploaded.
Check the workflow result before announcing the release.

If publication fails, fix the cause and rerun the workflow for the same tag.
Existing artifacts and registry packages must match the rebuilt content; if a
rebuild differs, use a new version instead of replacing published content.
