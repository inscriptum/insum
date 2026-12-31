//! Rename one ordinary page and its manifest descriptor transactionally.
use std::collections::HashMap;
use std::path::Path;

use crate::apply::{resolve_schema_for_write, validation_refusal};
use crate::commit::{
    StagedFile, after_source_check, ensure_writable_source, payload_bytes,
    pre_replace_verification, rewrite_um_entries,
};
use crate::container::UmContainer;
use crate::error::{ErrorCode, UmError};
use crate::limits::Limits;
use crate::lock::{LockConfig, acquire_write_lock, check_sidecar_name_fits, require_clean_editor};
use crate::model::plain_page_title_checked;
use crate::pmschema::PmSchema;
use crate::schema::addressable_types;
use crate::validate::validate_note_doc_with_schema;
use serde_json::{Value, json};

/// Refuse edits that would silently change the derived title of a plain UM page.
pub(crate) fn refuse_title_change(
    before: &Value,
    after: &Value,
    plain: bool,
    manifest_title: Option<&str>,
) -> Result<(), UmError> {
    let before_title = plain_page_title_checked(before);
    let after_title = plain_page_title_checked(after);
    let uncertain_change = (before_title.as_ref().map_or(true, Option::is_none)
        || after_title.as_ref().map_or(true, Option::is_none))
        && before
            .get("content")
            .and_then(Value::as_array)
            .and_then(|v| v.first())
            != after
                .get("content")
                .and_then(Value::as_array)
                .and_then(|v| v.first());
    let first_block_changed = before
        .get("content")
        .and_then(Value::as_array)
        .and_then(|v| v.first())
        != after
            .get("content")
            .and_then(Value::as_array)
            .and_then(|v| v.first());
    let inconsistent_change = first_block_changed
        && after_title.as_ref().ok().and_then(|title| title.as_deref()) != manifest_title;
    if plain && (before_title != after_title || uncertain_change || inconsistent_change) {
        return Err(UmError::new(
            ErrorCode::WriteConflict,
            "this edit changes the page title without updating the manifest",
        )
        .with_hint("Use insum page rename with the page revision to rename an ordinary page."));
    }
    Ok(())
}

/// Rename an ordinary page, using the full original page revision as a CAS.
pub fn rename(
    path: &Path,
    selector: &str,
    title: &str,
    base_rev: &str,
    schema: Option<&Path>,
    dry_run: bool,
    limits: &Limits,
) -> Result<Value, UmError> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("um"))
    {
        return Err(UmError::usage("page rename requires a .um container"));
    }
    if title.trim().is_empty() || title.contains(['\n', '\r']) {
        return Err(UmError::usage("title must be nonempty and fit on one line"));
    }
    if !base_rev.starts_with("sha256:")
        || base_rev.len() != 71
        || !base_rev[7..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(UmError::usage(
            "--base-note-rev requires the full sha256 revision returned by read",
        ));
    }
    ensure_writable_source(path)?;
    let resolved = resolve_schema_for_write(path, schema, limits)?;
    let pm = PmSchema::build(&resolved.artifact)?;
    let addressable = addressable_types(&resolved.artifact);
    check_sidecar_name_fits(path)?;
    if dry_run {
        return run(
            path,
            selector,
            title,
            base_rev,
            &pm,
            &addressable,
            limits,
            true,
        );
    }
    let lock = acquire_write_lock(path, "page-rename", &LockConfig::defaults())?;
    let outcome = run(
        path,
        selector,
        title,
        base_rev,
        &pm,
        &addressable,
        limits,
        false,
    );
    let _ = lock.release();
    outcome
}

#[allow(clippy::too_many_arguments)]
fn run(
    path: &Path,
    selector: &str,
    title: &str,
    base_rev: &str,
    pm: &PmSchema,
    addressable: &std::collections::BTreeSet<String>,
    limits: &Limits,
    dry_run: bool,
) -> Result<Value, UmError> {
    for attempt in 0..=limits.max_commit_retries {
        ensure_writable_source(path)?;
        let mut container =
            after_source_check(path, UmContainer::open_with_revision(path, limits))?;
        let old_file_rev = container.file_rev()?;
        let descriptor = container.resolve_note(selector)?.clone();
        if descriptor.schema.as_deref() != Some("plain")
            && !(descriptor.schema.is_none() && descriptor.order > 0)
        {
            return Err(UmError::new(
                ErrorCode::UnsupportedType,
                "page rename supports ordinary pages only",
            ));
        }
        let parsed = container.read_note_with_rev(&descriptor, limits)?;
        if parsed.note_rev != base_rev {
            return Err(
                UmError::new(ErrorCode::NoteRevisionMismatch, "page revision has changed")
                    .with_hint("Read the page again and pass its current note_rev."),
            );
        }
        let mut doc = parsed.note.doc;
        let old_title = plain_page_title_checked(&doc).map_err(|_| {
            UmError::new(ErrorCode::NoteDocInvalid, "cannot determine the page title")
        })?;
        if old_title.as_deref() != descriptor.title.as_deref() || old_title.is_none() {
            return Err(UmError::new(
                ErrorCode::WriteConflict,
                "page title and manifest title do not agree",
            )
            .with_hint("Resolve the existing inconsistency before renaming."));
        }
        crate::page::ensure_title_available(&mut container, Some(title), limits)?;
        let first = doc
            .get_mut("content")
            .and_then(Value::as_array_mut)
            .and_then(|c| c.first_mut())
            .ok_or_else(|| UmError::new(ErrorCode::NoteDocInvalid, "page has no title block"))?;
        let content = first
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                UmError::new(
                    ErrorCode::NoteDocInvalid,
                    "page title has no inline content",
                )
            })?;
        if content.iter().any(|node| {
            node.get("type").and_then(Value::as_str) != Some("text")
                || node
                    .get("marks")
                    .and_then(Value::as_array)
                    .is_some_and(|marks| !marks.is_empty())
        }) {
            return Err(UmError::new(ErrorCode::UnsupportedType, "title contains formatted or linked inline content").with_hint("Rename only a plain text title; existing links and formatting cannot be safely rewritten."));
        }
        first["content"] = json!([{"type":"text","text":title}]);
        let check = validate_note_doc_with_schema(
            &doc,
            descriptor.block_ids_enabled(),
            limits,
            Some(pm),
            Some(addressable),
        )?;
        if !check.valid() {
            return Err(validation_refusal(&check.errors));
        }
        let mut manifest = container.manifest.raw.clone();
        let item = manifest["notes"]
            .as_array_mut()
            .and_then(|notes| {
                notes
                    .iter_mut()
                    .find(|v| v["id"] == descriptor.id && v["path"] == descriptor.path)
            })
            .ok_or_else(|| {
                UmError::new(ErrorCode::ManifestInvalid, "page descriptor disappeared")
            })?;
        item["title"] = json!(title);
        let document_bytes = payload_bytes(&doc)?;
        let manifest_bytes = payload_bytes(&manifest)?;
        if document_bytes.len() > limits.max_entry_bytes
            || manifest_bytes.len() > limits.max_entry_bytes
        {
            return Err(UmError::new(
                ErrorCode::LimitExceeded,
                "renamed page or manifest exceeds the entry limit",
            ));
        }
        if dry_run {
            return Ok(
                json!({"api_version":1,"applied":false,"dry_run":true,"page_id":descriptor.id,"old_file_rev":old_file_rev,"warnings":check.warnings}),
            );
        }
        let (staged, file) = StagedFile::create(path)?;
        let replacements = HashMap::from([
            (descriptor.path.clone(), document_bytes),
            ("manifest.json".to_owned(), manifest_bytes),
        ]);
        let new_file_rev = rewrite_um_entries(&mut container, &replacements, file)?;
        let mut staged_container = UmContainer::open(staged.path(), limits)?;
        let new_descriptor = staged_container
            .find_note_by_path(&descriptor.path)?
            .clone();
        let updated = staged_container.read_note_with_rev(&new_descriptor, limits)?;
        if updated.note.doc != doc || new_descriptor.title.as_deref() != Some(title) {
            return Err(UmError::internal(
                "staged rename differs from validated page",
            ));
        }
        let new_note_rev = updated.note_rev;
        drop(staged_container);
        drop(container);
        let mode = match pre_replace_verification(path, &old_file_rev, "the file") {
            Err(err)
                if err.code == ErrorCode::NoteRevisionMismatch
                    && attempt < limits.max_commit_retries =>
            {
                continue;
            }
            result => result?,
        };
        require_clean_editor(path, &LockConfig::defaults())?;
        staged.commit_to(path, mode)?;
        return Ok(
            json!({"api_version":1,"applied":true,"dry_run":false,"page_id":descriptor.id,"old_file_rev":old_file_rev,"new_file_rev":new_file_rev,"new_note_rev":new_note_rev,"warnings":check.warnings}),
        );
    }
    unreachable!()
}
