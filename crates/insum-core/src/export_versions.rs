//! Compare page storage versions with the trusted renderer kit's manifest.
//!
//! This does not migrate documents: the plugin's storage migrations are the
//! authority for that operation and must be provided by the renderer kit.

use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub enum PageVersion {
    Current,
    Older { version: u64, supported: u64 },
    Newer { version: u64, supported: u64 },
    Incomparable,
}

/// Missing, malformed, or unknown metadata cannot establish an ordering.
pub fn compare(descriptor: &Value, supported_versions: &Value) -> PageVersion {
    let Some(family) = descriptor.get("schema").and_then(Value::as_str) else {
        return PageVersion::Incomparable;
    };
    let Some(version) = descriptor.get("schemaVersion").and_then(Value::as_u64) else {
        return PageVersion::Incomparable;
    };
    let Some(supported) = supported_versions.get(family).and_then(Value::as_u64) else {
        return PageVersion::Incomparable;
    };
    match version.cmp(&supported) {
        std::cmp::Ordering::Less => PageVersion::Older { version, supported },
        std::cmp::Ordering::Equal => PageVersion::Current,
        std::cmp::Ordering::Greater => PageVersion::Newer { version, supported },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compares_each_supported_family_and_preserves_unknown_metadata() {
        let supported = json!({"title": 4, "plain": 3});
        for (family, current) in [("title", 4), ("plain", 3)] {
            assert_eq!(
                compare(
                    &json!({"schema":family,"schemaVersion":current}),
                    &supported
                ),
                PageVersion::Current
            );
            assert_eq!(
                compare(
                    &json!({"schema":family,"schemaVersion":current-1}),
                    &supported
                ),
                PageVersion::Older {
                    version: current - 1,
                    supported: current
                }
            );
            assert_eq!(
                compare(
                    &json!({"schema":family,"schemaVersion":current+1}),
                    &supported
                ),
                PageVersion::Newer {
                    version: current + 1,
                    supported: current
                }
            );
        }
        for page in [
            json!({}),
            json!({"schema":"future","schemaVersion":42}),
            json!({"schema":"title","schemaVersion":"4"}),
            json!({"schema":"title","schemaVersion":-1}),
        ] {
            assert_eq!(compare(&page, &supported), PageVersion::Incomparable);
        }
    }
}
