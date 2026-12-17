//! `plain_parts::review` from the fetch to the report, with the compiled
//! `tribunal-test-gh` answering `gh` (and cloning from a bare repo) and a
//! scripted agent answering for each part.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use tribunal_agent::{Agent, DispatchRequest, DispatchResult, Exit, FakeAgent, FakeAnswer};
use tribunal_context::exec::Tools;
use tribunal_context::operator::OperatorEnv;
use tribunal_pipeline::context::Runtime;
use tribunal_pipeline::plain_parts::{review, PlainArgs, EFFORT, MODEL};
use tribunal_pipeline::plain_rereview::Prior;

mod common;
use common::test_gh;

const REPO: &str = "acme/widgets";
const PR: &str = "7";
const BASE: &str = "b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0";
const VIEW_FIELDS: &str =
    "title,body,author,baseRefName,baseRefOid,headRefName,headRefOid,files,additions,deletions,reviews";
const RAW: &str = "Accept: application/vnd.github.raw";
const ROLES: &str = ".[] | [.user.login, .author_association] | @tsv";

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=dev", "-c", "user.email=dev@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn rec(args: &[&str], stdout: &str, stderr: &str, code: i32) -> Value {
    json!({"args": args, "stdout": stdout, "stderr": stderr, "code": code})
}

/// The text of a new file of `n` lines, and its diff.
fn new_file(path: &str, n: usize) -> (String, String) {
    let text: String = (0..n)
        .map(|i| format!("export const v{i} = {i};\n"))
        .collect();
    let mut diff = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{n} @@\n"
    );
    for l in text.lines() {
        diff.push('+');
        diff.push_str(l);
        diff.push('\n');
    }
    (text, diff)
}

struct Setup {
    rt: Runtime,
    head: String,
    tmp: PathBuf,
    _scratch: Scratch,
}

/// A bare repo whose `main` holds `files` (path, line count), and the `gh`
/// answers a review of pull request 7 over them reads.
fn setup(name: &str, files: &[(&str, usize)]) -> Setup {
    setup_with_profile(name, files, None)
}

/// [`setup`], with `profile` as the `.claude/review-profile.json` the base
/// branch holds (none when `None`).
fn setup_with_profile(name: &str, files: &[(&str, usize)], profile_json: Option<&str>) -> Setup {
    let root =
        std::env::temp_dir().join(format!("tribunal-plain-e2e-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let work = root.join("work");
    let tmp = root.join("tmp");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    let scratch = Scratch(root.clone());

    git(&work, &["init", "-q", "-b", "main"]);
    let mut diff = String::new();
    for (path, n) in files {
        let (text, d) = new_file(path, *n);
        let full = work.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
        diff.push_str(&d);
    }
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "widgets"]);
    let head = git(&work, &["rev-parse", "HEAD"]);
    let bare = root.join("bare.git");
    git(
        &root,
        &[
            "clone",
            "-q",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );

    let view = json!({
        "title": "Add the widget values",
        "body": "Adds the values.",
        "author": {"login": "alice"},
        "baseRefName": "main",
        "baseRefOid": BASE,
        "headRefName": "feature/values",
        "headRefOid": head,
        "files": files.iter().map(|(p, n)| json!({"path": p, "additions": n, "deletions": 0})).collect::<Vec<_>>(),
        "additions": files.iter().map(|(_, n)| n).sum::<usize>(),
        "deletions": 0,
        "reviews": [],
    });
    let thread = json!([[
        {"user": {"login": "dev"}, "body": "Please keep the values sorted.", "created_at": "2026-10-02T08:00:00Z"},
        {"user": {"login": "eve"}, "body": "Looks fine to me.", "created_at": "2026-10-03T08:00:00Z"},
    ]]);
    let profile = format!("repos/{REPO}/contents/.claude/review-profile.json?ref=main");
    let calls = vec![
        rec(
            &["pr", "view", PR, "--repo", REPO, "--json", VIEW_FIELDS],
            &view.to_string(),
            "",
            0,
        ),
        rec(
            &[
                "api",
                "--paginate",
                "--slurp",
                &format!("repos/{REPO}/pulls/{PR}/comments"),
            ],
            "[[]]",
            "",
            0,
        ),
        rec(
            &[
                "api",
                "--paginate",
                "--slurp",
                &format!("repos/{REPO}/issues/{PR}/comments"),
            ],
            &thread.to_string(),
            "",
            0,
        ),
        rec(&["api", "user", "--jq", ".login"], "dev\n", "", 0),
        rec(&["pr", "diff", PR, "--repo", REPO], &diff, "", 0),
        match profile_json {
            Some(text) => rec(&["api", "-H", RAW, &profile], text, "", 0),
            None => rec(
                &["api", "-H", RAW, &profile],
                "",
                "gh: Not Found (HTTP 404)",
                1,
            ),
        },
        // The roles: one page read, one that fails with output a reader must
        // not trust, and one that is empty.
        rec(
            &[
                "api",
                "--paginate",
                &format!("repos/{REPO}/pulls/{PR}/reviews"),
                "--jq",
                ROLES,
            ],
            "dev\tMEMBER\n",
            "",
            0,
        ),
        rec(
            &[
                "api",
                "--paginate",
                &format!("repos/{REPO}/pulls/{PR}/comments"),
                "--jq",
                ROLES,
            ],
            "eve\tOWNER\n",
            "gh: boom",
            1,
        ),
        rec(
            &[
                "api",
                "--paginate",
                &format!("repos/{REPO}/issues/{PR}/comments"),
                "--jq",
                ROLES,
            ],
            "",
            "",
            0,
        ),
    ];
    let recordings = root.join("gh.json");
    std::fs::write(&recordings, json!({ "calls": calls }).to_string()).unwrap();
    let rt = Runtime {
        plugin_root: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."),
        tmpdir: tmp.to_string_lossy().into_owned(),
        tools: Tools {
            gh: test_gh().to_string_lossy().into_owned(),
            git: "git".into(),
            env: vec![
                (OsString::from("TRIBUNAL_TEST_GH"), OsString::new()),
                (OsString::from("GH_RECORDINGS"), recordings.into_os_string()),
                (OsString::from("GH_BARE"), bare.into_os_string()),
                (
                    OsString::from("GH_CALL_LOG"),
                    root.join("calls.log").into_os_string(),
                ),
            ],
            ..Tools::default()
        },
        operator: OperatorEnv {
            review_harness_config: None,
            home: root.to_string_lossy().into_owned(),
            cwd: root.clone(),
        },
        data_dir: root.join("data"),
    };
    Setup {
        rt,
        head,
        tmp,
        _scratch: scratch,
    }
}

fn args(prior: Option<Prior>) -> PlainArgs {
    PlainArgs {
        pr: PR.into(),
        repo: REPO.into(),
        head_sha: String::new(),
        thread_before: String::new(),
        model: MODEL.into(),
        effort: EFFORT.into(),
        concurrency: 2,
        node_modules: None,
        prior,
        local: None,
    }
}

fn finding(file: &str) -> Value {
    json!({"file": file, "line": 3, "title": "Off by one", "severity": "important",
           "description": "The value is one too high.", "evidence": "export const v2 = 2;"})
}

/// What a reviewer's checkout held when the reviewer started.
#[derive(Debug, PartialEq)]
struct Seen {
    cwd: PathBuf,
    head: String,
    files: Vec<String>,
}

/// The scripted agent, plus a look at the checkout each reviewer is given
/// while it still exists: the run removes it before `review` returns.
struct Inspecting {
    inner: FakeAgent,
    seen: std::sync::Mutex<Vec<Seen>>,
}

impl Inspecting {
    fn new(inner: FakeAgent) -> Self {
        Self {
            inner,
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl Agent for Inspecting {
    async fn run(&self, req: &DispatchRequest) -> DispatchResult {
        let mut files: Vec<String> = git(&req.cwd, &["ls-files"])
            .lines()
            .map(str::to_owned)
            .collect();
        files.sort();
        let seen = Seen {
            cwd: req.cwd.clone(),
            head: git(&req.cwd, &["rev-parse", "HEAD"]),
            files,
        };
        self.seen.lock().unwrap().push(seen);
        self.inner.run(req).await
    }
}

/// Checks each reviewer ran in a clone of the head commit made in the run's
/// temp dir, and that the clone is gone.
fn check_checkouts(seen: &[Seen], s: &Setup, files: &[&str]) {
    let tmp = s.tmp.canonicalize().unwrap();
    for v in seen {
        assert_eq!(
            v.cwd.parent().unwrap().canonicalize().unwrap(),
            tmp,
            "{v:?}"
        );
        assert_eq!(v.head, s.head, "{v:?}");
        assert_eq!(v.files, files, "{v:?}");
        assert!(!v.cwd.exists(), "{} is left behind", v.cwd.display());
    }
}

/// Whatever a run leaves in the temp dir besides the diffs: the checkout must
/// be gone.
fn left_checkouts(tmp: &Path) -> Vec<String> {
    std::fs::read_dir(tmp)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("peer-review-wt-"))
        .collect()
}

#[tokio::test]
async fn a_split_review_runs_each_part_and_keeps_a_failed_one_apart() {
    let s = setup("split", &[("src/a.ts", 700), ("src/b.ts", 700)]);
    let agent = Inspecting::new(
        FakeAgent::new()
            .answer(
                "part:1",
                FakeAnswer::Structured(json!({"findings": [finding("src/a.ts")]})),
            )
            .answer("part:2", FakeAnswer::Exit(Exit::Code(1))),
    );
    let prior = Prior {
        sha: s.head.clone(),
        findings: Vec::new(),
    };
    let mut logs = Vec::new();
    let run = review(&agent, &s.rt, &args(Some(prior)), &mut logs)
        .await
        .unwrap_or_else(|e| panic!("{e}\n{logs:#?}"));

    assert_eq!(run["parts"], json!([["src/a.ts"], ["src/b.ts"]]));
    assert_eq!(run["headSha"], json!(s.head));
    assert_eq!(run["findings"].as_array().unwrap().len(), 1);
    assert_eq!(run["findings"][0]["part"], json!(1));
    assert_eq!(run["findings"][0]["file"], json!("src/a.ts"));
    assert_eq!(run["failedParts"].as_array().unwrap().len(), 1);
    assert_eq!(run["failedParts"][0]["part"], json!(2));
    assert_eq!(
        run["dispatches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["label"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["part:1", "part:2"]
    );
    // A re-review waits for every part to answer.
    assert!(run["rereview"].is_null());

    let seen = agent.seen();
    assert_eq!(seen.len(), 2);
    check_checkouts(&seen, &s, &["src/a.ts", "src/b.ts"]);
    let calls = agent.inner.calls();
    assert_eq!(calls.len(), 2);
    for (call, (own, other)) in calls
        .iter()
        .zip([("src/a.ts", "src/b.ts"), ("src/b.ts", "src/a.ts")])
    {
        let p = &call.prompt;
        assert!(p.contains("split in 2 parts"), "{p}");
        assert!(p.ends_with(&format!("cause.\n{own}")), "{p}");
        let diff_at = p
            .lines()
            .find_map(|l| l.split("whose diff is in ").nth(1))
            .and_then(|rest| rest.split(". Read any other code").next())
            .unwrap();
        let part = std::fs::read_to_string(diff_at).unwrap();
        assert!(part.contains(&format!("+++ b/{own}")));
        assert!(!part.contains(&format!("+++ b/{other}")));
        // The thread names the maintainers the role pages that answered gave.
        assert!(
            p.contains("dev (maintainer): Please keep the values sorted."),
            "{p}"
        );
        assert!(p.contains("] eve: Looks fine to me."), "{p}");
    }
    assert!(
        left_checkouts(&s.tmp).is_empty(),
        "{:?}",
        left_checkouts(&s.tmp)
    );
}

#[tokio::test]
async fn a_small_review_is_one_part_and_re_reviews_its_prior() {
    let s = setup("single", &[("src/a.ts", 40)]);
    let agent = Inspecting::new(FakeAgent::new().answer(
        "part:1",
        FakeAnswer::Structured(json!({"findings": [finding("src/a.ts")]})),
    ));
    let prior = Prior {
        sha: s.head.clone(),
        findings: Vec::new(),
    };
    let mut logs = Vec::new();
    let run = review(&agent, &s.rt, &args(Some(prior)), &mut logs)
        .await
        .unwrap_or_else(|e| panic!("{e}\n{logs:#?}"));

    assert_eq!(run["parts"], json!([["src/a.ts"]]));
    assert_eq!(run["findings"].as_array().unwrap().len(), 1);
    assert!(run["failedParts"].as_array().unwrap().is_empty());
    assert_eq!(run["rereview"]["priorSha"], json!(s.head));
    check_checkouts(&agent.seen(), &s, &["src/a.ts"]);
    let calls = agent.inner.calls();
    assert_eq!(calls.len(), 1);
    let p = &calls[0].prompt;
    assert!(!p.contains("split in"), "{p}");
    assert!(
        p.contains("dev (maintainer): Please keep the values sorted."),
        "{p}"
    );
    assert!(p.contains("] eve: Looks fine to me."), "{p}");
    assert!(
        left_checkouts(&s.tmp).is_empty(),
        "{:?}",
        left_checkouts(&s.tmp)
    );
}

/// A pull request that only touches a folder named `generated` is left out
/// whole: no reviewer runs, and the report and `needsHuman` say nothing was
/// reviewed instead of "nothing blocks", with no `riskPaths` in the profile.
#[tokio::test]
async fn a_pull_request_of_generated_files_only_says_nothing_was_reviewed() {
    let s = setup(
        "generated-only",
        &[("infra/stacks/prod/generated/aws/database.tf", 9)],
    );
    let agent = Inspecting::new(FakeAgent::new());
    let mut logs = Vec::new();
    let run = review(&agent, &s.rt, &args(None), &mut logs)
        .await
        .unwrap_or_else(|e| panic!("{e}\n{logs:#?}"));

    assert_eq!(run["parts"], json!([]));
    assert!(agent.inner.calls().is_empty());
    assert!(
        run["costUsd"].as_f64().unwrap().is_sign_positive(),
        "{}",
        run["costUsd"]
    );
    assert!(tribunal_pipeline::plain_report::footer(&run).contains("US$0.00"));
    assert_eq!(run["verdict"], json!("COMMENT"));
    let report = run["report"].as_str().unwrap();
    assert!(
        report.contains("**Verdict: nothing was reviewed.**"),
        "{report}"
    );
    assert!(!report.contains("nothing blocks"), "{report}");
    assert_eq!(run["needsHuman"]["raised"], json!(true));
    assert_eq!(
        run["needsHuman"]["reasons"][0]["signal"],
        json!("nothing-reviewed")
    );
    assert_eq!(
        run["leftOut"]["files"],
        json!(["infra/stacks/prod/generated/aws/database.tf"])
    );
}

/// The same pull request, with the base profile listing that folder under
/// `reviewPaths`: the file is reviewed like any other.
#[tokio::test]
async fn review_paths_in_the_base_profile_bring_generated_files_back() {
    let s = setup_with_profile(
        "review-paths",
        &[("infra/stacks/prod/generated/aws/database.tf", 9)],
        Some(r#"{"reviewPaths": ["^infra/stacks/[^/]+/generated/"]}"#),
    );
    let agent = Inspecting::new(
        FakeAgent::new().answer("part:1", FakeAnswer::Structured(json!({"findings": []}))),
    );
    let mut logs = Vec::new();
    let run = review(&agent, &s.rt, &args(None), &mut logs)
        .await
        .unwrap_or_else(|e| panic!("{e}\n{logs:#?}"));

    assert_eq!(
        run["parts"],
        json!([["infra/stacks/prod/generated/aws/database.tf"]])
    );
    assert_eq!(agent.inner.calls().len(), 1);
    assert_eq!(run["leftOut"]["files"], json!([]));
    assert_eq!(run["needsHuman"], Value::Null);
    assert!(run["report"].as_str().unwrap().contains("nothing blocks"));
    assert!(
        logs.iter()
            .any(|l| l.starts_with("Review paths: 1 file(s) that look generated are reviewed")),
        "{logs:#?}"
    );
}

/// `--local`: a repository with no remote and no `gh`, two commits on top of
/// the base, a modified file and a new untracked one. The reviewer gets a
/// checkout of the snapshot with all of it, the prompt names no pull
/// request, the profile is read at the base, and nothing is left behind.
#[tokio::test]
async fn a_local_review_runs_on_the_work_tree_without_github() {
    let root = std::env::temp_dir().join(format!("tribunal-local-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let scratch = Scratch(root.clone());
    let repo = root.join("widgets");
    let tmp = root.join("tmp");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    let repo = if cfg!(windows) {
        repo
    } else {
        repo.canonicalize().unwrap()
    };
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("src/a.ts"), "export const v0 = 0;\n").unwrap();
    std::fs::write(
        repo.join(".claude/review-profile.json"),
        json!({"riskPaths": ["src/auth/"]}).to_string(),
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "Start"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("src/a.ts"), "export const v0 = 1;\n").unwrap();
    git(&repo, &["commit", "-qam", "Bump a\n\nThe reason for it."]);
    std::fs::create_dir_all(repo.join("src/auth")).unwrap();
    std::fs::write(repo.join("src/auth/login.ts"), "export const v2 = 2;\n").unwrap();
    let status_before = git(&repo, &["status", "--porcelain"]);

    let rt = Runtime {
        plugin_root: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."),
        tmpdir: tmp.to_string_lossy().into_owned(),
        tools: Tools {
            gh: root.join("no-gh-here").to_string_lossy().into_owned(),
            git: "git".into(),
            ..Tools::default()
        },
        operator: OperatorEnv {
            review_harness_config: None,
            home: root.to_string_lossy().into_owned(),
            cwd: repo.join("src"),
        },
        data_dir: root.join("data"),
    };
    let mut a = args(None);
    a.pr = tribunal_context::local_context::LOCAL_PR.into();
    a.repo = "widgets".into();
    a.local = Some(tribunal_pipeline::plain_parts::LocalArgs {
        base: base.clone(),
        title: None,
    });
    let agent = Inspecting::new(FakeAgent::new().answer(
        "part:1",
        FakeAnswer::Structured(json!({"findings": [finding("src/auth/login.ts")]})),
    ));
    let mut logs = Vec::new();
    let run = review(&agent, &rt, &a, &mut logs).await.unwrap();

    let seen = agent.seen();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].files.contains(&"src/auth/login.ts".to_owned()),
        "{seen:?}"
    );
    assert_ne!(seen[0].head, git(&repo, &["rev-parse", "HEAD"]));
    assert_eq!(seen[0].head, run["headSha"].as_str().unwrap());
    assert!(!seen[0].cwd.exists(), "the checkout is left behind");
    assert!(left_checkouts(&tmp).is_empty());

    let prompt = agent.inner.calls()[0].prompt.clone();
    assert!(
        prompt.starts_with("You are reviewing a change to widgets that has no pull request yet."),
        "{prompt}"
    );
    assert!(!prompt.contains("pull request #"), "{prompt}");
    assert!(prompt.contains("Title: Bump a\n"), "{prompt}");
    assert!(prompt.contains("The reason for it."), "{prompt}");
    assert!(!prompt.contains("Discussion so far"), "{prompt}");
    assert_eq!(prompt.matches("pull request").count(), 1, "{prompt}");

    assert_eq!(run["pr"], "local");
    assert_eq!(run["local"]["baseSha"], base.as_str());
    assert_eq!(run["local"]["uncommitted"], true);
    assert_eq!(run["needsHuman"]["raised"], true, "{logs:?}");
    assert!(run["report"]
        .as_str()
        .unwrap()
        .starts_with("## Review: local change, Bump a\n"));
    assert_eq!(git(&repo, &["status", "--porcelain"]), status_before);
    drop(scratch);
}
