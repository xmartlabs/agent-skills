mod common;
use common::*;

// Differential tests for the evidence group: TSC-ORACLE, REF-EVIDENCE-CHECK,
// LINE-CORRECTION, FETCH-PR-CONTEXT and PRIOR-REVIEWS against their regions.
//
// The oracle can only pass JSON, so two exports are small wrappers written
// in the export list itself (no commas, which the oracle splits on):
// `adjudicateFindingSet` turns its third argument into the `Set` the region
// expects, and `applyLineCorrectionState` returns the mutated candidate next
// to the boolean, so the mutation is compared and not only the return value.
//
// Where the JavaScript throws, the Rust returns `Err` and only the fact of
// the error is compared: V8's message text is not part of the contract.
//
// The JavaScript's side is read from `tests/goldens/oracle/diff_evidence.json`
// (see `common`): the workflow is being retired, so a run starts only the
// port. The file keeps each call's results under a SHA-256 of its inputs and a
// SHA-256 of every region's text, so a region edited without regenerating
// fails here; with the workflow gone the golden is final. Regenerate:
// `TRIBUNAL_REGEN_GOLDENS=1 cargo test -p tribunal-core --test diff_evidence`.

use std::collections::HashSet;

use proptest::prelude::*;
use serde_json::{json, Map, Value};

use tribunal_core::evidence::prior_reviews;

fn pick<T: Clone + std::fmt::Debug + 'static>(v: Vec<T>) -> impl Strategy<Value = T> + Clone {
    prop::sample::select(v)
}

/// An object from optional fields, in the given order.
fn object(fields: Vec<(&str, Option<Value>)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .filter_map(|(k, v)| v.map(|v| (k.to_owned(), v)))
            .collect::<Map<String, Value>>(),
    )
}

// ---------------------------------------------------------------- TSC-ORACLE

// --------------------------------------------------------- REF-EVIDENCE-CHECK

// ------------------------------------------------------------ LINE-CORRECTION

// ----------------------------------------------------------- FETCH-PR-CONTEXT

// -------------------------------------------------------------- PRIOR-REVIEWS

const PRIOR_EXPORTS: &[&str] = &["openChangeRequests", "ownStandingReview", "postGate"];

fn raw_review() -> impl Strategy<Value = Value> {
    let author = pick(vec![
        Some(json!("alice")),
        Some(json!("Alice")),
        Some(json!(" alice ")),
        Some(json!("bob")),
        Some(json!("coderabbitai")),
        Some(json!("CodeRabbitAI")),
        Some(json!("x[bot]")),
        Some(json!("x[BOT] ")),
        Some(json!("renovate ")),
        Some(json!("ſomeone")),
        Some(json!("\u{212A}elvin")),
        Some(json!("kelvin")),
        Some(json!("ΟΔΟΣ")),
        Some(json!("οδος")),
        Some(json!("")),
        Some(json!("  ")),
        Some(json!(5)),
        Some(Value::Null),
        Some(json!(["alice"])),
        Some(json!(true)),
        None,
    ]);
    let state = pick(vec![
        Some(json!("CHANGES_REQUESTED")),
        Some(json!("changes_requested")),
        Some(json!("changes_requeſted")),
        Some(json!("APPROVED")),
        Some(json!("COMMENTED")),
        Some(json!("DISMISSED")),
        Some(json!("dismiſſed")),
        Some(json!("")),
        Some(Value::Null),
        None,
    ]);
    let at = pick(vec![
        Some(json!("2026-07-21T10:00:00Z")),
        Some(json!("2026-07-22T10:00:00Z")),
        Some(json!(" 2026-07-22T10:00:00Z")),
        Some(json!("")),
        Some(json!("\u{FF5E}")),
        Some(json!("\u{1F600}")),
        Some(json!(5)),
        Some(json!(10)),
        Some(Value::Null),
        None,
    ]);
    let summary = pick(vec![
        Some(json!("x")),
        Some(json!(" y ")),
        Some(Value::Null),
        Some(json!(5)),
        None,
    ]);
    prop_oneof![
        9 => (author, state, at, summary).prop_map(|(a, s, t, m)| object(vec![("author", a), ("state", s), ("at", t), ("summary", m)])),
        1 => pick(vec![Value::Null, json!("str"), json!(5), json!([])]),
    ]
}

fn viewer() -> impl Strategy<Value = Option<Value>> {
    pick(vec![
        Some(json!("alice")),
        Some(json!("ALICE")),
        Some(json!(" Alice ")),
        Some(json!("")),
        Some(Value::Null),
        None,
        Some(json!(5)),
        Some(json!("kelvin")),
        Some(json!("ΟΔΟΣ")),
        Some(json!("bob")),
        Some(json!("ſomeone")),
    ])
}

#[test]
fn prior_reviews_matches_js() {
    // The dense lists put one author's reviews on timestamps where UTF-16 order
    // and code-point order disagree, and on ties.
    let dense = (
        pick(vec!["alice", "Alice", " alice "]),
        pick(vec!["CHANGES_REQUESTED", "APPROVED", "COMMENTED"]),
        pick(vec!["\u{FF5E}", "\u{1F600}", "2026-07-21T10:00:00Z"]),
        pick(vec!["first", "second"]),
    )
        .prop_map(|(a, s, t, m)| json!({"author": a, "state": s, "at": t, "summary": m}));
    let raw = prop_oneof![
        6 => prop::collection::vec(raw_review(), 0..6).prop_map(Value::Array),
        3 => prop::collection::vec(dense, 1..5).prop_map(Value::Array),
        1 => pick(vec![Value::Null, json!({}), json!("x")]),
    ];
    let cases = sample((raw, viewer(), any::<bool>()));

    let calls: Vec<Value> = cases
        .iter()
        .map(|(r, _, _)| json!({"fn": "openChangeRequests", "args": [r]}))
        .collect();
    let opens: Vec<Vec<prior_reviews::Review>> = cases
        .iter()
        .map(|(r, _, _)| prior_reviews::open_change_requests(r))
        .collect();
    let rust: Vec<Value> = opens
        .iter()
        .map(|o| Value::Array(o.iter().map(|r| r.to_value()).collect()))
        .collect();
    let js = oracle("PRIOR-REVIEWS", PRIOR_EXPORTS, &[], &calls);
    assert_same("openChangeRequests", &calls, &rust, &js);
    assert!(opens.iter().filter(|o| !o.is_empty()).count() > 100);

    let calls: Vec<Value> = cases
        .iter()
        .map(|(r, v, _)| json!({"fn": "ownStandingReview", "args": [r, v]}))
        .collect();
    let rust: Vec<Value> = cases
        .iter()
        .map(|(r, v, _)| {
            json!(prior_reviews::own_standing_review(r, v.as_ref()).map(|r| r.to_value()))
        })
        .collect();
    let js = oracle("PRIOR-REVIEWS", PRIOR_EXPORTS, &[], &calls);
    assert_same("ownStandingReview", &calls, &rust, &js);

    // postGate gets openChangeRequests' output, as in the workflow, and in a
    // third of the cases no raw list at all.
    let calls: Vec<Value> = cases
        .iter()
        .zip(&rust_open_values(&opens))
        .map(|((r, v, with_all), open)| {
            let mut args = vec![open.clone(), v.clone().unwrap_or(Value::Null)];
            if *with_all {
                args.push(r.clone());
            }
            json!({"fn": "postGate", "args": args})
        })
        .collect();
    let rust: Vec<Value> = cases
        .iter()
        .zip(&opens)
        .map(|((r, v, with_all), open)| {
            prior_reviews::post_gate(Some(open), v.as_ref(), with_all.then_some(r)).to_value()
        })
        .collect();
    let js = oracle("PRIOR-REVIEWS", PRIOR_EXPORTS, &[], &calls);
    assert_same("postGate", &calls, &rust, &js);
    let statuses: HashSet<String> = rust.iter().map(|g| g["status"].to_string()).collect();
    assert_eq!(
        statuses.len(),
        4,
        "every gate status must be generated: {statuses:?}"
    );
}

fn rust_open_values(opens: &[Vec<prior_reviews::Review>]) -> Vec<Value> {
    opens
        .iter()
        .map(|o| Value::Array(o.iter().map(|r| r.to_value()).collect()))
        .collect()
}

// --------------------------------------------------------- adversarial cases
//
// Hand-written inputs aimed at points the generators above do not reach or
// reach without discriminating: every Object.prototype member against a
// coverage set that names it, property keys built from non-string files,
// whitespace and line terminators outside the generated sets, and value
// coercions in the line, context and review paths.

#[test]
fn adversarial_prior_reviews_cases() {
    let rv =
        |a: Value, s: &str, t: Value| json!({"author": a, "state": s, "at": t, "summary": "s"});
    let lists = vec![
        json!([
            rv(json!("x[bot]\u{0085}"), "CHANGES_REQUESTED", json!("t1")),
            rv(
                json!("github-act\u{0131}ons"),
                "CHANGES_REQUESTED",
                json!("t1")
            ),
            rv(json!("GITHUB-ACTIONS"), "CHANGES_REQUESTED", json!("t1")),
            rv(json!("dependabot[bot]"), "CHANGES_REQUESTED", json!("t1")),
            rv(json!("[bot]"), "CHANGES_REQUESTED", json!("t1")),
            rv(json!("renovate\u{FEFF}"), "CHANGES_REQUESTED", json!("t1")),
            rv(json!("renovate\u{180E}"), "CHANGES_REQUESTED", json!("t1")),
        ]),
        json!([
            rv(
                json!("alice"),
                "CHANGES_REQUESTED",
                json!("2026-07-21\u{FEFF}")
            ),
            rv(json!("ALICE"), "APPROVED", json!("\u{180E}2026")),
            rv(json!("\u{0130}van"), "CHANGES_REQUESTED", json!("a")),
            rv(json!("i\u{0307}van"), "COMMENTED", json!("b")),
            rv(json!("ΑΣ"), "CHANGES_REQUESTED", json!("a")),
            rv(json!("ας"), "COMMENTED", json!("b")),
            rv(json!(["al", "ice"]), "CHANGES_REQUESTED", json!(["2026"])),
            rv(json!("al,ice"), "APPROVED", json!(2027)),
        ]),
        json!([
            rv(json!("bob"), "changes_requested", json!("b")),
            rv(json!("bob"), "commented", json!("a")),
            rv(json!("bob"), "Dismissed", json!("z")),
            rv(json!("bob"), "APPROVED", json!(1e21)),
            rv(json!("bob"), "\u{0131}", json!("c")),
        ]),
    ];
    let viewers = [
        json!("\u{0130}van"),
        json!("i\u{0307}van"),
        json!("ας"),
        json!("ΑΣ"),
        json!("al,ice"),
        json!(["al", "ice"]),
        json!("bob\u{FEFF}"),
        json!("renovate"),
    ];
    let mut calls = Vec::new();
    let mut rust = Vec::new();
    for l in &lists {
        calls.push(json!({"fn": "openChangeRequests", "args": [l]}));
        rust.push(Value::Array(
            prior_reviews::open_change_requests(l)
                .iter()
                .map(|r| r.to_value())
                .collect(),
        ));
        for v in &viewers {
            calls.push(json!({"fn": "ownStandingReview", "args": [l, v]}));
            rust.push(json!(
                prior_reviews::own_standing_review(l, Some(v)).map(|r| r.to_value())
            ));
            let open = prior_reviews::open_change_requests(l);
            let open_v = Value::Array(open.iter().map(|r| r.to_value()).collect());
            calls.push(json!({"fn": "postGate", "args": [open_v, v, l]}));
            rust.push(prior_reviews::post_gate(Some(&open), Some(v), Some(l)).to_value());
        }
    }
    let js = oracle("PRIOR-REVIEWS", PRIOR_EXPORTS, &[], &calls);
    assert_same("prior reviews (adversarial)", &calls, &rust, &js);
}
