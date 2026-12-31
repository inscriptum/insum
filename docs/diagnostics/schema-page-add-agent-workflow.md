# Plain page creation: schema discovery and validation

Investigation, 2026-12-31. This document records observed behavior and proposed
follow-up; it does not authorize changes to the CLI or managed instructions.

The [captured CLI responses](schema-page-add-evidence.json) include the exact
input, output envelopes, exit codes, before/after page revisions, schema
metadata and dry-run hashes. They record one local execution; another vault
may resolve a different artifact. Machine-local paths have been replaced with
`<VAULT>`, `<SOURCE>`, and `<TEMP>` placeholders.

## Finding

The creation path works for a known simple document, but an agent cannot
reliably discover the current plain root from `insum schema --type` and cannot
see the validation capability in `page add` responses. The artifact used below
reports `validation_capability: partial`. An empty operation warning array does
not establish full ProseMirror or editor parity.

Both the installed CLI and the current master build report `0.1.1`. In the
vault, `insum schema` identified plugin 0.25.0, source `plugin-runtime`, a
verified `sha256:12688d262f9819a4409f316aff4370044b936699a5777f46e9ae93ca3308c370`
artifact and partial validation. `insum schema --type noteDoc` and `--type
plainDoc` both returned `UNSUPPORTED_NODE_TYPE`; its available list included
`titleDoc`. `page add --help` specifies `noteDoc` input. This is not evidence
that `noteDoc` input is rejected: in the trial below it is accepted and
converted to `plainDoc`.

The cause is visible in the code and artifact: `commands/schema.rs` looks only
at `artifact.nodes` (currently the title profile), while `page::prepare_page`
selects `profiles.plain` and rewrites the input root to `plainDoc`. The same
artifact contains `profiles.note`, `profiles.plain`, and `profiles.title`, but
`schema --type` does not expose that selection or the plain root example.

## Reproduction on a disposable copy

Use an existing notebook copy and the actual artifact path; do not use this
example against production data. The schema's separate report must be checked
for its actual source, hash and capability.

```sh
insum schema --schema "$SCHEMA"
insum schema --schema "$SCHEMA" --type paragraph
# Each root query is expected to return UNSUPPORTED_NODE_TYPE (exit 6).
insum schema --schema "$SCHEMA" --type noteDoc || test "$?" -eq 6
insum schema --schema "$SCHEMA" --type plainDoc || test "$?" -eq 6
cat > page.json <<'JSON'
{"type":"noteDoc","content":[{"type":"paragraph","content":[{"type":"text","text":"Conclusion"}]}]}
JSON
insum page add "$COPY" --input page.json --schema "$SCHEMA" --dry-run
insum page add "$COPY" --input page.json --schema "$SCHEMA"
insum read "$COPY" --note Conclusion --format json
insum validate "$COPY" --schema "$SCHEMA"
```

Using a copy of `DEVELOPMENT/insum-cli/issues/um-create.um` and the artifact
above, the main run used a `plainDoc` heading and paragraph: dry-run left its
SHA-256 unchanged, commit added the page, and read preserved `Диагностика 🌿`.
All three prior page revisions were unchanged. A second one-paragraph `noteDoc`
trial also succeeded and was read back as `plainDoc` with `Conclusion`. The created page had no schema warnings on separate
`validate`; the old pages retained their pre-existing `SCHEMA_FAMILY_UNCOVERED`
warnings; the title page also retained `SCHEMA_NODE_LEGACY` warnings. `validate` returned valid at schema level,
with artifact capability partial. Both `page add` responses contained
`warnings: []`, no schema provenance or capability, and no completeness flags.
This omission is recorded as `page-add-partial-validation-silent` in CLI
feedback. Reproduce with the current binary and artifact; do not generalize to
other artifact versions without checking them.

## Proposed follow-up for the CLI owner

1. Expose profile selection and root examples in `insum schema`: an agent can
   request the plain profile, retrieve its `plainDoc` root and node forms, and
   distinguish unavailable profiles from unavailable nodes. Check legacy
   artifacts without profiles and report the chosen source/hash.
2. Update `page add --help` and documentation to describe both accepted input
   roots and the stored root selected by the effective profile. Add tests for
   current profile and legacy fallback behavior.
3. Report effective source, hash and validation capability in both dry-run and
   commit responses; explicitly warn when validation is partial. Test the
   response and maintain the existing no-write guarantees on refusal and dry-run.

The first two address discovery; the third addresses the separate loss of
validation-boundary information. Agent instructions should be revised only
through their own governance process after the CLI behavior is agreed.
