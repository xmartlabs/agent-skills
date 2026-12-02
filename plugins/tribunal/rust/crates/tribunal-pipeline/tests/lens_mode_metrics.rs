//! The metrics row records the lens mode that ran and who chose it, and a
//! run with no lenses (panel-only) records neither.
use serde_json::json;
use tribunal_pipeline::metrics::{metrics_row, MetricsScope};

#[test]
fn the_row_records_the_lens_mode_and_its_source() {
    let s = MetricsScope {
        lens_mode: json!("plain"),
        lens_mode_source: json!("auto"),
        ..MetricsScope::default()
    };
    let row = metrics_row(&s).unwrap();
    assert_eq!(row["lensMode"], json!("plain"));
    assert_eq!(row["lensModeSource"], json!("auto"));

    let row = metrics_row(&MetricsScope::default()).unwrap();
    assert!(row.get("lensMode").is_none() && row.get("lensModeSource").is_none());
}

const UNIT_FIELDS: [&str; 6] = [
    "unitCount",
    "unitsDispatched",
    "unitsNotReached",
    "unitSamples",
    "uncoveredFiles",
    "anchorsAtPinDate",
];

#[test]
fn a_units_row_records_its_units_and_the_anchor_date() {
    let s = MetricsScope {
        lens_mode: json!("units"),
        lens_mode_source: json!("flag"),
        units: json!({
            "unitCount": 27,
            "unitsDispatched": 25,
            "unitsNotReached": 2,
            "unitSamples": 2,
            "uncoveredFiles": ["tests/built.spec.ts"],
            "anchorsAtPinDate": true,
        }),
        ..MetricsScope::default()
    };
    let row = metrics_row(&s).unwrap();
    assert_eq!(row["lensMode"], json!("units"));
    assert_eq!(row["unitCount"], json!(27));
    assert_eq!(row["unitsDispatched"], json!(25));
    assert_eq!(row["unitsNotReached"], json!(2));
    assert_eq!(row["unitSamples"], json!(2));
    assert_eq!(row["uncoveredFiles"], json!(["tests/built.spec.ts"]));
    assert_eq!(row["anchorsAtPinDate"], json!(true));
}

#[test]
fn rows_of_the_other_modes_and_panel_only_rows_carry_no_unit_field() {
    for mode in ["plain", "methodology"] {
        let s = MetricsScope {
            lens_mode: json!(mode),
            lens_mode_source: json!("flag"),
            ..MetricsScope::default()
        };
        let row = metrics_row(&s).unwrap();
        for f in UNIT_FIELDS {
            assert!(row.get(f).is_none(), "{mode} row has {f}");
        }
    }
    let panel_only = metrics_row(&MetricsScope::default()).unwrap();
    for f in UNIT_FIELDS {
        assert!(panel_only.get(f).is_none(), "panel-only row has {f}");
    }
}

#[test]
fn a_unit_finding_keeps_its_unit_in_the_row_and_other_findings_have_none() {
    let unit = json!({"file": "tests/widgets.spec.ts", "name": "Widgets > creates a widget"});
    let from_unit = json!({"survived": true, "panelRan": false, "finding": {
        "title": "b: passes early", "file": "pages/WidgetsPage.ts", "line": 9,
        "severity": "important", "lens": "unit", "unit": unit}});
    let lens = json!({"survived": true, "panelRan": false, "finding": {
        "title": "c", "file": "src/a.ts", "line": 3, "severity": "nit", "lens": "correctness"}});
    let row = metrics_row(&MetricsScope {
        results: vec![from_unit, lens],
        ..MetricsScope::default()
    })
    .unwrap();
    let f = row["findings"].as_array().unwrap();
    assert_eq!(f[0]["unit"], unit);
    assert!(f[1].get("unit").is_none());
}
