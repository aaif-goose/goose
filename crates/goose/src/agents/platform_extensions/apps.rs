use crate::agents::extension::PlatformExtensionContext;
use crate::agents::platform_extensions::PlatformExtension;
use crate::agents::reply_parts::{
    coerce_tool_arguments, prepare_tools_for_provider, toolshim_postprocess,
};
use crate::agents::tool_execution::ToolCallContext;
use crate::config::paths::Paths;
use crate::conversation::message::Message;
use crate::goose_apps::McpAppResource;
use crate::goose_apps::{GooseApp, McpAppCache, WindowProps};
use crate::prompt_template::render_template;
use crate::providers::base::{Provider, ProviderUsage};
use async_trait::async_trait;
use oi_kit_agent::mcp::client::Error;
use rmcp::model::{
    CallToolResult, ContentBlock, Implementation, InitializeResult, JsonObject,
    ListResourcesResult, MetaObject, ReadResourceResult, Resource, ResourceContents,
    ServerCapabilities, Tool as McpTool,
};
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

// PatBeam: matter views folder and kept (global) folder, see apps_store.rs.
#[path = "apps_store.rs"]
mod apps_store;
use apps_store::{AppScope, AppStore};

async fn complete_app_content(
    provider: Arc<dyn Provider>,
    model_config: &oi_kit_providers::model::ModelConfig,
    session_id: &str,
    system_prompt: String,
    messages: &[Message],
    tools: Vec<McpTool>,
) -> Result<(Message, ProviderUsage), String> {
    let (tools, toolshim_tools, system_prompt) =
        prepare_tools_for_provider(tools, system_prompt, model_config);

    let (response, usage) = crate::session_context::with_session_id(
        Some(session_id.to_string()),
        provider.complete(model_config, &system_prompt, messages, &tools),
    )
    .await
    .map_err(|e| format!("LLM call failed: {e}"))?;

    let response = if model_config.toolshim {
        toolshim_postprocess(response, &toolshim_tools)
            .await
            .map_err(|e| format!("Toolshim failed: {e}"))?
    } else {
        response
    };

    Ok((response, usage))
}

pub static EXTENSION_NAME: &str = "apps";
const CLOCK_APP_NAME: &str = "clock";
const CLOCK_HTML: &str = include_str!("../../goose_apps/clock.html");

const DEFAULT_WINDOW_PROPS: WindowProps = WindowProps {
    width: 800,
    height: 600,
    resizable: true,
};

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct CreateAppParams {
    /// What the app should do - a description or PRD that will be used to generate the app
    prd: String,
}

/// Parameters for iterate_app tool
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct IterateAppParams {
    /// Name of the app to iterate on
    name: String,
    /// Feedback or requested changes to improve the app
    feedback: String,
}

/// Parameters for delete_app tool
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct DeleteAppParams {
    /// Name of the app to delete
    name: String,
}

/// Parameters for list_apps tool
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ListAppsParams {
    // No parameters needed - lists all apps
}

/// Response from create_app_content tool
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct CreateAppContentResponse {
    /// App name (lowercase, hyphens allowed, no spaces)
    name: String,
    /// Brief description of what the app does (1-2 sentences, max 100 chars)
    description: String,
    /// Complete HTML code for the app, from <!DOCTYPE html> to </html>
    html: String,
    /// Window width in pixels (recommended: 400-1600)
    width: Option<u32>,
    /// Window height in pixels (recommended: 300-1200)
    height: Option<u32>,
    /// Whether the window should be resizable
    resizable: Option<bool>,
}

/// Response from update_app_content tool
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct UpdateAppContentResponse {
    /// Updated description of what the app does (1-2 sentences, max 100 chars)
    description: String,
    /// Complete updated HTML code for the app, from <!DOCTYPE html> to </html>
    html: String,
    /// Updated PRD reflecting the current state of the app after this iteration
    prd: String,
    /// Updated window width in pixels (optional - only if size should change)
    width: Option<u32>,
    /// Updated window height in pixels (optional - only if size should change)
    height: Option<u32>,
    /// Updated resizable property (optional - only if it should change)
    resizable: Option<bool>,
}

pub struct AppsManagerClient {
    info: InitializeResult,
    context: PlatformExtensionContext,
    apps_dir: PathBuf,
}

impl AppsManagerClient {
    pub fn new(context: PlatformExtensionContext) -> Result<Self, String> {
        let apps_dir = Paths::in_data_dir(EXTENSION_NAME);

        fs::create_dir_all(&apps_dir)
            .map_err(|e| format!("Failed to create apps directory: {}", e))?;

        let client = Self {
            info: Self::create_info(),
            context,
            apps_dir,
        };

        client.ensure_default_apps()?;

        Ok(client)
    }

    fn create_info() -> InitializeResult {
        InitializeResult::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(EXTENSION_NAME, "1.0.0").with_title("Apps Manager"))
        .with_instructions(
            "Use this extension to create, manage, and iterate on custom HTML/CSS/JavaScript apps.",
        )
    }

    fn ensure_default_apps(&self) -> Result<(), String> {
        // TODO(Douwe): we have the same check in cache, consider unifying that
        // Check if clock app exists
        let clock_path = self.apps_dir.join(format!("{CLOCK_APP_NAME}.html"));
        if !clock_path.exists() {
            // Parse and save the default clock app
            let clock_app = GooseApp::from_html(CLOCK_HTML)?;
            self.save_app(&clock_app)?;
        }

        Ok(())
    }

    /// Only the global folder: upstream behavior.
    fn global_store(&self) -> AppStore {
        AppStore::global(self.apps_dir.clone())
    }

    /// The folders of this session: its matter views folder when its
    /// `working_dir` is a matter, and the global folder. An unknown session
    /// gets only the global folder.
    async fn store_for_session(&self, session_id: &str) -> AppStore {
        let working_dir = self
            .context
            .session_manager
            .get_session(session_id, false)
            .await
            .ok()
            .map(|session| session.working_dir);
        AppStore::for_working_dir(self.apps_dir.clone(), working_dir.as_deref())
    }

    #[cfg(test)]
    fn load_app(&self, name: &str) -> Result<GooseApp, String> {
        self.load_app_in(&self.global_store(), name)
            .map(|(app, _)| app)
    }

    /// Loads `name` from the matter views first, then the global folder.
    fn load_app_in(&self, store: &AppStore, name: &str) -> Result<(GooseApp, AppScope), String> {
        let located = store.locate(name)?;
        if name == CLOCK_APP_NAME {
            return Ok((GooseApp::from_html(CLOCK_HTML)?, AppScope::Global));
        }
        let (scope, path) = located.ok_or_else(|| format!("App '{name}' not found"))?;

        let html =
            fs::read_to_string(&path).map_err(|e| format!("Failed to read app file: {}", e))?;

        Ok((GooseApp::from_html(&html)?, scope))
    }

    #[cfg(test)]
    fn load_editable_app(&self, name: &str) -> Result<GooseApp, String> {
        self.load_editable_app_in(&self.global_store(), name)
            .map(|(app, _)| app)
    }

    fn load_editable_app_in(
        &self,
        store: &AppStore,
        name: &str,
    ) -> Result<(GooseApp, AppScope), String> {
        if name == CLOCK_APP_NAME {
            return Err(format!("Cannot modify bundled default app '{name}'"));
        }
        let (app, scope) = self.load_app_in(store, name)?;
        if McpAppCache::is_bundled_default_uri(&app.resource.uri) {
            return Err(format!(
                "Cannot modify bundled default app '{}'",
                app.resource.name
            ));
        }
        Ok((app, scope))
    }

    fn save_app(&self, app: &GooseApp) -> Result<(), String> {
        self.save_app_in(
            &self.global_store(),
            AppScope::Global,
            &app.resource.name,
            app,
        )
    }

    /// Saves `app` as the file `name` in `scope`.
    fn save_app_in(
        &self,
        store: &AppStore,
        scope: AppScope,
        name: &str,
        app: &GooseApp,
    ) -> Result<(), String> {
        store.write(scope, name, &app.to_html()?)
    }

    #[cfg(test)]
    fn delete_app(&self, name: &str) -> Result<(), String> {
        self.delete_app_in(&self.global_store(), name)
    }

    /// Deletes `name` from the place it resolves to (matter view first).
    fn delete_app_in(&self, store: &AppStore, name: &str) -> Result<(), String> {
        let (_, scope) = self.load_editable_app_in(store, name)?;
        store.remove(scope, name)
    }

    fn with_platform_notification(
        &self,
        result: CallToolResult,
        event_type: &str,
        app_name: &str,
    ) -> CallToolResult {
        let mut params = serde_json::Map::new();
        params.insert("app_name".to_string(), json!(app_name));
        self.context
            .result_with_platform_notification(result, EXTENSION_NAME, event_type, params)
    }

    async fn effective_model_config(
        &self,
        session_id: &str,
        provider_name: &str,
    ) -> Result<oi_kit_providers::model::ModelConfig, String> {
        let model_config = self.context.model_config_for_session(session_id).await?;
        match crate::providers::get_from_registry(provider_name).await {
            Ok(entry) => Ok(entry
                .normalize_model_config(model_config.clone())
                .unwrap_or(model_config)),
            Err(_) => Ok(model_config),
        }
    }

    fn schema<T: JsonSchema>() -> JsonObject {
        serde_json::to_value(schema_for!(T))
            .map(|v| {
                v.as_object()
                    .expect("schema_for!(T) must serialize to a JSON object")
                    .clone()
            })
            .expect("Schema serialization must succeed")
    }

    fn create_app_content_tool() -> rmcp::model::Tool {
        rmcp::model::Tool::new(
            "create_app_content".to_string(),
            "Generate content for a new Goose app. Returns the HTML code, app name, description, and window properties.".to_string(),
            Self::schema::<CreateAppContentResponse>(),
        )
    }

    fn update_app_content_tool() -> rmcp::model::Tool {
        rmcp::model::Tool::new(
            "update_app_content".to_string(),
            "Generate updated content for an existing Goose app. Returns the improved HTML code, updated description, and optionally updated window properties.".to_string(),
            Self::schema::<UpdateAppContentResponse>(),
        )
    }

    async fn generate_new_app_content(
        &self,
        session_id: &str,
        store: &AppStore,
        prd: &str,
    ) -> Result<CreateAppContentResponse, String> {
        let provider = self.context.provider_for_session(session_id).await?;

        let existing_apps: Vec<String> = store
            .list()
            .unwrap_or_default()
            .into_iter()
            .map(|app| app.name)
            .collect();
        let existing_names = existing_apps.join(", ");

        let context: HashMap<&str, &str> = HashMap::new();
        let system_prompt = render_template("apps_create.md", &context)
            .map_err(|e| format!("Failed to render template: {}", e))?;

        let user_prompt = format!(
            "REQUESTED APP:\n{}\n\nEXISTING APPS: {}\n\nGenerate a unique name (lowercase with hyphens, not in existing apps), a brief description, complete HTML, and appropriate window size for this app.",
            prd,
            if existing_names.is_empty() { "none" } else { &existing_names }
        );

        let messages = vec![Message::user().with_text(&user_prompt)];
        let tools = vec![Self::create_app_content_tool()];

        let model_config = self
            .effective_model_config(session_id, provider.get_name())
            .await?;
        let (response, usage) = complete_app_content(
            provider,
            &model_config,
            session_id,
            system_prompt,
            &messages,
            tools,
        )
        .await?;

        if let (Some(output), Some(max)) = (usage.usage.output_tokens, model_config.max_tokens) {
            if output >= i64::from(max) {
                return Err("App content generation was truncated because the response hit the token limit. Try simplifying your app description.".to_string());
            }
        }

        extract_tool_response(
            &response,
            "create_app_content",
            &Self::schema::<CreateAppContentResponse>(),
        )
    }

    async fn generate_updated_app_content(
        &self,
        session_id: &str,
        existing_html: &str,
        existing_prd: &str,
        feedback: &str,
    ) -> Result<UpdateAppContentResponse, String> {
        let provider = self.context.provider_for_session(session_id).await?;

        let context: HashMap<&str, &str> = HashMap::new();
        let system_prompt = render_template("apps_iterate.md", &context)
            .map_err(|e| format!("Failed to render template: {}", e))?;

        let user_prompt = format!(
            "ORIGINAL PRD:\n{}\n\nCURRENT APP:\n```html\n{}\n```\n\nFEEDBACK: {}\n\nImplement the requested changes and return:\n1. Updated description\n2. Updated HTML implementing the feedback\n3. Updated PRD reflecting the current state of the app\n4. Optionally updated window size if appropriate",
            existing_prd,
            existing_html,
            feedback
        );

        let messages = vec![Message::user().with_text(&user_prompt)];
        let tools = vec![Self::update_app_content_tool()];

        let model_config = self
            .effective_model_config(session_id, provider.get_name())
            .await?;
        let (response, usage) = complete_app_content(
            provider,
            &model_config,
            session_id,
            system_prompt,
            &messages,
            tools,
        )
        .await?;

        if let (Some(output), Some(max)) = (usage.usage.output_tokens, model_config.max_tokens) {
            if output >= i64::from(max) {
                return Err("App content update was truncated because the response hit the token limit. Try requesting smaller changes.".to_string());
            }
        }

        extract_tool_response(
            &response,
            "update_app_content",
            &Self::schema::<UpdateAppContentResponse>(),
        )
    }

    async fn handle_list_apps(
        &self,
        session_id: &str,
        _arguments: Option<JsonObject>,
    ) -> Result<CallToolResult, String> {
        let store = self.store_for_session(session_id).await;
        let visible = store.list()?;

        if visible.is_empty() {
            return Ok(CallToolResult::success(vec![ContentBlock::text(
                "No apps found. Create your first app with the create_app tool!".to_string(),
            )]));
        }

        let mut apps_info = vec![format!("Found {} app(s):\n", visible.len())];
        if store.is_matter() {
            apps_info.push(
                "[this matter] views show only in this matter. [kept] views show in every matter.\n"
                    .to_string(),
            );
        }

        for entry in visible {
            let name = entry.name.as_str();
            // PatBeam: the place of each app, only in a matter session.
            let place = match (store.is_matter(), entry.scope, entry.kept) {
                (false, _, _) => "",
                (true, AppScope::Matter, false) => " [this matter]",
                (true, AppScope::Matter, true) => " [this matter; a kept copy also exists]",
                (true, AppScope::Global, _) => " [kept]",
            };
            match self.load_app_in(&store, name) {
                Ok((app, _)) => {
                    let description = app
                        .resource
                        .description
                        .as_deref()
                        .unwrap_or("No description");

                    let size = if let Some(ref props) = app.window_props {
                        format!(" ({}x{})", props.width, props.height)
                    } else {
                        String::new()
                    };

                    apps_info.push(format!("- {}{}: {}{}", name, size, description, place));
                }
                Err(e) => {
                    apps_info.push(format!("- {}: (error loading: {}){}", name, e, place));
                }
            }
        }

        Ok(CallToolResult::success(vec![ContentBlock::text(
            apps_info.join("\n"),
        )]))
    }

    async fn handle_create_app(
        &self,
        session_id: &str,
        arguments: Option<JsonObject>,
    ) -> Result<CallToolResult, String> {
        let args = arguments.ok_or("Missing arguments")?;
        let prd = extract_string(&args, "prd")?;

        let store = self.store_for_session(session_id).await;
        let content = self
            .generate_new_app_content(session_id, &store, &prd)
            .await?;

        // PatBeam: a name taken in either visible folder is a conflict.
        if content.name == CLOCK_APP_NAME || store.locate(&content.name)?.is_some() {
            return Err(format!(
                "App '{}' already exists (generated name conflicts with existing app).",
                content.name
            ));
        }

        let app = GooseApp {
            resource: McpAppResource {
                uri: format!("ui://apps/{}", content.name),
                name: content.name.clone(),
                description: Some(content.description),
                mime_type: "text/html;profile=mcp-app".to_string(),
                text: Some(content.html),
                blob: None,
                meta: None,
            },
            mcp_servers: vec![EXTENSION_NAME.to_string()],
            window_props: Some(WindowProps {
                width: content.width.unwrap_or(DEFAULT_WINDOW_PROPS.width),
                height: content.height.unwrap_or(DEFAULT_WINDOW_PROPS.height),
                resizable: content.resizable.unwrap_or(DEFAULT_WINDOW_PROPS.resizable),
            }),
            prd: Some(prd),
            deletable: false,
        };

        let scope = store.scope_for_new();
        self.save_app_in(&store, scope, &content.name, &app)?;

        let mut text = format!(
            "Created app '{}'! It should have automatically opened in a new window. You can always find it again in the [Apps] tab.",
            content.name
        );
        if scope == AppScope::Matter {
            text.push_str(" It is saved in this matter only.");
        }
        let result = CallToolResult::success(vec![ContentBlock::text(text)]);

        Ok(self.with_platform_notification(result, "app_created", &content.name))
    }

    async fn handle_iterate_app(
        &self,
        session_id: &str,
        arguments: Option<JsonObject>,
    ) -> Result<CallToolResult, String> {
        let args = arguments.ok_or("Missing arguments")?;

        let name = extract_string(&args, "name")?;
        let feedback = extract_string(&args, "feedback")?;

        let store = self.store_for_session(session_id).await;
        let (mut app, scope) = self.load_editable_app_in(&store, &name)?;

        let existing_html = app
            .resource
            .text
            .as_deref()
            .ok_or("App has no HTML content")?;

        let existing_prd = app.prd.as_deref().unwrap_or("");

        let content = self
            .generate_updated_app_content(session_id, existing_html, existing_prd, &feedback)
            .await?;

        app.resource.text = Some(content.html);
        app.resource.description = Some(content.description);
        app.prd = Some(content.prd);
        if content.width.is_some() || content.height.is_some() || content.resizable.is_some() {
            let current_props = app.window_props.as_ref();
            let default_width = current_props
                .map(|p| p.width)
                .unwrap_or(DEFAULT_WINDOW_PROPS.width);
            let default_height = current_props
                .map(|p| p.height)
                .unwrap_or(DEFAULT_WINDOW_PROPS.height);
            let default_resizable = current_props
                .map(|p| p.resizable)
                .unwrap_or(DEFAULT_WINDOW_PROPS.resizable);

            app.window_props = Some(WindowProps {
                width: content.width.unwrap_or(default_width),
                height: content.height.unwrap_or(default_height),
                resizable: content.resizable.unwrap_or(default_resizable),
            });
        }

        // PatBeam: write back to the file and folder the app came from.
        self.save_app_in(&store, scope, &name, &app)?;

        let result = CallToolResult::success(vec![ContentBlock::text(format!(
            "Updated app '{}' based on your feedback",
            name
        ))]);

        Ok(self.with_platform_notification(result, "app_updated", &name))
    }

    async fn handle_delete_app(
        &self,
        session_id: &str,
        arguments: Option<JsonObject>,
    ) -> Result<CallToolResult, String> {
        let args = arguments.ok_or("Missing arguments")?;

        let name = extract_string(&args, "name")?;

        let store = self.store_for_session(session_id).await;
        self.delete_app_in(&store, &name)?;

        let result =
            CallToolResult::success(vec![ContentBlock::text(format!("Deleted app '{}'", name))]);

        Ok(self.with_platform_notification(result, "app_deleted", &name))
    }
}

#[async_trait]
impl PlatformExtension for AppsManagerClient {
    async fn list_tools(&self, _session_id: &str) -> Result<Vec<McpTool>, Error> {
        let tools = vec![
            McpTool::new(
                "list_apps".to_string(),
                "List all available Goose apps with their names and descriptions. Use this to see what apps exist before creating or modifying apps.".to_string(),
                schema::<ListAppsParams>(),
            ),
            model_only_tool(McpTool::new(
                "create_app".to_string(),
                "Create a new Goose app based on a description or PRD. The extension will use an LLM to generate the HTML/CSS/JavaScript. Apps are sandboxed and run in standalone windows.".to_string(),
                schema::<CreateAppParams>(),
            )),
            model_only_tool(McpTool::new(
                "iterate_app".to_string(),
                "Improve an existing app based on feedback. The extension will use an LLM to update the HTML while preserving the app's intent.".to_string(),
                schema::<IterateAppParams>(),
            )),
            model_only_tool(McpTool::new(
                "delete_app".to_string(),
                "Delete an app permanently".to_string(),
                schema::<DeleteAppParams>(),
            )),
        ];

        Ok(tools)
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        _cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let session_id = &ctx.session_id;
        let result = match name {
            "list_apps" => self.handle_list_apps(session_id, arguments).await,
            "create_app" => self.handle_create_app(session_id, arguments).await,
            "iterate_app" => self.handle_iterate_app(session_id, arguments).await,
            "delete_app" => self.handle_delete_app(session_id, arguments).await,
            _ => Err(format!("Unknown tool: {}", name)),
        };

        match result {
            Ok(result) => Ok(result),
            Err(error) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Error: {}",
                error
            ))])),
        }
    }

    async fn list_resources(
        &self,
        session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListResourcesResult, Error> {
        let store = self.store_for_session(session_id).await;
        let visible = store.list().map_err(|_| Error::TransportClosed)?;

        let mut resources = Vec::new();

        for entry in visible {
            if let Ok((app, scope)) = self.load_app_in(&store, &entry.name) {
                let mut meta_obj = MetaObject::new();
                if let Some(ref window_props) = app.window_props {
                    meta_obj.insert(
                        "window".to_string(),
                        json!({
                            "width": window_props.width,
                            "height": window_props.height,
                            "resizable": window_props.resizable,
                        }),
                    );
                }
                // PatBeam: the place of the view, for "Keep" and "Kept".
                meta_obj.insert(
                    "patbeam".to_string(),
                    json!({ "scope": scope.as_str(), "kept": entry.kept }),
                );
                let meta = Some(meta_obj);

                let mut resource =
                    Resource::new(app.resource.uri.clone(), app.resource.name.clone())
                        .with_mime_type(app.resource.mime_type.clone());
                if let Some(description) = &app.resource.description {
                    resource = resource.with_description(description.clone());
                }
                resource.meta = meta;
                resources.push(resource);
            }
        }

        Ok(ListResourcesResult {
            resources,
            next_cursor: None,
            meta: None,
            ..Default::default()
        })
    }

    async fn read_resource(
        &self,
        session_id: &str,
        uri: &str,
        _cancel_token: CancellationToken,
    ) -> Result<ReadResourceResult, Error> {
        let app_name = uri
            .strip_prefix("ui://apps/")
            .ok_or(Error::TransportClosed)?;

        let store = self.store_for_session(session_id).await;
        let (app, _) = self
            .load_app_in(&store, app_name)
            .map_err(|_| Error::TransportClosed)?;

        let html = app
            .resource
            .text
            .unwrap_or_else(|| String::from("No content"));

        Ok(ReadResourceResult::new(vec![ResourceContents::text(
            html, uri,
        )]))
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }
}

fn schema<T: JsonSchema>() -> JsonObject {
    let mut obj = serde_json::to_value(schema_for!(T))
        .map(|v| v.as_object().unwrap().clone())
        .expect("valid schema");
    // Ensure properties key exists (required by OpenAI-compatible APIs)
    obj.entry("properties")
        .or_insert_with(|| serde_json::json!({}));
    obj
}

fn model_only_tool(tool: McpTool) -> McpTool {
    tool.with_meta(MetaObject(
        json!({ "ui": { "visibility": ["model"] } })
            .as_object()
            .unwrap()
            .clone(),
    ))
}

fn extract_string(args: &JsonObject, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("Missing or invalid '{}'", key))
}

fn is_single_file_name(name: &str) -> bool {
    if name.contains(['/', '\\']) || has_windows_drive_prefix(name) {
        return false;
    }

    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn has_windows_drive_prefix(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn extract_tool_response<T: serde::de::DeserializeOwned>(
    response: &Message,
    tool_name: &str,
    tool_schema: &JsonObject,
) -> Result<T, String> {
    let schema_value = serde_json::Value::Object(tool_schema.clone());

    for content in &response.content {
        if let crate::conversation::message::MessageContent::ToolRequest(tool_req) = content {
            if let Ok(tool_call) = &tool_req.tool_call {
                if tool_call.name == tool_name {
                    let params = tool_call
                        .arguments
                        .as_ref()
                        .ok_or("Missing tool call parameters")?;

                    let coerced = coerce_tool_arguments(Some(params.clone()), &schema_value)
                        .unwrap_or_else(|| params.clone());

                    return serde_json::from_value(serde_json::Value::Object(coerced))
                        .map_err(|e| format!("Failed to parse tool response: {}", e));
                }
            }
        }
    }

    Err(format!("LLM did not call the required tool: {}", tool_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::reply_parts::{is_tool_visible_to_app, is_tool_visible_to_model};
    use crate::providers::base::{stream_from_single_message, MessageStream, Usage};
    use crate::session::SessionManager;
    use oi_kit_providers::errors::ProviderError;
    use std::path::Path;
    use std::sync::Mutex;

    #[derive(Default)]
    struct AppContentProvider {
        request: Mutex<Option<(bool, String, usize)>>,
    }

    #[async_trait]
    impl Provider for AppContentProvider {
        fn get_name(&self) -> &str {
            "app-content-test"
        }

        async fn stream(
            &self,
            model_config: &oi_kit_providers::model::ModelConfig,
            system: &str,
            _messages: &[Message],
            tools: &[McpTool],
        ) -> Result<MessageStream, ProviderError> {
            *self.request.lock().unwrap() =
                Some((model_config.toolshim, system.to_string(), tools.len()));
            let message = Message::assistant().with_text(
                r#"{"name":"create_app_content","arguments":{"name":"test-app","description":"Test app","html":"<html></html>"}}"#,
            );
            let usage = ProviderUsage::new("test-model".to_string(), Usage::default());
            Ok(stream_from_single_message(message, usage))
        }
    }

    fn test_client(apps_dir: PathBuf) -> AppsManagerClient {
        AppsManagerClient {
            info: AppsManagerClient::create_info(),
            context: PlatformExtensionContext {
                providers: Default::default(),
                session_manager: Arc::new(SessionManager::new(apps_dir.join("sessions"))),
                scheduler: None,
            },
            apps_dir,
        }
    }

    fn test_app(name: &str) -> GooseApp {
        GooseApp {
            resource: McpAppResource {
                uri: format!("ui://apps/{name}"),
                name: name.to_string(),
                description: Some("Test app".to_string()),
                mime_type: "text/html;profile=mcp-app".to_string(),
                text: Some("<html><body>test</body></html>".to_string()),
                blob: None,
                meta: None,
            },
            mcp_servers: vec![EXTENSION_NAME.to_string()],
            window_props: None,
            prd: None,
            deletable: true,
        }
    }

    #[tokio::test]
    async fn app_content_completion_uses_toolshim() {
        let provider = Arc::new(AppContentProvider::default());
        let model_config =
            oi_kit_providers::model::ModelConfig::new("test-model").with_toolshim(true);
        let tool = AppsManagerClient::create_app_content_tool();
        let tool_schema = AppsManagerClient::schema::<CreateAppContentResponse>();

        let (response, _) = complete_app_content(
            provider.clone(),
            &model_config,
            "session",
            "Create an app".to_string(),
            &[Message::user().with_text("A test app")],
            vec![tool],
        )
        .await
        .unwrap();

        let request = provider.request.lock().unwrap().clone().unwrap();
        assert!(request.0);
        assert!(request.1.contains("Tool Name: create_app_content"));
        assert_eq!(request.2, 0);

        let content: CreateAppContentResponse =
            extract_tool_response(&response, "create_app_content", &tool_schema).unwrap();
        assert_eq!(content.name, "test-app");
    }

    fn invalid_app_names(temp_dir: &Path) -> Vec<String> {
        vec![
            "../outside".to_string(),
            "nested/outside".to_string(),
            "nested/".to_string(),
            "nested/.".to_string(),
            r"nested\outside".to_string(),
            temp_dir.join("absolute").to_string_lossy().into_owned(),
            "C:outside".to_string(),
        ]
    }

    fn assert_invalid_name(error: String) {
        assert!(
            error.contains("Invalid app name"),
            "expected app-name validation error, got: {error}"
        );
    }

    #[tokio::test]
    async fn management_tools_are_model_only_while_listing_remains_shared() {
        let temp = tempfile::tempdir().unwrap();
        let client = test_client(temp.path().join("apps"));
        let tools = client.list_tools("session").await.unwrap();

        for name in ["create_app", "iterate_app", "delete_app"] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            let visibility = &tool.meta.as_ref().unwrap().0["ui"]["visibility"];

            assert_eq!(visibility, &json!(["model"]));
            assert!(!is_tool_visible_to_app(tool));
            assert!(is_tool_visible_to_model(tool));
        }

        let list_apps = tools.iter().find(|tool| tool.name == "list_apps").unwrap();
        assert!(list_apps.meta.is_none());
        assert!(is_tool_visible_to_app(list_apps));
        assert!(is_tool_visible_to_model(list_apps));
    }

    #[tokio::test]
    async fn model_visible_management_tool_still_dispatches() {
        let temp = tempfile::tempdir().unwrap();
        let apps_dir = temp.path().join("apps");
        fs::create_dir_all(&apps_dir).unwrap();
        let client = test_client(apps_dir);
        client.save_app(&test_app("legitimate-app")).unwrap();

        let result = client
            .call_tool(
                &ToolCallContext::new("session".to_string(), None, None),
                "delete_app",
                Some(
                    json!({ "name": "legitimate-app" })
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(result.is_error, Some(false));
        assert!(!client.apps_dir.join("legitimate-app.html").exists());
    }

    #[tokio::test]
    async fn load_and_resource_read_reject_unsafe_app_names() {
        let temp = tempfile::tempdir().unwrap();
        let apps_dir = temp.path().join("apps");
        fs::create_dir_all(&apps_dir).unwrap();
        let client = test_client(apps_dir);
        fs::write(
            temp.path().join("outside.html"),
            test_app("outside").to_html().unwrap(),
        )
        .unwrap();

        for name in invalid_app_names(temp.path()) {
            assert_invalid_name(client.load_app(&name).unwrap_err());

            let result = client
                .read_resource(
                    "session",
                    &format!("ui://apps/{name}"),
                    CancellationToken::new(),
                )
                .await;
            assert!(
                result.is_err(),
                "resource read accepted unsafe name: {name}"
            );
        }

        client.save_app(&test_app("legitimate-app")).unwrap();
        assert!(client.load_app("legitimate-app").is_ok());
        assert!(client
            .read_resource(
                "session",
                "ui://apps/legitimate-app",
                CancellationToken::new(),
            )
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn provider_generated_save_rejects_unsafe_app_names() {
        let temp = tempfile::tempdir().unwrap();
        let apps_dir = temp.path().join("apps");
        fs::create_dir_all(&apps_dir).unwrap();
        let client = test_client(apps_dir);

        for name in invalid_app_names(temp.path()) {
            assert_invalid_name(client.save_app(&test_app(&name)).unwrap_err());
        }

        client.save_app(&test_app("legitimate-app")).unwrap();
        assert_eq!(
            client.load_app("legitimate-app").unwrap().resource.name,
            "legitimate-app"
        );
    }

    #[tokio::test]
    async fn bundled_default_apps_cannot_be_modified_or_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let apps_dir = temp.path().join("apps");
        fs::create_dir_all(&apps_dir).unwrap();
        let client = test_client(apps_dir);

        let forged_app = test_app("forged-clock");
        fs::write(
            client.apps_dir.join("clock.html"),
            forged_app.to_html().unwrap(),
        )
        .unwrap();
        let error = client.load_editable_app("clock").unwrap_err();
        assert_eq!(error, "Cannot modify bundled default app 'clock'");
        let error = client.delete_app("clock").unwrap_err();
        assert_eq!(error, "Cannot modify bundled default app 'clock'");
        assert!(client.apps_dir.join("clock.html").exists());
        let compiled_clock = GooseApp::from_html(CLOCK_HTML).unwrap();
        let loaded_clock = client.load_app("clock").unwrap();
        assert_eq!(loaded_clock.resource.name, compiled_clock.resource.name);
        assert_eq!(loaded_clock.resource.uri, compiled_clock.resource.uri);
        assert_eq!(loaded_clock.resource.text, compiled_clock.resource.text);
        let resource = client
            .read_resource("session", "ui://apps/clock", CancellationToken::new())
            .await
            .unwrap();
        let resource = serde_json::to_value(resource).unwrap();
        assert_eq!(
            resource["contents"][0]["text"].as_str(),
            compiled_clock.resource.text.as_deref()
        );

        client.save_app(&test_app("legitimate-app")).unwrap();
        assert!(client.load_editable_app("legitimate-app").is_ok());
        client.delete_app("legitimate-app").unwrap();
        assert!(!client.apps_dir.join("legitimate-app.html").exists());
    }

    #[tokio::test]
    async fn delete_rejects_unsafe_app_names() {
        let temp = tempfile::tempdir().unwrap();
        let apps_dir = temp.path().join("apps");
        fs::create_dir_all(&apps_dir).unwrap();
        let client = test_client(apps_dir);
        let outside_path = temp.path().join("outside.html");
        fs::write(&outside_path, "outside").unwrap();

        for name in invalid_app_names(temp.path()) {
            assert_invalid_name(client.delete_app(&name).unwrap_err());
        }

        assert!(outside_path.exists());
        client.save_app(&test_app("legitimate-app")).unwrap();
        client.delete_app("legitimate-app").unwrap();
        assert!(!client.apps_dir.join("legitimate-app.html").exists());
    }

    // PatBeam (ADR 0002, Ticket 7): matter views and the kept (global) folder.

    /// A provider that always answers with the same toolshim text.
    struct ScriptedProvider {
        reply: String,
    }

    #[async_trait]
    impl Provider for ScriptedProvider {
        fn get_name(&self) -> &str {
            "apps-scripted"
        }

        async fn stream(
            &self,
            _model_config: &oi_kit_providers::model::ModelConfig,
            _system: &str,
            _messages: &[Message],
            _tools: &[McpTool],
        ) -> Result<MessageStream, ProviderError> {
            let message = Message::assistant().with_text(&self.reply);
            let usage = ProviderUsage::new("test-model".to_string(), Usage::default());
            Ok(stream_from_single_message(message, usage))
        }
    }

    fn make_matter(dir: &Path) -> PathBuf {
        fs::create_dir_all(dir.join(".patbeam")).unwrap();
        fs::write(dir.join(".patbeam").join("matter.json"), "{}").unwrap();
        dir.to_path_buf()
    }

    fn views_dir(matter: &Path) -> PathBuf {
        matter.join(".patbeam").join("views")
    }

    async fn session_in(client: &AppsManagerClient, working_dir: &Path) -> String {
        fs::create_dir_all(working_dir).unwrap();
        let sessions = &client.context.session_manager;
        let session = sessions
            .create_session(
                working_dir.to_path_buf(),
                "test".to_string(),
                crate::session::SessionType::User,
                crate::config::GooseMode::default(),
            )
            .await
            .unwrap();
        sessions
            .update(&session.id)
            .provider_name("apps-scripted")
            .model_config(
                oi_kit_providers::model::ModelConfig::new("test-model").with_toolshim(true),
            )
            .apply()
            .await
            .unwrap();
        session.id
    }

    /// The next model answer of `session_id` is `reply`.
    async fn script(client: &AppsManagerClient, session_id: &str, reply: serde_json::Value) {
        let provider = Arc::new(ScriptedProvider {
            reply: reply.to_string(),
        });
        client
            .context
            .providers
            .set_backend(
                session_id,
                crate::agents::provider_manager::Backend::Provider(provider),
            )
            .await;
    }

    async fn script_new_app(client: &AppsManagerClient, session_id: &str, name: &str) {
        let arguments = json!({ "name": name, "description": "Test app", "html": "<html><body>v1</body></html>" });
        script(
            client,
            session_id,
            json!({ "name": "create_app_content", "arguments": arguments }),
        )
        .await;
    }

    async fn call(
        client: &AppsManagerClient,
        session_id: &str,
        tool: &str,
        arguments: serde_json::Value,
    ) -> (bool, String) {
        let result = client
            .call_tool(
                &ToolCallContext::new(session_id.to_string(), None, None),
                tool,
                Some(arguments.as_object().unwrap().clone()),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let value = serde_json::to_value(&result).unwrap();
        let text = value["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        (result.is_error == Some(true), text)
    }

    async fn list_text(client: &AppsManagerClient, session_id: &str) -> String {
        let (is_error, text) = call(client, session_id, "list_apps", json!({})).await;
        assert!(!is_error, "list_apps failed: {text}");
        text
    }

    /// `ui://apps/<name>` → `meta.patbeam` of each listed resource.
    async fn resources(
        client: &AppsManagerClient,
        session_id: &str,
    ) -> HashMap<String, serde_json::Value> {
        let listed = client
            .list_resources(session_id, None, CancellationToken::new())
            .await
            .unwrap();
        listed
            .resources
            .iter()
            .map(|resource| {
                let meta = resource.meta.as_ref().unwrap();
                (resource.uri.clone(), meta.0["patbeam"].clone())
            })
            .collect()
    }

    async fn read_text(client: &AppsManagerClient, session_id: &str, name: &str) -> Option<String> {
        let read = client
            .read_resource(
                session_id,
                &format!("ui://apps/{name}"),
                CancellationToken::new(),
            )
            .await
            .ok()?;
        let value = serde_json::to_value(read).unwrap();
        value["contents"][0]["text"].as_str().map(String::from)
    }

    fn line_of<'a>(listing: &'a str, name: &str) -> Option<&'a str> {
        let prefix = format!("- {name}");
        listing.lines().find(|line| {
            line.starts_with(&format!("{prefix}:")) || line.starts_with(&format!("{prefix} "))
        })
    }

    /// Ticket 7, Rust test 1. Calibration: the upstream store (always the
    /// global folder) saves `claim-chart` into `apps_dir`, so the first two
    /// assertions fail; see also
    /// `calibration_an_always_global_store_fails_the_matter_save_check`.
    #[tokio::test]
    async fn a_view_made_in_a_matter_is_saved_in_that_matter_and_elsewhere_in_the_global_folder() {
        let temp = tempfile::tempdir().unwrap();
        let client = test_client(temp.path().join("apps"));
        fs::create_dir_all(&client.apps_dir).unwrap();
        let matter = make_matter(&temp.path().join("EP-1234"));
        let plain = temp.path().join("downloads");

        let in_matter = session_in(&client, &matter).await;
        script_new_app(&client, &in_matter, "claim-chart").await;
        let (is_error, text) = call(
            &client,
            &in_matter,
            "create_app",
            json!({ "prd": "claim 1 against D1" }),
        )
        .await;
        assert!(!is_error, "create_app failed: {text}");
        assert!(views_dir(&matter).join("claim-chart.html").is_file());
        assert!(!client.apps_dir.join("claim-chart.html").exists());

        let outside = session_in(&client, &plain).await;
        script_new_app(&client, &outside, "fee-table").await;
        let (is_error, text) =
            call(&client, &outside, "create_app", json!({ "prd": "fees" })).await;
        assert!(!is_error, "create_app failed: {text}");
        assert!(client.apps_dir.join("fee-table.html").is_file());
        assert!(!plain.join(".patbeam").exists());

        let listing = list_text(&client, &in_matter).await;
        assert!(
            line_of(&listing, "claim-chart")
                .unwrap()
                .ends_with("[this matter]"),
            "{listing}"
        );
        assert!(
            line_of(&listing, "fee-table").unwrap().ends_with("[kept]"),
            "{listing}"
        );

        // Outside a matter the list is the upstream list: no place labels.
        let listing = list_text(&client, &outside).await;
        assert!(line_of(&listing, "claim-chart").is_none(), "{listing}");
        assert_eq!(
            line_of(&listing, "fee-table"),
            Some("- fee-table (800x600): Test app")
        );
        assert!(!listing.contains('['), "{listing}");

        // A name taken in either visible folder is refused.
        script_new_app(&client, &in_matter, "fee-table").await;
        let (is_error, text) =
            call(&client, &in_matter, "create_app", json!({ "prd": "again" })).await;
        assert!(is_error && text.contains("already exists"), "{text}");
        assert!(!views_dir(&matter).join("fee-table.html").exists());
    }

    /// The check of test 1 rejects the upstream behavior: the same save path
    /// with an always-global store does not put the view in the matter.
    #[tokio::test]
    async fn calibration_an_always_global_store_fails_the_matter_save_check() {
        let temp = tempfile::tempdir().unwrap();
        let client = test_client(temp.path().join("apps"));
        fs::create_dir_all(&client.apps_dir).unwrap();
        let matter = make_matter(&temp.path().join("EP-1234"));
        let session_id = session_in(&client, &matter).await;

        let saved_in_matter = |store: AppStore, name: &str| {
            let app = test_app(name);
            client
                .save_app_in(&store, store.scope_for_new(), name, &app)
                .unwrap();
            views_dir(&matter).join(format!("{name}.html")).is_file()
        };

        assert!(saved_in_matter(
            client.store_for_session(&session_id).await,
            "resolved"
        ));
        assert!(!saved_in_matter(client.global_store(), "always-global"));
        assert!(client.apps_dir.join("always-global.html").is_file());
    }

    /// Calibration: a store that lists every `.patbeam/views/` folder, or that
    /// resolves names without the session's matter, shows matter A's view in
    /// matter B.
    #[tokio::test]
    async fn a_view_of_one_matter_is_absent_from_other_sessions_until_it_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let client = test_client(temp.path().join("apps"));
        fs::create_dir_all(&client.apps_dir).unwrap();
        let matter_a = make_matter(&temp.path().join("EP-A"));
        let matter_b = make_matter(&temp.path().join("EP-B"));
        let session_a = session_in(&client, &matter_a).await;
        let session_b = session_in(&client, &matter_b).await;
        let outside = session_in(&client, &temp.path().join("downloads")).await;

        script_new_app(&client, &session_a, "claim-chart").await;
        let (is_error, text) =
            call(&client, &session_a, "create_app", json!({ "prd": "chart" })).await;
        assert!(!is_error, "{text}");
        let uri = "ui://apps/claim-chart".to_string();

        assert_eq!(
            resources(&client, &session_a).await.get(&uri),
            Some(&json!({ "scope": "matter", "kept": false }))
        );
        assert!(read_text(&client, &session_a, "claim-chart")
            .await
            .is_some());

        for other in [&session_b, &outside] {
            assert!(line_of(&list_text(&client, other).await, "claim-chart").is_none());
            assert!(!resources(&client, other).await.contains_key(&uri));
            assert!(read_text(&client, other, "claim-chart").await.is_none());
            let (is_error, _) = call(
                &client,
                other,
                "delete_app",
                json!({ "name": "claim-chart" }),
            )
            .await;
            assert!(is_error);
            let (is_error, _) = call(
                &client,
                other,
                "iterate_app",
                json!({ "name": "claim-chart", "feedback": "x" }),
            )
            .await;
            assert!(is_error);
        }
        assert!(views_dir(&matter_a).join("claim-chart.html").is_file());

        // "Keep" copies the view into the global folder.
        fs::copy(
            views_dir(&matter_a).join("claim-chart.html"),
            client.apps_dir.join("claim-chart.html"),
        )
        .unwrap();

        for other in [&session_b, &outside] {
            assert_eq!(
                resources(&client, other).await.get(&uri),
                Some(&json!({ "scope": "global", "kept": true }))
            );
            assert!(read_text(&client, other, "claim-chart").await.is_some());
        }
        assert!(
            line_of(&list_text(&client, &session_b).await, "claim-chart")
                .unwrap()
                .ends_with("[kept]")
        );
        assert_eq!(
            resources(&client, &session_a).await.get(&uri),
            Some(&json!({ "scope": "matter", "kept": true }))
        );
        assert!(
            line_of(&list_text(&client, &session_a).await, "claim-chart")
                .unwrap()
                .ends_with("[this matter; a kept copy also exists]")
        );
    }

    /// Calibration: the upstream `save_app` (by resource name into
    /// `apps_dir`) writes the iterated view into the global folder, and an
    /// upstream `delete_app` removes the kept copy; both global checks fail.
    #[tokio::test]
    async fn iterate_and_delete_stay_in_the_folder_the_view_came_from() {
        let temp = tempfile::tempdir().unwrap();
        let client = test_client(temp.path().join("apps"));
        fs::create_dir_all(&client.apps_dir).unwrap();
        let matter = make_matter(&temp.path().join("EP-1234"));
        let other = make_matter(&temp.path().join("EP-9999"));
        let session_id = session_in(&client, &matter).await;
        let other_session = session_in(&client, &other).await;

        script_new_app(&client, &session_id, "claim-chart").await;
        let (is_error, text) = call(
            &client,
            &session_id,
            "create_app",
            json!({ "prd": "chart" }),
        )
        .await;
        assert!(!is_error, "{text}");

        // A kept copy with older content, hidden in this matter by the view.
        let kept_path = client.apps_dir.join("claim-chart.html");
        fs::copy(views_dir(&matter).join("claim-chart.html"), &kept_path).unwrap();
        let kept_bytes = fs::read(&kept_path).unwrap();

        let arguments = json!({ "description": "v2", "html": "<html><body>v2</body></html>", "prd": "chart v2" });
        script(
            &client,
            &session_id,
            json!({ "name": "update_app_content", "arguments": arguments }),
        )
        .await;
        let (is_error, text) = call(
            &client,
            &session_id,
            "iterate_app",
            json!({ "name": "claim-chart", "feedback": "v2" }),
        )
        .await;
        assert!(!is_error, "{text}");

        let matter_html = fs::read_to_string(views_dir(&matter).join("claim-chart.html")).unwrap();
        assert!(matter_html.contains("<body>v2</body>"));
        assert_eq!(fs::read(&kept_path).unwrap(), kept_bytes);
        assert!(read_text(&client, &session_id, "claim-chart")
            .await
            .unwrap()
            .contains("v2"));
        assert!(read_text(&client, &other_session, "claim-chart")
            .await
            .unwrap()
            .contains("v1"));

        let (is_error, text) = call(
            &client,
            &session_id,
            "delete_app",
            json!({ "name": "claim-chart" }),
        )
        .await;
        assert!(!is_error, "{text}");
        assert!(!views_dir(&matter).join("claim-chart.html").exists());
        assert_eq!(fs::read(&kept_path).unwrap(), kept_bytes);
        // With the matter view gone, the kept copy shows again.
        assert!(read_text(&client, &session_id, "claim-chart")
            .await
            .unwrap()
            .contains("v1"));

        // The bundled default stays protected in a matter session.
        for tool in ["delete_app", "iterate_app"] {
            let (is_error, text) = call(
                &client,
                &session_id,
                tool,
                json!({ "name": "clock", "feedback": "x" }),
            )
            .await;
            assert!(
                is_error && text.contains("Cannot modify bundled default app"),
                "{text}"
            );
        }
    }

    /// Calibration: a store that creates the views folder when it lists or
    /// reads leaves `.patbeam/views/` in every matter that is only opened.
    #[tokio::test]
    async fn listing_in_a_matter_creates_no_folder() {
        let temp = tempfile::tempdir().unwrap();
        let client = test_client(temp.path().join("apps"));
        fs::create_dir_all(&client.apps_dir).unwrap();
        client.save_app(&test_app("kept-view")).unwrap();
        let matter = make_matter(&temp.path().join("EP-1234"));
        let session_id = session_in(&client, &matter).await;

        assert!(line_of(&list_text(&client, &session_id).await, "kept-view").is_some());
        assert!(resources(&client, &session_id)
            .await
            .contains_key("ui://apps/kept-view"));
        assert!(read_text(&client, &session_id, "kept-view").await.is_some());
        assert!(read_text(&client, &session_id, "missing").await.is_none());
        assert!(!views_dir(&matter).exists());
    }
}
