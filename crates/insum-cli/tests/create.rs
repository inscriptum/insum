use assert_cmd::Command;
use serde_json::{Value, json};
use std::fs;
use std::process::Output;

fn run(args: &[&str]) -> Output {
    Command::cargo_bin("insum")
        .unwrap()
        .args(args)
        .output()
        .unwrap()
}
fn ok(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
fn fixture() -> (tempfile::TempDir, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new.um").to_string_lossy().into_owned();
    let schema = dir
        .path()
        .join("schema.json")
        .to_string_lossy()
        .into_owned();
    let mut artifact: Value =
        serde_json::from_slice(include_bytes!("../../../schema/inscriptum-schema.json")).unwrap();
    let mut nodes = artifact["nodes"].clone();
    let root = nodes.as_object_mut().unwrap().remove("noteDoc").unwrap();
    nodes["titleDoc"] = root;
    let mut plain = nodes.clone();
    let mut root = plain.as_object_mut().unwrap().remove("titleDoc").unwrap();
    root["content"] = json!("noteTitle? (block | attachment | image)+");
    plain["plainDoc"] = root;
    artifact["profiles"] = json!({"title":{"schema_version":5,"top_node":"titleDoc","nodes":nodes,"marks":artifact["marks"]},"plain":{"schema_version":4,"top_node":"plainDoc","nodes":plain,"marks":artifact["marks"]}});
    artifact["schema_hash"] = json!(insum_core::schema::compute_hash(&artifact));
    fs::write(&schema, artifact.to_string()).unwrap();
    (dir, path, schema)
}
#[test]
fn create_roundtrip_and_subsequent_page_and_property_writes() {
    let (_dir, path, schema) = fixture();
    let args = [
        "create",
        &path,
        "--title",
        "Привет 🌿",
        "--props",
        r#"{"description":"Описание | «тест»","status":"в работе","date":"2026-12-31","Пустое":""}"#,
        "--schema",
        &schema,
    ];
    let mut dry = args.to_vec();
    dry.push("--dry-run");
    assert_eq!(ok(run(&dry))["applied"], false);
    assert!(!std::path::Path::new(&path).exists());
    let created = ok(run(&args));
    assert_eq!(created["validation_capability"], "partial");
    assert_eq!(created["path"], path.replace('\\', "/"));
    let listing = ok(run(&["ls", &path]));
    assert_eq!(listing["notes"][0]["schemaVersion"], 5);
    let props = ok(run(&["props", &path]));
    let values = props["properties"].as_array().unwrap();
    for (name, value) in [
        ("description", "Описание | «тест»"),
        ("status", "в работе"),
        ("date", "2026-12-31"),
        ("Пустое", ""),
    ] {
        assert!(
            values
                .iter()
                .any(|p| p["name"] == name && p["value"] == value)
        );
    }
    let ops = json!({"api_version":1,"note_id":created["page_id"],"base_note_rev":props["note_rev"],"operations":[{"op":"set_property","name":"extra","value":"значение"}]});
    let ops_path = format!("{path}.json");
    fs::write(&ops_path, ops.to_string()).unwrap();
    ok(run(&[
        "apply", &path, "--schema", &schema, "--ops", &ops_path,
    ]));
    let page = format!("{path}.page.json");
    fs::write(&page, json!({"type":"plainDoc","content":[{"type":"paragraph","content":[{"type":"text","text":"Next"}]}]}).to_string()).unwrap();
    ok(run(&[
        "page", "add", &path, "--schema", &schema, "--input", &page,
    ]));
    assert_eq!(
        ok(run(&["ls", &path]))["notes"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        ok(run(&["validate", &path, "--schema", &schema]))["valid"],
        true
    );
    let prior = fs::read(&path).unwrap();
    assert!(!run(&args).status.success());
    assert_eq!(fs::read(&path).unwrap(), prior);
}
#[test]
fn invalid_input_and_missing_profile_leave_no_destination() {
    let (_dir, path, schema) = fixture();
    assert!(
        !run(&[
            "create", &path, "--title", "  ", "--props", "{}", "--schema", &schema
        ])
        .status
        .success()
    );
    let mut artifact: Value = serde_json::from_slice(&fs::read(&schema).unwrap()).unwrap();
    artifact.as_object_mut().unwrap().remove("profiles");
    artifact["schema_hash"] = json!(insum_core::schema::compute_hash(&artifact));
    fs::write(&schema, artifact.to_string()).unwrap();
    assert!(
        !run(&[
            "create", &path, "--title", "x", "--props", "{}", "--schema", &schema
        ])
        .status
        .success()
    );
    assert!(!std::path::Path::new(&path).exists());
}

#[test]
fn concurrent_creation_has_exactly_one_winner() {
    let (_dir, path, schema) = fixture();
    let spawn = || {
        std::process::Command::new(assert_cmd::cargo::cargo_bin!("insum"))
            .args([
                "create", &path, "--title", "race", "--props", "{}", "--schema", &schema,
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut first = spawn();
    let mut second = spawn();
    let statuses = [
        first.wait().unwrap().success(),
        second.wait().unwrap().success(),
    ];
    assert_eq!(statuses.iter().filter(|&&ok| ok).count(), 1);
    assert_eq!(
        ok(run(&["validate", &path, "--schema", &schema]))["valid"],
        true
    );
}

#[test]
fn empty_properties_default_and_invalid_json_are_safe() {
    let (_dir, path, schema) = fixture();
    for input in [
        "[]",
        "null",
        "{",
        r#"{"status":true}"#,
        r#"{"date":123}"#,
        r#"{"": "bad"}"#,
        r#"{"status":"one","status":"two"}"#,
    ] {
        let output = run(&[
            "create", &path, "--title", "Example", "--props", input, "--schema", &schema,
        ]);
        assert!(!output.status.success(), "accepted {input}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("--props"));
        assert!(!std::path::Path::new(&path).exists());
    }
    ok(run(&[
        "create", &path, "--title", "Example", "--schema", &schema,
    ]));
    let output = run(&["props", &path]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("PROPERTY_NOT_FOUND"));
}

#[cfg(unix)]
#[test]
fn create_handles_non_utf8_destination_in_preview_and_response() {
    use std::os::unix::ffi::OsStringExt;
    let (dir, _, schema) = fixture();
    let path = dir
        .path()
        .join(std::ffi::OsString::from_vec(b"new-\xff.um".to_vec()));
    // macOS filesystems reject invalid UTF-8 filenames; Linux also exercises the write.
    for dry_run in [true, false] {
        if !dry_run && cfg!(target_os = "macos") {
            continue;
        }
        let mut command = Command::cargo_bin("insum").unwrap();
        command
            .arg("create")
            .arg(&path)
            .args(["--title", "Example", "--schema", &schema]);
        if dry_run {
            command.arg("--dry-run");
        }
        let value = ok(command.output().unwrap());
        assert_eq!(value["path"], path.to_string_lossy().replace('\\', "/"));
        assert_eq!(value["applied"], !dry_run);
        assert_eq!(path.exists(), !dry_run);
    }
}

#[test]
fn oversized_title_and_raw_properties_are_rejected_before_parsing() {
    let (_dir, path, schema) = fixture();
    let oversized_title = "я".repeat(40);
    let oversized_invalid_props = "{".repeat(65);
    for (title, props) in [
        (oversized_title.as_str(), "{}"),
        ("ok", oversized_invalid_props.as_str()),
    ] {
        for dry_run in [false, true] {
            let mut cmd = Command::cargo_bin("insum").unwrap();
            cmd.args([
                "create", &path, "--title", title, "--props", props, "--schema", &schema,
            ])
            .env("UM_MAX_ENTRY_BYTES", "64");
            if dry_run {
                cmd.arg("--dry-run");
            }
            let output = cmd.output().unwrap();
            assert_eq!(output.status.code(), Some(5));
            assert!(String::from_utf8_lossy(&output.stderr).contains("LIMIT_EXCEEDED"));
            assert!(!std::path::Path::new(&path).exists());
        }
    }
}

#[test]
fn create_response_normalizes_relative_path() {
    let (dir, _, schema) = fixture();
    let output = Command::cargo_bin("insum")
        .unwrap()
        .current_dir(dir.path())
        .args([
            "create",
            "./new.um",
            "--title",
            "Example",
            "--schema",
            &schema,
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(ok(output)["path"], "new.um");
}
