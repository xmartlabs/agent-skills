//! `tribunal`: reviews a pull request with one plain reviewer per part of
//! its diff, and posts the report.

use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::Value;
use tribunal_agent::{Agent, ClaudeAgent, DispatchRequest, DispatchResult};
use tribunal_context::exec::Tools;
use tribunal_context::fetch_pr_context::default_tmpdir;
use tribunal_context::operator::OperatorEnv;
use tribunal_pipeline::context::Runtime;

fn usage() -> ExitCode {
    eprintln!("usage: tribunal --version");
    eprintln!("usage: tribunal review --pr <n> [--repo <owner/name>] [--head-sha <sha>] [--thread-before <iso>] [--model <id>] [--effort <level>] [--concurrency <n>] [--node-modules <dir>] [--prior auto|<run.json>] [--prior-author <login>] [--out <file>] [--post|--no-post]");
    eprintln!("usage: tribunal post --from <run.json> [--verdict request-changes|comment|approve]");
    eprintln!("usage: tribunal compare --a <file.json> --b <file.json> [--resamples <n>] [--seed <n>] [--json]");
    eprintln!("usage: tribunal corpus collect --repo <owner/name> --checkout <dir> --out <dir> [--source <name>[,<name>...]] [--reviewer <login>] [--marker <text>] [--since <iso date>] [--max-comments <n>] [--json]");
    eprintln!("usage: tribunal corpus read --in <dir> --checkout <dir> --max-usd <n> [--model <id>] [--effort <level>] [--concurrency <n>] [--json]");
    ExitCode::from(2)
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
/// `post-review` printed. A head that moved since the review refuses the post,
/// unless `allow_newer_head`: then the report goes out on the reviewed commit
/// and opens with a warning that the newer commits were not reviewed.
async fn post_plain_run(
    rt: &Runtime,
    run: &serde_json::Value,
    verdict: &str,
    allow_newer_head: bool,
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
    if !run["local"].is_null() {
        return Err(
            "the run reviewed local changes (--local), which have no pull request to post to"
                .into(),
        );
    }
    let live = rt
        .tools
        .gh(
            &[
                "pr",
                "view",
                pr,
                "--repo",
                repo,
                "--json",
                "headRefOid",
                "--jq",
                ".headRefOid",
            ],
            None,
        )
        .await
        .map_err(|e| format!("cannot read the pull request's head: {e}"))?;
    if live.code != Some(0) {
        return Err(format!(
            "cannot read the pull request's head: {}",
            live.stderr.trim()
        ));
    }
    let live = live.stdout.trim().to_owned();
    let mut body = String::new();
    let mut verdict = verdict;
    if live != head {
        if !allow_newer_head {
            return Err(format!(
                "the pull request's head is {live} now and the review read {head}; review it again"
            ));
        }
        body.push_str(&tribunal_pipeline::plain_report::newer_head_warning(
            head, &live,
        ));
        // An approval would let the newer, unreviewed commits merge.
        if verdict == tribunal_pipeline::plain_report::APPROVE {
            verdict = tribunal_pipeline::plain_report::COMMENT;
        }
    }
    body.push_str(report);
    let dir = rt.tmpdir.trim_end_matches('/');
    let md = format!("{dir}/tribunal-plain-report-{pr}.md");
    let footer_file = format!("{dir}/tribunal-plain-footer-{pr}.md");
    std::fs::write(&md, body).map_err(|e| format!("cannot write {md}: {e}"))?;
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
    const USAGE: &str = "usage: tribunal post --from <run.json> [--verdict request-changes|comment|approve] [--allow-newer-head]";
    let mut from = None;
    let mut verdict: Option<&'static str> = None;
    let mut allow_newer_head = false;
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
            "--allow-newer-head" => allow_newer_head = true,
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
    match post_plain_run(&rt, &run, verdict, allow_newer_head).await {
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
/// Appends a run's row to `metrics.jsonl`; a failure is logged.
fn append_plain_row(
    rt: &tribunal_pipeline::context::Runtime,
    run: &serde_json::Value,
    posted: bool,
) {
    let at = tribunal_context::post_footer::iso_timestamp(std::time::SystemTime::now());
    let row = tribunal_pipeline::plain_report::metrics_row(run, posted, &at);
    let ledger = rt.data_dir.join("metrics.jsonl");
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

/// What names a run's files: the PR number, or for `--local` the
/// repository's name and the process id, so two local runs never share a
/// default path, in one repository or in two.
fn file_label(args: &tribunal_pipeline::plain_parts::PlainArgs) -> String {
    if args.local.is_none() {
        return args.pr.clone();
    }
    let repo: String = args
        .repo
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{}-{repo}-{}", args.pr, std::process::id())
}

/// The flags `--local` cannot take, and the ones only it takes.
fn local_flags(
    local: bool,
    args: &tribunal_pipeline::plain_parts::PlainArgs,
    post: bool,
    prior: bool,
    local_only: bool,
) -> Result<(), String> {
    if !local {
        return if local_only {
            Err("--base and --title go with --local".into())
        } else {
            Ok(())
        };
    }
    for (set, flag) in [
        (!args.pr.is_empty(), "--pr"),
        (!args.head_sha.is_empty(), "--head-sha"),
        (!args.thread_before.is_empty(), "--thread-before"),
        (prior, "--prior"),
    ] {
        if set {
            return Err(format!(
                "--local reviews the work tree; {flag} belongs to a pull request"
            ));
        }
    }
    if post {
        return Err("--local has no pull request to post to; read the report it writes".into());
    }
    Ok(())
}

async fn review_plain_main(argv: &[String]) -> ExitCode {
    const USAGE: &str = "usage: tribunal review --pr <n> | --local [--base <ref>] [--title <text>]; [--repo <owner/name>] [--head-sha <sha>] [--thread-before <iso>] [--model <id>] [--effort <level>] [--concurrency <n>] [--node-modules <dir>] [--prior auto|<run.json>] [--prior-author <login>] [--out <file>] [--post|--no-post]";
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
        local: None,
    };
    let mut out = None;
    let mut post = false;
    let mut local = false;
    let mut base: Option<String> = None;
    let mut title: Option<String> = None;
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
        if a == "--local" {
            local = true;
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
            "--rules" => {
                eprintln!(
                    "tribunal: --rules is ignored: the review no longer reads repository rules"
                );
            }
            "--profile" => {
                eprintln!("tribunal: --profile is not read: the review reads riskPaths and reviewPaths from .claude/review-profile.json at the base branch");
            }
            flag if LEGACY_VALUED.contains(&flag) => {
                eprintln!("tribunal: {flag} belongs to the retired lens pipeline; ignored");
            }
            "--prior" => prior_from = Some(v.clone()),
            "--prior-author" => prior_author = Some(v.clone()),
            "--out" => out = Some(v.clone()),
            "--base" => base = Some(v.clone()),
            "--title" => title = Some(v.clone()),
            _ => {
                eprintln!("tribunal: unknown flag {a}\n{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }
    if let Err(e) = local_flags(
        local,
        &args,
        post,
        prior_from.is_some(),
        base.is_some() || title.is_some(),
    ) {
        eprintln!("tribunal: {e}\n{USAGE}");
        return ExitCode::FAILURE;
    }
    if !local && args.pr.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    }
    let rt = runtime();
    if local {
        args.pr = tribunal_context::local_context::LOCAL_PR.to_owned();
        args.local = Some(tribunal_pipeline::plain_parts::LocalArgs {
            base: base.unwrap_or_else(|| "HEAD".to_owned()),
            title,
        });
        if args.repo.is_empty() {
            match tribunal_context::local_context::repo_root(&rt.tools, &rt.operator.cwd).await {
                Ok(root) => {
                    args.repo = std::path::Path::new(&root)
                        .file_name()
                        .map_or_else(|| root.clone(), |n| n.to_string_lossy().into_owned());
                }
                Err(e) => {
                    eprintln!("tribunal: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    if args.repo.is_empty() {
        // As before the plain engine: without --repo, the repository of the
        // directory the review runs in.
        match rt
            .tools
            .gh(
                &[
                    "repo",
                    "view",
                    "--json",
                    "nameWithOwner",
                    "--jq",
                    ".nameWithOwner",
                ],
                None,
            )
            .await
        {
            Ok(o) if o.code == Some(0) && !o.stdout.trim().is_empty() => {
                args.repo = o.stdout.trim().to_owned();
                eprintln!(
                    "tribunal: --repo {} (the current directory's repository)",
                    args.repo
                );
            }
            _ => {
                eprintln!("tribunal: pass --repo <owner/name>; the current directory is not a GitHub repository gh can read\n{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }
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
    let label = file_label(&args);
    agent.transcripts = Some(PathBuf::from(format!(
        "{}/tribunal-transcripts-{label}-{stamp}",
        rt.tmpdir.trim_end_matches('/'),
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
        tribunal_pipeline::util::ENGINE_VERSION
    ));
    let path = out.unwrap_or_else(|| {
        format!(
            "{}/tribunal-plain-run-{label}.json",
            rt.tmpdir.trim_end_matches('/'),
        )
    });
    if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&run).expect("JSON")) {
        eprintln!("tribunal: cannot write {path}: {e}");
        return ExitCode::FAILURE;
    }
    let md = format!(
        "{}/tribunal-plain-report-{label}.md",
        rt.tmpdir.trim_end_matches('/'),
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
        match post_plain_run(&rt, &run, &verdict, false).await {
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
        Some("review" | "review-plain") => review_plain_main(&argv[1..]).await,
        Some("post") => post_main(&argv[1..]).await,
        Some("corpus") => corpus_main(&argv[1..]).await,
        Some("compare") => compare_main(&argv[1..]),
        Some("--version" | "version") => {
            println!(
                "tribunal {} ({})",
                env!("CARGO_PKG_VERSION"),
                tribunal_pipeline::util::ENGINE_VERSION
            );
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}
