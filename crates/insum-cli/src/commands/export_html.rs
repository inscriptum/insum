//! HTML export through the renderer shipped next to the executable.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path};
use std::process::{Command, Stdio};

use base64::{Engine, engine::general_purpose::STANDARD};
use insum_core::export_versions::{PageVersion, compare};
use insum_core::{ErrorCode, Limits, UmContainer, UmError};
use serde_json::{Value, json};

const DRIVER: &str = r#"
const {pathToFileURL} = require('node:url');
let input = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', chunk => input += chunk);
process.stdin.on('end', async () => {
  try {
    const kit = await import(pathToFileURL(process.argv[1]).href);
    const data = JSON.parse(input);
    data.contract = kit.NODE_RENDERER_INPUT_CONTRACT;
    const result = await kit.renderNodeExport(data);
    process.stdout.write(JSON.stringify(result));
  } catch (error) {
    process.stderr.write(JSON.stringify({code: error.code ?? 'renderer-error', message: String(error.message ?? error)}));
    process.exitCode = 1;
  }
});
"#;

pub fn run(file: &Path, output: &Path, limits: &Limits) -> Result<Value, UmError> {
    if fs::symlink_metadata(output).is_ok() {
        return Err(UmError::new(
            ErrorCode::IoError,
            format!("destination already exists: {}", output.display()),
        ));
    }
    if !file
        .extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("um"))
    {
        return Err(UmError::usage("export-html requires a .um notebook"));
    }
    let exe = std::env::current_exe()?;
    let kit = exe
        .parent()
        .ok_or_else(|| UmError::new(ErrorCode::Internal, "cannot locate executable directory"))?
        .join("renderer");
    let manifest: Value =
        serde_json::from_slice(&fs::read(kit.join("MANIFEST.json")).map_err(|e| {
            UmError::new(
                ErrorCode::SchemaUnavailable,
                format!("renderer kit not found at {}: {e}", kit.display()),
            )
        })?)
        .map_err(|e| {
            UmError::new(
                ErrorCode::SchemaArtifactInvalid,
                format!("invalid renderer manifest: {e}"),
            )
        })?;
    let versions = &manifest["supportedPageSchemaVersions"];
    let mut container = UmContainer::open(file, limits)?;
    let baseline = container.file_rev()?;
    let notes: Vec<_> = container.notes_in_order().into_iter().cloned().collect();
    let registered_assets = container.read_export_assets(limits)?;
    let mut aliases = HashMap::new();
    let mut assets = Vec::new();
    for (index, (id, path, bytes)) in registered_assets.into_iter().enumerate() {
        let ext = Path::new(&path)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if !ext.bytes().all(|b| b.is_ascii_alphanumeric()) || ext.len() > 16 {
            return Err(UmError::new(
                ErrorCode::ManifestInvalid,
                "invalid asset extension",
            ));
        }
        let alias = format!("insum-asset-{index}.{ext}");
        if aliases.insert(id, alias.clone()).is_some() {
            return Err(UmError::new(
                ErrorCode::ManifestInvalid,
                "duplicate asset id",
            ));
        }
        assets.push(json!({"id":alias,"data":STANDARD.encode(bytes)}));
    }
    let mut pages = Vec::new();
    let mut old_pages = Vec::new();
    for note in &notes {
        match compare(&note.raw, versions) {
            PageVersion::Newer { version, supported } => return Err(UmError::new(
                ErrorCode::UnsupportedVersion,
                format!(
                    "page {:?} has schema version {version}; renderer supports up to {supported}",
                    note.title
                ),
            )
            .with_hint("Update insum and its renderer kit.")),
            PageVersion::Older { .. } => old_pages.push(note.id.clone()),
            _ => {}
        }
        let mut document = container.read_note(note, limits)?.doc;
        rewrite_image_ids(&mut document, &aliases);
        pages.push(json!({"order":note.order,"title":note.title.as_deref().unwrap_or(""),"document":document,"schema":note.schema,"schemaVersion":note.raw.get("schemaVersion")}));
    }
    let report = super::validate::run(
        &[file.to_owned()],
        false,
        Some(&kit.join("schema.json")),
        true,
        limits,
    )?;
    if report["valid"] != true {
        return Err(
            UmError::new(ErrorCode::SchemaMismatch, "document validation failed")
                .with_details(report),
        );
    }
    if insum_core::container::file_sha256(file)? != baseline {
        return Err(UmError::new(
            ErrorCode::ReadTorn,
            "input changed while preparing export",
        ));
    }
    let title = notes
        .first()
        .and_then(|n| n.title.as_deref())
        .unwrap_or("Document");
    let input = json!({"title":title,"created":"","modified":"","pages":pages,"images":assets,"options":{"showContents":true}});
    let mut child = Command::new("node")
        .arg("-e")
        .arg(DRIVER)
        .arg(kit.join("entry.mjs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| UmError::new(ErrorCode::IoError, format!("cannot start Node.js: {e}")))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let payload =
        serde_json::to_vec(&input).map_err(|e| UmError::new(ErrorCode::Internal, e.to_string()))?;
    let writer = std::thread::spawn(move || stdin.write_all(&payload));
    let rendered = child.wait_with_output()?;
    let write_result = writer
        .join()
        .map_err(|_| UmError::new(ErrorCode::Internal, "renderer input thread failed"))?;
    if !rendered.status.success() {
        return Err(UmError::new(
            ErrorCode::Internal,
            format!(
                "renderer failed: {}",
                String::from_utf8_lossy(&rendered.stderr)
            ),
        ));
    }
    write_result?;
    let rendered: Value = serde_json::from_slice(&rendered.stdout).map_err(|e| {
        UmError::new(
            ErrorCode::Internal,
            format!("invalid renderer response: {e}"),
        )
    })?;
    if rendered["contract"] != "inscriptum.node-renderer/output@1" {
        return Err(UmError::new(
            ErrorCode::Internal,
            "unsupported renderer output contract",
        ));
    }
    let files = rendered["files"]
        .as_array()
        .ok_or_else(|| UmError::new(ErrorCode::Internal, "renderer returned no files"))?;
    fs::create_dir(output)?;
    let result = (|| -> Result<(), UmError> {
        for entry in files {
            let name = entry["name"].as_str().ok_or_else(|| {
                UmError::new(ErrorCode::Internal, "renderer returned an unnamed file")
            })?;
            let path = Path::new(name);
            if name.contains('\\')
                || path
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
                || name.is_empty()
            {
                return Err(UmError::new(
                    ErrorCode::Internal,
                    "renderer returned unsafe file path",
                ));
            }
            let bytes = STANDARD
                .decode(entry["data"].as_str().unwrap_or(""))
                .map_err(|e| {
                    UmError::new(
                        ErrorCode::Internal,
                        format!("invalid renderer file data: {e}"),
                    )
                })?;
            if bytes.len() > limits.max_total_bytes {
                return Err(UmError::new(
                    ErrorCode::LimitExceeded,
                    "renderer output exceeds size limit",
                ));
            }
            let target = output.join(path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(target)?
                .write_all(&bytes)?;
        }
        if !output.join("index.html").is_file() {
            return Err(UmError::new(
                ErrorCode::Internal,
                "renderer omitted index.html",
            ));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(output);
    }
    result?;
    Ok(
        json!({"api_version":1,"output":output,"validation":report,"warnings":rendered["warnings"],"stats":rendered["stats"],"legacy_pages_without_migration":old_pages}),
    )
}

fn rewrite_image_ids(node: &mut Value, aliases: &HashMap<String, String>) {
    if node.get("type").and_then(Value::as_str) == Some("image")
        && let Some(id) = node.pointer_mut("/attrs/data/id")
        && let Some(alias) = id.as_str().and_then(|id| aliases.get(id))
    {
        *id = Value::String(alias.clone());
    }
    if let Some(children) = node.get_mut("content").and_then(Value::as_array_mut) {
        for child in children {
            rewrite_image_ids(child, aliases);
        }
    }
}
