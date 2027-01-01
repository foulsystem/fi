// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whether Claude's API takes the input schema of a tool.
//!
//! It refuses the whole request for one schema that it does not take, and a session keeps its tools
//! for good: a wrong one would end the session. The rules were seen on 2027-01-01.

use serde_json::{Map, Value};

/// The types of a value.
const TYPES: [&str; 7] = [
    "array", "boolean", "integer", "null", "number", "object", "string",
];

/// What the API does not take in `schema`, if anything.
pub(crate) fn problem(schema: &Map<String, Value>) -> Option<String> {
    if let Some(keyword) = ["oneOf", "allOf", "anyOf"]
        .into_iter()
        .find(|keyword| schema.contains_key(*keyword))
    {
        return Some(format!("its input has `{keyword}` at the top level"));
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(name) = properties.and_then(|all| all.keys().find(|name| !fits(name))) {
        return Some(format!(
            "its argument {name:?} is not 1 to 64 letters, digits, `_`, `.` and `-`"
        ));
    }
    wrong_keyword(schema)
        .map(|keyword| format!("`{keyword}` of its input is not JSON Schema 2020-12"))
}

fn fits(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

/// The first keyword whose value the meta-schema of JSON Schema 2020-12 refuses, in `schema` or in
/// one inside it.
fn wrong_keyword(schema: &Map<String, Value>) -> Option<&str> {
    schema.iter().find_map(|(keyword, value)| {
        let right = match keyword.as_str() {
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                let Value::Object(ref schemas) = *value else {
                    return Some(keyword.as_str());
                };
                return inside(keyword, schemas.values());
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                let Some(schemas) = value.as_array().filter(|schemas| !schemas.is_empty()) else {
                    return Some(keyword.as_str());
                };
                return inside(keyword, schemas.iter());
            }
            "additionalProperties"
            | "contains"
            | "contentSchema"
            | "else"
            | "if"
            | "items"
            | "not"
            | "propertyNames"
            | "then"
            | "unevaluatedItems"
            | "unevaluatedProperties" => {
                return inside(keyword, [value].into_iter());
            }
            "type" => value.as_array().map_or_else(
                || is_type(value),
                |types| !types.is_empty() && distinct(types) && types.iter().all(is_type),
            ),
            "required" => is_names(value),
            "dependentRequired" => value
                .as_object()
                .is_some_and(|needs| needs.values().all(is_names)),
            "enum" | "examples" => value.is_array(),
            "maximum" | "minimum" | "exclusiveMaximum" | "exclusiveMinimum" => value.is_number(),
            "multipleOf" => value.as_f64().is_some_and(|number| number > 0.0_f64),
            "maxLength" | "minLength" | "maxItems" | "minItems" | "maxContains" | "minContains"
            | "maxProperties" | "minProperties" => {
                // 1.0 is an integer too.
                value
                    .as_f64()
                    .is_some_and(|number| number >= 0.0_f64 && number.fract() == 0.0_f64)
            }
            "uniqueItems" | "deprecated" | "readOnly" | "writeOnly" => value.is_boolean(),
            "$id" | "$schema" | "$ref" | "$anchor" | "$dynamicRef" | "$dynamicAnchor"
            | "$comment" | "title" | "description" | "pattern" | "format" | "contentEncoding"
            | "contentMediaType" => value.is_string(),
            // Any other keyword only tells something.
            _ => true,
        };
        (!right).then_some(keyword.as_str())
    })
}

/// The first wrong keyword of the schemas that `keyword` holds, or `keyword` when it holds
/// something else.
fn inside<'a>(keyword: &'a str, mut schemas: impl Iterator<Item = &'a Value>) -> Option<&'a str> {
    schemas.find_map(|schema| match *schema {
        Value::Bool(_) => None,
        Value::Object(ref schema) => wrong_keyword(schema),
        Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => Some(keyword),
    })
}

fn is_type(value: &Value) -> bool {
    value.as_str().is_some_and(|name| TYPES.contains(&name))
}

fn is_names(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|names| names.iter().all(Value::is_string) && distinct(names))
}

fn distinct(values: &[Value]) -> bool {
    values.iter().enumerate().all(|(index, value)| {
        !values
            .iter()
            .skip(index.saturating_add(1))
            .any(|other| other == value)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    fn problem(schema: &Value) -> Option<String> {
        super::problem(schema.as_object().unwrap())
    }

    #[test]
    fn a_usual_schema_has_no_problem() {
        for schema in [
            json!({}),
            json!({"type": "object", "properties": {"a.b-c_1": true}}),
            json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "required": ["a"],
                "additionalProperties": false,
                "x-mcp-header": 1_i32,
                "$defs": {"d": {"type": ["string", "null"], "enum": ["a", null]}},
                "properties": {
                    "a": {"type": "integer", "minimum": 0_i32, "exclusiveMaximum": 9.5_f64},
                    "b": {"type": "array", "items": {"$ref": "#/$defs/d"}, "minItems": 1_i32},
                    "c": {"anyOf": [{"type": "string", "maxLength": 2.0_f64}, {"multipleOf": 2_i32}]},
                    // Only the first level has a rule for names.
                    "d": {"type": "object", "properties": {"a b/é": {"type": "string"}}},
                },
            }),
        ] {
            assert_eq!(problem(&schema), None);
        }
    }

    #[test]
    fn what_the_api_refuses_is_named() {
        let long = "a".repeat(65);
        let argument = |schema: Value| json!({"properties": {"a": schema}});
        for (schema, named) in [
            (json!({"oneOf": [{}]}), "oneOf"),
            (json!({"allOf": [{}]}), "allOf"),
            (json!({"anyOf": [{}]}), "anyOf"),
            (json!({"properties": {"a b": {}}}), "a b"),
            (json!({"properties": {"": {}}}), "\"\""),
            (json!({"properties": {long.as_str(): {}}}), long.as_str()),
            (json!({"properties": []}), "properties"),
            (argument(json!("string")), "properties"),
            (argument(json!({"type": "nonsense"})), "type"),
            (argument(json!({"type": []})), "type"),
            (argument(json!({"type": ["null", "null"]})), "type"),
            (argument(json!({"items": [{}]})), "items"),
            (argument(json!({"items": {"anyOf": []}})), "anyOf"),
            (
                argument(json!({"exclusiveMinimum": true})),
                "exclusiveMinimum",
            ),
            (argument(json!({"required": true})), "required"),
            (argument(json!({"required": ["a", "a"]})), "required"),
            (
                argument(json!({"dependentRequired": {"a": "b"}})),
                "dependentRequired",
            ),
            (argument(json!({"multipleOf": 0_i32})), "multipleOf"),
            (argument(json!({"minLength": -1_i32})), "minLength"),
            (argument(json!({"minLength": 1.5_f64})), "minLength"),
            (argument(json!({"uniqueItems": "yes"})), "uniqueItems"),
            (argument(json!({"enum": "a"})), "enum"),
            (argument(json!({"description": 1_i32})), "description"),
        ] {
            let problem = problem(&schema).unwrap_or_default();
            assert!(problem.contains(named), "{schema}: {problem}");
        }
    }
}
