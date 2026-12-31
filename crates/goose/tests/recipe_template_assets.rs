use std::fs;

use anyhow::{bail, Result};
use goose::config::Config;
use goose::recipe::assets::{RecipeAssetAccess, RecipeAssetRequest, RecipeAssets};
use goose::recipe::build_recipe::build_recipe_with_assets;
use goose::recipe::read_recipe_file_content::{read_recipe_file, RecipeFile};

fn pending(file: &RecipeFile, config: &Config) -> Result<RecipeAssetRequest> {
    match file.asset_access(config, None)? {
        RecipeAssetAccess::NeedsApproval(request) => Ok(request),
        RecipeAssetAccess::Approved(_) => bail!("Expected an approval request"),
    }
}

fn approve(
    file: &RecipeFile,
    config: &Config,
    request: &RecipeAssetRequest,
) -> Result<RecipeAssets> {
    match file.asset_access(config, Some(&request.revision))? {
        RecipeAssetAccess::Approved(assets) => Ok(assets),
        RecipeAssetAccess::NeedsApproval(_) => {
            bail!("Expected the current companion list to be approved")
        }
    }
}

fn render(file: &RecipeFile, assets: RecipeAssets) -> Result<String> {
    let recipe = build_recipe_with_assets(
        file.content.clone(),
        Some(&file.parent_dir),
        assets,
        vec![("DETAIL".to_string(), "true".to_string())],
        None::<fn(&str, &str) -> Result<String>>,
    )?;
    Ok(recipe.instructions.unwrap_or_default())
}

#[test]
fn companion_approval_covers_nested_templates_and_is_bound_to_their_contents() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path();
    let config =
        Config::new_with_file_secrets(path.join("config.yaml"), path.join("secrets.yaml"))?;
    let recipe_path = path.join("recipe.yaml");
    let footer_path = path.join("partials/footer.txt");
    fs::write(
        &recipe_path,
        r#"---
template_assets:
  - base.yaml
  - partials/footer.txt
---
{% extends "base.yaml" %}
"#,
    )?;
    fs::write(
        path.join("base.yaml"),
        r#"title: Local recipe
description: Inherits from an approved companion
instructions: |
  Start
  {% if DETAIL %}{% include "partials/footer.txt" %}{% endif %}
parameters:
  - key: DETAIL
    input_type: boolean
    requirement: required
    description: Include the detail
"#,
    )?;
    fs::write(path.join("unrelated.txt"), "dummy unrelated data")?;

    let file = read_recipe_file(&recipe_path)?;
    let request = pending(&file, &config)?;
    assert_eq!(request.paths, ["base.yaml", "partials/footer.txt"]);
    assert!(file.remembered_assets(&config).is_err());

    // Approval is offered while the listed footer is absent. No read is attempted yet.
    fs::create_dir(footer_path.parent().unwrap())?;
    fs::write(&footer_path, "first footer")?;
    let assets = approve(&file, &config, &request)?;
    assert!(render(&file, assets.clone())?.contains("first footer"));

    fs::write(&footer_path, "second footer")?;
    assert!(render(&file, assets)?.contains("first footer"));
    let renewed = pending(&file, &config)?;
    let assets = approve(&file, &config, &renewed)?;
    assert!(render(&file, assets)?.contains("second footer"));

    fs::write(
        &recipe_path,
        file.content.replace("partials/footer.txt", "unrelated.txt"),
    )?;
    let changed = read_recipe_file(&recipe_path)?;
    let changed_request = pending(&changed, &config)?;
    assert_ne!(changed_request.revision, request.revision);
    assert!(matches!(
        changed.asset_access(&config, Some(&request.revision))?,
        RecipeAssetAccess::NeedsApproval(_)
    ));
    Ok(())
}

#[test]
fn an_unlisted_template_and_a_source_less_subrecipe_are_rejected() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(root.path().join("nearby.txt"), "dummy unrelated data")?;
    let content = r#"title: Example
description: Example recipe
instructions: |
  {% include "nearby.txt" %}
"#;
    let file = RecipeFile {
        content: content.to_string(),
        parent_dir: root.path().to_path_buf(),
        file_path: root.path().join("recipe.yaml"),
    };
    let error = render(&file, RecipeAssets::default()).unwrap_err();
    assert!(format!("{error:#}").contains("nearby.txt"));

    let shared = r#"title: Shared
description: A shared recipe
instructions: Do work
sub_recipes:
  - name: child
    path: child.yaml
"#;
    let error = build_recipe_with_assets(
        shared.to_string(),
        None,
        RecipeAssets::default(),
        Vec::new(),
        None::<fn(&str, &str) -> Result<String>>,
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("no local asset directory"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn approval_preserves_the_recipe_directory_boundary() -> Result<()> {
    let root = tempfile::tempdir()?;
    let project = root.path().join("project");
    fs::create_dir(&project)?;
    let config = Config::new_with_file_secrets(
        root.path().join("config.yaml"),
        root.path().join("secrets.yaml"),
    )?;
    let nearby = root.path().join("nearby.txt");
    fs::write(&nearby, "dummy unrelated data")?;
    std::os::unix::fs::symlink(&nearby, project.join("linked.txt"))?;

    let path = project.join("recipe.yaml");
    fs::write(&path, "---\ntemplate_assets: [linked.txt]\n---\n")?;
    let file = read_recipe_file(&path)?;
    let request = pending(&file, &config)?;
    assert!(approve(&file, &config, &request).is_err());

    fs::write(&path, "---\ntemplate_assets: [../nearby.txt]\n---\n")?;
    let rejected = pending(&read_recipe_file(&path)?, &config).unwrap_err();
    assert!(rejected
        .to_string()
        .contains("must stay within the recipe directory"));
    Ok(())
}
