use assert_cmd::Command;
use insum_test_utils::{FixtureNote, ulid_seq, write_um};
use serde_json::{Value, json};
use std::fs;
use std::process::Output;

fn cmd(args: &[&str]) -> Output {
    Command::cargo_bin("insum")
        .unwrap()
        .args(args)
        .output()
        .unwrap()
}
fn ok(o: Output) -> Value {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}
fn fixture() -> (tempfile::TempDir, String, String, String, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir
        .path()
        .join("notebook.um")
        .to_string_lossy()
        .into_owned();
    let schema = dir
        .path()
        .join("schema.json")
        .to_string_lossy()
        .into_owned();
    let mut art: Value =
        serde_json::from_slice(include_bytes!("../../../schema/inscriptum-schema.json")).unwrap();
    let mut nodes = art["nodes"].clone();
    let mut root = nodes.as_object_mut().unwrap().remove("noteDoc").unwrap();
    root["content"] = json!("noteTitle? (block | attachment | image)+");
    nodes["plainDoc"] = root;
    art["profiles"] = json!({"plain":{"top_node":"plainDoc","nodes":nodes,"marks":art["marks"]}});
    art["schema_hash"] = json!(insum_core::schema::compute_hash(&art));
    fs::write(&schema, art.to_string()).unwrap();
    write_um(
        std::path::Path::new(&file),
        &[FixtureNote::title_page(
            &ulid_seq(1),
            "Cover",
            "Summary",
            &[],
        )],
    )
    .unwrap();
    let input = dir.path().join("page.json");
    fs::write(&input,json!({"type":"plainDoc","content":[{"type":"noteTitle","content":[{"type":"text","text":"🚧 2026-12-30 · 01"}]},{"type":"paragraph","content":[{"type":"text","text":"content stays"}]}]}).to_string()).unwrap();
    let page = ok(cmd(&[
        "page",
        "add",
        &file,
        "--schema",
        &schema,
        "--input",
        input.to_str().unwrap(),
    ]));
    let id = page["page_id"].as_str().unwrap().to_owned();
    let read = ok(cmd(&["read", &file, "--note", &id, "--format", "json"]));
    let rev = read["notes"][0]["note_rev"].as_str().unwrap().to_owned();
    let block = read["notes"][0]["document"]["content"][0]["attrs"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    (dir, file, schema, id, rev, block)
}
#[test]
fn renames_consistently_without_changing_other_blocks() {
    let (_dir, file, schema, id, rev, block) = fixture();
    let before = fs::read(&file).unwrap();
    let args = [
        "page",
        "rename",
        &file,
        "--note",
        &id,
        "--title",
        "🔄 2026-12-30 · 01",
        "--base-note-rev",
        &rev,
        "--schema",
        &schema,
    ];
    let mut dry = args.to_vec();
    dry.push("--dry-run");
    ok(cmd(&dry));
    assert_eq!(before, fs::read(&file).unwrap());
    let old = ok(cmd(&["read", &file, "--note", &id, "--format", "json"]));
    let result = ok(cmd(&args));
    assert_eq!(result["page_id"], id);
    let new = ok(cmd(&[
        "read",
        &file,
        "--note",
        "🔄 2026-12-30 · 01",
        "--format",
        "json",
    ]));
    assert_eq!(new["notes"][0]["note_id"], id);
    assert_eq!(
        new["notes"][0]["document"]["content"][0]["attrs"]["id"],
        block
    );
    assert_eq!(
        new["notes"][0]["document"]["content"][1],
        old["notes"][0]["document"]["content"][1]
    );
    assert!(
        !cmd(&["read", &file, "--note", "🚧 2026-12-30 · 01"])
            .status
            .success()
    );
    assert_eq!(
        ok(cmd(&["validate", &file, "--schema", &schema]))["valid"],
        true
    );
    let after = fs::read(&file).unwrap();
    assert!(!cmd(&args).status.success());
    assert_eq!(fs::read(&file).unwrap(), after);
}
#[test]
fn direct_apply_title_changes_are_refused_without_writing() {
    let (dir, file, schema, id, rev, block) = fixture();
    let before = fs::read(&file).unwrap();
    for op in [
        json!({"op":"replace","id":block,"node":{"type":"noteTitle","content":[{"type":"text","text":"changed"}]}}),
        json!({"op":"replace_content","id":block,"content":[{"type":"text","text":"changed"}]}),
    ] {
        let ops = dir.path().join("ops.json");
        fs::write(
            &ops,
            json!({"api_version":1,"note_id":id,"base_note_rev":rev,"operations":[op]}).to_string(),
        )
        .unwrap();
        for dry in [true, false] {
            let mut a = vec![
                "apply",
                &file,
                "--schema",
                &schema,
                "--ops",
                ops.to_str().unwrap(),
            ];
            if dry {
                a.push("--dry-run");
            }
            assert!(!cmd(&a).status.success());
            assert_eq!(before, fs::read(&file).unwrap());
        }
    }
}
#[test]
fn duplicate_and_invalid_titles_refuse_without_writing() {
    let (_dir, file, schema, id, rev, _) = fixture();
    let before = fs::read(&file).unwrap();
    for title in ["Cover", "", "new\nline"] {
        assert!(
            !cmd(&[
                "page",
                "rename",
                &file,
                "--note",
                &id,
                "--title",
                title,
                "--base-note-rev",
                &rev,
                "--schema",
                &schema
            ])
            .status
            .success()
        );
        assert_eq!(before, fs::read(&file).unwrap());
    }
}

fn rewrite_fixture(file: &str, alter_manifest: bool, add_asset: bool) {
    use std::io::{Read, Write};
    let raw = fs::read(file).unwrap();
    let mut input = zip::ZipArchive::new(std::io::Cursor::new(raw)).unwrap();
    let mut entries = Vec::new();
    for i in 0..input.len() {
        let mut entry = input.by_index(i).unwrap();
        let name = entry.name().unwrap().into_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        if name == "manifest.json" && alter_manifest {
            let mut manifest: Value = serde_json::from_slice(&data).unwrap();
            manifest["notes"][1]["title"] = json!("stale title");
            data = serde_json::to_vec(&manifest).unwrap();
        }
        entries.push((name, data));
    }
    if add_asset {
        entries.push(("assets/keep.bin".into(), vec![0, 1, 2, 255]));
    }
    let mut writer = zip::ZipWriter::new(fs::File::create(file).unwrap());
    for (name, data) in entries {
        writer
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&data).unwrap();
    }
    writer.finish().unwrap();
}
#[test]
fn already_inconsistent_title_is_rejected_without_repairing_it() {
    let (_dir, file, schema, id, _rev, _block) = fixture();
    rewrite_fixture(&file, true, false);
    let page = ok(cmd(&["read", &file, "--note", &id, "--format", "json"]));
    let rev = page["notes"][0]["note_rev"].as_str().unwrap();
    let before = fs::read(&file).unwrap();
    let output = cmd(&[
        "page",
        "rename",
        &file,
        "--note",
        &id,
        "--title",
        "new",
        "--base-note-rev",
        rev,
        "--schema",
        &schema,
    ]);
    assert!(!output.status.success());
    assert_eq!(before, fs::read(&file).unwrap());
}
#[test]
fn renamed_container_preserves_unrelated_asset() {
    use std::io::Read;
    let (_dir, file, schema, id, _rev, _block) = fixture();
    rewrite_fixture(&file, false, true);
    let page = ok(cmd(&["read", &file, "--note", &id, "--format", "json"]));
    let rev = page["notes"][0]["note_rev"].as_str().unwrap();
    ok(cmd(&[
        "page",
        "rename",
        &file,
        "--note",
        &id,
        "--title",
        "new",
        "--base-note-rev",
        rev,
        "--schema",
        &schema,
    ]));
    let mut zip = zip::ZipArchive::new(fs::File::open(&file).unwrap()).unwrap();
    let mut actual = Vec::new();
    zip.by_name("assets/keep.bin")
        .unwrap()
        .read_to_end(&mut actual)
        .unwrap();
    assert_eq!(actual, vec![0, 1, 2, 255]);
}
