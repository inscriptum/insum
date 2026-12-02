//! Input plumbing for `insum page add`.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use insum_core::{ErrorCode, Limits, UmError};
use serde_json::Value;

pub fn add(
    file: &Path,
    input: &Path,
    schema: Option<&Path>,
    dry_run: bool,
    limits: &Limits,
) -> Result<Value, UmError> {
    if !file
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("um"))
    {
        return Err(UmError::usage(
            "page add requires an existing .um container",
        ));
    }
    let byte_limit = limits.max_entry_bytes as u64 + 1;
    let mut bytes = Vec::new();
    let read_result = if input == Path::new("-") {
        io::stdin().lock().take(byte_limit).read_to_end(&mut bytes)
    } else {
        let input_file = File::open(input).map_err(|err| {
            let code = match err.kind() {
                io::ErrorKind::NotFound => ErrorCode::PathNotFound,
                _ => ErrorCode::IoError,
            };
            UmError::new(
                code,
                format!("cannot open page input {}: {err}", input.display()),
            )
        })?;
        input_file.take(byte_limit).read_to_end(&mut bytes)
    };
    read_result.map_err(|err| {
        UmError::new(
            ErrorCode::IoError,
            format!("cannot read page input {}: {err}", input.display()),
        )
    })?;
    insum_core::page::add_um(file, &bytes, schema, dry_run, limits)
}
