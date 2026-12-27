//! Validate arguments against the exact parameter schema retained at bind.
//! Only the host can add a pattern, after checking the declaration.

use num_cmp::NumCmp;
use serde_json::{Number, Value};
use std::cmp::Ordering;

// JSON numbers span signed, unsigned and floating-point values. Comparing
// everything as f64 would merge distinct integers above 2^53.
fn compare(lhs: &Number, rhs: &Number) -> Option<Ordering> {
    fn with<T: NumCmp<u64> + NumCmp<i64> + NumCmp<f64>>(lhs: T, rhs: &Number) -> Option<Ordering> {
        if let Some(n) = rhs.as_u64() {
            lhs.num_cmp(n)
        } else if let Some(n) = rhs.as_i64() {
            lhs.num_cmp(n)
        } else {
            lhs.num_cmp(rhs.as_f64()?)
        }
    }

    if let Some(n) = lhs.as_u64() {
        with(n, rhs)
    } else if let Some(n) = lhs.as_i64() {
        with(n, rhs)
    } else {
        with(lhs.as_f64()?, rhs)
    }
}

/// JSON Schema enums compare numbers by value, including in arrays and maps.
fn equal(lhs: &Value, rhs: &Value) -> bool {
    match (lhs, rhs) {
        (Value::Number(a), Value::Number(b)) => compare(a, b) == Some(Ordering::Equal),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| equal(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|other| equal(v, other)))
        }
        _ => lhs == rhs,
    }
}

fn within(value: &Number, field: &Value, min: &str, max: &str) -> bool {
    let at_most = |x: &Number, y: &Number| compare(x, y).is_some_and(Ordering::is_le);
    field
        .get(min)
        .is_none_or(|bound| bound.as_number().is_some_and(|n| at_most(n, value)))
        && field
            .get(max)
            .is_none_or(|bound| bound.as_number().is_some_and(|n| at_most(value, n)))
}

pub(super) fn whole(n: &Number) -> bool {
    n.is_u64() || n.is_i64() || n.as_f64().is_some_and(|v| v.fract() == 0.0)
}

pub(super) fn accepts(field: &Value, value: &Value) -> bool {
    if let Some(choices) = field.get("enum") {
        if !choices
            .as_array()
            .is_some_and(|items| items.iter().any(|item| equal(item, value)))
        {
            return false;
        }
    }
    match (field["type"].as_str(), value) {
        (Some("boolean"), Value::Bool(_)) => true,
        (Some("number" | "integer"), Value::Number(n)) => {
            (field["type"] == "number" || whole(n)) && within(n, field, "minimum", "maximum")
        }
        (Some("string"), Value::String(s)) => {
            within(&s.chars().count().into(), field, "minLength", "maxLength")
                && field.get("pattern").is_none_or(|pattern| {
                    pattern
                        .as_str()
                        .is_some_and(|p| regex::Regex::new(p).is_ok_and(|r| r.is_match(s)))
                })
        }
        (Some("array"), Value::Array(items)) => {
            within(&items.len().into(), field, "minItems", "maxItems")
                && items.iter().all(|item| accepts(&field["items"], item))
        }
        (Some("object"), Value::Object(object)) => {
            // Only a nested Python dict may omit properties. Named objects
            // are closed at every depth, including the parameter root.
            let Some(properties) = field.get("properties") else {
                return field.get("additionalProperties").is_none();
            };
            field.get("required").is_none_or(|keys| {
                keys.as_array().is_some_and(|names| {
                    names
                        .iter()
                        .all(|key| key.as_str().is_some_and(|k| object.contains_key(k)))
                })
            }) && object
                .iter()
                .all(|(name, v)| properties.get(name).is_some_and(|spec| accepts(spec, v)))
        }
        _ => false,
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:36 EST | Date: 2026-12-26
