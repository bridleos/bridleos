//! Lightweight, fail-closed JSON Schema validator for typed plugin `CommandSpec` arguments.
//!
//! Supports the core JSON Schema subset needed for tool call validation without
//! pulling in heavy external dependencies:
//! `type`, `required`, `properties`, `additionalProperties`, `enum`, `items`,
//! `minLength`, `maxLength`, `minimum`, `maximum`, `minItems`, `maxItems`.
//!
//! Unsupported keywords and unknown type names are rejected at manifest validation
//! time so schemas never silently fail open.

use serde_json::Value;

const SUPPORTED_KEYWORDS: &[&str] = &[
    "type",
    "required",
    "properties",
    "additionalProperties",
    "enum",
    "items",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "description",
    "title",
    "default",
];

const SUPPORTED_TYPES: &[&str] = &[
    "null", "boolean", "string", "array", "object", "number", "integer",
];

/// Validate that `schema` itself uses only supported JSON Schema constructs (fail-closed).
pub fn validate_schema_definition(schema: &Value) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    check_schema_at("$", schema, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn check_schema_at(path: &str, schema: &Value, errors: &mut Vec<String>) {
    if schema.is_boolean() {
        return;
    }
    let Some(obj) = schema.as_object() else {
        errors.push(format!(
            "{path}: schema must be an object or boolean, got {}",
            value_type_name(schema)
        ));
        return;
    };

    for key in obj.keys() {
        if !SUPPORTED_KEYWORDS.contains(&key.as_str()) {
            errors.push(format!("{path}: unsupported JSON Schema keyword '{key}'"));
        }
        let v = &obj[key];
        let valid = match key.as_str() {
            "required" => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            "enum" => v.as_array().is_some_and(|a| !a.is_empty()),
            "minimum" | "maximum" => v.is_number(),
            "minLength" | "maxLength" | "minItems" | "maxItems" => v.is_u64(),
            _ => true,
        };
        if !valid {
            errors.push(format!("{path}: invalid constraint '{key}'"));
        }
    }

    if let Some(type_spec) = obj.get("type") {
        match type_spec {
            Value::String(s) => {
                if !SUPPORTED_TYPES.contains(&s.as_str()) {
                    errors.push(format!("{path}: unknown JSON Schema type '{s}'"));
                }
            }
            Value::Array(arr) if !arr.is_empty() => {
                for item in arr {
                    match item.as_str() {
                        Some(s) if SUPPORTED_TYPES.contains(&s) => {}
                        _ => errors.push(format!("{path}: invalid type entry {item}")),
                    }
                }
            }
            _ => errors.push(format!("{path}: 'type' must be a string or non-empty array")),
        }
    }

    if let Some(props) = obj.get("properties") {
        if let Some(map) = props.as_object() {
            for (k, v) in map {
                check_schema_at(&format!("{path}.properties.{k}"), v, errors);
            }
        } else {
            errors.push(format!("{path}: 'properties' must be an object"));
        }
    }

    if let Some(items) = obj.get("items") {
        check_schema_at(&format!("{path}.items"), items, errors);
    }

    if let Some(addl) = obj.get("additionalProperties")
        && !addl.is_boolean()
    {
        check_schema_at(&format!("{path}.additionalProperties"), addl, errors);
    }
}

/// Validate `instance` against a JSON Schema `schema`.
///
/// Rejects unsupported schema constructs (fail-closed) before validating `instance`.
pub fn validate_json_schema(schema: &Value, instance: &Value) -> Result<(), Vec<String>> {
    validate_schema_definition(schema)?;
    let mut errors = Vec::new();
    validate_at("$", schema, instance, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn validate_at(path: &str, schema: &Value, instance: &Value, errors: &mut Vec<String>) {
    let Some(obj) = schema.as_object() else {
        if let Some(b) = schema.as_bool()
            && !b
        {
            errors.push(format!("{path}: schema forbids any value"));
        }
        return;
    };

    // 1. `type` check (single string or array of allowed types)
    if let Some(type_spec) = obj.get("type") {
        let allowed: Vec<&str> = match type_spec {
            Value::String(s) => vec![s.as_str()],
            Value::Array(arr) => arr.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        if !allowed.is_empty() && !allowed.iter().any(|t| matches_type(instance, t)) {
            errors.push(format!(
                "{path}: expected type {}, got {}",
                allowed.join("|"),
                value_type_name(instance)
            ));
            return;
        }
    }

    // 2. `enum` check
    if let Some(Value::Array(variants)) = obj.get("enum")
        && !variants.iter().any(|v| v == instance)
    {
        errors.push(format!("{path}: value {instance} is not in allowed enum"));
    }

    // 3. String constraints
    if let Some(s) = instance.as_str() {
        let char_len = s.chars().count();
        if let Some(min) = obj.get("minLength").and_then(Value::as_u64)
            && (char_len as u64) < min
        {
            errors.push(format!("{path}: string length {char_len} < minLength {min}"));
        }
        if let Some(max) = obj.get("maxLength").and_then(Value::as_u64)
            && (char_len as u64) > max
        {
            errors.push(format!("{path}: string length {char_len} > maxLength {max}"));
        }
    }

    // 4. Numeric constraints
    if let Some(n) = instance.as_f64() {
        if let Some(min) = obj.get("minimum").and_then(Value::as_f64)
            && n < min
        {
            errors.push(format!("{path}: number {n} < minimum {min}"));
        }
        if let Some(max) = obj.get("maximum").and_then(Value::as_f64)
            && n > max
        {
            errors.push(format!("{path}: number {n} > maximum {max}"));
        }
    }

    // 5. Array constraints
    if let Some(arr) = instance.as_array() {
        if let Some(min) = obj.get("minItems").and_then(Value::as_u64)
            && (arr.len() as u64) < min
        {
            errors.push(format!("{path}: array length {} < minItems {min}", arr.len()));
        }
        if let Some(max) = obj.get("maxItems").and_then(Value::as_u64)
            && (arr.len() as u64) > max
        {
            errors.push(format!("{path}: array length {} > maxItems {max}", arr.len()));
        }
        if let Some(item_schema) = obj.get("items") {
            for (idx, item) in arr.iter().enumerate() {
                validate_at(&format!("{path}[{idx}]"), item_schema, item, errors);
            }
        }
    }

    // 6. Object constraints
    if let Some(map) = instance.as_object() {
        if let Some(Value::Array(req_keys)) = obj.get("required") {
            for key in req_keys.iter().filter_map(Value::as_str) {
                if !map.contains_key(key) {
                    errors.push(format!("{path}: missing required property '{key}'"));
                }
            }
        }

        let props = obj.get("properties").and_then(Value::as_object);
        if let Some(props) = props {
            for (k, prop_schema) in props {
                if let Some(val) = map.get(k) {
                    validate_at(&format!("{path}.{k}"), prop_schema, val, errors);
                }
            }
        }

        if let Some(addl) = obj.get("additionalProperties") {
            for (k, val) in map {
                let declared = props.is_some_and(|p| p.contains_key(k));
                if declared {
                    continue;
                }
                match addl {
                    Value::Bool(false) => {
                        errors.push(format!("{path}: unexpected additional property '{k}'"));
                    }
                    Value::Bool(true) => {}
                    sub_schema => {
                        validate_at(&format!("{path}.{k}"), sub_schema, val, errors);
                    }
                }
            }
        }
    }
}

fn matches_type(val: &Value, expected: &str) -> bool {
    match expected {
        "null" => val.is_null(),
        "boolean" => val.is_boolean(),
        "string" => val.is_string(),
        "array" => val.is_array(),
        "object" => val.is_object(),
        "number" => val.is_number(),
        "integer" => {
            val.is_i64()
                || val.is_u64()
                || val.as_f64().is_some_and(|f| f.is_finite() && f.fract() == 0.0)
        }
        _ => false,
    }
}

fn value_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn validates_object_required_properties_and_types() {
        let schema = json!({
            "type": "object",
            "required": ["path", "line"],
            "additionalProperties": false,
            "properties": {
                "path": { "type": "string", "minLength": 1 },
                "line": { "type": "integer", "minimum": 1 },
                "mode": { "type": "string", "enum": ["read", "patch"] }
            }
        });

        assert!(validate_json_schema(&schema, &json!({"path": "a.rs", "line": 10})).is_ok());
        assert!(
            validate_json_schema(&schema, &json!({"path": "a.rs", "line": 1, "mode": "patch"}))
                .is_ok()
        );

        let err = validate_json_schema(&schema, &json!({"path": "", "extra": true})).unwrap_err();
        assert!(err.iter().any(|e| e.contains("missing required property 'line'")));
        assert!(err.iter().any(|e| e.contains("minLength")));
        assert!(err.iter().any(|e| e.contains("unexpected additional property 'extra'")));
    }

    #[test]
    fn rejects_unsupported_keywords_and_unknown_types() {
        let bad_kw = json!({ "type": "string", "pattern": "^[a-z]+$" });
        assert!(validate_schema_definition(&bad_kw).is_err());

        let bad_type = json!({ "type": "uuid" });
        assert!(validate_schema_definition(&bad_type).is_err());

        let non_obj = json!("not a schema");
        assert!(validate_schema_definition(&non_obj).is_err());
    }
}
