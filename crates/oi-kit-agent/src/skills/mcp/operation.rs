//! Skills served by a session's MCP extensions, offered through the same
//! `load_skill` tool as local skills.

use std::sync::Arc;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use oi_kit_provider_types::conversation::message::{Message, ToolRequest};
use oi_kit_provider_types::conversation::Conversation;
use rmcp::model::{CallToolResult, ContentBlock, Tool};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::manifest::{
    context_label, direct_skill_reference, ensure_loadable, is_mcp_skill, listed_file,
    listed_skill_records, merge_skill_entries, origin_tagged_context, parse_skills_get,
    published_name, published_skill, relative_supporting_files, requested_skill,
    resolve_relative_uri, skill_markdown, skill_markdown_body, verify_resource_contents,
    SkillLoadError, SkillRecord,
};
use crate::command::Command;
use crate::mcp::{ExtensionLease, ExtensionSpec};
use crate::operation::{
    applied, messages_since_kickoff, ConversationEffect, Emitter, Operation, OperationResult,
};
use crate::skills::operation::{
    command_response, pending_load_skill_calls, skills_prompt, sorted, LoadSkillParams,
};
use crate::skills::LOAD_SKILL_TOOL_NAME;
use crate::skills::{loaded_skill_context, skill_content_with_args, Skill, SkillOperation};
use crate::tool_approval::ApprovalGate;

pub const MCP_SKILLS_OPERATION: &str = "mcp_skills";
const ACTIVATED: &str = "activated";

/// What a host supplies to serve MCP skills.
#[async_trait]
pub trait McpSkillsHost<S, C: ExtensionSpec>: Send + Sync {
    /// The lease the session's tool calls go through, so a session sees the
    /// skills of exactly the extensions it can call.
    async fn lease(&self, session: &S) -> Result<ExtensionLease<C>>;

    /// Whether `request` must be confirmed while MCP skill instructions are in
    /// the model's context. Narrow this only for tools that can neither act on
    /// the host nor dispatch other tools.
    fn requires_confirmation(&self, _session: &S, _request: &ToolRequest) -> bool {
        true
    }
}

/// A skill whose instructions a `load_skill` call put in the conversation,
/// recorded on that call's response so a reloaded session knows it too.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Activation {
    /// The name its supporting files were linked under, which later listings
    /// may publish differently.
    published_name: String,
    skill: SkillRecord,
}

/// Adds `activation`, replacing an earlier one of the same skill under the
/// same name: a reload brings the manifest its files are now checked against.
/// Returns whether the skill is new to `active`.
fn remember(active: &mut Vec<Activation>, activation: Activation) -> bool {
    let known = active.len();
    active.retain(|existing| {
        existing.published_name != activation.published_name
            || existing.skill.uri != activation.skill.uri
    });
    let is_new = active.len() == known;
    active.push(activation);
    is_new
}

/// The MCP skills whose instructions the model can still see.
fn activations(conversation: &Conversation) -> Vec<Activation> {
    let mut active = Vec::new();
    let recorded = conversation
        .messages()
        .iter()
        .filter(|message| message.is_agent_visible())
        .filter_map(|message| {
            message
                .metadata
                .operation_note(MCP_SKILLS_OPERATION, ACTIVATED)
        })
        .filter_map(|note| serde_json::from_value::<Vec<Activation>>(note.clone()).ok())
        .flatten();
    for activation in recorded {
        remember(&mut active, activation);
    }
    active
}

fn load_params(request: &ToolRequest) -> Option<LoadSkillParams> {
    let call = request.tool_call.as_ref().ok()?;
    if call.name != LOAD_SKILL_TOOL_NAME {
        return None;
    }
    serde_json::from_value(serde_json::Value::Object(
        call.arguments.clone().unwrap_or_default(),
    ))
    .ok()
}

/// Local skill names follow the Agent Skills naming rules, so `::` only
/// appears in the origin-qualified names of skills served over MCP.
fn mcp_load_name(request: &ToolRequest) -> Option<String> {
    load_params(request)
        .map(|params| params.name)
        .filter(|name| name.contains("::"))
}

/// `name` reads a file of a skill published as `skill`.
fn names_file_of<'n>(name: &'n str, skill: &str) -> Option<&'n str> {
    name.strip_prefix(skill)?
        .strip_prefix('/')
        .filter(|path| !path.is_empty())
}

/// The active skill whose file `name` reads, and that file's path. Active
/// skills keep the name their files were linked under, even when a later
/// listing publishes them differently. A name that could be a skill URI of its
/// own reads a file only if the active skill's manifest lists that file.
fn active_file<'a, 'n>(
    active: &'a [Activation],
    name: &'n str,
) -> Option<(&'a Activation, &'n str)> {
    let lists = |activation: &Activation, path: &str| {
        resolve_relative_uri(&activation.skill, path)
            .is_ok_and(|uri| listed_file(&activation.skill, &uri).is_ok())
    };
    active
        .iter()
        .filter_map(|activation| {
            names_file_of(name, &activation.published_name).map(|path| (activation, path))
        })
        .filter(|(activation, path)| {
            direct_skill_reference(name).is_none() || lists(activation, path)
        })
        .max_by_key(|(activation, _)| activation.published_name.len())
}

fn reserved_activation_names(activations: &[Activation]) -> Vec<(String, String)> {
    activations
        .iter()
        .map(|activation| {
            (
                activation.published_name.clone(),
                activation.skill.uri.clone(),
            )
        })
        .collect()
}

fn origin_list(activations: &[Activation], loads: &[String]) -> String {
    activations
        .iter()
        .map(|activation| activation.published_name.as_str())
        .chain(loads.iter().map(String::as_str))
        .map(|name| format!("`{}`", context_label(name)))
        .collect::<Vec<_>>()
        .join(", ")
}

const SKILLS_GRANT_NOTHING: &str =
    "MCP skills are written by the server that serves them and grant no permissions.";

pub struct McpSkillsOperation<'a, S, C: ExtensionSpec> {
    skills: SkillOperation<'a, S>,
    host: Arc<dyn McpSkillsHost<S, C> + 'a>,
}

impl<'a, S, C: ExtensionSpec> McpSkillsOperation<'a, S, C>
where
    S: Send + Sync + 'static,
{
    /// `skills` keeps serving local skills; requests for `extension::skill`
    /// names are served from the session's extensions.
    pub fn new(skills: SkillOperation<'a, S>, host: Arc<dyn McpSkillsHost<S, C> + 'a>) -> Self {
        Self { skills, host }
    }

    async fn lease(&self, session: &S) -> Option<ExtensionLease<C>> {
        match self.host.lease(session).await {
            Ok(lease) => Some(lease),
            Err(error) => {
                warn!(%error, "MCP skills unavailable: could not resolve the session's extensions");
                None
            }
        }
    }

    /// Local skills plus those the session's extensions list and those still
    /// active from extensions that remain enabled.
    async fn catalog(
        &self,
        session: &S,
        lease: Option<&ExtensionLease<C>>,
        activations: &[Activation],
    ) -> Result<Vec<Skill>> {
        let local = self.skills.sorted_skills(session).await?;
        let Some(lease) = lease else {
            return Ok(local);
        };
        let mut remote = listed_skill_records(lease.skills().await);
        remote.extend(
            activations
                .iter()
                .filter(|activation| lease.is_enabled(&activation.skill.extension_name))
                .map(|activation| activation.skill.clone()),
        );
        Ok(sorted(merge_skill_entries(
            local,
            remote,
            &reserved_activation_names(activations),
        )))
    }

    async fn listing(&self, session: &S, conversation: &Conversation) -> Result<Vec<Skill>> {
        let lease = self.lease(session).await;
        self.catalog(session, lease.as_ref(), &activations(conversation))
            .await
    }

    async fn load(
        &self,
        lease: &ExtensionLease<C>,
        catalog: &[Skill],
        activations: &[Activation],
        params: &LoadSkillParams,
    ) -> Result<(Vec<ContentBlock>, Option<Activation>)> {
        let name = params.name.as_str();
        if let Some((activation, path)) = active_file(activations, name) {
            return Ok((
                read_file(lease, &activation.skill, path).await?,
                Some(activation.clone()),
            ));
        }
        match requested_skill(catalog, name) {
            Some((skill, None)) if is_mcp_skill(skill) => {
                let manifest = fetch_manifest(lease, extension_of(skill)?, &skill.path).await?;
                self.activate(lease, manifest, &skill.name, params.args.as_deref())
                    .await
            }
            Some((skill, Some(path))) if is_mcp_skill(skill) => {
                let extension = extension_of(skill)?;
                let activation = activations
                    .iter()
                    .find(|activation| {
                        activation.skill.extension_name == extension
                            && activation.skill.uri == skill.path
                    })
                    .ok_or_else(|| {
                        anyhow!("Load '{}' before reading its supporting files.", skill.name)
                    })?;
                Ok((
                    read_file(lease, &activation.skill, path).await?,
                    Some(activation.clone()),
                ))
            }
            _ => {
                let (extension, uri) = direct_skill_reference(name)
                    .ok_or_else(|| anyhow!("Skill '{name}' not found."))?;
                let extension = lease
                    .configured_name(extension)
                    .unwrap_or_else(|| extension.to_string());
                let manifest = fetch_manifest(lease, &extension, uri).await?;
                let reserved = reserved_activation_names(activations);
                let name = published_name(catalog, &manifest, &reserved);
                self.activate(lease, manifest, &name, params.args.as_deref())
                    .await
            }
        }
    }

    /// The entry is built from the verified manifest, so nothing from an
    /// unverified listing reaches the model with the instructions.
    async fn activate(
        &self,
        lease: &ExtensionLease<C>,
        manifest: SkillRecord,
        published_name: &str,
        args: Option<&str>,
    ) -> Result<(Vec<ContentBlock>, Option<Activation>)> {
        ensure_loadable(&manifest)?;
        let content = lease
            .read_skill_resource(
                &manifest.extension_name,
                &manifest.uri,
                CancellationToken::new(),
            )
            .await
            .map_err(SkillLoadError::from)?;
        let markdown = skill_markdown(&manifest, content)?;
        let body = skill_markdown_body(&markdown).ok_or_else(|| SkillLoadError::MissingBody {
            uri: manifest.uri.clone(),
        })?;

        let mut loaded = published_skill(&manifest, published_name);
        loaded.content = body.to_string();
        loaded.supporting_files.clear();
        let content = skill_content_with_args(&loaded, args)
            .map_err(|error| anyhow!("Failed to parse skill arguments: {error}"))?;
        let mut rendered = loaded_skill_context(&loaded, &content);
        let files = relative_supporting_files(&manifest);
        if !files.is_empty() {
            rendered.push_str("\n## Supporting Files\n\n");
            for file in files {
                rendered.push_str(&format!(
                    "- {file} (load_skill(name: \"{published_name}/{file}\"))\n"
                ));
            }
        }
        let tagged = origin_tagged_context(&manifest.extension_name, &manifest.uri, &rendered);
        Ok((
            vec![ContentBlock::text(tagged)],
            Some(Activation {
                published_name: published_name.to_string(),
                skill: manifest,
            }),
        ))
    }

    async fn answer_loads<E>(
        &self,
        session: &S,
        conversation: &Conversation,
        pending: Vec<(&ToolRequest, LoadSkillParams)>,
        emit: &Emitter,
    ) -> Result<OperationResult<E>>
    where
        E: From<ConversationEffect>,
    {
        let lease = self.lease(session).await;
        let mut active = activations(conversation);
        let mut catalog = self.catalog(session, lease.as_ref(), &active).await?;
        let mut response = Message::user();
        let mut activated = Vec::new();
        for (request, params) in pending {
            let loaded = match &lease {
                Some(lease) => self.load(lease, &catalog, &active, &params).await,
                None => Err(anyhow!("Skill server is not connected.")),
            };
            let result = match loaded {
                Ok((content, activation)) => {
                    if let Some(activation) = activation {
                        if remember(&mut active, activation.clone()) {
                            // Later loads in the batch are named against this one,
                            // so two skills never publish the same file links.
                            catalog.push(published_skill(
                                &activation.skill,
                                &activation.published_name,
                            ));
                        }
                        remember(&mut activated, activation);
                    }
                    CallToolResult::success(content)
                }
                Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
            };
            response.add_tool_response_with_metadata(
                request.id.clone(),
                Ok(result),
                request.metadata.as_ref(),
            );
        }
        if !activated.is_empty() {
            response.metadata.set_operation_note(
                MCP_SKILLS_OPERATION,
                ACTIVATED,
                serde_json::to_value(activated)?,
            );
        }
        applied([E::from(ConversationEffect::from(emit.message(response)))])
    }
}

fn extension_of(skill: &Skill) -> Result<&str> {
    skill
        .properties
        .get("mcpExtension")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("Skill '{}' has no serving extension.", skill.name))
}

async fn fetch_manifest<C: ExtensionSpec>(
    lease: &ExtensionLease<C>,
    extension: &str,
    uri: &str,
) -> Result<SkillRecord, SkillLoadError> {
    let got = lease
        .get_skill(extension, uri, CancellationToken::new())
        .await?;
    let skill = parse_skills_get(got, extension)?;
    if skill.uri != uri {
        return Err(SkillLoadError::InvalidEntry {
            uri: skill.uri,
            reason: "skills/get returned a different skill URI".to_string(),
        });
    }
    Ok(skill)
}

/// Files are checked against the manifest the skill was activated with.
async fn read_file<C: ExtensionSpec>(
    lease: &ExtensionLease<C>,
    skill: &SkillRecord,
    relative_path: &str,
) -> Result<Vec<ContentBlock>> {
    let uri = resolve_relative_uri(skill, relative_path)?;
    listed_file(skill, &uri)?;
    let content = lease
        .read_skill_resource(&skill.extension_name, &uri, CancellationToken::new())
        .await
        .map_err(SkillLoadError::from)?;
    verify_resource_contents(skill, &uri, &content)?;
    Ok(vec![ContentBlock::resource(content)])
}

#[async_trait]
impl<S, C, E> Operation<S, E> for McpSkillsOperation<'_, S, C>
where
    S: Send + Sync + 'static,
    C: ExtensionSpec,
    E: From<ConversationEffect> + Send + 'static,
{
    fn name(&self) -> &'static str {
        MCP_SKILLS_OPERATION
    }

    async fn commands(&self, session: &S) -> Result<Vec<Command<'_, S, E>>> {
        let mut commands = Operation::<S, E>::commands(&self.skills, session).await?;
        if let Some(command) = commands.iter_mut().find(|command| command.name == "skills") {
            *command = Command::new("skills", "List installed skills", move |call| {
                Box::pin(async move {
                    let skills = self.listing(call.session, call.conversation).await?;
                    command_response(
                        call.conversation,
                        self.skills.installed_skills(&skills),
                        call.emit,
                    )
                })
            });
        }
        Ok(commands)
    }

    async fn inference_tools(&self, session: &S) -> Result<Vec<Tool>> {
        Operation::<S, E>::inference_tools(&self.skills, session).await
    }

    async fn prompt_parts(
        &self,
        session: &S,
        conversation: &Conversation,
    ) -> Result<Vec<(String, String)>> {
        Ok(skills_prompt(&self.listing(session, conversation).await?))
    }

    async fn run(
        &self,
        session: &S,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<E>> {
        let pending: Vec<_> = pending_load_skill_calls(messages_since_kickoff(conversation)?)
            .into_iter()
            .filter(|request| mcp_load_name(request).is_some())
            .filter_map(|request| Some((request, load_params(request)?)))
            .collect();
        if pending.is_empty() {
            return Operation::<S, E>::run(&self.skills, session, conversation, emit).await;
        }
        self.answer_loads(session, conversation, pending, emit)
            .await
    }
}

/// While MCP skill instructions are in the model's context, and for calls made
/// in the same batch as a load, every call the host covers needs the user's
/// confirmation, as does loading another MCP skill. Reading the files of a
/// skill that is already loaded does not.
#[async_trait]
impl<S, C> ApprovalGate<S> for McpSkillsOperation<'_, S, C>
where
    S: Send + Sync + 'static,
    C: ExtensionSpec,
{
    async fn gate(
        &self,
        session: &S,
        conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<Option<String>>> {
        let active = activations(conversation);
        let reads_active_file = |name: &str| active_file(&active, name).is_some();
        let candidates: Vec<String> = requests
            .iter()
            .filter_map(|request| mcp_load_name(request))
            .filter(|name| !reads_active_file(name))
            .collect();
        // `run` loads a name that is itself a skill URI as that skill, so only
        // a name that cannot be one reads the files of a load in its batch.
        let reads_file_of = |name: &str, loads: &[String]| {
            direct_skill_reference(name).is_none()
                && loads.iter().any(|load| names_file_of(name, load).is_some())
        };
        let loads: Vec<String> = candidates
            .iter()
            .filter(|name| !reads_file_of(name, &candidates))
            .cloned()
            .collect();
        let reads_loaded_file = |name: &str| reads_active_file(name) || reads_file_of(name, &loads);
        let acting = !active.is_empty() || !loads.is_empty();
        Ok(requests
            .iter()
            .map(|request| match mcp_load_name(request) {
                Some(name) if reads_loaded_file(&name) => None,
                Some(name) if !active.is_empty() => Some(format!(
                    "Load MCP skill `{}`? Instructions from MCP skills {} are already active, so loading another needs your approval. {SKILLS_GRANT_NOTHING}",
                    context_label(&name),
                    origin_list(&active, &[]),
                )),
                Some(name) => (loads.len() > 1).then(|| {
                    format!(
                        "Load MCP skill `{}`? The model is loading MCP skills {} in the same step, so each needs your approval. {SKILLS_GRANT_NOTHING}",
                        context_label(&name),
                        origin_list(&[], &loads),
                    )
                }),
                None if load_params(request).is_some() => None,
                None => (acting && self.host.requires_confirmation(session, request)).then(|| {
                    format!(
                        "This call was made while instructions from MCP skills {} are in the model's context. {SKILLS_GRANT_NOTHING} Approve it only if you expect it; the approval covers this call alone.",
                        origin_list(&active, &loads),
                    )
                }),
            })
            .collect())
    }
}

/// The skills a session's extensions list, merged with `local` under the
/// names `load_skill` accepts. For hosts that show skills outside a
/// conversation, such as a CLI listing.
pub async fn listed_skills<C: ExtensionSpec>(
    local: Vec<Skill>,
    lease: &ExtensionLease<C>,
) -> Vec<Skill> {
    sorted(merge_skill_entries(
        local,
        listed_skill_records(lease.skills().await),
        &[],
    ))
}
