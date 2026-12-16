//! Rewrites JSON Schema tool parameters into the subset Gemini accepts.
//!
//! Gateways that translate OpenAI-style tools into Gemini `function_declarations`
//! send each tool's `parameters` as a Gemini `Schema`, which rejects JSON Schema
//! keys it doesn't know (`$schema`, `$ref`/`$defs`, `uniqueItems`, `examples`, ...)
//! and `"type"` lists. This keeps the keys Gemini accepts, inlines local `$ref`s,
//! and turns type lists into `nullable`/`anyOf`. A `$ref` that can't be inlined
//! (missing, not local, recursive, or past the limits) is an error naming the
//! tool, so the request fails before it is sent.

use serde_json::{Map, Value};

/// How many `$ref`s may be expanded inside one another.
const MAX_REF_DEPTH: usize = 32;
/// How many schema nodes one tool's parameters may expand to.
const MAX_EXPANDED_NODES: usize = 10_000;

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
pub fn sanitize(schema: &Value) -> Result<Value, String> {
    Cleaner {
        root: schema,
        stack: Vec::new(),
        nodes: 0,
    }
    .clean(schema)
}

/// Rewrites every `tools[].function.parameters` in an OpenAI chat request.
pub fn sanitize_chat_tools(payload: &mut Value) -> Result<(), String> {
    let Some(tools) = payload.get_mut("tools").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for tool in tools {
        let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut) else {
            continue;
        };
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if let Some(parameters) = function.get_mut("parameters") {
            *parameters =
                sanitize(parameters).map_err(|error| format!("tool \"{name}\": {error}"))?;
        }
    }
    Ok(())
}

struct Cleaner<'a> {
    root: &'a Value,
    stack: Vec<String>,
    nodes: usize,
}

impl<'a> Cleaner<'a> {
    fn resolve(&self, reference: &str) -> Result<&'a Value, String> {
        let Some(pointer) = reference.strip_prefix('#') else {
            return Err(format!(
                "$ref \"{reference}\" is not a local reference, which Gemini tool schemas can't express"
            ));
        };
        if pointer.is_empty() {
            return Ok(self.root);
        }
        self.root
            .pointer(pointer)
            .ok_or_else(|| format!("$ref \"{reference}\" doesn't resolve in the schema"))
    }

    fn inline(&mut self, reference: &str) -> Result<Value, String> {
        if self.stack.iter().any(|seen| seen == reference) {
            return Err(format!(
                "$ref \"{reference}\" is recursive, which Gemini tool schemas can't express"
            ));
        }
        if self.stack.len() >= MAX_REF_DEPTH {
            return Err(format!(
                "$ref \"{reference}\" nests more than {MAX_REF_DEPTH} references deep"
            ));
        }
        let target = self.resolve(reference)?;
        self.stack.push(reference.to_string());
        let resolved = self.clean(target);
        self.stack.pop();
        resolved
    }

    fn clean(&mut self, schema: &Value) -> Result<Value, String> {
        self.nodes += 1;
        if self.nodes > MAX_EXPANDED_NODES {
            return Err(format!(
                "parameters expand to more than {MAX_EXPANDED_NODES} schema nodes after inlining $refs"
            ));
        }
        let Some(object) = schema.as_object() else {
            // `true`/`false` schemas have no Gemini form; accept anything.
            return Ok(if schema.is_boolean() {
                Value::Object(Map::new())
            } else {
                schema.clone()
            });
        };

        if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
            let mut out = self.inline(reference)?;
            let siblings: Map<String, Value> = object
                .iter()
                .filter(|(key, _)| key.as_str() != "$ref")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            if let (Value::Object(base), Value::Object(extra)) =
                (&mut out, self.clean(&Value::Object(siblings))?)
            {
                base.extend(extra);
            }
            return Ok(out);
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
                            .map(|(name, property)| Ok((name.clone(), self.clean(property)?)))
                            .collect::<Result<_, String>>()?,
                    ),
                    None => continue,
                },
                "additionalProperties" if value.is_boolean() => value.clone(),
                "items" | "not" | "additionalProperties" => self.clean(value)?,
                "anyOf" | "oneOf" | "allOf" => match value.as_array() {
                    Some(options) => Value::Array(
                        options
                            .iter()
                            .map(|option| self.clean(option))
                            .collect::<Result<_, String>>()?,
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

        Ok(Value::Object(out))
    }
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
            sanitize(&schema).unwrap(),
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
    fn inlines_local_refs() {
        let schema = json!({
            "type": "object",
            "properties": {
                "crop": {"anyOf": [{"$ref": "#/$defs/Crop"}, {"type": "null"}], "default": null},
                "box": {"$ref": "#/$defs/Box", "description": "outer"}
            },
            "$defs": {
                "Crop": {"type": "object", "properties": {"x": {"type": "integer"}}, "required": ["x"]},
                "Box": {"type": "object", "properties": {"crop": {"$ref": "#/$defs/Crop"}}}
            }
        });
        let crop =
            json!({"type": "object", "properties": {"x": {"type": "integer"}}, "required": ["x"]});
        assert_eq!(
            sanitize(&schema).unwrap(),
            json!({
                "type": "object",
                "properties": {
                    "crop": {"anyOf": [crop, {"type": "null"}], "default": null},
                    "box": {"type": "object", "properties": {"crop": crop}, "description": "outer"}
                }
            })
        );
    }

    #[test_case::test_case(
        json!({"$defs": {"Node": {"type": "object", "properties": {"child": {"$ref": "#/$defs/Node"}}}}, "$ref": "#/$defs/Node"}),
        "$ref \"#/$defs/Node\" is recursive" ; "recursive"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/Nope"}}}),
        "$ref \"#/$defs/Nope\" doesn't resolve" ; "missing"
    )]
    #[test_case::test_case(
        json!({"type": "object", "properties": {"a": {"$ref": "https://example.com/a.json"}}}),
        "$ref \"https://example.com/a.json\" is not a local reference" ; "not local"
    )]
    fn rejects_refs_it_cannot_inline(schema: Value, error: &str) {
        let message = sanitize(&schema).unwrap_err();
        assert!(message.starts_with(error), "{message}");
    }

    #[test]
    fn rejects_refs_nested_past_the_depth_limit() {
        let defs: Map<String, Value> = (0..=MAX_REF_DEPTH)
            .map(|level| {
                let next = json!({"type": "object", "properties": {"next": {"$ref": format!("#/$defs/L{}", level + 1)}}});
                let schema = if level == MAX_REF_DEPTH { json!({"type": "string"}) } else { next };
                (format!("L{level}"), schema)
            })
            .collect();
        let mut schema = json!({"$ref": "#/$defs/L0", "$defs": defs});
        let message = sanitize(&schema).unwrap_err();
        assert!(
            message.contains(&format!("nests more than {MAX_REF_DEPTH}")),
            "{message}"
        );

        schema["$ref"] = json!("#/$defs/L1");
        assert!(sanitize(&schema).is_ok());
    }

    #[test]
    fn rejects_schemas_that_expand_past_the_size_limit() {
        let wide: Map<String, Value> = (0..100)
            .map(|index| (format!("p{index}"), json!({"$ref": "#/$defs/Wide"})))
            .collect();
        let leaves: Map<String, Value> = (0..100)
            .map(|index| (format!("p{index}"), json!({"type": "string"})))
            .collect();
        let schema = json!({
            "type": "object",
            "properties": wide,
            "$defs": {"Wide": {"type": "object", "properties": leaves}}
        });
        let message = sanitize(&schema).unwrap_err();
        assert!(
            message.contains(&format!("more than {MAX_EXPANDED_NODES} schema nodes")),
            "{message}"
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
            sanitize(&schema).unwrap(),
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
            sanitize(&schema).unwrap(),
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
        sanitize_chat_tools(&mut payload).unwrap();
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

    #[test]
    fn names_the_tool_whose_schema_fails() {
        let mut payload = json!({
            "tools": [
                {"type": "function", "function": {"name": "ok", "parameters": {"type": "object", "properties": {}}}},
                {"type": "function", "function": {"name": "tree", "parameters": {"$ref": "#", "properties": {"child": {"$ref": "#"}}}}}
            ]
        });
        assert_eq!(
            sanitize_chat_tools(&mut payload).unwrap_err(),
            "tool \"tree\": $ref \"#\" is recursive, which Gemini tool schemas can't express"
        );
    }
}
