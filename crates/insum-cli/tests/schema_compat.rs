//! Pinned compatibility audit: plugin generated schema, plugin runtime
//! snapshot, and the bundled fallback must agree on every schema field.

use serde_json::Value;

const GENERATED: &str = include_str!("../../../schema-tests/fixtures/plugin-generated-0.19.0.json");
const RUNTIME: &str = include_str!("../../../schema-tests/fixtures/plugin-runtime-0.18.0.json");
const BUNDLED: &str = include_str!("../../../schema/inscriptum-schema.json");

fn artifact(raw: &str, expected_plugin_version: &str) -> Value {
    let value: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(value["schema_id"], "inscriptum");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["plugin_version"], expected_plugin_version);
    assert_eq!(value["validation_capability"], "partial");
    assert_eq!(
        value["schema_hash"],
        "sha256:05ee561d1c02d6441863ba1e9bdcd42e456a6f963f7871aee3b1b72b08dbee96"
    );
    assert_eq!(value["nodes"].as_object().unwrap().len(), 26);
    assert_eq!(value["marks"].as_object().unwrap().len(), 10);
    let parsed = insum_core::schema::SchemaArtifact::parse(value.clone()).unwrap();
    assert!(parsed.verify_hash(), "pinned artifact hash must verify");
    value
}

fn schema_fields(mut value: Value) -> Value {
    value.as_object_mut().unwrap().remove("plugin_version");
    value
}

fn verify_candidate(raw: &str) -> Result<(), String> {
    let candidate: Value =
        serde_json::from_str(raw).map_err(|err| format!("invalid JSON: {err}"))?;
    let parsed = insum_core::schema::SchemaArtifact::parse(candidate.clone())
        .map_err(|err| format!("invalid schema artifact: {err}"))?;
    if !parsed.verify_hash() {
        return Err("candidate schema_hash does not verify".to_owned());
    }
    let runtime = artifact(RUNTIME, "0.18.0");
    let bundled = artifact(BUNDLED, "0.14.1");
    let comparable = schema_fields(candidate);
    if comparable != schema_fields(runtime) {
        return Err("candidate differs semantically from the pinned runtime artifact".to_owned());
    }
    if comparable != schema_fields(bundled) {
        return Err("candidate differs semantically from the bundled fallback".to_owned());
    }
    Ok(())
}

#[test]
fn generated_runtime_and_bundled_schema_fields_match() {
    // Provenance: generated fixture was emitted by current plugin HEAD
    // (0.19.0); runtime fixture was copied from the plugin workspace's
    // generated schema.json (0.18.0); bundled is the CLI's 0.14.1 snapshot.
    let generated = artifact(GENERATED, "0.19.0");
    let runtime = artifact(RUNTIME, "0.18.0");
    let bundled = artifact(BUNDLED, "0.14.1");
    let generated = schema_fields(generated);
    assert_eq!(
        generated,
        schema_fields(runtime),
        "runtime schema drifted from the pinned generator output"
    );
    assert_eq!(
        generated,
        schema_fields(bundled),
        "bundled fallback drifted from generated runtime schema"
    );
}

#[test]
fn explicit_candidate_is_hash_checked_and_compared_when_provided() {
    let Some(path) = std::env::var_os("INSUM_SCHEMA_CANDIDATE") else {
        return;
    };
    let raw =
        std::fs::read_to_string(path).expect("INSUM_SCHEMA_CANDIDATE must point to an artifact");
    verify_candidate(&raw).unwrap_or_else(|err| panic!("schema candidate rejected: {err}"));
}

#[test]
fn candidate_rejects_semantic_drift_but_allows_plugin_version_change() {
    let mut candidate: Value = serde_json::from_str(GENERATED).unwrap();
    candidate["plugin_version"] = serde_json::json!("9.9.9");
    assert!(verify_candidate(&candidate.to_string()).is_ok());

    candidate["nodes"]["paragraph"]["attrs"]["candidate_drift"] =
        serde_json::json!({"default": ""});
    assert!(
        verify_candidate(&candidate.to_string())
            .unwrap_err()
            .contains("schema_hash")
    );
    candidate["schema_hash"] = serde_json::json!(insum_core::schema::compute_hash(&candidate));
    assert!(
        verify_candidate(&candidate.to_string())
            .unwrap_err()
            .contains("differs semantically"),
        "a re-hashed semantic change must fail the drift check"
    );
}
