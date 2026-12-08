//! A large pull request is reviewed as a few parts, each one module of it.
//!
//! Above [`SPLIT_ABOVE_LINES`] changed lines the lenses and the scenario
//! questions run once per part, each on that part's files and diff, and their
//! candidates meet again at the pre-panel dedup: one panel, one report, one
//! metrics row. Measured on ten Python PRs of 1,361 to 11,814 lines: one split
//! pass reported 32 labelled defects against 16 to 19 for one whole run, for
//! about twice the cost of that run.

use serde_json::{json, Value};
use tribunal_core::js;

/// A pull request is split when it changes more lines than this.
pub const SPLIT_ABOVE_LINES: f64 = 1000.0;
/// It is never cut into more parts than this.
pub const MAX_PARTS: usize = 4;

const TEST_DIRS: [&str; 5] = ["tests", "test", "testing", "unit", "integration"];
const WEIGHTLESS: [&str; 7] = [
    ".lock",
    "lock.json",
    "lock.yaml",
    ".svg",
    ".min.js",
    ".snap",
    ".ipynb",
];

/// The path a file sorts by: test directories, `test_` prefixes and `_test`
/// suffixes dropped, and a leading `src/` or package directory named after the
/// repository dropped, so a test sits next to the code it tests.
fn module_key(path: &str, repo_name: &str) -> Vec<String> {
    let mut parts: Vec<&str> = path.split('/').collect();
    let name = parts.pop().unwrap_or("");
    let mut dirs: Vec<String> = parts
        .into_iter()
        .filter(|c| !TEST_DIRS.contains(c))
        .map(str::to_owned)
        .collect();
    let repo = repo_name.to_lowercase();
    while dirs.first().is_some_and(|d| d == "src" || *d == repo) {
        dirs.remove(0);
    }
    let name = name.strip_prefix("test_").unwrap_or(name);
    let name = name
        .strip_suffix("_test.py")
        .map_or_else(|| name.to_owned(), |stem| format!("{stem}.py"));
    dirs.push(name);
    dirs
}

fn weight(path: &str, churn: f64) -> f64 {
    if WEIGHTLESS.iter().any(|s| path.ends_with(s)) {
        0.0
    } else {
        churn.max(0.0)
    }
}

/// How many parts a pull request of `churn` changed lines is cut into: one
/// (no split) up to [`SPLIT_ABOVE_LINES`], then one per thousand lines, at
/// most [`MAX_PARTS`].
#[must_use]
pub fn part_count(churn: f64) -> usize {
    if churn <= SPLIT_ABOVE_LINES {
        return 1;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let k = (churn / SPLIT_ABOVE_LINES).ceil() as usize;
    k.clamp(1, MAX_PARTS)
}

/// Cuts `files` (path, changed lines) into contiguous parts of the list sorted
/// by [`module_key`]: [`part_count`] parts of 0.4 to 1.5 times the even share
/// (relaxed until a cut fits), choosing the cuts between files whose
/// directories share the shortest prefix. One part means no split.
#[must_use]
pub fn plan_parts(files: &[(String, f64)], repo_name: &str) -> Vec<Vec<String>> {
    let mut order: Vec<(Vec<String>, String, f64)> = files
        .iter()
        .map(|(p, c)| (module_key(p, repo_name), p.clone(), weight(p, *c)))
        .collect();
    order.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let churn: f64 = order.iter().map(|o| o.2).sum();
    let weighted = order.iter().filter(|o| o.2 > 0.0).count();
    let k = part_count(churn).min(weighted);
    if k <= 1 {
        return vec![order.into_iter().map(|o| o.1).collect()];
    }
    let n = order.len();
    let mut pre = vec![0.0; n + 1];
    for (i, o) in order.iter().enumerate() {
        pre[i + 1] = pre[i] + o.2;
    }
    // The cost of a cut before file i: how many leading directories it
    // shares with file i - 1. A cut between two top-level modules costs 0.
    let cut_cost: Vec<usize> = (0..n)
        .map(|i| {
            if i == 0 {
                return 0;
            }
            let (a, b) = (&order[i - 1].0, &order[i].0);
            let (a, b) = (&a[..a.len() - 1], &b[..b.len() - 1]);
            a.iter().zip(b).take_while(|(x, y)| x == y).count()
        })
        .collect();
    let heaviest = order.iter().map(|o| o.2).fold(0.0, f64::max);
    #[allow(clippy::cast_precision_loss)]
    let share = churn / k as f64;
    let (mut cap, mut floor) = ((1.5 * share).max(heaviest), 0.4 * share);
    let mut rounds = 0;
    loop {
        let mut best = vec![vec![usize::MAX; n + 1]; k + 1];
        let mut back = vec![vec![0usize; n + 1]; k + 1];
        best[0][0] = 0;
        for j in 1..=k {
            for e in 1..=n {
                for s in 0..e {
                    let size = pre[e] - pre[s];
                    if best[j - 1][s] == usize::MAX || size < floor || size > cap {
                        continue;
                    }
                    let c = best[j - 1][s] + if s > 0 { cut_cost[s] } else { 0 };
                    if c < best[j][e] {
                        best[j][e] = c;
                        back[j][e] = s;
                    }
                }
            }
        }
        if best[k][n] != usize::MAX {
            let mut cuts = Vec::with_capacity(k);
            let mut e = n;
            for j in (1..=k).rev() {
                let s = back[j][e];
                cuts.push((s, e));
                e = s;
            }
            cuts.reverse();
            return cuts
                .into_iter()
                .map(|(s, e)| order[s..e].iter().map(|o| o.1.clone()).collect())
                .collect();
        }
        // Each round widens the bounds; after enough of them any cut of
        // k non-empty parts fits, so the loop ends.
        rounds += 1;
        if rounds >= 40 {
            (cap, floor) = (f64::INFINITY, 0.0);
        } else {
            cap *= 1.25;
            floor *= 0.8;
        }
    }
}

/// The files and changed lines of a PR context, from `fileChurn`, falling back
/// to zero lines for a file it does not list.
#[must_use]
pub fn file_churn(pr_context: &Value, files: &[String]) -> Vec<(String, f64)> {
    let churn = js::get(pr_context, "fileChurn").and_then(Value::as_array);
    files
        .iter()
        .map(|f| {
            let c = churn
                .into_iter()
                .flatten()
                .find(|e| js::get(e, "file").and_then(Value::as_str) == Some(f.as_str()))
                .and_then(|e| js::get(e, "churn"))
                .and_then(Value::as_f64)
                .filter(|c| c.is_finite())
                .unwrap_or(0.0);
            (f.clone(), c)
        })
        .collect()
}

/// The two paths a `diff --git` header names, unquoted or in git's quoted
/// form (`"a/caf\303\251.py"`), without their `a/` and `b/` prefixes.
pub(crate) fn header_paths(line: &str) -> Vec<String> {
    let rest = line.trim_end().trim_start_matches("diff --git ");
    if rest.starts_with('"') || rest.ends_with('"') {
        let mut paths = Vec::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '"' {
                let mut bytes = Vec::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some(d @ '0'..='7') => {
                                let mut v = d.to_digit(8).unwrap_or(0);
                                for _ in 0..2 {
                                    if let Some(e) = chars.peek().and_then(|e| e.to_digit(8)) {
                                        v = v * 8 + e;
                                        chars.next();
                                    }
                                }
                                bytes.push(u8::try_from(v).unwrap_or(b'?'));
                            }
                            Some('t') => bytes.push(b'\t'),
                            Some('n') => bytes.push(b'\n'),
                            Some(o) => bytes.extend(o.to_string().as_bytes()),
                            None => {}
                        },
                        o => bytes.extend(o.to_string().as_bytes()),
                    }
                }
                paths.push(String::from_utf8_lossy(&bytes).into_owned());
            } else if c != ' ' {
                let mut word = c.to_string();
                while let Some(&n) = chars.peek() {
                    if n == ' ' {
                        break;
                    }
                    word.push(n);
                    chars.next();
                }
                paths.push(word);
            }
        }
        return paths
            .into_iter()
            .map(|p| p.get(2..).unwrap_or("").to_owned())
            .collect();
    }
    let rest = rest.strip_prefix("a/").unwrap_or(rest);
    vec![
        rest.split(" b/").next().unwrap_or("").to_owned(),
        rest.rsplit(" b/").next().unwrap_or("").to_owned(),
    ]
}

/// A copy of `pr_context` narrowed to `keep`: its files, its `fileChurn`
/// entries, and the sections of the diff that touch them, written beside the
/// diff as `<diff>.<tag>`, with the counts that follow.
///
/// # Errors
/// When the diff cannot be read or the part cannot be written.
pub fn restrict(pr_context: &Value, keep: &[String], tag: &str) -> Result<Value, String> {
    let mut out = pr_context.clone();
    let kept = |path: &str| keep.iter().any(|k| k == path);
    let diff_path = js::get(pr_context, "diffPath")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if !diff_path.is_empty() {
        let text = std::fs::read_to_string(&diff_path)
            .map_err(|e| format!("cannot read {diff_path}: {e}"))?;
        let (mut part, mut on, mut added, mut removed) = (String::new(), false, 0u64, 0u64);
        for line in text.split_inclusive('\n') {
            if line.starts_with("diff --git ") {
                on = header_paths(line).iter().any(|p| kept(p));
            }
            if on {
                if line.starts_with('+') && !line.starts_with("+++") {
                    added += 1;
                } else if line.starts_with('-') && !line.starts_with("---") {
                    removed += 1;
                }
                part.push_str(line);
            }
        }
        let path = format!("{diff_path}.{tag}");
        std::fs::write(&path, &part).map_err(|e| format!("cannot write {path}: {e}"))?;
        out["diffPath"] = json!(path);
        out["diffBytes"] = json!(part.len());
        out["additions"] = json!(added);
        out["deletions"] = json!(removed);
    }
    if let Some(entries) = js::get(pr_context, "fileChurn").and_then(Value::as_array) {
        let narrowed: Vec<Value> = entries
            .iter()
            .filter(|e| js::get(e, "file").and_then(Value::as_str).is_some_and(kept))
            .cloned()
            .collect();
        if diff_path.is_empty() {
            // No diff to count from: the part's size is its files' churn.
            let churn: f64 = narrowed
                .iter()
                .filter_map(|e| js::get(e, "churn").and_then(Value::as_f64))
                .sum();
            out["additions"] = json!(churn);
            out["deletions"] = json!(0);
        }
        out["fileChurn"] = Value::Array(narrowed);
    }
    let files: Vec<String> = js::get(pr_context, "files")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(Value::as_str)
        .filter(|f| kept(f))
        .map(str::to_owned)
        .collect();
    out["fileCount"] = json!(files.len());
    out["files"] = json!(files);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(p: &str, c: f64) -> (String, f64) {
        (p.to_owned(), c)
    }

    #[test]
    fn a_pr_up_to_the_threshold_is_one_part() {
        assert_eq!(part_count(1000.0), 1);
        assert_eq!(part_count(1001.0), 2);
        assert_eq!(part_count(2994.0), 3);
        assert_eq!(part_count(50_000.0), MAX_PARTS);
        let files = [f("a/x.py", 600.0), f("b/y.py", 400.0)];
        assert_eq!(plan_parts(&files, "acme").len(), 1);
    }

    #[test]
    fn a_test_sorts_next_to_the_code_it_tests() {
        assert_eq!(
            module_key("tests/providers/aws/test_ec2.py", "acme"),
            module_key("acme/providers/aws/ec2.py", "acme")
        );
        assert_eq!(
            module_key("src/acme/io/reader_test.py", "acme"),
            module_key("src/acme/io/reader.py", "acme")
        );
    }

    #[test]
    fn parts_follow_module_boundaries_and_keep_tests_with_code() {
        let files = [
            f("acme/services/account/check.py", 500.0),
            f("acme/services/account/service.py", 400.0),
            f("tests/services/account/test_check.py", 300.0),
            f("acme/services/r2/check.py", 500.0),
            f("tests/services/r2/test_check.py", 400.0),
            f("acme/services/workers/check.py", 600.0),
            f("tests/services/workers/test_check.py", 300.0),
            f("uv.lock", 5000.0),
        ];
        let parts = plan_parts(&files, "acme");
        assert_eq!(parts.len(), 3, "{parts:?}");
        for part in &parts {
            let services: std::collections::BTreeSet<&str> = part
                .iter()
                .filter_map(|p| p.split("services/").nth(1))
                .map(|rest| rest.split('/').next().unwrap_or(""))
                .collect();
            assert!(services.len() <= 1, "a part mixes services: {part:?}");
        }
        let all: usize = parts.iter().map(Vec::len).sum();
        assert_eq!(all, files.len(), "every file lands in exactly one part");
    }

    #[test]
    fn weightless_files_never_hang_the_cut() {
        let files = [
            f("a/big.py", 1500.0),
            f("package-lock.json", 900.0),
            f("img.svg", 10.0),
        ];
        assert_eq!(plan_parts(&files, "acme").len(), 1);
        let files = [
            f("a/x.py", 1500.0),
            f("b/y.py", 1500.0),
            f("uv.lock", 9000.0),
        ];
        let parts = plan_parts(&files, "acme");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts.iter().map(Vec::len).sum::<usize>(), 3);
    }

    #[test]
    fn header_paths_read_plain_and_quoted_headers() {
        assert_eq!(
            header_paths("diff --git a/src/x.py b/src/x.py\n"),
            vec!["src/x.py", "src/x.py"]
        );
        assert_eq!(
            header_paths("diff --git \"a/caf\\303\\251.py\" \"b/caf\\303\\251.py\"\n"),
            vec!["caf\u{e9}.py", "caf\u{e9}.py"]
        );
        assert_eq!(
            header_paths("diff --git a/old.py b/new.py"),
            vec!["old.py", "new.py"]
        );
    }

    #[test]
    fn one_huge_file_does_not_stop_the_cut() {
        let files = [
            f("a/big.py", 4000.0),
            f("b/x.py", 300.0),
            f("c/y.py", 300.0),
        ];
        let parts = plan_parts(&files, "acme");
        assert_eq!(parts.len(), 3);
        assert_eq!(parts.iter().map(Vec::len).sum::<usize>(), 3);
    }

    #[test]
    fn restrict_keeps_the_part_files_diff_and_churn() {
        let dir = std::env::temp_dir().join(format!("tribunal-split-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let diff = dir.join("d.patch");
        std::fs::write(
            &diff,
            "diff --git a/src/a/x.py b/src/a/x.py\n--- a/src/a/x.py\n+++ b/src/a/x.py\n@@ -1 +1,2 @@\n-old\n+new\n+more\ndiff --git a/src/b/y.py b/src/b/y.py\n--- a/src/b/y.py\n+++ b/src/b/y.py\n@@ -1 +1 @@\n-b\n+B\n",
        )
        .unwrap();
        let pr = json!({
            "files": ["src/a/x.py", "src/b/y.py"], "fileCount": 2,
            "fileChurn": [{"file": "src/a/x.py", "churn": 3}, {"file": "src/b/y.py", "churn": 2}],
            "diffPath": diff.to_string_lossy(), "additions": 3, "deletions": 2, "title": "t"
        });
        let part = restrict(&pr, &["src/a/x.py".to_owned()], "part1").unwrap();
        assert_eq!(part["files"], json!(["src/a/x.py"]));
        assert_eq!(part["fileCount"], json!(1));
        assert_eq!(
            (part["additions"].clone(), part["deletions"].clone()),
            (json!(2), json!(1))
        );
        assert_eq!(
            part["fileChurn"],
            json!([{"file": "src/a/x.py", "churn": 3}])
        );
        assert_eq!(part["title"], json!("t"));
        let text = std::fs::read_to_string(part["diffPath"].as_str().unwrap()).unwrap();
        assert!(text.contains("src/a/x.py") && !text.contains("src/b/y.py"));
        assert!(part["diffPath"].as_str().unwrap().ends_with(".part1"));
        let mut no_diff = pr.clone();
        no_diff["diffPath"] = json!("");
        let part = restrict(&no_diff, &["src/b/y.py".to_owned()], "part2").unwrap();
        assert_eq!(
            (part["additions"].clone(), part["deletions"].clone()),
            (json!(2.0), json!(0))
        );
        assert_eq!(
            pr["files"],
            json!(["src/a/x.py", "src/b/y.py"]),
            "the whole context is untouched"
        );
        assert_eq!(
            file_churn(&pr, &["src/b/y.py".to_owned(), "nope".to_owned()]),
            vec![("src/b/y.py".to_owned(), 2.0), ("nope".to_owned(), 0.0)]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
