//! `ast_bindings::binding_refs`, which the pre-existing label uses to tell
//! whether a pull request newly calls the code a finding quotes, against what
//! the retired `blast-radius.mjs` printed with `typescript` loaded.
//!
//! What the script printed is read from `tests/goldens/ast-bindings/`, one file
//! per test. Each keeps, for each time a test asks, a SHA-256 of the input
//! with what the script printed. The script is gone, so the goldens are final:
//! a generator edited so that its inputs change fails here, and there is
//! nothing to regenerate them with.

mod common;
use common::*;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};
use tribunal_context::ast_bindings;

const BLAST: &str = "rust/crates/tribunal-context/src/js/blast-radius.mjs";
const ATTENTION: &str = "rust/crates/tribunal-context/src/js/attention-facts.mjs";

// ---------------------------------------------------------------------------
// Goldens

const REGENERATE: &str =
    "the script is retired and these goldens are final: keep the generators' inputs unchanged";

fn regenerating() -> bool {
    std::env::var("TRIBUNAL_REGEN_GOLDENS").is_ok_and(|v| v == "1")
}

fn exploring() -> bool {
    std::env::var_os("TRIBUNAL_AST_SEED").is_some()
}

/// A SHA-256 of each module the oracle scripts reach through a relative
/// import, by path in the plugin.
fn module_hashes() -> BTreeMap<String, String> {
    let import = regex::Regex::new(r#"(?:from|import)\s*\(?\s*"(\.{1,2}/[^"]+)""#).unwrap();
    let root = plugin_root().canonicalize().unwrap();
    let mut seen = BTreeMap::new();
    let mut todo: Vec<PathBuf> = [BLAST, ATTENTION]
        .iter()
        .map(|s| {
            root.join(s).canonicalize().unwrap_or_else(|e| {
                panic!("{s}: {e}; the oracle is retired, its goldens are final")
            })
        })
        .collect();
    while let Some(file) = todo.pop() {
        let key = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if seen.contains_key(&key) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for m in import.captures_iter(&text) {
            let dep = file.parent().unwrap().join(&m[1]);
            todo.push(
                dep.canonicalize()
                    .unwrap_or_else(|e| panic!("{}: {e}", dep.display())),
            );
        }
        seen.insert(key, sha256_hex(text.as_bytes()));
    }
    seen
}

/// The scripts in `recorded` (path in `root` to SHA-256) whose text changed.
/// A script no longer there is retired: the golden is its final record, so
/// it is not checked.
fn stale_in(root: &Path, recorded: &Value) -> Vec<String> {
    recorded
        .as_object()
        .expect("recordedWith is an object")
        .iter()
        .filter_map(|(path, sha)| match std::fs::read(root.join(path)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => panic!("{path}: {e}"),
            Ok(text) => (json!(sha256_hex(&text)) != *sha).then(|| path.clone()),
        })
        .collect()
}

/// This run's machine-specific paths and the placeholders a golden keeps
/// them as, longest first so a path inside another is replaced after it.
fn path_pairs(root: Option<&Path>, ts: Option<&Path>) -> Vec<(String, &'static str)> {
    let both = |p: &Path, raw: &'static str, real: &'static str| {
        let real_path = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        [
            (p.to_string_lossy().into_owned(), raw),
            (real_path.to_string_lossy().into_owned(), real),
        ]
    };
    let mut v: Vec<(String, &'static str)> =
        both(&plugin_root(), "<PLUGIN>", "<PLUGIN_REAL>").into();
    if let Some(r) = root {
        v.extend(both(r, "<ROOT>", "<ROOT_REAL>"));
    }
    if let Some(t) = ts {
        v.extend(both(t, "<TS>", "<TS_REAL>"));
    }
    v.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    v
}

fn to_golden(v: &Value, paths: &[(String, &str)]) -> Value {
    let text = paths
        .iter()
        .fold(v.to_string(), |t, (p, ph)| t.replace(p.as_str(), ph));
    serde_json::from_str(&text).unwrap()
}

fn from_golden(v: &Value, paths: &[(String, &str)]) -> Value {
    let text = paths
        .iter()
        .fold(v.to_string(), |t, (p, ph)| t.replace(ph, p.as_str()));
    serde_json::from_str(&text).unwrap()
}

/// One test's golden: what the scripts printed, in the order the test asks.
/// Regenerating, each answer is the scripts' and is written as it comes;
/// exploring, it is the scripts' and nothing is written; otherwise it is the
/// recorded one, checked against the input the test asks it for.
struct Golden {
    path: PathBuf,
    mode: Mode,
    with: Value,
    typescript: String,
    records: Vec<Value>,
    next: usize,
}

#[derive(PartialEq)]
enum Mode {
    Record,
    Live,
    Replay,
}

impl Golden {
    fn open(name: &str) -> Golden {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/goldens/ast-bindings")
            .join(format!("{name}.json"));
        if regenerating() {
            assert!(
                !exploring(),
                "unset TRIBUNAL_AST_SEED to regenerate: the goldens hold the default seeds"
            );
            return Golden {
                path,
                mode: Mode::Record,
                with: json!(module_hashes()),
                typescript: ts_parser_name(&ts_from()),
                records: Vec::new(),
                next: 0,
            };
        }
        if exploring() {
            return Golden::live();
        }
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e}; {REGENERATE}", path.display()));
        let golden: Value = serde_json::from_str(&text).unwrap();
        let stale = stale_in(&plugin_root(), &golden["recordedWith"]);
        assert!(
            stale.is_empty(),
            "{stale:?} changed since {} was recorded; {REGENERATE}",
            path.display()
        );
        Golden {
            path,
            mode: Mode::Replay,
            with: golden["recordedWith"].clone(),
            typescript: golden["typescript"].as_str().unwrap().to_owned(),
            records: golden["records"].as_array().unwrap().clone(),
            next: 0,
        }
    }

    /// Always the scripts' answers, never recorded: for inputs no golden can
    /// hold.
    fn live() -> Golden {
        Golden {
            path: PathBuf::new(),
            mode: Mode::Live,
            with: Value::Null,
            typescript: ts_parser_name(&ts_from()),
            records: Vec::new(),
            next: 0,
        }
    }

    /// The scripts' answer to `input`, which `run` asks them for.
    fn answer(
        &mut self,
        input: &Value,
        paths: &[(String, &str)],
        run: impl FnOnce() -> Value,
    ) -> Value {
        let fingerprint = json!(sha256_hex(to_golden(input, paths).to_string().as_bytes()));
        match self.mode {
            Mode::Live => {
                assert_not_retired();
                run()
            }
            Mode::Record => {
                assert_not_retired();
                let v = run();
                self.records
                    .push(json!({"input": fingerprint, "js": to_golden(&v, paths)}));
                std::fs::create_dir_all(self.path.parent().unwrap()).unwrap();
                std::fs::write(&self.path, self.text()).unwrap();
                v
            }
            Mode::Replay => {
                let r = self.records.get(self.next).unwrap_or_else(|| {
                    panic!(
                        "{} holds {} answers and the test asks for more; {REGENERATE}",
                        self.path.display(),
                        self.records.len()
                    )
                });
                assert_eq!(
                    r["input"],
                    fingerprint,
                    "answer {} of {}: the generator changed; {REGENERATE}",
                    self.next,
                    self.path.display()
                );
                self.next += 1;
                from_golden(&r["js"], paths)
            }
        }
    }

    /// The golden as written: one line per case of a batch, compact, so the
    /// biggest stay small and a regeneration's diff names the cases it moved.
    fn text(&self) -> String {
        let line = |v: &Value| serde_json::to_string(v).unwrap();
        let records: Vec<String> = self
            .records
            .iter()
            .map(|r| {
                let js = match r["js"].as_array() {
                    Some(cases) => format!(
                        "[\n{}\n    ]",
                        cases
                            .iter()
                            .map(|c| format!("      {}", line(c)))
                            .collect::<Vec<_>>()
                            .join(",\n")
                    ),
                    None => line(&r["js"]),
                };
                format!("    {{\"input\": {}, \"js\": {js}}}", line(&r["input"]))
            })
            .collect();
        let text = format!(
            "{{\n  \"recordedWith\": {},\n  \"typescript\": {},\n  \"records\": [\n{}\n  ]\n}}\n",
            line(&self.with),
            line(&json!(self.typescript)),
            records.join(",\n")
        );
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["records"], json!(self.records));
        text
    }

    /// Every recorded answer was asked for.
    fn done(&self) {
        if self.mode == Mode::Replay {
            assert_eq!(
                self.next,
                self.records.len(),
                "{} holds answers the test no longer asks for; {REGENERATE}",
                self.path.display()
            );
        }
    }
}

fn assert_not_retired() {
    for s in [BLAST, ATTENTION] {
        assert!(
            plugin_root().join(s).exists(),
            "{s} is retired: this run needs the scripts' answers, and only the goldens hold them"
        );
    }
}

/// A recorded script that is gone is retired and skipped; one still there is
/// checked, whatever else is gone.
#[test]
fn a_retired_script_is_not_checked_for_staleness() {
    let root = scratch("ast-retired");
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::write(root.join("lib/kept.mjs"), "export const a = 1;\n").unwrap();
    let recorded = json!({
        "lib/kept.mjs": sha256_hex(b"export const a = 1;\n"),
        "lib/retired.mjs": sha256_hex(b"export const b = 1;\n"),
    });
    assert_eq!(stale_in(&root, &recorded), Vec::<String>::new());
    std::fs::write(root.join("lib/kept.mjs"), "export const a = 2;\n").unwrap();
    assert_eq!(stale_in(&root, &recorded), vec!["lib/kept.mjs".to_owned()]);
    std::fs::remove_file(root.join("lib/kept.mjs")).unwrap();
    assert_eq!(stale_in(&root, &recorded), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// The typescript package

/// The directory `TRIBUNAL_TS_FROM` names, checked to hold `typescript`.
/// Panics, failing the test, when it is unset or holds none.
fn ts_from() -> PathBuf {
    let Some(dir) = std::env::var_os("TRIBUNAL_TS_FROM").filter(|d| !d.is_empty()) else {
        panic!(
            "TRIBUNAL_TS_FROM is not set: these differential tests compare against the script \
             WITH typescript loaded. Point it at a directory whose node_modules holds typescript \
             (any TypeScript repo you review), e.g. TRIBUNAL_TS_FROM=<repo> cargo test -- --include-ignored"
        );
    };
    let dir = PathBuf::from(dir);
    let probe = Command::new("node")
        .arg("-e")
        .arg("require(require('node:path').join(process.argv[1], 'node_modules', 'typescript'))")
        .arg(&dir)
        .output()
        .expect("node must be on PATH");
    assert!(
        probe.status.success(),
        "TRIBUNAL_TS_FROM={} has no loadable node_modules/typescript: {}",
        dir.display(),
        String::from_utf8_lossy(&probe.stderr)
    );
    dir
}

/// `typescript <version>`, as the script names its parser.
fn ts_parser_name(dir: &Path) -> String {
    let out = Command::new("node")
        .arg("-e")
        .arg("process.stdout.write('typescript ' + require(require('node:path').join(process.argv[1], 'node_modules', 'typescript')).version)")
        .arg(dir)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

// ---------------------------------------------------------------------------
// Function-level batches: the script's exported functions on many inputs

const HARNESS: &str = r#"
import path from "node:path";
import { pathToFileURL } from "node:url";
const root = process.argv[2];
const br = await import(pathToFileURL(path.join(root, "rust/crates/tribunal-context/src/js/blast-radius.mjs")).href);
const af = await import(pathToFileURL(path.join(root, "rust/crates/tribunal-context/src/js/attention-facts.mjs")).href);
const ts = af.loadTypescript([process.env.TRIBUNAL_TS_FROM]);
if (!ts) {
  process.stderr.write("no typescript under TRIBUNAL_TS_FROM\n");
  process.exit(3);
}
let input = "";
for await (const c of process.stdin) input += c;
const run = (c) => {
  switch (c.fn) {
    case "bindingRefs":
      return br.bindingRefs(ts, c.file, c.content, c.target, c.name, c.aliases);
    case "returnsPromise":
      return br.returnsPromise(ts, c.file, c.content, c.name);
    case "factsForFile":
      return af.factsForFile(ts, c.file, c.content, new Set(c.added));
    case "statusOrderFacts":
      return af.statusOrderFacts(ts, c.file, c.content, new Set(c.added));
    case "testFacts":
      return af.testFacts(ts, c.file, c.content, new Set(c.added));
    case "ownFacts":
      return [...af.factsForFile(ts, c.file, c.content, new Set(c.added)), ...af.statusOrderFacts(ts, c.file, c.content, new Set(c.added))];
    case "contractFacts":
      return af.contractFacts(ts, c.file, c.base, c.content);
    case "exportedShapes":
      return [...af.exportedShapes(ts, c.file, c.content)];
    case "addedLines":
      return [...af.addedLines(c.diff)].map(([f, s]) => [f, [...s]]);
    case "baseBlobs":
      return [...af.baseBlobs(c.diff)];
  }
  throw new Error("unknown fn " + c.fn);
};
const kindOf = (f) => (/\.tsx$/.test(f) ? ts.ScriptKind.TSX : /\.jsx$/.test(f) ? ts.ScriptKind.JSX : /\.(js|mjs|cjs)$/.test(f) ? ts.ScriptKind.JS : ts.ScriptKind.TS);
const diag = (c) =>
  typeof c.content === "string"
    ? ts.createSourceFile(c.file, c.content, ts.ScriptTarget.Latest, true, kindOf(c.file)).parseDiagnostics.map((d) => ts.flattenDiagnosticMessageText(d.messageText, " "))
    : [];
const out = JSON.parse(input).map((c) => {
  try {
    return { ok: run(c) ?? null, diag: diag(c) };
  } catch (e) {
    return { err: String(e && e.message) };
  }
});
process.stdout.write(JSON.stringify(out));
"#;

/// The script's answers to every case, from `g`.
fn js_batch(g: &mut Golden, cases: &[Value]) -> Vec<Value> {
    let input = json!({"harness": HARNESS, "cases": cases});
    let v = g.answer(&input, &path_pairs(None, None), || {
        Value::Array(run_harness(cases))
    });
    v.as_array().unwrap().clone()
}

/// Runs every case through the script's functions in one node process.
fn run_harness(cases: &[Value]) -> Vec<Value> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let ts = ts_from();
    let dir = scratch(&format!(
        "ast-harness-{}",
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let script = dir.join("harness.mjs");
    std::fs::write(&script, HARNESS).unwrap();
    let input = dir.join("cases.json");
    std::fs::write(&input, serde_json::to_string(cases).unwrap()).unwrap();
    let out = Command::new("node")
        .arg(&script)
        .arg(plugin_root())
        .env("TRIBUNAL_TS_FROM", &ts)
        .stdin(std::fs::File::open(&input).unwrap())
        .output()
        .expect("node must be on PATH");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "harness failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    v.as_array().unwrap().clone()
}

/// The port's answer to one case, shaped as the harness prints the script's.
fn rust_case(c: &Value) -> Value {
    let s = |k: &str| c[k].as_str().unwrap_or("");
    let ok = match s("fn") {
        "bindingRefs" => {
            let aliases: Vec<(String, String)> = c["aliases"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            match ast_bindings::binding_refs(
                s("file"),
                s("content"),
                s("target"),
                s("name"),
                &aliases,
            ) {
                None => Value::Null,
                Some(b) => json!({
                    "refs": b.refs.iter().map(|r| json!({
                        "line": r.line,
                        "call": r.call,
                        "awaited": r.awaited,
                        "inTry": r.in_try,
                        "text": r.text,
                    })).collect::<Vec<_>>(),
                    "reexports": b.reexports,
                }),
            }
        }
        other => panic!("unknown fn {other}"),
    };
    json!({ "ok": ok })
}

/// Every case gives the same answer on both sides; a mismatch names the case.
/// Returns the script's answers.
fn assert_batch(g: &mut Golden, label: &str, cases: &[Value]) -> Vec<Value> {
    let js = js_batch(g, cases);
    assert_eq!(js.len(), cases.len());
    let mut bad = Vec::new();
    for (i, (c, j)) in cases.iter().zip(&js).enumerate() {
        let r = rust_case(c);
        if r["ok"] != j["ok"] {
            bad.push(format!(
                "case {i} ({}, {}):\n--- source ---\n{}\n--- script ---\n{}\n--- port ---\n{}\n--- typescript parse errors: {}",
                c["fn"],
                c["file"],
                c["content"].as_str().unwrap_or(c["diff"].as_str().unwrap_or("")),
                j["ok"],
                r["ok"],
                j["diag"],
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{label}: {} of {} cases differ\n{}",
        bad.len(),
        cases.len(),
        bad.iter().take(4).cloned().collect::<Vec<_>>().join("\n\n")
    );
    js
}

/// Generated code is valid code: TypeScript's parser reports nothing on it,
/// so a disagreement there is a port defect, not error recovery.
fn assert_valid(label: &str, cases: &[Value], js: &[Value]) {
    for (c, j) in cases.iter().zip(js) {
        assert!(
            j["diag"].as_array().is_none_or(Vec::is_empty),
            "{label}: the generator wrote code typescript does not parse: {}\n{}",
            j["diag"],
            c["content"]
        );
    }
}

/// The references of a batch of `bindingRefs` answers.
fn all_refs(js: &[Value]) -> Vec<Value> {
    js.iter()
        .filter_map(|r| r["ok"]["refs"].as_array())
        .flatten()
        .cloned()
        .collect()
}

fn bind_case(file: &str, content: &str, target: &str, name: &str) -> Value {
    json!({
        "fn": "bindingRefs",
        "file": file,
        "content": content,
        "target": target,
        "name": name,
        "aliases": {"@services/*": "src/services/*", "@lib": "src/lib/index.ts"},
    })
}

// ---------------------------------------------------------------------------
// Hand-written cases: the replays' seeds, then each syntax form on its own

/// The importers `eval/replay-binding-graph.mjs` builds, each a form of
/// import, plus forms it does not cover.
const IMPORTERS: &[(&str, &str)] = &[
    (
        "src/controllers/aliased.ts",
        "import { getAccount as fetchAccount } from '@services/auth';\n\nexport async function handle(req) {\n  const a = await fetchAccount(req.id);\n  try {\n    fetchAccount(req.other);\n  } catch (e) {}\n  return a;\n}\n",
    ),
    (
        "src/controllers/namespace.ts",
        "import * as authSvc from '../services/auth';\n\nexport function poke(id) {\n  authSvc.getAccount(id);\n}\n",
    ),
    (
        "src/legacy/destructured.js",
        "const {\n  getAccount\n} = require('../services/auth');\n\nexports.run = (id) => getAccount(id);\n",
    ),
    (
        "src/legacy/module.js",
        "const svc = require('../services/auth');\n\nexports.go = (id) => {\n  svc.getAccount(id);\n};\n",
    ),
    (
        "src/controllers/barrel.ts",
        "import { getAccount } from '../services';\n\nexport const viaBarrel = (id) => getAccount(id);\n",
    ),
    (
        "src/other/collision.ts",
        "import { getAccount } from './elsewhere';\n\nexport const unrelated = () => getAccount(9);\n",
    ),
    (
        "src/routes/r.ts",
        "import { makeMw } from '../services/auth';\n\nrouter.get('/a', makeMw(['admin']), handler);\nrouter.get('/b', makeMw(['user']), handler);\n",
    ),
    (
        "src/services/index.ts",
        "export { getAccount } from './auth';\nexport * from './auth';\nexport * as everything from './auth';\nexport { getAccount as other } from './auth';\n",
    ),
    (
        "src/widgets/contexts.ts",
        r"import { getAccount, type Account } from '../services/auth';
import type { getAccount as T } from '../services/auth';
import def, { getAccount as g2 } from '../services/auth';

export async function contexts(id: string): Promise<Account> {
  getAccount(id);
  await getAccount(id);
  const a = getAccount(id);
  getAccount(id).then(() => 1);
  getAccount(id).catch(() => 1);
  getAccount(id).finally(() => 1);
  wrap(getAccount(id));
  (getAccount(id));
  void getAccount(id);
  let b; b = getAccount(id);
  getAccount?.(id);
  getAccount(id)?.then(x);
  const c = () => getAccount(id);
  const d = async () => { getAccount(id); };
  const e = () => (getAccount(id));
  try { getAccount(id); } catch { getAccount(id); } finally { getAccount(id); }
  try { try { getAccount(id); } finally {} } catch {}
  try { [1].map(() => getAccount(id)); } catch {}
  new getAccount(id);
  getAccount`tpl`;
  getAccount!(id);
  getAccount<string>(id);
  const arr = [getAccount(id), { k: getAccount(id), getAccount }];
  if (await g2(id)) return getAccount(id) as any;
  const f: typeof getAccount = getAccount;
  label: for (;;) { break label; }
  return getAccount(id), getAccount(id);
}
",
    ),
    (
        "src/widgets/classes.ts",
        r"import * as auth from '../services/auth';
import { getAccount } from '../services/auth';

@Injectable()
export class WidgetService {
  @Decorated(getAccount)
  field = getAccount(1);
  constructor() {
    try { auth.getAccount(1); } catch {}
  }
  get account() { try { return getAccount(2); } finally {} }
  static { getAccount(3); }
  async load() {
    try {
      return auth.getAccount(4);
    } catch (e) {
      auth?.getAccount(5);
    }
  }
  getAccount() { return 1; }
}
const o = { async m() { try { getAccount(6); } catch {} }, n: function () { getAccount(7); } };
export default getAccount;
export { getAccount };
",
    ),
    (
        "src/widgets/view.tsx",
        r"import React from 'react';
import { Widget, getAccount } from '../services/auth';
import * as auth from '../services/auth';

export function View() {
  const x = import.meta.url;
  return (
    <div onClick={() => getAccount(1)}>
      <Widget getAccount={getAccount} />
      <auth.Widget>{getAccount(2)}</auth.Widget>
    </div>
  );
}
",
    ),
    (
        "src/legacy/requires.js",
        r"const { getAccount: fetch, other } = require('../services/auth');
const { getAccount = fallback } = require(`../services/auth`);
const { ...getAccount } = require('../services/auth');
const { 'getAccount': quoted } = require('../services/auth');
const svc = require('../services/auth'), x = 1;
let late;
late = require('../services/auth');

module.exports.run = async function () {
  fetch(1);
  await getAccount(2);
  quoted(3);
  svc.getAccount(4);
  late.getAccount(5);
  require('../services/auth').getAccount(6);
  require('../services/auth').getAccount;
  return svc?.getAccount(7);
};
",
    ),
    (
        "src/legacy/view.jsx",
        "const { getAccount } = require('../services/auth');\nexport const V = () => <p>{getAccount(1)}</p>;\n",
    ),
    (
        "src/legacy/esm.mjs",
        "import { getAccount } from '../services/auth.js';\nexport default async () => { await getAccount(1); getAccount(2); };\n",
    ),
    (
        "src/legacy/cjs.cjs",
        "const { getAccount } = require('../services/auth');\nif (!module.parent) return;\ngetAccount(1);\n",
    ),
    (
        "src/widgets/crlf.ts",
        "import { getAccount } from '../services/auth';\r\n\r\nexport function f() {\r\n  getAccount(1);\r\n  await getAccount(2);\r\n}\r\n",
    ),
    (
        "src/widgets/separators.ts",
        "import { getAccount } from '../services/auth';\u{2028}getAccount(1);\rgetAccount(2);\u{2029}getAccount(3);\n",
    ),
    (
        "src/widgets/bom.ts",
        "\u{feff}import { getAccount } from '@services/auth';\n// getAccount(0)\n/* getAccount(0) */ getAccount(1);\n",
    ),
    (
        "src/widgets/long.ts",
        "import { getAccount } from '../services/auth';\nconst veryLongLineThatGoesOnAndOnAndOnAndOnAndOnAndOnAndOnAndOnAndOnAndOnAndOnAndOnAndOnAndOnAndOnAndOn = getAccount('ééé🚀🚀🚀');\n",
    ),
    (
        "src/widgets/types.ts",
        "import type { getAccount } from '../services/auth';\nimport type * as authTypes from '../services/auth';\nlet f: typeof getAccount;\nexport type R = ReturnType<typeof getAccount>;\nexport const g = (x: Parameters<typeof authTypes.getAccount>) => x;\n",
    ),
    (
        "src/widgets/rare.ts",
        r"import { getAccount, meta, target, label, Widget } from '../services/auth';
import * as authSvc from '../services/auth';

getAccount(1);
const u = import.meta.url;
function F() { return new.target; }
label: for (;;) { break label; }
getAccount: for (;;) { continue getAccount; }
interface Rows { [getAccount: string]: number; getAccount(): void; meta: string }
enum E { getAccount = 1, target }
type Q = typeof authSvc.getAccount;
({ getAccount = 1 } = obj);
[getAccount] = list;
class P { #getAccount = 1; m() { return this.#getAccount; } static getAccount() {} }
authSvc.getAccount?.();
authSvc.getAccount!();
await using res = getAccount(2);
declare module 'x' { export function getAccount(): void; }
export { getAccount as default, Widget };
export = authSvc;
",
    ),
    (
        "src/widgets/rare.tsx",
        r"import { getAccount, Widget } from '../services/auth';
import * as authSvc from '../services/auth';
const a = <svg:rect getAccount={1} />;
const b = <authSvc.Widget.Inner />;
const c = <>{getAccount}</>;
const d = <Widget {...getAccount(1)} />;
",
    ),
    (
        "src/widgets/import-equals.ts",
        "import auth = require('../services/auth');\nimport { getAccount } from \"../services/auth\";\nauth.getAccount(1);\nexport = getAccount;\n",
    ),
];

#[test]
fn binding_refs_match_the_script_on_each_import_form() {
    let mut g = Golden::open("binding_refs_match_the_script_on_each_import_form");
    let mut cases = Vec::new();
    for (file, content) in IMPORTERS {
        for target in [
            "src/services/auth.ts",
            "src/services/index.ts",
            "src/services/other.ts",
        ] {
            for name in [
                "getAccount",
                "makeMw",
                "Widget",
                "other",
                "meta",
                "label",
                "target",
            ] {
                cases.push(bind_case(file, content, target, name));
            }
        }
    }
    // The batch is only a test if it reached the forms it was built for.
    let js = assert_batch(&mut g, "bindingRefs", &cases);
    g.done();
    let refs: usize = js
        .iter()
        .filter_map(|r| r["ok"]["refs"].as_array())
        .map(Vec::len)
        .sum();
    assert!(refs > 70, "only {refs} references found");
    for (k, v) in [
        ("awaited", json!(false)),
        ("awaited", json!(true)),
        ("inTry", json!(true)),
        ("call", json!(false)),
    ] {
        assert!(
            js.iter()
                .filter_map(|r| r["ok"]["refs"].as_array())
                .flatten()
                .any(|r| r[k] == v),
            "no reference with {k} = {v}"
        );
    }
    assert!(js.iter().any(|r| r["ok"]["reexports"] == json!(true)));
}

// ---------------------------------------------------------------------------
// Generated sources

/// A small deterministic generator, so a failing case can be replayed from its
/// seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
    fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }
}

/// A generator's seed: its fixed default, or mixed with
/// `TRIBUNAL_AST_SEED` to explore other inputs. A failure prints the source,
/// so a case found that way becomes a hand-written one.
fn seed(default: u64) -> u64 {
    std::env::var("TRIBUNAL_AST_SEED")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(default, |s| default ^ s.wrapping_mul(0x2545_F491_4F6C_DD1D))
}

const EXTS: &[&str] = &[".ts", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"];

#[derive(Clone, Copy)]
struct Lang {
    ts: bool,
    jsx: bool,
}

fn lang_of(ext: &str) -> Lang {
    Lang {
        ts: ext == ".ts" || ext == ".tsx",
        jsx: ext != ".ts",
    }
}

/// Glue between tokens: a space, sometimes a line break or a comment, which
/// moves the line a site lands on.
fn gap(rng: &mut Rng) -> &'static str {
    rng.pick(&[" ", " ", " ", " ", "\n  ", " /* c */ ", "\n// note\n"])
}

const SPECS: &[&str] = &[
    "../services/auth",
    "../services/auth",
    "@services/auth",
    "../services/auth.js",
    "../services",
    "./auth",
    "../services/other",
    "@lib",
];

fn import_stmt(rng: &mut Rng, l: Lang) -> String {
    let spec = *rng.pick(SPECS);
    let q = if rng.chance(20) { "\"" } else { "'" };
    let s = format!("{q}{spec}{q}");
    let mut forms = vec![
        format!("import {{ getAccount }} from {s};"),
        format!("import {{ getAccount as fetchAccount }} from {s};"),
        format!(
            "import {{{}getAccount,{}other }} from {s};",
            gap(rng),
            gap(rng)
        ),
        format!("import * as authSvc from {s};"),
        format!("import getAccount from {s};"),
        format!("import def, {{ getAccount }} from {s};"),
        format!("import def, * as authSvc from {s};"),
        format!("import {{ \"getAccount\" as quoted }} from {s};"),
        format!("export {{ getAccount }} from {s};"),
        format!("export {{ getAccount as fetchAccount }} from {s};"),
        format!("export * from {s};"),
        format!("export * as authSvc from {s};"),
        format!("const {{ getAccount }} = require({s});"),
        format!(
            "const {{{}getAccount: fetchAccount,{}other }} = require({s});",
            gap(rng),
            gap(rng)
        ),
        format!("const {{ getAccount = noop }} = require({s});"),
        format!("let {{ ...getAccount }} = require({s});"),
        format!("const {{ inner: {{ getAccount }} }} = require({s});"),
        format!("const svc = require({s});"),
        format!("const svc = require(`{spec}`);"),
        format!("var svc = (require({s}));"),
        format!("const a = 1, svc = require({s});"),
        format!("import {s};"),
    ];
    if l.ts {
        forms.extend([
            format!("import type {{ getAccount }} from {s};"),
            format!("import {{ type getAccount }} from {s};"),
            format!("import svc = require({s});"),
            format!("export type {{ getAccount }} from {s};"),
        ]);
    }
    rng.pick(&forms).clone()
}

#[derive(Clone, Copy)]
struct Ctx {
    l: Lang,
    /// Inside an async function: `await` is allowed.
    can_await: bool,
    /// Inside a function body (not a static block): `return` is allowed.
    can_return: bool,
    /// A module (ESM syntax or TS): `import.meta` is allowed.
    module: bool,
}

/// A reference to the bound name in one of the shapes the script tells apart.
fn reference(rng: &mut Rng, cx: Ctx) -> String {
    let l = cx.l;
    let mut forms: Vec<String> = vec![
        "getAccount(id)".into(),
        "getAccount(id)".into(),
        "fetchAccount(id)".into(),
        "authSvc.getAccount(id)".into(),
        "svc.getAccount(id)".into(),
        "quoted(id)".into(),
        "require('../services/auth').getAccount(id)".into(),
        "getAccount".into(),
        "authSvc.getAccount".into(),
        "svc . getAccount (id)".into(),
        "getAccount?.(id)".into(),
        "authSvc?.getAccount(id)".into(),
        "svc?.getAccount?.(id)".into(),
        "authSvc['getAccount'](id)".into(),
        "(getAccount)(id)".into(),
        "getAccount(getAccount(id))".into(),
        "getAccount(id)(x)".into(),
        "x.getAccount(id)".into(),
        "this.getAccount(id)".into(),
        "getAccount`tpl`".into(),
        "new getAccount(id)".into(),
        "import('../services/auth')".into(),
        "import(getAccount(id))".into(),
        format!("getAccount({}id,{}x)", gap(rng), gap(rng)),
    ];
    if cx.module {
        forms.push("import.meta".into());
    }
    if l.ts {
        forms.extend([
            "getAccount!(id)".into(),
            "getAccount<string>(id)".into(),
            "(getAccount(id) as any)".into(),
            "getAccount(id)!".into(),
            "(getAccount(id) satisfies unknown)".into(),
        ]);
        if !l.jsx {
            forms.push("(<any>getAccount(id))".into());
        }
    }
    if l.jsx {
        forms.extend([
            "(<getAccount />)".into(),
            "(<authSvc.getAccount x={1} />)".into(),
            "(<div onClick={() => getAccount(id)}>{getAccount(id)}</div>)".into(),
            "(<Widget getAccount={getAccount} />)".into(),
            "(<authSvc.getAccount></authSvc.getAccount>)".into(),
        ]);
    }
    rng.pick(&forms).clone()
}

/// A statement around a reference: awaited, returned, chained, handed over,
/// or dropped.
fn statement(rng: &mut Rng, cx: Ctx, depth: usize) -> String {
    let e = reference(rng, cx);
    let g = gap(rng);
    let mut forms: Vec<String> = vec![
        format!("{e};"),
        format!("const v ={g}{e};"),
        format!("{e}.then(done);"),
        format!("{e}{g}.catch(done);"),
        format!("{e}.finally(done);"),
        format!("{e}?.then(done);"),
        format!("wrap({e});"),
        format!("({e});"),
        format!("void {e};"),
        format!("v = {e};"),
        format!("[{e}];"),
        format!("({{ k: {e} }});"),
        "({ getAccount });".to_owned(),
        format!("x ? {e} : y;"),
        format!("{e}, 1;"),
        format!("`${{{e}}}`;"),
        format!("throw {e};"),
        format!("if ({e}) {{}}"),
        format!("for (const a of {e}) {{}}"),
        format!("const p = async () => {e};"),
        format!("const p = () =>{g}({e});"),
        format!("const p = () => {{ {e}; }};"),
        format!("module.exports = {{ getAccount, run: {e} }};"),
        format!("exports.run = (id) => {e};"),
    ];
    if cx.can_await {
        forms.push(format!("await{g}{e};"));
        forms.push(format!("await Promise.all([{e}]);"));
    }
    if cx.can_return {
        forms.push(format!("return {e};"));
        forms.push(format!("return{g}{e};"));
    }
    if cx.l.ts {
        forms.push(format!("let w: any ={g}{e};"));
        forms.push("let t: typeof getAccount;".into());
        forms.push("type T = ReturnType<typeof authSvc.getAccount>;".into());
    }
    let s = rng.pick(&forms).clone();
    if depth >= 3 || rng.chance(40) {
        return s;
    }
    let sync = Ctx {
        can_await: false,
        ..cx
    };
    let async_fn = Ctx {
        can_await: true,
        can_return: true,
        ..cx
    };
    let no_return = Ctx {
        can_await: false,
        can_return: false,
        ..cx
    };
    let wrap = |rng: &mut Rng, k: Ctx| statement(rng, k, depth + 1);
    let body_ctx = Ctx {
        can_return: true,
        ..sync
    };
    match rng.below(12) {
        0 => format!("try {{\n{}\n}} catch (e) {{\n{}\n}}", wrap(rng, cx), wrap(rng, cx)),
        1 => format!("try {{ {} }} catch {{}} finally {{ {} }}", wrap(rng, cx), wrap(rng, cx)),
        2 => format!(
            "try {{\n  try {{ {} }} finally {{}}\n}} catch {{ {} }}",
            wrap(rng, cx),
            wrap(rng, cx)
        ),
        3 => format!(
            "async function inner() {{\n{}\n{}\n}}",
            wrap(rng, async_fn),
            wrap(rng, async_fn)
        ),
        4 => format!("const inner = async () => {{\n{}\n}};", wrap(rng, async_fn)),
        5 => format!("[1].forEach(function () {{ {} }});", wrap(rng, body_ctx)),
        6 => format!("if (ok) {{\n{}\n}} else {{ {} }}", wrap(rng, cx), wrap(rng, cx)),
        7 => format!(
            "switch (k) {{\ncase getAccount: {}\ndefault: {}\n}}",
            wrap(rng, cx),
            wrap(rng, cx)
        ),
        8 => format!("for (;;) {{ {} break; }}", wrap(rng, cx)),
        9 => format!(
            "class K {{\n  async m() {{ {} }}\n  get g() {{ {} return 1; }}\n  constructor() {{ try {{ {} }} catch {{}} }}\n  static {{ {} }}\n  f = () => {{ {} }};\n}}",
            wrap(rng, async_fn),
            wrap(rng, body_ctx),
            wrap(rng, body_ctx),
            wrap(rng, no_return),
            wrap(rng, body_ctx),
        ),
        10 => format!(
            "const o = {{\n  async m() {{ {} }},\n  get g() {{ {} return 1; }},\n  n: function () {{ {} }},\n}};",
            wrap(rng, async_fn),
            wrap(rng, body_ctx),
            wrap(rng, body_ctx),
        ),
        _ => format!("{{ {} }}", wrap(rng, cx)),
    }
}

fn gen_importer(rng: &mut Rng) -> (String, String) {
    let ext = *rng.pick(EXTS);
    let l = lang_of(ext);
    let mut src = String::new();
    if rng.chance(10) {
        src.push('\u{feff}');
    }
    let mut imports = String::new();
    for _ in 0..=rng.below(3) {
        imports.push_str(&import_stmt(rng, l));
        imports.push('\n');
    }
    src.push_str(&imports);
    let module =
        l.ts || ext == ".mjs" || imports.contains("import ") || imports.contains("export ");
    let cx = Ctx {
        l,
        can_await: true,
        can_return: true,
        module,
    };
    let body: Vec<String> = (0..=rng.below(4)).map(|_| statement(rng, cx, 0)).collect();
    let body = body.join("\n");
    match rng.below(6) {
        0 => src.push_str(&format!(
            "\nexport async function handle(id) {{\n{body}\n}}\n"
        )),
        1 => src.push_str(&format!(
            "\nexport const handle = async (id) => {{\n{body}\n}};\n"
        )),
        2 => src.push_str(&format!(
            "\nexports.handle = async function (id) {{\n{body}\n}};\n"
        )),
        3 => src.push_str(&format!(
            "\nexport\nasync function handle(id) {{\n{body}\n}}\n"
        )),
        4 => src.push_str(&format!(
            "\nasync function* handle(id) {{\n{body}\n}}\nmodule.exports = {{ handle }};\n"
        )),
        _ => {
            let top = Ctx {
                can_await: module,
                can_return: false,
                ..cx
            };
            let body: Vec<String> = (0..=rng.below(3)).map(|_| statement(rng, top, 0)).collect();
            src.push_str(&body.join("\n"));
            src.push_str("\nexport default getAccount;\n");
        }
    }
    let mut src = if rng.chance(10) {
        src.replace('\n', "\r\n")
    } else {
        src
    };
    if rng.chance(5) {
        src = src.replace('\n', "\u{2028}");
    }
    (format!("src/widgets/w{}{ext}", rng.below(3)), src)
}

#[test]
fn binding_refs_match_the_script_on_generated_importers() {
    let mut g = Golden::open("binding_refs_match_the_script_on_generated_importers");
    let mut rng = Rng::new(seed(0xB1D));
    let mut cases = Vec::new();
    for _ in 0..1500 {
        let (file, src) = gen_importer(&mut rng);
        let target = if rng.chance(80) {
            "src/services/auth.ts"
        } else {
            "src/services/index.ts"
        };
        let name = if rng.chance(90) { "getAccount" } else { "meta" };
        cases.push(bind_case(&file, &src, target, name));
    }
    let js = assert_batch(&mut g, "generated importers", &cases);
    g.done();
    assert_valid("generated importers", &cases, &js);
    let refs = all_refs(&js);
    let count = |k: &str, v: Value| refs.iter().filter(|r| r[k] == v).count();
    for (k, v, min) in [
        ("call", json!(true), 500),
        ("call", json!(false), 200),
        ("awaited", json!(true), 200),
        ("awaited", json!(false), 200),
        ("inTry", json!(true), 100),
        ("inTry", json!(false), 300),
    ] {
        let n = count(k, v.clone());
        assert!(n >= min, "only {n} references with {k} = {v}");
    }
    let nulls = js.iter().filter(|r| r["ok"].is_null()).count();
    assert!(
        nulls > 100 && nulls < 1200,
        "{nulls} importers bind nothing"
    );
    assert!(
        js.iter()
            .filter(|r| r["ok"]["reexports"] == json!(true))
            .count()
            > 50
    );
}

// ---------------------------------------------------------------------------
// The whole script on git fixture repos

// ---------------------------------------------------------------------------
// Failure paths, with the parser loaded

// ---------------------------------------------------------------------------
// Declared differences, each with its witness

// ---------------------------------------------------------------------------
// Forms where TypeScript's tree and oxc's differ in shape

/// Importers whose syntax TypeScript and oxc shape differently: heritage
/// clauses (an expression to TypeScript, a type name to oxc), optional
/// `require`, a class constructor's key, and more.
const SHAPED: &[(&str, &str)] = &[
    (
        "src/w/heritage.ts",
        r"import * as ns from '../services/b';
import { Foo, Inner } from '../services/b';
class X implements ns.Foo {}
class Y extends Base implements ns.Foo, ns.Foo.Inner, Other<ns.Foo> {}
interface I extends ns.Foo {}
interface J extends ns.Foo.Inner, Foo {}
class Z implements y.Foo, y.Inner.Foo {}
interface K extends y.Foo {}
class W extends ns.Foo<string> implements ns.Foo<number> {}
import Q = ns.Foo;
type T = ns.Foo;
let v: typeof ns.Foo;
class V implements Foo.Inner {}
const e = class implements ns.Foo {};
",
    ),
    (
        "src/w/optional-require.js",
        "const svc = require?.('../services/b');\nsvc.Foo();\nconst { Foo } = require?.('../services/b');\nFoo();\nconst m = (require)('../services/b');\nm.Foo();\n",
    ),
    (
        "src/w/ctor.ts",
        "import { constructor, Foo } from '../services/b';\nclass X { constructor() { Foo(); } }\nclass Y { 'constructor'() {} }\nconst o = { constructor() {} };\nclass Z { static constructor() { Foo(); } }\n",
    ),
    (
        "src/w/calls.ts",
        r"import { Foo } from '../services/b';
export default Foo();
enum E { A = Foo() }
for (const x of Foo()) {}
switch (Foo()) { case Foo(): break; }
if (Foo()) {}
Foo() && x;
x[Foo()];
({ [Foo()]: 1 });
Foo()();
Foo().x;
Foo()[0];
throw Foo();
function* g() { yield Foo(); yield* Foo(); }
function h(a = Foo()) {}
const { a = Foo() } = o;
`${Foo()}`;
label: Foo();
Foo() satisfies X;
<X>Foo();
class C { x = Foo(); static y = Foo(); accessor z = Foo(); }
try { function g2() { Foo(); } } catch {}
try { class A { static { Foo(); } } } catch {}
try { const o2 = { get x() { return Foo(); }, set x(v) { Foo(); } }; } catch {}
try { class A2 { x = Foo(); } } catch {}
try { @dec(Foo()) class A3 {} } catch {}
try { (function () { Foo(); })(); } catch {}
try { lbl: { Foo(); } } catch {}
const z = Foo?.()?.then(f);
await (Foo());
const w = <T,>() => Foo();
",
    ),
    (
        "src/w/calls.tsx",
        "import { Foo } from '../services/b';\nconst w = <T,>() => Foo();\nconst j = <Foo.Bar x={Foo()} />;\nconst k = <a:Foo />;\n",
    ),
    (
        "src/w/tla.js",
        "const { Foo } = require('../services/b');\nawait Foo(1);\nFoo(2);\n",
    ),
    (
        "src/w/names.ts",
        r"import { Foo } from '../services/b';
import * as ns from '../services/b';
export { Foo as 'Foo' };
type M = { [Foo in keyof X]: Foo };
type N = X extends infer Foo ? Foo : never;
type L = [Foo: string];
function p(x): asserts Foo is string {}
@ns.Foo() class D { @Foo m(@Foo() p) {} }
declare global { function Foo(): void; }
namespace Foo.Inner { }
type I2 = import('../services/b').Foo;
let s: `a${Foo}`;
",
    ),
];

#[test]
fn binding_refs_match_the_script_on_differently_shaped_forms() {
    let mut g = Golden::open("binding_refs_match_the_script_on_differently_shaped_forms");
    let mut cases = Vec::new();
    for (file, content) in SHAPED {
        for name in ["Foo", "Inner", "constructor", "Bar"] {
            cases.push(bind_case(file, content, "src/services/b.ts", name));
        }
    }
    let js = assert_batch(&mut g, "bindingRefs (shaped)", &cases);
    g.done();
    assert!(all_refs(&js).len() > 40);
}

/// Grammar ambiguities each parser resolves on its own: generic calls,
/// arrows in a conditional, ASI around contextual keywords.
const AMBIGUOUS: &[(&str, &str)] = &[
    ("a.ts", "const r = a ? (b) : (c) => Foo(c);"),
    ("a.ts", "const r = a ? (b) : c => Foo(c);"),
    ("a.ts", "const r = a ? (b): T => Foo(b) : d;"),
    ("a.ts", "const r = a ? (b) : (c): T => Foo(c);"),
    ("a.ts", "const r = a ? b ? (c) : (d) => Foo(d) : e;"),
    ("a.ts", "const r = Foo < T > (x);"),
    ("a.ts", "const r = Foo < a, b > (c);"),
    ("a.ts", "const r = Foo < T >\n(x);"),
    ("a.ts", "const r = (Foo < 1) > (2);"),
    ("a.ts", "const r = Foo < a > b;"),
    ("a.ts", "const r = Foo<T>;\nFoo<T>\n(x);"),
    ("a.ts", "const r = new Foo<T>;"),
    ("a.ts", "const r = async (x) => Foo(x);\nconst s = async(Foo(1));"),
    ("a.ts", "const r = <T>(x: T) => Foo(x);"),
    ("a.ts", "let type = 1; type\nFoo = 1;\nFoo();"),
    ("a.ts", "declare\nconst x = Foo();"),
    ("a.ts", "abstract\nclass X { m() { return Foo(); } }"),
    ("a.ts", "namespace\nFoo\n{}"),
    ("a.ts", "x\n++Foo;"),
    ("a.ts", "const o = { get: Foo(), set() { Foo(); }, async, await: Foo(), static: 1 };"),
    ("a.ts", "class A { static async *[Foo()]() {} get = Foo(); set; static = 1; async\nm() { return Foo(); } }"),
    ("a.ts", "function f() {} /Foo/.test(x); Foo();"),
    ("a.ts", "const r = a as any as typeof Foo;\nfor (const x of Foo() as any) {}"),
    ("a.ts", "const r = Foo!\n(x);"),
    ("a.ts", "let x = y < Foo > (1);"),
    ("a.ts", "f(a < b, c > (Foo()));"),
    ("a.ts", "f(a < b, c >= (Foo()));"),
    ("a.ts", "const r = a?.b < c > (Foo());"),
    ("a.ts", "const r = Foo?.<T>(x);"),
    ("a.ts", "label: function g() { return Foo(); }"),
    ("a.ts", "if (a) function g() { Foo(); }"),
    ("a.ts", "const r = a < b > c ? Foo() : 1;"),
    ("a.ts", "type A = typeof Foo<string>;\nconst b = Foo<string>;"),
    ("a.ts", "enum E { A = Foo(), B = A << 1 }"),
    ("a.tsx", "const r = <T,>(x: T) => Foo(x);\nconst s = <T extends {}>(x: T) => Foo(x);"),
    ("a.tsx", "const r = <div>{/* Foo */}{Foo()}</div>;\nconst f = <>{Foo}</>;"),
    ("a.tsx", "const r = a ? <A /> : (b) => Foo(b);"),
    ("a.js", "var yield = 1, let = 2; Foo(yield, let);"),
    ("a.js", "const r = a ? (b) : (c) => Foo(c);"),
    ("a.js", "const r = Foo < T > (x);"),
    ("a.js", "label: { Foo(); }\nlet\n[x] = Foo();"),
    ("a.js", "async function f() { for await (const x of Foo()) {} }"),
    ("a.mjs", "const x = await Foo();\nexport { x };"),
    ("a.cjs", "'use strict';\nFoo();\nreturn Foo();"),
    ("a.d.ts", "declare function g(): typeof Foo;\nexport function h() { return Foo(); }\ndeclare const k: ReturnType<typeof Foo>;"),
    ("a.d.ts", "export declare namespace N { const x: typeof Foo; }\nexport = Foo;"),
    ("a.ts", "import data from './d.json' with { type: 'json' };\nFoo(data);"),
    ("a.ts", "import data from './d.json' assert { type: 'json' };\nFoo(data);"),
    ("a.ts", "import defer * as lazy from '../services/b';\nlazy.Foo();"),
    ("a.ts", "module M { Foo(); }"),
    ("a.ts", "class A { declare x: typeof Foo; override m(): void { Foo(); } }"),
    ("a.ts", "let x!: number; const y = <const>[Foo()];"),
    ("a.ts", "function f<const T, in out U>(this: Window, a?: T): asserts a is T { Foo(); }"),
    ("a.ts", "type U = unique symbol; abstract class B { abstract m(): void; protected constructor(private readonly f = Foo()) { super(); } }"),
];

#[test]
fn binding_refs_match_the_script_on_grammar_ambiguities() {
    let mut g = Golden::open("binding_refs_match_the_script_on_grammar_ambiguities");
    let cases: Vec<Value> = AMBIGUOUS
        .iter()
        .map(|(ext, body)| {
            let file = format!("src/w/{ext}");
            let import = if ext.ends_with(".js") || ext.ends_with(".cjs") {
                "const { Foo } = require('../services/b');\n"
            } else {
                "import { Foo } from '../services/b';\n"
            };
            bind_case(
                &file,
                &format!("{import}{body}\n"),
                "src/services/b.ts",
                "Foo",
            )
        })
        .collect();
    let js = assert_batch(&mut g, "bindingRefs (ambiguities)", &cases);
    g.done();
    assert!(all_refs(&js).len() > 40);
}

/// A long file whose brackets are shallow but whose regular expressions and
/// JSX text hold quotes and brackets: the nesting guard must not read those
/// as unclosed brackets, or the port drops a file TypeScript parses.
#[test]
fn shallow_files_with_quotes_in_regexes_and_text_are_parsed() {
    let mut g = Golden::open("shallow_files_with_quotes_in_regexes_and_text_are_parsed");
    let lines = |l: &str| l.repeat(1100);
    let bodies = [
        ("src/w/quotes.ts", lines("s = s.replace(/'/g, '');\n")),
        ("src/w/dquotes.ts", lines("if (/[\"']/.test(s)) { n++; }\n")),
        ("src/w/parens.ts", lines("s = s.replace(/\\(/g, '');\n")),
        ("src/w/class.ts", lines("s = s.replace(/[([{]/g, '');\n")),
        (
            "src/w/urls.ts",
            lines("u = u.replace(/^https?:\\/\\//, '');\n"),
        ),
        (
            "src/w/text.tsx",
            format!(
                "const V = () => (\n  <div>\n{}  </div>\n);\n",
                lines("    <p>(you can't)</p>\n")
            ),
        ),
    ];
    let cases: Vec<Value> = bodies
        .iter()
        .map(|(file, body)| {
            bind_case(
                file,
                &format!("import {{ Foo }} from '../services/b';\n{body}Foo();\n"),
                "src/services/b.ts",
                "Foo",
            )
        })
        .collect();
    let js = assert_batch(&mut g, "bindingRefs (shallow, quoted)", &cases);
    g.done();
    assert_valid("bindingRefs (shallow, quoted)", &cases, &js);
    assert!(js
        .iter()
        .all(|r| r["ok"]["refs"].as_array().is_some_and(|a| a.len() == 1)));
}

// ---------------------------------------------------------------------------
// A real repository as the corpus

// ---------------------------------------------------------------------------
// Code oxc cannot parse cleanly: the reviewed repo's `typescript` answers
