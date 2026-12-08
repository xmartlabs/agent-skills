//! `tribunal`: the review harness as a program. This version runs a review
//! from the context through the refutation panel to the report, and writes
//! both; it posts nothing.
//!
//!   tribunal review --pr <n> [--repo <owner/name>] [--head-sha <sha>]
//!     [--thread-before <iso>] [--full] [--no-split] [--since <sha>] [--lenses <n>] [--light-no-logic] [--lens-mode auto|plain|methodology] [--partition churn|cohesion] [--lens-samples <n>]
//!     [--scenario-questions <n>|--no-scenario-questions] [--question-model <id>] [--refuters|--no-refuters]
//!     [--block-min-worth <n>|--no-block-min-worth] [--block-pre-existing]
//!     [--context <text>] [--bot-comments] [--runtime-confirm] [--model <id>] [--preflight]
//!     [--max-panels <n>] [--prior-verify <n>] [--max-agents <n>] [--concurrency <n>]
//!     [--effort <level>] [--codex|--no-codex] [--gemini|--no-gemini] [--batch-panels|--no-batch-panels] [--max-output-tokens <n>] [--post|--no-post] [--out <file>]
//!
//!   tribunal panel --pr <n> --repo <owner/name> --head-sha <sha> --findings <file.json>
//!     [--thread-before <iso>] [--codex|--no-codex] [--gemini|--no-gemini]
//!     [--batch-panels|--no-batch-panels] [--model <id>] [--effort <level>] [--out <file>]
//!
//! `panel` runs only the refutation panel on the given findings, to measure
//! the refuters on labelled claims. It writes no metrics row.

use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::{json, Value};
use tribunal_agent::{Agent, ClaudeAgent, DispatchRequest, DispatchResult};
use tribunal_context::exec::Tools;
use tribunal_context::fetch_pr_context::default_tmpdir;
use tribunal_context::operator::OperatorEnv;
use tribunal_pipeline::context::{LensMode, RunArgs, Runtime};
use tribunal_pipeline::post::PostMode;
use tribunal_pipeline::questions::{DEFAULT_BLOCK_MIN_WORTH, MAX_QUESTION_SAMPLES};

/// Generator dispatches when `--scenario-questions` is not given: one, which
/// writes three passes and found as much as three dispatches.
const DEFAULT_QUESTION_SAMPLES: u32 = 1;
use tribunal_pipeline::run::{run_full, DispatchPolicy, FullOutcome, MAX_LENS_SAMPLES};

const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

fn usage() -> ExitCode {
    eprintln!("usage: tribunal --version");
    eprintln!("usage: tribunal cost [--repo <owner/name>] [--since <iso date>] [--json]");
    eprintln!("usage: tribunal metrics [--repo <owner/name>] [--since <iso date>] [--json]");
    eprintln!(
        "usage: tribunal audit [--repo <owner/name>] [--since <iso date>] [--limit <n>] [--candidates] [--json]"
    );
    eprintln!("usage: tribunal corpus collect --repo <owner/name> --checkout <dir> --out <dir> [--source <name>[,<name>...]] [--reviewer <login>] [--marker <text>] [--since <iso date>] [--max-comments <n>] [--json]");
    eprintln!("usage: tribunal corpus read --in <dir> --checkout <dir> --max-usd <n> [--model <id>] [--effort <level>] [--concurrency <n>] [--json]");
    eprintln!("usage: tribunal compare --a <file.json> --b <file.json> [--resamples <n>] [--seed <n>] [--json]");
    eprintln!("usage: tribunal lost-runs [--recent <days>]");
    eprintln!("usage: tribunal harness-version [--short|--manifest]");
    eprintln!("usage: tribunal load-profile [--repo <owner/name>] [--pr <n> | --ref <branch> | --profile <path>] [--rules <path>] [--save <file>] [--save-rules <file>]");
    eprintln!("usage: tribunal assemble-methodology --kind <reviewer> --out <file> [--rules <path> [--rules-sha256 <hex>]]");
    eprintln!("usage: tribunal override --ts <row ts> --title <finding title prefix> (--direction reinstated|rejected|withdrawn | --severity nit|important) --reason <how it was checked> [--by <login>] [--verified-at <sha>] [--dry-run]");
    eprintln!("usage: tribunal selfcheck [--apply] [--no-battery] [--model <id>] [--effort <level>] [--out <file>]");
    eprintln!("usage: tribunal review-plain --pr <n> --repo <owner/name> [--head-sha <sha>] [--thread-before <iso>] [--model <id>] [--effort <level>] [--concurrency <n>] [--node-modules <dir>] [--out <file>]");
    eprintln!("usage: tribunal post --from <run.json> [--verdict approve|request-changes|comment] [--delta|--edit-existing] [--over-own-review] [--over-standing-review] [--model <id>] [--effort <level>]");
    eprintln!("usage: tribunal review --pr <n> [--repo <owner/name>] [--profile <path> [--rules <path>]] [--head-sha <sha>] [--thread-before <iso>] [--full] [--no-split] [--since <sha>] [--lenses <n>] [--light-no-logic] [--lens-mode auto|plain|methodology] [--partition churn|cohesion] [--lens-samples <n>] [--scenario-questions <n>|--no-scenario-questions] [--question-model <id>] [--refuters|--no-refuters] [--block-min-worth <n>|--no-block-min-worth] [--block-pre-existing] [--context <text>] [--bot-comments] [--runtime-confirm] [--model <id>] [--preflight] [--max-panels <n>] [--prior-verify <n>] [--max-agents <n>] [--concurrency <n>] [--effort <level>] [--codex|--no-codex] [--gemini|--no-gemini] [--batch-panels|--no-batch-panels] [--max-output-tokens <n>] [--post|--no-post] [--out <file>]");
    eprintln!("usage: tribunal panel --pr <n> --repo <owner/name> --head-sha <sha> --findings <file.json> [--thread-before <iso>] [--codex|--no-codex] [--gemini|--no-gemini] [--batch-panels|--no-batch-panels] [--model <id>] [--effort <level>] [--out <file>]");
    ExitCode::from(2)
}

/// `tribunal panel`'s arguments: the review's own, the findings read and
/// checked, and where the result goes.
struct PanelCli {
    args: RunArgs,
    policy: DispatchPolicy,
    findings: Vec<Value>,
    out: Option<String>,
}

/// `Err((message, usage))`: `usage` is true for a malformed command line,
/// false for a findings file that cannot be read or is not findings.
fn parse_panel(argv: &[String]) -> Result<PanelCli, (String, bool)> {
    let mut args = RunArgs {
        review_model: DEFAULT_MODEL.to_owned(),
        panel_only: true,
        ..RunArgs::default()
    };
    let mut policy = DispatchPolicy::default();
    let mut out = None;
    let mut findings_path = String::new();
    let mut it = argv.iter();
    let usage_err = |e: String| (e, true);
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .filter(|v| !v.starts_with("--"))
                .cloned()
                .ok_or_else(|| usage_err(format!("{a} needs a value")))
        };
        match a.as_str() {
            "--pr" => args.pr = value()?,
            "--repo" => args.repo = value()?,
            "--head-sha" => args.head_sha = value()?,
            "--findings" => findings_path = value()?,
            "--thread-before" => args.thread_before = value()?,
            "--model" => args.review_model = value()?,
            "--effort" => {
                policy.effort = Some(value()?);
                policy.effort_source = Some("flag".into());
            }
            "--out" => out = Some(value()?),
            "--codex" => args.codex = Some(true),
            "--no-codex" => args.codex = Some(false),
            "--gemini" => args.gemini = Some(true),
            "--no-gemini" => args.gemini = Some(false),
            "--batch-panels" => args.batch_panels = Some(true),
            "--no-batch-panels" => args.batch_panels = Some(false),
            other => return Err(usage_err(format!("unknown argument {other}"))),
        }
    }
    if args.pr.is_empty() || !args.pr.bytes().all(|b| b.is_ascii_digit()) {
        return Err(usage_err("--pr <n> is required".into()));
    }
    for (flag, v) in [
        ("--repo <owner/name>", &args.repo),
        ("--head-sha <sha>", &args.head_sha),
        ("--findings <file.json>", &findings_path),
    ] {
        if v.is_empty() {
            return Err(usage_err(format!("{flag} is required")));
        }
    }
    if !args.thread_before.is_empty() && !is_utc_instant(&args.thread_before) {
        return Err(usage_err(format!(
            "--thread-before must be an ISO 8601 UTC instant, got {:?}",
            args.thread_before
        )));
    }
    let text = std::fs::read_to_string(&findings_path).map_err(|e| {
        (
            format!("cannot read --findings {findings_path}: {e}"),
            false,
        )
    })?;
    let findings = tribunal_pipeline::panel_only::parse_findings(&text)
        .map_err(|e| (format!("{findings_path}: {e}"), false))?;
    if policy.effort.is_none() {
        policy.effort = operator_effort();
        policy.effort_source = policy.effort.as_ref().map(|_| "operator-settings".into());
    }
    Ok(PanelCli {
        args,
        policy,
        findings,
        out,
    })
}

/// `tribunal panel`: the refutation panel alone over the given findings at a
/// pinned commit. Prints one JSON object; writes no metrics row.
async fn panel_main(argv: &[String]) -> ExitCode {
    use tribunal_pipeline::panel_only::{panel_only, report};
    let cli = match parse_panel(argv) {
        Ok(c) => c,
        Err((e, show_usage)) => {
            eprintln!("tribunal: {e}");
            return if show_usage {
                usage()
            } else {
                ExitCode::FAILURE
            };
        }
    };
    let rt = runtime();
    let agent = Progress {
        inner: match claude_agent() {
            Ok(a) => a,
            Err(code) => return code,
        },
        started: std::time::Instant::now(),
    };
    let mut logs = Vec::new();
    let run = panel_only(&agent, &rt, &cli.args, &cli.policy, cli.findings, &mut logs).await;
    for l in &logs {
        eprintln!("{l}");
    }
    let run = match run {
        Ok(r) => r,
        Err(e) => {
            eprintln!("tribunal: {e}");
            return ExitCode::FAILURE;
        }
    };
    let out = report(&run, &cli.args, &logs);
    let t = &out["summary"];
    eprintln!(
        "tribunal panel: {} given, {} paneled, {} killed, {} unverified. No metrics row written, nothing posted.",
        t["given"], t["paneled"], t["killed"], t["unverified"]
    );
    let text = format!("{}\n", serde_json::to_string_pretty(&out).expect("JSON"));
    match cli.out {
        Some(path) => {
            if let Err(e) = std::fs::write(&path, text) {
                eprintln!("tribunal: cannot write {path}: {e}");
                return ExitCode::FAILURE;
            }
            eprintln!("wrote {path}");
        }
        None => print!("{text}"),
    }
    ExitCode::SUCCESS
}

struct Cli {
    args: RunArgs,
    policy: DispatchPolicy,
    out: Option<String>,
}

fn parse(argv: &[String]) -> Result<Cli, String> {
    let mut args = RunArgs {
        review_model: DEFAULT_MODEL.to_owned(),
        ..RunArgs::default()
    };
    let mut policy = DispatchPolicy::default();
    let mut out = None;
    let mut refuters = None;
    let mut block_min_worth = Some(DEFAULT_BLOCK_MIN_WORTH);
    let mut questions: Option<u32> = None;
    let mut it = argv.iter();
    let value = |it: &mut std::slice::Iter<String>, flag: &str| {
        it.next()
            .filter(|v| !v.starts_with("--"))
            .cloned()
            .ok_or_else(|| format!("{flag} needs a value"))
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--pr" => args.pr = value(&mut it, a)?,
            "--repo" => args.repo = value(&mut it, a)?,
            "--profile" => args.profile = value(&mut it, a)?,
            "--rules" => args.rules = value(&mut it, a)?,
            "--head-sha" => args.head_sha = value(&mut it, a)?,
            "--thread-before" => args.thread_before = value(&mut it, a)?,
            "--since" => args.since = value(&mut it, a)?,
            "--lenses" => {
                let n: f64 = value(&mut it, a)?
                    .parse()
                    .map_err(|_| "--lenses takes a number")?;
                args.lenses = Some(json!(n));
            }
            "--light-no-logic" => args.light_no_logic = true,
            "--lens-mode" => match value(&mut it, a)?.as_str() {
                "auto" => args.lens_mode = LensMode::Auto,
                "plain" => args.lens_mode = LensMode::Plain,
                "methodology" => args.lens_mode = LensMode::Methodology,
                other => {
                    return Err(format!(
                        "--lens-mode takes auto, plain or methodology, got {other}"
                    ))
                }
            },
            "--partition" => {
                let mode = value(&mut it, a)?;
                if !matches!(mode.as_str(), "churn" | "cohesion") {
                    return Err("--partition takes churn or cohesion".into());
                }
                args.partition_mode = Some(mode);
            }
            "--lens-samples" => {
                let n: u32 = value(&mut it, a)?
                    .parse()
                    .map_err(|_| "--lens-samples takes a whole number from 1 to 4")?;
                if !(1..=MAX_LENS_SAMPLES).contains(&n) {
                    return Err("--lens-samples takes a whole number from 1 to 4".into());
                }
                args.lens_samples = Some(n);
            }
            "--scenario-questions" => {
                let n: u32 = value(&mut it, a)?
                    .parse()
                    .map_err(|_| "--scenario-questions takes a whole number from 0 to 4")?;
                if n > MAX_QUESTION_SAMPLES {
                    return Err("--scenario-questions takes a whole number from 0 to 4".into());
                }
                questions = Some(n);
            }
            "--no-scenario-questions" => questions = Some(0),
            "--question-model" => args.question_model = Some(value(&mut it, a)?),
            "--refuters" => refuters = Some(true),
            "--no-refuters" => refuters = Some(false),
            "--block-min-worth" => {
                let n: u64 = value(&mut it, a)?
                    .parse()
                    .map_err(|_| "--block-min-worth takes a whole number from 1 to 5")?;
                if !(1..=5).contains(&n) {
                    return Err("--block-min-worth takes a whole number from 1 to 5".into());
                }
                block_min_worth = Some(n);
            }
            "--no-block-min-worth" => block_min_worth = None,
            "--block-pre-existing" => args.block_pre_existing = true,
            "--context" => args.context = Some(value(&mut it, a)?),
            "--model" => args.review_model = value(&mut it, a)?,
            "--concurrency" => {
                policy.concurrency = value(&mut it, a)?
                    .parse()
                    .map_err(|_| "--concurrency takes a number")?;
            }
            "--max-panels" | "--max-agents" => {
                let n: f64 = value(&mut it, a)?
                    .parse()
                    .map_err(|_| format!("{a} takes a number"))?;
                if n.is_finite() && n > 0.0 {
                    if a == "--max-panels" {
                        policy.max_panels = n.floor();
                    } else {
                        policy.max_agents = n.floor();
                    }
                }
            }
            "--prior-verify" => {
                let n: usize = value(&mut it, a)?
                    .parse()
                    .map_err(|_| "--prior-verify takes a whole number")?;
                if n == 0 {
                    return Err("--prior-verify takes a whole number of at least 1".into());
                }
                policy.prior_verify = n;
            }
            "--post" => args.post = true,
            "--no-post" => args.post = false,
            "--codex" => args.codex = Some(true),
            "--no-codex" => args.codex = Some(false),
            "--gemini" => args.gemini = Some(true),
            "--no-gemini" => args.gemini = Some(false),
            "--batch-panels" => args.batch_panels = Some(true),
            "--no-batch-panels" => args.batch_panels = Some(false),
            "--max-output-tokens" => {
                let n: f64 = value(&mut it, a)?
                    .parse()
                    .map_err(|_| "--max-output-tokens takes a number")?;
                if n.is_finite() && n > 0.0 {
                    policy.output_ceiling = n.floor();
                }
            }
            "--effort" => {
                policy.effort = Some(value(&mut it, a)?);
                policy.effort_source = Some("flag".into());
            }
            "--out" => out = Some(value(&mut it, a)?),
            "--full" => args.full = true,
            "--no-split" => args.no_split = true,
            "--bot-comments" => args.bot_comments = true,
            "--runtime-confirm" => args.runtime_confirm = true,
            "--preflight" => args.preflight = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if args.pr.is_empty() || !args.pr.bytes().all(|b| b.is_ascii_digit()) {
        return Err("--pr <n> is required".into());
    }
    if !args.thread_before.is_empty() && !is_utc_instant(&args.thread_before) {
        return Err(format!(
            "--thread-before must be an ISO 8601 UTC instant, got {:?}",
            args.thread_before
        ));
    }
    // The refutation panel is off unless asked for: it killed about 3% of what
    // it saw for about a quarter of a run. Asking for an external head, or for
    // runtime cases (evidence only a refuter reads), asks for the panel.
    // Scenario questions are on unless turned off: on labelled BE pull
    // requests they found most of what the lenses alone missed.
    args.block_min_worth = block_min_worth;
    args.scenario_questions = match questions.unwrap_or(DEFAULT_QUESTION_SAMPLES) {
        0 => None,
        n => Some(n),
    };
    args.no_refuters = !refuters
        .unwrap_or(args.codex == Some(true) || args.gemini == Some(true) || args.runtime_confirm);
    args.no_refuters_by_flag = refuters == Some(false);
    if policy.effort.is_none() {
        policy.effort = operator_effort();
        policy.effort_source = policy.effort.as_ref().map(|_| "operator-settings".into());
    }
    Ok(Cli { args, policy, out })
}

/// `/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$/`.
fn is_utc_instant(s: &str) -> bool {
    let b = s.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    if b.len() < 20
        || !digits(0..4)
        || b[4] != b'-'
        || !digits(5..7)
        || b[7] != b'-'
        || !digits(8..10)
        || b[10] != b'T'
        || !digits(11..13)
        || b[13] != b':'
        || !digits(14..16)
        || b[16] != b':'
        || !digits(17..19)
    {
        return false;
    }
    match &b[19..] {
        [b'Z'] => true,
        [b'.', rest @ .., b'Z'] => !rest.is_empty() && rest.iter().all(u8::is_ascii_digit),
        _ => false,
    }
}

/// The effort a Workflow subagent inherits: the operator's `effortLevel` in
/// `~/.claude/settings.json`, which an isolated child does not read itself.
fn operator_effort() -> Option<String> {
    let home = tribunal_context::proc::home_dir()?;
    let text = std::fs::read_to_string(PathBuf::from(home).join(".claude/settings.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.get("effortLevel")?.as_str().map(str::to_owned)
}

fn plugin_root() -> PathBuf {
    let root = std::env::var_os("TRIBUNAL_PLUGIN_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."));
    // The plugin's paths are joined and normalized on `/` only, so a Windows
    // root written with `\` and `..` would collapse wrongly; Windows takes `/`.
    if cfg!(windows) {
        PathBuf::from(root.to_string_lossy().replace('\\', "/"))
    } else {
        root
    }
}

/// The agent every subcommand dispatches with. When the `claude` it would
/// start cannot run, the reason is printed and the command ends here.
fn claude_agent() -> Result<ClaudeAgent, ExitCode> {
    let mut agent = ClaudeAgent::from_env(|k| std::env::var(k).ok());
    agent.resolve_launcher().map_err(|e| {
        eprintln!("tribunal: {e}");
        ExitCode::FAILURE
    })?;
    Ok(agent)
}

/// Prints one line to stderr when each dispatch starts and one when it ends,
/// so a run can be followed while it is in flight.
struct Progress<A> {
    inner: A,
    started: std::time::Instant,
}

impl<A> Progress<A> {
    fn stamp(&self) -> String {
        let s = self.started.elapsed().as_secs();
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

impl<A: Agent> Agent for Progress<A> {
    async fn run(&self, req: &DispatchRequest) -> DispatchResult {
        eprintln!("[{}] ▶ {}", self.stamp(), req.label);
        let res = self.inner.run(req).await;
        let o = res.output.as_ref();
        let out: u64 = res.model_usage().values().map(|u| u.output_tokens).sum();
        eprintln!(
            "[{}] {} {} ({}s, {} turns, {} tool calls, {out} out, ${:.2})",
            self.stamp(),
            if res.text().is_some() || res.structured().is_some() {
                "✓"
            } else {
                "✗"
            },
            req.label,
            o.map_or(0, |o| o.duration_ms / 1000),
            o.map_or(0, |o| o.num_turns),
            res.tool_calls.len(),
            o.map_or(0.0, |o| o.total_cost_usd),
        );
        res
    }
}

fn dispatch_row(label: &str, d: &tribunal_agent::DispatchResult) -> Value {
    let o = d.output.as_ref();
    json!({
        "label": label,
        "exit": format!("{:?}", d.exit),
        "answered": d.structured().is_some() || d.text().is_some(),
        "turns": o.map(|o| o.num_turns),
        "durationMs": o.map(|o| o.duration_ms),
        "costUsd": o.map(|o| o.total_cost_usd),
        "modelUsage": serde_json::to_value(d.model_usage()).unwrap_or(Value::Null),
        "toolCalls": d.tool_calls.len(),
        "tools": d.tool_calls.iter().fold(serde_json::Map::new(), |mut m, t| {
            let n = m.get(t).and_then(Value::as_u64).unwrap_or(0);
            m.insert(t.clone(), json!(n + 1));
            m
        }),
        "transcript": d.transcript,
        "stderrTail": d.stderr_tail,
    })
}

fn report(outcome: &FullOutcome, logs: &[String]) -> Value {
    match outcome {
        FullOutcome::Skipped { reason } => json!({"skipped": true, "reason": reason, "logs": logs}),
        FullOutcome::Preflight { summary } => {
            json!({"preflight": true, "summary": summary, "logs": logs})
        }
        FullOutcome::Reviewed {
            review: r,
            verify: v,
            synthesis: s,
            persisted,
            post,
        } => {
            let mut dispatches: Vec<Value> = r
                .dispatches
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    let label = r
                        .labels
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| "bot-vetting".into());
                    dispatch_row(&label, d)
                })
                .collect();
            dispatches.extend(v.dispatches.iter().map(|(l, d)| dispatch_row(l, d)));
            dispatches.extend(s.dispatches.iter().map(|(l, d)| dispatch_row(l, d)));
            let cost: f64 = dispatches
                .iter()
                .filter_map(|d| d["costUsd"].as_f64())
                .sum();
            let mut report = json!({
                "repo": r.prepared.repo,
                "lensAgent": r.lens_agent,
                "headPin": r.context.head_pin,
                "lensCount": r.context.plan.lens_count,
                "lensPlan": r.context.plan.to_value()["lensPlan"],
                "dispatches": dispatches,
                "costUsd": cost,
                "lensFindings": r.candidates.lens_findings.len(),
                "candidates": r.candidates.all_candidates,
                "droppedPrePanel": r.candidates.dropped_pre_panel,
                "lensNotReached": r.candidates.lens_not_reached,
                "evidence": {
                    "ran": r.evidence.ran, "located": r.evidence.located,
                    "notFound": r.evidence.not_found, "lineCorrected": r.evidence.line_corrected,
                },
                "dedupedPrePanel": v.dedup.deduped_pre_panel,
                "groundedTypecheck": v.typecheck.as_ref().map(|t| &t.text),
                "groundedConfirmed": v.gate.confirmed,
                "groundedRefuted": v.gate.refuted,
                "panelSkippedForBudget": v.panel.panel_skipped_for_budget,
                "cleanSweep": v.panel.clean_sweep,
                "criticOutput": v.panel.critic_output,
                "costBreakerFired": v.panel.cost_breaker_fired,
                "voteQuoteCheck": v.panel.vote_quote_check,
                "voteDir": v.vote_dir,
                "results": v.verdicts.results,
                "surviving": s.surviving,
                "priorReExamined": s.prior_re_examined,
                "verifiedAnchors": s.verified_anchors,
                "refEvidence": s.ref_evidence,
                "verdict": s.verdict.guess,
                "reportVerdictCorrected": s.report.corrected,
                "report": s.report.report,
                "metrics": persisted.as_ref().map(|p| &p.metrics),
                "metricsRowVerified": persisted.as_ref().map(|p| p.verified),
                "metricsRowDetail": persisted.as_ref().and_then(|p| p.detail.as_ref()),
                "post": post.as_ref().map(|p| match p {
                    tribunal_pipeline::post::PostOutcome::Posted { url, verdict } => json!({"posted": true, "url": url, "verdict": verdict}),
                    tribunal_pipeline::post::PostOutcome::Held(why) => json!({"posted": false, "reason": why}),
                }),
                "logs": logs,
            });
            // `tribunal post` runs later and needs it; absent without a token.
            if !r.prepared.cross_repo_note.is_empty() {
                report["crossRepoNote"] = json!(r.prepared.cross_repo_note);
            }
            report["needsHuman"] = s.needs_human.to_value();
            report
        }
    }
}

struct PostCli {
    from: String,
    choice: tribunal_pipeline::post::PostChoice,
    model: String,
    effort: Option<String>,
}

fn parse_post(argv: &[String]) -> Result<PostCli, String> {
    let mut cli = PostCli {
        from: String::new(),
        choice: tribunal_pipeline::post::PostChoice::default(),
        model: DEFAULT_MODEL.to_owned(),
        effort: None,
    };
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .filter(|v| !v.starts_with("--"))
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--from" => cli.from = value()?,
            "--model" => cli.model = value()?,
            "--effort" => cli.effort = Some(value()?),
            "--verdict" => {
                let v = value()?;
                cli.choice.verdict = Some(
                    tribunal_pipeline::post::verdict_from_flag(&v).ok_or_else(|| {
                        format!("--verdict is approve, request-changes or comment, not {v}")
                    })?,
                );
            }
            "--over-own-review" => cli.choice.over_own_review = true,
            "--over-standing-review" => cli.choice.over_standing_review = true,
            "--delta" | "--edit-existing" => {
                if cli.choice.mode != PostMode::Full {
                    return Err("--delta and --edit-existing exclude each other".into());
                }
                cli.choice.mode = if a.as_str() == "--delta" {
                    PostMode::Delta
                } else {
                    PostMode::Edit
                };
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if cli.from.is_empty() {
        return Err("--from <run.json> is required".into());
    }
    match (cli.choice.mode, cli.choice.verdict) {
        (PostMode::Edit, Some(_)) => {
            return Err("--edit-existing keeps the review's state; drop --verdict".into())
        }
        (PostMode::Delta, Some(v)) if v != "COMMENT" => {
            return Err("--delta posts a comment; --verdict can only be comment".into())
        }
        _ => {}
    }
    if cli.effort.is_none() {
        cli.effort = operator_effort();
    }
    Ok(cli)
}

fn runtime() -> Runtime {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = tribunal_context::proc::home_dir().unwrap_or_default();
    Runtime {
        data_dir: tribunal_context::inflight::data_dir(
            std::env::var("TRIBUNAL_DATA_DIR").ok().as_deref(),
            &home,
        ),
        plugin_root: plugin_root(),
        tmpdir: default_tmpdir(),
        tools: Tools {
            conventions: CONVENTIONS_TOKEN.get().cloned().flatten(),
            ..Tools::default()
        },
        operator: OperatorEnv {
            review_harness_config: std::env::var("REVIEW_HARNESS_CONFIG").ok(),
            home,
            cwd,
        },
    }
}

/// Posts a plain run's report as a review of its head commit, with
/// `verdict` (`REQUEST_CHANGES`, `COMMENT` or `APPROVE`). Returns what
/// `post-review` printed.
async fn post_plain_run(
    rt: &Runtime,
    run: &serde_json::Value,
    verdict: &str,
) -> Result<String, String> {
    let (Some(report), Some(head), Some(pr), Some(repo)) = (
        run["report"].as_str(),
        run["headSha"].as_str(),
        run["pr"].as_str(),
        run["repo"].as_str(),
    ) else {
        return Err("the run has no report, headSha, pr or repo: not a finished review".into());
    };
    if run["failedParts"].as_array().is_some_and(|f| !f.is_empty()) {
        return Err("the run has failed parts, so its report is incomplete; review again".into());
    }
    let dir = rt.tmpdir.trim_end_matches('/');
    let md = format!("{dir}/tribunal-plain-report-{pr}.md");
    let footer_file = format!("{dir}/tribunal-plain-footer-{pr}.md");
    std::fs::write(&md, report).map_err(|e| format!("cannot write {md}: {e}"))?;
    std::fs::write(&footer_file, tribunal_pipeline::plain_report::footer(run))
        .map_err(|e| format!("cannot write {footer_file}: {e}"))?;
    let post_argv: Vec<String> = [
        "--pr",
        pr,
        "--repo",
        repo,
        "--report-file",
        &md,
        "--footer-file",
        &footer_file,
        "--commit",
        head,
        tribunal_pipeline::plain_report::post_flag(verdict),
    ]
    .map(str::to_owned)
    .to_vec();
    let env = tribunal_context::post_review::PostEnv {
        cwd: rt.operator.cwd.clone(),
        tmp_dir: PathBuf::from(&rt.tmpdir),
    };
    let out = tribunal_context::post_review::run(&post_argv, &rt.tools, &env).await;
    if out.code != 0 {
        return Err(format!("posting failed: {}", out.stderr.trim()));
    }
    Ok(out.stdout.trim().to_owned())
}

/// `tribunal post`: posts a finished run's report, as `review --post` would
/// have. `--verdict` replaces the run's own.
async fn post_main(argv: &[String]) -> ExitCode {
    const USAGE: &str =
        "usage: tribunal post --from <run.json> [--verdict request-changes|comment|approve]";
    let mut from = None;
    let mut verdict: Option<&'static str> = None;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--from" | "--verdict" | "--model" | "--effort" => {
                let Some(v) = it.next() else {
                    eprintln!("tribunal: {a} needs a value\n{USAGE}");
                    return ExitCode::FAILURE;
                };
                match a.as_str() {
                    "--from" => from = Some(v.clone()),
                    "--verdict" => match tribunal_pipeline::plain_report::verdict_from_flag(v) {
                        Some(x) => verdict = Some(x),
                        None => {
                            eprintln!("tribunal: --verdict is request-changes, comment or approve, not {v}");
                            return ExitCode::FAILURE;
                        }
                    },
                    _ => eprintln!("tribunal: {a} is not used to post; ignored"),
                }
            }
            "--over-standing-review" | "--over-own-review" => {
                eprintln!(
                    "tribunal: {a} is not needed: a review is posted over earlier ones; ignored"
                );
            }
            other => {
                eprintln!("tribunal: unknown argument {other}\n{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }
    let Some(from) = from else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let run: serde_json::Value = match std::fs::read_to_string(&from)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        Err(e) => {
            eprintln!("tribunal: cannot read {from}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let rt = runtime();
    let verdict = verdict.unwrap_or_else(|| {
        if run["verdict"] == tribunal_pipeline::plain_report::REQUEST_CHANGES {
            tribunal_pipeline::plain_report::REQUEST_CHANGES
        } else {
            tribunal_pipeline::plain_report::COMMENT
        }
    });
    match post_plain_run(&rt, &run, verdict).await {
        Ok(url) => {
            println!("Posted {verdict}: {url}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("NOT POSTED: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The retired `post` of the lens pipeline, kept until its code goes.
#[allow(dead_code)]
async fn post_lens_main(argv: &[String]) -> ExitCode {
    let cli = match parse_post(argv) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tribunal: {e}");
            return usage();
        }
    };
    let run: serde_json::Value = match std::fs::read_to_string(&cli.from)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        Err(e) => {
            eprintln!("tribunal: cannot read {}: {e}", cli.from);
            return ExitCode::FAILURE;
        }
    };
    let rt = runtime();
    let agent = Progress {
        inner: match claude_agent() {
            Ok(a) => a,
            Err(code) => return code,
        },
        started: std::time::Instant::now(),
    };
    let mut logs = Vec::new();
    let outcome = tribunal_pipeline::post::post_saved_run(
        &agent,
        &rt,
        &run,
        cli.choice,
        &cli.model,
        cli.effort.as_ref(),
        &mut logs,
    )
    .await;
    for l in &logs {
        eprintln!("{l}");
    }
    match outcome {
        tribunal_pipeline::post::PostOutcome::Posted { url, verdict } => {
            println!("Posted {verdict}: {url}");
            ExitCode::SUCCESS
        }
        tribunal_pipeline::post::PostOutcome::Held(why) => {
            eprintln!("NOT POSTED: {why}");
            ExitCode::FAILURE
        }
    }
}

/// `tribunal selfcheck`: audits the last run, diagnoses and verifies each
/// violation, and proposes a patch. Prints the result as one JSON object.
async fn selfcheck_main(argv: &[String]) -> ExitCode {
    let mut args = tribunal_pipeline::selfcheck::SelfcheckArgs {
        model: DEFAULT_MODEL.to_owned(),
        ..Default::default()
    };
    let mut out = None;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .filter(|v| !v.starts_with("--"))
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        let parsed = match a.as_str() {
            "--apply" => {
                args.apply = true;
                Ok(())
            }
            "--no-battery" => {
                args.no_battery = true;
                Ok(())
            }
            "--model" => value().map(|v| args.model = v),
            "--effort" => value().map(|v| args.effort = Some(v)),
            "--out" => value().map(|v| out = Some(v)),
            other => Err(format!("unknown argument {other}")),
        };
        if let Err(e) = parsed {
            eprintln!("tribunal: {e}");
            return usage();
        }
    }
    if args.effort.is_none() {
        args.effort = operator_effort();
    }
    let rt = runtime();
    let agent = Progress {
        inner: match claude_agent() {
            Ok(a) => a,
            Err(code) => return code,
        },
        started: std::time::Instant::now(),
    };
    let mut logs = Vec::new();
    let result = tribunal_pipeline::selfcheck::selfcheck(&agent, &rt, &args, &mut logs).await;
    for l in &logs {
        eprintln!("{l}");
    }
    let text = format!("{result}\n");
    match out {
        Some(path) => {
            if let Err(e) = std::fs::write(&path, text) {
                eprintln!("tribunal: cannot write {path}: {e}");
                return ExitCode::FAILURE;
            }
        }
        None => print!("{text}"),
    }
    ExitCode::SUCCESS
}

/// `tribunal cost`: where the money of past reviews went, from the rows in
/// `metrics.jsonl`. Reads only; dispatches nothing.
fn cost_main(argv: &[String]) -> ExitCode {
    let mut filter = tribunal_pipeline::cost_report::CostFilter::default();
    let mut as_json = false;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .filter(|v| !v.starts_with("--"))
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        let parsed = match a.as_str() {
            "--repo" => value().map(|v| filter.repo = Some(v)),
            "--since" => value().map(|v| filter.since = Some(v)),
            "--json" => {
                as_json = true;
                Ok(())
            }
            other => Err(format!("unknown argument {other}")),
        };
        if let Err(e) = parsed {
            eprintln!("tribunal: {e}");
            return usage();
        }
    }
    let path = runtime().data_dir.join("metrics.jsonl");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("tribunal: cannot read {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let rows: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let report = tribunal_pipeline::cost_report::cost_report(&rows, &filter);
    if as_json {
        println!("{report}");
    } else {
        print!("{}", tribunal_pipeline::cost_report::render(&report));
    }
    ExitCode::SUCCESS
}

/// The flags `metrics` and `audit` share, plus `--limit` when `limit` is given.
fn parse_ledger_flags(
    argv: &[String],
    mut limit: Option<&mut usize>,
) -> Result<(tribunal_context::metrics_report::RowFilter, bool), String> {
    let mut filter = tribunal_context::metrics_report::RowFilter::default();
    let mut as_json = false;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .filter(|v| !v.starts_with("--"))
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--repo" => filter.repo = Some(value()?),
            "--since" => filter.since = Some(value()?),
            "--json" => as_json = true,
            "--limit" if limit.is_some() => {
                let n: usize = value()?
                    .parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("--limit takes a whole number of 1 or more")?;
                if let Some(l) = limit.as_deref_mut() {
                    *l = n;
                }
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok((filter, as_json))
}

/// The rows of `metrics.jsonl` and how many lines did not parse.
fn read_ledger() -> Result<(Vec<Value>, usize), ExitCode> {
    let path = runtime().data_dir.join("metrics.jsonl");
    match std::fs::read_to_string(&path) {
        Ok(t) => Ok(tribunal_context::metrics_report::parse_ledger(&t)),
        Err(e) => {
            eprintln!("tribunal: cannot read {}: {e}", path.display());
            Err(ExitCode::FAILURE)
        }
    }
}

/// `tribunal metrics`: the refutation panel's scorecard from `metrics.jsonl`.
/// Reads only; dispatches nothing.
fn metrics_main(argv: &[String]) -> ExitCode {
    let (filter, as_json) = match parse_ledger_flags(argv, None) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("tribunal: {e}");
            return usage();
        }
    };
    let (rows, unreadable) = match read_ledger() {
        Ok(r) => r,
        Err(code) => return code,
    };
    use tribunal_context::metrics_report::{metrics_report, render};
    let report = metrics_report(&rows, unreadable, &filter);
    if as_json {
        println!("{report}");
    } else {
        print!("{}", render(&report));
    }
    ExitCode::SUCCESS
}

/// `tribunal compare`: whether arm B of an A/B run did better than arm A, or
/// the difference is inside the run-to-run noise. Reads two observation
/// files and writes nothing.
fn compare_main(argv: &[String]) -> ExitCode {
    use tribunal_context::compare::{compare, render, CompareArgs};
    let (mut a, mut b, mut as_json) = (None, None, false);
    let mut args = CompareArgs::default();
    let mut it = argv.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--a" => a = it.next().cloned(),
            "--b" => b = it.next().cloned(),
            "--resamples" => match it.next().and_then(|v| v.parse().ok()) {
                Some(n) => args.resamples = n,
                None => {
                    eprintln!("tribunal: --resamples takes a whole number");
                    return usage();
                }
            },
            "--seed" => match it.next().and_then(|v| v.parse().ok()) {
                Some(n) => args.seed = n,
                None => {
                    eprintln!("tribunal: --seed takes a whole number");
                    return usage();
                }
            },
            "--json" => as_json = true,
            other => {
                eprintln!("tribunal: unknown argument {other}");
                return usage();
            }
        }
    }
    let (Some(a), Some(b)) = (a, b) else {
        eprintln!("tribunal: compare needs --a and --b");
        return usage();
    };
    let read = |path: &str| -> Result<Value, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        serde_json::from_str(&text).map_err(|e| format!("{path}: not JSON ({e})"))
    };
    let report = read(&a).and_then(|va| read(&b).and_then(|vb| compare(&va, &vb, &args)));
    match report {
        Ok(report) if as_json => println!("{report}"),
        Ok(report) => print!("{}", render(&report)),
        Err(e) => {
            eprintln!("tribunal: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// `tribunal audit`: what happened to posted findings after the review, from
/// `metrics.jsonl` and `gh`. Reads only; posts and writes nothing.
async fn audit_main(argv: &[String]) -> ExitCode {
    use tribunal_context::outcome_audit::{audit, render, AuditArgs, DEFAULT_LIMIT};
    let mut limit = DEFAULT_LIMIT;
    let candidates = argv.iter().any(|a| a == "--candidates");
    let rest: Vec<String> = argv
        .iter()
        .filter(|a| *a != "--candidates")
        .cloned()
        .collect();
    let (filter, as_json) = match parse_ledger_flags(&rest, Some(&mut limit)) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("tribunal: {e}");
            return usage();
        }
    };
    let (rows, unreadable) = match read_ledger() {
        Ok(r) => r,
        Err(code) => return code,
    };
    let rt = runtime();
    let report = audit(
        &rt.tools,
        &rows,
        unreadable,
        &AuditArgs {
            filter,
            limit,
            candidates,
        },
    )
    .await;
    if as_json {
        println!("{report}");
    } else {
        print!("{}", render(&report));
    }
    ExitCode::SUCCESS
}

/// `tribunal corpus collect|read`: candidate corpus entries from addressed
/// review comments, and an agent's proposal for each (docs/corpus/README.md).
async fn corpus_main(argv: &[String]) -> ExitCode {
    let result = match argv.first().map(String::as_str) {
        Some("collect") => corpus_collect(&argv[1..]).await,
        Some("read") => corpus_read(&argv[1..]).await,
        _ => Err("corpus needs collect or read".to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.starts_with("usage: ") => {
            eprintln!("tribunal: {}", &e["usage: ".len()..]);
            usage()
        }
        Err(e) => {
            eprintln!("tribunal: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Flags as `--name value`, plus `--json`. An unknown flag or a flag with no
/// value is a usage error.
fn corpus_flags(
    argv: &[String],
    known: &[&str],
) -> Result<(std::collections::HashMap<String, String>, bool), String> {
    let mut flags = std::collections::HashMap::new();
    let mut json = false;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        if a == "--json" {
            json = true;
            continue;
        }
        if !known.contains(&a.as_str()) {
            return Err(format!("usage: unknown argument {a}"));
        }
        let v = it
            .next()
            .ok_or_else(|| format!("usage: {a} needs a value"))?;
        flags.insert(a.trim_start_matches("--").to_owned(), v.clone());
    }
    Ok((flags, json))
}

fn need(flags: &std::collections::HashMap<String, String>, name: &str) -> Result<String, String> {
    flags
        .get(name)
        .cloned()
        .ok_or_else(|| format!("usage: --{name} is required"))
}

async fn corpus_collect(argv: &[String]) -> Result<(), String> {
    use tribunal_context::corpus::collect::{
        collect, summary_text, CollectArgs, AUTHOR_REBUTTAL, AUTHOR_REPLY, DEFAULT_MAX_COMMENTS,
        DEFAULT_SOURCES, LINE_CHANGED,
    };
    use tribunal_context::corpus::source::{names, source};
    let (f, as_json) = corpus_flags(
        argv,
        &[
            "--repo",
            "--checkout",
            "--out",
            "--source",
            "--reviewer",
            "--marker",
            "--since",
            "--max-comments",
        ],
    )?;
    let wanted: Vec<String> = match f.get("source") {
        Some(v) => v
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        None => DEFAULT_SOURCES.iter().map(|s| (*s).to_owned()).collect(),
    };
    let mut markers = Vec::new();
    let mut line_changed = false;
    let mut author_reply = false;
    let mut known_false = false;
    for name in &wanted {
        if name == AUTHOR_REBUTTAL {
            known_false = true;
            continue;
        }
        if name == LINE_CHANGED {
            line_changed = true;
            continue;
        }
        if name == AUTHOR_REPLY {
            author_reply = true;
            continue;
        }
        let known = || {
            let mut k = names();
            k.push(AUTHOR_REPLY);
            k.push(LINE_CHANGED);
            k.push(AUTHOR_REBUTTAL);
            k.join(", ")
        };
        markers.push(
            source(name).ok_or_else(|| format!("unknown --source {name}; known: {}", known()))?,
        );
    }
    if f.contains_key("reviewer") || f.contains_key("marker") {
        let first = markers.first_mut().ok_or_else(|| {
            "usage: --reviewer and --marker need a marker source in --source".to_owned()
        })?;
        *first = first
            .clone()
            .with_overrides(f.get("reviewer").cloned(), f.get("marker").cloned());
    }
    let max_comments = match f.get("max-comments") {
        Some(v) => v
            .parse()
            .map_err(|_| format!("usage: --max-comments must be a whole number, got {v}"))?,
        None => DEFAULT_MAX_COMMENTS,
    };
    let args = CollectArgs {
        repo: need(&f, "repo")?,
        checkout: PathBuf::from(need(&f, "checkout")?),
        out: PathBuf::from(need(&f, "out")?),
        markers,
        author_reply,
        line_changed,
        known_false,
        since: f.get("since").cloned(),
        max_comments,
    };
    let summary = collect(&runtime().tools, &args).await?;
    if as_json {
        println!("{summary}");
    } else {
        print!("{}", summary_text(&summary));
    }
    Ok(())
}

/// Today as `YYYY-MM-DD`, in UTC.
fn utc_date() -> String {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

async fn corpus_read(argv: &[String]) -> Result<(), String> {
    use tribunal_pipeline::corpus_read::{
        read, summary_text, ReadArgs, DEFAULT_CONCURRENCY, DEFAULT_EFFORT, DEFAULT_MODEL,
    };
    let (f, as_json) = corpus_flags(
        argv,
        &[
            "--in",
            "--checkout",
            "--max-usd",
            "--model",
            "--effort",
            "--concurrency",
        ],
    )?;
    let max_usd: f64 = need(&f, "max-usd")?
        .parse()
        .map_err(|_| "usage: --max-usd must be a number of dollars".to_owned())?;
    let concurrency = match f.get("concurrency") {
        Some(v) => v.parse::<usize>().ok().filter(|n| *n > 0).ok_or_else(|| {
            format!("usage: --concurrency must be a positive whole number, got {v}")
        })?,
        None => DEFAULT_CONCURRENCY,
    };
    let rt = runtime();
    let args = ReadArgs {
        input: PathBuf::from(need(&f, "in")?),
        checkout: PathBuf::from(need(&f, "checkout")?),
        max_usd,
        model: f
            .get("model")
            .cloned()
            .unwrap_or_else(|| DEFAULT_MODEL.to_owned()),
        effort: f
            .get("effort")
            .cloned()
            .unwrap_or_else(|| DEFAULT_EFFORT.to_owned()),
        concurrency,
        tmp: PathBuf::from(&rt.tmpdir),
        date: utc_date(),
    };
    let agent = claude_agent().map_err(|_| "cannot start the claude CLI".to_owned())?;
    let agent = Progress {
        inner: agent,
        started: std::time::Instant::now(),
    };
    let summary = read(&agent, &rt.tools, &args).await?;
    if as_json {
        println!("{summary}");
    } else {
        print!("{}", summary_text(&summary));
    }
    Ok(())
}

/// `tribunal lost-runs`: the runs that started and never wrote their metrics
/// row, from `inflight-runs.jsonl`. `--recent <days>` prints one warning line
/// when the persist step looks broken, and nothing otherwise.
fn lost_runs_main(argv: &[String]) -> ExitCode {
    let mut recent = None;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            // `Number(v) > 0 ? Number(v) : 7`, as the script read it.
            "--recent" => {
                let days = it
                    .next()
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .filter(|d| *d > 0.0);
                recent = Some(days.unwrap_or(7.0));
            }
            other => {
                eprintln!("tribunal: unknown argument {other}");
                return usage();
            }
        }
    }
    let path = runtime().data_dir.join("inflight-runs.jsonl");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if recent.is_none() {
                println!("no {}: nothing to check", path.display());
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("tribunal: cannot read {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let lines: Vec<&str> = text.split('\n').collect();
    let now_ms = tribunal_context::inflight::now_epoch() as f64 * 1000.0;
    use tribunal_context::lost_runs::{recent_warning, render};
    match recent {
        Some(days) => {
            if let Some(w) = recent_warning(&lines, now_ms, days) {
                println!("{w}");
            }
        }
        None => print!("{}", render(&lines, now_ms)),
    }
    ExitCode::SUCCESS
}

/// `tribunal harness-version`: the content hash of the plugin's behavioural
/// surface that every metrics row records.
fn harness_version_main(argv: &[String]) -> ExitCode {
    if let Some(other) = argv
        .iter()
        .find(|a| !matches!(a.as_str(), "--short" | "--manifest"))
    {
        eprintln!("tribunal: unknown argument {other}");
        return usage();
    }
    let args: Vec<&str> = argv.iter().map(String::as_str).collect();
    let root = plugin_root();
    match tribunal_context::harness_version::run(&args, &root.to_string_lossy()) {
        Ok(out) => {
            print!("{out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("tribunal: {e}");
            ExitCode::FAILURE
        }
    }
}

fn emit(out: tribunal_context::operator::CliOutput) -> ExitCode {
    print!("{}", out.stdout);
    eprint!("{}", out.stderr);
    ExitCode::from(u8::try_from(out.code).unwrap_or(1))
}

/// `tribunal load-profile`: resolves and validates a review profile and its
/// rules file, as a review loads them, and prints the result as one JSON line.
async fn load_profile_main(argv: &[String]) -> ExitCode {
    let rt = runtime();
    emit(tribunal_context::load_profile::main(&rt.tools, &rt.operator, argv).await)
}

/// `tribunal assemble-methodology`: fills a methodology template's slots from
/// a rules file and writes the result to `--out`.
fn assemble_methodology_main(argv: &[String]) -> ExitCode {
    emit(tribunal_context::assemble_methodology::main(
        &plugin_root().to_string_lossy(),
        argv,
    ))
}

/// `tribunal override`: writes a person's verdict on one finding into its
/// ledger row, under the ledger lock a run takes to append.
fn override_main(argv: &[String]) -> ExitCode {
    use tribunal_pipeline::operator_override::{apply, Change, Request};
    let mut req = Request {
        ts: String::new(),
        title_prefix: String::new(),
        change: Change::Severity(String::new()),
        reason: String::new(),
        by: None,
        verified_at: None,
        at: tribunal_context::post_footer::iso_timestamp(std::time::SystemTime::now()),
    };
    let mut change = None;
    let mut dry_run = false;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .filter(|v| !v.starts_with("--"))
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        let parsed = match a.as_str() {
            "--ts" => value().map(|v| req.ts = v),
            "--title" => value().map(|v| req.title_prefix = v),
            "--reason" => value().map(|v| req.reason = v),
            "--by" => value().map(|v| req.by = Some(v)),
            "--verified-at" => value().map(|v| req.verified_at = Some(v)),
            "--direction" => value().map(|v| change = Some(Change::Direction(v))),
            "--severity" => value().map(|v| change = Some(Change::Severity(v))),
            "--dry-run" => {
                dry_run = true;
                Ok(())
            }
            other => Err(format!("unknown argument {other}")),
        };
        if let Err(e) = parsed {
            eprintln!("tribunal: {e}");
            return usage();
        }
    }
    let Some(change) = change.filter(|_| !req.ts.is_empty() && !req.title_prefix.is_empty()) else {
        eprintln!("tribunal: override needs --ts, --title and one of --direction or --severity");
        return usage();
    };
    req.change = change;
    let env = tribunal_context::ledger::LedgerEnv::from_process();
    let path = env.metrics_path();
    let written = tribunal_context::ledger::with_ledger_lock(&path, env.lock_wait, || {
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("cannot read {path}: {e}"))?;
        let applied = apply(&text, &req)?;
        if !dry_run {
            let tmp = format!("{path}.override.tmp");
            std::fs::write(&tmp, &applied.ledger)
                .and_then(|()| std::fs::rename(&tmp, &path))
                .map_err(|e| format!("cannot write {path}: {e}"))?;
        }
        Ok::<_, String>(applied)
    });
    match written.and_then(|r| r) {
        Ok(a) => {
            for w in &a.warnings {
                eprintln!("tribunal: warning: {w}");
            }
            println!(
                "{} {} on \"{}\"{}",
                if dry_run { "would set" } else { "set" },
                a.field,
                a.title,
                if dry_run {
                    " (dry run, nothing written)"
                } else {
                    ""
                }
            );
            println!("{}", a.value);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("tribunal: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The conventions token, taken out of the environment before anything runs.
static CONVENTIONS_TOKEN: std::sync::OnceLock<Option<tribunal_context::exec::ConventionsToken>> =
    std::sync::OnceLock::new();

fn main() -> ExitCode {
    // Before the runtime starts a thread: no child may inherit this token.
    let _ = CONVENTIONS_TOKEN.set(tribunal_context::exec::take_conventions_token());
    run()
}

/// Flags of the retired lens pipeline that `review` still accepts, so a
/// workflow written for it keeps running; each is ignored with a warning.
const LEGACY_SWITCHES: [&str; 17] = [
    "--full",
    "--no-split",
    "--light-no-logic",
    "--no-scenario-questions",
    "--refuters",
    "--no-refuters",
    "--no-block-min-worth",
    "--block-pre-existing",
    "--bot-comments",
    "--runtime-confirm",
    "--codex",
    "--no-codex",
    "--gemini",
    "--no-gemini",
    "--batch-panels",
    "--no-batch-panels",
    "--include-bots",
];
const LEGACY_VALUED: [&str; 14] = [
    "--since",
    "--lenses",
    "--lens-mode",
    "--partition",
    "--lens-samples",
    "--scenario-questions",
    "--question-model",
    "--block-min-worth",
    "--context",
    "--max-panels",
    "--prior-verify",
    "--max-agents",
    "--max-output-tokens",
    "--findings",
];

/// `tribunal review`: the plain per-part reviewer. Writes the run as
/// JSON and the report as markdown; `--post` puts the report on the PR.
/// Appends a plain run's row to `plain-metrics.jsonl`; a failure is logged.
fn append_plain_row(
    rt: &tribunal_pipeline::context::Runtime,
    run: &serde_json::Value,
    posted: bool,
) {
    let at = tribunal_context::post_footer::iso_timestamp(std::time::SystemTime::now());
    let row = tribunal_pipeline::plain_report::metrics_row(run, posted, &at);
    let ledger = rt.data_dir.join("plain-metrics.jsonl");
    let appended = std::fs::create_dir_all(&rt.data_dir).and_then(|()| {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&ledger)?;
        writeln!(f, "{row}")
    });
    if let Err(e) = appended {
        eprintln!("tribunal: cannot append to {}: {e}", ledger.display());
    }
}

async fn review_plain_main(argv: &[String]) -> ExitCode {
    const USAGE: &str = "usage: tribunal review --pr <n> --repo <owner/name> [--head-sha <sha>] [--thread-before <iso>] [--model <id>] [--effort <level>] [--concurrency <n>] [--node-modules <dir>] [--rules <file>] [--prior auto|<run.json>] [--prior-author <login>] [--out <file>] [--post|--no-post]";
    let mut args = tribunal_pipeline::plain_parts::PlainArgs {
        pr: String::new(),
        repo: String::new(),
        head_sha: String::new(),
        thread_before: String::new(),
        model: tribunal_pipeline::plain_parts::MODEL.to_owned(),
        effort: tribunal_pipeline::plain_parts::EFFORT.to_owned(),
        concurrency: 4,
        node_modules: None,
        prior: None,
        rules: None,
    };
    let mut out = None;
    let mut post = false;
    let mut prior_from: Option<String> = None;
    let mut prior_author: Option<String> = None;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        if a == "--post" {
            post = true;
            continue;
        }
        if a == "--no-post" {
            post = false;
            continue;
        }
        if a == "--preflight" {
            eprintln!("tribunal: --preflight belonged to the retired lens pipeline; a review has no dry run");
            return ExitCode::FAILURE;
        }
        if LEGACY_SWITCHES.contains(&a.as_str()) {
            eprintln!("tribunal: {a} belongs to the retired lens pipeline; ignored");
            continue;
        }
        let Some(v) = it.next() else {
            eprintln!("tribunal: {a} needs a value\n{USAGE}");
            return ExitCode::FAILURE;
        };
        match a.as_str() {
            "--pr" => args.pr.clone_from(v),
            "--repo" => args.repo.clone_from(v),
            "--head-sha" => args.head_sha.clone_from(v),
            "--thread-before" => args.thread_before.clone_from(v),
            "--model" => args.model.clone_from(v),
            "--effort" => args.effort.clone_from(v),
            "--concurrency" => match v.parse() {
                Ok(n) => args.concurrency = n,
                Err(_) => {
                    eprintln!("tribunal: --concurrency takes a number\n{USAGE}");
                    return ExitCode::FAILURE;
                }
            },
            "--node-modules" => args.node_modules = Some(PathBuf::from(v)),
            "--rules" => match std::fs::read_to_string(v) {
                Ok(text) => args.rules = Some(text),
                Err(e) => {
                    eprintln!("tribunal: cannot read --rules {v}: {e}");
                    return ExitCode::FAILURE;
                }
            },
            "--profile" => {
                eprintln!("tribunal: --profile is not read: the review reads only the rules file the profile names");
            }
            flag if LEGACY_VALUED.contains(&flag) => {
                eprintln!("tribunal: {flag} belongs to the retired lens pipeline; ignored");
            }
            "--prior" => prior_from = Some(v.clone()),
            "--prior-author" => prior_author = Some(v.clone()),
            "--out" => out = Some(v.clone()),
            _ => {
                eprintln!("tribunal: unknown flag {a}\n{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }
    if args.pr.is_empty() || args.repo.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    }
    let rt = runtime();
    match prior_from.as_deref() {
        None => {}
        Some("auto") => {
            let author = match prior_author.clone() {
                Some(a) => a,
                None => match rt.tools.gh(&["api", "user", "--jq", ".login"], None).await {
                    Ok(o) if o.code == Some(0) && !o.stdout.trim().is_empty() => {
                        o.stdout.trim().to_owned()
                    }
                    _ => {
                        eprintln!("tribunal: --prior auto needs the login that posts the reviews; pass --prior-author <login>");
                        return ExitCode::FAILURE;
                    }
                },
            };
            let path = format!("repos/{}/pulls/{}/reviews", args.repo, args.pr);
            match rt
                .tools
                .gh(&["api", "--paginate", "--slurp", &path], None)
                .await
            {
                Ok(o) if o.code == Some(0) => {
                    let pages: serde_json::Value =
                        serde_json::from_str(&o.stdout).unwrap_or_default();
                    let reviews: Vec<serde_json::Value> = pages
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(serde_json::Value::as_array)
                        .flatten()
                        .cloned()
                        .collect();
                    args.prior = tribunal_pipeline::plain_rereview::newest_prior(
                        &serde_json::Value::Array(reviews),
                        &author,
                    );
                    match &args.prior {
                        Some(p) => eprintln!(
                            "Re-review: the previous review read {} and left {} critical or important finding(s)",
                            p.sha,
                            p.findings.len()
                        ),
                        None => eprintln!("No previous plain review on this PR: a first review"),
                    }
                }
                Ok(o) => {
                    eprintln!(
                        "tribunal: cannot list the PR's reviews: {}",
                        o.stderr.trim()
                    );
                    return ExitCode::FAILURE;
                }
                Err(e) => {
                    eprintln!("tribunal: cannot list the PR's reviews: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
        Some(file) => {
            let run: serde_json::Value = match std::fs::read_to_string(file)
                .map_err(|e| e.to_string())
                .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
            {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("tribunal: cannot read --prior {file}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            if run["failedParts"].as_array().is_some_and(|f| !f.is_empty()) {
                eprintln!("tribunal: --prior {file} is a run with failed parts; use the last complete run");
                return ExitCode::FAILURE;
            }
            let Some(sha) = run["headSha"].as_str() else {
                eprintln!("tribunal: --prior {file} has no headSha");
                return ExitCode::FAILURE;
            };
            let mut findings: Vec<serde_json::Value> =
                run["findings"].as_array().cloned().unwrap_or_default();
            findings.extend(
                run.pointer("/rereview/items")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|i| tribunal_pipeline::plain_rereview::still_blocks(i))
                    .cloned(),
            );
            args.prior = Some(tribunal_pipeline::plain_rereview::Prior {
                sha: sha.to_owned(),
                findings,
            });
        }
    }
    let mut agent = match claude_agent() {
        Ok(a) => a,
        Err(code) => return code,
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    agent.transcripts = Some(PathBuf::from(format!(
        "{}/tribunal-transcripts-{}-{stamp}",
        rt.tmpdir.trim_end_matches('/'),
        args.pr
    )));
    let agent = Progress {
        inner: agent,
        started: std::time::Instant::now(),
    };
    let mut logs = Vec::new();
    let run = tribunal_pipeline::plain_parts::review(&agent, &rt, &args, &mut logs).await;
    for l in &logs {
        eprintln!("{l}");
    }
    let mut run = match run {
        Ok(r) => r,
        Err(e) => {
            eprintln!("tribunal: {e}");
            return ExitCode::FAILURE;
        }
    };
    run["logs"] = serde_json::json!(logs);
    run["engineVersion"] = serde_json::json!(format!(
        "{} ({})",
        env!("CARGO_PKG_VERSION"),
        tribunal_pipeline::run_metrics::ENGINE_VERSION
    ));
    let path = out.unwrap_or_else(|| {
        format!(
            "{}/tribunal-plain-run-{}.json",
            rt.tmpdir.trim_end_matches('/'),
            args.pr
        )
    });
    if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&run).expect("JSON")) {
        eprintln!("tribunal: cannot write {path}: {e}");
        return ExitCode::FAILURE;
    }
    let md = format!(
        "{}/tribunal-plain-report-{}.md",
        rt.tmpdir.trim_end_matches('/'),
        args.pr
    );
    if let Some(report) = run["report"].as_str() {
        if let Err(e) = std::fs::write(&md, report) {
            eprintln!("tribunal: cannot write {md}: {e}");
        }
    }
    eprintln!(
        "wrote {path} and {md}. Verdict: {}.",
        run["verdict"].as_str().unwrap_or("?")
    );
    let failed = run["failedParts"].as_array().map_or(0, Vec::len);
    let mut posted = false;
    if post && failed == 0 {
        let verdict = run["verdict"].as_str().unwrap_or("").to_owned();
        match post_plain_run(&rt, &run, &verdict).await {
            Ok(url) => {
                eprintln!("Posted: {url}");
                posted = true;
            }
            Err(e) => {
                eprintln!("tribunal: {e}");
                append_plain_row(&rt, &run, false);
                return ExitCode::FAILURE;
            }
        }
    }
    append_plain_row(&rt, &run, posted);
    if failed > 0 {
        eprintln!("tribunal: {failed} part(s) returned no findings; see failedParts in {path}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[tokio::main]
async fn run() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match argv.first().map(String::as_str) {
        Some("review" | "review-plain") => return review_plain_main(&argv[1..]).await,
        Some("post") => return post_main(&argv[1..]).await,
        Some("panel") => return panel_main(&argv[1..]).await,
        Some("selfcheck") => return selfcheck_main(&argv[1..]).await,
        Some("cost") => return cost_main(&argv[1..]),
        Some("metrics") => return metrics_main(&argv[1..]),
        Some("audit") => return audit_main(&argv[1..]).await,
        Some("corpus") => return corpus_main(&argv[1..]).await,
        Some("compare") => return compare_main(&argv[1..]),
        Some("override") => return override_main(&argv[1..]),
        Some("lost-runs") => return lost_runs_main(&argv[1..]),
        Some("harness-version") => return harness_version_main(&argv[1..]),
        Some("load-profile") => return load_profile_main(&argv[1..]).await,
        Some("assemble-methodology") => return assemble_methodology_main(&argv[1..]),
        Some("--version" | "version") => {
            println!(
                "tribunal {} ({})",
                env!("CARGO_PKG_VERSION"),
                tribunal_pipeline::run_metrics::ENGINE_VERSION
            );
            return ExitCode::SUCCESS;
        }
        _ => return usage(),
    }
    let mut cli = match parse(&argv[1..]) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tribunal: {e}");
            return usage();
        }
    };
    let rt = runtime();
    let mut agent = match claude_agent() {
        Ok(a) => a,
        Err(code) => return code,
    };
    cli.args.claude_cli_version = agent.cli_version();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    agent.transcripts = Some(PathBuf::from(format!(
        "{}/tribunal-transcripts-{}-{stamp}",
        rt.tmpdir.trim_end_matches('/'),
        cli.args.pr
    )));
    let agent = Progress {
        inner: agent,
        started: std::time::Instant::now(),
    };
    let mut logs = Vec::new();
    let outcome = run_full(&agent, &rt, &cli.args, &cli.policy, &mut logs).await;
    for l in &logs {
        eprintln!("{l}");
    }
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            eprintln!("tribunal: {e}");
            return ExitCode::FAILURE;
        }
    };
    let text = serde_json::to_string_pretty(&report(&outcome, &logs)).expect("JSON");
    let path = cli.out.unwrap_or_else(|| {
        format!(
            "{}/tribunal-run-{}.json",
            rt.tmpdir.trim_end_matches('/'),
            cli.args.pr
        )
    });
    if let Err(e) = std::fs::write(&path, &text) {
        eprintln!("tribunal: cannot write {path}: {e}");
        return ExitCode::FAILURE;
    }
    eprintln!("wrote {path}");
    if let FullOutcome::Reviewed { synthesis, .. } = &outcome {
        let md = format!(
            "{}/tribunal-report-{}.md",
            rt.tmpdir.trim_end_matches('/'),
            cli.args.pr
        );
        if let Err(e) = std::fs::write(&md, &synthesis.report.as_posted) {
            eprintln!("tribunal: cannot write {md}: {e}");
            return ExitCode::FAILURE;
        }
        eprintln!("wrote {md}. Nothing was posted.");
        println!("{}", synthesis.report.as_posted);
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_instants() {
        assert!(is_utc_instant("2026-10-14T18:02:11Z"));
        assert!(is_utc_instant("2026-10-14T18:02:11.123Z"));
        assert!(!is_utc_instant("2026-10-14T18:02:11.Z"));
        assert!(!is_utc_instant("2026-10-14 18:02:11Z"));
        assert!(!is_utc_instant("2026-10-14T18:02:11+00:00"));
    }

    #[test]
    fn an_effort_flag_is_recorded_as_its_source() {
        let a: Vec<String> = ["--pr", "12", "--effort", "high"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let parsed = parse(&a).unwrap();
        assert_eq!(parsed.policy.effort.as_deref(), Some("high"));
        assert_eq!(parsed.policy.effort_source.as_deref(), Some("flag"));
    }

    #[test]
    fn scenario_questions_takes_a_whole_number_from_one_to_four() {
        let parse_with = |v: &str| {
            let a: Vec<String> = ["--pr", "12", "--scenario-questions", v]
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
            parse(&a)
        };
        assert_eq!(parse_with("3").unwrap().args.scenario_questions, Some(3));
        assert_eq!(parse_with("0").unwrap().args.scenario_questions, None);
        assert!(parse_with("5").is_err());
        assert!(parse_with("two").is_err());
        let none: Vec<String> = ["--pr", "12"].iter().map(|s| (*s).to_owned()).collect();
        let parsed = parse(&none).unwrap();
        assert_eq!(
            parsed.args.scenario_questions,
            Some(1),
            "on by default, one dispatch"
        );
        let off: Vec<String> = ["--pr", "12", "--no-scenario-questions"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(parse(&off).unwrap().args.scenario_questions, None);
        assert_eq!(parsed.args.question_model, None);
        let m: Vec<String> = ["--pr", "12", "--question-model", "claude-sonnet-5-5"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            parse(&m).unwrap().args.question_model.as_deref(),
            Some("claude-sonnet-5-5")
        );
    }

    #[test]
    fn the_panel_is_off_unless_refuters_or_an_external_head_is_asked_for() {
        let no_refuters = |extra: &[&str]| {
            let a: Vec<String> = ["--pr", "12"]
                .iter()
                .chain(extra)
                .map(|s| (*s).to_owned())
                .collect();
            parse(&a).unwrap().args.no_refuters
        };
        assert!(no_refuters(&[]));
        assert!(no_refuters(&["--no-refuters"]));
        assert!(no_refuters(&["--no-codex"]));
        assert!(!no_refuters(&["--refuters"]));
        assert!(!no_refuters(&["--codex"]));
        assert!(!no_refuters(&["--gemini"]));
        assert!(!no_refuters(&["--runtime-confirm"]));
        assert!(no_refuters(&["--runtime-confirm", "--no-refuters"]));
        assert!(no_refuters(&["--codex", "--no-refuters"]));
        assert!(!no_refuters(&["--no-refuters", "--refuters"]));
        let by_flag = |extra: &[&str]| {
            let a: Vec<String> = ["--pr", "12"]
                .iter()
                .chain(extra)
                .map(|s| (*s).to_owned())
                .collect();
            parse(&a).unwrap().args.no_refuters_by_flag
        };
        assert!(!by_flag(&[]));
        assert!(by_flag(&["--no-refuters"]));
        assert!(by_flag(&["--codex", "--no-refuters"]));
        assert!(!by_flag(&["--no-refuters", "--refuters"]));
    }

    #[test]
    fn lens_samples_takes_a_whole_number_from_one_to_four() {
        let parse_with = |v: &str| {
            let a: Vec<String> = ["--pr", "12", "--lens-samples", v]
                .iter()
                .map(|s| s.to_string())
                .collect();
            parse(&a)
        };
        assert_eq!(parse_with("3").unwrap().args.lens_samples, Some(3));
        assert_eq!(parse_with("1").unwrap().args.lens_samples, Some(1));
        for bad in ["0", "5", "-1", "2.5", "many"] {
            assert!(parse_with(bad).is_err(), "{bad} must be refused");
        }
        let none: Vec<String> = ["--pr", "12"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse(&none).unwrap().args.lens_samples, None);
    }

    #[test]
    fn block_min_worth_takes_a_worth_from_one_to_five_and_is_on_at_five_by_default() {
        let parse_with = |v: &str| {
            let a: Vec<String> = ["--pr", "12", "--block-min-worth", v]
                .iter()
                .map(|s| s.to_string())
                .collect();
            parse(&a)
        };
        assert_eq!(parse_with("5").unwrap().args.block_min_worth, Some(5));
        assert_eq!(parse_with("1").unwrap().args.block_min_worth, Some(1));
        for bad in ["0", "6", "-1", "4.5", "high"] {
            assert!(parse_with(bad).is_err(), "{bad} must be refused");
        }
        let none: Vec<String> = ["--pr", "12"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse(&none).unwrap().args.block_min_worth, Some(5));
        let off: Vec<String> = ["--pr", "12", "--no-block-min-worth"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(parse(&off).unwrap().args.block_min_worth, None);
    }

    #[test]
    fn block_pre_existing_is_off_by_default() {
        let none: Vec<String> = ["--pr", "12"].iter().map(|s| s.to_string()).collect();
        assert!(!parse(&none).unwrap().args.block_pre_existing);
        let on: Vec<String> = ["--pr", "12", "--block-pre-existing"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(parse(&on).unwrap().args.block_pre_existing);
    }

    #[test]
    fn flags() {
        let a: Vec<String> = ["--pr", "12", "--head-sha", "abc", "--lenses", "2", "--full"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let c = parse(&a).unwrap();
        assert_eq!(
            (c.args.pr.as_str(), c.args.head_sha.as_str(), c.args.full),
            ("12", "abc", true)
        );
        assert_eq!(c.args.lenses, Some(json!(2.0)));
        assert!(parse(&["--pr".to_string()]).is_err());
        assert!(parse(&["--pr".to_string(), "x".to_string()]).is_err());
    }

    #[test]
    fn a_profile_and_rules_from_disk() {
        let a: Vec<String> = ["--pr", "7", "--profile", "p.json", "--rules", "r.md"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let c = parse(&a).unwrap();
        assert_eq!(
            (c.args.profile.as_str(), c.args.rules.as_str()),
            ("p.json", "r.md")
        );
        let missing: Vec<String> = ["--pr", "7", "--profile"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(parse(&missing).is_err());
    }

    #[test]
    fn lens_mode_auto_is_the_default_and_a_flag_forces_one_mode() {
        let arg = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let default = parse(&arg(&["--pr", "7"])).unwrap().args;
        assert_eq!(default.lens_mode, LensMode::Auto);
        assert_eq!(default.lenses, None);
        for (flag, mode) in [
            ("auto", LensMode::Auto),
            ("plain", LensMode::Plain),
            ("methodology", LensMode::Methodology),
        ] {
            let a = parse(&arg(&["--pr", "7", "--lens-mode", flag]))
                .unwrap()
                .args;
            assert_eq!(a.lens_mode, mode, "{flag}");
            // Not a lens-count override: that would turn the large-PR split off.
            assert_eq!(a.lenses, None);
        }
        assert!(parse(&arg(&["--pr", "7", "--lens-mode", "loose"])).is_err());
    }

    #[test]
    fn light_no_logic_is_opt_in() {
        let off: Vec<String> = ["--pr", "7"].iter().map(|s| s.to_string()).collect();
        assert!(!parse(&off).unwrap().args.light_no_logic);
        let on: Vec<String> = ["--pr", "7", "--light-no-logic"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(parse(&on).unwrap().args.light_no_logic);
    }

    #[test]
    fn partition_mode_accepts_only_churn_or_cohesion() {
        for mode in ["churn", "cohesion"] {
            let args: Vec<String> = ["--pr", "7", "--partition", mode]
                .iter()
                .map(|s| s.to_string())
                .collect();
            assert_eq!(
                parse(&args).unwrap().args.partition_mode.as_deref(),
                Some(mode)
            );
        }
        let invalid: Vec<String> = ["--pr", "7", "--partition", "random"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(parse(&invalid).is_err());
    }
}
