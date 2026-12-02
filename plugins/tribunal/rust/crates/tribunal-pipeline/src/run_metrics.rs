//! The metrics row of a finished run: [`MetricsScope`] read off the phase
//! outcomes, the persist step that appends it, and the fields the workflow
//! leaves for a later patch (`agentCost`, `agentsActual`), which a native run
//! can fill from its own dispatch results.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Map, Value};
use tribunal_agent::{DispatchResult, Exit};
use tribunal_context::inflight;
use tribunal_context::ledger::LedgerEnv;
use tribunal_context::persist_run::{self, PersistRun};
use tribunal_context::python_typecheck;
use tribunal_context::review_record;
use tribunal_core::js;
use tribunal_core::lens::coverage_gaps::kind_counts;
use tribunal_core::lens::js_ext::to_js_string;
use tribunal_core::profile::lens_foci::foci_label_for;
use tribunal_core::profile::profile_lookup::risk_path_rules;

use crate::context::{RunArgs, Runtime};
use crate::coverage_report::RepoFiles;
use crate::metrics::{metrics_row, MetricsScope};
use crate::needs_human::NeedsHuman;
use crate::persist::{
    external_votes, persist_json, reconciliation_logs, resolve_vote_reconciliation,
    row_is_this_run, self_audit, wall_clock_fields,
};
use crate::review::answer_of;
use crate::run::{
    effective_lens_samples, DispatchPolicy, ReviewOutcome, SynthesisOutcome, VerifyOutcome,
};
use crate::verify::{Grounded, GroundedGate};

fn output_tokens<'a>(results: impl IntoIterator<Item = &'a DispatchResult>) -> f64 {
    results
        .into_iter()
        .flat_map(|d| d.model_usage().into_values())
        .map(|u| u.output_tokens as f64)
        .sum()
}

fn array<T: Clone + Into<Value>>(v: &[T]) -> Value {
    Value::Array(v.iter().cloned().map(Into::into).collect())
}

/// The sectioning facts the row reports, from the section index the Context
/// phase built: `[sectioningAvailable, sectionCount, unsectionedFiles,
/// diffUnparsedHeaders]`.
fn sectioning(section_index: Option<&Value>, pr_context: &Value) -> (bool, f64, Value, Value) {
    let usable = section_index.is_some_and(|s| js::truthy(js::get(s, "usable")));
    let sections: BTreeSet<String> = if usable {
        section_index
            .and_then(|s| js::get(s, "sections"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|s| to_js_string(js::get(s, "file")))
            .collect()
    } else {
        BTreeSet::new()
    };
    let unparsed = if usable {
        section_index
            .and_then(|s| js::get(s, "unparsed"))
            .cloned()
            .unwrap_or(json!([]))
    } else {
        json!([])
    };
    let unsectioned: Vec<Value> = js::get(pr_context, "files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|f| !f.as_str().is_some_and(|f| sections.contains(f)))
        .cloned()
        .collect();
    let available = usable
        && !sections.is_empty()
        && unparsed.as_array().is_none_or(Vec::is_empty)
        && unsectioned.is_empty();
    (
        available,
        sections.len() as f64,
        Value::Array(unsectioned),
        unparsed,
    )
}

/// `--thread-before` as the row records it: the instant the run read the
/// The row's `languageSupport`: the languages of the pull request's files and
/// the analyses the engine lacks for each.
#[must_use]
pub fn language_support(pr_files: &[String]) -> Value {
    let s = tribunal_core::lang::support(pr_files);
    json!({
        "languages": s.languages,
        "unsupported": s
            .unsupported
            .iter()
            .map(|(language, capability)| json!({"language": language, "capability": capability}))
            .collect::<Vec<_>>(),
    })
}

/// The row's `lensMode`.
#[must_use]
pub fn lens_mode_name(m: crate::run::LensModeChoice) -> &'static str {
    if m.units {
        "units"
    } else if m.plain {
        "plain"
    } else {
        "methodology"
    }
}

/// The row's `lensModeSource`.
#[must_use]
pub fn lens_mode_source_name(m: crate::run::LensModeChoice) -> &'static str {
    if m.units_fallback {
        "units-fallback"
    } else if m.auto {
        "auto"
    } else {
        "flag"
    }
}

/// The row's units fields, `null` outside `--lens-mode units`.
#[must_use]
pub fn units_fields(units: Option<&crate::run::UnitsOutcome>) -> Value {
    units.map_or(Value::Null, |u| {
        json!({
            "unitCount": u.picked.units.len() + u.picked.not_reached.len(),
            "unitsDispatched": crate::units::dispatch_plan(&u.picked.units, u.samples).len(),
            "unitSamples": u.samples,
            "unitsNotReached": u.picked.not_reached.len(),
            "uncoveredFiles": u.picked.uncovered_files,
            "anchorsAtPinDate": u.anchors_at_pin_date,
        })
    })
}

/// thread up to, or `null` when it read the thread as it is.
#[must_use]
pub fn thread_before_of(args: &RunArgs) -> Value {
    match args.thread_before.trim() {
        "" => Value::Null,
        t => json!(t),
    }
}

/// Every variable the workflow's `metrics` object reads, from the run's
/// outcomes.
#[must_use]
pub fn metrics_scope(
    args: &RunArgs,
    policy: &DispatchPolicy,
    review: &ReviewOutcome,
    verify: &VerifyOutcome,
    synthesis: &SynthesisOutcome,
) -> MetricsScope {
    let rc = &review.context;
    let plan = &rc.plan;
    let panel = &verify.panel;
    let prepared = &review.prepared;
    let review_end = output_tokens(&review.dispatches);
    let verify_end = review_end + output_tokens(verify.dispatches.iter().map(|(_, d)| d));
    let end = verify_end + output_tokens(synthesis.dispatches.iter().map(|(_, d)| d));
    let (sectioning_available, section_count, unsectioned, unparsed) =
        sectioning(rc.section_index.as_ref(), &rc.pr_context);
    let (re, ve) = (&review.exposure, &verify.exposure);
    let lens_plan: Vec<Value> = plan
        .lens_plan
        .iter()
        .map(|s| {
            let mut m = Map::new();
            m.insert("focus".into(), s.focus.clone());
            if let Some(f) = &s.files {
                m.insert("files".into(), json!(f));
            }
            Value::Object(m)
        })
        .collect();
    let opt = |v: &Option<Value>| v.clone().unwrap_or(Value::Null);
    MetricsScope {
        results: verify.verdicts.results.clone(),
        tokens_at_start: 0.0,
        tokens_at_context_end: 0.0,
        tokens_at_review_end: review_end,
        tokens_at_verify_end: verify_end,
        tokens_at_end: end,
        counter_resets: 0.0,
        pr_context: rc.pr_context.clone(),
        diff_mode: json!(if rc.delivery.diff_path.is_some() {
            "path"
        } else {
            "self-fetch"
        }),
        lens_receiver_count: f64::from(re.lens_receivers + ve.lens_receivers),
        refuter_receiver_count: f64::from(re.refuter_receivers + ve.refuter_receivers),
        sectioning_available,
        section_count,
        sectioned_receiver_count: f64::from(re.sectioned_receivers + ve.sectioned_receivers),
        full_diff_receiver_count: f64::from(re.full_diff_receivers + ve.full_diff_receivers),
        delivered_bytes: re.delivered_bytes + ve.delivered_bytes,
        unsectioned_files: unsectioned,
        diff_unparsed_headers: unparsed,
        repo: prepared.repo.clone(),
        pr_number: args.pr.parse::<u64>().map_or(json!(args.pr), |n| json!(n)),
        platform: Value::Null,
        ref_evidence: synthesis.ref_evidence.clone(),
        head_pin: rc.head_pin.clone(),
        pinned_sha: json!(args.head_sha.trim()),
        thread_before: thread_before_of(args),
        file_count: plan.file_count,
        lens_plan: Value::Array(lens_plan),
        lens_agent: review.lens_agent.clone(),
        profile_sha256: prepared.profile_sha256.clone(),
        profile_source: prepared.profile_source.clone(),
        project_rules_sha256: prepared.project_rules_sha256.clone(),
        project_rules_source: prepared.project_rules_source.clone(),
        conventions_manifest: prepared.conventions.manifest.clone().unwrap_or(Value::Null),
        dependency_sources: rc.dependency_sources.clone().unwrap_or(Value::Null),
        methodology: prepared.methodology_layers.clone(),
        language_support: language_support(&plan.all_pr_files),
        lens_labels: array(&review.labels),
        review_results: Value::Array(
            review
                .dispatches
                .iter()
                .map(|d| answer_of(d).unwrap_or(Value::Null))
                .collect(),
        ),
        lens_findings: Value::Array(review.candidates.lens_findings.clone()),
        lenses_override: plan.lenses_override.map_or(Value::Null, |n| json!(n)),
        lens_samples: effective_lens_samples(args),
        file_partition_mode: json!(plan.file_partition_mode),
        partition_mode: if plan.partition_chosen {
            json!(plan.partition_mode)
        } else {
            Value::Null
        },
        lens_mode: review
            .lens_mode
            .map_or(Value::Null, |m| json!(lens_mode_name(m))),
        lens_mode_source: review
            .lens_mode
            .map_or(Value::Null, |m| json!(lens_mode_source_name(m))),
        units: units_fields(review.units.as_ref()),
        per_group_churn: json!(plan.per_group_churn),
        use_codex_head: panel.use_codex,
        external_probe_answered: verify.probe_answered.map_or(Value::Null, Value::Bool),
        use_gemini_head: panel.use_gemini,
        external_cwd: verify
            .external_cwd
            .clone()
            .map_or(Value::Null, Value::String),
        clean_sweep: opt(&panel.clean_sweep),
        verified_anchors: synthesis.verified_anchors.clone(),
        vote_quote_check: panel.vote_quote_check.clone(),
        batch_panels_active: panel.batch_panels_active,
        vet_bot_comments: args.bot_comments,
        verdict_guess: synthesis.verdict.guess.to_owned(),
        report_verdict_corrected: synthesis
            .report
            .corrected
            .as_ref()
            .and_then(|c| serde_json::to_value(c).ok())
            .unwrap_or(Value::Null),
        all_candidates: review.candidates.all_candidates.len() as f64,
        placed_aside: verify.verdicts.placed_aside.len() as f64,
        dropped_pre_panel: panel.dropped_pre_panel.clone(),
        blast_relay: rc.blast_radius.is_some(),
        blast_radius: rc.blast_radius.clone().unwrap_or(Value::Null),
        deduped_pre_panel: verify.dedup.deduped_pre_panel as f64,
        vote_corrections: panel.vote_corrections.clone(),
        cross_file_clusters_rejected: verify.dedup.cross_file_clusters_rejected as f64,
        proximity_vetoed: verify.dedup.proximity_vetoed as f64,
        proximity_vetoed_pairs: Value::Array(verify.dedup.proximity_vetoed_pairs.clone()),
        grounded_available: verify.grounded.available,
        grounded_confirmed: verify.gate.confirmed.len() as f64,
        grounded_refuted: verify.gate.refuted.len() as f64,
        evidence_resolver_ran: review.evidence.ran,
        evidence_located_count: review.evidence.located as f64,
        evidence_line_corrected_count: review.evidence.line_corrected as f64,
        evidence_not_found_count: review.evidence.not_found as f64,
        critic_output: panel.critic_output.clone(),
        critic_gaps: panel.critic_gaps as f64,
        relays: json!([]),
        prior_reviews: rc
            .decisions
            .prior_reviews
            .iter()
            .map(|r| r.to_value())
            .collect(),
        prior_review_gate: rc.decisions.prior_review_gate.to_value(),
        fidelity_critic: json!({
            "ran": false,
            "violations": [],
            "skipped": "removed in v101: nothing acted on its flags",
        }),
        retest_claims: rc.decisions.retest_claims.clone(),
        report_as_posted: synthesis.report.as_posted.clone(),
        group_count: plan.group_count,
        churn: plan.churn,
        uncovered_files: json!(plan.uncovered_files),
        lens_not_reached: review
            .candidates
            .lens_not_reached
            .iter()
            .map(|f| json!(f))
            .collect(),
        incremental_scope: opt(&plan.incremental_scope),
        prior_review: opt(&plan.prior_review),
        incremental_fallback: opt(&plan.incremental_fallback),
        all_pr_files: plan.all_pr_files.len() as f64,
        carried_forward: synthesis.prior.outcome.carried.len() as f64,
        prior_outcome: synthesis.prior.outcome.to_json(),
        heuristic_escalated: synthesis.prior.heuristic.len() as f64,
        prior_re_examined: synthesis.prior_re_examined.clone(),
        max_panels: panel.max_panels,
        panel_skipped_for_budget: Value::Array(panel.panel_skipped_for_budget.clone()),
        tiebreak: panel.tiebreak.clone(),
        cost_breaker_fired: opt(&panel.cost_breaker_fired),
        output_ceiling: policy.output_ceiling,
        budget_total: Value::Null,
        cost_degraded_stages: Value::Array(panel.cost_degraded_stages.clone()),
        max_agents: policy.max_agents,
        agents_projected: panel.agents_projected,
        agents_projected_unbatched: panel.agents_projected_unbatched,
        round0_claude_batch_savings: panel.round0_claude_batch_savings,
        refine_claude_batch_savings: panel.refine_claude_batch_savings,
        max_refines: panel.max_refines,
        refines_skipped_for_budget: Value::Array(panel.refines_skipped_for_budget.clone()),
        external_slots: panel.external_slots as f64,
        artifact_dir: verify.vote_dir_path.to_string_lossy().into_owned(),
    }
}

/// The build that writes the row: `rust-` and a hash of the workspace's
/// sources (`build.rs`).
pub const ENGINE_VERSION: &str = env!("TRIBUNAL_ENGINE_VERSION");

/// `agentCost`'s `byKind` bucket for a dispatch label.
#[must_use]
pub fn kind_of(label: &str) -> Option<&'static str> {
    let head = label.split(':').next().unwrap_or(label);
    Some(match head {
        "lens" => "lens",
        "refute" | "refute-batch" => "refuter",
        "refine" => "strengthen",
        "defense" => "defense",
        "judge" => "adjudicator",
        "dedup-candidates" => "dedup",
        "pre-decided-check" => "pre-decided",
        "bot-vetting" => "bot-vetting",
        "cache-warmup" => "warmup",
        "completeness-critic" => "critic",
        "synthesize" => "synthesize",
        "panel-ceiling-tiebreak" | "verify-prior" => "mechanical",
        "questions" => "question-generator",
        "question" | "question-warmup" => "question-answer",
        "question-rank" => "question-rank",
        _ => return None,
    })
}

#[derive(Default)]
struct Tally {
    agents: u64,
    turns: u64,
    fresh: u64,
    cache_read: u64,
    cache_creation: u64,
    cache_write_5m: u64,
    cache_write_1h: u64,
    thinking: u64,
    output: u64,
    tool_uses: u64,
    cost_usd: f64,
}

impl Tally {
    fn add(&mut self, d: &DispatchResult) {
        self.agents += 1;
        self.turns += d.output.as_ref().map_or(0, |o| u64::from(o.num_turns));
        self.tool_uses += d.tool_calls.len() as u64;
        self.cost_usd += cost_of(d);
        for u in d.model_usage().into_values() {
            self.fresh += u.input_tokens;
            self.cache_read += u.cache_read_input_tokens;
            self.cache_creation += u.cache_creation_input_tokens;
            self.cache_write_5m += u.cache_creation_ephemeral5m_input_tokens;
            self.cache_write_1h += u.cache_creation_ephemeral1h_input_tokens;
            self.thinking += u.thinking_tokens;
            self.output += u.output_tokens;
        }
    }

    fn input(&self) -> u64 {
        self.fresh + self.cache_read + self.cache_creation
    }

    fn units(&self) -> f64 {
        let u =
            self.fresh as f64 + self.cache_creation as f64 * 1.25 + self.cache_read as f64 * 0.1;
        (u * 100.0).round() / 100.0
    }

    fn entry(&self) -> Value {
        json!({
            "agents": self.agents, "turns": self.turns, "inputTokens": self.input(),
            "outputTokens": self.output, "inputUnits": self.units(),
            "toolUses": self.tool_uses, "toolTurns": null, "toolUsesPerTurn": null,
            "costUsd": usd(self.cost_usd),
            "cacheRead": self.cache_read, "cacheWrite5m": self.cache_write_5m,
            "cacheWrite1h": self.cache_write_1h, "thinkingTokens": self.thinking,
        })
    }
}

/// The CLI's own estimate of a dispatch's price, at list price: what it
/// prints as `total_cost_usd`, not a bill.
fn cost_of(d: &DispatchResult) -> f64 {
    d.output.as_ref().map_or(0.0, |o| o.total_cost_usd)
}

fn usd(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

/// One row per lens: the focus it ran, why the plan had it, and what it cost.
/// `forced` when a risk path the PR touches forces that focus, `default`
/// otherwise; `overBudget` when the lens sits past the size-based budget, so
/// it exists only because the forced foci needed more lenses than the PR's
/// size gave. A lens whose focus is not one of the profile's sentences is
/// `unknown`. `files` is the review's scope and decides `forced`;
/// `filesOpened` counts against `pr_files`, every file the PR changes, since
/// an incremental re-review's lenses still read files outside its scope.
/// `filesReadOutside` lists the repo files outside the PR a lens opened, from
/// `repo_files`; it is `null` when the run had no list or no transcript.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn lens_cost(
    foci: &[Value],
    files: &[String],
    pr_files: &[String],
    repo_files: &RepoFiles,
    lens_budget: f64,
    overridden: bool,
    profile: &Value,
    lenses: &[DispatchResult],
) -> Value {
    let labels = foci_label_for(profile).unwrap_or_default();
    let forced: BTreeSet<String> = risk_path_rules(profile)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| files.iter().any(|f| r.re.test(f)))
        .map(|r| r.focus)
        .collect();
    let rows = foci
        .iter()
        .zip(lenses)
        .enumerate()
        .map(|(i, (focus, d))| {
            let lens = focus
                .as_str()
                .and_then(|s| labels.get(s))
                .and_then(Value::as_str)
                .or_else(|| focus.as_str().filter(|s| *s == crate::run::UNIT_LENS))
                .unwrap_or("unknown");
            let output: u64 = d.model_usage().values().map(|u| u.output_tokens).sum();
            let calls = d
                .transcript
                .as_deref()
                .map(crate::coverage_report::calls_in_transcript);
            let opened = calls
                .as_ref()
                .map(|c| crate::coverage_report::files_opened(c, pr_files));
            let outside = calls
                .as_ref()
                .filter(|_| !repo_files.is_empty())
                .map(|c| crate::coverage_report::repo_files_opened(c, repo_files));
            json!({
                "lens": lens,
                "why": if forced.contains(lens) { "forced" } else { "default" },
                "overBudget": !overridden && i as f64 >= lens_budget,
                "costUsd": usd(cost_of(d)),
                "toolUses": d.tool_calls.len(),
                "turns": d.output.as_ref().map_or(0, |o| o.num_turns),
                "outputTokens": output,
                "filesOpened": opened.as_ref().map(Vec::len),
                "filesRead": opened,
                "filesReadOutside": outside,
            })
        })
        .collect();
    Value::Array(rows)
}

/// `effort` (null when the run set none and the CLI's default applied),
/// `effortSource` (`flag`, `operator-settings` or `cli-default`),
/// `claudeCliVersion`, and `actionRef`, the GitHub Action ref that ran the
/// review (`TRIBUNAL_ACTION_REF`, which the Action sets), null elsewhere.
#[must_use]
pub fn effort_metrics(
    policy: &DispatchPolicy,
    args: &RunArgs,
    action_ref: Option<String>,
) -> [(&'static str, Value); 4] {
    let source = match (&policy.effort, &policy.effort_source) {
        (None, _) => "cli-default".to_owned(),
        (Some(_), Some(s)) => s.clone(),
        (Some(_), None) => "unknown".to_owned(),
    };
    [
        ("effort", json!(policy.effort)),
        ("effortSource", json!(source)),
        ("claudeCliVersion", json!(args.claude_cli_version)),
        ("actionRef", json!(action_ref.filter(|r| !r.is_empty()))),
    ]
}

/// The PR files a lens's saved transcript names in a tool call, or `None`
/// when no transcript was saved and the reads are unknown.
fn opened_by(d: &DispatchResult, files: &[String]) -> Option<Vec<String>> {
    let path = d.transcript.as_deref()?;
    Some(crate::coverage_report::files_opened(
        &crate::coverage_report::calls_in_transcript(path),
        files,
    ))
}

/// The PR files no lens named in a tool call. They may still have been read
/// in the diff every lens receives; this says no lens opened them beyond it.
/// `null` when no lens left a transcript to read.
#[must_use]
pub fn pr_files_not_opened(files: &[String], lenses: &[DispatchResult]) -> Value {
    let opened: Vec<Vec<String>> = lenses.iter().filter_map(|d| opened_by(d, files)).collect();
    if opened.is_empty() {
        return Value::Null;
    }
    let seen: BTreeSet<&String> = opened.iter().flatten().collect();
    json!(files
        .iter()
        .filter(|f| !seen.contains(f))
        .collect::<Vec<_>>())
}

/// `prFilesNotOpened`, and `lightFiles` when the profile kept any. Light
/// files were kept from the lenses on purpose, so they are not counted as
/// files no lens opened.
#[must_use]
pub fn lens_coverage(
    all_pr_files: &[String],
    light_files: &[String],
    lenses: &[DispatchResult],
) -> Vec<(&'static str, Value)> {
    let lens_files: Vec<String> = all_pr_files
        .iter()
        .filter(|f| !light_files.contains(f))
        .cloned()
        .collect();
    let mut out = vec![("prFilesNotOpened", pr_files_not_opened(&lens_files, lenses))];
    if !light_files.is_empty() {
        out.push(("lightFiles", json!(light_files)));
    }
    out
}

/// The directory the lenses' transcripts were saved in, so a reader can find
/// them before the operating system clears it.
#[must_use]
pub fn transcripts_dir(lenses: &[DispatchResult]) -> Value {
    lenses
        .iter()
        .find_map(|d| d.transcript.as_deref()?.parent())
        .map_or(Value::Null, |p| json!(p.to_string_lossy()))
}

/// `agentCost` in the schema's shape, from the CLI's own usage figures. The
/// output side is exact here; `toolTurns` is not reported by the CLI.
#[must_use]
pub fn agent_cost(dispatches: &[(&str, &DispatchResult)]) -> Value {
    let mut total = Tally::default();
    let mut by_kind: BTreeMap<&'static str, Tally> = BTreeMap::new();
    let mut by_model: BTreeMap<String, Tally> = BTreeMap::new();
    let mut unclassified = Tally::default();
    for (label, d) in dispatches {
        total.add(d);
        match kind_of(label) {
            Some(k) => by_kind.entry(k).or_default().add(d),
            None => unclassified.add(d),
        }
        let model = d
            .model_usage()
            .into_keys()
            .next()
            .unwrap_or_else(|| "unknown".to_owned());
        by_model.entry(model).or_default().add(d);
    }
    json!({
        "runId": null,
        "turns": total.turns,
        "inputTokens": total.input(),
        "outputTokens": total.output,
        "inputUnits": total.units(),
        "outputExact": true,
        "cacheRead": total.cache_read,
        "cacheCreation": total.cache_creation,
        "cacheWrite5m": total.cache_write_5m,
        "cacheWrite1h": total.cache_write_1h,
        "thinkingTokens": total.thinking,
        "toolUses": total.tool_uses,
        "toolTurns": null,
        "toolUsesPerTurn": null,
        "agents": total.agents,
        "costUsd": usd(total.cost_usd),
        "missingTranscripts": 0,
        "byKind": by_kind.iter().map(|(k, t)| ((*k).to_owned(), t.entry())).collect::<Map<_, _>>(),
        "byModel": by_model.iter().map(|(k, t)| (k.clone(), t.entry())).collect::<Map<_, _>>(),
        "unclassified": {"agents": unclassified.agents, "inputTokens": unclassified.input()},
    })
}

/// What the persist step leaves: the row as the run knows it, whether the
/// last row on disk is this run's, and why not when it is not.
#[derive(Debug, Clone)]
pub struct Persisted {
    pub metrics: Value,
    pub verified: bool,
    pub detail: Option<String>,
}

/// The newest row on disk, read the way the row check reads it.
fn last_row(data_dir: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(data_dir.join("metrics.jsonl")).ok()?;
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?;
    let r: Value = serde_json::from_str(line).ok()?;
    Some(json!({
        "found": true,
        "pr": js::get(&r, "pr"),
        "repo": js::get(&r, "repo"),
        "headSha": js::get(&r, "headSha"),
        "findings": js::get(&r, "findings").and_then(Value::as_array).map_or(0, Vec::len),
    }))
}

/// Why a lens dispatch came back without an answer, read from its exit and
/// what the CLI printed: `rate-limit`, `overloaded`, `auth`, `timeout`,
/// `killed`, `spawn-failed`, `no-answer` (it exited 0 with no schema'd
/// answer) or `error`.
fn failure_class(d: &DispatchResult) -> &'static str {
    let said = format!(
        "{} {}",
        d.stderr_tail,
        d.output
            .as_ref()
            .and_then(|o| o.result.as_deref())
            .unwrap_or("")
    )
    .to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| said.contains(w));
    match &d.exit {
        Exit::TimedOut => "timeout",
        Exit::Killed(_) => "killed",
        Exit::SpawnFailed(_) => "spawn-failed",
        _ if has(&["429", "rate limit", "rate_limit", "usage limit"]) => "rate-limit",
        _ if has(&["529", "overloaded"]) => "overloaded",
        _ if has(&[
            "401",
            "403",
            "authentication",
            "not logged in",
            "invalid api key",
        ]) =>
        {
            "auth"
        }
        Exit::Code(0) => "no-answer",
        Exit::Code(_) => "error",
    }
}

/// The lens dispatches that returned no answer, by lens and cause: the
/// row's `lensFailures`.
fn lens_failures(labels: &[String], lenses: &[DispatchResult]) -> Value {
    Value::Array(
        labels
            .iter()
            .zip(lenses)
            .filter(|(_, d)| d.structured().is_none())
            .map(|(l, d)| json!({"lens": l, "cause": failure_class(d)}))
            .collect(),
    )
}

fn stage_seconds(
    review: &ReviewOutcome,
    verify: &VerifyOutcome,
    synthesis: &SynthesisOutcome,
) -> Value {
    let questions = review.questions.as_ref().map(|q| q.seconds);
    let mut row = stage_seconds_row([
        review.context_seconds,
        review.lenses_seconds,
        verify.dedup_seconds,
        verify.panel_seconds,
        verify.panel.critic_seconds,
        synthesis.synthesize_seconds,
    ]);
    // Not from the workflow: under `--scenario-questions` the questions get
    // their own stage, which overlaps the lenses, and the ranking its own.
    if let Some(q) = questions {
        let rank = verify
            .question_rank
            .as_ref()
            .and_then(|r| js::get(r, "seconds"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        add_question_stages(&mut row, q, rank);
    }
    row
}

/// The question stage runs beside the lenses on its own clock, so `lenses`
/// and `questions` overlap; the ranking after the panel gets `rank`.
fn add_question_stages(row: &mut Value, questions: f64, rank: f64) {
    let tenth = |x: f64| (x * 10.0).round() / 10.0;
    row["questions"] = json!(tenth(questions));
    row["rank"] = json!(tenth(rank));
}

fn stage_seconds_row(seconds: [f64; 6]) -> Value {
    let tenth = |x: f64| (x * 10.0).round() / 10.0;
    let names = [
        "context",
        "lenses",
        "dedup",
        "panel",
        "critic",
        "synthesize",
    ];
    Value::Object(
        names
            .iter()
            .zip(seconds)
            .map(|(k, v)| ((*k).to_owned(), json!(tenth(v))))
            .collect(),
    )
}

/// What the grounded gate had to decide on: how many deduped candidates
/// claimed a compile error (`mechanicalClaim`), how many diagnostics the
/// checker reported in PR files (null when no usable typecheck ran), and how
/// many candidates went to the panel carrying a nearby diagnostic.
fn grounded_input(candidates: &[Value], grounded: &Grounded, gate: &GroundedGate) -> Value {
    let claims = candidates
        .iter()
        .filter(|c| js::truthy(js::get(c, "mechanicalClaim")))
        .count();
    let diagnostics = grounded
        .available
        .then(|| grounded.diags_by_file.diagnostic_count());
    json!({
        "mechanicalClaims": claims,
        "prDiagnostics": diagnostics,
        "diagnosticToPanel": gate.diagnostic_to_panel,
    })
}

/// `runtimeConfirm`, always written so a comparison can tell the runs apart,
/// and `runtimeChecks`, null unless `--runtime-confirm` ran.
#[must_use]
pub fn runtime_metrics(enabled: bool, record: Option<&Value>) -> [(&'static str, Value); 2] {
    [
        ("runtimeConfirm", json!(enabled)),
        ("runtimeChecks", record.cloned().unwrap_or(Value::Null)),
    ]
}

/// What the grounded typecheck was: the checker that ran (`tsc`, `mypy`,
/// `pyright`), the marker that says why none did, or null when the review had
/// no typecheck to run.
fn grounded_checker(text: Option<&str>) -> Value {
    let Some(text) = text else {
        return Value::Null;
    };
    for line in text.lines().map(str::trim) {
        if let Some(tool) = line.strip_prefix("PY_CHECKER ") {
            return json!(tool);
        }
        if line == "NO_TSCONFIG"
            || line == python_typecheck::NO_CONFIG
            || line.starts_with("DEGRADED_")
        {
            return json!(line);
        }
    }
    json!("tsc")
}

/// The row keys `persist_phase` takes from the synthesis outcome.
fn set_coverage_keys(metrics: &mut Value, unread_risk_files: &[String], nh: &NeedsHuman) {
    metrics["unreadRiskFiles"] = json!(unread_risk_files);
    metrics["needsHuman"] = nh.to_value();
}

/// The end of the Synthesize phase: build the row, write the payload files,
/// run `persist-run`, fold what it prints back into the row, and check the
/// row landed.
///
/// # Errors
/// When the row cannot be built or the vote directory cannot be written.
pub fn persist_phase(
    rt: &Runtime,
    args: &RunArgs,
    policy: &DispatchPolicy,
    review: &ReviewOutcome,
    verify: &VerifyOutcome,
    synthesis: &SynthesisOutcome,
    logs: &mut Vec<String>,
) -> Result<Persisted, String> {
    let scope = metrics_scope(args, policy, review, verify, synthesis);
    let mut metrics = metrics_row(&scope)?;
    let lenses = review.context.plan.lens_plan.len();
    let labelled: Vec<(&str, &DispatchResult)> = review
        .dispatches
        .iter()
        .enumerate()
        .map(|(i, d)| (if i < lenses { "lens" } else { "bot-vetting" }, d))
        .chain(review.warmup.iter().map(|d| ("cache-warmup", d)))
        .chain(review.part_warmups.iter().map(|d| ("cache-warmup", d)))
        .chain(
            review
                .questions
                .iter()
                .flat_map(|q| q.dispatches.iter().map(|(l, d)| (l.as_str(), d))),
        )
        .chain(verify.dispatches.iter().map(|(l, d)| (l.as_str(), d)))
        .chain(synthesis.dispatches.iter().map(|(l, d)| (l.as_str(), d)))
        .collect();
    metrics["agentCost"] = agent_cost(&labelled);
    let plan = &review.context.plan;
    let foci: Vec<Value> = plan.lens_plan.iter().map(|s| s.focus.clone()).collect();
    metrics["lensCost"] = lens_cost(
        &foci,
        &plan.files,
        &plan.all_pr_files,
        &review.context.repo_files,
        plan.lens_budget,
        plan.lenses_override.is_some(),
        &review.prepared.profile,
        &review.dispatches[..lenses.min(review.dispatches.len())],
    );
    metrics["stageSeconds"] = stage_seconds(review, verify, synthesis);
    metrics["groundedChecker"] =
        grounded_checker(verify.typecheck.as_ref().map(|t| t.text.as_str()));
    metrics["groundedInput"] = grounded_input(
        &verify.dedup.panel_candidates,
        &verify.grounded,
        &verify.gate,
    );
    for (k, v) in runtime_metrics(args.runtime_confirm, verify.runtime.as_ref()) {
        metrics[k] = v;
    }
    metrics["repoResolution"] = verify
        .repo_cwd
        .to_json(&review.prepared.repo, &rt.operator.cwd);
    metrics["depsDrift"] = json!(verify.deps_drift);
    metrics["anchorFormat"] = crate::coverage_report::anchor_format(&synthesis.verified_anchors);
    metrics["crossRepoReads"] = json!(synthesis.coverage.cross_repo_reads);
    metrics["criticNotChecked"] = synthesis.coverage.not_checked_json();
    metrics["coverageContradictions"] = synthesis.coverage.contradictions_json();
    metrics["engine"] = json!("rust");
    metrics["engineVersion"] = json!(ENGINE_VERSION);
    metrics["pluginVersion"] =
        tribunal_context::post_footer::own_plugin_version(&rt.plugin_root.to_string_lossy())
            .unwrap_or(Value::Null);
    metrics["scenarioQuestions"] = review.questions.as_ref().map_or(Value::Null, |q| {
        let mut m = q.metrics();
        m["ranking"] = verify.question_rank.clone().unwrap_or(Value::Null);
        m
    });
    metrics["split"] = review.split.clone().unwrap_or(Value::Null);
    metrics["noRefuters"] = json!(args.no_refuters);
    metrics["repoPrivate"] = json!(review.prepared.repo_private);
    metrics["foreignReposDropped"] = json!(review.prepared.foreign_repos_dropped);
    for (k, v) in effort_metrics(policy, args, std::env::var("TRIBUNAL_ACTION_REF").ok()) {
        metrics[k] = v;
    }
    metrics["verifiedByRepair"] = verify.anchor_repair.clone();
    metrics["blockMinWorth"] = json!(args.block_min_worth);
    metrics["lensNotReachedKinds"] = kind_counts(&review.candidates.lens_gaps);
    set_coverage_keys(
        &mut metrics,
        &synthesis.unread_risk_files,
        &synthesis.needs_human,
    );
    metrics["lensFailures"] = lens_failures(
        &review.labels,
        &review.dispatches[..lenses.min(review.dispatches.len())],
    );
    let lens_dispatches = &review.dispatches[..lenses.min(review.dispatches.len())];
    for (key, value) in lens_coverage(&plan.all_pr_files, &plan.light_files, lens_dispatches) {
        metrics[key] = value;
    }
    metrics["transcriptsDir"] = transcripts_dir(lens_dispatches);
    // `agentsActual` stays null through the self-audit, as the workflow's row
    // does, and is patched in afterwards the way SKILL.md's Step 4 patches it.
    let agent_count = labelled.len();

    let vd = &verify.vote_dir_path;
    std::fs::create_dir_all(vd).map_err(|e| format!("cannot create {}: {e}", vd.display()))?;
    let write = |name: &str, body: String| {
        std::fs::write(vd.join(name), body).map_err(|e| format!("cannot write {name}: {e}"))
    };
    let votes = external_votes(&verify.verdicts.results);
    let has_votes = !votes.is_empty();
    let expected = js::get(&metrics, "findings")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    write("metrics.json", persist_json(&metrics))?;
    write(
        "report.json",
        persist_json(&json!({ "report": synthesis.report.report })),
    )?;
    if has_votes {
        write("recorded-votes.json", persist_json(&Value::Array(votes)))?;
    }

    let head_sha = js::get(&review.context.pr_context, "headRefOid")
        .and_then(Value::as_str)
        .unwrap_or("");
    let start_hint = review
        .context
        .plan
        .start_epoch
        .map_or(String::new(), |e| format!("{}", e as u64));
    let pr: u64 = args
        .pr
        .parse()
        .map_err(|_| format!("PR number {} is not a number", args.pr))?;
    let plugin_root = rt.plugin_root.to_string_lossy();
    let line = persist_run::run(&PersistRun {
        vote_dir: vd,
        has_votes,
        expected_findings: expected,
        pr,
        head_sha,
        batch_panels: verify.panel.batch_panels_active,
        start_epoch_hint: &start_hint,
        repo: Some(review.prepared.repo.as_str()),
        data_dir: &rt.data_dir,
        plugin_root: &plugin_root,
        now: inflight::now_epoch(),
    });
    let bookkeeping: Option<Value> = serde_json::from_str(&line).ok();
    let b = bookkeeping.as_ref();

    let rec = resolve_vote_reconciliation(b.and_then(|b| js::get(b, "reconciliation")), has_votes);
    reconciliation_logs(&rec, has_votes, &vd.to_string_lossy(), logs);
    metrics["voteReconciliation"] = rec;
    metrics["selfAudit"] = self_audit(b, logs);
    for (k, v) in wall_clock_fields(b) {
        metrics[k] = v;
    }
    let persisted = b
        .and_then(|b| js::get(b, "persisted"))
        .cloned()
        .unwrap_or(json!("reconcile-audit-persist returned nothing usable"));

    let check = last_row(&rt.data_dir);
    let pr_value = json!(pr);
    let verified = row_is_this_run(
        check.as_ref(),
        &pr_value,
        &review.prepared.repo,
        Some(head_sha),
        expected,
    );
    let detail = (!verified).then(|| {
        format!(
            "expected pr {pr} / {expected} findings, no recent row on disk matches; the newest reports {}. persist-metrics returned: {}",
            js::stringify(check.as_ref().unwrap_or(&Value::Null), ""),
            tribunal_core::lens::js_ext::utf16_prefix_lossy(&to_js_string(Some(&persisted)), 400)
        )
    });
    if let Some(d) = &detail {
        logs.push(format!(
            "METRICS ROW NOT VERIFIED — {d}. The run's measurement is incomplete; the returned metrics object is the authoritative copy."
        ));
    } else {
        let ledger = LedgerEnv {
            home: rt.operator.home.clone(),
            cwd: rt.operator.cwd.to_string_lossy().into_owned(),
            data_dir: Some(rt.data_dir.to_string_lossy().into_owned()),
            project_dir: None,
            lock_wait: tribunal_context::ledger::lock_wait(),
        };
        let patched = review_record::run(
            &[
                "--pr",
                args.pr.as_str(),
                "--repo",
                review.prepared.repo.as_str(),
                "--head-sha",
                head_sha,
                "--posted",
                "false",
                "--verdict",
                synthesis.verdict.guess,
                "--agent-count",
                agent_count.to_string().as_str(),
            ]
            .map(str::to_owned),
            &ledger,
        );
        if patched.code == 0 {
            metrics["agentsActual"] = json!(agent_count);
        } else {
            logs.push(format!(
                "agentsActual not patched onto the row: {}",
                patched.stderr.trim()
            ));
        }
    }
    Ok(Persisted {
        metrics,
        verified,
        detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn the_lens_mode_is_named_units_plain_or_methodology() {
        use crate::run::LensModeChoice;
        let named = |plain, units| {
            lens_mode_name(LensModeChoice {
                plain,
                auto: false,
                units,
                units_fallback: false,
            })
        };
        assert_eq!(named(false, true), "units");
        assert_eq!(named(true, false), "plain");
        assert_eq!(named(false, false), "methodology");
    }

    #[test]
    fn a_units_run_that_fell_back_is_recorded_as_methodology_from_units_fallback() {
        use crate::run::LensModeChoice;
        let fell_back = LensModeChoice {
            units_fallback: true,
            ..LensModeChoice::default()
        };
        assert_eq!(lens_mode_name(fell_back), "methodology");
        assert_eq!(lens_mode_source_name(fell_back), "units-fallback");
        let auto = LensModeChoice {
            auto: true,
            ..LensModeChoice::default()
        };
        assert_eq!(lens_mode_source_name(auto), "auto");
        assert_eq!(lens_mode_source_name(LensModeChoice::default()), "flag");
    }

    #[test]
    fn the_units_fields_come_from_what_the_picker_returned() {
        use crate::run::UnitsOutcome;
        use crate::units::{PickedUnits, Unit, UnitKind};
        assert_eq!(units_fields(None), Value::Null);
        let unit = |file: &str| Unit {
            file: file.into(),
            name: "t".into(),
            kind: UnitKind::Test,
            start_line: 1,
            end_line: 2,
            reason: "r".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        };
        let outcome = UnitsOutcome {
            picked: PickedUnits {
                units: vec![unit("a.spec.ts"), unit("b.spec.ts")],
                not_reached: vec![unit("c.spec.ts")],
                uncovered_files: vec!["d.spec.ts".into()],
            },
            anchors_at_pin_date: true,
            samples: 1,
        };
        let mut grouped = outcome.clone();
        grouped.picked.units = vec![
            unit("a.spec.ts"),
            Unit {
                kind: UnitKind::Config,
                ..unit(".env.sample")
            },
            Unit {
                kind: UnitKind::Config,
                ..unit("playwright.config.ts")
            },
        ];
        assert_eq!(units_fields(Some(&grouped))["unitsDispatched"], json!(2));
        let mut sampled = grouped.clone();
        sampled.samples = 2;
        assert_eq!(units_fields(Some(&sampled))["unitsDispatched"], json!(3));
        assert_eq!(units_fields(Some(&sampled))["unitSamples"], json!(2));
        assert_eq!(units_fields(Some(&grouped))["unitCount"], json!(4));
        assert_eq!(
            units_fields(Some(&outcome)),
            json!({
                "unitCount": 3,
                "unitsDispatched": 2,
                "unitSamples": 1,
                "unitsNotReached": 1,
                "uncoveredFiles": ["d.spec.ts"],
                "anchorsAtPinDate": true,
            })
        );
    }
    use tribunal_agent::{CliResult, Exit, ModelUsage};

    fn dispatch(cost: f64, tools: usize, output: u64) -> DispatchResult {
        DispatchResult {
            exit: Exit::Code(0),
            output: Some(CliResult {
                subtype: "success".into(),
                is_error: false,
                result: None,
                structured_output: None,
                num_turns: 3,
                session_id: None,
                duration_ms: 0,
                total_cost_usd: cost,
                model_usage: BTreeMap::from([(
                    "claude-sonnet-5-5".to_owned(),
                    ModelUsage {
                        input_tokens: 0,
                        output_tokens: output,
                        cache_read_input_tokens: 0,
                        cache_creation_input_tokens: output * 3,
                        cache_creation_ephemeral5m_input_tokens: output * 2,
                        cache_creation_ephemeral1h_input_tokens: output,
                        thinking_tokens: output / 2,
                        cost_usd: cost,
                    },
                )]),
                permission_denials: Vec::new(),
            }),
            stderr_tail: String::new(),
            tool_calls: vec!["Read".to_owned(); tools],
            transcript: None,
        }
    }

    fn profile() -> Value {
        json!({
            "foci": {"correctness": "c", "security": "s", "migration": "m"},
            "riskPaths": [{"focus": "migration", "pattern": "^tests/signup"}],
        })
    }

    // Recorded real tsc output, from the goldens of diff_grounded_typecheck.rs.
    const TSC_TWO_ERRORS: &str = "CREATED_WORKTREE <wt>\nsrc/a.ts(1,14): error TS2322: Type 'string' is not assignable to type 'number'.\nsrc/a.ts(2,14): error TS2322: Type 'number' is not assignable to type 'string'.\n---COVERED--- 2\nsrc/a.ts";
    const TSC_CLEAN: &str = "CREATED_WORKTREE <wt>\nNO_DIAGNOSTICS\n---COVERED--- 1\nsrc/a.ts";
    const TSC_DRIFT: &str = "CREATED_WORKTREE <wt>\nDEGRADED_SCHEMA_DRIFT";

    fn input_for(candidates: &[Value], grounded: &Grounded) -> Value {
        let pr = ["src/a.ts".to_owned()];
        let gate =
            crate::verify::grounded_gate(candidates, grounded, &pr, &mut Vec::new()).unwrap();
        grounded_input(candidates, grounded, &gate)
    }

    fn grounded_from(text: &str) -> Grounded {
        crate::verify::apply_typecheck_result(text, &["src/a.ts".to_owned()], &mut Vec::new())
            .unwrap()
    }

    #[test]
    fn grounded_input_counts_compile_claims_and_pr_diagnostics() {
        let candidates = [
            json!({"file": "src/a.ts", "line": 1, "mechanicalClaim": "type-error"}),
            json!({"file": "src/a.ts", "line": 4}),
            json!({"file": "src/a.ts", "line": 9, "mechanicalClaim": null}),
            json!({"file": "src/b.ts", "line": 3, "mechanicalClaim": "undefined-symbol"}),
        ];
        assert_eq!(
            input_for(&candidates, &grounded_from(TSC_TWO_ERRORS)),
            json!({"mechanicalClaims": 2, "prDiagnostics": 2, "diagnosticToPanel": 1})
        );
        assert_eq!(
            input_for(&candidates, &grounded_from(TSC_CLEAN)),
            json!({"mechanicalClaims": 2, "prDiagnostics": 0, "diagnosticToPanel": 0})
        );
    }

    #[test]
    fn grounded_input_has_no_diagnostic_count_without_a_usable_typecheck() {
        assert_eq!(
            input_for(&[], &grounded_from(TSC_DRIFT)),
            json!({"mechanicalClaims": 0, "prDiagnostics": null, "diagnosticToPanel": 0})
        );
        assert_eq!(
            input_for(&[], &Grounded::default()),
            json!({"mechanicalClaims": 0, "prDiagnostics": null, "diagnosticToPanel": 0})
        );
    }

    #[test]
    fn grounded_checker_names_the_tool_or_the_reason_none_ran() {
        let name = |t: Option<&str>| grounded_checker(t);
        assert_eq!(name(None), Value::Null);
        assert_eq!(
            name(Some(
                "PY_CHECKER mypy\nNO_DIAGNOSTICS\n---COVERED--- 1\na.py"
            )),
            json!("mypy")
        );
        assert_eq!(
            name(Some("PY_CHECKER pyright\nNO_DIAGNOSTICS")),
            json!("pyright")
        );
        assert_eq!(name(Some("PY_NO_CONFIG")), json!("PY_NO_CONFIG"));
        assert_eq!(
            name(Some("DEGRADED_PY_NOT_INSTALLED")),
            json!("DEGRADED_PY_NOT_INSTALLED")
        );
        assert_eq!(name(Some("NO_TSCONFIG")), json!("NO_TSCONFIG"));
        assert_eq!(
            name(Some("CREATED_WORKTREE /w\nDEGRADED_SCHEMA_DRIFT")),
            json!("DEGRADED_SCHEMA_DRIFT")
        );
        assert_eq!(
            name(Some(
                "CREATED_WORKTREE /w\nsrc/a.ts(1,1): error TS2322: x\n---COVERED--- 1\nsrc/a.ts"
            )),
            json!("tsc")
        );
    }

    #[test]
    fn stage_seconds_rounds_to_a_tenth_and_names_every_stage() {
        let row = stage_seconds_row([1.04, 20.26, 0.0, 99.95, 5.5, 12.0]);
        assert_eq!(
            row,
            json!({"context": 1.0, "lenses": 20.3, "dedup": 0.0, "panel": 100.0,
                   "critic": 5.5, "synthesize": 12.0})
        );
    }

    #[test]
    fn question_mode_adds_its_own_stages_and_leaves_the_lenses_alone() {
        let mut row = stage_seconds_row([1.0, 59.3, 6.5, 44.2, 46.7, 37.1]);
        add_question_stages(&mut row, 280.04, 12.36);
        assert_eq!(row["lenses"], json!(59.3));
        assert_eq!(row["questions"], json!(280.0));
        assert_eq!(row["rank"], json!(12.4));
        assert_eq!(row["panel"], json!(44.2));
    }

    #[test]
    fn scenario_question_dispatches_have_their_own_cost_kinds() {
        assert_eq!(kind_of("questions:2"), Some("question-generator"));
        assert_eq!(kind_of("question:17"), Some("question-answer"));
        assert_eq!(kind_of("question-warmup"), Some("question-answer"));
        assert_eq!(kind_of("lens:3"), Some("lens"));
    }

    #[test]
    fn agent_cost_adds_up_dollars_per_kind() {
        let (a, b, c) = (
            dispatch(0.25, 1, 10),
            dispatch(0.5, 2, 20),
            dispatch(0.125, 0, 5),
        );
        let cost = agent_cost(&[("lens", &a), ("lens", &b), ("synthesize", &c)]);
        assert_eq!(cost["costUsd"], json!(0.875));
        assert_eq!(cost["byKind"]["lens"]["costUsd"], json!(0.75));
        assert_eq!(cost["byKind"]["synthesize"]["costUsd"], json!(0.125));
    }

    #[test]
    fn agent_cost_splits_cache_writes_by_lifetime_and_counts_thinking() {
        let (a, b) = (dispatch(0.25, 1, 10), dispatch(0.5, 2, 20));
        let cost = agent_cost(&[("lens", &a), ("completeness-critic", &b)]);
        assert_eq!(cost["cacheWrite5m"], json!(60));
        assert_eq!(cost["cacheWrite1h"], json!(30));
        assert_eq!(cost["thinkingTokens"], json!(15));
        assert_eq!(cost["byKind"]["lens"]["cacheWrite5m"], json!(20));
        assert_eq!(cost["byKind"]["critic"]["cacheWrite1h"], json!(20));
        assert_eq!(cost["byKind"]["critic"]["thinkingTokens"], json!(10));
    }

    #[test]
    fn lens_cost_names_a_unit_dispatch_unit() {
        let rows = lens_cost(
            &[json!("unit")],
            &[],
            &[],
            &RepoFiles::default(),
            2.0,
            false,
            &profile(),
            &[dispatch(0.1, 2, 10)],
        );
        assert_eq!(rows[0]["lens"], json!("unit"));
    }

    #[test]
    fn lens_cost_names_each_lens_and_why_it_ran() {
        let foci = [json!("m"), json!("s"), json!("c")];
        let files = ["tests/signup.spec.ts".to_owned()];
        let lenses = [
            dispatch(0.3, 8, 100),
            dispatch(0.2, 5, 50),
            dispatch(0.11119, 21, 70),
        ];
        let rows = lens_cost(
            &foci,
            &files,
            &files,
            &RepoFiles::default(),
            2.0,
            false,
            &profile(),
            &lenses,
        );
        assert_eq!(
            rows,
            json!([
                {"lens": "migration", "why": "forced", "overBudget": false, "costUsd": 0.3,
                 "toolUses": 8, "turns": 3, "outputTokens": 100, "filesOpened": null, "filesRead": null, "filesReadOutside": null},
                {"lens": "security", "why": "default", "overBudget": false, "costUsd": 0.2,
                 "toolUses": 5, "turns": 3, "outputTokens": 50, "filesOpened": null, "filesRead": null, "filesReadOutside": null},
                {"lens": "correctness", "why": "default", "overBudget": true, "costUsd": 0.1112,
                 "toolUses": 21, "turns": 3, "outputTokens": 70, "filesOpened": null, "filesRead": null, "filesReadOutside": null},
            ])
        );
    }

    #[test]
    fn effort_metrics_name_where_the_effort_came_from() {
        let args = RunArgs {
            claude_cli_version: Some("2.1.316 (Claude Code)".into()),
            ..RunArgs::default()
        };
        let row = |effort: Option<&str>, source: Option<&str>, action: Option<&str>| {
            let policy = DispatchPolicy {
                effort: effort.map(str::to_owned),
                effort_source: source.map(str::to_owned),
                ..DispatchPolicy::default()
            };
            effort_metrics(&policy, &args, action.map(str::to_owned))
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect::<BTreeMap<String, Value>>()
        };
        let flag = row(
            Some("high"),
            Some("flag"),
            Some("xmartlabs/agent-skills@v1.4.3"),
        );
        assert_eq!(flag["effort"], json!("high"));
        assert_eq!(flag["effortSource"], json!("flag"));
        assert_eq!(flag["claudeCliVersion"], json!("2.1.316 (Claude Code)"));
        assert_eq!(flag["actionRef"], json!("xmartlabs/agent-skills@v1.4.3"));
        let settings = row(Some("medium"), Some("operator-settings"), None);
        assert_eq!(settings["effortSource"], json!("operator-settings"));
        assert_eq!(settings["actionRef"], Value::Null);
        let default = row(None, None, Some(""));
        assert_eq!(default["effort"], Value::Null);
        assert_eq!(default["effortSource"], json!("cli-default"));
        assert_eq!(
            default["actionRef"],
            Value::Null,
            "an empty ref is not recorded"
        );
    }

    #[test]
    fn lens_reads_come_from_the_saved_transcripts() {
        let dir = std::env::temp_dir().join(format!("tribunal-reads-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("lens_1.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/w/src/a.ts"}}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"cd /w; sed -n 1,9p ./lib/c.py; git show abc:docs/README.md","description":"read lib/d.py"}}]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"StructuredOutput","input":{"summary":"src/b.ts lib/d.py"}}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        let files = ["src/a.ts".to_owned(), "src/b.ts".to_owned()];
        let repo = RepoFiles::new(
            "/w",
            [
                "src/a.ts",
                "src/b.ts",
                "lib/c.py",
                "lib/d.py",
                "docs/README.md",
                "README.md",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            &files,
        );
        let mut read = dispatch(0.1, 2, 1);
        read.transcript = Some(transcript);
        let unsaved = dispatch(0.1, 1, 1);

        let in_scope = ["src/b.ts".to_owned()];
        let rows = lens_cost(
            &[json!("c"), json!("s")],
            &in_scope,
            &files,
            &repo,
            2.0,
            false,
            &profile(),
            &[read.clone(), unsaved.clone()],
        );
        assert_eq!(rows[0]["filesOpened"], json!(1));
        assert_eq!(rows[0]["filesRead"], json!(["src/a.ts"]));
        assert_eq!(
            rows[0]["filesReadOutside"],
            json!(["docs/README.md", "lib/c.py"]),
            "repo files outside the PR; no suffix match, the description and the answer not counted"
        );
        assert_eq!(rows[1]["filesOpened"], Value::Null);
        assert_eq!(rows[1]["filesRead"], Value::Null);
        assert_eq!(rows[1]["filesReadOutside"], Value::Null);
        let unknown_repo = lens_cost(
            &[json!("c")],
            &in_scope,
            &files,
            &RepoFiles::default(),
            2.0,
            false,
            &profile(),
            std::slice::from_ref(&read),
        );
        assert_eq!(unknown_repo[0]["filesReadOutside"], Value::Null);
        assert_eq!(
            pr_files_not_opened(&files, &[read.clone(), unsaved.clone()]),
            json!(["src/b.ts"])
        );
        assert_eq!(
            pr_files_not_opened(&files, std::slice::from_ref(&unsaved)),
            Value::Null
        );
        let with_light = [
            "src/a.ts".to_owned(),
            "src/b.ts".to_owned(),
            "yarn.lock".to_owned(),
        ];
        assert_eq!(
            lens_coverage(
                &with_light,
                &["yarn.lock".to_owned()],
                std::slice::from_ref(&read)
            ),
            vec![
                ("prFilesNotOpened", json!(["src/b.ts"])),
                ("lightFiles", json!(["yarn.lock"]))
            ]
        );
        assert_eq!(
            lens_coverage(&files, &[], std::slice::from_ref(&read)),
            vec![("prFilesNotOpened", json!(["src/b.ts"]))]
        );
        assert_eq!(
            transcripts_dir(&[unsaved.clone(), read]),
            json!(dir.to_string_lossy())
        );
        assert_eq!(transcripts_dir(&[unsaved]), Value::Null);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_overridden_count_is_never_over_budget() {
        let foci = [json!("c"), json!("x")];
        let lenses = [dispatch(0.1, 1, 1), dispatch(0.1, 1, 1)];
        let rows = lens_cost(
            &foci,
            &[],
            &[],
            &RepoFiles::default(),
            1.0,
            true,
            &profile(),
            &lenses,
        );
        assert_eq!(rows[1]["overBudget"], json!(false));
        assert_eq!(rows[1]["lens"], json!("unknown"));
    }

    #[test]
    fn persist_phase_writes_needs_human() {
        use crate::needs_human::Reason;
        use tribunal_core::profile::needs_human::Signal;
        let nh = NeedsHuman {
            raised: true,
            reasons: vec![Reason {
                signal: Signal::LensEmpty,
                detail: "1 of 4 lens(es) returned nothing".to_owned(),
            }],
        };
        let mut row = json!({});
        set_coverage_keys(&mut row, &["src/widgets.ts".to_owned()], &nh);
        assert_eq!(
            row["needsHuman"],
            json!({"raised": true, "reasons": [
                {"signal": "lens-empty", "detail": "1 of 4 lens(es) returned nothing"}
            ]})
        );
        assert_eq!(row["unreadRiskFiles"], json!(["src/widgets.ts"]));
    }

    #[test]
    fn the_cache_warm_up_has_its_own_cost_kind() {
        assert_eq!(kind_of("cache-warmup"), Some("warmup"));
        assert_eq!(kind_of("lens:2"), Some("lens"));
    }
}
