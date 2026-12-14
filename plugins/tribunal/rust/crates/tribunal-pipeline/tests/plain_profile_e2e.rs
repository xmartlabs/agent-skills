//! review's rules come from the profile the repository holds at the base
//! branch, read through the compiled `tribunal-test-gh`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tribunal_context::exec::Tools;
use tribunal_context::operator::OperatorEnv;
use tribunal_pipeline::context::Runtime;
use tribunal_pipeline::plain_parts::repo_profile;

const REPO: &str = "acme/widgets";
const RAW: &str = "Accept: application/vnd.github.raw";

/// The recorded `gh` belongs to `tribunal-context`, so a test run of this
/// package alone (`cargo test -p tribunal-pipeline`, or cargo-mutants) does
/// not build it: it is built here once when it is missing, with the profile
/// whose directory this test runs from.
fn test_gh() -> PathBuf {
    static BUILT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BUILT
        .get_or_init(|| {
            let exe = std::env::current_exe().unwrap();
            let dir = exe.parent().and_then(Path::parent).unwrap();
            let gh = dir.join(format!("tribunal-test-gh{}", std::env::consts::EXE_SUFFIX));
            if !gh.exists() {
                let profile = match dir.file_name().and_then(|n| n.to_str()) {
                    Some("debug") | None => "dev",
                    Some(p) => p,
                };
                let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
                let status = std::process::Command::new(cargo)
                    .args([
                        "build",
                        "-p",
                        "tribunal-context",
                        "--bin",
                        "tribunal-test-gh",
                        "--locked",
                        "--profile",
                        profile,
                    ])
                    .status()
                    .expect("run cargo build for tribunal-test-gh");
                assert!(status.success(), "cargo build tribunal-test-gh: {status}");
                assert!(
                    gh.exists(),
                    "{} is missing after the build (a --target run puts it elsewhere): \
                     build it with the same flags as this test run",
                    gh.display()
                );
            }
            gh
        })
        .clone()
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
    let root = std::env::temp_dir().join(format!("tribunal-profile-{name}-{}", std::process::id()));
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

async fn profile(name: &str, calls: Vec<Value>, base: &str) -> (Option<Value>, Vec<String>) {
    let (rt, _scratch) = runtime(name, calls);
    let mut logs = Vec::new();
    let p = repo_profile(&rt, REPO, base, &mut logs).await;
    (p, logs)
}

#[tokio::test]
async fn the_profile_is_read_at_the_base_branch() {
    let (p, logs) = profile(
        "named",
        vec![contents(
            ".claude/review-profile.json",
            r#"{"riskPaths": ["auth"]}"#,
            0,
        )],
        "main",
    )
    .await;
    assert_eq!(p, Some(json!({"riskPaths": ["auth"]})));
    assert!(logs.is_empty(), "{logs:?}");
}

#[tokio::test]
async fn no_profile_is_logged_as_missing() {
    let (p, logs) = profile(
        "none",
        vec![contents(".claude/review-profile.json", "", 1)],
        "main",
    )
    .await;
    assert_eq!(p, None);
    assert_eq!(
        logs,
        ["Review profile: no .claude/review-profile.json at the base branch"]
    );
}

#[tokio::test]
async fn a_profile_that_cannot_be_read_is_not_called_missing() {
    let mut failing = contents(".claude/review-profile.json", "", 1);
    failing["stderr"] = json!("gh: API rate limit exceeded (HTTP 403)");
    let (p, logs) = profile("unreadable", vec![failing], "main").await;
    assert_eq!(p, None);
    assert_eq!(
        logs,
        ["Review profile: cannot read .claude/review-profile.json at main: gh: API rate limit exceeded (HTTP 403)"]
    );
}

#[tokio::test]
async fn the_base_branch_is_encoded_in_the_query() {
    let (p, _) = profile(
        "encoded",
        vec![contents_at(
            ".claude/review-profile.json",
            "release/1.0%2Bfix%23a",
            r#"{"riskPaths": ["auth"]}"#,
            0,
        )],
        "release/1.0+fix#a",
    )
    .await;
    assert!(p.is_some());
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
