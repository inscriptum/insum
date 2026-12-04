use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use insum_test_utils as fixtures;
use serde_json::{Value, json};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;

#[test]
fn export_help_exposes_the_html_format() {
    let output = Command::new(env!("CARGO_BIN_EXE_insum"))
        .args(["export", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("html"));
    let output = Command::new(env!("CARGO_BIN_EXE_insum"))
        .args(["export", "html", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("<FILE> <OUTPUT>"));
}

fn setup() -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let exe = tmp
        .path()
        .join(if cfg!(windows) { "insum.exe" } else { "insum" });
    fs::copy(env!("CARGO_BIN_EXE_insum"), &exe).unwrap();
    let kit = tmp.path().join("renderer");
    fs::create_dir(&kit).unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../schema-tests/fixtures/plugin-generated-0.19.0.json"),
        kit.join("schema.json"),
    )
    .unwrap();
    fs::write(
        kit.join("MANIFEST.json"),
        json!({"supportedPageSchemaVersions":{"title":4,"plain":3}}).to_string(),
    )
    .unwrap();
    fs::write(kit.join("entry.mjs"), r#"
export const NODE_RENDERER_INPUT_CONTRACT = 'test/input';
export async function renderNodeExport(input) {
  if (input.pages[0].schema !== 'title') throw new Error('missing page metadata');
  const html = `<html>${input.title} ${input.images[0]?.id || ''}</html>`;
  return {contract:'inscriptum.node-renderer/output@1', files:[{name:'index.html', data:Buffer.from(html).toString('base64')}, {name:'images/p.png', data:input.images[0].data}],warnings:[{code:'test-warning'}],stats:{pages:input.pages.length}};
}
"#).unwrap();
    (tmp, exe)
}

fn notebook(path: &Path, version: u64) {
    let mut n = fixtures::FixtureNote::title_page_v3(
        &fixtures::ulid_seq(1),
        "Example",
        &[],
        &[fixtures::paragraph(&[fixtures::text("content")])],
    );
    n.doc["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"image","attrs":{"data":{"id":"picture","filename":"image"}}}));
    let mut manifest = fixtures::manifest(std::slice::from_ref(&n));
    manifest["notes"][0]["schemaVersion"] = json!(version);
    manifest["assets"] = json!([{"id":"picture","path":"assets/a.png"}]);
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    zip.start_file("manifest.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    zip.start_file(format!("notes/{}.json", n.id), SimpleFileOptions::default())
        .unwrap();
    zip.write_all(n.doc.to_string().as_bytes()).unwrap();
    zip.start_file("assets/a.png", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"image bytes").unwrap();
    zip.finish().unwrap();
}

#[test]
fn real_renderer_exports_registered_image_when_available() {
    let Some(kit_path) = std::env::var_os("INSUM_TEST_RENDERER") else {
        return;
    };
    let (tmp, exe) = setup();
    fn copy_dir(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let dest = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &dest);
            } else {
                fs::copy(entry.path(), dest).unwrap();
            }
        }
    }
    fs::remove_dir_all(tmp.path().join("renderer")).unwrap();
    copy_dir(Path::new(&kit_path), &tmp.path().join("renderer"));
    let input = tmp.path().join("input.um");
    let output = tmp.path().join("site");
    notebook(&input, 4);
    let run = Command::new(exe)
        .arg("export")
        .arg("html")
        .arg(input)
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let report: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(report["stats"]["imageFiles"], 1);
    assert_eq!(report["stats"]["missingImages"], 0);
}

#[test]
fn exports_assets_reports_warnings_and_does_not_overwrite() {
    let (tmp, exe) = setup();
    let input = tmp.path().join("input.um");
    let output = tmp.path().join("site");
    notebook(&input, 4);
    let run = || {
        Command::new(&exe)
            .arg("export")
            .arg("html")
            .arg(&input)
            .arg(&output)
            .output()
            .unwrap()
    };
    let first = run();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let report: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(report["validation"]["valid"], true);
    assert_eq!(report["warnings"][0]["code"], "test-warning");
    assert_eq!(
        fs::read(output.join("images/p.png")).unwrap(),
        b"image bytes"
    );
    assert!(
        fs::read_to_string(output.join("index.html"))
            .unwrap()
            .contains("Example insum-asset-0.png")
    );
    let second = run();
    assert!(!second.status.success());
    assert_eq!(
        fs::read(output.join("images/p.png")).unwrap(),
        b"image bytes"
    );
}

#[test]
fn rejects_newer_page_before_starting_renderer() {
    let (tmp, exe) = setup();
    let input = tmp.path().join("input.um");
    let output = tmp.path().join("site");
    notebook(&input, 5);
    let run = Command::new(exe)
        .arg("export")
        .arg("html")
        .arg(input)
        .arg(&output)
        .output()
        .unwrap();
    assert!(!run.status.success());
    let error: Value = serde_json::from_slice(&run.stderr).unwrap();
    assert_eq!(error["error"]["code"], "UNSUPPORTED_VERSION");
    assert!(!output.exists());
}

#[test]
fn bounds_renderer_response_before_parsing() {
    let (tmp, exe) = setup();
    fs::write(tmp.path().join("renderer/entry.mjs"), "export const NODE_RENDERER_INPUT_CONTRACT='test'; export async function renderNodeExport() { return {data:'x'.repeat(2_000_000)}; }").unwrap();
    let input = tmp.path().join("input.um");
    let output = tmp.path().join("site");
    notebook(&input, 4);
    let run = Command::new(exe)
        .env("UM_MAX_TOTAL_BYTES", "8192")
        .arg("export")
        .arg("html")
        .arg(input)
        .arg(&output)
        .output()
        .unwrap();
    let error: Value = serde_json::from_slice(&run.stderr).unwrap();
    assert_eq!(error["error"]["code"], "LIMIT_EXCEEDED");
    assert!(!output.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_output_path_is_reported_without_panic() {
    use std::os::unix::ffi::OsStringExt;
    let (tmp, exe) = setup();
    let input = tmp.path().join("input.um");
    let output = tmp
        .path()
        .join(std::ffi::OsString::from_vec(b"site-\xff".to_vec()));
    notebook(&input, 4);
    let run = Command::new(exe)
        .arg("export")
        .arg("html")
        .arg(input)
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(output.join("index.html").is_file());
    let _: Value = serde_json::from_slice(&run.stdout).unwrap();
}
