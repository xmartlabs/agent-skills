//! The report and verdict of a plain review, built from the findings alone:
//! no model reads or reorders them. Critical and important findings are listed
//! in full; nits are folded, with their count in the summary line.

use serde_json::Value;

pub const APPROVE: &str = "APPROVE";
pub const REQUEST_CHANGES: &str = "REQUEST_CHANGES";

fn severity(f: &Value) -> &str {
    match f.get("severity").and_then(Value::as_str) {
        Some("critical") => "critical",
        Some("important") => "important",
        _ => "nit",
    }
}

fn rank(f: &Value) -> u8 {
    match severity(f) {
        "critical" => 0,
        "important" => 1,
        _ => 2,
    }
}

/// `REQUEST_CHANGES` when any finding is critical or important.
#[must_use]
pub fn verdict(findings: &[Value]) -> &'static str {
    if findings.iter().any(|f| rank(f) < 2) {
        REQUEST_CHANGES
    } else {
        APPROVE
    }
}

fn place(f: &Value) -> String {
    let file = f.get("file").and_then(Value::as_str).unwrap_or("?");
    match f.get("line").and_then(Value::as_f64) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(l) if l >= 1.0 => format!("`{file}:{}`", l as u64),
        _ => format!("`{file}`"),
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn item(f: &Value) -> String {
    let title = one_line(f.get("title").and_then(Value::as_str).unwrap_or(""));
    let desc = f
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    format!(
        "- **{title}** ({}), {}\n\n  {}\n",
        severity(f),
        place(f),
        desc.replace('\n', "\n  ")
    )
}

/// The markdown report. `findings` keep their order inside each severity.
#[must_use]
pub fn render(pr: &str, title: &str, findings: &[Value]) -> String {
    let mut sorted: Vec<&Value> = findings.iter().collect();
    sorted.sort_by_key(|f| rank(f));
    let (top, nits): (Vec<&Value>, Vec<&Value>) = sorted.into_iter().partition(|f| rank(f) < 2);
    let critical = top.iter().filter(|f| rank(f) == 0).count();
    let mut out = format!("## Review: PR #{pr}, {}\n\n", one_line(title));
    let v = verdict(findings);
    out.push_str(&format!(
        "**Verdict: {}.** {critical} critical, {} important, {} nit.\n\n",
        if v == REQUEST_CHANGES {
            "request changes"
        } else {
            "approve"
        },
        top.len() - critical,
        nits.len()
    ));
    if top.is_empty() {
        out.push_str("No critical or important findings.\n\n");
    } else {
        for f in &top {
            out.push_str(&item(f));
            out.push('\n');
        }
    }
    if !nits.is_empty() {
        out.push_str(&format!(
            "<details>\n<summary>{} nit(s)</summary>\n\n",
            nits.len()
        ));
        for f in &nits {
            out.push_str(&item(f));
            out.push('\n');
        }
        out.push_str("</details>\n");
    }
    out
}

/// The metadata footer every posted review ends with.
#[must_use]
pub fn footer(run: &Value) -> String {
    let head = run.get("headSha").and_then(Value::as_str).unwrap_or("");
    let short: String = head.chars().take(8).collect();
    let parts = run
        .get("parts")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let cost = run.get("costUsd").and_then(Value::as_f64).unwrap_or(0.0);
    let version = run
        .get("engineVersion")
        .and_then(Value::as_str)
        .unwrap_or("?");
    format!(
        "---\n<sub>tribunal {version}, plain review of `{short}`: {parts} reviewer(s), US${cost:.2}. Findings are a model's reading of the code; check them before acting.</sub>\n"
    )
}

/// The `post-review` flag for a verdict. A clean review is posted as a
/// comment, never as an approval.
#[must_use]
pub fn post_flag(verdict: &str) -> &'static str {
    if verdict == REQUEST_CHANGES {
        "--request-changes"
    } else {
        "--comment"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn f(sev: &str, title: &str) -> Value {
        json!({"file": "src/a.ts", "line": 12, "title": title, "severity": sev, "description": "what happens"})
    }

    #[test]
    fn verdict_follows_the_top_severity() {
        assert_eq!(verdict(&[f("nit", "a")]), APPROVE);
        assert_eq!(verdict(&[]), APPROVE);
        assert_eq!(
            verdict(&[f("nit", "a"), f("important", "b")]),
            REQUEST_CHANGES
        );
        assert_eq!(verdict(&[f("critical", "c")]), REQUEST_CHANGES);
    }

    #[test]
    fn report_lists_top_findings_first_and_folds_nits() {
        let r = render(
            "7",
            "Fix it",
            &[
                f("nit", "small"),
                f("important", "big"),
                f("critical", "worst"),
            ],
        );
        assert!(r.contains("**Verdict: request changes.** 1 critical, 1 important, 1 nit."));
        let worst = r.find("worst").unwrap();
        let big = r.find("big").unwrap();
        let details = r.find("<details>").unwrap();
        let small = r.find("small").unwrap();
        assert!(worst < big && big < details && details < small);
        assert!(r.contains("`src/a.ts:12`"));
    }

    #[test]
    fn footer_names_the_commit_and_cost() {
        let run = json!({"headSha": "0123456789abcdef", "parts": [["a"], ["b"]], "costUsd": 1.234, "engineVersion": "116.0.0 (rust-x)"});
        let f = footer(&run);
        assert!(f.contains(
            "tribunal 116.0.0 (rust-x), plain review of `01234567`: 2 reviewer(s), US$1.23."
        ));
        assert_eq!(post_flag(REQUEST_CHANGES), "--request-changes");
        assert_eq!(post_flag(APPROVE), "--comment");
    }

    #[test]
    fn an_unknown_severity_is_a_nit() {
        let r = render("7", "t", &[f("blocker", "odd")]);
        assert!(r.contains("**Verdict: approve.** 0 critical, 0 important, 1 nit."));
    }
}
