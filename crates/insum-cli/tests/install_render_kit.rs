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

#[test]
fn invalid_versions_are_usage_errors_before_node_starts() {
    let dir = tempfile::tempdir().unwrap();
    for version in ["latest", "1.02.3", "1.2", "1.2.3-beta", ""] {
        let output = Command::new(env!("CARGO_BIN_EXE_insum"))
            .args(["install", "render-kit", version])
            .env("PATH", "")
            .env("INSUM_RENDER_KIT_DIR", dir.path().join("kit"))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{version:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("exact release version"));
        assert!(!dir.path().join("kit").exists());
    }
}

#[test]
fn export_tries_adjacent_renderer_when_home_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir
        .path()
        .join(if cfg!(windows) { "insum.exe" } else { "insum" });
    fs::copy(env!("CARGO_BIN_EXE_insum"), &exe).unwrap();
    fs::create_dir(dir.path().join("renderer")).unwrap();
    fs::write(
        dir.path().join("renderer/MANIFEST.json"),
        b"invalid manifest",
    )
    .unwrap();
    let output = Command::new(exe)
        .args(["export", "html"])
        .arg(dir.path().join("test.um"))
        .arg(dir.path().join("site"))
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("INSUM_RENDER_KIT_DIR")
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("invalid renderer manifest"), "{error}");
}
