//! review's rules come from the profile the repository holds at the base
//! branch, read through the compiled `tribunal-test-gh`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tribunal_context::exec::Tools;
use tribunal_context::operator::OperatorEnv;
use tribunal_pipeline::context::Runtime;
use tribunal_pipeline::plain_parts::{repo_profile, repo_rules};

const REPO: &str = "acme/widgets";
const RAW: &str = "Accept: application/vnd.github.raw";

fn test_gh() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.parent()
        .and_then(Path::parent)
        .unwrap()
        .join(format!("tribunal-test-gh{}", std::env::consts::EXE_SUFFIX))
}

fn contents(path: &str, stdout: &str, code: i32) -> Value {
    contents_at(path, "main", stdout, code)
}

fn contents_at(path: &str, git_ref: &str, stdout: &str, code: i32) -> Value {
    let api = format!("repos/{REPO}/contents/{path}?ref={git_ref}");
    json!({"args": ["api", "-H", RAW, api], "stdout": stdout,
           "stderr": if code == 0 { "" } else { "gh: Not Found (HTTP 404)" }, "code": code})
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn runtime(name: &str, calls: Vec<Value>) -> (Runtime, Scratch) {
    let root = std::env::temp_dir().join(format!("tribunal-rules-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let scratch = Scratch(root.clone());
    let recordings = root.join("gh.json");
    std::fs::write(&recordings, json!({ "calls": calls }).to_string()).unwrap();
    let rt = Runtime {
        plugin_root: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."),
        tmpdir: root.to_string_lossy().into_owned(),
        tools: Tools {
            gh: test_gh().to_string_lossy().into_owned(),
            env: vec![
                (OsString::from("TRIBUNAL_TEST_GH"), OsString::new()),
                (OsString::from("GH_RECORDINGS"), recordings.into_os_string()),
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
    (rt, scratch)
}

async fn rules(name: &str, calls: Vec<Value>, base: &str) -> (String, Vec<String>) {
    let (rt, _scratch) = runtime(name, calls);
    let mut logs = Vec::new();
    let profile = repo_profile(&rt, REPO, base, &mut logs).await;
    let text = repo_rules(&rt, REPO, base, profile.as_ref(), &mut logs).await;
    (text, logs)
}

#[tokio::test]
async fn the_rules_the_profile_names_are_read_at_the_base_branch() {
    let (text, logs) = rules(
        "named",
        vec![
            contents(
                ".claude/review-profile.json",
                r#"{"projectRules": ".claude/review-rules.md"}"#,
                0,
            ),
            contents(".claude/review-rules.md", "Never log a token.\n", 0),
        ],
        "main",
    )
    .await;
    assert_eq!(text, "Never log a token.\n");
    assert_eq!(logs, ["Review rules: .claude/review-rules.md at main"]);
}

#[tokio::test]
async fn no_profile_and_no_default_file_means_no_rules() {
    let (text, logs) = rules(
        "none",
        vec![
            contents(".claude/review-profile.json", "", 1),
            contents(".claude/review-rules.md", "", 1),
        ],
        "main",
    )
    .await;
    assert_eq!(text, "");
    assert_eq!(
        logs,
        [
            "Review profile: no .claude/review-profile.json at the base branch",
            "Review rules: no projectRules in a profile and no .claude/review-rules.md at main",
        ]
    );
}

#[tokio::test]
async fn without_projectrules_the_default_file_is_read_at_the_base_branch() {
    let (text, logs) = rules(
        "default",
        vec![
            contents(".claude/review-profile.json", "", 1),
            contents(".claude/review-rules.md", "Never log a token.\n", 0),
        ],
        "main",
    )
    .await;
    assert_eq!(text, "Never log a token.\n");
    assert_eq!(
        logs,
        [
            "Review profile: no .claude/review-profile.json at the base branch",
            "Review rules: .claude/review-rules.md at main",
        ]
    );
    let (text, logs) = rules(
        "unnamed",
        vec![
            contents(
                ".claude/review-profile.json",
                r#"{"riskPaths": ["auth"]}"#,
                0,
            ),
            contents(".claude/review-rules.md", "Use tabs.", 0),
        ],
        "main",
    )
    .await;
    assert_eq!(text, "Use tabs.");
    assert_eq!(logs, ["Review rules: .claude/review-rules.md at main"]);
}

#[tokio::test]
async fn a_rules_path_outside_the_repository_is_not_read() {
    let (text, logs) = rules(
        "escape",
        vec![contents(
            ".claude/review-profile.json",
            r#"{"projectRules": "../secrets.md"}"#,
            0,
        )],
        "main",
    )
    .await;
    assert_eq!(text, "");
    assert_eq!(
        logs,
        ["Review rules: ../secrets.md is not a path inside the repository; ignored"]
    );
}

#[tokio::test]
async fn a_profile_that_cannot_be_read_is_not_called_missing() {
    let mut failing = contents(".claude/review-profile.json", "", 1);
    failing["stderr"] = json!("gh: API rate limit exceeded (HTTP 403)");
    let (text, logs) = rules(
        "unreadable",
        vec![failing, contents(".claude/review-rules.md", "", 1)],
        "main",
    )
    .await;
    assert_eq!(text, "");
    assert_eq!(
        logs[0],
        "Review profile: cannot read .claude/review-profile.json at main: gh: API rate limit exceeded (HTTP 403)"
    );
}

#[tokio::test]
async fn the_base_branch_is_encoded_in_the_query() {
    let (text, _) = rules(
        "encoded",
        vec![
            contents_at(
                ".claude/review-profile.json",
                "release/1.0%2Bfix%23a",
                r#"{"projectRules": "docs/rules.md"}"#,
                0,
            ),
            contents_at("docs/rules.md", "release/1.0%2Bfix%23a", "Use tabs.", 0),
        ],
        "release/1.0+fix#a",
    )
    .await;
    assert_eq!(text, "Use tabs.");
}

#[tokio::test]
async fn risk_paths_come_from_the_profile_at_the_base_branch() {
    let (rt, _scratch) = runtime(
        "risk",
        vec![contents_at(
            ".claude/review-profile.json",
            "release",
            r#"{"riskPaths": [{"focus": "security", "pattern": "auth"}]}"#,
            0,
        )],
    );
    let mut logs = Vec::new();
    let profile = repo_profile(&rt, REPO, "release", &mut logs).await;
    let paths = tribunal_pipeline::needs_human::risk_paths(profile.as_ref(), &mut logs);
    assert!(logs.is_empty(), "{logs:?}");
    let nh = tribunal_pipeline::needs_human::assess(&paths, &["src/auth/jwt.ts".to_owned()], None);
    assert_eq!(nh["raised"], true);
    assert_eq!(nh["reasons"][0]["signal"], "risk-path-touched");
}
