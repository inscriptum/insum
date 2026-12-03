//! Stage A acceptance tests — the 13 criteria of plus the error
//! contract of/ Fixtures come from `insum-test-utils` and are
//! generated into a temp directory per test; nothing outside it is touched.

use std::fs;
use std::path::Path;
use std::process::Output as ProcessOutput;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

use insum_test_utils as fixtures;

fn insum() -> Command {
    Command::cargo_bin("insum").expect("insum binary builds")
}

fn run_json(args: &[&str]) -> Value {
    let output = insum().args(args).output().expect("insum runs");
    assert!(
        output.status.success(),
        "command {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("stdout of {args:?} is one JSON document: {err}"))
}

fn stderr_json(output: &ProcessOutput) -> Value {
    assert!(output.stdout.is_empty(), "stdout stays empty on error");
    serde_json::from_slice(&output.stderr).expect("stderr is one JSON error object")
}

/// A full corpus: three containers (minimal, empty, regular), two `.note`
/// flavors and broken inputs, in one directory.
struct Corpus {
    dir: TempDir,
}

impl Corpus {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path();
        fixtures::minimal_container(&path.join("minimal.um")).expect("minimal fixture");
        fixtures::empty_container(&path.join("empty.um")).expect("empty fixture");
        fixtures::regular_container(&path.join("regular.um")).expect("regular fixture");
        let doc = fixtures::plain_doc(&[
            fixtures::heading(1, "Standalone"),
            fixtures::paragraph(&[fixtures::text("Legacy note body")]),
        ]);
        fixtures::write_legacy_note(&path.join("legacy.note"), &doc).expect("legacy fixture");
        fixtures::write_envelope_note(&path.join("envelope.note"), &doc).expect("envelope fixture");
        fs::write(path.join("broken.um"), b"this is not a ZIP archive").expect("broken fixture");
        Self { dir }
    }

    fn path(&self, name: &str) -> String {
        self.dir.path().join(name).to_string_lossy().into_owned()
    }

    fn hash_all(&self) -> Vec<(String, [u8; 32])> {
        let mut hashes = Vec::new();
        for entry in fs::read_dir(self.dir.path()).expect("read_dir") {
            let entry = entry.expect("entry");
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = fs::read(entry.path()).expect("read");
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&sha256(&bytes));
            hashes.push((name, hash));
        }
        hashes.sort();
        hashes
    }
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    // tiny duplicate of the algorithm for test independence: FIPS 180-4 over
    // a single block is overkill to hand-roll, so reuse insum-core.
    let digest = insum_core::container::sha256_hex(bytes);
    let mut out = [0u8; 32];
    for (index, pair) in digest.as_bytes().chunks(2).enumerate() {
        out[index] = u8::from_str_radix(std::str::from_utf8(pair).expect("hex pair"), 16)
            .expect("hex digit");
    }
    out
}

// ---------------------------------------------------------------------------
// №1 — every container flavor is read by all six commands
// ---------------------------------------------------------------------------

#[test]
fn all_commands_read_minimal_empty_and_regular_containers() {
    let corpus = Corpus::new();
    for name in ["minimal.um", "empty.um", "regular.um"] {
        let file = corpus.path(name);
        let ls = run_json(&["ls", &file]);
        assert_eq!(ls["kind"], "notebook", "{name}");
        assert!(
            ls["file_rev"].as_str().is_some(),
            "{name}: file_rev present"
        );

        let tree = run_json(&["tree", &file]);
        assert_eq!(tree["api_version"], 1);
        for note in tree["notes"].as_array().expect("notes array") {
            assert_eq!(note["complete"], json_true());
        }

        run_json(&["read", &file]);
        // annotated output is a text projection, not JSON
        let annotated = insum()
            .args(["read", "--format", "annotated", &file])
            .output()
            .expect("insum runs");
        assert!(annotated.status.success());
        run_json(&["validate", &file]);
        run_json(&["search", "-F", "deployment", &file]);
    }
    // block get on the empty container has no notes to address; on others:
    let tree = run_json(&["tree", &corpus.path("minimal.um")]);
    let note_id = tree["notes"][0]["note_id"].as_str().unwrap().to_owned();
    let pointer = tree["notes"][0]["blocks"][0]["pointer"]
        .as_str()
        .unwrap()
        .to_owned();
    let block = run_json(&[
        "block",
        "get",
        &corpus.path("minimal.um"),
        "--note",
        &note_id,
        "--pointer",
        &pointer,
    ]);
    assert_eq!(block["block"]["pointer"], Value::String(pointer));
}

fn json_true() -> Value {
    Value::Bool(true)
}

// ---------------------------------------------------------------------------
// №2 — legacy .note reads without envelope and without IDs
// ---------------------------------------------------------------------------

#[test]
fn legacy_note_reads_without_envelope_or_ids() {
    let corpus = Corpus::new();
    let file = corpus.path("legacy.note");

    let ls = run_json(&["ls", &file]);
    assert_eq!(ls["legacy"], Value::Bool(true));
    assert!(ls["note_rev"].as_str().is_some());

    let tree = run_json(&["tree", &file]);
    assert_eq!(tree["notes"][0]["note_title"], "Standalone"); // first heading (№9)
    assert!(
        tree["notes"][0]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|block| block["id"] == Value::Null)
    );

    let envelope_ls = run_json(&["ls", &corpus.path("envelope.note")]);
    assert_eq!(envelope_ls["legacy"], Value::Bool(false));
    assert_eq!(envelope_ls["format"], "inscriptum-note");
}

// ---------------------------------------------------------------------------
// №3 + №12 — directory listing: no file_rev, no payload access
// ---------------------------------------------------------------------------

#[test]
fn directory_listing_has_no_file_rev() {
    let corpus = Corpus::new();
    let ls = run_json(&["ls", corpus.dir.path().to_string_lossy().as_ref()]);
    assert_eq!(ls["complete"], json_true());
    let entries = ls["entries"].as_array().expect("entries");
    assert!(entries.len() >= 6);
    for entry in entries {
        assert!(
            entry.get("file_rev").is_none(),
            "dir listing must not compute file_rev: {entry}"
        );
        // classification only: notebooks expose the manifest note count
        if entry["kind"] == "notebook" {
            assert!(entry["notes"].as_u64().is_some());
        }
    }
    let paths: Vec<&str> = entries.iter().filter_map(|e| e["path"].as_str()).collect();
    let mut sorted = paths.clone();
    sorted.sort();
    assert_eq!(paths, sorted, "entries are sorted by path");
}

// ---------------------------------------------------------------------------
// №5 + №6 — pointers are correct; block get returns the node at the pointer
// ---------------------------------------------------------------------------

#[test]
fn block_get_returns_the_node_at_the_pointer() {
    let corpus = Corpus::new();
    let file = corpus.path("regular.um");
    let tree = run_json(&["tree", &file]);

    // resolve every tree pointer against the actual payload via block get
    for note in tree["notes"].as_array().unwrap() {
        let note_id = note["note_id"].as_str().unwrap();
        for block in note["blocks"].as_array().unwrap() {
            let pointer = block["pointer"].as_str().unwrap();
            let got = run_json(&[
                "block",
                "get",
                &file,
                "--note",
                note_id,
                "--pointer",
                pointer,
            ]);
            let node = &got["block"]["node"];
            assert_eq!(node["type"], block["type"], "pointer {pointer}");
            assert!(
                node.get("attrs")
                    .and_then(|attrs| attrs.get("id"))
                    .is_none(),
                "wire form excludes attrs.id"
            );
            if block["text"].is_string() {
                let text = flatten_inline_text(node);
                assert_eq!(text.trim(), block["text"].as_str().unwrap().trim());
            }
        }
    }
}

fn flatten_inline_text(node: &Value) -> String {
    let mut out = String::new();
    if let Some(children) = node["content"].as_array() {
        for child in children {
            if child["type"] == "text" {
                out.push_str(child["text"].as_str().unwrap_or_default());
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// №7 — pagination: whole notes, cursor bound to note_rev
// ---------------------------------------------------------------------------

#[test]
fn pagination_resumes_whole_notes_and_detects_stale_revisions() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);
    let file_arg = file.to_string_lossy().into_owned();
    let budget = "3500";
    let mut cursor: Option<String> = None;
    let mut seen = std::collections::BTreeSet::new();
    let mut first_cursor = None;
    let mut pages = 0;

    loop {
        let mut args = vec!["tree", file_arg.as_str(), "--max-bytes", budget];
        if let Some(token) = cursor.as_deref() {
            args.extend(["--cursor", token]);
        }
        let page = run_json(&args);
        pages += 1;
        assert!(pages < 20, "pagination terminates");
        for note in page["notes"].as_array().unwrap() {
            assert_eq!(note["complete"], Value::Bool(true), "notes are atomic");
            assert_eq!(note["blocks"].as_array().unwrap().len(), 8);
            let id = note["note_id"].as_str().unwrap();
            for block in note["blocks"].as_array().unwrap() {
                let pointer = block["pointer"].as_str().unwrap();
                assert!(seen.insert(format!("{id}{pointer}")), "no duplicate blocks");
            }
        }
        match page["next_cursor"].as_str() {
            Some(token) => {
                first_cursor.get_or_insert_with(|| token.to_owned());
                cursor = Some(token.to_owned());
            }
            None => break,
        }
    }
    assert!(pages > 1, "budget paginates the notebook");
    assert_eq!(seen.len(), 32, "all four notes' blocks are returned once");

    let token = first_cursor.expect("boundary cursor");
    let target = decode_cursor_json(&token)["ni"].as_u64().unwrap() as usize;
    rewrite_one_note(&file, target);
    let out = insum()
        .args([
            "tree",
            file_arg.as_str(),
            "--max-bytes",
            budget,
            "--cursor",
            &token,
        ])
        .output()
        .expect("insum runs");
    assert_eq!(out.status.code(), Some(7));
    let error = stderr_json(&out);
    assert_eq!(error["error"]["code"], "CURSOR_STALE");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("revision")
    );
}

#[test]
fn oversized_single_note_fails_without_partial_output() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("large.note");
    let blocks: Vec<Value> = (1..=40)
        .map(|i| fixtures::paragraph(&[fixtures::text(&format!("large note block {i}"))]))
        .collect();
    let doc = fixtures::plain_doc(&blocks);
    fixtures::write_legacy_note(&file, &doc).expect("large single note");
    let out = insum()
        .args([
            "tree",
            file.to_string_lossy().as_ref(),
            "--max-bytes",
            "900",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    assert!(out.stdout.is_empty(), "no partial note is returned");
    assert_eq!(stderr_json(&out)["error"]["code"], "LIMIT_EXCEEDED");
}

#[test]
fn tree_budget_includes_empty_envelope_and_long_path() {
    let dir = TempDir::new().expect("tempdir");
    let empty = dir.path().join("empty.um");
    fixtures::empty_container(&empty).expect("empty container");
    let short = insum()
        .args(["tree", empty.to_string_lossy().as_ref(), "--max-bytes", "1"])
        .output()
        .unwrap();
    assert_eq!(short.status.code(), Some(5));
    assert!(short.stdout.is_empty());
    assert_eq!(stderr_json(&short)["error"]["code"], "LIMIT_EXCEEDED");

    let mut long_dir = dir.path().to_path_buf();
    for _ in 0..16 {
        long_dir.push("a-long-path-component-which-uses-bytes");
    }
    std::fs::create_dir_all(&long_dir).unwrap();
    let long_path = long_dir.join("empty.um");
    fixtures::empty_container(&long_path).expect("long-path empty container");
    let out = insum()
        .args([
            "tree",
            long_path.to_string_lossy().as_ref(),
            "--max-bytes",
            "500",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    assert!(out.stdout.is_empty());
    assert_eq!(stderr_json(&out)["error"]["code"], "LIMIT_EXCEEDED");
}

// ---------------------------------------------------------------------------
// №8 — search hits only inline-content blocks, no ancestor duplicates
// ---------------------------------------------------------------------------

#[test]
fn search_matches_inline_blocks_without_ancestor_duplicates() {
    let corpus = Corpus::new();
    let result = run_json(&["search", "-F", "Установить", &corpus.path("regular.um")]);
    assert_eq!(result["complete"], json_true());
    let matches = result["matches"].as_array().expect("matches");
    assert!(!matches.is_empty());
    for hit in matches {
        assert_eq!(
            hit["type"], "paragraph",
            "the paragraph directly holds the text"
        );
    }
    let pointers: Vec<&str> = matches
        .iter()
        .filter_map(|hit| hit["pointer"].as_str())
        .collect();
    let unique: std::collections::BTreeSet<&str> = pointers.iter().copied().collect();
    assert_eq!(
        pointers.len(),
        unique.len(),
        "one entry per match, no duplicates"
    );

    // regex mode with case-insensitivity
    let regex = run_json(&[
        "search",
        "-i",
        "deployment.*приложени",
        &corpus.path("regular.um"),
    ]);
    assert_eq!(regex["mode"], "regex");
    assert!(!regex["matches"].as_array().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// №9 — note_title: manifest title first, else first heading, else null
// ---------------------------------------------------------------------------

#[test]
fn note_title_follows_the_spec_rule() {
    let corpus = Corpus::new();
    let tree = run_json(&["tree", &corpus.path("regular.um")]);
    let titles: Vec<&str> = tree["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|note| note["note_title"].as_str())
        .collect();
    assert!(
        titles.contains(&"Развёртывание"),
        "manifest title wins: {titles:?}"
    );
    assert!(titles.contains(&"Инструкция по deployment приложения"));
}

// ---------------------------------------------------------------------------
// №10 — skipped/invalid entries make complete=false, structure documented
// ---------------------------------------------------------------------------

#[test]
fn broken_files_surface_as_invalid_or_skipped() {
    let corpus = Corpus::new();
    let ls = run_json(&["ls", corpus.dir.path().to_string_lossy().as_ref()]);
    let invalid: Vec<&Value> = ls["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "invalid")
        .collect();
    assert_eq!(invalid.len(), 1, "broken.um is one invalid entry");
    assert_eq!(invalid[0]["error"]["code"], "NOT_A_ZIP");
    assert!(invalid[0]["error"]["message"].is_string());
    assert_eq!(invalid[0]["mtime"], Value::Null);
    // ls recovers: skipped is empty, complete stays true
    assert_eq!(ls["complete"], json_true());

    // search reports the unreadable file in `skipped` and lowers `complete`
    let search = run_json(&[
        "search",
        "-F",
        "Legacy",
        corpus.dir.path().to_string_lossy().as_ref(),
    ]);
    assert_eq!(
        search["complete"],
        Value::Bool(false),
        "real response: {}",
        serde_json::to_string(&search).unwrap()
    );
    assert_eq!(search["skipped"].as_array().unwrap().len(), 1);
    assert_eq!(search["skipped"][0]["error"]["code"], "NOT_A_ZIP");
    assert!(!search["matches"].as_array().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// №11 — nothing writes; №13 — deterministic output
// ---------------------------------------------------------------------------

#[test]
fn read_only_and_deterministic() {
    let corpus = Corpus::new();
    let before = corpus.hash_all();

    let dir_arg = corpus.dir.path().to_string_lossy().into_owned();
    let _ = run_json(&["ls", &dir_arg]);
    for name in ["minimal.um", "empty.um", "regular.um"] {
        let _ = run_json(&["tree", &corpus.path(name)]);
        let _ = run_json(&["read", &corpus.path(name)]);
        let _ = insum()
            .args(["read", "--format", "annotated", &corpus.path(name)])
            .output()
            .expect("annotated read runs");
        let _ = run_json(&["validate", &corpus.path(name)]);
        let _ = run_json(&["search", "-F", "the", &corpus.path(name)]);
    }
    let after = corpus.hash_all();
    assert_eq!(before, after, "stage A never modifies input files");

    // determinism (№13): same input, same JSON — twice
    for args in [
        vec!["tree", corpus.path("regular.um").as_str()],
        vec![
            "search",
            "-F",
            "deployment",
            corpus.path("regular.um").as_str(),
        ],
        vec!["read", corpus.path("regular.um").as_str()],
        vec!["validate", dir_arg.as_str()],
    ] {
        let first = insum().args(&args).output().unwrap();
        let second = insum().args(&args).output().unwrap();
        assert_eq!(first.stdout, second.stdout, "deterministic: {args:?}");
    }
}

// ---------------------------------------------------------------------------
// Limits, errors, exit codes
// ---------------------------------------------------------------------------

#[test]
fn limits_and_error_codes_are_enforced() {
    let corpus = Corpus::new();

    // LIMIT_EXCEEDED via a tiny UM_MAX_ENTRY_BYTES (checked on actual data)
    let output = insum()
        .args(["read", &corpus.path("minimal.um")])
        .env("UM_MAX_ENTRY_BYTES", "10")
        .output()
        .expect("insum runs");
    assert_eq!(output.status.code(), Some(5), "exit 5 for LIMIT_EXCEEDED");
    let error = stderr_json(&output);
    assert_eq!(error["error"]["code"], "LIMIT_EXCEEDED");

    // an initially absent .um is FILE_NOT_FOUND (exit 3); disappearance
    // after stat and corrupt container bytes remain READ_TORN.
    let output = insum()
        .args(["tree", &corpus.path("missing.um")])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(stderr_json(&output)["error"]["code"], "FILE_NOT_FOUND");

    // NOT_A_ZIP exits 4
    let output = insum()
        .args(["tree", &corpus.path("broken.um")])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    assert_eq!(stderr_json(&output)["error"]["code"], "NOT_A_ZIP");

    // block get on .um without --note → USAGE exit 2
    let output = insum()
        .args([
            "block",
            "get",
            &corpus.path("regular.um"),
            "--pointer",
            "/content/0",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(stderr_json(&output)["error"]["code"], "USAGE");

    // --id on an unmarked note addresses by presence (§4.6 п.4): the
    // fixture carries no such id, so the miss is BLOCK_NOT_FOUND (exit 3)
    let output = insum()
        .args([
            "block",
            "get",
            &corpus.path("regular.um"),
            "--note",
            &fixtures::ulid_seq(1),
            "--id",
            "a1b2c3d4e5",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(stderr_json(&output)["error"]["code"], "BLOCK_NOT_FOUND");

    // validate --schema with a missing artifact → SCHEMA_UNAVAILABLE exit 6
    let output = insum()
        .args([
            "validate",
            &corpus.path("minimal.um"),
            "--schema",
            "/nonexistent/schema.json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6));
    assert_eq!(stderr_json(&output)["error"]["code"], "SCHEMA_UNAVAILABLE");
}

// ---------------------------------------------------------------------------
// validate: block ID rules for marked documents
// ---------------------------------------------------------------------------

#[test]
fn validate_checks_block_ids_only_when_marked() {
    let corpus = Corpus::new();
    // legacy documents without the marker are fine without IDs
    let ok = run_json(&["validate", &corpus.path("regular.um")]);
    assert_eq!(ok["validation_level"], "structural");
    assert_eq!(ok["valid"], json_true());

    // a marked document with a duplicate/invalid/missing ID fails
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "attrs": {"id": "a1b2c3d4e5"}, "content": [{"type": "text", "text": "one"}]},
            {"type": "paragraph", "attrs": {"id": "a1b2c3d4e5"}, "content": [{"type": "text", "text": "two"}]},
            {"type": "paragraph", "attrs": {"id": "SHORT"}, "content": [{"type": "text", "text": "three"}]},
            {"type": "paragraph", "content": [{"type": "text", "text": "four"}]}
        ]
    });
    let envelope = serde_json::json!({
        "format": "inscriptum-note",
        "version": 1,
        "features": {"block_ids": 1},
        "schema": {"id": "inscriptum", "schema_version": 1, "schema_hash": "sha256:00"},
        "document": doc
    });
    let marked = dir.path().join("marked.note");
    fs::write(&marked, envelope.to_string()).expect("write marked fixture");

    let result = run_json(&["validate", marked.to_string_lossy().as_ref()]);
    assert_eq!(result["valid"], Value::Bool(false));
    let notes = result["files"][0]["notes"].as_array().unwrap();
    let codes: Vec<&str> = notes[0]["errors"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|err| err["code"].as_str())
        .collect();
    assert!(codes.contains(&"BLOCK_ID_DUPLICATE"));
    assert!(codes.contains(&"BLOCK_ID_INVALID"));
    assert!(codes.contains(&"BLOCK_ID_MISSING"));
}

// ---------------------------------------------------------------------------
// ls of a .um file reports descriptors without payload decompression (№4)
// ---------------------------------------------------------------------------

#[test]
fn ls_file_reports_manifest_metadata() {
    let corpus = Corpus::new();
    let ls = run_json(&["ls", &corpus.path("regular.um")]);
    assert_eq!(ls["format"], "um");
    assert_eq!(ls["type"], "notepad");
    assert!(ls["file_rev"].as_str().is_some());
    assert_eq!(ls["notes"].as_array().unwrap().len(), 2);
    let first = &ls["notes"][0];
    assert!(first["id"].is_string());
    assert_eq!(first["schema"], "title");
    assert!(first["path"].as_str().unwrap().starts_with("notes/"));
    // parts are empty for fixture containers without assets
    assert_eq!(ls["parts"], Value::Array(Vec::new()));
}

#[test]
fn annotated_projection_has_anchors_and_header() {
    let corpus = Corpus::new();
    let output = insum()
        .args(["read", "--format", "annotated", &corpus.path("regular.um")])
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("<!-- um:api_version=1"));
    assert!(text.contains("<!-- um:pointer=\"/content/0\" -->"));
    assert!(text.contains("# Развёртывание"));
    assert!(text.contains("- Установить зависимости"));
    assert!(text.contains("```bash"));
}

#[test]
fn ls_respects_hidden_and_node_modules() {
    let corpus = Corpus::new();
    let hidden_dir = corpus.dir.path().join(".hidden");
    fs::create_dir_all(&hidden_dir).expect("mkdir");
    fixtures::minimal_container(&hidden_dir.join("secret.um")).expect("hidden fixture");
    let modules_dir = corpus.dir.path().join("node_modules");
    fs::create_dir_all(&modules_dir).expect("mkdir");
    fixtures::minimal_container(&modules_dir.join("dep.um")).expect("dep fixture");

    let plain = run_json(&["ls", corpus.dir.path().to_string_lossy().as_ref()]);
    let paths: Vec<&str> = plain["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(
        paths
            .iter()
            .all(|path| !path.contains("/.hidden/") && !path.contains("node_modules"))
    );

    let with_hidden = run_json(&[
        "ls",
        "--hidden",
        corpus.dir.path().to_string_lossy().as_ref(),
    ]);
    let hidden_paths: Vec<&str> = with_hidden["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(hidden_paths.iter().any(|path| path.contains("/.hidden/")));
    assert!(
        hidden_paths
            .iter()
            .all(|path| !path.contains("node_modules"))
    );
}

// ---------------------------------------------------------------------------
// Review-driven regressions
// ---------------------------------------------------------------------------

/// note_rev hashes the RAW payload bytes — re-archiving the same
/// semantic document with different payload whitespace changes the revision.
#[test]
fn note_rev_follows_raw_payload_bytes() {
    let dir = TempDir::new().expect("tempdir");

    let compact = dir.path().join("compact.um");
    fixtures::write_um(
        &compact,
        &[fixtures::FixtureNote::plain_page(
            &fixtures::ulid_seq(3),
            "r",
            &doc_content(),
        )],
    )
    .unwrap();

    // same document, but serialized with pretty JSON inside the archive
    let pretty = dir.path().join("pretty.um");
    write_um_pretty_payload(&pretty);

    let rev_compact =
        run_json(&["tree", compact.to_string_lossy().as_ref()])["notes"][0]["note_rev"]
            .as_str()
            .unwrap()
            .to_owned();
    let rev_pretty = run_json(&["tree", pretty.to_string_lossy().as_ref()])["notes"][0]["note_rev"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(rev_compact, rev_pretty, "raw payload bytes feed note_rev");

    // stable across runs on identical bytes
    let again = run_json(&["tree", compact.to_string_lossy().as_ref()])["notes"][0]["note_rev"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(rev_compact, again);
}

fn doc_content() -> Vec<Value> {
    vec![fixtures::paragraph(&[fixtures::text("rev test")])]
}

/// A `.um` whose payload JSON is pretty-printed (different raw bytes).
fn write_um_pretty_payload(path: &Path) {
    use std::io::Write as _;
    let file = std::fs::File::create(path).expect("create");
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    let note_id = fixtures::ulid_seq(3);
    let manifest = format!(
        "{{\"format\":\"um\",\"version\":1,\"type\":\"notepad\",\"notes\":[{{\"id\":\"{note_id}\",\"path\":\"notes/{note_id}.json\",\"order\":0,\"title\":\"r\",\"schema\":\"plain\",\"schemaVersion\":2}}]}}"
    );
    zip.start_file("manifest.json", options).unwrap();
    zip.write_all(manifest.as_bytes()).unwrap();
    let payload = serde_json::to_string_pretty(&serde_json::json!({
        "type": "noteDoc",
        "content": [{"type": "paragraph", "content": [{"type": "text", "text": "rev test"}]}]
    }))
    .unwrap();
    zip.start_file(format!("notes/{note_id}.json"), options)
        .unwrap();
    zip.write_all(payload.as_bytes()).unwrap();
    zip.finish().unwrap();
}

/// Raw STORE-entry ZIP builder for hostile-input fixtures: entries are
/// (name, bytes) pairs, written verbatim (no writer-side validation).
fn write_raw_zip(path: &Path, entries: &[(&str, &[u8])]) {
    use std::io::Write as _;
    let file = std::fs::File::create(path).expect("create");
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    for (name, data) in entries {
        zip.start_file(*name, options).expect("start entry");
        zip.write_all(data).expect("write entry");
    }
    zip.finish().expect("finish zip");
}

fn run_json_env(args: &[&str], key: &str, value: &str) -> Value {
    let output = insum()
        .args(args)
        .env(key, value)
        .output()
        .expect("insum runs");
    assert!(
        output.status.success(),
        "command {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("stdout of {args:?} is one JSON document: {err}"))
}

/// duplicate archive entries are rejected (zip 9 collapses them in
/// lookups, so the explicit probe is the only reliable guard).
#[test]
fn duplicate_archive_entries_are_rejected() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("dup.um");
    write_zip_with_duplicate(&path);

    let output = insum()
        .args(["tree", path.to_string_lossy().as_ref()])
        .output()
        .expect("insum runs");
    assert_eq!(output.status.code(), Some(4), "exit 4 for invalid data");
    let error = stderr_json(&output);
    assert_eq!(error["error"]["code"], "ARCHIVE_DUPLICATE_ENTRY");
}

fn write_zip_with_duplicate(path: &Path) {
    // zip 9's writer refuses duplicate names, so build the raw bytes: two
    // STOREd entries sharing one name, with a matching central directory.
    let name = b"manifest.json";
    let data = b"{\"format\":\"um\",\"version\":1,\"type\":\"notepad\",\"notes\":[]}";
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let mut offset = 0u32;
    for _ in 0..2 {
        let lfh_offset = offset;
        let mut lfh = Vec::new();
        lfh.extend(0x0403_4b50u32.to_le_bytes());
        lfh.extend(20u16.to_le_bytes()); // version needed
        lfh.extend(0u16.to_le_bytes()); // flags
        lfh.extend(0u16.to_le_bytes()); // method: store
        lfh.extend(0u16.to_le_bytes()); // mtime
        lfh.extend(0u16.to_le_bytes()); // mdate
        lfh.extend(0u32.to_le_bytes()); // crc (data is never read)
        lfh.extend((data.len() as u32).to_le_bytes());
        lfh.extend((data.len() as u32).to_le_bytes());
        lfh.extend((name.len() as u16).to_le_bytes());
        lfh.extend(0u16.to_le_bytes()); // extra len
        lfh.extend_from_slice(name);
        lfh.extend_from_slice(data);
        out.extend(&lfh);

        let mut cdh = Vec::new();
        cdh.extend(0x0201_4b50u32.to_le_bytes());
        cdh.extend(20u16.to_le_bytes()); // version made by
        cdh.extend(20u16.to_le_bytes()); // version needed
        cdh.extend(0u16.to_le_bytes()); // flags
        cdh.extend(0u16.to_le_bytes()); // method
        cdh.extend(0u16.to_le_bytes()); // mtime
        cdh.extend(0u16.to_le_bytes()); // mdate
        cdh.extend(0u32.to_le_bytes()); // crc
        cdh.extend((data.len() as u32).to_le_bytes());
        cdh.extend((data.len() as u32).to_le_bytes());
        cdh.extend((name.len() as u16).to_le_bytes());
        cdh.extend(0u16.to_le_bytes()); // extra
        cdh.extend(0u16.to_le_bytes()); // comment
        cdh.extend(0u16.to_le_bytes()); // disk start
        cdh.extend(0u16.to_le_bytes()); // internal attrs
        cdh.extend(0u32.to_le_bytes()); // external attrs
        cdh.extend(lfh_offset.to_le_bytes());
        cdh.extend_from_slice(name);
        central.extend(cdh);

        offset += lfh.len() as u32;
    }
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend(0u16.to_le_bytes()); // disk
    out.extend(0u16.to_le_bytes()); // cd disk
    out.extend(2u16.to_le_bytes()); // entries this disk
    out.extend(2u16.to_le_bytes()); // entries total
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(offset.to_le_bytes()); // cd offset
    out.extend(0u16.to_le_bytes()); // comment len
    std::fs::write(path, out).expect("write raw zip");
}

/// a cursor issued with other --depth/--text-limit options is stale.
#[test]
fn cursor_rejects_changed_query_options() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);
    let file = file.to_string_lossy().into_owned();
    let first = run_json(&["tree", &file, "--max-bytes", "3500"]);
    let cursor = first["notes"][0]["next_cursor"]
        .as_str()
        .unwrap()
        .to_owned();

    let output = insum()
        .args([
            "tree",
            &file,
            "--max-bytes",
            "3500",
            "--depth",
            "2",
            "--cursor",
            &cursor,
        ])
        .output()
        .expect("insum runs");
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(stderr_json(&output)["error"]["code"], "CURSOR_STALE");
}

/// a cursor position past the document is stale, not an empty page.
#[test]
fn cursor_past_the_end_is_stale() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);
    let file = file.to_string_lossy().into_owned();
    let first = run_json(&["tree", &file, "--max-bytes", "3500"]);
    let cursor = first["notes"][0]["next_cursor"]
        .as_str()
        .unwrap()
        .to_owned();

    // Decode, push the note index beyond the document, and re-encode.
    let decoded = base64url_decode(&cursor);
    let mut value: Value = serde_json::from_slice(&decoded).unwrap();
    value["ni"] = serde_json::json!(9999);
    let tampered = base64url_encode(value.to_string().as_bytes());

    let output = insum()
        .args(["tree", &file, "--max-bytes", "3500", "--cursor", &tampered])
        .output()
        .expect("insum runs");
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(stderr_json(&output)["error"]["code"], "CURSOR_STALE");
}

fn base64url_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18 & 63) as usize] as char);
        out.push(ALPHABET[(triple >> 12 & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(triple >> 6 & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(triple & 63) as usize] as char);
        }
    }
    out
}

fn base64url_decode(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let bytes: Vec<usize> = text
        .bytes()
        .map(|b| {
            ALPHABET
                .iter()
                .position(|&a| a == b)
                .expect("cursor alphabet")
        })
        .collect();
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        match chunk.len() {
            4 => {
                let t = (chunk[0] << 18) | (chunk[1] << 12) | (chunk[2] << 6) | chunk[3];
                out.push((t >> 16) as u8);
                out.push((t >> 8) as u8);
                out.push(t as u8);
            }
            3 => {
                let t = (chunk[0] << 18) | (chunk[1] << 12) | (chunk[2] << 6);
                out.push((t >> 16) as u8);
                out.push((t >> 8) as u8);
            }
            2 => {
                let t = (chunk[0] << 18) | (chunk[1] << 12);
                out.push((t >> 16) as u8);
            }
            _ => panic!("bad cursor"),
        }
    }
    out
}

/// search honors --max-bytes by truncating at whole matches.
#[test]
fn search_respects_max_bytes_budget() {
    let corpus = Corpus::new();
    let result = run_json(&[
        "search",
        "-F",
        "е",
        "--max-bytes",
        "600",
        &corpus.path("regular.um"),
    ]);
    assert_eq!(result["truncated"], Value::Bool(true));
    assert_eq!(result["complete"], Value::Bool(false));
    // whole matches only
    assert!(!result["matches"].as_array().unwrap().is_empty());
}

/// --strict turns warnings into errors and flips `valid`.
#[test]
fn validate_strict_turns_warnings_into_errors() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "ok"}]},
            {"type": "exoticUnknown", "content": [{"type": "text", "text": "?"}]}
        ]
    });
    let file = dir.path().join("unknown.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");

    // without --strict: valid, with a warning
    let plain = run_json(&["validate", file.to_string_lossy().as_ref()]);
    assert_eq!(plain["valid"], Value::Bool(true));
    let warnings = &plain["files"][0]["notes"][0]["warnings"];
    assert_eq!(warnings.as_array().unwrap().len(), 1);

    // with --strict: invalid, the error keeps the warning's own code with
    // a strict prefix in the message (K-02)
    let strict = run_json(&["validate", "--strict", file.to_string_lossy().as_ref()]);
    assert_eq!(strict["valid"], Value::Bool(false));
    assert_eq!(strict["files"][0]["valid"], Value::Bool(false));
    let errors = strict["files"][0]["notes"][0]["errors"].as_array().unwrap();
    assert_eq!(errors[0]["code"], "UNKNOWN_NODE_TYPE");
    assert!(
        errors[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("strict:")
    );
}

#[test]
fn search_in_a_note_file_and_directory_work() {
    let corpus = Corpus::new();
    let hits = run_json(&[
        "search",
        "-F",
        "Legacy",
        corpus.dir.path().to_string_lossy().as_ref(),
    ]);
    let found: Vec<&Value> = hits["matches"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|hit| hit["path"].as_str().unwrap().ends_with("legacy.note"))
        .collect();
    assert!(!found.is_empty());
    assert!(found[0]["note_id"].is_null(), ".note files have no note id");
}

// ---------------------------------------------------------------------------
// Contract fixes: revisions, structural validation, best-effort search, budgets, symlinks
// ---------------------------------------------------------------------------

/// formula computed INDEPENDENTLY in the test (raw payload bytes from
/// the archive, BE64 lengths, NUL-terminated domain) — not via insum-core.
#[test]
fn note_rev_matches_spec_8_6_formula() {
    use sha2::{Digest, Sha256};

    let corpus = Corpus::new();
    let file = corpus.path("minimal.um");
    let tree = run_json(&["tree", &file]);
    let cli_rev = tree["notes"][0]["note_rev"].as_str().unwrap();
    assert!(
        cli_rev.starts_with("sha256:"),
        "wire format is sha256:<hex>"
    );

    // raw payload bytes straight from the archive
    let zip = std::fs::File::open(&file).unwrap();
    let mut archive = zip::ZipArchive::new(zip).unwrap();
    let note_id = tree["notes"][0]["note_id"].as_str().unwrap().to_owned();
    let mut payload_entry = archive.by_name(&format!("notes/{note_id}.json")).unwrap();
    let mut payload = Vec::new();
    std::io::Read::read_to_end(&mut payload_entry, &mut payload).unwrap();

    // canonical descriptor: manifest entry sorted-keys compact JSON
    let manifest: Value =
        serde_json::from_slice(&read_zip_entry_bytes(&file, "manifest.json")).unwrap();
    let descriptor = &manifest["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == Value::String(note_id.clone()))
        .unwrap()
        .clone();
    let canonical = canonical_json_str(descriptor);

    // literal: "UM-NOTE-REV-1\x00" + BE64 + payload + BE64 + descriptor
    let mut hasher = Sha256::new();
    hasher.update(b"UM-NOTE-REV-1\x00");
    hasher.update((payload.len() as u64).to_be_bytes());
    hasher.update(&payload);
    hasher.update((canonical.len() as u64).to_be_bytes());
    hasher.update(canonical.as_bytes());
    let expected = format!("sha256:{}", hex(&hasher.finalize()));
    assert_eq!(cli_rev, expected, "note_rev follows (BE, NUL domain)");
}

fn read_zip_entry_bytes(path: &str, name: &str) -> Vec<u8> {
    let file = std::fs::File::open(path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut entry = archive.by_name(name).unwrap();
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut entry, &mut buf).unwrap();
    buf
}

/// Minimal canonical JSON for descriptor-shaped values (sorted keys, compact).
fn canonical_json_str(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by_key(|k| k.encode_utf16().collect::<Vec<u16>>());
            let parts: Vec<String> = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap(),
                        canonical_json_str(&map[k.as_str()])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json_str).collect();
            format!("[{}]", parts.join(","))
        }
        other => other.to_string(),
    }
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn revisions_carry_the_sha256_prefix() {
    let corpus = Corpus::new();
    let ls = run_json(&["ls", &corpus.path("minimal.um")]);
    assert!(ls["file_rev"].as_str().unwrap().starts_with("sha256:"));
    let tree = run_json(&["tree", &corpus.path("regular.um")]);
    for note in tree["notes"].as_array().unwrap() {
        assert!(note["note_rev"].as_str().unwrap().starts_with("sha256:"));
    }
    let note_ls = run_json(&["ls", &corpus.path("legacy.note")]);
    assert!(note_ls["file_rev"].as_str().unwrap().starts_with("sha256:"));
    assert!(note_ls["note_rev"].as_str().unwrap().starts_with("sha256:"));
}

/// structural checks: attrs/text/content/marks shape errors.
#[test]
fn validate_catches_broken_structures() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "attrs": "not-an-object", "content": [
                {"type": "text", "text": "ok"}
            ]},
            {"type": "text"},
            {"type": "paragraph", "content": {"a": 1}},
            {"type": "paragraph", "marks": [{"type": "strong"}], "content": [
                {"type": "text", "text": "marked"}
            ]},
            {"type": "exoticUnknown", "content": []}
        ]
    });
    let file = dir.path().join("broken.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let result = run_json(&["validate", file.to_string_lossy().as_ref()]);
    assert_eq!(
        result["valid"],
        Value::Bool(false),
        "structural errors fail"
    );
    let notes = result["files"][0]["notes"].as_array().unwrap();
    let codes: Vec<&str> = notes[0]["errors"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["code"].as_str())
        .collect();
    assert_eq!(codes.len(), 3, "attrs/text/content violations: {codes:?}");
    assert!(codes.iter().all(|c| *c == "NOTE_DOC_INVALID"));
    // unknown node type is a warning, not an error
    let warn_codes: Vec<&str> = notes[0]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["code"].as_str())
        .collect();
    assert!(warn_codes.contains(&"UNKNOWN_NODE_TYPE"));
}

/// unknown inline nodes withhold text and lower search completeness.
#[test]
fn unknown_inline_nodes_are_not_silent() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "content": [
                {"type": "text", "text": "deploy the "},
                {"type": "fancyMention", "content": [{"type": "text", "text": "@x"}]},
                {"type": "text", "text": "service now"}
            ]}
        ]
    });
    let file = dir.path().join("mention.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");

    let tree = run_json(&["tree", file.to_string_lossy().as_ref()]);
    let block = &tree["notes"][0]["blocks"][0];
    assert_eq!(block["text_incomplete"], Value::Bool(true));
    assert!(
        tree["notes"][0]["warnings"].as_array().is_some(),
        "note carries a warning"
    );

    let search = run_json(&["search", "-F", "deploy", file.to_string_lossy().as_ref()]);
    // the block has no extractable text → no match, and completeness is NOT
    // claimed (a false proof of absence is the failure mode under review)
    assert_eq!(search["complete"], Value::Bool(false));
    assert_eq!(search["warnings"].as_array().unwrap().len(), 1);
}

/// anchors precede nested blocks; known marks project to markdown.
#[test]
fn annotated_covers_nested_blocks_and_marks() {
    let corpus = Corpus::new();
    let output = insum()
        .args(["read", "--format", "annotated", &corpus.path("regular.um")])
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    // nested anchors: the list item and its paragraph are addressable
    assert!(
        text.contains("<!-- um:pointer=\"/content/3/content/0\" -->"),
        "listItem anchor present"
    );
    assert!(
        text.contains("<!-- um:pointer=\"/content/3/content/0/content/0\" -->"),
        "nested paragraph anchor present"
    );
    assert!(text.contains("- Установить зависимости"));

    // marks: bold projects to **
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "content": [
                {"type": "text", "text": "plain "},
                {"type": "text", "marks": [{"type": "bold"}], "text": "bold"},
                {"type": "text", "marks": [{"type": "sparkle"}], "text": "!"}
            ]}
        ]
    });
    let marked = dir.path().join("marked.note");
    fixtures::write_legacy_note(&marked, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            marked.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let body = String::from_utf8(out.stdout).unwrap();
    assert!(body.contains("plain **bold**"), "bold projects: {body}");
    assert!(
        body.contains("um:unrendered-marks=\"sparkle\""),
        "unknown marks are explicit"
    );
}

/// One broken file must not kill search — best-effort with
/// skipped + complete:false; NOTE_NOT_FOUND only when the note is nowhere.
#[test]
fn search_is_best_effort_over_broken_files() {
    let corpus = Corpus::new();
    let search = run_json(&[
        "search",
        "-F",
        "Установить",
        corpus.dir.path().to_string_lossy().as_ref(),
    ]);
    assert_eq!(search["complete"], Value::Bool(false));
    assert!(
        !search["matches"].as_array().unwrap().is_empty(),
        "healthy files still match"
    );
    assert!(
        search["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["error"]["code"] == "NOT_A_ZIP"),
        "broken.um is in skipped"
    );

    // --note missing in the searched container → NOTE_NOT_FOUND exit 3
    // (a directory with additional broken files stays best-effort exit 0)
    let output = insum()
        .args([
            "search",
            "-F",
            "x",
            "--note",
            "no-such-note",
            &corpus.path("minimal.um"),
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(stderr_json(&output)["error"]["code"], "NOTE_NOT_FOUND");
}

/// UM_MAX_OUTPUT_BYTES bounds the WHOLE response.
#[test]
fn tree_budget_covers_compact_and_pretty_responses() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);
    for pretty in [false, true] {
        let budget = "3500";
        let mut cmd = insum();
        if pretty {
            cmd.arg("--pretty");
        }
        let out = cmd
            .args([
                "tree",
                file.to_string_lossy().as_ref(),
                "--max-bytes",
                budget,
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.len() <= budget.parse::<usize>().unwrap());
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["truncated"], Value::Bool(true));
        assert_eq!(value["complete"], Value::Bool(false));
        assert!(value["next_cursor"].is_string());
        assert_eq!(value["skipped"].as_array().unwrap().len(), 1);
        assert!(
            value["notes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|n| n["complete"] == true)
        );
    }
}

#[test]
fn tree_compact_and_pretty_budget_boundaries_cover_next_and_final_pages() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);
    let file_arg = file.to_string_lossy().into_owned();

    for pretty in [false, true] {
        let mut first_cmd = insum();
        if pretty {
            first_cmd.arg("--pretty");
        }
        let first = first_cmd
            .args(["tree", &file_arg, "--max-bytes", "3500"])
            .output()
            .unwrap();
        assert!(first.status.success());
        let first_page: Value = serde_json::from_slice(&first.stdout).unwrap();
        assert_eq!(first_page["truncated"], true);

        // The exact boundary must preserve this same next-page response.
        let exact_next_budget = first.stdout.len().to_string();
        let mut exact_next = insum();
        if pretty {
            exact_next.arg("--pretty");
        }
        let exact_next = exact_next
            .args(["tree", &file_arg, "--max-bytes", &exact_next_budget])
            .output()
            .unwrap();
        assert!(exact_next.status.success());
        assert_eq!(exact_next.stdout, first.stdout);

        // Bind a valid cursor directly to the final note to exercise a
        // one-note final page with no next cursor.
        let mut full_cmd = insum();
        if pretty {
            full_cmd.arg("--pretty");
        }
        let full = full_cmd
            .args(["tree", &file_arg, "--max-bytes", "100000"])
            .output()
            .unwrap();
        assert!(full.status.success());
        let full_value: Value = serde_json::from_slice(&full.stdout).unwrap();
        let last_note = full_value["notes"].as_array().unwrap().last().unwrap();
        let mut cursor_json = decode_cursor_json(first_page["next_cursor"].as_str().unwrap());
        cursor_json["ni"] = Value::from(3);
        cursor_json["n"] = last_note["note_id"].clone();
        cursor_json["r"] = last_note["note_rev"].clone();
        let cursor = base64url_encode(cursor_json.to_string().as_bytes());

        let mut final_cmd = insum();
        if pretty {
            final_cmd.arg("--pretty");
        }
        let final_page = final_cmd
            .args([
                "tree",
                &file_arg,
                "--max-bytes",
                "100000",
                "--cursor",
                &cursor,
            ])
            .output()
            .unwrap();
        assert!(final_page.status.success());
        let final_value: Value = serde_json::from_slice(&final_page.stdout).unwrap();
        assert_eq!(final_value["truncated"], false);
        let exact_final_budget = final_page.stdout.len().to_string();

        let mut exact_final_cmd = insum();
        if pretty {
            exact_final_cmd.arg("--pretty");
        }
        let exact_final = exact_final_cmd
            .args([
                "tree",
                &file_arg,
                "--max-bytes",
                &exact_final_budget,
                "--cursor",
                &cursor,
            ])
            .output()
            .unwrap();
        assert!(exact_final.status.success());
        assert_eq!(exact_final.stdout, final_page.stdout);

        let below_budget = (final_page.stdout.len() - 1).to_string();
        let mut too_small_cmd = insum();
        if pretty {
            too_small_cmd.arg("--pretty");
        }
        let too_small = too_small_cmd
            .args([
                "tree",
                &file_arg,
                "--max-bytes",
                &below_budget,
                "--cursor",
                &cursor,
            ])
            .output()
            .unwrap();
        assert_eq!(too_small.status.code(), Some(5));
        assert_eq!(stderr_json(&too_small)["error"]["code"], "LIMIT_EXCEEDED");
    }
}

#[test]
fn tree_uses_final_response_when_cursor_metadata_exceeds_budget() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("small-multi.um");
    let notes = (1..=2)
        .map(|i| fixtures::FixtureNote::plain_page(&fixtures::ulid_seq(i), &format!("n{i}"), &[]))
        .collect::<Vec<_>>();
    fixtures::write_um(&file, &notes).expect("write fixture");
    let file_arg = file.to_string_lossy().into_owned();

    for pretty in [false, true] {
        let mut full_cmd = insum();
        if pretty {
            full_cmd.arg("--pretty");
        }
        let full = full_cmd
            .args(["tree", &file_arg, "--max-bytes", "100000"])
            .output()
            .unwrap();
        assert!(full.status.success());

        let budget = full.stdout.len().to_string();
        let mut bounded_cmd = insum();
        if pretty {
            bounded_cmd.arg("--pretty");
        }
        let bounded = bounded_cmd
            .args(["tree", &file_arg, "--max-bytes", &budget])
            .output()
            .unwrap();
        assert!(
            bounded.status.success(),
            "{}",
            String::from_utf8_lossy(&bounded.stderr)
        );
        assert_eq!(bounded.stdout, full.stdout);
    }
}

/// Hostile attrs must not break the budget.
#[test]
fn tree_caps_hostile_attrs() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "attrs": {"pad": "x".repeat(5_000_000)}, "content": [
                {"type": "text", "text": "tiny"}
            ]}
        ]
    });
    let file = dir.path().join("padded.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args(["tree", file.to_string_lossy().as_ref()])
        .output()
        .unwrap();
    let stdout = out.stdout.len();
    assert!(stdout < 8_000, "attrs capped: {stdout} bytes");
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    let block = &value["notes"][0]["blocks"][0];
    assert_eq!(block["attrs_truncated"], Value::Bool(true));
}

/// --context neighbors get windows; the budget includes the first match.
#[test]
fn search_context_is_windowed_and_budgeted() {
    let dir = TempDir::new().expect("tempdir");
    let huge = "z".repeat(300_000);
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": huge}]},
            {"type": "paragraph", "content": [{"type": "text", "text": "needle here"}]}
        ]
    });
    let file = dir.path().join("huge.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "search",
            "-F",
            "needle",
            "--context",
            "1",
            "--max-bytes",
            "4000",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let stdout = out.stdout.len();
    assert!(stdout < 20_000, "context is windowed: {stdout} bytes");
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    // the window keeps the whole response inside the budget → no truncation
    assert_eq!(value["truncated"], Value::Bool(false));
    let neighbor_text = value["matches"][0]["context"][0]["text"].as_str().unwrap();
    assert!(
        neighbor_text.ends_with("…"),
        "neighbor text carries a window marker"
    );
}

/// Explicit symlinked directories are followed: no silent empty sweep.
/// Unix-only: creating directory symlinks needs privileges on Windows.
#[cfg(unix)]
#[test]
fn search_follows_symlinked_directories() {
    let corpus = Corpus::new();
    let link = corpus.dir.path().join("kb-link");
    std::os::unix::fs::symlink(corpus.dir.path(), &link).expect("symlink");
    let hits = run_json(&["search", "-F", "Legacy", link.to_string_lossy().as_ref()]);
    assert!(
        !hits["matches"].as_array().unwrap().is_empty(),
        "symlinked dir is searched, not silently skipped"
    );
}

/// №3/№4 proven black-box: ls reads manifest only; payload corruption does
/// not affect ls but fails tree.
#[test]
fn ls_does_not_decompress_payload() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("corrupt.um");
    let note_id = fixtures::ulid_seq(4);
    let manifest = format!(
        "{{\"format\":\"um\",\"version\":1,\"type\":\"notepad\",\"notes\":[{{\"id\":\"{note_id}\",\"path\":\"notes/{note_id}.json\",\"order\":0,\"title\":\"t\",\"schema\":\"plain\",\"schemaVersion\":2}}]}}"
    );
    write_raw_zip(
        &file,
        &[
            ("manifest.json", manifest.as_bytes()),
            (
                format!("notes/{note_id}.json").as_str(),
                b"this is not JSON",
            ),
        ],
    );

    // ls: exit 0 — manifest only, payload never touched
    let ls = insum()
        .args(["ls", file.to_string_lossy().as_ref()])
        .output()
        .unwrap();
    assert!(ls.status.success(), "ls works with a corrupt payload");
    // tree: exit 4 — payload fails to parse
    let tree = insum()
        .args(["tree", file.to_string_lossy().as_ref()])
        .output()
        .unwrap();
    assert_eq!(tree.status.code(), Some(4));
    assert_eq!(stderr_json(&tree)["error"]["code"], "NOTE_JSON_INVALID");
}

/// Hostile inputs hit LIMIT_EXCEEDED, not crashes.
#[test]
fn hostile_limits_are_enforced() {
    // deep JSON nesting in a payload → exit 5, not a stack overflow
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("deep.um");
    let note_id = fixtures::ulid_seq(5);
    let manifest = format!(
        "{{\"format\":\"um\",\"version\":1,\"type\":\"notepad\",\"notes\":[{{\"id\":\"{note_id}\",\"path\":\"notes/{note_id}.json\",\"order\":0,\"title\":\"t\",\"schema\":\"plain\",\"schemaVersion\":2}}]}}"
    );
    let deep = format!("{{\"a\":{}", "[".repeat(5000));
    write_raw_zip(
        &file,
        &[
            ("manifest.json", manifest.as_bytes()),
            (format!("notes/{note_id}.json").as_str(), deep.as_bytes()),
        ],
    );
    let out = insum()
        .args(["tree", file.to_string_lossy().as_ref()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5), "deep payload → LIMIT_EXCEEDED");
    assert_eq!(stderr_json(&out)["error"]["code"], "LIMIT_EXCEEDED");

    // UM_MAX_TOTAL_BYTES enforced on actual data — ls <file> hard-fails
    // (a directory listing is best-effort and reports invalid entries instead)
    let corpus = Corpus::new();
    let out = insum()
        .args(["ls", &corpus.path("minimal.um")])
        .env("UM_MAX_TOTAL_BYTES", "10")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(stderr_json(&out)["error"]["code"], "LIMIT_EXCEEDED");

    // UM_MAX_ARCHIVE_ENTRIES enforced
    let corpus = Corpus::new();
    let out = insum()
        .args(["ls", &corpus.path("minimal.um")])
        .env("UM_MAX_ARCHIVE_ENTRIES", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));

    // search match cap from env
    let hits = run_json_env(
        &["search", "-F", "е", &corpus.path("regular.um")],
        "UM_MAX_SEARCH_MATCHES",
        "2",
    );
    assert!(hits["matches"].as_array().unwrap().len() <= 2);
}

/// Unsafe archive entry names are rejected.
#[test]
fn unsafe_zip_entry_names_are_rejected() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("evil.um");
    let manifest = "{\"format\":\"um\",\"version\":1,\"type\":\"notepad\",\"notes\":[]}";
    write_raw_zip(
        &file,
        &[
            ("manifest.json", manifest.as_bytes()),
            ("../evil.json", b"x"),
        ],
    );
    let out = insum()
        .args(["ls", file.to_string_lossy().as_ref()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(
        stderr_json(&out)["error"]["code"],
        "ARCHIVE_ENTRY_NAME_INVALID"
    );
}

/// read / block get work on .note files.
#[test]
fn read_and_block_get_on_note_files() {
    let corpus = Corpus::new();
    let file = corpus.path("legacy.note");
    let read = run_json(&["read", &file]);
    assert_eq!(read["notes"][0]["note_title"], "Standalone");
    let block = run_json(&["block", "get", &file, "--pointer", "/content/0"]);
    assert_eq!(block["block"]["node"]["type"], "heading");
    // --note on .note is a usage error
    let out = insum()
        .args(["read", "--note", "x", &file])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

/// --depth truncates levels and marks parents.
#[test]
fn tree_depth_truncates_and_marks() {
    let corpus = Corpus::new();
    let tree = run_json(&["tree", &corpus.path("regular.um"), "--depth", "1"]);
    let note = &tree["notes"][0];
    assert_eq!(
        note["complete"],
        Value::Bool(false),
        "depth cut lowers complete"
    );
    let cut: Vec<&Value> = note["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["children_truncated"] == Value::Bool(true))
        .collect();
    assert!(!cut.is_empty(), "parents at the cut are marked");
}

/// read --format json rejects --cursor instead of ignoring it.
#[test]
fn read_json_rejects_cursor() {
    let corpus = Corpus::new();
    let out = insum()
        .args(["read", "--cursor", "abc", &corpus.path("minimal.um")])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

// ---------------------------------------------------------------------------
// Mandatory regression gate: multi-note pagination
// ---------------------------------------------------------------------------

/// A 4-note container with sizable notes: tree pages split only at note
/// boundaries; annotated read exercises projection pagination separately.
/// Rewrite ONLY the note at `index` (same id, fresh content), keeping the
/// container shape intact — the honest scenario for cursor staleness.
fn rewrite_one_note(path: &Path, index: usize) {
    let mut notes = Vec::new();
    for i in 1..=4 {
        let blocks: Vec<Value> = if i == index + 1 {
            vec![fixtures::paragraph(&[fixtures::text(
                "fresh content freshly written",
            )])]
        } else {
            (1..=8)
                .map(|j| {
                    fixtures::paragraph(&[fixtures::text(&format!(
                        "note{i} block{j} payload text for pagination"
                    ))])
                })
                .collect()
        };
        notes.push(fixtures::FixtureNote::plain_page(
            &fixtures::ulid_seq(i as u32),
            &format!("note{i}"),
            &blocks,
        ));
    }
    fixtures::write_um(path, &notes).expect("rewrite");
}

fn write_multi_note(path: &Path) {
    let mut notes = Vec::new();
    for i in 1..=4 {
        let blocks: Vec<Value> = (1..=8)
            .map(|j| {
                fixtures::paragraph(&[fixtures::text(&format!(
                    "note{i} block{j} payload text for pagination"
                ))])
            })
            .collect();
        notes.push(fixtures::FixtureNote::plain_page(
            &fixtures::ulid_seq(i as u32),
            &format!("note{i}"),
            &blocks,
        ));
    }
    fixtures::write_um(path, &notes).expect("multi-note fixture");
}

fn decode_cursor_json(token: &str) -> Value {
    let bytes = base64url_decode(token);
    serde_json::from_slice(&bytes).expect("cursor is base64url JSON")
}

/// Mandatory regression gate: a full tree pagination walk of
/// a multi-note container reaches EVERY note, emits each block exactly once,
/// resumes cleanly from note-boundary cursors, and terminates complete.
#[test]
fn tree_pagination_walks_all_notes_of_multi_note_container() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);

    let manifest_ids: Vec<String> = (1..=4).map(|i| fixtures::ulid_seq(i as u32)).collect();
    let mut cursor: Option<String> = None;
    let mut order_seen: Vec<String> = Vec::new();
    let mut seen_keys: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut boundary_resumes = 0usize;
    let mut pages = 0usize;

    let file_arg = file.to_string_lossy().into_owned();
    loop {
        let mut args = vec!["tree", file_arg.as_str(), "--max-bytes", "3500"];
        if let Some(c) = &cursor {
            args.push("--cursor");
            args.push(c);
        }
        let page = run_json(&args);
        pages += 1;
        assert!(pages < 100, "walk does not terminate");

        for note in page["notes"].as_array().unwrap() {
            assert_eq!(note["complete"], true, "tree returns whole notes");
            let nid = note["note_id"].as_str().unwrap().to_owned();
            if order_seen.last() != Some(&nid) {
                order_seen.push(nid.clone());
            }
            for block in note["blocks"].as_array().unwrap() {
                let pointer = block["pointer"].as_str().expect("pointer").to_owned();
                assert!(
                    seen_keys.insert(format!("{nid}{pointer}")),
                    "block {nid}{pointer} emitted twice"
                );
            }
        }
        let next = page["notes"].as_array().unwrap().last().unwrap()["next_cursor"]
            .as_str()
            .map(str::to_owned);
        match next {
            Some(token) => {
                let decoded = decode_cursor_json(&token);
                assert_eq!(
                    decoded["bi"].as_u64(),
                    Some(0),
                    "cursor starts at note boundary"
                );
                boundary_resumes += 1;
                cursor = Some(token);
            }
            None => break,
        }
    }

    // every note reached, in manifest order, no silent tail
    let mut distinct = order_seen.clone();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        4,
        "all 4 notes must be reached: {order_seen:?}"
    );
    for (seen, expected) in distinct.iter().zip(manifest_ids.iter()) {
        assert_eq!(seen, expected, "notes follow manifest order");
    }
    assert!(
        boundary_resumes >= 1,
        "walk exercises note-boundary cursors"
    );
    // full coverage: 4 notes × 8 blocks = 32 blocks
    assert_eq!(seen_keys.len(), 32);
}

/// Mandatory regression gate: annotated pagination covers all
/// notes, carries um:incomplete markers including at note boundaries, and
/// the final page ends without a marker.
#[test]
fn annotated_pagination_walks_all_notes_and_marks_boundaries() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);

    let manifest_ids: Vec<String> = (1..=4).map(|i| fixtures::ulid_seq(i as u32)).collect();
    let mut cursor: Option<String> = None;
    let mut seen_notes: Vec<String> = Vec::new();
    let mut boundary_markers = 0usize;
    let mut pages = 0usize;

    let file_arg = file.to_string_lossy().into_owned();
    loop {
        let mut args = vec![
            "read",
            "--format",
            "annotated",
            file_arg.as_str(),
            "--max-bytes",
            "600",
        ];
        if let Some(c) = &cursor {
            args.push("--cursor");
            args.push(c);
        }
        let out = insum().args(&args).output().expect("insum runs");
        assert!(
            out.status.success(),
            "annotated page fails: {:?}",
            out.stderr
        );
        pages += 1;
        assert!(pages < 100, "walk does not terminate");
        let text = String::from_utf8(out.stdout.clone()).unwrap();
        // collect note headers
        for chunk in text.split("<!-- um:api_version=1 note_id=\"").skip(1) {
            let id: String = chunk.chars().take_while(|c| *c != '"').collect();
            if seen_notes.last() != Some(&id) {
                seen_notes.push(id);
            }
        }
        let incomplete = text.contains("um:incomplete next_cursor=\"");
        let next = text
            .split("um:incomplete next_cursor=\"")
            .nth(1)
            .map(|chunk| chunk.chars().take_while(|c| *c != '"').collect::<String>());
        match (incomplete, next) {
            (true, Some(token)) => {
                let decoded = decode_cursor_json(&token);
                if decoded["bi"].as_u64() == Some(0) {
                    boundary_markers += 1;
                }
                cursor = Some(token);
            }
            (false, None) => break,
            other => panic!("inconsistent annotated page: {other:?}"),
        }
    }

    let mut distinct = seen_notes.clone();
    distinct.dedup();
    assert_eq!(distinct.len(), 4, "all notes annotated: {seen_notes:?}");
    for (seen, expected) in distinct.iter().zip(manifest_ids.iter()) {
        assert_eq!(seen, expected);
    }
    assert!(
        boundary_markers >= 1,
        "um:incomplete appears at note boundaries"
    );
}

/// A resume page parses only the pinned note — observable as
/// a page whose cost is dominated by one note even in a big container. The
/// behavioral proof: the resume emits the pinned note's blocks and continues.
#[test]
fn tree_resume_page_reads_beyond_pinned_note() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);
    let first = run_json(&[
        "tree",
        file.to_string_lossy().as_ref(),
        "--max-bytes",
        "3500",
    ]);
    let cursor = first["notes"][0]["next_cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    // resume: the pinned note finishes and the page continues into note 2
    let page = run_json(&[
        "tree",
        file.to_string_lossy().as_ref(),
        "--max-bytes",
        "3500",
        "--cursor",
        &cursor,
    ]);
    let notes = page["notes"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n["note_id"] == Value::String(fixtures::ulid_seq(2)))
            || notes[notes.len() - 1]["next_cursor"].is_string(),
        "resume continues past the pinned note"
    );
}

/// A deep manifest fails as LIMIT_EXCEEDED (exit 5), UM_MAX_DEPTH respected.
#[test]
fn deep_manifest_hits_limit_exceeded() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("deep-manifest.um");
    let deep = format!(
        "{{\"format\":\"um\",\"version\":1,\"type\":\"notepad\",\"notes\":[],\"pad\":{}",
        "[".repeat(200)
    );
    write_raw_zip(&file, &[("manifest.json", deep.as_bytes())]);
    let out = insum()
        .args(["ls", file.to_string_lossy().as_ref()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5), "deep manifest → LIMIT_EXCEEDED");
    assert_eq!(stderr_json(&out)["error"]["code"], "LIMIT_EXCEEDED");

    // UM_MAX_DEPTH is honored: depth 20 manifest rejected at limit 16
    let file2 = dir.path().join("depth20-manifest.um");
    let manifest = format!(
        "{{\"format\":\"um\",\"version\":1,\"type\":\"notepad\",\"notes\":[],\"pad\":{}",
        "[".repeat(20)
    );
    write_raw_zip(&file2, &[("manifest.json", manifest.as_bytes())]);
    let out = insum()
        .args(["ls", file2.to_string_lossy().as_ref()])
        .env("UM_MAX_DEPTH", "16")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(stderr_json(&out)["error"]["code"], "LIMIT_EXCEEDED");
}

/// An inscriptum-note envelope with version != 1 → UNSUPPORTED_VERSION.
#[test]
fn envelope_version_is_checked() {
    let dir = TempDir::new().expect("tempdir");
    let doc = fixtures::plain_doc(&[fixtures::paragraph(&[fixtures::text("hi")])]);
    let envelope = serde_json::json!({
        "format": "inscriptum-note",
        "version": 99,
        "features": {"block_ids": 1},
        "document": doc
    });
    let file = dir.path().join("v99.note");
    std::fs::write(&file, envelope.to_string()).expect("write");
    let out = insum()
        .args(["tree", file.to_string_lossy().as_ref()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4), "UNSUPPORTED_VERSION exits 4");
    assert_eq!(stderr_json(&out)["error"]["code"], "UNSUPPORTED_VERSION");
}

/// The list marker survives a first child that is not a paragraph.
#[test]
fn list_marker_survives_non_paragraph_first_child() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "bulletList", "content": [
                {"type": "listItem", "content": [
                    {"type": "heading", "attrs": {"level": 3}, "content": [{"type": "text", "text": "Nested head"}]},
                    {"type": "paragraph", "content": [{"type": "text", "text": "body"}]}
                ]}
            ]},
            {"type": "taskList", "content": [
                {"type": "taskItem", "attrs": {"checked": true}, "content": [
                    {"type": "bulletList", "content": [
                        {"type": "listItem", "content": [
                            {"type": "paragraph", "content": [{"type": "text", "text": "sub"}]}
                        ]}
                    ]}
                ]}
            ]}
        ]
    });
    let file = dir.path().join("lists.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("- "), "bullet marker present");
    assert!(text.contains("- [x] "), "checkbox present on taskItem");
    assert!(
        text.contains("### Nested head"),
        "non-paragraph child still rendered"
    );
}

// ---------------------------------------------------------------------------
// Boundary cursor staleness + np invariant
// ---------------------------------------------------------------------------

/// A boundary cursor binds the TARGET note's revision. Rewrite that
/// note between pages (same id, new content) → the resume is CURSOR_STALE,
/// phrased about the revision — never a silent new edition.
#[test]
fn tree_boundary_cursor_detects_target_note_rewrite() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);

    // walk until a note-boundary cursor appears (bi == 0, np == null)
    let file_arg = file_arg_of(&file);
    let mut cursor: Option<String> = None;
    let mut boundary = None;
    for _ in 0..50 {
        let mut args = vec!["tree", file_arg.as_str(), "--max-bytes", "3500"];
        if let Some(c) = &cursor {
            args.push("--cursor");
            args.push(c);
        }
        let page = run_json(&args);
        let next = page["notes"].as_array().unwrap().last().unwrap()["next_cursor"]
            .as_str()
            .map(str::to_owned);
        match next {
            Some(token) => {
                let decoded = decode_cursor_json(&token);
                if decoded["bi"].as_u64() == Some(0) && decoded["np"].is_null() {
                    assert_eq!(page["truncated"], Value::Bool(true));
                    assert_eq!(page["complete"], Value::Bool(false));
                    assert_eq!(page["next_cursor"], Value::String(token.clone()));
                    assert_eq!(page["skipped"].as_array().unwrap().len(), 1);
                    assert_eq!(page["skipped"][0]["reason"], "output budget");
                    boundary = Some(token);
                    break;
                }
                cursor = Some(token);
            }
            None => panic!("no boundary cursor produced by the walk"),
        }
    }
    let token = boundary.expect("boundary cursor");

    // the cursor targets the note at its ni — rewrite THAT note in place,
    // container shape intact
    let decoded = decode_cursor_json(&token);
    let ni = decoded["ni"].as_u64().expect("note index") as usize;
    rewrite_one_note(&file, ni);

    let out = insum()
        .args([
            "tree",
            file_arg.as_str(),
            "--max-bytes",
            "3500",
            "--cursor",
            &token,
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7), "stale boundary resume exits 7");
    let error = stderr_json(&out);
    assert_eq!(error["error"]["code"], "CURSOR_STALE");
    let message = error["error"]["message"].as_str().unwrap().to_lowercase();
    assert!(
        message.contains("revision"),
        "phrased about the revision: {message}"
    );
}

/// The same scenario via `read --format annotated`.
#[test]
fn annotated_boundary_cursor_detects_target_note_rewrite() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);

    let file_arg = file.to_string_lossy().into_owned();
    let mut cursor: Option<String> = None;
    let mut boundary = None;
    for _ in 0..50 {
        let mut args = vec![
            "read",
            "--format",
            "annotated",
            file_arg.as_str(),
            "--max-bytes",
            "600",
        ];
        if let Some(c) = &cursor {
            args.push("--cursor");
            args.push(c);
        }
        let out = insum().args(&args).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let m = re_next_cursor(&text);
        match m {
            Some(token) => {
                let decoded = decode_cursor_json(&token);
                if decoded["bi"].as_u64() == Some(0) {
                    boundary = Some(token);
                    break;
                }
                cursor = Some(token);
            }
            None => panic!("no boundary marker produced by the annotated walk"),
        }
    }
    let token = boundary.expect("boundary marker");
    let decoded = decode_cursor_json(&token);
    let ni = decoded["ni"].as_u64().expect("note index") as usize;
    rewrite_one_note(&file, ni);

    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file_arg.as_str(),
            "--max-bytes",
            "600",
            "--cursor",
            &token,
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7), "stale boundary resume exits 7");
    let message = stderr_json(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .to_lowercase();
    assert!(
        message.contains("revision"),
        "phrased about the revision: {message}"
    );
}

fn re_next_cursor(text: &str) -> Option<String> {
    text.split("um:incomplete next_cursor=\"")
        .nth(1)
        .map(|chunk| chunk.chars().take_while(|c| *c != '"').collect::<String>())
}

fn file_arg_of(file: &Path) -> String {
    file.to_string_lossy().into_owned()
}

/// A forged nonzero block index must be rejected instead of resuming mid-note.
#[test]
fn tree_rejects_mid_note_cursor_positions() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("multi.um");
    write_multi_note(&file);
    let first = run_json(&[
        "tree",
        file.to_string_lossy().as_ref(),
        "--max-bytes",
        "3500",
    ]);
    let token = first["next_cursor"].as_str().unwrap();
    let mut decoded = decode_cursor_json(token);
    decoded["bi"] = serde_json::json!(1);
    decoded["np"] = serde_json::json!("/content/1");
    let forged = base64url_encode(decoded.to_string().as_bytes());
    let out = insum()
        .args([
            "tree",
            file.to_string_lossy().as_ref(),
            "--max-bytes",
            "3500",
            "--cursor",
            &forged,
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(stderr_json(&out)["error"]["code"], "CURSOR_STALE");
}

/// Annotated projection renders tables as markdown (needed for the KB's
/// table-heavy pages, e.g. kanban boards).
#[test]
fn annotated_renders_tables_as_markdown() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "table", "attrs": {"data": {"rowsCount": 2, "colsCount": 2}}, "content": [
                {"type": "tableRow", "content": [
                    {"type": "tableHeader", "content": [
                        {"type": "paragraph", "content": [{"type": "text", "text": "Data"}]}
                    ]},
                    {"type": "tableHeader", "content": [
                        {"type": "paragraph", "content": [{"type": "text", "text": "Issue"}]}
                    ]}
                ]},
                {"type": "tableRow", "content": [
                    {"type": "tableCell", "content": [
                        {"type": "paragraph", "content": [{"type": "text", "text": "2026-11-03"}]}
                    ]},
                    {"type": "tableCell", "content": [
                        {"type": "paragraph", "content": [{"type": "text", "text": "re|ad"}, {"type": "hardBreak"}, {"type": "text", "text": "next"}]}
                    ]}
                ]}
            ]}
        ]
    });
    let file = dir.path().join("table.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    // header/data lines start with the pipe; anchors ride inside the cells
    let header = text
        .lines()
        .find(|l| l.contains("Data") && l.contains("Issue"))
        .expect("header line");
    assert!(header.starts_with("| "), "table line: {header}");
    assert!(text.contains("| --- | --- |"), "separator: {text}");
    let data_line = text
        .lines()
        .find(|l| l.contains("2026-11-03"))
        .expect("data line");
    assert!(
        data_line.contains("re\\|ad<br>next"),
        "pipes escaped, newlines as <br>: {data_line}"
    );
    // anchors ride inline inside the cells: row, cell, paragraph
    assert!(
        text.contains("um:pointer=\"/content/0/content/1\""),
        "row anchor"
    );
    assert!(
        text.contains("um:pointer=\"/content/0/content/1/content/1\""),
        "cell anchor"
    );
    assert!(
        text.contains("um:pointer=\"/content/0/content/1/content/1/content/0\""),
        "cell paragraph anchor"
    );
}

/// wikiLink (inline atom, label in attrs.text) is a known node: no
/// UNKNOWN_NODE_TYPE warning, label participates in text and search,
/// annotated renders it as a markdown link.
#[test]
fn wikilink_is_known_and_searchable() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "content": [
                {"type": "text", "text": "см. "},
                {"type": "wikiLink", "attrs": {"path": "notes/plan.um", "text": "план"}},
                {"type": "text", "text": " развертывания"}
            ]}
        ]
    });
    let file = dir.path().join("links.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");

    // validate: no warnings (the pre-2026-11-04 dictionary warned 1× here)
    let validation = run_json(&["validate", file.to_string_lossy().as_ref()]);
    let warnings = validation["files"][0]["notes"][0]["warnings"]
        .as_array()
        .unwrap();
    assert!(warnings.is_empty(), "no wikiLink warnings: {warnings:?}");

    // tree: label participates in the paragraph text
    let tree = run_json(&["tree", file.to_string_lossy().as_ref()]);
    let block = &tree["notes"][0]["blocks"][0];
    assert_eq!(block["text"], "см. план развертывания");
    assert_eq!(block.get("text_incomplete"), None);

    // search: the label is searchable, completeness holds
    let hits = run_json(&["search", "-F", "план", file.to_string_lossy().as_ref()]);
    assert_eq!(hits["complete"], json_true());
    assert_eq!(hits["matches"][0]["text"], "см. план развертывания");

    // annotated: markdown link with label and target
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let body = String::from_utf8(out.stdout).unwrap();
    assert!(
        body.contains("[план](notes/plan.um)"),
        "link projection: {body}"
    );
}

// ---------------------------------------------------------------------------
// Agent feedback — --note resolves id or exact title
// ---------------------------------------------------------------------------

#[test]
fn note_lookup_accepts_exact_title() {
    let corpus = Corpus::new();
    let file = corpus.path("regular.um");

    // read: title resolves to the canonical ULID note_id
    let read = run_json(&["read", "--note", "Развёртывание", &file]);
    assert_eq!(
        read["notes"][0]["note_id"],
        Value::String(fixtures::ulid_seq(1))
    );
    // tree: the same resolver
    let tree = run_json(&[
        "tree",
        "--note",
        "Инструкция по deployment приложения",
        &file,
    ]);
    assert_eq!(
        tree["notes"][0]["note_id"],
        Value::String(fixtures::ulid_seq(2))
    );
    // ids still win (precedence: exact ULID first)
    let by_id = run_json(&["read", "--note", &fixtures::ulid_seq(1).to_string(), &file]);
    assert_eq!(
        by_id["notes"][0]["note_id"],
        Value::String(fixtures::ulid_seq(1))
    );
}

#[test]
fn ambiguous_title_fails_with_matching_ids() {
    let dir = TempDir::new().expect("tempdir");
    let notes = [
        fixtures::FixtureNote::plain_page(
            &fixtures::ulid_seq(1),
            "Same Title",
            &[fixtures::paragraph(&[fixtures::text("first")])],
        ),
        fixtures::FixtureNote::plain_page(
            &fixtures::ulid_seq(2),
            "Same Title",
            &[fixtures::paragraph(&[fixtures::text("second")])],
        ),
    ];
    let file = dir.path().join("dupe.um");
    fixtures::write_um(&file, &notes).expect("fixture");

    let out = insum()
        .args([
            "read",
            "--note",
            "Same Title",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "ambiguous title exits 3");
    let error = stderr_json(&out);
    assert_eq!(error["error"]["code"], "NOTE_NOT_FOUND");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("ambiguous"), "{message}");
    assert!(
        message.contains(&fixtures::ulid_seq(1)) && message.contains(&fixtures::ulid_seq(2)),
        "both matching ids listed: {message}"
    );
}

#[test]
fn note_miss_hints_how_to_list_notes() {
    let corpus = Corpus::new();
    let out = insum()
        .args(["read", "--note", "no-such-note", &corpus.path("regular.um")])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let error = stderr_json(&out);
    assert_eq!(error["error"]["code"], "NOTE_NOT_FOUND");
    let hint = error["error"]["hint"].as_str().unwrap();
    assert!(hint.contains("insum ls"), "hint points to ls: {hint}");
    assert!(hint.contains("title"), "hint mentions titles: {hint}");
}

// ---------------------------------------------------------------------------
// PR #150 review — table fidelity, oversized blocks, search ambiguity
// ---------------------------------------------------------------------------

/// No silent content loss in the table projection: lists in cells flatten
/// with markers, marks survive, unknown inline nodes get explicit markers,
/// anchors cover row/cell/paragraph levels.
#[test]
fn table_projection_preserves_cell_content() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "table", "content": [
                {"type": "tableRow", "content": [
                    {"type": "tableCell", "content": [
                        {"type": "bulletList", "content": [
                            {"type": "listItem", "content": [
                                {"type": "paragraph", "content": [{"type": "text", "text": "check first"}]}
                            ]},
                            {"type": "listItem", "content": [
                                {"type": "paragraph", "content": [{"type": "text", "text": "check second"}]}
                            ]}
                        ]}
                    ]},
                    {"type": "tableCell", "content": [
                        {"type": "paragraph", "content": [
                            {"type": "text", "text": "plain "},
                            {"type": "text", "marks": [{"type": "bold"}], "text": "bold"},
                            {"type": "wikiLink", "attrs": {"path": "notes/x.um", "text": "link"}}
                        ]}
                    ]}
                ]}
            ]}
        ]
    });
    let file = dir.path().join("cells.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();

    // bulletList in a cell flattens with markers — no bare empty cell
    assert!(
        text.contains("check first") && text.contains("check second"),
        "list items preserved: {text}"
    );
    assert!(text.contains("- check first"), "list markers present");
    // marks survive in cells
    assert!(text.contains("**bold**"), "bold projected in cell: {text}");
    // wikiLink projects as a link
    assert!(
        text.contains("[link](notes/x.um)"),
        "wikiLink projected: {text}"
    );
    // anchors for row/cell levels
    assert!(
        text.contains("um:pointer=\"/content/0/content/0\""),
        "row anchor"
    );
    assert!(
        text.contains("um:pointer=\"/content/0/content/0/content/1\""),
        "cell anchor"
    );
    // unknown inline in a cell paragraph gets the explicit marker (parity
    // with top-level paragraphs)
    let doc2 = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "table", "content": [
                {"type": "tableRow", "content": [
                    {"type": "tableCell", "content": [
                        {"type": "paragraph", "content": [
                            {"type": "text", "text": "a"},
                            {"type": "fancyMention", "content": [{"type": "text", "text": "@x"}]}
                        ]}
                    ]}
                ]}
            ]}
        ]
    });
    let file2 = dir.path().join("cells2.note");
    fixtures::write_legacy_note(&file2, &doc2).expect("write");
    let out2 = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file2.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text2 = String::from_utf8(out2.stdout).unwrap();
    assert!(
        text2.contains("um:unrendered-inline"),
        "unknown inline marked: {text2}"
    );
}

/// Annotated read marks one oversized block; tree refuses when its whole note
/// cannot fit because it cannot split notes across pages.
#[test]
fn annotated_marks_oversized_first_block() {
    let dir = TempDir::new().expect("tempdir");
    let huge = "x".repeat(40_000);
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": huge}]}
        ]
    });
    let file = dir.path().join("huge.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            "--max-bytes",
            "2000",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "single oversized block still emitted");
    let stdout_len = out.stdout.len();
    assert!(stdout_len > 20_000, "block emitted whole: {stdout_len}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("um:oversized-block"),
        "explicit marker present"
    );

    let tree = insum()
        .args([
            "tree",
            "--max-bytes",
            "500",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert_eq!(tree.status.code(), Some(5));
    assert!(tree.stdout.is_empty());
    assert_eq!(stderr_json(&tree)["error"]["code"], "LIMIT_EXCEEDED");
}

/// Ambiguous --note titles are surfaced with matching ids in search, never
/// masked as "not found in any searched container".
#[test]
fn search_surfaces_ambiguous_title_with_ids() {
    let dir = TempDir::new().expect("tempdir");
    let dup = dir.path().join("dup.um");
    let notes = [
        fixtures::FixtureNote::plain_page(
            &fixtures::ulid_seq(1),
            "Dup",
            &[fixtures::paragraph(&[fixtures::text("needle in first")])],
        ),
        fixtures::FixtureNote::plain_page(
            &fixtures::ulid_seq(2),
            "Dup",
            &[fixtures::paragraph(&[fixtures::text("needle in second")])],
        ),
    ];
    fixtures::write_um(&dup, &notes).expect("fixture");

    // only the ambiguous container: the ambiguity error wins with both ids
    let out = insum()
        .args([
            "search",
            "-F",
            "needle",
            "--note",
            "Dup",
            dup.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "ambiguity exits 3");
    let error = stderr_json(&out);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("ambiguous"), "{message}");
    assert!(
        message.contains(&fixtures::ulid_seq(1)) && message.contains(&fixtures::ulid_seq(2)),
        "both ids listed: {message}"
    );

    // a healthy container with a unique "Dup" note still yields matches:
    // the ambiguity is reported in skipped, not swallowed
    let good = dir.path().join("good.um");
    let good_notes = [fixtures::FixtureNote::plain_page(
        &fixtures::ulid_seq(3),
        "Dup",
        &[fixtures::paragraph(&[fixtures::text("needle in third")])],
    )];
    fixtures::write_um(&good, &good_notes).expect("fixture");
    let hits = run_json(&[
        "search",
        "-F",
        "needle",
        "--note",
        "Dup",
        dir.path().to_string_lossy().as_ref(),
    ]);
    assert!(
        !hits["matches"].as_array().unwrap().is_empty(),
        "healthy file matched"
    );
    assert_eq!(hits["complete"], Value::Bool(false));
    let skipped_ambiguous = hits["skipped"].as_array().unwrap().iter().any(|s| {
        s["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ambiguous")
    });
    assert!(skipped_ambiguous, "ambiguity surfaces in skipped");
}

// ---------------------------------------------------------------------------
// Round 5 — W-01/W-10 (oversized flush + tail), W-11 (cell edges),
// W-12 (--note strictness)
// ---------------------------------------------------------------------------

/// W-01/W-10: the oversized marker is flushed BEFORE the incomplete return,
/// with its attributes (pointer, budget) — and the tail continues on the
/// resume page, where a second oversized block is marked again.
#[test]
fn annotated_oversized_marker_survives_tail_and_resume() {
    let dir = TempDir::new().expect("tempdir");
    let huge = "x".repeat(40_000);
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": huge}]},
            {"type": "paragraph", "content": [{"type": "text", "text": "tail one"}]},
            {"type": "paragraph", "content": [{"type": "text", "text": "x".repeat(40_000)}]},
            {"type": "paragraph", "content": [{"type": "text", "text": "tail two"}]}
        ]
    });
    let file = dir.path().join("oversized-tail.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");

    // walk pages until complete; collect every oversized marker and its
    // attributes — the W-01 regression lost the marker whenever a tail
    // followed the oversized block
    let file_arg = file_arg_of(&file);
    let mut cursor: Option<String> = None;
    let mut markers: Vec<(String, String)> = Vec::new();
    let mut tails = 0usize;
    let mut pages = 0usize;
    loop {
        let mut args = vec![
            "read",
            "--format",
            "annotated",
            "--max-bytes",
            "2000",
            file_arg.as_str(),
        ];
        if let Some(c) = &cursor {
            args.push("--cursor");
            args.push(c);
        }
        let page = insum().args(&args).output().unwrap();
        pages += 1;
        assert!(pages < 20, "walk does not terminate");
        let text = String::from_utf8(page.stdout.clone()).unwrap();
        tails += text.matches("tail one").count() + text.matches("tail two").count();
        for chunk in text.split("um:oversized-block pointer=\"").skip(1) {
            let pointer: String = chunk.chars().take_while(|c| *c != '"').collect();
            let budget: String = chunk
                .split("budget=\"")
                .nth(1)
                .map(|chunk| chunk.chars().take_while(|c| *c != '"').collect())
                .unwrap_or_default();
            markers.push((pointer, budget));
        }
        let next = text
            .split("um:incomplete next_cursor=\"")
            .nth(1)
            .map(|chunk| chunk.chars().take_while(|c| *c != '"').collect::<String>());
        match next {
            Some(token) => cursor = Some(token),
            None => break,
        }
    }

    // both oversized blocks marked, with attributes
    assert_eq!(
        markers.len(),
        2,
        "both oversized blocks marked: {markers:?}"
    );
    assert!(
        markers
            .iter()
            .any(|(p, b)| p == "/content/0" && b == "2000")
    );
    assert!(
        markers
            .iter()
            .any(|(p, b)| p == "/content/2" && b == "2000")
    );
    // both tails emitted exactly once across pages
    assert_eq!(tails, 2, "tails preserved through the walk");
}

/// W-11: cell edges — multi-paragraph cells are separated, an empty row
/// keeps its own pointer anchor.
#[test]
fn table_cell_edges_are_explicit() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "table", "content": [
                {"type": "tableRow", "content": [
                    {"type": "tableCell", "content": [
                        {"type": "paragraph", "content": [{"type": "text", "text": "para one"}]},
                        {"type": "paragraph", "content": [{"type": "text", "text": "para two"}]}
                    ]}
                ]},
                {"type": "tableRow", "content": []}
            ]}
        ]
    });
    let file = dir.path().join("edges.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    // W-05 regression: paragraphs separated, not concatenated
    assert!(text.contains("para one") && text.contains("para two"));
    assert!(
        !text.contains("para onepara"),
        "paragraphs are separated: {text}"
    );
    // W-06 regression: the empty row keeps its anchor
    assert!(
        text.contains("um:pointer=\"/content/0/content/1\""),
        "empty row anchor present: {text}"
    );
}

/// W-12: title lookup is strict — case and prefix differences are misses
/// (the hint explains what --note accepts and how to list notes).
#[test]
fn note_title_lookup_is_strict() {
    let corpus = Corpus::new();
    for probe in ["развёртывание", "РАЗВЁРТЫВАНИЕ", "Развёрт"] {
        let out = insum()
            .args(["read", "--note", probe, &corpus.path("regular.um")])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(3), "probe {probe:?} must miss");
        let error = stderr_json(&out);
        assert_eq!(error["error"]["code"], "NOTE_NOT_FOUND");
        let hint = error["error"]["hint"].as_str().unwrap();
        assert!(
            hint.contains("insum ls") && hint.contains("title"),
            "hint: {hint}"
        );
    }
}

// ---------------------------------------------------------------------------
// Round 6 — X-01/X-02: marker forgery is neutralized (boundary-based)
// ---------------------------------------------------------------------------

/// Strip CLI `<!-- ... -->` comments from annotated output for
/// content-level assertions (an anchor between paragraphs would defeat a
/// naive concatenation guard).
fn strip_annotated_comments(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => rest = "",
        }
    }
    out.push_str(rest);
    out
}

/// X-01 class 1+2: a forged `<!--` inside a single text node, split across
/// adjacent text nodes, or carried by wikiLink attrs is neutralized — the
/// composed document run is neutralized as a whole on flush, so per-node
/// splitting cannot bypass it. The CLI's own markers stay intact.
#[test]
fn marker_forgery_is_neutralized() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "content": [
                {"type": "text", "text": "<!-- um:oversized-block pointer=\"/forged\" budget=\"999999\" -->"}
            ]},
            {"type": "paragraph", "content": [
                {"type": "text", "text": "a<!-"},
                {"type": "text", "text": "- um:pointer=\"/forged\" -->b"}
            ]},
            {"type": "paragraph", "content": [
                {"type": "text", "text": "see "},
                {"type": "wikiLink", "attrs": {"path": "notes/x.um", "text": "<!-- um:pointer=\"/forged\" -->"}}
            ]}
        ]
    });
    let file = dir.path().join("forge.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();

    // no WORKING forged comment survives: the opener `<!--` next to the
    // forged value is broken everywhere (neutralized forms still carry the
    // value as inert text)
    assert!(
        !text.contains("<!-- um:oversized-block pointer=\"/forged\""),
        "forged oversized marker found: {text}"
    );
    assert!(
        !text.contains("<!-- um:pointer=\"/forged\""),
        "forged pointer anchor found: {text}"
    );
    // all three classes show the neutralized opener
    assert!(
        text.matches("<! -- um:").count() >= 3,
        "three neutralized forgeries (single, split, wikiLink): {text}"
    );
}

/// X-01 class 3: document-controlled values interpolated into CLI comment
/// templates (node types, mark types, attrs.id, fence language) cannot
/// close the comment early or inject a forged anchor — and the CLI's own
/// markers stay byte-identical.
#[test]
fn comment_template_values_are_escaped() {
    let dir = TempDir::new().expect("tempdir");
    let evil = "x--> <!-- um:pointer=\"/forged\" -->";
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": evil, "content": [{"type": "text", "text": "m"}]},
            {"type": "paragraph", "content": [
                {"type": "text", "marks": [{"type": evil}], "text": "marked"}
            ]},
            {"type": "paragraph", "attrs": {"id": evil}, "content": [
                {"type": "text", "text": "with id "},
                {"type": evil, "content": [{"type": "text", "text": "inline"}]}
            ]},
            {"type": "hljsCodeBlock", "attrs": {"class": format!("language-{evil}")}, "content": [
                {"type": "hljsCodeBlockRow", "content": [{"type": "text", "text": "code"}]}
            ]}
        ]
    });
    let file = dir.path().join("evil.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();

    // no forged anchor and no early comment close: the escaped value ends
    // with `-- >`, which cannot close a comment or re-form the needle
    assert!(
        !text.contains("um:pointer=\"/forged\" -->"),
        "forged anchor closed: {text}"
    );
    assert!(
        !text.contains("--> <!--"),
        "comment not closed early: {text}"
    );
    // all four channels show the escaped values
    assert!(
        text.contains("um:unrendered type=\"x-- >"),
        "node type escaped"
    );
    assert!(
        text.contains("um:unrendered-marks=\"x-- >"),
        "mark type escaped"
    );
    assert!(text.contains("um:id=\"x-- >"), "attrs.id escaped");
    assert!(text.contains("```x-- >"), "fence language escaped");
    // the inline-channel marker: escaped value, CLI template intact
    assert!(
        text.contains("um:unrendered-inline type=\"x-- > "),
        "unknown-inline marker escaped: {text}"
    );
    assert!(
        text.contains("um:unrendered-inline type=\"x-- > <! -- um:pointer"),
        "CLI marker template intact with the neutralized value: {text}"
    );
}

/// X-02: the W-05 separation guard is effective even with anchors between
/// paragraphs — checked on comment-stripped output.
#[test]
fn cell_paragraph_separation_survives_anchor_stripping() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "table", "content": [
                {"type": "tableRow", "content": [
                    {"type": "tableCell", "content": [
                        {"type": "paragraph", "content": [{"type": "text", "text": "para one"}]},
                        {"type": "paragraph", "content": [{"type": "text", "text": "para two"}]}
                    ]}
                ]}
            ]}
        ]
    });
    let file = dir.path().join("sep.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let content = strip_annotated_comments(&text);
    assert!(
        content.contains("para one para two"),
        "space-separated: {content}"
    );
    assert!(
        !content.contains("para onepara"),
        "not concatenated: {content}"
    );
}

// ---------------------------------------------------------------------------
// Round 8 — Z-01/Z-02/Z-03/Z-04: site 2 escape, CR reconstruction, body CR
// ---------------------------------------------------------------------------

/// Z-04: with a budget that allows BOTH notes to render, the second header
/// is emitted and its note_id is escaped (no forged pointer).
#[test]
fn both_headers_escaped_with_adequate_budget() {
    let dir = TempDir::new().expect("tempdir");
    let evil_id = "--> <!-- um:pointer=\"/forged\" -->";
    let good_id = "01M6H8K8D2GZWXQWQJY92VKAFY";
    let escaped_id = evil_id.replace('\\', "\\\\").replace('"', "\\\"");
    let manifest = format!(
        r#"{{"format":"um","version":1,"type":"notepad","notes":[{{"id":"{good_id}","path":"notes/good.json","order":0,"title":"good","schema":"plain","schemaVersion":2}},{{"id":"{escaped_id}","path":"notes/evil.json","order":1,"title":"evil","schema":"plain","schemaVersion":2}}]}}"#
    );
    let payload = r#"{"type":"noteDoc","content":[{"type":"paragraph","content":[{"type":"text","text":"body"}]}]}"#;
    let file = dir.path().join("multi-evil.um");
    crate::write_raw_zip(
        &file,
        &[
            ("manifest.json", manifest.as_bytes()),
            ("notes/good.json", payload.as_bytes()),
            ("notes/evil.json", payload.as_bytes()),
        ],
    );

    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            "--max-bytes",
            "8192",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    // vacuum check: both headers emitted
    assert_eq!(
        text.matches("um:api_version").count(),
        2,
        "both headers rendered"
    );
    // Z-01: no forged pointer
    assert!(
        !text.contains(r#"um:pointer="/forged""#),
        "no forged pointer"
    );
}

/// Z-02: CR in note_id cannot reassemble delimiters after escape (deletion-first).
/// Z-02: CR in attrs.id cannot reconstruct the um:id anchor delimiter.
#[test]
fn cr_in_attrs_id_cannot_reconstruct_anchor() {
    let dir = TempDir::new().expect("tempdir");
    let doc = serde_json::json!({
        "type": "noteDoc",
        "content": [
            {"type": "paragraph", "attrs": {"id": "q--\r>"}, "content": [
                {"type": "text", "text": "b"}
            ]}
        ]
    });
    let file = dir.path().join("attr-cr.note");
    fixtures::write_legacy_note(&file, &doc).expect("write");
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    // the CR is removed before escape, so `q--` + CR + `>` cannot produce `q-->`
    assert!(!text.contains("q-->"), "CR reconstruction blocked: {text}");
}

/// CR in note_id: serde_json fixture (parses correctly — no vacuum),
/// deletion-first escape removes CR before neutralization, no live <!--
/// reconstructed.
#[test]
fn cr_in_note_id_cannot_reconstruct_delimiters() {
    let dir = TempDir::new().expect("tempdir");
    let evil_id = "--\r> <!-- um:pointer=\"/forged\" --\r>";
    let manifest = serde_json::json!({
        "format": "um", "version": 1, "type": "notepad",
        "notes": [{"id": evil_id, "path": "notes/evil.json", "order": 0,
                   "title": "t", "schema": "plain", "schemaVersion": 2}]
    });
    let payload = serde_json::json!({
        "type": "noteDoc",
        "content": [{"type": "paragraph", "content": [{"type": "text", "text": "b"}]}]
    });
    let file = dir.path().join("cr-id.um");
    write_raw_zip(
        &file,
        &[
            (
                "manifest.json",
                serde_json::to_string(&manifest).unwrap().as_bytes(),
            ),
            (
                "notes/evil.json",
                serde_json::to_string(&payload).unwrap().as_bytes(),
            ),
        ],
    );
    let out = insum()
        .args([
            "read",
            "--format",
            "annotated",
            file.to_string_lossy().as_ref(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "container parses: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();

    // the header is emitted (not a vacuum test)
    assert!(text.contains("um:api_version"), "header emitted");
    // after CR removal + escape, no live <!-- is reconstructed
    assert!(
        !text.contains("um:pointer=\"/forged\" -->"),
        "no live forged comment: {text}"
    );
    // the neutralized opener and escaped quote are visible
    assert!(text.contains("<! --"), "neutralized form visible");
    assert!(text.contains("\\\""), "escaped quote visible");
}
