//! Local checkouts of a profile's `crossRepoAnchors`, made with the separate
//! conventions token. The token stays out of the reviewers' environment, so
//! they cannot reach those repos with `gh`; they read these checkouts instead.
//! Without the token this does nothing and the prompts do not change.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tribunal_core::js;

use crate::exec::{Output, Tools};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorCheckout {
    pub repo: String,
    pub ref_: String,
    pub sha: String,
    pub path: PathBuf,
}

#[derive(Debug, Default)]
pub struct Cloned {
    pub checkouts: Vec<AnchorCheckout>,
    pub warnings: Vec<String>,
    /// A pin date was given and every checkout was taken at it.
    pub at_pin_date: bool,
}

/// Creates `dir` and its parents, readable only by this user where the
/// platform has that notion: what it holds comes from private repos.
///
/// # Errors
/// As [`std::fs::DirBuilder::create`].
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// `owner/name`, each part a plain name, so neither becomes a flag of `gh` nor
/// a path that leaves the checkout directory.
fn split_repo(repo: &str) -> Option<&str> {
    let (owner, name) = repo.split_once('/')?;
    let plain = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && !s.starts_with('-')
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    (plain(owner) && plain(name)).then_some(name)
}

/// A ref git can take as a separate argument: not a flag, no space or control
/// character.
fn is_plain_ref(ref_: &str) -> bool {
    !ref_.is_empty()
        && !ref_.starts_with('-')
        && !ref_.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn failure(what: &str, got: std::io::Result<Output>) -> Result<Output, String> {
    match got {
        Err(e) => Err(format!("cannot run {what}: {e}")),
        Ok(o) if o.ok() => Ok(o),
        Ok(o) => {
            let line = o
                .stderr
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
            Err(format!("{what} failed: {line}"))
        }
    }
}

async fn git_out(tools: &Tools, what: &str, args: &[&str]) -> Result<String, String> {
    failure(what, tools.git(args, None).await).map(|o| o.stdout.trim().to_owned())
}

/// How far a pinned run deepens an anchor clone looking for the commit before
/// the pin date: up to 10 rounds of 200 commits.
const DEEPEN_ROUNDS: usize = 10;
const DEEPEN_STEP: &str = "--deepen=200";

/// The last first-parent commit of `tip` committed before `as_of`, deepening
/// the shallow clone as far as that needs. `None` when the ref has none.
async fn commit_before(
    tools: &Tools,
    dir: &str,
    credentials: &[&str],
    ref_: &str,
    tip: &str,
    as_of: &str,
) -> Option<String> {
    let before = format!("--before={as_of}");
    let find = || async {
        git_out(
            tools,
            "git rev-list",
            &["-C", dir, "rev-list", "-1", "--first-parent", &before, tip],
        )
        .await
        .ok()
        .filter(|s| !s.is_empty())
    };
    if let Some(sha) = find().await {
        return Some(sha);
    }
    // Deepen by commit count: on GitHub, `--shallow-since` followed by
    // `--deepen` fails with "error in object: unshallow".
    for _ in 0..DEEPEN_ROUNDS {
        let mut args = credentials.to_vec();
        args.extend(["-C", dir, "fetch", "--quiet", DEEPEN_STEP, "origin", ref_]);
        if !tools.git(&args, None).await.is_ok_and(|o| o.ok()) {
            return None;
        }
        if let Some(sha) = find().await {
            return Some(sha);
        }
        let shallow = git_out(
            tools,
            "git rev-parse",
            &["-C", dir, "rev-parse", "--is-shallow-repository"],
        )
        .await;
        if shallow.as_deref() != Ok("true") {
            return None;
        }
    }
    None
}

/// Clones `repo` at `ref_` into `dest`. With `as_of`, the checkout is the
/// last commit of the ref before that date; the second value says whether
/// it was, and a ref with no commit before it keeps the tip with a warning.
async fn clone_one(
    tools: &Tools,
    repo: &str,
    ref_: &str,
    dest: &Path,
    as_of: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let dir = dest.to_string_lossy();
    // A URL, not `owner/name`: `gh` would turn that into an SSH remote when its
    // `git_protocol` says so, and the operator's key would answer, not the token.
    let url = format!("https://github.com/{repo}");
    // `gh repo clone` keeps no credential, and a machine may have run no
    // `gh auth setup-git`: this fetch asks `gh`, which answers with `GH_TOKEN`.
    let credential_helper = format!("credential.helper=!\"{}\" auth git-credential", tools.gh);
    let credentials = ["-c", "credential.helper=", "-c", &credential_helper];
    failure(
        "gh repo clone",
        tools
            .gh(
                &["repo", "clone", &url, &dir, "--", "--quiet", "--depth", "1"],
                None,
            )
            .await,
    )?;
    let mut fetch = credentials.to_vec();
    fetch.extend([
        "-C", &dir, "fetch", "--quiet", "--depth", "1", "origin", ref_,
    ]);
    failure("git fetch", tools.git(&fetch, None).await)?;
    let mut target = git_out(
        tools,
        "git rev-parse",
        &["-C", &dir, "rev-parse", "FETCH_HEAD"],
    )
    .await?;
    let mut warning = None;
    if let Some(date) = as_of {
        match commit_before(tools, &dir, &credentials, ref_, &target, date).await {
            Some(sha) => target = sha,
            None => {
                warning = Some(format!(
                    "no commit of {ref_} before {date} could be read, so the checkout is the tip of {ref_}, not the state at the pinned commit's date"
                ));
            }
        }
    }
    failure(
        "git checkout",
        tools
            .git(
                &["-C", &dir, "checkout", "--quiet", "--detach", &target],
                None,
            )
            .await,
    )?;
    let head = git_out(tools, "git rev-parse", &["-C", &dir, "rev-parse", "HEAD"]).await?;
    Ok((head, warning))
}

/// Clones each anchor at its ref under `base`, as `base/<name>`, when the
/// tools carry a conventions token. An anchor that cannot be cloned is a
/// warning, and the review goes on without it. The reviewed repo is not an
/// anchor of itself. With `as_of` (a pinned run's commit date), each anchor
/// is checked out at the last commit of its ref before that date.
pub async fn clone_anchors(
    tools: &Tools,
    profile: &Value,
    repo: &str,
    base: &Path,
    as_of: Option<&str>,
) -> Cloned {
    let mut out = Cloned::default();
    let as_of = as_of.filter(|d| is_pin_date(d));
    let mut every_at_date = as_of.is_some();
    if tools.conventions.is_none() {
        return out;
    }
    let anchors = js::get(profile, "crossRepoAnchors")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let docs_tools = tools.for_conventions();
    let mut seen = HashSet::new();
    for anchor in anchors {
        let text = |k: &str| {
            js::get(anchor, k)
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        let (anchor_repo, ref_) = (text("repo"), text("ref"));
        if anchor_repo.eq_ignore_ascii_case(repo) {
            continue;
        }
        let at = format!("crossRepoAnchors {anchor_repo}");
        let Some(name) = split_repo(anchor_repo).filter(|_| is_plain_ref(ref_)) else {
            every_at_date = false;
            out.warnings.push(format!(
                "{at}: not a plain owner/name and ref. Reviewing without a checkout."
            ));
            continue;
        };
        if !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let dest = base.join(name);
        let got = match private_dir(base) {
            Ok(()) => clone_one(&docs_tools, anchor_repo, ref_, &dest, as_of).await,
            Err(e) => Err(format!("cannot create {}: {e}", base.display())),
        };
        match got {
            Ok((sha, warning)) => {
                if let Some(w) = warning {
                    every_at_date = false;
                    out.warnings.push(format!("{at}: {w}."));
                }
                out.checkouts.push(AnchorCheckout {
                    repo: anchor_repo.to_owned(),
                    ref_: ref_.to_owned(),
                    sha,
                    path: dest,
                });
            }
            Err(e) => {
                every_at_date = false;
                out.warnings.push(format!(
                    "{at}: {e}. It is read with the conventions token, and a 404 can also mean that token has no access to it. Reviewing without a checkout."
                ));
            }
        }
    }
    out.at_pin_date = every_at_date && !out.checkouts.is_empty();
    out
}

/// An ISO 8601 instant with a time and a zone (`2026-04-01T00:00:00Z`,
/// `2026-04-01T00:00:00+02:00`), the form GitHub gives a commit date. Anything
/// else is never passed to git as a pin date.
#[must_use]
pub fn is_pin_date(s: &str) -> bool {
    let b = s.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    let head = b.len() >= 20
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && b[10] == b'T'
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19);
    if !head {
        return false;
    }
    let mut rest = &s[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        let n = frac.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return false;
        }
        rest = &frac[n..];
    }
    let z = rest.as_bytes();
    rest == "Z"
        || (z.len() == 6
            && matches!(z[0], b'+' | b'-')
            && z[1..3].iter().all(u8::is_ascii_digit)
            && z[3] == b':'
            && z[4..6].iter().all(u8::is_ascii_digit))
}

/// The line each prompt carries about the checkouts; empty without any.
#[must_use]
pub fn note(checkouts: &[AnchorCheckout]) -> String {
    if checkouts.is_empty() {
        return String::new();
    }
    let mut lines = vec![
        "CROSS-REPO CHECKOUTS: on this run `gh api` and `gh search` cannot read these repos. \
         Read and search them here instead, with the Read tool or `git -C <path> grep`, and \
         cite a file in one as `<repo name>/<path>`:"
            .to_owned(),
    ];
    lines.extend(checkouts.iter().map(|c| {
        format!(
            "- {}@{} ({}) at {}",
            c.repo,
            c.ref_,
            c.sha,
            c.path.display()
        )
    }));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repo_or_ref_that_could_be_a_flag_or_a_path_is_refused() {
        assert_eq!(split_repo("acme/api"), Some("api"));
        for bad in [
            "acme", "-x/api", "acme/-x", "acme/..", "a/b/c", "acme/a b", "",
        ] {
            assert_eq!(split_repo(bad), None, "{bad}");
        }
        assert!(is_plain_ref("release/1.2"));
        for bad in ["", "--upload-pack=x", "a b", "a\nb"] {
            assert!(!is_plain_ref(bad), "{bad}");
        }
    }

    #[test]
    fn no_checkout_means_no_note() {
        assert_eq!(note(&[]), "");
    }
}
