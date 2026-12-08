//! The re-review of a plain review: what became of the previous review's
//! critical and important findings at the new head.
//!
//! A prior finding whose file the push did not touch is still open, with no
//! model call. One the new run raised again (same file, title and place) is
//! still open. One whose file left the pull request is moot. Only the rest go
//! to `finding-verifier`, one dispatch each, which must quote the code it
//! relied on; a verdict without a quote counts as still open.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tribunal_core::report::carry_forward::{classify_prior_findings, grade_prior_verification};

use tribunal_agent::{Agent, DispatchRequest};

use crate::context::Runtime;

pub const MARKER_OPEN: &str = "<!-- tribunal-plain-prior ";
const MARKER_CLOSE: &str = " -->";
/// How much of a description the marker keeps: a review body is capped at
/// 65,536 characters, and the report already holds the full text.
const MARKER_DESC_MAX: usize = 400;
/// Prior findings verified per run; the rest are reported as not checked.
pub const VERIFY_CEILING: usize = 20;
const VERIFY_PROMPT: &str = include_str!("prompts/verify-prior.txt");

/// A previous review: the commit it read and its critical and important
/// findings.
#[derive(Debug, Clone, PartialEq)]
pub struct Prior {
    pub sha: String,
    pub findings: Vec<Value>,
}

fn severity_rank(f: &Value) -> u8 {
    match f.get("severity").and_then(Value::as_str) {
        Some("critical") => 0,
        Some("important") => 1,
        _ => 2,
    }
}

fn is_top(f: &Value) -> bool {
    matches!(
        f.get("severity").and_then(Value::as_str),
        Some("critical" | "important")
    )
}

/// The hidden line a posted review carries so the next run can find its
/// findings. `-` is written as `-`, so the JSON never closes the HTML
/// comment.
#[must_use]
pub fn marker(head: &str, findings: &[Value]) -> String {
    let kept: Vec<Value> = findings
        .iter()
        .filter(|f| is_top(f))
        .map(|f| {
            let line = f["line"]
                .as_f64()
                .filter(|l| *l >= 1.0)
                .map_or(Value::Null, |l| json!(l.trunc()));
            let desc: String = f["description"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(MARKER_DESC_MAX)
                .collect();
            json!({"file": f["file"], "line": line, "title": f["title"],
                   "severity": f["severity"], "description": desc})
        })
        .collect();
    let body = json!({"sha": head, "findings": kept}).to_string();
    format!(
        "{MARKER_OPEN}{}{MARKER_CLOSE}\n",
        body.replace('-', "\\u002d")
    )
}

/// The prior a review body carries, if any.
#[must_use]
pub fn parse_marker(body: &str) -> Option<Prior> {
    let start = body.rfind(MARKER_OPEN)? + MARKER_OPEN.len();
    let end = start + body[start..].find(MARKER_CLOSE)?;
    let v: Value = serde_json::from_str(&body[start..end]).ok()?;
    Some(Prior {
        sha: v.get("sha")?.as_str()?.to_owned(),
        findings: v.get("findings")?.as_array()?.clone(),
    })
}

/// The prior in the newest review by `author` that carries one; `reviews`
/// is the `pulls/<n>/reviews` list. A marker in anyone else's review is
/// ignored: it could drop open findings or put text in the verifier's prompt.
#[must_use]
pub fn newest_prior(reviews: &Value, author: &str) -> Option<Prior> {
    reviews
        .as_array()?
        .iter()
        .filter(|r| r.pointer("/user/login").and_then(Value::as_str) == Some(author))
        .filter_map(|r| {
            let id = r.get("id").and_then(Value::as_u64)?;
            parse_marker(r.get("body").and_then(Value::as_str)?).map(|p| (id, p))
        })
        .max_by_key(|(id, _)| *id)
        .map(|(_, p)| p)
}

/// The scope buckets [`classify_prior_findings`] reads. `touched` holds the
/// files the push changed, as `(path, status)` from the compare API.
#[must_use]
pub fn scope(pr_files: &[String], touched: &[(String, String)], renamed_from: &[String]) -> Value {
    let touched_set: HashSet<&str> = touched.iter().map(|(p, _)| p.as_str()).collect();
    let pr_set: HashSet<&str> = pr_files.iter().map(String::as_str).collect();
    let added: Vec<&str> = touched
        .iter()
        .filter(|(p, s)| s == "added" && pr_set.contains(p.as_str()))
        .map(|(p, _)| p.as_str())
        .collect();
    let changed: Vec<&str> = touched
        .iter()
        .filter(|(p, s)| s != "added" && s != "removed" && pr_set.contains(p.as_str()))
        .map(|(p, _)| p.as_str())
        .collect();
    let unchanged: Vec<&str> = pr_files
        .iter()
        .map(String::as_str)
        .filter(|p| !touched_set.contains(p))
        .collect();
    let gone: Vec<&str> = touched
        .iter()
        .filter(|(p, s)| s == "removed" || !pr_set.contains(p.as_str()))
        .map(|(p, _)| p.as_str())
        .chain(renamed_from.iter().map(String::as_str))
        .collect();
    let unchanged: Vec<&str> = unchanged
        .into_iter()
        .filter(|p| !gone.contains(p))
        .collect();
    json!({"changed": changed, "added": added, "unchanged": unchanged, "gone": gone})
}

fn render(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find("{{") {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 2..];
        match tail.find("}}") {
            Some(end) => {
                let name = &tail[..end];
                match vars.iter().find(|(k, _)| *k == name) {
                    Some((_, v)) => out.push_str(v),
                    None => out.push_str(&rest[at..at + 4 + end]),
                }
                rest = &tail[end + 2..];
            }
            None => {
                out.push_str(&rest[at..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// The verifier's prompt for one prior finding. The title carries the
/// description too, so the verifier knows the mechanism, not only its name.
#[must_use]
pub fn verify_prompt(
    p: &Value,
    prior_sha: &str,
    head: &str,
    repo: &str,
    diff_path: &str,
) -> String {
    let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let title = format!("{}\n{}", s("title"), s("description"));
    let prior8: String = prior_sha.chars().take(8).collect();
    let head8: String = head.chars().take(8).collect();
    let diff = format!("The diff from {prior8} to {head8} is in {diff_path}.");
    render(
        VERIFY_PROMPT,
        &[
            ("why", "The file it lives in HAS CHANGED since, this run re-read it, and this run did NOT raise the finding again."),
            ("head", head),
            ("prior8", &prior8),
            ("severity", &s("severity")),
            ("title", &title),
            ("file", &s("file")),
            ("diffBody", &diff),
            ("repo", repo),
        ],
    )
}

const RAISED_AGAIN: &str = "raised again by this run";

fn with_status(p: &Value, status: &str, note: &str) -> Value {
    let mut v = p.clone();
    v["status"] = json!(status);
    if !note.is_empty() {
        v["note"] = json!(note);
    }
    v
}

/// What the re-review settles for each prior finding, before any verifier
/// runs: `(settled, to_verify)`.
///
/// # Errors
/// When the classifier rejects the input.
pub fn settle(
    prior: &Prior,
    scope: &Value,
    current: &[Value],
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let top: Vec<Value> = prior
        .findings
        .iter()
        .filter(|f| is_top(f))
        .cloned()
        .collect();
    let c = classify_prior_findings(Some(scope), Some(&Value::Array(top)), current, None)?;
    let mut settled = Vec::new();
    for p in &c.carried {
        let why = p.get("carryReason").and_then(Value::as_str).unwrap_or("");
        settled.push(with_status(p, "still-open", why));
    }
    for p in &c.still_open {
        let again = current
            .iter()
            .find(|x| tribunal_core::report::carry_forward::cf_same_finding(p, x));
        // This run's finding stands in for the earlier one only when it is as
        // severe: a critical raised again as important still blocks.
        let note = match again.map(severity_rank) {
            Some(r) if r <= severity_rank(p) => RAISED_AGAIN.to_owned(),
            Some(1) => "raised again by this run, as important".to_owned(),
            _ => "raised again by this run, as a nit".to_owned(),
        };
        settled.push(with_status(p, "still-open", &note));
    }
    for p in &c.moot {
        settled.push(with_status(
            p,
            "moot",
            "the file is no longer part of the pull request",
        ));
    }
    Ok((settled, c.not_resurfaced))
}

/// The status a verifier's answer gives a prior finding.
#[must_use]
pub fn graded(p: &Value, answer: Option<&Value>) -> Value {
    let g = grade_prior_verification(answer);
    let status = if g["verdict"] == "FIXED" {
        "fixed"
    } else {
        "still-open"
    };
    let mut v = with_status(p, status, g["reason"].as_str().unwrap_or(""));
    v["verification"] = g;
    v
}

/// Runs the verifier on `to_verify`, at most [`VERIFY_CEILING`] of them.
#[allow(clippy::too_many_arguments)]
pub async fn verify<A: Agent>(
    agent: &A,
    rt: &Runtime,
    to_verify: &[Value],
    prior_sha: &str,
    head: &str,
    repo: &str,
    diff_path: &str,
    model: &str,
    concurrency: usize,
    wt: &Path,
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let def = crate::agent_def::load(&rt.plugin_root, "finding-verifier")?;
    let reqs: Vec<DispatchRequest> = to_verify
        .iter()
        .take(VERIFY_CEILING)
        .enumerate()
        .map(|(i, p)| {
            let mut r = DispatchRequest::new(
                format!("verify-prior:{}", i + 1),
                verify_prompt(p, prior_sha, head, repo, diff_path),
                wt,
            );
            r.system_prompt = Some(def.body.clone());
            r.model = Some(model.to_owned());
            r.effort = Some("high".to_owned());
            r.tools = vec!["Read".into(), "Bash".into()];
            r.schema = Some(crate::schemas::prior_verification());
            r.timeout = Duration::from_secs(30 * 60);
            r
        })
        .collect();
    let gate = Arc::new(Semaphore::new(concurrency.max(1)));
    let runs = reqs.iter().map(|req| {
        let gate = Arc::clone(&gate);
        async move {
            let _permit = gate
                .acquire_owned()
                .await
                .expect("semaphore is never closed");
            agent.run(req).await
        }
    });
    let results = crate::util::join_all(runs).await;
    let mut out = Vec::new();
    let mut dispatches = Vec::new();
    for ((p, req), res) in to_verify.iter().zip(&reqs).zip(&results) {
        out.push(graded(p, res.structured()));
        dispatches.push(crate::plain_parts::dispatch_row(res, &req.label));
    }
    for p in to_verify.iter().skip(VERIFY_CEILING) {
        out.push(with_status(
            p,
            "still-open",
            &format!("not checked: this run verifies at most {VERIFY_CEILING} prior findings"),
        ));
    }
    Ok((out, dispatches))
}

async fn gh_text(rt: &Runtime, args: &[&str]) -> Result<String, String> {
    let out = rt
        .tools
        .gh(args, None)
        .await
        .map_err(|e| format!("gh: {e}"))?;
    if out.code != Some(0) {
        return Err(format!("gh: {}", out.stderr.trim()));
    }
    Ok(out.stdout)
}

/// The re-review: every top prior finding with a `status` of `fixed`,
/// `still-open` or `moot`, and the verifier dispatches it ran.
///
/// # Errors
/// When the prior findings cannot be classified.
#[allow(clippy::too_many_arguments)]
pub async fn run<A: Agent>(
    agent: &A,
    rt: &Runtime,
    repo: &str,
    pr: &str,
    model: &str,
    concurrency: usize,
    prior: &Prior,
    head: &str,
    current: &[Value],
    pr_files: &[String],
    wt: &Path,
    logs: &mut Vec<String>,
) -> Result<Value, String> {
    if prior.sha == head {
        let (items, _) = settle(prior, &scope(pr_files, &[], &[]), current)?;
        logs.push(
            "Re-review: same commit as the last review; its open findings stay open".to_owned(),
        );
        return Ok(json!({"priorSha": prior.sha, "items": items, "dispatches": []}));
    }
    let compare = format!("repos/{repo}/compare/{}...{head}", prior.sha);
    let listed = gh_text(
        rt,
        &[
            "api",
            &compare,
            "--jq",
            ".merge_base_commit.sha, (.files[] | [.filename, .status, (.previous_filename // \"\")] | @tsv)",
        ],
    )
    .await;
    let diff = gh_text(
        rt,
        &[
            "api",
            &compare,
            "-H",
            "Accept: application/vnd.github.v3.diff",
        ],
    )
    .await;
    let (listed, diff) = match (listed, diff) {
        (Ok(t), Ok(d)) => (t, d),
        (Err(e), _) | (_, Err(e)) => {
            logs.push(format!(
                "Re-review: cannot compare {} with the head ({e}); every prior finding stays open",
                prior.sha
            ));
            let items: Vec<Value> = prior
                .findings
                .iter()
                .filter(|f| is_top(f))
                .map(|p| {
                    with_status(
                        p,
                        "still-open",
                        "not checked: the previous commit could not be compared",
                    )
                })
                .collect();
            return Ok(json!({"priorSha": prior.sha, "items": items, "dispatches": []}));
        }
    };
    let mut lines = listed.lines();
    let merge_base = lines.next().unwrap_or("").trim().to_owned();
    let mut touched: Vec<(String, String)> = Vec::new();
    let mut renamed_from: Vec<String> = Vec::new();
    for l in lines {
        let mut cols = l.split('\t');
        let (Some(path), Some(status)) = (cols.next(), cols.next()) else {
            continue;
        };
        touched.push((path.to_owned(), status.to_owned()));
        if let Some(old) = cols.next().filter(|o| !o.is_empty()) {
            renamed_from.push(old.to_owned());
        }
    }
    // After a force-push the previous commit is not the merge base, and the
    // compare shows the whole branch, not what changed since that review:
    // every file of the pull request counts as changed.
    let rewritten = merge_base != prior.sha;
    if rewritten {
        logs.push(format!("Re-review: {} is not an ancestor of the head (force-push); every prior finding still in the pull request goes to the verifier", prior.sha));
        touched = pr_files
            .iter()
            .map(|p| (p.clone(), "modified".to_owned()))
            .collect();
        renamed_from.clear();
    }
    let diff_path = format!(
        "{}/tribunal-rereview-{pr}-{}.diff",
        rt.tmpdir.trim_end_matches('/'),
        std::process::id()
    );
    std::fs::write(&diff_path, diff).map_err(|e| format!("cannot write {diff_path}: {e}"))?;
    let (mut items, to_verify) = settle(prior, &scope(pr_files, &touched, &renamed_from), current)?;
    logs.push(format!(
        "Re-review against {}: {} prior finding(s) settled without a model, {} to verify",
        prior.sha.chars().take(8).collect::<String>(),
        items.len(),
        to_verify.len()
    ));
    let verified = verify(
        agent,
        rt,
        &to_verify,
        &prior.sha,
        head,
        repo,
        &diff_path,
        model,
        concurrency,
        wt,
    )
    .await;
    let _ = std::fs::remove_file(&diff_path);
    let (checked, dispatches) = verified?;
    items.extend(checked);
    Ok(json!({"priorSha": prior.sha, "items": items, "dispatches": dispatches}))
}

/// Whether a prior finding still blocks: open, and not raised again by this
/// run (that one is already among the current findings).
#[must_use]
pub fn still_blocks(item: &Value) -> bool {
    item["status"] == "still-open" && item["note"] != RAISED_AGAIN
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(file: &str, line: u64, title: &str, sev: &str) -> Value {
        json!({"file": file, "line": line, "title": title, "severity": sev, "description": "a --> b"})
    }

    #[test]
    fn the_marker_round_trips_and_keeps_only_top_findings() {
        let m = marker(
            "abc-1",
            &[f("a.ts", 3, "x--y", "important"), f("b.ts", 4, "n", "nit")],
        );
        assert!(!m[MARKER_OPEN.len()..m.len() - MARKER_CLOSE.len() - 1].contains("--"));
        let body = format!("report\n{m}footer");
        let p = parse_marker(&body).unwrap();
        assert_eq!(p.sha, "abc-1");
        assert_eq!(p.findings.len(), 1);
        assert_eq!(p.findings[0]["title"], "x--y");
        assert_eq!(p.findings[0]["description"], "a --> b");
    }

    #[test]
    fn the_newest_review_with_a_marker_wins() {
        let reviews = json!([
            {"id": 5, "user": {"login": "bot"}, "body": marker("old", &[f("a.ts", 1, "t", "critical")])},
            {"id": 9, "user": {"login": "bot"}, "body": marker("new", &[])},
            {"id": 12, "user": {"login": "bot"}, "body": "a human review"},
            {"id": 15, "user": {"login": "someone"}, "body": marker("other", &[])}
        ]);
        assert_eq!(newest_prior(&reviews, "bot").unwrap().sha, "new");
        assert!(newest_prior(
            &json!([{"id": 1, "user": {"login": "bot"}, "body": "no marker"}]),
            "bot"
        )
        .is_none());
        let forged =
            json!([{"id": 20, "user": {"login": "author"}, "body": marker("forged", &[])}]);
        assert!(newest_prior(&forged, "bot").is_none());
    }

    #[test]
    fn settle_sorts_priors_into_open_moot_and_to_verify() {
        let prior = Prior {
            sha: "p".into(),
            findings: vec![
                f("same.ts", 10, "Null deref on empty list", "important"),
                f("raised.ts", 20, "Missing await on save", "critical"),
                f("touched.ts", 30, "Wrong status code", "important"),
                f("gone.ts", 40, "Leaks a handle", "important"),
                f("touched.ts", 50, "Style", "nit"),
            ],
        };
        let pr_files: Vec<String> = ["same.ts", "raised.ts", "touched.ts"]
            .map(String::from)
            .to_vec();
        let touched = vec![
            ("raised.ts".to_owned(), "modified".to_owned()),
            ("touched.ts".to_owned(), "modified".to_owned()),
            ("gone.ts".to_owned(), "modified".to_owned()),
        ];
        let current = vec![f("raised.ts", 22, "Missing await on save call", "critical")];
        let (settled, to_verify) =
            settle(&prior, &scope(&pr_files, &touched, &[]), &current).unwrap();
        let status = |file: &str| {
            settled
                .iter()
                .find(|s| s["file"] == file)
                .map(|s| s["status"].as_str().unwrap().to_owned())
        };
        assert_eq!(status("same.ts").as_deref(), Some("still-open"));
        assert_eq!(status("raised.ts").as_deref(), Some("still-open"));
        assert_eq!(status("gone.ts").as_deref(), Some("moot"));
        assert_eq!(to_verify.len(), 1);
        assert_eq!(to_verify[0]["file"], "touched.ts");
    }

    #[test]
    fn a_blocker_raised_again_as_a_nit_still_blocks() {
        let prior = Prior {
            sha: "p".into(),
            findings: vec![f("a.ts", 10, "Missing await on save", "critical")],
        };
        let files = vec!["a.ts".to_owned()];
        let touched = vec![("a.ts".to_owned(), "modified".to_owned())];
        let as_nit = vec![f("a.ts", 11, "Missing await on save call", "nit")];
        let (settled, _) = settle(&prior, &scope(&files, &touched, &[]), &as_nit).unwrap();
        assert!(still_blocks(&settled[0]));
        let as_important = vec![f("a.ts", 11, "Missing await on save call", "important")];
        let (settled, _) = settle(&prior, &scope(&files, &touched, &[]), &as_important).unwrap();
        assert!(still_blocks(&settled[0]));
        assert_eq!(settled[0]["note"], "raised again by this run, as important");
        let as_critical = vec![f("a.ts", 11, "Missing await on save call", "critical")];
        let (settled, _) = settle(&prior, &scope(&files, &touched, &[]), &as_critical).unwrap();
        assert!(!still_blocks(&settled[0]));
    }

    #[test]
    fn an_important_raised_again_as_important_is_this_runs_finding() {
        let prior = Prior {
            sha: "p".into(),
            findings: vec![f("a.ts", 10, "Missing await on save", "important")],
        };
        let files = vec!["a.ts".to_owned()];
        let touched = vec![("a.ts".to_owned(), "modified".to_owned())];
        let again = vec![f("a.ts", 11, "Missing await on save call", "important")];
        let (settled, _) = settle(&prior, &scope(&files, &touched, &[]), &again).unwrap();
        assert_eq!(settled[0]["note"], RAISED_AGAIN);
    }

    #[test]
    fn deleted_and_renamed_files_make_their_findings_moot() {
        let prior = Prior {
            sha: "p".into(),
            findings: vec![
                f("del.ts", 1, "Bug in deleted", "important"),
                f("old.ts", 1, "Bug in renamed", "important"),
            ],
        };
        let files: Vec<String> = ["del.ts", "new.ts"].map(String::from).to_vec();
        let touched = vec![
            ("del.ts".to_owned(), "removed".to_owned()),
            ("new.ts".to_owned(), "renamed".to_owned()),
        ];
        let (settled, to_verify) = settle(
            &prior,
            &scope(&files, &touched, &["old.ts".to_owned()]),
            &[],
        )
        .unwrap();
        assert!(to_verify.is_empty());
        assert!(settled.iter().all(|s| s["status"] == "moot"), "{settled:?}");
    }

    #[test]
    fn the_marker_drops_a_negative_line_and_caps_descriptions() {
        let mut x = f("a.ts", 1, "t", "important");
        x["line"] = json!(-1);
        x["description"] = json!("y".repeat(5000));
        let p = parse_marker(&marker("h", &[x])).unwrap();
        assert!(p.findings[0]["line"].is_null());
        assert_eq!(
            p.findings[0]["description"].as_str().unwrap().len(),
            MARKER_DESC_MAX
        );
    }

    #[test]
    fn a_fixed_verdict_without_a_quote_stays_open() {
        let p = f("a.ts", 1, "t", "important");
        let quoted =
            json!({"verdict": "FIXED", "quote": "await save(record);", "reason": "awaited now"});
        assert_eq!(graded(&p, Some(&quoted))["status"], "fixed");
        let bare = json!({"verdict": "FIXED", "quote": "", "reason": "looks fixed"});
        assert_eq!(graded(&p, Some(&bare))["status"], "still-open");
        assert_eq!(graded(&p, None)["status"], "still-open");
    }

    #[test]
    fn the_verify_prompt_names_the_mechanism() {
        let p = f("a.ts", 1, "Missing await", "important");
        let s = verify_prompt(
            &p,
            "1234567890",
            "abcdef0123",
            "acme/web-app",
            "/tmp/d.diff",
        );
        assert!(s.contains("Missing await\na --> b"));
        assert!(s.contains("The diff from 12345678 to abcdef01 is in /tmp/d.diff."));
        assert!(!s.contains("{{"));
    }
}
