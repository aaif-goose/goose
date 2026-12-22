use crate::recipe::read_recipe_file_content::read_parameter_file_content;
use crate::recipe::validate_recipe::validate_recipe_template;
use crate::recipe::{
    Recipe, RecipeParameter, RecipeParameterInputType, RecipeParameterRequirement,
    BUILT_IN_RECIPE_DIR_PARAM,
};
use anyhow::Result;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum RecipeError {
    #[error("Missing required parameters: {parameters:?}")]
    MissingParams { parameters: Vec<String> },
    #[error("Invalid recipe: {source}")]
    Invalid { source: anyhow::Error },
}

fn render_recipe_template<F>(
    recipe_content: String,
    recipe_dir: &Path,
    params: Vec<(String, String)>,
    user_prompt_fn: Option<F>,
) -> Result<(Option<Recipe>, Vec<String>)>
where
    F: Fn(&str, &str) -> Result<String, anyhow::Error>,
{
    let recipe_dir_str = recipe_dir.display().to_string();

    let validated_recipe = validate_recipe_template(&recipe_content, Some(recipe_dir_str.clone()))?;
    let recipe_parameters = validated_recipe.recipe().parameters.clone();

    let (params_for_template, missing_params) =
        apply_values_to_parameters(&params, recipe_parameters, &recipe_dir_str, user_prompt_fn)?;

    let rendered_recipe = if missing_params.is_empty() {
        Some(validated_recipe.render(&params_for_template)?)
    } else {
        None
    };

    Ok((rendered_recipe, missing_params))
}

pub fn build_recipe_from_template<F>(
    recipe_content: String,
    recipe_dir: &Path,
    params: Vec<(String, String)>,
    user_prompt_fn: Option<F>,
) -> Result<Recipe, RecipeError>
where
    F: Fn(&str, &str) -> Result<String, anyhow::Error>,
{
    let (rendered_recipe, missing_params) =
        render_recipe_template(recipe_content, recipe_dir, params.clone(), user_prompt_fn)
            .map_err(|source| RecipeError::Invalid { source })?;

    let Some(mut recipe) = rendered_recipe else {
        return Err(RecipeError::MissingParams {
            parameters: missing_params,
        });
    };

    if let Some(ref mut sub_recipes) = recipe.sub_recipes {
        for sub_recipe in sub_recipes {
            sub_recipe.path = resolve_sub_recipe_path(&sub_recipe.path, recipe_dir)?;
        }
    }

    Ok(recipe)
}

/// Builds a recipe whose parameters can come from the model or from files the shell can write.
/// Values are rendered into the YAML as they are, so one can close a string and add an extension.
/// goose starts extensions and retry commands outside the launcher: with a sandbox asked for, they
/// have to be the same with those values as with inert ones.
pub(crate) fn build_recipe_with_untrusted_params(
    recipe_content: String,
    recipe_dir: &Path,
    params: Vec<(String, String)>,
    params_are_trusted: bool,
) -> Result<Recipe, RecipeError> {
    let recipe = build_recipe_from_template(
        recipe_content.clone(),
        recipe_dir,
        params.clone(),
        None::<fn(&str, &str) -> Result<String>>,
    )?;
    if crate::sandbox::requested() {
        let inert =
            render_with_inert_values(&recipe_content, recipe_dir, params, params_are_trusted);
        if !inert.is_ok_and(|inert| commands_of(&inert) == commands_of(&recipe)) {
            return Err(RecipeError::Invalid {
                source: anyhow::anyhow!(
                    "its parameters change the extensions, sub-recipes or retry commands goose \
                     starts outside the sandbox. While GOOSE_SANDBOX_COMMAND is set, write those \
                     in the recipe itself"
                ),
            });
        }
    }
    Ok(recipe)
}

fn render_with_inert_values(
    recipe_content: &str,
    recipe_dir: &Path,
    params: Vec<(String, String)>,
    params_are_trusted: bool,
) -> Result<Recipe> {
    let recipe_dir_str = recipe_dir.display().to_string();
    let template = validate_recipe_template(recipe_content, Some(recipe_dir_str.clone()))?;
    let declared = template.recipe().parameters.clone().unwrap_or_default();
    let (mut values, _) = apply_values_to_parameters_without_file_expansion(
        &params,
        Some(declared.clone()),
        &recipe_dir_str,
        None::<fn(&str, &str) -> Result<String>>,
    )?;
    for (key, value) in &mut values {
        let param = declared.iter().find(|param| param.key == *key);
        let is_file =
            param.is_some_and(|param| matches!(param.input_type, RecipeParameterInputType::File));
        if is_file {
            *value = unguessable();
        } else if !params_are_trusted
            && key != BUILT_IN_RECIPE_DIR_PARAM
            && params.iter().any(|(given, _)| given == key)
        {
            *value = inert_value(param, value);
        }
    }
    let mut recipe = template.render(&values)?;
    for sub_recipe in recipe.sub_recipes.iter_mut().flatten() {
        sub_recipe.path = resolve_sub_recipe_path(&sub_recipe.path, recipe_dir)?;
    }
    Ok(recipe)
}

/// A value of the same YAML type that can't add structure and isn't the one given, which could
/// name a file the model wrote. One the recipe's author chose (a `select` option, the default, the
/// two of a `boolean`) is kept: a template can choose between its own blocks with it.
fn inert_value(param: Option<&RecipeParameter>, value: &str) -> String {
    let authors = param.is_some_and(|param| {
        param.default.as_deref() == Some(value)
            || match param.input_type {
                RecipeParameterInputType::Select => {
                    param.options.iter().flatten().any(|option| option == value)
                }
                RecipeParameterInputType::Boolean => matches!(value, "true" | "false"),
                _ => false,
            }
    });
    match value.parse::<f64>() {
        _ if authors => value.to_string(),
        Ok(1.0) => "2".to_string(),
        Ok(_) => "1".to_string(),
        Err(_) => unguessable(),
    }
}

fn unguessable() -> String {
    format!("x{}", uuid::Uuid::new_v4().simple())
}

/// What goose starts from a recipe outside the launcher.
fn commands_of(recipe: &Recipe) -> serde_json::Value {
    let sub_recipes: Vec<_> = recipe
        .sub_recipes
        .iter()
        .flatten()
        .map(|sub_recipe| (&sub_recipe.name, &sub_recipe.path))
        .collect();
    serde_json::json!({
        "extensions": recipe.extensions,
        "sub_recipes": sub_recipes,
        "retry": recipe.retry,
    })
}

pub fn apply_values_to_parameters<F>(
    user_params: &[(String, String)],
    recipe_parameters: Option<Vec<RecipeParameter>>,
    recipe_dir: &str,
    user_prompt_fn: Option<F>,
) -> Result<(HashMap<String, String>, Vec<String>)>
where
    F: Fn(&str, &str) -> Result<String, anyhow::Error>,
{
    apply_values_to_parameters_with_file_handler(
        user_params,
        recipe_parameters,
        recipe_dir,
        user_prompt_fn,
        |path| read_parameter_file_content(path),
    )
}

pub fn apply_values_to_parameters_without_file_expansion<F>(
    user_params: &[(String, String)],
    recipe_parameters: Option<Vec<RecipeParameter>>,
    recipe_dir: &str,
    user_prompt_fn: Option<F>,
) -> Result<(HashMap<String, String>, Vec<String>)>
where
    F: Fn(&str, &str) -> Result<String, anyhow::Error>,
{
    apply_values_to_parameters_with_file_handler(
        user_params,
        recipe_parameters,
        recipe_dir,
        user_prompt_fn,
        |path| Ok(path.to_string()),
    )
}

fn apply_values_to_parameters_with_file_handler<F, H>(
    user_params: &[(String, String)],
    recipe_parameters: Option<Vec<RecipeParameter>>,
    recipe_dir: &str,
    user_prompt_fn: Option<F>,
    file_handler: H,
) -> Result<(HashMap<String, String>, Vec<String>)>
where
    F: Fn(&str, &str) -> Result<String, anyhow::Error>,
    H: Fn(&str) -> Result<String, anyhow::Error>,
{
    let mut param_map: HashMap<String, String> = user_params.iter().cloned().collect();
    param_map.insert(
        BUILT_IN_RECIPE_DIR_PARAM.to_string(),
        recipe_dir.to_string(),
    );
    let mut missing_params: Vec<String> = Vec::new();
    for param in recipe_parameters.unwrap_or_default() {
        let raw_value = if let Some(v) = param_map.get(&param.key) {
            Some(v.clone())
        } else {
            match (&param.default, &param.requirement) {
                (Some(default), _) => Some(default.clone()),
                (None, RecipeParameterRequirement::UserPrompt) if user_prompt_fn.is_some() => Some(
                    user_prompt_fn.as_ref().unwrap()(&param.key, &param.description)?,
                ),
                _ => None,
            }
        };

        match raw_value {
            Some(value) => {
                let final_value = if matches!(param.input_type, RecipeParameterInputType::File) {
                    file_handler(&value)?
                } else {
                    value
                };
                param_map.insert(param.key.clone(), final_value);
            }
            None => missing_params.push(param.key.clone()),
        }
    }
    Ok((param_map, missing_params))
}

pub fn resolve_sub_recipe_path(
    sub_recipe_path: &str,
    parent_recipe_dir: &Path,
) -> Result<String, RecipeError> {
    let path = if Path::new(sub_recipe_path).is_absolute() {
        Path::new(sub_recipe_path).to_path_buf()
    } else {
        parent_recipe_dir.join(sub_recipe_path)
    };
    if !path.exists() {
        return Err(RecipeError::Invalid {
            source: anyhow::anyhow!("Sub-recipe file does not exist: {}", path.display()),
        });
    }

    let canonical = path.canonicalize().map_err(|e| RecipeError::Invalid {
        source: anyhow::anyhow!(
            "Failed to resolve sub-recipe path {}: {}",
            path.display(),
            e
        ),
    })?;
    Ok(canonical.display().to_string())
}

#[cfg(test)]
mod tests;
