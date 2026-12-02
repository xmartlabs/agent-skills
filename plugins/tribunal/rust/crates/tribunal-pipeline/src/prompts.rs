//! What a reviewer or refuter is told about the diff and the checkout, and the
//! full text a lens is dispatched with. Ports `diffBody`, `scopedDiffBody`,
//! the diff tails and `lensDiffBlockFor` from the workflow's Context phase.

use serde_json::{json, Value};
use tribunal_context::head_worktree::pinned_checkout_block;
use tribunal_core::lens::lens_prompt::lens_prompt;
use tribunal_core::profile::conventions_channel::ConventionsChannel;

use crate::context::LensMode;

/// The workflow's `SCOPE_CLAUDE_RECIPIENTS`. While it is false every lens and
/// refuter reads the whole patch, so the sectioned branch of `scopedDiffBody`
/// is not ported; `tests/diff_prompts.rs` fails if the workflow flips it.
pub const SCOPE_CLAUDE_RECIPIENTS: bool = false;

pub const SELF_FETCH_INSTRUCTION: &str = r#"Fetch the diff yourself per your own "PR number provided" scope rule (gh pr view, gh pr diff)."#;

/// `repo.replace(/[^A-Za-z0-9]+/g, "-")`.
pub(crate) fn repo_slug(repo: &str) -> String {
    let mut slug = String::new();
    let mut in_run = false;
    for c in repo.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
            in_run = false;
        } else if !in_run {
            slug.push('-');
            in_run = true;
        }
    }
    slug
}

fn run_file(tmpdir: &str, kind: &str, repo: &str, pr_number: &str) -> String {
    format!(
        "{tmpdir}/tribunal-{kind}-{}-{pr_number}.md",
        repo_slug(repo)
    )
}

/// `METHODOLOGY_PATH`: where the run's assembled methodology lives.
#[must_use]
pub fn methodology_path(repo: &str, pr_number: &str) -> String {
    run_file(
        &tribunal_context::proc::fallback_tmpdir(),
        "methodology",
        repo,
        pr_number,
    )
}

/// Where load-conventions writes the run's convention file, beside the
/// methodology.
#[must_use]
pub fn conventions_path(repo: &str, pr_number: &str) -> String {
    run_file(
        &tribunal_context::proc::fallback_tmpdir(),
        "conventions",
        repo,
        pr_number,
    )
}

#[must_use]
pub fn methodology_line(path: &str) -> String {
    format!("METHODOLOGY FILE: {path}")
}

/// Counters behind the metrics row's `diffExposure`, counted where a block
/// is actually placed in a prompt.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiffExposure {
    pub lens_receivers: u32,
    pub refuter_receivers: u32,
    pub sectioned_receivers: u32,
    pub full_diff_receivers: u32,
    pub delivered_bytes: f64,
}

/// How this run hands the diff out: by path when fetch-pr wrote one, else
/// each agent fetches it.
#[derive(Debug, Clone, PartialEq)]
pub struct DiffDelivery {
    pub diff_path: Option<String>,
    /// `prContext.diffBytes` when it is a number.
    pub diff_bytes: Option<f64>,
    /// `headPin` as the workflow holds it: `{path, kind, ok}`.
    pub head_pin: Value,
    /// `prContext.headRefOid`.
    pub head_sha: Option<Value>,
}

/// `diff` without the sections of `drop`, matched on the post-image path
/// of each `diff --git` header. A header it cannot parse keeps its section.
#[must_use]
pub fn diff_without_files(diff: &str, drop: &[String]) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut keep = true;
    for line in diff.split('\n') {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            keep = rest
                .rfind(" b/")
                .map(|i| &rest[i + 3..])
                .is_none_or(|path| !drop.iter().any(|d| d == path));
        }
        if keep {
            out.push(line);
        }
    }
    out.join("\n")
}

impl DiffDelivery {
    /// `diffBody(tail)`.
    #[must_use]
    pub fn diff_body(&self, tail: &str) -> String {
        match &self.diff_path {
            Some(p) => format!("The full PR diff has already been fetched to {p} — read that file instead of re-running gh pr view / gh pr diff. It is the authoritative copy of this PR's changes.\n{tail}"),
            None => format!("{SELF_FETCH_INSTRUCTION}\n{tail}"),
        }
    }

    fn full_diff_bytes(&self) -> f64 {
        match (&self.diff_path, self.diff_bytes) {
            (Some(_), Some(b)) => b,
            _ => 0.0,
        }
    }

    fn scoped_diff_body(&self, tail: &str, exposure: &mut DiffExposure) -> String {
        exposure.full_diff_receivers += 1;
        exposure.delivered_bytes += self.full_diff_bytes();
        self.diff_body(tail)
    }

    /// # Errors
    /// Where printing the pin or the sha throws in JavaScript.
    pub fn pinned_block(&self) -> Result<String, String> {
        pinned_checkout_block(Some(&self.head_pin), self.head_sha.as_ref())
    }

    /// `lensDiffBlockFor(files)`.
    ///
    /// # Errors
    /// As [`DiffDelivery::pinned_block`].
    pub fn lens_diff_block(&self, exposure: &mut DiffExposure) -> Result<String, String> {
        exposure.lens_receivers += 1;
        let tail = format!(
            "{} Any read BEYOND the diff — surrounding code, call sites, sibling surfaces — belongs there.",
            self.pinned_block()?
        );
        Ok(self.scoped_diff_body(&tail, exposure))
    }

    /// The diff block of a lens whose system prompt carries the diff
    /// (`lens_system_prompt` with a diff), counted like any full-diff
    /// receiver.
    ///
    /// # Errors
    /// As [`DiffDelivery::pinned_block`].
    pub fn lens_diff_block_in_system_prompt(
        &self,
        exposure: &mut DiffExposure,
    ) -> Result<String, String> {
        exposure.lens_receivers += 1;
        exposure.full_diff_receivers += 1;
        exposure.delivered_bytes += self.full_diff_bytes();
        Ok(format!(
            "The full PR diff is part of your system prompt, under the `# DIFF` heading. It is the authoritative copy of this PR's changes: do not fetch it again with gh pr view / gh pr diff and do not look for it in a file.\n{} Any read BEYOND the diff \u{2014} surrounding code, call sites, sibling surfaces \u{2014} belongs there.",
            self.pinned_block()?
        ))
    }

    /// `refuterDiffBlockFor(findings)`.
    ///
    /// # Errors
    /// As [`DiffDelivery::pinned_block`].
    pub fn refuter_diff_block(&self, exposure: &mut DiffExposure) -> Result<String, String> {
        exposure.refuter_receivers += 1;
        let tail = format!(
            "{} Read the surrounding code and call sites there to check whether the claim actually bites — the diff alone is not enough to confirm or refute it.",
            self.pinned_block()?
        );
        Ok(self.scoped_diff_body(&tail, exposure))
    }
}

/// The per-lens inputs of `lensPrompt`.
pub struct LensPromptInput<'a> {
    pub pr_number: &'a Value,
    pub repo: &'a str,
    pub jira_ticket: Option<&'a Value>,
    pub context_block: &'a str,
    pub dependents: &'a str,
    pub high_risk_surface: Option<&'a Value>,
    pub focus: &'a Value,
    pub files: Option<&'a [String]>,
}

/// Where a lens finds the methodology and the repo's conventions.
pub enum LensReference<'a> {
    /// Both are files the lens reads itself: the methodology line, the
    /// conventions line under it, then `lensPrompt`.
    Paths {
        methodology_line: &'a str,
        conventions: &'a ConventionsChannel,
    },
    /// Both are already in the lens's system prompt (`lens_system_prompt`),
    /// which every lens of a run shares, so the model cache is written once.
    Shared,
    /// As `Shared`, and the PR diff is in the system prompt too, under a
    /// `# DIFF` heading, so the lens does not read it from a file.
    SharedWithDiff,
}

/// `--lens-mode plain`: the system prompt of the one plain lens. It carries no
/// methodology, so the lens reviews the way a single plain agent does. It
/// replaces the lens agent's own body, so it repeats that body's read-only
/// rule: without it nothing stops the lens from running a repo's tests, which
/// in an end-to-end suite can write to a real environment.
pub const PLAIN_LENS_SYSTEM: &str = "You review pull requests for defects.\n\nUse the shell for reading and nothing else. You are a reviewer, not an editor: do not write, move or delete files, do not change branches or the checkout's state, and do not run the project's build, tests or migrations.";

/// The plain lens's system prompt with the repo's conventions, when it has
/// any: they are the profile's rules, which the methodology lenses carry in
/// the same place.
#[must_use]
pub fn plain_lens_system(conventions: Option<&str>) -> String {
    match conventions {
        Some(c) if !c.trim().is_empty() => format!(
            "{PLAIN_LENS_SYSTEM}\n\nThe repository's review conventions follow. A change that breaks one of them is a defect to report.\n\n# CONVENTIONS\n\n{c}\n"
        ),
        _ => PLAIN_LENS_SYSTEM.to_owned(),
    }
}

/// How a unit reads the code: few turns, small outputs.
pub const UNIT_METHOD: &str = "How to read: start from the head files below, which are already in this prompt. When you need more, batch independent tool calls in one turn (several Read or Grep calls at once), prefer Read with a line range or Grep over printing a whole file with `cat`, and never print more than about 30 KB in one Bash call.";

/// The parts of the units' system text, in the order it carries them.
pub struct UnitsSystem<'a> {
    pub profile: &'a Value,
    /// [`unit_prompt_head`]: the pull request, the cross-repo note, the
    /// context and the diff.
    pub head: &'a str,
    /// [`crate::units::ContextPack::text`].
    pub pack: &'a str,
}

/// The units' system text, the same bytes for the warm-up and every unit:
/// the plain lens's read-only rule, the profile's `foci` as a short list of
/// what matters in this repository, how to read, the pull request and its
/// diff, the checklist and the head files. A unit's own request then holds
/// only the unit and the rule files that apply to it.
#[must_use]
pub fn units_system(parts: &UnitsSystem) -> String {
    let foci: Vec<String> = parts
        .profile
        .get("foci")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(|f| format!("- {f}"))
        .collect();
    let mut out = PLAIN_LENS_SYSTEM.to_owned();
    if !foci.is_empty() {
        out.push_str(&format!(
            "\n\nWhat matters in this repository:\n{}",
            foci.join("\n")
        ));
    }
    out.push_str(&format!(
        "\n\n{UNIT_METHOD}\n\n{}{UNIT_CHECKLIST}",
        parts.head
    ));
    if !parts.pack.is_empty() {
        out.push_str(&format!("\n\n{}", parts.pack));
    }
    out
}

/// The blocks of a conventions file (as load-conventions renders it) that a
/// unit reads: rules scoped by a `paths:` frontmatter to a file this PR
/// changes. Rules that always apply, every `CLAUDE.md` and the other
/// repositories' sources are left out. Each block keeps its markers.
#[must_use]
pub fn scoped_rules(conventions: &str) -> Vec<(String, String)> {
    const OPEN: &str = "===== FILE: ";
    let mut out = Vec::new();
    let mut rest = conventions;
    while let Some(start) = rest.find(OPEN) {
        let block = &rest[start..];
        let header_end = block.find('\n').unwrap_or(block.len());
        let header = &block[OPEN.len()..header_end];
        let Some((path, why)) = header.split_once(" (") else {
            rest = &block[header_end..];
            continue;
        };
        let close = format!("===== END FILE: {path} =====");
        let Some(end) = block.find(&close) else {
            break;
        };
        let scoped = why.starts_with("applies because this PR changes");
        let claude_md = path.rsplit('/').next() == Some("CLAUDE.md");
        if scoped && !claude_md {
            out.push((path.to_owned(), block[..end + close.len()].to_owned()));
        }
        rest = &block[end + close.len()..];
    }
    out
}

/// [`scoped_rules`] with each rule's `paths:` globs, read from the
/// frontmatter the block carries. A rule whose globs cannot be read is left
/// out.
#[must_use]
pub fn rule_scopes(conventions: &str) -> Vec<(String, Vec<String>)> {
    scoped_rules(conventions)
        .into_iter()
        .filter_map(|(path, block)| {
            let body = block.split_once('\n').map_or("", |(_, b)| b);
            let globs = tribunal_context::load_conventions::scope_of(body).ok()??;
            Some((path, globs))
        })
        .collect()
}

/// The rules among `scopes` whose globs match any of `files`, in order.
#[must_use]
pub fn rules_for(scopes: &[(String, Vec<String>)], files: &[&str]) -> Vec<String> {
    scopes
        .iter()
        .filter(|(_, globs)| {
            globs.iter().any(|g| {
                tribunal_context::load_conventions::Glob::compile(g)
                    .is_ok_and(|re| files.iter().any(|f| re.test(f)))
            })
        })
        .map(|(path, _)| path.clone())
        .collect()
}

/// Largest PR, in changed lines (`rc.plan.churn`, before any split), that
/// `--lens-mode auto` gives the plain lens. Chosen by the operator on 2026-12-01.
pub const PLAIN_LENS_MAX_LINES: f64 = 400.0;

/// The mode `--lens-mode auto` picks for a PR of `lines` changed lines.
#[must_use]
pub fn auto_lens_mode(lines: f64) -> LensMode {
    if lines <= PLAIN_LENS_MAX_LINES {
        LensMode::Plain
    } else {
        LensMode::Methodology
    }
}

/// How much of the PR description the plain lens is given.
pub const PLAIN_LENS_DESCRIPTION_CHARS: usize = 4000;

/// The plain lens's `<context>`: the PR's title and description, and no
/// thread decisions.
#[must_use]
pub fn plain_lens_context(title: &str, description: &str) -> String {
    let description: String = description
        .chars()
        .take(PLAIN_LENS_DESCRIPTION_CHARS)
        .collect();
    format!("Title: {title}\n\nDescription:\n{description}\n\n")
}

/// `--lens-mode plain`: the one lens's request. The six-line review a single
/// plain agent was given in the 2026-11-30 baseline, with tests in its scope
/// and `verifiedBy` asked for the findings the evidence gate reads.
#[must_use]
pub fn plain_lens_prompt(pr: &Value, repo: &str, context_block: &str, diff_block: &str) -> String {
    format!(
        "Review pull request #{pr} of {repo}. The working directory is the repository at the pull request's head commit.\n\n<context>\n{context_block}\n</context>\n\n<diff>\n{diff_block}\n</diff>\n\nFind the defects this pull request introduces or exposes: behaviour a user or caller can reach that is wrong, crashes, data loss, security holes, broken contracts with callers or with the libraries it uses, missing handling of inputs or states, tests that cannot fail for the regression they name. Read whatever code you need, in the diff and outside it. Do not report style or naming.\n\nReport every defect you find with its file, its line at the head commit, a short title, a severity (critical, important or nit) and a description that says the input or state, what happens, and why. For an important or critical defect, also give verifiedBy: the code its claim depends on, as {{file, line, quote}} entries, and isBehaviorChanging: true if, when real, it changes what a caller, user, stored row or job observes, false for style, docs, logging-only or test-only."
    )
}

/// `--lens-mode units`: the checklist every unit is put through, answered from
/// the code. Reported in the plain lens's findings schema.
pub const UNIT_CHECKLIST: &str = "Answer this checklist for the unit from the code, quoting it:\n\
a. What behaviour the test's title (or the helper's doc) says it proves.\n\
b. Which wait and which assertion prove it, and whether they would still pass if that behaviour were broken: something that exists before the behaviour, an assertion that cannot fail, a filter that accepts other records, a poll satisfied by an earlier attempt's state.\n\
c. What it writes to a shared environment, what guards which environment it runs in, and what a failing or retried run leaves behind.\n\
d. Which values reach traces, logs, annotations or reports that CI uploads. Follow every login, fill or request helper the unit or its hooks call down to what it types or sends (passwords, tokens, keys): when the Playwright config keeps traces in CI, a secret typed inside the traced test context is recorded in the trace.\n\
e. What a retry or re-run reuses from an earlier attempt, and whether that can make it pass or fail wrongly.\n\n\
Report only defects: places where an answer shows the unit can pass while the behaviour is broken, can fail for the wrong reason, harms a shared environment or leaks a secret. Do not report what is fine.\n\
For every defect, first give verifiedBy: the code its claim depends on, as {file, line, quote} entries, each quote copied word for word from the head commit and at least 10 characters long. An important or critical defect with no verifiedBy entry cannot block the merge; a nit may leave the list empty. Then give isBehaviorChanging: true if, when real, it changes what the test proves or what it leaves in a shared environment, false for style, docs or logging only.\n\
Anchor each defect where the code that causes it lives: when the cause is in a shared helper, fixture or page object, give that file and line, not the test's call site. Give each defect its file, its line at the head commit, a short title, a severity (critical, important or nit) and a description that starts with the check letter it came from (a to e) and says the input or state, what happens, and why. Return an empty list when nothing is wrong.";

/// The sentence a unit's prompt adds after the cross-repo checkouts.
pub const UNIT_APPLICATION_NOTE: &str = "The checkouts above are the application the tests in this repository run against: read them to check what the application actually does.";

/// The run's cross-repo note as a unit reads it: with [`UNIT_APPLICATION_NOTE`]
/// when there are checkouts.
#[must_use]
pub fn unit_anchor_note(cross_repo_note: &str, checkouts: usize) -> String {
    if checkouts == 0 || cross_repo_note.is_empty() {
        cross_repo_note.to_owned()
    } else {
        format!("{cross_repo_note}\n{UNIT_APPLICATION_NOTE}")
    }
}

/// `--lens-mode units`: one unit's request. Everything the units share is in
/// their system text ([`units_system`]); the request names the unit.
#[must_use]
pub fn unit_prompt(unit: &crate::units::Unit, rules: &[String]) -> String {
    let scope = match unit.kind {
        crate::units::UnitKind::Helper
        | crate::units::UnitKind::Config
        | crate::units::UnitKind::SpecSetup => INFRA_SCOPE,
        _ => "Read the unit's code and every helper, fixture, page object and config it reaches, at the head commit, and judge it as a test: does it prove what it claims, safely?",
    };
    format!(
        "<unit>\n{} `{}` in {}, lines {}-{}.\nPicked because {}.\n</unit>\n\n{}{scope}\n\n{UNIT_ASK}",
        unit.kind.as_str(),
        unit.name,
        unit.file,
        unit.start_line,
        unit.end_line,
        unit.reason,
        rule_refs(rules),
    )
}

/// The lines that point a unit to the rule files that apply to it, empty
/// without any.
fn rule_refs(rules: &[String]) -> String {
    if rules.is_empty() {
        return String::new();
    }
    let listed: Vec<String> = rules.iter().map(|r| format!("- {r}")).collect();
    format!(
        "The repository's convention rules for this unit's files, as its base branch has them:\n{}\nRead the ones that bear on this unit before answering the checklist.\n\n",
        listed.join("\n")
    )
}

/// What closes a unit's request: the checklist itself is in the system text.
const UNIT_ASK: &str =
    "Answer the checklist in your instructions for this unit and report its defects.";

const INFRA_SCOPE: &str = "Read the changed code and its callers at the head commit. Treat it as infrastructure every test that uses it depends on; for check a, take its name, its doc comment or the way callers rely on it as the claim it must live up to.";

/// The pull request part of the units' system text: what it is, the
/// cross-repo note, the context and the diff.
#[must_use]
pub fn unit_prompt_head(
    pr: &Value,
    repo: &str,
    context_block: &str,
    diff_block: &str,
    anchor_note: &str,
) -> String {
    let note = if anchor_note.is_empty() {
        String::new()
    } else {
        format!("{anchor_note}\n\n")
    };
    format!(
        "You review one unit at a time of pull request #{pr} of {repo}, an end-to-end test repository. The working directory is the repository at the pull request's head commit. Do not run the tests: they can write to real shared environments.\n\n{note}<context>\n{context_block}\n</context>\n\n<diff>\n{diff_block}\n</diff>\n\n"
    )
}

/// `--lens-mode units`: the one request for all of a run's changed helper
/// files, or all its config files, each listed with its lines and why it was
/// picked.
#[must_use]
pub fn unit_group_prompt(units: &[&crate::units::Unit], rules: &[String]) -> String {
    let listed: Vec<String> = units
        .iter()
        .map(|u| {
            format!(
                "- `{}`, lines {}-{}: {}",
                u.file, u.start_line, u.end_line, u.reason
            )
        })
        .collect();
    let what = if units
        .first()
        .is_some_and(|u| u.kind == crate::units::UnitKind::Helper)
    {
        "helper"
    } else {
        "config"
    };
    format!(
        "<unit>\nThe changed {what} files of this pull request, reviewed together:\n{}\n</unit>\n\n{}{INFRA_SCOPE} Answer the checklist in your instructions for each file, and give each defect the file it is in.",
        listed.join("\n"),
        rule_refs(rules),
    )
}

/// The line a lens carries instead of the two file lines when the reference
/// text is part of its system prompt.
pub const SHARED_REFERENCE_NOTICE: &str = "REFERENCE: the review methodology, and the repo's conventions when it has any, are part of your system prompt. Do not read the methodology or conventions files.";

/// The system prompt every lens of a run shares: the agent's own text, then
/// the methodology, then the conventions when the repo has them, then the PR
/// diff when it fits. It must be the same bytes for each lens, because the
/// model cache is keyed on it.
#[must_use]
pub fn lens_system_prompt(
    agent_body: &str,
    methodology: &str,
    conventions: Option<&str>,
    diff: Option<&str>,
) -> String {
    let mut out = format!("{agent_body}\n\n# METHODOLOGY\n\n{methodology}\n");
    if let Some(c) = conventions {
        out.push_str(&format!("\n# CONVENTIONS\n\n{c}\n"));
    }
    if let Some(d) = diff {
        out.push_str(&format!("\n# DIFF\n\n{d}\n"));
    }
    out
}

/// The whole prompt a lens is dispatched with: its reference lines, then
/// `lensPrompt`.
///
/// # Errors
/// Where the JavaScript would throw building it.
pub fn lens_dispatch_prompt(
    input: &LensPromptInput,
    delivery: &DiffDelivery,
    reference: &LensReference,
    exposure: &mut DiffExposure,
) -> Result<String, String> {
    let mut p = json!({
        "prNumber": input.pr_number,
        "repo": input.repo,
        "diffBlock": match reference {
            LensReference::SharedWithDiff => delivery.lens_diff_block_in_system_prompt(exposure)?,
            _ => delivery.lens_diff_block(exposure)?,
        },
        "contextBlock": input.context_block,
        "dependents": input.dependents,
        "focus": input.focus,
        "files": input.files,
    });
    if let Some(j) = input.jira_ticket {
        p["jiraTicket"] = j.clone();
    }
    if let Some(h) = input.high_risk_surface {
        p["highRiskSurface"] = h.clone();
    }
    let body = lens_prompt(&p)?;
    Ok(match reference {
        LensReference::Paths {
            methodology_line,
            conventions,
        } => conventions.reviewer_prompt(methodology_line, &body),
        LensReference::Shared | LensReference::SharedWithDiff => {
            format!("{SHARED_REFERENCE_NOTICE}\n\n{body}")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plain_lens_asks_for_the_light_fields_tests_and_verified_by() {
        let p = plain_lens_prompt(&json!(7), "acme/widgets", "Title: x", "DIFF HERE");
        assert!(p.contains(
            "missing handling of inputs or states, tests that cannot fail for the regression they name."
        ));
        assert!(p.contains("Report every defect you find with its file, its line at the head commit, a short title, a severity (critical, important or nit) and a description that says the input or state, what happens, and why. For an important or critical defect, also give verifiedBy: the code its claim depends on, as {file, line, quote} entries, and isBehaviorChanging: true if, when real, it changes what a caller, user, stored row or job observes, false for style, docs, logging-only or test-only."));
        for gone in [
            "touchesHighRiskSurface",
            "confidence",
            "mechanicalClaim",
            "evidence",
        ] {
            assert!(!p.contains(gone), "{gone}");
        }
        assert!(p.contains("DIFF HERE") && p.contains("<context>\nTitle: x\n</context>"));
        assert!(!p.contains("METHODOLOGY") && !PLAIN_LENS_SYSTEM.contains("METHODOLOGY"));
    }

    #[test]
    fn the_plain_lens_schema_is_the_light_fields_plus_optional_verified_by_and_behaviour_flag() {
        let s = crate::schemas::plain_lens_findings();
        let item = &s["properties"]["findings"]["items"];
        assert_eq!(
            item["required"],
            json!(["file", "title", "severity", "description"])
        );
        let props: Vec<&String> = item["properties"].as_object().unwrap().keys().collect();
        assert_eq!(
            props,
            [
                "file",
                "line",
                "title",
                "severity",
                "description",
                "verifiedBy",
                "isBehaviorChanging"
            ]
        );
        assert_eq!(
            item["properties"]["verifiedBy"]["items"]["properties"],
            json!({"file": {"type": "string"}, "line": {"type": "number"}, "quote": {"type": "string"}})
        );
        let runtime = crate::schemas::plain_lens_findings_with_runtime_claim();
        assert!(
            runtime["properties"]["findings"]["items"]["properties"]["runtimeClaim"].is_object()
        );
    }

    #[test]
    fn the_plain_context_is_the_title_and_the_description_cut_at_4000_chars() {
        assert_eq!(
            plain_lens_context("Fix the widget", "Closes the gap."),
            "Title: Fix the widget\n\nDescription:\nCloses the gap.\n\n"
        );
        let long = format!("{}{}", "é".repeat(PLAIN_LENS_DESCRIPTION_CHARS), "TAIL");
        let c = plain_lens_context("t", &long);
        assert!(c.starts_with("Title: t\n\nDescription:\n"));
        assert!(!c.contains("TAIL"));
        assert_eq!(c.matches('é').count(), PLAIN_LENS_DESCRIPTION_CHARS);
    }

    #[test]
    fn auto_gives_the_plain_lens_up_to_400_lines() {
        assert_eq!(auto_lens_mode(0.0), LensMode::Plain);
        assert_eq!(auto_lens_mode(400.0), LensMode::Plain);
        assert_eq!(auto_lens_mode(401.0), LensMode::Methodology);
    }

    #[test]
    fn the_plain_lens_system_keeps_the_read_only_rule_with_or_without_conventions() {
        for s in [
            plain_lens_system(None),
            plain_lens_system(Some("Use the repository's logger.")),
        ] {
            assert!(
                s.contains("do not run the project's build, tests or migrations"),
                "{s}"
            );
            assert!(
                s.contains("Use the shell for reading and nothing else"),
                "{s}"
            );
        }
    }

    fn unit(kind: crate::units::UnitKind) -> crate::units::Unit {
        crate::units::Unit {
            file: "src/widgets.spec.ts".into(),
            name: "Widgets > creates a widget".into(),
            kind,
            start_line: 9,
            end_line: 12,
            reason: "its own lines changed".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        }
    }

    #[test]
    fn a_unit_request_holds_only_the_unit_and_its_scope() {
        use crate::units::UnitKind;
        let p = unit_prompt(&unit(UnitKind::Test), &[]);
        assert!(p.starts_with("<unit>\ntest `Widgets > creates a widget` in src/widgets.spec.ts, lines 9-12.\nPicked because its own lines changed.\n</unit>"), "{p}");
        assert!(p.contains("does it prove what it claims, safely?"));
        assert!(p.ends_with(UNIT_ASK));
        for gone in [
            "<context>",
            "<diff>",
            "Answer this checklist",
            "Report only defects",
        ] {
            assert!(!p.contains(gone), "{gone}");
        }
        let helper = unit_prompt(&unit(UnitKind::Helper), &[]);
        assert!(
            helper.contains("infrastructure every test that uses it depends on"),
            "{helper}"
        );
    }

    #[test]
    fn the_units_system_text_carries_the_shared_parts_in_order() {
        let profile = json!({"foci": {
            "correctness": "tests that cannot fail for the bug they name",
            "security": "passwords kept out of traces and logs",
        }});
        let head = unit_prompt_head(&json!(7), "acme/web-app", "Title: t", "DIFF BLOCK", "NOTE");
        let s = units_system(&UnitsSystem {
            profile: &profile,
            head: &head,
            pack: "# HEAD FILES\nPACK",
        });
        let at = |needle: &str| {
            s.find(needle)
                .unwrap_or_else(|| panic!("{needle} missing:\n{s}"))
        };
        assert_eq!(at(PLAIN_LENS_SYSTEM), 0);
        let order = [
            at("What matters in this repository:\n- tests that cannot fail for the bug they name\n- passwords kept out of traces and logs"),
            at(UNIT_METHOD),
            at("pull request #7 of acme/web-app"),
            at("NOTE"),
            at("<context>\nTitle: t\n</context>"),
            at("<diff>\nDIFF BLOCK\n</diff>"),
            at(UNIT_CHECKLIST),
            at("# HEAD FILES\nPACK"),
        ];
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
        assert!(
            !s.contains("# RULES"),
            "the rules stay out of the shared text"
        );
        let bare = units_system(&UnitsSystem {
            profile: &json!({}),
            head: "",
            pack: "",
        });
        assert!(!bare.contains("What matters") && !bare.contains("# HEAD FILES"));
    }

    #[test]
    fn the_method_asks_for_batched_calls_ranged_reads_and_small_outputs() {
        for want in [
            "batch independent tool calls in one turn (several Read or Grep calls at once)",
            "prefer Read with a line range or Grep over printing a whole file with `cat`",
            "never print more than about 30 KB in one Bash call",
        ] {
            assert!(UNIT_METHOD.contains(want), "{want}");
        }
    }

    #[test]
    fn the_unit_checklist_is_the_five_checks_and_asks_for_defects_only() {
        for check in [
            "a. What behaviour the test's title (or the helper's doc) says it proves.",
            "b. Which wait and which assertion prove it, and whether they would still pass if that behaviour were broken",
            "a poll satisfied by an earlier attempt's state",
            "c. What it writes to a shared environment, what guards which environment it runs in, and what a failing or retried run leaves behind.",
            "d. Which values reach traces, logs, annotations or reports that CI uploads.",
            "Follow every login, fill or request helper the unit or its hooks call down to what it types or sends",
            "e. What a retry or re-run reuses from an earlier attempt, and whether that can make it pass or fail wrongly.",
            "Report only defects",
            "the check letter",
            "verifiedBy",
            "isBehaviorChanging",
        ] {
            assert!(UNIT_CHECKLIST.contains(check), "{check}");
        }
    }

    #[test]
    fn the_reporting_rules_anchor_a_defect_where_its_cause_lives() {
        let rules = &UNIT_CHECKLIST[UNIT_CHECKLIST.find("Report only defects").unwrap()..];
        assert!(
            rules.contains("Anchor each defect where the code that causes it lives: when the cause is in a shared helper, fixture or page object, give that file and line, not the test's call site."),
            "{rules}"
        );
    }

    #[test]
    fn the_reporting_rules_ask_for_verified_by_first_and_say_it_is_needed_to_block() {
        let rules = &UNIT_CHECKLIST[UNIT_CHECKLIST.find("Report only defects").unwrap()..];
        let verified = rules.find("verifiedBy").unwrap();
        assert!(verified < rules.find("isBehaviorChanging").unwrap());
        assert!(
            verified < rules.find("its file, its line").unwrap(),
            "{rules}"
        );
        assert!(
            rules.contains(
                "An important or critical defect with no verifiedBy entry cannot block the merge"
            ),
            "{rules}"
        );
        assert!(rules.contains("at least 10 characters"), "{rules}");
    }

    const CONVENTIONS: &str = "# Repository conventions: acme/web-app at main

These are the repository's own convention files.

Scoped rules left out, because this PR changes no path they apply to: .claude/rules/api.md.

===== FILE: CLAUDE.md (always applies) =====
Whole-repo guide.
===== END FILE: CLAUDE.md =====

===== FILE: .claude/rules/general.md (always applies) =====
Unscoped rule.
===== END FILE: .claude/rules/general.md =====

===== FILE: .claude/rules/tests.md (applies because this PR changes tests/widgets.spec.ts) =====
---
paths:
  - tests/**
---
Wait on the response, not a timeout.
===== END FILE: .claude/rules/tests.md =====

===== FILE: tests/CLAUDE.md (applies because this PR changes tests/widgets.spec.ts) =====
Nested guide.
===== END FILE: tests/CLAUDE.md =====

===== FILE: .claude/rules/fixtures.md (applies because this PR changes fixtures/base.ts) =====
---
paths: [\"fixtures/**\", \"playwright.config.ts\"]
---
Clean up what a fixture writes.
===== END FILE: .claude/rules/fixtures.md =====

# Sources from acme/api
Other repo text.
";

    #[test]
    fn the_units_keep_only_the_scoped_rules_that_match_the_changed_files() {
        let rules = scoped_rules(CONVENTIONS);
        let paths: Vec<&str> = rules.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [".claude/rules/tests.md", ".claude/rules/fixtures.md"]
        );
        assert!(rules[0].1.contains("Wait on the response, not a timeout."));
        assert!(rules[0].1.starts_with("===== FILE: .claude/rules/tests.md"));
        assert!(rules[0]
            .1
            .ends_with("===== END FILE: .claude/rules/tests.md ====="));
        let scopes = rule_scopes(CONVENTIONS);
        assert_eq!(
            scopes,
            [
                (
                    ".claude/rules/tests.md".to_owned(),
                    vec!["tests/**".to_owned()]
                ),
                (
                    ".claude/rules/fixtures.md".to_owned(),
                    vec!["fixtures/**".to_owned(), "playwright.config.ts".to_owned()]
                ),
            ]
        );
        assert_eq!(
            rules_for(&scopes, &["tests/widgets.spec.ts"]),
            [".claude/rules/tests.md"]
        );
        assert_eq!(
            rules_for(&scopes, &[".env.sample", "playwright.config.ts"]),
            [".claude/rules/fixtures.md"]
        );
        assert!(rules_for(&scopes, &["src/helpers/widgets.ts"]).is_empty());
        assert!(scoped_rules("no conventions here").is_empty());
    }

    #[test]
    fn a_request_points_to_its_rule_files_on_disk() {
        use crate::units::UnitKind;
        let rules = vec!["/tmp/private/rules/tests.md".to_owned()];
        let p = unit_prompt(&unit(UnitKind::Test), &rules);
        assert!(p.contains("- /tmp/private/rules/tests.md"), "{p}");
        assert!(p.contains("Read the ones that bear on this unit before answering the checklist."));
        assert!(p.find("</unit>").unwrap() < p.find("/tmp/private/rules/tests.md").unwrap());
        assert!(!unit_prompt(&unit(UnitKind::Test), &[]).contains("Read the ones that bear"));
        let g = unit_group_prompt(&[&unit(UnitKind::Config)], &rules);
        assert!(g.contains("- /tmp/private/rules/tests.md"), "{g}");
    }

    #[test]
    fn a_group_request_lists_each_file_and_why_and_names_helper_or_config() {
        let mut a = unit(crate::units::UnitKind::Config);
        a.file = ".env.sample".into();
        a.reason = "a changed configuration file".into();
        let mut b = a.clone();
        b.file = "playwright.config.ts".into();
        b.start_line = 3;
        b.end_line = 7;
        let p = unit_group_prompt(&[&a, &b], &[]);
        for want in [
            "The changed config files of this pull request, reviewed together:",
            "- `.env.sample`, lines 9-12: a changed configuration file",
            "- `playwright.config.ts`, lines 3-7: a changed configuration file",
            "infrastructure every test that uses it depends on",
            "give each defect the file it is in",
        ] {
            assert!(p.contains(want), "{want}\n---\n{p}");
        }
        assert!(!p.contains("<context>") && !p.contains("Report only defects"));
        let mut h = unit(crate::units::UnitKind::Helper);
        h.file = "src/helpers/a.ts".into();
        let helpers = unit_group_prompt(&[&h, &h], &[]);
        assert!(
            helpers.contains("The changed helper files of this pull request"),
            "{helpers}"
        );
    }

    #[test]
    fn the_unit_anchor_note_says_the_checkouts_are_the_application_only_when_there_are_some() {
        assert_eq!(unit_anchor_note("", 0), "");
        let public = "PUBLIC REPOSITORY: acme/web-app is public";
        assert_eq!(unit_anchor_note(public, 0), public);
        let noted = unit_anchor_note(
            "CROSS-REPO CHECKOUTS: ...\n- acme/api@main (abc) at /tmp/api",
            1,
        );
        assert!(noted.starts_with("CROSS-REPO CHECKOUTS:"), "{noted}");
        assert!(noted.ends_with(UNIT_APPLICATION_NOTE), "{noted}");
        let p = unit_prompt_head(&json!(7), "acme/web-app", "", "D", &noted);
        assert!(p.contains(&noted), "{p}");
    }

    #[test]
    fn the_plain_lens_system_carries_the_conventions_only_when_there_are_some() {
        assert_eq!(plain_lens_system(None), PLAIN_LENS_SYSTEM);
        assert_eq!(plain_lens_system(Some("  \n")), PLAIN_LENS_SYSTEM);
        let s = plain_lens_system(Some("Use the repository's logger."));
        assert!(s.starts_with(PLAIN_LENS_SYSTEM));
        assert!(s.contains("# CONVENTIONS\n\nUse the repository's logger."));
        assert!(!s.contains("METHODOLOGY"));
    }
    use tribunal_context::proc::fallback_tmpdir;
    use tribunal_core::profile::conventions_channel::conventions_channel;

    #[test]
    fn a_windows_tmpdir_keeps_the_repo_slug() {
        let tmp = r"C:\Users\dev\AppData\Local\Temp";
        let repo = "acme/Web_app_FE";
        assert_eq!(
            run_file(tmp, "methodology", repo, "12"),
            r"C:\Users\dev\AppData\Local\Temp/tribunal-methodology-acme-Web-app-FE-12.md"
        );
        assert_eq!(
            run_file(tmp, "conventions", repo, "12"),
            r"C:\Users\dev\AppData\Local\Temp/tribunal-conventions-acme-Web-app-FE-12.md"
        );
    }

    // Runs on every CI platform, so on Windows it reads the real temp dir.
    #[test]
    fn conventions_sit_beside_the_methodology_and_pass_the_channel() {
        let tmp = fallback_tmpdir();
        assert_eq!(
            methodology_path("acme/widgets-api", "12"),
            format!("{tmp}/tribunal-methodology-acme-widgets-api-12.md")
        );
        let conventions = conventions_path("acme/widgets-api", "12");
        assert_eq!(
            conventions,
            format!("{tmp}/tribunal-conventions-acme-widgets-api-12.md")
        );
        let args = json!({"conventionsPath": conventions, "conventionsSha256": "a".repeat(64)});
        conventions_channel(&args, &json!({"conventionFiles": ["CLAUDE.md"]})).unwrap();
    }

    #[test]
    fn the_shared_system_prompt_is_the_body_then_the_reference_text() {
        assert_eq!(
            lens_system_prompt("BODY", "M", Some("C"), None),
            "BODY\n\n# METHODOLOGY\n\nM\n\n# CONVENTIONS\n\nC\n"
        );
        assert_eq!(
            lens_system_prompt("BODY", "M", None, None),
            "BODY\n\n# METHODOLOGY\n\nM\n"
        );
    }

    #[test]
    fn the_diff_comes_last_so_the_prefix_before_it_is_the_same_with_or_without_it() {
        let without = lens_system_prompt("BODY", "M", Some("C"), None);
        let with = lens_system_prompt("BODY", "M", Some("C"), Some("D"));
        assert_eq!(with, format!("{without}\n# DIFF\n\nD\n"));
        assert_eq!(
            lens_system_prompt("BODY", "M", None, Some("D")),
            "BODY\n\n# METHODOLOGY\n\nM\n\n# DIFF\n\nD\n"
        );
    }

    fn delivery() -> DiffDelivery {
        DiffDelivery {
            diff_path: Some("/tmp/pr.diff".into()),
            diff_bytes: Some(1234.0),
            head_pin: json!({"path": "/tmp/head", "kind": "worktree", "ok": true}),
            head_sha: Some(json!("abc1234")),
        }
    }

    fn dispatch_prompt(reference: &LensReference) -> String {
        let focus = json!("Check correctness.");
        lens_dispatch_prompt(
            &LensPromptInput {
                pr_number: &json!(12),
                repo: "acme/widgets-api",
                jira_ticket: None,
                context_block: "",
                dependents: "",
                high_risk_surface: None,
                focus: &focus,
                files: None,
            },
            &delivery(),
            reference,
            &mut DiffExposure::default(),
        )
        .unwrap()
    }

    #[test]
    fn the_lens_prompt_names_the_file_only_when_the_diff_is_not_in_the_system_prompt() {
        let with_diff = dispatch_prompt(&LensReference::SharedWithDiff);
        assert!(with_diff.starts_with(SHARED_REFERENCE_NOTICE));
        assert!(with_diff.contains("`# DIFF`"));
        assert!(!with_diff.contains("/tmp/pr.diff"));
        let shared = dispatch_prompt(&LensReference::Shared);
        assert!(shared.starts_with(SHARED_REFERENCE_NOTICE));
        assert!(shared.contains("/tmp/pr.diff"));
        assert!(!shared.contains("`# DIFF`"));
    }

    #[test]
    fn a_lens_that_has_the_diff_in_its_system_prompt_is_not_pointed_at_a_file() {
        let d = delivery();
        let mut exposure = DiffExposure::default();
        let block = d.lens_diff_block_in_system_prompt(&mut exposure).unwrap();
        assert!(block.contains("`# DIFF`"));
        assert!(!block.contains("/tmp/pr.diff"));
        assert!(block.contains("BEYOND the diff"));
        let path_block = d.lens_diff_block(&mut DiffExposure::default()).unwrap();
        assert!(path_block.contains("/tmp/pr.diff"));
        assert_eq!(exposure.lens_receivers, 1);
        assert_eq!(exposure.full_diff_receivers, 1);
        assert_eq!(exposure.delivered_bytes, 1234.0);
    }

    #[test]
    fn diff_without_files_drops_only_the_named_sections() {
        let diff = "diff --git a/src/a.ts b/src/a.ts\n+a\ndiff --git a/yarn.lock b/yarn.lock\n+lock\ndiff --git a/src/b.ts b/src/b.ts\n+b";
        let kept = diff_without_files(diff, &["yarn.lock".to_owned()]);
        assert_eq!(
            kept,
            "diff --git a/src/a.ts b/src/a.ts\n+a\ndiff --git a/src/b.ts b/src/b.ts\n+b"
        );
        assert_eq!(diff_without_files(diff, &[]), diff);
    }
}
