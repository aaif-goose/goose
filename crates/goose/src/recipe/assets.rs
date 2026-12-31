use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{Config, ConfigError};
use crate::recipe::read_recipe_file_content::{read_recipe_file, RecipeFile};
use crate::skills::read_source_file;

const APPROVALS_KEY: &str = "recipe_asset_approvals";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetHeader {
    template_assets: Vec<String>,
}

pub(crate) fn split_asset_header(content: &str) -> Result<(Vec<String>, &str)> {
    let Some((opening, rest)) = content.split_once('\n') else {
        return Ok((Vec::new(), content));
    };
    if opening.trim_end() != "---" || !rest.starts_with("template_assets:") {
        return Ok((Vec::new(), content));
    }
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            let metadata = rest.get(..offset).context("Invalid recipe asset header")?;
            let body = rest
                .get(offset + line.len()..)
                .context("Invalid recipe asset header boundary")?;
            let header: AssetHeader = serde_yaml::from_str(metadata)
                .context("Invalid recipe template_assets declaration")?;
            let mut paths: Vec<String> = header
                .template_assets
                .into_iter()
                .map(|name| relative_asset_path(&name))
                .collect::<Result<_>>()?;
            paths.sort_unstable();
            paths.dedup();
            return Ok((paths, body));
        }
        offset += line.len();
    }
    bail!("Close the template_assets header with a line containing ---")
}

pub(crate) fn relative_asset_path(name: &str) -> Result<String> {
    let path = Path::new(name);
    ensure!(
        !name.contains(['\\', ':'])
            && !name.ends_with('/')
            && path
                .components()
                .all(|component| { matches!(component, Component::Normal(_) | Component::CurDir) }),
        "Recipe asset path must stay within the recipe directory: {name:?}"
    );
    let normalized = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    ensure!(!normalized.is_empty(), "Recipe asset path is empty");
    Ok(normalized)
}

#[derive(Clone, Default)]
pub struct RecipeAssets {
    files: Arc<BTreeMap<String, String>>,
    binding: Option<RecipeAssetBinding>,
    source: Option<std::path::PathBuf>,
}

impl RecipeAssets {
    pub(crate) fn get(&self, name: &str) -> Result<&str> {
        let name = relative_asset_path(name)?;
        self.files.get(&name).map(String::as_str).with_context(|| {
            format!("Recipe asset {name:?} must be declared in template_assets and approved")
        })
    }

    pub(crate) fn binding(&self) -> Option<RecipeAssetBinding> {
        self.binding.clone()
    }

    #[cfg(feature = "scheduler")]
    pub(crate) fn verify_source_contents(&self, content: &str) -> Result<()> {
        if let (Some(binding), Some(source)) = (&self.binding, &self.source) {
            let source = source.to_str().context("Recipe path is not UTF-8")?;
            ensure!(
                binding.revision == recipe_revision(source, content)?,
                "The recipe source has changed since these companions were approved"
            );
        }
        Ok(())
    }

    pub(crate) fn sub_recipe(&self, name: &str) -> Result<RecipeFile> {
        let source = self
            .source
            .as_ref()
            .context("A sub-recipe needs an approved recipe source")?;
        let root = source.parent().context("Recipe source has no directory")?;
        let path = root.join(relative_asset_path(name)?);
        Ok(RecipeFile {
            content: self.get(name)?.to_string(),
            parent_dir: path
                .parent()
                .context("Sub-recipe has no directory")?
                .to_path_buf(),
            file_path: path,
        })
    }

    pub(crate) fn relative_to_root(&self, directory: &Path, name: &str) -> Result<String> {
        let relative = relative_asset_path(name)?;
        let root = self
            .source
            .as_ref()
            .and_then(|source| source.parent())
            .with_context(|| {
                format!("Sub-recipe {name:?} must be declared in template_assets and approved")
            })?;
        let local = directory.strip_prefix(root)?.join(relative);
        relative_asset_path(
            &local
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecipeAssetBinding {
    revision: String,
    contents: String,
}

impl RecipeAssetBinding {
    pub(crate) fn assets(&self, config: &Config) -> Result<RecipeAssets> {
        let approvals = load_approvals(config)?;
        let source = approvals
            .into_iter()
            .find(|(_, approval)| approval.revision == self.revision && approval.contents == self.contents)
            .map(|(source, _)| source)
            .context("The recipe companions have changed. Reopen the parent recipe to approve them again")?;
        let file = read_recipe_file(source)?;
        let assets = file.remembered_assets(config)?;
        ensure!(
            assets.binding.as_ref() == Some(self),
            "The recipe companions have changed. Reopen the parent recipe to approve them again"
        );
        Ok(assets)
    }
}

#[derive(Debug)]
pub struct RecipeAssetRequest {
    pub source: String,
    pub paths: Vec<String>,
    pub revision: String,
}

#[derive(Deserialize, Serialize)]
struct Approval {
    revision: String,
    contents: String,
}

fn load_approvals(config: &Config) -> Result<BTreeMap<String, Approval>> {
    match config.get_param_strict(APPROVALS_KEY) {
        Ok(approvals) => Ok(approvals),
        Err(ConfigError::NotFound(_)) => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

fn recipe_revision(source: &str, content: &str) -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&(source, content))?)))
}

pub enum RecipeAssetAccess {
    Approved(RecipeAssets),
    NeedsApproval(RecipeAssetRequest),
}

impl RecipeFile {
    pub fn declared_assets(&self) -> Result<Vec<String>> {
        split_asset_header(&self.content).map(|(paths, _)| paths)
    }

    pub fn asset_access(
        &self,
        config: &Config,
        approved_revision: Option<&str>,
    ) -> Result<RecipeAssetAccess> {
        let (paths, _) = split_asset_header(&self.content)?;
        if paths.is_empty() {
            return Ok(RecipeAssetAccess::Approved(RecipeAssets::default()));
        }

        let source = self
            .file_path
            .to_str()
            .context("Recipe path is not UTF-8")?;
        let revision = recipe_revision(source, &self.content)?;
        let approvals = load_approvals(config)?;
        let remembered = approvals
            .get(source)
            .filter(|entry| entry.revision == revision);
        let accepted = approved_revision == Some(revision.as_str());
        let request = || {
            RecipeAssetAccess::NeedsApproval(RecipeAssetRequest {
                source: source.to_string(),
                paths: paths.clone(),
                revision: revision.clone(),
            })
        };
        if !accepted && remembered.is_none() {
            return Ok(request());
        }

        let files = paths
            .iter()
            .map(|name| {
                let contents = read_source_file(&self.parent_dir, Path::new(name))
                    .with_context(|| format!("Could not read recipe asset {name:?}"))?;
                Ok((name.clone(), contents))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let contents = URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&files)?));
        if accepted {
            config.update_param(
                APPROVALS_KEY,
                |mut approvals: BTreeMap<String, Approval>| {
                    approvals.insert(
                        source.to_string(),
                        Approval {
                            revision: revision.clone(),
                            contents: contents.clone(),
                        },
                    );
                    approvals
                },
            )?;
        } else if remembered.is_some_and(|entry| entry.contents != contents) {
            return Ok(request());
        }
        Ok(RecipeAssetAccess::Approved(RecipeAssets {
            files: Arc::new(files),
            binding: Some(RecipeAssetBinding { revision, contents }),
            source: Some(self.file_path.clone()),
        }))
    }

    pub fn remembered_assets(&self, config: &Config) -> Result<RecipeAssets> {
        match self.asset_access(config, None)? {
            RecipeAssetAccess::Approved(assets) => Ok(assets),
            RecipeAssetAccess::NeedsApproval(request) => bail!(
                "Open the recipe in goose to approve its companion files: {}",
                request.paths.join(", ")
            ),
        }
    }
}
