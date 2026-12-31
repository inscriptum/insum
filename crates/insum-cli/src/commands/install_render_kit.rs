//! Installation and discovery of separately distributed renderer kits.
use insum_core::{ErrorCode, UmError};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

const INSTALLER: &str = include_str!("install-render-kit.cjs");
const KIT_PIN: &str = include_str!("render-kit-pin.json");

fn optional_kit_root() -> Result<Option<PathBuf>, UmError> {
    if let Some(dir) = std::env::var_os("INSUM_RENDER_KIT_DIR") {
        if dir.is_empty() {
            return Err(UmError::usage("INSUM_RENDER_KIT_DIR must not be empty"));
        }
        return Ok(Some(PathBuf::from(dir)));
    }
    let home = if cfg!(windows) {
        std::env::var_os("USERPROFILE")
    } else {
        std::env::var_os("HOME")
    };
    Ok(home
        .filter(|s| !s.is_empty())
        .map(|p| PathBuf::from(p).join(".insum").join("render-kit")))
}

pub fn kit_root() -> Result<PathBuf, UmError> {
    optional_kit_root()?
        .ok_or_else(|| UmError::new(ErrorCode::IoError, "cannot locate the user home directory"))
}

pub fn locate(executable_dir: &Path) -> Result<PathBuf, UmError> {
    let Some(root) = optional_kit_root()? else {
        return Ok(executable_dir.join("renderer"));
    };
    match std::fs::read_to_string(root.join("current")) {
        Ok(pointer) => {
            let id = pointer.trim();
            if !id.starts_with("kit-")
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.')
            {
                return Err(UmError::new(
                    ErrorCode::SchemaArtifactInvalid,
                    "invalid renderer kit pointer",
                ));
            }
            Ok(root.join(id))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(executable_dir.join("renderer")),
        Err(e) => Err(UmError::new(
            ErrorCode::IoError,
            format!("cannot read renderer kit pointer: {e}"),
        )),
    }
}

pub fn run(version: Option<&str>) -> Result<Value, UmError> {
    if let Some(version) = version {
        let parts: Vec<_> = version.split('.').collect();
        if parts.len() != 3
            || parts.iter().any(|part| {
                part.is_empty()
                    || (part.len() > 1 && part.starts_with('0'))
                    || !part.bytes().all(|b| b.is_ascii_digit())
            })
        {
            return Err(UmError::usage(
                "Expected an exact release version in MAJOR.MINOR.PATCH format",
            ));
        }
    }
    let root = kit_root()?;
    let result = Command::new("node")
        .arg("-e")
        .arg(INSTALLER)
        .arg("--")
        .arg("--insum-install-render-kit")
        .arg(version.unwrap_or(""))
        .arg(root)
        .arg(KIT_PIN)
        .output()
        .map_err(|e| {
            UmError::new(
                ErrorCode::IoError,
                format!("cannot start Node.js: {e}. Install a supported Node.js version first."),
            )
        })?;
    if !result.status.success() {
        return Err(UmError::new(
            ErrorCode::IoError,
            format!(
                "render kit installation failed: {}",
                String::from_utf8_lossy(&result.stderr).trim()
            ),
        ));
    }
    serde_json::from_slice(&result.stdout).map_err(|e| {
        UmError::new(
            ErrorCode::Internal,
            format!("invalid installer response: {e}"),
        )
    })
}
