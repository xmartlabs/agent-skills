//! The report and verdict of a plain review, built from the findings alone:
//! no model reads or reorders them. Critical and important findings are listed
//! in full; nits are folded, with their count in the summary line. A finding
//! about code the pull request did not change (`preExistingCode`) is labelled
//! so and counted apart, and blocks like any other: the mark reads lines, and
//! a pull request can break old lines it did not touch.

use serde_json::Value;

pub const COMMENT: &str = "COMMENT";
pub const REQUEST_CHANGES: &str = "REQUEST_CHANGES";
pub const APPROVE: &str = "APPROVE";

/// The verdict a `--verdict` flag names.
#[must_use]
pub fn verdict_from_flag(flag: &str) -> Option<&'static str> {
    match flag {
        "request-changes" => Some(REQUEST_CHANGES),
        "comment" => Some(COMMENT),
        "approve" => Some(APPROVE),
        _ => None,
    }
}

fn severity(f: &Value) -> &str {
    match f.get("severity").and_then(Value::as_str) {
        Some("critical") => "critical",
        Some("important") => "important",
        _ => "nit",
    }
}

/// The colour mark GitHub shows for a severity, so a reader can tell at a
/// glance what blocks.
fn mark(f: &Value) -> &'static str {
    match severity(f) {
        "critical" => "\u{1f534}",
        "important" => "\u{1f7e0}",
        _ => "\u{26aa}",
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
    for (head, list, fixed) in [("Fixed", &fixed, true), ("Still open", &open, false)] {
        if list.is_empty() {
            continue;
        }
        out.push_str(&format!("**{head}**\n\n"));
        for i in list.iter() {
            let title = one_line(i["title"].as_str().unwrap_or(""));
            let m = if fixed { "\u{2705}" } else { mark(i) };
            let mut line = format!("- {m} {title} ({}), {}", severity(i), place(i));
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

/// `REQUEST_CHANGES` when any finding is critical, or a prior critical one
/// is still open, else `COMMENT`: an important finding is shown as one to
/// fix but does not block, and a review never approves on its own.
#[must_use]
pub fn verdict(findings: &[Value], rereview: Option<&Value>) -> &'static str {
    if findings.iter().any(|f| rank(f) == 0)
        || prior_items(rereview)
            .iter()
            .any(|i| crate::plain_rereview::still_blocks(i) && rank(i) == 0)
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
    let old = if is_pre_existing(f) {
        ", on code this pull request did not change"
    } else {
        ""
    };
    format!(
        "- {} **{title}** ({}), {}{old}\n\n  {}\n",
        mark(f),
        severity(f),
        place(f),
        desc.replace('\n', "\n  ")
    )
}

/// The markdown report. `findings` keep their order inside each severity.
#[must_use]
pub fn render(pr: &str, title: &str, findings: &[Value], rereview: Option<&Value>) -> String {
    render_run(pr, title, findings, rereview, false)
}

/// [`render`], for a run that may have read nothing: when every changed file
/// was left out, the verdict says so instead of "nothing blocks".
#[must_use]
pub fn render_run(
    pr: &str,
    title: &str,
    findings: &[Value],
    rereview: Option<&Value>,
    nothing_reviewed: bool,
) -> String {
    let mut sorted: Vec<&Value> = findings.iter().collect();
    sorted.sort_by_key(|f| rank(f));
    let (top, nits): (Vec<&Value>, Vec<&Value>) = sorted.into_iter().partition(|f| rank(f) < 2);
    let (blocking, should_fix): (Vec<&Value>, Vec<&Value>) = top.iter().partition(|f| rank(f) == 0);
    let critical = blocking.len();
    let mut out = if pr == tribunal_context::local_context::LOCAL_PR {
        format!("## Review: local change, {}\n\n", one_line(title))
    } else {
        format!("## Review: PR #{pr}, {}\n\n", one_line(title))
    };
    let v = verdict(findings, rereview);
    // A GitHub alert colours the verdict: red when it blocks, amber when
    // there is something to fix, green when there is not.
    let alert = if v == REQUEST_CHANGES {
        "CAUTION"
    } else if top.is_empty() && !nothing_reviewed {
        "TIP"
    } else {
        "WARNING"
    };
    if nothing_reviewed && v != REQUEST_CHANGES {
        out.push_str(&format!(
            "> [!{alert}]\n> **Verdict: nothing was reviewed.** Every changed file looks generated, built or binary, so no reviewer read it. If some of them are written by hand, list them under `reviewPaths` in `.claude/review-profile.json`.\n\n"
        ));
    } else {
        out.push_str(&format!(
            "> [!{alert}]\n> **Verdict: {}.** {critical} critical, {} important, {} nit{}.\n\n",
            if v == REQUEST_CHANGES {
                "request changes"
            } else {
                "nothing blocks"
            },
            top.len() - critical,
            nits.len(),
            match findings.iter().filter(|f| is_pre_existing(f)).count() {
                0 => String::new(),
                n => format!("; {n} of them on code this pull request did not change"),
            }
        ));
    }
    if let Some(r) = rereview {
        out.push_str(&since_last(r));
        out.push_str("### This run\n\n");
    }
    if top.is_empty() && !nothing_reviewed {
        out.push_str("No critical or important findings.\n\n");
    }
    for (head, list) in [
        ("\u{1f534} Blocking", &blocking),
        ("\u{1f7e0} Should fix (not blocking)", &should_fix),
    ] {
        if list.is_empty() {
            continue;
        }
        out.push_str(&format!("**{head}**\n\n"));
        for f in list.iter() {
            out.push_str(&item(f));
            out.push('\n');
        }
    }
    if !nits.is_empty() {
        out.push_str(&format!(
            "<details>\n<summary>\u{26aa} {} nit(s)</summary>\n\n",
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

/// The files no reviewer read (generated, built or binary), for the end of
/// the report; empty when there are none.
#[must_use]
pub fn left_out_note(left_out: &Value) -> String {
    let files: Vec<&str> = left_out["files"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if files.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "\n<details>\n<summary>{} file(s) not reviewed: generated, built or binary</summary>\n\n",
        files.len()
    );
    for f in files {
        out.push_str(&format!("- `{f}`\n"));
    }
    out.push_str("</details>\n");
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

/// The warning a report opens with when it is posted on `reviewed` while the
/// pull request's head is already `live`: the commits after `reviewed` were
/// not read.
#[must_use]
pub fn newer_head_warning(reviewed: &str, live: &str) -> String {
    let reviewed: String = reviewed.chars().take(8).collect();
    let live: String = live.chars().take(8).collect();
    format!(
        "> [!WARNING]\n> New commits were pushed while this review ran. It covers `{reviewed}`; the pull request's head is now `{live}`, and the commits after `{reviewed}` were not reviewed.\n\n"
    )
}

/// The `post-review` flag for a verdict.
#[must_use]
pub fn post_flag(verdict: &str) -> &'static str {
    match verdict {
        REQUEST_CHANGES => "--request-changes",
        APPROVE => "--approve",
        _ => "--comment",
    }
}

/// The ledger row of a plain run: counts and cost, no finding text.
#[must_use]
pub fn metrics_row(run: &Value, posted: bool, at: &str) -> Value {
    let findings = run["findings"].as_array().cloned().unwrap_or_default();
    let count = |sev: &str| findings.iter().filter(|f| severity(f) == sev).count();
    let flagged = |field: &str| {
        findings
            .iter()
            .filter(|f| f.get(field).and_then(Value::as_bool) == Some(true))
            .count()
    };
    let items = prior_items(run.get("rereview"));
    let status = |st: &str| items.iter().filter(|i| i["status"] == st).count();
    let mut row = serde_json::json!({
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
        "needsHuman": run.get("needsHuman").filter(|n| !n.is_null()).map(|n| serde_json::json!({
            "raised": n["raised"],
            "signals": n["reasons"].as_array().map(|rs| rs.iter().map(|r| r["signal"].clone()).collect::<Vec<_>>()),
        })),
        "costUsd": run["costUsd"],
    });
    // A local run has no pull request: it is marked, and pull request rows
    // keep their shape.
    if run["local"].is_object() {
        row["local"] = Value::Bool(true);
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn f(sev: &str, title: &str) -> Value {
        json!({"file": "src/a.ts", "line": 12, "title": title, "severity": sev, "description": "what happens"})
    }

    #[test]
    fn a_run_that_read_nothing_does_not_say_nothing_blocks() {
        let r = render_run("7", "t", &[], None, true);
        assert!(
            r.contains("> [!WARNING]\n> **Verdict: nothing was reviewed.**"),
            "{r}"
        );
        assert!(r.contains("`reviewPaths`"));
        assert!(!r.contains("nothing blocks"));
        assert!(!r.contains("No critical or important findings."));
        assert_eq!(
            render_run("7", "t", &[], None, false),
            render("7", "t", &[], None)
        );
    }

    #[test]
    fn the_verdict_alert_is_red_amber_or_green() {
        let red = render("7", "t", &[f("critical", "c")], None);
        assert!(red.contains("> [!CAUTION]\n> **Verdict: request changes.**"));
        let amber = render("7", "t", &[f("important", "i"), f("nit", "n")], None);
        assert!(amber.contains("> [!WARNING]\n> **Verdict: nothing blocks.**"));
        assert!(amber.contains("- \u{1f7e0} **i** (important)"));
        assert!(amber.contains("<summary>\u{26aa} 1 nit(s)</summary>"));
        let green = render("7", "t", &[f("nit", "n")], None);
        assert!(green.contains("> [!TIP]\n> **Verdict: nothing blocks.**"));
    }

    #[test]
    fn the_report_lists_the_files_no_reviewer_read() {
        let n = left_out_note(
            &json!({"files": ["dist/app.js", "package-lock.json"], "changedLines": 900}),
        );
        assert!(n.contains("2 file(s) not reviewed"));
        assert!(n.contains("- `dist/app.js`\n- `package-lock.json`\n"));
        assert_eq!(left_out_note(&json!({"files": [], "changedLines": 0})), "");
    }

    #[test]
    fn only_a_critical_finding_blocks() {
        assert_eq!(verdict(&[f("nit", "a")], None), COMMENT);
        assert_eq!(verdict(&[], None), COMMENT);
        assert_eq!(
            verdict(&[f("nit", "a"), f("important", "b")], None),
            COMMENT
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
        assert!(r.contains(
            "> [!CAUTION]\n> **Verdict: request changes.** 1 critical, 1 important, 1 nit."
        ));
        let blocking = r.find("**\u{1f534} Blocking**").unwrap();
        let worst = r.find("worst").unwrap();
        let should = r.find("**\u{1f7e0} Should fix (not blocking)**").unwrap();
        let big = r.find("big").unwrap();
        let details = r.find("<details>").unwrap();
        let small = r.find("small").unwrap();
        assert!(
            blocking < worst && worst < should && should < big && big < details && details < small
        );
        let only = render("7", "t", &[f("important", "big")], None);
        assert!(only.contains("**Verdict: nothing blocks.** 0 critical, 1 important, 0 nit."));
        assert!(
            only.contains("**\u{1f7e0} Should fix (not blocking)**")
                && !only.contains("Blocking**")
        );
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
        assert_eq!(post_flag(APPROVE), "--approve");
        assert_eq!(verdict_from_flag("request-changes"), Some(REQUEST_CHANGES));
        assert_eq!(verdict_from_flag("comment"), Some(COMMENT));
        assert_eq!(verdict_from_flag("approve"), Some(APPROVE));
        assert_eq!(verdict_from_flag("APPROVE"), None);
    }

    #[test]
    fn a_prior_still_open_blocks_and_is_listed() {
        let mut fixed = f("important", "gone bug");
        fixed["status"] = json!("fixed");
        fixed["verification"] = json!({"verdict": "FIXED", "quote": "await save(x);"});
        let mut open = f("critical", "still bug");
        open["status"] = json!("still-open");
        open["note"] = json!("file unchanged since that review");
        let rr = json!({"priorSha": "0123456789", "items": [fixed, open.clone()]});
        assert_eq!(verdict(&[f("nit", "n")], Some(&rr)), REQUEST_CHANGES);
        let mut open_important = open.clone();
        open_important["severity"] = json!("important");
        let rr_important = json!({"priorSha": "0", "items": [open_important]});
        assert_eq!(verdict(&[], Some(&rr_important)), COMMENT);
        let r = render("7", "t", &[f("nit", "n")], Some(&rr));
        assert!(r.contains("### Since the last review (`01234567`)"));
        assert!(r.contains("1 fixed, 1 still open, 0 no longer in the pull request."));
        assert!(r.contains("- \u{2705} gone bug (important), `src/a.ts:12`: `await save(x);`"));
        assert!(r.contains(
            "- \u{1f534} still bug (critical), `src/a.ts:12`: file unchanged since that review"
        ));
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
        assert!(row["needsHuman"].is_null());
        let mut flagged = run.clone();
        flagged["needsHuman"] = json!({"raised": true, "reasons": [
            {"signal": "risk-path-touched", "detail": "changes a security path: `secret/auth.ts`"}]});
        let row = metrics_row(&flagged, false, "t");
        assert_eq!(
            row["needsHuman"],
            json!({"raised": true, "signals": ["risk-path-touched"]})
        );
        assert!(!row.to_string().contains("secret/auth.ts"));
        assert!(
            row.get("local").is_none(),
            "a pull request row has no local key"
        );
        let mut local = run.clone();
        local["pr"] = json!("local");
        local["local"] = json!({"base": "main", "baseSha": "b", "uncommitted": true});
        assert_eq!(metrics_row(&local, false, "t")["local"], true);
    }

    #[test]
    fn the_metrics_row_counts_re_review_statuses() {
        let items: Vec<Value> = [
            "fixed",
            "fixed",
            "fixed",
            "still-open",
            "still-open",
            "moot",
        ]
        .iter()
        .map(|st| json!({"status": st}))
        .collect();
        let run = json!({"engine": "plain-parts", "pr": "7", "findings": [],
            "rereview": {"priorSha": "p", "items": items, "dispatches": [1, 2]}});
        assert_eq!(
            metrics_row(&run, false, "t")["rereview"],
            json!({"priorSha": "p", "fixed": 3, "stillOpen": 2, "moot": 1, "verified": 2})
        );
    }

    #[test]
    fn pre_existing_findings_are_labelled_and_still_block() {
        let mut old = f("critical", "old bug");
        old["preExistingCode"] = json!(true);
        let mut called = f("important", "newly called");
        called["newlyCalledCode"] = json!(true);
        assert_eq!(
            verdict(&[old.clone(), f("nit", "n")], None),
            REQUEST_CHANGES
        );
        let r = render("7", "t", &[old.clone(), f("nit", "n")], None);
        assert!(r.contains("> [!CAUTION]\n> **Verdict: request changes.** 1 critical, 0 important, 1 nit; 1 of them on code this pull request did not change."));
        assert!(r.contains(
            "- \u{1f534} **old bug** (critical), `src/a.ts:12`, on code this pull request did not change"
        ));
        assert!(r.find("old bug").unwrap() < r.find("<details>").unwrap());
        let run = json!({"findings": [old.clone(), called, f("nit", "n")], "parts": []});
        let row = metrics_row(&run, false, "t");
        assert_eq!(
            row["findings"],
            json!({"critical": 1, "important": 1, "nit": 1})
        );
        assert_eq!(row["preExisting"], 1);
        assert_eq!(row["newlyCalled"], 1);
        let p = crate::plain_rereview::parse_marker(&footer(
            &json!({"headSha": "h", "findings": [old]}),
        ))
        .unwrap();
        assert_eq!(p.findings.len(), 1);
    }

    #[test]
    fn an_unknown_severity_is_a_nit() {
        let r = render("7", "t", &[f("blocker", "odd")], None);
        assert!(r.contains("**Verdict: nothing blocks.** 0 critical, 0 important, 1 nit."));
    }
}
