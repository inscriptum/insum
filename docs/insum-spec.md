# insum CLI — behavior contract

A short, implementation-accurate summary of how `insum` behaves today.
The full specification is being prepared for publication in this directory;
until then this document is the reference for consumers (agents and scripts).

## Inputs

- `*.um` — a UM container: a ZIP archive with `manifest.json` at the root and
  note payloads under `notes/<id>.json`. ProseMirror-like JSON documents
  (`type: "noteDoc"`).
- `*.note` — a single note document: a raw `noteDoc` JSON (legacy) or an
  `inscriptum-note` envelope (version 1).
- A directory argument is walked recursively; hidden files and `node_modules`
  are skipped unless `--hidden`; traversal never follows symlinks (explicitly
  named arguments are opened directly).
- Untrusted input: ZIP entry names are validated (no absolute paths, `..`,
  backslashes, duplicates), sizes and totals are enforced on actual data.
- An initially absent `.um` or `.note` input argument returns `FILE_NOT_FOUND`
  (exit 3) with a path correction hint. If a file disappears after it was
  found, or its container bytes are empty or cut off, it returns `READ_TORN`
  (exit 4) with a retry hint for fail-fast commands. `search` reports a torn
  file discovered during traversal in `skipped` and can exit successfully.
  This distinction applies to file arguments
  across commands that read existing files (the destination of `create` is an exception), including `ls`, `tree`, `read`, `search`, `validate`,
  `apply`, `migrate-ids`, and `page add`. `history` reads git: a deleted file
  with committed history still returns that history; an absent path with no
  matching history returns `FILE_NOT_FOUND`.

## Commands

| Command | Purpose |
| --- | --- |
| `insum ls [--hidden] [--with-properties] [--with-rev] [<path>]` | Classify files and count notes; a directory listing never hashes files or opens payloads. The opt-in flags add per-note property summaries and `note_rev` (file listing: on the note descriptors; directory listing: a `note_details` array for notebooks, on the entry for `.note` files) at the cost of reading every payload — without them the output is unchanged |
| `insum props <file> [--note <id\|title>] [--get <name>]` | Read-only properties of one note page: `noteProperty` rows as `{name, value, name_id, value_id, name_pointer, value_pointer, property_id, property_pointer}` entries; see the properties section below |
| `insum tree <file> [--note <id>]... [--depth n] [--text-limit n] [--max-bytes n] [--cursor t]` | Flat preorder block listing with JSON Pointers |
| `insum block get <file> [--note <id>] (--pointer <p>\|--id <id>)` | Full subtree of one block (wire form without `attrs.id`; `--raw` keeps it). `--id` resolves whenever the ID is present in the note; without the `features.block_ids` marker the response carries a `BLOCK_IDS_NOT_GUARANTEED` warning, an absent ID is `BLOCK_NOT_FOUND` |
| `insum search [-F] [-i] [--limit n] [--context 0..5] <query> [<paths>...]` | Full-text search over inline text; best-effort across files |
| `insum query --where property:NAME=VALUE [--where table:COLUMN=VALUE] [<paths>...]` | Exact, case-sensitive page-state query; predicates combine with AND |
| `insum table get <file> [--note <id>] (--index <n>\|--id <id>\|--after-heading <text>) [--where COL=VALUE] [--format json\|markdown] [--max-bytes n]` | Structured read of one table: headers/rows with cell ids and pointers, values by column name; `markdown` is a GFM projection with escaped pipes. Ragged rows, duplicate header names, colspan/rowspan and nested tables surface as warnings — the response contract is documented in `insum table get --help` |
| `insum read <file> [--note <id>] [--format json\|annotated\|compact] [--with-anchors]` | Whole-note reading; `annotated` emits `<!-- um:pointer -->` anchors; `compact` is the same projection without a single service comment (`--with-anchors` grows them back — the output is byte-identical to `annotated`) |
| `insum schema [--type <node>] [--schema <file>]` | Show the applicable schema artifact (source, path, hash, validation capability); `--type` shows one node descriptor with its example |
| `insum validate [--strict] [--hidden] [--schema <file>] <paths>...` | Validation with an explicit level: `structural` or `schema` |
| `insum history <file> [--note <id\|title>] [--limit n] [--format json\|annotated] [--max-bytes n]` | Change history of the file from git: revisions newest-first, each with a per-note structural diff against its parent |
| `insum migrate-ids <file> [--note <id\|title>]... [--dry-run] [--schema <file>]` | Assign guaranteed block IDs and stamp the `features.block_ids` marker on existing pages |
| `insum apply <file> --ops <file\|-> [--dry-run] [--if-match <prefix>] [--schema <file>]` | Addressed write of blocks by ID with a revision CAS — see the stage-D section below |
| `insum create <file.um> --title <title> [--props <json>] [--dry-run] [--schema <file>]` | Create a new notebook with one title page and optional text properties; refuse existing destinations |
| `insum page rename <file.um> --note <id\|title> --title <new-title> --base-note-rev <rev> [--dry-run] [--schema <file>]` | Rename an ordinary page and its manifest descriptor |
| `insum page add <file.um> --input <file\|-> [--dry-run] [--schema <file>]` | Append a plain page from ProseMirror JSON and assign its block IDs |

`query --where` is repeatable and splits each predicate at its first `=`.
Names and values are exact and case-sensitive; an empty value is valid, and
shell quoting preserves spaces or additional `=` characters. Property
predicates match property values on the page. All table predicates must match
cells in the same data row of one table (any table on that page may satisfy
them); predicates across properties and tables combine with AND. Results are
deterministic in path and page order. JSON is the default; `--format text`
prints the same page identity, matches, revision and completeness information
for terminal use. `--limit` and `--max-bytes` bound output; when truncated,
resume with the returned `next_cursor`. The cursor binds predicates, input
paths and a SHA-256 snapshot of scanned note revisions, and becomes stale if
the sources change. The budget applies to the complete JSON (including
diagnostics and cursor), pretty JSON, or text output. If an individual match
cannot fit, the command returns `LIMIT_EXCEEDED`; it never skips ahead to a
smaller match. Structural table errors are `NOTE_DOC_INVALID` with
`TABLE_HEADER_DUPLICATE` or `TABLE_ROW_RAGGED` diagnostics. Projection
warnings appear under `warnings`, with `complete: false`; oversized diagnostic
lists are summarized by `skipped_omitted` / `warnings_omitted`.

```sh
insum query --where 'property:Status=review' --where 'table:MR=42' reviews.um
```

`--note <value>` resolves the value as the note id (ULID) first, then as an
exact note title; a title matching several notes fails with their ids listed
(no silent first match), and every response still carries the canonical ULID
`note_id` — cursors and future write CAS remain id-bound.

## Schema artifact and validation levels

The editor's schema has exactly one source: the plugin generates
`schema.json` in its own directory at startup (`.obsidian/plugins/inscriptum/`
inside a vault). `insum schema` and `insum validate` resolve the artifact in
a fixed order:

1. explicit `--schema <file>` (reported as `source: "explicit"`);
2. the plugin runtime artifact found by walking up from the target file (or
   the working directory for `insum schema`) — `source: "plugin-runtime"`;
3. the CLI's bundled snapshot — `source: "bundled-fallback"`, a reserve for
   reading and diagnostics.

`insum schema` reports the artifact id, version, hash (`schema_hash`), source,
source path, plugin version and `validation_capability`, plus `hash_verified`:
the hash is recomputed (SHA-256 over RFC 8785 canonical JSON without
`schema_hash` and `plugin_version`) and compared with the declared value. A
mismatch keeps the command working and adds a `SCHEMA_MISMATCH` warning — a
stale artifact is shown, not hidden. `hash_verified` proves integrity
against accidental drift, not authenticity: inside an untrusted workspace
the vault rule trusts the workspace's own artifact; pin a trusted one with
`--schema`. A document root whose type differs from the artifact's
`top_node` is a `SCHEMA_ROOT_MISMATCH` warning (document families are
application semantics, §4.7). `--type <node>` prints the node
descriptor (content rule, groups, attrs, marks, `addressable`,
`top_node`,
`inline_content`, `searchable` and the example when the artifact carries
one); an unknown type fails with exit 6 and lists the available types.

`insum validate` reports `validation_level` per file and for the whole run:

Schema selection for `validate` is per input file: explicit `--schema`
applies to every file; otherwise the CLI walks upward from each file for
`.obsidian/plugins/inscriptum/schema.json`, stopping at the repository
boundary, then reports the bundled fallback. The response's `schema` object
identifies `source`, `source_path`, hash, plugin version and validation
capability for every file whenever an artifact is available. This means the
same bytes can receive different levels when validated inside and outside a
vault; pin the artifact with `--schema` for location-independent comparisons.
If a runtime artifact is found but cannot be loaded, its path is still
reported and a warning explains why validation stayed structural. In
particular, structural validity does not imply schema validation.

- `structural` — container, manifest, note JSON structure, limits, ID rules
  for documents marked `features.block_ids`. Applied whenever no verified
  applicable runtime or explicitly supplied artifact is found; the bundled fallback is labeled in
  the report but never lifts the level. Its presence is accompanied by a
  `SCHEMA_NOT_APPLIED` warning, promoted by `--strict`.
- `schema` — additionally, the document is validated with
  ProseMirror-parity semantics derived from the artifact (proven by the
  differential corpus): content expressions per node type, children's marks
  against the parent's mark set, attribute defaults and requiredness, mark
  sets (a repeated mark type fails), unknown node and mark types. A node
  type the artifact does not declare is an error — unless it is a known
  legacy type observed in real on-disk documents (reported as
  `SCHEMA_NODE_LEGACY`: document version semantics are outside the
  artifact; the legacy dictionary is the observed-inventory list the
  structural level uses, maintained in the project knowledge base). Undeclared attributes are dropped by the editor — reported as
  `SCHEMA_ATTR_UNKNOWN` warnings. A noteDoc root outside the title family
  (no leading `noteTitle`, or carrying legacy types) is outside the
  artifact's content rule by its own declaration — the root content match
  is skipped with `SCHEMA_FAMILY_UNCOVERED`; everything else is still
  checked.

`full` is never claimed by this release: it is reserved for validation proven
 by the differential test corpus. With `--strict` every warning becomes an
error, including artifact configuration warnings (`SCHEMA_MISMATCH`).
Manifest descriptors whose payload entry is absent are reported as
`MANIFEST_DANGLING_REF` warnings; `--strict` promotes them to errors. Other
unreferenced archive entries do not change the validation level.

The compatibility audit on 2026-12-02 compared the plugin generator's
current 0.19.0 output, the plugin workspace and dev-vault runtime artifacts
(both 0.18.0), and the bundled 0.14.1 snapshot. All had schema version 1, hash
`sha256:05ee561d1c02d6441863ba1e9bdcd42e456a6f963f7871aee3b1b72b08dbee96`,
26 nodes, 10 marks and `validation_capability: partial`; the audited schema
fields (node and mark definitions included) matched exactly. The only
metadata difference was `plugin_version`, excluded from `schema_hash` by
contract. This is an audit result, not a CI dependency on a sibling plugin
checkout: generate a candidate with the plugin's schema artifact generator
and pass it as the first argument to
`node schema-tests/generator/generator.ts /path/to/schema.json` for
differential corpus generation. Keep the bundled artifact unchanged
while its schema fingerprint remains equal; when schema fields change,
refresh it from the generated runtime artifact and review the corpus diff.

## Output conventions

- Success: exactly one JSON document on stdout, trailing newline; every
  response carries `api_version: 1`.
- Failure: stdout stays empty; one JSON object on stderr —
  `{api_version, error: {code, message, hint?}}` — with a stable `code` from
  the error registry and an exit code per class:
  `0` success · `1` internal/IO · `2` usage · `3` not found · `4` invalid data
  · `5` limit exceeded · `6` schema · `7` conflict/stale.
- `--pretty` changes only the formatting (two-space indent).
- Files are sorted by path; notes by manifest order (`order`, then `id`);
  blocks in document order.

## Revisions

- `note_rev` — SHA-256 of `UM-NOTE-REV-1\x00` + big-endian u64 length +
  raw payload bytes + big-endian u64 length + canonical (sorted-keys,
  compact) JSON of the note's manifest descriptor.
- `file_rev` — SHA-256 of all file bytes; for `.note` files both revisions
  hash the whole file.
- Rendered as `sha256:<64 hex>` in every response.

## Pagination

`tree` respects `UM_MAX_OUTPUT_BYTES` / `--max-bytes`, measured on the actual
serialized output including the newline and honoring `--pretty`. It returns
each note whole; if the first complete note plus its response envelope cannot
fit, it returns `LIMIT_EXCEEDED` with no partial note. `read --format annotated`
and `compact` can paginate within a note at block boundaries. When the first
block exceeds the budget, `read` emits it whole with an oversized-block marker,
so that page can exceed the limit.
The top-level response always reports `truncated`, `complete`, `skipped` and
`next_cursor`. A budget-limited response has `truncated: true`,
`complete: false`, and an opaque `next_cursor` token; pass it back via
`--cursor`. `skipped` identifies the whole note deferred at a note boundary.
Cursors are bound to the query options
and the revision of the note they continue; a stale cursor fails with exit 7
instead of silently resuming.

## Limits

Configured via environment variables with safe defaults, enforced on actual
data: `UM_MAX_ENTRY_BYTES` (32 MiB), `UM_MAX_ARCHIVE_ENTRIES` (10 000),
`UM_MAX_TOTAL_BYTES` (256 MiB), `UM_MAX_DEPTH` (128),
`UM_MAX_OUTPUT_BYTES` (64 KiB), `UM_MAX_SEARCH_MATCHES` (1 000),
`UM_MAX_OPS_BYTES` (4 MiB), `UM_MAX_APPLY_OPS` (1 000),
`UM_MAX_COMMIT_RETRIES` (3),
`UM_MAX_SCHEMA_BYTES` (1 MiB — schema artifact files).

## History (git-backed)

`insum history` reads the git history of the repository containing the
file — read-only: the working tree, the index and HEAD are never touched;
its annotated projection is forge-proof (every document-controlled value
— ids, titles, types, texts, paths, git metadata — is escaped through the
same boundary function before interpolation); a file deleted from the
working copy (including `rm -r` together with its directory) is still
served from git, with a `FILE_ABSENT_IN_WORKING_COPY` warning;
revision blobs come from `git show <sha>:<path>`, and the git environment
is scrubbed of `GIT_*` variables so an inherited `GIT_DIR` cannot redirect
the read. The git binary must be in PATH (CI runners and agent machines
have it; everything else in `insum` works without git). Revisions are
listed newest-first with sha, parents, commit timestamp (UTC, from git),
author and subject — `--full-history` includes commits from side branches,
and every diff runs against the revision's real first parent. Each
revision lists what changed per note: notes added/removed and blocks
added/removed/changed with their JSON Pointer, `attrs.id` when present
(never required), and a short text preview. Blocks are matched
positionally by pointer inside one note — a moved block shows up as
remove+add (documented prototype limitation).

Warnings a consumer must expect: `NO_GIT_REPOSITORY` / `NO_GIT_HISTORY`
(the file is outside a work tree or untouched — empty list, not an
error), `HAS_MORE_REVISIONS` (older revisions exist beyond `--limit`),
`LOG_RECORDS_SKIPPED` (a malformed git record — object names that are not
hex — was ignored), `BLOB_NOT_PARSEABLE` / `PARENT_BLOB_NOT_PARSEABLE`
(a revision or its parent is not a parseable .um/.note — its diff is not
judged), `FILE_ABSENT_IN_REVISION` (the revision deleted the file — the
diff against its parent shows the content removed),
`NOTE_NOT_FOUND_IN_HISTORY` (the `--note` filter matched no revision —
check the id or exact title), `OUTPUT_BUDGET` (the oldest revisions were
dropped to fit the budget). `--limit` bounds the revision count (default 20, cap 200); the
output budget never truncates silently — the oldest revisions are dropped
with `complete: false`, `revisions_dropped` and an `OUTPUT_BUDGET`
warning, and a single revision that cannot fit is a `LIMIT_EXCEEDED`
error. The budget applies to the compact JSON document; `--pretty` renders
larger (a documented systemic property shared by every command).

## Stage C — `migrate-ids`

`insum migrate-ids <file> [--note <id|title>]... [--dry-run] [--schema <file>]`
assigns guaranteed block IDs to a note's addressable blocks (per the schema
artifact's `id_rules` grammar — generated IDs are cryptographically random
and grammar-checked) and stamps `features.block_ids: 1` plus the schema
fingerprint into the note's metadata: the descriptor's `features` object in
the `.um` manifest, or the envelope's `features` for a `.note` (a legacy
`.note` is converted to the envelope shape). `--note` takes an exact ULID or
exact, case-sensitive note title (repeatable; a repeated filter selects the
note once). ULIDs take precedence; ambiguous titles fail with candidate IDs.
Only selected and verified pages receive the marker.

- The marker records that the page's IDs were verified under the stored
  schema fingerprint. A page whose IDs are already complete still gets the
  marker. `page add` sets it on the page it creates.
- **Schema artifact requirement.** Migration writes only under a verified
  runtime or explicit artifact: the artifact is resolved from the vault
  containing the target file (walk up from the file's directory; stop at a
  repository boundary) or from `--schema`. The bundled fallback refuses to
  write (`SCHEMA_UNAVAILABLE`), an artifact that fails the hash check
  refuses too (`SCHEMA_MISMATCH`).
- **`--dry-run`** plans and validates the would-be result but never touches
  the file bytes or mtime; preview IDs may differ from the commit's (the
  commit generates its own). A dry-run refuses wherever the commit's plan
  phase refuses (plan == commit), except the commit-time lock and
  dirty-lease guard (`WRITE_LOCKED`) and the revision rechecks inside the
  lock — a green dry-run validates the plan, it does not reserve the lock.
- **Transaction.** The commit takes a sidecar lock (a live editor lease
  refuses with `WRITE_LOCKED`), rechecks the file and per-note revisions
  inside the lock (`NOTE_REVISION_MISMATCH` on a change), rewrites the
  container (untouched ZIP entries are copied byte-identical, unknown
  manifest fields survive), validates the result over the staged bytes and
  replaces the file atomically (permissions preserved, symlink sources
  refused). The atomic replace protects cooperative writers (the sidecar
  lock); the window between the final pre-replace verification and the
  rename is not closed for non-cooperative processes on POSIX. A source
  symlink or non-regular file is refused before any
  work, in dry-run and commit alike. The lock and lease sidecars are named
  after the target (§9.2 — the plugin counts on the same names, so there
  is no fallback name): a target whose name leaves no room for the sidecar
  component (the target name plus the dot and the suffix would exceed the
  file-name cap) can never take the lock and is refused before any work
  with `IO_ERROR` and a rename hint, in dry-run and commit alike. The
  result is staged in a hidden,
  exclusively created temp file next to the target (`.name.migrate-tmp-<16
  hex>`, or `.insum-migrate-tmp-<16 hex>` when the target's name is too
  long to carry the suffix; 0600 on unix, never reused or followed) and
  unlinked on every error path — after a killed process such orphans may
  remain next to the target, and deleting them by hand is safe: a later
  migration always creates a fresh temp file and never reuses an existing
  one.
- **Response shape.** `notes[]` per selected note with the
  `{pointer, old_id, new_id, type}` change mapping; `note_rev` is the
  PRE-write revision (the CAS base for the stage-D write API) while the
  additive `new_note_rev` and the top-level `file_rev` are post-write;
  non-dry-run responses carry `written: true|false`; every response
  carries `complete`. A rerun on a migrated note is a no-op
  (`written: false`).
- **Response budget.** The report respects `UM_MAX_OUTPUT_BYTES`,
  budgeted over its final shape: a committed report reserves the
  post-write `new_note_rev` of every note, so the emitted bytes never
  exceed the budget. Note plans are appended whole while they fit; an
  oversized report is explicitly incomplete (`complete: false`,
  `truncated: true`, `notes_total`/`notes_returned`, an `OUTPUT_BUDGET`
  warning). The write itself always covers every selected note — only
  the report can be partial. The first note plan above the whole budget
  is emitted whole (the same documented exception `read` applies to a
  single oversized block). There is no cursor pagination: the commit is
  one transaction. The way to the remainder depends on the mode: in a
  dry-run (and on a no-op rerun, `written: false`) the file is untouched,
  so `--note <id>` filters re-derive the missing plans from it; after a
  commit the file is migrated — a repeated `--note` rerun answers an
  empty no-op — so the warning points to the stamped ids, readable with
  `insum tree <file> --note <id>` (or `insum read`), and to the
  pre-commit copy (git) that still holds the old ids at the same
  pointers.
- **Rollback and one-shot semantics.** The migration is one-shot; there is
  no `--unmark` flag and no built-in undo. Rollback is the user's git
  (restore the file from history). Removing the marker afterwards means
  hand-editing the manifest descriptor or the envelope — possible but not
  recommended: the marker records a verification. An old plugin version
  resaving the note can drop IDs while the marker remains (known editor
  limitation, §4.6 п.2 of the spec) — re-run `migrate-ids` to re-verify
  and re-stamp.

## Stage D — `apply` (addressed writes by ID)

`insum apply <file> --ops <file|-> [--dry-run] [--if-match <prefix>] [--schema <file>]`
applies a package of block operations to ONE note with a revision CAS. The
package is JSON read from a file or stdin (`-`):

```json
{
  "api_version": 1,
  "note_id": "<ULID>",
  "base_note_rev": "sha256:<64-hex>",
  "operations": [
    {"op": "replace", "id": "a1b2c3d4e5",
     "node": {"type": "paragraph", "attrs": {}, "content": []}},
    {"op": "insert_after", "id": "a1b2c3d4e5", "nodes": [{"type": "paragraph", "attrs": {}, "content": []}]},
    {"op": "append_child", "parent_id": null, "nodes": [{"type": "heading", "attrs": {"level": 2}, "content": []}]},
    {"op": "set_attrs", "id": "a1b2c3d4e5", "set": {"level": 3}, "unset": []},
    {"op": "replace_content", "id": "a1b2c3d4e5", "content": [{"type": "text", "text": "new"}]},
    {"op": "delete", "id": "a1b2c3d4e5"}
  ]
}
```

- **One note per package.** For a `.um` container `note_id` is required; for
  a `.note` file it must be absent or null. `base_note_rev` MUST come from
  `tree`, `read`, `block get` or `search` for that note; a mismatch fails
  with `NOTE_REVISION_MISMATCH` (exit 7) before anything is written.
  `--if-match` optionally re-checks a `sha256:` prefix (at least 16 hex
  characters) against the current revision; when both are given they must
  agree (`USAGE` otherwise).
- **IDs are managed by the CLI (§8.2).** Input nodes must not carry
  `attrs.id`: a passed ID that belongs to another block of the note is
  `ID_CONFLICT` (exit 4), any other passed ID is `BLOCK_ID_IMMUTABLE`
  (exit 2) — the one exception is a `replace` root, which may restate
  the target's ID verbatim. A `replace` root carrying any other ID
  reports `BLOCK_ID_IMMUTABLE` (exit 2), even if the ID belongs to
  another block — the root check precedes the conflict scan; descendant
  nodes keep the ordinary rules (`ID_CONFLICT` for a stolen ID).
  `replace` keeps the target's ID while the new root type stays
  addressable and reports that existing block in `changed_ids` with its
  final pointer and new type; a non-addressable new root drops it — the ID
  leaves the note and is reported in `deleted_ids`. Descendants of `replace` /
  `replace_content` may restate IDs that belonged to the replaced
  subtree (they are preserved); new addressable blocks receive
  generator IDs at commit. `set_attrs` must not touch the ID attribute.
  `set_text` and `move` do not exist in v1 (`INVALID_OPERATION`).
- **State operations.** Three package operations address mutable state
  without rebuilding blocks by hand:
  `{"op": "set_property", "name": …, "value": …}` upserts a `noteProperty`
  row of the note's TITLE page by exact name — an existing row keeps the
  row node, its attrs and its name node, the first value node keeps its
  ID and gets the new text (extra value nodes of a list row leave the
  note via `deleted_ids`), a missing name creates the row next to the
  other property rows; a name held by several rows refuses
  (`BLOCK_NOT_FOUND`, `details.ambiguous`), a plain page without a
  leading `noteTitle` refuses (`INVALID_OPERATION`).
  `{"op": "set_table_cell", "id": <table>, "row": {"id": …} | {"where":
  {col: text}}, "column": {"id": …} | {"name": …}, "value": …}` writes
  one cell: the cell keeps its ID (`changed_ids`), its first paragraph
  keeps its ID and gets the text-only value, blocks after the first are
  removed; the row and column must address exactly one position
  (`BLOCK_NOT_FOUND`, ambiguous detail on several matches — the same
  strictness as `table get --where`), a ragged row with no cell at the
  column refuses (`BLOCK_NOT_FOUND` — cells are never created here),
  spanning cells (`colspan`/`rowspan` > 1) refuse the operation
  (`INVALID_OPERATION`).
  `{"op": "upsert_table_row", "id": <table>, "match": {col: text},
  "row": {col: text, …}, "position": "top"|"bottom"}` inserts a row when
  no data row matches the key columns (default bottom = after the last
  row, `top` = right after the header row) and rewrites the mentioned
  cells of the matched row otherwise (unmentioned cells stay). When a
  mentioned column has no cell in the matched row, the row is padded
  ONCE to the header width with empty cells and the payload is written
  by column indexes — the row ends up exactly the header width, the
  payload lands on its own column whatever order the payload keys come
  in; `match` is optional: a package without it always inserts. The
  whole table's header names must be unique and every mentioned column
  must exist. A fresh row carries one `tableCell` per header column
  (unmentioned columns empty) — the row, its cells and their paragraphs
  are all new (`created_ids`).
  Values of all three operations are text-only in v1: unknown inline
  nodes of a replaced value/cell disappear with the replacement, and the
  table's `attrs.data` (`rowsCount`/`colsCount`) is left untouched — the
  editor recomputes that metadata. The row/column lookups reuse the
  `insum table get` projection, the property scan reuses `insum props`
  — addressing by name agrees with the read side.
- **Semantics (§8.3–8.4).** Operations apply sequentially to a working
  copy; each resolves its IDs in the current state. `insert_after` groups
  on one anchor keep the operation order (no reversal); a deleted block
  fails every later operation on its ID (`BLOCK_NOT_FOUND`, exit 3) — no
  address forwarding, ever.
- **Addressing and text payloads.** Use `parent_id` with `append_child`.
  Pass `null` or omit it to append to the document root. Supplying `id`
  on `append_child` returns `INVALID_OPERATION`, with a hint to use
  `parent_id`. To insert a table row next to an existing row, use
  `insert_before` or `insert_after` with that row's `id`.
  Use `"content": [{"type":"text","text":"Hello"}]` to put text in a
  block. A string `text` field on any input node whose type differs from
  `text`, including nodes nested under `content`, returns `INVALID_NODE`
  with `error.details.node_pointer` relative to the operation.
- **Schema gate.** The write runs only under a verified runtime or explicit
  artifact (the bundled fallback refuses with `SCHEMA_UNAVAILABLE`, a
  failed hash with `SCHEMA_MISMATCH`) and only on a note that carries the
  `features.block_ids` marker (`BLOCK_IDS_NOT_ENABLED` — run `migrate-ids`
  first). The RESULT document must satisfy the applicable schema:
  content-expression violations are `CONTENT_NOT_ALLOWED`, node/mark types
  the artifact does not declare are `UNSUPPORTED_NODE_TYPE`, malformed
  node JSON is `INVALID_NODE` — the full diagnostic list travels in
  `error.details.diagnostics`. For `CONTENT_NOT_ALLOWED`,
  `error.details.target_container` identifies the container by `type`,
  `id` (or `null`) and `pointer` in the resulting working copy. The root
  pointer is the empty string. `error.details.operation_index` locates
  the zero-based operation that caused the failure when attribution is
  possible. A mismatch already present in the source can have a container
  address without an operation index. A rejected input can identify its
  target by the supplied selector before the document is loaded.
  The package may hold at most
  `UM_MAX_APPLY_OPS` operations and `UM_MAX_OPS_BYTES` bytes, and its
  JSON nesting may not exceed `UM_MAX_DEPTH` (`LIMIT_EXCEEDED`);
  package envelope violations — non-UTF-8 bytes, unparseable JSON —
  are `USAGE` (exit 2).
- **`--dry-run`** validates the package against the current state and
  reports `operations_validated`, `would_create_count`,
  `would_change_count`, `would_delete_ids` and parity warnings — applied
  stays `false`, no final IDs are promised for new blocks, and the file
  bytes, mtime and directory stay
  untouched (no temp files). A dry-run refuses wherever the commit's plan
  phase refuses (plan == commit), except the commit-time lock and
  dirty-lease guard (`WRITE_LOCKED`) and the in-lock rechecks (a changed
  file under the lock re-applies or fails `WRITE_CONFLICT`) — a green
  dry-run validates the package, it does not reserve the lock.
- **Transaction (§8.6–8.7, §9).** The commit takes the same sidecar lock
  and dirty-lease guard as `migrate-ids` (a live editor lease refuses with
  `WRITE_LOCKED`). If the file changed after the plan but the TARGET note
  revision is unchanged, the package is re-applied onto the fresh
  generation (other notes' concurrent changes survive the rewrite); a
  changed target revision is `NOTE_REVISION_MISMATCH`; after
  `UM_MAX_COMMIT_RETRIES` (default 3) re-applications the commit gives up
  with `WRITE_CONFLICT` — never a silent overwrite. Any error leaves the
  file untouched (all-or-nothing). The commit uses the same hidden staged
  temp file as `migrate-ids` (stage C): after a killed process such
  orphans may remain next to the target — deleting them by hand is safe,
  `apply` always creates a fresh temp file and never reuses an existing
  one. The staged bytes are validated once before the rename, but not
  re-verified byte-for-byte between that check and the rename: a
  non-cooperative same-UID process could tamper with the temp in that
  window — the response's `new_file_rev` is the digest of the bytes as
  written. Untouched ZIP entries keep their names and compressed bytes;
  unknown manifest and envelope fields survive.
- **Response.** On success: `applied: true`, `old/new note_rev`,
  `old/new file_rev`, `operations_applied`, `created_ids` (every new
  addressable block with its final `{id, pointer, type}`, nested
  included), `changed_ids` (every EXISTING block the operations rewrote
  in place — a property's value node plus the property row when its
  value list changes structurally, a written table cell, an
  upsert-written cell and a row that gained cells; `{id, pointer, type}`
  with the pointer in the final document, in document order) and
  `deleted_ids` (every ID that left the note). The ID lists respect
  `UM_MAX_OUTPUT_BYTES`: an oversized list is truncated explicitly
  (`truncated: true`, totals, an `OUTPUT_BUDGET` warning) — the write
  itself always covered every operation. The parity warnings share the
  same budget: they fill whatever the ID lists left, and a truncated
  warnings array is marked explicitly too (`truncated: true`,
  `warnings_total`, an `OUTPUT_BUDGET` warning) — the remainder is
  re-derivable with `insum validate`. `--pretty` only reformats.

## Adding a page

`insum page add <file.um> --input <file|-> [--dry-run] [--schema <file>]`
appends one plain page to an existing container. Pass a full ProseMirror
`noteDoc` JSON document. Use `-` to read the document from stdin. New pages
derive their title from the first block when it is a heading, paragraph or
`noteTitle`. An exact match with an existing page title returns
`WRITE_CONFLICT` with `details.title` and `details.page_id`.

The command assigns unique block IDs and rejects input carrying `attrs.id`
with `BLOCK_ID_IMMUTABLE`. It validates against a verified vault runtime
artifact or the artifact supplied with `--schema`. A runtime artifact that
only covers the title family's root can still validate the shared nodes and
marks. In that case the command reports `SCHEMA_FAMILY_UNCOVERED`.

On commit the JSON response includes `api_version`, `applied`, `dry_run`,
`path`, `page_id`, `new_page_rev`, `old_file_rev`, `new_file_rev`,
`created_ids` (entries with `id`, `pointer` and `type`) and `warnings`.
Dry-run reports `applied: false`, `dry_run: true`, `old_file_rev` and
`would_create_count` with `api_version`, `path` and `warnings`.
When the lists exceed `UM_MAX_OUTPUT_BYTES`, the response reports
`truncated: true`, `complete: false`, the list totals and an
`OUTPUT_BUDGET` warning. Every addressable block still receives its ID.

The write uses the shared lock and preserves the existing pages and ZIP
entries. A dirty editor lease or occupied lock can return `WRITE_LOCKED`.
If a concurrent writer changes the file, the command rebuilds from the
latest revision and checks the title and schema again. Further changes
after `UM_MAX_COMMIT_RETRIES` return `WRITE_CONFLICT`.

## Renaming a page

`insum page rename <file.um> --note <id|title> --title <new-title>
--base-note-rev <full-sha256-revision> [--schema <file>] [--dry-run]`
renames an ordinary page and its manifest descriptor atomically. Obtain the
revision from `read`. The title must be nonempty and single-line, the existing
title must match the manifest, and the new title must not collide with another
page. A stale revision is rejected. The first title block must contain plain,
unmarked text. Page and block IDs, remaining blocks, and unrelated ZIP entries
are preserved. Direct `apply` edits that change the derived title are refused;
use this command instead. Dry-run validates without writing.

## Note properties (`props`, read-only)

`insum props <file>` reads the `noteProperty` rows of one page. Without
`--note` the target is the title note of a `.um` container (the first note
in manifest order); `--note <id|title>` resolves like everywhere else; a
`.note` file is always its single document (`--note` is a usage error).

- Each row (one `notePropertyName` + zero or more `notePropertyValue`
  nodes) flattens into one entry per value node with the pair text, the
  node ids and JSON Pointers of both nodes plus the row's own id and
  address (`property_id`, `property_pointer`).
  Values are read as-is: the concatenated inline text, marks ignored, no
  type interpolation (a "list" row repeats the name per value, an empty
  value reads as an empty string).
- A page without `noteProperty` rows is `PROPERTY_NOT_FOUND` (exit 3) with
  a hint that this is a normal state (plain pages and title-v2 pages have
  none) — never a silent empty answer. `--get <name>` matches rows, not
  entries: a name held by exactly one row returns ALL of that row's value
  entries (a list-typed row yields several, deterministically in document
  order), so a list property is never mistaken for a duplicate; a name
  held by several rows is an ambiguity error listing the distinct row
  pointers (no silent first match), and a missed name is the same code.
- Document family versions (`schemaVersion` 2/3/4 in the manifest) are
  application semantics outside the schema artifact: `props` reads the
  nodes that are physically present, whatever the family version.
- The response is one JSON envelope: `api_version`, `path`, `note_id`,
  `note_title`, `note_rev`, `properties`, `complete: true`, `warnings`.

`insum ls --with-properties --with-rev` reuses the same extraction for a
bulk scan: file listings add `note_rev` / `properties` (and
`properties_incomplete: true` when some text was withheld) to each note
descriptor; directory listings add a `note_details` array (`id`,
`note_rev`, `properties`) to notebook entries and the same fields to `.note`
entries. Both flags read and decompress every payload — much slower than
the default listing, which stays byte-identical without them.

## Notes on data fidelity

- `search` matches the visible text of inline text nodes regardless of
  formatting marks, including code marks; the hit remains attributed to the
  block that directly contains that text (a paragraph inside a table cell is
  attributed to that paragraph). Unknown inline node types are preserved verbatim in outputs derived from
  the document and reported as `UNKNOWN_NODE_TYPE` warnings; text behind an
  unknown inline node is withheld (`text_incomplete`) rather than partially
  extracted — search lowers `complete` accordingly, so "zero matches with
  `complete: true`" stays a trustworthy absence proof.
- Annotated projection: document text containing the comment-opener sequence
  `<!--` is neutralized to `<! --` so it cannot forge CLI anchors or markers;
  inside tables, row/cell/paragraph anchors are emitted inline within the
  cells, and anything unrenderable in a cell is marked explicitly.
- Compact projection (`read --format compact`): the same rendering pipeline
  with anchors off — the page carries no HTML comment at all. Truncation and
  projection losses stay explicit (§3.5) as visible text markers with the
  same `um:` payload: `[um:incomplete next_cursor="..."]`,
  `[um:oversized-block pointer="..." budget="..."]`, `[um:unrendered ...]`,
  `[um:unrendered-inline type="..."]`, `[um:unrendered-marks="..."]`. Because
  these markers are visible text, document text carrying their opener is
  neutralized the same way the `<!--` opener is: a `[um:` sequence in
  document-sourced text becomes `[ um:` (readable, visibly altered,
  impossible to reassemble without editing) — in headings, paragraphs,
  code blocks, mermaid and table cells alike; a forgery split across
  adjacent text nodes is neutralized as the composed run. The CLI's own
  markers are composed directly and never pass through the neutralizer.
  In `annotated` (and `compact --with-anchors`) the text-marker opener is
  inert — document `[um:` text stays byte-identical there. Like `annotated`,
  compact is a read-only view with no parser and is never fed to `apply`;
  exact reading is JSON.
- No read command (`ls`, `search`, `tree`, `block get`, `read`, `validate`,
  `schema`, `history`, `props`) modifies input files, creates temp files,
  executes document content, or performs network access. The write commands
  (`migrate-ids`, `apply`) are covered by the stage-C and stage-D sections
  above.

`insum create --props` accepts a JSON object mapping nonempty property names
to string values. The object defaults to `{}`; duplicate names, non-string
values and invalid JSON are rejected before a destination is written.

## Installing the HTML renderer

`insum install render-kit [version]` downloads and verifies the exact npm
renderer kit, defaulting to the version and integrity pinned by the CLI.
The installer requires compatible Node.js, validates the package and its
contracts, and activates the verified kit atomically. HTML export uses that
local kit without network access. Older renderer directories beside the
executable remain usable when no kit is installed. See
[renderer-kit.md](renderer-kit.md) for storage, trust and browser requirements.
