//! Check the same closed schema before advertising or running a tool.
//! Local types and values suffice. No references or schema resolution.

use crate::ExecOutcome;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;

use super::arguments;

const INVALID: &str = "expected a local object schema with named, typed parameters";

fn check_field(field: &mut Value, depth: usize) -> Result<(), String> {
    let map = field.as_object_mut().ok_or(INVALID)?;
    let kind = map.get("type").and_then(Value::as_str).ok_or(INVALID)?;
    let size = |value: &Value| {
        value
            .as_number()
            .is_some_and(|n| arguments::whole(n) && n.as_f64().is_some_and(|v| v >= 0.0))
    };
    if depth > 8
        || map.iter().any(|(key, value)| !match key.as_str() {
            "type" | "default" => true,
            "description" => value.is_string(),
            "enum" => value.is_array(),
            "minLength" | "maxLength" => kind == "string" && size(value),
            "minimum" | "maximum" => matches!(kind, "number" | "integer") && value.is_number(),
            "items" => kind == "array",
            "maxItems" | "minItems" => kind == "array" && size(value),
            "properties" | "required" | "additionalProperties" => kind == "object",
            _ => false,
        })
    {
        return Err(INVALID.into());
    }
    match map.get("type").and_then(Value::as_str) {
        Some("array") => check_field(map.get_mut("items").ok_or(INVALID)?, depth + 1)?,
        Some("object")
            if depth == 0
                || ["properties", "required", "additionalProperties"]
                    .iter()
                    .any(|key| map.contains_key(*key)) =>
        {
            if map
                .entry("additionalProperties")
                .or_insert(json!(false))
                .as_bool()
                != Some(false)
            {
                return Err(INVALID.into());
            }
            let props = map
                .get("properties")
                .and_then(Value::as_object)
                .ok_or(INVALID)?;
            if props.len() > 64
                || map.get("required").is_some_and(|required| {
                    required.as_array().is_none_or(|names| {
                        let mut seen = BTreeSet::new();
                        names.iter().any(|n| {
                            n.as_str()
                                .is_none_or(|name| !props.contains_key(name) || !seen.insert(name))
                        })
                    })
                })
            {
                return Err(INVALID.into());
            }
            for spec in map
                .get_mut("properties")
                .and_then(Value::as_object_mut)
                .ok_or(INVALID)?
                .values_mut()
            {
                check_field(spec, depth + 1)?;
            }
        }
        Some("string" | "integer" | "number" | "boolean" | "object") => {}
        _ => return Err(INVALID.into()),
    }
    Ok(())
}

/// Exact files use an enum. A directory adds only canonical relative
/// descendants, so a path component cannot be empty, '.' or '..'.
fn read_pattern(files: &[String], directories: &[String]) -> String {
    const PART: &str =
        r"(?:[^./:\\\x00-\x1f]|\.[^./:\\\x00-\x1f]|\.\.[^/:\\\x00-\x1f])[^/:\\\x00-\x1f]*";
    let escape = |values: &[String]| {
        values
            .iter()
            .map(|s| regex::escape(s))
            .collect::<Vec<_>>()
            .join("|")
    };
    if directories.iter().any(|d| d == ".") {
        return format!(r"^(?:\.|{PART}(?:/{PART})*)$");
    }
    let dirs = escape(directories);
    let leaves = if files.is_empty() {
        String::new()
    } else {
        format!("{}|", escape(files))
    };
    format!("^(?:{leaves}(?:{dirs})(?:/{PART})*)$")
}

pub(super) fn parameters(
    mut schema: Value,
    files: Vec<String>,
    directories: &[String],
) -> Result<Value, String> {
    if schema["type"] != "object" {
        return Err(INVALID.into());
    }
    check_field(&mut schema, 0)?;
    // Restrict any existing enum too. Adding a wider enum would change the
    // operator's own declaration.
    if let Some(path) = schema
        .pointer_mut("/properties/path")
        .filter(|_| !files.is_empty() || !directories.is_empty())
    {
        if path["type"] != "string" {
            return Err("a file path must be a string".into());
        }
        if directories.is_empty() {
            let choices = files
                .into_iter()
                .map(Value::String)
                .filter(|file| arguments::accepts(path, file))
                .collect::<Vec<_>>();
            if choices.is_empty() {
                return Err("the declared path has no approved files".into());
            }
            path["enum"] = Value::Array(choices);
        } else {
            let pattern = read_pattern(&files, directories);
            regex::Regex::new(&pattern).map_err(|_| INVALID)?;
            path["pattern"] = Value::String(pattern);
        }
    }
    Ok(schema)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    status: String,
    content: Vec<Value>,
}

fn parse(bytes: &[u8]) -> Option<(String, bool)> {
    // Serde can also decode a struct positionally. The protocol requires
    // objects at both levels.
    if bytes.len() > newt_skills::TOOL_FILE_LIMIT
        || bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
    {
        return None;
    }
    let reply = serde_json::from_slice::<Reply>(bytes).ok()?;
    if reply.content.is_empty() || !matches!(reply.status.as_str(), "success" | "error") {
        return None;
    }
    let parts = reply
        .content
        .iter()
        .map(|part| {
            let object = part.as_object().filter(|p| p.len() == 1)?;
            object.get("text")?.as_str()
        })
        .collect::<Option<Vec<_>>>()?;
    Some((parts.join("\n"), reply.status == "success"))
}

pub(super) fn decode(name: &str, bytes: &[u8]) -> (String, ExecOutcome) {
    let Some((text, success)) = parse(bytes) else {
        return ("error: invalid tool result".into(), ExecOutcome::Failed);
    };
    let body = super::super::wrap_untrusted(name, &text);
    if success {
        (body, ExecOutcome::Passed)
    } else {
        (format!("error: {body}"), ExecOutcome::Failed)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:36 EST | Date: 2026-12-26
