# Changelog

All notable changes to the `insum` CLI are documented in this file.
Format — Keep a Changelog; versioning — SemVer.

## [Unreleased]

### Added

- Release installers for macOS, Linux and Windows x64 install the CLI and its
  renderer together and verify platform archive checksums.
- `insum export html` creates a site for current `.um` documents with the
  bundled Node renderer and reports validation and renderer warnings. Legacy
  page migrations remain a separate renderer-kit task.
- CI builds a verified Node renderer kit from the latest plugin release and
  stages it with the CLI, recording its source revision and checksums.
- Prepared Cargo and npm packaging and a tag-triggered release workflow for
  five macOS, Linux and Windows targets, with npm archive checksum validation.

### Fixed

- Bound HTML export asset and renderer response sizes, reject malformed asset
  registries, and handle non-UTF-8 output paths. Harden release tag handling
  and support the renderer build driver's npm invocation on Windows.
- CLI output handles a closed stdout pipe without panicking (exit 141 on Unix,
  the standard write-error exit on Windows); closed stderr pipes also fail
  cleanly, and other stdout write failures remain errors. `--schema` is now
  advertised only by commands that accept it.

- `insum search -F` now indexes visible inline text marked as code (for
  example, shell variables and assignments), while retaining the containing
  block and note attribution for paragraphs, table cells, and code blocks.

- `insum read --format annotated` no longer repeats the base list marker for a table cell whose content begins with a list; nested list markers remain visible. Cells beginning with paragraphs and ordinary tables keep their existing output.

- `insum migrate-ids --note` now uses the shared note selector: an exact ULID
  or exact title resolves consistently with read commands, ambiguous titles
  report candidate IDs, and only selected verified pages receive the
  `features.block_ids` marker. Duplicate note IDs no longer cause a distinct
  title-selected page to be skipped; filters deduplicate by payload path.

- `insum tree` now exposes top-level `truncated`, `complete`, `skipped` and
  `next_cursor` fields when its output budget defers notes. Pages contain only
  whole notes; the actual compact or pretty response bytes, including newline,
  are budgeted, and a first note that cannot fit returns `LIMIT_EXCEEDED`.

- Added `FILE_NOT_FOUND` (exit 3) for initially absent `.um` and `.note`
  inputs. `READ_TORN` remains for containers that disappear after being
  found, or whose contents are empty or truncated.

- `insum validate` now reports the runtime schema path even when that
  artifact cannot be loaded, warns on manifest entries with missing payloads
  as `MANIFEST_DANGLING_REF`, and documents the per-file vault walk-up rule.
- Structural validation using only the bundled fallback now reports
  `SCHEMA_NOT_APPLIED`; `--strict` promotes that downgrade warning to error.
- Validation level remains tied to the resolved artifact; unrelated archive
  entries do not select a schema.
- Audited the plugin's current generated schema against runtime artifacts and
  the bundled snapshot; all schema fields and the fingerprint match. Their
  plugin versions differ, but that metadata is intentionally outside the hash.

- `insum apply` now rejects `append_child` packages that use `id` instead
  of `parent_id`, and rejects block nodes carrying a bare string `text`
  field. Both cases previously could report success while placing nodes
  incorrectly or losing text in the markdown projection.
- `CONTENT_NOT_ALLOWED` reports the rejected container and the zero-based
  operation index when the package introduced the mismatch. Input errors
  identify the operation, and bare `text` errors identify the input node.

### Documentation

- `insum apply --help` now documents the package envelope and JSON shapes for
  every operation, including the three state operations.

### Added

- `insum page add <file.um> --input <file|->` appends a plain page from
  ProseMirror JSON and assigns its block IDs. The command checks for
  duplicate titles, supports `--dry-run`, and uses the shared write lock
  and file revision check.
- `insum apply` now includes an existing block replaced in place in
  `changed_ids` when its addressable root keeps the same ID; the response
  reports its final pointer and replacement type. A later deletion remains
  classified only as `deleted_ids`.
- `insum query --where property:NAME=VALUE --where table:COLUMN=VALUE`
  searches page properties and table rows using exact, case-sensitive values.
  Predicates combine with AND; table predicates must match the same row.
  Results include page identity, matched values and `note_rev`, with explicit
  `truncated`, `complete` and `skipped` fields.

- `insum apply` state operations — `set_property`, `set_table_cell` and
  `upsert_table_row` — plus a new `changed_ids` field in the commit
  response. An agent can now flip a page's `Status` property, write one
  kanban cell or move a kanban row (insert on top / bottom by key
  columns, missing cells created) inside one CAS package instead of
  replacing the whole page with um-build set-page. Addressing by name
  follows the read side (`insum props`, `insum table get`): duplicate
  names refuse, ragged rows refuse cell writes, spanning tables refuse
  the table operations; values are text-only in v1.
- `insum table get <file> --note <id> (--index <n> | --id <block-id> |
  --after-heading <text>) [--where COL=VALUE] [--format json|markdown]`:
  structured read-only access to one table of a note — kanbans and
  state-tables no longer need markdown parsing or raw ProseMirror JSON.
  JSON gives headers, rows and per-row cell ids/pointers (values by column
  name); markdown gives a GFM table with escaped pipes. Ragged rows,
  duplicate header names, colspan/rowspan and nested tables are reported
  as explicit warnings, never silently reinterpreted; the read never
  modifies the file.
- `insum read --format compact [--with-anchors]` — a clean markdown
  projection of a note for agent context: the annotated pipeline with the
  pointer comments off (GFM tables with pipe escaping, lists, code,
  mermaid), so agents no longer strip `um:pointer` lines by hand or fall
  back to the `um-read` shim. Truncation and projection losses remain
  explicit as visible text markers; `--with-anchors` returns the annotated
  shape byte-for-byte, and `annotated`/`json` are unchanged.
- `insum props <file> [--note <id|title>] [--get <name>]` — read-only
  properties of one note page (`noteProperty` rows as
  `{name, value, name_id, value_id}` with node pointers and `note_rev` in
  the envelope); a page without properties or a missed `--get` name is an
  explicit `PROPERTY_NOT_FOUND` (exit 3) whose hint explains that this is
  a normal state, one row holding the name returns all its value entries
  (a list-typed row yields several), and only a name held by several rows
  is an ambiguity error.
- `insum ls --with-properties --with-rev` — opt-in per-note property
  summaries and revisions (note descriptors in a file listing,
  `note_details` in a directory listing); without the flags the listing
  output stays byte-identical.

- `insum apply <file> --ops <file|-> [--dry-run] [--if-match <prefix>]`
  (stage D, §8): addressed write of blocks by ID with a revision CAS.
  One package mutates one note; `base_note_rev` (from `tree` / `read` /
  `block get` / `search`) is compared against the current `note_rev`
  before any work (`NOTE_REVISION_MISMATCH`, exit 7). Operations:
  `replace`, `delete`, `insert_before`, `insert_after`, `append_child`
  (`parent_id: null` — the document root), `set_attrs`, `replace_content`;
  `set_text` and `move` are not in v1. IDs are CLI-managed: input nodes
  must not carry `attrs.id` — a stolen ID is `ID_CONFLICT`, any other
  input ID is `BLOCK_ID_IMMUTABLE` (a `replace` root may restate the
  target's ID verbatim; any other root ID is `BLOCK_ID_IMMUTABLE`, even
  a stolen one); `replace` keeps the target's ID while the new
  root type stays addressable — a non-addressable root reports the ID in
  `deleted_ids` — and its subtree may restate its own descendant IDs; new
  addressable blocks receive generator IDs. Sequential semantics (§8.4):
  IDs resolve against the current working copy, `insert_after` groups on
  one anchor keep the operation order, a deleted block fails every later
  operation on its ID.
  Dry-run validates the package against the current state (`operations_validated`,
  `would_create_count`, `would_delete_ids`, parity warnings) and never
  touches bytes, mtime or the directory (plan == commit). Commit: the
  same sidecar lock and dirty-lease guard as `migrate-ids`
  (`WRITE_LOCKED`); a changed file with an unchanged target note is
  re-applied onto the fresh generation (other notes' changes survive),
  a changed target is `NOTE_REVISION_MISMATCH`, after
  `UM_MAX_COMMIT_RETRIES` (default 3) — `WRITE_CONFLICT`, never a silent
  overwrite; all-or-nothing, untouched ZIP entries keep names and
  compressed bytes, unknown manifest/envelope fields survive, atomic
  replace with permissions preserved and symlink sources refused. The
  result document must satisfy the applicable schema (verified runtime or
  explicit artifact; bundled fallback refuses with `SCHEMA_UNAVAILABLE`,
  `SCHEMA_MISMATCH` on a failed hash) and the note must carry the
  `features.block_ids` marker (`BLOCK_IDS_NOT_ENABLED` — run
  `migrate-ids` first); a package that removes a title-family note's
  leading `noteTitle` refuses as `CONTENT_NOT_ALLOWED`. Success response:
  `old/new note_rev`, `old/new file_rev`, `operations_applied`,
  `created_ids` (every new
  addressable block with its final `{id, pointer, type}`),
  `deleted_ids`, parity warnings; the ID lists and the parity warnings
  share `UM_MAX_OUTPUT_BYTES` with explicit truncation (`truncated`,
  totals, `warnings_total`, `OUTPUT_BUDGET`). Validation refusals map
  onto the registry (`CONTENT_NOT_ALLOWED`, `UNSUPPORTED_NODE_TYPE`,
  `INVALID_NODE`) with
  the full diagnostic list in `error.details.diagnostics`. Package
  envelope violations are `USAGE`; limits: `UM_MAX_APPLY_OPS`,
  `UM_MAX_OPS_BYTES`, `UM_MAX_DEPTH` nesting (`LIMIT_EXCEEDED`). The
  shared write-path plumbing
  (staged temp file, source-safety and pre-replace checks, raw-copy
  container rebuild) moved from `migrate-ids` into `insum_core::commit` —
  one commit discipline for both write commands.
- User documentation: stage-D section in `docs/insum-spec.md` (package
  format, ID rules, transaction semantics, response shape).

- `insum migrate-ids <file> [--note <id>]... [--dry-run]` (stage C, §7.2):
  the one command allowed to stamp the `features.block_ids` marker (§4.6).
  Plans ID fixes per note (missing/duplicate/invalid per document order —
  the first valid ID is kept), returns the
  `{pointer, old_id, new_id, type}` mapping; dry-run never touches bytes
  or mtime and its preview IDs may differ from the commit. Real commit:
  sidecar lock + dirty-lease refusal (§9), file and per-note revision
  recheck inside the lock, atomic replace; untouched ZIP entries are
  copied raw (byte-identical), unknown manifest fields survive. The
  marker rides in the note descriptor's `features` object
  (`block_ids: 1` + the schema fingerprint it was stamped under); the
  descriptor's `schema` field (the editor profile) is untouched. Legacy
  `.note` converts to the envelope shape of §4.6. A note whose IDs are
  already complete still gets the marker — the marker records the
  verification. `block get --id` works whenever the ID is present in the
  note (§4.6 п.4, owner decision 2026-10-30 — read-by-ID on presence):
  without the `features.block_ids` marker the response carries a
  `BLOCK_IDS_NOT_GUARANTEED` warning (§6.5 — no silent answers), an
  absent ID stays `BLOCK_NOT_FOUND`, and the marker gate remains
  mandatory for the write API (stage D).
- `migrate-ids` responses respect `UM_MAX_OUTPUT_BYTES` (§5.5), budgeted
  over the final response shape — a committed report reserves the
  post-write `new_note_rev` of every note, so the emitted bytes never
  exceed the budget (§6.5 — silent truncation is forbidden). Note plans
  are appended whole while they fit the budget; an oversized report is
  explicitly incomplete — `complete: false`, `truncated: true`,
  `notes_total`/`notes_returned` and an `OUTPUT_BUDGET` warning whose
  way to the remainder is mode-aware: a dry-run (and a no-op rerun,
  `written: false`) names `--note <id>` filters — the file is untouched
  and re-derivable; a committed report points to the stamped ids
  (`insum tree <file> --note <id>`, `insum read`) and to the pre-commit
  copy (git) that holds the old ids at the same pointers — a repeated
  `--note` rerun after a commit answers an empty no-op. Every response
  carries `complete`. A cursor pagination would not fit this command:
  the commit is one transaction, so a second page could not reproduce
  mappings from an already-migrated file. The operation itself always
  covers every selected note — only the report can be partial; the
  first note plan above the whole budget is emitted whole (the same
  documented exception `tree` applies to a single oversized block).
- Non-dry-run `migrate-ids` responses distinguish wrote from no-op with
  the top-level `written: true|false` flag.
- `migrate-ids` response revisions are unambiguous: `notes[].note_rev`
  is the PRE-write revision — the base a stage-D write must build its
  CAS on (§5.4); the additive `notes[].new_note_rev` (computed from the
  final bytes, staged descriptor included) and the top-level `file_rev`
  are post-write. The no-op rerun of a commit reports the committed
  `new_note_rev` values as its pre-write `note_rev`s.
- Search attribution invariant pinned: repeated stress runs over a
  multi-note corpus (heavy text sharing, `--note` filter, `.um`+`.note`
  mix) verify every match resolves `block get` by its own `note_id` and
  `pointer`; manifest-faithful attribution (including the foreign
  descriptor-path data class) is pinned by test — audit outcome for the
  cli-feedback `search-note-attribution-flake` report.
- `READ_TORN` error code (exit 4): an `.um` container that disappears after
  being found, is empty, or is cut off (and an empty `.note`) answers a single speaking
  diagnosis from every reading command (`ls`, `tree`, `block get`, `read`,
  `search`, `validate`) with a machine-readable `cause`
  (`absent`/`empty`/`truncated`) and a retry hint, instead of the
  misleading `NOTE_NOT_FOUND` (or a bare `NOT_A_ZIP`) the non-atomic
  rewrites of um-build produced. A `.note` with torn JSON content still
  answers `NOTE_JSON_INVALID` — a JSON document has no signature to detect
  truncation. `history` continues reading git history for deleted files;
  an absent path with no matching history returns `FILE_NOT_FOUND`.
  `search`/`validate` return `FILE_NOT_FOUND` for initially missing named
  inputs, while files that disappear after discovery remain `READ_TORN`;
  best-effort commands fold per-file failures into `skipped`/`files[]` and
  lower `complete`.
- Differential TS×Rust corpus (§4.8): a TypeScript harness builds a real
  prosemirror-model Schema from the artifact and records its verdicts for
  122 documents (valid compositions, targeted mutations, unknown types,
  mark-set rules, text and shape edge cases); the committed corpus is
  replayed by the Rust gate `corpus_gate` with zero divergences, and CI
  regenerates it requiring a byte-identical result.
- `insum validate` at the `schema` level now performs full
  ProseMirror-parity checks: content expressions, children's marks against
  the parent's mark set (`MARK_NOT_ALLOWED`), unknown mark types
  (`UNKNOWN_MARK_TYPE`), repeated mark types (`MARK_DUPLICATE`), content
  mismatches (`CONTENT_MISMATCH`), required attributes (`ATTR_REQUIRED`),
  empty text nodes. Documents outside the artifact's declared scope
  (title-less noteDoc roots, legacy node types) are reported with
  `SCHEMA_FAMILY_UNCOVERED` / `SCHEMA_NODE_LEGACY` warnings instead of
  invented verdicts.
- `wikiLink` is a known node: no unknown-type warnings, its label
  participates in text and search, annotated reading renders it as a
  markdown link.
- New limit `UM_MAX_SCHEMA_BYTES` (default 1 MiB) caps schema artifact
  files loaded by `insum schema` and `insum validate`.
- Lock/dirty-lease protocol prototype (§9.2) in `insum-core`: hidden
  sidecar files (`.<name>.insum-lock`, `.<name>.insum-lease`) next to the
  target, atomic create-new acquisition, wait/timeout with `WRITE_LOCKED`,
  op-id-checked release, and crash recovery (dead pid on the same host is
  broken immediately; cross-host and corrupt files recover by age). The
  future `apply`/`migrate-ids` entry point (`acquire_write_lock`) refuses
  to write while a live editor lease exists.
- `insum history <file> [--note <id|title>] [--limit n] [--format json|annotated]`:
  a readable change history from the git history of the repository —
  revisions newest-first (sha, UTC timestamp, author, subject), each with
  a per-note structural diff against its parent (blocks added/removed/
  changed by JSON Pointer, with `attrs.id` and a text preview when
  present). Read-only (blobs via `git show`, no checkout); a file outside
  git or without history is an explicit warning with an empty list; the
  output budget drops the oldest revisions with `complete: false` instead
  of truncating silently. Requires git in PATH.

### Fixed

- `migrate-ids` refuses a target whose file name leaves no room for the
  lock/lease sidecar component (the sidecars are named after the target,
  §9.2 — a fallback name would break the lock protocol the plugin follows):
  a 243–255-byte target name used to leave the dry-run green while the
  commit failed `IO_ERROR` (`ENAMETOOLONG`). Both refuse alike before any
  work now, with a rename-the-file hint; the bytes are never touched. A
  242-byte or shorter name keeps the D-6 staging behavior green.
- `migrate-ids` no longer fails with `INTERNAL` on a repeated `--note <id>`
  filter: a note named several times is selected and planned once, so the
  independently generated preview ids can no longer collide in the rewrite.
- Every note entry of a `migrate-ids` response carries `note_title`
  (from the manifest descriptor, falling back to the document title) —
  matching the other per-note responses; consumers match hits to notes
  without a second `ls`.
- Annotated reading neutralizes the `<!--` sequence coming from document
  text — document content can no longer forge CLI anchors or markers.
- The oversized-block marker is no longer lost when content follows the
  oversized block on the same page.
- Empty table rows keep their pointer anchors; multi-paragraph cells are
  separated; list items inside table cells with nested blocks stay explicit.
- `search --note <title>` with an ambiguous title aggregates the matching
  note ids across all searched files instead of reporting only the first.
- A `--note` title lookup is strictly exact: case and prefix variants miss
  (with a hint pointing to `insum ls`).

- Table projection in annotated reading no longer silently drops cell
  content: lists in cells flatten with their markers, bold/italic/code
  survive, unknown inline nodes get explicit markers, and row/cell/paragraph
 anchors are emitted inline.
- `search --note <title>` no longer masks an ambiguous title as "not found":
  the ambiguity error now lists the matching note ids.
- A block larger than the whole page budget is emitted whole with an explicit
  oversized marker (documented exception), instead of silently exceeding the
  budget.
- CI: skip a unix-only symlink test on Windows (was red under `-D warnings`).
- Annotated reading (`read --format annotated`) renders tables as markdown —
  kanban-style pages stay readable with cell text and escaped pipes.
- Read API — six commands over any `.um`/`.note` knowledge base: `ls`,
  `search`, `tree`, `block get`, `read`, `validate`. Agents get a safe JSON
  view with pointers, revisions, paging and stable error codes; files are
  never modified.
- Rust workspace scaffold with three crates (`insum-core`, `insum-cli`,
  `insum-test-utils`), CI on Linux, macOS and Windows.
- `insum --version` reports version info as JSON, `--pretty` indents any
  output, errors arrive as a single JSON object with stable codes.
- Fixture generator produces valid `.um` containers (minimal, empty, regular)
  and legacy/envelope `.note` documents for tests.

