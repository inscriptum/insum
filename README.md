# insum

CLI for reading and writing Inscriptum knowledge bases — `.um` containers and `.note` documents.

`insum` gives agents and scripts a machine-readable interface to Inscriptum documents:
a JSON Read API over ZIP containers and ProseMirror JSON, stable block IDs, migration,
and atomic block-level writes.

Command groups:

- **Read** — `ls`, `search`, `query`, `tree`, `block get`, `read`, `validate`, `schema`, `history`
- **Export** — `install render-kit [version]`, `export html <file.um> <new-directory>`
- **Write** — `migrate-ids` (shipped); `apply` (shipped — block-level
  writes by ID with a revision CAS; see [docs/insum-spec.md](docs/insum-spec.md),
  stage D)

## Installation

### Install via npm

Install insum globally with npm:

```sh
npm install -g insum
```

The package installs the CLI. Install the renderer separately before HTML export.

### Quick install

Use the installer for your platform:

```sh
# macOS / Linux
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/inscriptum/insum/releases/latest/download/insum-installer.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://github.com/inscriptum/insum/releases/latest/download/insum-installer.ps1 | iex
```

The installers download the CLI and verify the archive checksum.
They print the directory to add to `PATH`: `~/.insum/bin` on macOS and Linux,
or `%LOCALAPPDATA%\insum\bin` on Windows. Set `INSUM_INSTALL_DIR` to choose
another directory.

### Manual installation

Download the archive for your platform from [GitHub Releases](https://github.com/inscriptum/insum/releases),
extract it, and add its directory to `PATH`.

### Install via Cargo

```sh
cargo install insum
```

Cargo installs the CLI executable.

Prebuilt releases support macOS (arm64 and x64), Linux glibc (arm64 and x64),
and Windows x64. HTML export requires a compatible Node.js version; the
renderer kit's `MANIFEST.json` lists supported versions. Building from Cargo
requires Rust 1.89 or newer.

Release setup and recovery are documented in [docs/releasing.md](docs/releasing.md).

## Requirements

- HTML export needs a compatible Node.js and an installed renderer kit.
- `git` in PATH — only for `insum history` (it reads the git history of
  the target file); every other command works without git.

## HTML export

Install the pinned renderer once with `insum install render-kit` (or pass an
exact compatible version, for example `insum install render-kit 0.22.1`). The
command verifies the npm tarball and installs a local kit; no npm lifecycle
scripts or build are run. Existing renderer directories beside the executable
remain supported until a separate kit is installed.

Run `insum export html notebook.um site` to create a new directory containing
`index.html` and its assets. The destination must not exist. The JSON response
includes the validation report, its level and warnings, and renderer warnings.
The bundled schema can perform partial validation; warnings describe detected
issues and checks it could not perform. The renderer uses a pinned CDN with integrity checking for
Mermaid and retains readable source as a fallback. Node.js must satisfy the
version in the renderer kit's `MANIFEST.json`.

In the schema artifact's title-family rule, `noteProperty` is also a `block`,
so properties are accepted among the trailing blocks as well as before them.

Known newer page schema versions are rejected. Older documents are validated
and attempted, but migrations are not yet available in the kit; they may fail
validation or render differently. The response lists known older pages under
`legacy_pages_without_migration`.

## Status

See [CHANGELOG.md](CHANGELOG.md) for what already works and
[docs/insum-spec.md](docs/insum-spec.md) for the CLI behavior contract.

## Create a notebook

Use a current plugin-generated schema with a title profile, either from the
vault containing the destination or explicitly with `--schema`:

```sh
insum create journal.um --title 'Журнал 🌿' --props '{"description":"Рабочие заметки","status":"active"}' --dry-run
insum create journal.um --title 'Журнал 🌿' --props '{"description":"Рабочие заметки","status":"active"}'
insum read journal.um --format compact
insum props journal.um --get description
```

The optional `--props` JSON object sets arbitrary title-page property names
to string values. For example, `description`, `status` and `date` are ordinary
text properties; omit `--props` for no properties. The command creates one
title page and
assigns its page and block IDs. It refuses an existing destination; a dry run
creates no file. Add ordinary pages afterwards with `insum page add`. The JSON
response identifies the schema hash and source and reports its validation
capability; `partial` means validation does not prove complete editor parity.
The page uses the family version declared by the plugin profile. Older editor
versions or renderer kits may reject a newer page version; use a compatible kit.
The destination filesystem must support hard links for atomic no-overwrite
publication. Outside a vault, pass the plugin artifact via `--schema`.

## Renaming a page

Read the page to obtain its full `note_rev`, then run:

```sh
insum read notes.um --note "Old title" --format json
insum page rename notes.um --note "Old title" --title "New title" --base-note-rev sha256:FULL_REVISION
```

Add `--dry-run` to validate without writing. Renaming requires an ordinary
page with a plain text first title block; direct title edits through `apply`
are refused so that the manifest stays consistent.

## Writing: `migrate-ids` and the `features.block_ids` marker

The CLI reads `noteDoc`, `plainDoc`, and `titleDoc` document roots. When a
plugin schema provides document profiles, validation selects the profile for
the root type. `page add` creates plain pages using the plain profile; it also
accepts legacy `noteDoc` input for this purpose. Schema validation remains
subject to the artifact's reported capability and warnings.

`insum migrate-ids <file> [--note <id>]... [--dry-run]` assigns guaranteed
block IDs to a note's addressable blocks and stamps the
`features.block_ids` marker. `page add` and `create` also write the marker for the page each
creates. The marker is stamped after the IDs of that exact note have been verified and
fixed, together with the schema fingerprint they were verified under. The
migration runs transactionally — a sidecar lock, revision rechecks inside
the lock, validation of the result before an atomic replace — and `--dry-run`
never touches the file. The response budget respects `UM_MAX_OUTPUT_BYTES`;
an oversized report is explicitly marked incomplete (`complete: false`,
`truncated: true`) — the write itself always covers every selected note.

Before the marker, IDs in a note are **not guaranteed** (an older editor
version can drop them on save): reading a block by ID still works whenever
the ID is present (`insum block get --id`, with a warning on unmarked
notes), but the marker is what will vouch for IDs in the write API.

Rollback and one-shot semantics:

- The migration is **one-shot**: a rerun on a migrated note is a no-op
  (`written: false`); there is no `--unmark` flag and no built-in undo.
- Rollback is the user's git: restore the file from history
  (`git checkout <commit> -- <file>` for a `.um`/`.note` inside a
  repository). `insum` never rewrites history itself.
- Removing the marker afterwards means hand-editing the manifest descriptor
  (`.um`) or the envelope (`.note`) — possible, but not recommended: the
  marker records a verification, and stripping it by hand leaves the IDs
  unverified again (the same caveat applies to an old plugin version
  resaving the note, which can drop IDs while the marker remains — re-run
  `migrate-ids` to re-verify).

## License

Dual-licensed under `MIT OR Apache-2.0` — see [LICENSE-MIT](LICENSE-MIT) and
[LICENSE-APACHE](LICENSE-APACHE).

The previous contents of this repository (a lerna monorepo of UI components and
configs) are archived, with full history, in the [`archive/ui-configs`](https://github.com/inscriptum/insum/tree/archive/ui-configs)
branch under Apache-2.0.

### Local development install

Run `make install` to build and install the current CLI in release mode. It requires Rust and make; install the renderer separately with `insum install render-kit` when needed. Set `INSUM_INSTALL_DIR` to choose the installation directory (default `~/.insum/bin`). For bash, zsh and fish, the installer updates your shell configuration for new sessions; follow its instruction for the current terminal. For other shells, add the directory to `PATH` as instructed.

Use `make release` (or `make release VERSION=minor` / `VERSION=major`) to prepare a local release; see [releasing](docs/releasing.md).
