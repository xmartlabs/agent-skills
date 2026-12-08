//! Line scans of TypeScript and JavaScript source that the pre-existing
//! label uses to tell whether a pull request newly calls the code a finding
//! quotes: declarations and their extent, CommonJS export names, tsconfig path
//! aliases and whether an import specifier points at a file. Kept from the
//! former blast-radius port.

use std::collections::HashMap;

use serde_json::Value;
use tribunal_core::js;
pub use tribunal_core::lang::typescript::is_test;
use tribunal_core::lang::typescript::{
    declaration, ident_end, is_comment as is_comment_line, is_ident, skip_ws,
};

use crate::import_adjacency::{posix_dirname, posix_join, posix_normalize, source_ext};

fn no_ext(p: &str) -> &str {
    source_ext(p).map_or(p, |e| &p[..p.len() - e.len()])
}

fn trim_start(s: &str) -> &str {
    s.trim_start_matches(js::is_js_whitespace)
}

fn trim_end(s: &str) -> &str {
    s.trim_end_matches(js::is_js_whitespace)
}

/// `(^|[^\w$])name([^\w$]|$)`: `name` as a whole identifier.
pub fn has_word(s: &str, name: &str) -> bool {
    let b = s.as_bytes();
    s.match_indices(name).any(|(i, _)| {
        let end = i + name.len();
        (i == 0 || !is_ident(b[i - 1])) && (end == b.len() || !is_ident(b[end]))
    })
}

/// `String.prototype.slice(0, n)` over UTF-16 units. A cut through a
/// surrogate pair keeps the lead surrogate in JavaScript; a Rust string cannot
/// hold it, so the pair is dropped (a declared difference).
#[must_use]
pub fn utf16_prefix(s: &str, n: usize) -> &str {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        units += c.len_utf16();
        if units > n {
            return &s[..i];
        }
    }
    s
}

// ---------------------------------------------------------------------------
// localeCompare

// ---------------------------------------------------------------------------
// The diff

// ---------------------------------------------------------------------------
// Declarations

/// One top-level declaration found by the column-0 heuristic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decl {
    pub name: String,
    /// `function`, `function*`, `const`, ..., or `cjs` for `exports.x =`.
    pub kind: String,
    pub exported: bool,
    /// First line, including the comment block right above it (1-based).
    pub start: usize,
    /// The declaration's own line.
    pub at: usize,
    pub end: usize,
    pub body: String,
    /// The name importers use: differs only for `module.exports = { a: b }`.
    pub export_as: String,
}

impl Decl {
    fn is_type(&self) -> bool {
        self.kind == "type" || self.kind == "interface"
    }
}

/// DECL_RE: `(exported, kind, name)`.
fn match_decl(l: &str) -> Option<(bool, String, String)> {
    declaration(l).map(|d| (d.exported, d.kind, d.name))
}

/// CJS_DECL_RE: `exports.name =` or `module.exports.name =`.
fn match_cjs_decl(l: &str) -> Option<String> {
    let i = if l.starts_with("module.exports.") {
        15
    } else if l.starts_with("exports.") {
        8
    } else {
        return None;
    };
    let end = ident_end(l, i)?;
    let j = skip_ws(l, end);
    (l.as_bytes().get(j) == Some(&b'=')).then(|| l[i..end].to_owned())
}

/// CJS_OBJECT_START: `module.exports = {`, returning what follows the brace.
fn cjs_object_rest(l: &str) -> Option<&str> {
    let rest = l.strip_prefix("module.exports")?;
    let i = skip_ws(rest, 0);
    let rest = rest[i..].strip_prefix('=')?;
    let i = skip_ws(rest, 0);
    rest[i..].strip_prefix('{')
}

/// `/\}\s*;?\s*$/`: where the closing brace starts, if the text ends with one.
fn closing_brace(text: &str) -> Option<usize> {
    let t = trim_end(text);
    let t = trim_end(t.strip_suffix(';').unwrap_or(t));
    t.ends_with('}').then(|| t.len() - 1)
}

/// `.replace(/\/\/[^\n]*/g, "")`.
fn strip_line_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("//") {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        rest = rest.find('\n').map_or("", |n| &rest[n..]);
    }
    out.push_str(rest);
    out
}

/// CJS_ENTRY on a trimmed entry: `(exported, local)`.
fn cjs_entry(e: &str) -> Option<(String, String)> {
    let a = ident_end(e, 0)?;
    let j = skip_ws(e, a);
    if j == e.len() {
        return Some((e[..a].to_owned(), e[..a].to_owned()));
    }
    if e.as_bytes()[j] != b':' {
        return None;
    }
    let k = skip_ws(e, j + 1);
    let b = ident_end(e, k)?;
    (b == e.len()).then(|| (e[..a].to_owned(), e[k..b].to_owned()))
}

/// `cjsExportNames(lines)`: local name to the name an importer uses, from
/// every `module.exports = {...}`.
pub(crate) fn cjs_export_names(lines: &[&str]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(first) = cjs_object_rest(lines[i]) else {
            i += 1;
            continue;
        };
        let mut text = first.to_owned();
        let mut j = i;
        while !trim_start(lines[j]).starts_with('}')
            && closing_brace(&text).is_none()
            && j + 1 < lines.len()
            && j - i < 500
        {
            j += 1;
            text.push('\n');
            text.push_str(lines[j]);
        }
        if let Some(b) = closing_brace(&text) {
            text.truncate(b);
        }
        for entry in strip_line_comments(&text).split(',') {
            if let Some((exported, local)) = cjs_entry(js::trim(entry)) {
                out.insert(local, exported);
            }
        }
        i = j + 1;
    }
    out
}

/// `declarations(content)`: every top-level declaration, each owning the
/// comment block right above it and running to the next one's start.
pub fn declarations(content: &str) -> Vec<Decl> {
    let lines: Vec<&str> = content.split('\n').collect();
    let mut decls: Vec<Decl> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let (exported, kind, name) = match match_decl(l) {
            Some(m) => m,
            None => match match_cjs_decl(l) {
                Some(name) => (true, "cjs".to_owned(), name),
                None => continue,
            },
        };
        let mut lead = i;
        while lead > 0 && is_comment_line(lines[lead - 1]) {
            lead -= 1;
        }
        decls.push(Decl {
            name,
            kind,
            exported,
            start: lead + 1,
            at: i + 1,
            end: 0,
            body: String::new(),
            export_as: String::new(),
        });
    }
    let cjs = cjs_export_names(&lines);
    let starts: Vec<usize> = decls.iter().map(|d| d.start).collect();
    for (i, d) in decls.iter_mut().enumerate() {
        d.end = starts.get(i + 1).map_or(lines.len(), |s| s - 1);
        d.body = lines[(d.at - 1).min(lines.len())..d.end.max(d.at - 1)].join("\n");
        if cjs.contains_key(&d.name) && !d.is_type() {
            d.exported = true;
        }
        d.export_as = cjs.get(&d.name).cloned().unwrap_or_else(|| d.name.clone());
    }
    decls
}

// ---------------------------------------------------------------------------
// tsconfig aliases and specifiers

/// `stripJsonc`: comments removed outside strings, then trailing commas.
pub(crate) fn strip_jsonc(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < c.len() {
        if c[i] == '"' {
            let mut j = i + 1;
            while j < c.len() && c[j] != '"' {
                j += if c[j] == '\\' { 2 } else { 1 };
            }
            out.extend(&c[i..(j + 1).min(c.len())]);
            i = j;
        } else if c[i] == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            out.push('\n');
        } else if c[i] == '/' && c.get(i + 1) == Some(&'*') {
            let end = (i + 2..c.len().saturating_sub(1)).find(|&k| c[k] == '*' && c[k + 1] == '/');
            i = end.map_or(c.len(), |e| e + 1);
        } else {
            out.push(c[i]);
        }
        i += 1;
    }
    strip_trailing_commas(&out)
}

/// `.replace(/,(\s*[}\]])/g, "$1")`.
fn strip_trailing_commas(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s.as_bytes()[i] == b',' {
            let j = skip_ws(s, i + 1);
            if matches!(s.as_bytes().get(j), Some(b'}' | b']')) {
                out.push_str(&s[i + 1..=j]);
                i = j + 1;
                continue;
            }
        }
        let c = s[i..].chars().next().expect("char boundary");
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// `readAliases(tsconfigText)`: `compilerOptions.paths` keys to their first
/// target joined to `baseUrl`, in the key order JavaScript keeps. Anything
/// that throws in the script (bad JSON, a non-string base or target) is no
/// aliases at all.
pub fn read_aliases(tsconfig: Option<&str>) -> Vec<(String, String)> {
    let text = strip_jsonc(tsconfig.unwrap_or(""));
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Value::Object(root) = &parsed else {
        return Vec::new();
    };
    let opts = match root.get("compilerOptions") {
        Some(Value::Object(o)) => o,
        _ => return Vec::new(),
    };
    let base = opts.get("baseUrl").filter(|b| js::truthy(Some(b)));
    let entries: Vec<(String, Value)> = match opts.get("paths") {
        Some(Value::Object(m)) => tribunal_core::profile::js_ext::ordered_entries(m)
            .into_iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        Some(Value::Array(a)) => a
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for (k, v) in entries {
        let Value::Array(targets) = v else { continue };
        let Some(first) = targets.first().filter(|t| js::truthy(Some(t))) else {
            continue;
        };
        let base = match base {
            None => ".",
            Some(Value::String(s)) => s.as_str(),
            Some(_) => return Vec::new(),
        };
        let Value::String(first) = first else {
            return Vec::new();
        };
        // `aliases["__proto__"] = string` sets nothing.
        if k != "__proto__" {
            out.push((k, posix_normalize(&posix_join(&[base, first]))));
        }
    }
    out
}

/// `v.replace(/\*$/, repl)` with a string replacement: `$$`, `$&`, `` $` ``
/// and `$'` expand; with no capture groups every other `$` stays literal.
fn replace_trailing_star(v: &str, repl: &str) -> String {
    let Some(before) = v.strip_suffix('*') else {
        return v.to_owned();
    };
    let mut out = before.to_owned();
    let mut chars = repl.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('$') => out.push('$'),
            Some('&') => out.push('*'),
            Some('`') => out.push_str(before),
            Some('\'') => {}
            _ => {
                out.push('$');
                continue;
            }
        }
        chars.next();
    }
    out
}

/// `specPointsAt(spec, importer, target, aliases)`: does a relative or
/// aliased specifier written in `importer` name `target`?
pub fn spec_points_at(
    spec: &str,
    importer: &str,
    target: &str,
    aliases: &[(String, String)],
) -> bool {
    let resolved = if spec.starts_with('.') {
        Some(posix_normalize(&posix_join(&[
            &posix_dirname(importer),
            spec,
        ])))
    } else {
        aliases.iter().find_map(|(k, v)| {
            if let Some(prefix) = k.strip_suffix("/*") {
                if let Some(rest) = spec.strip_prefix(&k[..prefix.len() + 1]) {
                    return Some(posix_normalize(&replace_trailing_star(v, rest)));
                }
            }
            (k == spec).then(|| posix_normalize(v))
        })
    };
    let Some(resolved) = resolved else {
        return false;
    };
    let t = no_ext(target);
    let r = no_ext(&resolved);
    r == t || format!("{r}/index") == t
}
