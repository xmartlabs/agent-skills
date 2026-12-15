//! The review's input built from a local git repository instead of a pull
//! request: `tribunal review --local`. It writes the same `{context, raw,
//! errors}` shape `fetch_pr_context` returns, with no discussion, so the rest
//! of the review runs unchanged.
//!
//! Uncommitted work is frozen into a snapshot commit built with a throwaway
//! index (`git add -A`, `write-tree`, `commit-tree`), so new files that are
//! not ignored are reviewed too; `git stash create` would leave them out. The
//! snapshot is a dangling commit: no ref, no branch and no index of the
//! repository changes.

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::exec::Tools;
use crate::head_worktree::{mktemp_then_rmdir, now_ms, prune_stale_matching, STALE_WORKTREE_MS};

/// What a local run reports in place of a pull request number.
pub const LOCAL_PR: &str = "local";

const SNAPSHOT_IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "tribunal"),
    ("GIT_AUTHOR_EMAIL", "tribunal@localhost"),
    ("GIT_COMMITTER_NAME", "tribunal"),
    ("GIT_COMMITTER_EMAIL", "tribunal@localhost"),
];

async fn git_out(tools: &Tools, args: &[&str], cwd: &Path) -> Result<String, String> {
    let out = tools
        .git(args, Some(cwd))
        .await
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if out.code != Some(0) {
        return Err(format!("git {}: {}", args.join(" "), out.stderr.trim()));
    }
    Ok(out.stdout)
}

/// The top of the repository `cwd` is in.
///
/// # Errors
/// When `cwd` is not inside a git work tree.
pub async fn repo_root(tools: &Tools, cwd: &Path) -> Result<String, String> {
    let top = git_out(tools, &["rev-parse", "--show-toplevel"], cwd)
        .await
        .map_err(|_| {
            "--local runs inside a git repository; this directory is not one".to_owned()
        })?;
    Ok(top.trim().to_owned())
}

/// The commit to review: `HEAD` when the work tree is clean, otherwise a
/// snapshot of `HEAD` plus every change in the work tree, new files included.
///
/// # Errors
/// When git cannot read the repository or build the snapshot.
pub async fn snapshot(tools: &Tools, root: &Path, tmpdir: &str) -> Result<String, String> {
    let head = git_out(tools, &["rev-parse", "--verify", "HEAD^{commit}"], root)
        .await
        .map_err(|_| "--local needs at least one commit in the repository".to_owned())?;
    let head = head.trim().to_owned();
    let status = git_out(
        tools,
        &["status", "--porcelain", "--untracked-files=all"],
        root,
    )
    .await?;
    if status.trim().is_empty() {
        return Ok(head);
    }
    let index = index_path(root, tmpdir);
    let mut scratch = tools.clone();
    scratch
        .env
        .push(("GIT_INDEX_FILE".into(), index.clone().into()));
    for (k, v) in SNAPSHOT_IDENTITY {
        scratch.env.push((k.into(), v.into()));
    }
    let built = async {
        git_out(&scratch, &["read-tree", &head], root).await?;
        git_out(&scratch, &["add", "-A"], root).await?;
        let tree = git_out(&scratch, &["write-tree"], root).await?;
        let commit = git_out(
            &scratch,
            &[
                "commit-tree",
                tree.trim(),
                "-p",
                &head,
                "-m",
                "tribunal: uncommitted changes",
            ],
            root,
        )
        .await?;
        Ok::<String, String>(commit.trim().to_owned())
    }
    .await;
    let _ = std::fs::remove_file(&index);
    built
}

/// A path for the throwaway index that does not exist yet. Joined with
/// `Path::join`, not a `/`, so a Windows verbatim temp dir still works.
fn index_path(root: &Path, tmpdir: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = Path::new(tmpdir);
    let dir = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        root.join(dir)
    };
    dir.join(format!(
        "tribunal-local-index-{}-{nanos}-{n}",
        std::process::id()
    ))
}

/// The subject and message of every commit in `base..head`, oldest first.
async fn commits(tools: &Tools, root: &Path, range: &str) -> Result<Vec<(String, String)>, String> {
    let log = git_out(
        tools,
        &["log", "--reverse", "--format=%s%x1f%B%x1e", range],
        root,
    )
    .await?;
    Ok(log
        .split('\u{1e}')
        .filter_map(|c| {
            let (s, b) = c.trim_start_matches('\n').split_once('\u{1f}')?;
            Some((s.trim().to_owned(), b.trim().to_owned()))
        })
        .collect())
}

/// The title and description a local run gives the reviewers: `title` when
/// given, else the first commit's subject; the description is every commit
/// message in the range, plus a line when uncommitted work is included.
#[must_use]
pub fn describe(
    title: Option<&str>,
    commits: &[(String, String)],
    uncommitted: bool,
) -> (String, String) {
    let title = match (title, commits.first()) {
        (Some(t), _) if !t.trim().is_empty() => t.trim().to_owned(),
        (_, Some((subject, _))) => subject.clone(),
        _ => "Uncommitted changes".to_owned(),
    };
    let mut body: Vec<String> = commits.iter().map(|(_, b)| b.clone()).collect();
    if uncommitted {
        body.push("The change also includes work that is not committed yet.".to_owned());
    }
    (title, body.join("\n\n"))
}

/// Builds the review's input for the changes from `base` to the work tree of
/// the repository at `root`.
///
/// # Errors
/// When `base` does not name a commit, the snapshot cannot be built, there is
/// nothing to review, or the diff cannot be written.
pub async fn local_context(
    tools: &Tools,
    root: &Path,
    base: &str,
    title: Option<&str>,
    tmpdir: &str,
) -> Result<Value, String> {
    let base_sha = git_out(
        tools,
        &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
        root,
    )
    .await
    .map_err(|_| format!("--base {base} does not name a commit in this repository"))?;
    let base_sha = base_sha.trim().to_owned();
    let head = git_out(tools, &["rev-parse", "HEAD"], root).await?;
    let snap = snapshot(tools, root, tmpdir).await?;
    let uncommitted = snap != head.trim();
    let merge_base = git_out(tools, &["merge-base", &base_sha, &snap], root)
        .await
        .map_err(|_| format!("--base {base} shares no history with the work tree"))?;
    let merge_base = merge_base.trim().to_owned();
    let diff_args = [
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--unified=3",
        "--submodule=short",
        "--diff-algorithm=myers",
        "--find-renames",
        "--no-relative",
        merge_base.as_str(),
        snap.as_str(),
    ];
    let diff = git_out(tools, &diff_args, root).await?;
    if diff.trim().is_empty() {
        return Err(format!(
            "nothing to review: no change between {base} and the work tree"
        ));
    }
    let numstat = git_out(
        tools,
        &[
            "diff",
            "--numstat",
            "-z",
            "--find-renames",
            "--no-relative",
            merge_base.as_str(),
            snap.as_str(),
        ],
        root,
    )
    .await?;
    let files = numstat_files(&numstat);
    let diff_path = format!(
        "{}/tribunal-local-{}-{}.diff",
        tmpdir.trim_end_matches('/'),
        &snap[..snap.len().min(12)],
        std::process::id()
    );
    std::fs::write(&diff_path, &diff).map_err(|e| format!("cannot write {diff_path}: {e}"))?;
    let range = format!("{merge_base}..{}", head.trim());
    let (title, body) = describe(title, &commits(tools, root, &range).await?, uncommitted);
    let author = git_out(tools, &["config", "user.name"], root)
        .await
        .unwrap_or_default()
        .trim()
        .to_owned();

    let additions: u64 = files.iter().map(|f| f.1).sum();
    let deletions: u64 = files.iter().map(|f| f.2).sum();
    let mut context = Map::new();
    context.insert("title".into(), json!(title));
    context.insert("baseRefName".into(), json!(base));
    context.insert("baseRefOid".into(), json!(merge_base));
    context.insert("headRefOid".into(), json!(snap));
    context.insert("author".into(), json!(author));
    context.insert("fileCount".into(), json!(files.len()));
    context.insert("additions".into(), json!(additions));
    context.insert("deletions".into(), json!(deletions));
    context.insert(
        "files".into(),
        json!(files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>()),
    );
    context.insert(
        "fileChurn".into(),
        json!(files
            .iter()
            .map(|f| json!({"file": f.0, "churn": f.1 + f.2}))
            .collect::<Vec<_>>()),
    );
    context.insert("diffPath".into(), json!(diff_path));
    context.insert("uncommitted".into(), json!(uncommitted));
    Ok(json!({
        "context": Value::Object(context),
        "raw": {
            "description": [{"author": author, "body": body}],
            "changesRequested": [],
            "humanReviews": [],
            "threadComments": [],
            "inlineComments": [],
        },
        "errors": [],
    }))
}

/// `git diff --numstat -z` as `(path, added, removed)`; binary files count
/// as zero lines. A rename is reported under its new path.
#[must_use]
pub fn numstat_files(z: &str) -> Vec<(String, u64, u64)> {
    let mut out = Vec::new();
    let mut fields = z.split('\0');
    while let Some(head) = fields.next() {
        if head.is_empty() {
            continue;
        }
        let mut cols = head.splitn(3, '\t');
        let (Some(a), Some(r), Some(path)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            // A rename: the old and new paths follow as their own fields.
            let _old = fields.next();
            fields.next().unwrap_or_default().to_owned()
        } else {
            path.to_owned()
        };
        out.push((path, a.parse().unwrap_or(0), r.parse().unwrap_or(0)));
    }
    out
}

/// A detached worktree of `root` at `sha` under `tmpdir`, in the form
/// `parse_head_worktree` reads (`CREATED_WORKTREE <path>`).
///
/// # Errors
/// When the worktree cannot be added.
pub async fn local_worktree(
    tools: &Tools,
    root: &Path,
    sha: &str,
    tmpdir: &str,
) -> Result<String, String> {
    prune_stale_local(tools, root, now_ms(), STALE_WORKTREE_MS).await;
    let wt = mktemp_then_rmdir(tmpdir, LOCAL_PR, Some(root));
    if wt.is_empty() {
        return Err("cannot make a directory for the review's checkout".into());
    }
    git_out(
        tools,
        &["worktree", "add", "--force", "--detach", &wt, sha],
        root,
    )
    .await?;
    Ok(format!("CREATED_WORKTREE {wt}"))
}

/// The name `local_worktree` gives its checkouts: `peer-review-wt-local-`
/// and an alphanumeric suffix.
#[must_use]
pub fn is_local_worktree(name: &str) -> bool {
    name.strip_prefix("peer-review-wt-local-")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Removes the checkouts of local runs older than `max_age_ms` that a killed
/// run left registered in the repository, as the pull request flow sweeps
/// its own.
pub async fn prune_stale_local(
    tools: &Tools,
    root: &Path,
    now: f64,
    max_age_ms: f64,
) -> Vec<String> {
    prune_stale_matching(tools, Some(root), now, max_age_ms, is_local_worktree).await
}

/// A file of the repository at `git_ref`, read with `git show`.
///
/// # Errors
/// `"missing"` when the file is not there, or git's error.
pub async fn show_file(
    tools: &Tools,
    root: &Path,
    git_ref: &str,
    path: &str,
) -> Result<String, String> {
    let spec = format!("{git_ref}:{path}");
    let out = tools
        .git(&["show", &spec], Some(root))
        .await
        .map_err(|e| e.to_string())?;
    match out.code {
        Some(0) => Ok(out.stdout),
        _ if out.stderr.contains("does not exist")
            || out.stderr.contains("exists on disk, but not in") =>
        {
            Err("missing".into())
        }
        _ => Err(out.stderr.trim().to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn repo() -> tempdir::Dir {
        let d = tempdir::Dir::new();
        git(d.path(), &["init", "-q", "-b", "main"]);
        git(d.path(), &["config", "user.name", "dev"]);
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/widgets.ts"), "export const a = 1;\n").unwrap();
        std::fs::write(d.path().join(".gitignore"), "build/\n").unwrap();
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-q", "-m", "Start widgets"]);
        d
    }

    mod tempdir {
        pub struct Dir(std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let p = std::env::temp_dir()
                    .join(format!("tribunal-local-test-{}-{n}", std::process::id()));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).unwrap();
                // macOS's temp dir is a symlink that git resolves; Windows
                // would get a verbatim path that git cannot take as a cwd.
                if cfg!(windows) {
                    Self(p)
                } else {
                    Self(p.canonicalize().unwrap())
                }
            }
            pub fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn tmp() -> tempdir::Dir {
        tempdir::Dir::new()
    }

    #[tokio::test]
    async fn a_clean_tree_reviews_head() {
        let r = repo();
        let t = tmp();
        let head = git(r.path(), &["rev-parse", "HEAD"]);
        let snap = snapshot(&Tools::default(), r.path(), t.path().to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(snap, head.trim());
    }

    #[tokio::test]
    async fn the_snapshot_holds_new_files_and_changes_the_repo_nothing() {
        let r = repo();
        let t = tmp();
        std::fs::write(r.path().join("src/widgets.ts"), "export const a = 2;\n").unwrap();
        std::fs::write(r.path().join("src/new.ts"), "export const b = 1;\n").unwrap();
        std::fs::create_dir_all(r.path().join("build")).unwrap();
        std::fs::write(r.path().join("build/out.js"), "x\n").unwrap();
        let status_before = git(r.path(), &["status", "--porcelain"]);
        let refs_before = git(r.path(), &["for-each-ref"]);
        let snap = snapshot(&Tools::default(), r.path(), t.path().to_str().unwrap())
            .await
            .unwrap();
        let files = git(r.path(), &["show", "--name-only", "--format=", &snap]);
        assert!(files.contains("src/widgets.ts"), "{files}");
        assert!(files.contains("src/new.ts"), "{files}");
        assert!(!files.contains("build/out.js"), "{files}");
        assert_eq!(git(r.path(), &["status", "--porcelain"]), status_before);
        assert_eq!(git(r.path(), &["for-each-ref"]), refs_before);
        assert_eq!(
            std::fs::read_dir(t.path()).unwrap().count(),
            0,
            "the temporary index is removed"
        );
    }

    #[tokio::test]
    async fn the_context_carries_commits_and_uncommitted_work() {
        let r = repo();
        let t = tmp();
        let base = git(r.path(), &["rev-parse", "HEAD"]);
        std::fs::write(r.path().join("src/widgets.ts"), "export const a = 3;\n").unwrap();
        git(
            r.path(),
            &["commit", "-q", "-am", "Bump widgets\n\nWhy it moves."],
        );
        std::fs::write(r.path().join("src/new.ts"), "export const b = 1;\n").unwrap();
        let v = local_context(
            &Tools::default(),
            r.path(),
            base.trim(),
            None,
            t.path().to_str().unwrap(),
        )
        .await
        .unwrap();
        let c = &v["context"];
        assert_eq!(c["title"], "Bump widgets");
        assert_eq!(c["uncommitted"], true);
        assert_eq!(c["files"], json!(["src/new.ts", "src/widgets.ts"]));
        assert_eq!(c["additions"], 2);
        assert_eq!(c["deletions"], 1);
        assert_eq!(c["author"], "dev");
        let body = v["raw"]["description"][0]["body"].as_str().unwrap();
        assert!(body.contains("Why it moves."), "{body}");
        assert!(body.ends_with("not committed yet."), "{body}");
        let diff = std::fs::read_to_string(c["diffPath"].as_str().unwrap()).unwrap();
        assert!(diff.contains("+export const b = 1;"));
        assert!(diff.contains("-export const a = 1;"));
        assert_eq!(v["raw"]["threadComments"], json!([]));
    }

    #[tokio::test]
    async fn the_diff_keeps_a_and_b_prefixes_whatever_the_users_config() {
        let r = repo();
        let t = tmp();
        git(r.path(), &["config", "diff.noprefix", "true"]);
        git(r.path(), &["config", "diff.mnemonicPrefix", "true"]);
        std::fs::write(r.path().join("src/widgets.ts"), "export const a = 9;\n").unwrap();
        let v = local_context(
            &Tools::default(),
            r.path(),
            "HEAD",
            None,
            t.path().to_str().unwrap(),
        )
        .await
        .unwrap();
        let diff = std::fs::read_to_string(v["context"]["diffPath"].as_str().unwrap()).unwrap();
        assert!(
            diff.starts_with("diff --git a/src/widgets.ts b/src/widgets.ts\n"),
            "{diff}"
        );
        assert!(
            diff.contains("\n--- a/src/widgets.ts\n+++ b/src/widgets.ts\n"),
            "{diff}"
        );
    }

    #[tokio::test]
    async fn the_diff_ignores_the_users_context_and_rename_settings() {
        let r = repo();
        let t = tmp();
        let body: String = (1..=9)
            .map(|i| format!("export const v{i} = {i};\n"))
            .collect();
        std::fs::write(r.path().join("src/long.ts"), &body).unwrap();
        git(r.path(), &["add", "-A"]);
        git(r.path(), &["commit", "-qm", "Add long"]);
        git(r.path(), &["config", "diff.context", "0"]);
        git(r.path(), &["config", "diff.renames", "false"]);
        git(r.path(), &["config", "diff.algorithm", "patience"]);
        std::fs::write(
            r.path().join("src/long.ts"),
            body.replace("v5 = 5", "v5 = 50"),
        )
        .unwrap();
        git(r.path(), &["mv", "src/widgets.ts", "src/gadgets.ts"]);
        let v = local_context(
            &Tools::default(),
            r.path(),
            "HEAD",
            None,
            t.path().to_str().unwrap(),
        )
        .await
        .unwrap();
        let diff = std::fs::read_to_string(v["context"]["diffPath"].as_str().unwrap()).unwrap();
        assert!(
            diff.contains("\n export const v4 = 4;\n-export const v5 = 5;\n"),
            "{diff}"
        );
        assert!(
            diff.contains("rename from src/widgets.ts\nrename to src/gadgets.ts"),
            "{diff}"
        );
        assert_eq!(
            v["context"]["files"],
            json!(["src/gadgets.ts", "src/long.ts"]),
            "{diff}"
        );
    }

    #[tokio::test]
    async fn nothing_to_review_is_an_error() {
        let r = repo();
        let t = tmp();
        let e = local_context(
            &Tools::default(),
            r.path(),
            "HEAD",
            None,
            t.path().to_str().unwrap(),
        )
        .await
        .unwrap_err();
        assert!(e.starts_with("nothing to review"), "{e}");
        let e = local_context(
            &Tools::default(),
            r.path(),
            "nope",
            None,
            t.path().to_str().unwrap(),
        )
        .await
        .unwrap_err();
        assert!(e.contains("does not name a commit"), "{e}");
    }

    #[tokio::test]
    async fn the_worktree_is_at_the_snapshot_and_profiles_read_at_the_base() {
        let r = repo();
        let t = tmp();
        std::fs::write(r.path().join("src/new.ts"), "export const b = 1;\n").unwrap();
        let snap = snapshot(&Tools::default(), r.path(), t.path().to_str().unwrap())
            .await
            .unwrap();
        let line = local_worktree(
            &Tools::default(),
            r.path(),
            &snap,
            t.path().to_str().unwrap(),
        )
        .await
        .unwrap();
        let wt = line.strip_prefix("CREATED_WORKTREE ").unwrap();
        assert!(Path::new(wt).join("src/new.ts").exists());
        assert_eq!(git(Path::new(wt), &["rev-parse", "HEAD"]).trim(), snap);
        git(r.path(), &["worktree", "remove", "--force", wt]);
        assert_eq!(
            show_file(&Tools::default(), r.path(), "HEAD", "src/widgets.ts")
                .await
                .unwrap(),
            "export const a = 1;\n"
        );
        assert_eq!(
            show_file(
                &Tools::default(),
                r.path(),
                "HEAD",
                ".claude/review-profile.json"
            )
            .await,
            Err("missing".to_owned())
        );
        let other = show_file(&Tools::default(), r.path(), "no-such-ref", "src/widgets.ts")
            .await
            .unwrap_err();
        assert_ne!(other, "missing");
        assert!(!other.is_empty());
    }

    #[tokio::test]
    async fn a_killed_runs_checkout_is_swept_once_stale() {
        let r = repo();
        let t = tmp();
        let line = local_worktree(
            &Tools::default(),
            r.path(),
            "HEAD",
            t.path().to_str().unwrap(),
        )
        .await
        .unwrap();
        let wt = line.strip_prefix("CREATED_WORKTREE ").unwrap().to_owned();
        let fresh =
            prune_stale_local(&Tools::default(), r.path(), now_ms(), STALE_WORKTREE_MS).await;
        assert!(fresh.is_empty(), "a fresh checkout stays: {fresh:?}");
        assert!(git(r.path(), &["worktree", "list"]).contains("peer-review-wt-local-"));
        let later = now_ms() + STALE_WORKTREE_MS + 60_000.0;
        let gone = prune_stale_local(&Tools::default(), r.path(), later, STALE_WORKTREE_MS).await;
        assert_eq!(gone.len(), 1, "{gone:?}");
        assert!(!Path::new(&wt).exists());
        assert!(!git(r.path(), &["worktree", "list"]).contains("peer-review-wt-local-"));
    }

    #[test]
    fn local_worktree_names() {
        assert!(is_local_worktree("peer-review-wt-local-a1B2c3"));
        assert!(!is_local_worktree("peer-review-wt-local-"));
        assert!(!is_local_worktree("peer-review-wt-7-a1B2c3"));
        assert!(!is_local_worktree("peer-review-wt-local-a1/b"));
        assert!(!is_local_worktree("my-worktree"));
    }

    #[test]
    fn numstat_reads_renames_and_binaries() {
        let z = "3\t1\tsrc/a.ts\0-\t-\timg.png\x002\t0\t\0old/b.ts\0new/b.ts\0";
        assert_eq!(
            numstat_files(z),
            vec![
                ("src/a.ts".to_owned(), 3, 1),
                ("img.png".to_owned(), 0, 0),
                ("new/b.ts".to_owned(), 2, 0),
            ]
        );
    }

    #[test]
    fn the_title_comes_from_the_flag_then_the_first_commit() {
        let c = vec![
            ("First".to_owned(), "First\n\nbody".to_owned()),
            ("Second".to_owned(), "Second".to_owned()),
        ];
        assert_eq!(describe(Some("Mine"), &c, false).0, "Mine");
        assert_eq!(
            describe(None, &c, false),
            ("First".to_owned(), "First\n\nbody\n\nSecond".to_owned())
        );
        assert_eq!(
            describe(Some("  "), &[], true),
            (
                "Uncommitted changes".to_owned(),
                "The change also includes work that is not committed yet.".to_owned()
            )
        );
    }
}
