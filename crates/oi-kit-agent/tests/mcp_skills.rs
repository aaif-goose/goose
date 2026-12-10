#![cfg(not(target_arch = "wasm32"))]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use oi_kit_agent::{
    action_required_manager::ActionRequiredManager,
    extension::{ExtensionConfig, ExtensionResult},
    mcp::{
        client::{ConnectContext, McpCallContext, McpClientTrait},
        ClientContext, Container, ExtensionHost, ExtensionLease, ExtensionManager, ExtensionSet,
        ExtensionSpec, SkillServiceError, MAX_SKILL_LIST_PAGES,
    },
};
use rmcp::model::{
    CallToolResult, ExtensionCapabilities, GetSkillResult, InitializeResult, JsonObject,
    ListSkillsResult, ListToolsResult, ReadResourceResult, ResourceContents, ResultType,
    ServerCapabilities, Skill, SkillFrontmatter, SkillResource, SkillResources,
    SKILLS_EXTENSION_ID,
};
use tokio::sync::Barrier;
use tokio_util::sync::CancellationToken;

const SKILL_URI: &str = "skill://acme/billing/SKILL.md";
const MARKDOWN: &str = "---\nname: billing\ndescription: Billing workflow\n---\n\nDo the work.\n";
const NOTES: &str = "Refunds need a receipt.";

#[derive(Clone, Debug, PartialEq)]
struct Config(&'static str);

impl ExtensionSpec for Config {
    fn name(&self) -> String {
        self.0.to_string()
    }

    fn is_tool_available(&self, _tool: &str) -> bool {
        true
    }

    fn transport(&self) -> Option<&ExtensionConfig> {
        None
    }
}

/// A server that serves `billing` (with a `notes.md` beside it) at any
/// `SKILL.md` URI it is asked for.
#[derive(Clone)]
struct SkillClient {
    info: InitializeResult,
    pages_forever: bool,
    list_gate: Option<Arc<Barrier>>,
    list_calls: Arc<AtomicUsize>,
    reads: Arc<AtomicUsize>,
}

impl SkillClient {
    fn new() -> Self {
        let mut extensions = ExtensionCapabilities::new();
        extensions.insert(SKILLS_EXTENSION_ID.to_string(), JsonObject::new());
        let mut capabilities = ServerCapabilities::default();
        capabilities.extensions = Some(extensions);
        capabilities.resources = Some(Default::default());
        Self {
            info: InitializeResult::new(capabilities),
            pages_forever: false,
            list_gate: None,
            list_calls: Arc::new(AtomicUsize::new(0)),
            reads: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn without_skills() -> Self {
        Self {
            info: InitializeResult::new(ServerCapabilities::default()),
            ..Self::new()
        }
    }

    fn paging_forever(mut self) -> Self {
        self.pages_forever = true;
        self
    }

    fn listing_after(mut self, gate: Arc<Barrier>) -> Self {
        self.list_gate = Some(gate);
        self
    }

    fn manifest(&self, uri: &str, description: &str) -> Skill {
        Skill::new(
            uri,
            SkillFrontmatter::new("billing", description),
            SkillResources::Files(vec![
                SkillResource::from_bytes(uri, MARKDOWN.as_bytes()),
                SkillResource::from_bytes(uri.replace("SKILL.md", "notes.md"), NOTES.as_bytes()),
            ]),
        )
    }
}

#[async_trait]
impl McpClientTrait for SkillClient {
    async fn list_tools(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListToolsResult, rmcp::ServiceError> {
        Ok(ListToolsResult::default())
    }

    async fn call_tool(
        &self,
        _ctx: &McpCallContext,
        _name: &str,
        _arguments: Option<JsonObject>,
        _cancel_token: CancellationToken,
    ) -> Result<CallToolResult, rmcp::ServiceError> {
        Ok(CallToolResult::success(vec![]))
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }

    async fn list_skills(
        &self,
        _session_id: &str,
        _cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListSkillsResult, rmcp::ServiceError> {
        if let Some(gate) = &self.list_gate {
            gate.wait().await;
        }
        let page = self.list_calls.fetch_add(1, Ordering::SeqCst);
        Ok(ListSkillsResult {
            result_type: Some(ResultType::COMPLETE),
            ttl_ms: Some(300_000),
            skills: if self.pages_forever {
                Vec::new()
            } else {
                vec![self.manifest(SKILL_URI, "Billing workflow")]
            },
            next_cursor: self.pages_forever.then(|| format!("page-{page}")),
            ..Default::default()
        })
    }

    async fn get_skill(
        &self,
        _session_id: &str,
        uri: &str,
        _cancel_token: CancellationToken,
    ) -> Result<GetSkillResult, rmcp::ServiceError> {
        Ok(GetSkillResult::new(self.manifest(uri, "Billing workflow")).with_ttl_ms(300_000))
    }

    async fn read_resource(
        &self,
        _session_id: &str,
        uri: &str,
        _cancel_token: CancellationToken,
    ) -> Result<ReadResourceResult, rmcp::ServiceError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let text = if uri.ends_with("/notes.md") {
            NOTES
        } else {
            MARKDOWN
        };
        Ok(ReadResourceResult::new(vec![ResourceContents::text(
            text, uri,
        )]))
    }
}

struct Servers(HashMap<&'static str, SkillClient>);

#[async_trait]
impl ExtensionHost<Config> for Servers {
    async fn connect(
        &self,
        config: &Config,
        _container: Option<&Container>,
        _ctx: ConnectContext,
    ) -> ExtensionResult<Box<dyn McpClientTrait>> {
        Ok(Box::new(self.0[config.0].clone()))
    }
}

fn manager(servers: &[(&'static str, SkillClient)]) -> Arc<ExtensionManager<Config>> {
    Arc::new(ExtensionManager::new(
        Arc::new(Servers(servers.iter().cloned().collect())),
        Arc::new(ActionRequiredManager::new()),
        ClientContext::new("test", "1"),
    ))
}

/// The manager must outlive the lease: its slots start extensions through it.
async fn lease(
    servers: &[(&'static str, SkillClient)],
) -> (Arc<ExtensionManager<Config>>, ExtensionLease<Config>) {
    let configs = servers.iter().map(|(name, _)| Config(name)).collect();
    let manager = manager(servers);
    let lease = manager
        .resolve(&ExtensionSet::new("scope", None, configs).unwrap())
        .await;
    (manager, lease)
}

#[tokio::test]
async fn the_lease_lists_gets_and_reads_skills() {
    let client = SkillClient::new();
    let (_manager, lease) = lease(&[("acme", client.clone())]).await;

    let listed = lease.skills().await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].extension_name, "acme");
    assert_eq!(lease.skills().await.len(), 1);
    assert_eq!(
        client.list_calls.load(Ordering::SeqCst),
        1,
        "a second listing within ttlMs is served from the cache"
    );
    let got = lease
        .get_skill("acme", SKILL_URI, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(got.skill.uri, SKILL_URI);
    let ResourceContents::TextResourceContents { text, .. } = lease
        .read_skill_resource("acme", SKILL_URI, CancellationToken::new())
        .await
        .unwrap()
    else {
        panic!("expected text");
    };
    assert_eq!(text, MARKDOWN);
}

#[tokio::test]
async fn a_listing_stops_at_the_page_budget_and_is_not_retried_at_once() {
    let client = SkillClient::new().paging_forever();
    let (_manager, lease) = lease(&[("endless", client.clone())]).await;

    assert!(lease.skills().await.is_empty());
    assert_eq!(
        client.list_calls.load(Ordering::SeqCst),
        MAX_SKILL_LIST_PAGES
    );
    assert!(lease.skills().await.is_empty());
    assert_eq!(
        client.list_calls.load(Ordering::SeqCst),
        MAX_SKILL_LIST_PAGES
    );
}

#[tokio::test]
async fn extensions_without_the_skills_extension_are_not_asked() {
    let client = SkillClient::without_skills();
    let (_manager, lease) = lease(&[("plain", client.clone())]).await;

    assert!(lease.skills().await.is_empty());
    assert_eq!(client.list_calls.load(Ordering::SeqCst), 0);
    assert!(matches!(
        lease
            .get_skill("plain", SKILL_URI, CancellationToken::new())
            .await,
        Err(SkillServiceError::Unavailable { .. })
    ));
}

#[tokio::test]
async fn servers_are_listed_concurrently() {
    // Each listing waits for the other, so listing one at a time never ends.
    let both = Arc::new(Barrier::new(2));
    let (_manager, lease) = lease(&[
        ("first", SkillClient::new().listing_after(Arc::clone(&both))),
        ("second", SkillClient::new().listing_after(both)),
    ])
    .await;

    let listed = tokio::time::timeout(Duration::from_secs(5), lease.skills())
        .await
        .expect("listings ran one after the other");
    assert_eq!(listed.len(), 2);
}
