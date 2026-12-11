use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command;
use insum_core::container::file_sha256;
use insum_test_utils::{self as fixtures, FixtureNote};
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;

const TITLE: &str = "Страница | «кавычки» \\ [скобки]";

#[test]
fn versioned_plain_profile_creates_and_reads_plain_doc() {
    let fixture = Fixture::new();
    let mut artifact: Value = serde_json::from_slice(&fs::read(&fixture.schema).unwrap()).unwrap();
    let mut nodes = artifact["nodes"].clone();
    let mut root = nodes.as_object_mut().unwrap().remove("noteDoc").unwrap();
    root["content"] = json!("noteTitle? (block | attachment | image)+");
    nodes["plainDoc"] = root;
    artifact["profiles"] =
        json!({"plain": {"top_node": "plainDoc", "nodes": nodes, "marks": artifact["marks"]}});
    artifact["schema_hash"] = json!(insum_core::schema::compute_hash(&artifact));
    fs::write(&fixture.schema, artifact.to_string()).unwrap();
    response(fixture.run(document("profile page").to_string(), true));
    let result = response(fixture.run(document("profile page").to_string(), false));
    let id = result["page_id"].as_str().unwrap();
    let stored: Value =
        serde_json::from_slice(&read_entry(&fixture.path, &format!("notes/{id}.json"))).unwrap();
    assert_eq!(stored["type"], "plainDoc");
    let parsed = insum_core::model::NoteDoc::parse(stored).unwrap();
    assert_eq!(parsed.doc["type"], "plainDoc");
}

struct Fixture {
    temp: tempfile::TempDir,
    path: PathBuf,
    schema: PathBuf,
    manifest: Value,
    title_page: Value,
    title_path: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("journal.um");
        let schema = temp.path().join("schema.json");
        fs::write(
            &schema,
            include_bytes!("../../../schema/inscriptum-schema.json"),
        )
        .unwrap();

        let title = FixtureNote::title_page_v3(
            &fixtures::ulid_seq(1),
            "Журнал",
            &[fixtures::note_property("description", &["Текст"])],
            &[fixtures::paragraph(&[fixtures::text("Содержимое")])],
        );
        let title_page = title.doc.clone();
        let title_path = format!("notes/{}.json", title.id);
        let mut manifest = fixtures::manifest(&[title]);
        manifest["notes"][0]["unknown"] = json!({"keep": true});
        manifest["notes"][0]["title"] = json!("Устаревший заголовок");
        manifest["notes"][0]["order"] = json!(4);
        manifest["notes"][0]["schemaVersion"] = json!(4);
        manifest["future"] = json!([1, "keep"]);
        manifest["assets"] = json!([{"id": "sample", "path": "assets/sample.png"}]);
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, bytes) in [
            ("manifest.json", manifest.to_string().into_bytes()),
            (&title_path, title_page.to_string().into_bytes()),
            ("assets/sample.png", vec![0, 255, 128]),
            ("extension/extra.bin", vec![50, 150]),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(&bytes).unwrap();
        }
        zip.finish().unwrap();
        Self {
            temp,
            path,
            schema,
            manifest,
            title_page,
            title_path,
        }
    }

    fn add(&self) -> Command {
        let mut command = Command::cargo_bin("insum").unwrap();
        command
            .args(["page", "add"])
            .arg(&self.path)
            .arg("--schema")
            .arg(&self.schema);
        command
    }

    fn run(&self, input: impl AsRef<[u8]>, dry_run: bool) -> Output {
        let mut command = self.add();
        command
            .args(["--input", "-"])
            .write_stdin(input.as_ref().to_vec());
        if dry_run {
            command.arg("--dry-run");
        }
        command.output().unwrap()
    }
}

fn read_entry(path: &Path, name: &str) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
    let mut bytes = Vec::new();
    zip.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

fn response(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn error(output: Output, code: &str) -> Value {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], code, "{error}");
    error["error"].clone()
}

fn document(title: &str) -> Value {
    let linked = json!({
        "type": "text",
        "text": "Ссылка | <>&",
        "marks": [{"type": "link", "attrs": {"href": "https://example.org/?a=1&b=2"}}]
    });
    let table = fixtures::table(&[fixtures::table_row(
        None,
        &[json!({
            "type": "tableHeader",
            "content": [fixtures::paragraph(&[fixtures::text("Ячейка | <>&")])]
        })],
    )]);
    fixtures::plain_doc(&[
        fixtures::paragraph(&[fixtures::text(title)]),
        fixtures::paragraph(&[linked]),
        fixtures::bullet_list(&["список"]),
        table,
    ])
}

#[test]
fn preview_and_commit_preserve_container_and_pm_json() {
    let fixture = Fixture::new();
    let doc = document(TITLE);
    let before = fs::read(&fixture.path).unwrap();
    let old_file_rev = file_sha256(&fixture.path).unwrap();
    let preview = response(fixture.run(doc.to_string(), true));
    assert_eq!(preview["api_version"], 1);
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["old_file_rev"], old_file_rev);
    assert_eq!(preview["warnings"][0]["code"], "SCHEMA_FAMILY_UNCOVERED");
    for field in ["page_id", "created_ids", "new_file_rev", "new_page_rev"] {
        assert!(preview.get(field).is_none(), "{field}");
    }
    assert_eq!(fs::read(&fixture.path).unwrap(), before);

    let input = fixture.temp.path().join("page.json");
    fs::write(&input, doc.to_string()).unwrap();
    let result = response(fixture.add().arg("--input").arg(&input).output().unwrap());
    assert_eq!(result["applied"], true);
    assert_eq!(result["dry_run"], false);
    assert_eq!(result["old_file_rev"], old_file_rev);
    assert_eq!(result["new_file_rev"], file_sha256(&fixture.path).unwrap());
    assert_ne!(result["new_file_rev"], old_file_rev);
    assert_eq!(result["warnings"][0]["code"], "SCHEMA_FAMILY_UNCOVERED");

    let id = result["page_id"].as_str().unwrap();
    assert!(
        regex::Regex::new(r"^[0-7][0-9A-HJKMNP-TV-Z]{25}$")
            .unwrap()
            .is_match(id)
    );
    let new_path = format!("notes/{id}.json");
    let manifest: Value =
        serde_json::from_slice(&read_entry(&fixture.path, "manifest.json")).unwrap();
    let mut preserved_manifest = manifest;
    let descriptor = preserved_manifest["notes"]
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(preserved_manifest, fixture.manifest);
    assert_eq!(descriptor["id"], id);
    assert_eq!(descriptor["path"], new_path);
    assert_eq!(descriptor["order"], 5);
    assert_eq!(descriptor["schema"], "plain");
    assert_eq!(descriptor["title"], TITLE);
    assert_eq!(descriptor["features"]["block_ids"], 1);

    let mut payload: Value = serde_json::from_slice(&read_entry(&fixture.path, &new_path)).unwrap();
    let ids = result["created_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 9);
    assert_eq!(preview["would_create_count"], ids.len());
    let mut seen = HashSet::new();
    for item in ids {
        let node = payload
            .pointer_mut(item["pointer"].as_str().unwrap())
            .unwrap();
        assert_eq!(node["type"], item["type"]);
        assert_eq!(node["attrs"]["id"], item["id"]);
        assert!(seen.insert(&item["id"]));
        let attrs = node["attrs"].as_object_mut().unwrap();
        attrs.remove("id");
        if attrs.is_empty() {
            node.as_object_mut().unwrap().remove("attrs");
        }
    }
    assert_eq!(payload, doc);

    assert_eq!(
        read_entry(&fixture.path, &fixture.title_path),
        fixture.title_page.to_string().as_bytes()
    );
    assert_eq!(
        &read_entry(&fixture.path, "assets/sample.png"),
        &[0, 255, 128]
    );
    assert_eq!(
        &read_entry(&fixture.path, "extension/extra.bin"),
        &[50, 150]
    );

    let read = response(
        Command::cargo_bin("insum")
            .unwrap()
            .arg("read")
            .arg(&fixture.path)
            .args(["--note", TITLE])
            .output()
            .unwrap(),
    );
    assert_eq!(read["notes"][0]["note_id"], id);
    assert_eq!(read["notes"][0]["note_rev"], result["new_page_rev"]);

    let before_duplicate = fs::read(&fixture.path).unwrap();
    let duplicate = error(fixture.run(doc.to_string(), false), "WRITE_CONFLICT");
    assert_eq!(duplicate["details"], json!({"title": TITLE, "page_id": id}));
    assert_eq!(fs::read(&fixture.path).unwrap(), before_duplicate);
}

#[test]
fn rejects_invalid_input_schema_ids_and_root_content_without_writing() {
    let fixture = Fixture::new();
    let before = fs::read(&fixture.path).unwrap();
    let mut id_doc = document(TITLE);
    id_doc["content"][2]["content"][0]["attrs"]["id"] = Value::Null;
    let mut unknown = document(TITLE);
    unknown["content"][0]["content"][0]["type"] = json!("unsupportedInline");
    let mut invalid_content = document(TITLE);
    invalid_content["content"][2]["content"][0]["content"] =
        json!([fixtures::text("not a paragraph")]);
    let invalid_root = fixtures::plain_doc(&[fixtures::text("not a block")]);
    for (input, code) in [
        ("{".to_owned(), "NOTE_JSON_INVALID"),
        (format!("{} {{}}", document(TITLE)), "NOTE_JSON_INVALID"),
        (
            json!({"type":"doc", "content":[]}).to_string(),
            "NOTE_DOC_INVALID",
        ),
        (id_doc.to_string(), "BLOCK_ID_IMMUTABLE"),
        (unknown.to_string(), "UNSUPPORTED_NODE_TYPE"),
        (invalid_content.to_string(), "CONTENT_NOT_ALLOWED"),
        (invalid_root.to_string(), "CONTENT_NOT_ALLOWED"),
    ] {
        error(fixture.run(input, false), code);
        assert_eq!(fs::read(&fixture.path).unwrap(), before);
    }

    let mut mismatched: Value =
        serde_json::from_slice(&fs::read(&fixture.schema).unwrap()).unwrap();
    mismatched["schema_hash"] = json!("sha256:bad");
    fs::write(&fixture.schema, mismatched.to_string()).unwrap();
    error(
        fixture.run(document(TITLE).to_string(), false),
        "SCHEMA_MISMATCH",
    );
    assert_eq!(fs::read(&fixture.path).unwrap(), before);
}

#[test]
fn dirty_lease_refuses_write_and_preserves_archive() {
    let fixture = Fixture::new();
    let before = fs::read(&fixture.path).unwrap();
    let lease_path = fixture.temp.path().join(".journal.um.insum-lease");
    // A fresh unreadable lease blocks writes conservatively on every platform.
    fs::write(&lease_path, b"{").unwrap();
    let locked = error(
        fixture.run(document(TITLE).to_string(), false),
        "WRITE_LOCKED",
    );
    assert!(locked["message"].as_str().unwrap().contains("lease"));
    assert_eq!(fs::read(&fixture.path).unwrap(), before);
    assert!(lease_path.exists());
    assert!(!fixture.temp.path().join(".journal.um.insum-lock").exists());
}

#[test]
fn duplicate_actual_title_is_detected_when_the_descriptor_is_stale() {
    let fixture = Fixture::new();
    let before = fs::read(&fixture.path).unwrap();
    for dry_run in [true, false] {
        let duplicate = error(
            fixture.run(document("Журнал").to_string(), dry_run),
            "WRITE_CONFLICT",
        );
        assert_eq!(duplicate["details"]["title"], "Журнал");
        assert_eq!(duplicate["details"]["page_id"], fixtures::ulid_seq(1));
        assert_eq!(fs::read(&fixture.path).unwrap(), before);
    }
}

#[test]
fn a_full_artifact_enforces_its_root_rule() {
    let fixture = Fixture::new();
    let before = fs::read(&fixture.path).unwrap();
    let mut artifact: Value = serde_json::from_slice(&fs::read(&fixture.schema).unwrap()).unwrap();
    artifact["validation_capability"] = json!("full");
    artifact["validation_limits"] = json!([]);
    artifact["nodes"]["noteDoc"]["content"] = json!("heading+");
    artifact["schema_hash"] = json!(insum_core::schema::compute_hash(&artifact));
    fs::write(&fixture.schema, artifact.to_string()).unwrap();
    for dry_run in [true, false] {
        error(
            fixture.run(document(TITLE).to_string(), dry_run),
            "CONTENT_NOT_ALLOWED",
        );
        assert_eq!(fs::read(&fixture.path).unwrap(), before);
    }
    let heading = fixtures::plain_doc(&[json!({"type":"heading"})]);
    let committed = response(fixture.run(heading.to_string(), false));
    assert_eq!(committed["warnings"], json!([]));
}

#[test]
fn dry_run_and_commit_enforce_limits_on_the_resulting_manifest() {
    let fixture = Fixture::new();
    let before = fs::read(&fixture.path).unwrap();
    let doc = fixtures::plain_doc(&[json!({"type":"paragraph"})]);
    let entry_limit = (fixture.manifest.to_string().len() + 10).to_string();
    for (limit, value) in [("UM_MAX_DEPTH", "4"), ("UM_MAX_ENTRY_BYTES", &entry_limit)] {
        for dry_run in [true, false] {
            let mut command = fixture.add();
            command
                .args(["--input", "-"])
                .env(limit, value)
                .write_stdin(doc.to_string());
            if dry_run {
                command.arg("--dry-run");
            }
            let result = error(command.output().unwrap(), "LIMIT_EXCEEDED");
            assert!(result["message"].as_str().unwrap().contains(limit));
            assert_eq!(fs::read(&fixture.path).unwrap(), before);
        }
    }
}

#[test]
fn response_budget_truncates_ids_and_diagnostics_but_keeps_the_full_write() {
    let fixture = Fixture::new();
    let doc = fixtures::plain_doc(&vec![
        json!({"type":"paragraph", "attrs":{"unknown":true}});
        1000
    ]);
    for dry_run in [true, false] {
        let mut command = fixture.add();
        command
            .args(["--input", "-"])
            // Leave room for the response envelope and first diagnostic,
            // whose serialized path/message sizes vary across platforms.
            .env("UM_MAX_OUTPUT_BYTES", "2048")
            .write_stdin(doc.to_string());
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert!(output.stdout.len() <= 2048, "{} bytes", output.stdout.len());
        let result = response(output);
        assert_eq!(result["truncated"], true);
        assert_eq!(result["complete"], false);
        assert_eq!(result["warnings_total"], 1001);
        assert_eq!(result["warnings"][0]["code"], "SCHEMA_FAMILY_UNCOVERED");
        assert!(
            result["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning["code"] == "OUTPUT_BUDGET")
        );
        if dry_run {
            assert_eq!(result["would_create_count"], 1000);
        } else {
            assert_eq!(result["created_ids_total"], 1000);
            assert!(result["created_ids"].as_array().unwrap().len() < 1000);
            let id = result["page_id"].as_str().unwrap();
            let payload = read_entry(&fixture.path, &format!("notes/{id}.json"));
            let doc: Value = serde_json::from_slice(&payload).unwrap();
            assert!(
                doc["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|node| node["attrs"]["id"].is_string())
            );
        }
    }
}
