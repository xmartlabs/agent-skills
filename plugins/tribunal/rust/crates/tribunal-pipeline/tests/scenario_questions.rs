//! `--scenario-questions`: the generators, the merge, which lens prompt answers
//! each question, the answering model, and what reaches the candidates.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use tribunal_agent::{FakeAgent, FakeAnswer};
use tribunal_pipeline::agent_def::AgentDef;
use tribunal_pipeline::questions::{
    lenses_with_questions, question_stage, QuestionInputs, ANSWER_PARAGRAPH, GENERATOR_PROMPT,
    QUESTION_LENS,
};
use tribunal_pipeline::review::{lens_task, ReviewerSetup, WARMUP_PROMPT};
use tribunal_pipeline::schemas;

fn setup() -> ReviewerSetup {
    ReviewerSetup {
        agent: AgentDef {
            name: "code-review-expert".into(),
            model: None,
            tools: vec!["Read".into(), "Bash".into()],
            body: "SHARED SYSTEM PROMPT".into(),
        },
        model: "claude-sonnet-5-5".into(),
        cwd: PathBuf::from("/tmp/wt"),
        timeout: Duration::from_secs(90),
        concurrency: 3,
        effort: Some("high".into()),
        append_system_prompt: false,
    }
}

#[tokio::test]
async fn questions_are_generated_merged_routed_and_answered_one_per_dispatch() {
    let fake = FakeAgent::new()
        .answer(
            "questions:1",
            FakeAnswer::Structured(json!({"questions": [
                {"file": "src/jobs/sync.ts", "line": 40, "question": "If the provider returns 503 for an hour, does the job ever retry?"},
                {"file": "src/web/Banner.tsx", "pass": 2, "question": "If the user goes Back mid-flow, does the redirect fire again?"}
            ]})),
        )
        .answer(
            "questions:2",
            FakeAnswer::Structured(json!({"questions": [
                {"file": "src/jobs/sync.ts", "line": 41, "question": "If the provider returns 503 for an hour, does the job ever retry at all?"},
                {"file": "src/jobs/other.ts", "question": "What does the caller do when lookup returns null?"}
            ]})),
        )
        .answer(
            "question:1",
            FakeAnswer::Structured(json!({"findings": [
                {"title": "A 503 is swallowed to null, so the job never retries", "file": "src/jobs/sync.ts", "line": 40, "severity": "important", "description": "d", "evidence": "e", "isBehaviorChanging": true, "touchesHighRiskSurface": false}
            ]})),
        )
        .answer("question:2", FakeAnswer::Structured(json!({"findings": []})))
        .answer(
            "question:3",
            FakeAnswer::Structured(json!({"findings": [
                {"title": "Outside the PR", "file": "src/unrelated.ts", "line": 1, "severity": "nit", "description": "d", "evidence": "e", "isBehaviorChanging": false, "touchesHighRiskSurface": false}
            ]})),
        )
        .answer("cache-warmup", FakeAnswer::Structured(json!({"findings": []})));
    let s = setup();
    let prompts = ["LENS ONE PROMPT".to_owned(), "LENS TWO PROMPT".to_owned()];
    let files = [
        Some(vec![
            "src/jobs/sync.ts".to_owned(),
            "src/jobs/other.ts".to_owned(),
        ]),
        Some(vec!["src/web/Banner.tsx".to_owned()]),
    ];
    let pr_files = [
        "src/jobs/sync.ts".to_owned(),
        "src/jobs/other.ts".to_owned(),
        "src/web/Banner.tsx".to_owned(),
    ];
    let schema = schemas::findings();
    let out = question_stage(
        &fake,
        &QuestionInputs {
            lens_setup: &s,
            answer_model: "claude-haiku-5-5",
            samples: 2,
            lens_prompts: &prompts,
            lens_files: &files,
            lens_schema: &schema,
            generator_prompt: GENERATOR_PROMPT.to_owned(),
            pr_files: &pr_files,
            repo_files: &tribunal_pipeline::coverage_report::RepoFiles::default(),
            blast_radius: None,
        },
    )
    .await;

    // Two samples, four questions written, the near-repeat on sync.ts merged away.
    assert_eq!(out.generated, 4);
    let asked: Vec<&str> = out.questions.iter().map(|q| q.file.as_str()).collect();
    assert_eq!(
        asked,
        [
            "src/jobs/sync.ts",
            "src/web/Banner.tsx",
            "src/jobs/other.ts"
        ]
    );

    let calls = fake.calls();
    let gens: Vec<_> = calls
        .iter()
        .filter(|c| c.label.starts_with("questions:"))
        .collect();
    assert_eq!(gens.len(), 2);
    for g in &gens {
        assert_eq!(g.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(g.prompt, GENERATOR_PROMPT);
        assert_eq!(g.system_prompt.as_deref(), Some("SHARED SYSTEM PROMPT"));
        assert_eq!(g.schema.as_ref(), Some(&schemas::scenario_questions()));
    }

    let answers: Vec<_> = calls
        .iter()
        .filter(|c| c.label.starts_with("question:"))
        .collect();
    assert_eq!(answers.len(), 3, "one dispatch per merged question");
    for a in &answers {
        assert_eq!(a.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(a.schema.as_ref(), Some(&schema));
        assert_eq!(a.tools, ["Read", "Bash"]);
    }
    let by_label = |l: &str| answers.iter().find(|c| c.label == l).expect("dispatched");
    let q1 = by_label("question:1");
    assert!(q1.prompt.starts_with("LENS ONE PROMPT"));
    assert!(q1.prompt.contains(ANSWER_PARAGRAPH));
    assert!(q1.prompt.ends_with("Question: src/jobs/sync.ts:40 If the provider returns 503 for an hour, does the job ever retry?\n"));
    assert!(
        by_label("question:2").prompt.starts_with("LENS TWO PROMPT"),
        "routed to the lens that has the file"
    );
    assert!(by_label("question:3").prompt.starts_with("LENS ONE PROMPT"));

    let warm = calls
        .iter()
        .find(|c| c.label == "cache-warmup")
        .expect("answers share a warm cache");
    assert_eq!(warm.model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(warm.prompt, WARMUP_PROMPT);

    assert_eq!(out.answered, 3);
    assert_eq!(out.candidates.len(), 1);
    assert_eq!(out.dropped_out_of_diff, 1);
    let c = &out.candidates[0];
    assert_eq!(c["lens"], json!(QUESTION_LENS));
    assert_eq!(
        c["scenarioQuestion"],
        json!(
            "src/jobs/sync.ts:40 If the provider returns 503 for an hour, does the job ever retry?"
        )
    );

    let m = out.metrics();
    assert_eq!(m["samples"], json!(2));
    assert_eq!(m["answerModel"], json!("claude-haiku-5-5"));
    assert_eq!(m["generated"], json!(4));
    assert_eq!(m["asked"], json!(3));
    assert_eq!(m["answered"], json!(3));
    assert_eq!(m["candidates"], json!(1));
    assert_eq!(m["droppedOutOfDiff"], json!(1));
    assert!(m["seconds"].as_f64().is_some());
    let records = m["questions"].as_array().expect("one record per question");
    assert_eq!(records.len(), 3);
    assert_eq!(
        records[0],
        json!({"position": 1, "sample": 1, "pass": null, "file": "src/jobs/sync.ts",
               "line": 40, "text": "If the provider returns 503 for an hour, does the job ever retry?",
               "routed": true, "answered": true, "findings": 1, "droppedOutOfDiff": 0})
    );
    assert_eq!(records[1]["pass"], json!(2));
    assert_eq!(records[1]["findings"], json!(0));
    assert_eq!(records[1]["answered"], json!(true));
    assert_eq!(records[2]["sample"], json!(2));
    assert_eq!(records[2]["droppedOutOfDiff"], json!(1));
    let labels: Vec<&str> = out.dispatches.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(
        labels
            .iter()
            .filter(|l| l.starts_with("questions:"))
            .count(),
        2
    );
    assert_eq!(
        labels.iter().filter(|l| l.starts_with("question:")).count(),
        3
    );
    assert!(labels.contains(&"question-warmup"));
}

#[tokio::test]
async fn a_generator_that_returns_nothing_asks_nothing() {
    let fake = FakeAgent::new().answer(
        "questions:1",
        FakeAnswer::Structured(json!({"questions": []})),
    );
    let s = setup();
    let schema = schemas::findings();
    let out = question_stage(
        &fake,
        &QuestionInputs {
            lens_setup: &s,
            answer_model: "claude-haiku-5-5",
            samples: 1,
            lens_prompts: &["P".to_owned()],
            lens_files: &[None],
            lens_schema: &schema,
            generator_prompt: GENERATOR_PROMPT.to_owned(),
            pr_files: &[],
            repo_files: &tribunal_pipeline::coverage_report::RepoFiles::default(),
            blast_radius: None,
        },
    )
    .await;
    assert_eq!(out.questions.len(), 0);
    assert_eq!(
        fake.calls().len(),
        1,
        "no warm-up and no answer without questions"
    );
}

fn result(title: &str, lens: &str, merged: usize) -> serde_json::Value {
    json!({
        "survived": true,
        "finding": {
            "title": title, "file": "src/a.ts", "line": 3, "evidence": "x",
            "lens": lens, "mergedFrom": vec![lens; merged]
        }
    })
}

#[tokio::test]
async fn low_ranked_question_findings_move_out_of_the_verdict_and_lens_findings_never_do() {
    use tribunal_pipeline::questions::{rank_and_place, rank_prompt, LOWER_PRIORITY, RANK_PROMPT};
    let fake = FakeAgent::new().answer(
        "question-rank",
        FakeAnswer::Structured(json!({"ranking": [
            {"id": "1", "worth": 1}, {"id": "2", "worth": 1}, {"id": "3", "worth": 4},
            {"id": "4", "worth": 2}, {"id": "[5]", "worth": 1}
        ]})),
    );
    let mut surviving = vec![
        result("lens finding ranked low", "correctness", 0),
        result("question finding ranked low", QUESTION_LENS, 0),
        result("question finding ranked high", QUESTION_LENS, 0),
        result("question finding many raised", QUESTION_LENS, 5),
        result("question finding bracket id", QUESTION_LENS, 2),
    ];
    let mut aside = Vec::new();
    let prompt = rank_prompt("acme/web-app", "12", "abc123", &surviving);
    assert!(prompt.contains("[2] src/a.ts:3 | question finding ranked low"));
    let s = setup();
    let (_, summary) = rank_and_place(&fake, &s, prompt, &mut surviving, &mut aside, None).await;
    let kept: Vec<&str> = surviving
        .iter()
        .map(|r| r["finding"]["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        kept,
        [
            "lens finding ranked low",
            "question finding ranked high",
            "question finding many raised"
        ]
    );
    let moved: Vec<&str> = aside
        .iter()
        .map(|r| r["finding"]["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        moved,
        ["question finding ranked low", "question finding bracket id"]
    );
    assert!(aside
        .iter()
        .all(|r| r["placement"]["placement"] == json!(LOWER_PRIORITY)));
    assert_eq!(summary["ranked"], json!(5));
    assert_eq!(summary["movedToQuestionsToReview"], json!(2));
    let call = &fake.calls()[0];
    assert_eq!(call.system_prompt.as_deref(), Some(RANK_PROMPT));
    assert_eq!(call.model.as_deref(), Some("claude-sonnet-5-5"));
}

#[tokio::test]
async fn a_ranking_that_returns_nothing_moves_nothing() {
    use tribunal_pipeline::questions::{rank_and_place, rank_prompt};
    let fake = FakeAgent::new().answer(
        "question-rank",
        FakeAnswer::Structured(json!({"ranking": []})),
    );
    let mut surviving = vec![result("q", QUESTION_LENS, 0)];
    let mut aside = Vec::new();
    let prompt = rank_prompt("acme/web-app", "12", "abc123", &surviving);
    let s = setup();
    let (_, summary) = rank_and_place(&fake, &s, prompt, &mut surviving, &mut aside, None).await;
    assert_eq!(surviving.len(), 1);
    assert!(aside.is_empty());
    assert_eq!(summary["ranked"], json!(0));
}

#[tokio::test]
async fn a_question_finding_below_worth_four_leaves_the_body_unless_many_raised_it() {
    use tribunal_pipeline::questions::{
        rank_and_place, rank_prompt, LOWER_PRIORITY, RANKED_BELOW_BLOCKING,
    };
    use tribunal_pipeline::verdict_basis::verdict_basis;
    let fake = FakeAgent::new().answer(
        "question-rank",
        FakeAnswer::Structured(json!({"ranking": [
            {"id": "1", "worth": 3}, {"id": "2", "worth": 4}, {"id": "3", "worth": 2}
        ]})),
    );
    let mut surviving = vec![
        result("worth three", QUESTION_LENS, 0),
        result("worth four", QUESTION_LENS, 0),
        result("worth two raised by five", QUESTION_LENS, 5),
    ];
    let mut aside = Vec::new();
    let prompt = rank_prompt("acme/web-app", "12", "abc123", &surviving);
    let s = setup();
    let (_, summary) = rank_and_place(&fake, &s, prompt, &mut surviving, &mut aside, None).await;
    let moved: Vec<&str> = aside
        .iter()
        .map(|r| r["finding"]["title"].as_str().unwrap())
        .collect();
    assert_eq!(moved, ["worth three"]);
    assert_eq!(aside[0]["placement"]["placement"], json!(LOWER_PRIORITY));
    assert_eq!(surviving.len(), 2);
    assert!(surviving
        .iter()
        .all(|r| r["finding"].get(RANKED_BELOW_BLOCKING).is_none()));
    assert_eq!(summary["belowBlocking"], json!(0));
    let findings: Vec<serde_json::Value> = surviving
        .iter()
        .map(|r| {
            let mut f = r["finding"].clone();
            f["severity"] = json!("critical");
            f
        })
        .collect();
    let basis = verdict_basis(&findings).expect("the kept findings qualify");
    assert!(basis.contains("worth four") && basis.contains("worth two raised by five"));
}

#[tokio::test]
async fn a_question_finding_two_candidates_agree_on_stays_in_the_body_and_never_blocks() {
    use tribunal_pipeline::questions::{rank_and_place, rank_prompt, RANKED_BELOW_BLOCKING};
    let fake = FakeAgent::new().answer(
        "question-rank",
        FakeAnswer::Structured(json!({"ranking": [
            {"id": "1", "worth": 2}, {"id": "2", "worth": 3}, {"id": "3", "worth": 1},
            {"id": "4", "worth": 2}, {"id": "5", "worth": 3}
        ]})),
    );
    let mut surviving = vec![
        result("worth two raised by two", QUESTION_LENS, 2),
        result("worth three raised by three", QUESTION_LENS, 3),
        result("worth one raised by three", QUESTION_LENS, 3),
        result("worth two raised by one", QUESTION_LENS, 1),
        result("worth three raised by one", QUESTION_LENS, 1),
    ];
    let mut aside = Vec::new();
    let prompt = rank_prompt("acme/web-app", "12", "abc123", &surviving);
    let s = setup();
    let (_, summary) = rank_and_place(&fake, &s, prompt, &mut surviving, &mut aside, None).await;
    let titles = |v: &[serde_json::Value]| -> Vec<String> {
        v.iter()
            .map(|r| r["finding"]["title"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        titles(&surviving),
        ["worth two raised by two", "worth three raised by three"]
    );
    assert_eq!(
        titles(&aside),
        [
            "worth one raised by three",
            "worth two raised by one",
            "worth three raised by one"
        ]
    );
    assert!(surviving
        .iter()
        .all(|r| r["finding"][RANKED_BELOW_BLOCKING] == json!(true)));
    assert_eq!(summary["belowBlocking"], json!(2));
    assert_eq!(summary["movedToQuestionsToReview"], json!(3));
}

/// The ranking's worth reaches the metrics row on every finding it scored,
/// so a threshold can be tried again offline; a finding it did not score
/// keeps the row's shape.
#[test]
fn the_row_records_the_rank_worth_only_where_the_ranking_scored() {
    use tribunal_pipeline::metrics::{metrics_row, MetricsScope};
    let scored = json!({"survived": true, "panelRan": false, "finding": {
        "title": "a", "file": "src/a.ts", "line": 3, "severity": "important",
        "lens": "scenario-question", "rankWorth": 2, "rankedBelowBlocking": true}});
    let unscored = json!({"survived": true, "panelRan": false, "finding": {
        "title": "b", "file": "src/b.ts", "line": 4, "severity": "important", "lens": "correctness"}});
    let scope = MetricsScope {
        results: vec![scored, unscored],
        ..MetricsScope::default()
    };
    let row = metrics_row(&scope).unwrap();
    let f = row["findings"].as_array().unwrap();
    assert_eq!(f[0]["rankWorth"], json!(2));
    assert_eq!(f[0]["rankedBelowBlocking"], json!(true));
    assert!(f[1].get("rankWorth").is_none());
    assert!(f[1].get("rankedBelowBlocking").is_none());
}

#[tokio::test]
async fn a_question_about_a_file_with_no_logic_is_not_answered() {
    let fake = FakeAgent::new()
        .answer(
            "questions:1",
            FakeAnswer::Structured(json!({"questions": [
                {"file": "src/jobs/sync.ts", "line": 40, "question": "If the provider returns 503, does the job retry?"},
                {"file": "package-lock.json", "question": "Does the lockfile pin the new client?"},
                {"file": "docs/README.md", "question": "Does the README describe the retry?"}
            ]})),
        )
        .answer("question:1", FakeAnswer::Structured(json!({"findings": []})));
    let s = setup();
    let prompts = ["LENS ONE PROMPT".to_owned()];
    let files = [None];
    let pr_files = [
        "src/jobs/sync.ts".to_owned(),
        "package-lock.json".to_owned(),
        "docs/README.md".to_owned(),
    ];
    let schema = schemas::findings();
    let out = question_stage(
        &fake,
        &QuestionInputs {
            lens_setup: &s,
            answer_model: "claude-haiku-5-5",
            samples: 1,
            lens_prompts: &prompts,
            lens_files: &files,
            lens_schema: &schema,
            generator_prompt: GENERATOR_PROMPT.to_owned(),
            pr_files: &pr_files,
            repo_files: &tribunal_pipeline::coverage_report::RepoFiles::default(),
            blast_radius: None,
        },
    )
    .await;
    assert_eq!(out.questions.len(), 3);
    assert_eq!(out.skipped_no_logic, 2);
    let answered: Vec<_> = fake
        .calls()
        .into_iter()
        .filter(|c| c.label.starts_with("question:"))
        .map(|c| c.label)
        .collect();
    assert_eq!(answered, ["question:1"]);
    assert_eq!(out.records[1]["skipped"], json!("no-logic-file"));
    assert_eq!(out.records[2]["skipped"], json!("no-logic-file"));
    assert_eq!(out.records[1]["routed"], json!(false));
    assert_eq!(out.metrics()["skippedNoLogicFile"], json!(2));
}

/// Counts how many answering dispatches run at once, and answers through a
/// fake agent.
struct Peak {
    inner: FakeAgent,
    in_flight: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
}

impl tribunal_agent::Agent for Peak {
    async fn run(&self, req: &tribunal_agent::DispatchRequest) -> tribunal_agent::DispatchResult {
        use std::sync::atomic::Ordering;
        let answering = req.label.starts_with("question:");
        if answering {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
        }
        self.inner.run(req).await
    }
}

#[tokio::test]
async fn the_answers_run_at_twice_the_run_concurrency() {
    let questions: Vec<_> = (0..10)
        .map(|i| json!({"file": format!("src/jobs/f{i}.ts"), "question": format!("What if step {i} fails?")}))
        .collect();
    let agent = Peak {
        inner: FakeAgent::new()
            .answer(
                "questions:1",
                FakeAnswer::Structured(json!({ "questions": questions })),
            )
            .otherwise(FakeAnswer::Structured(json!({"findings": []}))),
        in_flight: std::sync::atomic::AtomicUsize::new(0),
        peak: std::sync::atomic::AtomicUsize::new(0),
    };
    let s = setup();
    let prompts = ["LENS ONE PROMPT".to_owned()];
    let files = [None];
    let pr_files: Vec<String> = (0..10).map(|i| format!("src/jobs/f{i}.ts")).collect();
    let schema = schemas::findings();
    let out = question_stage(
        &agent,
        &QuestionInputs {
            lens_setup: &s,
            answer_model: "claude-haiku-5-5",
            samples: 1,
            lens_prompts: &prompts,
            lens_files: &files,
            lens_schema: &schema,
            generator_prompt: GENERATOR_PROMPT.to_owned(),
            pr_files: &pr_files,
            repo_files: &tribunal_pipeline::coverage_report::RepoFiles::default(),
            blast_radius: None,
        },
    )
    .await;
    assert_eq!(out.answered, 10);
    assert_eq!(
        agent.peak.load(std::sync::atomic::Ordering::SeqCst),
        s.concurrency * 2,
        "setup concurrency is {}",
        s.concurrency
    );
}

/// Holds every lens until a question generator has started, so the lenses
/// can only return when the two stages run at the same time.
struct LensesWaitForQuestions {
    inner: FakeAgent,
    generator_started: std::sync::atomic::AtomicBool,
}

impl tribunal_agent::Agent for LensesWaitForQuestions {
    async fn run(&self, req: &tribunal_agent::DispatchRequest) -> tribunal_agent::DispatchResult {
        use std::sync::atomic::Ordering;
        if req.label.starts_with("questions:") {
            self.generator_started.store(true, Ordering::SeqCst);
        }
        if req.label.starts_with("lens:") {
            while !self.generator_started.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        self.inner.run(req).await
    }
}

#[tokio::test]
async fn the_questions_run_beside_the_lenses_not_after_them() {
    let agent = LensesWaitForQuestions {
        inner: FakeAgent::new()
            .answer(
                "questions:1",
                FakeAnswer::Structured(json!({"questions": [
                    {"file": "src/jobs/sync.ts", "question": "What if the retry fires twice?"}
                ]})),
            )
            .answer(
                "lens:1",
                FakeAnswer::Structured(json!({"findings": [{"title": "lens finding"}]})),
            )
            .otherwise(FakeAnswer::Structured(json!({"findings": []}))),
        generator_started: std::sync::atomic::AtomicBool::new(false),
    };
    let s = setup();
    let tasks = vec![
        lens_task("lens:1".into(), "LENS ONE PROMPT".into()),
        lens_task("lens:2".into(), "LENS TWO PROMPT".into()),
    ];
    let prompts = ["LENS ONE PROMPT".to_owned(), "LENS TWO PROMPT".to_owned()];
    let files = [None, None];
    let pr_files = vec!["src/jobs/sync.ts".to_owned()];
    let schema = schemas::findings();
    let input = QuestionInputs {
        lens_setup: &s,
        answer_model: "claude-haiku-5-5",
        samples: 1,
        lens_prompts: &prompts,
        lens_files: &files,
        lens_schema: &schema,
        generator_prompt: GENERATOR_PROMPT.to_owned(),
        pr_files: &pr_files,
        repo_files: &tribunal_pipeline::coverage_report::RepoFiles::default(),
        blast_radius: None,
    };
    let out = tokio::time::timeout(
        Duration::from_secs(5),
        lenses_with_questions(&agent, &s, &tasks, true, Some(&input)),
    )
    .await
    .expect("the lenses waited for a question generator that never started");
    assert_eq!(out.dispatches.len(), 2);
    assert!(out.warmup.is_some());
    let q = out.questions.expect("the question stage ran");
    assert_eq!(q.answered, 1);
}

#[tokio::test]
async fn without_questions_only_the_lenses_run() {
    let agent = FakeAgent::new().otherwise(FakeAnswer::Structured(json!({"findings": []})));
    let s = setup();
    let tasks = vec![lens_task("lens:1".into(), "LENS ONE PROMPT".into())];
    let out = lenses_with_questions(&agent, &s, &tasks, false, None).await;
    assert_eq!(out.dispatches.len(), 1);
    assert!(out.questions.is_none());
    assert!(out.warmup.is_none());
}

#[tokio::test]
async fn block_min_worth_keeps_lens_findings_ranked_below_it_from_blocking() {
    use tribunal_core::report::carry_forward::verdict_for;
    use tribunal_pipeline::questions::{rank_and_place, rank_prompt, RANKED_BELOW_BLOCKING};
    let fake = FakeAgent::new().answer(
        "question-rank",
        FakeAnswer::Structured(json!({"ranking": [
            {"id": "1", "worth": 4}, {"id": "2", "worth": 5}
        ]})),
    );
    let mut surviving = vec![
        result("lens finding ranked four", "correctness", 0),
        result("lens finding ranked five", "security", 0),
        result("lens finding the ranking skipped", "correctness", 0),
    ];
    let mut aside = Vec::new();
    let prompt = rank_prompt("acme/web-app", "12", "abc123", &surviving);
    let s = setup();
    let (_, summary) = rank_and_place(&fake, &s, prompt, &mut surviving, &mut aside, Some(5)).await;
    assert!(aside.is_empty(), "lens findings never leave the report");
    let marked: Vec<bool> = surviving
        .iter()
        .map(|r| r["finding"][RANKED_BELOW_BLOCKING] == json!(true))
        .collect();
    assert_eq!(marked, [true, false, false]);
    assert_eq!(summary["belowBlocking"], json!(1));
    let finding = |i: usize| {
        let mut f = surviving[i]["finding"].clone();
        f["severity"] = json!("critical");
        f["adjudicated"] = json!(true);
        f
    };
    assert_eq!(verdict_for(Some(&[finding(0)]), None), "COMMENT");
    assert_eq!(verdict_for(Some(&[finding(1)]), None), "REQUEST CHANGES");
}

#[tokio::test]
async fn without_block_min_worth_lens_findings_block_whatever_their_worth() {
    use tribunal_pipeline::questions::{rank_and_place, rank_prompt, RANKED_BELOW_BLOCKING};
    let fake = FakeAgent::new().answer(
        "question-rank",
        FakeAnswer::Structured(json!({"ranking": [{"id": "1", "worth": 1}]})),
    );
    let mut surviving = vec![result("lens finding ranked one", "correctness", 0)];
    let mut aside = Vec::new();
    let prompt = rank_prompt("acme/web-app", "12", "abc123", &surviving);
    let s = setup();
    let (_, summary) = rank_and_place(&fake, &s, prompt, &mut surviving, &mut aside, None).await;
    assert!(surviving[0]["finding"].get(RANKED_BELOW_BLOCKING).is_none());
    assert_eq!(summary["belowBlocking"], json!(0));
}

#[test]
fn the_ranking_runs_without_questions_only_under_block_min_worth() {
    use tribunal_pipeline::questions::{ranking_setup, QuestionOutcome};
    let lens = setup();
    assert!(ranking_setup(None, Some(&lens), None).is_none());
    assert_eq!(
        ranking_setup(None, Some(&lens), Some(5)).map(|s| s.model.as_str()),
        Some("claude-sonnet-5-5")
    );
    assert!(ranking_setup(None, None, Some(5)).is_none());
    let mut q_setup = setup();
    q_setup.model = "question-stage-model".into();
    let q = QuestionOutcome {
        setup: Some(q_setup),
        ..QuestionOutcome::default()
    };
    assert_eq!(
        ranking_setup(Some(&q), Some(&lens), None).map(|s| s.model.as_str()),
        Some("question-stage-model")
    );
}

#[tokio::test]
async fn a_question_records_the_repo_files_it_read_outside_the_pr() {
    let dir = std::env::temp_dir().join(format!("tribunal-q-outside-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let transcript = dir.join("question_1.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"cd /wt; sed -n 1,40p src/jobs/sync.ts; cat src/jobs/caller.ts src/web/Banner.tsx"}}]}}"#,
            "\n",
        ),
    )
    .unwrap();
    let fake = FakeAgent::new()
        .answer(
            "questions:1",
            FakeAnswer::Structured(json!({"questions": [
                {"file": "src/jobs/sync.ts", "line": 40, "question": "If the provider returns 503, does the job retry?"}
            ]})),
        )
        .answer("question:1", FakeAnswer::Structured(json!({"findings": []})))
        .transcript("question:1", &transcript);
    let s = setup();
    let prompts = ["LENS ONE PROMPT".to_owned()];
    let files = [None];
    let in_scope = ["src/jobs/sync.ts".to_owned()];
    let repo = tribunal_pipeline::coverage_report::RepoFiles::new(
        "/wt",
        [
            "src/jobs/sync.ts",
            "src/jobs/caller.ts",
            "src/web/Banner.tsx",
        ]
        .map(String::from)
        .into(),
        &[
            "src/jobs/sync.ts".to_owned(),
            "src/web/Banner.tsx".to_owned(),
        ],
    );
    let schema = schemas::findings();
    let inputs = |repo_files| QuestionInputs {
        lens_setup: &s,
        answer_model: "claude-haiku-5-5",
        samples: 1,
        lens_prompts: &prompts,
        lens_files: &files,
        lens_schema: &schema,
        generator_prompt: GENERATOR_PROMPT.to_owned(),
        pr_files: &in_scope,
        repo_files,
        blast_radius: None,
    };
    let out = question_stage(&fake, &inputs(&repo)).await;
    assert_eq!(out.records[0]["filesRead"], json!(["src/jobs/sync.ts"]));
    assert_eq!(
        out.records[0]["filesReadOutside"],
        json!(["src/jobs/caller.ts"]),
        "a file of the whole PR is not outside it, though this pass's scope left it out"
    );
    let unknown = tribunal_pipeline::coverage_report::RepoFiles::default();
    let out = question_stage(&fake, &inputs(&unknown)).await;
    assert!(out.records[0].get("filesReadOutside").is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}
