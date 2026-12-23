//! The subcommands that need no model: `post`'s refusals, `compare`,
//! `corpus`, and the retired subcommands, which are refused.

use std::path::PathBuf;
use std::process::{Command, Output};

fn tribunal(args: &[&str], data_dir: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tribunal"))
        .args(args)
        .env("TRIBUNAL_DATA_DIR", data_dir)
        .env(
            "TRIBUNAL_PLUGIN_ROOT",
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."),
        )
        .output()
        .expect("tribunal runs")
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tribunal-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn retired_subcommands_are_refused() {
    let dir = scratch("usage");
    for sub in [
        "panel",
        "selfcheck",
        "cost",
        "metrics",
        "audit",
        "override",
        "lost-runs",
        "harness-version",
        "load-profile",
        "assemble-methodology",
    ] {
        let o = tribunal(&[sub], &dir);
        assert_eq!(o.status.code(), Some(2), "{sub}");
    }
}

#[test]
fn post_refuses_a_run_it_cannot_post() {
    let dir = scratch("post");
    std::fs::create_dir_all(&dir).unwrap();
    let old = dir.join("lens-run.json");
    std::fs::write(&old, r#"{"report": "x", "metrics": {"pr": 7}}"#).unwrap();
    let o = tribunal(&["post", "--from", old.to_str().unwrap()], &dir);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("NOT POSTED: the run has no report, headSha, pr or repo"));
    let failed = dir.join("failed-run.json");
    std::fs::write(
        &failed,
        r#"{"report": "r", "headSha": "h", "pr": "7", "repo": "acme/widgets", "failedParts": ["p1"]}"#,
    )
    .unwrap();
    let o = tribunal(&["post", "--from", failed.to_str().unwrap()], &dir);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("NOT POSTED: the run has failed parts"));
    let o = tribunal(
        &[
            "post",
            "--from",
            failed.to_str().unwrap(),
            "--verdict",
            "nope",
        ],
        &dir,
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("--verdict is request-changes, comment or approve, not nope"));
}

fn json_line(o: &Output) -> serde_json::Value {
    serde_json::from_str(stdout(o).trim()).expect("one JSON line")
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn compare_reads_two_arm_files() {
    let dir = scratch("compare");
    let arm = |name: &str, found: bool| {
        let rows: Vec<_> = (0..6)
            .flat_map(|u| {
                (0..8).map(move |r| {
                    serde_json::json!({"unit": format!("p{u}"), "run": r, "item": "d", "found": found})
                })
            })
            .collect();
        serde_json::json!({"arm": name, "detections": rows}).to_string()
    };
    let (a, b) = (dir.join("a.json"), dir.join("b.json"));
    std::fs::write(&a, arm("base", false)).unwrap();
    std::fs::write(&b, arm("edit", true)).unwrap();
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());

    let o = tribunal(
        &["compare", "--a", a, "--b", b, "--json", "--seed", "7"],
        &dir,
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let j = json_line(&o);
    assert_eq!(j["recall"]["verdict"], "b-higher");
    assert_eq!(j["seed"], 7);
    assert_eq!(j["cost"]["recorded"], false);

    let text = stdout(&tribunal(&["compare", "--a", a, "--b", b], &dir));
    assert!(
        text.starts_with("tribunal compare: A (base) against B (edit)\n"),
        "{text}"
    );
    assert!(text.contains("B minus A  +100.0 points"), "{text}");
    assert!(text.contains("verdict: B found more"), "{text}");

    let missing = tribunal(&["compare", "--a", a], &dir);
    assert_eq!(missing.status.code(), Some(2));
    let nofile = tribunal(&["compare", "--a", a, "--b", "no-such.json"], &dir);
    assert_eq!(nofile.status.code(), Some(1));
    assert!(
        stderr(&nofile).contains("no-such.json"),
        "{}",
        stderr(&nofile)
    );
    for bad in [["--resamples", "x"], ["--seed", "-1"]] {
        let o = tribunal(&["compare", "--a", a, "--b", b, bad[0], bad[1]], &dir);
        assert_eq!(o.status.code(), Some(2), "{bad:?}");
    }
}

#[test]
fn corpus_commands_refuse_missing_flags() {
    let dir = scratch("corpus-flags");
    let collect = tribunal(
        &["corpus", "collect", "--checkout", ".", "--out", "x"],
        &dir,
    );
    assert_eq!(collect.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&collect.stderr).contains("--repo is required"));
    let read = tribunal(&["corpus", "read", "--in", "x", "--checkout", "."], &dir);
    assert_eq!(read.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&read.stderr).contains("--max-usd is required"));
    let bad = tribunal(&["corpus", "collect", "--bogus", "1"], &dir);
    assert_eq!(bad.status.code(), Some(2));
    let source = tribunal(
        &[
            "corpus",
            "collect",
            "--repo",
            "acme/widgets",
            "--checkout",
            ".",
            "--out",
            "x",
            "--source",
            "nobody",
        ],
        &dir,
    );
    assert_eq!(source.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&source.stderr)
        .contains("known: coderabbit, author-reply, line-changed, author-rebuttal"));
}

/// The CLI reaches `gh` through `PATH`; a stand-in that lists no comments
/// shows the wiring and the summary without a network.
#[cfg(unix)]
#[test]
fn corpus_collect_runs_end_to_end_on_an_empty_listing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("corpus-collect");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, "#!/bin/sh\necho '[]'\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = dir.join("out");
    let run = Command::new(env!("CARGO_BIN_EXE_tribunal"))
        .args(["corpus", "collect", "--repo", "acme/widgets", "--checkout"])
        .arg(&dir)
        .arg("--out")
        .arg(&out)
        .arg("--json")
        .env("PATH", path)
        .env("TRIBUNAL_DATA_DIR", &dir)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let summary: serde_json::Value = serde_json::from_str(stdout(&run).trim()).unwrap();
    assert_eq!(summary["commentsRead"], 0);
    assert_eq!(summary["pullRequestsWritten"], 0);
    assert!(out.is_dir());
}

#[cfg(unix)]
#[test]
fn post_refuses_when_the_head_moved() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("post-moved");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, "#!/bin/sh\necho bbbb2222\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = dir.join("run.json");
    std::fs::write(
        &run,
        r#"{"report": "r", "headSha": "aaaa1111", "pr": "7", "repo": "acme/widgets", "failedParts": []}"#,
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let o = Command::new(env!("CARGO_BIN_EXE_tribunal"))
        .args(["post", "--from", run.to_str().unwrap()])
        .env("PATH", path)
        .env("TRIBUNAL_DATA_DIR", &dir)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stderr(&o).contains("the pull request's head is bbbb2222 now and the review read aaaa1111"),
        "{}",
        stderr(&o)
    );
}

/// With `--allow-newer-head`, a head that moved while the review ran does not
/// stop the post: the report goes out on the reviewed commit and opens with a
/// warning that names both commits.
#[cfg(unix)]
#[test]
fn post_allow_newer_head_warns_instead_of_refusing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("post-newer-head");
    let bin = dir.join("bin");
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, "#!/bin/sh\necho bbbb22223333\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = dir.join("run.json");
    std::fs::write(
        &run,
        r#"{"report": "The report.", "headSha": "aaaa11112222", "pr": "7", "repo": "acme/widgets", "failedParts": []}"#,
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let o = Command::new(env!("CARGO_BIN_EXE_tribunal"))
        .args([
            "post",
            "--from",
            run.to_str().unwrap(),
            "--allow-newer-head",
        ])
        .env("PATH", path)
        .env("TMPDIR", &tmp)
        .env("TRIBUNAL_DATA_DIR", &dir)
        .output()
        .unwrap();
    assert!(
        !stderr(&o).contains("review it again"),
        "the moved head still refused the post: {}",
        stderr(&o)
    );
    let report = std::fs::read_to_string(tmp.join("tribunal-plain-report-7.md")).unwrap();
    assert_eq!(
        report,
        "> [!WARNING]\n> New commits were pushed while this review ran. It covers `aaaa1111`; the pull request's head is now `bbbb2222`, and the commits after `aaaa1111` were not reviewed.\n\nThe report."
    );
}

/// An approval of a commit that is no longer the head would let the newer,
/// unreviewed commits merge: with `--allow-newer-head` it is posted as a
/// comment. A change request still goes out as one.
#[cfg(unix)]
#[test]
fn post_allow_newer_head_never_approves_a_moved_head() {
    use std::os::unix::fs::PermissionsExt;
    for (verdict, sent) in [
        ("approve", "event=COMMENT"),
        ("request-changes", "event=REQUEST_CHANGES"),
    ] {
        let dir = scratch(&format!("post-newer-head-{verdict}"));
        let bin = dir.join("bin");
        let tmp = dir.join("tmp");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
        let log = dir.join("gh.log");
        let gh = bin.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\necho bbbb22223333\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let run = dir.join("run.json");
        std::fs::write(
            &run,
            r#"{"report": "The report.", "headSha": "aaaa11112222", "pr": "7", "repo": "acme/widgets", "failedParts": []}"#,
        )
        .unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let o = Command::new(env!("CARGO_BIN_EXE_tribunal"))
            .args(["post", "--from", run.to_str().unwrap()])
            .args(["--verdict", verdict, "--allow-newer-head"])
            .env("PATH", path)
            .env("TMPDIR", &tmp)
            .env("TRIBUNAL_DATA_DIR", &dir)
            .output()
            .unwrap();
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            calls.contains(sent),
            "{verdict}: no {sent} in the gh calls\n{calls}\n{}",
            stderr(&o)
        );
    }
}

#[cfg(unix)]
#[test]
fn review_without_repo_uses_the_current_directorys() {
    use std::os::unix::fs::PermissionsExt;
    for (gh, want) in [
        (
            "#!/bin/sh\n[ \"$1 $2\" = \"repo view\" ] && echo acme/widgets && exit 0\nexit 1\n",
            "tribunal: --repo acme/widgets (the current directory's repository)",
        ),
        ("#!/bin/sh\nexit 1\n", "tribunal: pass --repo <owner/name>"),
    ] {
        let dir = scratch("no-repo");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("gh");
        std::fs::write(&fake, gh).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let o = Command::new(env!("CARGO_BIN_EXE_tribunal"))
            .args(["review", "--pr", "7", "--no-post"])
            .current_dir(&dir)
            .env("PATH", path)
            .env("TRIBUNAL_DATA_DIR", &dir)
            .output()
            .unwrap();
        assert!(stderr(&o).contains(want), "{}", stderr(&o));
        assert_ne!(o.status.code(), Some(0));
    }
}

#[test]
fn local_refuses_what_belongs_to_a_pull_request() {
    let data = scratch("local-refusals");
    for (args, says) in [
        (
            &["review", "--local", "--post"][..],
            "no pull request to post to",
        ),
        (
            &["review", "--local", "--pr", "3"][..],
            "--pr belongs to a pull request",
        ),
        (
            &["review", "--local", "--prior", "auto"][..],
            "--prior belongs to a pull request",
        ),
        (
            &["review", "--pr", "3", "--base", "main"][..],
            "--base and --title go with --local",
        ),
    ] {
        let o = tribunal(args, &data);
        assert!(!o.status.success(), "{args:?}");
        assert!(stderr(&o).contains(says), "{args:?}: {}", stderr(&o));
    }
}

/// A `--local` run end to end through the binary, with a `claude` that
/// answers one canned finding: the files it writes carry the repository's
/// name, so local runs of two repositories do not share a default path.
#[cfg(unix)]
#[test]
fn a_local_run_names_its_files_after_the_repository() {
    use std::os::unix::fs::PermissionsExt;
    let root = scratch("local-run");
    let repo = root.join("acme_web-app.v2");
    let tmp = root.join("tmp");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .args(["-c", "user.name=dev", "-c", "user.email=dev@example.com"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(o.status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("src/a.ts"), "export const a = 1;\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "Start"]);
    std::fs::write(repo.join("src/a.ts"), "export const a = 2;\n").unwrap();
    let claude = root.join("claude");
    std::fs::write(
        &claude,
        "#!/bin/sh\n[ \"$1\" = --version ] && { echo '0.0.0 (test)'; exit 0; }\ncat >/dev/null\necho '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\",\"structured_output\":{\"findings\":[]},\"num_turns\":1,\"duration_ms\":1,\"total_cost_usd\":0,\"modelUsage\":{}}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_tribunal"))
        .args(["review", "--local", "--title", "Raise the limit"])
        .current_dir(&repo)
        .env("TMPDIR", &tmp)
        .env("TRIBUNAL_CLAUDE_BIN", &claude)
        .env("TRIBUNAL_DATA_DIR", root.join("data"))
        .env(
            "TRIBUNAL_PLUGIN_ROOT",
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."),
        )
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("Review profile: no .claude/review-profile.json at the base branch"),
        "{}",
        stderr(&o)
    );
    let err = stderr(&o);
    let wrote = err
        .lines()
        .find_map(|l| l.strip_prefix("wrote "))
        .expect("a wrote line");
    let (json_path, rest) = wrote.split_once(" and ").unwrap();
    let md_path = rest.split_once(". Verdict").unwrap().0;
    let prefix = tmp.join("tribunal-plain-run-local-acme_web-app-v2-");
    assert!(
        json_path.starts_with(prefix.to_str().unwrap()) && json_path.ends_with(".json"),
        "{json_path}"
    );
    let pid = json_path
        .strip_prefix(prefix.to_str().unwrap())
        .unwrap()
        .trim_end_matches(".json");
    assert!(
        !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()),
        "{json_path}"
    );
    assert!(
        md_path.ends_with(&format!(
            "tribunal-plain-report-local-acme_web-app-v2-{pid}.md"
        )),
        "{md_path}"
    );
    assert!(std::path::Path::new(md_path).exists());
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(json_path).unwrap()).unwrap();
    assert_eq!(run["pr"], "local");
    assert_eq!(run["repo"], "acme_web-app.v2");
    assert_eq!(run["title"], "Raise the limit");
    let ledger = std::fs::read_to_string(root.join("data/metrics.jsonl")).unwrap();
    assert!(ledger.contains("\"pr\":\"local\""), "{ledger}");
    assert!(ledger.contains("\"local\":true"), "{ledger}");
    let _ = std::fs::remove_dir_all(&root);
}
