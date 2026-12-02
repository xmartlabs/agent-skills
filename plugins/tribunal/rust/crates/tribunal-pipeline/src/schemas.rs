//! The JSON Schemas model answers must satisfy, published under
//! `rust/schemas/` and checked against the workflow's constants by
//! `tests/diff_schemas.rs`.

use serde_json::Value;

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("a published schema is valid JSON")
}

/// `FINDINGS_SCHEMA`: what a lens returns.
#[must_use]
pub fn findings() -> Value {
    parse(include_str!("../../../schemas/findings.schema.json"))
}

/// What a `--scenario-questions` generator returns: the questions it wants
/// answered, each anchored at a file and, when it can, a line.
#[must_use]
pub fn scenario_questions() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "questions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "file": {"type": "string"},
                        "line": {"type": "number"},
                        "question": {"type": "string"},
                        "pass": {"type": "integer", "minimum": 1, "maximum": 3,
                                 "description": "which of the three passes the question belongs to"}
                    },
                    "required": ["file", "question"]
                }
            }
        },
        "required": ["questions"]
    })
}

/// [`findings`] with the optional `runtimeClaim` a lens fills under
/// `--runtime-confirm`.
#[must_use]
pub fn findings_with_runtime_claim() -> Value {
    with_runtime_claim(findings())
}

/// What the plain lens returns: file, title, severity and description, the
/// line when it knows it, `verifiedBy` for the findings the evidence gate
/// reads, and `isBehaviorChanging`, without which an important finding
/// cannot ask for changes.
#[must_use]
pub fn plain_lens_findings() -> Value {
    serde_json::json!({
        "type": "object",
        "required": ["findings"],
        "properties": {
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["file", "title", "severity", "description"],
                    "properties": {
                        "file": {"type": "string"},
                        "line": {"type": "number"},
                        "title": {"type": "string"},
                        "severity": {"type": "string", "enum": ["critical", "important", "nit"]},
                        "description": {"type": "string"},
                        "verifiedBy": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "file": {"type": "string"},
                                    "line": {"type": "number"},
                                    "quote": {"type": "string"}
                                }
                            }
                        },
                        "isBehaviorChanging": {"type": "boolean"}
                    }
                }
            }
        }
    })
}

/// `--lens-mode units`: [`plain_lens_findings`] with `verifiedBy` required, so
/// a unit always answers it (an empty list for a nit).
#[must_use]
pub fn unit_findings() -> Value {
    let mut s = plain_lens_findings();
    s["properties"]["findings"]["items"]["required"] =
        serde_json::json!(["file", "title", "severity", "description", "verifiedBy"]);
    s
}

/// [`plain_lens_findings`] with `runtimeClaim`, for a plain lens that carries
/// the `--runtime-confirm` paragraph.
#[must_use]
pub fn plain_lens_findings_with_runtime_claim() -> Value {
    with_runtime_claim(plain_lens_findings())
}

fn with_runtime_claim(mut s: Value) -> Value {
    if let Some(props) = s
        .pointer_mut("/properties/findings/items/properties")
        .and_then(Value::as_object_mut)
    {
        props.insert(
            "runtimeClaim".into(),
            serde_json::json!({
                "type": ["object", "null"],
                "properties": {
                    "function": {"type": "string"},
                    "args": {"type": "array"},
                    "expect": {
                        "type": "object",
                        "properties": {
                            "returns": {},
                            "throws": {"type": "boolean"}
                        }
                    }
                },
                "required": ["function", "args", "expect"]
            }),
        );
    }
    s
}

/// `BOT_VETTING_SCHEMA`: what the bot-comment vetting pass returns.
#[must_use]
pub fn bot_vetting() -> Value {
    parse(include_str!("../../../schemas/bot-vetting.schema.json"))
}

/// The thread harvest's answer: `PR_CONTEXT_SCHEMA`'s `inThreadDecisions`
/// and `FETCH_PR_SCHEMA`'s `priorReviewSummaries`, without the relay fields
/// a native fetch has no use for.
#[must_use]
pub fn thread_harvest() -> Value {
    parse(include_str!("../../../schemas/thread-harvest.schema.json"))
}

/// `DEDUP_SCHEMA`: the pre-panel dedup's clusters.
#[must_use]
pub fn dedup() -> Value {
    parse(include_str!("../../../schemas/dedup.schema.json"))
}

/// The `pre-decided-check` dispatch's answer, run when the refutation panel
/// is off.
#[must_use]
pub fn pre_decided() -> Value {
    parse(include_str!("../../../schemas/pre-decided.schema.json"))
}

/// The `verify-prior` dispatch's answer.
#[must_use]
pub fn prior_verification() -> Value {
    parse(include_str!(
        "../../../schemas/prior-verification.schema.json"
    ))
}

/// `REFUTATION_SCHEMA`: one refuter's vote.
#[must_use]
pub fn refutation() -> Value {
    parse(include_str!("../../../schemas/refutation.schema.json"))
}

/// `BATCH_REFUTATION_SCHEMA`: a batched refuter's votes.
#[must_use]
pub fn batch_refutation() -> Value {
    parse(include_str!(
        "../../../schemas/batch-refutation.schema.json"
    ))
}

/// `STRENGTHEN_SCHEMA`: the refine pass's answer.
#[must_use]
pub fn strengthen() -> Value {
    parse(include_str!("../../../schemas/strengthen.schema.json"))
}

/// `ADJUDICATOR_SCHEMA`: the debate judge's ruling.
#[must_use]
pub fn adjudicator() -> Value {
    parse(include_str!("../../../schemas/adjudicator.schema.json"))
}

/// `CRITIC_SCHEMA`: the completeness critic's answer.
#[must_use]
pub fn critic() -> Value {
    parse(include_str!("../../../schemas/critic.schema.json"))
}

/// `PANEL_TIEBREAK_SCHEMA`: the panel-ceiling tie-break's order.
#[must_use]
pub fn panel_tiebreak() -> Value {
    parse(include_str!("../../../schemas/panel-tiebreak.schema.json"))
}

#[cfg(test)]
mod unit_schema_tests {
    #[test]
    fn a_unit_finding_must_carry_verified_by_which_may_be_empty() {
        let s = super::unit_findings();
        let item = &s["properties"]["findings"]["items"];
        assert_eq!(
            item["required"],
            serde_json::json!(["file", "title", "severity", "description", "verifiedBy"])
        );
        assert_eq!(item["properties"]["verifiedBy"]["type"], "array");
        assert!(item["properties"]["verifiedBy"].get("minItems").is_none());
        let mut plain = super::plain_lens_findings();
        plain["properties"]["findings"]["items"]["required"] = item["required"].clone();
        assert_eq!(plain, s, "otherwise the plain lens's schema");
    }
}
