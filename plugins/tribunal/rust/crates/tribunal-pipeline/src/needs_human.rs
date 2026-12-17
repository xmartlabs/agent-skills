//! Whether a person should look at the pull request, from facts the run
//! already has and without a model. It is on when the repository's profile
//! lists `riskPaths`, or when no reviewer read any of the changed files, and
//! it never changes the verdict.
//!
//! Signals:
//! - `nothing-reviewed`: every changed file was left out as generated, built
//!   or binary, so the review read nothing; raised with or without `riskPaths`;
//! - `risk-path-touched`: a changed file matches a `riskPaths` pattern;
//! - `prior-unverified`: on a re-review, an earlier critical or important
//!   finding was neither settled by this run nor verified (the verifier could
//!   not tell, or it was past the verification ceiling).

use regex::{Regex, RegexBuilder};
use serde_json::{json, Value};

/// A compiled `riskPaths` entry.
pub struct RiskPath {
    pub focus: String,
    pub re: Regex,
}

/// The profile's `riskPaths`, compiled case-insensitively. An entry is a
/// pattern string or `{"pattern": ..., "focus": ...}`; one that does not
/// compile is skipped with a log line.
#[must_use]
pub fn risk_paths(profile: Option<&Value>, logs: &mut Vec<String>) -> Vec<RiskPath> {
    let Some(list) = profile.and_then(|p| p.get("riskPaths")) else {
        return Vec::new();
    };
    let Some(items) = list.as_array() else {
        logs.push("Needs a person: riskPaths is not a list; ignored".to_owned());
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let (pattern, focus) = match item {
            Value::String(p) => (p.as_str(), ""),
            Value::Object(_) => (
                item.get("pattern").and_then(Value::as_str).unwrap_or(""),
                item.get("focus").and_then(Value::as_str).unwrap_or(""),
            ),
            _ => ("", ""),
        };
        if pattern.is_empty() {
            logs.push(format!(
                "Needs a person: a riskPaths entry has no pattern: {item}"
            ));
            continue;
        }
        match RegexBuilder::new(pattern).case_insensitive(true).build() {
            Ok(re) => out.push(RiskPath {
                focus: focus.to_owned(),
                re,
            }),
            Err(e) => logs.push(format!(
                "Needs a person: riskPaths pattern {pattern:?} does not compile ({e}); skipped"
            )),
        }
    }
    out
}

fn unverified(item: &Value) -> bool {
    item["status"] == "still-open"
        && (item.pointer("/verification/verdict") == Some(&json!("CANNOT_TELL"))
            || item["note"]
                .as_str()
                .is_some_and(|n| n.starts_with("not checked")))
}

/// `null` when the profile lists no risk paths and something was reviewed,
/// else `{"raised", "reasons": [{"signal", "detail", "files"?}]}`.
#[must_use]
pub fn assess(
    rules: &[RiskPath],
    files: &[String],
    rereview: Option<&Value>,
    nothing_reviewed: bool,
) -> Value {
    if rules.is_empty() && !nothing_reviewed {
        return Value::Null;
    }
    let mut reasons = Vec::new();
    if nothing_reviewed {
        reasons.push(json!({
            "signal": "nothing-reviewed",
            "detail": "no reviewer read this pull request: every changed file looks generated, built or binary",
        }));
    }
    let mut touched: Vec<(String, Vec<&str>)> = Vec::new();
    for f in files {
        if let Some(r) = rules.iter().find(|r| r.re.is_match(f)) {
            match touched.iter_mut().find(|(focus, _)| *focus == r.focus) {
                Some((_, list)) => list.push(f),
                None => touched.push((r.focus.clone(), vec![f])),
            }
        }
    }
    for (focus, list) in &touched {
        let shown: Vec<String> = list.iter().take(3).map(|f| format!("`{f}`")).collect();
        let more = list.len().saturating_sub(3);
        let area = if focus.is_empty() {
            "a risk path".to_owned()
        } else {
            format!("a {focus} path")
        };
        reasons.push(json!({
            "signal": "risk-path-touched",
            "detail": format!(
                "changes {area}: {}{}",
                shown.join(", "),
                if more > 0 { format!(" and {more} more") } else { String::new() }
            ),
            "files": list,
        }));
    }
    let open: usize = rereview
        .and_then(|r| r["items"].as_array())
        .map_or(0, |items| items.iter().filter(|i| unverified(i)).count());
    if open > 0 {
        reasons.push(json!({
            "signal": "prior-unverified",
            "detail": format!("{open} finding(s) of the previous review could not be verified"),
        }));
    }
    json!({"raised": !reasons.is_empty(), "reasons": reasons})
}

/// The alert a person reads under the verdict; empty when nothing is raised.
#[must_use]
pub fn note(nh: &Value) -> String {
    if nh["raised"] != true {
        return String::new();
    }
    let mut out =
        "> [!IMPORTANT]\n> **Needs a person.** This review cannot settle everything on its own:\n"
            .to_owned();
    for r in nh["reasons"].as_array().into_iter().flatten() {
        out.push_str(&format!("> - {}\n", r["detail"].as_str().unwrap_or("")));
    }
    out.push('\n');
    out
}

/// `report` with `note` placed right after the verdict alert.
#[must_use]
pub fn with_note(report: &str, note: &str) -> String {
    if note.is_empty() {
        return report.to_owned();
    }
    let at = report
        .find("> **Verdict")
        .and_then(|i| report[i..].find("\n\n").map(|j| i + j + 2))
        .unwrap_or(report.len());
    format!("{}{note}{}", &report[..at], &report[at..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(v: Value) -> (Vec<RiskPath>, Vec<String>) {
        let mut logs = Vec::new();
        let r = risk_paths(Some(&json!({ "riskPaths": v })), &mut logs);
        (r, logs)
    }

    #[test]
    fn nothing_reviewed_raises_without_risk_paths() {
        let nh = assess(
            &[],
            &["infra/stacks/prod/generated/aws/database.tf".to_owned()],
            None,
            true,
        );
        assert_eq!(nh["raised"], true);
        assert_eq!(nh["reasons"][0]["signal"], "nothing-reviewed");
        assert!(note(&nh).contains("no reviewer read this pull request"));
        let mut logs = Vec::new();
        let r = risk_paths(Some(&json!({"riskPaths": ["^infra/"]})), &mut logs);
        let both = assess(
            &r,
            &["infra/stacks/prod/generated/aws/database.tf".to_owned()],
            None,
            true,
        );
        let signals: Vec<&str> = both["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["signal"].as_str())
            .collect();
        assert_eq!(signals, ["nothing-reviewed", "risk-path-touched"]);
    }

    #[test]
    fn off_without_risk_paths() {
        let mut logs = Vec::new();
        assert!(risk_paths(Some(&json!({"projectRules": "x.md"})), &mut logs).is_empty());
        assert!(risk_paths(None, &mut logs).is_empty());
        assert_eq!(
            assess(&[], &["src/auth.ts".into()], None, false),
            Value::Null
        );
        assert!(logs.is_empty());
    }

    #[test]
    fn a_touched_risk_path_raises_it_by_focus() {
        let (r, logs) = rules(json!([
            {"focus": "security", "pattern": "auth|jwt"},
            {"focus": "dataContract", "pattern": "(^|/)billing/"},
            "^prisma/migrations/"
        ]));
        assert!(logs.is_empty());
        let files: Vec<String> = [
            "src/Auth/login.ts",
            "src/billing/fees.ts",
            "README.md",
            "prisma/migrations/1/m.sql",
        ]
        .map(String::from)
        .to_vec();
        let nh = assess(&r, &files, None, false);
        assert_eq!(nh["raised"], true);
        let details: Vec<&str> = nh["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["detail"].as_str().unwrap())
            .collect();
        assert_eq!(
            details,
            [
                "changes a security path: `src/Auth/login.ts`",
                "changes a dataContract path: `src/billing/fees.ts`",
                "changes a risk path: `prisma/migrations/1/m.sql`",
            ]
        );
        let calm = assess(&r, &["README.md".to_owned()], None, false);
        assert_eq!(calm, json!({"raised": false, "reasons": []}));
    }

    #[test]
    fn a_bad_pattern_is_skipped_with_a_log_line() {
        let (r, logs) = rules(json!(["(unclosed", {"focus": "x"}, "auth"]));
        assert_eq!(r.len(), 1);
        assert_eq!(logs.len(), 2);
        assert!(logs[0].contains("does not compile"));
    }

    #[test]
    fn many_files_are_summarised() {
        let (r, _) = rules(json!(["auth"]));
        let files: Vec<String> = (0..5).map(|i| format!("auth/{i}.ts")).collect();
        let nh = assess(&r, &files, None, false);
        assert_eq!(
            nh["reasons"][0]["detail"],
            "changes a risk path: `auth/0.ts`, `auth/1.ts`, `auth/2.ts` and 2 more"
        );
        assert_eq!(nh["reasons"][0]["files"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn unverified_prior_findings_raise_it() {
        let (r, _) = rules(json!(["nothing-matches"]));
        let rr = json!({"items": [
            {"status": "still-open", "verification": {"verdict": "CANNOT_TELL"}},
            {"status": "still-open", "note": "not checked: this run verifies at most 20 prior findings"},
            {"status": "still-open", "note": "raised again by this run"},
            {"status": "fixed", "verification": {"verdict": "FIXED"}}
        ]});
        let nh = assess(&r, &[], Some(&rr), false);
        assert_eq!(nh["raised"], true);
        assert_eq!(
            nh["reasons"][0],
            json!({"signal": "prior-unverified", "detail": "2 finding(s) of the previous review could not be verified"})
        );
    }

    #[test]
    fn the_note_sits_under_the_verdict() {
        let report = "## Review: PR #7, t\n\n> [!WARNING]\n> **Verdict: nothing blocks.** 0 critical.\n\n**Should fix**\n";
        let nh = json!({"raised": true, "reasons": [{"signal": "risk-path-touched", "detail": "changes a risk path: `a`"}]});
        let out = with_note(report, &note(&nh));
        assert_eq!(
            out,
            "## Review: PR #7, t\n\n> [!WARNING]\n> **Verdict: nothing blocks.** 0 critical.\n\n> [!IMPORTANT]\n> **Needs a person.** This review cannot settle everything on its own:\n> - changes a risk path: `a`\n\n**Should fix**\n"
        );
        assert_eq!(
            with_note(report, &note(&json!({"raised": false, "reasons": []}))),
            report
        );
    }
}
