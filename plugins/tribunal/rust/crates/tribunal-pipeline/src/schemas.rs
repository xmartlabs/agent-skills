//! The JSON Schemas model answers must satisfy, published under
//! `rust/schemas/`.

use serde_json::Value;

/// What a finding-verifier returns about one earlier finding.
#[must_use]
pub fn prior_verification() -> Value {
    serde_json::from_str(include_str!(
        "../../../schemas/prior-verification.schema.json"
    ))
    .expect("a published schema is valid JSON")
}
