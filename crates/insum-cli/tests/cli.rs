//! CLI contract tests — (`--version`),/ (call, exit codes),
//! (JSON error envelope on stderr, empty stdout).

use assert_cmd::Command;
use serde_json::Value;
#[cfg(unix)]
use serde_json::json;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::process::Stdio;

fn insum() -> Command {
    Command::cargo_bin("insum").expect("insum binary builds")
}

#[test]
fn version_outputs_json_contract() {
    let output = insum().arg("--version").output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let value: Value = serde_json::from_str(&stdout).expect("stdout is one JSON document");
    assert_eq!(value["api_version"], 1);
    assert!(value["cli_version"].as_str().unwrap().starts_with("0."));
    assert_eq!(value["api_versions"], serde_json::json!([1]));
    assert_eq!(value["um_versions"], serde_json::json!([1]));
    // exactly one JSON document and a trailing newline
    assert!(stdout.ends_with('\n'));
}

#[test]
fn pretty_flag_indents_version_output() {
    let compact = insum().arg("--version").output().unwrap();
    let pretty = insum().arg("--pretty").arg("--version").output().unwrap();
    let compact_text = String::from_utf8(compact.stdout).unwrap();
    let pretty_text = String::from_utf8(pretty.stdout).unwrap();
    // same document, different formatting
    let a: Value = serde_json::from_str(&compact_text).unwrap();
    let b: Value = serde_json::from_str(&pretty_text).unwrap();
    assert_eq!(a, b);
    assert!(pretty_text.contains('\n'), "pretty output is multi-line");
    // --pretty works before and after the subcommand-less flag position
    let after = insum().arg("--version").arg("--pretty").output().unwrap();
    assert!(String::from_utf8(after.stdout).unwrap().contains('\n'));
}

#[test]
fn help_outputs_text_and_exits_zero() {
    let output = insum().arg("--help").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("insum"));
    assert!(stdout.contains("Usage"));
}

#[test]
fn apply_help_documents_package_envelope_and_state_operation_shapes() {
    let output = insum().args(["apply", "--help"]).output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    for fragment in [
        "api_version",
        "base_note_rev",
        "note_id",
        "\"operations\"",
        "\"op\":\"set_property\"",
        "\"op\":\"set_table_cell\"",
        "\"where\"",
        "\"op\":\"upsert_table_row\"",
        "\"match\"",
        "\"position\"",
    ] {
        assert!(
            stdout.contains(fragment),
            "apply help must include {fragment:?}"
        );
    }
}

#[test]
fn schema_flag_is_shown_only_for_commands_that_accept_it() {
    for command in ["schema", "validate", "migrate-ids", "page add", "apply"] {
        let mut args = vec![command.split_whitespace().next().unwrap()];
        if let Some(action) = command.split_whitespace().nth(1) {
            args.push(action);
        }
        args.push("--help");
        let output = insum().args(args).output().unwrap();
        assert!(output.status.success(), "{command} --help failed");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("--schema"),
            "{command}"
        );
    }

    let output = insum()
        .args(["--schema", "schema", "validate", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--schema"));

    for command in ["props", "ls", "tree", "search"] {
        let output = insum().args([command, "--help"]).output().unwrap();
        assert!(output.status.success(), "{command} --help failed");
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("--schema"),
            "{command} help must not advertise --schema"
        );
    }
}

#[cfg(unix)]
#[test]
fn closed_stdout_pipe_exits_with_sigpipe_status_without_panic_output() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..2500 {
        std::fs::write(dir.path().join(format!("entry-{index:04}.note")), b"").unwrap();
    }

    let child = spawn_with_closed_pipe(&["ls", dir.path().to_str().unwrap()], true);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(141));
    assert!(
        output.stderr.is_empty(),
        "closed pipe must not print a panic"
    );
}

#[cfg(unix)]
fn assert_closed_stdout_exits_with_sigpipe(args: &[&str]) {
    let child = spawn_with_closed_pipe(args, true);
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(141),
        "args={:?}, stderr={}",
        args.iter().map(|s| s.len().min(100)).collect::<Vec<_>>(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("panicked"));
}

/// Start the CLI only after the parent has closed one side of its output pipe.
#[cfg(unix)]
fn spawn_with_closed_pipe(args: &[&str], close_stdout: bool) -> std::process::Child {
    let mut child = std::process::Command::new("sh")
        .args(["-c", "IFS= read -r _; exec \"$@\"", "sh"])
        .arg(assert_cmd::cargo::cargo_bin!("insum"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if close_stdout {
        drop(child.stdout.take());
    } else {
        drop(child.stderr.take());
    }
    child.stdin.take().unwrap().write_all(b"\n").unwrap();
    child
}

#[cfg(unix)]
#[test]
fn closed_stdout_pipe_is_handled_for_read_text_and_query_text() {
    let dir = tempfile::tempdir().unwrap();
    let value = "v".repeat(64_000);
    let note = dir.path().join("large.note");
    let doc = json!({
        "type": "noteDoc",
        "content": [
            insum_test_utils::note_property("Status", &[value.as_str()]),
            {"type": "paragraph", "content": [{"type": "text", "text": value}]}
        ]
    });
    insum_test_utils::write_legacy_note(&note, &doc).unwrap();
    let note_arg = note.to_str().unwrap();
    let predicate = format!("property:Status={value}");

    assert_closed_stdout_exits_with_sigpipe(&["read", note_arg, "--format", "compact"]);
    assert_closed_stdout_exits_with_sigpipe(&[
        "query",
        "--where",
        &predicate,
        "--max-bytes",
        "1000000",
        "--format",
        "text",
        note_arg,
    ]);
}

#[cfg(unix)]
#[test]
fn closed_stdout_pipe_is_handled_for_clap_help() {
    assert_closed_stdout_exits_with_sigpipe(&["apply", "--help"]);
}

#[cfg(unix)]
#[test]
fn closed_stderr_pipe_does_not_panic_while_reporting_cli_error() {
    let child = spawn_with_closed_pipe(&["not-a-command"], false);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(141));
}

#[test]
fn no_arguments_print_help_and_exit_zero() {
    let output = insum().output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Usage"));
}

#[test]
fn unknown_command_is_json_usage_error() {
    let output = insum().arg("frobnicate").output().unwrap();
    assert_eq!(output.status.code(), Some(2), "USAGE exits 2");
    assert!(output.stdout.is_empty(), "stdout stays empty on error");
    let stderr = String::from_utf8(output.stderr).unwrap();
    let value: Value = serde_json::from_str(&stderr).expect("stderr is one JSON error object");
    assert_eq!(value["api_version"], 1);
    assert_eq!(value["error"]["code"], "USAGE");
}

#[test]
fn unknown_flag_is_json_usage_error() {
    let output = insum().arg("--definitely-not-a-flag").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let value: Value = serde_json::from_str(&String::from_utf8(output.stderr).unwrap()).unwrap();
    assert_eq!(value["error"]["code"], "USAGE");
}

#[test]
fn named_non_um_file_is_reported_not_silently_dropped() {
    // §3.5: an explicitly named input that is not a .um/.note must not
    // produce a silent valid:true / complete:true (K-01)
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain.txt");
    std::fs::write(&plain, b"not a document").unwrap();

    // validate: the file is an invalid entry, not an empty success
    let output = Command::cargo_bin("insum")
        .unwrap()
        .arg("validate")
        .arg(&plain)
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value["valid"],
        false,
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let file = &value["files"][0];
    // the rendered path is normalized to forward slashes on every OS
    assert_eq!(
        file["path"].as_str().unwrap(),
        plain.display().to_string().replace('\\', "/")
    );
    assert_eq!(file["valid"], false);
    assert!(
        !file["errors"].as_array().unwrap().is_empty(),
        "an error names the unsupported input: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    // search: the skipped entry lowers complete — zero matches with
    // complete:true would be a false absence proof
    let output = Command::cargo_bin("insum")
        .unwrap()
        .arg("search")
        .arg("-F")
        .arg("anything")
        .arg(&plain)
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value["complete"],
        false,
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !value["skipped"].as_array().unwrap().is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}
