//! SKILL.md's Step 4 with `--post`: the duplicate-review gate, the composed
//! GitHub-facing body (a model step: continuity, author refutations, the
//! template, the homosapiens pass), the report-fidelity gate, the footer,
//! `post-review` and the row patch. Nothing here posts unless the operator
//! passed `--post` and the gate reads `clear`; unattended, every other gate
//! value is "do not post".

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use tribunal_agent::{Agent, DispatchRequest};
use tribunal_context::check_report_fidelity::apply_fidelity_checks;
use tribunal_context::grounded_typecheck::remove_tree;
use tribunal_context::head_worktree::{build_head_worktree, parse_head_worktree};
use tribunal_context::ledger::LedgerEnv;
use tribunal_context::post_review::PostEnv;
use tribunal_context::{post_footer, post_review, review_record};
use tribunal_core::js;
use tribunal_core::lens::js_ext::to_js_string;
use tribunal_core::report::draft_comments_strip::{
    is_draft_heading, strip_draft_comments_from_body,
};

use crate::context::{RunArgs, Runtime};
use crate::needs_human::{needs_human_line, NeedsHuman};

/// Rounds of the fidelity gate's patch step before the review is posted
/// with a note naming what is still missing.
pub const FIDELITY_ROUNDS: usize = 3;

/// Dispatches of the compose step before the post is refused for want of a body.
pub const COMPOSE_ATTEMPTS: usize = 2;

/// What the post step did.
#[derive(Debug, Clone, PartialEq)]
pub enum PostOutcome {
    /// Not posted, and why.
    Held(String),
    /// Posted: the PR URL and the review state submitted.
    Posted { url: String, verdict: String },
}

/// The `post-review` flag for a harness verdict.
#[must_use]
pub fn review_flag(verdict: &str) -> Option<&'static str> {
    match verdict {
        "APPROVE" => Some("--approve"),
        "REQUEST CHANGES" => Some("--request-changes"),
        "COMMENT" => Some("--comment"),
        _ => None,
    }
}

/// The harness verdict a `tribunal post --verdict` value names.
#[must_use]
pub fn verdict_from_flag(value: &str) -> Option<&'static str> {
    match value {
        "approve" => Some("APPROVE"),
        "request-changes" => Some("REQUEST CHANGES"),
        "comment" => Some("COMMENT"),
        _ => None,
    }
}

/// How a post puts the run on the PR.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PostMode {
    /// A new review carrying the whole report.
    #[default]
    Full,
    /// A COMMENT carrying only what is new since the operator's standing
    /// review (`--delta`).
    Delta,
    /// The operator's standing review with its body replaced; GitHub keeps its
    /// state (`--edit-existing`).
    Edit,
}

/// What the operator answered at SKILL.md's Step 4 for a saved run.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PostChoice {
    /// Post although their own earlier review stands (`--over-own-review`).
    pub over_own_review: bool,
    /// Post the full review whatever the gate says (`--over-standing-review`).
    pub over_standing_review: bool,
    /// The review state they picked (`--verdict`); `None` keeps the run's.
    pub verdict: Option<&'static str>,
    pub mode: PostMode,
}

/// The duplicate-review gate's answer to `choice`: `Ok` with the line to log
/// when the post may go ahead, `Err` with why not.
///
/// # Errors
/// The gate holds this post.
pub fn gate_decision(metrics: &Value, choice: &PostChoice) -> Result<Option<&'static str>, String> {
    let gate = js::get(metrics, "priorOpenReviews")
        .and_then(|p| js::get(p, "gate"))
        .and_then(Value::as_str);
    let own = matches!(gate, Some("own-open-review" | "own-prior-review"));
    match choice.mode {
        PostMode::Delta | PostMode::Edit if !own => Err(format!(
            "the duplicate-review gate is {}, so there is no standing review of yours to {}",
            gate.unwrap_or("missing"),
            if choice.mode == PostMode::Delta {
                "post a delta against"
            } else {
                "edit"
            }
        )),
        PostMode::Delta => Ok(Some(
            "Posting what is new since your standing review, as asked",
        )),
        PostMode::Edit => Ok(Some("Editing your standing review, as asked")),
        PostMode::Full => match gate_hold(metrics) {
            None => Ok(None),
            Some(_) if choice.over_standing_review => Ok(Some(
                "Posting the full review over the standing review, as asked",
            )),
            Some(_) if gate == Some("own-prior-review") && choice.over_own_review => {
                Ok(Some("Posting over your own standing review, as asked"))
            }
            Some(why) => Err(why),
        },
    }
}

/// The duplicate-review gate: `None` when posting may go ahead.
#[must_use]
pub fn gate_hold(metrics: &Value) -> Option<String> {
    let gate = js::get(metrics, "priorOpenReviews").and_then(|p| js::get(p, "gate"));
    match gate.and_then(Value::as_str) {
        Some("clear") => None,
        Some(g) => Some(format!(
            "duplicate-review gate is {g}: a review by you already stands on this PR (or ownership is unknown), so nothing is posted unattended. Post by hand after comparing it with this report"
        )),
        None => Some("the metrics row carries no duplicate-review gate, so nothing is posted".into()),
    }
}

/// Appended to the steps that check a claim against code: a claim that
/// depends on another repo is read there, not reported as out of reach.
const CROSS_REPO_READ: &str = "When a claim depends on another repo, read it before saying it cannot be checked. The review profile (`.claude/review-profile.json` in this checkout) lists those repos as `crossRepoAnchors`, each with a `repo` and a `ref`: read the file with `gh api repos/<repo>/contents/<path>?ref=<ref>` (quote the URL), or search it with `gh search code`. Only say a claim is unchecked when that read failed or the repo is not listed.";

/// The last sentence of the template step: what the body says about its own
/// limits, in plain prose and in the review's voice.
/// The posted body's sections. The report's "Questions to review" never reach
/// the composer: [`posted_report`] removes them.
const SECTIONS: &str = "`### 🔴 Blocking`, `### 🟡 Should fix, not blocking`, `### 🟣 Pre-existing, not blocking` (the report's pre-existing code: problems in code this PR did not change, each worth a separate ticket rather than a change to this PR) and `### 🔵 Nits` (say when a nit did not go through the panel).";

/// Keeps each finding in the section the report gave it.
const SECTION_RULE: &str = "Keep each finding in the report's own section: only the report's Blocking items go under Blocking and only its Should fix items under Should fix. An item from the report's pre-existing or nits never moves up to Blocking or Should fix, whatever severity its text names.";

/// The panel's numbers mean nothing to the author and crowd out the finding:
/// a posted item read "Panel: refuteFraction 0.00 vs kill 0.45, one vote
/// NOT_REFUTED" after its explanation. What the votes said stays, in words.
const PANEL_RULE: &str = "Leave out how the review machinery scored a finding: refuteFraction, the kill threshold, vote counts, labels such as NOT_REFUTED or PRE_DECIDED, rank worths and the names of the review's stages. When a reason the panel gave helps the reader weigh the finding, say it in plain words on that item, for example that the behaviour predates this PR or that the failure needs a rare condition. A kill-reason category is not such a number and stays.";

const CLOSING_NOTE: &str = "Close the body with one short paragraph in plain prose, with no label or heading, saying what you read to check it (name any other repo and its ref) and what you did not check.";

/// The compose step's prompt.
#[must_use]
pub fn compose_prompt(pr: &str, repo: &str, head: &str, report: &Path, out: &Path) -> String {
    format!(
        "You are writing the GitHub-facing body of a code review of PR #{pr} in {repo}, reviewed at commit {head}. The tribunal report is the file {report}. Work through these steps in order and skip none.

1. Continuity. Run `gh pr view {pr} --repo {repo} --json reviews` and `gh api --paginate repos/{repo}/issues/{pr}/comments`. If either holds content, open the body with a short status section naming each earlier review or comment (author and date) and, for each of its Blocking or should-fix items, whether it is fixed, still open or disputed. Decide that from the code at {head} in this checkout, not from GitHub's review state and not from a commit message. {cross_repo}
2. Author refutations. For every reply by the PR author that dismisses or explains away a standing finding, check the claim against the code and say whether it is confirmed, refuted or narrower than claimed. Skip a claim an earlier review by the same reviewer already answered. The same rule on other repos applies here.
3. Template. Put what this review contributes under {sections} Each item: a short bold title, the exact `file:line`, then the explanation. Move out of Blocking anything whose own verified text calls it non-blocking. {section_rule} {panel} {closing}
4. Mentions. Use `@handle` only to address someone; a passing reference uses the bare handle.
5. Keep, exactly as in the report: every `(found by: ...)` annotation, every `also at:` location, every kill-reason category, every typecheck diagnostic, the `Verdict suggestion:` line, the `A person should review this PR:` line (when the report has one) and the whole `### Draft comments` section.
6. Run the homosapiens skill over the body in embedded mode (`homosapiens:homosapiens` when that plugin is installed, else `homosapiens`). If neither skill exists, write nothing and answer exactly NO-HOMOSAPIENS.

Write the final body to {out} with the Write tool, then answer with the single word DONE.",
        report = report.display(),
        out = out.display(),
        cross_repo = CROSS_REPO_READ,
        closing = CLOSING_NOTE,
        sections = SECTIONS,
        section_rule = SECTION_RULE,
        panel = PANEL_RULE,
    )
}

/// `prompt` with the note on where other repos are checked out, which
/// overrides [`CROSS_REPO_READ`]'s `gh api`. No note leaves it unchanged.
fn with_cross_repo_note(note: &str, prompt: String) -> String {
    if note.is_empty() {
        prompt
    } else if note.starts_with(PUBLIC_NOTE_START) {
        // On a public repository the composer reads no other repository, so
        // the instruction to read one goes.
        format!(
            "{note}\n\n{}",
            prompt.replace(CROSS_REPO_READ, NO_CROSS_REPO_READ)
        )
    } else {
        format!("{note}\n\n{prompt}")
    }
}

/// How [`crate::context::public_repo_note`] starts.
const PUBLIC_NOTE_START: &str = "PUBLIC REPOSITORY:";

/// [`CROSS_REPO_READ`]'s place on a public repository.
const NO_CROSS_REPO_READ: &str = "Read no other repository, as the note above says: a claim that depends on one is reported as unchecked.";

/// The compose prompt for [`PostMode::Edit`]: the full body, written to
/// replace the operator's own latest review, which step 1 must not report on.
#[must_use]
pub fn edit_prompt(pr: &str, repo: &str, head: &str, report: &Path, out: &Path) -> String {
    compose_prompt(pr, repo, head, report, out).replacen(
        "1. Continuity.",
        "0. This body replaces the operator's own most recent review on the PR (their login is what `gh api user --jq .login` prints). Leave that review out of step 1: it is the one being rewritten.\n1. Continuity.",
        1,
    )
}

/// The compose prompt for [`PostMode::Delta`]: a comment carrying only what
/// this run adds to the operator's standing review.
#[must_use]
pub fn delta_prompt(pr: &str, repo: &str, head: &str, report: &Path, out: &Path) -> String {
    format!(
        "You are writing a GitHub comment on PR #{pr} in {repo}, reviewed at commit {head}, that adds to a review the operator already has standing on it. The tribunal report is the file {report}. Work through these steps in order and skip none.

1. The standing review. Run `gh api user --jq .login` for the operator's login, then `gh pr view {pr} --repo {repo} --json reviews`, and take that login's most recent review. Open the comment with one line naming it, its state and its date, and saying this comment covers what is new since.
2. What is new. Compare the report's findings with that review, reading the code at {head} in this checkout. Keep a finding only when the review does not carry it, or carries it in a form this run changes: a new location, another severity, or now fixed. Say which of those applies to each finding you keep. When nothing is new, write the opening line and one sentence saying so. {cross_repo}
3. Author refutations. For every reply by the PR author since that review that dismisses or explains away one of its findings, check the claim against the code and say whether it is confirmed, refuted or narrower than claimed. The same rule on other repos applies here.
4. Template. Put the findings you keep under {sections} Each item: its bold title exactly as the report words it, the exact `file:line`, then the explanation. {section_rule} {panel} {closing}
5. Mentions. Use `@handle` only to address someone; a passing reference uses the bare handle.
6. Keep, exactly as in the report, for every finding you keep: its `(found by: ...)` annotation, its `also at:` locations, its kill-reason category and its typecheck diagnostic. Keep the whole `### Draft comments` section.
7. Run the homosapiens skill over the body in embedded mode (`homosapiens:homosapiens` when that plugin is installed, else `homosapiens`). If neither skill exists, write nothing and answer exactly NO-HOMOSAPIENS.

Write the final body to {out} with the Write tool, then answer with the single word DONE.",
        report = report.display(),
        out = out.display(),
        cross_repo = CROSS_REPO_READ,
        closing = CLOSING_NOTE,
        sections = SECTIONS,
        section_rule = SECTION_RULE,
        panel = PANEL_RULE,
    )
}

/// The compose step's answer read as the body, for a composer that answered
/// with the body instead of writing it to the file: markdown with at least one
/// heading, less a trailing `DONE` and a code fence around the whole answer.
/// Anything else (`DONE` alone, an explanation) is not a body.
#[must_use]
pub fn answer_as_body(answer: &str) -> Option<String> {
    let mut lines: Vec<&str> = answer.trim().lines().collect();
    while lines
        .last()
        .is_some_and(|l| l.trim().is_empty() || l.trim() == "DONE")
    {
        lines.pop();
    }
    if lines.len() >= 2
        && lines[0].trim_start().starts_with("```")
        && lines.last().is_some_and(|l| l.trim() == "```")
    {
        lines.remove(0);
        lines.pop();
    }
    let heading = |l: &&str| {
        let rest = l.trim_start_matches('#');
        (1..=6).contains(&(l.len() - rest.len())) && rest.starts_with(' ')
    };
    if !lines.iter().any(heading) {
        return None;
    }
    Some(format!("{}\n", lines.join("\n").trim()))
}

/// The findings a delta body carries, by their title. A delta leaves out what
/// the standing review already says, so only these must keep their
/// annotations; [`delta_prompt`] asks for the report's titles verbatim.
#[must_use]
pub fn findings_in_body(findings: &[Value], body: &str) -> Vec<Value> {
    let text = strip_draft_comments_from_body(body);
    findings
        .iter()
        .filter(|f| {
            js::get(f, "title")
                .and_then(Value::as_str)
                .is_some_and(|t| !t.is_empty() && text.contains(t))
        })
        .cloned()
        .collect()
}

/// The label every needs-human line carries, however the composer worded the rest.
const NEEDS_HUMAN_LABEL: &str = "a person should review this pr:";

/// Whether `line` starts with the needs-human label, after any list or quote
/// marker. Emphasis marks and case are ignored: the composer's style pass may
/// turn the bold label into prose (homosapiens rule 17), and a missed copy
/// would be posted next to the canonical one. A line that only quotes the
/// label further on, such as a finding about it, is not one.
fn carries_needs_human_label(line: &str) -> bool {
    line.chars()
        .filter(|c| !matches!(c, '*' | '_'))
        .collect::<String>()
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '+' | '>'))
        .to_ascii_lowercase()
        .starts_with(NEEDS_HUMAN_LABEL)
}

/// The body with the needs-human `line` under its `Verdict suggestion:` line,
/// or first when it has none. The composer is an LLM and may drop or reword
/// the line: the first body line carrying the label, bold or not, is replaced with `line`,
/// and any later one is dropped, so the body ends with exactly one canonical
/// copy. No `line` leaves the body unchanged.
#[must_use]
pub fn with_needs_human_kept(body: &str, line: Option<&str>) -> String {
    let Some(line) = line else {
        return body.to_owned();
    };
    if body.split('\n').any(carries_needs_human_label) {
        let mut placed = false;
        let mut out: Vec<&str> = Vec::new();
        for l in body.split('\n') {
            if !carries_needs_human_label(l) {
                out.push(l);
            } else if !placed {
                placed = true;
                out.push(line);
            }
        }
        return out.join("\n");
    }
    let lines: Vec<&str> = body.split('\n').collect();
    let verdict = lines.iter().position(|l| {
        l.trim_start_matches(['#', ' '])
            .starts_with("Verdict suggestion:")
    });
    match verdict {
        Some(i) => {
            let mut out: Vec<&str> = lines[..=i].to_vec();
            out.extend(["", line]);
            if lines.get(i + 1).is_some_and(|l| !l.trim().is_empty()) {
                out.push("");
            }
            out.extend(&lines[i + 1..]);
            out.join("\n")
        }
        None => format!("{line}\n\n{body}"),
    }
}

/// The body with `note` placed before its `### Draft comments` section, which
/// the post step turns into inline comments, or at its end when it has none.
#[must_use]
pub fn with_note(body: &str, note: &str) -> String {
    let lines: Vec<&str> = body.split('\n').collect();
    match lines.iter().position(|l| is_draft_heading(l)) {
        Some(i) => format!(
            "{}\n\n{note}\n\n{}",
            lines[..i].join("\n").trim_end(),
            lines[i..].join("\n")
        ),
        None => format!("{}\n\n{note}\n", body.trim_end()),
    }
}

/// What the fidelity checks find wrong with a posted body.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FidelityGaps {
    /// Items the body must carry, one line each.
    pub missing: Vec<String>,
    /// Unexamined wording to remove from a named finding, one line each.
    pub unexamined: Vec<String>,
}

impl FidelityGaps {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.missing.is_empty() && self.unexamined.is_empty()
    }

    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if !self.missing.is_empty() {
            parts.push(format!(
                "misses {} item(s): {}",
                self.missing.len(),
                self.missing.join("; ")
            ));
        }
        if !self.unexamined.is_empty() {
            parts.push(format!(
                "still calls {} finding(s) unexamined: {}",
                self.unexamined.len(),
                self.unexamined.join("; ")
            ));
        }
        parts.join(", and ")
    }

    /// The note appended to a body the patch rounds could not complete. A
    /// review held back for one missing annotation is lost to the pull
    /// request, so it is posted with the gap named instead.
    #[must_use]
    pub fn note(&self) -> String {
        let mut lines = vec![format!(
            "**Note:** after {FIDELITY_ROUNDS} attempts this review still differs from the run's report:"
        )];
        lines.extend(self.missing.iter().map(|m| format!("- missing: {m}")));
        lines.extend(
            self.unexamined
                .iter()
                .map(|u| format!("- called unexamined although its panel voted: {u}")),
        );
        lines.join("\n")
    }
}

fn bullets(items: &[String]) -> String {
    items
        .iter()
        .map(|m| format!("- {m}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The fidelity gate's patch prompt for one round.
#[must_use]
pub fn patch_prompt(body: &Path, gaps: &FidelityGaps) -> String {
    let mut parts = Vec::new();
    if !gaps.missing.is_empty() {
        parts.push(format!(
            "The review body in {} must carry these items and does not:\n{}\n\nEdit the file so each one appears, in the finding it belongs to.",
            body.display(),
            bullets(&gaps.missing)
        ));
    }
    if !gaps.unexamined.is_empty() {
        let lead = if gaps.missing.is_empty() {
            format!(
                "The review body in {} calls findings unexamined that the refutation panel examined:",
                body.display()
            )
        } else {
            "The body also calls findings unexamined that the refutation panel examined:".into()
        };
        parts.push(format!(
            "{lead}\n{}\n\nThe evidence gate only lowered each one's severity after its panel voted. In each of those findings, remove that wording and any other line saying no refuter examined it. Touch no other finding, and add no claim about the panel's votes that the finding does not already carry.",
            bullets(&gaps.unexamined)
        ));
    }
    format!(
        "{} Change nothing else, keep the `### Draft comments` section, and do not add a verdict banner or a footer. Answer with the single word DONE.",
        parts.join("\n\n")
    )
}

/// What the posted body gets wrong, from the arrays the fidelity checks
/// write: the four `*MissingFromReport` ones are items to add, and
/// `unexaminedWordingInReport` is wording to remove.
///
/// # Errors
/// The checks' own TypeError on a malformed finding.
pub fn fidelity_gaps(findings: &[Value], body: &str) -> Result<FidelityGaps, String> {
    let mut list = Value::Array(findings.to_vec());
    apply_fidelity_checks(&mut list, &strip_draft_comments_from_body(body))?;
    let mut out = FidelityGaps::default();
    for f in list.as_array().into_iter().flatten() {
        let title = js::get(f, "title")
            .and_then(Value::as_str)
            .unwrap_or("(untitled)");
        for m in js::get(f, "unexaminedWordingInReport")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            out.unexamined
                .push(format!("{title}: \"{}\"", to_js_string(Some(m))));
        }
        for (key, what) in [
            ("mergedLocationsMissingFromReport", "also at"),
            ("killReasonMissingFromReport", "kill reason"),
            ("mergedFromAnnotationMissingFromReport", "found by"),
            (
                "groundedDiagnosticMissingFromReport",
                "typecheck diagnostic",
            ),
        ] {
            for m in js::get(f, key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                out.missing
                    .push(format!("{title}: {what} {}", to_js_string(Some(m))));
            }
        }
    }
    Ok(out)
}

async fn ask<A: Agent>(
    agent: &A,
    label: &str,
    prompt: String,
    model: &str,
    effort: Option<&String>,
    cwd: &Path,
) -> Option<String> {
    let mut req = DispatchRequest::new(label, prompt, cwd);
    req.model = Some(model.to_owned());
    req.effort = effort.cloned();
    req.tools = ["Bash", "Read", "Write", "Edit", "Grep", "Glob", "Skill"]
        .map(str::to_owned)
        .to_vec();
    req.timeout = Duration::from_secs(30 * 60);
    req.inherit_settings = true;
    agent.run(&req).await.text().map(|t| js::trim(t).to_owned())
}

/// Everything the post step needs from the run.
#[derive(Debug, Clone)]
pub struct PostInput<'a> {
    pub metrics: &'a Value,
    pub report: &'a str,
    pub verdict: &'a str,
    pub head_sha: &'a str,
    pub repo: &'a str,
    /// Where other repos are checked out, when a conventions token cloned them.
    pub cross_repo_note: &'a str,
    /// Where the compose step reads code: the pinned checkout when there is one.
    pub cwd: &'a Path,
    pub effort: Option<&'a String>,
    /// SKILL.md's Step 4 answer: how to post, and whether the operator chose
    /// to post past the duplicate-review gate. The default is a full review
    /// that only a `clear` gate lets through.
    pub choice: PostChoice,
}

fn post_env(rt: &Runtime) -> PostEnv {
    PostEnv {
        cwd: rt.operator.cwd.clone(),
        tmp_dir: PathBuf::from(&rt.tmpdir),
    }
}

/// The operator's newest review on the PR, with the harness verdict its state
/// names, for [`PostMode::Edit`]: `post-review --overwrite` keeps the state,
/// so the recorded verdict is that one.
async fn standing_review(
    rt: &Runtime,
    pr: &str,
    repo: &str,
) -> Result<(String, &'static str), String> {
    let login = match rt.tools.gh(&["api", "user", "--jq", ".login"], None).await {
        Ok(out) if out.ok() && !out.stdout.trim().is_empty() => out.stdout.trim().to_owned(),
        Ok(out) => {
            return Err(format!(
                "cannot read your GitHub login: {}",
                out.stderr.trim()
            ))
        }
        Err(e) => return Err(format!("cannot run gh: {e}")),
    };
    let found = post_review::run(
        &["--pr", pr, "--repo", repo, "--find-review-id", &login].map(str::to_owned),
        &rt.tools,
        &post_env(rt),
    )
    .await;
    if found.code != 0 {
        return Err(format!(
            "no review of yours to edit: {}",
            found.stderr.trim()
        ));
    }
    let id = found.stdout.trim().to_owned();
    let endpoint = format!("repos/{repo}/pulls/{pr}/reviews/{id}");
    let state = match rt.tools.gh(&["api", &endpoint], None).await {
        Ok(out) if out.ok() => serde_json::from_str::<Value>(&out.stdout)
            .ok()
            .and_then(|v| {
                js::get(&v, "state")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }),
        Ok(out) => return Err(format!("cannot read review {id}: {}", out.stderr.trim())),
        Err(e) => return Err(format!("cannot run gh: {e}")),
    };
    let verdict = match state.as_deref() {
        Some("APPROVED") => "APPROVE",
        Some("CHANGES_REQUESTED") => "REQUEST CHANGES",
        Some("COMMENTED") => "COMMENT",
        s => {
            return Err(format!(
                "review {id} has state {s:?}, which no edit can keep"
            ))
        }
    };
    Ok((id, verdict))
}

/// How the report's section for `synthesis/questionsRule.txt` is titled.
const QUESTIONS_HEADING: &str = "Questions to review";

/// The level of a markdown heading line, `None` for any other line.
fn heading_level(line: &str) -> Option<usize> {
    let level = line.len() - line.trim_start_matches('#').len();
    ((1..=6).contains(&level) && line[level..].starts_with(' ')).then_some(level)
}

/// The metrics row's findings the fidelity gate holds the posted body to: all
/// but those the ranking moved to "Questions to review", which the body
/// leaves out.
#[must_use]
pub fn posted_findings(metrics: &Value) -> Vec<Value> {
    js::get(metrics, "findings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|f| {
            js::get(f, "placement").and_then(|p| js::get(p, "placement"))
                != Some(&Value::from(crate::questions::LOWER_PRIORITY))
        })
        .cloned()
        .collect()
}

/// How `coverage_report::typecheck_banner` opens for `DEGRADED_WRONG_REPO`.
const TYPECHECK_SETUP_BANNER: &str = "⚠️ **The typecheck did not run** (`DEGRADED_WRONG_REPO`).";

/// The report the posted body is composed from: the operator's report less
/// what only the operator acts on. The panel-off and sweep-off lines name a
/// command-line flag for whoever ran the review, and a suggestion to approve
/// reads as an approval on a review posted in another state. The typecheck
/// banner for `DEGRADED_WRONG_REPO` tells whoever ran the review to run it
/// from a checkout, which a reader of the pull request cannot act on; in CI
/// it was on every review. The "Questions to review" section goes too: those
/// findings were ranked below the report's bar, never block, and an author
/// reading the review got nothing to act on from them. The operator's own copy
/// of the report keeps all of them.
#[must_use]
pub fn posted_report(report: &str, posted_verdict: &str) -> String {
    use crate::synthesize::{
        PANEL_OFF_BY_DEFAULT, PANEL_OFF_BY_FLAG, SWEEP_OFF_BY_DEFAULT, SWEEP_OFF_BY_FLAG,
    };
    let operator_only = [
        PANEL_OFF_BY_DEFAULT,
        PANEL_OFF_BY_FLAG,
        SWEEP_OFF_BY_DEFAULT,
        SWEEP_OFF_BY_FLAG,
    ];
    let unposted_approval = |line: &str| {
        posted_verdict != "APPROVE"
            && line
                .trim_start_matches('#')
                .trim()
                .strip_prefix("Verdict suggestion:")
                .is_some_and(|v| v.trim() == "APPROVE")
    };
    let mut out: Vec<&str> = Vec::new();
    let mut skipping_below: Option<usize> = None;
    for line in report.lines() {
        let kept = line.trim();
        if let Some(level) = heading_level(kept) {
            if skipping_below.is_some_and(|s| level <= s) {
                skipping_below = None;
            }
            if kept[level..].trim_start().starts_with(QUESTIONS_HEADING) {
                skipping_below = Some(level);
            }
        }
        if skipping_below.is_some() {
            continue;
        }
        if operator_only.contains(&kept) || unposted_approval(line) {
            continue;
        }
        if kept.starts_with(TYPECHECK_SETUP_BANNER) {
            // The banner opens with a rule of its own: drop it with the banner.
            while out.last().is_some_and(|l| l.trim().is_empty()) {
                out.pop();
            }
            if out.last().is_some_and(|l| l.trim() == "---") {
                out.pop();
                while out.last().is_some_and(|l| l.trim().is_empty()) {
                    out.pop();
                }
            }
            continue;
        }
        if kept.is_empty() && out.last().is_some_and(|l| l.trim().is_empty()) {
            continue;
        }
        out.push(line);
    }
    let mut text = out.join("\n");
    if report.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// Step 4 for a run the operator asked to post.
#[allow(clippy::too_many_lines)]
pub async fn post_phase<A: Agent>(
    agent: &A,
    rt: &Runtime,
    args: &RunArgs,
    input: &PostInput<'_>,
    logs: &mut Vec<String>,
) -> PostOutcome {
    match gate_decision(input.metrics, &input.choice) {
        Ok(Some(line)) => logs.push(line.into()),
        Ok(None) => {}
        Err(why) => return PostOutcome::Held(why),
    }
    let mode = input.choice.mode;
    let (verdict, post_args): (&str, Vec<String>) = match mode {
        PostMode::Edit => match standing_review(rt, &args.pr, input.repo).await {
            Ok((id, verdict)) => (verdict, vec!["--overwrite".into(), id]),
            Err(why) => return PostOutcome::Held(why),
        },
        PostMode::Delta => ("COMMENT", vec!["--comment".into()]),
        PostMode::Full => match review_flag(input.verdict) {
            Some(flag) => (input.verdict, vec![flag.into()]),
            None => {
                return PostOutcome::Held(format!(
                    "no review state for verdict {:?}",
                    input.verdict
                ))
            }
        },
    };
    let dir = PathBuf::from(format!(
        "{}/tribunal-post-{}-{}",
        rt.tmpdir.trim_end_matches('/'),
        args.pr,
        std::process::id()
    ));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return PostOutcome::Held(format!("cannot create {}: {e}", dir.display()));
    }
    let report_file = dir.join("report.md");
    let body_file = dir.join("body.md");
    let footer_file = dir.join("footer.txt");
    if let Err(e) = std::fs::write(&report_file, posted_report(input.report, verdict)) {
        return PostOutcome::Held(format!("cannot write the report: {e}"));
    }

    let prompt = match mode {
        PostMode::Full => compose_prompt,
        PostMode::Delta => delta_prompt,
        PostMode::Edit => edit_prompt,
    };
    let compose = prompt(
        &args.pr,
        input.repo,
        input.head_sha,
        &report_file,
        &body_file,
    );
    let compose = with_cross_repo_note(input.cross_repo_note, compose);
    let mut composed = None;
    let mut answers = Vec::new();
    for attempt in 1..=COMPOSE_ATTEMPTS {
        let label = if attempt == 1 {
            "compose-post".to_owned()
        } else {
            format!("compose-post:{attempt}")
        };
        let answer = ask(
            agent,
            &label,
            compose.clone(),
            &args.review_model,
            input.effort,
            input.cwd,
        )
        .await;
        if answer.as_deref() == Some("NO-HOMOSAPIENS") {
            return PostOutcome::Held(
                "the homosapiens skill is not installed; install the homosapiens plugin before posting"
                    .into(),
            );
        }
        if let Ok(text) = std::fs::read_to_string(&body_file) {
            composed = Some(text);
            break;
        }
        // The patch rounds edit the file, so an answered body goes there first.
        if let Some(text) = answer.as_deref().and_then(answer_as_body) {
            if let Err(e) = std::fs::write(&body_file, &text) {
                return PostOutcome::Held(format!("cannot write the body: {e}"));
            }
            logs.push(format!(
                "{label} answered with the body instead of writing it; using that answer"
            ));
            composed = Some(text);
            break;
        }
        answers.push(answer);
    }
    let Some(mut body) = composed else {
        return PostOutcome::Held(format!(
            "the compose step wrote no body in {COMPOSE_ATTEMPTS} attempts (answers: {answers:?})"
        ));
    };

    let findings = posted_findings(input.metrics);
    let mut round = 0;
    loop {
        let checked = if mode == PostMode::Delta {
            findings_in_body(&findings, &body)
        } else {
            findings.clone()
        };
        let gaps = match fidelity_gaps(&checked, &body) {
            Ok(g) => g,
            Err(e) => return PostOutcome::Held(format!("the fidelity gate failed: {e}")),
        };
        if gaps.is_empty() {
            break;
        }
        if round == FIDELITY_ROUNDS {
            body = with_note(&body, &gaps.note());
            if let Err(e) = std::fs::write(&body_file, &body) {
                return PostOutcome::Held(format!("cannot write the body: {e}"));
            }
            logs.push(format!(
                "Fidelity gate: after {FIDELITY_ROUNDS} patch rounds the body still {}; posting it with a note",
                gaps.describe()
            ));
            break;
        }
        round += 1;
        let removing = if gaps.unexamined.is_empty() {
            String::new()
        } else {
            format!(" and {} unexamined marker(s)", gaps.unexamined.len())
        };
        logs.push(format!(
            "Fidelity gate round {round}: patching {} missing item(s){removing}",
            gaps.missing.len()
        ));
        ask(
            agent,
            &format!("patch-post:{round}"),
            patch_prompt(&body_file, &gaps),
            &args.review_model,
            input.effort,
            input.cwd,
        )
        .await;
        body = std::fs::read_to_string(&body_file).unwrap_or_default();
    }

    let line = NeedsHuman::from_value(js::get(input.metrics, "needsHuman").unwrap_or(&Value::Null))
        .and_then(|nh| needs_human_line(&nh));
    let kept = with_needs_human_kept(&body, line.as_deref());
    if kept != body {
        if let Err(e) = std::fs::write(&body_file, &kept) {
            return PostOutcome::Held(format!("cannot write the body: {e}"));
        }
        logs.push("The composed body dropped the needs-human line; put it back".into());
    }

    let ledger = LedgerEnv {
        home: rt.operator.home.clone(),
        cwd: rt.operator.cwd.to_string_lossy().into_owned(),
        data_dir: Some(rt.data_dir.to_string_lossy().into_owned()),
        project_dir: None,
        lock_wait: tribunal_context::ledger::lock_wait(),
    };
    let agent_count = js::get(input.metrics, "agentsActual")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let footer = post_footer::run(
        &[
            "--mode",
            "workflow",
            "--pr",
            args.pr.as_str(),
            "--head-sha",
            input.head_sha,
            "--agent-count",
            js::number_to_string(agent_count).as_str(),
        ]
        .map(str::to_owned),
        &ledger,
        SystemTime::now(),
        &rt.plugin_root.to_string_lossy(),
    );
    if footer.code != 0 {
        return PostOutcome::Held(format!("the footer was refused: {}", footer.stderr.trim()));
    }
    if let Err(e) = std::fs::write(&footer_file, &footer.stdout) {
        return PostOutcome::Held(format!("cannot write the footer: {e}"));
    }

    let mut post_argv = vec![
        "--pr".to_owned(),
        args.pr.clone(),
        "--repo".to_owned(),
        input.repo.to_owned(),
        "--report-file".to_owned(),
        body_file.to_string_lossy().into_owned(),
        "--footer-file".to_owned(),
        footer_file.to_string_lossy().into_owned(),
        // The review belongs to the commit it read, not to whatever head the
        // pull request has once the body is composed.
        "--commit".to_owned(),
        input.head_sha.to_owned(),
    ];
    post_argv.extend(post_args);
    let posted = post_review::run(&post_argv, &rt.tools, &post_env(rt)).await;
    if posted.code != 0 {
        return PostOutcome::Held(format!(
            "post-review failed (exit {}): {}",
            posted.code,
            posted.stderr.trim()
        ));
    }
    let url = posted.stdout.trim().to_owned();

    let record = review_record::run(
        &[
            "--pr",
            args.pr.as_str(),
            "--repo",
            input.repo,
            "--head-sha",
            input.head_sha,
            "--posted",
            "true",
            "--verdict",
            verdict,
            "--report-file",
            body_file.to_string_lossy().as_ref(),
        ]
        .map(str::to_owned),
        &ledger,
    );
    if record.code != 0 {
        logs.push(format!(
            "Posted, but the row patch failed: {}",
            record.stderr.trim()
        ));
    }
    let _ = std::fs::remove_dir_all(&dir);
    PostOutcome::Posted {
        url,
        verdict: verdict.to_owned(),
    }
}

/// `tribunal post --from <run.json>`: Step 4 for a run that finished without
/// posting. The PR must still be at the commit the run reviewed; the compose
/// step reads the code in a checkout pinned there, removed afterwards.
pub async fn post_saved_run<A: Agent>(
    agent: &A,
    rt: &Runtime,
    run: &Value,
    choice: PostChoice,
    review_model: &str,
    effort: Option<&String>,
    logs: &mut Vec<String>,
) -> PostOutcome {
    let Some(metrics) = js::get(run, "metrics").filter(|m| m.is_object()) else {
        return PostOutcome::Held("the run has no metrics row, so no footer can be built".into());
    };
    let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or("").to_owned();
    let report = text(js::get(run, "report"));
    let verdict = choice
        .verdict
        .map_or_else(|| text(js::get(run, "verdict")), str::to_owned);
    let repo = text(js::get(run, "repo"));
    let cross_repo_note = text(js::get(run, "crossRepoNote"));
    let head = text(js::get(metrics, "headSha"));
    let pr = js::get(metrics, "pr")
        .map(|p| to_js_string(Some(p)))
        .unwrap_or_default();
    if report.is_empty() || repo.is_empty() || head.is_empty() || pr.is_empty() {
        return PostOutcome::Held(
            "the run lacks its report, repo, PR number or head commit".into(),
        );
    }
    let live = rt
        .tools
        .gh(
            &[
                "pr",
                "view",
                &pr,
                "--repo",
                &repo,
                "--json",
                "headRefOid",
                "--jq",
                ".headRefOid",
            ],
            None,
        )
        .await;
    match live {
        Ok(out) if out.ok() && out.stdout.trim() == head => {}
        Ok(out) if out.ok() => {
            return PostOutcome::Held(format!(
            "the PR head is {} now, and the run reviewed {head}: review it again before posting",
            out.stdout.trim()
        ))
        }
        Ok(out) => {
            return PostOutcome::Held(format!("cannot read the PR head: {}", out.stderr.trim()))
        }
        Err(e) => return PostOutcome::Held(format!("cannot run gh: {e}")),
    }
    let built = build_head_worktree(
        &rt.tools,
        &head,
        &repo,
        &pr,
        Some(&rt.operator.cwd),
        &rt.tmpdir,
    )
    .await;
    let pin = parse_head_worktree(Some(&Value::String(built.trim().to_owned()))).ok();
    let pinned = pin.as_ref().and_then(|p| p.path.clone());
    let cwd = pinned
        .as_ref()
        .map_or_else(|| rt.operator.cwd.clone(), PathBuf::from);
    if pinned.is_none() {
        logs.push(format!(
            "No checkout pinned at {head}; the compose step reads {}",
            cwd.display()
        ));
    }
    let args = RunArgs {
        pr,
        repo: repo.clone(),
        review_model: review_model.to_owned(),
        post: true,
        ..RunArgs::default()
    };
    let input = PostInput {
        metrics,
        report: &report,
        verdict: &verdict,
        head_sha: &head,
        repo: &repo,
        cross_repo_note: &cross_repo_note,
        cwd: &cwd,
        effort,
        choice,
    };
    let outcome = post_phase(agent, rt, &args, &input, logs).await;
    if let (Some(path), Some(p)) = (pinned.as_deref(), pin.as_ref()) {
        remove_tree(&rt.tools, path, p.kind == "clone", &rt.operator.cwd).await;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_prompt_keeps_the_panel_numbers_out_of_the_body() {
        let (r, o) = (Path::new("r.md"), Path::new("o.md"));
        for p in [
            compose_prompt("1", "acme/web-app", "abc", r, o),
            edit_prompt("1", "acme/web-app", "abc", r, o),
            delta_prompt("1", "acme/web-app", "abc", r, o),
        ] {
            assert!(p.contains(PANEL_RULE), "{p}");
        }
    }

    #[test]
    fn a_question_merged_from_one_lens_needs_no_found_by() {
        let f = json!({
            "title": "Form logs a name on failure",
            "mergedFrom": ["scenario-question", "scenario-question", "scenario-question"],
        });
        let body = "### Questions to review (not counted toward the verdict)\n- Form logs a name on failure — `src/a.ts:89` (important) → QUESTION TO REVIEW";
        assert!(fidelity_gaps(&[f], body).unwrap().is_empty());
    }

    #[test]
    fn a_note_goes_before_the_draft_comments() {
        let gaps = FidelityGaps {
            missing: vec!["t: found by (found by:".into()],
            unexamined: vec![],
        };
        let note = gaps.note();
        assert!(
            note.contains("after 3 attempts") && note.contains("- missing: t: found by (found by:")
        );
        let body = "### Blocking\nNone.\n\n### Draft comments\n- src/a.ts:3 x\n";
        let out = with_note(body, &note);
        let at_note = out.find(&note).unwrap();
        assert!(at_note < out.find("### Draft comments").unwrap());
        assert!(!strip_draft_comments_from_body(&out).contains("src/a.ts:3"));
        assert!(strip_draft_comments_from_body(&out).contains(&note));
        assert_eq!(
            with_note("### Blocking\nNone.\n", "N"),
            "### Blocking\nNone.\n\nN\n"
        );
    }

    #[test]
    fn only_a_clear_gate_posts() {
        assert_eq!(
            gate_hold(&json!({"priorOpenReviews": {"gate": "clear"}})),
            None
        );
        for g in ["own-open-review", "own-prior-review", "unknown-viewer"] {
            assert!(gate_hold(&json!({"priorOpenReviews": {"gate": g}})).is_some());
        }
        assert!(gate_hold(&json!({})).is_some());
    }

    #[test]
    fn verdicts_map_to_review_flags() {
        assert_eq!(review_flag("REQUEST CHANGES"), Some("--request-changes"));
        assert_eq!(review_flag("APPROVE"), Some("--approve"));
        assert_eq!(review_flag("COMMENT"), Some("--comment"));
        assert_eq!(review_flag("Request changes"), None);
    }

    #[test]
    fn verdict_flags_name_the_harness_verdicts() {
        for v in ["approve", "request-changes", "comment"] {
            assert!(review_flag(verdict_from_flag(v).unwrap()).is_some(), "{v}");
        }
        assert_eq!(verdict_from_flag("REQUEST CHANGES"), None);
        assert_eq!(verdict_from_flag("reject"), None);
    }

    #[test]
    fn a_delta_body_carries_the_findings_whose_title_it_quotes() {
        let findings = [
            json!({"title": "Lost write"}),
            json!({"title": "Stale cache"}),
            json!({"title": ""}),
            json!({}),
        ];
        let body = "**Lost write** `a.ts:1`\n\n### Draft comments\n- Stale cache\n";
        assert_eq!(
            findings_in_body(&findings, body),
            [json!({"title": "Lost write"})]
        );
    }

    #[test]
    fn an_answer_with_a_heading_is_a_body_and_anything_else_is_not() {
        let body = "## Peer review: PR #7\n\n### 🔴 Blocking\nNone.\n";
        assert_eq!(answer_as_body(body).as_deref(), Some(body));
        assert_eq!(
            answer_as_body(&format!("{body}\nDONE")).as_deref(),
            Some(body)
        );
        assert_eq!(
            answer_as_body(&format!("```markdown\n{body}```\n\nDONE")).as_deref(),
            Some(body)
        );
        for not_a_body in [
            "",
            "DONE",
            "NO-HOMOSAPIENS",
            "I could not write the file.\nDONE",
            "#7 is ready\nDONE",
            "####### seven\ntext",
        ] {
            assert_eq!(answer_as_body(not_a_body), None, "{not_a_body:?}");
        }
    }

    #[test]
    fn on_a_public_repository_the_composer_is_not_told_to_read_other_repos() {
        let p = compose_prompt(
            "7",
            "acme/widgets",
            "abc",
            Path::new("r.md"),
            Path::new("o.md"),
        );
        assert!(p.contains(CROSS_REPO_READ));
        let note = crate::context::public_repo_note("acme/widgets", "");
        let out = with_cross_repo_note(&note, p);
        assert!(out.starts_with("PUBLIC REPOSITORY: acme/widgets"));
        assert!(!out.contains(CROSS_REPO_READ), "{out}");
        assert!(out.contains(NO_CROSS_REPO_READ));
    }

    #[test]
    fn the_cross_repo_note_leads_the_compose_prompt_only_when_there_is_one() {
        assert_eq!(with_cross_repo_note("", "P".into()), "P");
        assert_eq!(with_cross_repo_note("NOTE", "P".into()), "NOTE\n\nP");
    }

    #[test]
    fn the_edit_prompt_leaves_the_review_it_replaces_out_of_continuity() {
        let p = edit_prompt("7", "o/r", "abc", Path::new("r.md"), Path::new("b.md"));
        let step0 = p.find("0. This body replaces").unwrap();
        assert!(step0 < p.find("1. Continuity.").unwrap());
        assert!(p.contains("Write the final body to b.md with the Write tool"));
    }

    fn prompts() -> [String; 3] {
        let (r, o) = (Path::new("r.md"), Path::new("b.md"));
        [
            compose_prompt("7", "o/r", "abc", r, o),
            edit_prompt("7", "o/r", "abc", r, o),
            delta_prompt("7", "o/r", "abc", r, o),
        ]
    }

    #[test]
    fn no_prompt_calls_the_report_a_harness_report() {
        for p in prompts() {
            assert!(p.contains("The tribunal report is the file r.md"), "{p}");
            assert!(!p.contains("harness"), "{p}");
        }
    }

    #[test]
    fn the_prompts_send_the_composer_to_other_repos_before_calling_a_claim_unchecked() {
        for p in prompts() {
            assert!(p.contains("`crossRepoAnchors`"), "{p}");
            assert!(
                p.contains("gh api repos/<repo>/contents/<path>?ref=<ref>"),
                "{p}"
            );
            assert_eq!(
                p.matches("read it before saying it cannot be checked")
                    .count(),
                1
            );
            assert_eq!(
                p.matches("The same rule on other repos applies here.")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn the_prompts_ask_for_a_plain_closing_paragraph_and_no_format() {
        for p in prompts() {
            assert!(p.contains("with no label or heading"), "{p}");
            assert!(p.contains("name any other repo and its ref"), "{p}");
            assert!(!p.contains("Not verified"), "{p}");
        }
    }
}
