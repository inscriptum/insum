//! Create a new notebook with a schema-validated title page.
use std::collections::BTreeMap;
use std::io::Write;

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use std::path::Path;

use serde_json::{Value, json};
use zip::write::SimpleFileOptions;

use crate::apply::{resolve_schema_for_write, validation_refusal};
use crate::commit::StagedFile;
use crate::error::{ErrorCode, UmError};
use crate::limits::Limits;
use crate::migrate::{IdGenerator, IdRules, apply_ids, plan_note};
use crate::pmschema::PmSchema;
use crate::schema::{SchemaArtifact, addressable_types};
use crate::validate::validate_note_doc_with_schema;

struct Properties(BTreeMap<String, String>);

impl<'de> Deserialize<'de> for Properties {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PropertiesVisitor;
        impl<'de> Visitor<'de> for PropertiesVisitor {
            type Value = Properties;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object with nonempty property names and string values")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Properties, M::Error> {
                use serde::de::Error;
                let mut props = BTreeMap::new();
                while let Some((name, value)) = map.next_entry::<String, String>()? {
                    if name.is_empty() {
                        return Err(M::Error::custom("property names must not be empty"));
                    }
                    if props.insert(name, value).is_some() {
                        return Err(M::Error::custom("duplicate property name"));
                    }
                }
                Ok(Properties(props))
            }
        }
        deserializer.deserialize_map(PropertiesVisitor)
    }
}

/// Create one title-family notebook; a dry run performs validation without writing.
pub fn create_um(
    path: &Path,
    title: &str,
    props_json: &str,
    schema: Option<&Path>,
    dry_run: bool,
    limits: &Limits,
) -> Result<Value, UmError> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("um"))
    {
        return Err(UmError::usage("create requires a .um destination"));
    }
    if title.len() > limits.max_entry_bytes || props_json.len() > limits.max_entry_bytes {
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            "title or properties exceed configured entry limit",
        ));
    }
    if title.trim().is_empty() || title.contains(['\n', '\r']) {
        return Err(UmError::usage("title must be nonempty and fit on one line"));
    }
    let properties: Properties = serde_json::from_str(props_json).map_err(|e| {
        UmError::usage(format!(
            "--props must be a JSON object of string properties: {e}"
        ))
    })?;
    match std::fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(UmError::new(
                ErrorCode::WriteConflict,
                "destination already exists",
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(UmError::new(
                ErrorCode::IoError,
                format!("cannot inspect destination: {e}"),
            ));
        }
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        return Err(UmError::new(
            ErrorCode::PathNotFound,
            "destination directory does not exist",
        ));
    }
    let resolved = resolve_schema_for_write(path, schema, limits)?;
    let mut raw = resolved.artifact.raw.clone();
    let profile = raw
        .get("profiles")
        .and_then(|v| v.get("title"))
        .cloned()
        .ok_or_else(|| {
            UmError::new(
                ErrorCode::SchemaMismatch,
                "schema artifact does not provide a title profile",
            )
        })?;
    let family_version = profile
        .get("schema_version")
        .and_then(Value::as_u64)
        .filter(|v| *v > 0)
        .ok_or_else(|| {
            UmError::new(
                ErrorCode::SchemaMismatch,
                "title profile lacks its schema version",
            )
        })?;
    for key in ["nodes", "marks", "top_node"] {
        raw[key] = profile.get(key).cloned().ok_or_else(|| {
            UmError::new(ErrorCode::SchemaMismatch, "title profile is incomplete")
        })?;
    }
    let artifact = SchemaArtifact::parse(raw)?;
    if artifact.top_node.as_deref() != Some("titleDoc") {
        return Err(UmError::new(
            ErrorCode::SchemaMismatch,
            "title profile has an unexpected root",
        ));
    }
    let rules = IdRules::from_artifact(&artifact)?;
    let addressable = addressable_types(&artifact);
    if rules.attrs_key() != "id"
        || [
            "noteTitle",
            "noteProperty",
            "notePropertyName",
            "notePropertyValue",
            "paragraph",
        ]
        .iter()
        .any(|ty| !addressable.contains(*ty) || !artifact.nodes[*ty].attrs.contains_key("id"))
    {
        return Err(UmError::new(
            ErrorCode::SchemaMismatch,
            "title profile does not declare ID attributes for every generated block",
        ));
    }
    if artifact.validation_capability != "full" && artifact.validation_capability != "partial" {
        return Err(UmError::new(
            ErrorCode::SchemaMismatch,
            "title profile does not support schema validation",
        ));
    }
    let mut content = vec![json!({"type":"noteTitle","content":[{"type":"text","text":title}]})];
    for (name, value) in properties.0 {
        let value_content = if value.is_empty() {
            vec![]
        } else {
            vec![json!({"type":"text","text":value})]
        };
        content.push(
            json!({"type":"noteProperty","attrs":{"type":"text"},"content":[
                {"type":"notePropertyName","content":[{"type":"text","text":name}]},
                {"type":"notePropertyValue","content":value_content}
            ]}),
        );
    }
    content.push(json!({"type":"paragraph"}));
    let mut doc = json!({"type":"titleDoc","content":content});
    let plan = plan_note(
        &doc,
        None,
        None,
        String::new(),
        &addressable,
        &IdGenerator::new(rules.clone()),
        rules.attrs_key(),
    )?;
    apply_ids(&mut doc, &plan.changes, rules.attrs_key())?;
    let pm = PmSchema::build(&artifact)?.with_declared_root_scope(&artifact);
    let validation =
        validate_note_doc_with_schema(&doc, true, limits, Some(&pm), Some(&addressable))?;
    if !validation.valid() {
        return Err(validation_refusal(&validation.errors));
    }
    if validation
        .warnings
        .iter()
        .any(|w| w.code == "SCHEMA_FAMILY_UNCOVERED" || w.code == "SCHEMA_NODE_LEGACY")
    {
        return Err(UmError::new(
            ErrorCode::SchemaMismatch,
            "title profile cannot fully describe this document",
        ));
    }
    let page_id = crate::page::page_ulid();
    let note_path = format!("notes/{page_id}.json");
    let manifest = json!({"format":"um","version":1,"type":"notepad","notes":[{"id":page_id,"path":note_path,"order":0,"title":title,"schema":"title","schemaVersion":family_version,"expanded":true,"features":{"block_ids":1,"schema":{"id":artifact.schema_id,"schema_version":artifact.schema_version,"schema_hash":artifact.schema_hash}}}],"assets":[]});
    let doc_bytes = serde_json::to_vec(&doc).map_err(|e| UmError::internal(e.to_string()))?;
    let manifest_bytes =
        serde_json::to_vec(&manifest).map_err(|e| UmError::internal(e.to_string()))?;
    if doc_bytes.len() > limits.max_entry_bytes
        || manifest_bytes.len() > limits.max_entry_bytes
        || doc_bytes.len().saturating_add(manifest_bytes.len()) > limits.max_total_bytes
        || limits.max_archive_entries < 2
    {
        return Err(UmError::new(
            ErrorCode::LimitExceeded,
            "new notebook exceeds configured limits",
        ));
    }
    let mut warnings: Vec<Value> = validation
        .warnings
        .iter()
        .map(|w| json!({"code":w.code,"message":w.message}))
        .collect();
    if artifact.validation_capability == "partial" {
        warnings.push(json!({"code":"SCHEMA_VALIDATION_PARTIAL", "message":"Schema validation is partial; editor constraints outside the artifact and full ProseMirror parity are not verified."}));
    }
    if !dry_run {
        let (staged, file) = StagedFile::create(path)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        zip.start_file("manifest.json", options)
            .map_err(|e| UmError::new(ErrorCode::IoError, e.to_string()))?;
        zip.write_all(&manifest_bytes)
            .map_err(|e| UmError::new(ErrorCode::IoError, e.to_string()))?;
        zip.start_file(&note_path, options)
            .map_err(|e| UmError::new(ErrorCode::IoError, e.to_string()))?;
        zip.write_all(&doc_bytes)
            .map_err(|e| UmError::new(ErrorCode::IoError, e.to_string()))?;
        let file = zip
            .finish()
            .map_err(|e| UmError::new(ErrorCode::IoError, e.to_string()))?;
        file.sync_all()
            .map_err(|e| UmError::new(ErrorCode::IoError, e.to_string()))?;
        std::fs::hard_link(staged.path(), path).map_err(|e| {
            UmError::new(
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    ErrorCode::WriteConflict
                } else {
                    ErrorCode::IoError
                },
                format!("cannot create destination: {e}"),
            )
        })?;
        #[cfg(unix)]
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
    }
    let rendered_path = path.to_string_lossy().replace('\\', "/");
    let rendered_path = rendered_path.strip_prefix("./").unwrap_or(&rendered_path);
    Ok(
        json!({"api_version":1,"applied":!dry_run,"dry_run":dry_run,"path":rendered_path,"page_id":if dry_run {None} else {Some(page_id)},"validation_capability":artifact.validation_capability,"schema_hash":artifact.schema_hash,"schema_source":resolved.source.as_str(),"warnings":warnings}),
    )
}
