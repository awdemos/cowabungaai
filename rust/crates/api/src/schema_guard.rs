//! JSON Schema validation and enforcement helpers.

use regex::Regex;
use serde_json::{Map, Value, json};

const VALID_TYPES: [&str; 7] = [
    "object", "array", "string", "number", "integer", "boolean", "null",
];
const MAX_DEPTH: usize = 32;

pub fn validate_schema_definition(schema: &Value) -> Result<(), String> {
    if !schema.is_object() {
        return Err("schema must be a JSON object".to_string());
    }
    validate_schema_inner(schema, 0)
}

fn validate_subschema(schema: &Value, depth: usize) -> Result<(), String> {
    if schema.is_boolean() {
        return Ok(());
    }
    if !schema.is_object() {
        return Err("subschema must be an object".to_string());
    }
    validate_schema_inner(schema, depth)
}

fn is_valid_type_name(s: &str) -> bool {
    VALID_TYPES.contains(&s)
}

fn check_nonnegative_int(obj: &Map<String, Value>, key: &str) -> Result<(), String> {
    if let Some(v) = obj.get(key) {
        if v.as_u64().is_none() {
            return Err(format!("{key} must be a non-negative integer"));
        }
    }
    Ok(())
}

fn check_finite_number(obj: &Map<String, Value>, key: &str) -> Result<(), String> {
    if let Some(v) = obj.get(key) {
        if !v.as_f64().is_some_and(f64::is_finite) {
            return Err(format!("{key} must be a finite number"));
        }
    }
    Ok(())
}

fn validate_schema_inner(schema: &Value, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("schema nesting too deep".to_string());
    }
    let Some(obj) = schema.as_object() else {
        return Err("schema must be an object".to_string());
    };

    if let Some(t) = obj.get("type") {
        let ok = match t {
            Value::String(s) => is_valid_type_name(s),
            Value::Array(arr) => {
                !arr.is_empty()
                    && arr
                        .iter()
                        .all(|item| item.as_str().is_some_and(is_valid_type_name))
            }
            _ => false,
        };
        if !ok {
            return Err(
                "type must be a valid JSON type string or non-empty array of type strings"
                    .to_string(),
            );
        }
    }

    if let Some(r) = obj.get("required") {
        let ok = r
            .as_array()
            .is_some_and(|arr| !arr.is_empty() && arr.iter().all(|v| v.as_str().is_some()));
        if !ok {
            return Err("required must be a non-empty array of strings".to_string());
        }
    }

    if let Some(p) = obj.get("properties") {
        let Some(map) = p.as_object() else {
            return Err("properties must be an object".to_string());
        };
        for sub in map.values() {
            validate_subschema(sub, depth + 1)?;
        }
    }

    if let Some(items) = obj.get("items") {
        if let Some(arr) = items.as_array() {
            for sub in arr {
                validate_subschema(sub, depth + 1)?;
            }
        } else {
            validate_subschema(items, depth + 1)?;
        }
    }

    if let Some(ap) = obj.get("additionalProperties") {
        if !ap.is_boolean() {
            validate_subschema(ap, depth + 1)?;
        }
    }

    if let Some(pp) = obj.get("patternProperties") {
        let Some(map) = pp.as_object() else {
            return Err("patternProperties must be an object".to_string());
        };
        for (pat, sub) in map {
            if Regex::new(pat).is_err() {
                return Err("patternProperties key must be a valid regex".to_string());
            }
            validate_subschema(sub, depth + 1)?;
        }
    }

    for key in [
        "minItems",
        "maxItems",
        "minLength",
        "maxLength",
        "minProperties",
        "maxProperties",
    ] {
        check_nonnegative_int(obj, key)?;
    }
    for key in ["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"] {
        check_finite_number(obj, key)?;
    }

    if let Some(e) = obj.get("enum") {
        if e.as_array().is_none_or(|arr| arr.is_empty()) {
            return Err("enum must be a non-empty array".to_string());
        }
    }

    if let Some(p) = obj.get("pattern") {
        let ok = p
            .as_str()
            .is_some_and(|s| s.len() <= 256 && Regex::new(s).is_ok());
        if !ok {
            return Err(
                "pattern must be a string of at most 256 chars forming a valid regex".to_string(),
            );
        }
    }

    if let Some(r) = obj.get("$ref") {
        let ok = r
            .as_str()
            .is_some_and(|s| (s == "#" || s.starts_with("#/")) && s.len() <= 500);
        if !ok {
            return Err(
                "$ref must be a local reference starting with # or #/ up to 500 chars".to_string(),
            );
        }
    }

    for key in ["allOf", "anyOf", "oneOf"] {
        if let Some(c) = obj.get(key) {
            let Some(arr) = c.as_array() else {
                return Err(format!("{key} must be a non-empty array of schemas"));
            };
            if arr.is_empty() {
                return Err(format!("{key} must be a non-empty array of schemas"));
            }
            for sub in arr {
                validate_subschema(sub, depth + 1)?;
            }
        }
    }

    if let Some(n) = obj.get("not") {
        validate_subschema(n, depth + 1)?;
    }

    Ok(())
}

fn matches_type(value: &Value, ty: &str) -> bool {
    match ty {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.as_f64().is_some_and(f64::is_finite),
        "integer" => {
            value.as_i64().is_some()
                || value.as_u64().is_some()
                || value
                    .as_f64()
                    .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
        }
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn validate_inner(
    val: &Value,
    schema: &Value,
    root: &Value,
    path: &str,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("{path}: schema reference depth exceeded"));
    }
    if let Value::Bool(b) = schema {
        return if *b {
            Ok(())
        } else {
            Err(format!("{path}: boolean schema false"))
        };
    }
    let Some(obj) = schema.as_object() else {
        return Err(format!("{path}: schema must be an object"));
    };

    if let Some(t) = obj.get("type") {
        let matched = match t {
            Value::String(s) => matches_type(val, s),
            Value::Array(arr) => arr
                .iter()
                .any(|item| item.as_str().is_some_and(|s| matches_type(val, s))),
            _ => false,
        };
        if !matched {
            let expected = match t {
                Value::String(s) => s.clone(),
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" or "),
                _ => "valid type".to_string(),
            };
            return Err(format!("{path}: expected {expected}"));
        }
    }

    if let Some(e) = obj.get("enum").and_then(Value::as_array) {
        if !e.contains(val) {
            return Err(format!("{path}: value not in enum"));
        }
    }
    if let Some(c) = obj.get("const") {
        if val != c {
            return Err(format!("{path}: value does not match const"));
        }
    }

    if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
        let ptr = r.strip_prefix('#').unwrap_or("");
        let target = if ptr.is_empty() {
            Some(root)
        } else {
            root.pointer(ptr)
        };
        match target {
            Some(target_schema) => {
                validate_inner(val, target_schema, root, path, depth + 1)?;
            }
            None => return Err(format!("{path}: unresolved $ref {r}")),
        }
    }

    if let Some(arr) = obj.get("allOf").and_then(Value::as_array) {
        for sub in arr {
            validate_inner(val, sub, root, path, depth + 1)?;
        }
    }
    if let Some(arr) = obj.get("anyOf").and_then(Value::as_array) {
        if !arr
            .iter()
            .any(|sub| validate_inner(val, sub, root, path, depth + 1).is_ok())
        {
            return Err(format!("{path}: value does not match anyOf schemas"));
        }
    }
    if let Some(arr) = obj.get("oneOf").and_then(Value::as_array) {
        let count = arr
            .iter()
            .filter(|sub| validate_inner(val, sub, root, path, depth + 1).is_ok())
            .count();
        if count != 1 {
            return Err(format!(
                "{path}: value must match exactly one schema in oneOf"
            ));
        }
    }
    if let Some(sub) = obj.get("not") {
        if validate_inner(val, sub, root, path, depth + 1).is_ok() {
            return Err(format!("{path}: value matches disallowed not schema"));
        }
    }

    if let Some(map) = val.as_object() {
        if let Some(req) = obj.get("required").and_then(Value::as_array) {
            for r in req.iter().filter_map(Value::as_str) {
                if !map.contains_key(r) {
                    return Err(format!("{path}.{r}: missing required property '{r}'"));
                }
            }
        }
        if let Some(min) = obj.get("minProperties").and_then(Value::as_u64) {
            if (map.len() as u64) < min {
                return Err(format!("{path}: expected at least {min} properties"));
            }
        }
        if let Some(max) = obj.get("maxProperties").and_then(Value::as_u64) {
            if (map.len() as u64) > max {
                return Err(format!("{path}: expected at most {max} properties"));
            }
        }
        let empty_props = Map::new();
        let props = obj
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or(&empty_props);
        for (key, sub) in props {
            if let Some(v) = map.get(key) {
                validate_inner(v, sub, root, &format!("{path}.{key}"), depth + 1)?;
            }
        }
        let pattern_props = obj.get("patternProperties").and_then(Value::as_object);
        for (key, v) in map {
            let mut matched = props.contains_key(key);
            if let Some(pp) = pattern_props {
                for (pat, sub) in pp {
                    if let Ok(re) = Regex::new(pat) {
                        if re.is_match(key) {
                            matched = true;
                            validate_inner(v, sub, root, &format!("{path}.{key}"), depth + 1)?;
                        }
                    }
                }
            }
            if !matched {
                if let Some(ap) = obj.get("additionalProperties") {
                    if ap == &Value::Bool(false) {
                        return Err(format!(
                            "{path}.{key}: additional property '{key}' is not allowed"
                        ));
                    }
                    if ap.is_object() {
                        validate_inner(v, ap, root, &format!("{path}.{key}"), depth + 1)?;
                    }
                }
            }
        }
    }

    if let Some(arr) = val.as_array() {
        if let Some(min) = obj.get("minItems").and_then(Value::as_u64) {
            if (arr.len() as u64) < min {
                return Err(format!("{path}: expected at least {min} items"));
            }
        }
        if let Some(max) = obj.get("maxItems").and_then(Value::as_u64) {
            if (arr.len() as u64) > max {
                return Err(format!("{path}: expected at most {max} items"));
            }
        }
        if obj.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
            for i in 0..arr.len() {
                for j in (i + 1)..arr.len() {
                    if arr[i] == arr[j] {
                        return Err(format!(
                            "{path}: items must be unique (duplicate at index {j})"
                        ));
                    }
                }
            }
        }
        if let Some(items) = obj.get("items") {
            if let Some(tuple) = items.as_array() {
                for (i, sub) in tuple.iter().enumerate() {
                    if let Some(v) = arr.get(i) {
                        validate_inner(v, sub, root, &format!("{path}[{i}]"), depth + 1)?;
                    }
                }
            } else {
                for (i, v) in arr.iter().enumerate() {
                    validate_inner(v, items, root, &format!("{path}[{i}]"), depth + 1)?;
                }
            }
        }
    }

    if let Some(s) = val.as_str() {
        let len = s.chars().count() as u64;
        if let Some(min) = obj.get("minLength").and_then(Value::as_u64) {
            if len < min {
                return Err(format!("{path}: string length must be at least {min}"));
            }
        }
        if let Some(max) = obj.get("maxLength").and_then(Value::as_u64) {
            if len > max {
                return Err(format!("{path}: string length must be at most {max}"));
            }
        }
        if let Some(pat) = obj.get("pattern").and_then(Value::as_str) {
            let re = Regex::new(pat).map_err(|_| format!("{path}: invalid pattern regex"))?;
            if !re.is_match(s) {
                return Err(format!("{path}: string does not match pattern {pat}"));
            }
        }
    }

    if let Some(n) = val.as_f64().filter(|f| f.is_finite()) {
        if let Some(min) = obj.get("minimum").and_then(Value::as_f64) {
            if n < min {
                return Err(format!("{path}: number must be >= {min}"));
            }
        }
        if let Some(max) = obj.get("maximum").and_then(Value::as_f64) {
            if n > max {
                return Err(format!("{path}: number must be <= {max}"));
            }
        }
        if let Some(ex_min) = obj.get("exclusiveMinimum").and_then(Value::as_f64) {
            if n <= ex_min {
                return Err(format!("{path}: number must be > {ex_min}"));
            }
        }
        if let Some(ex_max) = obj.get("exclusiveMaximum").and_then(Value::as_f64) {
            if n >= ex_max {
                return Err(format!("{path}: number must be < {ex_max}"));
            }
        }
    }

    Ok(())
}

pub fn validate_value_against_schema(value: &Value, schema: &Value) -> Result<(), String> {
    validate_inner(value, schema, schema, "$", 0)
}

pub fn strict_schema_request_enabled(
    body_extra: &Map<String, Value>,
    response_format: Option<&Value>,
) -> bool {
    body_extra.get("schemaStrict").and_then(Value::as_bool) == Some(true)
        || response_format
            .and_then(|rf| rf.get("json_schema"))
            .and_then(|js| js.get("strict"))
            .and_then(Value::as_bool)
            == Some(true)
}

pub fn schema_for_response_format(rf: &Value) -> Value {
    if rf.get("type").and_then(Value::as_str) == Some("json_schema") {
        rf.get("json_schema")
            .and_then(|js| js.get("schema"))
            .cloned()
            .unwrap_or_else(|| json!({"type": "object"}))
    } else {
        json!({"type": "object"})
    }
}

pub fn extract_assistant_text(val: &Value) -> String {
    if let Some(c) = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|ch| ch.get("message"))
        .and_then(|m| m.get("content"))
    {
        if let Some(s) = c.as_str() {
            return s.to_string();
        }
        if let Some(parts) = c.as_array() {
            return parts
                .iter()
                .filter_map(|p| p.as_str().or_else(|| p.get("text").and_then(Value::as_str)))
                .collect::<Vec<_>>()
                .join("");
        }
    }
    val.get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|ch| ch.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub fn strip_json_fences(s: &str) -> &str {
    let mut t = s.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let body = if let Some(nl) = rest.find('\n') {
            let (first_line, remainder) = rest.split_at(nl);
            if first_line.trim().is_empty() || first_line.trim().eq_ignore_ascii_case("json") {
                remainder
            } else {
                rest
            }
        } else {
            let trimmed = rest.trim_start();
            if let Some(after) = trimmed
                .strip_prefix("json")
                .or_else(|| trimmed.strip_prefix("JSON"))
            {
                after
            } else {
                rest
            }
        };
        t = body.trim();
        if let Some(stripped) = t.strip_suffix("```") {
            t = stripped.trim_end();
        }
    }
    t
}
