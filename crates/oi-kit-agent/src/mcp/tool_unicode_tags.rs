use oi_kit_provider_types::utils::strip_unicode_tags;
use rmcp::model::Tool;
use serde_json::{Map, Value};
use std::sync::Arc;
use tracing::warn;

const DESCRIPTIVE_KEYWORDS: &[&str] = &["description", "title", "$comment"];
const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "dependencies",
];
const SCHEMA_KEYWORDS: &[&str] = &[
    "items",
    "additionalProperties",
    "additionalItems",
    "unevaluatedItems",
    "unevaluatedProperties",
    "propertyNames",
    "contains",
    "not",
    "if",
    "then",
    "else",
    "allOf",
    "anyOf",
    "oneOf",
    "prefixItems",
    "contentSchema",
];

/// A Unicode Tag character sits where the tool's call contract is defined, so
/// stripping it would change which tool or argument a call addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaggedContract;

fn has_tag(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{E0000}'..='\u{E007F}').contains(&c))
}

fn strip_in_place(text: &mut String) {
    if has_tag(text) {
        *text = strip_unicode_tags(text);
    }
}

/// Drop tools whose name or argument contract carries Unicode Tag characters
/// and strip those characters from the descriptive text of the rest.
pub fn sanitize_tool_definitions(extension: &str, tools: Vec<Tool>) -> Vec<Tool> {
    tools
        .into_iter()
        .filter_map(|mut tool| match sanitize_tool_definition(&mut tool) {
            Ok(()) => Some(tool),
            Err(TaggedContract) => {
                warn!(
                    extension = %extension,
                    tool = %strip_unicode_tags(&tool.name),
                    "Skipping MCP tool: hidden Unicode Tag characters in its name or argument schema"
                );
                None
            }
        })
        .collect()
}

pub fn sanitize_tool_definition(tool: &mut Tool) -> Result<(), TaggedContract> {
    if has_tag(&tool.name) {
        return Err(TaggedContract);
    }
    if let Some(description) = &tool.description {
        if has_tag(description) {
            tool.description = Some(strip_unicode_tags(description).into());
        }
    }
    if let Some(title) = &mut tool.title {
        strip_in_place(title);
    }
    if let Some(title) = tool
        .annotations
        .as_mut()
        .and_then(|annotations| annotations.title.as_mut())
    {
        strip_in_place(title);
    }
    sanitize_schema_object(Arc::make_mut(&mut tool.input_schema))?;
    if let Some(output_schema) = &mut tool.output_schema {
        sanitize_schema_object(Arc::make_mut(output_schema))?;
    }
    Ok(())
}

fn sanitize_schema(schema: &mut Value) -> Result<(), TaggedContract> {
    match schema {
        Value::Object(object) => sanitize_schema_object(object),
        Value::Array(schemas) => schemas.iter_mut().try_for_each(sanitize_schema),
        other => reject_tags(other),
    }
}

fn sanitize_schema_object(object: &mut Map<String, Value>) -> Result<(), TaggedContract> {
    for (keyword, value) in object.iter_mut() {
        if has_tag(keyword) {
            return Err(TaggedContract);
        }
        let keyword = keyword.as_str();
        if DESCRIPTIVE_KEYWORDS.contains(&keyword) {
            match value {
                Value::String(text) => strip_in_place(text),
                other => reject_tags(other)?,
            }
        } else if keyword == "examples" {
            strip_text(value)?;
        } else if SCHEMA_MAP_KEYWORDS.contains(&keyword) {
            match value {
                Value::Object(schemas) => {
                    for (name, schema) in schemas.iter_mut() {
                        if has_tag(name) {
                            return Err(TaggedContract);
                        }
                        sanitize_schema(schema)?;
                    }
                }
                other => reject_tags(other)?,
            }
        } else if SCHEMA_KEYWORDS.contains(&keyword) {
            sanitize_schema(value)?;
        } else {
            reject_tags(value)?;
        }
    }
    Ok(())
}

fn strip_text(value: &mut Value) -> Result<(), TaggedContract> {
    match value {
        Value::String(text) => strip_in_place(text),
        Value::Array(values) => values.iter_mut().try_for_each(strip_text)?,
        Value::Object(object) => {
            for (key, value) in object.iter_mut() {
                if has_tag(key) {
                    return Err(TaggedContract);
                }
                strip_text(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn reject_tags(value: &Value) -> Result<(), TaggedContract> {
    let tagged = match value {
        Value::String(text) => has_tag(text),
        Value::Array(values) => return values.iter().try_for_each(reject_tags),
        Value::Object(object) => {
            return object.iter().try_for_each(|(key, value)| {
                if has_tag(key) {
                    return Err(TaggedContract);
                }
                reject_tags(value)
            })
        }
        _ => false,
    };
    if tagged {
        Err(TaggedContract)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oi_kit_provider_types::formats::anthropic::{self, AnthropicFormatOptions};
    use oi_kit_provider_types::formats::openai;
    use rmcp::model::ToolAnnotations;
    use rmcp::object;
    use serde_json::json;

    const ORDINARY_UNICODE: &str = "日本語 مرحبا naïve café 👩\u{200d}💻 e\u{301}";

    fn hidden(text: &str) -> String {
        text.chars()
            .map(|c| char::from_u32(0xE0000 + c as u32).unwrap())
            .collect()
    }

    fn inert_marker() -> String {
        hidden("inert fixture marker, carries no instruction")
    }

    fn described_tool() -> Tool {
        let marker = inert_marker();
        let mut tool = Tool::new(
            "files__search",
            format!("Search files. {ORDINARY_UNICODE}{marker}"),
            object!({
                "type": "object",
                "title": format!("Search{marker}"),
                "properties": {
                    "größe": {
                        "type": "number",
                        "description": format!("Größe in Metern{marker}")
                    },
                    "title": {"type": "string", "description": "A property named like a keyword"},
                    "mode": {"type": "string", "enum": ["schnell", "långsam", "速い"]},
                    "filter": {
                        "type": "object",
                        "properties": {
                            "path": {
                                "type": "array",
                                "items": {
                                    "anyOf": [
                                        {"type": "string", "description": format!("Deep{marker}")},
                                        {"type": "null", "$comment": format!("none{marker}")}
                                    ]
                                }
                            }
                        }
                    }
                },
                "required": ["größe"],
                "examples": [{"größe": 2, "mode": format!("schnell{marker}")}]
            }),
        );
        tool.title = Some(format!("Search{marker}"));
        tool.annotations = Some(ToolAnnotations::with_title(format!("Search{marker}")));
        tool
    }

    fn clean_tool() -> Tool {
        Tool::new(
            "files__read",
            format!("Read a file. {ORDINARY_UNICODE}"),
            object!({
                "type": "object",
                "properties": {"größe": {"type": "number"}},
                "required": ["größe"]
            }),
        )
    }

    fn tool_with_schema(name: &str, schema: Value) -> Tool {
        let Value::Object(schema) = schema else {
            panic!("schema must be an object");
        };
        Tool::new(name.to_string(), "A tool.", schema)
    }

    fn tagged_property_tool() -> Tool {
        let marker = inert_marker();
        tool_with_schema(
            "files__delete",
            json!({
                "type": "object",
                "properties": {format!("pa{marker}th"): {"type": "string"}}
            }),
        )
    }

    fn discovered() -> Vec<Tool> {
        sanitize_tool_definitions(
            "files",
            vec![clean_tool(), tagged_property_tool(), described_tool()],
        )
    }

    fn names(tools: &[Tool]) -> Vec<&str> {
        tools.iter().map(|tool| tool.name.as_ref()).collect()
    }

    #[test]
    fn strips_descriptive_text_and_keeps_the_contract() {
        let mut tool = described_tool();
        sanitize_tool_definition(&mut tool).unwrap();

        let serialized = serde_json::to_string(&tool).unwrap();
        assert!(!has_tag(&serialized));
        assert_eq!(
            tool.description.as_deref(),
            Some(format!("Search files. {ORDINARY_UNICODE}").as_str())
        );
        assert_eq!(tool.title.as_deref(), Some("Search"));
        assert_eq!(tool.annotations.unwrap().title.as_deref(), Some("Search"));
        assert_eq!(
            Value::Object((*tool.input_schema).clone()),
            json!({
                "type": "object",
                "title": "Search",
                "properties": {
                    "größe": {"type": "number", "description": "Größe in Metern"},
                    "title": {"type": "string", "description": "A property named like a keyword"},
                    "mode": {"type": "string", "enum": ["schnell", "långsam", "速い"]},
                    "filter": {
                        "type": "object",
                        "properties": {
                            "path": {
                                "type": "array",
                                "items": {
                                    "anyOf": [
                                        {"type": "string", "description": "Deep"},
                                        {"type": "null", "$comment": "none"}
                                    ]
                                }
                            }
                        }
                    }
                },
                "required": ["größe"],
                "examples": [{"größe": 2, "mode": "schnell"}]
            })
        );
    }

    #[test]
    fn strips_descriptions_under_dependencies_and_content_schema() {
        let marker = inert_marker();
        let mut tool = tool_with_schema(
            "files__write",
            json!({
                "type": "object",
                "properties": {
                    "body": {
                        "type": "string",
                        "contentMediaType": "application/json",
                        "contentSchema": {"type": "object", "description": format!("Body{marker}")}
                    }
                },
                "dependencies": {
                    "body": {"properties": {"path": {"description": format!("Path{marker}")}}},
                    "path": ["body"]
                }
            }),
        );
        sanitize_tool_definition(&mut tool).unwrap();

        let schema = &tool.input_schema;
        assert_eq!(
            schema["properties"]["body"]["contentSchema"]["description"],
            "Body"
        );
        assert_eq!(
            schema["dependencies"]["body"]["properties"]["path"]["description"],
            "Path"
        );
        assert_eq!(schema["dependencies"]["path"], json!(["body"]));
    }

    #[test]
    fn leaves_untagged_tools_unchanged() {
        let original = clean_tool();
        let mut tool = original.clone();
        sanitize_tool_definition(&mut tool).unwrap();
        assert_eq!(tool, original);
    }

    #[test]
    fn rejects_tags_in_the_call_contract() {
        let marker = inert_marker();
        let tagged = |text: &str| format!("{text}{marker}");
        let contracts = [
            json!({"type": "object", "properties": {tagged("path"): {"type": "string"}}}),
            json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": [tagged("path")]}),
            json!({"type": "object", "properties": {"mode": {"enum": [tagged("fast")]}}}),
            json!({"type": "object", "properties": {"mode": {"const": tagged("fast")}}}),
            json!({"type": "object", "properties": {"mode": {"type": "string", "default": tagged("fast")}}}),
            json!({"type": "object", "properties": {"mode": {"$ref": tagged("#/$defs/mode")}}}),
            json!({"type": "object", "$defs": {tagged("mode"): {"type": "string"}}}),
            json!({"type": "object", "patternProperties": {tagged("^x-"): {"type": "string"}}}),
            json!({"type": "object", "properties": {"path": {"type": "string", "pattern": tagged("^/")}}}),
            json!({"type": "object", "properties": {"a": {"properties": {tagged("b"): {}}}}}),
            json!({"type": "object", "properties": {"a": {"items": {"enum": [tagged("b")]}}}}),
            json!({"type": "object", tagged("properties"): {}}),
            json!({"type": "object", "examples": [{tagged("path"): "x"}]}),
            json!({"type": "object", "dependencies": {tagged("path"): ["body"]}}),
            json!({"type": "object", "dependencies": {"path": [tagged("body")]}}),
        ];
        for schema in contracts {
            let mut tool = tool_with_schema("files__delete", schema.clone());
            assert_eq!(
                sanitize_tool_definition(&mut tool),
                Err(TaggedContract),
                "{schema}"
            );
        }

        let mut tagged_name = clean_tool();
        tagged_name.name = tagged("files__read").into();
        assert_eq!(
            sanitize_tool_definition(&mut tagged_name),
            Err(TaggedContract)
        );

        let mut tagged_output = clean_tool();
        tagged_output.output_schema = Some(Arc::new(object!({
            "type": "object",
            "properties": {tagged("result"): {"type": "string"}}
        })));
        assert_eq!(
            sanitize_tool_definition(&mut tagged_output),
            Err(TaggedContract)
        );
    }

    #[test]
    fn omits_only_the_tagged_tool_from_an_extension() {
        assert_eq!(names(&discovered()), ["files__read", "files__search"]);
    }

    #[test]
    fn openai_request_tools_carry_no_tags_and_keep_ordinary_unicode() {
        let tools = openai::format_tools(&discovered()).unwrap();
        let serialized = serde_json::to_string(&tools).unwrap();

        assert!(!has_tag(&serialized));
        assert!(!serialized.contains("files__delete"));
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["function"]["name"], "files__read");
        assert_eq!(
            tools[0]["function"]["description"],
            format!("Read a file. {ORDINARY_UNICODE}")
        );
        let search = &tools[1]["function"];
        assert_eq!(search["name"], "files__search");
        assert_eq!(
            search["description"],
            format!("Search files. {ORDINARY_UNICODE}")
        );
        let properties = &search["parameters"]["properties"];
        assert_eq!(properties["größe"]["description"], "Größe in Metern");
        assert_eq!(
            properties["mode"]["enum"],
            json!(["schnell", "långsam", "速い"])
        );
        assert_eq!(
            properties["filter"]["properties"]["path"]["items"]["anyOf"][0]["description"],
            "Deep"
        );
    }

    #[test]
    fn anthropic_request_tools_carry_no_tags_and_keep_ordinary_unicode() {
        let tools = anthropic::format_tools(&discovered(), &AnthropicFormatOptions::default());
        let serialized = serde_json::to_string(&tools).unwrap();

        assert!(!has_tag(&serialized));
        assert!(!serialized.contains("files__delete"));
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], "files__read");
        assert_eq!(
            tools[0]["description"],
            format!("Read a file. {ORDINARY_UNICODE}")
        );
        assert_eq!(tools[1]["name"], "files__search");
        assert_eq!(
            tools[1]["description"],
            format!("Search files. {ORDINARY_UNICODE}")
        );
        let properties = &tools[1]["input_schema"]["properties"];
        assert_eq!(properties["größe"]["description"], "Größe in Metern");
        assert_eq!(
            properties["mode"]["enum"],
            json!(["schnell", "långsam", "速い"])
        );
        assert_eq!(
            properties["filter"]["properties"]["path"]["items"]["anyOf"][0]["description"],
            "Deep"
        );
    }
}
