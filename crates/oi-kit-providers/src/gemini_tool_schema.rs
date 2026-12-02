//! Rewrites JSON Schema tool parameters into the subset Gemini accepts.
//!
//! Gateways that translate OpenAI-style tools into Gemini `function_declarations`
//! send each tool's `parameters` as a Gemini `Schema`, which rejects JSON Schema
//! keys it doesn't know (`$schema`, `$ref`/`$defs`, `uniqueItems`, `examples`, ...)
//! and `"type"` lists. This keeps the keys Gemini accepts, inlines local `$ref`s,
//! and turns type lists into `nullable`/`anyOf`.

use serde_json::{Map, Value};

/// Keys the Gemini `Schema` accepts (or the gateway translates).
const KEPT_KEYS: [&str; 27] = [
    "type",
    "format",
    "title",
    "description",
    "nullable",
    "enum",
    "maxItems",
    "minItems",
    "properties",
    "required",
    "minProperties",
    "maxProperties",
    "minLength",
    "maxLength",
    "pattern",
    "example",
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "propertyOrdering",
    "default",
    "items",
    "minimum",
    "maximum",
    "additionalProperties",
    "const",
];

/// Rewrites one tool's parameter schema for Gemini.
pub fn sanitize(schema: &Value) -> Value {
    let mut stack = Vec::new();
    clean(schema, schema, &mut stack)
}

/// Rewrites every `tools[].function.parameters` in an OpenAI chat request.
pub fn sanitize_chat_tools(payload: &mut Value) {
    let Some(tools) = payload.get_mut("tools").and_then(Value::as_array_mut) else {
        return;
    };
    for tool in tools {
        if let Some(parameters) = tool
            .get_mut("function")
            .and_then(|function| function.get_mut("parameters"))
        {
            *parameters = sanitize(parameters);
        }
    }
}

fn resolve<'a>(reference: &str, root: &'a Value) -> Option<&'a Value> {
    let pointer = reference.strip_prefix('#')?;
    if pointer.is_empty() {
        return Some(root);
    }
    root.pointer(pointer)
}

fn clean(schema: &Value, root: &Value, stack: &mut Vec<String>) -> Value {
    let Some(object) = schema.as_object() else {
        // `true`/`false` schemas have no Gemini form; accept anything.
        return if schema.is_boolean() {
            Value::Object(Map::new())
        } else {
            schema.clone()
        };
    };

    if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
        let mut out = match resolve(reference, root) {
            Some(target) if !stack.iter().any(|seen| seen == reference) => {
                stack.push(reference.to_string());
                let resolved = clean(target, root, stack);
                stack.pop();
                resolved
            }
            // Unknown or recursive references become an open schema.
            _ => Value::Object(Map::new()),
        };
        let siblings: Map<String, Value> = object
            .iter()
            .filter(|(key, _)| key.as_str() != "$ref")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if let (Value::Object(base), Value::Object(extra)) =
            (&mut out, clean(&Value::Object(siblings), root, stack))
        {
            base.extend(extra);
        }
        return out;
    }

    let mut out = Map::new();
    for (key, value) in object {
        if !KEPT_KEYS.contains(&key.as_str()) {
            continue;
        }
        let cleaned = match key.as_str() {
            "properties" => match value.as_object() {
                Some(properties) => Value::Object(
                    properties
                        .iter()
                        .map(|(name, property)| (name.clone(), clean(property, root, stack)))
                        .collect(),
                ),
                None => continue,
            },
            "additionalProperties" if value.is_boolean() => value.clone(),
            "items" | "not" | "additionalProperties" => clean(value, root, stack),
            "anyOf" | "oneOf" | "allOf" => match value.as_array() {
                Some(options) => Value::Array(
                    options
                        .iter()
                        .map(|option| clean(option, root, stack))
                        .collect(),
                ),
                None => continue,
            },
            _ => value.clone(),
        };
        out.insert(key.clone(), cleaned);
    }

    if let Some(Value::Array(types)) = out.get("type").cloned() {
        let named: Vec<Value> = types
            .iter()
            .filter(|kind| kind.as_str() != Some("null"))
            .cloned()
            .collect();
        if named.len() < types.len() {
            out.insert("nullable".to_string(), Value::Bool(true));
        }
        match named.as_slice() {
            [] => {
                out.insert("type".to_string(), Value::String("null".to_string()));
            }
            [only] => {
                out.insert("type".to_string(), only.clone());
            }
            _ => {
                out.remove("type");
                if !out.contains_key("anyOf") {
                    let options = named
                        .into_iter()
                        .map(|kind| {
                            let mut option = Map::new();
                            option.insert("type".to_string(), kind);
                            Value::Object(option)
                        })
                        .collect();
                    out.insert("anyOf".to_string(), Value::Array(options));
                }
            }
        }
    }

    // Gemini enums hold strings only.
    let string_enum = out
        .get("enum")
        .and_then(Value::as_array)
        .is_some_and(|values| values.iter().all(Value::is_string));
    if out.contains_key("enum") && !string_enum {
        out.remove("enum");
    }

    // Gemini requires `items` on every array.
    if out.get("type").and_then(Value::as_str) == Some("array") && !out.contains_key("items") {
        out.insert("items".to_string(), Value::Object(Map::new()));
    }

    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn drops_keys_gemini_rejects() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "x",
            "$comment": "c",
            "title": "Params",
            "type": "object",
            "properties": {
                "types": {
                    "type": "array",
                    "items": {"type": "string", "enum": ["a", "b"]},
                    "uniqueItems": true,
                    "minItems": 1
                },
                "n": {"type": "integer", "format": "uint32", "minimum": 0, "exclusiveMinimum": 0, "multipleOf": 2},
                "s": {"type": "string", "examples": ["x"], "deprecated": true, "readOnly": true},
                "m": {"type": "object", "patternProperties": {"^x": {}}, "propertyNames": {}, "additionalProperties": false}
            },
            "required": ["types"]
        });
        assert_eq!(
            sanitize(&schema),
            json!({
                "title": "Params",
                "type": "object",
                "properties": {
                    "types": {"type": "array", "items": {"type": "string", "enum": ["a", "b"]}, "minItems": 1},
                    "n": {"type": "integer", "format": "uint32", "minimum": 0},
                    "s": {"type": "string"},
                    "m": {"type": "object", "additionalProperties": false}
                },
                "required": ["types"]
            })
        );
    }

    #[test]
    fn inlines_local_refs_and_breaks_cycles() {
        let schema = json!({
            "type": "object",
            "properties": {
                "crop": {"anyOf": [{"$ref": "#/$defs/Crop"}, {"type": "null"}], "default": null},
                "tree": {"$ref": "#/$defs/Node", "description": "root"},
                "missing": {"$ref": "#/$defs/Nope"}
            },
            "$defs": {
                "Crop": {"type": "object", "properties": {"x": {"type": "integer"}}, "required": ["x"]},
                "Node": {"type": "object", "properties": {"child": {"$ref": "#/$defs/Node"}}}
            }
        });
        assert_eq!(
            sanitize(&schema),
            json!({
                "type": "object",
                "properties": {
                    "crop": {
                        "anyOf": [
                            {"type": "object", "properties": {"x": {"type": "integer"}}, "required": ["x"]},
                            {"type": "null"}
                        ],
                        "default": null
                    },
                    "tree": {"type": "object", "properties": {"child": {}}, "description": "root"},
                    "missing": {}
                }
            })
        );
    }

    #[test]
    fn rewrites_type_lists() {
        let schema = json!({
            "type": "object",
            "properties": {
                "a": {"type": ["integer", "null"], "minimum": 0},
                "b": {"type": ["string", "integer"]},
                "c": {"type": ["null"]}
            }
        });
        assert_eq!(
            sanitize(&schema),
            json!({
                "type": "object",
                "properties": {
                    "a": {"type": "integer", "nullable": true, "minimum": 0},
                    "b": {"anyOf": [{"type": "string"}, {"type": "integer"}]},
                    "c": {"type": "null", "nullable": true}
                }
            })
        );
    }

    #[test]
    fn fills_array_items_and_drops_non_string_enums() {
        let schema = json!({
            "type": "object",
            "properties": {
                "any": {"type": "array", "items": true},
                "bare": {"type": "array"},
                "tuple": {"type": "array", "prefixItems": [{"type": "string"}]},
                "mixed": {"enum": ["a", 1]},
                "map": {"type": "object", "additionalProperties": {"type": "string", "$comment": "c"}}
            }
        });
        assert_eq!(
            sanitize(&schema),
            json!({
                "type": "object",
                "properties": {
                    "any": {"type": "array", "items": {}},
                    "bare": {"type": "array", "items": {}},
                    "tuple": {"type": "array", "items": {}},
                    "mixed": {},
                    "map": {"type": "object", "additionalProperties": {"type": "string"}}
                }
            })
        );
    }

    #[test]
    fn rewrites_every_chat_tool() {
        let mut payload = json!({
            "tools": [
                {"type": "function", "function": {"name": "a", "parameters": {"$schema": "s", "type": "object", "properties": {}}}},
                {"type": "function", "function": {"name": "b"}}
            ]
        });
        sanitize_chat_tools(&mut payload);
        assert_eq!(
            payload,
            json!({
                "tools": [
                    {"type": "function", "function": {"name": "a", "parameters": {"type": "object", "properties": {}}}},
                    {"type": "function", "function": {"name": "b"}}
                ]
            })
        );
    }
}
