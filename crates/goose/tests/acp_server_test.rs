#![recursion_limit = "256"]
#[allow(dead_code)]
#[path = "acp_common_tests/mod.rs"]
mod common_tests;
use agent_client_protocol::schema::v1::{
    AvailableCommandInput, ContentBlock, ContentChunk, HttpHeader, InitializeRequest,
    ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, McpServer, McpServerHttp,
    NewSessionRequest, PromptRequest, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigOptionValue, SessionConfigSelectOption,
    SessionConfigSelectOptions, SessionId, SessionInfo, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, StopReason, TextContent, ToolCallStatus, UsageUpdate,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::{Agent, ByteStreams, Client, ConnectionTo, ErrorCode};
use common_tests::fixtures::server::{
    assert_session_response_precedes_available_commands, AcpServerConnection,
};
use common_tests::fixtures::{
    assert_notifications, run_test, spawn_acp_server_in_process, start_test_acp_server, Connection,
    Notification, OpenAiFixture, PermissionDecision, Session, SessionData, TestConnectionConfig,
};
#[cfg(feature = "code-mode")]
use common_tests::run_prompt_codemode;
use common_tests::{
    run_close_session, run_config_mcp, run_config_option_mode_set, run_config_option_model_set,
    run_delete_session, run_initialize_doesnt_hit_provider, run_list_sessions, run_load_mode,
    run_load_model, run_load_session_error, run_load_session_mcp,
    run_load_session_replays_image_attachment, run_mode_set, run_model_list, run_model_set,
    run_model_set_error_session_not_found, run_new_session_returns_initial_config,
    run_new_session_uses_current_config_mode, run_permission_persistence, run_prompt_basic,
    run_prompt_error, run_prompt_image, run_prompt_image_attachment, run_prompt_mcp,
    run_prompt_model_mismatch, run_prompt_skill, run_session_name_update_notification, run_shell,
    run_write_file, GENERATED_SESSION_TITLE, OPENAI_SESSION_NAME_RESPONSE, TURN_CONTEXT_OPEN,
};
use goose::acp::{AgentConfig, AgentSession, ACP_CURRENT_MODEL};
use goose::agents::provider_manager::Backend;
use goose::config::GooseMode;
use goose::conversation::message::{Message, MessageMetadata};
use goose::custom_requests::{
    GetSessionInfoRequest, GetSessionInfoResponse, ListSlashCommandsRequest,
    UpdateSessionProjectRequest,
};
use goose::providers::base::{MessageStream, Provider};
use goose::recipe::{Recipe, Settings};
use goose::recipe_deeplink;
use goose::session::{SessionManager, SessionType};
use goose_test_support::{McpFixture, FAKE_CODE, TEST_MODEL};
use oi_kit_acp::client::testing::{MockAgent, Step};
use oi_kit_acp::client::AcpAgent;
use oi_kit_providers::{errors::ProviderError, model::ModelConfig};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

tests_config_option_set_error!(AcpServerConnection);
tests_mode_set_error!(AcpServerConnection);

async fn seed_list_sessions(data_root: &Path, working_dir: &Path, count: usize) {
    let session_manager = SessionManager::new(data_root.to_path_buf());
    for index in 0..count {
        let session = session_manager
            .create_session(
                working_dir.to_path_buf(),
                format!("Seed session {index}"),
                SessionType::Acp,
                GooseMode::default(),
            )
            .await
            .unwrap();
        session_manager
            .add_message(&session.id, &Message::user().with_text("hello"))
            .await
            .unwrap();
    }
}

async fn seed_list_session_with_message(
    data_root: &Path,
    working_dir: &Path,
    name: &str,
    session_type: SessionType,
    message: &str,
) {
    let session_manager = SessionManager::new(data_root.to_path_buf());
    let session = session_manager
        .create_session(
            working_dir.to_path_buf(),
            name.to_string(),
            session_type,
            GooseMode::default(),
        )
        .await
        .unwrap();
    session_manager
        .add_message(&session.id, &Message::user().with_text(message))
        .await
        .unwrap();
}

async fn new_connection(data_root: &Path) -> AcpServerConnection {
    let openai = OpenAiFixture::new(
        vec![],
        <AcpServerConnection as Connection>::expected_session_id(),
    )
    .await;
    <AcpServerConnection as Connection>::new(
        TestConnectionConfig {
            data_root: data_root.to_path_buf(),
            ..Default::default()
        },
        openai,
    )
    .await
}

async fn list_sessions_request(
    conn: &AcpServerConnection,
    request: ListSessionsRequest,
) -> anyhow::Result<ListSessionsResponse> {
    conn.cx()
        .send_request(request)
        .block_task()
        .await
        .map_err(Into::into)
}

async fn get_session_info_request(
    conn: &AcpServerConnection,
    request: GetSessionInfoRequest,
) -> anyhow::Result<GetSessionInfoResponse> {
    conn.cx()
        .send_request(request)
        .block_task()
        .await
        .map_err(Into::into)
}

fn assert_invalid_params(error: anyhow::Error) {
    let acp_error = error.downcast::<agent_client_protocol::Error>().unwrap();
    assert_eq!(acp_error.code, ErrorCode::InvalidParams);
}

fn session_title_meta(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    let mut meta = serde_json::Map::new();
    meta.insert("sessionTitle".to_string(), value);
    meta
}

async fn new_session_with_meta(
    conn: &AcpServerConnection,
    work_dir: &Path,
    meta: serde_json::Map<String, serde_json::Value>,
) -> anyhow::Result<String> {
    let response = conn
        .cx()
        .send_request(NewSessionRequest::new(work_dir).meta(meta))
        .block_task()
        .await?;
    Ok(response.session_id.0.to_string())
}

/// Returns the session's title and whether it is recorded as user-set.
async fn session_title(conn: &AcpServerConnection, session_id: &str) -> (String, bool) {
    let response = get_session_info_request(
        conn,
        GetSessionInfoRequest {
            session_id: session_id.to_string(),
        },
    )
    .await
    .unwrap();
    let user_set_name = response
        .session
        .meta
        .as_ref()
        .and_then(|meta| meta.get("userSetName"))
        .and_then(serde_json::Value::as_bool)
        .expect("session info should include userSetName");
    (
        response
            .session
            .title
            .expect("session info should include a title"),
        user_set_name,
    )
}

fn include_last_message_snippet_meta(
    value: serde_json::Value,
) -> serde_json::Map<String, serde_json::Value> {
    let mut goose = serde_json::Map::new();
    goose.insert("includeLastMessageSnippet".to_string(), value);

    let mut meta = serde_json::Map::new();
    meta.insert("goose".to_string(), serde_json::Value::Object(goose));
    meta
}

fn last_message_snippet(session: &SessionInfo) -> Option<&str> {
    session
        .meta
        .as_ref()
        .and_then(|meta| meta.get("lastMessageSnippet"))
        .and_then(serde_json::Value::as_str)
}

#[test]
fn test_config_mcp() {
    run_test(async { run_config_mcp::<AcpServerConnection>().await });
}

#[test]
fn test_config_option_mode_set() {
    run_test(async { run_config_option_mode_set::<AcpServerConnection>().await });
}

#[test]
fn test_list_sessions() {
    run_test(async { run_list_sessions::<AcpServerConnection>().await });
}

#[test]
fn test_list_sessions_emits_computed_snippet() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/acp-session-list-snippet");
        let session_manager = SessionManager::new(data_root.path().to_path_buf());
        let session = session_manager
            .create_session(
                cwd.to_path_buf(),
                "Live subtitle".to_string(),
                SessionType::Acp,
                GooseMode::default(),
            )
            .await
            .unwrap();
        session_manager
            .add_message(
                &session.id,
                &Message::user().with_text("**raw** _markdown_ subtitle"),
            )
            .await
            .unwrap();
        session_manager
            .add_message(
                &session.id,
                &Message::assistant()
                    .with_text("hidden newer text")
                    .with_metadata(MessageMetadata::agent_only()),
            )
            .await
            .unwrap();

        let conn = new_connection(data_root.path()).await;
        let response = list_sessions_request(
            &conn,
            ListSessionsRequest::new()
                .meta(include_last_message_snippet_meta(serde_json::Value::Null)),
        )
        .await
        .unwrap();

        assert_eq!(response.sessions.len(), 1);
        assert_eq!(last_message_snippet(&response.sessions[0]), None);

        let response = list_sessions_request(
            &conn,
            ListSessionsRequest::new().meta(include_last_message_snippet_meta(
                serde_json::Value::Bool(false),
            )),
        )
        .await
        .unwrap();

        assert_eq!(response.sessions.len(), 1);
        assert_eq!(last_message_snippet(&response.sessions[0]), None);

        let response = list_sessions_request(
            &conn,
            ListSessionsRequest::new().meta(include_last_message_snippet_meta(
                serde_json::Value::Bool(true),
            )),
        )
        .await
        .unwrap();

        assert_eq!(response.sessions.len(), 1);
        assert_eq!(
            last_message_snippet(&response.sessions[0]),
            Some("**raw** _markdown_ subtitle")
        );
    });
}

#[test]
fn test_list_sessions_pagination() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        seed_list_sessions(data_root.path(), Path::new("/tmp/acp-session-list"), 51).await;
        let conn = new_connection(data_root.path()).await;

        let first = list_sessions_request(&conn, ListSessionsRequest::new())
            .await
            .unwrap();
        assert_eq!(first.sessions.len(), 50);
        assert!(first
            .sessions
            .iter()
            .all(|session| last_message_snippet(session).is_none()));

        let second = list_sessions_request(
            &conn,
            ListSessionsRequest::new()
                .cursor(first.next_cursor.clone().unwrap())
                .meta(include_last_message_snippet_meta(serde_json::Value::Bool(
                    true,
                ))),
        )
        .await
        .unwrap();
        assert_eq!(second.sessions.len(), 1);
        assert!(second.next_cursor.is_none());
        assert_eq!(last_message_snippet(&second.sessions[0]), Some("hello"));

        let second_id = &second.sessions[0].session_id;
        assert!(first
            .sessions
            .iter()
            .all(|session| session.session_id != *second_id));
    });
}

#[test]
fn test_list_sessions_query_filters_results() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/acp-session-list");
        seed_list_session_with_message(
            data_root.path(),
            cwd,
            "Postgres session",
            SessionType::Acp,
            "Discuss Postgres migrations",
        )
        .await;
        seed_list_session_with_message(
            data_root.path(),
            cwd,
            "Mobile session",
            SessionType::Acp,
            "Plan the mobile release",
        )
        .await;
        let conn = new_connection(data_root.path()).await;

        let mut meta = serde_json::Map::new();
        meta.insert(
            "query".to_string(),
            serde_json::Value::String("postgres".to_string()),
        );
        let response = list_sessions_request(&conn, ListSessionsRequest::new().meta(meta))
            .await
            .unwrap();

        assert_eq!(response.sessions.len(), 1);
        assert_eq!(
            response.sessions[0].title.as_deref(),
            Some("Postgres session")
        );
        assert!(response.next_cursor.is_none());
    });
}

#[test]
fn test_list_sessions_types_override_filters_results() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/acp-session-list");
        seed_list_session_with_message(
            data_root.path(),
            cwd,
            "ACP session",
            SessionType::Acp,
            "ACP message",
        )
        .await;
        seed_list_session_with_message(
            data_root.path(),
            cwd,
            "User session",
            SessionType::User,
            "User message",
        )
        .await;
        let conn = new_connection(data_root.path()).await;

        let mut meta = serde_json::Map::new();
        meta.insert(
            "types".to_string(),
            serde_json::Value::Array(vec![serde_json::Value::String("user".to_string())]),
        );
        let response = list_sessions_request(&conn, ListSessionsRequest::new().meta(meta))
            .await
            .unwrap();

        assert_eq!(response.sessions.len(), 1);
        assert_eq!(response.sessions[0].title.as_deref(), Some("User session"));
        assert!(response.next_cursor.is_none());
    });
}

#[test]
fn test_list_sessions_types_rejects_internal_session_types() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;

        for session_type in ["hidden", "sub_agent"] {
            let mut meta = serde_json::Map::new();
            meta.insert(
                "types".to_string(),
                serde_json::Value::Array(vec![serde_json::Value::String(session_type.to_string())]),
            );

            let error = list_sessions_request(&conn, ListSessionsRequest::new().meta(meta))
                .await
                .unwrap_err();
            assert_invalid_params(error);
        }
    });
}

#[test]
fn test_list_sessions_invalid_params() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let other_cwd = tempfile::tempdir().unwrap();
        seed_list_sessions(data_root.path(), cwd.path(), 51).await;
        let conn = new_connection(data_root.path()).await;

        let error =
            list_sessions_request(&conn, ListSessionsRequest::new().cursor("*".to_string()))
                .await
                .unwrap_err();
        assert_invalid_params(error);

        let error = list_sessions_request(
            &conn,
            ListSessionsRequest::new().cwd(std::path::PathBuf::from("relative/path")),
        )
        .await
        .unwrap_err();
        assert_invalid_params(error);

        let first = list_sessions_request(&conn, ListSessionsRequest::new().cwd(cwd.path()))
            .await
            .unwrap();

        let error = list_sessions_request(
            &conn,
            ListSessionsRequest::new()
                .cwd(other_cwd.path())
                .cursor(first.next_cursor.unwrap()),
        )
        .await
        .unwrap_err();
        assert_invalid_params(error);

        let error = list_sessions_request(
            &conn,
            ListSessionsRequest::new().meta(include_last_message_snippet_meta(
                serde_json::Value::String("true".to_string()),
            )),
        )
        .await
        .unwrap_err();
        assert_invalid_params(error);
    });
}

#[test]
fn test_get_session_info() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/acp-session-info");
        let session_manager = SessionManager::new(data_root.path().to_path_buf());
        let session = session_manager
            .create_session(
                cwd.to_path_buf(),
                "Session info".to_string(),
                SessionType::Acp,
                GooseMode::default(),
            )
            .await
            .unwrap();
        session_manager
            .add_message(&session.id, &Message::user().with_text("hello"))
            .await
            .unwrap();
        let conn = new_connection(data_root.path()).await;

        let response = get_session_info_request(
            &conn,
            GetSessionInfoRequest {
                session_id: session.id.clone(),
            },
        )
        .await
        .unwrap();

        assert_eq!(
            response.session.session_id,
            agent_client_protocol::schema::v1::SessionId::new(session.id)
        );
        assert_eq!(response.session.cwd, cwd.to_path_buf());
        assert_eq!(response.session.title.as_deref(), Some("Session info"));
        assert!(response.session.updated_at.is_some());

        let meta = response
            .session
            .meta
            .expect("session info should include meta");
        assert!(meta.get("createdAt").and_then(|v| v.as_str()).is_some());
        assert_eq!(meta.get("messageCount"), Some(&serde_json::json!(1)));
        assert_eq!(meta.get("userSetName"), Some(&serde_json::json!(false)));
        assert_eq!(meta.get("sessionType"), Some(&serde_json::json!("acp")));
        assert_eq!(meta.get("hasRecipe"), Some(&serde_json::json!(false)));
    });
}

#[test]
fn test_update_session_project_rejects_hidden_session_types() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let working_dir = tempfile::tempdir().unwrap();
        let session_manager = SessionManager::new(data_root.path().to_path_buf());
        let mut hidden_sessions = Vec::new();

        for session_type in [
            SessionType::Gateway,
            SessionType::SubAgent,
            SessionType::Hidden,
            SessionType::Terminal,
        ] {
            hidden_sessions.push(
                session_manager
                    .create_session(
                        working_dir.path().to_path_buf(),
                        format!("{session_type} session"),
                        session_type,
                        GooseMode::default(),
                    )
                    .await
                    .unwrap(),
            );
        }

        let conn = new_connection(data_root.path()).await;
        for session in hidden_sessions {
            let error = conn
                .cx()
                .send_request(UpdateSessionProjectRequest {
                    session_id: session.id.clone(),
                    project_id: Some("untrusted-project".to_string()),
                })
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::ResourceNotFound);

            let stored = session_manager
                .get_session(&session.id, false)
                .await
                .unwrap();
            assert_eq!(stored.project_id, None);
        }
    });
}

#[test]
fn test_update_session_project_rejects_unknown_persisted_session_type() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let working_dir = tempfile::tempdir().unwrap();
        let session_manager = SessionManager::new(data_root.path().to_path_buf());
        let session = session_manager
            .create_session(
                working_dir.path().to_path_buf(),
                "Future session".to_string(),
                SessionType::User,
                GooseMode::default(),
            )
            .await
            .unwrap();
        let db_path = data_root
            .path()
            .join(goose::session::session_manager::SESSIONS_FOLDER)
            .join(goose::session::session_manager::DB_NAME);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(db_path))
            .await
            .unwrap();
        sqlx::query("UPDATE sessions SET session_type = 'future_type' WHERE id = ?")
            .bind(&session.id)
            .execute(&pool)
            .await
            .unwrap();

        assert_eq!(
            session_manager
                .get_session(&session.id, false)
                .await
                .unwrap()
                .session_type,
            SessionType::User
        );

        let conn = new_connection(data_root.path()).await;
        let error = conn
            .cx()
            .send_request(UpdateSessionProjectRequest {
                session_id: session.id.clone(),
                project_id: Some("untrusted-project".to_string()),
            })
            .block_task()
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ResourceNotFound);

        let project_id =
            sqlx::query_scalar::<_, Option<String>>("SELECT project_id FROM sessions WHERE id = ?")
                .bind(&session.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(project_id, None);
    });
}

#[test]
fn test_update_session_project_allows_visible_session_types() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let working_dir = tempfile::tempdir().unwrap();
        let session_manager = SessionManager::new(data_root.path().to_path_buf());
        let mut visible_sessions = Vec::new();

        for session_type in [SessionType::User, SessionType::Scheduled, SessionType::Acp] {
            visible_sessions.push(
                session_manager
                    .create_session(
                        working_dir.path().to_path_buf(),
                        format!("{session_type} session"),
                        session_type,
                        GooseMode::default(),
                    )
                    .await
                    .unwrap(),
            );
        }

        let conn = new_connection(data_root.path()).await;
        for session in visible_sessions {
            conn.cx()
                .send_request(UpdateSessionProjectRequest {
                    session_id: session.id.clone(),
                    project_id: Some("project".to_string()),
                })
                .block_task()
                .await
                .unwrap();
            assert_eq!(
                session_manager
                    .get_session(&session.id, false)
                    .await
                    .unwrap()
                    .project_id,
                Some("project".to_string())
            );

            conn.cx()
                .send_request(UpdateSessionProjectRequest {
                    session_id: session.id.clone(),
                    project_id: None,
                })
                .block_task()
                .await
                .unwrap();
            assert_eq!(
                session_manager
                    .get_session(&session.id, false)
                    .await
                    .unwrap()
                    .project_id,
                None
            );
        }
    });
}

#[test]
fn test_session_name_update_notification() {
    run_test(async { run_session_name_update_notification::<AcpServerConnection>().await });
}

#[test]
fn test_close_session() {
    run_test(async { run_close_session::<AcpServerConnection>().await });
}

#[test]
fn test_config_option_model_set() {
    run_test(async { run_config_option_model_set::<AcpServerConnection>().await });
}

#[test]
fn test_config_option_thinking_effort_set() {
    run_test(async {
        let openai = OpenAiFixture::new(
            vec![],
            <AcpServerConnection as Connection>::expected_session_id(),
        )
        .await;
        let mut conn = <AcpServerConnection as Connection>::new(
            TestConnectionConfig {
                current_model: "claude-sonnet-4".to_string(),
                ..Default::default()
            },
            openai,
        )
        .await;
        let data = conn.new_session().await.unwrap();

        let response = conn
            .cx()
            .send_request(SetSessionConfigOptionRequest::new(
                data.session.session_id().clone(),
                "thinking_effort".to_string(),
                SessionConfigOptionValue::value_id("high".to_string()),
            ))
            .block_task()
            .await
            .unwrap();

        let option = response
            .config_options
            .iter()
            .find(|option| option.id.0.as_ref() == "thinking_effort")
            .expect("thinking_effort option");
        assert_eq!(
            option.category,
            Some(SessionConfigOptionCategory::ThoughtLevel)
        );
        let select = match &option.kind {
            SessionConfigKind::Select(select) => select,
            _ => panic!("thinking_effort should be a select option"),
        };

        assert_eq!(select.current_value.0.as_ref(), "high");
    });
}

#[test]
fn test_config_option_non_value_id_returns_error_and_keeps_connection() {
    run_test(async {
        let openai = OpenAiFixture::new(
            vec![],
            <AcpServerConnection as Connection>::expected_session_id(),
        )
        .await;
        let mut conn =
            <AcpServerConnection as Connection>::new(TestConnectionConfig::default(), openai).await;
        let data = conn.new_session().await.unwrap();

        let err = conn
            .cx()
            .send_request(SetSessionConfigOptionRequest::new(
                data.session.session_id().clone(),
                "mode".to_string(),
                SessionConfigOptionValue::boolean(true),
            ))
            .block_task()
            .await
            .unwrap_err();
        assert_eq!(
            err,
            agent_client_protocol::Error::invalid_params().data("Expected a value ID")
        );

        conn.cx()
            .send_request(ListSessionsRequest::new())
            .block_task()
            .await
            .expect("connection should survive an invalid set_config_option");
    });
}

#[test]
fn test_delete_session() {
    run_test(async { run_delete_session::<AcpServerConnection>().await });
}

#[test]
fn test_write_file() {
    run_test(async { run_write_file::<AcpServerConnection>().await });
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteApprovalCase {
    Create,
    Overwrite,
    Retarget,
    WriteOnly,
    AlwaysAllow,
    LaterDenial,
}

#[cfg(unix)]
#[test_case::test_case(WriteApprovalCase::Create; "create")]
#[test_case::test_case(WriteApprovalCase::Overwrite; "overwrite")]
#[test_case::test_case(WriteApprovalCase::Retarget; "changed destination")]
#[cfg_attr(target_os = "macos", test_case::test_case(WriteApprovalCase::WriteOnly; "write only overwrite"))]
#[test_case::test_case(WriteApprovalCase::AlwaysAllow; "successful always allow")]
#[test_case::test_case(WriteApprovalCase::LaterDenial; "later denial stays in effect")]
fn test_write_approval_destination(case: WriteApprovalCase) {
    use agent_client_protocol::schema::v1::{
        InitializeRequest, PermissionOptionKind, RequestPermissionRequest, SessionNotification,
    };
    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::{Agent, ByteStreams, Client, ConnectionTo};
    use common_tests::fixtures::map_permission_response;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::time::Duration;

    run_test(async move {
        let overwrite = case != WriteApprovalCase::Create;
        let data_root = tempfile::tempdir().unwrap();
        let work_dir = tempfile::tempdir().unwrap();
        let work_path = work_dir.path().canonicalize().unwrap();
        let approved_dir = work_path.join("approved");
        let other_dir = work_path.join("other");
        fs::create_dir(&approved_dir).unwrap();
        fs::create_dir(&other_dir).unwrap();
        let alias = work_path.join("alias");
        symlink(&approved_dir, &alias).unwrap();
        let approved_file = approved_dir.join("note.txt");
        let other_file = other_dir.join("note.txt");
        if overwrite {
            fs::write(&approved_file, "original").unwrap();
        }
        if case == WriteApprovalCase::WriteOnly {
            fs::set_permissions(&approved_file, fs::Permissions::from_mode(0o200)).unwrap();
            assert_eq!(
                fs::File::open(&approved_file).unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
        fs::write(&other_file, "untouched").unwrap();

        let action = if overwrite { "Wrote" } else { "Created" };
        let expected_result = if case == WriteApprovalCase::Retarget {
            "Request fresh approval".to_string()
        } else {
            format!("{action} {}", approved_file.display())
        };
        const PROMPT: &str = "Write the approval fixture";
        let stream = if case == WriteApprovalCase::LaterDenial {
            concat!(
                r#"data: {"id":"write","model":"gpt-4.1","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-write","type":"function","function":{"name":"write","arguments":"{\"path\":\"alias/note.txt\",\"content\":\"approved content\"}"}},{"index":1,"id":"call-denied","type":"function","function":{"name":"write","arguments":"{\"path\":\"other/note.txt\",\"content\":\"denied content\"}"}}]},"finish_reason":"tool_calls"}]}"#,
                "\n\ndata: [DONE]\n\n"
            )
        } else {
            concat!(
                r#"data: {"id":"write","model":"gpt-4.1","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-write","type":"function","function":{"name":"write","arguments":"{\"path\":\"alias/note.txt\",\"content\":\"approved content\"}"}}]},"finish_reason":"tool_calls"}]}"#,
                "\n\ndata: [DONE]\n\n"
            )
        };
        let openai = OpenAiFixture::new(
            vec![
                (PROMPT.to_string(), stream),
                (
                    expected_result,
                    include_str!("acp_test_data/openai_tool_result.txt"),
                ),
            ],
            AcpServerConnection::expected_session_id(),
        )
        .await;
        let (transport, _server, permission_manager) = spawn_acp_server_in_process(
            openai.uri(),
            &["developer".to_string()],
            data_root.path(),
            GooseMode::Approve,
            None,
            goose_test_support::TEST_MODEL,
            true,
        )
        .await;
        let approved_path = approved_file.to_str().unwrap().to_owned();
        let denied_path = other_file.to_str().unwrap().to_owned();
        let (outgoing, incoming) = transport.into_parts();
        tokio::time::timeout(
            Duration::from_secs(15),
            Client
                .builder()
                .on_receive_notification(
                    |_: SessionNotification, _| async { Ok(()) },
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async move |request: RequestPermissionRequest, responder, _| {
                        assert!(request.tool_call.fields.content.is_none());
                        assert!(request
                            .options
                            .iter()
                            .any(|option| option.kind == PermissionOptionKind::AllowAlways));
                        let path = if request.tool_call.tool_call_id.0.as_ref() == "call-denied" {
                            &denied_path
                        } else {
                            &approved_path
                        };
                        assert_eq!(
                            request.tool_call.fields.raw_input.as_ref().unwrap()["path"],
                            path.as_str()
                        );
                        let decision = if path == &denied_path {
                            PermissionDecision::RejectAlways
                        } else if case == WriteApprovalCase::Retarget {
                            fs::remove_file(&alias).unwrap();
                            symlink(&other_dir, &alias).unwrap();
                            PermissionDecision::AllowAlways
                        } else if matches!(
                            case,
                            WriteApprovalCase::AlwaysAllow | WriteApprovalCase::LaterDenial
                        ) {
                            PermissionDecision::AllowAlways
                        } else {
                            PermissionDecision::AllowOnce
                        };
                        responder.respond(map_permission_response(&request, decision))
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(
                    ByteStreams::new(outgoing, incoming),
                    async move |cx: ConnectionTo<Agent>| {
                        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                            .block_task()
                            .await?;
                        let session = cx
                            .send_request(NewSessionRequest::new(work_path))
                            .block_task()
                            .await?;
                        let response = cx
                            .send_request(PromptRequest::new(
                                session.session_id,
                                vec![ContentBlock::Text(TextContent::new(PROMPT))],
                            ))
                            .block_task()
                            .await?;
                        assert_eq!(response.stop_reason, StopReason::EndTurn);
                        Ok(())
                    },
                ),
        )
        .await
        .expect("approved write timed out")
        .unwrap();

        assert_eq!(fs::read_to_string(other_file).unwrap(), "untouched");
        if case == WriteApprovalCase::WriteOnly {
            fs::set_permissions(&approved_file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        if case == WriteApprovalCase::Retarget {
            assert_eq!(fs::read_to_string(approved_file).unwrap(), "original");
            assert_eq!(permission_manager.get_user_permission("write"), None);
        } else {
            assert_eq!(
                fs::read_to_string(approved_file).unwrap(),
                "approved content"
            );
        }
        use goose::config::permission::PermissionLevel;
        let expected_permission = match case {
            WriteApprovalCase::AlwaysAllow => Some(PermissionLevel::AlwaysAllow),
            WriteApprovalCase::LaterDenial => Some(PermissionLevel::NeverAllow),
            _ => None,
        };
        assert_eq!(
            permission_manager.get_user_permission("write"),
            expected_permission
        );
    });
}

#[test]
fn test_initialize_doesnt_hit_provider() {
    run_test(async { run_initialize_doesnt_hit_provider::<AcpServerConnection>().await });
}

#[test]
fn test_load_mode() {
    run_test(async { run_load_mode::<AcpServerConnection>().await });
}

#[test]
fn test_load_model() {
    run_test(async { run_load_model::<AcpServerConnection>().await });
}

#[test]
fn test_load_session_error_session_not_found() {
    run_test(async { run_load_session_error::<AcpServerConnection>().await });
}

#[test]
fn test_load_session_mcp() {
    run_test(async { run_load_session_mcp::<AcpServerConnection>().await });
}

#[test]
fn test_load_session_replays_image_attachment() {
    run_test(async { run_load_session_replays_image_attachment::<AcpServerConnection>().await });
}

async fn seed_session_awaiting_approval(data_root: &Path, session_type: SessionType) -> String {
    let session_manager = SessionManager::new(data_root.to_path_buf());
    let session = session_manager
        .create_session(
            data_root.to_path_buf(),
            "Awaiting approval".to_string(),
            session_type,
            GooseMode::default(),
        )
        .await
        .unwrap();
    for message in [
        Message::user().with_text("run the tool"),
        Message::assistant().with_action_required(
            "approval",
            "tool".to_string(),
            Default::default(),
            None,
        ),
    ] {
        session_manager
            .add_message(&session.id, &message)
            .await
            .unwrap();
    }
    session.id
}

fn starts_a_run(updates: &[SessionUpdate]) -> bool {
    updates.iter().any(|update| match update {
        SessionUpdate::SessionInfoUpdate(info) => info
            .meta
            .as_ref()
            .and_then(|meta| meta.get("goose"))
            .and_then(|goose| goose.get("activeRunId"))
            .is_some_and(serde_json::Value::is_string),
        _ => false,
    })
}

#[test]
fn test_load_session_resumes_pending_approval_except_for_subagents() {
    run_test(async {
        for (session_type, resumes) in [(SessionType::Acp, true), (SessionType::SubAgent, false)] {
            let data_root = tempfile::tempdir().unwrap();
            let session_id = seed_session_awaiting_approval(data_root.path(), session_type).await;
            let mut conn = new_connection(data_root.path()).await;

            let SessionData { session, .. } = conn.load_session(&session_id, vec![]).await.unwrap();

            assert_eq!(
                starts_a_run(&session.session_updates()),
                resumes,
                "{session_type:?}"
            );
        }
    });
}

fn select_option(id: &str, values: &[&str]) -> SessionConfigOption {
    SessionConfigOption::select(
        id.to_string(),
        id.to_string(),
        values[0].to_string(),
        values
            .iter()
            .map(|value| SessionConfigSelectOption::new(value.to_string(), *value))
            .collect::<Vec<_>>(),
    )
}

fn thinking_effort_choices(config_options: &[SessionConfigOption]) -> Vec<String> {
    let option = config_options
        .iter()
        .find(|option| option.id.0.as_ref() == "thinking_effort")
        .expect("thinking_effort option");
    let SessionConfigKind::Select(select) = &option.kind else {
        panic!("thinking_effort should be a select option");
    };
    let SessionConfigSelectOptions::Ungrouped(choices) = &select.options else {
        panic!("thinking_effort choices should not be grouped");
    };
    choices
        .iter()
        .map(|choice| choice.value.0.to_string())
        .collect()
}

/// The agent is pinned on the session because the server can only start registered agents,
/// which are real programs. It has the name of one because config options list that
/// agent's models.
#[test]
fn test_session_on_an_acp_agent_is_served_by_the_agent() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let session_id = seed_session_awaiting_approval(data_root.path(), SessionType::Acp).await;
        let openai = OpenAiFixture::new(
            vec![],
            <AcpServerConnection as Connection>::expected_session_id(),
        )
        .await;
        let server = start_test_acp_server(
            openai.uri(),
            &[],
            data_root.path(),
            GooseMode::default(),
            None,
            TEST_MODEL,
            true,
        )
        .await;

        let (mock, outgoing, incoming) = MockAgent {
            config_options: vec![
                select_option("model", &["sonnet", "opus"])
                    .category(SessionConfigOptionCategory::Model),
                select_option("effort", &["default", "high"]),
            ],
            opening_updates: vec![SessionUpdate::UsageUpdate(UsageUpdate::new(1_000, 123_456))],
            prompts: vec![vec![Step::Update(SessionUpdate::AgentMessageChunk(
                ContentChunk::new("hello from the agent".into()),
            ))]],
            ..Default::default()
        }
        .start();
        let agent = AgentSession::open(
            "claude-acp".to_string(),
            GooseMode::default(),
            AgentConfig {
                command: PathBuf::new(),
                args: vec![],
                env_remove: vec![],
                work_dir: data_root.path().to_path_buf(),
                mcp_servers: vec![],
                session_config_options: vec![],
                model_config_option_id: Some("model".to_string()),
                mode_mapping: HashMap::new(),
            },
            AcpAgent::connect_with_streams(outgoing, incoming)
                .await
                .unwrap(),
            None,
        )
        .await
        .unwrap();
        server
            .services
            .providers
            .set_backend(&session_id, Backend::Agent(Arc::new(agent)))
            .await;
        server
            .services
            .switch_provider(
                &session_id,
                "claude-acp",
                ModelConfig::new(ACP_CURRENT_MODEL),
            )
            .await
            .unwrap();

        let (transport, _server_task) = server.serve_client().await;
        let (outgoing, incoming) = transport.into_parts();
        let (updates_tx, mut updates) = tokio::sync::mpsc::unbounded_channel();
        Client
            .builder()
            .on_receive_notification(
                async move |notification: SessionNotification, _cx| {
                    let _ = updates_tx.send(notification.update);
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(
                ByteStreams::new(outgoing, incoming),
                async move |cx: ConnectionTo<Agent>| {
                    cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    let session = SessionId::new(session_id);

                    let loaded = cx
                        .send_request(LoadSessionRequest::new(session.clone(), data_root.path()))
                        .block_task()
                        .await?;
                    assert_eq!(
                        thinking_effort_choices(&loaded.config_options.unwrap()),
                        ["default", "high"]
                    );
                    let mut sent_with_the_load = Vec::new();
                    let context_size = loop {
                        match tokio::time::timeout(Duration::from_secs(5), updates.recv())
                            .await
                            .expect("timed out waiting for the usage update")
                            .unwrap()
                        {
                            SessionUpdate::UsageUpdate(usage) => break usage.size,
                            update => sent_with_the_load.push(update),
                        }
                    };
                    assert_eq!(context_size, 123_456);
                    assert!(
                        !starts_a_run(&sent_with_the_load),
                        "an approval card saved on an agent session has no turn to resume"
                    );

                    let advertised = tokio::time::timeout(Duration::from_secs(5), async {
                        while let Some(update) = updates.recv().await {
                            if let SessionUpdate::AvailableCommandsUpdate(commands) = update {
                                return commands.available_commands;
                            }
                        }
                        panic!("ACP connection closed before advertising commands");
                    })
                    .await
                    .expect("timed out waiting for agent commands");
                    let listed = cx
                        .send_request(ListSlashCommandsRequest {
                            cwd: None,
                            session_id: Some(session.0.to_string()),
                        })
                        .block_task()
                        .await?
                        .available_commands;
                    assert_eq!(listed, advertised);
                    for command in ["doctor", "status"] {
                        assert!(listed.iter().any(|entry| entry.name == command));
                    }
                    for command in ["compact", "clear", "skills"] {
                        assert!(!listed.iter().any(|entry| entry.name == command));
                    }
                    assert!(mock.received("session/prompt").is_empty());

                    let status = cx
                        .send_request(PromptRequest::new(
                            session.clone(),
                            vec![ContentBlock::Text(TextContent::new("/status"))],
                        ))
                        .block_task()
                        .await?;
                    assert_eq!(status.stop_reason, StopReason::EndTurn);
                    assert!(mock.received("session/prompt").is_empty());

                    let response = cx
                        .send_request(PromptRequest::new(
                            session.clone(),
                            vec![ContentBlock::Text(TextContent::new("hello"))],
                        ))
                        .block_task()
                        .await?;
                    assert_eq!(response.stop_reason, StopReason::EndTurn);
                    assert_eq!(mock.received("session/prompt").len(), 1);

                    let response = cx
                        .send_request(SetSessionConfigOptionRequest::new(session, "model", "opus"))
                        .block_task()
                        .await?;
                    assert_eq!(
                        mock.received("session/set_config_option"),
                        [serde_json::json!({
                            "sessionId": "mock-session",
                            "configId": "model",
                            "value": "opus",
                        })]
                    );
                    assert_eq!(
                        thinking_effort_choices(&response.config_options),
                        ["default", "high"]
                    );
                    Ok(())
                },
            )
            .await
            .unwrap();
    });
}

#[test]
fn test_mode_set() {
    run_test(async { run_mode_set::<AcpServerConnection>().await });
}

#[test]
fn test_model_list() {
    run_test(async { run_model_list::<AcpServerConnection>().await });
}

#[test]
fn test_new_session_returns_initial_config() {
    run_test(async { run_new_session_returns_initial_config::<AcpServerConnection>().await });
}

#[test]
fn test_new_session_uses_current_config_mode() {
    run_test(async { run_new_session_uses_current_config_mode::<AcpServerConnection>().await });
}

#[test]
fn test_new_session_persists_scheduled_job_id() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();
        let response = conn
            .cx()
            .send_request(
                NewSessionRequest::new(work_dir.path()).meta(serde_json::Map::from_iter([
                    ("client".to_string(), "goose-desktop".into()),
                    ("scheduledJobId".to_string(), "daily-recipe".into()),
                ])),
            )
            .block_task()
            .await
            .unwrap();
        let session = SessionManager::new(data_root.path().to_path_buf())
            .get_session(&response.session_id.0, false)
            .await
            .unwrap();
        assert_eq!(session.schedule_id.as_deref(), Some("daily-recipe"));
    });
}

#[test]
fn test_new_session_response_precedes_available_commands() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let work_dir = tempfile::tempdir().unwrap();
        let openai = OpenAiFixture::new(
            vec![],
            <AcpServerConnection as Connection>::expected_session_id(),
        )
        .await;
        let (transport, _handle, _permission_manager) = spawn_acp_server_in_process(
            openai.uri(),
            &[],
            data_root.path(),
            GooseMode::default(),
            None,
            goose_test_support::TEST_MODEL,
            true,
        )
        .await;
        assert_session_response_precedes_available_commands(
            transport,
            "session/new",
            serde_json::json!({
                "cwd": work_dir.path(),
                "mcpServers": []
            }),
        )
        .await;
    });
}

struct SlashCommandTestProvider(String);

#[async_trait::async_trait]
impl Provider for SlashCommandTestProvider {
    fn get_name(&self) -> &str {
        &self.0
    }

    fn manages_own_context(&self) -> bool {
        self.0 == "anthropic"
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _system: &str,
        _messages: &[Message],
        _tools: &[rmcp::model::Tool],
    ) -> Result<MessageStream, ProviderError> {
        let reply = Message::assistant().with_text(format!("Reply from {}", self.0));
        Ok(Box::pin(futures::stream::iter([Ok((Some(reply), None))])))
    }
}

#[test]
fn test_slash_commands_match_session_dispatch() {
    run_test(async {
        let work_dir = tempfile::tempdir().unwrap();
        let data_root = tempfile::tempdir().unwrap();
        for name in ["status", "review", "check-code", "compact"] {
            let skill_dir = work_dir.path().join(".agents/skills").join(name);
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Check code\nmetadata:\n  argument-hint: '[file]'\n---\nRead the code."),
            )
            .unwrap();
        }
        let recipe_path = work_dir.path().join("review.yaml");
        std::fs::write(
            &recipe_path,
            "version: 1.0.0\ntitle: Review\ndescription: Review code\ninstructions: Review {{ target }}.\nparameters:\n  - key: target\n    input_type: string\n    requirement: required\n    description: What to review\n",
        )
        .unwrap();
        let mut mappings: Vec<_> = ["/STATUS", "/SUMMARIZE", "review"]
            .into_iter()
            .map(|name| serde_json::json!({"command": name, "recipe_path": recipe_path}))
            .collect();
        mappings.push(serde_json::json!({
            "command": "check-code",
            "recipe_path": work_dir.path().join("missing.yaml"),
        }));
        let config = serde_json::json!({
            "GOOSE_PROVIDER": "openai",
            "GOOSE_MODEL": goose_test_support::TEST_MODEL,
            "GOOSE_SLASH_COMMANDS_ENABLED": true,
            "slash_commands": mappings,
        });
        std::fs::write(
            data_root.path().join(goose::config::base::CONFIG_YAML_NAME),
            serde_yaml::to_string(&config).unwrap(),
        )
        .unwrap();

        let openai =
            Arc::new(OpenAiFixture::new(vec![], AcpServerConnection::expected_session_id()).await);
        let server = start_test_acp_server(
            openai.uri(),
            &[],
            data_root.path(),
            GooseMode::default(),
            None,
            goose_test_support::TEST_MODEL,
            true,
        )
        .await;
        let conn = AcpServerConnection::on_server_with(
            TestConnectionConfig::default(),
            &openai,
            &server,
            data_root.path().into(),
            None,
        )
        .await;
        let cwd_only = conn
            .cx()
            .send_request(ListSlashCommandsRequest {
                cwd: Some(work_dir.path().display().to_string()),
                session_id: None,
            })
            .block_task()
            .await
            .unwrap();
        assert!(cwd_only.available_commands.is_empty());
        let missing_session = conn
            .cx()
            .send_request(ListSlashCommandsRequest {
                cwd: Some(work_dir.path().display().to_string()),
                session_id: Some("missing-session".into()),
            })
            .block_task()
            .await
            .unwrap_err();
        assert_eq!(missing_session.code, ErrorCode::ResourceNotFound);

        for (provider, model, manages_context) in [
            ("openai", goose_test_support::TEST_MODEL, false),
            ("anthropic", "claude-sonnet-4-5", true),
        ] {
            let manager = &server.services.session_manager;
            let session = manager
                .create_session(
                    work_dir.path().into(),
                    provider.to_string(),
                    SessionType::Acp,
                    GooseMode::default(),
                )
                .await
                .unwrap();
            let session_id = session.id;
            server
                .services
                .update_provider(
                    Arc::new(SlashCommandTestProvider(provider.into())),
                    ModelConfig::new(model),
                    &session_id,
                )
                .await
                .unwrap();
            let acp_id = agent_client_protocol::schema::v1::SessionId::new(session_id.clone());
            conn.cx()
                .send_request(LoadSessionRequest::new(acp_id.clone(), work_dir.path()))
                .block_task()
                .await
                .unwrap();
            let advertised = conn.initial_commands(&session_id).await;
            let listed = conn
                .cx()
                .send_request(ListSlashCommandsRequest {
                    cwd: Some(data_root.path().display().to_string()),
                    session_id: Some(session_id.clone()),
                })
                .block_task()
                .await
                .unwrap()
                .available_commands;
            assert_eq!(listed, advertised);
            assert_eq!(
                manager
                    .get_session(&session_id, false)
                    .await
                    .unwrap()
                    .message_count,
                0
            );

            let statuses: Vec<_> = listed.iter().filter(|c| c.name == "status").collect();
            assert_eq!(statuses.len(), 1);
            assert_eq!(statuses[0].meta.as_ref().unwrap()["commandType"], "Builtin");
            assert!(!listed.iter().any(|c| c.name == "summarize"));
            for name in ["compact", "clear"] {
                assert_eq!(listed.iter().any(|c| c.name == name), !manages_context);
            }
            let [recipe] = listed
                .iter()
                .filter(|c| c.name == "review")
                .collect::<Vec<_>>()[..]
            else {
                panic!("expected one review command");
            };
            assert_eq!(recipe.meta.as_ref().unwrap()["commandType"], "Recipe");
            assert_eq!(
                recipe.meta.as_ref().unwrap()["sourcePath"],
                recipe_path.to_string_lossy().as_ref()
            );
            assert!(
                matches!(&recipe.input, Some(AvailableCommandInput::Unstructured(input)) if input.hint == "<target>")
            );
            let skill = listed.iter().find(|c| c.name == "check-code").unwrap();
            assert_eq!(skill.meta.as_ref().unwrap()["commandType"], "Skill");
            assert!(
                matches!(&skill.input, Some(AvailableCommandInput::Unstructured(input)) if input.hint == "[file]")
            );

            let prompt = |text: &'static str| {
                conn.cx()
                    .send_request(PromptRequest::new(
                        acp_id.clone(),
                        vec![ContentBlock::Text(TextContent::new(text))],
                    ))
                    .block_task()
            };
            assert_eq!(
                prompt("/STATUS").await.unwrap().stop_reason,
                StopReason::EndTurn
            );
            let session = manager.get_session(&session_id, true).await.unwrap();
            assert!(session
                .conversation
                .unwrap()
                .last()
                .unwrap()
                .as_concat_text()
                .contains("Session status"));

            assert_eq!(
                prompt("/review parser").await.unwrap().stop_reason,
                StopReason::EndTurn
            );
            let reviewed = manager.get_session(&session_id, true).await.unwrap();
            assert_eq!(reviewed.recipe.as_ref().unwrap().title, "Review");
            assert!(reviewed
                .conversation
                .unwrap()
                .messages()
                .iter()
                .any(|message| {
                    message.is_agent_visible()
                        && message.as_concat_text().contains("Review parser.")
                }));

            for compact_command in ["/compact", "/SUMMARIZE"] {
                assert_eq!(
                    prompt("seed context").await.unwrap().stop_reason,
                    StopReason::EndTurn
                );
                assert_eq!(
                    prompt(compact_command).await.unwrap().stop_reason,
                    StopReason::EndTurn
                );
                let session = manager.get_session(&session_id, true).await.unwrap();
                let conversation = session.conversation.unwrap();
                let invocation = conversation
                    .messages()
                    .iter()
                    .find(|message| message.as_concat_text() == compact_command)
                    .unwrap();
                assert_eq!(invocation.is_agent_visible(), manages_context);
            }
        }

        goose::config::Config::global()
            .set_param("GOOSE_SLASH_COMMANDS_ENABLED", false)
            .unwrap();
        let disabled = new_session_with_meta(&conn, work_dir.path(), Default::default())
            .await
            .unwrap();
        assert!(conn.initial_commands(&disabled).await.is_empty());
        assert!(conn
            .cx()
            .send_request(ListSlashCommandsRequest {
                cwd: None,
                session_id: Some(disabled.clone()),
            })
            .block_task()
            .await
            .unwrap()
            .available_commands
            .is_empty());
        server
            .services
            .update_provider(
                Arc::new(SlashCommandTestProvider("openai".into())),
                ModelConfig::new(goose_test_support::TEST_MODEL),
                &disabled,
            )
            .await
            .unwrap();
        let response = conn
            .cx()
            .send_request(PromptRequest::new(
                agent_client_protocol::schema::v1::SessionId::new(disabled.clone()),
                vec![ContentBlock::Text(TextContent::new("/STATUS"))],
            ))
            .block_task()
            .await
            .unwrap();
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let disabled_session = server
            .services
            .session_manager
            .get_session(&disabled, true)
            .await
            .unwrap();
        assert_eq!(
            disabled_session
                .conversation
                .unwrap()
                .last()
                .unwrap()
                .as_concat_text(),
            "Reply from openai"
        );
    });
}

#[test]
fn test_new_session_honors_recipe_model_without_recipe_provider() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();
        let recipe_model = "gpt-4.1";
        let recipe = Recipe::builder()
            .title("Recipe model")
            .description("A recipe that only overrides the model")
            .instructions("Use the requested model")
            .settings(Settings {
                goose_provider: None,
                goose_model: Some(recipe_model.to_string()),
                temperature: None,
                max_turns: None,
            })
            .build()
            .unwrap();
        let mut meta = serde_json::Map::new();
        meta.insert(
            "recipeDeeplink".to_string(),
            serde_json::Value::String(recipe_deeplink::encode(&recipe).unwrap()),
        );

        let response = conn
            .cx()
            .send_request(NewSessionRequest::new(work_dir.path()).meta(meta))
            .block_task()
            .await
            .unwrap();
        let session_info = get_session_info_request(
            &conn,
            GetSessionInfoRequest {
                session_id: response.session_id.0.to_string(),
            },
        )
        .await
        .unwrap();
        let meta = session_info
            .session
            .meta
            .expect("session info should include meta");

        assert_eq!(
            meta.get("modelId").and_then(|v| v.as_str()),
            Some(recipe_model)
        );
        assert_eq!(
            meta.get("providerId").and_then(|v| v.as_str()),
            Some("openai")
        );
    });
}

#[test]
fn test_new_session_rejects_unknown_provider_as_invalid_params() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();
        let mut meta = serde_json::Map::new();
        meta.insert(
            "provider".to_string(),
            serde_json::Value::String("not-a-provider".to_string()),
        );

        let error: anyhow::Error = conn
            .cx()
            .send_request(NewSessionRequest::new(work_dir.path()).meta(meta))
            .block_task()
            .await
            .unwrap_err()
            .into();

        assert_invalid_params(error);
    });
}

#[test]
fn test_new_session_cleans_up_when_config_fails() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();
        let mut meta = serde_json::Map::new();
        meta.insert(
            "enabledExtensions".to_string(),
            serde_json::Value::String("invalid".to_string()),
        );

        let error: anyhow::Error = conn
            .cx()
            .send_request(NewSessionRequest::new(work_dir.path()).meta(meta))
            .block_task()
            .await
            .unwrap_err()
            .into();

        assert_invalid_params(error);

        let sessions = SessionManager::new(data_root.path().to_path_buf())
            .list_all_sessions()
            .await
            .unwrap();
        assert!(sessions.is_empty());
    });
}

#[test]
fn test_new_session_titles_session_from_meta_session_title() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();

        let session_id = new_session_with_meta(
            &conn,
            work_dir.path(),
            session_title_meta(serde_json::json!("  Duncan in #general  ")),
        )
        .await
        .unwrap();

        assert_eq!(
            session_title(&conn, &session_id).await,
            ("Duncan in #general".to_string(), true)
        );
    });
}

#[test]
fn test_new_session_prefers_recipe_title_over_meta_session_title() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();
        let recipe = Recipe::builder()
            .title("Recipe title")
            .description("A recipe with a title")
            .instructions("Follow the recipe")
            .build()
            .unwrap();
        let mut meta = session_title_meta(serde_json::json!("Client title"));
        meta.insert(
            "recipeDeeplink".to_string(),
            serde_json::Value::String(recipe_deeplink::encode(&recipe).unwrap()),
        );

        let session_id = new_session_with_meta(&conn, work_dir.path(), meta)
            .await
            .unwrap();

        // The recipe title wins, and the session is not marked user-set so
        // goose's own recipe-title naming path still applies.
        assert_eq!(
            session_title(&conn, &session_id).await,
            ("Recipe title".to_string(), false)
        );
    });
}

#[test]
fn test_new_session_without_meta_session_title_uses_default_name() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();

        for meta in [
            serde_json::Map::new(),
            session_title_meta(serde_json::Value::Null),
            session_title_meta(serde_json::json!("   ")),
        ] {
            let session_id = new_session_with_meta(&conn, work_dir.path(), meta)
                .await
                .unwrap();

            assert_eq!(
                session_title(&conn, &session_id).await,
                ("New Chat".to_string(), false)
            );
        }
    });
}

#[test]
fn test_new_session_rejects_non_string_meta_session_title() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();
        let recipe = Recipe::builder()
            .title("Recipe title")
            .description("A recipe with a title")
            .instructions("Follow the recipe")
            .build()
            .unwrap();

        // Rejected on its own, and also when a recipe title would have won —
        // validation does not depend on precedence.
        let mut with_recipe = session_title_meta(serde_json::json!(42));
        with_recipe.insert(
            "recipeDeeplink".to_string(),
            serde_json::Value::String(recipe_deeplink::encode(&recipe).unwrap()),
        );
        for meta in [session_title_meta(serde_json::json!(42)), with_recipe] {
            let error = new_session_with_meta(&conn, work_dir.path(), meta)
                .await
                .unwrap_err();
            assert_invalid_params(error);
        }

        let sessions = SessionManager::new(data_root.path().to_path_buf())
            .list_all_sessions()
            .await
            .unwrap();
        assert!(sessions.is_empty());
    });
}

fn tags_meta(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    let mut meta = serde_json::Map::new();
    meta.insert("tags".to_string(), value);
    meta
}

#[test]
fn test_list_sessions_filters_by_tags_from_new_session() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();
        let mut session_ids = Vec::new();
        for (thread, message) in [("t1", "first thread"), ("t2", "second thread")] {
            let session_id = new_session_with_meta(
                &conn,
                work_dir.path(),
                tags_meta(serde_json::json!({ "buzz.channel": "c1", "buzz.thread": thread })),
            )
            .await
            .unwrap();
            SessionManager::new(data_root.path().to_path_buf())
                .add_message(&session_id, &Message::user().with_text(message))
                .await
                .unwrap();
            session_ids.push(session_id);
        }

        let thread_one = list_sessions_request(
            &conn,
            ListSessionsRequest::new()
                .cwd(work_dir.path())
                .meta(tags_meta(serde_json::json!({ "buzz.thread": "t1" }))),
        )
        .await
        .unwrap();
        assert_eq!(
            thread_one
                .sessions
                .iter()
                .map(|session| session.session_id.0.to_string())
                .collect::<Vec<_>>(),
            vec![session_ids[0].clone()]
        );

        let channel = list_sessions_request(
            &conn,
            ListSessionsRequest::new()
                .cwd(work_dir.path())
                .meta(tags_meta(serde_json::json!({ "buzz.channel": "c1" }))),
        )
        .await
        .unwrap();
        assert_eq!(channel.sessions.len(), 2);

        let missing = list_sessions_request(
            &conn,
            ListSessionsRequest::new()
                .cwd(work_dir.path())
                .meta(tags_meta(serde_json::json!({ "buzz.thread": "t3" }))),
        )
        .await
        .unwrap();
        assert!(missing.sessions.is_empty());
    });
}

#[test]
fn test_list_sessions_tag_cursor_is_bound_to_tags() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        seed_list_sessions(data_root.path(), cwd.path(), 51).await;
        let session_manager = SessionManager::new(data_root.path().to_path_buf());
        for session in session_manager.list_all_sessions().await.unwrap() {
            session_manager
                .set_session_tags(&session.id, &[("buzz.channel".into(), "c1".into())])
                .await
                .unwrap();
        }
        let conn = new_connection(data_root.path()).await;

        let first = list_sessions_request(
            &conn,
            ListSessionsRequest::new()
                .cwd(cwd.path())
                .meta(tags_meta(serde_json::json!({ "buzz.channel": "c1" }))),
        )
        .await
        .unwrap();
        assert_eq!(first.sessions.len(), 50);
        let cursor = first.next_cursor.unwrap();

        let second = list_sessions_request(
            &conn,
            ListSessionsRequest::new()
                .cwd(cwd.path())
                .cursor(cursor.clone())
                .meta(tags_meta(serde_json::json!({ "buzz.channel": "c1" }))),
        )
        .await
        .unwrap();
        assert_eq!(second.sessions.len(), 1);
        assert!(second.next_cursor.is_none());

        let error = list_sessions_request(
            &conn,
            ListSessionsRequest::new().cwd(cwd.path()).cursor(cursor),
        )
        .await
        .unwrap_err();
        assert_invalid_params(error);
    });
}

#[test]
fn test_new_session_and_list_sessions_reject_invalid_tags() {
    run_test(async {
        let data_root = tempfile::tempdir().unwrap();
        let conn = new_connection(data_root.path()).await;
        let work_dir = tempfile::tempdir().unwrap();
        let too_many = (0..17)
            .map(|index| (format!("key{index}"), serde_json::json!("value")))
            .collect::<serde_json::Map<_, _>>();

        for tags in [
            serde_json::json!("buzz.thread"),
            serde_json::json!(["buzz.thread", "t1"]),
            serde_json::json!({ "buzz.thread": 1 }),
            serde_json::json!({ "": "t1" }),
            serde_json::json!({ "k".repeat(129): "t1" }),
            serde_json::json!({ "buzz.thread": "v".repeat(1025) }),
            serde_json::Value::Object(too_many),
        ] {
            let error = new_session_with_meta(&conn, work_dir.path(), tags_meta(tags.clone()))
                .await
                .unwrap_err();
            assert_invalid_params(error);

            let error =
                list_sessions_request(&conn, ListSessionsRequest::new().meta(tags_meta(tags)))
                    .await
                    .unwrap_err();
            assert_invalid_params(error);
        }

        let sessions = SessionManager::new(data_root.path().to_path_buf())
            .list_all_sessions()
            .await
            .unwrap();
        assert!(sessions.is_empty());
    });
}

/// Drives one naming-enabled turn and returns the session's title once name
/// generation has had a chance to run.
async fn title_after_naming_turn(
    data_root: &Path,
    meta: serde_json::Map<String, serde_json::Value>,
) -> (String, bool) {
    let openai = OpenAiFixture::new(
        vec![
            (
                format!("what is 1+1{TURN_CONTEXT_OPEN}"),
                include_str!("acp_test_data/openai_basic.txt"),
            ),
            (
                "Generate a short title for the above messages.".to_string(),
                OPENAI_SESSION_NAME_RESPONSE,
            ),
        ],
        <AcpServerConnection as Connection>::expected_session_id(),
    )
    .await;
    let conn = <AcpServerConnection as Connection>::new(
        TestConnectionConfig {
            data_root: data_root.to_path_buf(),
            disable_session_naming: false,
            ..Default::default()
        },
        openai,
    )
    .await;
    let work_dir = tempfile::tempdir().unwrap();
    let session_id = new_session_with_meta(&conn, work_dir.path(), meta)
        .await
        .unwrap();

    let response = conn
        .cx()
        .send_request(PromptRequest::new(
            agent_client_protocol::schema::v1::SessionId::new(session_id.clone()),
            vec![ContentBlock::Text(TextContent::new("what is 1+1"))],
        ))
        .block_task()
        .await
        .unwrap();
    assert_eq!(response.stop_reason, StopReason::EndTurn);

    // Naming runs in a spawned task: wait for it to land, or for the deadline
    // to prove it never will.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let title = session_title(&conn, &session_id).await;
        if title.0 == GENERATED_SESSION_TITLE || tokio::time::Instant::now() >= deadline {
            return title;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[test]
fn test_generated_name_does_not_replace_meta_session_title() {
    run_test(async {
        // Control arm: with no client title, generation names the session.
        let data_root = tempfile::tempdir().unwrap();
        assert_eq!(
            title_after_naming_turn(data_root.path(), serde_json::Map::new()).await,
            (GENERATED_SESSION_TITLE.to_string(), false),
            "name generation must work here, or the assertion below proves nothing"
        );

        // A client title is recorded as user-set, which generation must respect.
        let data_root = tempfile::tempdir().unwrap();
        assert_eq!(
            title_after_naming_turn(
                data_root.path(),
                session_title_meta(serde_json::json!("Client title"))
            )
            .await,
            ("Client title".to_string(), true)
        );
    });
}

#[test]
fn test_model_set() {
    run_test(async { run_model_set::<AcpServerConnection>().await });
}

#[test]
fn test_model_set_error_session_not_found() {
    run_test(async { run_model_set_error_session_not_found::<AcpServerConnection>().await });
}

#[test]
fn test_permission_persistence() {
    run_test(async { run_permission_persistence::<AcpServerConnection>().await });
}

#[test]
fn test_prompt_basic() {
    run_test(async { run_prompt_basic::<AcpServerConnection>().await });
}

#[test]
#[cfg(feature = "code-mode")]
fn test_prompt_codemode() {
    run_test(async { run_prompt_codemode::<AcpServerConnection>().await });
}

#[test]
fn test_prompt_error_session_not_found() {
    run_test(async { run_prompt_error::<AcpServerConnection>().await });
}

#[test]
fn test_prompt_image() {
    run_test(async { run_prompt_image::<AcpServerConnection>().await });
}

#[test]
fn test_prompt_image_attachment() {
    run_test(async { run_prompt_image_attachment::<AcpServerConnection>().await });
}

#[test]
fn test_prompt_mcp() {
    run_test(async { run_prompt_mcp::<AcpServerConnection>().await });
}

#[test]
fn test_form_elicitation_carries_requester_and_accepts_response_on_acp_thread() {
    use futures::{io::BufReader, AsyncBufReadExt, AsyncWriteExt, StreamExt};
    use rmcp::ServiceExt;
    use serde_json::{json, Value};
    use std::time::Duration;

    run_test(async {
        goose::builtin_extension::register_builtin_extension(
            "elicitation_fixture",
            |read, write| {
                tokio::spawn(async move {
                    let server =
                        goose_test_support::mcp::McpFixtureServer::with_max_protocol_version(
                            rmcp::model::ProtocolVersion::V_2025_11_25,
                        );
                    let running = server.serve((read, write)).await.unwrap();
                    let _ = running.waiting().await;
                });
            },
        );
        let openai = OpenAiFixture::new(
            vec![
                (
                    "Use the elicitation tool".to_string(),
                    concat!(
                        r#"data: {"id":"chatcmpl-elicit","model":"gpt-4.1","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-elicit","type":"function","function":{"name":"elicitation_fixture__elicit","arguments":"{\"echo_meta\":false}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#,
                        "\n\ndata: [DONE]\n\n"
                    ),
                ),
                (
                    "ElicitationTestName".to_string(),
                    include_str!("acp_test_data/openai_tool_result.txt"),
                ),
            ],
            AcpServerConnection::expected_session_id(),
        )
        .await;
        let data_root = tempfile::tempdir().unwrap();
        let (transport, _server, _) = spawn_acp_server_in_process(
            openai.uri(),
            &["elicitation_fixture".to_string()],
            data_root.path(),
            GooseMode::Auto,
            None,
            goose_test_support::TEST_MODEL,
            true,
        )
        .await;
        let (mut outgoing, incoming) = transport.into_parts();
        let mut incoming = BufReader::new(incoming).lines();

        let session = tokio::time::timeout(Duration::from_secs(15), async {
            for request in [
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                    "protocolVersion": 1, "clientCapabilities": {"elicitation": {"form": {}}}
                }}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {
                    "cwd": data_root.path(), "mcpServers": []
                }}),
            ] {
                outgoing
                    .write_all(format!("{request}\n").as_bytes())
                    .await
                    .unwrap();
                outgoing.flush().await.unwrap();
                loop {
                    let line = incoming
                        .next()
                        .await
                        .expect("ACP connection closed")
                        .unwrap();
                    let message: Value = serde_json::from_str(&line).unwrap();
                    if message["id"] == request["id"] {
                        assert!(message.get("result").is_some(), "{message}");
                        if message["id"] == 2 {
                            return message["result"]["sessionId"].as_str().unwrap().to_string();
                        }
                        break;
                    }
                }
            }
            unreachable!("session/new must return a session ID");
        })
        .await
        .expect("session initialization timed out");

        let prompt = json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {
            "sessionId": session, "prompt": [{"type": "text", "text": "Use the elicitation tool"}]
        }});
        outgoing
            .write_all(format!("{prompt}\n").as_bytes())
            .await
            .unwrap();
        outgoing.flush().await.unwrap();

        let mut updates = Vec::new();
        let mut answered = false;
        let result = tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(line) = incoming.next().await {
                let message: Value = serde_json::from_str(&line.unwrap()).unwrap();
                if let Some(method) = message["method"].as_str() {
                    updates.push((
                        method.to_string(),
                        message["params"]["update"]["sessionUpdate"]
                            .as_str()
                            .map(str::to_string),
                    ));
                }
                if message["method"] == "elicitation/create" {
                    assert_eq!(message["params"]["sessionId"], session);
                    assert_eq!(
                        message["params"]["_meta"]["goose"]["elicitationRequester"],
                        "elicitation_fixture"
                    );
                    let response = json!({"jsonrpc": "2.0", "id": message["id"], "result": {
                        "action": "accept", "content": {"name": "ElicitationTestName"}
                    }});
                    outgoing
                        .write_all(format!("{response}\n").as_bytes())
                        .await
                        .unwrap();
                    outgoing.flush().await.unwrap();
                    answered = true;
                } else if message["id"] == 3 {
                    assert!(answered, "prompt returned before eliciting: {message}");
                    assert_eq!(message["result"]["stopReason"], "end_turn", "{message}");
                    return;
                }
            }
            panic!("ACP connection closed before the prompt returned");
        })
        .await;
        assert!(
            result.is_ok(),
            "elicitation round trip timed out (answered: {answered}, updates: {updates:?})"
        );
    });
}

/// Two provider calls separated by a tool call. The canned responses report 2469
/// and then 2631 total tokens, so 2469 can only arrive in an update sent while
/// the prompt is still running.
async fn assert_usage_updates_during_prompt() {
    let prompt = "Use the get_code tool and output only its result.";
    let mcp = McpFixture::new().await;
    let openai = OpenAiFixture::new(
        vec![
            (
                prompt.to_string(),
                include_str!("acp_test_data/openai_tool_call.txt"),
            ),
            (
                FAKE_CODE.to_string(),
                include_str!("acp_test_data/openai_tool_result.txt"),
            ),
        ],
        <AcpServerConnection as Connection>::expected_session_id(),
    )
    .await;
    let config = TestConnectionConfig {
        mcp_servers: vec![McpServer::Http(McpServerHttp::new("mcp-fixture", &mcp.url))],
        ..Default::default()
    };
    let mut conn = <AcpServerConnection as Connection>::new(config, openai).await;
    let SessionData { mut session, .. } = conn.new_session().await.unwrap();

    let output = session
        .prompt(prompt, PermissionDecision::Cancel)
        .await
        .unwrap();

    let mut used = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while used.len() < 3 && tokio::time::Instant::now() < deadline {
        used.extend(
            session
                .session_updates()
                .into_iter()
                .filter_map(|update| match update {
                    SessionUpdate::UsageUpdate(usage) => Some(usage.used),
                    _ => None,
                }),
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(used, [2469, 2631, 2631], "agent text: {}", output.text);
}

#[test]
fn test_prompt_usage_updates_during_turn() {
    run_test(async { assert_usage_updates_during_prompt().await });
}

#[test]
fn test_prompt_model_mismatch() {
    run_test(async { run_prompt_model_mismatch::<AcpServerConnection>().await });
}

#[test]
fn test_prompt_skill() {
    run_test(async { run_prompt_skill::<AcpServerConnection>().await });
}

#[test]
fn test_shell() {
    run_test(async { run_shell::<AcpServerConnection>().await });
}

const CONTEXT_OVERFLOW: &str = r#"status:400 {"error":{"message":"too long","type":"invalid_request_error","code":"context_length_exceeded"}}"#;
const SUMMARIZE_HISTORY: &str = "Please summarize the conversation history";
const WRITE_SUMMARY: &str = "write a structured summary of the conversation so far";
const CONTEXT_ERROR_TEXT: &str =
    "Context length exceeded: too long\n\nThe conversation is too long for the model's context window.";

async fn prompt_after_context_overflow(
    exchanges: Vec<(&str, &'static str)>,
) -> anyhow::Result<String> {
    let mut all = vec![("overflow", CONTEXT_OVERFLOW)];
    all.extend(exchanges);
    prompt_and_stream("overflow", all).await.0
}

async fn prompt_and_stream(
    prompt: &str,
    exchanges: Vec<(&str, &'static str)>,
) -> (anyhow::Result<String>, String) {
    let expected_session_id = <AcpServerConnection as Connection>::expected_session_id();
    let exchanges = exchanges
        .into_iter()
        .map(|(p, r)| (p.to_string(), r))
        .collect();
    let openai = OpenAiFixture::new(exchanges, expected_session_id.clone()).await;
    let mut conn =
        <AcpServerConnection as Connection>::new(TestConnectionConfig::default(), openai).await;
    let SessionData { mut session, .. } = conn.new_session().await.unwrap();
    expected_session_id.set(&session.session_id().0);
    let result = session
        .prompt(prompt, PermissionDecision::Cancel)
        .await
        .map(|output| output.text);
    let streamed = session
        .session_updates()
        .into_iter()
        .filter_map(|update| match update {
            SessionUpdate::AgentMessageChunk(chunk) => match chunk.content {
                ContentBlock::Text(text) => Some(text.text),
                _ => None,
            },
            _ => None,
        })
        .collect();
    (result, streamed)
}

fn prompt_acp_error(error: anyhow::Error) -> agent_client_protocol::Error {
    error.downcast::<agent_client_protocol::Error>().unwrap()
}

#[test]
fn test_prompt_succeeds_when_compaction_recovers_from_context_overflow() {
    run_test(async {
        let basic = include_str!("acp_test_data/openai_basic.txt");
        let text = prompt_after_context_overflow(vec![
            (SUMMARIZE_HISTORY, basic),
            ("Your context was compacted", basic),
        ])
        .await
        .unwrap();
        assert_eq!(text, format!("{CONTEXT_ERROR_TEXT}2"));
    });
}

#[test]
fn test_prompt_reports_context_error_when_compaction_limit_is_exhausted() {
    run_test(async {
        let basic = include_str!("acp_test_data/openai_basic.txt");
        let error = prompt_after_context_overflow(vec![
            (SUMMARIZE_HISTORY, basic),
            ("Your context was compacted", CONTEXT_OVERFLOW),
            (SUMMARIZE_HISTORY, basic),
            ("Your context was compacted", CONTEXT_OVERFLOW),
        ])
        .await
        .unwrap_err();
        let error = prompt_acp_error(error);
        assert_eq!(error.code, ErrorCode::InternalError);
        assert_eq!(error.data.unwrap()["reason"], "turn_failed");
    });
}

const PARTIAL_THEN_STREAM_ERROR: &str = "data: {\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"created\":1766229303,\"model\":\"gpt-5-nano\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"partial answer\"},\"finish_reason\":null}]}\n\ndata: {\"error\":{\"message\":\"upstream exploded\"}}\n\n";

#[test]
fn test_prompt_fails_and_streams_the_error() {
    run_test(async {
        let (result, streamed) =
            prompt_and_stream("partial", vec![("partial", PARTIAL_THEN_STREAM_ERROR)]).await;
        let error = prompt_acp_error(result.unwrap_err());
        assert_eq!(error.code, ErrorCode::InternalError);
        assert!(
            streamed.contains("partial answer") && streamed.contains("upstream exploded"),
            "streamed text: {streamed:?}"
        );
    });
}

#[test]
fn test_manual_compaction_refusal_fails_without_replacing_context() {
    run_test(async {
        let expected_session_id = <AcpServerConnection as Connection>::expected_session_id();
        let basic = include_str!("acp_test_data/openai_basic.txt");
        let refusal =
            r#"status:400 {"error":{"message":"summary refused","type":"invalid_request_error"}}"#;
        let openai = OpenAiFixture::new(
            vec![
                (format!("what is 1+1{TURN_CONTEXT_OPEN}"), basic),
                (WRITE_SUMMARY.to_string(), refusal),
                (WRITE_SUMMARY.to_string(), refusal),
                (WRITE_SUMMARY.to_string(), refusal),
                (WRITE_SUMMARY.to_string(), refusal),
                (format!("still there?{TURN_CONTEXT_OPEN}"), basic),
            ],
            expected_session_id.clone(),
        )
        .await;
        let mut conn =
            <AcpServerConnection as Connection>::new(TestConnectionConfig::default(), openai).await;
        let SessionData { mut session, .. } = conn.new_session().await.unwrap();
        expected_session_id.set(&session.session_id().0);
        session
            .prompt("what is 1+1", PermissionDecision::Cancel)
            .await
            .unwrap();
        let manager = SessionManager::new(conn.data_root());
        let before = manager
            .get_session(&session.session_id().0, true)
            .await
            .unwrap();

        let result = session.prompt("/compact", PermissionDecision::Cancel).await;
        let streamed: String = session
            .session_updates()
            .into_iter()
            .filter_map(|update| match update {
                SessionUpdate::AgentMessageChunk(chunk) => match chunk.content {
                    ContentBlock::Text(text) => Some(text.text),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert!(streamed.contains("summary refused"), "{streamed:?}");
        assert!(!streamed.contains("Compaction complete"), "{streamed:?}");
        let error = prompt_acp_error(result.unwrap_err());
        assert_eq!(error.code, ErrorCode::InternalError);
        assert_eq!(error.data.unwrap()["reason"], "turn_failed");
        let after = manager
            .get_session(&session.session_id().0, true)
            .await
            .unwrap();
        assert_eq!(after.usage, before.usage);
        for original in before.conversation.unwrap().messages() {
            assert!(after
                .conversation
                .as_ref()
                .unwrap()
                .messages()
                .contains(original));
        }
        assert_eq!(
            session
                .prompt("still there?", PermissionDecision::Cancel)
                .await
                .unwrap()
                .text,
            "2"
        );
    });
}

#[test]
fn test_mcp_header_is_sent_but_not_stored() {
    run_test(async {
        let token = "Bearer secret-header-test-token";
        let mcp = McpFixture::requiring_header("authorization", token).await;
        let expected_session_id = AcpServerConnection::expected_session_id();
        let openai = OpenAiFixture::new(
            vec![
                (
                    format!("Use the get_code tool and output only its result.{TURN_CONTEXT_OPEN}"),
                    include_str!("acp_test_data/openai_tool_call.txt"),
                ),
                (
                    format!(r#""content":"{FAKE_CODE}""#),
                    include_str!("acp_test_data/openai_tool_result.txt"),
                ),
            ],
            expected_session_id.clone(),
        )
        .await;
        let data_root = tempfile::tempdir().unwrap();
        let config = TestConnectionConfig {
            data_root: data_root.path().to_path_buf(),
            mcp_servers: vec![McpServer::Http(
                McpServerHttp::new("mcp-fixture", &mcp.url)
                    .headers(vec![HttpHeader::new("Authorization", token)]),
            )],
            ..Default::default()
        };
        let mut conn = AcpServerConnection::new(config, openai).await;
        let SessionData { mut session, .. } = conn.new_session().await.unwrap();
        expected_session_id.set(&session.session_id().0);

        let output = session
            .prompt(
                "Use the get_code tool and output only its result.",
                PermissionDecision::Cancel,
            )
            .await
            .unwrap();
        assert_eq!(output.text, FAKE_CODE);
        assert_notifications(
            &session.notifications(),
            &[
                Notification::ToolCall,
                Notification::ToolCallContent("content".into()),
                Notification::ToolCallStatus(ToolCallStatus::Completed),
                Notification::AgentMessage,
            ],
        );

        let stored = SessionManager::new(data_root.path().to_path_buf())
            .get_session(&session.session_id().0, false)
            .await
            .unwrap();
        let extension_data = serde_json::to_string(&stored.extension_data).unwrap();
        assert!(extension_data.contains("mcp-fixture"));
        assert!(!extension_data.contains("secret-header-test-token"));
        for entry in std::fs::read_dir(data_root.path().join("sessions")).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            assert!(!bytes
                .windows(token.len())
                .any(|window| window == token.as_bytes()));
        }
    });
}
