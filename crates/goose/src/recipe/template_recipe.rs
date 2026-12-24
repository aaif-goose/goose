use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Component, Path},
    sync::LazyLock,
};

use crate::recipe::{Recipe, BUILT_IN_RECIPE_DIR_PARAM};
use anyhow::Result;
use minijinja::{Environment, UndefinedBehavior};
use regex::Regex;

const CURRENT_TEMPLATE_NAME: &str = "recipe";
const OPEN_BRACE: &str = "{{";
const CLOSE_BRACE: &str = "}}";

pub(crate) struct ParsedRecipeTemplate {
    recipe: Recipe,
    template_variables: HashSet<String>,
    environment: Environment<'static>,
}

impl ParsedRecipeTemplate {
    pub(crate) fn recipe(&self) -> &Recipe {
        &self.recipe
    }

    pub(crate) fn template_variables(&self) -> &HashSet<String> {
        &self.template_variables
    }

    pub(crate) fn into_recipe(self) -> Recipe {
        self.recipe
    }

    pub(crate) fn render(
        mut self,
        params: &HashMap<String, String>,
    ) -> Result<(String, HashSet<String>)> {
        self.environment
            .set_undefined_behavior(UndefinedBehavior::Strict);
        self.environment.set_loader(|_| Ok(None));
        let template = self.environment.get_template(CURRENT_TEMPLATE_NAME)?;
        let rendered = template
            .render(params)
            .map_err(|error| anyhow::anyhow!("Failed to render the recipe {error}"))?;
        Ok((rendered, self.template_variables))
    }
}

fn preprocess_template_variables(content: &str) -> Result<String> {
    let all_template_variables = extract_template_variables(content);
    let complex_template_variables = filter_complex_variables(&all_template_variables);
    let unparsable_template_variables = filter_unparseable_variables(&complex_template_variables)?;
    replace_unparseable_vars_with_raw(content, &unparsable_template_variables)
}

fn extract_template_variables(content: &str) -> Vec<String> {
    let template_var_re = Regex::new(r"\{\{(.*?)\}\}").unwrap();
    template_var_re
        .captures_iter(content)
        .map(|cap| cap[1].to_string())
        .collect()
}

// filter out variables that are not only alphanumeric and underscores
fn filter_complex_variables(template_variables: &[String]) -> Vec<String> {
    let valid_var_re = Regex::new(r"^\s*[a-zA-Z_][a-zA-Z0-9_]*\s*$").unwrap();
    template_variables
        .iter()
        .filter(|var| !valid_var_re.is_match(var))
        .cloned()
        .collect()
}

fn filter_unparseable_variables(template_variables: &[String]) -> Result<Vec<String>> {
    let mut vars_to_convert = Vec::new();

    for var in template_variables {
        let trimmed = var.trim();

        if trimmed.starts_with('\'') || trimmed.starts_with('"') {
            continue;
        }

        let mut env = Environment::new();
        env.set_undefined_behavior(UndefinedBehavior::Lenient);

        let test_template = format!(
            "{open}{content}{close}",
            open = OPEN_BRACE,
            content = var,
            close = CLOSE_BRACE
        );
        if env.template_from_str(&test_template).is_err() {
            vars_to_convert.push(var.clone());
        }
    }

    Ok(vars_to_convert)
}

fn replace_unparseable_vars_with_raw(
    content: &str,
    unparsable_template_variables: &[String],
) -> Result<String> {
    let mut result = content.to_string();

    for var in unparsable_template_variables {
        let pattern = format!(
            "{open}{content}{close}",
            open = OPEN_BRACE,
            content = var,
            close = CLOSE_BRACE
        );
        let replacement = format!(
            "{{% raw %}}{open}{content}{close}{{% endraw %}}",
            open = OPEN_BRACE,
            close = CLOSE_BRACE,
            content = var
        );
        result = result.replace(&pattern, &replacement);
    }

    Ok(result)
}

pub fn render_recipe_content_with_params(
    content: &str,
    params: &HashMap<String, String>,
) -> Result<String> {
    let empty_quotes = Regex::new(r#":\s*"""#).unwrap();
    let content_with_empty_quotes_replaced = empty_quotes.replace_all(content, ": ''");
    let content_with_safe_variables =
        preprocess_template_variables(&content_with_empty_quotes_replaced)?;

    let env = add_template_in_env(
        &content_with_safe_variables,
        params.get(BUILT_IN_RECIPE_DIR_PARAM).cloned(),
        UndefinedBehavior::Strict,
    )?;
    let template = env.get_template(CURRENT_TEMPLATE_NAME).unwrap();
    let rendered_content = template
        .render(params)
        .map_err(|e| anyhow::anyhow!("Failed to render the recipe {}", e))?;
    Ok(rendered_content)
}

fn add_template_in_env(
    content: &str,
    recipe_dir: Option<String>,
    undefined_behavior: UndefinedBehavior,
) -> Result<Environment<'static>> {
    let mut env = minijinja::Environment::new();
    env.set_undefined_behavior(undefined_behavior);

    if let Some(recipe_dir) = recipe_dir {
        env.set_loader(move |name| {
            load_template_from_recipe_dir(Path::new(recipe_dir.as_str()), name)
        });
    }

    env.add_template_owned(CURRENT_TEMPLATE_NAME, content.to_string())?;
    Ok(env)
}

fn load_template_from_recipe_dir(
    recipe_dir: &Path,
    name: &str,
) -> Result<Option<String>, minijinja::Error> {
    if Path::new(name).components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            "template path must stay within the recipe directory",
        ));
    }

    let recipe_dir = match std::fs::canonicalize(recipe_dir) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(template_loader_error(error)),
    };
    let path = match std::fs::canonicalize(recipe_dir.join(name)) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(template_loader_error(error)),
    };

    if !path.starts_with(&recipe_dir) {
        return Err(minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            "template path must stay within the recipe directory",
        ));
    }

    match std::fs::read_to_string(path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(template_loader_error(error)),
    }
}

fn template_loader_error(error: std::io::Error) -> minijinja::Error {
    minijinja::Error::new(
        minijinja::ErrorKind::InvalidOperation,
        "could not read template",
    )
    .with_source(error)
}

// MiniJinja's public undeclared_variables API handles branches and lexical scopes,
// but sees every block in a source. Walk each inheritance chain from child to base
// and remove replaced blocks only from the copy used for variable discovery.
fn discover_template_variables(
    env: Environment<'_>,
    include_rendered_templates: bool,
) -> Result<HashSet<String>> {
    let mut variables = HashSet::new();
    // Retain templates resolved dynamically by the initial render as a fallback.
    let mut loaded: HashSet<_> = env.templates().map(|(name, _)| name.to_owned()).collect();
    let rendered = loaded.clone();
    let mut pending = vec![(
        CURRENT_TEMPLATE_NAME.to_owned(),
        BTreeSet::new(),
        BTreeSet::new(),
    )];
    let mut visited = HashSet::new();
    loop {
        let (name, mut overridden, descendants) = if let Some(item) = pending.pop() {
            // A template reached through a chain may also have been rendered on
            // its own through a computed name, so keep it for the fallback then.
            if !include_rendered_templates {
                loaded.remove(&item.0);
            }
            item
        } else if let Some(name) = loaded.iter().next().cloned() {
            loaded.remove(&name);
            (name, BTreeSet::new(), BTreeSet::new())
        } else {
            break;
        };
        // A shared base can be reached with different overrides in each include.
        // The same base can be reached with the same overrides but different
        // descendant block definitions, which change which nested blocks are kept.
        if !visited.insert((name.clone(), overridden.clone(), descendants.clone())) {
            continue;
        }
        let template = match env.get_template(&name) {
            Ok(template) => template,
            // Rendering checks required dependencies. A reference here may
            // also be in an untaken branch or use "ignore missing".
            Err(err) if err.kind() == minijinja::ErrorKind::TemplateNotFound => continue,
            // A template that rendering never loaded (for example an include in
            // an untaken branch) must not make discovery fail if it is invalid.
            Err(_) if !rendered.contains(&name) => continue,
            Err(err) => return Err(err.into()),
        };
        let source = active_template_source(
            template.source(),
            &mut overridden,
            &descendants,
            &mut pending,
        );
        if source == template.source() {
            variables.extend(template.undeclared_variables(true));
        } else {
            let analysis = Environment::new();
            variables.extend(
                analysis
                    .template_from_str(&source)?
                    .undeclared_variables(true),
            );
        }
    }
    Ok(variables)
}

fn active_template_source(
    source: &str,
    overridden: &mut BTreeSet<String>,
    descendants: &BTreeSet<String>,
    dependencies: &mut Vec<(String, BTreeSet<String>, BTreeSet<String>)>,
) -> String {
    // Skip comments and raw regions, and consume quoted strings as units so
    // tag delimiters inside expressions cannot change the block structure.
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?sx)
                \{\#.*?\#\}
                | \{%[-+]?\s*raw\s*[-+]?%\}.*?\{%[-+]?\s*endraw\s*[-+]?%\}
                | \{(?:%|\{) ((?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^"'])*?) (?:%\}|\}\})"#,
        )
        .unwrap()
    });
    static SUPER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|(\bsuper\b)"#).unwrap()
    });
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?x)^(extends|include|import|from)\s*("[^"]*"|'[^']*')
                (?:\s+(?:as|import|ignore|with|without)\b|\s*$)"#,
        )
        .unwrap()
    });

    let mut parents = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    let mut defined = descendants.clone();
    // Depths of blocks that were kept inside a skipped overridden block because a
    // descendant reached them through super().
    let mut kept_in_skipped: Vec<usize> = Vec::new();
    let mut skipped = None;
    let mut active = String::new();
    let mut start = 0;
    for captures in TAG.captures_iter(source) {
        let Some(body) = captures.get(1) else {
            continue;
        };
        let tag = captures.get(0).unwrap();
        let body = body.as_str().trim_matches(['-', '+']).trim();
        if tag.as_str().starts_with("{%") {
            let mut words = body.split_whitespace();
            match words.next() {
                Some("block") => {
                    let name = words.next().unwrap();
                    defined.insert(name.to_owned());
                    if let Some(depth) = skipped {
                        // A nested block inside a replaced block can still render
                        // when a descendant defines it and calls super(). Keep it
                        // unless a descendant replaced it without super().
                        if kept_in_skipped.last().is_none_or(|&kept| kept <= depth)
                            && descendants.contains(name)
                            && !overridden.contains(name)
                        {
                            active.push(' ');
                            active.push_str(tag.as_str());
                            start = tag.end();
                            kept_in_skipped.push(blocks.len());
                        }
                    } else if !overridden.insert(name.to_owned()) {
                        active.push_str(
                            source
                                .get(start..tag.start())
                                .expect("ordered tag boundaries"),
                        );
                        skipped = Some(blocks.len());
                    }
                    blocks.push(name.to_owned());
                    continue;
                }
                Some("endblock") => {
                    blocks.pop();
                    if skipped.is_some() && kept_in_skipped.last() == Some(&blocks.len()) {
                        kept_in_skipped.pop();
                        active.push_str(
                            source
                                .get(start..tag.end())
                                .expect("ordered tag boundaries"),
                        );
                        active.push(' ');
                        start = tag.end();
                    }
                    if skipped == Some(blocks.len()) {
                        start = tag.end();
                        skipped = None;
                        active.push(' ');
                    }
                    continue;
                }
                _ => {}
            }
            if skipped.is_some() && kept_in_skipped.is_empty() {
                continue;
            }
            if let Some(reference) = REFERENCE.captures(body) {
                let literal = &reference[2];
                let name = literal
                    .get(1..literal.len() - 1)
                    .expect("quoted template name")
                    .to_owned();
                if &reference[1] == "extends" {
                    parents.push(name);
                } else {
                    // Includes and imports have their own block namespaces.
                    dependencies.push((name, BTreeSet::new(), BTreeSet::new()));
                }
            }
        }
        if (skipped.is_none() || !kept_in_skipped.is_empty())
            && SUPER
                .captures_iter(body)
                .any(|capture| capture.get(1).is_some())
        {
            if let Some(name) = blocks.last() {
                overridden.remove(name);
            }
        }
    }
    active.push_str(source.get(start..).expect("end of block tag"));
    dependencies.extend(
        parents
            .into_iter()
            .map(|name| (name, overridden.clone(), defined.clone())),
    );
    active
}

// A dependency tag whose template name is not a plain string literal cannot be
// resolved statically; rendering still loads whatever it resolves to.
fn has_dynamic_dependency(env: &Environment<'_>) -> bool {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?sx)
                \{\#.*?\#\}
                | \{%[-+]?\s*raw\s*[-+]?%\}.*?\{%[-+]?\s*endraw\s*[-+]?%\}
                | \{% ((?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^"'])*?) %\}"#,
        )
        .unwrap()
    });
    static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?x)^(extends|include|import|from)\s*("[^"]*"|'[^']*')
                (?:\s+(?:as|import|ignore|with|without)\b|\s*$)"#,
        )
        .unwrap()
    });
    static KEYWORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(extends|include|import|from)\b").unwrap());
    env.templates().any(|(_, template)| {
        TAG.captures_iter(template.source()).any(|captures| {
            let Some(body) = captures.get(1) else {
                return false;
            };
            let body = body.as_str().trim_matches(['-', '+']).trim();
            KEYWORD.is_match(body) && !LITERAL.is_match(body)
        })
    })
}

fn uses_template_inheritance(content: &str) -> bool {
    let re = Regex::new(r"\{%-?\s*(extends|include)").unwrap();
    re.is_match(content)
}

pub fn parse_recipe_content(
    content: &str,
    recipe_dir: Option<String>,
) -> Result<(Recipe, HashSet<String>)> {
    let parsed = parse_recipe_template(content, recipe_dir)?;
    Ok((parsed.recipe, parsed.template_variables))
}

fn prepare_recipe_template_with_environment(
    content: &str,
    recipe_dir: Option<String>,
) -> Result<(String, HashSet<String>, Environment<'static>)> {
    let preprocessed_content = preprocess_template_variables(content)?;
    let env = add_template_in_env(
        &preprocessed_content,
        recipe_dir,
        UndefinedBehavior::Lenient,
    )?;
    let template = env.get_template(CURRENT_TEMPLATE_NAME)?;
    let rendered = template.render(())?;
    let inheritance = uses_template_inheritance(&preprocessed_content);
    static DEPENDENCY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{%[-+]?\s*(extends|include|import|from)\b").unwrap());
    let template_variables = if inheritance || DEPENDENCY.is_match(&preprocessed_content) {
        // Keep dependencies from untaken branches out of the validated render cache.
        // Templates reached through a computed name (for example a dynamic include)
        // are only known from rendering, so keep every template rendering loaded.
        discover_template_variables(env.clone(), has_dynamic_dependency(&env))?
    } else {
        template.undeclared_variables(true)
    };
    let recipe_content = if inheritance {
        rendered
    } else {
        preprocessed_content
    };
    Ok((recipe_content, template_variables, env))
}

pub(crate) fn prepare_recipe_template(
    content: &str,
    recipe_dir: Option<String>,
) -> Result<(String, HashSet<String>)> {
    let (recipe_content, template_variables, _) =
        prepare_recipe_template_with_environment(content, recipe_dir)?;
    Ok((recipe_content, template_variables))
}

pub(crate) fn parse_recipe_template(
    content: &str,
    recipe_dir: Option<String>,
) -> Result<ParsedRecipeTemplate> {
    let (recipe_content, template_variables, environment) =
        prepare_recipe_template_with_environment(content, recipe_dir)?;
    let recipe = Recipe::from_content(&recipe_content)?;
    Ok(ParsedRecipeTemplate {
        recipe,
        template_variables,
        environment,
    })
}

#[cfg(test)]
mod tests {
    mod parse_recipe_content_tests {
        use crate::recipe::{validate_recipe::validate_recipe_template_from_content, Recipe};

        #[test]
        fn inherited_recipe_tracks_super_and_included_variables() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("base.yaml"),
                "{% block details %}{{ reviewer }}{% endblock %}",
            )
            .unwrap();
            std::fs::write(dir.path().join("notes.txt"), "{{ notes }}").unwrap();
            let child = r#"{% extends "base.yaml" %}
{% block details %}{{ super() }} {% include "notes.txt" %}{% endblock %}"#;
            let (_, variables) = super::super::prepare_recipe_template(
                child,
                Some(dir.path().display().to_string()),
            )
            .unwrap();
            assert_eq!(variables, ["reviewer".into(), "notes".into()].into());
        }

        #[test]
        fn inherited_conditional_parameters_validate() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("base.yaml"),
                r#"version: 1.0.0
title: Conditional
description: Conditional instructions
instructions: |
  Start {% block details %}{% if enabled %}{{ target }}{% endif %}{% endblock %}
parameters:
- key: enabled
  input_type: string
  requirement: required
  description: Enable details
- key: target
  input_type: string
  requirement: required
  description: Target
"#,
            )
            .unwrap();
            let child = "{% extends \"base.yaml\" %}\nplain";
            validate_recipe_template_from_content(child, Some(dir.path().display().to_string()))
                .unwrap();
        }

        #[test]
        fn imports_contribute_parameters_without_rendering_recipe_content() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("values.j2"), "{% set greeting = name %}").unwrap();
            let recipe_dir = Some(dir.path().display().to_string());
            for context in ["", " with context", " without context"] {
                for (statement, expression) in [
                    (r#"import "values.j2" as values"#, "values.greeting"),
                    (r#"from "values.j2" import greeting"#, "greeting"),
                ] {
                    let content = format!(
                        r#"version: 1.0.0
title: Greeting
description: Greet someone
instructions: |
  {{% {statement}{context} %}}Hello {{{{ {expression} }}}}
parameters:
- key: name
  input_type: string
  requirement: required
  description: Name
"#
                    );
                    validate_recipe_template_from_content(&content, recipe_dir.clone()).unwrap();
                    let (prepared, variables) =
                        super::super::prepare_recipe_template(&content, recipe_dir.clone())
                            .unwrap();
                    assert_eq!(prepared, content);
                    assert_eq!(variables, ["name".into()].into());
                }
            }
            let (_, variables) = super::super::prepare_recipe_template(
                r#"{% import "values.j2" as values %}{{ greeting }}"#,
                recipe_dir,
            )
            .unwrap();
            assert_eq!(variables, ["name".into(), "greeting".into()].into());
        }

        #[test]
        fn inherited_loops_and_conditionals_track_all_branches_and_respect_scope() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("base"),
                r#"{% block details %}
{% for item in items %}{{ item }}{{ target }}{% else %}{{ empty }}{% endfor %}
{% if true %}{{ first }}{% elif other %}{{ second }}{% else %}{{ last }}{% endif %}
{% with local = value %}{{ local if flag else fallback }}{% endwith %}
{% endblock %}"#,
            )
            .unwrap();
            let (_, variables) = super::super::prepare_recipe_template(
                r#"{% extends "base" %}"#,
                Some(dir.path().display().to_string()),
            )
            .unwrap();
            assert_eq!(
                variables,
                [
                    "items", "target", "empty", "first", "other", "second", "last", "value",
                    "flag", "fallback"
                ]
                .map(String::from)
                .into()
            );
        }

        #[test]
        fn multilevel_super_and_nested_dependencies_follow_active_blocks() {
            let dir = tempfile::tempdir().unwrap();
            for (name, source) in [
                ("base", r#"{% block details %}{% if enabled %}{{ target }}{% endif %}{% endblock %}
{%- block replaced -%}
{% if hidden %}{{ unused }}{% endif %}
{% block nested %}{% include "unused" %}{% endblock %}
{%- endblock replaced -%}"#),
                ("middle", r#"{% extends 'base' %}
{% block details %}{% if show %}{{ super() }}{% endif %}{% endblock %}"#),
                ("unused", "{{ excluded }}"),
                ("outer", "{% include 'inner' %}"),
                ("inner", "{% block replaced %}{% from 'values' import greeting %}{{ greeting }}{{ notes }}{% endblock %}"),
                ("values", "{% set greeting = name %}"),
            ] {
                std::fs::write(dir.path().join(name), source).unwrap();
            }
            let child = r#"{% extends "middle" %}
{% block details %}{{ super() }}{% endblock %}
{% block replaced %}
{# {{ super() }} {% endblock %} #}
{% raw %}{{ super() }}{% endblock %}{% endraw %}
{{ "super() {% endblock %}" }}
{% if visible %}{% include "outer" %}{% endif %}
{% endblock %}"#;
            let (_, variables) = super::super::prepare_recipe_template(
                child,
                Some(dir.path().display().to_string()),
            )
            .unwrap();
            assert_eq!(
                variables,
                ["show", "enabled", "target", "visible", "notes", "name"]
                    .map(String::from)
                    .into()
            );
        }

        #[test]
        fn includes_can_share_a_base_with_different_overrides() {
            let dir = tempfile::tempdir().unwrap();
            for (name, source) in [
                ("base", "{% block details %}{{ original }}{% endblock %}"),
                ("first", "{% extends 'base' %}"),
                (
                    "second",
                    "{% extends 'base' %}{% block details %}{{ replacement }}{% endblock %}",
                ),
            ] {
                std::fs::write(dir.path().join(name), source).unwrap();
            }
            let (_, variables) = super::super::prepare_recipe_template(
                "{% include 'first' %}{% include 'second' %}",
                Some(dir.path().display().to_string()),
            )
            .unwrap();
            assert_eq!(variables, ["original".into(), "replacement".into()].into());
        }

        #[test]
        fn invalid_templates_rendering_never_loaded_keep_pre_pr_behaviour() {
            let dir = tempfile::tempdir().unwrap();
            let recipe_dir = Some(dir.path().display().to_string());
            std::fs::write(dir.path().join("bad"), "{% if unfinished %}").unwrap();
            // An include in an untaken branch is never loaded, so its syntax error
            // is not reported, as before #13971.
            for content in [
                "{% if enabled %}{% include 'bad' %}{% endif %}",
                "{% if enabled %}{% import 'bad' as b %}{% endif %}",
            ] {
                let (_, variables) =
                    super::super::prepare_recipe_template(content, recipe_dir.clone()).unwrap();
                assert_eq!(variables, ["enabled".into()].into());
            }
            // "ignore missing" only ignores missing templates: rendering loads an
            // existing invalid template and reports its syntax error.
            for content in ["{% include 'bad' ignore missing %}", "{% include 'bad' %}"] {
                let error =
                    super::super::prepare_recipe_template(content, recipe_dir.clone()).unwrap_err();
                assert_eq!(
                    error.downcast_ref::<minijinja::Error>().unwrap().kind(),
                    minijinja::ErrorKind::SyntaxError
                );
            }
        }

        #[test]
        fn overridden_block_drops_parent_parameter() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("base.yaml"),
                r#"version: 1.0.0
title: Local handoff
description: Edit the maintenance guide.
instructions: |
  {% block details %}Ask {{ reviewer }} for notes.{% endblock %}
# {% block decls %}
parameters:
- key: reviewer
  input_type: string
  requirement: required
  description: Documentation field
# {% endblock %}
"#,
            )
            .unwrap();
            let recipe_dir = Some(dir.path().display().to_string());
            let child = r#"{% extends "base.yaml" %}
{% block details %}Publish the maintenance guide.{% endblock %}"#;
            let content = format!("{child}\n{{% block decls %}}{{% endblock %}}");
            let recipe =
                validate_recipe_template_from_content(&content, recipe_dir.clone()).unwrap();
            assert_eq!(
                recipe.instructions.unwrap().trim(),
                "Publish the maintenance guide."
            );

            let error = validate_recipe_template_from_content(child, recipe_dir).unwrap_err();
            assert!(error
                .to_string()
                .contains("Unnecessary parameter definitions: reviewer"));
        }

        #[test]
        fn preserves_empty_string_json_in_instruction_block_scalar() {
            let content = r#"version: 1.0.0
title: Empty string example
description: Empty string example
instructions: |
  Return this JSON unchanged:
  {"value": ""}
  Example: ""
"#;

            let expected = Recipe::from_content(content).unwrap();
            let recipe = validate_recipe_template_from_content(content, None).unwrap();

            assert_eq!(recipe.instructions, expected.instructions);
        }

        #[test]
        fn preserves_empty_string_in_bare_sequence_block_scalar() {
            let content = r#"version: 1.0.0
title: Activity empty string example
description: Activity empty string example
instructions: Keep activities unchanged
activities:
  - |
    value: ""
"#;

            let expected = Recipe::from_content(content).unwrap();
            let recipe = validate_recipe_template_from_content(content, None).unwrap();

            assert_eq!(recipe.activities, expected.activities);
        }

        #[test]
        fn preserves_empty_strings_in_multiline_quoted_instructions() {
            let single_quoted = r#"version: 1.0.0
title: Single quoted empty string example
description: Single quoted empty string example
instructions: 'Return:
  value: ""
  done'
"#;
            let double_quoted = r#"version: 1.0.0
title: Double quoted empty string example
description: Double quoted empty string example
instructions: "Return:
  value: \"\"
  done"
"#;

            for content in [single_quoted, double_quoted] {
                let expected = Recipe::from_content(content).unwrap();
                let recipe = validate_recipe_template_from_content(content, None).unwrap();

                assert_eq!(recipe.instructions, expected.instructions);
            }
        }

        #[test]
        fn nested_block_reached_through_super_keeps_parent_parameters() {
            let dir = tempfile::tempdir().unwrap();
            let recipe_dir = Some(dir.path().display().to_string());
            std::fs::write(
                dir.path().join("base"),
                "version: 1.0.0\ntitle: t\ndescription: d\ninstructions: |\n  {% block outer %}A{% block inner %}{{ target }}{% endblock %}{% endblock %}\nparameters:\n- key: target\n  input_type: string\n  requirement: required\n  description: t\n",
            )
            .unwrap();
            let (_, variables) = super::super::prepare_recipe_template(
                "{% extends 'base' %}{% block outer %}{% block inner %}{{ super() }}{% endblock %}{% endblock %}",
                recipe_dir.clone(),
            )
            .unwrap();
            assert!(variables.contains("target"), "{variables:?}");

            // Three levels: the grandchild reaches the base's nested block through
            // the middle template's super().
            std::fs::write(
                dir.path().join("gp"),
                "{% block outer %}{% block mid %}{% block inner %}{{ deep }}{% endblock %}{% endblock %}{% endblock %}",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("mid"),
                "{% extends 'gp' %}{% block outer %}{% block mid %}{% block inner %}{{ super() }}{% endblock %}{% endblock %}{% endblock %}",
            )
            .unwrap();
            let (_, variables) = super::super::prepare_recipe_template(
                "{% extends 'mid' %}{% block outer %}{% block mid %}{% block inner %}{{ super() }}{% endblock %}{% endblock %}{% endblock %}",
                recipe_dir,
            )
            .unwrap();
            assert!(variables.contains("deep"), "{variables:?}");
        }

        #[test]
        fn nested_block_overridden_without_super_stays_excluded() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("base"),
                "{% block outer %}A{% block inner %}{{ target }}{% endblock %}{% endblock %}",
            )
            .unwrap();
            let (_, variables) = super::super::prepare_recipe_template(
                "{% extends 'base' %}{% block outer %}{% block inner %}{{ replacement }}{% endblock %}{% endblock %}",
                Some(dir.path().display().to_string()),
            )
            .unwrap();
            assert_eq!(variables, ["replacement".into()].into());
        }

        #[test]
        fn dynamic_include_keeps_parameters_of_templates_rendering_loaded() {
            let dir = tempfile::tempdir().unwrap();
            let recipe_dir = Some(dir.path().display().to_string());
            std::fs::write(
                dir.path().join("base"),
                "{% block b %}{{ target }}{% endblock %}",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("child"),
                "{% extends 'base' %}{% block b %}{{ replacement }}{% endblock %}",
            )
            .unwrap();
            for content in [
                "{% set common = 'base' %}{% include common %}{% include 'child' %}",
                "{% include 'child' %}{% set common = 'base' %}{% include common %}",
                "{% include ['missing', 'base'] %}{% include 'child' %}",
            ] {
                let (_, variables) =
                    super::super::prepare_recipe_template(content, recipe_dir.clone()).unwrap();
                assert!(variables.contains("target"), "{content}: {variables:?}");
                assert!(
                    variables.contains("replacement"),
                    "{content}: {variables:?}"
                );
            }
        }

        #[test]
        fn whitespace_preserving_dependency_tags_are_followed() {
            let dir = tempfile::tempdir().unwrap();
            let recipe_dir = Some(dir.path().display().to_string());
            std::fs::write(dir.path().join("notes.txt"), "{{ note }}").unwrap();
            std::fs::write(
                dir.path().join("base"),
                "{% block b %}{{ target }}{% endblock %}",
            )
            .unwrap();
            std::fs::write(dir.path().join("values.j2"), "{% set greeting = name %}").unwrap();
            for (content, expected) in [
                ("{%+ include 'notes.txt' %}", "note"),
                ("{%+ include 'notes.txt' -%}", "note"),
                ("{%+ extends 'base' %}", "target"),
                ("{%+ import 'values.j2' as values %}", "name"),
                ("{%+ from 'values.j2' import greeting %}", "name"),
            ] {
                let (prepared, variables) =
                    super::super::prepare_recipe_template(content, recipe_dir.clone()).unwrap();
                assert!(variables.contains(expected), "{content}: {variables:?}");
                // As before the PR, "{%+" does not switch the recipe content to
                // the rendered form.
                assert_eq!(prepared, content);
            }
        }

        #[test]
        fn shared_base_keeps_nested_block_reached_through_super_in_any_include() {
            let dir = tempfile::tempdir().unwrap();
            for (name, source) in [
                (
                    "base",
                    "{% block outer %}A{% block inner %}{{ target }}{% endblock %}B{% endblock %}",
                ),
                (
                    "c1",
                    "{% extends 'base' %}{% block outer %}{% block inner %}{{ super() }}{% endblock %}{% endblock %}",
                ),
                ("c2", "{% extends 'base' %}{% block outer %}X{% endblock %}"),
                ("wrapper", "{% include 'c1' %}"),
            ] {
                std::fs::write(dir.path().join(name), source).unwrap();
            }
            for content in [
                "{% include 'c1' %}{% include 'c2' %}",
                "{% include 'c2' %}{% include 'c1' %}",
                "{% include 'wrapper' %}{% include 'c2' %}",
                "{% include 'c2' %}{% include 'wrapper' %}",
            ] {
                let (_, variables) = super::super::prepare_recipe_template(
                    content,
                    Some(dir.path().display().to_string()),
                )
                .unwrap();
                assert!(variables.contains("target"), "{content}: {variables:?}");
            }
        }

        #[test]
        fn grouped_super_calls_keep_parent_block_parameters() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("base"),
                "{% block details %}P{{ target }}{% endblock %}",
            )
            .unwrap();
            for content in [
                "{% extends 'base' %}{% block details %}{{ (super)() }}{% endblock %}",
                "{% extends 'base' %}{% block details %}{{ ( super )() }}{% endblock %}",
                "{% extends 'base' %}{% block details %}{{ super() }}{% endblock %}",
            ] {
                let (_, variables) = super::super::prepare_recipe_template(
                    content,
                    Some(dir.path().display().to_string()),
                )
                .unwrap();
                assert!(variables.contains("target"), "{content}: {variables:?}");
            }
            // Mentions of super() in strings, comments and raw sections do not
            // use the parent block, which stays excluded.
            for content in [
                "{% extends 'base' %}{% block details %}{{ 'super()' }}{% endblock %}",
                "{% extends 'base' %}{% block details %}{# super() #}X{% endblock %}",
                "{% extends 'base' %}{% block details %}{% raw %}{{ super() }}{% endraw %}{% endblock %}",
                "{% extends 'base' %}{% block details %}X{% endblock %}",
            ] {
                let (_, variables) = super::super::prepare_recipe_template(
                    content,
                    Some(dir.path().display().to_string()),
                )
                .unwrap();
                assert!(!variables.contains("target"), "{content}: {variables:?}");
            }
        }
    }

    mod template_loader_tests {
        use std::{collections::HashMap, fs};

        use crate::recipe::{
            template_recipe::render_recipe_content_with_params, BUILT_IN_RECIPE_DIR_PARAM,
        };

        fn render(content: &str, recipe_dir: &std::path::Path) -> anyhow::Result<String> {
            let params = HashMap::from([(
                BUILT_IN_RECIPE_DIR_PARAM.to_string(),
                recipe_dir.display().to_string(),
            )]);
            render_recipe_content_with_params(content, &params)
        }

        #[test]
        fn rejects_absolute_template_paths() {
            let temp_dir = tempfile::tempdir().unwrap();
            let recipe_dir = temp_dir.path().join("recipe");
            let secret = temp_dir.path().join("secret.txt");
            fs::create_dir(&recipe_dir).unwrap();
            fs::write(&secret, "secret").unwrap();

            let content = format!(r#"{{% include "{}" %}}"#, secret.display());

            assert!(render(&content, &recipe_dir).is_err());
        }

        #[test]
        fn rejects_parent_directory_traversal() {
            let temp_dir = tempfile::tempdir().unwrap();
            let recipe_dir = temp_dir.path().join("recipe");
            fs::create_dir(&recipe_dir).unwrap();
            fs::write(temp_dir.path().join("secret.txt"), "secret").unwrap();

            assert!(render(r#"{% include "../secret.txt" %}"#, &recipe_dir).is_err());
        }

        #[cfg(unix)]
        #[test]
        fn rejects_symlinks_outside_recipe_directory() {
            use std::os::unix::fs::symlink;

            let temp_dir = tempfile::tempdir().unwrap();
            let recipe_dir = temp_dir.path().join("recipe");
            let outside_dir = temp_dir.path().join("outside");
            fs::create_dir(&recipe_dir).unwrap();
            fs::create_dir(&outside_dir).unwrap();
            fs::write(outside_dir.join("secret.txt"), "secret").unwrap();
            symlink(&outside_dir, recipe_dir.join("linked")).unwrap();

            assert!(render(r#"{% include "linked/secret.txt" %}"#, &recipe_dir).is_err());
        }

        #[test]
        fn renders_nested_templates_within_recipe_directory() {
            let temp_dir = tempfile::tempdir().unwrap();
            let recipe_dir = temp_dir.path().join("recipe");
            let nested_dir = recipe_dir.join("nested");
            fs::create_dir_all(&nested_dir).unwrap();
            fs::write(nested_dir.join("partial.txt"), "nested content").unwrap();

            let rendered = render(r#"{% include "nested/partial.txt" %}"#, &recipe_dir).unwrap();

            assert_eq!(rendered, "nested content");
        }
    }

    mod render_content_with_params_tests {
        use std::collections::HashMap;

        use crate::recipe::template_recipe::render_recipe_content_with_params;

        #[test]
        fn test_render_content_with_params() {
            // Test basic parameter substitution
            let content = "Hello {{ name }}!";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("name".to_string(), "World".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello World!");

            // Test empty parameter substitution
            let content = "Hello {{ empty }}!";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("empty".to_string(), "".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello !");

            // Test multiple parameters
            let content = "{{ greeting }} {{ name }}!";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("greeting".to_string(), "Hi".to_string()),
                ("name".to_string(), "Alice".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hi Alice!");

            // Test missing parameter results in error
            let content = "Hello {{ missing }}!";
            let params = HashMap::from([("recipe_dir".to_string(), "some_dir".to_string())]);
            let err = render_recipe_content_with_params(content, &params).unwrap_err();
            let error_msg = err.to_string();
            assert!(error_msg.contains("Failed to render the recipe"));

            // Test invalid template syntax results in error
            let content = "Hello {{ unclosed";
            let params = HashMap::from([("recipe_dir".to_string(), "some_dir".to_string())]);
            let err = render_recipe_content_with_params(content, &params).unwrap_err();
            assert!(err.to_string().contains("unexpected end of input"));
        }

        #[test]
        fn test_builtin_filters_are_registered() {
            // Regression test for #11301: minijinja's `builtins` feature (where
            // indent/upper/trim/etc. live) was dropped from Cargo.toml, so every
            // documented recipe filter except safe/escape/e failed as "unknown filter".
            let content = "{{ raw_data | indent(2) }}";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("raw_data".to_string(), "line one\nline two".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "line one\n  line two");

            let content = "{{ raw_data | upper }} / {{ raw_data | trim }}";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("raw_data".to_string(), "  hi  ".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "  HI   / hi");
        }

        #[test]
        fn test_render_content_with_spaced_variables() {
            let content = "Hello {{hf model org}}_{{hf model name}}!";
            let params = HashMap::from([("recipe_dir".to_string(), "some_dir".to_string())]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello {{hf model org}}_{{hf model name}}!");

            let content = "Hello {{hf model org}_{hf model name}}!";
            let params = HashMap::from([("recipe_dir".to_string(), "some_dir".to_string())]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello {{hf model org}_{hf model name}}!");

            let content = "Hello {{valid_var}}!";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("valid_var".to_string(), "World".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello World!");

            let content = "{{valid_var}} and {{invalid var}}";
            let params = HashMap::from([
                ("recipe_dir".to_string(), "some_dir".to_string()),
                ("valid_var".to_string(), "Hello".to_string()),
            ]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "Hello and {{invalid var}}");
        }

        #[test]
        fn test_empty_prompt() {
            let content = r#"
prompt: ""
name: "Simple Recipe"
description: "A test recipe"
"#;
            let params = HashMap::from([("recipe_dir".to_string(), "test_dir".to_string())]);
            let result = render_recipe_content_with_params(content, &params).unwrap();

            assert!(result.contains("prompt: ''"));
            assert!(!result.contains(r#"prompt: "\"\"""#)); // Should not contain escaped quotes

            assert!(result.contains(r#"name: "Simple Recipe""#));
        }

        #[test]
        fn test_jinja_escape_syntax() {
            let content = r#"{{'{{param_key}}'}}"#;
            let params = HashMap::from([("recipe_dir".to_string(), "test_dir".to_string())]);
            let result = render_recipe_content_with_params(content, &params).unwrap();
            assert_eq!(result, "{{param_key}}");
        }
    }
}
