//! Findings about code the pull request did not change.
//!
//! A finding is marked [`PRE_EXISTING_CODE`] when every line of the code it
//! quotes is in the file at the reviewed head and none of those lines is one
//! the diff adds. That is a fact about lines, decided without a model, the
//! way SonarQube dates an issue by the last commit of its line. It is not a
//! claim about behaviour, so one case is taken out: when a line the pull
//! request adds refers to the top-level declaration that holds the quote,
//! the pull request newly calls that code and the finding is not marked
//! ([`NEWLY_CALLED_CODE`] says so instead). A reference from another file
//! counts only when it binds to that declaration through an import or a
//! `require`; one from the same file, by name. A pull request can still break
//! old code without calling it anew (by changing what a function it calls
//! does, or by fixing one copy of a pattern and not another), and such a
//! finding is marked. The mark is a label in the report: a marked finding
//! still counts toward the verdict.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{json, Value};
use tribunal_context::ast_bindings::binding_refs;
use tribunal_context::import_adjacency::source_ext;
use tribunal_context::ts_scan::{declarations, has_word, is_test, read_aliases};
use tribunal_core::js;
use tribunal_core::lang::typescript::TYPESCRIPT;
use tribunal_core::lang::{has_plain_word, language_of, Language};

/// Where a finding keeps the quotes each source gave for it.
const EVIDENCE_BY_SOURCE: &str = "evidenceBySource";

/// The finding field the verdict, the verdict basis and the row's `blocking`
/// read to keep a finding about unchanged code from blocking.
pub const PRE_EXISTING_CODE: &str = "preExistingCode";

/// Set instead of [`PRE_EXISTING_CODE`] on a finding whose quoted lines are
/// all unchanged but whose code the pull request newly calls.
pub const NEWLY_CALLED_CODE: &str = "newlyCalledCode";

/// A quoted line shorter than this, once trimmed, is too generic to place.
const MIN_QUOTE_LINE: usize = 8;

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A merged finding's evidence prefixes each source's quote with its lens,
/// `[correctness] `; the prefix is not code, so it is dropped before the
/// quote is looked up.
fn without_lens_tag(line: &str) -> &str {
    let t = line.trim_start();
    if let Some(rest) = t.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let tag = &rest[..end];
            if !tag.is_empty()
                && tag
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return &rest[end + 1..];
            }
        }
    }
    t
}

/// The head path a `+++ ` line names: git ends it with a tab when the path
/// holds a space, and quotes it when the path holds other special bytes.
fn plus_path(path: &str) -> Option<String> {
    let path = path.trim_end_matches(['\t', '\r']);
    if path.starts_with('"') {
        return crate::util::header_paths(&format!("diff --git {path} {path}")).pop();
    }
    path.strip_prefix("b/").map(str::to_owned)
}

/// The finding's path relative to the checkout: `./` dropped, and an
/// absolute path inside `head_root` made relative. A path that cannot be made
/// relative gives `None`.
fn relative_path(file: &str, head_root: &Path) -> Option<String> {
    let p = Path::new(file);
    let rel = if p.is_absolute() {
        let root = head_root
            .canonicalize()
            .unwrap_or_else(|_| head_root.to_path_buf());
        let full = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        // The diff's paths use `/` on every platform.
        full.strip_prefix(&root)
            .or_else(|_| p.strip_prefix(head_root))
            .ok()?
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    } else {
        let mut f = file;
        while let Some(rest) = f.strip_prefix("./") {
            f = rest;
        }
        f.to_owned()
    };
    (!rel.is_empty() && !rel.starts_with("../")).then_some(rel)
}

/// The lines each file gains in a unified diff, by their number at the head.
#[must_use]
pub fn added_lines(diff: &str) -> HashMap<String, HashSet<u64>> {
    let mut out: HashMap<String, HashSet<u64>> = HashMap::new();
    let mut file: Option<String> = None;
    let mut next: Option<u64> = None;
    for line in diff.lines() {
        if let Some(path) = line.strip_prefix("+++ ") {
            file = plus_path(path);
            next = None;
            continue;
        }
        if line.starts_with("--- ") || line.starts_with("diff --git ") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            next = rest
                .split_whitespace()
                .find_map(|t| t.strip_prefix('+'))
                .and_then(|t| t.split(',').next())
                .and_then(|n| n.parse().ok());
            continue;
        }
        let (Some(f), Some(n)) = (file.as_ref(), next) else {
            continue;
        };
        if line.starts_with('+') {
            out.entry(f.clone()).or_default().insert(n);
            next = Some(n + 1);
        } else if !line.starts_with('-') && !line.starts_with('\\') {
            next = Some(n + 1);
        }
    }
    out
}

/// Whether every quoted line of `finding` sits, unchanged, in its file at
/// `head_root`. A finding with no usable quote, a file that cannot be read,
/// or a quoted line that is not in the file is not marked.
#[must_use]
pub fn is_pre_existing_code(
    finding: &Value,
    head_root: &Path,
    added: &HashMap<String, HashSet<u64>>,
) -> bool {
    unchanged_quote(finding, head_root, added).is_some()
}

/// The file, its text at the head, and where each quoted line sits there (the
/// copy nearest the finding's own line), when every quoted line is in the file
/// and none is a line the diff adds.
fn unchanged_quote(
    finding: &Value,
    head_root: &Path,
    added: &HashMap<String, HashSet<u64>>,
) -> Option<(String, String, Vec<u64>)> {
    let file = relative_path(js::get(finding, "file").and_then(Value::as_str)?, head_root)?;
    let file = file.as_str();
    // A merged finding keeps each source's quote apart. Only its joined
    // `evidence` carries `[lens] ` tags, read when a row predates the field.
    let lines: Vec<&str> = match js::get(finding, EVIDENCE_BY_SOURCE).and_then(Value::as_array) {
        Some(sources) => sources
            .iter()
            .filter_map(|e| js::get(e, "evidence").and_then(Value::as_str))
            .flat_map(str::lines)
            .collect(),
        None => {
            let evidence = js::get(finding, "evidence")
                .and_then(Value::as_str)
                .unwrap_or("")
                .lines();
            if js::get(finding, "mergedFrom").is_some() {
                evidence.map(without_lens_tag).collect()
            } else {
                evidence.collect()
            }
        }
    };
    let changed = added.get(file);
    let near = js::get(finding, "line")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // The plain lens asks for no quote, and a dedup merge writes its missing
    // evidence as `undefined`: such a finding is judged by its own line.
    if lines.iter().all(|l| matches!(l.trim(), "" | "undefined")) {
        let text = std::fs::read_to_string(head_root.join(file)).ok()?;
        let real = near > 0 && text.lines().nth(near as usize - 1).is_some();
        if !real || changed.is_some_and(|c| c.contains(&near)) {
            return None;
        }
        return Some((file.to_owned(), text, vec![near]));
    }
    if lines
        .iter()
        .all(|l| l.trim().is_empty() || l.contains("No relevant quotes found"))
    {
        return None;
    }
    let quoted: Vec<String> = lines
        .iter()
        .map(|l| norm(l))
        .filter(|l| l.len() >= MIN_QUOTE_LINE && !l.contains("No relevant quotes found"))
        .collect();
    if quoted.is_empty() {
        return None;
    }
    let text = std::fs::read_to_string(head_root.join(file)).ok()?;
    let head: Vec<String> = text.lines().map(norm).collect();
    // A line too short to place still counts when it is exactly a line the
    // diff adds: `return;` can be the defect.
    let short_added = lines.iter().map(|l| norm(l)).any(|s| {
        !s.is_empty()
            && s.len() < MIN_QUOTE_LINE
            && changed.is_some_and(|c| {
                c.iter()
                    .any(|&n| head.get(n as usize - 1).is_some_and(|h| *h == s))
            })
    });
    if short_added {
        return None;
    }
    let mut at = Vec::new();
    for q in &quoted {
        let hits: Vec<u64> = head
            .iter()
            .enumerate()
            .filter(|(_, h)| h.contains(q.as_str()))
            .map(|(i, _)| i as u64 + 1)
            .collect();
        if hits.is_empty() || hits.iter().any(|n| changed.is_some_and(|c| c.contains(n))) {
            return None;
        }
        at.extend(hits.iter().min_by_key(|n| n.abs_diff(near)));
    }
    Some((file.to_owned(), text, at))
}

/// A top-level declaration and the lines it runs over, to the line before
/// the next one.
struct Span {
    name: String,
    exported: bool,
    at: usize,
    end: usize,
}

fn spans(language: &Language, text: &str) -> Vec<Span> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<Span> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if let Some(d) = (language.declaration)(l) {
            if let Some(last) = out.last_mut() {
                last.end = i;
            }
            out.push(Span {
                name: d.name,
                exported: d.exported,
                at: i + 1,
                end: lines.len(),
            });
        }
    }
    out
}

/// [`newly_called`] for a language with no import resolver: a reference from
/// another file counts when that file has an import line naming this file's
/// module and an added line names the declaration.
fn newly_called_by_name(
    language: &Language,
    file: &str,
    text: &str,
    at: &[u64],
    head_root: &Path,
    added: &HashMap<String, HashSet<u64>>,
) -> bool {
    let all = spans(language, text);
    let holding: Vec<&Span> = all
        .iter()
        .filter(|d| at.iter().any(|&n| d.at as u64 <= n && n <= d.end as u64))
        .collect();
    if holding.is_empty() {
        return false;
    }
    let names = |lines: &[&str], n: usize, d: &Span| {
        lines
            .get(n - 1)
            .is_some_and(|l| !(language.is_comment)(l) && has_plain_word(l, &d.name))
    };
    let own: Vec<&str> = text.split('\n').collect();
    for (other, lines) in added {
        if (language.is_test)(other) || !language.is_source(other) {
            continue;
        }
        if other == file {
            let hit = holding.iter().any(|d| {
                lines.iter().any(|&n| {
                    let n = n as usize;
                    n >= 1 && (n < d.at || n > d.end) && names(&own, n, d)
                })
            });
            if hit {
                return true;
            }
            continue;
        }
        let Ok(content) = std::fs::read_to_string(head_root.join(other)) else {
            continue;
        };
        let theirs: Vec<&str> = content.split('\n').collect();
        if !theirs.iter().any(|l| (language.imports_module)(l, file)) {
            continue;
        }
        let hit = holding.iter().filter(|d| d.exported).any(|d| {
            lines
                .iter()
                .any(|&n| n >= 1 && names(&theirs, n as usize, d))
        });
        if hit {
            return true;
        }
    }
    false
}

/// Whether a line the diff adds, outside test files, refers to a top-level
/// declaration of `file` that holds one of the lines at `at`: through an
/// import or a `require` bound to it from another file, or by name from
/// elsewhere in `file`. A TypeScript or JavaScript file binds imports through
/// the syntax tree; a file of another language goes by name
/// ([`newly_called_by_name`]).
#[must_use]
pub fn newly_called(
    file: &str,
    text: &str,
    at: &[u64],
    head_root: &Path,
    added: &HashMap<String, HashSet<u64>>,
) -> bool {
    match language_of(file) {
        Some(l) if !std::ptr::eq(l, &TYPESCRIPT) => {
            return newly_called_by_name(l, file, text, at, head_root, added)
        }
        _ => {}
    }
    let decls = declarations(text);
    let holding: Vec<_> = decls
        .iter()
        .filter(|d| at.iter().any(|&n| d.at as u64 <= n && n <= d.end as u64))
        .collect();
    if holding.is_empty() {
        return false;
    }
    let tsconfig = std::fs::read_to_string(head_root.join("tsconfig.json")).ok();
    let aliases = read_aliases(tsconfig.as_deref());
    let own: Vec<&str> = text.split('\n').collect();
    for (other, lines) in added {
        if is_test(other) || source_ext(other).is_none() {
            continue;
        }
        if other == file {
            let hit = holding.iter().any(|d| {
                lines.iter().any(|&n| {
                    let n = n as usize;
                    (n < d.at || n > d.end)
                        && own
                            .get(n - 1)
                            .is_some_and(|l| !(TYPESCRIPT.is_comment)(l) && has_word(l, &d.name))
                })
            });
            if hit {
                return true;
            }
            continue;
        }
        let Ok(content) = std::fs::read_to_string(head_root.join(other)) else {
            continue;
        };
        for d in holding.iter().filter(|d| d.exported) {
            let bound = binding_refs(other, &content, file, &d.export_as, &aliases);
            if bound.is_some_and(|b| b.refs.iter().any(|r| lines.contains(&(r.line as u64)))) {
                return true;
            }
        }
    }
    false
}

/// What [`mark_pre_existing`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Marked {
    /// Findings marked [`PRE_EXISTING_CODE`].
    pub pre_existing: usize,
    /// Findings on unchanged lines left unmarked because the pull request
    /// newly calls their code ([`NEWLY_CALLED_CODE`]).
    pub newly_called: usize,
}

/// Marks every kept result whose finding is about unchanged code the pull
/// request does not newly call, and counts what it marked and spared.
pub fn mark_pre_existing(surviving: &mut [Value], head_root: &Path, diff: &str) -> Marked {
    mark(surviving, head_root, diff, false)
}

/// [`mark_pre_existing`] for review-plain, which only labels: a finding must
/// quote code, and its file must be in a language whose calls tribunal
/// parses, since otherwise whether the pull request newly calls that code
/// cannot be told.
pub fn label_pre_existing(rows: &mut [Value], head_root: &Path, diff: &str) -> Marked {
    mark(rows, head_root, diff, true)
}

fn quotes_code(finding: &Value) -> bool {
    js::get(finding, "evidence")
        .and_then(Value::as_str)
        .is_some_and(|e| {
            e.lines().any(|l| {
                !matches!(l.trim(), "" | "undefined") && !l.contains("No relevant quotes found")
            })
        })
}

fn mark(surviving: &mut [Value], head_root: &Path, diff: &str, strict: bool) -> Marked {
    let added = added_lines(diff);
    let mut out = Marked::default();
    for r in surviving.iter_mut() {
        let Some(found) = js::get(r, "finding")
            .filter(|f| !strict || quotes_code(f))
            .and_then(|f| unchanged_quote(f, head_root, &added))
        else {
            continue;
        };
        let (file, text, at) = found;
        if strict && language_of(&file).is_none() {
            continue;
        }
        let field = if newly_called(&file, &text, &at, head_root, &added) {
            out.newly_called += 1;
            NEWLY_CALLED_CODE
        } else {
            out.pre_existing += 1;
            PRE_EXISTING_CODE
        };
        if let Some(Value::Object(f)) = r.get_mut("finding") {
            f.insert(field.into(), json!(true));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "diff --git a/src/a.ts b/src/a.ts\n--- a/src/a.ts\n+++ b/src/a.ts\n@@ -1,3 +1,4 @@\n const x = 1;\n+const added = compute(x);\n const old = legacy(x);\n-gone();\n const tail = 2;\n";

    #[test]
    fn added_lines_counts_head_line_numbers() {
        let a = added_lines(DIFF);
        assert_eq!(a["src/a.ts"], HashSet::from([2]));
    }

    fn head(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "tribunal-pre-existing-{}-{name}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/a.ts"),
            "const x = 1;\nconst added = compute(x);\nconst old = legacy(x);\nconst tail = 2;\n",
        )
        .unwrap();
        std::fs::write(root.join("src/new.ts"), "export const fresh = build();\n").unwrap();
        root
    }

    fn finding(file: &str, evidence: &str) -> Value {
        json!({"file": file, "line": 3, "evidence": evidence})
    }

    #[test]
    fn a_quote_on_unchanged_lines_is_pre_existing_code() {
        let a = added_lines(DIFF);
        let root = head("a_quote_on_u");
        assert!(is_pre_existing_code(
            &finding("src/a.ts", "const old = legacy(x);"),
            &root,
            &a
        ));
        assert!(is_pre_existing_code(
            &finding("src/a.ts", "const x = 1;\n   const   old = legacy(x);"),
            &root,
            &a
        ));
    }

    #[test]
    fn added_lines_read_paths_with_a_space_or_quoted() {
        let d = "diff --git a/My App/v.ts b/My App/v.ts\n--- a/My App/v.ts\t\n+++ b/My App/v.ts\t\n@@ -1 +1,2 @@\n a\n+b\n\
diff --git \"a/caf\\303\\251.py\" \"b/caf\\303\\251.py\"\n--- \"a/caf\\303\\251.py\"\n+++ \"b/caf\\303\\251.py\"\n@@ -0,0 +1 @@\n+x = 1\n";
        let a = added_lines(d);
        assert_eq!(a["My App/v.ts"], HashSet::from([2]));
        assert_eq!(a["caf\u{e9}.py"], HashSet::from([1]));
    }

    #[test]
    fn a_path_with_a_dot_slash_or_the_checkout_prefix_is_the_diff_path() {
        let a = added_lines(DIFF);
        let root = head("rel_path");
        let abs = root.join("src/a.ts").to_string_lossy().into_owned();
        for file in ["./src/a.ts", abs.as_str()] {
            assert!(
                !is_pre_existing_code(&finding(file, "const added = compute(x);"), &root, &a),
                "{file}"
            );
            assert!(
                is_pre_existing_code(&finding(file, "const old = legacy(x);"), &root, &a),
                "{file}"
            );
        }
        assert!(!is_pre_existing_code(
            &finding("/elsewhere/src/a.ts", "const old = legacy(x);"),
            &root,
            &a
        ));
    }

    #[test]
    fn a_short_quoted_line_the_diff_adds_keeps_the_mark_off() {
        let d = "diff --git a/src/s.ts b/src/s.ts\n--- a/src/s.ts\n+++ b/src/s.ts\n@@ -1,2 +1,3 @@\n function stop(x) {\n+  return;\n   cleanup(x, true);\n";
        let root = head("short_line");
        std::fs::write(
            root.join("src/s.ts"),
            "function stop(x) {\n  return;\n  cleanup(x, true);\n",
        )
        .unwrap();
        let a = added_lines(d);
        let f =
            json!({"file": "src/s.ts", "line": 2, "evidence": "  return;\n  cleanup(x, true);"});
        assert!(!is_pre_existing_code(&f, &root, &a));
        let old_only = json!({"file": "src/s.ts", "line": 3, "evidence": "  cleanup(x, true);"});
        assert!(is_pre_existing_code(&old_only, &root, &a));
    }

    #[test]
    fn the_label_needs_a_quote_and_a_parsed_language() {
        let root = head("unknown_lang");
        std::fs::write(root.join("src/lib.rs"), "fn old() {}\nfn other() {}\n").unwrap();
        let rust = || {
            vec![json!({"finding": {"file": "src/lib.rs", "line": 2, "evidence": "fn other() {}"}})]
        };
        let mut rows = rust();
        assert_eq!(label_pre_existing(&mut rows, &root, ""), Marked::default());
        assert!(rows[0]["finding"].get(PRE_EXISTING_CODE).is_none());
        let mut lens = rust();
        assert_eq!(mark_pre_existing(&mut lens, &root, "").pre_existing, 1);
        let unquoted = || vec![json!({"finding": {"file": "src/a.ts", "line": 3, "evidence": ""}})];
        assert_eq!(
            label_pre_existing(&mut unquoted(), &root, DIFF),
            Marked::default()
        );
        assert_eq!(
            mark_pre_existing(&mut unquoted(), &root, DIFF).pre_existing,
            1
        );
        let mut ts = vec![json!({"finding": finding("src/a.ts", "const old = legacy(x);")})];
        assert_eq!(label_pre_existing(&mut ts, &root, DIFF).pre_existing, 1);
    }

    #[test]
    fn a_finding_with_no_quote_is_judged_by_its_own_line() {
        let a = added_lines(DIFF);
        let root = head("no_quote");
        let plain = |line: u64| json!({"file": "src/a.ts", "line": line, "title": "t"});
        assert!(is_pre_existing_code(&plain(3), &root, &a));
        assert!(!is_pre_existing_code(&plain(2), &root, &a));
        assert!(!is_pre_existing_code(&plain(0), &root, &a));
        assert!(!is_pre_existing_code(&plain(99), &root, &a));
        let merged = json!({"file": "src/a.ts", "line": 3, "evidence": "[lens] undefined", "mergedFrom": []});
        assert!(is_pre_existing_code(&merged, &root, &a));
    }

    #[test]
    fn a_quote_touching_an_added_line_or_missing_is_not_marked() {
        let a = added_lines(DIFF);
        let root = head("a_quote_touc");
        assert!(!is_pre_existing_code(
            &finding("src/a.ts", "const added = compute(x);"),
            &root,
            &a
        ));
        assert!(!is_pre_existing_code(
            &finding(
                "src/a.ts",
                "const old = legacy(x);\nconst added = compute(x);"
            ),
            &root,
            &a
        ));
        assert!(!is_pre_existing_code(
            &finding("src/a.ts", "const nowhere = absent();"),
            &root,
            &a
        ));
        assert!(!is_pre_existing_code(
            &finding("src/a.ts", "No relevant quotes found"),
            &root,
            &a
        ));
        assert!(!is_pre_existing_code(&finding("src/a.ts", "x;"), &root, &a));
        assert!(!is_pre_existing_code(
            &finding("src/gone.ts", "const old = legacy(x);"),
            &root,
            &a
        ));
    }

    #[test]
    fn a_merged_finding_is_judged_on_its_quotes_without_the_lens_tags() {
        let a = added_lines(DIFF);
        let root = head("merged");
        assert!(is_pre_existing_code(
            &merged(
                "src/a.ts",
                "[correctness] const old = legacy(x);\n[scenario-question] const tail = 2;"
            ),
            &root,
            &a
        ));
        assert!(!is_pre_existing_code(
            &merged(
                "src/a.ts",
                "[correctness] const old = legacy(x);\n[security] const added = compute(x);"
            ),
            &root,
            &a
        ));
        assert!(is_pre_existing_code(
            &merged(
                "src/a.ts",
                "[correctness] const old = legacy(x);\n[security] No relevant quotes found"
            ),
            &root,
            &a
        ));
        assert!(!is_pre_existing_code(
            &merged(
                "src/a.ts",
                "[correctness] No relevant quotes found\n[security] No relevant quotes found"
            ),
            &root,
            &a
        ));
    }

    fn merged(file: &str, evidence: &str) -> Value {
        let mut f = finding(file, evidence);
        f["mergedFrom"] = json!(["correctness", "security"]);
        f
    }

    const BRACKET_DIFF: &str = "diff --git a/src/b.ts b/src/b.ts\n--- a/src/b.ts\n+++ b/src/b.ts\n@@ -1,2 +1,3 @@\n const x = 1;\n+[second] = pair(x);\n [first] = pair(x);\n";

    fn bracket_head(name: &str) -> std::path::PathBuf {
        let root = head(name);
        std::fs::write(
            root.join("src/b.ts"),
            "const x = 1;\n[second] = pair(x);\n[first] = pair(x);\n",
        )
        .unwrap();
        root
    }

    #[test]
    fn a_quote_that_opens_with_a_bracket_keeps_it() {
        let a = added_lines(BRACKET_DIFF);
        let root = bracket_head("bracket");
        assert!(is_pre_existing_code(
            &finding("src/b.ts", "[first] = pair(x);"),
            &root,
            &a
        ));
        let mut f = merged(
            "src/b.ts",
            "[correctness] const x = 1;\n[first] = pair(x);\n[security] No relevant quotes found",
        );
        f[EVIDENCE_BY_SOURCE] = json!([
            {"lens": "correctness", "evidence": "const x = 1;\n[first] = pair(x);"},
            {"lens": "security", "evidence": "No relevant quotes found"},
        ]);
        assert!(is_pre_existing_code(&f, &root, &a));
        // Without the field the tags cannot be told from code: the second
        // line loses `[first]` and its rest is also on the added line.
        f.as_object_mut().unwrap().shift_remove(EVIDENCE_BY_SOURCE);
        assert!(!is_pre_existing_code(&f, &root, &a));
    }

    #[test]
    fn a_new_file_has_no_pre_existing_code() {
        let diff = "diff --git a/src/new.ts b/src/new.ts\nnew file mode 100644\n--- /dev/null\n+++ b/src/new.ts\n@@ -0,0 +1 @@\n+export const fresh = build();\n";
        let root = head("a_new_file_h");
        assert!(!is_pre_existing_code(
            &finding("src/new.ts", "export const fresh = build();"),
            &root,
            &added_lines(diff)
        ));
    }

    #[test]
    fn mark_pre_existing_marks_only_the_unchanged_code_finding() {
        let root = head("mark_pre_exi");
        let mut surviving = vec![
            json!({"survived": true, "finding": finding("src/a.ts", "const old = legacy(x);")}),
            json!({"survived": true, "finding": finding("src/a.ts", "const added = compute(x);")}),
        ];
        assert_eq!(
            mark_pre_existing(&mut surviving, &root, DIFF).pre_existing,
            1
        );
        assert_eq!(surviving[0]["finding"][PRE_EXISTING_CODE], json!(true));
        assert!(surviving[1]["finding"].get(PRE_EXISTING_CODE).is_none());
    }

    /// A diff that adds exactly these head lines, one hunk per line.
    fn adds(lines: &[(&str, u64)]) -> String {
        let mut d = String::new();
        for (file, n) in lines {
            d.push_str(&format!(
                "diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n@@ -{n},0 +{n},1 @@\n+added\n"
            ));
        }
        d
    }

    fn caller_head(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "tribunal-pre-existing-{}-{name}",
            std::process::id()
        ));
        let files = [
            (
                "src/svc.ts",
                "export const helper = () => 1;\n\nexport const legacy = async (x) => {\n  const old = await fetchOld(x);\n  return old;\n};\n\nexport const again = () => legacy(2);\n",
            ),
            (
                "src/caller.ts",
                "import { legacy } from './svc';\n\nexport const run = async () => {\n  await legacy(1);\n};\n",
            ),
            (
                "src/caller.test.ts",
                "import { legacy } from './svc';\n\nit('runs', async () => {\n  await legacy(1);\n});\n",
            ),
            (
                "src/other.ts",
                "import { legacy } from './elsewhere';\n\nexport const go = () => {\n  legacy(3);\n};\n",
            ),
            (
                "src/old.js",
                "exports.legacyJs = function (x) {\n  const old = fetchOld(x);\n  return old;\n};\n",
            ),
            (
                "src/user.js",
                "const { legacyJs } = require('./old');\nlegacyJs(1);\n",
            ),
        ];
        for (f, body) in files {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), body).unwrap();
        }
        root
    }

    fn kept(file: &str, evidence: &str, line: u64) -> Value {
        json!({"survived": true, "finding": {"file": file, "line": line, "evidence": evidence}})
    }

    fn outcome(root: &Path, finding: Value, diff: &str) -> (Marked, Value) {
        let mut s = vec![finding];
        let m = mark_pre_existing(&mut s, root, diff);
        (m, s.remove(0)["finding"].clone())
    }

    #[test]
    fn unchanged_code_the_pull_request_newly_calls_is_not_marked() {
        let root = caller_head("new_caller");
        let quote = || kept("src/svc.ts", "const old = await fetchOld(x);", 4);
        // An added line in another file, bound to `legacy` by its import.
        let (m, f) = outcome(&root, quote(), &adds(&[("src/caller.ts", 4)]));
        assert_eq!(
            m,
            Marked {
                pre_existing: 0,
                newly_called: 1
            }
        );
        assert_eq!(f[NEWLY_CALLED_CODE], json!(true));
        assert!(f.get(PRE_EXISTING_CODE).is_none());
        // An added line elsewhere in the same file that names it.
        let (m, _) = outcome(&root, quote(), &adds(&[("src/svc.ts", 8)]));
        assert_eq!(m.newly_called, 1);
        // A `require` in a CommonJS file binds as an import does.
        let js = kept("src/old.js", "const old = fetchOld(x);", 2);
        let (m, _) = outcome(&root, js, &adds(&[("src/user.js", 2)]));
        assert_eq!(m.newly_called, 1);
    }

    fn python_head(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "tribunal-pre-existing-py-{}-{name}",
            std::process::id()
        ));
        let files = [
            (
                "pkg/widgets.py",
                "LIMIT = 3\n\ndef widget_names(items):\n    names = [fetch_old(i) for i in items]\n    return names\n\ndef again():\n    return widget_names([])\n",
            ),
            (
                "pkg/caller.py",
                "from pkg.widgets import widget_names\n\ndef run():\n    return widget_names([1])\n",
            ),
            (
                "pkg/test_caller.py",
                "from pkg.widgets import widget_names\n\ndef test_run():\n    assert widget_names([1])\n",
            ),
            (
                "pkg/other.py",
                "from pkg.gadgets import widget_names\n\ndef go():\n    return widget_names([2])\n",
            ),
            (
                "pkg/limits.py",
                "from pkg.widgets import widget_names\n\ndef cap():\n    # widget_names is capped\n    return 3\n",
            ),
        ];
        for (f, body) in files {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), body).unwrap();
        }
        root
    }

    #[test]
    fn a_python_def_the_pull_request_newly_calls_is_not_marked() {
        let root = python_head("new_caller");
        let quote = || kept("pkg/widgets.py", "names = [fetch_old(i) for i in items]", 4);
        // Another file that imports the module and names the def on an added line.
        let (m, f) = outcome(&root, quote(), &adds(&[("pkg/caller.py", 4)]));
        assert_eq!(
            m,
            Marked {
                pre_existing: 0,
                newly_called: 1
            }
        );
        assert_eq!(f[NEWLY_CALLED_CODE], json!(true));
        assert!(f.get(PRE_EXISTING_CODE).is_none());
        // An added line elsewhere in the same file.
        let (m, _) = outcome(&root, quote(), &adds(&[("pkg/widgets.py", 8)]));
        assert_eq!(m.newly_called, 1);
    }

    #[test]
    fn a_python_call_that_is_old_in_a_test_unimported_or_a_comment_keeps_the_mark() {
        let root = python_head("old_caller");
        for diff in [
            // The call is on an unchanged line.
            adds(&[("pkg/caller.py", 3)]),
            // A pytest file is not the pull request calling the code.
            adds(&[("pkg/test_caller.py", 4)]),
            // The name comes from another module.
            adds(&[("pkg/other.py", 4)]),
            // The added line only names it in a comment.
            adds(&[("pkg/limits.py", 4)]),
            // A line added inside the def that holds the quote.
            adds(&[("pkg/widgets.py", 5)]),
            // A line added to another declaration that does not name it.
            adds(&[("pkg/widgets.py", 1)]),
        ] {
            let quote = kept("pkg/widgets.py", "names = [fetch_old(i) for i in items]", 4);
            let (m, f) = outcome(&root, quote, &diff);
            assert_eq!(
                m,
                Marked {
                    pre_existing: 1,
                    newly_called: 0
                },
                "{diff}"
            );
            assert_eq!(f[PRE_EXISTING_CODE], json!(true));
        }
    }

    #[test]
    fn a_call_that_is_old_in_a_test_or_bound_elsewhere_keeps_the_mark() {
        let root = caller_head("old_caller");
        let quote = || kept("src/svc.ts", "const old = await fetchOld(x);", 4);
        for diff in [
            // The call to `legacy` is on an unchanged line.
            adds(&[("src/caller.ts", 2)]),
            // A test file's call is not the pull request calling the code.
            adds(&[("src/caller.test.ts", 4)]),
            // `legacy` here comes from another module.
            adds(&[("src/other.ts", 4)]),
            // A line added to the declaration that holds the quote.
            adds(&[("src/svc.ts", 5)]),
        ] {
            let (m, f) = outcome(&root, quote(), &diff);
            assert_eq!(
                m,
                Marked {
                    pre_existing: 1,
                    newly_called: 0
                },
                "{diff}"
            );
            assert_eq!(f[PRE_EXISTING_CODE], json!(true));
            assert!(f.get(NEWLY_CALLED_CODE).is_none());
        }
        // `helper` holds no quoted line, so calling it spares nothing.
        let mut s = vec![kept("src/svc.ts", "const old = await fetchOld(x);", 4)];
        std::fs::write(
            root.join("src/caller.ts"),
            "import { legacy, helper } from './svc';\n\nexport const run = async () => {\n  helper();\n};\n",
        )
        .unwrap();
        assert_eq!(
            mark_pre_existing(&mut s, &root, &adds(&[("src/caller.ts", 4)])).pre_existing,
            1
        );
    }

    #[test]
    fn added_lines_number_runs_of_added_and_removed_lines() {
        let d = "diff --git a/src/r.ts b/src/r.ts\n--- a/src/r.ts\n+++ b/src/r.ts\n@@ -10,4 +10,5 @@\n ctx\n+a\n+b\n-gone\n+c\n ctx2\n+d\n";
        assert_eq!(added_lines(d)["src/r.ts"], HashSet::from([11, 12, 13, 15]));
    }

    #[test]
    fn a_path_outside_the_checkout_gets_no_label() {
        let a = added_lines(DIFF);
        let root = head("outside");
        // From `src/`, `../src/a.ts` is a real file, but outside the checkout
        // the label is given for.
        assert!(!is_pre_existing_code(
            &finding("../src/a.ts", "const old = legacy(x);"),
            &root.join("src"),
            &a
        ));
    }

    #[test]
    fn a_finding_with_no_quote_on_the_last_line_is_judged() {
        let a = added_lines(DIFF);
        let root = head("last_line");
        let plain = json!({"file": "src/a.ts", "line": 4, "title": "t"});
        assert!(is_pre_existing_code(&plain, &root, &a));
    }

    #[test]
    fn an_undefined_quote_is_no_quote_for_the_label() {
        let root = head("undefined_quote");
        let mut rows =
            vec![json!({"finding": {"file": "src/a.ts", "line": 3, "evidence": "undefined"}})];
        assert_eq!(
            label_pre_existing(&mut rows, &root, DIFF),
            Marked::default()
        );
    }

    #[test]
    fn a_bracket_that_is_not_a_lens_tag_stays_in_the_quote() {
        let d = "diff --git a/src/b.ts b/src/b.ts\n--- a/src/b.ts\n+++ b/src/b.ts\n@@ -1,2 +1,3 @@\n const x = 1;\n+[second] = pair(x);\n [first, second] = pair(x);\n";
        let root = head("not_a_tag");
        std::fs::write(
            root.join("src/b.ts"),
            "const x = 1;\n[second] = pair(x);\n[first, second] = pair(x);\n",
        )
        .unwrap();
        let f = merged(
            "src/b.ts",
            "[correctness] const x = 1;\n[first, second] = pair(x);",
        );
        assert!(is_pre_existing_code(&f, &root, &added_lines(d)));
    }

    fn recursion_head(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "tribunal-pre-existing-rec-{}-{name}",
            std::process::id()
        ));
        let files = [
            (
                "src/rec.ts",
                "export const walk = (n) => {\n  const old = fetchOld(n);\n  return n ? walk(n - 1) : old; };\nexport const other = () => 2;\n",
            ),
            (
                "pkg/rec.py",
                "def walk(n):\n    old = fetch_old(n)\n    return walk(n - 1) if n else old\ndef other():\n    return 2\n",
            ),
            (
                "pkg/caller.py",
                "from pkg.rec import other\n\ndef run():\n    return other()\n",
            ),
        ];
        for (f, body) in files {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), body).unwrap();
        }
        root
    }

    #[test]
    fn a_declaration_naming_itself_is_not_a_new_call() {
        let root = recursion_head("self");
        for (file, quote) in [
            ("src/rec.ts", "const old = fetchOld(n);"),
            ("pkg/rec.py", "old = fetch_old(n)"),
        ] {
            // Its own first line and its own last line both name it.
            for line in [1, 3] {
                let diff = adds(&[(file, line)]);
                let (m, _) = outcome(&root, kept(file, quote, 2), &diff);
                assert_eq!(
                    m,
                    Marked {
                        pre_existing: 1,
                        newly_called: 0
                    },
                    "{diff}"
                );
            }
        }
    }

    #[test]
    fn a_call_to_the_next_declaration_spares_nothing() {
        let root = recursion_head("next");
        // The quote is the last line of `walk`; the added call is to `other`,
        // which starts on the line after it.
        let quote = kept("pkg/rec.py", "return walk(n - 1) if n else old", 3);
        let (m, _) = outcome(&root, quote, &adds(&[("pkg/caller.py", 4)]));
        assert_eq!(
            m,
            Marked {
                pre_existing: 1,
                newly_called: 0
            }
        );
    }
}
