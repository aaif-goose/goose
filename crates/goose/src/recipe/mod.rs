use anyhow::Result;
use oi_kit_agent::final_output::FinalOutputTool;
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use crate::agents::extension::ExtensionConfig;
use crate::agents::types::RetryConfig;
use crate::recipe::read_recipe_file_content::read_recipe_file;
use crate::recipe::yaml_format_utils::reformat_fields_with_multiline_values;
use crate::utils::contains_unicode_tags;
use serde::de::Deserializer;
use serde::{Deserialize, Serialize};

pub mod build_recipe;
pub mod local_recipes;
pub mod manifest;
pub mod read_recipe_file_content;
mod recipe_extension_adapter;
pub mod template_recipe;
pub mod validate_recipe;
mod value_deserializer;
pub mod yaml_format_utils;

pub const BUILT_IN_RECIPE_DIR_PARAM: &str = "recipe_dir";
pub const RECIPE_FILE_EXTENSIONS: &[&str] = &["yaml", "json"];

fn default_version() -> String {
    "1.0.0".to_string()
}

/// Strips location information (e.g., "at line X column Y") from error messages
/// to make them more user-friendly for UI display.
pub fn strip_error_location(error_msg: &str) -> String {
    error_msg
        .split(" at line")
        .next()
        .unwrap_or_default()
        .to_string()
}

const MAX_DISPLAYED_SOURCE_LINE: usize = 240;

fn truncate_source_line(line: &str) -> String {
    if line.chars().count() > MAX_DISPLAYED_SOURCE_LINE {
        let truncated: String = line.chars().take(MAX_DISPLAYED_SOURCE_LINE).collect();
        format!("{truncated}…")
    } else {
        line.to_string()
    }
}

/// Source-free diagnostic with location info, e.g.
/// `invalid YAML at line 29, column 3: did not find expected key`.
fn format_yaml_syntax_summary(error: &serde_yaml::Error) -> String {
    let message = strip_error_location(&error.to_string());
    match error.location() {
        Some(location) => format!(
            "invalid YAML at line {}, column {}: {message}",
            location.line(),
            location.column()
        ),
        None => format!("invalid YAML: {message}"),
    }
}

/// Excerpt of the line containing the syntax error plus caret padding for
/// `column` (1-based). Lines longer than MAX_DISPLAYED_SOURCE_LINE are shown as
/// a window around the error column with '…' elision markers on the cut sides,
/// so the caret always refers to visible text.
fn error_line_excerpt(line: &str, column: usize) -> (String, String) {
    let chars: Vec<char> = line.chars().collect();
    let caret_at = column.saturating_sub(1).min(chars.len());
    let caret_pad = |before: &[char], leading_ellipsis: bool| {
        let mut pad = String::with_capacity(before.len() + 1);
        if leading_ellipsis {
            pad.push(' ');
        }
        pad.extend(before.iter().map(|c| if *c == '\t' { '\t' } else { ' ' }));
        pad
    };

    if chars.len() <= MAX_DISPLAYED_SOURCE_LINE {
        return (line.to_string(), caret_pad(&chars[..caret_at], false));
    }

    let content_budget = MAX_DISPLAYED_SOURCE_LINE - 2; // reserve room for both '…' markers
    let start = caret_at.saturating_sub(content_budget / 2);
    let end = (start + content_budget).min(chars.len());
    let start = end.saturating_sub(content_budget); // shift window left if clipped at line end
    let leading_ellipsis = start > 0;
    let trailing_ellipsis = end < chars.len();

    let mut displayed = String::with_capacity(MAX_DISPLAYED_SOURCE_LINE);
    if leading_ellipsis {
        displayed.push('…');
    }
    displayed.extend(&chars[start..end]);
    if trailing_ellipsis {
        displayed.push('…');
    }
    (
        displayed,
        caret_pad(&chars[start..caret_at], leading_ellipsis),
    )
}

/// Formats a YAML *syntax* error with the offending source line and a caret, e.g.:
/// `invalid YAML at line 29, column 3: did not find expected key`
///
/// The output embeds source text from the recipe; do not use it for errors
/// that end up in logs (see `from_content_without_source_excerpt`).
fn format_yaml_syntax_error(content: &str, error: &serde_yaml::Error) -> String {
    let mut formatted = format_yaml_syntax_summary(error);
    let Some(location) = error.location() else {
        return formatted;
    };
    let line = location.line();
    let column = location.column();
    let lines: Vec<&str> = content.lines().collect();
    let width = line.to_string().len();

    if lines.is_empty() {
        return formatted;
    }
    let error_index = line.saturating_sub(1).min(lines.len() - 1);
    let first_index = error_index.saturating_sub(1);
    let last_index = (error_index + 1).min(lines.len().saturating_sub(1));
    for (index, source_line) in lines
        .iter()
        .enumerate()
        .take(last_index + 1)
        .skip(first_index)
    {
        let number = index + 1;
        if index == error_index {
            let (displayed_line, caret_pad) = error_line_excerpt(source_line, column);
            formatted.push_str(&format!("\n{number:>width$} | {displayed_line}"));
            formatted.push_str(&format!("\n{} | {caret_pad}^", " ".repeat(width)));
        } else {
            let displayed_line = truncate_source_line(source_line);
            formatted.push_str(&format!("\n{number:>width$} | {displayed_line}"));
        }
    }
    formatted
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Recipe {
    // Required fields
    #[serde(default = "default_version")]
    pub version: String, // version of the file format, sem ver

    pub title: String, // short title of the recipe

    pub description: String, // a longer description of the recipe

    // Optional fields
    // Note: at least one of instructions or prompt need to be set
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>, // the instructions for the model

    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>, // the prompt to start the session with

    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "recipe_extension_adapter::deserialize_recipe_extensions"
    )]
    pub extensions: Option<Vec<ExtensionConfig>>, // a list of extensions to enable

    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>, // settings for the recipe

    #[serde(skip_serializing_if = "Option::is_none")]
    pub activities: Option<Vec<String>>, // the activity pills that show up when loading the

    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<Author>, // any additional author information

    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Vec<RecipeParameter>>, // any additional parameters for the recipe

    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<Response>, // response configuration including JSON schema

    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_recipes: Option<Vec<SubRecipe>>, // sub-recipes for the recipe

    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<RetryConfig>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Author {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact: Option<String>, // creator/contact information of the recipe

    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>, // any additional metadata for the author
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goose_provider: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub goose_model: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<usize>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Response {
    pub json_schema: serde_json::Value,
}

impl Response {
    pub fn validate(&self) -> std::result::Result<(), String> {
        FinalOutputTool::try_new(self.json_schema.clone()).map(|_| ())
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SubRecipe {
    pub name: String,
    pub path: String,
    #[serde(default, deserialize_with = "deserialize_value_map_as_string")]
    pub values: Option<HashMap<String, String>>,
    #[serde(default)]
    pub sequential_when_repeated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

fn deserialize_value_map_as_string<'de, D>(
    deserializer: D,
) -> Result<Option<HashMap<String, String>>, D::Error>
where
    D: Deserializer<'de>,
{
    // First, try to deserialize a map of values
    let opt_raw: Option<HashMap<String, Value>> = Option::deserialize(deserializer)?;

    match opt_raw {
        Some(raw_map) => {
            let mut result = HashMap::new();
            for (k, v) in raw_map {
                let s = match v {
                    Value::String(s) => s,
                    _ => serde_json::to_string(&v).map_err(serde::de::Error::custom)?,
                };
                result.insert(k, s);
            }
            Ok(Some(result))
        }
        None => Ok(None),
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "snake_case")]
pub enum RecipeParameterRequirement {
    Required,
    Optional,
    UserPrompt,
}

impl fmt::Display for RecipeParameterRequirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            serde_json::to_string(self).unwrap().trim_matches('"')
        )
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "snake_case")]
pub enum RecipeParameterInputType {
    String,
    Number,
    Boolean,
    Date,
    /// File parameter that imports content from a file path.
    /// Cannot have default values to prevent importing sensitive user files.
    File,
    Select,
}

impl fmt::Display for RecipeParameterInputType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            serde_json::to_string(self).unwrap().trim_matches('"')
        )
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RecipeParameter {
    pub key: String,
    pub input_type: RecipeParameterInputType,
    pub requirement: RecipeParameterRequirement,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
}

/// Builder for creating Recipe instances
pub struct RecipeBuilder {
    // Required fields with default values
    version: String,
    title: Option<String>,
    description: Option<String>,
    instructions: Option<String>,

    // Optional fields
    prompt: Option<String>,
    extensions: Option<Vec<ExtensionConfig>>,
    settings: Option<Settings>,
    activities: Option<Vec<String>>,
    author: Option<Author>,
    parameters: Option<Vec<RecipeParameter>>,
    response: Option<Response>,
    sub_recipes: Option<Vec<SubRecipe>>,
    retry: Option<RetryConfig>,
}

impl Recipe {
    /// When a recipe has the old builtin developer extension but not analyze, auto-inject analyze.
    fn ensure_analyze_for_developer(&mut self) {
        let has_builtin_developer = self.extensions.as_ref().is_some_and(|exts| {
            exts.iter()
                .any(|e| matches!(e, ExtensionConfig::Builtin { name, .. } if name == "developer"))
        });
        let has_analyze = self
            .extensions
            .as_ref()
            .is_some_and(|exts| exts.iter().any(|e| e.name() == "analyze"));

        if has_builtin_developer && !has_analyze {
            let analyze = ExtensionConfig::Platform {
                name: "analyze".to_string(),
                description: String::new(),
                display_name: None,
                bundled: None,
                available_tools: vec![],
            };
            if let Some(exts) = &mut self.extensions {
                exts.push(analyze);
            }
        }
    }

    fn ensure_summon_for_subrecipes(&mut self) {
        if self.sub_recipes.is_none() {
            return;
        }
        let summon = ExtensionConfig::Platform {
            name: "summon".to_string(),
            description: String::new(),
            display_name: None,
            bundled: None,
            available_tools: vec![],
        };
        match &mut self.extensions {
            Some(exts) if !exts.iter().any(|e| e.name() == "summon") => exts.push(summon),
            None => self.extensions = Some(vec![summon]),
            _ => {}
        }
    }

    /// Returns true if harmful content is detected in instructions, prompt, or activities fields
    pub fn check_for_security_warnings(&self) -> bool {
        if [self.instructions.as_deref(), self.prompt.as_deref()]
            .iter()
            .flatten()
            .any(|&field| contains_unicode_tags(field))
        {
            return true;
        }

        if let Some(activities) = &self.activities {
            return activities
                .iter()
                .any(|activity| contains_unicode_tags(activity));
        }

        false
    }

    pub fn to_yaml(&self) -> Result<String> {
        let recipe_yaml = serde_yaml::to_string(self)
            .map_err(|err| anyhow::anyhow!("Failed to serialize recipe: {}", err))?;
        let formatted_recipe_yaml =
            reformat_fields_with_multiline_values(&recipe_yaml, &["prompt", "instructions"]);
        Ok(formatted_recipe_yaml)
    }

    pub fn builder() -> RecipeBuilder {
        RecipeBuilder {
            version: default_version(),
            title: None,
            description: None,
            instructions: None,
            prompt: None,
            extensions: None,
            settings: None,
            activities: None,
            author: None,
            parameters: None,
            response: None,
            sub_recipes: None,
            retry: None,
        }
    }

    pub fn from_file_path(file_path: &Path) -> Result<Self> {
        let file = read_recipe_file(file_path)?;
        Self::from_content(&file.content)
    }

    /// Parse a recipe. On YAML *syntax* errors the message embeds the offending
    /// source lines; callers that log failures (automatic discovery) must use
    /// `from_content_without_source_excerpt` instead.
    pub fn from_content(content: &str) -> Result<Self> {
        Self::parse_content(content, true)
    }

    /// Source-free variant of `from_content` for automatic discovery paths that
    /// log parse failures (e.g. stray YAML/JSON files in a working directory):
    /// keeps the line/column diagnostic, never embeds source text.
    pub(crate) fn from_content_without_source_excerpt(content: &str) -> Result<Self> {
        Self::parse_content(content, false)
    }

    fn parse_content(content: &str, include_source_excerpt: bool) -> Result<Self> {
        let mut recipe: Recipe = match serde_yaml::from_str::<serde_yaml::Value>(content) {
            Ok(yaml_value) => {
                if let Some(nested_recipe) = yaml_value.get("recipe") {
                    serde_yaml::from_value(nested_recipe.clone())
                        .map_err(|e| anyhow::anyhow!("{}", strip_error_location(&e.to_string())))?
                } else {
                    serde_yaml::from_str(content)
                        .map_err(|e| anyhow::anyhow!("{}", strip_error_location(&e.to_string())))?
                }
            }
            Err(error) => {
                let message = if include_source_excerpt {
                    format_yaml_syntax_error(content, &error)
                } else {
                    format_yaml_syntax_summary(&error)
                };
                return Err(anyhow::anyhow!("{}", message));
            }
        };

        recipe.ensure_analyze_for_developer();
        recipe.ensure_summon_for_subrecipes();
        Ok(recipe)
    }
}

impl RecipeBuilder {
    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(prompt.into());
        self
    }

    pub fn extensions(mut self, extensions: Vec<ExtensionConfig>) -> Self {
        self.extensions = Some(extensions);
        self
    }

    pub fn settings(mut self, settings: Settings) -> Self {
        self.settings = Some(settings);
        self
    }

    pub fn activities(mut self, activities: Vec<String>) -> Self {
        self.activities = Some(activities);
        self
    }

    pub fn author(mut self, author: Author) -> Self {
        self.author = Some(author);
        self
    }

    pub fn parameters(mut self, parameters: Vec<RecipeParameter>) -> Self {
        self.parameters = Some(parameters);
        self
    }

    pub fn response(mut self, response: Response) -> Self {
        self.response = Some(response);
        self
    }

    pub fn sub_recipes(mut self, sub_recipes: Vec<SubRecipe>) -> Self {
        self.sub_recipes = Some(sub_recipes);
        self
    }

    pub fn retry(mut self, retry: RetryConfig) -> Self {
        self.retry = Some(retry);
        self
    }

    pub fn build(self) -> Result<Recipe, &'static str> {
        let title = self.title.ok_or("Title is required")?;
        let description = self.description.ok_or("Description is required")?;

        if self.instructions.is_none() && self.prompt.is_none() {
            return Err("At least one of 'prompt' or 'instructions' is required");
        }

        Ok(Recipe {
            version: self.version,
            title,
            description,
            instructions: self.instructions,
            prompt: self.prompt,
            extensions: self.extensions,
            settings: self.settings,
            activities: self.activities,
            author: self.author,
            parameters: self.parameters,
            response: self.response,
            sub_recipes: self.sub_recipes,
            retry: self.retry,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_content_with_json() {
        let content = r#"{
            "version": "1.0.0",
            "title": "Test Recipe",
            "description": "A test recipe",
            "prompt": "Test prompt",
            "instructions": "Test instructions",
            "extensions": [
                {
                    "type": "stdio",
                    "name": "test_extension",
                    "cmd": "test_cmd",
                    "args": ["arg1", "arg2"],
                    "timeout": 300,
                    "description": "Test extension"
                }
            ],
            "parameters": [
                {
                    "key": "test_param",
                    "input_type": "string",
                    "requirement": "required",
                    "description": "A test parameter"
                }
            ],
            "response": {
                "json_schema": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string"
                        },
                        "age": {
                            "type": "number"
                        }
                    },
                    "required": ["name"]
                }
            },
            "sub_recipes": [
                {
                    "name": "test_sub_recipe",
                    "path": "test_sub_recipe.yaml",
                    "values": {
                        "sub_recipe_param": "sub_recipe_value"
                    }
                }
            ]
        }"#;

        let recipe = Recipe::from_content(content).unwrap();
        assert_eq!(recipe.version, "1.0.0");
        assert_eq!(recipe.title, "Test Recipe");
        assert_eq!(recipe.description, "A test recipe");
        assert_eq!(recipe.instructions, Some("Test instructions".to_string()));
        assert_eq!(recipe.prompt, Some("Test prompt".to_string()));

        assert!(recipe.extensions.is_some());
        let extensions = recipe.extensions.as_ref().unwrap();
        assert_eq!(extensions.len(), 2);
        assert!(extensions.iter().any(|e| e.name() == "test_extension"));
        assert!(extensions.iter().any(|e| e.name() == "summon"));

        assert!(recipe.parameters.is_some());
        let parameters = recipe.parameters.unwrap();
        assert_eq!(parameters.len(), 1);
        assert_eq!(parameters[0].key, "test_param");
        assert!(matches!(
            parameters[0].input_type,
            RecipeParameterInputType::String
        ));
        assert!(matches!(
            parameters[0].requirement,
            RecipeParameterRequirement::Required
        ));

        assert!(recipe.response.is_some());
        let response = recipe.response.unwrap();
        let json_schema = response.json_schema;
        assert_eq!(json_schema["type"], "object");
        assert!(json_schema["properties"].is_object());
        assert_eq!(json_schema["properties"]["name"]["type"], "string");
        assert_eq!(json_schema["properties"]["age"]["type"], "number");
        assert_eq!(json_schema["required"], serde_json::json!(["name"]));

        assert!(recipe.sub_recipes.is_some());
        let sub_recipes = recipe.sub_recipes.unwrap();
        assert_eq!(sub_recipes.len(), 1);
        assert_eq!(sub_recipes[0].name, "test_sub_recipe");
        assert_eq!(sub_recipes[0].path, "test_sub_recipe.yaml");
        assert_eq!(
            sub_recipes[0].values,
            Some(HashMap::from([(
                "sub_recipe_param".to_string(),
                "sub_recipe_value".to_string()
            )]))
        );
    }

    #[test]
    fn test_from_content_with_yaml() {
        let content = r#"version: 1.0.0
title: Test Recipe
description: A test recipe
prompt: Test prompt
instructions: Test instructions
extensions:
  - type: stdio
    name: test_extension
    cmd: test_cmd
    args: [arg1, arg2]
    timeout: 300
    description: Test extension
parameters:
  - key: test_param
    input_type: string
    requirement: required
    description: A test parameter
response:
  json_schema:
    type: object
    properties:
      name:
        type: string
      age:
        type: number
    required:
      - name
sub_recipes:
  - name: test_sub_recipe
    path: test_sub_recipe.yaml
    values:
      sub_recipe_param: sub_recipe_value"#;

        let recipe = Recipe::from_content(content).unwrap();
        assert_eq!(recipe.version, "1.0.0");
        assert_eq!(recipe.title, "Test Recipe");
        assert_eq!(recipe.description, "A test recipe");
        assert_eq!(recipe.instructions, Some("Test instructions".to_string()));
        assert_eq!(recipe.prompt, Some("Test prompt".to_string()));

        assert!(recipe.extensions.is_some());
        let extensions = recipe.extensions.as_ref().unwrap();
        assert_eq!(extensions.len(), 2);
        assert!(extensions.iter().any(|e| e.name() == "test_extension"));
        assert!(extensions.iter().any(|e| e.name() == "summon"));

        assert!(recipe.parameters.is_some());
        let parameters = recipe.parameters.unwrap();
        assert_eq!(parameters.len(), 1);
        assert_eq!(parameters[0].key, "test_param");
        assert!(matches!(
            parameters[0].input_type,
            RecipeParameterInputType::String
        ));
        assert!(matches!(
            parameters[0].requirement,
            RecipeParameterRequirement::Required
        ));

        assert!(recipe.response.is_some());
        let response = recipe.response.unwrap();
        let json_schema = response.json_schema;
        assert_eq!(json_schema["type"], "object");
        assert!(json_schema["properties"].is_object());
        assert_eq!(json_schema["properties"]["name"]["type"], "string");
        assert_eq!(json_schema["properties"]["age"]["type"], "number");
        assert_eq!(json_schema["required"], serde_json::json!(["name"]));

        assert!(recipe.sub_recipes.is_some());
        let sub_recipes = recipe.sub_recipes.unwrap();
        assert_eq!(sub_recipes.len(), 1);
        assert_eq!(sub_recipes[0].name, "test_sub_recipe");
        assert_eq!(sub_recipes[0].path, "test_sub_recipe.yaml");
        assert_eq!(
            sub_recipes[0].values,
            Some(HashMap::from([(
                "sub_recipe_param".to_string(),
                "sub_recipe_value".to_string()
            )]))
        );
    }

    #[test]
    fn test_from_content_invalid_json() {
        let content = "{ invalid json }";

        let result = Recipe::from_content(content);
        assert!(result.is_err());
    }

    #[test]
    fn test_from_content_missing_required_fields() {
        let content = r#"{
            "version": "1.0.0",
            "description": "A test recipe"
        }"#;

        let result = Recipe::from_content(content);
        assert!(result.is_err());
    }

    #[test]
    fn test_from_content_with_author() {
        let content = r#"{
            "version": "1.0.0",
            "title": "Test Recipe",
            "description": "A test recipe",
            "instructions": "Test instructions",
            "author": {
                "contact": "test@example.com"
            }
        }"#;

        let recipe = Recipe::from_content(content).unwrap();

        assert!(recipe.author.is_some());
        let author = recipe.author.unwrap();
        assert_eq!(author.contact, Some("test@example.com".to_string()));
    }

    #[test]
    fn test_from_content_with_activities() {
        let content = r#"{
            "version": "1.0.0",
            "title": "Test Recipe",
            "description": "A test recipe",
            "instructions": "Test instructions",
            "activities": ["activity1", "activity2"]
        }"#;

        let recipe = Recipe::from_content(content).unwrap();

        assert!(recipe.activities.is_some());
        let activities = recipe.activities.unwrap();
        assert_eq!(activities, vec!["activity1", "activity2"]);
    }

    #[test]
    fn test_from_content_with_nested_recipe_yaml() {
        let content = r#"name: test_recipe
recipe:
  title: Nested Recipe Test
  description: A test recipe with nested structure
  instructions: Test instructions for nested recipe
  activities:
    - Test activity 1
    - Test activity 2
  prompt: Test prompt
  extensions: []
isGlobal: true"#;

        let recipe = Recipe::from_content(content).unwrap();
        assert_eq!(recipe.title, "Nested Recipe Test");
        assert_eq!(recipe.description, "A test recipe with nested structure");
        assert_eq!(
            recipe.instructions,
            Some("Test instructions for nested recipe".to_string())
        );
        assert_eq!(recipe.prompt, Some("Test prompt".to_string()));
        assert!(recipe.activities.is_some());
        let activities = recipe.activities.unwrap();
        assert_eq!(activities, vec!["Test activity 1", "Test activity 2"]);
        assert!(recipe.extensions.is_some());
        let extensions = recipe.extensions.unwrap();
        assert_eq!(extensions.len(), 0);
    }

    #[test]
    fn test_check_for_security_warnings() {
        let mut recipe = Recipe {
            version: "1.0.0".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            instructions: Some("clean instructions".to_string()),
            prompt: Some("clean prompt".to_string()),
            extensions: None,
            settings: None,
            activities: Some(vec!["clean activity 1".to_string()]),
            author: None,
            parameters: None,
            response: None,
            sub_recipes: None,
            retry: None,
        };

        assert!(!recipe.check_for_security_warnings());

        // Malicious activities
        recipe.activities = Some(vec![
            "clean activity".to_string(),
            format!("malicious{}activity", '\u{E0041}'),
        ]);
        assert!(recipe.check_for_security_warnings());

        // Malicious instructions
        recipe.instructions = Some(format!("instructions{}", '\u{E0041}'));
        assert!(recipe.check_for_security_warnings());

        // Malicious prompt
        recipe.prompt = Some(format!("prompt{}", '\u{E0042}'));
        assert!(recipe.check_for_security_warnings());
    }

    #[test]
    fn test_from_content_with_null_description() {
        let content = r#"{
            "version": "1.0.0",
            "title": "Test Recipe",
            "description": "A test recipe",
            "instructions": "Test instructions",
            "extensions": [
                {
                    "type": "stdio",
                    "name": "test_extension",
                    "cmd": "test_cmd",
                    "args": [],
                    "timeout": 300,
                    "description": null
                }
            ]
        }"#;

        let recipe = Recipe::from_content(content).unwrap();

        assert!(recipe.extensions.is_some());
        let extensions = recipe.extensions.unwrap();
        assert_eq!(extensions.len(), 1);

        if let ExtensionConfig::External(oi_kit_agent::extension::ExtensionConfig::Stdio {
            name,
            description,
            ..
        }) = &extensions[0]
        {
            assert_eq!(name, "test_extension");
            assert_eq!(description, "");
        } else {
            panic!("Expected Stdio extension");
        }
    }

    #[test]
    fn test_format_serde_error_removes_location() {
        let content = r#"{"version": "1.0.0"}"#;

        let result = Recipe::from_content(content);
        assert!(result.is_err());

        let error_msg = result.unwrap_err().to_string();
        assert_eq!(error_msg, "missing field `title`");
    }

    #[test]
    fn test_format_serde_error_missing_title() {
        let content = r#"{
            "version": "1.0.0",
            "description": "A test recipe",
            "instructions": "Test instructions"
        }"#;

        let result = Recipe::from_content(content);
        assert!(result.is_err());

        let error_msg = result.unwrap_err().to_string();
        assert_eq!(error_msg, "missing field `title`");
    }

    #[test]
    fn test_format_serde_error_invalid_type() {
        let content = r#"{
            "version": "1.0.0",
            "title": "Test",
            "description": "Test",
            "instructions": "Test",
            "settings": {
                "temperature": "not_a_number"
            }
        }"#;

        let result = Recipe::from_content(content);
        assert!(result.is_err());

        let error_msg = result.unwrap_err().to_string();
        assert_eq!(
            error_msg,
            "settings.temperature: invalid type: string \"not_a_number\", expected f32"
        );
    }

    #[test]
    fn test_from_content_syntax_error_reports_line_and_source() {
        let content = "version: 1.0.0\ntitle: Test\n\
instructions: |\n  hello\n# column-0 comment ends the block scalar\n  orphaned line\n";
        let result = Recipe::from_content(content);
        assert!(result.is_err());

        let error_msg = result.unwrap_err().to_string();
        assert!(
            error_msg.starts_with("invalid YAML at line"),
            "expected line info in: {error_msg}"
        );
        assert!(error_msg.contains("orphaned line"));
        assert!(error_msg.contains('^'));
    }

    #[test]
    fn test_format_yaml_syntax_error_without_location() {
        use serde::de::Error as _;

        let err = format_yaml_syntax_error("content", &serde_yaml::Error::custom("broken"));
        assert_eq!(err, "invalid YAML: broken");
    }

    #[test]
    fn test_from_content_without_source_excerpt_keeps_location_but_drops_source() {
        let content = "version: 1.0.0\ntitle: Test\n\
instructions: |\n  hello\n# comment ends the block scalar\n  orphaned line\n";
        let error_msg = Recipe::from_content_without_source_excerpt(content)
            .unwrap_err()
            .to_string();
        assert!(
            error_msg.starts_with("invalid YAML at line"),
            "expected line info in: {error_msg}"
        );
        assert!(
            !error_msg.contains("orphaned line"),
            "source text leaked in: {error_msg}"
        );
        assert!(
            !error_msg.contains('\n'),
            "expected single-line diagnostic in: {error_msg}"
        );
    }

    #[test]
    fn error_line_excerpt_short_line_unchanged() {
        let (displayed, pad) = error_line_excerpt("  foo: [bar", 12);
        assert_eq!(displayed, "  foo: [bar");
        assert_eq!(pad, " ".repeat(11));
    }

    #[test]
    fn error_line_excerpt_windows_long_line_and_aligns_caret() {
        let long = format!("{}SECRET{}", "a".repeat(300), "b".repeat(300));

        // error inside the trailing 'b' run, near the end: windowed, trailing side uncut
        let (displayed, pad) = error_line_excerpt(&long, 600);
        assert!(displayed.chars().count() <= MAX_DISPLAYED_SOURCE_LINE);
        assert!(displayed.starts_with('…'));
        assert!(!displayed.ends_with('…'));
        assert_eq!(displayed.chars().nth(pad.chars().count()), Some('b'));

        // error inside the trailing 'b' run, before the end: trailing ellipsis present
        let (displayed, pad) = error_line_excerpt(&long, 320);
        assert!(displayed.ends_with('…'));
        assert!(displayed.chars().count() <= MAX_DISPLAYED_SOURCE_LINE);
        assert_eq!(displayed.chars().nth(pad.chars().count()), Some('b'));

        // error near start of a long line: no leading ellipsis, trailing one
        let (displayed, pad) = error_line_excerpt(&long, 5);
        assert!(!displayed.starts_with('…'));
        assert!(displayed.ends_with('…'));
        assert!(displayed.chars().count() <= MAX_DISPLAYED_SOURCE_LINE);
        assert_eq!(displayed.chars().nth(pad.chars().count()), Some('a'));

        // caret past end of line: flush against the last visible char
        let (displayed, pad) = error_line_excerpt(&long, long.chars().count() + 1);
        assert!(displayed.starts_with('…'));
        assert!(!displayed.ends_with('…'));
        assert_eq!(pad.chars().count(), displayed.chars().count());
    }
}
