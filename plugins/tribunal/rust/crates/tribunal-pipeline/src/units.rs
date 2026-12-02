//! `--lens-mode units`: the units of an end-to-end test diff, each reviewed
//! by its own checklist dispatch. Pure: the diff and the files at the head
//! commit in, the ordered units out. Playwright only.
//!
//! A unit is a `test(...)` or `setup(...)` call, or a `test.beforeAll`,
//! `beforeEach`, `afterAll` or `afterEach` hook, whose range touches a changed
//! line; an unchanged test of a changed test file that calls a changed helper
//! or uses a changed fixture; a changed helper file whose changed symbols no
//! picked test references; and a changed config file. The calls are found on
//! the source with its strings, comments and regex literals blanked, so a
//! `test(` inside one of them is not a unit.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;

/// `--max-units` when the flag is not given.
pub const DEFAULT_MAX_UNITS: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    Test,
    Setup,
    Hook,
    Helper,
    Config,
}

impl UnitKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::Setup => "setup",
            Self::Hook => "hook",
            Self::Helper => "helper",
            Self::Config => "config",
        }
    }

    fn is_test(self) -> bool {
        matches!(self, Self::Test | Self::Setup | Self::Hook)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub file: String,
    /// The enclosing `test.describe` titles and the test's own, joined with
    /// ` > `; the hook's name for a hook.
    pub name: String,
    pub kind: UnitKind,
    pub start_line: usize,
    pub end_line: usize,
    /// Why the picker chose it, as the unit's prompt says it.
    pub reason: String,
    /// The unit's own lines changed; false for a test picked through a
    /// changed helper or fixture.
    pub body_changed: bool,
    /// The changed helper symbols a test's body names.
    pub helpers_called: Vec<String>,
    /// A helper unit's changed symbols that no picked test names.
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickedUnits {
    /// At most `max`, in dispatch order.
    pub units: Vec<Unit>,
    /// The units past `max`, in the same order.
    pub not_reached: Vec<Unit>,
    /// Changed files no unit covers: a test file with no picked test (a test
    /// built in a loop with a computed title, or by a helper), or a file that
    /// could not be read at the head. Markdown, lockfiles and deleted files
    /// are not units and are not listed.
    pub uncovered_files: Vec<String>,
}

const GENERIC: &[&str] = &[
    "page",
    "goto",
    "state",
    "context",
    "response",
    "constructor",
    "super",
    "text",
    "body",
    "url",
    "request",
    "result",
    "data",
    "use",
];
const KEYWORDS: &[&str] = &[
    "if", "for", "while", "switch", "catch", "return", "await", "expect", "test", "setup",
    "function", "new", "throw", "else",
];
const LOCKFILES: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
];

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a valid pattern"))
}

fn test_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"(?m)^[ \t]*(test|setup)(?:\.(?:only|skip|fixme|fail|slow))?\(\s*(?:"(.*?)"|'(.*?)'|`(.*?)`)"#,
    )
}

fn hook_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?m)^[ \t]*test\.(beforeAll|beforeEach|afterAll|afterEach)\(",
    )
}

fn describe_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"(?m)^[ \t]*test\.describe(?:\.\w+)?\(\s*(?:"(.*?)"|'(.*?)'|`(.*?)`)"#,
    )
}

fn decl_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?m)^[ \t]*(?:export\s+)?(?:default\s+)?(?:async\s+)?(?:function\s*\*?\s*(\w+)\s*\(|(?:const|let)\s+(\w+)\s*=|class\s+(\w+)|(?:public\s+|private\s+|protected\s+|static\s+|readonly\s+|async\s+|get\s+)*(\w+)\s*(?:<[^>]*>)?\([^)]*\)?\s*[:{]?|(\w+)\s*:\s*async\b)",
    )
}

fn hunk_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")
}

fn diff_path(header: &str, prefix: &str) -> Option<String> {
    let p = header.trim_end_matches(['\t', '\r']);
    if p == "/dev/null" {
        return None;
    }
    let p = p
        .strip_prefix('"')
        .and_then(|q| q.strip_suffix('"'))
        .unwrap_or(p);
    Some(p.strip_prefix(prefix).unwrap_or(p).to_owned())
}

/// Each file the diff leaves at the head, with its changed lines at the head.
/// A removed line marks the head line it sat before, so a deletion inside a
/// test's body counts as a change to that test. A deleted file is not listed.
fn changed_lines(diff: &str) -> BTreeMap<String, BTreeSet<usize>> {
    let mut out: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut cur: Option<String> = None;
    let (mut ln, mut old_left, mut new_left) = (0usize, 0usize, 0usize);
    for line in diff.lines() {
        if old_left == 0 && new_left == 0 {
            if line.starts_with("diff --git ") {
                cur = None;
            } else if let Some(p) = line.strip_prefix("+++ ") {
                cur = diff_path(p, "b/");
                if let Some(c) = &cur {
                    out.entry(c.clone()).or_default();
                }
            } else if let Some(c) = hunk_re().captures(line) {
                let n = |i: usize, default: usize| {
                    c.get(i)
                        .and_then(|m| m.as_str().parse().ok())
                        .unwrap_or(default)
                };
                old_left = n(1, 1);
                ln = n(2, 0);
                new_left = n(3, 1);
            }
            continue;
        }
        let mut mark = |ln: usize| {
            if let Some(file) = &cur {
                out.entry(file.clone()).or_default().insert(ln);
            }
        };
        match line.as_bytes().first() {
            Some(b'+') => {
                mark(ln);
                ln += 1;
                new_left = new_left.saturating_sub(1);
            }
            Some(b'-') => {
                mark(ln);
                old_left = old_left.saturating_sub(1);
            }
            Some(b'\\') => {}
            _ => {
                ln += 1;
                old_left = old_left.saturating_sub(1);
                new_left = new_left.saturating_sub(1);
            }
        }
    }
    out
}

fn blank(c: u8) -> u8 {
    if c == b'\n' {
        b'\n'
    } else {
        b' '
    }
}

/// `src` with every string, template literal, comment and regex literal
/// blanked to spaces, newlines kept, so byte offsets and line numbers match
/// the source and bracket matching cannot be fooled.
fn strip_code(src: &str) -> String {
    let b = src.as_bytes();
    let n = b.len();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        let c = b[i];
        let comment = b[i..].starts_with(b"//") || b[i..].starts_with(b"/*");
        if c == b'/' && !comment {
            let prev = out.iter().rev().find(|ch| !ch.is_ascii_whitespace());
            if prev.is_none_or(|p| b"(,=:[!&|?{};".contains(p)) {
                let (mut j, mut class) = (i + 1, false);
                while j < n && b[j] != b'\n' {
                    match b[j] {
                        b'\\' => {
                            j += 2;
                            continue;
                        }
                        b'[' => class = true,
                        b']' => class = false,
                        b'/' if !class => break,
                        _ => {}
                    }
                    j += 1;
                }
                if j < n && b[j] == b'/' {
                    out.push(b'/');
                    out.extend(b[i + 1..j].iter().map(|&ch| blank(ch)));
                    out.push(b'/');
                    i = j + 1;
                    continue;
                }
            }
        }
        if b[i..].starts_with(b"//") {
            let j = b[i..]
                .iter()
                .position(|&ch| ch == b'\n')
                .map_or(n, |p| i + p);
            out.extend(std::iter::repeat_n(b' ', j - i));
            i = j;
        } else if b[i..].starts_with(b"/*") {
            let j = b[i + 2..]
                .windows(2)
                .position(|w| w == b"*/")
                .map_or(n, |p| i + 2 + p + 2);
            out.extend(b[i..j].iter().map(|&ch| blank(ch)));
            i = j;
        } else if matches!(c, b'"' | b'\'' | b'`') {
            let mut j = i + 1;
            while j < n && b[j] != c {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            let end = (j + 1).min(n);
            out.push(c);
            if end > i + 1 {
                out.extend(b[i + 1..end - 1].iter().map(|&ch| blank(ch)));
                out.push(c);
            }
            i = end;
        } else {
            out.push(c);
            i += 1;
        }
    }
    String::from_utf8(out).expect("only whole UTF-8 sequences are copied or blanked")
}

/// The index of the bracket that closes the first `open` at or after
/// `start`, the last index when it is never closed, `None` with no `open`.
fn extent(code: &str, start: usize, open: u8, close: u8) -> Option<usize> {
    let b = code.as_bytes();
    let i = start + b[start..].iter().position(|&c| c == open)?;
    let mut depth = 0i64;
    for (j, &c) in b.iter().enumerate().skip(i) {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(j);
            }
        }
    }
    Some(b.len().saturating_sub(1))
}

fn line_of(code: &str, idx: usize) -> usize {
    code.as_bytes()[..idx.min(code.len())]
        .iter()
        .filter(|&&c| c == b'\n')
        .count()
        + 1
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn is_markdown(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".mdx")
}

fn code_ext(path: &str) -> bool {
    tribunal_core::lang::language_of(path).is_some_and(|l| l.name == "typescript")
}

fn is_config_code(path: &str) -> bool {
    let name = file_name(path);
    name.split('.').rev().nth(1) == Some("config")
}

fn test_named(path: &str) -> bool {
    let parts: Vec<&str> = file_name(path).split('.').collect();
    parts.len() >= 3 && matches!(parts[parts.len() - 2], "spec" | "test" | "setup")
}

fn in_test_dir(path: &str) -> bool {
    path.split('/')
        .rev()
        .skip(1)
        .any(|d| matches!(d, "tests" | "test" | "e2e" | "__tests__"))
}

fn has_test_calls(code: &str) -> bool {
    test_re().is_match(code) || hook_re().is_match(code) || describe_re().is_match(code)
}

/// The text of the first capture group that took part in the match.
fn title_of(src: &str, caps: &regex::Captures, groups: std::ops::RangeInclusive<usize>) -> String {
    groups
        .filter_map(|g| caps.get(g))
        .next()
        .map(|m| src[m.start()..m.end()].to_owned())
        .unwrap_or_default()
}

/// The first `want` at or after `start` outside parentheses, so a body's
/// brace is not confused with a destructured parameter's.
fn outside_parens(code: &str, start: usize, want: u8) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &c) in code.as_bytes().iter().enumerate().skip(start) {
        match c {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if c == want && depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

/// The changed declarations of a helper file: for each changed line, the
/// innermost declaration around it.
fn helper_symbols(src: &str, changed: &BTreeSet<usize>) -> BTreeSet<String> {
    let code = strip_code(src);
    let mut decls: Vec<(usize, usize, String)> = Vec::new();
    for caps in decl_re().captures_iter(&code) {
        let m = caps.get(0).expect("whole match");
        let Some(name) = (1..=5).filter_map(|g| caps.get(g)).next() else {
            continue;
        };
        let name = name.as_str();
        if KEYWORDS.contains(&name) {
            continue;
        }
        let start = m.start();
        let s = line_of(&code, start);
        let brace = outside_parens(&code, start, b'{');
        let semi = outside_parens(&code, start, b';');
        let e = match brace {
            Some(br) if semi.is_none_or(|se| br < se) => {
                line_of(&code, extent(&code, br, b'{', b'}').unwrap_or(code.len()))
            }
            _ => line_of(&code, semi.unwrap_or(m.end())),
        };
        decls.push((s, e, name.to_owned()));
    }
    let mut syms = BTreeSet::new();
    for &l in changed {
        if let Some(d) = decls
            .iter()
            .filter(|d| d.0 <= l && l <= d.1)
            .min_by_key(|d| d.1 - d.0)
        {
            syms.insert(d.2.clone());
        }
    }
    syms
}

fn word(sym: &str, call: bool) -> Regex {
    let tail = if call { r"\s*\(" } else { r"\b" };
    Regex::new(&format!(r"\b{}{tail}", regex::escape(sym))).expect("an escaped symbol")
}

struct Helper {
    symbols: BTreeSet<String>,
    /// Its changed symbols are fixtures: a test uses one by naming it.
    fixtures: bool,
}

fn test_units(
    file: &str,
    src: &str,
    changed: &BTreeSet<usize>,
    helpers: &BTreeMap<String, Helper>,
) -> Vec<Unit> {
    let code = strip_code(src);
    let src_lines: Vec<&str> = src.split('\n').collect();
    let descs: Vec<(usize, usize, String)> = describe_re()
        .captures_iter(&code)
        .map(|caps| {
            let start = caps.get(0).expect("whole match").start();
            (
                line_of(&code, start),
                line_of(&code, extent(&code, start, b'(', b')').unwrap_or(start)),
                title_of(src, &caps, 1..=3),
            )
        })
        .collect();
    let mut found: Vec<(usize, usize, String, UnitKind)> = Vec::new();
    for caps in test_re().captures_iter(&code) {
        let start = caps.get(0).expect("whole match").start();
        let kind = if &caps[1] == "setup" {
            UnitKind::Setup
        } else {
            UnitKind::Test
        };
        let end = extent(&code, start, b'(', b')').unwrap_or(start);
        found.push((
            line_of(&code, start),
            line_of(&code, end),
            title_of(src, &caps, 2..=4),
            kind,
        ));
    }
    for caps in hook_re().captures_iter(&code) {
        let start = caps.get(0).expect("whole match").start();
        let end = extent(&code, start, b'(', b')').unwrap_or(start);
        found.push((
            line_of(&code, start),
            line_of(&code, end),
            caps[1].to_owned(),
            UnitKind::Hook,
        ));
    }
    let mut units = Vec::new();
    for (s, e, title, kind) in found {
        let mut name: Vec<String> = descs
            .iter()
            .filter(|d| d.0 < s && e <= d.1)
            .map(|d| d.2.clone())
            .collect();
        name.push(title);
        let body = src_lines
            .get(s - 1..e.min(src_lines.len()))
            .map(|l| l.join("\n"))
            .unwrap_or_default();
        let own = changed.iter().any(|&l| s <= l && l <= e);
        let mut calls = BTreeSet::new();
        let mut invoked = false;
        for helper in helpers.values() {
            for sym in &helper.symbols {
                if GENERIC.contains(&sym.as_str()) {
                    continue;
                }
                if word(sym, false).is_match(&body) {
                    calls.insert(sym.clone());
                    invoked |= helper.fixtures || word(sym, true).is_match(&body);
                }
            }
        }
        if !own && !invoked {
            continue;
        }
        let calls: Vec<String> = calls.into_iter().collect();
        let reason = match (own, calls.is_empty()) {
            (true, true) => "its own lines changed".to_owned(),
            (true, false) => format!(
                "its own lines changed, and it names changed helpers: {}",
                calls.join(", ")
            ),
            (false, _) => format!(
                "its own lines did not change; it calls changed helpers or fixtures: {}",
                calls.join(", ")
            ),
        };
        units.push(Unit {
            file: file.to_owned(),
            name: name.join(" > "),
            kind,
            start_line: s,
            end_line: e,
            reason,
            body_changed: own,
            helpers_called: calls,
            symbols: Vec::new(),
        });
    }
    units
}

fn span(changed: &BTreeSet<usize>) -> (usize, usize) {
    (
        changed.first().copied().unwrap_or(1).max(1),
        changed.last().copied().unwrap_or(1).max(1),
    )
}

/// The units of `diff`, reading each changed file at the head with
/// `read_head`, at most `max` of them dispatched. The order is fixed: tests,
/// setups and hooks whose own lines changed, then helper and config units,
/// then tests picked through a changed helper, each group by file and line.
pub fn pick_units(
    diff: &str,
    read_head: impl Fn(&str) -> Option<String>,
    max: usize,
) -> PickedUnits {
    let changed = changed_lines(diff);
    let mut uncovered = BTreeSet::new();
    let mut tests: Vec<(&String, String)> = Vec::new();
    let mut helper_files: Vec<(&String, String)> = Vec::new();
    let mut configs: Vec<&String> = Vec::new();
    for file in changed.keys() {
        if is_markdown(file) || LOCKFILES.contains(&file_name(file)) {
            continue;
        }
        if !code_ext(file) || is_config_code(file) {
            configs.push(file);
            continue;
        }
        let Some(src) = read_head(file) else {
            uncovered.insert(file.clone());
            continue;
        };
        if test_named(file) || (in_test_dir(file) && has_test_calls(&strip_code(&src))) {
            tests.push((file, src));
        } else {
            helper_files.push((file, src));
        }
    }
    let helpers: BTreeMap<String, Helper> = helper_files
        .iter()
        .map(|(file, src)| {
            let code = strip_code(src);
            (
                (*file).clone(),
                Helper {
                    symbols: helper_symbols(src, &changed[*file]),
                    fixtures: code.contains(".extend(") || code.contains(".extend<"),
                },
            )
        })
        .collect();

    let mut units = Vec::new();
    for (file, src) in &tests {
        let picked = test_units(file, src, &changed[*file], &helpers);
        if picked.is_empty() {
            uncovered.insert((*file).clone());
        }
        units.extend(picked);
    }
    let covered: BTreeSet<&String> = units.iter().flat_map(|u| &u.helpers_called).collect();
    let mut rest = Vec::new();
    for (file, helper) in &helpers {
        let left: Vec<String> = helper
            .symbols
            .iter()
            .filter(|s| !covered.contains(s))
            .cloned()
            .collect();
        if left.is_empty() && !helper.symbols.is_empty() {
            continue;
        }
        let (start_line, end_line) = span(&changed[file]);
        let reason = if left.is_empty() {
            "a changed file with no declaration the picker could name".to_owned()
        } else {
            format!(
                "changed symbols no picked test references: {}",
                left.join(", ")
            )
        };
        rest.push(Unit {
            file: file.clone(),
            name: format!("changed helpers in {file}"),
            kind: UnitKind::Helper,
            start_line,
            end_line,
            reason,
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: left,
        });
    }
    for file in configs {
        let (start_line, end_line) = span(&changed[file]);
        rest.push(Unit {
            file: file.clone(),
            name: format!("changed config {file}"),
            kind: UnitKind::Config,
            start_line,
            end_line,
            reason: "a changed configuration file".to_owned(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        });
    }
    units.extend(rest);
    let group = |u: &Unit| match (u.kind.is_test(), u.body_changed) {
        (true, true) => 0,
        (false, _) => 1,
        (true, false) => 2,
    };
    units.sort_by(|a, b| (group(a), &a.file, a.start_line).cmp(&(group(b), &b.file, b.start_line)));
    let not_reached = units.split_off(max.min(units.len()));
    PickedUnits {
        units,
        not_reached,
        uncovered_files: uncovered.into_iter().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One file's section of a diff. `lines` carry their ` `, `+` or `-`
    /// prefix; the hunk header's counts are computed from them.
    fn section(path: &str, new_start: usize, lines: &[&str]) -> String {
        let old = lines.iter().filter(|l| !l.starts_with('+')).count();
        let new = lines.iter().filter(|l| !l.starts_with('-')).count();
        let old_start = if old == 0 { 0 } else { new_start };
        format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -{old_start},{old} +{new_start},{new} @@\n{}\n",
            lines.join("\n")
        )
    }

    fn added(path: &str, src: &str) -> String {
        let lines: Vec<String> = src.lines().map(|l| format!("+{l}")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        section(path, 1, &refs)
    }

    fn files(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(p, s)| ((*p).to_owned(), (*s).to_owned()))
            .collect();
        move |p: &str| map.get(p).cloned()
    }

    fn summary(p: &PickedUnits) -> Vec<(String, &'static str, String, usize, usize, bool)> {
        p.units
            .iter()
            .map(|u| {
                (
                    u.file.clone(),
                    u.kind.as_str(),
                    u.name.clone(),
                    u.start_line,
                    u.end_line,
                    u.body_changed,
                )
            })
            .collect()
    }

    const SPEC: &str = "\
import { test, expect } from '../fixtures/base';
import { openWidgets } from '../helpers/widgets';

test.describe('Widgets', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/widgets');
  });

  test('creates a widget', async ({ page }) => {
    await openWidgets(page);
    await expect(page.getByText('Saved')).toBeVisible();
  });

  test.describe('archive', () => {
    test.afterEach(async ({ page }) => {
      await page.reload();
    });

    test('archives a widget', async ({ page, seededWidget }) => {
      await page.getByRole('button', { name: seededWidget }).click();
    });
  });
});
";

    const FIXTURES: &str = "\
import { test as base } from '@playwright/test';

export const test = base.extend<{ seededWidget: string }>({
  seededWidget: async ({ request }, use) => {
    await request.post('/api/widgets', { data: { name: 'w' } });
    await use('w');
  },
});
";

    const HELPERS: &str = "\
export async function openWidgets(page) {
  await page.goto('/widgets');
}

export function widgetName(n) {
  return `widget-${n}`;
}
";

    #[test]
    fn a_changed_test_is_a_unit_named_by_its_describe_titles() {
        let diff = section(
            "src/widgets.spec.ts",
            10,
            &[
                "   await openWidgets(page);",
                "-  await expect(page.getByText('Done')).toBeVisible();",
                "+  await expect(page.getByText('Saved')).toBeVisible();",
            ],
        );
        let p = pick_units(&diff, files(&[("src/widgets.spec.ts", SPEC)]), 25);
        assert_eq!(
            summary(&p),
            [(
                "src/widgets.spec.ts".into(),
                "test",
                "Widgets > creates a widget".into(),
                9,
                12,
                true
            )]
        );
        assert_eq!(p.units[0].reason, "its own lines changed");
        assert!(p.not_reached.is_empty() && p.uncovered_files.is_empty());
    }

    #[test]
    fn a_hook_in_a_nested_describe_spans_its_own_call() {
        let diff = section(
            "src/widgets.spec.ts",
            16,
            &[
                "-      await page.goto('/');",
                "+      await page.reload();",
            ],
        );
        let p = pick_units(&diff, files(&[("src/widgets.spec.ts", SPEC)]), 25);
        assert_eq!(
            summary(&p),
            [(
                "src/widgets.spec.ts".into(),
                "hook",
                "Widgets > archive > afterEach".into(),
                15,
                17,
                true
            )]
        );
    }

    #[test]
    fn a_changed_fixture_picks_the_unchanged_test_that_uses_it() {
        let diff = section(
            "fixtures/base.ts",
            5,
            &[
                "-    await request.post('/api/widgets');",
                "+    await request.post('/api/widgets', { data: { name: 'w' } });",
            ],
        )
        .replace("fixtures/base.ts", "src/fixtures/base.ts")
            + &section(
                "src/widgets.spec.ts",
                2,
                &[
                    "-import { openWidget } from '../helpers/widgets';",
                    "+import { openWidgets } from '../helpers/widgets';",
                ],
            );
        let p = pick_units(
            &diff,
            files(&[
                ("src/widgets.spec.ts", SPEC),
                ("src/fixtures/base.ts", FIXTURES),
            ]),
            25,
        );
        assert_eq!(
            summary(&p),
            [(
                "src/widgets.spec.ts".into(),
                "test",
                "Widgets > archive > archives a widget".into(),
                19,
                21,
                false
            )]
        );
        assert_eq!(p.units[0].helpers_called, ["seededWidget"]);
        assert!(
            p.units[0].reason.contains("did not change"),
            "{}",
            p.units[0].reason
        );
        assert!(p.uncovered_files.is_empty(), "{:?}", p.uncovered_files);
    }

    #[test]
    fn a_changed_helper_no_test_reaches_is_its_own_unit() {
        let diff = section(
            "src/helpers/widgets.ts",
            5,
            &[
                " export function widgetName(n) {",
                "-  return `w-${n}`;",
                "+  return `widget-${n}`;",
            ],
        );
        let p = pick_units(
            &diff,
            files(&[
                ("src/helpers/widgets.ts", HELPERS),
                ("src/widgets.spec.ts", SPEC),
            ]),
            25,
        );
        assert_eq!(
            summary(&p),
            [(
                "src/helpers/widgets.ts".into(),
                "helper",
                "changed helpers in src/helpers/widgets.ts".into(),
                6,
                6,
                true
            )]
        );
        assert_eq!(p.units[0].symbols, ["widgetName"]);
        assert_eq!(
            p.units[0].reason,
            "changed symbols no picked test references: widgetName"
        );
    }

    #[test]
    fn config_files_are_units_and_markdown_and_lockfiles_are_not() {
        let diff = section(
            "playwright.config.ts",
            3,
            &["-  retries: 0,", "+  retries: 2,"],
        ) + &section(".env.sample", 1, &["+BASE_URL=https://staging.example.com"])
            + &section(
                ".github/workflows/e2e.yml",
                4,
                &["+      - run: npx playwright test"],
            )
            + &section("README.md", 1, &["+# Widgets"])
            + &section("package-lock.json", 1, &["+{}"]);
        let p = pick_units(&diff, files(&[]), 25);
        let got: Vec<(&str, &str)> = p
            .units
            .iter()
            .map(|u| (u.file.as_str(), u.kind.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (".env.sample", "config"),
                (".github/workflows/e2e.yml", "config"),
                ("playwright.config.ts", "config"),
            ]
        );
        assert!(p.uncovered_files.is_empty(), "{:?}", p.uncovered_files);
    }

    #[test]
    fn a_test_inside_a_string_a_comment_or_a_regex_is_not_a_unit() {
        let src = "\
import { test } from '@playwright/test';

const doc = `
test('in a template', async () => {});
`;
// test('in a line comment', async () => {});
/*
test('in a block comment', async () => {});
*/
const pattern = /test\\('in a regex'/;
const quoted = \"test('in a string', () => {})\";

test('real', async ({ page }) => {
  await page.goto('/widgets');
  await expect(page).toHaveURL(/widgets\\(draft/);
});

test('after', async () => {});
";
        let p = pick_units(
            &added("src/widgets.spec.ts", src),
            files(&[("src/widgets.spec.ts", src)]),
            25,
        );
        assert_eq!(
            summary(&p),
            [
                (
                    "src/widgets.spec.ts".into(),
                    "test",
                    "real".into(),
                    13,
                    16,
                    true
                ),
                (
                    "src/widgets.spec.ts".into(),
                    "test",
                    "after".into(),
                    18,
                    18,
                    true
                )
            ]
        );
    }

    #[test]
    fn a_deleted_test_is_not_a_unit() {
        let diff = section(
            "src/widgets.spec.ts",
            13,
            &[
                "-  test('removes a widget', async ({ page }) => {",
                "-    await page.getByRole('button', { name: 'Remove' }).click();",
                "-  });",
                "-",
                "   test.describe('archive', () => {",
            ],
        );
        let p = pick_units(&diff, files(&[("src/widgets.spec.ts", SPEC)]), 25);
        assert!(p.units.is_empty(), "{:?}", summary(&p));
        assert_eq!(p.uncovered_files, ["src/widgets.spec.ts"]);
    }

    #[test]
    fn a_deleted_file_before_a_changed_one_does_not_hide_it() {
        let deleted = "diff --git a/src/old.spec.ts b/src/old.spec.ts\ndeleted file mode 100644\n--- a/src/old.spec.ts\n+++ /dev/null\n@@ -1,3 +0,0 @@\n-test('old', async () => {\n-  await Promise.resolve();\n-});\n";
        let diff = format!(
            "{deleted}{}",
            section(
                "src/widgets.spec.ts",
                16,
                &[
                    "-      await page.goto('/');",
                    "+      await page.reload();"
                ]
            )
        );
        let p = pick_units(&diff, files(&[("src/widgets.spec.ts", SPEC)]), 25);
        assert_eq!(
            summary(&p),
            [(
                "src/widgets.spec.ts".into(),
                "hook",
                "Widgets > archive > afterEach".into(),
                15,
                17,
                true
            )]
        );
        assert!(p.uncovered_files.is_empty(), "a deleted file is not listed");
    }

    #[test]
    fn a_renamed_spec_keeps_its_tests_as_units_under_the_new_path() {
        let diff = "diff --git a/src/old.spec.ts b/src/widgets.spec.ts\nsimilarity index 92%\nrename from src/old.spec.ts\nrename to src/widgets.spec.ts\n--- a/src/old.spec.ts\n+++ b/src/widgets.spec.ts\n@@ -6,1 +6,1 @@\n-    await page.goto('/old');\n+    await page.goto('/widgets');\n";
        let p = pick_units(diff, files(&[("src/widgets.spec.ts", SPEC)]), 25);
        assert_eq!(
            summary(&p),
            [(
                "src/widgets.spec.ts".into(),
                "hook",
                "Widgets > beforeEach".into(),
                5,
                7,
                true
            )]
        );
    }

    #[test]
    fn tests_with_computed_titles_or_built_by_a_helper_leave_their_file_uncovered() {
        let looped = "\
import { test } from '@playwright/test';

for (const name of ['a', 'b']) {
  test(name, async ({ page }) => {
    await page.goto(`/widgets/${name}`);
  });
}
";
        let built = "\
import { widgetSuite } from './suite';

widgetSuite('archive', { retries: 2 });
";
        let diff = added("tests/looped.spec.ts", looped) + &added("tests/built.spec.ts", built);
        let p = pick_units(
            &diff,
            files(&[
                ("tests/looped.spec.ts", looped),
                ("tests/built.spec.ts", built),
            ]),
            25,
        );
        assert!(p.units.is_empty(), "{:?}", summary(&p));
        assert_eq!(
            p.uncovered_files,
            ["tests/built.spec.ts", "tests/looped.spec.ts"]
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_at_the_head_is_uncovered() {
        let p = pick_units(&added("src/widgets.spec.ts", SPEC), files(&[]), 25);
        assert!(p.units.is_empty());
        assert_eq!(p.uncovered_files, ["src/widgets.spec.ts"]);
    }

    fn mixed_diff() -> (String, Vec<(&'static str, &'static str)>) {
        let diff = section(
            "src/widgets.spec.ts",
            10,
            &[
                "-    await openWidget(page);",
                "+    await openWidgets(page);",
            ],
        ) + &section(
            "src/helpers/widgets.ts",
            2,
            &[
                "-  await page.goto('/');",
                "+  await page.goto('/widgets');",
            ],
        ) + &section("playwright.config.ts", 3, &["+  retries: 2,"])
            + &section("tests/zeta.spec.ts", 1, &["+test('zeta', async () => {});"])
            + &section(
                "tests/alpha.spec.ts",
                1,
                &[
                    "+test('alpha', async ({ page }) => {",
                    "+  await openWidgets(page);",
                    "+});",
                ],
            );
        let files = vec![
            ("src/widgets.spec.ts", SPEC),
            ("src/helpers/widgets.ts", HELPERS),
            ("tests/zeta.spec.ts", "test('zeta', async () => {});\n"),
            (
                "tests/alpha.spec.ts",
                "test('alpha', async ({ page }) => {\n  await openWidgets(page);\n});\n",
            ),
        ];
        (diff, files)
    }

    #[test]
    fn units_come_in_a_fixed_order_changed_tests_first() {
        let (diff, f) = mixed_diff();
        let p = pick_units(&diff, files(&f), 25);
        let got: Vec<(&str, &str, bool)> = p
            .units
            .iter()
            .map(|u| (u.file.as_str(), u.kind.as_str(), u.body_changed))
            .collect();
        assert_eq!(
            got,
            [
                ("src/widgets.spec.ts", "test", true),
                ("tests/alpha.spec.ts", "test", true),
                ("tests/zeta.spec.ts", "test", true),
                ("playwright.config.ts", "config", true),
            ],
            "openWidgets is named by two changed tests, so the helper has no unit of its own"
        );
        assert_eq!(pick_units(&diff, files(&f), 25), p, "deterministic");
    }

    #[test]
    fn the_cap_dispatches_changed_tests_first_and_counts_the_rest_not_reached() {
        let (diff, f) = mixed_diff();
        let all = pick_units(&diff, files(&f), 25);
        let exact = pick_units(&diff, files(&f), all.units.len());
        assert_eq!(exact.units, all.units);
        assert!(
            exact.not_reached.is_empty(),
            "exactly the cap reaches every unit"
        );
        let capped = pick_units(&diff, files(&f), 2);
        assert_eq!(capped.units, all.units[..2]);
        assert!(capped
            .units
            .iter()
            .all(|u| u.kind.is_test() && u.body_changed));
        assert_eq!(capped.not_reached, all.units[2..]);
    }

    #[test]
    fn an_unchanged_test_picked_through_a_helper_comes_after_helpers_and_configs() {
        let diff = section(
            "src/helpers/widgets.ts",
            2,
            &[
                "-  await page.goto('/');",
                "+  await page.goto('/widgets');",
            ],
        ) + &section("playwright.config.ts", 3, &["+  retries: 2,"])
            + &section(
                "src/widgets.spec.ts",
                1,
                &[
                    "-import { test } from '@playwright/test';",
                    "+import { test, expect } from '../fixtures/base';",
                ],
            );
        let p = pick_units(
            &diff,
            files(&[
                ("src/widgets.spec.ts", SPEC),
                ("src/helpers/widgets.ts", HELPERS),
            ]),
            25,
        );
        let got: Vec<(&str, &str, bool)> = p
            .units
            .iter()
            .map(|u| (u.file.as_str(), u.kind.as_str(), u.body_changed))
            .collect();
        assert_eq!(
            got,
            [
                ("playwright.config.ts", "config", true),
                ("src/widgets.spec.ts", "test", false),
            ]
        );
        assert_eq!(p.units[1].name, "Widgets > creates a widget");
    }
}
