//! Crossing to another repo with the conventions token: anchor checks, and the
//! checkouts the reviewers read those repos from.

mod common;
use common::*;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use tribunal_context::anchor_checkouts::{clone_anchors, note};
use tribunal_context::exec::{ConventionsToken, Tools};
use tribunal_context::resolve_verified_anchors;

fn tokens(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn job_tools(name: &str, calls: Vec<Value>, conventions: &str) -> (Tools, PathBuf, PathBuf) {
    let dir = scratch(name);
    let mut t = tools(&recordings(&dir, calls));
    let log = dir.join("tokens.jsonl");
    t.env.push(("GH_TOKEN".into(), "main-token".into()));
    t.env.push(("GH_TOKEN_LOG".into(), log.clone().into()));
    t.conventions = ConventionsToken::new(conventions);
    (t, log, dir)
}

fn raw(endpoint: &str, text: &str) -> Value {
    call(
        &["api", "-H", "Accept: application/vnd.github.raw", endpoint],
        text,
        0,
    )
}

async fn resolve(t: &Tools, dir: &Path) -> Value {
    let payload = json!({"findings": [
        {"verifiedBy": [{"file": "src/own.ts", "line": 1, "quote": "own line"}]},
        {"verifiedBy": [{"file": "api/src/route.ts", "line": 1, "quote": "route line"}]},
    ]})
    .to_string();
    std::fs::write(dir.join("payload.json"), &payload).unwrap();
    resolve_verified_anchors::run(
        &[
            "-",
            "abc",
            "--repo",
            "acme/web-app",
            "--cross-repo",
            "acme/api@main",
        ],
        &payload,
        t,
    )
    .await
    .unwrap()
}

fn anchor_calls() -> Vec<Value> {
    vec![
        raw(
            "repos/acme/web-app/contents/src/own.ts?ref=abc",
            "own line\n",
        ),
        raw(
            "repos/acme/api/contents/src/route.ts?ref=main",
            "route line\n",
        ),
    ]
}

#[tokio::test]
async fn a_cross_repo_anchor_uses_the_conventions_token_and_a_local_one_does_not() {
    let (t, log, dir) = job_tools("anchor-routes", anchor_calls(), "docs-token");
    resolve(&t, &dir).await;
    let calls = tokens(&log);
    assert_eq!(calls.len(), 2, "{calls:?}");
    for c in &calls {
        let args = c["args"].to_string();
        let want = if args.contains("repos/acme/api/") {
            "docs-token"
        } else {
            "main-token"
        };
        assert_eq!(c["token"], want, "{args}");
    }
}

#[tokio::test]
async fn without_a_token_anchor_results_are_unchanged_and_use_the_main_token() {
    let (t, log, dir) = job_tools("anchor-none", anchor_calls(), "");
    let without = resolve(&t, &dir).await;
    assert!(tokens(&log).iter().all(|c| c["token"] == "main-token"));
    assert!(
        !without.to_string().contains("conventions token"),
        "{without}"
    );
}

/// A bare repo with one commit on `main`, what `gh repo clone` copies here.
fn bare_repo(root: &Path) -> (PathBuf, String) {
    let git = |dir: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let work = root.join("work");
    std::fs::create_dir_all(work.join("src")).unwrap();
    git(&work, &["init", "--quiet", "-b", "main"]);
    std::fs::write(work.join("src/route.ts"), "route line\n").unwrap();
    git(&work, &["add", "."]);
    git(
        &work,
        &[
            "-c",
            "user.name=dev",
            "-c",
            "user.email=dev@example.com",
            "commit",
            "--quiet",
            "-m",
            "x",
        ],
    );
    let sha = git(&work, &["rev-parse", "HEAD"]).trim().to_owned();
    let bare = root.join("bare.git");
    git(root, &["clone", "--quiet", "--bare", "work", "bare.git"]);
    (bare, sha)
}

#[tokio::test]
async fn an_anchor_is_cloned_at_its_ref_with_the_conventions_token_only() {
    let (mut t, log, dir) = job_tools("anchor-clone", vec![], "sentinel-docs-token");
    let (bare, sha) = bare_repo(&dir);
    t.env.push(("GH_BARE".into(), bare.into()));
    let base = dir.join("private/anchors");
    let profile = json!({"crossRepoAnchors": [
        {"repo": "acme/api", "ref": "main"},
        {"repo": "ACME/web-app", "ref": "main"},
    ]});
    let got = clone_anchors(&t, &profile, "acme/web-app", &base, None).await;
    assert!(got.warnings.is_empty(), "{:?}", got.warnings);
    assert_eq!(got.checkouts.len(), 1, "the reviewed repo is not cloned");
    let c = &got.checkouts[0];
    assert_eq!(
        (c.repo.as_str(), c.sha.as_str()),
        ("acme/api", sha.as_str())
    );
    assert_eq!(
        std::fs::read_to_string(base.join("api/src/route.ts")).unwrap(),
        "route line\n"
    );
    let calls = tokens(&log);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["token"], "sentinel-docs-token");
    assert_eq!(
        calls[0]["args"][2], "https://github.com/acme/api",
        "HTTPS, so `git_protocol: ssh` cannot swap the token for the operator's key"
    );
    let text = note(&got.checkouts);
    assert!(text.starts_with("CROSS-REPO CHECKOUTS:"), "{text}");
    assert!(
        text.contains(&format!(
            "acme/api@main ({sha}) at {}",
            base.join("api").display()
        )),
        "{text}"
    );
    assert!(!text.contains("sentinel-docs-token"));
}

#[tokio::test]
async fn an_anchor_that_cannot_be_cloned_warns_and_the_rest_go_on() {
    let (t, _, dir) = job_tools("anchor-fail", vec![], "sentinel-docs-token");
    let profile = json!({"crossRepoAnchors": [
        {"repo": "acme/api", "ref": "main"},
        {"repo": "--flag/x", "ref": "main"},
        {"repo": "acme/ok", "ref": "--upload-pack=x"},
    ]});
    let got = clone_anchors(&t, &profile, "acme/web-app", &dir.join("anchors"), None).await;
    assert!(got.checkouts.is_empty());
    assert_eq!(got.warnings.len(), 3, "{:?}", got.warnings);
    assert!(
        got.warnings[0].contains("conventions token"),
        "{:?}",
        got.warnings
    );
    assert!(
        got.warnings[1].contains("not a plain owner/name"),
        "{:?}",
        got.warnings
    );
    assert!(!format!("{:?}", got.warnings).contains("sentinel-docs-token"));
}

#[tokio::test]
async fn without_a_token_nothing_is_cloned() {
    let (t, log, dir) = job_tools("anchor-off", vec![], "");
    let base = dir.join("anchors");
    let profile = json!({"crossRepoAnchors": [{"repo": "acme/api", "ref": "main"}]});
    let got = clone_anchors(&t, &profile, "acme/web-app", &base, None).await;
    assert!(got.checkouts.is_empty() && got.warnings.is_empty());
    assert!(!base.exists());
    assert!(tokens(&log).is_empty());
    assert_eq!(note(&got.checkouts), "");
}

/// A bare repo whose `main` has one commit per `(date, file content)`, each
/// committed at that date, oldest first. Returns the shas in the same order.
fn dated_bare_repo(root: &Path, commits: &[(&str, &str)]) -> (PathBuf, Vec<String>) {
    let git = |dir: &Path, args: &[&str], date: Option<&str>| {
        let mut cmd = Command::new("git");
        cmd.current_dir(dir).args(args);
        if let Some(d) = date {
            cmd.env("GIT_AUTHOR_DATE", d).env("GIT_COMMITTER_DATE", d);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let work = root.join("work");
    std::fs::create_dir_all(work.join("src")).unwrap();
    git(&work, &["init", "--quiet", "-b", "main"], None);
    let mut shas = Vec::new();
    for (date, content) in commits {
        std::fs::write(work.join("src/route.ts"), content).unwrap();
        git(&work, &["add", "."], None);
        git(
            &work,
            &[
                "-c",
                "user.name=dev",
                "-c",
                "user.email=dev@example.com",
                "commit",
                "--quiet",
                "-m",
                content,
            ],
            Some(date),
        );
        shas.push(git(&work, &["rev-parse", "HEAD"], None).trim().to_owned());
    }
    let bare = root.join("bare.git");
    git(
        root,
        &["clone", "--quiet", "--bare", "work", "bare.git"],
        None,
    );
    (bare, shas)
}

const HISTORY: &[(&str, &str)] = &[
    ("2026-01-10T12:00:00Z", "january\n"),
    ("2026-03-10T12:00:00Z", "march\n"),
    ("2026-05-10T12:00:00Z", "may\n"),
];

#[tokio::test]
async fn a_pinned_run_checks_an_anchor_out_at_its_last_commit_before_the_pin_date() {
    let (mut t, _, dir) = job_tools("anchor-at-date", vec![], "sentinel-docs-token");
    let (bare, shas) = dated_bare_repo(&dir, HISTORY);
    t.env.push(("GH_BARE".into(), bare.into()));
    let base = dir.join("private/anchors");
    let profile = json!({"crossRepoAnchors": [{"repo": "acme/api", "ref": "main"}]});
    let got = clone_anchors(
        &t,
        &profile,
        "acme/web-app",
        &base,
        Some("2026-04-01T00:00:00Z"),
    )
    .await;
    assert!(got.warnings.is_empty(), "{:?}", got.warnings);
    assert!(got.at_pin_date);
    assert_eq!(got.checkouts.len(), 1);
    assert_eq!(got.checkouts[0].sha, shas[1], "march, not the may tip");
    assert_eq!(
        std::fs::read_to_string(base.join("api/src/route.ts")).unwrap(),
        "march\n"
    );
    let text = note(&got.checkouts);
    assert!(
        text.contains(&format!("acme/api@main ({})", shas[1])),
        "{text}"
    );
}

#[tokio::test]
async fn a_pin_date_after_the_tip_keeps_the_tip() {
    let (mut t, _, dir) = job_tools("anchor-after-tip", vec![], "sentinel-docs-token");
    let (bare, shas) = dated_bare_repo(&dir, HISTORY);
    t.env.push(("GH_BARE".into(), bare.into()));
    let profile = json!({"crossRepoAnchors": [{"repo": "acme/api", "ref": "main"}]});
    let got = clone_anchors(
        &t,
        &profile,
        "acme/web-app",
        &dir.join("anchors"),
        Some("2026-09-01T00:00:00Z"),
    )
    .await;
    assert!(got.warnings.is_empty(), "{:?}", got.warnings);
    assert!(got.at_pin_date);
    assert_eq!(got.checkouts[0].sha, shas[2]);
}

#[tokio::test]
async fn a_pin_date_before_every_commit_falls_back_to_the_tip_with_a_warning() {
    let (mut t, _, dir) = job_tools("anchor-before-all", vec![], "sentinel-docs-token");
    let (bare, shas) = dated_bare_repo(&dir, HISTORY);
    t.env.push(("GH_BARE".into(), bare.into()));
    let profile = json!({"crossRepoAnchors": [{"repo": "acme/api", "ref": "main"}]});
    let got = clone_anchors(
        &t,
        &profile,
        "acme/web-app",
        &dir.join("anchors"),
        Some("2025-06-01T00:00:00Z"),
    )
    .await;
    assert_eq!(got.checkouts.len(), 1, "the run goes on with the tip");
    assert_eq!(got.checkouts[0].sha, shas[2]);
    assert!(!got.at_pin_date);
    assert_eq!(got.warnings.len(), 1, "{:?}", got.warnings);
    assert!(
        got.warnings[0].contains("no commit of main before 2025-06-01T00:00:00Z"),
        "{:?}",
        got.warnings
    );
}

#[tokio::test]
async fn an_unpinned_run_keeps_the_tip() {
    let (mut t, _, dir) = job_tools("anchor-unpinned", vec![], "sentinel-docs-token");
    let (bare, shas) = dated_bare_repo(&dir, HISTORY);
    t.env.push(("GH_BARE".into(), bare.into()));
    let profile = json!({"crossRepoAnchors": [{"repo": "acme/api", "ref": "main"}]});
    let got = clone_anchors(&t, &profile, "acme/web-app", &dir.join("anchors"), None).await;
    assert!(got.warnings.is_empty(), "{:?}", got.warnings);
    assert!(!got.at_pin_date);
    assert_eq!(got.checkouts[0].sha, shas[2]);
}

/// A `git` that logs each call's arguments to `GIT_LOG`, and fails every
/// `--deepen` fetch when `GIT_FAIL_DEEPEN` is set.
fn logging_git(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("git-logging");
    std::fs::write(
        &path,
        "#!/bin/sh\necho \"$*\" >> \"$GIT_LOG\"\nif [ -n \"$GIT_FAIL_DEEPEN\" ]; then case \"$*\" in *--deepen*) exit 1;; esac; fi\nexec git \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn deepen_calls(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("--deepen"))
        .count()
}

#[tokio::test]
async fn the_deepening_stops_once_the_clone_holds_the_whole_history() {
    let (mut t, _, dir) = job_tools("anchor-deepen-stop", vec![], "sentinel-docs-token");
    let (bare, shas) = dated_bare_repo(&dir, HISTORY);
    t.env.push(("GH_BARE".into(), bare.into()));
    t.git = logging_git(&dir).to_string_lossy().into_owned();
    let log = dir.join("git.log");
    t.env.push(("GIT_LOG".into(), log.clone().into()));
    let profile = json!({"crossRepoAnchors": [{"repo": "acme/api", "ref": "main"}]});
    let got = clone_anchors(
        &t,
        &profile,
        "acme/web-app",
        &dir.join("anchors"),
        Some("2025-06-01T00:00:00Z"),
    )
    .await;
    assert_eq!(got.checkouts[0].sha, shas[2]);
    assert_eq!(deepen_calls(&log), 1, "one deepen fetches all 3 commits");
}

#[tokio::test]
async fn the_deepening_stops_when_a_fetch_fails() {
    let (mut t, _, dir) = job_tools("anchor-deepen-fail", vec![], "sentinel-docs-token");
    let (bare, shas) = dated_bare_repo(&dir, HISTORY);
    t.env.push(("GH_BARE".into(), bare.into()));
    t.git = logging_git(&dir).to_string_lossy().into_owned();
    let log = dir.join("git.log");
    t.env.push(("GIT_LOG".into(), log.clone().into()));
    t.env.push(("GIT_FAIL_DEEPEN".into(), "1".into()));
    let profile = json!({"crossRepoAnchors": [{"repo": "acme/api", "ref": "main"}]});
    let got = clone_anchors(
        &t,
        &profile,
        "acme/web-app",
        &dir.join("anchors"),
        Some("2026-04-01T00:00:00Z"),
    )
    .await;
    assert_eq!(got.checkouts[0].sha, shas[2], "the tip, with a warning");
    assert!(!got.at_pin_date);
    assert_eq!(deepen_calls(&log), 1);
}

#[tokio::test]
async fn an_anchor_left_out_means_the_checkouts_are_not_all_at_the_pin_date() {
    let (mut t, _, dir) = job_tools("anchor-one-fails", vec![], "sentinel-docs-token");
    let (bare, _) = dated_bare_repo(&dir, HISTORY);
    t.env.push(("GH_BARE".into(), bare.into()));
    let profile = json!({"crossRepoAnchors": [
        {"repo": "acme/api", "ref": "main"},
        {"repo": "acme/ok", "ref": "--upload-pack=x"},
    ]});
    let got = clone_anchors(
        &t,
        &profile,
        "acme/web-app",
        &dir.join("anchors"),
        Some("2026-04-01T00:00:00Z"),
    )
    .await;
    assert_eq!(got.checkouts.len(), 1);
    assert!(!got.at_pin_date, "{:?}", got.warnings);
}

#[tokio::test]
async fn a_pin_date_that_is_not_a_date_never_reaches_git() {
    let (mut t, _, dir) = job_tools("anchor-null-date", vec![], "sentinel-docs-token");
    let (bare, shas) = dated_bare_repo(&dir, HISTORY);
    t.env.push(("GH_BARE".into(), bare.into()));
    t.git = logging_git(&dir).to_string_lossy().into_owned();
    let log = dir.join("git.log");
    t.env.push(("GIT_LOG".into(), log.clone().into()));
    let profile = json!({"crossRepoAnchors": [{"repo": "acme/api", "ref": "main"}]});
    for bad in ["null", "", "--upload-pack=x", "2026-04-01"] {
        let got = clone_anchors(
            &t,
            &profile,
            "acme/web-app",
            &dir.join(format!("anchors-{}", bad.len())),
            Some(bad),
        )
        .await;
        assert!(!got.at_pin_date, "{bad}");
        assert_eq!(got.checkouts[0].sha, shas[2], "{bad}");
    }
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(!calls.contains("--before"), "{calls}");
    assert!(!calls.contains("--deepen"), "{calls}");
}
