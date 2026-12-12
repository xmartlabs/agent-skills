//! JavaScript semantics the profile regions need beyond `crate::js`: value
//! `ToString`, number formatting, `JSON.stringify`, the key order of a
//! JavaScript object and strict equality.

pub use crate::js::number_to_string;
use serde_json::{Map, Value};

/// `ToString` of a JSON value; `None` is `undefined`.
pub fn to_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        // Array.prototype.join: null and undefined elements become "".
        Some(Value::Array(a)) => a
            .iter()
            .map(|e| match e {
                Value::Null => String::new(),
                e => to_string(Some(e)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// A canonical array index ("0", "7", not "07"): JavaScript lists these keys
/// first, in numeric order, whatever order they were inserted in.
fn array_index(key: &str) -> Option<u64> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    key.parse::<u64>().ok().filter(|&n| n < u32::MAX as u64)
}

/// The keys of an object in the order `Object.keys` and `JSON.stringify`
/// visit them.
pub fn ordered_entries(m: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut idx: Vec<(u64, &String, &Value)> = Vec::new();
    let mut rest = Vec::new();
    for (k, v) in m {
        match array_index(k) {
            Some(n) => idx.push((n, k, v)),
            None => rest.push((k, v)),
        }
    }
    idx.sort_by_key(|&(n, _, _)| n);
    idx.into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

/// A value as JavaScript would hold it after `JSON.parse`: every object's keys
/// in JavaScript order. Applied to whatever a ported function passes through,
/// so its serialization matches the workflow's.
pub fn js_order(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(js_order).collect()),
        Value::Object(m) => Value::Object(
            ordered_entries(m)
                .into_iter()
                .map(|(k, v)| (k.clone(), js_order(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `JSON.stringify`, as a template literal shows it (`undefined` for a missing
/// value).
pub fn json_stringify(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Number(n)) => number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::Array(a)) => format!(
            "[{}]",
            a.iter()
                .map(|e| json_stringify(Some(e)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Some(Value::Object(m)) => format!(
            "{{{}}}",
            ordered_entries(m)
                .into_iter()
                .map(|(k, v)| format!(
                    "{}:{}",
                    serde_json::to_string(k).expect("string"),
                    json_stringify(Some(v))
                ))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Some(other) => other.to_string(),
    }
}

/// `a === b` for two values read from JSON. Two arrays or objects are never
/// the same object, whatever they hold.
pub fn strict_equals(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Null), Some(Value::Null)) => true,
        (Some(Value::Bool(x)), Some(Value::Bool(y))) => x == y,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(Value::String(x)), Some(Value::String(y))) => x == y,
        _ => false,
    }
}

/// The message V8 gives `TypeError` for a property read on `null`.
pub fn null_property_error(prop: &str) -> String {
    format!("Cannot read properties of null (reading '{prop}')")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_print_as_javascript_does() {
        assert_eq!(number_to_string(1e21), "1e+21");
        assert_eq!(number_to_string(1e-7), "1e-7");
        assert_eq!(number_to_string(0.000001), "0.000001");
        assert_eq!(number_to_string(-2.5), "-2.5");
        assert_eq!(number_to_string(123.0), "123");
    }

    #[test]
    fn index_keys_come_first() {
        let v: Value = serde_json::from_str(r#"{"b":1,"10":2,"a":3,"2":4,"01":5}"#).unwrap();
        assert_eq!(
            json_stringify(Some(&v)),
            r#"{"2":4,"10":2,"b":1,"a":3,"01":5}"#
        );
        assert_eq!(to_string(Some(&json!([1, null, "x"]))), "1,,x");
    }
}
