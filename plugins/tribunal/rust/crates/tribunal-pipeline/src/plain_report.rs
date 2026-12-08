//! The report and verdict of a plain review, built from the findings alone:
//! no model reads or reorders them. Critical and important findings are listed
//! in full; nits are folded, with their count in the summary line. A finding
//! about code the pull request did not change (`preExistingCode`) never
//! blocks and is folded in a section of its own.

use serde_json::Value;

pub const COMMENT: &str = "COMMENT";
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

/// Whether the finding is about code the pull request did not change.
#[must_use]
pub fn is_pre_existing(f: &Value) -> bool {
    f.get(crate::pre_existing::PRE_EXISTING_CODE)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn prior_items(rereview: Option<&Value>) -> Vec<Value> {
    rereview
        .and_then(|r| r.get("items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn since_last(rereview: &Value) -> String {
    let items = prior_items(Some(rereview));
    let sha: String = rereview["priorSha"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(8)
        .collect();
    let pick = |st: &str| {
        items
            .iter()
            .filter(|i| i["status"] == st)
            .collect::<Vec<_>>()
    };
    let (fixed, open, moot) = (pick("fixed"), pick("still-open"), pick("moot"));
    let mut out = format!(
        "### Since the last review (`{sha}`)\n\n{} fixed, {} still open, {} no longer in the pull request.\n\n",
        fixed.len(),
        open.len(),
        moot.len()
    );
    for (head, list) in [("Fixed", &fixed), ("Still open", &open)] {
        if list.is_empty() {
            continue;
        }
        out.push_str(&format!("**{head}**\n\n"));
        for i in list.iter() {
            let title = one_line(i["title"].as_str().unwrap_or(""));
            let mut line = format!("- {title} ({}), {}", severity(i), place(i));
            if let Some(q) = i
                .pointer("/verification/quote")
                .and_then(Value::as_str)
                .filter(|q| !q.is_empty())
            {
                line.push_str(&format!(": `{}`", one_line(q).replace('`', "'")));
            } else if let Some(n) = i["note"].as_str() {
                line.push_str(&format!(": {}", one_line(n)));
            }
            out.push_str(&line);
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

/// `REQUEST_CHANGES` when any finding on changed code is critical or
/// important, or a prior one is still open, else
/// `COMMENT`: a review never approves on its own.
#[must_use]
pub fn verdict(findings: &[Value], rereview: Option<&Value>) -> &'static str {
    if findings.iter().any(|f| rank(f) < 2 && !is_pre_existing(f))
        || prior_items(rereview)
            .iter()
            .any(crate::plain_rereview::still_blocks)
    {
        REQUEST_CHANGES
    } else {
        COMMENT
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
pub fn render(pr: &str, title: &str, findings: &[Value], rereview: Option<&Value>) -> String {
    let mut sorted: Vec<&Value> = findings.iter().collect();
    sorted.sort_by_key(|f| rank(f));
    let (old, sorted): (Vec<&Value>, Vec<&Value>) =
        sorted.into_iter().partition(|f| is_pre_existing(f));
    let (top, nits): (Vec<&Value>, Vec<&Value>) = sorted.into_iter().partition(|f| rank(f) < 2);
    let critical = top.iter().filter(|f| rank(f) == 0).count();
    let mut out = format!("## Review: PR #{pr}, {}\n\n", one_line(title));
    let v = verdict(findings, rereview);
    out.push_str(&format!(
        "**Verdict: {}.** {critical} critical, {} important, {} nit{}.\n\n",
        if v == REQUEST_CHANGES {
            "request changes"
        } else {
            "nothing blocks"
        },
        top.len() - critical,
        nits.len(),
        if old.is_empty() {
            String::new()
        } else {
            format!(
                "; {} on code this pull request did not change, which does not block",
                old.len()
            )
        }
    ));
    if let Some(r) = rereview {
        out.push_str(&since_last(r));
        out.push_str("### This run\n\n");
    }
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
    if !old.is_empty() {
        out.push_str(&format!(
            "\n<details>\n<summary>{} finding(s) on code this pull request did not change</summary>\n\nThe quoted lines are all older than this pull request and it does not newly call them. They do not block; consider a separate ticket.\n\n",
            old.len()
        ));
        for f in &old {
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
    let mut carried: Vec<Value> = run["findings"].as_array().cloned().unwrap_or_default();
    carried.extend(
        prior_items(run.get("rereview"))
            .into_iter()
            .filter(crate::plain_rereview::still_blocks),
    );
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
        "---\n<sub>tribunal {version}, plain review of `{short}`: {parts} reviewer(s), US${cost:.2}. Findings are a model's reading of the code; check them before acting.</sub>\n{}",
        crate::plain_rereview::marker(head, &carried)
    )
}

/// The `post-review` flag for a verdict.
#[must_use]
pub fn post_flag(verdict: &str) -> &'static str {
    if verdict == REQUEST_CHANGES {
        "--request-changes"
    } else {
        "--comment"
    }
}

/// The ledger row of a plain run: counts and cost, no finding text.
#[must_use]
pub fn metrics_row(run: &Value, posted: bool, at: &str) -> Value {
    let findings = run["findings"].as_array().cloned().unwrap_or_default();
    let count = |sev: &str| {
        findings
            .iter()
            .filter(|f| severity(f) == sev && !is_pre_existing(f))
            .count()
    };
    let flagged = |field: &str| {
        findings
            .iter()
            .filter(|f| f.get(field).and_then(Value::as_bool) == Some(true))
            .count()
    };
    let items = prior_items(run.get("rereview"));
    let status = |st: &str| items.iter().filter(|i| i["status"] == st).count();
    serde_json::json!({
        "at": at,
        "engine": run["engine"],
        "engineVersion": run["engineVersion"],
        "repo": run["repo"],
        "pr": run["pr"],
        "headSha": run["headSha"],
        "model": run["model"],
        "verdict": run["verdict"],
        "posted": posted,
        "parts": run["parts"].as_array().map_or(0, Vec::len),
        "changedLines": run["changedLines"],
        "findings": {"critical": count("critical"), "important": count("important"), "nit": count("nit")},
        "preExisting": flagged(crate::pre_existing::PRE_EXISTING_CODE),
        "newlyCalled": flagged(crate::pre_existing::NEWLY_CALLED_CODE),
        "rereview": run.get("rereview").filter(|r| !r.is_null()).map(|r| serde_json::json!({
            "priorSha": r["priorSha"], "fixed": status("fixed"), "stillOpen": status("still-open"),
            "moot": status("moot"), "verified": r["dispatches"].as_array().map_or(0, Vec::len),
        })),
        "failedParts": run["failedParts"].as_array().map_or(0, Vec::len),
        "costUsd": run["costUsd"],
    })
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
        assert_eq!(verdict(&[f("nit", "a")], None), COMMENT);
        assert_eq!(verdict(&[], None), COMMENT);
        assert_eq!(
            verdict(&[f("nit", "a"), f("important", "b")], None),
            REQUEST_CHANGES
        );
        assert_eq!(verdict(&[f("critical", "c")], None), REQUEST_CHANGES);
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
            None,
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
        assert_eq!(post_flag(COMMENT), "--comment");
    }

    #[test]
    fn a_prior_still_open_blocks_and_is_listed() {
        let mut fixed = f("important", "gone bug");
        fixed["status"] = json!("fixed");
        fixed["verification"] = json!({"verdict": "FIXED", "quote": "await save(x);"});
        let mut open = f("critical", "still bug");
        open["status"] = json!("still-open");
        open["note"] = json!("file unchanged since that review");
        let rr = json!({"priorSha": "0123456789", "items": [fixed, open]});
        assert_eq!(verdict(&[f("nit", "n")], Some(&rr)), REQUEST_CHANGES);
        let r = render("7", "t", &[f("nit", "n")], Some(&rr));
        assert!(r.contains("### Since the last review (`01234567`)"));
        assert!(r.contains("1 fixed, 1 still open, 0 no longer in the pull request."));
        assert!(r.contains("- gone bug (important), `src/a.ts:12`: `await save(x);`"));
        assert!(
            r.contains("- still bug (critical), `src/a.ts:12`: file unchanged since that review")
        );
        let mut again = f("critical", "still bug");
        again["status"] = json!("still-open");
        again["note"] = json!("raised again by this run");
        let rr2 = json!({"priorSha": "0", "items": [again]});
        assert_eq!(verdict(&[], Some(&rr2)), COMMENT);
        let run = json!({"headSha": "h", "findings": [], "rereview": rr});
        let p = crate::plain_rereview::parse_marker(&footer(&run)).unwrap();
        assert_eq!(p.findings.len(), 1);
        assert_eq!(p.findings[0]["title"], "still bug");
    }

    #[test]
    fn the_metrics_row_counts_without_text() {
        let run = json!({"engine": "plain-parts", "pr": "7", "parts": [["a"]], "costUsd": 0.5,
            "verdict": REQUEST_CHANGES, "findings": [f("critical", "secret title"), f("nit", "n")],
            "failedParts": []});
        let row = metrics_row(&run, true, "2026-12-07T00:00:00Z");
        assert_eq!(
            row["findings"],
            json!({"critical": 1, "important": 0, "nit": 1})
        );
        assert_eq!(row["posted"], true);
        assert!(row["rereview"].is_null());
        assert!(!row.to_string().contains("secret title"));
    }

    #[test]
    fn pre_existing_findings_never_block_and_fold_apart() {
        let mut old = f("critical", "old bug");
        old["preExistingCode"] = json!(true);
        let mut called = f("important", "newly called");
        called["newlyCalledCode"] = json!(true);
        assert_eq!(verdict(&[old.clone(), f("nit", "n")], None), COMMENT);
        assert_eq!(
            verdict(&[old.clone(), called.clone()], None),
            REQUEST_CHANGES
        );
        let r = render("7", "t", &[old.clone(), f("nit", "n")], None);
        assert!(r.contains("**Verdict: nothing blocks.** 0 critical, 0 important, 1 nit; 1 on code this pull request did not change, which does not block."));
        let section = r
            .find("1 finding(s) on code this pull request did not change")
            .unwrap();
        assert!(r.find("old bug").unwrap() > section);
        let run = json!({"findings": [old.clone(), called, f("nit", "n")], "parts": []});
        let row = metrics_row(&run, false, "t");
        assert_eq!(
            row["findings"],
            json!({"critical": 0, "important": 1, "nit": 1})
        );
        assert_eq!(row["preExisting"], 1);
        assert_eq!(row["newlyCalled"], 1);
        let p = crate::plain_rereview::parse_marker(&footer(
            &json!({"headSha": "h", "findings": [old]}),
        ))
        .unwrap();
        assert!(p.findings.is_empty());
    }

    #[test]
    fn an_unknown_severity_is_a_nit() {
        let r = render("7", "t", &[f("blocker", "odd")], None);
        assert!(r.contains("**Verdict: nothing blocks.** 0 critical, 0 important, 1 nit."));
    }
}
