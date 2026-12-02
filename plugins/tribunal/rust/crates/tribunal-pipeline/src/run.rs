//! A run from the operator's arguments to the Review phase's candidates: the
//! steps of [`crate::context`], one dispatch per planned lens (and the bot
//! pass), the candidates through the out-of-diff gate, and the evidence
//! resolver.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};
use tribunal_agent::{Agent, DispatchRequest, DispatchResult, Exit};
use tribunal_context::grounded_typecheck::{self, remove_tree, TypecheckRun};
use tribunal_context::head_worktree::{
    build_head_worktree, mktemp_then_rmdir, parse_head_worktree,
};
use tribunal_context::heads::{self, HeadSetup};
use tribunal_context::repo_locator::{self, RepoCwd, ENV_REPO_DIR};
use tribunal_context::runtime_case;
use tribunal_context::{resolve_evidence_line, resolve_verified_anchors};
use tribunal_core::evidence::line_correction::apply_line_correction;
use tribunal_core::js;
use tribunal_core::lang::{language_of, Capability};
use tribunal_core::lens::coverage_gaps::{
    code_span, coverage_banner, light_files_banner, unread_risk_files, Gap, GapKind,
};
use tribunal_core::lens::diff_usable::diff_is_usable;
use tribunal_core::lens::js_ext::{to_js_string, utf16_prefix_lossy};
use tribunal_core::lens::out_of_diff::file_in_diff;
use tribunal_core::profile::group_by;
use tribunal_core::profile::high_risk_surface::with_risk_path_surface;
use tribunal_core::profile::lens_foci::foci_label_for;
use tribunal_core::profile::lens_routing::lens_agent_for;
use tribunal_core::profile::profile_lookup::risk_path_rules;
use tribunal_core::report::cluster_sections::{cluster_sections, split_for_report};
use tribunal_core::report::draft_comments_strip::strip_draft_comments_from_body;
use tribunal_core::votes::evidence_resolver_degrade::evidence_resolver_failure;

use crate::agent_def::{self, AgentDef};
use crate::context::{
    context_phase, prepare, reviewer_cwd, ContextOutcome, LensMode, Prepared, ReviewContext,
    RunArgs, Runtime,
};
use crate::coverage_report;
use crate::decisions::is_retest_target;
use crate::live::{LiveIo, PanelAgents};
use crate::needs_human::{
    needs_human, results_with_risk_surface, touched_risk_files, with_needs_human_line, NeedsHuman,
    NeedsHumanFacts,
};
use crate::panel::{
    panel_phase, CriticGap, PanelEnv, PanelFlags, PanelOutcome, OUTPUT_CEILING_DEFAULT,
};
use crate::plan::LensSlot;
use crate::prompts::{
    auto_lens_mode, lens_dispatch_prompt, lens_system_prompt, plain_lens_context,
    plain_lens_prompt, plain_lens_system, unit_anchor_note, unit_group_prompt, unit_prompt,
    unit_prompt_head, DiffDelivery, DiffExposure, LensPromptInput, LensReference,
    PLAIN_LENS_MAX_LINES, PLAIN_LENS_SYSTEM, SHARED_REFERENCE_NOTICE,
};
use crate::questions::{
    generator_prompt, lenses_with_questions, rank_and_place, rank_prompt, ranking_setup,
    LensesAndQuestions, QuestionInputs, QuestionOutcome, DEFAULT_QUESTION_MODEL,
};
use crate::review::{
    answer_of, bot_task, bot_vetting_prompt, check_lenses_returned, collect_candidates,
    dispatch_all, lens_labels, lens_task, relabel_unchanged_drops, Candidates, ReviewerSetup,
    ReviewerTask,
};
use crate::schemas;
use crate::synthesize::{
    anchored_payload, baseline_description, dispatch_failed, finish_report, graded,
    missing_identifiers, prior_check, prior_re_examined, ref_evidence, ref_evidence_targets,
    side_payloads, surviving_for_synthesis, synthesis_prompt, verdict, verified_anchors,
    verify_prior_prompt, with_banners, PriorCheck, Relay, Report, SynthesisInput, Verdict,
    PRIOR_VERIFY_CEILING,
};
use crate::units::{
    dispatch_plan, pick_units, read_head_file, PickedUnits, Unit, DEFAULT_MAX_UNITS,
};
use crate::verdict_basis::{verdict_basis, with_verdict_basis};
use crate::verify::{
    apply_dedup, apply_typecheck_result, dedup_prompt, grounded_gate, partition_results, Dedup,
    Grounded, GroundedGate, Verdicts, MAX_AGENTS_DEFAULT, MAX_PANELS_DEFAULT,
};
use tribunal_core::profile::needs_human::needs_human_config;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvidenceStats {
    pub ran: bool,
    pub located: usize,
    pub not_found: usize,
    pub line_corrected: usize,
}

/// Applies the evidence resolver's answer to the candidates, as the workflow
/// does after its relay. `parsed` is the resolver's output; `relay_reason`
/// is why it is missing, when it is.
pub fn apply_evidence(
    candidates: &mut [Value],
    parsed: Option<&Value>,
    relay_reason: Option<&str>,
    logs: &mut Vec<String>,
) -> EvidenceStats {
    let mut s = EvidenceStats::default();
    let results = parsed
        .filter(|p| js::get(p, "ran") == Some(&Value::Bool(true)))
        .and_then(|p| js::get(p, "results"))
        .and_then(Value::as_array);
    let Some(results) = results else {
        logs.push(evidence_resolver_failure(
            parsed,
            candidates.len(),
            relay_reason,
        ));
        return s;
    };
    s.ran = true;
    for r in results {
        let Some(i) = js::get(r, "id")
            .and_then(Value::as_f64)
            .filter(|i| i.fract() == 0.0 && *i >= 0.0 && (*i as usize) < candidates.len())
        else {
            continue;
        };
        let mut resolution = r.as_object().cloned().unwrap_or_default();
        resolution.shift_remove("id");
        let resolution = Value::Object(resolution);
        let c = &mut candidates[i as usize];
        c["evidenceResolution"] = resolution.clone();
        if apply_line_correction(c, &resolution) {
            s.line_corrected += 1;
        }
        if js::get(&resolution, "evidenceLocated") == Some(&Value::Bool(true)) {
            s.located += 1;
        }
        if js::get(&resolution, "matchKind").and_then(Value::as_str) == Some("not-found") {
            s.not_found += 1;
        }
    }
    logs.push(format!(
        "Evidence resolver: {} located / {} not-found across {} candidate(s); {} patch line number(s) corrected to the file line",
        s.located,
        s.not_found,
        results.len(),
        s.line_corrected
    ));
    s
}

/// The evidence resolver over the candidates, before the Verify phase: it
/// locates each finding's quote in the diff and corrects a patch line number
/// to the file line. Nothing to do without candidates or a diff on disk.
pub fn resolve_evidence(
    candidates: &mut [Value],
    diff_path: Option<&str>,
    logs: &mut Vec<String>,
) -> EvidenceStats {
    let Some(diff_path) = diff_path.filter(|_| !candidates.is_empty()) else {
        return EvidenceStats::default();
    };
    let wire: Vec<Value> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| json!({"id": i, "file": js::get(c, "file"), "line": js::get(c, "line"), "evidence": js::get(c, "evidence")}))
        .collect();
    let parsed = resolve_evidence_line::run(
        std::path::Path::new(diff_path),
        &Value::from(wire).to_string(),
    );
    let (parsed, reason) = match parsed {
        Ok(p) => (Some(p), None),
        Err(e) => (None, Some(e)),
    };
    apply_evidence(candidates, parsed.as_ref(), reason.as_deref(), logs)
}

/// How the run's reviewers are dispatched, beyond what the profile decides.
#[derive(Debug, Clone)]
pub struct DispatchPolicy {
    pub lens_timeout: Duration,
    pub concurrency: usize,
    /// `--max-panels` and `--max-agents` after the workflow's defaulting.
    pub max_panels: f64,
    pub max_agents: f64,
    /// `--prior-verify`: how many prior findings get a verification dispatch.
    pub prior_verify: usize,
    /// See [`ReviewerSetup::effort`].
    pub effort: Option<String>,
    /// Where `effort` came from: `flag` (`--effort`) or `operator-settings`
    /// (`effortLevel` in the operator's settings). `None` when it was not set
    /// here, and then the CLI's own default applies.
    pub effort_source: Option<String>,
    /// The cost breaker's output-token ceiling.
    pub output_ceiling: f64,
}

impl Default for DispatchPolicy {
    fn default() -> Self {
        Self {
            lens_timeout: Duration::from_secs(30 * 60),
            concurrency: 8,
            max_panels: MAX_PANELS_DEFAULT,
            max_agents: MAX_AGENTS_DEFAULT,
            prior_verify: PRIOR_VERIFY_CEILING,
            effort: None,
            effort_source: None,
            output_ceiling: OUTPUT_CEILING_DEFAULT,
        }
    }
}

#[derive(Debug)]
pub struct ReviewOutcome {
    /// Wall-clock seconds of the context and lenses stages. The lenses' clock
    /// leaves out the question stage, which runs beside them.
    pub context_seconds: f64,
    pub lenses_seconds: f64,
    pub prepared: Prepared,
    /// The bot-vetting pass's answer, when it ran.
    pub bot_vetting: Option<Value>,
    pub context: Box<ReviewContext>,
    pub lens_agent: String,
    pub labels: Vec<String>,
    pub dispatches: Vec<DispatchResult>,
    /// The cache warm-up request, when one ran. It is not a lens: its result
    /// stays out of `dispatches` so those keep the task order.
    pub warmup: Option<DispatchResult>,
    /// The warm-ups of the second and later parts of a split review: each
    /// part's lenses share a system prompt of their own.
    pub part_warmups: Vec<DispatchResult>,
    /// How a large pull request was split ([`crate::split`]): `{parts,
    /// files, lines}`, or `None` when its lenses ran as one pass.
    pub split: Option<Value>,
    pub candidates: Candidates,
    /// The planned lenses whose dispatch came back empty.
    pub lenses_unreturned: Vec<Value>,
    pub evidence: EvidenceStats,
    pub exposure: DiffExposure,
    /// What `--scenario-questions` asked and answered; `None` without it.
    pub questions: Option<QuestionOutcome>,
    /// The lenses' setup, for the ranking `--block-min-worth` runs when there
    /// is no question stage. `None` on a panel-only run.
    pub lens_setup: Option<ReviewerSetup>,
    /// The lens mode that ran; `None` on a panel-only run, which runs none.
    pub lens_mode: Option<LensModeChoice>,
    /// What `--lens-mode units` picked; `None` in the other modes.
    pub units: Option<UnitsOutcome>,
}

/// What `--lens-mode units` picked from the diff and whether the application
/// checkouts were taken at the pinned commit's date.
#[derive(Debug, Clone, PartialEq)]
pub struct UnitsOutcome {
    pub picked: PickedUnits,
    pub anchors_at_pin_date: bool,
    /// `--unit-samples` as the run used it.
    pub samples: u32,
}

/// How many samples each test, hook and setup-lines unit gets:
/// `--unit-samples`, or two.
#[must_use]
pub fn effective_unit_samples(args: &RunArgs) -> u32 {
    args.unit_samples.unwrap_or(2).clamp(1, 3)
}

/// The `lens` label of a unit's findings.
pub const UNIT_LENS: &str = "unit";

/// The units of the run's diff, read at the head checkout.
///
/// # Errors
/// When the diff is not on disk or cannot be read: the picker has nothing to
/// read, and nothing has been dispatched.
fn pick_run_units(rt: &Runtime, args: &RunArgs, rc: &ReviewContext) -> Result<PickedUnits, String> {
    let path = rc.delivery.diff_path.as_deref().ok_or(
        "--lens-mode units reads the PR diff from disk, and this run has none. Nothing was dispatched.",
    )?;
    let diff = std::fs::read_to_string(path)
        .map_err(|e| format!("--lens-mode units cannot read the diff {path}: {e}"))?;
    let head = reviewer_cwd(rc, rt);
    Ok(pick_units(
        &diff,
        |file| read_head_file(&head, file),
        args.max_units.unwrap_or(DEFAULT_MAX_UNITS),
    ))
}

/// What a units run logs about its units and its checkouts.
fn units_logs(picked: &PickedUnits, max: usize, checkouts: usize, samples: u32) -> Vec<String> {
    let mut out = vec![format!(
        "Lens mode units: {} unit(s) picked from the diff, {} dispatched ({samples} samples of each test, hook and setup lines, the helper files in one and the config files in one), in place of the lenses; the pre-panel dedup merges what the samples share, and the scenario questions, when asked for, keep the methodology setup.",
        picked.units.len() + picked.not_reached.len(),
        dispatch_plan(&picked.units, samples).len()
    )];
    if !picked.not_reached.is_empty() {
        let names: Vec<String> = picked
            .not_reached
            .iter()
            .map(|u| format!("{} ({})", u.file, u.name))
            .collect();
        out.push(format!(
            "Lens mode units: {} unit(s) past --max-units {max} not reached: {}",
            picked.not_reached.len(),
            names.join(", ")
        ));
    }
    if !picked.uncovered_files.is_empty() {
        out.push(format!(
            "Lens mode units: changed files no unit covers: {}",
            picked.uncovered_files.join(", ")
        ));
    }
    if checkouts == 0 {
        out.push("Lens mode units: no application checkouts (they need the conventions token and the profile's crossRepoAnchors), so the units ran without the application the tests run against.".into());
    }
    out
}

/// One task per dispatch of the plan, each with the units' findings schema.
/// A request names only its unit: everything the units share is in their
/// system text.
fn unit_tasks(units: &[Unit], rules: &[UnitRule], samples: u32) -> Vec<ReviewerTask> {
    dispatch_plan(units, samples)
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let members: Vec<&Unit> = g.iter().map(|&k| &units[k]).collect();
            let files: Vec<&str> = members.iter().map(|u| u.file.as_str()).collect();
            let refs: Vec<String> = rules
                .iter()
                .filter(|r| r.matches(&files))
                .map(|r| r.file.to_string_lossy().into_owned())
                .collect();
            let prompt = match members.as_slice() {
                [one] => unit_prompt(one, &refs),
                many => unit_group_prompt(many, &refs),
            };
            ReviewerTask {
                label: format!("unit:{}", i + 1),
                prompt,
                schema: schemas::unit_findings(),
            }
        })
        .collect()
}

/// What a units pass dispatches in place of the lenses: one task per unit
/// (then the bot pass, when there is one), each unit's slot and its label.
struct UnitDispatch {
    tasks: Vec<ReviewerTask>,
    slots: Vec<LensSlot>,
    labels: Vec<String>,
}

fn unit_dispatch(units: &UnitsInput, bot: Option<ReviewerTask>) -> UnitDispatch {
    let picked = &units.picked.units;
    let mut tasks = unit_tasks(picked, &units.rules, units.samples);
    tasks.extend(bot);
    UnitDispatch {
        tasks,
        labels: vec![UNIT_LENS.to_owned(); dispatch_plan(picked, units.samples).len()],
        slots: unit_slots(picked, units.samples),
    }
}

fn unit_slots(units: &[Unit], samples: u32) -> Vec<LensSlot> {
    dispatch_plan(units, samples)
        .iter()
        .map(|g| LensSlot {
            focus: json!(UNIT_LENS),
            files: Some({
                let mut files: Vec<String> = g.iter().map(|&k| units[k].file.clone()).collect();
                files.dedup();
                files
            }),
        })
        .collect()
}

/// Marks each finding of a unit's answer with the unit it came from. A finding
/// a unit anchored in a file the PR does not change moves to the unit's first
/// line: the generic out-of-diff gate would otherwise move it to whatever
/// changed file it can link, at line 0, where dedup no longer pairs it with
/// the same defect reported at the unit.
fn mark_unit_findings(
    answers: &mut [Option<Value>],
    units: &[Unit],
    samples: u32,
    pr_files: &[String],
) {
    for (answer, group) in answers.iter_mut().zip(dispatch_plan(units, samples)) {
        let Some(Value::Array(findings)) = answer.as_mut().and_then(|a| a.get_mut("findings"))
        else {
            continue;
        };
        for f in findings.iter_mut().filter(|f| f.is_object()) {
            // In a grouped dispatch the finding's file and line name its
            // unit: the narrowest range around the line, else the file's
            // first unit, else the group's first.
            let file = js::get(f, "file").and_then(Value::as_str);
            let line = js::get(f, "line").and_then(Value::as_f64);
            let same_file: Vec<&Unit> = group
                .iter()
                .map(|&k| &units[k])
                .filter(|u| file == Some(u.file.as_str()))
                .collect();
            let unit = line
                .and_then(|l| {
                    same_file
                        .iter()
                        .filter(|u| u.start_line as f64 <= l && l <= u.end_line as f64)
                        .min_by_key(|u| u.end_line - u.start_line)
                        .copied()
                })
                .or_else(|| same_file.first().copied())
                .unwrap_or(&units[group[0]]);
            f["unit"] = json!({"file": unit.file, "name": unit.name});
            let file = js::get(f, "file")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if !file_in_diff(file.as_deref(), pr_files)
                && file_in_diff(Some(unit.file.as_str()), pr_files)
            {
                let from = json!({
                    "file": file,
                    "line": js::get(f, "line").cloned().unwrap_or(Value::Null),
                });
                f["file"] = json!(unit.file);
                f["line"] = json!(unit.start_line);
                f["reanchored"] = json!({"from": from, "via": "unit"});
            }
        }
    }
}

/// The units past `--max-units`, recorded as budget gaps the way a lens
/// records a surface it ran out of room for.
fn unit_gaps(picked: &PickedUnits, samples: u32) -> Vec<Gap> {
    picked
        .not_reached
        .iter()
        .map(|u| Gap {
            lens: dispatch_plan(&picked.units, samples).len(),
            surface: format!("unit not reached: {}", u.name),
            file: Some(u.file.clone()),
            kind: GapKind::Budget,
        })
        .collect()
}

/// The lens mode a review ran, and whether `--lens-mode auto` picked it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LensModeChoice {
    pub plain: bool,
    pub auto: bool,
    /// `--lens-mode units`: one checklist dispatch per unit of the diff.
    pub units: bool,
    /// `--lens-mode units` found no unit, so the methodology lenses ran.
    pub units_fallback: bool,
}

/// A units run whose picker found no unit would dispatch nothing and could
/// approve unread code, so it runs the methodology lenses instead.
fn units_fallback(
    picked: PickedUnits,
    choice: LensModeChoice,
) -> (Option<PickedUnits>, LensModeChoice, Option<String>) {
    if !picked.units.is_empty() {
        return (Some(picked), choice, None);
    }
    let fallback = LensModeChoice {
        units_fallback: true,
        ..LensModeChoice::default()
    };
    let log = "Lens mode units: the picker found no unit in the diff, so this run falls back to the methodology lenses (recorded as lensMode methodology, lensModeSource units-fallback).".to_owned();
    (None, fallback, Some(log))
}

/// A units run that left units out by `--max-units` read less than the whole
/// PR, so it cannot approve it.
fn units_gate(guess: &'static str, units: Option<&UnitsOutcome>) -> (&'static str, Option<String>) {
    let left = units.map_or(0, |u| u.picked.not_reached.len());
    if guess != "APPROVE" || left == 0 {
        return (guess, None);
    }
    (
        "COMMENT",
        Some(format!(
            "{left} unit(s) past --max-units were not reviewed; the verdict cannot be APPROVE"
        )),
    )
}

/// The report's coverage lines for a units run: the units left out by
/// `--max-units` and the changed files no unit covers.
fn units_coverage_banner(units: Option<&UnitsOutcome>) -> String {
    let Some(u) = units else {
        return String::new();
    };
    let left = &u.picked.not_reached;
    let files = &u.picked.uncovered_files;
    if left.is_empty() && files.is_empty() {
        return String::new();
    }
    let mut out = "\n\n---\n\n**Not reviewed by any unit.**".to_owned();
    if !left.is_empty() {
        out.push_str(&format!(
            " {} unit(s) were past `--max-units`, so this review cannot approve the PR:\n\n",
            left.len()
        ));
        let lines: Vec<String> = left
            .iter()
            .map(|x| format!("- {} ({})", code_span(&x.file), x.name.replace('\n', " ")))
            .collect();
        out.push_str(&lines.join("\n"));
    }
    if !files.is_empty() {
        out.push_str("\n\nChanged files no unit covers (not blocking):\n\n");
        let lines: Vec<String> = files
            .iter()
            .map(|f| format!("- {}", code_span(f)))
            .collect();
        out.push_str(&lines.join("\n"));
    }
    out
}

/// What the report writer is told about the completeness critic on a units run.
const UNITS_CRITIC_SKIPPED: &str = "(not run: in units mode every changed file is a unit or is listed in the coverage section as covered by none)";

/// Whether the completeness critic runs. Units mode skips it: every changed
/// file is a unit or is listed as covered by none, which is the question the
/// critic asks.
fn completeness_critic(panel_only: bool, units: bool) -> (bool, Option<String>) {
    if units && !panel_only {
        return (
            false,
            Some("Lens mode units: the completeness critic is skipped, since every changed file is a unit or is listed in the coverage section (recorded as completenessCritic false).".into()),
        );
    }
    (!panel_only, None)
}

/// `--lens-samples` repeats lenses, and units mode has none to repeat.
///
/// # Errors
/// `--lens-mode units` with more than one sample.
pub fn units_samples_check(mode: LensMode, samples: Option<u32>) -> Result<(), String> {
    match samples {
        Some(n) if mode == LensMode::Units && n > 1 => Err(format!(
            "--lens-samples {n} cannot be combined with --lens-mode units, which dispatches each unit once. Nothing was dispatched."
        )),
        _ => Ok(()),
    }
}

/// `--lens-mode units` reviews end-to-end test units, so it runs only on a
/// profile whose `reviewer` is `e2e`.
///
/// # Errors
/// A units run on any other profile, naming its reviewer kind.
pub fn units_reviewer_check(mode: LensMode, profile: &Value) -> Result<(), String> {
    let reviewer = js::get(profile, "reviewer");
    if mode != LensMode::Units || reviewer.and_then(Value::as_str) == Some("e2e") {
        return Ok(());
    }
    Err(format!(
        "--lens-mode units reviews end-to-end test repositories and needs a profile whose reviewer is e2e; this profile's reviewer is {}. Nothing was dispatched.",
        to_js_string(reviewer)
    ))
}

/// `--lens-mode` for a PR of `lines` changed lines, with the log line `auto`
/// writes when it picks.
#[must_use]
pub fn choose_lens_mode(requested: LensMode, lines: f64) -> (LensModeChoice, Option<String>) {
    match requested {
        LensMode::Plain => (
            LensModeChoice {
                plain: true,
                ..LensModeChoice::default()
            },
            None,
        ),
        LensMode::Methodology => (LensModeChoice::default(), None),
        LensMode::Units => (
            LensModeChoice {
                units: true,
                ..LensModeChoice::default()
            },
            None,
        ),
        LensMode::Auto => {
            let plain = auto_lens_mode(lines) == LensMode::Plain;
            let log = if plain {
                format!("Lens mode auto: {lines} changed lines, at most {PLAIN_LENS_MAX_LINES}, so the plain lens runs.")
            } else {
                format!("Lens mode auto: {lines} changed lines, more than {PLAIN_LENS_MAX_LINES}, so the methodology lenses run.")
            };
            (
                LensModeChoice {
                    plain,
                    auto: true,
                    ..LensModeChoice::default()
                },
                Some(log),
            )
        }
    }
}

/// The size `--lens-mode auto` reads: the plan's churn, or on an incremental
/// review the whole PR's changed lines, so a large PR re-reviewed over a small
/// increment keeps the methodology lenses and the thread decisions they read.
fn auto_mode_lines(incremental: bool, churn: f64, pr_context: &Value) -> f64 {
    if !incremental {
        return churn;
    }
    let n = |k: &str| {
        js::get(pr_context, k)
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    n("additions") + n("deletions")
}

/// The plain lens's `<context>` for this PR: the title from the PR context
/// and the description from the human text the fetch step wrote.
fn plain_context_for(pr_context: &Value, logs: &mut Vec<String>) -> String {
    let title = js::get(pr_context, "title")
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_path = js::get(pr_context, "rawPath")
        .and_then(Value::as_str)
        .unwrap_or("");
    let description = if raw_path.is_empty() {
        String::new()
    } else {
        match std::fs::read_to_string(raw_path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
        {
            Ok(raw) => pr_description(&raw),
            Err(e) => {
                logs.push(format!(
                    "Lens mode plain: the PR's human text {raw_path} could not be read ({e}); the plain lens gets the title only."
                ));
                String::new()
            }
        }
    };
    plain_lens_context(title, &description)
}

/// The PR description in the fetch step's human text, empty when the PR has
/// none or a bot wrote it.
fn pr_description(raw: &Value) -> String {
    js::get(raw, "description")
        .and_then(Value::as_array)
        .and_then(|d| d.first())
        .and_then(|d| js::get(d, "body"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

#[derive(Debug)]
pub enum RunOutcome {
    Skipped { reason: String },
    Preflight { summary: Value },
    Reviewed(Box<ReviewOutcome>),
}

/// The methodology and the conventions as text, for the lenses' shared system
/// prompt. `None`, with a log line, when a file cannot be read: the lenses then
/// read both by path, as they did before the system prompt carried them.
fn shared_reference(
    methodology_path: &str,
    conventions_path: Option<&str>,
    logs: &mut Vec<String>,
) -> Option<(String, Option<String>)> {
    let read = |path: &str| {
        std::fs::read_to_string(path)
            .ok()
            .filter(|t| !t.trim().is_empty())
    };
    let Some(methodology) = read(methodology_path) else {
        logs.push("Lenses read the methodology by path: its file could not be read for the shared system prompt.".into());
        return None;
    };
    let conventions = match conventions_path {
        None => None,
        Some(path) => {
            let Some(text) = read(path) else {
                logs.push("Lenses read the conventions by path: the file could not be read for the shared system prompt.".into());
                return None;
            };
            Some(text)
        }
    };
    Some((methodology, conventions))
}

/// The largest diff the lenses' shared system prompt carries, in bytes. A
/// bigger one stays on disk for each lens to page through, because a system
/// prompt cannot be read in parts and the model's context has a limit.
const SHARED_DIFF_MAX_BYTES: usize = 80_000;

/// The PR diff as text, for the lenses' shared system prompt. `None`, with a
/// log line, when the diff is not on disk, cannot be read, is not a usable
/// diff or is over [`SHARED_DIFF_MAX_BYTES`]: the lenses then read it by path.
fn shared_diff(delivery: &DiffDelivery, logs: &mut Vec<String>) -> Option<String> {
    let path = delivery.diff_path.as_deref()?;
    let Ok(text) = std::fs::read_to_string(path) else {
        logs.push("Lenses read the diff by path: its file could not be read for the shared system prompt.".into());
        return None;
    };
    if text.len() > SHARED_DIFF_MAX_BYTES {
        logs.push(format!(
            "Lenses read the diff by path: it is {} bytes, over the {SHARED_DIFF_MAX_BYTES} the shared system prompt takes.",
            text.len()
        ));
        return None;
    }
    if !diff_is_usable(Some(&text), None, None) {
        logs.push("Lenses read the diff by path: the file is not a usable diff.".into());
        return None;
    }
    logs.push(format!(
        "The lenses carry the diff in their shared system prompt ({} bytes).",
        text.len()
    ));
    Some(text)
}

/// The lenses' copy of the diff: the run's diff without the light files'
/// sections, written next to it. With no light file, no diff on disk, or a
/// write that fails, the lenses get the run's own delivery.
fn lens_delivery(
    delivery: &DiffDelivery,
    light: &[String],
    logs: &mut Vec<String>,
) -> DiffDelivery {
    let Some(path) = delivery.diff_path.as_deref().filter(|_| !light.is_empty()) else {
        return delivery.clone();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return delivery.clone();
    };
    let kept = crate::prompts::diff_without_files(&text, light);
    let out = format!("{path}.lenses");
    if let Err(e) = std::fs::write(&out, &kept) {
        logs.push(format!(
            "Lenses read the full diff: cannot write {out}: {e}"
        ));
        return delivery.clone();
    }
    logs.push(format!(
        "Lenses read a diff without the {} light file(s): {} of {} bytes.",
        light.len(),
        kept.len(),
        text.len()
    ));
    DiffDelivery {
        diff_path: Some(out),
        diff_bytes: Some(kept.len() as f64),
        ..delivery.clone()
    }
}

/// The most independent samples one lens may get from `--lens-samples`.
pub const MAX_LENS_SAMPLES: u32 = 4;

/// Each planned lens repeated `samples` times, one full round of the plan
/// after another, so the first sample of every focus starts before any second
/// one does. One sample returns the plan unchanged.
#[must_use]
pub fn sampled_lens_plan(slots: &[LensSlot], samples: u32) -> Vec<LensSlot> {
    let rounds = samples.clamp(1, MAX_LENS_SAMPLES) as usize;
    (0..rounds).flat_map(|_| slots.iter().cloned()).collect()
}

/// How many samples each lens gets on this run: `--lens-samples`, or one.
#[must_use]
pub fn effective_lens_samples(args: &RunArgs) -> u32 {
    args.lens_samples.unwrap_or(1).clamp(1, MAX_LENS_SAMPLES)
}

/// The run up to the end of the Review phase. `logs` receives every line the
/// workflow would `log`, in order.
///
/// # Errors
/// Where the workflow throws or stops the run.
pub async fn run_review<A: Agent>(
    agent: &A,
    rt: &Runtime,
    args: &RunArgs,
    policy: &DispatchPolicy,
    logs: &mut Vec<String>,
) -> Result<RunOutcome, String> {
    let context_started = std::time::Instant::now();
    let prepared = prepare(rt, args).await?;
    logs.extend(prepared.logs.iter().cloned());
    units_reviewer_check(args.lens_mode, &prepared.profile)?;
    units_samples_check(args.lens_mode, args.lens_samples)?;
    let mut rc = match context_phase(agent, rt, args, &prepared, logs).await? {
        ContextOutcome::Skipped { reason } => return Ok(RunOutcome::Skipped { reason }),
        ContextOutcome::Preflight { summary } => return Ok(RunOutcome::Preflight { summary }),
        ContextOutcome::Ready(rc) => rc,
    };
    let context_seconds = context_started.elapsed().as_secs_f64();
    let lenses_started = std::time::Instant::now();
    let profile = &prepared.profile;
    let lens_agent = lens_agent_for(profile)?.to_owned();
    let label_map = foci_label_for(profile)?;
    let has_bot_comments = args.bot_comments
        && js::get(&rc.pr_context, "botComments")
            .and_then(Value::as_array)
            .is_some_and(|b| !b.is_empty());
    let answer_model = args
        .question_model
        .clone()
        .unwrap_or_else(|| DEFAULT_QUESTION_MODEL.to_owned());
    let (mut lens_mode, auto_log) = choose_lens_mode(
        args.lens_mode,
        auto_mode_lines(
            rc.plan.incremental_scope.is_some(),
            rc.plan.churn,
            &rc.pr_context,
        ),
    );
    logs.extend(auto_log);
    let plain_context = lens_mode
        .plain
        .then(|| plain_context_for(&rc.pr_context, logs));
    let picked_units = if lens_mode.units {
        let picked = pick_run_units(rt, args, &rc)?;
        logs.extend(units_logs(
            &picked,
            args.max_units.unwrap_or(DEFAULT_MAX_UNITS),
            prepared.anchor_checkouts,
            effective_unit_samples(args),
        ));
        let (kept, choice, log) = units_fallback(picked, lens_mode);
        lens_mode = choice;
        logs.extend(log);
        kept
    } else {
        None
    };
    let unit_context = picked_units
        .as_ref()
        .map(|_| plain_context_for(&rc.pr_context, logs));
    let units_input =
        picked_units
            .as_ref()
            .zip(unit_context.as_deref())
            .map(|(picked, context)| {
                let scopes = unit_rule_scopes(prepared.conventions.file_path(), logs);
                logs.push(unit_rules_log(&picked.units, &scopes));
                let rules = unit_rule_files(
                    &crate::context::private_dir_for(rt, &prepared.repo, &args.pr).join("rules"),
                    prepared.conventions.file_path(),
                    logs,
                );
                UnitsInput {
                    rules,
                    picked,
                    context,
                    anchor_note: unit_anchor_note(
                        &prepared.cross_repo_note,
                        prepared.anchor_checkouts,
                    ),
                    samples: effective_unit_samples(args),
                }
            });
    let mut exposure = DiffExposure::default();
    // The units cover the whole PR, so a units run is never split.
    let parts = if lens_mode.units {
        Vec::new()
    } else {
        split_parts(args, &rc, &prepared.repo, logs)
    };
    let mut passes = Vec::new();
    let mut before_dispatch = lenses_started.elapsed().as_secs_f64();
    // Every part is built before the first dispatch, so a part that cannot
    // be built costs nothing and the review falls back to one pass.
    let part_contexts: Vec<ReviewContext> = if parts.len() > 1 {
        match parts
            .iter()
            .enumerate()
            .map(|(i, files)| part_context(args, &prepared, &rc, files, i + 1))
            .collect::<Result<Vec<_>, String>>()
        {
            Ok(built) => built,
            Err(e) => {
                logs.push(format!("Split review not used, one lens pass instead: {e}"));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let split = if part_contexts.is_empty() {
        None
    } else {
        let mut lines = Vec::new();
        let (mut budget, mut groups) = (0.0, 0.0);
        let count = part_contexts.len();
        for (i, mut part) in part_contexts.into_iter().enumerate() {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            lines.push(part.plan.churn.round() as u64);
            budget += part.plan.lens_budget;
            groups += part.plan.group_count;
            logs.push(format!(
                "Split part {} of {count}: {} files, {} changed lines, {} lenses planned.",
                i + 1,
                part.plan.files.len(),
                part.plan.churn,
                part.plan.lens_plan.len()
            ));
            let pass = lens_pass(
                agent,
                rt,
                args,
                policy,
                &prepared,
                &mut part,
                &LensPassInput {
                    lens_agent: &lens_agent,
                    label_map: &label_map,
                    with_bot: i == 0 && has_bot_comments,
                    answer_model: &answer_model,
                    plain_context: plain_context.as_deref(),
                    units: None,
                },
                &mut exposure,
                logs,
            )
            .await?;
            before_dispatch += pass.prep_seconds;
            passes.push(pass);
        }
        rc.plan.lens_plan = passes.iter().flat_map(|p| p.slots.clone()).collect();
        // The merged plan's budget and groups are the parts' own, so a later
        // part's lenses do not read as over the whole-PR budget.
        rc.plan.lens_budget = budget;
        rc.plan.group_count = groups;
        #[allow(clippy::cast_precision_loss)]
        {
            rc.plan.lens_count = rc.plan.lens_plan.len() as f64;
        }
        Some(json!({"parts": count, "files": parts, "lines": lines}))
    };
    if split.is_none() {
        let pass = lens_pass(
            agent,
            rt,
            args,
            policy,
            &prepared,
            &mut rc,
            &LensPassInput {
                lens_agent: &lens_agent,
                label_map: &label_map,
                with_bot: has_bot_comments,
                answer_model: &answer_model,
                plain_context: plain_context.as_deref(),
                units: units_input.as_ref(),
            },
            &mut exposure,
            logs,
        )
        .await?;
        before_dispatch += pass.prep_seconds;
        passes.push(pass);
    }
    let after_dispatch = std::time::Instant::now();
    let lens_seconds: f64 = passes.iter().map(|p| p.lens_seconds).sum();
    let setup = if split.is_some() {
        whole_setup(rt, args, policy, &prepared, &rc, &lens_agent)?
    } else {
        passes[0].setup.clone()
    };
    let mut labels = Vec::new();
    let mut dispatches = Vec::new();
    let mut bot = None;
    let mut warmups = Vec::new();
    let mut question_parts = Vec::new();
    for pass in passes {
        labels.extend(pass.labels);
        dispatches.extend(pass.dispatches);
        bot = bot.or(pass.bot);
        warmups.extend(pass.warmup);
        question_parts.extend(pass.questions);
    }
    let lens_count = dispatches.len();
    dispatches.extend(bot);
    let mut warmups = warmups.into_iter();
    let warmup = warmups.next();
    let part_warmups: Vec<DispatchResult> = warmups.collect();
    let questions = merge_question_outcomes(question_parts, &setup);
    let plan_files: Vec<Option<Vec<String>>> =
        rc.plan.lens_plan.iter().map(|s| s.files.clone()).collect();
    let mut answers: Vec<Option<Value>> = dispatches.iter().map(answer_of).collect();
    if let Some(picked) = &picked_units {
        mark_unit_findings(
            &mut answers[..lens_count],
            &picked.units,
            effective_unit_samples(args),
            &rc.plan.files,
        );
    }
    let bot_vetting = if has_bot_comments {
        answers.get(lens_count).cloned().flatten()
    } else {
        None
    };

    let mut candidates = collect_candidates(
        &answers,
        &labels,
        has_bot_comments,
        js::get(&rc.pr_context, "botComments"),
        &rc.plan.files,
        rc.blast_radius.as_ref(),
        profile,
    )?;
    logs.extend(candidates.logs.iter().cloned());
    if let Some(picked) = &picked_units {
        for gap in unit_gaps(picked, effective_unit_samples(args)) {
            candidates.lens_not_reached.push(gap.surface.clone());
            candidates.lens_gaps.push(gap);
        }
    }
    let (lenses_unreturned, unreturned_log) =
        check_lenses_returned(&plan_files, &answers, &labels)?;
    logs.extend(unreturned_log);

    if let Some(q) = &questions {
        logs.push(format!(
            "Scenario questions: {} written by {} generator sample(s), {} asked after the merge, {} answered on {answer_model}, {} candidate(s) added ({} dropped out-of-diff), alongside the lenses.",
            q.generated,
            q.samples,
            q.questions.len(),
            q.answered,
            q.candidates.len(),
            q.dropped_out_of_diff
        ));
        candidates
            .all_candidates
            .extend(q.candidates.iter().cloned());
    }

    let evidence = resolve_evidence(
        &mut candidates.all_candidates,
        rc.delivery.diff_path.as_deref(),
        logs,
    );
    let prepared_at_pin_date = prepared.anchors_at_pin_date;
    Ok(RunOutcome::Reviewed(Box::new(ReviewOutcome {
        context_seconds,
        lenses_seconds: before_dispatch + lens_seconds + after_dispatch.elapsed().as_secs_f64(),
        prepared,
        bot_vetting,
        context: rc,
        lens_agent,
        labels,
        dispatches,
        warmup,
        part_warmups,
        split,
        candidates,
        lenses_unreturned,
        evidence,
        exposure,
        questions,
        lens_setup: Some(setup),
        lens_mode: Some(lens_mode),
        units: picked_units.map(|picked| UnitsOutcome {
            picked,
            anchors_at_pin_date: prepared_at_pin_date,
            samples: effective_unit_samples(args),
        }),
    })))
}

/// The parts a large pull request is reviewed in, or none: only a full
/// review (no incremental scope, no forced lens count) above
/// [`crate::split::SPLIT_ABOVE_LINES`] changed lines, unless `--no-split`.
fn split_parts(
    args: &RunArgs,
    rc: &ReviewContext,
    repo: &str,
    logs: &mut Vec<String>,
) -> Vec<Vec<String>> {
    if args.no_split
        || args.lenses.is_some()
        || rc.plan.incremental_scope.is_some()
        || rc.plan.churn <= crate::split::SPLIT_ABOVE_LINES
    {
        return Vec::new();
    }
    let name = repo.rsplit('/').next().unwrap_or(repo);
    let files = crate::split::file_churn(&rc.pr_context, &rc.plan.files);
    let parts = crate::split::plan_parts(&files, name);
    if parts.len() > 1 {
        logs.push(format!(
            "Split review: {} changed lines, so the lenses and scenario questions run as {} parts by module, and the panel and the report take them together (--no-split turns this off).",
            rc.plan.churn,
            parts.len()
        ));
    }
    parts
}

/// The review context of one part: the PR context narrowed to its files and
/// diff, and a lens plan built for that narrower PR.
fn part_context(
    args: &RunArgs,
    prepared: &Prepared,
    rc: &ReviewContext,
    files: &[String],
    n: usize,
) -> Result<ReviewContext, String> {
    let pr_context = crate::split::restrict(&rc.pr_context, files, &format!("part{n}"))?;
    let plan = crate::plan::build_plan(&crate::plan::PlanInput {
        pr_context: &pr_context,
        bookkeeping: None,
        wants_probe: false,
        force_full: true,
        pinned_sha: &args.head_sha,
        lenses: None,
        profile: &prepared.profile,
        light_no_logic: args.light_no_logic,
        partition_mode: args.partition_mode.as_deref(),
    })?;
    let mut part = rc.clone();
    part.delivery.diff_path = js::get(&pr_context, "diffPath")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| rc.delivery.diff_path.clone());
    part.delivery.diff_bytes = js::get(&pr_context, "diffBytes").and_then(Value::as_f64);
    part.pr_context = pr_context;
    part.plan = plan;
    Ok(part)
}

struct LensPassInput<'a> {
    lens_agent: &'a str,
    label_map: &'a serde_json::Map<String, Value>,
    with_bot: bool,
    answer_model: &'a str,
    /// The plain lens's `<context>` when the plain lens runs, `None` for the
    /// methodology lenses.
    plain_context: Option<&'a str>,
    /// The units that replace the lenses under `--lens-mode units`.
    units: Option<&'a UnitsInput<'a>>,
}

struct UnitsInput<'a> {
    picked: &'a PickedUnits,
    /// The PR's title and description, as the plain lens reads them.
    context: &'a str,
    anchor_note: String,
    /// The scoped rules written to the run's private directory.
    rules: Vec<UnitRule>,
    /// `--unit-samples` as this run uses it.
    samples: u32,
}

/// One pass of the lenses and the question stage over `rc`.
struct LensPass {
    /// The pass's lens slots, each naming its files.
    slots: Vec<LensSlot>,
    labels: Vec<String>,
    /// The lens dispatches only, in slot order.
    dispatches: Vec<DispatchResult>,
    bot: Option<DispatchResult>,
    warmup: Option<DispatchResult>,
    /// Seconds spent building the pass before its dispatches.
    prep_seconds: f64,
    lens_seconds: f64,
    questions: Option<QuestionOutcome>,
    setup: ReviewerSetup,
}

/// The plain lens's request, with the runtime-claim paragraph carried over
/// when `--runtime-confirm` put it on the methodology prompt it replaces.
fn keep_runtime_paragraph(replaced: &str, mut plain: String) -> String {
    if replaced.ends_with(runtime_case::LENS_PARAGRAPH) {
        plain.push_str(runtime_case::LENS_PARAGRAPH);
    }
    plain
}

/// Turns a pass's methodology lens tasks into plain lens tasks: the plain
/// request over `plain_context`, which carries no thread decisions, and the
/// plain findings schema.
fn to_plain_lens(
    tasks: &mut [ReviewerTask],
    pr_number: &Value,
    repo: &str,
    plain_context: &str,
    diff_block: &str,
) {
    for t in tasks {
        t.prompt = keep_runtime_paragraph(
            &t.prompt,
            plain_lens_prompt(pr_number, repo, plain_context, diff_block),
        );
        t.schema = plain_lens_schema(&t.schema);
    }
}

/// The plain lens's setup: the lenses' own, with the plain system prompt
/// appended to the CLI's default rather than replacing it.
fn plain_setup(
    setup: &ReviewerSetup,
    conventions_path: Option<&str>,
    mode: &str,
    logs: &mut Vec<String>,
) -> ReviewerSetup {
    let mut plain = setup.clone();
    plain.append_system_prompt = true;
    let conventions = match conventions_path {
        None => None,
        Some(p) => match std::fs::read_to_string(p) {
            Ok(text) => Some(text),
            Err(e) => {
                logs.push(format!(
                    "Lens mode {mode}: the conventions file {p} could not be read ({e}); the {mode} lens runs without them."
                ));
                None
            }
        },
    };
    plain.agent.body = plain_lens_system(conventions.as_deref());
    plain
}

/// The tools a unit reads with. Bash keeps the read-only rule and the
/// disk-walk refusals the agent adds for it.
pub const UNIT_TOOLS: [&str; 4] = ["Read", "Grep", "Glob", "Bash"];

/// The units' setup: the lens model and cwd, [`UNIT_TOOLS`], and `system`
/// ([`crate::prompts::units_system`]) appended to Claude Code's default
/// system prompt, the same bytes for the warm-up and every unit.
fn units_setup(setup: &ReviewerSetup, system: String) -> ReviewerSetup {
    let mut units = setup.clone();
    units.append_system_prompt = true;
    units.agent.tools = UNIT_TOOLS.iter().map(|t| (*t).to_owned()).collect();
    units.agent.body = system;
    units
}

/// A scoped convention rule written to its own file for the units to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitRule {
    pub file: PathBuf,
    /// Its `paths:` globs.
    pub globs: Vec<String>,
}

impl UnitRule {
    fn matches(&self, files: &[&str]) -> bool {
        self.globs.iter().any(|g| {
            tribunal_context::load_conventions::Glob::compile(g)
                .is_ok_and(|re| files.iter().any(|f| re.test(f)))
        })
    }
}

/// Writes each convention rule of `conventions` scoped to a changed file
/// (as load-conventions rendered it, from the base branch) to its own file
/// under `dir`, which only this user can read: it can hold a private
/// repository's rules. CLAUDE.md files and unscoped rules are left out.
///
/// # Errors
/// When `dir` or a file cannot be written.
pub fn write_rule_files(dir: &std::path::Path, conventions: &str) -> Result<Vec<UnitRule>, String> {
    let rules = crate::prompts::scoped_rules(conventions);
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    tribunal_context::anchor_checkouts::private_dir(dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for (path, block) in rules {
        let body = block.split_once('\n').map_or("", |(_, b)| b);
        let body = body
            .rsplit_once("===== END FILE:")
            .map_or(body, |(text, _)| text);
        let Ok(Some(globs)) = tribunal_context::load_conventions::scope_of(body) else {
            continue;
        };
        let file = dir.join(path.replace('/', "__"));
        std::fs::write(&file, body).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        out.push(UnitRule { file, globs });
    }
    Ok(out)
}

/// The run's scoped rules, written under its private directory, with a log
/// line when they cannot be.
fn unit_rule_files(
    dir: &std::path::Path,
    conventions_path: Option<&str>,
    logs: &mut Vec<String>,
) -> Vec<UnitRule> {
    let Some(text) = conventions_path.and_then(|p| std::fs::read_to_string(p).ok()) else {
        return Vec::new();
    };
    match write_rule_files(dir, &text) {
        Ok(rules) => rules,
        Err(e) => {
            logs.push(format!("Lens mode units: the scoped rules could not be written for the units ({e}); the units are pointed to none."));
            Vec::new()
        }
    }
}

/// The head files the units' system text carries, with a log line naming
/// them. Empty without the diff on disk.
fn unit_context_pack(
    delivery: &DiffDelivery,
    head: &std::path::Path,
    logs: &mut Vec<String>,
) -> crate::units::ContextPack {
    let Some(diff) = delivery
        .diff_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
    else {
        return crate::units::ContextPack::default();
    };
    let pack = crate::units::context_pack(
        &diff,
        |f| read_head_file(head, f),
        crate::units::CONTEXT_PACK_CHARS,
    );
    logs.push(format!(
        "Lens mode units: the system text carries {} head file(s) ({} chars): {}{}",
        pack.files.len(),
        pack.text.len(),
        pack.files.join(", "),
        if pack.left_out.is_empty() {
            String::new()
        } else {
            format!("; left out for size: {}", pack.left_out.join(", "))
        }
    ));
    pack
}

/// The convention rules a unit can be pointed to: those scoped by `paths:`
/// to a file this PR changes, with their globs. Read from the run's
/// conventions file; `CLAUDE.md` and unscoped rules are left out.
fn unit_rule_scopes(
    conventions_path: Option<&str>,
    logs: &mut Vec<String>,
) -> Vec<(String, Vec<String>)> {
    match conventions_path.map(|p| (p, std::fs::read_to_string(p))) {
        None => Vec::new(),
        Some((_, Ok(text))) => crate::prompts::rule_scopes(&text),
        Some((p, Err(e))) => {
            logs.push(format!(
                "Lens mode units: the conventions file {p} could not be read ({e}); the units are pointed to no rule."
            ));
            Vec::new()
        }
    }
}

/// One log line naming the rules each unit's file points to.
fn unit_rules_log(units: &[Unit], rules: &[(String, Vec<String>)]) -> String {
    let mut seen = std::collections::BTreeSet::new();
    let pointed: Vec<String> = units
        .iter()
        .filter(|u| seen.insert(u.file.as_str()))
        .filter_map(|u| {
            let refs = crate::prompts::rules_for(rules, &[u.file.as_str()]);
            (!refs.is_empty()).then(|| format!("{}: {}", u.file, refs.join(", ")))
        })
        .collect();
    format!(
        "Lens mode units: the scoped rules each changed file falls under, written to the run's private directory and named in the requests of the units they apply to{}",
        if pointed.is_empty() {
            ": none applies.".to_owned()
        } else {
            format!(" ({}).", pointed.join("; "))
        }
    )
}

/// The plain lens's findings schema, with `runtimeClaim` when the methodology
/// task it replaces asked for one under `--runtime-confirm`.
fn plain_lens_schema(replaced: &Value) -> Value {
    if replaced
        .pointer("/properties/findings/items/properties/runtimeClaim")
        .is_some()
    {
        schemas::plain_lens_findings_with_runtime_claim()
    } else {
        schemas::plain_lens_findings()
    }
}

/// The lenses a pass dispatches: `--lens-mode plain` keeps one lens over the
/// whole pass, then `--lens-samples` repeats each. The pass counts this plan
/// as its `lensCount`, as a split review already did over its parts.
fn dispatched_lens_plan(plan: &[LensSlot], plain: bool, samples: u32) -> Vec<LensSlot> {
    let kept: Vec<LensSlot> = if plain {
        plan.iter()
            .take(1)
            .map(|s| LensSlot {
                focus: s.focus.clone(),
                files: if plan.len() > 1 {
                    None
                } else {
                    s.files.clone()
                },
            })
            .collect()
    } else {
        plan.to_vec()
    };
    sampled_lens_plan(&kept, samples)
}

/// The lenses' system prompt and setup for `rc`, after the light files left
/// the lenses' diff. Returns the setup, whether the methodology is shared,
/// whether the diff is in the system prompt, and the lenses' diff.
fn lens_setup(
    rt: &Runtime,
    args: &RunArgs,
    policy: &DispatchPolicy,
    prepared: &Prepared,
    rc: &mut ReviewContext,
    lens_agent: &str,
    logs: &mut Vec<String>,
) -> Result<(ReviewerSetup, bool, bool, DiffDelivery), String> {
    let lens_delivery = lens_delivery(&rc.delivery, &rc.plan.light_files, logs);
    if lens_delivery.diff_path != rc.delivery.diff_path && rc.plan.group_count <= 1.0 {
        // The lenses' diff no longer holds the light files, so one group
        // reads all of it rather than a list that implies other lenses.
        for slot in &mut rc.plan.lens_plan {
            slot.files = None;
        }
    }
    let mut definition = agent_def::load(&rt.plugin_root, lens_agent)?;
    let shared = shared_reference(
        &prepared.methodology_path,
        prepared.conventions.file_path(),
        logs,
    );
    let diff = shared
        .as_ref()
        .and_then(|_| shared_diff(&lens_delivery, logs));
    if let Some((methodology, conventions)) = &shared {
        definition.body = lens_system_prompt(
            &definition.body,
            methodology,
            conventions.as_deref(),
            diff.as_deref(),
        );
    }
    let setup = ReviewerSetup {
        agent: definition,
        model: args.review_model.clone(),
        cwd: reviewer_cwd(rc, rt),
        timeout: policy.lens_timeout,
        concurrency: policy.concurrency,
        effort: policy.effort.clone(),
        append_system_prompt: false,
    };
    Ok((setup, shared.is_some(), diff.is_some(), lens_delivery))
}

/// The setup a split review's ranking reads: the lenses' system prompt over
/// the whole pull request, as an unsplit run would have had.
fn whole_setup(
    rt: &Runtime,
    args: &RunArgs,
    policy: &DispatchPolicy,
    prepared: &Prepared,
    rc: &ReviewContext,
    lens_agent: &str,
) -> Result<ReviewerSetup, String> {
    let mut whole = rc.clone();
    let mut quiet = Vec::new();
    let (setup, ..) = lens_setup(
        rt, args, policy, prepared, &mut whole, lens_agent, &mut quiet,
    )?;
    Ok(setup)
}

#[allow(clippy::too_many_arguments)]
async fn lens_pass<A: Agent>(
    agent: &A,
    rt: &Runtime,
    args: &RunArgs,
    policy: &DispatchPolicy,
    prepared: &Prepared,
    rc: &mut ReviewContext,
    input: &LensPassInput<'_>,
    exposure: &mut DiffExposure,
    logs: &mut Vec<String>,
) -> Result<LensPass, String> {
    let started = std::time::Instant::now();
    // One plain lens per pass: over the whole PR, or over one part of a split
    // review, so a large PR still gets one reader per module.
    let samples = effective_lens_samples(args);
    let plain = input.plain_context.is_some();
    let planned = if plain {
        1.min(rc.plan.lens_plan.len())
    } else {
        rc.plan.lens_plan.len()
    };
    rc.plan.lens_plan = dispatched_lens_plan(&rc.plan.lens_plan, plain, samples);
    #[allow(clippy::cast_precision_loss)]
    {
        rc.plan.lens_count = rc.plan.lens_plan.len() as f64;
    }
    if samples > 1 {
        logs.push(format!(
            "Lens samples: {samples} independent dispatches of each of the {planned} planned lenses ({} in all); the pre-panel dedup merges the claims they share.",
            rc.plan.lens_plan.len()
        ));
    }
    let (setup, shared, diff_in_prompt, lens_delivery) =
        lens_setup(rt, args, policy, prepared, rc, input.lens_agent, logs)?;
    for line in tribunal_core::lang::support(&rc.plan.all_pr_files).log_lines() {
        if !logs.contains(&line) {
            logs.push(line);
        }
    }
    let profile = &prepared.profile;
    let foci: Vec<Value> = rc.plan.lens_plan.iter().map(|s| s.focus.clone()).collect();
    let mut labels = lens_labels(&foci, input.label_map);
    // In units mode the methodology prompts below only feed the questions, so
    // their diff receipts are not counted.
    let mut not_dispatched = DiffExposure::default();
    let methodology_exposure = if input.units.is_some() {
        &mut not_dispatched
    } else {
        &mut *exposure
    };

    let pr_number = args.pr.parse::<u64>().map_or(json!(args.pr), |n| json!(n));
    let high_risk = js::get(profile, "highRiskSurface");
    let mut tasks = Vec::new();
    let reference = if shared {
        if diff_in_prompt {
            LensReference::SharedWithDiff
        } else {
            LensReference::Shared
        }
    } else {
        LensReference::Paths {
            methodology_line: &rc.methodology_line,
            conventions: &prepared.conventions,
        }
    };
    for (i, slot) in rc.plan.lens_plan.iter().enumerate() {
        let prompt = lens_dispatch_prompt(
            &LensPromptInput {
                pr_number: &pr_number,
                repo: &prepared.repo,
                jira_ticket: js::get(&rc.pr_context, "jiraTicket"),
                context_block: &rc.decisions.context_block,
                dependents: &rc.dependents,
                high_risk_surface: high_risk,
                focus: &slot.focus,
                files: slot.files.as_deref(),
            },
            &lens_delivery,
            &reference,
            methodology_exposure,
        )?;
        let mut task = lens_task(format!("lens:{}", i + 1), prompt);
        let lens_files = slot.files.as_deref().unwrap_or(&rc.plan.files);
        if args.runtime_confirm && !args.no_refuters && can_run_a_case(lens_files) {
            task.prompt.push_str(runtime_case::LENS_PARAGRAPH);
            task.schema = schemas::findings_with_runtime_claim();
        }
        tasks.push(task);
    }
    if input.with_bot {
        let prompt = bot_vetting_prompt(
            &args.pr,
            &prepared.repo,
            &to_js_string(js::get(&rc.pr_context, "botCommentsPath")),
        );
        tasks.push(bot_task(if shared {
            format!("{SHARED_REFERENCE_NOTICE}\n\n{prompt}")
        } else {
            prepared
                .conventions
                .reviewer_prompt(&rc.methodology_line, &prompt)
        }));
    }
    let lens_count = rc.plan.lens_plan.len();
    let plan_files: Vec<Option<Vec<String>>> =
        rc.plan.lens_plan.iter().map(|s| s.files.clone()).collect();
    let lens_prompts: Vec<String> = tasks
        .iter()
        .take(lens_count)
        .map(|t| t.prompt.clone())
        .collect();
    let lens_schema = tasks
        .first()
        .map_or_else(schemas::findings, |t| t.schema.clone());
    // The plain lens replaces the methodology lenses' request and system
    // prompt only; the questions above keep the methodology lenses' setup and
    // prompts, so the arm differs in the lenses alone.
    let mut dispatched = lens_count;
    let lens_dispatch_setup = if let Some(units) = input.units {
        let bot = if input.with_bot { tasks.pop() } else { None };
        // Each unit receives the diff block once.
        let diff_block = lens_delivery.lens_diff_block(&mut exposure.clone())?;
        for _ in &units.picked.units {
            lens_delivery.lens_diff_block(exposure)?;
        }
        let pack = unit_context_pack(&lens_delivery, &reviewer_cwd(rc, rt), logs);
        let head = unit_prompt_head(
            &pr_number,
            &prepared.repo,
            units.context,
            &diff_block,
            &units.anchor_note,
        );
        let system = crate::prompts::units_system(&crate::prompts::UnitsSystem {
            profile: &prepared.profile,
            head: &head,
            pack: &pack.text,
        });
        logs.push(format!(
            "Lens mode units: the units' shared system text is {} bytes.",
            system.len()
        ));
        let d = unit_dispatch(units, bot);
        tasks = d.tasks;
        labels = d.labels;
        dispatched = labels.len();
        rc.plan.lens_plan = d.slots;
        #[allow(clippy::cast_precision_loss)]
        {
            rc.plan.lens_count = dispatched as f64;
        }
        units_setup(&setup, system)
    } else if let Some(plain_context) = input.plain_context {
        // The methodology prompts above already counted this lens's diff
        // receipt, so the plain block is built against a scratch counter.
        let diff_block = lens_delivery.lens_diff_block(&mut exposure.clone())?;
        to_plain_lens(
            &mut tasks[..lens_count],
            &pr_number,
            &prepared.repo,
            plain_context,
            &diff_block,
        );
        let plain = plain_setup(&setup, prepared.conventions.file_path(), "plain", logs);
        logs.push(format!(
            "Lens mode plain: one lens per pass with a plain review prompt and no methodology ({}); the scenario questions keep the methodology setup.",
            if plain.agent.body.len() > PLAIN_LENS_SYSTEM.len() { "with the repo's conventions" } else { "no conventions" }
        ));
        plain
    } else {
        setup.clone()
    };
    let question_inputs = args.scenario_questions.map(|samples| QuestionInputs {
        lens_setup: &setup,
        answer_model: input.answer_model,
        samples,
        lens_prompts: &lens_prompts,
        lens_files: &plan_files,
        lens_schema: &lens_schema,
        generator_prompt: generator_prompt(diff_in_prompt, rc.delivery.diff_path.as_deref()),
        pr_files: &rc.plan.files,
        repo_files: &rc.repo_files,
        blast_radius: rc.blast_radius.as_ref(),
    });
    let prep_seconds = started.elapsed().as_secs_f64();
    let LensesAndQuestions {
        mut dispatches,
        warmup,
        lens_seconds,
        questions,
    } = lenses_with_questions(
        agent,
        &lens_dispatch_setup,
        &tasks,
        // The units share their own system text, which a warm-up writes once.
        shared || input.units.is_some(),
        question_inputs.as_ref(),
    )
    .await;
    let bot = if input.with_bot && dispatches.len() > dispatched {
        dispatches.split_off(dispatched).into_iter().next()
    } else {
        None
    };
    // A slot with no file list reads the whole pass; in a split review that
    // is the part, so the merged plan names it.
    let slots = rc
        .plan
        .lens_plan
        .iter()
        .map(|s| LensSlot {
            focus: s.focus.clone(),
            files: s.files.clone().or_else(|| Some(rc.plan.files.clone())),
        })
        .collect();
    Ok(LensPass {
        slots,
        labels,
        dispatches,
        bot,
        warmup,
        prep_seconds,
        lens_seconds,
        questions,
        setup,
    })
}

/// One question outcome from the passes of a split review: counts summed,
/// questions, candidates, dispatches and records in part order, and the
/// ranking reading `setup`.
fn merge_question_outcomes(
    parts: Vec<QuestionOutcome>,
    setup: &ReviewerSetup,
) -> Option<QuestionOutcome> {
    if parts.len() <= 1 {
        return parts.into_iter().next();
    }
    let mut parts = parts.into_iter();
    let mut merged = parts.next()?;
    for q in parts {
        merged.generated += q.generated;
        merged.questions.extend(q.questions);
        merged.answered += q.answered;
        merged.candidates.extend(q.candidates);
        merged.dropped_out_of_diff += q.dropped_out_of_diff;
        merged.skipped_no_logic += q.skipped_no_logic;
        merged.dispatches.extend(q.dispatches);
        merged.seconds += q.seconds;
        merged.records.extend(q.records);
    }
    for (i, record) in merged.records.iter_mut().enumerate() {
        if record.get("position").is_some() {
            record["position"] = json!(i + 1);
        }
    }
    merged.setup = Some(setup.clone());
    Some(merged)
}

/// One dispatch outside the reviewer fan-out: a scribe or mechanic step.
#[allow(clippy::too_many_arguments)]
async fn dispatch_one<A: Agent>(
    agent: &A,
    def: &AgentDef,
    label: &str,
    prompt: String,
    model: &str,
    effort: Option<&String>,
    schema: Option<Value>,
    cwd: &std::path::Path,
) -> DispatchResult {
    let mut req = DispatchRequest::new(label, prompt, cwd);
    req.system_prompt = Some(def.body.clone());
    req.model = Some(model.to_owned());
    req.effort = effort.cloned();
    req.tools = def.tools.clone();
    req.schema = schema;
    req.timeout = Duration::from_secs(30 * 60);
    agent.run(&req).await
}

#[derive(Debug)]
pub struct VerifyOutcome {
    /// Wall-clock seconds of the dedup stage and of the panel stage, which
    /// excludes the completeness critic (`panel.critic_seconds`).
    pub dedup_seconds: f64,
    pub panel_seconds: f64,
    pub dedup: Dedup,
    pub typecheck: Option<TypecheckRun>,
    /// Which directory stood for the reviewed repo when the typecheck ran.
    pub repo_cwd: RepoCwd,
    /// Whether the reviewed tree had anything for a typecheck to check.
    pub typecheck_applies: bool,
    /// The manifests that differ between the checkout that supplied the
    /// installed packages and the reviewed commit. Empty when none ran.
    pub deps_drift: Vec<String>,
    pub grounded: Grounded,
    pub gate: GroundedGate,
    /// `runtimeChecks`: what `--runtime-confirm` ran, `None` without it.
    pub runtime: Option<Value>,
    pub panel: PanelOutcome,
    pub verdicts: Verdicts,
    pub dispatches: Vec<(String, DispatchResult)>,
    /// Where the external heads left their artifacts.
    pub vote_dir: Option<PathBuf>,
    /// A tree made for the heads alone, and whether it is a plain clone.
    pub external_tree: Option<(String, bool)>,
    /// `VOTE_DIR`: the probe's directory, else the shared fallback.
    pub vote_dir_path: PathBuf,
    /// `externalProbeAnswered`: null when no probe ran.
    pub probe_answered: Option<bool>,
    pub external_cwd: Option<String>,
    /// The refuters' share of the diff exposure.
    pub exposure: DiffExposure,
    /// What the scenario-question ranking did after the panel; `None` when
    /// it did not run.
    pub question_rank: Option<Value>,
    /// What the verifiedBy repairs did before the evidence gate, for the row's
    /// `verifiedByRepair`.
    pub anchor_repair: Value,
}

fn output_of(results: &[&DispatchResult]) -> f64 {
    results
        .iter()
        .flat_map(|d| d.model_usage().into_values())
        .map(|u| u.output_tokens as f64)
        .sum()
}

/// The Verify phase up to the "Verify done" line.
///
/// # Errors
/// Where the workflow throws.
#[allow(clippy::too_many_lines)]
pub async fn verify_phase<A: Agent>(
    agent: &A,
    rt: &Runtime,
    args: &RunArgs,
    policy: &DispatchPolicy,
    review: &ReviewOutcome,
    logs: &mut Vec<String>,
) -> Result<VerifyOutcome, String> {
    let all = &review.candidates.all_candidates;
    let mut dispatches = Vec::new();
    let dedup_started = std::time::Instant::now();
    // `tribunal panel` judges each given claim on its own: a merge would
    // fold two labelled claims into one verdict.
    let dedup = if all.len() >= 2 && !args.panel_only {
        let scribe = agent_def::load(&rt.plugin_root, "tribunal-scribe")?;
        let res = dispatch_one(
            agent,
            &scribe,
            "dedup-candidates",
            dedup_prompt(all),
            "haiku",
            policy.effort.as_ref(),
            Some(schemas::dedup()),
            &rt.operator.cwd,
        )
        .await;
        let answer = answer_of(&res);
        dispatches.push(("dedup-candidates".to_owned(), res));
        apply_dedup(all, answer.as_ref(), logs)?
    } else {
        Dedup {
            panel_candidates: all.clone(),
            ..Dedup::default()
        }
    };
    let dedup_seconds = dedup_started.elapsed().as_secs_f64();
    let panel_started = std::time::Instant::now();
    let rc = &review.context;
    let pr_files = &rc.plan.files;
    // The grounded gate settles a finding without a panel, so `tribunal
    // panel` does not run it.
    let eligible = !args.panel_only
        && dedup.panel_candidates.iter().any(|c| {
            js::truthy(js::get(c, "mechanicalClaim"))
                || js::get(c, "file")
                    .and_then(Value::as_str)
                    .is_some_and(|f| language_of(f).is_some_and(|l| l.is_checked(f)))
        });
    let head = js::get(&rc.pr_context, "headRefOid");
    let pin_ok = js::truthy(js::get(&rc.head_pin, "ok"));
    let pinned = js::get(&rc.head_pin, "path")
        .and_then(Value::as_str)
        .filter(|_| pin_ok);
    let repo_cwd = repo_locator::resolve(
        &rt.tools,
        &review.prepared.repo,
        &rt.operator.cwd,
        std::env::var(ENV_REPO_DIR).ok().as_deref(),
    )
    .await;
    match &repo_cwd {
        RepoCwd::Ambient => {}
        RepoCwd::Resolved {
            dir,
            how,
            branch,
            head,
        } => logs.push(format!(
            "The working directory is not {}: the typecheck runs in {} ({how}; on {} at {}). Its dependencies and tsconfig come from that checkout, so a clone left on an old branch can skew the result",
            review.prepared.repo,
            dir.display(),
            branch.as_deref().unwrap_or("an unknown branch"),
            head.as_deref().unwrap_or("an unknown commit")
        )),
        RepoCwd::Unresolved { cwd_origin, .. } => logs.push(format!(
            "WARNING: the working directory is {}, not {}, and no local checkout of {} was found, so the typecheck cannot run. Run from a checkout of it or set {ENV_REPO_DIR}",
            cwd_origin.as_deref().unwrap_or("not a GitHub checkout"),
            review.prepared.repo,
            review.prepared.repo
        )),
    }
    let typecheck_cwd = repo_cwd.dir(&rt.operator.cwd).to_path_buf();
    let mut grounded = Grounded::default();
    let mut typecheck = None;
    if eligible && js::truthy(head) {
        let run = grounded_typecheck::run(
            &rt.tools,
            &review.prepared.repo,
            &args.pr,
            &to_js_string(head),
            pr_files,
            pinned,
            &typecheck_cwd,
            &rt.tmpdir,
        )
        .await;
        grounded = apply_typecheck_result(&run.text, pr_files, logs)?;
        typecheck = Some(run);
    }
    let pinned_tree = pinned.map(std::path::Path::new);
    let typecheck_applies = coverage_report::typecheck_applies(pinned_tree, pr_files);
    let mut deps_drift: Vec<String> = Vec::new();
    if let (Some(t), Some(tree)) = (&typecheck, pinned_tree) {
        if coverage_report::typecheck_ran(&t.text) {
            let top = match rt
                .tools
                .git(&["rev-parse", "--show-toplevel"], Some(&typecheck_cwd))
                .await
            {
                Ok(o) if o.ok() => PathBuf::from(o.stdout.trim_end_matches('\n')),
                _ => typecheck_cwd.clone(),
            };
            deps_drift = coverage_report::deps_drift(&top, tree);
            if !deps_drift.is_empty() {
                logs.push(format!(
                    "The typecheck ran on packages installed from {}, whose {} differ from the reviewed commit's",
                    top.display(),
                    deps_drift.join(", ")
                ));
            }
        }
    }
    let mut gate = grounded_gate(&dedup.panel_candidates, &grounded, pr_files, logs)?;
    let mut decided_without_panel = Vec::new();
    if args.no_refuters {
        let scribe = agent_def::load(&rt.plugin_root, "tribunal-scribe")?;
        let (kept, decided, res) = crate::pre_decided::check(
            agent,
            &scribe,
            std::mem::take(&mut gate.panel_input),
            js::get(&rc.pr_context, "inThreadDecisions"),
            &rc.decisions.operator_decisions,
            "sonnet",
            policy.effort.as_ref(),
            &rt.operator.cwd,
            logs,
        )
        .await;
        gate.panel_input = kept;
        decided_without_panel = decided;
        if let Some(res) = res {
            dispatches.push((crate::pre_decided::LABEL.to_owned(), res));
        }
    }
    let raised_without_panel = if args.no_refuters {
        gate.panel_input.clone()
    } else {
        Vec::new()
    };
    if args.no_refuters {
        let n = crate::verify::skip_refuters(&mut gate);
        logs.push(format!(
            "Refutation panel off: {n} candidate(s) survive without one (--refuters runs it)."
        ));
    }

    // The availability probe: which CLIs exist, and a tree for them to read.
    // Outside heads only vote on panels and run the clean-verdict sweep, so
    // with the panel off they do not run at all.
    let flags = PanelFlags {
        force_codex: args.codex == Some(true) && !args.no_refuters,
        no_codex: args.codex == Some(false) || args.no_refuters,
        force_gemini: args.gemini == Some(true) && !args.no_refuters,
        no_gemini: args.gemini == Some(false) || args.no_refuters,
        force_batch: args.batch_panels == Some(true),
        no_batch: args.batch_panels == Some(false),
        lone_refuter: true,
    };
    let any_candidate = !dedup.panel_candidates.is_empty();
    let probe = if any_candidate {
        !flags.no_codex || !flags.no_gemini
    } else {
        !flags.no_codex
    };
    let codex_installed = probe && heads::installed("codex");
    let gemini_installed = probe && heads::installed("gemini");
    let use_codex = codex_installed && (!flags.no_codex || flags.force_codex);
    let use_gemini = gemini_installed && flags.force_gemini;
    let mut external_tree = None;
    let mut external_cwd: Option<(String, bool)> = pinned.map(|p| {
        (
            p.to_owned(),
            js::get(&rc.head_pin, "kind") == Some(&json!("clone")),
        )
    });
    let wants_tree = js::truthy(head);
    if probe && wants_tree && external_cwd.is_none() && (use_codex || use_gemini) {
        let text = build_head_worktree(
            &rt.tools,
            &to_js_string(head),
            &review.prepared.repo,
            &args.pr,
            Some(&rt.operator.cwd),
            &rt.tmpdir,
        )
        .await;
        let pin = parse_head_worktree(Some(&json!(text.trim())))?;
        if let (true, Some(path)) = (pin.ok, pin.path) {
            let tree = (path, pin.kind == "clone");
            external_tree = Some(tree.clone());
            external_cwd = Some(tree);
        }
    }
    if use_codex {
        logs.push("Codex head enabled — default independent voter on every panel".into());
    }
    if use_gemini {
        logs.push(
            "Gemini head enabled — additive 3rd family on high-risk findings + Codex-slot fallback"
                .into(),
        );
    }
    if wants_tree && (use_codex || use_gemini) {
        logs.push(match &external_cwd {
            Some((_, clone)) => format!(
                "External refuters pinned to PR head {} ({})",
                if *clone { "clone (ambient cwd was not this repo)" } else { "worktree" },
                utf16_prefix_lossy(&to_js_string(head), 8)
            ),
            None => "Worktree AND fallback clone both failed — external refuters run in the orchestrator's ambient checkout (degraded, likely wrong repo)".into(),
        });
    }
    let vote_dir = if probe {
        let dir = mktemp_then_rmdir(&rt.tmpdir, &args.pr, Some(&rt.operator.cwd))
            .replace("peer-review-wt-", "peer-review-votes-");
        (!dir.is_empty() && std::fs::create_dir_all(&dir).is_ok()).then(|| PathBuf::from(dir))
    } else {
        None
    };
    let vote_dir_path = vote_dir.clone().unwrap_or_else(|| {
        let sha = js::get(&rc.pr_context, "headRefOid")
            .filter(|h| js::truthy(Some(h)))
            .map_or_else(|| "nosha".to_owned(), |h| to_js_string(Some(h)));
        PathBuf::from(format!(
            "{}/peer-review-votes-{}-{}",
            tribunal_context::proc::fallback_tmpdir(),
            args.pr,
            utf16_prefix_lossy(&sha, 8)
        ))
    });
    if vote_dir.is_none() {
        logs.push(format!("Artifact directory not resolved by the probe — falling back to {}. This path is shared by every run on this commit, so invocation counts read from it may include earlier runs.", vote_dir_path.display()));
    }
    if args.runtime_confirm && args.no_refuters {
        logs.push("Runtime confirmation skipped: its cases are evidence for the refutation panel, which --no-refuters turned off".into());
    }
    let runtime = if args.runtime_confirm && !args.panel_only && !args.no_refuters {
        let checkout = match rt
            .tools
            .git(&["rev-parse", "--show-toplevel"], Some(&typecheck_cwd))
            .await
        {
            Ok(o) if o.ok() => PathBuf::from(o.stdout.trim_end_matches('\n')),
            _ => typecheck_cwd.clone(),
        };
        let data_dir = vote_dir_path.join("runtime-cases");
        let setup = runtime_case::Setup {
            pr_files,
            tree: pinned_tree,
            checkout: &checkout,
            data_dir: &data_dir,
            timeout: runtime_case::CASE_TIMEOUT,
        };
        let record = runtime_case::confirm(&mut gate.panel_input, &setup).await;
        logs.push(format!(
            "Runtime confirmation: {} confirmed, {} passed, {} inconclusive, {} skipped; cases kept in {}",
            record["confirmed"], record["passed"], record["inconclusive"], record["skipped"],
            data_dir.display()
        ));
        Some(record)
    } else {
        None
    };

    let agents = PanelAgents {
        refuter: agent_def::load(&rt.plugin_root, "tribunal-refuter")?,
        strengthener: agent_def::load(&rt.plugin_root, "tribunal-strengthener")?,
        lens: agent_def::load(&rt.plugin_root, &review.lens_agent)?,
        scribe: agent_def::load(&rt.plugin_root, "tribunal-scribe")?,
    };
    let mut cross_repo = Vec::new();
    for a in js::get(&review.prepared.profile, "crossRepoAnchors")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
    {
        cross_repo.push("--cross-repo".to_owned());
        cross_repo.push(format!(
            "{}@{}",
            to_js_string(js::get(a, "repo")),
            to_js_string(js::get(a, "ref"))
        ));
    }
    let io = LiveIo {
        agent,
        agents,
        model: args.review_model.clone(),
        effort: policy.effort.clone(),
        reviewer_cwd: reviewer_cwd(rc, rt),
        operator_cwd: rt.operator.cwd.clone(),
        timeout: policy.lens_timeout,
        gate: std::sync::Arc::new(tokio::sync::Semaphore::new(policy.concurrency.max(1))),
        conventions: &review.prepared.conventions,
        methodology_line: &rc.methodology_line,
        heads: HeadSetup {
            vote_dir: vote_dir_path.clone(),
            external_cwd: external_cwd.as_ref().map(|(p, _)| PathBuf::from(p)),
            fallback_cwd: rt.operator.cwd.clone(),
            home: PathBuf::from(&rt.operator.home),
            codex_bin: "codex".into(),
            gemini_bin: "gemini".into(),
        },
        repo: review.prepared.repo.clone(),
        cross_repo,
        tools: rt.tools.clone(),
        dispatches: std::sync::Mutex::new(Vec::new()),
        output_tokens: std::sync::Mutex::new(0.0),
    };
    let mut exposure = DiffExposure::default();
    let diff_block = rc.delivery.refuter_diff_block(&mut exposure)?;
    let not_reached = &review.candidates.lens_not_reached;
    let uncovered = uncovered_files(pr_files, all);
    let siblings = if args.panel_only {
        Vec::new()
    } else {
        critic_siblings(rt, rc, pinned).await
    };
    let claims = &rc.decisions.retest_claims;
    // In `tribunal panel` every given finding is a retest target, so a nit
    // opens a panel and every finding ranks the same for the budget.
    let retest = |f: &Value| args.panel_only || is_retest_target(claims, f);
    let spent = || io.spent();
    let before: Vec<&DispatchResult> = review
        .dispatches
        .iter()
        .chain(dispatches.iter().map(|(_, d)| d))
        .collect();
    let pr_number = args.pr.parse::<u64>().map_or(json!(args.pr), |n| json!(n));
    let (critic_on, critic_log) = completeness_critic(args.panel_only, review.units.is_some());
    logs.extend(critic_log);
    let env = PanelEnv {
        pr_number: &pr_number,
        repo: &review.prepared.repo,
        pr_context: &rc.pr_context,
        profile: &review.prepared.profile,
        combined_decisions: &rc.decisions.combined_decisions,
        retest: &retest,
        diff_block: &diff_block,
        section_index: rc.section_index.as_ref(),
        diff_path: rc.delivery.diff_path.as_deref(),
        critic_gap: Some(CriticGap {
            not_reached,
            uncovered: &uncovered,
            siblings: &siblings,
        }),
        blast_radius: rc.blast_radius.as_ref(),
        file_count: rc.plan.file_count,
        critic: critic_on,
        flags,
        codex_installed,
        gemini_installed,
        external_cwd: external_cwd.as_ref().map(|(p, _)| p.as_str()),
        max_panels: policy.max_panels,
        max_agents: policy.max_agents,
        output_ceiling: policy.output_ceiling,
        spent: &spent,
        spent_before: output_of(&before),
        no_refuters: args.no_refuters,
        raised_without_panel: &raised_without_panel,
    };
    let mut panel = panel_phase(
        &io,
        &env,
        gate.panel_input.clone(),
        review.candidates.dropped_pre_panel.clone(),
        logs,
    )
    .await?;
    for gap in std::mem::take(&mut panel.unpaneled) {
        gate.confirmed.push(json!({
            "finding": gap,
            "grounded": {"verdict": null, "diagnostic": null}
        }));
    }
    relabel_unchanged_drops(
        &mut panel.dropped_pre_panel,
        &rc.plan.files,
        &rc.plan.all_pr_files,
        &rc.plan.light_files,
        rc.plan
            .prior_review
            .as_ref()
            .and_then(|p| js::get(p, "sha"))
            .and_then(Value::as_str),
    );
    let panel_seconds = (panel_started.elapsed().as_secs_f64() - panel.critic_seconds).max(0.0);
    dispatches.extend(io.dispatches.into_inner().expect("lock"));
    panel
        .verified
        .extend(decided_without_panel.into_iter().map(Some));
    let anchor_repair = crate::anchor_repair::repair_anchors(
        &rt.tools,
        js::get(&review.context.pr_context, "headRefOid").and_then(Value::as_str),
        &review.prepared.repo,
        &cross_repo_flags(&review.prepared.profile),
        &mut panel.verified,
        &mut gate.confirmed,
        logs,
    )
    .await;
    let verdicts = partition_results(
        &panel.verified,
        &gate.confirmed,
        panel.dropped_pre_panel.len(),
        logs,
    );
    Ok(VerifyOutcome {
        dedup_seconds,
        panel_seconds,
        dedup,
        typecheck,
        repo_cwd,
        typecheck_applies,
        deps_drift,
        grounded,
        gate,
        runtime,
        panel,
        verdicts,
        dispatches,
        vote_dir,
        external_tree,
        vote_dir_path,
        probe_answered: probe.then_some(true),
        external_cwd: external_cwd.map(|(p, _)| p),
        exposure,
        question_rank: None,
        anchor_repair,
    })
}

#[derive(Debug)]
pub struct SynthesisOutcome {
    pub synthesize_seconds: f64,
    pub prior: PriorCheck,
    pub prior_re_examined: Vec<Value>,
    pub surviving: Vec<Value>,
    pub verified_anchors: Value,
    pub ref_evidence: Value,
    pub verdict: Verdict,
    pub prompt: String,
    pub report: Report,
    /// The `riskPaths` files every lens that held them left unread for
    /// budget, which keep the verdict from APPROVE.
    pub unread_risk_files: Vec<String>,
    /// Whether a person should review the PR, from the run's coverage facts.
    pub needs_human: NeedsHuman,
    /// What the dispatches read outside the reviewed repo, and the critic's
    /// "not checked" list set against the lenses' commands.
    pub coverage: coverage_report::CoverageFacts,
    pub dispatches: Vec<(String, DispatchResult)>,
}

/// The changed files no candidate names, worked out here so the critic is
/// handed the set difference instead of asked to compute it.
fn uncovered_files(files: &[String], candidates: &[Value]) -> Vec<String> {
    let named: Vec<String> = candidates
        .iter()
        .map(|c| to_js_string(js::get(c, "file")))
        .filter(|f| !f.is_empty())
        .collect();
    files
        .iter()
        .filter(|f| {
            !named
                .iter()
                .any(|n| *f == n || f.ends_with(n.as_str()) || n.ends_with(f.as_str()))
        })
        .cloned()
        .collect()
}

/// Whether a lens over `files` is asked for runtime claims: only when one of
/// them is in a language the engine can run a case for. A claim about any
/// other file would be skipped, so asking for it costs tokens for nothing.
#[must_use]
pub fn can_run_a_case(files: &[String]) -> bool {
    files
        .iter()
        .any(|f| language_of(f).is_some_and(|l| l.has(Capability::RuntimeCase)))
}

/// The critic's sibling list: only when the critic will run and a pinned
/// checkout and the diff are on disk.
async fn critic_siblings(rt: &Runtime, rc: &ReviewContext, pinned: Option<&str>) -> Vec<String> {
    let (Some(dir), Some(diff_path)) = (pinned, rc.delivery.diff_path.as_deref()) else {
        return Vec::new();
    };
    if rc.plan.file_count <= 2.0 {
        return Vec::new();
    }
    let Ok(diff) = std::fs::read_to_string(diff_path) else {
        return Vec::new();
    };
    let symbols = tribunal_context::siblings::changed_symbols(&diff);
    let found = tribunal_context::siblings::find(
        &rt.tools,
        std::path::Path::new(dir),
        &symbols,
        &symbols.files,
    )
    .await;
    tribunal_context::siblings::render(&found)
}

fn cross_repo_flags(profile: &Value) -> Vec<String> {
    js::get(profile, "crossRepoAnchors")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .flat_map(|a| {
            [
                "--cross-repo".to_owned(),
                format!(
                    "{}@{}",
                    to_js_string(js::get(a, "repo")),
                    to_js_string(js::get(a, "ref"))
                ),
            ]
        })
        .collect()
}

/// The Synthesize phase up to the report as posted.
///
/// # Errors
/// Where the workflow throws, and when the synthesis returned no report.
pub async fn synthesize_phase<A: Agent>(
    agent: &A,
    rt: &Runtime,
    args: &RunArgs,
    policy: &DispatchPolicy,
    review: &ReviewOutcome,
    verify: &VerifyOutcome,
    logs: &mut Vec<String>,
) -> Result<SynthesisOutcome, String> {
    let synthesize_started = std::time::Instant::now();
    let rc = &review.context;
    let plan = &rc.plan;
    let profile = &review.prepared.profile;
    let head = js::get(&rc.pr_context, "headRefOid");
    let v = &verify.verdicts;
    let mut dispatches = Vec::new();

    let current: Vec<Value> = v
        .surviving
        .iter()
        .chain(&v.placed_aside)
        .filter_map(|r| js::get(r, "finding").cloned())
        .collect();
    let prior = prior_check(
        plan.incremental_scope.as_ref(),
        plan.prior_review.as_ref(),
        &current,
        &plan.import_adjacency,
        policy.prior_verify,
        logs,
    )?;
    let mut verified = Vec::new();
    if !prior.to_verify.is_empty() {
        let prior_review = plan.prior_review.clone().unwrap_or(Value::Null);
        let diff_body = rc.delivery.diff_body("");
        let tasks: Vec<ReviewerTask> = prior
            .to_verify
            .iter()
            .map(|p| ReviewerTask {
                label: format!(
                    "verify-prior:{}",
                    to_js_string(js::get(p, "file"))
                        .rsplit('/')
                        .next()
                        .unwrap_or("")
                ),
                prompt: verify_prior_prompt(
                    p,
                    &prior_review,
                    head,
                    &review.prepared.repo,
                    &diff_body,
                ),
                schema: schemas::prior_verification(),
            })
            .collect();
        let setup = ReviewerSetup {
            agent: agent_def::load(&rt.plugin_root, "finding-verifier")?,
            model: args.review_model.clone(),
            cwd: reviewer_cwd(rc, rt),
            timeout: policy.lens_timeout,
            concurrency: policy.concurrency,
            effort: policy.effort.clone(),
            append_system_prompt: false,
        };
        let results = dispatch_all(agent, &setup, &tasks).await;
        for ((p, t), res) in prior.to_verify.iter().zip(&tasks).zip(results) {
            verified.push(match (answer_of(&res), &res.exit) {
                (Some(a), _) => graded(p, Some(&a)),
                (None, Exit::SpawnFailed(_)) => dispatch_failed(p),
                (None, _) => graded(p, None),
            });
            dispatches.push((t.label.clone(), res));
        }
    }
    let re_examined = prior_re_examined(&verified, &prior, logs);

    let (group_rules, _) = group_by::rules(profile);
    // The synthesizer gets the findings as before; only the run data and the
    // "Findings by area" section carry the cluster keys.
    let (synthesis_surviving, surviving) =
        split_for_report(&surviving_for_synthesis(&v.surviving), &group_rules);
    let (anchored, payload) = anchored_payload(&synthesis_surviving);
    let relay = if anchored > 0 && js::truthy(head) {
        let head_s = to_js_string(head);
        let mut argv: Vec<String> = vec![
            "-".into(),
            head_s,
            "--repo".into(),
            review.prepared.repo.clone(),
            "--relay".into(),
        ];
        argv.extend(cross_repo_flags(profile));
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        Some(
            match resolve_verified_anchors::run(&argv, &payload, &rt.tools).await {
                Ok(data) => Relay {
                    ok: true,
                    data: Some(data),
                    reason: None,
                },
                Err(e) => Relay {
                    ok: false,
                    data: None,
                    reason: Some(e),
                },
            },
        )
    } else {
        None
    };
    let anchors = verified_anchors(anchored, head, &review.prepared.repo, relay.as_ref(), logs);

    let side = side_payloads(
        &v.placed_aside,
        &v.pre_decided,
        &v.tech_refuted,
        &v.surviving,
    );
    let baseline = baseline_description(plan.prior_review.as_ref());
    let pin_ok = js::truthy(js::get(&rc.head_pin, "ok"));
    let ref_ev = match js::get(&rc.head_pin, "path").and_then(Value::as_str) {
        Some(path) if pin_ok => {
            let (to_check, all) = ref_evidence_targets(&v.results);
            if all.is_empty() {
                json!({"ran": true, "checkedVotes": 0, "suspectVotes": 0, "suspects": []})
            } else {
                let missing = missing_identifiers(std::path::Path::new(path), &all);
                ref_evidence(&to_check, &missing, head, logs)
            }
        }
        _ => json!({"ran": false, "checkedVotes": 0, "suspectVotes": 0, "suspects": []}),
    };
    let mut verdict = verdict(
        &prior.outcome.carried,
        &re_examined,
        &surviving,
        profile,
        verify.panel.clean_sweep.as_ref(),
        review.lenses_unreturned.len(),
    )?;
    let scopes: Vec<Option<Vec<String>>> = plan.lens_plan.iter().map(|s| s.files.clone()).collect();
    let unread_risk = unread_risk_files(
        &review.candidates.lens_gaps,
        &scopes,
        &risk_path_rules(profile)?,
    );
    if !unread_risk.is_empty() {
        logs.push(format!(
            "No lens read {} (risk path) within its budget; the verdict cannot be APPROVE",
            unread_risk.join(", ")
        ));
    }
    verdict.guess = gated_by_coverage(verdict.guess, &unread_risk);
    let (guess, units_log) = units_gate(verdict.guess, review.units.as_ref());
    verdict.guess = guess;
    logs.extend(units_log);
    let prior_reviews = Value::Array(
        rc.decisions
            .prior_reviews
            .iter()
            .map(|r| r.to_value())
            .collect(),
    );
    let grounded_refuted = &verify.gate.refuted;
    let pr_number = args.pr.parse::<u64>().map_or(json!(args.pr), |n| json!(n));
    let prompt = synthesis_prompt(&SynthesisInput {
        pr_number: &pr_number,
        pr_context: &rc.pr_context,
        repo: &review.prepared.repo,
        incremental_fallback: plan.incremental_fallback.as_ref(),
        incremental_scope: plan.incremental_scope.as_ref(),
        all_pr_files: plan.all_pr_files.len(),
        baseline_description: &baseline,
        prior_review: plan.prior_review.as_ref(),
        carried_forward: &prior.outcome.carried,
        moot: &prior.outcome.moot,
        still_open: &prior.outcome.still_open,
        prior_re_examined: &re_examined,
        surviving: &synthesis_surviving,
        prior_reviews: &prior_reviews,
        pre_decided: &side.pre_decided,
        placed_aside: &side.placed_aside,
        tech_refuted: &side.tech_refuted,
        dropped_pre_panel: &verify.panel.dropped_pre_panel,
        grounded_refuted,
        debate_outcomes: &side.debate_outcomes,
        bot_vetting: review.bot_vetting.as_ref(),
        vet_bot_comments: args.bot_comments,
        critic_output: if review.units.is_some() && verify.panel.critic_output.is_empty() {
            UNITS_CRITIC_SKIPPED
        } else {
            &verify.panel.critic_output
        },
        clean_sweep: verify.panel.clean_sweep.as_ref(),
        refines_skipped_for_budget: &verify.panel.refines_skipped_for_budget,
        cost_breaker_fired: verify.panel.cost_breaker_fired.as_ref(),
        cost_degraded_stages: verify.panel.cost_degraded_stages.len(),
        verdict: verdict.guess,
        panel_off_by_flag: args.no_refuters_by_flag,
    });
    let scribe = agent_def::load(&rt.plugin_root, "tribunal-scribe")?;
    let res = dispatch_one(
        agent,
        &scribe,
        "synthesize",
        prompt.clone(),
        &args.review_model,
        policy.effort.as_ref(),
        None,
        &rt.operator.cwd,
    )
    .await;
    let text = res.text().map(str::to_owned);
    dispatches.push(("synthesize".to_owned(), res));
    let report = finish_report(
        text.as_deref(),
        verdict.guess,
        pin_ok,
        &ref_ev,
        head,
        &review.lenses_unreturned,
        review.labels.len(),
        logs,
    )?;
    let report = with_coverage(
        report,
        &format!(
            "{}{}{}",
            coverage_banner(&review.candidates.lens_gaps, &unread_risk),
            units_coverage_banner(review.units.as_ref()),
            light_files_banner(&plan.light_files)
        ),
    );
    let lens_calls: Vec<(String, Vec<coverage_report::Call>)> = review
        .labels
        .iter()
        .zip(&review.dispatches)
        .map(|(label, d)| (label.clone(), transcript_calls(d)))
        .collect();
    let other_calls: Vec<(String, String, Vec<coverage_report::Call>)> = verify
        .dispatches
        .iter()
        .map(|(label, d)| {
            (
                label.clone(),
                dispatch_kind(label).to_owned(),
                transcript_calls(d),
            )
        })
        .collect();
    let coverage = coverage_report::facts(
        &review.prepared.repo,
        &lens_calls,
        &other_calls,
        &verify.panel.critic_output,
    );
    let report = with_coverage(
        report,
        &coverage_report::typecheck_banner(
            verify.typecheck.as_ref().map(|t| t.text.as_str()),
            &review.prepared.repo,
            &verify.repo_cwd,
            verify.typecheck_applies,
        ),
    );
    let report = with_coverage(
        report,
        &coverage_report::deps_drift_banner(&verify.deps_drift, &verify.repo_cwd),
    );
    let report = with_coverage(report, &coverage.banner());
    // Reuse with_coverage only to append this harness-written section.
    let report = with_coverage(
        report,
        &cluster_sections(&surviving, &plan.all_pr_files, &group_rules),
    );
    let anchor_format = coverage_report::anchor_format(&anchors);
    if let Some(first) = anchor_format["files"].get(0).and_then(Value::as_str) {
        logs.push(format!(
            "{} verifiedBy anchor(s) name a file with a note after the path, such as `{first}`, so they were looked up in the reviewed repo and not found. A file in another repo is written `<repo-name>/<path>`.",
            anchor_format["annotatedUnresolved"]
        ));
    }
    let report = match (verdict.guess, risk_path_rules(profile)) {
        ("REQUEST CHANGES", Ok(rules)) => {
            match verdict_basis(&with_risk_path_surface(Some(&surviving), Some(&rules))) {
                Some(basis) => with_verdict_basis(report, &basis),
                None => report,
            }
        }
        _ => report,
    };
    let (nh_config, nh_warnings) = needs_human_config(profile);
    logs.extend(nh_warnings);
    let nh_rules = risk_path_rules(profile)?;
    let touched = touched_risk_files(&plan.all_pr_files, &nh_rules);
    let nh_results = results_with_risk_surface(&verify.verdicts.results, &nh_rules);
    let not_checked: Vec<String> = coverage
        .not_checked
        .iter()
        .map(|n| n.text.clone())
        .collect();
    let nh = needs_human(
        &NeedsHumanFacts {
            lenses_unreturned: &review.lenses_unreturned,
            lens_count: plan.lens_plan.len(),
            unread_risk_files: &unread_risk,
            touched_risk_files: &touched,
            typecheck_applies: verify.typecheck_applies,
            typecheck_text: verify.typecheck.as_ref().map(|t| t.text.as_str()),
            panel_skipped_for_budget: &verify.panel.panel_skipped_for_budget,
            cost_breaker_fired: verify.panel.cost_breaker_fired.as_ref(),
            results: &nh_results,
            critic_not_checked: &not_checked,
            incremental_fallback: plan.incremental_fallback.as_ref(),
        },
        &nh_config,
    );
    if nh.raised {
        let ids: Vec<&str> = nh.reasons.iter().map(|r| r.signal.as_str()).collect();
        logs.push(format!("needsHuman raised: {}", ids.join(", ")));
    }
    let report = with_needs_human_line(report, &nh);
    Ok(SynthesisOutcome {
        synthesize_seconds: synthesize_started.elapsed().as_secs_f64(),
        prior,
        prior_re_examined: re_examined,
        surviving,
        verified_anchors: anchors,
        ref_evidence: ref_ev,
        verdict,
        prompt,
        report,
        unread_risk_files: unread_risk,
        needs_human: nh,
        coverage,
        dispatches,
    })
}

fn transcript_calls(d: &DispatchResult) -> Vec<coverage_report::Call> {
    d.transcript
        .as_deref()
        .map(coverage_report::calls_in_transcript)
        .unwrap_or_default()
}

fn dispatch_kind(label: &str) -> &'static str {
    if label.starts_with("completeness-critic") {
        "critic"
    } else if label.starts_with("refute") {
        "refuter"
    } else {
        "other"
    }
}

/// APPROVE becomes COMMENT when a `riskPaths` file went unread for budget,
/// as it does when a lens returned nothing.
fn gated_by_coverage(guess: &'static str, unread_risk: &[String]) -> &'static str {
    if guess == "APPROVE" && !unread_risk.is_empty() {
        "COMMENT"
    } else {
        guess
    }
}

/// The report with the coverage lists above its draft comments, and the body
/// as posted recomputed from it.
fn with_coverage(report: Report, banner: &str) -> Report {
    if banner.is_empty() {
        return report;
    }
    let text = with_banners(&report.report, banner);
    Report {
        as_posted: strip_draft_comments_from_body(&text),
        report: text,
        corrected: report.corrected,
    }
}

/// A whole review, from the operator's arguments to the report.
#[derive(Debug)]
pub enum FullOutcome {
    Skipped {
        reason: String,
    },
    Preflight {
        summary: Value,
    },
    Reviewed {
        review: Box<ReviewOutcome>,
        verify: Box<VerifyOutcome>,
        synthesis: Box<SynthesisOutcome>,
        /// The metrics row and whether it landed; `None` when it could not be
        /// written at all.
        persisted: Option<crate::run_metrics::Persisted>,
        /// Step 4: `None` without `--post`.
        post: Option<crate::post::PostOutcome>,
    },
}

/// Removes the trees the run made: the pinned checkout and the typecheck's
/// own worktree. Best effort, as the workflow's teardown.
pub(crate) async fn teardown(rt: &Runtime, review: &ReviewOutcome, verify: Option<&VerifyOutcome>) {
    let pin = &review.context.head_pin;
    if js::truthy(js::get(pin, "ok")) {
        if let Some(path) = js::get(pin, "path").and_then(Value::as_str) {
            let clone = js::get(pin, "kind") == Some(&json!("clone"));
            remove_tree(&rt.tools, path, clone, &rt.operator.cwd).await;
        }
    }
    if let Some(wt) = verify
        .and_then(|v| v.typecheck.as_ref())
        .and_then(|t| t.created_worktree.as_deref())
    {
        let tc_cwd = verify.map_or(rt.operator.cwd.as_path(), |v| {
            v.repo_cwd.dir(&rt.operator.cwd)
        });
        remove_tree(&rt.tools, wt, false, tc_cwd).await;
    }
    if let Some((tree, clone)) = verify.and_then(|v| v.external_tree.as_ref()) {
        remove_tree(&rt.tools, tree, *clone, &rt.operator.cwd).await;
    }
}

/// # Errors
/// Where any phase fails. The run's trees are removed either way.
pub async fn run_full<A: Agent>(
    agent: &A,
    rt: &Runtime,
    args: &RunArgs,
    policy: &DispatchPolicy,
    logs: &mut Vec<String>,
) -> Result<FullOutcome, String> {
    let review = match run_review(agent, rt, args, policy, logs).await? {
        RunOutcome::Skipped { reason } => return Ok(FullOutcome::Skipped { reason }),
        RunOutcome::Preflight { summary } => return Ok(FullOutcome::Preflight { summary }),
        RunOutcome::Reviewed(r) => r,
    };
    let verify = match verify_phase(agent, rt, args, policy, &review, logs).await {
        Ok(v) => v,
        Err(e) => {
            teardown(rt, &review, None).await;
            return Err(e);
        }
    };
    let mut verify = verify;
    let rank_setup = ranking_setup(
        review.questions.as_ref(),
        review.lens_setup.as_ref(),
        args.block_min_worth,
    );
    if let (Some(n), None) = (args.block_min_worth, rank_setup) {
        logs.push(format!(
            "--block-min-worth {n} not applied: no ranking can run on this run (a panel-only run has no lens setup)."
        ));
    }
    if let Some(setup) = rank_setup {
        let head = js::get(&review.context.pr_context, "headRefOid")
            .and_then(Value::as_str)
            .unwrap_or(args.head_sha.as_str())
            .to_owned();
        let prompt = rank_prompt(
            &review.prepared.repo,
            &args.pr,
            &head,
            &verify.verdicts.surviving,
        );
        let v = &mut verify.verdicts;
        let rank_started = std::time::Instant::now();
        let (res, mut summary) = rank_and_place(
            agent,
            setup,
            prompt,
            &mut v.surviving,
            &mut v.placed_aside,
            args.block_min_worth,
        )
        .await;
        summary["seconds"] = json!((rank_started.elapsed().as_secs_f64() * 10.0).round() / 10.0);
        crate::questions::sync_results(&mut v.results, &v.surviving, &v.placed_aside);
        logs.push(format!(
            "Scenario-question ranking: {} ranked, {} moved to questions to review, {} kept in the report.",
            summary["ranked"], summary["movedToQuestionsToReview"], summary["keptInReport"]
        ));
        if let Some(n) = args.block_min_worth {
            logs.push(format!(
                "--block-min-worth {n}: {} kept finding(s) ranked below it or below the question bar, reported without blocking.",
                summary["belowBlocking"]
            ));
        }
        verify.dispatches.push(("question-rank".into(), res));
        verify.question_rank = Some(summary);
    }
    if !args.block_pre_existing {
        let head = &review.context.head_pin;
        let pinned = js::truthy(js::get(head, "ok"))
            .then(|| js::get(head, "path").and_then(Value::as_str))
            .flatten();
        let diff = review
            .context
            .delivery
            .diff_path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok());
        if let (Some(root), Some(diff)) = (pinned, diff) {
            let v = &mut verify.verdicts;
            let marked = crate::pre_existing::mark_pre_existing(
                &mut v.surviving,
                std::path::Path::new(root),
                &diff,
            );
            crate::questions::sync_results(&mut v.results, &v.surviving, &v.placed_aside);
            if marked.pre_existing > 0 {
                logs.push(format!(
                    "Pre-existing code: {} kept finding(s) quote only lines this pull request did not change; reported apart, not blocking.",
                    marked.pre_existing
                ));
            }
            if marked.newly_called > 0 {
                logs.push(format!(
                    "Pre-existing code: {} kept finding(s) quote only unchanged lines in code this pull request newly calls; they still count.",
                    marked.newly_called
                ));
            }
        }
    }
    let synthesis = synthesize_phase(agent, rt, args, policy, &review, &verify, logs).await;
    let persisted = match &synthesis {
        Ok(s) => {
            match crate::run_metrics::persist_phase(rt, args, policy, &review, &verify, s, logs) {
                Ok(p) => Some(p),
                Err(e) => {
                    logs.push(format!("METRICS ROW NOT WRITTEN — {e}"));
                    None
                }
            }
        }
        Err(_) => None,
    };
    let post = match (&synthesis, &persisted) {
        (Ok(s), Some(p)) if args.post => {
            let head = js::get(&review.context.pr_context, "headRefOid")
                .and_then(Value::as_str)
                .unwrap_or("");
            let cwd = reviewer_cwd(&review.context, rt);
            let input = crate::post::PostInput {
                metrics: &p.metrics,
                report: &s.report.report,
                verdict: s.verdict.guess,
                head_sha: head,
                repo: &review.prepared.repo,
                cross_repo_note: &review.prepared.cross_repo_note,
                cwd: &cwd,
                effort: policy.effort.as_ref(),
                choice: crate::post::PostChoice::default(),
            };
            let outcome = crate::post::post_phase(agent, rt, args, &input, logs).await;
            logs.push(match &outcome {
                crate::post::PostOutcome::Posted { url, verdict } => {
                    format!("Posted {verdict}: {url}")
                }
                crate::post::PostOutcome::Held(why) => format!("NOT POSTED — {why}"),
            });
            Some(outcome)
        }
        (_, None) if args.post => Some(crate::post::PostOutcome::Held(
            "no metrics row, so no footer can be built and nothing is posted".into(),
        )),
        _ => None,
    };
    teardown(rt, &review, Some(&verify)).await;
    Ok(FullOutcome::Reviewed {
        review,
        verify: Box::new(verify),
        synthesis: Box::new(synthesis?),
        persisted,
        post,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_picks_the_plain_lens_up_to_400_lines_and_a_flag_forces_one() {
        let (at, log) = choose_lens_mode(LensMode::Auto, 400.0);
        assert_eq!(
            at,
            LensModeChoice {
                plain: true,
                auto: true,
                units: false,
                units_fallback: false
            }
        );
        assert_eq!(
            log.as_deref(),
            Some("Lens mode auto: 400 changed lines, at most 400, so the plain lens runs.")
        );
        let (above, log) = choose_lens_mode(LensMode::Auto, 401.0);
        assert_eq!(
            above,
            LensModeChoice {
                plain: false,
                auto: true,
                units: false,
                units_fallback: false
            }
        );
        assert!(log.unwrap().contains("401 changed lines"));
        for lines in [10.0, 5000.0] {
            assert_eq!(
                choose_lens_mode(LensMode::Plain, lines),
                (
                    LensModeChoice {
                        plain: true,
                        auto: false,
                        units: false,
                        units_fallback: false
                    },
                    None
                )
            );
            assert_eq!(
                choose_lens_mode(LensMode::Methodology, lines),
                (
                    LensModeChoice {
                        plain: false,
                        auto: false,
                        units: false,
                        units_fallback: false
                    },
                    None
                )
            );
        }
    }

    #[test]
    fn units_runs_only_when_forced_and_auto_never_picks_it() {
        for lines in [0.0, 400.0, 401.0, 5000.0] {
            assert_eq!(
                choose_lens_mode(LensMode::Units, lines),
                (
                    LensModeChoice {
                        plain: false,
                        auto: false,
                        units: true,
                        units_fallback: false
                    },
                    None
                )
            );
            assert!(!choose_lens_mode(LensMode::Auto, lines).0.units);
            assert!(!choose_lens_mode(LensMode::Plain, lines).0.units);
            assert!(!choose_lens_mode(LensMode::Methodology, lines).0.units);
        }
    }

    #[test]
    fn units_mode_is_refused_on_a_profile_that_is_not_e2e() {
        assert_eq!(
            units_reviewer_check(LensMode::Units, &json!({"reviewer": "e2e"})),
            Ok(())
        );
        for reviewer in [json!("backend"), json!("frontend"), json!(null)] {
            let err =
                units_reviewer_check(LensMode::Units, &json!({"reviewer": reviewer})).unwrap_err();
            assert!(err.contains("--lens-mode units"), "{err}");
            assert!(
                err.contains(&format!("reviewer is {}", to_js_string(Some(&reviewer)))),
                "{err}"
            );
        }
        for other in [LensMode::Auto, LensMode::Plain, LensMode::Methodology] {
            assert_eq!(
                units_reviewer_check(other, &json!({"reviewer": "backend"})),
                Ok(())
            );
        }
    }

    #[test]
    fn auto_reads_the_whole_pr_on_an_incremental_review() {
        let pr = json!({"additions": 900, "deletions": 300});
        assert_eq!(auto_mode_lines(false, 120.0, &pr), 120.0);
        assert_eq!(auto_mode_lines(true, 120.0, &pr), 1200.0);
        assert!(
            !choose_lens_mode(LensMode::Auto, auto_mode_lines(true, 120.0, &pr))
                .0
                .plain
        );
    }

    #[test]
    fn the_plain_context_is_the_title_and_description_with_no_decisions() {
        let dir =
            std::env::temp_dir().join(format!("tribunal-plain-context-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("raw.json");
        let body = format!("Adds the widget cache.{}", "x".repeat(5000));
        std::fs::write(
            &raw,
            json!({"description": [{"author": "dev", "body": body}], "threadComments": [{"body": "DECISION keep the old cache"}]}).to_string(),
        )
        .unwrap();
        let pr = json!({
            "title": "Cache widgets",
            "rawPath": raw.to_string_lossy(),
            "inThreadDecisions": [{"decision": "DECISION keep the old cache"}],
        });
        let mut logs = Vec::new();
        let c = plain_context_for(&pr, &mut logs);
        assert!(c.starts_with("Title: Cache widgets\n\nDescription:\nAdds the widget cache.xxx"));
        assert!(!c.contains("DECISION"));
        assert_eq!(
            c.len(),
            "Title: Cache widgets\n\nDescription:\n\n\n".len() + 4000
        );
        assert!(logs.is_empty());

        let mut task = lens_task(
            "lens:1".into(),
            "Methodology request.\n<context>\nDECISION keep the old cache\n</context>".into(),
        );
        to_plain_lens(
            std::slice::from_mut(&mut task),
            &json!(7),
            "acme/web-app",
            &c,
            "DIFF",
        );
        assert!(task
            .prompt
            .contains("<context>\nTitle: Cache widgets\n\nDescription:\nAdds the widget cache."));
        assert!(!task.prompt.contains("DECISION"));
        assert_eq!(task.schema, schemas::plain_lens_findings());

        let gone = json!({"title": "t", "rawPath": dir.join("missing.json").to_string_lossy()});
        assert_eq!(
            plain_context_for(&gone, &mut logs),
            "Title: t\n\nDescription:\n\n\n"
        );
        assert_eq!(logs.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_plain_lens_keeps_the_runtime_claim_its_methodology_task_asked_for() {
        let mut task = lens_task("lens:1".into(), "x".into());
        task.schema = schemas::findings_with_runtime_claim();
        to_plain_lens(
            std::slice::from_mut(&mut task),
            &json!(7),
            "acme/web-app",
            "",
            "D",
        );
        assert_eq!(
            task.schema,
            schemas::plain_lens_findings_with_runtime_claim()
        );
    }

    #[test]
    fn lenses_get_a_diff_without_the_light_files() {
        let dir =
            std::env::temp_dir().join(format!("tribunal-lens-delivery-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pr.patch");
        let diff =
            "diff --git a/src/a.ts b/src/a.ts\n+a\ndiff --git a/yarn.lock b/yarn.lock\n+lock";
        std::fs::write(&path, diff).unwrap();
        let delivery = DiffDelivery {
            diff_path: Some(path.to_string_lossy().into_owned()),
            diff_bytes: Some(diff.len() as f64),
            head_pin: json!(null),
            head_sha: None,
        };
        let mut logs = Vec::new();
        let lens = lens_delivery(&delivery, &["yarn.lock".to_owned()], &mut logs);
        let lens_path = lens.diff_path.clone().unwrap();
        assert_ne!(Some(lens_path.clone()), delivery.diff_path);
        let text = std::fs::read_to_string(&lens_path).unwrap();
        assert_eq!(text, "diff --git a/src/a.ts b/src/a.ts\n+a");
        assert_eq!(lens.diff_bytes, Some(text.len() as f64));
        assert_eq!(lens_delivery(&delivery, &[], &mut logs), delivery);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uncovered_files_are_the_changed_files_no_candidate_names() {
        let files = ["src/a.ts", "src/b.ts", "src/c.ts"].map(String::from);
        let candidates = [
            json!({"file": "src/a.ts"}),
            json!({"file": "b.ts"}),
            json!({"file": ""}),
            json!({"title": "no file at all"}),
        ];
        assert_eq!(uncovered_files(&files, &candidates), vec!["src/c.ts"]);
        assert_eq!(uncovered_files(&files, &[]), files.to_vec());
    }

    #[test]
    fn an_unread_risk_file_turns_approve_into_comment_only() {
        let unread = ["src/auth/token.ts".to_owned()];
        assert_eq!(gated_by_coverage("APPROVE", &unread), "COMMENT");
        assert_eq!(
            gated_by_coverage("REQUEST_CHANGES", &unread),
            "REQUEST_CHANGES"
        );
        assert_eq!(gated_by_coverage("APPROVE", &[]), "APPROVE");
    }

    #[test]
    fn the_coverage_lists_go_above_the_draft_comments_and_are_posted() {
        let body = "## Verdict: COMMENT\n\nSummary.\n\n### Draft comments\n\n- src/a.ts:3 x";
        let r = Report {
            report: body.to_owned(),
            corrected: None,
            as_posted: strip_draft_comments_from_body(body),
        };
        let out = with_coverage(r.clone(), "\n\n---\n\n**Check by hand.** x");
        let at_list = out.report.find("Check by hand").unwrap();
        assert!(at_list < out.report.find("### Draft comments").unwrap());
        assert!(out.as_posted.contains("Check by hand"));
        assert!(!out.as_posted.contains("### Draft comments"));
        assert_eq!(with_coverage(r.clone(), ""), r);
    }
}

#[cfg(test)]
mod shared_reference_tests {
    use super::shared_reference;

    fn file(dir: &std::path::Path, name: &str, text: &str) -> String {
        let p = dir.join(name);
        std::fs::write(&p, text).unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn both_files_are_read_and_a_repo_without_conventions_is_fine() {
        let dir = std::env::temp_dir().join(format!("tribunal-shared-ref-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = file(&dir, "m.md", "METHOD");
        let c = file(&dir, "c.md", "CONV");
        let mut logs = Vec::new();
        assert_eq!(
            shared_reference(&m, Some(&c), &mut logs),
            Some(("METHOD".into(), Some("CONV".into())))
        );
        assert_eq!(
            shared_reference(&m, None, &mut logs),
            Some(("METHOD".into(), None))
        );
        assert!(logs.is_empty());
    }

    #[test]
    fn an_unreadable_or_empty_file_sends_the_lenses_back_to_paths() {
        let dir =
            std::env::temp_dir().join(format!("tribunal-shared-ref-b-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = file(&dir, "m.md", "METHOD");
        let empty = file(&dir, "empty.md", "  \n");
        let gone = dir.join("gone.md").to_string_lossy().into_owned();
        let mut logs = Vec::new();
        assert_eq!(shared_reference(&gone, None, &mut logs), None);
        assert_eq!(shared_reference(&empty, None, &mut logs), None);
        assert_eq!(shared_reference(&m, Some(&gone), &mut logs), None);
        assert_eq!(logs.len(), 3);
        assert!(logs[2].contains("conventions"));
    }
}

#[cfg(test)]
mod shared_diff_tests {
    use super::{shared_diff, SHARED_DIFF_MAX_BYTES};
    use crate::prompts::DiffDelivery;
    use serde_json::json;

    // `diff_is_usable` takes nothing under 200 characters for a real diff.
    const DIFF: &str = "diff --git a/src/a.ts b/src/a.ts\n--- a/src/a.ts\n+++ b/src/a.ts\n@@ -1,6 +1,8 @@\n line one of the file\n line two of the file\n+const added = compute(input);\n+const other = compute(output);\n line three of the file\n line four of the file\n line five of the file\n line six of the file\n";

    fn delivery(path: Option<String>) -> DiffDelivery {
        DiffDelivery {
            diff_path: path,
            diff_bytes: None,
            head_pin: json!({}),
            head_sha: None,
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tribunal-shared-diff-{name}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_usable_diff_that_fits_is_read_whole() {
        assert!(DIFF.len() >= 200);
        let dir = scratch("ok");
        let path = dir.join("pr.diff");
        std::fs::write(&path, DIFF).unwrap();
        let mut logs = Vec::new();
        let d = delivery(Some(path.to_string_lossy().into_owned()));
        assert_eq!(shared_diff(&d, &mut logs).as_deref(), Some(DIFF));
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains("shared system prompt"));
    }

    #[test]
    fn a_diff_over_the_cap_stays_on_disk() {
        let dir = scratch("big");
        let path = dir.join("pr.diff");
        let big = format!("{DIFF}{}", "+x\n".repeat(SHARED_DIFF_MAX_BYTES));
        std::fs::write(&path, &big).unwrap();
        let mut logs = Vec::new();
        let d = delivery(Some(path.to_string_lossy().into_owned()));
        assert_eq!(shared_diff(&d, &mut logs), None);
        assert!(logs[0].contains("over the 80000"));
    }

    #[test]
    fn a_missing_unreadable_or_unusable_diff_stays_on_disk() {
        let dir = scratch("bad");
        let banner = dir.join("banner.diff");
        std::fs::write(
            &banner,
            "Output too large (81KB). Full output saved to: /x\n",
        )
        .unwrap();
        let gone = dir.join("gone.diff");
        let mut logs = Vec::new();
        assert_eq!(shared_diff(&delivery(None), &mut logs), None);
        assert!(logs.is_empty());
        let d = delivery(Some(gone.to_string_lossy().into_owned()));
        assert_eq!(shared_diff(&d, &mut logs), None);
        let d = delivery(Some(banner.to_string_lossy().into_owned()));
        assert_eq!(shared_diff(&d, &mut logs), None);
        assert_eq!(logs.len(), 2);
        assert!(logs[0].contains("could not be read"));
        assert!(logs[1].contains("not a usable diff"));
    }
}

#[cfg(test)]
mod plain_lens_tests {
    use super::{dispatched_lens_plan, keep_runtime_paragraph, runtime_case};
    use crate::plan::LensSlot;
    use serde_json::json;

    #[test]
    fn the_dispatched_plan_keeps_one_plain_lens_and_repeats_it_per_sample() {
        let slot = |f: &str| LensSlot {
            focus: json!(f),
            files: Some(vec![format!("{f}.py")]),
        };
        let plan = vec![slot("correctness"), slot("security")];
        let plain = dispatched_lens_plan(&plan, true, 1);
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].focus, json!("correctness"));
        assert_eq!(plain[0].files, None);
        assert_eq!(dispatched_lens_plan(&plan, true, 3).len(), 3);
        assert_eq!(dispatched_lens_plan(&plan, false, 1), plan);
        assert_eq!(dispatched_lens_plan(&plan, false, 2).len(), 4);
        let one = vec![slot("correctness")];
        assert_eq!(dispatched_lens_plan(&one, true, 1), one);
        assert!(dispatched_lens_plan(&[], true, 2).is_empty());
    }

    #[test]
    fn the_plain_lens_keeps_the_runtime_claim_paragraph_only_when_it_was_asked() {
        let asked = format!("methodology prompt{}", runtime_case::LENS_PARAGRAPH);
        let kept = keep_runtime_paragraph(&asked, "plain".to_owned());
        assert_eq!(kept, format!("plain{}", runtime_case::LENS_PARAGRAPH));
        assert_eq!(
            keep_runtime_paragraph("methodology prompt", "plain".to_owned()),
            "plain"
        );
    }
}

#[cfg(test)]
mod units_tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use serde_json::json;
    use tribunal_agent::{FakeAgent, FakeAnswer};

    use super::{
        mark_unit_findings, unit_context_pack, unit_dispatch, unit_gaps, unit_rule_scopes,
        unit_rules_log, unit_tasks, units_logs, units_setup, write_rule_files, UnitsInput,
        UNIT_LENS,
    };
    use crate::agent_def::AgentDef;
    use crate::prompts::{
        plain_lens_context, unit_anchor_note, unit_prompt_head, DiffDelivery, PLAIN_LENS_SYSTEM,
        UNIT_APPLICATION_NOTE, UNIT_CHECKLIST,
    };
    use crate::questions::lenses_with_questions;
    use crate::review::{answer_of, collect_candidates, dispatch_lenses, ReviewerSetup};
    use crate::schemas;
    use crate::units::{PickedUnits, Unit, UnitKind};
    use tribunal_core::lens::coverage_gaps::GapKind;

    fn unit(file: &str, name: &str, kind: UnitKind) -> Unit {
        Unit {
            file: file.into(),
            name: name.into(),
            kind,
            start_line: 3,
            end_line: 9,
            reason: "its own lines changed".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        }
    }

    fn units() -> Vec<Unit> {
        vec![
            unit(
                "src/widgets.spec.ts",
                "Widgets > creates a widget",
                UnitKind::Test,
            ),
            unit(
                "src/helpers/widgets.ts",
                "changed helpers in src/helpers/widgets.ts",
                UnitKind::Helper,
            ),
        ]
    }

    fn lens_setup() -> ReviewerSetup {
        ReviewerSetup {
            agent: AgentDef {
                name: "e2e-code-review-expert".into(),
                model: None,
                tools: vec!["Read".into(), "Bash".into()],
                body: "METHODOLOGY LENS BODY".into(),
            },
            model: "claude-sonnet-5-5".into(),
            cwd: PathBuf::from("/tmp/wt"),
            timeout: Duration::from_secs(90),
            concurrency: 4,
            effort: None,
            append_system_prompt: false,
        }
    }

    const NOTE: &str = "CROSS-REPO CHECKOUTS: read these here.\n- acme/api@main (abc123) at /tmp/private/anchors/api";

    #[tokio::test]
    async fn each_unit_is_dispatched_with_the_checklist_the_unit_and_the_read_only_rule() {
        let context = plain_lens_context("Cache widgets", "Adds the widget cache.");
        let note = unit_anchor_note(NOTE, 1);
        let head = unit_prompt_head(&json!(7), "acme/web-app", &context, "DIFF BLOCK", &note);
        let system = crate::prompts::units_system(&crate::prompts::UnitsSystem {
            profile: &json!({}),
            head: &head,
            pack: "# HEAD FILES\nPACK",
        });
        let tasks = unit_tasks(&units(), &[], 1);
        let setup = units_setup(&lens_setup(), system.clone());
        let fake = FakeAgent::new().otherwise(FakeAnswer::Structured(json!({"findings": []})));
        let _ = dispatch_lenses(&fake, &setup, &tasks, false).await;
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        for (call, u) in calls.iter().zip(units()) {
            assert!(call
                .prompt
                .contains(&format!("`{}` in {}, lines 3-9", u.name, u.file)));
            let sp = call.system_prompt.as_deref().unwrap();
            assert_eq!(sp, system);
            assert!(sp.starts_with(PLAIN_LENS_SYSTEM));
            for shared in [
                UNIT_CHECKLIST,
                "Title: Cache widgets",
                "Adds the widget cache.",
                "DIFF BLOCK",
                NOTE,
                UNIT_APPLICATION_NOTE,
                "# HEAD FILES\nPACK",
            ] {
                assert!(sp.contains(shared), "{shared}");
                assert!(
                    !call.prompt.contains(shared),
                    "{shared} repeated in the request"
                );
            }
            assert!(
                call.append_system_prompt,
                "appended, so the CLI adds its disk-walk rule"
            );
            assert_eq!(call.schema.as_ref(), Some(&schemas::unit_findings()));
            assert_eq!(call.tools, ["Read", "Grep", "Glob", "Bash"]);
            assert_eq!(call.cwd, PathBuf::from("/tmp/wt"));
        }
        assert_eq!(
            calls.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(),
            ["unit:1", "unit:2"]
        );
        assert!(PLAIN_LENS_SYSTEM.contains("do not run the project's build, tests or migrations"));
    }

    #[test]
    fn without_checkouts_the_prompt_has_no_note_and_the_run_logs_it() {
        let tasks = unit_tasks(&units(), &[], 1);
        assert!(
            tasks
                .iter()
                .all(|t| !t.prompt.contains("CROSS-REPO")
                    && !t.prompt.contains(UNIT_APPLICATION_NOTE))
        );
        let picked = PickedUnits {
            units: units(),
            ..PickedUnits::default()
        };
        let without = units_logs(&picked, 25, 0, 1);
        assert!(
            without
                .iter()
                .any(|l| l.contains("the units ran without the application")),
            "{without:?}"
        );
        let with = units_logs(&picked, 25, 2, 1);
        assert!(
            !with.iter().any(|l| l.contains("without the application")),
            "{with:?}"
        );
        assert!(
            with[0].contains("2 unit(s) picked from the diff, 2 dispatched"),
            "{with:?}"
        );
    }

    #[test]
    fn units_past_the_cap_are_logged_and_recorded_as_not_reached() {
        let all = units();
        let picked = PickedUnits {
            units: all[..1].to_vec(),
            not_reached: all[1..].to_vec(),
            uncovered_files: vec!["tests/built.spec.ts".into()],
        };
        let logs = units_logs(&picked, 1, 1, 1);
        assert!(
            logs[0].contains("2 unit(s) picked from the diff, 1 dispatched"),
            "{logs:?}"
        );
        assert!(
            logs.iter().any(|l| l.contains("1 unit(s) past --max-units 1 not reached: src/helpers/widgets.ts (changed helpers in src/helpers/widgets.ts)")),
            "{logs:?}"
        );
        assert!(
            logs.iter()
                .any(|l| l.contains("changed files no unit covers: tests/built.spec.ts")),
            "{logs:?}"
        );
        let gaps = unit_gaps(&picked, 1);
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].kind, GapKind::Budget);
        assert_eq!(gaps[0].file.as_deref(), Some("src/helpers/widgets.ts"));
        assert!(gaps[0]
            .surface
            .contains("changed helpers in src/helpers/widgets.ts"));
    }

    #[tokio::test]
    async fn unit_findings_reach_the_dedup_input_labelled_unit_and_without_questions_only_they_run()
    {
        let us = units();
        let tasks = unit_tasks(&us, &[], 1);
        let fake = FakeAgent::new()
            .answer(
                "unit:1",
                FakeAnswer::Structured(json!({"findings": [
                    {"file": "src/widgets.spec.ts", "line": 5, "title": "b: the wait passes before the save", "severity": "important", "description": "b. ..."}
                ]})),
            )
            .answer(
                "unit:2",
                FakeAnswer::Structured(json!({"findings": [
                    {"file": "src/helpers/widgets.ts", "line": 2, "title": "c: no cleanup", "severity": "nit", "description": "c. ..."}
                ]})),
            );
        let setup = units_setup(&lens_setup(), PLAIN_LENS_SYSTEM.to_owned());
        let out = lenses_with_questions(&fake, &setup, &tasks, false, None).await;
        assert!(out.questions.is_none());
        assert!(
            fake.calls().iter().all(|c| c.label.starts_with("unit:")),
            "{:?}",
            fake.calls()
        );
        let mut answers: Vec<_> = out.dispatches.iter().map(answer_of).collect();
        mark_unit_findings(&mut answers, &us, 1, &[]);
        let labels = vec![UNIT_LENS.to_owned(); us.len()];
        let files = vec![
            "src/widgets.spec.ts".to_owned(),
            "src/helpers/widgets.ts".to_owned(),
        ];
        let c =
            collect_candidates(&answers, &labels, false, None, &files, None, &json!({})).unwrap();
        assert_eq!(c.all_candidates.len(), 2);
        for (cand, u) in c.all_candidates.iter().zip(&us) {
            assert_eq!(cand["lens"], json!("unit"));
            assert_eq!(cand["unit"], json!({"file": u.file, "name": u.name}));
        }
    }

    #[test]
    fn a_units_pass_dispatches_one_task_per_unit_labelled_unit_then_the_bot_pass() {
        let us = units();
        let picked = PickedUnits {
            units: us.clone(),
            ..PickedUnits::default()
        };
        let input = UnitsInput {
            picked: &picked,
            context: "Title: t",
            anchor_note: String::new(),
            rules: Vec::new(),
            samples: 1,
        };
        let bot = crate::review::bot_task("BOT".into());
        let d = unit_dispatch(&input, Some(bot));
        assert_eq!(d.labels, ["unit", "unit"]);
        assert_eq!(
            d.tasks.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(),
            ["unit:1", "unit:2", "bot-vetting"]
        );
        assert!(d.tasks[0].prompt.contains("Widgets > creates a widget"));
        assert_eq!(
            d.slots.iter().map(|s| s.files.clone()).collect::<Vec<_>>(),
            [
                Some(vec![us[0].file.clone()]),
                Some(vec![us[1].file.clone()])
            ]
        );
    }
    struct Ordered {
        events: std::sync::Mutex<Vec<String>>,
        calls: std::sync::Mutex<Vec<tribunal_agent::DispatchRequest>>,
    }

    impl tribunal_agent::Agent for Ordered {
        async fn run(
            &self,
            req: &tribunal_agent::DispatchRequest,
        ) -> tribunal_agent::DispatchResult {
            self.calls.lock().unwrap().push(req.clone());
            self.events
                .lock()
                .unwrap()
                .push(format!("start:{}", req.label));
            let ms = if req.label == "cache-warmup" { 40 } else { 2 };
            tokio::time::sleep(Duration::from_millis(ms)).await;
            self.events
                .lock()
                .unwrap()
                .push(format!("end:{}", req.label));
            tribunal_agent::DispatchResult {
                exit: tribunal_agent::Exit::Code(0),
                output: None,
                stderr_tail: String::new(),
                tool_calls: Vec::new(),
                transcript: None,
            }
        }
    }

    #[tokio::test]
    async fn units_are_dispatched_after_a_warm_up_made_with_the_units_setup() {
        let tasks = unit_tasks(&units(), &[], 1);
        let setup = units_setup(&lens_setup(), PLAIN_LENS_SYSTEM.to_owned());
        let agent = Ordered {
            events: std::sync::Mutex::new(Vec::new()),
            calls: std::sync::Mutex::new(Vec::new()),
        };
        let (results, warmup) = dispatch_lenses(&agent, &setup, &tasks, true).await;
        assert_eq!(results.len(), 2);
        assert!(warmup.is_some());
        let events = agent.events.lock().unwrap().clone();
        assert_eq!(
            &events[..2],
            ["start:cache-warmup", "end:cache-warmup"],
            "{events:?}"
        );
        let calls = agent.calls.lock().unwrap().clone();
        assert_eq!(
            calls.iter().filter(|c| c.label == "cache-warmup").count(),
            1
        );
        let (warm, unit) = (&calls[0], &calls[1]);
        assert_eq!(warm.system_prompt, unit.system_prompt);
        assert_eq!(warm.append_system_prompt, unit.append_system_prompt);
        assert!(warm.append_system_prompt);
        assert_eq!(warm.tools, unit.tools);
        assert_eq!(warm.schema, unit.schema);
        assert_eq!(warm.schema.as_ref(), Some(&schemas::unit_findings()));
        assert_eq!(warm.model, unit.model);
        assert_eq!(warm.cwd, unit.cwd);
    }

    #[test]
    fn config_units_go_out_in_one_dispatch_and_keep_their_own_attribution() {
        let mut us = units();
        let config = |file: &str| Unit {
            file: file.into(),
            name: format!("changed config {file}"),
            kind: UnitKind::Config,
            start_line: 1,
            end_line: 4,
            reason: "a changed configuration file".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        };
        us.push(config(".env.sample"));
        us.push(config("playwright.config.ts"));
        let picked = PickedUnits {
            units: us.clone(),
            ..PickedUnits::default()
        };
        let input = UnitsInput {
            picked: &picked,
            context: "Title: t",
            anchor_note: String::new(),
            rules: Vec::new(),
            samples: 1,
        };
        let d = unit_dispatch(&input, None);
        assert_eq!(
            d.tasks.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(),
            ["unit:1", "unit:2", "unit:3"]
        );
        assert_eq!(d.labels, ["unit", "unit", "unit"]);
        assert!(
            d.tasks[2].prompt.contains("`.env.sample`")
                && d.tasks[2].prompt.contains("`playwright.config.ts`")
        );
        assert_eq!(
            d.slots[2].files,
            Some(vec![
                ".env.sample".to_owned(),
                "playwright.config.ts".to_owned()
            ])
        );
        let mut answers = vec![
            Some(json!({"findings": [{"file": "src/widgets.spec.ts", "title": "t"}]})),
            Some(json!({"findings": []})),
            Some(json!({"findings": [
                {"file": "playwright.config.ts", "title": "retries"},
                {"file": "elsewhere.ts", "title": "other"},
            ]})),
        ];
        mark_unit_findings(&mut answers, &us, 1, &[]);
        let unit_of = |a: usize, f: usize| {
            answers[a].as_ref().unwrap()["findings"][f]["unit"]["file"].clone()
        };
        assert_eq!(unit_of(0, 0), json!("src/widgets.spec.ts"));
        assert_eq!(unit_of(2, 0), json!("playwright.config.ts"));
        assert_eq!(
            unit_of(2, 1),
            json!(".env.sample"),
            "a file outside the group: the group's first unit"
        );
        let logs = units_logs(&picked, 25, 1, 1);
        assert!(
            logs[0].contains("4 unit(s) picked from the diff, 3 dispatched"),
            "{logs:?}"
        );
    }

    #[tokio::test]
    async fn the_warm_up_command_line_is_every_units_own_and_runs_first() {
        let dir = std::env::temp_dir().join(format!("tribunal-units-warm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut us = units();
        for file in [".env.sample", "playwright.config.ts"] {
            us.push(Unit {
                file: file.into(),
                name: format!("changed config {file}"),
                kind: UnitKind::Config,
                start_line: 1,
                end_line: 2,
                reason: "a changed configuration file".into(),
                body_changed: true,
                helpers_called: Vec::new(),
                symbols: Vec::new(),
            });
        }
        let picked = PickedUnits {
            units: us,
            ..PickedUnits::default()
        };
        let input = UnitsInput {
            picked: &picked,
            context: "Title: t",
            anchor_note: unit_anchor_note(NOTE, 1),
            rules: Vec::new(),
            samples: 1,
        };
        let d = unit_dispatch(&input, None);
        let head = unit_prompt_head(
            &json!(7),
            "acme/web-app",
            "Title: t",
            "D",
            &input.anchor_note,
        );
        let system = crate::prompts::units_system(&crate::prompts::UnitsSystem {
            profile: &json!({"foci": {"security": "passwords kept out of traces"}}),
            head: &head,
            pack: "# HEAD FILES\nPACK",
        });
        let setup = units_setup(&lens_setup(), system);
        let agent = Ordered {
            events: std::sync::Mutex::new(Vec::new()),
            calls: std::sync::Mutex::new(Vec::new()),
        };
        let _ = dispatch_lenses(&agent, &setup, &d.tasks, true).await;
        let events = agent.events.lock().unwrap().clone();
        assert_eq!(
            &events[..2],
            ["start:cache-warmup", "end:cache-warmup"],
            "{events:?}"
        );
        let calls = agent.calls.lock().unwrap().clone();
        let cli = tribunal_agent::ClaudeAgent::new("claude");
        let warm = cli.args(&calls[0]);
        assert_eq!(calls[0].label, "cache-warmup");
        for unit in &calls[1..] {
            assert_eq!(
                cli.args(unit),
                warm,
                "{} differs from the warm-up",
                unit.label
            );
            assert_eq!(unit.cwd, calls[0].cwd);
            assert_eq!(unit.timeout, setup.timeout);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_units_setup_reads_with_grep_and_glob_under_the_shared_system_text() {
        let setup = units_setup(&lens_setup(), "SHARED SYSTEM".to_owned());
        assert_eq!(setup.agent.tools, ["Read", "Grep", "Glob", "Bash"]);
        assert!(setup.append_system_prompt);
        assert_eq!(setup.agent.body, "SHARED SYSTEM");
        assert_eq!(
            lens_setup().agent.tools,
            ["Read", "Bash"],
            "the lenses keep theirs"
        );
    }

    #[test]
    fn helper_units_go_out_in_one_dispatch_and_keep_their_own_attribution() {
        let helper = |file: &str, start: usize, end: usize| Unit {
            file: file.into(),
            name: format!("changed helpers in {file}"),
            kind: UnitKind::Helper,
            start_line: start,
            end_line: end,
            reason: "changed symbols no picked test references: open".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        };
        let mut us = units();
        us.push(helper("src/helpers/forms.ts", 10, 20));
        let picked = PickedUnits {
            units: us.clone(),
            ..PickedUnits::default()
        };
        let input = UnitsInput {
            picked: &picked,
            context: "Title: t",
            anchor_note: String::new(),
            rules: Vec::new(),
            samples: 1,
        };
        let d = unit_dispatch(&input, None);
        assert_eq!(d.tasks.len(), 2, "the test, then both helpers together");
        assert!(d.tasks[1].prompt.contains("`src/helpers/widgets.ts`"));
        assert!(d.tasks[1].prompt.contains("`src/helpers/forms.ts`"));
        assert_eq!(
            d.slots[1].files,
            Some(vec![
                "src/helpers/widgets.ts".to_owned(),
                "src/helpers/forms.ts".to_owned()
            ])
        );
        let mut answers = vec![
            Some(json!({"findings": []})),
            Some(json!({"findings": [
                {"file": "src/helpers/forms.ts", "line": 12, "title": "c: no cleanup"},
                {"file": "src/helpers/widgets.ts", "line": 3, "title": "b: filter too wide"},
            ]})),
        ];
        mark_unit_findings(&mut answers, &us, 1, &[]);
        let file_of =
            |f: usize| answers[1].as_ref().unwrap()["findings"][f]["unit"]["file"].clone();
        assert_eq!(file_of(0), json!("src/helpers/forms.ts"));
        assert_eq!(file_of(1), json!("src/helpers/widgets.ts"));
    }

    #[test]
    fn a_unit_finding_anchored_outside_the_diff_moves_to_the_unit() {
        let us = vec![Unit {
            file: "src/widgets.spec.ts".into(),
            name: "beforeEach".into(),
            kind: UnitKind::Hook,
            start_line: 38,
            end_line: 40,
            reason: "r".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        }];
        let files = vec!["src/widgets.spec.ts".to_owned(), "src/urls.ts".to_owned()];
        let mut answers = vec![Some(json!({"findings": [
            {"file": "src/pages/sign-in.ts", "line": 47, "title": "d: password in trace", "severity": "important", "description": "d."},
            {"file": "src/widgets.spec.ts", "line": 39, "title": "d: password in trace", "severity": "important", "description": "d."}
        ]}))];
        mark_unit_findings(&mut answers, &us, 1, &files);
        let fs = &answers[0].as_ref().unwrap()["findings"];
        assert_eq!(fs[0]["file"], json!("src/widgets.spec.ts"));
        assert_eq!(fs[0]["line"], json!(38));
        assert_eq!(
            fs[0]["reanchored"],
            json!({"from": {"file": "src/pages/sign-in.ts", "line": 47}, "via": "unit"})
        );
        assert_eq!(fs[1]["line"], json!(39));
        assert!(fs[1].get("reanchored").is_none());
        let c = tribunal_core::lens::out_of_diff::reanchor_out_of_diff(&fs[0], &files, None)
            .unwrap()
            .unwrap();
        assert_eq!(c["file"], json!("src/widgets.spec.ts"), "the gate keeps it");
    }

    #[test]
    fn two_samples_repeat_each_test_unit_with_the_same_prompt_and_the_groups_once() {
        let mut us = units();
        us.push(Unit {
            file: "src/helpers/forms.ts".into(),
            name: "changed helpers in src/helpers/forms.ts".into(),
            kind: UnitKind::Helper,
            start_line: 1,
            end_line: 9,
            reason: "r".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        });
        let picked = PickedUnits {
            units: us.clone(),
            ..PickedUnits::default()
        };
        let input = UnitsInput {
            picked: &picked,
            context: "Title: t",
            anchor_note: String::new(),
            rules: Vec::new(),
            samples: 2,
        };
        let d = unit_dispatch(&input, None);
        assert_eq!(
            d.tasks.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(),
            ["unit:1", "unit:2", "unit:3"],
            "the test, the helper group, the test's second sample"
        );
        assert_eq!(d.tasks[0].prompt, d.tasks[2].prompt);
        assert_eq!(d.labels.len(), 3);
        assert_eq!(d.slots.len(), 3);
        let same = json!({"file": "src/widgets.spec.ts", "line": 10, "title": "b: passes early", "severity": "important", "description": "b."});
        let mut answers = vec![
            Some(json!({"findings": [same.clone()]})),
            Some(json!({"findings": []})),
            Some(json!({"findings": [same]})),
        ];
        mark_unit_findings(&mut answers, &us, 2, &[]);
        assert_eq!(
            answers[2].as_ref().unwrap()["findings"][0]["unit"]["file"],
            json!("src/widgets.spec.ts")
        );
        let labels = vec![UNIT_LENS.to_owned(); 3];
        let c = collect_candidates(
            &answers,
            &labels,
            false,
            None,
            &["src/widgets.spec.ts".to_owned()],
            None,
            &json!({}),
        )
        .unwrap();
        assert_eq!(
            c.all_candidates.len(),
            2,
            "each sample's finding is its own candidate for the dedup"
        );
        let logs = units_logs(&picked, 25, 1, 2);
        assert!(
            logs[0].contains("3 unit(s) picked from the diff, 3 dispatched"),
            "{logs:?}"
        );
        assert!(logs[0].contains("2 samples"), "{logs:?}");
    }

    #[test]
    fn the_context_pack_reads_the_diff_and_the_head_checkout_and_logs_its_files() {
        let dir = std::env::temp_dir().join(format!("tribunal-unit-pack-{}", std::process::id()));
        let head = dir.join("head");
        std::fs::create_dir_all(head.join("tests")).unwrap();
        std::fs::create_dir_all(head.join("pages")).unwrap();
        std::fs::write(
            head.join("tests/a.spec.ts"),
            "import { WidgetsPage } from '../pages/WidgetsPage';\ntest('a', async () => {});\n",
        )
        .unwrap();
        std::fs::write(
            head.join("pages/WidgetsPage.ts"),
            "export class WidgetsPage {}\n",
        )
        .unwrap();
        let diff = dir.join("pr.patch");
        std::fs::write(
            &diff,
            "diff --git a/tests/a.spec.ts b/tests/a.spec.ts\n--- a/tests/a.spec.ts\n+++ b/tests/a.spec.ts\n@@ -2,1 +2,1 @@\n-test('b', async () => {});\n+test('a', async () => {});\n",
        )
        .unwrap();
        let delivery = DiffDelivery {
            diff_path: Some(diff.to_string_lossy().into_owned()),
            diff_bytes: None,
            head_pin: json!(null),
            head_sha: None,
        };
        let mut logs = Vec::new();
        let pack = unit_context_pack(&delivery, &head, &mut logs);
        assert_eq!(pack.files, ["tests/a.spec.ts", "pages/WidgetsPage.ts"]);
        assert!(
            logs[0].contains("2 head file(s)") && logs[0].contains("pages/WidgetsPage.ts"),
            "{logs:?}"
        );
        let none = DiffDelivery {
            diff_path: None,
            ..delivery
        };
        assert!(unit_context_pack(&none, &head, &mut Vec::new())
            .text
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_scoped_rule_is_written_to_the_private_directory_and_requests_name_those_files() {
        let dir =
            std::env::temp_dir().join(format!("tribunal-unit-rule-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let conventions = "===== FILE: CLAUDE.md (always applies) =====\nWhole-repo guide.\n===== END FILE: CLAUDE.md =====\n\n===== FILE: .claude/rules/tests.md (applies because this PR changes src/widgets.spec.ts) =====\n---\npaths:\n  - \"src/**/*.spec.ts\"\n---\nWait on the response.\n===== END FILE: .claude/rules/tests.md =====\n\n===== FILE: .claude/rules/config.md (applies because this PR changes playwright.config.ts) =====\n---\npaths: [playwright.config.ts]\n---\nKeep retries at zero.\n===== END FILE: .claude/rules/config.md =====\n";
        let rules = write_rule_files(&dir.join("rules"), conventions).unwrap();
        assert_eq!(rules.len(), 2, "CLAUDE.md is not a scoped rule");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("rules"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let mut us = units();
        us.push(Unit {
            file: "playwright.config.ts".into(),
            name: "changed config playwright.config.ts".into(),
            kind: UnitKind::Config,
            start_line: 1,
            end_line: 2,
            reason: "a changed configuration file".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        });
        let tasks = unit_tasks(&us, &rules, 1);
        assert_eq!(tasks.len(), 3);
        let named = |prompt: &str| -> Vec<String> {
            prompt
                .lines()
                .filter_map(|l| l.strip_prefix("- "))
                .filter(|l| l.starts_with(dir.to_str().unwrap()))
                .map(str::to_owned)
                .collect()
        };
        let test_rules = named(&tasks[0].prompt);
        assert_eq!(test_rules.len(), 1, "{}", tasks[0].prompt);
        assert!(
            named(&tasks[1].prompt).is_empty(),
            "the helper matches no rule"
        );
        let config_rules = named(&tasks[2].prompt);
        assert_eq!(config_rules.len(), 1);
        let read = |p: &str| std::fs::read_to_string(p).unwrap();
        assert!(read(&test_rules[0]).contains("Wait on the response."));
        assert!(!read(&test_rules[0]).contains("===== FILE"));
        assert!(read(&config_rules[0]).contains("Keep retries at zero."));
        let conventions_file = dir.join("widget-review-notes.txt");
        std::fs::write(&conventions_file, conventions).unwrap();
        let scopes = unit_rule_scopes(conventions_file.to_str(), &mut Vec::new());
        let line = unit_rules_log(&us, &scopes);
        assert!(
            line.contains("src/widgets.spec.ts: .claude/rules/tests.md")
                && line.contains("playwright.config.ts: .claude/rules/config.md"),
            "{line}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod units_gate_tests {
    use super::{
        completeness_critic, effective_unit_samples, units_coverage_banner, units_fallback,
        units_gate, units_samples_check, LensModeChoice, UnitsOutcome, UNITS_CRITIC_SKIPPED,
    };
    use crate::context::LensMode;
    use crate::units::{PickedUnits, Unit, UnitKind};

    fn unit(file: &str) -> Unit {
        Unit {
            file: file.into(),
            name: format!("t in {file}"),
            kind: UnitKind::Test,
            start_line: 1,
            end_line: 2,
            reason: "r".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        }
    }

    fn outcome(dispatched: usize, left: usize, uncovered: &[&str]) -> UnitsOutcome {
        UnitsOutcome {
            picked: PickedUnits {
                units: (0..dispatched)
                    .map(|i| unit(&format!("a{i}.spec.ts")))
                    .collect(),
                not_reached: (0..left).map(|i| unit(&format!("b{i}.spec.ts"))).collect(),
                uncovered_files: uncovered.iter().map(|f| (*f).to_owned()).collect(),
            },
            anchors_at_pin_date: false,
            samples: 1,
        }
    }

    #[test]
    fn a_picker_with_no_unit_falls_back_to_the_methodology_lenses() {
        let units = LensModeChoice {
            units: true,
            ..LensModeChoice::default()
        };
        let (kept, choice, log) = units_fallback(PickedUnits::default(), units);
        assert!(kept.is_none());
        assert_eq!(
            choice,
            LensModeChoice {
                units_fallback: true,
                ..LensModeChoice::default()
            }
        );
        assert!(log.unwrap().contains("no unit"), "the run says why");
        let picked = outcome(1, 0, &[]).picked;
        let (kept, choice, log) = units_fallback(picked.clone(), units);
        assert_eq!(kept, Some(picked));
        assert_eq!(choice, units);
        assert!(log.is_none());
    }

    #[test]
    fn units_left_out_by_the_cap_keep_the_run_from_approving() {
        let (g, log) = units_gate("APPROVE", Some(&outcome(2, 1, &[])));
        assert_eq!(g, "COMMENT");
        assert!(log.unwrap().contains("1 unit(s)"));
        assert_eq!(
            units_gate("REQUEST_CHANGES", Some(&outcome(2, 1, &[]))).0,
            "REQUEST_CHANGES"
        );
        assert_eq!(
            units_gate("APPROVE", Some(&outcome(2, 0, &["x.spec.ts"]))),
            ("APPROVE", None)
        );
        assert_eq!(units_gate("APPROVE", None), ("APPROVE", None));
    }

    #[test]
    fn the_coverage_section_lists_units_not_reached_and_files_no_unit_covers() {
        assert_eq!(units_coverage_banner(None), "");
        assert_eq!(units_coverage_banner(Some(&outcome(2, 0, &[]))), "");
        let b = units_coverage_banner(Some(&outcome(1, 1, &["tests/built.spec.ts"])));
        assert!(b.contains("**Not reviewed by any unit.**"), "{b}");
        assert!(b.contains("`tests/built.spec.ts`"), "{b}");
        assert!(b.contains("cannot approve"), "{b}");
        assert!(b.contains("`b0.spec.ts`"), "{b}");
        let only_files = units_coverage_banner(Some(&outcome(1, 0, &["tests/built.spec.ts"])));
        assert!(only_files.contains("`tests/built.spec.ts`"));
        assert!(!only_files.contains("cannot approve"), "{only_files}");
    }

    #[test]
    fn the_completeness_critic_is_skipped_in_units_mode_and_says_why() {
        assert_eq!(completeness_critic(false, false), (true, None));
        assert_eq!(completeness_critic(true, false), (false, None));
        let (on, log) = completeness_critic(false, true);
        assert!(!on);
        assert!(log.unwrap().contains("completeness critic is skipped"));
        assert!(UNITS_CRITIC_SKIPPED.starts_with("(not run"));
    }

    #[test]
    fn units_take_two_samples_unless_told_otherwise() {
        let args = |n| crate::context::RunArgs {
            unit_samples: n,
            ..crate::context::RunArgs::default()
        };
        assert_eq!(effective_unit_samples(&args(None)), 2);
        assert_eq!(effective_unit_samples(&args(Some(1))), 1);
        assert_eq!(effective_unit_samples(&args(Some(3))), 3);
    }

    #[test]
    fn lens_samples_are_refused_with_units() {
        assert!(units_samples_check(LensMode::Units, Some(2))
            .unwrap_err()
            .contains("--lens-samples"));
        assert_eq!(units_samples_check(LensMode::Units, Some(1)), Ok(()));
        assert_eq!(units_samples_check(LensMode::Units, None), Ok(()));
        assert_eq!(units_samples_check(LensMode::Methodology, Some(3)), Ok(()));
    }
}
