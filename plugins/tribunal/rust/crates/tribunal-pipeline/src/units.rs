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
    /// The changed lines of a test file outside every picked test or hook.
    SpecSetup,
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
            Self::SpecSetup => "spec-setup",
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
    /// Changed files no unit covers: a test file whose changed lines are all
    /// imports, blank or comments and hold no picked test, or a file that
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

/// A path as git prints it: inside double quotes with C escapes (`\t`,
/// `\"`, `\\`, `\303\251` for the bytes of a UTF-8 character) when it holds
/// a special character, bare otherwise.
fn unquote_c(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|q| q.strip_suffix('"')) else {
        return s.to_owned();
    };
    let b = inner.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 == b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let c = b[i + 1];
        let octal = b
            .get(i + 1..i + 4)
            .filter(|d| d.iter().all(|x| (b'0'..=b'7').contains(x)));
        if let Some(d) = octal {
            out.push(
                d.iter()
                    .fold(0u8, |acc, x| acc.wrapping_mul(8) + (x - b'0')),
            );
            i += 4;
            continue;
        }
        out.push(match c {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            other => other,
        });
        i += 2;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn diff_path(header: &str, prefix: &str) -> Option<String> {
    let p = header.trim_end_matches(['\t', '\r']);
    if p == "/dev/null" {
        return None;
    }
    let p = unquote_c(p);
    Some(p.strip_prefix(prefix).unwrap_or(&p).to_owned())
}

/// The lines a diff changed in one file, at the head.
#[derive(Debug, Default)]
struct Changes {
    added: BTreeSet<usize>,
    /// For each run of removed lines, the head line it sat before: the removal
    /// lies between that line and the one above it.
    removed_before: BTreeSet<usize>,
}

impl Changes {
    /// An added line in `s..=e`, or a removal strictly inside it, so removing
    /// a whole test does not touch the test right after it.
    fn touches(&self, s: usize, e: usize) -> bool {
        self.added.range(s..=e).next().is_some()
            || self.removed_before.iter().any(|&l| s < l && l <= e)
    }

    fn span(&self) -> (usize, usize) {
        let all = || self.added.iter().chain(&self.removed_before).copied();
        (
            all().min().unwrap_or(1).max(1),
            all().max().unwrap_or(1).max(1),
        )
    }
}

/// Each file the diff leaves at the head, with its changed lines at the head.
/// A deleted file is not listed.
fn changed_lines(diff: &str) -> BTreeMap<String, Changes> {
    let mut out: BTreeMap<String, Changes> = BTreeMap::new();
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
        let entry = cur.as_ref().map(|f| out.entry(f.clone()).or_default());
        match line.as_bytes().first() {
            Some(b'+') => {
                if let Some(c) = entry {
                    c.added.insert(ln);
                }
                ln += 1;
                new_left = new_left.saturating_sub(1);
            }
            Some(b'-') => {
                if let Some(c) = entry {
                    c.removed_before.insert(ln);
                }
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

/// The end (exclusive) of the quoted string opening at `i`. A quote left
/// open ends at the line's end, as JavaScript allows no newline in it.
fn quote_end(b: &[u8], i: usize) -> usize {
    let q = b[i];
    let mut j = i + 1;
    while j < b.len() && b[j] != q && b[j] != b'\n' {
        j += if b[j] == b'\\' { 2 } else { 1 };
    }
    if j < b.len() && b[j] == q {
        j + 1
    } else {
        j.min(b.len())
    }
}

/// The end (exclusive) of the template literal opening at `i`, through any
/// `${...}` with templates nested in it.
fn template_end(b: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'`' => return j + 1,
            b'$' if b.get(j + 1) == Some(&b'{') => j = expression_end(b, j + 2),
            _ => j += 1,
        }
    }
    b.len()
}

/// The end (exclusive) of a template's `${` expression whose body starts at
/// `j`.
fn expression_end(b: &[u8], mut j: usize) -> usize {
    let mut depth = 1usize;
    while j < b.len() {
        match b[j] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            b'`' => {
                j = template_end(b, j);
                continue;
            }
            b'"' | b'\'' => {
                j = quote_end(b, j);
                continue;
            }
            _ => {}
        }
        j += 1;
    }
    b.len()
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
            let end = if c == b'`' {
                template_end(b, i)
            } else {
                quote_end(b, i)
            };
            let closed = end > i + 1 && b[end - 1] == c;
            out.push(c);
            let inner_end = if closed { end - 1 } else { end };
            out.extend(b[i + 1..inner_end].iter().map(|&ch| blank(ch)));
            if closed {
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
fn helper_symbols(src: &str, changed: &Changes) -> BTreeSet<String> {
    let code = strip_code(src);
    // (first line, last line, name, a `const`/`let`)
    let mut decls: Vec<(usize, usize, String, bool)> = Vec::new();
    for caps in decl_re().captures_iter(&code) {
        let m = caps.get(0).expect("whole match");
        let Some((group, name)) = (1..=5).find_map(|g| caps.get(g).map(|n| (g, n.as_str()))) else {
            continue;
        };
        if KEYWORDS.contains(&name) {
            continue;
        }
        let start = m.start();
        let s = line_of(&code, start);
        let brace = outside_parens(&code, start, b'{');
        let semi = outside_parens(&code, start, b';');
        let e = match brace {
            Some(br) if semi.is_none_or(|se| br < se) => line_of(&code, body_end(&code, br)),
            // A bare name followed by parentheses and no body is a call.
            _ if group == 4 => continue,
            _ => line_of(&code, semi.unwrap_or(m.end())),
        };
        decls.push((s, e, name.to_owned(), group == 2));
    }
    // A `const` inside another declaration is a local, not a helper.
    let encloses = |o: &(usize, usize, String, bool), d: &(usize, usize, String, bool)| {
        o.0 <= d.0 && d.1 <= o.1 && (o.0, o.1) != (d.0, d.1)
    };
    let decls: Vec<&(usize, usize, String, bool)> = decls
        .iter()
        .filter(|d| !(d.3 && decls.iter().any(|o| encloses(o, d))))
        .collect();
    let mut syms = BTreeSet::new();
    let added = changed.added.iter().map(|&l| (l, l));
    let removed = changed
        .removed_before
        .iter()
        .map(|&l| (l.saturating_sub(1), l));
    for (above, below) in added.chain(removed) {
        let inner = decls
            .iter()
            .filter(|d| d.0 <= above && below <= d.1)
            .min_by_key(|d| d.1 - d.0);
        if let Some(d) = inner {
            syms.insert(d.2.clone());
        }
    }
    syms
}

/// The closing brace of the body that opens at `brace`. A brace that opens an
/// object type (`Promise<{ id: string }> {`, `(): { id: string } {`) is
/// followed on its line by the real body's brace, which is taken instead.
fn body_end(code: &str, mut brace: usize) -> usize {
    loop {
        let close = extent(code, brace, b'{', b'}').unwrap_or(code.len());
        let after = (close + 1).min(code.len());
        let rest_end = code[after..].find('\n').map_or(code.len(), |p| after + p);
        let rest = code[after..rest_end].trim_end();
        if rest.ends_with('{') && !rest.contains(';') {
            brace = after + rest.len() - 1;
            continue;
        }
        return close;
    }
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

/// A changed helper symbol a test can be matched on, its patterns compiled
/// once for the whole run.
struct Matcher {
    name: String,
    named: Regex,
    called: Regex,
    fixture: bool,
}

/// Names shorter than this match too many unrelated identifiers to pick a
/// test by.
const MIN_SYMBOL_LEN: usize = 4;

fn matchers(helpers: &BTreeMap<String, Helper>) -> Vec<Matcher> {
    helpers
        .values()
        .flat_map(|h| h.symbols.iter().map(move |sym| (h.fixtures, sym)))
        .filter(|(_, sym)| sym.len() >= MIN_SYMBOL_LEN && !GENERIC.contains(&sym.as_str()))
        .map(|(fixture, sym)| Matcher {
            name: sym.clone(),
            named: word(sym, false),
            called: word(sym, true),
            fixture,
        })
        .collect()
}

fn test_units(file: &str, src: &str, changed: &Changes, matchers: &[Matcher]) -> Vec<Unit> {
    let code = strip_code(src);
    let code_lines: Vec<&str> = code.split('\n').collect();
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
        let body = code_lines
            .get(s - 1..e.min(code_lines.len()))
            .map(|l| l.join("\n"))
            .unwrap_or_default();
        let own = changed.touches(s, e);
        let mut calls = BTreeSet::new();
        let mut invoked = false;
        for m in matchers {
            if m.named.is_match(&body) {
                calls.insert(m.name.clone());
                invoked |= m.fixture || m.called.is_match(&body);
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

/// The lines of `code` an `import` statement spans.
fn import_lines(code: &str) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let mut open = false;
    for (i, line) in code.lines().enumerate() {
        let t = line.trim_start();
        if !open && (t == "import" || t.starts_with("import ") || t.starts_with("import{")) {
            open = true;
        }
        if open {
            out.insert(i + 1);
            if t.contains(" from") || t.contains(';') || t.contains('\'') || t.contains('"') {
                open = false;
            }
        }
    }
    out
}

/// The added lines of a test file that no picked unit of it covers, leaving
/// out blank, comment-only and import lines: `test.use`, `describe`
/// configuration, shared constants and setup at the top of the file.
fn leftover_lines(src: &str, changed: &Changes, picked: &[Unit]) -> Vec<usize> {
    let code = strip_code(src);
    let lines: Vec<&str> = code.lines().collect();
    let imports = import_lines(&code);
    changed
        .added
        .iter()
        .copied()
        .filter(|&l| {
            !picked.iter().any(|u| u.start_line <= l && l <= u.end_line)
                && !imports.contains(&l)
                && lines.get(l - 1).is_some_and(|t| !t.trim().is_empty())
        })
        .collect()
}

/// The dispatches a run's units go out in, as indexes into `units`: one per
/// test, hook or setup-lines unit, one for every helper unit together and one
/// for every config unit together, each group where its first unit is.
#[must_use]
pub fn dispatch_groups(units: &[Unit]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let (mut helper, mut config): (Option<usize>, Option<usize>) = (None, None);
    for (i, u) in units.iter().enumerate() {
        let shared = match u.kind {
            UnitKind::Helper => &mut helper,
            UnitKind::Config => &mut config,
            _ => {
                groups.push(vec![i]);
                continue;
            }
        };
        match *shared {
            Some(g) => groups[g].push(i),
            None => {
                *shared = Some(groups.len());
                groups.push(vec![i]);
            }
        }
    }
    groups
}

/// [`dispatch_groups`] with each test, hook and setup-lines unit dispatched
/// `samples` times: a first round of every group, then a round per further
/// sample of the single units only. The helper and config groups go once.
#[must_use]
pub fn dispatch_plan(units: &[Unit], samples: u32) -> Vec<Vec<usize>> {
    let groups = dispatch_groups(units);
    let again: Vec<Vec<usize>> = groups
        .iter()
        .filter(|g| !matches!(units[g[0]].kind, UnitKind::Helper | UnitKind::Config))
        .cloned()
        .collect();
    let mut plan = groups;
    for _ in 1..samples.max(1) {
        plan.extend(again.iter().cloned());
    }
    plan
}

/// The head files every unit gets in its system text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextPack {
    pub text: String,
    /// The files the text carries, in order.
    pub files: Vec<String>,
    /// The files left out for size, in order.
    pub left_out: Vec<String>,
}

/// The largest [`ContextPack`] in characters, the list of left-out files
/// aside.
pub const CONTEXT_PACK_CHARS: usize = 60_000;

const PLAYWRIGHT_CONFIGS: [&str; 4] = [
    "playwright.config.ts",
    "playwright.config.js",
    "playwright.config.mjs",
    "playwright.config.cjs",
];

fn import_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"(?:\bfrom\s*|\bimport\s*\(?\s*|\brequire\s*\(\s*)["'](\.{1,2}/[^"']+)["']"#,
    )
}

/// `base` joined to the relative `spec`, with `.` and `..` folded; `None`
/// when it climbs out of the repository.
fn join_relative(base: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for part in spec.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// The repository files `file` imports with a relative path, resolved as
/// TypeScript resolves them, in source order.
fn relative_imports(file: &str, src: &str, exists: &dyn Fn(&str) -> bool) -> Vec<String> {
    let dir = file.rsplit_once('/').map_or("", |(d, _)| d);
    let mut out = Vec::new();
    for caps in import_re().captures_iter(src) {
        let Some(path) = join_relative(dir, &caps[1]) else {
            continue;
        };
        let exts = tribunal_core::lang::typescript::TYPESCRIPT.runnable;
        let found = std::iter::once(path.clone())
            .chain(exts.iter().map(|e| format!("{path}{e}")))
            .chain(exts.iter().map(|e| format!("{path}/index{e}")))
            .find(|p| exists(p));
        if let Some(p) = found.filter(|p| !out.contains(p)) {
            out.push(p);
        }
    }
    out
}

fn numbered(path: &str, src: &str) -> String {
    let lines: Vec<String> = src
        .lines()
        .enumerate()
        .map(|(i, l)| format!("{:>5}\t{l}", i + 1))
        .collect();
    format!(
        "===== HEAD FILE: {path} =====\n{}\n===== END HEAD FILE: {path} =====\n",
        lines.join("\n")
    )
}

/// The files at the head commit every unit reads first: the changed files
/// (Markdown and lockfiles aside, test files first), the Playwright config,
/// and the repository files the changed ones import, each with line numbers.
/// Over `cap` characters, the files that do not fit are listed by path
/// instead, the changed ones first in line to fit.
pub fn context_pack(
    diff: &str,
    read_head: impl Fn(&str) -> Option<String>,
    cap: usize,
) -> ContextPack {
    let changed = changed_lines(diff);
    let mut order: Vec<String> = changed
        .keys()
        .filter(|f| !is_markdown(f) && !LOCKFILES.contains(&file_name(f)))
        .cloned()
        .collect();
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    order.retain(|f| match read_head(f) {
        Some(t) => {
            texts.insert(f.clone(), t);
            true
        }
        None => false,
    });
    // The test files first: most units are their tests.
    order.sort_by_key(|f| {
        let test = code_ext(f) && (test_named(f) || in_test_dir(f));
        u8::from(!test)
    });
    for config in PLAYWRIGHT_CONFIGS {
        if order.iter().any(|f| f == config) {
            continue;
        }
        if let Some(t) = read_head(config) {
            texts.insert(config.to_owned(), t);
            order.push(config.to_owned());
            break;
        }
    }
    let exists = |p: &str| texts.contains_key(p) || read_head(p).is_some();
    let mut imported: Vec<String> = Vec::new();
    for f in changed
        .keys()
        .filter(|f| code_ext(f) && texts.contains_key(*f))
    {
        for i in relative_imports(f, &texts[f], &exists) {
            if !order.contains(&i) && !imported.contains(&i) {
                imported.push(i);
            }
        }
    }
    for i in imported {
        if let Some(t) = read_head(&i) {
            texts.insert(i.clone(), t);
            order.push(i);
        }
    }
    let mut pack = ContextPack {
        text: "# HEAD FILES\n\nThe files below are this pull request's changed files and the shared files they rely on, as they are at the head commit, with line numbers. Read any other file, or a newer view of these, with your tools.\n\n".to_owned(),
        ..ContextPack::default()
    };
    for f in order {
        let block = numbered(&f, &texts[&f]);
        if pack.text.len() + block.len() <= cap {
            pack.text.push_str(&block);
            pack.files.push(f);
        } else {
            pack.left_out.push(f);
        }
    }
    if !pack.left_out.is_empty() {
        pack.text.push_str(&format!(
            "Left out of this pack for size, read them with your tools: {}\n",
            pack.left_out.join(", ")
        ));
    }
    pack
}

/// `file`, a path from the diff, read in the head checkout `head`. `None` for
/// an absolute path, a `..` or `.` part, a symlink anywhere along the path,
/// or a file that resolves outside the checkout: the pull request chose those
/// paths, and nothing outside its own files is read.
#[must_use]
pub fn read_head_file(head: &std::path::Path, file: &str) -> Option<String> {
    use std::path::Component;
    let rel = std::path::Path::new(file);
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    let mut at = head.to_path_buf();
    for part in rel.components() {
        at.push(part);
        if std::fs::symlink_metadata(&at)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
    }
    let real = at.canonicalize().ok()?;
    if !real.starts_with(head.canonicalize().ok()?) {
        return None;
    }
    std::fs::read_to_string(real).ok()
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

    let matchers = matchers(&helpers);
    let mut units = Vec::new();
    for (file, src) in &tests {
        let picked = test_units(file, src, &changed[*file], &matchers);
        let left = leftover_lines(src, &changed[*file], &picked);
        if picked.is_empty() && left.is_empty() {
            uncovered.insert((*file).clone());
        }
        units.extend(picked);
        if let (Some(&first), Some(&last)) = (left.first(), left.last()) {
            let listed: Vec<String> = left.iter().map(ToString::to_string).collect();
            units.push(Unit {
                file: (*file).clone(),
                name: format!("setup lines of {file}"),
                kind: UnitKind::SpecSetup,
                start_line: first,
                end_line: last,
                reason: format!(
                    "changed lines of this spec file outside every picked test or hook: {}",
                    listed.join(", ")
                ),
                body_changed: true,
                helpers_called: Vec::new(),
                symbols: Vec::new(),
            });
        }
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
        let (start_line, end_line) = changed[file].span();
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
        let (start_line, end_line) = changed[file].span();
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
                ),
                (
                    "src/widgets.spec.ts".into(),
                    "spec-setup",
                    "setup lines of src/widgets.spec.ts".into(),
                    3,
                    11,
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

    // Creating a symlink on Windows needs a privilege CI runners lack.
    #[cfg(unix)]
    #[test]
    fn a_head_file_is_read_only_inside_the_checkout_and_never_through_a_symlink() {
        let root = std::env::temp_dir().join(format!("tribunal-units-head-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let head = root.join("head");
        std::fs::create_dir_all(head.join("tests")).unwrap();
        std::fs::write(root.join("outside.txt"), "secret").unwrap();
        std::fs::write(head.join("tests/a.spec.ts"), "test('a', () => {});\n").unwrap();
        std::os::unix::fs::symlink(root.join("outside.txt"), head.join("tests/link.spec.ts"))
            .unwrap();
        std::os::unix::fs::symlink(&root, head.join("up")).unwrap();
        std::os::unix::fs::symlink(
            head.join("tests/a.spec.ts"),
            head.join("tests/inner.spec.ts"),
        )
        .unwrap();
        assert_eq!(
            read_head_file(&head, "tests/a.spec.ts").as_deref(),
            Some("test('a', () => {});\n")
        );
        for bad in [
            "tests/link.spec.ts",
            "tests/inner.spec.ts",
            "up/outside.txt",
            "../outside.txt",
            "tests/../../outside.txt",
            "/etc/hosts",
            "tests/missing.spec.ts",
        ] {
            assert_eq!(read_head_file(&head, bad), None, "{bad}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_body_brace_is_found_past_an_object_type_in_a_generic_or_return_type() {
        let src = "\
export async function loadWidget(id: string): Promise<{ name: string }> {
  const res = await fetch(`/api/widgets/${id}`);
  return res.json();
}

export function shape(): { name: string } {
  return { name: 'w' };
}
";
        let diff = section("src/helpers/load.ts", 3, &["-  return {};", "+  return res.json();"])
            + &section("src/helpers/load.ts", 7, &["-  return {};", "+  return { name: 'w' };"])
                .replace("diff --git a/src/helpers/load.ts b/src/helpers/load.ts\n--- a/src/helpers/load.ts\n+++ b/src/helpers/load.ts\n", "");
        let p = pick_units(&diff, files(&[("src/helpers/load.ts", src)]), 25);
        assert_eq!(p.units[0].symbols, ["loadWidget", "shape"]);
    }

    #[test]
    fn a_nested_template_literal_and_a_stray_quote_do_not_break_test_ranges() {
        let src = "\
import { test } from '@playwright/test';

function isDraft(x) {
  return /don't/.test(x);
}

test('first', async ({ page }) => {
  const label = `${wrap(`(`)} draft`;
  await page.goto('/');
});

test('second', async () => {});
";
        let p = pick_units(
            &added("src/a.spec.ts", src),
            files(&[("src/a.spec.ts", src)]),
            25,
        );
        let tests: Vec<(String, usize, usize)> = p
            .units
            .iter()
            .filter(|u| u.kind == UnitKind::Test)
            .map(|u| (u.name.clone(), u.start_line, u.end_line))
            .collect();
        assert_eq!(
            tests,
            [("first".to_owned(), 7, 10), ("second".to_owned(), 12, 12)]
        );
    }

    #[test]
    fn a_helper_named_only_in_a_comment_or_string_or_with_a_short_name_picks_no_test() {
        let helpers = "\
export async function openWidgets(page) {
  await page.goto('/widgets');
}

export function go(page) {
  return page.goto('/');
}
";
        let spec = "\
import { test } from '@playwright/test';

test('mentions', async ({ page }) => {
  // openWidgets(page) used to run here
  await page.goto('openWidgets(page)');
});

test('short', async ({ page }) => {
  await go(page);
});
";
        let diff = section("src/helpers/widgets.ts", 2, &["-  await page.goto('/');", "+  await page.goto('/widgets');"])
            + &section("src/helpers/widgets.ts", 6, &["-  return page;", "+  return page.goto('/');"])
                .replace("diff --git a/src/helpers/widgets.ts b/src/helpers/widgets.ts\n--- a/src/helpers/widgets.ts\n+++ b/src/helpers/widgets.ts\n", "")
            + &section("src/a.spec.ts", 1, &["-import { test } from '@playwright/test'", "+import { test } from '@playwright/test';"]);
        let p = pick_units(
            &diff,
            files(&[("src/helpers/widgets.ts", helpers), ("src/a.spec.ts", spec)]),
            25,
        );
        assert_eq!(
            p.units.iter().map(|u| u.kind.as_str()).collect::<Vec<_>>(),
            ["helper"],
            "{:?}",
            summary(&p)
        );
        assert_eq!(p.units[0].symbols, ["go", "openWidgets"]);
    }

    #[test]
    fn a_changed_local_const_or_call_is_attributed_to_its_function() {
        let src = "\
export async function seedWidget(request) {
  const body = { name: 'w' };
  logStep('seed');
  await request.post('/api/widgets', { data: body });
}
";
        let diff = section(
            "src/helpers/seed.ts",
            2,
            &[
                "-  const body = {};",
                "+  const body = { name: 'w' };",
                "+  logStep('seed');",
            ],
        );
        let p = pick_units(&diff, files(&[("src/helpers/seed.ts", src)]), 25);
        assert_eq!(p.units[0].symbols, ["seedWidget"]);
    }

    #[test]
    fn a_quoted_diff_path_is_unquoted_as_git_writes_it() {
        let src = "test('café', async () => {});\n";
        let diff = "diff --git \"a/tests/caf\\303\\251 \\\"x\\\".spec.ts\" \"b/tests/caf\\303\\251 \\\"x\\\".spec.ts\"\n--- \"a/tests/caf\\303\\251 \\\"x\\\".spec.ts\"\n+++ \"b/tests/caf\\303\\251 \\\"x\\\".spec.ts\"\n@@ -1,1 +1,1 @@\n-test('cafe', async () => {});\n+test('café', async () => {});\n";
        let p = pick_units(diff, files(&[("tests/café \"x\".spec.ts", src)]), 25);
        assert_eq!(
            p.units.iter().map(|u| u.file.as_str()).collect::<Vec<_>>(),
            ["tests/café \"x\".spec.ts"],
            "{:?} uncovered {:?}",
            summary(&p),
            p.uncovered_files
        );
        assert_eq!(unquote_c("\"a\\tb\\\\c\""), "a\tb\\c");
    }

    #[test]
    fn config_units_form_one_dispatch_group_at_the_first_configs_place() {
        let u = |file: &str, kind| Unit {
            file: file.into(),
            name: file.into(),
            kind,
            start_line: 1,
            end_line: 1,
            reason: "r".into(),
            body_changed: true,
            helpers_called: Vec::new(),
            symbols: Vec::new(),
        };
        let units = [
            u("src/a.spec.ts", UnitKind::Test),
            u(".env.sample", UnitKind::Config),
            u("src/helpers/a.ts", UnitKind::Helper),
            u("playwright.config.ts", UnitKind::Config),
            u("src/a.spec.ts", UnitKind::SpecSetup),
        ];
        assert_eq!(
            dispatch_groups(&units),
            [vec![0], vec![1, 3], vec![2], vec![4]],
            "one dispatch per test, hook and setup lines; the configs in one"
        );
        let helpers = [
            u("src/helpers/a.ts", UnitKind::Helper),
            u("src/a.spec.ts", UnitKind::Test),
            u(".env.sample", UnitKind::Config),
            u("src/helpers/b.ts", UnitKind::Helper),
            u("src/b.spec.ts", UnitKind::Hook),
        ];
        assert_eq!(
            dispatch_groups(&helpers),
            [vec![0, 3], vec![1], vec![2], vec![4]],
            "every helper in one dispatch, at the first helper's place"
        );
        assert_eq!(
            dispatch_plan(&helpers, 2),
            [vec![0, 3], vec![1], vec![2], vec![4], vec![1], vec![4]],
            "a second round of the test and the hook; the groups once"
        );
        assert_eq!(dispatch_plan(&helpers, 1), dispatch_groups(&helpers));
        assert_eq!(dispatch_groups(&units[..1]), [vec![0]]);
        assert!(dispatch_groups(&[]).is_empty());
    }

    fn pack_files() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "tests/a.spec.ts",
                "import { test } from '../fixtures/base';\nimport { WidgetsPage } from '../pages/WidgetsPage';\nimport { expect } from '@playwright/test';\n\ntest('a', async () => {});\n",
            ),
            ("src/new.ts", "export const x = 1;\n"),
            ("README.md", "# Widgets\n"),
            ("playwright.config.ts", "export default { retries: 0 };\n"),
            ("fixtures/base.ts", "export const test = base.extend({});\n"),
            ("pages/WidgetsPage.ts", "export class WidgetsPage {}\n"),
            ("pages/Other.ts", "export class Other {}\n"),
        ]
    }

    fn pack_diff() -> String {
        section(
            "tests/a.spec.ts",
            5,
            &["-test('b', async () => {});", "+test('a', async () => {});"],
        ) + &added("src/new.ts", "export const x = 1;\n")
            + &added("README.md", "# Widgets\n")
    }

    #[test]
    fn the_pack_holds_the_changed_files_the_config_and_their_imports_with_line_numbers() {
        let pack = context_pack(&pack_diff(), files(&pack_files()), 60_000);
        assert_eq!(
            pack.files,
            [
                "tests/a.spec.ts",
                "src/new.ts",
                "playwright.config.ts",
                "fixtures/base.ts",
                "pages/WidgetsPage.ts",
            ]
        );
        assert!(pack.left_out.is_empty());
        assert!(pack.text.contains("head commit"), "{}", pack.text);
        assert!(pack.text.contains("===== HEAD FILE: tests/a.spec.ts =====\n    1\timport { test } from '../fixtures/base';\n"), "{}", pack.text);
        assert!(pack.text.contains("    5\ttest('a', async () => {});"));
        assert!(!pack.text.contains("README.md") && !pack.text.contains("pages/Other.ts"));
    }

    #[test]
    fn an_oversized_pack_keeps_the_changed_files_and_lists_the_rest() {
        let full = context_pack(&pack_diff(), files(&pack_files()), 60_000);
        let changed_only = full
            .text
            .find("===== HEAD FILE: playwright.config.ts")
            .unwrap();
        let pack = context_pack(&pack_diff(), files(&pack_files()), changed_only);
        assert_eq!(pack.files, ["tests/a.spec.ts", "src/new.ts"]);
        assert_eq!(
            pack.left_out,
            [
                "playwright.config.ts",
                "fixtures/base.ts",
                "pages/WidgetsPage.ts"
            ]
        );
        assert!(pack.text.contains("Left out of this pack for size, read them with your tools: playwright.config.ts, fixtures/base.ts, pages/WidgetsPage.ts"), "{}", pack.text);
        assert!(pack.text.len() <= changed_only + 200);
    }

    const TWO_TESTS: &str = "\
import { test } from '@playwright/test';

test('first', async () => {
  await Promise.resolve();
});
test('second', async () => {
  await Promise.resolve();
});
";

    #[test]
    fn a_deleted_test_does_not_mark_the_test_right_after_it() {
        let diff = section(
            "src/a.spec.ts",
            5,
            &[
                " });",
                "-test('gone', async () => {",
                "-  await Promise.resolve();",
                "-});",
                " test('second', async () => {",
            ],
        );
        let p = pick_units(&diff, files(&[("src/a.spec.ts", TWO_TESTS)]), 25);
        assert!(p.units.is_empty(), "{:?}", summary(&p));
    }

    #[test]
    fn a_line_deleted_at_the_end_of_a_body_marks_that_test() {
        let diff = section(
            "src/a.spec.ts",
            4,
            &[
                "   await Promise.resolve();",
                "-  await expect(page).toHaveTitle('Widgets');",
                " });",
            ],
        );
        let p = pick_units(&diff, files(&[("src/a.spec.ts", TWO_TESTS)]), 25);
        assert_eq!(
            summary(&p),
            [("src/a.spec.ts".into(), "test", "first".into(), 3, 5, true)]
        );
    }

    #[test]
    fn a_deleted_helper_does_not_mark_the_declaration_right_after_it() {
        let src = "\
export async function openWidgets(page) {
  await page.goto('/widgets');
}
export function widgetName(n) {
  return `widget-${n}`;
}
";
        let diff = section(
            "src/helpers/widgets.ts",
            3,
            &[
                " }",
                "-export function oldName(n) {",
                "-  return n;",
                "-}",
                " export function widgetName(n) {",
            ],
        );
        let p = pick_units(&diff, files(&[("src/helpers/widgets.ts", src)]), 25);
        assert_eq!(p.units.len(), 1, "{:?}", summary(&p));
        assert!(p.units[0].symbols.is_empty(), "{:?}", p.units[0].symbols);
    }

    const SETUP_SPEC: &str = "\
import { test, expect } from '@playwright/test';

const BASE = '/widgets';

test.describe('Widgets', () => {
  test.use({ storageState: 'admin.json' });

  test('lists widgets', async ({ page }) => {
    await page.goto(BASE);
  });
});
";

    #[test]
    fn changed_lines_outside_every_picked_test_get_one_spec_setup_unit() {
        let p = pick_units(
            &added("src/a.spec.ts", SETUP_SPEC),
            files(&[("src/a.spec.ts", SETUP_SPEC)]),
            25,
        );
        assert_eq!(
            summary(&p),
            [
                (
                    "src/a.spec.ts".into(),
                    "test",
                    "Widgets > lists widgets".into(),
                    8,
                    10,
                    true
                ),
                (
                    "src/a.spec.ts".into(),
                    "spec-setup",
                    "setup lines of src/a.spec.ts".into(),
                    3,
                    11,
                    true
                ),
            ]
        );
        assert!(
            p.units[1].reason.contains("3, 5, 6, 11"),
            "{}",
            p.units[1].reason
        );
    }

    #[test]
    fn an_import_or_blank_line_left_over_makes_no_spec_setup_unit() {
        let diff = section(
            "src/a.spec.ts",
            1,
            &[
                "-import { test } from '@playwright/test';",
                "+import { test, expect } from '@playwright/test';",
                " ",
            ],
        ) + &section("src/a.spec.ts", 9, &["-    await page.goto('/');", "+    await page.goto(BASE);"])
            .replace("diff --git a/src/a.spec.ts b/src/a.spec.ts\n--- a/src/a.spec.ts\n+++ b/src/a.spec.ts\n", "");
        let p = pick_units(&diff, files(&[("src/a.spec.ts", SETUP_SPEC)]), 25);
        assert_eq!(
            p.units.iter().map(|u| u.kind.as_str()).collect::<Vec<_>>(),
            ["test"]
        );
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
    fn tests_with_computed_titles_or_built_by_a_helper_get_a_spec_setup_unit() {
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
        let got: Vec<(&str, &str, usize, usize)> = p
            .units
            .iter()
            .map(|u| (u.file.as_str(), u.kind.as_str(), u.start_line, u.end_line))
            .collect();
        assert_eq!(
            got,
            [
                ("tests/built.spec.ts", "spec-setup", 3, 3),
                ("tests/looped.spec.ts", "spec-setup", 3, 7),
            ]
        );
        assert!(p.uncovered_files.is_empty(), "{:?}", p.uncovered_files);
    }

    #[test]
    fn a_test_file_whose_only_change_is_its_setup_gets_a_spec_setup_unit() {
        let diff = section(
            "src/a.spec.ts",
            6,
            &[
                "-  test.use({ storageState: 'user.json' });",
                "+  test.use({ storageState: 'admin.json' });",
            ],
        );
        let p = pick_units(&diff, files(&[("src/a.spec.ts", SETUP_SPEC)]), 25);
        assert_eq!(
            summary(&p),
            [(
                "src/a.spec.ts".into(),
                "spec-setup",
                "setup lines of src/a.spec.ts".into(),
                6,
                6,
                true
            )]
        );
        assert!(p.uncovered_files.is_empty());
    }

    #[test]
    fn a_test_file_changed_only_in_its_imports_stays_uncovered() {
        let diff = section(
            "src/a.spec.ts",
            1,
            &[
                "-import { test } from '@playwright/test';",
                "+import { test, expect } from '@playwright/test';",
            ],
        );
        let p = pick_units(&diff, files(&[("src/a.spec.ts", SETUP_SPEC)]), 25);
        assert!(p.units.is_empty(), "{:?}", summary(&p));
        assert_eq!(p.uncovered_files, ["src/a.spec.ts"]);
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
