use super::{
    spawn_acp_server_in_process, Connection, ModelStateFixture, OpenAiFixture, PermissionDecision,
    Session, SessionData, TestConnectionConfig, TestOutput,
};
use agent_client_protocol::schema::v1::{
    ListSessionsResponse, McpServer, SessionUpdate, ToolCallStatus,
};
use async_trait::async_trait;
use futures::StreamExt;
use goose::acp::{AgentConfig, AgentSession};
use goose::config::{GooseMode, PermissionManager};
use goose::conversation::message::{Message, MessageContent};
use goose::permission::Permission;
use goose_test_support::{ExpectedSessionId, IgnoreSessionId, TEST_MODEL};
use oi_kit_acp::client::TurnEvent;
use std::str::FromStr;
use std::sync::Arc;
use strum::VariantNames;
use tokio::sync::Mutex;

pub type NotificationSink = Arc<std::sync::Mutex<Vec<SessionUpdate>>>;

#[allow(dead_code)]
pub struct AcpAgentConnection {
    /// Option so close_session can trigger session/close via Drop.
    agent: Arc<Mutex<Option<AgentSession>>>,
    permission_manager: Arc<PermissionManager>,
    session_counter: usize,
    notification_sink: NotificationSink,
    work_dir: std::path::PathBuf,
    data_root: std::path::PathBuf,
    _openai: OpenAiFixture,
    _temp_dir: Option<tempfile::TempDir>,
    _cwd: Option<tempfile::TempDir>,
}

#[allow(dead_code)]
pub struct AcpAgentSession {
    agent: Arc<Mutex<Option<AgentSession>>>,
    session_id: agent_client_protocol::schema::v1::SessionId,
    notification_sink: NotificationSink,
    work_dir: std::path::PathBuf,
}

impl std::fmt::Debug for AcpAgentSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpAgentSession")
            .field("session_id", &self.session_id)
            .finish()
    }
}

impl AcpAgentSession {
    #[allow(dead_code)]
    async fn send_message(
        &mut self,
        message: Message,
        decision: PermissionDecision,
    ) -> anyhow::Result<TestOutput> {
        let guard = self.agent.lock().await;
        let agent = &guard.as_ref().unwrap().agent;
        self.notification_sink.lock().unwrap().clear();
        let mut events = agent.prompt(&message).await?;
        let mut text = String::new();
        let mut tool_error = false;
        let mut saw_tool = false;

        while let Some(event) = events.next().await {
            match event {
                TurnEvent::Message(message) => {
                    for content in message.content {
                        match content {
                            MessageContent::Text(t) => {
                                text.push_str(&t.text);
                            }
                            MessageContent::ToolResponse(resp) => {
                                saw_tool = true;
                                if let Ok(result) = resp.tool_result {
                                    tool_error |= result.is_error.unwrap_or(false);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                TurnEvent::Permission {
                    id, approval_id, ..
                } => {
                    saw_tool = true;
                    tool_error |= matches!(
                        decision,
                        PermissionDecision::RejectAlways
                            | PermissionDecision::RejectOnce
                            | PermissionDecision::Cancel
                    );
                    assert!(
                        agent
                            .answer_permission(&id, &approval_id, Permission::from(decision))
                            .await
                    );
                }
                TurnEvent::End { .. } => {}
                TurnEvent::Failed(error) => panic!("the prompt failed: {error}"),
            }
        }

        let tool_status = if saw_tool {
            Some(if tool_error {
                ToolCallStatus::Failed
            } else {
                ToolCallStatus::Completed
            })
        } else {
            None
        };

        Ok(TestOutput { text, tool_status })
    }
}

#[async_trait]
impl Connection for AcpAgentConnection {
    type Session = AcpAgentSession;

    fn expected_session_id() -> Arc<dyn ExpectedSessionId> {
        Arc::new(IgnoreSessionId)
    }

    async fn new(config: TestConnectionConfig, openai: OpenAiFixture) -> Self {
        let (data_root, temp_dir) = match config.data_root.as_os_str().is_empty() {
            true => {
                let temp_dir = tempfile::tempdir().unwrap();
                (temp_dir.path().to_path_buf(), Some(temp_dir))
            }
            false => (config.data_root.clone(), None),
        };

        let goose_mode = config.goose_mode;
        let mcp_servers = config.mcp_servers;

        let current_model = config.current_model.clone();
        let (transport, _handle, permission_manager) = spawn_acp_server_in_process(
            openai.uri(),
            &config.builtins,
            data_root.as_path(),
            goose_mode,
            config.provider_factory,
            &current_model,
            config.disable_session_naming,
        )
        .await;

        let cwd_path = config
            .cwd
            .as_ref()
            .map(|td| td.path().to_path_buf())
            .unwrap_or_else(|| data_root.clone());

        let notification_sink: NotificationSink = Arc::new(std::sync::Mutex::new(Vec::new()));
        let agent_config = AgentConfig {
            command: "unused".into(),
            args: vec![],
            env_remove: vec![],
            work_dir: cwd_path.clone(),
            mcp_servers: mcp_servers
                .into_iter()
                .map(|server| match server {
                    McpServer::Stdio(stdio) => oi_kit_acp::client::McpServer::Stdio {
                        name: stdio.name,
                        command: stdio.command.to_string_lossy().into_owned(),
                        args: stdio.args,
                        env: stdio
                            .env
                            .into_iter()
                            .map(|variable| (variable.name, variable.value))
                            .collect(),
                    },
                    McpServer::Http(http) => oi_kit_acp::client::McpServer::Http {
                        name: http.name,
                        url: http.url,
                        headers: http
                            .headers
                            .into_iter()
                            .map(|header| (header.name, header.value))
                            .collect(),
                    },
                    other => panic!("the ACP agent cannot be given {other:?}"),
                })
                .collect(),
            session_config_options: vec![],
            model_config_option_id: None,
            mode_mapping: GooseMode::VARIANTS
                .iter()
                .map(|v| {
                    let mode = GooseMode::from_str(v).unwrap();
                    (mode, vec![mode.to_string()])
                })
                .collect(),
        };

        let (outgoing, incoming) = transport.into_parts();
        let sink_clone = notification_sink.clone();
        let agent = oi_kit_acp::client::testing::connect_observed(outgoing, incoming, move |n| {
            sink_clone.lock().unwrap().push(n.update.clone());
        })
        .await
        .unwrap();
        let agent = AgentSession::open(
            "acp-test".to_string(),
            goose_mode,
            agent_config,
            agent,
            None,
        )
        .await
        .unwrap();

        Self {
            agent: Arc::new(Mutex::new(Some(agent))),
            permission_manager,
            session_counter: 0,
            notification_sink,
            work_dir: cwd_path,
            data_root,
            _openai: openai,
            _temp_dir: temp_dir,
            _cwd: config.cwd,
        }
    }

    async fn new_session(&mut self) -> anyhow::Result<SessionData<AcpAgentSession>> {
        self.session_counter += 1;
        let goose_id = format!("test-session-{}", self.session_counter);

        let models = Some(ModelStateFixture {
            current_model_id: TEST_MODEL.to_string(),
            available_models: self.agent.lock().await.as_ref().unwrap().models()?,
        });

        let session = AcpAgentSession {
            agent: Arc::clone(&self.agent),
            session_id: agent_client_protocol::schema::v1::SessionId::new(goose_id),
            notification_sink: self.notification_sink.clone(),
            work_dir: self.work_dir.clone(),
        };
        self.notification_sink.lock().unwrap().clear();
        Ok(SessionData {
            session,
            models,
            modes: None,
        })
    }

    async fn load_session(
        &mut self,
        _session_id: &str,
        _mcp_servers: Vec<McpServer>,
    ) -> anyhow::Result<SessionData<AcpAgentSession>> {
        Err(agent_client_protocol::Error::internal_error()
            .data("load_session not implemented for the ACP agent fixture")
            .into())
    }

    async fn list_sessions(&self) -> anyhow::Result<ListSessionsResponse> {
        Err(anyhow::anyhow!("not implemented for AcpAgentConnection"))
    }

    async fn close_session(&self, _session_id: &str) -> anyhow::Result<()> {
        // ACP close exists but SessionManager isn't integrated with it; drop the agent instead.
        self.agent.lock().await.take();
        Ok(())
    }

    async fn delete_session(&self, _session_id: &str) -> anyhow::Result<()> {
        Err(anyhow::anyhow!("not implemented for AcpAgentConnection"))
    }

    fn data_root(&self) -> std::path::PathBuf {
        self.data_root.clone()
    }

    async fn set_mode(&self, _session_id: &str, _mode_id: &str) -> anyhow::Result<()> {
        Err(anyhow::anyhow!("not implemented for AcpAgentConnection"))
    }

    async fn set_model(&self, _session_id: &str, _model_id: &str) -> anyhow::Result<()> {
        Err(anyhow::anyhow!("not implemented for AcpAgentConnection"))
    }

    async fn set_config_option(
        &self,
        _session_id: &str,
        _config_id: &str,
        _value: &str,
    ) -> anyhow::Result<()> {
        Err(anyhow::anyhow!("not implemented for AcpAgentConnection"))
    }

    fn reset_openai(&self) {
        self._openai.reset();
    }

    fn reset_permissions(&self) {
        self.permission_manager.clear_permissions();
    }
}

#[async_trait]
impl Session for AcpAgentSession {
    fn session_id(&self) -> &agent_client_protocol::schema::v1::SessionId {
        &self.session_id
    }

    fn work_dir(&self) -> std::path::PathBuf {
        self.work_dir.clone()
    }

    fn session_updates(&self) -> Vec<SessionUpdate> {
        self.notification_sink.lock().unwrap().drain(..).collect()
    }

    fn notifications(&self) -> Vec<super::Notification> {
        super::to_notifications(&self.session_updates())
    }

    async fn prompt(
        &mut self,
        prompt: &str,
        decision: PermissionDecision,
    ) -> anyhow::Result<TestOutput> {
        self.send_message(Message::user().with_text(prompt), decision)
            .await
    }

    async fn prompt_with_image(
        &mut self,
        prompt: &str,
        image_b64: &str,
        mime_type: &str,
        decision: PermissionDecision,
    ) -> anyhow::Result<TestOutput> {
        let message = Message::user()
            .with_image(image_b64, mime_type)
            .with_text(prompt);
        self.send_message(message, decision).await
    }
}
