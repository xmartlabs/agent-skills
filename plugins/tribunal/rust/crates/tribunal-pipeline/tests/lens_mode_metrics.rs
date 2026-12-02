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
