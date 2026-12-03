//! `migrate-ids` engine (§7.2, stage C): assign guaranteed block IDs to a
//! note and stamp the `features.block_ids` marker (§4.6). Business logic
//! lives here; the CLI only shapes input/output.
//!
//! The write path is transactional: plan → lock → revision recheck →
//! atomic container rewrite (untouched ZIP entries are copied raw,
//! byte-identical) → release. Dry-run never touches the file and its
//! preview IDs may differ from the commit IDs (§7.2).

use std::collections::{BTreeSet, HashMap};
use std::io::Write as _;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::commit::{
    StagedFile, after_source_check, ensure_writable_source, payload_bytes,
    pre_replace_verification, revision_mismatch, rewrite_um_entries,
};
use crate::container::{NoteFile, UmContainer, note_rev_for_file_bytes};
use crate::error::{ErrorCode, UmError};
use crate::limits::Limits;
use crate::lock::{LockConfig, acquire_write_lock, check_sidecar_name_fits};
use crate::model::note_title;
use crate::pointer;
use crate::schema::SchemaSource;

/// ID grammar from the artifact's `id_rules` (§4.4, §4.7 — never hardcoded
/// in Rust). `Clone` lets `apply` share one parsed set of rules between the
/// engine and the ID generator.
#[derive(Clone)]
pub struct IdRules {
    pattern: regex::Regex,
    recommended_length: usize,
    attrs_key: String,
}

impl IdRules {
    /// Parse `id_rules` out of the resolved artifact. A runtime artifact
    /// without usable rules is damaged for migration purposes.
    pub fn from_artifact(artifact: &crate::schema::SchemaArtifact) -> Result<Self, UmError> {
        let rules = artifact
            .raw
            .get("id_rules")
            .filter(|rules| rules.is_object())
            .ok_or_else(|| {
                UmError::new(
                    ErrorCode::SchemaArtifactInvalid,
                    "the schema artifact carries no id_rules; block ID migration cannot run",
                )
                .with_hint("Refresh the plugin runtime artifact (`insum schema` shows its source).")
            })?;
        let pattern_src = rules
            .get("pattern")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .ok_or_else(|| {
                UmError::new(
                    ErrorCode::SchemaArtifactInvalid,
                    "id_rules.pattern is missing or empty",
                )
            })?;
        let pattern = regex::Regex::new(pattern_src).map_err(|err| {
            UmError::new(
                ErrorCode::SchemaArtifactInvalid,
                format!("id_rules.pattern {pattern_src:?} does not compile: {err}"),
            )
        })?;
        let recommended_length = rules
            .get("recommended_length")
            .and_then(Value::as_u64)
            .unwrap_or(10) as usize;
        if !(8..=12).contains(&recommended_length) {
            return Err(UmError::new(
                ErrorCode::SchemaArtifactInvalid,
                format!(
                    "id_rules.recommended_length {recommended_length} is outside the 8..12 grammar"
                ),
            ));
        }
        let attrs_key = rules
            .get("attrs_key")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .unwrap_or("id")
            .to_owned();
        Ok(Self {
            pattern,
            recommended_length,
            attrs_key,
        })
    }

    /// The attr key the artifact stores block IDs under (§4.4 — `attrs.id`).
    pub fn attrs_key(&self) -> &str {
        &self.attrs_key
    }
}

/// Random ID generation per §4.4: cryptographically random, grammar-checked,
/// collision-checked within the note.
pub struct IdGenerator {
    rules: IdRules,
}

/// Attempts per generated id before the generator declares the artifact's
/// pattern unsatisfiable (m-1): a satisfiable-but-rare pattern keeps
/// retrying, an impossible one fails deterministically instead of stamping
/// an id outside the grammar.
const MAX_ID_ATTEMPTS: u32 = 1000;

impl IdGenerator {
    pub fn new(rules: IdRules) -> Self {
        Self { rules }
    }

    /// Generate an ID that satisfies the artifact pattern and is not in
    /// `used`. Every candidate is checked against the pattern (m-1 — a
    /// release build must never stamp an id outside the artifact grammar);
    /// collisions and grammar misses both retry, up to [`MAX_ID_ATTEMPTS`].
    pub fn generate(&self, used: &mut BTreeSet<String>) -> Result<String, UmError> {
        for _ in 0..MAX_ID_ATTEMPTS {
            let id = self.generate_once();
            if !self.rules.pattern.is_match(&id) {
                continue;
            }
            if used.insert(id.clone()) {
                return Ok(id);
            }
        }
        Err(UmError::new(
            ErrorCode::SchemaArtifactInvalid,
            format!(
                "id_rules.pattern rejected {} generator attempts; the artifact grammar cannot be satisfied by the generator",
                MAX_ID_ATTEMPTS
            ),
        )
        .with_hint(
            "The artifact is generated by the plugin in its own directory; regenerate it by reloading the plugin.",
        ))
    }

    fn generate_once(&self) -> String {
        // rand 0.9 — cryptographically secure source (OsRng-backed); the
        // pattern check happens per candidate in generate() (m-1)
        use rand::Rng;
        let alphabet: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
        let mut id = String::with_capacity(self.rules.recommended_length);
        while id.len() < self.rules.recommended_length {
            let byte = rand::rng().random_range(0..alphabet.len());
            id.push(alphabet[byte] as char);
        }
        id
    }
}

/// One addressable block scheduled for an ID change.
pub struct MigrateChange {
    pub pointer: String,
    pub old_id: Option<String>,
    pub new_id: String,
    pub node_type: String,
}

/// Per-note migration outcome.
pub struct MigrateNotePlan {
    pub note_id: Option<String>,
    pub note_title: Option<String>,
    pub note_rev: String,
    pub missing_ids: u32,
    pub duplicate_ids: u32,
    pub invalid_ids: u32,
    pub changes: Vec<MigrateChange>,
}

impl MigrateNotePlan {
    pub fn change_count(&self) -> u32 {
        self.missing_ids + self.duplicate_ids + self.invalid_ids
    }

    pub fn to_json(&self) -> Value {
        json!({
            "note_id": self.note_id.clone(),
            "note_title": self.note_title.clone(),
            "note_rev": self.note_rev,
            "missing_ids": self.missing_ids,
            "duplicate_ids": self.duplicate_ids,
            "invalid_ids": self.invalid_ids,
            "changes": self.changes.iter().map(|c| json!({
                "pointer": c.pointer,
                "old_id": c.old_id.clone(),
                "new_id": c.new_id,
                "type": c.node_type,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Addressable node types come from the artifact (`addressable: true`) —
/// never from a hardcoded Rust list (§4.7).
use crate::schema::addressable_types;

/// Set the planned `attrs.id` values on a document. The pointers are the
/// same the plan was built with; unknown fields stay untouched (§12). A
/// node whose `attrs` exists but is not an object is corrupted input —
/// returned as an error, never silently skipped (the marker must not lie).
pub(crate) fn apply_ids(
    doc: &mut Value,
    plan: &[MigrateChange],
    attrs_key: &str,
) -> Result<(), UmError> {
    let by_pointer: HashMap<&str, &str> = plan
        .iter()
        .map(|c| (c.pointer.as_str(), c.new_id.as_str()))
        .collect();
    fn set_ids(
        node: &mut Value,
        pointer: &str,
        by_pointer: &HashMap<&str, &str>,
        attrs_key: &str,
    ) -> Result<(), UmError> {
        let object = match node.as_object_mut() {
            Some(object) => object,
            None => return Ok(()),
        };
        if let Some(new_id) = by_pointer.get(pointer) {
            match object.get_mut("attrs") {
                None => {
                    object.insert("attrs".to_owned(), json!({ attrs_key: new_id }));
                }
                Some(Value::Object(attrs_map)) => {
                    attrs_map.insert(attrs_key.to_owned(), Value::String((*new_id).to_owned()));
                }
                Some(other) => {
                    return Err(UmError::new(
                        ErrorCode::NoteDocInvalid,
                        format!(
                            "node at {pointer} has a non-object attrs ({other}); fix the data first"
                        ),
                    ));
                }
            }
        }
        if let Some(content) = object.get_mut("content").and_then(Value::as_array_mut) {
            for (index, child) in content.iter_mut().enumerate() {
                set_ids(
                    child,
                    &format!("{pointer}/content/{index}"),
                    by_pointer,
                    attrs_key,
                )?;
            }
        }
        Ok(())
    }
    // the plan points at top-level blocks as /content/<i>
    if let Some(content) = doc.get_mut("content").and_then(Value::as_array_mut) {
        for (index, child) in content.iter_mut().enumerate() {
            set_ids(child, &format!("/content/{index}"), &by_pointer, attrs_key)?;
        }
    }
    // the plan and the document must agree — every planned id is present,
    // none silently skipped (the marker must not lie, §4.6)
    for change in plan {
        let actual = pointer::resolve(doc, &change.pointer)
            .ok()
            .and_then(|node| node.get("attrs").and_then(|attrs| attrs.get(attrs_key)))
            .and_then(Value::as_str);
        if actual != Some(change.new_id.as_str()) {
            return Err(UmError::internal(format!(
                "post-apply check failed: block at {} does not carry the planned id",
                change.pointer
            )));
        }
    }
    Ok(())
}

/// Plan one note: walk blocks in document order, keep the first valid unique
/// ID, schedule new IDs for missing/duplicate/invalid ones. All valid ids
/// are collected in a pre-pass, so generated ids can never collide with a
/// valid id later in the document. A node whose `attrs` exists but is not
/// an object fails the note (§4.4: every addressable block MUST carry an
/// id; the marker must not lie).
pub fn plan_note(
    doc: &Value,
    note_id: Option<String>,
    manifest_title: Option<&str>,
    note_rev: String,
    addressable: &BTreeSet<String>,
    generator: &IdGenerator,
    attrs_key: &str,
) -> Result<MigrateNotePlan, UmError> {
    fn check_attrs(node: &Value, pointer: &str) -> Result<(), UmError> {
        if let Some(attrs) = node.get("attrs")
            && !attrs.is_object()
        {
            return Err(UmError::new(
                ErrorCode::NoteDocInvalid,
                format!("node at {pointer} has a non-object attrs; fix the data before migration"),
            ));
        }
        Ok(())
    }
    fn walk_shapes(node: &Value, pointer: &str) -> Result<(), UmError> {
        check_attrs(node, pointer)?;
        if let Some(children) = node.get("content").and_then(Value::as_array) {
            for (index, child) in children.iter().enumerate() {
                walk_shapes(child, &format!("{pointer}/content/{index}"))?;
            }
        }
        Ok(())
    }
    // the document must not carry non-object attrs anywhere the plan might
    // touch — refuse before planning instead of lying with the marker
    walk_shapes(doc, "")?;

    // pre-pass: every valid id in the note joins the used set, whether it
    // comes before or after the block being planned
    let mut used: BTreeSet<String> = BTreeSet::new();
    fn collect_valid(
        node: &Value,
        pattern: &regex::Regex,
        attrs_key: &str,
        used: &mut BTreeSet<String>,
    ) {
        if let Some(id) = node
            .get("attrs")
            .and_then(|attrs| attrs.get(attrs_key))
            .and_then(Value::as_str)
            .filter(|id| pattern.is_match(id))
        {
            used.insert(id.to_owned());
        }
        if let Some(children) = node.get("content").and_then(Value::as_array) {
            for child in children {
                collect_valid(child, pattern, attrs_key, used);
            }
        }
    }
    collect_valid(doc, &generator.rules.pattern, attrs_key, &mut used);

    let mut plan = MigrateNotePlan {
        note_id,
        note_title: note_title(manifest_title, doc),
        note_rev,
        missing_ids: 0,
        duplicate_ids: 0,
        invalid_ids: 0,
        changes: Vec::new(),
    };
    // ids already consumed by an earlier duplicate/invalid replacement join
    // the used set through generate(); the first valid duplicate keeps its id
    let mut kept: BTreeSet<String> = BTreeSet::new();
    #[allow(clippy::too_many_arguments)]
    fn walk(
        node: &Value,
        pointer: String,
        addressable: &BTreeSet<String>,
        generator: &IdGenerator,
        attrs_key: &str,
        used: &mut BTreeSet<String>,
        kept: &mut BTreeSet<String>,
        plan: &mut MigrateNotePlan,
    ) -> Result<(), UmError> {
        let object = match node.as_object() {
            Some(object) => object,
            None => return Ok(()),
        };
        let node_type = object.get("type").and_then(Value::as_str).unwrap_or("");
        if addressable.contains(node_type) {
            let existing = object
                .get("attrs")
                .and_then(|attrs| attrs.get(attrs_key))
                .and_then(Value::as_str)
                .map(str::to_owned);
            match existing {
                None => {
                    plan.missing_ids += 1;
                    let new_id = generator.generate(used)?;
                    plan.changes.push(MigrateChange {
                        pointer: pointer.clone(),
                        old_id: None,
                        new_id,
                        node_type: node_type.to_owned(),
                    });
                }
                Some(old_id) if !generator.rules.pattern.is_match(&old_id) => {
                    plan.invalid_ids += 1;
                    let new_id = generator.generate(used)?;
                    plan.changes.push(MigrateChange {
                        pointer: pointer.clone(),
                        old_id: Some(old_id),
                        new_id,
                        node_type: node_type.to_owned(),
                    });
                }
                Some(old_id) if kept.contains(&old_id) => {
                    plan.duplicate_ids += 1;
                    let new_id = generator.generate(used)?;
                    plan.changes.push(MigrateChange {
                        pointer: pointer.clone(),
                        old_id: Some(old_id),
                        new_id,
                        node_type: node_type.to_owned(),
                    });
                }
                Some(old_id) => {
                    kept.insert(old_id);
                }
            }
        }
        if let Some(children) = object.get("content").and_then(Value::as_array) {
            for (index, child) in children.iter().enumerate() {
                walk(
                    child,
                    format!("{pointer}/content/{index}"),
                    addressable,
                    generator,
                    attrs_key,
                    used,
                    kept,
                    plan,
                )?;
            }
        }
        Ok(())
    }
    if let Some(content) = doc.get("content").and_then(Value::as_array) {
        for (index, node) in content.iter().enumerate() {
            walk(
                node,
                format!("/content/{index}"),
                addressable,
                generator,
                attrs_key,
                &mut used,
                &mut kept,
                &mut plan,
            )?;
        }
    }
    Ok(plan)
}

/// The marker may only be stamped from a plugin-runtime or explicit
/// artifact that passes the hash check (§4.6: bundled fallback is never
/// evidence that writing is allowed).
fn marker_rejection(resolved_source: SchemaSource, hash_verified: bool) -> Result<(), UmError> {
    if resolved_source == SchemaSource::BundledFallback {
        return Err(UmError::new(
            ErrorCode::SchemaUnavailable,
            "only the bundled fallback schema is applicable here; migration refuses to write without the plugin runtime artifact",
        )
        .with_hint("Run inside the vault (the plugin runtime artifact is found next to the plugin), or pass the artifact explicitly with --schema."));
    }
    if !hash_verified {
        return Err(UmError::new(
            ErrorCode::SchemaMismatch,
            "the schema artifact failed the hash check; migration refuses to stamp the marker",
        )
        .with_hint(
            "Re-open the document in Obsidian so the plugin regenerates the runtime artifact.",
        ));
    }
    Ok(())
}

/// Resolve a schema artifact for a write (explicit → vault rule → refused
/// bundled fallback). The vault walk starts at the target file's directory —
/// §4.7 resolves the artifact "for the vault containing the target file", so
/// the artifact is found even when the command runs from outside the vault,
/// and an artifact of the *calling* directory is never stamped into a foreign
/// vault (M-6; `validate` walks from `file.parent()` the same way). Dry-run
/// and commit resolve once here — plan == commit.
fn resolve_for_write(
    path: &Path,
    schema: Option<&Path>,
    limits: &Limits,
) -> Result<crate::schema::ResolvedSchema, UmError> {
    let start = path.parent().unwrap_or_else(|| Path::new("."));
    let resolved = crate::schema::resolve(schema, start, limits)?;
    marker_rejection(resolved.source, resolved.hash_verified)?;
    Ok(resolved)
}

/// The change report is budgeted like every other command's output (§5.5):
/// note plans are appended whole while they fit `UM_MAX_OUTPUT_BYTES`, and
/// an incomplete report says so explicitly (§6.5 — silent truncation is
/// forbidden). A tree-style cursor does not fit this command: the commit is
/// one transaction, so a second page could not reproduce the remaining
/// mappings from an already-migrated file. The operation itself always
/// covers every selected note; only the report can be partial.
struct Report {
    notes: Vec<Value>,
    notes_total: usize,
    truncated: bool,
}

/// Post-write growth of a committed note plan (D-1): commit_um adds the
/// additive `new_note_rev` field — `"new_note_rev":"sha256:"` + 64 hex +
/// quotes, colon and comma ≈ 89 bytes — to every reported note AFTER the
/// plans are budgeted. Each note of a commit report reserves this much, so
/// the budget holds for the bytes that are finally emitted (§6.5).
const COMMIT_NOTE_RESERVE: usize = 96;

/// The OUTPUT_BUDGET warning message, split by the response mode (D-2).
/// One source for the real response and for the envelope skeleton the
/// budget measures over — the two cannot drift apart (D-1).
///
/// A dry-run report (and the no-op rerun, `written: false`) describes a
/// file that was not modified: the remainder is re-derivable from the same
/// file with `--note <id>` filters. A COMMITTED report cannot be — the
/// file is already migrated, a repeated `--note` rerun answers an empty
/// no-op (`changes: []`, `written: false`) — so the warning points to
/// where the stamped ids are readable and to the pre-commit copy that
/// holds the old ids.
fn truncation_warning_message(returned: usize, total: usize, committed: bool) -> String {
    if committed {
        format!(
            "the change report holds {returned} of {total} note plans to fit the output budget; the write itself covered every selected note — the stamped ids are readable with `insum tree <file> --note <id>` (or `insum read`), and the old-to-new mapping per pointer is recoverable from the pre-commit copy (git)"
        )
    } else {
        format!(
            "the change report holds {returned} of {total} note plans to fit the output budget; the operation itself covers every selected note — pass --note <id> filters to inspect the remainder"
        )
    }
}

/// The envelope overhead of the FINAL response, measured over a skeleton
/// that carries every field any branch can emit (with empty `notes`): the
/// fixed fields, the real path, the truncation block (the worst case — it
/// disappears when the report fits) and the post-write fields of a commit
/// (`written`, `file_rev`, D-1). Only the integer widths of the counts can
/// differ from the real response — a few bytes, covered by the margin.
fn envelope_overhead(path: &Path) -> usize {
    let skeleton = json!({
        "api_version": 1,
        "dry_run": false,
        "path": path.display().to_string(),
        "notes": [],
        "complete": false,
        "truncated": true,
        "notes_total": 0,
        "notes_returned": 0,
        "written": true,
        "file_rev": format!("sha256:{}", "0".repeat(64)),
        "would_write": true,
        "warnings": [{
            "code": "OUTPUT_BUDGET",
            // the skeleton measures the LONGEST variant (the committed one,
            // D-2) — the budget must hold for whichever mode is emitted
            "message": truncation_warning_message(0, 0, true),
        }],
    });
    // +16 covers the digit-width growth of the real counts against the
    // skeleton's zeros
    serde_json::to_string(&skeleton).map_or(1024, |s| s.len() + 16)
}

/// Build the report over all plans; the first note plan is emitted whole
/// even above the budget (documented exception, same rule as `tree`'s
/// oversized block) — a response must at least name what it did. `commit`
/// reserves the per-note post-write growth (D-1): the commit adds
/// `new_note_rev` after this pass, and the budget must hold for the final
/// bytes. The measure/fit rule itself is the shared output-budget
/// primitive (`crate::budget`, CON-7); only the reserve and the report
/// shape stay migrate-specific.
fn budgeted_report(
    plans: &[MigrateNotePlan],
    limits: &Limits,
    path: &Path,
    commit: bool,
) -> Report {
    let reserve = if commit {
        plans.len().saturating_mul(COMMIT_NOTE_RESERVE)
    } else {
        0
    };
    // WHY: the pre-consolidation fit counter charged len+2 per note plan
    // (serialized bytes, comma, plus one conservative byte); the shared
    // `budget::fit` charges len+1. Charging one byte per plan here keeps the
    // truncation threshold never looser than before: a report that keeps
    // every plan decides on the same bytes as the old counter (the reserve
    // is fully spent), while a truncated report charges the full
    // plans.len() reserve against fewer kept entries — mid-list the
    // boundary can sit slightly earlier, but it never loosens.
    let legacy_fit_reserve = plans.len();
    let mut budget = crate::budget::OutputBudget::new(
        limits.output_bytes(None),
        envelope_overhead(path) + reserve + legacy_fit_reserve,
    );
    let entries: Vec<Value> = plans.iter().map(|plan| plan.to_json()).collect();
    let (notes, dropped) = budget.fit(&entries);
    Report {
        notes,
        notes_total: plans.len(),
        truncated: dropped > 0,
    }
}

/// Declare the incompleteness on a response that carries a partial report:
/// `truncated: true`, the counts, and a warning with the reason and — mode
/// aware (D-2) — the way to the remainder (§6.5). `complete` is already
/// set at construction; `committed` marks a response whose file was
/// actually written.
fn apply_report_truncation(response: &mut Value, report: &Report, committed: bool) {
    response["truncated"] = json!(true);
    response["notes_total"] = json!(report.notes_total);
    response["notes_returned"] = json!(report.notes.len());
    crate::budget::push_warning(
        response,
        json!({
            "code": "OUTPUT_BUDGET",
            "message": truncation_warning_message(report.notes.len(), report.notes_total, committed),
        }),
    );
}

/// Reject ambiguous manifest descriptors before migration selects by path.
fn ensure_unique_payload_paths(
    descriptors: &[crate::model::NoteDescriptor],
) -> Result<(), UmError> {
    let mut payload_paths = std::collections::HashSet::with_capacity(descriptors.len());
    for descriptor in descriptors {
        if !payload_paths.insert(descriptor.path.as_str()) {
            return Err(UmError::new(
                ErrorCode::ManifestInvalid,
                format!(
                    "cannot migrate: multiple note descriptors refer to payload path {:?}",
                    descriptor.path
                ),
            ));
        }
    }
    Ok(())
}

/// Response of `migrate-ids` on a `.um` container (§7.2).
pub fn migrate_um(
    path: &Path,
    filters: Option<&[String]>,
    schema: Option<&Path>,
    dry_run: bool,
    limits: &Limits,
) -> Result<Value, UmError> {
    // §9.3: a symlink or non-regular source is refused before any work —
    // dry-run and commit refuse alike (plan == commit)
    ensure_writable_source(path)?;
    let resolved = resolve_for_write(path, schema, limits)?;
    let meta = SchemaMeta {
        id: resolved.artifact.schema_id.clone(),
        schema_version: resolved.artifact.schema_version,
        schema_hash: resolved.artifact.schema_hash.clone(),
    };
    let addressable = addressable_types(&resolved.artifact);
    let generator = IdGenerator::new(IdRules::from_artifact(&resolved.artifact)?);

    let mut container = after_source_check(path, UmContainer::open(path, limits))?;
    let file_rev_before = container.file_rev()?;

    // A payload path is the migration write identity. Shared paths make
    // manifest descriptors ambiguous for planning and staged validation, so
    // refuse migration while keeping ordinary container reads available.
    ensure_unique_payload_paths(&container.manifest.notes)?;

    // selection: note ids/titles (--note repeats) or every note needing
    // migration. A payload path is the descriptor identity: duplicate note
    // ids are permitted, so deduplicating by id would silently skip a
    // distinct page selected by its title. Repeated filters for the same
    // payload still select it once (m-7).
    let selected: Vec<crate::model::NoteDescriptor> = match filters {
        Some(filters) => {
            let mut seen: BTreeSet<String> = BTreeSet::new();
            let mut out = Vec::new();
            for filter in filters {
                let descriptor = container.resolve_note(filter)?;
                if seen.insert(descriptor.path.clone()) {
                    out.push(descriptor.clone());
                }
            }
            out
        }
        None => container.notes_in_order().into_iter().cloned().collect(),
    };

    // plan every selected note; a marked note with nothing to fix is a no-op
    let attrs_key = IdRules::from_artifact(&resolved.artifact)?.attrs_key;
    let mut plans: Vec<MigrateNotePlan> = Vec::new();
    for descriptor in &selected {
        let parsed = container.read_note_with_rev(descriptor, limits)?;
        let plan = plan_note(
            &parsed.note.doc,
            Some(descriptor.id.clone()),
            descriptor.title.as_deref(),
            parsed.note_rev,
            &addressable,
            &generator,
            &attrs_key,
        )?;
        // plan == commit: the dry-run must show the same refusal the commit
        // would produce, so the planned document is validated here with the
        // same shared check the pre-commit validation runs (B-1)
        let mut planned_doc = parsed.note.doc.clone();
        apply_ids(&mut planned_doc, &plan.changes, &attrs_key)?;
        // plan == commit (D-4): the commit stamps the marker through
        // stamp_manifest, which refuses a non-object `features` field — the
        // dry-run refuses here with the same code and message, before any
        // work happens
        if let Some(features) = &descriptor.features
            && !features.is_object()
        {
            return Err(broken_features_error(&descriptor.id));
        }
        validate_migrated_doc(
            &descriptor.id,
            &planned_doc,
            &plan,
            &addressable,
            &attrs_key,
            limits,
        )?;
        plans.push(plan);
    }
    // a note without the marker is written even when its ids are complete:
    // the marker records the verification itself (§4.6)
    let would_write = plans
        .iter()
        .zip(selected.iter())
        .any(|(plan, descriptor)| plan.change_count() > 0 || !descriptor.block_ids_enabled());
    // plan == commit (R3COR-1, gated by R4SEC-1): the write lock sidecar is
    // named after the target (§9.2 — a cross-tool contract with the plugin,
    // so there is no fallback name), so a run that would take the lock
    // refuses here with the same error the lock phase produces. A no-op run
    // (would_write:false) exits before acquire_write_lock and never touches
    // the sidecar — it keeps the pre-R3COR-1 green answer for long names.
    // The gate sits after the plan: shape/plan errors of the plan phase
    // keep their deterministic order, identical in dry-run and commit.
    // acquire_write_lock re-runs the check, so the write paths keep the
    // refusal even without this call.
    if would_write {
        check_sidecar_name_fits(path)?;
    }
    // the report is budgeted over the FINAL response shape (D-1): a commit
    // adds the post-write `new_note_rev` to every reported note after this
    // pass, so each note reserves that growth
    let report = budgeted_report(&plans, limits, path, !dry_run && would_write);

    if dry_run {
        let mut response = json!({
            "api_version": 1,
            "dry_run": true,
            "path": path.display().to_string(),
            "notes": report.notes,
            "complete": !report.truncated,
            "would_write": would_write,
        });
        if report.truncated {
            // the file was not touched: the remainder is reachable with
            // --note filters (D-2)
            apply_report_truncation(&mut response, &report, false);
        }
        return Ok(response);
    }

    if !would_write {
        let mut response = json!({
            "api_version": 1,
            "dry_run": false,
            "path": path.display().to_string(),
            "notes": report.notes,
            "complete": !report.truncated,
            "written": false,
            "file_rev": file_rev_before,
        });
        if report.truncated {
            // written:false — the file was not touched: the remainder is
            // reachable with --note filters (D-2)
            apply_report_truncation(&mut response, &report, false);
        }
        return Ok(response);
    }

    // transactional commit: lock → recheck → rewrite → validate → release
    let lock = acquire_write_lock(path, "migrate-ids", &LockConfig::defaults())?;
    // released on success and on error (lock-protocol): a secondary release
    // failure must not mask the primary outcome
    let outcome = commit_um(
        path,
        &mut container,
        &selected,
        &plans,
        &report,
        &meta,
        &attrs_key,
        &addressable,
        limits,
    );
    match outcome {
        Ok(value) => {
            // best-effort (m-4): a release failure must not turn the already
            // successful write into an IO_ERROR; stale recovery covers a
            // leftover sidecar
            let _ = lock.release();
            Ok(value)
        }
        Err(err) => {
            let _ = lock.release();
            Err(err)
        }
    }
}

/// The post-migration document must satisfy the contract the marker vouches
/// for (§10.1): every planned id present at its pointer, ids unique per
/// note, grammar-valid, and required for artifact-addressable types only
/// (§4.7 — the id-required universe is the same one `plan_note` schedules
/// against). Dry-run runs this on the planned copy of the document; commit
/// runs it on the rewritten container — one shared implementation keeps
/// `dry-run == commit`.
fn validate_migrated_doc(
    note: &str,
    doc: &Value,
    plan: &MigrateNotePlan,
    addressable: &BTreeSet<String>,
    attrs_key: &str,
    limits: &Limits,
) -> Result<(), UmError> {
    for change in &plan.changes {
        let actual = pointer::resolve(doc, &change.pointer)
            .ok()
            .and_then(|node| {
                node.get("attrs")
                    .and_then(|attrs| attrs.get(attrs_key))
                    .and_then(Value::as_str)
            });
        if actual != Some(change.new_id.as_str()) {
            return Err(UmError::internal(format!(
                "note {note:?} does not carry the planned id at {}",
                change.pointer
            )));
        }
    }
    // ids unique within the note
    let mut ids: Vec<String> = Vec::new();
    fn collect(node: &Value, attrs_key: &str, ids: &mut Vec<String>) {
        if let Some(id) = node
            .get("attrs")
            .and_then(|attrs| attrs.get(attrs_key))
            .and_then(Value::as_str)
        {
            ids.push(id.to_owned());
        }
        if let Some(children) = node.get("content").and_then(Value::as_array) {
            for child in children {
                collect(child, attrs_key, ids);
            }
        }
    }
    collect(doc, attrs_key, &mut ids);
    let unique: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    if ids.len() != unique.len() {
        return Err(validation_refusal(
            note,
            "BLOCK_ID_DUPLICATE",
            format!("note {note:?} has duplicate ids"),
        ));
    }
    // structural validation with the artifact-addressable id universe
    let validation =
        crate::validate_note_doc_with_schema(doc, true, limits, None, Some(addressable))?;
    if !validation.valid() {
        let first = validation.errors.first();
        return Err(validation_refusal(
            note,
            first.map(|d| d.code).unwrap_or("NOTE_DOC_INVALID"),
            format!(
                "note {note:?} would not satisfy the block-id contract: {}",
                first.map(|d| d.message.clone()).unwrap_or_default()
            ),
        ));
    }
    Ok(())
}

/// Classify a validation refusal with an existing registry code (§11): the
/// marker must not lie, and a data problem is exit 4 — never INTERNAL.
fn validation_refusal(note: &str, code: &str, message: String) -> UmError {
    let code = match code {
        "BLOCK_ID_MISSING" => ErrorCode::BlockIdMissing,
        "BLOCK_ID_DUPLICATE" => ErrorCode::BlockIdDuplicate,
        "BLOCK_ID_INVALID" => ErrorCode::BlockIdInvalid,
        _ => ErrorCode::NoteDocInvalid,
    };
    UmError::new(code, message).with_hint(format!(
        "Fix the data before migrating note {note:?}; `insum validate` shows the full diagnostic list. The file was not modified."
    ))
}

/// plan == commit (D-4): the commit refuses a selected descriptor whose
/// `features` field is not an object (stamp_manifest); the plan phase
/// refuses with the same code and message — the dry-run must answer the
/// refusal the commit would produce.
fn broken_features_error(id: &str) -> UmError {
    UmError::new(
        ErrorCode::ManifestInvalid,
        format!(
            "descriptor {id:?} has a non-object features field; fix the manifest before migration"
        ),
    )
}

/// plan == commit (D-4): the commit rebuilds the envelope from the raw
/// payload and refuses a non-object `features`/`schema` field there
/// (commit_note_file); the plan phase refuses with the same code and
/// message before any work happens.
fn envelope_field_shape_error(field: &str) -> UmError {
    UmError::new(
        ErrorCode::NoteDocInvalid,
        format!("the envelope {field} field is not an object; fix the data before migration"),
    )
}

/// Lock-held phase of the `.um` commit: revision recheck, rewrite,
/// validation of the result (§12), atomic replace. The report (already
/// budgeted against the plan) shapes the response — the write itself
/// covers every selected note even when the report is partial.
#[allow(clippy::too_many_arguments)]
fn commit_um(
    path: &Path,
    container: &mut UmContainer,
    selected: &[crate::model::NoteDescriptor],
    plans: &[MigrateNotePlan],
    report: &Report,
    meta: &SchemaMeta,
    attrs_key: &str,
    addressable: &BTreeSet<String>,
    limits: &Limits,
) -> Result<Value, UmError> {
    let file_rev_before = container.file_rev()?;

    // recheck revisions inside the lock (§7.2): the plan was built from the
    // generation captured above
    let mut reopened = after_source_check(path, UmContainer::open(path, limits))?;
    let file_rev_now = reopened.file_rev()?;
    if file_rev_now != file_rev_before {
        // CON-8: the shared write-path guard carries the code and details;
        // only the message and hint are the command's own
        return Err(
            revision_mismatch(&file_rev_before, &file_rev_now, "the file")
                .with_message("the file changed after the migration plan was built")
                .with_hint(
                    "Re-run `insum migrate-ids` — the plan is rebuilt from the current revision.",
                ),
        );
    }
    for (plan, descriptor) in plans.iter().zip(selected.iter()) {
        if plan.changes.is_empty() {
            continue;
        }
        let parsed = reopened.read_note_with_rev(descriptor, limits)?;
        if parsed.note_rev != plan.note_rev {
            return Err(revision_mismatch(&plan.note_rev, &parsed.note_rev, "the note")
                .with_message(format!(
                    "note {:?} changed after the migration plan was built",
                    descriptor.id
                ))
                .with_hint(
                    "Re-run `insum migrate-ids` — the plan is rebuilt from the current revision.",
                ));
        }
    }

    // the result is streamed into a hidden, exclusively created temp file
    // next to the target (§12): one write pass, no second staging copy in a
    // shared temp directory (M-4/M-5/m-17); the whole-file revision falls
    // out of the same pass as the tee-hash (PRF-3)
    let (staged, file) = StagedFile::create(path)?;
    let new_file_rev = rewrite_um(
        &mut reopened,
        selected,
        plans,
        meta,
        attrs_key,
        limits,
        file,
    )?;
    // §12: the result passes validation BEFORE the rename — over the very
    // bytes that are staged next to the target. The pass doubles as the
    // source of the post-write note revisions: the staged bytes are the
    // final bytes, so each parsed note_rev is what the file will carry
    // after the rename (m-8 — reported additively, `note_rev` stays the
    // pre-write revision the stage-D CAS must be built on).
    let post_revs = validate_result_um(
        staged.path(),
        selected,
        plans,
        attrs_key,
        addressable,
        limits,
    )?;

    // §9.3 MUST: re-check the source immediately before the replace (still
    // a regular file, still the rechecked revision) and take its permissions
    let mode = pre_replace_verification(path, &file_rev_before, "the file")?;
    staged.commit_to(path, mode)?;

    // `new_note_rev` lands by POSITION, not by note-id lookup (D-3): the
    // report holds the plans in order (budgeted_report iterates `plans`),
    // and post_revs is aligned with `plans`/`selected` — duplicate note ids
    // in the manifest must not report one note's revision for another
    let mut notes = report.notes.clone();
    for (index, note) in notes.iter_mut().enumerate() {
        note["new_note_rev"] = json!(post_revs[index]);
    }
    let mut response = json!({
        "api_version": 1,
        "dry_run": false,
        "path": path.display().to_string(),
        "notes": notes,
        "complete": !report.truncated,
        "written": true,
        "file_rev": new_file_rev,
    });
    if report.truncated {
        // written:true — the file is migrated: a repeated --note filter
        // would answer an empty no-op, so the warning points to the stamped
        // ids and the pre-commit copy instead (D-2)
        apply_report_truncation(&mut response, report, true);
    }
    Ok(response)
}

/// Pre-commit validation (§12: the result passes validation before commit):
/// every selected note of the rewritten container — a note that only
/// receives the marker included — passes the shared migration validation.
/// Runs over the staged file next to the target: exactly the bytes that the
/// rename would commit. Returns each note's revision over those final bytes
/// in the order of `selected`/`plans` (the post-write `new_note_rev` of the
/// response, m-8) — no extra pass. The staged descriptor is resolved by
/// payload PATH, never by note id (D-3): a manifest may carry duplicate
/// note ids, and the first-id match would validate one note's plan against
/// another note's document (a false INTERNAL) or report one note's
/// revision for both.
#[allow(clippy::too_many_arguments)]
fn validate_result_um(
    staged_path: &Path,
    selected: &[crate::model::NoteDescriptor],
    plans: &[MigrateNotePlan],
    attrs_key: &str,
    addressable: &BTreeSet<String>,
    limits: &Limits,
) -> Result<Vec<String>, UmError> {
    let mut container = UmContainer::open(staged_path, limits)?;
    let mut post_revs = Vec::with_capacity(selected.len());
    for (descriptor, plan) in selected.iter().zip(plans.iter()) {
        // the STAGED descriptor carries the stamped features — the revision
        // must be computed over the descriptor the file will actually hold,
        // not over the pre-write one (m-8); the path is the unique key (D-3)
        let staged_descriptor = container.find_note_by_path(&descriptor.path)?.clone();
        let parsed = container.read_note_with_rev(&staged_descriptor, limits)?;
        validate_migrated_doc(
            &descriptor.id,
            &parsed.note.doc,
            plan,
            addressable,
            attrs_key,
            limits,
        )?;
        post_revs.push(parsed.note_rev);
    }
    Ok(post_revs)
}

/// Legacy `.note` → envelope with IDs (§4.6 envelope shape). An envelope
/// that already carries the marker keeps its schema metadata.
pub fn migrate_note_file(
    path: &Path,
    schema: Option<&Path>,
    dry_run: bool,
    limits: &Limits,
) -> Result<Value, UmError> {
    // §9.3: a symlink or non-regular source is refused before any work —
    // dry-run and commit refuse alike (plan == commit)
    ensure_writable_source(path)?;
    let resolved = resolve_for_write(path, schema, limits)?;
    let addressable = addressable_types(&resolved.artifact);
    let rules = IdRules::from_artifact(&resolved.artifact)?;
    let attrs_key = rules.attrs_key.clone();
    let generator = IdGenerator::new(rules);

    let note_file = after_source_check(path, NoteFile::open(path, limits, true))?;
    let already_envelope = note_file.note.envelope;
    // the marker state of an envelope: features.block_ids == 1 (§4.6) —
    // an envelope without the marker is selected even with complete ids
    let marker_set = note_file
        .note
        .features
        .as_ref()
        .and_then(|f| f.get("block_ids"))
        .and_then(Value::as_u64)
        == Some(1);
    let plan = plan_note(
        &note_file.note.doc,
        None,
        None,
        note_file.note_rev.clone(),
        &addressable,
        &generator,
        &attrs_key,
    )?;
    // plan == commit: the same shared validation the commit runs, on the
    // planned copy of the document (B-1)
    let mut planned_doc = note_file.note.doc.clone();
    apply_ids(&mut planned_doc, &plan.changes, &attrs_key)?;
    // plan == commit (D-4): the commit rebuilds the envelope from the raw
    // payload and refuses a non-object `features`/`schema` field there —
    // the dry-run refuses with the same code and message. A legacy payload
    // is rebuilt from an EMPTY envelope on commit, so its stray top-level
    // fields never refuse the commit and must not refuse the dry-run.
    if already_envelope {
        if let Some(features) = &note_file.features
            && !features.is_object()
        {
            return Err(envelope_field_shape_error("features"));
        }
        if let Some(schema) = &note_file.schema
            && !schema.is_object()
        {
            return Err(envelope_field_shape_error("schema"));
        }
    }
    validate_migrated_doc(
        "<note>",
        &planned_doc,
        &plan,
        &addressable,
        &attrs_key,
        limits,
    )?;

    // a marker-less envelope is written even when its ids are complete: the
    // marker records the verification itself (§4.6)
    let would_write = plan.change_count() > 0 || !marker_set;
    // plan == commit (R3COR-1, gated by R4SEC-1): the same sidecar-name room
    // check as the .um path — migrate_note_file also takes the write lock
    // through acquire_write_lock, so a run that would take the lock refuses
    // here with the same error the lock phase produces. A no-op run
    // (would_write:false) exits before acquire_write_lock and never touches
    // the sidecar — it keeps the pre-R3COR-1 green answer for long names.
    // The gate sits after the plan: shape/plan errors of the plan phase
    // keep their deterministic order, identical in dry-run and commit.
    // acquire_write_lock re-runs the check, so the write path keeps the
    // refusal even without this call.
    if would_write {
        check_sidecar_name_fits(path)?;
    }

    if dry_run {
        return Ok(json!({
            "api_version": 1,
            "dry_run": true,
            "path": path.display().to_string(),
            "notes": [plan.to_json()],
            "complete": true,
            "would_write": would_write,
        }));
    }

    if !would_write {
        return Ok(json!({
            "api_version": 1,
            "dry_run": false,
            "path": path.display().to_string(),
            "notes": [plan.to_json()],
            "complete": true,
            "written": false,
            "file_rev": note_file.file_rev.clone(),
        }));
    }

    let lock = acquire_write_lock(path, "migrate-ids", &LockConfig::defaults())?;
    let outcome = commit_note_file(
        path,
        &note_file.note_rev,
        &plan,
        &resolved,
        already_envelope,
        &attrs_key,
        &addressable,
        limits,
    );
    match outcome {
        Ok(value) => {
            // best-effort (m-4): a release failure must not turn the already
            // successful write into an IO_ERROR; stale recovery covers a
            // leftover sidecar
            let _ = lock.release();
            Ok(value)
        }
        Err(err) => {
            let _ = lock.release();
            Err(err)
        }
    }
}

/// Lock-held phase of the `.note` commit: revision recheck, envelope build
/// with unknown fields preserved (§12), validation, atomic replace.
#[allow(clippy::too_many_arguments)]
fn commit_note_file(
    path: &Path,
    expected_rev: &str,
    plan: &MigrateNotePlan,
    resolved: &crate::schema::ResolvedSchema,
    already_envelope: bool,
    attrs_key: &str,
    addressable: &BTreeSet<String>,
    limits: &Limits,
) -> Result<Value, UmError> {
    // one bounded read serves the whole phase: the revision recheck and the
    // envelope bytes come from the same generation (m-5 — no unconditional
    // re-read of the file, no envelope fields from another generation)
    let (reopened, raw) = after_source_check(path, NoteFile::open_with_raw(path, limits, true))?;
    if reopened.note_rev != expected_rev {
        return Err(
            revision_mismatch(expected_rev, &reopened.note_rev, "the .note file")
                .with_message("the .note file changed after the migration plan was built")
                .with_hint(
                    "Re-run `insum migrate-ids` — the plan is rebuilt from the current revision.",
                ),
        );
    }

    let mut doc = reopened.note.doc;
    apply_ids(&mut doc, &plan.changes, attrs_key)?;

    // the envelope is built ON the raw payload when one exists: unknown
    // top-level fields are preserved as values (§12 — anything that cannot
    // be preserved must abort the write, not be dropped silently)
    let mut envelope: Value = if already_envelope {
        serde_json::from_slice(&raw)
            .map_err(|err| UmError::internal(format!("envelope does not parse: {err}")))?
    } else {
        json!({})
    };
    {
        let map = envelope
            .as_object_mut()
            .ok_or_else(|| UmError::internal("envelope root must be an object"))?;
        map.insert("format".to_owned(), json!("inscriptum-note"));
        map.insert("version".to_owned(), json!(1));
        let features = map
            .entry("features".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        match features {
            Value::Object(map) => {
                map.insert("block_ids".to_owned(), json!(1));
            }
            _ => {
                // the plan phase refuses with this same error (D-4)
                return Err(envelope_field_shape_error("features"));
            }
        }
        // the envelope's own schema metadata is kept when present; a legacy
        // note gets the metadata of the artifact the migration ran against
        let schema = map.entry("schema".to_owned()).or_insert_with(|| {
            json!({
                "id": resolved.artifact.schema_id,
                "schema_version": resolved.artifact.schema_version,
                "schema_hash": resolved.artifact.schema_hash,
            })
        });
        if !schema.is_object() {
            // the plan phase refuses with this same error (D-4)
            return Err(envelope_field_shape_error("schema"));
        }
        map.insert("document".to_owned(), doc.clone());
    }

    // §12: the result passes validation before commit — the shared
    // migration validation (dry-run runs exactly the same check)
    validate_migrated_doc("<note>", &doc, plan, addressable, attrs_key, limits)?;

    let new_bytes = serde_json::to_vec(&envelope)
        .map_err(|err| UmError::internal(format!("envelope does not serialize: {err}")))?;

    // the result is staged in a hidden, exclusively created temp file next
    // to the target and fsynced there (§12/§9.3, M-4); the Drop guard
    // unlinks it on every error path (m-2)
    let (staged, mut file) = StagedFile::create(path)?;
    file.write_all(&new_bytes).map_err(|err| {
        UmError::new(
            ErrorCode::IoError,
            format!("cannot write the staged file: {err}"),
        )
    })?;
    file.sync_all().map_err(|err| {
        UmError::new(
            ErrorCode::IoError,
            format!("cannot sync the staged file: {err}"),
        )
    })?;
    drop(file);

    // §9.3 MUST: re-check the source immediately before the replace (still
    // a regular file; for a `.note` the file hash IS the revision) and take
    // its permissions
    let mode = pre_replace_verification(path, expected_rev, "the .note file")?;
    staged.commit_to(path, mode)?;

    // for a .note the whole file IS the note: the post-write note revision
    // is the hash of the final bytes (the same value as `file_rev`, m-8)
    let new_note_rev = note_rev_for_file_bytes(&new_bytes);
    let mut note_json = plan.to_json();
    note_json["new_note_rev"] = json!(new_note_rev);
    Ok(json!({
        "api_version": 1,
        "dry_run": false,
        "path": path.display().to_string(),
        "notes": [note_json],
        "complete": true,
        "written": true,
        "file_rev": new_note_rev,
    }))
}

/// Schema metadata the marker carries (§4.6).
struct SchemaMeta {
    id: String,
    schema_version: u32,
    schema_hash: String,
}

/// Rebuild the `.um` container: modified manifest + modified payloads, every
/// other entry copied raw (byte-identical, order and timestamps preserved).
/// The archive is the one held open since the recheck — raw entries are
/// copied from the in-lock generation, never from a fresh open of the path
/// (M-1: a non-cooperative writer cannot mix generations into the commit).
/// The result is streamed into the staged file next to the target (m-17: no
/// whole-container buffer, no extra staging copy) and fsynced there (§9.3).
/// Returns the whole-file revision taken from the tee-hash of the streamed
/// bytes (PRF-3).
#[allow(clippy::too_many_arguments)]
fn rewrite_um(
    container: &mut UmContainer,
    selected: &[crate::model::NoteDescriptor],
    plans: &[MigrateNotePlan],
    meta: &SchemaMeta,
    attrs_key: &str,
    limits: &Limits,
    into: std::fs::File,
) -> Result<String, UmError> {
    // payloads to replace, by archive entry name
    let mut replacements: HashMap<String, Vec<u8>> = HashMap::new();
    for (descriptor, plan) in selected.iter().zip(plans.iter()) {
        if plan.changes.is_empty() {
            continue;
        }
        let payload = container.read_note(descriptor, limits)?;
        let mut doc = payload.doc;
        apply_ids(&mut doc, &plan.changes, attrs_key)?;
        let bytes = payload_bytes(&doc)?;
        replacements.insert(descriptor.path.clone(), bytes);
    }

    // manifest: stamp the marker on selected descriptors, keep unknown fields
    let manifest_value = stamp_manifest(container.manifest.raw.clone(), selected, meta)?;
    let manifest_bytes = serde_json::to_vec_pretty(&manifest_value)
        .map_err(|err| UmError::internal(format!("manifest does not serialize: {err}")))?;
    replacements.insert("manifest.json".to_owned(), manifest_bytes);

    // rebuild: shared raw-copy pass (untouched entries byte-identical)
    rewrite_um_entries(container, &replacements, into)
}

/// Set `features.block_ids = 1` and schema metadata on the selected
/// descriptors; unknown manifest fields are preserved as values (§12). The
/// selected entries are matched by payload PATH — the unique archive key —
/// so a manifest with duplicate note ids cannot receive the marker on an
/// entry that was not selected and verified (D-3).
fn stamp_manifest(
    mut manifest: Value,
    selected: &[crate::model::NoteDescriptor],
    meta: &SchemaMeta,
) -> Result<Value, UmError> {
    let notes = manifest
        .get_mut("notes")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| UmError::new(ErrorCode::ManifestInvalid, "manifest has no notes array"))?;
    let selected_paths: BTreeSet<&str> = selected.iter().map(|d| d.path.as_str()).collect();
    for entry in notes.iter_mut() {
        let path = entry
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if !selected_paths.contains(path.as_str()) {
            continue;
        }
        let id = entry
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let object = entry.as_object_mut().ok_or_else(|| {
            UmError::new(
                ErrorCode::ManifestInvalid,
                "manifest note entry is not an object",
            )
        })?;
        // the marker and the fingerprint it was stamped under live in the
        // descriptor's `features` object: the `schema` key of a descriptor
        // is the editor profile ("title"/"plain") and must not be touched
        let features = object
            .entry("features".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        match features {
            Value::Object(map) => {
                map.insert("block_ids".to_owned(), json!(1));
                map.insert(
                    "schema".to_owned(),
                    json!({
                        "id": meta.id,
                        "schema_version": meta.schema_version,
                        "schema_hash": meta.schema_hash,
                    }),
                );
            }
            _ => {
                // refuse-don't-skip: a selected note must not report success
                // without its marker (same rule as the payload attrs path);
                // the plan phase refuses with this same error (D-4)
                return Err(broken_features_error(&id));
            }
        }
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use std::fs;
    use std::sync::LazyLock;

    /// A minimal runtime artifact: noteTitle + paragraph addressable,
    /// grammar §4.4. Self-hashed so `SchemaArtifact::parse` accepts it.
    static TEST_ARTIFACT: LazyLock<crate::schema::SchemaArtifact> = LazyLock::new(|| {
        let mut raw = serde_json::json!({
            "schema_id": "inscriptum",
            "schema_version": 1,
            "schema_hash": "",
            "top_node": "noteDoc",
            "validation_capability": "partial",
            "id_rules": {
                "attrs_key": "id",
                "pattern": "^[a-z0-9]{8,12}$",
                "recommended_length": 10
            },
            "nodes": {
                "noteDoc": {"content": "noteTitle block*", "groups": [], "attrs": {},
                            "marks": [], "addressable": false, "inline_content": false,
                            "searchable": false},
                "noteTitle": {"content": "inline*", "groups": ["block"], "attrs": {},
                              "marks": [], "addressable": true, "inline_content": true,
                              "searchable": true},
                "paragraph": {"content": "inline*", "groups": ["block"], "attrs": {},
                              "marks": [], "addressable": true, "inline_content": true,
                              "searchable": true},
                "text": {"content": null, "groups": ["inline"], "attrs": {},
                         "marks": [], "addressable": false, "inline_content": true,
                         "searchable": false}
            },
            "marks": {}
        });
        raw["schema_hash"] = serde_json::json!(crate::schema::compute_hash(&raw));
        crate::schema::SchemaArtifact::parse(raw).unwrap()
    });

    /// Build `IdRules` from an artifact whose only difference from
    /// TEST_ARTIFACT is the id pattern.
    fn rules_with_pattern(pattern: &str) -> IdRules {
        let mut raw = serde_json::json!({
            "schema_id": "inscriptum",
            "schema_version": 1,
            "schema_hash": "",
            "top_node": "noteDoc",
            "validation_capability": "partial",
            "id_rules": {
                "attrs_key": "id",
                "pattern": pattern,
                "recommended_length": 10
            },
            "nodes": {
                "noteDoc": {"content": "noteTitle block*", "groups": [], "attrs": {},
                            "marks": [], "addressable": false, "inline_content": false,
                            "searchable": false},
                "paragraph": {"content": "inline*", "groups": ["block"], "attrs": {},
                              "marks": [], "addressable": true, "inline_content": true,
                              "searchable": true},
                "text": {"content": null, "groups": ["inline"], "attrs": {},
                         "marks": [], "addressable": false, "inline_content": true,
                         "searchable": false}
            },
            "marks": {}
        });
        raw["schema_hash"] = serde_json::json!(crate::schema::compute_hash(&raw));
        IdRules::from_artifact(&crate::schema::SchemaArtifact::parse(raw).unwrap()).unwrap()
    }

    /// m-1: every generated id is checked against the artifact pattern —
    /// a satisfiable-but-rare pattern is satisfied by retrying, so only
    /// grammar-valid ids reach the stamp.
    #[test]
    fn generator_stamps_only_pattern_valid_ids() {
        // first character restricted to a, b: ~5.6% per sample
        let pattern = regex::Regex::new("^[ab][a-z0-9]{9}$").unwrap();
        let rules = rules_with_pattern("^[ab][a-z0-9]{9}$");
        let generator = IdGenerator::new(rules);
        let mut used = BTreeSet::new();
        for _ in 0..50 {
            let id = generator.generate(&mut used).unwrap();
            assert!(
                pattern.is_match(&id),
                "the generated id violates the strict pattern: {id}"
            );
        }
        assert_eq!(used.len(), 50, "ids stay collision-free");
    }

    /// m-1: an unsatisfiable pattern fails with a registry error instead of
    /// stamping an id outside the grammar.
    #[test]
    fn generator_refuses_an_unsatisfiable_pattern() {
        let rules = rules_with_pattern("^zzzzzzzzzz$");
        let generator = IdGenerator::new(rules);
        let mut used = BTreeSet::new();
        let Err(err) = generator.generate(&mut used) else {
            panic!("an unsatisfiable pattern must fail the generator")
        };
        assert_eq!(err.code, ErrorCode::SchemaArtifactInvalid);
    }

    /// M-11: the §7.2 revision recheck inside the commit refuses with
    /// NOTE_REVISION_MISMATCH when the file changed after the plan was
    /// built (a non-cooperative writer); the bytes stay untouched and the
    /// lock sidecar is released.
    #[test]
    fn file_changed_after_plan_refuses_with_note_revision_mismatch() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("race.um");
        let notes = [insum_test_utils::FixtureNote::title_page(
            &insum_test_utils::ulid_seq(1),
            "Alpha",
            "first",
            &[insum_test_utils::paragraph(&[insum_test_utils::text(
                "body",
            )])],
        )];
        insum_test_utils::write_um(&path, &notes).unwrap();

        let artifact = &*TEST_ARTIFACT;
        let addressable = crate::schema::addressable_types(artifact);
        let rules = IdRules::from_artifact(artifact).unwrap();
        let attrs_key = rules.attrs_key.clone();
        let generator = IdGenerator::new(rules);
        let limits = Limits::defaults();

        let mut container = UmContainer::open(&path, &limits).unwrap();
        let descriptor = container
            .find_note(&insum_test_utils::ulid_seq(1))
            .unwrap()
            .clone();
        let parsed = container.read_note_with_rev(&descriptor, &limits).unwrap();
        let plan = plan_note(
            &parsed.note.doc,
            Some(descriptor.id.clone()),
            descriptor.title.as_deref(),
            parsed.note_rev,
            &addressable,
            &generator,
            &attrs_key,
        )
        .unwrap();
        assert!(plan.change_count() > 0, "the fixture plans real changes");

        // a non-cooperative writer rewrites the payload after the plan was
        // built (in-place rewrite, same inode)
        let mutated = {
            let mut doc = parsed.note.doc.clone();
            doc["content"]
                .as_array_mut()
                .unwrap()
                .push(insum_test_utils::paragraph(&[insum_test_utils::text(
                    "raced in",
                )]));
            let bytes = serde_json::to_vec(&doc).unwrap();
            let mut archive = zip::ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
            let buffer = std::io::Cursor::new(Vec::new());
            let mut writer = zip::ZipWriter::new(buffer);
            for index in 0..archive.len() {
                let raw = archive.by_index_raw(index).unwrap();
                let name = raw.name().unwrap().into_owned();
                if name == descriptor.path {
                    let last_modified = raw.last_modified().unwrap_or_default();
                    drop(raw);
                    writer
                        .start_file(
                            name.as_str(),
                            zip::write::SimpleFileOptions::default()
                                .last_modified_time(last_modified),
                        )
                        .unwrap();
                    std::io::Write::write_all(&mut writer, &bytes).unwrap();
                } else {
                    writer.raw_copy_file(raw).unwrap();
                }
            }
            writer.finish().unwrap().into_inner()
        };
        fs::write(&path, &mutated).unwrap();

        // the write path holds the commit lock exactly like migrate_um does
        let lock =
            crate::lock::acquire_write_lock(&path, "migrate-ids", &LockConfig::defaults()).unwrap();
        let meta = SchemaMeta {
            id: artifact.schema_id.clone(),
            schema_version: artifact.schema_version,
            schema_hash: artifact.schema_hash.clone(),
        };
        let outcome = commit_um(
            &path,
            &mut container,
            std::slice::from_ref(&descriptor),
            std::slice::from_ref(&plan),
            &budgeted_report(std::slice::from_ref(&plan), &limits, &path, true),
            &meta,
            &attrs_key,
            &addressable,
            &limits,
        );
        let Err(err) = outcome else {
            panic!("the commit refuses the changed file")
        };
        assert_eq!(err.code, ErrorCode::NoteRevisionMismatch);
        let _ = lock.release();

        // the refused write leaves the (mutated) file alone
        assert_eq!(
            fs::read(&path).unwrap(),
            mutated,
            "the refused commit does not touch the bytes"
        );
        // no lock sidecar remains on the refusal path
        let sidecars: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains("insum-lock"))
            .collect();
        assert!(
            sidecars.is_empty(),
            "the lock sidecar is released on refusal: {sidecars:?}"
        );
    }

    /// D-7: a source that vanishes inside the pre-replace window classifies
    /// as the torn-write class (READ_TORN, cause `absent`) no matter which
    /// check of pre_replace_verification hits it first — the same verdict
    /// ensure_writable_source and the readers produce, never a plain
    /// IO_ERROR that would hide the retry hint.
    #[test]
    fn absent_source_in_the_pre_replace_window_reports_read_torn() {
        let dir = tempfile::TempDir::new().unwrap();
        let absent = dir.path().join("vanished.um");
        let err = pre_replace_verification(&absent, "sha256:0", "the file").unwrap_err();
        assert_eq!(err.code, ErrorCode::ReadTorn, "code: {err:?}");
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("cause"))
                .and_then(|c| c.as_str()),
            Some("absent"),
            "cause: {err:?}"
        );
        assert!(err.hint.is_some(), "READ_TORN carries a hint");
    }

    /// D-3: a manifest may carry duplicate note ids (the read contract is
    /// not changed — `find_note` still answers the first). The commit must
    /// resolve each staged note by its payload PATH — the unique ZIP-entry
    /// key — so every plan is validated against its OWN document (no false
    /// INTERNAL) and every reported `new_note_rev` belongs to its own note,
    /// even when the ids collide.
    #[test]
    fn duplicate_note_ids_validate_and_report_by_payload_path() {
        use std::io::Write as _;

        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("dup-ids.um");
        let id = insum_test_utils::ulid_seq(1);
        // two manifest entries share ONE note id; the payload paths differ
        let manifest = serde_json::json!({
            "format": "um",
            "version": 1,
            "type": "notepad",
            "notes": [
                {"id": id, "path": format!("notes/{id}.json"), "order": 0,
                 "title": "Alpha", "schema": "title", "schemaVersion": 2},
                {"id": id, "path": format!("notes/{id}-b.json"), "order": 1,
                 "title": "Beta", "schema": "title", "schemaVersion": 2},
            ],
        });
        // the documents differ in shape: only the second carries /content/2
        let doc_a = serde_json::json!({
            "type": "noteDoc",
            "content": [
                {"type": "noteTitle", "content": [{"type": "text", "text": "Alpha"}]},
                {"type": "paragraph", "content": [{"type": "text", "text": "one"}]}
            ]
        });
        let doc_b = serde_json::json!({
            "type": "noteDoc",
            "content": [
                {"type": "noteTitle", "content": [{"type": "text", "text": "Beta"}]},
                {"type": "paragraph", "content": [{"type": "text", "text": "two"}]},
                {"type": "paragraph", "content": [{"type": "text", "text": "three"}]}
            ]
        });
        let options =
            zip::write::SimpleFileOptions::default().last_modified_time(zip::DateTime::default());
        let file = fs::File::create(&path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer.start_file("manifest.json", options).unwrap();
        writer.write_all(manifest.to_string().as_bytes()).unwrap();
        writer
            .start_file(format!("notes/{id}.json"), options)
            .unwrap();
        writer.write_all(doc_a.to_string().as_bytes()).unwrap();
        writer
            .start_file(format!("notes/{id}-b.json"), options)
            .unwrap();
        writer.write_all(doc_b.to_string().as_bytes()).unwrap();
        writer.finish().unwrap();

        let artifact = &*TEST_ARTIFACT;
        let addressable = crate::schema::addressable_types(artifact);
        let rules = IdRules::from_artifact(artifact).unwrap();
        let attrs_key = rules.attrs_key.clone();
        let generator = IdGenerator::new(rules);
        let limits = Limits::defaults();

        let mut container = UmContainer::open(&path, &limits).unwrap();
        let selected: Vec<crate::model::NoteDescriptor> =
            container.notes_in_order().into_iter().cloned().collect();
        assert_eq!(selected.len(), 2, "both duplicate-id entries are selected");
        let mut plans = Vec::new();
        for descriptor in &selected {
            let parsed = container.read_note_with_rev(descriptor, &limits).unwrap();
            plans.push(
                plan_note(
                    &parsed.note.doc,
                    Some(descriptor.id.clone()),
                    descriptor.title.as_deref(),
                    parsed.note_rev,
                    &addressable,
                    &generator,
                    &attrs_key,
                )
                .unwrap(),
            );
        }
        assert_eq!(
            plans[0].changes.len(),
            plans[1].changes.len() - 1,
            "the second document plans one more change (its extra block)"
        );

        let meta = SchemaMeta {
            id: artifact.schema_id.clone(),
            schema_version: artifact.schema_version,
            schema_hash: artifact.schema_hash.clone(),
        };
        let lock =
            crate::lock::acquire_write_lock(&path, "migrate-ids", &LockConfig::defaults()).unwrap();
        let response = commit_um(
            &path,
            &mut container,
            &selected,
            &plans,
            &budgeted_report(&plans, &limits, &path, true),
            &meta,
            &attrs_key,
            &addressable,
            &limits,
        );
        let _ = lock.release();
        let response = response
            .unwrap_or_else(|err| panic!("the commit validates each note by its own path: {err}"));

        let notes = response["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 2);
        // the report stays position-aligned with the plans: titles differ
        assert_eq!(notes[0]["note_title"], "Alpha");
        assert_eq!(notes[1]["note_title"], "Beta");
        // distinct revisions per note — no shared `new_note_rev` for the
        // colliding ids
        let rev0 = notes[0]["new_note_rev"].as_str().unwrap().to_owned();
        let rev1 = notes[1]["new_note_rev"].as_str().unwrap().to_owned();
        assert_ne!(rev0, rev1, "each note reports its own post-write revision");
        // the reported revisions are exactly the final bytes' per-note
        // revisions of the STAGED (stamped) descriptors
        let mut after = UmContainer::open(&path, &limits).unwrap();
        let parsed_a = after
            .read_note_with_rev(
                &after
                    .find_note_by_path(&format!("notes/{id}.json"))
                    .unwrap()
                    .clone(),
                &limits,
            )
            .unwrap();
        let parsed_b = after
            .read_note_with_rev(
                &after
                    .find_note_by_path(&format!("notes/{id}-b.json"))
                    .unwrap()
                    .clone(),
                &limits,
            )
            .unwrap();
        assert_eq!(parsed_a.note_rev, rev0, "first entry's own revision");
        assert_eq!(parsed_b.note_rev, rev1, "second entry's own revision");
        // both documents were migrated in their own payloads
        let ids_a = collect_doc_ids(&parsed_a.note.doc);
        let ids_b = collect_doc_ids(&parsed_b.note.doc);
        assert_eq!(ids_a.len(), 2, "noteTitle + paragraph of the first doc");
        assert_eq!(
            ids_b.len(),
            3,
            "noteTitle + two paragraphs of the second doc"
        );
    }

    #[test]
    fn migration_rejects_duplicate_payload_paths() {
        let descriptors = [
            crate::model::NoteDescriptor::parse(&json!({
                "id":"01ARZ3NDEKTSV4RRFFQ69G5FAV", "path":"notes/shared.json", "order":0
            }))
            .unwrap(),
            crate::model::NoteDescriptor::parse(&json!({
                "id":"01ARZ3NDEKTSV4RRFFQ69G5FAW", "path":"notes/shared.json", "order":1
            }))
            .unwrap(),
        ];
        let error = ensure_unique_payload_paths(&descriptors).unwrap_err();
        assert_eq!(error.code, ErrorCode::ManifestInvalid);
        assert!(error.message.contains("cannot migrate"));
    }

    /// D-1: the commit response is budgeted over its FINAL shape. The
    /// post-write `new_note_rev` (≈ 89 bytes per note) is added to every
    /// reported note after the plans are budgeted — each note reserves that
    /// growth, so a committed report never exceeds UM_MAX_OUTPUT_BYTES
    /// without the explicit `truncated`/`complete` markers (§6.5 — no
    /// silent overflow). The write itself still covers every note.
    #[test]
    fn committed_report_stays_within_the_output_budget_after_the_post_write_growth() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("big.um");
        // 40 notes with real changes: their bare plans fit a small budget,
        // so the pre-fix budgeting marked the report complete — and the
        // final bytes with `new_note_rev` overflowed it
        let notes: Vec<insum_test_utils::FixtureNote> = (1..=40)
            .map(|i| {
                insum_test_utils::FixtureNote::title_page(
                    &insum_test_utils::ulid_seq(i),
                    &format!("Note {i}"),
                    "summary",
                    &[insum_test_utils::paragraph(&[insum_test_utils::text(
                        &format!("body {i}"),
                    )])],
                )
            })
            .collect();
        insum_test_utils::write_um(&path, &notes).unwrap();

        let artifact = &*TEST_ARTIFACT;
        let addressable = crate::schema::addressable_types(artifact);
        let rules = IdRules::from_artifact(artifact).unwrap();
        let attrs_key = rules.attrs_key.clone();
        let generator = IdGenerator::new(rules);
        let mut limits = Limits::defaults();
        limits.max_output_bytes = 8192;

        let mut container = UmContainer::open(&path, &limits).unwrap();
        let selected: Vec<crate::model::NoteDescriptor> =
            container.notes_in_order().into_iter().cloned().collect();
        let mut plans = Vec::new();
        for descriptor in &selected {
            let parsed = container.read_note_with_rev(descriptor, &limits).unwrap();
            plans.push(
                plan_note(
                    &parsed.note.doc,
                    Some(descriptor.id.clone()),
                    descriptor.title.as_deref(),
                    parsed.note_rev,
                    &addressable,
                    &generator,
                    &attrs_key,
                )
                .unwrap(),
            );
        }

        let meta = SchemaMeta {
            id: artifact.schema_id.clone(),
            schema_version: artifact.schema_version,
            schema_hash: artifact.schema_hash.clone(),
        };
        let lock =
            crate::lock::acquire_write_lock(&path, "migrate-ids", &LockConfig::defaults()).unwrap();
        let response = commit_um(
            &path,
            &mut container,
            &selected,
            &plans,
            &budgeted_report(&plans, &limits, &path, true),
            &meta,
            &attrs_key,
            &addressable,
            &limits,
        );
        let _ = lock.release();
        let response = response.unwrap_or_else(|err| panic!("the commit writes: {err}"));

        // the emitted bytes stay inside the budget, and the incompleteness
        // is explicit (§6.5) — no silent overflow, no silent partial report
        let bytes = serde_json::to_string(&response).unwrap();
        assert!(
            bytes.len() <= limits.max_output_bytes,
            "the committed response ({} bytes) fits the budget of {}",
            bytes.len(),
            limits.max_output_bytes
        );
        assert_eq!(response["complete"], false);
        assert_eq!(response["truncated"], true);
        assert_eq!(response["written"], true);
        assert_eq!(response["notes_total"], plans.len());
        assert!(
            (response["notes_returned"].as_u64().unwrap() as usize) < plans.len(),
            "the report is partial but the write covered every note"
        );
        // every emitted note still carries its own post-write revision
        for note in response["notes"].as_array().unwrap() {
            assert!(
                note["new_note_rev"].as_str().is_some(),
                "the reported notes keep their new_note_rev: {note}"
            );
        }
        // the operation itself covers every selected note: all 40
        // descriptors are stamped in the committed file
        let after = UmContainer::open(&path, &limits).unwrap();
        for descriptor in after.notes_in_order() {
            assert!(
                descriptor.block_ids_enabled(),
                "descriptor {} carries the marker",
                descriptor.id
            );
        }
    }

    /// Every `attrs.id` of a document, in document order (test helper).
    fn collect_doc_ids(doc: &serde_json::Value) -> Vec<String> {
        fn walk(node: &serde_json::Value, ids: &mut Vec<String>) {
            if let Some(id) = node
                .get("attrs")
                .and_then(|attrs| attrs.get("id"))
                .and_then(serde_json::Value::as_str)
            {
                ids.push(id.to_owned());
            }
            if let Some(children) = node.get("content").and_then(serde_json::Value::as_array) {
                for child in children {
                    walk(child, ids);
                }
            }
        }
        let mut ids = Vec::new();
        walk(doc, &mut ids);
        ids
    }
}
