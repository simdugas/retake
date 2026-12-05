//! The JSON Schemas under `schema/` (ADR 0012), embedded in the binary.
//!
//! `retake check` validates every line of a take against the schema of its format
//! (item 1); the test suite validates every take, `retake.toml` and `--json` output it
//! produces against them (item 2). The schemas are self-contained: no `$ref` leaves the
//! file, so nothing is fetched.

use jsonschema::Validator;
use serde_json::Value;
use std::sync::OnceLock;

/// `schema/take-v1.schema.json`: one record of a format-1 take.
pub const TAKE_V1: &str = include_str!("../schema/take-v1.schema.json");
/// `schema/retake-toml.schema.json`: `retake.toml`.
pub const RETAKE_TOML: &str = include_str!("../schema/retake-toml.schema.json");
/// `schema/check-v1.schema.json`: `retake check --json`.
pub const CHECK_V1: &str = include_str!("../schema/check-v1.schema.json");
/// `schema/ls-v1.schema.json`: `retake ls --json`.
pub const LS_V1: &str = include_str!("../schema/ls-v1.schema.json");

fn compile(text: &str) -> Validator {
    let schema: Value = serde_json::from_str(text).expect("embedded schema is JSON");
    jsonschema::draft202012::new(&schema).expect("embedded schema compiles")
}

/// The validator for one record of a take in `format`, if Retake has its schema.
pub fn take_record(format: u32) -> Option<&'static Validator> {
    static V1: OnceLock<Validator> = OnceLock::new();
    match format {
        1 => Some(V1.get_or_init(|| compile(TAKE_V1))),
        _ => None,
    }
}

/// The validator for `retake.toml` (as JSON).
pub fn retake_toml() -> &'static Validator {
    static V: OnceLock<Validator> = OnceLock::new();
    V.get_or_init(|| compile(RETAKE_TOML))
}

/// In debug builds, which is what the test suite runs (ADR 0012 item 2): refuses to
/// write `value` (described by `what`) when it violates `validator`, so drift between the
/// code and the schemas fails the tests. Release builds skip the check.
pub fn debug_check(
    validator: &Validator,
    what: &str,
    value: &impl serde::Serialize,
) -> anyhow::Result<()> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    let value = serde_json::to_value(value)?;
    let found = violations(validator, &value);
    anyhow::ensure!(
        found.is_empty(),
        "{what} does not match its JSON Schema (a Retake bug): {}; {value}",
        found.join("; ")
    );
    Ok(())
}

/// The validator for `retake check --json` output, version 1.
pub fn check_v1() -> &'static Validator {
    static V: OnceLock<Validator> = OnceLock::new();
    V.get_or_init(|| compile(CHECK_V1))
}

/// The validator for `retake ls --json` output, version 1.
pub fn ls_v1() -> &'static Validator {
    static V: OnceLock<Validator> = OnceLock::new();
    V.get_or_init(|| compile(LS_V1))
}

/// Every schema violation of `value`, as `<instance path>: <message>` (the path is empty
/// for the root). Empty when it is valid.
pub fn violations(validator: &Validator, value: &Value) -> Vec<String> {
    validator
        .iter_errors(value)
        .map(|e| {
            let at = e.instance_path().to_string();
            if at.is_empty() {
                e.to_string()
            } else {
                format!("{at}: {e}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn take_schema_accepts_known_records_with_extra_fields_and_refuses_unknown_types() {
        let v = take_record(1).unwrap();
        let ok = json!({"type": "header", "format": 1, "test_id": "_main",
            "recorded_at": "2026-12-04T10:00:00.000Z", "something_new": true});
        assert_eq!(violations(v, &ok), Vec::<String>::new());
        assert!(!violations(v, &json!({"type": "resource"})).is_empty());
        assert!(!violations(v, &json!({"type": "header", "format": 2})).is_empty());
        let two_bodies = json!({"type": "response", "exchange": 0, "status": 200,
            "headers": [], "body": {}, "body_text": "x"});
        assert!(!violations(v, &two_bodies).is_empty());
        let streamed_with_body = json!({"type": "response", "exchange": 0, "status": 200,
            "headers": [], "stream": true, "body": {}});
        assert!(!violations(v, &streamed_with_body).is_empty());
        assert!(take_record(2).is_none());
    }

    #[test]
    fn toml_schema_rejects_unknown_keys() {
        let v = retake_toml();
        assert!(violations(v, &json!({"redact": {"builtins": false}})).is_empty());
        assert!(!violations(v, &json!({"version": 1})).is_empty());
    }
}
