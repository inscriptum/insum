use std::{fs, process::Command};

#[test]
fn install_reports_missing_node_without_creating_a_kit() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().join("kit");
    let output = Command::new(env!("CARGO_BIN_EXE_insum"))
        .args(["install", "render-kit"])
        .env("PATH", "")
        .env("INSUM_RENDER_KIT_DIR", &root)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Node.js"));
    assert!(!root.exists());
}

#[test]
fn absent_kit_reports_install_command() {
    let dir = tempfile::TempDir::new().unwrap();
    let exe = dir
        .path()
        .join(if cfg!(windows) { "insum.exe" } else { "insum" });
    fs::copy(env!("CARGO_BIN_EXE_insum"), &exe).unwrap();
    let input = dir.path().join("test.um");
    fs::write(&input, b"not used").unwrap();
    let output = Command::new(exe)
        .args(["export", "html"])
        .arg(input)
        .arg(dir.path().join("site"))
        .env("INSUM_RENDER_KIT_DIR", dir.path().join("empty"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("insum install render-kit"));
}
