# schema-tests/

Differential corpus (§4.8): proves that the Rust validator agrees with the
real prosemirror-model on the artifact contract.

- `generator/` — TypeScript harness. Builds a real `prosemirror-model`
  Schema from the schema artifact (the plugin's runtime schema snapshot —
  the single source of truth), generates valid documents and targeted
  mutations, and records the verdict of the REAL library
  (`Node.fromJSON` + `Node.check`) for every case. Deterministic:
  fixed seed, no wall clock; re-running with the same artifact must
  produce a byte-identical corpus. Requires node >= 23.6 (type stripping).
- `fixtures/corpus.jsonl` — the committed corpus: one case per line,
  `{id, category, doc, expected}` where `expected` is the verdict
  prosemirror-model computed at generation time.

Gate: `crates/insum-cli/tests/corpus_gate.rs` replays the corpus through
`insum-core` and fails on any unexplained divergence. Scope rules the
generator enforces (documented in `generator.ts`): noteDoc roots lead with
`noteTitle` (the artifact's content rule covers the title family only) and
`attrs` are plain objects (PM ignores other shapes; the structural
contract rejects them — both are outside the §15.4 coverage list).

Run locally: `cd schema-tests/generator && npm install && npm run generate`,
then `cargo test --test corpus_gate`.

## Artifact drift audit

`crates/insum-cli/tests/schema_compat.rs` is a committed, network-free check
of pinned artifacts. Its provenance is explicit in the fixture names and
test: `fixtures/plugin-generated-0.19.0.json` came from the plugin generator
at HEAD on 2026-12-02; `fixtures/plugin-runtime-0.18.0.json` was copied from
the plugin workspace's generated runtime `schema.json`; `../schema/`
contains the bundled 0.14.1 fallback. The test verifies each self-hash,
schema version, validation capability, node and mark counts, then compares
all artifact fields except `plugin_version` (excluded from the fingerprint by
contract). Run it with `cargo test -p insum-cli --test schema_compat`.

To audit each plugin build, have plugin CI provide the generated artifact as
a job artifact (for example, `$RUNNER_TEMP/schema.json`), check out the `insum`
repository at the revision under test, then run this exact gate command:

```sh
INSUM_SCHEMA_CANDIDATE="$RUNNER_TEMP/schema.json" \
  cargo test --manifest-path "$INSUM_CHECKOUT/Cargo.toml" \
  -p insum-cli --test schema_compat
```

`INSUM_SCHEMA_CANDIDATE` is read by the committed Rust test; it does not
require a neighboring plugin checkout. The test checks the candidate's
self-hash and compares every field except `plugin_version` with pinned
runtime and bundled artifacts, so semantic drift fails even when the
candidate has a freshly recomputed hash. It also tests that changing only
`plugin_version` passes. The ordinary `cargo test --workspace` runs the
pinned compatibility check and the differential corpus gate without any
external artifact.
