use assert_cmd::Command;
use insum_test_utils as fixtures;
use serde_json::{Value, json};
use tempfile::TempDir;

fn run(args: &[&str]) -> Value {
    let output = Command::cargo_bin("insum")
        .unwrap()
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn run_error(args: &[&str]) -> Value {
    let output = Command::cargo_bin("insum")
        .unwrap()
        .args(args)
        .output()
        .unwrap();
    assert!(!output.status.success());
    serde_json::from_slice(&output.stderr).unwrap()
}

#[test]
fn query_rejects_zero_effective_match_capacity() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("page.um");
    let note = fixtures::FixtureNote::title_page_v3(
        &fixtures::ulid_seq(1),
        "one",
        &[fixtures::note_property("Status", &["open"])],
        &[],
    );
    fixtures::write_um(&path, &[note]).unwrap();
    let output = Command::cargo_bin("insum")
        .unwrap()
        .env("UM_MAX_SEARCH_MATCHES", "0")
        .args([
            "query",
            "--where",
            "property:Status=open",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let err: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(err["error"]["code"], "LIMIT_EXCEEDED");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no effective match capacity")
    );
}

#[test]
fn query_omits_warnings_before_dropping_a_fitting_match() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("page.um");
    let mut property = fixtures::note_property("Status", &["open"]);
    property["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"futureChild"}));
    let note =
        fixtures::FixtureNote::title_page_v3(&fixtures::ulid_seq(1), "one", &[property], &[]);
    fixtures::write_um(&path, &[note]).unwrap();
    let path = path.to_string_lossy().into_owned();
    let baseline = run(&["query", "--where", "property:Status=open", &path]);
    assert_eq!(baseline["matches"].as_array().unwrap().len(), 1);
    let warning_count = baseline["warnings"].as_array().unwrap().len();
    assert!(warning_count > 0);

    let mut expected = baseline;
    expected["warnings"] = json!([]);
    expected["warnings_omitted"] = json!(warning_count);
    expected["complete"] = json!(false);
    let budget = serde_json::to_vec(&expected).unwrap().len() + 1;
    let budget = budget.to_string();
    let bounded = run(&[
        "query",
        "--where",
        "property:Status=open",
        "--max-bytes",
        &budget,
        &path,
    ]);
    assert_eq!(bounded["matches"].as_array().unwrap().len(), 1);
    assert_eq!(bounded["warnings"], json!([]));
    assert_eq!(bounded["warnings_omitted"], json!(warning_count));
}

#[test]
fn property_query_and_cursor_are_deterministic_and_revision_bound() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("pages.um");
    let notes = [
        fixtures::FixtureNote::title_page_v3(
            &fixtures::ulid_seq(1),
            "one",
            &[fixtures::note_property("Status", &["open"])],
            &[],
        ),
        fixtures::FixtureNote::title_page_v3(
            &fixtures::ulid_seq(2),
            "two",
            &[fixtures::note_property("Status", &["open"])],
            &[],
        ),
    ];
    fixtures::write_um(&path, &notes).unwrap();
    let path = path.to_string_lossy().to_string();
    let first = run(&[
        "query",
        "--where",
        "property:Status=open",
        "--limit",
        "1",
        &path,
    ]);
    assert_eq!(first["matches"].as_array().unwrap().len(), 1);
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = run(&[
        "query",
        "--where",
        "property:Status=open",
        "--limit",
        "1",
        "--cursor",
        cursor,
        &path,
    ]);
    assert_eq!(second["matches"].as_array().unwrap().len(), 1);
    assert_eq!(second["matches"][0]["note_id"], fixtures::ulid_seq(2));
    let text = Command::cargo_bin("insum")
        .unwrap()
        .args([
            "query",
            "--where",
            "property:Status=open",
            "--limit",
            "1",
            "--format",
            "text",
            &path,
        ])
        .output()
        .unwrap();
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("note_rev: sha256:"));
    assert!(text.contains("property Status = open"));
    assert!(text.contains("next_cursor: "));
    assert!(text.len() < 4000);
    let bounded = run(&[
        "query",
        "--where",
        "property:Status=open",
        "--limit",
        "1",
        "--max-bytes",
        "4000",
        &path,
    ]);
    assert!(serde_json::to_vec(&bounded).unwrap().len() < 4000);
    let pretty = Command::cargo_bin("insum")
        .unwrap()
        .args([
            "--pretty",
            "query",
            "--where",
            "property:Status=open",
            "--limit",
            "1",
            "--max-bytes",
            "4000",
            &path,
        ])
        .output()
        .unwrap();
    assert!(
        pretty.status.success(),
        "{}",
        String::from_utf8_lossy(&pretty.stderr)
    );
    assert!(pretty.stdout.len() <= 4000);
    let repeated = run(&[
        "query",
        "--where",
        "property:Status=open",
        "--where",
        "property:Status=open",
        &path,
    ]);
    assert_eq!(
        repeated["matches"][0]["properties"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn query_counts_a_symlink_and_target_as_one_physical_source() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().unwrap();
    let target = dir.path().join("page.um");
    let alias = dir.path().join("alias.um");
    let note = fixtures::FixtureNote::title_page_v3(
        &fixtures::ulid_seq(1),
        "one",
        &[fixtures::note_property("Status", &["open"])],
        &[],
    );
    fixtures::write_um(&target, &[note]).unwrap();
    symlink(&target, &alias).unwrap();
    let target = target.to_str().unwrap();
    let alias = alias.to_str().unwrap();

    let result = run(&["query", "--where", "property:Status=open", target, alias]);
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
}

#[test]
fn table_predicates_must_match_one_row() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("rows.note");
    let doc = fixtures::title_doc_v3(
        "rows",
        &[],
        &[fixtures::table(&[
            fixtures::table_row(
                None,
                &[
                    fixtures::table_header(None, "Status"),
                    fixtures::table_header(None, "MR"),
                ],
            ),
            fixtures::table_row(
                None,
                &[
                    fixtures::table_cell_text(None, "open"),
                    fixtures::table_cell_text(None, "1"),
                ],
            ),
            fixtures::table_row(
                None,
                &[
                    fixtures::table_cell_text(None, "closed"),
                    fixtures::table_cell_text(None, "2"),
                ],
            ),
        ])],
    );
    fixtures::write_legacy_note(&path, &doc).unwrap();
    let path = path.to_string_lossy().to_string();
    let result = run(&[
        "query",
        "--where",
        "table:Status=open",
        "--where",
        "table:MR=2",
        &path,
    ]);
    assert!(result["matches"].as_array().unwrap().is_empty());
    let repeated = run(&[
        "query",
        "--where",
        "table:Status=open",
        "--where",
        "table:Status=open",
        &path,
    ]);
    assert!(
        !repeated["matches"].as_array().unwrap().is_empty(),
        "{repeated}"
    );
    assert_eq!(
        repeated["matches"][0]["tables"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn duplicate_headers_and_ragged_rows_are_explicit_errors() {
    let dir = TempDir::new().unwrap();
    let duplicate = dir.path().join("duplicate.note");
    let duplicate_doc = fixtures::title_doc_v3(
        "duplicate",
        &[],
        &[fixtures::table(&[
            fixtures::table_row(
                None,
                &[
                    fixtures::table_header(None, "Status"),
                    fixtures::table_header(None, "Status"),
                ],
            ),
            fixtures::table_row(
                None,
                &[
                    fixtures::table_cell_text(None, "open"),
                    fixtures::table_cell_text(None, "open"),
                ],
            ),
        ])],
    );
    fixtures::write_legacy_note(&duplicate, &duplicate_doc).unwrap();
    let duplicate = duplicate.to_string_lossy().to_string();
    let error = run_error(&["query", "--where", "table:Status=open", &duplicate]);
    assert_eq!(error["error"]["code"], "NOTE_DOC_INVALID");
    assert_eq!(error["error"]["details"]["code"], "TABLE_HEADER_DUPLICATE");

    let ragged = dir.path().join("ragged.note");
    let ragged_doc = fixtures::title_doc_v3(
        "ragged",
        &[],
        &[fixtures::table(&[
            fixtures::table_row(
                None,
                &[
                    fixtures::table_header(None, "Status"),
                    fixtures::table_header(None, "MR"),
                ],
            ),
            fixtures::table_row(None, &[fixtures::table_cell_text(None, "open")]),
        ])],
    );
    fixtures::write_legacy_note(&ragged, &ragged_doc).unwrap();
    let ragged = ragged.to_string_lossy().to_string();
    let error = run_error(&["query", "--where", "table:Unknown=open", &ragged]);
    assert_eq!(error["error"]["code"], "NOTE_DOC_INVALID");
    assert_eq!(error["error"]["details"]["code"], "TABLE_ROW_RAGGED");
}

#[test]
fn tiny_budget_fails_explicitly_when_result_cannot_fit() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("page.note");
    let doc = fixtures::title_doc_v3("one", &[fixtures::note_property("Status", &["open"])], &[]);
    fixtures::write_legacy_note(&path, &doc).unwrap();
    let path = path.to_string_lossy().to_string();
    let error = run_error(&[
        "query",
        "--where",
        "property:Status=open",
        "--max-bytes",
        "100",
        &path,
    ]);
    assert_eq!(error["error"]["code"], "LIMIT_EXCEEDED");
}

#[test]
fn budget_never_skips_an_oversized_early_result_for_a_smaller_later_match() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("pages.um");
    let many_properties: Vec<_> = (0..30)
        .map(|_| fixtures::note_property("Status", &["open"]))
        .collect();
    let notes = [
        fixtures::FixtureNote::title_page_v3(
            &fixtures::ulid_seq(1),
            "large",
            &many_properties,
            &[],
        ),
        fixtures::FixtureNote::title_page_v3(
            &fixtures::ulid_seq(2),
            "small",
            &[fixtures::note_property("Status", &["open"])],
            &[],
        ),
    ];
    fixtures::write_um(&path, &notes).unwrap();
    let path = path.to_string_lossy().to_string();
    let error = run_error(&[
        "query",
        "--where",
        "property:Status=open",
        "--max-bytes",
        "1600",
        &path,
    ]);
    assert_eq!(error["error"]["code"], "LIMIT_EXCEEDED");
}

#[test]
fn skipped_envelope_is_included_in_the_output_budget() {
    let dir = TempDir::new().unwrap();
    for index in 0..20 {
        std::fs::write(dir.path().join(format!("bad-{index}.note")), "invalid note").unwrap();
    }
    let dir = dir.path().to_string_lossy().to_string();
    let result = run(&[
        "query",
        "--where",
        "property:Status=open",
        "--max-bytes",
        "500",
        &dir,
    ]);
    assert!(serde_json::to_vec(&result).unwrap().len() < 500);
    assert!(result["skipped_omitted"].as_u64().unwrap_or(0) > 0);
}

#[test]
fn projection_diagnostics_lower_completeness_instead_of_silent_misses() {
    let dir = TempDir::new().unwrap();
    let property_path = dir.path().join("unknown-property.note");
    let mut property_doc = fixtures::title_doc_v3(
        "unknown",
        &[fixtures::note_property("Status", &["open"])],
        &[],
    );
    let property = property_doc["content"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["type"] == "noteProperty")
        .unwrap();
    property["content"][1]["content"] = json!([{"type":"futureWidget"}]);
    fixtures::write_legacy_note(&property_path, &property_doc).unwrap();
    let property_path = property_path.to_string_lossy().to_string();
    let result = run(&["query", "--where", "property:Status=open", &property_path]);
    assert_eq!(result["complete"], false);
    assert!(
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "UNKNOWN_NODE_TYPE")
    );

    let table_path = dir.path().join("unknown-table.note");
    let mut table_doc = fixtures::title_doc_v3(
        "table",
        &[],
        &[fixtures::table(&[
            fixtures::table_row(None, &[fixtures::table_header(None, "Status")]),
            fixtures::table_row(None, &[fixtures::table_cell_text(None, "open")]),
        ])],
    );
    let table = table_doc["content"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|node| node["type"] == "table")
        .unwrap();
    table["content"][0]["type"] = json!("paragraph");
    fixtures::write_legacy_note(&table_path, &table_doc).unwrap();
    let table_path = table_path.to_string_lossy().to_string();
    let result = run(&["query", "--where", "table:Status=open", &table_path]);
    assert_eq!(result["complete"], false);
    assert!(
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "TABLE_STRUCTURE")
    );
}

#[test]
fn table_empty_and_unmarked_header_diagnostics_lower_completeness() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("diagnostics.note");
    let doc = fixtures::title_doc_v3(
        "diagnostics",
        &[],
        &[
            fixtures::table(&[]),
            fixtures::table(&[
                fixtures::table_row(None, &[fixtures::table_cell_text(None, "Status")]),
                fixtures::table_row(None, &[fixtures::table_cell_text(None, "open")]),
            ]),
        ],
    );
    fixtures::write_legacy_note(&path, &doc).unwrap();
    let path = path.to_string_lossy().to_string();
    let result = run(&["query", "--where", "table:Status=missing", &path]);
    assert_eq!(result["complete"], false);
    let codes: Vec<_> = result["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["code"].as_str())
        .collect();
    assert!(codes.contains(&"TABLE_EMPTY"));
    assert!(codes.contains(&"TABLE_HEADER_UNMARKED"));
}

#[test]
fn cursor_rejects_changed_source_revision() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("pages.um");
    let make_notes = |value: &'static str| {
        [
            fixtures::FixtureNote::title_page_v3(
                &fixtures::ulid_seq(1),
                "one",
                &[fixtures::note_property("Status", &[value])],
                &[],
            ),
            fixtures::FixtureNote::title_page_v3(
                &fixtures::ulid_seq(2),
                "two",
                &[fixtures::note_property("Status", &["open"])],
                &[],
            ),
        ]
    };
    fixtures::write_um(&path, &make_notes("open")).unwrap();
    let path = path.to_string_lossy().to_string();
    let first = run(&[
        "query",
        "--where",
        "property:Status=open",
        "--limit",
        "1",
        &path,
    ]);
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    fixtures::write_um(std::path::Path::new(&path), &make_notes("closed")).unwrap();
    let output = Command::cargo_bin("insum")
        .unwrap()
        .args([
            "query",
            "--where",
            "property:Status=open",
            "--limit",
            "1",
            "--cursor",
            &cursor,
            &path,
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "CURSOR_STALE");
}
