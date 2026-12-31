//! Append a plain page to an existing UM container.

use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::apply::{resolve_schema_for_write, validation_refusal};
use crate::budget::{OutputBudget, push_warning};
use crate::commit::{
    StagedFile, after_source_check, ensure_writable_source, payload_bytes,
    pre_replace_verification, rewrite_um_entries_with_addition,
};
use crate::container::{UmContainer, ensure_json_depth, parse_json_limited};
use crate::error::{ErrorCode, UmError};
use crate::limits::Limits;
use crate::lock::{LockConfig, acquire_write_lock, check_sidecar_name_fits, require_clean_editor};
use crate::migrate::{IdGenerator, IdRules, MigrateChange, apply_ids, plan_note};
use crate::model::{NoteDescriptor, plain_page_title_checked, title_page_title_checked};
use crate::pmschema::PmSchema;
use crate::schema::{SchemaArtifact, addressable_types};
use crate::validate::{Diag, validate_note_doc_with_schema};

/// Parse one plain page and either preview or append it under the common write lock.
pub fn add_um(
    path: &Path,
    input: &[u8],
    schema: Option<&Path>,
    dry_run: bool,
    limits: &Limits,
) -> Result<Value, UmError> {
    ensure_writable_source(path)?;
    check_page_size(input, limits)?;
    let input = std::str::from_utf8(input)
        .map_err(|_| UmError::new(ErrorCode::NoteJsonInvalid, "page input must be UTF-8 JSON"))?;
    let doc = parse_json_limited(input, limits.max_depth, ErrorCode::NoteJsonInvalid)?;
    if !matches!(
        doc.get("type").and_then(Value::as_str),
        Some("noteDoc" | "plainDoc")
    ) || doc.get("format").is_some()
    {
        return Err(UmError::new(
            ErrorCode::NoteDocInvalid,
            "page input must be a ProseMirror noteDoc or plainDoc document",
        ));
    }
    check_sidecar_name_fits(path)?;

    if dry_run {
        let mut container =
            after_source_check(path, UmContainer::open_with_revision(path, limits))?;
        let old_file_rev = container.file_rev()?;
        let page = prepare_page(path, &mut container, &doc, schema, limits)?;
        return Ok(budget_response(
            json!({
                "api_version": 1,
                "applied": false,
                "dry_run": true,
                "path": path.display().to_string(),
                "old_file_rev": old_file_rev,
                "would_create_count": page.created.len(),
                "warnings": page.warnings,
            }),
            limits,
        ));
    }

    let lock = acquire_write_lock(path, "page-add", &LockConfig::defaults())?;
    let result = commit_locked(path, &doc, schema, limits, |expected_rev| {
        pre_replace_verification(path, expected_rev, "the file")
    });
    let _ = lock.release();
    result
}

struct PreparedPage {
    descriptor: NoteDescriptor,
    manifest_bytes: Vec<u8>,
    payload_bytes: Vec<u8>,
    doc: Value,
    created: Vec<MigrateChange>,
    warnings: Vec<Diag>,
}

fn prepare_page(
    source: &Path,
    container: &mut UmContainer,
    doc: &Value,
    schema: Option<&Path>,
    limits: &Limits,
) -> Result<PreparedPage, UmError> {
    let mut artifact = resolve_schema_for_write(source, schema, limits)?.artifact;
    let mut doc = doc.clone();
    if let Some(profile) = artifact.raw.get("profiles").and_then(|p| p.get("plain")) {
        let mut raw = artifact.raw.clone();
        for key in ["nodes", "marks", "top_node"] {
            raw[key] = profile.get(key).cloned().ok_or_else(|| {
                UmError::new(ErrorCode::SchemaMismatch, "plain profile is incomplete")
            })?;
        }
        artifact = SchemaArtifact::parse(raw)?.into();
        if artifact.top_node.as_deref() != Some("plainDoc")
            || !artifact.nodes.contains_key("plainDoc")
        {
            return Err(UmError::new(
                ErrorCode::SchemaMismatch,
                "plain profile does not describe a plainDoc document",
            ));
        }
        doc["type"] = json!("plainDoc");
    } else if !artifact.nodes.contains_key("noteDoc")
        || artifact
            .top_node
            .as_deref()
            .is_some_and(|node| node != "noteDoc")
    {
        return Err(UmError::new(
            ErrorCode::SchemaMismatch,
            "the schema artifact does not describe a noteDoc document",
        ));
    }
    let pm = PmSchema::build(&artifact)?.with_declared_root_scope(&artifact);
    let addressable = addressable_types(&artifact);
    let rules = IdRules::from_artifact(&artifact)?;
    if rules.attrs_key() != "id" || addressable.contains("noteDoc") {
        return Err(UmError::new(
            ErrorCode::SchemaMismatch,
            "the schema artifact does not describe attrs.id on addressable blocks",
        ));
    }
    check_input_nodes(&doc, "")?;

    let generator = IdGenerator::new(rules.clone());
    let plan = plan_note(
        &doc,
        None,
        None,
        String::new(),
        &addressable,
        &generator,
        rules.attrs_key(),
    )?;
    apply_ids(&mut doc, &plan.changes, rules.attrs_key())?;
    let result = validate_note_doc_with_schema(&doc, true, limits, Some(&pm), Some(&addressable))?;
    if !result.valid() {
        return Err(validation_refusal(&result.errors)
            .with_hint("Fix the page input so it matches the applicable schema."));
    }
    if let Some(diag) = result
        .warnings
        .iter()
        .find(|diag| diag.code == "SCHEMA_NODE_LEGACY")
    {
        return Err(UmError::new(ErrorCode::UnsupportedNodeType, &diag.message));
    }
    validate_plain_root(&doc, &artifact)?;
    if plan.changes.iter().any(|change| {
        !artifact.nodes[&change.node_type]
            .attrs
            .contains_key(rules.attrs_key())
    }) {
        return Err(UmError::new(
            ErrorCode::SchemaMismatch,
            "an addressable block type does not declare its ID attribute in the schema",
        ));
    }

    let title = plain_page_title_checked(&doc).map_err(|_| {
        UmError::new(
            ErrorCode::NoteDocInvalid,
            "the page title contains inline content whose text cannot be determined",
        )
    })?;
    ensure_title_available(container, title.as_deref(), limits)?;
    let (id, path) = unique_page_location(container);
    let order = container
        .manifest
        .notes
        .iter()
        .map(|page| page.order)
        .max()
        .map_or(Some(0), |order| order.checked_add(1))
        .ok_or_else(|| {
            UmError::new(
                ErrorCode::ManifestInvalid,
                "the manifest has no available page order",
            )
        })?;
    // An absent schemaVersion uses the current plain family version in the editor.
    let mut descriptor = json!({
        "id": id,
        "path": path,
        "order": order,
        "schema": "plain",
        "features": {
            "block_ids": 1,
            "schema": {
                "id": artifact.schema_id,
                "schema_version": artifact.schema_version,
                "schema_hash": artifact.schema_hash,
            },
        },
    });
    if let Some(title) = title {
        descriptor["title"] = json!(title);
    }
    let mut manifest = container.manifest.raw.clone();
    manifest["notes"]
        .as_array_mut()
        .expect("parsed manifest")
        .push(descriptor.clone());
    let manifest_bytes = payload_bytes(&manifest)?;
    let payload_bytes = payload_bytes(&doc)?;
    for bytes in [&manifest_bytes, &payload_bytes] {
        let text = std::str::from_utf8(bytes).expect("serialized JSON is UTF-8");
        ensure_json_depth(text, limits.max_depth)?;
    }
    if manifest_bytes.len() > limits.max_entry_bytes {
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            format!(
                "manifest.json would exceed UM_MAX_ENTRY_BYTES ({} bytes)",
                limits.max_entry_bytes
            ),
        ));
    }
    check_page_size(&payload_bytes, limits)?;
    check_archive_growth(container, manifest_bytes.len(), payload_bytes.len(), limits)?;

    Ok(PreparedPage {
        descriptor: NoteDescriptor::parse(&descriptor)?,
        manifest_bytes,
        payload_bytes,
        doc,
        created: plan.changes,
        warnings: result.warnings,
    })
}

/// Plain pages have an optional leading title followed by body blocks.
/// The shared artifact can describe a title profile with a property header.
fn validate_plain_root(doc: &Value, artifact: &SchemaArtifact) -> Result<(), UmError> {
    let children = doc
        .get("content")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let is_title = |node: &Value| node["type"] == "noteTitle";
    let body = if children.first().is_some_and(is_title) {
        &children[1..]
    } else {
        children
    };
    if body.is_empty()
        || body.iter().any(|node| {
            let ty = node["type"].as_str().expect("validated");
            matches!(ty, "noteTitle" | "noteProperty")
                || (!matches!(ty, "attachment" | "image")
                    && !artifact.nodes[ty]
                        .groups
                        .iter()
                        .any(|group| group == "block"))
        })
    {
        return Err(UmError::new(
            ErrorCode::ContentNotAllowed,
            "a plain page requires body blocks after its optional leading title",
        ));
    }
    Ok(())
}

fn check_input_nodes(node: &Value, pointer: &str) -> Result<(), UmError> {
    let has_id = |value: &Value| {
        value
            .get("attrs")
            .is_some_and(|attrs| attrs.get("id").is_some())
    };
    if has_id(node)
        || node
            .get("marks")
            .and_then(Value::as_array)
            .is_some_and(|marks| marks.iter().any(has_id))
    {
        return Err(UmError::new(
            ErrorCode::BlockIdImmutable,
            "page input must not carry attrs.id; block IDs are assigned by the CLI",
        )
        .with_details(json!({ "pointer": pointer })));
    }
    if let Some(children) = node.get("content").and_then(Value::as_array) {
        if node.get("type").and_then(Value::as_str) == Some("text") && !children.is_empty() {
            return Err(UmError::new(
                ErrorCode::ContentNotAllowed,
                "text nodes cannot contain child nodes",
            )
            .with_details(json!({ "pointer": pointer })));
        }
        for (index, child) in children.iter().enumerate() {
            check_input_nodes(child, &format!("{pointer}/content/{index}"))?;
        }
    }
    Ok(())
}

pub(crate) fn ensure_title_available(
    container: &mut UmContainer,
    title: Option<&str>,
    limits: &Limits,
) -> Result<(), UmError> {
    let Some(title) = title else {
        return Ok(());
    };
    for index in 0..container.manifest.notes.len() {
        let descriptor = &container.manifest.notes[index];
        let matches = descriptor.title.as_deref() == Some(title)
            || if matches!(descriptor.schema.as_deref(), None | Some("title" | "plain")) {
                let descriptor = descriptor.clone();
                let existing = container.read_note(&descriptor, limits)?;
                let derived = if descriptor.schema.as_deref() == Some("title")
                    || (descriptor.schema.is_none() && descriptor.order == 0)
                {
                    title_page_title_checked(&existing.doc)
                } else {
                    plain_page_title_checked(&existing.doc)
                };
                match derived {
                    Ok(derived) => derived.as_deref() == Some(title),
                    Err(()) => {
                        return Err(UmError::new(
                            ErrorCode::NoteDocInvalid,
                            "an existing page has a title whose text cannot be determined, so duplicate checking is unsafe",
                        ));
                    }
                }
            } else {
                false
            };
        if matches {
            let id = &container.manifest.notes[index].id;
            return Err(UmError::new(
                ErrorCode::WriteConflict,
                format!("a page titled {title:?} already exists"),
            )
            .with_hint("Change the page title and retry.")
            .with_details(json!({ "title": title, "page_id": id })));
        }
    }
    Ok(())
}

fn unique_page_location(container: &mut UmContainer) -> (String, String) {
    loop {
        let id = page_ulid();
        let path = format!("notes/{id}.json");
        if !container
            .manifest
            .notes
            .iter()
            .any(|page| page.id == id || page.path == path)
            && container.zip_archive().index_for_name(&path).is_none()
        {
            return (id, path);
        }
    }
}

pub(crate) fn page_ulid() -> String {
    const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let random_mask = (1u128 << 80) - 1;
    let mut value = (millis << 80) | (rand::random::<u128>() & random_mask);
    let mut chars = [0u8; 26];
    for slot in chars.iter_mut().rev() {
        *slot = CROCKFORD[(value & 31) as usize];
        value >>= 5;
    }
    String::from_utf8(chars.to_vec()).expect("Crockford alphabet is ASCII")
}

fn check_page_size(bytes: &[u8], limits: &Limits) -> Result<(), UmError> {
    if bytes.len() > limits.max_entry_bytes {
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            format!(
                "page payload exceeds UM_MAX_ENTRY_BYTES ({} bytes)",
                limits.max_entry_bytes
            ),
        ));
    }
    Ok(())
}

fn check_archive_growth(
    container: &mut UmContainer,
    manifest_bytes: usize,
    payload_bytes: usize,
    limits: &Limits,
) -> Result<(), UmError> {
    let archive = container.zip_archive();
    if archive.len() >= limits.max_archive_entries {
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            format!(
                "adding a page would exceed UM_MAX_ARCHIVE_ENTRIES ({})",
                limits.max_archive_entries
            ),
        ));
    }
    let manifest_index = archive
        .index_for_name("manifest.json")
        .expect("parsed manifest");
    let mut size = manifest_bytes as u64 + payload_bytes as u64;
    for index in (0..archive.len()).filter(|index| *index != manifest_index) {
        let entry = archive.by_index_data(index).map_err(|err| {
            UmError::internal(format!("cannot read archive entry metadata: {err}"))
        })?;
        size = size.saturating_add(entry.size());
    }
    if size > limits.max_total_bytes as u64 {
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            format!("adding a page would exceed UM_MAX_TOTAL_BYTES ({size} uncompressed bytes)"),
        ));
    }
    Ok(())
}

fn commit_locked(
    path: &Path,
    doc: &Value,
    schema: Option<&Path>,
    limits: &Limits,
    mut verify_revision: impl FnMut(&str) -> Result<u32, UmError>,
) -> Result<Value, UmError> {
    for attempt in 0..=limits.max_commit_retries {
        ensure_writable_source(path)?;
        let mut container =
            after_source_check(path, UmContainer::open_with_revision(path, limits))?;
        let old_file_rev = container.file_rev()?;
        let page = prepare_page(path, &mut container, doc, schema, limits)?;

        let (staged, file) = StagedFile::create(path)?;
        let replacements = HashMap::from([("manifest.json".to_owned(), page.manifest_bytes)]);
        let new_file_rev = rewrite_um_entries_with_addition(
            &mut container,
            &replacements,
            Some((&page.descriptor.path, &page.payload_bytes)),
            file,
        )?;

        let mut staged_container = UmContainer::open(staged.path(), limits)?;
        let staged_descriptor = staged_container
            .find_note_by_path(&page.descriptor.path)?
            .clone();
        let parsed = staged_container.read_note_with_rev(&staged_descriptor, limits)?;
        if parsed.note.doc != page.doc || staged_descriptor.raw != page.descriptor.raw {
            return Err(UmError::internal(
                "the staged page differs from the validated page",
            ));
        }
        drop(staged_container);
        drop(container);

        let mode = match verify_revision(&old_file_rev) {
            Err(err) if err.code == ErrorCode::NoteRevisionMismatch => {
                if attempt < limits.max_commit_retries {
                    continue;
                }
                let actual = err
                    .details
                    .as_ref()
                    .and_then(|details| details.get("actual"));
                return Err(UmError::new(
                    ErrorCode::WriteConflict,
                    format!("the file kept changing while adding the page ({attempt} retries)"),
                )
                .with_hint("Retry once the concurrent writer has finished.")
                .with_details(json!({
                    "expected_file_rev": old_file_rev,
                    "actual_file_rev": actual,
                    "retries": attempt,
                })));
            }
            result => result?,
        };
        require_clean_editor(path, &LockConfig::defaults())?;
        staged.commit_to(path, mode)?;
        return Ok(budget_response(
            json!({
                "api_version": 1,
                "applied": true,
                "dry_run": false,
                "path": path.display().to_string(),
                "page_id": page.descriptor.id,
                "new_page_rev": parsed.note_rev,
                "old_file_rev": old_file_rev,
                "new_file_rev": new_file_rev,
                "created_ids": page.created.iter().map(|change| json!({
                    "id": change.new_id,
                    "pointer": change.pointer,
                    "type": change.node_type,
                })).collect::<Vec<_>>(),
                "warnings": page.warnings,
            }),
            limits,
        ));
    }
    unreachable!("the final attempt returns an outcome")
}

fn budget_response(mut response: Value, limits: &Limits) -> Value {
    let limit = limits.output_bytes(None);
    if response.to_string().len() < limit {
        return response;
    }
    let warnings = response["warnings"].take();
    let created = response.get_mut("created_ids").map(Value::take);
    let warnings = warnings.as_array().expect("response warnings array");
    let notice = json!({
        "code": "OUTPUT_BUDGET",
        "message": "The response omits some entries to fit UM_MAX_OUTPUT_BYTES.",
    });

    response["truncated"] = json!(true);
    response["complete"] = json!(false);
    response["warnings_total"] = json!(warnings.len());
    response["warnings"] = json!([notice]);
    if let Some(created) = &created {
        response["created_ids_total"] =
            json!(created.as_array().expect("response IDs array").len());
        response["created_ids"] = json!([]);
    }
    let mut budget = OutputBudget::new(limit, response.to_string().len() + 1);
    let (warnings, _) = budget.fit(warnings);
    response["warnings"] = Value::Array(warnings);
    push_warning(&mut response, notice);
    if let Some(created) = created {
        let (created, _) = budget.fit(created.as_array().expect("response IDs array"));
        response["created_ids"] = Value::Array(created);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::file_sha256;
    use insum_test_utils::{FixtureNote, paragraph, plain_doc, text, ulid_seq, write_um};
    use std::fs;
    use std::path::PathBuf;

    struct Fixture {
        dir: tempfile::TempDir,
        path: PathBuf,
        schema: PathBuf,
        doc: Value,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal.um");
            let schema = dir.path().join("schema.json");
            let doc = plain_doc(&[paragraph(&[text("New page")])]);
            fs::write(&schema, include_bytes!("../schema/inscriptum-schema.json")).unwrap();
            let fixture = Self {
                dir,
                path,
                schema,
                doc,
            };
            fixture.replace_container("Original");
            fixture
        }

        fn replace_container(&self, title: &str) -> String {
            let next = self.dir.path().join("next.um");
            write_um(
                &next,
                &[FixtureNote::title_page(&ulid_seq(1), title, "Summary", &[])],
            )
            .unwrap();
            fs::rename(next, &self.path).unwrap();
            file_sha256(&self.path).unwrap()
        }

        fn replace_with_note(&self, note: FixtureNote) {
            let next = self.dir.path().join("next.um");
            write_um(&next, &[note]).unwrap();
            fs::rename(next, &self.path).unwrap();
        }

        fn commit_with_interference(
            &self,
            limits: &Limits,
            mut before_verify: impl FnMut(),
        ) -> Result<Value, UmError> {
            commit_locked(&self.path, &self.doc, Some(&self.schema), limits, |rev| {
                before_verify();
                pre_replace_verification(&self.path, rev, "the file")
            })
        }

        fn assert_no_staged_files(&self) {
            assert_eq!(fs::read_dir(self.dir.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn incomplete_input_title_is_rejected_but_empty_paragraph_is_titleless() {
        let fixture = Fixture::new();
        let limits = Limits::defaults();
        let incomplete = json!({"type":"noteDoc","content":[
            {"type":"paragraph","content":[
                {"type":"text","text":"Partial"},
                {"type":"wikiLink","attrs":{"path":"target"}}
            ]},
            {"type":"paragraph","content":[{"type":"text","text":"body"}]}
        ]});
        let err = add_um(
            &fixture.path,
            incomplete.to_string().as_bytes(),
            Some(&fixture.schema),
            true,
            &limits,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::NoteDocInvalid);

        let empty = json!({"type":"noteDoc","content":[
            {"type":"paragraph"},
            {"type":"paragraph","content":[{"type":"text","text":"body"}]}
        ]});
        let mut container = UmContainer::open(&fixture.path, &limits).unwrap();
        let page = prepare_page(
            &fixture.path,
            &mut container,
            &empty,
            Some(&fixture.schema),
            &limits,
        )
        .unwrap();
        assert_eq!(page.descriptor.title, None);
    }

    #[test]
    fn incomplete_existing_derived_title_blocks_page_add() {
        let fixture = Fixture::new();
        let mut existing = FixtureNote::plain_page(&ulid_seq(2), "", &[]);
        existing.doc = json!({"type":"noteDoc","content":[
            {"type":"paragraph","content":[
                {"type":"text","text":"Partial"},
                {"type":"wikiLink","attrs":{"path":"target"}}
            ]},
            {"type":"paragraph","content":[{"type":"text","text":"body"}]}
        ]});
        fixture.replace_with_note(existing);
        let limits = Limits::defaults();
        let err = add_um(
            &fixture.path,
            fixture.doc.to_string().as_bytes(),
            Some(&fixture.schema),
            true,
            &limits,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::NoteDocInvalid);
    }

    #[test]
    fn a_changed_container_is_reopened_and_the_competing_change_survives() {
        let fixture = Fixture::new();
        let limits = Limits::defaults();
        let mut competing_rev = None;
        let result = fixture
            .commit_with_interference(&limits, || {
                competing_rev.get_or_insert_with(|| fixture.replace_container("Concurrent title"));
            })
            .unwrap();
        assert_eq!(result["old_file_rev"], competing_rev.unwrap());
        let container = UmContainer::open(&fixture.path, &limits).unwrap();
        let pages = container.notes_in_order();
        assert_eq!(pages[0].title.as_deref(), Some("Concurrent title"));
        assert_eq!(pages[1].title.as_deref(), Some("New page"));
        fixture.assert_no_staged_files();
    }

    #[test]
    fn retry_rechecks_the_title_and_schema() {
        let fixture = Fixture::new();
        let limits = Limits::defaults();
        let mut competing_rev = None;
        let err = fixture
            .commit_with_interference(&limits, || {
                competing_rev = Some(fixture.replace_container("New page"));
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::WriteConflict);
        assert_eq!(err.details.unwrap()["title"], "New page");
        assert_eq!(file_sha256(&fixture.path).unwrap(), competing_rev.unwrap());
        fixture.assert_no_staged_files();

        fixture.replace_container("Original");
        let mut competing_rev = None;
        let err = fixture
            .commit_with_interference(&limits, || {
                competing_rev = Some(fixture.replace_container("Concurrent title"));
                let mut schema: Value =
                    serde_json::from_slice(&fs::read(&fixture.schema).unwrap()).unwrap();
                schema["schema_hash"] = json!("sha256:bad");
                fs::write(&fixture.schema, schema.to_string()).unwrap();
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::SchemaMismatch);
        assert_eq!(file_sha256(&fixture.path).unwrap(), competing_rev.unwrap());
        fixture.assert_no_staged_files();
    }

    #[test]
    fn repeated_changes_exhaust_retries_without_replacing_the_competing_file() {
        let fixture = Fixture::new();
        let mut limits = Limits::defaults();
        limits.max_commit_retries = 1;
        let mut changes = 0;
        let mut competing_rev = None;
        let err = fixture
            .commit_with_interference(&limits, || {
                changes += 1;
                competing_rev =
                    Some(fixture.replace_container(&format!("Concurrent title {changes}")));
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::WriteConflict);
        assert_eq!(changes, 2);
        let rev = competing_rev.unwrap();
        assert_eq!(err.details.unwrap()["actual_file_rev"], rev);
        assert_eq!(file_sha256(&fixture.path).unwrap(), rev);
        fixture.assert_no_staged_files();
    }

    #[test]
    fn lease_that_appears_during_staging_prevents_rename() {
        let fixture = Fixture::new();
        let old_rev = file_sha256(&fixture.path).unwrap();
        let lease = fixture.dir.path().join(".journal.um.insum-lease");
        let err = fixture
            .commit_with_interference(&Limits::defaults(), || {
                fs::write(&lease, b"{").unwrap();
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::WriteLocked);
        assert_eq!(file_sha256(&fixture.path).unwrap(), old_rev);
        assert!(lease.exists());
        fs::remove_file(lease).unwrap();
        fixture.assert_no_staged_files();
    }
}
